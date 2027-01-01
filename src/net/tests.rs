//! A network test without a virtual machine: net.rs and the sockets of the Mac are real, Linux is a fake.
//!
//! The fake Linux has its own simple TCP, and frames between it and net.rs get lost, get repeated and
//! arrive out of order. The contents are compared on both sides. Linux and the network tell each other about
//! frames and room for them only if the other side asked for it, and only once, as in virtio.
//!
//! Under load macOS loses the end of a stream even on its own loopback without us: the reader sees an ordinary
//! EOF too early. So we write down how many bytes every socket gave and took: the network is responsible for
//! delivering exactly that many.
//!
//! The seed sets sizes, delays and losses. Time is real, so a repeat with the same seed is
//! similar but not identical. The long test: SOAK=seconds SEED=seed cargo test --release -- --ignored

use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, BinaryHeap, HashSet},
    ffi::CStr,
    io::ErrorKind,
    mem::{ManuallyDrop, forget},
    net::{Shutdown, TcpStream},
    ptr::null_mut,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{
            AtomicI32, AtomicUsize,
            Ordering::{Relaxed, SeqCst},
        },
    },
};

use super::{
    calls::{AGAIN, LACK, SILENT},
    tcp::{BUFFER, SCALE, STUCK, WINDOW},
    *,
};
use crate::socket::{CHAIN, SCARCE, change};

/// Room for a frame from the network: number and memory.
type Buffer = (u16, Vec<u8>);

/// Linux memory shared with the network.
#[derive(Default)]
struct Guest {
    /// Frames for the network and those of them it has not returned yet.
    frames: VecDeque<Vec<u8>>,
    held: HashMap<u16, Vec<u8>>,
    last: u16,
    /// Room for frames from the network: free and taken.
    room: Vec<Buffer>,
    taken: HashMap<u16, Vec<u8>>,
    /// Frames from the network and their room. Linux has not heard about the first ones and does not see them.
    sent: Vec<(Vec<u8>, Vec<Buffer>)>,
    received: Vec<(Vec<u8>, Vec<Buffer>)>,
    /// The network asked to be told when there are frames and when there is room.
    wants_frames: bool,
    wants_room: bool,
    /// The threads net and net carry.
    threads: BTreeSet<libc::mach_port_t>,
}

type Start = fn(Wire) -> [Arc<dyn BusWriteAction>; 2];
pub static START: OnceLock<Start> = OnceLock::new();

/// The same as Wire from krun-devices, but without virtio queues.
pub struct Wire {
    guest: Arc<Mutex<Guest>>,
}

impl Wire {
    pub fn receive(&mut self, parts: &mut Vec<iovec>) -> Option<u16> {
        parts.clear();
        let mut guest = self.guest.lock().unwrap();
        let mut frame = guest.frames.pop_front()?;
        let middle = (frame.len() / 2).max(IP + 40);
        let (first, second) = frame.split_at_mut(middle);
        for part in [first, second] {
            parts.push(iovec { iov_base: part.as_mut_ptr().cast(), iov_len: part.len() });
        }
        while guest.held.contains_key(&guest.last) {
            guest.last = guest.last.wrapping_add(1);
        }
        let head = guest.last;
        guest.held.insert(head, frame);
        Some(head)
    }

    pub fn leave(&mut self) {
        let mut guest = self.guest.lock().unwrap();
        let last = guest.last;
        let frame = guest.held.remove(&last).unwrap();
        guest.frames.push_front(frame);
    }

    pub fn release(&mut self, head: u16) {
        let mut frame = self.guest.lock().unwrap().held.remove(&head).expect("a frame was returned twice");
        frame.fill(0xee); // whoever reads it after returning it has made a mistake
    }

    pub fn listen(&mut self) -> bool {
        let mut guest = self.guest.lock().unwrap();
        guest.wants_frames = guest.frames.is_empty();
        !guest.wants_frames
    }

    pub fn reserve(&mut self, size: usize, parts: &mut Vec<(u16, iovec)>) -> bool {
        parts.clear();
        let mut guest = self.guest.lock().unwrap();
        if guest.room.iter().map(|(_, buffer)| buffer.len()).sum::<usize>() < size {
            guest.wants_room = true;
            return false;
        }
        let mut found = 0;
        while found < size {
            let (id, mut buffer) = guest.room.pop().unwrap();
            parts.push((id, iovec { iov_base: buffer.as_mut_ptr().cast(), iov_len: buffer.len() }));
            found += buffer.len();
            guest.taken.insert(id, buffer);
        }
        true
    }

    pub fn send(&mut self, buffers: &[(u16, u32)]) {
        due::UNSEEN.set(true);
        let mut guest = self.guest.lock().unwrap();
        let (mut frame, mut place) = (Vec::new(), Vec::new());
        for &(id, size) in buffers {
            let buffer = guest.taken.remove(&id).unwrap();
            frame.extend(&buffer[..size as usize]);
            place.push((id, buffer));
        }
        assert!(frame.is_empty() || u16::from_le_bytes([frame[10], frame[11]]) as usize == buffers.len());
        guest.sent.push((frame, place));
    }

    pub fn signal(&mut self) -> bool {
        due::UNSEEN.set(false);
        let mut guest = self.guest.lock().unwrap();
        if matches!(thread::current().name(), Some("net" | "net carry")) {
            guest.threads.insert(unsafe { libc::pthread_mach_thread_np(libc::pthread_self()) });
        }
        let mut sent = take(&mut guest.sent);
        guest.received.append(&mut sent);
        true
    }
}

/// Instead of krun_devices::due: remembers who waits and whose answer has come.
pub mod due {
    use super::{AtomicUsize, SeqCst, thread};
    use std::cell::{Cell, RefCell};

    thread_local! {
        pub static SAID: RefCell<Option<Vec<(&'static str, u64)>>> = const { RefCell::new(None) };
        /// Whose port was asked last.
        pub static PORT: Cell<u64> = const { Cell::new(0) };
        /// There are frames that Linux has not been told about yet.
        pub static UNSEEN: Cell<bool> = const { Cell::new(false) };
    }

    fn say(what: &'static str, id: u64) {
        SAID.with_borrow_mut(|said| {
            if let Some(said) = said {
                said.push((what, id))
            }
        });
    }

    pub fn asks(id: u64, port: u64) {
        say("asked", id);
        PORT.set(port);
    }

    pub fn answered(id: u64) {
        say("answer", id);
    }

    /// How often the thread net has told it, and how often the others.
    pub static TOLD: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];

    pub fn tell() {
        TOLD[(thread::current().name() != Some("net")) as usize].fetch_add(1, SeqCst);
        assert!(!UNSEEN.get(), "Linux gets the request first, and only then macOS hears of it");
    }
}

/// The port of the socket that the network uses, and the port of the program on the Mac.
type Pair = (u16, u16);

/// How many bytes the sockets gave to the network and how many they took.
static SOCKETS: Mutex<BTreeMap<Pair, [usize; 2]>> = Mutex::new(BTreeMap::new());

fn count(socket: RawFd, way: usize, size: isize) -> isize {
    let socket = ManuallyDrop::new(unsafe { TcpStream::from_raw_fd(socket) });
    if size > 0
        && let (Ok(near), Ok(far)) = (socket.local_addr(), socket.peer_addr())
    {
        SOCKETS.lock().unwrap().entry((near.port(), far.port())).or_default()[way] += size as usize;
    }
    size
}

pub unsafe fn readv(socket: RawFd, parts: *const iovec, length: i32) -> isize {
    count(socket, 0, unsafe { libc::readv(socket, parts, length) })
}

/// This socket runs out of network memory once. Like the real macOS it takes CHAIN bytes of a long write, but does not
/// say so. macOS has two errors for this, they come in turns.
static STARVED: AtomicI32 = AtomicI32::new(-1);
static HUNGERS: AtomicUsize = AtomicUsize::new(0);

pub unsafe fn writev(socket: RawFd, parts: *const iovec, length: i32) -> isize {
    if STARVED.compare_exchange(socket, -1, SeqCst, SeqCst).is_ok() {
        let first = unsafe { *parts };
        if first.iov_len > CHAIN {
            assert_eq!(unsafe { libc::write(socket, first.iov_base, CHAIN) }, CHAIN as isize);
        }
        let error = [libc::ENOBUFS, libc::ENOMEM][HUNGERS.fetch_add(1, SeqCst) % 2];
        unsafe { *libc::__error() = error };
        return -1;
    }
    count(socket, 1, unsafe { libc::writev(socket, parts, length) })
}

/// By this many milliseconds the network sees those it talks to farther away than they really are.
static FAR: AtomicI32 = AtomicI32::new(0);

pub unsafe fn getsockopt(socket: RawFd, level: i32, name: i32, info: *mut libc::c_void, size: *mut u32) -> i32 {
    let result = unsafe { libc::getsockopt(socket, level, name, info, size) };
    unsafe { (*info.cast::<libc::tcp_connection_info>()).tcpi_srtt += FAR.load(SeqCst) as u32 };
    result
}

/// How many free ports the Mac has left, negative means unlimited. And how many times there was no port.
static PORTS: AtomicI32 = AtomicI32::new(-1);
static NO_PORT: AtomicI32 = AtomicI32::new(0);

pub unsafe fn connect(socket: RawFd, address: *const libc::sockaddr, size: u32) -> i32 {
    if PORTS.fetch_update(SeqCst, SeqCst, |left| (left >= 0).then(|| 0.max(left - 1))) == Ok(0) {
        let error = LACK[NO_PORT.fetch_add(1, SeqCst) as usize % LACK.len()]; // each in turn
        unsafe { *libc::__error() = error };
        return -1;
    }
    unsafe { libc::connect(socket, address, size) }
}

/// All threads of the network are asleep. One that waits in line for a processor is not asleep.
fn asleep(guest: &Guest) -> bool {
    guest.threads.len() > CARRIERS
        && guest.threads.iter().all(|&thread| {
            let mut info: libc::thread_basic_info = unsafe { zeroed() };
            let mut size = libc::THREAD_BASIC_INFO_COUNT;
            unsafe { libc::thread_info(thread, libc::THREAD_BASIC_INFO as u32, (&raw mut info).cast(), &mut size) };
            info.run_state == libc::TH_STATE_WAITING
        })
}

/// The network has work to do. Its threads must not all be asleep then.
fn unfinished(net: &Mutex<Net>) -> bool {
    let Ok(net) = net.try_lock() else { return false };
    let overdue = net.check.is_some_and(|at| at.elapsed() > Duration::from_millis(100));
    net.unfinished() || !net.heavy.is_empty() || overdue
}

/// Starts net.rs. Returns the memory of Linux, the network and the address where the container port is open on the Mac.
fn start() -> (Arc<Mutex<Guest>>, Arc<Shared>, SocketAddr) {
    let (near, far) = UnixStream::pair().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    super::send(&far, OPEN_TCP, INNER, Some(listener.as_raw_fd())).unwrap();

    let guest = Guest { room: (0..256).map(|id| (id, vec![0; 4096])).collect(), ..Default::default() };
    let guest = Arc::new(Mutex::new(guest));
    let shared = launch(Wire { guest: guest.clone() }, near);
    let address = listener.local_addr().unwrap();
    // For the network a closed socket means the end of the program, and macOS spoils a port that was handed over and
    // closed on our side at once: connections from it say EOF right away.
    forget((far, listener));
    (guest, shared, address)
}

fn mix(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// The contents of a stream depend on the seed and the position.
fn content(seed: u64, from: usize, size: usize) -> Vec<u8> {
    let words = from / 8..(from + size).div_ceil(8);
    let mut data: Vec<u8> = words.flat_map(|at| mix(seed ^ (at as u64) << 20).to_le_bytes()).collect();
    data.drain(..from % 8);
    data.truncate(size);
    data
}

struct Random(u64);

impl Random {
    fn below(&mut self, most: usize) -> usize {
        self.0 = self.0.wrapping_add(1);
        (mix(self.0) % most as u64) as usize
    }

    fn one<T: Copy>(&mut self, list: &[T]) -> T {
        list[self.below(list.len())]
    }

    fn chance(&mut self, part: f64) -> bool {
        (self.below(1 << 30) as f64) < part * (1 << 30) as f64
    }
}

/// The container port.
const INNER: u16 = 80;
/// This much at the start of a stream tells the program on the Mac how to behave.
const HEAD: usize = 32;
/// After how long Linux sends again what was not acknowledged.
const REPEAT: Duration = Duration::from_millis(200);
/// How many frames at once Linux can give to the network.
const QUEUE: usize = 256;

/// The program has only one number for the socket with commands, so we test the networks one at a time.
pub static ALONE: Mutex<()> = Mutex::new(());

/// How a connection ends.
#[derive(Clone, Copy, PartialEq, Debug)]
enum End {
    /// Sent all of its own, read all of the other side's.
    Close,
    /// Waited for the acknowledgement and broke the connection.
    Reset,
    /// Reset the connection right after the last data. On the way the reset can overtake it.
    Drop,
    /// Waited for the acknowledgement of the FIN too, and then vanished together with the socket.
    Exit,
    /// The program on the Mac broke the connection itself.
    Cut,
}

/// A connection from the side of Linux. Positions in the streams are counted from zero.
struct Conn {
    seed: u64,
    own: SocketAddrV4,
    other: SocketAddrV4,
    /// The Mac opened the connection.
    inward: bool,
    end: End,
    data: Vec<u8>,
    first: u32,
    open: bool,
    acknowledged: usize,
    sent: usize,
    highest: usize,
    allowed: usize,
    timer: Instant,
    /// How many times we had to send again although the network had received everything and was asleep.
    repeats: usize,

    /// How much we expect from the Mac.
    want: usize,
    other_first: u32,
    got: Vec<u8>,
    later: BTreeMap<usize, (Vec<u8>, bool)>,
    /// At what position the FIN came.
    finished: Option<usize>,
    unread: usize,
    capacity: usize,
    promised: usize,
    reset: bool,
}

impl Conn {
    fn new(own: SocketAddrV4, other: SocketAddrV4, seed: u64, now: Instant) -> Self {
        Conn {
            seed,
            own,
            other,
            inward: false,
            end: End::Reset,
            data: Vec::new(),
            first: 0,
            open: false,
            acknowledged: 0,
            sent: 0,
            highest: 0,
            allowed: 0,
            timer: now,
            repeats: 0,
            want: 0,
            other_first: 0,
            got: Vec::new(),
            later: BTreeMap::new(),
            finished: None,
            unread: 0,
            capacity: 0,
            promised: 0,
            reset: false,
        }
    }

    /// An old connection that the network has forgotten and Linux still remembers. `seq` is the number of the new SYN.
    fn forgotten(own: SocketAddrV4, other: SocketAddrV4, seq: u32, number: u32, now: Instant) -> Self {
        Conn {
            open: true,
            first: number,
            other_first: seq.wrapping_add((1 << 30) + number),
            data: vec![0; 100],
            capacity: 60_000,
            ..Conn::new(own, other, 0, now)
        }
    }

    fn window(&self) -> usize {
        self.capacity.saturating_sub(self.unread) >> 7 << 7
    }

    /// Will the container finish its stream.
    fn fin(&self) -> bool {
        matches!(self.end, End::Close | End::Exit)
    }

    /// Length of the stream with the FIN.
    fn total(&self) -> usize {
        self.data.len() + self.fin() as usize
    }

    fn delivered(&self) -> bool {
        self.acknowledged == self.total()
    }

    /// A frame with data from position from.
    fn frame(&self, flags: u8, from: usize, size: usize) -> Vec<u8> {
        let (seq, window, options): (u32, usize, &[u8]) = match flags & SYN {
            0 => (self.first.wrapping_add(1 + from as u32), self.window() >> 7, &[]),
            _ => (self.first, 65535, &[2, 4, 5, 180, 1, 3, 3, 7]),
        };
        let mut frame = vec![0; VNET];
        frame.extend(OWN_MAC);
        frame.extend(GUEST_MAC);
        frame.extend(0x0800u16.to_be_bytes());
        let mut ip = [0u8; 20];
        (ip[0], ip[8], ip[9]) = (0x45, 64, 6);
        ip[2..4].copy_from_slice(&((40 + options.len() + size) as u16).to_be_bytes());
        ip[12..16].copy_from_slice(&self.own.ip().octets());
        ip[16..20].copy_from_slice(&self.other.ip().octets());
        frame.extend(ip);
        frame.extend(self.own.port().to_be_bytes());
        frame.extend(self.other.port().to_be_bytes());
        frame.extend(seq.to_be_bytes());
        frame.extend(if flags & ACK != 0 { self.expected() } else { 0 }.to_be_bytes());
        frame.extend([((20 + options.len() as u8) / 4) << 4, flags]);
        frame.extend((window as u16).to_be_bytes());
        frame.extend([0; 4]);
        frame.extend(options);
        if size > 0 {
            frame.extend(&self.data[from..from + size]);
        }
        frame
    }

    fn answer(&self) -> Vec<u8> {
        self.frame(ACK, self.sent, 0)
    }

    /// The number we expect from the network.
    fn expected(&self) -> u32 {
        self.other_first.wrapping_add(1 + self.got.len() as u32 + self.finished.is_some() as u32)
    }

    /// Parses the TCP header and data from the network. Returns the reply.
    fn receive(&mut self, packet: &[u8], now: Instant) -> Option<Vec<u8>> {
        let (seq, ack, flags) = (be32(&packet[4..]), be32(&packet[8..]), packet[13]);
        let window = be16(&packet[14..]) as usize;
        let data = &packet[(packet[12] >> 4) as usize * 4..];
        if flags & RST != 0 {
            // Linux does not accept a break with a wrong number, it asks again.
            let own = if self.open || self.inward { seq == self.expected() } else { ack == self.first.wrapping_add(1) };
            self.reset |= own;
            return (self.open && !own).then(|| self.answer());
        }
        if self.inward && !self.open {
            if flags & SYN != 0 {
                (self.other_first, self.allowed) = (seq, window);
                return Some(self.frame(SYN | ACK, 0, 0));
            }
            self.open = ack == self.first.wrapping_add(1);
        }
        if flags & SYN != 0 {
            if !self.open && ack == self.first.wrapping_add(1) {
                (self.open, self.other_first, self.allowed) = (true, seq, window);
            }
            return self.open.then(|| self.answer());
        }
        if !self.open {
            return None;
        }
        let done = ack.wrapping_sub(self.first.wrapping_add(1)) as usize;
        if (self.acknowledged..=self.highest).contains(&done) {
            if done > self.acknowledged {
                (self.acknowledged, self.sent, self.timer) = (done, self.sent.max(done), now);
            }
            self.allowed = window << 7;
        }
        if data.is_empty() && flags & FIN == 0 {
            return None;
        }
        let ahead = seq.wrapping_sub(self.other_first.wrapping_add(1 + self.got.len() as u32)) as i32 as isize;
        if self.finished.is_none() && (0..=self.window() as isize).contains(&(ahead + data.len() as isize)) {
            let at = self.got.len().checked_add_signed(ahead).unwrap();
            self.later.insert(at, (data.to_vec(), flags & FIN != 0));
            while self.finished.is_none()
                && let Some((&at, _)) = self.later.first_key_value()
                && at <= self.got.len()
            {
                let (data, fin) = self.later.remove(&at).unwrap();
                let known = self.got.len() - at;
                if known <= data.len() {
                    self.got.extend(&data[known..]);
                    self.unread += data.len() - known;
                    self.finished = fin.then_some(self.got.len());
                }
            }
        }
        self.promised = self.window();
        Some(self.answer())
    }

    /// The program reads, the network gets the next chunks. `silent`: there is no more reason to wait for the network.
    fn work(&mut self, now: Instant, random: &mut Random, silent: impl Fn() -> bool, frames: &mut Vec<Vec<u8>>) {
        if !self.open {
            assert!(!self.reset, "the connection was refused");
            if now - self.timer > REPEAT {
                self.timer = now;
                frames.push(self.frame(if self.inward { SYN | ACK } else { SYN }, 0, 0));
            }
            return;
        }
        if self.unread > 0 && random.chance(0.3) {
            self.unread -= random.below(self.unread + 1).max(self.unread.min(1000));
            if self.promised < 1500 && self.window() >= self.capacity / 2 {
                self.promised = self.window();
                frames.push(self.answer());
            }
        }
        if self.acknowledged < self.sent && now - self.timer > REPEAT {
            (self.sent, self.timer) = (self.acknowledged, now);
            self.repeats += silent() as usize;
        }
        // Into a closed window we send one byte at a time: that is how Linux learns that it has opened.
        while self.sent < self.total() && self.sent - self.acknowledged < self.allowed.max(1) {
            let allowed = self.allowed.max(1) - (self.sent - self.acknowledged);
            let left = self.data.len().saturating_sub(self.sent);
            let most = random.one(&[1000, 1448, 60000]);
            let size = (1 + random.below(most)).min(allowed).min(left);
            let fin = self.fin() && size == left && allowed > size;
            if size == 0 && !fin {
                break;
            }
            if self.acknowledged == self.sent {
                self.timer = now;
            }
            frames.push(self.frame(if fin { FIN | ACK } else { ACK }, self.sent.min(self.data.len()), size));
            self.sent += size + fin as usize;
            self.highest = self.highest.max(self.sent);
            if random.chance(0.2) {
                break;
            }
        }
    }

    /// Checks what was received. Returns true if the connection is over, or what is wrong.
    fn over(&self) -> Result<bool, &'static str> {
        // If the last acknowledgement was lost, the network has already forgotten the connection and answers RST.
        let over = self.reset || if self.end == End::Drop { self.sent == self.total() } else { self.delivered() };
        if self.end == End::Cut {
            return Ok(self.reset);
        }
        if self.reset && self.end != End::Exit && (self.end != End::Close || self.finished.is_none()) {
            return Err("the network broke the connection");
        }
        if self.end != End::Close {
            return Ok(over);
        }
        let Some(at) = self.finished else { return Ok(false) };
        if at > self.want || self.got != content(!self.seed, 0, at) {
            return Err("corrupted data in the container");
        }
        Ok(over)
    }
}

/// What the programs on the Mac received: how many bytes, how it ended and which ports the socket has.
type Reports = Arc<Mutex<HashMap<u64, (usize, String, Pair)>>>;

/// A program on the Mac. At the start of a stream the container writes the seed, how much to send it, how to behave and
/// after which byte to break the connection.
fn serve(mut socket: TcpStream, pair: Pair, reports: Reports) {
    // macOS can also lose a break that comes from the network.
    super::ask(socket.as_raw_fd());
    let mut head = [0; HEAD];
    if let Err(error) = socket.read_exact(&mut head) {
        return eprintln!("the program on the Mac did not get even the start: {error}");
    }
    let word = |at: usize| u64::from_le_bytes(head[at..at + 8].try_into().unwrap());
    let (seed, size, slow, tiny) = (word(0), word(8) as usize, word(16) & 1 != 0, word(16) & 2 != 0);
    let cut = word(24) as usize;
    let mut writer = socket.try_clone().unwrap();
    let sender = thread::spawn(move || {
        let (mut random, mut sent) = (Random(seed), 0);
        while sent < size {
            let part = (1 + random.below(if tiny { 1500 } else { 200_000 })).min(size - sent);
            if writer.write_all(&content(!seed, sent, part)).is_err() {
                return;
            }
            sent += part;
        }
        if cut == 0 {
            let _ = writer.shutdown(Shutdown::Write);
        }
    });
    if slow {
        thread::sleep(Duration::from_millis(100));
    }
    let (mut got, mut buffer) = (head.len(), vec![0; 65536]);
    let end = loop {
        if cut > 0 && got >= cut {
            let _ = sender.join();
            if word(16) & 4 != 0 {
                // Under load macOS loses an RST even on its own loopback, and nobody will send it again. Here it is
                // lost for certain: we forbid the socket to use the loopback.
                let other = unsafe { libc::if_nametoindex(c"en0".as_ptr()) };
                option(socket.as_raw_fd(), libc::IPPROTO_IP, libc::IP_BOUND_IF, &other);
            }
            let linger = libc::linger { l_onoff: 1, l_linger: 0 };
            option(socket.as_raw_fd(), libc::SOL_SOCKET, libc::SO_LINGER, &linger);
            drop(socket);
            reports.lock().unwrap().insert(seed, (got, "break".into(), pair));
            return;
        }
        match socket.read(&mut buffer) {
            Ok(0) => break "EOF".into(),
            Ok(size) if buffer[..size] != content(seed, got, size)[..] => break format!("corrupted after {got}"),
            Ok(size) => got += size,
            Err(error) => break format!("{:?}", error.kind()),
        }
        if slow {
            thread::sleep(Duration::from_micros(300));
        }
    };
    let _ = sender.join();
    reports.lock().unwrap().insert(seed, (got, end, pair));
}

/// The Linux port and the network port that the frame belongs to.
fn ports(frame: &[u8], to_linux: bool) -> (u16, u16) {
    let (from, to) = (be16(&frame[IP + 20..]), be16(&frame[IP + 22..]));
    if to_linux { (to, from) } else { (from, to) }
}

/// The road between Linux and the network.
#[derive(Clone, Copy, Debug)]
struct Road {
    loss: f64,
    twice: f64,
    /// A delay of up to this many microseconds, different for every frame.
    delay: usize,
}

/// Runs `count` connections, up to `together` at a time.
fn play(seed: u64, count: usize, together: usize, road: Road) {
    let _alone = ALONE.lock();
    SOCKETS.lock().unwrap().clear();
    let mut random = Random(mix(seed));
    let (guest, shared, published) = start();
    let (room, frames) = (Room { events: shared.events }, Frames(shared.clone()));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let to = SocketAddrV4::new(HOST, listener.local_addr().unwrap().port());
    let reports = Reports::default();
    // So many connections broke before the program accepted them or learned
    // that it was connected: this is all that macOS tells about them.
    let missed = Arc::new(AtomicUsize::new(0));
    let (own, count_missed) = (reports.clone(), missed.clone());
    thread::spawn(move || {
        loop {
            match listener.accept() {
                Ok((socket, peer)) => {
                    let (own, pair) = (own.clone(), (peer.port(), to.port()));
                    thread::spawn(move || serve(socket, pair, own));
                }
                Err(error) if error.kind() == ErrorKind::ConnectionAborted => _ = count_missed.fetch_add(1, SeqCst),
                Err(error) => panic!("accept: {error}"),
            }
        }
    });

    let fail = |error: &str, conn: &Conn| -> ! {
        thread::sleep(Duration::from_millis(300)); // let the program on the Mac say what it saw too
        let report = reports.lock().unwrap().get(&conn.seed).cloned();
        let bytes = report.as_ref().and_then(|(_, _, pair)| SOCKETS.lock().unwrap().get(pair).copied());
        let (net, linux) = (lock(&shared.net), guest.lock().unwrap());
        let tcp = net.flows.get(&(conn.own, conn.other)).and_then(|id| net.tcp.get(id));
        let state = tcp.map(|tcp| (&tcp.stage, tcp.blocked, tcp.writing, tcp.backlog.len(), tcp.ack, tcp.queued));
        println!(
            "the network: no room {}, frames for Linux {}, for the network {}, not returned {}, tasks {}, connection {state:?}",
            net.full,
            net.late.len(),
            linux.frames.len(),
            linux.held.len(),
            net.heavy.len()
        );
        panic!(
            "seed {seed}, {road:?}: {error}. {:?} {}, opened by the Mac: {}, sent {} of {}, acknowledged {}, received \
             {} of {}, FIN {:?}, program {report:?}, the socket gave and took {bytes:?}",
            conn.end,
            conn.seed,
            conn.inward,
            conn.sent,
            conn.total(),
            conn.acknowledged,
            conn.got.len(),
            conn.want,
            conn.finished
        );
    };
    let begin = Instant::now();
    // The clock of Linux stands still when Linux does: otherwise on a busy machine it would send again something whose
    // answer has already come but has not been handled yet.
    let (mut now, mut last) = (begin, begin);
    let mut conns: HashMap<(u16, u16), Conn> = HashMap::new();
    // Connected from the Mac, but have not reached the container yet.
    let mut coming: VecDeque<Conn> = VecDeque::new();
    // For these ports a SYN from the network has already come, and for these there already is a new connection.
    let (mut asked, mut known) = (HashSet::new(), HashSet::new());
    let mut forgotten: HashMap<(u16, u16), Conn> = HashMap::new();
    let mut expected = Vec::new();
    // Frames on the way: when it arrives, its number, whether it is for Linux, the frame itself.
    let mut path = BinaryHeap::new();
    let mut number = 0u64;
    // Frames for which there was no room in the queue to the network.
    let mut line = VecDeque::new();
    let mut progress = ((0, 0), begin);
    // Since when frames were announced and the network sleeps, and since when it sleeps although there is work.
    let (mut stuck, mut dozing): (Option<Instant>, Option<Instant>) = (None, None);
    let mut sent = Vec::new();
    let mut repeats = 0;
    // Streams that ended too early: how much came to Linux.
    let mut short = HashMap::new();
    while expected.len() < count || conns.len() + coming.len() + path.len() + line.len() > 0 {
        let real = Instant::now();
        now += (real - last).min(Duration::from_millis(5));
        last = real;
        let state = || {
            let guest = guest.lock().unwrap();
            let idle = asleep(&guest);
            // Asleep, while frames for Linux are ready and it was not told, or while not everything is done.
            (idle, idle && (!guest.sent.is_empty() || unfinished(&shared.net)))
        };
        let (idle, doze) = state();
        dozing = if doze { dozing.or(Some(now)) } else { None };
        if dozing.is_some_and(|since| now - since > Duration::from_millis(10)) {
            // On a busy machine the network threads may wait all this time for the lock we take, or for a processor.
            // We stay out of their way and count only the pauses after which we ourselves were woken in time.
            let (start, mut calm) = (Instant::now(), 0);
            let wakes = loop {
                let pause = Instant::now();
                thread::sleep(Duration::from_millis(2));
                calm += (pause.elapsed() < Duration::from_millis(4)) as u32;
                if !state().1 || calm == 20 || start.elapsed() > Duration::from_secs(5) {
                    break !state().1;
                }
            };
            assert!(wakes, "seed {seed}, {road:?}: the network has work to do, but sleeps");
            dozing = None;
        }
        while expected.len() < count && conns.len() + coming.len() < together {
            let own = SocketAddrV4::new(GUEST, 30000 + (expected.len() % 30000) as u16);
            let mut conn = Conn::new(own, to, mix(seed ^ (expected.len() as u64 + 1) << 32), now);
            let sizes = [0, 1, 1000, 30_000, 200_000, 1_500_000];
            conn.end = random.one(&[End::Close, End::Close, End::Close, End::Reset, End::Drop, End::Exit, End::Cut]);
            if conn.end == End::Drop && road.loss > 0.0 {
                conn.end = End::Reset; // nobody is left to repeat what gets lost
            }
            conn.want = match conn.end {
                End::Close => random.one(&sizes) + random.below(1000),
                End::Cut => 0,
                _ => random.one(&[0, 1000]),
            };
            conn.capacity = random.one(if conn.want < 40_000 { &[3000, 60_000, 1_000_000] } else { &[60_000, 1_000_000] });
            conn.data = content(conn.seed, 0, HEAD + random.one(&sizes) + random.below(1000));
            let cut = if conn.end == End::Cut { HEAD + random.below(conn.data.len() - HEAD + 1) } else { 0 };
            let head = [conn.seed, conn.want as u64, random.below(8) as u64, cut as u64];
            for (at, word) in head.iter().enumerate() {
                conn.data[at * 8..at * 8 + 8].copy_from_slice(&word.to_le_bytes());
            }
            // Numbers often wrap around zero in the middle of a stream.
            let near = 0u32.wrapping_sub(random.below(conn.data.len() + 100) as u32);
            conn.first = if random.chance(0.3) { near } else { conn.seed as u32 };
            expected.push((conn.seed, conn.end, if cut > 0 { cut } else { conn.data.len() }));
            conn.inward = random.chance(0.5);
            if conn.inward {
                coming.push_back(conn);
                let (reports, missed) = (reports.clone(), missed.clone());
                thread::spawn(move || match TcpStream::connect(published) {
                    Ok(socket) => {
                        let pair = (published.port(), socket.local_addr().unwrap().port());
                        serve(socket, pair, reports);
                    }
                    Err(error) if error.kind() == ErrorKind::ConnectionReset => _ = missed.fetch_add(1, SeqCst),
                    Err(error) => panic!("connect: {error}"),
                });
            } else {
                sent.push(conn.frame(SYN, 0, 0));
                conns.insert((own.port(), to.port()), conn);
            }
        }

        let mut travel = |path: &mut BinaryHeap<_>, random: &mut Random, frame: Vec<u8>, to_linux: bool| {
            // Nobody repeats an RST, and without it we cannot check a break.
            let reset = frame[IP + 33] & RST != 0;
            for copy in 0..1 + random.chance(road.twice) as usize {
                if reset || !random.chance(road.loss) {
                    number += 1;
                    let delay = road.delay * [1, 10][copy]; // a repeat may come much later
                    let at = now + Duration::from_micros(random.below(delay + 1) as u64);
                    path.push(Reverse((at, number, to_linux, frame.clone())));
                }
            }
        };
        let (received, more) = {
            let mut guest = guest.lock().unwrap();
            let (received, place): (Vec<_>, Vec<_>) = take(&mut guest.received).into_iter().unzip();
            guest.room.extend(place.into_iter().flatten());
            let more = !received.is_empty() && take(&mut guest.wants_room);
            (received, more)
        };
        if more {
            room.execute();
        }
        let mut busy = !received.is_empty();
        received.into_iter().for_each(|frame| travel(&mut path, &mut random, frame, true));

        while path.peek().is_some_and(|Reverse((at, ..))| *at <= now) {
            let Some(Reverse((_, _, to_linux, frame))) = path.pop() else { break };
            busy = true;
            if !to_linux {
                line.push_back(frame);
                continue;
            }
            let packet = &frame[IP + 20..];
            let other = SocketAddrV4::new(address(&frame[IP + 12..]), be16(packet));
            let own = SocketAddrV4::new(address(&frame[IP + 16..]), be16(&packet[2..]));
            let key = ports(&frame, true);
            // A late repeat of a SYN must not take somebody else's connection.
            if packet[13] & (SYN | ACK) == SYN && !known.contains(&key) && !forgotten.contains_key(&key) {
                if asked.insert(key) && random.chance(0.2) {
                    let old = Conn::forgotten(own, other, be32(&packet[4..]), random.below(1 << 31) as u32, now);
                    if random.chance(0.5) {
                        sent.push(old.frame(ACK, 0, old.data.len()));
                    }
                    forgotten.insert(key, old);
                } else if let Some(conn) = coming.pop_front() {
                    known.insert(key);
                    conns.insert(key, Conn { own, other, ..conn });
                }
            }
            if let Some(old) = forgotten.get_mut(&key) {
                sent.extend(old.receive(packet, now));
                if old.reset {
                    forgotten.remove(&key);
                }
                continue;
            }
            let answer = match conns.get_mut(&key) {
                Some(conn) => conn.receive(packet, now),
                None if packet[13] & RST != 0 => None,
                None => {
                    let mut gone = Conn::new(own, other, 0, now);
                    gone.first = be32(&packet[8..]).wrapping_sub(1);
                    Some(gone.frame(RST, 0, 0))
                }
            };
            sent.extend(answer);
        }

        for (&key, conn) in &mut conns {
            let moving = || path.iter().any(|Reverse((_, _, to_linux, frame))| ports(frame, *to_linux) == key);
            let silent = || idle && !moving() && !line.iter().any(|frame| ports(frame, false) == key);
            conn.work(now, &mut random, silent, &mut sent);
        }
        conns.retain(|_, conn| {
            let over = conn.open && conn.over().unwrap_or_else(|error| fail(error, conn));
            repeats += if over { conn.repeats } else { 0 };
            if over && conn.end == End::Close && conn.got.len() < conn.want {
                short.insert(conn.seed, conn.got.len());
            }
            if over && matches!(conn.end, End::Reset | End::Drop) {
                sent.push(conn.frame(RST | ACK, conn.sent, 0));
            }
            !over
        });
        busy |= !sent.is_empty();
        sent.drain(..).for_each(|frame| travel(&mut path, &mut random, frame, false));

        let (more, lost) = {
            let mut guest = guest.lock().unwrap();
            let free = QUEUE.saturating_sub(guest.frames.len() + guest.held.len()).min(line.len());
            guest.frames.extend(line.drain(..free));
            let lost = free == 0 && !guest.frames.is_empty() && !guest.wants_frames && asleep(&guest);
            (free > 0 && take(&mut guest.wants_frames), lost)
        };
        if more {
            frames.execute();
        } else if !busy {
            thread::sleep(Duration::from_micros(20));
        }
        stuck = if lost { stuck.or(Some(now)) } else { None };
        let long = stuck.is_some_and(|since| now - since > Duration::from_millis(500));
        assert!(!long, "seed {seed}, {road:?}: the network was told about frames, but sleeps");

        let state = (expected.len(), conns.values().map(|conn| conn.acknowledged + conn.got.len()).sum::<usize>());
        if state != progress.0 {
            progress = (state, now);
        }
        if now - progress.1 > Duration::from_secs(15) {
            let count = conns.len() + coming.len();
            fail(&format!("{count} connections are stuck"), conns.values().chain(&coming).next().unwrap());
        }
    }

    assert!(forgotten.is_empty(), "seed {seed}, {road:?}: old connections are not broken");
    // If no frames were lost, there is nothing to send again.
    assert!(road.loss > 0.0 || repeats == 0, "seed {seed}, {road:?}: Linux had to send again {repeats} times");
    // A program on the Mac must receive everything the network acknowledged, and Linux must get all its frames back.
    let until = Instant::now() + Duration::from_secs(20);
    let left = || {
        let guest = guest.lock().unwrap();
        guest.frames.len() + guest.held.len()
    };
    let done = || reports.lock().unwrap().len() + missed.load(SeqCst) >= count && left() == 0;
    while !done() && Instant::now() < until {
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(left(), 0, "seed {seed}, {road:?}: the network did not return the frames");
    let net = lock(&shared.net);
    let sum = |of: fn(&Tcp) -> usize| net.tcp.values().map(of).sum::<usize>();
    let counted = (sum(|tcp| tcp.counted), sum(|tcp| tcp.bulk as usize), sum(|tcp| tcp.lent));
    assert_eq!((net.flying, net.bulk, net.lent), counted, "seed {seed}, {road:?}: closed connections were not subtracted");
    drop(net);
    let (reports, mut missed, sockets) = (reports.lock().unwrap(), missed.load(SeqCst), SOCKETS.lock().unwrap());
    let mut lost = 0;
    for (seed_of, end, size) in expected {
        let Some((got, how, pair)) = reports.get(&seed_of) else {
            assert!(matches!(end, End::Reset | End::Drop) && missed > 0, "seed {seed}, {road:?}: {end:?} {seed_of}: there was no program");
            missed -= 1;
            continue;
        };
        let [read, written] = sockets.get(pair).copied().unwrap_or_default();
        let whole = match end {
            End::Close => *got == size && how == "EOF",
            End::Cut => *got >= size && how == "break",
            _ => *got == size,
        };
        // The socket took everything, and the program saw an ordinary end too early: macOS lost the rest.
        let cut = !whole && *got < size && written == size && how == "EOF";
        assert!(
            whole || cut,
            "seed {seed}, {road:?}: {end:?} {seed_of}: sent {size}, the socket took {written}, the program on the Mac \
             got {got}, end {how}"
        );
        let came = short.get(&seed_of);
        assert!(
            came.is_none_or(|came| *came == read),
            "seed {seed}, {road:?}: {end:?} {seed_of}: the socket gave {read}, but Linux received {came:?}"
        );
        lost += cut as usize + came.is_some() as usize;
    }
    assert!(lost * 50 <= count, "seed {seed}, {road:?}: macOS cut {lost} streams short");
    println!(
        "seed {seed}, {road:?}: {count} connections in {:.1} s, sent again {repeats}, cut short by macOS {lost}",
        begin.elapsed().as_secs_f32()
    );
}

fn wire(guest: &Arc<Mutex<Guest>>) -> Wire {
    Wire { guest: guest.clone() }
}

/// Does everything that the network threads would do.
fn work(net: &mut Net) {
    net.frames = true;
    net.turn(&[]);
    while let Some(mut work) = net.work.pop() {
        work.run(false);
        if let Work::Fill { pieces, .. } = &work {
            pieces.iter().for_each(|piece| net.wire.send(&piece.copy()));
        }
        net.done(work);
    }
}

#[test]
fn short_buffer() {
    let guest = Arc::new(Mutex::new(Guest { room: vec![(1, vec![0; 4096]), (2, vec![0; 8])], ..Default::default() }));
    assert!(emit(&mut wire(&guest), &mut Vec::new(), &[1; 100], [&[], &[]]));
    let guest = guest.lock().unwrap();
    let (frame, place) = &guest.sent[0];
    assert!(frame.is_empty() && place.len() == 2, "the frame is lost, the buffers came back");
}

#[test]
fn free_ports() {
    let _alone = ALONE.lock();
    let mut net = Net::new(wire(&Default::default()), None);
    let address = |port| SocketAddrV4::new(GATEWAY, port);
    let inner = |port| SocketAddrV4::new(GUEST, port);
    net.flows.insert((inner(INNER), address(65535)), FIRST_ID);
    let client = Client { port: INNER, address: address(1).into(), used: Instant::now() };
    net.clients.insert(65534, client);
    assert_eq!(net.free_port(inner(INNER), GATEWAY), Some(address(65533)), "a taken port is not given out");
    net.last_port = 0;
    assert_eq!(net.free_port(inner(INNER + 1), GATEWAY), Some(address(65535)), "for another port of the container it is free");
    net.flows.extend((1023..=65535).map(|port| ((inner(INNER), address(port)), FIRST_ID)));
    assert_eq!(net.free_port(inner(INNER), GATEWAY), None, "all are taken, and the search must end");
    forget(net);
}

#[test]
fn no_room() {
    let _alone = ALONE.lock();
    let guest = Arc::new(Mutex::new(Guest::default()));
    let mut net = Net::new(wire(&guest), None);
    let to = SocketAddrV4::new(HOST, 1);
    let flow = (SocketAddrV4::new(GUEST, INNER), to);
    net.reject(flow, 1, 2);
    net.send_udp(to, SocketAddrV4::new(GUEST, INNER), b"after");
    net.emit_late();
    assert!(net.full && guest.lock().unwrap().sent.is_empty(), "there is no room yet");
    guest.lock().unwrap().room = (0..2).map(|id| (id, vec![0; 4096])).collect();
    net.full = false;
    net.emit_late();
    let sent = guest.lock().unwrap().sent.iter().map(|(frame, _)| frame[IP + 9]).collect::<Vec<u8>>();
    assert_eq!(sent, [6, 17], "there is room now: the break and the datagram arrived in order");
    (0..1000).for_each(|_| net.send_udp(to, SocketAddrV4::new(GUEST, INNER), b""));
    assert_eq!(net.late.len(), FRAMES, "datagrams do not pile up forever");
    (0..70_000).for_each(|_| net.reject(flow, 1, 2));
    assert_eq!(net.late.len(), 64 << 10, "more breaks can wait, but not forever either");
    forget(net);
}

/// The Mac's own name and IPv6 get an answer at once, with no new thread. Datagrams with no room do not push it out.
#[test]
fn own_names() {
    let _alone = ALONE.lock();
    let guest = Arc::new(Mutex::new(Guest::default()));
    let mut net = Net::new(wire(&guest), None);
    let to = SocketAddrV4::new(GUEST, INNER);
    (0..1000).for_each(|_| net.send_udp(SocketAddrV4::new(HOST, 1), to, b"echo"));
    for (id, question) in [(1, &b"\x04host\x06docker\x08internal\0\0\x01"[..]), (2, b"\x07example\x03com\0\0\x1c")] {
        net.datagram(GATEWAY, INNER, 53, &[&[0, id, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0], question, &[0, 1]].concat());
    }
    guest.lock().unwrap().room = (0..300).map(|id| (id, vec![0; 4096])).collect();
    net.emit_late();
    let sent = take(&mut guest.lock().unwrap().sent);
    let answers: Vec<&[u8]> = sent.iter().skip(FRAMES).map(|(frame, _)| &frame[IP + 20..]).collect();
    assert!(answers.len() == 2 && answers.iter().all(|a| a[..4] == [[0, 53], INNER.to_be_bytes()].concat()), "{answers:?}");
    assert!(answers[0][8..12] == [0, 1, 0x81, 0x80] && answers[0].ends_with(&HOST.octets()), "the Mac's address");
    assert!(answers[1][8..12] == [0, 2, 0x81, 0x80] && answers[1][14..16] == [0, 0], "there is no IPv6 address, but there is an answer");
    forget(net);
}

/// Names are never longer than 255 bytes, and parsing garbage would hold up the network of every container.
#[test]
fn long_name() {
    let head = [0, 1, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    let reply = |letters: usize| dns::answer(&[&head[..], &b"\x01a".repeat(letters), b"\0\0\x1c\0\x01"].concat(), 512);
    assert!(reply(127).is_some_and(|(reply, _)| reply[3] == 0x80) && reply(128).is_none());
}

/// There can be only a few connections to DNS, and one that has closed makes room.
#[test]
fn dns_by_tcp_has_room_for_a_few() {
    let address = dns_server().unwrap();
    let question = [&[0, 1, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0][..], b"\x01a\0\0\x1c\0\x01"].concat(); // macOS is not asked about it
    let question = [&(question.len() as u16).to_be_bytes()[..], &question].concat();
    let come = || {
        let visitor = TcpStream::connect(address).unwrap();
        visitor.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        visitor
    };
    let answered = |visitor: &mut TcpStream| {
        let mut size = [0; 2];
        visitor.write_all(&question).is_ok()
            && visitor.read_exact(&mut size).is_ok()
            && visitor.read_exact(&mut vec![0; be16(&size) as usize]).is_ok()
    };
    let mut visitors: Vec<_> = (0..dns::TOGETHER).map(|_| come()).collect();
    assert!(visitors.iter_mut().all(answered));
    assert!(!answered(&mut come()), "a connection too many");
    assert!(visitors.iter_mut().all(answered), "it does not disturb the old ones");
    drop(visitors.pop());
    let late = Instant::now() + Duration::from_secs(20);
    while !answered(&mut come()) {
        assert!(Instant::now() < late, "there is no room again");
    }
}

/// While there are UDP ports or a client is waiting for an answer, look_back is due only in several seconds.
#[test]
fn check_comes_sooner() {
    let _alone = ALONE.lock();
    let mut net = Net::new(wire(&Default::default()), None);
    let later = |net: &mut Net| net.check = Some(Instant::now() + Duration::from_secs(10));
    let soon = |net: &Net| net.check.unwrap() <= Instant::now() + RETRY;
    let port = SocketAddrV4::new(GUEST, INNER);
    later(&mut net);
    net.touch(port);
    assert!(soon(&net), "the second request in a row waits for look_back: a sleeping project would not hear of it");
    let door = TcpListener::bind("127.0.0.1:0").unwrap();
    let _client = TcpStream::connect(door.local_addr().unwrap()).unwrap();
    net.invite(door.accept().unwrap().0.into(), port, GATEWAY);
    later(&mut net);
    net.serve(net.last_id, TURN);
    assert!(soon(&net), "a lost frame is repeated by look_back too");
    forget(net);
}

/// When macOS is short of network memory, a program must not get the same piece twice.
#[test]
fn no_memory() {
    let _alone = ALONE.lock();
    let guest = Guest { room: (0..256).map(|id| (id, vec![0; 4096])).collect(), ..Default::default() };
    let mut net = Net::new(wire(&Arc::new(Mutex::new(guest))), None);
    let door = TcpListener::bind("127.0.0.1:0").unwrap();
    let data = content(1, 0, 300_000);
    let mut got = |length: usize, local: bool| {
        let mut client = TcpStream::connect(door.local_addr().unwrap()).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let client = thread::spawn(move || {
            let mut got = Vec::new();
            (client.read_to_end(&mut got).is_ok(), got)
        });
        let socket: OwnedFd = door.accept().unwrap().0.into();
        prepare(&socket, local);
        STARVED.store(socket.as_raw_fd(), SeqCst);
        net.invite(socket, SocketAddrV4::new(GUEST, INNER), GATEWAY);
        let id = net.last_id;
        let tcp = net.tcp.get_mut(&id).unwrap();
        tcp.opened();
        tcp.batch.parts.push(iovec { iov_base: data.as_ptr() as _, iov_len: length });
        (tcp.batch.length, tcp.readable) = (length, false);
        let waits = |tcp: &Tcp| tcp.batch.length + tcp.writing + tcp.backlog.len() > 0;
        while net.tcp.get(&id).is_some_and(waits) {
            let mut list = unsafe { zeroed::<[libc::kevent64_s; 16]>() };
            let count = super::wait(net.events, &mut list, Some(Duration::ZERO));
            list[..count].iter().filter(|event| event.udata == id).for_each(|event| net.ready(id, event));
            work(&mut net);
        }
        assert_eq!(STARVED.load(SeqCst), -1);
        let alive = net.tcp.contains_key(&id);
        net.close(id, !alive);
        let (ended, got) = client.join().unwrap();
        assert_eq!(ended, alive, "the client hears of the reset");
        assert!(data.starts_with(&got), "extra bytes");
        alive.then_some(got.len())
    };
    HUNGERS.store(0, SeqCst);
    SCARCE.store(false, Relaxed);
    assert_eq!(got(60_000, true), Some(60_000), "a short write did not go out, so we repeat it");
    SCARCE.store(false, Relaxed);
    assert_eq!(got(300_000, true), None, "nobody knows how much went out");
    assert_eq!(got(300_000, true), Some(300_000), "from now on the writes are short");
    assert_eq!(got(300_000, false), Some(300_000), "and to the internet");
    SCARCE.store(false, Relaxed);
    assert_eq!(got(3_000, false), None, "there may have been room only for a part");
    SCARCE.store(false, Relaxed);
    forget(net);
}

/// All programs share one network memory in macOS: not everybody gets large buffers, and they go back once data is out.
#[test]
fn shared_memory() {
    let _alone = ALONE.lock();
    let door = TcpListener::bind("127.0.0.1:0").unwrap();
    for (from_mac, kind, wide, narrow) in [(false, libc::SO_SNDBUF, WIDE, NARROW), (true, libc::SO_RCVBUF, WIDE / 2, INPUT)] {
        let mut net = Net::new(wire(&Default::default()), None);
        let (data, mut clients) = (vec![0u8; 32 << 10], Vec::new());
        for _ in 0..100 {
            clients.push(TcpStream::connect(door.local_addr().unwrap()).unwrap());
            let socket: OwnedFd = door.accept().unwrap().0.into();
            prepare(&socket, true);
            net.invite(socket, SocketAddrV4::new(GUEST, INNER), GATEWAY);
            let id = net.last_id;
            let tcp = net.tcp.get_mut(&id).unwrap();
            tcp.opened();
            if from_mac {
                tcp.buffer.data = memory(BUFFER);
                let (socket, _memory, space) = (tcp.socket.clone(), tcp.buffer.data.clone(), tcp.buffer.space(BUFFER));
                net.done(Work::Read { id, socket, _memory, space, near: true, size: Ok(Some(SHORT_TURN + 1)) });
            } else {
                let (to, first) = (tcp.flow.1, tcp.first);
                let head = tcp_header(&(to, tcp.flow.0), 1460, 0, first, ACK, 65535, &[], data.len());
                let part = iovec { iov_base: data.as_ptr() as _, iov_len: data.len() };
                net.segment(GUEST, GATEWAY, &head[IP + 20..], &[part], data.len());
            }
        }
        let sizes = |net: &Net| net.tcp.values().map(|tcp| number(&tcp.socket, kind) as usize).collect::<Vec<_>>();
        let (most, sum) = (sizes(&net).into_iter().max().unwrap(), sizes(&net).into_iter().sum::<usize>());
        assert!(most == wide && sum <= LENT / (WIDE / wide) + 100 * narrow, "buffers of {} MB", sum >> 20);
        net.look_back();
        assert!(net.lent > 0 && net.check.is_some(), "they were taken back too early");
        net.look_back();
        assert!(net.lent == 0 && sizes(&net).iter().all(|&size| size == narrow), "{} left", net.lent);
        forget(net);
    }
}

/// The queue of eth0 must hold the windows of dozens of downloads, and Linux fixes its length when the network goes up.
#[test]
fn long_queue() {
    let script = include_str!("../../guest/initrd/rootfs/geckon-network");
    let (before, _) = script.split_once("ip link set eth0 up").unwrap();
    let (before, _) = before.split_once(" >/sys/class/net/eth0/tx_queue_len").expect("the usual thousand is still there");
    let length: usize = before.rsplit(' ').next().unwrap().parse().unwrap();
    assert!(length >= 10_000, "Linux would lose its own packets: {length}");
}

/// Neighbors in the network see only a port with OPEN_LAN. The Mac itself, under its own address there, is one of them.
#[test]
fn neighbours() {
    let _alone = ALONE.lock();
    let Some(ip) = crate::lan::address() else { return println!("there is no network") };
    let (near, far) = UnixStream::pair().unwrap();
    let mut net = Net::new(wire(&Default::default()), Some(near));
    let refused = |client: &mut TcpStream| {
        let _ = client.set_read_timeout(Some(Duration::from_millis(300))); // if already reset, macOS answers EINVAL
        client.read(&mut [0]).is_err_and(|error| error.kind() == ErrorKind::ConnectionReset)
    };
    for (command, expected) in [(OPEN_TCP, 0), (OPEN_LAN, 1)] {
        let door = TcpListener::bind("[::]:0").unwrap();
        let port = door.local_addr().unwrap().port();
        super::send(&far, command, INNER, Some(door.as_raw_fd())).unwrap();
        net.command();
        let mut client = TcpStream::connect((ip, port)).unwrap();
        thread::sleep(Duration::from_millis(50)); // macOS finishes the handshake later than it answers the client
        net.welcome();
        assert_eq!(net.tcp.len(), expected, "command {command}");
        assert_eq!(refused(&mut client), expected == 0);
        let _own = TcpStream::connect(("127.0.0.1", port)).unwrap();
        thread::sleep(Duration::from_millis(50));
        net.welcome();
        assert_eq!(net.tcp.len(), expected + 1, "the Mac itself always gets in");
        let buffer = |id: &u64| number(&net.tcp[id].socket, libc::SO_SNDBUF);
        let ids: BTreeMap<u64, i32> = net.tcp.keys().map(|id| (*id, buffer(id))).collect();
        let lend = |net: &mut Net, id: &u64| net.tcp.get_mut(id).unwrap().widen(LENT);
        assert_eq!(lend(&mut net, ids.keys().last().unwrap()), WIDE, "the Mac's own connection has large buffers on a common port too");
        assert!(expected == 0 || lend(&mut net, ids.keys().next().unwrap()) == 0, "and one from the network has the usual ones");
        net.tcp.clear();
        net.flows.clear();
        super::send(&far, CLOSE_TCP, INNER, None).unwrap();
        net.command();
        assert!(net.listeners.is_empty());
    }
    // Datagrams: the first from a neighbor, the second from it when no places are left, the third from the Mac itself.
    let door = UdpSocket::bind("0.0.0.0:0").unwrap();
    let port = door.local_addr().unwrap().port();
    super::send(&far, OPEN_UDP, INNER, Some(door.as_raw_fd())).unwrap();
    net.command();
    let say = |net: &mut Net, from: IpAddr| {
        let client = UdpSocket::bind((from, 0)).unwrap();
        client.send_to(b"x", (from, port)).unwrap();
        thread::sleep(Duration::from_millis(50));
        net.udp_ready(net.published[&INNER].0, usize::MAX);
        net.clients.len()
    };
    assert_eq!(say(&mut net, ip), 1);
    for number in 1..16 * CROWD as u16 {
        net.clients.insert(number, Client { port: 1, address: door.local_addr().unwrap(), used: Instant::now() });
    }
    assert_eq!(say(&mut net, ip), 16 * CROWD, "the ports for the Mac itself do not run out");
    assert_eq!(say(&mut net, Ipv4Addr::LOCALHOST.into()), 16 * CROWD + 1);
    forget(net);
}

/// Linux sends a datagram over 1472 bytes in parts, and the last one may have a single byte. If a frame breaks
/// off in the middle of a header, the network reads nothing past its end: that memory must not be touched.
#[test]
fn parts() {
    const PAGE: usize = 16 << 10;
    let _alone = ALONE.lock();
    let room = (0..99).map(|id| (id, vec![0; 4096])).collect();
    let guest = Arc::new(Mutex::new(Guest { room, ..Default::default() }));
    let mut net = Net::new(wire(&guest), None);
    let mac = UdpSocket::bind("127.0.0.1:0").unwrap();
    mac.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    let port = mac.local_addr().unwrap().port();
    let memory = unsafe { libc::mmap(null_mut(), 2 * PAGE, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_ANON | libc::MAP_PRIVATE, -1, 0) };
    assert_eq!(unsafe { libc::mprotect(memory.byte_add(PAGE), PAGE, libc::PROT_NONE) }, 0);
    let feed = |net: &mut Net, frame: &[u8]| unsafe {
        let start = memory.byte_add(PAGE - frame.len());
        std::ptr::copy_nonoverlapping(frame.as_ptr(), start.cast(), frame.len());
        net.frame(&[iovec { iov_base: start, iov_len: frame.len() }]);
    };
    let packet = |protocol, options: usize, id: u16, place: u16, data: &[u8]| {
        let mut frame = ethernet(0x0800);
        frame.extend(ip_header(GUEST, HOST, protocol, options + data.len(), 0));
        frame[IP] += options as u8 / 4;
        frame[IP + 4..IP + 8].copy_from_slice(&[id, place].map(u16::to_be_bytes).concat());
        frame.resize(IP + 20 + options, 1);
        frame.extend(data);
        frame
    };
    let words = |list: &[u16]| -> Vec<u8> { list.iter().flat_map(|word| word.to_be_bytes()).collect() };
    let headers =
        [(1, words(&[0x800, 0, 1, 1])), (6, words(&[INNER, port, 0, 1, 0, 0, 0x5002, 0, 0, 0])), (17, words(&[INNER, port, 8, 0]))];
    for (protocol, header) in headers {
        for options in [0, 40] {
            let whole = packet(protocol, options, 0, 0, &header);
            (0..whole.len()).for_each(|end| feed(&mut net, &whole[..end]));
            (0..header.len()).for_each(|end| feed(&mut net, &packet(protocol, options, 0, 0, &header[..end])));
        }
    }
    assert!(net.tcp.is_empty() && net.udp.is_empty() && guest.lock().unwrap().sent.is_empty(), "the scraps went nowhere");
    let mut numbers = Vec::new();
    for size in [0, 1, 1472, 1473, 1479, 1480, 2952, 2953, 2959, 9000] {
        let text = content(1, 0, size);
        let data = [words(&[INNER, port, size as u16 + 8, 0]), text.clone()].concat();
        // A full part is followed by an empty one. Linux itself does not send such parts, but they do no harm either.
        let list: Vec<&[u8]> = data.chunks(1480).chain((data.len() % 1480 == 0).then_some(&[][..])).collect();
        for (number, part) in list.iter().enumerate() {
            let more = u16::from(number + 1 < list.len()) << 13;
            feed(&mut net, &packet(17, 0, size as u16, more | (number as u16 * 185), part));
        }
        let mut got = vec![0; 9216];
        let (length, own) = mac.recv_from(&mut got).unwrap_or_else(|_| panic!("{size} bytes: lost"));
        assert!(got[..length] == text, "{size} bytes: {length} arrived");
        // The whole datagram goes back, Linux itself will cut it into parts.
        mac.send_to(&text, own).unwrap();
        thread::sleep(Duration::from_millis(50));
        net.udp_ready(net.last_id, usize::MAX);
        let (frame, _) = guest.lock().unwrap().sent.pop().unwrap();
        assert!(frame[IP + 28..] == text && be16(&frame[IP + 2..]) as usize == 28 + size && be16(&frame[IP + 24..]) as usize == 8 + size);
        // Before it cuts the packet, Linux finishes the checksum at the place it was told.
        let [start, place] = [6, 8].map(|at| u16::from_le_bytes([frame[at], frame[at + 1]]) as usize);
        let mut packet = frame[VNET + start..].to_vec();
        let sum = !checksum(0, &packet);
        packet[place..place + 2].copy_from_slice(&sum.to_be_bytes());
        assert!(frame[0] == 1 && start == ETHERNET + 20 && intact(HOST, GUEST, 17, &packet));
        numbers.push(be16(&frame[IP + 4..]));
    }
    numbers.dedup();
    assert_eq!(numbers.len(), 10, "every packet has its own number");
    // Three datagrams under one number. The first has no checksum and no middle, then its parts alternate with the third's.
    let whole = |letter: u8| -> Vec<Vec<u8>> {
        let mut data = [words(&[INNER, port, 4008, 0]), vec![letter; 4000]].concat();
        if letter != b'a' {
            let sum = !checksum(checksum(17 + 4008, &[GUEST.octets(), HOST.octets()].concat()) as u32, &data);
            data[6..8].copy_from_slice(&sum.to_be_bytes());
        }
        let parts = data.chunks(1480).enumerate();
        parts.map(|(number, part)| packet(17, 0, 7, (u16::from(number < 2) << 13) | (number as u16 * 185), part)).collect()
    };
    let (a, b, c) = (whole(b'a'), whole(b'b'), whole(b'c'));
    for frame in [&a[0], &a[2], &b[0], &b[1], &b[2], &a[0], &c[0], &a[1], &a[2], &c[1], &c[2], &c[0], &c[1], &c[2]] {
        feed(&mut net, frame);
    }
    for letter in *b"bc" {
        let mut got = [0; 9216];
        let (length, _) = mac.recv_from(&mut got).unwrap();
        assert!(got[..length] == [letter; 4000], "pieces of different datagrams were joined");
    }
    mac.set_nonblocking(true).unwrap();
    assert!(mac.recv_from(&mut [0; 9216]).is_err(), "one datagram too many");
    // Nobody needs a piece that is late either.
    feed(&mut net, &a[0]);
    net.fragments.values_mut().for_each(|whole| whole.since -= 2 * PART);
    feed(&mut net, &a[1]);
    assert!(net.fragments.is_empty());
    forget(net);
}

/// No more than CROWD neighbors, but the Mac itself always gets in, and its connections do not count. One neighbor may
/// take all the places, but gives half of them up to others.
#[test]
fn crowd() {
    let _alone = ALONE.lock();
    let Some(ip) = crate::lan::address() else { return println!("there is no network") };
    let (near, far) = UnixStream::pair().unwrap();
    let mut net = Net::new(wire(&Default::default()), Some(near));
    let door = TcpListener::bind("[::]:0").unwrap();
    let port = door.local_addr().unwrap().port();
    super::send(&far, OPEN_LAN, INNER, Some(door.as_raw_fd())).unwrap();
    net.command();
    let come = |net: &mut Net, from: IpAddr, count: usize| -> Vec<TcpStream> {
        let clients = (0..count).map(|_| TcpStream::connect((from, port)).unwrap()).collect();
        thread::sleep(Duration::from_millis(50)); // macOS finishes the handshake later than it answers the client
        net.welcome();
        clients
    };
    let mac = Ipv4Addr::LOCALHOST.into();
    let _own = come(&mut net, mac, 2 * CROWD);
    assert_eq!((net.tcp.len(), net.neighbours()), (2 * CROWD, 0));
    let _near = come(&mut net, ip, CROWD + 1);
    assert_eq!((net.tcp.len(), net.neighbours()), (3 * CROWD, CROWD));
    let _more = come(&mut net, mac, 1);
    assert_eq!(net.tcp.len(), 3 * CROWD + 1);
    let rooms = |net: &Net, neighbour| -> HashSet<usize> {
        net.tcp.values().filter(|tcp| tcp.peer.is_some() == neighbour).map(Tcp::most).collect()
    };
    assert_eq!((rooms(&net, true), rooms(&net, false)), ([USUAL].into(), [WINDOW].into()));
    let of = |net: &Net, peer| -> BTreeSet<u64> { net.tcp.iter().filter(|(_, tcp)| tcp.peer == Some(peer)).map(|(&id, _)| id).collect() };
    let other = Ipv4Addr::new(192, 168, 1, 2).into();
    let first: BTreeSet<u64> = of(&net, ip).into_iter().take(CROWD / 2).collect();
    net.tcp.values_mut().filter(|tcp| tcp.peer.is_some()).for_each(|tcp| tcp.peer = Some(other)); // as if from elsewhere
    let _here = come(&mut net, ip, CROWD / 2 + 1);
    assert_eq!((of(&net, other), of(&net, ip).len()), (first, CROWD / 2), "what was opened earlier stays");
    // One neighbor has left, and two have come in its place, to a sleeping project.
    let gone = *net.tcp.iter().find(|(_, tcp)| tcp.peer == Some(ip)).unwrap().0;
    net.close(gone, false);
    super::send(&far, HOLD_TCP, INNER, None).unwrap();
    net.command();
    let _late = come(&mut net, ip, 2);
    assert_eq!((net.held[&INNER].len(), net.neighbours()), (1, CROWD));
    net.let_in(INNER);
    assert_eq!((net.tcp.len(), net.neighbours()), (3 * CROWD + 1, CROWD));
    forget(net);
}

/// The first neighbors get a lot, a new one next to thirty silent ones too, and together they stay within the total.
#[test]
fn shares() {
    let mut all: Vec<usize> = Vec::new();
    (0..256).for_each(|_| all.push(share(None, all.iter().copied())));
    assert!(all[..20].iter().all(|&size| size == USUAL) && all[32] >= USUAL / 2 && all[255] >= LEAST, "{all:?}");
    let mut random = Random(7);
    let mut widest = 0;
    for _ in 0..200_000 {
        let sum: usize = all.iter().sum();
        assert!(2 * sum <= COMMON && all.iter().all(|size| (LEAST..=MOST).contains(size)), "{sum}: {all:?}");
        widest = widest.max(all.iter().copied().max().unwrap_or(0));
        let who = random.below(all.len().max(1));
        match random.below(5) {
            0 | 1 if all.len() < 256 => all.push(share(None, all.iter().copied())),
            2 if !all.is_empty() => all[who] = share(Some(all[who]), all.iter().copied()),
            _ if !all.is_empty() => _ = all.swap_remove(who),
            _ => {}
        }
    }
    assert_eq!(widest, MOST);
}

/// Some neighbors ask for a large answer and do not read it, others send what the container does not read: each takes no
/// more than its share, including the piece that another thread is reading or writing now. Whoever starts reading
/// later gets more room, the others do not. We do not fill both sides of one connection at once: macOS rounds the window
/// up, and inside one Mac full sockets go on exchanging a little data without end.
#[test]
fn lazy_crowd() {
    let _alone = ALONE.lock();
    let Some(ip) = crate::lan::address() else { return println!("there is no network") };
    let guest = Guest { room: (0..1024).map(|id| (id, vec![0; 4096])).collect(), ..Default::default() };
    let guest = Arc::new(Mutex::new(guest));
    let (near, far) = UnixStream::pair().unwrap();
    let mut net = Net::new(wire(&guest), Some(near));
    let door = TcpListener::bind("[::]:0").unwrap();
    let port = door.local_addr().unwrap().port();
    super::send(&far, OPEN_LAN, INNER, Some(door.as_raw_fd())).unwrap();
    net.command();
    let mut clients: Vec<_> = (0..CROWD).map(|_| TcpStream::connect((ip, port)).unwrap()).collect();
    for (at, client) in clients.iter_mut().enumerate() {
        client.set_nonblocking(true).unwrap();
        option(client.as_raw_fd(), libc::SOL_SOCKET, libc::SO_RCVBUF, &(64i32 << 10));
        assert!(at % 2 > 0 || client.write(&[1]).is_ok()); // asks for an answer
    }
    thread::sleep(Duration::from_millis(50)); // until door lets everybody in
    // By the port of the client: the byte it started from, what Linux has sent and up to which byte it may send.
    let (mut links, mut asked): (HashMap<u16, [u32; 3]>, HashSet<u16>) = Default::default();
    let flow = |port| (SocketAddrV4::new(GUEST, INNER), SocketAddrV4::new(GATEWAY, port));
    let own = |tcp: &Tcp| {
        let later: usize = tcp.later.iter().map(|later| later.data.len()).sum();
        tcp.backlog.len() + tcp.batch.length + tcp.writing + later + tcp.buffer.data.len()
    };
    // Linux acknowledges nothing, and sends everything it may to those who asked. false means there is nothing to send.
    let mut linux = |net: &mut Net| {
        let busy = take(&mut net.work); // other threads do this while the network handles frames
        let mut list = unsafe { zeroed::<[libc::kevent64_s; 16]>() };
        let count = super::wait(net.events, &mut list, Some(Duration::ZERO));
        net.frames = true;
        net.turn(&list[..count]);
        for tcp in net.tcp.values() {
            assert!(own(tcp) <= tcp.share.unwrap() + (64 << 10), "we hold {} bytes ourselves", own(tcp));
        }
        for mut work in busy {
            work.run(false);
            net.done(work);
        }
        let (guest, mut moved) = (&mut *guest.lock().unwrap(), false);
        for (frame, place) in take(&mut guest.received).into_iter().chain(take(&mut guest.sent)) {
            guest.room.extend(place);
            let (port, seq, ack) = (be16(&frame[IP + 20..]), be32(&frame[IP + 24..]), be32(&frame[IP + 28..]));
            if frame[IP + 33] == SYN {
                links.insert(port, [seq.wrapping_add(1), 6, 6]);
                guest.frames.push_back(self::frame(flow(port), 5, seq.wrapping_add(1), SYN | ACK, b""));
                continue;
            }
            let [_, next, until] = links.get_mut(&port).unwrap();
            if frame.get(IP + 40) == Some(&1) {
                asked.insert(port);
            }
            if frame[IP + 33] & FIN != 0 {
                asked.remove(&port); // the program in the container finished after the neighbor
                *until = *next;
                guest.frames.push_back(self::frame(flow(port), *next, seq.wrapping_add(1), FIN | ACK, b""));
            }
            if asked.contains(&port) {
                *until = ack.wrapping_add((be16(&frame[IP + 34..]) as u32) << SCALE);
            }
        }
        for (&port, [first, next, until]) in &mut links {
            while next != until {
                let size = until.wrapping_sub(*next).min(32000);
                guest.frames.push_back(self::frame(flow(port), *next, *first, ACK, &vec![1; size as usize]));
                (*next, moved) = (next.wrapping_add(size), true);
            }
        }
        moved
    };
    // Those that did not ask send data themselves. false means there is no more room.
    let push = |clients: &mut [TcpStream]| {
        let mut moved = false;
        for client in clients.iter_mut().skip(1).step_by(2) {
            while client.write(&[0; 65536]).is_ok() {
                moved = true;
            }
        }
        moved
    };
    linux(&mut net);
    assert_eq!((net.tcp.len(), net.neighbours()), (CROWD, CROWD));
    assert!(net.tcp.values().all(|tcp| tcp.share == Some(USUAL)));
    // The first one gets the smallest share, as if there were hundreds of neighbors already.
    let first = net.tcp.keys().min().copied().and_then(|id| net.tcp.get_mut(&id)).unwrap();
    first.share = Some(LEAST);
    resize(&first.socket, LEAST, LEAST);
    let mut moved = Instant::now();
    while moved.elapsed() < Duration::from_millis(700) {
        if push(&mut clients) | linux(&mut net) {
            moved = Instant::now();
        }
    }
    for tcp in net.tcp.values() {
        let (own, share) = (own(tcp), tcp.share.unwrap());
        assert!(own >= share / 2, "only {own} bytes of the share {share} are taken");
        // On top of the share there may be 32 segments, and inside the Mac they are 16 KB each.
        let system = (unsent(&tcp.socket) + number(&tcp.socket, libc::SO_NREAD)) as usize;
        assert!(system <= share + (512 << 10), "with the share {share} the macOS socket holds {system} bytes");
    }
    let (mut begin, mut data) = (Instant::now(), vec![0; 1 << 20]);
    while net.tcp.values().all(|tcp| tcp.share < Some(MOST)) {
        assert!(begin.elapsed() < Duration::from_secs(5), "one who reads did not get more room");
        while clients[0].read(&mut data).is_ok_and(|size| size > 0) {}
        linux(&mut net);
    }
    assert_eq!(net.tcp.values().filter(|tcp| tcp.share != Some(USUAL)).count(), 1, "the others did not get more");
    // A neighbor has finished, but not read everything: the place stays taken until it has the last byte. When that
    // happens is up to macOS: if a neighbor does not read, macOS itself enlarges its buffer, from 64 KB to almost 600.
    clients[2].shutdown(Shutdown::Write).unwrap();
    begin = Instant::now();
    while !net.tcp.values().any(|tcp| tcp.guest_done) {
        assert!(begin.elapsed() < Duration::from_secs(5), "the container has not learned that the neighbor has finished");
        linux(&mut net);
    }
    let id = *net.tcp.iter().find(|(_, tcp)| tcp.guest_done).unwrap().0;
    let size = net.tcp[&id].expected.wrapping_sub(net.tcp[&id].start) as usize - 2;
    let (mut got, mut pause) = (0, 0..9);
    while let Some(tcp) = net.tcp.get(&id) {
        assert!(begin.elapsed() < Duration::from_secs(5), "the neighbor reads, but the place is not free");
        // While the data is stuck with us, it reads little by little, then nothing for nine steps, then everything.
        let most = if tcp.waiting() > 0 {
            4096
        } else if pause.next().is_some() {
            0
        } else {
            data.len()
        };
        got += clients[2].read(&mut data[..most]).unwrap_or(0);
        linux(&mut net);
    }
    let there = got + number(&clients[2], libc::SO_NREAD) as usize;
    assert_eq!(there, size, "the data that macOS holds was forgotten");
    assert_eq!(net.tcp.len(), CROWD - 1, "the others were reset too");
    clients[2].set_nonblocking(false).unwrap();
    assert_eq!(got + clients[2].read_to_end(&mut Vec::new()).unwrap(), size);
    // macOS may take more than the share, such a connection is reset only when the sockets hold too much altogether.
    let unread = |id: &u64| number(&net.tcp[id].socket, libc::SO_NREAD) > 0;
    let senders: Vec<_> = net.tcp.keys().copied().filter(unread).collect();
    net.tcp.get_mut(&senders[0]).unwrap().share = Some(LEAST);
    net.measured -= RETRY;
    net.look_back();
    assert_eq!((senders.len(), net.tcp.len()), (CROWD / 2, CROWD - 1), "reset although there is room");
    for &id in senders[1..].iter().chain(&senders[1..]) {
        net.allot(id);
        net.wake(id);
    }
    begin = Instant::now();
    while net.tcp.contains_key(&senders[0]) {
        assert!(begin.elapsed() < Duration::from_secs(5), "the excess was not reset");
        push(&mut clients);
        work(&mut net); // not linux: the share of the first is now smaller than what it already holds
    }
    assert_eq!(net.tcp.len(), CROWD - 2);
    forget(net);
}

/// A share grows when the data took more than half of it: for a distant neighbor, over a VPN, it is tight even at a low
/// speed. It takes three times in a row, and the handshake, while there is no data, is not one of them.
#[test]
fn far_neighbour() {
    let _alone = ALONE.lock();
    let Some(ip) = crate::lan::address() else { return println!("there is no network") };
    let mut net = Net::new(wire(&Default::default()), None);
    let door = TcpListener::bind((ip, 0)).unwrap();
    for (delay, part) in [25, 50, 100, 200, 400].into_iter().flat_map(|delay| [(delay, 1), (delay, 4)]) {
        FAR.store(delay, SeqCst);
        let _client = TcpStream::connect(door.local_addr().unwrap()).unwrap();
        net.invite(door.accept().unwrap().0.into(), SocketAddrV4::new(GUEST, INNER), GATEWAY);
        let id = net.last_id;
        let look = |net: &mut Net, size: usize| {
            let tcp = net.tcp.get_mut(&id).unwrap();
            tcp.first = tcp.first.wrapping_add(size as u32); // this much data went through
            net.measured = Instant::now() - RETRY;
            net.look_back();
            net.look_back(); // for another reason and right after
            net.tcp[&id].share > Some(USUAL)
        };
        look(&mut net, 0);
        let tcp = net.tcp.get_mut(&id).unwrap();
        tcp.expected = 123_456_789;
        tcp.opened();
        look(&mut net, 0);
        // The share lets through no more than this, and it is enough for one who takes a quarter of it.
        let most = USUAL * RETRY.as_millis() as usize / delay as usize;
        let grown = [(); 3].map(|()| look(&mut net, most / part));
        assert_eq!(grown, [false, false, part == 1], "delay {delay} ms, 1/{part} of what is possible");
        net.close(id, true);
    }
    FAR.store(0, SeqCst);
    forget(net);
}

/// Linux reset the connection, and the program on the Mac is gone without reading to the end. macOS still counts this
/// data as not delivered, but there is nobody to wait for: otherwise we would keep the socket with it forever.
#[test]
fn unread_and_gone() {
    let _alone = ALONE.lock();
    let (guest, mut net, door, flow) = line();
    let (first, mut seq, mut stuck) = (open(&mut net, &guest, flow), 6u32, 0);
    let (program, _) = door.accept().unwrap();
    option(program.as_raw_fd(), libc::SOL_SOCKET, libc::SO_RCVBUF, &(64i32 << 10));
    while stuck < 5 {
        if unsent(&net.tcp.values().next().unwrap().socket) >= 64 << 10 {
            stuck += 1; // or perhaps the data is still on the way
            thread::sleep(Duration::from_millis(20));
            continue;
        }
        assert!(seq < WINDOW as u32, "the program does not read, but the data went somewhere");
        guest.lock().unwrap().frames.push_back(frame(flow, seq, first, ACK, &[1; 32000]));
        (seq, stuck) = (seq + 32000, 0);
        work(&mut net);
    }
    guest.lock().unwrap().frames.push_back(frame(flow, seq, first, RST | ACK, b""));
    work(&mut net);
    for _ in 0..5 {
        wait_check(&mut net);
        work(&mut net);
    }
    assert!(net.tcp.values().all(|tcp| tcp.aborted) && net.tcp.len() == 1, "the program can still read everything");
    sever(&program);
    drop(program);
    let begin = Instant::now();
    while !net.tcp.is_empty() {
        assert!(begin.elapsed() < Duration::from_secs(5), "we wait for one that is gone");
        wait_check(&mut net);
        work(&mut net);
    }
    forget(net);
}

/// While the network is busy with something else, three times as many clients come as fit into the queue of macOS.
#[test]
fn rush() {
    let _alone = ALONE.lock();
    // On a busy Mac another program sometimes takes a port as soon as we release it. But not three times in a row.
    assert!((0..3).any(|_| rush_leaves_the_port_free()), "the port is still taken");
}

fn rush_leaves_the_port_free() -> bool {
    let (near, mut far) = UnixStream::pair().unwrap();
    far.set_read_timeout(Some(Duration::from_millis(10))).unwrap();
    let mut net = Net::new(wire(&Default::default()), Some(near));
    let door = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = door.local_addr().unwrap();
    super::send(&far, OPEN_TCP, INNER, Some(door.as_raw_fd())).unwrap();
    net.command();
    let come = |_| TcpStream::connect_timeout(&address, Duration::from_millis(500)).expect("the queue of macOS is full");
    let mut clients: Vec<TcpStream> = (0..400).map(come).collect();
    drop(door);
    thread::sleep(Duration::from_millis(50));
    while net.welcome() {}
    assert_eq!(net.tcp.len(), clients.len());
    for client in &mut clients {
        client.set_nonblocking(true).unwrap();
        assert_eq!(client.read(&mut [0]).unwrap_err().kind(), ErrorKind::WouldBlock, "macOS reset the connection");
    }
    // The background process hears that the port is closed once it is free already.
    super::send(&far, CLOSE_TCP, INNER, None).unwrap();
    net.command();
    let mut message = [0; 4];
    while message[0] != CLOSE_TCP {
        net.welcome();
        let _ = far.read(&mut message);
    }
    let free = TcpListener::bind(address).is_ok();
    forget(net);
    free
}

/// The network is asleep, and only door will tell it about the one client.
#[test]
fn lone_client() {
    let _alone = ALONE.lock();
    let (guest, _, address) = start();
    thread::sleep(Duration::from_millis(50));
    let _client = TcpStream::connect(address).unwrap();
    let late = Instant::now() + Duration::from_secs(2); // after five it would notice on its own
    while guest.lock().unwrap().received.is_empty() {
        assert!(Instant::now() < late, "nobody told the network about the client");
        thread::sleep(Duration::from_millis(1));
    }
}

/// The queue of connections fills up in 2 ms, but on a busy Mac a thread with the usual priority may wait longer.
#[test]
fn door_is_punctual() {
    let _alone = ALONE.lock();
    let _net = ManuallyDrop::new(Net::new(wire(&Default::default()), None));
    is_punctual("door");
}

/// Waits until the thread with this name gets real-time priority. Apart from those that accept clients, no thread may
/// have more than the usual one.
pub fn is_punctual(name: &str) {
    let late = Instant::now() + Duration::from_secs(5);
    loop {
        let threads = importance();
        let fine = threads.iter().all(|(it, priority)| (*priority > 60) == ["door", "names"].contains(&it.as_str()));
        if fine && threads.iter().any(|(it, _)| it == name) {
            return;
        }
        assert!(Instant::now() < late, "priority of the threads: {threads:?}");
        thread::sleep(Duration::from_millis(20));
    }
}

/// The names of the threads in this program and their priority: 31 for an ordinary one, 97 for a real-time one.
fn importance() -> Vec<(String, i32)> {
    unsafe {
        let (mut list, mut count) = (null_mut(), 0);
        #[allow(deprecated)]
        let me = libc::mach_task_self();
        assert_eq!(libc::task_threads(me, &mut list, &mut count), libc::KERN_SUCCESS);
        let about = |&thread: &libc::thread_act_t| {
            let (mut info, mut size): (libc::thread_extended_info, _) = (zeroed(), libc::THREAD_EXTENDED_INFO_COUNT);
            let code = libc::thread_info(thread, libc::THREAD_EXTENDED_INFO as u32, (&raw mut info).cast(), &mut size);
            let name = CStr::from_ptr(info.pth_name.as_ptr()).to_string_lossy().into();
            (code == libc::KERN_SUCCESS).then_some((name, info.pth_priority))
        };
        std::slice::from_raw_parts(list, count as usize).iter().filter_map(about).collect()
    }
}

/// Only the one the container has asked can answer it, from another port too and even after a
/// hundred seconds. A neighbor that finds the Mac's port for these answers gets no further.
#[test]
fn answers() {
    let _alone = ALONE.lock();
    let Some(ip) = crate::lan::address() else { return println!("there is no network") };
    let room = (0..64).map(|id| (id, vec![0; 4096])).collect();
    let guest = Arc::new(Mutex::new(Guest { room, ..Default::default() }));
    let mut net = Net::new(wire(&guest), None);
    let [asked, other] = [0; 2].map(|_| UdpSocket::bind("127.0.0.1:0").unwrap());
    asked.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    net.datagram(HOST, INNER, asked.local_addr().unwrap().port(), b"question");
    let (_, mac) = asked.recv_from(&mut [0; 9]).unwrap();
    // On a busy Mac a datagram can take over 50 ms. When all have come, we wait as long again: there must be no more.
    let came = |net: &mut Net, count| {
        let (mut all, late) = (Vec::<Vec<u8>>::new(), Instant::now() + Duration::from_secs(5));
        loop {
            let last = all.len() >= count || Instant::now() > late;
            thread::sleep(Duration::from_millis(50));
            net.udp_ready(net.last_id, usize::MAX);
            all.extend(take(&mut guest.lock().unwrap().sent).into_iter().map(|(frame, _)| frame[IP + 28..].to_vec()));
            if last {
                return all;
            }
        }
    };
    UdpSocket::bind((ip, 0)).unwrap().send_to(b"stranger", (ip, mac.port())).unwrap();
    asked.send_to(b"answer", mac).unwrap();
    other.send_to(b"other port", mac).unwrap();
    assert_eq!(came(&mut net, 2), [&b"answer"[..], b"other port"]);
    let wait = |net: &mut Net, seconds| {
        let asked = net.udp.values_mut().flat_map(|udp| udp.asked.values_mut());
        asked.for_each(|used| *used -= Duration::from_secs(seconds));
        net.look_back();
    };
    // Silent for less than two minutes, and every answer starts them again.
    for _ in 0..3 {
        wait(&mut net, 100);
        asked.send_to(b"late", mac).unwrap();
        assert_eq!(came(&mut net, 1), [b"late"]);
    }
    wait(&mut net, 121);
    assert!(net.udp.is_empty() && net.udp_ports.is_empty(), "the port of the Mac is closed");
    forget(net);
}

/// Linux sees the client of a sleeping project only after LET_TCP, but the background process hears of it at once.
#[test]
fn held_client() {
    let _alone = ALONE.lock();
    let (near, mut far) = UnixStream::pair().unwrap();
    far.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut net = Net::new(wire(&Default::default()), Some(near));
    let door = TcpListener::bind("127.0.0.1:0").unwrap();
    super::send(&far, OPEN_TCP, INNER, Some(door.as_raw_fd())).unwrap();
    super::send(&far, HOLD_TCP, INNER, None).unwrap();
    net.command();
    let count = |net: &Net| net.tcp.len() + net.held.values().map(Vec::len).sum::<usize>();
    let come = |net: &mut Net| {
        let (client, before) = (TcpStream::connect(door.local_addr().unwrap()).unwrap(), count(net));
        while count(net) == before {
            net.welcome(); // macOS finishes the handshake later than it answers the client
        }
        client
    };
    let _first = come(&mut net);
    assert!(net.tcp.is_empty(), "the project is still asleep");
    let mut message = [0; 4];
    far.read_exact(&mut message).unwrap();
    assert_eq!((message[0], be16(&message[2..])), (USED, INNER), "nobody would wake it without this");
    super::send(&far, LET_TCP, INNER, None).unwrap();
    net.command();
    assert_eq!(net.tcp.len(), 1, "it is awake");
    let _second = come(&mut net);
    assert_eq!(net.tcp.len(), 2, "it is not asleep, so there is nothing to wait for");
    super::send(&far, HOLD_TCP, INNER, None).unwrap();
    net.command();
    let _third = come(&mut net);
    net.look_back();
    assert_eq!(net.tcp.len(), 2);
    net.held.get_mut(&INNER).unwrap()[0].2 -= HOLD * 2;
    net.look_back();
    assert_eq!(net.tcp.len(), 3, "the background process is silent, but the client must not wait forever");
    super::send(&far, HOLD_TCP, INNER, None).unwrap();
    net.command();
    let mut last = come(&mut net);
    drop(net);
    let end = last.read(&mut [0]).map_err(|error| error.kind());
    assert_eq!(end, Err(ErrorKind::ConnectionReset), "the process of the virtual machine ended, and this one still waited");
}

#[test]
fn early_client() {
    let _alone = ALONE.lock();
    let (near, far) = UnixStream::pair().unwrap();
    let mut net = Net::new(wire(&Default::default()), Some(near));
    let door = TcpListener::bind("127.0.0.1:0").unwrap();
    let _client = TcpStream::connect(door.local_addr().unwrap()).unwrap(); // the port is not configured yet
    super::send(&far, OPEN_TCP, INNER, Some(door.as_raw_fd())).unwrap();
    net.command();
    while net.tcp.is_empty() {
        net.welcome(); // macOS finishes the handshake later than it answers the client
    }
    let socket = &net.tcp.values().next().unwrap().socket;
    let asks = number(socket, libc::SO_KEEPALIVE) != 0;
    assert!(asks, "if macOS loses a break from this client, the container will never learn about it");
    assert_eq!(number(socket, libc::SO_SNDBUF) as usize, NARROW);
    forget(net);
}

/// A network without its own threads, a program on the Mac and the connection that Linux will open to it.
fn line() -> (Arc<Mutex<Guest>>, Net, TcpListener, Flow) {
    PORTS.store(-1, SeqCst); // the last test may have failed without giving the ports back
    let guest = Guest { room: (0..64).map(|id| (id, vec![0; 4096])).collect(), ..Default::default() };
    let guest = Arc::new(Mutex::new(guest));
    let door = TcpListener::bind("127.0.0.1:0").unwrap();
    let to = SocketAddrV4::new(HOST, door.local_addr().unwrap().port());
    (guest.clone(), Net::new(wire(&guest), None), door, (SocketAddrV4::new(GUEST, 30000), to))
}

/// A frame from Linux.
fn frame(flow: Flow, seq: u32, ack: u32, flags: u8, data: &[u8]) -> Vec<u8> {
    let mut frame = tcp_header(&(flow.1, flow.0), 1460, seq, ack, flags, 65535, &[], data.len());
    frame.extend(data);
    frame
}

/// Gives the network a frame from Linux and waits for a frame with this flag. Returns its number.
fn ask(net: &mut Net, guest: &Mutex<Guest>, frame: Vec<u8>, flag: u8) -> u32 {
    guest.lock().unwrap().frames.push_back(frame);
    let until = Instant::now() + Duration::from_secs(5);
    while Instant::now() < until {
        if let Some(frame) = step(net, guest).iter().find(|frame| frame[IP + 33] & flag != 0) {
            return be32(&frame[IP + 24..]);
        }
    }
    panic!("there is no frame with the flag {flag}");
}

/// Does everything that is due, socket events included. Returns the frames for Linux and frees their room at once.
fn step(net: &mut Net, guest: &Mutex<Guest>) -> Vec<Vec<u8>> {
    let mut list = unsafe { zeroed::<[libc::kevent64_s; 16]>() };
    let count = super::wait(net.events, &mut list, Some(Duration::from_millis(1)));
    net.turn(&list[..count]);
    work(net);
    net.full = false;
    let mut guest = guest.lock().unwrap();
    let (sent, places): (Vec<_>, Vec<_>) = take(&mut guest.sent).into_iter().unzip();
    guest.room.extend(places.into_iter().flatten());
    sent
}

/// A repeated SYN that came late has opened a connection that Linux did not ask for, while it still sends data of the
/// old one with the same ports. Without an answer it would go on until the network forgets the new one.
#[test]
fn late_syn() {
    let _alone = ALONE.lock();
    let (guest, mut net, _door, flow) = line();
    ask(&mut net, &guest, frame(flow, 5, 0, SYN, b""), SYN);
    let number = ask(&mut net, &guest, frame(flow, 1000, 777, ACK, b"old"), RST);
    assert_eq!(number, 777, "only a RST with its number resets the old connection");
    forget(net);
}

/// All datagrams get through, those that come at once and the empty ones too, and an answer returns to whoever asked.
#[test]
fn datagrams() {
    let _alone = ALONE.lock();
    let guest = Guest { room: (0..64).map(|id| (id, vec![0; 4096])).collect(), ..Default::default() };
    let guest = Arc::new(Mutex::new(guest));
    let (near, far) = UnixStream::pair().unwrap();
    let mut net = Net::new(wire(&guest), Some(near));
    let door = UdpSocket::bind("127.0.0.1:0").unwrap();
    super::send(&far, OPEN_UDP, INNER, Some(door.as_raw_fd())).unwrap();
    net.command();
    let client = UdpSocket::bind("127.0.0.1:0").unwrap();
    client.connect(door.local_addr().unwrap()).unwrap();
    client.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let sizes = [5, 0, 9000, 0, 1, 0];
    sizes.iter().for_each(|&size| assert_eq!(client.send(&vec![7; size]).unwrap(), size));
    let (mut got, mut from, mut list) = (Vec::new(), 0, unsafe { zeroed::<[libc::kevent64_s; 16]>() });
    while got.len() < sizes.len() {
        let count = super::wait(net.events, &mut list, Some(Duration::from_secs(5)));
        assert!(count > 0, "only {got:?} arrived");
        net.turn(&list[..count]);
        for (frame, _) in take(&mut guest.lock().unwrap().sent) {
            got.push(frame.len() - IP - 28);
            from = be16(&frame[IP + 20..]);
        }
    }
    assert_eq!(got, sizes);
    net.datagram(GATEWAY, INNER, from, b"answer");
    let mut answer = [0; 9];
    assert_eq!((client.recv(&mut answer).unwrap(), &answer[..6]), (6, &b"answer"[..]));
    forget(net);
}

/// Nobody repeats an answer to ping. It must arrive though another thread holds the lock, frames come in bursts and Linux is
/// out of room. We answer for HOST, macOS for 127.0.0.1. First a scanner tries 200 addresses at once, and one ping is long.
#[test]
fn pings() {
    let _alone = ALONE.lock();
    let (guest, shared, _) = start();
    let (room, frames) = (Room { events: shared.events }, Frames(shared.clone()));
    let until = Instant::now() + Duration::from_secs(3);
    let mut random = Random(mix(5));
    thread::spawn(move || {
        while Instant::now() < until {
            let net = lock(&shared.net);
            thread::sleep(Duration::from_micros(random.below(3000) as u64));
            drop(net);
            thread::sleep(Duration::from_micros(random.below(3000) as u64));
        }
    });
    let (mut random, mut number) = (Random(mix(6)), 0);
    let (mut waiting, mut place) = (HashMap::new(), Vec::new());
    // On a slow computer a thousand pings take longer than that.
    let going = |number: u16| number < 1000 || Instant::now() < until;
    while going(number) || !waiting.is_empty() {
        let mut new = Vec::new();
        // Everybody waiting for a ping on this Mac gets the answers of macOS, so after the first batch we ask it less.
        let near = random.below(8) > 0 && number > 0;
        let count = if number == 0 { 200 } else { random.one(&[0, 1, 1, 16]) };
        for _ in 0..if going(number) && waiting.len() < 64 { count } else { 0 } {
            number += 1;
            let (to, size) = (if near { HOST } else { Ipv4Addr::LOCALHOST }, if number == 1 { 60_000 } else { 56 });
            let mut frame = ethernet(0x0800);
            frame.extend(ip_header(GUEST, to, 1, 8 + size, 0));
            [0x0800, 0, 77, number].iter().for_each(|value: &u16| frame.extend(value.to_be_bytes()));
            frame.resize(frame.len() + size, 0);
            waiting.insert((to, number), Instant::now());
            new.push(frame);
        }
        let (kick, received) = {
            let mut guest = guest.lock().unwrap();
            let kick = !new.is_empty() && take(&mut guest.wants_frames);
            guest.frames.extend(new);
            (kick, take(&mut guest.received))
        };
        if kick {
            frames.execute();
        }
        for (frame, buffers) in received {
            let (from, number) = (address(&frame[IP + 12..]), be16(&frame[IP + 26..]));
            waiting.remove(&(from, number)).expect("an answer that nobody waited for");
            place.extend(buffers);
        }
        let more = {
            let mut guest = guest.lock().unwrap();
            let more = take(&mut guest.wants_room);
            if more {
                guest.room.append(&mut place);
            }
            more
        };
        if more {
            room.execute();
        }
        // On a busy computer an answer may be seconds late, and that is not a loss.
        let lost: Vec<_> = waiting.iter().filter(|(_, since)| since.elapsed() > Duration::from_secs(20)).collect();
        assert!(lost.is_empty(), "of {number} answers these are lost: {lost:?}");
        thread::sleep(Duration::from_micros(random.below(3000) as u64));
    }
}

/// It is quiet all around: nobody completes forgotten work in passing, and the network has to wake itself.
#[test]
fn quiet() {
    let _alone = ALONE.lock();
    let (guest, shared, _) = start();
    let (room, frames) = (Room { events: shared.events }, Frames(shared.clone()));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let to = SocketAddrV4::new(HOST, listener.local_addr().unwrap().port());
    let connect = |port: u16, data: Vec<u8>| {
        let own = SocketAddrV4::new(GUEST, port);
        Conn { data, capacity: 4 << 20, ..Conn::new(own, to, port as u64, Instant::now()) }
    };
    let send = |frame: Vec<u8>| {
        let wants = {
            let mut guest = guest.lock().unwrap();
            guest.frames.push_back(frame);
            take(&mut guest.wants_frames)
        };
        if wants {
            frames.execute();
        }
    };
    // Takes frames until it gets what it waits for, and does not answer them.
    let wait = |conn: &mut Conn, ready: fn(&Conn) -> bool| {
        let (begin, mut dozing) = (Instant::now(), None);
        while !ready(conn) {
            let (idle, received, more) = {
                let mut guest = guest.lock().unwrap();
                let (received, place): (Vec<_>, Vec<_>) = take(&mut guest.received).into_iter().unzip();
                guest.room.extend(place.into_iter().flatten());
                (asleep(&guest), received, take(&mut guest.wants_room))
            };
            if more {
                room.execute();
            }
            received.iter().for_each(|frame| _ = conn.receive(&frame[IP + 20..], Instant::now()));
            dozing = if idle && unfinished(&shared.net) { dozing.or(Some(Instant::now())) } else { None };
            assert!(dozing.is_none_or(|at| at.elapsed() < Duration::from_millis(10)), "the network has work to do, but sleeps");
            assert!(begin.elapsed() < Duration::from_secs(5), "Linux did not get it: {} bytes", conn.got.len());
            thread::sleep(Duration::from_micros(100));
        }
    };

    // The program on the Mac said everything before the connection opened: there will be no new socket events, and
    // Linux acknowledges nothing.
    let mut conn = connect(30000, Vec::new());
    send(conn.frame(SYN, 0, 0));
    wait(&mut conn, |conn| conn.open);
    let text = content(1, 0, 600_000);
    let mut program = listener.accept().unwrap().0;
    program.set_write_timeout(Some(Duration::from_secs(5))).unwrap();
    program.write_all(&text).unwrap();
    program.shutdown(Shutdown::Write).unwrap();
    thread::sleep(Duration::from_millis(50));
    send(conn.answer());
    wait(&mut conn, |conn| conn.finished.is_some());
    assert!(conn.got == text, "corrupted");
    send(conn.frame(RST | ACK, 0, 0));

    // Linux gave everything, went quiet, much later reset the connection, and the program on the Mac has not read yet.
    let mut conn = connect(30001, content(2, 0, 1 << 20));
    send(conn.frame(SYN, 0, 0));
    wait(&mut conn, |conn| conn.open);
    let mut program = listener.accept().unwrap().0;
    program.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let part = 16 << 10;
    (0..conn.data.len()).step_by(part).for_each(|at| send(conn.frame(ACK, at, part)));
    (conn.sent, conn.highest) = (conn.data.len(), conn.data.len());
    wait(&mut conn, Conn::delivered);
    thread::sleep(Duration::from_millis(500));
    send(conn.frame(RST | ACK, conn.sent, 0));
    thread::sleep(Duration::from_millis(50));
    let mut got = Vec::new();
    let end = program.read_to_end(&mut got).map_err(|error| error.kind());
    assert_eq!((got == conn.data, end), (true, Err(ErrorKind::ConnectionReset)), "the program got {}", got.len());
}

/// Gives the network a SYN from Linux and waits for the answer. Returns the number it will start from.
fn open(net: &mut Net, guest: &Mutex<Guest>, flow: Flow) -> u32 {
    ask(net, guest, frame(flow, 5, 0, SYN, b""), SYN).wrapping_add(1)
}

/// The connections of containers in the order in which the network opened them.
fn opened(net: &Net) -> Vec<Flow> {
    net.tcp.iter().map(|(id, tcp)| (*id, tcp.flow)).collect::<BTreeMap<_, _>>().into_values().collect()
}

/// The same connection, but from another port.
fn next(flow: Flow, step: u16) -> Flow {
    (SocketAddrV4::new(*flow.0.ip(), flow.0.port() + step), flow.1)
}

fn call(guest: &Mutex<Guest>, flows: impl IntoIterator<Item = Flow>) {
    guest.lock().unwrap().frames.extend(flows.into_iter().map(|flow| frame(flow, 5, 0, SYN, b"")));
}

/// Waits until it is time for look_back and calls it.
fn wait_check(net: &mut Net) {
    let at = net.check.expect("look_back is not scheduled");
    thread::sleep(at.saturating_duration_since(Instant::now()));
    net.look_back();
}

/// Whether macOS gives this port. A TcpListener from std would take it anyway: it asks for SO_REUSEADDR.
fn is_free(port: u16) -> bool {
    let mut address: libc::sockaddr_in = unsafe { zeroed() };
    (address.sin_family, address.sin_port) = (libc::AF_INET as u8, port.to_be());
    address.sin_addr.s_addr = u32::from_ne_bytes(Ipv4Addr::LOCALHOST.octets());
    let socket = unsafe { OwnedFd::from_raw_fd(libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0)) };
    let size = size_of::<libc::sockaddr_in>() as u32;
    unsafe { libc::bind(socket.as_raw_fd(), (&raw const address).cast(), size) == 0 }
}

/// Ends the connection: first the container, which gave `last`, then the program on the Mac.
fn finish(net: &mut Net, guest: &Mutex<Guest>, flow: Flow, seq: u32, first: u32, last: &[u8], program: &TcpStream) {
    const FIN_WAIT_2: u8 = 9;
    guest.lock().unwrap().frames.push_back(frame(flow, seq, first, FIN | ACK, last));
    let until = Instant::now() + Duration::from_secs(5);
    while net.tcp.values().any(|tcp| state(&tcp.socket) != FIN_WAIT_2) && Instant::now() < until {
        work(net);
        thread::sleep(Duration::from_millis(1));
    }
    program.shutdown(Shutdown::Write).unwrap();
    let end = seq + last.len() as u32 + 1;
    let fin = ask(net, guest, frame(flow, end, first, ACK, b""), FIN);
    guest.lock().unwrap().frames.push_back(frame(flow, end, fin.wrapping_add(1), ACK, b""));
    work(net);
    assert!(net.tcp.is_empty(), "the connection is not forgotten yet");
}

/// The Mac is out of ports for a while. The container would believe a refusal, and Linux would repeat the SYN only
/// in a second. Every failure stops new connections on the whole Mac for a moment, so one tries and the others wait.
#[test]
fn no_ports() {
    let _alone = ALONE.lock();
    let (guest, mut net, _door, flow) = line();
    PORTS.store(0, SeqCst);
    let tried = NO_PORT.load(SeqCst);
    call(&guest, [flow, next(flow, 1), next(flow, 2), flow]); // the first one is repeated by Linux
    work(&mut net);
    assert_eq!((NO_PORT.load(SeqCst) - tried, net.tcp.len()), (1, 0), "only one should try");
    assert!(guest.lock().unwrap().sent.is_empty(), "the container got a refusal");
    let begin = Instant::now();
    PORTS.store(-1, SeqCst);
    wait_check(&mut net);
    assert!(begin.elapsed() < Duration::from_millis(500), "Linux would have been faster: {:?}", begin.elapsed());
    assert_eq!(net.tcp.len(), 3, "all of them, each once");
    // There is no port 0, yet macOS answers the same for it. A program with an empty PORT would wait for two minutes.
    let nowhere = (flow.0, SocketAddrV4::new(HOST, 0));
    call(&guest, [nowhere]);
    work(&mut net);
    let answer = guest.lock().unwrap().sent.pop().map(|(frame, _)| frame[IP + 33]);
    assert_eq!(answer, Some(RST | ACK), "port 0");
    open(&mut net, &guest, flow);
    forget(net);
}

/// The proxy is silent, and it has no places left. This does not hold up those that go past it.
#[test]
fn a_busy_proxy_holds_nobody_else() {
    let _alone = ALONE.lock();
    let (guest, mut net, _door, flow) = line();
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let _on = proxy::tests::through(&silent.local_addr().unwrap().to_string());
    let far = SocketAddrV4::new(Ipv4Addr::new(169, 254, 7, 7), 443);
    call(&guest, (0..50).map(|step| (next(flow, step).0, far)));
    call(&guest, [next(flow, 60)]);
    work(&mut net);
    let open = opened(&net);
    assert!(open.len() < 51, "the places have not run out");
    assert!(open.contains(&next(flow, 60)), "waits in a queue behind others");
    forget(net);
}

/// There are no ports, 30 containers wait, and new ones keep coming. Ports get free one by one and are taken in turn.
#[test]
fn ports_in_turn() {
    let _alone = ALONE.lock();
    let (guest, mut net, _door, flow) = line();
    let all: Vec<Flow> = (0..60).map(|step| next(flow, step)).collect();
    PORTS.store(0, SeqCst);
    call(&guest, all[..30].to_vec());
    work(&mut net);
    for turn in 0..60 {
        assert_eq!(opened(&net), all[..turn], "the port did not go to the one that waited longest");
        if let Some(&new) = all.get(30 + turn) {
            call(&guest, [new]);
        }
        if turn % 10 == 5 {
            call(&guest, all[turn..30.max(turn)].to_vec()); // Linux repeats, but the place in the queue stays the same
        }
        work(&mut net);
        let (tried, begin) = (NO_PORT.load(SeqCst), Instant::now());
        assert!(net.check.is_some_and(|at| at <= begin + AGAIN), "the queue was forgotten");
        PORTS.store(1, SeqCst);
        net.look_back();
        assert!(NO_PORT.load(SeqCst) - tried <= 1, "one pass for one failure");
    }
    assert_eq!(opened(&net), all);
    PORTS.store(-1, SeqCst);
    forget(net);
}

/// The program closed the socket while it waited for a port. Linux does not say so, it only stops repeating the SYN.
#[test]
fn gave_up() {
    let _alone = ALONE.lock();
    let (guest, mut net, door, flow) = line();
    let (patient, late) = (next(flow, 1), next(flow, 2));
    PORTS.store(0, SeqCst);
    call(&guest, [flow, patient]);
    work(&mut net);
    net.short.iter_mut().for_each(|syn| syn.since -= SILENT * 2 / 3);
    call(&guest, [patient]);
    work(&mut net);
    net.short.iter_mut().for_each(|syn| syn.since -= SILENT * 6 / 5); // the gaps between repeats grow
    PORTS.store(1, SeqCst);
    net.look_back();
    assert_eq!(opened(&net), [patient], "the port went to one that no longer waits");
    assert!(net.short.is_empty());
    PORTS.store(-1, SeqCst);
    door.accept().unwrap();
    let first = open(&mut net, &guest, patient);
    guest.lock().unwrap().frames.push_back(frame(patient, 6, first, ACK, b""));
    work(&mut net);
    // This one got a port, but the program is gone, and Linux answers our SYN-ACK with a reset.
    let first = open(&mut net, &guest, late);
    let (mut program, own) = door.accept().unwrap();
    guest.lock().unwrap().frames.push_back(frame(late, 6, first, RST, b""));
    work(&mut net);
    net.tcp.values_mut().filter_map(|tcp| tcp.cut.as_mut()).for_each(|(_, at)| *at -= LEAVE);
    net.look_back();
    work(&mut net);
    assert_eq!(opened(&net), [patient], "a connection for nobody");
    assert_eq!(program.read(&mut [0]).map_err(|error| error.kind()), Err(ErrorKind::ConnectionReset));
    assert!(is_free(own.port()), "and there is no need to keep the port");
    forget(net);
}

/// The container ended the connection first. macOS would keep our port for half a minute more, and after 16 thousand
/// connections in a row no program would have any left. What the program on the Mac has not read yet, it still gets.
#[test]
fn port_is_free() {
    let _alone = ALONE.lock();
    let (guest, mut net, door, flow) = line();
    let first = open(&mut net, &guest, flow);
    let (mut program, own) = door.accept().unwrap();
    finish(&mut net, &guest, flow, 6, first, b"bye", &program);
    let begin = Instant::now();
    assert!(!is_free(own.port()), "a piece of the old connection could get into a new one");
    while !net.leaving.is_empty() && begin.elapsed() < Duration::from_secs(5) {
        wait_check(&mut net);
    }
    assert!(begin.elapsed() >= LEAVE * 9 / 10, "given back after {:?}", begin.elapsed());
    assert!(is_free(own.port()), "port {} is still taken", own.port());
    let mut got = String::new();
    assert_eq!((program.read_to_string(&mut got).ok(), &got[..]), (Some(3), "bye"));
    forget(net);
}

/// An answer is cut short: the VM process has ended, or the client asked for another name without waiting. The program on
/// the Mac must see a reset, or an answer without a length would look whole. If Linux finished on its own and macOS took
/// it all, the end is normal, even if not all is read. A client that asked for another name first gets what has come.
#[test]
fn half_an_answer() {
    let _alone = ALONE.lock();
    let answer = content(1, 0, 8 << 20); // macOS itself takes up to 6 MB even if nobody reads: 2 to send, 4 to receive
    let request = |name: &str| format!("GET / HTTP/1.1\r\nHost: {name}.localhost\r\n\r\n");
    let ends = ["the process ended", "FIN, and the process ended", "FIN and RST"];
    let cases = ["container", "port", "name"].into_iter().flat_map(|who| ends.map(|end| (who, end)));
    for (who, end) in cases.chain([("name", "another name")]) {
        let (guest, mut net, door, mut flow) = line();
        let (near, far) = UnixStream::pair().unwrap();
        net.control = Some(near);
        let program = if who == "container" {
            open(&mut net, &guest, flow);
            door.accept().unwrap().0
        } else {
            if who == "port" {
                super::send(&far, OPEN_TCP, INNER, Some(door.as_raw_fd())).unwrap();
                net.command();
            }
            let mut client = TcpStream::connect(door.local_addr().unwrap()).unwrap();
            if who == "name" {
                client.write_all(request("a").as_bytes()).unwrap();
                let (socket, _) = door.accept().unwrap();
                join(&far, "172.18.0.5:3000".parse().unwrap(), socket.as_raw_fd()).unwrap();
                net.command();
            }
            while net.tcp.is_empty() {
                work(&mut net); // macOS finishes the handshake later than it answers the client
            }
            flow = net.tcp.values().next().unwrap().flow;
            client
        };
        program.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let first = net.tcp.values().next().unwrap().first;
        let say = |number: usize, flags: u8, data: &[u8]| {
            guest.lock().unwrap().frames.push_back(frame(flow, 5 + number as u32, first, flags, data));
        };
        match who {
            "container" => {}
            "port" => say(0, SYN | ACK, b""),
            _ => _ = ask(&mut net, &guest, frame(flow, 5, first, SYN | ACK, b""), PSH), // the question reached Linux
        }
        answer.chunks(60_000).enumerate().for_each(|(part, data)| say(1 + part * 60_000, ACK, data));
        if end.starts_with("FIN") {
            say(1 + answer.len(), FIN | ACK, b"");
        }
        if end == "FIN and RST" {
            say(2 + answer.len(), RST | ACK, b"");
        }
        let (mut got, mut cut, mut piece, begin) = (Vec::new(), Ok(()), vec![0; 100_000], Instant::now());
        let mut go_on = |net: &mut Net, reads: bool| {
            assert!(begin.elapsed() < Duration::from_secs(5), "{who}, {end}: the network is stuck");
            step(net, &guest);
            if reads {
                match (&program).read(&mut piece) {
                    Ok(size) => got.extend(&piece[..size]),
                    Err(error) if error.kind() == ErrorKind::WouldBlock => {}
                    Err(error) => cut = Err(error.kind()), // macOS says so once, after that comes a normal end
                }
            }
        };
        let time = |net: &Net| match end {
            "FIN and RST" => net.tcp.is_empty(),
            "FIN, and the process ended" => net.tcp.values().all(|tcp| tcp.shut),
            _ => net.tcp.values().any(|tcp| tcp.blocked),
        };
        program.set_nonblocking(true).unwrap();
        while !time(&net) {
            go_on(&mut net, end.starts_with("FIN"));
        }
        if end == "another name" {
            (&program).write_all(request("b").as_bytes()).unwrap();
            while net.tcp.values().any(|tcp| !tcp.aborted) {
                go_on(&mut net, false);
            }
            while !net.tcp.is_empty() {
                go_on(&mut net, true);
            }
        }
        assert!(got.len() < answer.len() || net.tcp.is_empty(), "{who}, {end}: nothing to check, everything is already read");
        drop(net);
        if end == ends[0] {
            // macOS sends a reset once, and nobody takes it before acknowledging everything. To the next acknowledgment
            // it sends another, but not within 200 ms (net.inet.tcp.rst_rlc_bucket_ms). A slow program takes longer.
            thread::sleep(Duration::from_millis(250));
        }
        program.set_nonblocking(false).unwrap();
        let last = cut.and_then(|()| (&program).read_to_end(&mut got).map_err(|error| error.kind()));
        assert!(answer.starts_with(&got), "{who}, {end}: the data is corrupted");
        let (last, all) = (last.map(|_| "end"), got.len() == answer.len());
        let right = if end.starts_with("FIN") { Ok("end") } else { Err(ErrorKind::ConnectionReset) };
        assert_eq!((last, all || end == ends[0]), (right, true), "{who}, {end}: {} arrived", got.len());
    }
}

/// Linux took the same port again, and frames of the old connection arrive only now. They do not belong to the new one:
/// the program on the Mac must not get a byte of them, and they cannot acknowledge its data or reset the connection.
#[test]
fn alien() {
    let _alone = ALONE.lock();
    let (guest, mut net, door, flow) = line();
    let old = open(&mut net, &guest, flow);
    let program = door.accept().unwrap().0;
    finish(&mut net, &guest, flow, 6, old, b"old", &program);
    // Linux starts a new connection from a higher number than the old one, but the old one may have gone even farther.
    const NEW: u32 = 1_000_000;
    const FAR: u32 = NEW + 2 * WINDOW as u32;
    let first = ask(&mut net, &guest, frame(flow, NEW, 0, SYN, b""), SYN).wrapping_add(1);
    let mut program = door.accept().unwrap().0;
    program.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let late = |net: &mut Net| {
        for start in [6, FAR] {
            for ack in [old, first, first.wrapping_add(4)] {
                let pieces: [(u32, u8, &[u8]); 7] = [
                    (start, ACK, b"old"),
                    (start, FIN | ACK, b"old"),
                    (start + 3, FIN | ACK, b""),
                    (start + 3, ACK, b""),
                    (start + 4, RST | ACK, b""),
                    (start, RST, b""),
                    (start + 4, RST, b""),
                ];
                let pieces = pieces.map(|(seq, flags, data)| frame(flow, seq, ack, flags, data));
                guest.lock().unwrap().frames.extend(pieces);
                work(net);
            }
        }
        assert!(net.tcp.values().all(|tcp| tcp.cut.is_none()), "the reset of the old one is not ours");
    };
    late(&mut net);
    guest.lock().unwrap().frames.push_back(frame(flow, NEW + 1, first, ACK, b"new"));
    work(&mut net);
    late(&mut net);
    program.write_all(b"mine").unwrap();
    ask(&mut net, &guest, frame(flow, NEW + 4, first, ACK, b""), PSH);
    late(&mut net);
    assert_eq!(net.tcp.values().map(|tcp| tcp.buffer.len).sum::<usize>(), 4, "Linux has not acknowledged this yet");
    guest.lock().unwrap().frames.push_back(frame(flow, NEW + 4, first.wrapping_add(4), FIN | ACK, b" own"));
    work(&mut net);
    late(&mut net);
    let mut got = String::new();
    assert_eq!((program.read_to_string(&mut got).ok(), &got[..]), (Some(7), "new own"));
    assert_eq!(net.tcp.values().map(|tcp| tcp.buffer.len).collect::<Vec<_>>(), [0], "the container still waits for an answer");
    forget(net);
}

/// The numbers repeat every 4 GB. A reset that is a little behind the last data belongs to the connection even then.
#[test]
fn round() {
    let _alone = ALONE.lock();
    let (guest, mut net, _door, flow) = line();
    let (first, mut seq) = (open(&mut net, &guest, flow), 6u32);
    for step in [1 << 30, 1 << 30, 1 << 30, 1 << 30, 0] {
        guest.lock().unwrap().frames.push_back(frame(flow, seq, first, ACK, b"x"));
        work(&mut net);
        let tcp = net.tcp.values_mut().next().unwrap();
        assert_eq!(tcp.expected, seq.wrapping_add(1), "the data was not taken");
        tcp.expected = tcp.expected.wrapping_add(step); // as if another gigabyte has passed
        seq = tcp.expected;
    }
    guest.lock().unwrap().frames.push_back(frame(flow, seq.wrapping_sub(100), first, RST | ACK, b""));
    let until = Instant::now() + Duration::from_secs(3);
    while !net.tcp.is_empty() && Instant::now() < until {
        work(&mut net);
        net.look_back();
    }
    assert!(net.tcp.is_empty(), "the reset went unnoticed");
    forget(net);
}

/// The program in the container has turned keepalive on, and Linux asks if the connection is alive: it
/// sends an old number without data. After several such questions with no answer it cuts the connection.
#[test]
fn keepalive() {
    let _alone = ALONE.lock();
    let (guest, mut net, door, flow) = line();
    let first = open(&mut net, &guest, flow);
    let mut send = |seq, data: &[u8]| {
        guest.lock().unwrap().frames.push_back(frame(flow, seq, first, ACK, data));
        work(&mut net);
        let sent = take(&mut guest.lock().unwrap().sent);
        sent.iter().map(|(frame, _)| (frame[IP + 33], be32(&frame[IP + 24..]), be32(&frame[IP + 28..]))).collect::<Vec<_>>()
    };
    send(6, b"");
    assert_eq!(send(6, b""), [], "an ordinary acknowledgement expects no answer");
    assert_eq!(send(5, b""), [(ACK, first, 6)], "the program has sent nothing yet");
    assert_eq!(send(6, b"abc"), [(ACK, first, 9)]);
    assert_eq!(send(9, b""), []);
    assert_eq!(send(8, b""), [(ACK, first, 9)]);
    drop(door);
    forget(net);
}

/// Linux takes a new window only from a frame that is no older than those it has seen. It may have thrown the data away
/// for lack of memory and kept the number: an acknowledgement with an old one would go unheard, and the connection
/// would stall forever. But the number must not pass the end of its window either: Linux drops such a frame whole.
#[test]
fn numbers_do_not_go_back() {
    let _alone = ALONE.lock();
    let (guest, mut net, door, flow) = line();
    let first = open(&mut net, &guest, flow);
    let mut program = door.accept().unwrap().0;
    let say = |seq, ack: usize, window| {
        let frame = tcp_header(&(flow.1, flow.0), 1460, seq, first.wrapping_add(ack as u32), ACK, window, &[], 0);
        guest.lock().unwrap().frames.push_back(frame);
    };
    // The frames up to the first one with that much data: the place in the stream and the size.
    let until = |net: &mut Net, size: usize| {
        let (begin, mut all): (_, Vec<(u32, usize)>) = (Instant::now(), Vec::new());
        while all.last().is_none_or(|&(_, last)| last != size) {
            assert!(begin.elapsed() < Duration::from_secs(5), "no frame of {size} bytes, there were {all:?}");
            let frames = step(net, &guest);
            all.extend(frames.iter().map(|frame| (be32(&frame[IP + 24..]).wrapping_sub(first), frame.len() - IP - 40)));
        }
        all
    };
    say(6, 0, 65535);
    for part in 0..2 {
        program.write_all(&[part; 1000]).unwrap();
        assert_eq!(until(&mut net, 1000).last(), Some(&(part as u32 * 1000, 1000)));
    }

    // Linux is out of memory: it has thrown both pieces away and closed the window.
    say(6, 0, 0);
    assert_eq!(until(&mut net, 1).last(), Some(&(0, 1)), "a probe past the end of the window");
    say(5, 0, 0);
    assert_eq!(until(&mut net, 0).last(), Some(&(2000, 0)), "an answer with a number older than those Linux has seen");
    // A repeat begins before what Linux has seen, so it takes no window from it, be it a part or everything.
    say(6, 0, 1000);
    assert_eq!(until(&mut net, 0), [(0, 1000), (2000, 0)]);
    say(6, 0, 0);
    assert_eq!(until(&mut net, 1).last(), Some(&(0, 1)), "a probe past the end of the window");
    say(6, 0, 65535);
    assert_eq!(until(&mut net, 0), [(0, 2000), (2000, 0)]);

    // Nothing but the probe has gone past the end of the window.
    say(6, 2000, 0);
    program.write_all(b"more").unwrap();
    assert_eq!(until(&mut net, 1).last(), Some(&(2000, 1)), "a probe past the end of the window");
    say(5, 2000, 0);
    assert_eq!(until(&mut net, 0).last(), Some(&(2000, 0)), "an answer with a number past the end of the window");

    // The end of a stream takes a number too. Linux dropped it and the last bytes but read the acknowledgement after.
    say(6, 2000, 65535);
    assert_eq!(until(&mut net, 4).last(), Some(&(2000, 4)));
    program.shutdown(Shutdown::Write).unwrap();
    assert_eq!(until(&mut net, 0), [(2004, 0)], "end");
    say(6, 2000, 0);
    assert_eq!(until(&mut net, 1).last(), Some(&(2000, 1)), "a probe past the end of the window");
    // We do not know if the window went past the end, so the answer has two numbers: past the end and at the end.
    say(5, 2000, 0);
    assert!(until(&mut net, 0).ends_with(&[(2005, 0), (2004, 0)]));
    say(6, 2000, 65535);
    assert_eq!(until(&mut net, 0), [(2000, 4), (2004, 0), (2005, 0)]);
    // The end was acknowledged late, after the network had begun to send it again: there is nothing left to repeat.
    say(6, 2000, 0);
    assert_eq!(until(&mut net, 1).last(), Some(&(2000, 1)), "a probe past the end of the window");
    say(6, 2005, 65535);
    let late: Vec<_> = (0..100).flat_map(|_| step(&mut net, &guest)).collect();
    assert!(late.is_empty() && net.tcp.values().all(|tcp| tcp.fin_received), "{} frames", late.len());
    drop(door);
    forget(net);
}

/// Linux went silent in an open connection. The program on the Mac gets a
/// reset, and without a line in the log nobody could find the reason later.
#[test]
fn silent_linux() {
    let _alone = ALONE.lock();
    let (guest, mut net, door, flow) = line();
    let first = open(&mut net, &guest, flow);
    let mut program = door.accept().unwrap().0;
    guest.lock().unwrap().frames.push_back(frame(flow, 6, first, ACK, b""));
    program.write_all(b"question").unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    while net.tcp.values().any(|tcp| tcp.sent < 8) {
        assert!(Instant::now() < until, "the question has not left");
        step(&mut net, &guest);
    }
    // So as not to wait for two minutes, every repeat is due at once.
    for told in [0; 12].into_iter().chain([1]) {
        net.tcp.values_mut().for_each(|tcp| tcp.since -= Duration::from_secs(60));
        net.look_back();
        work(&mut net);
        assert_eq!((net.mute, net.tcp.len()), (told, 1 - told));
    }
    let end = program.read(&mut [0; 8]).map_err(|error| error.kind());
    assert_eq!(end, Err(ErrorKind::ConnectionReset));
    drop(door);
    forget(net);
}

/// macOS says only once that a socket is ready. If that word is lost, the connection must not stall forever:
/// the program waits until its data is taken or new data comes, and the network waits for the word.
#[test]
fn unsaid() {
    let _alone = ALONE.lock();
    let (guest, mut net, door, flow) = line();
    let say = |seq, ack, flags, data: &[u8]| guest.lock().unwrap().frames.push_back(frame(flow, seq, ack, flags, data));
    let lose = |net: &Net, filter| {
        let mut event: libc::kevent64_s = unsafe { zeroed() };
        let socket = &net.tcp.values().next().unwrap().socket;
        (event.ident, event.filter, event.flags) = (socket.as_raw_fd() as u64, filter, libc::EV_DELETE);
        change(net.events, &event);
    };
    let until = |net: &mut Net, ready: &mut dyn FnMut(&Net, &[Vec<u8>]) -> bool| {
        let begin = Instant::now();
        loop {
            let frames = step(net, &guest);
            if ready(net, &frames) {
                return begin.elapsed();
            }
            assert!(begin.elapsed() < Duration::from_secs(5), "the connection stands still, noticed {}", net.unsaid);
        }
    };

    // The socket is connected.
    say(5, 0, SYN, b"");
    until(&mut net, &mut |net, _| !net.tcp.is_empty());
    lose(&net, libc::EVFILT_WRITE);
    let mut first = 0;
    until(&mut net, &mut |_, frames| {
        frames.iter().filter(|frame| frame[IP + 33] & SYN != 0).for_each(|frame| first = be32(&frame[IP + 24..]).wrapping_add(1));
        first != 0
    });
    assert_eq!(net.unsaid, 1);
    let mut program = door.accept().unwrap().0;
    program.set_nonblocking(true).unwrap();
    say(6, first, ACK, b"");
    let id = *net.tcp.keys().next().unwrap();

    // While the words arrive, we find nothing ourselves, however often we look.
    let begin = Instant::now();
    until(&mut net, &mut |_, _| begin.elapsed() > STILL * 8);
    assert_eq!((net.unsaid, net.tcp[&id].looks), (1, 3));

    // The program has sent data.
    lose(&net, libc::EVFILT_READ);
    program.write_all(b"question").unwrap();
    let took = until(&mut net, &mut |_, frames| frames.iter().any(|frame| frame.ends_with(b"question")));
    assert_eq!(net.unsaid, 2, "the question of the program came in {took:?}");
    say(6, first.wrapping_add(8), ACK, b"");
    program.write_all(b"another").unwrap();
    until(&mut net, &mut |_, frames| frames.iter().any(|frame| frame.ends_with(b"another")));
    assert_eq!(net.unsaid, 2, "the next question is heard without help");
    let first = first.wrapping_add(15);
    say(6, first, ACK, b"");

    // The program has made room.
    let mut answer = Vec::new();
    let fill = |net: &mut Net, answer: &mut Vec<u8>| {
        while !net.tcp[&id].blocked {
            assert!(answer.len() < 64 << 20, "the program does not read, but the socket takes everything");
            let part = content(7, answer.len(), 32 << 10);
            say(6 + answer.len() as u32, first, ACK, &part);
            answer.extend(part);
            step(net, &guest);
        }
    };
    fill(&mut net, &mut answer);
    lose(&net, libc::EVFILT_WRITE);
    let mut got: Vec<u8> = Vec::new();
    let took = until(&mut net, &mut |_, _| {
        let mut part = vec![0; 1 << 20];
        while let Ok(size @ 1..) = program.read(&mut part) {
            got.extend(&part[..size]);
        }
        got.len() == answer.len()
    });
    assert!(got == answer, "corrupted");
    assert_eq!(net.unsaid, 3, "the answer came in {took:?}");

    // The program has cut the connection when there was nothing more to take from it and nothing more to give to it.
    let mut full = 0;
    until(&mut net, &mut |net, _| {
        while program.write(&[7; 64 << 10]).is_ok() {}
        full = if net.tcp[&id].readable && !net.tcp[&id].reading { full + 1 } else { 0 };
        full > 5
    });
    fill(&mut net, &mut answer);
    lose(&net, libc::EVFILT_WRITE);
    option(program.as_raw_fd(), libc::SOL_SOCKET, libc::SO_LINGER, &libc::linger { l_onoff: 1, l_linger: 0 });
    drop(program);
    until(&mut net, &mut |net, _| net.tcp.is_empty());
    assert_eq!(net.unsaid, 4);
    drop(door);
    forget(net);
}

/// The container is dead, and the program on the Mac goes on sending and reads no answers: it
/// has to learn of the reset. One that is silent and reads the answer later gets all of it.
#[test]
fn a_program_that_only_writes_hears_of_the_end() {
    let _alone = ALONE.lock();
    for writes in [true, false] {
        let (guest, mut net, door, flow) = line();
        let first = open(&mut net, &guest, flow);
        let mut program = door.accept().unwrap().0;
        program.set_nonblocking(true).unwrap();
        let id = *net.tcp.keys().next().unwrap();
        let say = |seq, flags, data: &[u8]| guest.lock().unwrap().frames.push_back(frame(flow, seq, first, flags, data));
        let mut answer = Vec::new();
        while !net.tcp[&id].blocked {
            assert!(answer.len() < 64 << 20, "the program does not read, but the socket takes everything");
            let part = content(3, answer.len(), 32 << 10);
            say(6 + answer.len() as u32, ACK, &part);
            answer.extend(part);
            step(&mut net, &guest);
        }
        let begin = Instant::now();
        while writes && begin.elapsed() < STUCK / 2 {
            while program.write(&[7; 64 << 10]).is_ok() {}
            step(&mut net, &guest);
        }
        say(6 + answer.len() as u32, RST | ACK, b"");
        let begin = Instant::now();
        while begin.elapsed() < STUCK * 3 && !net.tcp.is_empty() {
            step(&mut net, &guest);
        }
        assert_eq!(net.tcp.is_empty(), writes, "writes: {writes}, it took {:?}", begin.elapsed());
        if writes {
            assert!(begin.elapsed() > STUCK, "it could not even read to the end");
            assert!(program.write(&[7]).is_err(), "the program has not heard of the reset");
            continue;
        }
        let mut got = Vec::new();
        let mut drain = |got: &mut Vec<u8>| {
            let mut part = vec![0; 1 << 20];
            while let Ok(size @ 1..) = program.read(&mut part) {
                got.extend(&part[..size]);
            }
        };
        while !net.tcp.is_empty() {
            assert!(begin.elapsed() < STUCK * 10, "{} of {} arrived", got.len(), answer.len());
            drain(&mut got);
            step(&mut net, &guest);
        }
        drain(&mut got);
        assert!(got == answer, "{} of {} arrived", got.len(), answer.len());
    }
}

/// A program on the Mac has answered and dropped the connection without reading the whole question. The container gets everything we
/// have managed to read and only then hears about the drop. And if it takes nothing, it hears about it anyway.
#[test]
fn a_reset_comes_after_the_answer() {
    let _alone = ALONE.lock();
    for reads in [true, false] {
        let (guest, mut net, door, flow) = line();
        let first = open(&mut net, &guest, flow);
        let mut program = door.accept().unwrap().0;
        let say = |ack, window: u16, flags, data: &[u8]| {
            let mut frame = frame(flow, 6 + (data.is_empty() as u32) * 8, ack, flags, data);
            frame[IP + 34..IP + 36].copy_from_slice(&window.to_be_bytes());
            guest.lock().unwrap().frames.push_back(frame);
        };
        say(first, 0, ACK, b"question"); // the window is closed: the answer stays with us
        let answer = content(5, 0, 300_000);
        program.set_nonblocking(true).unwrap();
        let (mut written, begin) = (0, Instant::now());
        while written < answer.len() || net.tcp.values().any(|tcp| tcp.buffer.len < answer.len()) {
            assert!(begin.elapsed() < Duration::from_secs(5), "the answer is not read: {written} sent");
            written += program.write(&answer[written..]).unwrap_or(0);
            step(&mut net, &guest);
        }
        drop(program); // the question is unread, so macOS sends a reset instead of the end
        while net.tcp.values().any(|tcp| tcp.broken.is_none()) {
            assert!(begin.elapsed() < Duration::from_secs(5), "macOS has not told of the reset");
            step(&mut net, &guest);
        }
        let (mut got, mut reset, begin) = (Vec::<u8>::new(), false, Instant::now());
        while !reset {
            assert!(begin.elapsed() < STUCK * 3, "reads: {reads}, no reset, {} have come", got.len());
            if reads {
                say(first.wrapping_add(got.len() as u32), 60_000, ACK, b"");
            }
            for frame in step(&mut net, &guest) {
                let at = be32(&frame[IP + 24..]).wrapping_sub(first) as usize;
                if frame[IP + 33] & RST != 0 {
                    reset = true;
                } else if reads && at <= got.len() && at + frame.len() > IP + 40 + got.len() {
                    got.extend(&frame[IP + 40 + got.len() - at..]);
                }
            }
        }
        assert!(net.tcp.is_empty(), "the connection has stayed");
        if reads {
            assert!(got == answer, "{} of {} have come before the reset", got.len(), answer.len());
        } else {
            assert!(begin.elapsed() > STUCK / 2, "there was no time even to read");
        }
    }
}

/// Linux asks us about the other side, and we have to learn about it from macOS almost as often.
#[test]
fn vouched() {
    let _alone = ALONE.lock();
    let (guest, mut net, _door, flow) = line();
    let first = open(&mut net, &guest, flow);
    let socket = net.tcp.values().next().unwrap().socket.as_raw_fd();
    option(socket, libc::IPPROTO_TCP, libc::TCP_KEEPALIVE, &7200i32); // as with connections to the internet
    // This many seconds ago Linux asked the previous time.
    let mut pause = |ago| {
        let last = net.tcp.values_mut().filter_map(|tcp| tcp.vouched.as_mut());
        last.for_each(|at| *at -= Duration::from_secs(ago));
        guest.lock().unwrap().frames.push_back(frame(flow, 5, first, ACK, b""));
        work(&mut net);
        let (mut now, mut size) = (0i32, 4);
        unsafe { libc::getsockopt(socket, libc::IPPROTO_TCP, libc::TCP_KEEPALIVE, (&raw mut now).cast(), &mut size) };
        now
    };
    assert_eq!([pause(0), pause(300), pause(15), pause(40)], [7200, 300, 15, 15]);
    forget(net);
}

/// An acknowledgement overtaken by data looks like a question, but the program never asked to probe more often.
#[test]
fn not_a_question() {
    let _alone = ALONE.lock();
    let (guest, mut net, _door, flow) = line();
    let first = open(&mut net, &guest, flow);
    let socket = net.tcp.values().next().unwrap().socket.as_raw_fd();
    option(socket, libc::IPPROTO_TCP, libc::TCP_KEEPALIVE, &7200i32); // as with connections to the internet
    for seq in [6, 9, 12] {
        guest.lock().unwrap().frames.extend([frame(flow, seq, first, ACK, b"abc"), frame(flow, seq, first, ACK, b"")]);
        work(&mut net);
    }
    let (mut now, mut size) = (0i32, 4);
    unsafe { libc::getsockopt(socket, libc::IPPROTO_TCP, libc::TCP_KEEPALIVE, (&raw mut now).cast(), &mut size) };
    assert_eq!(now, 7200);
    forget(net);
}

/// The program in the container has finished sending and waits for the answer, and Linux asks if the connection
/// is alive. If TCP_KEEPINTVL is changed at this moment, macOS closes the connection after TCP_KEEPCNT such
/// intervals, even if the answer is already on its way, and the program gets a cut-off piece that looks whole.
#[test]
fn patient() {
    let _alone = ALONE.lock();
    let setting = |socket, name| {
        let (mut value, mut size) = (0i32, 4);
        unsafe { libc::getsockopt(socket, libc::IPPROTO_TCP, name, (&raw mut value).cast(), &mut size) };
        value
    };
    let (guest, mut net, door, flow) = line();
    let first = open(&mut net, &guest, flow);
    let mut server = door.accept().unwrap().0;
    let socket = net.tcp.values().next().unwrap().socket.as_raw_fd();
    option(socket, libc::IPPROTO_TCP, libc::TCP_KEEPALIVE, &7200i32); // as with connections to the internet
    option(socket, libc::IPPROTO_TCP, libc::TCP_KEEPCNT, &1i32); // so as not to wait for eight intervals
    for flags in [FIN | ACK, ACK, ACK] {
        guest.lock().unwrap().frames.push_back(frame(flow, 6, first, flags, b""));
        work(&mut net);
        if flags & FIN != 0 {
            assert_eq!(server.read(&mut [0; 9]).unwrap(), 0, "the program on the Mac has learned that the sending is over");
            thread::sleep(Duration::from_millis(100));
        }
    }
    assert_eq!(setting(socket, libc::TCP_KEEPALIVE), SILENCE, "the questions did not reach macOS");
    thread::sleep(Duration::from_secs(setting(socket, libc::TCP_KEEPINTVL) as u64 + 1));
    server.write_all(b"answer").expect("macOS has closed a connection where an answer is awaited");
    ask(&mut net, &guest, frame(flow, 7, first, ACK, b""), PSH);
    let far = TcpListener::bind("127.0.0.1:0").unwrap();
    prepare(&far, false);
    assert_eq!(setting(far.as_raw_fd(), libc::TCP_KEEPINTVL), 30, "otherwise macOS notices the loss after 10 minutes");
    forget(net);
}

/// Linux sends frames of one connection from different processors, and a reset can overtake data and even the
/// handshake. The program on the Mac must get all that arrives. If something never does, the connection closes anyway.
#[test]
fn overtaken() {
    let _alone = ALONE.lock();
    let (guest, mut net, door, mut flow) = line();
    // Frames in the order they arrived: number, flags, data. A reset without ACK is the answer of Linux to our frame.
    let roads: [&[(u32, u8, &str)]; 7] = [
        &[(6, ACK, "one "), (13, RST | ACK, ""), (10, ACK, "two")],
        &[(13, RST | ACK, ""), (6, ACK, "one two")],
        &[(6, ACK, "one "), (10, RST, ""), (10, ACK, "two"), (13, RST | ACK, "")],
        &[(6, RST, ""), (13, RST | ACK, ""), (6, ACK, "one two")],
        &[(6, ACK, "one "), (10, RST, ""), (10, FIN | ACK, "two")],
        &[(6, FIN | ACK, "one two"), (14, RST, "")],
        &[(6, ACK, "one "), (13, RST | ACK, "")],
    ];
    for road in roads {
        flow.0.set_port(flow.0.port() + 1);
        let first = open(&mut net, &guest, flow);
        let mut client = door.accept().unwrap().0;
        client.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        for &(seq, flags, data) in road {
            guest.lock().unwrap().frames.push_back(frame(flow, seq, first, flags, data.as_bytes()));
            work(&mut net);
        }
        let all: String = road.iter().map(|(.., data)| *data).collect();
        if all != "one two" {
            net.look_back();
            assert_eq!(net.tcp.len(), 1, "it did not wait");
            net.tcp.values_mut().filter_map(|tcp| tcp.cut.as_mut()).for_each(|(_, at)| *at -= HOLD);
        }
        let until = Instant::now() + Duration::from_secs(3);
        while !net.tcp.is_empty() && Instant::now() < until {
            net.look_back();
            work(&mut net);
        }
        let mut got = String::new();
        let end = client.read_to_string(&mut got).map_err(|error| error.kind());
        let finished = road.iter().any(|(_, flags, _)| flags & FIN != 0);
        assert_eq!((got, end.is_ok()), (all, finished), "{road:?}, end {end:?}");
        assert!(end.is_ok() || end == Err(ErrorKind::ConnectionReset), "{road:?}, end {end:?}");
        assert!(net.tcp.is_empty(), "{road:?}: waiting in vain");
        guest.lock().unwrap().sent.clear();
    }
    forget(net);
}

#[test]
fn network() {
    play(1, 300, 50, Road { loss: 0.0, twice: 0.0, delay: 0 });
    play(2, 300, 50, Road { loss: 0.0, twice: 0.05, delay: 500 });
    play(3, 300, 100, Road { loss: 0.005, twice: 0.05, delay: 500 });
    // With few connections nobody completes forgotten work in passing.
    play(4, 60, 3, Road { loss: 0.0, twice: 0.0, delay: 0 });
    play(5, 60, 3, Road { loss: 0.02, twice: 0.0, delay: 100 });
}

#[test]
#[ignore = "takes a long time"]
fn soak() {
    let number = |name: &str, usual| std::env::var(name).ok().and_then(|text| text.parse().ok()).unwrap_or(usual);
    let (until, mut seed) = (Instant::now() + Duration::from_secs(number("SOAK", 60)), number("SEED", 100));
    while Instant::now() < until {
        let mut random = Random(mix(seed));
        let road = Road {
            loss: random.one(&[0.0, 0.0, 0.001, 0.005]),
            twice: random.one(&[0.0, 0.03, 0.1]),
            delay: random.one(&[0, 100, 500, 3000]),
        };
        play(seed, 400, random.one(&[30, 100, 200]), road);
        seed += 1;
    }
}

/// An open tab checks the link with one and the same message at equal intervals, and a person writes at will.
#[test]
fn heartbeat() {
    let frame = |key: [u8; 4], text: &str| {
        let mut frame = vec![0x81, 0x80 | text.len() as u8];
        frame.extend(key);
        frame.extend(text.bytes().zip(key.iter().cycle()).map(|(byte, key)| byte ^ key));
        frame
    };
    let (mut said, start) = (Said::default(), Instant::now());
    let mut at = |seconds: u64, key: u8, text: &str| said.again(&frame([key, 7, 1, key ^ 3], text), start + Duration::from_secs(seconds));
    let ping = r#"{"type":"ping"}"#;
    assert_eq!([at(1, 1, ping), at(31, 2, ping), at(61, 3, ping), at(91, 4, ping)], [false, false, true, true]);
    assert!(at(150, 5, ping), "a tab in the background: timers fire half as often");
    assert!(!at(1500, 6, ping), "the same message at another time could come from a person");
    assert!(!at(1530, 7, "hello"), "another message");
}

/// We ask for fast cores only while somebody on this Mac waits for an answer. A neighbor in the network, an open tab
/// that checks its connection and the answer of a program on the Mac to a container do not hurry the virtual machine.
#[test]
fn who_waits() {
    let _alone = ALONE.lock();
    let guest = Guest { room: (0..64).map(|id| (id, vec![0; 4096])).collect(), ..Default::default() };
    let guest = Arc::new(Mutex::new(guest));
    let mut net = Net::new(wire(&guest), None);
    let listener = TcpListener::bind("0.0.0.0:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let pair = |ip: IpAddr| (TcpStream::connect((ip, port)).unwrap(), OwnedFd::from(listener.accept().unwrap().0));
    let own = IpAddr::from(Ipv4Addr::LOCALHOST);
    let said = || due::SAID.replace(Some(Vec::new())).unwrap_or_default();
    let site = SocketAddrV4::new(GUEST, INNER);
    // The handshake with Linux is checked by others.
    let ask = |net: &mut Net, id: u64, client: &mut TcpStream, text: &[u8]| {
        client.write_all(text).unwrap();
        thread::sleep(Duration::from_millis(20));
        let tcp = net.tcp.get_mut(&id).unwrap();
        (tcp.stage, tcp.readable) = (Stage::Open, true);
        net.wake(id);
        work(net);
    };
    said();

    let (mut client, socket) = pair(own);
    net.invite(socket, site, GATEWAY);
    let id = net.last_id;
    let beside = [SocketAddrV4::new(GUEST, INNER + 1), SocketAddrV4::new(GATEWAY, INNER)];
    assert!(beside.iter().all(|&other| port_id(other) != port_id(site)), "each port has its own account");
    assert_eq!((said(), due::PORT.replace(0)), (vec![("asked", id)], port_id(site)), "a new connection");
    ask(&mut net, id, &mut client, b"question");
    assert_eq!((said(), due::PORT.get()), (vec![("asked", id)], port_id(site)));
    let tcp = &net.tcp[&id];
    let mut frame = tcp_header(&(tcp.flow.1, tcp.flow.0), 1460, tcp.expected, tcp.first, PSH | ACK, 65535, &[], 6);
    frame.extend(b"answer");
    guest.lock().unwrap().frames.push_back(frame);
    work(&mut net);
    assert_eq!(said(), [("answer", id)]);

    // A tab sends the same thing every 30 seconds.
    net.tcp.get_mut(&id).unwrap().web = Some(true);
    ask(&mut net, id, &mut client, b"ping");
    assert_eq!(said(), [("asked", id)], "the first message like this may have come from a person");
    let last = &mut net.tcp.get_mut(&id).unwrap().said[1];
    (last.at, last.gap) = (Some(Instant::now() - Duration::from_secs(30)), Duration::from_secs(30));
    ask(&mut net, id, &mut client, b"ping");
    assert_eq!(said(), [], "a check of the connection");
    net.close(id, false);
    assert_eq!(said(), [("answer", id)], "the connection is over");

    // A container has asked a program on the Mac, and its answer has come.
    let (mut program, socket) = pair(own);
    let id = net.add(socket, (site, SocketAddrV4::new(HOST, port)), Stage::Open);
    ask(&mut net, id, &mut program, b"answer");
    assert_eq!(said(), []);

    let Some(ip) = crate::lan::address() else { return println!("there is no network") };
    let (mut neighbour, socket) = pair(ip);
    net.invite(socket, site, GATEWAY);
    let id = net.last_id;
    ask(&mut net, id, &mut neighbour, b"question");
    assert!(net.tcp[&id].peer.is_some() && net.tcp[&id].buffer.len == 8);
    assert_eq!(said(), [], "a neighbor in the network");
}

/// macOS hears of a question from the thread net, and of the answer from the processor of Linux that handed it over.
#[test]
fn who_tells() {
    let _alone = ALONE.lock();
    let (_guest, shared, address) = start();
    let told = |who: usize| due::TOLD[who].load(SeqCst);
    thread::sleep(Duration::from_millis(50));
    let before = [told(0), told(1)];
    let _client = TcpStream::connect(address).unwrap();
    let late = Instant::now() + Duration::from_secs(2);
    while told(0) == before[0] {
        assert!(Instant::now() < late, "nobody has told about the client");
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(told(1), before[1]);
    Frames(shared).execute();
    assert_eq!(told(1), before[1] + 1);
}

/// A request by name (see src/names.rs). The client socket comes from the background process, the test plays Linux.
#[test]
fn by_name() {
    let _alone = ALONE.lock();
    let site: SocketAddrV4 = "172.18.0.5:3000".parse().unwrap();
    let (near, far) = UnixStream::pair().unwrap();
    far.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let guest = Guest { room: (0..64).map(|id| (id, vec![0; 4096])).collect(), ..Default::default() };
    let guest = Arc::new(Mutex::new(guest));
    let mut net = Net::new(wire(&guest), Some(near));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let here = listener.local_addr().unwrap();
    let request = |name: &str| format!("GET / HTTP/1.1\r\nHost: {name}.localhost\r\n\r\n");

    let come = |net: &mut Net| {
        let mut client = TcpStream::connect(here).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        client.write_all(request("a").as_bytes()).unwrap();
        let socket = loop {
            if let Ok((socket, _)) = listener.accept() {
                break socket;
            }
        };
        join(&far, site, socket.as_raw_fd()).unwrap();
        net.command();
        client
    };
    // Waits for a frame with this flag from the network. Returns where it is from and to, the numbers and the data.
    let wait = |net: &mut Net, flag: u8| {
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            for id in net.tcp.keys().copied().collect::<Vec<_>>() {
                net.tcp.get_mut(&id).unwrap().readable = true;
                net.wake(id);
            }
            work(net);
            let sent = take(&mut guest.lock().unwrap().sent);
            for (frame, place) in sent {
                guest.lock().unwrap().room.extend(place);
                let tcp = &frame[IP + 20..];
                if tcp[13] & flag != 0 {
                    let place = |ip: usize, port: usize| SocketAddrV4::new(address(&frame[IP + ip..]), be16(&tcp[port..]));
                    let data = tcp[(tcp[12] >> 4) as usize * 4..].to_vec();
                    return (place(12, 0), place(16, 2), be32(&tcp[4..]), be32(&tcp[8..]), data);
                }
            }
            assert!(Instant::now() < until, "there is no frame with the flag {flag}");
        }
    };
    let answer = |from: SocketAddrV4, to: SocketAddrV4, seq: u32, ack: u32, flags: u8, data: &[u8]| {
        let mut frame = tcp_header(&(to, from), 1460, seq, ack, flags, 65535, &[], data.len());
        frame.extend(data);
        guest.lock().unwrap().frames.push_back(frame);
    };

    let mut client = come(&mut net);
    let (visitor, to, seq, ..) = wait(&mut net, SYN);
    assert_eq!((*visitor.ip(), to), (VISITOR, site), "Linux lets only this address in to the containers");
    let mut messages = [0; 12];
    (&far).read_exact(&mut messages).unwrap();
    assert_eq!(messages[..4], [JOIN, 0, 11, 184], "the connection is received");
    assert_eq!(messages[4..], [VISITED, 0, 11, 184, 172, 18, 0, 5], "a visit counts as use");
    answer(site, visitor, 999, seq + 1, SYN | ACK, &[]);
    let (_, _, seq, ack, data) = wait(&mut net, PSH);
    assert_eq!((ack, data), (1000, request("a").into_bytes()));
    let next = seq + request("a").len() as u32;
    answer(site, visitor, 1000, next, PSH | ACK, b"hello");
    work(&mut net);
    let mut hello = [0; 5];
    client.read_exact(&mut hello).unwrap();
    assert_eq!(&hello, b"hello");

    // The second request goes there too, the third to another name: the container never sees it, the client repeats it.
    client.write_all(request("a").as_bytes()).unwrap();
    let (.., data) = wait(&mut net, PSH);
    assert_eq!(data, request("a").into_bytes());
    client.write_all(request("b").as_bytes()).unwrap();
    let (from, to, ..) = wait(&mut net, RST | PSH);
    assert_eq!((from, to, net.tcp.len()), (visitor, site, 0));
    assert_eq!(client.read(&mut hello).unwrap(), 0, "an ordinary end, not a break");

    // There is nobody on this port in the container.
    let mut client = come(&mut net);
    let (visitor, _, seq, ..) = wait(&mut net, SYN);
    answer(site, visitor, 0, seq + 1, RST | ACK, &[]);
    work(&mut net);
    let mut text = [0; 12];
    client.read_exact(&mut text).unwrap();
    assert_eq!(&text, b"HTTP/1.1 502");

    // For a forgotten connection the container gets a break, and new ones never come from there.
    for flags in [ACK, SYN] {
        answer(site, visitor, 0, 0, flags, &[]);
        wait(&mut net, RST);
        assert!(net.tcp.is_empty());
    }
    // A packet that has lost NAT gets no answer: otherwise it would break a live connection of the container.
    answer(site, SocketAddrV4::new(HOST, here.port()), 0, 0, ACK, &[]);
    work(&mut net);
    assert!(guest.lock().unwrap().sent.is_empty());
}
