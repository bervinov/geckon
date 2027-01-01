#!/bin/sh
# Inside an alpine container: the switch of programs (geckon-update switch) is cut off before each
# of its steps, and the next start must end it as if there was no break. The folder /scripts is
# /etc of Linux itself, these scripts are there. Prints a line per check: its name and "right".
u=/mnt/var/lib/geckon-update

fill() { # $1: where to, $2: the version
    mkdir -p $1/bin $1/sbin $1/lib/apk/db $1/lib/modules $1/usr/bin $1/usr/share/doc-$2 $1/usr/local/bin $1/etc/ssl $1/var/lib
    for file in bin/busybox sbin/apk lib/libc.so usr/bin/dockerd usr/share/doc-$2/text etc/release etc/ssl/ca var/lib/geckon-packages; do
        echo "$2 $file" >$1/$file
    done
    ln -s /bin/busybox $1/bin/sh
    ln -s "../$2" $1/etc/link
    printf 'P:musl\nV:1\n\nP:docker-engine\nV:%s-r3\n' $2 >$1/lib/apk/db/installed
    printf 'F:%s\n' "" "bin
R:busybox" "sbin
R:apk" "lib
R:libc.so" usr "usr/bin
R:dockerd" usr/share "usr/share/doc-$2
R:text" usr/local usr/local/bin >>$1/lib/apk/db/installed
    for file in passwd group shadow; do
        echo "root:$2" >$1/etc/$file
    done
}

make() {
    rm -rf /mnt
    fill /mnt 1.0.0
    fill $u/next 2.0.0
    mkdir -p $u/old/var/lib
    : >$u/go

    # Not ours: folders Docker made among the programs, a program of the user, settings in /etc and a user for userns-remap.
    mkdir -p /mnt/usr/share/shop/data "/mnt/usr/local/my café" /mnt/lib/site /mnt/etc/letsencrypt /mnt/srv
    for file in usr/share/shop/data/file "usr/local/my café/file" usr/local/bin/tool lib/site/file etc/letsencrypt/key srv/file; do
        echo data >"/mnt/$file"
    done

    # New packages have taken the names taken, same and link, and they no longer have the folder doc-1.0.0.
    mkdir -p /mnt/usr/share/taken/data /mnt/usr/share/doc-1.0.0/notes $u/next/usr/share/taken
    for file in usr/share/taken/data/file usr/local/bin/same usr/share/doc-1.0.0/notes/file; do
        echo mine >/mnt/$file
    done
    chmod 700 /mnt/usr/share/taken
    chmod 750 /mnt/usr/share/doc-1.0.0
    ln -s mine /mnt/usr/local/bin/link
    echo "2.0.0 its own" | tee $u/next/usr/share/taken/text $u/next/usr/local/bin/link >$u/next/usr/local/bin/same
    printf 'F:usr/share/taken\nR:text\nF:usr/local/bin\nR:same\nR:link\n' >>$u/next/lib/apk/db/installed
    echo dockremap:x >>/mnt/etc/passwd
}

tree() { # all but $u itself, and of it only what state the work is in
    (
        cd /mnt && find . -path ./var/lib/geckon-update -prune \
            -o -type d -print \
            -o -type l -print -exec readlink {} \; \
            -o -type f -exec md5sum {} \; | sort
        cd $u && ls -d go trial 2>/dev/null
    )
}

run() { # a break before step $1, counting mv, cp, rm, mkdir and sync; 0 means no break
    echo 0 >/count
    echo $1 >/stop
    PATH=/steps:$PATH setsid sh /scripts/geckon-update switch >/said 2>&1
}

mkdir /steps
cat >/steps/mv <<'S'
#!/bin/busybox sh
n=$(($(busybox cat /count) + 1)); echo $n >/count
[ $n != "$(busybox cat /stop)" ] || kill -9 0
exec /bin/busybox "${0##*/}" "$@"
S
chmod +x /steps/mv
for name in cp rm mkdir sync; do
    ln -s mv /steps/$name
done

same() {
    [ "$2" = "$3" ] && echo "$1: right" || {
        echo "$1: WRONG"
        echo "$2" >/a
        echo "$3" >/b
        diff /b /a | head -5
    }
}

make
run 0
run 0 # a second time in a row: the first one has copied apk
make
run 0
after=$(tree) steps=$(cat /count)
same "the new programs are in place, what is not ours is intact" "$(
    cd /mnt
    cat bin/busybox usr/bin/dockerd usr/share/doc-2.0.0/text etc/release var/lib/geckon-packages etc/passwd \
        usr/share/shop/data/file "usr/local/my café/file" usr/local/bin/tool lib/site/file etc/letsencrypt/key srv/file | xargs
    ls usr/share | xargs
    ls $u/old/bin | xargs
    ls $u | grep -x trial
)" "2.0.0 bin/busybox 2.0.0 usr/bin/dockerd 2.0.0 usr/share/doc-2.0.0/text 2.0.0 etc/release 2.0.0 var/lib/geckon-packages root:2.0.0 dockremap:x data data data data data data
doc-1.0.0 doc-2.0.0 shop taken
busybox sh
trial"

mine() {
    cat /mnt/usr/share/taken/data/file /mnt/usr/local/bin/same /mnt/usr/share/doc-1.0.0/notes/file \
        $u/kept/1.0.0/usr/local/bin/same 2>/dev/null | xargs
    for link in /mnt $u/kept/1.0.0; do
        readlink $link/usr/local/bin/link
    done
    stat -c %a /mnt/usr/share/taken
    cd $u/kept && find . ! -type d | sort
}

same "a new package took the name, or its folder is gone: what is not ours is not deleted" \
    "$(mine | xargs)" \
    "mine 2.0.0 its own mine mine mine 700 ./1.0.0/usr/local/bin/link ./1.0.0/usr/local/bin/same"

# With the file trial the switch is done, and the next start would already bring the old programs back.
for at in $(seq 1 $steps); do
    make
    run $at
    [ -e $u/trial ] || run 0
    [ "$(tree)" = "$after" ] || echo "a break before step $at of $steps"
done >/bad
[ "$steps" -gt 9 ] || echo "$steps steps, there must be more" >>/bad
same "a break before every step" "$(cat /bad)" ""

back() {
    make
    run 0
    mkdir -p /mnt/usr/share/later
    echo later >/mnt/usr/share/later/file
    echo "dockerd: panic" >$u/why
}

back
run 0
before=$(tree) steps=$(cat /count)
same "going back: the old programs, what is not ours is intact, the reason is named" "$(
    cd /mnt
    cat bin/busybox usr/bin/dockerd usr/share/doc-1.0.0/text var/lib/geckon-packages usr/share/shop/data/file \
        usr/share/later/file "usr/local/my café/file" usr/local/bin/tool lib/site/file | xargs
    ls usr/share | xargs
    ls $u | grep -xE 'go|trial'
    grep -c '2.0.0.*dockerd: panic.*1.0.0' /said
)" "1.0.0 bin/busybox 1.0.0 usr/bin/dockerd 1.0.0 usr/share/doc-1.0.0/text 1.0.0 var/lib/geckon-packages data later data data data
doc-1.0.0 later shop taken
1"
same "going back: what is not ours has its names again" \
    "$(mine | xargs) $(stat -c %a /mnt/usr/share/doc-1.0.0)" \
    "mine mine mine mine 700 750"

for at in $(seq 1 $steps); do
    back
    run $at
    run 0
    [ "$(tree)" = "$before" ] || echo "a break before step $at of $steps"
done >/bad
[ "$steps" -gt 9 ] || echo "$steps steps, there must be more" >>/bad
same "a break of going back before every step" "$(cat /bad)" ""

# The check of a new Docker (geckon-update check): the docker command is a fake, the disk has container c1 and volume v1.
mkdir -p /fake /srv/docker/containers/c1 /srv/docker/volumes/v1
ln -s $u /var/lib/geckon-update
cat >/fake/docker <<'S'
#!/bin/sh
case " $BAD " in *" $1 "*) eval "$DOES; exit" ;; esac
case $1 in ps) echo c1 ;; volume) echo v1 ;; info) echo 3 ;; import) cat >/dev/null ;; run) echo works ;; esac
S
chmod +x /fake/docker

exam() { # $1: which commands of the new Docker are broken, $2: what they do instead, $3: what was done before the swap
    make
    eval "$3"
    run 0
    printf "${KNOWN-3 /srv/docker\nc1\ngone\nv1\n}" >$u/known
    rm /said # the previous check writes a bit more 5 seconds later, not to this file
    BAD=$1 DOES=$2 PATH=/fake:$PATH sh /scripts/geckon-update check >/said 2>&1
    code=$?

    # it cleans up later
    i=0
    while [ $code = 0 ] && [ -e $u/old ] && [ $i -lt 30 ]; do
        sleep .1
        i=$((i + 1))
    done
    echo $code $(ls $u | grep -xE 'trial|old')
}

same "the check passes a Docker that works, the old one is deleted" "$(exam)" 0
same "the check does not pass a Docker that does not see something" "$(
    exam 'ps volume' :
    exam ps :
    exam ps 'echo c1; exit 1'
    exam volume :
    exam volume 'echo v1; exit 1'
    exam info 'echo 0'
    exam run 'echo no runc'
    KNOWN= exam
)" "$(yes '1 old trial' | head -8)"

exam run "printf '%0300d no space left on device\n' 0; echo; echo \"Run 'docker run --help' for more information\"" >/dev/null
same "a long reason: its end is shown" "$(grep -c 'no space left on device$' $u/why)" 1

make
sed -i s/V:2.0.0/V:1.0.0/ $u/next/lib/apk/db/installed
run 0
run 0
same "the version of Docker is the same: it says that the build is new" \
    "$(grep -c 'Docker 1.0.0 (new build) did not work .*so Docker 1.0.0 is back\.' /said)" \
    1

for how in ': >' 'rm ' 'sed -i 5q '; do
    exam '' '' "$how /mnt/lib/apk/db/installed" >/dev/null
    cat $u/kept/old-*/usr/share/shop/data/file
done >/kept 2>/dev/null
same "the list of packages is empty, gone or cut: what is not ours is not deleted" "$(xargs </kept)" "data data data"

exam '' '' 'mkdir "/mnt/usr/share/two
lines"; echo mine >"/mnt/usr/share/two
lines/file"' >/dev/null
same "a name with a line break: what is not ours is not deleted, and geckon says where it is" \
    "$(cat $u/kept/old-*/usr/share/two*/file) $(grep -c 'is updated.*/var/lib/geckon-update/kept' /said)" \
    "mine 1"

make
rm -rf $u/next
run 0
same "the download was deleted by hand: the old programs are in place" \
    "$(cat /mnt/bin/busybox /mnt/lib/libc.so /mnt/usr/bin/dockerd | xargs) $(ls $u | grep -cxE 'go|trial')" \
    "1.0.0 bin/busybox 1.0.0 lib/libc.so 1.0.0 usr/bin/dockerd 0"
