network_group() {
    docker run -d --name server -v "$TESTS:/t:ro" -p 28400:7100 -p 28401:7101/udp -p 28403:7104 node:22-alpine \
        node /t/network.js server >/dev/null
    node "$TESTS/network.js" server &
    local server=$!
    wait_for listens 7100

    # Linux itself checks a silent connection (TCP keepalive) and cuts it if nobody answers. Node asks
    # for this in every request, so an answer that took longer than 11 seconds never reached the program.
    docker run -d --name silent -p 28404:6379 redis:7-alpine redis-server --tcp-keepalive 1 >/dev/null
    wait_for listens 28404
    (
        sleep 13
        printf 'PING\r\n'
        sleep 1
    ) | nc 127.0.0.1 28404 >"$WORK/silent.in" &
    docker exec server \
        node -e 'const s = require("net").connect(7100, "host.docker.internal", () => { s.setKeepAlive(true, 1000); setTimeout(() => s.write("\0"), 13000) })
        s.on("data", () => s.end(console.log("+PONG"))); s.on("error", e => console.log(e.code))' >"$WORK/silent.out" &
    echo "     from Mac:   $(node "$TESTS/network.js" client 127.0.0.1 28400 20 | tee "$WORK/in")"
    same "data from the Mac to a container" "$(grep -c ^match "$WORK/in")" 1
    echo "     from Linux: $(
        docker run --rm -v "$TESTS:/t:ro" node:22-alpine node /t/network.js client host.docker.internal 7100 20 | tee "$WORK/out"
    )"
    same "data from a container to the Mac" "$(grep -c ^match "$WORK/out")" 1
    same "silent connections are not cut" "$(cat "$WORK"/silent.* | tr -d '\r' | xargs)" "+PONG +PONG"
    docker rm -f silent >/dev/null

    kill $server

    docker network create near >/dev/null
    docker run -d --name near --network near -v "$TESTS:/t:ro" node:22-alpine node /t/network.js server >/dev/null
    sleep 1
    echo "     to a neighbor: $(
        docker run --rm --network near -v "$TESTS:/t:ro" node:22-alpine node /t/network.js client near 7100 10 | tee "$WORK/near"
    )"
    same "data between neighbors" "$(grep -c ^match "$WORK/near")" 1
    # Linux does not see most packets of neighbors, but should not remember a closed connection for five more days. The third column is
    # how many seconds the record has left.
    same "Linux soon forgets closed connections of neighbors" "$(
        docker run --rm --network container:near --cap-add NET_ADMIN alpine sh -c '
            apk add -q --no-cache conntrack-tools
            conntrack -L 2>/dev/null | awk "/dport=7100/ { all++ } /dport=7100/ && \$3 > 300 { late++ } END { print (all > 0), late + 0 }"'
    )" "1 0"
    same "a rule inside a container stops a connection that has already begun" "$(
        docker run --rm --network near --cap-add NET_ADMIN -v "$TESTS:/t:ro" node:22-alpine sh -c '
            apk add -q --no-cache iptables
            node /t/neighbor.js near 7100'
    )" "runs stands runs errors 0"

    for last in "480 1000 0" "32 1000000 1000"; do
        node "$TESTS/reset.js" server 7102 $last >"$WORK/last" &
        local server=$!
        wait_for listens 7102
        docker exec server node /t/reset.js client host.docker.internal 7102 $last
        wait $server
        same "the last data before a connection breaks ($last)" "$(cat "$WORK/last")" "${last%% *}"
    done
    python3 "$TESTS/busy.py" 7103 64 1500000 >"$WORK/last" &
    server=$!
    wait_for listens 7103
    docker exec server node /t/reset.js client host.docker.internal 7103 64 1500000 600 end
    wait $server
    same "data before the break while a program on the Mac writes" "$(cat "$WORK/last")" 64

    docker exec -d server node /t/reset.js hasty 7104 8000
    wait_for python3 "$TESTS/hasty.py" 28403 1 8000
    same "the answer of a server that did not read the whole request" "$(python3 "$TESTS/hasty.py" 28403 480 8000)" 480

    docker run -d --init --name sink -p 28402:9 node:22-alpine node -e '
        require("net").createServer({allowHalfOpen: true}, s => { let n = 0; s.on("data", d => n += d.length); s.on("end", () => s.end(String(n))) }).listen({port: 9, backlog: 4096})' >/dev/null
    sleep 1
    same "32 streams from the Mac at once: the network does not freeze" "$(python3 -c "
import socket
from concurrent.futures import ThreadPoolExecutor
def push(_):
    try:
        s = socket.create_connection(('127.0.0.1', 28402), 10); block = b'x' * (1 << 20)
        for _ in range(150): s.sendall(block)
        s.shutdown(1); return int(s.recv(99)) == 150 << 20
    except OSError: return False
print(sum(ThreadPoolExecutor(32).map(push, range(32))))")" 32
    same "3 times 1000 connections from the Mac at once" "$(
        for _ in 1 2 3; do
            python3 "$TESTS/crowd.py" 28402 1000
            sleep 1
        done | uniq -c | xargs
    )" "3 1000"

    # One answer out of three from outside is enough: on a busy Mac such packets get lost without geckon too.
    same "ping to this Mac and out to the internet" "$(
        docker run --rm alpine \
            sh -c "ping -c 3 -W 2 $(ifconfig | awk '/inet / && !/ 127\./ { print $2; exit }') | grep -c '64 bytes'; ping -c 3 -W 2 1.1.1.1 | grep -cm 1 '64 bytes'" |
            xargs
    )" "3 1"
    same "host-gateway is the Mac" \
        "$(docker run --rm --add-host mac:host-gateway alpine awk '$2 == "mac" { print $1 }' /etc/hosts)" \
        192.168.127.254
    same "all names of the Mac" "$(
        docker run --rm alpine \
            sh -c 'for n in host.docker.internal gateway.docker.internal docker.for.mac.localhost docker.for.mac.host.internal host.containers.internal host.orb.internal; do getent hosts $n || echo "no $n"; done | cut -d" " -f1 | sort -u'
    )" 192.168.127.254

    docker run -d --name clock -p 28099:80 node:22-alpine \
        node -e 'require("http").createServer((q, r) => r.end(String(Date.now()))).listen(80)' >/dev/null

    # The time on the Mac before and after the answer, the clock of Linux in between. Of 20 answers take the fastest.
    wait_for answers http://localhost:28099
    same "the clocks of Linux and the Mac differ by less than 0.1 s" "$(python3 -c '
import time, urllib.request
def gap():
    sent = time.time(); there = int(urllib.request.urlopen("http://127.0.0.1:28099").read()) / 1000; took = time.time() - sent
    return took, abs(there - sent - took / 2)
print(min(gap() for _ in range(20))[1] < .1)')" True

    docker rm -f clock >/dev/null
    same "an unknown name" "$(docker run --rm alpine nslookup nothing.invalid 2>&1 | grep -c NXDOMAIN)" 1
    same "a refused connection is seen at once" \
        "$(docker run --rm alpine sh -c 'nc -w 5 host.docker.internal 1; echo $?' 2>/dev/null)" \
        1

    # Neighbors in a network talk past iptables, but everything that Docker forbids stays forbidden.
    same "neighbors talk past iptables" \
        "$(docker run --rm --net host alpine cat /proc/sys/net/bridge/bridge-nf-call-iptables)" \
        0

    docker network create open >/dev/null
    docker network create --internal inner >/dev/null
    for name in open inner; do
        docker run -d --name $name --network $name --restart always nginx:alpine >/dev/null
    done
    sleep 1

    see() { # whose network, to whom
        docker run --rm --network "$1" alpine wget -qO- -T 2 \
            "http://$(docker inspect -f "{{.NetworkSettings.Networks.$2.IPAddress}}" "$2")" 2>/dev/null |
            grep -c '<title>Welcome to nginx'
    }

    same "a network sees its own containers and no others" \
        "$(see open open) $(see inner inner) $(see open inner) $(see inner open)" \
        "1 1 0 0"

    docker network create -o com.docker.network.bridge.enable_icc=false closed >/dev/null
    docker run -d --name closed --network closed --restart always nginx:alpine >/dev/null
    sleep 1
    same "a network with enable_icc=false: the neighbor is closed" "$(see closed closed)" 0

    geckon stop >/dev/null
    geckon start >/dev/null
    wait_for docker exec closed true
    same "after a restart too" "$(see closed closed) $(see open open) $(see open inner)" "0 1 0"
}
