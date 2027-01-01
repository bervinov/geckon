#!/bin/sh
# Prepares guest/build/{Image,initrd,modloop}: takes the kernel and the modules ready-made and puts the initrd together.
set -eu
cd "$(dirname "$0")"
mkdir -p build

alpine=https://dl-cdn.alpinelinux.org/alpine/v3.25/releases/aarch64
# guest/modules/build.sh builds the kernel, its modules and our drivers in about an hour, so there is a release with them.
# If you have just built your own, they are in build already, and the build script has written down their sums.
kernel=https://github.com/bervinov/geckon/releases/download/kernel-7.3.11-3
own=' To build them yourself, over an hour, with docker: sh guest/x86/build.sh && sh guest/modules/build.sh'

fetch() { # url file sha256 what to do if it fails
    echo "$3  build/$2" | shasum -a 256 -c - 2>/dev/null && return
    curl -fL --progress-bar -o "build/$2" "$1" && echo "$3  build/$2" | shasum -a 256 -c - && return
    rm -f "build/$2"
    echo "$2: could not download $1, or the file has a wrong checksum.${4-}" >&2
    exit 1
}
for file in Image modloop drivers; do
    fetch "$kernel/$file" $file "$(sed -n "s|  build/$file\$||p" modules/kernel.sha256)" "$own"
done
fetch "$alpine/netboot-3.25.1/initramfs-virt" initramfs \
    bcb5d2b6662334fe1aaa75b1d04e0a7f66215bc8594b6f25e2c112c1b28dc2be
fetch "$alpine/alpine-minirootfs-3.25.1-aarch64.tar.gz" minirootfs.tar.gz \
    ec3045bc27d4fdb0a6f4405f7f8a71058477832225c03f853f062e949d442964

# A source was changed, but nobody rebuilt it: without this check the image would silently get the old program.
grep -v '  build/' modules/kernel.sha256 | shasum -a 256 -c - >/dev/null 2>&1 || {
    echo "The kernel or FEX was built from other sources.$own" >&2
    exit 1
}
shasum -a 256 -c modules/programs.sha256 >/dev/null 2>&1 || {
    echo "The programs in guest/initrd/rootfs were built from other sources. To build them, with docker: sh guest/modules/build.sh programs" >&2
    exit 1
}

# initrd = the boot programs of Alpine without its modules, which do not fit our kernel, + rootfs of Alpine + our files.
# The kernel accepts archives joined one after another.
chmod +x initrd/init initrd/rootfs/geckon-* initrd/rootfs/geckon-bin/*
{
    bsdtar --format=newc --exclude 'usr/lib/modules/*' -cf - @build/initramfs | gzip
    bsdtar --format=newc -cf - @build/minirootfs.tar.gz | gzip
    cat build/drivers
    bsdtar --format=newc --uid 0 --gid 0 -cf - -C initrd init rootfs | gzip
} > build/initrd
