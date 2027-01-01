//! Sockets of macOS and its event queue: what the standard library does not have.

use std::{
    mem::{size_of, zeroed},
    net::{IpAddr, SocketAddr},
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    ptr::null_mut,
    sync::atomic::{AtomicBool, Ordering::Relaxed},
    thread,
    time::Duration,
};

use libc::iovec;
#[cfg(not(test))]
use libc::{connect, getsockopt, writev};

#[cfg(test)]
use crate::net::tests::{connect, getsockopt, writev};

/// macOS hands this much data to TCP at a time (sosendmaxchain in XNU).
pub const CHAIN: usize = 64 << 10;
/// The socket buffer for a large stream and for all others. macOS has one network memory for all programs, 256 MB on a
/// Mac with 24 GB, so the large buffers together take no more than LENT.
pub const WIDE: usize = 2 << 20;
pub const NARROW: usize = 128 << 10;
pub const LENT: usize = 32 << 20;
/// The receive buffer is half of that, but not less than this. It also decides how much a program on the Mac holds: a
/// stream we cannot keep up with takes 2.7 MB of network memory if our buffer is 1 MB, and 1.2 MB if it is 256 KB.
pub const INPUT: usize = 256 << 10;
/// macOS has already run out of network memory at least once.
pub static SCARCE: AtomicBool = AtomicBool::new(false);

/// After this many seconds of silence we ask the program on the Mac whether it is alive. Under load macOS sometimes
/// loses a connection reset, and without the question the container would learn of it only two hours later.
pub const SILENCE: i32 = if cfg!(test) { 1 } else { 60 };

/// Both sides have finished, and our FIN got through.
pub const TIME_WAIT: u8 = 10;
const CLOSED: u8 = 0;

/// With an empty queue and a zero timeout kevent answers in 12 µs, with this flag in 0.1.
pub fn wait(events: RawFd, list: &mut [libc::kevent64_s], timeout: Option<Duration>) -> usize {
    let flags = if timeout == Some(Duration::ZERO) { libc::KEVENT_FLAG_IMMEDIATE } else { 0 };
    let timeout = timeout.map(|t| libc::timespec { tv_sec: t.as_secs() as _, tv_nsec: t.subsec_nanos() as _ });
    let timeout = timeout.as_ref().map_or(std::ptr::null(), |t| t as *const _);
    let (room, most) = (list.as_mut_ptr(), list.len() as i32);
    // SAFETY: `room` and `most` are `list`, macOS writes no more. The time
    // lives until the call ends: `timeout` points to the variable above.
    let count = unsafe { libc::kevent64(events, std::ptr::null(), 0, room, most, flags, timeout) };
    count.max(0) as usize
}

/// Copies the beginning of a frame, returns how much it got.
pub fn gather(parts: &[iovec], to: &mut [u8]) -> usize {
    let mut size = 0;
    for part in parts {
        let count = part.iov_len.min(to.len() - size);
        // SAFETY: the frame is ours until it is returned (Wire::receive), and `count` is no more
        // than the room in `to`. After that we look only at the copy: Linux could change the frame.
        unsafe { std::ptr::copy_nonoverlapping(part.iov_base.cast(), to[size..].as_mut_ptr(), count) };
        size += count;
    }
    size
}

/// A part of a frame without copying.
pub fn cut(parts: &[iovec], mut skip: usize, mut length: usize, to: &mut Vec<iovec>) {
    for part in parts {
        if skip >= part.iov_len {
            skip -= part.iov_len;
            continue;
        }
        let count = (part.iov_len - skip).min(length);
        if count == 0 {
            break;
        }
        // SAFETY: `skip` is less than the length of this piece.
        to.push(iovec { iov_base: unsafe { part.iov_base.cast::<u8>().add(skip) }.cast(), iov_len: count });
        (skip, length) = (0, length - count);
    }
}

/// A new event queue. It is created at the start, and there is no network without it, so a failure stops the process.
pub fn queue() -> RawFd {
    // SAFETY: creates a queue, does not touch memory.
    let events = unsafe { libc::kqueue() };
    assert!(events >= 0, "kqueue: {}", std::io::Error::last_os_error());
    events
}

pub fn watch(events: RawFd, fd: RawFd, filter: i16, flags: u16, id: u64) {
    // SAFETY: kevent64_s has only numbers, zeros are fine for them.
    let mut event: libc::kevent64_s = unsafe { zeroed() };
    (event.ident, event.filter, event.flags, event.udata) = (fd as u64, filter, libc::EV_ADD | flags, id);
    change(events, &event);
}

/// Wakes the thread net from another thread.
pub fn trigger(events: RawFd, id: u64) {
    // SAFETY: kevent64_s has only numbers, zeros are fine for them.
    let mut event: libc::kevent64_s = unsafe { zeroed() };
    (event.ident, event.filter, event.fflags, event.udata) = (id, libc::EVFILT_USER, libc::NOTE_TRIGGER, id);
    change(events, &event);
}

/// The queue remembers which call was used with it, so it must be kevent64 everywhere.
pub fn change(events: RawFd, event: &libc::kevent64_s) {
    // SAFETY: it reads one entry and has no room for answers.
    unsafe { libc::kevent64(events, event, 1, null_mut(), 0, 0, std::ptr::null()) };
}

pub fn option<T>(socket: RawFd, level: i32, name: i32, value: &T) {
    // SAFETY: it reads not past the end of `value`. A wrong or closed descriptor is just an error.
    unsafe { libc::setsockopt(socket, level, name, (value as *const T).cast(), size_of::<T>() as u32) };
}

/// This is the Mac itself and not a neighbor in the network.
pub fn own(peer: IpAddr) -> bool {
    peer.to_canonical().is_loopback()
}

/// Closing such a socket resets the connection. It stays like this until Linux has finished and macOS has
/// taken it all: if the process of the machine ends earlier, the program on the Mac sees a reset, not the end
/// of an answer. Clients we turn away are dismissed the same way: after a normal end macOS would remember
/// each for half a minute. It is not inherited from a listening socket: macOS replaces zero with 120 seconds.
pub fn sever(socket: &impl AsRawFd) {
    option(socket.as_raw_fd(), libc::SOL_SOCKET, libc::SO_LINGER, &libc::linger { l_onoff: 1, l_linger: 0 });
}

/// Brings the normal end back.
pub fn unsever(socket: &impl AsRawFd) {
    option(socket.as_raw_fd(), libc::SOL_SOCKET, libc::SO_LINGER, &libc::linger { l_onoff: 0, l_linger: 0 });
}

/// Tells that there will be no more data.
pub fn finish(socket: &impl AsRawFd) {
    // When both sides are done, macOS does not let settings be changed, and sever is still needed.
    const SONPX_SETOPTSHUT: u32 = 1; // sys/socket.h
    option(socket.as_raw_fd(), libc::SOL_SOCKET, libc::SO_NP_EXTENSIONS, &[SONPX_SETOPTSHUT; 2]);
    unsever(socket);
    // SAFETY: the socket is open while `socket` lives.
    unsafe { libc::shutdown(socket.as_raw_fd(), libc::SHUT_WR) };
}

pub fn prepare(socket: &impl AsRawFd, local: bool) {
    let fd = socket.as_raw_fd();
    // SAFETY: the socket is open while `socket` lives, both commands take numbers, not pointers.
    unsafe { libc::fcntl(fd, libc::F_SETFL, libc::fcntl(fd, libc::F_GETFL) | libc::O_NONBLOCK) };
    option(fd, libc::IPPROTO_TCP, libc::TCP_NODELAY, &1i32);
    // For the internet macOS chooses the buffer sizes itself.
    if local {
        resize(socket, NARROW, INPUT);
        return ask(fd);
    }
    option(fd, libc::SOL_SOCKET, libc::SO_KEEPALIVE, &1i32);
    // One that has not answered eight times in a row is gone. Before connecting, not later: if this is changed once we
    // have finished sending, macOS closes the connection after eight such intervals, even in the middle of an answer.
    option(fd, libc::IPPROTO_TCP, libc::TCP_KEEPINTVL, &30i32);
}

/// Changes the buffers of a socket: how much it takes for sending and for us. A full one wakes us when a quarter of it
/// is free, not just the first piece, but not less than CHAIN: or macOS might take even a short write in part, see write.
/// macOS itself adds no more than 32 segments for receiving when we do not keep up reading (tcp_sbrcv_grow_rwin in XNU):
/// that is 46 KB, and half a megabyte inside one Mac, where a segment is 16 KB.
pub fn resize(socket: &impl AsRawFd, size: usize, input: usize) {
    option(socket.as_raw_fd(), libc::SOL_SOCKET, libc::SO_SNDBUF, &(size as i32));
    option(socket.as_raw_fd(), libc::SOL_SOCKET, libc::SO_SNDLOWAT, &(CHAIN.max(size / 4) as i32));
    option(socket.as_raw_fd(), libc::SOL_SOCKET, libc::SO_RCVBUF, &(input as i32));
}

/// Turns on keep-alive questions. They are not inherited from the listening socket, and a client that came in before
/// that socket was set up does not inherit SO_KEEPALIVE either.
pub fn ask(socket: RawFd) {
    option(socket, libc::SOL_SOCKET, libc::SO_KEEPALIVE, &1i32);
    option(socket, libc::IPPROTO_TCP, libc::TCP_KEEPALIVE, &SILENCE);
    option(socket, libc::IPPROTO_TCP, libc::TCP_KEEPINTVL, &SILENCE);
}

/// Starts connecting without waiting for the result.
pub fn dial(target: &SocketAddr) -> Result<OwnedFd, i32> {
    // SAFETY: the descriptor has just been opened, and one OwnedFd owns it. sockaddr_storage has room for
    // any address and is aligned for it, zeros are fine for it, and `size` is the length of what is written.
    unsafe {
        let family = if target.is_ipv4() { libc::AF_INET } else { libc::AF_INET6 };
        let fd = libc::socket(family, libc::SOCK_STREAM, 0);
        if fd < 0 {
            return Err(last_error());
        }
        let socket = OwnedFd::from_raw_fd(fd);
        sever(&socket);
        prepare(&socket, target.ip().is_loopback());
        let mut storage: libc::sockaddr_storage = zeroed();
        let size = match target {
            SocketAddr::V4(v4) => {
                let place = &mut *(&raw mut storage).cast::<libc::sockaddr_in>();
                place.sin_family = libc::AF_INET as u8;
                place.sin_port = v4.port().to_be();
                place.sin_addr.s_addr = u32::from_ne_bytes(v4.ip().octets());
                size_of::<libc::sockaddr_in>()
            }
            SocketAddr::V6(v6) => {
                let place = &mut *(&raw mut storage).cast::<libc::sockaddr_in6>();
                place.sin6_family = libc::AF_INET6 as u8;
                place.sin6_port = v6.port().to_be();
                place.sin6_addr.s6_addr = v6.ip().octets();
                size_of::<libc::sockaddr_in6>()
            }
        };
        match connect(fd, (&raw const storage).cast(), size as u32) {
            0 => Ok(socket),
            _ if last_error() == libc::EINPROGRESS => Ok(socket),
            _ => Err(last_error()),
        }
    }
}

fn last_error() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// Writes as much to the socket as it takes. None: the connection is over.
///
/// When macOS runs out of network memory, it answers ENOBUFS (at the limit of TCP memory for the whole Mac
/// ENOMEM), even if it has already taken part of the data, and does not say how much: a repeat would bring it
/// to the program twice. But a piece no longer than CHAIN and SO_SNDLOWAT it takes whole or not at all. So
/// after the first shortage we write only such pieces, and break only the connections where we noticed it.
pub fn write(socket: &OwnedFd, body: &[iovec], length: usize) -> Option<usize> {
    let whole = || CHAIN.min(number(socket, libc::SO_SNDLOWAT) as usize);
    let (mut piece, mut size) = (Vec::new(), length);
    if SCARCE.load(Relaxed) {
        option(socket.as_raw_fd(), libc::SOL_SOCKET, libc::SO_SNDLOWAT, &(CHAIN as i32));
        size = length.min(whole());
        cut(body, 0, size, &mut piece);
    }
    let parts = if piece.is_empty() { body } else { &piece };
    // SAFETY: `parts` are pieces of a frame not returned yet or of our buffers, the caller holds them. It only reads.
    match unsafe { writev(socket.as_raw_fd(), parts.as_ptr(), parts.len().min(1024) as i32) } {
        sent @ 0.. => Some(sent as usize),
        _ if matches!(last_error(), libc::ENOBUFS | libc::ENOMEM) => {
            SCARCE.store(true, Relaxed);
            thread::sleep(Duration::from_millis(1)); // receivers will free the memory, we stay out of their way
            (size <= whole()).then_some(0)
        }
        _ => would_block().then_some(0),
    }
}

/// Whether to try again. After ENOBUFS a read is safe to repeat: nothing has left the socket yet. For writes see write.
pub fn would_block() -> bool {
    matches!(last_error(), libc::EAGAIN | libc::EINTR | libc::ENOBUFS)
}

pub fn socket_error(socket: RawFd) -> Option<i32> {
    let (mut error, mut size) = (0i32, 4);
    // SAFETY: `size` is the size of `error`, macOS writes no more.
    unsafe { libc::getsockopt(socket, libc::SOL_SOCKET, libc::SO_ERROR, (&raw mut error).cast(), &mut size) };
    (error != 0).then_some(error)
}

/// How much the other side has not received yet. If it is gone, there is nobody to wait for, though macOS still counts.
pub fn unsent(socket: &OwnedFd) -> i32 {
    if state(socket) == CLOSED { 0 } else { number(socket, libc::SO_NWRITE) }
}

/// In how many milliseconds the other side answers.
pub fn delay(socket: &OwnedFd) -> usize {
    // SAFETY: tcp_connection_info has only numbers, zeros are fine for them.
    let mut info: libc::tcp_connection_info = unsafe { zeroed() };
    let (fd, name, mut size) = (socket.as_raw_fd(), libc::TCP_CONNECTION_INFO, size_of_val(&info) as u32);
    // SAFETY: `size` is the size of `info`, macOS writes no more.
    unsafe { getsockopt(fd, libc::IPPROTO_TCP, name, (&raw mut info).cast(), &mut size) };
    info.tcpi_srtt as usize
}

/// The state of the connection, TCPS_* in <netinet/tcp_fsm.h>.
pub fn state(socket: &OwnedFd) -> u8 {
    let (fd, name, mut state, mut size) = (socket.as_raw_fd(), libc::TCP_CONNECTION_INFO, 0u8, 1);
    // SAFETY: we ask for one byte, tcpi_state is the first in this structure.
    unsafe { libc::getsockopt(fd, libc::IPPROTO_TCP, name, (&raw mut state).cast(), &mut size) };
    state
}

pub fn number(socket: &impl AsRawFd, name: i32) -> i32 {
    let (mut number, mut size) = (0i32, 4);
    // SAFETY: `size` is the size of `number`, macOS writes no more.
    unsafe { libc::getsockopt(socket.as_raw_fd(), libc::SOL_SOCKET, name, (&raw mut number).cast(), &mut size) };
    number
}

/// The kernel takes a piece up to this size whole or not at all.
pub fn whole(socket: &impl AsRawFd) -> usize {
    number(socket, libc::SO_SNDLOWAT) as usize
}

pub fn is_v6(socket: RawFd) -> bool {
    // SAFETY: sockaddr_storage has only numbers, zeros are fine for them. macOS writes no more than its size.
    unsafe {
        let mut storage: libc::sockaddr_storage = zeroed();
        let mut size = size_of::<libc::sockaddr_storage>() as u32;
        libc::getsockname(socket, (&raw mut storage).cast(), &mut size);
        storage.ss_family == libc::AF_INET6 as u8
    }
}
