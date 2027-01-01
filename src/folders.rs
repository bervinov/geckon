//! Tells Linux about edits of files on the Mac, so that automatic reload works in containers.
//!
//! geckon listens to FSEvents. The Mac folders learn from it that what Linux remembers is
//! out of date, and geckon-helper wakes the programs inside Linux that watch files. The
//! process of the virtual machine listens itself: it is the one that writes files for
//! containers, and with the flag IGNORE_SELF macOS sends no events about Linux's own edits.
//!
//! FSEvents waits until the file is closed and 10 ms more, and sometimes it is late by seconds (witness.rs). About
//! files that programs in containers wait for we learn earlier and without it (share/heed.rs), as about a file edited
//! not for the first time (`share::expect`), and do what Linux itself does: tell about a write (IN_MODIFY) at once and
//! about closing (IN_CLOSE_WRITE) when it happens. FSEvents stays: it sees what we have not got to, and other disks.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    ffi::{CStr, CString, c_char, c_void},
    fs,
    io::{self, ErrorKind},
    os::{
        macos::fs::MetadataExt as _,
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    sync::{
        LazyLock, Mutex,
        mpsc::{Receiver, Sender, channel},
    },
    thread::sleep,
    time::{Duration, Instant, SystemTime},
};

use serde_json::Value;

use crate::{
    Result, clock,
    helper::Helper,
    home::Home,
    http,
    running::Running,
    share::{self, Sight, State},
    threads::{lock, spawn},
    witness,
};

pub type Ref = *const c_void;

const UTF8: u32 = 0x0800_0100;
const SINCE_NOW: u64 = u64::MAX;
const NO_DEFER: u32 = 0x2;
const WATCH_ROOT: u32 = 0x4;
const IGNORE_SELF: u32 = 0x8;
const FILE_EVENTS: u32 = 0x10;
const FLAGS: u32 = NO_DEFER | WATCH_ROOT | FILE_EVENTS;

/// Event flags: some events are lost, a disk was mounted or unmounted.
const LOST: u32 = 0xcf;
/// There were too many events, and macOS named only the folder: we have to look for the changes in it ourselves.
const SEARCH: u32 = 0x1;
/// How far such a mark may lag behind the edit.
const LATE: Duration = Duration::from_secs(60);
/// How soon after the start of a container we manage to learn about its folders.
const SOON: Duration = Duration::from_secs(5);
/// The folder we watch, or one of those it lies in, was moved or deleted.
const ROOT_CHANGED: u32 = 0x20;
/// The contents or the properties of a file changed, not its name.
const SAME_NAME: u32 = 0x3f_f400;

/// How long to keep watching a folder once its containers are gone. The next one with the same folder
/// will profit from everything that Linux remembers about it.
const LINGER: Duration = Duration::from_secs(600);

/// We do not report one file more often. chokidar (Vite and nodemon use it) silently drops a second notice
/// that comes within 50 ms of the first, and shows the old contents until the next edit.
const PAUSE: Duration = Duration::from_millis(100);
/// How long a file must go without writes before we tell about an edit without waiting for the file
/// to be closed. Editors write a file in fractions of a millisecond, but first they cut it to zero.
const QUIET: Duration = Duration::from_millis(1);
/// An eye has seen an edit, and FSEvents has been silent about it for this long: is it broken?
const DOUBT: Duration = Duration::from_secs(1);
/// A new file has just appeared, is it complete? The macOS service knows for sure, and if it is late, we wait for quiet.
const NEW: Duration = Duration::from_millis(5);
/// Programs write a file in parts of this size. If its size is a multiple of it, this is most likely not all yet.
const PART: u64 = 4096;
/// An eye has seen an edit, FSEvents is silent about it. This long after the last write we consider the file closed.
const SILENCE: Duration = Duration::from_millis(150);
/// The same when we already know that the macOS service is late.
const SHORT_SILENCE: Duration = Duration::from_millis(20);
/// And if a file is written to nonstop, we tell about it at least this often. Except a new one: copying it may
/// take a while, and the macOS service will tell about it when it is complete, unless the service is late.
const LONGEST: Duration = Duration::from_secs(1);
/// How many times in a row such news may turn out to be too early. After that we wait until the file is closed.
const HASTY: u8 = 3;
/// A person edits this many files at once, git or a build edits more.
const FEW: usize = 16;
/// We don't ask to wake one and the same container more often. This is shorter than what `Projects::settle` waits for:
/// otherwise a request about an earlier edit would wake a project that a command has just put to sleep.
const ASK: Duration = Duration::from_millis(200);

/// A Mac folder, the id of the container it is mounted into, and since when.
#[derive(Clone)]
struct User {
    folder: PathBuf,
    container: String,
    since: SystemTime,
}

static USERS: Mutex<Vec<User>> = Mutex::new(Vec::new());

#[repr(C)]
struct Context {
    version: isize,
    info: *mut c_void,
    retain: Ref,
    release: Ref,
    describe: Ref,
}

pub type Callback = extern "C" fn(Ref, *mut c_void, usize, *const *const c_char, *const u32, Ref);

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFTypeArrayCallBacks: c_void;
    fn CFStringCreateWithCString(allocator: Ref, text: *const c_char, encoding: u32) -> Ref;
    fn CFArrayCreate(allocator: Ref, values: *const Ref, count: isize, callbacks: Ref) -> Ref;
    fn CFRelease(object: Ref);
}

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    fn FSEventStreamCreate(
        allocator: Ref,
        callback: Callback,
        context: *const Context,
        paths: Ref,
        since: u64,
        latency: f64,
        flags: u32,
    ) -> Ref;
    fn FSEventStreamSetDispatchQueue(stream: Ref, queue: Ref);
    fn FSEventStreamStart(stream: Ref) -> u8;
    fn FSEventStreamFlushSync(stream: Ref);
    fn FSEventStreamStop(stream: Ref);
    fn FSEventStreamInvalidate(stream: Ref);
    fn FSEventStreamRelease(stream: Ref);
    fn dispatch_queue_create(label: *const c_char, attributes: Ref) -> Ref;
}

/// The setting quick_edits: whether to learn about the edits that programs wait for bypassing the macOS service.
fn quick(home: &Home) -> bool {
    home.setting("quick_edits").as_deref() != Some("off")
}

/// Starts watching in a separate thread.
pub fn watch(home: &Home) {
    let home = home.clone();
    if !quick(&home) {
        share::turn_off();
    }
    std::thread::spawn(move || {
        let mut folders = Folders::new(&home);
        loop {
            let _ = follow(&home, &mut folders); // an error: dockerd is not ready yet
            sleep(Duration::from_millis(200));
        }
    });
}

fn follow(home: &Home, folders: &mut Folders) -> Result {
    let mut running = Running::new(home.vm_docker(), false)?;
    loop {
        folders.update(&running.list);
        // A time limit makes sense only while there are folders without containers.
        while !running.wait(folders.paths.values().any(Option::is_some).then_some(LINGER))? {
            folders.refresh();
        }
    }
}

/// What macOS said about a path.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum What {
    /// The file was edited and closed.
    Edited,
    /// It appeared, disappeared or was renamed.
    Moved,
    /// Somebody is writing to it right now.
    Written,
    /// Another one was just put in its place, or the file is gone.
    Replaced,
    /// It has just appeared, and somebody may still be writing to it.
    Appeared,
    /// The same as `Moved`, but seen by an eye and not by the macOS service.
    Shifted,
    /// We have begun to watch it, and for now it is like this.
    Seen(State),
}

impl From<Sight> for What {
    fn from(sight: Sight) -> What {
        match sight {
            Sight::Written => What::Written,
            Sight::Replaced => What::Replaced,
            Sight::Appeared => What::Appeared,
            Sight::Moved => What::Shifted,
            Sight::Seen(state) => What::Seen(state),
        }
    }
}

type Change = (PathBuf, What);

/// A notice for Linux: a path and its mark, as the driver understands them (see `geckon_changed_set`).
type Notice = (PathBuf, char);
/// The file was edited and closed; the same, and there was no such name before or there is none now.
const EDITED: char = '=';
const MOVED: char = '+';
/// The file is changing, and we do not know whether it is closed; it is closed, and the change is already reported.
const WRITTEN: char = '~';
const CLOSED: char = '!';

struct Folders {
    /// The folders to watch, and since when containers do not need them.
    paths: BTreeMap<String, Option<Instant>>,
    /// What `stream` watches.
    followed: BTreeSet<String>,
    stream: Option<Ref>,
    senders: *mut Senders,
}

/// Edits and the folders where macOS lost events.
type Senders = (Sender<Change>, Sender<PathBuf>);

impl Folders {
    fn new(home: &Home) -> Self {
        let ((changed, changes), (lost, folders)) = (channel(), channel());
        let (home, found, early) = (home.clone(), changed.clone(), changed.clone());
        share::on_edit(move |path, sight| {
            let _ = early.send((path.into(), sight.into()));
        });
        spawn(move || forward(&home, &changes));
        spawn(move || search(&folders, &found));
        // The senders live until the end of the process: macOS refers to them.
        let senders = Box::into_raw(Box::new((changed, lost)));
        Folders { paths: BTreeMap::new(), followed: BTreeSet::new(), stream: None, senders }
    }

    /// Watches the Mac folders that are mounted into running containers.
    fn update(&mut self, list: &Value) {
        let known = lock(&USERS).clone(); // we look for folders without the lock: the disk may not answer
        let users = users(list, &known);
        *lock(&USERS) = users;
        let mounts = list.as_array().into_iter().flatten().flat_map(|c| c["Mounts"].as_array().into_iter().flatten());
        let used: BTreeSet<String> = mounts
            .filter(|mount| mount["Type"] == "bind")
            .filter_map(|mount| mount["Source"].as_str().map(str::to_string))
            .filter_map(|path| match real(&path) {
                Ok(path) => path.to_str().map(str::to_string),
                Err(error) if error.kind() == ErrorKind::TimedOut => None,
                Err(_) => Some(path).filter(|path| self.paths.contains_key(path)), // git checkout will bring it back
            })
            .filter(|path| ["/Users/", "/private/", "/Volumes/", "/opt/", "/usr/local/"].iter().any(|p| path.starts_with(p)))
            .collect();
        for (path, idle) in &mut self.paths {
            *idle = if used.contains(path) { None } else { Some(idle.unwrap_or_else(Instant::now)) };
        }
        for path in used {
            self.paths.entry(path).or_default();
        }
        self.refresh();
    }

    fn refresh(&mut self) {
        // We keep no network folder without need: its server may be gone, and each new folder makes watching start anew.
        self.paths.retain(|path, idle| idle.is_none_or(|since| since.elapsed() < LINGER && !share::is_distant(Path::new(path))));
        let paths: BTreeSet<String> = self.paths.keys().cloned().collect();
        if paths != self.followed {
            // First the new watch, then the end of the old one: otherwise an edit between them would be lost.
            let old = self.stream.take();
            self.start(&paths);
            let watched = paths.iter().filter(|path| !path.starts_with("/Volumes/") && !share::is_distant(Path::new(path)));
            share::watch(watched.take_while(|_| self.stream.is_some()).map(String::as_str));
            stop(old);
            self.followed = paths;
        }
    }

    fn start(&mut self, paths: &BTreeSet<String>) {
        let texts: Vec<CString> = paths.iter().filter_map(|path| CString::new(path.as_str()).ok()).collect();
        if !texts.is_empty() {
            self.stream = listen(&texts, on_change, self.senders.cast(), IGNORE_SELF);
        }
    }
}

/// Asks the macOS service to tell about these folders.
pub fn listen(folders: &[CString], tell: Callback, info: *mut c_void, more: u32) -> Option<Ref> {
    // SAFETY: the name ends with a zero, the queue lives as long as the process.
    static QUEUE: LazyLock<usize> = LazyLock::new(|| unsafe { dispatch_queue_create(c"geckon.folders".as_ptr(), null_mut()) } as usize);
    // SAFETY: the event stream itself holds the strings and the list, so we release ours at once. `info` must live while it runs.
    unsafe {
        let strings: Vec<Ref> = folders.iter().map(|t| CFStringCreateWithCString(null(), t.as_ptr(), UTF8)).collect();
        let array = CFArrayCreate(null(), strings.as_ptr(), strings.len() as isize, &raw const kCFTypeArrayCallBacks);
        let context = Context { version: 0, info, retain: null(), release: null(), describe: null() };
        let stream = FSEventStreamCreate(null(), tell, &context, array, SINCE_NOW, 0.0, FLAGS | more);
        CFRelease(array);
        strings.into_iter().for_each(|string| CFRelease(string));
        if stream.is_null() {
            return None;
        }
        FSEventStreamSetDispatchQueue(stream, *QUEUE as Ref);
        FSEventStreamStart(stream);
        Some(stream)
    }
}

fn stop(stream: Option<Ref>) {
    if let Some(stream) = stream {
        // SAFETY: the event stream is not stopped yet, `drop_stream` will do that.
        unsafe { FSEventStreamFlushSync(stream) }; // the new watch does not know about edits before this point
        drop_stream(stream);
    }
}

pub fn drop_stream(stream: Ref) {
    // SAFETY: the event stream was created in `listen` and is released here once: the one who kept it has given it up.
    unsafe {
        FSEventStreamStop(stream);
        FSEventStreamInvalidate(stream);
        FSEventStreamRelease(stream);
    }
}

extern "C" fn on_change(_: Ref, info: *mut c_void, count: usize, paths: *const *const c_char, flags: *const u32, _: Ref) {
    // SAFETY: `info` is `senders`, they live as long as the process.
    let (changed, lost) = unsafe { &*info.cast::<Senders>() };
    for i in 0..count {
        // SAFETY: macOS promises `count` paths and as many flags until the handler returns.
        let (path, flags) = unsafe { (CStr::from_ptr(*paths.add(i)), *flags.add(i)) };
        if flags & ROOT_CHANGED != 0 {
            share::find_roots();
        }
        if flags & LOST != 0 {
            share::doubt();
        }
        if let Ok(path) = path.to_str() {
            let moved = flags & !SAME_NAME != 0;
            share::changed(Path::new(path), moved);
            let _ = changed.send((path.into(), if moved { What::Moved } else { What::Edited }));
            if flags & SEARCH != 0 {
                let _ = lost.send(path.into());
            }
        }
    }
}

/// Looks for edits whose events were lost. News skips what has already been reported. A deleted
/// file cannot be found this way: programs learn about it with the next edit in the same folder.
fn search(lost: &Receiver<PathBuf>, found: &Sender<Change>) {
    let mut rest = PAUSE;
    while let Ok(first) = lost.recv() {
        let since = SystemTime::now() - LATE - rest;
        // Such marks come one after another. Walking a large folder must not keep the processor busy all that time.
        sleep(rest);
        let began = worked();
        let (mut folders, mounted) = lost_in(&std::iter::once(first).chain(lost.try_iter()).collect::<Vec<_>>());
        // Edits made before the container started are not news for it: it reads the files after them.
        let since =
            since.max(mounted.checked_sub(SOON).unwrap_or(mounted)).duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_secs()
                as i64;
        folders.retain(|folder| !share::is_distant(folder)); // the server may be gone, and the walk would never end
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(folder).into_iter().flatten().flatten().filter(|entry| !share::is_distant(&entry.path())) {
                let (path, Ok(state)) = (entry.path(), entry.metadata()) else { continue };
                if state.st_ctime() >= since {
                    let what = if state.st_birthtime() >= since { What::Moved } else { What::Edited };
                    let _ = found.send((path.clone(), what));
                }
                if state.is_dir() && !path.ends_with("node_modules") && !path.ends_with(".git") {
                    folders.push(path);
                }
            }
        }
        rest = PAUSE + (worked() - began) * 4;
    }
}

/// How much CPU this thread has used. On a busy Mac a walk takes longer, but there is no need to rest longer.
fn worked() -> Duration {
    clock::read(libc::CLOCK_THREAD_CPUTIME_ID)
}

/// Which of the folders mounted into containers are affected by the loss and when the first of them was mounted. Nested
/// ones are counted once. We do not walk the whole home folder: macOS would begin to ask the person whether geckon may
/// read their documents and photos.
fn lost_in(lost: &[PathBuf]) -> (Vec<PathBuf>, SystemTime) {
    let (mut touched, mut mounted) = (BTreeSet::new(), None);
    let home = std::env::home_dir().unwrap_or_default();
    let users = lock(&USERS);
    for user in &*users {
        for lost in lost {
            let inside = lost.starts_with(&user.folder);
            let path = if inside { lost } else { &user.folder };
            if (inside || path.starts_with(lost)) && !home.starts_with(path) {
                touched.insert(path);
                mounted = Some(mounted.unwrap_or(user.since).min(user.since));
            }
        }
    }
    let mut separate: Vec<PathBuf> = Vec::new();
    for path in touched {
        if separate.last().is_none_or(|last| !path.starts_with(last)) {
            separate.push(path.clone());
        }
    }
    (separate, mounted.unwrap_or(SystemTime::UNIX_EPOCH))
}

fn forward(home: &Home, changed: &Receiver<Change>) {
    let (mut news, mut calls, helper) = (News { patient: !quick(home), ..News::default() }, Calls::default(), Helper::new(home));
    loop {
        let due = news.due().into_iter().chain(calls.due()).min();
        let wait = due.map_or(Duration::MAX, |due| due.saturating_duration_since(Instant::now()));
        let first = changed.recv_timeout(wait).ok();
        if news.crowded() {
            sleep(QUIET);
        }
        news.late = witness::late();
        news.add(first.into_iter().chain(changed.try_iter()), Instant::now());
        let changes = news.take(Instant::now());
        if news.doubtful(Instant::now()) {
            witness::doubt(home);
        }
        if saved(&changes) {
            krun_devices::due::edited(); // somebody waits for the new page: let the server build it on the fast cores
        }
        let users = lock(&USERS).clone();
        let mut told = String::new();
        for (path, sign) in &changes {
            // The file could be edited once more after the event, and Linux could have read what was there before that.
            share::changed(path, *sign == MOVED);
            // Only a program in a container with this folder can be waiting for the news. We remember the folder for longer, but
            // an `npm install` in it must not keep the virtual machine busy when its containers are gone.
            if users.iter().any(|user| path.starts_with(&user.folder)) {
                told.push(*sign);
                told.push_str(&path.to_string_lossy());
                told.push('\n');
            }
        }
        touch(home, &changes, &mut calls);
        if changes.is_empty() {
            continue; // we woke up only for a postponed request
        }
        let command = format!("changed\n{told}\n"); // an empty line ends the batch
        // There will be no second notice like this one, so after a failure we try again.
        let _ = told.is_empty()
            || (1..=5).any(|n| {
                helper.ask(&command, Duration::from_secs(60)).is_ok() || {
                    sleep(PAUSE * n);
                    false
                }
            });
        news.told(&changes, Instant::now());
        if changes.len() <= FEW {
            changes.iter().filter(|(path, _)| by_hand(path)).for_each(|(path, _)| share::expect(path));
        }
    }
}

/// The real path of a folder. The server of a network folder may be gone, and then the answer may never
/// come. A thread of its own is left to wait for it, one for each folder, and for us a second is enough.
fn real(path: &str) -> io::Result<PathBuf> {
    static ASKED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
    if !share::has_distant() {
        return fs::canonicalize(path);
    }
    let ((tell, answer), path) = (channel(), path.to_string());
    if let Some(tell) = lock(&ASKED).insert(path.clone()).then_some(tell) {
        spawn(move || {
            let found = fs::canonicalize(&path);
            lock(&ASKED).remove(&path);
            let _ = tell.send(found);
        });
    }
    answer.recv_timeout(Duration::from_secs(1)).unwrap_or_else(|_| Err(ErrorKind::TimedOut.into()))
}

fn users(list: &Value, known: &[User]) -> Vec<User> {
    let mounts =
        list.as_array().into_iter().flatten().flat_map(|container| {
            container["Mounts"].as_array().into_iter().flatten().map(move |mount| (&mount["Source"], &container["Id"]))
        });
    mounts
        .filter_map(|(folder, id)| {
            let (folder, container) = (folder.as_str()?, id.as_str()?.to_string());
            let folder = real(folder).unwrap_or_else(|_| folder.into()); // git checkout has removed it and is about to bring it back
            let old = known.iter().find(|user| user.folder == folder && user.container == container);
            Some(User { since: old.map_or_else(SystemTime::now, |user| user.since), folder, container })
        })
        .collect()
}

/// A project whose files are being edited is needed even if nobody uses its ports. Otherwise a sleeping server would
/// learn about the edit only after a request, and a page open in the browser would not refresh by itself.
fn touch(home: &Home, changes: &[Notice], calls: &mut Calls) {
    let users = lock(&USERS);
    for id in calls.take(&users, changes, Instant::now()) {
        let (socket, command) = (home.docker(), format!("/geckon/edited/{id}"));
        spawn(move || _ = http::open(&socket, "POST", &command, ""));
    }
}

/// Which containers to ask to wake and when: the earliest time, and whether their files changed since the last request.
#[derive(Default)]
struct Calls(HashMap<String, (Instant, bool)>);

impl Calls {
    /// When the nearest postponed request is due.
    fn due(&self) -> Option<Instant> {
        self.0.values().filter(|(_, edited)| *edited).map(|(due, _)| *due).min()
    }

    /// Which containers to ask about now. An edit before that time postpones the request but doesn't
    /// cancel it: the project may be asleep already. And the news that a file was closed adds nothing.
    fn take(&mut self, users: &[User], changes: &[Notice], now: Instant) -> Vec<String> {
        let edits: Vec<_> = changes.iter().filter(|(path, sign)| *sign != CLOSED && by_hand(path)).collect();
        for user in users.iter().filter(|user| edits.iter().any(|(path, _)| path.starts_with(&user.folder))) {
            self.0.entry(user.container.clone()).or_insert((now, false)).1 = true;
        }
        self.0.retain(|_, (due, edited)| *edited || *due > now);
        let ready = self.0.iter_mut().filter(|(_, (due, edited))| *edited && *due <= now);
        ready
            .map(|(id, call)| {
                *call = (now + ASK, false);
                id.clone()
            })
            .collect()
    }
}

/// Whether somebody has saved a file by hand, not git and not a build. The news that a file is closed says nothing new.
fn saved(changes: &[Notice]) -> bool {
    changes.len() <= FEW && changes.iter().any(|(path, sign)| *sign != CLOSED && by_hand(path))
}

/// Does a person edit such a file? Logs and service files of editors and macOS do not prevent sleep.
fn by_hand(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let service = path.iter().any(|part| part == ".idea" || part == ".vscode");
    !service && name != ".DS_Store" && ![".log", ".swp", "~"].iter().any(|end| name.ends_with(end))
}

/// What the file is like now. None: there is no file.
fn state(path: &Path) -> Option<State> {
    share::state(&CString::new(path.as_os_str().as_bytes()).ok()?)
}

/// Was it renamed after the last write to it: then only its name has changed.
fn is_whole(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|file| (file.ctime(), file.ctime_nsec()) > (file.mtime(), file.mtime_nsec()))
}

/// What the programs in containers already know about a file and when they learned it.
#[derive(Clone, Copy)]
struct Known {
    state: Option<State>,
    told: Instant,
    /// We have said that the file is changing, but do not know whether it is closed.
    open: bool,
    /// How many times in a row we were too early with this news.
    hasty: u8,
}

/// What the programs in containers know about the files already, and what it is time to report.
#[derive(Default)]
struct News {
    waiting: BTreeMap<PathBuf, bool>,
    /// Files whose edits we tell about without waiting for FSEvents: what the eye has seen, and when to tell.
    early: BTreeMap<PathBuf, (What, Instant)>,
    /// The same files: when to look at them again if FSEvents stays silent, when the
    /// eye saw the first of these edits, and whether the file has just appeared.
    silent: BTreeMap<PathBuf, (Instant, Instant, bool)>,
    /// What an eye has seen and FSEvents has not, and since when. A few are enough to suspect that something is wrong.
    unheard: BTreeMap<PathBuf, Instant>,
    known: HashMap<PathBuf, Known>,
    /// The macOS service is late, there is no point in waiting for it.
    late: bool,
    /// We say nothing either about what it has not told us.
    patient: bool,
}

impl News {
    fn add(&mut self, changes: impl Iterator<Item = Change>, now: Instant) {
        for (path, what) in changes.filter(|(path, _)| path.to_str().is_some_and(|text| !ignored(text))) {
            let what = match what {
                What::Edited | What::Moved => {
                    self.unheard.remove(&path);
                    self.silent.remove(&path);
                    *self.waiting.entry(path).or_default() |= what == What::Moved;
                    continue;
                }
                What::Shifted => {
                    self.waiting.insert(path, true);
                    continue;
                }
                What::Seen(state) => {
                    let told = now.checked_sub(PAUSE).unwrap_or(now);
                    let seen = Known { state: Some(state), told, open: false, hasty: 0 };
                    let known = self.known.entry(path).or_insert(seen);
                    if known.state.is_none_or(|old| old.0 != state.0) {
                        *known = seen; // another one has been put in its place already
                    }
                    continue;
                }
                // A new file stays new while it is being written.
                What::Written if self.early.get(&path).is_some_and(|early| early.0 == What::Appeared) => What::Appeared,
                what => what,
            };
            let quiet = match what {
                What::Written => Some(QUIET),
                What::Appeared if !is_whole(&path) => self.late.then_some(NEW),
                _ => Some(Duration::ZERO),
            };
            if !self.patient {
                let (due, first, moved) = self.silent.entry(path.clone()).or_insert((now, now, false));
                *moved |= what != What::Written;
                *due = now + if self.late { SHORT_SILENCE } else { SILENCE };
                if self.late || !*moved {
                    *due = (*due).min(*first + LONGEST);
                }
                if self.unheard.len() < FEW {
                    self.unheard.entry(path.clone()).or_insert(now);
                }
            }
            if let Some(quiet) = quiet {
                self.early.insert(path, (what, now + quiet));
            }
        }
    }

    /// The time of the nearest edit that is too early to report. By then the others are no longer in the queue.
    fn due(&self) -> Option<Instant> {
        let waiting = self.waiting.keys().filter_map(|path| Some(self.known.get(path)?.told + PAUSE));
        let early = self.early.values().map(|early| early.1).chain(self.silent.values().map(|silent| silent.0));
        waiting.chain(early).chain(self.unheard.values().map(|since| *since + DOUBT)).min()
    }

    /// The edits that it is time to tell about.
    fn take(&mut self, now: Instant) -> Vec<Notice> {
        if self.known.len() > 100_000 {
            self.known.clear();
        }
        let News { waiting, early, silent, known, .. } = self;
        for (path, (_, _, moved)) in silent.extract_if(.., |_, (due, ..)| *due <= now) {
            *waiting.entry(path).or_default() |= moved;
        }
        let mut news = Vec::new();
        let ready = waiting.extract_if(.., |path, _| known.get(path).is_none_or(|old| old.open || old.told + PAUSE <= now));
        for (path, moved) in ready.collect::<Vec<_>>() {
            early.remove(&path);
            // One edit brings several events, we pass on only real changes.
            let state = state(&path);
            let old = known.get(&path).copied();
            let mut hasty = old.map_or(0, |old| old.hasty);
            if let Some(old) = old.filter(|old| old.state == state) {
                if old.open {
                    known.insert(path.clone(), Known { open: false, hasty: 0, ..old });
                    news.push((path, CLOSED));
                }
                continue;
            }
            let same_file = state.is_some() && old.and_then(|old| old.state).map(|old| old.0) == state.map(|new| new.0);
            if let Some(old) = old.filter(|old| old.open) {
                hasty += u8::from(same_file); // the file was still being written
                if old.told + PAUSE > now {
                    known.insert(path.clone(), Known { open: false, hasty, ..old });
                    waiting.insert(path, moved);
                    continue;
                }
            }
            known.insert(path.clone(), Known { state, told: now, open: false, hasty });
            news.push((path, if moved && !same_file { MOVED } else { EDITED }));
        }
        if silent.len() > FEW {
            early.clear(); // this is git or a build: one notice per file is enough, when it is written
        }
        for (path, (what, _)) in early.extract_if(.., |_, (_, due)| *due <= now).collect::<Vec<_>>() {
            let (old, state) = (known.get(&path).copied(), state(&path));
            let Some((ino, _, _, size, _)) = state else { continue };
            if what == What::Appeared && size == 0 {
                early.insert(path, (what, now + LONGEST)); // somebody is about to write to it
                continue;
            }
            let same_file = old.and_then(|old| old.state).is_some_and(|old| old.0 == ino);
            let hasty = old.map_or(0, |old| old.hasty);
            let ready = match what {
                What::Written => same_file && size % PART > 0 && hasty < HASTY,
                What::Appeared => !same_file,
                _ => old.is_some() && !same_file && is_whole(&path),
            };
            // FSEvents will tell the rest. If it stays silent, we tell it ourselves, but later.
            let told = |old: Known| old.open && same_file || old.state == state || old.told + PAUSE > now;
            if !ready || old.is_some_and(told) || !path.is_file() {
                continue;
            }
            let open = what == What::Written;
            known.insert(path.clone(), Known { state, told: now, open, hasty });
            news.push((path, if open { WRITTEN } else { MOVED }));
        }
        news
    }

    /// Is there an edit that FSEvents has been silent about for too long.
    fn doubtful(&mut self, now: Instant) -> bool {
        self.unheard.extract_if(.., |_, since| *since + DOUBT <= now).count() > 0
    }

    /// There are so many edits that it is better to collect them and tell about all at once.
    fn crowded(&self) -> bool {
        self.early.len() + self.silent.len() + self.waiting.len() > FEW
    }

    fn told(&mut self, changes: &[Notice], now: Instant) {
        for (path, _) in changes.iter().filter(|(_, sign)| *sign != CLOSED) {
            self.known.entry(path.clone()).and_modify(|old| old.told = now);
        }
    }
}

/// Automatic reload does not watch this, and thousands of files change here at once.
pub fn ignored(path: &str) -> bool {
    path.contains('\n') || path.contains("/node_modules/") || path.contains("/.git/")
}

#[cfg(test)]
mod tests {
    use std::{
        io::{BufRead, BufReader, Write},
        os::unix::net::UnixListener,
    };

    use super::*;

    /// There is one USERS for all, so the checks that need it take turns.
    static ALONE: Mutex<()> = Mutex::new(());

    /// Anybody who tries out sleep does exactly this: saves a file, puts the project to sleep, saves again.
    #[test]
    fn every_edit_wakes_a_project_but_many_files_ask_once() {
        let _alone = lock(&ALONE);
        let home = Home(std::env::temp_dir().join(format!("geckon-calls-{}", std::process::id())));
        let _ = fs::remove_dir_all(&home.0);
        let [shop, blog] = ["shop", "blog"].map(|name| home.0.join(name));
        fs::create_dir_all(&shop).unwrap();
        let [docker, linux] = [home.docker(), home.helper()].map(|socket| UnixListener::bind(socket).unwrap());
        let ((call, calls), (event, events)) = (channel(), channel());
        // One writes down the requests, the other answers "yes" to everything in place of the helper in Linux.
        spawn(move || {
            docker.incoming().flatten().for_each(|client| {
                let mut request = String::new();
                let _ = BufReader::new(client).read_line(&mut request);
                let _ = call.send(request);
            })
        });
        spawn(move || {
            linux.incoming().flatten().for_each(|mac| {
                let lines = BufReader::new(mac.try_clone().unwrap()).lines().map_while(std::result::Result::ok);
                lines.filter(String::is_empty).for_each(|_| _ = (&mac).write_all(b"ok\n"));
            })
        });
        // The first container has both the folder and, separately, something inside it.
        let user = |folder: &Path, id: &str| User { folder: folder.into(), container: id.into(), since: SystemTime::now() };
        *USERS.lock().unwrap() = vec![user(&shop, "1"), user(&shop.join("a"), "1"), user(&blog, "2")];
        spawn(move || forward(&home, &events));

        let tell = |name: &str, what| event.send((shop.join(name), what)).unwrap();
        let save = |name: &str, what| {
            fs::write(shop.join(name), format!("{:?}", Instant::now())).unwrap();
            tell(name, what)
        };
        let asked = |limit| match calls.recv_timeout(Duration::from_millis(limit)) {
            Ok(request) => {
                assert!(request.starts_with("POST /geckon/edited/1 "), "{request}");
                true
            }
            Err(_) => false,
        };
        save("app.log", What::Edited);
        assert!(!asked(300), "a log does not keep a project awake");
        save("a", What::Edited);
        assert!(asked(5000));
        assert!(!asked(300), "one and the same edit was asked about twice");
        save("a", What::Written);
        assert!(asked(3000), "the project was put to sleep, and a new edit did not wake it");
        tell("a", What::Edited);
        assert!(!asked(500), "the edit was asked about already, and now the file was only closed");
        save("b", What::Edited);
        assert!(asked(3000));
        save("c", What::Edited);
        assert!(asked(3000), "an edit before its time waits for it but does not get lost");

        sleep(ASK * 2);
        let began = Instant::now();
        (0..100).for_each(|number| save(&number.to_string(), What::Edited));
        let count = (0..).take_while(|_| asked(500)).count();
        let most = began.elapsed().saturating_sub(Duration::from_millis(500)).as_millis() / ASK.as_millis() + 1;
        assert!((1..=most).contains(&(count as u128)), "{count} requests, and the limit is {most}");

        USERS.lock().unwrap().clear();
        std::mem::forget(event); // without the sender forward would spin until all the checks are over
        fs::remove_dir_all(shop.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_quick_second_edit_waits_but_is_not_lost() {
        let path = std::env::temp_dir().join(format!("geckon-news-{}", std::process::id()));
        let (mut news, start) = (News::default(), Instant::now());
        let after = |ms| start + Duration::from_millis(ms);
        let (edited, told) = ([(path.clone(), What::Edited)], [(path.clone(), EDITED)]);

        fs::write(&path, "1").unwrap();
        news.add([(path.clone(), What::Moved)].into_iter(), start);
        assert_eq!(news.take(start), [(path.clone(), MOVED)]);
        news.told(&[(path.clone(), MOVED)], start);
        assert_eq!(news.due(), None);

        news.add(edited.clone().into_iter(), after(1));
        assert!(news.take(after(1)).is_empty(), "one more event about the same edit is not news");
        news.add(edited.clone().into_iter(), after(200));
        assert!(news.take(after(200)).is_empty());

        news.told(&told, after(200));
        for (at, text) in [(220, "22"), (240, "333"), (290, "4444")] {
            fs::write(&path, text).unwrap();
            news.add(edited.clone().into_iter(), after(at));
            assert!(news.take(after(at)).is_empty(), "too early: the program would throw this news away");
        }
        assert_eq!(news.due(), Some(after(300)));
        assert_eq!(news.take(after(300)), told);
        assert!(news.take(after(500)).is_empty() && news.due().is_none());

        fs::remove_file(&path).unwrap();
        news.add([(path.clone(), What::Moved)].into_iter(), after(500));
        assert_eq!(news.take(after(500)), [(path, MOVED)]);
    }

    /// A folder with a file `f` that programs already know about, and the time since they were told.
    fn told_file(name: &str) -> (News, PathBuf, impl Fn(u64) -> Instant) {
        let folder = std::env::temp_dir().join(format!("geckon-early-{name}-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let (mut news, path, start) = (News::default(), folder.join("f"), Instant::now());
        fs::write(&path, "1").unwrap();
        news.add([(path.clone(), What::Moved)].into_iter(), start);
        assert_eq!(news.take(start), [(path.clone(), MOVED)]);
        (news, path, move |ms| start + Duration::from_millis(ms))
    }

    /// What comes to Linux if macOS says this about `f`.
    fn hear(news: &mut News, path: &Path, what: What, at: Instant) -> Vec<char> {
        news.add([(path.into(), what)].into_iter(), at);
        let changes = news.take(at);
        news.told(&changes, at);
        changes.into_iter().map(|(_, sign)| sign).collect()
    }

    #[test]
    fn an_edit_is_told_before_the_file_is_closed() {
        let (mut news, path, after) = told_file("quick");
        fs::write(&path, "").unwrap();
        assert!(hear(&mut news, &path, What::Written, after(200)).is_empty());
        assert!(news.take(after(202)).is_empty(), "the file was cut and will be written now");
        fs::write(&path, "22").unwrap();
        assert!(hear(&mut news, &path, What::Written, after(203)).is_empty());
        assert_eq!(news.due(), Some(after(204)), "maybe this is not all yet");
        assert_eq!(news.take(after(204)), [(path.clone(), WRITTEN)]);
        news.told(&[(path.clone(), WRITTEN)], after(204));
        assert!(hear(&mut news, &path, What::Written, after(205)).is_empty() && news.take(after(207)).is_empty());
        assert_eq!(hear(&mut news, &path, What::Edited, after(214)), [CLOSED], "there is nothing to wait for");
        assert!(hear(&mut news, &path, What::Edited, after(215)).is_empty() && news.take(after(304)).is_empty());
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_file_written_slowly_is_told_when_it_is_closed() {
        let (mut news, path, after) = told_file("slow");
        // Whether the file is still written after the early news. After three times in a row we stop hurrying.
        let saves = [(true, true), (true, true), (false, true), (true, true), (true, true), (true, true), (true, false)];
        let whole = |size: usize| "x".repeat(size);
        fs::write(&path, whole(8192)).unwrap();
        assert!(
            hear(&mut news, &path, What::Written, after(500)).is_empty() && news.take(after(501)).is_empty(),
            "an even size: it is written in parts"
        );
        fs::write(&path, whole(9000)).unwrap();
        assert_eq!(hear(&mut news, &path, What::Edited, after(520)), [EDITED]);
        for (save, (more, hurry)) in saves.into_iter().enumerate() {
            let at = |ms| after(1000 * (save as u64 + 1) + ms);
            fs::write(&path, save.to_string()).unwrap();
            assert!(hear(&mut news, &path, What::Written, at(0)).is_empty());
            let early = news.take(at(1));
            news.told(&early, at(1));
            assert_eq!(early, if hurry { vec![(path.clone(), WRITTEN)] } else { vec![] }, "save {save}");
            if more {
                fs::write(&path, format!("{save} and the rest")).unwrap();
            }
            let closed = hear(&mut news, &path, What::Edited, at(20));
            if hurry && more {
                assert!(closed.is_empty(), "too early: the program would throw this news away");
                assert_eq!(news.due(), Some(at(101)));
                assert_eq!(news.take(at(101)), [(path.clone(), EDITED)]);
            } else {
                assert_eq!(closed, [if hurry { CLOSED } else { EDITED }], "save {save}");
            }
        }
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    /// A log, for example: it is closed when the program ends, and until then macOS is silent about it.
    #[test]
    fn every_line_of_a_file_kept_open_is_told() {
        let (mut news, path, after) = told_file("log");
        for line in 1..10 {
            let at = after(2000 * line);
            assert_eq!(news.doubtful(at), line > 1, "FSEvents was silent about the last line");
            fs::write(&path, "x".repeat(10 * line as usize)).unwrap();
            assert!(hear(&mut news, &path, What::Written, at).is_empty());
            assert_eq!(news.take(at + QUIET), [(path.clone(), WRITTEN)], "line {line}");
            assert_eq!(news.due(), Some(at + SILENCE));
            assert_eq!(news.take(at + SILENCE), [(path.clone(), CLOSED)], "line {line}");
        }
        // Nonstop writing: we tell about it too, but not about every write.
        let mut told = 0;
        for ms in (0..3000).step_by(10) {
            fs::write(&path, format!("{ms}")).unwrap();
            told += hear(&mut news, &path, What::Written, after(20_000 + ms)).len();
            let changes = news.take(after(20_000 + ms) + QUIET);
            news.told(&changes, after(20_000 + ms) + QUIET);
            told += changes.len();
        }
        assert!((3..=60).contains(&told), "{told} notices");
        assert_eq!(hear(&mut news, &path, What::Edited, after(23_000)).len() + news.take(after(24_000)).len(), 1, "and about the end");
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    /// The time and the size may be the same as before the edit, but it is still an edit.
    #[test]
    fn an_edit_with_the_same_time_and_size_is_not_lost() {
        let (mut news, path, after) = told_file("same");
        let time = fs::metadata(&path).unwrap().modified().unwrap();
        for (at, text) in [(200, "2"), (400, "3")] {
            fs::write(&path, text).unwrap();
            fs::File::options().write(true).open(&path).unwrap().set_modified(time).unwrap();
            assert_eq!(hear(&mut news, &path, What::Edited, after(at)), [EDITED], "{text}");
            assert!(hear(&mut news, &path, What::Edited, after(at + 10)).is_empty(), "a second notice of the same edit");
        }
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    /// The eye also sees files that we have not told about yet. A new one, an edit and a replacement are told at once.
    #[test]
    fn the_first_edit_is_told_at_once() {
        let (mut news, path, after) = told_file("first");
        let [old, new, temporary] = ["old", "new", "t"].map(|name| path.with_file_name(name));
        fs::write(&old, "1").unwrap();
        news.add([(old.clone(), What::Seen(state(&old).unwrap()))].into_iter(), after(200));
        assert!(news.take(after(200)).is_empty() && news.due().is_none(), "nothing has happened");
        fs::write(&old, "12").unwrap();
        assert!(hear(&mut news, &old, What::Written, after(200)).is_empty());
        assert_eq!(news.take(after(200) + QUIET), [(old.clone(), WRITTEN)]);
        fs::write(&temporary, "another").unwrap();
        fs::rename(&temporary, &old).unwrap();
        assert_eq!(hear(&mut news, &old, What::Appeared, after(400)), [MOVED], "it is complete");
        // macOS names a new file when it is complete, and there is one notice. If macOS is late, we do not wait for it.
        for (late, at) in [(false, 1000), (true, 2000)] {
            news.late = late;
            fs::write(&new, "").unwrap();
            assert!(hear(&mut news, &new, What::Appeared, after(at)).is_empty() && news.take(after(at) + NEW).is_empty());
            fs::write(&new, "1").unwrap();
            assert!(hear(&mut news, &new, What::Written, after(at + 10)).is_empty());
            assert_eq!(news.take(after(at + 10) + NEW), if late { vec![(new.clone(), MOVED)] } else { vec![] });
            assert_eq!(hear(&mut news, &new, What::Moved, after(at + 25)), if late { vec![] } else { vec![MOVED] });
            fs::remove_file(&new).unwrap();
            assert_eq!(hear(&mut news, &new, What::Shifted, after(at + 600)), [MOVED]);
        }
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    /// Everything is real except Linux: file, eye and time. Every line added to an open file arrives at once.
    #[test]
    fn a_line_in_an_open_file_arrives_at_once() {
        let _alone = lock(&ALONE);
        let home = Home(std::env::temp_dir().join(format!("geckon-lines-{}", std::process::id())));
        let _ = fs::remove_dir_all(&home.0);
        fs::create_dir_all(&home.0).unwrap();
        let linux = UnixListener::bind(home.helper()).unwrap();
        let ((heard, sights), (event, events), (tell, told)) = (channel(), channel(), channel());
        spawn(move || {
            linux.incoming().flatten().for_each(|mac| {
                for line in BufReader::new(mac.try_clone().unwrap()).lines().map_while(std::result::Result::ok) {
                    let _ = if line.is_empty() { (&mac).write_all(b"ok\n").ok() } else { tell.send((Instant::now(), line)).ok() };
                }
            })
        });
        let (folder, _guard) = share::order::watched_folder(&["log"], heard);
        *lock(&USERS) = vec![User { folder: folder.clone(), container: "1".into(), since: SystemTime::now() }];
        spawn(move || sights.iter().for_each(|(path, sight): (PathBuf, Sight)| _ = event.send((path, sight.into()))));
        let root = home.0.clone();
        spawn(move || forward(&home, &events));
        let mut file = fs::File::create(folder.join("log")).unwrap();
        let mut delays: Vec<Duration> = (0..9)
            .map(|_| {
                sleep(Duration::from_millis(300));
                told.try_iter().for_each(|(_, line)| println!("after the last one: {line}"));
                file.write_all(b"line\n").unwrap();
                let written = Instant::now();
                loop {
                    let (at, line) = told.recv_timeout(Duration::from_secs(5)).unwrap();
                    println!("after {:?} {line}", at.saturating_duration_since(written));
                    if line.ends_with("/log") && !line.starts_with(CLOSED) {
                        break at.saturating_duration_since(written);
                    }
                }
            })
            .collect();
        println!("{delays:?}");
        delays.sort();
        assert!(delays[delays.len() / 2] < PAUSE / 2, "{delays:?}");

        // The container with this folder is gone, and there is nobody to tell about it.
        lock(&USERS).clear();
        sleep(PAUSE * 2);
        told.try_iter().for_each(drop);
        file.write_all(b"line\n").unwrap();
        assert!(told.recv_timeout(PAUSE * 2).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    /// A big file is being copied into the folder for three seconds. The program hears of it once, as before. But if
    /// the macOS service is late, we cannot wait for it: we tell once a second, as Linux itself would, only less often.
    #[test]
    fn a_big_new_file_is_told_once() {
        let (_, path, after) = told_file("big");
        for (late, told) in [(false, 1..=1), (true, 2..=5)] {
            let (mut news, big) = (News { late, ..News::default() }, path.with_file_name(late.to_string()));
            let mut signs = Vec::new();
            for ms in (0..3000).step_by(20) {
                fs::write(&big, "x".repeat(ms as usize + 1)).unwrap();
                signs.extend(hear(&mut news, &big, if ms == 0 { What::Appeared } else { What::Written }, after(ms)));
            }
            signs.extend(hear(&mut news, &big, What::Moved, after(2991)));
            signs.extend(news.take(after(3200)).into_iter().map(|(_, sign)| sign));
            assert!(told.contains(&signs.len()) && signs[0] == MOVED, "{late}: {signs:?}");
        }
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    /// git changes thousands of files, and the macOS service is silent. We tell about each one once, after the write.
    #[test]
    fn many_edits_are_told_once_each_without_fsevents() {
        let (mut news, path, after) = told_file("many");
        let files: Vec<PathBuf> = (0..200).map(|number| path.with_file_name(number.to_string())).collect();
        for (number, file) in files.iter().enumerate() {
            fs::write(file, "1").unwrap();
            news.add([(file.clone(), if number % 2 == 0 { What::Appeared } else { What::Written })].into_iter(), after(200));
        }
        assert!(news.take(after(210)).is_empty(), "it has not gone quiet yet");
        assert_eq!(news.due(), Some(after(200) + SILENCE));
        let told = news.take(after(200) + SILENCE);
        assert_eq!(told.iter().map(|(file, _)| file).collect::<BTreeSet<_>>(), files.iter().collect());
        assert_eq!(told.len(), files.len());
        news.told(&told, after(360));
        assert!(news.take(after(2000)).is_empty());
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_replaced_file_is_told_at_once_if_it_is_whole() {
        let (mut news, path, after) = told_file("replaced");
        let new = path.with_extension("new");
        fs::write(&new, "2").unwrap();
        fs::rename(&new, &path).unwrap();
        assert_eq!(hear(&mut news, &path, What::Replaced, after(200)), [MOVED]);
        assert!(hear(&mut news, &path, What::Moved, after(210)).is_empty() && news.take(after(300)).is_empty());
        // git removes a file and writes a new one in the same place: we cannot know whether it is complete.
        fs::remove_file(&path).unwrap();
        fs::write(&path, "3").unwrap();
        assert!(hear(&mut news, &path, What::Replaced, after(400)).is_empty());
        assert_eq!(hear(&mut news, &path, What::Moved, after(410)), [MOVED]);
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn lost_edits_are_found() {
        let _alone = lock(&ALONE);
        let folder = std::env::temp_dir().join(format!("geckon-search-{}", std::process::id()));
        for (name, text) in [("a", "1"), ("src/b", "2"), ("node_modules/c", "3")] {
            let path = folder.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let hour = Duration::from_secs(3600);
        let user = |folder: &Path, since| User { folder: folder.into(), container: "1".into(), since };
        let (now, folders) = (SystemTime::now(), |lost: &[PathBuf]| lost_in(lost).0);
        *USERS.lock().unwrap() = vec![user(&folder, now - hour), user(&folder.join("src"), now)];
        assert_eq!(folders(&["/".into()]), std::slice::from_ref(&folder));
        assert_eq!(folders(&[folder.join("src/x"), folder.join("src")]), [folder.join("src")]);
        assert!(folders(&["/nowhere".into()]).is_empty());
        USERS.lock().unwrap().push(user(&std::env::home_dir().unwrap(), now));
        assert_eq!(folders(&["/".into()]), std::slice::from_ref(&folder));

        let find = || {
            let ((lost, marks), (sender, found)) = (channel(), channel());
            lost.send(folder.clone()).unwrap();
            drop(lost);
            search(&marks, &sender);
            drop(sender);
            found.iter().collect::<BTreeSet<Change>>()
        };
        // A network test nearby takes all descriptors for a moment, and the folder does not open: we search again.
        let expected = BTreeSet::from(["a", "src", "src/b", "node_modules"].map(|name| (folder.join(name), What::Moved)));
        assert!(
            (0..20).any(|_| find() == expected || {
                sleep(Duration::from_millis(50));
                false
            }),
            "{:?}",
            find()
        );
        *USERS.lock().unwrap() = vec![user(&folder, now + hour)];
        assert!(find().is_empty(), "the container was started after these edits");
        USERS.lock().unwrap().clear();
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn service_files_do_not_keep_a_project_awake() {
        let edits = ["src/App.tsx", ".env", ".idea/workspace.xml", ".vscode/x", "app.log", "a.txt~", ".DS_Store", ".a.swp"];
        assert_eq!(edits.map(|path| by_hand(Path::new(path))), [true, true, false, false, false, false, false, false]);
    }

    #[test]
    fn somebody_has_saved_a_file() {
        let files = |count: usize, name: &str, sign: char| vec![(PathBuf::from(name), sign); count];
        assert!(saved(&files(1, "a.js", EDITED)) && saved(&files(FEW, "a.js", MOVED)));
        assert!(!saved(&[]) && !saved(&files(FEW + 1, "a.js", EDITED)), "git or a build");
        assert!(!saved(&files(1, "a.js", CLOSED)) && !saved(&files(1, "app.log", EDITED)));
        assert!(saved(&[files(1, "app.log", EDITED), files(1, "a.js", CLOSED), files(1, "b.js", EDITED)].concat()));
    }
}
