// Group idle: a tab with a WebSocket does not keep a project awake.

// A server for an open tab: answers a check of the link, as Next.js does, and real messages.
const http = require('http'), { createHash } = require('crypto')
const frame = text => Buffer.concat([Buffer.from([0x81, text.length]), Buffer.from(text)])
http.createServer((_, answer) => answer.end('ok')).on('upgrade', (request, socket) => {
  const accept = createHash('sha1').update(request.headers['sec-websocket-key'] + '258EAFA5-E914-47DA-95CA-C5AB0DC85B11').digest('base64')
  socket.write(`HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${accept}\r\n\r\n`)
  socket.on('error', () => {}).on('data', data => {
    while (data.length >= 6) {
      const size = data[1] & 127, key = data.subarray(2, 6)
      const text = data.subarray(6, 6 + size).map((byte, i) => byte ^ key[i % 4]).toString()
      socket.write(frame(text.includes('ping') ? '{"type":"pong"}' : '{"type":"saved"}'))
      data = data.subarray(6 + size)
    }
  })
}).listen(80)
