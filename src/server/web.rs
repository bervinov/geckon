//! Asks other servers, one request for one connection: an authority over https (src/server/acme.rs), and over http ourselves by
//! the name of a site, to see whether this name leads here.

use std::{
    io::{Error, ErrorKind, Read, Result, Write},
    net::{SocketAddr, TcpStream, ToSocketAddrs},
    sync::Arc,
    time::{Duration, Instant},
};

use rustls::{
    ClientConfig, ClientConnection, RootCertStore, Stream,
    pki_types::{CertificateDer, ServerName, pem::PemObject},
};

use crate::{
    secure::provider,
    talk::{Place, Talk},
};

/// Where different kinds of Linux keep the list of authorities that everybody on this server trusts.
const TRUSTED: [&str; 4] = [
    "/etc/ssl/certs/ca-certificates.crt", // Debian, Ubuntu, Arch, Alpine
    "/etc/pki/tls/certs/ca-bundle.crt",   // Fedora, RHEL
    "/etc/ssl/ca-bundle.pem",             // openSUSE
    "/etc/ssl/cert.pem",
];
/// Longer answers than this nobody needs here: a certificate with everything above it takes 5 KB.
const LONGEST: usize = 256 << 10;
/// How long one read or write may take, and how long everything from the first word to the last one.
const PATIENCE: Duration = Duration::from_secs(15);
pub const WHOLE: Duration = Duration::from_secs(60);

pub struct Answer {
    pub status: u16,
    head: String,
    pub body: Vec<u8>,
}

impl Answer {
    pub fn header(&self, name: &str) -> Option<&str> {
        let mut lines = self.head.lines().filter_map(|line| line.split_once(':'));
        lines.find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.trim())
    }
}

/// Whom we trust: the list of this server, or the one from SSL_CERT_FILE, as other programs do.
pub fn trusted() -> std::result::Result<Arc<ClientConfig>, String> {
    let given = std::env::var("SSL_CERT_FILE").ok();
    let mut roots = RootCertStore::empty();
    for file in given.as_deref().map_or(TRUSTED.to_vec(), |file| vec![file]) {
        if let Ok(list) = CertificateDer::pem_file_iter(file) {
            roots.add_parsable_certificates(list.filter_map(std::result::Result::ok));
        }
        if !roots.is_empty() {
            let builder = ClientConfig::builder_with_provider(provider()).with_safe_default_protocol_versions();
            let builder = builder.map_err(|error| error.to_string())?;
            return Ok(Arc::new(builder.with_root_certificates(roots).with_no_client_auth()));
        }
    }
    Err(match given {
        // The service does not see the folders of people, and this is where such a file often lies.
        Some(file) => {
            format!("SSL_CERT_FILE is {file}, and geckon finds no certificates there. Its service cannot look into /root and /home")
        }
        None => "this server has no list of the authorities it trusts. Install the package ca-certificates".into(),
    })
}

/// Asks a server that `trusted` vouches for. With a body it is a POST.
pub fn ask(config: &Arc<ClientConfig>, method: &str, url: &str, body: &str) -> Result<Answer> {
    let wrong = || Error::new(ErrorKind::InvalidInput, format!("{url} is not an address that begins with https://"));
    let (place, path) = url.strip_prefix("https://").map(|rest| rest.split_at(rest.find('/').unwrap_or(rest.len()))).ok_or_else(wrong)?;
    let (host, port) = place.rsplit_once(':').unwrap_or((place, "443"));
    let name = ServerName::try_from(host.to_string()).map_err(|_| wrong())?;
    let addresses = (host, port.parse().map_err(|_| wrong())?).to_socket_addrs()?;
    let end = Instant::now() + WHOLE;
    // Without a way to IPv6 only the next address answers.
    let mut last = Error::new(ErrorKind::NotFound, "no address");
    let socket = addresses.into_iter().find_map(|address| Timed::open(address, end).map_err(|error| last = error).ok());
    let mut socket = socket.ok_or(last)?;
    let mut tls = ClientConnection::new(config.clone(), name).map_err(Error::other)?;
    let content =
        if body.is_empty() { String::new() } else { format!("Content-Type: application/jose+json\r\nContent-Length: {}\r\n", body.len()) };
    let path = if path.is_empty() { "/" } else { path };
    let request = format!("{method} {path} HTTP/1.1\r\nHost: {place}\r\n{AGENT}{content}Connection: close\r\n\r\n{body}");
    exchange(&mut Stream::new(&mut tls, &mut socket), &request)
}

/// The same from this address over http. It gives up at `end`.
pub fn get(address: SocketAddr, host: &str, path: &str, end: Instant) -> Result<Answer> {
    let request = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\n{AGENT}Connection: close\r\n\r\n");
    exchange(&mut Timed::open(address, end)?, &request)
}

const AGENT: &str = concat!("User-Agent: geckon/", env!("CARGO_PKG_VERSION"), "\r\n");

/// A connection that is over at this time, even if the other side goes on sending a byte now and then.
struct Timed(TcpStream, Instant);

impl Timed {
    fn open(address: SocketAddr, end: Instant) -> Result<Self> {
        // A server that is there answers in a second, even from the other side of the world.
        Ok(Timed(TcpStream::connect_timeout(&address, left(end)?.min(Duration::from_secs(5)))?, end))
    }
}

impl Read for Timed {
    fn read(&mut self, buffer: &mut [u8]) -> Result<usize> {
        self.0.set_read_timeout(Some(left(self.1)?))?;
        self.0.read(buffer).map_err(late)
    }
}

impl Write for Timed {
    fn write(&mut self, data: &[u8]) -> Result<usize> {
        self.0.set_write_timeout(Some(left(self.1)?))?;
        self.0.write(data).map_err(late)
    }

    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

/// How long we may wait for the next piece.
fn left(end: Instant) -> Result<Duration> {
    let left = end.saturating_duration_since(Instant::now()).min(PATIENCE);
    if left.is_zero() { Err(ErrorKind::TimedOut.into()) } else { Ok(left) }
}

/// Linux says that there is nothing to read now, and the reader needs to know why.
fn late(error: Error) -> Error {
    if error.kind() == ErrorKind::WouldBlock { ErrorKind::TimedOut.into() } else { error }
}

/// Sends a request and takes the whole answer, or none of it.
fn exchange(stream: &mut (impl Read + Write), request: &str) -> Result<Answer> {
    stream.write_all(request.as_bytes())?;
    stream.flush()?;
    let mut talk = Talk::answers();
    talk.bare = request.starts_with("HEAD ");
    let (mut head, mut body, mut buffer) = (Vec::new(), Vec::new(), vec![0; 16 << 10]);
    loop {
        let size = match stream.read(&mut buffer) {
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            result => result?,
        };
        let mut data = &buffer[..size];
        // Without a length the end of the connection is the end of the answer.
        let mut over = size == 0;
        if over && !matches!(talk.place, Place::Body(left) if left > u64::MAX / 2) {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        while !data.is_empty() && !over {
            let (place, (piece, rest)) = (talk.place, data.split_at(talk.piece(data)));
            data = rest;
            if !talk.read(piece) || talk.free() {
                return Err(Error::new(ErrorKind::InvalidData, "the answer is not HTTP"));
            }
            match place {
                Place::Start | Place::Headers => head.extend(piece),
                Place::Body(_) => body.extend(piece),
                _ => {}
            }
            if talk.place == Place::Start && place != Place::Start {
                over = talk.status >= 200;
                (!over).then(|| head.clear()); // 100 Continue and the like: the real one is still to come
            }
        }
        if over {
            return Ok(Answer { status: talk.status, head: String::from_utf8_lossy(&head).into_owned(), body });
        }
        if head.len() + body.len() > LONGEST {
            return Err(Error::new(ErrorKind::InvalidData, "the answer has no end"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whatever has been asked, it gives these pieces one after another.
    struct Server(Vec<&'static str>);

    impl Read for Server {
        fn read(&mut self, buffer: &mut [u8]) -> Result<usize> {
            if self.0.is_empty() {
                return Ok(0);
            }
            let piece = self.0.remove(0).as_bytes();
            buffer[..piece.len()].copy_from_slice(piece);
            Ok(piece.len())
        }
    }

    impl Write for Server {
        fn write(&mut self, data: &[u8]) -> Result<usize> {
            Ok(data.len())
        }

        fn flush(&mut self) -> Result<()> {
            Ok(())
        }
    }

    #[test]
    fn takes_only_whole_answers() {
        let ask = |method: &str, pieces: &[&'static str]| {
            let answer = exchange(&mut Server(pieces.to_vec()), &format!("{method} / HTTP/1.1\r\n\r\n"));
            answer.map(|answer| (answer.status, answer.header("replay-nonce").map(str::to_string), String::from_utf8(answer.body).unwrap()))
        };
        let nonce = Some("abc".to_string());
        for pieces in [
            // The connection stays open after it: we do not wait for its end.
            &["HTTP/1.1 200 OK\r\nReplay-Nonce:  abc \r\nContent-Length: 5\r\n\r\nhe", "llo", "never read"][..],
            &["HTTP/1.1 200 OK\r\nreplay-nonce: abc\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nhe\r\n", "3\r\nl", "lo\r\n0\r\n\r\n"],
            &["HTTP/1.1 100 Continue\r\nReplay-Nonce: old\r\n\r\nHTTP/1.1 200 OK\r\nReplay-Nonce: abc\r\n\r\nhel", "lo"],
        ] {
            assert_eq!(ask("POST", pieces).unwrap(), (200, nonce.clone(), "hello".into()), "{pieces:?}");
        }
        assert_eq!(
            ask("HEAD", &["HTTP/1.1 200 OK\r\nReplay-Nonce: abc\r\nContent-Length: 5\r\n\r\n"]).unwrap(),
            (200, nonce, String::new())
        );
        assert_eq!(ask("GET", &["HTTP/1.1 429 -\r\nContent-Length: 0\r\n\r\n"]).unwrap(), (429, None, String::new()));
        for torn in [
            &["HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhell"][..],
            &["HTTP/1.1 200 OK\r\nContent-Le"],
            &[],
            &["SSH-2.0-OpenSSH_9.2\r\n"],
        ] {
            assert!(ask("GET", torn).is_err(), "{torn:?}");
        }
    }

    #[test]
    fn a_long_answer_does_not_fill_the_memory() {
        struct Endless;
        impl Read for Endless {
            fn read(&mut self, buffer: &mut [u8]) -> Result<usize> {
                buffer.fill(b'x');
                Ok(buffer.len())
            }
        }
        impl Write for Endless {
            fn write(&mut self, data: &[u8]) -> Result<usize> {
                Ok(data.len())
            }

            fn flush(&mut self) -> Result<()> {
                Ok(())
            }
        }
        struct After(Server, Endless);
        impl Read for After {
            fn read(&mut self, buffer: &mut [u8]) -> Result<usize> {
                if self.0.0.is_empty() { self.1.read(buffer) } else { self.0.read(buffer) }
            }
        }
        impl Write for After {
            fn write(&mut self, data: &[u8]) -> Result<usize> {
                self.1.write(data)
            }

            fn flush(&mut self) -> Result<()> {
                Ok(())
            }
        }
        let mut server = After(Server(vec!["HTTP/1.1 200 OK\r\n\r\n"]), Endless);
        assert_eq!(exchange(&mut server, "GET / HTTP/1.1\r\n\r\n").err().unwrap().kind(), ErrorKind::InvalidData);
    }

    #[test]
    fn nobody_keeps_us_waiting_with_a_byte_now_and_then() {
        let door = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = door.local_addr().unwrap();
        std::thread::spawn(move || {
            let mut client = door.accept().unwrap().0;
            client.write_all(b"HTTP/1.1 200 OK\r\n\r\n").unwrap();
            for _ in 0..40 {
                std::thread::sleep(Duration::from_millis(50));
                let _ = client.write_all(b"x");
            }
        });
        let begin = Instant::now();
        let answer = get(address, "a.com", "/", begin + Duration::from_millis(500));
        assert_eq!(answer.err().unwrap().kind(), ErrorKind::TimedOut);
        assert!(begin.elapsed() < Duration::from_millis(1500));
        assert_eq!(get(address, "a.com", "/", begin).err().unwrap().kind(), ErrorKind::TimedOut, "there is no time left");
    }

    #[test]
    fn only_https_addresses() {
        let config = Arc::new(
            ClientConfig::builder_with_provider(provider())
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_root_certificates(RootCertStore::empty())
                .with_no_client_auth(),
        );
        for url in ["http://ca.test/directory", "ca.test", "https://ca.test:x/", "https:///directory", ""] {
            assert_eq!(ask(&config, "GET", url, "").err().unwrap().kind(), ErrorKind::InvalidInput, "{url}");
        }
    }
}
