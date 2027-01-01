//! How connections begin: a call from Linux, a client of a container port, and one that has come by name.

use super::*;

/// After this long we ask macOS for a port again if none was free. Linux would repeat the SYN only after a second.
pub(super) const AGAIN: Duration = Duration::from_millis(70);
/// If it has not repeated even by then, the program that waited has changed its mind.
pub(super) const SILENT: Duration = Duration::from_millis(1300);

/// The Mac is out of ports, memory or files for a while.
pub(super) const LACK: [i32; 6] = [libc::EADDRNOTAVAIL, libc::EAGAIN, libc::ENOBUFS, libc::ENOMEM, libc::EMFILE, libc::ENFILE];

impl Net {
    /// Linux opens a connection.
    pub(super) fn call(&mut self, flow: Flow, seq: u32, header: &[u8], window: usize) {
        let mut syn = Syn { flow, seq, header: header.to_vec(), window, since: Instant::now(), silent: SILENT };
        if let Some(old) = self.short.iter_mut().find(|old| old.flow == flow) {
            syn.silent = SILENT.max((syn.since - old.since) * 5 / 2); // the next gap may be twice as long
            *old = syn;
        } else if self.short.len() < MANY {
            self.short.push_back(syn);
            if self.short.len() == 1 {
                self.redial();
            }
        }
    }

    /// Opens connections in turn while the Mac has ports and memory. A failure is expensive: macOS goes through all the
    /// ports and lets nobody connect meanwhile. So after the first one we wait.
    pub(super) fn redial(&mut self) {
        while let Some(syn) = self.short.pop_front() {
            if syn.since.elapsed() < syn.silent && !self.connect(&syn) {
                self.short.push_front(syn);
                return self.check_by(Instant::now() + AGAIN);
            }
        }
    }

    /// Returns false if the Mac lacks something (LACK). It is too early to refuse the container because of this.
    pub(super) fn connect(&mut self, syn: &Syn) -> bool {
        let &Syn { flow, seq, window, .. } = syn;
        let expected = seq.wrapping_add(1);
        let target = match *flow.1.ip() {
            // For port 0 macOS gives the same answer as when it has run out of ports.
            _ if flow.1.port() == 0 => None,
            HOST => Some(SocketAddr::new(Ipv4Addr::LOCALHOST.into(), flow.1.port())),
            GATEWAY => self.dns.filter(|_| flow.1.port() == 53),
            _ => Some(flow.1.into()),
        };
        let through = |target: &SocketAddr| proxy::open(target).map(|socket| socket.map_err(|error| error.raw_os_error().unwrap_or(0)));
        let socket = match target.map(|target| through(&target).unwrap_or_else(|| dial(&target))) {
            Some(Ok(socket)) => socket,
            // No room at the proxy. Linux repeats the SYN in a second; in the queue it would hold up all the others too.
            Some(Err(proxy::BUSY)) => return true,
            Some(Err(error)) if LACK.contains(&error) => return false,
            _ => {
                self.reject(flow, 0, expected);
                return true;
            }
        };
        let id = self.add(socket, flow, Stage::Connecting);
        let tcp = self.tcp.get_mut(&id).unwrap();
        (tcp.start, tcp.expected) = (seq, expected);
        tcp.window = window;
        tcp.options(&syn.header);
        watch(self.events, tcp.socket.as_raw_fd(), libc::EVFILT_WRITE, libc::EV_ONESHOT, id);
        true
    }

    pub(super) fn add(&mut self, socket: OwnedFd, flow: Flow, stage: Stage) -> u64 {
        self.last_id += 1;
        let id = self.last_id;
        self.flows.insert(flow, id);
        let tcp = Tcp {
            socket: Arc::new(socket),
            flow,
            published: false,
            peer: None,
            talk: None,
            stage,
            greeted: false,
            mss: 536,
            scale: 0,
            queued: false,
            start: 0,
            expected: 0,
            later: Vec::new(),
            batch: Batch::default(),
            backlog: VecDeque::new(),
            writing: 0,
            blocked: false,
            ack: false,
            edge: 0,
            readable: false,
            reading: false,
            filling: false,
            buffer: Ring::default(),
            first: (id as u32).wrapping_mul(0x9e37_79b9),
            sent: 0,
            highest: 0,
            farthest: 0,
            counted: 0,
            window: 0,
            probe: false,
            repeats: 0,
            tries: 0,
            since: Instant::now(),
            bulk: false,
            recent: false,
            fed: false,
            lent: 0,
            guest_done: false,
            shut: false,
            ending: false,
            socket_done: false,
            broken: None,
            fin_sent: false,
            ended: false,
            fin_received: false,
            aborted: false,
            left: 0,
            cut: None,
            asked: None,
            web: None,
            said: Default::default(),
            share: None,
            passed: 0,
            tight: 0,
            delay: 0,
            vouched: None,
            seen: 0,
            look: Instant::now() + STILL,
            looks: 0,
            unsaid: false,
        };
        self.tcp.insert(id, tcp);
        self.check_by(Instant::now() + STILL);
        id
    }

    /// Introduces to Linux the clients that Door has let in. Returns true if it has not reached all of them.
    pub(super) fn welcome(&mut self) -> bool {
        for _ in 0..FRAMES {
            let (id, socket, peer) = match self.door.news.try_recv() {
                Ok(News::Client(id, socket, peer)) => (id, socket, peer),
                Ok(News::Closed(message)) => {
                    self.report(&message);
                    continue;
                }
                Err(_) => return false,
            };
            let Some(&(to, lan)) = self.listeners.get(&id) else { continue }; // the port is being closed
            // Ports below 1024 listen on all addresses even when the network must not see them.
            let neighbour = !own(peer);
            if neighbour && (!lan || !near(peer) || !self.make_room(peer)) {
                continue; // this is a reset: sever has been called
            }
            match neighbour {
                true => ask(socket.as_raw_fd()),
                false => prepare(&socket, true),
            }
            if let Some(waiting) = self.held.get_mut(&to.port()) {
                waiting.push((to, socket.into(), Instant::now()));
                self.touch(to);
            } else {
                self.invite(socket.into(), to, GATEWAY);
            }
        }
        true
    }

    /// How many connections the neighbors in the network have. Those waiting for a project to wake count too, briefly.
    pub(super) fn neighbours(&self) -> usize {
        self.held.values().map(Vec::len).sum::<usize>() + self.tcp.values().filter(|tcp| tcp.peer.is_some()).count()
    }

    /// Whether there is room for one more neighbor. One may take all the places, but once they run out, it gives up
    /// everything over a half to others: we reset what it opened last.
    fn make_room(&mut self, peer: IpAddr) -> bool {
        if self.neighbours() < CROWD {
            return true;
        }
        let mut all: HashMap<IpAddr, (usize, u64)> = HashMap::new();
        for (&id, tcp) in &self.tcp {
            if let Some(peer) = tcp.peer {
                let (count, last) = all.entry(peer).or_default();
                (*count, *last) = (*count + 1, id.max(*last));
            }
        }
        all.remove(&peer.to_canonical());
        let greedy = all.into_values().find(|&(count, _)| count > CROWD / 2);
        greedy.inspect(|&(_, last)| self.reset(last)).is_some()
    }

    /// Hands over to the project everyone who waited for it to wake.
    pub(super) fn let_in(&mut self, port: u16) {
        for (to, socket, _) in self.held.remove(&port).into_iter().flatten() {
            self.invite(socket, to, GATEWAY);
        }
    }

    /// Connects a client from the Mac to a port in Linux.
    pub(super) fn invite(&mut self, socket: OwnedFd, to: SocketAddrV4, from: Ipv4Addr) {
        arrived(true);
        let socket = TcpStream::from(socket);
        let peer = socket.peer_addr().ok().map(|peer| peer.ip().to_canonical()).filter(|&peer| !own(peer));
        let Some(from) = self.free_port(to, from) else { return sever(&socket) };
        let id = self.add(socket.into(), (to, from), Stage::Greeting);
        let tcp = self.tcp.get_mut(&id).unwrap();
        (tcp.published, tcp.peer) = (true, peer);
        tcp.talk = (*from.ip() == VISITOR).then(Box::default);
        watch(self.events, tcp.socket.as_raw_fd(), libc::EVFILT_READ, libc::EV_CLEAR, id);
        if peer.is_some() {
            tcp.delay = delay(&tcp.socket).max(25); // nearby, data waits for us, not for the wire
            self.allot(id);
        } else {
            due::asks(id, port_id(to));
        }
        self.wake(id);
        self.touch(to);
    }

    /// Gives a neighbor its share, or enlarges it if there is one.
    pub(super) fn allot(&mut self, id: u64) {
        let size = share(self.tcp[&id].share, self.tcp.values().filter_map(|tcp| tcp.share));
        let tcp = self.tcp.get_mut(&id).unwrap();
        tcp.share = Some(size);
        resize(&tcp.socket, size, size);
    }

    /// The port under which Linux will see a client from the Mac. None: all are taken.
    pub(super) fn free_port(&mut self, to: SocketAddrV4, from: Ipv4Addr) -> Option<SocketAddrV4> {
        (1023..=65535).find_map(|_| {
            self.last_port = if self.last_port < 1024 { 65535 } else { self.last_port - 1 };
            let address = SocketAddrV4::new(from, self.last_port);
            let free = !self.flows.contains_key(&(to, address)) && !self.clients.contains_key(&self.last_port);
            free.then_some(address)
        })
    }

    /// A socket event.
    pub(super) fn ready(&mut self, id: u64, event: &libc::kevent64_s) {
        let Some(tcp) = self.tcp.get_mut(&id) else { return self.udp_ready(id, event.data as usize) };
        tcp.unsaid = false;
        if event.filter == libc::EVFILT_READ {
            tcp.readable = true;
            tcp.ending |= event.flags & libc::EV_EOF != 0;
        } else if tcp.stage == Stage::Connecting {
            arrived(*tcp.flow.1.ip() == HOST);
            let socket = tcp.socket.as_raw_fd();
            if let Some(error) = socket_error(socket) {
                let (flow, expected) = (tcp.flow, tcp.expected);
                // Development servers often listen only on ::1.
                let v6 = SocketAddr::new(Ipv6Addr::LOCALHOST.into(), flow.1.port());
                if error == libc::ECONNREFUSED
                    && *flow.1.ip() == HOST
                    && !is_v6(socket)
                    && let Ok(socket) = dial(&v6)
                {
                    watch(self.events, socket.as_raw_fd(), libc::EVFILT_WRITE, libc::EV_ONESHOT, id);
                    tcp.socket = Arc::new(socket);
                    return;
                }
                self.close(id, false);
                return self.reject(flow, 0, expected);
            }
            tcp.stage = Stage::Greeting;
            tcp.since = Instant::now();
            watch(self.events, socket, libc::EVFILT_READ, libc::EV_CLEAR, id);
        } else {
            tcp.blocked = false;
        }
        self.wake(id);
    }

    /// A command from the background process: what to do, the port and, if needed, a socket.
    pub(super) fn command(&mut self) {
        while let Some(control) = &self.control {
            let mut message = [0u8; 4];
            let mut space = [0u64; 4];
            let mut part = iovec { iov_base: message.as_mut_ptr().cast(), iov_len: message.len() };
            // SAFETY: `header` points to `part` and `space`, they live longer than the call. Room for control data is
            // aligned to 8 bytes and ample for one descriptor. We take it if macOS put it there, one OwnedFd owns it.
            let (size, socket) = unsafe {
                let mut header: libc::msghdr = zeroed();
                (header.msg_iov, header.msg_iovlen) = (&mut part, 1);
                (header.msg_control, header.msg_controllen) = (space.as_mut_ptr().cast(), size_of_val(&space) as _);
                let size = libc::recvmsg(control.as_raw_fd(), &mut header, libc::MSG_DONTWAIT);
                let extra = libc::CMSG_FIRSTHDR(&header);
                let fd = (size > 0 && !extra.is_null() && (*extra).cmsg_type == libc::SCM_RIGHTS)
                    .then(|| OwnedFd::from_raw_fd(libc::CMSG_DATA(extra).cast::<RawFd>().read_unaligned()));
                (size, fd)
            };
            if size == 0 {
                self.control = None; // the background process has ended
            }
            if size != 4 {
                return;
            }
            let port = be16(&message[2..]);
            let to = SocketAddrV4::new(if message[0] & LOCAL == 0 { GUEST } else { Ipv4Addr::LOCALHOST }, port);
            match (message[0] & !LOCAL, socket) {
                (OPEN_TCP | OPEN_LAN, Some(socket)) => {
                    let lan = message[0] == OPEN_LAN;
                    prepare(&socket, !lan); // connections inherit these settings
                    mark(port, true);
                    self.last_id += 1;
                    self.listeners.insert(self.last_id, (to, lan));
                    self.door.open(self.last_id, socket.into());
                }
                (CLOSE_TCP, _) => {
                    let closed = self.listeners.extract_if(|_, (open, _)| open.port() == port);
                    let closed = closed.map(|(id, _)| id).collect();
                    self.held.remove(&port);
                    mark(port, false);
                    self.door.close(closed, message);
                }
                (HOLD_TCP, _) => _ = self.held.entry(port).or_default(),
                (LET_TCP, _) => self.let_in(port),
                (JOIN, socket) => {
                    let mut address = [0; 4]; // the message is sent whole, there will be no waiting
                    let _ = self.control.as_ref().map(|mut control| control.read_exact(&mut address));
                    self.report(&message);
                    if let Some(socket) = socket {
                        sever(&socket);
                        prepare(&socket, true);
                        self.invite(socket, SocketAddrV4::new(address.into(), port), VISITOR);
                    }
                }
                (OPEN_UDP, Some(socket)) => {
                    let socket = UdpSocket::from(socket);
                    let _ = socket.set_nonblocking(true);
                    self.last_id += 1;
                    watch(self.events, socket.as_raw_fd(), libc::EVFILT_READ, 0, self.last_id);
                    self.published.insert(port, (self.last_id, to, socket));
                }
                (CLOSE_UDP, _) => {
                    self.published.remove(&port);
                    self.report(&message);
                }
                _ => {}
            }
        }
    }

    /// Reports that a port is in use: this is how projects know when to fall asleep and when to wake up.
    pub(super) fn touch(&mut self, to: SocketAddrV4) {
        if let Some((_, again)) = self.touched.get_mut(&to) {
            *again = true;
        } else {
            self.touched.insert(to, (Instant::now(), false));
            match *to.ip() {
                GUEST | Ipv4Addr::LOCALHOST => self.report(&message(USED, to)[..4]),
                _ => self.report(&message(VISITED, to)),
            }
        }
        soon(&mut self.check);
    }

    fn report(&mut self, message: &[u8]) {
        if let Some(control) = &mut self.control {
            let _ = control.write_all(message);
        }
    }
}
