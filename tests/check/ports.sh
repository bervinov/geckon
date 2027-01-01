ports_group() {
    docker run -d --name web --restart always -p 28080:80 nginx:alpine >/dev/null
    wait_for answers http://localhost:28080
    same "HTTP" "$(code http://localhost:28080)" 200
    same "HTTP over IPv6" "$(code 'http://[::1]:28080')" 200
    same "200 requests at once" \
        "$(seq 200 | xargs -P 200 -I{} curl -s -m 20 -o /dev/null -w '%{http_code}\n' localhost:28080 | grep -c 200)" \
        200

    docker run -d --name loop -p 127.0.0.1:28081:80 nginx:alpine >/dev/null
    wait_for answers http://localhost:28081
    same "a port on 127.0.0.1 only" "$(code http://localhost:28081)" 200

    local gate
    gate=$(docker network inspect -f '{{(index .IPAM.Config 0).Gateway}}' bridge)
    same "a container sees the Mac at the address of the gateway, as on Linux" \
        "$(for name in web loop; do docker logs $name 2>/dev/null | tail -1 | cut -d" " -f1; done | xargs)" \
        "$gate $gate"

    docker run -d --init --name echo -p 28053:53/udp alpine nc -u -l -p 53 -e cat >/dev/null
    sleep 1

    # Linux cuts a datagram of more than 1472 bytes into parts, and here the last part has one byte.
    same "UDP, also when the answer does not fit into one packet" "$(python3 -c "
import socket
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM); s.settimeout(3)
for size in 4, 1472, 1473, 2953: s.sendto(b'x' * size, ('127.0.0.1', 28053)); print(len(s.recv(9999)))" 2>/dev/null | xargs)" \
        "4 1472 1473 2953"

    python3 -m http.server 28090 --bind 0.0.0.0 -d "$WORK/image" >/dev/null 2>&1 &
    local other=$!
    wait_for listens 28090
    docker run -d --name busy -p 28090:80 nginx:alpine >/dev/null
    sleep 1
    same "a taken port is shown" "$(geckon status | grep 28090 | grep -c 'another program')" 1
    same "another program keeps its port" "$(curl -sI localhost:28090 | grep -c SimpleHTTP)" 1

    docker run -d --name low -p 81:80 nginx:alpine >/dev/null
    wait_for answers http://localhost:81
    same "a port below 1024" "$(code http://localhost:81)" 200

    python3 -m http.server 28097 --bind 127.0.0.1 -d "$WORK/image" >/dev/null 2>&1 &
    local mine=$!
    wait_for listens 28097
    docker run -d --name net --network host node:22-alpine node -e '
        for (const [port, host] of [[28095, "0.0.0.0"], [28096, "localhost"], [28097, "0.0.0.0"], [28098, "::ffff:127.0.0.1"]])
            require("http").createServer((q, r) => r.end()).listen(port, host)' >/dev/null
    wait_for answers http://localhost:28095
    same "host network: ports of the container on the Mac" "$(
        for port in 28095 28096 28098; do
            code http://localhost:$port
            echo
        done | xargs
    )" "200 200 200"
    local here
    here=$(ifconfig | awk '$1 == "inet" && $2 !~ /^127/ { print $2; exit }')
    if [ -n "$here" ]; then
        same "host network: the port is not visible from the network" "$(code "http://$here:28095")" 000
    else
        echo "     this Mac has no address on the network: skipped, there is nowhere to look from"
    fi
    same "host network: a port taken on the Mac is left alone and shown" \
        "$(curl -sI localhost:28097 | grep -c SimpleHTTP) $(geckon status | grep 28097 | grep -c 'another program')" \
        "1 1"

    docker rm -f net >/dev/null
    sleep 1
    same "host network: the port closes together with the container" "$(code http://localhost:28095)" 000
    kill $mine

    docker run -d --name panel --restart always -v "$GECKON_HOME/docker.sock:/s" node:22-alpine sleep 99999 >/dev/null
    docker rm -f loop >/dev/null
    docker run -d --name loop -p 28081:80 nginx:alpine >/dev/null
    wait_for answers http://localhost:28081
    same "the port is taken again right after the removal" "$(code http://localhost:28081)" 200

    kill $other
    wait_for answers http://localhost:28090
    same "a port that became free is opened" "$(code http://localhost:28090)" 200

    geckon stop >/dev/null
    same "the port is closed after stop" "$(code http://localhost:28080)" 000

    geckon start >/dev/null
    wait_for answers http://localhost:28080
    same "the port is back after a restart" "$(code http://localhost:28080)" 200
    same "the Docker socket in a container works after a restart" "$(docker exec panel node -e '
        require("http").get({ socketPath: "/s", path: "/_ping" }, r => { console.log(r.statusCode); process.exit() }).on("error", e => console.log(e.code))')" 200
}
