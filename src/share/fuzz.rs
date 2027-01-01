//! A test of Mac folders without a virtual machine: share.rs and the files on the disk are real, Linux is a fake.
//!
//! The fake Linux talks to share.rs in the language of FUSE and remembers names, attributes and contents of files
//! exactly as long as the real one would: the rules are copied from the driver with our changes,
//! see guest/modules/geckon.patch. Linux programs and Mac programs do random things, and the same things are
//! repeated by a model: files in memory that behave like ext4. Any difference is an error.
//! After an edit on the Mac a message comes, and only then Linux asks: as in life.
//!
//! The test itself reduces an error it has found to a short list of actions.
//! The long test and a repeat: SOAK=seconds SEED=seed cargo test --release share -- --ignored

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    ffi::{CString, OsStr},
    fmt::{self, Debug},
    fs,
    io::Write,
    mem::{replace, take, zeroed},
    ops::Range,
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{FileExt, PermissionsExt},
        },
    },
    panic::{self, AssertUnwindSafe},
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::SeqCst},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, UNIX_EPOCH},
};

use krun_devices::virtio::fs::{BACKEND, Backend};
use libc::{c_int, iovec};

type Res<T = ()> = Result<T, i32>;

const EPERM: i32 = 1;
const ENOENT: i32 = 2;
const EIO: i32 = 5;
const ENXIO: i32 = 6;
const EBADF: i32 = 9;
const EACCES: i32 = 13;
const EEXIST: i32 = 17;
const ENOTDIR: i32 = 20;
const EISDIR: i32 = 21;
const EINVAL: i32 = 22;
const EDEADLK: i32 = 35;
const ENAMETOOLONG: i32 = 36;
const ENOTEMPTY: i32 = 39;
const ELOOP: i32 = 40;
const ENODATA: i32 = 61;
const EILSEQ: i32 = 84;
const EOPNOTSUPP: i32 = 95;
const ESTALE: i32 = 116;

const KIND: u32 = 0o170000;
const FILE: u32 = 0o100000;
const DIR: u32 = 0o040000;
const LINK: u32 = 0o120000;
const FIFO: u32 = 0o010000;
const SOCKET: u32 = 0o140000;

const WRITE_ONLY: u32 = 1;
const READ_WRITE: u32 = 2;
const CREAT: u32 = 0o100;
const EXCL: u32 = 0o200;
const TRUNC: u32 = 0o1000;
const APPEND: u32 = 0o2000;
/// O_LARGEFILE and O_NOFOLLOW: the kernel passes all flags, and the extra ones must do no harm.
const USUAL: u32 = 0o500000;

const NO_REPLACE: u32 = 1;
const EXCHANGE: u32 = 2;

const PAGE: usize = 4096;

// ----------------------------------------------------------------------------------- Randomness

fn mix(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

struct Random(u64);

impl Random {
    fn below(&mut self, most: usize) -> usize {
        self.0 = self.0.wrapping_add(1);
        (mix(self.0) % most.max(1) as u64) as usize
    }

    fn one<T: Clone>(&mut self, list: &[T]) -> T {
        list[self.below(list.len())].clone()
    }

    /// True in `percent` cases out of a hundred.
    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }

    fn text(&mut self, size: usize) -> Text {
        let start = self.below(1 << 30) as u64;
        Text((0..size).map(|i| b'a' + (mix(start + i as u64 / 8) >> (i % 8 * 8)) as u8 % 26).collect())
    }
}

/// A name, a path or contents: bytes that do not have to be text.
#[derive(Clone, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct Text(Vec<u8>);

impl Debug for Text {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        match self.0.len() {
            0..=60 => write!(f, "{:?}", text(&self.0)),
            size => write!(f, "<{size} bytes: {:?}...{:?}>", text(&self.0[..12]), text(&self.0[size - 12..])),
        }
    }
}

impl From<&str> for Text {
    fn from(text: &str) -> Text {
        Text(text.into())
    }
}

impl Text {
    fn join(&self, name: &Text) -> Text {
        if self.0.is_empty() { name.clone() } else { Text([&self.0[..], b"/", &name.0].concat()) }
    }

    fn split(&self) -> Vec<Text> {
        self.0.split(|&byte| byte == b'/').filter(|part| !part.is_empty()).map(|part| Text(part.to_vec())).collect()
    }
}

// ------------------------------------------------------------------------- The language of FUSE

/// A request is built of numbers and names, an answer is parsed into the same. The structures are described by
/// <linux/fuse.h> and not by share.rs: otherwise a mistake in them would go unnoticed.
#[derive(Default, Clone)]
struct Wire {
    args: Vec<u8>,
    data: Vec<u8>,
    /// From which place of the page the data begins.
    start: usize,
    /// The file being deleted is open.
    busy: bool,
}

impl Wire {
    fn d(mut self, numbers: &[u32]) -> Wire {
        numbers.iter().for_each(|number| self.args.extend(number.to_le_bytes()));
        self
    }

    fn q(mut self, numbers: &[u64]) -> Wire {
        numbers.iter().for_each(|number| self.args.extend(number.to_le_bytes()));
        self
    }

    fn name(mut self, name: &Text) -> Wire {
        self.args.extend(&name.0);
        self.args.push(0);
        self
    }
}

struct Parts<'a>(&'a [u8]);

impl Parts<'_> {
    fn d(&mut self) -> u32 {
        let (number, rest) = self.0.split_first_chunk().expect("the answer is cut short");
        self.0 = rest;
        u32::from_le_bytes(*number)
    }

    fn q(&mut self) -> u64 {
        u64::from(self.d()) | u64::from(self.d()) << 32
    }
}

type Time = (u64, u32);

#[derive(Clone, Copy, Default, Debug)]
struct Attr {
    ino: u64,
    size: u64,
    /// atime, mtime, ctime
    times: [Time; 3],
    mode: u32,
    links: u32,
    uid: u32,
    gid: u32,
    rdev: u32,
    flags: u32,
}

const ANY_OWNER: u32 = 1 << 2;
const WATCHED: u32 = 1 << 3;
const NO_CAPS: u32 = 1 << 4;
const UNTIL_MESSAGE: u32 = 1 << 5;

impl Attr {
    fn read(from: &mut Parts) -> Attr {
        let [ino, size, _, atime, mtime, ctime] = [(); 6].map(|()| from.q());
        let [atimensec, mtimensec, ctimensec, mode, links, uid, gid, rdev, _, flags] = [(); 10].map(|()| from.d());
        let times = [(atime, atimensec), (mtime, mtimensec), (ctime, ctimensec)];
        Attr { ino, size, times, mode, links, uid, gid, rdev, flags }
    }
}

/// An answer with a name: the number of the file and for how many milliseconds to trust the answer.
struct Entry {
    node: u64,
    /// The counter of the folder before the answer.
    change: u32,
    name_for: u64,
    attr_for: u64,
    attr: Attr,
}

impl Entry {
    const SIZE: usize = 128;

    fn read(from: &mut Parts) -> Entry {
        let [node, generation, name, attr] = [(); 4].map(|()| from.q());
        assert_eq!(generation as u32, 0, "the driver would take it for another file");
        let [name_nsec, attr_nsec] = [(); 2].map(|()| u64::from(from.d()) / 1_000_000);
        Entry {
            node,
            change: (generation >> 32) as u32,
            name_for: name * 1000 + name_nsec,
            attr_for: attr * 1000 + attr_nsec,
            attr: Attr::read(from),
        }
    }
}

const LOOKUP: u32 = 1;
const FORGET: u32 = 2;
const GETATTR: u32 = 3;
const SETATTR: u32 = 4;
const READLINK: u32 = 5;
const SYMLINK: u32 = 6;
const MKNOD: u32 = 8;
const MKDIR: u32 = 9;
const UNLINK: u32 = 10;
const RMDIR: u32 = 11;
const RENAME: u32 = 12;
const HARDLINK: u32 = 13;
const OPEN: u32 = 14;
const READ: u32 = 15;
const WRITE: u32 = 16;
const RELEASE: u32 = 18;
const FSYNC: u32 = 20;
const SETXATTR: u32 = 21;
const GETXATTR: u32 = 22;
const LISTXATTR: u32 = 23;
const REMOVEXATTR: u32 = 24;
const INIT: u32 = 26;
const READDIR: u32 = 28;
const FSYNCDIR: u32 = 30;
const CREATE: u32 = 35;
const FALLOCATE: u32 = 43;
const READDIRPLUS: u32 = 44;
const RENAME2: u32 = 45;

const MAGIC: u32 = 0x786f_626d;
const ROOT: u64 = 1;
const NO_HANDLE: u64 = u64::MAX;
const CLOSE_HANDLE: u64 = 1 << 63;

/// Which attributes of the file are no longer valid: STATX bits.
const MODE: u32 = 0x2;
const LINKS: u32 = 0x4;
const OWNERS: u32 = 0x18;
const ATIME: u32 = 0x20;
const MTIME: u32 = 0x40;
const CTIME: u32 = 0x80;
const SIZE: u32 = 0x200;
const BASIC: u32 = 0x7ff;
const WRITTEN: u32 = MTIME | CTIME | SIZE | 0x400;

/// SETATTR bits.
const SET_MODE: u32 = 1;
const SET_UID: u32 = 1 << 1;
const SET_GID: u32 = 1 << 2;
const SET_SIZE: u32 = 1 << 3;
const SET_ATIME: u32 = 1 << 4;
const SET_MTIME: u32 = 1 << 5;
const SET_BY_HANDLE: u32 = 1 << 6;
const SET_LOCK_OWNER: u32 = 1 << 9;
const REST_IS_KNOWN: u32 = 1 << 31;

// ------------------------------------------------------------------------------- The fake Linux

/// The counters, shared with share.rs.
#[repr(C, align(4096))]
struct Counts([AtomicU32; MESSAGES + 1]);

/// Where the counter of messages from the Mac is. The counters of files take all the places before it.
const MESSAGES: usize = 65_535;

/// A remembered name, as in struct fuse_dentry. Number 0: there is no such name.
#[derive(Clone, Copy, Default)]
struct Name {
    node: u64,
    until: u64,
    change: u32,
    /// Inode::added of the folder: a new name could turn out to be another spelling of this one.
    added: u32,
}

/// Why Linux looks for a name, as in LOOKUP_*: the last answer let it down; it must not exist; rename will take it.
const ANEW: u32 = 1;
const ABSENT: u32 = 2;
const TARGET: u32 = 4;

struct Inode {
    /// How many times share.rs has named this number.
    lookups: u64,
    attr: Attr,
    until: u64,
    stale: u32,
    names: BTreeSet<(u64, Text)>,
    /// How many times it is open.
    open: usize,
    /// A deleted folder.
    dead: bool,
    pages: BTreeMap<u64, Box<[u8; PAGE]>>,
    /// Which counter and ctime the contents of pages correspond to.
    opened: Option<(u32, Time)>,
    target: Option<Text>,
    /// How many times Linux itself changed the folder and how many times it added a name to it.
    changes: u64,
    added: u32,
    list: List,
    /// The file is closed, but this message may still be on the way.
    closed: u64,
}

/// The remembered list of a folder.
#[derive(Default)]
struct List {
    entries: Vec<Dirent>,
    complete: bool,
    end: u64,
    changes: u64,
    /// mtime and ctime
    times: (Time, Time),
}

#[derive(Clone)]
struct Dirent {
    name: Text,
    kind: u32,
    next: u64,
}

#[derive(Clone, Copy)]
struct Open {
    node: u64,
    handle: u64,
    flags: u32,
    /// A place in a folder.
    at: u64,
}

struct Linux {
    server: Arc<dyn Backend>,
    counts: &'static Counts,
    base: Text,
    /// How many milliseconds the clock has run ahead: a minute passes at once.
    ahead: u64,
    random: Random,
    unique: u64,
    inodes: HashMap<u64, Inode>,
    names: BTreeMap<(u64, Text), Name>,
    files: HashMap<u32, Open>,
    /// The name for rename was found, but it is this file's name spelled differently: for the kernel it does not exist.
    twin: u64,
    /// These files have no names left: at the end of the call Linux may forget them.
    unused: Vec<u64>,
    forgets: Vec<(u64, u64)>,
    /// Another processor handles FORGET, at the same time as other requests.
    forgetting: Vec<JoinHandle<()>>,
    /// All the numbers it has ever known.
    known: HashSet<u64>,
}

/// The slot for a file that is opened just once.
const ONCE: u32 = u32::MAX;

/// In the whole test only one thread at a time changes names. In life too, two requests of Linux to one folder never
/// come together: it locks the folder for that time. And if several threads change the same names of macOS 27 at once,
/// its kernel may hang forever, and not even SIGKILL stops such a process.
static NAMING: Mutex<()> = Mutex::new(());

fn naming() -> MutexGuard<'static, ()> {
    NAMING.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

static BEGAN: LazyLock<Instant> = LazyLock::new(Instant::now);

fn part(bytes: &mut [u8]) -> iovec {
    iovec { iov_base: bytes.as_mut_ptr().cast(), iov_len: bytes.len() }
}

impl Linux {
    fn new(base: &str, seed: u64) -> Linux {
        let (server, counts, _) = &*SHARE;
        let root = Inode::new(Attr { mode: DIR | 0o755, ..Attr::default() });
        Linux {
            server: server.clone(),
            counts,
            base: base.into(),
            ahead: 0,
            random: Random(mix(seed ^ 0x11)),
            unique: 0,
            inodes: HashMap::from([(ROOT, root)]),
            names: BTreeMap::new(),
            files: HashMap::new(),
            twin: 0,
            unused: Vec::new(),
            forgets: Vec::new(),
            forgetting: Vec::new(),
            known: HashSet::new(),
        }
    }

    fn now(&self) -> u64 {
        BEGAN.elapsed().as_millis() as u64 + 1 + self.ahead
    }

    /// A request that expects exactly this many bytes.
    fn ask(&mut self, opcode: u32, node: u64, wire: Wire, size: usize) -> Res<Vec<u8>> {
        self.request(opcode, node, &wire, size, true)
    }

    /// A request that expects no more than this many bytes.
    fn ask_some(&mut self, opcode: u32, node: u64, wire: Wire, size: usize) -> Res<Vec<u8>> {
        self.request(opcode, node, &wire, size, false)
    }

    fn request(&mut self, opcode: u32, node: u64, wire: &Wire, size: usize, exact: bool) -> Res<Vec<u8>> {
        let waiting = ![FSYNC, FSYNCDIR, FALLOCATE].contains(&opcode);
        match self.send(opcode, node, wire, size, exact, waiting) {
            Err(EDEADLK) if waiting => self.send(opcode, node, wire, size, exact, false),
            result => result,
        }
    }

    fn send(&mut self, opcode: u32, node: u64, wire: &Wire, size: usize, exact: bool, waiting: bool) -> Res<Vec<u8>> {
        self.unique += 2;
        let total = 40 + wire.args.len() + wire.data.len();
        let head = Wire::default().d(&[total as u32, opcode]).q(&[self.unique, node]);
        let mut head = head.d(&[0, 0, 1, u32::from(wire.busy) << 16]).args;
        let (mut args, mut data) = (wire.args.clone(), wire.data.clone());
        let first = (PAGE - wire.start % PAGE).min(data.len());
        let (begin, rest) = data.split_at_mut(first);
        let mut request = vec![part(&mut head)];
        request.extend([&mut args[..], begin].into_iter().chain(rest.chunks_mut(PAGE)).filter(|p| !p.is_empty()).map(part));

        let (mut status, mut answer) = ([0xee; 16], vec![0xee; size]);
        let mut reply = vec![part(&mut status)];
        reply.extend(answer.chunks_mut(if exact { size.max(1) } else { PAGE }).map(part));
        const NAMES: [u32; 9] = [CREATE, MKDIR, MKNOD, SYMLINK, HARDLINK, UNLINK, RMDIR, RENAME, RENAME2];
        let naming = NAMES.contains(&opcode).then(naming);
        let written = self.server.handle(&request, &reply, waiting, &|_, _| None);
        drop(naming);

        // virtio_fs_verify_response checks the same, and a wrong answer is an input-output error for it.
        let mut status = Parts(&status);
        let (len, error, unique) = (status.d() as usize, status.d() as i32, status.q());
        assert_eq!((written, unique), (len, self.unique), "request {opcode}: length and number of the answer");
        assert!((-511..=0).contains(&error), "request {opcode}: error {error}");
        assert!(error == 0 || len == 16, "request {opcode}: error {error} has length {len}");
        if error != 0 {
            return Err(-error);
        }
        let size_of_answer = len - 16;
        assert!(size_of_answer == size || !exact && size_of_answer < size, "request {opcode}: {size_of_answer} of {size}");
        answer.truncate(size_of_answer);
        Ok(answer)
    }

    /// Nobody waits for FORGET, and the driver collects them.
    fn forget(&mut self, node: u64, count: u64) {
        self.forgets.push((node, count));
        if self.forgets.len() >= 64 {
            self.flush();
        }
    }

    fn flush(&mut self) {
        let (server, forgets, mut unique) = (self.server.clone(), take(&mut self.forgets), self.unique);
        self.unique += 2 * forgets.len() as u64;
        self.forgetting.push(thread::spawn(move || {
            for (node, count) in forgets {
                unique += 2;
                let mut request = Wire::default().d(&[48, FORGET]).q(&[unique, node]).d(&[0; 4]).q(&[count]).args;
                server.handle(&[part(&mut request)], &[], false, &|_, _| None);
            }
        }));
    }

    // -------------------------------------------------------------------- What it remembers

    fn inode(&mut self, node: u64) -> &mut Inode {
        self.inodes.get_mut(&node).expect("Linux has forgotten the file it works with")
    }

    fn kind(&self, node: u64) -> u32 {
        self.inodes[&node].attr.mode & KIND
    }

    fn counter(&self, node: u64) -> u32 {
        self.counts.0[node as usize % MESSAGES].load(SeqCst)
    }

    /// Has the file changed on the Mac since the counter was `seen`. The attributes of a file have its lower 24 bits.
    fn changed(&self, node: u64, seen: u32) -> bool {
        (self.counter(node) ^ seen) << 8 != 0
    }

    fn expired(&self, node: u64) -> bool {
        let inode = &self.inodes[&node];
        let old_message = || self.counts.0[MESSAGES].load(SeqCst) != inode.attr.rdev;
        inode.until < self.now() || self.changed(node, inode.attr.flags >> 8) || inode.attr.flags & UNTIL_MESSAGE != 0 && old_message()
    }

    fn busy(&self, node: u64) -> bool {
        self.kind(node) == FILE && self.inodes[&node].open > 0
    }

    /// New attributes of a file. The contents are always checked by time, except in the answer to SETATTR.
    fn learn(&mut self, node: u64, attr: &Attr, valid: u64, by_time: bool) {
        let until = if valid == 0 { 0 } else { self.now() + valid };
        let inode = self.inode(node);
        assert_eq!(inode.attr.mode & KIND, attr.mode & KIND, "file {node} has changed its type");
        let old = replace(&mut inode.attr, *attr);
        (inode.until, inode.stale) = (until, 0);
        if old.size != attr.size || by_time && old.times[1] != attr.times[1] {
            inode.pages.clear();
        }
    }

    fn getattr(&mut self, node: u64, slot: Option<u32>) -> Res {
        let handle = slot.filter(|_| self.kind(node) == FILE).map(|slot| self.files[&slot].handle);
        let args = Wire::default().d(&[handle.is_some().into(), 0]).q(&[handle.unwrap_or(0)]);
        let answer = self.ask(GETATTR, node, args, 104)?;
        self.attr_answer(node, &answer, true);
        Ok(())
    }

    fn attr_answer(&mut self, node: u64, answer: &[u8], by_time: bool) {
        let mut answer = Parts(answer);
        let valid = answer.q() * 1000 + u64::from(answer.d()) / 1_000_000;
        answer.d();
        self.learn(node, &Attr::read(&mut answer), valid, by_time);
    }

    /// Asks for the attributes again if the remembered ones will not do.
    fn update(&mut self, node: u64, slot: Option<u32>, needed: u32) -> Res {
        if self.inode(node).stale & needed == 0 && !self.expired(node) {
            return Ok(());
        }
        match self.getattr(node, slot) {
            Err(ENOENT | ESTALE) if self.busy(node) || self.inode(node).dead => Ok(()), // deleted, but open here
            result => result,
        }
    }

    fn permission(&mut self, node: u64) -> Res {
        if self.inode(node).stale & (MODE | OWNERS) != 0 || self.expired(node) {
            self.getattr(node, None)?;
        }
        Ok(())
    }

    fn ask_name(&mut self, dir: u64, name: &Text) -> Res<Entry> {
        let answer = self.ask(LOOKUP, dir, Wire::default().name(name), Entry::SIZE)?;
        Ok(Entry::read(&mut Parts(&answer)))
    }

    /// fuse_dentry_revalidate: the number of the file, or 0 if the remembered name is good, otherwise look for it.
    fn recall(&mut self, dir: u64, name: &Text, how: u32) -> Option<u64> {
        let key = (dir, name.clone());
        let known = *self.names.get(&key)?;
        if !self.respelled(&key, known.node, how) {
            let parent = &self.inodes[&dir];
            let added = known.node == 0 && known.added != parent.added;
            let told = known.node != 0 && parent.attr.flags & WATCHED != 0 && how == TARGET;
            if known.until >= self.now() && !self.changed(dir, known.change) && !added && (how == 0 || told) {
                return Some(known.node);
            }
            if known.node != 0
                && let Ok(entry) = self.ask_name(dir, name)
                && entry.node != 0
            {
                if entry.node == known.node {
                    self.inode(entry.node).lookups += 1;
                    self.learn(entry.node, &entry.attr, entry.attr_for, true);
                    self.trust(&key, &entry);
                    return Some(entry.node);
                }
                self.forget(entry.node, 1);
            }
        }
        self.drop_name(&key);
        None
    }

    /// The number of the file with this name, or 0.
    fn lookup(&mut self, dir: u64, name: &Text, how: u32) -> Res<u64> {
        self.twin = 0;
        if let Some(node) = self.recall(dir, name, how) {
            return Ok(node);
        }
        let entry = match self.ask_name(dir, name) {
            Err(ENOENT) => return Ok(0),
            entry => entry?,
        };
        let key = (dir, name.clone());
        if self.inodes.contains_key(&entry.node) && self.respelled(&key, entry.node, how) {
            self.inode(entry.node).lookups += 1;
            self.learn(entry.node, &entry.attr, entry.attr_for, true);
            self.twin = entry.node;
            return Ok(0);
        }
        self.remember(dir, name, &entry);
        Ok(entry.node)
    }

    /// geckon_respelled: a rename that changes only the case of letters must reach the Mac.
    fn respelled(&self, key: &(u64, Text), node: u64, how: u32) -> bool {
        how & (TARGET | ANEW) == TARGET
            && node != 0
            && self.inodes[&node].names.iter().any(|alias| alias != key && alias.0 == key.0 && self.one_name(node, &alias.1, &key.1))
    }

    /// Two names of a file in one folder of the Mac are either links or one name spelled differently.
    fn one_name(&self, node: u64, a: &Text, b: &Text) -> bool {
        self.kind(node) == DIR || self.inodes[&node].attr.links == 1 || a.0.eq_ignore_ascii_case(&b.0)
    }

    fn trust(&mut self, key: &(u64, Text), entry: &Entry) {
        let until = if entry.name_for == 0 { 0 } else { self.now() + entry.name_for };
        let added = self.inodes[&key.0].added;
        self.names.insert(key.clone(), Name { node: entry.node, until, change: entry.change, added });
    }

    fn remember(&mut self, dir: u64, name: &Text, entry: &Entry) {
        let key = (dir, name.clone());
        if entry.node != 0 {
            self.known.insert(entry.node);
            let inode = self.inodes.entry(entry.node).or_insert_with(|| Inode::new(entry.attr));
            inode.lookups += 1;
            // A folder has one name. If it was found under another one, it was renamed on the Mac.
            let old = if entry.attr.mode & KIND == DIR { take(&mut inode.names) } else { BTreeSet::new() };
            inode.names.insert(key.clone());
            old.iter().for_each(|key| _ = self.names.remove(key));
            self.learn(entry.node, &entry.attr, entry.attr_for, true);
        }
        self.trust(&key, entry);
    }

    fn drop_name(&mut self, key: &(u64, Text)) {
        let Some(known) = self.names.remove(key).filter(|known| known.node != 0) else { return };
        if self.kind(known.node) == DIR {
            self.drop_names_in(known.node);
        }
        self.inode(known.node).names.remove(key);
        self.unused.push(known.node);
    }

    fn drop_names_in(&mut self, dir: u64) {
        let inside = self.names.range((dir, Text::default())..).take_while(|(key, _)| key.0 == dir);
        let inside: Vec<_> = inside.map(|(key, _)| key.clone()).collect();
        inside.iter().for_each(|key| self.drop_name(key));
    }

    /// Forgets files without names that nobody has open.
    fn sweep(&mut self) {
        while let Some(node) = self.unused.pop() {
            if node != ROOT && self.inodes.get(&node).is_some_and(|inode| inode.names.is_empty() && inode.open == 0) {
                self.drop_names_in(node);
                let inode = self.inodes.remove(&node).unwrap();
                self.forget(node, inode.lookups);
            }
        }
    }

    /// Memory is short: Linux forgets some of the names, lists and pages.
    fn squeeze(&mut self) {
        let nodes: Vec<u64> = self.inodes.keys().copied().collect();
        for node in nodes {
            if self.random.chance(30) {
                let some = self.random.below(4) as u64;
                let inode = self.inode(node);
                inode.pages.retain(|page, _| page % 4 < some);
                inode.list = List::default();
            }
        }
        let names: Vec<_> = self.names.iter().map(|(key, name)| (key.clone(), name.node)).collect();
        for (key, node) in names {
            let holds = |linux: &Linux| linux.names.range((node, Text::default())..).next().is_some_and(|(k, _)| k.0 == node);
            let used = node != 0 && (self.inodes.get(&node).is_none_or(|inode| inode.open > 0) || holds(self));
            if !used && self.random.chance(30) {
                self.drop_name(&key);
            }
        }
        self.sweep();
    }

    // --------------------------------------------------------------------------------- VFS

    /// The folder and the last name of a path. In this test there are never symbolic links on the way.
    fn parent(&mut self, path: &Text, how: u32) -> Res<(u64, Text)> {
        let mut parts = self.base.join(path).split();
        let last = parts.pop().unwrap();
        let mut dir = ROOT;
        for part in &parts {
            self.permission(dir)?;
            dir = match self.lookup(dir, part, how)? {
                0 => return Err(ENOENT),
                node if self.kind(node) != DIR => return Err(ENOTDIR),
                node => node,
            };
        }
        self.permission(dir)?;
        Ok((dir, last))
    }

    fn find(&mut self, path: &Text, how: u32) -> Res<u64> {
        let (dir, name) = self.parent(path, how)?;
        Some(self.lookup(dir, &name, how)?).filter(|&node| node != 0).ok_or(ENOENT)
    }

    /// After ESTALE the kernel repeats the call once, without trusting the names.
    fn again<T>(&mut self, call: impl Fn(&mut Linux, u32) -> Res<T>) -> Res<T> {
        match call(self, 0) {
            Err(ESTALE) => call(self, ANEW),
            result => result,
        }
    }

    fn dir_changed(&mut self, dir: u64, added: bool) {
        let inode = self.inode(dir);
        inode.stale |= WRITTEN | LINKS;
        inode.changes += 1;
        inode.added += u32::from(added);
    }

    /// Creates anything except an ordinary file.
    fn make(&mut self, opcode: u32, path: &Text, kind: u32, args: impl Fn(&Text) -> Wire) -> Res<Answer> {
        self.again(|linux, how| {
            let (dir, name) = linux.parent(path, how)?;
            if linux.lookup(dir, &name, how | ABSENT)? != 0 {
                return Err(EEXIST);
            }
            linux.make_in(opcode, dir, name.clone(), kind, args(&name))
        })
    }

    fn make_in(&mut self, opcode: u32, dir: u64, name: Text, kind: u32, args: Wire) -> Res<Answer> {
        let answer = self.ask(opcode, dir, args, Entry::SIZE);
        if answer == Err(EEXIST) {
            self.drop_name(&(dir, name.clone()));
        }
        let entry = Entry::read(&mut Parts(&answer?));
        assert!(entry.node != 0 && entry.attr.mode & KIND == kind, "created the wrong thing: {entry_mode:o}", entry_mode = entry.attr.mode);
        self.names.remove(&(dir, name.clone()));
        self.remember(dir, &name, &entry);
        self.dir_changed(dir, true);
        Ok(Answer::Done)
    }

    fn expire_names(&mut self, node: u64) {
        for key in self.inodes[&node].names.clone() {
            self.names.get_mut(&key).unwrap().until = 0;
        }
    }

    fn unlinked(&mut self, dir: u64, name: Text, node: u64) {
        let is_dir = self.kind(node) == DIR;
        let inode = self.inode(node);
        inode.attr.links = if is_dir { 0 } else { inode.attr.links.saturating_sub(1) };
        inode.stale |= CTIME;
        inode.dead |= is_dir;
        self.expire_names(node);
        self.drop_name(&(dir, name));
    }

    fn remove(&mut self, path: &Text, directory: bool) -> Res<Answer> {
        self.again(|linux, how| {
            let (dir, name) = linux.parent(path, how)?;
            let node = Some(linux.lookup(dir, &name, how)?).filter(|&node| node != 0).ok_or(ENOENT)?;
            match linux.kind(node) == DIR {
                true if !directory => return Err(EISDIR),
                false if directory => return Err(ENOTDIR),
                _ => {}
            }
            let wire = Wire { busy: linux.busy(node) && !directory, ..Wire::default() }.name(&name);
            let closed = linux.inodes[&node].closed;
            let wire = if closed != 0 && !directory { wire.q(&[closed]) } else { wire };
            match linux.ask(if directory { RMDIR } else { UNLINK }, dir, wire, 0) {
                Ok(_) => {
                    linux.dir_changed(dir, false);
                    linux.unlinked(dir, name, node);
                    Ok(Answer::Done)
                }
                Err(ENOENT) => {
                    linux.drop_name(&(dir, name));
                    Err(ENOENT)
                }
                Err(error) => Err(error),
            }
        })
    }

    /// A folder and all the folders it lies in.
    fn above(&self, mut dir: u64) -> Vec<u64> {
        let mut list = vec![dir];
        while let Some((up, _)) = self.inodes[&dir].names.first() {
            dir = *up;
            list.push(dir);
        }
        list
    }

    fn rename(&mut self, from: &Text, to: &Text, flags: u32) -> Res<Answer> {
        self.again(|linux, how| {
            let (old_dir, old_name) = linux.parent(from, how)?;
            let (new_dir, new_name) = linux.parent(to, how)?;
            let node = Some(linux.lookup(old_dir, &old_name, how)?).filter(|&node| node != 0).ok_or(ENOENT)?;
            let role = [TARGET, TARGET | ABSENT, 0][flags as usize];
            let target = linux.lookup(new_dir, &new_name, how | role)?;
            let is_dir = linux.kind(node) == DIR;
            if flags == NO_REPLACE && target != 0 {
                return Err(EEXIST);
            }
            if flags == EXCHANGE && target == 0 {
                return Err(ENOENT);
            }
            if is_dir && linux.above(new_dir).contains(&node) {
                return Err(EINVAL);
            }
            if target != 0 && linux.above(old_dir).contains(&target) {
                return Err(if flags == EXCHANGE { EINVAL } else { ENOTEMPTY });
            }
            // When the name is the same and the place under it seems empty, the Mac decides.
            if node == target || linux.twin == 0 && (old_dir, &old_name) == (new_dir, &new_name) {
                return Ok(Answer::Done);
            }
            if target != 0 && flags != EXCHANGE {
                match linux.kind(target) == DIR {
                    true if !is_dir => return Err(EISDIR),
                    false if is_dir => return Err(ENOTDIR),
                    _ => {}
                }
            }
            if linux.twin != 0 && (linux.twin != node || old_dir != new_dir || !linux.one_name(node, &old_name, &new_name)) {
                return Err(ESTALE); // not that spelling, and the kernel must be shown that the name is taken
            }

            let change = linux.counter(new_dir);
            let busy = flags != EXCHANGE && target != 0 && linux.busy(target);
            let wire = Wire { busy, ..Wire::default() }.q(&[new_dir]);
            let wire = if flags == 0 { wire } else { wire.d(&[flags, 0]) }.name(&old_name).name(&new_name);
            let (old, new) = ((old_dir, old_name), (new_dir, new_name));
            match linux.ask(if flags == 0 { RENAME } else { RENAME2 }, old_dir, wire, 0) {
                Ok(_) => {}
                Err(ENOENT) => {
                    linux.drop_name(&old);
                    if target != 0 {
                        linux.drop_name(&new);
                    }
                    return Err(ENOENT);
                }
                Err(error) => return Err(error),
            }
            linux.inode(node).stale |= CTIME;
            linux.expire_names(node);
            let new_dir_attr = linux.inodes[&new_dir].attr;
            let mut known = linux.names.get(&old).copied().unwrap_or(Name { node, ..Name::default() });
            if flags == 0 && new_dir_attr.flags & WATCHED != 0 && (is_dir || linux.inodes[&node].attr.links == 1) {
                (known.until, known.change) = (linux.now() + 60_000, change);
            }
            linux.dir_changed(old_dir, flags == EXCHANGE);
            linux.dir_changed(new_dir, true);
            linux.names.remove(&old);
            linux.inode(node).names.remove(&old);
            if flags == EXCHANGE {
                linux.inode(target).stale |= CTIME;
                let other = linux.names.get(&new).copied().unwrap_or(Name { node: target, ..Name::default() });
                linux.inode(target).names.remove(&new);
                linux.inode(target).names.insert(old.clone());
                linux.names.insert(old, other);
            } else if target != 0 {
                linux.unlinked(new.0, new.1.clone(), target);
            }
            linux.inode(node).names.insert(new.clone());
            linux.names.insert(new, known);
            Ok(Answer::Done)
        })
    }

    // ---------------------------------------------------------------- Attributes of a file

    /// What stat shows to a program that is root.
    fn seen(&self, node: u64) -> Answer {
        let attr = &self.inodes[&node].attr;
        let anybody = attr.flags & ANY_OWNER != 0;
        Answer::Stat(Stat {
            mode: attr.mode,
            size: attr.size,
            links: attr.links,
            owner: if anybody { (0, 0) } else { (attr.uid, attr.gid) },
            ino: attr.ino,
            mtime: attr.times[1],
            ctime: attr.times[2],
        })
    }

    /// A write, a truncation and a change of owner take security.capability away from the file.
    fn strip_caps(&mut self, node: u64) -> Res {
        let name = CAPS.into();
        if self.kind(node) == FILE && self.get_attr(node, &name, 0).is_ok() {
            self.remove_attr(node, &name)?;
        }
        Ok(())
    }

    fn setattr(&mut self, node: u64, handle: Option<u64>, mut valid: u32, set: Set) -> Res<Answer> {
        if handle.is_some() {
            valid |= SET_BY_HANDLE;
        }
        if valid & SET_SIZE != 0 {
            valid |= SET_LOCK_OWNER;
        }
        let flags = self.inodes[&node].attr.flags;
        if valid & !SET_BY_HANDLE == SET_MODE && flags & NO_CAPS != 0 && !self.expired(node) {
            valid |= REST_IS_KNOWN;
        }
        let wire = Wire::default().d(&[valid, 0]).q(&[handle.unwrap_or(0), set.size, 0, set.atime.0, set.mtime.0, 0]);
        let wire = wire.d(&[set.atime.1, set.mtime.1, 0, set.mode, 0, set.owner.0, set.owner.1, 0]);
        let answer = self.ask(SETATTR, node, wire, 104)?;
        let dummy = u32::from_le_bytes(answer[12..16].try_into().unwrap());
        if valid & REST_IS_KNOWN != 0 && dummy == 1 {
            let inode = self.inode(node);
            inode.attr.mode = inode.attr.mode & KIND | set.mode & 0o7777;
            inode.stale |= CTIME;
        } else {
            self.attr_answer(node, &answer, false);
        }
        if valid & SET_MODE != 0 && self.kind(node) == DIR {
            self.expire_names(node);
        }
        Ok(Answer::Done)
    }

    fn chown(&mut self, node: u64, uid: Option<u32>, gid: Option<u32>) -> Res<Answer> {
        let mut valid = uid.map_or(0, |_| SET_UID) | gid.map_or(0, |_| SET_GID);
        let mut mode = 0;
        if self.kind(node) != DIR {
            self.strip_caps(node)?;
            if self.inode(node).stale & MODE != 0 || self.expired(node) {
                self.getattr(node, None)?;
            }
            let old = self.inodes[&node].attr.mode;
            mode = old & !0o4000 & if old & 0o2010 == 0o2010 { !0o2000 } else { !0 };
            valid |= if mode != old { SET_MODE } else { 0 };
        }
        if self.inodes[&node].attr.flags & ANY_OWNER != 0 {
            valid &= !(if uid == Some(0) { SET_UID } else { 0 } | if gid == Some(0) { SET_GID } else { 0 });
        }
        if valid == 0 {
            return Ok(Answer::Done);
        }
        self.setattr(node, None, valid, Set { mode, owner: (uid.unwrap_or(0), gid.unwrap_or(0)), ..Set::default() })
    }

    /// Only files and folders can have user.*.
    fn attr_allowed(&self, node: u64, name: &Text, error: i32) -> Res {
        let missing = name.0.starts_with(b"user.") && ![FILE, DIR].contains(&self.kind(node));
        if missing { Err(error) } else { Ok(()) }
    }

    fn set_attr(&mut self, node: u64, name: &Text, value: &Text, flags: u32) -> Res<Answer> {
        self.attr_allowed(node, name, EPERM)?;
        let mut wire = Wire::default().d(&[value.0.len() as u32, flags]).name(name);
        wire.args.extend(&value.0);
        self.ask(SETXATTR, node, wire, 0)?;
        let inode = self.inode(node);
        inode.attr.flags &= !NO_CAPS;
        inode.stale |= CTIME;
        Ok(Answer::Done)
    }

    fn get_attr(&mut self, node: u64, name: &Text, size: usize) -> Res<Answer> {
        self.attr_allowed(node, name, ENODATA)?;
        if self.inodes[&node].attr.flags & NO_CAPS != 0 && name.0 == CAPS.as_bytes() {
            return Err(ENODATA);
        }
        let wire = Wire::default().d(&[size as u32, 0]).name(name);
        if size == 0 {
            let answer = self.ask(GETXATTR, node, wire, 8)?;
            return Ok(Answer::Count(Parts(&answer).d() as usize));
        }
        Ok(Answer::Data(Text(self.ask_some(GETXATTR, node, wire, size)?)))
    }

    fn remove_attr(&mut self, node: u64, name: &Text) -> Res<Answer> {
        self.attr_allowed(node, name, EPERM)?;
        self.ask(REMOVEXATTR, node, Wire::default().name(name), 0)?;
        self.inode(node).stale |= CTIME;
        Ok(Answer::Done)
    }

    fn attrs(&mut self, node: u64) -> Res<Answer> {
        let answer = self.ask(LISTXATTR, node, Wire::default().d(&[0, 0]), 8)?;
        let size = Parts(&answer).d() as usize;
        let mut attrs = BTreeMap::new();
        if size == 0 {
            return Ok(Answer::Attrs(attrs));
        }
        let names = self.ask_some(LISTXATTR, node, Wire::default().d(&[size as u32, 0]), size)?;
        assert!(names.last().is_none_or(|&byte| byte == 0), "the list of attributes is cut short");
        for name in names.split(|&byte| byte == 0).filter(|name| !name.is_empty()).map(|name| Text(name.to_vec())) {
            let Answer::Data(value) = self.get_attr(node, &name, 1 << 16)? else { unreachable!() };
            attrs.insert(name, value);
        }
        Ok(Answer::Attrs(attrs))
    }

    // --------------------------------------------------------------------------- Contents

    fn open(&mut self, slot: u32, path: &Text, flags: u32, mode: u32) -> Res<Answer> {
        self.again(|linux, how| {
            let (dir, name) = linux.parent(path, how)?;
            let key = (dir, name.clone());
            let node = if flags & CREAT == 0 {
                linux.lookup(dir, &name, how)?
            } else {
                match linux.recall(dir, &name, how | if flags & EXCL != 0 { ABSENT } else { 0 }) {
                    Some(0) => return linux.create(slot, key, flags, mode),
                    Some(_) if flags & EXCL != 0 => return Err(EEXIST),
                    Some(node) => node,
                    // Most likely there is no such file, and there is no reason to ask about it separately.
                    None => match linux.create(slot, key.clone(), flags | EXCL, mode) {
                        Err(EEXIST) if flags & EXCL == 0 => match linux.lookup(dir, &name, 0)? {
                            0 => return linux.create(slot, key, flags, mode),
                            node => node,
                        },
                        result => return result,
                    },
                }
            };
            match if node == 0 { return Err(ENOENT) } else { linux.kind(node) } {
                LINK => Err(ELOOP),
                DIR => Err(EISDIR),
                FILE => {
                    linux.permission(node)?;
                    if flags & TRUNC != 0 {
                        linux.strip_caps(node)?;
                    }
                    linux.open_node(slot, node, flags)
                }
                _ => Err(ENXIO),
            }
        })
    }

    fn create(&mut self, slot: u32, key: (u64, Text), flags: u32, mode: u32) -> Res<Answer> {
        let wire = Wire::default().d(&[flags, FILE | mode, 0, 0]).name(&key.1);
        let answer = self.ask(CREATE, key.0, wire, Entry::SIZE + 16);
        if answer == Err(EEXIST) {
            self.drop_name(&key);
        }
        let answer = answer?;
        let mut answer = Parts(&answer);
        let entry = Entry::read(&mut answer);
        assert!(entry.node != 0 && entry.attr.mode & KIND == FILE, "what was created is not a file");
        self.names.remove(&key);
        self.remember(key.0, &key.1, &entry);
        self.dir_changed(key.0, true);
        self.opened(slot, entry.node, answer.q(), flags);
        assert_eq!(answer.d(), 2, "Linux must go on remembering the contents of the file");
        if flags & TRUNC != 0 {
            self.inode(entry.node).pages.clear();
        }
        Ok(Answer::Done)
    }

    fn opened(&mut self, slot: u32, node: u64, handle: u64, flags: u32) {
        assert!(self.files.insert(slot, Open { node, handle, flags, at: 0 }).is_none(), "slot {slot} is taken");
        self.inode(node).open += 1;
    }

    fn open_node(&mut self, slot: u32, node: u64, flags: u32) -> Res<Answer> {
        if self.is_cached(node, flags) {
            self.opened(slot, node, NO_HANDLE, flags);
            return Ok(Answer::Done);
        }
        let answer = self.ask(OPEN, node, Wire::default().d(&[flags & !(CREAT | EXCL), 0]), 16)?;
        self.opened(slot, node, Parts(&answer).q(), flags);
        if flags & TRUNC != 0 {
            let inode = self.inode(node);
            inode.attr.size = 0;
            inode.stale |= WRITTEN;
            inode.pages.clear();
            return Ok(Answer::Done);
        }
        // geckon_opened
        let change = self.counter(node);
        if self.update(node, Some(slot), WRITTEN).is_err() {
            let inode = self.inode(node);
            inode.opened = None;
            inode.pages.clear();
        } else if !self.unchanged(node, change) {
            let inode = self.inode(node);
            inode.opened = Some((change, inode.attr.times[2]));
            inode.pages.clear();
        }
        Ok(Answer::Done)
    }

    fn unchanged(&self, node: u64, change: u32) -> bool {
        let inode = &self.inodes[&node];
        inode.opened == Some((change, inode.attr.times[2]))
    }

    /// geckon_cached: the whole file is in memory and has not changed, there is no need to open it on the Mac.
    fn is_cached(&mut self, node: u64, flags: u32) -> bool {
        let change = self.counter(node);
        let whole = |linux: &Linux| {
            let inode = &linux.inodes[&node];
            inode.pages.len() >= inode.attr.size.div_ceil(PAGE as u64) as usize
        };
        let inode = &self.inodes[&node];
        let read_only = flags & (WRITE_ONLY | READ_WRITE | TRUNC) == 0;
        if !read_only || inode.opened.is_none() || inode.stale & WRITTEN != 0 || !whole(self) {
            return false;
        }
        if inode.attr.flags & WATCHED == 0 {
            self.inode(node).stale |= CTIME;
        }
        self.update(node, None, WRITTEN).is_ok() && self.unchanged(node, change) && whole(self)
    }

    /// geckon_ensure_open: a file opened from memory is now opened by the Mac too.
    fn ensure_open(&mut self, slot: u32) -> Res {
        let open = self.files[&slot];
        if open.handle == NO_HANDLE {
            let answer = self.ask(OPEN, open.node, Wire::default().d(&[open.flags, 0]), 16)?;
            self.files.get_mut(&slot).unwrap().handle = Parts(&answer).q();
        }
        Ok(())
    }

    fn close(&mut self, slot: u32) {
        let open = self.files.remove(&slot).unwrap();
        if self.kind(open.node) == FILE && open.handle != NO_HANDLE {
            // Waiting for the close is worth it only if others need the folder.
            if open.flags & (WRITE_ONLY | READ_WRITE) == 0 || self.random.chance(80) {
                self.inode(open.node).closed = open.handle;
                self.forget(open.node, CLOSE_HANDLE | open.handle);
            } else {
                let wire = Wire::default().q(&[open.handle]).d(&[open.flags, 0]).q(&[0]);
                self.ask(RELEASE, open.node, wire, 0).expect("the file did not close");
            }
        }
        self.inode(open.node).open -= 1;
        self.unused.push(open.node);
    }

    fn read(&mut self, slot: u32, offset: u64, count: usize) -> Res<Vec<u8>> {
        let node = self.files[&slot].node;
        // If the file is deleted on the Mac, what is left in memory is read.
        if !self.expired(node) || self.ensure_open(slot).is_ok() {
            self.update(node, Some(slot), SIZE)?;
        }
        let mut data = Vec::new();
        while data.len() < count {
            let at = offset + data.len() as u64;
            let (index, start) = (at / PAGE as u64, at as usize % PAGE);
            let inode = self.inode(node);
            let left = inode.attr.size.saturating_sub(at).min((count - data.len()) as u64) as usize;
            if left == 0 {
                break;
            }
            match inode.pages.get(&index) {
                Some(page) => data.extend(&page[start..][..left.min(PAGE - start)]),
                None => self.fetch(slot, index)?,
            }
        }
        Ok(data)
    }

    /// Reads pages beginning with this one: as many in a row as read-ahead wants.
    fn fetch(&mut self, slot: u32, index: u64) -> Res {
        let open = self.files[&slot];
        let size = self.inodes[&open.node].attr.size;
        let last = (size.div_ceil(PAGE as u64) - index).min(self.random.one(&[1, 4, 32, 256])) as usize;
        let have = &self.inodes[&open.node].pages;
        let count = (1..last).find(|&i| have.contains_key(&(index + i as u64))).unwrap_or(last);
        let mut answer = Err(EIO);
        for pages in [count, 1] {
            let wire = Wire::default().q(&[open.handle, index * PAGE as u64]).d(&[(pages * PAGE) as u32, 0]);
            answer = self.ask_some(READ, open.node, wire.q(&[0]).d(&[open.flags, 0]), pages * PAGE).map(|data| (pages, data));
            if answer.is_ok() {
                break;
            }
        }
        let (pages, data) = answer?;
        let inode = self.inode(open.node);
        inode.stale |= ATIME;
        if data.len() < pages * PAGE {
            inode.attr.size = inode.attr.size.min(index * PAGE as u64 + data.len() as u64);
        }
        for (i, chunk) in data.chunks(PAGE).enumerate() {
            let mut page = Box::new([0; PAGE]);
            page[..chunk.len()].copy_from_slice(chunk);
            inode.pages.insert(index + i as u64, page);
        }
        Ok(())
    }

    /// truncate_pagecache_range: in memory this place now has zeros.
    fn blank(&mut self, node: u64, from: u64, to: u64) {
        let size = PAGE as u64;
        self.inode(node).pages.retain(|&index, page| {
            let (begin, end) = (from.max(index * size), to.min((index + 1) * size));
            if begin < end {
                page[(begin - index * size) as usize..(end - index * size) as usize].fill(0);
            }
            begin >= end || end - begin < size
        });
    }

    fn write(&mut self, slot: u32, offset: u64, data: &[u8]) -> Res<Answer> {
        let Open { node, handle, flags, .. } = self.files[&slot];
        if flags & (WRITE_ONLY | READ_WRITE) == 0 {
            return Err(EBADF);
        }
        let size = self.inodes[&node].attr.size;
        let mut at = if flags & APPEND != 0 { size } else { offset };
        if data.is_empty() {
            return Ok(Answer::Count(0));
        }
        self.strip_caps(node)?;
        if at > size {
            self.blank(node, size, at);
        }
        let (mut done, mut result) = (0, Ok(()));
        while done < data.len() && result.is_ok() {
            // A page that is not in memory is written in part only if it is the last one in the request.
            let mut count = 0;
            for _ in 0..256 {
                let position = at + count as u64;
                let (index, from) = (position / PAGE as u64, position as usize % PAGE);
                let part = &data[done + count..][..(PAGE - from).min(data.len() - done - count)];
                if part.is_empty() {
                    break;
                }
                count += part.len();
                let pages = &mut self.inode(node).pages;
                if part.len() == PAGE {
                    pages.insert(index, Box::new([0; PAGE]));
                }
                let Some(page) = pages.get_mut(&index) else { break };
                page[from..][..part.len()].copy_from_slice(part);
                if from + part.len() != PAGE {
                    break;
                }
            }
            let wire = Wire { data: data[done..][..count].to_vec(), start: at as usize % PAGE, ..Wire::default() };
            let wire = wire.q(&[handle, at]).d(&[count as u32, 0]).q(&[0]).d(&[flags & !(CREAT | EXCL | TRUNC), 0]);
            match self.ask(WRITE, node, wire, 8) {
                Ok(answer) => {
                    let written = Parts(&answer).d() as usize;
                    assert!(written <= count, "written {written} of {count}");
                    (done, at) = (done + written, at + written as u64);
                    result = if written == count { Ok(()) } else { Err(EIO) };
                }
                Err(error) => result = Err(error),
            }
        }
        let inode = self.inode(node);
        inode.stale |= WRITTEN;
        if done > 0 {
            inode.attr.size = inode.attr.size.max(at);
            return Ok(Answer::Count(done));
        }
        result.map(|()| Answer::Count(0))
    }

    fn allocate(&mut self, slot: u32, mode: u32, offset: u64, length: u64) -> Res<Answer> {
        let Open { node, handle, flags, .. } = self.files[&slot];
        if flags & (WRITE_ONLY | READ_WRITE) == 0 {
            return Err(EBADF);
        }
        self.strip_caps(node)?;
        self.ask(FALLOCATE, node, Wire::default().q(&[handle, offset, length]).d(&[mode, 0]), 0)?;
        let (size, end) = (self.inodes[&node].attr.size, offset + length);
        if mode & 1 == 0 && end > size {
            self.blank(node, size, end);
            self.inode(node).attr.size = end;
        }
        if mode & 2 != 0 {
            self.blank(node, offset, end);
        }
        self.inode(node).stale |= WRITTEN;
        Ok(Answer::Done)
    }

    // ---------------------------------------------------------------- The list of a folder

    /// The next `most` names of a folder. Empty: the list is over.
    fn next(&mut self, slot: u32, most: usize) -> Res<Vec<(Text, u32)>> {
        let Open { node, at, .. } = self.files[&slot];
        if self.inodes[&node].dead {
            return Err(ENOENT);
        }
        if at == 0 {
            self.update(node, None, MTIME | CTIME)?;
        }
        let mut found = self.next_known(node, at, most);
        if found.is_none() && at == 0 {
            self.read_whole(node)?;
            found = self.next_known(node, at, most);
        }
        let found = match found {
            Some(found) => found,
            None => self.next_unknown(node, at, most)?,
        };
        if let Some(last) = found.last() {
            self.files.get_mut(&slot).unwrap().at = last.next;
        }
        Ok(found.into_iter().map(|entry| (entry.name, entry.kind)).collect())
    }

    /// fuse_readdir_cached
    fn next_known(&mut self, node: u64, at: u64, most: usize) -> Option<Vec<Dirent>> {
        let inode = self.inode(node);
        let times = (inode.attr.times[1], inode.attr.times[2]);
        if at == 0 && inode.list.complete && (inode.list.changes, inode.list.times) != (inode.changes, times) {
            inode.list = List::default();
        }
        if !inode.list.complete {
            if at == 0 && inode.list.entries.is_empty() {
                (inode.list.changes, inode.list.times) = (inode.changes, times);
            }
            return None;
        }
        let entries = &inode.list.entries;
        let start = if at == 0 { 0 } else { entries.iter().position(|entry| entry.next == at)? + 1 };
        Some(entries[start..].iter().take(most).cloned().collect())
    }

    /// geckon_fill_cache. The answer is smaller if Linux did not find enough pages.
    fn read_whole(&mut self, node: u64) -> Res {
        let mut at = 0;
        loop {
            let size = self.random.one(&[4096, 8192, 1 << 17, 1 << 17]);
            let wire = Wire::default().q(&[0, at]).d(&[size as u32, 0]).q(&[0]).d(&[0, 1]);
            let answer = self.ask_some(READDIRPLUS, node, wire, size)?;
            if answer.is_empty() {
                return Ok(());
            }
            let list = Self::parse_list(&answer, true);
            assert!(!list.is_empty(), "there is not a single entry in the answer");
            for (entry, dirent) in list {
                let list = &mut self.inode(node).list;
                if dirent.name.0.is_empty() {
                    list.complete |= list.end == at;
                    return Ok(());
                }
                if !list.complete && list.end == at {
                    list.end = dirent.next;
                    list.entries.push(dirent.clone());
                }
                self.link_entry(node, &dirent.name, entry);
                at = dirent.next;
            }
        }
    }

    /// fuse_readdir_uncached: the rest of a list that Linux has already forgotten.
    fn next_unknown(&mut self, node: u64, at: u64, most: usize) -> Res<Vec<Dirent>> {
        let (plus, size) = (at == 0 || self.random.chance(50), self.random.one(&[4096, 32768, 1 << 20]));
        let wire = Wire::default().q(&[0, at]).d(&[size as u32, 0]).q(&[0]).d(&[0, 0]);
        let answer = self.ask_some(if plus { READDIRPLUS } else { READDIR }, node, wire, size)?;
        self.inode(node).stale |= ATIME;
        let mut found = Vec::new();
        for (entry, dirent) in Self::parse_list(&answer, plus) {
            assert!(!dirent.name.0.is_empty(), "nobody asked to mark the end of the list");
            self.link_entry(node, &dirent.name, entry);
            if found.len() < most {
                found.push(dirent);
            }
        }
        Ok(found)
    }

    fn parse_list(mut bytes: &[u8], plus: bool) -> Vec<(Option<Entry>, Dirent)> {
        let mut list = Vec::new();
        while bytes.len() >= 24 + if plus { Entry::SIZE } else { 0 } {
            let mut parts = Parts(bytes);
            let entry = plus.then(|| Entry::read(&mut parts));
            let [_, next] = [(); 2].map(|()| parts.q());
            let [size, kind] = [(); 2].map(|()| parts.d());
            let name = Text(parts.0.get(..size as usize).expect("the name did not fit").to_vec());
            assert!(!name.0.contains(&b'/') && !name.0.contains(&0), "name {name:?}");
            bytes = parts.0.get(name.0.len().next_multiple_of(8)..).unwrap_or_default();
            list.push((entry, Dirent { name, kind, next }));
        }
        list
    }

    /// fuse_direntplus_link
    fn link_entry(&mut self, dir: u64, name: &Text, entry: Option<Entry>) {
        let Some(entry) = entry.filter(|entry| entry.node != 0 && name.0 != b"." && name.0 != b"..") else { return };
        let key = (dir, name.clone());
        match self.names.get(&key) {
            Some(known) if known.node == entry.node => {
                self.inode(entry.node).lookups += 1;
                self.learn(entry.node, &entry.attr, entry.attr_for, true);
                self.trust(&key, &entry);
            }
            _ => {
                self.drop_name(&key);
                self.remember(dir, name, &entry);
            }
        }
    }

    // -------------------------------------------------------------------- What programs do

    fn run(&mut self, op: &Op) -> Res<Answer> {
        let answer = self.perform(op);
        self.sweep();
        answer
    }

    fn perform(&mut self, op: &Op) -> Res<Answer> {
        match op {
            Op::Stat(path) => self.again(|linux, how| {
                let node = linux.find(path, how)?;
                linux.update(node, None, BASIC)?;
                Ok(linux.seen(node))
            }),
            Op::Read(path) => {
                self.open(ONCE, path, USUAL, 0)?;
                let block = self.random.one(&[1000, 4096, 1 << 16, 1 << 20]);
                let mut data = Vec::new();
                let result = loop {
                    match self.read(ONCE, data.len() as u64, block) {
                        Ok(part) if part.is_empty() => break Ok(Answer::Data(Text(data))),
                        Ok(part) => data.extend(part),
                        Err(error) => break Err(error),
                    }
                };
                self.close(ONCE);
                result
            }
            Op::ReadLink(path) => self.again(|linux, how| {
                let node = linux.find(path, how)?;
                if linux.kind(node) != LINK {
                    return Err(EINVAL);
                }
                if linux.inode(node).target.is_none() {
                    let target = linux.ask_some(READLINK, node, Wire::default(), PAGE - 1)?;
                    linux.inode(node).target = Some(Text(target));
                }
                Ok(Answer::Data(linux.inode(node).target.clone().unwrap()))
            }),
            Op::List(path) => {
                self.perform(&Op::OpenDir(ONCE, path.clone()))?;
                let mut names = Vec::new();
                let result = loop {
                    let most = self.random.one(&[1, 5, 1000]);
                    match self.next(ONCE, most) {
                        Ok(part) if part.is_empty() => break Ok(()),
                        Ok(part) => names.extend(part),
                        Err(error) => break Err(error),
                    }
                };
                self.close(ONCE);
                names.sort();
                result.map(|()| Answer::Names(names))
            }
            Op::Attrs(path) => self.again(|linux, how| {
                let node = linux.find(path, how)?;
                linux.attrs(node)
            }),
            Op::GetAttr(path, name) => self.again(|linux, how| {
                let node = linux.find(path, how)?;
                linux.get_attr(node, name, 1 << 16)
            }),
            Op::SetAttr(path, name, value, flags) => self.again(|linux, how| {
                let node = linux.find(path, how)?;
                linux.set_attr(node, name, value, *flags)
            }),
            Op::RemoveAttr(path, name) => self.again(|linux, how| {
                let node = linux.find(path, how)?;
                linux.remove_attr(node, name)
            }),
            Op::Mkdir(path, mode) => self.make(MKDIR, path, DIR, |name| Wire::default().d(&[*mode, 0]).name(name)),
            Op::Mknod(path, mode) => self.make(MKNOD, path, mode & KIND, |name| Wire::default().d(&[*mode, 0, 0, 0]).name(name)),
            Op::Symlink(path, target) => self.make(SYMLINK, path, LINK, |name| Wire::default().name(name).name(target)),
            Op::Link(old, new) => self.again(|linux, how| {
                let node = linux.find(old, how)?;
                let kind = linux.kind(node);
                let (dir, name) = linux.parent(new, how)?;
                if linux.lookup(dir, &name, how | ABSENT)? != 0 {
                    return Err(EEXIST);
                }
                if kind == DIR {
                    return Err(EPERM);
                }
                if linux.inode(node).attr.links == 0 {
                    return Err(ENOENT);
                }
                let args = Wire::default().q(&[node]).name(&name);
                let result = linux.make_in(HARDLINK, dir, name, kind, args); // the kernel looks up the old name and starts over
                if result.is_ok()
                    && let Some(inode) = linux.inodes.get_mut(&node)
                {
                    inode.stale |= CTIME;
                }
                result
            }),
            Op::Unlink(path) => self.remove(path, false),
            Op::Rmdir(path) => self.remove(path, true),
            Op::Rename(from, to, flags) => self.rename(from, to, *flags),
            Op::Chmod(path, mode) => self.again(|linux, how| {
                let node = linux.find(path, how)?;
                let mode = linux.kind(node) | mode;
                linux.setattr(node, None, SET_MODE, Set { mode, ..Set::default() })
            }),
            Op::Chown(path, uid, gid) => self.again(|linux, how| {
                let node = linux.find(path, how)?;
                linux.chown(node, *uid, *gid)
            }),
            Op::Touch(path, time) => self.again(|linux, how| {
                let node = linux.find(path, how)?;
                let set = Set { atime: *time, mtime: *time, ..Set::default() };
                linux.setattr(node, None, SET_ATIME | SET_MTIME, set)
            }),
            Op::Truncate(path, size) => self.again(|linux, how| {
                let node = linux.find(path, how)?;
                match linux.kind(node) {
                    DIR => Err(EISDIR),
                    FILE => {
                        linux.permission(node)?;
                        linux.strip_caps(node)?;
                        linux.setattr(node, None, SET_SIZE, Set { size: *size, ..Set::default() })
                    }
                    _ => Err(EINVAL),
                }
            }),
            Op::Open(slot, path, flags, mode) => self.open(*slot, path, flags | USUAL, *mode),
            Op::Reopen(slot, other, flags) => {
                let node = self.files[other].node;
                self.permission(node)?;
                if flags & TRUNC != 0 {
                    self.strip_caps(node)?;
                }
                self.open_node(*slot, node, flags | USUAL)
            }
            Op::ReadAt(slot, offset, count) => {
                if self.files[slot].flags & 3 == WRITE_ONLY {
                    return Err(EBADF);
                }
                self.read(*slot, *offset, *count).map(|data| Answer::Data(Text(data)))
            }
            Op::WriteAt(slot, offset, data) => self.write(*slot, *offset, &data.0),
            Op::TruncateAt(slot, size) => {
                let Open { node, handle, flags, .. } = self.files[slot];
                if flags & 3 == 0 {
                    return Err(EINVAL);
                }
                self.strip_caps(node)?;
                self.setattr(node, Some(handle), SET_SIZE, Set { size: *size, ..Set::default() })
            }
            Op::StatAt(slot) => {
                let node = self.files[slot].node;
                self.update(node, None, BASIC)?;
                Ok(self.seen(node))
            }
            Op::ChmodAt(slot, mode) => {
                let node = self.files[slot].node;
                self.setattr(node, None, SET_MODE, Set { mode: FILE | mode, ..Set::default() })
            }
            Op::AppendAt(slot) => {
                self.files.get_mut(slot).unwrap().flags |= APPEND;
                Ok(Answer::Done)
            }
            Op::SetAttrAt(slot, name, value) => self.set_attr(self.files[slot].node, name, value, 0),
            Op::Allocate(slot, mode, offset, length) => self.allocate(*slot, *mode, *offset, *length),
            Op::Sync(slot) => {
                let Open { node, handle, .. } = self.files[slot];
                self.ask(FSYNC, node, Wire::default().q(&[handle]).d(&[0, 0]), 0).map(|_| Answer::Done)
            }
            Op::Close(slot) => {
                self.close(*slot);
                Ok(Answer::Done)
            }
            Op::OpenDir(slot, path) => self.again(|linux, how| {
                let node = linux.find(path, how)?;
                if linux.kind(node) != DIR {
                    return Err(ENOTDIR);
                }
                linux.permission(node)?;
                linux.opened(*slot, node, 0, 0);
                Ok(Answer::Done)
            }),
            Op::NextDir(slot, most) => self.next(*slot, *most).map(Answer::Names),
        }
    }
}

impl Inode {
    fn new(attr: Attr) -> Inode {
        Inode {
            lookups: 0,
            attr,
            until: 0,
            stale: 0,
            names: BTreeSet::new(),
            open: 0,
            dead: false,
            pages: BTreeMap::new(),
            opened: None,
            target: None,
            changes: 0,
            added: 0,
            list: List::default(),
            closed: 0,
        }
    }
}

/// What SETATTR changes.
#[derive(Default)]
struct Set {
    mode: u32,
    owner: (u32, u32),
    size: u64,
    atime: Time,
    mtime: Time,
}

// --------------------------------------------------------------------------- What programs do

/// An action that the fake Linux, a program on the Mac and the model understand alike. The number at the start is
/// the slot of the open file: below MAC_SLOTS a Linux program has opened it, above that a program on the Mac.
#[derive(Clone, Debug)]
enum Op {
    Stat(Text),
    /// Open, read to the end and close.
    Read(Text),
    ReadLink(Text),
    List(Text),
    Attrs(Text),
    GetAttr(Text, Text),
    SetAttr(Text, Text, Text, u32),
    RemoveAttr(Text, Text),
    Mkdir(Text, u32),
    Mknod(Text, u32),
    Symlink(Text, Text),
    Link(Text, Text),
    Unlink(Text),
    Rmdir(Text),
    Rename(Text, Text, u32),
    Chmod(Text, u32),
    Chown(Text, Option<u32>, Option<u32>),
    Touch(Text, Time),
    Truncate(Text, u64),
    Open(u32, Text, u32, u32),
    /// Open once more through /proc/self/fd: the file may have no name any more.
    Reopen(u32, u32, u32),
    ReadAt(u32, u64, usize),
    WriteAt(u32, u64, Text),
    TruncateAt(u32, u64),
    StatAt(u32),
    ChmodAt(u32, u32),
    /// fcntl(F_SETFL, O_APPEND)
    AppendAt(u32),
    SetAttrAt(u32, Text, Text),
    Allocate(u32, u32, u64, u64),
    Sync(u32),
    Close(u32),
    OpenDir(u32, Text),
    NextDir(u32, usize),
}

const MAC_SLOTS: u32 = 8;
const CAPS: &str = "security.capability";

impl Op {
    /// The open file without which the action is impossible.
    fn needs(&self) -> Option<u32> {
        match self {
            Op::ReadAt(slot, ..) | Op::WriteAt(slot, ..) | Op::TruncateAt(slot, _) | Op::StatAt(slot) => Some(*slot),
            Op::ChmodAt(slot, _) | Op::AppendAt(slot) | Op::SetAttrAt(slot, ..) | Op::Allocate(slot, ..) | Op::Sync(slot) => Some(*slot),
            Op::Close(slot) | Op::NextDir(slot, _) | Op::Reopen(_, slot, _) => Some(*slot),
            _ => None,
        }
    }

    fn paths(&self) -> Vec<&Text> {
        match self {
            Op::Link(a, b) | Op::Rename(a, b, _) => vec![a, b],
            Op::Stat(path) | Op::Read(path) | Op::ReadLink(path) | Op::List(path) | Op::Attrs(path) => vec![path],
            Op::GetAttr(path, _) | Op::SetAttr(path, ..) | Op::RemoveAttr(path, _) | Op::Mkdir(path, _) => vec![path],
            Op::Mknod(path, _) | Op::Symlink(path, _) | Op::Unlink(path) | Op::Rmdir(path) => vec![path],
            Op::Chmod(path, _) | Op::Chown(path, ..) | Op::Touch(path, _) | Op::Truncate(path, _) => vec![path],
            Op::Open(_, path, ..) | Op::OpenDir(_, path) => vec![path],
            _ => vec![],
        }
    }

    /// Does the action change names.
    fn renames(&self) -> bool {
        match self {
            Op::Open(_, _, flags, _) => flags & CREAT != 0,
            Op::Mkdir(..) | Op::Mknod(..) | Op::Symlink(..) | Op::Link(..) => true,
            Op::Unlink(_) | Op::Rmdir(_) | Op::Rename(..) => true,
            _ => false,
        }
    }

    /// The slot that the action will take.
    fn takes(&self) -> Option<u32> {
        match self {
            Op::Open(slot, ..) | Op::Reopen(slot, ..) | Op::OpenDir(slot, _) => Some(*slot),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Answer {
    Done,
    Count(usize),
    Data(Text),
    /// Name and type as readdir sees them.
    Names(Vec<(Text, u32)>),
    Attrs(BTreeMap<Text, Text>),
    Stat(Stat),
}

#[derive(Debug, Clone, Default, PartialEq)]
struct Stat {
    mode: u32,
    size: u64,
    links: u32,
    owner: (u32, u32),
    ino: u64,
    mtime: Time,
    ctime: Time,
}

// --------------------------------------------------------------------------------- The model

/// A file in memory. The model differs from ext4 in one thing: names that only look different are equal, as on a Mac.
#[derive(Clone, Default)]
struct Node {
    mode: u32,
    /// A file from the Mac belongs to whoever asks.
    owner: Option<(u32, u32)>,
    links: u32,
    data: Vec<u8>,
    attrs: BTreeMap<Text, Text>,
    names: BTreeMap<Text, (Text, usize)>,
    /// A program on the Mac deleted the last name.
    lost: bool,
    /// The file once had several names.
    linked: bool,
    /// A mode that cannot exist on the Mac: share.rs writes it down separately.
    stored: Option<u32>,
}

struct Model {
    nodes: Vec<Node>,
    open: HashMap<u32, (usize, u32)>,
}

/// Names that macOS considers equal are brought to one form.
fn fold(name: &Text) -> Text {
    const SAME: [&str; 6] = ["Éclair", "E\u{301}clair", "éclair", "e\u{301}clair", "ÉCLAIR", "E\u{301}CLAIR"];
    if SAME.iter().any(|same| same.as_bytes() == name.0) { SAME[0].into() } else { Text(name.0.to_ascii_lowercase()) }
}

impl Model {
    fn new() -> Model {
        Model { nodes: vec![Node { mode: DIR | 0o755, links: 1, ..Node::default() }], open: HashMap::new() }
    }

    fn kind(&self, node: usize) -> u32 {
        self.nodes[node].mode & KIND
    }

    fn child(&self, dir: usize, name: &Text) -> Option<usize> {
        self.nodes[dir].names.get(&fold(name)).map(|(_, node)| *node)
    }

    fn parent(&self, path: &Text) -> Res<(usize, Text)> {
        let mut parts = path.split();
        let last = parts.pop().ok_or(EINVAL)?;
        let mut dir = 0;
        for part in &parts {
            dir = self.child(dir, part).ok_or(ENOENT)?;
            if self.kind(dir) != DIR {
                return Err(ENOTDIR);
            }
        }
        Ok((dir, last))
    }

    /// Whether there is a symbolic link in the middle of the path.
    fn passes_link(&self, path: &Text) -> bool {
        let mut parts = path.split();
        parts.pop();
        let mut dir = Some(0);
        parts.iter().any(|part| {
            dir = dir.and_then(|dir| self.child(dir, part));
            dir.is_some_and(|node| self.kind(node) == LINK)
        })
    }

    fn find(&self, path: &Text) -> Res<usize> {
        if path.0.is_empty() {
            return Ok(0);
        }
        let (dir, name) = self.parent(path)?;
        self.child(dir, &name).ok_or(ENOENT)
    }

    /// All paths of the tree, first a folder, then its contents.
    fn all(&self) -> Vec<(Text, usize)> {
        let mut list = vec![(Text::default(), 0)];
        let mut i = 0;
        while i < list.len() {
            let (path, node) = list[i].clone();
            list.extend(self.nodes[node].names.values().map(|(name, node)| (path.join(name), *node)));
            i += 1;
        }
        list
    }

    fn add(&mut self, dir: usize, name: Text, node: Node) -> usize {
        let mode = node.mode & 0o7777;
        self.nodes.push(Node { links: 1, ..node });
        let id = self.nodes.len() - 1;
        self.chmod(id, mode, false);
        self.nodes[dir].names.insert(fold(&name), (name, id));
        id
    }

    fn make(&mut self, path: &Text, node: Node) -> Res<Answer> {
        let (dir, name) = self.parent(path)?;
        if self.child(dir, &name).is_some() {
            return Err(EEXIST);
        }
        self.add(dir, name, node);
        Ok(Answer::Done)
    }

    fn unlink(&mut self, dir: usize, name: &Text, mac: bool) {
        let (_, node) = self.nodes[dir].names.remove(&fold(name)).unwrap();
        self.nodes[node].links -= 1;
        self.nodes[node].lost = mac && self.nodes[node].links == 0;
    }

    /// The file that the action works with.
    fn subject(&self, op: &Op) -> Option<usize> {
        match op {
            Op::Stat(path) | Op::Read(path) => self.find(path).ok(),
            _ => Some(self.open.get(&op.needs()?)?.0),
        }
    }

    fn inside(&self, dir: usize, node: usize) -> bool {
        dir == node || self.nodes[dir].names.values().any(|(_, child)| self.inside(*child, node))
    }

    fn rename(&mut self, from: &Text, to: &Text, flags: u32, mac: bool) -> Res<Answer> {
        let (old_dir, old_name) = self.parent(from)?;
        let (new_dir, new_name) = self.parent(to)?;
        let node = self.child(old_dir, &old_name).ok_or(ENOENT)?;
        let target = self.child(new_dir, &new_name);
        if !mac && (old_dir, &old_name) == (new_dir, &new_name) {
            return if flags == NO_REPLACE { Err(EEXIST) } else { Ok(Answer::Done) };
        }
        let same_place = old_dir == new_dir && fold(&old_name) == fold(&new_name);
        let one_name = mac || self.kind(node) == DIR || self.nodes[node].links == 1;
        if same_place && flags != EXCHANGE && (one_name || old_name.0.eq_ignore_ascii_case(&new_name.0)) {
            self.nodes[old_dir].names.get_mut(&fold(&old_name)).unwrap().0 = new_name; // only the case has changed
            return Ok(Answer::Done);
        }
        match (flags, target) {
            (NO_REPLACE, Some(_)) => return Err(EEXIST),
            (EXCHANGE, None) => return Err(ENOENT),
            _ => {}
        }
        if self.inside(node, new_dir) {
            return Err(EINVAL);
        }
        let Some(target) = target else {
            let (_, node) = self.nodes[old_dir].names.remove(&fold(&old_name)).unwrap();
            self.nodes[new_dir].names.insert(fold(&new_name), (new_name, node));
            return Ok(Answer::Done);
        };
        if self.inside(target, old_dir) {
            return Err(if flags == EXCHANGE { EINVAL } else { ENOTEMPTY });
        }
        if node == target {
            return Ok(Answer::Done);
        }
        if flags == EXCHANGE {
            self.nodes[old_dir].names.get_mut(&fold(&old_name)).unwrap().1 = target;
            self.nodes[new_dir].names.get_mut(&fold(&new_name)).unwrap().1 = node;
            return Ok(Answer::Done);
        }
        match (self.kind(node) == DIR, self.kind(target) == DIR) {
            (true, false) => return Err(ENOTDIR),
            (false, true) => return Err(EISDIR),
            (true, true) if !self.nodes[target].names.is_empty() => return Err(ENOTEMPTY),
            _ => {}
        }
        // The name stays spelled as it was for the previous file.
        let spelled = self.nodes[new_dir].names[&fold(&new_name)].0.clone();
        self.unlink(new_dir, &new_name, mac);
        self.nodes[old_dir].names.remove(&fold(&old_name));
        self.nodes[new_dir].names.insert(fold(&new_name), (spelled, node));
        Ok(Answer::Done)
    }

    fn seen(&self, node: usize) -> Answer {
        let node = &self.nodes[node];
        let owner = node.owner.unwrap_or((0, 0));
        Answer::Stat(Stat { mode: node.mode, size: node.data.len() as u64, links: node.links, owner, ..Stat::default() })
    }

    fn attr_allowed(&self, node: usize, name: &Text, error: i32) -> Res {
        let missing = name.0.starts_with(b"user.") && ![FILE, DIR].contains(&self.kind(node));
        if missing { Err(error) } else { Ok(()) }
    }

    fn set_attr(&mut self, node: usize, name: &Text, value: &Text, flags: u32) -> Res<Answer> {
        self.attr_allowed(node, name, EPERM)?;
        match self.nodes[node].attrs.contains_key(name) {
            true if flags == 1 => return Err(EEXIST),
            false if flags == 2 => return Err(ENODATA),
            _ => {}
        }
        self.nodes[node].attrs.insert(name.clone(), value.clone());
        Ok(Answer::Done)
    }

    fn chmod(&mut self, node: usize, mode: u32, mac: bool) {
        let kind = self.kind(node);
        let node = &mut self.nodes[node];
        let on_mac = |mode: u32| mode & 0o777 | if kind == DIR { 0o100 } else { 0 };
        if !mac {
            if on_mac(mode) != mode || node.stored.is_some() {
                node.stored = Some(mode);
            }
            node.mode = kind | mode;
        } else {
            // A Mac program does not see a special mode. If it sets the ordinary one again, the special one is back.
            node.mode = kind | node.stored.filter(|&stored| on_mac(stored) == on_mac(mode)).unwrap_or(mode);
        }
    }

    /// Changes the contents of a file, and Linux takes security.capability away from it.
    fn data(&mut self, node: usize, mac: bool) -> &mut Vec<u8> {
        if !mac {
            self.nodes[node].attrs.remove(&CAPS.into());
        }
        &mut self.nodes[node].data
    }

    fn run(&mut self, op: &Op, mac: bool) -> Res<Answer> {
        let missing = Err(EBADF);
        match op {
            Op::Stat(path) => Ok(self.seen(self.find(path)?)),
            Op::Read(path) => {
                let node = self.find(path)?;
                match self.kind(node) {
                    FILE => Ok(Answer::Data(Text(self.nodes[node].data.clone()))),
                    LINK => Err(ELOOP),
                    DIR => Err(EISDIR),
                    _ => Err(ENXIO),
                }
            }
            Op::ReadLink(path) => match self.find(path)? {
                node if self.kind(node) == LINK => Ok(Answer::Data(Text(self.nodes[node].data.clone()))),
                _ => Err(EINVAL),
            },
            Op::List(path) => {
                let node = self.find(path)?;
                if self.kind(node) != DIR {
                    return Err(ENOTDIR);
                }
                let mut names = vec![(".".into(), DIR >> 12), ("..".into(), DIR >> 12)];
                names.extend(self.nodes[node].names.values().map(|(name, node)| (name.clone(), self.kind(*node) >> 12)));
                names.sort();
                Ok(Answer::Names(names))
            }
            Op::Attrs(path) => Ok(Answer::Attrs(self.nodes[self.find(path)?].attrs.clone())),
            Op::GetAttr(path, name) => {
                let node = self.find(path)?;
                self.attr_allowed(node, name, ENODATA)?;
                self.nodes[node].attrs.get(name).cloned().map(Answer::Data).ok_or(ENODATA)
            }
            Op::SetAttr(path, name, value, flags) => self.set_attr(self.find(path)?, name, value, *flags),
            Op::RemoveAttr(path, name) => {
                let node = self.find(path)?;
                self.attr_allowed(node, name, EPERM)?;
                self.nodes[node].attrs.remove(name).map(|_| Answer::Done).ok_or(ENODATA)
            }
            Op::Mkdir(path, mode) => self.make(path, Node { mode: DIR | mode, ..Node::default() }),
            Op::Mknod(path, mode) => self.make(path, Node { mode: *mode, ..Node::default() }),
            Op::Symlink(path, target) => self.make(path, Node { mode: LINK | 0o777, data: target.0.clone(), ..Node::default() }),
            Op::Link(old, new) => {
                let node = self.find(old)?;
                let (dir, name) = self.parent(new)?;
                if self.child(dir, &name).is_some() {
                    return Err(EEXIST);
                }
                if self.kind(node) == DIR {
                    return Err(EPERM);
                }
                self.nodes[node].links += 1;
                self.nodes[node].linked = true;
                self.nodes[dir].names.insert(fold(&name), (name, node));
                Ok(Answer::Done)
            }
            Op::Unlink(path) | Op::Rmdir(path) => {
                let (dir, name) = self.parent(path)?;
                let node = self.child(dir, &name).ok_or(ENOENT)?;
                match (matches!(op, Op::Rmdir(_)), self.kind(node) == DIR) {
                    (false, true) => return Err(EISDIR),
                    (true, false) => return Err(ENOTDIR),
                    (true, true) if !self.nodes[node].names.is_empty() => return Err(ENOTEMPTY),
                    _ => {}
                }
                self.unlink(dir, &name, mac);
                Ok(Answer::Done)
            }
            Op::Rename(from, to, flags) => self.rename(from, to, *flags, mac),
            Op::Chmod(path, mode) => {
                let node = self.find(path)?;
                self.chmod(node, *mode, mac);
                Ok(Answer::Done)
            }
            Op::Chown(path, uid, gid) => {
                let node = self.find(path)?;
                let is_dir = self.kind(node) == DIR;
                if !is_dir {
                    let mode = self.nodes[node].mode & 0o7777;
                    self.nodes[node].attrs.remove(&CAPS.into());
                    self.chmod(node, mode & !0o4000 & if mode & 0o2010 == 0o2010 { !0o2000 } else { !0 }, false);
                }
                let node = &mut self.nodes[node];
                let old = node.owner.unwrap_or((0, 0));
                let new = (uid.unwrap_or(old.0), gid.unwrap_or(old.1));
                if node.owner.is_some() || new != (0, 0) {
                    node.owner = Some(new);
                }
                Ok(Answer::Done)
            }
            Op::Touch(path, _) => self.find(path).map(|_| Answer::Done),
            Op::Truncate(path, size) => {
                let node = self.find(path)?;
                match self.kind(node) {
                    FILE => self.data(node, mac).resize(*size as usize, 0),
                    DIR => return Err(EISDIR),
                    _ => return Err(EINVAL),
                }
                Ok(Answer::Done)
            }
            Op::Open(slot, path, flags, mode) => {
                let (dir, name) = self.parent(path)?;
                let node = match self.child(dir, &name) {
                    Some(_) if flags & CREAT != 0 && flags & EXCL != 0 => return Err(EEXIST),
                    Some(node) => match self.kind(node) {
                        FILE => node,
                        LINK => return Err(ELOOP),
                        DIR => return Err(EISDIR),
                        _ => return Err(ENXIO),
                    },
                    None if flags & CREAT != 0 => self.add(dir, name, Node { mode: FILE | mode, ..Node::default() }),
                    None => return Err(ENOENT),
                };
                if flags & TRUNC != 0 {
                    self.data(node, mac).clear();
                }
                self.open.insert(*slot, (node, *flags));
                Ok(Answer::Done)
            }
            Op::Reopen(slot, other, flags) => {
                let node = self.open[other].0;
                if flags & TRUNC != 0 {
                    self.data(node, mac).clear();
                }
                self.open.insert(*slot, (node, *flags));
                Ok(Answer::Done)
            }
            Op::ReadAt(slot, offset, count) => {
                let (node, flags) = self.open[slot];
                if flags & 3 == WRITE_ONLY {
                    return missing;
                }
                let data = self.nodes[node].data.get(*offset as usize..).unwrap_or_default();
                Ok(Answer::Data(Text(data[..data.len().min(*count)].to_vec())))
            }
            Op::WriteAt(slot, offset, bytes) => {
                let (node, flags) = self.open[slot];
                if flags & 3 == 0 {
                    return missing;
                }
                if !bytes.0.is_empty() {
                    let data = self.data(node, mac);
                    let start = if flags & APPEND != 0 { data.len() } else { *offset as usize };
                    data.resize(data.len().max(start + bytes.0.len()), 0);
                    data[start..][..bytes.0.len()].copy_from_slice(&bytes.0);
                }
                Ok(Answer::Count(bytes.0.len()))
            }
            Op::TruncateAt(slot, size) => {
                let (node, flags) = self.open[slot];
                if flags & 3 == 0 {
                    return Err(EINVAL);
                }
                self.data(node, mac).resize(*size as usize, 0);
                Ok(Answer::Done)
            }
            Op::StatAt(slot) => Ok(self.seen(self.open[slot].0)),
            Op::ChmodAt(slot, mode) => {
                self.chmod(self.open[slot].0, *mode, mac);
                Ok(Answer::Done)
            }
            Op::AppendAt(slot) => {
                self.open.get_mut(slot).unwrap().1 |= APPEND;
                Ok(Answer::Done)
            }
            Op::SetAttrAt(slot, name, value) => self.set_attr(self.open[slot].0, name, value, 0),
            Op::Allocate(slot, mode, offset, length) => {
                let (node, flags) = self.open[slot];
                if flags & 3 == 0 {
                    return missing;
                }
                let (data, start, end) = (self.data(node, mac), *offset as usize, (offset + length) as usize);
                match mode {
                    0 => data.resize(data.len().max(end), 0),
                    1 => {}
                    3 => data.iter_mut().take(end).skip(start).for_each(|byte| *byte = 0),
                    _ => return Err(EOPNOTSUPP),
                }
                Ok(Answer::Done)
            }
            Op::Sync(_) | Op::NextDir(..) => Ok(Answer::Done),
            Op::Close(slot) => {
                self.open.remove(slot);
                Ok(Answer::Done)
            }
            Op::OpenDir(slot, path) => {
                let node = self.find(path)?;
                if self.kind(node) != DIR {
                    return Err(ENOTDIR);
                }
                self.open.insert(*slot, (node, 0));
                Ok(Answer::Done)
            }
        }
    }
}

// ------------------------------------------------------------------------ A program on the Mac

/// Ordinary macOS system calls in the same folder.
struct Mac {
    root: PathBuf,
    files: HashMap<u32, c_int>,
}

fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap()
}

fn check(result: impl Into<i64>) -> Res<usize> {
    usize::try_from(result.into()).map_err(|_| errno())
}

impl Mac {
    fn clear(&mut self) {
        take(&mut self.files).into_values().for_each(|fd| _ = unsafe { libc::close(fd) });
        wipe(&self.root);
    }

    fn path(&self, path: &Text) -> CString {
        let root = Text(self.root.as_os_str().as_bytes().to_vec());
        CString::new(if path.0.is_empty() { root } else { root.join(path) }.0).unwrap()
    }

    fn stat(st: &libc::stat) -> Answer {
        Answer::Stat(Stat {
            mode: st.st_mode.into(),
            size: st.st_size as u64,
            links: st.st_nlink.into(),
            owner: (0, 0),
            ino: st.st_ino,
            mtime: (st.st_mtime as u64, st.st_mtime_nsec as u32),
            ctime: (st.st_ctime as u64, st.st_ctime_nsec as u32),
        })
    }

    /// There is a symbolic link with this name, but macOS does not find it by its number.
    fn has_lost(&self, name: &Text) -> bool {
        let path = self.path(name);
        let mut st: libc::stat = unsafe { zeroed() };
        if unsafe { libc::lstat(path.as_ptr(), &mut st) } != 0 || u32::from(st.st_mode) & KIND != LINK {
            return false;
        }
        let number = CString::new(format!("/.vol/{}/{}", st.st_dev, st.st_ino)).unwrap();
        check(unsafe { libc::lstat(number.as_ptr(), &mut st) }) == Err(ENOENT)
    }

    /// One more name for a minute, and macOS finds it again.
    fn find_again(&self, name: &Text) {
        let (path, new) = (self.path(name), self.path(&"another näme".into()));
        let here = libc::AT_FDCWD;
        assert_eq!(unsafe { libc::linkat(here, path.as_ptr(), here, new.as_ptr(), 0) }, 0, "{name:?}");
        assert_eq!(unsafe { libc::unlink(new.as_ptr()) }, 0);
    }

    /// Attributes that Linux must see.
    fn attrs(path: &CString) -> Res<Answer> {
        let follow = libc::XATTR_NOFOLLOW;
        let mut names = vec![0u8; 1 << 16];
        let size = unsafe { libc::listxattr(path.as_ptr(), names.as_mut_ptr().cast(), names.len(), follow) };
        names.truncate(check(size as i64)?);
        let mut attrs = BTreeMap::new();
        for name in names.split(|&byte| byte == 0).filter(|name| !name.is_empty()) {
            let shown = [&b"user."[..], b"trusted.", b"security."].iter().any(|prefix| name.starts_with(prefix));
            if shown && name != b"user.containers.override_stat" {
                let (mut value, c_name) = (vec![0u8; 1 << 16], CString::new(name).unwrap());
                let to = value.as_mut_ptr().cast();
                let size = unsafe { libc::getxattr(path.as_ptr(), c_name.as_ptr(), to, value.len(), 0, follow) };
                value.truncate(check(size as i64)?);
                attrs.insert(Text(name.to_vec()), Text(value));
            }
        }
        Ok(Answer::Attrs(attrs))
    }

    fn run(&mut self, op: &Op) -> Res<Answer> {
        let done = |result: c_int| check(result).map(|_| Answer::Done);
        let file = |slot: &u32| self.files[slot];
        let _naming = op.renames().then(naming);
        let cwd = libc::AT_FDCWD;
        unsafe {
            match op {
                Op::Stat(path) => {
                    let mut st = zeroed();
                    check(libc::lstat(self.path(path).as_ptr(), &mut st))?;
                    Ok(Self::stat(&st))
                }
                Op::Read(path) => {
                    let path = PathBuf::from(OsStr::from_bytes(self.path(path).to_bytes()));
                    fs::read(path).map(|data| Answer::Data(Text(data))).map_err(|error| error.raw_os_error().unwrap())
                }
                Op::ReadLink(path) => {
                    let mut target = [0u8; 4096];
                    let size = libc::readlink(self.path(path).as_ptr(), target.as_mut_ptr().cast(), target.len());
                    Ok(Answer::Data(Text(target[..check(size as i64)?].to_vec())))
                }
                Op::List(path) => {
                    let path = PathBuf::from(OsStr::from_bytes(self.path(path).to_bytes()));
                    let list = fs::read_dir(path).map_err(|error| error.raw_os_error().unwrap())?;
                    let mut names: Vec<_> = list.map(|e| (Text(e.unwrap().file_name().as_bytes().to_vec()), 0)).collect();
                    names.sort();
                    Ok(Answer::Names(names))
                }
                Op::Attrs(path) => Self::attrs(&self.path(path)),
                Op::SetAttr(path, name, value, flags) => {
                    let (path, name) = (self.path(path), CString::new(name.0.clone()).unwrap());
                    let flags = libc::XATTR_NOFOLLOW | [0, libc::XATTR_CREATE, libc::XATTR_REPLACE][*flags as usize];
                    done(libc::setxattr(path.as_ptr(), name.as_ptr(), value.0.as_ptr().cast(), value.0.len(), 0, flags))
                }
                Op::RemoveAttr(path, name) => {
                    let (path, name) = (self.path(path), CString::new(name.0.clone()).unwrap());
                    done(libc::removexattr(path.as_ptr(), name.as_ptr(), libc::XATTR_NOFOLLOW))
                }
                Op::Mkdir(path, mode) => done(libc::mkdir(self.path(path).as_ptr(), *mode as u16)),
                Op::Symlink(path, target) => {
                    let target = CString::new(target.0.clone()).unwrap();
                    done(libc::symlink(target.as_ptr(), self.path(path).as_ptr()))
                }
                Op::Link(old, new) => done(libc::linkat(cwd, self.path(old).as_ptr(), cwd, self.path(new).as_ptr(), 0)),
                Op::Unlink(path) => done(libc::unlink(self.path(path).as_ptr())),
                Op::Rmdir(path) => done(libc::rmdir(self.path(path).as_ptr())),
                Op::Rename(from, to, flags) => {
                    let (from, to) = (self.path(from), self.path(to));
                    match flags {
                        0 => done(libc::rename(from.as_ptr(), to.as_ptr())),
                        1 => done(libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL)),
                        _ => done(libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_SWAP)),
                    }
                }
                Op::Chmod(path, mode) => done(libc::chmod(self.path(path).as_ptr(), *mode as u16)),
                Op::Touch(path, (sec, nsec)) => {
                    let time = libc::timespec { tv_sec: *sec as i64, tv_nsec: i64::from(*nsec) };
                    let times = [time, time];
                    done(libc::utimensat(cwd, self.path(path).as_ptr(), times.as_ptr(), libc::AT_SYMLINK_NOFOLLOW))
                }
                Op::Truncate(path, size) => done(libc::truncate(self.path(path).as_ptr(), *size as i64)),
                Op::Open(slot, path, flags, mode) => {
                    let mut how = libc::O_NOFOLLOW | libc::O_CLOEXEC | (flags & 3) as c_int;
                    for (linux, mac) in [(CREAT, libc::O_CREAT), (EXCL, libc::O_EXCL), (TRUNC, libc::O_TRUNC), (APPEND, libc::O_APPEND)] {
                        how |= if flags & linux != 0 { mac } else { 0 };
                    }
                    let fd = check(libc::open(self.path(path).as_ptr(), how, *mode))?;
                    self.files.insert(*slot, fd as c_int);
                    Ok(Answer::Done)
                }
                Op::ReadAt(slot, offset, count) => {
                    let mut data = vec![0u8; *count];
                    let size = libc::pread(file(slot), data.as_mut_ptr().cast(), *count, *offset as i64);
                    data.truncate(check(size as i64)?);
                    Ok(Answer::Data(Text(data)))
                }
                Op::WriteAt(slot, offset, data) => {
                    let (fd, from, size) = (file(slot), data.0.as_ptr().cast(), data.0.len());
                    let append = libc::fcntl(fd, libc::F_GETFL) & libc::O_APPEND != 0;
                    let size = if append { libc::write(fd, from, size) } else { libc::pwrite(fd, from, size, *offset as i64) };
                    check(size as i64).map(Answer::Count)
                }
                Op::TruncateAt(slot, size) => done(libc::ftruncate(file(slot), *size as i64)),
                Op::StatAt(slot) => {
                    let mut st = zeroed();
                    check(libc::fstat(file(slot), &mut st))?;
                    Ok(Self::stat(&st))
                }
                Op::ChmodAt(slot, mode) => done(libc::fchmod(file(slot), *mode as u16)),
                Op::Close(slot) => done(libc::close(self.files.remove(slot).unwrap())),
                _ => unreachable!("nobody does this on the Mac: {op:?}"),
            }
        }
    }
}

// -------------------------------------------------------------------------------------- The test

/// All tests share one page and one share.rs: a virtual machine has no more than eight folders.
static SHARE: LazyLock<(Arc<dyn Backend>, &'static Counts, PathBuf)> = LazyLock::new(|| {
    extern "C" fn clean() {
        wipe(&SHARE.2);
    }
    let root = fs::canonicalize(std::env::temp_dir()).unwrap().join(format!("geckon-share-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    super::install();
    let server = BACKEND.get().unwrap()(&root);
    let counts: &'static Counts = Box::leak(Box::new(Counts([const { AtomicU32::new(0) }; MESSAGES + 1])));

    const PLACE: u64 = 0x1_2345_6000;
    let wire = Wire::default().d(&[7, 45, 1 << 17, !0, !0, MAGIC, PLACE as u32, (PLACE >> 32) as u32]).d(&[0; 8]);
    let mut head = Wire::default().d(&[104, INIT]).q(&[2, 0]).d(&[0; 4]).args;
    let (mut args, mut status, mut answer) = (wire.args, [0u8; 16], [0u8; 64]);
    let ram = |place: u64, size: usize| (place == PLACE && size == size_of::<Counts>()).then(|| counts.0.as_ptr().cast_mut().cast::<u8>());
    let size = server.handle(&[part(&mut head), part(&mut args)], &[part(&mut status), part(&mut answer)], false, &ram);
    assert_eq!((size, &status[4..8]), (80, &[0; 4][..]), "INIT has failed");
    let word = |i: usize| u32::from_le_bytes(answer[i * 4..][..4].try_into().unwrap());
    assert_eq!(word(15), MAGIC, "the counters were not accepted");
    // The fake Linux behaves like a driver with exactly these features:
    // ATOMIC_O_TRUNC, AUTO_INVAL_DATA, DO_READDIRPLUS, READDIRPLUS_AUTO, CACHE_SYMLINKS.
    let used = [3, 12, 13, 14, 23].iter().fold(0, |flags, bit| flags | 1 << bit);
    // DONT_MASK, WRITEBACK_CACHE, NO_OPEN_SUPPORT, HANDLE_KILLPRIV, POSIX_ACL, EXPLICIT_INVAL_DATA, KILLPRIV_V2
    let unused = [6, 16, 17, 19, 20, 25, 28].iter().fold(0, |flags, bit| flags | 1 << bit);
    assert_eq!(word(3) & (used | unused), used, "features of the driver");
    unsafe { libc::atexit(clean) };
    (server, counts, root)
});

/// Deletes the folder together with the subfolders that may be neither read nor changed.
fn wipe(dir: &Path) {
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            wipe(&entry.path());
        }
    }
    let _ = fs::remove_dir_all(dir);
}

/// All tests share the counters and the messages, so they run one at a time.
pub(super) fn alone() -> MutexGuard<'static, ()> {
    static ALONE: Mutex<()> = Mutex::new(());
    ALONE.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Does FSEvents watch the folder too: this decides how far Linux trusts the names.
fn watch(yes: bool) {
    super::watch(yes.then(|| SHARE.2.to_str().unwrap()).into_iter());
}

#[derive(Clone, Debug)]
enum Step {
    Linux(Op),
    Mac(Op),
    /// A message from the Mac: after it Linux must not trust anything old.
    Message,
    /// FSEvents tells about a file: it changed or it appeared, vanished, was renamed.
    Changed(Text, bool),
    /// This many milliseconds have really passed.
    Wait(u64),
    /// This many milliseconds have passed only for Linux.
    Later(u64),
    /// Linux is short of memory.
    Squeeze,
    /// A check of the whole tree.
    Check,
}

#[derive(Clone, Copy, PartialEq)]
enum Messages {
    /// They come after every edit on the Mac.
    All,
    /// Only where the list has Step::Message.
    Listed,
    /// Handling of events is off.
    Never,
}

/// Reading a folder in parts.
struct Scan {
    dir: usize,
    found: Vec<Text>,
    /// Files that were in it all this time: each of them must be found exactly once.
    stayed: BTreeMap<Text, usize>,
    /// Names that have ever been in it.
    ever: HashSet<Text>,
}

struct Player {
    linux: Linux,
    mac: Mac,
    model: Model,
    random: Random,
    scans: HashMap<u32, Scan>,
    messages: Messages,
    /// Something has changed on the Mac, and there was no message yet.
    changed: bool,
    /// What has been done already and with which files.
    log: Vec<(Step, Vec<usize>)>,
}

type Checked<T = ()> = Result<T, String>;

const NAMES: [&str; 12] = ["a", "b", "c", "d", "e", "Makefile", "a naïve file ", "...", "dot é.", "two\nlignes à", ".caché", "Éclair"];

/// A mode that cannot exist on the Mac must look to Linux as it was set.
const MODES: [u32; 10] = [0o644, 0o600, 0o755, 0o444, 0o400, 0o000, 0o4755, 0o2755, 0o1777, 0o200];

impl Player {
    fn new(seed: u64, messages: Messages) -> Player {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let base = format!("{seed}-{}", COUNT.fetch_add(1, SeqCst));
        let root = SHARE.2.join(&base);
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
        super::arrived(true);
        Player {
            linux: Linux::new(&base, seed),
            mac: Mac { root, files: HashMap::new() },
            model: Model::new(),
            random: Random(mix(seed)),
            scans: HashMap::new(),
            messages,
            changed: false,
            log: Vec::new(),
        }
    }

    fn perform(&mut self, step: &Step) -> Checked {
        if matches!(step, Step::Linux(_) | Step::Check) && take(&mut self.changed) && self.messages == Messages::All {
            super::arrived(true);
        }
        match step {
            Step::Linux(op) => self.linux_does(op)?,
            Step::Mac(op) => self.mac_does(op)?,
            Step::Message => super::arrived(true),
            Step::Changed(path, moved) => {
                if self.messages != Messages::Never {
                    super::changed(Path::new(OsStr::from_bytes(self.mac.path(path).to_bytes())), *moved);
                }
            }
            Step::Wait(time) => {
                self.linux.flush(); // with nothing else to do, closes and FORGETs do not wait long
                thread::sleep(Duration::from_millis(*time));
            }
            Step::Later(time) => self.linux.ahead += time,
            Step::Squeeze => self.linux.squeeze(),
            Step::Check => self.check_all()?,
        }
        for scan in self.scans.values_mut() {
            let now = &self.model.nodes[scan.dir].names;
            scan.stayed.retain(|name, node| now.get(&fold(name)).is_some_and(|(same, id)| same == name && id == node));
            scan.ever.extend(now.values().map(|(name, _)| name.clone()));
        }
        Ok(())
    }

    /// Does it make sense now. While the list of actions is being shortened, some of them lose it.
    fn possible(&self, op: &Op, mac: bool) -> bool {
        let kind = |path: &Text| self.model.find(path).map_or(FILE, |node| self.model.kind(node));
        // For a program on the Mac a socket is an ordinary empty file, and a link can have any attributes there.
        let differs = match op {
            Op::Open(_, path, ..) | Op::Truncate(path, _) | Op::SetAttr(path, ..) | Op::RemoveAttr(path, _) | Op::Chmod(path, _) => {
                mac && ![FILE, DIR].contains(&kind(path))
            }
            Op::Touch(path, _) => mac && ![FILE, DIR, LINK].contains(&kind(path)),
            _ => false,
        };
        let right = |slot: u32| match (op, self.model.open.get(&slot)) {
            (Op::Close(_), open) => open.is_some(),
            (_, Some(&(node, _))) => (self.model.kind(node) == DIR) == matches!(op, Op::NextDir(..)),
            _ => false,
        };
        // No one on the Mac can enter such a directory, geckon included. The mode was picked before it was created.
        let shut = matches!(op, Op::Chmod(path, mode) if mac && mode & 0o100 == 0 && kind(path) == DIR);
        // macOS follows a link in the middle of a path, the model does not follow links.
        let led = mac && op.paths().into_iter().any(|path| self.model.passes_link(path));
        !differs
            && !shut
            && !led
            && !matches!(op, Op::Rmdir(path) if path.0.is_empty())
            && op.needs().is_none_or(right)
            && op.takes().is_none_or(|slot| !self.model.open.contains_key(&slot))
    }

    /// Carries out one action. If it fails, tells what happened to the same files before.
    fn play(&mut self, step: &Step) -> Checked {
        let mut nodes = self.touched(step);
        let result = self.perform(step);
        nodes.extend(self.touched(step));
        let result = result.map_err(|error| error + &self.story(&nodes));
        self.log.push((step.clone(), nodes));
        result
    }

    fn story(&self, nodes: &[usize]) -> String {
        let same = |(_, others): &&(Step, Vec<usize>)| others.iter().any(|node| nodes.contains(node));
        let last: Vec<_> = self.log.iter().rev().filter(same).take(30).collect();
        last.iter().rev().map(|(step, _)| format!("\n    | {step:?}")).collect()
    }

    fn touched(&self, step: &Step) -> Vec<usize> {
        let (Step::Linux(op) | Step::Mac(op)) = step else { return Vec::new() };
        let slot = op.needs().or(op.takes()).and_then(|slot| self.model.open.get(&slot));
        op.paths().into_iter().filter_map(|path| self.model.find(path).ok()).chain(slot.map(|(node, _)| *node)).collect()
    }

    /// The last name of the file was deleted on the Mac, and it cannot be opened again. If Linux read it from memory or
    /// asks for more rights than the open descriptors have, there is nowhere left to take it from.
    fn is_lost(&self, op: &Op) -> bool {
        let Some(slot) = op.needs() else { return false };
        let (Some((node, _)), Some(open)) = (self.model.open.get(&slot), self.linux.files.get(&slot)) else { return false };
        let need = if let Op::Reopen(_, _, flags) = op { flags & 3 } else { 0 };
        let fits = |other: &Open| other.node == open.node && other.handle != NO_HANDLE && [READ_WRITE, need].contains(&(other.flags & 3));
        let itself = open.handle != NO_HANDLE && op.takes().is_none();
        self.model.nodes[*node].lost && !itself && !self.linux.files.values().any(fits)
    }

    /// When there were several names and none is left, and their folders are deleted, macOS gives and changes
    /// the contents through an open descriptor, but not the mode and not the attributes.
    fn is_half_gone(&self, op: &Op) -> bool {
        let half_gone = |node: usize| self.model.nodes[node].linked && self.model.nodes[node].links == 0;
        op.takes().is_none() && self.model.subject(op).is_some_and(half_gone)
    }

    fn linux_does(&mut self, op: &Op) -> Checked {
        let lost = self.is_lost(op);
        if !self.possible(op, false) || lost && op.takes().is_some() {
            return Ok(());
        }
        if let Op::NextDir(slot, most) = op {
            return self.scan(*slot, *most);
        }
        let half_gone = self.is_half_gone(op);
        let mut got = self.linux.run(op);
        if half_gone && got == Err(ENOENT) {
            return Ok(());
        }
        let want = self.model.run(op, false);
        // A directory into itself under a name in use: refused anyway, and how depends on whether Linux knows that name.
        if matches!(op, Op::Rename(_, _, NO_REPLACE)) && (&got, &want) == (&Err(EINVAL), &Err(EEXIST)) {
            return Ok(());
        }
        if half_gone && let (Ok(Answer::Stat(got)), Ok(Answer::Stat(want))) = (&mut got, &want) {
            (got.mode, got.owner) = (want.mode, want.owner);
        }
        if lost {
            return Ok(());
        }
        // A bug in macOS: if one name of a symbolic link was replaced and another deleted, its number leads nowhere
        // until the link gets one more name. All Linux can do here is ask again, and that does not help.
        if got == Err(ESTALE)
            && let Some(name) = op.paths().into_iter().find(|name| self.mac.has_lost(name))
        {
            self.mac.find_again(name);
            super::arrived(true);
            got = self.linux.run(op);
        }
        match op {
            Op::OpenDir(slot, _) if want.is_ok() => {
                let dir = self.model.open[slot].0;
                let stayed: BTreeMap<_, _> = self.model.nodes[dir].names.values().cloned().collect();
                let ever = stayed.keys().cloned().chain([".".into(), "..".into()]).collect();
                self.scans.insert(*slot, Scan { dir, found: Vec::new(), stayed, ever });
            }
            Op::Close(slot) => _ = self.scans.remove(slot),
            _ => {}
        }
        // While Linux remembers a second name of the file here, already deleted on the Mac, renaming the file to itself
        // without replacing is up to macOS, and it answers with success, not EEXIST. Nothing would change there anyway.
        let in_place = matches!(op, Op::Rename(from, to, NO_REPLACE) if from == to);
        if !Self::same(&got, &want) && !(in_place && got == Ok(Answer::Done)) {
            return Err(format!("{op:?}: Linux got {got:?}, but must get {want:?}"));
        }
        // The model has nowhere to take the number and the time from, only the disk knows them.
        if let (Op::Stat(_), Ok(Answer::Stat(got))) = (op, &got) {
            let disk = self.mac.run(op);
            if !matches!(&disk, Ok(Answer::Stat(disk)) if (got.ino, got.mtime) == (disk.ino, disk.mtime)) {
                return Err(format!("{op:?}: Linux sees {got:?}, but the disk has {disk:?}"));
            }
        }
        Ok(())
    }

    fn same(got: &Res<Answer>, want: &Res<Answer>) -> bool {
        match (got, want) {
            (Ok(Answer::Stat(got)), Ok(Answer::Stat(want))) => {
                // A Mac calculates the size and links of a folder differently, and nobody makes links to sockets there.
                let (dir, links) = (want.mode & KIND == DIR, [FILE, LINK].contains(&(want.mode & KIND)));
                (got.mode, got.owner) == (want.mode, want.owner) && (dir || got.size == want.size && (!links || got.links == want.links))
            }
            _ => got == want,
        }
    }

    fn mac_does(&mut self, op: &Op) -> Checked {
        super::settle_debts(); // the Mac learns about an answer to Linux only when something leaves the virtual machine
        if !self.possible(op, true) {
            return Ok(());
        }
        let got = self.mac.run(op);
        if matches!(got, Err(EACCES | EPERM)) || got == Err(ENOENT) && self.is_half_gone(op) {
            return Ok(()); // a program on the Mac is not root
        }
        self.changed = true;
        let want = self.model.run(op, true);
        let same = match (&got, &want) {
            (Ok(Answer::Stat(got)), Ok(Answer::Stat(want))) => (got.size, got.links) == (want.size, want.links),
            (Ok(got), Ok(want)) => got == want,
            (got, want) => got.is_err() && want.is_err(),
        };
        if same { Ok(()) } else { Err(format!("{op:?}: the Mac got {got:?}, but must get {want:?}")) }
    }

    fn scan(&mut self, slot: u32, most: usize) -> Checked {
        let got = self.linux.run(&Op::NextDir(slot, most));
        let scan = self.scans.get_mut(&slot).unwrap();
        if self.model.nodes[scan.dir].links == 0 {
            return Ok(()); // the folder is deleted, there is nothing more to read
        }
        let Ok(Answer::Names(names)) = got else { return Err(format!("list of a folder: {got:?}")) };
        let done = names.is_empty();
        for (name, _) in names {
            let dots = [&b"."[..], b".."].contains(&&name.0[..]);
            if (dots || scan.stayed.contains_key(&name)) && scan.found.contains(&name) {
                return Err(format!("in the list of a folder {name:?} is repeated"));
            }
            if !scan.ever.contains(&name) {
                return Err(format!("in the list of a folder {name:?}, but it was never there"));
            }
            scan.found.push(name);
        }
        if done {
            let found: HashSet<_> = scan.found.iter().collect();
            let missing = scan.stayed.keys().chain([&".".into(), &"..".into()]).find(|name| !found.contains(name)).cloned();
            if let Some(name) = missing {
                return Err(format!("in the list of a folder no {name:?}, and names found: {}", found.len()));
            }
            self.linux_does(&Op::Close(slot))?;
        }
        Ok(())
    }

    /// Checks the whole tree: what Linux sees and what lies on the disk.
    fn check_all(&mut self) -> Checked {
        for (path, node) in self.model.all() {
            self.check_one(&path, node).map_err(|error| error + &self.story(&[node]))?;
        }
        Ok(())
    }

    fn check_one(&mut self, path: &Text, node: usize) -> Checked {
        self.linux_does(&Op::Stat(path.clone()))?;
        match self.model.kind(node) {
            FILE => self.linux_does(&Op::Read(path.clone()))?,
            DIR => self.linux_does(&Op::List(path.clone()))?,
            LINK => self.linux_does(&Op::ReadLink(path.clone()))?,
            _ => {}
        }
        self.linux_does(&Op::Attrs(path.clone()))?;
        self.check_disk(path, node)
    }

    fn check_disk(&mut self, path: &Text, node: usize) -> Checked {
        super::settle_debts();
        let want = &self.model.nodes[node];
        let kind = want.mode & KIND;
        let mode = match kind {
            DIR => want.mode & 0o777 | DIR | 0o100, // otherwise macOS will not let share.rs in either
            LINK => LINK,
            _ => want.mode & 0o777 | FILE, // an empty file stands for a socket or a device
        };
        let got = self.mac.run(&Op::Stat(path.clone()));
        let Ok(Answer::Stat(got)) = got else { return Err(format!("on the Mac no {path:?}: {got:?}")) };
        let same = got.mode & if kind == LINK { KIND } else { KIND | 0o777 } == mode
            && (kind == DIR || (got.size, got.links) == (want.data.len() as u64, want.links));
        if !same {
            return Err(format!("on the Mac {path:?}: {got:?}, but must be {:?}", self.model.seen(node)));
        }
        let data = || Answer::Data(Text(want.data.clone()));
        let mut checks = match kind {
            LINK => vec![(Op::ReadLink(path.clone()), data())],
            _ if mode & 0o400 == 0 => return Ok(()),
            DIR => {
                let mut names: Vec<_> = want.names.values().map(|(name, _)| (name.clone(), 0)).collect();
                names.sort();
                vec![(Op::List(path.clone()), Answer::Names(names))]
            }
            _ => vec![(Op::Read(path.clone()), data())],
        };
        checks.push((Op::Attrs(path.clone()), Answer::Attrs(want.attrs.clone())));
        for (op, want) in checks {
            let got = self.mac.run(&op);
            if got.as_ref() != Ok(&want) {
                return Err(format!("on the Mac {op:?}: {got:?}, but must be {want:?}"));
            }
        }
        Ok(())
    }

    /// The programs have finished, and the container has cleaned up after itself.
    fn finish(&mut self) -> Checked {
        self.play(&Step::Check)?;
        for slot in self.model.open.keys().copied().collect::<Vec<_>>() {
            let close = Op::Close(slot);
            self.play(&if slot < MAC_SLOTS { Step::Linux(close) } else { Step::Mac(close) })?;
        }
        for (path, node) in self.model.all().into_iter().skip(1).rev() {
            let op = if self.model.kind(node) == DIR { Op::Rmdir(path) } else { Op::Unlink(path) };
            self.play(&Step::Linux(op))?;
        }
        nothing_known(&self.mac.root, self.linux.forget_all())
    }
}

impl Linux {
    /// Forgets everything. Returns the numbers that share.rs must not know after that.
    fn forget_all(&mut self) -> HashSet<u64> {
        self.files.keys().copied().collect::<Vec<_>>().into_iter().for_each(|slot| self.close(slot));
        self.drop_names_in(ROOT);
        self.sweep();
        self.flush();
        take(&mut self.forgetting).into_iter().for_each(|thread| thread.join().unwrap());
        assert_eq!(self.inodes.len(), 1, "the fake Linux has not forgotten everything");
        take(&mut self.known)
    }
}

/// The work is finished: neither files nor numbers nor descriptors are left.
fn nothing_left(root: &Path, known: HashSet<u64>) -> Checked {
    nothing_known(root, known)?;
    nothing_open(root)
}

fn nothing_known(root: &Path, known: HashSet<u64>) -> Checked {
    super::settle_debts();
    let left: Vec<_> = fs::read_dir(root).unwrap().map(|entry| entry.unwrap().file_name()).collect();
    if !left.is_empty() {
        return Err(format!("the disk still has {left:?}"));
    }
    for node in known {
        let answer = Linux::new("", 0).ask(GETATTR, node, Wire::default().d(&[0, 0]).q(&[0]), 104);
        if answer != Err(ESTALE) {
            return Err(format!("Linux has forgotten file {node}, but share.rs remembers: {answer:?}"));
        }
    }
    Ok(())
}

/// Descriptors that nobody waits for are closed by other threads, so they are given time.
fn nothing_open(root: &Path) -> Checked {
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        // macOS calls a deleted file by its previous name too.
        let numbers = fs::read_dir("/dev/fd").unwrap().filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok());
        let held = numbers.collect::<Vec<c_int>>().into_iter().filter_map(|fd| {
            let mut path = [0u8; 1024];
            let found = unsafe { libc::fcntl(fd, libc::F_GETPATH, path.as_mut_ptr()) } == 0;
            let path = Path::new(OsStr::from_bytes(path.split(|&byte| byte == 0).next()?));
            (found && path.starts_with(root)).then(|| path.to_owned())
        });
        let held: Vec<_> = held.collect();
        if held.is_empty() {
            return Ok(());
        }
        if Instant::now() > until {
            return Err(format!("still open {held:?}"));
        }
        thread::sleep(Duration::from_millis(2));
    }
}

// ------------------------------------------------------------------------------------ Random work

/// What to choose the next action from.
struct Choice<'a> {
    random: &'a mut Random,
    mac: bool,
    dirs: Vec<Text>,
    files: Vec<Text>,
    /// All paths except the folder itself.
    all: Vec<Text>,
}

impl Choice<'_> {
    /// A name that most likely does not exist yet.
    fn fresh(&mut self) -> Text {
        let near: Vec<Text> = self.dirs.iter().filter(|dir| dir.split().len() < 4).cloned().collect();
        self.random.one(&near).join(&self.random.one(&NAMES).into())
    }

    fn any(&mut self) -> Text {
        if self.all.is_empty() || self.random.chance(12) { self.fresh() } else { self.random.one(&self.all) }
    }

    fn file(&mut self) -> Text {
        if self.files.is_empty() || self.random.chance(5) { self.any() } else { self.random.one(&self.files) }
    }

    fn data(&mut self) -> Text {
        let huge = self.random.below(400) == 0;
        let size = if huge { 1_300_000 } else { self.random.one(&[0, 1, 10, 10, 100, 1000, 4096, 5000, 20_000]) };
        self.random.text(size)
    }

    fn place(&mut self) -> u64 {
        let around = self.random.one(&[0, 0, 5, 100, 4096, 8192, 20_000]);
        (around + self.random.below(100)) as u64 & if self.random.chance(50) { !0 } else { !0xfff }
    }

    fn time(&mut self) -> Time {
        (1_600_000_000 + self.random.below(100_000_000) as u64, self.random.below(1_000_000_000) as u32)
    }

    fn mode(&mut self, path: &Text) -> u32 {
        let mode = self.random.one(&MODES);
        let dir = self.dirs.contains(path);
        if self.mac { mode & 0o777 | if dir { 0o100 } else { 0 } } else { mode }
    }
}

impl Player {
    /// Makes up what happens next.
    fn invent(&mut self) -> Vec<Step> {
        match self.random.below(1000) {
            0..700 => self.action(false).into_iter().map(Step::Linux).collect(),
            700..910 => {
                let mut steps = Vec::new();
                for _ in 0..=self.random.below(3) {
                    steps.extend(self.action(true).into_iter().map(Step::Mac));
                }
                if self.random.chance(30)
                    && let Some(Step::Mac(Op::Rename(path, ..) | Op::Unlink(path) | Op::Chmod(path, _))) = steps.last()
                {
                    steps.push(Step::Changed(path.clone(), self.random.chance(70)));
                }
                steps
            }
            910..940 => vec![Step::Squeeze],
            940..960 => vec![Step::Later(self.random.one(&[1_010, 60_010, 3_600_010]))],
            960..965 => vec![Step::Wait(self.random.one(&[5, 25]))],
            _ => vec![Step::Check],
        }
    }

    fn action(&mut self, mac: bool) -> Vec<Op> {
        let paths = self.model.all();
        let of = |kind: u32| {
            let same = paths.iter().filter(|(_, node)| self.model.kind(*node) == kind);
            same.map(|(path, _)| path.clone()).collect::<Vec<_>>()
        };
        let (dirs, files, links) = (of(DIR), of(FILE), of(LINK));
        let all: Vec<Text> = paths.iter().skip(1).map(|(path, _)| path.clone()).collect();
        let slots = if mac { MAC_SLOTS..2 * MAC_SLOTS } else { 0..MAC_SLOTS };
        let free = slots.clone().find(|slot| !self.model.open.contains_key(slot));
        let open = |dir: bool| {
            let is = |slot: &u32| self.model.open.get(slot).is_some_and(|(node, _)| (self.model.kind(*node) == DIR) == dir);
            slots.clone().filter(is).collect::<Vec<u32>>()
        };
        let (opened, scans) = (open(false), open(true));
        let mut choice = Choice { random: &mut self.random, mac, dirs, files, all };
        let c = &mut choice;
        if c.all.len() > 40 && c.random.chance(50) {
            let path = c.random.one(&c.all);
            return vec![Op::Unlink(path.clone()), Op::Rmdir(path)];
        }

        let slot = free.unwrap_or(ONCE);
        match c.random.below(if mac { 60 } else { 100 }) {
            // Both sides do this.
            0..10 if free.is_some() => {
                let path = if c.random.chance(50) { c.fresh() } else { c.file() };
                let flags = c.random.one(&[CREAT | EXCL, CREAT | TRUNC, CREAT, CREAT | APPEND, 0, APPEND, TRUNC]);
                let mode = c.random.one(&[0o644, 0o644, 0o600, 0o755, 0o444, if mac { 0o644 } else { 0o4755 }]);
                let mut ops = vec![Op::Open(slot, path, flags | c.random.one(&[WRITE_ONLY, READ_WRITE]), mode)];
                for _ in 0..c.random.below(3) {
                    ops.push(Op::WriteAt(slot, c.place(), c.data()));
                }
                if c.random.chance(70) {
                    ops.push(Op::Close(slot));
                }
                ops
            }
            10..14 if free.is_some() => {
                // Write next to it and rename: this is how editors save.
                let (path, new) = (c.file(), c.fresh());
                let open = Op::Open(slot, new.clone(), CREAT | EXCL | WRITE_ONLY, 0o644);
                vec![open, Op::WriteAt(slot, 0, c.data()), Op::Close(slot), Op::Rename(new, path, 0)]
            }
            14..22 if !opened.is_empty() => {
                let slot = c.random.one(&opened);
                vec![match c.random.below(10) {
                    0..3 => Op::WriteAt(slot, c.place(), c.data()),
                    3..6 => Op::ReadAt(slot, c.place(), c.random.one(&[1, 100, 5000, 100_000])),
                    6 => Op::TruncateAt(slot, c.place()),
                    7 => Op::StatAt(slot),
                    8 => Op::ChmodAt(slot, c.random.one(&[0o644, 0o600, 0o755])),
                    _ => Op::Close(slot),
                }]
            }
            22..28 => vec![Op::Mkdir(c.fresh(), c.random.one(&[0o755, 0o755, 0o700, 0o775]))],
            28..32 => vec![Op::Rmdir(if c.random.chance(80) { c.random.one(&c.dirs) } else { c.any() })],
            32..36 => vec![Op::Unlink(c.any())],
            36..44 => {
                let to = if c.random.chance(60) { c.fresh() } else { c.any() };
                vec![Op::Rename(c.any(), to, c.random.one(&[0, 0, 0, NO_REPLACE, EXCHANGE]))]
            }
            44..47 => vec![Op::Link(c.any(), c.fresh())],
            47..49 => vec![Op::Symlink(c.fresh(), c.random.one(&["a", "../b/c", "/nowhere"]).into())],
            49..51 => {
                let path = c.any();
                if links.contains(&path) { vec![] } else { vec![Op::Chmod(path.clone(), c.mode(&path))] }
            }
            51..53 => vec![Op::Touch(c.any(), c.time())],
            53..55 => {
                let path = c.file();
                if links.contains(&path) { vec![] } else { vec![Op::Truncate(path, c.place())] }
            }
            55..58 => {
                let name = c.random.one(&["user.a", "user.b", "trusted.a"]);
                vec![Op::SetAttr(c.any(), name.into(), c.random.text(30), c.random.one(&[0, 0, 1, 2]))]
            }
            58..60 => vec![Op::RemoveAttr(c.any(), c.random.one(&["user.a", "user.b", "trusted.a"]).into())],

            // And only Linux does this.
            60..70 => vec![Op::Stat(c.any())],
            70..79 => vec![Op::Read(c.file())],
            79..83 => vec![Op::List(if c.random.chance(90) { c.random.one(&c.dirs) } else { c.any() })],
            83 if !links.is_empty() => vec![Op::ReadLink(c.random.one(&links))],
            84 => vec![Op::Attrs(c.any())],
            85 => vec![Op::GetAttr(c.any(), c.random.one(&["user.a", "user.none", CAPS]).into())],
            86 => vec![Op::Mknod(c.fresh(), c.random.one(&[FIFO, SOCKET, FILE]) | 0o644)],
            87..89 => {
                let owner = c.random.one(&[None, Some(0), Some(1000), Some(70)]);
                vec![Op::Chown(c.any(), owner, c.random.one(&[None, Some(0), Some(1000)]))]
            }
            89 if !c.files.is_empty() => {
                let caps = Text([&[1, 0, 0, 2][..], &[0; 16]].concat());
                vec![Op::SetAttr(c.random.one(&c.files), CAPS.into(), caps, 0)]
            }
            90..92 if free.is_some() => vec![Op::Open(slot, c.file(), 0, 0)],
            92 if free.is_some() && !opened.is_empty() => {
                vec![Op::Reopen(slot, c.random.one(&opened), c.random.one(&[0, WRITE_ONLY, READ_WRITE | APPEND, WRITE_ONLY | TRUNC]))]
            }
            93 if !opened.is_empty() => vec![Op::Sync(c.random.one(&opened))],
            94 if !opened.is_empty() => {
                let length = c.random.one(&[1, 100, 4096, 10_000]);
                vec![Op::Allocate(c.random.one(&opened), c.random.one(&[0, 1, 3]), c.place(), length)]
            }
            95 if !opened.is_empty() => {
                let slot = c.random.one(&opened);
                vec![if c.random.chance(30) { Op::AppendAt(slot) } else { Op::SetAttrAt(slot, "user.a".into(), c.random.text(5)) }]
            }
            96 if free.is_some() => vec![Op::OpenDir(slot, c.random.one(&c.dirs))],
            97..100 if !scans.is_empty() => {
                vec![Op::NextDir(c.random.one(&scans), c.random.one(&[1, 2, 5, 100])); c.random.below(3) + 1]
            }
            _ => vec![],
        }
    }

    /// The same for one large folder: rm -rf, ls and a build work in it at the same time.
    fn invent_big(&mut self) -> Vec<Step> {
        if self.model.nodes.len() == 1 {
            let create = |i: usize| Step::Mac(Op::Open(MAC_SLOTS, big_name(i * 2), CREAT | EXCL | WRITE_ONLY, 0o644));
            return (0..1500).flat_map(|i| [create(i), Step::Mac(Op::Close(MAC_SLOTS))]).collect();
        }
        let scans: Vec<u32> = (0..MAC_SLOTS).filter(|slot| self.scans.contains_key(slot)).collect();
        let free = (0..4).find(|slot| !self.model.open.contains_key(slot));
        let random = &mut self.random;
        let name = big_name(random.below(3000));
        match random.below(100) {
            0..45 if !scans.is_empty() => {
                vec![Step::Linux(Op::NextDir(random.one(&scans), random.one(&[1, 20, 200, 700])))]
            }
            45..60 if !scans.is_empty() => {
                // rm deletes what it has managed to read.
                let found = &self.scans[&random.one(&scans)].found;
                let some = found.iter().filter(|name| name.0[0] != b'.').skip(random.below(found.len().max(1)));
                some.take(random.one(&[1, 100, 700])).map(|name| Step::Linux(Op::Unlink(name.clone()))).collect()
            }
            60..70 if free.is_some() => vec![Step::Linux(Op::OpenDir(free.unwrap(), Text::default()))],
            70..80 => vec![Step::Linux(Op::Open(MAC_SLOTS - 1, name, CREAT | WRITE_ONLY, 0o644)), Step::Linux(Op::Close(MAC_SLOTS - 1))],
            80..85 => vec![Step::Mac(Op::Unlink(name))],
            85..90 => vec![Step::Mac(Op::Rename(name, big_name(random.below(3000)), 0))],
            90..95 => vec![Step::Squeeze],
            95..97 => vec![Step::Later(1_010)],
            _ => vec![Step::Linux(Op::Stat(name))],
        }
    }
}

/// Names of different length, so that answers and lists break off in different places.
fn big_name(i: usize) -> Text {
    Text(format!("{i}{}", "-".repeat(mix(i as u64) as usize % 60)).into())
}

type Game = fn(&mut Player) -> Vec<Step>;

/// Random work from both sides. Returns how many actions and requests to share.rs there were.
fn play(game: Game, seed: u64, count: usize, messages: Messages) -> Result<(usize, u64), (Vec<Step>, String)> {
    let mut player = Player::new(seed, messages);
    let mut done = Vec::new();
    let result = guarded(&mut player, |player| {
        while done.len() < count {
            for step in game(player) {
                done.push(step.clone());
                player.play(&step)?;
            }
        }
        player.finish()?;
        nothing_open(&player.mac.root)
    });
    result.map(|()| (done.len(), player.linux.unique / 2)).map_err(|error| (done, error))
}

/// Plays a finished list of actions in a new place.
fn replay(steps: &[Step], messages: Messages, leaks: bool) -> Checked {
    guarded(&mut Player::new(0, messages), |player| {
        steps.iter().try_for_each(|step| player.play(step))?;
        player.finish()?;
        if leaks { nothing_open(&player.mac.root) } else { Ok(()) }
    })
}

/// A panic is an error too, and after any error we have to clean up.
fn guarded<T>(player: &mut Player, work: impl FnOnce(&mut Player) -> Checked<T>) -> Checked<T> {
    let result = panic::catch_unwind(AssertUnwindSafe(|| work(player)));
    player.mac.clear();
    result.unwrap_or_else(|panic| {
        let text = panic.downcast_ref::<String>().cloned();
        Err(text.or(panic.downcast_ref::<&str>().map(|text| text.to_string())).unwrap_or_default())
    })
}

/// Removes from the list everything without which the error is still there.
fn shorten(mut steps: Vec<Step>, mut error: String) -> (Vec<Step>, String) {
    // Another error on the way does not count, it will be found in its own time.
    let kind = |error: &str| error.split(['(', '"', ':']).next().unwrap_or_default().to_owned();
    let same = kind(&error);
    let hook = panic::take_hook();
    panic::set_hook(Box::new(|_| {}));
    let patience = std::env::var("SHORTEN").ok().and_then(|text| text.parse().ok()).unwrap_or(20);
    let until = Instant::now() + Duration::from_secs(patience);
    let mut size = steps.len();
    while size > 0 && Instant::now() < until {
        let mut start = 0;
        while start < steps.len() && Instant::now() < until {
            let mut fewer = steps.clone();
            fewer.drain(start..(start + size).min(steps.len()));
            match replay(&fewer, Messages::All, same.starts_with("still")) {
                Err(reason) if kind(&reason) == same => (steps, error) = (fewer, reason),
                _ => start += size,
            }
        }
        size /= 2;
    }
    panic::set_hook(hook);
    (steps, error)
}

fn must_agree(name: &str, game: Game, seed: u64, count: usize) -> Checked {
    watch(seed.is_multiple_of(2));
    let begin = Instant::now();
    match play(game, seed, count, Messages::All) {
        Ok((steps, requests)) => {
            let time = begin.elapsed().as_secs_f64();
            println!("{name}, seed {seed}: {steps} actions, {requests} requests, {:.0} per second", steps as f64 / time);
            Ok(())
        }
        Err((steps, error)) => {
            println!("{name}, seed {seed}, action {}: {error}\nmaking it shorter...", steps.len());
            let (steps, reason) = shorten(steps, error.clone());
            let steps: Vec<String> = steps.iter().map(|step| format!("    {step:?}")).collect();
            Err(format!("{name}, seed {seed}: {error}\nin short: {reason}\n{}", steps.join("\n")))
        }
    }
}

#[test]
fn folders() {
    let _alone = alone();
    for seed in 1..=2 {
        must_agree("folder", Player::invent, seed, 1000).unwrap();
    }
}

#[test]
fn big_folder() {
    let _alone = alone();
    must_agree("big folder", Player::invent_big, 1, 3500).unwrap();
}

/// The same without handling the events must break: otherwise the test tests nothing.
#[test]
fn old_answers_are_noticed() {
    let _alone = alone();
    watch(false);
    for seed in 1..=3 {
        let result = play(Player::invent, seed, 2000, Messages::Never);
        let (_, error) = result.expect_err("stale answers went unnoticed");
        let old = ["Linux got", "Linux sees", "in the list of a folder"].iter().any(|text| error.contains(text));
        assert!(old, "seed {seed}: something else broke: {error}");
    }
}

/// Several containers work at once, each in its own folder.
#[test]
fn together() {
    let _alone = alone();
    watch(true);
    thread::scope(|scope| {
        let run = |seed| move || play(Player::invent, seed, 500, Messages::All).map_err(|(_, error)| error);
        let threads: Vec<_> = (11..15).map(|seed| (seed, scope.spawn(run(seed)))).collect();
        for (seed, thread) in threads {
            thread.join().unwrap().unwrap_or_else(|error| panic!("seed {seed}: {error}"));
        }
    });
}

#[test]
#[ignore = "takes a long time"]
fn soak() {
    let _alone = alone();
    let number = |name: &str, usual| std::env::var(name).ok().and_then(|text| text.parse().ok()).unwrap_or(usual);
    let (until, mut seed) = (Instant::now() + Duration::from_secs(number("SOAK", 60)), number("SEED", 100));
    let keep_going = std::env::var("ALL").is_ok();
    while Instant::now() < until {
        for (name, game) in [("folder", Player::invent as Game), ("big folder", Player::invent_big)] {
            match must_agree(name, game, seed, 3000) {
                Err(error) if keep_going => println!("{error}"),
                result => result.unwrap(),
            }
        }
        match meet(seed, Duration::from_secs(3), true) {
            Ok(rounds) => println!("work at the same time, seed {seed}: {rounds} rounds"),
            Err(error) if keep_going => println!("{error}"),
            Err(error) => panic!("{error}"),
        }
        seed += 1;
    }
}

// ------------------------------------------------------------------------------------- Names

/// Actions of a Linux program or of a program on the Mac in a row.
fn linux(ops: impl IntoIterator<Item = Op>) -> Vec<Step> {
    ops.into_iter().map(Step::Linux).collect()
}

fn mac(ops: impl IntoIterator<Item = Op>) -> Vec<Step> {
    ops.into_iter().map(Step::Mac).collect()
}

/// Append to a file, and if there is none, create it.
fn write(slot: u32, path: &str, text: &str) -> [Op; 3] {
    let open = Op::Open(slot, path.into(), CREAT | APPEND | WRITE_ONLY, 0o644);
    [open, Op::WriteAt(slot, 0, text.into()), Op::Close(slot)]
}

fn agree(name: &str, steps: &[Vec<Step>]) {
    replay(&steps.concat(), Messages::Listed, false).unwrap_or_else(|error| panic!("{name}: {error}"));
}

#[test]
fn names() {
    let _alone = alone();
    watch(false);
    let long = ["x".repeat(255), "é".repeat(255)]; // macOS counts characters, not bytes
    let usual = ["Éclair", "E\u{301}clair", "dot é.", " ", "espace é ", "....", "a:b", "a\\b", "two\nlignes à", "\u{1}", "😀", "-rf", "*"];
    for name in usual.into_iter().chain(long.iter().map(|name| &name[..])) {
        let check = || vec![Step::Message, Step::Check];
        agree(
            name,
            &[
                linux(write(0, name, "Linux")),
                check(),
                linux([Op::Unlink(name.into())]),
                check(),
                mac(write(8, name, "Mac")),
                check(),
                mac([Op::Unlink(name.into())]),
                check(),
                linux([Op::Mkdir(name.into(), 0o755), Op::Mkdir(Text::from(name).join(&"inside".into()), 0o755)]),
                check(),
                linux([Op::Symlink("link".into(), name.into())]),
                check(),
            ],
        );
    }

    // For macOS this is one and the same name. The second finds the same file, and the first stays written.
    for (one, two) in [("Éclair", "E\u{301}clair"), ("éclair", "ÉCLAIR"), ("readme", "README")] {
        agree(
            one,
            &[
                linux(write(0, one, "one")),
                linux([Op::Stat(two.into())]),
                linux(write(0, two, "two")),
                linux([Op::Read(one.into()), Op::Open(0, two.into(), CREAT | EXCL | WRITE_ONLY, 0o644), Op::Mkdir(two.into(), 0o755)]),
                vec![Step::Check],
                linux([Op::Unlink(two.into()), Op::Stat(one.into()), Op::Stat(two.into())]),
                linux(write(0, two, "three")),
                linux([Op::Stat(one.into())]),
                vec![Step::Check],
            ],
        );
    }

    let mut player = Player::new(0, Messages::Listed);
    let mut create = |name: Text| player.linux.run(&Op::Mkdir(name, 0o755));
    assert_eq!(create(Text(vec![b'x'; 256])), Err(ENAMETOOLONG));
    assert_eq!(create(Text("é".repeat(256).into())), Err(ENAMETOOLONG));
    assert_eq!(create(Text(b"\xff\xfe".into())), Err(EILSEQ), "a name that is not text: there are none on a Mac");

    // Only the case of letters changes.
    let (from, to) = (Text::from("readme"), Text::from("README"));
    player.linux.run(&Op::Mkdir(from.clone(), 0o755)).unwrap();
    player.linux.run(&Op::Rename(from, to.clone(), 0)).unwrap();
    assert_eq!(player.mac.run(&Op::List(Text::default())), Ok(Answer::Names(vec![(to, 0)])));
}

// ----------------------------------------------------------------------------- Without warning

/// There was no message from the Mac yet, and Linux remembers the old. It must not lose edits from outside anyway.
#[test]
fn unannounced() {
    let _alone = alone();
    for watched in [false, true] {
        watch(watched);
        let end = || vec![Step::Message, Step::Check];
        let open = |slot, path: &str, flags| Op::Open(slot, path.into(), flags, 0o644);
        let put = |slot, at, text: &str| Op::WriteAt(slot, at, text.into());
        let page = "0".repeat(PAGE);

        agree(
            "both sides append",
            &[
                linux([open(0, "f", CREAT | APPEND | WRITE_ONLY), put(0, 0, "one")]),
                mac(write(8, "f", "two")),
                linux([put(0, 0, "three")]),
                end(),
            ],
        );
        agree(
            "the Mac truncated, Linux appended",
            &[linux(write(0, "f", "one")), mac([Op::Truncate("f".into(), 0)]), linux(write(0, "f", "two")), end()],
        );
        agree(
            "the Mac truncated, Linux goes on writing",
            &[
                linux([open(0, "f", CREAT | READ_WRITE), put(0, 0, &page)]),
                mac([Op::Truncate("f".into(), 3)]),
                linux([put(0, 5000, "x")]),
                end(),
            ],
        );
        agree(
            "the Mac appended, Linux truncated",
            &[linux(write(0, "f", "one")), mac(write(8, "f", "two")), linux([Op::Truncate("f".into(), 8)]), end()],
        );
        agree(
            "both sides write to one page",
            &[
                linux([open(0, "f", CREAT | READ_WRITE), put(0, 0, &page), Op::ReadAt(0, 0, 10)]),
                mac([open(8, "f", READ_WRITE), put(8, 100, "Mac")]),
                linux([put(0, 300, "Linux")]),
                end(),
            ],
        );
        agree(
            "the Mac replaced an open file",
            &[
                linux([open(0, "f", CREAT | READ_WRITE), put(0, 0, "old")]),
                mac(write(8, "g", "new")),
                mac([Op::Rename("g".into(), "f".into(), 0)]),
                linux([put(0, 0, "even older")]),
                end(),
                linux([Op::ReadAt(0, 0, 100)]),
            ],
        );
        agree(
            "the Mac created the same file",
            &[
                linux([Op::Stat("f".into())]),
                mac(write(8, "f", "Mac")),
                mac([Op::Chmod("f".into(), 0o600)]),
                linux(write(0, "f", "Linux")),
                end(),
            ],
        );
        agree(
            "the Mac created a file in an empty folder",
            &[
                linux([Op::Mkdir("d".into(), 0o755), Op::Mkdir("e".into(), 0o755), Op::List("d".into())]),
                mac(write(8, "d/f", "Mac")),
                linux([Op::Rmdir("d".into()), Op::Rename("e".into(), "d".into(), 0)]),
                end(),
            ],
        );
        agree(
            "the Mac renamed, Linux deletes the old name",
            &[linux(write(0, "f", "one")), mac([Op::Rename("f".into(), "g".into(), 0)]), linux([Op::Unlink("f".into())]), end()],
        );
        agree(
            "Linux renamed not the file that it saw",
            &[
                linux(write(0, "f", "old")),
                mac(write(8, "new", "new")),
                mac([Op::Rename("new".into(), "f".into(), 0)]),
                linux([Op::Rename("f".into(), "g".into(), 0)]),
                end(),
            ],
        );
    }
}

/// The file was deleted while open, and it is still being used.
#[test]
fn nameless() {
    let _alone = alone();
    watch(false);
    // An append never gets to the beginning of the file, whatever happened to it before.
    for by_mac in [true, false] {
        let gone = [Op::Unlink("f".into())];
        let append = |slot| [Op::WriteAt(slot, 0, "two".into()), Op::WriteAt(slot, 0, "three".into())];
        agree(
            "appending to a file without a name",
            &[
                linux([Op::Open(0, "f".into(), CREAT | READ_WRITE, 0o644), Op::WriteAt(0, 0, "one".into())]),
                if by_mac { mac(gone.clone()) } else { linux(gone.clone()) },
                vec![Step::Message],
                linux([Op::Reopen(1, 0, WRITE_ONLY | APPEND)]),
                linux(append(1)),
                linux([Op::ReadAt(0, 0, 100)]),
            ],
        );
        agree(
            "appending to a read-only file",
            &[
                linux([Op::Open(0, "f".into(), CREAT | EXCL | READ_WRITE, 0o444), Op::WriteAt(0, 0, "one".into())]),
                if by_mac { linux(gone) } else { vec![] },
                linux([Op::AppendAt(0)]),
                linux(append(0)),
                linux([Op::ReadAt(0, 0, 100)]),
            ],
        );
    }

    // The file has no name any more, but it is open, and it can be opened once more: >> /dev/stdout.
    for by_mac in [false, true] {
        for again in [WRITE_ONLY | APPEND, READ_WRITE | TRUNC, 0] {
            let start = linux([
                Op::Open(0, "f".into(), CREAT | READ_WRITE, 0o644),
                Op::WriteAt(0, 0, "one and one more".into()),
                Op::Open(1, "f".into(), 0, 0),
                Op::ReadAt(1, 0, 100),
            ]);
            let gone = [Op::Unlink("f".into())];
            agree(
                "a file without a name",
                &[
                    start,
                    if by_mac { mac(gone) } else { linux(gone) },
                    vec![Step::Message],
                    linux([
                        Op::Reopen(2, 1, again),
                        Op::WriteAt(2, 0, "two".into()),
                        Op::WriteAt(2, 0, "three".into()),
                        Op::ReadAt(0, 0, 100),
                        Op::ReadAt(1, 0, 100),
                        Op::StatAt(0),
                        Op::TruncateAt(2, 3),
                        Op::StatAt(1),
                    ]),
                ],
            );
        }
    }
}

/// Linux opens a file it has read without telling the Mac. It must then be deleted or replaced without being lost.
#[test]
fn open_unknown_to_mac() {
    let _alone = alone();
    watch(false);
    for gone in [Op::Unlink("f".into()), Op::Rename("g".into(), "f".into(), 0)] {
        agree(
            "a file that the Mac does not know is open",
            &[
                linux(write(0, "f", "one")),
                linux(write(0, "g", "another")),
                vec![Step::Message],
                linux([Op::Read("f".into()), Op::Read("f".into())]),
                vec![Step::Wait(5)], // the Mac has closed them by now
                linux([Op::Open(1, "f".into(), 0, 0), gone]),
                vec![Step::Squeeze, Step::Message],
                linux([Op::StatAt(1), Op::ReadAt(1, 0, 100), Op::ChmodAt(1, 0o600), Op::StatAt(1), Op::ReadAt(1, 0, 100)]),
            ],
        );
    }
}

/// A file can be created with any mode, even one in which the owner cannot write to it: Go creates sockets like that.
/// Modes that a file on the Mac cannot have are visible in Linux at once.
#[test]
fn special_modes() {
    let _alone = alone();
    watch(false);
    for mode in MODES {
        agree(
            "special permissions",
            &[
                linux([Op::Open(0, "f".into(), CREAT | EXCL | READ_WRITE, mode), Op::StatAt(0), Op::Stat("f".into())]),
                linux([Op::Mkdir("d".into(), mode), Op::Stat("d".into())]),
                linux([FILE, FIFO, SOCKET].map(|kind| Op::Mknod(format!("{kind}").as_str().into(), kind | mode))),
                vec![Step::Message, Step::Check],
            ],
        );
    }
}

/// A file has three names, and on the Mac one of them was given to another file. While the file is open, macOS then
/// does not find it by number, and finds it again only when asked by another name.
#[test]
fn other_names() {
    let _alone = alone();
    let questions: [fn(Text) -> Vec<Op>; 7] = [
        |a| vec![Op::Link(a.clone(), "c/new".into()), Op::Stat(a)],
        |a| vec![Op::Read(a)],
        |a| vec![Op::Stat(a)],
        |a| vec![Op::Chmod(a, 0o600)],
        |a| vec![Op::Truncate(a, 2)],
        |a| vec![Op::SetAttr(a, "user.a".into(), "x".into(), 0)],
        |a| vec![Op::Open(7, a, READ_WRITE | APPEND, 0), Op::WriteAt(7, 0, "more".into()), Op::ReadAt(7, 0, 100)],
    ];
    let files: Vec<_> = (0..7).map(|i| (i, format!("a{i}"), format!("c/b{i}"))).collect();
    for (follow, by_linux) in [(false, false), (false, true), (true, false), (true, true)] {
        watch(follow);
        let all = |ops: &dyn Fn(u32, &str, &str) -> Vec<Op>| files.iter().flat_map(|(i, a, b)| ops(*i, a, b)).collect::<Vec<_>>();
        let look = || linux(all(&|_, a, b| vec![Op::Read(a.into()), Op::Stat(b.into())]));
        let open = all(&|i, a, _| vec![Op::Open(if by_linux { i } else { MAC_SLOTS + i }, a.into(), READ_WRITE, 0)]);
        let new = |path: &str, then: Op| write(2 * MAC_SLOTS - 1, path, path).into_iter().chain([then]).collect();
        agree(
            "another name was replaced",
            &[
                mac([Op::Mkdir("c".into(), 0o755)]),
                mac(all(&|_, a, b| new(a, Op::Link(a.into(), b.into())))),
                mac(all(&|_, a, b| vec![Op::Link(a.into(), format!("{b}.2").as_str().into())])),
                vec![Step::Message],
                look(),
                vec![Step::Wait(10)],
                look(),
                vec![Step::Wait(20)], // now we watch them
                if by_linux { linux(open) } else { mac(open) },
                mac(all(&|_, _, b| new("c/new", Op::Rename("c/new".into(), b.into(), 0)))),
                vec![Step::Message],
                linux(files.iter().zip(questions).flat_map(|((_, a, _), question)| question((&**a).into()))),
            ],
        );
    }
}

/// macOS cannot find a link by number once one of its names was replaced and another removed. Renaming it, or
/// something over it, must still work, even in a directory that may not be written to: Linux works as root.
#[test]
fn lost_link() {
    let _alone = alone();
    watch(false);
    for (from, to) in [("c/f", "c/a"), ("c/a", "c/f"), ("c/a", "c/new")] {
        agree(
            "renaming a lost link",
            &[
                mac([Op::Mkdir("c".into(), 0o755), Op::Symlink("c/a".into(), "t".into())]),
                mac(["x", "y"].map(|name| Op::Link("c/a".into(), name.into()))),
                mac(write(MAC_SLOTS, "c/f", "f")),
                mac(write(MAC_SLOTS, "new", "n")),
                mac([Op::Rename("new".into(), "x".into(), 0), Op::Unlink("y".into()), Op::Chmod("c".into(), 0o555)]),
                vec![Step::Message],
                linux([Op::Rename(from.into(), to.into(), 0)]),
            ],
        );
    }
}

/// A file was edited on the Mac, and the first thing Linux does then is change its mode,
/// owner or time. A program that had the file open before must read the new content.
#[test]
fn edited_then_changed() {
    let _alone = alone();
    let name = || Text::from("a");
    for watched in [false, true] {
        watch(watched);
        for change in [
            Op::ChmodAt(0, 0o600),
            Op::Chmod(name(), 0o4755),
            Op::Chown(name(), Some(1000), None),
            Op::Touch(name(), (1_600_000_000, 5)),
            Op::TruncateAt(0, 4),
        ] {
            agree(
                &format!("after an edit on the Mac: {change:?}"),
                &[
                    mac(write(MAC_SLOTS, "a", "aaaa")),
                    vec![Step::Message],
                    linux([Op::Open(0, name(), READ_WRITE, 0), Op::ReadAt(0, 0, 4)]),
                    mac([Op::Open(MAC_SLOTS, name(), READ_WRITE, 0), Op::WriteAt(MAC_SLOTS, 0, "bbbb".into())]),
                    vec![Step::Message],
                    linux([change, Op::ReadAt(0, 0, 4), Op::Stat(name())]),
                ],
            );
        }
    }
}

/// A file has three names, and the one it was last seen under was given to another file on the Mac. It can still
/// be reopened through the open one. macOS finds such a file by number one time in six, so we try many times.
#[test]
fn last_name_replaced() {
    let _alone = alone();
    watch(false);
    let mut steps = Vec::new();
    for i in 0..60 {
        let [a, b, c, new] = ["a", "b", "c", "new"].map(|name| Text::from(format!("{i}/{name}").as_str()));
        steps.extend([
            mac([Op::Mkdir(format!("{i}").as_str().into(), 0o755)]),
            mac(write(MAC_SLOTS, &format!("{i}/a"), "a")),
            mac([Op::Link(a.clone(), b.clone()), Op::Link(a.clone(), c.clone())]),
            mac(write(MAC_SLOTS, &format!("{i}/new"), "n")),
            vec![Step::Message],
            linux([Op::Read(a), Op::Open(0, b, 0, 0), Op::Read(c.clone())]),
            mac([Op::Rename(new, c, 0)]),
            vec![Step::Message],
            linux([Op::Reopen(1, 0, WRITE_ONLY), Op::WriteAt(1, 0, "b".into()), Op::Close(1), Op::ReadAt(0, 0, 9), Op::Close(0)]),
        ]);
    }
    agree("the last name was replaced", &steps);
}

/// A name that Linux has just made is replaced on the Mac, over and over: macOS finds this file by number only at times.
#[test]
fn linked_again() {
    let _alone = alone();
    watch(false);
    let name = |i: u32| Text::from(format!("c/{i}").as_str());
    let mut steps = vec![
        mac([Op::Mkdir("c".into(), 0o755)]),
        mac(write(MAC_SLOTS, "a", "a")),
        mac(["c/0", "c/b"].map(|b| Op::Link("a".into(), b.into()))),
        mac([Op::Open(MAC_SLOTS, "a".into(), READ_WRITE, 0)]),
        vec![Step::Message],
        linux([Op::Read("a".into())]),
    ];
    for i in 0..200 {
        steps.push(mac(write(MAC_SLOTS + 1, "c/new", "c").into_iter().chain([Op::Rename("c/new".into(), name(i), 0)])));
        steps.extend([vec![Step::Message], linux([Op::Link("a".into(), name(i + 1)), Op::Read(name(i + 1))])]);
    }
    agree("one name after another is replaced", &steps);
}

/// A folder is read in parts while it changes: names do not get lost and do not repeat.
#[test]
fn half_read() {
    let _alone = alone();
    watch(false);
    let file = |i: usize| [Op::Open(MAC_SLOTS, big_name(i), CREAT | WRITE_ONLY, 0o644), Op::Close(MAC_SLOTS)];
    let less = (0..150).map(|i| Op::Unlink(big_name(i)));
    for change in [(300..600).flat_map(file).collect::<Vec<_>>(), less.collect()] {
        agree(
            "a folder is changed while it is being read",
            &[
                mac((0..300).flat_map(file)),
                vec![Step::Message],
                linux([Op::OpenDir(0, "".into()), Op::NextDir(0, 100)]),
                mac(change),
                vec![Step::Message],
                linux([Op::OpenDir(1, "".into()), Op::NextDir(1, 1)]), // Linux has forgotten the previous list
                linux(vec![Op::NextDir(0, 1000); 50]),
            ],
        );
    }
}

/// fallocate --punch-hole with any edges: zeros inside, and everything outside is intact.
#[test]
fn holes() {
    let _alone = alone();
    watch(false);
    for (start, size) in [(0, 4096), (10, 100), (10, 8192), (4000, 200), (4096, 4096), (5000, 100_000), (30_000, 5)] {
        agree(
            &format!("hole at {start}, {size} bytes"),
            &[linux([
                Op::Open(0, "f".into(), CREAT | READ_WRITE, 0o644),
                Op::WriteAt(0, 0, "données".repeat(2600)[..].into()),
                Op::Allocate(0, 3, start, size),
                Op::ReadAt(0, 0, 100_000),
                Op::StatAt(0),
                Op::TruncateAt(0, 40_000),
                Op::ReadAt(0, 0, 100_000), // there are zeros past the old end of the file too
            ])],
        );
    }
}

#[test]
fn too_late() {
    let _alone = alone();
    // Between the question about the name and the request itself a program on the Mac has created the file.
    let mut player = Player::new(0, Messages::Listed);
    let dir = player.linux.find(&Text::default(), 0).unwrap();
    for op in write(8, "f", "Mac").iter().chain(&write(8, "other", "second")) {
        player.mac.run(op).unwrap();
    }
    let other = player.linux.find(&"other".into(), 0).unwrap();
    let (new, name) = (Wire::default, Text::from("f"));
    for (opcode, wire, size) in [
        (CREATE, new().d(&[CREAT | EXCL | WRITE_ONLY | TRUNC, FILE | 0o644, 0, 0]).name(&name), Entry::SIZE + 16),
        (MKDIR, new().d(&[0o755, 0]).name(&name), Entry::SIZE),
        (MKNOD, new().d(&[FILE | 0o644, 0, 0, 0]).name(&name), Entry::SIZE),
        (SYMLINK, new().name(&name).name(&"target".into()), Entry::SIZE),
        (HARDLINK, new().q(&[other]).name(&name), Entry::SIZE),
        (RENAME2, new().q(&[dir]).d(&[NO_REPLACE, 0]).name(&"other".into()).name(&name), 0),
    ] {
        assert_eq!(player.linux.ask(opcode, dir, wire, size), Err(EEXIST), "request {opcode}");
        assert_eq!(player.mac.run(&Op::Read(name.clone())), Ok(Answer::Data("Mac".into())), "request {opcode}");
    }
}

// ------------------------------------------------------------------------------------- Races

/// Stops the second thread even if the first one has panicked.
struct Stop<'a>(&'a AtomicBool);

impl Drop for Stop<'_> {
    fn drop(&mut self) {
        self.0.store(true, SeqCst);
    }
}

fn number(data: &[u8]) -> Option<u64> {
    std::str::from_utf8(data).ok()?.parse().ok()
}

impl Linux {
    fn read_file(&mut self, name: &str) -> Vec<u8> {
        loop {
            match self.run(&Op::Read(name.into())) {
                Ok(Answer::Data(data)) => return data.0,
                Err(ESTALE) => {} // between finding and opening the file was replaced, even twice
                other => panic!("reading {name}: {other:?}"),
            }
        }
    }

    fn stat_file(&mut self, name: &str) -> Res<Stat> {
        self.run(&Op::Stat(name.into())).map(|answer| if let Answer::Stat(stat) = answer { stat } else { unreachable!() })
    }
}

/// A program on the Mac releases new versions of files without stopping. A message comes about each of them,
/// and after the message about version n a program in Linux must not see anything older than n.
fn race(seed: u64, time: Duration, messages: bool) -> Checked<usize> {
    const KINDS: usize = 6;
    let ready: [AtomicU64; KINDS] = Default::default();
    let over = AtomicBool::new(false);
    guarded(&mut Player::new(seed, Messages::Listed), |player| {
        let root = player.mac.root.clone();
        let file = |name: &str| fs::File::create(root.join(name)).unwrap();
        let (place, clock, mut grow) = (file("place"), file("clock"), file("grow"));
        place.write_all_at(&[b'0'; 9008], 0).unwrap();
        clock.set_modified(UNIX_EPOCH).unwrap();
        fs::write(root.join("swap"), "0").unwrap();
        fs::create_dir(root.join("dir0")).unwrap();
        fs::write(root.join("dir0/x"), "").unwrap();
        fs::write(root.join("name0"), "").unwrap();
        super::arrived(true);

        let folder = root.clone();
        let mut release = move |kind: usize, n: u64| {
            let (root, text) = (&folder, format!("{n:08}"));
            let path = |name: &str, n: u64| root.join(format!("{name}{n}"));
            match kind {
                0 => place.write_all_at(text.as_bytes(), 0).and_then(|()| place.write_all_at(text.as_bytes(), 9000)),
                1 => grow.write_all(text.as_bytes()),
                2 => fs::write(root.join("new"), text).and_then(|()| fs::rename(root.join("new"), root.join("swap"))),
                3 => clock.set_modified(UNIX_EPOCH + Duration::from_secs(n)),
                4 => fs::rename(path("dir", n - 1), path("dir", n)),
                _ => fs::write(path("name", n), "").and_then(|()| fs::remove_file(path("name", n - 1))),
            }
        };
        let count = thread::scope(|scope| {
            let _stop = Stop(&over);
            let (over, ready) = (&over, &ready);
            scope.spawn(move || {
                let mut random = Random(mix(seed ^ 1));
                while !over.load(SeqCst) {
                    let kind = random.below(KINDS);
                    let n = ready[kind].load(SeqCst) + 1;
                    let naming = naming();
                    release(kind, n).unwrap();
                    drop(naming);
                    if messages {
                        super::arrived(true);
                    }
                    ready[kind].store(n, SeqCst);
                    if !messages {
                        thread::sleep(Duration::from_micros(200)); // or this thread would nearly always hold the lock Linux needs
                    }
                }
            });

            let (linux, random) = (&mut player.linux, &mut player.random);
            linux.run(&Op::Open(0, "place".into(), READ_WRITE, 0)).unwrap();
            linux.run(&Op::Open(1, "grow".into(), 0, 0)).unwrap();
            let (until, mut checks) = (Instant::now() + time, 0);
            let (mut place, mut mode) = (0, 0o644);
            while Instant::now() < until {
                let (kind, own) = (random.below(KINDS), random.chance(30)); // sometimes Linux changes the same thing
                let n = ready[kind].load(SeqCst);
                checks += 1;
                let problem = match kind {
                    0 => {
                        if own {
                            place = checks as u64;
                            linux.run(&Op::WriteAt(0, 5000, Text(format!("{place:08}").into()))).unwrap();
                        }
                        let data = linux.read_file("place");
                        let seen = [0, 9000, 5000].map(|at| data.get(at..at + 8).and_then(number).unwrap_or(0));
                        (seen[0] < n || seen[1] < n || seen[2] != place).then(|| format!("{seen:?}, but its own is {place}"))
                    }
                    1 => {
                        let size = linux.stat_file("grow").unwrap().size;
                        let last = linux.run(&Op::ReadAt(1, 8 * n.saturating_sub(1), 8));
                        let right = n == 0 || last == Ok(Answer::Data(Text(format!("{n:08}").into())));
                        (size < 8 * n || !right).then(|| format!("size {size}, at the end {last:?}"))
                    }
                    2 => Some(linux.read_file("swap")).filter(|data| number(data) < Some(n)).map(|data| format!("{data:?}")),
                    3 => {
                        if own {
                            mode = 0o600 + random.below(64) as u32;
                            linux.run(&Op::Chmod("clock".into(), mode)).unwrap();
                        }
                        let stat = linux.stat_file("clock").unwrap();
                        (stat.mtime.0 < n || stat.mode != FILE | mode).then(|| format!("{stat:?}, but permissions are {mode:o}"))
                    }
                    _ => {
                        if own {
                            let name = format!("own{checks}");
                            linux.run(&Op::Mkdir(name[..].into(), 0o755)).unwrap();
                            let seen = linux.stat_file(&name).is_ok();
                            linux.run(&Op::Rmdir(name[..].into())).unwrap();
                            assert!(seen && linux.stat_file(&name) == Err(ENOENT), "its own folder {name}");
                        }
                        let name = |n: u64| if kind == 4 { format!("dir{n}/x") } else { format!("name{n}") };
                        let old = n > 0 && linux.stat_file(&name(n - 1)) != Err(ENOENT);
                        let new = linux.stat_file(&name(n));
                        let lost = new.is_err() && root.join(name(n)).exists();
                        let _ = linux.stat_file(&name(n + 1)); // let it remember that there is no such name yet
                        (old || lost).then(|| format!("the old name exists: {old}, the new one is {new:?}"))
                    }
                };
                if let Some(problem) = problem {
                    return Err(format!("seed {seed}, kind {kind}, check {checks}, version {n}: {problem}"));
                }
            }
            Ok(checks)
        })?;
        for entry in fs::read_dir(&root).unwrap().flatten() {
            fs::remove_file(entry.path()).or_else(|_| fs::remove_dir_all(entry.path())).unwrap();
        }
        nothing_left(&root, player.linux.forget_all()).map(|()| count)
    })
}

#[test]
fn racing() {
    let _alone = alone();
    watch(false);
    let checks = race(1, Duration::from_millis(500), true).unwrap();
    println!("racing: {checks} checks");
    race(2, Duration::from_secs(60), false).expect_err("stale answers went unnoticed"); // usually at once, if the Mac is not busy
}

/// There was no message, but the files are already being watched: having seen something new in one file, a program in
/// Linux must not find the old in another one that was changed earlier.
#[test]
fn order_of_changes() {
    let _alone = alone();
    watch(false);
    let over = AtomicBool::new(false);
    guarded(&mut Player::new(0, Messages::Listed), |player| {
        let (first, second) = (player.mac.root.join("first"), player.mac.root.join("second"));
        let [first, second] = [first, second].map(|path| fs::File::create(path).unwrap());
        let linux = &mut player.linux;
        let watched = |linux: &mut Linux, name: &str| {
            linux.ahead += 1_010; // Linux trusts the attributes of a file that nobody watches for a second
            linux.stat_file(name).unwrap();
            let node = linux.find(&name.into(), 0).unwrap();
            linux.inodes[&node].attr.flags & UNTIL_MESSAGE == 0
        };
        let until = Instant::now() + Duration::from_secs(2);
        while !(watched(linux, "first") && watched(linux, "second")) {
            assert!(Instant::now() < until, "nobody ever started to watch the files");
            thread::sleep(Duration::from_millis(5));
        }
        let mut seen = 0;
        thread::scope(|scope| {
            let _stop = Stop(&over);
            scope.spawn(|| {
                for n in 1.. {
                    let text = format!("{n:08}");
                    first.write_all_at(text.as_bytes(), 0).and_then(|()| second.write_all_at(text.as_bytes(), 0)).unwrap();
                    if over.load(SeqCst) {
                        break;
                    }
                }
            });
            let start = Instant::now(); // on a busy Mac the first edit may take longer
            while start.elapsed() < Duration::from_millis(150) || seen == 0 && start.elapsed() < Duration::from_secs(5) {
                super::arrived(false);
                let new = number(&linux.read_file("second")).unwrap_or(0);
                let old = number(&linux.read_file("first")).unwrap_or(0);
                if old < new {
                    return Err(format!("the second file has version {new}, but the first has {old}"));
                }
                seen = new;
            }
            Ok(())
        })?;
        if seen > 0 { Ok(()) } else { Err("Linux saw no new versions".into()) }
    })
    .unwrap();
}

/// A file mounted into a container was replaced on the Mac by a new one, a mounted folder was deleted and made again.
/// Linux knows the mount point only by its number.
#[test]
fn replaced_mounts() {
    let _alone = alone();
    let root = &SHARE.2;
    let share = super::shares().next().unwrap();
    let path = |name: &str| root.join(name).to_str().unwrap().to_string();
    let put = |name: &str, text: &str| fs::write(path(name), text).unwrap();
    let rename = |from: &str, to: &str| fs::rename(path(from), path(to)).unwrap();
    let find = |dir: u64, name: &str| share.lookup(dir, &CString::new(name).unwrap()).map(|entry| entry.nodeid);
    let text = |handle: u64, id: u64| {
        let (file, mut text) = (share.file(handle, id)?, [0; 9]);
        let size = unsafe { libc::pread(file.fd.as_raw_fd(), text.as_mut_ptr().cast(), text.len(), 0) };
        Res::Ok(String::from_utf8_lossy(&text[..size as usize]).to_string())
    };
    // Like Linux after a message from the Mac: first the attributes of the file, then the file itself.
    let open = |id: u64| {
        share.healed(id, true, || share.getattr(id, None))?;
        share.healed(id, true, || share.open(id, 0))
    };
    let read = |id: u64| {
        let handle = open(id)?;
        let text = text(handle, id);
        share.close(handle);
        text
    };
    let there = |id: u64| share.healed(id, true, || share.getattr(id, None)).map(|_| ());
    let nothing = Err(libc::ENOENT);

    put("conf", "1");
    put("secret", "secret");
    fs::create_dir_all(path("app/dist")).unwrap();
    fs::create_dir_all(path("other/dist")).unwrap();
    put("app/dist/a", "1");
    put("other/dist/a", "secret");
    super::watch([path("conf"), path("app/dist")].iter().map(String::as_str));
    let app = find(super::ROOT, "app").unwrap();
    let (conf, dist) = (find(super::ROOT, "conf").unwrap(), find(app, "dist").unwrap());
    for version in ["2", "3", "4"] {
        put("new", version);
        rename("new", "conf");
        if version == "3" {
            super::find_roots(); // the macOS event came before the request
        }
        assert_eq!(read(conf), Ok(version.into()));
        assert_eq!(find(super::ROOT, "conf"), Ok(conf), "a second number for the same file");
    }

    // The file is closed already, but we do not know it yet.
    for version in ["5", "6", "7"] {
        let handle = open(conf).unwrap();
        put("new", version);
        rename("new", "conf");
        let start = Instant::now();
        thread::scope(|scope| {
            let closed = scope.spawn(|| {
                thread::sleep(Duration::from_millis(3));
                share.close(handle);
                start.elapsed()
            });
            let answer = read(conf);
            // On a slow Mac the thread may have been late, then the old file in the answer is right.
            assert!(closed.join().unwrap() > super::CLOSING || answer == Ok(version.into()), "{answer:?}");
        });
    }
    // The file is being read for a long time: until it is closed it is the old one.
    let handle = open(conf).unwrap();
    put("new", "8");
    rename("new", "conf");
    assert_eq!([read(conf), read(conf), text(handle, conf)], [Ok("7".into()), Ok("7".into()), Ok("7".into())]);
    share.close(handle);
    assert_eq!(read(conf), Ok("8".into()));

    // The previous file is open for writing: programs write to it and not to the new one.
    let held = share.open(conf, WRITE_ONLY).unwrap();
    put("new", "5");
    rename("new", "conf");
    super::find_roots();
    let file = share.file(held, conf).unwrap();
    assert_eq!(unsafe { libc::pwrite(file.fd.as_raw_fd(), c"old".as_ptr().cast(), 3, 0) }, 3);
    assert_eq!(fs::read_to_string(path("conf")).unwrap(), "5");
    drop(file);
    share.close(held);
    assert_eq!(read(conf), Ok("5".into()));

    // A mounted file does not follow a link, which the container too could have put there.
    fs::remove_file(path("conf")).unwrap();
    assert_eq!(read(conf), nothing);
    std::os::unix::fs::symlink(path("secret"), path("conf")).unwrap();
    super::find_roots();
    assert_eq!(read(conf), nothing);
    put("new", "6");
    rename("new", "conf");
    assert_eq!(read(conf), Ok("6".into()));

    fs::remove_dir_all(path("app/dist")).unwrap();
    assert_eq!(there(dist), Err(libc::ENOENT));
    fs::create_dir(path("app/dist")).unwrap();
    put("app/dist/a", "2");
    assert_eq!(there(dist), Ok(()));
    assert_eq!(find(dist, "a").and_then(read), Ok("2".into()));
    assert_eq!(find(app, "dist"), Ok(dist), "a second number for the same folder");
    let before = share.change(dist);
    put("app/dist/b", "1");
    super::changed(Path::new(&path("app/dist/b")), true);
    assert_ne!(share.change(dist), before, "Linux did not learn about the new name in the folder");

    // The folder was only renamed: the container stays with it, as in Linux itself.
    rename("app/dist", "app/aside");
    fs::create_dir(path("app/dist")).unwrap();
    put("app/dist/a", "3");
    super::find_roots();
    assert_eq!(find(dist, "a").and_then(read), Ok("2".into()));
    fs::remove_dir_all(path("app/aside")).unwrap();
    assert_eq!(there(dist), Ok(()));
    assert_eq!(find(dist, "a").and_then(read), Ok("3".into()));

    // A folder higher up has become a link: something else now lies at the same path.
    rename("app", "gone");
    std::os::unix::fs::symlink(path("other"), path("app")).unwrap();
    fs::remove_dir_all(path("gone")).unwrap();
    super::find_roots();
    assert_eq!(there(dist), Err(libc::ENOENT));
    assert!(find(dist, "a").and_then(read).is_err());

    for (id, count) in [(conf, 9), (dist, 9), (app, 9)] {
        share.forget(id, count);
    }
    super::watch([].into_iter());
    for entry in fs::read_dir(root).unwrap().flatten() {
        fs::remove_file(entry.path()).or_else(|_| fs::remove_dir_all(entry.path())).unwrap();
    }
}

/// Something with files about which we only know what they could be called.
fn blind(random: &mut Random, mac: bool, is_open: impl Fn(u32) -> bool) -> Vec<Op> {
    let mut path = || {
        let name = Text::from(random.one(&NAMES[..4]));
        if random.chance(40) { Text::from(random.one(&NAMES[2..4])).join(&name) } else { name }
    };
    let (a, b) = (path(), path());
    let slot = random.below(4) as u32 + if mac { MAC_SLOTS } else { 0 };
    let size = random.one(&[0, 10, 10, 5000, 20_000]);
    let (data, place) = (random.text(size), random.one(&[0, 0, 100, 4096, 9000]));
    let temporary = Text::from(if mac { "new.mac" } else { "new.linux" });
    let mode = random.one(&[0o644, 0o600, 0o755]);
    match random.below(if mac { 22 } else { 34 }) {
        0..5 if !is_open(slot) => {
            let flags = random.one(&[CREAT, CREAT | TRUNC, CREAT | APPEND, CREAT | EXCL, TRUNC, 0]) | READ_WRITE;
            let mut ops = vec![Op::Open(slot, a, flags, mode), Op::WriteAt(slot, place, data)];
            ops.extend(random.chance(60).then_some(Op::Close(slot)));
            ops
        }
        5..8 if !is_open(slot) => {
            let open = Op::Open(slot, temporary.clone(), CREAT | EXCL | WRITE_ONLY, mode);
            let rename = Op::Rename(temporary.clone(), a, 0);
            vec![open, Op::WriteAt(slot, 0, data), Op::Close(slot), rename, Op::Unlink(temporary)]
        }
        0..11 => match random.below(5) {
            0 => vec![Op::ReadAt(slot, place, size)],
            1 => vec![Op::TruncateAt(slot, place)],
            2 => vec![Op::Close(slot)],
            _ => vec![Op::WriteAt(slot, place, data)],
        },
        11 | 12 => vec![Op::Unlink(a)],
        13 => vec![Op::Mkdir(a, random.one(&[0o755, 0o700]))],
        14 => vec![Op::Rmdir(a)],
        15 | 16 => vec![Op::Rename(a, b, random.one(&[0, 0, NO_REPLACE, EXCHANGE]))],
        17 => vec![Op::Link(a, b)],
        18 => vec![random.one(&[Op::Symlink(a.clone(), b), Op::Truncate(a, place)])],
        19 => vec![Op::Touch(a, (1_600_000_000 + random.below(3) as u64, 5))],
        20 => vec![Op::SetAttr(a, "user.a".into(), random.text(9), 0)],
        21 => vec![Op::RemoveAttr(a, "user.a".into())],
        22..26 => vec![Op::Stat(a)],
        26..30 => vec![Op::Read(a)],
        30 => vec![Op::Attrs(a)],
        31 => vec![Op::ReadLink(a)],
        _ => vec![Op::List(if random.chance(50) { Text::default() } else { a })],
    }
}

/// Whoever carries out the actions: a program in Linux or a program on the Mac.
trait Side {
    const MAC: bool;
    fn is_open(&self, slot: u32) -> bool;
    fn act(&mut self, op: &Op) -> Res<Answer>;
}

impl Side for Linux {
    const MAC: bool = false;
    fn is_open(&self, slot: u32) -> bool {
        self.files.contains_key(&slot)
    }
    fn act(&mut self, op: &Op) -> Res<Answer> {
        self.run(op)
    }
}

impl Side for Mac {
    const MAC: bool = true;
    fn is_open(&self, slot: u32) -> bool {
        self.files.contains_key(&slot)
    }
    fn act(&mut self, op: &Op) -> Res<Answer> {
        self.run(op)
    }
}

struct Done {
    from: u64,
    to: u64,
    mac: bool,
    op: Op,
    answer: Res<Answer>,
}

/// Works blindly and writes down what was done and when. `messages`: a message comes after every action.
fn work<S: Side>(side: &mut S, random: &mut Random, count: usize, clock: &AtomicU64, messages: bool) -> Vec<Done> {
    let mut done = Vec::new();
    for _ in 0..count {
        for op in blind(random, S::MAC, |slot| side.is_open(slot)) {
            if op.needs().is_none_or(|slot| side.is_open(slot)) {
                let from = clock.fetch_add(1, SeqCst);
                let answer = side.act(&op);
                done.push(Done { from, to: clock.fetch_add(1, SeqCst), mac: S::MAC, op, answer });
                if messages {
                    super::arrived(true);
                }
            }
        }
    }
    done
}

/// A program in Linux and a program on the Mac work at the same time and with the same files. Nobody knows in advance
/// what comes of it. But when both have finished and the message has come, Linux sees what lies on the Mac.
fn meet(seed: u64, time: Duration, messages: bool) -> Checked<usize> {
    guarded(&mut Player::new(seed, Messages::Listed), |player| {
        let (linux, mac, random) = (&mut player.linux, &mut player.mac, &mut player.random);
        let (until, mut round) = (Instant::now() + time, 0);
        while Instant::now() < until {
            round += 1;
            let (clock, count, often) = (AtomicU64::new(0), random.below(30) + 1, messages && round % 2 == 0);
            let mut done = thread::scope(|scope| {
                let thread = scope.spawn(|| work(mac, &mut Random(mix(seed ^ round << 20)), count, &clock, often));
                let mut done = work(linux, random, count, &clock, false);
                done.extend(thread.join().unwrap());
                done
            });
            if messages {
                super::arrived(true);
            }
            const USUAL: [i32; 10] = [ENOENT, EEXIST, ENOTDIR, EISDIR, EINVAL, ENOTEMPTY, ELOOP, ENODATA, ESTALE, EPERM];
            let strange = |done: &&Done| !done.mac && done.answer.as_ref().is_err_and(|error| !USUAL.contains(error));
            let strange = done.iter().find(strange).map(|done| format!("{:?}: {:?}", done.op, done.answer));
            if let Some(error) = strange.or_else(|| linux.agrees(mac).err()) {
                done.sort_by_key(|done| done.from);
                let lines = done.iter().map(|Done { from, to, mac, op, answer }| {
                    let answer: String = format!("{answer:?}").chars().take(150).collect();
                    format!("    {from:3}-{to:<3} {} {op:?}: {answer}", if *mac { "Mac  " } else { "Linux" })
                });
                return Err(format!("seed {seed}, round {round}: {error}\n{}", lines.collect::<Vec<_>>().join("\n")));
            }
            if random.chance(10) {
                linux.squeeze();
            }
        }
        mac.clear();
        fs::create_dir(&mac.root).unwrap();
        nothing_left(&mac.root, linux.forget_all()).map(|()| round as usize)
    })
}

impl Linux {
    /// Do Linux and the Mac answer the same.
    fn same(&mut self, mac: &mut Mac, op: &Op) -> Checked<Option<Answer>> {
        let (disk, got) = (mac.run(op), self.run(op));
        let names = |list: &[(Text, u32)]| {
            let list = list.iter().map(|(name, _)| name.clone());
            list.filter(|name| ![&b"."[..], b".."].contains(&&name.0[..])).collect::<Vec<_>>()
        };
        let same = match (&disk, &got) {
            (Ok(Answer::Names(disk)), Ok(Answer::Names(got))) => names(disk) == names(got),
            (Ok(Answer::Stat(disk)), Ok(Answer::Stat(got))) => {
                let kind = disk.mode & KIND;
                (got.ino, got.mtime, got.ctime, got.mode & KIND) == (disk.ino, disk.mtime, disk.ctime, kind)
                    && (kind == DIR || (got.size, got.links) == (disk.size, disk.links))
                    && (kind == LINK || got.mode == disk.mode)
            }
            (Err(_), Err(ENOENT)) => true,
            (disk, got) => disk == got,
        };
        if same { Ok(got.ok()) } else { Err(format!("{op:?}: the Mac has {disk:?}, but Linux sees {got:?}")) }
    }

    /// Does Linux see exactly what lies on the Mac: everything there is, and nothing besides.
    fn agrees(&mut self, mac: &mut Mac) -> Checked {
        let (mut dirs, mut contents) = (vec![Text::default()], HashMap::new());
        while let Some(dir) = dirs.pop() {
            self.same(mac, &Op::List(dir.clone()))?;
            for path in NAMES[..4].iter().map(|name| dir.join(&Text::from(*name))) {
                let Some(Answer::Stat(stat)) = self.same(mac, &Op::Stat(path.clone()))? else { continue };
                let kind = stat.mode & KIND;
                if kind == LINK {
                    self.same(mac, &Op::ReadLink(path))?;
                    continue; // links in Linux never have user.* attributes, but on the Mac they may
                }
                self.same(mac, &Op::Attrs(path.clone()))?;
                if kind == DIR {
                    dirs.push(path);
                } else {
                    contents.insert(stat.ino, self.same(mac, &Op::Read(path))?);
                }
            }
        }
        // The same through files that it opened earlier. touch could have brought the
        // old time back, and in an open file this goes unnoticed, so we skip such files.
        for (slot, open) in self.files.clone() {
            if open.flags & 3 != WRITE_ONLY
                && let Ok(Answer::Stat(stat)) = self.run(&Op::StatAt(slot))
                && let Some(content) = contents.get(&stat.ino)
                && stat.mtime.0 > 1_700_000_000
            {
                let got = self.run(&Op::ReadAt(slot, 0, 1 << 26));
                if got.as_ref().ok() != content.as_ref() {
                    return Err(format!("open file {slot}: the Mac has {content:?}, but Linux sees {got:?}"));
                }
            }
        }
        Ok(())
    }
}

#[test]
fn meeting() {
    let _alone = alone();
    let mut rounds = 0;
    for seed in 1..=2 {
        watch(seed % 2 == 0);
        rounds += meet(seed, Duration::from_millis(300), true).unwrap();
    }
    println!("work at the same time: {rounds} rounds");
    meet(3, Duration::from_secs(60), false).expect_err("stale answers went unnoticed");
}

/// An edit on the Mac gets into the middle of an answer. It may contain old things, but they must not pass for new.
#[test]
fn in_the_middle() {
    let _alone = alone();
    for follow in [false, true] {
        watch(follow);
        let (start, end, over) = (AtomicU64::new(0), AtomicU64::new(0), AtomicBool::new(false));
        let result = guarded(&mut Player::new(1, Messages::Listed), |player| {
            let (linux, mac, random) = (&mut player.linux, Mutex::new(&mut player.mac), &mut player.random);
            let file = |slot, name: &str| Op::Open(slot, name.into(), CREAT | READ_WRITE, 0o644);
            for op in [Op::Mkdir("c".into(), 0o755), file(MAC_SLOTS, "a"), file(MAC_SLOTS + 1, "c/a")] {
                mac.lock().unwrap().run(&op).unwrap();
            }
            // A directory listing has the longest time between reading the details of a file and answering about it.
            for i in 0..100 {
                mac.lock().unwrap().run(&file(MAC_SLOTS + 2, &format!("c/{i}"))).unwrap();
                mac.lock().unwrap().run(&Op::Close(MAC_SLOTS + 2)).unwrap();
            }
            let change = |random: &mut Random, kinds: Range<usize>| {
                let op = match kinds.start + random.below(kinds.len()) {
                    0 => Op::WriteAt(MAC_SLOTS + 1, 0, random.text(8)),
                    1 => Op::Truncate("c/a".into(), random.below(20_000) as u64),
                    2 => Op::Chmod("c/a".into(), random.one(&[0o644, 0o600, 0o755])),
                    3 => Op::Mkdir("c/b".into(), 0o755),
                    4 => Op::Rmdir("c/b".into()),
                    _ => Op::Rename("a".into(), "c/a".into(), EXCHANGE),
                };
                let _ = mac.lock().unwrap().run(&op);
                super::arrived(true);
            };
            let wait = |random: &mut Random| (0..random.below(300)).for_each(|_| std::hint::spin_loop());
            let rounds = thread::scope(|scope| -> Checked<u64> {
                let _stop = Stop(&over);
                scope.spawn(|| {
                    let mut random = Random(5);
                    for round in 1.. {
                        while start.load(SeqCst) < round {
                            if over.load(SeqCst) {
                                return;
                            }
                            thread::yield_now();
                        }
                        wait(&mut random);
                        change(&mut random, if round % 2 == 0 { 0..3 } else { 0..6 });
                        end.store(round, SeqCst);
                    }
                });
                let until = Instant::now() + Duration::from_millis(200);
                for round in 1u64.. {
                    // So that Linux has something to ask. In even rounds the folder changes, the file is looked up again.
                    change(random, if round % 2 == 0 { 3..5 } else { 0..6 });
                    start.store(round, SeqCst);
                    wait(random);
                    let (a, b, c) = (Text::from("c/a"), Text::from("c/b"), Text::from("c"));
                    let any = [Op::Stat(a.clone()), Op::List(c), Op::Read(a), Op::Stat(b), Op::Stat("a".into())];
                    let question = if round % 2 == 0 { any[round as usize / 2 % 2].clone() } else { random.one(&any) };
                    let _ = linux.run(&question);
                    while end.load(SeqCst) < round {
                        thread::yield_now();
                    }
                    for question in [question, any[0].clone()] {
                        linux.same(&mut mac.lock().unwrap(), &question).map_err(|error| format!("round {round}: {error}"))?;
                    }
                    if Instant::now() > until {
                        return Ok(round);
                    }
                }
                unreachable!()
            })?;
            let mac = mac.into_inner().unwrap();
            mac.clear();
            fs::create_dir(&mac.root).unwrap();
            nothing_left(&mac.root, linux.forget_all()).map(|()| rounds)
        });
        println!("an edit in the middle of an answer: {} rounds", result.unwrap());
    }
}

/// Processors of Linux and a program on the Mac look for, create, replace and delete the same files at the same
/// time. Nobody knows in advance what comes of it, but contents do not get mixed and nothing is left behind.
fn crush(seed: u64, count: usize) -> Checked {
    guarded(&mut Player::new(seed, Messages::Listed), |player| {
        let root = player.mac.root.clone();
        let base = root.file_name().unwrap().to_str().unwrap();
        let work = |i: u64, run: &mut dyn FnMut(&Op) -> Res<Answer>| {
            let mut random = Random(mix(seed ^ i << 32));
            for _ in 0..count {
                let (a, b) = (Text::from(random.one(&NAMES[..3])), Text::from(random.one(&NAMES[..3])));
                let (new, data) = (Text(format!("new{i}").into()), vec![b'a' + random.below(26) as u8; random.below(10_000)]);
                let ops = match random.below(8) {
                    0 | 1 => vec![Op::Stat(a.clone()), Op::Read(a)],
                    2 | 3 => {
                        let open = Op::Open(i as u32, new.clone(), CREAT | EXCL | WRITE_ONLY, 0o644);
                        vec![
                            open,
                            Op::WriteAt(i as u32, 0, Text(data)),
                            Op::Close(i as u32),
                            Op::Rename(new.clone(), a, 0),
                            Op::Unlink(new),
                        ]
                    }
                    4 | 5 => vec![Op::Rename(a, b, random.one(&[0, NO_REPLACE, EXCHANGE]))],
                    6 => vec![Op::Link(a, b)],
                    _ => {
                        let open = Op::Open(i as u32, a.clone(), CREAT | READ_WRITE, 0o644);
                        vec![open, Op::Unlink(a), Op::ReadAt(i as u32, 0, 20_000), Op::StatAt(i as u32), Op::Close(i as u32)]
                    }
                };
                for op in ops {
                    match run(&op) {
                        Ok(Answer::Data(Text(data))) => assert!(data.iter().all(|byte| *byte == data[0]), "{op:?}: a mixture"),
                        Ok(_) | Err(ENOENT | EEXIST | ESTALE) => {}
                        Err(error) => panic!("{op:?}: error {error}"),
                    }
                }
            }
        };
        let known = thread::scope(|scope| {
            let (work, mac) = (&work, &mut player.mac);
            scope.spawn(move || work(9, &mut |op| mac.run(op).map_err(|error| if error == 2 { ENOENT } else { EEXIST })));
            let threads: Vec<_> = (0..4)
                .map(|i| {
                    scope.spawn(move || {
                        let mut linux = Linux::new(base, i);
                        work(i, &mut |op| {
                            if op.needs().is_none_or(|slot| linux.files.contains_key(&slot)) { linux.run(op) } else { Err(ENOENT) }
                        });
                        linux.forget_all()
                    })
                })
                .collect();
            threads.into_iter().flat_map(|thread| thread.join().unwrap()).collect()
        });
        for entry in fs::read_dir(&root).unwrap().flatten() {
            fs::remove_file(entry.path()).unwrap();
        }
        nothing_left(&root, known)
    })
}

#[test]
fn crowd() {
    let _alone = alone();
    watch(true);
    crush(1, 1000).unwrap();
}

// -------------------------------------------------------------------------------- Breakdowns

const ENOSPC: i32 = 28;

/// A small temporary disk in a file. Its space runs out, and then the disk itself vanishes.
struct Disk {
    image: PathBuf,
    place: PathBuf,
}

impl Disk {
    fn new(image: PathBuf, place: PathBuf) -> Disk {
        let disk = Disk { image, place };
        Self::tool(&["create", "-size", "12m", "-fs", "APFS", "-volname", "geckon-test", disk.image.to_str().unwrap()]);
        disk.attach();
        disk
    }

    fn tool(args: &[&str]) {
        let output = std::process::Command::new("/usr/bin/hdiutil").args(args).output().unwrap();
        assert!(output.status.success(), "hdiutil {args:?}: {}", String::from_utf8_lossy(&output.stderr));
    }

    fn attach(&self) {
        Self::tool(&["attach", "-nobrowse", "-mountpoint", self.place.to_str().unwrap(), self.image.to_str().unwrap()]);
    }

    /// The same as pulling out the cable: nobody waits for open files.
    fn pull_out(&self) {
        Self::tool(&["detach", "-force", self.place.to_str().unwrap()]);
    }
}

impl Drop for Disk {
    fn drop(&mut self) {
        let _ = std::process::Command::new("/usr/bin/hdiutil").args(["detach", "-force"]).arg(&self.place).output();
        let _ = fs::remove_file(&self.image);
    }
}

/// The disk ran out of space, then it was pulled out and put back in. The program that caused an error learns about it,
/// only what is written counts as written, and no garbage is left after an error.
#[test]
#[ignore = "attaches a temporary disk image for a few seconds"]
fn broken_disk() {
    let _alone = alone();
    watch(false);
    let image = SHARE.2.with_extension("dmg");
    let result = guarded(&mut Player::new(1, Messages::Listed), |player| {
        let (linux, mac, random) = (&mut player.linux, &mut player.mac, &mut player.random);
        let place = mac.root.join("c");
        fs::create_dir(&place).unwrap();
        let disk = Disk::new(image, place.clone());
        super::arrived(true);
        let fails = |got: Res<Answer>, errors: &[i32], what: &str| match got {
            Err(error) if errors.contains(&error) => Ok(()),
            got => Err(format!("{what}: {got:?}")),
        };

        // We write while there is space.
        linux.run(&Op::Open(0, "c/a".into(), CREAT | READ_WRITE, 0o644)).unwrap();
        let (piece, mut size) = (random.text(300_000), 0);
        let error = loop {
            match linux.run(&Op::WriteAt(0, size, piece.clone())) {
                Ok(Answer::Count(count)) => size += count as u64,
                other => break other,
            }
        };
        fails(error, &[ENOSPC], "writing without free space")?;
        println!("{size} bytes fitted in");
        let data = fs::read(place.join("a")).unwrap();
        let same = data.chunks(piece.0.len()).all(|part| part == &piece.0[..part.len()]);
        if data.len() as u64 != size || !same {
            return Err(format!(
                "{size} bytes are written, but the disk has {} and they are {}",
                data.len(),
                if same { "the same" } else { "different" }
            ));
        }
        linux.agrees(mac)?;

        // What did not fit does not appear even in part.
        let mut half_made = None;
        for round in 0..200 {
            let (name, other) = (Text::from(random.one(&["c/b", "c/c", "c/d"])), Text::from("c/d"));
            let op = match round % 7 {
                0 => Op::Open(1, name.clone(), CREAT | EXCL | READ_WRITE, 0o4755),
                1 => Op::Mkdir(name.clone(), 0o2755),
                2 => Op::Mknod(name.clone(), FIFO | 0o644),
                3 => Op::Symlink(name.clone(), "/nowhere".into()),
                4 => Op::Rename(name.clone(), other, 0),
                5 => Op::SetAttr(name.clone(), "user.a".into(), random.text(3000), 0),
                _ => Op::Chown(name.clone(), Some(7), None),
            };
            let before = mac.run(&Op::Stat(name.clone())).is_ok();
            let result = linux.run(&op);
            if result.is_err() && round % 7 < 4 && !before && mac.run(&Op::Stat(name.clone())).is_ok() {
                half_made.get_or_insert(format!("{op:?}: {result:?}, but the file is there on the Mac"));
            }
            if linux.files.contains_key(&1) {
                let _ = linux.run(&Op::WriteAt(1, 0, random.text(20_000)));
                linux.run(&Op::Close(1)).unwrap();
            }
        }
        super::arrived(true);
        linux.agrees(mac)?;

        // There is space again, and the same open file can be written once more.
        linux.run(&Op::TruncateAt(0, 100)).map_err(|error| format!("truncating on a full disk: {error}"))?;
        linux.run(&Op::WriteAt(0, 100, "further".into())).map_err(|error| format!("there is free space, but writing fails: {error}"))?;
        linux.run(&Op::Sync(0)).map_err(|error| format!("fsync: {error}"))?;
        linux.run(&Op::Open(2, "c/a".into(), 0, 0)).unwrap();

        // The disk is gone.
        disk.pull_out();
        let gone = [EIO, ENXIO, ENOENT, EBADF, ESTALE, EACCES, EPERM];
        fails(linux.run(&Op::WriteAt(0, 0, "missed".into())), &gone, "writing to a disk that is gone")?;
        fails(linux.run(&Op::Sync(0)), &gone, "fsync on a disk that is gone")?;
        fails(linux.run(&Op::TruncateAt(0, 5)), &gone, "truncating on a disk that is gone")?;
        super::arrived(true);
        let _ = linux.run(&Op::Open(3, "c/new".into(), CREAT | EXCL | WRITE_ONLY, 0o644));
        linux.agrees(mac)?;
        for slot in [0, 2, 3] {
            if linux.files.contains_key(&slot) {
                linux.run(&Op::Close(slot)).unwrap();
            }
        }
        let _ = fs::remove_file(place.join("new"));
        // Until the old descriptor is closed, share.rs gives it to new readers too, and it leads nowhere by now.
        linux.flush();
        take(&mut linux.forgetting).into_iter().for_each(|thread| thread.join().unwrap());

        // And it is back.
        disk.attach();
        super::arrived(true);
        linux.agrees(mac)?;
        let data = linux.read_file("c/a");
        if &data[100..] != "further".as_bytes() {
            return Err(format!("after fsync and an unplugged disk the file has {} bytes", data.len()));
        }
        drop(disk);
        super::arrived(true);
        fs::remove_dir(&place).unwrap();
        nothing_left(&mac.root, linux.forget_all())?;
        half_made.map_or(Ok(()), Err)
    });
    result.unwrap();
}
