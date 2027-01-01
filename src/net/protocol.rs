//! What the background process and the process of the virtual machine tell each other: container ports and sockets.

use super::*;

/// Through this descriptor the background process passes the sockets that listen on container ports.
pub const CONTROL_FD: RawFd = 3;
pub const OPEN_TCP: u8 = 1;
pub const OPEN_UDP: u8 = 2;
/// Close the port. We answer with the same message when it is closed.
pub const CLOSE_TCP: u8 = 3;
pub const CLOSE_UDP: u8 = 4;
pub(super) const USED: u8 = 5;
/// Hand a connection to a container. Its address in Linux comes after the port. The answer is the kind and the port.
pub const JOIN: u8 = 6;
/// The container is used by name. The form is the same.
pub const VISITED: u8 = 7;
/// The project behind this port is asleep: new connections wait for LET_TCP. Otherwise the kernel would finish the
/// handshake, and a program that has not yet learned what time it is would think that the client went silent long ago.
pub const HOLD_TCP: u8 = 8;
pub const LET_TCP: u8 = 9;
/// The same as OPEN_TCP, but neighbors in the local network may connect too.
pub const OPEN_LAN: u8 = 10;
/// Added to OPEN_TCP and OPEN_UDP if in Linux the port is open only on 127.0.0.1. Docker's rule for such a port does not
/// match other addresses, and everything would go through docker-proxy: slower, and only while dockerd is running.
pub const LOCAL: u8 = 128;

/// The link to the process of the virtual machine and its answers about closed ports.
pub type Network = Arc<Mutex<(UnixStream, Receiver<()>)>>;

/// What happened, the port and the address in Linux. For ordinary ports the first four bytes are enough.
pub(super) fn message(kind: u8, to: SocketAddrV4) -> [u8; 8] {
    let ([high, low], [a, b, c, d]) = (to.port().to_be_bytes(), to.ip().octets());
    [kind, 0, high, low, a, b, c, d]
}

/// Hands a container the connection that a client on the Mac has started. The background process
/// calls it. `client` may be closed on our side only after the answer: macOS sometimes throws
/// away the data of a socket that is on its way to another process and is not open anywhere else.
pub fn join(control: &UnixStream, to: SocketAddrV4, client: RawFd) -> std::io::Result<()> {
    post(control, &mut message(JOIN, to), Some(client))
}

/// Sends a command together with a socket. The background process calls it.
pub fn send(control: &UnixStream, command: u8, port: u16, socket: Option<RawFd>) -> std::io::Result<()> {
    post(control, &mut message(command, SocketAddrV4::new(GUEST, port))[..4], socket)
}

fn post(control: &UnixStream, message: &mut [u8], socket: Option<RawFd>) -> std::io::Result<()> {
    let mut part = iovec { iov_base: message.as_mut_ptr().cast(), iov_len: message.len() };
    let mut space = [0u64; 4];
    // SAFETY: `header` points to `part`, `space` and `message`, they live longer than the call. `space` has 32 bytes
    // aligned to 8, and CMSG_SPACE(4) is 16, so CMSG_FIRSTHDR is not null and the entry with the descriptor fits.
    let size = unsafe {
        let mut header: libc::msghdr = zeroed();
        (header.msg_iov, header.msg_iovlen) = (&mut part, 1);
        if let Some(socket) = socket {
            header.msg_control = space.as_mut_ptr().cast();
            header.msg_controllen = libc::CMSG_SPACE(4) as _;
            let extra = libc::CMSG_FIRSTHDR(&header);
            (*extra).cmsg_level = libc::SOL_SOCKET;
            (*extra).cmsg_type = libc::SCM_RIGHTS;
            (*extra).cmsg_len = libc::CMSG_LEN(4) as _;
            libc::CMSG_DATA(extra).cast::<RawFd>().write_unaligned(socket);
        }
        libc::sendmsg(control.as_raw_fd(), &header, 0)
    };
    if size == message.len() as isize { Ok(()) } else { Err(std::io::Error::last_os_error()) }
}
