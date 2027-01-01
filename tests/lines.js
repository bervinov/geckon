// Group changes: new lines are visible while the file is still open.

// A log on the Mac that a program keeps open and adds to. The macOS service tells about it only when it is closed, and
// the program in the container has to see every line at once, as on Linux.
// In the container: node lines.js watch FOLDER. On the Mac: node lines.js write FOLDER LINES COMMAND to run the former.
const fs = require('fs'), { spawn } = require('child_process');
const [role, folder, count, ...command] = process.argv.slice(2), file = folder + '/log';
const sleep = ms => new Promise(done => setTimeout(done, ms));

function watch() {
    fs.watch(file, () => console.log(fs.readFileSync(file, 'utf8').trim().split('\n').pop()));
    console.log('ready');
}

async function write() {
    const log = fs.openSync(file, 'w'), late = [];
    let seen = '';
    const program = spawn(command[0], command.slice(1), { stdio: ['ignore', 'pipe', 'inherit'] });
    program.stdout.on('data', data => { seen = String(data).trim().split('\n').pop(); });
    while (!seen) await sleep(50);
    for (let i = 1; i <= count; i++) {
        fs.writeSync(log, `line ${i}\n`);
        for (const end = performance.now() + 1000; seen !== `line ${i}` && performance.now() < end;) await sleep(5);
        if (seen !== `line ${i}`) late.push(i);
        await sleep(200);
    }
    program.kill();
    console.log(late.length ? `did not arrive within a second: ${late.join(' ')}` : `match, ${count} lines`);
}

role === 'watch' ? watch() : write();
