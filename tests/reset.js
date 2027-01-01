// Group network: the last data survives when a connection breaks.

// The last data before a break: a client in a container sends it and closes without reading the greeting,
// so Linux sends RST. The program on the Mac must receive everything, even if it starts reading later.
// reset.js server PORT CONNECTIONS BYTES PAUSE_MS | reset.js client ADDRESS PORT CONNECTIONS BYTES PAUSE_MS [end]: close own side first
// reset.js hasty PORT BYTES: answers at once and closes without reading anything (the client is hasty.py)
const fs = require("fs"), net = require("net"), [mode, ...args] = process.argv.slice(2);
const wait = ms => new Promise(done => setTimeout(done, ms));
if (mode === "server") {
  const [port, count, bytes, pause] = args.map(Number);
  let whole = 0, left = count;
  const end = () => { console.log(whole); process.exit(); };
  net.createServer({ pauseOnConnect: true }, async s => {
    let size = 0;
    s.on("error", () => {}); s.on("data", d => size += d.length); s.pause();
    s.on("close", () => { whole += size === bytes; if (--left === 0) end(); });
    s.write("hello"); await wait(pause); s.resume();
  }).listen(port, "127.0.0.1");
  setTimeout(end, 30000);
} else if (mode === "hasty") {
  net.createServer({ pauseOnConnect: true }, s => { s.on("error", () => {}); s.write(Buffer.alloc(+args[1], 120)); s.destroy(); }).listen(+args[0]);
} else {
  const [port, count, bytes, pause] = args.slice(1).map(Number);
  let left = count;
  const refused = {}; // the program on the Mac was not listening, or the Mac ran out of ports: no data is lost by this
  process.on("exit", () => { if (Object.keys(refused).length) console.log("     did not connect:", refused); });
  // What is still in Linux's own queue is dropped by Linux when the connection breaks. We test geckon, so wait until geckon has accepted everything.
  const accepted = async s => {
    const own = new RegExp(`:${s.localPort.toString(16).toUpperCase().padStart(4, "0")} \\S+ .. 00000000:`);
    for (let i = 0; i < 500 && !own.test(fs.readFileSync("/proc/net/tcp", "latin1")); i++) await wait(20);
  };
  const one = () => {
    if (left-- <= 0) return;
    const s = net.connect(port, args[0], async () => {
      await wait(100); // the greeting has already come and was left unread
      s[args[5] || "write"](Buffer.alloc(bytes, 120), async () => { if (pause) { await wait(pause / 2); await accepted(s); } s.destroy(); });
    });
    s.pause(); s.on("error", e => { if (e.syscall === "connect") refused[e.code] = (refused[e.code] || 0) + 1; }); s.on("close", one);
  };
  for (let i = 0; i < 16; i++) one();
}
