// Group proxy: the check goes to the internet through this program.

// A company proxy that reads https too: node proxy.js <port> <folder>. The folder has its certificate authority,
// ca.pem and ca.key, and the log that the proxy writes, a line per request. openssl issues certificates of sites on
// the fly. Only the proxy itself has the site wiki.example, over both http and https: the Mac knows no such name.
const http = require('http'), tls = require('tls'), fs = require('fs'), { execFileSync } = require('child_process')
const [port, folder] = process.argv.slice(2), issued = {}, own = 'wiki.example'
const openssl = (...options) => execFileSync('/usr/bin/openssl', options, { stdio: 'pipe', cwd: folder })
const log = line => fs.appendFileSync(`${folder}/log`, `${line}\n`)
function issue(name) {
    const file = `site${Object.keys(issued).length}`
    fs.writeFileSync(`${folder}/${file}.ext`, `subjectAltName=DNS:${name}\nextendedKeyUsage=serverAuth\n`)
    openssl('req', '-new', '-newkey', 'rsa:2048', '-nodes', '-keyout', `${file}.key`, '-subj', '/CN=site', '-out', `${file}.csr`)
    openssl('x509', '-req', '-in', `${file}.csr`, '-CA', 'ca.pem', '-CAkey', 'ca.key', '-set_serial', `${Date.now()}`, '-days', '30', '-extfile', `${file}.ext`, '-out', `${file}.pem`)
    return tls.createSecureContext({ key: fs.readFileSync(`${folder}/${file}.key`), cert: fs.readFileSync(`${folder}/${file}.pem`) })
}
const server = http.createServer((request, response) => {
    log(`${request.method} ${request.url}`)
    if (request.headers.host === own) return response.end('wiki')
    const sent = http.request(request.url, { method: request.method, headers: request.headers }, answer => {
        response.writeHead(answer.statusCode, answer.headers)
        answer.pipe(response)
    })
    sent.on('error', () => response.destroy())
    request.pipe(sent)
})
server.on('connect', (request, socket) => {
    const [host, port] = request.url.split(':')
    log(`CONNECT ${request.url}`)
    socket.write('HTTP/1.1 200 Connection established\r\n\r\n')
    const client = new tls.TLSSocket(socket, { isServer: true, secureContext: issued[host] ??= issue(host) })
    if (host === own) return server.emit('connection', client)
    const site = tls.connect({ host, port, servername: host })
    client.on('error', () => site.destroy()).pipe(site)
    site.on('error', () => client.destroy()).pipe(client)
})
// At start the clock of the virtual machine is up to a second slow: a certificate issued just now fails the first download.
issued['cdn.alpinelinux.org'] = issue('cdn.alpinelinux.org')
server.listen(port, '127.0.0.1')
