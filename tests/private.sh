#!/bin/bash
# Looks in the release archive for traces of whoever built it: home folder, name, mail, name of the Mac.
# To run: tests/private.sh archive.tar.gz. If anything is found, the archive must not be given to anyone.
# Or a folder instead of the archive: make dmg gives the one that becomes the disk image.
set -eu
export LC_ALL=C
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
found=0

mkdir "$work/files"
if [ -d "$1" ]; then
    cp -R "$1" "$work/files"
else
    # In the tar itself: owners of the files and macOS records next to them.
    owners=$(tar -tvf "$1" | awk '{ print $3, $4 }' | sort -u)
    [ "$owners" = "root wheel" ] || { echo "owners of the files in the archive: $owners"; found=1; }

    if tar -tf "$1" | grep '/\._'; then
        found=1
    fi
    tar -xzf "$1" -C "$work/files"
fi

# The initrd is glued from compressed parts, searching in compressed data finds nothing.
find "$work/files" -name initrd | while read -r file; do
    gunzip -c "$file" >"$file.plain"
done

if grep -raEoh '/Users/[A-Za-z0-9._-]+/[A-Za-z0-9._-]+' "$work/files" | sort | uniq -c | head -20 | grep .; then
    found=1
fi

# The address of the repository is no secret, even if whoever builds has the same name on GitHub.
address=$(sed -n 's/^REPO=//p' "$(dirname "$0")/../install.sh")
grep -rlaF "$address" "$work/files" | while read -r file; do
    sed -i '' "s|$address|ADDRESS|g" "$file"
done

# Short and common names would give a false alarm, for example runner on GitHub build machines.
{
    set +e # some of it may not exist, for example an email in git
    echo "$HOME"
    id -un
    id -F
    hostname -s
    scutil --get ComputerName
    git config user.email
    git config user.name
} 2>/dev/null | awk 'length($0) > 4 && $0 != "runner"' | sort -u >"$work/names"

if grep -raFn --only-matching -f "$work/names" "$work/files" | sort | uniq -c | head -20 | grep .; then
    found=1
fi

[ $found = 0 ] && echo "no traces of the builder in $1" || { echo "$1 has traces of the builder, see above"; exit 1; }
