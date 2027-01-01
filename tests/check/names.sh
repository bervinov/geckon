names_group() {
    cat >"$WORK/names.yml" <<YML
x-node: &node {image: "node:22-alpine", init: true, volumes: ["$TESTS:/t:ro"]}
services:
  web: {<<: *node, command: node /t/names.js server web 3000, expose: [3000, 9229]}
  Api_v2: {<<: *node, command: node /t/names.js server api 8000, expose: [8000], networks: [inner]}
  odd: {<<: *node, command: node /t/names.js server odd 7001, expose: [7000, 7001], labels: {geckon.port: 7001}}
  silent: {image: "nginx:alpine", labels: {geckon.port: 81}}
  cache: {image: "redis:7-alpine"}
networks: {inner: {internal: true}}
YML
    site() { curl -s -m 10 "http://$1.localhost:82/$2" "${@:3}"; }
    who() { site "$1" "" -D - -o /dev/null | sed -n 's/^X-Got: \([a-z]*\).*/\1/p'; }
    status() { site "$1" "" -o /dev/null -w '%{http_code}' "${@:2}"; }
    docker run -d --name one nginx:alpine >/dev/null
    wait_for eval '[ "$(status one)" = 200 ]'
    same "a container without -p" "$(status one)" 200

    docker compose -p shop -f "$WORK/names.yml" up -d >/dev/null 2>&1
    wait_for eval '[ "$(who odd.shop)" = odd ]'
    same "a service, a project, a port from a label, a network without internet" \
        "$(for n in web.shop shop odd.shop API-v2.shop api_V2.shop a.web.shop; do who $n; done | tr '\n' ' ')" \
        "web web odd api api web "
    same "addresses in status" \
        "$(geckon status | grep '^site ' | tr -s ' ' | cut -d' ' -f2 | tr '\n' ' ')" \
        "$(
            for n in api-v2.shop odd.shop one shop silent.shop web.shop; do
                echo "http://$n.localhost:82"
            done | tr '\n' ' '
        )"

    # While somebody on the Mac closes unix sockets, macOS may drop the data of a connection on its way to the VM process.
    python3 -c 'while True: a, b = __import__("socket").socketpair(); a.close(); b.close()' &
    local noise=$!
    local seen
    seen=$(node "$TESTS/names.js" client 82 web=web.shop api=api-v2.shop odd=odd.shop)
    same "data, events, WebSocket and a change of name in one connection" "$seen" match
    [ "$seen" = match ] || docker compose -p shop logs 2>&1 | grep '#' | head -50 # what the servers saw
    kill $noise

    data() { openssl enc -aes-128-ctr -K 0 -iv 0 </dev/zero 2>/dev/null | head -c 200000000; }
    sha() { shasum -a 256 | cut -d' ' -f1; }

    big() {
        data | $1 web.shop 200000000 -T - -X POST -D "$WORK/got" -m 60 | sha >"$WORK/answer"
        tr -d '\r' <"$WORK/got" | sed -n 's/^X-[GS].*: //p' | tr '\n' ' '
    }

    same "200 MB there and 200 MB back" "$(big site)" "web 200000000 $(data | sha) $(cat "$WORK/answer") "
    same "no such address, not a site, the program does not listen" \
        "$(status none) $(status cache.shop) $(status silent.shop)" \
        "404 404 502"
    same "names that are not ours, and not HTTP" \
        "$(status one -H 'Host: evil.com') $(printf 'GET / HTTP/1.0\r\n\r\n' | nc -w 5 127.0.0.1 82 | head -1 | cut -d' ' -f2)" \
        "421 400"

    # A program with the host network listens on 127.0.0.1 only. Docker does not know its port, a label names it.
    local serve='require("http").createServer((q, r) => r.end("host")).listen(8123, "127.0.0.1")'
    docker run -d --name net --network host --label geckon.port=8123 node:22-alpine node -e "$serve" >/dev/null
    wait_for eval '[ "$(site net)" = host ]'
    same "host network" "$(site net) $(geckon status | grep -c 'site.*net.localhost')" "host 1"

    docker rm -f net >/dev/null

    # Addresses of the Mac in the local network and VPN: a neighbor would come from there too.
    same "containers are not visible from outside the Mac" "$(
        for ip in $(ifconfig | sed -n 's/.*inet6* \([^ ]*\) .*/\1/p' | grep -v '^127\|^::1$' | sed 's/%/%25/; /:/s/.*/[&]/'); do
            curl -s -m 5 -o /dev/null -w '%{http_code}\n' -H 'Host: one.localhost' "http://$ip:82"
        done | sort -u
    )" 000

    docker run -d --name owner -p 82:80 nginx:alpine >/dev/null
    wait_for eval '[ "$(status evil)" = 200 ]'
    same "a container needs the port" \
        "$(status web.shop) $(geckon status | grep -c 'do not work: container owner uses port 82')" \
        "200 1"

    docker rm -f owner >/dev/null
    wait_for eval '[ "$(who web.shop)" = web ]'
    same "the port is back" "$(who web.shop)" web

    asleep() { docker ps -q --filter status=paused --filter name=shop- | wc -l | tr -d ' '; }
    for _ in $(seq 40); do
        [ "$(asleep)" = 5 ] && break
        sleep 1
    done
    same "a project without -p falls asleep on its own and wakes up by its name" "$(asleep) $(who web.shop) $(asleep)" "5 web 0"

    https_checks
    docker rm -f one $(docker compose -p shop ps -q) >/dev/null
    sleep .5
    same "without addresses the ports are free" "$(status one) $(safe one "" -o /dev/null -w '%{http_code}')" "000 000"

    secure off >/dev/null
    python3 -m http.server 82 --bind 0.0.0.0 -d "$TESTS" >/dev/null 2>&1 &
    local other=$!
    wait_for listens 82
    docker run -d --name one nginx:alpine >/dev/null
    sleep 1
    same "the port is taken by another program" \
        "$(site one names.js | head -c 2) $(geckon status | grep -c 'do not work.*another program')" \
        "// 1"

    kill $other
    sleep 5
    wait_for eval '[ "$(status one)" = 200 ]'
    same "the port is taken again" "$(status one)" 200

    geckon stop >/dev/null
    unset GECKON_NAMES_PORT
    echo names_port=0 >"$GECKON_HOME/config"
    geckon start >/dev/null
    docker start one >/dev/null
    sleep 1

    # Your own geckon may answer on port 80, but it does not have this container.
    same "names_port=0 turns them off" \
        "$(status one) $(code http://one.localhost | grep -c 200) $(geckon status | grep -c localhost)" \
        "000 0 0"
}

# Continues names_group. We do not touch the keychain: a fake program stands in for security, which changes it.
https_checks() {
    mkdir "$WORK/fake"
    printf '#!/bin/sh\necho "$@" >>"%s"\n' "$WORK/security" >"$WORK/fake/security"
    chmod +x "$WORK/fake/security"
    secure() { PATH="$WORK/fake:$PATH" geckon https "$1"; }
    ca=$GECKON_HOME/https.crt key=$GECKON_HOME/https.key
    safe() { curl -s -m 10 --cacert "$ca" "https://$1.localhost:83/$2" "${@:3}"; }

    met() {
        safe "$1" "" -D - -o /dev/null "${@:2}" | tr -d '\r' |
            sed -n 's/^HTTP[^ ]* //p; s/^X-Got: \([a-z]*\).*/\1/p; s/^X-Proto: //p' | xargs
    }

    same "https is off, the port is free" \
        "$(curl -s -k -m 5 -o /dev/null -w '%{http_code}' https://web.shop.localhost:83)" \
        000

    secure on >"$WORK/out"
    wait_for eval '[ -n "$(met web.shop)" ]'
    same "https on: the container knows that the request came over https" \
        "$(met web.shop), $(met api_V2.shop)" \
        "200 OK web https, 200 OK api https"
    same "  over http it is told nothing" "$(site web.shop "" -D - -o /dev/null | grep -ci x-proto)" 0
    same "  macOS is asked to trust it only for sites" "$(cat "$WORK/security")" "add-trusted-cert -r trustRoot -p ssl $ca"
    same "  only the owner can read the key" "$(stat -f %Lp "$key")" 600
    same "  addresses in status" \
        "$(geckon status | grep '^site ' | tr -s ' ' | cut -d' ' -f2 | head -3 | xargs)" \
        "https://api-v2.shop.localhost:83 https://odd.shop.localhost:83 https://one.localhost:83"

    seen=$(CA=$ca node "$TESTS/names.js" client 83 web=web.shop api=api-v2.shop odd=odd.shop)
    same "https: data, events, WebSocket and a change of name in one connection" "$seen" match
    same "https: 200 MB there and 200 MB back" "$(big safe)" "web 200000000 $(data | sha) $(cat "$WORK/answer") "
    same "https: no such address, not a site, the program does not listen" \
        "$(met none) $(met cache.shop) $(met silent.shop)" \
        "404 Not Found 404 Not Found 502 Bad Gateway"
    same "https: a name that is not ours in the request and in the handshake" "$(
        met one -H 'Host: evil.com'
    ) $(
        met one -H 'Host: web.shop.localhost'
    ) $(
        curl -s -k -m 5 --resolve evil.com:83:127.0.0.1 -o /dev/null -w '%{http_code}' https://evil.com:83
    )" "421 Misdirected Request 421 Misdirected Request 000"
    same "https: a server on the Mac is not visible from outside" "$(
        for ip in $(ifconfig | sed -n 's/.*inet \([^ ]*\) .*/\1/p' | grep -v '^127'); do
            curl -s -k -m 5 -o /dev/null -w '%{http_code}\n' --resolve "one.localhost:83:$ip" https://one.localhost:83
        done | sort -u
    )" 000

    # The key was stolen and used to sign another site. macOS and curl check it, security is real here: it only looks.
    /usr/bin/openssl pkcs8 -inform DER -nocrypt -in "$key" -out "$WORK/stolen.pem"

    forge() { # name kind: a certificate for this name
        printf 'subjectAltName=%s\nbasicConstraints=critical,CA:%s\nextendedKeyUsage=serverAuth\n' "$2" "${3-FALSE}" >"$WORK/ext"
        /usr/bin/openssl req -newkey rsa:2048 -nodes -keyout "$WORK/$1.key" -subj "/CN=$1" -out "$WORK/csr" 2>/dev/null
        /usr/bin/openssl x509 -req -sha256 -in "$WORK/csr" -CA "${4-$ca}" -CAkey "${5-$WORK/stolen.pem}" -set_serial 7 \
            -days 30 -extfile "$WORK/ext" -out "$WORK/$1.crt" 2>/dev/null
    }

    trusts() { # yes or the reason why macOS refused
        /usr/bin/security verify-cert -c "$WORK/$1.crt" -r "$ca" -p ssl -n "$1" -N -L >"$WORK/verdict" 2>&1 &&
            echo yes || sed -n 's/.*CSSMERR_//p' "$WORK/verdict"
    }

    forge web.localhost DNS:web.localhost
    forge example.com DNS:example.com
    forge 127.0.0.1 IP:127.0.0.1
    forge evil.localhost DNS:evil.localhost,DNS:example.com
    forge middle DNS:middle.localhost TRUE
    forge www.example.com DNS:www.example.com FALSE "$WORK/middle.crt" "$WORK/middle.key"
    same "a stolen key cannot forge another site, macOS decides" \
        "$(for name in web.localhost example.com 127.0.0.1 evil.localhost; do trusts $name; done | xargs)" \
        "yes TP_INVALID_CERTIFICATE TP_INVALID_CERTIFICATE TP_INVALID_CERTIFICATE"

    pretend() { # The same trick for curl: a real server with this certificate.
        cat "$WORK/$1.crt" ${2:+"$WORK/$2.crt"} >"$WORK/chain"
        /usr/bin/openssl s_server -accept 8399 -cert "$WORK/$1.crt" -key "$WORK/$1.key" ${2:+-CAfile "$WORK/$2.crt"} -www >/dev/null 2>&1 &
        local fake=$!
        wait_for listens 8399
        curl -s -m 5 --cacert "$ca" --resolve "$1:8399:127.0.0.1" -o /dev/null -w '%{http_code}' "https://$1:8399/"
        kill $fake
        wait $fake 2>/dev/null
    }

    same "  and curl" "$(pretend web.localhost) $(pretend example.com) $(pretend www.example.com middle)" "200 000 000"

    geckon sleep shop >/dev/null
    same "https: a sleeping project wakes up" "$(asleep) $(met web.shop) $(asleep)" "5 200 OK web https 0"

    docker run -d --name owner -p 83:80 nginx:alpine >/dev/null
    wait_for eval '[ "$(curl -s -m 5 -o /dev/null -w "%{http_code}" http://localhost:83)" = 200 ]'
    same "a container needs the https port, the addresses still work over http" "$(
        geckon status | grep -c 'https://\*.localhost do not work: container owner uses port 83'
    ) $(
        geckon status | grep -c '^site *http://web.shop'
    )" "1 1"

    docker rm -f owner >/dev/null
    wait_for eval '[ -n "$(met web.shop)" ]'
    same "  and the port is back" "$(met web.shop)" "200 OK web https"

    before=$(shasum "$ca")
    secure on >/dev/null
    same "https on for the second time: the authority is the same" "$(shasum "$ca")" "$before"

    print=$(/usr/bin/openssl x509 -in "$ca" -noout -fingerprint -sha256 | sed 's/.*=//; s/://g')
    secure off >"$WORK/out"
    same "https off: the files are deleted, macOS is asked to forget this very authority" \
        "$(ls "$GECKON_HOME" | grep -c https) $(tail -1 "$WORK/security")" \
        "0 delete-certificate -t -Z $print"

    wait_for eval '! listens 83'
    same "  the port is free, http works" "$(listens 83 | wc -l | tr -d ' ') $(who web.shop)" "0 web"

    secure on >/dev/null
    wait_for eval '[ -n "$(met web.shop)" ]'
    same "  and on again" "$(met web.shop)" "200 OK web https"
}
