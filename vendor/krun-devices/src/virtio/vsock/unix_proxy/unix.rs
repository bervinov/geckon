// Changed for geckon, see vendor/krun-devices.patch.
#[cfg(target_os = "macos")]
use std::cell::Cell;
use std::fs;
use std::num::Wrapping;
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::os::unix::io::{AsRawFd, RawFd};
use std::path::Path;

use nix::errno::Errno;
use nix::fcntl::{FcntlArg, OFlag, fcntl};
#[cfg(target_os = "macos")]
use nix::sys::socket::{ControlMessageOwned, recvmsg};
use nix::sys::socket::{
    AddressFamily, Backlog, MsgFlags, Shutdown, SockFlag, SockType, UnixAddr, accept, bind,
    connect, listen, recv, setsockopt, shutdown, socket, sockopt,
};

use super::super::defs;
use super::super::muxer::{MuxerRx, push_packet};
use super::super::packet::VsockPacket;
use super::super::proxy::{
    NewProxyType, ProxyError, ProxyRemoval, ProxyStatus, ProxyUpdate, RecvPkt,
};
use super::SHUTDOWN_MASK;
#[cfg(not(test))]
use nix::sys::socket::send;
#[cfg(test)]
use tests::send;
use utils::epoll::EventSet;

pub type PlatformHandle = OwnedFd;

pub(crate) fn create_socket(id: u64) -> Result<PlatformHandle, ProxyError> {
    let fd = socket(
        AddressFamily::Unix,
        SockType::Stream,
        SockFlag::empty(),
        None,
    )
    .map_err(|e| ProxyError::CreatingSocket(std::io::Error::from_raw_os_error(e as i32)))?;

    // macOS forces us to do this here instead of just using SockFlag::SOCK_NONBLOCK above.
    match fcntl(&fd, FcntlArg::F_GETFL) {
        Ok(flags) => match OFlag::from_bits(flags) {
            Some(flags) => {
                if let Err(e) = fcntl(&fd, FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK)) {
                    warn!("error switching to non-blocking: id={id}, err={e}");
                }
            }
            None => error!("invalid fd flags id={id}"),
        },
        Err(e) => error!("couldn't obtain fd flags id={id}, err={e}"),
    };

    #[cfg(target_os = "macos")]
    set_nosigpipe(&fd);

    Ok(fd)
}

#[cfg(target_os = "macos")]
fn set_nosigpipe(fd: &OwnedFd) {
    // nix doesn't provide an abstraction for SO_NOSIGPIPE, fall back to libc.
    let option_value: libc::c_int = 1;
    unsafe {
        libc::setsockopt(
            fd.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_NOSIGPIPE,
            &option_value as *const _ as *const libc::c_void,
            std::mem::size_of_val(&option_value) as libc::socklen_t,
        )
    };
}

pub(crate) fn switch_to_connected(proxy: &mut super::UnixProxy) {
    proxy.status = ProxyStatus::Connected;
    // Stay non-blocking (accepted sockets start blocking): a host peer that stops
    // reading must not block the thread that also runs the other vsock
    // connections and devices.
    match fcntl(&proxy.fd, FcntlArg::F_GETFL) {
        // geckon: a socket that came in a message may have a flag that nobody knows. macOS marks the descriptors that
        // are on their way when it looks for lost ones (FMARK, 0x1000), and the mark stays.
        Ok(flags) => {
            let flags = OFlag::from_bits_truncate(flags);
            if let Err(e) = fcntl(&proxy.fd, FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK)) {
                warn!(
                    "error switching to non-blocking: id={}, err={}",
                    proxy.id, e
                );
            }
        }
        Err(e) => error!("couldn't obtain fd flags id={}, err={}", proxy.id, e),
    };
}

/// The usual SO_SNDLOWAT. kqueue says that there is room when there is at least this much.
const LOW_MARK: usize = 2048;

/// Sets SO_SNDLOWAT and returns what came of it: the kernel keeps it within the buffer.
fn set_mark(fd: RawFd, bytes: usize) -> usize {
    let mut mark = bytes as libc::c_int;
    let mut size = size_of::<libc::c_int>() as libc::socklen_t;
    let value = (&raw mut mark).cast();
    unsafe {
        libc::setsockopt(fd, libc::SOL_SOCKET, libc::SO_SNDLOWAT, value, size);
        libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_SNDLOWAT, value, &mut size);
    }
    (mark as usize).clamp(1, bytes)
}

/// geckon: when macOS runs out of network memory, a write fails with ENOBUFS, and a part of a long
/// piece may be gone without a word. A piece of up to SO_SNDLOWAT goes in whole or not at all, so
/// it can be sent again. What is not sent waits in the queue.
fn send_host(fd: RawFd, buf: &[u8]) -> Result<usize, Errno> {
    #[cfg(target_os = "macos")]
    let flags = MsgFlags::empty();

    #[cfg(target_os = "linux")]
    let flags = MsgFlags::MSG_NOSIGNAL;

    let mut sent = 0;
    let mut piece = if buf.len() > LOW_MARK {
        set_mark(fd, defs::MAX_PKT_BUF_SIZE)
    } else {
        LOW_MARK
    };
    while sent < buf.len() {
        match send(fd, &buf[sent..buf.len().min(sent + piece)], flags) {
            Ok(n) => sent += n,
            Err(Errno::EINTR) => continue,
            Err(Errno::EAGAIN) if piece > LOW_MARK => piece = set_mark(fd, piece / 2),
            Err(Errno::EAGAIN | Errno::ENOBUFS | Errno::ENOMEM) => {
                set_mark(fd, LOW_MARK);
                break;
            }
            Err(e) => return Err(e),
        }
    }
    Ok(sent)
}

/// Returns credit to the guest once enough data was forwarded to the host.
fn credit_update(proxy: &mut super::UnixProxy, update: &mut ProxyUpdate) {
    if (proxy.tx_cnt - proxy.last_tx_cnt_sent).0 < proxy.peer_buf_alloc / 2 {
        return;
    }
    debug!(
        "sending credit update: id={}, tx_cnt={}, last_tx_cnt={}",
        proxy.id, proxy.tx_cnt, proxy.last_tx_cnt_sent
    );
    proxy.last_tx_cnt_sent = proxy.tx_cnt;

    let rx = MuxerRx::CreditUpdate {
        local_port: proxy.local_port,
        peer_port: proxy.peer_port,
        fwd_cnt: proxy.tx_cnt.0,
    };

    push_packet(proxy.cid, rx, &proxy.rxq, &proxy.queue, &proxy.mem);
    update.signal_queue = true;
}

fn close_after_send_error(proxy: &mut super::UnixProxy, err: Errno) -> ProxyUpdate {
    warn!("unix proxy send error: id={}, err={}", proxy.id, err);
    proxy.close()
}

/// Writes the guest data that was waiting for room in the host socket.
fn flush_pending(proxy: &mut super::UnixProxy, update: &mut ProxyUpdate) {
    while !proxy.send_queue.is_empty() {
        let chunk = proxy.send_queue.front(defs::CONN_TX_BUF_SIZE);
        let len = chunk.len();
        match send_host(proxy.fd.as_raw_fd(), chunk) {
            Ok(0) => {
                // geckon: there is room, so it is the memory. kqueue would call us again at once.
                std::thread::sleep(std::time::Duration::from_millis(1));
                break;
            }
            Ok(sent) => {
                proxy.send_queue.consume(sent);
                proxy.tx_cnt += Wrapping(sent as u32);
                if sent < len {
                    break;
                }
            }
            Err(e) => {
                *update = close_after_send_error(proxy, e);
                return;
            }
        }
    }
    credit_update(proxy, update);
    if proxy.send_queue.is_empty() && proxy.shutdown_write_pending {
        proxy.shutdown_write_pending = false;
        if let Err(e) = shutdown(proxy.fd.as_raw_fd(), Shutdown::Write) {
            debug!("error sending shutdown(Write) to socket: {e}");
        }
    }
    if proxy.send_queue.is_empty() && proxy.peer_shutdown == SHUTDOWN_MASK {
        *update = proxy.close();
        return;
    }
    update.polling = Some((proxy.id, proxy.fd.as_raw_fd(), proxy.event_interest()));
}

/// geckon: the first message of a connection may bring the socket of a program, see take_over().
fn receive(proxy: &super::UnixProxy, buf: &mut [u8]) -> Result<usize, Errno> {
    let fd = proxy.fd.as_raw_fd();
    #[cfg(target_os = "macos")]
    if proxy.first.get() {
        let mut control = nix::cmsg_space!(RawFd);
        let mut parts = [std::io::IoSliceMut::new(buf)];
        let message = recvmsg::<()>(fd, &mut parts, Some(&mut control), MsgFlags::MSG_DONTWAIT)?;
        proxy.first.set(false);
        for part in message.cmsgs().into_iter().flatten() {
            if let ControlMessageOwned::ScmRights(fds) = part {
                // Safe because the kernel has just made these descriptors for us.
                fds.into_iter().for_each(|fd| proxy.brought.set(Some(unsafe { OwnedFd::from_raw_fd(fd) })));
            }
        }
        return Ok(message.bytes);
    }
    recv(fd, buf, MsgFlags::MSG_DONTWAIT)
}

/// geckon: takes a lot from a program at once. The docker program writes into a socket that has room for 8 KB, and this
/// cannot be changed from here. When it finds the room taken, it goes to sleep, and that takes five times longer than
/// to read 8 KB. So we do next to nothing between the reads: the buffers of the guest are small and far from the
/// processor, they are filled at the end. But not for long: everybody else waits. False if there is not so much or
/// nothing came of it: recv_ready() sees to that.
#[cfg(target_os = "macos")]
pub(crate) fn recv_many(proxy: &mut super::UnixProxy) -> bool {
    const MOST: usize = 512 << 10;
    const PATIENCE: u64 = 50_000;
    const LONGEST: u64 = 200_000;
    thread_local!(static PIECES: Cell<Vec<u8>> = const { Cell::new(Vec::new()) });
    let (fd, mut waiting) = (proxy.fd.as_raw_fd(), 0);
    if proxy.relay.is_none() || unsafe { libc::ioctl(fd, libc::FIONREAD, &mut waiting) } < 0 || waiting <= 4096 {
        return false;
    }
    let mut pieces = PIECES.take();
    pieces.resize(MOST, 0);
    let (mem, queue, most) = (proxy.mem.clone(), proxy.queue.clone(), proxy.peer_avail_credit().min(MOST));
    let (mut queue, mut packets, mut room, mut come) = (queue.lock().unwrap(), Vec::with_capacity(160), 0, 0);
    let began = crate::group::now();
    let (mut last, longest) = (began, LONGEST / super::super::READY.load(std::sync::atomic::Ordering::Relaxed));
    while last - began < longest {
        while room < most.min(come + (16 << 10)) && let Some(head) = queue.pop(&mem) {
            let Some(packet) = VsockPacket::from_rx_virtq_head(&head).ok().filter(|packet| packet.buf().is_some()) else {
                queue.undo_pop();
                break;
            };
            room = most.min(room + packet.buf().map_or(0, <[u8]>::len));
            packets.push((head.index, packet));
        }
        match recv(fd, &mut pieces[come..room], MsgFlags::MSG_DONTWAIT) {
            Ok(size @ 1..) => (come, last) = (come + size, crate::group::now()),
            Err(Errno::EAGAIN) if come >= 8192 && crate::group::now() - last < longest.min(PATIENCE) => {
                std::hint::spin_loop();
            }
            _ => break,
        }
    }
    if come > 0 {
        super::super::arrived();
    }
    let mut rest = &pieces[..come];
    let filled = packets.into_iter().filter_map(|(index, mut packet)| {
        if rest.is_empty() {
            queue.undo_pop();
            return None;
        }
        let buf = packet.buf_mut().unwrap_or_default();
        let (part, later) = rest.split_at(rest.len().min(buf.len()));
        buf[..part.len()].copy_from_slice(part);
        rest = later;
        proxy.rx_cnt += part.len() as u32;
        proxy.init_data_pkt(&mut packet);
        packet.set_len(part.len() as u32);
        let used = packet.finish_rx().unwrap_or(0);
        proxy.push_cnt += used;
        Some((index, used))
    });
    for (index, used) in filled.collect::<Vec<_>>() {
        if let Err(e) = queue.add_used(&mem, index, used) {
            error!("failed to add used elements to the queue: {e:?}");
        }
    }
    drop(queue);
    PIECES.set(pieces);
    if come > 0 {
        proxy.heard(b"");
    }
    come > 0
}

/// geckon: somebody on the Mac talks to a program in a container: `docker exec -i`, `docker attach`, `docker run`. If
/// every word went through geckon, two more threads would have to wake up for a word and its answer. So geckon sends us
/// the socket of the docker program together with its request, and from here on we read from it and write to it. geckon
/// only learns that somebody still types, and when the talk is over. The guest already has the whole request: geckon
/// sends it in one piece that fits into the smallest buffer.
#[cfg(target_os = "macos")]
fn take_over(proxy: &mut super::UnixProxy, program: OwnedFd, update: &mut ProxyUpdate) {
    let Ok(socket) = proxy.fd.try_clone() else {
        proxy.status = ProxyStatus::Closed;
        return;
    };
    // The queue forgets a descriptor when it is closed, and it has never known the copy.
    proxy.fd = program;
    switch_to_connected(proxy);
    set_nosigpipe(&proxy.fd);
    set_mark(proxy.fd.as_raw_fd(), LOW_MARK);
    let relay = super::Relay { socket, told: std::cell::Cell::new(0) };
    relay.tell(); // geckon keeps its copy of the socket until it hears that ours has arrived
    proxy.relay = Some(relay);
    update.polling = Some((proxy.id, proxy.fd.as_raw_fd(), proxy.event_interest()));
}

pub(crate) fn recv_to_pkt(
    proxy: &super::UnixProxy,
    pkt: &mut VsockPacket,
) -> std::io::Result<RecvPkt> {
    if let Some(buf) = pkt.buf_mut() {
        let peer_credit = proxy.peer_avail_credit();
        let max_len = std::cmp::min(buf.len(), peer_credit);

        debug!(
            "recv_to_pkt: peer_avail_credit={}, buf.len={}, max_len={}",
            proxy.peer_avail_credit(),
            buf.len(),
            max_len
        );

        if max_len == 0 {
            return Ok(RecvPkt::WaitForCredit);
        }

        match receive(proxy, &mut buf[..max_len]) {
            Ok(cnt) => {
                debug!("recv cnt={cnt}");
                super::super::arrived();
                if cnt > 0 {
                    #[cfg(target_os = "macos")]
                    proxy.heard(&buf[..cnt]);
                    debug!("recv rx_cnt={}", proxy.rx_cnt);
                    Ok(RecvPkt::Read(cnt))
                } else {
                    Ok(RecvPkt::Close)
                }
            }
            Err(Errno::EAGAIN | Errno::EINTR) => Ok(RecvPkt::Error),
            Err(e) => Err(e.into()),
        }
    } else {
        debug!("recv_pkt: pkt without buf");
        Ok(RecvPkt::BadBuffer)
    }
}

pub(crate) fn do_connect(proxy: &mut super::UnixProxy) -> ProxyUpdate {
    let mut update = ProxyUpdate::default();

    let addr = UnixAddr::new(&proxy.path).unwrap();

    match connect(proxy.fd.as_raw_fd(), &addr) {
        Ok(()) => {
            debug!("connect: Connected");
            switch_to_connected(proxy);
        }
        Err(nix::errno::Errno::EINPROGRESS) => {
            debug!("connect: Connecting");
            proxy.status = ProxyStatus::Connecting;
        }
        Err(e) => {
            debug!("Error connecting: {e}");
        }
    }

    if proxy.status == ProxyStatus::Connecting {
        update.polling = Some((proxy.id, proxy.fd.as_raw_fd(), EventSet::IN | EventSet::OUT));
    } else {
        if proxy.status == ProxyStatus::Connected {
            update.polling = Some((proxy.id, proxy.fd.as_raw_fd(), EventSet::IN));
            proxy.push_op_response();
        }
    }
    update
}

pub(crate) fn confirm_connect(
    proxy: &mut super::UnixProxy,
    pkt: &VsockPacket,
) -> Option<ProxyUpdate> {
    if proxy.peer_shutdown == SHUTDOWN_MASK {
        return None;
    }
    debug!(
        "confirm_connect: local_port={} peer_port={}, src_port={}, dst_port={}",
        pkt.dst_port(),
        pkt.src_port(),
        proxy.local_port,
        proxy.peer_port,
    );

    proxy.peer_buf_alloc = pkt.buf_alloc();
    proxy.peer_fwd_cnt = Wrapping(pkt.fwd_cnt());

    proxy.local_port = pkt.dst_port();
    proxy.peer_port = pkt.src_port();

    // This response goes to the connection.
    let rx = MuxerRx::OpResponse {
        local_port: pkt.dst_port(),
        peer_port: pkt.src_port(),
    };
    push_packet(proxy.cid, rx, &proxy.rxq, &proxy.queue, &proxy.mem);

    None
}

pub(crate) fn sendmsg(proxy: &mut super::UnixProxy, pkt: &VsockPacket) -> ProxyUpdate {
    if proxy.peer_shutdown == SHUTDOWN_MASK {
        return ProxyUpdate::default();
    }
    let Some(data) = pkt.buf() else {
        debug!("sendmsg: pkt without buf");
        return ProxyUpdate::default();
    };
    #[cfg(target_os = "macos")]
    proxy.goes_on();
    send_data(proxy, data)
}

/// geckon: when dockerd refuses to start a talk, HTTP goes on, and the next request on this connection would pass geckon
/// by, which has to wake containers for it. So the client is told to open another connection.
#[cfg(target_os = "macos")]
fn last_answer(data: &[u8]) -> Option<Vec<u8>> {
    let refused = data.starts_with(b"HTTP/1.1 ") && !data.starts_with(b"HTTP/1.1 101 ");
    let (line, rest) = data.split_at(data.iter().position(|&byte| byte == b'\n').filter(|_| refused)? + 1);
    Some([line, b"Connection: close\r\n", rest].concat())
}

fn send_data(proxy: &mut super::UnixProxy, data: &[u8]) -> ProxyUpdate {
    #[cfg(target_os = "macos")]
    if proxy.relay.is_some() && proxy.tx_cnt.0 == 0 && let Some(answer) = last_answer(data) {
        proxy.tx_cnt -= (answer.len() - data.len()) as u32; // the guest has not sent these
        return send_data(proxy, &answer);
    }
    let queue_was_empty = proxy.send_queue.is_empty();
    let sent = if queue_was_empty {
        match send_host(proxy.fd.as_raw_fd(), data) {
            Ok(sent) => sent,
            Err(e) => return close_after_send_error(proxy, e),
        }
    } else {
        0
    };
    proxy.tx_cnt += Wrapping(sent as u32);

    let mut update = ProxyUpdate::default();
    if sent < data.len() {
        if let Err(error) = proxy.send_queue.push(&data[sent..]) {
            warn!(
                "unix proxy send queue refused data: id={}, err={error:?}",
                proxy.id
            );
            return proxy.close();
        }
        if queue_was_empty {
            update.polling = Some((proxy.id, proxy.fd.as_raw_fd(), proxy.event_interest()));
        }
    }
    if queue_was_empty {
        credit_update(proxy, &mut update);
    }

    update
}

pub(crate) fn push_op_request(proxy: &super::UnixProxy) -> bool {
    debug!(
        "push_op_request: id={}, local_port={} peer_port={}",
        proxy.id, proxy.local_port, proxy.peer_port
    );

    // This packet goes to the connection.
    super::super::arrived();
    let rx = MuxerRx::OpRequest {
        local_port: proxy.local_port,
        peer_port: proxy.peer_port,
    };
    push_packet(proxy.cid, rx, &proxy.rxq, &proxy.queue, &proxy.mem)
}

pub(crate) fn process_op_response(proxy: &mut super::UnixProxy, pkt: &VsockPacket) -> ProxyUpdate {
    if proxy.peer_shutdown == SHUTDOWN_MASK {
        return ProxyUpdate::default();
    }
    debug!(
        "process_op_response: id={} src_port={} dst_port={}",
        proxy.id,
        pkt.src_port(),
        pkt.dst_port()
    );

    proxy.peer_buf_alloc = pkt.buf_alloc();
    proxy.peer_fwd_cnt = Wrapping(pkt.fwd_cnt());

    switch_to_connected(proxy);

    ProxyUpdate {
        polling: Some((proxy.id, proxy.fd.as_raw_fd(), EventSet::IN)),
        ..Default::default()
    }
}

pub(crate) fn do_shutdown(proxy: &mut super::UnixProxy, pkt: &VsockPacket) {
    let recv_off = pkt.flags() & super::uapi::VSOCK_FLAGS_SHUTDOWN_RCV != 0;
    let send_off = pkt.flags() & super::uapi::VSOCK_FLAGS_SHUTDOWN_SEND != 0;

    // geckon: it must know that a command has ended before the program does: whoever stops the container right after
    // that counts on the time that Docker gives it, see Projects::farewell().
    #[cfg(target_os = "macos")]
    if send_off && let Some(relay) = &proxy.relay {
        relay.told.set(0);
        relay.tell();
    }

    // Shutdown each direction independently: on macOS, shutdown(SHUT_RDWR) on
    // a socket whose peer already shut down its write side returns ENOTCONN,
    // and the host never sees EOF until the proxy is reaped.
    // Data still waiting for the host goes out before the write side closes.
    if send_off && !proxy.send_queue.is_empty() {
        proxy.shutdown_write_pending = true;
    } else if send_off && let Err(e) = shutdown(proxy.fd.as_raw_fd(), Shutdown::Write) {
        debug!("error sending shutdown(Write) to socket: {e}");
    }
    if recv_off && let Err(e) = shutdown(proxy.fd.as_raw_fd(), Shutdown::Read) {
        debug!("error sending shutdown(Read) to socket: {e}");
    }
}

pub(crate) fn release(proxy: &mut super::UnixProxy) -> ProxyUpdate {
    debug!(
        "release: id={}, tx_cnt={}, last_tx_cnt={}",
        proxy.id, proxy.tx_cnt, proxy.last_tx_cnt_sent
    );
    proxy.send_queue.clear();

    ProxyUpdate {
        remove_proxy: ProxyRemoval::Immediate,
        ..Default::default()
    }
}

pub(crate) fn process_event(proxy: &mut super::UnixProxy, evset: EventSet) -> ProxyUpdate {
    let mut update = ProxyUpdate::default();

    // A hung-up stream can still contain data, including more than the guest
    // currently has buffers or credit for. Only recv() can establish EOF.
    if evset.contains(EventSet::HANG_UP)
        && (proxy.peer_shutdown == SHUTDOWN_MASK
            || !matches!(
                proxy.status,
                ProxyStatus::Connected | ProxyStatus::WaitingCreditUpdate
            ))
    {
        debug!("process_event: HANG_UP");

        proxy.push_reset();

        proxy.status = ProxyStatus::Closed;
        update.polling = Some((proxy.id, proxy.fd.as_raw_fd(), EventSet::empty()));
        update.signal_queue = true;
        update.remove_proxy = ProxyRemoval::Immediate;

        return update;
    }

    if evset.intersects(EventSet::IN | EventSet::HANG_UP) {
        debug!("process_event: IN");
        if proxy.event_interest().contains(EventSet::IN) {
            let (signal_queue, wait_credit) = proxy.recv_pkt();
            update.signal_queue = signal_queue;
            update.rx_starved = proxy.rx_starved;
            #[cfg(target_os = "macos")]
            if let Some(program) = proxy.brought.take() {
                take_over(proxy, program, &mut update);
            }

            if proxy.status == ProxyStatus::Closed {
                debug!(
                    "process_event: endpoint closed, sending reset: id={}",
                    proxy.id
                );

                proxy.push_reset();
                update.signal_queue = true;
                update.polling = Some((proxy.id, proxy.fd.as_raw_fd(), EventSet::empty()));
                update.remove_proxy = ProxyRemoval::Immediate;
                return update;
            }

            if wait_credit {
                proxy.status = ProxyStatus::WaitingCreditUpdate;
                let rx = MuxerRx::CreditRequest {
                    local_port: proxy.local_port,
                    peer_port: proxy.peer_port,
                    fwd_cnt: proxy.tx_cnt.0,
                };
                update.push_credit_req = Some(rx);
            }

            if proxy.host_read_closed
                || proxy.status == ProxyStatus::WaitingCreditUpdate
                || proxy.rx_starved
            {
                debug!("process_event: disabling read polling");
                update.polling = Some((proxy.id, proxy.fd.as_raw_fd(), proxy.event_interest()));
            }
        } else {
            debug!("EventSet::IN while not connected: {:?}", proxy.status);
        }
    }

    if evset.contains(EventSet::OUT) {
        debug!("process_event: OUT");
        if proxy.status == ProxyStatus::Connecting {
            switch_to_connected(proxy);
            proxy.push_op_response();
            update.signal_queue = true;
            update.polling = Some((proxy.id, proxy.fd.as_raw_fd(), EventSet::IN));
        } else if !proxy.send_queue.is_empty() {
            flush_pending(proxy, &mut update);
        } else {
            debug!("EventSet::OUT with nothing to send: {:?}", proxy.status);
        }
    }

    update
}

pub(crate) fn as_raw_fd(proxy: &super::UnixProxy) -> RawFd {
    proxy.fd.as_raw_fd()
}

pub(crate) fn new_acceptor_proxy(
    id: u64,
    path: &Path,
    peer_port: u32,
) -> Result<super::UnixAcceptorProxy, ProxyError> {
    let fd = socket(
        AddressFamily::Unix,
        SockType::Stream,
        SockFlag::empty(),
        None,
    )
    .map_err(|e| ProxyError::CreatingSocket(std::io::Error::from_raw_os_error(e as i32)))?;
    let addr = UnixAddr::new(path)
        .map_err(|e| ProxyError::CreatingSocket(std::io::Error::from_raw_os_error(e as i32)))?;
    let bound = bind(fd.as_raw_fd(), &addr);
    let bound = if bound == Err(Errno::EADDRINUSE) && remove_stale_socket(path) {
        bind(fd.as_raw_fd(), &addr)
    } else {
        bound
    };
    bound.map_err(|e| ProxyError::CreatingSocket(std::io::Error::from_raw_os_error(e as i32)))?;
    let metadata = fs::symlink_metadata(path).map_err(ProxyError::CreatingSocket)?;
    let proxy = super::UnixAcceptorProxy {
        id,
        fd,
        peer_port,
        path: path.to_path_buf(),
        identity: (metadata.dev(), metadata.ino()),
    };
    listen(
        &proxy.fd,
        // geckon: with room for five, a burst of connections to dockerd was refused at once.
        Backlog::new(128)
            .map_err(|e| ProxyError::CreatingSocket(std::io::Error::from_raw_os_error(e as i32)))?,
    )
    .map_err(|e| ProxyError::CreatingSocket(std::io::Error::from_raw_os_error(e as i32)))?;
    Ok(proxy)
}

fn remove_stale_socket(path: &Path) -> bool {
    let Ok(original) = fs::symlink_metadata(path) else {
        return false;
    };
    if !original.file_type().is_socket() {
        return false;
    }
    let Ok(probe) = socket(
        AddressFamily::Unix,
        SockType::Stream,
        SockFlag::empty(),
        None,
    ) else {
        return false;
    };
    let Ok(flags) = fcntl(&probe, FcntlArg::F_GETFL) else {
        return false;
    };
    let Some(flags) = OFlag::from_bits(flags) else {
        return false;
    };
    if fcntl(&probe, FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK)).is_err() {
        return false;
    }
    let Ok(addr) = UnixAddr::new(path) else {
        return false;
    };
    if connect(probe.as_raw_fd(), &addr) != Err(Errno::ECONNREFUSED) {
        return false;
    }
    let Ok(current) = fs::symlink_metadata(path) else {
        return false;
    };
    original.dev() == current.dev()
        && original.ino() == current.ino()
        && fs::remove_file(path).is_ok()
}

impl Drop for super::UnixAcceptorProxy {
    fn drop(&mut self) {
        if let Ok(current) = fs::symlink_metadata(&self.path)
            && current.dev() == self.identity.0
            && current.ino() == self.identity.1
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

pub(crate) fn process_acceptor_event(
    proxy: &mut super::UnixAcceptorProxy,
    evset: EventSet,
) -> ProxyUpdate {
    let mut update = ProxyUpdate::default();

    if evset.contains(EventSet::HANG_UP) {
        debug!("process_event: HANG_UP");
        update.polling = Some((proxy.id, proxy.fd.as_raw_fd(), EventSet::empty()));
        update.signal_queue = true;
        update.remove_proxy = ProxyRemoval::Deferred;
        return update;
    }
    if evset.contains(EventSet::IN) {
        match accept(proxy.fd.as_raw_fd()) {
            Ok(accept_fd) => {
                // Safe because we've just obtained the FD from the `accept` call above.
                let new_fd = unsafe { OwnedFd::from_raw_fd(accept_fd) };
                // The guest can keep writing after the host side stops, and the
                // host side may be gone by then: report EPIPE, don't raise SIGPIPE.
                #[cfg(target_os = "macos")]
                set_nosigpipe(&new_fd);
                // geckon: macOS keeps 8 KB by default, and every such piece would wake both sides in turn.
                let _ = setsockopt(&new_fd, sockopt::SndBuf, &(256 << 10));
                update.new_proxy = Some((
                    proxy.peer_port,
                    new_fd,
                    AddressFamily::Unix,
                    NewProxyType::Unix,
                ));
            }
            Err(e) => warn!("error accepting connection: id={}, err={}", proxy.id, e),
        };
        update.signal_queue = true;
    }
    update
}

pub(crate) fn as_raw_acceptor_fd(proxy: &super::UnixAcceptorProxy) -> RawFd {
    proxy.fd.as_raw_fd()
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::io::{Read, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::Duration;
    use std::time::{Instant, SystemTime, UNIX_EPOCH};

    use utils::epoll::{ControlOperation, Epoll, EpollEvent};
    use vm_memory::{Bytes, GuestAddress, GuestMemoryMmap};

    use super::super::UnixProxy;
    use super::*;
    use crate::virtio::queue::VIRTQ_DESC_F_WRITE;
    use crate::virtio::queue::tests::VirtQueue;
    use crate::virtio::vsock::defs::uapi;
    use crate::virtio::vsock::muxer_rxq::MuxerRxQ;
    use crate::virtio::vsock::packet::VSOCK_PKT_HDR_SIZE;
    use crate::virtio::vsock::proxy::Proxy;
    use crate::virtio::vsock::send_queue::SendQueue;

    fn socket_path(label: &str) -> std::path::PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("krun-{label}-{}-{nonce}", std::process::id()))
    }

    thread_local! {
        /// How many more times this thread runs out of network memory.
        static SCARCE: Cell<usize> = const { Cell::new(0) };
    }

    /// Like macOS, a short `send` may take a part of a piece longer than SO_SNDLOWAT and not tell.
    pub(super) fn send(fd: RawFd, buf: &[u8], flags: MsgFlags) -> nix::Result<usize> {
        let left = SCARCE.get();
        if left == 0 {
            return nix::sys::socket::send(fd, buf, flags);
        }
        SCARCE.set(left - 1);
        let (mut mark, mut size) = (0 as libc::c_int, 4);
        let value = (&raw mut mark).cast();
        unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_SNDLOWAT, value, &mut size) };
        if buf.len() > mark as usize {
            let _ = nix::sys::socket::send(fd, &buf[..1000], flags);
        }
        Err([Errno::ENOBUFS, Errno::ENOMEM][left % 2])
    }

    #[test]
    fn a_shortage_of_network_memory_loses_nothing() {
        let data: Vec<u8> = (0..3_000_000u32)
            .map(|at| (at ^ at >> 8 ^ at >> 16) as u8)
            .collect();
        // The room that the socket and its reader have.
        for (ours, theirs) in [(256 << 10, 8 << 10), (256 << 10, 256 << 10), (8 << 10, 8 << 10)] {
            let (socket, mut peer) = UnixStream::pair().unwrap();
            setsockopt(&socket, sockopt::SndBuf, &ours).unwrap();
            setsockopt(&peer, sockopt::RcvBuf, &theirs).unwrap();
            let mem = GuestMemoryMmap::from_ranges(&[(GuestAddress(0), 0x4000)]).unwrap();
            let ring = VirtQueue::new(GuestAddress(0), &mem, 2);
            let mut proxy = UnixProxy::new_reverse(
                1,
                3,
                620,
                1024,
                socket.into(),
                mem.clone(),
                Arc::new(Mutex::new(ring.create_queue())),
                Arc::new(Mutex::new(MuxerRxQ::new())),
            );
            switch_to_connected(&mut proxy);
            proxy.peer_buf_alloc = 1 << 30;
            let reader = thread::spawn(move || {
                let mut got: Vec<u8> = Vec::new();
                let mut part = [0; 30_000];
                while let Ok(count @ 1..) = peer.read(&mut part) {
                    got.extend(&part[..count]);
                    if got.len() % 7 == 0 {
                        thread::sleep(Duration::from_micros(300));
                    }
                }
                got
            });

            let mut epoll = Epoll::new().unwrap();
            let mut events = [EpollEvent::default()];
            let (mut packets, mut tries, mut idle) = (data.chunks(50_000), 0, 0);
            let begin = Instant::now();
            loop {
                let update = if proxy.send_queue.is_empty() {
                    let Some(packet) = packets.next() else { break };
                    SCARCE.set(tries % 5);
                    send_data(&mut proxy, packet)
                } else {
                    // Room must be reported, or the rest would never leave.
                    assert_eq!(epoll.wait(1, 0, &mut events).unwrap(), 1);
                    SCARCE.set(tries % 3);
                    let sent = proxy.tx_cnt;
                    let update = proxy.process_event(events[0].event_set());
                    idle += u64::from(proxy.tx_cnt == sent);
                    update
                };
                tries += 1;
                assert!(matches!(update.remove_proxy, ProxyRemoval::Keep));
                if let Some((_, fd, wanted)) = update.polling {
                    let _ = epoll.ctl(ControlOperation::Delete, fd, &EpollEvent::default());
                    let wanted = EpollEvent::new(wanted & EventSet::OUT, 0);
                    epoll.ctl(ControlOperation::Add, fd, &wanted).unwrap();
                }
            }
            assert_eq!(proxy.tx_cnt.0 as usize, data.len());
            // While the shortage lasts, the thread sleeps between the tries.
            assert!(begin.elapsed() >= Duration::from_millis(idle));
            drop(proxy);
            assert!(reader.join().unwrap() == data);
        }
    }

    /// `docker exec db pg_dump | psql`: the program is done, and the guest has closed the connection. After
    /// 8 seconds its Linux waits no longer and resets it, while the reader on the host is only slow.
    #[test]
    fn a_reset_after_the_end_leaves_the_rest_to_a_slow_reader() {
        let data: Vec<u8> = (0..500_000u32).map(|at| (at ^ at >> 8) as u8).collect();
        for stays in [true, false] {
            let (socket, mut peer) = UnixStream::pair().unwrap();
            setsockopt(&socket, sockopt::SndBuf, &(256 << 10)).unwrap();
            let mem = GuestMemoryMmap::from_ranges(&[(GuestAddress(0), 0x4000)]).unwrap();
            let ring = VirtQueue::new(GuestAddress(0), &mem, 2);
            let mut proxy = UnixProxy::new_reverse(
                1,
                3,
                620,
                1024,
                socket.into(),
                mem.clone(),
                Arc::new(Mutex::new(ring.create_queue())),
                Arc::new(Mutex::new(MuxerRxQ::new())),
            );
            switch_to_connected(&mut proxy);
            proxy.peer_buf_alloc = 1 << 30;
            for packet in data.chunks(50_000) {
                send_data(&mut proxy, packet);
            }
            // As OP_SHUTDOWN with both flags leaves it.
            proxy.peer_shutdown = SHUTDOWN_MASK;
            proxy.shutdown_write_pending = true;
            assert!(!proxy.send_queue.is_empty());

            // OP_RST. What is removed at once is closed for the reader.
            let update = proxy.reset();
            let mut epoll = Epoll::new().unwrap();
            let interest = EpollEvent::new(proxy.event_interest(), 0);
            let fd = proxy.as_raw_fd();
            let mut proxy = matches!(update.remove_proxy, ProxyRemoval::Keep).then_some(proxy);
            if proxy.is_some() {
                epoll.ctl(ControlOperation::Add, fd, &interest).unwrap();
            }
            let reader = thread::spawn(move || {
                let mut got = Vec::new();
                if stays {
                    thread::sleep(Duration::from_millis(100));
                    peer.read_to_end(&mut got).unwrap();
                }
                got
            });
            let mut events = [EpollEvent::default()];
            while let Some(alive) = &mut proxy {
                assert_eq!(epoll.wait(1, 5000, &mut events).unwrap(), 1);
                let update = alive.process_event(events[0].event_set());
                if matches!(update.remove_proxy, ProxyRemoval::Immediate) {
                    proxy = None;
                }
            }
            let got = reader.join().unwrap();
            assert_eq!(got.len(), if stays { data.len() } else { 0 });
            assert!(!stays || got == data);
        }
    }

    /// A connection from geckon to dockerd, and `count` buffers of the guest, each for `size` bytes.
    #[cfg(target_os = "macos")]
    fn connection<'a>(mem: &'a GuestMemoryMmap, ring: &VirtQueue<'a>, count: u16, size: usize) -> (UnixProxy, UnixStream) {
        for i in 0..count {
            let length = (VSOCK_PKT_HDR_SIZE + size) as u32;
            ring.dtable[i as usize].set(0x10000 * (1 + u64::from(i)), length, VIRTQ_DESC_F_WRITE, 0);
            ring.avail.ring[i as usize].set(i);
        }
        ring.avail.idx.set(count);
        let (socket, geckon) = UnixStream::pair().unwrap();
        let (queue, rxq) = (Arc::new(Mutex::new(ring.create_queue())), Arc::new(Mutex::new(MuxerRxQ::new())));
        let mut proxy = UnixProxy::new_reverse(1, 3, 620, super::super::DOCKER, socket.into(), mem.clone(), queue, rxq);
        switch_to_connected(&mut proxy);
        proxy.peer_buf_alloc = 1 << 20;
        (proxy, geckon)
    }

    /// What the guest has got.
    #[cfg(target_os = "macos")]
    fn heard(mem: &GuestMemoryMmap, ring: &VirtQueue) -> String {
        let mut text = Vec::new();
        for i in 0..ring.used.idx.get() {
            let mut part = vec![0; ring.used.ring[i as usize].get().len as usize - VSOCK_PKT_HDR_SIZE];
            let at = 0x10000 * (1 + u64::from(i)) + VSOCK_PKT_HDR_SIZE as u64;
            mem.read_slice(&mut part, GuestAddress(at)).unwrap();
            text.extend(part);
        }
        String::from_utf8(text).unwrap()
    }

    /// While the socket of a program is on its way, macOS may look for lost descriptors, and marks it. It must not
    /// block us then: a program that stops reading would stop all the others.
    #[test]
    #[cfg(target_os = "macos")]
    fn a_marked_socket_does_not_block() {
        let _alone = crate::due::tests::alone();
        use nix::sys::socket::{ControlMessage, sendmsg};
        const FMARK: i32 = 0x1000;
        let mem = GuestMemoryMmap::from_ranges(&[(GuestAddress(0), 0x110000)]).unwrap();
        let ring = VirtQueue::new(GuestAddress(0), &mem, 16);
        let (mut proxy, geckon) = connection(&mem, &ring, 16, 2048);
        let (near, _program) = UnixStream::pair().unwrap();
        let rights = [near.as_raw_fd()];
        let (data, rights) = ([std::io::IoSlice::new(b"POST /exec/1/start")], [ControlMessage::ScmRights(&rights)]);
        sendmsg::<()>(geckon.as_raw_fd(), &data, &rights, MsgFlags::empty(), None).unwrap();
        // Any program that closes a socket of this kind makes macOS look.
        let begin = Instant::now();
        while fcntl(&near, FcntlArg::F_GETFL).unwrap() & FMARK == 0 {
            if begin.elapsed() > Duration::from_secs(5) {
                eprintln!("macOS does not mark descriptors any more, nothing to check");
                return;
            }
            drop(UnixStream::pair().unwrap());
        }
        proxy.process_event(EventSet::IN);
        assert!(proxy.relay.is_some());
        assert_ne!(fcntl(&proxy.fd, FcntlArg::F_GETFL).unwrap() & libc::O_NONBLOCK, 0, "it blocks");
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn the_socket_of_a_program_takes_over() {
        let _alone = crate::due::tests::alone();
        use nix::sys::socket::{ControlMessage, sendmsg};
        const CLOSE: &str = "HTTP/1.1 404 Not Found\r\nConnection: close\r\nContent-Length: 2\r\n\r\n{}";
        for (answer, passed) in [("HTTP/1.1 101 UPGRADED\r\n\r\n", "HTTP/1.1 101 UPGRADED\r\n\r\n"), (&CLOSE.replace("Connection: close\r\n", ""), CLOSE)] {
            let mem = GuestMemoryMmap::from_ranges(&[(GuestAddress(0), 0x110000)]).unwrap();
            let ring = VirtQueue::new(GuestAddress(0), &mem, 16);
            let (mut proxy, mut geckon) = connection(&mem, &ring, 16, 2048);
            let (near, mut program) = UnixStream::pair().unwrap();
            let rights = [near.as_raw_fd()];
            let (data, rights) = ([std::io::IoSlice::new(b"POST /exec/1/start")], [ControlMessage::ScmRights(&rights)]);
            sendmsg::<()>(geckon.as_raw_fd(), &data, &rights, MsgFlags::empty(), None).unwrap();
            drop(near); // ours is another one
            program.write_all(b"typed").unwrap();
            let old = proxy.as_raw_fd();
            let update = proxy.process_event(EventSet::IN);
            assert_eq!(heard(&mem, &ring), "POST /exec/1/start");
            assert_ne!(proxy.as_raw_fd(), old);
            assert_eq!(update.polling.unwrap().1, proxy.as_raw_fd());
            let mut got = [0; 99];
            assert_eq!(geckon.read(&mut got).unwrap(), 1);

            proxy.process_event(EventSet::IN);
            assert_eq!(heard(&mem, &ring), "POST /exec/1/starttyped");
            // geckon has just heard that somebody types. A little later it hears it again.
            geckon.set_nonblocking(true).unwrap();
            assert!(geckon.read(&mut got).is_err());
            proxy.relay.as_ref().unwrap().told.set(0);
            program.write_all(b" more").unwrap();
            proxy.process_event(EventSet::IN);
            assert_eq!(geckon.read(&mut got).unwrap(), 1);
            assert_eq!(heard(&mem, &ring), "POST /exec/1/starttyped more");

            for text in [answer, "output"] {
                send_data(&mut proxy, text.as_bytes());
            }
            let length = program.read(&mut got).unwrap();
            assert_eq!(std::str::from_utf8(&got[..length]).unwrap(), format!("{passed}output"));
            assert_eq!(proxy.tx_cnt.0 as usize, answer.len() + "output".len());
            geckon.set_nonblocking(false).unwrap();
            drop(proxy);
            assert_eq!(program.read(&mut got).unwrap(), 0);
            assert_eq!(geckon.read(&mut got).unwrap(), 0);
        }
    }

    /// Whoever sees the end of a command may stop its container right away, and geckon must know by then that it has
    /// just ended.
    #[test]
    #[cfg(target_os = "macos")]
    fn geckon_hears_of_the_end_at_once() {
        for unsent in [false, true] {
            let mem = GuestMemoryMmap::from_ranges(&[(GuestAddress(0), 0x110000)]).unwrap();
            let ring = VirtQueue::new(GuestAddress(0), &mem, 16);
            let (mut proxy, mut geckon) = connection(&mem, &ring, 16, 2048);
            let (near, mut program) = UnixStream::pair().unwrap();
            let socket = std::mem::replace(&mut proxy.fd, near.into());
            proxy.relay = Some(super::super::Relay { socket, told: Cell::new(crate::group::now()) }); // it has just typed
            let output = vec![b'x'; if unsent { 1 << 20 } else { 100 }];
            switch_to_connected(&mut proxy);
            send_data(&mut proxy, &output);
            assert_eq!(proxy.has_pending_tx(), unsent);

            // The guest has nothing more to say, and still listens.
            let own = GuestMemoryMmap::from_ranges(&[(GuestAddress(0), 0x2000)]).unwrap();
            let sent = VirtQueue::new(GuestAddress(0), &own, 1);
            sent.dtable[0].set(0x1000, VSOCK_PKT_HDR_SIZE as u32, 0, 0);
            sent.avail.idx.set(1);
            let mut queue = sent.create_queue();
            let head = queue.pop(&own).unwrap();
            let mut packet = VsockPacket::from_tx_virtq_head(&head).unwrap();
            packet.set_op(uapi::VSOCK_OP_SHUTDOWN).set_flags(uapi::VSOCK_FLAGS_SHUTDOWN_SEND);
            proxy.shutdown(&packet);

            geckon.set_nonblocking(true).unwrap();
            assert_eq!(geckon.read(&mut [0; 9]).ok(), Some(1), "unsent: {unsent}");
            if !unsent {
                let mut got = Vec::new();
                program.read_to_end(&mut got).unwrap();
                assert_eq!(got.len(), output.len());
            }
        }
    }

    /// A program can write 8 KB at a time. The guest hears of many such pieces at once, unless this Mac is very busy.
    /// Before it can see them, it knows that files in the shared folders may have changed (ARRIVED).
    #[test]
    #[cfg(target_os = "macos")]
    fn a_long_text_comes_in_batches() {
        const LENGTH: usize = 50 << 10;
        type Place = Option<(GuestMemoryMmap, GuestAddress)>;
        thread_local! {
            static COUNT: Cell<Place> = const { Cell::new(None) };
            static SEEN: Cell<Vec<u16>> = const { Cell::new(Vec::new()) };
        }
        let _ = super::super::super::ARRIVED.set(|| {
            let (place, mut seen) = (COUNT.take(), SEEN.take());
            seen.extend(place.as_ref().map(|(mem, count)| mem.read_obj::<u16>(*count).unwrap()));
            (COUNT.set(place), SEEN.set(seen));
        });
        let batches = |_| {
            let mem = GuestMemoryMmap::from_ranges(&[(GuestAddress(0), 0x210000)]).unwrap();
            let ring = VirtQueue::new(GuestAddress(0), &mem, 32);
            let (mut proxy, _geckon) = connection(&mem, &ring, 32, 3000);
            let (near, mut program) = UnixStream::pair().unwrap();
            let socket = std::mem::replace(&mut proxy.fd, near.into());
            proxy.relay = Some(super::super::Relay { socket, told: Cell::new(0) });
            let text: String = (0..LENGTH).map(|i| char::from(b'a' + (i / 7 % 26) as u8)).collect();
            let sent = text.clone();
            let writer = thread::spawn(move || program.write_all(sent.as_bytes()).unwrap());
            let used = proxy.queue.lock().unwrap().used_ring;
            COUNT.set(Some((mem.clone(), GuestAddress(used.0 + 2))));
            let mut batches = 0;
            while !proxy.host_read_closed {
                let before = ring.used.idx.get();
                let signal = proxy.process_event(EventSet::IN).signal_queue;
                batches += usize::from(signal);
                let first = SEEN.take().first().copied();
                assert!(!signal || first == Some(before), "{first:?} {before}");
            }
            COUNT.set(None);
            writer.join().unwrap();
            // The end of the text has a packet of its own.
            assert_eq!(heard(&mem, &ring), text);
            batches
        };
        let counts: Vec<_> = (0..20).map(batches).collect();
        assert!(counts.iter().any(|&count| count <= 3), "{counts:?}");
    }

    /// While many programs pour at once, each gets a part of the time. Otherwise whoever types a word waits for all.
    #[test]
    #[cfg(target_os = "macos")]
    fn many_share_the_time() {
        use super::super::super::READY;
        let typical = |ready| {
            READY.store(ready, Ordering::Relaxed);
            let mut times: Vec<_> = (0..21)
                .map(|_| {
                    let mem = GuestMemoryMmap::from_ranges(&[(GuestAddress(0), 0x410000)]).unwrap();
                    let ring = VirtQueue::new(GuestAddress(0), &mem, 64);
                    let (mut proxy, _geckon) = connection(&mem, &ring, 64, 4096);
                    let (near, mut program) = UnixStream::pair().unwrap();
                    let socket = std::mem::replace(&mut proxy.fd, near.into());
                    proxy.relay = Some(super::super::Relay { socket, told: Cell::new(0) });
                    // It writes a little faster than anybody would wait for it.
                    let (first, wrote) = mpsc::channel();
                    let writer = thread::spawn(move || {
                        while program.write_all(&[0; 8192]).is_ok() {
                            let _ = first.send(());
                            let begin = Instant::now();
                            while begin.elapsed() < Duration::from_micros(15) {
                                std::hint::spin_loop();
                            }
                        }
                    });
                    // On a busy Mac the thread may need longer than that to start.
                    wrote.recv().unwrap();
                    thread::sleep(Duration::from_millis(1));
                    let begin = Instant::now();
                    assert!(recv_many(&mut proxy));
                    let time = begin.elapsed();
                    drop(proxy);
                    writer.join().unwrap();
                    time
                })
                .collect();
            times.sort();
            times[times.len() / 2]
        };
        // Other programs on this Mac may spoil a try, so there are a few.
        let tries: Vec<_> = (0..5).map(|_| (typical(1), typical(32))).collect();
        READY.store(1, Ordering::Relaxed);
        assert!(tries.iter().any(|&(alone, crowd)| crowd < alone / 3), "{tries:?}");
    }

    #[test]
    fn mapped_stream_resets_when_device_send_budget_is_exhausted() {
        let budget = Arc::new(AtomicUsize::new(128));
        let mut other_stream = SendQueue::new(defs::CONN_TX_BUF_SIZE, budget.clone());
        other_stream.push(&[0; 40]).unwrap();
        let rxq = Arc::new(Mutex::new(MuxerRxQ::new()));
        rxq.lock().unwrap().send_budget = budget.clone();

        let (socket, _peer) = UnixStream::pair().unwrap();
        socket.set_nonblocking(true).unwrap();
        setsockopt(&socket, sockopt::SndBuf, &4096).unwrap();
        while send_host(socket.as_raw_fd(), &[0; 4096]).unwrap() > 0 {}

        let mem = GuestMemoryMmap::from_ranges(&[(GuestAddress(0), 0x4000)]).unwrap();
        let ring = VirtQueue::new(GuestAddress(0), &mem, 2);
        let mut proxy = UnixProxy::new_reverse(
            1,
            3,
            620,
            1024,
            socket.into(),
            mem.clone(),
            Arc::new(Mutex::new(ring.create_queue())),
            rxq.clone(),
        );
        proxy.status = ProxyStatus::Connected;
        proxy.peer_buf_alloc = 256;

        let update = send_data(&mut proxy, &[0; 64]);
        assert!(update.polling.unwrap().2.contains(EventSet::OUT));
        assert_eq!(budget.load(Ordering::Relaxed), 24);

        let update = send_data(&mut proxy, &[0; 32]);
        assert!(matches!(update.remove_proxy, ProxyRemoval::Immediate));
        assert!(update.signal_queue);
        assert_eq!(proxy.status(), ProxyStatus::Closed);
        assert_eq!(budget.load(Ordering::Relaxed), 88);
        assert!(matches!(
            rxq.lock().unwrap().pop(),
            Some(MuxerRx::Reset { .. })
        ));
    }

    #[test]
    fn rx_queue_refill_resumes_pending_stream_reads() {
        let (socket, mut peer) = UnixStream::pair().unwrap();
        let mem = GuestMemoryMmap::from_ranges(&[(GuestAddress(0), 0x4000)]).unwrap();
        let ring = VirtQueue::new(GuestAddress(0), &mem, 2);
        let mut proxy = UnixProxy::new_reverse(
            1,
            3,
            620,
            1024,
            socket.into(),
            mem.clone(),
            Arc::new(Mutex::new(ring.create_queue())),
            Arc::new(Mutex::new(MuxerRxQ::new())),
        );
        proxy.status = ProxyStatus::Connected;
        proxy.peer_buf_alloc = 256;
        peer.write_all(b"payload").unwrap();

        ring.dtable[0].set(0x1000, VSOCK_PKT_HDR_SIZE as u32 + 3, VIRTQ_DESC_F_WRITE, 0);
        ring.avail.ring[0].set(0);
        ring.avail.idx.set(1);
        let update = proxy.process_event(EventSet::IN);
        assert!(update.rx_starved);
        assert!(update.signal_queue);
        assert_eq!(update.polling.unwrap().2, EventSet::empty());
        assert_eq!(ring.used.idx.get(), 1);

        ring.dtable[1].set(
            0x2000,
            VSOCK_PKT_HDR_SIZE as u32 + 32,
            VIRTQ_DESC_F_WRITE,
            0,
        );
        ring.avail.ring[1].set(1);
        ring.avail.idx.set(2);
        assert_eq!(proxy.resume_rx().unwrap().2, EventSet::IN);
        assert!(proxy.process_event(EventSet::IN).signal_queue);
        assert_eq!(ring.used.idx.get(), 2);
        let mut payload = [0; 4];
        mem.read_slice(
            &mut payload,
            GuestAddress(0x2000 + VSOCK_PKT_HDR_SIZE as u64),
        )
        .unwrap();
        assert_eq!(&payload, b"load");
    }

    #[test]
    fn fatal_read_takes_precedence_over_a_credit_request() {
        let mem = GuestMemoryMmap::from_ranges(&[(GuestAddress(0), 0x4000)]).unwrap();
        let ring = VirtQueue::new(GuestAddress(0), &mem, 2);
        let unconnected = create_socket(1).unwrap();
        let mut proxy = UnixProxy::new_reverse(
            1,
            3,
            620,
            1024,
            unconnected,
            mem.clone(),
            Arc::new(Mutex::new(ring.create_queue())),
            Arc::new(Mutex::new(MuxerRxQ::new())),
        );
        proxy.status = ProxyStatus::Connected;
        proxy.peer_buf_alloc = 256;

        ring.dtable[0].set(0x1000, VSOCK_PKT_HDR_SIZE as u32 - 1, VIRTQ_DESC_F_WRITE, 0);
        ring.dtable[1].set(
            0x2000,
            VSOCK_PKT_HDR_SIZE as u32 + 32,
            VIRTQ_DESC_F_WRITE,
            0,
        );
        ring.avail.ring[0].set(0);
        ring.avail.ring[1].set(1);
        ring.avail.idx.set(2);

        let update = proxy.process_event(EventSet::IN);
        assert_eq!(proxy.status(), ProxyStatus::Closed);
        assert!(matches!(update.remove_proxy, ProxyRemoval::Immediate));
        assert!(update.push_credit_req.is_none());
        assert_eq!(ring.used.idx.get(), 2);
        assert_eq!(
            u16::from_le(mem.read_obj(GuestAddress(0x2000 + 30)).unwrap()),
            uapi::VSOCK_OP_RST
        );
    }

    #[test]
    fn acceptor_replaces_stale_socket_and_cleans_up_on_drop() {
        let path = socket_path("stale");
        drop(UnixListener::bind(&path).unwrap());
        let proxy = new_acceptor_proxy(1, &path, 1234).unwrap();
        assert!(UnixStream::connect(&path).is_ok());
        drop(proxy);
        assert!(!path.exists());
    }

    #[test]
    fn acceptor_preserves_live_listener() {
        let path = socket_path("live");
        let listener = UnixListener::bind(&path).unwrap();
        assert!(new_acceptor_proxy(1, &path, 1234).is_err());
        assert!(UnixStream::connect(&path).is_ok());
        drop(listener);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn acceptor_drop_preserves_replacement_file() {
        let path = socket_path("replaced");
        let proxy = new_acceptor_proxy(1, &path, 1234).unwrap();
        fs::remove_file(&path).unwrap();
        fs::write(&path, b"replacement").unwrap();
        drop(proxy);
        assert_eq!(fs::read(&path).unwrap(), b"replacement");
        fs::remove_file(path).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn full_live_backlog_does_not_block_acceptor_startup() {
        let path = socket_path("full-backlog");
        let listener = UnixListener::bind(&path).unwrap();
        listen(&listener, Backlog::new(1).unwrap()).unwrap();
        let addr = UnixAddr::new(&path).unwrap();
        let mut clients = Vec::new();
        let mut backlog_full = false;
        for _ in 0..16 {
            let client = socket(
                AddressFamily::Unix,
                SockType::Stream,
                SockFlag::SOCK_NONBLOCK,
                None,
            )
            .unwrap();
            match connect(client.as_raw_fd(), &addr) {
                Ok(()) => clients.push(client),
                Err(Errno::EAGAIN) => {
                    backlog_full = true;
                    break;
                }
                Err(e) => panic!("unexpected connect error: {e}"),
            }
        }
        assert!(backlog_full);

        let (tx, rx) = mpsc::channel();
        let probe_path = path.clone();
        let probe = thread::spawn(move || {
            tx.send(new_acceptor_proxy(1, &probe_path, 1234).is_err())
                .unwrap();
        });
        assert!(rx.recv_timeout(Duration::from_secs(1)).unwrap());
        probe.join().unwrap();
        assert!(path.exists());
        drop(clients);
        drop(listener);
        fs::remove_file(path).unwrap();
    }
}
