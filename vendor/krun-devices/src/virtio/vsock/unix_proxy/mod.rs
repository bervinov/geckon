// Changed for geckon, see vendor/krun-devices.patch.
#[cfg(target_os = "macos")]
use std::cell::Cell;
use std::collections::HashMap;
use std::num::Wrapping;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use super::super::Queue as VirtQueue;
use super::defs;
use super::defs::uapi;
use super::muxer::{MuxerRx, push_packet};
use super::muxer_rxq::MuxerRxQ;
use super::packet::{TsiAcceptReq, TsiConnectReq, TsiListenReq, VsockPacket};
use super::proxy::{AsRawFd, OwnedFd, Proxy, ProxyError, ProxyStatus, ProxyUpdate, RawFd, RecvPkt};
use super::send_queue::SendQueue;

#[cfg(windows)]
use utils::epoll::Epoll;
use utils::epoll::EventSet;
use vm_memory::GuestMemoryMmap;

#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as sys;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as sys;

#[cfg(unix)]
const READ_EVENTS: EventSet = EventSet::IN;
#[cfg(windows)]
use windows::READ_EVENTS;

#[cfg(unix)]
const WRITE_EVENTS: EventSet = EventSet::OUT;
#[cfg(windows)]
const WRITE_EVENTS: EventSet = EventSet::OUT.union(EventSet::HANG_UP);

/// geckon: the guest listens for docker commands here.
#[cfg(target_os = "macos")]
const DOCKER: u32 = 2375;

const SHUTDOWN_MASK: u32 = uapi::VSOCK_FLAGS_SHUTDOWN_RCV | uapi::VSOCK_FLAGS_SHUTDOWN_SEND;

// Fields are marked pub(crate) so the OS submodules can access them
pub struct UnixProxy {
    pub(crate) id: u64,
    pub(crate) cid: u64,
    pub(crate) fd: OwnedFd,
    pub status: ProxyStatus,
    pub(crate) mem: GuestMemoryMmap,
    pub(crate) queue: Arc<Mutex<VirtQueue>>,
    pub(crate) rxq: Arc<Mutex<MuxerRxQ>>,
    pub(crate) path: PathBuf,
    pub(crate) peer_port: u32,
    pub(crate) local_port: u32,
    pub(crate) peer_shutdown: u32,
    pub(crate) host_read_closed: bool,
    send_queue: SendQueue,
    /// The guest shut down its send side while the queue still had data.
    #[cfg(unix)]
    pub(crate) shutdown_write_pending: bool,
    pub(crate) peer_fwd_cnt: Wrapping<u32>,
    pub(crate) peer_buf_alloc: u32,
    pub(crate) tx_cnt: Wrapping<u32>,
    #[cfg(unix)]
    pub(crate) last_tx_cnt_sent: Wrapping<u32>,
    pub(crate) push_cnt: Wrapping<u32>,
    pub(crate) rx_cnt: Wrapping<u32>,
    rx_starved: bool,
    /// geckon: this connection carries a docker command, and somebody waits for its end.
    #[cfg(target_os = "macos")]
    pub(crate) command: Cell<bool>,
    /// geckon: the first message of a connection may bring the socket of a program, see unix::take_over().
    #[cfg(target_os = "macos")]
    first: Cell<bool>,
    #[cfg(target_os = "macos")]
    brought: Cell<Option<OwnedFd>>,
    #[cfg(target_os = "macos")]
    relay: Option<Relay>,
}

/// geckon: the connection to geckon that has brought the socket of a program. It ends together with the talk.
#[cfg(target_os = "macos")]
struct Relay {
    socket: OwnedFd,
    told: Cell<u64>,
}

#[cfg(target_os = "macos")]
impl Relay {
    /// Somebody still types. geckon does not put a container to sleep within half a second after that, and wakes one that
    /// sleeps, so it may miss a word only if it has just heard of another one.
    fn tell(&self) {
        let now = crate::group::now();
        if now - self.told.get() >= 100_000_000 {
            self.told.set(now);
            let (socket, word) = (self.socket.as_raw_fd(), b"\n");
            unsafe { libc::send(socket, word.as_ptr().cast(), 1, libc::MSG_DONTWAIT) };
        }
    }
}

/// geckon: whoever starts, runs or builds something waits for its end, and that is a POST. Who looks at lists, logs and
/// events asks with GET, all day long if need be. Anything else continues the last request or is a line for a program in
/// a container.
#[cfg(target_os = "macos")]
fn commands(before: bool, data: &[u8]) -> bool {
    let other = [&b"GET "[..], b"HEAD ", b"PUT ", b"DELETE "].iter().any(|method| data.starts_with(method));
    data.starts_with(b"POST ") || before && !other
}

impl UnixProxy {
    /// geckon: this has come from the Mac.
    #[cfg(target_os = "macos")]
    pub(crate) fn heard(&self, data: &[u8]) {
        self.command.set(self.peer_port == DOCKER && commands(self.command.get(), data));
        self.goes_on();
        if let Some(relay) = &self.relay {
            relay.tell();
        }
    }

    /// geckon: a word of a docker command, in either direction.
    #[cfg(target_os = "macos")]
    pub(crate) fn goes_on(&self) {
        if self.command.get() {
            crate::due::command();
        }
    }

    fn has_pending_tx(&self) -> bool {
        !self.send_queue.is_empty()
    }

    fn event_interest(&self) -> EventSet {
        let mut events = EventSet::empty();
        let receive_open = !self.host_read_closed;
        #[cfg(unix)]
        let receive_open = receive_open && self.peer_shutdown != SHUTDOWN_MASK;
        #[cfg(windows)]
        let receive_open = receive_open && self.peer_shutdown & uapi::VSOCK_FLAGS_SHUTDOWN_RCV == 0;
        if self.status == ProxyStatus::Connected && receive_open && !self.rx_starved {
            events |= READ_EVENTS;
        }
        if self.has_pending_tx() {
            events |= WRITE_EVENTS;
        }
        events
    }

    fn polling_change(&self, previous: EventSet) -> Option<(u64, RawFd, EventSet)> {
        let events = self.event_interest();
        (events != previous).then(|| (self.id, self.as_raw_fd(), events))
    }

    fn close(&mut self) -> ProxyUpdate {
        self.send_queue.clear();
        self.push_reset();
        ProxyUpdate {
            signal_queue: true,
            ..self.reset()
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: u64,
        cid: u64,
        local_port: u32,
        mem: GuestMemoryMmap,
        queue: Arc<Mutex<VirtQueue>>,
        rxq: Arc<Mutex<MuxerRxQ>>,
        path: PathBuf,
    ) -> Result<Self, ProxyError> {
        let fd = sys::create_socket(id)?;
        let send_budget = rxq.lock().unwrap().send_budget.clone();
        Ok(UnixProxy {
            id,
            cid,
            fd,
            status: ProxyStatus::Idle,
            mem,
            queue,
            rxq,
            path,
            peer_port: 0,
            local_port,
            peer_shutdown: 0,
            host_read_closed: false,
            send_queue: SendQueue::new(defs::CONN_TX_BUF_SIZE, send_budget),
            #[cfg(unix)]
            shutdown_write_pending: false,
            peer_fwd_cnt: Wrapping(0),
            peer_buf_alloc: 0,
            tx_cnt: Wrapping(0),
            #[cfg(unix)]
            last_tx_cnt_sent: Wrapping(0),
            push_cnt: Wrapping(0),
            rx_cnt: Wrapping(0),
            rx_starved: false,
            #[cfg(target_os = "macos")]
            command: Cell::new(false),
            #[cfg(target_os = "macos")]
            first: Cell::new(true),
            #[cfg(target_os = "macos")]
            brought: Cell::new(None),
            #[cfg(target_os = "macos")]
            relay: None,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_reverse(
        id: u64,
        cid: u64,
        local_port: u32,
        peer_port: u32,
        fd: OwnedFd,
        mem: GuestMemoryMmap,
        queue: Arc<Mutex<VirtQueue>>,
        rxq: Arc<Mutex<MuxerRxQ>>,
    ) -> Self {
        debug!("new_reverse: id={id} local_port={local_port} peer_port={peer_port}");
        let send_budget = rxq.lock().unwrap().send_budget.clone();
        UnixProxy {
            id,
            cid,
            local_port,
            peer_port,
            peer_shutdown: 0,
            host_read_closed: false,
            send_queue: SendQueue::new(defs::CONN_TX_BUF_SIZE, send_budget),
            #[cfg(unix)]
            shutdown_write_pending: false,
            fd,
            status: ProxyStatus::ReverseInit,
            mem,
            queue,
            rxq,
            rx_cnt: Wrapping(0),
            rx_starved: false,
            tx_cnt: Wrapping(0),
            #[cfg(unix)]
            last_tx_cnt_sent: Wrapping(0),
            peer_buf_alloc: 0,
            peer_fwd_cnt: Wrapping(0),
            push_cnt: Wrapping(0),
            path: Default::default(),
            #[cfg(target_os = "macos")]
            command: Cell::new(false),
            #[cfg(target_os = "macos")]
            first: Cell::new(true),
            #[cfg(target_os = "macos")]
            brought: Cell::new(None),
            #[cfg(target_os = "macos")]
            relay: None,
        }
    }

    pub(crate) fn push_reset(&self) {
        debug!(
            "push_reset: id: {}, peer_port: {}, local_port: {}",
            self.id, self.peer_port, self.local_port
        );

        let rx = MuxerRx::Reset {
            local_port: self.local_port,
            peer_port: self.peer_port,
        };

        push_packet(self.cid, rx, &self.rxq, &self.queue, &self.mem);
    }

    pub(crate) fn push_op_response(&self) {
        let rx = MuxerRx::OpResponse {
            local_port: self.local_port,
            peer_port: self.peer_port,
        };
        push_packet(self.cid, rx, &self.rxq, &self.queue, &self.mem);
    }

    pub(crate) fn connect_mapped(&mut self, pkt: &VsockPacket) -> ProxyUpdate {
        self.peer_buf_alloc = pkt.buf_alloc();
        self.peer_fwd_cnt = Wrapping(pkt.fwd_cnt());
        self.local_port = pkt.dst_port();
        self.peer_port = pkt.src_port();
        sys::do_connect(self)
    }

    pub(crate) fn peer_avail_credit(&self) -> usize {
        (Wrapping(self.peer_buf_alloc) - (self.rx_cnt - self.peer_fwd_cnt)).0 as usize
    }

    #[cfg(target_os = "macos")]
    pub fn recv_pkt(&mut self) -> (bool, bool) {
        if self.event_interest().contains(EventSet::IN) && sys::recv_many(self) {
            return (true, false);
        }
        self.recv_ready()
    }

    #[cfg(not(target_os = "macos"))]
    pub fn recv_pkt(&mut self) -> (bool, bool) {
        self.recv_ready()
    }

    fn recv_ready(&mut self) -> (bool, bool) {
        let mut have_used = false;
        let mut wait_credit = false;
        let mut queue = self.queue.lock().unwrap();

        while !self.host_read_closed {
            let Some(head) = queue.pop(&self.mem) else {
                self.rx_starved = true;
                break;
            };
            // A head that cannot hold a packet is returned to the guest empty
            // instead of being parked at the queue head, where a readable host
            // socket would trip the event loop forever.
            let mut bad_buffer = false;
            let len = match VsockPacket::from_rx_virtq_head(&head) {
                Ok(mut pkt) => match sys::recv_to_pkt(self, &mut pkt) {
                    Ok(RecvPkt::WaitForCredit) => {
                        wait_credit = true;
                        0
                    }
                    Ok(RecvPkt::Read(cnt)) => {
                        self.rx_cnt += Wrapping(cnt as u32);
                        self.init_data_pkt(&mut pkt);
                        pkt.set_len(cnt as u32);
                        pkt.finish_rx().unwrap_or(0) as usize
                    }
                    // The host side stopped writing, but it may still read the
                    // guest's reply: send a send-only shutdown, ordered after
                    // the data already pushed, instead of a reset.
                    Ok(RecvPkt::Close) => {
                        self.host_read_closed = true;
                        self.init_data_pkt(&mut pkt);
                        pkt.set_op(uapi::VSOCK_OP_SHUTDOWN)
                            .set_flags(uapi::VSOCK_FLAGS_SHUTDOWN_SEND)
                            .set_len(0);
                        pkt.finish_rx().unwrap_or(0) as usize
                    }
                    Ok(RecvPkt::Error) => 0,
                    Err(e) => {
                        debug!("recv_pkt: socket error: {e}");
                        self.status = ProxyStatus::Closed;
                        0
                    }
                    Ok(RecvPkt::BadBuffer) => {
                        bad_buffer = true;
                        0
                    }
                },
                Err(e) => {
                    debug!("recv_pkt: RX queue error: {e:?}");
                    bad_buffer = true;
                    0
                }
            };

            if bad_buffer {
                wait_credit = true;
                have_used = true;
                if let Err(e) = queue.add_used(&self.mem, head.index, 0) {
                    error!("failed to add used elements to the queue: {e:?}");
                }
                continue;
            }

            if len == 0 {
                queue.undo_pop();
                break;
            } else {
                have_used = true;
                self.push_cnt += Wrapping(len as u32);
                debug!(
                    "recv_pkt: pushing packet with {} bytes, push_cnt={}",
                    len, self.push_cnt
                );
                if let Err(e) = queue.add_used(&self.mem, head.index, len as u32) {
                    error!("failed to add used elements to the queue: {e:?}");
                }
            }
        }

        debug!("recv_pkt: have_used={have_used}");
        (have_used, wait_credit)
    }

    pub(crate) fn init_data_pkt(&self, pkt: &mut VsockPacket) {
        debug!(
            "init_data_pkt: id={}, local_port={}, peer_port={}",
            self.id, self.local_port, self.peer_port
        );

        pkt.set_op(uapi::VSOCK_OP_RW)
            .set_src_cid(uapi::VSOCK_HOST_CID)
            .set_dst_cid(self.cid)
            .set_src_port(self.local_port)
            .set_dst_port(self.peer_port)
            .set_type(uapi::VSOCK_TYPE_STREAM)
            .set_buf_alloc(defs::CONN_TX_BUF_SIZE as u32)
            .set_fwd_cnt(self.tx_cnt.0);
    }
}

impl Proxy for UnixProxy {
    fn id(&self) -> u64 {
        self.id
    }

    fn status(&self) -> ProxyStatus {
        self.status
    }

    fn connect(
        &mut self,
        pkt: &VsockPacket,
        _req: TsiConnectReq,
        #[cfg(windows)] _epoll: &Epoll,
        #[cfg(windows)] _poll_token: u64,
    ) -> ProxyUpdate {
        self.connect_mapped(pkt)
    }

    fn confirm_connect(&mut self, pkt: &VsockPacket) -> Option<ProxyUpdate> {
        sys::confirm_connect(self, pkt)
    }

    fn getname(&mut self, _pkt: &VsockPacket, _peer: bool) {
        todo!();
    }

    fn sendmsg(&mut self, pkt: &VsockPacket) -> ProxyUpdate {
        if self.status == ProxyStatus::Closed {
            return ProxyUpdate::default();
        }
        // geckon: the header of a data packet also says how much the guest has read. Linux counts it
        // as told and does not repeat it in a credit update.
        let credit = self.update_peer_credit(pkt);
        let update = sys::sendmsg(self, pkt);
        ProxyUpdate {
            polling: update.polling.or(credit.polling),
            ..update
        }
    }

    fn listen(
        &mut self,
        _pkt: &VsockPacket,
        _req: TsiListenReq,
        _host_port_map: &Option<HashMap<u16, u16>>,
    ) -> ProxyUpdate {
        todo!();
    }

    fn accept(&mut self, _req: TsiAcceptReq) -> ProxyUpdate {
        todo!();
    }

    fn update_peer_credit(&mut self, pkt: &VsockPacket) -> ProxyUpdate {
        self.peer_buf_alloc = pkt.buf_alloc();
        // geckon: two guest threads may send their packets in the wrong order. An older count must not
        // take the credit back: the subtraction in peer_avail_credit() would wrap around.
        let read = Wrapping(pkt.fwd_cnt());
        if (read - self.peer_fwd_cnt).0 <= u32::MAX / 2 {
            self.peer_fwd_cnt = read;
        }

        if self.host_read_closed
            || self.status != ProxyStatus::WaitingCreditUpdate
            || self.peer_avail_credit() == 0
        {
            return ProxyUpdate::default();
        }

        let previous = self.event_interest();
        self.status = ProxyStatus::Connected;
        ProxyUpdate {
            polling: self.polling_change(previous),
            ..Default::default()
        }
    }

    fn push_op_request(&self) -> bool {
        sys::push_op_request(self)
    }

    fn process_op_response(&mut self, pkt: &VsockPacket) -> ProxyUpdate {
        if self.status == ProxyStatus::Closed {
            return ProxyUpdate::default();
        }
        sys::process_op_response(self, pkt)
    }

    fn enqueue_accept(&mut self) {
        todo!();
    }

    fn shutdown(&mut self, pkt: &VsockPacket) -> ProxyUpdate {
        let shutdown = pkt.flags() & SHUTDOWN_MASK;
        if shutdown == 0 || self.peer_shutdown == SHUTDOWN_MASK {
            return ProxyUpdate::default();
        }

        // geckon: this header, too, tells how much the guest has read, and the guest won't repeat it.
        let credit = self.update_peer_credit(pkt);
        let previous = self.event_interest();
        self.peer_shutdown |= shutdown;
        sys::do_shutdown(self, pkt);

        if self.peer_shutdown == SHUTDOWN_MASK && !self.has_pending_tx() {
            return self.close();
        }
        ProxyUpdate {
            polling: self.polling_change(previous).or(credit.polling),
            ..Default::default()
        }
    }

    fn release(&mut self) -> ProxyUpdate {
        sys::release(self)
    }

    fn reset(&mut self) -> ProxyUpdate {
        // geckon: a guest that has closed its socket waits 8 seconds for our answer and then resets the
        // connection (VSOCK_CLOSE_TIMEOUT). It has nothing to add, but the reader on the host may just be
        // slow. It gets the rest, as from any closed socket; if it leaves, the write fails and we close.
        if self.peer_shutdown == SHUTDOWN_MASK && self.has_pending_tx() {
            return ProxyUpdate::default();
        }
        let update = self.release();
        self.status = ProxyStatus::Closed;
        ProxyUpdate {
            polling: Some((self.id, self.as_raw_fd(), EventSet::empty())),
            ..update
        }
    }

    fn process_event(&mut self, evset: EventSet) -> ProxyUpdate {
        if self.status == ProxyStatus::Closed {
            return ProxyUpdate::default();
        }
        sys::process_event(self, evset)
    }

    fn resume_rx(&mut self) -> Option<(u64, RawFd, EventSet)> {
        let previous = self.event_interest();
        self.rx_starved = false;
        self.polling_change(previous)
    }
}

impl AsRawFd for UnixProxy {
    fn as_raw_fd(&self) -> RawFd {
        sys::as_raw_fd(self)
    }
}

pub struct UnixAcceptorProxy {
    id: u64,
    fd: OwnedFd,
    peer_port: u32,
    #[cfg(unix)]
    path: PathBuf,
    #[cfg(unix)]
    identity: (u64, u64),
}

impl UnixAcceptorProxy {
    pub fn new(id: u64, path: &Path, peer_port: u32) -> Result<Self, ProxyError> {
        sys::new_acceptor_proxy(id, path, peer_port)
    }
}

impl Proxy for UnixAcceptorProxy {
    fn id(&self) -> u64 {
        self.id
    }
    fn status(&self) -> ProxyStatus {
        ProxyStatus::WaitingOnAccept
    }
    fn connect(
        &mut self,
        _: &VsockPacket,
        _: TsiConnectReq,
        #[cfg(windows)] _: &Epoll,
        #[cfg(windows)] _: u64,
    ) -> ProxyUpdate {
        unreachable!()
    }
    fn getname(&mut self, _: &VsockPacket, _: bool) {
        unreachable!()
    }
    fn sendmsg(&mut self, _: &VsockPacket) -> ProxyUpdate {
        unreachable!()
    }
    fn listen(
        &mut self,
        _: &VsockPacket,
        _: TsiListenReq,
        _: &Option<HashMap<u16, u16>>,
    ) -> ProxyUpdate {
        unreachable!()
    }
    fn accept(&mut self, _: TsiAcceptReq) -> ProxyUpdate {
        unreachable!()
    }
    fn update_peer_credit(&mut self, _: &VsockPacket) -> ProxyUpdate {
        unreachable!()
    }
    fn process_op_response(&mut self, _: &VsockPacket) -> ProxyUpdate {
        unreachable!()
    }
    fn release(&mut self) -> ProxyUpdate {
        unreachable!()
    }
    fn process_event(&mut self, evset: EventSet) -> ProxyUpdate {
        sys::process_acceptor_event(self, evset)
    }
}

impl AsRawFd for UnixAcceptorProxy {
    fn as_raw_fd(&self) -> RawFd {
        sys::as_raw_acceptor_fd(self)
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use crate::due::tests::{alone, runs};
    use vm_memory::GuestAddress;

    /// Somebody waits for the end of a POST, and nobody waits for a log or for events.
    #[test]
    fn docker_commands() {
        let _alone = alone();
        let proxy = |port: u32| {
            let (socket, _) = std::os::unix::net::UnixStream::pair().unwrap();
            UnixProxy::new_reverse(
                1,
                3,
                1,
                port,
                socket.into(),
                GuestMemoryMmap::from_ranges(&[(GuestAddress(0), 0x1000)]).unwrap(),
                Arc::new(Mutex::new(VirtQueue::new(256))),
                Arc::new(Mutex::new(MuxerRxQ::new())),
            )
        };
        let (docker, ssh) = (proxy(DOCKER), proxy(22));
        ssh.heard(b"POST /");
        docker.heard(b"GET /v1.51/events HTTP/1.1");
        docker.goes_on();
        assert!(!ssh.command.get() && !runs());
        docker.heard(b"POST /v1.51/containers/create HTTP/1.1");
        assert!(runs());
        for (data, command) in [
            ("HEAD /_ping HTTP/1.1", false),
            ("POST /v1.51/containers/web/attach?stream=1 HTTP/1.1", true),
            ("a line for the program", true),
            ("GET /v1.51/containers/web/logs?follow=1 HTTP/1.1", false),
            ("the rest of the request", false),
            ("POST /v1.51/exec/1/start HTTP/1.1", true),
            ("DELETE /v1.51/containers/web HTTP/1.1", false),
        ] {
            docker.heard(data.as_bytes());
            assert_eq!(docker.command.get(), command, "{data}");
        }
    }
}
