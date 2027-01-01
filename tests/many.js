// Group changes: not one edit out of thousands is lost.

// Thousands of files change on the Mac at once, as with git checkout. A program in a container must learn about each.
// In a container: node many.js watch FOLDER. On the Mac: node many.js edit FOLDER COUNT COMMAND that starts the first.
const fs = require('fs'), { spawn } = require('child_process');
const [role, folder, count, ...command] = process.argv.slice(2);
const sleep = ms => new Promise(done => setTimeout(done, ms));

function watch() {
    fs.watch(folder, (_, name) => console.log(name));
}

async function edit() {
    const names = Array.from({ length: +count }, (_, i) => `f${i}`), heard = new Set(), lost = [];
    const program = spawn(command[0], command.slice(1), { stdio: ['ignore', 'pipe', 'inherit'] });
    let rest = '';
    program.stdout.on('data', data => {
        const lines = (rest + data).split('\n');
        rest = lines.pop();
        lines.forEach(name => heard.add(name));
    });
    while (!heard.has('start')) { // watching begins when the container is already running
        fs.writeFileSync(folder + '/start', String(Math.random()));
        await sleep(100);
    }
    for (const what of ['created', 'changed']) {
        heard.clear();
        names.forEach(name => fs.writeFileSync(`${folder}/${name}`, what));
        for (let i = 0; i < 100 && names.some(name => !heard.has(name)); i++) await sleep(100);
        const missed = names.filter(name => !heard.has(name)).length;
        if (missed) lost.push(`${what} ${count}, did not hear about ${missed}`);
    }
    program.kill();
    console.log(lost.join('; ') || `match, ${count} files`);
}

role === 'watch' ? watch() : edit();
