# Group changes: edits on the Mac are visible in a container.
"""Changes files on the Mac and checks that a container that has already read everything sees the edits.
To run: python3 changes.py <folder on the Mac> <seconds> [number]"""
import json, os, random, shutil, stat, subprocess, sys, time

folder, seconds = sys.argv[1], float(sys.argv[2])
random.seed(int(sys.argv[3]) if len(sys.argv) > 3 else time.time())
SCAN = r'''
const fs = require('fs'), crypto = require('crypto');
const scan = (dir, out) => { for (const name of fs.readdirSync(dir)) {
    const p = dir + '/' + name;
    try {
        const st = fs.lstatSync(p), key = p.slice(3);
        if (st.isDirectory()) { out[key] = ['folder', st.mode & 0o777]; scan(p, out); }
        else if (st.isSymbolicLink()) out[key] = ['link', fs.readlinkSync(p)];
        else out[key] = ['file', st.mode & 0o777, st.size, crypto.createHash('md5').update(fs.readFileSync(p)).digest('hex')];
    } catch (e) { out[p.slice(3)] = [e.code]; }
} return out; };
require('readline').createInterface({ input: process.stdin }).on('line', () => { try { console.log(JSON.stringify(scan('/w', {}))); } catch (e) { console.log(JSON.stringify({ error: e.message })); } });
'''
container = subprocess.Popen(['docker', 'run', '--rm', '-i', '-v', folder + ':/w', 'node:22-alpine', 'node', '-e', SCAN],
                             stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)


def seen():
    container.stdin.write('\n')
    container.stdin.flush()
    return json.loads(container.stdout.readline())


def truth():
    import hashlib
    out = {}
    for base, dirs, files in os.walk(folder):
        for name in dirs + files:
            path = os.path.join(base, name)
            st, key = os.lstat(path), os.path.relpath(path, folder)
            if stat.S_ISLNK(st.st_mode): out[key] = ['link', os.readlink(path)]
            elif stat.S_ISDIR(st.st_mode): out[key] = ['folder', st.st_mode & 0o777]
            else: out[key] = ['file', st.st_mode & 0o777, st.st_size, hashlib.md5(open(path, 'rb').read()).hexdigest()]
    return out


NAMES = ['a', 'b', 'c', 'd', 'E', 'e e', 'é']


def path():
    return os.path.join(folder, *random.choices(NAMES, k=random.choice([1, 1, 2, 2, 3])))


def write(p, how='w'):
    with open(p, how) as f: f.write(random.choice('xyz') * random.choice([0, 1, 10, 10, 10, 5000]))


def replace(p):  # this is how editors save
    write(p + '~')
    os.replace(p + '~', p)


def same_time(p):  # the contents are new, the size and the time are the same
    st = os.lstat(p)
    if not stat.S_ISREG(st.st_mode): return
    with open(p, 'r+b') as f: f.write(bytes([random.randrange(97, 122)]) * st.st_size)
    os.utime(p, ns=(st.st_atime_ns, st.st_mtime_ns))


def change():
    p, q = path(), path()
    try:
        [
            lambda: write(p), lambda: write(p), lambda: write(p, 'a'), lambda: replace(p), lambda: same_time(p),
            lambda: os.unlink(p), lambda: os.rename(p, q), lambda: os.mkdir(p), lambda: os.mkdir(p),
            lambda: os.chmod(p, random.choice([0o644, 0o755, 0o600]) | (0o700 if os.path.isdir(p) else 0)),
            lambda: os.symlink('a', p), lambda: random.random() < .2 and shutil.rmtree(p),
            lambda: os.path.isfile(p) and shutil.copy(p, q),
        ][random.randrange(13)]()
    except OSError:
        pass


seen()
time.sleep(1)
rounds, slowest, failed = 0, 0, 0
end = time.time() + seconds
while time.time() < end and not failed:
    for _ in range(random.choice([1, 1, 3, 30, 300, 3000])): change()
    start, expected = time.time(), truth()
    time.sleep(.05)
    while (now := seen()) != expected:
        if time.time() - start > 5:
            failed = 1
            wrong = [k for k in {*now, *expected} if now.get(k) != expected.get(k)]
            for k in wrong[:5]: print(f'{k}: on the Mac {expected.get(k)}, in the container {now.get(k)}')
            break
        time.sleep(.02)
    slowest = max(slowest, time.time() - start)
    rounds += 1
container.stdin.close()
container.wait()
print('no match' if failed else 'match', f'rounds {rounds}, edits are seen within {slowest:.2f} s')
sys.exit(failed)
