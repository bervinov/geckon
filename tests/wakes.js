// Group docker: not one wake-up between threads is lost.

// Two threads wake each other through a futex after random pauses: the processor still looks out for a call, or already
// sleeps, or is just going to sleep. A lost call shows at once: the waiting one wakes up on its own after two seconds.
const { Worker, isMainThread, workerData } = require("worker_threads");
const words = new Int32Array(isMainThread ? new SharedArrayBuffer(16) : workerData), rounds = 4000, [mine, other] = isMainThread ? [0, 1] : [1, 0];
let lost = 0, seed = isMainThread ? 7 : 11;
const pause = () => {
    seed = (seed * 1103515245 + 12345) % 2147483648;
    const how = seed % 5, us = (seed >> 8) % 400, end = process.hrtime.bigint() + BigInt(us * 250);
    if (how === 1) while (process.hrtime.bigint() < end);
    if (how === 2) Atomics.wait(words, 2, 0, us / 1000);
};
const call = round => { Atomics.store(words, other, round); Atomics.notify(words, other, 1); };
if (isMainThread) new Worker(__filename, { workerData: words.buffer });
for (let round = 1; round <= rounds; round++) {
    if (isMainThread) { pause(); call(round); }
    for (let was; (was = Atomics.load(words, mine)) < round;) if (Atomics.wait(words, mine, was, 2000) === "timed-out" && Atomics.load(words, mine) >= round) lost++;
    if (!isMainThread) { pause(); call(round); }
}
if (isMainThread) console.log(`${rounds * 2} calls, ${lost} lost`); else if (lost) console.log(`${lost} lost`);
