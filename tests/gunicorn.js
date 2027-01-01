// Group sleep: the first request after a long sleep is not refused.

// A program that a long sleep harms in two ways at once. Like a server on actix-web (Meilisearch), it takes the time
// from its own memory. After waking it catches up bit by bit, and until then it thinks that a new client went silent
// long ago. Like gunicorn with UvicornWorker, its main process kills a worker that gave no sign, and the worker does
// not give it right after waking. The answer has the number of the worker.
const cluster = require("cluster"), fs = require("fs"), http = require("http"), sign = "/tmp/sign"
process.title = cluster.isPrimary ? "gunicorn: master" : "gunicorn: worker"
if (cluster.isPrimary) {
    cluster.schedulingPolicy = cluster.SCHED_NONE // the worker accepts connections itself
    let worker = cluster.fork()
    cluster.on("exit", () => worker = cluster.fork())
    setInterval(() => fs.existsSync(sign) && Date.now() - fs.statSync(sign).mtimeMs > 3000 && worker.process.kill("SIGKILL"), 100)
} else {
    let now = Date.now(), ticks = 0
    const busy = till => { while (Date.now() < till); }
    const catchUp = () => { now = Math.min(now + 500, Date.now()); if (Date.now() - now > 500) { busy(Date.now() + 1); setImmediate(catchUp) } }
    setInterval(catchUp, 500)
    setInterval(() => ticks++ % 10 || fs.writeFileSync(sign, ""), 100)
    http.createServer((_, answer) => {
        answer.statusCode = Date.now() - now > 2000 ? 408 : 200
        setTimeout(() => answer.end(String(process.pid)), 200)
    }).listen(80)
}
