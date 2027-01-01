# Intel images. gcc, a program for Intel itself, builds the checks in C from tests/intel. With FEX each of them
# runs twice: first FEX translates it on the go, then it takes ready code, and the program must behave the same.
intel_group() {
    linux() { docker run --rm --privileged --pid=host alpine nsenter -t 1 -m -- sh -c "$1"; }
    local who='sed -n "s|^interpreter .*/||p" /proc/sys/fs/binfmt_misc/x86_64' x="docker run --rm --platform linux/amd64" how name one
    same "programs for Intel run through QEMU" "$(linux "$who")" qemu-x86_64

    # An address on Intel has 47 bits, and programs keep things in the rest: Redis in its allocator, Go in garbage
    # collection. Without the module geckon_x86 QEMU gives higher addresses, and both crash at once. Since 1.25 Go
    # stores an address in another way, so the image is old. It gets so little memory that the collection never stops.
    packed() {
        docker run -q --rm --platform linux/amd64 $how redis:7-alpine \
            sh -c 'redis-server --save "" >/dev/null & for _ in 1 2 3 4 5 6 7 8 9; do sleep .5
            redis-cli ping 2>/dev/null && break; done'
        docker run -q --rm --platform linux/amd64 $how -e GOGC=1 -e GOMEMLIMIT=1 -e GODEBUG=gctrace=1 traefik/whoami:v1.11.0 -h 2>&1 |
            grep -oE '^(gc 9 |fatal error)'
    }

    same "Redis and a program in Go work through QEMU" "$(packed | xargs)" "PONG gc 9"

    geckon stop >/dev/null
    echo intel=rosetta >"$GECKON_HOME/config"
    same "a wrong value of intel is named" "$(geckon start 2>&1 | grep -c 'intel=rosetta')" 1

    echo intel=fex >"$GECKON_HOME/config"
    geckon start >/dev/null
    same "and with intel=fex through FEX" "$(linux "$who")" FEX
    same "the service that makes ready code has its own group: a memory limit, a process limit, leases are off" "$(
        linux 'cd /sys/fs/cgroup/x86; echo $(cat memory.max memory.swap.max pids.max) \
        $(grep -cx "$(pidof geckon-x86)" cgroup.procs) $(cat /proc/sys/fs/leases-enable)'
    )" "1610612736 0 64 1 0"

    cp -R "$TESTS/intel" "$WORK/intel-image"
    cat >"$WORK/intel-image/Dockerfile" <<'END'
FROM debian:stable-slim
RUN apt-get update -qq && apt-get install -y -qq --no-install-recommends gcc libc6-dev >/dev/null
COPY *.c /src/
WORKDIR /src
RUN for w in 0 1 2; do gcc -O1 -shared -fPIC -Wl,-z,separate-code -Wl,--build-id=none -DW=$w library.c -o /usr/lib/x86_64-linux-gnu/libw$w.so; done && \
    gcc -O1 -fexceptions -fasynchronous-unwind-tables code.c -o code && gcc -O2 signals.c -lm -o signals && gcc -O2 sleep.c -o sleep && \
    gcc -O2 trick.c -o trick && gcc -O2 page.c -o page
END
    same "docker build for Intel: apt and gcc" \
        "$(docker build -q --platform linux/amd64 -t intel "$WORK/intel-image" 2>&1 | grep -c '^sha256:')" \
        1

    x="$x --tmpfs /tmp:exec" # without exec nothing runs from /tmp, and the tests put their programs and libraries there

    # The checks of a program share a container, only failures are
    # printed: 124 is over 200 s, above 128 killed by a signal.
    bad() {
        $x $how intel \
            sh -c 'program=$1; shift; for test; do out=$(timeout 200 ./$program $test 2>&1); code=$?; last=$(printf "%s\n" "$out" | tail -1)
        [ "$last" = "${test% *} ok" ] || echo "$test: code $code, $last"; done; echo all' - "$@" >"$WORK/$1.bad"
    }

    for how in "-e GECKON_X86=plain" ""; do
        [ -n "$how" ] && name="translation on the go" || { # ready code is made after the second run
            name="ready code"
            for _ in 1 2 3; do
                bad code regs
                bad signals masks
                bad sleep naps
                sleep 1
            done
        }
        bad code dl returns patch over faults alarms forks unwind clocks move jits preempt mends regs order whole \
            doors chain "twins 2000" windows pieces mixed jail &
        bad signals masks waits takes storm jumps flags threads child fibers spawns births spaces rounding numbers \
            limits deaths inherits locks probes crowd folders &
        bad sleep kinds pipes wakes naps births forks execs &
        wait
        same "$name: own code, libraries, memory order" "$(cat "$WORK/code.bad")" all
        same "$name: signals, threads, starting programs, division" "$(cat "$WORK/signals.bad")" all
        same "$name: system calls that sleep" "$(cat "$WORK/sleep.bad")" all
    done
    same "the code is ready, and the program has taken it" \
        "$($x intel sh -c 'cat /proc/self/maps | grep -cE "/[0-9a-f]{64}$"' | grep -c '^[1-9]')" \
        1

    # Three containers: one path, one size, different contents. And the same in one container: a library is replaced.
    for one in 0 1 2; do
        $x intel sh -c "cp /usr/lib/x86_64-linux-gnu/libw$one.so /usr/lib/x86_64-linux-gnu/libw0.so; ./code images libw0.so" &
    done | cut -d, -f1 | sort >"$WORK/three"
    wait
    same "each container has its own library" "$(xargs <"$WORK/three")" "library 0 library 1 library 2"
    same "a library is replaced while the program runs" "$($x intel ./code swap 2>&1 | tail -1)" "swap ok"

    # A program changes past the change counter of its file: blocks are swapped, or a write comes after the file is closed.
    dd if=/dev/zero of="$WORK/slow" bs=1m count=5 2>/dev/null
    one="$x -v tricks:/v -v $WORK:/slow:ro intel sh -c"
    $one 'for i in a b c; do cp page /v/$i; done; /v/a; sleep 1; ./trick zero /v/a; /v/a; /v/a; sleep 1' >/dev/null 2>&1
    same "a neighbor with the same program has not noticed the change" \
        "$($one 'for i in 1 2 3 4 5; do /v/b; sleep .5; done' | sort | uniq -c | xargs)" \
        "5 5ca1ab1e"
    same "after a swap of blocks the old ready code is not used" \
        "$($one '/v/c; sleep .5; /v/c; ./trick zero /v/c >/dev/null; /v/c; /v/c' 2>/dev/null | xargs)" \
        "5ca1ab1e 5ca1ab1e"
    same "nor after a write to a closed file" "$($one 'for i in 1 2 3 4 5 6 7 8; do cp page /v/$i
        ./trick hold /v/$i /slow/slow "/v/$i >/dev/null; sleep .05" >/dev/null && break; done; sleep .5; /v/$i; sleep .5; /v/$i' | xargs)" \
        "badc0de badc0de"

    docker volume rm tricks >/dev/null
    same "setuid in an Intel image on FEX" "$(
        $x alpine sh -c 'apk add -q sudo 2>/dev/null; adduser -D u; echo "u ALL=(ALL) NOPASSWD:ALL" >/etc/sudoers.d/u
        su -c "sudo -n id -u" u 2>/dev/null | tail -1'
    )" 0

    # We ask apk and not uname: Docker does not ask the kernel for a 32-bit name, and uname honestly says x86_64
    same "a 32-bit image" "$(docker run --rm --platform linux/386 alpine apk --print-arch)" x86

    # glibc before 2.28 reads folders with the old kernel call getdents: centos 7, debian 9, ubuntu 18.04 and mysql 5.7
    for one in fex qemu; do
        docker run --rm -e GECKON_X86=$one --platform linux/amd64 debian:8-slim ls -R /usr /etc >"$WORK/list.$one"
    done
    same "an image with an old glibc: the same list of folders as through QEMU" \
        "$(cmp "$WORK/list.fex" "$WORK/list.qemu" && awk 'END { print (NR > 1000) }' "$WORK/list.fex")" \
        1
    same "a program can be run through QEMU too" "$(
        docker run --rm -e GECKON_X86=qemu --platform linux/amd64 debian:stable-slim \
            sh -c 'grep -c /proc/self/maps -e "/[0-9a-f]\{64\}$"; uname -m' | xargs
    )" "0 x86_64"

    how="-e GECKON_X86=qemu"
    same "and so can Redis and Go" "$(packed | xargs)" "PONG gc 9"

    # FEX that does not start: a folder stands in place of its file, and geckon-start puts the new file into it
    linux 'cd /var/lib/geckon-x86 && rm FEX && mkdir FEX new'
    geckon stop >/dev/null
    geckon start >/dev/null
    same "FEX does not work: the log says so, and QEMU runs the programs" \
        "$(linux "$who") $(grep -c 'FEX does not work here' "$GECKON_HOME/geckon.log") $($x alpine uname -m)" \
        "qemu-x86_64 1 x86_64"

    geckon stop >/dev/null
    echo intel=qemu >"$GECKON_HOME/config"
    geckon start >/dev/null
    same "the setting is gone: QEMU again, the store of ready code is removed" \
        "$(linux "$who; sleep 1; ls -d /var/lib/geckon-x86 2>/dev/null | wc -l" | xargs)" \
        "qemu-x86_64 0"
}
