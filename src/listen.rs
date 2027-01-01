//! How to take a port of the Mac so that no other program can steal it.

use std::{
    io::{self, ErrorKind},
    net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream},
    time::Duration,
};

use crate::{Result, lan};

/// Takes a TCP port of the Mac, with `public` on all its addresses too. A port below
/// 1024 is always visible outside, so whoever accepts turns away clients from outside.
pub fn listen_tcp(number: u16, public: bool) -> Result<Vec<TcpListener>> {
    let local: [SocketAddr; 2] = [(Ipv4Addr::LOCALHOST, number).into(), (Ipv6Addr::LOCALHOST, number).into()];
    // macOS lets us take 127.0.0.1 on top of someone else's 0.0.0.0 and silently gives the connections to us.
    if local.iter().any(|a| TcpStream::connect_timeout(a, Duration::from_millis(300)).is_ok()) {
        return Err(taken(ErrorKind::AddrInUse.into()));
    }
    let listen = |address: &SocketAddr| TcpListener::bind(address).map_err(taken);
    // Without root, ports below 1024 are available only on all addresses at once.
    let any = SocketAddr::from((Ipv6Addr::UNSPECIFIED, number));
    if number < 1024 {
        return Ok(vec![listen(&any)?]);
    }
    // These sockets are needed next to the common one too: on top of it another program would silently take 127.0.0.1.
    let mut sockets = local.iter().map(listen).collect::<Result<Vec<_>>>()?;
    if public {
        // If another program listens only on the Mac's address in the network, macOS would silently leave it in charge.
        if let Some(address) = lan::address() {
            listen(&(address, number).into())?;
        }
        sockets.push(listen(&any)?);
    }
    Ok(sockets)
}

pub fn taken(error: io::Error) -> Box<dyn std::error::Error> {
    match error.kind() {
        ErrorKind::AddrInUse => "another program uses this port".into(),
        _ => error.into(),
    }
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;

    use super::*;

    /// Another program could take the port on any of the addresses. macOS does not always see this as an obstacle.
    #[test]
    fn foreign_program() {
        let mut places: Vec<IpAddr> = ["127.0.0.1", "::1", "0.0.0.0", "::"].map(|ip| ip.parse().unwrap()).into();
        places.extend(lan::address());
        // A port that nobody holds on any of the addresses.
        let free = || loop {
            let number = TcpListener::bind("[::]:0").unwrap().local_addr().unwrap().port();
            if places.iter().all(|&ip| TcpListener::bind((ip, number)).is_ok()) {
                return number;
            }
        };
        for &ip in &places {
            let number = free();
            let foreign = TcpListener::bind((ip, number)).unwrap();
            assert!(listen_tcp(number, true).is_err(), "the port on {ip} is taken, but we opened it to the network");
            drop(foreign);
            let ours = listen_tcp(number, true).unwrap();
            assert_eq!(ours.len(), 3);
            for local in ["127.0.0.1", "::1"] {
                assert!(TcpListener::bind((local, number)).is_err(), "anybody could take {local}");
            }
            drop(ours);
            let ours = listen_tcp(number, false).unwrap();
            assert!(ours.iter().all(|socket| socket.local_addr().unwrap().ip().is_loopback()), "without lan=on the port is local only");
        }
    }
}
