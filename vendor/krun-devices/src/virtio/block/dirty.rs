//! geckon: what macOS still keeps in memory of the disk, and how it gets to the drive.
//!
//! F_BARRIERFSYNC writes one piece after another, while drives are faster with many at once. So most of it is written
//! beforehand. The flush itself stays as it is and has the last word.

use std::cell::Cell;
use std::io;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use super::window::{PAGE, View};

/// Pages written since the last flush has begun.
pub struct Dirty {
    /// A bit for every page of the disk.
    pages: Box<[AtomicU64]>,
    /// A bit for every number above that isn't zero.
    parts: Box<[AtomicU64]>,
    size: AtomicUsize,
}

impl Dirty {
    pub fn new(size: u64) -> Self {
        let bits = |count: u64| (0..count.div_ceil(64)).map(|_| AtomicU64::new(0)).collect::<Box<[_]>>();
        let pages = bits(size.div_ceil(PAGE));
        Self {
            parts: bits(pages.len() as u64),
            pages,
            size: AtomicUsize::new(0),
        }
    }

    pub fn size(&self) -> usize {
        // For a moment less than nothing if somebody takes a page before it is counted.
        (self.size.load(Ordering::Relaxed) as isize).max(0) as usize
    }

    pub fn add(&self, offset: u64, length: usize) {
        if length == 0 {
            return;
        }
        let (first, last) = (offset / PAGE, (offset + length as u64 - 1) / PAGE);
        for part in first / 64..=last / 64 {
            let from = first.max(part * 64) % 64;
            let to = last.min(part * 64 + 63) % 64;
            let mask = u64::MAX << from & u64::MAX >> (63 - to);
            let new = mask & !self.pages[part as usize].fetch_or(mask, Ordering::AcqRel);
            if new != 0 {
                self.size.fetch_add(new.count_ones() as usize * PAGE as usize, Ordering::Relaxed);
            }
            // Also for a page that somebody else has set: they may not have come this far yet, and
            // the flush after this write would not find it.
            let (parts, bit) = (&self.parts[part as usize / 64], 1 << (part % 64));
            if parts.load(Ordering::Acquire) & bit == 0 {
                parts.fetch_or(bit, Ordering::Release);
            }
        }
    }

    /// Offsets and sizes of the pieces, a megabyte at most.
    pub fn take(&self) -> Vec<(u64, usize)> {
        let mut pieces = Vec::new();
        for (i, parts) in self.parts.iter().enumerate() {
            let mut parts = parts.swap(0, Ordering::Acquire);
            while parts != 0 {
                let part = i * 64 + parts.trailing_zeros() as usize;
                parts &= parts - 1;
                let mut pages = self.pages[part].swap(0, Ordering::AcqRel);
                self.size.fetch_sub(pages.count_ones() as usize * PAGE as usize, Ordering::Relaxed);
                while pages != 0 {
                    let from = pages.trailing_zeros();
                    let count = (pages >> from).trailing_ones();
                    pieces.push(((part as u64 * 64 + u64::from(from)) * PAGE, count as usize * PAGE as usize));
                    pages &= !(u64::MAX >> (64 - count) << from);
                }
            }
        }
        pieces
    }
}

/// So many pieces go to the drive at once. It works on many at the same time, but whoever else on this Mac needs it should
/// not have to wait for thousands.
const AT_ONCE: usize = 512;

/// Pieces on their way to the drive.
pub struct Cleaning {
    /// Addresses in this process.
    pieces: Cell<Vec<(u64, usize)>>,
}

/// Starts writing the pieces, all of them at once: this takes half the time of one after another.
fn start(pieces: &[(u64, usize)]) -> io::Result<()> {
    for &(address, size) in pieces {
        if unsafe { libc::msync(address as *mut _, size, libc::MS_ASYNC) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Whether macOS has nothing left to write there. msync() keeps quiet about errors, and a page that the drive has not
/// taken, because it is full or broken, just stays dirty.
pub(super) fn is_clean(address: u64, size: usize) -> bool {
    const DIRTY: libc::c_int = libc::MINCORE_MODIFIED | libc::MINCORE_MODIFIED_OTHER;
    let mut pages = vec![0; size.div_ceil(4096)]; // the smallest page macOS has
    let known = unsafe { libc::mincore(address as *const _, size, pages.as_mut_ptr()) } == 0;
    known && pages.iter().all(|&page| libc::c_int::from(page) & DIRTY == 0)
}

/// Waits until the drive has a piece, whoever has begun to write it. False if it hasn't got all of it. A page that the
/// guest has written again meanwhile is dirty too, that's what the second try is for.
fn clean(address: u64, size: usize) -> io::Result<bool> {
    for _ in 0..2 {
        if unsafe { libc::msync(address as *mut _, size, libc::MS_SYNC) } != 0 {
            return Err(io::Error::last_os_error());
        }
        if is_clean(address, size) {
            return Ok(true);
        }
    }
    Ok(false)
}

impl Cleaning {
    /// Starts it. What lies past the window is left to the flush.
    pub fn new(view: &View, mut pieces: Vec<(u64, usize)>) -> io::Result<Self> {
        pieces.retain(|&(offset, length)| view.covers(offset, length));
        for piece in &mut pieces {
            piece.0 = view.address(piece.0);
        }
        start(&pieces[..pieces.len().min(AT_ONCE)])?;
        Ok(Self { pieces: Cell::new(pieces) })
    }

    /// Whether the drive has everything. If not, only a flush of the image itself can say why. The next time there is
    /// nothing left to wait for.
    pub fn finish(&self) -> io::Result<bool> {
        let mut all = true;
        for (i, pieces) in self.pieces.take().chunks(AT_ONCE).enumerate() {
            if i > 0 {
                start(pieces)?;
            }
            for &(address, size) in pieces {
                all &= clean(address, size)?;
            }
        }
        Ok(all)
    }
}

#[cfg(test)]
mod tests {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::FileExt;
    use std::ptr;
    use std::sync::Mutex;
    use std::thread;
    use std::time::{Duration, Instant};

    use super::*;

    #[test]
    fn counts_every_page_once() {
        let dirty = Dirty::new(1 << 30);
        for _ in 0..3 {
            dirty.add(PAGE - 1, 2); // the first two pages
            dirty.add((1 << 20) - PAGE, 3 << 20); // over the borders of three parts
            dirty.add((1 << 30) - 512, 512); // the very last page
            dirty.add(0, 0);
        }
        assert_eq!(dirty.size(), (3 << 20) + 3 * PAGE as usize);
        let mb = 1 << 20;
        let pieces = [
            (0, 2 * PAGE as usize),
            (mb - PAGE, PAGE as usize),
            (mb, mb as usize),
            (2 * mb, mb as usize),
            (3 * mb, (mb - PAGE) as usize),
            ((1 << 30) - PAGE, PAGE as usize),
        ];
        assert_eq!(dirty.take(), pieces);
        assert_eq!((dirty.size(), dirty.take()), (0, Vec::new()));
    }

    /// Many write to one page. Whoever flushes after its own write has to find the page, unless
    /// another flush has taken it since: then that one has written it to the drive.
    #[test]
    fn a_flush_finds_every_write_before_it() {
        let (dirty, flushing) = (Dirty::new(1 << 30), Mutex::new(()));
        // How many writes the page has seen, and how many of them the drive has.
        let (page, drive) = (AtomicU64::new(0), AtomicU64::new(0));
        let end = Instant::now() + Duration::from_secs(2);
        let write = || {
            let number = page.fetch_add(1, Ordering::SeqCst) + 1;
            dirty.add(512, 512);
            number
        };
        // More threads than processors, so that macOS now and then stops one inside `add`.
        thread::scope(|s| {
            for _ in 0..24 {
                s.spawn(|| while Instant::now() < end { write(); });
            }
            for _ in 0..4 {
                s.spawn(|| {
                    while Instant::now() < end {
                        let number = write();
                        let _turn = flushing.lock().unwrap();
                        if !dirty.take().is_empty() {
                            drive.store(page.load(Ordering::SeqCst), Ordering::SeqCst);
                        }
                        let kept = drive.load(Ordering::SeqCst);
                        assert!(kept >= number, "write {number} is confirmed, the drive has {kept}");
                    }
                });
            }
        });
    }

    #[test]
    fn leaves_what_the_window_does_not_reach() {
        let (view, page) = (View::new(1 << 40, 10 * PAGE), PAGE as usize);
        let clean = |pieces| Cleaning::new(&view, pieces)?.finish();
        assert!(clean(vec![(9 * PAGE, 2 * page), (10 * PAGE, page)]).unwrap()); // nothing to do
        clean(vec![(9 * PAGE, page), (10 * PAGE, page)]).unwrap_err(); // nothing is mapped there
    }

    /// More than go at once. macOS counts a page as written only when the drive has it.
    #[test]
    fn nothing_stays_dirty() {
        const COUNT: usize = AT_ONCE * 5 / 2;
        let (file, page) = (tempfile::tempfile().unwrap(), PAGE as usize);
        let size = 2 * COUNT * page;
        file.set_len(size as u64).unwrap();
        let map = unsafe { libc::mmap(ptr::null_mut(), size, libc::PROT_READ, libc::MAP_SHARED, file.as_raw_fd(), 0) };
        assert_ne!(map, libc::MAP_FAILED);
        let dirty = || {
            let mut pages = vec![0; size / 4096];
            assert_eq!(unsafe { libc::mincore(map, size, pages.as_mut_ptr()) }, 0);
            pages.iter().filter(|&&page| page & libc::MINCORE_MODIFIED as libc::c_char != 0).count()
        };
        let view = View::new(map as u64, size as u64);
        for round in 1..=3 {
            let pieces = (0..COUNT).map(|i| ((2 * i * page) as u64, page)).collect::<Vec<_>>();
            for &(at, length) in &pieces {
                file.write_all_at(&vec![round; length], at).unwrap();
            }
            let before = dirty();
            let cleaning = Cleaning::new(&view, pieces).unwrap();
            assert!(cleaning.finish().unwrap());
            assert_eq!(dirty(), 0, "of {before}");
            assert!(before >= COUNT / 2, "only {before} were dirty, this shows nothing");
            assert!(cleaning.finish().unwrap(), "once more, with nothing to do");
        }
        unsafe { libc::munmap(map, size) };
    }
}
