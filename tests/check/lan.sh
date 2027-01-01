lan_group() {
    # A neighbor would come to these same addresses, and geckon treats them as outside ones: no second Mac needed.
    local here all
    here=$(ipconfig getifaddr "$(route -n get default | awk '/interface:/ { print $2 }')")
    all=$(ifconfig | sed -n 's/.*inet6* \([^ ]*\) .*/\1/p' | grep -v '^127\|^::1$' | sed 's/%/%25/; /:/s/.*/[&]/')
    docker run -d --name web --restart always -p 28600:80 -p 83:80 -p 127.0.0.1:28601:80 -p 127.0.0.1:84:80 \
        -p 28602:53/udp -p 86:53/udp -p 127.0.0.1:28603:53/udp node:22-alpine node -e '
        require("http").createServer((q, r) => r.end()).listen(80); const s = require("dgram").createSocket("udp4")
        s.on("message", (m, r) => s.send(m, r.port, r.address)).bind(53)' >/dev/null
    docker run -d --name net --restart always --network host node:22-alpine \
        node -e 'require("http").createServer((q, r) => r.end()).listen(28604)' >/dev/null

    ready() {
        wait_for answers http://localhost:28600
        wait_for answers http://localhost:28604
    }

    # Which TCP ports answered on at least one address. 85 is for names, 28604 is the host network. A VPN never answers itself.
    seen() {
        for port in 83 84 85 28600 28601 28604; do
            for ip in ${1:-$all}; do
                echo "$port http://$ip:$port"
            done
        done | xargs -P 99 -L 1 sh -c 'curl -s -m 3 -o /dev/null -w "$0 %{http_code}\n" -H "Host: web.localhost" "$1"' |
            sed -n 's/ 200$//p' | sort -nu | xargs
    }

    udp() { python3 -c "
import socket
for port in 86, 28602, 28603:
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM); s.settimeout(.5)
    for _ in range(3):
        s.sendto(b'ping', ('$1', port))
        try: s.recv(9); print(port, end=' '); break
        except OSError: pass"; }

    wide() {
        lsof -nP -a -p "$(tr ' ' , <"$GECKON_HOME/pids")" -i"$@" -Fn | sed -n 's/^n\*://p' | awk '$1 < 49152' | sort -nu | xargs
    }

    lines() { geckon status | grep '^lan ' | tr -s ' ' | tr '\n' ' '; }
    ready
    same "without lan=on the network sees nothing" \
        "$(seen), $(udp "$here"), $(wide TCP -sTCP:LISTEN), $(wide UDP), $(lines)" \
        ", , 83 84 85, , "
    same "and the Mac itself sees everything" \
        "$(seen 127.0.0.1), $(seen '[::1]'), $(udp 127.0.0.1)" \
        "83 84 85 28600 28601 28604, 83 84 85 28600 28601 28604, 28602 28603 "

    geckon stop >/dev/null
    echo 'lan=yes' >"$GECKON_HOME/config"
    same "a mistake in the setting is named" "$(geckon start 2>&1 | grep -c 'lan=yes is wrong')" 1

    echo 'lan=on # ports are visible from the network' >"$GECKON_HOME/config"
    geckon start >/dev/null
    ready
    same "the network sees the ports published on all addresses, and only those" "$(seen), $(udp "$here")" "83 28600, 86 28602 "
    same "the Mac itself still sees everything" \
        "$(seen 127.0.0.1), $(seen '[::1]'), $(udp 127.0.0.1)" \
        "83 84 85 28600 28601 28604, 83 84 85 28600 28601 28604, 86 28602 28603 "

    # Ports 84 and 85 are below 1024, and such ports cannot be taken only for this Mac, so geckon turns away outsiders.
    same "no more than 256 neighbors, and the Mac itself still gets in" "$(python3 -c "
import socket, time, urllib.request
def come(_):
    try: return socket.create_connection(('$here', 28600), 3)
    except OSError: pass
def stays(s):
    try: s.settimeout(0); return bool(s.recv(1))
    except BlockingIOError: return True
    except (OSError, AttributeError): return False
all = list(map(come, range(300))); time.sleep(1)
print(sum(map(stays, all)), urllib.request.urlopen('http://localhost:28600', timeout=5).status)")" "256 200"
    same "geckon has opened nothing else to the network" "$(wide TCP -sTCP:LISTEN), $(wide UDP)" "83 84 85 28600, 86 28602"
    same "addresses for a phone in status" \
        "$(lines)" \
        "lan http://$here:83 web lan $here:86/udp web lan http://$here:28600 web lan $here:28602/udp web "

    docker run -d --name doze -p 28605:80 nginx:alpine >/dev/null
    wait_for answers "http://$here:28605"
    geckon sleep doze >/dev/null
    same "a request from the network wakes the project" "$(paused doze) $(code "http://$here:28605") $(paused doze)" "1 200 0"

    docker rm -f doze >/dev/null
    docker run -d --name doze -p 127.0.0.1:28605:80 nginx:alpine >/dev/null
    wait_for answers http://localhost:28605
    same "a port with the same number is local again" "$(code "http://$here:28605") $(code http://localhost:28605)" "000 200"

    # macOS lets us take all addresses on top of someone else's one, and some connections would go to the wrong program.
    local others="" place
    for place in "28606 $here" "28607 127.0.0.1" "28608 0.0.0.0"; do
        python3 -m http.server ${place% *} --bind ${place#* } -d "$TESTS" >/dev/null 2>&1 &
        others="$others $!"
        wait_for listens ${place% *}
    done
    for port in 28606 28607 28608; do
        docker run -d --name busy$port -p $port:80 nginx:alpine >/dev/null
    done
    named() { [ "$(geckon status | grep -c 'not open: another program')" = 3 ]; }
    wait_for named
    same "a port taken by another program on any address is left alone and named" "$(
        for url in "$here:28606" localhost:28607 "$here:28608"; do
            curl -sI "$url" | grep -c SimpleHTTP
        done | xargs
    ), $(
        geckon status | grep -c 'not open: another program'
    )" "1 1 1, 3"

    kill $others
    same "once free, it is opened" "$(
        for port in 28606 28607 28608; do
            wait_for answers "http://$here:$port"
            echo $?
        done | xargs
    )" "0 0 0"
}
