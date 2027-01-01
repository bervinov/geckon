# Commands and settings

[geckon](../README.md) · [All pages](README.md)

[Commands](#commands) · [Settings](#settings) · [Images for Intel](#images-for-intel) · [A proxy](#a-proxy) · [Certificates](#certificates-of-your-organization) · [Docker itself](#settings-of-docker-itself) · [One container](#settings-of-one-container) · [One start](#for-one-start)

## Commands

| Command | What it does |
|---|---|
| `geckon start` | starts Linux and Docker: 0.7 s. The first time it also downloads Docker: about 9 s here, longer on a slow connection |
| `geckon stop` | stops the containers and frees the memory |
| `geckon status` | memory, CPU, ports, who is asleep and why the others are not. `--json` for programs |
| `geckon sleep PROJECT`, `geckon wake PROJECT` | put a project to [sleep](sleep.md) or wake it yourself |
| `geckon autostart on`, `off` | start [at login](install.md#after-you-restart-the-mac) |
| `geckon https on`, `off` | [`https://`](addresses.md#https) for the addresses of containers |
| `geckon use`, `geckon use off` | point the `docker` command to geckon, or back to where it was. If there is none, `geckon use` [brings it](install.md#the-docker-command) |
| `geckon import` | copy images and volumes [from another Docker](moving.md) |
| `geckon debug CONTAINER` | [a shell with tools](inside.md) in any running container, or one command in it |
| `geckon update` | download the latest [Docker](install.md#docker-inside) now, the next start switches to it |
| `geckon uninstall` | [remove geckon](install.md#uninstall) from this Mac |
| `geckon version` | the version, for bug reports |

## Settings

You do not need any at first. To change something, create the file `~/.geckon/config` and write only that into it, one setting per line, for example:

```
sleep_after=1800
lan=on
```

Then run `geckon stop` and `geckon start`. A new `sleep_after` works at once.

A line that changes nothing, such as a misspelled name, does not keep geckon from starting: `geckon start` and `geckon status` name it and tell you what you may have meant.

| Setting | Without the file | What it is |
|---|---|---|
| `sleep_after` | `900` | seconds without use before a project falls asleep, `0` to sleep only when you say so |
| `memory_mb` | half | the most memory the VM can take, without this setting half of what the Mac has. Each GB of this limit takes about 20 MB by itself |
| `disk_gb` | `64` | how much images, containers and volumes can take together, up to `2048`. The disk grows at the next start with everything on it. If the Mac runs out of space meanwhile, the disk stays intact and finishes growing when there is some again, or at a later start. It cannot shrink |
| `cpus` | all | how many cores containers can use |
| `names_port` | `80` | the port for the [`*.localhost` addresses](addresses.md), `0` to turn them off |
| `https_port` | `443` | the same for [https](addresses.md#https) |
| `lan` | `off` | `on` opens published ports to your local network, see [From your phone](addresses.md#from-your-phone) |
| `proxy` | as macOS | `off` or the address of a [proxy](#a-proxy) |
| `certificates` | those that the administrator of this Mac trusts | `off`, or a file with [other ones](#certificates-of-your-organization) |
| `intel` | `qemu` | `fex` runs [images for Intel](#images-for-intel) faster |
| `lazy_memory` | `off` | `on` makes geckon without containers take less memory: about 200 MB less on a Mac with 24 GB, about 60 MB less on one with 8 GB. It is new, so for now it is off |
| `update` | `on` | `off` if geckon should not look for a new [Docker](install.md#docker-inside) by itself |
| `quick_ps` | `on` | when no container and no image has changed since the last `docker ps`, geckon answers the next one itself, `off` to ask Docker every time |
| `quick_edits` | `on` | geckon itself watches the files that programs in containers watch, so they learn about [an edit](files.md#an-edit-is-there-before-the-next-request) sooner, `off` to wait until macOS reports it |
| `quick_stats` | `on` | `docker stats --no-stream` answers in about 0.2 seconds: the load of the processor is measured over that time and not over a whole second, `off` to measure it as Docker does |
| `quick_neighbors` | `on` | containers on one network hand TCP straight to each other, past the bridge. Rules of iptables inside a container work as usual, but the chains `FORWARD` and `DOCKER-USER` see only the first packets of a connection. `off` to send everything through the bridge |
| `crun` | `on` | ordinary containers are started by [crun](https://github.com/containers/crun), which does the same as runc and does it faster, and special ones such as `--privileged` by runc. `off` to start all of them with runc |
| `quiet_redis` | `on` | a Redis or Valkey that nobody talks to counts its memory about once in 10 seconds instead of ten times a second, so many idle ones take less of the processor. `INFO memory` of such a server may be up to 10 seconds old, `used_memory` is always exact. `off` to leave Redis as it is |

## Images for Intel

Containers for `linux/amd64` run through QEMU. With `intel=fex` they run through [FEX](https://github.com/FEX-Emu/FEX). It is faster, but new in geckon, so it is off until you ask for it. It also runs 32-bit programs.

Whole `docker run` commands with Node, Python and Java and a build with gcc took 1.7 to 6.9 times less time than with QEMU. Commands that do next to nothing took the same. *On an M4 Pro with macOS 27.0.1, 26 December 2026. The Mac was very busy with other work, so look at the ratio and not at how long your own programs will take.*

FEX translates what every command starts with, such as the C library, once, and then all containers share the translation. So the first starts of a new image are slower than the next ones, and the very first start of a large program such as Node or Java is slower than with QEMU, in our tests up to four times. The translations are on the disk of Linux and take at most 1 GB, geckon removes the oldest by itself.

We ran the same commands in 19 images both ways and compared all they printed, except times and process numbers: 18 behaved the same. In CentOS 6 `rpm` crashed with QEMU in one run out of four and never in 200 runs with FEX: QEMU has a bug in the way programs of that age ask for the time. Two more images did not finish in 100 seconds, so there is nothing to compare: RabbitMQ with QEMU, headless Chrome with either.

We have tried all this only on an M4 Pro with macOS 27. FEX needs a processor that can keep the order of writes to memory as Intel does. If yours cannot, geckon stays with QEMU, even with `intel=fex`. Microsoft SQL Server and Oracle are not tried with FEX.

If a program does not behave as it should with FEX, run it through QEMU with `docker run -e GECKON_X86=qemu ...` and please [tell us](troubleshooting.md#how-to-report-a-bug). Debuggers and `strace` work with neither of the two.

## A proxy

If macOS goes to the internet through a proxy, containers use it too, and so do `docker pull` and the first start. You do not have to set anything in Docker or in the containers. geckon takes the proxy, its exceptions and the automatic configuration (PAC) from System Settings.

- This is for what containers open on ports 80 and 443. Other ports go straight.
- **A proxy with a password.** macOS keeps the password in your keychain, and geckon does not read it there. Write the whole address into `~/.geckon/config`, HTTP or SOCKS5: `proxy=http://name:password@proxy.example.com:3128`. The password is then in this file as plain text, other users of the Mac cannot open the folder.
- **Without the proxy:** `proxy=off`.
- **Not supported:** proxies that ask for NTLM or Kerberos.
- The proxy may run on this Mac, at `127.0.0.1`. It is also fine if only the proxy can find the addresses of names on the internet, and the Mac cannot.
- **A proxy in a container of geckon** serves the Mac, but not the containers: they and Docker go past it, straight, or it would become a proxy for itself. If a proxy on your Mac goes out through one in a container, geckon cannot notice that. Then set `proxy=off`.
- If the server with the automatic configuration does not answer, outside the office for example, a connection waits for it for up to 20 s. For the next minute geckon does not ask it and does without.
- When the proxy does not answer or refuses, a container sees only a broken connection. The reason is in `~/.geckon/geckon.log`.

So far we have tried this with an address in `proxy=`. The proxy from System Settings, its exceptions and PAC have only passed our unit tests, and nobody has changed them yet while geckon was running. If something goes wrong after such a change, run `geckon stop && geckon start`.

## Certificates of your organization

In some offices a gateway opens https traffic to check it and signs it with a certificate of its own. The Mac trusts that certificate because the administrator has set it up. geckon passes such certificates on to Docker, so `docker pull` and the first start work there too. It does not pass on what you have trusted yourself.

- **Containers do not get them.** Every image has a list of its own. Add the certificate in the way that the image describes. In an image based on Alpine this puts yours in place of the whole list: `-v /path/to/file.pem:/etc/ssl/certs/ca-certificates.crt:ro`. The tools of [`geckon debug`](inside.md) know these certificates.
- **Others instead of these:** `certificates=/path/to/file.pem` in `~/.geckon/config`. **None:** `certificates=off`.
- A change works after `geckon stop` and `geckon start`. `~/.geckon/geckon.log` says how many certificates Docker got.

So far we have tried this with a file in `certificates=`, not yet on a Mac that an organization manages.

## Settings of Docker itself

Registry mirrors and registries without HTTPS go into `~/.geckon/daemon.json` in [Docker's format](https://docs.docker.com/reference/cli/dockerd/#daemon-configuration-file).

## Settings of one container

They are labels in your compose file:

| Label | What it does |
|---|---|
| `geckon.sleep: "off"` | the project does not fall asleep, see [Labels](sleep.md#labels) |
| `geckon.sleep: "on"` | the container may be frozen whatever it is busy with |
| `geckon.port: "3000"` | the port for its [address](addresses.md#addresses-without-ports), `"off"` for no address |

## For one start

Two switches turn off something that geckon does for [speed](speed.md). They last until the next start:

```sh
geckon stop
GECKON_DUE=0 GECKON_NEAR=0 geckon start    # leave out the one you do not need
```

- `GECKON_DUE=0`: geckon does not ask macOS for the performance cores, see [The first answer when nobody has used the port](speed.md#the-first-answer-when-nobody-has-used-the-port).
- `GECKON_NEAR=0`: geckon does not take the short way to `fsync`, see [About fsync](speed.md#about-fsync).
