# The source is the virtual machine of the group, the receiver is a second one.
import_group() {
    local from=$GECKON_HOME/docker.sock to=$HOMES/import2 log=$WORK/import.log \
        describe='cd /d; find . | sort | while read -r f; do stat -c "%n %a %u:%g %s %b %y %h %t" "$f"; done; sort -u a | md5sum; readlink "lien vers à"; ls b*'
    mkdir "$to"
    cp -c "$HOMES/base/disk.img" "$to/"
    there() { DOCKER_HOST=unix://$to/docker.sock docker "$@"; }
    copy() { GECKON_HOME=$to geckon import "$from" "$@" 2>&1; }

    origin() {
        (
            docker ps -a --format '{{.ID}} {{.Names}} {{.State}}'
            docker images -a --no-trunc --format '{{.ID}} {{.Repository}}:{{.Tag}}'
            docker volume ls
            docker network ls
        ) | sort
    }

    left() {
        (
            docker ps -aq --filter label=geckon.import
            docker volume ls -q
            there ps -aq --filter label=geckon.import
            there volume ls -q
            there images -q geckon-import
        ) | grep -vcxE 'notes|large|busy'
    }

    docker run --rm -v notes:/d alpine sh -c '
        cd /d; seq 100000 >a; ln a "b
c"; ln -s a "lien vers à"; chown 70:71 a .; chmod 4751 a; chmod 700 .; mkfifo fifo; mkdir empty; truncate -s 1G hole; echo end >>hole
        touch -d "2001-02-03 04:05:06" a empty .'
    docker run --rm -v large:/d alpine sh -c 'head -c 600000000 /dev/urandom >/d/x; md5sum </d/x' >"$WORK/sum"
    docker run -d --name user -v busy:/d alpine sh -c 'echo x >/d/x; sleep 999' >/dev/null
    docker run -d --name reader -v notes:/d:ro alpine sleep 999 >/dev/null
    docker tag alpine renamed:1
    docker tag alpine renamed:2
    printf 'FROM alpine\nRUN echo built >/built\nRUN head -c 300000000 /dev/urandom >/more\n' | docker build -q -t made - >/dev/null 2>&1

    local before=$(origin)
    copy large >"$log" &
    local copying=$!
    wait_for eval 'there volume ls -q | grep -q geckon-import'
    sleep .2
    kill -9 "$(pgrep -f "import $from large")"
    wait $copying
    same "copying interrupted: no half-copied volume is left" "$(there volume ls -q | grep -c large)" 0

    wait_for eval '[ "$(origin)" = "$before" ]'
    same "copying interrupted: the source is as before" "$(origin)" "$before"

    copy large >"$log" &
    copying=$!
    wait_for eval 'there ps --format "{{.Names}}" | grep -q "geckon-import-$(pgrep -f "import $from large")-"'
    # Otherwise what was read would push everything else out of Linux memory, and the Mac would start swapping.
    same "a temporary container has a memory limit" \
        "$(there inspect -f '{{.HostConfig.Memory}}' $(there ps -q --filter label=geckon.import) | awk '{ print ($1 > 0 && $1 <= 3 * 2 ^ 30) }')" 1
    local at=$SECONDS
    there rm -f $(there ps -q --filter label=geckon.import) >/dev/null
    wait $copying
    same "writing a volume failed: it says so, everything is cleaned up, no waiting" \
        "$? $(grep -c 'large  NOT COPIED: ..' "$log") $(there volume ls -q | wc -l | tr -d ' ') $(left) $((SECONDS - at < 60))" \
        "1 1 0 0 1"

    copy large >"$log" &
    copying=$!
    wait_for eval 'there ps --format "{{.Names}}" | grep -q "geckon-import-$(pgrep -f "import $from large")-"'
    sleep .5
    at=$SECONDS
    kill "$(pgrep -f "import $from large")"
    wait $copying
    same "stopped by kill: everything is cleaned up, no waiting" \
        "$? $(there volume ls -q | wc -l | tr -d ' ') $(left) $((SECONDS - at < 60))" \
        "130 0 0 1"

    GECKON_HOME=$to script -q /dev/null "$BIN" import "$from" made </dev/null >"$log" 2>&1 &
    copying=$!
    wait_for grep -q 'B/s' "$log"
    there run --rm --privileged --pid=host alpine nsenter -t 1 -m -- \
        sh -c ': >/run/engine/stop; kill -9 $(cat /run/engine/dockerd)' >/dev/null 2>&1
    wait $copying
    same "docker load died: it says so" \
        "$? $(grep -c 'made.*NOT COPIED: Docker broke off the connection' "$log") $(grep -c 'geckon stopped answering' "$log")" \
        "1 1 1"
    same "after the interruptions the source is as before" "$(origin)" "$before"

    GECKON_HOME=$to geckon stop >/dev/null

    copy >"$log"
    same "copying" "$(grep -c 'Copied in .*: 2 volumes, 2 images' "$log")" 1
    same "the volume is the same down to permissions, times and holes" \
        "$(there run --rm -v notes:/d renamed:1 sh -c "$describe" | md5)" \
        "$(docker run --rm -v notes:/d alpine sh -c "$describe" | md5)"
    same "an image with layers" \
        "$(there run --rm made sh -c 'cat /built; md5sum </more')" \
        "$(docker run --rm made sh -c 'cat /built; md5sum </more')"
    same "the interrupted volume is copied in full" \
        "$(there run --rm -v large:/d renamed:2 sh -c 'md5sum </d/x')" \
        "$(cat "$WORK/sum")"
    same "a volume in use is skipped, its container is named" \
        "$(there volume ls -q | grep -c busy) $(grep -c 'stop user' "$log")" \
        "0 1"

    there run --rm -v notes:/d alpine sh -c 'echo mine >/d/a'
    same "the second time changes nothing" \
        "$(copy | grep -c ': 0 volumes, 0 images') $(there run --rm -v notes:/d alpine cat /d/a)" \
        "1 mine"
    same "the source is as before: containers, images, volumes, networks" "$(origin)" "$before"
    same "and the data in it" "$(docker run --rm -v large:/d alpine md5sum /d/x | cut -c1-32)" "$(cut -c1-32 "$WORK/sum")"

    docker rm -f user >/dev/null
    copy busy | head -1 >/dev/null
    same "the output was closed, as in import | head -1, the copying is finished" "$(there run --rm -v busy:/d alpine cat /d/x)" x
    same "temporary things are cleaned up" "$(left)" 0

    GECKON_HOME=$to geckon stop
}
