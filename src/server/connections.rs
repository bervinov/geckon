//! Who is connected to containers and to whom they are connected.
//!
//! Open connections are in the network of the container itself, its programs see the same. Linux also follows all connections
//! that pass through the server (conntrack): there are those that have closed a minute ago, and from there we learn about new ones.

use std::{
    collections::HashSet,
    fs,
    io::{Error, ErrorKind, Result},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
};

use crate::{cgroup::Group, socket::option, visits};

/// States of a connection in /proc/net/tcp.
const ESTABLISHED: u8 = 1;
const SYN_RECV: u8 = 3;
const LISTEN: u8 = 10;
/// An open connection in conntrack, it has numbers of its own.
const OPEN: u8 = 3;
/// A connection that has been silent for this long (s) may be dead already, and conntrack would remember it for five days.
const SILENT: u32 = 300;

/// A TCP socket of a container.
#[derive(Debug, PartialEq)]
struct Socket {
    own: SocketAddr,
    peer: SocketAddr,
    state: u8,
    /// Data that the program has not read. For a listening one: clients that it has not accepted.
    waiting: u32,
}

/// Sockets in the network of this process.
fn sockets(pid: u32) -> Vec<Socket> {
    let tables = ["tcp", "tcp6"].map(|name| fs::read_to_string(format!("/proc/{pid}/net/{name}")).unwrap_or_default());
    tables.iter().flat_map(|table| table.lines().skip(1)).filter_map(socket).collect()
}

/// A line like "0: 0100007F:1F90 00000000:0000 0A 00000000:00000000 ...".
fn socket(line: &str) -> Option<Socket> {
    let mut words = line.split_whitespace().skip(1);
    let (own, peer) = (address(words.next()?)?, address(words.next()?)?);
    let state = u8::from_str_radix(words.next()?, 16).ok()?;
    let waiting = u32::from_str_radix(words.next()?.split_once(':')?.1, 16).ok()?;
    Some(Socket { own, peer, state, waiting })
}

/// Linux prints an address as 32-bit numbers, each in the byte order of the processor.
fn address(text: &str) -> Option<SocketAddr> {
    let (address, port) = text.split_once(':')?;
    let word = |at: usize| Some(u32::from_str_radix(address.get(at * 8..at * 8 + 8)?, 16).ok()?.to_ne_bytes());
    let ip = match address.len() {
        8 => IpAddr::from(word(0)?),
        _ => IpAddr::from(<[u8; 16]>::try_from([word(0)?, word(1)?, word(2)?, word(3)?].concat()).ok()?),
    };
    Some(SocketAddr::new(ip.to_canonical(), u16::from_str_radix(port, 16).ok()?))
}

/// Who is connected to whom and on which port.
pub type Flow = (IpAddr, IpAddr, u16);

/// Connections of these containers with others: those that are open, and those that have closed or were not TCP.
pub fn flows(groups: &[&Group]) -> [HashSet<Flow>; 2] {
    // Clients that come through our port are known better there: which of them waits for something, and which is just silent.
    let (visitors, visits) = visits::ways();
    let (mut open, mut closed) = (visits, HashSet::new());
    for sockets in groups.iter().filter_map(|group| group.anyone()).map(sockets) {
        let doors: HashSet<u16> = sockets.iter().filter(|socket| socket.state == LISTEN).map(|socket| socket.own.port()).collect();
        for Socket { own, peer, .. } in sockets.iter().filter(|socket| (ESTABLISHED..=SYN_RECV).contains(&socket.state)) {
            if !peer.ip().is_loopback() && !visitors.contains(peer) {
                let came = doors.contains(&own.port());
                open.insert(if came { (peer.ip(), own.ip(), own.port()) } else { (own.ip(), peer.ip(), peer.port()) });
            }
        }
    }
    let patience = fs::read_to_string("/proc/sys/net/netfilter/nf_conntrack_tcp_timeout_established").ok();
    let patience = patience.and_then(|text| text.trim().parse().ok()).unwrap_or(432_000);
    let mut sort = |track: Track| {
        let flow = (track.from.ip(), track.to.ip(), track.to.port());
        match track.tcp && track.state == OPEN {
            _ if visitors.contains(&track.from) => {}
            // The sockets show the silent ones better, but not those of a Docker inside a container.
            true => _ = (track.left + SILENT > patience).then(|| open.insert(flow)),
            false => _ = closed.insert(flow),
        }
    };
    // Without conntrack only those that have already closed stay unknown.
    let _ = Conntrack::open(0).and_then(|mut conntrack| conntrack.list(&mut sort));
    [open, closed]
}

/// Whether anybody waits for a frozen container: a client that its program has not accepted, or data that came from outside.
pub fn waits(id: &str, own: &dyn Fn(IpAddr) -> bool) -> bool {
    let sockets = Group::find(id).and_then(|group| group.anyone()).map(sockets).unwrap_or_default();
    sockets.iter().filter(|socket| socket.waiting > 0).any(|socket| match socket.state {
        LISTEN => true,
        ESTABLISHED => !socket.peer.ip().is_loopback() && !own(socket.peer.ip()),
        _ => false,
    })
}

/// What Linux knows of a connection. `to` is where it really leads: a published port has its address replaced.
#[derive(Debug, PartialEq)]
pub struct Track {
    pub from: SocketAddr,
    pub to: SocketAddr,
    pub tcp: bool,
    state: u8,
    /// In how many seconds Linux will forget it if it stays silent.
    left: u32,
}

/// The messages of Linux about connections, see linux/netfilter/nfnetlink_conntrack.h.
pub struct Conntrack {
    socket: OwnedFd,
    buffer: Vec<u8>,
}

/// Messages in a packet: a length in four bytes, a type in two, ten more bytes and the contents.
fn messages(data: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
    pieces(data, 16, |head| (u32::from_ne_bytes([head[0], head[1], head[2], head[3]]) as usize, u16::from_ne_bytes([head[4], head[5]])))
}

/// Attributes in a message: a length and a type in two bytes each, then the contents.
fn attributes(data: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
    pieces(data, 4, |head| (u16::from_ne_bytes([head[0], head[1]]).into(), u16::from_ne_bytes([head[2], head[3]])))
}

/// Both come one after another, each padded to four bytes.
fn pieces(mut data: &[u8], head: usize, read: impl Fn(&[u8]) -> (usize, u16)) -> impl Iterator<Item = (u16, &[u8])> {
    std::iter::from_fn(move || {
        let (size, kind) = read(data.get(..head)?);
        let body = data.get(head..size)?;
        data = data.get(size.next_multiple_of(4)..).unwrap_or_default();
        Some((kind, body))
    })
}

impl Conntrack {
    /// `groups`: which news to send, 1 is about new connections.
    pub fn open(groups: u32) -> Result<Self> {
        // SAFETY: only creates a socket.
        let socket = unsafe { libc::socket(libc::AF_NETLINK, libc::SOCK_RAW | libc::SOCK_CLOEXEC, libc::NETLINK_NETFILTER) };
        if socket < 0 {
            return Err(Error::last_os_error());
        }
        // SAFETY: we have just opened it, and nobody else knows it.
        let socket = unsafe { OwnedFd::from_raw_fd(socket) };
        // SAFETY: a structure of numbers, zeros are fine for it.
        let mut address: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        (address.nl_family, address.nl_groups) = (libc::AF_NETLINK as u16, groups);
        // SAFETY: the size is that of `address`.
        if unsafe { libc::bind(socket.as_raw_fd(), (&raw const address).cast(), size_of_val(&address) as u32) } < 0 {
            return Err(Error::last_os_error());
        }
        // News may come in a rush while we wake somebody.
        option(socket.as_raw_fd(), libc::SOL_SOCKET, libc::SO_RCVBUFFORCE, &(8i32 << 20));
        Ok(Conntrack { socket, buffer: vec![0; 64 << 10] })
    }

    /// Passes to `each` all connections that Linux knows.
    pub fn list(&mut self, each: &mut dyn FnMut(Track)) -> Result<()> {
        // The message: its length, IPCTNL_MSG_CT_GET, a request for all, a number, no sender; then any family.
        let mut request = 20u32.to_ne_bytes().to_vec();
        request.extend(((libc::NFNL_SUBSYS_CTNETLINK << 8 | 1) as u16).to_ne_bytes());
        request.extend(((libc::NLM_F_REQUEST | libc::NLM_F_DUMP) as u16).to_ne_bytes());
        request.extend([0; 12]);
        // SAFETY: the pointer and the size are those of `request`.
        if unsafe { libc::send(self.socket.as_raw_fd(), request.as_ptr().cast(), request.len(), 0) } < 0 {
            return Err(Error::last_os_error());
        }
        while self.next(each)? {}
        Ok(())
    }

    /// Waits for the next packet. False: that was the last one of a list.
    pub fn next(&mut self, each: &mut dyn FnMut(Track)) -> Result<bool> {
        // SAFETY: Linux writes no more than the size of `buffer`.
        let size = unsafe { libc::recv(self.socket.as_raw_fd(), self.buffer.as_mut_ptr().cast(), self.buffer.len(), 0) };
        if size < 0 {
            return match Error::last_os_error() {
                error if error.kind() == ErrorKind::Interrupted => Ok(true),
                error => Err(error),
            };
        }
        for (kind, body) in messages(&self.buffer[..size as usize]) {
            match i32::from(kind) {
                libc::NLMSG_DONE => return Ok(false),
                libc::NLMSG_ERROR => {
                    let code = body.first_chunk().map_or(0, |code| i32::from_ne_bytes(*code));
                    return Err(Error::from_raw_os_error(-code));
                }
                _ => _ = body.get(4..).and_then(track).map(&mut *each),
            }
        }
        Ok(true)
    }
}

/// Finds an attribute. The two high bits of its type only say how it is written.
fn find(data: &[u8], wanted: u16) -> Option<&[u8]> {
    attributes(data).find(|(kind, _)| kind & 0x3fff == wanted).map(|(_, body)| body)
}

fn track(data: &[u8]) -> Option<Track> {
    let short = |data: &[u8]| Some(u16::from_be_bytes(data.try_into().ok()?));
    let (asks, answers) = (find(data, 1)?, find(data, 2)?); // CTA_TUPLE_ORIG, CTA_TUPLE_REPLY
    // The sender of a packet: CTA_IP_V4_SRC or CTA_IP_V6_SRC, and CTA_PROTO_SRC_PORT.
    let sender = |tuple| {
        let (address, protocol) = (find(tuple, 1)?, find(tuple, 2)?);
        let v4 = || Some(IpAddr::V4(Ipv4Addr::from(<[u8; 4]>::try_from(find(address, 1)?).ok()?)));
        let v6 = || Some(IpAddr::V6(Ipv6Addr::from(<[u8; 16]>::try_from(find(address, 3)?).ok()?)));
        Some(SocketAddr::new(v4().or_else(v6)?, find(protocol, 2).and_then(short).unwrap_or(0)))
    };
    let state = find(data, 4).and_then(|info| find(info, 1)).and_then(|tcp| find(tcp, 1)); // CTA_PROTOINFO, its TCP and the state
    let left = find(data, 7).and_then(|left| Some(u32::from_be_bytes(left.try_into().ok()?))); // CTA_TIMEOUT
    Some(Track {
        from: sender(asks)?,
        to: sender(answers)?,
        tcp: find(find(asks, 2)?, 1)? == [libc::IPPROTO_TCP as u8], // CTA_PROTO_NUM
        state: state.and_then(|state| state.first().copied()).unwrap_or(0),
        left: left.unwrap_or(0),
    })
}

#[cfg(test)]
mod tests {
    use std::{
        io::Write,
        net::{TcpListener, TcpStream},
    };

    use super::*;

    #[test]
    fn a_line_of_proc() {
        let line = "   1: 050012AC:0050 010012AC:D2F0 01 00000000:0000002A 00:00000000 00000000     0        0 12345 1 0 20 4 30 10 -1";
        let own = "172.18.0.5:80".parse().unwrap();
        let peer = "172.18.0.1:54000".parse().unwrap();
        assert_eq!(socket(line), Some(Socket { own, peer, state: ESTABLISHED, waiting: 42 }));
        let line = "0: 0000000000000000FFFF0000050012AC:0050 0000000000000000FFFF0000010012AC:D2F0 01 00000000:00000000 00:0";
        assert_eq!(socket(line).unwrap().own, own, "an IPv4 client of an IPv6 socket");
        assert_eq!(address("00000000000000000000000001000000:1F90"), "[::1]:8080".parse().ok());
        assert_eq!(socket("sl local_address"), None);
    }

    #[test]
    fn own_sockets_are_seen() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let door = listener.local_addr().unwrap();
        let of = |state| sockets(std::process::id()).into_iter().filter(move |s| s.state == state && s.own == door).collect::<Vec<_>>();
        assert_eq!(of(LISTEN)[0].waiting, 0);
        let mut client = TcpStream::connect(door).unwrap();
        assert_eq!(of(LISTEN)[0].waiting, 1, "it waits until somebody accepts it");
        let server = listener.accept().unwrap().0;
        assert_eq!(of(LISTEN)[0].waiting, 0);
        client.write_all(b"hello").unwrap();
        let seen = &of(ESTABLISHED)[0];
        assert_eq!((seen.peer, seen.waiting), (client.local_addr().unwrap(), 5));
        drop(server);
    }

    /// An attribute: a length, a type, the contents and the padding.
    fn part(kind: u16, body: &[u8]) -> Vec<u8> {
        let mut data = (body.len() as u16 + 4).to_ne_bytes().to_vec();
        data.extend(kind.to_ne_bytes());
        data.extend(body);
        data.resize(data.len().next_multiple_of(4), 0);
        data
    }

    #[test]
    fn a_published_port_leads_to_the_container() {
        let tuple = |from: [u8; 4], to: [u8; 4], ports: [u16; 2]| {
            let address = [part(1, &from), part(2, &to)].concat();
            let protocol = [part(1, &[6]), part(2, &ports[0].to_be_bytes()), part(3, &ports[1].to_be_bytes())].concat();
            [part(0x8001, &address), part(0x8002, &protocol)].concat()
        };
        let message = [
            part(0x8001, &tuple([203, 0, 113, 7], [198, 51, 100, 1], [54000, 8080])),
            part(0x8002, &tuple([172, 18, 0, 5], [203, 0, 113, 7], [80, 54000])),
            part(3, &[0, 0, 1, 0x8e]),
            part(7, &431_000u32.to_be_bytes()),
            part(0x8004, &part(0x8001, &part(1, &[3]))),
        ]
        .concat();
        let (from, to) = ("203.0.113.7:54000".parse().unwrap(), "172.18.0.5:80".parse().unwrap());
        assert_eq!(track(&message), Some(Track { from, to, tcp: true, state: OPEN, left: 431_000 }));
        assert_eq!(track(&message[..40]), None, "cut short");
    }
}
