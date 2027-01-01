// Group changes: an edit is visible in the very first answer of a port.

// An edit on the Mac and at once a request to a container port: the very first answer must be new.
// To run: node soon.js server [noise] in a container, folder at /w | node soon.js client <port> <folder> <rounds> [number]
const fs = require('fs'), net = require('net'), path = require('path'), { fork } = require('child_process')
const [role, ...rest] = process.argv.slice(2)
const missing = action => { try { return String(action()) } catch (e) { if (e.code === 'ENOENT' || e.code === 'ENOTDIR') return 'none'; throw e } }

if (role === 'server') {
    // conf and dist are also mounted separately, in /m, and ./conf is the same file but through the folder.
    const at = name => path.join(/^(conf|dist)/.test(name) ? '/m' : '/w', name)
    const todo = {
        stat: name => missing(() => { const st = fs.statSync(at(name)); return st.isDirectory() ? 'folder' : `${st.size} ${(st.mode & 0o777).toString(8)}` }),
        read: name => missing(() => fs.readFileSync(at(name), 'utf8')),
        list: name => missing(() => fs.readdirSync(at(name)).filter(n => !n.startsWith('noise')).sort().join(' ')),
        write: (name, text) => fs.writeFileSync(at(name), text),
        remove: name => fs.rmSync(at(name), { recursive: true }),
        rename: (from, to) => fs.renameSync(at(from), at(to)),
        mkdir: name => fs.mkdirSync(at(name)),
        chmod: (name, mode) => fs.chmodSync(at(name), mode),
    }
    net.createServer({ noDelay: true }, socket => require('readline').createInterface({ input: socket }).on('line', line => {
        const [action, ...args] = JSON.parse(line)
        let answer
        try { answer = todo[action](...args) } catch (e) { answer = e.message }
        socket.write(JSON.stringify(answer ?? '') + '\n')
    }).on('error', () => {})).on('error', e => { throw e }).listen(7200)
    // Edits from outside merge with edits of the container itself into one macOS event.
    for (let i = 0; i < (rest[0] || 0); i++) fork(__filename, ['noise', i])
} else if (role === 'noise') {
    for (let i = 0; ; i++) for (const dir of ['/w', '/w/old']) {
        const [a, b] = [`${dir}/noise${rest[0]}`, `${dir}/noise${rest[0]}-${i % 3}`]
        try { fs.writeFileSync(a, 'x'); fs.renameSync(a, b); fs.chmodSync(b, 0o600); fs.unlinkSync(b) } catch {}
    }
} else {
    const [port, folder, rounds, seed = Date.now() % 1e6] = rest
    let state = Number(seed) * 2654435761 >>> 0
    const random = n => { state = Math.imul(state ^ state >>> 15, 2246822519) + 0x9e3779b9 >>> 0; return ((state ^ state >>> 13) >>> 0) % n }
    const at = name => path.join(folder, name), sleep = ms => new Promise(r => setTimeout(r, ms))
    const pause = () => { const ms = [0, 0, 2, 10, 25, 60, 150, 1100][random(random(6) ? 7 : 8)]; return ms ? sleep(ms + random(5)) : undefined }
    let socket, answers
    const connect = () => { socket?.destroy(); socket = net.connect({ port: +port, host: '127.0.0.1', noDelay: true }); answers = require('readline').createInterface({ input: socket })[Symbol.asyncIterator]() }
    // A connection is a message from the Mac too, so sometimes a new one asks the question.
    const ask = async (...what) => { if (random(4) === 0) connect(); socket.write(JSON.stringify(what) + '\n'); return JSON.parse((await answers.next()).value) }
    const results = new Map()
    let now
    const expect = async (kind, name, want) => {
        const start = performance.now(), result = results.get(now) ?? { asked: 0, stale: 0, late: 0, example: '' }
        results.set(now, result); result.asked++
        for (let bad = 0; ; bad++) {
            const got = await ask(kind, name)
            if (typeof want === 'function' ? want(got) : got === want) break
            if (!bad) { result.stale++; result.example ||= `${kind} ${name}: "${got}" instead of "${want}"` }
            result.late = Math.max(result.late, performance.now() - start)
            if (result.late > 3000) break
        }
    }
    const put = (name, text) => fs.writeFileSync(at(name), text)
    const insensitive = () => { put('A', ''); const same = fs.existsSync(at('a')); fs.rmSync(at('A')); return same }
    const looks = async (kind, name) => { for (let i = random(4); i >= 0; i--) { await ask(kind, name); if (random(3) === 0) await sleep(random(30)) } }
    const cases = {
        'a file was missing, appeared, vanished, appeared again': async (d, i) => {
            const n = `${d}/new${i}`
            await looks('stat', n); await pause(); put(n, 'one'); await expect('stat', n, '3 644')
            await looks('read', n); await pause(); fs.rmSync(at(n)); await expect('stat', n, 'none')
            await looks('stat', n); await pause(); put(n, 'three'); await expect('read', n, 'three'); await expect('stat', n, '5 644')
        },
        'a file was deleted and a new one created at once': async (d, i) => {
            const n = `${d}/again${i % 5}`, text = 'text' + i
            put(n, 'old' + i); await looks('read', n); await pause()
            fs.rmSync(at(n)); put(n, text); await expect(random(2) ? 'read' : 'stat', n, got => got === text || got === `${text.length} 644`)
        },
        'a name in another case: readme and README': async (d, i) => {
            const [low, up, mix] = [`readme${i}`, `README${i}`, `ReadMe${i}`].map(n => `${d}/${n}`)
            const names = want => got => got.split(' ').filter(n => n.toLowerCase() === `readme${i}`).join() === want
            await looks('stat', low); await pause(); put(up, '12'); await expect('stat', low, '2 644'); await expect('stat', up, '2 644')
            await pause(); fs.rmSync(at(up)); await expect('stat', low, 'none'); await expect('stat', up, 'none')
            await looks('list', d); await pause(); put(mix, '123'); await expect('list', d, names(`ReadMe${i}`)); await expect('stat', low, '3 644')
            await pause(); fs.renameSync(at(mix), at(low)); await expect('list', d, names(`readme${i}`)); await expect('read', up, '123')
            await ask('write', up, '1234'); await expect('list', d, names(`readme${i}`)); fs.rmSync(at(low)); await expect('stat', up, 'none')
        },
        'first the container changed a name, then the Mac': async (d, i) => {
            const [a, b, c] = ['a', 'b', 'c'].map(n => `${d}/${n}${i % 5}`)
            await ask('write', a, 'linux'); await pause(); fs.rmSync(at(a)); await expect('stat', a, 'none')
            await ask('write', a, 'linux'); await ask('remove', a); await pause(); put(a, 'mac'); await expect('read', a, 'mac')
            await ask('rename', a, b); await pause(); put(c, 'other'); fs.renameSync(at(c), at(b)); await expect('read', b, 'other')
            await ask('rename', b, a); await pause(); put(b, 'back'); await expect('read', b, 'back'); await expect('stat', a, '5 644')
            await ask('chmod', a, 0o600); await pause(); fs.chmodSync(at(a), 0o640); await expect('stat', a, '5 640')
            await ask('remove', a); await ask('remove', b)
        },
        'a folder was created, renamed, deleted': async (d, i) => {
            const [a, b] = [`${d}/dir${i % 5}`, `${d}/moved${i % 5}`]
            await looks('stat', `${a}/x`); await pause(); fs.mkdirSync(at(a)); put(`${a}/x`, 'x'); await expect('stat', `${a}/x`, '1 644')
            await looks('stat', `${b}/x`); await pause(); fs.renameSync(at(a), at(b)); await expect('stat', `${a}/x`, 'none'); await expect('read', `${b}/x`, 'x')
            await looks('list', b); await pause(); put(`${b}/y`, 'y'); await expect('list', b, 'x y')
            await pause(); fs.rmSync(at(b), { recursive: true }); await expect('stat', b, 'none')
            await ask('mkdir', a); await looks('stat', `${a}/z`); await pause(); put(`${a}/z`, 'z'); await expect('read', `${a}/z`, 'z'); await ask('remove', a)
        },
    }
    // geckon learns about the second and later edits of the same file in another way than about the first, and sooner.
    cases['the same file is edited again and again'] = async (d, i) => {
        const [n, next] = [`${d}/same`, `${d}/next`]
        const saves = [text => put(n, text), text => { put(next, text); fs.renameSync(at(next), at(n)) }, text => { put(n, ''); fs.appendFileSync(at(n), text) }]
        for (let k = 0; k < 5; k++) {
            const text = `${i}.${k} `.repeat(1 + random(3) * 900)
            await looks('read', n); await pause(); saves[random(saves.length)](text); await expect('read', n, text); await expect('stat', n, `${text.length} 644`)
        }
    }
    // git, vim and JetBrains put a new file in place of the old one, a build deletes the folder and creates it again.
    cases['a mounted file was replaced, a folder deleted and created'] = async (d, i) => {
        const text = 'x'.repeat(i % 3) + i
        await looks('read', 'conf'); await pause(); put('next', text); fs.renameSync(at('next'), at('conf')); await expect('read', 'conf', text)
        await pause(); put('conf', text + '!'); await expect('read', 'conf', text + '!'); await expect('read', './conf', text + '!')
        await ask('write', 'conf', 'linux' + i); const saved = fs.readFileSync(at('conf'), 'utf8'); await expect('read', './conf', 'linux' + i)
        if (saved !== 'linux' + i) throw Error(`a write of the container did not reach the new file: ${saved}`)
        await looks('list', 'dist'); await pause(); fs.rmSync(at('dist'), { recursive: true }); await expect('stat', 'dist', 'none')
        await pause(); fs.mkdirSync(at('dist')); put('dist/a', text); await expect('read', 'dist/a', text); await expect('list', 'dist', 'a')
        await pause(); fs.renameSync(at('dist/a'), at('dist/b')); await expect('list', 'dist', 'b'); await expect('list', './dist', 'b')
        fs.rmSync(at('dist'), { recursive: true }); fs.mkdirSync(at('dist')); put('dist/a', '2' + text); await expect('read', 'dist/a', '2' + text)
    }
    const main = async () => {
        connect()
        const names = Object.keys(cases).filter(name => !name.includes('another case') || insensitive())
        fs.mkdirSync(at('old'), { recursive: true }); await ask('list', 'old'); await sleep(1500)
        for (let i = 0; i < rounds; i++) for (now of names) {
            // macOS already reports about a folder it knows, and a new one the container sees for the first time.
            const fresh = `fresh${random(1e9)}`, dir = random(2) ? 'old' : fresh
            if (dir === fresh) { if (random(2)) fs.mkdirSync(at(fresh)); else await ask('mkdir', fresh) }
            await cases[now](dir, i)
            if (dir === fresh) fs.rmSync(at(fresh), { recursive: true })
        }
        let stale = 0, asked = 0
        for (const [name, r] of results) { stale += r.stale; asked += r.asked; console.log(`${name}: stale ${r.stale} of ${r.asked}${r.stale ? `, for ${r.late.toFixed(0)} ms at most, for example ${r.example}` : ''}`) }
        console.log(stale ? 'no match' : 'match', `first answers ${asked}, stale ${stale}`); process.exit(stale ? 1 : 0)
    }
    main().catch(e => { console.log('no match:', e.message); process.exit(1) })
}
