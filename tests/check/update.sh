# The common start of two groups about a new Docker: containers with data on a disk with an old Docker, from old Alpine.
older() {
    linux() {
        docker run --rm --privileged --pid=host --network none alpine nsenter -t 1 -m -u -n -i sh -c "u=/var/lib/geckon-update; $1"
    }

    engine() { docker version -f '{{.Server.Version}}' 2>/dev/null; }
    shop() { docker compose -p shop -f "$GECKON_HOME/shop.yml" "$@" 2>/dev/null; }

    # What must survive: a volume, a layer of a container, a folder that Docker made among the programs of Linux, a project.
    all() {
        wait_for docker exec db pg_isready -h 127.0.0.1
        docker exec db psql -qtA -U postgres -c 'select sum(n) from numbers'
        docker start box >/dev/null
        docker exec box sh -c 'cat /layer /v/file /shop/file | md5sum'
        shop up -d
        shop exec -T cache redis-cli get key
        docker ps -a --format '{{.Names}}' | sort | xargs
        docker volume ls -q | sort | xargs
        docker network ls --format '{{.Name}}' | sort | xargs
        docker images -q | sort -u | wc -l
    }

    # Which Docker, is the data intact, how many programs are not from it, what is left of the switch.
    look() {
        echo "$(engine) $(
            diff <(echo "$data") <(all) >"$WORK/differ" && echo intact || echo "the data is different: $(grep '^[<>]' "$WORK/differ" | xargs)"
        ) $(
            linux 'sh /etc/geckon-update apk --root / audit --system | grep -cE " (bin|sbin|lib|usr)/"
        for _ in $(seq 50); do ls $u | grep -qxE "next|old" || break; sleep .1; done; ls $u | grep -xE "next|old|ready|go|trial"' | xargs
        )"
    }

    from() { # until the next start
        linux "for part in main community; do echo http://192.168.127.254:$(cat "$mirror/port")/$1/\$part; done >\$u/apk/etc/apk/repositories"
    }

    again() {
        geckon stop >/dev/null
        geckon start 2>&1
    }

    power() { kill -9 "$(pid 1)" "$(pid 2)"; } # the Mac lost power

    serve() {
        rm -f "$mirror/port"
        python3 "$TESTS/mirror.py" "${GECKON_CHECK_MIRROR:-$WORK}" "$mirror" &
        server=$!
        wait_for test -e "$mirror/port"
    }

    mirror=$GECKON_HOME/mirror new=$(engine)
    mkdir "$mirror"
    serve
    printf 'services: {cache: {image: "redis:7-alpine", command: redis-server --appendonly yes, volumes: ["data:/data"]}, web: {image: "nginx:alpine"}}\nvolumes: {data: }\n' >"$GECKON_HOME/shop.yml"
    docker run -d --name db --restart always -e POSTGRES_PASSWORD=x postgres:17-alpine >/dev/null
    wait_for docker exec db pg_isready -h 127.0.0.1
    docker exec db psql -q -U postgres -c 'create table numbers as select generate_series(1, 100000) as n'
    docker run -d --name box --stop-timeout 1 -v files:/v -v /usr/share/shop/data:/shop alpine \
        sh -c 'for file in /layer /v/file /shop/file; do
        [ -e $file ] || head -c 3000000 /dev/urandom >$file; done; sync; : >/done; sleep 9999' >/dev/null
    wait_for docker exec box ls /done
    shop up -d
    wait_for shop exec -T cache redis-cli set key value
    data=$(all)

    # geckon does not go back of its own will, so we put the old Docker where a downloaded one would be.
    from v3.24
    same "a Docker older than the one on the disk is not installed" \
        "$(geckon update 2>&1 | grep -c 'on the disk is newer') $(linux 'ls $u | grep -cxE "next|old"')" \
        "1 0"

    linux 'mkdir -p $u/next/etc/apk $u/next/lib/modules $u/next/var/lib $u/old/var/lib; cp -a $u/apk/etc/apk/keys $u/apk/etc/apk/repositories $u/next/etc/apk/; cp /etc/geckon-packages $u/next/var/lib/
        apk() { sh /etc/geckon-update apk --root $u/next add -q "$@"; }; apk --initdb --no-network 2>/dev/null; apk --no-cache $(cat /etc/geckon-packages) && sync && : >$u/ready'
    said=$(again)
    old=$(engine)
    same "the disk with the old Docker is ready" \
        "$([ "$old" != "$new" ] && echo other) $(echo "$said" | grep -c "is updated from $new to $old") $(look)" \
        "other 1 $old intact 0"
    same "at shutdown Docker wrote down how many images it has and where its data is" \
        "$(linux 'head -1 $u/known')" \
        "$(docker info -f '{{.Images}} {{.DockerRootDir}}')"
}

update_group() {
    local mirror server new old data said pids
    older
    from v3.25
    echo docker-engine >"$mirror/bad"
    same "a damaged package: refused, nothing has changed" \
        "$(geckon update 2>&1 | grep -c 'could not download.*docker-engine') $(look)" \
        "1 $old intact 0"
    rm "$mirror/bad"

    linux 'fallocate -l $(($(df -Pk / | awk "NR == 2 { print \$4 }") - 600000))K /big'
    same "the disk of Linux is almost full: refused" "$(geckon update 2>&1 | grep -c 'the disk of Linux is almost full')" 1
    linux 'rm /big'

    # The first number changes: geckon tells about it but does not install it on its own.
    linux "sed -i 's/^V:$old-/V:1.0-/' /lib/apk/db/installed"
    same "a Docker with a new major version is out: only if you agree" \
        "$(geckon update | grep -c "Docker $new is out.*geckon update ${new%%.*}") $(linux 'ls $u | grep -cxE "next|ready"')" \
        "1 0"

    linux "sed -i 's/^V:1.0-/V:$old-/' /lib/apk/db/installed"
    kill $server
    same "no network: refused at once, nothing has changed" \
        "$(time_of geckon update 2>/dev/null) $(geckon update 2>&1 | grep -c 'could not download') $(look)" \
        "fast 1 $old intact 0"
    serve

    from v3.25
    echo docker-engine >"$mirror/slow"
    geckon update >/dev/null 2>&1 &
    sleep 5
    said=$(linux 'ls $u | grep -xE "next|ready"')
    power
    rm "$mirror/slow"
    GECKON_UPDATE=on geckon start >/dev/null 2>&1
    from v3.25
    linux 'echo 0.1 >$u/version'
    same "a break in the middle of the download" "$said $(look)" "next $old intact 0"

    # A new version of geckon downloads it itself, a minute after the start, and disturbs nobody. The last one was 0.1.
    processes() { docker inspect -f '{{.Name}} {{.State.Pid}} {{.State.StartedAt}}' $(docker ps -aq); }
    pids=$(processes)
    for _ in $(seq 9); do
        wait_for eval "geckon status | grep -q '$new is downloaded and checked'" && break
    done
    same "the new Docker is downloaded on its own, status says so, and the containers are the same" \
        "$(geckon status | grep -c "$new is downloaded and checked") $(engine) $([ "$(processes)" = "$pids" ] && echo same)" \
        "1 $old same"

    power
    geckon start >/dev/null 2>&1
    same "after a power cut the old Docker runs, and the downloaded one waits" \
        "$(engine) $(linux 'ls $u | grep -x ready')" \
        "$old ready"

    wait_for eval "geckon status | grep -q '$new is downloaded and checked'"
    same "and status reminds of it" "$(geckon status | grep -c "$new is downloaded and checked")" 1

    linux 'echo mine >/usr/share/mine; echo theirs >$u/next/usr/share/mine' # a new package has taken the name of the user's file
    same "the next start switches to the new one" \
        "$(again | grep -c "is updated from $old to $new.*/var/lib/geckon-update/kept") $(look)" \
        "1 $new intact 0"
    same "a file of the user whose name is taken is put aside" \
        "$(linux 'cat /usr/share/mine $u/kept/*/usr/share/mine' | xargs)" \
        "theirs mine"
    same "and status names the versions" \
        "$(geckon status | sed -n 's/^engine  //p')" \
        "$(
            docker version -f '{{range .Server.Components}}{{.Name}} {{.Version}}, {{end}}' |
                sed 's/^Engine/Docker/; s/ v/ /g; s/, docker-init.*//'
        )"

    from v3.25
    same "there is nothing more to update" "$(geckon update | grep -c "Docker $new is the latest one")" 1
    kill $server
}

return_group() {
    local mirror server new old data said pause
    older

    instead() { # which new program to replace and with what. The real one stays next to it, its name is kept
        from v3.25
        geckon update >/dev/null 2>&1
        linux "cd \$u/next/usr/bin; mv $1 kept; printf '%s\n' '#!/bin/sh' '$2' >$1; chmod +x $1"
    }

    broken() { # what stands in for the new dockerd, what has happened, which reason is named
        instead dockerd "$1"
        said=$(again)
        same "$2: the old Docker is back, and geckon says why" \
            "$(echo "$said" | grep -c "$new did not work.*$3.*so Docker $old is back") $(look)" \
            "1 $old intact 0"
    }

    broken 'echo cannot start: sick; exit 1' "the new dockerd does not start" sick
    broken 'echo "#!/bin/sh" >/usr/bin/crun; exec /usr/bin/kept "$@"' "the new Docker does not start containers" 'containers do not start'
    broken 'echo "#!/bin/sh" >/usr/bin/runc; exec /usr/bin/kept "$@"' "the new Docker fails only with --privileged" 'containers do not start'
    broken 'exec /usr/bin/kept --data-root /srv/empty "$@"' "the new Docker does not see the containers" 'it does not see 7 containers and volumes'

    # We take the scripts that are in Linux itself now.
    docker run --rm -v /etc:/scripts:ro -v "$TESTS/steps.sh:/steps.sh:ro" alpine sh /steps.sh >"$WORK/steps" 2>&1
    grep -vE ': (right|WRONG)$' "$WORK/steps"
    while IFS= read -r said; do
        same "${said%: *}" "${said##*: }" right
    done < <(grep -E ': (right|WRONG)$' "$WORK/steps")
    same "breaks and the check of the new Docker: the trial came to its end" "$(grep -cE ': (right|WRONG)$' "$WORK/steps")" 13

    outage() { # the power goes off $2 s after Linux has written the words $1 to the log. Prints what the next start says
        rm -f "$GECKON_HOME/geckon.log"
        geckon start >/dev/null 2>&1 &
        wait_for grep -q "$1" "$GECKON_HOME/geckon.log" && sleep "$2" && power
        wait $!
        geckon start 2>&1
    }

    # The new Docker has already made its trial image and run a container from it, but had no time to clean up.
    instead docker '[ "$1" != rmi ] || { echo the trial is not cleaned up >/dev/console; sleep 9; }; exec /usr/bin/kept "$@"'
    geckon stop >/dev/null
    same "a break in the middle of the trial of the new Docker" \
        "$(outage 'the trial is not cleaned up' 0 | grep -c 'its start was interrupted') $(look)" \
        "1 $old intact 0"

    # The power goes off during the switch and before the new Docker has shown that it works. We begin
    # with the same disk each time: after an early break the switch goes on, and the new Docker stays.
    from v3.25
    geckon update >/dev/null 2>&1
    geckon stop >/dev/null
    cp -c "$GECKON_HOME/disk.img" "$WORK/ready.img"
    for pause in 0 .3 .7 1.5; do
        geckon stop >/dev/null
        rm -f "$GECKON_HOME/disk.img"
        cp -c "$WORK/ready.img" "$GECKON_HOME/disk.img"
        outage 'switching to the new Docker' $pause | grep 'its start was interrupted' >>"$WORK/returned"
        said=$(look)
        same "a break $pause s after the switch began" "${said#* }" "intact 0"
    done
    same "after a break the old Docker comes back" "$(sort -u "$WORK/returned" | wc -l | tr -d ' ')" 1
    kill $server
}
