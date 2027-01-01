// Group names: a site in a container and its visitor on the Mac.

// Addresses *.localhost: node names.js server <name> <port> | [CA=file] client <port> <name=address>... The server
// answers with its name and with the size and sum of what it got in X-Got, sends as many bytes as the path asks
// for, and their sum in X-Sent. After Upgrade it returns everything that came, and at /events it sends events with
// the time of sending for 12 seconds. With CA, the certificate of the authority, the client uses https.
const net = require('net'), http = require('http'), https = require('https'), tls = require('tls'), crypto = require('crypto')
const [role, first, ...rest] = process.argv.slice(2)
const digest = data => crypto.createHash('sha256').update(data).digest('hex')
const now = () => new Date().toISOString().slice(11, 23)

if (role === 'server') {
    const server = http.createServer((request, response) => {
        if (request.url === '/events') {
            response.writeHead(200, { 'Content-Type': 'text/event-stream' })
            let left = 24
            const timer = setInterval(() => { response.write(`data: ${Date.now()}\n\n`); --left || (clearInterval(timer), response.end()) }, 500)
            return
        }
        const sum = crypto.createHash('sha256')
        let size = 0
        request.socket.last = request.headers['x-id']
        request.on('error', error => console.log(now(), `#${request.socket.last}: ${error.code}, got ${size}`))
        request.on('data', data => { sum.update(data); size += data.length })
        request.on('end', () => {
            const answer = crypto.randomBytes(+request.url.slice(1) || 0)
            const proto = request.headers['x-forwarded-proto']
            response.writeHead(200, { 'X-Got': `${first} ${size} ${sum.digest('hex')}`, 'X-Sent': digest(answer), ...proto && { 'X-Proto': proto } })
            response.end(answer)
        })
    })
    // Node itself answers a damaged or cut-off request in the same way, but says nothing. "Data after Connection:
    // close" means that a piece came twice. It happens without geckon too: when macOS is out of network memory
    // (ENOBUFS), Node on the Mac repeats a write that was taken in part. netstat -m shows this memory.
    server.on('clientError', (error, socket) => {
        const at = error.bytesParsed || 0, place = error.rawPacket?.toString('latin1', Math.max(at - 100, 0), at + 100)
        console.log(now(), `#${socket.last}: ${error.code} ${error.reason}, got ${socket.bytesRead}, the error is at`, JSON.stringify(place))
        if (socket.writable) socket.write('HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n')
        socket.destroy()
    })
    server.on('upgrade', (request, socket) => {
        socket.on('error', () => {})
        socket.write('HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: echo\r\n\r\n')
        socket.pipe(socket)
    })
    server.listen(+rest[0])
} else {
    const hosts = rest.map(pair => pair.split('='))
    const ca = process.env.CA && require('fs').readFileSync(process.env.CA), web = ca ? https : http
    const place = host => ({ port: +first, host: '127.0.0.1', ...ca && { ca, servername: `${host}.localhost` } })
    const failures = []
    const check = (what, got, wanted) => { if (got !== wanted) failures.push(`${what}: '${got}' instead of '${wanted}'`) }
    const pause = time => new Promise(resolve => setTimeout(resolve, time))
    const get = (name, more = '') => `GET / HTTP/1.1\r\nHost: ${name}.localhost\r\n${more}\r\n`
    // It looks like a request to another name, but it is only the contents.
    const fake = Buffer.from(get('fake').repeat(3))

    // A request with a body and its answer, all compared. The connection is always new, its number is in the log.
    let last = 0
    const request = (host, name, size, back, chunked) => new Promise(async resolve => {
        const id = ++last, began = Date.now(), body = Buffer.concat([fake, crypto.randomBytes(size), fake])
        const headers = { Host: `${host}.localhost`, 'X-Id': id, ...!chunked && { 'Content-Length': body.length } }
        let port, gone = 0, answered = 'no answer', over = false
        const end = failure => {
            if (failure && !over) failures.push(`${now()} ${host} #${id}, port ${port}, ${Date.now() - began} ms, sent ${gone} of `
                + `${body.length}${chunked ? ' in chunks' : ''}, ${answered}: ${failure}`)
            over = true
            resolve()
        }
        const options = { ...place(host), path: `/${back}`, method: 'POST', headers, agent: false, timeout: 30000 }
        const sent = web.request(options, response => {
            const parts = []
            answered = `answer ${response.statusCode} ${JSON.stringify(response.headers)}`
            response.on('data', data => parts.push(data))
            response.on('close', () => { // without end if the answer was cut off
                const answer = Buffer.concat(parts), got = `${response.headers['x-got']}, ${answer.length} ${digest(answer)}`
                const wanted = `${name} ${body.length} ${digest(body)}, ${back} ${response.headers['x-sent']}`
                if (response.statusCode !== 200) answered += ` ${JSON.stringify(`${answer.subarray(0, 200)}`)}`
                end(got !== wanted && `'${got}' instead of '${wanted}'`)
            })
        })
        sent.on('socket', socket => socket.on('connect', () => port = socket.localPort))
        sent.on('timeout', () => sent.destroy(new Error('silence for 30 seconds')))
        sent.on('error', error => end(error.code || error.message))
        // When macOS is short of network memory, it answers ENOBUFS to a write over 64 KB that it has taken in part.
        // Node repeats it from the start, and the server gets extra bytes. So we write less and wait for each piece.
        for (let at = 0; at < body.length && !over; at += 60000) {
            const part = body.subarray(at, at + 60000)
            await new Promise(done => sent.write(part, error => { gone += error ? 0 : part.length; done() }))
        }
        sent.end()
    })
    // Every event must arrive at once, not together with the next ones.
    const events = host => new Promise(resolve => {
        const delays = []
        web.get({ ...place(host), path: '/events', headers: { Host: `${host}.localhost` }, agent: false }, response => {
            response.on('data', data => { for (const [, sent] of `${data}`.matchAll(/data: (\d+)/g)) delays.push(Date.now() - sent) })
            response.on('close', () => {
                const late = Math.max(...delays) - Math.min(...delays)
                check('events', `${delays.length} ${late < 900 || `late by ${late} ms`}`, '24 true')
                resolve()
            })
        }).on('error', error => { failures.push(`events: ${error.code}`); resolve() })
    })
    // Writes chunks into one connection in turn, returns everything that came before the end.
    const talk = async (parts, wait) => {
        const socket = (ca ? tls : net).connect(place(hosts[0][1])), got = []
        let over = false
        const closed = new Promise(resolve => socket.on('close', () => { over = true; resolve() }))
        socket.on('data', data => got.push(data)).on('error', () => {})
        for (const part of parts) { if (!over) socket.write(part); await pause(wait) }
        await pause(200)
        const text = () => Buffer.concat(got).toString('latin1')
        const alive = !over
        socket.destroy(); await closed
        return [text(), alive]
    }
    const names = text => [...text.matchAll(/X-Got: (\S+)/g)].map(match => match[1]).join(' ')

    const main = async () => {
        const stream = events(hosts[0][1])
        // macOS keeps at most 128 connections waiting to be accepted and resets the rest, so not all at once.
        for (const from of [0, 100]) await Promise.all(Array.from({ length: 100 }, (_, n) => {
            const i = from + n
            const [name, host] = hosts[i % hosts.length]
            return request(host, name, [0, 1000, 100000, 3000000][i % 4], [0, 500, 70000, 2000000][i % 7 % 4], i % 3 === 0)
        }))
        const [[one, host], [, other]] = hosts
        let left = 3000
        await Promise.all(Array.from({ length: 10 }, async () => { while (left-- > 0) await request(host, one, 0, 0, left % 2 === 0) }))
        const [text, alive] = await talk([get(host), get(host), get(host)], 100)
        check('three requests in one connection', `${names(text)} ${alive}`, `${one} ${one} ${one} true`)
        const [changed, stays] = await talk([get(host), get(other), get(host)], 100)
        check('a change of name in one connection', `${names(changed)} ${stays}`, `${one} false`)
        const [slow] = await talk([...get(host)].map(letter => Buffer.from(letter)), 3)
        check('a request letter by letter', names(slow), one)
        const [echo, open] = await talk([get(host, 'Connection: Upgrade\r\nUpgrade: echo\r\n'), fake, 'x'.repeat(100)], 100)
        await stream
        check('WebSocket', `${echo.split('\r\n\r\n').slice(1).join('\r\n\r\n')} ${open}`, `${fake}${'x'.repeat(100)} true`)
    }
    main().then(() => { console.log(failures.length ? `failures: ${failures.length}\n${failures.slice(0, 20).join('\n')}` : 'match'); process.exit(failures.length ? 1 : 0) })
}
