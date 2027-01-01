# Group network: the answer of a server that did not read the whole request arrives. The server is reset.js hasty.
"""A server in a container answers and closes before reading the whole request, while the Mac client keeps writing.
Linux meets it with resets: they must not overtake the answer. hasty.py PORT CONNECTIONS BYTES: how many came whole."""
import socket, sys, threading
from concurrent.futures import ThreadPoolExecutor
port, count, size = map(int, sys.argv[1:])
def one(_):
    s = socket.create_connection(('127.0.0.1', port), 10); n = 0
    def write():
        try:
            while True: s.sendall(b'y' * 200)
        except OSError: pass
    writer = threading.Thread(target=write); writer.start()
    try:
        while d := s.recv(65536): n += len(d)
    except OSError: pass
    s.close(); writer.join(); return n
whole = list(ThreadPoolExecutor(16).map(one, range(count))).count(size)
print(whole); sys.exit(whole < count)
