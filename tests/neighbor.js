// Neighbors on a bridge hand TCP to each other past the network cards (guest/modules/kernel.patch, 29). But a rule of iptables inside
// the container has to stop a connection that has begun, and without the rule it goes on from the same place.
// node neighbor.js NEIGHBOR PORT: the neighbor (network.js server) returns all that it is sent. Needs iptables and NET_ADMIN.
const { execSync } = require('child_process');
const net = require('net');

const [, , host, port] = process.argv;
const rule = (what) => execSync(`iptables ${what} INPUT -p tcp --sport ${port} -j DROP`);
const wait = (ms) => new Promise((done) => setTimeout(done, ms));
const period = 65521; // a prime number: a shift by a page or by a whole frame would not match
const sent = Buffer.from({ length: period * 5 }, (_, i) => (i % period) * 31 >> 3);
sent[0] = 0; // the first byte tells the server what to do

let got = 0, wrong = 0;
const socket = net.connect(port, host, async () => {
    const write = () => { while (socket.write(sent.subarray(period, period * 2))); };
    socket.write(sent.subarray(0, period));
    write();
    socket.on('drain', write);
    await wait(500);
    const before = got;
    rule('-I');
    await wait(200);
    const stopped = got;
    await wait(500);
    const still = got === stopped;
    rule('-D');
    await wait(3000);
    console.log(before ? 'runs' : 'stands', still ? 'stands' : 'runs', got > stopped ? 'runs' : 'stands', `errors ${wrong}`);
    process.exit();
});
socket.on('data', (data) => {
    for (let at = 0; at < data.length;) {
        const from = (got + at) % period, size = Math.min(period - from, data.length - at);
        const first = got + at < period ? 0 : period;
        if (data.compare(sent, first + from, first + from + size, at, at + size)) wrong++;
        at += size;
    }
    got += data.length;
});
socket.on('error', (error) => { console.log(error.code); process.exit(1); });
