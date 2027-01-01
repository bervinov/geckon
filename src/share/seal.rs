//! A seal: has anybody but us changed the contents of the file?
//!
//! After every write the file has a new time, and Linux cannot tell from it whose edit it was. So it threw the whole file out of
//! memory and read from the Mac what it had just written itself. But APFS counts how many times the contents of a file were
//! changed, and we count how many times we changed them. As long as the difference is the same, there were no edits by others.
//! Linux gets it with the attributes of the file, see GECKON_ATTR_SEALED in the driver, and while it is the same, the memory stays.
//!
//! Mistakes are allowed in one direction only: a needless difference costs a needless reading, but a missed edit cannot be seen.
//! So we count only writes that succeeded completely, and after the others the difference jumps.

use super::*;

/// How many writes of ours have ended, in all files together.
static ENDED: AtomicU64 = AtomicU64::new(0);

/// How many times we have changed the contents of the file.
#[derive(Default)]
pub(super) struct Own {
    began: AtomicU32,
    ended: AtomicU32,
    /// What `ENDED` was after the last of them.
    last: AtomicU64,
    /// Changes when the count is lost. It is never the same twice.
    chapter: AtomicU32,
}

impl Own {
    /// A count for another file of the Mac under the same number.
    pub(super) fn renewed() -> Own {
        let own = Own::default();
        own.next_chapter();
        own
    }

    fn next_chapter(&self) {
        static CHAPTERS: AtomicU32 = AtomicU32::new(0);
        self.chapter.store(CHAPTERS.fetch_add(1, SeqCst) + 1, SeqCst);
    }

    pub(super) fn begin(&self) {
        self.began.fetch_add(1, SeqCst);
    }

    /// `whole`: exactly as much was written as was asked. Then the count of macOS has grown by one.
    pub(super) fn end(&self, whole: bool) {
        if !whole {
            self.next_chapter();
        }
        self.last.fetch_max(ENDED.fetch_add(1, SeqCst) + 1, SeqCst);
        self.ended.fetch_add(1, SeqCst);
    }

    /// A number that changes at every edit by others. `count` is the count of macOS, taken after `since`. None: while it was taken,
    /// we were writing ourselves, and it is unknown whether the write got into it.
    pub(super) fn seal(&self, count: u32, since: u64) -> Option<u32> {
        const APART: u32 = 0x9e37_79b1; // so that neighboring chapters do not meet
        let ended = self.ended.load(SeqCst); // before the others: what began later we see from them
        let (began, last) = (self.began.load(SeqCst), self.last.load(SeqCst));
        let base = self.chapter.load(SeqCst).wrapping_mul(APART);
        (began == ended && last <= since).then(|| count.wrapping_sub(ended).wrapping_add(base))
    }
}

/// A mark of time for `Own::seal`, it is taken before the count of macOS.
pub(super) fn now() -> u64 {
    ENDED.load(SeqCst)
}

/// What we know about a file and its seal, 0 instead of it means "unknown". `own`: our own writes to it, if there were any.
pub(super) fn look(place: &Place, own: Option<&Arc<Own>>) -> Res<(stat, u32)> {
    // Linux writes one file in turn, and a write lasts microseconds. To wait is cheaper than to read the file anew.
    for _ in 0..8 {
        let since = now();
        let Some((st, count)) = place.counted() else { break };
        if let Some(seal) = own.map_or(Some(count), |own| own.seal(count, since)) {
            return Ok((st, seal));
        }
        std::hint::spin_loop();
    }
    Ok((place.stat()?, 0))
}

/// Does macOS count writes as we think, one for each? It promises less: that the count grows.
pub(super) static EXACT: LazyLock<bool> = LazyLock::new(|| {
    let path = std::env::temp_dir().join(format!("geckon-seal-{}", std::process::id()));
    let Ok(path) = CString::new(path.as_os_str().as_bytes()) else { return false };
    let Ok(fd) = open(&path, libc::O_RDWR | libc::O_CREAT | libc::O_EXCL, 0o600) else { return false };
    // SAFETY: the path ends with a zero. The name is not needed any more, and the file itself lives while it is open.
    unsafe { libc::unlink(path.as_ptr()) };
    let file = File::new(fd, 0);
    let count = || Place::File(&file).counted().map(|(_, count)| count);
    let Some(first) = count() else { return false };
    let text = [0u8; 6000];
    let piece = |size: usize| iovec { iov_base: text.as_ptr().cast_mut().cast(), iov_len: size };
    (1..=40u32).all(|turn| {
        let pieces = [piece(turn as usize), piece(4096), piece(turn as usize * 100)];
        let size: usize = pieces.iter().map(|piece| piece.iov_len).sum();
        let (fd, offset) = (file.fd.as_raw_fd(), i64::from(turn % 7) * 1000);
        // SAFETY: the descriptor is open while `file` lives, and each piece lies in `text` completely.
        let written = unsafe { libc::pwritev(fd, pieces.as_ptr(), pieces.len() as c_int, offset) };
        written == size as isize && count() == Some(first.wrapping_add(turn))
    })
});

impl Share {
    /// We have not written to this file yet.
    pub(super) fn untouched(&self, id: u64) -> bool {
        self.shard(id).read().unwrap().nodes.get(&id).is_some_and(|node| node.own.is_none())
    }

    /// The count of our writes to a file: it begins when the file is first opened for writing. None: there is nothing to compare on this disk.
    pub(super) fn own(&self, id: u64) -> Option<Arc<Own>> {
        if !self.counted {
            return None;
        }
        let shard = &mut *self.shard(id).write().unwrap();
        let node = shard.nodes.get_mut(&id).filter(|node| node.key.dev == self.dev)?;
        Some(node.own.get_or_insert_default().clone())
    }
}

/// Can the disk count edits? We have checked only APFS, others may mean something else by this number.
pub(super) fn counts(root: &CStr) -> bool {
    // SAFETY: a structure of numbers, zeros are fine for it.
    let mut st: libc::statfs = unsafe { zeroed() };
    // SAFETY: the path ends with a zero, macOS writes into `st`.
    let known = unsafe { libc::statfs(root.as_ptr(), &mut st) } == 0;
    known && st.f_fstypename.iter().zip(b"apfs\0").all(|(&a, &b)| a as u8 == b) && *EXACT
}
