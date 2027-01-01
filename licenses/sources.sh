#!/bin/sh
# Collects the sources of everything under GPL, LGPL and MPL in the release archive: sh licenses/sources.sh to.tar
# The file is published next to the archive, as the license demands. Downloads about 250 MB.
set -eu

# The Alpine release is the same as in guest/build.sh: a tag in the recipe repository points to exactly these versions.
# We take Alpine's own copy on GitHub: their GitLab turns away programs that come from GitHub's machines.
release=3.25.1
recipes=https://github.com/alpinelinux/aports/archive/refs/tags/v$release.tar.gz
mirror=https://distfiles.alpinelinux.org/distfiles/v${release%.*}

# Alpine recipe: what the archive has from it (see THIRD_PARTY.md).
packages='busybox apk-tools alpine-baselayout mkinitfs pax-utils musl kmod
    util-linux cryptsetup device-mapper xz ca-certificates'

project=$(cd "$(dirname "$0")/.." && pwd)
result=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
name=$(basename "$result" .tar)
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
mkdir "$work/$name" && cd "$work/$name"

curl -fsSL --retry 3 -o ../recipes.tar.gz "$recipes"
for package in $packages; do
    echo "$package"
    tar -xzf ../recipes.tar.gz --strip-components 2 "aports-$release/main/$package" && [ -s "$package/APKBUILD" ] ||
        { echo "no recipe for $package"; exit 1; }
    # At the end of a recipe are the checksums of all its sources. Patches lie next to it, the rest is downloaded.
    sed -n '/^sha512sums="/,/"$/p' "$package/APKBUILD" | sed 's/^sha512sums="//; s/"$//' | while read -r sum file; do
        [ -n "$sum" ] || continue
        [ -e "$package/$file" ] || curl -fsSL --retry 3 -o "$package/$file" "$mirror/$file"
        echo "$sum  $package/$file" | shasum -a 512 -c - >/dev/null || { echo "wrong checksum: $package/$file"; exit 1; }
    done
done

# We build the kernel ourselves. Its build script knows the sums of these files and goes into geckon with our changes.
script=$project/guest/modules/build.sh
mkdir linux
for url in $(sed -nE 's/^(source|settings)=//p' "$script"); do
    file=linux/${url##*/} && echo "$file" && curl -fsSL --retry 3 -o "$file" "$url"
    grep -q "$(shasum -a 256 "$file" | cut -d ' ' -f 1)" "$script" || { echo "wrong checksum: $file"; exit 1; }
done

# FEX is linked with glibc from Debian, which is under the LGPL. guest/x86/build.sh has written down its version.
debian=https://deb.debian.org/debian/pool/main/g/glibc version=$(cat "$project/guest/x86/glibc.version")
mkdir glibc
for file in "glibc_$version.dsc" "glibc_${version%-*}.orig.tar.xz" "glibc_$version.debian.tar.xz"; do
    echo "$file" && curl -fsSL --retry 3 -o "glibc/$file" "$debian/$file"
done
sed -n '/^Checksums-Sha256:/,/^[^ ]/s|^ \([0-9a-f]*\) [0-9]* |\1  glibc/|p' "glibc/glibc_$version.dsc" >../sums
grep -c . ../sums | grep -qx 2 && shasum -a 256 -c ../sums >/dev/null || { echo "wrong checksum: glibc"; exit 1; }

# Our changes to Linux and FEX, and what the initrd is built with.
mkdir geckon
cp -R "$project/guest/modules" "$project/guest/x86" "$project/guest/initrd" "$project/guest/build.sh" geckon/
cp "$project/THIRD_PARTY.md" .
cat >README <<EOF
The source code of the GPL, LGPL and MPL parts of geckon, see THIRD_PARTY.md.
linux has the original source of the kernel and the settings of Alpine Linux that ours start from.
geckon/modules has our changes to it and build.sh that builds the kernel and all its drivers,
geckon/build.sh puts the initrd together.
glibc has the C library of Debian that FEX is linked with, geckon/x86/build.sh builds FEX.
Every other folder is an Alpine Linux $release build recipe (APKBUILD) with its patches,
configuration and original sources. To rebuild one, run abuild -r in it on Alpine Linux ${release%.*}.
EOF
cd .. && COPYFILE_DISABLE=1 tar -cf "$result" --format ustar --no-xattrs --no-mac-metadata \
    --uid 0 --gid 0 --uname root --gname wheel "$name"
echo "ready: $result"
