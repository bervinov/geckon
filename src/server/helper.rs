//! What a project needs from Linux to fall asleep and to wake up. On the Mac geckon-ctl and geckon-helper do this inside the
//! virtual machine (see guest), here the server itself is Linux. The commands and the answers are the same.

use std::{
    collections::HashMap,
    fmt::Write as _,
    fs,
    io::ErrorKind,
    sync::Mutex,
    thread::sleep,
    time::{Duration, Instant},
};

use crate::{
    Result,
    cgroup::Group,
    clock::always,
    connections::flows,
    fill::{fill, fill_while},
    home::Home,
    process::{Stat, command, signal, stat},
    system::{available, tight},
    threads::{lock, spawn},
};

/// What the programs used a moment ago stays in memory: on waking they would read that from the disk page by page.
const KEEP: u64 = 8 << 20;
/// Memory goes out in small portions: one already begun does not notice a wake-up and would take from a working container.
const PORTION: u64 = 16 << 20;
/// How long a portion may take. On a slow disk they get smaller, down to a megabyte.
const MOMENT: Duration = Duration::from_millis(100);
/// The main processes of gunicorn that we have stopped, and when each of them was started.
static STOPPED: Mutex<Vec<(u32, u64)>> = Mutex::new(Vec::new());
/// The mark on a container whose main process is among them.
const GUARDED: &str = "guarded";
/// The memory of projects goes out one after another: nobody waits for this, and the disk is there for the others too.
static TURN: Mutex<()> = Mutex::new(());

pub struct Helper;

impl Helper {
    pub fn new(_: &Home) -> Self {
        Helper
    }

    /// The command wake. No: somebody is still frozen, or this is another command. We do not thaw them past Docker as on the
    /// Mac, where runc is ours: the usual one would refuse to wake a container that is awake already, and Docker would take it
    /// for paused from then on.
    pub fn ask(&self, command: &str, _: Duration) -> Result<bool> {
        let Some(ids) = command.strip_prefix("wake ") else { return Ok(false) };
        let groups: Vec<Group> = ids.split_whitespace().filter_map(Group::find).collect();
        let awake = !groups.iter().any(Group::frozen);
        if awake {
            let same = groups.clone();
            spawn(move || hurry(same));
            come_round(&groups);
        }
        Ok(awake)
    }
}

pub fn control(home: &Home, command: &str) -> Result<String> {
    let (command, ids) = command.split_once(' ').unwrap_or((command, ""));
    let groups = || ids.split_whitespace().filter_map(|id| Some((id, Group::find(id)?)));
    match command {
        "guard" => groups().for_each(|(_, group)| guard(group)),
        "reclaim" => {
            let _turn = lock(&TURN);
            groups().filter(|(_, group)| group.frozen()).for_each(|(_, group)| reclaim(home, &group));
        }
        "fill" => groups().for_each(|(_, group)| fill(&group)),
        _ => return Ok(look(&groups().collect::<Vec<_>>(), command == "look")),
    }
    Ok(String::new())
}

/// Pushes out the memory of a frozen container.
fn reclaim(home: &Home, group: &Group) {
    // A swap limit (memswap_limit) is meant for work, not for sleep, so it is lifted while the memory goes out.
    group.lift("memory.swap.max", "max");
    let (mut failed, mut portion) = (false, PORTION);
    while group.frozen() && tight(home).is_none() {
        let size = group.number("memory.current").unwrap_or(0).saturating_sub(KEEP);
        if size <= 1 << 20 {
            break;
        }
        let begin = Instant::now();
        let gone = push(group, size.min(portion));
        portion = if begin.elapsed() > MOMENT { portion / 2 } else { portion * 2 }.clamp(1 << 20, PORTION);
        // While the rest is still on its way to the disk, Linux refuses. We wait for that and ask again.
        if gone {
            failed = false;
        } else if failed && group.line("memory.stat", "file_writeback") == Some(0) {
            break;
        } else {
            failed = true;
            sleep(Duration::from_millis(500));
        }
    }
    group.put_back("memory.swap.max");
}

/// Linux before 5.19 has no memory.reclaim. There the same happens when the limit memory.high goes down.
fn push(group: &Group, size: u64) -> bool {
    match group.write("memory.reclaim", size) {
        Err(error) if error.kind() == ErrorKind::NotFound => {
            let current = || group.number("memory.current").unwrap_or(0);
            let before = current();
            group.lift("memory.high", &before.saturating_sub(size).to_string());
            group.put_back("memory.high"); // at once: a container that wakes up must not run into it
            current() + size / 8 < before
        }
        result => result.is_ok(),
    }
}

/// Puts in order what a geckon that was killed has left behind.
pub fn mend(group: &Group) {
    ["memory.swap.max", "memory.high"].iter().for_each(|limit| group.put_back(limit));
    if let Some(pids) = group.marked(GUARDED) {
        pids.split(' ').filter_map(|pid| pid.parse().ok()).for_each(|pid| signal(pid, libc::SIGCONT));
        group.unmark(GUARDED);
    }
}

/// The main process of gunicorn kills workers that gave no sign for 30 seconds, and that is everyone who slept. It must wake
/// later than they do, so we send SIGSTOP to it while it is frozen: that works before the program makes a single step. It
/// carries on three seconds after the project wakes, no matter who woke the project.
fn guard(group: Group) {
    let programs: HashMap<u32, Stat> = group.programs().into_iter().filter_map(|pid| Some((pid, stat(&pid.to_string())?))).collect();
    let parents: HashMap<u32, u32> =
        programs.iter().filter(|(pid, _)| serves(&command(**pid))).map(|(&pid, stat)| (pid, stat.parent)).collect();
    // The main one is the one that has workers and is not a worker itself.
    let main = |pid: &u32| parents.values().any(|parent| parent == pid) && !parents.contains_key(&parents[pid]);
    let stopped: Vec<(u32, u64)> = parents.keys().filter(|pid| main(pid)).map(|pid| (*pid, programs[pid].born)).collect();
    if stopped.is_empty() {
        return;
    }
    group.mark(GUARDED, &stopped.iter().map(|(pid, _)| pid.to_string()).collect::<Vec<_>>().join(" "));
    lock(&STOPPED).extend(&stopped);
    stopped.iter().for_each(|&(pid, _)| signal(pid, libc::SIGSTOP));
    spawn(move || {
        while group.frozen() {
            while group.frozen() {
                sleep(Duration::from_secs(1));
            }
            sleep(Duration::from_secs(3));
        }
        group.unmark(GUARDED);
        go_on(|one| stopped.contains(one));
    });
}

/// Whether this is a process of gunicorn, by its command.
fn serves(command: &str) -> bool {
    let name = command.split(' ').next().unwrap_or_default().rsplit('/').next().unwrap_or_default();
    ["python", "pypy", "gunicorn:"].iter().any(|start| name.starts_with(start)) && command.contains("gunicorn")
}

fn go_on(which: impl Fn(&(u32, u64)) -> bool) {
    lock(&STOPPED).retain(|one| {
        let ours = which(one);
        // The number could have gone to another program by now.
        if ours && stat(&one.0.to_string()).is_some_and(|stat| stat.born == one.1) {
            signal(one.0, libc::SIGCONT);
        }
        !ours
    });
}

/// geckon is leaving, and everyone is awake already: there will be nobody to do this later.
pub fn leave(ids: &str) {
    let _turn = lock(&TURN); // the one whose memory was going out has its limits back now
    // Docker is about to stop all containers: somebody stops or restarts it, or the whole server is shutting down.
    let jobs = std::process::Command::new("systemctl").args(["list-jobs", "docker.service"]).output();
    if jobs.is_ok_and(|output| String::from_utf8_lossy(&output.stdout).contains("docker.service")) {
        fill_all(ids);
    }
    if !lock(&STOPPED).is_empty() {
        sleep(Duration::from_secs(3));
        go_on(|_| true);
    }
}

/// Brings back from swap whatever there is room for, beginning with the smallest.
fn fill_all(ids: &str) {
    let begin = Instant::now();
    let size = |group: &Group| group.number("memory.swap.current").unwrap_or(0);
    let mut groups: Vec<Group> = ids.split_whitespace().filter_map(Group::find).collect();
    groups.sort_by_key(size);
    // systemd waits for us for a minute and a half.
    for group in groups.iter().take_while(|_| begin.elapsed() < Duration::from_secs(30)) {
        if size(group) < available() / 2 {
            fill(group);
        }
    }
}

/// Programs read their memory back in small pieces and wait for each one. If somebody does nothing else for a whole second after
/// waking, the disk is slow or much is needed, and we bring the rest before they ask. The memory of others stays in the swap.
fn hurry(groups: Vec<Group>) {
    // memory.stat counts the waits too, but it may be two seconds late.
    let waits = |group: &Group| group.programs().iter().filter_map(|pid| stat(&pid.to_string())).map(|stat| stat.waits).sum();
    let mut list: Vec<(u64, u8, Group)> = groups.into_iter().map(|group| (waits(&group), 0, group)).collect();
    // For a minute: the first visitor may open another page.
    for _ in 0..600 {
        sleep(Duration::from_millis(100));
        list.retain_mut(|(before, slow, group)| {
            let now = waits(group);
            *slow = if now > *before { *slow + 1 } else { 0 };
            *before = now;
            if *slow == 10 && group.number("memory.swap.current").unwrap_or(0) < available() / 2 {
                fill_while(group, &|| !group.frozen());
            }
            *slow < 10 && !group.frozen()
        });
        if list.is_empty() {
            return;
        }
    }
}

/// A process that had something to do right after the thaw.
struct Waking {
    pid: u32,
    /// How many times in a row we have seen all its threads asleep.
    calm: u8,
    /// How long it had worked by the thaw, in hundredths of a second.
    worked: Option<u64>,
    /// How long it has only waited for files since then.
    waited: Duration,
}

impl Waking {
    /// Whether it has to come round yet: some thread runs or is about to (R), or waits for the disk (D). A process that has
    /// worked and waited for files for 0.3 s is just busy. Its own memory does not count: what went to the disk has to come
    /// back first, however slow the disk is. A thread that waits for its memory is not in a system call.
    fn busy(&mut self, passed: Duration, thaw: u64) -> bool {
        let pid = self.pid;
        let (mut works, mut files) = (false, false);
        for thread in fs::read_dir(format!("/proc/{pid}/task")).into_iter().flatten().flatten() {
            let thread = thread.file_name();
            let who = format!("{pid}/task/{}", thread.to_string_lossy());
            match stat(&who).map_or(b'X', |stat| stat.state) {
                b'D' if fs::read(format!("/proc/{who}/syscall")).is_ok_and(|call| call.first().is_some_and(u8::is_ascii_digit)) => {
                    files = true
                }
                b'R' | b'D' => {
                    works = true;
                    break;
                }
                _ => {}
            }
        }
        let Some(stat) = (works || files).then(|| stat(&pid.to_string())).flatten() else { return false };
        if stat.born >= thaw {
            return false; // it is new and has not slept
        }
        let worked = *self.worked.get_or_insert(stat.worked);
        if !works {
            self.waited += passed;
        }
        Duration::from_millis((stat.worked - worked) * 10) + self.waited < Duration::from_millis(300)
    }
}

/// A program that wakes up finds that much of what it was waiting for is overdue. It has to deal with that first and then see
/// its new clients: otherwise it would think that they have been silent all this time. It has come round when all its threads
/// are asleep again. All at once, because one that sleeps may be waiting for another that is still at work, and twice in a
/// row, because we do not see them all in the same moment.
fn come_round(groups: &[Group]) {
    let thaw = always().as_millis() as u64 / 10; // in the units of /proc
    let begin = Instant::now();
    let programs = groups.iter().flat_map(Group::programs);
    let mut list: Vec<Waking> = programs.map(|pid| Waking { pid, calm: 0, worked: None, waited: Duration::ZERO }).collect();
    list.retain_mut(|process| process.busy(Duration::ZERO, thaw));
    let mut before = begin;
    while !list.is_empty() && begin.elapsed() < Duration::from_secs(3) {
        sleep(Duration::from_micros(300));
        let passed = before.elapsed();
        before = Instant::now();
        list.retain_mut(|process| {
            process.calm = if process.busy(passed, thaw) { 0 } else { process.calm + 1 };
            process.calm < 2
        });
    }
}

/// What containers are busy with, for src/idle.rs: "cpu id ticks memory swap", "run id command", "net from to port" and the same
/// with "was" for connections that have closed.
/// usage asks only for "cpu": the command of a sleeping program would have to come back from the disk to be read.
fn look(groups: &[(&str, Group)], all: bool) -> String {
    let mut text = String::new();
    for (id, group) in groups {
        let programs: HashMap<u32, Stat> = group.programs().into_iter().filter_map(|pid| Some((pid, stat(&pid.to_string())?))).collect();
        let main = main(&programs, always().as_millis() as u64 / 10);
        let mut ticks = main.iter().map(|(_, ticks)| ticks).sum();
        // Docker and systemd inside a container put the programs into groups further down, and nobody is left in the group of
        // the container itself. Then the time of the whole group counts.
        if programs.is_empty() {
            ticks = group.line("cpu.stat", "usage_usec").unwrap_or(0) / 10_000;
        }
        // Without the file cache, as in docker stats.
        let memory = group.number("memory.current").unwrap_or(0).saturating_sub(group.line("memory.stat", "inactive_file").unwrap_or(0));
        let _ = writeln!(text, "cpu {id} {ticks} {memory} {}", group.number("memory.swap.current").unwrap_or(0));
        if all {
            main.iter().for_each(|&(pid, _)| _ = writeln!(text, "run {id} {}", command(pid)));
        }
    }
    if all {
        let groups: Vec<&Group> = groups.iter().map(|(_, group)| group).collect();
        for (kind, flows) in ["net", "was"].iter().zip(flows(&groups)) {
            flows.iter().for_each(|(from, to, port)| _ = writeln!(text, "{kind} {from} {to} {port}"));
        }
    }
    text + "ok\n"
}

/// The main process of a container and all its children, and how much CPU time each has taken. Docker starts healthchecks next to it,
/// and they do not count as work. But none of them lives for two minutes. What does was started with docker exec, and it counts too,
/// less these two minutes, or all of its time would come at once. `now` and the time are in hundredths of a second.
fn main(programs: &HashMap<u32, Stat>, now: u64) -> Vec<(u32, u64)> {
    let outside = |stat: &Stat| !programs.contains_key(&stat.parent);
    // The main one is the oldest of those started from outside.
    let init = programs.iter().filter(|(_, stat)| outside(stat)).min_by_key(|(pid, stat)| (stat.born, **pid)).map(|(&pid, _)| pid);
    let time = |(&pid, program): (&u32, &Stat)| {
        let mut first = pid;
        while Some(first) != init && !outside(&programs[&first]) {
            first = programs[&first].parent;
        }
        let age = now.saturating_sub(programs[&first].born);
        let ticks = if Some(first) == init { program.ticks } else { program.ticks * age.checked_sub(12_000)? / age };
        Some((pid, ticks))
    };
    let mut own: Vec<_> = programs.iter().filter_map(time).collect();
    own.sort();
    own
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_healthcheck_is_not_work() {
        let stat = |parent, born| Stat { state: b'S', parent, waits: 0, worked: 0, ticks: 1000, born };
        let programs = HashMap::from([(10, stat(1, 5)), (11, stat(10, 6)), (12, stat(11, 7)), (20, stat(1, 9)), (21, stat(20, 9))]);
        assert_eq!(main(&programs, 11_000), [(10, 1000), (11, 1000), (12, 1000)]);
        let later = [(10, 1000), (11, 1000), (12, 1000), (20, 500), (21, 500)];
        assert_eq!(main(&programs, 24_009), later, "this is not a healthcheck any more");
        assert_eq!(main(&HashMap::new(), 24_009), []);
    }

    #[test]
    fn gunicorn_by_its_command() {
        for command in ["/usr/local/bin/python3.12 /usr/local/bin/gunicorn app:app", "gunicorn: master [app]", "pypy3 -m gunicorn app"] {
            assert!(serves(command), "{command}");
        }
        for command in ["sh -c gunicorn app:app", "/usr/bin/python3 app.py", "nginx: worker process", ""] {
            assert!(!serves(command), "{command}");
        }
    }
}
