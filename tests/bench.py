#!/usr/bin/env python3
"""Compares two Dockers on this Mac: every test runs on both in turn, and the table shows the medians.

    python3 tests/bench.py geckon OTHER          geckon and another Docker, a name from: docker context ls
    python3 tests/bench.py geckon mac            geckon and this Mac itself, without any Linux (needs node)
    python3 tests/bench.py geckon geckon         the same twice shows how much the results vary by themselves
    python3 tests/bench.py geckon mac -n 9 -k disk,port      more rounds, only some of the tests
    python3 tests/bench.py geckon mac -v         also the smallest and the largest result of every test

It needs only python3 and the docker command. Instead of a name you can give a socket or a host.
The images are postgres:17-alpine and node:22-alpine; the containers, volumes and networks are called
geckon-bench-* and are removed at the end, the images stay."""
import argparse, fcntl, json, os, shutil, socket, statistics, subprocess, sys, tempfile, time

# One program for everything that happens inside containers. It prints one number.
INSIDE = r'''
const fs = require('fs'), net = require('net'), crypto = require('crypto')
const [test, dir, extra] = process.argv.slice(2), now = () => Number(process.hrtime.bigint()) / 1e6
const median = list => list.sort((a, b) => a - b)[list.length >> 1]
const files = n => Array.from({ length: n }, (_, i) => `${dir}/tree/${i % 100}/${i}.js`)
const timed = work => { const start = now(); work(); return now() - start }
const walk = at => { for (const e of fs.readdirSync(at, { withFileTypes: true })) e.isDirectory() ? walk(at + '/' + e.name) : fs.lstatSync(at + '/' + e.name) }
if (test === 'server') {
    const block = Buffer.alloc(1 << 20, 7)
    net.createServer(s => { // The first byte says what to do: e - echo, g - give data, t - take data.
        s.setNoDelay(true); s.on('error', () => {})
        s.once('data', first => {
            if (first[0] === 101) { s.write(first); s.on('data', data => s.write(data)) }
            else if (first[0] === 116) { let left = 1 << 30; const take = d => { if ((left -= d.length) <= 0) s.end('k') }; take(first); s.on('data', take) }
            else { let left = 1024; const give = () => { while (left-- > 0) if (!s.write(block)) return s.once('drain', give); s.end() }; give() }
        })
    }).listen(7000)
} else if (test === 'fsync') {
    const fd = fs.openSync(dir + '/fsync', 'w'), data = Buffer.alloc(4096, 1), times = []
    fs.writeSync(fd, Buffer.alloc(4 << 20)); fs.fsyncSync(fd)
    for (let i = 0; i < 300; i++) times.push(timed(() => { fs.writeSync(fd, data, 0, 4096, (i * 4096) % (4 << 20)); fs.fsyncSync(fd) }))
    console.log(median(times) * 1000)
} else if (test === 'tree') {
    const list = files(3000), text = 'x'.repeat(2000); fs.rmSync(dir + '/tree', { recursive: true, force: true })
    const create = timed(() => { for (let i = 0; i < 100; i++) fs.mkdirSync(`${dir}/tree/${i}`, { recursive: true }); for (const f of list) fs.writeFileSync(f, text) })
    walk(dir + '/tree'); const again = timed(() => walk(dir + '/tree'))
    for (const f of list) fs.readFileSync(f); const read = timed(() => { for (const f of list) fs.readFileSync(f) })
    const remove = timed(() => fs.rmSync(dir + '/tree', { recursive: true }))
    console.log(JSON.stringify({ create, walk: again, read, remove }))
} else if (test === 'cpu') {
    const data = Buffer.alloc(64 << 20); console.log(timed(() => crypto.createHash('sha256').update(data).digest()))
} else if (test === 'peer') { // Requests from this container to a server in another one.
    const s = net.connect(7000, extra), times = []; let start; s.setNoDelay(true)
    const ask = () => { start = now(); s.write('e') }
    s.on('connect', ask); s.on('data', () => { times.push(now() - start); times.length < 3000 ? ask() : (console.log(median(times) * 1000), process.exit()) })
}
'''


class Side:
    def __init__(self, name, number):
        # The context appears after `geckon use`, the socket is always there.
        path = os.path.expanduser(os.environ.get('GECKON_HOME', '~/.geckon') + '/docker.sock' if name == 'geckon' else name)
        self.name, self.docker, self.id = name, ['docker'], f'geckon-bench-{number}'
        if '://' in name or os.path.exists(path):
            self.docker += ['-H', name if '://' in name else 'unix://' + path]
            self.name = name.rsplit('/', 1)[-1]
        else:
            self.docker += ['--context', name]

    def __call__(self, *command, **more):
        result = subprocess.run(self.docker + list(command), capture_output=True, text=True, **more)
        if result.returncode:
            raise RuntimeError(f'{self.name}: docker {" ".join(command)[:90]}: {result.stderr.strip()[-300:]}')
        return result.stdout.strip()

    def inside(self, *words):
        return self('exec', self.id, 'node', '-e', INSIDE, 'x', *words)

    def prepare(self, folder):
        for image in ('postgres:17-alpine', 'node:22-alpine'):
            if subprocess.run(self.docker + ['image', 'inspect', image], capture_output=True).returncode:
                self('pull', '-q', image)
        self.clean()
        self('network', 'create', self.id)
        self('run', '-d', '--name', self.id, '--network', self.id, '-p', '127.0.0.1::7000', '-v', self.id + ':/volume', '-v', folder + ':/folder',
             'node:22-alpine', 'node', '-e', INSIDE, 'x', 'server')
        self('run', '-d', '--name', self.id + '-db', '--network', self.id, '-e', 'POSTGRES_PASSWORD=x', '-v', self.id + '-db:/var/lib/postgresql/data', 'postgres:17-alpine')
        self.port = int(self('port', self.id, '7000').splitlines()[0].rsplit(':', 1)[1])
        for _ in range(600):
            if subprocess.run(self.docker + ['exec', self.id + '-db', 'pg_isready', '-q', '-h', '127.0.0.1'], capture_output=True).returncode == 0: break
            time.sleep(.1)
        self('exec', '-u', 'postgres', self.id + '-db', 'pgbench', '-i', '-q', '-s', '5')

    def clean(self):
        quiet = dict(capture_output=True)
        subprocess.run(self.docker + ['rm', '-f', self.id, self.id + '-db'], **quiet)
        subprocess.run(self.docker + ['volume', 'rm', self.id, self.id + '-db'], **quiet)
        subprocess.run(self.docker + ['network', 'rm', self.id], **quiet)


class Mac(Side):
    """This Mac without any Linux. It shows what is left to win; tests that need a container are skipped."""
    def __init__(self, number):
        self.name, self.docker, self.id, self.server = 'mac', [], f'geckon-bench-{number}', None

    def __call__(self, *command, **more):
        raise NotImplementedError

    def inside(self, test, where=''):
        if test == 'fsync': return self.fsync()
        return subprocess.run(['node', '-e', INSIDE, 'x', test, self.folder], capture_output=True, text=True, check=True).stdout.strip()

    def fsync(self):
        """The same test in Python: fsync in node for macOS is F_FULLFSYNC, and fsync() in macOS does not reach the drive."""
        barrier, data, times = 85, b'1' * 4096, []  # 85 is F_BARRIERFSYNC
        with open(self.folder + '/fsync', 'wb', 0) as file:
            file.write(bytes(4 << 20)); fcntl.fcntl(file, barrier)
            for i in range(300):
                start = time.perf_counter(); os.pwrite(file.fileno(), data, i * 4096); fcntl.fcntl(file, barrier); times.append(time.perf_counter() - start)
        return statistics.median(times) * 1e6

    def prepare(self, folder):
        self.folder = folder
        with socket.socket() as probe: probe.bind(('127.0.0.1', 0)); self.port = probe.getsockname()[1]
        self.server = subprocess.Popen(['node', '-e', INSIDE.replace('listen(7000)', f"listen({self.port}, '127.0.0.1')"), 'x', 'server'])
        for _ in range(100):
            try: connect(self).close(); return
            except ConnectionRefusedError: time.sleep(.05)
        raise RuntimeError('mac: node did not start')

    def clean(self):
        if self.server: self.server.kill(); self.server.wait()


def pgbench(clients):
    def run(side):
        text = side('exec', '-u', 'postgres', side.id + '-db', 'pgbench', '-n', '-c', str(clients), '-j', str(min(clients, 4)), '-T', '3')
        return float(next(line for line in text.splitlines() if line.startswith('tps')).split()[2])
    return run


def connect(side):
    link = socket.create_connection(('127.0.0.1', side.port), 10)
    link.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
    return link


def answer(side):
    times = []
    with connect(side) as link:
        for _ in range(1000):
            start = time.perf_counter(); link.sendall(b'e'); link.recv(1); times.append(time.perf_counter() - start)
    return statistics.median(times) * 1e6


def fresh(side):
    times = []
    for _ in range(100):
        start = time.perf_counter()
        with connect(side) as link: link.sendall(b'e'); link.recv(1)
        times.append(time.perf_counter() - start)
    return statistics.median(times) * 1e6


def download(side):
    room, total = bytearray(1 << 20), 0
    with connect(side) as link:
        start = time.perf_counter(); link.sendall(b'g')
        while size := link.recv_into(room): total += size
    return total / (time.perf_counter() - start) / 1e9


def upload(side):
    block = memoryview(b't' * (1 << 20))
    with connect(side) as link:
        start = time.perf_counter()
        for _ in range(1024): link.sendall(block)
        link.recv(1)
    return (1 << 30) / (time.perf_counter() - start) / 1e9


def run_container(side):
    start = time.perf_counter(); side('run', '--rm', 'node:22-alpine', 'true'); return (time.perf_counter() - start) * 1e3


def tree(where):
    def run(side): return json.loads(side.inside('tree', where))
    return run


# Name, group, unit, whether more is better, how to measure. A test with several results has a list of names.
TESTS = [
    ('PostgreSQL, 1 client', 'disk', 'tps', True, pgbench(1)),
    ('PostgreSQL, 8 clients', 'disk', 'tps', True, pgbench(8)),
    ('volume: 4 KB write + fsync', 'disk', 'us', False, lambda side: float(side.inside('fsync', '/volume'))),
    ('Mac folder: 4 KB write + fsync', 'folder', 'us', False, lambda side: float(side.inside('fsync', '/folder'))),
    ({'create': 'Mac folder: create 3000 files', 'walk': 'Mac folder: walk them again', 'read': 'Mac folder: read them again',
      'remove': 'Mac folder: rm -rf'}, 'folder', 'ms', False, tree('/folder')),
    ('port: answer', 'port', 'us', False, answer),
    ('port: new connection', 'port', 'us', False, fresh),
    ('port: download', 'port', 'GB/s', True, download),
    ('port: upload', 'port', 'GB/s', True, upload),
    ('container to container: answer', 'port', 'us', False,
     lambda side: float(side('run', '--rm', '--network', side.id, 'node:22-alpine', 'node', '-e', INSIDE, 'x', 'peer', '-', side.id))),
    ('docker run', 'docker', 'ms', False, run_container),
    ('SHA-256 of 64 MB', 'cpu', 'ms', False, lambda side: float(side.inside('cpu'))),
]


def others():
    """The Dockers that can be compared with geckon."""
    listed = subprocess.run(['docker', 'context', 'ls', '--format', '{{.Name}}'], capture_output=True, text=True).stdout.split()
    return [name for name in listed if name != 'geckon']


def load():
    """How many programs wanted a processor during the last minute, and how many processors there are."""
    return os.getloadavg()[0], os.cpu_count()


def show(value):
    return f'{value:.0f}' if value >= 100 else f'{value:.3g}'


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('dockers', nargs='*', help='two names: geckon, mac or a Docker context')
    parser.add_argument('-n', type=int, default=5, help='rounds (5)')
    parser.add_argument('-k', default='', help='groups: disk, folder, port, docker, cpu')
    parser.add_argument('-v', action='store_true', help='show the smallest and the largest result too')
    options = parser.parse_args()
    names = options.dockers
    if len(names) != 2:
        choice = '\n'.join(f'    python3 tests/bench.py geckon {name}' for name in others() + ['mac'])
        sys.exit(f'What to compare with? You can choose:\n{choice}\nmac is this Mac itself, without any Linux. More: python3 tests/bench.py --help')
    sides, wanted = [Mac(number + 1) if name == 'mac' else Side(name, number + 1) for number, name in enumerate(names)], set(filter(None, options.k.split(',')))
    if sides[0].name == sides[1].name:
        for number, side in enumerate(sides): side.name += f'#{number + 1}'
    tests = [test for test in TESTS if not wanted or test[1] in wanted]
    before, cores = load()
    if before > cores / 2: print(f'This Mac is busy: load {before:.0f} on {cores} cores. The numbers will be wrong. Better stop now (Ctrl-C) and try later.', file=sys.stderr)
    # A folder in the home directory: some Dockers don't share the others.
    folder = tempfile.mkdtemp(prefix='.geckon-bench-', dir=os.path.expanduser('~'))
    results = {}
    try:
        for side in sides:
            os.makedirs(f'{folder}/{sides.index(side)}'); print(f'preparing {side.name}...', file=sys.stderr); side.prepare(f'{folder}/{sides.index(side)}')
        for number in range(options.n):
            print(f'round {number + 1} of {options.n}', file=sys.stderr)
            for title, _, _, _, measure in tests:
                for side in (sides if number % 2 == 0 else sides[::-1]):
                    try: value = measure(side)
                    except NotImplementedError: continue
                    for key, one in (value.items() if isinstance(title, dict) else [(None, value)]):
                        results.setdefault((title[key] if key else title, side), []).append(one)
    finally:
        for side in sides: side.clean()
        shutil.rmtree(folder, ignore_errors=True)
    left, right = sides
    after, doubts = load()[0], False
    # The tests themselves load the Mac too, so at the end more is allowed.
    busy = before > cores / 2 or after > cores
    print(f'{"":34}{left.name[:12]:>12}{right.name[:12]:>12}        medians of {options.n}, load {before:.0f}-{after:.0f} on {cores} cores{", TOO BUSY" if busy else ""}')
    for title, _, unit, more, _ in tests:
        for name in (title.values() if isinstance(title, dict) else [title]):
            a, b = (sorted(results.get((name, side), [])) for side in sides)
            if not a and not b: continue
            line = f'{name:34}{show(statistics.median(a)) if a else "-":>12}{show(statistics.median(b)) if b else "-":>12} {unit:6} '
            if a and b:
                ratio = statistics.median(a) / statistics.median(b)
                if not more: ratio = 1 / ratio
                overlap = a[0] <= b[-1] and b[0] <= a[-1]
                if 1 / 1.15 <= ratio <= 1.15: line += 'the same'
                else: line += f'{left.name} {ratio:.2f}x faster' if ratio > 1 else f'{right.name} {1 / ratio:.2f}x faster'; line += '?' * overlap; doubts |= overlap
            if options.v: line = f'{line:92}' + ' | '.join(f'{show(x[0])}..{show(x[-1])}' if x else '-' for x in (a, b))
            print(line.rstrip())
    if doubts: print('? means that the results of the two sides overlap, so the difference may be chance. More rounds help: -n 15')
    if busy: print(f'''
!!! THIS MAC WAS BUSY: load {before:.0f} at the start, {after:.0f} at the end, {cores} cores.
!!! THE NUMBERS ABOVE CANNOT BE TRUSTED: a busy Mac can make the same program look twice as fast or as slow.
!!! Close what you can, wait until "uptime" shows a load below {cores / 2:.0f}, and run this again.''')


if __name__ == '__main__':
    try: main()
    except RuntimeError as error: sys.exit(f'bench: {error}')
    except KeyboardInterrupt: sys.exit('stopped')
