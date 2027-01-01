<p align="center"><picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/img/logo.dark.svg">
  <img alt="" src="docs/img/logo.light.svg" width="110">
</picture></p>

<h1 align="center">geckon</h1>

<p align="center"><b>Leave all your Docker projects up. The idle ones sleep and give their memory back.</b><br>
The next request wakes them, and they go on from the same place.<br>
A free, open-source alternative to Docker Desktop and OrbStack for Macs with Apple silicon.</p>

<p align="center"><a href="https://github.com/bervinov/geckon/releases/latest/download/geckon.dmg"><picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/img/download.dark.svg">
  <img alt="Download for Mac" src="docs/img/download.light.svg" width="220">
</picture></a></p>

<p align="center"><a href="https://github.com/bervinov/geckon/releases/latest"><img alt="The newest version of geckon" src="https://img.shields.io/github/v/release/bervinov/geckon?filter=v*&amp;label=version&amp;labelColor=33363F&amp;color=565A64"></a> <a href="LICENSE"><img alt="License: Apache-2.0" src="https://img.shields.io/badge/license-Apache--2.0-565A64?labelColor=33363F"></a> <a href="#install"><img alt="macOS 15 or later, Apple silicon" src="https://img.shields.io/badge/macOS-15%2B,_Apple_silicon-565A64?labelColor=33363F"></a></p>

<p align="center"><a href="https://geckon.io"><b>geckon.io</b></a> · <a href="#install">Install</a> · <a href="docs/README.md">Docs</a> · <a href="#comparison">Comparison</a> · <a href="#limits">Limits</a> · <a href="CHANGELOG.md">What is new</a></p>

<p align="center">English · <a href="docs/i18n/README.zh-CN.md">简体中文</a> · <a href="docs/i18n/README.ja.md">日本語</a> · <a href="docs/i18n/README.ko.md">한국어</a> · <a href="docs/i18n/README.ru.md">Русский</a></p>

<p align="center"><picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/img/hero.dark.svg">
  <img alt="Four projects are up. A request to shop.localhost has woken shop. The other three are asleep, their memory is on disk." src="docs/img/hero.light.svg" width="800">
</picture></p>

| 2,704 → 795 MB | 0.15-0.5 s | 35 MB | $0 |
|:---:|:---:|:---:|:---:|
| four sample projects, awake and asleep | the first answer after a long sleep | the whole app to download | at home and at work |

*[Measured](docs/sleep.md#how-long-the-first-answer-takes) on one Mac (M4 Pro, 24 GB, macOS 27.0.1) in December 2026. On a very busy Mac the first answer usually takes 2 s, 6 s at worst.*

## Why

You probably keep several projects up and work on one. The others hold memory all day. When a project has not been used for 15 minutes, geckon freezes it and moves nearly all of its memory to disk. The next request wakes it. Nothing is restarted, so whatever the programs kept in memory is still there.

Here is such a run, only the waiting is cut out. With one of the four projects in use again they take 954 MB:

<p align="center"><img alt="Recording in Terminal: four projects are up and take 2,704 MB. They fall asleep, 795 MB is left. A request to shop.localhost is answered in 0.25 s, and only that project is awake again." src="docs/demo.svg" width="760"></p>

## Install

**[Download geckon.dmg](https://github.com/bervinov/geckon/releases/latest/download/geckon.dmg)**, drag the app to Applications and open it there. Press **Start**, then **Set up docker**. Now open a new Terminal window:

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

You need Apple silicon (M1 or later), macOS 15 or later and 3 GB of free disk space. No administrator password, no account. You can try it next to the Docker you have now: geckon keeps its own data and leaves the rest alone.

> **This is an early version**, tested on one Mac so far (M4 Pro, 24 GB, macOS 27). It should run on any other Mac with Apple silicon, and on macOS 15 and 26, but nobody has run containers there yet. Keep backups of anything you cannot recreate.

- **Is the project running in another Docker now?** Stop it there first, with `docker compose stop` in its folder: two Dockers cannot open the same port. If it has data there, [copy it](docs/moving.md) before you start it here.
- **No `docker` command yet?** geckon brings it, with Compose and buildx: [Docker's own programs](docs/install.md#the-docker-command), 110 MB.
- **A new window says `command not found: geckon`?** Run once: `echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.zshrc`.

Then open your site as usual, or at `http://shop.localhost` if the project is called `shop`, and leave it alone for 15 minutes. Or do not wait:

```sh
geckon sleep shop       # put it to sleep now, then open the site again
geckon status           # memory, ports, addresses, who is asleep and why the others are not
geckon autostart on     # start at login: after a restart of the Mac geckon is off
geckon use off          # point docker back to where it was
```

## What you get

- **Projects that sleep one by one.** A request to a port or an address wakes a project, and so do `docker exec`, `docker compose` and an edit of its files. Bots, tunnels and schedules keep running. [Sleep](docs/sleep.md)
- **The same `docker`.** Inside is the regular Docker Engine in a small Linux VM, so the `docker` command and Compose [work as usual](docs/moving.md#what-works-as-usual).
- **Addresses instead of port numbers.** `http://shop.localhost` opens the project `shop`. It can be [`https://`](docs/addresses.md#https) too, and you can open it [on your phone](docs/addresses.md#from-your-phone).
- **Fresh files.** Save a file on the Mac, and the very next request gets the new one, with [five exceptions](docs/files.md#an-edit-is-there-before-the-next-request).
- **A shell in any container.** [`geckon debug`](docs/inside.md) brings its own tools, even if the image has none.
- **A window, if you want one.** It and the icon in the menu bar show who is asleep, the logs and how much memory came back. [The window](docs/window.md). If you installed geckon in Terminal: `open ~/Applications/geckon.app`
- **No statistics.** What geckon does ask the internet for, and how to turn it off: [Docker inside](docs/install.md#docker-inside). What is protected and what is not: [SECURITY.md](SECURITY.md).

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

geckon is two processes on your Mac. One takes the commands of `docker`, opens the ports and decides who sleeps. The other is the virtual machine with Linux, with [our own changes](guest/modules/README.md) to its kernel, and Docker Engine. Its data is in `~/.geckon`. What each part is made of: [architecture](docs/architecture.md).

Real geckos mostly have no eyelids and sleep with their eyes open. The one in your menu bar closes them while a project is asleep, but the ports and addresses of that project stay open.

## Comparison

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

A request to a published port and back takes 31.3 µs, and 27.2 µs on the Mac itself without a VM. `docker run --rm` takes 97.5 ms. The whole table, what geckon does to your battery and a script to compare it with your Docker: [speed](docs/speed.md).

## Limits

- Apple silicon only, and tried only on an M4 Pro so far. On a plain M1 or M2 (not Pro, Max or Ultra) a database waits longer for `fsync`.
- After a power cut a database should stay intact, but its last moments may be lost: geckon keeps the order of writes, but does not wait until the drive empties its own cache. Nobody has really pulled the plug yet. [What we checked](docs/speed.md#about-fsync).
- Intel images run through QEMU, which is slow. [`intel=fex`](docs/settings.md#images-for-intel) was 1.7-6.9 times faster in our tests. It is new, so it is off until you ask for it.
- No Kubernetes, no Linux machines, no graphics processor in containers, no files of volumes in Finder, no IPv6 inside containers.
- Images, containers and volumes together take up to 64 GB. You can [raise](docs/settings.md#settings) this limit, but not lower it again.
- Do not write to one SQLite database in a Mac folder from a container and from the Mac at the same time: it can be [damaged](docs/files.md#one-file-two-sides).
- geckon cannot recognize a timer hidden inside your own program. Keep such a project awake with the label `geckon.sleep: "off"`.
- So far we have tried sleep only on projects that we put together ourselves, [Supabase and DDEV](docs/moving.md#tools-that-start-containers-themselves) among them. If yours does not fall asleep, or does not wake up the way it was, please tell us.

[All limits, with details and what to do about them](docs/limits.md).

## If something does not work

`geckon status` says which ports could not be opened and why a project stays awake. The log is `~/.geckon/geckon.log`. `geckon stop && geckon start` restarts Linux and Docker; images, volumes and containers stay. If you have to go on working right now, go back to the Docker you had before: `geckon stop`, then `geckon use off`.

More: [troubleshooting](docs/troubleshooting.md) · [if the disk is damaged](docs/troubleshooting.md#if-the-disk-is-damaged) · [uninstall](docs/install.md#uninstall): `geckon uninstall`

## How this was built

Most of the code, tests and documentation here was written by Claude, an AI model made by Anthropic, in December 2026. The gecko was drawn by Gemini, an AI model made by Google. One person set the goal and the rules, chose what to build and what to leave out, and decides what gets released. Since December 27 that person has kept all of their own projects, 31 containers, in geckon on one Mac, but has not read all of the code.

So please do not take anything here on trust. You can repeat about 480 checks in virtual machines with `make check`, the random test of the Mac folders with `cargo test` and the speed table with `python3 tests/bench.py geckon mac`. The simulated disk errors and the long runs under load are not in this repository yet. Our own part is about 15,000 lines of Rust, 2,000 of Swift for the window and 4,400 of C for Linux, not counting tests, comments and blank lines. We also change other people's code: about 3,200 lines in libkrun, its disk included ([what and why](vendor/README.md)), 2,500 in the Linux kernel ([what and at what price](guest/modules/README.md)) and 2,700 in FEX.

## Help is welcome

- **Try it on your Mac and [add it to the list](https://github.com/bervinov/geckon/issues/1).** This helps most: another chip, 8 GB of memory, your own projects. If something broke, [report it](https://github.com/bervinov/geckon/issues/new/choose).
- **Take a [small task](https://github.com/bervinov/geckon/contribute).** Most of them need no knowledge of the code.
- **Correct a translation**, or add your language to [docs/i18n](docs/i18n).
- **Build it and change something.** [CONTRIBUTING.md](CONTRIBUTING.md) says how, and where things are.

## License

Apache-2.0, except the changes to the Linux kernel in `guest/modules`, which stay under GPL-2.0. The archive also carries Linux (GPL-2.0), libkrun (Apache-2.0) and other programs under their own licenses, all listed in [THIRD_PARTY.md](THIRD_PARTY.md). The source code of the GPL parts, our kernel included, is published in the same release.

geckon is not affiliated with Docker, Inc., Orbital Labs or Apple. Docker is a trademark of Docker, Inc.
