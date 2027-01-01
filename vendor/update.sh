#!/bin/sh
# Makes krun-devices.patch anew: how vendor/krun-devices differs from the crate on crates.io. Adds a note about this
# to each changed file, the Apache-2.0 license requires it. Run it after edits: sh vendor/update.sh. With --check it
# changes nothing but compares: the crate from crates.io together with the patch must give our code. CI does this.
# Without a network the crate can be taken from a folder where it is unpacked: ORIGINAL=/path sh vendor/update.sh
set -eu
cd "$(dirname "$0")"
version=$(sed -n 's/^version = "\(.*\)"/\1/p' krun-devices/Cargo.toml | head -1)
# The checksum of the archive from the crates.io index. It changes together with the version.
sum=9f0bcd02aa52868f8ce9869aab519ff0e266c41fa98fde65cf1c2d7cbf96e12b
note='// Changed for geckon, see vendor/krun-devices.patch.'

work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
if [ -n "${ORIGINAL:-}" ]; then
    cp -R "$ORIGINAL" "$work/original"
else
    curl -fsSL -o "$work/crate" "https://static.crates.io/crates/krun-devices/krun-devices-$version.crate"
    echo "$sum  $work/crate" | shasum -a 256 -c - >/dev/null || { echo "krun-devices $version: the checksum is not the one in the index of crates.io"; exit 1; }
    tar -xzf "$work/crate" -C "$work"
    mv "$work/krun-devices-$version" "$work/original"
fi

if [ "${1:-}" = --check ]; then
    (cd "$work/original" && patch -p2 -s) <krun-devices.patch
    diff -r "$work/original/src" krun-devices/src && diff "$work/original/Cargo.toml" krun-devices/Cargo.toml ||
        { echo "krun-devices.patch does not show everything, build it again: sh vendor/update.sh"; exit 1; }
    echo "krun-devices.patch shows everything, files: $(grep -c '^diff ' krun-devices.patch)"
    exit
fi

diff -rq "$work/original/src" krun-devices/src | sed -n 's/^Files .* and \(.*\) differ$/\1/p' | while read -r file; do
    [ "$(head -1 "$file")" = "$note" ] || { { echo "$note"; cat "$file"; } >"$work/file" && cat "$work/file" >"$file"; }
done
mkdir "$work/x" "$work/y"
mv "$work/original" "$work/x/krun-devices"
cp -R krun-devices "$work/y/"
# We remove the times of the files from the headers, so that an edit of one line changes one line of the patch.
(cd "$work" && diff -ruN x/krun-devices/src y/krun-devices/src) | sed -E "s/^((---|\+\+\+) [^	]*)	.*/\1/" >krun-devices.patch
echo "changed files: $(grep -c '^diff ' krun-devices.patch)"
