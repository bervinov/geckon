// Group network: data arrives intact from the Mac to a container and back.

// Checks data that went through the geckon network: node network.js server | client <address> <port> <seconds> [number]
// The client sends random chunks with random pauses, the server returns them.
const net = require('net'), dgram = require('dgram'), crypto = require('crypto')
const [role, host, port, seconds, start = 1] = process.argv.slice(2)

if (role === 'server') {
    // The first byte chooses the behavior: 0 is an echo, 1 is an echo after the end of the data, 2 is a break.
    net.createServer({ allowHalfOpen: true }, socket => {
        socket.on('error', () => {})
        socket.once('data', first => {
            const mode = first[0]
            if (mode === 2) return socket.resetAndDestroy()
            const parts = []
            const take = data => {
                if (mode === 1) return parts.push(data)
                if (!socket.write(data)) { socket.pause(); socket.once('drain', () => socket.resume()) }
            }
            take(first)
            socket.on('data', take)
            socket.on('end', () => socket.end(Buffer.concat(parts)))
        })
    }).listen(7100)
    const udp = dgram.createSocket('udp4', (data, from) => udp.send(data, from.port, from.address))
    udp.bind(7101)
} else {
    let seed = +start * 7919
    const random = n => { seed = (Math.imul(seed, 1103515245) + 12345) >>> 0; return (seed >>> 8) % n }
    const until = Date.now() + seconds * 1000
    let done = 0, bytes = 0, resets = 0, active = 0
    // Not process.exit: under load node sometimes hangs in it forever (nodejs/node#64274).
    const fail = text => { console.log('no match:', text); process.kill(process.pid, 'SIGKILL') }
    const one = async () => {
        const mode = random(20) === 0 ? 2 : random(2)
        const size = [1, 100, 5000, 200000, 5000000][random(5)] + random(1000)
        const pause = random(4) === 0
        const sent = crypto.createHash('md5'), got = crypto.createHash('md5')
        let received = 0, at = 0
        const socket = net.connect({ host, port: +port, allowHalfOpen: true })
        // A stuck connection names itself: without its port nobody can tell later which side it is stuck on.
        const stuck = setTimeout(() => fail(`stands still for a minute: port ${socket.localPort}, mode ${mode}, sent ${at} of ${size}, received ${received}`), 60000)
        const finished = new Promise(resolve => {
            socket.on('error', error => resolve(error.code))
            socket.on('end', () => resolve('end'))
        })
        socket.on('data', data => {
            got.update(data); received += data.length
            if (pause && random(10) === 0) { socket.pause(); setTimeout(() => socket.resume(), random(30)) }
        })
        while (at < size) {
            const part = crypto.randomBytes(Math.min(size - at, 1 + random(300000)))
            if (at === 0) part[0] = mode
            sent.update(part); at += part.length
            if (!socket.write(part)) await Promise.race([new Promise(r => socket.once('drain', r)), finished])
            if (socket.destroyed) break
            if (random(8) === 0) await new Promise(r => setTimeout(r, random(20)))
        }
        socket.end()
        const slow = new Promise(r => setTimeout(r, 20000, 'too long').unref())
        const result = await Promise.race([finished, slow])
        if (mode === 2) {
            if (result === 'too long') fail('the break did not arrive')
            resets++
        } else if (result !== 'end' || received !== size || sent.digest('hex') !== got.digest('hex')) {
            fail(`${result}, mode ${mode}, sent ${size}, received ${received}`)
        }
        done++; bytes += received
        clearTimeout(stuck)
        socket.destroy()
    }
    const packets = async () => {
        const udp = dgram.createSocket('udp4'), waiting = new Map()
        let lost = 0, count = 0
        udp.on('message', data => {
            const key = data.readUInt32LE(0)
            const own = waiting.get(key)
            if (own && !own.equals(data)) fail(`UDP, ${own.length} bytes`)
            waiting.delete(key)
        })
        while (Date.now() < until) {
            // Several at once: Linux joins the pieces of neighboring datagrams side by side and must not mix them up.
            for (let left = 1 + random(6); left > 0; left--) {
                const data = crypto.randomBytes(4 + [10, 1400, 4000, 9000][random(4)])
                waiting.set(data.readUInt32LE(0), data); count++
                udp.send(data, +port + 1, host)
            }
            await new Promise(r => setTimeout(r, 5))
        }
        await new Promise(r => setTimeout(r, 500))
        udp.close()
        return [count, waiting.size]
    }
    // The pause is needed so that the Mac does not run out of free ports.
    const worker = async () => { while (Date.now() < until) { await one(); await new Promise(r => setTimeout(r, 60)) } }
    Promise.all([packets(), ...Array.from({ length: 24 }, worker)]).then(([[count, lost]]) => {
        console.log(`match: ${done} connections, ${resets} breaks, ${Math.round(bytes / 2 ** 20)} MB, UDP ${count}, lost ${lost}`)
        if (lost > count / 20) process.exitCode = 1
    })
}
