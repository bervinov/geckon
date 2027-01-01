# A company network: the only way out is a proxy at 127.0.0.1 of this Mac that replaces the certificates of sites.
proxy_group() {
    mkdir "$WORK/office"
    log=$WORK/office/log
    : >"$log"
    /usr/bin/openssl req -x509 -newkey rsa:2048 -nodes -keyout "$WORK/office/ca.key" -subj /CN=Office -days 30 \
        -out "$WORK/office/ca.pem" 2>/dev/null
    node "$TESTS/proxy.js" 8397 "$WORK/office" 2>"$WORK/office/errors" &
    office=$!
    wait_for listens 8397
    seen() { grep -q "$1" "$log" && echo through the proxy || echo past it; }
    pulls() { docker pull -q "$1" 2>&1 | grep -oE "unknown authority|$1|refused|EOF|reset" | tail -1; }

    # Only the proxy has the site wiki.example, nobody else knows even its name.
    page() {
        docker run --rm "${@:2}" alpine wget -qO- -T 20 "$1://wiki.example/" 2>&1 | grep -oE '^wiki$|certificate verify failed' | head -1
    }

    geckon stop >/dev/null
    export GECKON_PROXY=http://127.0.0.1:8397 GECKON_CERTIFICATES=off
    geckon start >/dev/null
    same "a container goes through the proxy and does not know it" \
        "$(page http) $(seen '^GET http://wiki.example/$')" \
        "wiki through the proxy"
    same "  over https too, but the certificate of the site is the wrong one" \
        "$(page https) $(seen '^CONNECT wiki.example:443$')" \
        "certificate verify failed through the proxy"
    same "  you can give the certificate of the company to a container yourself" \
        "$(page https -v "$WORK/office/ca.pem:/etc/ssl/certs/ca-certificates.crt:ro")" \
        wiki
    same "only the proxy knows the name: on other ports it is refused at once" \
        "$(time_of docker run --rm alpine nc -w 20 wiki.example 5432)" fast
    same "  and this does not affect local names" "$(
        docker run --rm alpine sh -c 'for name in nobody.local none.internal nothing; do nslookup $name; done' 2>&1 |
            awk '/198\.51\.100/ { given++ } /an.t find/ { none++ } END { print given + 0, (none >= 3) }'
    )" "0 1"
    same "the authority of the company is unknown: no image can be downloaded" \
        "$(pulls busybox:1.37) $(seen '^CONNECT registry-1.docker.io:443$')" \
        "unknown authority through the proxy"

    geckon stop >/dev/null
    export GECKON_CERTIFICATES=$WORK/office/ca.pem
    geckon start >/dev/null
    : >"$log"
    same "Docker trusts the authority of the company: an image is downloaded" \
        "$(pulls busybox:1.37) $(seen '^CONNECT registry-1.docker.io:443$')" \
        "busybox:1.37 through the proxy"
    same "  and so do the tools of geckon debug" "$(
        docker run --rm --privileged --pid=host alpine nsenter -t 1 -m tail -n 3 /var/lib/geckon-debug/etc/ssl/certs/ca-certificates.crt
    )" "$(tail -n 3 "$WORK/office/ca.pem")"
    same "  and docker build" "$(
        printf 'FROM busybox:1.36\nRUN wget -qO /x http://wiki.example/\nCMD cat /x\n' | docker build -q -t office - >/dev/null 2>&1
        docker run --rm office
    )" wiki
    same "  the log says how many certificates were given" \
        "$(grep -c 'trusts the certificates of the organization: 1' "$GECKON_HOME/geckon.log")" \
        1

    # A proxy in a container of geckon: it reaches the real server through the common network, not through itself.
    geckon stop >/dev/null
    export GECKON_PROXY=http://127.0.0.1:8396
    geckon start >/dev/null
    docker run -d --name inner -p 8396:8396 alpine sh -c ': >/came; nc -lk -p 8396 -e sh -c "head -1 >>/came"' >/dev/null
    wait_for listens 8396
    printf 'GET / HTTP/1.1\r\nHost: far.example\r\n\r\n' | docker run --rm -i alpine nc -w 3 203.0.113.7 80 >/dev/null 2>&1 # nobody there
    same "a proxy in a container is not a proxy for itself" "$(
        docker exec inner cat /came | wc -l | tr -d ' '
    ) $(
        grep -c 'proxy 127.0.0.1:8396: it runs in a container itself' "$GECKON_HOME/geckon.log"
    )" "0 1"

    docker rm -f inner >/dev/null
    geckon stop >/dev/null
    export GECKON_PROXY=http://127.0.0.1:8397
    rm "$GECKON_HOME/disk.img"
    : >"$log"
    geckon start >/dev/null
    same "the first download" \
        "$(docker info -f '{{.OSType}}') $(seen '^CONNECT [a-z.-]*alpinelinux.org:443$')" \
        "linux through the proxy"
    same "  and geckon update: it knows the certificates of the company too" \
        "$(geckon update 2>&1 | grep -c 'Docker .* is the latest one')" \
        1

    kill $office
    wait $office 2>/dev/null
    pulls alpine >/dev/null
    same "the proxy is gone: the reason is in the log" \
        "$(grep -c 'proxy 127.0.0.1:8397: Connection refused' "$GECKON_HOME/geckon.log")" \
        1

    geckon stop >/dev/null
    export GECKON_PROXY=off GECKON_CERTIFICATES=off
    geckon start >/dev/null
    same "proxy=off: a direct connection, and the certificates of the company are forgotten" "$(pulls alpine) $(
        docker run --rm --privileged --pid=host alpine nsenter -t 1 -m ls /etc/ssl/certs | grep -c geckon
    ) $(
        [ -e "$GECKON_HOME/initrd" ] && echo extra
    )" "alpine 0 "
}
