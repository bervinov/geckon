#!/bin/sh
# The full check of geckon for a server, two to five minutes: sh tests/server.sh PATH-TO-GECKON
# Runs on Linux itself, as root, with Docker, its compose and swap. geckon puts to sleep every idle project of that Docker,
# so the check needs a machine of its own: with other containers running it refuses to begin. It also needs the ports 80 and 443,
# and for a while it writes names of sites into /etc/hosts. With one more word, sleep or https, it checks only this half.
GECKON=$(realpath "$1" 2>/dev/null) HALF=$2 TESTS=$(cd "$(dirname "$0")" && pwd)
[ -x "$GECKON" ] || { echo "usage: sh tests/server.sh PATH-TO-GECKON [sleep | https]"; exit 1; }
[ -z "$(docker ps -q)" ] || { echo "There are running containers here. This check needs a machine without them."; exit 1; }
[ "$(awk '/^SwapFree/ { print int($2 / 1024) }' /proc/meminfo)" -gt 1000 ] || { echo "This check needs 1 GB of free swap."; exit 1; }
WORK=$(mktemp -d /var/tmp/geckon-server.XXXXXX) || exit 1
PORT=28480 NET=$((100 + $$ % 100))
export GECKON_HOME=$WORK/home GECKON_NAMES_PORT=$PORT GECKON_SLEEP_AFTER=10

geckon() { "$GECKON" "$@"; }
same() { [ "$2" = "$3" ] && echo "OK   $1" || echo "FAIL $1: '$2' instead of '$3'"; }
has() { case $2 in *"$3"*) echo "OK   $1" ;; *) echo "FAIL $1: '$2' has no '$3'" ;; esac; }
less() { [ "$2" -lt "$3" ] && echo "OK   $1: $2" || echo "FAIL $1: $2, it should be less than $3"; }
wait_for() { # SECONDS COMMAND...
    left=$(($1 * 5))
    shift
    while ! "$@" >/dev/null 2>&1; do
        left=$((left - 1))
        [ $left -gt 0 ] || return 1
        sleep .2
    done
}
state() { geckon status | sed -n "s/^project $1 - //p"; }
asleep() { state "$1" | grep -q '^asleep' && [ -z "$(docker ps -q --filter status=running --filter "name=^$1-")" ]; }
nap() { geckon sleep "$1" >/dev/null || echo "FAIL $1 did not fall asleep"; }
ours() { DOCKER_HOST=unix://$GECKON_HOME/docker.sock docker "$@"; }
paused() { docker ps -q --filter status=paused --filter "name=^$1-" | wc -l | tr -d ' '; }
works() { [ "$(paused "$1")" = 0 ]; }
visitor() { docker exec visitor node /tests/server.js "$@"; }
ask() { visitor ask $PORT "$@"; } # "200 12 1 1766900000000": the code, milliseconds, visits, when the site was started
word() { echo "$2" | cut -d' ' -f"$1"; }
answers() { ask "$1" | grep -q ^200; }
fills() { ours exec "$1" sh -c "redis-cli debug populate $2 key $3 >/dev/null; redis-cli dbsize"; } # CONTAINER KEYS SIZE
loaded() { [ "$(docker exec "$1" redis-cli ping)" = PONG ]; }
heard() { docker logs "$1" 2>&1 | grep -q "$2"; }
told() { geckon status | grep -q "$1"; }

# By the files of Linux and not by the words of geckon.
group() { echo "/sys/fs/cgroup$(cut -d: -f3 "/proc/$(docker inspect -f '{{.State.Pid}}' "$1")/cgroup")"; }
memory() { # of a project, in MB
    for one in $(docker ps -q --filter "name=^$1-"); do cat "$(group "$one")/memory.current"; done |
        awk '{ sum += $1 } END { print int(sum / 1048576) }'
}
back() { [ "$(memory "$1")" -gt 250 ]; }
reading() { cat /sys/kernel/mm/swap/vma_ra_enabled /proc/sys/vm/page-cluster | xargs; } # how Linux reads the swap
gone() { [ "$(memory "$1")" -lt 25 ]; } # each container keeps its last 8 MB, and on a slow disk the rest takes half a minute
own() { awk '/^Rss/ { print int($2 / 1024) }' "/proc/$daemon/smaps_rollup"; } # memory of geckon itself, in MB
slim() { [ "$(own)" -lt 20 ]; }
limited() { [ "$(cat "$(group big-db-1)/memory.swap.max")" = 0 ]; }

serve() {
    "$GECKON" daemon >>"$WORK/geckon.log" 2>&1 &
    daemon=$!
    wait_for 10 geckon status || { echo "FAIL geckon has not started: $(tail -1 "$WORK/geckon.log")"; clean; exit 1; }
    [ -z "$(docker ps -q)" ] || wait_for 10 told "^project" # it has just begun to look at them
}
break_off() { # like a power cut
    kill -9 "$daemon"
    wait "$daemon" 2>/dev/null
}
clean() {
    kill -9 "$daemon" 2>/dev/null
    [ ! -f "$WORK/hosts" ] || cat "$WORK/hosts" >/etc/hosts
    docker ps -aq --filter label=geckon.check | xargs -r docker rm -fv >/dev/null 2>&1
    docker network ls -q --filter label=geckon.check | xargs -r docker network rm >/dev/null 2>&1
}

LABEL='geckon.check: "1"'
NODE="image: node:22-alpine, init: true, volumes: [\"$TESTS:/tests:ro\"]"
SITE="command: node /tests/server.js site, $NODE"
BASE='image: "redis:7-alpine", command: redis-server --enable-debug-command local'
OUTSIDE='extra_hosts: ["host.docker.internal:host-gateway"]'
project() { # NAME, and its services on the input. Starts in the background
    subnet=$((subnet + 1)) # not the one that somebody had a minute ago: Linux still remembers its connections
    net="{labels: {$LABEL}, ipam: {config: [{subnet: 10.$NET.$subnet.0/24}]}}"
    printf 'name: %s\nnetworks: {default: %s, lobby: {external: true}}\nservices:\n%s\n' "$1" "$net" "$(cat)" >"$WORK/$1.yml"
    docker compose -f "$WORK/$1.yml" up -d >"$WORK/$1.txt" 2>&1 || echo "FAIL project $1 has not started: $(cat "$WORK/$1.txt")" &
    starting="$starting $!"
}
behind() { # NAME of a project whose visitors come through a common web server
    project "$1" <<YML
  $1: {$SITE, expose: [3000], networks: [default, lobby], labels: {$LABEL}}
  db: {image: "redis:7-alpine", labels: {$LABEL}}
YML
}
alone() { # NAME ARGUMENTS...: a program in the network of the server
    name=$1
    shift
    # shellcheck disable=SC2086 # these are several words
    docker run -d --name "$name" --label geckon.check=1 --net host $WITH -v "$TESTS:/tests:ro" node:22-alpine node /tests/server.js "$@" >/dev/null
}

start_all() {
    cat >"$WORK/door.conf" <<'CONF'
server {
    listen 80;
    resolver 127.0.0.11;
    location / { proxy_pass http://$http_x_site:3000; }
}
CONF
    alone visitor mail # a mail server too: for the projects it is somewhere outside
    project shop <<YML
  web: {$SITE, environment: {BALLAST: 300, LINGER: 6}, ports: ["28481:3000"], labels: {$LABEL, geckon.site: "shop.test, www.shop.test"}}
  cache: {$BASE, labels: {$LABEL}}
YML
    project big <<YML
  db: {$BASE, ports: ["28486:6379"], mem_limit: 1g, memswap_limit: 1g, labels: {$LABEL}} # no swap, but sleep is not work
YML
    docker network create --label geckon.check=1 --subnet "10.$NET.200.0/24" lobby >/dev/null
    behind blog
    for name in plain long silent hand shell; do
        project $name <<YML
  web: {$SITE, expose: [3000], labels: {$LABEL, geckon.site: $name.test}}
YML
    done
    project deploy <<YML
  web: {$SITE, environment: {MARK: "\${MARK:-1}"}, expose: [3000], depends_on: {db: {condition: service_healthy}}, labels: {$LABEL, geckon.site: deploy.test}}
  db: {image: "redis:7-alpine", healthcheck: {test: redis-cli ping, start_period: 20s, start_interval: 1s}, labels: {$LABEL}}
YML
    project direct <<YML
  web: {$SITE, ports: ["28482:3000"], labels: {$LABEL}}
YML
    project timer <<YML
  web: {$SITE, ports: ["28483:3000"], labels: {$LABEL}}
  jobs: {image: alpine, init: true, command: crond -f, labels: {$LABEL}}
YML
    project panel <<YML
  web: {$SITE, expose: [3000], labels: {$LABEL, geckon.site: "panel.test"}}
  secret: {$SITE, expose: [3000], labels: {$LABEL}}
YML
    project reader <<YML
  web: {$SITE, ports: ["28484:3000"], labels: {$LABEL}}
  letters: {command: node /tests/server.js reader host.docker.internal, $NODE, $OUTSIDE, labels: {$LABEL}}
YML
    project sender <<YML
  web: {$SITE, ports: ["28485:3000"], labels: {$LABEL}}
  letters: {command: node /tests/server.js sender host.docker.internal, $NODE, $OUTSIDE, labels: {$LABEL}}
YML
    wait $starting # and not for everything: geckon works in the background too
    # After a reboot the common web server may start in the middle: later than one project and earlier than another.
    project door <<YML
  web: {image: "nginx:alpine", ports: ["127.0.0.1:80:80"], networks: [default, lobby], volumes: ["$WORK/door.conf:/etc/nginx/conf.d/default.conf:ro"], labels: {$LABEL}}
YML
    wait $starting
    behind news
    wait $starting
    docker network connect bridge door-web-1 # many keep it there, and everybody else gets there without asking
    docker run -d --name rounds --init --label geckon.check=1 alpine sleep 1000000 >/dev/null
    for name in shop plain long silent hand shell deploy; do
        wait_for 10 answers $name.test || echo "FAIL $name.test does not answer: $(ask $name.test)"
    done
}

sites() {
    echo "-- sites"
    same "a site has the names from its label" "$(word 1 "$(ask shop.test)") $(word 1 "$(ask www.shop.test)")" "200 200"
    same "nobody becomes visible without a label" "$(word 1 "$(ask direct)") $(word 1 "$(ask direct-web-1)")" "404 404"
    old=$(word 4 "$(ask panel.test)")
    docker compose -f "$WORK/panel.yml" up -d --scale web=2 --no-recreate >"$WORK/panel.txt" 2>&1
    sleep 1
    same "a new copy next to the old one gets no visitors yet" "$(word 4 "$(ask panel.test)")" "$old"
    docker stop panel-web-1 >/dev/null
    same "it takes over when the old one is stopped" \
        "$(wait_for 5 told "panel.test:$PORT panel-web-2" && [ "$(word 4 "$(ask panel.test)")" -gt "$old" ] && echo yes)" yes
    docker compose -f "$WORK/panel.yml" stop web >"$WORK/panel.txt" 2>&1
    same "a site that is stopped keeps its name" \
        "$(wait_for 5 told "panel.test does not work: container panel-web-1 is not running" && echo yes)" yes
    same "and visitors get an error, not its neighbour" "$(word 1 "$(ask panel.test)")" 502
    same "an unknown name" "$(ask other.test | cut -d' ' -f1,3-)" "404 There is no such site here."
    same "no name, only the address of the server" "$(word 1 "$(ask 127.0.0.1)")" 404
    has "another web server on this machine says who the visitor is" "$(ask shop.test /headers x-forwarded-for=1.2.3.4)" '"x-forwarded-for":"1.2.3.4"'
    same "requests to different sites on one connection" \
        "$(visitor many $PORT shop.test plain.test shop.test other.test | cut -d' ' -f1 | xargs)" "200 200 200 404 connections"
    same "an upload" "$(visitor upload $PORT shop.test 30)" "200 31457280"
}

falls_asleep() {
    echo "-- who falls asleep and who does not"
    for name in hand shell shop; do ask $name.test >/dev/null; done # on a slow machine they could be asleep already
    docker pause hand-web-1 >/dev/null
    docker exec shell-web-1 sleep 1000 >/dev/null 2>&1 & # somebody sits in it until the container is gone
    docker exec -d plain-web-1 sleep 1000
    docker exec shop-cache-1 redis-cli set a kept >/dev/null
    alone stream stay $PORT long.test stream
    alone tab stay $PORT silent.test silent
    alone chat stay 28482 any socket
    same "the databases are full" "$(fills shop-cache-1 100000 500) $(fills big-db-1 2000000 64)" "100001 2000000"
    before=$(ask shop.test)
    full=$(memory shop)
    wait_for 40 asleep shop
    wait_for 5 asleep plain
    wait_for 5 asleep silent
    same "an idle project, all its containers" "$(paused shop)" 2
    same "a project that is open only by name, and docker exec -d has left a program in it" "$(paused plain)" 1
    same "a visitor who has got the answer and keeps the connection does not hold it" "$(paused silent)" 1
    same "that connection is closed, or the next request on it would be late" "$(docker logs tab | xargs)" "open closed"
    has "a long answer holds the project" "$(state long)" "stays awake: 127.0.0.1 is connected to long-web-1"
    has "so does a WebSocket past our port" "$(state direct)" "is connected to direct-web-1"
    has "a schedule" "$(state timer)" "stays awake: timer-jobs-1 runs jobs on a schedule"
    has "one that waits for letters" "$(state reader)" "stays awake: reader-letters-1 is connected to "
    has "one that sends a letter now and then" "$(state sender)" "stays awake: sender-letters-1 is connected to "
    has "an open docker exec" "$(state shell)" "stays awake: docker exec is open in shell-web-1"
    has "one that was paused by hand" "$(state hand)" "stays awake: hand-web-1 was paused by hand"
    has "one whose site is stopped, nobody could wake it" "$(state panel)" "stays awake: no ports to wake it by"
    has "a program with nothing but a timer, though a common web server is in its network" "$(state rounds)" "stays awake: no ports to wake it by"

    wait_for 60 gone shop
    less "MB of $full that stay in memory" "$(memory shop)" 25
    has "status tells where the rest is" "$(state shop)" "MB of its memory is in swap"
    same "a command that is refused says why" "$(geckon sleep nobody 2>&1)" "geckon: no running project nobody"
    wait_for 5 asleep big
    wait_for 60 gone big
    less "MB that stay of a container that may not use swap" "$(memory big)" 25
    wait_for 10 limited # the last megabytes are still on their way
    same "after that the ban on swap is back" "$(cat "$(group big-db-1)/memory.swap.max")" 0
}

wakes() {
    echo "-- what wakes it"
    ask other.test >/dev/null
    ask 127.0.0.1 >/dev/null
    ask shop.test.other.test >/dev/null
    sleep 1.5
    same "not a stranger who knows no name" "$(paused shop)" 2
    after=$(ask shop.test)
    same "a request by name" "$(word 1 "$after") $(paused shop)" "200 0"
    same "the site goes on with the next visit" "$(word 3 "$after")" $(($(word 3 "$before") + 1))
    same "it is the same program, not a new one" "$(word 4 "$after")" "$(word 4 "$before")"
    same "the database has kept its data" "$(docker exec shop-cache-1 redis-cli get a)" kept
    nap shop
    wait_for 60 gone shop
    took=$(word 2 "$(ask shop.test)")
    sleep 2
    # On a disk where even this takes a second geckon is right to bring everything.
    [ "$took" -gt 700 ] || less "MB in memory after a small page, the rest is not needed" "$(memory shop)" 50
    ask shop.test /slow >/dev/null
    same "a page that needs more and more gets all the rest at once" "$(wait_for 3 back shop && echo yes)" yes
    nap shop
    same "a request to a published port" "$(visitor ask 28481 any | cut -d' ' -f1)" 200
    nap shop
    same "another container" "$(docker run --rm --label geckon.check=1 --add-host server:host-gateway alpine wget -qO- -T 5 http://server:28481/ | wc -w)" 2
    nap shop
    own=$(docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' shop-web-1)
    same "a request to its own address" "$(docker exec visitor wget -qO- -T 5 "http://$own:3000/" | wc -w)" 2
    nap direct
    docker kill -s USR2 chat >/dev/null
    wait_for 5 heard chat "echo hello"
    same "a message in a WebSocket past our port" "$(docker logs chat | tail -1)" "echo hello"
    alone talk stay $PORT plain.test socket
    wait_for 5 heard talk open
    nap plain
    docker kill -s USR2 talk >/dev/null
    wait_for 5 heard talk "echo hello"
    same "a message in a WebSocket" "$(docker logs talk | tail -1)" "echo hello"
    same "what was paused by hand stays so" "$(paused hand)" 1

    wait_for 20 asleep blog
    wait_for 5 asleep news
    same "projects behind a common web server in Docker fall asleep" "$(paused blog) $(paused news)" "2 2"
    docker restart door-web-1 >/dev/null
    wait_for 5 works door
    sleep 1.5
    same "a restart of that server wakes nobody" "$(paused blog) $(paused news)" "2 2"
    # Past our port the answer does not wait for Docker, and docker ps learns who is awake only when that is on the disk.
    same "and it wakes only the one it comes to" "$(word 1 "$(visitor ask 80 any / x-site=blog)") $(wait_for 5 works blog && echo awake) $(paused news)" "200 awake 2"
}

commands() {
    echo "-- docker commands about a sleeping project"
    nap deploy
    same "docker exec through the socket of geckon" "$(ours exec deploy-db-1 redis-cli ping)" PONG
    nap deploy
    ours compose -f "$WORK/deploy.yml" up -d >"$WORK/deploy.txt" 2>&1
    same "compose up, nothing has changed" "$? $(paused deploy)" "0 0"
    nap deploy
    MARK=2 ours compose -f "$WORK/deploy.yml" up -d >"$WORK/deploy.txt" 2>&1 # a sick database would stop it halfway
    same "compose up with a new version" "$? $(docker exec deploy-web-1 printenv MARK)" "0 2"
    nap shop
    wait_for 60 gone shop
    docker kill -s HUP shop-cache-1 >/dev/null # Docker resumes it to pass the signal on
    sleep 1
    less "MB in memory after a request to read the settings anew" "$(memory shop)" 50
    wait_for 5 answers shop.test
    nap shop
    docker restart shop-web-1 >/dev/null
    wait_for 5 answers shop.test
    same "a restart of one container wakes the others" "$(word 1 "$(ask shop.test)") $(paused shop)" "200 0"
    nap shop
    wait_for 60 gone shop
    docker compose -f "$WORK/shop.yml" stop >/dev/null 2>&1 & # the site takes six seconds to end
    stopping=$!
    same "its memory comes back at once when it is being stopped" "$(wait_for 5 back shop && echo yes)" yes
    wait $stopping
    has "the site said goodbye" "$(docker logs shop-web-1 | tail -1)" goodbye
    same "the database has ended by itself" "$(docker inspect -f '{{.State.ExitCode}}' shop-cache-1)" 0
    docker compose -f "$WORK/shop.yml" start >/dev/null 2>&1
    wait_for 5 answers shop.test
    same "it starts again" "$(word 1 "$(ask shop.test)") $(docker exec shop-cache-1 redis-cli get a)" "200 kept"
    ask shop.test /all >/dev/null
    nap shop
    wait_for 60 gone shop
    ours stop shop-web-1 >/dev/null
    same "stopped through the socket of geckon, it has its memory before it hears of that" \
        "$([ "$(docker logs shop-web-1 | tail -1 | cut -d: -f2)" -gt 250 ] && echo yes)" yes
    docker start shop-web-1 >/dev/null
    wait_for 5 answers shop.test
    nap shop
    docker stop shop-web-1 >/dev/null &
    stopping=$!
    same "the others wake too while one is being stopped: it may need them" "$(wait_for 2 works shop && echo yes)" yes
    wait $stopping
    docker start shop-web-1 >/dev/null
    wait_for 5 answers shop.test
    nap big
    wait_for 60 gone big
    echo 3 >/proc/sys/vm/drop_caches
    docker stop big-db-1 >/dev/null # it saves everything now, and after ten seconds Docker would kill it
    same "a big database saves itself when it is stopped in its sleep" "$(docker inspect -f '{{.State.ExitCode}}' big-db-1)" 0
    docker start big-db-1 >/dev/null
    wait_for 20 loaded big-db-1
    same "and has everything after the start" "$(docker exec big-db-1 redis-cli dbsize)" 2000000
    same "Linux reads the swap in its usual way again" "$(reading)" "$usual"
}

leaves() {
    echo "-- geckon ends"
    nap shop
    nap plain
    kill -TERM "$daemon"
    wait "$daemon"
    same "it wakes everyone before it leaves" "$? $(paused shop) $(paused plain)" "0 0 0"
    serve
    nap shop
    nap big
    limit=$(group big-db-1)/memory.swap.max
    end=$(($(date +%s) + 30)) # its ban on swap is lifted while the memory goes out, and that is a short time
    until [ "$(cat "$limit")" = max ] || [ "$(date +%s)" -gt $end ]; do :; done
    break_off # and wait: it may still be busy inside Linux with that memory
    same "killed at that moment, it leaves them asleep and one without its limit" "$(paused shop) $(paused big) $(cat "$limit")" "2 1 max"
    serve
    same "the next one wakes them" "$(paused shop) $(paused big) $(word 1 "$(ask shop.test)")" "0 0 200"
    same "and puts the limits back" "$(cat "$limit") $(cat "$(group big-db-1)/memory.high")" "0 max"
    same "what was paused by hand stays so" "$(paused hand)" 1
    nap big
    wait_for 60 gone big
    sync
    echo 3 >/proc/sys/vm/drop_caches # or the memory would be back before we notice
    docker stop big-db-1 >/dev/null &
    stopping=$!
    end=$(($(date +%s) + 30))
    until [ "$(reading)" != "$usual" ] || [ "$(date +%s)" -gt $end ]; do :; done
    break_off
    same "killed while memory was coming back, it leaves Linux reading the swap in another way" "$(reading)" "false 5"
    serve
    same "the next one puts that back too" "$(reading)" "$usual"
    wait $stopping
}

first() { # WHAT PORT PATH: how long the first answer of a sleeping site takes
    for _ in 1 2 3 4 5; do
        visitor ask "$2" shop.test /all >/dev/null
        nap shop
        wait_for 60 gone shop
        sync
        echo 3 >/proc/sys/vm/drop_caches # or the memory would come back from the cache of the disk
        word 2 "$(visitor ask "$2" shop.test "$3")"
    done | sort -n | xargs | awk -v what="$1" '{ print "     the first answer, " what ": " $3 " ms in the middle, " $NF " ms at worst" }'
}
numbers() {
    echo "-- numbers"
    first "a small page" $PORT /
    first "a page that needs all 300 MB" $PORT /all
    awk '/woke up in/ { print $(NF - 1) }' "$WORK/geckon.log" | sort -n | awk '{ all[NR] = $1 } END { print "     of them until the programs work again: " all[int((NR + 1) / 2)] " ms in the middle, " all[NR] " ms at worst, " NR " times" }'
}

# Here geckon has the usual ports, and node plays the authority. All visitors come from an address that is not of this server.
line() { geckon status | grep "^site .*[/ ]$1 "; }
certified() { line "$1" | grep -q "https://.* certificate until 20"; }
asked() { docker logs authority 2>&1 | grep -c "^$1$"; }
over_http() { visitor ask 80 "$@" | cut -d' ' -f1,3-; }
opens() { over_http "$1" | grep -q ^200; }
code() { word 1 "$(visitor ask 443 "$@")"; }
in_days() { date -u -d "@$(($(date +%s) + $1 * 86400))" +%Y-%m-%d; }
# The last day of the certificate by the words of the authority. Like a real one, it counts from an hour ago, so for an hour
# after midnight that is not the day in 90 days.
ends() { docker logs authority 2>&1 | sed -n "s/^until $1 //p" | tail -1 | grep . || echo "a day that the authority has not named"; }
renewed() { told "$1 .*certificate until $(ends "$1")"; }
leads() { # ADDRESS NAMES...: what DNS does on the internet
    echo "$@" >>/etc/hosts
}
site() { # PROJECT NAMES
    project "$1" <<YML
  web: {$SITE, environment: {BALLAST: 300}, expose: [3000], labels: {$LABEL, geckon.site: "$2"}}
YML
}

https() {
    echo "-- https: who gets a certificate"
    server=$(docker network inspect bridge -f '{{(index .IPAM.Config 0).Gateway}}')
    export GECKON_NAMES_PORT=80 GECKON_SLEEP_AFTER=0 GECKON_HTTPS_AUTHORITY=https://localhost:28490/directory SSL_CERT_FILE=$WORK/authority.pem
    # On some of its machines GitHub has a program of its own at another address of this port.
    [ -z "$(ss -tlnH 'sport = :443')" ] || export GECKON_HTTPS_PORT=$server:443
    WITH="-v $WORK:/work:ro -e SERVER=$server -e NODE_EXTRA_CA_CERTS=/work/authority.pem"
    docker run -d --name authority --label geckon.check=1 --net host -v "$TESTS:/tests:ro" -v "$WORK:/work" node:22-alpine node /tests/authority.js /work >/dev/null
    docker run -d --name elsewhere --label geckon.check=1 -v "$TESTS:/tests:ro" node:22-alpine node /tests/server.js elsewhere >/dev/null
    cp /etc/hosts "$WORK/hosts"
    leads 127.0.0.1 shop.test www.shop.test blog.test refused.test limited.test unseen.test mixed.test behind.test slow.test old.test soon.test
    leads "$(docker inspect -f '{{.NetworkSettings.Networks.bridge.IPAddress}}' elsewhere)" later.test busy.test
    wait_for 10 heard authority ready
    alone visitor mail
    serve
    site shop "shop.test, www.shop.test"
    site blog blog.test
    wait $starting
    wait_for 10 told "//blog.test"
    wait_for 20 opens shop.test # it has only just been started
    has "nobody has agreed to the terms, so it is off" "$(geckon status)" "https   is off. If you agree to the terms of localhost:28490, add the lines https_terms=agree and"
    same "then the port is not taken, and http works" "$(visitor handshake shop.test) $(word 1 "$(over_http shop.test)")" "nothing: ECONNREFUSED 200"
    break_off
    export GECKON_HTTPS_TERMS=agree GECKON_HTTPS_EMAIL=owner@shop.test
    serve
    nap shop
    nap blog
    for name in shop www.shop blog; do
        wait_for 20 certified $name.test || { echo "FAIL $name.test has no certificate: $(geckon status)"; return; } # all the rest needs them
    done
    has "every name has its own, and status says until when" "$(line www.shop.test)" "https://www.shop.test shop-web-1, certificate until $(ends www.shop.test)"
    has "the same for programs" "$(geckon status --json)" '"shop.test":{"trouble":null,"until":1'
    same "the authority has looked at the sites and has not woken them" "$(asked 'checked shop.test') $(paused shop) $(paused blog)" "1 1 1"
    same "it knows whom to write to" "$(asked 'account mailto:owner@shop.test')" 1
    same "only root can read the keys" "$(find "$GECKON_HOME/https" -type f ! -perm 600 -o -type d ! -perm 700)" ""

    echo "-- https: visitors and robots"
    same "a robot that knows only the address gets no certificate" "$(visitor handshake "" | cut -d: -f1)" nothing
    same "nor one with a wrong name" "$(visitor handshake other.test | cut -d: -f1)" nothing
    same "a handshake with the right name" "$(visitor handshake shop.test)" "DNS:shop.test good"
    same "http leads to https" "$(over_http shop.test "/a?b=c")" "308 https://shop.test/a?b=c"
    same "nobody is awake after all this" "$(paused shop) $(paused blog)" "1 1"
    same "a request wakes the site" "$(code shop.test) $(paused shop)" "200 0"
    same "a request to another site on the same connection does not" "$(visitor many 443 shop.test blog.test | cut -d' ' -f1 | xargs) $(paused blog)" "200 421 connections 1"
    headers=$(visitor ask 443 shop.test /headers x-forwarded-proto=http x-forwarded-for=1.2.3.4)
    has "the site learns that this is https" "$headers" '"x-forwarded-proto":"https"'
    has "and who the visitor is" "$headers" "\"x-forwarded-for\":\"$(visitor from)\""
    same "whoever has come over https to Cloudflare does not go round in circles" "$(word 1 "$(over_http shop.test / x-forwarded-proto=https)")" 200
    same "nor those behind another web server of this machine" "$(docker exec -e SERVER=127.0.0.1 visitor node /tests/server.js ask 80 shop.test | cut -d' ' -f1)" 200
    same "an upload" "$(visitor upload 443 shop.test 30)" "200 31457280"
    same "a long answer" "$(visitor download 443 shop.test)" "200 whole"
    alone tab stay 443 shop.test silent
    alone chat stay 443 www.shop.test socket
    wait_for 5 heard tab open
    wait_for 5 heard chat open
    nap shop
    wait_for 5 heard tab closed
    same "a silent connection is closed when the site falls asleep" "$(docker logs tab | xargs)" "open closed"
    docker kill -s USR2 chat >/dev/null
    wait_for 5 heard chat "echo hello"
    same "a WebSocket stays and wakes it" "$(docker logs chat | tail -1)" "echo hello"
    same "a thousand visitors at once" "$(visitor crowd 443 shop.test 1000)" 1000
    wait_for 10 slim
    less "MB of memory that geckon itself keeps after them" "$(own)" 20

    echo "-- https: what may go wrong"
    break_off
    export GECKON_HTTPS_EMAIL=new@shop.test
    serve
    wait_for 5 certified shop.test
    same "after a restart the certificate is there, and nobody asks for another" "$(code shop.test) $(asked 'issued shop.test')" "200 1"
    site odd "refused.test, limited.test, unseen.test, mixed.test, behind.test, later.test, nowhere.test"
    for name in refused limited unseen mixed behind later nowhere; do wait_for 20 told "$name.test .*no certificate: "; done
    has "the authority refuses" "$(line refused.test)" 'no certificate: the authority says: The authority will not issue for "refused.test". We try again in '
    has "it wants us to wait for two hours" "$(line limited.test)" 'already issued for "limited.test". We try again in 11'
    has "it does not see the site" "$(line unseen.test)" "127.0.0.1: Invalid response from http://unseen.test/.well-known/acme-challenge/"
    has "it sends a certificate for another name" "$(line mixed.test)" "has sent something that is not a certificate for this name"
    has "its clock or ours is wrong" "$(line behind.test)" \
        "the new one is good only until $(ends behind.test), and by the clock of this server it is $(in_days 0). Check the clock. We try again in 23 h"
    geckon https behind.test >/dev/null 2>&1
    same "then we do not ask again and again" "$(asked 'issued behind.test')" 1
    same "the authority learns about another e-mail" "$(asked 'account mailto:new@shop.test')" 1
    has "the name leads to another server" "$(line later.test)" ", and geckon does not answer there. We try again in"
    has "the name leads nowhere" "$(line nowhere.test)" "no certificate: this name has no address"
    same "nobody has asked the authority about these two" "$(asked '.*later.test') $(asked '.*nowhere.test')" "0 0"
    same "http works meanwhile" "$(word 1 "$(over_http refused.test)") $(word 1 "$(over_http later.test)")" "200 200"
    sed 's/^[0-9.]* later.test$/127.0.0.1 later.test/' /etc/hosts >"$WORK/names" && cat "$WORK/names" >/etc/hosts
    has "a command asks at once when the name has been changed" "$(geckon https later.test)" "later.test: certificate until $(ends later.test)"
    same "and the site works" "$(code later.test)" 200
    site busy busy.test
    wait_for 20 heard elsewhere "asked busy.test"
    has "the same when geckon is just looking where the name leads" "$(geckon https busy.test)" "busy.test: certificate until $(ends busy.test)"
    geckon https shop.test >/dev/null
    same "nobody asks for another certificate while this one is fresh" "$(asked 'issued shop.test')" 1
    site slow slow.test
    wait_for 20 heard authority "processing slow.test"
    break_off
    serve
    wait_for 20 told "slow.test .*no certificate: the authority says: Out of order"
    geckon https slow.test >/dev/null
    same "killed while the certificate was being made, geckon takes it later and asks for no other" "$(code slow.test) $(asked 'order slow.test')" "200 1"

    echo "-- https: when the time runs out"
    folder=$GECKON_HOME/https/localhost:28490
    docker exec visitor node /tests/authority.js /work soon.test -61 29 >"$folder/soon.test.pem"
    yesterday=$(in_days -1)
    docker exec visitor node /tests/authority.js /work old.test -90 -1 >"$folder/old.test.pem"
    site soon soon.test
    wait_for 20 renewed soon.test
    same "when a third of its time is left, there is a new one" "$(asked 'issued soon.test')" 1
    docker stop -t 0 authority >/dev/null
    site old old.test
    wait_for 20 told "old.test .*there is no new one"
    has "one has expired, and the authority does not answer" "$(line old.test)" \
        "the certificate has expired on $yesterday, and there is no new one: cannot talk to localhost:28490"
    same "visitors see that, and http does not lead there" "$(visitor handshake old.test) $(word 1 "$(over_http old.test)")" "DNS:old.test expired 200"
    docker start authority >/dev/null
    wait_for 10 authority_is_back
    has "the authority is back" "$(geckon https old.test)" "old.test: certificate until $(ends old.test)"
    same "and the site works again" "$(code old.test)" 200
    break_off
    alone squatter hold 443
    wait_for 10 heard squatter held
    squatter=$(docker inspect -f '{{.State.Pid}}' squatter)
    export GECKON_HTTPS_REDIRECT=off
    serve
    wait_for 5 told "another program uses port 443"
    has "another program has the port" "$(geckon status)" "https   does not work: another program uses port 443. Stop that program, or set https_port to 0"
    same "http works meanwhile" "$(word 1 "$(over_http shop.test)")" 200
    sleep 2 # after an event of Docker geckon looks at everything once more, and here it has to come back by itself
    [ "$squatter" -gt 0 ] && kill -s USR2 "$squatter" # 0 is the number of a program that has ended, and for kill it means everyone here
    wait_for 10 certified shop.test
    same "geckon takes it as soon as it is free" "$(code shop.test)" 200
    same "https_redirect=off" "$(word 1 "$(over_http shop.test)")" 200
    # These are all awake, and with them there is no room for the memory of the shop: it would come back in small pieces.
    docker rm -fv blog-web-1 odd-web-1 busy-web-1 slow-web-1 soon-web-1 old-web-1 >/dev/null
    first "a small page over http" 80 /
    first "a small page over https" 443 /
    trouble=$(docker logs authority 2>&1 | grep "^trouble")
    same "the authority has nothing to complain about" "$trouble" ""
}
authority_is_back() { [ "$(asked ready)" = 2 ]; }

check() {
    echo "$(. /etc/os-release && echo "$PRETTY_NAME"), Linux $(uname -r), Docker $(docker version -f '{{.Server.Version}}'), $(docker info -f '{{.CgroupDriver}}')"
    trap 'clean; exit 1' INT TERM
    if [ "$HALF" != https ]; then
        usual=$(reading)
        serve
        start_all
        sites
        falls_asleep
        wakes
        commands
        leaves
        numbers
        clean
    fi
    if [ "$HALF" != sleep ]; then
        https
        clean
    fi
}

check 2>&1 | tee "$WORK/result.txt"
failed=$(grep -c ^FAIL "$WORK/result.txt")
echo
echo "passed $(grep -c ^OK "$WORK/result.txt"), failed $failed"
[ "$failed" = 0 ] && rm -r "$WORK" && exit
echo "Temporary files: $WORK"
exit 1
