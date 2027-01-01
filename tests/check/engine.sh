# dockerd and containerd have crashed: geckon-engine in Linux brings them back itself, and containers do not notice.
engine_group() {
    linux() { docker run --rm --privileged --pid=host --network none alpine nsenter -t 1 -m -u -n -i sh -c "$1"; }

    crash() { # the line appears in the log last, when everything is back
        local before
        before=$(grep -c 'Docker is back' "$GECKON_HOME/geckon.log")
        linux "$2 cd /run/engine; kill -9 \$(cat $1)" >/dev/null 2>&1
        for _ in 1 2 3 4 5; do
            wait_for eval '[ "$(grep -c "Docker is back" "$GECKON_HOME/geckon.log")" -gt "$before" ]' && return
        done
        same "after a crash ($1) Docker came back" no yes
        geckon stop >/dev/null
        exit # or commands would wait forever
    }

    processes() {
        docker inspect -f '{{.Name}} {{.State.Status}} {{.State.Pid}}' cache db asleep hub nested
        docker top nested -eo pid,comm
    }

    rules() {
        linux 'iptables -t raw -S PREROUTING; iptables -t nat -S PREROUTING; iptables -t nat -S POSTROUTING; iptables -S FORWARD; iptables -S DOCKER-USER'
    }

    data() {
        docker exec cache redis-cli get key
        docker exec db psql -qtA -U postgres -c 'select count(*) from numbers'
    }

    docker run -d --name cache -p 28160:6379 -p 127.0.0.1:28162:6379 redis:7-alpine >/dev/null
    docker run -d --name asleep -p 28161:6379 redis:7-alpine >/dev/null
    docker run -d --name db --restart unless-stopped -e POSTGRES_PASSWORD=x postgres:17-alpine >/dev/null
    docker run -d --name hub -v /var/run/docker.sock:/var/run/docker.sock node:22-alpine sleep 1000 >/dev/null

    # Looks like docker:dind: it has programs with the same names inside, and they must be left alone.
    docker run -d --name nested redis:7-alpine \
        sh -c 'cp /usr/local/bin/redis-server dockerd; cp dockerd containerd; ./containerd --port 1 & exec ./dockerd --port 2' >/dev/null
    wait_for docker exec db pg_isready -h 127.0.0.1
    docker exec db psql -q -U postgres -c 'create table numbers as select generate_series(1, 1000)'
    docker exec cache redis-cli set key value >/dev/null
    docker exec asleep redis-cli set key value >/dev/null
    geckon sleep asleep >/dev/null
    channel() { linux 'pidof geckon-docker; cat /var/log/geckon-docker.log'; }
    local before iptables passing
    before=$(processes) iptables=$(rules) passing=$(channel)
    same "the containers for the check are running" "$(docker ps -q | wc -l | tr -d ' ')" 5

    # A connection to a port, opened before the crash, must live to the end of the check.
    mkfifo "$WORK/ask"
    nc localhost 28160 <"$WORK/ask" >"$WORK/answer" &
    local client=$!
    exec 9>"$WORK/ask"
    echo PING >&9
    pong() { printf 'PING\r\n' | nc -w 5 localhost "$1" | tr -d '\r'; }
    while [ ! -e "$WORK/back" ]; do
        for port in 28160 28162; do
            echo "$port $(pong $port)"
        done
        sleep .05
    done >"$WORK/pongs" &
    local asking=$!

    # First dockerd stays frozen for two seconds: it comes back so fast that there is no time to ask the ports. While
    # it starts, it removes the rules of the ports for a moment and sets them again, so single refusals happen.
    crash dockerd 'kill -STOP $(cat /run/engine/dockerd); sleep 2;'
    : >"$WORK/back"
    wait $asking
    same "ports answer while dockerd is down too, even one open only on 127.0.0.1" "$(
        awk '{ all[$1]++; good[$1] += $2 == "+PONG" }
        END { for (port in all) print port, (good[port] * 2 > all[port] ? "yes" : good[port] + 0 " of " all[port]) }' "$WORK/pongs" |
            sort | xargs
    )" "28160 yes 28162 yes"
    same "dockerd crashed: the same processes in the containers, the data is intact" "$(processes; data)" "$before"$'\n'"value"$'\n'"1000"
    same "and the iptables rules are the same, in the same order" "$(rules)" "$iptables"

    docker run -d --name fresh -p 127.0.0.1:28163:6379 redis:7-alpine >/dev/null
    wait_for eval '[ "$(pong 28163)" = +PONG ]'
    same "and ports on 127.0.0.1 answer, of an old container and of a new one" "$(pong 28162) $(pong 28163)" "+PONG +PONG"
    docker rm -f fresh >/dev/null
    same "and docker.sock in a container is alive" "$(docker exec hub node -e '
        require("http").get({ socketPath: "/var/run/docker.sock", path: "/_ping" }, r => r.on("data", d => console.log(`${d}`))).on("error", e => console.log(e.code))')" OK
    same "and a sleeping project sleeps, and a connection wakes it" \
        "$(paused asleep) $(printf 'GET key\r\n' | nc -w 5 localhost 28161 | tail -1 | tr -d '\r') $(paused asleep)" \
        "1 value 0"
    geckon sleep asleep >/dev/null
    same "and status tells about it" \
        "$(geckon status | grep -c 'dockerd crashed at .*is back.*containers kept running')" \
        1

    # dockerd itself would not learn about those that finished while containerd was away.
    docker run -d --name brief alpine sh -c 'sleep 2; exit 7' >/dev/null
    docker run -d --name loop --restart always alpine sleep 2 >/dev/null
    docker run -d --rm --name gone alpine sleep 2 >/dev/null
    crash containerd
    sleep 4
    same "containerd crashed: the same" "$(processes; data)" "$before"$'\n'"value"$'\n'"1000"
    same "and it is known which containers finished without it" "$(
        docker inspect -f '{{.State.Status}} {{.State.ExitCode}}' brief
    ) $(
        docker ps -aq --filter name=gone | wc -l | tr -d ' '
    ) $(($(docker inspect -f '{{.RestartCount}}' loop) > 0))" "exited 7 0 1"

    docker rm -f brief loop >/dev/null
    same "and a sleeping project wakes up, and Docker knows about it" \
        "$(printf 'GET key\r\n' | nc -w 5 localhost 28161 | tail -1 | tr -d '\r') $(paused asleep)" \
        "value 0"

    docker run -d --name later -p 28163:6379 redis:7-alpine >/dev/null
    wait_for eval '[ "$(pong 28163)" = +PONG ]'
    geckon sleep later >/dev/null
    same "and one started with the new containerd does too" "$(paused later) $(pong 28163) $(paused later)" "1 +PONG 0"
    docker rm -f later >/dev/null

    # The container started, but dockerd had no time to record it: docker ps does not show it, docker rm cannot stop it.
    docker run -d --rm --name unrecorded alpine sleep 3000 >/dev/null
    crash dockerd \
        "sed -i 's/\"Running\":true/\"Running\":false/; s/\"Pid\":[0-9]*/\"Pid\":0/; s/\"StartedAt\":\"[^\"]*/\"StartedAt\":\"0001-01-01T00:00:00Z/' /var/lib/docker/containers/$(docker inspect -f '{{.Id}}' unrecorded)/config.v2.json;"
    same "a container that dockerd had no time to record is shut down" \
        "$(linux 'ps -o args | grep -c "^sleep 3000"') $(docker ps -aq --filter name=unrecorded | wc -l | tr -d ' ')" \
        "0 0"

    # A crash in the middle of a rush of commands: what became of every container is known, and new ones start.
    for _ in $(seq 20); do
        docker run -d --label storm alpine sleep 1000 &
    done >/dev/null 2>&1
    sleep .5
    crash 'dockerd containerd'
    wait $(jobs -p | grep -vx $client)
    same "a crash in the middle of docker run: as many are running as are shown" \
        "$(linux 'ps -o args | grep -c "^sleep 1000"')" \
        "$(docker ps -q --filter label=storm | wc -l | awk '{ print $1 + 1 }')"

    docker rm -f $(docker ps -aq --filter label=storm) >/dev/null
    same "and they are removed without a trace" "$(linux 'ps -o args | grep -c "^sleep 1000"')" 1

    linux 'kill -9 $(cat /run/engine/dockerd)' >/dev/null 2>&1
    same "200 requests to a crashed Docker got their answers" "$(
        seq 200 | xargs -P 200 -I{} curl -s -m 20 --unix-socket "$GECKON_HOME/docker.sock" http://docker/_ping |
            grep -o OK | wc -l | tr -d ' '
    )" 200

    printf 'FROM alpine\nRUN sleep 2000\n' | docker build -q --no-cache - >/dev/null 2>&1 &
    local build=$!
    wait_for linux 'ps -o args | grep -q "^sleep 2000"'
    same "docker build has reached the step" $? 0
    crash dockerd
    wait $build
    same "and after the crash its step is not left running" "$(linux 'ps -o args | grep -c "^sleep 2000"')" 0
    same "the program that passes connections from the Mac on has never restarted" "$(channel)" "$passing"

    echo PING >&9
    sleep .5
    exec 9>&-
    wait $client
    same "a connection to a port has survived all the crashes" "$(tr -d '\r\n' <"$WORK/answer")" +PONG+PONG

    # We shut down when dockerd is already gone and cannot come back: the database still has to finish properly.
    linux ': >/run/engine/stop; kill -9 $(cat /run/engine/dockerd)' >/dev/null 2>&1
    geckon stop >/dev/null
    geckon start >/dev/null
    docker start db >/dev/null
    wait_for docker exec db pg_isready -h 127.0.0.1
    same "a shutdown without dockerd: the database is closed cleanly" "$(docker logs db 2>&1 | grep -c 'not properly shut down')" 0

    docker swarm init --advertise-addr 127.0.0.1 >/dev/null
    docker start cache >/dev/null
    crash dockerd
    wait_for eval 'geckon status | grep -q "containers were restarted"'
    wait_for docker exec db pg_isready -h 127.0.0.1
    same "with swarm the containers are restarted" \
        "$(data) $(geckon status | grep -c 'containers were restarted')" \
        "value"$'\n'"1000 1"
    docker swarm leave --force >/dev/null

    # Records of containers can be in another folder. geckon-engine does not see them there, but the container is no stray.
    docker save alpine -o "$WORK/alpine.tar"
    geckon stop >/dev/null
    echo '{"data-root": "/srv/docker"}' >"$GECKON_HOME/daemon.json"
    geckon start >/dev/null
    docker load -qi "$WORK/alpine.tar" >/dev/null
    docker run -d --name away alpine sleep 1000 >/dev/null
    before=$(docker inspect -f '{{.State.Pid}}' away)
    crash dockerd
    same "with data-root in daemon.json a container survives the crash too" \
        "$(docker inspect -f '{{.State.Status}} {{.State.Pid}}' away)" \
        "running $before"
}
