//! The network of the virtual machine: our own NAT inside its process, without administrator rights.
//!
//! Linux sends Ethernet frames here, and each of its connections becomes an ordinary Mac socket,
//! so VPN, the firewall and a change of network work as with any Mac program. The frames do not leave
//! shared memory and are not lost on the way, so TCP is simple here: no guessing of speed and no
//! selective acknowledgements. Data moves in chunks of up to 64 KB, nobody cuts them into packets.
//!
//! Data, the event loop and the parsing of frames are here. The rest is in the folder net: calls begins connections,
//! tcp carries them on, udp answers for UDP and ping, frame knows how frames are built, ring keeps what has come, work
//! reads and writes sockets, door lets in clients of container ports, protocol is the talk with the background process.

use std::{
    cell::UnsafeCell,
    collections::{HashMap, VecDeque},
    hash::{DefaultHasher, Hash, Hasher},
    io::{Read, Write},
    mem::{ManuallyDrop, replace, take, zeroed},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream, UdpSocket},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::net::UnixStream,
    },
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError, TryLockError,
        atomic::{AtomicU64, Ordering::Relaxed},
        mpsc::{Receiver, Sender, channel},
    },
    thread,
    time::{Duration, Instant},
};

use krun_devices::BusWriteAction;
#[cfg(not(test))]
use krun_devices::{
    due,
    virtio::net::wire::{START, Wire},
};
use libc::iovec;
#[cfg(not(test))]
use libc::readv;

use crate::{
    dns::{self, Line, Lines, Questions},
    lan::near,
    names, proxy,
    share::arrived,
    socket::{
        INPUT, LENT, NARROW, SILENCE, TIME_WAIT, WIDE, ask, cut, delay, dial, finish, gather, is_v6, number, option, own, prepare, queue,
        resize, sever, socket_error, state, trigger, unsent, unsever, wait, watch, would_block, write,
    },
    talk::Talk,
    text::note,
    threads::spawn,
};
use door::{Door, News};
#[cfg(test)]
use tests::{START, Wire, due, readv};

mod calls;
pub mod door;
mod frame;
mod protocol;
mod ring;
mod tcp;
#[cfg(test)]
pub mod tests;
mod udp;
mod work;

pub use frame::GUEST_MAC;
pub use protocol::*;
use {
    frame::*,
    ring::*,
    tcp::{STUCK, Said},
    udp::dns_server,
    work::*,
};

/// The addresses are also written in guest/initrd/rootfs/geckon-network.
pub const GUEST: Ipv4Addr = Ipv4Addr::new(192, 168, 127, 2);
pub const GATEWAY: Ipv4Addr = Ipv4Addr::new(192, 168, 127, 1);
/// Those who call a container by name come from here: Linux has its own rules for them (see geckon-start).
const VISITOR: Ipv4Addr = Ipv4Addr::new(192, 168, 127, 3);
/// The Mac itself, for containers it is host.docker.internal.
pub const HOST: Ipv4Addr = Ipv4Addr::new(192, 168, 127, 254);

/// What the device can do: no checksums, chunks of up to 64 KB, a frame in several buffers.
pub const FEATURES: u32 = 1 << 0 | 1 << 1 | 1 << 7 | 1 << 11 | 1 << 15;

/// One connection does not pass more than this in one go, so as not to hold up the others.
const TURN: usize = 512 << 10;
const FRAMES: usize = 256;
/// The same for a processor of Linux: this is not its own work, so it takes only what is short.
const SHORT_FRAMES: usize = 16;
const SHORT_FRAME: usize = 16 << 10;
const SHORT_TURN: usize = 64 << 10;

/// Threads for large chunks and for the case of more than SHARE tasks at once.
const CARRIERS: usize = 3;
const SHARE: usize = 4;
/// We wait this long for the next event without falling asleep if they come one after another.
const WATCH: Duration = Duration::from_micros(100);
const RETRY: Duration = Duration::from_millis(200);

/// We keep a port of the Mac this long after the end of a connection: a late piece must not get into a new one with the
/// same ports. Linux waits as long on its own loopback (tcp_tw_reuse_delay), macOS 30 seconds.
const LEAVE: Duration = Duration::from_secs(1);

/// No more such sockets or requests for a port than this: a Mac with 8 GB has 30 thousand descriptors for all programs.
const MANY: usize = 4096;
/// We wait for LET_TCP no longer than this: the background process must be busy. The same for data a reset overtook.
const HOLD: Duration = Duration::from_secs(5);

/// The ports of the Mac that lead into containers, a bit per port.
static OURS: [AtomicU64; 1024] = [const { AtomicU64::new(0) }; 1024];
/// How many connections we keep for network neighbors: each takes memory, and a neighbor may refuse to read on purpose.
/// There can be 16 times more UDP clients: they need almost no memory, and a DNS server sees a new one every time.
const CROWD: usize = if cfg!(test) { 8 } else { 256 };
/// This much data of neighbors lies in the sockets of macOS, and we hold as much: a neighbor may not read on purpose.
const COMMON: usize = 64 << 20;
/// macOS may hold more unread data from neighbors than we allowed it. When there is this much, the excess is reset.
const FLOOD: usize = if cfg!(test) { 5 << 20 } else { COMMON };
/// The share of one connection in each direction: the least there is, what it starts with while there is room, and the
/// most it grows to. The least shares of all CROWD take half of the total.
const LEAST: usize = 64 << 10;
const USUAL: usize = 512 << 10;
const MOST: usize = 2 << 20;
const UDP_IDLE: Duration = Duration::from_secs(120);
/// How long a connection may be silent before we look at its socket ourselves. Then less often, down to every 24 s.
const STILL: Duration = Duration::from_millis(if cfg!(test) { 300 } else { 3000 });
/// How long to wait for the other pieces of a packet. In this time the numbers do not start over.
const PART: Duration = Duration::from_secs(if cfg!(test) { 10 } else { 1 });
/// How often to remind about a port where a client waits for an answer, and when there is nothing to wait for.
const REMIND: Duration = Duration::from_secs(3);
const PATIENCE: Duration = Duration::from_secs(3600);

const ROOM: u64 = 0;
const FRAME: u64 = 1;
const CONTROL: u64 = 2;
const ANSWER: u64 = 3;
const PING: u64 = 4;
const FIRST_ID: u64 = 16;

/// The address in Linux and the address it talks to.
type Flow = (SocketAddrV4, SocketAddrV4);

/// Call before creating the virtual machine.
pub fn install() {
    let _ = START.set(|wire| {
        // SAFETY: the service has put this descriptor here (launch in daemon.rs), and we take
        // it once: libkrun cannot reset the network card and turn it on again (Net::reset).
        let shared = launch(wire, unsafe { UnixStream::from_raw_fd(CONTROL_FD) });
        [Arc::new(Room { events: shared.events }), Arc::new(Frames(shared))]
    });
}

fn launch(wire: Wire, control: UnixStream) -> Arc<Shared> {
    let net = Net::new(wire, Some(control));
    let shared = Arc::new(Shared { events: net.events, net: Mutex::new(net), carriers: Condvar::new() });
    for _ in 0..CARRIERS {
        let shared = shared.clone();
        thread::Builder::new().name("net carry".into()).spawn(move || shared.carry()).expect("net carry");
    }
    let own = shared.clone();
    thread::Builder::new().name("net".into()).spawn(move || own.run()).expect("net");
    shared
}

/// Linux has added room for frames.
struct Room {
    events: RawFd,
}

impl BusWriteAction for Room {
    fn execute(&self) {
        trigger(self.events, ROOM);
    }
}

/// Linux has sent frames. Short ones are handled by the very processor of Linux that brought them: waking the
/// thread net would take longer than all the work.
struct Frames(Arc<Shared>);

impl BusWriteAction for Frames {
    fn execute(&self) {
        if !self.0.hurry() {
            trigger(self.0.events, FRAME);
        }
        due::tell(); // the client has the answer already
    }
}

/// The network and its threads. They read and write sockets with the lock released, so they work at the same time.
struct Shared {
    net: Mutex<Net>,
    events: RawFd,
    /// Wait for large work.
    carriers: Condvar,
}

impl Shared {
    /// The thread net: waits for socket events and for what the processors of Linux did not get done.
    fn run(&self) {
        // SAFETY: kevent64_s has only numbers, zeros are fine for them.
        let mut list: [libc::kevent64_s; 16] = unsafe { zeroed() };
        let mut timeout = Some(Duration::ZERO);
        let mut watch = Duration::ZERO;
        loop {
            #[cfg(not(test))]
            krun_devices::group::join();
            // A sleeping thread takes a while to wake up, so first we wait a little like this, unless all is quiet.
            let begin = Instant::now();
            let mut count = 0;
            while watch > Duration::ZERO && count == 0 && begin.elapsed() < timeout.unwrap_or(watch).min(watch) {
                count = wait(self.events, &mut list, Some(Duration::ZERO));
            }
            if count == 0 {
                count = wait(self.events, &mut list, timeout);
            }
            let spent = begin.elapsed();
            if spent > WATCH {
                watch = Duration::ZERO;
            } else if spent > watch {
                watch = (watch * 2).clamp(WATCH / 8, WATCH);
            }
            let mut net = lock(&self.net);
            net.turn(&list[..count]);
            timeout = self.settle(net, 0).rest();
            due::tell();
        }
    }

    /// The thread carry: busy with large chunks so that the other connections do not wait for them.
    fn carry(&self) {
        let mut net = lock(&self.net);
        loop {
            #[cfg(not(test))]
            krun_devices::group::join();
            let work = net.heavy.pop_front();
            if !net.finish() {
                trigger(self.events, FRAME);
            }
            if let Some(mut work) = work {
                drop(net);
                match &work {
                    Work::Fill { pieces, .. } => self.fill(pieces),
                    _ => work.run(true),
                }
                net = lock(&self.net);
                net.done(work);
                net = self.settle(net, 1);
            } else {
                net = self.carriers.wait(net).unwrap_or_else(PoisonError::into_inner);
            }
        }
    }

    /// Copies frames into the memory of Linux and gives each away at once: while the next one is copied, Linux works on this one.
    fn fill(&self, pieces: &[Piece]) {
        for piece in pieces {
            let buffers = piece.copy();
            lock(&self.net).wire.send(&buffers);
        }
    }

    /// What a processor of Linux can do. Returns false if the thread net is needed.
    fn hurry(&self) -> bool {
        let Some(mut net) = try_lock(&self.net) else { return false };
        if net.frames {
            return true; // the thread net is already on its way here
        }
        net.hurry();
        self.settle(net, 0).finish()
    }

    /// Works with sockets while there is something to do. Large work, except `own` tasks, goes to the threads carry.
    fn settle<'a>(&'a self, mut net: MutexGuard<'a, Net>, own: usize) -> MutexGuard<'a, Net> {
        while !net.work.is_empty() {
            let mut work = take(&mut net.work);
            net.heavy.extend(work.extract_if(.., |work| work.heavy()));
            // There are many connections: let the other threads help.
            if own == 0 && work.len() > SHARE {
                net.heavy.extend(work.drain(SHARE..));
            }
            for _ in own..net.heavy.len() {
                self.carriers.notify_one();
            }
            net.wire.signal();
            drop(net);
            work.iter_mut().for_each(|work| work.run(false));
            net = lock(&self.net);
            work.into_iter().for_each(|work| net.done(work));
        }
        net
    }
}

/// The network is busy only briefly, and falling asleep is expensive, so first we wait a little like this.
fn try_lock(net: &Mutex<Net>) -> Option<MutexGuard<'_, Net>> {
    for _ in 0..200 {
        match net.try_lock() {
            Ok(net) => return Some(net),
            Err(TryLockError::Poisoned(error)) => return Some(error.into_inner()),
            Err(TryLockError::WouldBlock) => std::hint::spin_loop(),
        }
    }
    None
}

fn lock(net: &Mutex<Net>) -> MutexGuard<'_, Net> {
    try_lock(net).unwrap_or_else(|| net.lock().unwrap_or_else(PoisonError::into_inner))
}

#[derive(PartialEq, Debug)]
enum Stage {
    /// The Mac socket is still connecting.
    Connecting,
    /// Sent SYN or SYN-ACK, waiting for the answer of Linux.
    Greeting,
    Open,
}

/// A request of Linux to open a connection.
struct Syn {
    flow: Flow,
    seq: u32,
    header: Vec<u8>,
    window: usize,
    since: Instant,
    /// How long it may take until a repeat.
    silent: Duration,
}

/// One connection. The "socket" is on the Mac: behind it is a program there, a network neighbor or an internet server.
struct Tcp {
    socket: Arc<OwnedFd>,
    flow: Flow,
    /// The connection came from the Mac.
    published: bool,
    /// Or even from a network neighbor: at which address.
    peer: Option<IpAddr>,
    /// It came by name: we watch that it goes on calling the same one.
    talk: Option<Box<Talk>>,
    stage: Stage,
    /// SYN or SYN-ACK is sent, it is too early to repeat it.
    greeted: bool,
    /// From the greeting of Linux: how much data it takes in one packet and by how many bits it shifts its window.
    mss: usize,
    scale: u8,
    /// Already in the queue for processing.
    queued: bool,

    // From Linux to the Mac. What has come lies in batch and backlog until the socket takes it.
    /// The number of its SYN: tells a repeated SYN from a new connection on the same port, and old frames from its own.
    start: u32,
    /// The number of the byte we expect next.
    expected: u32,
    /// Chunks that overtook the previous ones: in Linux they go through different processors.
    later: Vec<Later>,
    batch: Batch,
    /// What was copied for a receiver that does not keep up.
    backlog: VecDeque<u8>,
    /// This much is being given to the socket now.
    writing: usize,
    /// The socket has no room.
    blocked: bool,
    /// Linux waits for an acknowledgement or a new window.
    ack: bool,
    /// Up to this byte the window is already promised, it cannot be taken back.
    edge: u32,

    // From the Mac to Linux. What was read lies in buffer until Linux acknowledges it.
    /// There may be something to read in the socket.
    readable: bool,
    /// The socket is being read into buffer now.
    reading: bool,
    /// Somebody copies from buffer into the memory of Linux now.
    filling: bool,
    buffer: Ring,
    /// The number of the first byte in buffer.
    first: u32,
    /// How many bytes of buffer are sent. A repeat starts from zero.
    sent: usize,
    /// The most that was ever sent: Linux cannot acknowledge more.
    highest: usize,
    /// The same without the byte of the probe: that one goes past the end of the window.
    farthest: usize,
    /// This much of `sent` is counted in Net::flying.
    counted: usize,
    /// How many bytes from first on Linux is ready to take.
    window: usize,
    /// The window is closed, and it is time to send a probe byte.
    probe: bool,
    /// How many identical acknowledgements came in a row. After the third one we send the data again.
    repeats: u32,
    /// How many times we repeated without an answer, and since when we have been waiting for one.
    tries: u32,
    since: Instant,

    // Large buffers.
    /// Linux has sent a lot at once lately, and whether it did so after the last look_back.
    bulk: bool,
    recent: bool,
    /// The program on the Mac has recently sent a lot at once.
    fed: bool,
    /// How much of the common LENT the socket has taken.
    lent: usize,

    // Closing. Each side finishes on its own, the other may still be sending.
    /// Linux has finished, and we have everything it sent.
    guest_done: bool,
    /// The socket has been told about it.
    shut: bool,
    /// The one behind the socket has finished, but not everything is read yet.
    ending: bool,
    /// And everything is read.
    socket_done: bool,
    /// A program on the Mac has dropped the connection. Linux still gets what was read before, and the reset follows. Here are the number of
    /// the first unconfirmed byte and since when it has been the same.
    broken: Option<(u32, Instant)>,
    /// The end of the stream is sent to Linux. A repeat sends it again too.
    fin_sent: bool,
    /// The end of the stream has been sent once. It takes a number too, and sending it again does not change that.
    ended: bool,
    /// Linux has acknowledged the end of the stream.
    fin_received: bool,
    /// Linux has broken the connection, what is left is to send the data to the socket.
    aborted: bool,
    /// How many bytes the program has not taken yet after a reset. `since` tells for how long there have been so many.
    left: i32,
    /// A reset overtook the last data: at which byte Linux reset the connection, if known, and when we learned of it.
    cut: Option<(Option<u32>, Instant)>,

    // Sleep: is the project that the connection came to still needed.
    /// When a client from the Mac asked for something, if the program in the container is still silent.
    asked: Option<Instant>,
    /// The client from the Mac has switched to WebSocket. None: it has not sent anything yet.
    web: Option<bool>,
    /// The last WebSocket messages from Linux and from the Mac.
    said: [Said; 2],

    // A neighbor in the network: all neighbors share the same memory.
    /// How much of its data we hold in each direction.
    share: Option<usize>,
    /// How many bytes had gone through the socket by the last look_back, how many times in a row the share was tight.
    passed: u32,
    tight: u8,
    /// In how many milliseconds the neighbor answered while no data was on the way.
    delay: usize,

    // Whether the connection or the news about it has been lost.
    /// When Linux last asked if the connection is alive.
    vouched: Option<Instant>,
    /// How many bytes had gone through the socket at the last look_back, when to look at it, and how many looks before.
    seen: u32,
    look: Instant,
    looks: u32,
    /// The socket is ready, but there has been no word of it yet.
    unsaid: bool,
}

struct Udp {
    socket: UdpSocket,
    port: u16,
    /// Who the container talks to and when it last did.
    asked: HashMap<Ipv4Addr, Instant>,
}

/// A client of an open UDP port. Linux sees it as a port of the gateway.
struct Client {
    port: u16,
    address: SocketAddr,
    used: Instant,
}

/// Data of one connection that still lies in the memory of Linux.
#[derive(Default)]
struct Batch {
    parts: Vec<iovec>,
    length: usize,
    /// Frames that cannot be returned to Linux until the data has been handed over.
    frames: Vec<u16>,
    /// Some of the data may lie here and not in the memory of Linux.
    copies: Vec<Vec<u8>>,
}

struct Later {
    seq: u32,
    data: Vec<u8>,
    fin: bool,
}

struct Fragments {
    data: Vec<u8>,
    since: Instant,
}

/// The connections where look_back has found something to do.
#[derive(Default)]
struct Found {
    /// To repeat or to check once more.
    late: Vec<u64>,
    /// Linux has not answered any of the repeats.
    dead: Vec<u64>,
    /// Linux has reset the connection, and its last data never arrived.
    lost: Vec<u64>,
    /// The share is too small for the neighbor.
    grow: Vec<u64>,
    /// There is more unread data from a neighbor than its share. And how much of it there is from all neighbors.
    over: Vec<u64>,
    unread: usize,
    /// The socket is ready for something, but macOS has not said so.
    unsaid: Vec<(u64, i16)>,
    /// We have to look again after RETRY, and if not, then at this time.
    busy: bool,
    look: Option<Instant>,
}

/// The port in Linux that asked, the answer of DNS, and if a line has stayed open, the question and the line itself.
type Answer = (u16, Vec<u8>, Option<(Vec<u8>, Line)>);

struct Net {
    wire: Wire,
    events: RawFd,
    control: Option<UnixStream>,
    last_id: u64,
    last_port: u16,
    flows: HashMap<Flow, u64>,
    tcp: HashMap<u64, Tcp>,
    /// Connections that have something to do.
    queue: VecDeque<u64>,
    /// Linux has no room for frames.
    full: bool,
    /// Frames that wait because of that.
    late: VecDeque<Vec<u8>>,
    /// There are frames left in the queue of Linux.
    frames: bool,
    /// When to look for what is lost and what is over.
    check: Option<Instant>,
    /// Until when the thread net may sleep.
    asleep: Option<Instant>,

    /// Where this Mac port leads in Linux and whether to let in neighbors from the network. Door has the sockets.
    listeners: HashMap<u64, (SocketAddrV4, bool)>,
    door: Door,
    /// Some of those it has let in are not introduced to Linux yet (see welcome).
    newcomers: bool,
    /// Ports of sleeping projects, with those who wait for them to wake and since when.
    held: HashMap<u16, Vec<(SocketAddrV4, OwnedFd, Instant)>>,
    /// Connections of containers for which the Mac has no port or memory yet.
    short: VecDeque<Syn>,
    /// Sockets of finished connections and since when we have been keeping their ports.
    leaving: VecDeque<(Arc<OwnedFd>, Instant)>,
    udp: HashMap<u64, Udp>,
    udp_ports: HashMap<u16, u64>,
    /// The same for UDP, by port number.
    published: HashMap<u16, (u64, SocketAddrV4, UdpSocket)>,
    clients: HashMap<u16, Client>,
    fragments: HashMap<(Ipv4Addr, u16, u8), Fragments>,
    /// The number of the last packet that Linux may cut into pieces.
    number: u16,
    ping: Option<UdpSocket>,
    pings: HashMap<(u16, Ipv4Addr), Instant>,

    questions: Arc<Questions>,
    answers: (Sender<Answer>, Receiver<Answer>),
    lines: Lines,
    dns: Option<SocketAddr>,
    /// When we reported the port and whether it has carried data since.
    touched: HashMap<SocketAddrV4, (Instant, bool)>,
    /// When we last reminded about those who wait for an answer.
    reminded: Instant,
    /// When we last looked whether the shares are tight for the neighbors.
    measured: Instant,
    parts: Vec<iovec>,
    places: Vec<(u16, iovec)>,
    /// Datagrams are read into this: clearing 64 KB every time takes noticeably longer.
    datagram: Vec<u8>,
    /// The connection whose data lies in the frame that was just handled.
    holder: Option<u64>,
    /// How many connections send large chunks and how much data in all is on the way to Linux. The shorter
    /// their queue, the less short requests wait.
    bulk: usize,
    flying: usize,
    lent: usize,
    /// How often news of a socket did not come, and how often Linux went silent in an open connection.
    unsaid: usize,
    mute: usize,
    /// What to do with sockets once we release the lock.
    work: Vec<Work>,
    /// The same for the threads carry.
    heavy: VecDeque<Work>,
}

// The pointers lead into the memory of Linux, which stays in place while the process lives.
// SAFETY: the pointers are not tied to any thread, and the whole Net is under a lock in Shared.
unsafe impl Send for Net {}

impl Net {
    fn new(wire: Wire, control: Option<UnixStream>) -> Self {
        // SAFETY: the descriptor has just been opened, and one UdpSocket owns it.
        let ping = unsafe {
            let fd = libc::socket(libc::AF_INET, libc::SOCK_DGRAM, libc::IPPROTO_ICMP);
            (fd >= 0).then(|| UdpSocket::from_raw_fd(fd))
        };
        let events = queue();
        let net = Net {
            wire,
            events,
            control,
            last_id: FIRST_ID,
            last_port: 0,
            flows: HashMap::new(),
            tcp: HashMap::new(),
            queue: VecDeque::new(),
            full: false,
            late: VecDeque::new(),
            frames: true,
            check: None,
            asleep: None,
            listeners: HashMap::new(),
            door: Door::new(events),
            newcomers: false,
            held: HashMap::new(),
            short: VecDeque::new(),
            leaving: VecDeque::new(),
            udp: HashMap::new(),
            udp_ports: HashMap::new(),
            published: HashMap::new(),
            clients: HashMap::new(),
            fragments: HashMap::new(),
            number: 0,
            ping,
            pings: HashMap::new(),
            questions: Arc::default(),
            answers: channel(),
            lines: Lines::default(),
            dns: dns_server().ok(),
            touched: HashMap::new(),
            reminded: Instant::now(),
            measured: Instant::now(),
            parts: Vec::new(),
            places: Vec::new(),
            datagram: Vec::new(),
            holder: None,
            bulk: 0,
            flying: 0,
            lent: 0,
            unsaid: 0,
            mute: 0,
            work: Vec::new(),
            heavy: VecDeque::new(),
        };
        for event in [ROOM, FRAME, ANSWER] {
            watch(net.events, event as RawFd, libc::EVFILT_USER, libc::EV_CLEAR, event);
        }
        if let Some(control) = &net.control {
            watch(net.events, control.as_raw_fd(), libc::EVFILT_READ, 0, CONTROL);
        }
        if let Some(ping) = &net.ping {
            let _ = ping.set_nonblocking(true);
            // Usually 43 answers and a ping of up to 8 KB fit, and answers to all pings of this Mac come here.
            option(ping.as_raw_fd(), libc::SOL_SOCKET, libc::SO_SNDBUF, &(256i32 << 10));
            option(ping.as_raw_fd(), libc::SOL_SOCKET, libc::SO_RCVBUF, &(1i32 << 20));
            watch(net.events, ping.as_raw_fd(), libc::EVFILT_READ, 0, PING);
        }
        net
    }

    /// Does everything that can be done now.
    fn turn(&mut self, list: &[libc::kevent64_s]) {
        for event in list {
            match event.udata {
                ROOM => self.full = false,
                FRAME => self.frames = true,
                CONTROL => self.command(),
                ANSWER => {
                    while let Ok((port, answer, line)) = self.answers.1.try_recv() {
                        self.send_udp(SocketAddrV4::new(GATEWAY, 53), SocketAddrV4::new(GUEST, port), &answer);
                        if let Some((query, line)) = line {
                            self.lines.keep(&query, line);
                            self.check_by(Instant::now() + Duration::from_secs(10));
                        }
                    }
                }
                PING => self.pong(),
                id => self.ready(id, event),
            }
        }
        self.newcomers = self.welcome();
        if self.frames {
            self.frames = self.receive(FRAMES, usize::MAX);
        }
        if self.check.is_some_and(|at| at <= Instant::now()) {
            self.look_back();
        }
        self.emit_late();
        for _ in 0..self.queue.len() {
            if self.full {
                break;
            }
            let Some(id) = self.queue.pop_front() else { break };
            self.serve(id, TURN);
        }
    }

    /// The thread net has done everything. Returns how long it should wait for events.
    fn rest(&mut self) -> Option<Duration> {
        self.wire.signal();
        self.asleep = self.check;
        if self.unfinished() {
            return Some(Duration::ZERO);
        }
        self.check.map(|at| at.saturating_duration_since(Instant::now()))
    }

    fn unfinished(&self) -> bool {
        self.frames || self.newcomers || !self.full && !(self.queue.is_empty() && self.late.is_empty())
    }

    /// The same as turn, for a processor of Linux: only what is short.
    fn hurry(&mut self) {
        self.frames = self.receive(SHORT_FRAMES, SHORT_FRAME);
        self.emit_late();
        for _ in 0..self.queue.len() {
            if self.full {
                break;
            }
            let Some(id) = self.queue.pop_front() else { break };
            if self.tcp.get(&id).is_some_and(Tcp::heavy) {
                self.queue.push_back(id);
            } else {
                self.serve(id, SHORT_TURN);
            }
        }
    }

    /// The other threads have done everything. Returns false if the thread net is needed.
    fn finish(&mut self) -> bool {
        self.wire.signal();
        let sooner = self.check.is_some_and(|check| self.asleep.is_none_or(|asleep| check < asleep));
        !self.unfinished() && !sooner
    }

    /// Handles frames from Linux of up to `longest`. Returns true if there are more.
    fn receive(&mut self, most: usize, longest: usize) -> bool {
        let mut parts = take(&mut self.parts);
        let mut more = true;
        for _ in 0..most {
            if let Some(head) = self.wire.receive(&mut parts) {
                crate::share::settle_debts();
                if parts.iter().map(|part| part.iov_len).sum::<usize>() > longest {
                    self.wire.leave();
                    break;
                }
                self.frame(&parts);
                match self.holder.take().and_then(|id| self.tcp.get_mut(&id)) {
                    Some(tcp) => tcp.batch.frames.push(head),
                    None => self.wire.release(head),
                }
            } else if !self.wire.listen() {
                more = false;
                break;
            }
        }
        self.parts = parts;
        more
    }

    /// A socket has been read or written.
    fn done(&mut self, work: Work) {
        let carried = work.heavy();
        let (id, bulk) = match work {
            Work::Fill { id, .. } => {
                let Some(tcp) = self.tcp.get_mut(&id) else { return };
                tcp.filling = false;
                (id, true)
            }
            Work::Read { id, space, size, .. } => {
                let Some(tcp) = self.tcp.get_mut(&id) else { return };
                tcp.reading = false;
                match size {
                    Err(()) if tcp.stage == Stage::Open && !tcp.aborted && tcp.buffer.len > 0 => {
                        tcp.broken = Some((tcp.first, Instant::now()));
                    }
                    Err(()) => return self.reset(id),
                    Ok(None) => {}
                    Ok(Some(0)) => tcp.socket_done = true,
                    Ok(Some(size)) => {
                        if size > SHORT_TURN {
                            tcp.fed = true;
                            self.lent += tcp.widen(LENT - self.lent);
                        }
                        tcp.buffer.len += size;
                        if !tcp.same_name(size) {
                            return self.dismiss(id);
                        }
                        // The event reports the end of the stream only once, so we read until we reach it.
                        tcp.readable |= size == space[0].iov_len + space[1].iov_len || tcp.ending;
                        if tcp.asks(size) {
                            let to = tcp.flow.0;
                            if tcp.peer.is_none() {
                                due::asks(id, port_id(to));
                            }
                            self.touch(to);
                        }
                    }
                }
                (id, true)
            }
            Work::Write { id, socket, backlog, batch, broken, .. } => {
                for frame in batch.frames {
                    self.wire.release(frame);
                }
                let Some(tcp) = self.tcp.get_mut(&id) else { return };
                if broken {
                    return self.reset(id);
                }
                tcp.writing = 0;
                if !backlog.is_empty() {
                    (tcp.backlog, tcp.blocked) = (backlog, true);
                    watch(self.events, socket.as_raw_fd(), libc::EVFILT_WRITE, libc::EV_ONESHOT, id);
                }
                (id, false)
            }
        };
        let Some(tcp) = self.tcp.get(&id) else { return };
        let queued = tcp.queued;
        // The thread that read a large piece also copies it into Linux memory: one connection reads and copies in
        // turns anyway, and waking the thread net added 10 us to every 550 KB. A Linux CPU reads nothing large itself.
        if self.full || bulk && tcp.heavy() && !carried {
            self.wake(id);
        } else if !queued {
            self.serve(id, if bulk { TURN } else { SHORT_TURN });
        }
    }

    fn frame(&mut self, parts: &[iovec]) {
        let mut head = [0; IP + 60 + 60];
        let size = gather(parts, &mut head);
        if size < IP + 20 {
            return;
        }
        match be16(&head[VNET + 12..]) {
            0x0806 => return self.arp(&head[IP..]),
            0x0800 => {}
            _ => return,
        }
        let ip = &head[IP..];
        let options = (ip[0] & 15) as usize * 4;
        let all: usize = parts.iter().map(|part| part.iov_len).sum();
        let end = (be16(&ip[2..]) as usize).min(all - IP);
        let (from, to) = (address(&ip[12..]), address(&ip[16..]));
        let protocol = ip[9];
        // Linux answers from an address not its own only to those who came by name. The rest have
        // lost NAT, and we must not answer: a live connection of the container would get the reset.
        let own = from == GUEST || from == Ipv4Addr::LOCALHOST || protocol == 6 && to == VISITOR;
        // After the IP header there can be fewer than 8 bytes: the last piece of a
        // datagram cut into parts. Anything else that is too short is dropped below.
        if options < 20 || end < options || !own || size < IP + options {
            return;
        }
        let (start, length) = (IP + options, end - options);
        if protocol == 6 {
            let header = (ip.get(options + 12).copied().unwrap_or(0) >> 4) as usize * 4;
            if header >= 20 && header <= length && size >= start + header {
                let mut body = Vec::with_capacity(parts.len());
                cut(parts, start + header, length - header, &mut body);
                self.segment(from, to, &head[start..start + header], &body, length - header);
            }
            return;
        }
        // The rest is short, copying it is simpler.
        let mut body = Vec::with_capacity(parts.len());
        cut(parts, start, length, &mut body);
        let mut data = vec![0; length];
        gather(&body, &mut data);
        let fragment = be16(&ip[6..]);
        if fragment & 0x3fff != 0 {
            match self.assemble((to, be16(&ip[4..]), protocol), fragment, &data) {
                Some(whole) if intact(from, to, protocol, &whole) => data = whole,
                _ => return,
            }
        }
        match protocol {
            17 if data.len() >= 8 => self.datagram(to, be16(&data), be16(&data[2..]), &data[8..]),
            1 => self.echo(to, &mut data),
            _ => {}
        }
    }

    /// Joins the pieces of a packet. Linux sends them in a row, so a piece out of place means that another is lost, and
    /// the rest is useless. Packet numbers repeat, so leftover pieces could be joined with the end of another packet.
    fn assemble(&mut self, key: (Ipv4Addr, u16, u8), fragment: u16, data: &[u8]) -> Option<Vec<u8>> {
        let start = (fragment & 0x1fff) as usize * 8;
        if start == 0 {
            if self.fragments.len() >= 64 {
                self.fragments.retain(|_, f| f.since.elapsed() < PART);
            }
            self.fragments.insert(key, Fragments { data: Vec::new(), since: Instant::now() });
        }
        let whole = self.fragments.get_mut(&key)?;
        if whole.data.len() != start || start + data.len() > 65535 || whole.since.elapsed() > PART {
            self.fragments.remove(&key);
            return None;
        }
        whole.data.extend_from_slice(data);
        if fragment & 0x2000 != 0 {
            return None;
        }
        self.fragments.remove(&key).map(|whole| whole.data)
    }

    /// For Linux all addresses except its own are here.
    fn arp(&mut self, packet: &[u8]) {
        let asked = address(&packet[24..]);
        if be16(&packet[6..]) != 1 || asked == GUEST {
            return;
        }
        let mut reply = ethernet(0x0806);
        reply.extend([0, 1, 8, 0, 6, 4, 0, 2]);
        reply.extend(OWN_MAC);
        reply.extend(asked.octets());
        reply.extend(&packet[8..18]);
        self.emit(&reply, [&[], &[]]);
    }

    /// For frames that nobody will repeat. If Linux has no room, they wait.
    fn emit(&mut self, head: &[u8], body: [&[u8]; 2]) {
        let wait = !self.late.is_empty() || !emit(&mut self.wire, &mut self.places, head, body);
        // Datagrams may get lost, but without a reset the container would wait forever, and without a DNS
        // answer for seconds. We can't save them up forever: Linux is sometimes stopped for a long time.
        let most = match (head[IP + 9], head.get(IP + 20..IP + 22)) {
            (6, _) => 64 << 10,
            (17, Some([0, 53])) => 16 * FRAMES,
            _ => FRAMES,
        };
        if wait && self.late.len() < most {
            self.late.push_back([head, body[0], body[1]].concat());
        }
    }

    /// Sends them when there is room.
    fn emit_late(&mut self) {
        while !self.full
            && let Some(frame) = self.late.pop_front()
        {
            if !emit(&mut self.wire, &mut self.places, &frame, [&[], &[]]) {
                self.late.push_front(frame);
                self.full = true;
            }
        }
    }

    /// Schedules look_back, no later than this.
    fn check_by(&mut self, at: Instant) {
        self.check = Some(self.check.map_or(at, |old| old.min(at)));
    }

    /// Repeats what Linux has not acknowledged, and removes what is over.
    fn look_back(&mut self) {
        let now = Instant::now();
        let mut found = self.look_over(now);
        found.grow.into_iter().for_each(|id| self.allot(id));
        if found.unread > FLOOD {
            found.dead.append(&mut found.over);
        }
        found.lost.into_iter().for_each(|id| self.cut_off(id, true));
        found.dead.into_iter().for_each(|id| self.reset(id));
        found.late.into_iter().for_each(|id| self.wake(id));
        found.unsaid.into_iter().for_each(|(id, ready)| self.remind(id, ready));

        self.forget_idle(now);
        let remind = self.touch_again(now);
        let stuck = self.held.iter().filter(|(_, waiting)| waiting.first().is_some_and(|(.., since)| now - *since > HOLD));
        stuck.map(|(&port, _)| port).collect::<Vec<_>>().into_iter().for_each(|port| self.let_in(port));
        let busy = found.busy || !self.touched.is_empty() || self.held.values().any(|waiting| !waiting.is_empty());
        let idle = self.udp.is_empty() && self.clients.is_empty() && self.pings.is_empty() && self.lines.is_empty();
        let rare = remind.or((!idle).then(|| now + Duration::from_secs(10)));
        self.check = if busy { Some(now + RETRY) } else { [rare, found.look].into_iter().flatten().min() };
        self.release_ports(now);
        self.redial();
    }

    /// Goes over the connections. Repeats and resets come later: the list must not change during the walk.
    fn look_over(&mut self, now: Instant) -> Found {
        let mut found = Found::default();
        let elapsed = now - self.measured;
        let measure = elapsed >= RETRY; // look_back is also called more often for other reasons
        if measure {
            self.measured = now;
        }
        for (&id, tcp) in &mut self.tcp {
            if let Some(share) = tcp.share.filter(|_| measure) {
                if tcp.cramped(share, elapsed) {
                    found.grow.push(id);
                }
                // macOS goes over the share until the neighbor is let in, later only a little: it rounds the window up.
                let size = number(&tcp.socket, libc::SO_NREAD) as usize;
                found.unread += size;
                if size > share + USUAL + LEAST {
                    found.over.push(id);
                }
            }
            let ready = tcp.unsaid(now);
            if ready != 0 {
                found.unsaid.push((id, ready));
            }
            found.look = Some(found.look.map_or(tcp.look, |at| at.min(tcp.look)));
            if tcp.aborted {
                found.busy = true;
                found.late.push(id);
                continue;
            }
            if let Some((_, at)) = tcp.cut {
                found.busy = true;
                // No handshake: most likely the program closed the socket while it waited.
                let most = if tcp.stage == Stage::Greeting { LEAVE } else { HOLD };
                if now - at > most {
                    found.lost.push(id);
                }
            }
            if let Some((first, at)) = &mut tcp.broken {
                if *first != tcp.first {
                    (*first, *at) = (tcp.first, now);
                } else if now - *at > STUCK {
                    found.dead.push(id); // the container takes nothing, but it has to know about the reset
                    continue;
                }
            }
            let waiting = match tcp.stage {
                Stage::Connecting => false,
                Stage::Greeting => true,
                Stage::Open => tcp.buffer.len > 0 || tcp.fin_sent && !tcp.fin_received,
            };
            if tcp.bulk && !take(&mut tcp.recent) {
                tcp.bulk = false;
                self.bulk -= 1;
            }
            if take(&mut tcp.fed) || tcp.bulk {
                self.lent += tcp.widen(LENT - self.lent); // there may not have been enough before
            } else if tcp.lent > 0 && unsent(&tcp.socket) <= NARROW as i32 {
                resize(&tcp.socket, NARROW, INPUT);
                self.lent -= take(&mut tcp.lent);
            }
            found.busy |= waiting || tcp.bulk || tcp.lent > 0;
            if !waiting {
                if !tcp.reading {
                    tcp.buffer = Ring::default(); // an idle connection needs no memory
                }
            } else if now - tcp.since > RETRY * (1 << tcp.tries.min(6)) {
                let list = if tcp.retry(now, &mut self.mute) { &mut found.late } else { &mut found.dead };
                list.push(id);
            }
        }
        found
    }

    /// Forgets those that spoke over UDP or waited for a ping answer and have been silent for a long time.
    fn forget_idle(&mut self, now: Instant) {
        self.udp.retain(|_, udp| {
            udp.asked.retain(|_, used| now - *used < UDP_IDLE);
            if udp.asked.is_empty() {
                self.udp_ports.remove(&udp.port);
            }
            !udp.asked.is_empty()
        });
        self.clients.retain(|_, client| now - client.used < UDP_IDLE);
        self.pings.retain(|_, since| now - *since < Duration::from_secs(10));
        self.lines.hang_up(now);
    }

    /// Tells the background process about the ports that are in use right now.
    /// Returns when to remind it of the ports where a client waits for an answer.
    fn touch_again(&mut self, now: Instant) -> Option<Instant> {
        // We report frequent use only from time to time, but do not lose the last one.
        let old = self.touched.extract_if(|_, (since, _)| now - *since >= RETRY);
        let again: Vec<SocketAddrV4> = old.filter(|(_, (_, again))| *again).map(|(to, _)| to).collect();
        again.into_iter().for_each(|to| self.touch(to));
        // The client waits for an answer: the project is needed although there is no data on the port.
        let asked = |tcp: &&Tcp| tcp.asked.is_some_and(|at| now - at < PATIENCE);
        let asked: Vec<SocketAddrV4> = self.tcp.values().filter(asked).map(|tcp| tcp.flow.0).collect();
        let remind = (!asked.is_empty()).then(|| self.reminded + REMIND);
        if remind.is_some_and(|at| at <= now) {
            self.reminded = now;
            asked.into_iter().for_each(|to| self.touch(to));
        }
        remind
    }

    /// Closes the sockets of finished connections whose ports we have kept long enough (see LEAVE).
    fn release_ports(&mut self, now: Instant) {
        while let Some(&(_, since)) = self.leaving.front() {
            if now - since < LEAVE {
                self.check_by(since + LEAVE);
                break;
            }
            self.leaving.pop_front().iter().for_each(|(socket, _)| sever(socket));
        }
    }

    /// macOS says only once that a socket is ready. If that word is lost,
    /// the connection would stall forever, so we ask macOS to say it again.
    fn remind(&mut self, id: u64, ready: i16) {
        let Some(tcp) = self.tcp.get(&id) else { return };
        self.unsaid += 1;
        if self.unsaid <= 20 {
            let what = if ready & libc::POLLOUT != 0 { "writing" } else { "reading" };
            note(&format!("the connection {:?} was ready for {}, but macOS never said so; asking again", tcp.flow, what));
        }
        let socket = tcp.socket.as_raw_fd();
        if ready & libc::POLLIN != 0 {
            watch(self.events, socket, libc::EVFILT_READ, libc::EV_CLEAR, id);
        }
        if ready & libc::POLLOUT != 0 {
            watch(self.events, socket, libc::EVFILT_WRITE, libc::EV_ONESHOT, id);
        }
    }

    /// Linux tells the pieces of a packet by its number: with the same number for all, it would join different packets.
    fn next_number(&mut self) -> u16 {
        self.number = self.number.wrapping_add(1);
        self.number
    }
}

/// Makes look_back run no later than RETRY from now. While there are UDP ports or a client is waiting for an answer,
/// it is due in seconds: a repeat of a lost frame and the news of a new request would wait just as long.
fn soon(check: &mut Option<Instant>) {
    let at = Instant::now() + RETRY;
    *check = Some(check.map_or(at, |old| old.min(at)));
}

pub fn mark(port: u16, open: bool) {
    let (word, bit) = (&OURS[usize::from(port) / 64], 1 << (port % 64));
    if open {
        word.fetch_or(bit, Relaxed)
    } else {
        word.fetch_and(!bit, Relaxed)
    };
}

/// Whether this port of the Mac leads into a container.
pub fn ours(port: u16) -> bool {
    OURS[usize::from(port) / 64].load(Relaxed) >> (port % 64) & 1 == 1
}

/// The share of a new neighbor, or a new share for one whose old one is small. It cannot be taken back: what lies in
/// the socket stays there. So everyone takes only a part of what is left, and there is a least share for all.
fn share(old: Option<usize>, all: impl Iterator<Item = usize>) -> usize {
    let left = COMMON / 4 - all.map(|share| share - LEAST).sum::<usize>();
    match old {
        None => LEAST + (left / 16).min(USUAL - LEAST),
        Some(old) => old + (left / 4).min(old).min(MOST - old),
    }
}

/// The port of a container as one number: each has its own account of time on the fast cores.
fn port_id(to: SocketAddrV4) -> u64 {
    u64::from(u32::from(*to.ip())) << 16 | u64::from(to.port())
}
