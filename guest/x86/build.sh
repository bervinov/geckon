#!/bin/sh
# Builds FEX, the translator of programs for Intel: sh guest/x86/build.sh. Needs any docker on arm64, some ten minutes
# and 1.5 GB on its disk. The result is guest/build/x86/FEX. guest/modules/build.sh puts it into modloop later.
#
# fex.patch  our changes to FEX 2612.1 (under the MIT license, like FEX itself):
#            Ready.*, Translate.*  ready code: a program takes it like a library, and the service geckon-x86 makes it
#            SignalDelegator.*, GuestCall.h  signals: a handler sees the registers exactly between two instructions, and
#                                  what it changes is kept. Without this Go programs crashed, some signals got lost
#            the rest              the CPU keeps the memory order (see guest/modules/geckon_x86.c), no RootFS, no FEXServer
set -eu
commit=89de358992ff7d14a789010f320d067866d9697d # the tag FEX-2612.1
if [ "${1-}" != inside ]; then
    cd "$(dirname "$0")"
    exec docker run --rm -e JOBS -v "$PWD/..:/guest" -v geckon-x86:/w debian:trixie-slim sh /guest/x86/build.sh inside
fi
export DEBIAN_FRONTEND=noninteractive
apt-get update -qq
apt-get install -y -qq --no-install-recommends ca-certificates git clang lld llvm cmake make python3 pkg-config libc6-dev libstdc++-14-dev >/dev/null
cd /w
[ -d fex/.git ] || { git init -q fex && git -C fex remote add origin https://github.com/FEX-Emu/FEX.git; }
cd fex
git cat-file -e $commit 2>/dev/null || git fetch -q --depth 1 origin $commit
git checkout -q -f $commit && git clean -qfd
# Of the parts by others only these are needed. The rest is for tests, debugging and video cards.
git submodule update -q --init --depth 1 External/fmt External/xxhash External/range-v3 External/unordered_dense External/rpmalloc \
    External/jemalloc_glibc External/drm-headers Source/Common/cpp-optparse
git apply /guest/x86/fex.patch

# Ready code fits only the build that has made it, and this string tells builds apart. This file is in it too, for the
# version of FEX and the build options, and so is the version of clang, because it changes together with the image.
own=$({ cat /guest/x86/fex.patch /guest/x86/build.sh; clang --version; } | sha256sum | cut -c 1-40)
cmake -S . -B ../build -DCMAKE_BUILD_TYPE=Release -DCMAKE_C_COMPILER=clang -DCMAKE_CXX_COMPILER=clang++ -DUSE_LINKER=lld \
    -DENABLE_LTO=OFF -DCMAKE_CXX_SCAN_FOR_MODULES=OFF -DBUILD_TESTING=OFF -DBUILD_FEXCONFIG=OFF -DBUILD_THUNKS=OFF -DENABLE_CCACHE=OFF \
    -DENABLE_GDB_SYMBOLS=OFF -DENABLE_OFFLINE_TELEMETRY=OFF -DTUNE_CPU=apple-m1 -DCMAKE_EXE_LINKER_FLAGS=-static-pie \
    -DOVERRIDE_VERSION=FEX-2612.1 -DOVERRIDE_HASH="$own" >../cmake.log 2>&1 || { tail -30 ../cmake.log; exit 1; }
make -C ../build -j"${JOBS:-$(nproc)}" FEX >../make.log 2>&1 || { grep -A5 -E 'error|undefined' ../make.log | head -60; exit 1; }
# The translator has a fixed address above 47 bits, where programs have no room. Or each start would correct 20,000 pointers.
# crtbegin.o instead of crtbeginT.o, the usual one for static: that one would go over 10,000 frame descriptions at each start.
cd ../build/Source/Tools/FEXInterpreter
crt() { for file in "$@"; do printf ' %s' "$(clang -print-file-name="$file")"; done; }
sh -c "$(sed "s| -static-pie | -static -no-pie -nostartfiles -Wl,--eh-frame-hdr,--image-base=0xaaaa00000000$(crt crt1.o crti.o crtbegin.o) |
    s| -fPIE -pie | |; s| -Wl,--export-dynamic -rdynamic | |; s|-o [^ ]*/FEX |-o /w/FEX |; s|\$|$(crt crtend.o crtn.o)|" CMakeFiles/FEX.dir/link.txt)"
mkdir -p /guest/build/x86 && llvm-strip -o /guest/build/x86/FEX /w/FEX
# geckon-start runs this small program for Intel first, to see that FEX works here.
clang --target=x86_64-linux-gnu -c -o /w/check.o /guest/x86/check.s && llvm-objcopy -O binary -j .text /w/check.o /guest/build/x86/check
dpkg-query -W -f '${source:Version}\n' libc6-dev >/guest/x86/glibc.version # licenses/sources.sh gives out its source
ls -l /guest/build/x86/FEX
