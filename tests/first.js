// Group changes: an edit is seen even if it is made right after a program has begun to watch the file.

// A program in the container reads a file, begins to watch it or its folder and says that it is ready. That very moment the
// file is edited on the Mac. On Linux the program would always hear about such an edit.
// In the container: node first.js watch FOLDER. On the Mac: node first.js edit FOLDER TIMES COMMAND to run the former.
const fs = require('fs'), { spawn } = require('child_process'), readline = require('readline');
const [role, folder, count, ...command] = process.argv.slice(2);

function watch() {
    readline.createInterface({ input: process.stdin }).on('line', number => {
        const dir = `${folder}/${number}`, file = `${dir}/file`, read = () => fs.readFileSync(file, 'utf8');
        const before = read();
        const eye = fs.watch(number % 2 ? dir : file, () => {
            const now = read();
            if (now === before || !now) return; // empty: on the Mac it has been cleared, but not written yet
            console.log(now);
            eye.close();
        });
        console.log('ready');
    });
    console.log('ready');
}

async function edit() {
    const program = spawn(command[0], command.slice(1), { stdio: ['pipe', 'pipe', 'inherit'] });
    const lines = readline.createInterface({ input: program.stdout })[Symbol.asyncIterator]();
    const said = async () => (await Promise.race([lines.next(), new Promise(done => setTimeout(done, 1000, {}))])).value;
    await lines.next();
    let seen = 0;
    for (; seen < count; seen++) {
        const file = `${folder}/${seen}/file`;
        fs.mkdirSync(`${folder}/${seen}`);
        fs.writeFileSync(file, 'before');
        program.stdin.write(`${seen}\n`);
        if (await said() !== 'ready') break;
        fs.writeFileSync(file, `after ${seen}`);
        if (await said() !== `after ${seen}`) break;
    }
    program.kill();
    console.log(seen == count ? `match, ${count} times` : `did not see edit ${seen} within a second, watched the ${seen % 2 ? 'folder' : 'file'}`);
    process.exit();
}

role === 'watch' ? watch() : edit();
