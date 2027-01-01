docker_group() {
    geckon stop >/dev/null
    echo '{"registry-mirrors": ["https://mirror.example"]}' >"$GECKON_HOME/daemon.json"
    geckon start >/dev/null
    same "your own dockerd settings from ~/.geckon/daemon.json" \
        "$(docker info -f '{{.RegistryConfig.Mirrors}}')" \
        "[https://mirror.example/]"

    geckon stop >/dev/null
    echo '{"hosts": ["unix:///run/other.sock"]}' >"$GECKON_HOME/daemon.json"
    same "a mistake in them is named" "$(geckon start 2>&1 | grep -c 'hosts')" 1

    echo '{"firewall-backend": "nftables"}' >"$GECKON_HOME/daemon.json"
    same "and gives the reason, not the last line of the log" "$(geckon start 2>&1 | grep -c 'failed to start daemon.*nft')" 1

    rm "$GECKON_HOME/daemon.json"
    geckon start >/dev/null
    same "on a Mac without a docker command start says who brings it" \
        "$(PATH=/usr/bin:/bin geckon start | grep -c 'no docker command on this Mac yet. geckon brings it: geckon use$')" \
        1

    # The first seconds after the start are the tightest: Linux is still tidying up, and a project is being brought up.
    same "10 times 200 connections to Docker right after the start" "$(
        for _ in $(seq 10); do
            seq 200 | xargs -P 200 -I{} curl -s -m 5 --unix-socket "$GECKON_HOME/docker.sock" http://docker/_ping
            sleep .5
        done | grep -o OK | wc -l | tr -d ' '
    )" 2000

    head -c 30000000 /dev/urandom >"$WORK/big"
    same "30 MB through stdin and back" "$(docker run --rm -i alpine cat <"$WORK/big" | md5)" "$(md5 -q "$WORK/big")"
    same "an answer after the end of stdin" \
        "$(echo hi | docker run --rm -i alpine sh -c 'cat; sleep 2; echo late' | tr '\n' ' ')" \
        "hi late "

    # The client left with much still to come. Such a container used to stay forever, and docker rm with it. The first
    # one reads input only while its output is read. The second does not read while it writes, all input is on its way.
    leave() {
        head -c "$2" /dev/zero | docker run -i --rm --name "$1" alpine sh -c "$3" 2>/dev/null | head -c 100 | wc -c >"$WORK/$1"
    }

    leave left1 5000000 cat &
    leave left2 700000 'head -c 5000000 /dev/zero; cat' &
    wait
    gone() { [ -z "$(docker ps -aq --filter name=left)" ]; }
    wait_for gone
    same "the client left in the middle of the output: no containers stay behind" \
        "$(cat "$WORK/left1" "$WORK/left2" | xargs) $(docker ps -a --filter name=left --format '{{.Names}}' | sort | xargs)" \
        "100 100 "

    # The program has finished, but the reader is silent, like less in docker exec ... | less. After 8 s Linux cuts it off.
    same "a reader that was silent for 13 s got the whole output" "$(
        for size in 700000 800000 900000; do
            docker run --rm alpine head -c $size /dev/zero | { sleep 13; wc -c; } &
        done | sort -n | xargs
    )" "700000 800000 900000"

    # Nobody reads what these commands print, and meanwhile some program on the Mac closes sockets. Then macOS marks the
    # socket on its way to the virtual machine as well, and one such command used to stop all the others.
    docker run -d --name deaf alpine sleep 60 >/dev/null
    python3 -c 'import socket, time
end = time.time() + 3
while time.time() < end: [one.close() for one in socket.socketpair()]; time.sleep(.0001)' &
    for _ in $(seq 12); do
        docker exec deaf cat /dev/zero | sleep 6 &
        sleep .1
    done
    sleep 1
    same "nobody reads what 12 commands print, and the others still answer" "$(
        for _ in 1 2 3; do
            curl -s -m 2 --unix-socket "$GECKON_HOME/docker.sock" http://docker/_ping
            echo
        done | xargs
    )" "OK OK OK"

    wait
    docker rm -f deaf >/dev/null
    docker run -d --name giver --privileged -v "$WORK:/s:rshared" alpine sh -c 'mkdir /s/given && mount -t tmpfs none /s/given &&
        echo yes >/s/given/file && sleep 60' >/dev/null
    given() { docker run --rm -v "$WORK:/s:rslave" alpine cat /s/given/file; }
    wait_for given
    same "a mount made inside a folder with rshared is seen by another container" "$(given 2>&1)" yes
    docker rm -f giver >/dev/null

    # geckon-logs reads a big log instead of dockerd and sends neighboring lines in one frame. The contents must match.
    docker run --name talk alpine \
        sh -c 'i=0; while [ $((i += 1)) -le 30000 ]; do echo "$i \"é\\ <&>"; [ $((i % 3)) = 0 ] && echo "error $i" >&2; done
        printf end' >/dev/null 2>&1

    log() {
        docker -H "unix://$GECKON_HOME/$1" logs talk 2>&1 >/dev/null | md5
        docker -H "unix://$GECKON_HOME/$1" logs talk 2>/dev/null | md5
    }

    size() {
        curl -s -A Docker-Client/ --unix-socket "$GECKON_HOME/$1" \
            "http://docker/containers/$(docker ps -aq --no-trunc -f name=talk)/logs?stderr=1&stdout=1" | wc -c
    }

    same "a big log is the same as from dockerd" "$(log docker.sock)" "$(log vm-docker.sock)"
    same "  and it is not dockerd that reads it: there are fewer frames" "$(($(size docker.sock) < $(size vm-docker.sock)))" 1

    mkdir "$WORK/image" && mv "$WORK/big" "$WORK/image/"
    printf 'FROM alpine\nCOPY big /\nRUN apk add -q --no-cache curl\nCMD stat -c %%s /big\n' >"$WORK/image/Dockerfile"
    docker build -q -t built "$WORK/image" >/dev/null 2>&1
    same "docker build with the network" "$(docker run --rm built)" 30000000
    same "20 commands at once" "$(for _ in $(seq 20); do docker run --rm alpine echo x & done | grep -c x)" 20
    same "the kernel and the idle driver fit together" \
        "$(docker run --rm alpine cat /sys/module/geckon_idle/parameters/futexes 2>&1)" \
        15
    same "Linux reads 2 MB ahead from the disk, in requests of up to 512 KB" \
        "$(docker run --rm alpine sh -c 'cd /sys/block/vda/queue; echo $(cat read_ahead_kb max_sectors_kb)')" \
        "2048 512"
    # The cleaning ends after 3 s, and if another one was under way, it waits for that first. Between them the settings are back for a moment, so look twice.
    same "Linux gives free memory back at once, and the cleaning leaves it so" "$(
        docker run --rm --privileged --pid=host --network none alpine nsenter -t 1 -m -u -n -i sh -c '
            cd /sys/module/page_reporting/parameters
            now() { echo $(cat page_reporting_delay_ms page_reporting_rest_ms page_reporting_order); }
            /etc/geckon-tidy
            for _ in $(seq 100); do [ "$(now)" != "50 0 4" ] || break; sleep .1; done; started=$(now)
            for _ in $(seq 20); do before=$(now); sleep 1; [ "$before, $(now)" != "200 10000 9, 200 10000 9" ] || break; done
            echo $started, $(now)'
    )" "50 0 4, 200 10000 9"

    # Ordinary containers are started by crun, the others by runc (guest/modules/runc.c). Whose a container is, its folder shows.
    runtime() {
        docker run --rm --privileged --pid=host --network none alpine nsenter -t 1 -m \
            ls "/run/docker/runtime-runc/moby/$(docker inspect -f '{{.Id}}' "$1")" | sed -n 's/^status$/crun/p; s/^state.json$/runc/p'
    }

    docker run -d --name usual redis:7-alpine >/dev/null
    docker run -d --name whole --pid=host alpine sleep 1000 >/dev/null
    docker run -d --name strong --privileged alpine sleep 1000 >/dev/null
    same "an ordinary container is started by crun, special ones by runc" "$(runtime usual) $(runtime whole) $(runtime strong)" "crun runc runc"
    same "  and with --pid=host the processes of Linux are visible" "$(docker exec whole cat /proc/1/comm)" init

    codes() { # the code a command ends with if there is no such program, if it is a folder, and if it cannot be run
        for program in no-such-program /no/such /etc /etc/passwd; do
            "$@" $program >/dev/null 2>&1
            echo -n "$? "
        done
    }
    same "the codes 126 and 127 of docker run" "$(codes docker run --rm alpine)" "127 127 126 126 "
    same "  of docker exec" "$(codes docker exec usual)" "127 127 126 126 "
    same "  and of docker exec in a container of runc" "$(codes docker exec whole)" "127 127 126 126 "
    same "  the reason is in the words of runc, by which people look for it" \
        "$(docker exec usual no-such-program 2>&1 | grep -c 'exec: "no-such-program": executable file not found in $PATH')" \
        1
    same "docker update changes the limits" "$(
        docker update -m 100m --memory-swap 200m --pids-limit 77 usual >/dev/null
        docker exec usual cat /sys/fs/cgroup/memory.max /sys/fs/cgroup/pids.max | xargs
    )" "104857600 77"

    # docker exec -i talks to the command without anybody in between (guest/modules/runc.c), and from outside all is as before: an empty
    # input ends, an endless one does not hold, /dev/stdin opens by name when all is said, and what is missing is told about once.
    talk() {
        docker exec -i "$1" cat </dev/null
        echo -n "$? "
        yes | docker exec -i "$1" head -n 1 | tr '\n' ' '
        echo hi | docker exec -i -u 1000 "$1" sh -c 'sleep .3; cat /dev/stdin >/dev/stdout' | tr '\n' ' '
        echo hi | docker exec -i "$1" no-such-program 2>&1 | grep -c .
    }
    same "docker exec -i with a container of crun" "$(talk usual)" "0 y hi 1"
    same "  and with a container of runc" "$(talk whole)" "0 y hi 1"
    head -c 30000000 /dev/urandom >"$WORK/big"
    same "  30 MB there and back" "$(docker exec -i usual cat <"$WORK/big" | md5)" "$(md5 -q "$WORK/big")"
    rm "$WORK/big"

    # The processor is measured over 0.2 s, not a second (src/stats.rs), and the number is the same: a loop takes one of them.
    docker exec -d usual sh -c 'while :; do :; done'
    same "docker stats --no-stream does not wait a second and tells the truth" "$(
        before=$(perl -MTime::HiRes=time -e 'printf "%d", time * 1000')
        used=$(docker stats --no-stream --format '{{.CPUPerc}}' usual)
        spent=$(($(perl -MTime::HiRes=time -e 'printf "%d", time * 1000') - before))
        [ $spent -lt 900 ] && [ "${used%.*}" -ge 50 ] && [ "${used%.*}" -le 150 ] && echo yes || echo "$used in $spent ms"
    )" yes

    # An idle Redis ticks as always, but does not count its memory at every tick (guest/modules/geckon_pulse.c). Once something is
    # written to it, it counts at the next one.
    pulse() { docker run --rm alpine cat "/sys/module/geckon_pulse/parameters/$1" 2>&1; }
    ticks() { docker exec usual awk '/^volu/ { print $2 }' /proc/1/status; }
    sleep 4
    local ticks counts skips
    ticks=$(ticks) counts=$(pulse counts) skips=$(pulse skips)
    sleep 3
    ticks=$(($(ticks) - ticks)) counts=$(($(pulse counts) - counts)) skips=$(($(pulse skips) - skips))
    same "an idle redis does not count memory in which nothing has changed" \
        "$([ $skips -ge 20 ] && [ $((counts * 4)) -le $skips ] && [ $ticks -ge 25 ] && echo yes ||
            echo "$ticks ticks, counted $counts, skipped $skips")" yes
    same "  and once 20 MB are written, it sees them in half a second" "$(
        docker exec usual sh -c 'head -c 20000000 /dev/zero | tr "\0" x | redis-cli -x set big; sleep .5; redis-cli info memory' |
            sed -n 's/^allocator_allocated:\([0-9]*\).*/\1/p' | grep -cE '^[2-9][0-9]{7}$'
    )" 1
    # A server from the memory of a container is gone together with it, so the module must not hold on to its file.
    same "  a server started from tmpfs breaks nothing in the kernel" "$(
        for _ in 1 2; do
            docker run --rm --tmpfs /m:exec redis:7-alpine sh -c \
                'cp $(which redis-server) /m/; /m/redis-server --port 1 >/dev/null & sleep .5; kill %1; wait' 2>/dev/null
        done
        docker run --rm --privileged alpine dmesg | grep -ciE 'busy inodes|oops|BUG:'
    )" 0
    docker rm -f usual whole strong >/dev/null

    # A call that the filter of Docker does not know simply does not exist for a program: ENOSYS, 38 (kernel.patch, 30). crun would say
    # EPERM, and the program would not look for another way. This one has five instructions: call file_getattr (468), exit with the error.
    local call=f0VMRgIBAQAAAAAAAAAAAAIAtwABAAAAeABAAAAAAABAAAAAAAAAAAAAAAAAAAAAAAAAAEAAOAABAAAAAAAAAAEAAAAFAAAAAAAAAAAAAAAAAEAAAAAAAAAA
    call+=QAAAAAAAjAAAAAAAAACMAAAAAAAAAAAQAAAAAAAAiDqA0gEAANTgAwDLqAuA0gEAANQ=
    same "a new system call that the filter of Docker does not know: there is no such call" \
        "$(docker run --rm alpine sh -c 'echo $0 | base64 -d >/call; chmod +x /call; /call; echo $?' "$call")" 38

    same "threads that wake each other lose nothing" \
        "$(docker run --rm -v "$TESTS/wakes.js:/w.js:ro" node:22-alpine node /w.js)" \
        "8000 calls, 0 lost"

    # These processes sleep most of the time, so without `brief` in geckon_idle.c their work would come together on one CPU.
    docker run -d --name salvo -p 127.0.0.1:28710-28717:7000-7007 -v "$TESTS/salvo.js:/s.js:ro" node:22-alpine \
        node /s.js serve 7000 8 >/dev/null
    all_listen() { [ "$(docker logs salvo | wc -l)" -eq 8 ]; }
    wait_for all_listen
    same "eight processes that are asked at the same moment do not wait for each other" "$(node "$TESTS/salvo.js" ask 28710 8 60)" apart
    docker rm -f salvo >/dev/null

    # Linux keeps freed memory 10 seconds for the next program (page_reporting_rest_ms in
    # kernel.patch) and returns it in parts. How much comes back depends on what was free
    # before, so we compare with what Linux itself has taken. 1/64 more describes the memory,
    # and what is free in small pieces stays in Linux: 200-600 MB, each time different.
    taken() { geckon status | sed -n 's/^memory *\([0-9]*\) .*/\1/p'; }

    used() {
        docker run --rm alpine awk '/^MemTotal/ { all = $2 } /^MemFree/ { print int((all - $2 + all / 64) / 1024) }' /proc/meminfo
    }

    docker run --rm alpine sh -c 'head -c 1500000000 /dev/zero | tail >/dev/null'
    local peak
    peak=$(taken)
    back() { [ "$(taken)" -lt $(($(used) + 600)) ]; }
    for _ in $(seq 40); do
        back && break
        sleep 1
    done
    same "memory of a program that has ended goes back to the Mac" \
        "$(back && echo yes || echo "it was $peak MB, now it is $(taken), Linux has taken $(used)")" yes
    same "old programs with Docker API 1.24" \
        "$(curl -s -o /dev/null -w '%{http_code}' --unix-socket "$GECKON_HOME/docker.sock" http://docker/v1.24/containers/json)" \
        200
    same "memory of containers stays out of Time Machine copies" "$(
        xattr -px com.apple.metadata:com_apple_backup_excludeItem "$GECKON_HOME/swap.img" | xxd -r -p |
            plutil -convert xml1 -o - - | grep -c com.apple.backupd
    )" 1
    same "exit code" "$(docker run --rm alpine sh -c 'exit 7'; echo $?)" 7

    # Without a swap limit a program with a leak would fill the disk of the Mac instead of being killed.
    same "memory limit: the program is killed and does not go to swap" "$(
        docker run --rm -m 64m --memory-swap 64m alpine sh -c 'head -c 200000000 /dev/zero | tail >/dev/null'
        echo $?
        docker run --rm -m 64m alpine cat /sys/fs/cgroup/memory.swap.max
        docker info 2>&1 | grep -c 'WARNING.*limit'
    )" "$(printf '137\n67108864\n0')"
    same "the Docker socket of the Mac in a container" \
        "$(docker run --rm -v "$GECKON_HOME/docker.sock:/s" built curl -s --unix-socket /s http://docker/_ping)" \
        OK
    same "limits for Elasticsearch, databases and browsers" "$(docker run --rm alpine sh -c '
        echo $(ulimit -Sn) $(ulimit -Hn) $(cat /proc/sys/vm/max_map_count) $(($(df -m /dev/shm | awk "END { print \$2 }") >= 1024))')" \
        "20480 1048576 1048576 1"
    same "reading the clock does not stall the processor, if the chip can do that" \
        "$(docker run --rm alpine grep -c ' ecv' /proc/cpuinfo | grep -c '^[1-9]')" \
        "$(sysctl -n hw.optional.arm.FEAT_ECV 2>/dev/null || echo 0)"
    same "the time zone of the Mac in a container" "$(
        docker run --rm -v /etc/localtime:/etc/localtime:ro -v /etc/timezone:/etc/timezone:ro alpine \
            sh -c 'date +%z; cat /etc/timezone' 2>&1 | tr '\n' ' '
    )" "$(date +%z) $(readlink /etc/localtime | sed 's/.*zoneinfo.//') "
    same "VPN in a container: /dev/net/tun" "$(docker run --rm --cap-add NET_ADMIN --device /dev/net/tun alpine sh -c '
        tunctl -t vpn >/dev/null && ls /sys/class/net | grep -c vpn' 2>&1)" 1

    local own
    for own in /opt/*/ /usr/local/*/; do
        [ -d "$own" ] && break
    done
    same "a Mac folder from /opt or /usr/local" \
        "$(docker run --rm -v "$own:/x:ro" alpine ls /x | LC_ALL=C sort | md5)" \
        "$(ls "$own" | LC_ALL=C sort | md5)"
    same "what /opt on the Mac does not have is created in Linux" \
        "$(docker run --rm -v /opt/geckon-check/data:/x alpine sh -c 'echo 1 >/x/a; cat /x/a' 2>&1) $([ -e /opt/geckon-check ]; echo $?)" \
        "1 1"

    ssh-keygen -q -t ed25519 -N '' -f "$WORK/key"
    ssh-agent -D -a "$WORK/agent" >/dev/null &
    local agent=$!
    sleep .5
    SSH_AUTH_SOCK=$WORK/agent ssh-add -q "$WORK/key" 2>/dev/null
    SSH_AUTH_SOCK=$WORK/agent geckon start >/dev/null
    keys() { docker run --rm -v /run/host-services/ssh-auth.sock:/a node:22-alpine node -e '
        const s = require("net").connect("/a", () => s.write(Buffer.from([0, 0, 0, 1, 11]))) // which keys are there?
        s.on("data", d => { console.log(d[4], d.readUInt32BE(5)); process.exit() }).on("close", () => console.log("refused")).on("error", () => {})' 2>&1; }
    same "the SSH agent of the Mac in a container" "$(keys)" "12 1"
    same "without the socket nobody reaches the agent, even without seccomp" "$(
        docker run --rm --security-opt seccomp=unconfined -v /:/vm:ro alpine chroot /vm socat -u -T 3 VSOCK-CONNECT:2:22 /dev/null 2>&1 |
            grep -c 'unreachable'
    )" 1

    kill $agent
    wait $agent 2>/dev/null
    same "the SSH agent is closed: refused, not hung" "$(keys)" refused
    same "an Intel image" "$(docker run --rm --platform linux/amd64 debian:stable-slim uname -m 2>/dev/null)" x86_64

    # An ordinary user of an amd64 image must get the rights of a setuid program, as on a real Intel.
    same "setuid in an Intel image" "$(docker run --rm --platform linux/amd64 alpine sh -c '
        apk add -q sudo 2>/dev/null; adduser -D u; echo "u ALL=(ALL) NOPASSWD:ALL" >/etc/sudoers.d/u
        su -c "sudo -n id -u" u 2>/dev/null | tail -1')" 0
    same "HTTP/2 and HTTP/1 through the socket in turns" "$(
        for _ in 1 2 3; do
            curl -s --http2-prior-knowledge --unix-socket "$GECKON_HOME/docker.sock" http://docker/_ping
            docker version >/dev/null && echo -n ' '
        done
    )" "OK OK OK "

    for i in $(seq 20); do
        docker run -d --rm --name "small$i" redis:7-alpine >/dev/null &
    done
    wait
    same "20 plain containers hold no empty large pages" "$(
        docker run --rm --privileged --pid=host alpine sh -c '
        for p in $(pidof redis-server); do cat /proc/$p/smaps_rollup; done' |
            awk '/^Rss/ { n++ } /^AnonHuge/ { kb += $2 } END { print n, kb }'
    )" "20 0"

    docker rm -f $(seq -f small%g 20) >/dev/null
    same "but a big program gets them" "$(docker run --rm node:22-alpine node -e '
        const b = Buffer.alloc(64 << 20, 1), s = require("fs").readFileSync("/proc/self/smaps_rollup", "utf8"); console.log(+/AnonHuge\w+: +(\d+)/.exec(s)[1] > 5e4)')" true

    # khugepaged builds no large page where only one page out of 512 is in use, or a quiet program would grow on its own
    # (max_ptes_none in geckon-start). We raise huge_after_mb to create such places and speed up the scan: 3 s instead of 1 h.
    same "places that are almost empty do not become large pages" "$(docker run --rm --privileged node:22-alpine node -e '
        const { readFileSync: get, writeFileSync: put } = require("fs"), dir = "/sys/kernel/mm/transparent_hugepage/khugepaged/", was = {};
        const after = "/sys/module/huge_memory/parameters/huge_after_mb", set = (f, v) => { was[f] ??= get(f, "utf8"); put(f, v); };
        const huge = () => +/AnonHuge\w+: +(\d+)/.exec(get("/proc/self/smaps_rollup", "utf8"))[1] >> 10;
        set(after, "999"); const b = Buffer.allocUnsafeSlow(66 << 20); for (let i = 0; i < 33; i++) b[i << 21] = 1;
        set(after, "1"); const c = Buffer.alloc(8 << 20, 1), before = huge(); set(dir + "pages_to_scan", "65536"); set(dir + "scan_sleep_millisecs", "100");
        setTimeout(() => { console.log(huge() - before < 10, b[0] + c[0]); for (const f in was) put(f, was[f]); }, 3000)')" "true 2"

    local took=9 begin
    for _ in 1 2 3; do
        geckon start >/dev/null
        docker ps >/dev/null
        begin=$SECONDS
        geckon stop >/dev/null
        took=$((SECONDS - begin))
        [ $took -lt 4 ] && break
    done
    same "stop right after a docker command" "$((took < 4))" 1
}
