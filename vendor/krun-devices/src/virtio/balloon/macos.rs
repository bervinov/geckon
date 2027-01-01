// Changed for geckon, see vendor/krun-devices.patch.
use std::collections::HashMap;
use std::io::{self, Write};
use std::ops::Range;
use std::os::fd::{AsRawFd, RawFd};
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, unbounded};
use utils::epoll::{EpollEvent, EventSet};
use utils::pollable_channel::{PollableChannelReciever, PollableChannelSender, pollable_channel};
use utils::worker_message::{RECLAIM_BLOCK_SIZE, WorkerMessage};
use vm_memory::{GuestAddress, GuestMemoryBackend, GuestMemoryMmap, GuestMemoryRegion};

use super::defs::QUEUE_SIZE;
use super::device::{Balloon, FRQ_INDEX, FreeRange, coalesce};
use super::{BalloonError, FreePageReportingMode, Result};
use crate::virtio::DeviceState;

/// The most reports that the device takes from the queue while earlier ones are still being
/// reclaimed; the others stay in the queue until some are done, so the guest can't make the host
/// hold an arbitrary number of them. A report keeps its descriptors until it's used, so a guest
/// that follows the virtio spec never has more of them in flight than the size of the queue.
/// Only a broken or malicious guest could exceed that, by making a head available again while
/// it's still in flight; such a report is counted like any other, and completing it twice only
/// confuses that guest.
const MAX_IN_FLIGHT: usize = QUEUE_SIZE as usize;

/// What macOS gives and takes memory in.
const HOST_PAGE: u64 = 16 << 10;

/// How many times blocks can be cut to give a part of them back. Every cut makes the memory map of
/// this process and that of the guest an entry longer, until the whole block is replaced.
const MOST_CUTS: u32 = 32 << 10;

/// How many pages of a block are replaced in parts before the whole block is. The old pages stay in
/// memory until macOS runs short of it, though nothing counts them, so there may be as many of them
/// as the block has.
const MOST_REPLACED: u32 = (RECLAIM_BLOCK_SIZE / HOST_PAGE) as u32;

/// How many times to try to map pages into the guest again, a hundredth of a second apart.
const MAP_TRIES: u32 = 100;

/// The host mappings are dropped in portions, because the kernel locks the map for each of them.
const DROP_PORTION: u64 = 256 << 20;

/// How often the host mappings of guest memory are dropped.
const DROP_PERIOD: Duration = Duration::from_secs(10);

/// How much the footprint has to change for that. After a fall it matters as much as after growth:
/// a guest that swaps out has a device read all of that memory, and what's left of it would stay
/// counted twice until the guest needs more memory again.
const DROP_STEP: u64 = 16 << 20;

/// Has the VMM replace the pages of free page reports, which gives them back to the host.
///
/// A thread waits for the VMM worker, which may be busy, and a report is added to the used ring
/// only once its pages are mapped into the guest again. The guest doesn't touch reported pages
/// before that, so it never finds them unmapped.
#[derive(Default)]
pub(super) struct FreePageReclaim {
    mode: FreePageReportingMode,
    reclaimer: Option<Reclaimer>,
}

struct Reclaimer {
    requests: Sender<ReclaimRequest>,
    done: PollableChannelReciever<Vec<u16>>,
    /// Reports sent to the thread that aren't done yet.
    in_flight: usize,
}

enum ReclaimRequest {
    /// Guest memory whose host mappings are to be dropped from time to time.
    Ram(GuestMemoryMmap),
    /// Reports that are done once all the ranges are reclaimed.
    Reports { heads: Vec<u16>, ranges: Vec<Range<u64>> },
    Flush(Sender<()>),
}

impl FreePageReclaim {
    /// Whether a range of a report is to be reclaimed rather than madvise()d.
    fn reclaims(&self, range: &FreeRange) -> bool {
        self.reclaimer.is_some() && reclaimable(range.guest_addr, range.len)
    }

    /// Whether another report can be taken from the queue, after `taken` that aren't released yet.
    pub(super) fn can_take_report(&self, taken: usize) -> bool {
        let in_flight = self.reclaimer.as_ref().map_or(0, |r| r.in_flight);
        in_flight + taken < MAX_IN_FLIGHT
    }

    /// Gives the pages of the reports `heads` back to the host. Returns true if some of them are
    /// still being reclaimed, in which case the reports mustn't be used until
    /// [`FreePageReclaim::take_done`] returns them.
    pub(super) fn release(
        &mut self,
        mem: &GuestMemoryMmap,
        heads: &[u16],
        ranges: Vec<FreeRange>,
    ) -> bool {
        self.release_with(mem, heads, ranges, |range| {
            // macOS would free the whole pages that a range touches, along with what else is there.
            let start = (range.host_addr as u64).next_multiple_of(HOST_PAGE);
            let end = (range.host_addr as u64 + range.len as u64) / HOST_PAGE * HOST_PAGE;
            if start < end {
                // SAFETY: the range is guest memory, whose contents the guest has given up.
                unsafe { libc::madvise(start as *mut _, (end - start) as usize, libc::MADV_FREE) };
            }
        })
    }

    /// Like [`FreePageReclaim::release`], with `discard` giving back each run of adjacent ranges
    /// that isn't reclaimed. The tests use it to count the calls.
    pub(super) fn release_with(
        &mut self,
        mem: &GuestMemoryMmap,
        heads: &[u16],
        ranges: Vec<FreeRange>,
        mut discard: impl FnMut(&FreeRange),
    ) -> bool {
        // Each range is given back as it would be on its own: merged with a range that is only
        // madvise()d, one that is reclaimed would end up unaligned and only be madvise()d too.
        let (reclaimed, madvised): (Vec<_>, Vec<_>) =
            ranges.into_iter().partition(|range| self.reclaims(range));
        for range in coalesce(mem, madvised) {
            discard(&range);
        }
        let reclaim_ranges = coalesce(mem, reclaimed)
            .iter()
            .map(|range| range.guest_addr.0..range.guest_end().0)
            .collect();
        self.submit(heads, reclaim_ranges)
    }

    /// Has the VMM reclaim the ranges of the reports `heads`. Returns false if there are none, in
    /// which case the reports can be completed right away.
    fn submit(&mut self, heads: &[u16], ranges: Vec<Range<u64>>) -> bool {
        match &mut self.reclaimer {
            Some(reclaimer) if !ranges.is_empty() => {
                let heads = heads.to_vec();
                reclaimer.in_flight += heads.len();
                reclaimer
                    .requests
                    .send(ReclaimRequest::Reports { heads, ranges })
                    .unwrap();
                true
            }
            _ => false,
        }
    }

    /// Returns the heads of reports whose ranges have been reclaimed, if there are any.
    fn take_done(&mut self) -> Option<Vec<u16>> {
        let reclaimer = self.reclaimer.as_mut()?;
        let heads = reclaimer.done.try_recv().ok().flatten()?;
        reclaimer.in_flight -= heads.len();
        Some(heads)
    }

    /// Starts dropping the host mappings of guest memory from time to time.
    pub(super) fn set_ram(&self, mem: &GuestMemoryMmap) {
        if let Some(reclaimer) = &self.reclaimer {
            let _ = reclaimer.requests.send(ReclaimRequest::Ram(mem.clone()));
        }
    }

    pub(super) fn done_fd(&self) -> Option<RawFd> {
        self.reclaimer.as_ref().map(|r| r.done.as_raw_fd())
    }

    pub(super) fn reset(&mut self) {
        let Some(reclaimer) = &mut self.reclaimer else {
            return;
        };

        // Reset returns reported pages to the guest, so their reclamation must finish first.
        let (flushed, flush_done) = unbounded();
        let _ = reclaimer.requests.send(ReclaimRequest::Flush(flushed));
        let _ = flush_done.recv();
        while let Ok(Some(_)) = reclaimer.done.try_recv() {}
        reclaimer.in_flight = 0;
    }
}

impl Reclaimer {
    fn new(map_sender: Sender<WorkerMessage>) -> Result<Self> {
        let (done_sender, done) = pollable_channel().map_err(BalloonError::EventFd)?;
        let (requests, request_receiver) = unbounded();
        thread::Builder::new()
            .name("balloon reclaim".into())
            .spawn(move || reclaim(request_receiver, map_sender, done_sender))
            .map_err(BalloonError::ReclaimThread)?;
        Ok(Self {
            requests,
            done,
            in_flight: 0,
        })
    }
}

fn reclaim(
    requests: Receiver<ReclaimRequest>,
    map_sender: Sender<WorkerMessage>,
    done: PollableChannelSender<Vec<u16>>,
) {
    let mut ram = None;
    let mut next_drop = Instant::now() + DROP_PERIOD;
    let mut dropped_at = 0;
    let mut pieces = Pieces::default();
    loop {
        let request = match requests.recv_deadline(next_drop) {
            Ok(request) => request,
            Err(RecvTimeoutError::Timeout) => {
                if let Some(ram) = &ram
                    && footprint().abs_diff(dropped_at) > DROP_STEP
                {
                    drop_host_mappings(ram);
                    dropped_at = footprint();
                }
                next_drop = Instant::now() + DROP_PERIOD;
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let (heads, ranges) = match request {
            ReclaimRequest::Ram(mem) => {
                ram = Some(mem);
                continue;
            }
            ReclaimRequest::Reports { heads, ranges } => (heads, ranges),
            ReclaimRequest::Flush(flushed) => {
                flushed.send(()).unwrap();
                continue;
            }
        };
        for range in ranges.into_iter().flat_map(split) {
            if range.end - range.start < RECLAIM_BLOCK_SIZE {
                if let Some(ram) = &ram {
                    pieces.give_back(ram, &range);
                }
                continue;
            }
            let (reply_sender, reply) = unbounded();
            if map_sender
                .send(WorkerMessage::ReclaimMemory(
                    reply_sender,
                    range.start,
                    range.end - range.start,
                ))
                .is_err()
            {
                return;
            }
            // Pages that the VMM couldn't replace are left as they were, which only costs memory.
            match reply.recv() {
                Ok(true) => pieces.forget(&range),
                Ok(false) => (),
                Err(_) => return,
            }
        }
        done.send(heads).unwrap();
    }
}

/// What giving parts of blocks back has left behind.
#[derive(Default)]
struct Pieces {
    blocks: HashMap<u64, Block>,
    /// The cuts of all blocks.
    cuts: u32,
}

/// A block since it was last replaced as a whole.
#[derive(Clone, Copy, Default)]
struct Block {
    /// A bit for each page that starts a mapping of its own. The first page does anyway.
    cuts: u128,
    /// How many pages have been replaced.
    replaced: u32,
}

impl Pieces {
    /// The block of a piece, as it was and with the piece mapped on its own.
    fn cut(&self, piece: &Range<u64>) -> (Block, Block) {
        let old = self.blocks.get(&(piece.start / RECLAIM_BLOCK_SIZE));
        let old = old.copied().unwrap_or_default();
        let bit = |addr: u64| 1u128 << (addr % RECLAIM_BLOCK_SIZE / HOST_PAGE);
        let cuts = (old.cuts | bit(piece.start) | bit(piece.end)) & !1;
        (old, Block { cuts, ..old })
    }

    /// Whether what a piece leaves behind when it's replaced is within the limits.
    fn fits(&self, piece: &Range<u64>) -> bool {
        let (old, new) = self.cut(piece);
        self.cuts + new.cuts.count_ones() - old.cuts.count_ones() <= MOST_CUTS
            && old.replaced + pages(piece) <= MOST_REPLACED
    }

    /// A piece is mapped on its own now. If that's a single new mapping, there are no cuts inside.
    fn add(&mut self, piece: &Range<u64>, replaced: bool) {
        let (old, mut new) = self.cut(piece);
        if replaced {
            let first = piece.start % RECLAIM_BLOCK_SIZE / HOST_PAGE;
            for page in first + 1..first + u64::from(pages(piece)) {
                new.cuts &= !(1 << page);
            }
            new.replaced += pages(piece);
        }
        self.cuts = self.cuts + new.cuts.count_ones() - old.cuts.count_ones();
        self.blocks.insert(piece.start / RECLAIM_BLOCK_SIZE, new);
    }

    /// Whole blocks have been replaced, each with a single mapping.
    fn forget(&mut self, blocks: &Range<u64>) {
        for block in blocks.start / RECLAIM_BLOCK_SIZE..blocks.end / RECLAIM_BLOCK_SIZE {
            self.cuts -= self.blocks.remove(&block).map_or(0, |block| block.cuts.count_ones());
        }
    }

    /// Gives a part of a block back.
    fn give_back(&mut self, ram: &GuestMemoryMmap, piece: &Range<u64>) {
        let fits = self.fits(piece);
        match give_back_piece(ram, piece, fits) {
            Given::Replaced => self.add(piece, true),
            Given::Cut => self.add(piece, false),
            Given::Advised => (),
        }
    }
}

/// How many host pages a piece has.
fn pages(piece: &Range<u64>) -> u32 {
    ((piece.end - piece.start) / HOST_PAGE) as u32
}

/// Cuts a range at the ends of the blocks: into a run of whole blocks and parts of a block.
fn split(range: Range<u64>) -> Vec<Range<u64>> {
    let first = range.start.next_multiple_of(RECLAIM_BLOCK_SIZE);
    let last = range.end / RECLAIM_BLOCK_SIZE * RECLAIM_BLOCK_SIZE;
    if first > last {
        return vec![range];
    }
    [range.start..first, first..last, last..range.end]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect()
}

/// What has become of a piece.
enum Given {
    /// Its pages are only madvise()d: macOS can take them without storing them, but it counts them
    /// until then.
    Advised,
    /// The same, but it's mapped on its own now.
    Cut,
    /// It has got fresh memory.
    Replaced,
}

/// Gives a part of a block back. The block is one VM object, which keeps the pages of a replaced
/// part for as long as another part of it is in use. So they are marked reusable first, like the
/// free memory of malloc(): macOS doesn't count them, and takes them without storing them when it
/// needs memory. It only marks pages that the guest can't reach. Fresh memory takes their place,
/// because what the guest writes to a reusable page isn't counted.
fn give_back_piece(ram: &GuestMemoryMmap, piece: &Range<u64>, replace: bool) -> Given {
    let len = (piece.end - piece.start) as usize;
    let Ok(slice) = ram.get_slice(GuestAddress(piece.start), len) else {
        return Given::Advised;
    };
    let host = slice.ptr_guard_mut().as_ptr().cast::<libc::c_void>();
    // SAFETY: the piece is guest memory. The guest has given up its contents, and doesn't touch it
    // until the report is done.
    unsafe {
        if !replace || hv_vm_unmap(piece.start, len) != 0 {
            libc::madvise(host, len, libc::MADV_FREE);
            return Given::Advised;
        }
        libc::madvise(host, len, libc::MADV_FREE_REUSABLE);
        let fresh = libc::mmap(
            host,
            len,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_FIXED | libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_NORESERVE,
            -1,
            0,
        );
        if fresh == libc::MAP_FAILED {
            // XNU has put the old pages back.
            libc::madvise(host, len, libc::MADV_FREE_REUSE);
        }
        map_again(|| hv_vm_map(host, piece.start, len, HV_MEMORY_ALL), piece);
        if fresh == libc::MAP_FAILED { Given::Cut } else { Given::Replaced }
    }
}

/// Maps a piece into the guest again, or stops the guest. It can wait for its memory for a second only,
/// see again.rs, and the VMM stops it for a whole block too.
fn map_again(map: impl Fn() -> i32, piece: &Range<u64>) {
    let mut error = 0;
    for _ in 0..MAP_TRIES {
        error = map();
        if error == 0 {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    // The Mac may be out of space as well, and eprintln!() panics when it can't write.
    let text = "geckon: macOS doesn't give Linux its memory back";
    let _ = writeln!(io::stderr(), "{text} ({piece:x?}, error {error:#x}), so Linux is stopped");
    unsafe { libc::_exit(1) }; // the processors still run, and nothing else may wait for them
}

/// Read, write and execute.
const HV_MEMORY_ALL: u64 = 7;

#[link(name = "Hypervisor", kind = "framework")]
unsafe extern "C" {
    fn hv_vm_map(addr: *mut libc::c_void, guest_addr: u64, len: usize, flags: u64) -> i32;
    fn hv_vm_unmap(guest_addr: u64, len: usize) -> i32;
}

/// macOS counts a page of guest memory twice in the footprint of the process once a device has
/// accessed it: for the guest and for the VMM. Mapping the memory over itself drops the VMM's
/// page table entries, which come back one by one when they're needed.
///
/// The kernel replaces the mapping under the lock of the address space, so other threads can
/// access the memory meanwhile. Only the thread that has blocks reclaimed may call this, because
/// the old block would come back if it was replaced at the same time.
fn drop_host_mappings(ram: &GuestMemoryMmap) {
    for region in ram.iter() {
        let Ok(addr) = region.get_host_address(vm_memory::MemoryRegionAddress(0)) else {
            continue;
        };
        for offset in (0..region.len()).step_by(DROP_PORTION as usize) {
            let mut target = addr as u64 + offset;
            let (mut current, mut max) = (0, 0);
            // SAFETY: the same memory stays mapped at the same address.
            let error = unsafe {
                mach_vm_remap(
                    mach_task_self_,
                    &mut target,
                    DROP_PORTION.min(region.len() - offset),
                    0,
                    0x4000, // VM_FLAGS_FIXED | VM_FLAGS_OVERWRITE
                    mach_task_self_,
                    addr as u64 + offset,
                    0,
                    &mut current,
                    &mut max,
                    0, // VM_INHERIT_SHARE
                )
            };
            if error != 0 {
                warn!("balloon: can't drop the host mappings of guest memory: {error}");
            }
        }
    }
    // SAFETY: this only gives free memory back, such as the buffers the kernel was loaded from.
    unsafe { malloc_zone_pressure_relief(std::ptr::null_mut(), 0) };
}

/// The memory of this process as Activity Monitor shows it, in bytes.
fn footprint() -> u64 {
    // SAFETY: the kernel fills in the structure of the flavor it's asked for.
    unsafe {
        let mut usage: libc::rusage_info_v4 = std::mem::zeroed();
        libc::proc_pid_rusage(libc::getpid(), libc::RUSAGE_INFO_V4, (&raw mut usage).cast());
        usage.ri_phys_footprint
    }
}

unsafe extern "C" {
    static mach_task_self_: u32;
    fn malloc_zone_pressure_relief(zone: *mut libc::c_void, goal: usize) -> usize;
    fn mach_vm_remap(
        target_task: u32,
        target_address: *mut u64,
        size: u64,
        mask: u64,
        flags: libc::c_int,
        src_task: u32,
        src_address: u64,
        copy: libc::c_uint,
        cur_protection: *mut libc::c_int,
        max_protection: *mut libc::c_int,
        inheritance: libc::c_uint,
    ) -> libc::c_int;
}

/// Reports that aren't made of whole host pages are only madvise()d.
fn reclaimable(addr: GuestAddress, len: usize) -> bool {
    let len = len as u64;
    len != 0 && addr.0.is_multiple_of(HOST_PAGE) && len.is_multiple_of(HOST_PAGE)
}

impl Balloon {
    /// Set how the pages of free page reports are given back to the host. Must be called before
    /// [`Balloon::set_map_sender`].
    pub fn set_free_page_reporting_mode(&mut self, mode: FreePageReportingMode) {
        self.reclaim.mode = mode;
    }

    pub fn free_page_reporting_mode(&self) -> FreePageReportingMode {
        self.reclaim.mode
    }

    /// Tell the balloon whether the VMM mapped guest RAM in blocks, which replacing pages needs
    /// to free them. If it didn't, [`FreePageReportingMode::Replace`] becomes
    /// [`FreePageReportingMode::Default`]. Must be called before [`Balloon::set_map_sender`].
    pub fn set_guest_ram_in_blocks(&mut self, in_blocks: bool) {
        if self.reclaim.mode == FreePageReportingMode::Replace && !in_blocks {
            warn!("balloon: guest RAM isn't mapped in blocks, so free page reports are madvise()d");
            self.reclaim.mode = FreePageReportingMode::Default;
        }
    }

    /// Set the channel to the VMM worker, and start reclaiming reported pages through it in
    /// [`FreePageReportingMode::Replace`].
    pub fn set_map_sender(&mut self, map_sender: Sender<WorkerMessage>) -> Result<()> {
        if self.reclaim.mode == FreePageReportingMode::Replace {
            self.reclaim.reclaimer = Some(Reclaimer::new(map_sender)?);
        }
        Ok(())
    }

    pub(super) fn handle_reclaim_done_event(&mut self, event: &EpollEvent) {
        let event_set = event.event_set();
        if event_set != EventSet::IN {
            warn!("balloon: reclaim done unexpected event {event_set:?}");
            return;
        }

        let DeviceState::Activated(ref mem, _) = self.device_state else {
            unreachable!()
        };
        let queue = &mut self
            .queues
            .as_mut()
            .expect("queues should exist when activated")[FRQ_INDEX]
            .queue;
        let mut have_used = false;
        for head in std::iter::from_fn(|| self.reclaim.take_done()).flatten() {
            have_used = true;
            if let Err(e) = queue.add_used(mem, head, 0) {
                error!("failed to add used elements to the queue: {e:?}");
            }
        }
        // Reports may have been left in the queue while too many were in flight, and the guest
        // won't notify the device about them again.
        have_used |= self.process_frq();
        if have_used {
            self.device_state.signal_used_queue();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::ops::{Deref, DerefMut};
    use std::os::fd::AsFd;
    use std::thread::sleep;
    use std::time::{Duration, Instant};

    use crossbeam_channel::RecvTimeoutError;
    use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
    use vm_memory::{Bytes, GuestMemoryMmap};

    use super::super::test_util;
    use super::*;
    use crate::virtio::VirtioDevice;

    const TIMEOUT: Duration = Duration::from_secs(5);

    struct TestDevice<'a> {
        dev: test_util::TestDevice<'a>,
        worker: Receiver<WorkerMessage>,
    }

    impl<'a> Deref for TestDevice<'a> {
        type Target = test_util::TestDevice<'a>;

        fn deref(&self) -> &Self::Target {
            &self.dev
        }
    }

    impl DerefMut for TestDevice<'_> {
        fn deref_mut(&mut self) -> &mut Self::Target {
            &mut self.dev
        }
    }

    impl<'a> TestDevice<'a> {
        /// Attaches and activates a balloon, calling set_free_page_reporting_mode() unless `mode`
        /// is None.
        fn new(mem: &'a GuestMemoryMmap, mode: Option<FreePageReportingMode>) -> Self {
            let mut dev = test_util::TestDevice::new(mem);
            if let Some(mode) = mode {
                dev.balloon.set_free_page_reporting_mode(mode);
            }
            let (map_sender, worker) = unbounded();
            dev.balloon.set_map_sender(map_sender).unwrap();
            Self { dev, worker }
        }

        fn in_flight(&self) -> usize {
            self.balloon.reclaim.reclaimer.as_ref().unwrap().in_flight
        }

        fn handle_reclaim_done(&mut self) {
            let fd = self.balloon.reclaim.done_fd().unwrap();
            self.balloon
                .handle_reclaim_done_event(&EpollEvent::new(EventSet::IN, fd as u64));
        }
    }

    fn guest_memory() -> GuestMemoryMmap {
        GuestMemoryMmap::from_ranges(&[(GuestAddress(0), 16 << 20)]).unwrap()
    }

    #[test]
    fn test_reclaimable() {
        assert!(reclaimable(GuestAddress(0x8000_0000), 2 << 20));
        assert!(reclaimable(GuestAddress(0x8020_0000), 4 << 20));
        assert!(!reclaimable(GuestAddress(0x8000_0000), 0));
        assert!(reclaimable(GuestAddress(0x8000_4000), 0x4000));
        assert!(!reclaimable(GuestAddress(0x8000_0000), 0x1000));
        assert!(!reclaimable(GuestAddress(0x8000_0000), 0x5000));
        assert!(!reclaimable(GuestAddress(0x8000_1000), 0x4000));
    }

    #[test]
    fn test_split() {
        const MIB: u64 = 1 << 20;
        // Whole blocks stay together, and a part never crosses the end of a block.
        assert_eq!(split(2 * MIB..6 * MIB), [2 * MIB..6 * MIB]);
        assert_eq!(split(2 * MIB..3 * MIB), [2 * MIB..3 * MIB]);
        assert_eq!(split(2 * MIB + 0x4000..3 * MIB), [2 * MIB + 0x4000..3 * MIB]);
        assert_eq!(split(3 * MIB..5 * MIB), [3 * MIB..4 * MIB, 4 * MIB..5 * MIB]);
        assert_eq!(
            split(3 * MIB..9 * MIB),
            [3 * MIB..4 * MIB, 4 * MIB..8 * MIB, 8 * MIB..9 * MIB]
        );
    }

    #[test]
    fn test_cuts_are_counted_once_and_limited() {
        const BLOCK: u64 = RECLAIM_BLOCK_SIZE;
        let page = |first: u64, last: u64| BLOCK + first * HOST_PAGE..BLOCK + last * HOST_PAGE;
        let mut pieces = Pieces::default();
        pieces.add(&page(0, 1), true);
        assert_eq!(pieces.cuts, 1);
        pieces.add(&page(1, 128), false);
        assert_eq!(pieces.cuts, 1);
        pieces.add(&page(3, 4), true);
        assert_eq!(pieces.cuts, 3);
        // A new mapping takes the place of those inside it, one that failed doesn't.
        pieces.add(&page(2, 6), false);
        assert_eq!(pieces.cuts, 5);
        pieces.add(&page(2, 6), true);
        assert_eq!(pieces.cuts, 3);
        pieces.add(&page(1, 128), true);
        assert_eq!(pieces.cuts, 1);
        assert_eq!(pieces.blocks[&1].replaced, 1 + 1 + 4 + 127);
        pieces.forget(&(BLOCK..3 * BLOCK));
        assert_eq!((pieces.cuts, pieces.blocks.len()), (0, 0));

        // Every other page of enough blocks to reach the limit.
        let mut added = 0;
        while pieces.fits(&(added * 2 * HOST_PAGE..(added * 2 + 1) * HOST_PAGE)) {
            pieces.add(&(added * 2 * HOST_PAGE..(added * 2 + 1) * HOST_PAGE), true);
            added += 1;
        }
        assert!(pieces.cuts <= MOST_CUTS && pieces.cuts + 2 > MOST_CUTS, "{added}");
        // What's cut already can still be replaced, and so can anything once a block is whole.
        assert!(pieces.fits(&(0..HOST_PAGE)));
        pieces.forget(&(0..BLOCK));
        assert!(pieces.fits(&(HOST_PAGE..2 * HOST_PAGE)));
    }

    #[test]
    fn test_old_pages_of_a_block_are_limited() {
        const BLOCK: u64 = RECLAIM_BLOCK_SIZE;
        let half = BLOCK..BLOCK + BLOCK / 2;
        let mut pieces = Pieces::default();
        for _ in 0..2 {
            assert!(pieces.fits(&half));
            pieces.add(&half, true);
        }
        // The block has as many old pages as it can keep, another one hasn't.
        assert!(!pieces.fits(&(BLOCK..BLOCK + HOST_PAGE)));
        assert!(pieces.fits(&(2 * BLOCK..2 * BLOCK + HOST_PAGE)));
        pieces.forget(&(BLOCK..2 * BLOCK));
        assert!(pieces.fits(&half));
    }

    #[test]
    fn test_piece_is_mapped_again_after_errors() {
        let tries = std::cell::Cell::new(0);
        let map = || {
            tries.set(tries.get() + 1);
            if tries.get() < 5 { -1 } else { 0 }
        };
        map_again(map, &(0..HOST_PAGE));
        assert_eq!(tries.get(), 5);
    }

    /// It ends the process, so it runs in one of its own.
    #[test]
    fn test_stops_without_a_journal() {
        if std::env::var_os("GECKON_TEST_MAP").is_some() {
            map_again(|| -1, &(0..HOST_PAGE));
        }
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let mut test = std::process::Command::new(std::env::current_exe().unwrap());
        test.args(["--exact", "virtio::balloon::macos::tests::test_stops_without_a_journal", "--nocapture"]);
        test.env("GECKON_TEST_MAP", "1").stdout(std::process::Stdio::null()).stderr(writer);
        assert_eq!(test.status().unwrap().code(), Some(1));
    }

    #[test]
    fn test_report_done_after_vmm_replies() {
        let (map_sender, map_receiver) = unbounded();
        let reclaimer = Reclaimer::new(map_sender).unwrap();
        reclaimer
            .requests
            .send(ReclaimRequest::Reports {
                heads: vec![7],
                ranges: vec![0x8000_0000..0x8020_0000, 0x8040_0000..0x8080_0000],
            })
            .unwrap();

        for expected in [(0x8000_0000, 2 << 20), (0x8040_0000, 4 << 20)] {
            let WorkerMessage::ReclaimMemory(reply_sender, guest_addr, len) =
                map_receiver.recv().unwrap()
            else {
                panic!("unexpected worker message");
            };
            assert_eq!((guest_addr, len), expected);
            assert_eq!(reclaimer.done.try_recv().unwrap(), None);
            reply_sender.send(true).unwrap();
        }

        let deadline = Instant::now() + TIMEOUT;
        let heads = loop {
            if let Some(heads) = reclaimer.done.try_recv().unwrap() {
                break heads;
            }
            assert!(Instant::now() < deadline, "report not done");
            sleep(Duration::from_millis(1));
        };
        assert_eq!(heads, [7]);
    }

    #[test]
    fn test_reclaim_stops_when_vmm_channel_is_closed() {
        let (requests, request_receiver) = unbounded();
        requests
            .send(ReclaimRequest::Reports {
                heads: vec![7],
                ranges: vec![0x8000_0000..0x8020_0000, 0x8040_0000..0x8080_0000],
            })
            .unwrap();
        drop(requests);

        let (map_sender, map_receiver) = unbounded();
        drop(map_receiver);
        let (done_sender, done) = pollable_channel().unwrap();

        reclaim(request_receiver, map_sender, done_sender);

        assert_eq!(done.try_recv().unwrap(), None);
    }

    #[test]
    fn test_reclaim_stops_when_vmm_drops_reply() {
        let (requests, request_receiver) = unbounded();
        requests
            .send(ReclaimRequest::Reports {
                heads: vec![7],
                ranges: vec![0x8000_0000..0x8020_0000, 0x8040_0000..0x8080_0000],
            })
            .unwrap();
        drop(requests);

        let (map_sender, map_receiver) = unbounded();
        let (done_sender, done) = pollable_channel().unwrap();
        let worker = thread::spawn(move || {
            let message = map_receiver.recv_timeout(TIMEOUT).unwrap();
            assert!(matches!(message, WorkerMessage::ReclaimMemory(..)));
        });

        reclaim(request_receiver, map_sender, done_sender);
        worker.join().unwrap();

        assert_eq!(done.try_recv().unwrap(), None);
    }

    #[test]
    fn test_reports_released_right_away_in_default_mode() {
        let mem = guest_memory();
        for mode in [None, Some(FreePageReportingMode::Default)] {
            let mut dev = TestDevice::new(&mem, mode);
            dev.report(&[(0x40_0000, 2 << 20)]);
            assert!(dev.balloon.process_frq());
            assert_eq!(dev.used(), 1);
            assert!(dev.worker.try_recv().is_err());
            assert_eq!(dev.balloon.reclaim.done_fd(), None);
        }
    }

    #[test]
    fn test_replace_mode_madvises_if_ram_is_not_in_blocks() {
        let mem = guest_memory();
        let mut dev = test_util::TestDevice::new(&mem);
        dev.balloon
            .set_free_page_reporting_mode(FreePageReportingMode::Replace);
        dev.balloon.set_guest_ram_in_blocks(false);
        let (map_sender, worker) = unbounded();
        dev.balloon.set_map_sender(map_sender).unwrap();

        assert_eq!(
            dev.balloon.free_page_reporting_mode(),
            FreePageReportingMode::Default
        );
        dev.report(&[(0x40_0000, 2 << 20)]);
        assert!(dev.balloon.process_frq());
        assert_eq!(dev.used(), 1);
        assert!(worker.try_recv().is_err());
    }

    #[test]
    fn test_small_reports_released_right_away() {
        let mem = guest_memory();
        let mut dev = TestDevice::new(&mem, Some(FreePageReportingMode::Replace));
        dev.report(&[(0x40_0000, 0x3000), (0x80_1000, 2 << 20)]);
        assert!(dev.balloon.process_frq());
        assert_eq!(dev.used(), 1);
        assert!(dev.worker.try_recv().is_err());
    }

    #[test]
    fn test_report_used_once_vmm_reclaimed_it() {
        let mem = guest_memory();
        let mut dev = TestDevice::new(&mem, Some(FreePageReportingMode::Replace));
        // The second range is too small to be reclaimed, and is only madvise()d.
        dev.report(&[(0x40_0000, 2 << 20), (0x80_0000, 0x1000)]);
        assert!(!dev.balloon.process_frq());

        let WorkerMessage::ReclaimMemory(reply_sender, guest_addr, len) =
            dev.worker.recv_timeout(TIMEOUT).unwrap()
        else {
            panic!("unexpected worker message");
        };
        assert_eq!((guest_addr, len), (0x40_0000, 2 << 20));

        // The guest mustn't get the pages back before they are mapped again.
        dev.handle_reclaim_done();
        assert_eq!(dev.used(), 0);
        assert!(!dev.signaled());

        reply_sender.send(true).unwrap();
        let deadline = Instant::now() + TIMEOUT;
        while dev.used() == 0 {
            assert!(Instant::now() < deadline, "report not used");
            sleep(Duration::from_millis(1));
            dev.handle_reclaim_done();
        }
        assert_eq!(dev.used(), 1);
        assert_eq!(dev.frq.used.ring[0].get().id, 0);
        assert!(dev.signaled());
        assert!(dev.worker.try_recv().is_err());
        assert_eq!(dev.in_flight(), 0);
    }

    #[test]
    fn test_reset_waits_for_reclaim_and_allows_reactivation() {
        let mem = guest_memory();
        let TestDevice { mut dev, worker } =
            TestDevice::new(&mem, Some(FreePageReportingMode::Replace));
        let done_fd = dev.balloon.reclaim.done_fd();
        dev.report(&[(0x40_0000, 2 << 20), (0x80_0000, 2 << 20)]);
        assert!(!dev.balloon.process_frq());

        let (reset_done, reset_result) = unbounded();
        thread::scope(|scope| {
            scope.spawn(|| reset_done.send(dev.balloon.reset()).unwrap());
            for expected in [(0x40_0000, 2 << 20), (0x80_0000, 2 << 20)] {
                let WorkerMessage::ReclaimMemory(reply_sender, guest_addr, len) =
                    worker.recv_timeout(TIMEOUT).unwrap()
                else {
                    panic!("unexpected worker message");
                };
                assert_eq!((guest_addr, len), expected);
                assert_eq!(
                    reset_result.recv_timeout(Duration::from_millis(20)),
                    Err(RecvTimeoutError::Timeout)
                );
                reply_sender.send(true).unwrap();
            }
            assert!(reset_result.recv_timeout(TIMEOUT).unwrap());
        });

        assert!(!dev.balloon.is_activated());
        assert!(dev.balloon.queues.is_none());
        assert_eq!(dev.used(), 0);
        assert!(!dev.signaled());
        assert_eq!(dev.balloon.reclaim.done_fd(), done_fd);
        let reclaimer = dev.balloon.reclaim.reclaimer.as_ref().unwrap();
        assert_eq!(reclaimer.in_flight, 0);
        assert!(reclaimer.done.is_empty());
        let mut poll_fds = [PollFd::new(reclaimer.done.as_fd(), PollFlags::POLLIN)];
        assert_eq!(poll(&mut poll_fds, PollTimeout::ZERO).unwrap(), 0);

        let mut dev = TestDevice {
            dev: test_util::TestDevice::with_balloon(&mem, dev.balloon),
            worker,
        };
        dev.handle_reclaim_done();
        assert_eq!(dev.used(), 0);
        assert!(!dev.signaled());

        dev.report(&[(0x40_0000, 2 << 20)]);
        assert!(!dev.balloon.process_frq());
        let WorkerMessage::ReclaimMemory(reply_sender, _, _) =
            dev.worker.recv_timeout(TIMEOUT).unwrap()
        else {
            panic!("unexpected worker message");
        };
        reply_sender.send(true).unwrap();
        let deadline = Instant::now() + TIMEOUT;
        while dev.used() == 0 {
            assert!(Instant::now() < deadline, "report not used after reset");
            sleep(Duration::from_millis(1));
            dev.handle_reclaim_done();
        }
        assert_eq!(dev.used(), 1);
        assert!(dev.signaled());
        assert_eq!(dev.in_flight(), 0);
    }

    #[test]
    fn test_adjacent_ranges_reclaimed_at_once() {
        let mem = guest_memory();
        let mut dev = TestDevice::new(&mem, Some(FreePageReportingMode::Replace));
        // The last range is too small to be reclaimed, and is only madvise()d.
        dev.report(&[
            (0x60_0000, 2 << 20),
            (0x40_0000, 2 << 20),
            (0x80_0000, 0x1000),
        ]);
        assert!(!dev.balloon.process_frq());

        let WorkerMessage::ReclaimMemory(reply_sender, guest_addr, len) =
            dev.worker.recv_timeout(TIMEOUT).unwrap()
        else {
            panic!("unexpected worker message");
        };
        assert_eq!((guest_addr, len), (0x40_0000, 4 << 20));

        reply_sender.send(true).unwrap();
        let deadline = Instant::now() + TIMEOUT;
        while dev.used() == 0 {
            assert!(Instant::now() < deadline, "report not used");
            sleep(Duration::from_millis(1));
            dev.handle_reclaim_done();
        }
        assert!(dev.worker.try_recv().is_err());
    }

    /// This is how Linux 7.3.11 sends them.
    #[test]
    fn test_adjacent_reports_reclaimed_at_once() {
        let mem = guest_memory();
        let mut dev = TestDevice::new(&mem, Some(FreePageReportingMode::Replace));
        let reports = [0x60_0000, 0x40_0000, 0x80_0000, 0xc0_0000];
        for (first, addr) in (0..).zip(reports) {
            dev.report_from(first, &[(addr, 2 << 20)]);
        }
        assert!(!dev.balloon.process_frq());
        assert_eq!(dev.in_flight(), reports.len());

        for expected in [(0x40_0000, 6 << 20), (0xc0_0000, 2 << 20)] {
            let WorkerMessage::ReclaimMemory(reply_sender, guest_addr, len) =
                dev.worker.recv_timeout(TIMEOUT).unwrap()
            else {
                panic!("unexpected worker message");
            };
            assert_eq!((guest_addr, len), expected);
            dev.handle_reclaim_done();
            assert_eq!(dev.used(), 0, "used before all of them are mapped again");
            reply_sender.send(true).unwrap();
        }
        let deadline = Instant::now() + TIMEOUT;
        while dev.used() == 0 {
            assert!(Instant::now() < deadline, "reports not used");
            sleep(Duration::from_millis(1));
            dev.handle_reclaim_done();
        }
        assert_eq!(usize::from(dev.used()), reports.len());
        assert_eq!(dev.in_flight(), 0);
        assert!(dev.worker.try_recv().is_err());
    }

    #[test]
    fn test_reports_in_flight_are_limited() {
        let mem = guest_memory();
        let mut dev = TestDevice::new(&mem, Some(FreePageReportingMode::Replace));
        // The guest makes the same head available again and again, without waiting for the
        // device to use it.
        let reports = MAX_IN_FLIGHT + 40;
        for _ in 0..reports {
            dev.report(&[(0x40_0000, 2 << 20)]);
        }

        assert!(!dev.balloon.process_frq());
        assert_eq!(dev.in_flight(), MAX_IN_FLIGHT);
        assert_eq!(usize::from(dev.pending(&mem)), reports - MAX_IN_FLIGHT);
        let reclaimer = dev.balloon.reclaim.reclaimer.as_ref().unwrap();
        assert!(reclaimer.requests.len() <= MAX_IN_FLIGHT);

        // Notifying the device again doesn't make it take more.
        assert!(!dev.balloon.process_frq());
        assert_eq!(dev.in_flight(), MAX_IN_FLIGHT);
        assert_eq!(usize::from(dev.pending(&mem)), reports - MAX_IN_FLIGHT);

        // Reports left in the queue are taken once earlier ones are done.
        let deadline = Instant::now() + TIMEOUT;
        while usize::from(dev.used()) < reports {
            assert!(Instant::now() < deadline, "reports not used");
            let message = dev.worker.recv_timeout(Duration::from_millis(1));
            if let Ok(WorkerMessage::ReclaimMemory(reply_sender, _, _)) = message {
                reply_sender.send(true).unwrap();
            }
            dev.handle_reclaim_done();
            assert!(dev.in_flight() <= MAX_IN_FLIGHT);
        }
        assert_eq!(dev.pending(&mem), 0);
        assert_eq!(dev.in_flight(), 0);
        assert!(dev.worker.try_recv().is_err());
        assert!(dev.signaled());
    }

    #[test]
    fn test_small_ranges_are_merged_apart_from_reclaimed_ones() {
        let mem = guest_memory();
        let mut dev = TestDevice::new(&mem, Some(FreePageReportingMode::Replace));
        let ranges = [
            // The small ranges are adjacent to each other, and the first is adjacent to the
            // range that is reclaimed too.
            (0x60_0000, 0x1000),
            (0x80_0000, 0x1000),
            (0x40_0000, 2 << 20),
            (0x80_1000, 0x1000),
        ]
        .map(|(addr, len)| FreeRange::new(&mem, GuestAddress(addr), len).unwrap())
        .to_vec();

        let mut discarded = Vec::new();
        assert!(
            dev.balloon
                .reclaim
                .release_with(&mem, &[0], ranges, |range| discarded.push(*range))
        );

        let expected = [(0x60_0000, 0x1000), (0x80_0000, 0x2000)]
            .map(|(addr, len)| FreeRange::new(&mem, GuestAddress(addr), len).unwrap());
        assert_eq!(discarded, expected);
        let WorkerMessage::ReclaimMemory(reply_sender, guest_addr, len) =
            dev.worker.recv_timeout(TIMEOUT).unwrap()
        else {
            panic!("unexpected worker message");
        };
        assert_eq!((guest_addr, len), (0x40_0000, 2 << 20));
        reply_sender.send(true).unwrap();
    }

    /// What the kernel says about the pages of a range that is mapped into this process.
    mod page_query {
        use std::os::raw::c_int;

        const VM_PAGE_QUERY_PAGE_DIRTY: c_int = 0x8;
        const VM_PAGE_QUERY_PAGE_REUSABLE: c_int = 0x800;

        unsafe extern "C" {
            fn mach_task_self() -> libc::mach_port_t;
            fn mach_vm_page_range_query(
                target: libc::mach_port_t,
                address: u64,
                size: u64,
                dispositions: *mut c_int,
                dispositions_count: *mut u64,
            ) -> c_int;
        }

        /// Whether each page of the range is still marked as modified, and whether it's marked
        /// as reusable.
        pub fn pages(addr: *const u8, len: usize) -> Vec<(bool, bool)> {
            // SAFETY: sysconf() has no preconditions.
            let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
            let mut dispositions = vec![0; len / page_size];
            let mut count = dispositions.len() as u64;
            // SAFETY: the buffer has room for the `count` dispositions of the range.
            let ret = unsafe {
                mach_vm_page_range_query(
                    mach_task_self(),
                    addr as u64,
                    len as u64,
                    dispositions.as_mut_ptr(),
                    &mut count,
                )
            };
            assert_eq!(ret, 0);
            assert_eq!(count as usize, dispositions.len());
            dispositions
                .iter()
                .map(|d| {
                    (
                        d & VM_PAGE_QUERY_PAGE_DIRTY != 0,
                        d & VM_PAGE_QUERY_PAGE_REUSABLE != 0,
                    )
                })
                .collect()
        }
    }

    #[test]
    fn test_default_mode_marks_reported_pages_as_free() {
        // A multiple of the page size of every host.
        const PAGE: usize = 64 << 10;
        const FIRST: usize = 1 << 20;
        const PAGES: usize = 32;
        let mem = guest_memory();
        mem.write_slice(&vec![0xff; PAGES * PAGE], GuestAddress(FIRST as u64))
            .unwrap();
        let host_addr = FreeRange::new(&mem, GuestAddress(FIRST as u64), PAGES * PAGE)
            .unwrap()
            .host_addr;

        let mut dev = TestDevice::new(&mem, None);
        // (first page, pages)
        let released = [(1, 1), (4, 3), (20, 1)];
        let report: Vec<_> = released
            .iter()
            .map(|&(page, pages)| ((FIRST + page * PAGE) as u64, (pages * PAGE) as u32))
            .collect();
        dev.report(&report);
        assert!(dev.balloon.process_frq());

        // MADV_FREE clears the modified state of the pages without marking them as reusable,
        // which MADV_FREE_REUSABLE does. MADV_DONTNEED doesn't touch it.
        let pages = page_query::pages(host_addr, PAGES * PAGE);
        for (block, pages) in pages.chunks(pages.len() / PAGES).enumerate() {
            let is_released = released
                .iter()
                .any(|&(first, blocks)| (first..first + blocks).contains(&block));
            for &(modified, reusable) in pages {
                assert_eq!((modified, reusable), (!is_released, false), "page {block}");
            }
        }
    }

    #[test]
    fn test_ranges_outside_guest_memory_are_not_reclaimed() {
        let mem = guest_memory();
        let mut dev = TestDevice::new(&mem, Some(FreePageReportingMode::Replace));
        // The second range is aligned, and runs past the end of the guest memory.
        dev.report(&[(0x40_0000, 2 << 20), (14 << 20, 4 << 20)]);
        assert!(!dev.balloon.process_frq());

        let WorkerMessage::ReclaimMemory(reply_sender, guest_addr, len) =
            dev.worker.recv_timeout(TIMEOUT).unwrap()
        else {
            panic!("unexpected worker message");
        };
        assert_eq!((guest_addr, len), (0x40_0000, 2 << 20));
        reply_sender.send(true).unwrap();

        let deadline = Instant::now() + TIMEOUT;
        while dev.used() == 0 {
            assert!(Instant::now() < deadline, "report not used");
            sleep(Duration::from_millis(1));
            dev.handle_reclaim_done();
        }
        assert!(dev.worker.try_recv().is_err());
    }
}
