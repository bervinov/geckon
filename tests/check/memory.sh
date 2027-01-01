# lazy_memory=on: Linux describes memory only when it gets to it (guest/modules/kernel.patch, item 19).
memory_group() {
    linux() { docker run --rm --privileged --pid=host --network none alpine nsenter -t 1 -m -u -n -i sh -c "$1"; }

    size() { geckon status | sed -n 's/^memory *\([0-9]*\) .*/\1/p'; }

    # An empty geckon gives memory back to the Mac in its first seconds, on a busy Mac longer. We take the least of 30 s.
    taken() {
        for _ in $(seq 10); do
            sleep 3
            size
        done | sort -n | head -1
    }

    lazy() { echo $(($(linux 'cat /sys/module/page_alloc/parameters/lazy_kb') >> 10)); }

    # Programs and the kernel itself choose their sizes from these numbers. They vary by a few pages at each start.
    sizes() {
        linux 'grep -E "MemTotal|CommitLimit" /proc/meminfo; grep -E "^ +(min|low|high|spanned|present) |protection" /proc/zoneinfo; cat /proc/sys/vm/min_free_kbytes /proc/sys/kernel/threads-max' |
            tr -cs '0-9\n' ' '
    }

    # Both values are written out: the check does not care which one is the default.
    restart() {
        geckon stop >/dev/null
        grep -v '^lazy_memory' "$GECKON_HOME/config" 2>/dev/null >"$WORK/config"
        { cat "$WORK/config"; echo "lazy_memory=$1"; } >"$GECKON_HOME/config"
        geckon start >/dev/null
    }

    # Whether the Mac is short of memory (see src/pressure.rs): 1 is enough, 2 is a warning.
    echo 1 >"$WORK/pressure"
    export GECKON_PRESSURE=$WORK/pressure

    local usual before beside gigabytes=$(($(sysctl -n hw.memsize) >> 31))
    restart off
    usual=$(taken)
    before=$(sizes)
    same "with lazy_memory=off all the memory is described" "$(lazy)" 0
    restart on
    same "an empty geckon takes less of the Mac: at least 10 MB less for each gigabyte of its own" \
        "$(taken | awk -v usual="$usual" -v spared=$((gigabytes * 10)) '{ print ($1 + spared <= usual ? "yes" : $1 " and " usual) }')" yes
    same "the size of memory and the reserves of the kernel are the same" "$(
        paste <(echo "$before") <(sizes) |
            awk '{ for (i = 1; i <= NF / 2; i++) { d = $i - $(i + NF / 2); if (d * d > (4 + $i / 1000) ^ 2) print $i, $(i + NF / 2) } } END { print (NR > 9) }'
    )" 1
    same "more than half of the memory is not described yet" "$(($(lazy) > gigabytes * 512))" 1

    linux 'while [ ! -e /run/enough ]; do echo 1 >/proc/sys/vm/compact_memory; cat /proc/kpageflags /proc/kpagecount /proc/pagetypeinfo >/dev/null; /etc/geckon-tidy; sleep .2; done' >/dev/null 2>&1 &
    beside=$!
    same "2 GB of new memory are checked while it is compacted, given back to the Mac and read by page numbers" \
        "$(docker run --rm -v "$TESTS:/t:ro" node:22-alpine node /t/memory.js 200)" \
        "threads 30, wrong pages 0"

    linux ': >/run/enough'
    wait $beside
    same "while there is plenty of memory, Linux stops nobody for it and moves nothing out" \
        "$(linux 'awk "/^(allocstall_|pgscan_direct |pgscan_kswapd |pswpout )/ { sum += \$2 } END { print sum + 0 }" /proc/vmstat')" \
        0
    same "free memory agrees with the lists of the kernel to 16 MB" "$(linux 'cat /proc/meminfo /proc/buddyinfo' | awk '/^MemFree/ { free = $2 }
        /^Node/ { for (i = 5; i <= NF; i++) lists += $i * 4 * 2 ^ (i - 5) } END { d = free - lists; print (d * d < 16384 ^ 2 ? "yes" : free " and " lists) }')" yes
    same "a page of 1 GB, all memory is opened for it" \
        "$(linux 'cd /sys/kernel/mm/hugepages/hugepages-1048576kB; echo 1 >nr_hugepages; cat nr_hugepages; echo 0 >nr_hugepages') $(lazy)" \
        "1 0"

    # The cache of a file with holes takes as much memory as of any other, but the disk is left alone.
    linux 'cd /var/lib/docker; truncate -s 2G holes; cat holes >/dev/null'
    before=$(size)
    sleep 6 # so often does geckon look
    same "while the Mac has enough memory, Linux keeps the files it has read" "$(($(size) > before - 700))" 1
    echo 2 >"$WORK/pressure"
    wait_for eval '[ "$(size)" -lt $((before - 1700)) ]'
    same "when the Mac is short of it, 2 GB of them go back within seconds" "$(($(size) < before - 1700))" 1
    wait_for grep -q 'the Mac is short of memory, Linux gave back' "$GECKON_HOME/geckon.log"
    same "  and the log tells about it" "$(sed -n 's/.*\(short of memory, Linux gave back\) [12][0-9][0-9][0-9] MB.*/\1/p' "$GECKON_HOME/geckon.log")" \
        "short of memory, Linux gave back"
    echo 1 >"$WORK/pressure"
    linux 'rm /var/lib/docker/holes'

    same "neither kexec nor hibernation: they write to memory without asking the kernel" \
        "$(linux 'ls /sys/power/state /sys/power/disk /sys/kernel/kexec_loaded 2>/dev/null')" \
        /sys/power/state
    same "the kernel has not complained about anything" "$(linux dmesg | awk '
        tolower($0) ~ /bug:|warning:|oops|bad page|unable to handle|out of memory/ && !/initial console/ && ++said <= 3
        END { if (NR < 50) print "lines in the kernel log: " NR }')" ""
}
