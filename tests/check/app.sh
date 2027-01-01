app_group() { # The app prints its window as text (--dump), nothing appears on the screen.
    local app=$PWD/target/geckon.app/Contents/MacOS/geckon-app out=$WORK/window.txt name
    window() { GECKON_BIN=$BIN "$app" --dump "$@" >"$out"; } # how many seconds, the project, what to do with it
    column() { awk -F'\t' -v kind="$1" -v at="$2" '$1 == kind { print $at }' "$out"; }
    cat >"$WORK/app.yml" <<'YML'
services:
  web: {image: "nginx:alpine", ports: ["28801:80"], depends_on: [api]}
  api: {image: "node:22-alpine", init: true, ports: ["28802:3000", "28803:5000/udp"], command: [node, -e, "
    require('http').createServer((_, answer) => answer.end('ok')).listen(3000, () => console.log('listening on 3000'));
    setInterval(() => { for (let i = 0; i < 2e7; i++); }, 100)"]}
  cache: {image: "redis:7-alpine"}
YML
    for name in 28:shop 29:docs 30:wiki; do
        sed "s/\"28/\"${name%:*}/g" "$WORK/app.yml" | docker compose -p "${name#*:}" -f - up -d >/dev/null 2>&1 &
    done
    docker run -d --name hello nginx:alpine >/dev/null
    docker run --name broken alpine sh -c 'exit 3'
    wait
    docker compose -p wiki stop >/dev/null 2>&1
    wait_for answers http://localhost:28802
    docker exec docs-cache-1 redis-benchmark -t set -r 300000 -n 300000 -d 300 -P 64 -q >/dev/null
    geckon sleep docs >/dev/null

    # The minutes could change between two questions. The memory changes on its own too: while geckon-cache gives the cache of files
    # back to the Mac, Docker also counts the program file as memory of the container (node goes from 10 MB to 60). So we try three times.
    used() { docker stats --no-stream --format '{{.Name}} {{.MemUsage}}' shop-web-1 shop-api-1 shop-cache-1 hello; }
    in_window() { awk -F'\t' '$1 == "project" && $3 != "stopped" { print $2, $3 }' "$out" | sort | xargs; }

    in_status() {
        sed -n 's/^project \([^ ]*\) - \(running, \)*\([^,:]*\).*/\1 \3/p' "$WORK/status.txt" | sort | xargs
    }

    in_stats() { # docker stats is asked before the window and after it
        python3 -c '
import re, sys
seen = {line.split("\t")[1]: int(re.sub(r"\D", "", line.split("\t")[5])) for line in open(sys.argv[1]) if line.startswith("container")}
used = {}
for line in open(sys.argv[2]):
    number, unit = re.match(r"([\d.]+)(\w+)", line.split()[1]).groups()
    used.setdefault(line.split()[0], []).append(float(number) * {"KiB": 1 / 1024, "MiB": 1, "GiB": 1024}[unit])
for name, values in used.items():
    if not min(values) - 5 < seen[name] < max(values) + 5: print(name, values, "but in the window", seen[name])
print("compared", len(used))' "$out" "$WORK/used.txt"
    }

    for _ in 1 2 3; do
        used >"$WORK/used.txt"
        window 5 shop
        geckon status >"$WORK/status.txt"
        used >>"$WORK/used.txt"
        [ "$(in_window)" = "$(in_status)" ] && [ "$(in_stats)" = "compared 4" ] && break
    done
    same "the window: projects as in geckon status" "$(in_window)" "$(in_status)"
    same "stopped ones are visible too" \
        "$(awk -F'\t' '$1 == "project" && $3 == "stopped" { print $2 }' "$out" | sort | xargs)" \
        "broken wiki"
    same "containers and their states as in docker ps" \
        "$(awk -F'\t' '$1 == "container" { print $2, $3 }' "$out" | sort)" \
        "$(
            docker ps -a --format '{{.Names}} {{.State}} {{.Status}}' |
                awk '{ print $1, ($0 ~ /\(Paused\)$/ ? "asleep" : $2 == "running" ? $2 : "stopped") }' |
                sort
        )"
    same "ports as in docker ps" \
        "$(awk -F'\t' '$1 == "container" && $7 { print $2, $7 }' "$out" | sort)" \
        "$(
            docker ps --format '{{.Names}} {{.Ports}}' | tr -d , |
                awk '{ line = ""; for (i = 2; i <= NF; i++) if (sub(/^0\.0\.0\.0:/, "", $i)) { sub(/->/, ":", $i); line = line " " $i } if (line) print $1 line }' |
                sort
        )"
    same "addresses as in geckon status, and they open" \
        "$(column project 5 | xargs -n 1 | sort | xargs) $(code "$(awk -F'\t' '$2 == "hello" { print $5; exit }' "$out")")" \
        "$(awk '$1 == "site" { print $2 }' "$WORK/status.txt" | sort | xargs) 200"

    same "memory as in docker stats" "$(in_stats)" "compared 4"
    same "the CPU is used by the container that works" "$(
        awk -F'\t' '$1 == "container" && $2 ~ /^shop/ { sub(/,.*/, "", $5); print $5, $2 }' "$out" | sort -n | tail -1 | cut -d' ' -f2
    )" shop-api-1
    echo "     CPU of shop-api-1: in the window $(awk -F'\t' '$2 == "shop-api-1" { print $5 }' "$out"), in docker stats $(docker stats \
        --no-stream --format '{{.CPUPerc}}' shop-api-1)"
    same "the exit code of the container that failed" "$(awk -F'\t' '$2 == "broken" && $1 == "container" { print $4 }' "$out")" "exit code 3"
    same "the log of the chosen project" "$(grep -c '^log.*listening on 3000' "$out")" 1
    same "an open window asks at most once in 2 s, a closed one is silent" \
        "$(column asked 2 | awk '{ print ($1 <= 5) }') $(column asked 3)" \
        "1 0"

    docker run -d --name counter alpine sh -c 'line=0; while sleep 0.2; do echo $((line += 1)); done' >/dev/null
    window 3 counter cover
    docker rm -f counter >/dev/null
    same "another window covered ours: the lines stayed, and then the log went on with nothing missed and nothing twice" \
        "$(($(column covered 2) > 0)) $(column lines 2)" \
        "1 $(column log 3 | tail -1)"

    # Asleep under an open window: its log is read, its use is asked for, and nobody needs pages from the disk.
    disturbed() {
        docker run --rm --cgroupns=host alpine \
            sh -c "cd /sys/fs/cgroup/docker; for id in $(docker inspect -f '{{.Id}}' docs-web-1 docs-api-1 docs-cache-1 | xargs); do
        grep -E '^(pgmajfault|pswpin|workingset_refault_anon) ' \$id/memory.stat; cat \$id/memory.swap.current; done"
    }

    sleep 3
    disturbed >"$WORK/before.txt"
    window 12 docs
    disturbed >"$WORK/after.txt"
    same "a window with its log does not wake a sleeping project" \
        "$(state docs | cut -d, -f1 | cut -c1-6) $(paused docs) $(grep -c '^log.*listening on 3000' "$out")" \
        "asleep 3 1"
    same "and it read no page from the disk" \
        "$(diff "$WORK/before.txt" "$WORK/after.txt" && echo "$(wc -l <"$WORK/after.txt" | xargs)")" \
        "$(wc -l <"$WORK/before.txt" | xargs)"
    same "the window sees memory that went to the disk" "$(awk -F'\t' '$2 == "docs" { print ($4 + 0 > 50) }' "$out")" 1

    window 4 docs wake
    same "wake it from the window" \
        "$(paused docs) $(awk -F'\t' '$1 == "project" && $2 == "docs" { print $3 }' "$out")" \
        "0 stays awake"

    window 4 docs sleep
    same "put it to sleep" "$(paused docs)" 3

    window 6 wiki start
    same "start it, first api, then web" "$(
        docker inspect -f '{{.State.StartedAt}} {{.Name}}' wiki-api-1 wiki-web-1 | sort | awk '{ print $2 }' | xargs
    ) $(
        docker ps -q --filter name=wiki | wc -l | tr -d ' '
    )" "/wiki-api-1 /wiki-web-1 3"

    window 9 wiki stop
    same "stop it" "$(docker ps -q --filter name=wiki | wc -l | tr -d ' ') $(column trouble 2)" "0 "

    (sleep 5; docker stop -t 0 hello >/dev/null) &
    window 3
    wait
    same "a closed window asked once, when a container was stopped" "$(column asked 3)" 1

    docker run -d --name lazy -p 28804:80 nginx:alpine >/dev/null
    left() { # in how many seconds lazy falls asleep
        geckon status --json | python3 -c '
import json, sys
print(next(p["sleeps_in"] for p in json.load(sys.stdin)["projects"] if p["name"] == "lazy" and p["sleeps_in"] is not None))' 2>/dev/null
    }
    wait_for left
    echo sleep_after=10 >"$GECKON_HOME/config"
    now=$(left)
    for _ in $(seq 40); do
        sleep 2
        state lazy | grep -q asleep && break
    done
    same "a new sleep_after shows at once and works without a restart" "$((${now:-99} <= 10)) $(paused lazy)" "1 1"

    geckon stop >/dev/null
    window 1
    same "geckon is off" \
        "$(column geckon 2) $(column trouble 2) $(geckon status --json | grep -c '"state":"off"')" \
        "off  1"

    window 12 geckon start
    same "turn it on from the window, and it lives without the app" \
        "$(column geckon 2) $(column trouble 2) $(docker info -f '{{.OSType}}')" \
        "running  linux"

    window 12 geckon stop
    same "turn it off from the window" "$(column geckon 2) $(geckon status --json | grep -c '"state":"off"')" "off 1"
}
