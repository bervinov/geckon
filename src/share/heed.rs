//! Files whose edits programs in containers wait for.
//!
//! Usually FSEvents tells about an edit on the Mac, and that is the macOS service fseventsd. It waits until the
//! file is closed and 10 ms more, and sometimes it is late by seconds or falls silent for all programs at once.
//! So the driver tells us about every file and every folder that a program asks to watch (inotify_add_watch), and
//! we look there ourselves: the macOS kernel puts a kqueue event right during the write, with nobody in between.
//!
//! The event of a folder says nothing about edits of its files, so we open an eye on each of them too. Which names
//! have come and gone in it is seen when we read it again. What the container itself changes, Linux knows without us.
//!
//! A separate thread opens the eyes while the program already goes on, so a file may be edited before its eye is open. That is why
//! a request remembers what the file was like, and the files of a folder are judged by time: what is newer than the request is news.

use std::{cmp::Reverse, collections::BinaryHeap, sync::mpsc::Receiver, time::SystemTime};

use super::*;

/// What an eye has seen.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Sight {
    /// The file is being written to.
    Written,
    /// Another file was put in its place, or it is gone.
    Replaced,
    /// A file has appeared, and it may still be written to.
    Appeared,
    /// Something else has appeared, vanished or was renamed.
    Moved,
    /// Nothing has happened: the file was like this when we began to watch it.
    Seen(State),
}

/// What shows that a file has changed: its number, time, size and how many times it was written to.
pub type State = (u64, i64, i64, u64, u32);

pub fn state(path: &CStr) -> Option<State> {
    let writes = writes(path); // the count first: a write between the questions is not lost, it gives one more notice
    let st = Place::Path(path).stat().ok()?;
    Some((st.st_ino, st.st_mtime, st.st_mtime_nsec, st.st_size as u64, writes))
}

type At = (usize, u64);
type Text = Box<[u8]>;

/// When a program asked to watch: by the clock macOS stamps files with, and how many such requests there have been.
#[derive(Clone, Copy)]
struct Moment {
    time: Duration,
    number: u32,
}

static REQUESTS: AtomicU32 = AtomicU32::new(0);

pub(super) fn requests() -> u32 {
    REQUESTS.load(SeqCst)
}

/// Has anybody asked to watch anything at all? Usually nobody has, and then there is no need for the lock.
pub(super) fn any() -> bool {
    requests() > 0
}

impl Moment {
    fn now() -> Moment {
        let number = REQUESTS.fetch_add(1, SeqCst) + 1;
        Moment { time: SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default(), number }
    }
}

/// A folder that is watched.
struct Folder {
    path: PathBuf,
    /// If it has more names, we do not watch it at all: the macOS service will tell about such a folder.
    most: usize,
    /// When we were asked to watch it, if it has not been read yet.
    asked: Option<Moment>,
    /// Names and numbers of the files as we saw them last time.
    names: HashMap<Text, u64>,
    /// Grows when the container itself changes names in the folder.
    own: u64,
    /// Surprises while the container changed names too: file number and when seen. If it did this, it will say so soon.
    doubtful: HashMap<Text, (u64, u64)>,
    /// What the container itself has created and no eye is on yet. Only in a folder where `only_wakes`.
    fresh: HashSet<Text>,
    /// It is already decided to read such a folder again, see `rest`.
    resting: bool,
}

impl Folder {
    /// No program waits for edits here, they only wake a sleeping project. A container that changes names is not asleep.
    fn only_wakes(&self) -> bool {
        self.most <= FEW_CHILDREN
    }

    /// The container has changed names in such a folder. An eye on each new file would cost it a sixth of the time in
    /// which it creates the file, so we read the folder again later, once for all. Returns whether to ask for that.
    fn rest(&mut self) -> bool {
        !std::mem::replace(&mut self.resting, true)
    }
}

struct Watched {
    path: Arc<Path>,
    /// The request was to watch the file itself, not its folder.
    alone: bool,
}

#[derive(Default)]
struct Heeded {
    folders: HashMap<At, Folder>,
    files: HashMap<At, Watched>,
}

/// While it is held, call nothing in `Share` and tell nobody: the order of locks is described at `Share`.
static HEEDED: LazyLock<Mutex<Heeded>> = LazyLock::new(Default::default);
/// The setting quick_edits=off: we leave everything to the macOS service, as before.
static OFF: AtomicBool = AtomicBool::new(false);

pub fn turn_off() {
    OFF.store(true, SeqCst);
    keep_looking(); // otherwise only the next request from Linux would tell about an edit, and Linux trusts what it remembers for an hour
}

/// The mark of a file or folder whose contents are not on this Mac.
pub(super) const DATALESS: u32 = 0x4000_0000;
const MOST_CHILDREN: usize = 10_000;
/// In a folder mounted into a container that nobody watches: its edits only wake a sleeping project.
const FEW_CHILDREN: usize = 500;
/// A folder where a lot changes is not read again more often than this, after long work we rest three times as long.
const BREATH: Duration = Duration::from_millis(2);
const MOST_REST: Duration = Duration::from_millis(100);
/// The container itself changes names here. An edit on the Mac could merge with its own, but rarely, so we check later.
const OWN_PACE: Duration = Duration::from_millis(20);
/// The same where edits only wake a sleeping project.
pub(super) const IDLE_PACE: Duration = Duration::from_millis(if cfg!(test) { 300 } else { 1000 });
/// The file was deleted, but may be written anew in a moment: some programs and git save this way.
const RETURNS: [u64; 5] = [0, 5, 20, 100, 500];
/// The folder cannot be read, say, no descriptors are left. For now the macOS service tells about it, and we try again.
const TROUBLE: Duration = Duration::from_secs(1);

/// How many changes by the container itself go on now: those begun at an even time and at an odd one, separately.
static RUNNING: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
/// This time moves on when everything that began before its last move is over.
static TIME: AtomicU64 = AtomicU64::new(0);

/// The container begins to change something. Returns when that was.
pub(super) fn started() -> u64 {
    loop {
        let time = TIME.load(SeqCst);
        RUNNING[(time % 2) as usize].fetch_add(1, SeqCst);
        if TIME.load(SeqCst) == time {
            return time;
        }
        ended(time); // the time has just moved on
    }
}

pub(super) fn ended(time: u64) {
    RUNNING[(time % 2) as usize].fetch_sub(1, SeqCst);
}

/// Whether everything that went on at this time is over. If so, the container has
/// already said (see `own`) what was its own there. Only the thread `work` asks.
fn is_over(since: u64) -> bool {
    let idle = |time: u64| RUNNING[(time % 2) as usize].load(SeqCst) == 0;
    if TIME.load(SeqCst) == since && idle(since + 1) {
        TIME.store(since + 1, SeqCst);
    }
    let time = TIME.load(SeqCst);
    time > since + 1 || time == since + 1 && idle(since)
}

enum Job {
    /// A program asks to watch a file or a folder: when, how many files in the folder, and what the file was like.
    Asked(At, Moment, usize, Option<State>),
    /// The folder has to be read again: the Mac has changed something in it, or maybe not only the container has.
    Scan(At),
    /// The same, but no later than after this long: it was the container that changed names in it.
    ScanWithin(At, Duration),
    /// The Mac or the container itself has renamed the file.
    Renamed(At),
    Left(At),
    /// The container has created a file in such a folder.
    Child(At, u64, Text),
    /// The file is gone. When to look if it has come back under the same name, and how many times we have looked.
    Gone(Instant, usize, Arc<Path>, usize),
    /// Linux has forgotten the file or the folder, so nobody watches it.
    Forgotten(At),
    #[cfg(test)]
    Stall(Receiver<()>),
}

static JOBS: LazyLock<Sender<Job>> = LazyLock::new(|| {
    let (sender, jobs) = channel();
    spawn(move || work(&jobs));
    sender
});

fn work(jobs: &Receiver<Job>) {
    let (mut later, mut gone) = (HashMap::<At, Instant>::new(), BinaryHeap::<Reverse<(Instant, usize, Arc<Path>, usize)>>::new());
    loop {
        let due = later.values().min().into_iter().chain(gone.peek().map(|Reverse((due, ..))| due)).min();
        let wait = due.map_or(Duration::MAX, |due| due.saturating_duration_since(Instant::now()));
        let first = jobs.recv_timeout(wait).ok();
        let began = Instant::now();
        // There are many events about one folder, and reading it once is enough.
        let mut scans: HashSet<At> = later.extract_if(|_, due| *due <= began).map(|(at, _)| at).collect();
        for job in first.into_iter().chain(jobs.try_iter()) {
            match job {
                Job::Scan(at) => _ = scans.insert(at),
                Job::ScanWithin(at, pace) => {
                    let due = later.entry(at).or_insert(began + pace);
                    *due = (*due).min(began + pace);
                }
                Job::Asked(at, when, most, before) => {
                    let new = SHARES[at.0].get().and_then(|share| begin(share, at.1, when, most, before));
                    WAITING.lock().unwrap().remove(&(at, most));
                    scans.extend(new.map(|()| at));
                }
                Job::Renamed(at) => _ = SHARES[at.0].get().and_then(|share| renamed(share, at.1)),
                Job::Left(at) => _ = SHARES[at.0].get().and_then(|share| left(share, at.1)),
                Job::Child(at, id, name) => _ = SHARES[at.0].get().and_then(|share| child(share, at.1, id, &name)),
                Job::Gone(due, index, path, turn) => gone.push(Reverse((due, index, path, turn))),
                Job::Forgotten(at) => _ = SHARES[at.0].get().map(|share| forgotten(share, at.1)),
                #[cfg(test)]
                Job::Stall(until) => _ = until.recv(),
            }
        }
        while gone.peek().is_some_and(|Reverse((due, ..))| *due <= began) {
            let Some(Reverse((_, index, path, turn))) = gone.pop() else { break };
            SHARES[index].get().and_then(|share| again(share, &path, turn));
        }
        for at in scans {
            later.remove(&at);
            if let Some(pause) = SHARES[at.0].get().and_then(|share| scan(share, at.1)) {
                later.insert(at, Instant::now() + pause);
            }
        }
        let spent = began.elapsed();
        if spent > BREATH {
            sleep((spent * 3).min(MOST_REST));
        }
    }
}

/// The driver says that a program is going to watch this file or folder. The program waits for the answer, and all that
/// changes after it is news to the program.
pub(super) fn asked(index: usize, id: u64) {
    ask(index, id, MOST_CHILDREN);
}

/// Requests whose turn has not come yet. However many times a program asks for the same, one is enough.
static WAITING: LazyLock<Mutex<HashSet<(At, usize)>>> = LazyLock::new(Default::default);

fn ask(index: usize, id: u64, most: usize) {
    if !OFF.load(SeqCst) && WAITING.lock().unwrap().insert(((index, id), most)) {
        let now = Moment::now();
        // We look at once what it was like: it may be edited before the turn of the request comes.
        // On another disk we neither watch nor ask: the network may not answer, and all containers need this thread.
        let key = SHARES[index].get().and_then(|share| Some(share.node(id).ok()?.key).filter(|key| key.dev == share.dev));
        let before = key.and_then(|key| state(Name::new(key, c"").ok()?.path()));
        let _ = JOBS.send(Job::Asked((index, id), now, most, before));
    }
}

/// Folders mounted into containers: an edit there wakes a sleeping project even if nobody watches the files.
pub(super) fn mounted(keys: impl Iterator<Item = Key>) {
    keys.flat_map(holders).for_each(|(share, id)| ask(share.index, id, FEW_CHILDREN));
}

/// The other folders have long had no containers, and there is no need to hold descriptors there.
pub(super) fn only_in(folders: &[&Path]) {
    if !any() {
        return;
    }
    let heeded = HEEDED.lock().unwrap();
    let paths = heeded.folders.iter().map(|(at, folder)| (at, &*folder.path));
    let paths = paths.chain(heeded.files.iter().filter(|(_, file)| file.alone).map(|(at, file)| (at, &*file.path)));
    let unused = paths.filter(|(_, path)| !folders.iter().any(|folder| path.starts_with(folder)));
    unused.for_each(|(at, _)| _ = JOBS.send(Job::Forgotten(*at)));
}

/// The container itself has changed names in a folder, it needs no news of it. `file`: numbers on the Mac and in Linux.
pub(super) fn own(index: usize, dir: u64, name: &CStr, file: Option<(u64, u64)>) {
    if !any() {
        return;
    }
    if let Some((share, (_, id))) = SHARES[index].get().zip(file) {
        share.wrote(id);
    }
    let mut heeded = HEEDED.lock().unwrap();
    let Some(folder) = heeded.folders.get_mut(&(index, dir)) else { return };
    folder.own += 1;
    let name: Text = name.to_bytes().into();
    match file {
        Some((ino, id)) => {
            folder.names.insert(name.clone(), ino);
            if !folder.only_wakes() {
                let _ = JOBS.send(Job::Child((index, dir), id, name));
                return;
            }
            folder.fresh.insert(name);
            if folder.rest() {
                let _ = JOBS.send(Job::ScanWithin((index, dir), IDLE_PACE));
            }
        }
        None => {
            folder.names.remove(&name);
            folder.fresh.remove(&name);
        }
    }
}

/// Do we watch this folder, or are we just about to?
pub(super) fn is_heeded(index: usize, dir: u64) -> bool {
    let at = (index, dir);
    let waits = || [FEW_CHILDREN, MOST_CHILDREN].iter().any(|&most| WAITING.lock().unwrap().contains(&(at, most)));
    any() && (waits() || HEEDED.lock().unwrap().folders.contains_key(&at))
}

pub(super) fn forget(index: usize, id: u64) {
    if !any() {
        return;
    }
    let heeded = HEEDED.lock().unwrap();
    if heeded.files.contains_key(&(index, id)) || heeded.folders.contains_key(&(index, id)) {
        let _ = JOBS.send(Job::Forgotten((index, id)));
    }
}

/// An event about an edit by others. Returns whether this file is watched.
pub(super) fn noticed(index: usize, id: u64, flags: u32) -> bool {
    if !any() {
        return false;
    }
    let heeded = HEEDED.lock().unwrap();
    if heeded.folders.contains_key(&(index, id)) {
        if flags & !libc::NOTE_ATTRIB != 0 {
            let _ = JOBS.send(Job::Scan((index, id)));
        }
        return true;
    }
    let Some(path) = heeded.files.get(&(index, id)).map(|file| file.path.clone()) else { return false };
    drop(heeded);
    if flags & libc::NOTE_DELETE != 0 {
        // `gone` does the rest.
    } else if flags & libc::NOTE_RENAME != 0 {
        let _ = JOBS.send(Job::Renamed((index, id)));
    } else if flags & (libc::NOTE_WRITE | libc::NOTE_EXTEND | libc::NOTE_ATTRIB) != 0 {
        tell(&path, Sight::Written);
    }
    true
}

/// The container itself changes names in the folder, but an edit on the Mac could get into the same event.
pub(super) fn mixed(index: usize, id: u64, flags: u32) {
    if !any() {
        return;
    }
    let mut heeded = HEEDED.lock().unwrap();
    if let Some(folder) = heeded.folders.get_mut(&(index, id)) {
        let idle = folder.only_wakes();
        if !idle || folder.rest() {
            let _ = JOBS.send(Job::ScanWithin((index, id), if idle { IDLE_PACE } else { OWN_PACE }));
        }
    } else if flags & libc::NOTE_RENAME != 0 && heeded.files.contains_key(&(index, id)) {
        let _ = JOBS.send(Job::Left((index, id)));
    }
}

/// The file has fewer names now, usually none. `foreign`: it was not the container that
/// did this. A file in a watched folder is reported when the folder is read again.
pub(super) fn gone(share: &Share, id: u64, foreign: bool) {
    if !any() {
        return;
    }
    let Some(file) = HEEDED.lock().unwrap().files.remove(&(share.index, id)) else { return };
    share.release(id);
    if foreign && file.alone {
        let _ = JOBS.send(Job::Gone(Instant::now(), share.index, file.path, 0));
    }
}

fn tell(path: &Path, sight: Sight) {
    if let Some(tell) = ON_EDIT.get() {
        tell(path, sight);
    }
}

/// Begins to watch. Some(()) if this is a folder and it has to be read.
fn begin(share: &'static Share, id: u64, when: Moment, most: usize, before: Option<State>) -> Option<()> {
    let at = (share.index, id);
    // Before the lock: Share::forget takes these two in the reverse order, and the threads would wait for each other.
    let Spot { key, covered: open, .. } = share.node(id).ok()?;
    if key.dev != share.dev {
        return None; // we do not watch there anyway, and a network disk could stay silent and hold up all projects
    }
    if let Some(folder) = HEEDED.lock().unwrap().folders.get_mut(&at) {
        folder.most = folder.most.max(most);
        // Another folder could be put in place of the one mounted into a container, and the old eye
        // has closed. Or a program waits for edits here now, and not every file has an eye yet.
        return (!open || !folder.only_wakes() && !folder.fresh.is_empty()).then_some(());
    }
    let st = Place::Path(Name::new(key, c"").ok()?.path()).stat().ok()?;
    if st.st_flags & DATALESS != 0 {
        return None; // its contents are in iCloud, there is no need to download them for our sake
    }
    let path = real_path(key)?;
    if ignored(&path) {
        return None;
    }
    match st.st_mode & libc::S_IFMT {
        libc::S_IFREG => {
            let (now, _) = watch(share, id, &path, &st, true)?;
            found(&path, before.filter(|_| !share.wrote_since(id, when)).unwrap_or(now));
        }
        libc::S_IFDIR => {
            let_old_writes_end();
            share.keep_eye(id)?;
            let (names, doubtful, fresh) = (HashMap::new(), HashMap::new(), HashSet::new());
            let folder = Folder { path, most, asked: Some(when), names, own: 0, doubtful, fresh, resting: false };
            HEEDED.lock().unwrap().folders.insert(at, folder);
            return Some(());
        }
        _ => {}
    }
    None
}

/// Opens an eye on the file. Returns what the file was like before that, and when it was last changed if one looks after it.
/// None: it is gone or cannot be watched.
fn watch(share: &'static Share, id: u64, path: &Path, st: &stat, alone: bool) -> Option<(State, Duration)> {
    let at = (share.index, id);
    let before = CString::new(path.as_os_str().as_bytes()).ok().and_then(|path| state(&path));
    let_old_writes_end();
    // Before the eye: the file may be deleted at that very moment, and the news of it has to find the record.
    HEEDED.lock().unwrap().files.insert(at, Watched { path: path.into(), alone });
    // The contents of the file may be in iCloud, and there is no need to touch them.
    if st.st_flags & DATALESS != 0 || share.keep_eye(id).is_none() {
        HEEDED.lock().unwrap().files.remove(&at);
        share.release(id);
        return None;
    }
    // An eye opens by the file's number, and just then the file may leave the folder. The eye will not tell about it.
    let here = CString::new(path.as_os_str().as_bytes()).ok().and_then(|path| Place::Path(&path).stat().ok());
    let here = here.filter(|here| here.st_ino == st.st_ino);
    if here.is_none() {
        let _ = JOBS.send(Job::Left(at));
    }
    Some((before?, changed(here.as_ref().unwrap_or(st))))
}

/// When the file was last changed.
fn changed(st: &stat) -> Duration {
    Duration::new(st.st_ctime.max(0) as u64, st.st_ctime_nsec as u32)
}

/// The file was like this when we began to watch it. If it was being edited just then, that is already news.
fn found(path: &Path, before: State) {
    tell(path, Sight::Seen(before));
    if CString::new(path.as_os_str().as_bytes()).ok().and_then(|path| state(&path)) != Some(before) {
        tell(path, Sight::Written);
    }
}

/// A write by the container that began before the very first request is not marked as its own. It has to end before the eye.
fn let_old_writes_end() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| sleep(BREATH));
}

/// Reads the folder again and tells what is new in it. The program knows what was there before
/// it asked to watch. Returns in how long to look again: it could be unclear whose work this is.
fn scan(share: &'static Share, id: u64) -> Option<Duration> {
    let at = (share.index, id);
    let before = HEEDED.lock().unwrap().folders.get_mut(&at).map(|folder| {
        folder.resting = false; // this round may miss what the container does next
        (folder.path.clone(), folder.own)
    });
    let (old, own) = before?;
    share.keep_eye(id);
    let (path, list, exists) = match share.names(id) {
        Ok((path, list)) => (path, list, true),
        Err(libc::ENOENT | libc::ESTALE) => (old.clone(), Vec::new(), false), // deleted with everything in it
        Err(_) => return Some(TROUBLE),
    };
    let (time, quiet) = (TIME.load(SeqCst), !share.is_ours(id));
    let mut heeded = HEEDED.lock().unwrap();
    if path != old {
        heeded.moved(&old, &path);
    }
    let folder = heeded.folders.get_mut(&at)?;
    if list.len() > folder.most {
        // Reading it again at every new name, even the container's, would cost half a core.
        drop(heeded);
        forgotten(share, id);
        return None;
    }
    let asked = folder.asked.take();
    let certain = quiet && folder.own == own || asked.is_some();
    let (mut doubtful, mut new, mut own) = (HashMap::new(), Vec::new(), Vec::new());
    // Is this the work of others. If it is not clear, we remember it until the next time.
    let mut foreign = |name: &Text, ino: u64, doubted: &HashMap<Text, (u64, u64)>| {
        let since = doubted.get(name).filter(|doubt| doubt.0 == ino).map(|doubt| doubt.1);
        let sure = certain || since.is_some_and(is_over);
        if !sure {
            doubtful.insert(name.clone(), (ino, since.unwrap_or(time)));
        }
        sure
    };
    let present: HashSet<&Text> = list.iter().map(|(name, _)| name).collect();
    let gone: Vec<Text> = folder.names.keys().filter(|name| !present.contains(name)).cloned().collect();
    let gone: Vec<Text> = gone.into_iter().filter(|name| foreign(name, 0, &folder.doubtful)).collect();
    gone.iter().for_each(|name| _ = folder.names.remove(name));
    // The container has created the rest after we read the folder.
    let fresh: HashSet<Text> = folder.fresh.extract_if(|name| present.contains(name)).collect();
    drop(present);
    for (name, st) in list {
        if folder.names.get(&name) == Some(&st.st_ino) {
            if fresh.contains(&name) {
                own.push((name, st));
            }
        } else if foreign(&name, st.st_ino, &folder.doubtful) {
            folder.names.insert(name.clone(), st.st_ino);
            new.push((name, st));
        }
    }
    folder.doubtful = doubtful;
    let (settled, pause) = (folder.doubtful.is_empty(), if folder.only_wakes() { IDLE_PACE } else { BREATH });
    drop(heeded);
    if !settled {
        is_over(time); // the answer will be ready by the next time
    }
    let at_path = |name: &[u8]| path.join(OsStr::from_bytes(name));
    gone.iter().for_each(|name| tell(&at_path(name), Sight::Moved));
    own.iter().for_each(|(name, st)| _ = made(share, id, &at_path(name), st));
    for (name, st) in new {
        let path = at_path(&name);
        if ignored(&path) {
            continue;
        }
        let file = st.st_mode & libc::S_IFMT == libc::S_IFREG;
        let (child, known) = if file { share.adopt(&st, id) } else { (0, share.find(&Key::of(&st)).is_some()) };
        // The eye before the news: what is written after it the eye will see.
        let watched = if child != 0 { watch(share, child, &path, &st, false) } else { None };
        if asked.is_none_or(|asked| changed(&st) >= asked.time && !known) {
            tell(&path, if file { Sight::Appeared } else { Sight::Moved });
        } else if let Some((before, last)) = watched {
            // The file was edited after the request, but before the eye was open. We do not know what it was like, only that it was not like this.
            let missed = asked.is_some_and(|asked| last >= asked.time && !share.wrote_since(child, asked));
            found(&path, if missed { (before.0, 0, 0, 0, 0) } else { before });
        }
    }
    if !exists {
        forgotten(share, id);
        let _ = JOBS.send(Job::Gone(Instant::now(), share.index, path.into(), 0)); // one mounted into a container may be recreated
    }
    (!settled && exists).then_some(pause)
}

impl Heeded {
    /// The folder was renamed. Everything in it has another path now.
    fn moved(&mut self, old: &Path, new: &Path) {
        let renamed = |path: &Path| path.strip_prefix(old).ok().map(|rest| if rest == "" { new.into() } else { new.join(rest) });
        for folder in self.folders.values_mut() {
            folder.path = renamed(&folder.path).unwrap_or_else(|| std::mem::take(&mut folder.path));
        }
        for file in self.files.values_mut() {
            file.path = renamed(&file.path).map_or_else(|| file.path.clone(), Into::into);
        }
    }
}

/// The container has created a file in a folder that is watched.
fn child(share: &'static Share, dir: u64, id: u64, name: &[u8]) -> Option<()> {
    let path = HEEDED.lock().unwrap().folders.get(&(share.index, dir))?.path.join(OsStr::from_bytes(name));
    let st = Place::Path(Name::new(share.node(id).ok()?.key, c"").ok()?.path()).stat().ok()?;
    made(share, dir, &path, &st)
}

/// A file that the container has created may be edited on the Mac too.
fn made(share: &'static Share, dir: u64, path: &Path, st: &stat) -> Option<()> {
    if st.st_mode & libc::S_IFMT == libc::S_IFREG && !ignored(path) {
        let (before, _) = watch(share, share.adopt(st, dir).0, path, st, false)?;
        tell(path, Sight::Seen(before)); // the container may still be writing to it, for it this is not news
    }
    Some(())
}

/// The file has lost its old name. The new one, if it is in another such folder, is found when that one is read.
fn renamed(share: &'static Share, id: u64) -> Option<()> {
    let now = real_path(share.node(id).ok()?.key)?;
    let mut heeded = HEEDED.lock().unwrap();
    let file = heeded.files.get_mut(&(share.index, id)).filter(|file| *file.path != *now)?;
    let (old, alone) = (std::mem::replace(&mut file.path, now.into()), file.alone);
    drop(heeded);
    tell(&old, Sight::Moved);
    if alone { again(share, &old, 0) } else { left(share, id) }
}

/// A file was moved from such a folder to where nobody watches. An eye on it would hold a descriptor until deletion.
fn left(share: &'static Share, id: u64) -> Option<()> {
    let (at, now) = ((share.index, id), real_path(share.node(id).ok()?.key));
    let mut heeded = HEEDED.lock().unwrap();
    let watched = |dir: &Path| heeded.folders.values().any(|folder| folder.path == dir);
    if heeded.files.get(&at)?.alone || now.as_deref().and_then(Path::parent).is_some_and(watched) {
        return None;
    }
    heeded.files.remove(&at);
    drop(heeded);
    share.release(id);
    share.close_eye(id); // Linux may remember the file for a long time
    Some(())
}

/// What we watched is no longer under this name. If something else was put in its place, we watch that now.
fn again(share: &'static Share, path: &Arc<Path>, turn: usize) -> Option<()> {
    let text = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mounted = FOLLOWED.lock().unwrap().iter().any(|root| root.path == text);
    if turn == 0 && !mounted {
        tell(path, Sight::Replaced);
    }
    let Ok(st) = Place::Path(&text).stat() else {
        let due = Instant::now() + Duration::from_millis(*RETURNS.get(turn + 1)?);
        let _ = JOBS.send(Job::Gone(due, share.index, path.clone(), turn + 1));
        return None;
    };
    if mounted {
        find_roots(); // here the container learns about the new file, and here we begin to watch it
    } else if st.st_mode & libc::S_IFMT == libc::S_IFREG {
        watch(share, share.adopt(&st, 0).0, path, &st, true);
    }
    tell(path, Sight::Replaced);
    Some(())
}

/// We no longer watch either this or what lies in this folder.
fn forgotten(share: &'static Share, id: u64) {
    let folder = HEEDED.lock().unwrap().folders.remove(&(share.index, id));
    let inside = folder.into_iter().flat_map(|folder| folder.names.into_values());
    let inside = inside.filter_map(|ino| share.find(&Key { dev: share.dev, ino }));
    for file in inside.chain([id]) {
        if HEEDED.lock().unwrap().files.remove(&(share.index, file)).is_some() {
            share.release(file);
        }
    }
}

/// The full path by the number of a file.
fn real_path(key: Key) -> Option<PathBuf> {
    path_of(&open(Name::new(key, c"").ok()?.path(), libc::O_EVTONLY, 0).ok()?)
}

fn ignored(path: &Path) -> bool {
    path.to_str().is_none_or(|path| crate::folders::ignored(&format!("{path}/")))
}

impl Share {
    /// A node for a file from a watched folder: an eye needs a number. The second value: did Linux know about the file.
    fn adopt(&self, st: &stat, dir: u64) -> (u64, bool) {
        let key = known(Key::of(st));
        let shard = &mut *self.shard(key.ino).write().unwrap();
        let id = *shard.ids.entry(key).or_insert_with(|| {
            shard.last += 1;
            shard.last * SHARDS + key.ino % SHARDS
        });
        let node = shard.nodes.entry(id).or_insert_with(|| Node { key, dir, ..Node::new(st) });
        node.child = true;
        (id, node.refs > 0)
    }

    /// The container itself has just changed this file.
    pub(super) fn wrote(&self, id: u64) {
        if let Some(node) = self.shard(id).read().unwrap().nodes.get(&id) {
            node.wrote.store(requests(), SeqCst);
        }
    }

    /// Has the container itself changed this file after the request? What it does itself, it knows without us.
    fn wrote_since(&self, id: u64, asked: Moment) -> bool {
        self.is_ours(id) || self.shard(id).read().unwrap().nodes.get(&id).is_some_and(|node| node.wrote.load(SeqCst) >= asked.number)
    }

    /// The folder it lies in is no longer watched, or the file itself is gone.
    fn release(&self, id: u64) {
        let shard = &mut *self.shard(id).write().unwrap();
        let Some(node) = shard.nodes.get_mut(&id) else { return };
        if std::mem::take(&mut node.child) && node.refs == 0 {
            shard.ids.remove(&node.key);
            shard.nodes.remove(&id);
        }
    }

    /// An eye that is needed now, not some day. The others are only for speed, and they do not take the last sixth.
    fn keep_eye(&self, id: u64) -> Option<()> {
        keep_looking();
        if self.node(id).ok()?.covered {
            return Some(());
        }
        self.first_request(id, 0);
        self.cover_among(id, *MOST_EYES)?;
        self.node(id).ok()?.covered.then_some(()) // the file could be deleted right away
    }
}

/// The full path of an open file.
pub(super) fn path_of(file: &OwnedFd) -> Option<PathBuf> {
    let mut text = [0u8; libc::PATH_MAX as usize];
    // SAFETY: the descriptor is open, and there is room for the longest path.
    let found = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, text.as_mut_ptr()) } == 0;
    let path = CStr::from_bytes_until_nul(&text).ok().filter(|_| found)?;
    Some(OsStr::from_bytes(path.to_bytes()).into())
}

/// How many times the file was written to. Time and size may stay the same, this does not. 0: the disk does not count.
fn writes(path: &CStr) -> u32 {
    const COUNT: u32 = 0x0008_0000; // ATTR_CMN_GEN_COUNT
    const EXTENDED: u32 = 0x20; // FSOPT_ATTR_CMN_EXTENDED
    // SAFETY: a structure of numbers, zeros are fine for it.
    let mut wanted: libc::attrlist = unsafe { zeroed() };
    (wanted.bitmapcount, wanted.commonattr) = (libc::ATTR_BIT_MAP_COUNT, COUNT);
    let mut answer = [0u32; 2]; // the length first
    let (wanted, buffer) = ((&raw mut wanted).cast(), answer.as_mut_ptr().cast());
    // SAFETY: the path ends with a zero, and macOS writes no further than the end of `answer`.
    let asked = unsafe { libc::getattrlist(path.as_ptr(), wanted, buffer, 8, libc::FSOPT_NOFOLLOW | EXTENDED) };
    if asked == 0 { answer[1] } else { 0 }
}

/// How many requests still wait.
#[cfg(test)]
pub(super) fn waiting() -> usize {
    WAITING.lock().unwrap().len()
}

/// Has this folder been read since we were asked to watch it? Until it has, whatever appears in it is watched at once.
#[cfg(test)]
pub(super) fn is_read(folder: &Path) -> bool {
    HEEDED.lock().unwrap().folders.values().any(|heeded| heeded.path == folder && heeded.asked.is_none())
}

/// While the result lives, the turn of new requests does not come.
#[cfg(test)]
pub(super) fn stall() -> Sender<()> {
    let (busy, until) = channel();
    JOBS.send(Job::Stall(until)).unwrap();
    busy
}

/// The same, but the request is already being carried out.
#[cfg(test)]
pub(super) fn hold() -> impl Drop {
    HEEDED.lock().unwrap()
}

/// How many files and folders we watch in this folder.
#[cfg(test)]
pub(super) fn count(folder: &Path) -> usize {
    let heeded = HEEDED.lock().unwrap();
    let files = heeded.files.values().filter(|file| file.path.starts_with(folder)).count();
    files + heeded.folders.values().filter(|heeded| heeded.path.starts_with(folder)).count()
}
