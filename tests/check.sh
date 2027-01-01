#!/bin/bash
# The full test of geckon. The groups run in parallel, each with its own virtual machine and temporary folder.
# Needs the docker CLI, node, python3 and internet. To run: make check or tests/check.sh GROUP...
cd "$(dirname "$0")/.." || exit 1
BIN=$PWD/target/release/geckon TESTS=$PWD/tests
WORK=$(mktemp -d /tmp/geckon-check.XXXX) || exit 1
HOMES=$WORK # the geckon folders of all groups are here, and further on each group has a WORK of its own
unset DOCKER_CONTEXT

geckon() { "$BIN" "$@"; }
same() { [ "$2" = "$3" ] && echo "OK   $1" || echo "FAIL $1: '$2' instead of '$3'"; }
code() { curl -s -m 5 -o /dev/null -w '%{http_code}' "$1"; }

wait_for() {
    for _ in $(seq 100); do
        "$@" >/dev/null 2>&1 && return
        sleep .1
    done
    false
}

answers() { [ "$(code "$1")" = 200 ]; }

# A program on the Mac has opened its port. We look from the side: some of them count connections.
listens() { lsof -nP -iTCP:"$1" -sTCP:LISTEN; }
paused() { docker ps -q --filter status=paused --filter "name=$1" | wc -l | tr -d ' '; }

time_of() {
    local start=$SECONDS
    "$@" >/dev/null
    [ $((SECONDS - start)) -lt 5 ] && echo fast || echo slow
}

state() { geckon status | sed -n "s/^project $1 - //p"; }

export GECKON_UPDATE=off # or a new Docker would be downloaded in the middle of other checks

use() { export GECKON_HOME=$HOMES/$1 DOCKER_HOST=unix://$HOMES/$1/docker.sock; }

tree() { # a process and all it started
    local child
    for child in $(pgrep -P "$1"); do
        tree "$child"
    done
    echo "$1"
}

# Stops everything in the background, VMs too. An old number in pids may now belong to another program, so we check the name.
clean() {
    local one
    for one in $(jobs -rp); do
        kill -9 $(tree "$one") 2>/dev/null
    done
    for one in $(awk 1 "$HOMES"/*/pids 2>/dev/null); do
        case "$(ps -o command= -p "$one")" in
            */geckon\ *) kill -9 "$one" ;;
        esac
    done
    for one in small full; do
        hdiutil detach -quiet -force "$HOMES/$one" 2>/dev/null
    done
    [ ! -d "$HOMES/crash" ] || (use crash; HOME=$HOMES/crash.files geckon autostart off >/dev/null 2>&1)
}

trap '{ clean; wait; } 2>/dev/null; exit 1' INT TERM

# Waits for everything started in the background, but no longer than GECKON_CHECK_LIMIT seconds. A VM that hangs
# never answers and heats the processor all that time. Stops the late ones, their numbers stay in `late`.
finish() {
    local end=$((SECONDS + ${GECKON_CHECK_LIMIT:=600}))
    while [ -n "$(jobs -rp)" ] && [ $SECONDS -lt $end ]; do
        sleep 1
    done
    late=" $(jobs -rp | xargs) "
    { [ "$late" = "  " ] || clean; wait; } 2>/dev/null
}

pid() { cut -d' ' -f"$1" "$GECKON_HOME/pids"; }

# The groups are in a folder with the same name as this file: the function NAME_group is in NAME.sh.
for one in "$TESTS/$(basename "$0" .sh)"/*.sh; do
    . "$one"
done

for one; do # with a typo in a name nothing would be checked
    declare -F "${one}_group" >/dev/null && continue
    echo "FAIL there is no group $one. The groups are: $(declare -F | sed -n 's/.* \(.*\)_group$/\1/p' | xargs)"
    rmdir "$WORK"
    exit 1
done

echo "Preparing a disk with images..."
use base
mkdir "$GECKON_HOME"

# GECKON_CHECK_DISK=file: images are downloaded once. GECKON_CHECK_MIRROR=folder: so are Alpine packages for geckon update.
[ -e "${GECKON_CHECK_DISK-}" ] && cp -c "$GECKON_CHECK_DISK" "$GECKON_HOME/disk.img"

pull() { docker image inspect "${!#}" >/dev/null 2>&1 || docker pull -q "$@" >/dev/null; }
(
    geckon start >/dev/null || exit
    for image in alpine nginx:alpine redis:7-alpine postgres:17-alpine node:22-alpine; do
        pull "$image" &
    done
    pull --platform linux/amd64 debian:stable-slim &
    wait
    geckon stop >/dev/null
    touch "$WORK/base/done"
) &
finish
[ -e "$WORK/base/done" ] || {
    echo "FAIL the disk with images is not ready after $GECKON_CHECK_LIMIT s (GECKON_CHECK_LIMIT). Temporary files: $WORK"
    exit 1
}
[ -z "${GECKON_CHECK_DISK-}" ] || [ -e "$GECKON_CHECK_DISK" ] || cp -c "$GECKON_HOME/disk.img" "$GECKON_CHECK_DISK"

run() {
    local group one started=""
    for group; do
        (
            WORK=$HOMES/$group.files
            mkdir "$WORK" "$HOMES/$group" && cp -c "$HOMES/base/disk.img" "$HOMES/$group/"
            use "$group"
            case $group in
                sleep | idle | names | comfort) export GECKON_SLEEP_AFTER=8 ;;
                app) unset GECKON_SLEEP_AFTER ;;
                *) export GECKON_SLEEP_AFTER=0 ;;
            esac
            case $group in # they share port 80
                names) export GECKON_NAMES_PORT=82 GECKON_HTTPS_PORT=83 ;;
                app) export GECKON_NAMES_PORT=84 ;;
                lan) export GECKON_NAMES_PORT=85 ;;
                *) export GECKON_NAMES_PORT=0 ;;
            esac
            geckon start >/dev/null
            "${group}_group"
            grep -q 'docker is ready in' "$GECKON_HOME/geckon.log"
            same "the log of Linux reached the Mac" $? 0

            geckon stop >/dev/null
            touch "$HOMES/$group/done"
        ) >"$WORK/$group.txt" 2>&1 &
        started="$started $group=$!"
    done
    finish
    for one in $started; do
        group=${one%=*}
        case $late in
            *" ${one#*=} "*) echo "FAIL group $group took longer than $GECKON_CHECK_LIMIT s and was stopped with its virtual machine" ;;
            *) [ -e "$WORK/$group/done" ] || echo "FAIL group $group broke off" ;;
        esac >>"$WORK/$group.txt"
        echo "-- $group"
        cat "$WORK/$group.txt"
    done
}

if [ $# -gt 0 ]; then
    run "$@"
else # In batches: all at once they are in each other's way, and checks that measure time fail.
    run docker ports sleep idle folders crash app intel
    run network lan disk changes stop names import engine deaf proxy comfort
    run update return
    run memory # compares the memory of geckon on the Mac before and after, neighbors would disturb it
fi

failed=$(cat "$WORK"/*.txt | grep -c '^FAIL')
passed=$(cat "$WORK"/*.txt | grep -c '^OK')
echo
echo "passed $passed, failed $failed"
if [ "$failed" = 0 ]; then
    chmod -R u+rwx "$WORK" && rm -r "${WORK:?}"
else
    echo "Temporary files: $WORK"
    exit 1
fi
