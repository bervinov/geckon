//! Carries data between two connections and changes it on the way: this is how https
//! is decrypted (src/names/secure.rs) and how requests go to a proxy (src/proxy.rs).

use std::{
    io::{Error, ErrorKind, Read, Result, Write},
    net::TcpStream,
    os::fd::AsRawFd,
    time::Duration,
};

use crate::socket;

/// Who sent the data and to whom it goes.
pub const CLIENT: usize = 0;
pub const SERVER: usize = 1;

/// No more than this in one write. macOS takes a piece up to SO_SNDLOWAT whole or not at all. When network
/// memory is short, it could take only part of a longer one and not say how much, see http::Socket.
const PIECE: usize = 64 << 10;

/// Works until both sides are done. `out` holds what to send to each of them, `change` adds to it according to what one
/// of them has sent, and tells whether that one is done. Empty data is the end of a connection. An error means a break,
/// and then we break both sides: an ordinary end instead of a break would pass off half an answer as a whole one.
pub fn carry(
    client: TcpStream,
    server: TcpStream,
    out: [Vec<u8>; 2],
    change: impl FnMut(usize, &[u8], &mut [Vec<u8>; 2]) -> Result<bool>,
) -> Result<()> {
    let (mut sides, mut out) = ([client, server], out);
    let result = work(&mut sides, &mut out, change);
    if result.is_err() {
        sides.iter().for_each(socket::sever);
    }
    result
}

/// The same without the last step. An error leaves both connections open and in `out` what they have not got yet, and `change` may
/// give one to stop in the middle.
pub fn work(
    sides: &mut [TcpStream; 2],
    out: &mut [Vec<u8>; 2],
    mut change: impl FnMut(usize, &[u8], &mut [Vec<u8>; 2]) -> Result<bool>,
) -> Result<()> {
    for side in sides.iter() {
        socket::sever(side);
        side.set_nonblocking(true)?;
        socket::option(side.as_raw_fd(), libc::SOL_SOCKET, libc::SO_SNDLOWAT, &(PIECE as i32));
    }
    // Which side will send nothing more, and which one has been told about it.
    let (mut over, mut told) = ([false; 2], [false; 2]);
    let mut buffer = vec![0; 48 << 10]; // on the way the data grows a little, and it still has to go in one piece
    loop {
        for (to, from) in [(CLIENT, SERVER), (SERVER, CLIENT)] {
            while !out[to].is_empty() {
                match ready(sides[to].write(&out[to][..out[to].len().min(PIECE)])) {
                    Ok(Some(size)) => _ = out[to].drain(..size),
                    Ok(None) => break,
                    // The server answered without reading the whole request and closed. The answer can still be taken.
                    Err(_) if to == SERVER => {
                        out[to].clear();
                        (over[from], told[to]) = (true, true);
                    }
                    Err(error) => return Err(error),
                }
            }
            if over[from] && !told[to] && out[to].is_empty() {
                socket::finish(&sides[to]);
                told[to] = true;
            }
        }
        if told == [true; 2] {
            return Ok(());
        }
        // Until one side takes its data, we do not read the other: the rest waits in its socket. But that side itself is
        // still read: a server often answers while it takes the request, and if nobody reads, it never takes the rest.
        let wanted = [CLIENT, SERVER].map(|side| !over[side] && out[CLIENT + SERVER - side].is_empty());
        let mut events = [CLIENT, SERVER].map(|side| interest(&sides[side], wanted[side], !out[side].is_empty()));
        // SAFETY: `events` has exactly two entries.
        if unsafe { libc::poll(events.as_mut_ptr(), 2, -1) } < 0 {
            ready(Err::<(), _>(Error::last_os_error()))?;
            continue;
        }
        for side in [CLIENT, SERVER] {
            if wanted[side]
                && events[side].revents != 0
                && let Some(size) = ready(sides[side].read(&mut buffer))?
            {
                over[side] = change(side, &buffer[..size], out)? || size == 0;
            }
        }
    }
}

/// None: not possible now, we have to wait.
fn ready<T>(result: Result<T>) -> Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => Ok(None),
        Err(error) if matches!(error.raw_os_error(), Some(libc::ENOBUFS | libc::ENOMEM)) => {
            std::thread::sleep(Duration::from_millis(1)); // not enough network memory, this passes
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// What to wait for from a socket. If we need nothing from it, we do not look: its end would wake us again and again.
fn interest(socket: &TcpStream, read: bool, write: bool) -> libc::pollfd {
    let events = if read { libc::POLLIN } else { 0 } | if write { libc::POLLOUT } else { 0 };
    libc::pollfd { fd: if events == 0 { -1 } else { socket.as_raw_fd() }, events, revents: 0 }
}

/// Two ends of one connection inside the Mac. A unix socket would be simpler, but it cannot pass a break.
#[cfg(target_os = "macos")]
pub fn pair() -> Result<(TcpStream, TcpStream)> {
    let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?;
    let ours = TcpStream::connect(listener.local_addr()?)?;
    loop {
        let (theirs, from) = listener.accept()?;
        // Another program could connect before us.
        if from == ours.local_addr()? {
            [&ours, &theirs].into_iter().for_each(|side| socket::prepare(side, true));
            return Ok((ours, theirs));
        }
    }
}

/// Shows `look` the start of the talk until it understands it. The data itself stays in the socket.
pub fn peek<T>(client: &TcpStream, look: impl Fn(&[u8]) -> Option<T>) -> Result<T> {
    let wait_for = |size: usize| socket::option(client.as_raw_fd(), libc::SOL_SOCKET, libc::SO_RCVLOWAT, &(size as i32));
    let mut head = vec![0; 16 << 10];
    let mut size = 0;
    loop {
        let now = client.peek(&mut head)?;
        if now == size {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        if let Some(found) = look(&head[..now]) {
            if size > 0 {
                wait_for(1);
            }
            return Ok(found);
        }
        size = now;
        wait_for(size + 1); // not everything has come yet
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use std::{sync::mpsc::channel, thread};

    use super::*;

    /// A client and a server, and between them a carry that changes nothing.
    fn relay() -> (TcpStream, TcpStream) {
        let ((client, ours), (theirs, server)) = (pair().unwrap(), pair().unwrap());
        [&client, &server].into_iter().for_each(|side| side.set_nonblocking(false).unwrap());
        thread::spawn(|| {
            carry(ours, theirs, Default::default(), |from, data, out| {
                out[CLIENT + SERVER - from].extend(data);
                Ok(false)
            })
        });
        (client, server)
    }

    /// Half of an answer must not pass for a whole one.
    #[test]
    fn passes_an_abort_on() {
        for turn in [CLIENT, SERVER] {
            let (client, server) = relay();
            let (mut one, mut other) = if turn == SERVER { (server, client) } else { (client, server) };
            let mut got = [0; 4];
            one.write_all(b"half").unwrap();
            other.read_exact(&mut got).unwrap();
            socket::sever(&one);
            assert_eq!(unsafe { libc::disconnectx(one.as_raw_fd(), 0, 0) }, 0); // close is not enough: names/tests.rs
            let end = other.read(&mut got);
            assert!(end.is_err(), "{turn} {end:?}");
        }
    }

    /// The server answers while still taking the request, and the answer is longer: unpacking or converting on the fly.
    #[test]
    fn answers_while_still_asked() {
        let (client, server) = relay();
        thread::spawn(move || {
            let (mut server, mut piece) = (server, [0; 16 << 10]);
            while let Ok(size @ 1..) = server.read(&mut piece) {
                (0..2).for_each(|_| server.write_all(&piece[..size]).unwrap());
            }
        });
        let mut asks = client.try_clone().unwrap();
        thread::spawn(move || {
            asks.write_all(&vec![7; 8 << 20]).unwrap();
            asks.shutdown(std::net::Shutdown::Write).unwrap();
        });
        let (tell, told) = channel();
        thread::spawn(move || tell.send(std::io::copy(&mut &client, &mut std::io::sink())));
        let got = told.recv_timeout(Duration::from_secs(20)).expect("the connection is stuck");
        assert_eq!(got.unwrap(), 16 << 20);
    }
}
