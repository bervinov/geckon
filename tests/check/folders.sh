# How mkdir ends for root, for an ordinary user in a folder without the right to write, and in a read-only folder.
refusals() {
    local try='for name in have file new new have/new $(head -c 256 /dev/zero | tr "\0" a); do mkdir $name; done 2>&1; mkdir -p have; echo $?'
    docker run --rm -v "$1:/p" -w /p/root alpine sh -c "$try"
    docker run --rm -v "$1:/p" -w /p/user -u 1000 alpine sh -c "$try"
    docker run --rm -v "$1:/p:ro" -w /p/only alpine sh -c "$try"
}

folders_group() {
    local dir=$WORK/été\ à\ part
    mkdir -p "$dir/src"
    cd "$dir" || return
    echo hi >a.txt
    same "reading from the Mac" "$(docker run --rm -v "$dir:/w" alpine cat /w/a.txt)" hi

    docker run --rm -u 1000 -v "$dir:/w" alpine sh -c 'echo u > /w/u.txt'
    same "writing as an ordinary user" "$(cat u.txt)" u

    echo old >mac.txt
    chmod 644 mac.txt
    docker run --rm -v "$dir:/w" node:22-alpine sh -c '
        (while :; do ls -l /w >/dev/null; done) & exec su node -c "n=0; for i in \$(seq 300); do echo \$i >>/w/mac.txt && echo \$i >/w/src/n && n=\$((n+1)); done; echo \$n >/w/count"' 2>/dev/null
    same "300 writes by node while root reads the files" "$(cat count) $(stat -f %Lp mac.txt)" "300 644"

    : >grown
    same "what a large write adds is visible even if somebody was reading the end of the file" \
        "$(docker run --rm -v "$TESTS:/t:ro" -v "$dir:/w" node:22-alpine node /t/grow.js /w/grown)" "added 300, lost 0"

    mkdir "$WORK/early"
    cp "$TESTS/early.c" "$TESTS/twice.c" "$WORK/early"
    printf '%s\n' 'FROM alpine' 'RUN apk add -q --no-cache gcc musl-dev linux-headers' 'COPY *.c /' \
        'RUN gcc -O2 -o early early.c && gcc -O2 -o twice twice.c' >"$WORK/early/Dockerfile"
    docker build -q -t early "$WORK/early" >/dev/null 2>&1
    same "what is written is visible at once even if others were reading the file at that moment" \
        "$(docker run --rm -v "$dir:/w" early sh -c 'for i in 1 2 3 4; do /early /w/early$i 5 & done; wait' | uniq -c | xargs)" "4 old 0"
    same "and if one page is written in two ways at once" "$(docker run --rm -v "$dir:/w" early /twice /w/twice 4)" "old 0, old times 0"

    # Long writes go to the Mac past the memory of Linux, and their incomplete end in the usual way.
    docker run --rm -v "$dir:/w" -v /v alpine sh -c '
        head -c 50000001 /dev/urandom >/v/a; cp /v/a /w/long; cat /v/a >>/w/long; head -c 7000000 /v/a | dd of=/w/long bs=1M seek=9 conv=notrunc 2>/dev/null
        cat /v/a /v/a >/v/b; head -c 7000000 /v/a | dd of=/v/b bs=1M seek=9 conv=notrunc 2>/dev/null
        sha256sum </v/b; sha256sum </w/long' >"$WORK/long"
    same "long writes: the same in a volume, in a folder and on the Mac" "$(shasum -a 256 <long | cat - "$WORK/long" | sort | uniq -c | awk '{ print $1 }')" 3
    rm long grown early? twice

    # What did not fit on the disk of the Mac must not stay visible in the container either. The writes have an end, or without
    # the small volume they would fill the real disk.
    mkdir "$HOMES/full"
    hdiutil create -quiet -type SPARSE -fs APFS -size 40m "$WORK/full.sparseimage"
    hdiutil attach -quiet -nobrowse -mountpoint "$HOMES/full" "$WORK/full.sparseimage"
    docker run --rm -v "$HOMES/full:/w" alpine sh -c '
        cd /w; truncate -s 8M holes; exec 3<holes; cat holes >/dev/null; dd if=/dev/zero of=rest bs=1M count=60; dd if=/dev/zero of=last bs=4k count=2000; sync
        dd if=/dev/urandom of=holes bs=64k conv=notrunc; sha256sum <&3' >"$WORK/full" 2>&1
    same "the disk of the Mac is full: the container sees what the Mac has" \
        "$(grep -c 'No space left' "$WORK/full") $(tail -1 "$WORK/full")" "3 $(shasum -a 256 <"$HOMES/full/holes")"
    hdiutil detach -quiet "$HOMES/full" || hdiutil detach -quiet -force "$HOMES/full"

    docker run --rm -v "$dir:/w" alpine sh -c 'cd /w; ln -s a.txt l; mv u.txt v.txt; chmod 755 v.txt'
    same "links, permissions, renaming" "$(readlink l) $(stat -f %Lp v.txt)" "a.txt 755"

    docker run --rm -v "$dir:/w" alpine sh -c 'echo x > /w/new; chmod +x /w/a.txt'
    same "permissions on the Mac are the usual ones" "$(stat -f %Lp new) $(stat -f %Lp a.txt)" "644 755"

    # Before mkdir Linux does not ask the Mac whether the name is taken. The refusal must stay the same as in Linux itself: mkdir -p looks at it.
    mkdir -p mk/root/have mk/user/have mk/only/have
    touch mk/root/file mk/user/file mk/only/file
    chmod 555 mk/user
    docker run --rm -v mk:/p alpine sh -c 'cd /p; mkdir -p root/have user/have only/have; touch root/file user/file only/file; chown -R 1000 user; chmod 555 user'
    refusals "$dir/mk" >"$WORK/mac"
    refusals mk >"$WORK/linux"
    same "mkdir refuses in the same way as in Linux itself" "$(cat "$WORK/mac")" "$(cat "$WORK/linux")"
    same "and there are as many refusals as there should be" "$(grep -c 'File exists' "$WORK/mac") $(grep -c 'Read-only\|denied' "$WORK/mac")" "7 5"
    chmod 755 mk/user
    docker volume rm mk >/dev/null

    echo 1 >one
    docker run --rm -v "$dir:/w" alpine sh -c '
        cd /w; cat one >/dev/null; mv one two; chmod 600 two; ln two three; chmod 750 three; stat -c %a two three
        mv two four; [ -e two ] || echo gone; stat -c %a four; mkdir d; mv d e; chmod 700 e; echo x >e/f; stat -c %a e
        old=$(stat -c %Z four); sleep 1.1; chmod 640 four; [ $(stat -c %Z four) -gt $old ] && echo newer
        chown 5:6 four; chmod 4711 four; stat -c "%a %u:%g" four' >"$WORK/modes" 2>&1
    same "permissions after renaming and of hard links" \
        "$(tr '\n' ' ' <"$WORK/modes")" \
        "750 750 gone 750 700 newer 4711 5:6 "

    docker run -d --name modes -v "$dir:/w" alpine sleep 99 >/dev/null
    docker exec modes sh -c 'cd /w; echo x >m; mv m n; chmod 600 n'
    chmod 755 n
    sleep .3
    same "chmod on the Mac after chmod in a container" "$(docker exec modes stat -c %a /w/n)" 755

    mv n o
    sleep .3
    same "renaming on the Mac after renaming in a container" \
        "$(docker exec modes sh -c 'cat /w/o; cat /w/n 2>/dev/null || echo gone' | tr '\n' ' ')" \
        "x gone "

    # A link had three names, one was replaced and one deleted. macOS no longer finds such a link by its number.
    same "a link with one name left out of three" "$(docker exec -w /w modes sh -c 'for i in $(seq 9); do
        ln -s there l1; ln l1 l2; ln l1 l3; touch x; mv x l1; rm l2; touch -h l3 && ln l3 l4 && readlink l4; rm l1 l3 l4; done' 2>&1 | uniq -c | tr -s ' \n' ' ')" " 9 there "

    mkdir dated
    touch dated/a
    touch -t 202001010000 dated
    docker exec modes ls /w/dated >/dev/null
    touch dated/b
    touch -t 202001010000 dated
    sleep .3
    same "a new file in a folder whose modification time was set back" "$(docker exec modes ls /w/dated | tr '\n' ' ')" "a b "

    docker rm -f modes >/dev/null
    mkdir pg
    docker run -d --name pg -e POSTGRES_PASSWORD=x -v "$dir/pg:/var/lib/postgresql/data" postgres:17-alpine >/dev/null
    docker exec -d pg sh -c 'while :; do find /var/lib/postgresql/data -type f | xargs stat; done >/dev/null 2>&1'
    wait_for docker exec pg pg_isready -h 127.0.0.1
    docker exec -u postgres pg sh -c 'pgbench -i -q -s 5 && pgbench -c 8 -T 8' >"$WORK/pgbench" 2>&1
    same "Postgres on a Mac folder while root reads the files" \
        "$(grep -c 'failed transactions: 0' "$WORK/pgbench") $(docker logs pg 2>&1 | grep -cE 'Permission|PANIC')" \
        "1 0"
    echo "     $(grep '^tps' "$WORK/pgbench")"

    echo 'console.log("run"); setInterval(() => {}, 1e6)' >src/s.js
    docker run -d --init --name node -v "$dir:/w" node:22-alpine node --watch /w/src/s.js >/dev/null
    sleep 2
    echo 'console.log("run 2"); setInterval(() => {}, 1e6)' >src/s.js
    sleep 2
    same "an edit on the Mac restarts node --watch" "$(docker logs node 2>&1 | grep -c '^run 2')" 1
}
