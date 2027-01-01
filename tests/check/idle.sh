idle_group() {
    # What must not fall asleep: sleep would silently stop its work. And what may, although something happens in it.
    docker run -d --init --name bot -p 28310:80 alpine sh -c 'while :; do nc -w 20 1.1.1.1 80; done' >/dev/null
    docker run -d --init --name busy -p 28311:80 alpine sh -c 'while :; do :; done' >/dev/null
    docker run -d --init --name worker alpine sleep 999 >/dev/null
    docker run -d --name pinned --label geckon.sleep=off -p 28312:80 nginx:alpine >/dev/null
    docker run -d --init --name cron -p 28313:80 alpine crond -f >/dev/null
    # This is how Docker in a container and systemd arrange their programs: nobody is left in the group of the container itself.
    docker run -d --init --name nested --privileged -p 28322:80 alpine sh -c '
        mkdir /sys/fs/cgroup/init
        for one in $(cat /sys/fs/cgroup/cgroup.procs); do echo $one >/sys/fs/cgroup/init/cgroup.procs; done; while :; do :; done' >/dev/null
    docker run -d --name puma -p 28321:80 node:22-alpine \
        node -e 'process.title = "puma: cluster worker 0: 7 [shop]"; setInterval(() => {}, 1e9)' >/dev/null
    python3 "$TESTS/nap.py" hold 28390 &
    local hold=$!
    wait_for listens 28390

    # -i: without input nc would close its half of the connection, and Linux too forgets such a connection in a minute.
    docker run -di --init --name office -p 28314:80 alpine sh -c 'while :; do nc host.docker.internal 28390; sleep 1; done' >/dev/null
    docker run -d --name checked --health-cmd 'sleep 3' --health-interval 1s -p 28315:80 nginx:alpine >/dev/null
    docker run -d --name tab -p 28316:80 -v "$TESTS/tab.js:/tab.js:ro" node:22-alpine node /tab.js >/dev/null
    docker run -dit --name shell -p 28317:80 alpine >/dev/null
    docker run -d --name patient -p 28318:6379 redis:7-alpine >/dev/null
    docker run -d --name base -p 28319:6379 redis:7-alpine >/dev/null
    docker run -d --init --name linked --link base -p 28320:80 alpine \
        sh -c 'while :; do nc -l -p 80 -e sh -c "echo PING | nc -w 5 base 6379"; done' >/dev/null 2>&1
    wait_for answers http://localhost:28316
    python3 "$TESTS/nap.py" tab 28316 "$BIN" >"$WORK/tab" 2>&1 &
    local talks=$!
    python3 "$TESTS/nap.py" tty shell "$BIN" >"$WORK/shell" 2>&1 &
    talks="$talks $!"
    python3 "$TESTS/nap.py" long 28318 >"$WORK/long" 2>&1 &
    talks="$talks $!"
    for name in bot busy nested worker pinned cron puma office; do
        for _ in $(seq 20); do
            state $name | grep -q 'stays awake' && break
            sleep 1
        done
        same "$name stays awake" "$(state $name | grep -c 'stays awake')" 1
    done
    wait $talks
    same "a tab with a WebSocket lets it sleep and then wakes it" "$(cat "$WORK/tab")" answered
    same "docker attach comes alive when a key is pressed" "$(cat "$WORK/shell")" 42
    same "a long request got its answer" "$(cat "$WORK/long")" "answer in time"

    geckon sleep patient >/dev/null
    same "docker stop of a sleeping container" \
        "$(time_of docker stop patient) $(docker inspect -f '{{.State.ExitCode}}' patient)" \
        "fast 0"

    for _ in $(seq 40); do
        state checked | grep -q asleep && state base+linked | grep -q asleep && break
        sleep 1
    done
    same "a healthcheck lets it sleep" "$(state checked | grep -c asleep)" 1
    same "a container with --link wakes up together with its database" \
        "$(docker inspect -f '{{.State.Paused}}' base) $(nc -w 9 localhost 28320 </dev/null | tr -d '\r')" \
        "true +PONG"

    kill $hold
}
