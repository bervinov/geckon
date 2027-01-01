//! Mac folders inside Linux: answers to the requests of the FUSE file system.
//!
//! A small request is carried out right in the thread of the VM's processor while that processor stands still,
//! so every system call matters here. Linux keeps everything it has learned, and it learns about changes
//! on the Mac from a page of counters shared with geckon: `changed` writes there.
//! The other half of the protocol is the driver in guest/modules.
//!
//! Linux may lag behind the Mac, but nobody can notice it: everything that comes from the Mac passes
//! through geckon, and Linux learns about file changes before it learns about anything that follows from them.
//! That is why `arrived` is called before every message, and access to files needs no checks.

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    ffi::{CStr, CString, OsStr},
    hash::{BuildHasherDefault, Hash, Hasher},
    mem::{size_of, zeroed},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::ffi::OsStrExt,
    },
    path::{Path, PathBuf},
    ptr::{null_mut, read_unaligned},
    sync::{
        Arc, Condvar, LazyLock, Mutex, Once, OnceLock, RwLock, Weak,
        atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, Ordering::SeqCst},
        mpsc::{Receiver, Sender, channel},
    },
    thread::sleep,
    time::{Duration, Instant},
};

use krun_devices::virtio::fs::{BACKEND, Backend, Ram, hurry};
use libc::{c_int, c_void, iovec, stat};

use crate::threads::spawn;

mod distant;
mod early;
mod edits;
mod heed;
mod list;
mod place;
mod posted;
mod proto;
mod seal;

#[cfg(test)]
mod fuzz;
#[cfg(test)]
mod hostile;
#[cfg(test)]
pub(crate) mod order;

pub use distant::{any as has_distant, is_distant};
pub use edits::{arrived, changed, doubt, expect, find_roots, on_edit, watch};
pub use heed::{Sight, State, state, turn_off};
pub use posted::settle_debts;
use {distant::Away, early::*, edits::*, list::*, place::*, proto::*, seal::Own};

const SHARDS: u64 = 16;

/// Errors are macOS codes, they are turned into Linux codes in the answer itself.
type Res<T> = Result<T, c_int>;

/// This module will serve the folders of the virtual machine.
pub fn install() {
    let _ = BACKEND.set(|root| {
        let index = shares().count();
        let share = SHARES[index].get_or_init(|| Arc::new(Share::new(root, index))).clone();
        distant::watch();
        share
    });
    let _ = krun_devices::virtio::vsock::ARRIVED.set(|| arrived(true));
    let _ = krun_devices::virtio::vsock::LEAVING.set(settle_debts);
}

fn shares() -> impl Iterator<Item = &'static Arc<Share>> {
    SHARES.iter().filter_map(OnceLock::get)
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Key {
    dev: i32,
    ino: u64,
}

impl Key {
    fn of(st: &stat) -> Key {
        Key { dev: st.st_dev, ino: st.st_ino }
    }
}

/// A file or a folder that Linux knows about. It can be reached by its number, without a name.
struct Node {
    key: Key,
    refs: u64,
    watched: u32,
    /// A file opened for reading: one is enough for everybody.
    reader: Weak<File>,
    /// A deleted file that is still in use.
    kept: Option<Arc<File>>,
    eye: Option<Eye>,
    /// How many of our changes are going on right now.
    ours: AtomicU32,
    /// How many requests to watch files there had been when the last of them ended (see heed.rs).
    wrote: AtomicU32,
    /// When Linux learned about this file, in milliseconds since the start. LATE: watching was already asked for.
    told: u64,
    /// When the file was changed, if we believe what Linux learned about it at first. ctime cannot be set back.
    changed: (i64, i64),
    /// The folder in which the file was found.
    dir: u64,
    /// And under what name, if macOS may fail to find it by its number: see `by_name`.
    name: Option<Box<CStr>>,
    /// Former names of a regular file that has several, at most `OTHERS`.
    others: Option<Box<Others>>,
    /// For a folder: the small files from its list.
    small: Option<Box<Small>>,
    /// How many times we changed the contents, if the file was opened for writing.
    own: Option<Arc<Own>>,
    /// The folder it lies in is watched, and the node is needed even if Linux does not know the file.
    child: bool,
    /// This is a directory.
    folder: bool,
    /// A directory that had nothing in it when it was last looked at.
    empty: bool,
}

const LATE: u64 = u64::MAX;
/// How many former names to remember for a file that has several.
const OTHERS: usize = 3;

/// Directory and name. Kept apart from the node: most files have one name, and no node needs spare bytes.
#[derive(Default)]
struct Others(Vec<(u64, Box<CStr>)>);

impl Node {
    fn new(st: &stat) -> Node {
        Node {
            key: Key::of(st),
            refs: 0,
            watched: 0,
            reader: Weak::new(),
            kept: None,
            eye: None,
            ours: AtomicU32::new(0),
            wrote: AtomicU32::new(0),
            told: BEGAN.elapsed().as_millis() as u64,
            changed: (st.st_ctime, st.st_ctime_nsec),
            dir: 0,
            name: None,
            others: None,
            small: None,
            own: None,
            child: false,
            folder: st.st_mode & libc::S_IFMT == libc::S_IFDIR,
            empty: false,
        }
    }
}

#[derive(Default)]
struct Nodes {
    nodes: Map<u64, Node>,
    ids: Map<Key, u64>,
    last: u64,
}

/// Everything needed to work with a node, without locking the table.
struct Spot {
    id: u64,
    key: Key,
    /// The number of the set of folders if FSEvents watches the node, otherwise 0.
    watched: u32,
    /// We learn about any change before Linux learns about anything else.
    covered: bool,
    /// Taken before touching the file, and so are the counters.
    messages: u32,
    kept: Option<Arc<File>>,
    own: Option<Arc<Own>>,
}

struct File {
    fd: OwnedFd,
    node: u64,
    append: AtomicBool,
    /// Where to write down that we have changed the file. One that is opened for writing has it.
    own: Option<Arc<Own>>,
}

impl File {
    fn new(fd: OwnedFd, node: u64) -> File {
        File { fd, node, append: AtomicBool::new(false), own: None }
    }

    /// O_RDONLY, O_WRONLY or O_RDWR.
    fn access(&self) -> c_int {
        // SAFETY: the descriptor is open while `self` lives.
        unsafe { libc::fcntl(self.fd.as_raw_fd(), libc::F_GETFL) & libc::O_ACCMODE }
    }
}

/// The order in which locks are taken, here and in the files next to this one:
///
/// 1. one of those under which the disk may be used: `LENDING`, `FOLLOWED`, `MIXED` or `ONE` in distant.rs. But not a
///    distant volume, its server may be gone: `LENDING` has a second lock for the sake of such volumes;
/// 2. `shard`, the lock of nodes. Only one at a time: a file and its folder may share it;
/// 3. `HEEDED`;
/// 4. any other. It is held for exactly one action, and no new ones are taken inside.
///
/// It is fine to skip a step, but not to go back. `forget` goes for `HEEDED` without letting go of the nodes, so
/// nothing from here is called under `HEEDED`: two threads would wait for each other forever. The channels `JOBS`,
/// `LATER` and `CLOSED` wait for nobody, they may be written to under any lock. `ON_EDIT` is called under `MIXED`
/// too: whoever has asked for news must neither wait nor call back here, it only puts them into its own channel.
struct Share {
    index: usize,
    root: Box<Path>,
    /// The disk of the folder itself. Other disks, network ones for example, may have no events.
    dev: i32,
    /// On this disk one can find out how many times a file was changed, see seal.rs.
    counted: bool,
    nodes: [RwLock<Nodes>; SHARDS as usize],
    files: [RwLock<Map<u64, Arc<File>>>; SHARDS as usize],
    next_file: AtomicU64,
    listings: Mutex<Vec<Listing>>,
    next_listing: AtomicU32,
    /// What Linux got from the latest lists: sums of the names in order. And how many there are in all.
    given: Mutex<(BTreeMap<u64, Vec<u64>>, usize)>,
    counters: AtomicPtr<AtomicU32>,
    /// More than one file was read in the previous folder.
    keen: AtomicBool,
}

#[derive(Clone, Copy)]
struct Sample {
    changes: u64,
    /// How many writes of ours have ended, see seal.rs.
    ended: u64,
    parent: u32,
    messages: u32,
    looked: u64,
}

impl Share {
    fn new(root: &Path, index: usize) -> Share {
        let path = CString::new(root.as_os_str().as_bytes()).unwrap_or_default();
        let st = Place::Path(&path).stat();
        let share = Share {
            index,
            root: root.into(),
            dev: st.as_ref().map_or(0, |st| st.st_dev),
            counted: seal::counts(&path),
            nodes: Default::default(),
            files: Default::default(),
            next_file: AtomicU64::new(1),
            listings: Mutex::new(Vec::new()),
            next_listing: AtomicU32::new(1),
            given: Mutex::default(),
            counters: AtomicPtr::new(null_mut()),
            keen: AtomicBool::new(false),
        };
        if let Ok(st) = st {
            share.shard(ROOT).write().unwrap().nodes.insert(ROOT, Node { refs: 1, ..Node::new(&st) });
        }
        share
    }

    fn shard(&self, id: u64) -> &RwLock<Nodes> {
        &self.nodes[(id % SHARDS) as usize]
    }

    fn node(&self, id: u64) -> Res<Spot> {
        let messages = self.slot(MESSAGES, |count| count.load(SeqCst));
        let (key, watched, covered, kept, own) = {
            let shard = self.shard(id).read().unwrap();
            let node = shard.nodes.get(&id).ok_or(libc::ESTALE)?;
            (node.key, node.watched, node.eye.is_some(), node.kept.clone(), node.own.clone())
        };
        let key = current(key);
        let current = WATCH.load(SeqCst);
        let watched = watched == current || ROOTS.read().unwrap().contains(&key);
        Ok(Spot { id, key, watched: if watched { current } else { 0 }, covered, messages, kept, own })
    }

    /// The same for a folder whose names Linux will remember: we ask to watch it too.
    fn dir(&self, id: u64) -> Res<Spot> {
        let spot = self.node(id)?;
        if !spot.covered && self.first_request(id, 0) {
            let _ = LATER.send(Later::Watch(self.index, id));
        }
        Ok(spot)
    }

    /// Answers a request about a file. If it is gone because a file mounted into a container was replaced on the Mac,
    /// answers the same request about the new one. `patient`: it is fine to wait here.
    fn healed<T>(&self, id: u64, patient: bool, action: impl Fn() -> Res<T>) -> Res<T> {
        for _ in 0..3 {
            let before = REPLACEMENTS.load(SeqCst);
            match action() {
                Err(errno @ (libc::ENOENT | libc::ESTALE)) => match self.renew(id, before, patient) {
                    Some(true) => {}
                    Some(false) => return Err(libc::ENOENT),
                    None => return Err(errno),
                },
                answer => return answer,
            }
        }
        action()
    }

    fn find(&self, key: &Key) -> Option<u64> {
        if let Some(root) = self.shard(ROOT).read().unwrap().nodes.get(&ROOT).filter(|node| node.key == *key) {
            return (root.refs > 0).then_some(ROOT);
        }
        self.shard(key.ino).read().unwrap().ids.get(key).copied()
    }

    /// The number of the file for Linux. Each answer with a number Linux later returns through FORGET.
    /// The second value: did we watch it already when `LOOKED` was `looked`. The third one: the count of our writes.
    fn remember(&self, st: &stat, dir: u64, name: &CStr, watched: u32, looked: u64) -> (u64, bool, Option<Arc<Own>>) {
        let key = known(Key::of(st));
        let shard = &mut *self.shard(key.ino).write().unwrap();
        let id = *shard.ids.entry(key).or_insert_with(|| {
            shard.last += 1;
            shard.last * SHARDS + key.ino % SHARDS
        });
        let node = shard.nodes.entry(id).or_insert_with(|| Node { key, ..Node::new(st) });
        node.refs += 1;
        // For an APFS directory this number is everything that is in it plus two. Except for one whose content is still only in the cloud.
        node.empty = node.folder && st.st_nlink == 2 && st.st_flags & heed::DATALESS == 0;
        let linked = st.st_nlink > 1 && st.st_mode & libc::S_IFMT == libc::S_IFREG;
        let same = node.dir == dir && node.name.as_deref() == Some(name);
        if linked
            && !same
            && let Some(old) = node.name.take()
        {
            let others = &mut node.others.get_or_insert_default().0;
            others.retain(|(at, other)| (*at, &**other) != (dir, name));
            if others.len() == OTHERS {
                others.remove(0);
            }
            others.push((node.dir, old));
        }
        node.dir = dir;
        if !same && (linked || node.name.is_some() || st.st_mode & libc::S_IFMT == libc::S_IFLNK) {
            node.name = Some(name.into());
        }
        if watched != 0 {
            node.watched = watched;
        }
        (id, node.eye.as_ref().is_some_and(|eye| eye.number < looked), node.own.clone())
    }

    fn forget(&self, id: u64, count: u64) {
        if id == ROOT {
            return;
        }
        let (mut gone, mut lists) = (None, Vec::new());
        {
            let shard = &mut *self.shard(id).write().unwrap();
            if let Some(node) = shard.nodes.get_mut(&id) {
                node.refs = node.refs.saturating_sub(count);
                if node.refs == 0 {
                    if !node.child {
                        shard.ids.remove(&node.key);
                        gone = shard.nodes.remove(&id);
                        heed::forget(self.index, id);
                    }
                    lists.extend(self.listings.lock().unwrap().extract_if(.., |listing| listing.node == id));
                }
            }
        }
        // The file and the lists begun are closed without the locks, and on a distant volume this may take forever.
        let open = |node: &Node| node.kept.is_some() || !lists.is_empty();
        if gone.as_ref().is_some_and(|node| open(node) && distant::holds(node.key)) {
            spawn(move || drop((gone, lists)));
        }
    }

    fn insert(&self, file: Arc<File>) -> u64 {
        let handle = self.next_file.fetch_add(1, SeqCst);
        self.files[(handle % SHARDS) as usize].write().unwrap().insert(handle, file);
        handle
    }

    fn close(&self, handle: u64) {
        let file = self.files[(handle % SHARDS) as usize].write().unwrap().remove(&handle);
        drop(file); // closed without the lock
    }

    /// Linux waits for no answer, but until we are done, the message holds a place in the queue that all files share.
    fn close_aside(&self, handle: u64) {
        let file = self.files[(handle % SHARDS) as usize].write().unwrap().remove(&handle);
        let Some(file) = file else { return };
        if self.is_far(file.node) {
            spawn(move || drop(file));
        } else {
            self.linger(file);
        }
    }

    /// The open file of a request. Linux could open it from its own cache, then the Mac does it now.
    fn file(&self, handle: u64, id: u64) -> Res<Arc<File>> {
        if handle != NO_FILE && handle != 0 {
            let files = self.files[(handle % SHARDS) as usize].read().unwrap();
            return files.get(&handle).filter(|file| file.node == id).cloned().ok_or(libc::EBADF);
        }
        self.reader(id)
    }

    fn reader(&self, id: u64) -> Res<Arc<File>> {
        if let Some(file) = self.shard(id).read().unwrap().nodes.get(&id).and_then(|node| node.reader.upgrade()) {
            return Ok(file);
        }
        // Here Linux cannot ask for the name again: an error would follow. macOS may miss a file at first, see `by_name`.
        let mut pauses = [0, 1, 2, 4, 8].into_iter();
        let file = loop {
            match (self.open_file(id, libc::O_RDONLY), pauses.next()) {
                (Err(libc::ESTALE), Some(pause)) => sleep(Duration::from_millis(pause)),
                (file, _) => break file?,
            }
        };
        if let Some(node) = self.shard(id).write().unwrap().nodes.get_mut(&id) {
            node.reader = Arc::downgrade(&file);
        }
        Ok(file)
    }

    /// Opens a file on the Mac, and if it has no name any more, finds an open one.
    fn open_file(&self, id: u64, flags: c_int) -> Res<Arc<File>> {
        match self.at(id, |place| place.open(flags)) {
            Ok(fd) => {
                let own = if flags & libc::O_ACCMODE == libc::O_RDONLY { None } else { self.own(id) };
                Ok(Arc::new(File { append: AtomicBool::new(flags & libc::O_APPEND != 0), own, ..File::new(fd, id) }))
            }
            Err(libc::ESTALE) => {
                // A copy of the descriptor will not do: its rights and its write position would be somebody else's.
                let enough = |file: &Arc<File>| [libc::O_RDWR, flags & libc::O_ACCMODE].contains(&file.access());
                let file = self.opened(id).into_iter().find(enough).ok_or(libc::ESTALE)?;
                if flags & libc::O_TRUNC != 0 {
                    Place::File(&file).truncate(0)?;
                }
                Ok(file)
            }
            Err(errno) => Err(errno),
        }
    }

    /// All descriptors under which the file is open now.
    fn opened(&self, id: u64) -> Vec<Arc<File>> {
        let mut list: Vec<_> = self.node(id).ok().and_then(|spot| spot.kept).into_iter().collect();
        for shard in &self.files {
            list.extend(shard.read().unwrap().values().filter(|file| file.node == id).cloned());
        }
        list
    }

    /// An action on a file by its number.
    fn at<T>(&self, id: u64, action: impl Fn(&Place) -> Res<T>) -> Res<T> {
        let spot = self.node(id)?;
        if let Some(file) = &spot.kept {
            return lend(&Place::File(file), || action(&Place::File(file)));
        }
        let path = Name::new(spot.key, c"")?;
        match lend(&Place::Path(path.path()), || action(&Place::Path(path.path()))) {
            Err(libc::ENOENT) if self.closing(spot.key) => Err(libc::ENOENT), // `healed` will wait and ask again
            // The name is gone, but the file could stay open.
            Err(libc::ENOENT | libc::ESTALE) => {
                let open = self.opened(id).into_iter().max_by_key(|file| file.access());
                match open.map(|open| lend(&Place::File(&open), || action(&Place::File(&open)))) {
                    None | Some(Err(libc::ESTALE)) => self.by_name(id, spot.key, action),
                    Some(result) => result,
                }
            }
            result => result,
        }
    }

    /// The same by the name the file was last seen under. macOS cannot find a symbolic link by number at all once
    /// one of its several names has been removed, and finds a regular file only after some tries. ESTALE: let Linux
    /// ask for the name again and repeat. From now on we remember the name, even if this is not a link. If the last
    /// name was given to another file on the Mac, the former ones remain. One look at the file under any name that
    /// is still right, and macOS finds it by number again: 34 times out of 200 without it, 200 out of 200 after it.
    fn by_name<T>(&self, id: u64, key: Key, action: impl Fn(&Place) -> Res<T>) -> Res<T> {
        let mut names = {
            let mut shard = self.shard(id).write().unwrap();
            let node = shard.nodes.get_mut(&id).ok_or(libc::ESTALE)?;
            let last = (node.dir, node.name.get_or_insert_default().clone());
            node.others.iter().flat_map(|others| others.0.iter().cloned()).chain([last]).collect::<Vec<_>>()
        };
        let (dir, name) = names.pop().ok_or(libc::ESTALE)?;
        let mut result = self.by_this_name(dir, &name, key, &action);
        while matches!(result, Err(libc::ESTALE))
            && let Some((dir, name)) = names.pop()
        {
            result = self.by_this_name(dir, &name, key, &action);
        }
        result
    }

    fn by_this_name<T>(&self, dir: u64, name: &CStr, key: Key, action: &impl Fn(&Place) -> Res<T>) -> Res<T> {
        self.within(&self.node(dir)?, name, |path| {
            let same = || match Place::Path(path).stat() {
                Ok(st) if Key::of(&st) == key => Ok(()),
                Err(libc::EACCES) => Err(libc::EACCES),
                _ => Err(libc::ESTALE),
            };
            same()?;
            let result = lend(&Place::Path(path), || action(&Place::Path(path)))?;
            same().map(|()| result) // while it was being opened, the name may have gone to another file
        })
    }

    /// An action on a name in a folder.
    fn within<T>(&self, dir: &Spot, name: &CStr, action: impl Fn(&CStr) -> Res<T>) -> Res<T> {
        let path = Name::new(dir.key, name)?;
        in_dir(&dir.key, |here| {
            let path = if here { name } else { path.path() };
            match action(path) {
                Err(libc::EACCES) => lend(&Place::Path(Name::new(dir.key, c"")?.path()), || action(path)),
                result => result,
            }
        })
    }

    /// What Linux is told about a file and for how many seconds to believe it. `seal`: 0 if macOS gives none now, None: not asked.
    fn attr(&self, st: &stat, seal: Option<u32>, place: &Place, spot: &Spot, change: u32) -> (Attr, u64) {
        let marked = st.st_flags & MARK != 0;
        let owner = if marked { Owner::read(place) } else { Owner::default() };
        let mut mode = u32::from(st.st_mode);
        if let Some(stored) = owner.mode {
            // If the mode on the Mac is not what Linux had set, it was changed on the Mac, and the new one is right.
            // But first we have to make sure that this is not `lend` from another thread.
            let same = |mode: u32| mode & 0o777 == on_mac(stored);
            if !same(mode) {
                mode = alone(|| place.stat()).map_or(mode, |st| st.st_mode.into());
            }
            let bits = if same(mode) { stored } else { mode } & 0o7777;
            let kind = if stored & u32::from(libc::S_IFMT) == 0 { mode } else { stored };
            mode = kind & !0o7777 | bits;
        }
        let regular = mode & u32::from(libc::S_IFMT) == u32::from(libc::S_IFREG);
        // A file with several names can change through a name that nobody watches.
        let watched = spot.covered || spot.watched != 0 && (!regular || st.st_nlink == 1);
        let until_message = !spot.covered && !is_special(mode);
        // The number travels in place of the block size, which is one and the same for the files of APFS.
        // A file from iCloud that is not on the disk yet: macOS will write its contents itself, and does not promise whether it counts that.
        let number = seal.filter(|&seal| seal != 0 && regular && st.st_flags & heed::DATALESS == 0);
        let sealed = number.filter(|_| st.st_blksize == PAGE as i32);
        // There is one thing an eye does not see: writes to a file that is mapped. But it learns about the mapping itself, and as long
        // as there is one, macOS has no count of edits.
        let valid = match seal {
            _ if !spot.covered => {
                if watched && !regular {
                    LONG
                } else {
                    SHORT
                }
            }
            _ if !regular || number.is_some() => SURE,
            Some(0) => SHORT,
            _ => LONG,
        };
        let mut flags = change << CHANGE_SHIFT;
        for (set, flag) in [
            (owner.uid.is_none(), ANY_OWNER),
            (watched, WATCHED),
            (!marked, NO_CAPS),
            (until_message, UNTIL_MESSAGE),
            (sealed.is_some(), SEALED),
        ] {
            flags |= if set { flag } else { 0 };
        }
        let attr = Attr {
            ino: st.st_ino,
            size: st.st_size as u64,
            blocks: st.st_blocks as u64,
            atime: st.st_atime as u64,
            mtime: st.st_mtime as u64,
            ctime: st.st_ctime as u64,
            atimensec: st.st_atime_nsec as u32,
            mtimensec: st.st_mtime_nsec as u32,
            ctimensec: st.st_ctime_nsec as u32,
            mode,
            nlink: u32::from(st.st_nlink),
            uid: owner.uid.unwrap_or(0),
            gid: owner.gid.unwrap_or(0),
            rdev: if until_message { spot.messages } else { 0 }, // only devices have a number
            blksize: sealed.unwrap_or(st.st_blksize as u32),
            flags,
        };
        (attr, valid)
    }

    /// The answer about a file found in the folder `dir`. `count`: how often it was changed, if macOS has said so. 0: it can't tell.
    fn entry(&self, dir: &Spot, name: &CStr, sample: &Sample, st: &stat, count: Option<u32>, place: &Place) -> EntryOut {
        let key = Key::of(st);
        let watched = if dir.watched != 0 && key.dev == dir.key.dev {
            dir.watched
        } else if ROOTS.read().unwrap().contains(&key) {
            WATCH.load(SeqCst)
        } else {
            0
        };
        let (nodeid, covered, own) = self.remember(st, dir.id, name, watched, sample.looked);
        let (st, seal) = match (count, &own) {
            (Some(0), _) => (*st, Some(0)),
            (Some(count), None) => (*st, Some(count)), // we have not changed it ourselves yet
            (Some(count), Some(own)) => (*st, Some(own.seal(count, sample.ended).unwrap_or(0))),
            (None, Some(own)) => match seal::look(place, Some(own)) {
                Ok((now, seal)) if Key::of(&now) == key => (now, Some(seal)),
                _ => (*st, None),
            },
            (None, None) => (*st, None),
        };
        let mut change = self.change(nodeid);
        if CHANGES.load(SeqCst) != sample.changes {
            change = change.wrapping_sub(1); // let Linux ask again
        }
        let spot = Spot { id: nodeid, key, watched, covered, messages: sample.messages, kept: None, own };
        let (mut attr, attr_valid) = self.attr(&st, seal, place, &spot, change);
        if st.st_mode & libc::S_IFMT == libc::S_IFDIR && key.dev != dir.key.dev {
            attr.flags |= SUBMOUNT;
        }
        EntryOut { nodeid, attr, attr_valid, ..self.name_only(dir, sample) }
    }

    /// There is no such name. Where macOS will report new files, Linux may remember that.
    fn name_only(&self, dir: &Spot, sample: &Sample) -> EntryOut {
        EntryOut {
            generation: u64::from(sample.parent) << 32,
            entry_valid: if dir.covered {
                SURE
            } else if dir.watched != 0 {
                LONG
            } else {
                SHORT
            },
            ..EntryOut::default()
        }
    }

    fn lookup(&self, dir: u64, name: &CStr) -> Res<EntryOut> {
        let dir = self.dir(dir)?;
        let sample = self.sample(&dir);
        self.within(&dir, name, |path| match Place::Path(path).stat() {
            Ok(mut st) => {
                if posted::owed_in(&Key::of(&st)) {
                    settle_debts(); // we have not finished cleaning this folder: its time is about to change, and so is the number of files
                    st = Place::Path(path).stat()?;
                }
                let entry = self.entry(&dir, name, &sample, &st, None, &Place::Path(path));
                self.asked_again(entry.nodeid, entry.attr.flags & UNTIL_MESSAGE == 0);
                Ok(entry)
            }
            Err(libc::ENOENT) if dir.covered || dir.watched != 0 => Ok(self.name_only(&dir, &sample)),
            Err(errno) => Err(errno),
        })
    }

    /// Creates something in a folder and describes the new file.
    fn make(&self, dir: u64, name: &CStr, mode: u32, create: impl Fn(&CStr) -> Res<()>) -> Res<EntryOut> {
        let dir = self.dir(dir)?;
        let sample = self.sample(&dir);
        self.within(&dir, name, &create)?;
        self.within(&dir, name, |path| {
            let place = Place::Path(path);
            let mut st = place.stat()?;
            if on_mac(mode) != mode & 0o7777 || is_special(mode) {
                lend(&place, || Owner { mode: Some(mode), ..Owner::default() }.write(&place))?;
                st = place.stat()?;
            }
            let entry = self.entry(&dir, name, &sample, &st, None, &place);
            heed::own(self.index, dir.id, name, Some((st.st_ino, entry.nodeid)));
            Ok(entry)
        })
    }

    fn create(&self, dir: u64, args: CreateIn, name: &CStr) -> Res<(EntryOut, u64)> {
        let dir = self.dir(dir)?;
        let sample = self.sample(&dir);
        let exclusive = if args.flags & LINUX_O_EXCL != 0 { libc::O_EXCL } else { 0 };
        let flags = open_flags(args.flags) | libc::O_CREAT | exclusive;
        let fd = self.within(&dir, name, |path| open(path, flags, args.mode & 0o777))?;
        let file = Arc::new(File { append: AtomicBool::new(flags & libc::O_APPEND != 0), ..File::new(fd, 0) });
        let place = Place::File(&file);
        if on_mac(args.mode) != args.mode & 0o7777 {
            Owner { mode: Some(args.mode), ..Owner::default() }.write(&place)?;
        }
        let (st, count) = match place.counted().filter(|_| self.counted) {
            Some((st, count)) => (st, Some(count)),
            None => (place.stat()?, None),
        };
        let entry = self.entry(&dir, name, &sample, &st, count, &place);
        let file = File { node: entry.nodeid, own: self.own(entry.nodeid), ..Arc::into_inner(file).ok_or(libc::EIO)? };
        heed::own(self.index, dir.id, name, Some((entry.attr.ino, entry.nodeid)));
        Ok((entry, self.insert(Arc::new(file))))
    }

    fn mknod(&self, dir: u64, name: &CStr, mode: u32) -> Res<EntryOut> {
        self.make(dir, name, mode, |path| open(path, libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY, mode & 0o777).map(drop))
    }

    fn mkdir(&self, dir: u64, name: &CStr, mode: u32) -> Res<EntryOut> {
        let mode = mode & 0o7777 | u32::from(libc::S_IFDIR);
        self.make(dir, name, mode, |path| {
            // SAFETY: the path ends with a zero.
            check(unsafe { libc::mkdir(path.as_ptr(), on_mac(mode) as u16) })
        })
    }

    fn symlink(&self, dir: u64, name: &CStr, target: &CStr) -> Res<EntryOut> {
        self.make(dir, name, 0, |path| {
            // SAFETY: both paths end with a zero.
            check(unsafe { libc::symlink(target.as_ptr(), path.as_ptr()) })
        })
    }

    fn readlink(&self, id: u64, reply: &Reply) -> Res<usize> {
        let target = RefCell::new([0u8; libc::PATH_MAX as usize]);
        let size = self.at(id, |place| match place {
            Place::Path(path) => {
                let mut to = target.borrow_mut();
                // SAFETY: the path ends with a zero, nothing is written past the end of `to`.
                length(unsafe { libc::readlink(path.as_ptr(), to.as_mut_ptr().cast(), to.len()) })
            }
            Place::File(_) => Err(libc::EINVAL),
        })?;
        Ok(reply.bytes(&target.into_inner()[..size]))
    }

    /// One more name, in the directory `id`. The arguments say which file and what name.
    fn link(&self, id: u64, mut args: Args) -> Res<EntryOut> {
        let (old, dir) = (args.take()?, self.node(id)?.key);
        let key = self.node(old)?.key;
        let by_number = Name::new(key, c"")?;
        self.make(id, args.name()?, 0, |path| {
            let here = libc::AT_FDCWD;
            // SAFETY: both paths end with a zero.
            let link = |old: &CStr| check(unsafe { libc::linkat(here, old.as_ptr(), here, path.as_ptr(), 0) });
            match link(by_number.path()) {
                // The folder is in place, so the file itself was not found by its number. Do not look for it
                // this way again: macOS finds it one time and not the next.
                Err(libc::ENOENT) if exists(dir) => self.by_name(old, key, |place| match place {
                    Place::Path(old) => link(old),
                    Place::File(_) => Err(libc::ESTALE),
                }),
                result => result,
            }
        })
    }

    /// Not the first question about this file. To save the next ones, we start to watch it, unless we already do.
    fn asked_again(&self, id: u64, watched: bool) {
        if !watched && self.first_request(id, AGAIN) {
            let _ = LATER.send(Later::Watch(self.index, id));
        }
    }

    fn getattr(&self, id: u64, handle: Option<u64>) -> Res<AttrOut> {
        let change = self.change(id); // before we learn whether we watch the file
        let spot = self.node(id)?;
        self.asked_again(id, spot.covered || spot.kept.is_some());
        let answer = |place: &Place| {
            let (st, seal) = match &spot.own {
                Some(own) => seal::look(place, Some(own)).map(|(st, seal)| (st, Some(seal)))?,
                // The count of macOS will do as it is, if we have not written to this file after it was taken either.
                None if spot.covered && self.counted => {
                    let (st, count) = seal::look(place, None)?;
                    (st, Some(if self.untouched(id) { count } else { 0 }))
                }
                None => (place.stat()?, None),
            };
            let (attr, valid) = self.attr(&st, seal, place, &spot, change);
            Ok(AttrOut { valid, attr, ..AttrOut::default() })
        };
        match handle.filter(|&handle| handle != NO_FILE) {
            Some(handle) => answer(&Place::File(&*self.file(handle, id)?)),
            None => self.at(id, answer),
        }
    }

    fn setattr(&self, id: u64, header: &Header, args: SetattrIn) -> Res<AttrOut> {
        let has = |bit: u32| args.valid & (1 << bit) != 0;
        let handle = Some(args.fh).filter(|&handle| has(6) && handle != NO_FILE);
        if has(KNOWN) && on_mac(args.mode) == args.mode & 0o7777 {
            // An ordinary chmod of a file with no special marks: except for ctime, Linux knows the rest already,
            // and it will ask for ctime if it needs it.
            let chmod = |place: &Place| alone(|| place.chmod(args.mode & 0o7777));
            match handle {
                Some(handle) => chmod(&Place::File(&*self.file(handle, id)?))?,
                None => self.at(id, chmod)?,
            }
            return Ok(AttrOut { dummy: MODE_ONLY, ..AttrOut::default() });
        }
        let apply = |place: &Place| {
            if has(0) || has(1) || has(2) {
                let marked = place.stat()?.st_flags & MARK != 0;
                let mut owner = if marked { Owner::read(place) } else { Owner::default() };
                if has(0) && (on_mac(args.mode) != args.mode & 0o7777 || owner.mode.is_some()) {
                    owner.mode = Some(args.mode);
                }
                if has(1) || has(2) {
                    owner.uid = Some(if has(1) { args.uid } else { owner.uid.unwrap_or(header.uid) });
                    owner.gid = Some(if has(2) { args.gid } else { owner.gid.unwrap_or(header.gid) });
                }
                if marked || owner.uid.is_some() || owner.mode.is_some() {
                    owner.write(place)?;
                }
            }
            if has(3) {
                place.truncate(args.size as i64)?;
            }
            if has(4) || has(5) {
                let time = |set: bool, now: bool, sec: u64, nsec: u32| libc::timespec {
                    tv_sec: sec as i64,
                    tv_nsec: if !set {
                        libc::UTIME_OMIT
                    } else if now {
                        libc::UTIME_NOW
                    } else {
                        nsec.into()
                    },
                };
                place.set_times(&[time(has(4), has(7), args.atime, args.atimensec), time(has(5), has(8), args.mtime, args.mtimensec)])?;
            }
            Ok(())
        };
        // The mode changes last: with the new one the rest could fail.
        let chmod = |place: &Place| {
            if has(0) { alone(|| place.chmod(on_mac(args.mode))) } else { Ok(()) }
        };
        match handle {
            Some(handle) => {
                let file = self.file(handle, id)?;
                let place = Place::File(&file);
                lend(&place, || apply(&place)).and_then(|()| chmod(&place))?;
            }
            None => self.at(id, apply).and_then(|()| self.at(id, chmod))?,
        }
        let mut answer = self.getattr(id, handle)?;
        // Linux remembers the file's time from this answer without checking the content against it. If the file was
        // edited on the Mac just before, a program that already had it open would go on reading the old content. A
        // wrong time that has also expired makes Linux ask again, see that the time differs, and read the content anew.
        if answer.attr.mode & u32::from(libc::S_IFMT) == u32::from(libc::S_IFREG) {
            answer.attr.mtimensec ^= 1;
            answer.valid = 0;
        }
        Ok(answer)
    }

    /// If the file being deleted is in use, an open descriptor will keep its contents.
    fn keep(&self, dir: &Spot, name: &CStr) -> Option<Arc<File>> {
        // Through /proc/self/fd it can be opened for writing too. macOS does not open a running program this way.
        let open = |flags| self.within(dir, name, |path| lend(&Place::Path(path), || open(path, flags | libc::O_NONBLOCK, 0)));
        let fd = open(libc::O_RDWR).or_else(|_| open(libc::O_RDONLY)).ok()?;
        let mut file = File::new(fd, 0);
        let st = Place::File(&file).stat().ok()?;
        file.node = self.find(&known(Key::of(&st))).filter(|_| st.st_nlink == 1)?;
        Some(Arc::new(file))
    }

    fn keep_until_forgotten(&self, kept: Option<Arc<File>>) {
        if let Some(file) = kept
            && let Some(node) = self.shard(file.node).write().unwrap().nodes.get_mut(&file.node)
        {
            node.kept = Some(file);
        }
    }

    fn unlink(&self, dir: &Spot, name: &CStr, busy: bool) -> Res<()> {
        early::let_go(dir.id);
        let kept = if busy { self.keep(dir, name) } else { None };
        // SAFETY: the path ends with a zero.
        self.within(dir, name, |path| check(unsafe { libc::unlink(path.as_ptr()) }))?;
        heed::own(self.index, dir.id, name, None);
        self.keep_until_forgotten(kept);
        Ok(())
    }

    fn rmdir(&self, dir: &Spot, name: &CStr) -> Res<()> {
        // SAFETY: the path ends with a zero.
        self.within(dir, name, |path| check(unsafe { libc::rmdir(path.as_ptr()) }))?;
        heed::own(self.index, dir.id, name, None);
        Ok(())
    }

    fn rename(&self, dir: u64, args: RenameIn, name: &CStr, new_name: &CStr, busy: bool) -> Res<()> {
        let flags = match args.flags {
            0 => 0,
            1 => libc::RENAME_EXCL,
            2 => libc::RENAME_SWAP,
            _ => return Err(libc::EINVAL),
        };
        let (dir, new_dir) = (self.node(dir)?, self.dir(args.newdir)?);
        self.sample(&new_dir); // Linux will remember the new name without asking
        let kept = if busy { self.keep(&new_dir, new_name) } else { None };
        self.within(&dir, name, |from| {
            self.within(&new_dir, new_name, |to| {
                // SAFETY: both paths end with a zero.
                let rename = || check(unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), flags) });
                match rename() {
                    // macOS needs rights to the folder being moved itself and to the one it will replace.
                    Err(libc::EACCES) => {
                        let itself = |path| Name::new(Key::of(&Place::Path(path).stat()?), c"");
                        let moved = itself(from)?;
                        let replaced = itself(to).or_else(|_| itself(from))?;
                        let lent = lend(&Place::Path(moved.path()), || lend(&Place::Path(replaced.path()), rename));
                        // macOS sometimes cannot find a link with several names by number. The link itself needs no
                        // permissions, and `within` lends them to the directory once it learns that they are missing.
                        lent.map_err(|error| if error == libc::ENOENT { libc::EACCES } else { error })
                    }
                    result => result,
                }
            })
        })?;
        if heed::is_heeded(self.index, dir.id) || heed::is_heeded(self.index, new_dir.id) {
            // After an exchange there is something at the old place too.
            for (dir, name) in [(&dir, name), (&new_dir, new_name)] {
                let now = self.within(dir, name, |path| Place::Path(path).stat()).ok();
                let id = now.and_then(|st| self.find(&known(Key::of(&st)))).unwrap_or(0);
                heed::own(self.index, dir.id, name, now.map(|st| (st.st_ino, id)));
            }
        }
        self.keep_until_forgotten(kept);
        Ok(())
    }

    fn open(&self, id: u64, flags: u32) -> Res<u64> {
        let flags = open_flags(flags);
        if flags == libc::O_RDONLY {
            self.read_ahead(id);
            return Ok(self.insert(self.reader(id)?));
        }
        Ok(self.insert(self.open_file(id, flags)?))
    }

    /// The seal of a file that was just emptied: Linux keeps nothing of its former contents.
    fn emptied(&self, handle: u64) -> u32 {
        let file = self.files[(handle % SHARDS) as usize].read().unwrap().get(&handle).cloned();
        let look = |file: Arc<File>| seal::look(&Place::File(&file), file.own.as_ref()).ok();
        file.filter(|file| file.own.is_some()).and_then(look).map_or(0, |(_, seal)| seal)
    }

    /// Reads a file straight into the memory of Linux.
    #[inline]
    fn read(&self, id: u64, args: ReadIn, reply: &Reply) -> Res<usize> {
        let file = self.file(args.fh, id)?;
        let to = reply.to.get(1..).unwrap_or_default();
        let offset = args.offset as i64;
        // SAFETY: by the contract of `Backend` the memory for the answer stays until the end of the request.
        let size = unsafe { libc::preadv(file.fd.as_raw_fd(), to.as_ptr(), to.len() as c_int, offset) };
        Ok(reply.head(0, length(size)?))
    }

    fn write(&self, id: u64, args: WriteIn, data: &[iovec]) -> Res<WriteOut> {
        let file = self.file(args.fh, id)?;
        let (fd, count) = (file.fd.as_raw_fd(), data.len() as c_int);
        let whole = data.iter().map(|part| part.iov_len).sum::<usize>();
        const FROM_CACHE: u32 = 1;
        // Appending must go to the end of the file on the Mac, and it could have grown. pwrite on macOS cannot do that.
        let size = if args.flags & LINUX_O_APPEND != 0 && args.write_flags & FROM_CACHE == 0 {
            if !file.append.load(SeqCst) {
                // macOS does not let a file with mode 0444 switch to appending, and then a write would go to its start.
                // SAFETY: the descriptor is open while `file` lives.
                lend(&Place::File(&file), || check(unsafe { libc::fcntl(fd, libc::F_SETFL, libc::O_APPEND) }))?;
                file.append.store(true, SeqCst);
            }
            file.own.iter().for_each(|own| own.begin());
            // SAFETY: the descriptor is open while `file` lives, and by the contract of `Backend` the
            // pieces of `data` lie in the memory of the virtual machine until the end of the request.
            unsafe { libc::writev(fd, data.as_ptr(), count) }
        } else {
            file.own.iter().for_each(|own| own.begin());
            // SAFETY: the same.
            unsafe { libc::pwritev(fd, data.as_ptr(), count, args.offset as i64) }
        };
        file.own.iter().for_each(|own| own.end(whole > 0 && size == whole as isize));
        Ok(WriteOut { size: length(size)? as u32, padding: 0 })
    }

    fn sync(&self, id: u64, handle: u64) -> Res<()> {
        let file = self.file(handle, id)?;
        let fd = file.fd.as_raw_fd();
        // An ordinary fsync on macOS does not keep the order of writes if the power goes off.
        // SAFETY: the descriptor is open while `file` lives, the call does not touch memory.
        match check(unsafe { libc::fcntl(fd, libc::F_BARRIERFSYNC) }) {
            // Network disks and those from other systems do not support the
            // barrier. The program must learn about other errors: a second
            // fsync says nothing about the lost writes. SAFETY: the same.
            Err(libc::ENOTSUP | libc::EOPNOTSUPP | libc::ENOTTY | libc::EINVAL) => check(unsafe { libc::fsync(fd) }),
            result => result,
        }
    }

    fn fallocate(&self, id: u64, args: FallocateIn) -> Res<()> {
        const KEEP_SIZE: u32 = 1;
        const PUNCH_HOLE: u32 = 2;
        let file = self.file(args.fh, id)?;
        let fd = file.fd.as_raw_fd();
        let end = args.offset.checked_add(args.length).and_then(|end| i64::try_from(end).ok()).ok_or(libc::EFBIG)?;
        let st = Place::File(&file).stat()?;
        match args.mode {
            // SAFETY: the descriptor is open while `file` lives: this is so for the other calls here too.
            0 if st.st_size < end => check(unsafe { libc::ftruncate(fd, end) }),
            0 => Ok(()),
            KEEP_SIZE => {
                let missing = end - st.st_blocks * 512;
                let mut space = libc::fstore_t {
                    fst_flags: libc::F_ALLOCATEALL,
                    fst_posmode: libc::F_PEOFPOSMODE,
                    fst_offset: 0,
                    fst_length: missing,
                    fst_bytesalloc: 0,
                };
                // SAFETY: `space` lives longer than the call.
                if missing <= 0 { Ok(()) } else { check(unsafe { libc::fcntl(fd, libc::F_PREALLOCATE, &mut space) }) }
            }
            mode if mode == KEEP_SIZE | PUNCH_HOLE => {
                // macOS cuts out only whole blocks, the rest is zeroed by writing.
                let (start, end, block) = (args.offset as i64, end.min(st.st_size), i64::from(PAGE));
                let first = end.min((start + block - 1) / block * block);
                let last = first.max(end / block * block);
                for (from, to) in [(start, first), (last, end)] {
                    let zeros = vec![0u8; (to - from).max(0) as usize];
                    // SAFETY: only `zeros` is read.
                    length(unsafe { libc::pwrite(fd, zeros.as_ptr().cast(), zeros.len(), from) })?;
                }
                let mut hole = libc::fpunchhole_t { fp_flags: 0, reserved: 0, fp_offset: first, fp_length: last - first };
                // SAFETY: `hole` lives longer than the call.
                if first < last { check(unsafe { libc::fcntl(fd, libc::F_PUNCHHOLE, &mut hole) }) } else { Ok(()) }
            }
            _ => Err(libc::EOPNOTSUPP),
        }
    }

    fn set_xattr(&self, id: u64, mut args: Args) -> Res<()> {
        let [size, flags] = args.take::<[u32; 2]>()?;
        let name = visible(args.name()?, libc::EOPNOTSUPP)?;
        let value = args.0.get(..size as usize).ok_or(libc::EINVAL)?;
        let flags = [0, libc::XATTR_CREATE, libc::XATTR_REPLACE][flags as usize % 3];
        self.at(id, |place| {
            place.set_xattr(name, value, flags)?;
            if name == CAPABILITY { place.mark() } else { Ok(()) }
        })
    }

    /// Attribute names in a row, each ends with a zero. Linux does not see those that only macOS and we need.
    fn xattrs(&self, id: u64) -> Res<Vec<u8>> {
        let names = self.at(id, |place| place.xattrs())?;
        let names = names.split_inclusive(|&byte| byte == 0);
        let shown = |name: &&[u8]| CStr::from_bytes_with_nul(name).is_ok_and(|name| visible(name, 0).is_ok());
        Ok(names.filter(shown).flatten().copied().collect())
    }

    fn init(&self, args: InitIn, ram: Ram) -> InitOut {
        // ASYNC_READ, ATOMIC_O_TRUNC, BIG_WRITES, AUTO_INVAL_DATA, DO_READDIRPLUS, READDIRPLUS_AUTO,
        // ASYNC_DIO, PARALLEL_DIROPS, MAX_PAGES, CACHE_SYMLINKS, SUBMOUNTS, INIT_EXT
        let wanted = [0, 3, 5, 12, 13, 14, 15, 18, 22, 23, 27, 30].iter().fold(0, |flags, bit| flags | 1 << bit);
        // SAFETY: does not touch memory.
        unsafe { libc::umask(0) }; // Linux has already worked out the mode of new files
        let mut unused = [0; 7];
        if args.magic == MAGIC
            && let place = u64::from(args.counters_low) | u64::from(args.counters_high) << 32
            && let Some(counters) = ram(place, (MESSAGES + 1) as usize * size_of::<u32>()).map(<*mut u8>::cast::<AtomicU32>)
            && counters.is_aligned()
        {
            self.counters.store(counters, SeqCst);
            unused[6] = MAGIC;
        }
        InitOut {
            major: 7,
            minor: args.minor.min(38),
            max_readahead: args.max_readahead,
            flags: args.flags & wanted,
            max_background: u16::MAX,
            congestion_threshold: u16::MAX / 4 * 3,
            max_write: MAX_IO,
            time_gran: 1,
            max_pages: (MAX_IO / PAGE) as u16,
            map_alignment: 0,
            flags2: 0,
            unused,
        }
    }

    /// Which function serves which request. The answer goes straight into the memory of Linux, its size is returned.
    fn serve(&self, header: &Header, mut args: Args, data: &[iovec], reply: &Reply, ram: Ram) -> Res<usize> {
        let id = header.nodeid;
        let busy = header.padding != 0;
        self.before(header.opcode, id, header.pid, &args);
        // LINK and RENAME name the second file or folder at the beginning of the parameters.
        let _ours = match header.opcode {
            LINK | RENAME | RENAME2 => Some(self.ours([id, Args(args.0).take()?], header.opcode != LINK)),
            SETATTR | WRITE | FALLOCATE | SETXATTR | REMOVEXATTR | SYMLINK | MKNOD | MKDIR | UNLINK | RMDIR | CREATE => {
                Some(self.ours([id, 0], false))
            }
            _ => None,
        };
        let answer = Ok(match header.opcode {
            LOOKUP => reply.send(&self.lookup(id, args.name()?)?),
            FORGET => {
                match args.take::<u64>()? {
                    count if count & RELEASE != 0 => self.close_aside(count & !RELEASE),
                    count => self.forget(id, count),
                }
                0
            }
            BATCH_FORGET => {
                for _ in 0..args.take::<[u32; 2]>()?[0] {
                    let [id, count] = args.take::<[u64; 2]>()?;
                    self.forget(id, count);
                }
                0
            }
            GETATTR => {
                let args: GetattrIn = args.take()?;
                if args.flags & HEED != 0 {
                    heed::asked(self.index, id); // before the answer: what is not in it, the program will hear about
                }
                reply.send(&self.getattr(id, (args.flags & BY_HANDLE != 0).then_some(args.fh))?)
            }
            SETATTR => reply.send(&self.setattr(id, header, args.take()?)?),
            READLINK => self.readlink(id, reply)?,
            SYMLINK => reply.send(&self.symlink(id, args.name()?, args.name()?)?),
            MKNOD => {
                let [mode, ..] = args.take::<[u32; 4]>()?;
                reply.send(&self.mknod(id, args.name()?, mode)?)
            }
            MKDIR => {
                let [mode, _] = args.take::<[u32; 2]>()?;
                reply.send(&self.mkdir(id, args.name()?, mode)?)
            }
            UNLINK => {
                let name = args.name()?;
                // macOS deletes an open file one and a half times slower, and the closing may still be on the way.
                if let Ok(closed) = args.take::<u64>() {
                    self.close(closed);
                }
                reply.send(&self.delete(id, name, false, busy)?)
            }
            RMDIR => reply.send(&self.delete(id, args.name()?, true, false)?),
            RENAME | RENAME2 => {
                let newdir = args.take()?;
                let [flags, _] = if header.opcode == RENAME2 { args.take()? } else { [0u32; 2] };
                reply.send(&self.rename(id, RenameIn { newdir, flags }, args.name()?, args.name()?, busy)?)
            }
            LINK => reply.send(&self.link(id, args)?),
            OPEN => {
                let [flags, _] = args.take::<[u32; 2]>()?;
                let fh = self.open(id, flags)?;
                let emptied = if flags & LINUX_O_TRUNC != 0 { self.emptied(fh) } else { 0 };
                EDITS.fetch_add((flags & LINUX_O_TRUNC != 0).into(), SeqCst);
                reply.send(&OpenOut { fh, flags: KEEP_CACHE, backing: emptied as i32 })
            }
            CREATE => {
                let (entry, fh) = self.create(id, args.take()?, args.name()?)?;
                reply.send(&CreateOut { entry, open: OpenOut { fh, flags: KEEP_CACHE, backing: 0 } })
            }
            READ => self.read(id, args.take()?, reply)?,
            WRITE => reply.send(&self.write(id, args.take()?, data)?),
            READDIR | READDIRPLUS => {
                thread_local!(static BUFFER: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) });
                let args: ReadIn = args.take()?;
                BUFFER.with_borrow_mut(|out| {
                    out.clear();
                    self.readdir(id, args, header.opcode == READDIRPLUS, out).map(|()| reply.bytes(out))
                })?
            }
            RELEASE_FILE => reply.send(&self.close(args.take()?)),
            FSYNC | FSYNCDIR => reply.send(&self.sync(id, args.take()?)?),
            FALLOCATE => reply.send(&self.fallocate(id, args.take()?)?),
            STATFS => reply.send(&self.at(id, |place| place.statfs())?),
            SETXATTR => reply.send(&self.set_xattr(id, args)?),
            GETXATTR => {
                let [size, _] = args.take::<[u32; 2]>()?;
                let name = visible(args.name()?, libc::ENOATTR)?;
                reply.sized(size, self.at(id, |place| place.xattr(name))?)?
            }
            LISTXATTR => {
                let [size, _] = args.take::<[u32; 2]>()?;
                reply.sized(size, self.xattrs(id)?)?
            }
            REMOVEXATTR => {
                let name = visible(args.name()?, libc::ENOATTR)?;
                reply.send(&self.at(id, |place| place.remove_xattr(name))?)
            }
            INIT => reply.send(&self.init(args.take()?, ram)),
            DESTROY | INTERRUPT => reply.send(&()),
            IOCTL => return Err(libc::ENOTTY),
            // Linux does without the rest and does not ask about it again.
            _ => return Err(libc::ENOSYS),
        });
        // An answer is a message too: having seen new data in one file, a program must not find old data in another.
        if matches!(header.opcode, LOOKUP | GETATTR | OPEN | READ | READDIR | READDIRPLUS) {
            settle(false);
        }
        answer
    }
}

/// The header of a request, where its arguments are and how many bytes they take.
fn parts(request: &[iovec]) -> Option<(Header, *const u8, usize)> {
    const HEADER: usize = size_of::<Header>();
    let first = request.first().filter(|part| part.iov_len >= HEADER)?;
    // SAFETY: the piece has at least as many bytes as the header, and any bytes are fine for numbers.
    let header: Header = unsafe { read_unaligned(first.iov_base.cast()) };
    // The header and the parameters lie separately, only in FORGET they are together.
    let (from, size) = match request.get(1) {
        _ if first.iov_len > HEADER => (first.iov_base.cast::<u8>().wrapping_add(HEADER), first.iov_len - HEADER),
        Some(part) => (part.iov_base.cast(), part.iov_len),
        None => (first.iov_base.cast(), 0),
    };
    Some((header, from, size))
}

impl Backend for Share {
    fn handle(&self, request: &[iovec], reply: &[iovec], waiting: bool, ram: Ram) -> usize {
        let Some((header, from, size)) = parts(request) else { return 0 };
        // The arguments are copied at once. This memory belongs to Linux, and another of its CPUs can change it while
        // we work: we would check one name, and macOS would get another, with ".." in it, and leave the shared folder.
        let size = size.min(MAX_IO as usize);
        let (mut short, mut long) = ([0; FEW], Vec::new());
        let args = match short.get_mut(..size) {
            Some(short) => short,
            None => {
                long.resize(size, 0);
                &mut long[..]
            }
        };
        // SAFETY: by the contract of `Backend` each piece is whole in the memory of Linux, `args` has the same length.
        unsafe { from.copy_to_nonoverlapping(args.as_mut_ptr(), size) };
        let away = distant::any() && self.is_distant(&header, Args(&*args));
        if waiting && away {
            return Reply { to: reply, unique: header.unique }.head(-linux(libc::EDEADLK), 0);
        }
        let _away = away.then(Away::begin);
        if waiting {
            fail_downloads();
            // Linux waits for the answer without sleeping, and by this mark in the header it sees that we took it.
            let head = reply.first().filter(|part| part.iov_len >= Reply::HEADER).map(|part| part.iov_base.cast::<[AtomicU32; 2]>());
            if let Some(head) = head.filter(|head| head.is_aligned()) {
                // SAFETY: the place for the answer lies in the memory of the virtual machine, and
                // two numbers fit into it. Linux reads them while we write, so the write is atomic.
                unsafe { (*head)[1].store(TAKEN, SeqCst) };
            }
        }
        let reply = Reply { to: reply, unique: header.unique };
        let data = request.get(2..).unwrap_or_default();
        let serve = || self.serve(&header, Args(&*args), data, &reply, ram);
        self.healed(header.nodeid, waiting, serve).unwrap_or_else(|errno| {
            settle(false); // "the file is gone" is news too, after it the old must not be trusted
            reply.head(-linux(errno), 0)
        })
    }

    fn is_slow(&self, request: &mut dyn Iterator<Item = iovec>) -> bool {
        distant::any()
            && parts(&request.take(2).collect::<Vec<_>>()).is_some_and(|(header, from, size)| {
                let mut args = [0; 300]; // a number and a name fit here
                // SAFETY: by the contract of `Backend` a piece of a request lies whole in the memory of the VM.
                unsafe { from.copy_to_nonoverlapping(args.as_mut_ptr(), size.min(args.len())) };
                self.is_distant(&header, Args(&args))
            })
    }
}

type Map<K, V> = HashMap<K, V, BuildHasherDefault<Fast>>;

/// The keys are numbers given by us or by macOS, they need no protection against guessing.
#[derive(Default)]
struct Fast(u64);

impl Hasher for Fast {
    fn write(&mut self, bytes: &[u8]) {
        bytes.iter().for_each(|&byte| self.write_u64(byte.into()));
    }

    fn write_i32(&mut self, number: i32) {
        self.write_u64(number as u64);
    }

    fn write_u64(&mut self, number: u64) {
        self.0 = (self.0.rotate_left(5) ^ number).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }

    fn finish(&self) -> u64 {
        self.0 ^ self.0 >> 32
    }
}
