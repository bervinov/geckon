#!/bin/bash
# A test of the disk image, the way a user goes: the app is copied out of it, then Start, then the button for docker, and then
# docker works in a new Terminal window. All of it in a HOME of its own. Needs the image from make dmg and internet. Where there
# are no virtual machines, as at GitHub, only the first half runs. To run: tests/dmg.sh
#
# To download less: GECKON_CHECK_DISK=file, as in check.sh, and GECKON_CLIENT=file, a list like src/client.txt.
cd "$(dirname "$0")/.." || exit 1
image=$PWD/target/geckon.dmg version=$(make -s version)
[ -f "$image" ] || { echo "run make dmg first"; exit 1; }
work=$(mktemp -d /tmp/geckon-dmg.XXXX) && work=$(cd "$work" && pwd -P) || exit 1 # a shorter path: sockets have a limit on it
home=$work/home from=$work/image/geckon.app app=$work/home/Applications/geckon.app
geckon=$app/Contents/Helpers/geckon
trap '[ ! -e "$home/.geckon" ] || mac "$geckon" stop >/dev/null 2>&1; hdiutil detach -quiet "$work/image" 2>/dev/null; rm -r "$work"' EXIT
failed=0

same() {
    if [ "$2" = "$3" ]; then
        echo "OK   $1"
    else
        echo "FAIL $1: '$2' instead of '$3'"
        failed=1
    fi
}

# What macOS gives to an app. The owner of this Mac may have a geckon, so the sites of ours get no port.
mac() { env -i HOME="$home" PATH=/usr/bin:/bin:/usr/sbin:/sbin SHELL=/bin/zsh GECKON_NAMES_PORT=0 ${GECKON_CLIENT:+GECKON_CLIENT="$GECKON_CLIENT"} "$@"; }
# window SECONDS [geckon ACTION]: what would be in the window, see app/Dump.swift. First comes the state, then what it says.
window() { mac "$app/Contents/MacOS/geckon-app" --dump "$@" 2>/dev/null | awk -F '\t' 'NR == 1 { print $2 } $1 == "trouble" || $1 == "news" { print $2 }'; }
terminal() { env -i HOME="$home" TERM=dumb /bin/zsh -ilc "$1" 2>&1; }

mkdir -p "$home/Applications" "$home/project" "$home/.docker" "$work/image"
echo '{"auths": {"nowhere.invalid": {}}}' >"$home/.docker/config.json" # then docker does not ask the keychain of this Mac for passwords
hdiutil attach -quiet -nobrowse -readonly -mountpoint "$work/image" "$image" || exit 1
same "in the image: the app and where to drag it" "$(ls "$work/image" | xargs) $(readlink "$work/image/Applications")" "Applications geckon.app /Applications"
same "the signature is intact, both programs are under the hardened runtime" \
    "$(codesign --verify --deep --strict "$from" 2>&1)$(for one in "$from" "$from/Contents/Helpers/geckon"; do codesign -dv "$one" 2>&1 | grep -o 'runtime'; done | xargs)" \
    "runtime runtime"
same "the licenses are there" "$(ls "$from/Contents/Resources/licenses" | grep -c 'LICENSE\|THIRD_PARTY\|crates')" 3

app=$from
same "opened in the image, it asks to be moved and starts nothing" "$(window 1 geckon start) $(ls -A "$home" | xargs)" "not in Applications .docker Applications project"
app=$home/Applications/geckon.app
newer=$work/newer.app
cp -R "$from" "$app"
cp -R "$from" "$newer"
hdiutil detach -quiet "$work/image"
same "in Applications it is ready to start" "$(window 1) $(mac "$geckon" status --json | grep -o '"fresh":[a-z]*')" 'off "fresh":true'

if [ "$(sysctl -n kern.hv_support)" != 1 ]; then
    echo "There are no virtual machines on this Mac, the rest is left out"
    exit $failed
fi

long=60
if [ -n "$GECKON_CHECK_DISK" ]; then
    mkdir -m 700 "$home/.geckon" && cp -c "$GECKON_CHECK_DISK" "$home/.geckon/disk.img"
    long=5
fi
same "Start" "$(window $long geckon start)" running
same "the button for docker" "$(window $long geckon use) $(mac "$geckon" status --json | grep -o '"used":[a-z]*')" 'running "used":true'
same "a new Terminal window finds both commands" "$(terminal 'command -v docker geckon' | xargs)" "$home/.local/bin/docker $home/.local/bin/geckon"

if [ "$(terminal 'command -v docker')" = "$home/.local/bin/docker" ]; then # another one may lead to the containers of the owner
    echo "from the Mac" >"$home/project/file"
    same "docker run, with a folder of the Mac" \
        "$(terminal 'docker run --rm -v ~/project:/project alpine sh -c "cat /project/file; echo from the container >/project/answer"' | tail -1), $(cat "$home/project/answer")" \
        "from the Mac, from the container"
    same "docker compose and docker buildx" "$(terminal 'docker compose version; docker buildx version' | grep -c 'v[0-9]')" 2
fi

# A newer app in place of this one, while geckon runs.
plutil -replace CFBundleShortVersionString -string 99.0.0 "$newer/Contents/Info.plist"
codesign --force --sign - --options runtime "$newer" 2>/dev/null
rm -r "$app"
mv "$newer" "$app"
same "after an update the old version goes on working, and the window says that it is the old one" \
    "$(window 2 | xargs) $(mac "$home/.local/bin/docker" run --rm alpine echo works)" \
    "running Version $version is still running. Turn it off and on again to switch to 99.0.0 works"

same "off" "$(window 5 geckon stop)" off
terminal 'geckon autostart on' >/dev/null
same "the service at login starts the program in the app" "$(grep -c "<string>$geckon</string>" "$home"/Library/LaunchAgents/*.plist)" 1
same "uninstall: the app and the data are left, and an empty .zshrc" \
    "$(terminal 'geckon uninstall' | grep -c "drag $app to the Trash") $(cd "$home" && find . -type l -o -type f ! -path './.geckon/*' ! -path './Applications/*' ! -path './project/*' | xargs) $(cat "$home/.zshrc" "$home/.docker/config.json" | grep -c geckon)" \
    "1 ./.docker/config.json ./.zshrc 0"

exit $failed
