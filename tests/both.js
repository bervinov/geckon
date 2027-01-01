// The group changes: a container and a program on the Mac edit one file, and not a single edit goes unnoticed.

// Linux keeps a file in memory while it changes it itself, and learns about edits by others from the count of macOS. The file is
// divided into pieces of 512 bytes: the container writes the even ones, the Mac the odd ones, so they share the pages. After each
// edit the Mac sometimes gives the file its old time back and says that it has written. From then on the container has to see it.
// In a container: node both.js watch FOLDER. On the Mac: node both.js edit FOLDER SECONDS COMMAND that starts the former.
const fs = require('fs'), { spawn } = require('child_process');
const [role, folder, seconds, ...command] = process.argv.slice(2), path = folder + '/both';
const PIECE = 512, PIECES = 256;
const random = below => Math.floor(Math.random() * below), text = number => String(number).padEnd(PIECE);

function watch() {
    const file = fs.openSync(path, 'r+'), written = Array(PIECES).fill(0), seen = Buffer.alloc(PIECE);
    let number = 1, checks = 0, lost = 0, rest = '';
    const read = (from, piece) => { fs.readSync(from, seen, 0, PIECE, piece * PIECE); return Number(seen.toString()); };
    const check = piece => {
        const again = fs.openSync(path, 'r');
        for (const from of [file, again]) if (++checks && read(from, piece) < written[piece]) lost++;
        fs.closeSync(again);
    };
    const own = () => {
        const piece = random(PIECES / 2) * 2;
        fs.writeSync(file, text(++number), piece * PIECE);
        written[piece] = number;
        check(piece);
    };
    process.stdin.on('data', data => {
        const lines = (rest + data).split('\n');
        rest = lines.pop();
        for (const line of lines) {
            const [piece, number] = line.split(' ').map(Number);
            written[piece] = number;
            check(piece);
            for (let i = random(4); i > 0; i--) own();
        }
    });
    process.stdin.on('end', () => {
        written.forEach((_, piece) => check(piece));
        console.log(lost ? `lost ${lost} of ${checks}` : `match, ${checks} checks`);
        process.exit(lost ? 1 : 0);
    });
    console.log('ready');
}

async function edit() {
    fs.writeFileSync(path, text(1).repeat(PIECES));
    const file = fs.openSync(path, 'r+');
    const program = spawn(command[0], command.slice(1), { stdio: ['pipe', 'pipe', 'inherit'] });
    program.stdout.on('data', data => process.stdout.write(String(data).replace('ready\n', '')));
    await new Promise(ready => program.stdout.once('data', ready));
    const end = Date.now() + seconds * 1000;
    for (let number = 2; Date.now() < end; number++) {
        const piece = random(PIECES / 2) * 2 + 1, { atime, mtime } = fs.fstatSync(file);
        fs.writeSync(file, text(number), piece * PIECE);
        if (number % 3 === 0) fs.futimesSync(file, atime, mtime);
        program.stdin.write(`${piece} ${number}\n`);
        await new Promise(done => setTimeout(done, random(3)));
    }
    program.stdin.end();
}

role === 'watch' ? watch() : edit();
