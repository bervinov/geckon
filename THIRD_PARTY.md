# Third-party software in geckon

geckon itself is under the [Apache License 2.0](LICENSE). It runs a small Linux virtual machine, so the release
archive also carries other people's programs under their own licenses. This file lists them.

| Part of the archive | What it is | License |
|---|---|---|
| `bin/geckon` | our code, the Rust standard library, libkrun 2.0.0 and other Rust crates | Apache-2.0, MIT, BSD, ISC, Zlib and similar |
| `share/geckon/Image` | Linux 7.3.11 with our changes, built by us with the settings of Alpine Linux | GPL-2.0 |
| `share/geckon/modloop` | drivers of the same Linux, and FEX 2612.1 with our changes, the translator of programs for Intel | GPL-2.0, FEX is under MIT, see below |
| `share/geckon/initrd` | Alpine Linux 3.25.1 in minimal form, drivers of the same Linux, our scripts and small programs of ours | see below |

The texts are in `share/geckon/licenses`: `crates.txt` has every crate with its license, `linux.txt` has the notices
of the Linux programs, `fex.txt` those of FEX, and `GPL-2.0.txt` and `LGPL-2.1.txt` are the GNU licenses.

The app from `geckon.dmg` carries the same files: the program in `Contents/Helpers`, Linux in `Contents/Resources/linux`
and the texts in `Contents/Resources/licenses`.

## Source code

The complete source code of the parts under the GPL, LGPL and MPL is in `geckon-VERSION-sources.tar`. It is published
in the same release as the archive with the program, next to it. It has the original sources, the Alpine Linux
patches, build recipes and settings, and our changes. `sh licenses/sources.sh FILE.tar` puts the same file together
from the servers of kernel.org, Alpine Linux and Debian.

The kernel and all its drivers are built from `guest/modules`, which is in the archive with the sources too. `build.sh`
there takes the original source of Linux 7.3.11 and the settings of the Alpine Linux kernel and changes them. Our changes
are from December 2026.

| File | What it changes |
|---|---|
| `kernel.patch` | the kernel itself, two of its fixes are from Alpine Linux |
| `geckon.patch` | the drivers `fuse`, `virtiofs` and `virtio_blk` |
| `virtio-fs-sync.patch` | `virtiofs`, by an author of libkrun |
| `virtio-net.patch` | `virtio_net` and `virtio_mmio` |
| `geckon_idle.c`, `geckon_idle.h` | nothing, this is a driver of our own |
| `geckon_x86.c`, `geckon_x86.h` | nothing, this is a driver of our own for programs for Intel |
| `geckon_pulse.c` | nothing, this is a driver of our own for an idle Redis |
| `config.diff` | the settings: the whole difference from Alpine Linux |

`kernel.sha256` has the expected sums of the files that come out.

`build.sh` also builds small programs of our own from the files `geckon-*.c` and `runc.c`. They are not a part of the kernel
and are under the Apache License 2.0. All but `geckon-docker` contain parts of musl, see below, and no other code of others.
One more program, `geckon-listen`, is built from `guest/listen/listen.c` of the geckon repository, under the same license and
with no code of others.

`bin/geckon` also carries a small Linux program of our own that `geckon import` uses to copy volumes. It contains no code of
others. Its source is `guest/copier/copier.c` in the geckon repository, under the Apache License 2.0 like the rest.

The `krun-devices` crate, a part of libkrun, is changed as well. The changed copy is in `vendor/krun-devices`
of the geckon repository, and `vendor/krun-devices.patch` shows every change.

## FEX

[FEX](https://github.com/FEX-Emu/FEX) runs programs for Intel when the setting `intel=fex` is on. It is built from the
release FEX-2612.1, commit 89de358992ff7d14a789010f320d067866d9697d, and `guest/x86/fex.patch` has all our changes, made in
December 2026. FEX and our changes to it are under the MIT license. `guest/x86/build.sh` builds it. The program contains:

| Part | License |
|---|---|
| fmt, unordered_dense, tiny-json, cpp-optparse, headers of libdrm | MIT |
| range-v3 | BSL-1.0 |
| xxHash (the library), jemalloc | BSD-2-Clause |
| Berkeley SoftFloat 3e, Cephes | BSD-3-Clause and BSD |
| rpmalloc | 0BSD |
| GNU C Library of Debian 13 | LGPL-2.1-or-later |
| GNU C++ Library, libgcc | GPL-3.0-or-later WITH GCC-exception-3.1 |

The driver `geckon_x86.c` is under the GPL-2.0 like the kernel, and the program `geckon-x86.c`, which prepares translated code
for all containers, under the Apache License 2.0.

## Inside initrd

| Package | Version | License |
|---|---|---|
| alpine-baselayout | 3.8.0-r0 | GPL-2.0-only |
| alpine-keys | 2.6-r0 | MIT |
| alpine-release | 3.25.1-r0 | MIT |
| apk-tools, libapk | 3.0.12-r0 | GPL-2.0-only |
| busybox, ssl_client | 1.38.0-r9 | GPL-2.0-only |
| ca-certificates-bundle | 20261020-r0 | MPL-2.0 AND MIT |
| cryptsetup-libs | 2.8.8-r0 | GPL-2.0-or-later WITH cryptsetup-OpenSSL-exception |
| device-mapper-libs | 2.03.44-r1 | GPL-2.0-or-later AND LGPL-2.1-or-later AND BSD-2-Clause |
| json-c | 0.19-r1 | MIT |
| kmod, kmod-libs | 34.4-r0 | GPL-2.0-or-later, the library LGPL-2.1-or-later |
| libblkid | 2.42.4-r3 (util-linux) | LGPL-2.1-or-later |
| libcrypto, libssl | 3.5.10-r0 (OpenSSL) | Apache-2.0 |
| libeconf | 0.8.8-r0 | MIT |
| libuuid | 2.42.4-r3 (util-linux) | BSD-3-Clause |
| Linux drivers | 7.3.11, our build | GPL-2.0-only |
| mdev-conf | 4.11.1-r0 | MIT |
| mkinitfs | 3.15.0-r0 | GPL-2.0-only |
| musl, musl-utils | 1.2.6-r7 | MIT, the tools also BSD-2-Clause and GPL-2.0-or-later |
| scanelf | 1.3.11-r0 (pax-utils) | GPL-2.0-only |
| xz-libs | 5.8.5-r0 | 0BSD |
| zlib | 1.4-r0 | Zlib |
| zstd-libs | 1.6.0-r1 | BSD-3-Clause |

## Not in the archive

Docker Engine, containerd, runc, QEMU and the packages they need are not distributed with geckon. The first
`geckon start` downloads them from the servers of Alpine Linux straight into the virtual machine. Later `geckon update` does
the same, and so does each new version of geckon once, unless `update=off` is set. The list of packages is signed, and every
package is checked against it with the keys of Alpine Linux that come with geckon.

The `docker` command, Compose and buildx (Apache-2.0) and docker-credential-osxkeychain (MIT) for the Mac are not distributed with
geckon either. If the Mac has none of its own, `geckon use` downloads them from Docker and compares them with the sums in
`src/client.txt`.

Docker is a trademark of Docker, Inc. geckon is not affiliated with Docker, Inc. or endorsed by it.
