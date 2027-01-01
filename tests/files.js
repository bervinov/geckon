// Group changes: a Mac folder in a container behaves like Linux.

// Compares a Mac folder with an ordinary Linux file system: the same random actions
// in both, and every answer must match. To run: node files.js <folder> <seconds> [number]
const fs = require('fs'), path = require('path'), { fork } = require('child_process');
const [, , shared, seconds, seedText, worker] = process.argv;

// For the Mac Case and case are one name, but its spelling can be changed. Hard links do not merge like that.
const spelling = root => {
    const dir = path.join(root, 'case'), at = n => path.join(dir, n), seen = [];
    const rename = (from, to, look) => { if (look) fs.existsSync(at(to)); fs.renameSync(at(from), at(to)); seen.push(`${from}>${to}: ${fs.readdirSync(dir).sort()} ${fs.existsSync(at(to))}`); };
    fs.rmSync(dir, { recursive: true, force: true }); fs.mkdirSync(dir);
    fs.writeFileSync(at('Case'), 'old');
    rename('Case', 'case'); rename('case', 'CASE', true); rename('CASE', 'Case'); rename('Case', 'case', true);
    fs.mkdirSync(at('Dir')); fs.writeFileSync(at('Dir/x'), 'x');
    rename('Dir', 'dir'); rename('dir', 'DIR', true); seen.push(fs.readFileSync(at('DIR/x'), 'utf8'));
    fs.writeFileSync(at('Été'), ''); rename('Été', 'été'); rename('été', 'ÉTÉ', true);
    fs.writeFileSync(at('a'), 'link'); fs.linkSync(at('a'), at('b'));
    rename('a', 'b'); rename('b', 'a', true); rename('a', 'A'); rename('A', 'a', true); seen.push(fs.statSync(at('b')).nlink);
    // Another file on top of the same name: the old one, still open, stays intact.
    const fd = fs.openSync(at('case')); fs.writeFileSync(at('new'), 'new'); fs.renameSync(at('new'), at('CASE'));
    seen.push(fs.readFileSync(at('CASE'), 'utf8'), fs.readFileSync(fd, 'utf8'), fs.existsSync(at('new'))); fs.closeSync(fd);
    fs.rmSync(dir, { recursive: true, force: true });
    return seen;
};

if (!worker) {
    const count = 6;
    let failed = 0, actions = 0, left = count;
    const [mac, model] = [shared, '/tmp'].map(spelling);
    model.forEach((want, i) => { if (mac[i] !== want) { failed = 1; console.log(`case of names: must be "${want}", on the Mac "${mac[i]}"`); } });
    for (let i = 0; i < count; i++) {
        const seed = String((Number(seedText) || Date.now() % 1e6) + i);
        const child = fork(__filename, [shared, seconds, seed, String(i)]);
        child.on('message', n => actions += n);
        child.on('exit', code => {
            failed += code !== 0;
            if (--left === 0) { console.log(failed ? `no match in ${failed} of ${count}` : 'match', actions > 1000 ? '' : `too few actions: ${actions}`); process.exit(failed); }
        });
    }
    return;
}

const opened = [];
let done = 0;
let state = Number(seedText) * 2654435761 >>> 0;
const random = n => { state = Math.imul(state ^ state >>> 15, 2246822519) + 0x9e3779b9 >>> 0; return ((state ^ state >>> 13) >>> 0) % n; };
const pick = list => list[random(list.length)];
const roots = [path.join(shared, 'w' + worker), path.join('/tmp', 'model' + worker)];
for (const root of roots) { fs.rmSync(root, { recursive: true, force: true }); fs.mkdirSync(root); }

const NAMES = ['a', 'b', 'c', 'd', 'un nom à part', 'x'.repeat(30)];
let used = [], numbers = [], usedFd;
const name = () => { const parts = []; do parts.push(pick(NAMES)); while (random(2) && parts.length < 4); used.push(parts.join('/')); return parts.join('/'); };
// A deleted folder that is still open behaves differently in every file system.
const gone = f => { const st = fs.fstatSync(f[1]); return st.isDirectory() && st.nlink === 0; };
const file = () => { const f = pick(opened.filter(f => !gone(f))); if (f) { used.push(f.name); usedFd = f[1]; } return f; };
// Numbers of the files the action touches: one file may have several names.
const files = () => {
    const list = used.flatMap(n => { try { return [fs.statSync(`${roots[1]}/${n}`).ino]; } catch { return []; } });
    return usedFd === undefined ? list : [...list, fs.fstatSync(usedFd).ino];
};
const data = () => { const b = Buffer.alloc(pick([0, 1, 100, 4096, 5000, 70000, 300000]), 97 + random(26)); numbers.push(b.length + String.fromCharCode(b[0])); return b; };
const number = n => { const x = random(n); numbers.push(x); return x; };
const MODES = [0o644, 0o600, 0o755, 0, 0o400, 0o444, 0o4755, 0o777];

const about = st => ({ type: st.mode & 0o170000, mode: st.mode & 0o7777, ...(st.isDirectory() ? {} : { size: st.size, nlink: st.nlink }) });
// The contents are compressed to runs of equal letters: a difference is visible at once.
const hash = b => { let s = `${b.length}:`; for (let i = 0, k; i < b.length; i = k) { k = i; while (k < b.length && b[k] === b[i]) k++; s += ` ${b[i] ? String.fromCharCode(b[i]) : '0'}${k - i}`; } return s; };
const contents = fd => { const { size } = fs.fstatSync(fd), b = Buffer.alloc(size); let n = 0, k; while (n < size && (k = fs.readSync(fd, b, n, size - n, n))) n += k; return hash(b.subarray(0, n)); };

const actions = {
    write() { const n = name(), b = data(); return r => fs.writeFileSync(`${r}/${n}`, b); },
    exclusive() { const n = name(), b = data(); return r => fs.writeFileSync(`${r}/${n}`, b, { flag: 'wx' }); },
    append() { const n = name(), b = data(); return r => fs.appendFileSync(`${r}/${n}`, b); },
    read() { const n = name(); return r => hash(fs.readFileSync(`${r}/${n}`)); },
    readAgain() { const n = name(); return r => hash(fs.readFileSync(`${r}/${n}`)); },
    stat() { const n = name(); return r => about(fs.lstatSync(`${r}/${n}`)); },
    list() { const n = random(3) ? name() : ''; return r => fs.readdirSync(`${r}/${n}`, { withFileTypes: true }).map(e => e.name + e.isDirectory() + e.isSymbolicLink()).sort(); },
    unlink() { const n = name(); return r => fs.unlinkSync(`${r}/${n}`); },
    rename() { const a = name(), b = name(); return r => fs.renameSync(`${r}/${a}`, `${r}/${b}`); },
    mkdir() { const n = name(), mode = pick([0o755, 0o700, 0o777, 0o1777]); return r => fs.mkdirSync(`${r}/${n}`, { mode }); },
    mkdirAgain() { const n = name(); return r => fs.mkdirSync(`${r}/${n}`); },
    rmdir() { const n = name(); return r => fs.rmdirSync(`${r}/${n}`); },
    link() { const a = name(), b = name(); return r => fs.linkSync(`${r}/${a}`, `${r}/${b}`); },
    symlink() { const a = name(), b = name(); return r => fs.symlinkSync(a, `${r}/${b}`); },
    readlink() { const n = name(); return r => fs.readlinkSync(`${r}/${n}`); },
    chmod() { const n = name(), mode = pick(MODES); return r => { const st = fs.lstatSync(`${r}/${n}`); fs.chmodSync(`${r}/${n}`, st.isDirectory() ? mode | 0o700 : mode); }; },
    truncate() { const n = name(), size = number(100000); return r => fs.truncateSync(`${r}/${n}`, size); },
    copy() { const a = name(), b = name(); return r => fs.copyFileSync(`${r}/${a}`, `${r}/${b}`); },
    times() { const n = name(), t = 1e9 + random(1e6); return r => { fs.lutimesSync(`${r}/${n}`, t, t + 5); return fs.lstatSync(`${r}/${n}`).mtimeMs; }; },
    owner() { const n = name(), id = random(3) * 70; return r => { fs.lchownSync(`${r}/${n}`, id, id); const st = fs.lstatSync(`${r}/${n}`); return [st.uid, st.gid]; }; },
    open() {
        const n = name(), flags = pick(['r', 'r+', 'w+', 'a+']);
        return (r, i) => { const fd = fs.openSync(`${r}/${n}`, flags); if (i === 0) opened.push(Object.assign([], { name: `${n} (${flags}, opened in #${done})` })); opened.at(-1)[i] = fd; };
    },
    close() { const i = random(opened.length || 1); used.push(opened[i]?.name ?? ''); return (r, k) => { if (opened[i]) fs.closeSync(opened[i][k]); if (k === 1) opened.splice(i, 1); }; },
    fdRead() { const f = file(); return (r, i) => f && contents(f[i]); },
    fdStat() { const f = file(); return (r, i) => f && about(fs.fstatSync(f[i])); },
    fdWrite() { const f = file(), b = data(), at = number(200000); return (r, i) => f && fs.writeSync(f[i], b, 0, b.length, at); },
    fdTruncate() { const f = file(), size = number(100000); return (r, i) => f && fs.ftruncateSync(f[i], size); },
    fdSync() { const f = file(); return (r, i) => f && fs.fsyncSync(f[i]); },
    fdMode() { const f = file(), mode = pick(MODES); return (r, i) => f && fs.fchmodSync(f[i], mode); },
};

const history = [];
const end = Date.now() + seconds * 1000;
for (; Date.now() < end; done++) {
    const kind = pick(Object.keys(actions));
    if (opened.length > 12 && kind === 'open') continue;
    used = []; numbers = []; usedFd = undefined;
    const action = actions[kind]();
    const touched = files();
    const results = roots.map((root, i) => { try { return JSON.stringify(action(root, i)) ?? 'done'; } catch (e) { return e.code ?? e.message; } });
    if (kind !== 'close') touched.push(...files());
    history.push([touched, `#${done} ${kind} ${used.join(' -> ')} ${numbers} = ${results[1]}`]);
    if (opened.length && opened.at(-1).length !== 2) opened.pop();
    if (results[0] !== results[1]) {
        console.log(`thread ${worker}, seed ${seedText}, action ${done}: ${kind} ${used.join(' -> ')}\n  Mac folder: ${results[0]}\n  Linux:      ${results[1]}\n  before that: ${history.filter(([list]) => list.some(id => touched.includes(id))).map(h => h[1]).slice(-15, -1).join('\n    ')}`);
        process.exit(1);
    }
}
process.send(done, () => process.exit(0));
