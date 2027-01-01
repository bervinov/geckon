# Group idle: a tab, a terminal and a long request of a sleeping project.
"""Partners for the idle group: a browser tab, a terminal, a patient client. All remember the project while it sleeps."""
import os, pty, socket, subprocess, sys, time

what, target = sys.argv[1], sys.argv[2]


def connect():
    s = socket.create_connection(("localhost", int(target)), 5)
    s.settimeout(25)
    return s


def asleep(name):
    """Waits until the project falls asleep on its own."""
    for _ in range(45):
        time.sleep(1)
        if any(f" {name} - asleep" in line for line in subprocess.run([sys.argv[3], "status"], capture_output=True, text=True).stdout.splitlines()):
            return True


def frame(text):
    key = os.urandom(4)
    return bytes([0x81, 0x80 | len(text)]) + key + bytes(b ^ key[i % 4] for i, b in enumerate(text.encode()))


if what == "tab":  # an open tab: checks the link once a second, then a person presses something
    s = connect()
    s.sendall(b"GET /ws HTTP/1.1\r\nHost: x\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n")
    s.recv(4096)
    for _ in range(45):
        s.sendall(frame('{"type":"ping"}'))
        time.sleep(1)
        out = subprocess.run([sys.argv[3], "status"], capture_output=True, text=True).stdout
        if " tab - asleep" in out:
            break
    else:
        sys.exit("did not fall asleep")
    s.setblocking(False)
    try:
        while s.recv(65536):
            pass
    except BlockingIOError:
        pass
    s.settimeout(10)
    s.sendall(frame('{"type":"save"}'))
    print("answered" if b"saved" in s.recv(4096) else "no answer")
elif what == "tty":  # docker attach left open
    near, far = pty.openpty()
    docker = subprocess.Popen(["docker", "attach", target], stdin=far, stdout=far, stderr=far, start_new_session=True)
    if not asleep(target):
        sys.exit("did not fall asleep")
    os.write(near, b"echo $((6 * 7))\n")
    os.set_blocking(near, False)
    text, end = b"", time.time() + 8
    while b"42" not in text and time.time() < end:
        time.sleep(0.1)
        try:
            text += os.read(near, 4096)
        except BlockingIOError:
            pass
    print("42" if b"42" in text else f"silent: {text}")
    docker.kill()
elif what == "long":  # a request that is answered longer than we wait before sleep
    s, began = connect(), time.time()
    s.sendall(b"BLPOP nothing 14\r\n")
    try:
        s.recv(99)
        print("answer in time" if time.time() - began < 17 else "the answer came too late")
    except TimeoutError:
        print("no answer at all")
elif what == "hold":  # a service on the Mac to which a container is connected
    server = socket.create_server(("127.0.0.1", int(target)))
    clients = []
    while True:
        clients.append(server.accept())
