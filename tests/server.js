// Programs for tests/server.sh: a site, its visitors and a mail server. node server.js ROLE ...
const http = require("http"), https = require("https"), net = require("net"), tls = require("tls");
const [role, ...rest] = process.argv.slice(2);
const print = (...words) => console.log(...words);
const SERVER = process.env.SERVER ?? "127.0.0.1"; // where visitors come
const web = port => (port === "443" ? https : http);

const roles = {
  // Everything it knows is only in memory: after a restart it would count from one again.
  site() {
    const ballast = Array.from({ length: +process.env.BALLAST || 0 }, () => require("crypto").randomBytes(1 << 20));
    const born = Date.now();
    let count = 0;
    const server = http.createServer((request, response) => {
      if (request.url === "/headers") return response.end(JSON.stringify(request.headers));
      if (request.url === "/stream") return response.write("begin\n"); // and nothing more
      if (request.url === "/long") return response.end(Buffer.alloc(30 << 20, "geckon"));
      if (request.url === "/size") {
        let size = 0;
        request.on("data", part => (size += part.length)).on("end", () => response.end(`${size}`));
        return;
      }
      let sum = 0;
      if (request.url === "/all") for (const part of ballast) for (let i = 0; i < part.length; i += 4096) sum += part[i];
      if (request.url !== "/slow") return response.end(`${++count} ${born}`);
      // Two seconds long it needs a little more of its memory every moment, as if the disk were slow.
      const more = (left, part = left % ballast.length) => {
        sum += ballast[part][left * 4096 % (1 << 20)];
        left ? setTimeout(more, 5, left - 1) : response.end(`${++count} ${born}`);
      };
      more(400);
    });
    server.on("upgrade", (request, socket) => {
      socket.write("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n");
      socket.on("data", part => socket.write(part)).on("error", () => {});
    });
    server.keepAliveTimeout = 0; // it does not end silent connections by itself
    server.listen(3000, "::");
    process.on("SIGTERM", () => {
      const memory = require("fs").readFileSync("/sys/fs/cgroup/memory.current", "utf8");
      print("goodbye, MB in memory:", Math.round(memory / 1048576));
      setTimeout(process.exit, 1000 * (process.env.LINGER || 0), 0);
    });
  },

  // From which address visitors come: the rules of Docker may put another one there on the way.
  from() {
    const server = net.createServer(client => (print(client.remoteAddress), process.exit()));
    server.listen(0, "0.0.0.0", () => net.connect(server.address().port, SERVER));
  },

  // One request: the code, how many milliseconds the whole answer took, and its text.
  ask(port, host, path = "/", ...headers) {
    const secureContext = tls.createSecureContext(); // reads a long list of authorities, and the site has nothing to do with that
    const began = process.hrtime.bigint();
    const say = (...words) => print(...words.slice(0, 1), Math.round(Number(process.hrtime.bigint() - began) / 1e6), ...words.slice(1));
    const given = Object.fromEntries(headers.map(header => header.split("=")));
    web(port)
      .get({ host: SERVER, port, path, agent: false, secureContext, headers: { host, ...given } }, response => {
        let text = "";
        response.on("data", part => (text += part)).on("end", () => say(response.statusCode, response.headers.location ?? text.trim()));
      })
      .setTimeout(10000, function () { this.destroy(Object.assign(new Error(), { code: "SILENCE" })); })
      .on("error", error => say(error.code));
  },

  // A long answer that must come whole and unchanged.
  download(port, host) {
    web(port).get({ host: SERVER, port, path: "/long", agent: false, headers: { host } }, response => {
      const parts = [];
      response.on("data", part => parts.push(part)).on("end", () => {
        print(response.statusCode, Buffer.concat(parts).equals(Buffer.alloc(30 << 20, "geckon")) ? "whole" : "changed");
      });
    });
  },

  // A handshake that asks for this name, and nothing after it: whose certificate has come, and until when it is good.
  handshake(servername) {
    const socket = tls.connect({ host: SERVER, port: 443, servername, rejectUnauthorized: false }, () => {
      const { subjectaltname, valid_to } = socket.getPeerCertificate();
      print(subjectaltname, new Date(valid_to) < new Date() ? "expired" : "good");
      setTimeout(process.exit, 1000);
    });
    socket.on("error", error => print("nothing:", error.code));
  },

  // Several requests to different sites on one connection, as another web server in front sends them.
  many(port, ...hosts) {
    const [first] = hosts;
    const agent = new (web(port).Agent)({ keepAlive: true, maxSockets: 1 });
    const used = new Set();
    const next = () => {
      const host = hosts.shift();
      if (!host) return print("connections", used.size), process.exit(); // it should be one
      const request = web(port).get({ host: SERVER, port, agent, servername: first, headers: { host } }, response => {
        let text = "";
        response.on("data", part => (text += part)).on("end", () => (print(response.statusCode, text), setImmediate(next)));
      });
      request.on("socket", socket => used.add(socket.localPort)).on("error", error => (print(error.code), next()));
    };
    next();
  },

  // So many visitors at once. Each gets its answer and stays, and when all of them have one, they leave together.
  crowd(port, host, count) {
    const secureContext = tls.createSecureContext(), place = { host: SERVER, port, servername: host, secureContext };
    let [left, answers] = [+count, 0];
    const next = () => {
      if (left-- < 1) return;
      const client = (port === "443" ? tls : net).connect(place, () => client.write(`GET / HTTP/1.1\r\nHost: ${host}\r\n\r\n`));
      client.on("error", error => (print(error.code), process.exit())).once("data", part => {
        answers += String(part).startsWith("HTTP/1.1 200");
        answers < count ? next() : (print(answers), process.exit());
      });
    };
    for (let i = 0; i < 50; i++) next();
  },

  // A visitor that stays: "stream" waits for the end of a long answer, "socket" has a WebSocket open, "silent" has got its
  // answer and keeps the connection for later, as browsers do.
  stay(port, host, kind) {
    const headers = kind === "socket" ? { host, connection: "Upgrade", upgrade: "websocket" } : { host };
    const agent = new (web(port).Agent)({ keepAlive: true });
    const request = web(port).get({ host: SERVER, port, path: kind === "stream" ? "/stream" : "/", agent, headers });
    request.on("socket", socket => socket.on("close", () => print("closed")));
    request.on("response", response => response.on("data", () => print("open")).on("error", () => {}));
    request.on("upgrade", (response, socket) => {
      print("open");
      socket.on("data", part => print("echo", String(part))).on("error", () => {});
      process.on("SIGUSR2", () => socket.write("hello"));
    });
    request.on("error", error => print(error.code));
    setInterval(() => {}, 1e6);
  },

  // Uploads this many megabytes.
  upload(port, host, size) {
    const request = web(port).request({ host: SERVER, port, path: "/size", method: "POST", agent: false, headers: { host } }, response =>
      response.on("data", part => print(response.statusCode, String(part))));
    request.end(Buffer.alloc(size << 20));
  },

  // Another server, a name leads there by mistake. It thinks for three seconds and does not know this page.
  elsewhere() {
    http.createServer((request, response) => {
      print("asked", request.headers.host);
      setTimeout(() => response.writeHead(404).end(), 3000);
    }).listen(80);
  },

  // Another program that has taken this port, up to the signal USR2.
  hold(port) {
    const server = net.createServer().listen(port, SERVER, () => print("held"));
    process.on("SIGUSR2", () => server.close());
    setInterval(() => {}, 1000);
  },

  // Somebody else's mail server.
  mail() {
    net.createServer(client => client.on("error", () => {}).write("* OK ready\r\n")).listen(28443);
    net.createServer(client => client.on("error", () => {}).on("data", () => client.end("221 bye\r\n")).write("220 ready\r\n")).listen(28425);
  },
  // Waits for letters.
  reader: host => net.connect(28443, host).on("data", () => print("connected")),
  // Sends a letter every few seconds.
  sender: host => setInterval(() => net.connect(28425, host, function () { this.write("QUIT\r\n"); }).on("error", () => {}).resume(), 3000),
};
// A visitor that gets no answer leaves after half a minute, or the whole check would wait with it.
if (/^(from|download|handshake|many|crowd|upload)$/.test(role)) setTimeout(() => (print("SILENCE"), process.exit()), 30000).unref();
roles[role](...rest);
