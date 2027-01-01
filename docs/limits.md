# Limits

[geckon](../README.md) · [All pages](README.md)

This is an early version, tested on one Mac so far: M4 Pro, 24 GB. Keep backups of anything you cannot recreate.

[Mac and Linux](#mac-and-linux) · [Network](#network) · [Disk and files](#disk-and-files) · [Speed on a busy Mac and on battery](#speed-on-a-busy-mac-and-on-battery) · [Stopping](#stopping) · [Sleep](#sleep)

## Mac and Linux

- **Mac.** Apple silicon only. We have tried it on an M4 Pro and on no other chip.
- **macOS.** 15 or later. Containers have run on macOS 27 only. On 15 and 26 we have started just the program and its window, on GitHub's Macs, which cannot run a virtual machine.
- **A plain M1 or M2** (not Pro, Max or Ultra) has too few address bits to show Linux the whole disk. Linux sees the first 50 GB or so and reads 4 KB from there in about half a microsecond, beyond them in about three. The [short way for `fsync`](speed.md#about-fsync) is off, because we have not tried it there, so databases wait longer at every commit. We have only imitated such a chip on our M4 Pro so far, the numbers are from there too.
- **Intel images** (`linux/amd64`) run through QEMU, which is slow. [`intel=fex`](settings.md#images-for-intel) is faster, but new, so it is off until you ask for it.
- **No Kubernetes, no Linux machines, no graphics processor in containers.**
- **Files of volumes** are not visible in Finder. To look inside: `docker run --rm -it -v VOLUME:/data alpine`. To copy files out of a container: `docker cp`.
- **Start at login.** With `geckon autostart on`, geckon runs as a macOS service with permissions of its own: macOS may ask whether it can use the local network, other disks and folders such as Documents or Desktop. Say yes, or containers will not reach other computers in your network or projects in those places.

## Network

- **Ports** are reachable from this Mac only, until you turn on [`lan`](addresses.md#from-your-phone). TCP ports below 1024, like 80 for the `*.localhost` addresses, look open from outside, but geckon closes such connections at once. UDP ports below 1024 open only with `lan=on`. A container with `network_mode: host` gets its TCP ports on the Mac, but not the UDP ones. [More about ports](addresses.md#ports).
- **The address of a container.** The Mac cannot reach a container at its own address, such as `172.17.0.2`. Publish a port, or open a website in a container at [`http://NAME.localhost`](addresses.md#addresses-without-ports).
- **A port on another address.** A port published as `-p 127.0.0.2:3000:3000` does not answer. Write `127.0.0.1` or no address at all.
- **IPv6** does not work inside containers.
- **Rules between containers.** Once two containers on one network are connected, TCP between them goes past the bridge. The chains `FORWARD` and `DOCKER-USER` still decide whether a connection may begin, but a rule added there later does not stop one that is already open, and their counters hardly grow. Rules inside a container work as usual. [`quick_neighbors=off`](settings.md#settings) sends everything through the bridge again.
- **Office networks.** geckon uses the [proxy](settings.md#a-proxy) of macOS for ports 80 and 443, other ports go straight. If this proxy itself goes out through a container of geckon, set `proxy=off`, or connections go round in a circle. If your office opens https traffic to check it, Docker trusts the [certificates](settings.md#certificates-of-your-organization) that the administrator has put on the Mac, but programs in containers do not.
- **Hundreds of connections at once.** macOS keeps at most 128 connections to a port waiting to be accepted and may reset the rest. A plain server on the Mac without geckon loses them too. geckon takes connections out of this queue on a separate real-time thread. In our test on an M4 Pro it lost none of 60,000 connections to a port of a container, opened 1,000 at a time: 30 bursts during ordinary work on the Mac and 30 while 24 programs kept all 12 cores busy. Of 3,000 connections to a `.localhost` address, in three bursts of 1,000, none was lost either. We have not tried more than 1,000 at once, so run heavier load tests from a container next to the service.
- **If the virtual machine is killed.** When it crashes or is killed in the middle of an answer, the program on the Mac sees `connection reset`, so a cut answer does not pass for a whole one. But some programs see neither an error nor an end, and wait until they send something or check the connection by themselves. In our tests that happened to 7 of 1,520 connections when the programs read without a stop, and to 20 of 72 when a program had not read anything yet and began at the very moment the virtual machine died (150 ms later: 2 of 60). A download that is still running at `geckon stop` is reset too.

## Disk and files

- **Disk.** All images, containers and volumes together can take up to 64 GB, or up to 2048 GB with [`disk_gb`](settings.md#settings). On the Mac the disk takes only as much space as there is data on it, and space that you free goes back to the Mac. Only the limit itself cannot be lowered again. Our shortcut covers the first 511 GB of the disk: small reads of data that lies beyond them and is not in memory yet take many times longer.
- **SQLite.** With its default journal, every insert in a transaction of its own takes about 1.7 ms when the database is inside a container: SQLite creates a small file and waits for the drive each time. Put many inserts into one transaction, or use `PRAGMA journal_mode=WAL`.
- **One file, two sides.** Do not write to one SQLite database in a Mac folder from a container and from the Mac at the same time: it [can be damaged](files.md#one-file-two-sides).
- **Network disks.** If the server of an SMB or NFS disk disappears, the programs that use this disk wait until it is back or the disk is unmounted, as they would on the Mac. Everything else keeps working while only a few requests wait. With 16 of them other network disks wait too, and with several dozen `fsync` and big reads may stop in all Mac folders. We tried this with an NFS server that had died, not with a real NAS yet.
- **A power cut.** A database should survive it intact, but its last moments may be lost: [about fsync](speed.md#about-fsync).
- **If geckon itself is killed** with `kill -9` while a container deletes many files in a Mac folder, up to 32 files that it has already reported as deleted may stay on the Mac.
- **Backups.** Time Machine copies your images and volumes in `~/.geckon` too, and they can be large. To leave them out: `tmutil addexclusion ~/.geckon`.

## Speed on a busy Mac and on battery

- **A busy Mac.** When other programs keep the processor busy, containers share it with them and get slower. Work that starts many processes, as a build does, no longer stalls there: [what we changed and measured](speed.md#on-a-busy-mac). The price: several threads of one program that only take memory and give it back are 9 to 14 % slower.
- **On battery.** What your containers do by themselves, while nobody on this Mac waits for an answer, starts on the efficiency cores when the Mac runs on battery. Short pieces of such work take longer there. After about a tenth of a second of steady work macOS moves it to the performance cores by itself.

| | on the efficiency cores | instead of |
|---|---|---|
| a container answers its neighbor | 8.2 µs | 2.3 µs |
| a program starts | 170 µs | 106 µs |
| a thread wakes up after a pause of 2 ms | 32 µs | 3.5 µs |

*Measured on mains power, with this part of geckon turned off.*

## Stopping

A program that cannot hear the request to stop (Node, Python or `sh` without a SIGTERM handler of its own) is killed at once and not after 10 seconds, by `docker stop` and by `geckon stop` alike.

geckon waits as Docker does

- if the project has been visited in the last 10 seconds through a port, by its address or through `docker exec`;
- if the program itself had a connection to the internet or to your Mac in that time.

When several containers stop together, such a program waits for the others that are still finishing, and if one of them gives it work meanwhile, it gets its 10 seconds.

Work that reached the program in another way (a file edited in a Mac folder, a shared volume, Portainer, a tunnel in a neighboring container) is not visible to geckon and may be cut short. The program may not have time to save the last thing a neighbor gave it if that went through a shared volume, or through a queue or a database that is being stopped as well. On a very busy Mac it may also simply arrive too late.

To make such a program wait as in plain Docker, give it `stop_grace_period: 10s` or use `docker stop -t 10`.

How `geckon stop` stops projects that are asleep: [if you stop a sleeping project](sleep.md#if-you-stop-a-sleeping-project).

## Sleep

- A request from another container straight to its internal address does not wake a sleeping project.
- Projects behind one common web server sleep and wake together, for example [all sites of DDEV](moving.md#tools-that-start-containers-themselves).
- geckon cannot recognize a timer hidden inside your own program, or a job that a queue should start an hour from now: use the [label](sleep.md#labels).
- While a container on the `host` network is running, [nothing falls asleep on its own](sleep.md#containers-that-keep-other-projects-awake).
- The memory of a sleeping project is stored in `~/.geckon` and is not encrypted by geckon. FileVault covers it if you have it on.
