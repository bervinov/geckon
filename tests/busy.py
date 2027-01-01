# Group network: data arrives before the connection breaks, even if the program on the Mac keeps writing.
"""A Mac program that writes nonstop but reads late and slowly. busy.py PORT CONNECTIONS BYTES: how many transfers came whole."""
import socket, sys, threading, time
port, count, size = map(int, sys.argv[1:]); s = socket.socket(); s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1); s.bind(('127.0.0.1', port)); s.listen(256); s.settimeout(15); got = []
def one(c):
    def write():
        try:
            while True: c.sendall(b'y' * 4096); time.sleep(.005)
        except OSError: pass
    threading.Thread(target=write, daemon=True).start(); time.sleep(1); n = 0
    try:
        while True:
            d = c.recv(65536); time.sleep(.001)
            if not d: break
            n += len(d)
    except OSError: pass
    got.append(n)
threads = []
try:
    for _ in range(count): c, _a = s.accept(); t = threading.Thread(target=one, args=(c,)); t.start(); threads.append(t)
except socket.timeout: pass
for t in threads: t.join(20)
print(got.count(size))
