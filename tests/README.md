# geckon checks

This is the full check of geckon. It starts real virtual machines, containers and programs on the Mac and compares what came out with what should have come out. It does not touch your data: neither `~/.geckon` nor your other Docker. Everything happens in temporary folders.

## What to run

| Command | What it checks | What it needs |
|---|---|---|
| `cargo test` | Parts of the program, one by one. No virtual machine is started. The tests are next to the code, in `src` | Rust |
| `make test` | `cargo test`, then the tests of our copy of libkrun and of the window. No virtual machine here either, and it takes seconds | Rust and Command Line Tools |
| `tests/use.sh` | The commands `geckon use`, `geckon https` and `geckon uninstall`. The check has its own home folder and Docker settings | The built program and the `docker` command |
| `tests/check.sh` | What geckon promises, on real virtual machines. The checks are split into groups, see the table below | The built program and window, the `docker` command, `node`, `python3` and internet |
| `make check` | Builds geckon and the window, then runs `make test`, `tests/use.sh` and `tests/check.sh`. Takes 10-15 minutes | All of the above |
| `tests/install.sh` | Installing, updating and removing. Instead of GitHub the check uses its own server on this Mac | The archive from `make dist` |
| `tests/dmg.sh` | The disk image, the way a new user goes: copy the app out of it, **Start**, **Set up docker**, and `docker` in a new Terminal window. Everything in its own home folder. Where there are no virtual machines, only the image, the signature and the first screen | The image from `make dmg` and internet |
| `tests/server.sh` | [geckon for a server](../docs/server.md): who falls asleep and who does not, what wakes a project, whether its memory leaves and comes back, who gets a certificate for `https` and what happens if there is none. It measures the first answer too. Takes two to five minutes, with the word `sleep` or `https` at the end only one half of it | A Linux machine without running containers, root, free ports 80 and 443, Docker with Compose, 1 GB of swap and the program built there |
| `tests/bench.py` | Nothing. It measures speed: geckon next to another Docker or to the Mac itself | `python3` and the `docker` command, and `node` to compare with the Mac |

Of these commands GitHub runs `make test`, `tests/use.sh`, `tests/install.sh`, the first part of `tests/dmg.sh` and, on Linux, `tests/server.sh`. The Macs at GitHub are virtual machines themselves and cannot run another one inside. That is why `make check` needs a real Mac. They are also too slow for the tests of `due.rs`, which watch the clock to the millisecond, so `make test` leaves these out there.

## One group

```
make && make app
tests/check.sh names
tests/check.sh names lan
```

Groups named in one command run at the same time. Without names `check.sh` runs all of them, in four rounds. Each group has its own virtual machine, its own temporary folder and its own copy of the disk. Do not run two checks at once: they use the same ports on the Mac.

Three variables help, `tests/dmg.sh` knows the first one too:

- `GECKON_CHECK_DISK=file`: the images are downloaded once and stay in this file.
- `GECKON_CHECK_MIRROR=folder`: packages for the groups `update` and `return` stay here. Create the folder first.
- `GECKON_CHECK_LIMIT=900`: how many seconds to wait for the groups that run together. Normally it is 600.

## How to read the output

```
-- ports
OK   HTTP over IPv6
FAIL a port below 1024: '000' instead of '200'

passed 18, failed 1
Temporary files: /tmp/geckon-check.a1b2
```

- "OK": the result is as expected.
- "FAIL": the result is different. First comes what came out, then what should have come out.
- All other lines are just information: how long a stop took, how much memory was in use before sleep.
- A group that took too long or broke off is a "FAIL" too: its checks did not get to the end.

If everything passed, the temporary folder is deleted. If anything failed, it stays, and the exit code is 1. For each group it holds `GROUP.txt` with its answers and `GROUP/geckon.log` with the log of geckon. Delete this folder yourself afterwards.

## Groups

The files are in the folder `check`. The order is the one in which `check.sh` runs them.

| Group | What geckon promises | File |
|---|---|---|
| `docker` | Docker commands work as usual: input and output, logs, builds, memory limits. The memory of a program that has ended goes back to the Mac | `docker.sh` |
| `ports` | A published port answers on the Mac: TCP, UDP, IPv6, numbers below 1024, the `host` network. geckon leaves a port of another program alone and says that it is taken | `ports.sh` |
| `sleep` | A project falls asleep as a whole. A request, an edit of a file or a Docker command wakes it. Its data is still there | `sleep.sh` |
| `idle` | A project that is busy does not fall asleep. An open tab and a healthcheck do not keep it awake | `idle.sh` |
| `folders` | A Mac folder in a container keeps permissions, links and renames. Postgres and `node --watch` work on it | `folders.sh` |
| `crash` | The virtual machine or the service is killed while it works, and everything that `fsync` has confirmed is intact | `crash.sh` |
| `app` | The window shows the same as `docker` and `geckon status` and does not wake sleeping projects | `app.sh` |
| `intel` | Images for Intel run through QEMU, and with `intel=fex` through FEX | `intel.sh` |
| `network` | Data arrives intact in both directions, even if the connection is broken off. Docker networks do not see each other | `network.sh` |
| `lan` | Other computers in the same network see ports only with `lan=on`, and only those published on all addresses | `lan.sh` |
| `disk` | Files are intact when the disk grows and when the growth is cut off. When the Mac runs out of space, containers wait and go on by themselves | `disk.sh` |
| `changes` | An edit on the Mac is visible in the container at once, and none is lost | `changes.sh` |
| `stop` | A stop loses no data, even if the container was asleep. geckon waits for a container that is still writing | `stop.sh` |
| `names` | Sites in containers have addresses, `http://web.shop.localhost` and `https://`. They are not visible from outside the Mac | `names.sh` |
| `import` | `geckon import` copies images and volumes as they are and changes nothing in the source | `import.sh` |
| `engine` | When `dockerd` or `containerd` crashes, the containers go on working | `engine.sh` |
| `deaf` | geckon does not wait 10 seconds for a container that does not hear the request to stop. The others are not rushed | `deaf.sh` |
| `proxy` | Containers and Docker reach the internet through a company proxy. Docker trusts its certificate | `proxy.sh` |
| `comfort` | `geckon debug` opens a shell in a container, even if the image has none | `comfort.sh` |
| `update` | A new Docker is downloaded and installed, the data is intact. An interruption or a damaged package breaks nothing | `update.sh` |
| `return` | If the new Docker does not work, the previous one comes back, and geckon says why | `update.sh` |
| `memory` | With `lazy_memory=on` geckon without containers takes less memory on the Mac, and programs still get it intact. When the Mac is short of memory, Linux gives back the files it has cached | `memory.sh` |

These checks do not cut the power of the Mac. They kill the virtual machine instead.

## Other files

The helpers check nothing by themselves, a group calls them.

| File | What it does | Who calls it |
|---|---|---|
| `check.sh` | Runs the groups and counts the answers | `make check` and you |
| `server.sh` | Checks geckon for a server on Linux itself | you |
| `server.js` | A site, its visitors and a mail server | `server.sh` |
| `authority.js` | Gives certificates as Let's Encrypt does, and refuses some of them | `server.sh` |
| `use.sh` | Checks `geckon use`, `geckon https` and `geckon uninstall` | `make check` and GitHub |
| `install.sh` | Checks installing from the archive | GitHub and you |
| `dmg.sh` | Checks the disk image | GitHub and you |
| `private.sh` | Looks in the release archive and in the disk image for traces of whoever built them: name, email, home folder | `make dist` and `make dmg` |
| `bench.py` | Measures the speed of two Dockers in turn | you |
| `m1.c` | With this library any Mac behaves like an M1: the virtual machine gets fewer addresses | you |
| `steps.sh` | Interrupts the change of Docker before each of its steps. Runs in a container | `return` |
| `mirror.py` | Serves Alpine packages and, if told to, damages them or takes its time | `update` and `return` |
| `busy.py` | A program on the Mac that keeps writing and reads late | `network` |
| `crowd.py` | Opens a thousand connections at once | `network` |
| `hasty.py` | A client of a server that answers without reading the whole request | `network` |
| `network.js` | Sends random data there and back and compares it | `network` |
| `reset.js` | Sends its last data and breaks the connection | `network` |
| `changes.py` | Changes files on the Mac and compares them with what the container sees | `changes` |
| `files.js` | Does the same things in a Mac folder and on a Linux disk and compares the answers | `changes` |
| `both.js` | Edits one file both from the container and from the Mac | `changes` |
| `grow.js` | Adds to a file while somebody next to it reads its end | `folders` |
| `early.c` | Writes to a file while others read it and ask the Mac about it | `folders` |
| `twice.c` | Writes one page in two ways at once, the usual one and past the memory of Linux, and then through `mmap` | `folders` |
| `neighbor.js` | A rule of iptables in the middle of a stream between neighboring containers | `network` |
| `first.js` | Edits a file the very moment a program begins to watch it | `changes` |
| `lines.js` | Adds lines to a file that nobody closes | `changes` |
| `many.js` | Changes thousands of files at once | `changes` |
| `soon.js` | Changes a file and asks a port of the container right away | `changes` |
| `twice.js` | Changes one file several times in a row | `changes` |
| `nap.py` | A tab, a terminal and a patient client while the project sleeps | `idle` |
| `tab.js` | The server that this tab is connected to | `idle` |
| `gunicorn.js` | A program that a long sleep harms | `sleep` |
| `store.py` | Fills Redis and makes macOS forget a file, as after a night | `stop` |
| `names.js` | A site in a container and its visitor on the Mac | `names` |
| `proxy.js` | A company proxy that replaces the certificates of sites | `proxy` |
| `terminal.py` | A terminal window for `geckon debug` | `comfort` |
| `memory.js` | Takes memory and checks every page | `memory` |
| `wakes.js` | Two threads that keep waking each other | `docker` |
| `salvo.js` | Asks eight processes of a server at the same moment | `docker` |
| `intel/code.c` | What the translation of programs for Intel can get wrong | `intel` |
| `intel/signals.c` | Signals, threads and starting programs | `intel` |
| `intel/sleep.c` | Signals that come while a program sleeps | `intel` |
| `intel/library.c` | Three libraries that differ in one number | `intel` |
| `intel/page.c` | Prints a number that one page of the program computes | `intel` |
| `intel/trick.c` | Replaces this page without the file noticing | `intel` |
