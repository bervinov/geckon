#!/bin/sh
# Builds the Linux kernel of the virtual machine, all its modules, our drivers and eight programs: sh guest/modules/build.sh
# Only the programs, this takes a few seconds: sh guest/modules/build.sh programs
# It needs any working docker on arm64, about an hour and 5 GB on its disk. An interrupted build goes on where it stopped,
# and after a change in a driver only that one is built: the tree stays in the volume geckon-kernel until somebody removes it.
# The result is in guest/build: the kernel Image, all the modules in modloop, and those that init loads every time in drivers.
# The programs go to guest/initrd/rootfs.
# The sums of the files that a release was checked with, and of their sources, are in kernel.sha256 and programs.sha256. From them
# guest/build.sh sees that a source has been changed, but nobody has built it.
#
# The kernel is from kernel.org, its settings and modules are those of Alpine. Two things differ, both make calls of functions cheaper:
#   SHADOW_CALL_STACK instead of ARM64_PTR_AUTH_KERNEL: the return address is in a second stack and is not signed. It protects from
#       the same, but does not change the keys of the processor at each entry into the kernel. The price is 4 KB of memory a thread.
#   -foptimize-sibling-calls: a function that only wraps another one jumps into it and does not wait for its return. The processor
#       remembers about 60 return addresses, the way of a packet between programs is longer. The price: perf does not see the wrappers.
#
# virtio-fs-sync.patch  a change by the authors of libkrun: a request to a folder of the Mac without an extra wake-up
# geckon.patch          fuse, virtiofs: a cache that events of macOS invalidate, fewer requests to the Mac, and word about which
#                       files the programs watch;
#                       virtio_blk: reading right from the disk image mapped into memory, and the last write of an fsync
#                       in one request together with the flush before and after it
# virtio-net.patch      virtio_net: the answer is awaited by the processor that has sent the frame;
#                       virtio_mmio: an interrupt without touching the registers, each of them is an exit from the virtual machine
# geckon_idle.[ch]      a processor that will soon be woken does not fall asleep at once but looks for work in a loop (with doze=Y it stands
#                       still, in WFE), and is called through memory,
#                       not by an interrupt; a woken program waits for its turn next to the one that has woken it and is about to sleep
# kernel.patch          the kernel itself, described at the beginning of the file
# geckon_x86.[ch]       the order of writes to memory as on Intel, and a ready translation for programs that FEX runs. For those that
#                       QEMU runs, addresses of memory as on Intel. FEX itself and the program that checks it are built by
#                       guest/x86/build.sh, from here they get into modloop. If they are not built, QEMU always runs programs for Intel
# geckon-x86.c          the program that makes this translation
# geckon_pulse.c        an idle Redis does not count its memory for INFO ten times a second while nothing has changed in it
# geckon-docker.c       the program that passes connections from the Mac to dockerd, all of them in one process
# geckon-helper.c       the program that at once does what somebody on the Mac waits for: wakes containers and tells about edits of files
# geckon-logs.c         the program that reads a large log of a container instead of dockerd
# geckon-debug.c        geckon debug: a shell with tools in somebody else's container
# runc.c                stands in front of runc: gives ordinary containers to crun, which is faster, and knows those that geckon-helper woke
# ../listen, ../copier  programs without libc: one opens the Docker socket, the other one moves volumes
set -eu
# licenses/sources.sh reads these two addresses too. Alpine's settings for a neighboring version of the kernel will do.
source=https://cdn.kernel.org/pub/linux/kernel/v7.x/linux-7.3.11.tar.xz
settings=https://dl-cdn.alpinelinux.org/alpine/v3.25/releases/aarch64/netboot-3.25.1/config-7.3.9-0-virt
if [ "${1-}" != inside ]; then
    cd "$(dirname "$0")"
    exec docker run --rm -e JOBS -e LIMIT -e ONLY="${1-}" -v "$PWD/..:/guest" -v geckon-kernel:/w alpine:3.25 sh /guest/modules/build.sh inside /w
fi
guest=$(cd "$(dirname "$0")/.." && pwd) && cd "$2"
exec 9>lock && flock 9 # a second build in the same tree waits for the first one

apk add -q --no-progress gcc g++ make flex bison bc perl bash openssl openssl-dev elfutils-dev linux-headers musl-dev python3 \
    diffutils findutils xz zstd patch pahole kmod squashfs-tools cpio gmp-dev mpc1-dev mpfr-dev
programs=$guest/initrd/rootfs && mkdir -p "$programs/geckon-bin"
gcc -Os -s -Wall -Wextra -Werror -o "$programs/geckon-docker" "$guest/modules/geckon-docker.c"
gcc -Os -s -static -Wall -Wextra -Werror -o "$programs/geckon-helper" "$guest/modules/geckon-helper.c"
gcc -O2 -s -static -Wall -Wextra -Werror -o "$programs/geckon-logs" "$guest/modules/geckon-logs.c"
gcc -Os -s -static -Wall -Wextra -Werror -o "$programs/geckon-debug" "$guest/modules/geckon-debug.c"
gcc -Os -s -static -Wall -Wextra -Werror -o "$programs/geckon-bin/runc" "$guest/modules/runc.c"
gcc -O2 -s -static -Wall -Wextra -Werror -o "$programs/geckon-x86" "$guest/modules/geckon-x86.c"
# No libc: copier works in a container made from any image, and geckon-listen turns into another program at once.
bare="-Os -s -static -nostdlib -ffreestanding -fno-builtin -fno-pie -no-pie -fno-stack-protector -fno-asynchronous-unwind-tables"
bare="$bare -Wl,--build-id=none -Wall -Wextra -Werror"
# geckon-listen runs only in our Linux with pages of 4 KB, so the file can do without 64 KB of zeros.
gcc $bare -Wl,-z,max-page-size=4096 -o "$programs/geckon-listen" "$guest/listen/listen.c"
gcc $bare -march=armv8-a+crc -o "$guest/copier/copier" "$guest/copier/copier.c"
(cd "$guest" && sha256sum modules/geckon-*.c modules/runc.c modules/geckon_x86.h initrd/rootfs/geckon-docker initrd/rootfs/geckon-helper \
    initrd/rootfs/geckon-logs initrd/rootfs/geckon-x86 initrd/rootfs/geckon-debug initrd/rootfs/geckon-bin/runc \
    listen/listen.c initrd/rootfs/geckon-listen copier/copier.c copier/copier >modules/programs.sha256)
[ "${ONLY-}" != programs ] || exit 0
fetch() { # url sha256
    [ -f "${1##*/}" ] || wget -q "$1"
    echo "$2  ${1##*/}" | sha256sum -c - || { rm "${1##*/}"; exit 1; }
}
fetch "$source" 8113b22d40f3b971283e134e5c666b3ad7f3874d9c1e9bbc0356ca3ff6cfc65e
fetch "$settings" aaf071e38a1b1872b5a582e61b3bab04e55543111ebdacc68461b7821814b921

# The changes are applied to clean files separately, and only files that differ go into the tree: make rebuilds only
# those. touched lists every file that the changes have ever touched: one dropped from them becomes the original again.
folder=$(basename "$source" .tar.xz) && tree=$PWD/$folder name=${folder#linux-}-geckon unpack="tar -xf $folder.tar.xz"
[ -f "$folder.unpacked" ] || { rm -rf linux-*[0-9] *.unpacked && $unpack && echo >touched && touch "$folder.unpacked"; }
{ cat "$guest"/modules/*.patch | sed -n 's|^+++ b/||p' && echo drivers/cpuidle/Makefile; } >files
if grep -qvxFf touched files; then
    sort -u touched files >all && mv all touched && rm -rf clean && mkdir clean
    (cd "$tree" && ls -d $(cat ../touched) 2>/dev/null || :) | sed "s|^|$folder/|" >old
    tar -tf "$folder.tar.xz" | grep -xFf old >have # those that the patches have created are not in the archive
    $unpack -C clean --strip-components 1 -T have
fi
rm -rf new && cp -R clean new
for patch in virtio-fs-sync geckon virtio-net kernel; do patch -s -d new -p1 <"$guest/modules/$patch.patch"; done
cp "$guest"/modules/geckon_idle.[ch] "$guest"/modules/geckon_x86.[ch] "$guest/modules/geckon_pulse.c" new/drivers/cpuidle/
cp "$guest/modules/geckon_idle.h" new/drivers/net/
echo 'obj-m += geckon_idle.o geckon_x86.o geckon_pulse.o' >>new/drivers/cpuidle/Makefile
(cd new && find . -type f) | while read -r file; do cmp -s "new/$file" "$tree/$file" || cp "new/$file" "$tree/$file"; done

cd "$tree"
cp "../${settings##*/}" .config && echo -geckon >localversion-geckon
# The second line is hardware that no virtual machine on a Mac has: video, sound, USB, network cards, disks and Hyper-V.
# The rest leaves the kernel as it is: we have no Alpine key, modloop compresses the modules, debug data gets smaller.
# The third is work at every call or switch between programs that gives nothing here, see README.md.
# The fourth: memory is described only when it is needed, see kernel.patch, item 19. kexec and hibernation write to
# memory without asking the kernel, so this setting does not get along with them, and geckon does not use them.
scripts/config -d ARM64_PTR_AUTH_KERNEL -e SHADOW_CALL_STACK \
    -d DRM -d FB -d SOUND -d USB_SUPPORT -d ETHERNET -d ATA -d SCSI_MPI3MR -d SCSI_EFCT -d HYPERV \
    -d ARM64_CNP -d PREEMPT_DYNAMIC -d DEBUG_LIST -d SCHED_CORE -d ARM64_ERRATUM_1463225 \
    -d ZERO_CALL_USED_REGS -d GCC_PLUGIN_LATENT_ENTROPY \
    -e LAZY_STRUCT_PAGE_INIT -d KEXEC -d CRASH_DUMP -d HIBERNATION \
    --set-str MODULE_SIG_KEY '' -d MODULE_SIG_ALL \
    -d MODULE_COMPRESS_ALL \
    -d DEBUG_INFO_COMPRESSED_NONE -e DEBUG_INFO_COMPRESSED_ZSTD
make -s olddefconfig
# config.diff is the whole difference from Alpine. A new one means that a build tool is missing or the kernel has new settings.
diff "../${settings##*/}" .config | grep '^[<>] .*CONFIG_' | grep -vE '^< #|_VERSION|_TEXT' | sort -k 2 >../config.diff || :
if ! cmp -s ../config.diff "$guest/modules/config.diff"; then
    echo "the settings differ from Alpine, but not as config.diff says:"
    diff "$guest/modules/config.diff" ../config.diff
    exit 1
fi

# To repeat the build to the byte: a date, names, a path and numbers for latent_entropy that are the same for everybody.
export KBUILD_BUILD_USER=geckon KBUILD_BUILD_HOST=geckon KBUILD_BUILD_VERSION=1 KBUILD_BUILD_TIMESTAMP=2026-12-24
# LIMIT=seconds interrupts this step, JOBS=number limits it if the Mac is busy with something else.
${LIMIT:+timeout "$LIMIT"} make -s -j"${JOBS:-$(nproc)}" KAFLAGS="-fdebug-prefix-map=$tree=." \
    KCFLAGS="-foptimize-sibling-calls -frandom-seed=geckon -fdebug-prefix-map=$tree=." Image modules

# The linker counts the build ID from the debug information too, and GCC does not always repeat that: once in several builds it comes
# out a little different for mm/vmscan.o, with the same code. So modules have no ID, and that of Linux is counted from the finished Image.
rm -rf ../out && make -s -j"$(nproc)" INSTALL_MOD_PATH="$PWD/../out" \
    INSTALL_MOD_STRIP="--strip-debug --remove-section=.note.gnu.build-id" modules_install
cd ../out/lib && rm -f modules/*/build && mkdir -p "$guest/build"
if [ -e "$guest/build/x86/FEX" ]; then mkdir x86; cp "$guest/build/x86/FEX" "$guest/build/x86/check" x86/; chmod 755 x86/*; fi
SOURCE_DATE_EPOCH=0 mksquashfs . ../modloop -quiet -no-progress -all-root -no-xattrs -comp xz -Xbcj arm64
# The modules that init loads every time: reading them from modloop, compressed with xz, would take too long.
mkdir ../modules
for module in $(tr -d '\\\n' <"$guest/initrd/init" | grep -oE 'for m in [^;]*; do +insmod|insmod /modules/[a-z_]+\.ko' |
    sed 's/for m in//; s/;.*//; s|insmod /modules/||; s/\.ko//'); do
    cp "$(find "modules/$name/kernel" -name "$module.ko" | grep .)" ../modules/
done
cd .. && find modules -exec touch -d @0 {} + && find modules | sort | cpio -o -H newc --quiet --reproducible -R 0:0 | gzip -9n >drivers
cp modloop drivers "$guest/build/"
python3 -c '
import hashlib, sys
image, mark = open(sys.argv[1], "rb").read(), bytes.fromhex(sys.argv[2])
before, after = image.split(mark)
open(sys.argv[3], "wb").write(before + hashlib.sha1(before + after).digest() + after)
' "$tree/arch/arm64/boot/Image" "$(readelf -n "$tree/vmlinux" | sed -n 's/.*Build ID: //p')" "$guest/build/Image"

cd "$guest" && sha256sum build/Image build/modloop build/drivers modules/*.patch modules/geckon_*.[ch] modules/config.diff x86/* >"$tree/../sums"
cmp -s "$tree/../sums" modules/kernel.sha256 && echo "done, the sums are the same" ||
    { cp "$tree/../sums" modules/kernel.sha256 && echo "done, the sums are new: the source or the compiler has changed"; }
