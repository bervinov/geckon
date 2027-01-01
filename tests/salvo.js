// Group docker: eight processes of a site that got a request each at the same moment do not wait for each other.

// Our Linux brings brief work together on one CPU (pick_cpu in geckon_idle.c). That is wrong for whoever is busy for a millisecond: they
// would answer one after another. Linux itself says how long a process has stood in line while another one had the CPU, so a busy Mac
// does not count. In a container: node salvo.js serve PORT PROCESSES. On the Mac: node salvo.js ask PORT PROCESSES TIMES.
const net = require('net'), { fork } = require('child_process');
const [role, port, many, rounds] = process.argv.slice(2), sleep = ms => new Promise(done => setTimeout(done, ms));

if (role === 'serve') {
    for (let i = 0; i < many; i++) fork(__filename, ['work', +port + i]);
} else if (role === 'work') {
    const waited = () => Number(require('fs').readFileSync('/proc/self/schedstat', 'utf8').split(' ')[1]) / 1000;
    let before = waited();
    net.createServer({ noDelay: true }, socket => socket.on('data', () => {
        for (const from = process.cpuUsage(); process.cpuUsage(from).user < 1000;);
        const now = waited();
        socket.write(`${now - before}\n`);
        before = now;
    }).on('error', () => {})).listen(port, () => console.log('ready'));
} else {
    const all = [...Array(+many).keys()], sockets = all.map(i => net.connect({ port: +port + i, host: '127.0.0.1', noDelay: true }));
    (async () => {
        let sum = 0;
        for (let round = -5; round < rounds; round++) { // the first five warm it up
            await sleep(15);
            const answers = sockets.map(socket => new Promise(done => socket.once('data', data => done(Number(data)))));
            for (const socket of sockets) socket.write('?');
            for (const answer of await Promise.all(answers)) if (round >= 0) sum += answer;
        }
        const mean = Math.round(sum / rounds / many);
        console.log(mean < 60 ? 'apart' : `waited in line for ${mean} µs each`);
        console.error(`in line for a CPU: ${mean} µs of 1000`);
        process.exit();
    })();
}
