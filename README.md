<p align="center"><picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/img/logo.dark.svg">
  <img alt="" src="docs/img/logo.light.svg" width="130">
</picture></p>

<h1 align="center">geckon</h1>

<p align="center">Runs your Docker containers on a Mac with Apple silicon.<br><b>Leave all your projects up: the ones you are not using go to sleep and give their memory back, and the next request wakes them.</b></p>

<p align="center"><picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/img/hero.dark.svg">
  <img alt="Four projects are up. A request to shop.localhost has woken shop. The other three are asleep, their memory is on disk." src="docs/img/hero.light.svg" width="800">
</picture></p>

You probably keep several projects up and work on one. The others hold memory all day. When a project has not been used for 15 minutes, geckon freezes it and moves nearly all of its memory to disk. The next request wakes it. Nothing is restarted, so whatever the programs kept in memory is still there.

Four sample projects take **2,704 MB** awake, **795 MB** asleep and **954 MB** when one of them is in use again. Here is that run, only the waiting is cut out:

<p align="center"><img alt="Recording in Terminal: four projects are up and take 2,704 MB. They fall asleep, 795 MB is left. A request to shop.localhost is answered in 0.25 s, and only that project is awake again." src="docs/demo.svg" width="760"></p>

After a long sleep the first answer takes 0.15-0.5 s, on a very busy Mac usually 2 s, 6 s at worst. *[How we measured](docs/sleep.md#how-long-the-first-answer-takes): on one Mac (M4 Pro, 24 GB, macOS 27.0.1), in December 2026.*

Free and open source. Inside is the regular Docker Engine in a small Linux VM, so the `docker` command and Compose [work as usual](docs/moving.md#what-works-as-usual). The kernel is Linux 7.3.11 with [our own changes](guest/modules/README.md).

> **This is an early version**, tested on one Mac so far (M4 Pro, 24 GB, macOS 27). It should run on any other Mac with Apple silicon, and on macOS 15 and 26, but nobody has run containers there yet. Keep backups of anything you cannot recreate. If something breaks, [here is what to do](#if-something-does-not-work).

[All pages](docs/README.md): [install](docs/install.md) · [moving from another Docker](docs/moving.md) · [the window](docs/window.md) · [sleep](docs/sleep.md) · [files on your Mac](docs/files.md) · [inside a container](docs/inside.md) · [addresses, https and phone](docs/addresses.md) · [commands and settings](docs/settings.md) · [speed](docs/speed.md) · [comparison](docs/comparison.md) · [limits](docs/limits.md) · [if something does not work](docs/troubleshooting.md) · [a Linux server](docs/server.md)

## Install

You need Apple silicon (M1 or later), macOS 15 or later and 3 GB of free disk space. No administrator password. You can try it next to the Docker you have now: geckon keeps its own data and leaves the rest alone.

**[Download geckon.dmg](https://github.com/bervinov/geckon/releases/latest/download/geckon.dmg)** (36 MB), drag the app to Applications and open it there. Press **Start**, then **Set up docker**. Now open a new Terminal window:

```sh
docker compose up -d   # in your project, as usual
```

**Or do the same in Terminal:**

```sh
curl -fsSL https://raw.githubusercontent.com/bervinov/geckon/main/install.sh | sh
export PATH="$HOME/.local/bin:$PATH"
geckon start
geckon use             # point the docker command to geckon
```

- **Is the project running in another Docker now?** Stop it there first, with `docker compose stop` in its folder: two Dockers cannot open the same port, and you would go on seeing the old one. If it has data there, [copy it](docs/moving.md) before you start it here.
- **No `docker` command yet?** geckon brings it, with Compose and buildx: [Docker's own programs](docs/install.md#the-docker-command), 110 MB. It does the same if yours is a part of another app and would be gone together with it.
- **A new window says `command not found: geckon`?** Run once: `echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.zshrc`.

**The first five minutes.** Open your site as usual, or at `http://shop.localhost` if the project is called `shop`. It can be `https://` too, [here is how](docs/addresses.md#https). Then leave it alone for 15 minutes, or do not wait:

```sh
geckon sleep shop       # put it to sleep now, then open the site again
geckon status           # memory, ports, addresses, who is asleep and why the others are not
geckon debug shop-db-1  # a shell with tools inside a container, even if it has none of its own
geckon autostart on     # start at login: after a restart of the Mac geckon is off
geckon use off          # point docker back to where it was
```

[The window](docs/window.md) and the icon in the menu bar show who is asleep and how much memory came back. If you installed geckon in Terminal, open it with `open ~/Applications/geckon.app`.

<p align="center"><picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/img/window.dark.png">
  <img alt="The window of geckon: the list of projects and who is asleep, the switch and the memory in use, and the containers of the project shop with their log." src="docs/img/window.light.png" width="800">
</picture></p>

*The projects and numbers in this picture are made up.*

## How it works

<p align="center"><picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/img/parts.dark.svg">
  <img alt="docker sends commands to the geckon process, which puts projects to sleep and wakes them. Requests from the browser and files from your folders go straight to the virtual machine. Linux and Docker Engine with your projects run in it, images and data are in one file." src="docs/img/parts.light.svg" width="600">
</picture></p>

geckon is two processes on your Mac. One takes the commands of `docker`, opens the ports and decides who sleeps. The other is the virtual machine with Linux and Docker Engine. Its data is in `~/.geckon`, and it needs no administrator rights. What each part is made of: [architecture](docs/architecture.md).

## Sleep

Real geckos mostly have no eyelids and sleep with their eyes open. The one in your menu bar closes them while a project is asleep, but the ports and addresses of that project stay open.

<p align="center"><picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/img/wake.dark.svg">
  <img alt="A request comes to a sleeping project. geckon holds it while memory comes back from disk. The same programs answer it and go on from the same place." src="docs/img/wake.light.svg" width="600">
</picture></p>

- A project is a Compose project or a single container. It falls asleep after 15 minutes without use, if it is not busy on its own: bots, tunnels and schedules keep running. `geckon status` names the reason.
- A request to its port or address wakes it, and so do `docker exec`, `docker compose` and an edit of its files on the Mac.
- `docker stop` and `geckon stop` first bring its memory back, so databases have time to save their data.
- geckon cannot recognize a timer hidden inside your own program. Keep such a project awake with the label `geckon.sleep: "off"`.
- So far we have tried sleep only on projects that we put together ourselves. If yours does not fall asleep, or does not wake up the way it was, please tell us.

The rules, the labels and the exceptions: [sleep](docs/sleep.md).

## Comparison and speed

| | Price at work | Source | A running project sleeps on its own | Intel images | Window · Kubernetes |
|---|---|---|---|---|---|
| **geckon** | free | open | **yes, and wakes on a request** | QEMU, slow, or FEX, new and off by default | yes · no |
| OrbStack | $96 a year per user | closed | no, only while the Mac itself sleeps | Rosetta | yes · yes |
| Docker Desktop | free under 250 employees and $10M revenue, then from $15 a month per user | closed | no, the VM stops when no container is running | Rosetta, but not with Docker VMM | yes · yes |
| lighter | free | open | not found | Rosetta | no · with kind |
| Colima | free | open | no | Rosetta, with a flag | no · yes |
| napbox, without Docker | free | visible, FSL license | yes, wakes on a request, but starts the services again | Rosetta | no · no |

"Not found": we looked on the pages of that program and did not see it. OrbStack and lighter: 26 December 2026, the others: 24 December. [Seven more programs, and where all this comes from](docs/comparison.md).

**Choose something else** if you need Kubernetes, Linux machines or the graphics processor of the Mac in a container. OrbStack [has all three](docs/comparison.md#what-orbstack-has-and-geckon-does-not). lighter is free and open too, and [has the graphics processor, Rosetta and more](docs/comparison.md#what-lighter-has-and-geckon-does-not).

A request to a published port and back takes 31.3 µs, and 27.2 µs on the Mac itself without a VM. PostgreSQL does 15,026 transactions a second for 8 clients, `docker run --rm` takes 97.5 ms. The whole table, what geckon does to your battery and a script to compare it with your Docker: [speed](docs/speed.md).

**About `fsync`.** geckon keeps the order of writes, but does not wait until the drive empties its own cache: after a power cut a database should stay intact, but its last moments may be lost. On macOS 27.0.1 it takes a short way: the barrier that keeps the order stands on a small file next to the disk. Apple does not promise in its documentation that this is enough, so on other versions geckon takes the usual way. Nobody has really pulled the plug yet. [What we checked, and how to turn the short way off](docs/speed.md#about-fsync).

## Limits

- Apple silicon only, and tried only on an M4 Pro so far.
- On a plain M1 or M2 (not Pro, Max or Ultra) a database waits longer for `fsync`: the short way is off there. We have only imitated such a chip so far.
- Intel images run through QEMU, which is slow. [`intel=fex`](docs/settings.md#images-for-intel) was 1.7-6.9 times faster in our tests, but the very first start of Node or Java is slower with it. Of the 19 images we compared, 18 behaved the same with both; in the very old CentOS 6 `rpm` sometimes crashes with QEMU. It is new, so it is off until you ask for it.
- No Kubernetes, no Linux machines, no graphics processor in containers, no files of volumes in Finder. IPv6 does not work inside containers.
- Ports are reachable from this Mac only, until you turn on [`lan`](docs/addresses.md#from-your-phone). The Mac cannot reach a container at its own address, only through a port or at `NAME.localhost`.
- Images, containers and volumes together take up to 64 GB. You can [raise](docs/settings.md#settings) this limit, but not lower it again.
- In an office network Docker uses the [proxy](docs/settings.md#a-proxy) and the [certificates](docs/settings.md#certificates-of-your-organization) of your Mac, programs in containers only the proxy.
- A program that cannot stop on a signal (Node or Python without a SIGTERM handler) is stopped at once, not after 10 seconds, if nobody has used it in that time.
- Do not write to one SQLite database in a Mac folder from a container and from the Mac at the same time: it can be damaged.
- A request from another container straight to its internal address does not wake a sleeping project.

[All limits, with details and what to do about them](docs/limits.md).

**What geckon sends.** No statistics. Once for each version of its own, geckon asks the package mirror of Alpine Linux whether there is a newer Docker, and downloads it. `update=off` [turns this off](docs/install.md#docker-inside). What is protected and what is not: [SECURITY.md](SECURITY.md).

## If something does not work

1. `geckon status` says which ports could not be opened and why a project stays awake.
2. The log is `~/.geckon/geckon.log`. The log of the previous run is next to it, `geckon.old.log`.
3. `geckon stop && geckon start` restarts Linux and Docker. Images, volumes and containers stay.
4. If you have to go on working right now, go back to the Docker you had before: `geckon stop`, then `geckon use off`, and start your project there.

More: [Docker crashed, no space left, how to report a bug](docs/troubleshooting.md) · [If the disk is damaged](docs/troubleshooting.md#if-the-disk-is-damaged) · [Uninstall](docs/install.md#uninstall): `geckon uninstall`

## How this was built

Most of the code, tests and documentation here was written by Claude, an AI model made by Anthropic, in December 2026. The gecko was drawn by Gemini, an AI model made by Google. One person set the goal and the rules, chose what to build and what to leave out, and decides what gets released. Since December 27 that person has kept all of their own projects, 31 containers, in geckon on one Mac, but has not read all of the code.

So please do not take anything here on trust. You can repeat about 480 checks in virtual machines with `make check`, the random test of the Mac folders with `cargo test` and the speed table with `python3 tests/bench.py geckon mac`. The simulated disk errors and the long runs under load are not in this repository yet. Our own part is about 15,000 lines of Rust, 2,000 of Swift for the window and 4,400 of C for Linux, not counting tests, comments and blank lines. We also change other people's code: about 3,200 lines in libkrun, its disk included ([what and why](vendor/README.md)), 2,500 in the Linux kernel ([what and at what price](guest/modules/README.md)) and 2,700 in FEX.

**Help is welcome.** The most useful thing now is a report from a Mac that is not ours: another chip, 8 GB of memory, your own projects. [CONTRIBUTING.md](CONTRIBUTING.md) explains how to build geckon and where things are.

## License

Apache-2.0, except the changes to the Linux kernel in `guest/modules`, which stay under GPL-2.0. The archive also carries Linux (GPL-2.0), libkrun (Apache-2.0) and other programs under their own licenses, all listed in [THIRD_PARTY.md](THIRD_PARTY.md). The source code of the GPL parts, our kernel included, is published in the same release.

geckon is not affiliated with Docker, Inc., Orbital Labs or Apple. Docker is a trademark of Docker, Inc.
