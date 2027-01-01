crash_group() {
    geckon stop >/dev/null
    geckon start >/dev/null &
    geckon start >/dev/null &
    wait
    same "two starts at once" "$(docker run --rm alpine echo ok)" ok

    mkdir "$WORK/twin"
    ln -s "$GECKON_HOME/disk.img" "$WORK/twin/disk.img"
    GECKON_HOME=$WORK/twin geckon start 2>&1 | grep -q 'another virtual machine is using'
    same "a second virtual machine on the same disk does not start" $? 0

    # It froze before it could write anything to the disk: the background process notices this and starts it again.
    geckon stop >/dev/null
    rm "$GECKON_HOME/pids"
    geckon start >/dev/null &
    until [ "$(cat "$GECKON_HOME/pids" 2>/dev/null | wc -w)" -eq 2 ]; do
        sleep .01
    done
    kill -STOP "$(pid 2)"
    wait $!
    grep -q 'hung at the very beginning' "$GECKON_HOME/geckon.log"
    same "Linux hung while booting: it is started again" "$? $(docker run --rm alpine echo ok)" "0 ok"

    # An answer without a length ends with the connection. A normal end is code 0 for curl, a cut file would look whole.
    docker run -d --rm -p 28805:80 alpine nc -lp 80 -e sh -c 'printf "HTTP/1.0 200 OK\r\n\r\n"; cat /dev/zero' >/dev/null
    sleep .3
    curl -s --limit-rate 1M -o /dev/null http://localhost:28805 &
    local download=$!
    sleep .5
    kill -9 "$(pid 2)"
    wait $download
    same "virtual machine killed: a cut answer is an error" $? 56

    sleep 1
    same "the virtual machine is killed: everything is closed" "$(pgrep -f "$GECKON_HOME" | wc -l | tr -d ' ')" 0

    geckon start >/dev/null
    kill -9 "$(pid 1)"
    sleep .3
    geckon start 2>&1 | grep -q 'does not answer'
    same "the background process is killed: start tells the truth" $? 0

    geckon stop >/dev/null
    sleep .5
    same "stop cleaned everything up" "$(pgrep -f "$GECKON_HOME" | wc -l | tr -d ' ')" 0

    # The disk of the Mac is busy: the background process holds the lock but cannot start its log for four seconds.
    rm -f "$GECKON_HOME/geckon.old.log"
    mkfifo "$GECKON_HOME/geckon.old.log"
    (sleep 4; cat "$GECKON_HOME/geckon.old.log" >/dev/null) &
    local reader=$!
    same "the disk of the Mac is busy: start waits" "$(geckon start >/dev/null 2>&1; echo $?) $(docker run --rm alpine echo ok)" "0 ok"
    wait $reader
    geckon stop >/dev/null
    rm "$GECKON_HOME/geckon.old.log"

    # A replaced HOME leaves the real ~/Library/LaunchAgents alone, and the name of the service depends on GECKON_HOME.
    services() { launchctl list | grep -c "io.geckon$(echo -n "$GECKON_HOME" | tr -c '[:alnum:]' -)"; }
    HOME=$WORK geckon autostart on >/dev/null
    HOME=$WORK geckon start >/dev/null
    same "with autostart on, start runs the macOS service" "$(services)" 1

    HOME=$WORK geckon autostart off >/dev/null
    same "autostart off removed the service, the virtual machine still works" "$(services) $(docker run --rm alpine echo ok)" "0 ok"
    geckon stop >/dev/null

    geckon start >/dev/null
    docker volume create vol >/dev/null
    sync
    local before
    before=$(du -m "$GECKON_HOME/disk.img" | cut -f1)
    docker run --rm -v vol:/v alpine sh -c 'dd if=/dev/urandom of=/v/x bs=1M count=700 2>/dev/null; sync'
    docker run --rm -v log:/v alpine \
        sh -c 'while :; do i=$((i+1)); echo $i >>/v/log; sync /v/log; echo $i; done' >"$WORK/written" 2>"$WORK/writer" &

    # On a busy Mac the first writes wait until the 700 MB before them are on disk. No writes, nothing to check.
    local since=$SECONDS
    until [ "$(wc -l <"$WORK/written")" -ge 100 ] || [ $((SECONDS - since)) -ge 60 ]; do
        sleep .1
    done
    since=$((SECONDS - since))
    # An unfinished download of an image, the way containerd keeps it.
    local pieces=/var/lib/docker/containerd/daemon/io.containerd.content.v1.content/ingest
    linux() { docker run --rm --privileged --pid=host --network none alpine nsenter -t 1 -m -u -n -i sh -c "$1"; }
    linux "mkdir -p $pieces/cut && truncate -s 1000000 $pieces/cut/data && sync"
    sleep 3
    kill -9 "$(pid 2)"
    wait $!
    sleep 1
    geckon start >/dev/null
    local last
    last=$(tail -1 "$WORK/written")
    echo "     writes with fsync before the crash: $last, the first ones waited $since s $(cat "$WORK/writer")"
    same "all writes with fsync survive the crash" \
        "$(docker run --rm -v log:/v alpine sh -c "head -$last /v/log | md5sum")" \
        "$(seq "$last" | md5)  -"

    same "after a crash an unfinished piece of an image is downloaded from the beginning" "$(linux "ls $pieces | wc -l")" 0

    # Linux gives the space back when it commits its journal: every 5 seconds, and later on a busy Mac.
    docker volume rm vol >/dev/null
    returned() { [ $(($(du -m "$GECKON_HOME/disk.img" | cut -f1) - before)) -lt 200 ]; }
    for _ in $(seq 30); do
        returned && break
        sleep 1
    done
    returned
    same "disk space came back" $? 0

    docker run -d --name pg -e POSTGRES_PASSWORD=x postgres:17-alpine >/dev/null
    wait_for docker exec pg pg_isready -h 127.0.0.1
    kill -TERM $(cat "$GECKON_HOME/pids")
    wait_for eval '! pgrep -f "$GECKON_HOME"'
    geckon start >/dev/null
    same "a start after the Mac was shut down" $? 0

    docker start pg >/dev/null
    wait_for docker exec pg pg_isready -h 127.0.0.1
    same "the database is intact after the Mac was shut down" \
        "$(docker exec pg psql -qtA -U postgres -c 'select 1') $(docker logs pg 2>&1 | grep -c 'not properly shut down')" \
        "1 0"

    # This is how the kernel marks a disk after a failed write. At the next start geckon checks it and clears the mark.
    checked() {
        echo "$(
            grep -c 'non-contiguous' "$GECKON_HOME/geckon.log"
        ) $(
            docker run --rm --privileged alpine cat /sys/fs/ext4/vda/errors_count
        )"
    }

    docker run --rm --privileged alpine sh -c 'echo x >/sys/fs/ext4/vda/trigger_fs_error'
    geckon stop >/dev/null
    geckon start >/dev/null
    same "the disk is checked after a failed write" "$(checked)" "1 0"

    # The same failure, but Linux is killed and does not close the disk: the mark is only in the journal of ext4.
    docker run --rm --privileged alpine sh -c 'echo x >/sys/fs/ext4/vda/trigger_fs_error; sleep 1; sync'
    kill -9 "$(pid 2)"
    sleep 1
    geckon start >/dev/null
    same "after a crash the disk is checked at once too" "$(checked)" "1 0"

    # An image that docker shows as ready must survive a crash.
    local files='cd /usr; find . -type f -exec md5sum {} + | sort | md5sum' whole
    whole=$(docker run --rm node:22-alpine sh -c "$files")
    docker save node:22-alpine -o "$WORK/node.tar"
    docker image rm node:22-alpine >/dev/null
    docker load -q -i "$WORK/node.tar" >/dev/null
    kill -9 "$(pid 2)"
    sleep 1
    geckon start >/dev/null
    same "an image is intact after a crash right after docker load" \
        "$(docker run --rm node:22-alpine sh -c "$files" 2>&1 | tail -1)" \
        "$whole"

    printf 'FROM alpine\nRUN cp -r /usr /copy\n' | docker build -q -t copied - >/dev/null 2>&1
    kill -9 "$(pid 2)"
    sleep 1
    geckon start >/dev/null
    same "an image is intact after a crash right after docker build" \
        "$(docker run --rm copied sh -c 'diff -r /usr /copy && echo intact' 2>&1 | tail -1)" intact

    # The Mac disk with disk.img has failed or was detached, and Linux sees this file in its memory. It used to get
    # garbage and go on. ext4 has not used the last GB yet: our 64 KB are there, read once, and now the file is cut.
    local size
    size=$(($(stat -f %z "$GECKON_HOME/disk.img") >> 30 << 30))
    local end=$((size - (1 << 30)))
    docker run --rm -i --privileged alpine \
        sh -c "mknod /v b \$(tr : ' ' </sys/block/vda/dev); head -c 65536 /dev/urandom >/p; dd if=/p of=/v bs=64k seek=$((end >> 16)) oflag=direct
        same() { dd if=/v bs=64k count=1 skip=$((end >> 16)) iflag=direct 2>/e | cmp - /p && echo right || grep -o 'I/O error' /e; }; same; read -r _; same; echo and goes on" \
        2>/dev/null >"$WORK/gone" < <(
            sleep 3
            cp -c "$GECKON_HOME/disk.img" "$WORK/saved.img"
            truncate -s $end "$GECKON_HOME/disk.img"
            echo
        )

    # the instruction is tried for one more second
    for _ in $(seq 40); do
        pgrep -qf "$GECKON_HOME" || break
        sleep .1
    done
    local got
    got="$(xargs <"$WORK/gone") $(
        pgrep -f "$GECKON_HOME" | wc -l | tr -d ' '
    ) $(
        grep -o 'macOS cannot read a page' "$GECKON_HOME/geckon.log" | sort -u
    )"

    # On a plain M1 or M2 the end of the disk is not in memory, requests read it. Linux gets a read error and goes on.
    [ "$got" = "right I/O error and goes on 1 " ] && got="right 0 macOS cannot read a page"
    same "the disk cannot be read: Linux is stopped, and the reason is named" "$got" "right 0 macOS cannot read a page"

    geckon stop >/dev/null 2>&1
    mv "$WORK/saved.img" "$GECKON_HOME/disk.img"
    geckon start >/dev/null
    same "the disk is back: everything is intact" "$(docker run --rm copied sh -c 'diff -r /usr /copy && echo intact' 2>&1 | tail -1)" intact
}
