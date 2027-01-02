//! A model of the guest's driver with all the ways to go wrong, against a real file.

use super::*;
use crate::virtio::VirtioDevice;
use crate::virtio::block::{Block, DiskFormat, SyncMode};
use crate::virtio::device::{InterruptHandler, InterruptType};
use crate::virtio::queue::tests::VirtQueue;
use imago::{DynStorage, FormatAccess, Storage, StorageOpenOptions};
use std::os::unix::fs::{FileExt, MetadataExt};
use std::sync::RwLock;
use utils::eventfd::EventFd;
use vm_memory::{Bytes, GuestAddress};

// Block needs it, and otherwise only the program itself is linked with it.
#[link(name = "Hypervisor", kind = "framework")]
unsafe extern "C" {}

const DISK: usize = 32 << 20;
/// Place for the ring of one queue in the guest's memory.
const RING: u64 = 0x4000;
const SLOTS: usize = 24;
const SEGMENTS: usize = 8;
const DATA: u64 = 1 << 20;
const BUFFER: usize = 2 << 20;

#[derive(Default)]
struct Line {
    raised: Mutex<u64>,
    wake: Condvar,
}
impl InterruptHandler for Line {
    fn try_signal(&self, _: InterruptType) -> Result<(), crate::Error> {
        *self.raised.lock().unwrap() += 1;
        self.wake.notify_all();
        Ok(())
    }
}

struct Rig {
    mem: GuestMemoryMmap,
    line: Arc<Line>,
    file: File,
    _dir: tempfile::TempDir,
    path: std::path::PathBuf,
}

fn rig() -> Rig {
    rig_of(DISK as u64)
}

fn rig_of(size: u64) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("disk");
    let file = File::options().read(true).write(true).create(true).truncate(true).open(&path).unwrap();
    file.set_len(size).unwrap();
    let mem = GuestMemoryMmap::from_ranges(&[(GuestAddress(0), DATA as usize + SLOTS * BUFFER)]).unwrap();
    Rig { mem, line: Arc::default(), file, _dir: dir, path }
}

fn direct(rig: &Rig, queues: Vec<Queue>, window: bool) -> Direct {
    let window = window.then(|| unsafe {
        libc::mmap(std::ptr::null_mut(), DISK, libc::PROT_READ, libc::MAP_SHARED, rig.file.as_raw_fd(), 0) as u64
    });
    direct_at(rig, queues, window, CacheType::Writeback)
}

fn direct_at(rig: &Rig, queues: Vec<Queue>, window: Option<u64>, cache: CacheType) -> Direct {
    let storage: Box<dyn DynStorage> = Box::new(
        imago::file::File::open(StorageOpenOptions::new().write(true).relaxed_sync(true).filename(&rig.path)).unwrap(),
    );
    let image: FormatAccess<Box<dyn DynStorage>> =
        FormatAccess::new(imago::raw::Raw::<Box<dyn DynStorage>>::open_image(storage, true).unwrap());
    let mut disk = DiskProperties::new(Arc::new(RwLock::new(image)), vec![7; 20], cache).unwrap();
    disk.barrier = rig.file.try_clone().ok();
    let (file, interrupt) = (rig.file.try_clone().unwrap(), InterruptTransport::from_handler(rig.line.clone()));
    // The window ends in the middle of a page, like the disk may.
    let window = window.map(|base| (base, DISK * 5 / 8 + 512));
    Direct::new(with_events(queues), interrupt, rig.mem.clone(), disk, file, window, Aside::open(&rig.path)).unwrap()
}

fn with_events(queues: Vec<Queue>) -> Vec<DeviceQueue> {
    queues.into_iter().map(|queue| DeviceQueue::new(queue, Arc::new(EventFd::new(0).unwrap()))).collect()
}

fn header(rig: &Rig, slot: usize, kind: u32, sector: u64, priority: u32) {
    let at = GuestAddress(0x10000 + slot as u64 * 256);
    rig.mem.write_obj(kind, at).unwrap();
    rig.mem.write_obj(priority, GuestAddress(at.0 + 4)).unwrap();
    rig.mem.write_obj(sector, GuestAddress(at.0 + 8)).unwrap();
    rig.mem.write_obj(0xffu8, GuestAddress(at.0 + 128)).unwrap();
}

fn random(state: &mut u64) -> usize {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    (*state >> 11) as usize
}

/// A driver that behaves like virtio_blk.c: callbacks off, kick, collect, callbacks on, sleep until an interrupt.
/// It has a queue, a part of the disk and some buffers of its own. Returns what must be on that part.
fn driver(
    rig: &Rig,
    ring: &VirtQueue,
    action: Arc<dyn BusWriteAction>,
    k: usize,
    of: usize,
    over: &AtomicBool,
) -> Vec<u8> {
    let (part, slots) = (DISK / of, SLOTS / of);
    let (start, first_slot) = (k * part, k * slots);
    let mut state = 12345 + 777 * k as u64;
    let mut model = vec![0u8; part];
    // slot: (kind, offset, length) or free
    let mut busy: Vec<Option<(u32, usize, usize)>> = vec![None; slots];
    let (mut avail, mut seen, mut kicked) = (0u16, 0u16, 0u16);
    while !over.load(Ordering::Relaxed) || busy.iter().any(Option::is_some) {
        let more = !over.load(Ordering::Relaxed);
        for _ in 0..random(&mut state) % 12 {
            let Some(slot) = busy.iter().position(Option::is_none).filter(|_| more) else { break };
            let pages =
                if random(&mut state) % 3 == 0 { 1 + random(&mut state) % 512 } else { 1 + random(&mut state) % 16 };
            let sectors = pages * if random(&mut state) % 4 == 0 { 1 } else { 8 };
            let first = random(&mut state) % (part / 512 - sectors + 1);
            let kind = match random(&mut state) % 16 {
                0..=6 => VIRTIO_BLK_T_OUT,
                7 => VIRTIO_BLK_T_FLUSH,
                8 => VIRTIO_BLK_T_WRITE_ZEROES,
                _ => VIRTIO_BLK_T_IN,
            };
            let (offset, length) = if kind == VIRTIO_BLK_T_FLUSH { (0, 0) } else { (first * 512, sectors * 512) };
            // Linux may send overlapping requests too, but then their order means nothing.
            let clash = |r: &(u32, usize, usize)| {
                r.1 < offset + length && offset < r.1 + r.2 && !(r.0 == VIRTIO_BLK_T_IN && kind == VIRTIO_BLK_T_IN)
            };
            if busy.iter().flatten().any(clash) {
                continue;
            }
            let mut priority = random(&mut state) as u32 & (WAITED_FOR | NO_HURRY);
            if kind == VIRTIO_BLK_T_OUT && random(&mut state) % 4 == 0 {
                priority |= DURABLE;
            }
            let sector = (start / 512 + first) as u64;
            let barrier = if priority & DURABLE != 0 && random(&mut state) % 2 == 0 { VIRTIO_BLK_T_BARRIER } else { 0 };
            let place = if kind == VIRTIO_BLK_T_WRITE_ZEROES { 0 } else { sector };
            header(rig, first_slot + slot, kind | barrier, place, priority);
            let buffer = DATA + ((first_slot + slot) * BUFFER) as u64;
            let base = slot * (SEGMENTS + 2);
            let descriptor = |i: usize| &ring.dtable[base + i];
            descriptor(0).set(0x10000 + (first_slot + slot) as u64 * 256, 16, 1, base as u16 + 1);
            let mut at = 1;
            if kind == VIRTIO_BLK_T_WRITE_ZEROES {
                rig.mem.write_obj(sector, GuestAddress(buffer)).unwrap();
                rig.mem.write_obj(sectors as u32, GuestAddress(buffer + 8)).unwrap();
                rig.mem.write_obj(random(&mut state) as u32 & 1, GuestAddress(buffer + 12)).unwrap();
                descriptor(1).set(buffer, 16, 1, base as u16 + 2);
                at = 2;
            } else if length > 0 {
                if kind == VIRTIO_BLK_T_OUT {
                    let mut data = vec![0u8; length];
                    for piece in data.chunks_mut(8) {
                        let value = (random(&mut state) as u64).to_le_bytes();
                        piece.copy_from_slice(&value[..piece.len()]);
                    }
                    rig.mem.write_slice(&data, GuestAddress(buffer)).unwrap();
                    model[offset..offset + length].copy_from_slice(&data);
                } else {
                    rig.mem.write_slice(&vec![0xa5; length], GuestAddress(buffer)).unwrap();
                }
                let mut from = 0;
                while from < length {
                    let size = if at == SEGMENTS {
                        length - from
                    } else {
                        (1 + random(&mut state) % (length - from).div_ceil(512)) * 512
                    }
                    .min(length - from);
                    descriptor(at).set(
                        buffer + from as u64,
                        size as u32,
                        if kind == VIRTIO_BLK_T_IN { 3 } else { 1 },
                        (base + at + 1) as u16,
                    );
                    from += size;
                    at += 1;
                }
            }
            if kind == VIRTIO_BLK_T_WRITE_ZEROES {
                model[offset..offset + length].fill(0);
            }
            descriptor(at).set(0x10000 + (first_slot + slot) as u64 * 256 + 128, 1, 2, 0);
            ring.avail.ring[avail as usize % 256].set(base as u16);
            avail = avail.wrapping_add(1);
            busy[slot] = Some((kind, offset, length));
        }
        std::sync::atomic::fence(Ordering::SeqCst);
        ring.avail.idx.set(avail);
        ring.avail.event.set(seen.wrapping_sub(1)); // virtqueue_disable_cb
        std::sync::atomic::fence(Ordering::SeqCst);
        let event = ring.used.event.get();
        if avail.wrapping_sub(event).wrapping_sub(1) < avail.wrapping_sub(kicked) {
            action.execute();
        }
        kicked = avail;
        let mut sleeping = false;
        loop {
            let raised = *rig.line.raised.lock().unwrap();
            // virtqueue_enable_cb
            ring.avail.event.set(seen);
            std::sync::atomic::fence(Ordering::SeqCst);
            let ready = ring.used.idx.get();
            if ready == seen {
                let full = busy.iter().all(Option::is_some) || !more && busy.iter().any(Option::is_some);
                if !(full || sleeping || busy.iter().any(Option::is_some) && random(&mut state) % 4 == 0) {
                    break;
                }
                sleeping = true;
                let lock = rig.line.raised.lock().unwrap();
                let (lock, result) =
                    rig.line.wake.wait_timeout_while(lock, Duration::from_secs(10), |now| *now == raised).unwrap();
                drop(lock);
                assert!(
                    !result.timed_out(),
                    "lost interrupt: used {} seen {seen}, waiting for {busy:?}",
                    ring.used.idx.get()
                );
                continue;
            }
            std::sync::atomic::fence(Ordering::SeqCst);
            while seen != ready {
                let used = ring.used.ring[seen as usize % 256].get();
                seen = seen.wrapping_add(1);
                let slot = used.id as usize / (SEGMENTS + 2);
                let (kind, offset, length) = busy[slot].take().expect("a request returned twice");
                let status: u8 =
                    rig.mem.read_obj(GuestAddress(0x10000 + (first_slot + slot) as u64 * 256 + 128)).unwrap();
                assert_eq!(status, 0, "request {kind} at {offset}+{length}");
                if kind == VIRTIO_BLK_T_IN {
                    assert_eq!(used.len as usize, length + 1, "length of the read at {offset}+{length}");
                    let mut data = vec![0u8; length];
                    rig.mem.read_slice(&mut data, GuestAddress(DATA + ((first_slot + slot) * BUFFER) as u64)).unwrap();
                    assert!(data == model[offset..offset + length], "wrong data at {offset}+{length}");
                }
            }
            break;
        }
    }
    model
}

fn traffic(queues: usize, window: bool) {
    traffic_during(&rig(), queues, window, |_| thread::sleep(Duration::from_secs(1)));
}

/// Returns what is on the disk after that.
fn traffic_during(rig: &Rig, queues: usize, window: bool, what: impl FnOnce(&Disk) + Send) -> Vec<u8> {
    let rings: Vec<_> = (0..queues as u64).map(|k| VirtQueue::new(GuestAddress(k * RING), &rig.mem, 256)).collect();
    let ready = rings
        .iter()
        .map(|ring| {
            let mut queue = ring.create_queue();
            queue.set_event_idx(true);
            queue
        })
        .collect();
    let disk = direct(rig, ready, window);
    let over = AtomicBool::new(false);
    let model: Vec<u8> = thread::scope(|scope| {
        scope.spawn(|| {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| what(&disk.disk)));
            over.store(true, Ordering::Relaxed);
            result.unwrap();
        });
        let over = &over;
        let drivers: Vec<_> = (0..queues)
            .map(|k| {
                let (mem, action) = (rig.mem.clone(), disk.action(k as u32).unwrap());
                scope.spawn(move || {
                    driver(rig, &VirtQueue::new(GuestAddress(k as u64 * RING), &mem, 256), action, k, queues, over)
                })
            })
            .collect();
        drivers.into_iter().flat_map(|driver| driver.join().unwrap()).collect()
    });
    drop(disk);
    let mut data = vec![0u8; DISK];
    rig.file.read_exact_at(&mut data, 0).unwrap();
    assert!(data == model, "the image differs from the model");
    model
}

/// Only one queue can show that an interrupt got lost, others would cover for it.
#[test]
fn mixed_traffic() {
    traffic(1, true);
}
#[test]
fn mixed_traffic_no_window() {
    traffic(1, false);
}
#[test]
fn mixed_traffic_queues() {
    traffic(4, true);
}

/// A queue with one request of any shape.
fn ring<'a>(rig: &'a Rig, descriptors: &[(u64, u32, u16, u16)], head: u16) -> (VirtQueue<'a>, Queue) {
    let ring = VirtQueue::new(GuestAddress(0), &rig.mem, 256);
    for (i, d) in descriptors.iter().enumerate() {
        ring.dtable[i].set(d.0, d.1, d.2, d.3);
    }
    ring.avail.idx.set(0);
    ring.used.idx.set(0);
    ring.avail.ring[0].set(head);
    ring.avail.idx.set(1);
    let mut queue = ring.create_queue();
    queue.set_event_idx(true);
    (ring, queue)
}

/// Returns the status, None if the queue got nothing back.
fn one(rig: &Rig, descriptors: &[(u64, u32, u16, u16)], head: u16) -> Option<u8> {
    let (ring, queue) = ring(rig, descriptors, head);
    let disk = direct(rig, vec![queue], true);
    let action = disk.action(0).unwrap();
    let (send, done) = std::sync::mpsc::channel();
    thread::spawn(move || {
        action.execute();
        let _ = send.send(());
    });
    if done.recv_timeout(Duration::from_secs(3)).is_err() {
        std::mem::forget(disk);
        panic!("execute() doesn't return");
    }
    drop(disk);
    if ring.used.idx.get() == 0 {
        return None;
    }
    Some(rig.mem.read_obj(GuestAddress(0x10000 + 128)).unwrap())
}

/// How many of eight who ask at the same time hear about a failure.
fn failures(disk: &Disk) -> usize {
    thread::scope(|scope| {
        let asks = [(); 8].map(|()| scope.spawn(|| disk.flush(true).is_err()));
        asks.into_iter().map(|ask| ask.join().unwrap()).filter(|&failed| failed).count()
    })
}

/// macOS tells about an error once, and the next flush succeeds without the data. So after the
/// first failure nobody may hear that something is safe, whoever asks and however often.
#[test]
fn failed_barrier_is_final() {
    let rig = rig();
    for (asked, whole) in [(false, false), (true, false), (false, true), (true, true)] {
        let direct = direct(&rig, Vec::new(), true);
        let disk = &direct.disk;
        assert_eq!(failures(disk), 0, "nothing is broken yet");
        // Pipes have no barriers. The files are back before the next flush, so that one would succeed.
        let (pipe, _) = std::io::pipe().unwrap();
        let barriers = [disk.properties.barrier.as_ref().unwrap(), &disk.aside.as_ref().unwrap().near];
        let kept = barriers.map(|file| file.try_clone().unwrap());
        for file in barriers {
            assert!(unsafe { libc::dup2(pipe.as_raw_fd(), file.as_raw_fd()) } >= 0);
        }
        disk.whole.store(whole, Ordering::Relaxed);
        assert!(disk.flush(asked).is_err(), "a barrier in a pipe, whole: {whole}");
        for (file, kept) in barriers.into_iter().zip(&kept) {
            assert!(unsafe { libc::dup2(kept.as_raw_fd(), file.as_raw_fd()) } >= 0);
        }
        assert_eq!(failures(disk), 8, "after a failure, asked: {asked}, whole: {whole}");
        assert_eq!(failures(disk), 8, "after a failure once more, asked: {asked}, whole: {whole}");
    }
}

/// Whether a flush goes without a barrier on the image itself: a broken one tells.
fn short(disk: &Disk) -> bool {
    let barrier = disk.properties.barrier.as_ref().unwrap();
    let kept = barrier.try_clone().unwrap();
    let (pipe, _) = std::io::pipe().unwrap();
    assert!(unsafe { libc::dup2(pipe.as_raw_fd(), barrier.as_raw_fd()) } >= 0);
    let result = disk.flush(true);
    assert!(unsafe { libc::dup2(kept.as_raw_fd(), barrier.as_raw_fd()) } >= 0);
    disk.properties.broken.store(false, Ordering::SeqCst);
    result.is_ok()
}

#[test]
fn only_known_places_go_the_short_way() {
    let rig = rig();
    let direct = direct(&rig, Vec::new(), true);
    let disk = &direct.disk;
    let page = [7u8; 4096];
    let write = |offset| {
        disk.write(&[iovec { iov_base: page.as_ptr() as *mut _, iov_len: page.len() }], offset).unwrap();
    };
    assert!(!short(disk), "the first one: nobody knows what an earlier run has left in memory");
    assert!(short(disk), "nothing is new");
    write(0);
    write(5 * PAGE);
    assert!(short(disk));
    // The window ends before the disk does.
    write(DISK as u64 - PAGE);
    assert!(!short(disk), "past the window");
    assert!(!disk.whole.load(Ordering::Relaxed));
    // The small write before the barrier fails at once.
    let last = &disk.aside.as_ref().unwrap().last.file;
    let (kept, (pipe, _)) = (last.try_clone().unwrap(), std::io::pipe().unwrap());
    assert!(unsafe { libc::dup2(pipe.as_raw_fd(), last.as_raw_fd()) } >= 0);
    assert!(!short(disk), "the barrier may be left out");
    assert!(unsafe { libc::dup2(kept.as_raw_fd(), last.as_raw_fd()) } >= 0);
    assert!(short(disk));
}

/// A page in a hole takes a part of the hole behind it as well, see ahead.rs.
#[test]
fn a_flush_takes_places_for_the_next_write() {
    let rig = rig();
    // Otherwise macOS fills the gap before the first write with zeroes, see image() in ahead.rs. It has to be there already:
    // of two new pages macOS starts with the nearer one.
    rig.file.write_all_at(&[0; 4096], DISK as u64 - 4096).unwrap();
    rig.file.sync_all().unwrap();
    let direct = direct(&rig, Vec::new(), true);
    let disk = &direct.disk;
    disk.flush(true).unwrap();
    let (page, place) = ([7; PAGE as usize], || rig.file.metadata().unwrap().blocks() * 512);
    let takes = |number: u64| {
        let before = place();
        let data = iovec { iov_base: page.as_ptr() as *mut _, iov_len: page.len() };
        disk.write(&[data], PLACE + number * PAGE).unwrap();
        assert!(short(disk));
        (place() - before) / PAGE
    };
    assert_eq!([0, 1, 2, 3, 4, 5, 6, 7].map(takes), [3, 0, 4, 0, 0, 0, 8, 0]);
}

/// Whatever the guest does with the disk, after a flush macOS has nothing of it left to write. The data would not tell:
/// a file is read from the same memory.
#[test]
fn a_flush_leaves_nothing_behind() {
    let rig = rig();
    let (ring, queue) = ring(&rig, &ONE_WRITE, 0);
    ring.avail.idx.set(0);
    let direct = direct(&rig, vec![queue], true);
    let action = direct.action(0).unwrap();
    let end = direct.disk.view.as_ref().map(|_| DISK as u64 * 5 / 8).unwrap(); // of the window
    let map = unsafe { libc::mmap(ptr::null_mut(), DISK, libc::PROT_READ, libc::MAP_SHARED, rig.file.as_raw_fd(), 0) };
    assert_ne!(map, libc::MAP_FAILED);
    let dirty = || {
        let mut pages = vec![0; DISK / 4096];
        assert_eq!(unsafe { libc::mincore(map, DISK, pages.as_mut_ptr()) }, 0);
        pages.iter().filter(|&&page| page & libc::MINCORE_MODIFIED as libc::c_char != 0).count()
    };
    let flush = |what: &str| {
        assert_eq!(send_one(&rig, &*action, &ring, VIRTIO_BLK_T_FLUSH, 0), 0);
        assert_eq!(dirty(), 0, "after {what} and a flush");
    };
    flush("nothing");
    let (mut seen, places) = (0, [0, 5 * PAGE + 4096, PLACE, end - 4096, end, end + PAGE, DISK as u64 - 4096]);
    for round in 1..=3u8 {
        for place in places {
            assert_eq!(send(&rig, action.clone(), &ring, &[(place, round)]), [0]);
            seen += usize::from(dirty() > 0);
            flush(&format!("a write at {place:#x}"));
            assert!(!direct.disk.whole.load(Ordering::Relaxed));
        }
        // All of them at once, enough for the helpers.
        assert_eq!(send(&rig, action.clone(), &ring, &places.map(|place| (place, 100 + round))), [0; 7]);
        flush("writes everywhere");
        for (kind, flags) in [(VIRTIO_BLK_T_WRITE_ZEROES, 0), (VIRTIO_BLK_T_WRITE_ZEROES, 1), (VIRTIO_BLK_T_DISCARD, 0)] {
            for place in places {
                assert_eq!(send(&rig, action.clone(), &ring, &[(place, round)]), [0]);
                rig.mem.write_obj([place / 512, 4096 / 512 | flags << 32], GuestAddress(DATA)).unwrap();
                assert_eq!(send_one(&rig, &*action, &ring, kind, 0), 0);
                // Zeroes may have been written past the list of changed pages. And nobody cares what a power cut leaves
                // of a discarded place.
                assert_eq!(direct.disk.whole.load(Ordering::Relaxed), kind != VIRTIO_BLK_T_DISCARD);
                flush(&format!("a request {kind} with {flags} at {place:#x}"));
            }
        }
    }
    assert!(seen > 0, "a write goes to the memory first, or this shows nothing");
}

#[test]
fn failed_msync_is_final() {
    let rig = rig();
    // The longer way does it itself only if there are many.
    for (pieces, whole) in [(1, false), (2 * PIECES as u64, false), (2 * PIECES as u64, true)] {
        // Nothing is ever mapped there. The pieces are written only once, so the next flush would succeed.
        let direct = direct_at(&rig, Vec::new(), Some(PAGE), CacheType::Writeback);
        direct.disk.whole.store(whole, Ordering::Relaxed);
        (0..pieces).for_each(|i| write(&direct.disk, 7, 2 * i * PAGE));
        assert_eq!(failures(&direct.disk), 8, "{pieces} pieces, whole: {whole}");
        assert_eq!(failures(&direct.disk), 8, "once more");
    }
}

/// A small drive for what the drive of this Mac must not be asked for.
struct Drive {
    dir: tempfile::TempDir,
}

impl Drive {
    fn new(system: &str, size: &str) -> Self {
        let drive = Self { dir: tempfile::tempdir().unwrap() };
        let args = ["create", "-size", size, "-fs", system, "-volname", "geckon-test", "-layout", "NONE"];
        drive.hdiutil(&args, &drive.image());
        drive.attached()
    }

    /// What the drive would have if the power went off now.
    fn after_a_cut(&self) -> Self {
        let cut = Self { dir: tempfile::tempdir().unwrap() };
        std::fs::copy(self.image(), cut.image()).unwrap();
        cut.attached()
    }

    fn attached(self) -> Self {
        let place = self.place();
        std::fs::create_dir(&place).unwrap();
        self.hdiutil(&["attach", "-nobrowse", "-noverify", "-mountpoint", place.to_str().unwrap()], &self.image());
        self
    }

    fn image(&self) -> std::path::PathBuf {
        self.dir.path().join("drive.dmg")
    }

    fn place(&self) -> std::path::PathBuf {
        self.dir.path().join("at")
    }

    /// A disk of the guest there. It begins with a megabyte of ones, the rest is a hole.
    fn rig(&self) -> Rig {
        let path = self.place().join("disk");
        let file = File::options().read(true).write(true).create_new(true).open(&path).unwrap();
        file.set_len(DISK as u64).unwrap();
        file.write_all_at(&[1; 1 << 20], 0).unwrap();
        file.sync_all().unwrap();
        let mem = GuestMemoryMmap::from_ranges(&[(GuestAddress(0), DATA as usize + SLOTS * BUFFER)]).unwrap();
        Rig { mem, line: Arc::default(), file, _dir: tempfile::tempdir().unwrap(), path }
    }

    /// Like a snapshot of Time Machine: whatever changes in the disk needs a new block after that.
    fn copy(&self, rig: &Rig) {
        let copy = self.place().join("copy");
        let _ = std::fs::remove_file(&copy);
        std::fs::copy(&rig.path, copy).unwrap();
    }

    fn hdiutil(&self, args: &[&str], what: &std::path::Path) {
        let done = std::process::Command::new("hdiutil").args(args).arg("-quiet").arg(what).status().unwrap();
        assert!(done.success(), "hdiutil {args:?}");
    }

    /// Leaves no place for a single block.
    fn fill(&self) {
        let file = File::create(self.place().join("filler")).unwrap();
        let most = ahead::room(&file).unwrap().saturating_sub(4 << 20);
        let (fst_flags, fst_posmode, fst_length) = (libc::F_ALLOCATEALL, libc::F_PEOFPOSMODE, most as i64);
        let mut place = libc::fstore_t { fst_flags, fst_posmode, fst_offset: 0, fst_length, fst_bytesalloc: 0 };
        unsafe { libc::fcntl(file.as_raw_fd(), libc::F_PREALLOCATE, &mut place) };
        file.set_len(most).unwrap();
        let (mut step, mut size) = (1 << 20, most);
        while step >= 4096 {
            match file.write_all_at(&vec![1; step], size).and_then(|()| file.sync_all()) {
                Ok(()) => size += step as u64,
                Err(_) => step /= 2,
            }
        }
    }

    fn free(&self) {
        std::fs::remove_file(self.place().join("filler")).unwrap();
    }
}

impl Drop for Drive {
    fn drop(&mut self) {
        self.hdiutil(&["detach", "-force"], &self.place());
    }
}

fn write(disk: &Disk, byte: u8, place: u64) {
    let block = [byte; 4096];
    disk.write(&[iovec { iov_base: block.as_ptr() as *mut _, iov_len: block.len() }], place).unwrap();
}

/// The blocks of the image also belong to a copy of it or to a snapshot of Time Machine, so what the guest writes needs
/// new ones, and the drive of the Mac is full. macOS finds that out only when it writes the page: msync() says nothing.
/// After that it keeps the page and tells the same to every flush, until there is room and the drive has all of them.
#[test]
fn a_full_drive_loses_nothing() {
    const PAGES: u64 = 40;
    for whole in [true, false] {
        let drive = Drive::new("APFS", "20m");
        let rig = drive.rig();
        let direct = direct(&rig, Vec::new(), true);
        assert!(direct.disk.aside.is_some() && direct.disk.flush(true).is_ok());
        drive.copy(&rig);
        drive.fill();
        direct.disk.whole.store(whole, Ordering::Relaxed);
        for round in 2..5 {
            (0..PAGES).for_each(|page| write(&direct.disk, round, page * PAGE)); // macOS has it in memory only
            assert_eq!(failures(&direct.disk), 8, "not all of it has reached the drive, whole: {whole}");
            assert!(direct.disk.stuck.load(Ordering::Relaxed));
        }
        drive.free();
        let begin = Instant::now();
        while direct.disk.flush(true).is_err() {
            assert!(begin.elapsed() < Duration::from_secs(5), "there is room again");
            thread::sleep(Duration::from_millis(10)); // the blocks come back a little later
        }
        assert!(!direct.disk.stuck.load(Ordering::Relaxed));
        let cut = drive.after_a_cut();
        let disk = std::fs::read(cut.place().join("disk")).unwrap();
        let there = (0..PAGES as usize).filter(|page| disk[page * PAGE as usize..][..4096] == [4; 4096]);
        assert_eq!(there.count(), PAGES as usize, "after a power cut, whole: {whole}");
    }
}

/// Sends requests to a disk and looks what becomes of them.
struct Guest<'a> {
    rig: &'a Rig,
    ring: VirtQueue<'a>,
    direct: Direct,
    sent: u16,
}

impl<'a> Guest<'a> {
    fn new(rig: &'a Rig, cache: CacheType) -> Self {
        let ring = VirtQueue::new(GuestAddress(0), &rig.mem, 256);
        let mut queue = ring.create_queue();
        queue.set_event_idx(true);
        let window = unsafe {
            libc::mmap(ptr::null_mut(), DISK, libc::PROT_READ, libc::MAP_SHARED, rig.file.as_raw_fd(), 0) as u64
        };
        let direct = direct_at(rig, vec![queue], Some(window).filter(|_| cache == CacheType::Writeback), cache);
        Self { rig, ring, direct, sent: 0 }
    }

    /// Returns the number of the request. All the data is of this one byte.
    fn send(&mut self, kind: u32, priority: u32, place: u64, length: usize, byte: u8) -> usize {
        let slot = self.sent as usize;
        header(self.rig, slot, kind, place / 512, priority);
        let (first, data) = (3 * slot, DATA + (slot * BUFFER) as u64);
        let mut list = vec![(0x10000 + slot as u64 * 256, 16, 1)];
        if kind == VIRTIO_BLK_T_DISCARD {
            self.rig.mem.write_obj([place / 512, length as u64 / 512], GuestAddress(data)).unwrap();
            list.push((data, 16, 1));
        } else if length > 0 {
            self.rig.mem.write_slice(&vec![byte; length], GuestAddress(data)).unwrap();
            list.push((data, length as u32, if kind == VIRTIO_BLK_T_IN { 3 } else { 1 }));
        }
        list.push((0x10080 + slot as u64 * 256, 1, 2));
        for (i, &(address, length, flags)) in list.iter().enumerate() {
            self.ring.dtable[first + i].set(address, length, flags, (first + i + 1) as u16);
        }
        self.ring.avail.ring[slot].set(first as u16);
        self.sent += 1;
        self.ring.avail.idx.set(self.sent);
        self.direct.action(0).unwrap().execute();
        slot
    }

    fn write(&mut self, place: u64, length: usize, byte: u8) -> usize {
        self.send(VIRTIO_BLK_T_OUT, 0, place, length, byte)
    }

    /// 0xff: it still waits.
    fn answers(&self, slots: &[usize]) -> Vec<u8> {
        slots.iter().map(|&slot| self.rig.mem.read_obj(GuestAddress(0x10080 + slot as u64 * 256)).unwrap()).collect()
    }

    /// Waits until all of them have got their answers.
    fn finished(&self, slots: &[usize]) -> Vec<u8> {
        let begin = Instant::now();
        while self.answers(slots).contains(&0xff) && begin.elapsed() < Duration::from_secs(5) {
            thread::sleep(Duration::from_millis(1));
        }
        self.answers(slots)
    }

    fn has(&self, place: u64, length: usize, byte: u8) -> bool {
        let mut data = vec![!byte; length];
        self.rig.file.read_exact_at(&mut data, place).unwrap();
        data.iter().all(|&found| found == byte)
    }
}

/// An error would turn the file system of the guest read-only until the next start. So whatever needs a new place waits
/// until there is one, and the rest goes on as if nothing had happened.
#[test]
fn a_full_mac_makes_the_guest_wait() {
    const FAR: u64 = 4 << 20;
    let drive = Drive::new("APFS", "160m");
    let rig = drive.rig();
    let mut guest = Guest::new(&rig, CacheType::Writeback);
    let flushed = guest.send(VIRTIO_BLK_T_FLUSH, 0, 0, 0, 0);
    assert_eq!(guest.finished(&[flushed]), [0]);
    drive.fill();
    let last = VIRTIO_BLK_T_OUT | VIRTIO_BLK_T_BARRIER;
    let waiting = [
        guest.write(FAR, 4096, 2),
        guest.write(2 * FAR, 4 * SPLIT, 3), // two threads take a half each
        guest.write(3 * FAR + 512, 1024, 4),
        guest.send(VIRTIO_BLK_T_OUT, DURABLE, 4 * FAR, 4096, 5),
        guest.send(last, JOURNAL, 5 * FAR, 4096, 6),
    ];
    let going = [
        guest.write(PAGE, 4096, 7),
        guest.send(VIRTIO_BLK_T_IN, 0, 0, 4096, 0),
        guest.send(VIRTIO_BLK_T_IN, WAITED_FOR, 2 * PAGE, 4096, 0),
        guest.send(VIRTIO_BLK_T_FLUSH, 0, 0, 0, 0),
        guest.send(VIRTIO_BLK_T_OUT, DURABLE, 3 * PAGE, 4096, 8),
    ];
    assert_eq!(guest.finished(&going), [0; 5], "these don't need a new place");
    thread::sleep(LOOK);
    let discard = guest.send(VIRTIO_BLK_T_DISCARD, 0, 512 << 10, 256 << 10, 0);
    assert_eq!(guest.finished(&[discard]), [0]);
    thread::sleep(2 * LOOK);
    assert_eq!(guest.answers(&waiting), [0xff; 5], "the others do, and what little gets free is for the Mac itself");
    assert!(guest.direct.disk.properties.check().is_ok());
    drive.free();
    assert_eq!(guest.finished(&waiting), [0; 5], "there is room again");
    for (place, length, byte) in
        [(FAR, 4096, 2), (2 * FAR, 4 * SPLIT, 3), (3 * FAR + 512, 1024, 4), (4 * FAR, 4096, 5), (5 * FAR, 4096, 6)]
    {
        assert!(guest.has(place, length, byte), "write number {byte}");
    }
    assert!(guest.has(PAGE, 4096, 7) && guest.has(3 * PAGE, 4096, 8) && guest.has(512 << 10, 256 << 10, 0));
    thread::sleep(3 * LOOK);
    assert!(!lock(&guest.direct.disk.waiting).watched, "nobody looks for room any more");

    drive.fill();
    let alone = [guest.write(6 * FAR, 4096, 9)];
    thread::sleep(2 * LOOK);
    assert_eq!(guest.answers(&alone), [0xff], "it happens again");
    drive.free();
    assert_eq!(guest.finished(&alone), [0], "nobody else has to wait for somebody to look");
}

/// macOS may take only the beginning and say how much, for example when the drive gets full on the way.
#[test]
fn the_rest_of_a_short_write_goes_behind_it() {
    unsafe extern "C" fn little(file: i32, parts: *const iovec, _: i32, place: i64) -> isize {
        unsafe { libc::pwrite(file, (*parts).iov_base, (*parts).iov_len.min(700), place) }
    }
    let rig = rig();
    let data: Vec<u8> = (0..9000u32).map(|i| (i ^ (i >> 8)) as u8).collect();
    let mut rest = &data[..];
    let parts = [1400, 1000, 1, 5000, 1599].map(|size| {
        let (part, after) = rest.split_at(size);
        rest = after;
        iovec { iov_base: part.as_ptr().cast_mut().cast(), iov_len: size }
    });
    direct(&rig, Vec::new(), true).disk.transfer(little, &parts, 512).unwrap();
    let mut disk = vec![1; 10000];
    rig.file.read_exact_at(&mut disk, 0).unwrap();
    assert!(disk == [&[0; 512][..], &data, &[0; 488]].concat());
}

/// All kinds of requests while the drive fills up and gets room again, over and over.
#[test]
fn mixed_traffic_on_a_full_mac() {
    // The first time the whole disk needs its places, and after a copy it needs new ones.
    for (shared, times) in [(false, 1), (true, 2)] {
        let drive = Drive::new("APFS", "220m");
        let rig = drive.rig();
        rig.file.write_all_at(&[0; 1 << 20], 0).unwrap();
        let begin = || {
            if shared {
                drive.copy(&rig);
            }
            drive.fill();
        };
        begin();
        let model = traffic_during(&rig, 4, true, |disk| {
            for time in 0..times {
                if time > 0 {
                    begin();
                }
                thread::sleep(2 * LOOK);
                assert!(!lock(&disk.waiting).list.is_empty(), "nothing waits, shared: {shared}, time {time}");
                drive.free();
                thread::sleep(2 * LOOK);
            }
        });
        // What the last flush had no room for is the matter of the next device.
        direct(&rig, Vec::new(), true).disk.flush(true).unwrap();
        let disk = std::fs::read(drive.after_a_cut().place().join("disk")).unwrap();
        assert!(disk == model, "after a power cut, shared: {shared}");
    }
}

/// Here macOS takes the writes, and only a flush finds out that there is no room for them. Until it has succeeded the
/// next ones wait too: they would fill the memory of the Mac, and it couldn't get rid of them.
#[test]
fn a_flush_waits_for_room_with_the_writes_after_it() {
    let drive = Drive::new("APFS", "160m");
    let rig = drive.rig();
    let mut guest = Guest::new(&rig, CacheType::Writeback);
    let flushed = guest.send(VIRTIO_BLK_T_FLUSH, 0, 0, 0, 0);
    assert_eq!(guest.finished(&[flushed]), [0]);
    drive.copy(&rig);
    drive.fill();
    let taken = guest.write(0, 1 << 20, 2);
    assert_eq!(guest.finished(&[taken]), [0]);
    let mut waiting = vec![guest.send(VIRTIO_BLK_T_FLUSH, 0, 0, 0, 0)];
    while !guest.direct.disk.stuck.load(Ordering::Relaxed) {
        thread::sleep(Duration::from_millis(1));
    }
    waiting.extend([guest.write(0, 4096, 3), guest.send(VIRTIO_BLK_T_FLUSH, 0, 0, 0, 0)]);
    let read = guest.send(VIRTIO_BLK_T_IN, 0, 0, 4096, 0);
    assert_eq!(guest.finished(&[read]), [0], "reads go on");
    thread::sleep(3 * LOOK);
    assert_eq!(guest.answers(&waiting), [0xff; 3]);
    drive.free();
    assert_eq!(guest.finished(&waiting), [0; 3], "there is room again");
    let flushed = guest.send(VIRTIO_BLK_T_FLUSH, 0, 0, 0, 0);
    assert_eq!(guest.finished(&[flushed]), [0]);
    let disk = std::fs::read(drive.after_a_cut().place().join("disk")).unwrap();
    assert!(disk[..4096] == [3; 4096] && disk[4096..1 << 20].iter().all(|&byte| byte == 2), "after a power cut");
}

/// When a lot has piled up, a flush begins although nobody has asked for it. Nobody will repeat it either.
#[test]
fn a_flush_of_its_own_accord_waits_for_room_too() {
    // A drive that has been full before may refuse the writes at once, so each case has a new one.
    for leaves in [false, true] {
        let drive = Drive::new("APFS", "160m");
        let rig = drive.rig();
        rig.file.write_all_at(&vec![1; 8 << 20], 0).unwrap();
        let mut guest = Guest::new(&rig, CacheType::Writeback);
        let disk = guest.direct.disk.clone();
        let become_true = |what: &dyn Fn() -> bool| {
            let begin = Instant::now();
            while !what() && begin.elapsed() < Duration::from_secs(5) {
                thread::sleep(Duration::from_millis(1));
            }
            what()
        };
        drive.copy(&rig);
        drive.fill();
        disk.careful.set(Duration::from_secs(60)); // now it takes 4 MB and not 1 GB
        let taken = [0, 1, 2].map(|k| guest.write(k * BUFFER as u64, BUFFER, 2));
        assert_eq!(guest.finished(&taken), [0; 3]);
        assert!(become_true(&|| disk.stuck.load(Ordering::Relaxed)), "it has found no room");
        thread::sleep(2 * LOOK);
        assert!(disk.unasked.load(Ordering::Relaxed), "and waits");
        if leaves {
            let begin = Instant::now();
            drop(guest.direct);
            assert!(begin.elapsed() < Duration::from_secs(5), "the guest leaves without it: {:?}", begin.elapsed());
        } else {
            drive.free();
            let over = || !disk.stuck.load(Ordering::Relaxed) && !disk.unasked.load(Ordering::Relaxed);
            assert!(become_true(&over), "there is room again");
        }
    }
}

/// The guest starts the device anew or leaves while the Mac is full.
#[test]
fn a_reset_does_not_wait_for_room() {
    let drive = Drive::new("APFS", "20m");
    let rig = drive.rig();
    let mut guest = Guest::new(&rig, CacheType::Writeback);
    drive.copy(&rig);
    drive.fill();
    let taken = guest.write(0, 1 << 20, 2);
    assert_eq!(guest.finished(&[taken]), [0]);
    let waiting = [
        guest.write(8 << 20, 4096, 3),
        guest.write(9 << 20, 4 * SPLIT, 4),
        guest.send(VIRTIO_BLK_T_FLUSH, 0, 0, 0, 0),
    ];
    thread::sleep(LOOK / 2);
    assert_eq!(guest.answers(&waiting), [0xff; 3]);
    let (disk, begin) = (guest.direct.disk.clone(), Instant::now());
    drop(guest.direct);
    assert!(begin.elapsed() < Duration::from_secs(5), "{:?}", begin.elapsed());
    let answers = waiting.map(|slot| rig.mem.read_obj::<u8>(GuestAddress(0x10080 + slot as u64 * 256)).unwrap());
    assert_eq!(answers, [1; 3]);
    assert!(disk.properties.check().is_ok(), "the next one may flush what this one has left");
}

/// Linux keeps in memory what it could not swap out, and must not wait for the Mac with that.
#[test]
fn swap_does_not_wait_for_room() {
    let drive = Drive::new("APFS", "20m");
    let rig = drive.rig();
    drive.fill();
    let mut guest = Guest::new(&rig, CacheType::Unsafe);
    let (inside, outside) = (guest.write(0, 4096, 2), guest.write(8 << 20, 4096, 3));
    assert_eq!(guest.finished(&[inside, outside]), [0, 1]);
}

/// After a snapshot the small write before the barrier needs a new block as well, and nobody tells that there is none.
#[test]
fn a_full_drive_does_not_take_the_small_write() {
    let drive = Drive::new("APFS", "20m");
    let rig = drive.rig();
    let direct = direct(&rig, Vec::new(), true);
    direct.disk.flush(true).unwrap();
    assert!(short(&direct.disk));
    let copy = std::ffi::CString::new(drive.place().join("copy").into_os_string().into_encoded_bytes()).unwrap();
    let last = direct.disk.aside.as_ref().unwrap().last.file.as_raw_fd();
    assert_eq!(unsafe { libc::fclonefileat(last, libc::AT_FDCWD, copy.as_ptr(), 0) }, 0);
    drive.fill();
    assert!(!short(&direct.disk), "the barrier may be left out");
    drive.free();
    let again = || {
        thread::sleep(Duration::from_millis(10)); // the blocks come back a little later
        short(&direct.disk)
    };
    assert!((0..500).any(|_| again()), "there is a place for it again");
}

/// macOS promises nothing about it, so a new version has to go through the cuts of the power first.
#[test]
fn the_short_way_needs_a_tried_macos() {
    let short = |asked, version| super::super::device::tried(asked, version);
    assert!(short(None, Some("27.0.1")));
    assert!(!short(None, Some("27.0.2")) && !short(None, Some("28.0")) && !short(None, None));
    assert!(short(Some("1"), Some("28.0")) && !short(Some("0"), Some("27.0.1")));
}

/// The variable is for a whole process, so this runs in one of its own for each value.
#[test]
fn the_short_way_can_be_switched() {
    let test = "virtio::block::direct::tests::the_short_way_can_be_switched";
    if let Ok(asked) = std::env::var("GECKON_NEAR") {
        assert_eq!(Aside::new(&rig().path).is_some(), asked == "1", "GECKON_NEAR={asked}");
        return;
    }
    for asked in ["0", "1"] {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        let output = child.args(["--exact", test]).env("GECKON_NEAR", asked).output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success() && text.contains("1 passed"), "{text}");
    }
}

/// A barrier on another file is tried out only where msync() and APFS work together, and only if both files are there.
#[test]
fn the_short_way_needs_apfs_and_one_drive() {
    let near = |drive: &Drive| {
        let path = drive.place().join("disk");
        File::create_new(&path).unwrap();
        let link = drive.dir.path().join("link"); // on the drive of the Mac
        std::os::unix::fs::symlink(&path, &link).unwrap();
        [Aside::open(&path).is_some(), Aside::open(&link).is_some()]
    };
    assert_eq!(near(&Drive::new("APFS", "20m")), [true, false]);
    assert_eq!(near(&Drive::new("HFS+", "20m")), [false, false]);
}

/// Another program flushes while a write of ours is on its way to the drive. Its barrier says nothing about our data,
/// but after it APFS takes ours for needless and leaves it out.
#[test]
fn a_barrier_of_another_program_is_not_enough() {
    const PIECE: usize = 256 << 10;
    /// APFS leaves a barrier out in less than a microsecond, a real one waits for the drive.
    const REAL: u64 = 5000;
    let (rig, other) = (rig(), rig());
    let direct = direct(&rig, Vec::new(), true);
    let (ours, theirs) = (direct.disk.aside.as_ref().unwrap(), Aside::open(&other.path).unwrap());
    let start = Instant::now();
    let now = || start.elapsed().as_nanos() as u64 + 1;
    let quickest = |what: &dyn Fn() -> u64| (0..200).map(|_| what()).min().unwrap();
    let small = quickest(&|| {
        let begin = now();
        assert!(ours.last.send());
        let end = now();
        while !ours.last.arrived() {
            assert!(now() < end + 1_000_000_000, "nobody has sent it to the drive");
        }
        end - begin
    });
    let order = || {
        let begin = now();
        direct.disk.properties.order(ours).unwrap();
        now() - begin >= small + REAL
    };
    // Nothing new is on the drive, so without the small write APFS would leave out all of them.
    let real = (0..200).filter(|_| order()).count();
    assert!(real >= 180, "only {real} of 200 flushes had a barrier");

    let window =
        unsafe { libc::mmap(ptr::null_mut(), PIECE, libc::PROT_READ, libc::MAP_SHARED, rig.file.as_raw_fd(), 0) };
    let bring = |begun: &AtomicU64| {
        rig.file.write_all_at(&vec![now() as u8; PIECE], 0).unwrap();
        let begin = now();
        begun.store(begin, Ordering::Release);
        assert_eq!(unsafe { libc::msync(window, PIECE, libc::MS_SYNC) }, 0);
        (begin, now())
    };
    bring(&AtomicU64::new(0));
    rig.file.sync_all().unwrap();
    // It has never been over by this time, so the drive can't have all of our data yet.
    let early = quickest(&|| {
        let (begin, end) = bring(&AtomicU64::new(0));
        end - begin
    }) * 9
        / 10;
    let (begun, ended, stop) = (AtomicU64::new(0), AtomicU64::new(0), AtomicBool::new(false));
    let wait = |time: &AtomicU64| {
        loop {
            match time.swap(0, Ordering::AcqRel) {
                0 if stop.load(Ordering::Relaxed) => return 0,
                0 => std::hint::spin_loop(),
                time => return time,
            }
        }
    };
    let (mut cases, mut needless) = (0, 0);
    thread::scope(|scope| {
        scope.spawn(|| {
            for round in 0.. {
                let begin = wait(&begun) + early * (round % 64) / 64;
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                while now() < begin {}
                let begin = now();
                let done = unsafe { libc::fcntl(theirs.near.as_raw_fd(), libc::F_BARRIERFSYNC) } == 0;
                let end = now();
                ended.store(if done && end - begin >= REAL { end } else { u64::MAX }, Ordering::Release);
            }
        });
        while cases < 500 && start.elapsed() < Duration::from_secs(10) {
            let (begin, _) = bring(&begun);
            let real = order();
            if wait(&ended) <= begin + early {
                cases += 1;
                needless += u32::from(!real);
            }
        }
        stop.store(true, Ordering::Relaxed);
    });
    unsafe { libc::munmap(window, PIECE) };
    // One more program may flush after the small write, and that barrier is for our data too.
    assert!(needless * 10 <= cases, "{needless} of {cases} flushes had no barrier, their data was still on its way");
}

/// The guest may start the device anew, but that doesn't bring back what a failed flush has lost.
#[test]
fn reset_repairs_nothing() {
    let rig = rig();
    let (format, sync) = (DiskFormat::Raw, SyncMode::Relaxed);
    let mut block =
        Block::new("disk".into(), None, CacheType::Writeback, rig.path.clone(), format, false, false, sync, false, None)
            .unwrap();
    // Statuses of a write, a write that is also a flush, and a flush. A reset after each.
    let ask = |block: &mut Block| {
        [(VIRTIO_BLK_T_OUT, 0), (VIRTIO_BLK_T_OUT, DURABLE), (VIRTIO_BLK_T_FLUSH, 0)].map(|(kind, priority)| {
            header(&rig, 0, kind, 0, priority);
            let (header, data, status) = ((0x10000, 16, 1, 1), (DATA, 4096, 1, 2), (0x10080, 1, 2, 0));
            let list = if kind == VIRTIO_BLK_T_FLUSH { vec![header, status] } else { vec![header, data, status] };
            let (_, queue) = ring(&rig, &list, 0);
            let interrupt = InterruptTransport::from_handler(rig.line.clone());
            block.activate(rig.mem.clone(), interrupt, with_events(vec![queue])).unwrap();
            block.sync_queue(0).unwrap().execute();
            block.reset();
            rig.mem.read_obj::<u8>(GuestAddress(0x10080)).unwrap()
        })
    };
    assert_eq!(ask(&mut block), [0, 0, 0]);
    block.broken.store(true, Ordering::Relaxed);
    assert_eq!(ask(&mut block), [0, 1, 1]);
    // Nor does it bring back the journal, see failed_commit_keeps_the_blocks().
    for kept in [false, true] {
        block.keep.store(kept, Ordering::Relaxed);
        rig.file.write_all_at(&[9; 64 << 10], PLACE).unwrap();
        discard(&rig, 0);
        let (_, queue) = ring(&rig, &[(0x10000, 16, 1, 1), (DATA, 16, 1, 2), (0x10080, 1, 2, 0)], 0);
        let interrupt = InterruptTransport::from_handler(rig.line.clone());
        block.activate(rig.mem.clone(), interrupt, with_events(vec![queue])).unwrap();
        block.sync_queue(0).unwrap().execute();
        block.reset();
        assert_eq!(rig.mem.read_obj::<u8>(GuestAddress(0x10080)).unwrap(), 0);
        assert_eq!(is_there(&rig), kept);
    }
}

/// Where the blocks of the old file are.
const PLACE: u64 = 1 << 20;

fn is_there(rig: &Rig) -> bool {
    let mut data = vec![0; 64 << 10];
    rig.file.read_exact_at(&mut data, PLACE).unwrap();
    data.iter().all(|&byte| byte == 9)
}

/// Whether the last block of the image takes any place on the Mac. Nobody may have mapped it.
fn end_is_there(file: &File) -> bool {
    let end = file.metadata().unwrap().len() as i64 - 1;
    unsafe { libc::lseek(file.as_raw_fd(), end, libc::SEEK_DATA) == end }
}

/// With a hole there, a barrier may take macOS 100 ms.
#[test]
fn the_end_is_never_a_hole() {
    let rig = rig();
    let (discard, zero, unmap) = (VIRTIO_BLK_T_DISCARD, VIRTIO_BLK_T_WRITE_ZEROES, VIRTIO_BLK_WRITE_ZEROES_FLAG_UNMAP);
    const PART: usize = 128 << 10;
    // How much is cleared, how far from the end, and how much of it still takes place: macOS writes whole pages.
    for (kind, flags, length, after, left) in [
        (discard, 0, 64 << 10, 0, 4096),
        (discard, 0, 4096, 0, 4096),
        (discard, 0, 64 << 10, 4096, 0),
        (zero, unmap, 64 << 10, 0, PAGE as usize),
        (zero, 0, 64 << 10, 0, PAGE as usize),
        (zero, unmap, 4096, 0, 4096),
        (zero, unmap, 512, 0, 512),
    ] {
        let place = || rig.file.metadata().unwrap().blocks() as usize * 512;
        rig.file.write_all_at(&[9; PART], (DISK - PART) as u64).unwrap();
        rig.file.sync_all().unwrap();
        let before = place();
        header(&rig, 0, kind, 0, 0);
        let sector = ((DISK - after - length) / 512) as u32;
        rig.mem.write_obj([sector, 0, (length / 512) as u32, flags], GuestAddress(DATA)).unwrap();
        let (ring, queue) = ring(&rig, &[(0x10000, 16, 1, 1), (DATA, 16, 1, 2), (0x10080, 1, 2, 0)], 0);
        let direct = direct(&rig, vec![queue], false);
        direct.action(0).unwrap().execute();
        while ring.used.idx.get() == 0 {
            thread::sleep(Duration::from_millis(1));
        }
        drop(direct);
        let what = format!("request {kind} with {flags} for {length} bytes, {after} before the end");
        assert_eq!(rig.mem.read_obj::<u8>(GuestAddress(0x10080)).unwrap(), 0, "{what}");
        rig.file.sync_all().unwrap();
        assert!(end_is_there(&rig.file), "{what}");
        assert_eq!(before - place(), length - left, "{what}");
        let mut data = vec![1; PART];
        rig.file.read_exact_at(&mut data, (DISK - PART) as u64).unwrap();
        let (cleared, end) = data[PART - after - length..].split_at(length);
        assert!(data[..PART - after - length].iter().chain(end).all(|&byte| byte == 9), "{what}");
        assert!(kind == discard || cleared.iter().all(|&byte| byte == 0), "{what}");
    }
}

/// Prepares a request to discard them.
fn discard(rig: &Rig, slot: usize) {
    header(rig, slot, VIRTIO_BLK_T_DISCARD, 0, 0);
    let range = GuestAddress(DATA + (slot * BUFFER) as u64);
    rig.mem.write_obj([PLACE / 512, (64 << 10) / 512], range).unwrap();
}

/// ext4 discards what a transaction has freed even if its commit has failed, and the next mount brings
/// back the files from before it. A failed write of plain data is no reason to keep what the guest
/// deletes: if the Mac is out of space, it needs that back.
#[test]
fn failed_commit_keeps_the_blocks() {
    let rig = rig();
    let (pipe, _) = std::io::pipe().unwrap();
    let (write, flush) = (VIRTIO_BLK_T_OUT, VIRTIO_BLK_T_FLUSH);
    // Every round opens the disk anew, so the last one also shows that nothing is kept forever.
    for (kind, priority, strict, kept) in [
        (write, JOURNAL, false, true),
        (write, DURABLE, false, true),
        (flush, 0, false, true),
        (write, 0, true, true),
        (write, 0, false, false),
    ] {
        rig.file.write_all_at(&[9; 64 << 10], PLACE).unwrap();
        header(&rig, 0, kind, 0, priority);
        discard(&rig, 1);
        let second = if kind == flush { 2 } else { 1 };
        let failing = [(0x10000, 16, 1, second), (DATA, 4096, 1, 2), (0x10080, 1, 2, 0)];
        let discarding = [(0x10100, 16, 1, 4), (DATA + BUFFER as u64, 16, 1, 5), (0x10180, 1, 2, 0)];
        let (ring, queue) = ring(&rig, &[failing, discarding].concat(), 0);
        let direct = direct(&rig, vec![queue], true);
        direct.disk.strict.store(strict, Ordering::Relaxed);
        let ask = |number: u16, head: u16| {
            ring.avail.ring[number as usize].set(head);
            ring.avail.idx.set(number + 1);
            direct.action(0).unwrap().execute();
            while ring.used.idx.get() == number {
                thread::sleep(Duration::from_millis(1));
            }
            rig.mem.read_obj::<u8>(GuestAddress(0x10080 + 256 * number as u64)).unwrap()
        };
        let files = [direct.disk.file.as_raw_fd(), direct.disk.properties.barrier.as_ref().unwrap().as_raw_fd()];
        let turn_into = |fd: i32| files.map(|file| assert!(unsafe { libc::dup2(fd, file) } >= 0));
        turn_into(pipe.as_raw_fd());
        assert_eq!(ask(0, 0), 1, "a request {kind} to a pipe");
        turn_into(rig.file.as_raw_fd());
        assert_eq!(ask(1, 3), 0, "a discard never fails");
        assert_eq!(is_there(&rig), kept, "after a failed request {kind} with {priority:#x}");
    }
}

/// While the file system grows, nothing may change after the first failed write, see Disk::go_on(). At other
/// times the next one is welcome: there may be some space again.
#[test]
fn failed_write_is_final_if_the_disk_grows() {
    let rig = rig();
    let (pipe, _) = std::io::pipe().unwrap();
    let is = |byte: u8, place: u64| {
        let mut data = [0; 4096];
        rig.file.read_exact_at(&mut data, place).unwrap();
        data == [byte; 4096]
    };
    // The second size is written by two threads, half and half.
    for (strict, size) in [(false, 4096), (true, 4096), (false, 2 * SPLIT), (true, 2 * SPLIT)] {
        rig.file.write_all_at(&vec![9; 4 * SPLIT], PLACE).unwrap();
        rig.mem.write_slice(&vec![7; 2 * SPLIT], GuestAddress(DATA)).unwrap();
        let far = PLACE + 2 * SPLIT as u64;
        header(&rig, 0, VIRTIO_BLK_T_OUT, PLACE / 512, 0);
        header(&rig, 1, VIRTIO_BLK_T_OUT, far / 512, 0);
        header(&rig, 2, VIRTIO_BLK_T_WRITE_ZEROES, 0, 0);
        header(&rig, 3, VIRTIO_BLK_T_FLUSH, 0, 0);
        let zeroes = GuestAddress(DATA + BUFFER as u64);
        rig.mem.write_obj([far / 512 + 8, 8], zeroes).unwrap();
        let list = [
            (0x10000, 16, 1, 1), (DATA, size as u32, 1, 2), (0x10080, 1, 2, 0),
            (0x10100, 16, 1, 4), (DATA, 4096, 1, 5), (0x10180, 1, 2, 0),
            (0x10200, 16, 1, 7), (zeroes.0, 16, 1, 8), (0x10280, 1, 2, 0),
            (0x10300, 16, 1, 10), (0x10380, 1, 2, 0),
        ];
        let (ring, queue) = ring(&rig, &list, 0);
        let direct = direct(&rig, vec![queue], true);
        direct.disk.strict.store(strict, Ordering::Relaxed);
        let ask = |number: u16, head: u16| {
            ring.avail.ring[number as usize].set(head);
            ring.avail.idx.set(number + 1);
            direct.action(0).unwrap().execute();
            while ring.used.idx.get() == number {
                thread::sleep(Duration::from_millis(1));
            }
            rig.mem.read_obj::<u8>(GuestAddress(0x10080 + 256 * number as u64)).unwrap()
        };
        let turn_into = |fd: i32| assert!(unsafe { libc::dup2(fd, direct.disk.file.as_raw_fd()) } >= 0);
        turn_into(pipe.as_raw_fd());
        assert_eq!(ask(0, 0), 1, "a write to a pipe");
        turn_into(rig.file.as_raw_fd());
        let answers = [ask(1, 3), ask(2, 6), ask(3, 9)];
        assert_eq!(answers, [strict as u8; 3], "a write, zeroes and a flush after a failure, {strict} {size}");
        assert!(is(if strict { 9 } else { 7 }, far), "the write, {strict} {size}");
        assert!(is(if strict { 9 } else { 0 }, far + 4096), "the zeroes, {strict} {size}");
    }
}

/// Only the block that completes a commit tells where the journal goes on.
#[test]
fn journal_is_read_ahead() {
    let rig = rig();
    let size = 4 * AHEAD as usize;
    rig.file.write_all_at(&vec![9; size], PLACE).unwrap();
    let (access, fd) = (libc::PROT_READ | libc::PROT_WRITE, rig.file.as_raw_fd());
    let at = unsafe { libc::mmap(ptr::null_mut(), size, access, libc::MAP_SHARED, fd, PLACE as i64) };
    assert_ne!(at, libc::MAP_FAILED);
    let in_memory = || {
        let mut pages = vec![0; size / PAGE as usize];
        assert_eq!(unsafe { libc::mincore(at, size, pages.as_mut_ptr()) }, 0);
        pages.iter().filter(|&&page| page as i32 & libc::MINCORE_INCORE != 0).count() as u64 * PAGE
    };
    for (priority, ahead) in [(0, 0), (JOURNAL, 0), (DURABLE, 0), (JOURNAL | DURABLE, AHEAD)] {
        assert_eq!(unsafe { libc::msync(at, size, libc::MS_SYNC | libc::MS_INVALIDATE) }, 0);
        assert_eq!(in_memory(), 0);
        header(&rig, 0, VIRTIO_BLK_T_OUT, PLACE / 512, priority);
        assert_eq!(one(&rig, &[(0x10000, 16, 1, 1), (DATA, 4096, 1, 2), (0x10080, 1, 2, 0)], 0), Some(0));
        thread::sleep(Duration::from_millis(100));
        // The page with the block itself is there in any case.
        assert_eq!(in_memory().saturating_sub(PAGE), ahead, "after a write with {priority:#x}");
    }
}

/// The block that completes a commit isn't written if the rest of the commit hasn't got to the drive.
#[test]
fn commit_is_completed_last() {
    let rig = rig();
    rig.mem.write_slice(&[7; 4096], GuestAddress(DATA)).unwrap();
    let (write, last) = (VIRTIO_BLK_T_OUT, VIRTIO_BLK_T_OUT | VIRTIO_BLK_T_BARRIER);
    for (kind, priority, broken, written, flushes) in
        [(last, 0, false, 7, 2), (last, DURABLE, false, 7, 2), (last, 0, true, 0, 0), (write, DURABLE, true, 7, 0)]
    {
        rig.file.write_all_at(&[0; 4096], PLACE).unwrap();
        header(&rig, 0, kind, PLACE / 512, priority);
        let (ring, queue) = ring(&rig, &[(0x10000, 16, 1, 1), (DATA, 4096, 1, 2), (0x10080, 1, 2, 0)], 0);
        let direct = direct(&rig, vec![queue], true);
        if broken {
            direct.disk.properties.give_up(&io::Error::other("a test"));
        }
        direct.action(0).unwrap().execute();
        while ring.used.idx.get() == 0 {
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(rig.mem.read_obj::<u8>(GuestAddress(0x10080)).unwrap(), broken as u8);
        assert_eq!(lock(&direct.disk.flushing).begun, flushes);
        let mut data = [1; 4096];
        rig.file.read_exact_at(&mut data, PLACE).unwrap();
        assert!(data == [written; 4096], "request {kind:#x}, flushes fail: {broken}, there is {}", data[0]);
    }
}

/// Linux never flushes the disk for swap, and that doesn't change with the amount of data. A flush
/// would hold up its writes, which have to give back memory.
#[test]
fn swap_is_never_flushed() {
    let rig = rig();
    for (sync, flushes) in [(SyncMode::None, 0), (SyncMode::Relaxed, 1)] {
        let (id, format, cache) = ("swap".into(), DiskFormat::Raw, CacheType::Writeback);
        let block = Block::new(id, None, cache, rig.path.clone(), format, false, false, sync, false, None).unwrap();
        header(&rig, 0, VIRTIO_BLK_T_OUT, 0, 0);
        let (_, queue) = ring(&rig, &[(0x10000, 16, 1, 1), (DATA, 4096, 1, 2), (0x10080, 1, 2, 0)], 0);
        let direct = direct_at(&rig, vec![queue], None, block.cache_type);
        let disk = direct.disk.clone();
        disk.dirty.add(0, DISK);
        disk.careful.set(CAREFUL); // as if that was too much
        direct.action(0).unwrap().execute();
        while disk.unasked.load(Ordering::Acquire) {
            thread::sleep(Duration::from_millis(1));
        }
        let begun = lock(&disk.flushing).begun;
        assert_eq!(begun, flushes);
        drop(direct);
        assert_eq!(rig.mem.read_obj::<u8>(GuestAddress(0x10080)).unwrap(), 0, "the write itself");
    }
}

#[test]
fn hostile() {
    let rig = rig();
    rig.file.write_all_at(&[9; 4096], (DISK - 4096) as u64).unwrap();
    let end = (DISK / 512) as u64;
    let (h, s) = (0x10000u64, 0x10080u64);
    // The status 255 is what was there before, so the request came back without one.
    let (good, bad, none) = (Some(0), Some(1), Some(255));
    let show = |name: &str, answer: Option<u8>, kind: u32, sector: u64, list: &[(u64, u32, u16, u16)], head: u16| {
        header(&rig, 0, kind, sector, WAITED_FOR);
        assert_eq!(one(&rig, list, head), answer, "{name}");
        assert_eq!(rig.file.metadata().unwrap().len(), DISK as u64, "{name}: size of the image");
    };
    let (read, write) = (VIRTIO_BLK_T_IN, VIRTIO_BLK_T_OUT);
    show("read last 8", good, read, end - 8, &[(h, 16, 1, 1), (DATA, 4096, 3, 2), (s, 1, 2, 0)], 0);
    show("read past the end", bad, read, end - 7, &[(h, 16, 1, 1), (DATA, 4096, 3, 2), (s, 1, 2, 0)], 0);
    show("write past the end", bad, write, end - 7, &[(h, 16, 1, 1), (DATA, 4096, 1, 2), (s, 1, 2, 0)], 0);
    show("write far away", bad, write, u64::MAX / 512, &[(h, 16, 1, 1), (DATA, 4096, 1, 2), (s, 1, 2, 0)], 0);
    show("write overflow", bad, write, u64::MAX, &[(h, 16, 1, 1), (DATA, 4096, 1, 2), (s, 1, 2, 0)], 0);
    show("not a sector", bad, write, 0, &[(h, 16, 1, 1), (DATA, 100, 1, 2), (s, 1, 2, 0)], 0);
    show("no data", good, read, 0, &[(h, 16, 1, 1), (s, 1, 2, 0)], 0);
    show("no data at the end", good, read, end, &[(h, 16, 1, 1), (s, 1, 2, 0)], 0);
    show("no status", none, read, 0, &[(h, 16, 1, 0)], 0);
    show("short header", bad, read, 0, &[(h, 8, 1, 1), (s, 1, 2, 0)], 0);
    show("buffer outside memory", none, read, 0, &[(h, 16, 1, 1), (1 << 40, 4096, 3, 2), (s, 1, 2, 0)], 0);
    show(
        "buffer over the edge",
        none,
        read,
        0,
        &[(h, 16, 1, 1), (DATA + (SLOTS * BUFFER) as u64 - 512, 4096, 3, 2), (s, 1, 2, 0)],
        0,
    );
    show("huge length", none, read, 0, &[(h, 16, 1, 1), (DATA, u32::MAX, 3, 2), (s, 1, 2, 0)], 0);
    show("unknown kind", bad, 99, 0, &[(h, 16, 1, 1), (s, 1, 2, 0)], 0);
    show("id, small buffer", bad, VIRTIO_BLK_T_GET_ID, 0, &[(h, 16, 1, 1), (DATA, 10, 3, 2), (s, 1, 2, 0)], 0);
    rig.mem.write_obj(end - 1, GuestAddress(DATA)).unwrap();
    rig.mem.write_obj(100u32, GuestAddress(DATA + 8)).unwrap();
    rig.mem.write_obj(0u32, GuestAddress(DATA + 12)).unwrap();
    show("zeroes past the end", bad, VIRTIO_BLK_T_WRITE_ZEROES, 0, &[(h, 16, 1, 1), (DATA, 16, 1, 2), (s, 1, 2, 0)], 0);
    show("discard past the end", bad, VIRTIO_BLK_T_DISCARD, 0, &[(h, 16, 1, 1), (DATA, 16, 1, 2), (s, 1, 2, 0)], 0);
    show("loop of descriptors", none, read, 0, &[(h, 16, 1, 1), (DATA, 4096, 3, 1)], 0);
    show("next outside the table", None, read, 0, &[(h, 16, 1, 5000)], 0);
    show("bad address in the head", none, read, 0, &[(1 << 40, 16, 1, 1), (s, 1, 2, 0)], 0);
    show("head outside the table", None, read, 0, &[(h, 16, 1, 1), (s, 1, 2, 0)], 5000);
}

/// Reset while requests are in flight and other virtual CPUs are inside execute().
/// After it nothing may write to the guest's memory or finish a write to the image.
#[test]
fn resets() {
    let rig = rig();
    let mut state = 99u64;
    let end = Instant::now() + Duration::from_secs(1);
    let mut rounds = 0u32;
    while Instant::now() < end {
        rounds += 1;
        let ring = VirtQueue::new(GuestAddress(0), &rig.mem, 256);
        let mut queue = ring.create_queue();
        queue.set_event_idx(true);
        let disk = direct(&rig, vec![queue], rounds % 2 == 0);
        let count = SLOTS as u16;
        for slot in 0..SLOTS {
            let kind = if slot % 3 == 0 {
                VIRTIO_BLK_T_OUT
            } else if slot % 7 == 1 {
                VIRTIO_BLK_T_FLUSH
            } else {
                VIRTIO_BLK_T_IN
            };
            let length = if slot % 2 == 0 { 64 << 10 } else { BUFFER };
            header(&rig, slot, kind, (slot * 512) as u64, if slot % 4 == 0 { WAITED_FOR } else { 0 });
            let (base, buffer) = (slot * 3, DATA + (slot * BUFFER) as u64);
            let last = 0x10000 + slot as u64 * 256;
            if kind == VIRTIO_BLK_T_FLUSH {
                ring.dtable[base].set(last, 16, 1, base as u16 + 2);
            } else {
                ring.dtable[base].set(last, 16, 1, base as u16 + 1);
                ring.dtable[base + 1].set(
                    buffer,
                    length as u32,
                    if kind == VIRTIO_BLK_T_IN { 3 } else { 1 },
                    base as u16 + 2,
                );
            }
            ring.dtable[base + 2].set(last + 128, 1, 2, 0);
            ring.avail.ring[slot].set(base as u16);
        }
        let actions = [0; 3].map(|queue| disk.action(queue).unwrap());
        let index = &ring.avail.idx;
        let pause = random(&mut state) % 300;
        let steps: Vec<u16> = vec![count / 3, count * 2 / 3, count];
        thread::scope(|scope| {
            for (action, step) in actions.into_iter().zip(steps) {
                let mem = rig.mem.clone();
                let place = index.location;
                let delay = random(&mut state) % 100;
                scope.spawn(move || {
                    thread::sleep(Duration::from_micros(delay as u64));
                    let now: u16 = mem.read_obj(place).unwrap();
                    mem.write_obj(now.max(step), place).unwrap();
                    std::sync::atomic::fence(Ordering::SeqCst);
                    action.execute();
                });
            }
            thread::sleep(Duration::from_micros(pause as u64));
            drop(disk);
            let after = ring.used.idx.get();
            // From here on the memory belongs to somebody else.
            let size = SLOTS * BUFFER;
            rig.mem.write_slice(&vec![0x77u8; size], GuestAddress(DATA)).unwrap();
            for slot in 0..SLOTS {
                rig.mem.write_obj(0x77u8, GuestAddress(0x10000 + slot as u64 * 256 + 128)).unwrap();
            }
            let raised = *rig.line.raised.lock().unwrap();
            thread::sleep(Duration::from_micros(1500));
            assert_eq!(ring.used.idx.get(), after, "completion after the reset");
            assert_eq!(*rig.line.raised.lock().unwrap(), raised, "interrupt after the reset");
            let mut data = vec![0u8; size];
            rig.mem.read_slice(&mut data, GuestAddress(DATA)).unwrap();
            assert!(data.iter().all(|&b| b == 0x77), "data written after the reset");
            for slot in 0..SLOTS {
                let s: u8 = rig.mem.read_obj(GuestAddress(0x10000 + slot as u64 * 256 + 128)).unwrap();
                assert_eq!(s, 0x77, "status written after the reset");
            }
        });
    }
}

const ONE_WRITE: [(u64, u32, u16, u16); 3] = [(0x10000, 16, 1, 1), (DATA, 4096, 1, 2), (0x10080, 1, 2, 0)];

/// Sends one block, or something without data, and returns the status.
fn send_one(rig: &Rig, action: &dyn BusWriteAction, ring: &VirtQueue, kind: u32, place: u64) -> u8 {
    let number = ring.used.idx.get();
    header(rig, 0, kind, place / 512, 0);
    ring.avail.ring[number as usize % 256].set(0);
    ring.avail.idx.set(number.wrapping_add(1));
    action.execute();
    while ring.used.idx.get() == number {
        thread::sleep(Duration::from_micros(50));
    }
    rig.mem.read_obj(GuestAddress(0x10080)).unwrap()
}

/// Sends writes of one block each and returns the statuses.
fn send(rig: &Rig, action: Arc<dyn BusWriteAction>, ring: &VirtQueue, list: &[(u64, u8)]) -> Vec<u8> {
    let statuses = list.iter().map(|&(place, byte)| {
        rig.mem.write_slice(&[byte; 4096], GuestAddress(DATA)).unwrap();
        send_one(rig, &*action, ring, VIRTIO_BLK_T_OUT, place)
    });
    statuses.collect()
}
