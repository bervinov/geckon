# Changes

## Not released yet

- **geckon for a Linux server.** It puts idle projects to sleep next to the Docker that is already there, without a virtual
  machine, and the first request wakes them. It opens sites by their names, over http and, if you agree to the terms of Let's
  Encrypt, over https: it gets the certificates and renews them itself. It has to be built from the source so far, and
  `geckon deploy` is still to come. docs/server.md tells how to try it.

## 0.3.0

The first public release. geckon runs Docker containers on a Mac with Apple silicon in a small Linux virtual machine.
Projects that nobody uses fall asleep and give their memory back, and the next request wakes them. README.md says what
else it can do and what it cannot do yet.

Install it with the command from README.md. macOS stops an archive downloaded in a browser: the program is not signed
with an Apple certificate yet. This is an early version, tested on one Mac so far: keep backups of anything you cannot
recreate.

The versions before this one were not published. Added since the last of them:

- **A window and an icon in the menu bar.** They show your projects and containers, who is asleep and how much memory
  went back to the Mac, with a log and with buttons to start, stop, put to sleep and wake up. Close the window, and the
  app stays in the Dock. The installer puts `geckon.app` into `~/Applications`, `GECKON_APP=no` leaves it out. Everything
  still works from Terminal too.
- **The docker command comes with geckon.** If your Mac has no `docker`, Compose or buildx, or has them only as a part of
  another app such as OrbStack.app, `geckon use` brings Docker's own programs. So nothing else has to be installed, and you
  can remove that app. What you have from Homebrew stays.
- **https for the addresses of projects.** After `geckon https on` a project opens at `https://shop.localhost` as well.
  For this geckon makes a small certificate authority on your Mac. It can vouch only for `localhost` and names under it,
  and macOS asks for your password before it trusts it. `geckon https off` takes it back.
- **The proxy of macOS.** What Docker and containers open on ports 80 and 443 goes through the proxy from System
  Settings, with its exceptions and its automatic configuration (PAC). `proxy` in `~/.geckon/config` sets another one or
  turns this off.
- **Certificates of your organization.** If a gateway opens https traffic to check it, Docker now trusts the
  certificates that the administrator has put on the Mac. Programs in containers do not get them. `certificates` in
  `~/.geckon/config` names a file with other ones or turns this off.
- **Docker inside gets updates.** Each version of geckon looks once for a newer Docker and downloads it while your
  containers keep running. The next start switches to it. If the new one does not work, geckon brings the old one back and
  says why. `geckon update` does it right away, `update=off` turns the automatic download off.
- **A full Mac no longer breaks the disk of Linux.** Before, it became read-only when the Mac ran out of space, and only a
  restart helped. Now whatever containers write waits, and they go on by themselves as soon as there is some space again.
  `geckon status` and the window say so, and `geckon stop` does not wait for ever.
- **Memory for the Mac when it needs it.** Linux keeps files it has read, and after a big database that can be gigabytes.
  When macOS runs short of memory, geckon gives all of them back within seconds, not little by little.
- **Edits reach programs sooner.** geckon itself watches the files and folders that programs in containers watch, so Vite,
  nodemon and `node --watch` learn about an edit within a few milliseconds, even if the file stays open. Before, they
  waited for a service of macOS, which sometimes breaks and reports edits seconds late. When that happens, `geckon status`
  says so. `quick_edits=off` brings the old way back.
- **Faster images for Intel, if you ask for it.** With `intel=fex` in `~/.geckon/config` they run through FEX instead of
  QEMU, 32-bit programs too. Every start first tries FEX on a small program. If that fails, QEMU stays and the log says so.
  FEX is new here, so it is off until you turn it on.
- **Less memory without containers, if you ask for it.** With `lazy_memory=on` geckon takes about 200 MB less on a Mac
  with 24 GB while no container is running. It is new as well, so it is off until you turn it on.
- **A shell in any container.** `geckon debug CONTAINER` opens a shell with tools even if the image has none or its files
  are read-only. It leaves nothing behind in the container.
- **A shorter way for `fsync`** on macOS 27.0.1, except on a plain M1 or M2, so that databases in containers wait less for
  the disk. docs/speed.md says what we have checked and what we have not. `GECKON_NEAR=0 geckon start` turns it off until the
  next start.
- **Builds no longer stall on a busy Mac.** Linux gave out the locks of its kernel strictly in turn and waited for a
  processor that macOS had taken away. Now a lock goes to whoever is running. In our test, next to heavy work, a program
  that starts itself again and again did so 5,139 times a second instead of 127.
- **Quicker reads on a plain M1 or M2.** A small read from the disk of Linux no longer needs a request to geckon there. A
  random read of 4 KB took about 15 microseconds, hundreds on a busy Mac, and now takes about half of one. So it is for the
  first 50 GB of the disk or so, beyond them it takes about three. We have tried this only on an M4 Pro that pretends to be
  such a chip, not on a real one.
- **Quicker single pages of large files.** Some databases and search engines map their files into memory with `mmap`. For
  one page that was not in memory Linux used to read 8 MB of the file, now it reads 2, and a page comes in about 0.2 ms
  instead of 0.8. Reading a file in order is as fast as before.
- **Quicker `docker exec` and `docker run`.** Ordinary containers are now started by
  [crun](https://github.com/containers/crun), a program that does the same as runc and does it faster. Containers with
  special rights still go to runc, and so does one that crun could not start. `crun=off` gives everything back to runc.
- **Idle Redis takes less of the processor.** Ten times a second a Redis or Valkey that nobody talks to counts how much
  memory it has taken. Now it does so about once in ten seconds, until somebody talks to it. `used_memory` stays exact,
  other numbers in `INFO memory` of such a server may be up to ten seconds old. `quiet_redis=off` leaves Redis as it is.
- **A project whose programs talk all day takes less of the processor.** Each small question from one container to another
  woke two or three processors of the virtual machine. Now they stay on one as long as it has little to do.
  Eight clients that ask one Redis 250 times a second each took 11 % of a core instead of 20 %, and 23 % instead of
  59 % when every question is also written to the log of the container.
- **Containers talk to each other without the bridge.** TCP between containers on one network goes straight from one to
  the other. Rules of iptables inside a container work as before, even in the middle of a connection. The chains
  `FORWARD` and `DOCKER-USER` see only the first packets of each connection now. `quick_neighbors=off` sends everything
  through the bridge again.
- **The same name is looked up once.** geckon leaves its question to macOS open and hears from it when the address
  changes. Until then it answers a container that asks for the same name at once, for up to a minute.
- **Quicker large downloads into containers**, and quicker streams through `docker exec -i`, for example a dump of a
  database.
- **`docker stats --no-stream` answers in about 0.2 seconds** instead of one or two. `quick_stats=off` brings the long
  measurement back.
- **Large files get into folders of the Mac without an extra copy.** A write of 128 KB or more goes to the Mac straight
  from the program, or from the file that is being copied. Before, Linux first made a copy in its own memory.
- **A file that a container has changed itself stays in its memory.** Linux could not tell its own changes from those made
  on the Mac, and read the file anew after each of them. A database in a folder of the Mac felt it the most.
- **Quicker `rm -r`, `mkdir` and second looks** in folders of the Mac. Files are deleted in the background, but nothing
  leaves the virtual machine before they are gone. Linux does not ask the Mac first whether the name of a new folder is
  free. And after a break it still knows what is in your folders.
- **Memory of a program that has ended comes back at once**, not after ten seconds.
- **Less space on the Mac's disk.** The files with your images and with the memory of sleeping projects take up what is
  written in them. Before, macOS could fill the gaps in between with zeros.
- **A network disk cannot stop everything.** If its server does not answer any more, only the programs that use this disk
  wait for it, as they would on the Mac. Docker, other containers and other folders keep working, unless dozens of
  requests wait at once, and so does `geckon stop`. Checked with an NFS folder whose server had died, not yet with a real
  NAS.
- A new `sleep_after` works at once, without a restart. `geckon start` and `geckon status` name the lines of
  `~/.geckon/config` that change nothing, such as a misspelled setting.
- What a container mounts inside a folder shared with `rshared` is visible to the other containers, as on Linux.
- **A power failure in the middle of `docker pull`** no longer spoils the next one: the unfinished pieces are downloaded
  again. Before, Docker could refuse that image for up to eight hours with `unexpected commit digest`.
- If the disk of geckon is damaged, the message names the page that says what to do.
