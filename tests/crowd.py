# Group network: a thousand connections from the Mac at once.
"""How many connections opened at once got their answer. crowd.py PORT CONNECTIONS: the server says how many bytes it got."""
import resource, selectors, socket, sys, time
port, count = map(int, sys.argv[1:]); soft, hard = resource.getrlimit(resource.RLIMIT_NOFILE)
resource.setrlimit(resource.RLIMIT_NOFILE, (max(soft, count + 100), hard))
events, fine, end = selectors.DefaultSelector(), 0, time.time() + 20
for _ in range(count):
    s = socket.socket(); s.setblocking(False); s.connect_ex(('127.0.0.1', port)); events.register(s, selectors.EVENT_WRITE)
while events.get_map() and time.time() < end:
    for key, event in events.select(1):
        s = key.fileobj
        try:
            if event & selectors.EVENT_WRITE: s.send(b'abc'); s.shutdown(1); events.modify(s, selectors.EVENT_READ); continue
            fine += s.recv(9) == b'3'
        except OSError: pass
        events.unregister(s); s.close()
print(fine)
