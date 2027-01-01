// Group memory: no page of memory is given to two owners.

// Ten threads take memory three times and check it: every page has a word that no other page has.
// A page that the kernel gave to two of them, or gave out not empty, shows at once. The argument is MB per thread.
const { Worker, isMainThread, workerData } = require("worker_threads");
const size = 4 << 20, page = 4096 / 8;
if (isMainThread) {
    const megabytes = +process.argv[2] || 200;
    const round = number => Promise.all([...Array(10).keys()].map(i => new Promise(done => {
        new Worker(__filename, { workerData: { who: BigInt(number * 10 + i + 1), chunks: megabytes / 4 } }).on("message", done).on("error", e => done(`${e}`));
    })));
    (async () => {
        const wrong = [];
        for (let number = 0; number < 3; number++) wrong.push(...await round(number));
        console.log(`threads ${wrong.length}, wrong pages ${wrong.reduce((a, b) => a + b)}`);
    })();
} else {
    const chunks = Array.from({ length: workerData.chunks }, () => new BigUint64Array(Buffer.allocUnsafeSlow(size).buffer));
    const word = (chunk, i) => (workerData.who << 40n) | BigInt(chunk * (size / 8) + i + 1);
    let wrong = 0;
    chunks.forEach((all, chunk) => { for (let i = 0; i < all.length; i += page) { if (all[i] || all[i + page - 1]) wrong++; all[i] = all[i + page - 1] = word(chunk, i); } });
    chunks.forEach((all, chunk) => { for (let i = 0; i < all.length; i += page) if (all[i] !== word(chunk, i) || all[i + page - 1] !== word(chunk, i)) wrong++; });
    require("worker_threads").parentPort.postMessage(wrong);
}
