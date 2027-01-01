//! geckon: requests to a raw disk image.
//!
//! Data goes between the image and the guest's memory without a buffer in between. Whatever is
//! only a copy between two places in memory is done by the very thread that brought the
//! notification, so the guest finds it completed when it comes back and needs no interrupt. What
//! has to wait for the drive goes to threads that come and go with the work. And what the Mac has
//! no room for waits until there is some, see Disk::wait().

use std::borrow::Cow;
use std::collections::VecDeque;
use std::fs::File;
use std::io;
use std::mem;
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileExt;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use libc::iovec;
use virtio_bindings::virtio_blk::*;
use virtio_bindings::virtio_ring::{VRING_DESC_F_NEXT, VRING_DESC_F_WRITE};
use vm_memory::{GuestAddress, GuestMemoryBackend, GuestMemoryMmap};

use super::{GROWS, SECTOR_SHIFT};
use super::ahead::{self, Ahead};
use super::device::{Aside, CacheType, DiskProperties, is_full, say};
use super::dirty::{Cleaning, Dirty};
use super::window::{PAGE, View};
use crate::BusWriteAction;
use crate::virtio::queue::{Descriptor, Queue};
use crate::virtio::{DeviceQueue, InterruptTransport};

/// So many requests can wait for the drive at the same time, for all disks together.
const THREADS: usize = 32;
/// A thread leaves if there was always another one without work for that long.
const BORED: Duration = Duration::from_secs(5);
/// Copying that much takes 30 us, the virtual CPU isn't kept for much longer.
const AT_ONCE: usize = 2 << 20;
/// Two threads write faster than one, if it is worth waking the other.
const SPLIT: usize = 256 << 10;
/// Waiting for the other half is cheaper than an interrupt, if it isn't long.
const PATIENCE: Duration = Duration::from_micros(50);
/// A write that takes longer means that macOS is busy with the drive.
const SLOW: Duration = Duration::from_millis(1);
const REST: Duration = Duration::from_millis(100);
/// The guest's driver sets it in the priority of a read somebody is waiting for.
const WAITED_FOR: u32 = 1 << 31;
/// And this one if a write is done only when the data is where a flush would put it.
const DURABLE: u32 = 1 << 30;
/// And this one if the virtual CPU would only sleep until the request is done.
const NO_HURRY: u32 = 1 << 29;
/// And this one if the file system can't commit without it.
const JOURNAL: u32 = 1 << 28;
/// So much can be written while a flush runs. The next flush will have to bring it to the drive with
/// somebody waiting for that, so whatever comes on top waits for the end of this one.
const MEANWHILE: usize = 4 << 20;
/// Nor should there be too much before a flush. With so much we flush without being asked.
const MUCH: usize = 1 << 30;
/// Whoever waits for so much waits long. After the second time in a row we keep it as small as
/// during a flush, until there is an easy one or nobody flushes any more.
const HARD: usize = 32 << 20;
const CAREFUL: Duration = Duration::from_secs(1);
/// The flush itself would write the pieces one after another. So many are worth writing before it, all at once.
const PIECES: usize = 12;
/// So much of the journal is read before the guest gets there, a few commits fit in that.
const AHEAD: u64 = 256 << 10;
/// How often to look whether there is room on the Mac again. With less left it needs that itself, and macOS refuses to
/// write even when it still counts tens of MB as free.
const LOOK: Duration = Duration::from_millis(200);
const ROOM: u64 = 100 << 20;
/// The end of the image never becomes a hole. After that, if the Mac is short of memory, every barrier may go over all of
/// the mapped image, and this takes 100 ms for 64 GB. See also fill_end() in src/disk.rs.
const END: u64 = 4096;

struct Job {
    head: u16,
    kind: u32,
    waited_for: bool,
    durable: bool,
    no_hurry: bool,
    journal: bool,
    /// It completes a commit and must not get to the drive before the rest of it.
    barrier: bool,
    /// It has waited for a flush, that's enough.
    held: bool,
    offset: u64,
    /// Where the data is in the guest's memory.
    data: Vec<iovec>,
    length: usize,
    /// Null if the guest left no place for it.
    status: *mut u8,
    failed: AtomicBool,
}

// The guest's memory stays in place until the last job is done, see Direct::drop.
unsafe impl Send for Job {}
unsafe impl Sync for Job {}

/// A big write done by two threads, unless one manages to do both halves.
struct Halves {
    job: Job,
    /// A bit for each one that nobody has taken.
    free: AtomicU8,
    left: AtomicUsize,
    done: AtomicBool,
}

enum Work {
    Whole(Arc<Ring>, Job),
    Half(Arc<Ring>, Arc<Halves>),
    Flush(Arc<Disk>),
    Watch(Arc<Disk>),
}

struct Disk {
    mem: GuestMemoryMmap,
    interrupt: InterruptTransport,
    properties: DiskProperties,
    file: File,
    size: u64,
    /// Whether the first failed write is the last one.
    strict: AtomicBool,
    view: Option<View>,
    /// After a slow write the next go to the threads.
    slow: Timer,
    dirty: Dirty,
    /// How to flush without a transaction of APFS, and whether the next flush has to be a whole one: the first one, or
    /// something has been written past `dirty`.
    aside: Option<Aside>,
    whole: AtomicBool,
    growing: Mutex<Ahead>,
    /// After a hard flush, and after two of them.
    hard: Timer,
    careful: Timer,
    /// Whether there is a flush nobody has asked for, and whether there was one since the last that
    /// somebody has.
    unasked: AtomicBool,
    helped: AtomicBool,
    /// Whether a flush runs, changes together with the state.
    busy: AtomicBool,
    flushing: Mutex<Flushing>,
    flushed: Condvar,
    /// Where that part of the journal ends.
    ahead: AtomicU64,
    /// What there is no room for on the Mac, and whether the last flush was such a thing.
    waiting: Mutex<Waiting>,
    stuck: AtomicBool,
    /// Nobody waits any more, the guest has left.
    closing: AtomicBool,
}

#[derive(Default)]
struct Flushing {
    begun: u64,
    /// The last one that has succeeded, none does after a failure, see DiskProperties::give_up().
    ended: u64,
    /// Writes that wait for the end.
    held: Vec<Work>,
}

#[derive(Default)]
struct Waiting {
    list: Vec<Work>,
    /// Whether somebody looks for room.
    watched: bool,
}

struct Ring {
    disk: Arc<Disk>,
    table: *const Descriptor,
    size: u16,
    state: Mutex<State>,
    returned: Condvar,
}

// The table is in the guest's memory too.
unsafe impl Send for Ring {}
unsafe impl Sync for Ring {}

struct State {
    queue: Queue,
    active: bool,
    /// Requests taken from the queue and not returned yet.
    taken: usize,
}

struct Notification(Arc<Ring>);

pub(super) struct Direct {
    disk: Arc<Disk>,
    rings: Vec<Arc<Notification>>,
}

impl Direct {
    pub fn new(
        queues: Vec<DeviceQueue>,
        interrupt: InterruptTransport,
        mem: GuestMemoryMmap,
        properties: DiskProperties,
        file: File,
        window: Option<(u64, usize)>,
        aside: Option<Aside>,
    ) -> io::Result<Self> {
        POOL.start()?;
        let size = properties.nsectors() << SECTOR_SHIFT;
        let strict = GROWS.load(Ordering::Relaxed) && properties.cache_type() == CacheType::Writeback;
        let disk = Arc::new(Disk {
            mem,
            interrupt,
            properties,
            file,
            size,
            strict: AtomicBool::new(strict),
            view: window.map(|(base, size)| View::new(base, size as u64)),
            slow: Timer::new(),
            dirty: Dirty::new(size),
            aside,
            whole: AtomicBool::new(true),
            growing: Mutex::default(),
            hard: Timer::new(),
            careful: Timer::new(),
            unasked: AtomicBool::new(false),
            helped: AtomicBool::new(false),
            busy: AtomicBool::new(false),
            flushing: Mutex::default(),
            flushed: Condvar::new(),
            ahead: AtomicU64::new(0),
            waiting: Mutex::default(),
            stuck: AtomicBool::new(false),
            closing: AtomicBool::new(false),
        });
        let mut rings = Vec::new();
        // The guest uses as many queues as it has CPUs.
        for DeviceQueue { queue, .. } in queues.into_iter().take_while(|queue| queue.queue.ready) {
            let size = queue.actual_size();
            let table = disk.mem.get_slice(queue.desc_table, size_of::<Descriptor>() * size as usize);
            let table = table.map_err(io::Error::other)?.ptr_guard().as_ptr().cast();
            rings.push(Arc::new(Notification(Arc::new(Ring {
                disk: disk.clone(),
                table,
                size,
                state: Mutex::new(State {
                    queue,
                    active: true,
                    taken: 0,
                }),
                returned: Condvar::new(),
            }))));
        }
        Ok(Self { disk, rings })
    }

    pub fn action(&self, queue: u32) -> Option<Arc<dyn BusWriteAction>> {
        Some(self.rings.get(queue as usize)?.clone())
    }
}

impl Drop for Direct {
    fn drop(&mut self) {
        self.disk.closing.store(true, Ordering::SeqCst);
        for ring in &self.rings {
            let mut state = lock(&ring.0.state);
            state.active = false;
            while state.taken > 0 {
                state = ring.0.returned.wait(state).unwrap();
            }
        }
        while self.disk.unasked.load(Ordering::Acquire) {
            thread::sleep(Duration::from_millis(1));
        }
        // The disk itself may stay for another moment in the thread that has done the last job.
        let _ = self.disk.flush(false);
    }
}

impl BusWriteAction for Notification {
    /// Runs in the thread of the virtual CPU that has sent the notification.
    fn execute(&self) {
        let (ring, disk) = (&self.0, &self.0.disk);
        let mut room = AT_ONCE;
        let jobs = ring.take().into_iter().filter_map(|job| disk.admit(ring, job));
        let (here, mut there): (Vec<_>, Vec<_>) = jobs.partition(|job| {
            let here = room > 0 && disk.is_quick(job);
            if here {
                room = room.saturating_sub(job.cost());
            }
            here
        });
        POOL.add(there.drain(..).map(|job| Work::Whole(ring.clone(), job)));

        let mut done = Vec::with_capacity(here.len());
        for mut job in here {
            if job.is_write() && job.length > SPLIT {
                disk.write_with_help(ring, job);
                continue;
            }
            match &disk.view {
                // Not so quick after all.
                Some(view) if job.is_read() && !view.copy(job.offset, &job.data) => {
                    there.push(job);
                    continue;
                }
                Some(_) if job.is_read() => {}
                _ => {
                    let result = disk.run(&mut job);
                    if !disk.is_over(&job, result) {
                        disk.wait(Work::Whole(ring.clone(), job));
                        continue;
                    }
                }
            }
            done.push(job);
        }
        POOL.add(there.drain(..).map(|job| Work::Whole(ring.clone(), job)));
        ring.give_back(&done);
    }
}

/// The threads are the same for all disks.
struct Pool {
    tasks: Mutex<Tasks>,
    work: Condvar,
}

struct Tasks {
    jobs: VecDeque<Work>,
    threads: usize,
    idle: usize,
    /// When all of them were busy.
    scarce: Option<Instant>,
}

static POOL: Pool = Pool {
    tasks: Mutex::new(Tasks {
        jobs: VecDeque::new(),
        threads: 0,
        idle: 0,
        scarce: None,
    }),
    work: Condvar::new(),
};

impl Pool {
    /// The first thread never leaves, so there is always somebody to do the work.
    fn start(&'static self) -> io::Result<()> {
        let mut tasks = lock(&self.tasks);
        if tasks.threads == 0 {
            self.spawn()?;
            tasks.threads = 1;
        }
        Ok(())
    }

    fn spawn(&'static self) -> io::Result<()> {
        thread::Builder::new().name("block worker".into()).spawn(|| self.serve()).map(drop)
    }

    fn add(&'static self, jobs: impl Iterator<Item = Work>) {
        let mut jobs = jobs.peekable();
        if jobs.peek().is_some() {
            let mut tasks = lock(&self.tasks);
            tasks.jobs.extend(jobs);
            self.call(tasks);
        }
    }

    /// Calls somebody if there is work. That takes time, so everyone calls only the next one.
    fn call(&'static self, mut tasks: MutexGuard<Tasks>) {
        if tasks.jobs.is_empty() {
            return;
        }
        if tasks.idle > 0 {
            drop(tasks);
            self.work.notify_one();
        } else if tasks.threads < THREADS {
            tasks.threads += 1;
            drop(tasks);
            if let Err(e) = self.spawn() {
                warn!("cannot start one more block worker: {e}");
                lock(&self.tasks).threads -= 1;
            }
        }
    }

    fn serve(&'static self) {
        let mut tasks = lock(&self.tasks);
        loop {
            crate::group::join();
            if let Some(work) = tasks.jobs.pop_front() {
                if tasks.idle == 0 {
                    tasks.scarce = Some(Instant::now());
                }
                self.call(tasks);
                match work {
                    Work::Whole(ring, job) => {
                        if let Some(mut job) = ring.disk.admit(&ring, job) {
                            let result = ring.disk.run(&mut job);
                            if ring.disk.is_over(&job, result) {
                                ring.give_back(&[job]);
                            } else {
                                ring.disk.wait(Work::Whole(ring.clone(), job));
                            }
                        }
                    }
                    Work::Half(ring, halves) => ring.disk.write_half(&ring, &halves),
                    Work::Flush(disk) => match disk.flush(false) {
                        Err(e) if disk.passes(&e) => disk.wait(Work::Flush(disk.clone())),
                        _ => disk.unasked.store(false, Ordering::Release),
                    },
                    Work::Watch(disk) => disk.watch(),
                }
                tasks = lock(&self.tasks);
                continue;
            }
            let alone = tasks.threads == 1;
            if !alone && tasks.scarce.is_none_or(|last| last.elapsed() > BORED) {
                tasks.threads -= 1;
                return;
            }
            tasks.idle += 1;
            tasks = if alone {
                self.work.wait(tasks).unwrap()
            } else {
                self.work.wait_timeout(tasks, BORED).unwrap().0
            };
            tasks.idle -= 1;
        }
    }
}

impl Ring {
    /// Everything the guest has added to the queue.
    fn take(&self) -> Vec<Job> {
        let mut jobs = Vec::new();
        let mut state = lock(&self.state);
        if !state.active {
            return jobs;
        }
        let mut promised = false;
        loop {
            let before = jobs.len();
            while let Some(head) = state.queue.pop(&self.disk.mem).map(|chain| chain.index) {
                jobs.push(self.job(head));
            }
            if promised && jobs.len() == before {
                error!("the guest has broken a queue of the disk");
                break;
            }
            promised = state.queue.enable_notification(&self.disk.mem).unwrap_or(false);
            if !promised {
                break;
            }
        }
        state.taken += jobs.len();
        jobs
    }

    fn give_back(&self, jobs: &[Job]) {
        if jobs.is_empty() {
            return;
        }
        let mem = &self.disk.mem;
        let mut state = lock(&self.state);
        for job in jobs {
            let failed = job.failed.load(Ordering::Relaxed);
            // The guest may not hear of it before, see try_run().
            if failed && (job.journal || job.flushes()) {
                self.disk.properties.keep.store(true, Ordering::SeqCst);
            }
            let status = if failed { VIRTIO_BLK_S_IOERR } else { VIRTIO_BLK_S_OK };
            if !job.status.is_null() {
                unsafe { job.status.write_volatile(status as u8) };
            }
            let written = if failed || job.kind == VIRTIO_BLK_T_OUT { 0 } else { job.length as u32 };
            if let Err(e) = state.queue.add_used(mem, job.head, written + 1) {
                error!("failed to add used elements to the queue: {e:?}");
            }
        }
        state.taken -= jobs.len();
        if state.queue.needs_notification(mem).unwrap_or(true) {
            self.disk.interrupt.signal_used_queue();
        }
        if !state.active && state.taken == 0 {
            self.returned.notify_all();
        }
        drop(state);
        jobs.iter().for_each(|job| self.disk.read_ahead(job));
    }

    fn job(&self, head: u16) -> Job {
        let mut job = Job {
            head,
            kind: u32::MAX,
            waited_for: false,
            durable: false,
            no_hurry: false,
            journal: false,
            barrier: false,
            held: false,
            offset: 0,
            data: Vec::new(),
            length: 0,
            status: ptr::null_mut(),
            failed: AtomicBool::new(false),
        };
        if self.parse(&mut job).is_none() {
            error!("invalid block request {}", job.kind);
            *job.failed.get_mut() = true;
        }
        job
    }

    fn parse(&self, job: &mut Job) -> Option<()> {
        let (mut input, mut output) = (Vec::new(), Vec::new());
        let mut index = job.head;
        for _ in 0..self.size {
            if index >= self.size {
                return None;
            }
            let part = unsafe { self.table.add(index as usize).read_volatile() };
            let flags = u32::from(part.flags);
            let list: &mut Vec<iovec> = if flags & VRING_DESC_F_WRITE != 0 { &mut output } else { &mut input };
            let size = part.len as usize;
            if size > 0 {
                let place = self.disk.mem.get_slice(GuestAddress(part.addr), size).ok()?;
                let start = place.ptr_guard_mut().as_ptr();
                match list.last_mut() {
                    Some(last) if last.iov_base.wrapping_byte_add(last.iov_len) == start.cast() => {
                        last.iov_len += size;
                    }
                    _ => list.push(iovec { iov_base: start.cast(), iov_len: size }),
                }
            }
            index = part.next;
            if flags & VRING_DESC_F_NEXT == 0 {
                break;
            }
        }
        let last = output.last_mut()?;
        last.iov_len -= 1;
        job.status = unsafe { last.iov_base.cast::<u8>().add(last.iov_len) };
        if last.iov_len == 0 {
            output.pop();
        }

        let mut header = [0; 16];
        take(&mut input, &mut header)?;
        let number = |at: usize| u32::from_le_bytes(header[at..at + 4].try_into().unwrap());
        job.kind = number(0);
        job.waited_for = number(4) & WAITED_FOR != 0;
        job.durable = number(4) & DURABLE != 0;
        job.no_hurry = number(4) & NO_HURRY != 0;
        job.journal = number(4) & JOURNAL != 0;
        if job.kind == VIRTIO_BLK_T_OUT | VIRTIO_BLK_T_BARRIER {
            job.kind = VIRTIO_BLK_T_OUT;
            job.barrier = true;
            job.durable = true;
        }
        let sector = u64::from(number(8)) | u64::from(number(12)) << 32;
        let to_guest = job.kind == VIRTIO_BLK_T_IN || job.kind == VIRTIO_BLK_T_GET_ID;
        job.data = if to_guest { output } else { input };
        job.length = job.data.iter().map(|part| part.iov_len).sum();
        if job.kind == VIRTIO_BLK_T_IN || job.kind == VIRTIO_BLK_T_OUT {
            job.offset = sector.checked_mul(1 << SECTOR_SHIFT)?;
            let end = job.offset.checked_add(job.length as u64)?;
            if end > self.disk.size || !job.length.is_multiple_of(1 << SECTOR_SHIFT) {
                return None;
            }
        }
        Some(())
    }
}

impl Job {
    fn is_read(&self) -> bool {
        self.kind == VIRTIO_BLK_T_IN && self.is_good() && self.length > 0
    }

    /// Whether it only writes and doesn't flush.
    fn is_write(&self) -> bool {
        self.kind == VIRTIO_BLK_T_OUT && !self.durable && self.is_good()
    }

    /// Whether everything written so far has to be on the drive when it is done.
    fn flushes(&self) -> bool {
        self.kind == VIRTIO_BLK_T_FLUSH || self.kind == VIRTIO_BLK_T_OUT && self.durable
    }

    fn is_good(&self) -> bool {
        !self.failed.load(Ordering::Relaxed)
    }

    fn fail(&self, error: io::Error) {
        error!("error processing block request {}: {error}", self.kind);
        self.failed.store(true, Ordering::Relaxed);
    }

    /// How much could be copied from the cache in the time it takes.
    fn cost(&self) -> usize {
        match self.kind {
            VIRTIO_BLK_T_OUT => (128 << 10) + 4 * self.length,
            _ => self.length,
        }
    }
}

impl Halves {
    fn take(&self) -> Option<u8> {
        (0..2).find(|half| self.free.fetch_and(!(1 << half), Ordering::AcqRel) & 1 << half != 0)
    }
}

impl Disk {
    /// Whether the job is just a copy between two places in memory.
    fn is_quick(&self, job: &Job) -> bool {
        if !job.is_good() {
            return true;
        }
        let Some(view) = self.view.as_ref().filter(|_| job.length > 0) else {
            return false;
        };
        let end = job.offset + job.length as u64;
        match job.kind {
            VIRTIO_BLK_T_IN => job.waited_for && view.ready(job.offset, job.length),
            // Pages that are written whole don't have to be read first.
            VIRTIO_BLK_T_OUT if job.is_write() => {
                (!self.slow.runs() || job.no_hurry)
                    && job.length <= AT_ONCE
                    && (job.offset.is_multiple_of(PAGE) || view.has(job.offset))
                    && (end.is_multiple_of(PAGE) || view.has(end - 1))
            }
            _ => false,
        }
    }

    /// Puts the write aside if it has to wait for the flush that runs.
    fn admit(self: &Arc<Self>, ring: &Arc<Ring>, mut job: Job) -> Option<Job> {
        // Nobody flushes the disk for swap, and its writes give back memory.
        let flushed = self.properties.cache_type() == CacheType::Writeback;
        if !flushed || !job.is_write() || job.held {
            return Some(job);
        }
        // What that flush has left can't get to the drive. Whatever comes on top would only fill the memory of the Mac.
        if self.stuck.load(Ordering::Relaxed) {
            job.held = true;
            self.wait(Work::Whole(ring.clone(), job));
            return None;
        }
        let dirty = self.dirty.size() + job.length;
        if self.busy.load(Ordering::Relaxed) {
            if dirty > MEANWHILE {
                let mut state = lock(&self.flushing);
                if self.busy.load(Ordering::Relaxed) {
                    job.held = true;
                    state.held.push(Work::Whole(ring.clone(), job));
                    return None;
                }
            }
        } else if dirty > (if self.careful.runs() { MEANWHILE } else { MUCH })
            && self.properties.check().is_ok()
            && !self.unasked.swap(true, Ordering::Relaxed)
        {
            POOL.add(std::iter::once(Work::Flush(self.clone())));
        }
        Some(job)
    }

    /// Before macOS changes a part of a page it reads the rest from the drive, and nearly every commit
    /// ends inside a page. The next one goes on after the block that has completed this one, so
    /// macOS can read those pages while nobody waits. Those it already has cost next to nothing.
    fn read_ahead(&self, job: &Job) {
        let end = job.offset + job.length as u64;
        let left = self.ahead.load(Ordering::Relaxed).wrapping_sub(end);
        if job.journal && job.durable && !(AHEAD / 2..=AHEAD).contains(&left) {
            let part = libc::radvisory { ra_offset: end as i64, ra_count: AHEAD as i32 };
            // Without it the commits only take longer.
            unsafe { libc::fcntl(self.file.as_raw_fd(), libc::F_RDADVISE, &part) };
            self.ahead.store(end + AHEAD, Ordering::Relaxed);
        }
    }

    fn write_with_help(self: &Arc<Self>, ring: &Arc<Ring>, job: Job) {
        let halves = Arc::new(Halves {
            job,
            free: AtomicU8::new(0b11),
            left: AtomicUsize::new(2),
            done: AtomicBool::new(false),
        });
        POOL.add(std::iter::once(Work::Half(ring.clone(), halves.clone())));
        self.write_half(ring, &halves);
        let start = Instant::now();
        while !halves.done.load(Ordering::Acquire) && start.elapsed() < PATIENCE {
            std::hint::spin_loop();
        }
    }

    /// Whoever finishes last returns the request.
    fn write_half(self: &Arc<Self>, ring: &Arc<Ring>, halves: &Arc<Halves>) {
        let job = &halves.job;
        while let Some(half) = halves.take() {
            let middle = (job.length / 2).next_multiple_of(PAGE as usize);
            let (from, to) = if half == 0 { (0, middle) } else { (middle, job.length) };
            let result = self.write(&cut(&job.data, from, to - from), job.offset + from as u64);
            if !self.is_over(job, result) {
                halves.free.fetch_or(1 << half, Ordering::Release);
                return self.wait(Work::Half(ring.clone(), halves.clone()));
            }
            if halves.left.fetch_sub(1, Ordering::AcqRel) == 1 {
                ring.give_back(std::slice::from_ref(job));
                halves.done.store(true, Ordering::Release);
            }
        }
    }

    /// Whether the Mac only has no room for it at the moment. An error would be the end for the guest: ext4 gives up its
    /// journal and stays read-only until the next start. So it hears nothing and waits. Swap is another matter: Linux
    /// keeps in memory what it could not write there, and those writes must not hold it up.
    fn passes(&self, error: &io::Error) -> bool {
        is_full(error)
            && self.properties.cache_type() == CacheType::Writeback
            && !self.closing.load(Ordering::SeqCst)
    }

    /// Keeps the work until there is room for it. Reads go on meanwhile, and so do writes to a place that the drive has
    /// already.
    fn wait(self: &Arc<Self>, work: Work) {
        let mut waiting = lock(&self.waiting);
        waiting.list.push(work);
        if !mem::replace(&mut waiting.watched, true) {
            drop(waiting);
            POOL.add(std::iter::once(Work::Watch(self.clone())));
        }
    }

    /// Looks for room until all that waits has found its place.
    fn watch(&self) {
        let start = Instant::now();
        say("geckon: this Mac is full, whatever Linux writes to its disk waits");
        loop {
            thread::sleep(LOOK);
            let closing = self.closing.load(Ordering::SeqCst);
            if !closing && ahead::room(&self.file).is_some_and(|left| left < ROOM) {
                continue;
            }
            let mut waiting = lock(&self.waiting);
            if waiting.list.is_empty() {
                waiting.watched = false;
                break;
            }
            POOL.add(waiting.list.drain(..));
        }
        if !self.closing.load(Ordering::SeqCst) {
            let seconds = start.elapsed().as_secs();
            say(&format!("geckon: there is space again, the disk of Linux went on after {seconds} s"));
        }
    }

    /// Whether the guest gets its answer now. If not, the request has to begin anew later.
    fn is_over(&self, job: &Job, result: io::Result<()>) -> bool {
        match result {
            Err(e) if self.passes(&e) => return false,
            Err(e) => job.fail(e),
            Ok(()) => {}
        }
        true
    }

    fn run(&self, job: &mut Job) -> io::Result<()> {
        if !job.is_good() {
            return Ok(());
        }
        if job.barrier {
            self.flush(true)?;
        }
        self.try_run(job)?;
        if job.flushes() {
            self.flush(true)?;
        }
        Ok(())
    }

    fn try_run(&self, job: &Job) -> io::Result<()> {
        match job.kind {
            VIRTIO_BLK_T_IN => self.transfer(libc::preadv, &job.data, job.offset),
            VIRTIO_BLK_T_OUT => {
                self.write(&job.data, job.offset)?;
                if let Some(view) = &self.view
                    && (1..PAGE as usize).contains(&job.length)
                {
                    view.learn(job.offset, job.length);
                }
                Ok(())
            }
            // See run().
            VIRTIO_BLK_T_FLUSH => Ok(()),
            VIRTIO_BLK_T_GET_ID => {
                let id = self.properties.image_id();
                let place = job.data.first().filter(|place| place.iov_len >= id.len());
                let place = place.ok_or(io::ErrorKind::InvalidInput)?;
                unsafe { place.iov_base.cast::<u8>().copy_from(id.as_ptr(), id.len()) };
                Ok(())
            }
            VIRTIO_BLK_T_DISCARD | VIRTIO_BLK_T_WRITE_ZEROES => {
                let mut range = [0; 16];
                take(&mut job.data.clone(), &mut range).ok_or(io::ErrorKind::InvalidInput)?;
                let sector = u64::from_le_bytes(range[..8].try_into().unwrap());
                let sectors = u32::from_le_bytes(range[8..12].try_into().unwrap());
                let flags = u32::from_le_bytes(range[12..].try_into().unwrap());
                let length = u64::from(sectors) << SECTOR_SHIFT;
                let offset = sector.checked_mul(1 << SECTOR_SHIFT);
                let offset = offset.ok_or(io::ErrorKind::InvalidInput)?;
                let end = if offset.checked_add(length) == Some(self.size) { length.min(END) } else { 0 };
                let mut disk = self.properties.file.write().unwrap();
                if job.kind == VIRTIO_BLK_T_DISCARD {
                    // ext4 discards what a transaction has freed even if its commit has failed. The
                    // next mount brings back the files from before it, with the same blocks.
                    let lost = self.properties.keep.load(Ordering::SeqCst) || self.go_on().is_err();
                    // Nobody needs what is there now, so it doesn't matter if a power cut brings it back.
                    return if lost { Ok(()) } else { disk.discard_to_any(offset, length - end) };
                }
                self.go_on()?;
                let result = if flags & VIRTIO_BLK_WRITE_ZEROES_FLAG_UNMAP != 0 {
                    disk.discard_to_zero(offset, length - end)
                } else {
                    disk.write_zeroes(offset, length - end)
                };
                let result = result.and_then(|()| self.file.write_all_at(&[0; END as usize][..end as usize], self.size - end));
                // Before the guest hears of it. It may have been zeroes that `dirty` doesn't know about.
                self.whole.store(true, Ordering::Release);
                result
            }
            _ => Err(io::ErrorKind::Unsupported.into()),
        }
    }

    /// One flush is enough for everybody who has asked before it begins.
    fn flush(&self, asked: bool) -> io::Result<()> {
        if self.properties.cache_type() != CacheType::Writeback {
            return Ok(());
        }
        let mut state = lock(&self.flushing);
        let needed = state.begun + 1;
        while state.ended < needed {
            self.properties.check()?;
            if self.busy.load(Ordering::Relaxed) {
                state = self.flushed.wait(state).unwrap();
                continue;
            }
            self.busy.store(true, Ordering::Relaxed);
            state.begun += 1;
            let number = state.begun;
            drop(state);
            self.judge(asked);
            let result = self.flush_now();
            state = lock(&self.flushing);
            self.busy.store(false, Ordering::Relaxed);
            POOL.add(state.held.drain(..));
            let stuck = result.as_ref().is_err_and(is_full);
            self.stuck.store(stuck, Ordering::Relaxed);
            match &result {
                Ok(()) => state.ended = number,
                // Nobody knows how far it has got, so the next one begins anew.
                Err(_) if stuck => self.whole.store(true, Ordering::Release),
                Err(e) => self.properties.give_up(e),
            }
            self.flushed.notify_all();
            result?;
        }
        Ok(())
    }

    /// Decides whether the next flushes need help.
    fn judge(&self, asked: bool) {
        if !asked {
            self.helped.store(true, Ordering::Relaxed);
        } else if self.helped.swap(false, Ordering::Relaxed) || self.dirty.size() > HARD {
            if self.hard.runs() {
                self.careful.set(CAREFUL);
            }
            self.hard.set(CAREFUL);
        } else {
            self.hard.set(Duration::ZERO);
            self.careful.set(Duration::ZERO);
        }
    }

    /// Everything that has been written becomes durable.
    fn flush_now(&self) -> io::Result<()> {
        let whole = self.whole.swap(false, Ordering::Acquire);
        let mut pieces = self.dirty.take();
        self.properties.file.write().unwrap().flush()?;
        if let (false, Some(view), Some(aside)) = (whole, &self.view, &self.aside)
            && pieces.iter().all(|&(offset, length)| view.covers(offset, length))
        {
            lock(&self.growing).extend(&self.file, self.size.min(view.size()), &mut pieces);
            let sent = Cleaning::new(view, pieces)?.finish()?;
            return if sent { self.properties.order(aside) } else { self.properties.sync() };
        }
        if let Some(view) = &self.view
            && pieces.len() >= PIECES
        {
            // The flush skips the barrier if there was nothing to write, so it gets the last one.
            pieces.pop();
            Cleaning::new(view, pieces)?.finish()?;
        }
        self.properties.sync()
    }

    /// While ext4 grows, its superblock in memory is ahead of the journal. If it can't commit, it writes
    /// that superblock past the journal, with groups that nobody has described on the disk, and then
    /// there is no way to mount it. So after a failed write nothing may change any more, as if
    /// the power had gone off: the growth survives that.
    fn go_on(&self) -> io::Result<()> {
        if self.strict.load(Ordering::Relaxed) { self.properties.check() } else { Ok(()) }
    }

    fn write(&self, data: &[iovec], offset: u64) -> io::Result<()> {
        self.go_on()?;
        let start = Instant::now();
        let length = data.iter().map(|part| part.iov_len).sum::<usize>();
        let result = self.transfer(libc::pwritev, data, offset);
        if let Err(e) = result {
            // Before the guest hears of it, or its answer to that could still get to the disk.
            if self.strict.load(Ordering::Relaxed) {
                self.properties.give_up(&e);
            }
            return Err(e);
        }
        self.dirty.add(offset, length);
        // macOS is sometimes busy with the drive, then a virtual CPU has to keep away from it.
        if start.elapsed() > SLOW {
            self.slow.set(REST);
        }
        Ok(())
    }

    fn transfer(
        &self,
        call: unsafe extern "C" fn(i32, *const iovec, i32, i64) -> isize,
        data: &[iovec],
        mut offset: u64,
    ) -> io::Result<()> {
        let (mut data, mut left) = (Cow::Borrowed(data), data.iter().map(|part| part.iov_len).sum::<usize>());
        while left > 0 {
            let done = unsafe { call(self.file.as_raw_fd(), data.as_ptr(), data.len() as i32, offset as i64) };
            match done {
                1.. => {
                    (offset, left) = (offset + done as u64, left - done as usize);
                    if left > 0 {
                        data = Cow::Owned(cut(&data, done as usize, left));
                    }
                }
                0 => return Err(io::ErrorKind::UnexpectedEof.into()),
                _ => {
                    let error = io::Error::last_os_error();
                    if error.kind() != io::ErrorKind::Interrupted {
                        return Err(error);
                    }
                }
            }
        }
        Ok(())
    }
}

/// Runs for some time after it has been set.
struct Timer {
    start: Instant,
    /// Nanoseconds since the start.
    until: AtomicU64,
}

impl Timer {
    fn new() -> Self {
        Self {
            start: Instant::now(),
            until: AtomicU64::new(0),
        }
    }

    fn runs(&self) -> bool {
        self.start.elapsed().as_nanos() < self.until.load(Ordering::Relaxed).into()
    }

    fn set(&self, time: Duration) {
        let until = (self.start.elapsed() + time).as_nanos() as u64;
        self.until.store(until, Ordering::Relaxed);
    }
}

/// Threads hold these locks for less time than it takes to fall asleep and wake up.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    for _ in 0..200 {
        if let Ok(guard) = mutex.try_lock() {
            return guard;
        }
        std::hint::spin_loop();
    }
    mutex.lock().unwrap()
}

/// `length` bytes of the data after the first `skip`.
fn cut(data: &[iovec], mut skip: usize, mut length: usize) -> Vec<iovec> {
    let mut result = Vec::with_capacity(data.len());
    for part in data {
        let from = skip.min(part.iov_len);
        let size = (part.iov_len - from).min(length);
        if size > 0 {
            let iov_base = part.iov_base.wrapping_byte_add(from);
            result.push(iovec { iov_base, iov_len: size });
        }
        skip -= from;
        length -= size;
    }
    result
}

/// Moves the beginning of the data to the buffer. None if there isn't enough of it.
fn take(data: &mut Vec<iovec>, buffer: &mut [u8]) -> Option<()> {
    let mut filled = 0;
    while filled < buffer.len() {
        let part = data.first_mut()?;
        let size = part.iov_len.min(buffer.len() - filled);
        unsafe {
            buffer[filled..].as_mut_ptr().copy_from(part.iov_base.cast(), size);
            part.iov_base = part.iov_base.byte_add(size);
        }
        part.iov_len -= size;
        filled += size;
        if part.iov_len == 0 {
            data.remove(0);
        }
    }
    Some(())
}

#[cfg(test)]
#[path = "direct_test.rs"]
mod tests;
