// One program adds a large piece to a file, another one reads the former end of it at the same moment. Then cat reads the file
// through sendfile, that is right from the memory of Linux, and has to get what was added and not zeros.
// node grow.js FILE [how many times]
const fs = require('fs');
const { spawnSync } = require('child_process');
const { Worker, isMainThread, workerData } = require('worker_threads');

const wait = (us) => { for (const end = process.hrtime.bigint() + BigInt(us * 1000); process.hrtime.bigint() < end;); };

if (!isMainThread) {
    const { path, turn } = workerData;
    const file = fs.openSync(path, 'r');
    const byte = Buffer.alloc(1);
    for (let seen = 0; ; seen++) {
        while (Atomics.load(turn, 0) === seen);
        wait((seen * 37) % 400);
        fs.readSync(file, byte, 0, 1, Atomics.load(turn, 2) - 1);
        Atomics.store(turn, 1, seen + 1);
    }
}

const [, , path, times = 300] = process.argv;
const turn = new Int32Array(new SharedArrayBuffer(12));
const piece = Buffer.alloc(1 << 20, 'x');
new Worker(__filename, { workerData: { path, turn } }).on('online', () => {
    let lost = 0;
    for (let i = 0; i < times; i++) {
        // The former end is in the middle of a page that is not in the memory of Linux yet.
        const from = (1 + (i % 8)) * 65536 + 1 + ((i * 7919) % 4000);
        const file = fs.openSync(path, 'r+');
        fs.ftruncateSync(file, 0);
        fs.ftruncateSync(file, from);
        Atomics.store(turn, 2, from);
        Atomics.add(turn, 0, 1);
        fs.writeSync(file, piece, 0, piece.length, from);
        while (Atomics.load(turn, 1) <= i);
        const seen = spawnSync('cat', { stdio: [file, 'pipe', 'inherit'], maxBuffer: 1 << 24 }).stdout;
        if (!seen.subarray(from).equals(piece)) lost++;
        fs.closeSync(file);
    }
    console.log(`added ${times}, lost ${lost}`);
    process.exit(lost ? 1 : 0);
});
