deaf_group() {
    # They do not hear the request to stop, and Docker would kill them only after 10 seconds. Do not hurry the others.
    local web='require("http").createServer((q, s) => s.end()).listen(80)' name
    new() { docker run -d --log-opt max-size=10m --name "$@" >/dev/null; }

    timed() { # name and command; for those used just now the time counts from that use
        local begin=$SECONDS
        case $1 in
            exec | memory | young | mate) begin=$entered ;;
        esac
        "${@:2}" >/dev/null 2>&1
        echo "$1 $((SECONDS - begin)) $(docker inspect -f '{{.State.ExitCode}} {{.State.Status}}' "$1")"
    }

    new sleep alpine sleep 999
    new shell alpine sh -c 'while :; do sleep 1; done'
    new node node:22-alpine node -e "$web"
    new always --restart always alpine sleep 999
    new int --stop-signal INT node:22-alpine node -e "$web"
    new again node:22-alpine node -e "$web"
    new alive alpine sleep 999
    new asleep -p 28901:80 node:22-alpine node -e "$web"
    new tini --init alpine sleep 999
    new trap alpine sh -c 'trap exit TERM; while :; do sleep .2; done'
    new redis redis:7-alpine
    new nginx nginx:alpine
    new postgres -e POSTGRES_PASSWORD=x postgres:17-alpine
    for name in on once; do
        new $name node:22-alpine node -e "process.$name('SIGTERM', () => setTimeout(process.exit, 4000)); $web"
    done
    new ignore alpine sh -c 'trap "" TERM; while :; do sleep 1; done'
    new busy alpine sh -c 'while :; do :; done'
    new writer alpine sh -c 'while :; do dd if=/dev/zero of=/f bs=4k count=1 conv=fsync 2>/dev/null; sleep .02; done'
    new given alpine sleep 999
    new limit --stop-timeout 5 alpine sleep 999

    # This one keeps everything in memory and writes every 5 seconds. It is deaf, but saves what came right before the stop.
    new memory -p 28902:80 -v memory:/data node:22-alpine \
        node -e 'let all = ""; setInterval(() => require("fs").writeFileSync("/data/all", all), 5000); require("http").createServer((q, s) => { all += q.url; s.end() }).listen(80)'

    # This one gets work over a connection it opened itself. Another comes for work every 3 seconds, with a new connection
    # each time. And somebody will run docker exec in a neighbor of mate.
    python3 -c '
import socket, threading, time
def serve(client):
    if client.recv(1) == b"w": time.sleep(99)
server = socket.create_server(("127.0.0.1", 28903))
while True: threading.Thread(target=serve, args=(server.accept()[0],), daemon=True).start()' 2>/dev/null &
    local giver=$!
    local call='const call = kind => require("net").connect(28903, "host.docker.internal").on("connect", function() { this.write(kind) }).on("error", () => setTimeout(call, 300, kind))'
    new worker node:22-alpine node -e "$call; call('w')"
    new poller node:22-alpine node -e "$call; setInterval(call, 3000, 'x')"
    for name in exec mate; do
        new $name --label com.docker.compose.project=team alpine sleep 999
    done

    # Not the signal from its settings: unless Docker itself kills it, a container with restart: always starts again.
    new other --restart always --stop-signal TERM alpine sleep 999

    # These hear the request: one tells another to stop and waits for it, one ends its work and signals itself again.
    new boss alpine sh -c 'trap "trap - TERM; kill 0" TERM; sh -c "trap \"sleep 4; exit\" TERM; while :; do sleep .1; done" & wait; wait'
    new self alpine sh -c 'trap "trap - TERM; kill \$\$; sleep 4; exit 5" TERM; while :; do sleep .2; done'

    # web has a connection open to cache. When cache ends, it closes, but that is not work, and there is no need to wait.
    docker network create near >/dev/null
    new cache --network near redis:7-alpine
    new web --network near node:22-alpine \
        node -e 'setInterval(() => {}, 1e6); (function go() { require("net").connect(6379, "cache").on("error", () => setTimeout(go, 300)) })()'

    # A neighbor has heard the request and hands its last record to one that has not, and that one writes to disk after 5
    # seconds. With Docker it has the time. For this the first neighbor connects after 2 seconds, the second has had its
    # connection open for a long time, and the third (depends_on) ends before the second of the pair is asked to stop.
    local keep='require("net").createServer(c => c.on("data", data => setTimeout(() => require("fs").appendFileSync("/data/all", data), 5000))).listen(80)'
    local open='let c; (function go() { c = require("net").connect(80, "store2").on("error", () => setTimeout(go, 300)) })(); process.on("SIGTERM", () => setTimeout(() => c.end("2\n", () => process.exit()), 2000))'
    cat >"$WORK/near.yml" <<YML
services:
  store1: &store {image: "node:22-alpine", command: [node, -e, '$keep'], volumes: ["data:/data"], logging: &log {options: {max-size: 10m}}}
  store2: *store
  store3: *store
  feeder1: {logging: *log, image: alpine, command: [sh, -c, 'trap "sleep 2; echo 1 | nc -w 1 store1 80; exit" TERM; while :; do sleep .2; done']}
  feeder2: {logging: *log, image: "node:22-alpine", command: [node, -e, '$open']}
  feeder3: {logging: *log, image: alpine, command: [sh, -c, 'trap "echo 3 | nc -w 1 store3 80; exit" TERM; while :; do sleep .2; done'], depends_on: [store3]}
volumes: {data: }
YML
    near() { docker compose -p near -f "$WORK/near.yml" "$@" >/dev/null 2>&1; }
    near up -d
    sleep 12
    geckon sleep asleep >/dev/null
    docker events --filter container=sleep \
        --format '{{.Action}} {{.Actor.Attributes.signal}} {{.Actor.Attributes.exitCode}}' >"$WORK/events.txt" &
    local events=$!
    docker kill -s TERM alive >/dev/null
    local entered
    finish() { wait $(jobs -p | grep -vxE "$events|$giver"); }
    {
        for name in sleep node always int asleep web cache; do
            timed $name docker stop $name &
        done
        timed again docker restart again &
        finish

        # The others apart from these: while they finish their work, those who cannot hear are not hurried either.
        entered=$SECONDS
        docker exec exec true
        curl -s -o /dev/null localhost:28902/last
        new young alpine sleep 999
        for name in shell tini trap redis nginx postgres on once ignore busy writer exec limit memory boss self young worker poller mate; do
            timed $name docker stop $name &
        done
        timed given docker stop -t 5 given &
        timed other docker stop --signal INT other &
        sleep 1
        docker stop once >/dev/null &
        finish
    } >"$WORK/stops.txt"
    near stop store1 feeder1 store3 feeder3 &
    docker stop near-store2-1 near-feeder2-1 >/dev/null &
    finish
    kill $events $giver

    came() { # names, from and to how many seconds: one that did not fit in is shown with its time
        grep -E "^($1) " "$WORK/stops.txt" | sort |
            awk -v from="$2" -v to="$3" '{ print $1 ($2 < from || $2 > to ? " in " $2 " s" : ""), $3, $4 }' |
            tr '\n' ',' | sed 's/,$//; s/,/, /g'
    }

    same "Docker does not wait for the deaf ones" \
        "$(came 'sleep|node|always|int|asleep|again|web' 0 8)" \
        "again 0 running, always 137 exited, asleep 137 exited, int 137 exited, node 137 exited, sleep 137 exited, web 137 exited"
    same "the last records of the neighbors have arrived" \
        "$(docker run --rm -v near_data:/data alpine sort /data/all | tr '\n' ' ')" \
        "1 2 3 "
    same "a container that hears the request finishes on its own" \
        "$(came 'tini|trap|redis|nginx|postgres|on|once|boss|self' 0 99)" \
        "boss 0 exited, nginx 0 exited, on 0 exited, once 0 exited, postgres 0 exited, redis 0 exited, self 5 exited, tini 143 exited, trap 0 exited"
    same "the user has told it to wait" "$(came 'given|limit' 4 99)" "given 137 exited, limit 137 exited"
    same "the others are not rushed" \
        "$(came 'ignore|busy|writer|exec|mate|memory|shell|young|worker|poller|other' 9 99)" \
        "busy 137 exited, exec 137 exited, ignore 137 exited, mate 137 exited, memory 137 exited, other 137 exited, poller 137 exited, shell 137 exited, worker 137 exited, writer 137 exited, young 137 exited"
    same "what came right before the stop is saved" "$(docker run --rm -v memory:/data alpine cat /data/all)" /last
    same "a container stopped with restart: always does not come back" \
        "$(docker inspect -f '{{.State.Status}} {{.RestartCount}}' other always | tr '\n' ' ')" \
        "exited 0 exited 0 "
    same "docker kill -s TERM does not kill a deaf one" "$(docker inspect -f '{{.State.Status}}' alive)" running
    same "the same events as from Docker" \
        "$(sed 's/<no value>//g' "$WORK/events.txt" | tr -s ' \n' ' ,' | sed 's/ ,/,/g')" \
        "kill 15,stop,die 137,"
}
