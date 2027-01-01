//! geckon: the disk image in memory, read-only: in the guest's and in our own. Reads copy
//! straight from the page cache of the host, the small ones without a request to the device.
//! Writes don't come this way, and neither does what lies past the window on a very big disk. On a chip
//! with few address bits the guest sees only the beginning of the disk, the rest is copied from our own memory.

use std::arch::global_asm;
use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Once, OnceLock};
use std::time::{Duration, Instant};

use hvf::bindings::{HV_MEMORY_READ, HV_SUCCESS, hv_vm_map, hv_vm_unmap};
use vm_memory::GuestRegionMmap;

use crate::virtio::{VirtioShmRegion, device::DeviceShm};

/// Address space for the window. libkrun reserves it only for file systems, so one of them
/// leaves it here.
static SPACE: Mutex<Option<DeviceShm>> = Mutex::new(None);

pub fn offer(space: Arc<GuestRegionMmap>) {
    *SPACE.lock().unwrap() = Some(space.into());
}

pub(super) struct Window {
    space: DeviceShm,
    /// All of the image in our own memory if the guest sees only its beginning, see LITTLE.
    whole: Option<(u64, usize)>,
}

impl Window {
    /// None if there is no space, or it was left for a bigger disk than this one of `size` bytes, or
    /// macOS refuses.
    pub fn open(disk: &File, size: u64) -> Option<Self> {
        let mut space = SPACE.lock().unwrap();
        if space.as_ref()?.region.size as u64 > size {
            return None;
        }
        let mut window = Self { space: space.take()?, whole: None };
        match window.map(disk) {
            Ok(()) => {
                if super::LITTLE.load(Ordering::Relaxed) && (window.region().size as u64) < size {
                    window.whole = all_of(disk, size as usize);
                }
                Some(window)
            }
            Err(e) => {
                error!("no window for the disk: {e}");
                None
            }
        }
    }

    pub fn region(&self) -> &VirtioShmRegion {
        &self.space.region
    }

    /// Where the image is in our memory, and how much of it.
    pub fn view(&self) -> (u64, usize) {
        self.whole.unwrap_or((self.region().host_addr, self.region().size))
    }

    fn map(&self, disk: &File) -> io::Result<()> {
        let VirtioShmRegion {
            host_addr,
            guest_addr,
            size,
        } = self.space.region;
        let host = host_addr as *mut libc::c_void;
        // The hypervisor holds on to what was mapped before, so it has to let go of it first.
        unsafe {
            if hv_vm_unmap(guest_addr, size) != HV_SUCCESS {
                return Err(io::Error::other("hv_vm_unmap"));
            }
            let flags = libc::MAP_SHARED | libc::MAP_FIXED;
            let fd = disk.as_raw_fd();
            if libc::mmap(host, size, libc::PROT_READ, flags, fd, 0) == libc::MAP_FAILED {
                return Err(io::Error::last_os_error());
            }
            if hv_vm_map(host.cast(), guest_addr, size, HV_MEMORY_READ.into()) != HV_SUCCESS {
                return Err(io::Error::other("hv_vm_map"));
            }
        }
        Ok(())
    }
}

fn all_of(disk: &File, size: usize) -> Option<(u64, usize)> {
    let base = unsafe { libc::mmap(std::ptr::null_mut(), size, libc::PROT_READ, libc::MAP_SHARED, disk.as_raw_fd(), 0) };
    (base != libc::MAP_FAILED).then_some((base as u64, size))
}

/// The size of a page on the host.
pub(super) const PAGE: u64 = 16 << 10;
/// Time is checked after so many bytes.
const STEP: usize = 64 << 10;
/// Copying that many takes a few microseconds, reading them from the drive a hundred.
const TOO_LONG: Duration = Duration::from_micros(50);

/// The image in the memory of this process. Copying from here is four times faster than pread,
/// but only while the data is in the page cache: a page fault is a slow way to read the drive.
pub(super) struct View {
    base: u64,
    size: u64,
    /// A bit for every page that has been in the cache, as far as we know. macOS doesn't tell when
    /// it drops pages, copies that take too long do.
    known: Box<[AtomicU64]>,
    /// Grows with slow copies, falls with quick ones.
    doubt: AtomicU64,
}

impl View {
    pub fn new(base: u64, size: u64) -> Self {
        catch_bus_errors();
        let words = vec![0u64; size.div_ceil(PAGE * 64) as usize].into_boxed_slice();
        // Untouched zeros take no memory, collecting atomics would touch them.
        let known = unsafe { Box::from_raw(Box::into_raw(words) as *mut [AtomicU64]) };
        Self { base, size, known, doubt: AtomicU64::new(0) }
    }

    /// Where the window ends.
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Whether the window reaches that far.
    pub fn covers(&self, offset: u64, length: usize) -> bool {
        offset + length as u64 <= self.size
    }

    /// Whether the data can be copied without waiting for the drive.
    pub fn ready(&self, offset: u64, length: usize) -> bool {
        if !self.covers(offset, length) {
            return false;
        }
        if self.knows(offset, length) {
            return true;
        }
        let (first, last) = (offset / PAGE, (offset + length as u64 - 1) / PAGE);
        // Asking about every page takes as long as reading them.
        let mut some = vec![first, first.midpoint(last), last];
        some.dedup();
        if !some.into_iter().all(|page| self.in_cache(page)) {
            return false;
        }
        if first != last {
            // Maps them all at once, a page fault for each takes three times longer.
            let size = (last - first + 1) * PAGE;
            unsafe { libc::madvise(self.page(first), size as usize, libc::MADV_WILLNEED) };
        }
        self.learn(offset, length);
        true
    }

    /// Where a place of the disk is in this process.
    pub fn address(&self, offset: u64) -> u64 {
        self.base + offset
    }

    /// Whether the page with this byte is in the page cache.
    pub fn has(&self, offset: u64) -> bool {
        self.covers(offset, 1) && (self.knows(offset, 1) || self.in_cache(offset / PAGE))
    }

    pub fn learn(&self, offset: u64, length: usize) {
        if !self.covers(offset, length) {
            return;
        }
        for (word, bits) in self.words(offset, length) {
            if word.load(Ordering::Relaxed) & bits != bits {
                word.fetch_or(bits, Ordering::Relaxed);
            }
        }
    }

    /// False if some of the data has to be read from the drive.
    pub fn copy(&self, offset: u64, data: &[libc::iovec]) -> bool {
        let mut from = (self.base + offset) as *const u8;
        let (mut start, mut copied) = (Instant::now(), 0);
        for place in data {
            let mut to = place.iov_base.cast::<u8>();
            let mut left = place.iov_len;
            while left > 0 {
                let size = left.min(STEP);
                if copied + size > STEP {
                    if self.slow(start) && !self.in_cache((from as u64 - self.base) / PAGE) {
                        self.forget();
                        return false;
                    }
                    (start, copied) = (Instant::now(), 0);
                }
                if !unsafe { geckon_copy(to, from, size) } {
                    self.forget();
                    return false;
                }
                unsafe { (to, from) = (to.add(size), from.add(size)) };
                left -= size;
                copied += size;
            }
        }
        self.slow(start);
        true
    }

    /// One slow copy means nothing, macOS may have been busy. If they are not rare, it has dropped
    /// something from the cache, there is no telling what.
    fn slow(&self, start: Instant) -> bool {
        let slow = start.elapsed() > TOO_LONG;
        match self.doubt.load(Ordering::Relaxed) {
            0 if !slow => {}
            doubt if !slow => self.doubt.store(doubt - 1, Ordering::Relaxed),
            doubt if doubt < 64 => self.doubt.store(doubt + 16, Ordering::Relaxed),
            _ => {
                self.doubt.store(0, Ordering::Relaxed);
                self.forget();
            }
        }
        slow
    }

    fn knows(&self, offset: u64, length: usize) -> bool {
        self.words(offset, length).all(|(word, bits)| word.load(Ordering::Relaxed) & bits == bits)
    }

    fn forget(&self) {
        for word in &self.known {
            if word.load(Ordering::Relaxed) != 0 {
                word.store(0, Ordering::Relaxed);
            }
        }
    }

    fn words(&self, offset: u64, length: usize) -> impl Iterator<Item = (&AtomicU64, u64)> {
        let (first, last) = (offset / PAGE, (offset + length as u64 - 1) / PAGE);
        (first / 64..=last / 64).map(move |word| {
            let from = first.max(word * 64) % 64;
            let to = last.min(word * 64 + 63) % 64;
            (&self.known[word as usize], u64::MAX << from & u64::MAX >> (63 - to))
        })
    }

    fn page(&self, number: u64) -> *mut libc::c_void {
        (self.base + number * PAGE) as *mut libc::c_void
    }

    fn in_cache(&self, page: u64) -> bool {
        let mut state = 0;
        let result = unsafe { libc::mincore(self.page(page), PAGE as usize, &mut state) };
        result == 0 && state & libc::MINCORE_INCORE as libc::c_char != 0
    }
}

// Copies past the caches: the source is rarely there, and the destination needn't be read first.
// Returns false if the source cannot be read.
global_asm!(
    ".globl _geckon_copy, _geckon_copy_failed",
    ".p2align 4",
    "_geckon_copy:",
    "subs x2, x2, #64",
    "b.lo 2f",
    "1:",
    "ldnp q0, q1, [x1]",
    "ldnp q2, q3, [x1, #32]",
    "stnp q0, q1, [x0]",
    "stnp q2, q3, [x0, #32]",
    "add x0, x0, #64",
    "add x1, x1, #64",
    "subs x2, x2, #64",
    "b.hs 1b",
    "2:",
    "adds x2, x2, #64",
    "b.eq 4f",
    "3:",
    "ldrb w3, [x1], #1",
    "strb w3, [x0], #1",
    "subs x2, x2, #1",
    "b.ne 3b",
    "4:",
    "mov w0, #1",
    "ret",
    "_geckon_copy_failed:",
    "mov w0, #0",
    "ret",
);

unsafe extern "C" {
    fn geckon_copy(to: *mut u8, from: *const u8, size: usize) -> bool;
    fn geckon_copy_failed();
}

static OTHERS: OnceLock<libc::sigaction> = OnceLock::new();

/// macOS sends SIGBUS if it cannot read a mapped file. For our copy that is an error like any other.
fn catch_bus_errors() {
    extern "C" fn handle(_: i32, _: *mut libc::siginfo_t, context: *mut libc::c_void) {
        unsafe {
            let state = &mut (*(*context.cast::<libc::ucontext_t>()).uc_mcontext).__ss;
            let failed = geckon_copy_failed as *const () as u64;
            if (geckon_copy as *const () as u64..failed).contains(&state.__pc) {
                state.__pc = failed;
            } else if let Some(others) = OTHERS.get() {
                // It comes again when this returns.
                libc::sigaction(libc::SIGBUS, others, std::ptr::null_mut());
            }
        }
    }
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        let mut old = std::mem::zeroed();
        if libc::sigaction(libc::SIGBUS, std::ptr::null(), &mut old) != 0 {
            return;
        }
        let _ = OTHERS.set(old);
        let mut new: libc::sigaction = std::mem::zeroed();
        new.sa_sigaction = handle as *const () as usize;
        new.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
        libc::sigaction(libc::SIGBUS, &new, std::ptr::null_mut());
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(size: u64) -> (File, View) {
        let file = tempfile::tempfile().unwrap();
        let data: Vec<u8> = (0..size).map(|at| (at / 7) as u8).collect();
        std::os::unix::fs::FileExt::write_all_at(&file, &data, 0).unwrap();
        let (kind, fd) = (libc::MAP_SHARED, file.as_raw_fd());
        let base = unsafe { libc::mmap(std::ptr::null_mut(), size as usize, libc::PROT_READ, kind, fd, 0) };
        assert_ne!(base, libc::MAP_FAILED);
        (file, View::new(base as u64, size))
    }

    fn read(view: &View, offset: u64, parts: &[usize]) -> Option<Vec<u8>> {
        let mut data = vec![0u8; parts.iter().sum()];
        let mut at = data.as_mut_ptr();
        let mut places = Vec::new();
        for &size in parts {
            places.push(libc::iovec { iov_base: at.cast(), iov_len: size });
            at = unsafe { at.add(size) };
        }
        view.copy(offset, &places).then_some(data)
    }

    #[test]
    fn copies_any_pieces() {
        let (_file, view) = view(1 << 20);
        for (offset, parts) in [(0, vec![1 << 20]), (512, vec![512, 4096, 200_000]), (3, vec![1, 63, 64, 65])] {
            let length = parts.iter().sum::<usize>();
            let expected: Vec<u8> = (offset..offset + length as u64).map(|at| (at / 7) as u8).collect();
            assert!(view.ready(offset, length));
            assert!(read(&view, offset, &parts).unwrap() == expected);
        }
    }

    #[test]
    fn ends_before_a_very_big_disk() {
        let (_file, whole) = view(20 * PAGE);
        let part = View::new(whole.base, 10 * PAGE);
        assert!(part.ready(9 * PAGE, PAGE as usize) && part.has(10 * PAGE - 1));
        for (offset, length) in [(9 * PAGE, PAGE as usize + 1), (10 * PAGE, 512), (1 << 60, PAGE as usize)] {
            part.learn(offset, length);
            assert!(!part.ready(offset, length) && !part.has(offset + length as u64 - 1));
        }
    }

    #[test]
    fn survives_unreadable_pages() {
        let (file, view) = view(1 << 20);
        assert!(view.ready(0, 1 << 20));
        file.set_len(PAGE).unwrap();
        assert!(read(&view, 0, &[1 << 20]).is_none());
        assert!(!view.knows(0, 1));
        assert!(read(&view, 0, &[PAGE as usize]).is_some());
    }

    #[test]
    fn remembers_whole_pages() {
        let (_file, view) = view(200 * PAGE);
        view.learn(60 * PAGE + 5, 10 * PAGE as usize);
        assert!(view.knows(60 * PAGE, 11 * PAGE as usize));
        assert!(!view.knows(59 * PAGE, 2 * PAGE as usize));
        assert!(!view.knows(70 * PAGE, 2 * PAGE as usize));
        view.learn(0, 200 * PAGE as usize);
        assert!(view.knows(0, 200 * PAGE as usize));
        view.forget();
        assert!(!view.knows(63 * PAGE, 1));
    }
}
