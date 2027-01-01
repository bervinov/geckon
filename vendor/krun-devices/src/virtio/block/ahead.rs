//! geckon: places on the drive for what the guest is going to write next.
//!
//! What nobody has written yet is a hole in the image. macOS finds a place for a page there when it goes to the drive, and
//! the flush after that takes a transaction of APFS: 600 us instead of 40. Files grow, so the next write mostly goes right
//! behind this one. That's why a part of the hole gets its places together with the page before it.

use std::arch::asm;
use std::collections::VecDeque;
use std::fs::File;
use std::io;
use std::mem;
use std::os::fd::AsRawFd;
use std::ptr;

use super::window::PAGE;

/// The first part behind a page, and twice as much every time the guest has filled one. So never more than twice as much
/// as it has written there stays empty.
const FIRST: u64 = 2 * PAGE;
const MOST: u64 = 1 << 20;
/// A flush of more pieces takes its time anyway, and a part behind each of them would take much of the drive.
const FEW: usize = 16;
/// So many files can grow at the same time.
const PARTS: usize = 32;
/// With less left the Mac needs it for something better.
const SPARE: u64 = 1 << 30;

/// Where the last parts end, and how big they were meant to be.
#[derive(Default)]
pub struct Ahead(VecDeque<(u64, u64)>);

impl Ahead {
    /// Adds parts of the holes behind the pieces, none of them past `size`. Nothing changes there, but they have to get to
    /// the drive together with the pieces: for the guest these are zeroes, and after a power cut a place without data
    /// could have anything.
    pub fn extend(&mut self, file: &File, size: u64, pieces: &mut Vec<(u64, usize)>) {
        if pieces.len() > FEW {
            return;
        }
        let mut start = 0;
        for i in 0..pieces.len() {
            let (offset, end) = (pieces[i].0, pieces[i].0 + pieces[i].1 as u64);
            if i == 0 || pieces[i - 1].0 + pieces[i - 1].1 as u64 != offset {
                start = offset;
            }
            if pieces.get(i + 1).is_none_or(|next| next.0 != end)
                && let Some(part) = self.part(file, size, start, end)
            {
                pieces.push(part);
            }
        }
    }

    /// Takes a part behind what goes from `start` to `end`.
    fn part(&mut self, file: &File, size: u64, start: u64, end: u64) -> Option<(u64, usize)> {
        let rest = size.saturating_sub(end) / PAGE * PAGE;
        let hole = hole(file, end, rest.min(MOST)).filter(|_| room(file).is_some_and(|left| left > SPARE))?;
        let before = self.0.iter().position(|&(place, _)| (start..=end).contains(&place));
        let before = before.and_then(|i| self.0.remove(i));
        let part = before.map_or(FIRST, |(_, part)| 2 * part).min(MOST);
        let length = part.min(hole.next_multiple_of(PAGE));
        // If it doesn't work, the next write only takes longer.
        touch(file, end, length as usize).ok()?;
        self.0.truncate(PARTS - 1);
        self.0.push_front((end + length, part));
        Some((end, length as usize))
    }
}

/// How far the hole at this place goes, `length` at most. None if the drive has a place for it.
fn hole(file: &File, offset: u64, length: u64) -> Option<u64> {
    if length == 0 {
        return None;
    }
    let mut place: libc::log2phys = unsafe { mem::zeroed() };
    (place.l2p_devoffset, place.l2p_contigbytes) = (offset as i64, length as i64);
    let known = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_LOG2PHYS_EXT, &mut place) } == 0;
    (known && place.l2p_devoffset == -1 && place.l2p_contigbytes > 0).then_some(place.l2p_contigbytes as u64)
}

/// How much is left on the drive of the image.
pub fn room(file: &File) -> Option<u64> {
    let mut volume: libc::statfs = unsafe { mem::zeroed() };
    let known = unsafe { libc::fstatfs(file.as_raw_fd(), &mut volume) } == 0;
    known.then(|| volume.f_bavail.saturating_mul(volume.f_bsize.into()))
}

/// Makes macOS write these pages to the drive. The guest may be writing there at this very moment, so it has to be a change
/// that changes nothing: one instruction that sets none of the bits of a byte.
fn touch(file: &File, offset: u64, length: usize) -> io::Result<()> {
    let access = libc::PROT_READ | libc::PROT_WRITE;
    let fd = file.as_raw_fd();
    let map = unsafe { libc::mmap(ptr::null_mut(), length, access, libc::MAP_SHARED, fd, offset as i64) };
    if map == libc::MAP_FAILED {
        return Err(io::Error::last_os_error());
    }
    for page in (0..length).step_by(PAGE as usize) {
        unsafe { asm!("stsetb wzr, [{}]", in(reg) map.byte_add(page), options(nostack, preserves_flags)) };
    }
    unsafe { libc::munmap(map, length) };
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::FileExt;
    use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
    use std::thread;
    use std::time::{Duration, Instant};

    use super::*;

    const DISK: u64 = 64 << 20;

    /// macOS fills small gaps with zeroes, but only behind the furthest place that was ever written. So that one goes first,
    /// past the disk.
    fn image() -> File {
        let file = tempfile::tempfile().unwrap();
        file.write_all_at(&[0; 4096], DISK).unwrap();
        file.sync_all().unwrap();
        file
    }

    /// Writes some pages and flushes them. Returns the part that was added, in pages.
    fn write(ahead: &mut Ahead, file: &File, page: u64, count: u64) -> Option<(u64, u64)> {
        file.write_all_at(&vec![7; (count * PAGE) as usize], page * PAGE).unwrap();
        let mut pieces = vec![(page * PAGE, (count * PAGE) as usize)];
        ahead.extend(file, DISK, &mut pieces);
        file.sync_all().unwrap();
        pieces.get(1).map(|&(offset, length)| (offset / PAGE, length as u64 / PAGE))
    }

    #[test]
    fn a_growing_file_has_a_place_for_the_next_write() {
        let (file, mut ahead) = (image(), Ahead::default());
        let (mut page, mut parts) = (0, Vec::new());
        for _ in 0..2000 {
            assert_eq!(hole(&file, page * PAGE, PAGE).is_some(), page == 0, "page {page}");
            if let Some((start, count)) = write(&mut ahead, &file, page, 1) {
                assert_eq!(start, page + 1);
                parts.push(count);
            }
            page += 1;
        }
        // They fill a hole of 2000 pages.
        assert_eq!(parts[..8], [2, 4, 8, 16, 32, 64, 64, 64], "{parts:?}");
        // Nothing but places: the rest is as empty as before.
        let mut rest = vec![1; (64 * PAGE) as usize];
        file.read_exact_at(&mut rest, page * PAGE).unwrap();
        assert!(rest.iter().all(|&byte| byte == 0));
    }

    #[test]
    fn takes_only_what_is_free() {
        let (file, mut ahead) = (image(), Ahead::default());
        let last = DISK / PAGE - 1;
        file.write_all_at(&[1; PAGE as usize], 9 * PAGE).unwrap();
        file.sync_all().unwrap();
        assert_eq!(write(&mut ahead, &file, 0, 1), Some((1, 2)));
        assert_eq!(write(&mut ahead, &file, 1, 1), None, "there is a place already");
        assert_eq!(write(&mut ahead, &file, 2, 1), Some((3, 4)), "the end of the part");
        assert_eq!(write(&mut ahead, &file, 3, 4), Some((7, 2)), "the hole ends there");
        assert_eq!(write(&mut ahead, &file, 7, 2), None);
        assert_eq!(write(&mut ahead, &file, 9, 1), Some((10, 16)), "over the end of a part");
        assert_eq!(write(&mut ahead, &file, last - 1, 1), Some((last, 1)), "the disk ends there");
        assert_eq!(write(&mut ahead, &file, last, 1), None);
        assert_eq!(write(&mut ahead, &file, 1000, 1), Some((1001, 2)), "another file");
        // Nor does what is between two pieces belong to the second one.
        let mut pieces = vec![(900 * PAGE, PAGE as usize), (1200 * PAGE, PAGE as usize)];
        ahead.extend(&file, DISK, &mut pieces);
        assert_eq!(pieces[2..], [(901 * PAGE, 2 * PAGE as usize), (1201 * PAGE, 2 * PAGE as usize)]);

        let many = (0..=FEW as u64).map(|i| ((1100 + 3 * i) * PAGE, PAGE as usize)).collect::<Vec<_>>();
        let mut pieces = many.clone();
        ahead.extend(&file, DISK, &mut pieces);
        assert_eq!(pieces, many, "a big flush");
        pieces.pop();
        ahead.extend(&file, DISK, &mut pieces);
        assert_eq!(pieces.len(), 2 * FEW);
        // Two pieces in a row are one, it doesn't end between them.
        let mut pieces = vec![(1500 * PAGE, PAGE as usize), (1501 * PAGE, PAGE as usize)];
        ahead.extend(&file, DISK, &mut pieces);
        assert_eq!(pieces[2..], [(1502 * PAGE, 2 * PAGE as usize)]);
    }

    /// The guest writes to a page while it gets its place. Whoever put back the byte it has read would sometimes bring back
    /// the one before.
    #[test]
    fn takes_nothing_back() {
        let (file, stop) = (image(), AtomicBool::new(false));
        let access = libc::PROT_READ | libc::PROT_WRITE;
        let map = unsafe { libc::mmap(ptr::null_mut(), PAGE as usize, access, libc::MAP_SHARED, file.as_raw_fd(), 0) };
        assert_ne!(map, libc::MAP_FAILED);
        let byte = unsafe { AtomicU8::from_ptr(map.cast()) };
        let lost = thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    while !stop.load(Ordering::Relaxed) {
                        touch(&file, 0, PAGE as usize).unwrap();
                    }
                });
            }
            let end = Instant::now() + Duration::from_secs(1);
            let (mut count, mut lost) = (0u8, false);
            while !lost && Instant::now() < end {
                lost = byte.fetch_add(1, Ordering::Relaxed) != count;
                count = count.wrapping_add(1);
            }
            stop.store(true, Ordering::Relaxed);
            lost
        });
        unsafe { libc::munmap(map, PAGE as usize) };
        assert!(!lost, "a write is gone");
    }
}
