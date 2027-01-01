comfort_group() { # geckon debug
    linux() { docker run --rm --privileged --pid=host alpine nsenter -t 1 -m -n sh -c "$1"; }
    seconds() { python3 -c 'import time; print(int(time.time() * 1000))'; } # in milliseconds
    local begin disk
    disk=$(linux 'cat /sys/block/vda/dev' | tr : ' ')

    # The image has only one program: no shell and no folders.
    docker run --rm alpine tar -c /lib/ld-musl-aarch64.so.1 /bin/busybox 2>/dev/null |
        docker import -c 'CMD ["/bin/busybox", "sleep", "1000"]' - only >/dev/null
    docker run -d --name bare -e 'WORD=two words' -e LD_PRELOAD=/none.so -p 28201:80 only >/dev/null
    docker run -d --name locked --read-only --cap-drop ALL --user 1000 --security-opt no-new-privileges --pids-limit 1 \
        --memory 16m --network none alpine sleep 1000 >/dev/null
    same "debug: a shell where there is none" \
        "$(geckon debug bare sh -c 'echo $WORD; exit 7'; echo $?)" \
        "$(printf 'two words\n7')"
    same "  it sees the processes of the container, its name, address and files" "$(
        geckon debug bare sh -c 'ps | grep -c "[s]leep 1000"; hostname; ip -4 addr show eth0 | sed -n "s/.*inet \([0-9.]*\).*/\1/p"; ls /bin'
    )" "$(
        printf '1\n%s\n%s\nbusybox' "$(docker inspect -f '{{.Config.Hostname}}' bare)" \
            "$(docker inspect -f '{{.NetworkSettings.Networks.bridge.IPAddress}}' bare)"
    )"
    same "  and in a container locked down on all sides" \
        "$(geckon debug locked sh -c 'ps | grep -c "[s]leep 1000"; cat /etc/alpine-release; touch /x 2>&1 | grep -c Read-only')" \
        "$(printf '1\n%s\n1' "$(docker run --rm alpine cat /etc/alpine-release)")"

    # A hostile container has replaced ls and made a device file of the Linux disk. It cannot open it, and the shell must not.
    docker run -d --name evil -e ENV=/start alpine \
        sh -c "mknod /disk b $disk; echo 'echo fake' | tee /start >/bin/ls; chmod 755 /bin/ls; sleep 1000" >/dev/null
    sleep .5
    same "  a hostile container: our own ls, the disk of Linux is not visible, no mounting" "$(
        geckon debug evil \
            sh -ic 'ls -d /disk; head -c 1 /disk | wc -c; mknod /d2 b 1 1 || mount -t tmpfs x /mnt || echo forbidden; head -c 1 /dev/zero | wc -c' 2>/dev/null |
            xargs
    )" "/disk 0 forbidden 1"
    same "  and another package cannot be installed through it" \
        "$(geckon debug evil add --allow-untrusted --repository http://127.0.0.1:9 x 2>&1 | grep -c 'only names')" \
        1
    docker rm -f evil >/dev/null

    docker run -d --name whole --pid=host alpine sleep 1000 >/dev/null
    same "  with --pid=host processes of Linux are visible, but nobody gets into them" \
        "$(geckon debug whole sh -c 'ps | grep -q "[c]ontainerd" && echo seen; ls /proc/1/root/ || echo forbidden' 2>/dev/null | xargs)" \
        "seen forbidden"
    docker rm -f whole >/dev/null

    docker run -d --name intel --platform linux/amd64 debian:stable-slim sleep 1000 >/dev/null
    same "  in an Intel container its own programs work too" \
        "$(geckon debug intel sh -c 'uname -m; /usr/bin/dpkg --print-architecture' | xargs)" \
        "aarch64 amd64"
    docker rm -f intel >/dev/null

    head -c 20000000 /dev/urandom >"$WORK/big"
    same "  20 MB through stdin and back, errors separately" \
        "$(geckon debug bare sh -c 'cat; echo no >&2' <"$WORK/big" 2>/dev/null | md5)" \
        "$(md5 -q "$WORK/big")"

    local long
    long=$(head -c 100000 /dev/zero | tr '\0' x)
    same "  a command of 300 KB" "$(geckon debug bare sh -c 'echo $#' sh "$long" "$long" "$long" 2>&1 | cut -c1-80)" 3
    same "  a terminal: the window size, Ctrl+C, the exit code" \
        "$(python3 "$TESTS/terminal.py" "$BIN" bare)" \
        "24 80, 50 132, [24;9R, 130, 5"

    # What the shell has started goes with it: in the background, detached, or by a command killed on the Mac.
    ours() { geckon debug bare ps | grep -c '[s]leep 50[0-9]$'; }
    none() { [ "$(ours)" = 0 ]; }
    local before
    before=$(docker diff bare | sort | md5)
    same "  background programs live while the shell is open" \
        "$(geckon debug bare sh -c 'sleep 501 & (setsid sleep 502 &); sleep .3; ps | grep -c "[s]leep 50[0-9]$"') $(ours)" \
        "2 0"

    "$BIN" debug bare sleep 503 &
    local cut=$!
    sleep 1
    local was
    was=$(ours)
    kill -9 $cut
    wait $cut 2>/dev/null
    wait_for none
    same "  the command on the Mac was killed" "$was $(ours)" "1 0"
    same "  there are no traces in the container and in Linux" \
        "$(docker diff bare | sort | md5) $(linux 'ls /sys/fs/cgroup' | grep -c geckon-debug)" \
        "$before 0"

    geckon debug bare sleep 504 &
    local open=$!
    sleep 1
    begin=$(seconds)
    docker stop -t 1 bare >/dev/null
    wait $open
    same "  it does not delay stopping the container" \
        "$? $(($(seconds) - begin < 4000)) $(geckon debug bare true 2>&1 | grep -c 'docker start bare')" \
        "137 1 1"

    docker start bare >/dev/null

    # The first call downloads a program into a folder of Linux, and it stays. A container with no network has it too.
    same "  curl downloads itself and says so" "$(
        geckon debug locked curl --version 2>"$WORK/said" | head -1 | cut -d' ' -f1
    ) $(
        grep -c 'dl-cdn.alpinelinux.org' "$WORK/said"
    ) $(
        geckon debug bare curl --version 2>&1 | head -1 | cut -d' ' -f1
    )" "curl 1 curl"

    linux 'cd /var/lib/geckon-debug/etc/apk && cp repositories old && echo http://127.0.0.1:9/main >repositories && rm -rf ../../var/cache/apk/*'
    same "  without the internet what was downloaded works, and there is a message about the rest" "$(
        geckon debug bare curl --version | grep -c '^curl'
    ) $(
        geckon debug bare htop 2>&1 | grep -c internet
    ) $(
        geckon debug bare sh -c 'echo ok'
    )" "1 1 ok"

    linux 'cd /var/lib/geckon-debug/etc/apk && mv old repositories'
    geckon sleep bare >/dev/null
    same "  a sleeping project wakes up" "$(paused bare) $(geckon debug bare echo yes)" "1 yes"

    geckon debug bare sleep 14 &
    open=$!
    sleep 12
    was=$(paused bare)
    wait $open
    asleep() { [ "$(paused bare)" = 1 ]; }
    wait_for asleep
    wait_for asleep
    same "  and stays awake while the shell is open" "$was $(paused bare)" "0 1"

    docker rm -f bare locked >/dev/null
}
