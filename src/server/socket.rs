//! Sockets of Linux: the same names as in src/socket.rs, for the modules that both programs share.

use std::os::fd::{AsRawFd, RawFd};

pub fn option<T>(socket: RawFd, level: i32, name: i32, value: &T) {
    // SAFETY: it reads not past the end of `value`. A wrong or closed descriptor is just an error.
    unsafe { libc::setsockopt(socket, level, name, (value as *const T).cast(), size_of::<T>() as u32) };
}

/// On the Mac a write may lose a part of a long piece. Linux always says how much it has taken.
pub fn whole(_: &impl AsRawFd) -> usize {
    usize::MAX
}

/// Closing such a socket resets the connection: if geckon ends in the middle of an answer, the client does not take half of
/// it for the whole.
pub fn sever(socket: &impl AsRawFd) {
    option(socket.as_raw_fd(), libc::SOL_SOCKET, libc::SO_LINGER, &libc::linger { l_onoff: 1, l_linger: 0 });
}

/// Tells that there will be no more data, and brings the normal end back.
pub fn finish(socket: &impl AsRawFd) {
    option(socket.as_raw_fd(), libc::SOL_SOCKET, libc::SO_LINGER, &libc::linger { l_onoff: 0, l_linger: 0 });
    // SAFETY: the socket is open while `socket` lives.
    unsafe { libc::shutdown(socket.as_raw_fd(), libc::SHUT_WR) };
}

/// Whether the other side has not taken everything yet that we have sent.
pub fn unsent(socket: &impl AsRawFd) -> bool {
    let mut size = 0i32;
    // SAFETY: Linux writes one number into `size`.
    unsafe { libc::ioctl(socket.as_raw_fd(), libc::TIOCOUTQ, &mut size) };
    size > 0
}

/// The same for a visitor that takes nothing of its answer: it could hold its place and the project on purpose.
pub fn hasten(client: &impl AsRawFd) {
    option(client.as_raw_fd(), libc::IPPROTO_TCP, libc::TCP_USER_TIMEOUT, &180_000i32);
}

/// A client that has vanished without a goodbye is noticed in 3 minutes: otherwise its project would never fall asleep.
pub fn prepare(socket: &impl AsRawFd) {
    let fd = socket.as_raw_fd();
    option(fd, libc::IPPROTO_TCP, libc::TCP_NODELAY, &1i32);
    option(fd, libc::SOL_SOCKET, libc::SO_KEEPALIVE, &1i32);
    option(fd, libc::IPPROTO_TCP, libc::TCP_KEEPIDLE, &60i32);
    option(fd, libc::IPPROTO_TCP, libc::TCP_KEEPINTVL, &30i32);
    option(fd, libc::IPPROTO_TCP, libc::TCP_KEEPCNT, &4i32);
}
