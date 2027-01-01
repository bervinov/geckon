//! UDP, ping and DNS over TCP.

use super::*;

/// How long we keep a connection on which nothing is asked.
const SILENT_DNS: Duration = Duration::from_secs(60);

impl Net {
    pub(super) fn datagram(&mut self, to: Ipv4Addr, from: u16, port: u16, data: &[u8]) {
        if to == GATEWAY && port == 53 {
            // The Mac's own name is asked for most often, and on an overloaded Mac a new thread does not start at once.
            let answer = match self.lines.answer(data) {
                None if dns::known(data) => dns::answer(data, dns::udp_limit(data)).map(|(answer, _)| answer),
                answer => answer,
            };
            if let Some(answer) = answer {
                return self.send_udp(SocketAddrV4::new(GATEWAY, 53), SocketAddrV4::new(GUEST, from), &answer);
            }
            let (query, answers, events) = (data.to_vec(), self.answers.0.clone(), self.events);
            return self.questions.ask(Box::new(move || {
                if let Some((answer, line)) = dns::answer(&query, dns::udp_limit(&query)) {
                    let _ = answers.send((from, answer, line.map(|line| (query, line))));
                    trigger(events, ANSWER);
                }
            }));
        }
        if to == GATEWAY {
            if let Some(client) = self.clients.get_mut(&port)
                && let Some((.., socket)) = self.published.get(&client.port)
                && client.port == from
            {
                client.used = Instant::now();
                let _ = socket.send_to(data, client.address);
            }
            return;
        }
        if to.is_multicast() || to.is_broadcast() || port == 0 {
            return;
        }
        let id = match self.udp_ports.get(&from) {
            Some(&id) => id,
            None => {
                let Ok(socket) = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) else { return };
                let _ = socket.set_nonblocking(true);
                option(socket.as_raw_fd(), libc::SOL_SOCKET, libc::SO_SNDBUF, &(256i32 << 10));
                option(socket.as_raw_fd(), libc::SOL_SOCKET, libc::SO_RCVBUF, &(1i32 << 20));
                self.last_id += 1;
                watch(self.events, socket.as_raw_fd(), libc::EVFILT_READ, 0, self.last_id);
                self.udp.insert(self.last_id, Udp { socket, port: from, asked: HashMap::new() });
                self.udp_ports.insert(from, self.last_id);
                self.last_id
            }
        };
        self.check.get_or_insert_with(|| Instant::now() + Duration::from_secs(10));
        let udp = self.udp.get_mut(&id).unwrap();
        let to = if to == HOST { Ipv4Addr::LOCALHOST } else { to };
        udp.asked.insert(to, Instant::now());
        let _ = udp.socket.send_to(data, (to, port));
    }

    /// Datagrams wait in the socket, `waiting` bytes altogether. If more come, the event repeats.
    pub(super) fn udp_ready(&mut self, id: u64, mut waiting: usize) {
        let mut data = take(&mut self.datagram);
        data.resize(65536, 0);
        for _ in 0..FRAMES {
            let size = if let Some(udp) = self.udp.get_mut(&id) {
                let Ok((size, SocketAddr::V4(from))) = udp.socket.recv_from(&mut data) else { break };
                // This socket is open on all addresses of the Mac, but only the one who was asked may answer. Otherwise
                // a neighbor in the network could reach through it a container port that nobody has opened to it.
                let Some(used) = udp.asked.get_mut(from.ip()) else { continue };
                *used = Instant::now();
                let port = udp.port;
                let ip = if from.ip().is_loopback() { HOST } else { *from.ip() };
                arrived(ip == HOST);
                self.send_udp(SocketAddrV4::new(ip, from.port()), SocketAddrV4::new(GUEST, port), &data[..size]);
                size
            } else {
                let Some((&port, (_, to, socket))) = self.published.iter().find(|(_, (own, ..))| *own == id) else { break };
                let to = *to;
                let Ok((size, address)) = socket.recv_from(&mut data) else { break };
                arrived(true);
                let known = self.clients.iter_mut().find(|(_, c)| c.address == address && c.port == port);
                let from = match known {
                    Some((&number, client)) => {
                        client.used = Instant::now();
                        SocketAddrV4::new(GATEWAY, number)
                    }
                    None => {
                        // A port visible from the network listens on all addresses.
                        let ip = address.ip();
                        if !own(ip) && (self.clients.len() >= 16 * CROWD || !near(ip)) {
                            continue;
                        }
                        let Some(from) = self.free_port(to, GATEWAY) else { continue };
                        self.clients.insert(from.port(), Client { port, address, used: Instant::now() });
                        from
                    }
                };
                self.check.get_or_insert_with(|| Instant::now() + Duration::from_secs(10));
                self.touch(to);
                self.send_udp(from, to, &data[..size]);
                size
            };
            waiting = waiting.saturating_sub(size);
            if waiting == 0 {
                break;
            }
        }
        self.datagram = data;
    }

    /// A datagram larger than an ordinary packet leaves whole, Linux will cut it into pieces if it has to.
    pub(super) fn send_udp(&mut self, from: SocketAddrV4, to: SocketAddrV4, data: &[u8]) {
        let length = (data.len() + 8) as u16;
        let mut head = ethernet(0x0800);
        sum_later(&mut head, 6);
        head.extend(ip_header(*from.ip(), *to.ip(), 17, length as usize, self.next_number()));
        let addresses = checksum(17 + length as u32, &head[IP + 12..IP + 20]);
        for value in [from.port(), to.port(), length, addresses] {
            head.extend(value.to_be_bytes());
        }
        self.emit(&head, [data, &[]]);
    }

    pub(super) fn echo(&mut self, to: Ipv4Addr, packet: &mut [u8]) {
        if packet.len() < 8 || packet[0] != 8 {
            return;
        }
        if to == GATEWAY || to == HOST {
            packet[0] = 0;
            return self.send_echo(to, packet);
        }
        let Some(ping) = &self.ping else { return };
        own_number(packet);
        self.pings.insert((be16(&packet[4..]), to), Instant::now());
        self.check.get_or_insert_with(|| Instant::now() + Duration::from_secs(10));
        // Linux could leave the checksum to the device.
        packet[2..4].fill(0);
        let sum = !checksum(0, packet);
        packet[2..4].copy_from_slice(&sum.to_be_bytes());
        let _ = ping.send_to(packet, (to, 0));
    }

    pub(super) fn pong(&mut self) {
        let mut data = [0; 65536];
        while let Some(ping) = &self.ping
            && let Ok((size, SocketAddr::V4(from))) = ping.recv_from(&mut data)
        {
            // macOS gives the packet together with the IP header.
            let start = (data[0] & 15) as usize * 4;
            if size < start + 8 || data[start] != 0 {
                continue;
            }
            let packet = &mut data[start..size];
            if self.pings.contains_key(&(be16(&packet[4..]), *from.ip())) {
                own_number(packet);
                self.send_echo(*from.ip(), packet);
            }
        }
    }

    fn send_echo(&mut self, from: Ipv4Addr, packet: &mut [u8]) {
        packet[2..4].fill(0);
        let sum = !checksum(0, packet);
        packet[2..4].copy_from_slice(&sum.to_be_bytes());
        let mut head = ethernet(0x0800);
        head.extend(ip_header(from, GUEST, 1, packet.len(), self.next_number()));
        self.emit(&head, [packet, &[]]);
    }
}

/// DNS over TCP is needed for long answers. Returns the address to which we redirect connections.
pub(super) fn dns_server() -> std::io::Result<SocketAddr> {
    let listener = TcpListener::bind((IpAddr::from(Ipv4Addr::LOCALHOST), 0))?;
    let address = listener.local_addr()?;
    spawn(move || {
        let visitors = Arc::new(());
        loop {
            let Ok((mut stream, _)) = listener.accept() else {
                thread::sleep(Duration::from_millis(50)); // out of descriptors
                continue;
            };
            // An excess connection is closed at once, and the program tries again.
            if Arc::strong_count(&visitors) > dns::TOGETHER {
                continue;
            }
            let visitor = visitors.clone();
            let _ = stream.set_read_timeout(Some(SILENT_DNS));
            spawn(move || {
                let _visitor = visitor;
                let mut size = [0; 2];
                while stream.read_exact(&mut size).is_ok() {
                    let mut query = vec![0; be16(&size) as usize];
                    let Ok(()) = stream.read_exact(&mut query) else { return };
                    let Some((answer, _)) = dns::answer(&query, 65535) else { return };
                    let size = (answer.len() as u16).to_be_bytes();
                    if stream.write_all(&[&size[..], &answer].concat()).is_err() {
                        return;
                    }
                }
            });
        }
    });
    Ok(address)
}
