// Group changes: the last edit of a file is not lost.

// Several edits of one file on the Mac in a row. The program in the container behaves like chokidar (Vite, nodemon):
// it misses a notice that comes within 50 ms of the previous one. Meanwhile the file is read all the time.
// When the edits are over, the program must know the last contents.
// In a container: node twice.js watch FOLDER. On the Mac: node twice.js edit FOLDER SECONDS COMMAND to start the first.
const fs = require('fs'), { spawn } = require('child_process');
const [role, folder, seconds, ...command] = process.argv.slice(2), file = folder + '/file';
const sleep = ms => new Promise(done => setTimeout(done, ms)), now = () => performance.now();

function watch() {
    let noticed = 0;
    fs.watch(folder, () => {
        if (now() - noticed < 50) return;
        noticed = now();
        console.log(fs.readFileSync(file, 'utf8'));
    });
    setInterval(() => fs.readFileSync(file), 1);
    console.log('ready');
}

async function edit() {
    fs.writeFileSync(file, 'start');
    let seen = '', rounds = 0, lost = 0, text;
    const program = spawn(command[0], command.slice(1), { stdio: ['ignore', 'pipe', 'inherit'] });
    program.stdout.on('data', data => { seen = String(data).trim().split('\n').pop(); });
    while (!seen) await sleep(50);
    for (const end = now() + seconds * 1000; now() < end; rounds++) {
        for (let i = 0; i < 2 + rounds % 3; i++) {
            await sleep(Math.random() * 60);
            fs.writeFileSync(file, text = `edit ${rounds}.${i}`);
        }
        await sleep(300);
        if (seen !== text) lost++;
    }
    program.kill();
    console.log(lost ? `lost ${lost} of ${rounds}` : `match, ${rounds} series`);
}

role === 'watch' ? watch() : edit();
