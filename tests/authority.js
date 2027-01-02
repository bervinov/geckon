// A certificate authority for tests/server.sh, instead of Let's Encrypt: node authority.js FOLDER. It speaks ACME (RFC 8555) on
// https://localhost:28490/directory, checks everything that the standard tells an authority to check, and is as fussy as a real
// one. What it does is in its output, one line for each event. Whoever trusts it needs FOLDER/authority.pem. How it behaves
// depends on the name of the site:
//
//   refused.*  gets no certificate                 limited.*  has got too many of them already and may ask again in two hours
//   unseen.*   leads to another server, as the authority sees it      mixed.*  gets a certificate for another name
//   behind.*   gets one that is nearly over, as if the clock of the authority were 80 days behind
//   slow.*     has to wait for its certificate for five seconds, and whoever asks first after that hears that it is out of order
//
// node authority.js FOLDER NAME FROM UNTIL prints a certificate with its key, as geckon keeps them. The dates are in days from now.
const { createHash, createPrivateKey, createPublicKey, generateKeyPairSync, randomBytes, sign, verify } = require("crypto");
const fs = require("fs"), http = require("http"), https = require("https");
const [folder, ...old] = process.argv.slice(2);
const HERE = "https://localhost:28490", DAY = 86400_000;
const print = (...words) => console.log(...words);

// DER, as much of it as certificates need.
const der = (kind, ...parts) => {
  const body = Buffer.concat(parts);
  const size = body.length < 128 ? [body.length] : body.length < 256 ? [0x81, body.length] : [0x82, body.length >> 8, body.length & 255];
  return Buffer.concat([Buffer.from([kind, ...size]), body]);
};
const split = data => {
  let size = data[1], from = 2;
  if (size > 127) for (from += size & 127, size = 0; size === 0; ) size = data.readUIntBE(2, from - 2);
  if (data.length < from + size) throw "it is cut short";
  return { kind: data[0], whole: data.subarray(0, from + size), value: data.subarray(from, from + size), rest: data.subarray(from + size) };
};
const all = data => (data.length ? [split(data)].flatMap(one => [one, ...all(one.rest)]) : []);
const bytes = (...list) => Buffer.from(list);
const SHA256 = der(0x30, bytes(6, 8, 0x2a, 0x86, 0x48, 0xce, 0x3d, 4, 3, 2));
const SITES = bytes(6, 3, 0x55, 0x1d, 17), CA = bytes(6, 3, 0x55, 0x1d, 19);
const named = text => der(0x30, ...(text ? [der(0x31, der(0x30, bytes(6, 3, 0x55, 4, 3), der(12, Buffer.from(text))))] : []));
const time = at => der(23, Buffer.from(new Date(at).toISOString().replace(/^..|[-:T]|\..*/g, "") + "Z"));
const pem = (kind, data) => `-----BEGIN ${kind}-----\n${data.toString("base64").match(/.{1,64}/g).join("\n")}\n-----END ${kind}-----\n`;

const fresh = () => generateKeyPairSync("ec", { namedCurve: "P-256" }).privateKey.export({ type: "pkcs8", format: "pem" });
const spki = key => createPublicKey(key).export({ type: "spki", format: "der" });
// Those that sign. The next start takes the same keys: who has trusted the first one trusts the second one too.
const signer = (name, file = `${folder}/${name}.key`) => {
  if (!fs.existsSync(file)) fs.writeFileSync(file, fresh());
  return { name, key: createPrivateKey(fs.readFileSync(file)) };
};
const root = signer("authority"), between = signer("between");
// `key` is whose certificate it is. Without sites this is an authority too. The dates are in milliseconds.
const certificate = (by, name, key, sites, from, until) => {
  const extension = sites
    ? der(0x30, SITES, der(4, der(0x30, ...sites.map(site => der(0x82, Buffer.from(site))))))
    : der(0x30, CA, bytes(1, 1, 255), der(4, der(0x30, bytes(1, 1, 255))));
  const serial = Buffer.concat([bytes(0x40), randomBytes(15)]);
  const term = der(0x30, time(from), time(until)), version = bytes(0xa0, 3, 2, 1, 2);
  const body = der(0x30, version, der(2, serial), SHA256, named(by.name), term, named(name), key, der(0xa3, der(0x30, extension)));
  return der(0x30, body, SHA256, der(3, bytes(0), sign("sha256", body, by.key)));
};
const chain = (key, sites, from, until) => {
  const above = certificate(root, between.name, spki(between.key), null, Date.now() - DAY, Date.now() + 365 * DAY);
  return pem("CERTIFICATE", certificate(between, "", key, sites, from, until)) + pem("CERTIFICATE", above);
};

// The names and the key from a request for a certificate (PKCS #10).
const asked = data => {
  const [body, , signature] = all(split(data).value);
  const [version, , key, wishes] = all(body.value);
  if (!version.value.equals(bytes(0)) || wishes?.kind !== 0xa0) throw "it is not a request for a certificate";
  const owner = createPublicKey({ key: key.whole, format: "der", type: "spki" });
  if (!verify("sha256", body.whole, owner, signature.value.subarray(1))) throw "its signature is wrong";
  const [, values] = all(split(wishes.value).value);
  const extensions = all(split(values.value).value).map(one => all(one.value));
  const [, list] = extensions.find(([kind]) => kind.whole.equals(SITES));
  return { key: key.whole, sites: all(split(list.value).value).map(one => one.value.toString()) };
};

function serve() {
  const now = Date.now(), nonces = new Set(), accounts = new Map(), orders = new Map();
  let count = 0;
  const nonce = () => { const one = randomBytes(16).toString("base64url"); nonces.add(one); return one; };
  const stop = (status, type, detail, wait) => { throw { status, wait, body: { type: `urn:ietf:params:acme:error:${type}`, detail } }; };
  const problem = (type, detail) => ({ type: `urn:ietf:params:acme:error:${type}`, detail, status: 403 });

  // Comes to the site as Let's Encrypt does: over http, to port 80. All names lead to this machine.
  const look = (order, key) => {
    const [, account] = [...accounts].find(([url]) => url === order.account);
    const { crv, kty, x, y } = account.jwk;
    const proof = `${order.token}.${createHash("sha256").update(JSON.stringify({ crv, kty, x, y })).digest("base64url")}`;
    const path = `/.well-known/acme-challenge/${order.token}`;
    const done = why => {
      order.error = why && problem("unauthorized", `127.0.0.1: Invalid response from http://${order.name}${path}: ${why}`);
      order.checked = why ? "invalid" : "valid";
      order.status = why ? "invalid" : "ready";
      print(why ? "failed" : "checked", order.name);
    };
    if (order.name.startsWith("unseen.")) return done("404");
    http.get({ host: "127.0.0.1", port: 80, path, agent: false, headers: { host: order.name } }, response => {
      const { statusCode: status } = response;
      let text = "";
      response.on("data", part => (text += part)).on("end", () => done(status !== 200 ? status : text.trim() !== proof && `"${text}"`));
    }).on("error", error => done(error.code));
  };

  const show = order => ({
    status: order.status, expires: new Date(now + 7 * DAY).toISOString(), identifiers: [{ type: "dns", value: order.name }],
    authorizations: [`${HERE}/check/${order.id}`], finalize: `${HERE}/finish/${order.id}`,
    ...(order.status === "valid" && { certificate: `${HERE}/certificate/${order.id}` }), ...(order.error && { error: order.error }),
  });
  const challenge = ({ id, token, checked: status, error }) =>
    ({ type: "http-01", url: `${HERE}/answer/${id}`, token, status, ...(error && { error }) });

  const pages = {
    account({ jwk, body }) {
      const known = [...accounts].find(([, one]) => one.jwk.x === jwk.x && one.jwk.y === jwk.y);
      if (known) return { status: 200, place: known[0], body: { status: "valid", contact: known[1].contact } };
      if (body.termsOfServiceAgreed !== true) stop(403, "userActionRequired", "Terms of service have changed");
      if (!body.contact?.every(one => /^mailto:[^@ ]+@[^@ ]+$/.test(one))) stop(400, "invalidContact", "This is not an address");
      const url = `${HERE}/person/${accounts.size + 1}`;
      accounts.set(url, { jwk, contact: body.contact });
      print("account", body.contact.join());
      return { status: 201, place: url, body: { status: "valid", contact: body.contact } };
    },
    person({ account, body }) {
      if (body?.contact) print("account", (accounts.get(account).contact = body.contact).join());
      return { body: { status: "valid", contact: accounts.get(account).contact } };
    },
    order({ account, body }) {
      const [{ type, value: name }, ...more] = body.identifiers;
      if (type !== "dns" || more.length) stop(400, "malformed", "One name is enough");
      if (name.startsWith("refused.")) stop(400, "rejectedIdentifier", `The authority\n will not issue for "${name}"`);
      if (name.startsWith("limited.")) stop(429, "rateLimited", `too many certificates (5) already issued for "${name}"`, 7200);
      const id = `${orders.size + 1}`, token = randomBytes(32).toString("base64url");
      const order = { id, name, account, token, status: "pending", checked: "pending" };
      orders.set(order.id, order);
      print("order", name);
      return { status: 201, place: `${HERE}/order/${order.id}`, body: show(order) };
    },
    check: ({ order }) => ({
      body: {
        identifier: { type: "dns", value: order.name }, status: order.checked, expires: new Date(now + 7 * DAY).toISOString(),
        challenges: [{ type: "dns-01", url: `${HERE}/none`, token: "x", status: "pending" }, challenge(order)],
      },
    }),
    answer({ order, body, jwk }) {
      if (JSON.stringify(body) !== "{}") stop(400, "malformed", "The answer to a challenge is an empty object");
      if (order.checked === "pending" && !order.looking) setTimeout(look, (order.looking = 300), order);
      return { body: challenge(order) };
    },
    finish({ order, body }) {
      if (order.status !== "ready") stop(403, "orderNotReady", `Order's status ("${order.status}") is not acceptable for finalization`);
      try {
        order.request = asked(Buffer.from(body.csr, "base64url"));
      } catch (error) {
        stop(400, "badCSR", `Error parsing certificate request: ${error}`);
      }
      if (order.request.sites.join() !== order.name) stop(400, "badCSR", "The request is for another name");
      const own = spki({ key: accounts.get(order.account).jwk, format: "jwk" });
      if (order.request.key.equals(own)) stop(400, "badCSR", "This is the key of the account");
      order.status = "processing";
      print("processing", order.name);
      setTimeout(() => {
        const from = Date.now() - (order.name.startsWith("behind.") ? 80 * DAY : 3600_000), until = from + 90 * DAY;
        order.chain = chain(order.request.key, [order.name.replace(/^mixed/, "other")], from, until);
        order.status = "valid";
        order.tired = order.name.startsWith("slow.");
        print("issued", order.name);
        print("until", order.name, new Date(until).toISOString().slice(0, 10));
      }, order.name.startsWith("slow.") ? 5000 : 300);
      return { place: `${HERE}/order/${order.id}`, body: show(order) };
    },
    certificate: ({ order }) => (print("taken", order.name), { type: "application/pem-certificate-chain", text: order.chain }),
  };

  const page = (url, method, type, text) => {
    const [, kind, id] = url.split("/");
    if (kind === "directory" && method === "GET") {
      const pages = { newNonce: "nonce", newAccount: "account", newOrder: "order", revokeCert: "revoke", keyChange: "key" };
      const places = Object.fromEntries(Object.entries(pages).map(([name, page]) => [name, `${HERE}/${page}`]));
      return { body: { ...places, meta: { termsOfService: `${HERE}/terms` } } };
    }
    if (kind === "nonce" && method !== "POST") return { status: method === "HEAD" ? 200 : 204, text: "" };
    if (method !== "POST") stop(405, "malformed", "Method not allowed");
    if (type !== "application/jose+json") stop(415, "malformed", "Invalid Content-Type header on POST");
    const { protected: head, payload, signature, ...others } = JSON.parse(text);
    const odd = [head, payload, signature].some(one => /[^\w-]/.test(one)) || Object.keys(others).length;
    if (odd) stop(400, "malformed", "Parse error reading JWS");
    const { alg, nonce: given, url: signed, jwk, kid } = JSON.parse(Buffer.from(head, "base64url"));
    if (alg !== "ES256" || !jwk === !kid || !!jwk !== (kind === "account")) stop(400, "malformed", "Wrong header of the JWS");
    // A real one forgets them too when it is restarted, and so every third one is refused here.
    if (!nonces.delete(given) || ++count % 3 === 0) stop(400, "badNonce", "JWS has an invalid anti-replay nonce");
    if (signed !== HERE + url) stop(400, "malformed", `JWS header parameter 'url' incorrect: ${signed}`);
    if (kid && !accounts.has(kid)) stop(400, "accountDoesNotExist", `Account "${kid}" not found`);
    const key = createPublicKey({ key: jwk ?? accounts.get(kid).jwk, format: "jwk" });
    const words = Buffer.from(`${head}.${payload}`), own = Buffer.from(signature, "base64url");
    if (!verify("sha256", words, { key, dsaEncoding: "ieee-p1363" }, own)) stop(400, "malformed", "JWS verification error");
    const order = orders.get(id);
    if (kind === "order" && order?.tired) stop(503, "serverInternal", "Out of order", (order.tired = undefined));
    if (kind === "order" && id) return order ? { body: show(order) } : stop(404, "malformed", "No order for this ID");
    if (order && order.account !== kid) stop(403, "unauthorized", "This is somebody else's order");
    if (!pages[kind] || (id && !order && kind !== "person")) stop(404, "malformed", "Page not found");
    return pages[kind]({ account: kid, jwk, order, body: payload ? JSON.parse(Buffer.from(payload, "base64url")) : undefined });
  };

  const key = fresh();
  const itself = certificate(root, root.name, spki(root.key), null, now - DAY, now + 365 * DAY);
  fs.writeFileSync(`${folder}/authority.pem`, pem("CERTIFICATE", itself));
  const options = { key, cert: chain(spki(key), ["localhost"], now - DAY, now + 90 * DAY) };
  https.createServer(options, (request, response) => {
    let text = "";
    request.on("data", part => (text += part)).on("end", () => {
      let answer;
      try {
        answer = page(request.url, request.method, request.headers["content-type"], text);
      } catch (error) {
        if (!error.body) print("trouble", request.url, error);
        answer = { type: "application/problem+json", status: 500, body: problem("serverInternal", `${error}`), ...error };
        if (error.body && !error.body.type.endsWith("badNonce")) print("refused", request.url, error.body.detail);
      }
      if (!request.headers["user-agent"]) print("trouble: a request without User-Agent");
      response.writeHead(answer.status ?? 200, {
        "content-type": answer.type ?? "application/json", "replay-nonce": nonce(), "cache-control": "no-store",
        ...(answer.place && { location: answer.place }), ...(answer.wait && { "retry-after": answer.wait }),
      });
      response.end(answer.text ?? JSON.stringify(answer.body));
    });
  }).listen(28490, "localhost", () => print("ready"));
}

if (old.length) {
  const [name, from, until] = old, key = fresh();
  process.stdout.write(key + chain(spki(key), [name], Date.now() + from * DAY, Date.now() + until * DAY));
} else serve();
