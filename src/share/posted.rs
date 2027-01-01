//! A promise instead of the deed. We tell Linux "deleted" as soon as we are sure that it can be done, and two threads of their own
//! delete: it takes macOS 30-50 us, and the two of them manage one and a half times more. Until the debt is paid nothing goes out:
//! no answer to another request to the folders, except reading, and no word from the virtual machine. So nobody can notice it.

use super::*;

struct Job {
    share: &'static Arc<Share>,
    /// The directory. Linux may forget it before we have deleted.
    dir: Spot,
    name: Box<CStr>,
    folder: bool,
}

/// We do not promise more: so many files the two delete in half a millisecond, and nobody will wait for us longer than that.
const MOST: u64 = 32;
/// It takes macOS long to delete a large file, and everybody would wait.
const LARGEST: i64 = 1 << 20;
const REMOVERS: usize = 2;
/// If one deletion has taken longer than SLOW (an antivirus is checking it, or the disk is busy), we promise nothing for the next minute:
/// the network and all the containers wait for a debt, but without a promise only the one who deletes has to wait.
const SLOW: Duration = Duration::from_millis(5);
const PAUSE: Duration = Duration::from_secs(60);
/// How long to wait for the next one awake: to wake a thread takes longer than to delete a file.
const AWAKE: Duration = Duration::from_micros(100);

static QUEUE: Mutex<VecDeque<Job>> = Mutex::new(VecDeque::new());
static MORE: Condvar = Condvar::new();
/// How much was promised and is not done yet, and how much of this nobody has taken yet.
static OWED: AtomicU64 = AtomicU64::new(0);
static WAITING: AtomicU64 = AtomicU64::new(0);
/// How many threads wait until there are no debts. We take no new ones meanwhile, or the `rm -r` of others would hold them to its end.
static WAITERS: AtomicU64 = AtomicU64::new(0);
/// Which process deletes in a row (the upper half) and how many it has deleted. We promise only to those who delete not their first
/// file: for one the gain is small, and one who creates something between deletions would itself wait for what was promised.
static STREAK: AtomicU64 = AtomicU64::new(0);
const AFTER: u64 = 3;
/// Until when we promise nothing, in milliseconds since the start.
pub(super) static NOT_BEFORE: AtomicU64 = AtomicU64::new(0);
/// Names that are gone for Linux.
static NAMES: Mutex<Vec<(Key, Box<CStr>)>> = Mutex::new(Vec::new());

/// Pays all debts. Called before everything that could show that a file is missing.
pub fn settle_debts() {
    if OWED.load(SeqCst) == 0 {
        return;
    }
    WAITERS.fetch_add(1, SeqCst);
    let began = Instant::now();
    while OWED.load(SeqCst) != 0 {
        match next() {
            Some(job) => job.run(),
            None if began.elapsed() < SLOW => std::hint::spin_loop(),
            None => sleep(Duration::from_micros(100)),
        }
    }
    WAITERS.fetch_sub(1, SeqCst);
}

/// Do we still have to delete anything from this directory.
pub(super) fn owed_in(dir: &Key) -> bool {
    OWED.load(SeqCst) != 0 && NAMES.lock().unwrap().iter().any(|owed| owed.0 == *dir)
}

fn now() -> u64 {
    BEGAN.elapsed().as_millis() as u64
}

fn next() -> Option<Job> {
    if WAITING.load(SeqCst) == 0 {
        return None;
    }
    let job = QUEUE.lock().unwrap().pop_front();
    if job.is_some() {
        WAITING.fetch_sub(1, SeqCst);
    }
    job
}

impl Job {
    fn run(self) {
        let began = Instant::now();
        let ours = self.share.ours([self.dir.id, 0], false);
        let result = if self.folder { self.share.rmdir(&self.dir, &self.name) } else { self.share.unlink(&self.dir, &self.name, false) };
        drop(ours);
        if result.is_err() {
            self.share.outdated(self.dir.id); // something was changed on the Mac meanwhile: let Linux look for itself
        }
        let mut names = NAMES.lock().unwrap();
        if let Some(place) = names.iter().position(|name| name.0 == self.dir.key && name.1 == self.name) {
            names.swap_remove(place);
        }
        drop(names);
        if began.elapsed() > SLOW {
            NOT_BEFORE.store(now() + PAUSE.as_millis() as u64, SeqCst);
        }
        OWED.fetch_sub(1, SeqCst);
    }
}

fn remove() {
    // SAFETY: changes the priority of this thread only.
    unsafe { libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE, 0) };
    let mut last = Instant::now();
    loop {
        if let Some(job) = next() {
            job.run();
            last = Instant::now();
        } else if last.elapsed() < AWAKE {
            std::hint::spin_loop();
        } else {
            let queue = QUEUE.lock().unwrap();
            drop(MORE.wait_while(queue, |queue| queue.is_empty()).unwrap());
            last = Instant::now();
        }
    }
}

fn same(one: &CStr, other: &CStr) -> bool {
    let (one, other) = (one.to_bytes(), other.to_bytes());
    // Which other names macOS takes for the same, only macOS knows.
    if one.is_ascii() && other.is_ascii() { one.eq_ignore_ascii_case(other) } else { true }
}

impl Share {
    /// Whether this request may be done before what was promised is deleted. Reading of contents may, and what changes folders or
    /// tells about them may not.
    pub(super) fn before(&self, opcode: u32, id: u64, pid: u32, args: &Args) {
        if matches!(opcode, CREATE | MKNOD | MKDIR | SYMLINK | LINK | RENAME | RENAME2 | UNLINK | RMDIR) {
            NAMED.fetch_add(1, SeqCst);
        }
        match opcode {
            UNLINK | RMDIR => {
                let last = STREAK.load(SeqCst);
                let again = last >> 32 == u64::from(pid);
                STREAK.store(if again { last + 1 } else { u64::from(pid) << 32 | 1 }, SeqCst);
            }
            // `rm -r` consists of the same.
            LOOKUP | GETATTR | OPEN | READ | READDIR | READDIRPLUS | FORGET | BATCH_FORGET => {}
            _ if STREAK.load(SeqCst) != 0 => STREAK.store(0, SeqCst),
            _ => {}
        }
        if OWED.load(SeqCst) == 0 {
            return;
        }
        let apart = match opcode {
            // If the deletion is not promised, `delete` pays the debts before it.
            UNLINK | RMDIR | READ | FORGET | BATCH_FORGET => true,
            LOOKUP => {
                let at = self.node(id).map(|spot| spot.key);
                let name = Args(args.0).name();
                at.is_ok_and(|at| name.is_ok_and(|name| !NAMES.lock().unwrap().iter().any(|owed| owed.0 == at && same(&owed.1, name))))
            }
            GETATTR => self.shard(id).read().unwrap().nodes.get(&id).is_some_and(|node| !node.folder),
            _ => false,
        };
        if !apart {
            settle_debts();
        }
    }

    /// Deletes now or promises to delete. `busy`: this file is open in Linux.
    pub(super) fn delete(&self, dir: u64, name: &CStr, folder: bool, busy: bool) -> Res<()> {
        if !busy && self.promise(dir, name, folder) {
            return Ok(());
        }
        settle_debts(); // the directory may be not empty yet only because of them
        let dir = self.node(dir)?;
        if folder { self.rmdir(&dir, name) } else { self.unlink(&dir, name, busy) }
    }

    /// Promises to delete. False: it has to be deleted now, and macOS itself gives the answer.
    pub(super) fn promise(&self, dir: u64, name: &CStr, folder: bool) -> bool {
        const DELETE_OK: c_int = 1 << 12;
        static START: Once = Once::new();
        if heed::is_heeded(self.index, dir) {
            return false; // programs are told about such deletions, and the order matters there
        }
        let few = STREAK.load(SeqCst) & u64::from(u32::MAX) < AFTER;
        if few || OWED.load(SeqCst) >= MOST || WAITERS.load(SeqCst) > 0 || now() < NOT_BEFORE.load(SeqCst) {
            return false;
        }
        let (Some(share), Ok(spot)) = (SHARES[self.index].get(), self.node(dir)) else { return false };
        if spot.key.dev != self.dev || spot.kept.is_some() {
            return false;
        }
        let allowed = self.within(&spot, name, |path| {
            let st = Place::Path(path).stat()?;
            // Rights, locks of Finder and access lists are checked by macOS itself, as at a deletion.
            // SAFETY: the path ends with a zero.
            check(unsafe { libc::access(path.as_ptr(), DELETE_OK) })?;
            Ok(st)
        });
        let Ok(st) = allowed else { return false };
        let kind = st.st_mode & libc::S_IFMT;
        let key = Key::of(&st);
        let simple = if folder {
            // Empty, not mounted anywhere, and we owe nothing in it either.
            kind == libc::S_IFDIR && st.st_nlink == 2 && !ROOTS.read().unwrap().contains(&key) && !owed_in(&key)
        } else {
            kind == libc::S_IFREG && st.st_nlink == 1 && st.st_size <= LARGEST
        };
        // macOS first downloads content that is only in the cloud.
        if !simple || key.dev != self.dev || st.st_flags & heed::DATALESS != 0 {
            return false;
        }
        START.call_once(|| (0..REMOVERS).for_each(|_| spawn(remove)));
        let name: Box<CStr> = name.into();
        NAMES.lock().unwrap().push((spot.key, name.clone()));
        OWED.fetch_add(1, SeqCst);
        QUEUE.lock().unwrap().push_back(Job { share, dir: spot, name, folder });
        WAITING.fetch_add(1, SeqCst);
        MORE.notify_one();
        true
    }
}
