stop_group() {
    # Redis writes its data to the disk only when it is stopped, and the memory of a sleeping one is in swap then.
    # When stopped, the second container prints how many megabytes of its memory are still there.
    cat >"$WORK/store.yml" <<'YML'
services:
  redis: {image: "redis:7-alpine", command: redis-server --save 3600 1, ports: ["28701:6379"], volumes: ["data:/data"]}
  memory:
    image: node:22-alpine
    command: ["node", "-e", "const all = require('crypto').randomBytes(2e8); process.on('SIGTERM', () => { console.log(require('fs').readFileSync('/proc/self/status', 'utf8').match(/VmSwap:\\s+(\\d+)/)[1] >> 10); process.exit() }); setInterval(() => all, 1e6)"]
volumes: {data: }
YML
    store() { docker compose -p store -f "$WORK/store.yml" "$@" 2>&1; }
    redis() { docker exec store-redis-1 redis-cli "$@" 2>/dev/null; }
    loaded() { [ "$(redis ping)" = PONG ]; }

    timed() {
        local what=$1 begin=$SECONDS
        shift
        "$@" >"$WORK/said" 2>&1
        took=$((SECONDS - begin))
        echo "     $what: $took s"
    }

    nap() { # the memory goes to the disk, and macOS forgets it, as after a night
        redis incr naps >/dev/null
        geckon sleep store >/dev/null || echo "FAIL store did not fall asleep"
        local was=0 now=1
        while [ "$now" != "$was" ]; do
            was=$now
            sleep 1
            now=$(du -m "$GECKON_HOME/swap.img" | cut -f1)
        done
        python3 "$TESTS/store.py" forget "$GECKON_HOME/swap.img"
    }

    kept() {
        wait_for loaded
        same "$1" "$(redis dbsize) keys, sleep $(redis get naps)" "100001 keys, sleep $2"
    }

    store up -d >/dev/null
    wait_for loaded
    python3 "$TESTS/store.py" fill 28701 100000
    redis set naps 0 >/dev/null
    timed "an awake container stops" docker stop store-redis-1
    docker start store-redis-1 >/dev/null
    kept "an awake Redis saved everything" 0

    nap
    timed "a sleeping container on compose restart" store restart
    kept "compose restart of a sleeping Redis" 1

    nap
    redis ping >/dev/null
    timed "one that has just woken up" docker stop store-redis-1 store-memory-1
    docker start store-redis-1 store-memory-1 >/dev/null
    kept "docker stop right after waking up" 2

    docker run -d --name slow --stop-timeout 40 -v slow:/v alpine \
        sh -c 'trap "sleep 32; echo ok >/v/done; exit" TERM; while :; do sleep .2; done' >/dev/null

    # This Redis under tini writes for over 10 s, after which Docker kills. It waits between keys, as on a slow disk.
    docker run -d --init --name keeper -v keeper:/data redis:7-alpine redis-server --save 3600 1 >/dev/null
    keeper() { docker exec keeper redis-cli "$@" 2>/dev/null; }
    sleep 1
    docker exec keeper redis-benchmark -t set -r 20000 -n 100000 -d 1000 -P 64 -q >/dev/null
    keeper config set rdb-key-save-delay 700 >/dev/null
    local keys
    keys=$(keeper dbsize)
    nap
    timed "geckon stop with a container that needs 32 s" geckon stop
    same "geckon stop says what it is waiting for" "$(grep -q 'waiting for .*slow' "$WORK/said" && echo yes)" yes

    geckon start >/dev/null
    docker start store-redis-1 >/dev/null
    kept "geckon stop with a sleeping Redis" 3

    local code
    code=$(docker inspect -f '{{.State.ExitCode}}' keeper)
    docker start keeper >/dev/null
    wait_for keeper get key
    same "one that is still writing its data is not killed" "code $code, keys $(keeper dbsize)" "code 0, keys $keys"
    echo "     left in swap when stopped, MB: $(docker logs store-memory-1 2>&1 | tr '\n' ' ')"
    same "memory comes back before the stop" "$(docker logs store-memory-1 2>&1 | awk '$1 < 30' | grep -c .)" 3
    same "stop_grace_period of 40 s is respected" "$(docker run --rm -v slow:/v alpine cat /v/done)" ok

    # geckon stop does not wait for the deaf either, asleep or not. One that has just got work has 10 seconds, as with
    # Docker: this one keeps everything in memory and writes every 5 seconds.
    docker rm -f keeper store-redis-1 store-memory-1 >/dev/null
    docker run -d --name deaf alpine sleep 999 >/dev/null
    docker run -d --name drowsy node:22-alpine node -e 'setInterval(() => {}, 1e6)' >/dev/null
    docker run -d --name late -p 28702:80 -v late:/data node:22-alpine \
        node -e 'let all = ""; setInterval(() => require("fs").writeFileSync("/data/all", all), 5000); require("http").createServer((q, s) => { all += q.url; s.end() }).listen(80)' >/dev/null

    # And a neighbor that has heard the request still hands its last record to the one that has not.
    docker network create pair >/dev/null
    docker run -d --log-opt max-size=10m --name keep --network pair -v late:/data node:22-alpine \
        node -e 'require("net").createServer(c => c.on("data", data => setTimeout(() => require("fs").writeFileSync("/data/near", data), 5000))).listen(80)' >/dev/null
    docker run -d --log-opt max-size=10m --name give --network pair alpine \
        sh -c 'trap "sleep 2; echo last | nc -w 1 keep 80; exit" TERM; while :; do sleep .2; done' >/dev/null
    sleep 11
    geckon sleep drowsy >/dev/null
    curl -s -o /dev/null localhost:28702/last
    timed "geckon stop right after a request" geckon stop
    geckon start >/dev/null
    same "what came before geckon stop is written down" \
        "$(docker run --rm -v late:/data alpine cat /data/all) $((took < 20))" \
        "/last 1"
    same "the last record of a neighbor at geckon stop has arrived" "$(docker run --rm -v late:/data alpine cat /data/near)" last

    docker start deaf drowsy >/dev/null
    sleep 11
    geckon sleep drowsy >/dev/null
    timed "geckon stop with the deaf ones" geckon stop
    same "there is no need to wait for them" "$((took < 8))" 1

    # Four sleep, and together their memory is twice what Linux has. Waking together, they would take it from each other.
    GECKON_MEMORY_MB=1024 geckon start >/dev/null
    local name big="big1 big2 big3 big4"
    pong() { [ "$(docker exec "$1" redis-cli ping 2>/dev/null)" = PONG ]; }
    for name in $big; do
        docker run -d --name $name -v $name:/data redis:7-alpine redis-server --save 3600 1 --enable-debug-command yes >/dev/null
    done
    for name in $big; do
        wait_for pong $name
        docker exec $name redis-cli debug populate 6000000 key 10 >/dev/null
        geckon sleep $name >/dev/null
    done
    sleep 2
    timed "geckon stop when the sleeping ones do not fit into memory together" geckon stop
    same "geckon stop says what is still asleep" "$(grep -c 'waiting for .*(asleep)' "$WORK/said" | grep -vc '^0')" 1

    geckon start >/dev/null
    code=$(docker inspect -f '{{.State.ExitCode}}' $big | tr '\n' ' ')
    docker start $big >/dev/null
    keys=$(
        for name in $big; do
            wait_for pong $name || wait_for pong $name
            docker exec $name redis-cli dbsize
        done | tr '\n' ' '
    )
    same "and all of them keep their data" \
        "codes $code, keys $keys" \
        "codes 0 0 0 0 , keys 6000000 6000000 6000000 6000000 "
}
