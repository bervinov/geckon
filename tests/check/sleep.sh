sleep_group() {
    cat >"$WORK/shop.yml" <<'YML'
services:
  web: {image: "nginx:alpine", ports: ["28301:80"], volumes: ["./edited:/w"], depends_on: {cache: {condition: service_healthy}}}
  cache: {image: "redis:7-alpine", ports: ["28302:6379"], healthcheck: {test: redis-cli ping, start_period: 20s, start_interval: 1s},
    mem_limit: 2g, memswap_limit: 2g} # swap is not allowed, but that does not apply to sleep
YML
    shop() { docker compose -p shop -f "$WORK/shop.yml" "$@" 2>&1; }
    nap() { geckon sleep shop >/dev/null || echo "FAIL shop did not fall asleep"; }
    shop up -d >/dev/null
    wait_for answers http://localhost:28301
    docker exec shop-cache-1 redis-benchmark -t set -r 1000000 -n 1000000 -d 300 -P 64 -q >/dev/null
    local keys
    keys=$(docker exec shop-cache-1 redis-cli dbsize)
    echo "     memory before:  $(geckon status | sed -n 's/^memory *//p')"

    # One that asks Docker about its neighbors would take a woken one for sick (see meddlers, src/projects/group.rs).
    judge() {
        docker rm -f judge
        docker tag redis:7-alpine autoheal
        docker run -d --name judge "$@" -v /var/run/docker.sock:/d:ro autoheal
    } >/dev/null 2>&1

    judge
    sleep 12
    same "stays awake next to autoheal" "$(state shop | grep -c 'stays awake: judge watches Docker')" 1
    judge --label geckon.sleep=on
    docker network create apart >/dev/null
    docker run -d --name blind --network apart autoheal >/dev/null # without Docker, and nobody near it can ask for it
    for _ in $(seq 90); do
        sleep 1
        state shop | grep -q asleep && break
    done
    same "the whole project fell asleep" "$(paused shop)" 2
    docker rm -f judge blind >/dev/null
    same "docker inspect shows a sleeping container as it was, and does not wake it" \
        "$(docker inspect -f '{{.State.Status}} {{.State.Health.Status}}' shop-cache-1) $(paused shop)" "running healthy 2"
    same "so does a list of running containers, only its text says that it is paused" \
        "$(docker ps --filter name=shop-cache-1 --filter status=running --format '{{.State}}, {{.Status}}' | sed 's/Up .* (/Up (/') $(paused shop)" \
        "running, Up (Paused) 2"

    sleep 12
    echo "     memory asleep:  $(geckon status | sed -n 's/^memory *//p')"

    # Free pages that the processors keep in reserve do not get back to the Mac.
    same "less than 64 MB in the reserves of the processors" \
        "$(docker run --rm alpine awk '$1 == "count:" { pages += $2 } END { print (pages < 16384) }' /proc/zoneinfo)" \
        1

    local stored
    stored=$(state shop | sed -n 's/.*, \([0-9]*\) MB of its memory.*/\1/p')
    same "status tells how much memory is on disk" "$((${stored:-0} > 200))" 1

    # Without the last megabytes a woken container would read itself from disk page by page (see reclaim in geckon-ctl).
    # Some are files, and geckon-cache takes those bit by bit later, so we leave a margin. On a busy Mac it takes longer.
    local left
    for _ in 1 2 3; do
        left=$(
            docker run --rm --cgroupns=host alpine cat "/sys/fs/cgroup/docker/$(docker inspect -f '{{.Id}}' shop-cache-1)/memory.current"
        )
        [ $((left >>= 20)) -lt 10 ] && break
        sleep 1
    done
    same "a sleeping container keeps about 8 MB" "$((left > 3 && left < 10 ? 8 : left))" 8
    same "the ban on swap is back after the memory has moved out" "$(
        docker run --rm --cgroupns=host alpine cat "/sys/fs/cgroup/docker/$(docker inspect -f '{{.Id}}' shop-cache-1)/memory.swap.max"
    )" 0

    # The Mac waits for this push a minute at most, then it is cut halfway (see reclaim in geckon-ctl). The ban returns even so.
    docker run -d --name cut -m 600m --memory-swap 600m alpine \
        sh -c '{ base64 -w 0 /dev/urandom | head -c 300000000; sleep 99; } | tail' >/dev/null
    sleep 4
    docker pause cut >/dev/null
    same "and after a push that was cut short" "$(
        docker run --rm --privileged --pid=host alpine nsenter -t 1 -m -- \
            sh -c "cd /sys/fs/cgroup/docker/$(docker inspect -f '{{.Id}}' cut) && { echo reclaim \${PWD##*/} | /etc/geckon-ctl & }
        i=0; until grep -qx max memory.swap.max || [ \$((i += 1)) -gt 3000 ]; do :; done; kill \$!; wait; cat memory.swap.max"
    )" 0

    docker rm -f cut >/dev/null
    same "50 requests at once to a sleeping project" \
        "$(seq 50 | xargs -P 50 -I{} curl -s -m 20 -o /dev/null -w '%{http_code}\n' localhost:28301 | grep -c 200)" \
        50
    same "the whole project woke up, all keys are there" "$(
        docker ps --filter status=paused --filter name=shop- --format '{{.Names}} is paused '
    )$(
        docker exec shop-cache-1 redis-cli dbsize
    )" "$keys"
    same "an open connection survives the sleep" "$(python3 -c "
import socket, subprocess
s = socket.create_connection(('localhost', 28302), 5); s.sendall(b'PING\r\n'); s.recv(99)
subprocess.run(['$BIN', 'sleep', 'shop'], stdout=subprocess.DEVNULL, check=True)
s.sendall(b'PING\r\n'); print(s.recv(99).decode().strip())")" +PONG

    # News of a request used to come late. After a slow answer, a new request to a project just put to sleep waited two
    # seconds; after a quick one, the old request woke it up. The bug was late every time, a busy Mac only now and then.
    late() {
        python3 - "$BIN" <<'P'
import socket, subprocess, sys, time
s = socket.create_connection(("localhost", 28302), 5)
def nap(ask):
    s.sendall(ask); s.recv(99)
    subprocess.run([sys.argv[1], "sleep", "shop"], stdout=subprocess.DEVNULL, check=True)
def wait():
    nap(b"BLPOP none 1\r\n"); began = time.time(); s.sendall(b"PING\r\n"); s.recv(99); return time.time() - began
print("at once" if any(wait() < 2 for _ in range(3)) else "slow")
nap(b"PING\r\n"); time.sleep(2)
P
    }

    same "a project put to sleep right after a request is woken only by a new one, and at once" "$(late) $(paused shop)" "at once 2"

    nap
    echo x >"$WORK/edited/file"
    wait_for eval '[ "$(paused shop)" = 0 ]'
    same "an edit on the Mac wakes it" "$(paused shop)" 0

    # Requests about edits are rate-limited. The second edit got lost, and an old request must not wake a later sleeper.
    nap
    echo 2 >"$WORK/edited/file"
    wait_for eval '[ "$(paused shop)" = 0 ]'
    same "and so does the next one, right after a new sleep" "$(paused shop)" 0

    echo 3 >"$WORK/edited/file"
    echo 4 >"$WORK/edited/more"
    sleep .6
    nap
    sleep 2
    same "a project put to sleep right after edits stays asleep" "$(paused shop)" 2

    # It freezes half a second after the previous request: the new one comes just before, at that moment or just after.
    same "requests while it falls asleep" "$(
        for i in $(seq 20); do
            geckon sleep shop >/dev/null 2>&1 &
            sleep "0.$((380 + i * 8))"
            curl -s -m 9 -o /dev/null -w '%{http_code}\n' localhost:28301
            wait $!
        done | grep -c 200
    )" 20

    # A program that a long sleep harms (see gunicorn.js): the first request was refused, and its worker died.
    docker run -d --name first -p 28303:80 -v "$TESTS/gunicorn.js:/gunicorn.js:ro" node:22-alpine node /gunicorn.js >/dev/null
    wait_for answers http://localhost:28303
    sleep 1
    same "the first request after a long sleep" "$(
        for _ in 1 2 3 4 5; do
            geckon sleep first >/dev/null
            sleep 4
            curl -s -m 9 -w ' %{http_code}\n' localhost:28303
        done | uniq -c | awk '{ print $1, $NF }'
    )" "5 200"

    sleep 5
    same "the main process that was held back carries on" \
        "$(docker exec first sh -c 'cat /proc/[0-9]*/stat' | awk '/\) T / { held++ } /\(gunicorn/ { alive++ } END { print held + 0, alive }')" \
        "0 2"

    # The disk can be busy, and a program reads its memory back longer than we wait for the rest (see geckon-helper.c).
    docker run -d --name slowly --device-read-iops /dev/vdc:400 -p 28304:80 -v "$TESTS/gunicorn.js:/gunicorn.js:ro" \
        node:22-alpine node /gunicorn.js >/dev/null
    wait_for answers http://localhost:28304
    sleep 1
    geckon sleep slowly >/dev/null
    sleep 4
    same "and when the disk is slow" "$(curl -s -m 9 -o /dev/null -w '%{http_code}' localhost:28304)" 200
    docker rm -f first slowly >/dev/null

    # macOS counts a page of Linux that the disk has touched twice until geckon drops the second count: every 10 seconds
    # if memory has changed. A project that falls asleep writes all its memory to disk but takes less in the end, and
    # such a fall was missed: hundreds of MB too many. We begin right after a drop, so the next one sees the fall.
    twice() { footprint "$(pid 2)" | awk '/ Untagged$/ { print int($1 * (/ MB/ ? 1 : / GB/ ? 1024 : 0)) }'; }
    once() { [ "$(twice)" -lt 20 ]; }

    from_disk() {
        docker run --rm --privileged alpine dd if=/dev/vda of=/dev/null bs=1M count=250 skip="$1" 2>/dev/null
    }

    docker run -d --name heavy -p 28305:80 node:22-alpine \
        node -e 'const all = Buffer.alloc(3e8, 1); require("http").createServer((q, s) => s.end("" + all[0])).listen(80)' >/dev/null
    docker run -d --name gone node:22-alpine node -e 'const all = Buffer.alloc(1e9, 1); setInterval(() => all, 1e6)' >/dev/null
    sleep 2
    from_disk 1000
    for _ in $(seq 60); do
        code http://localhost:28305 >/dev/null
        once && break
        sleep .2
    done
    docker rm -f gone >/dev/null
    geckon sleep heavy >/dev/null
    from_disk 2000
    for _ in $(seq 40); do
        sleep 1
        once && break
    done
    same "memory moved to disk is not counted twice" "$(once && echo right || echo "$(twice) MB too many")" right
    docker rm -f heavy >/dev/null

    nap
    same "docker exec wakes it" "$(docker exec shop-cache-1 redis-cli ping)" PONG

    # Docker learns about the wake-up later than the containers: clients do not wait for it, but Docker commands do.
    inside() { docker run --rm --privileged --pid=host "$@"; }
    nap
    inside -d alpine sh -c 'sleep 1; kill -STOP $(pidof dockerd); sleep 6; kill -CONT $(pidof dockerd)' >/dev/null
    sleep 2
    same "dockerd hangs: a sleeping project answers at once, docker exec waits for it" \
        "$(curl -s -m 4 -o /dev/null -w '%{http_code}' localhost:28301) $(docker exec shop-cache-1 redis-cli ping)" \
        "200 PONG"

    nap
    inside alpine sh -c 'kill -9 $(pidof geckon-helper)'
    answers http://localhost:28301
    nap
    same "the helper in Linux is killed: the project wakes up, the helper is started again" \
        "$(code http://localhost:28301) $(inside alpine pidof geckon-helper | wc -l | tr -d ' ')" \
        "200 1"

    listener() { inside alpine ps -o pid,args | awk '/VSOCK-LISTEN/ { print $1; exit }'; }
    was=$(listener)
    inside alpine kill -9 "$was"
    sleep 1
    now=$(listener)
    same "the program that carries out commands from the Mac is killed: it is started again too" \
        "$([ "$was" ] && [ "$now" ] && [ "$now" != "$was" ] && echo yes)" yes

    docker pause shop-cache-1 >/dev/null
    nap
    same "sleep does not lift a pause made by hand" "$(code http://localhost:28301) $(paused shop)" "200 1"

    docker unpause shop-cache-1 >/dev/null
    nap
    same "compose restart of a sleeping project" "$(shop restart web | grep -c Started)" 1

    sleep 1
    nap
    docker unpause shop-web-1 shop-cache-1 >/dev/null
    sleep 2
    same "docker unpause is noticed" "$(state shop | grep -c running)" 1

    docker network create crowd >/dev/null
    for i in $(seq 20); do
        docker run -d --rm --name "crowd-$i" --network crowd redis:7-alpine >/dev/null &
    done
    wait
    sleep 3
    frozen() { docker ps -q --filter status=paused --filter network=crowd | wc -l | tr -d ' '; }
    same "20 containers fall asleep and wake up, every one" "$(
        for _ in 1 2 3; do
            geckon sleep crowd-7 >/dev/null
            frozen
            geckon wake crowd-7 >/dev/null
            frozen
        done | tr '\n' ' '
    )" "20 0 20 0 20 0 "

    nap
    same "from another container through the Mac" \
        "$(docker run --rm alpine wget -qO- -T 9 http://host.docker.internal:28301 | grep -c '<title>Welcome to nginx')" \
        1

    nap
    same "a new container in the network of a sleeping project" \
        "$(docker run --rm --network shop_default alpine wget -qO- -T 9 http://web | grep -c '<title>Welcome to nginx')" \
        1

    nap
    same "compose up, ps and logs of a sleeping project" \
        "$(shop up -d | grep -c Running) $(shop ps -q | grep -c .) $(shop logs web | grep -m1 -c 'GET / ')" \
        "2 2 1"

    # For up to half a minute after a sleep Docker takes cache for unhealthy, and compose would not start the new web.
    nap
    sed -i '' 's/web: {/&environment: {NEW: 1}, /' "$WORK/shop.yml"
    same "compose up with a change in a sleeping project" \
        "$(shop up -d >/dev/null; echo $?) $(wait_for answers http://localhost:28301; echo $?)" \
        "0 0"

    nap
    geckon stop >/dev/null
    geckon start >/dev/null
    docker start shop-cache-1 >/dev/null
    loaded() { docker exec shop-cache-1 redis-cli ping | grep -q PONG; }
    wait_for loaded
    same "data after a shutdown while asleep" "$(docker exec shop-cache-1 redis-cli dbsize)" "$keys"
}
