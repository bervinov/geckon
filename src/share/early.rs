//! Reading ahead. A program that has opened one small file of a folder will most
//! likely open its neighbors too, so separate threads open and read them beforehand.

use super::*;

/// Reading ahead: how many files of a folder to prepare for each opened one and how far to run ahead,
/// which files count as small, how many threads read them and how many files wait open.
const AHEAD: usize = 8;
const MAX_AHEAD: usize = 32;
pub(super) const SMALL: usize = 128 << 10;
const READERS: usize = 2;
const READY: usize = 64;
const READY_FOR: Duration = Duration::from_millis(if cfg!(test) { 20 } else { 1000 });

/// Small files of a folder in the order of the list. Whoever opened one will most likely open the others.
pub(super) struct Small {
    files: Vec<u64>,
    /// Which file Linux has reached, up to which one they are opened ahead, and how many files Linux has opened.
    at: usize,
    ready: usize,
    opened: usize,
    last: Instant,
}

/// Files to open and read ahead, and those that already wait for Linux.
struct Early {
    wanted: VecDeque<(&'static Share, u64)>,
    ready: VecDeque<Arc<File>>,
}

/// Closed files that stay open for a little longer: programs often open the same file again. With each of them is the directory
/// where it lies and when it was closed.
static RECENT: Mutex<Vec<(Instant, u64, Arc<File>)>> = Mutex::new(Vec::new());
static CLOSED: Condvar = Condvar::new();
const RECENT_FOR: Duration = Duration::from_millis(200);
const MOST_RECENT: usize = 4096;

/// Files are being deleted from the directory, and it takes macOS one and a half times longer to delete an open one.
pub(super) fn let_go(dir: u64) {
    let mut recent = RECENT.lock().unwrap();
    if !recent.is_empty() {
        let gone: Vec<_> = recent.extract_if(.., |file| file.1 == dir).collect();
        drop(recent);
        drop(gone);
    }
}

fn close_recent() {
    let mut recent = RECENT.lock().unwrap();
    loop {
        let Some(first) = recent.first().map(|file| file.0) else {
            recent = CLOSED.wait(recent).unwrap();
            continue;
        };
        drop(recent);
        sleep((first + RECENT_FOR).saturating_duration_since(Instant::now()) + RECENT_FOR / 4);
        recent = RECENT.lock().unwrap();
        let old: Vec<_> = recent.extract_if(.., |file| file.0.elapsed() >= RECENT_FOR).collect();
        drop(recent);
        drop(old);
        recent = RECENT.lock().unwrap();
    }
}

static EARLY: Mutex<Early> = Mutex::new(Early { wanted: VecDeque::new(), ready: VecDeque::new() });
static MORE: Condvar = Condvar::new();

fn prepare(share: &'static Share, files: impl Iterator<Item = u64>) {
    static START: Once = Once::new();
    START.call_once(|| (0..READERS).for_each(|_| spawn(read_early)));
    EARLY.lock().unwrap().wanted.extend(files.map(|file| (share, file)));
    MORE.notify_all();
}

/// The contents stay in the macOS cache, so they cannot go out of date. An open file does not wait for long.
fn read_early() {
    fail_downloads();
    let mut early = EARLY.lock().unwrap();
    loop {
        if let Some((share, id)) = early.wanted.pop_front() {
            drop(early);
            let file = share.open_early(id);
            if let Some(file) = &file {
                // The disk reads many files at once, there is no need to wait for each.
                let whole = libc::radvisory { ra_offset: 0, ra_count: SMALL as c_int };
                // SAFETY: the descriptor is open while `file` lives, `whole` lives longer than the call.
                unsafe { libc::fcntl(file.fd.as_raw_fd(), libc::F_RDADVISE, &whole) };
            }
            early = EARLY.lock().unwrap();
            early.ready.extend(file);
            if early.ready.len() > READY {
                let old = early.ready.pop_front();
                drop(early);
                drop(old); // closed without the lock
                early = EARLY.lock().unwrap();
            }
        } else if early.ready.is_empty() {
            early = MORE.wait(early).unwrap();
        } else {
            let (guard, time) = MORE.wait_timeout(early, READY_FOR).unwrap();
            early = guard;
            if time.timed_out() && early.wanted.is_empty() {
                let old = std::mem::take(&mut early.ready);
                drop(early);
                drop(old);
                early = EARLY.lock().unwrap();
            }
        }
    }
}

impl Share {
    /// A part of a folder list has been read, `first`: from the very beginning.
    pub(super) fn listed(&self, dir: u64, first: bool, files: Vec<u64>) {
        if let Some(node) = self.shard(dir).write().unwrap().nodes.get_mut(&dir) {
            let empty = || Box::new(Small { files: Vec::new(), at: 0, ready: 0, opened: 0, last: Instant::now() });
            if first {
                node.small = None;
            }
            node.small.get_or_insert_with(empty).files.extend(files);
        }
    }

    /// Linux opens a small file: meanwhile other threads will open and read its neighbors.
    pub(super) fn read_ahead(&self, id: u64) {
        let dir = self.shard(id).read().unwrap().nodes.get(&id).map_or(0, |node| node.dir);
        let files = {
            let mut shard = self.shard(dir).write().unwrap();
            let Some(small) = shard.nodes.get_mut(&dir).and_then(|node| node.small.as_mut()) else { return };
            if small.last.elapsed() > READY_FOR {
                (small.at, small.ready, small.opened) = (0, 0, 0); // it is being read again
            }
            small.last = Instant::now();
            // A small folder will be read whole in any order, and in a large one only reading in a row helps.
            if small.files.len() > MAX_AHEAD {
                let near = small.files.iter().skip(small.at).take(MAX_AHEAD).position(|&file| file == id);
                if let Some(near) = near {
                    small.at += near + 1;
                } else {
                    let place = small.files.iter().take(4096).position(|&file| file == id);
                    (small.at, small.ready, small.opened) = (place.map_or(0, |place| place + 1), 0, 0);
                }
            }
            small.opened += 1;
            // From the first file of a folder we can only see that the previous folder was read beyond its first file.
            let more = if small.opened == 1 {
                self.keen.swap(false, SeqCst)
            } else {
                self.keen.store(true, SeqCst);
                true
            };
            let start = small.at.max(small.ready);
            let wanted = (small.at + (small.opened * AHEAD).min(MAX_AHEAD)).min(small.files.len());
            if !more || wanted <= start || wanted < small.files.len().min(small.ready + AHEAD) {
                return;
            }
            small.ready = wanted;
            small.files[start..wanted].to_vec()
        };
        if let Some(share) = SHARES[self.index].get() {
            prepare(share, files.into_iter().filter(|&file| file != id));
        }
    }

    /// The file was closed. If it was only read from, it will come in handy.
    pub(super) fn linger(&self, file: Arc<File>) {
        static START: Once = Once::new();
        START.call_once(|| spawn(close_recent));
        if Arc::strong_count(&file) > 1 {
            return; // somebody else holds it, or it is already here
        }
        let dir = {
            let shard = self.shard(file.node).read().unwrap();
            let node = shard.nodes.get(&file.node).filter(|node| node.key.dev == self.dev && std::ptr::eq(node.reader.as_ptr(), &*file));
            let Some(node) = node else { return };
            node.dir
        };
        let mut recent = RECENT.lock().unwrap();
        let old: Vec<_> = if recent.len() >= MOST_RECENT { recent.drain(..MOST_RECENT / 4).collect() } else { Vec::new() };
        if recent.is_empty() {
            CLOSED.notify_one();
        }
        recent.push((Instant::now(), dir, file));
        drop(recent);
        drop(old);
    }

    /// Opens a file for reading before Linux asks for it, if it is not open yet.
    fn open_early(&self, id: u64) -> Option<Arc<File>> {
        let key = self.shard(id).read().unwrap().nodes.get(&id).filter(|node| node.reader.strong_count() == 0)?.key;
        if distant::holds(key) {
            return None; // there are few readers, and they must come back
        }
        let fd = open(Name::new(key, c"").ok()?.path(), libc::O_RDONLY | libc::O_NONBLOCK, 0).ok()?;
        let file = Arc::new(File::new(fd, id));
        self.shard(id).write().unwrap().nodes.get_mut(&id)?.reader = Arc::downgrade(&file);
        Some(file)
    }
}
