disk_group() {
    docker run --rm --privileged -v data:/d -v /sys:/sys alpine sh -c '
        cd /d; for i in $(seq 60); do head -c $((i * i * 5000)) /dev/urandom >$i; done; md5sum $(seq 60) >all
        for round in 1 2 3; do
            for i in $(seq $round 3 60); do rm $i; head -c $((i * 90000)) /dev/urandom >$i; done; md5sum $(seq 60) >all
            sync; fstrim /d; echo 3 >/proc/sys/vm/drop_caches
            for size in 0 65536; do
                echo $size >/sys/module/virtio_blk/parameters/window_read
                seq 60 | xargs -P 8 -n 8 cat >/dev/null; md5sum -c all | grep -vc OK$; echo 3 >/proc/sys/vm/drop_caches
            done
        done' >"$WORK/sums" 2>&1
    same "files are intact after deletions and freeing of space" "$(tr '\n' ' ' <"$WORK/sums")" "0 0 0 0 0 0 "

    docker run --rm -v data:/d alpine sh -c '
        cd /d; rm -f *; head -c 104857600 /dev/urandom >source; md5sum <source >sum
        for size in 4k 20k 64k 100k 1M 4M; do dd if=source of=$size bs=$size oflag=direct 2>/dev/null & done
        while :; do echo x >>log; sync log; done & log=$!
        wait %1 %2 %3 %4 %5 %6; kill $log
        for size in 4M 1M 100k 64k 20k 4k; do for file in 4k 20k 64k 100k 1M 4M; do
            dd if=$file bs=$size iflag=direct 2>/dev/null | md5sum | cmp -s - sum && echo intact || echo BROKEN
        done & done; wait' >"$WORK/direct" 2>&1
    same "writes and reads past the cache in chunks from 4 KB to 4 MB" "$(sort "$WORK/direct" | uniq -c | tr -s ' ')" " 36 intact"

    # Growing the disk, the setting disk_gb. How many GB ext4 has by its own description, and how many the file has.
    local image=$GECKON_HOME/disk.img log=$GECKON_HOME/geckon.log before size=200 when far
    sizes() { echo "$(($(od -An -tu4 -j1028 -N4 "$image") >> 18)) $(($(stat -f %z "$image") >> 30))"; }

    ask() {
        geckon stop >/dev/null
        echo "disk_gb=$1" >"$GECKON_HOME/config"
        rm -f "$log" "$GECKON_HOME/pids"
    }

    whole() {
        docker run --rm -v data:/d alpine sh -c 'cd /d; md5sum -c many | grep -vc OK$; cat /sys/fs/ext4/vda/errors_count' | xargs
    }

    docker run --rm -v data:/d alpine \
        sh -c 'cd /d; rm -f *; for i in $(seq 300); do head -c $((i * 3000)) /dev/urandom >$i; done; md5sum $(seq 300) >many; sync'
    ask 63
    same "a disk size out of range is named" \
        "$(geckon start 2>&1 | grep -c 'disk_gb=63 is wrong: a number from 64 to 2048') $(sizes)" \
        "1 64 64"

    cp -c "$image" "$WORK/before.img"

    # The disk file was not copied to the end, or a newer version was using it and was interrupted (see src/disk.rs).
    # The old time of writing means that nobody wrote to the file, although the setting asks to enlarge it.
    length() { python3 -c 'import os, sys; os.truncate(sys.argv[1], int(sys.argv[2]))' "$image" "$1"; }
    ask $size
    length $(((64 << 30) + 4096))
    before=$(stat -f '%z %Fm' "$image")
    same "the disk is not a whole number of GB: geckon says so, Linux is not started, the file is untouched" \
        "$(geckon start 2>&1 | grep -q 'is incomplete, Linux is not started'; echo $?) $(stat -f '%z %Fm' "$image")" \
        "0 $before"

    length $((64 << 30))
    ask $size
    before=$(du -m "$image" | cut -f1)
    geckon start >/dev/null
    same "the disk has grown, files are intact, on the Mac it takes hardly any more space" \
        "$(sizes) $(whole) $(($(du -m "$image" | cut -f1) - before < 100))" \
        "200 200 0 0 1"

    # The file far takes all of the old space, so the next ones land where there was no disk before.
    far=$(
        docker run --rm --privileged -v data:/d alpine \
            sh -c 'cd /d; fallocate -l 130G far; head -c 300000000 /dev/urandom >new; md5sum <new; sync
        echo 3 >/proc/sys/vm/drop_caches; md5sum <new; rm far new; df -k . | awk "NR == 2 { print (\$2 > 190 * 1024 * 1024) }"' |
            uniq -c | awk '{ print $1 }' | xargs
    )
    same "the new space can be used" "$far" "2 1"

    ask 100
    same "asked for less than before: it says so, the disk is left alone" "$(
        geckon start | grep -c 'the disk still has 200 GB'
    ) $(
        geckon status | grep -c 'the disk still has 200 GB'
    ) $(sizes) $(whole)" "1 1 200 200 0 0"

    # The power goes off when only the file has grown, in the middle of growing and right after. Copies are checked too.
    for when in file 0 .02 .05 .1 .3; do
        size=$((size + 300))
        ask $size
        geckon start >/dev/null 2>&1 &
        until [ "$(cat "$GECKON_HOME/pids" 2>/dev/null | wc -w)" -eq 2 ] && [ "$(stat -f %z "$image")" -eq $((size << 30)) ]; do
            :
        done
        [ $when = file ] || {
            until grep -q 'making the disk larger' "$log" 2>/dev/null; do
                :
            done
            sleep $when
        }
        kill -9 "$(pid 2)"
        wait $!
        cp -c "$image" "$WORK/cut-$when.img"
        echo "     cut $when: $(sizes)"

        geckon start >/dev/null
        same "cut off while growing to $size GB ($when): the next start finishes it" "$(sizes) $(whole)" "$size $size 0 0"
    done

    # A growth goes into the journal of ext4 as one record, so a cut finds the disk either old or grown. To get only a part of
    # it there, we grow a copy in a container and hurry the journal. What the Mac has halfway would survive a power cut too.
    cp -c "$WORK/before.img" "$WORK/grow.img"
    image=$WORK/grow.img length $((1000 << 30))
    docker run --rm --privileged --pid=host -v "$WORK:/w" alpine \
        sh -c 'mount -o loop /w/grow.img /mnt; >/mnt/x; while sync; do :; done & sync=$!
        chroot /proc/1/root socat -u FD:3,ioctl-bin=0x40086610:x0000a00f00000000 STDOUT 3</mnt/x &
        while kill -0 $! && [ "$(stat -f -c %b /mnt)" -lt 50000000 ]; do :; done; sync; echo; wait $!; kill $sync' | {
        read -r _
        cp -c "$WORK/grow.img" "$WORK/cut-journal.img"
    }
    ask 1000
    rm "$image" "$WORK/grow.img"
    cp -c "$WORK/cut-journal.img" "$image"
    echo "     cut in the middle of the journal: $(sizes)"
    geckon start >/dev/null
    same "cut with a part of a growth in the ext4 journal: the next start finishes it" "$(sizes) $(whole) $(
        docker run --rm --privileged alpine dmesg | awk '/resizing filesystem from/ { print ($(NF - 3) > 50000000) }'
    )" "1000 1000 0 0 1"
    same "copies of the disk after the cuts have no errors" "$(docker run --rm -v "$WORK:/w" alpine sh -c 'apk add -q e2fsprogs
        for i in /w/cut-*; do e2fsck -fp $i >/dev/null 2>&1; e2fsck -fn $i >/dev/null 2>&1; echo $?; done' | sort | uniq -c | xargs)" "7 0"

    # The Mac has run out of space. The Mac here is a small volume with the disk of Linux and the log, full to the brim.
    geckon stop >/dev/null
    mkdir "$HOMES/small"
    use small
    image=$GECKON_HOME/disk.img log=$GECKON_HOME/geckon.log
    hdiutil create -quiet -type SPARSE -fs APFS -size $(($(du -m "$WORK/before.img" | cut -f1) + 1700))m "$WORK/small.sparseimage"
    hdiutil attach -quiet -nobrowse -mountpoint "$GECKON_HOME" "$WORK/small.sparseimage"
    python3 - "$WORK/before.img" "$image" <<'P'
# cp takes minutes to carry a sparse file to another volume.
import os, sys
old, new = os.open(sys.argv[1], os.O_RDONLY), os.open(sys.argv[2], os.O_RDWR | os.O_CREAT)
size, at, step = os.fstat(old).st_size, 0, 1 << 18
os.ftruncate(new, size)
while at < size:
    try: at = os.lseek(old, at, os.SEEK_DATA) // step * step
    except OSError: break
    at += os.pwrite(new, os.pread(old, step, at), at)
P

    # Through one open file: if the volume is not there or goes away, the real disk of this Mac must not be filled instead.
    fill() {
        python3 - "$GECKON_HOME/rest" "$HOMES" <<'P'
import os, sys
file = os.open(sys.argv[1], os.O_WRONLY | os.O_CREAT)
assert os.fstat(file).st_dev != os.stat(sys.argv[2]).st_dev, "the small volume is not there"
for step in 1 << 20, 1 << 12:
    try:
        while True: os.write(file, bytes(step))
    except OSError: pass
P
    }

    unfill() { rm "$GECKON_HOME/rest"; }

    # In the middle of growing: the volume is filled while the VM is stopped.
    ask 2048
    geckon start >"$WORK/said" 2>&1 &
    while kill -0 $! && ! { [ "$(cat "$GECKON_HOME/pids" | wc -w)" -eq 2 ] && [ "$(stat -f %z "$image")" -eq $((2048 << 30)) ]; }; do
        :
    done 2>/dev/null
    kill -STOP "$(pid 2)"
    fill
    kill -CONT "$(pid 2)"
    when=$SECONDS
    wait $!
    same "the Mac runs out of space while the disk grows: geckon says so at once and tells why" \
        "$? $(grep -c 'this Mac has run out of disk space' "$WORK/said") $((SECONDS - when < 15))" "1 1 1"

    before=$(pid 2)
    unfill
    geckon start >/dev/null
    same "space was freed: the same virtual machine goes on, the disk has grown to the end, the files are intact" \
        "$(($(pid 2) == before)) $(sizes) $(whole)" "1 2048 2048 0 0"

    # And with a running one: whatever containers write waits for some space, and the rest works.
    geckon stop >/dev/null
    echo 1 >"$WORK/pressure" # this Mac has enough memory, whatever it thinks itself: see late below and src/pressure.rs
    export GECKON_PRESSURE=$WORK/pressure
    geckon start >/dev/null # a start without growing
    # The site is on the same processor as the program that writes, so in the end both use a queue full of waiting writes.
    docker run -d --name live --cpuset-cpus 0 -v data:/d --tmpfs /usr/share/nginx/html -p 28612:80 nginx:alpine >/dev/null
    docker exec live sh -c 'echo hello >/usr/share/nginx/html/index.html'
    docker exec live sh -c 'head -c 3000000 /dev/urandom >/d/sure; sync /d/sure; md5sum </d/sure' >"$WORK/sure"
    wait_for answers http://127.0.0.1:28612 # while it starts it writes too, so it has to be ready before the Mac is full
    # What seq in a container gives: seq of the Mac writes big numbers its own way.
    sum() { echo "$(jot $(($2 - $1 + 1)) "$1" | md5 -q) - done"; }

    # What the program in the container does ($1), what works while it waits, and what it says in the end. Soon after a start
    # Linux gives back the files it has cached. If it did so now too, nginx would have to read its own code again and wait.
    # For a Mac that is short of memory it does exactly that, since there memory matters more.
    late() {
        fill
        { docker exec live sh -c "$1" && echo done; } >"$WORK/late" 2>&1 &
        sleep 15
        echo "$(grep -c . "$WORK/late") $(geckon status | tee "$WORK/state" | grep -c 'this Mac has run out of disk space') $(
            curl -s -m 5 --unix-socket "$GECKON_HOME/docker.sock" http://docker/_ping
        ) $(curl -s -m 5 http://127.0.0.1:28612) $(awk '/^CPU/ { print ($2 + 0 < 100) }' "$WORK/state")"
        unfill
        wait $!
        xargs <"$WORK/late"
    }

    same "the Mac runs out of space: a program that writes waits, status tells why, Docker and sites answer, the processor is free" \
        "$(late 'seq 10000000 >/d/more && sync /d/more && md5sum </d/more')" "0 1 OK hello 1
$(sum 1 10000000)"
    # The blocks belong to a copy too, as with a snapshot of Time Machine: here only a flush finds out that there is no room.
    cp -c "$image" "$GECKON_HOME/copy"
    same "and so does one that changes a file in its place, if a copy of the disk has the same blocks" \
        "$(late 'seq 10000001 19999999 | dd of=/d/more conv=notrunc,fsync bs=1M 2>/dev/null && md5sum </d/more')" "0 1 OK hello 1
$(sum 10000001 19999999)"
    rm "$GECKON_HOME/copy"
    same "nothing is left of it: the disk of Linux has no errors, the log has a line for the beginning and one for the end" \
        "$(whole) $(grep -c 'geckon: this Mac is full' "$log") $(grep -c 'geckon: there is space again' "$log")" "0 0 2 2"

    # Whoever does not free any space can still turn geckon off, and what fsync confirmed must stay.
    fill
    docker exec live sh -c 'seq 10000000 >/d/lost; sync' >/dev/null 2>&1 &
    sleep 3
    when=$SECONDS
    geckon stop >"$WORK/said" 2>&1
    same "geckon stop on a full Mac says what to do and does not wait for ever" \
        "$(grep -c 'free at least' "$WORK/said") $((SECONDS - when < 35))" "1 1"
    echo "     stop: $((SECONDS - when)) s"
    unfill
    geckon start >/dev/null
    same "what fsync confirmed is intact" \
        "$(docker run --rm -v data:/d alpine sh -c 'md5sum </d/sure; md5sum </d/more' | xargs) $(whole)" \
        "$(xargs <"$WORK/sure") $(sum 10000001 19999999 | cut -d' ' -f1) - 0 0"

    geckon stop >/dev/null
    hdiutil detach -quiet "$GECKON_HOME" || hdiutil detach -quiet -force "$GECKON_HOME"
    use disk
}
