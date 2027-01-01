# How to help

Bug reports with a small example are the most useful thing. Before a large change open an issue first, so that we agree
on the idea before you spend your time. Looking for something small? Start with
[one of these](https://github.com/bervinov/geckon/contribute).

## Build

You need a Mac with Apple silicon, macOS 15 or newer, [Rust](https://rustup.rs) 1.91 or newer and Command Line Tools
(`xcode-select --install`).

```
make                # downloads our build of Linux and builds target/release/geckon
make app            # the window, target/geckon.app
make test           # tests that need no virtual machine, seconds
make check          # the full check with virtual machines, 10-15 minutes, needs docker, node, python3 and internet
make install        # into ~/.local, the window into ~/Applications, another place: make install PREFIX=/path
make dmg            # target/geckon.dmg, the download: an app with all of geckon inside
```

[geckon for a server](docs/server.md) is another program from the same `src`. It is built on Linux, with Rust and a C compiler:

```
cargo build --release --manifest-path server/Cargo.toml
sudo sh tests/server.sh server/target/release/geckon   # the full check, two to five minutes, on a machine without other containers
```

To build Linux yourself instead of downloading it, run `sh guest/x86/build.sh` (FEX, which runs programs for Intel, about ten
minutes) and `sh guest/modules/build.sh` (the kernel and all its drivers, up to an hour) before `make`. Both need any running
Docker for arm64. After a change in one driver the second takes only a few minutes. For the small programs next to the drivers
`sh guest/modules/build.sh programs` is enough, it takes seconds. `make` compares the sources with the sums from the last
build and stops if you have changed one and not built it. See [guest/modules/README.md](guest/modules/README.md).

**Why are there built programs in git?** So that `make` works without Docker. They are eight small Linux programs of our own:
seven in `guest/initrd/rootfs` and `guest/copier/copier`. `sh guest/modules/build.sh programs` builds them all, needs Docker
and writes their sums into `guest/modules/programs.sha256`. `make` compares every program and its source with these sums and
stops if they differ. GitHub builds all eight again at every change and compares every byte, that is the job `programs`.
The kernel, its drivers and Alpine are not in git, they are downloaded and compared with their sums.

`make check` works with temporary folders. It does not touch `~/.geckon` or your other Docker. To try your own build next to
an installed geckon, give it another folder: `GECKON_HOME=/tmp/try target/release/geckon start`.

The virtual machine does not start on GitHub's Macs, so CI only builds geckon, checks the format, shows the remarks of
`cargo clippy` and runs the tests that need none. Run `make check` on your own Mac and
**paste its last lines into the pull request**: how many checks passed, which failed, the version of macOS and the model of
the Mac. If you could not run it, say so, and we will.

## Translations

The short README in other languages is in [docs/i18n](docs/i18n). Claude translated it, and nobody who grew up with Chinese,
Japanese or Korean has read it yet, so corrections are welcome, even of a single word. To add a language, copy one of these
files, translate it from the English README and add a link to the row of languages in all of them. Numbers and links stay
as they are. Everything else in this project is in English only.

## Where things are

How it all works, with pictures: [docs/architecture.md](docs/architecture.md). Here is what to open first.

| Path | What it does |
|---|---|
| `src/daemon.rs`, `src/vm.rs`, `src/disk.rs` | the background process, the virtual machine and its disk |
| `src/net.rs`, `src/net`, `src/ports.rs`, `src/lan.rs`, `src/dns.rs` | network and published ports |
| `src/share.rs`, `src/folders.rs` | folders of the Mac inside Linux |
| `src/projects.rs`, `src/helper.rs` | sleeping projects, and how to reach the helper in Linux that wakes them |
| `src/settings.rs` | the names of all settings, and what is wrong in `~/.geckon/config`. Add a new setting here too, a test reminds you |
| `src/docker.rs`, `src/logs.rs`, `src/list.rs` | commands of Docker on their way to Linux, and big logs and a repeated `docker ps` past `dockerd` |
| `src/running.rs` | which containers are running, by Docker events |
| `src/names.rs`, `src/https.rs`, `src/der.rs` | addresses like `http://web.shop.localhost`, and `https://` for them |
| `src/proxy.rs` | the proxy that is set in macOS |
| `src/update.rs` | the newer Docker inside Linux |
| `src/context.rs`, `src/client.rs` | `geckon use`, and the `docker` command that it brings: `src/client.txt` has the versions, addresses and sums |
| `src/status.rs` | `geckon status --json`, the only thing the window knows about geckon besides the Docker socket |
| `app` | the window and the menu bar icon, Swift without Xcode. `geckon-app --selftest` checks it, `--shot folder` draws its pictures, `--dump 5` prints the window as text |
| `src/import.rs`, `guest/copier` | `geckon import` and the small Linux program that copies a volume |
| `guest/initrd` | everything geckon adds to Linux: start script, settings, `geckon-engine` that restarts a crashed Docker |
| `guest/listen` | the small Linux program that keeps the Docker socket open while Docker restarts |
| `guest/modules` | our changes to Linux and small programs, `build.sh` builds them together with the kernel and all its drivers |
| `src/intel.rs`, `guest/x86` | programs for Intel: whether this processor can keep their memory order, and our changes to FEX with its `build.sh` |
| `vendor` | the changed part of libkrun, `krun-devices.patch` shows the changes |
| `src/server.rs`, `src/server`, `server` | geckon for a Linux server. It takes `docker.rs`, `projects.rs`, `idle.rs`, `sites.rs` and others from `src`, and a file in `src/server` replaces the one of the same name that is only for the Mac |
| `tests/check.sh`, `tests/check` | the full check with virtual machines, one file for each group. Only one of them: `tests/check.sh names`. What each group checks and how to read the answer: [tests/README.md](tests/README.md) |
| `docs/img` | the pictures. `python3 docs/img/draw.py` and `python3 docs/img/architecture.py` draw all but the logo, the icons and those of the window, light and dark |

## Rules

- Data must not get lost. fsync in a container must mean the same as before the change.
- Short code without new dependencies, in the style of the code around it. Comments and
  names of checks are in English.
- Run `cargo fmt` before you commit, and `cargo fmt --manifest-path server/Cargo.toml` after a change in the program for a
  server: CI checks both. Everything it needs to know is in `rustfmt.toml`.
- Every message to the user says what to do next, in plain English.
- A new check must fail on the broken code. Break the code on purpose and see it fail.
- A change that makes something faster comes with numbers: before and after, and how many times you measured.
- Every `unsafe` has a line `// SAFETY:` above it that says why it is right here, not what it does. `cargo clippy` names those
  that have none.
- The memory of Linux changes while we look at it: copy what you have to check, once, and use the copy.
- After a change in `vendor/krun-devices` run `sh vendor/update.sh`: it rewrites `vendor/krun-devices.patch`, and CI compares
  them. What each change is for is in `vendor/README.md`.

By sending a change you agree that it is published under the licenses of this project: Apache-2.0, and GPL-2.0 for the
changes to the Linux kernel in `guest/modules`.

## Release

0. The kernel lives in a release of its own, now `kernel-7.3.11-3`, and `make` downloads it from there. Before the very first
   release of geckon run the `kernel` workflow: it makes a draft. Publish it with
   `gh release edit kernel-7.3.11-3 --draft=false --latest=false`: if it became the latest release, `install.sh` would
   take it for a new version of geckon. Later repeat this only if the kernel or a driver in `guest/modules` has changed: first
   run `sh guest/modules/build.sh`, raise the number of the kernel release in `guest/build.sh` and commit both.
1. Set the version in `Cargo.toml`, run `cargo check`, describe the changes in `CHANGELOG.md`. Look for newer versions of the
   `docker` command, Compose, buildx and docker-credential-osxkeychain, their addresses are in `src/client.txt`. The new sums
   come from `checksums.txt` in their releases, for `docker` itself from `shasum -a 256` of the file. Then try them without
   touching your own settings: `make install PREFIX=/tmp/try GECKON_APP=no`, and
   `HOME=/tmp/try PATH=/usr/bin:/bin /tmp/try/bin/geckon use` downloads all four.
2. `make check` and `make dist` on a real Mac, then try the archive from `target` on a clean account.
3. `git tag v0.3.0 && git push origin v0.3.0`. GitHub builds a draft of the release.
4. Make the disk image from the same commit, sign it and let Apple look through it, usually for a few minutes:
   `make notarize SIGN="Developer ID Application"`. Then `tests/dmg.sh`, and `gh release upload v0.3.0 target/geckon.dmg`.
   - The certificate is called Developer ID Application, the account holder of the Apple Developer Program makes it. If there are
     two in the keychain, give the number from `security find-identity -v -p codesigning` instead of the name.
   - Once, before the very first image: `xcrun notarytool store-credentials geckon`. It asks for the Apple ID, the number of the
     team and an app-specific password from account.apple.com, and keeps them in the keychain.
   - If Apple refuses, `xcrun notarytool log ID --keychain-profile geckon` says why, the ID is in the output.
5. Look at the draft and publish it. The source code archive (`geckon-*-sources.tar`) must stay in the release: the GPL requires
   it. The image must be there too: the Download link leads to the latest release.
6. Copy `geckon.rb` from the release into the `Formula` folder of the Homebrew tap.
