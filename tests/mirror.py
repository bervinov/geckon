# Groups update and return: geckon update takes its packages from here during the checks.

# A mirror of Alpine packages to check geckon update: mirror.py CACHE FOLDER. Downloads stay in the cache, the port goes
# to FOLDER/port. Words in FOLDER/bad: which files to spoil, in FOLDER/slow: which to send slowly, 20 seconds each.
import http.server, os, subprocess, sys, time, uuid
cache, folder = sys.argv[1:]
def listed(name, path):
    try: return any(word in path for word in open(f'{folder}/{name}').read().split())
    except OSError: return False
class Mirror(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        path = f"{cache}/{self.path.strip('/').replace('/', '_')}"
        if not os.path.exists(path):
            new = f'{path}.{uuid.uuid4()}' # both groups may share one cache
            if subprocess.run(['curl', '-fsS', '--retry', '3', '-o', new, 'https://cdn.alpinelinux.org' + self.path]).returncode: return self.send_error(404)
            os.rename(new, path)
        with open(path, 'rb') as file: data = bytearray(file.read())
        if listed('bad', path): data[len(data) // 2] ^= 255
        self.send_response(200); self.send_header('Content-Length', str(len(data))); self.end_headers()
        slow = listed('slow', path); step = len(data) // 20 + 1 if slow else len(data)
        try:
            for at in range(0, len(data), step): self.wfile.write(data[at:at + step]); slow and time.sleep(1)
        except OSError: pass # the virtual machine was stopped halfway
    def log_message(self, *_): pass
server = http.server.ThreadingHTTPServer(('127.0.0.1', 0), Mirror)
open(f'{folder}/port.new', 'w').write(str(server.server_port)); os.rename(f'{folder}/port.new', f'{folder}/port'); server.serve_forever()
