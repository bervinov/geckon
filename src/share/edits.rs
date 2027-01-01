//! Edits on the Mac: how we learn about them and when Linux believes us.
//!
//! Folders that containers use are reported by FSEvents (src/folders.rs), files that are in use right now by kqueue: it is
//! there before the call that changed the file has returned. heed.rs is about the edits that programs wait for.
//! Whatever we learn adds one to a counter in the memory of Linux, and the driver compares it with what it was when it
//! asked.

use super::*;

/// Grows with every change: this shows that an answer went out of date while it was being prepared.
pub(super) static CHANGES: AtomicU64 = AtomicU64::new(0);
/// How many changes we have already made ourselves at the request of Linux.
pub(super) static EDITS: AtomicU64 = AtomicU64::new(0);
/// The number of the set of folders that FSEvents watches, and the folders themselves.
pub(super) static WATCH: AtomicU32 = AtomicU32::new(1);
pub(super) static ROOTS: LazyLock<RwLock<HashSet<Key>>> = LazyLock::new(Default::default);
pub(super) static FOLLOWED: Mutex<Vec<Followed>> = Mutex::new(Vec::new());
/// Files and folders mounted into containers that were replaced on the Mac: the one Linux knows and the one there now.
static REPLACED: RwLock<Vec<(Key, Key)>> = RwLock::new(Vec::new());
/// How many such replacements there were. Usually none, and then there is no need to look at the list.
pub(super) static REPLACEMENTS: AtomicU64 = AtomicU64::new(0);
/// How long to wait for Linux to close the old file.
pub(super) const CLOSING: Duration = Duration::from_millis(20);
pub(super) static SHARES: [OnceLock<Arc<Share>>; 8] = [const { OnceLock::new() }; 8];

/// The macOS kernel puts an event about a file here before the call that changed the file returns.
// SAFETY: creates a queue, does not touch memory. If it fails, this is -1: no
// eye opens, and we learn about edits of files as we do where there are no eyes.
pub(super) static EVENTS: LazyLock<c_int> = LazyLock::new(|| unsafe { libc::kqueue() });
/// How many files and folders we watch. Each of them takes a descriptor.
pub(super) static EYES: AtomicU64 = AtomicU64::new(0);
/// Other programs need descriptors too, and so do we for sockets and open files. A Mac with 8 GB has
/// 30,720 for everybody, so we take no more than a sixth of the common limit and a third of our own.
// SAFETY: each call gets a place of the size that it expects.
pub(super) static MOST_EYES: LazyLock<u64> = LazyLock::new(|| unsafe {
    let (mut all, mut size): (c_int, usize) = (0, size_of::<c_int>());
    libc::sysctlbyname(c"kern.maxfiles".as_ptr(), (&raw mut all).cast(), &mut size, std::ptr::null_mut(), 0);
    let mut own: libc::rlimit = std::mem::zeroed();
    libc::getrlimit(libc::RLIMIT_NOFILE, &mut own);
    (all as u64 / 6).min(own.rlim_cur / 3).min(30_000)
});
/// The file was asked about again, and this many milliseconds have passed: it will probably be asked about more.
pub(super) const AGAIN: u64 = if cfg!(test) { 5 } else { 300 };
/// A folder from `SHARES` and the number of a file in it.
type FileId = (usize, u64);
/// What Linux will ask again after the next message from the Mac. This is what we changed ourselves: another
/// program's edit could merge with our event. And folders without an eye that were used since the last message.
/// Whoever holds this lock handles the events.
pub(super) static MIXED: LazyLock<Mutex<HashSet<FileId>>> = LazyLock::new(Default::default);
const MOST_MIXED: usize = 10_000;
/// How many files we are renaming now. This request does not have the number of the file itself.
static RENAMES: AtomicU32 = AtomicU32::new(0);
/// Files that are being edited: the next edit of such a file is told at once.
pub(super) static EXPECTED: LazyLock<Mutex<HashMap<FileId, Arc<Path>>>> = LazyLock::new(Default::default);
const MOST_EXPECTED: usize = 1000;
/// Whom we tell. It is called even while `MIXED` is held.
pub(super) static ON_EDIT: OnceLock<Tell> = OnceLock::new();
type Tell = Box<dyn Fn(&Path, Sight) + Send + Sync>;
/// How long the thread `look_out` rests if a write of the container itself has woken it or if somebody
/// writes to a file on the Mac nonstop. An edit in an editor is 2-6 events, and they fit into `TURNS`.
pub(super) const REST: Duration = Duration::from_millis(5);
const TURNS: u32 = 16;
/// How many times we began to watch.
static LOOKED: AtomicU64 = AtomicU64::new(0);
pub(super) static BEGAN: LazyLock<Instant> = LazyLock::new(Instant::now);

/// Opening a descriptor costs 10 µs, and a program in a container should not wait for it.
pub(super) enum Later {
    Watch(usize, u64),
    /// Check everything that no eye watches, see `doubt`.
    Check,
}

pub(super) static LATER: LazyLock<Sender<Later>> = LazyLock::new(|| {
    let (sender, work) = channel();
    spawn(move || {
        while let Ok(first) = work.recv() {
            sleep(Duration::from_millis(20)); // waking the thread for every file would cost more than the work itself
            for job in std::iter::once(first).chain(work.try_iter()) {
                match job {
                    Later::Watch(index, id) => _ = SHARES[index].get().and_then(|share| share.cover(id)),
                    Later::Check => check_everything(),
                }
            }
        }
    });
    sender
});

/// How many times containers have changed names in the folders: created, deleted, renamed.
pub(super) static NAMED: AtomicU64 = AtomicU64::new(0);

/// Eyes that are no longer needed, usually on deleted files.
static CLOSED: LazyLock<Sender<Eye>> = LazyLock::new(|| {
    let (sender, work) = channel();
    // An eye that is not closed takes the place of one that would be opened instead.
    let crowded = || EYES.load(SeqCst) > *MOST_EYES / 6 * 4;
    spawn(move || close_in_calm(&work, || NAMED.load(SeqCst), |eye: &Eye| crowded() || eye.is_large()));
    sender
});

/// We do not hold the disk space of a deleted file longer than this.
pub(super) const WIPED_IN: Duration = Duration::from_secs(1);

/// To close the eye on a deleted file is to wipe the file off the drive, and while macOS does it, new files and folders wait.
/// So we close it when `names` stops growing: the containers are not busy with names. Except those whose space is needed now.
pub(super) fn close_in_calm<T>(work: &Receiver<T>, names: impl Fn() -> u64, now: impl Fn(&T) -> bool) {
    const CALM: Duration = Duration::from_millis(20);
    const AT_ONCE: usize = 16;
    while let Ok(first) = work.recv() {
        let (mut waiting, until) = (Vec::new(), Instant::now() + WIPED_IN);
        waiting.extend(Some(first).filter(|one| !now(one)));
        while !waiting.is_empty() {
            let seen = names();
            sleep(CALM);
            waiting.extend(work.try_iter().filter(|one| !now(one)));
            while !waiting.is_empty() && (names() == seen || Instant::now() > until) {
                waiting.truncate(waiting.len().saturating_sub(AT_ONCE));
            }
        }
    }
}

/// The path that FSEvents watches, and which file was there last time.
pub(super) struct Followed {
    pub(super) path: CString,
    seen: Option<(Key, libc::mode_t)>,
    /// We have already waited for the sake of this new file: the old one will probably be in use for a long time.
    waited: Option<Key>,
}

/// From now on macOS reports changes in these folders and only in them.
pub fn watch<'a>(folders: impl Iterator<Item = &'a str>) {
    let mut followed = FOLLOWED.lock().unwrap();
    let before = std::mem::take(&mut *followed);
    for path in folders.filter_map(|path| CString::new(path).ok()) {
        let old = before.iter().find(|old| old.path == path);
        followed.push(Followed { seen: old.and_then(|old| old.seen), waited: old.and_then(|old| old.waited), path });
    }
    heed::only_in(&followed.iter().map(|root| Path::new(OsStr::from_bytes(root.path.as_bytes()))).collect::<Vec<_>>());
    drop(followed);
    find_roots();
}

/// The folder could be moved, and macOS watches the path, not the folder itself.
pub fn find_roots() {
    static ONE: Mutex<()> = Mutex::new(()); // called both by the service of macOS and by the one who looks after the containers
    let _one = ONE.lock().unwrap();
    let paths: Vec<CString> = FOLLOWED.lock().unwrap().iter().map(|root| root.path.clone()).collect();
    let keys: HashSet<Key> = paths.iter().filter_map(|path| Some(on_path(path)?.0)).collect();
    let mut roots = ROOTS.write().unwrap();
    let lost: Vec<Key> = roots.difference(&keys).copied().collect();
    *roots = keys;
    let mounted = roots.clone();
    drop(roots);
    paths.iter().for_each(|path| _ = look(path));
    heed::mounted(mounted.into_iter());
    if !lost.is_empty() {
        let old = WATCH.fetch_add(1, SeqCst); // from this minute until `carry_over` we trust nobody
        shares().for_each(|share| share.carry_over(&lost, old));
    }
    // The earlier folders are still watched, but Linux may have learned something about a new one before that.
    // As after a message from the Mac, only what an event will report at once stays valid.
    arrived(true);
}

/// What lies at this path. The container could have put a link in its place, but it cannot get out through it: a path
/// fits only if it has no links.
fn on_path(path: &CStr) -> Option<(Key, libc::mode_t)> {
    const AT_SYMLINK_NOFOLLOW_ANY: c_int = 0x800;
    // SAFETY: a structure of numbers, zeros are fine for it.
    let mut st: stat = unsafe { zeroed() };
    let flags = libc::AT_SYMLINK_NOFOLLOW | AT_SYMLINK_NOFOLLOW_ANY;
    // SAFETY: the path ends with a zero, macOS writes into `st`.
    let found = unsafe { libc::fstatat(libc::AT_FDCWD, path.as_ptr(), &mut st, flags) } == 0;
    found.then(|| (Key::of(&st), st.st_mode & libc::S_IFMT))
}

/// git, vim and JetBrains do not edit a file but put a new one in its place, and a build deletes and creates a folder.
/// The container they are mounted into would be left with a file that is gone, so now the new one stands behind it.
/// While the old one is still there or open, the container works with it, as in Linux itself.
pub(super) fn look(path: &CStr) -> Option<Key> {
    let now = on_path(path)?;
    let mut followed = FOLLOWED.lock().unwrap();
    let root = followed.iter_mut().find(|root| *root.path == *path)?;
    match root.seen {
        Some((old, kind)) if old != now.0 && (kind != now.1 || !replace(old, now.0)) => {}
        _ => root.seen = Some(now),
    }
    Some(now.0)
}

pub(super) fn replace(old: Key, new: Key) -> bool {
    let nodes = |key: Key| shares().filter_map(move |share| Some((share, share.find(&key)?)));
    let mut pairs = REPLACED.read().unwrap().clone();
    pairs.push((old, old));
    pairs.retain(|pair| nodes(pair.0).next().is_some()); // Linux has already forgotten the others
    let mut found = Vec::new();
    for pair in pairs.iter_mut().filter(|pair| pair.1 == old) {
        found.extend(nodes(pair.0));
        pair.1 = new;
    }
    let busy = || found.iter().any(|(share, id)| !share.opened(*id).is_empty());
    if !found.is_empty() && (exists(old) || busy()) {
        return false;
    }
    *REPLACED.write().unwrap() = pairs;
    REPLACEMENTS.fetch_add(u64::from(!found.is_empty()), SeqCst);
    found.into_iter().for_each(|(share, id)| share.renewed(id));
    true
}

/// The numbers by which Linux knows this file of the Mac: after replacements there can be several.
pub(super) fn holders(key: Key) -> Vec<(&'static Arc<Share>, u64)> {
    let replaced: Vec<Key> = REPLACED.read().unwrap().iter().filter(|pair| pair.1 == key).map(|pair| pair.0).collect();
    let nodes = |key: Key| shares().filter_map(move |share| Some((share, share.find(&key)?)));
    replaced.into_iter().chain([key]).flat_map(nodes).collect()
}

pub(super) fn exists(key: Key) -> bool {
    Name::new(key, c"").and_then(|path| Place::Path(path.path()).stat()).err() != Some(libc::ENOENT)
}

/// Which file on the Mac stands behind the one Linux knows.
pub(super) fn current(key: Key) -> Key {
    counterpart(key, |pair| pair)
}

/// And as which file Linux knows this file of the Mac.
pub(super) fn known(key: Key) -> Key {
    counterpart(key, |(known, current)| (current, known))
}

fn counterpart(key: Key, order: impl Fn((Key, Key)) -> (Key, Key)) -> Key {
    if REPLACEMENTS.load(SeqCst) == 0 {
        return key;
    }
    REPLACED.read().unwrap().iter().map(|&pair| order(pair)).find(|pair| pair.0 == key).map_or(key, |pair| pair.1)
}

/// A file has changed on the Mac. `moved`: it appeared, vanished or was renamed.
pub fn changed(path: &Path, moved: bool) {
    settle(false); // the VM may be asleep, and a deleted file must not take space until it wakes up
    let find = |path: &Path| {
        let path = CString::new(path.as_os_str().as_bytes()).ok()?;
        Some(Key::of(&Place::Path(&path).stat().ok()?))
    };
    let file = find(path);
    let parent = path.parent().filter(|_| moved).and_then(find);
    if file.is_none() && parent.is_none() {
        return doubt(); // the folder has just been renamed, and we can no longer learn whose file it is
    }
    let mut keys = vec![file, parent];
    if REPLACEMENTS.load(SeqCst) > 0 {
        keys.extend([file.map(known), parent.map(known)]);
    }
    for share in shares() {
        for id in keys.iter().flatten().filter_map(|key| share.find(key)) {
            CHANGES.fetch_add(1, SeqCst);
            share.counter(id, |counter| counter.fetch_add(1, SeqCst));
        }
    }
}

/// Something has changed, and what it was we cannot find out: neither the file nor its folder is in its place. Usually it is `rm -r`,
/// which does not concern the rest, but the folder may have been renamed. Files with an eye are known anyway, the others we compare
/// ourselves. The same when macOS itself has lost the events.
pub fn doubt() {
    if !DOUBTFUL.swap(true, SeqCst) {
        let _ = LATER.send(Later::Check);
    }
}

static DOUBTFUL: AtomicBool = AtomicBool::new(false);
/// To compare more than this takes longer than to ask again.
const MOST_CHECKED: usize = 20_000;

fn check_everything() {
    DOUBTFUL.store(false, SeqCst);
    for share in shares() {
        let mut list = Vec::new();
        for shard in &share.nodes {
            let shard = shard.read().unwrap();
            let blind = shard.nodes.iter().filter(|(_, node)| node.eye.is_none() && node.kept.is_none());
            list.extend(blind.map(|(&id, node)| (id, node.key, node.changed, node.folder)));
        }
        if list.len() > MOST_CHECKED {
            return forget_everything();
        }
        for (id, key, before, folder) in list {
            if key.dev != share.dev {
                share.outdated(id); // a server may have gone, and a foreign disk may have fallen asleep
                continue;
            }
            let path = Name::new(current(key), c"");
            let now = path.and_then(|path| Place::Path(path.path()).stat()).map(|st| (st.st_ctime, st.st_ctime_nsec)).ok();
            // The name of the deleted file is gone from the folder, and it is the folder that Linux will ask about.
            if now.is_none() && !folder || now == Some(before) {
                continue;
            }
            if let Some((node, now)) = share.shard(id).write().unwrap().nodes.get_mut(&id).zip(now) {
                node.changed = now;
            }
            share.outdated(id);
        }
    }
}

/// macOS has lost events: everything that Linux remembers could be out of date.
pub fn forget_everything() {
    CHANGES.fetch_add(1, SeqCst);
    for share in shares() {
        for id in 0..COUNTERS {
            share.counter(id, |counter| counter.fetch_add(1, SeqCst));
        }
    }
}

/// A message is about to get into Linux. Linux will learn before it what has changed on the Mac until now.
/// A message from the internet has nothing to do with file edits, events that have already come are enough for it.
pub fn arrived(from_mac: bool) {
    settle(from_mac);
    if from_mac {
        for share in shares() {
            share.slot(MESSAGES, |count| count.fetch_add(1, SeqCst));
        }
    }
}

/// macOS tells us about edits by others in the files named in `expect` sooner than FSEvents does: that one waits
/// until the file is closed and 10 ms more. `tell` must neither wait nor call share: it is called under a lock.
pub fn on_edit(tell: impl Fn(&Path, Sight) + Send + Sync + 'static) {
    let _ = ON_EDIT.set(Box::new(tell));
}

/// This file is being edited and probably will be again. Files mounted into containers on their own
/// do not count: if such a file is replaced by another one, `find_roots` has to do its work first.
pub fn expect(path: &Path) {
    let Ok(text) = CString::new(path.as_os_str().as_bytes()) else { return };
    let Ok(st) = Place::Path(&text).stat() else { return };
    if st.st_mode & libc::S_IFMT != libc::S_IFREG || FOLLOWED.lock().unwrap().iter().any(|root| root.path == text) {
        return;
    }
    for share in shares() {
        let Some(id) = share.find(&Key::of(&st)) else { continue };
        if share.first_request(id, 0) {
            share.cover(id);
        }
        let mut expected = EXPECTED.lock().unwrap();
        if expected.len() >= MOST_EXPECTED {
            expected.clear();
        }
        expected.insert((share.index, id), path.into());
        keep_looking();
    }
}

pub(super) fn keep_looking() {
    static START: Once = Once::new();
    START.call_once(|| spawn(look_out));
}

/// An event lies there until somebody calls `settle`. So as not to wait for that, this thread calls it too.
fn look_out() {
    let mut pace = Pace { since: Instant::now(), turns: 0 };
    loop {
        let mut events = libc::pollfd { fd: *EVENTS, events: libc::POLLIN, revents: 0 };
        // SAFETY: one entry, and it lives longer than the call.
        unsafe { libc::poll(&mut events, 1, -1) };
        let foreign = settle(false);
        if pace.is_time_to_rest(foreign, Instant::now()) {
            sleep(REST);
        }
    }
}

/// How many times `look_out` has woken up since this time.
pub(super) struct Pace {
    pub(super) since: Instant,
    pub(super) turns: u32,
}

impl Pace {
    pub(super) fn is_time_to_rest(&mut self, foreign: bool, now: Instant) -> bool {
        if now > self.since + REST {
            *self = Pace { since: now, turns: 0 };
        }
        self.turns += 1;
        !foreign || self.turns > TURNS
    }
}

/// Handles the events that have already happened. Returns whether anybody but us has changed anything.
pub(super) fn settle(message: bool) -> bool {
    if EYES.load(SeqCst) == 0 && !message {
        return false;
    }
    let mut foreign = false;
    let mut mixed = MIXED.lock().unwrap();
    // SAFETY: a structure of numbers, zeros are fine for it.
    let mut list: [libc::kevent64_s; 32] = unsafe { zeroed() };
    loop {
        // With a zero timeout instead of this flag the same call takes a hundred times
        // longer: 13 µs, not 0.13. SAFETY: macOS writes into `list`, not past its length.
        let count = unsafe {
            let (nothing, flag) = (std::ptr::null(), libc::KEVENT_FLAG_IMMEDIATE);
            libc::kevent64(*EVENTS, nothing, 0, list.as_mut_ptr(), list.len() as c_int, flag, std::ptr::null())
        };
        for event in &list[..count.max(0) as usize] {
            let (index, id) = ((event.udata >> 56) as usize, event.udata & u64::MAX >> 8);
            let Some(share) = SHARES[index].get() else { continue };
            let gone = event.fflags & libc::NOTE_DELETE != 0;
            let expected = match EXPECTED.lock().unwrap() {
                mut files if gone => files.remove(&(index, id)),
                files if event.fflags & (libc::NOTE_WRITE | libc::NOTE_EXTEND) != 0 => files.get(&(index, id)).cloned(),
                _ => None,
            };
            if gone {
                share.uncover(id);
            }
            let renamed = event.fflags & libc::NOTE_RENAME != 0 && RENAMES.load(SeqCst) > 0;
            // A container has deleted the file. Linux knows that itself, and the file shares its counter with others.
            let removed = gone && {
                let place = share.shard(id).read().unwrap().nodes.get(&id).map(|node| (node.dir, node.others.is_some()));
                place.is_some_and(|(dir, others)| !others && share.is_ours(dir))
            };
            if renamed || removed || share.is_ours(id) {
                mixed.insert((index, id));
                heed::mixed(index, id, event.fflags);
            } else {
                share.outdated(id);
                foreign = true;
                let heeded = heed::noticed(index, id, event.fflags);
                if let (false, Some(path), Some(tell)) = (heeded, expected, ON_EDIT.get()) {
                    tell(&path, if gone { Sight::Replaced } else { Sight::Written });
                }
            }
            if gone {
                let dir = share.shard(id).read().unwrap().nodes.get(&id).map_or(0, |node| node.dir);
                heed::gone(share, id, !(renamed || share.is_ours(id) || share.is_ours(dir)));
            }
        }
        if count < list.len() as c_int {
            break;
        }
    }
    if message && !mixed.is_empty() {
        ask_again(&mut mixed);
    }
    foreign
}

fn ask_again(mixed: &mut HashSet<(usize, u64)>) {
    let known = |share: &Share, id: u64| share.shard(id).read().unwrap().nodes.contains_key(&id);
    mixed
        .drain()
        .filter_map(|(index, id)| Some((SHARES[index].get()?, id)))
        .filter(|(share, id)| known(share, *id)) // Linux has already forgotten the others
        .for_each(|(share, id)| share.outdated(id));
}

/// A file or a folder opened only for the sake of events.
pub(super) struct Eye {
    file: std::fs::File,
    /// Its number in order.
    pub(super) number: u64,
}

impl Eye {
    fn open(path: &CStr, index: usize, id: u64, most: u64) -> Option<Eye> {
        if EYES.load(SeqCst) >= most {
            return None;
        }
        let fd = open(path, libc::O_EVTONLY, 0).ok()?;
        let event = libc::kevent64_s {
            ident: fd.as_raw_fd() as u64,
            filter: libc::EVFILT_VNODE,
            flags: libc::EV_ADD | libc::EV_CLEAR,
            fflags: libc::NOTE_DELETE
                | libc::NOTE_WRITE
                | libc::NOTE_EXTEND
                | libc::NOTE_ATTRIB
                | libc::NOTE_LINK
                | libc::NOTE_RENAME
                | libc::NOTE_REVOKE,
            data: 0,
            udata: (index as u64) << 56 | id,
            ext: [0; 2],
        };
        // SAFETY: `event` lives longer than the call, we ask for nothing back.
        let added = unsafe { libc::kevent64(*EVENTS, &event, 1, null_mut(), 0, 0, std::ptr::null()) };
        (added == 0).then(|| {
            EYES.fetch_add(1, SeqCst);
            Eye { file: fd.into(), number: LOOKED.fetch_add(1, SeqCst) }
        })
    }
}

impl Eye {
    /// The space of such a file may be needed right away.
    fn is_large(&self) -> bool {
        self.file.metadata().is_ok_and(|about| about.len() > 1 << 20)
    }
}

impl Drop for Eye {
    fn drop(&mut self) {
        EYES.fetch_sub(1, SeqCst);
    }
}

/// While this lives, events about these files are caused by us and not by programs on the Mac.
pub(super) struct Ours<'a> {
    share: &'a Share,
    ids: [u64; 2],
    rename: bool,
    /// When it began, if anybody needs that.
    started: Option<u64>,
}

impl Drop for Ours<'_> {
    fn drop(&mut self) {
        settle(false);
        EDITS.fetch_add(1, SeqCst);
        RENAMES.fetch_sub(self.rename.into(), SeqCst);
        for id in self.ids.into_iter().filter(|&id| id != 0) {
            if let Some(node) = self.share.shard(id).read().unwrap().nodes.get(&id) {
                node.wrote.store(heed::requests(), SeqCst);
                node.ours.fetch_sub(1, SeqCst);
            }
        }
        self.started.into_iter().for_each(heed::ended);
    }
}

impl Share {
    /// Is this the first request to watch the file, at least `after` milliseconds after we learned about it?
    pub(super) fn first_request(&self, id: u64, after: u64) -> bool {
        let now = BEGAN.elapsed().as_millis() as u64;
        let ripe = |node: &Node| node.told != LATE && now >= node.told + after;
        if !self.shard(id).read().unwrap().nodes.get(&id).is_some_and(ripe) {
            return false;
        }
        let mut shard = self.shard(id).write().unwrap();
        let node = shard.nodes.get_mut(&id).filter(|node| ripe(node));
        node.map(|node| node.told = LATE).is_some()
    }

    /// An eye for speed. Such eyes do not take the last sixth: it is for those we cannot do without, see `keep_eye`.
    pub(super) fn cover(&self, id: u64) -> Option<()> {
        self.cover_among(id, *MOST_EYES / 6 * 5)
    }

    /// Watches the file if there are fewer eyes than this so far.
    pub(super) fn cover_among(&self, id: u64, most: u64) -> Option<()> {
        let key = self.node(id).ok().filter(|spot| spot.key.dev == self.dev)?.key;
        let path = Name::new(key, c"").ok()?;
        let eye = Eye::open(path.path(), self.index, id, most)?;
        let changed = {
            let mut shard = self.shard(id).write().unwrap();
            // The file could have been replaced while we were opening the old one.
            let node = shard.nodes.get_mut(&id).filter(|node| current(node.key) == key)?;
            node.eye = Some(eye);
            node.changed
        };
        let mut mixed = MIXED.lock().unwrap(); // before the check: after it a new edit could be added
        match Place::Path(path.path()).stat() {
            // While we were not watching nothing has changed, and there is no need to ask again.
            Ok(now) if changed == (now.st_ctime, now.st_ctime_nsec) => _ = mixed.remove(&(self.index, id)),
            Ok(_) => {}
            // The file has been deleted. The event about it is handled already or will now be lost with the eye.
            Err(_) => {
                self.uncover(id);
                self.outdated(id);
            }
        }
        Some(())
    }

    /// This file need not be watched any more. Linux cannot trust earlier answers about it now, and
    /// if it asks about the file more than once, the eye opens again, now for the sake of speed.
    pub(super) fn close_eye(&self, id: u64) {
        self.uncover(id);
        if let Some(node) = self.shard(id).write().unwrap().nodes.get_mut(&id) {
            node.told = BEGAN.elapsed().as_millis() as u64;
        }
        self.outdated(id);
    }

    /// macOS no longer watches the folders in `lost`, but watches the others as before: their nodes move into the new set, and Linux
    /// does not ask about them again. About files in the lost folders it asks after `arrived`, and about directories after this.
    fn carry_over(&self, lost: &[Key], old: u32) {
        let mut inside: HashSet<u64> = lost.iter().filter_map(|key| self.find(key)).collect();
        if !inside.is_empty() {
            let mut places = Vec::new();
            for shard in &self.nodes {
                for (&id, node) in &shard.read().unwrap().nodes {
                    places.push((id, node.dir));
                    places.extend(node.others.iter().flat_map(|others| others.0.iter().map(|other| (id, other.0))));
                }
            }
            loop {
                let more: Vec<u64> =
                    places.iter().filter(|(id, dir)| inside.contains(dir) && !inside.contains(id)).map(|place| place.0).collect();
                if more.is_empty() {
                    break;
                }
                inside.extend(more);
            }
        }
        let current = WATCH.load(SeqCst);
        let mut folders = Vec::new();
        for shard in &self.nodes {
            for (id, node) in &mut shard.write().unwrap().nodes {
                if !inside.contains(id) {
                    node.watched = if node.watched == old { current } else { node.watched };
                } else if node.folder && node.eye.is_none() {
                    folders.push(*id);
                }
            }
        }
        folders.into_iter().for_each(|id| self.outdated(id));
    }

    /// Another file of the Mac is behind this number now, and everything we knew about the old one is no longer valid.
    fn renewed(&self, id: u64) {
        self.uncover(id);
        if let Some(node) = self.shard(id).write().unwrap().nodes.get_mut(&id) {
            node.told = BEGAN.elapsed().as_millis() as u64;
            (node.watched, node.changed, node.reader, node.small) = (0, (0, 0), Weak::new(), None);
            // A new file has a count of edits of its own, and it may be equal to the old one.
            node.own = (self.counted && node.key.dev == self.dev).then(|| Arc::new(Own::renewed()));
        }
        self.outdated(id);
    }

    /// The request did not find the file. Is it worth repeating? None: the file is not one of the mounted ones.
    pub(super) fn renew(&self, id: u64, before: u64, patient: bool) -> Option<bool> {
        let gone = self.node(id).ok()?.key;
        let renewed = || REPLACEMENTS.load(SeqCst) != before;
        let root = |root: &&mut Followed| root.seen.is_some_and(|seen| seen.0 == gone);
        let path = FOLLOWED.lock().unwrap().iter_mut().find(root).map(|root| root.path.clone());
        let Some(path) = path else { return renewed().then_some(true) }; // replaced by another thread
        let start = Instant::now();
        let (mut hurried, mut last) = (false, false);
        loop {
            let now = look(&path);
            if renewed() {
                return Some(true);
            }
            if now == Some(gone) {
                return None; // the file is there, something in this folder was not found
            }
            if !self.closing(gone) {
                // The old one could have been closed this very moment, already after `look`.
                if std::mem::replace(&mut last, true) {
                    return Some(false);
                }
                continue;
            }
            if !patient || start.elapsed() > CLOSING {
                if let Some(root) = FOLLOWED.lock().unwrap().iter_mut().find(root) {
                    root.waited = now;
                }
                return Some(true);
            }
            if !std::mem::replace(&mut hurried, true) {
                hurry();
            }
            sleep(Duration::from_micros(100));
        }
    }

    /// The Mac has another file in place of this one, and the old one is still open. The program may have closed it,
    /// but the message is on its way: Linux reports files opened for reading after 10 ms, many at once.
    pub(super) fn closing(&self, key: Key) -> bool {
        let followed = FOLLOWED.lock().unwrap();
        let Some(root) = followed.iter().find(|root| root.seen.is_some_and(|seen| seen.0 == key)) else { return false };
        let now = on_path(&root.path).filter(|now| now.0 != key && now.1 == libc::S_IFREG && root.waited != Some(now.0));
        drop(followed);
        now.is_some() && holders(key).iter().any(|(share, id)| !share.opened(*id).is_empty())
    }

    /// A name of the file is deleted, perhaps the last one. An open file would go on taking space on the disk.
    fn uncover(&self, id: u64) {
        let eye = self.shard(id).write().unwrap().nodes.get_mut(&id).and_then(|node| node.eye.take());
        let _ = eye.map(|eye| CLOSED.send(eye));
    }

    /// Declares that we are going to change these files now. Except those that we do not watch and are not about to.
    pub(super) fn ours(&self, ids: [u64; 2], rename: bool) -> Ours<'_> {
        RENAMES.fetch_add(rename.into(), SeqCst);
        let started = heed::any().then(heed::started);
        let mark = |id: u64| {
            let shard = self.shard(id).read().unwrap();
            let node = shard.nodes.get(&id).filter(|node| id != 0 && (node.eye.is_some() || heed::any()));
            node.map_or(0, |node| {
                node.ours.fetch_add(1, SeqCst);
                id
            })
        };
        Ours { share: self, ids: ids.map(mark), rename, started }
    }

    pub(super) fn is_ours(&self, id: u64) -> bool {
        self.shard(id).read().unwrap().nodes.get(&id).is_some_and(|node| node.ours.load(SeqCst) > 0)
    }

    pub(super) fn outdated(&self, id: u64) {
        CHANGES.fetch_add(1, SeqCst);
        self.counter(id, |counter| counter.fetch_add(1, SeqCst));
    }

    fn counter<T: Default>(&self, id: u64, action: impl FnOnce(&AtomicU32) -> T) -> T {
        self.slot(id % COUNTERS, action)
    }

    pub(super) fn slot<T: Default>(&self, index: u64, action: impl FnOnce(&AtomicU32) -> T) -> T {
        let counters = self.counters.load(SeqCst);
        // SAFETY: Linux has named the place for the counters at its start (`init`). All of it is in its memory, aligned, and lives
        // as long as the virtual machine. `index` is at most MESSAGES, the last of them. Both sides change them, hence the atomics.
        if counters.is_null() { T::default() } else { action(unsafe { &*counters.add(index as usize) }) }
    }

    pub(super) fn change(&self, id: u64) -> u32 {
        self.counter(id, |counter| counter.load(SeqCst))
    }

    /// Taken before touching the file, so that a change in the meantime is not missed.
    pub(super) fn sample(&self, dir: &Spot) -> Sample {
        let sample = Sample {
            changes: CHANGES.load(SeqCst),
            ended: seal::now(),
            parent: self.change(dir.id),
            messages: dir.messages,
            looked: LOOKED.load(SeqCst),
        };
        if !dir.covered {
            let mut mixed = MIXED.lock().unwrap(); // after the counter: a message could have come just now
            mixed.insert((self.index, dir.id));
            if mixed.len() > MOST_MIXED {
                ask_again(&mut mixed); // there may be no messages from the Mac for a week
            }
        }
        sample
    }
}
