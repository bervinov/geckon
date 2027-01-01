//! HTTP as far as geckon looks into it: for which site a request is, and the answers that geckon gives itself.

use std::{
    io::Read,
    mem::{replace, take},
    net::{Shutdown, TcpStream},
    time::{Duration, Instant},
};

/// Ends a connection where everything has been said. A request that was not read would turn the end into a break.
pub fn part(client: &TcpStream) -> std::io::Result<()> {
    client.set_nonblocking(false)?;
    client.shutdown(Shutdown::Write)?;
    client.set_read_timeout(Some(Duration::from_secs(1)))?;
    // One that sends a byte now and then must not hold us for days.
    let (mut client, begin) = (client, Instant::now());
    while begin.elapsed() < Duration::from_secs(5) && client.read(&mut [0; 16 << 10])? > 0 {}
    Ok(())
}

pub fn response(status: &str, text: &str) -> String {
    let length = text.len();
    format!("HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{text}")
}

/// Parses the requests of one connection only as far as needed to see which name each of them is for. Or the answers to
/// them, to see where each of them ends (see src/server/intake.rs).
#[derive(Default)]
pub struct Talk {
    /// The name from the first request.
    pub host: Option<String>,
    pub place: Place,
    /// The beginning of a line that has not come whole.
    line: Vec<u8>,
    // What the headers of the current request or answer say.
    body: u64,
    chunked: bool,
    upgrade: bool,
    /// These are answers.
    answers: bool,
    /// These are requests from the internet: nobody may hide one of them inside another (see plain).
    strict: bool,
    /// The headers have already said how long this request or answer is.
    measured: bool,
    /// The code of the current answer.
    pub status: u16,
    /// It goes without a body whatever its headers say: the request was HEAD.
    pub bare: bool,
}

/// Where we are in the stream of requests.
#[derive(Clone, Copy, Default, PartialEq)]
pub enum Place {
    /// Before the first line of a request.
    #[default]
    Start,
    Headers,
    /// Inside a body or a chunk of it, this many bytes are left.
    Body(u64),
    /// Before the line with the chunk size.
    Size,
    /// After a chunk, before the line break that ends it.
    Break,
    /// After the last chunk.
    Trailer,
    /// From here on it is not HTTP, WebSocket for example: we do not check it.
    Free,
}

impl Talk {
    #[cfg(target_os = "linux")]
    pub fn answers() -> Self {
        Talk { answers: true, ..Talk::default() }
    }

    /// Requests from strangers. `read` returns false for those that different servers could understand differently.
    #[cfg(target_os = "linux")]
    pub fn strict() -> Self {
        Talk { strict: true, ..Talk::default() }
    }

    /// The server has not agreed to Upgrade, and the next request is an ordinary one again.
    #[cfg(target_os = "linux")]
    pub fn refused(&mut self) {
        if self.upgrade && self.free() {
            self.place = Place::Start;
        }
    }

    /// How much to read at once so that a line or a body ends together with this piece.
    pub fn piece(&self, data: &[u8]) -> usize {
        match self.place {
            Place::Free => data.len(),
            Place::Body(left) => left.min(data.len() as u64) as usize,
            _ => data.iter().position(|&byte| byte == b'\n').map_or(data.len(), |end| end + 1),
        }
    }

    /// This is not HTTP any more, or the request has no name.
    pub fn free(&self) -> bool {
        self.place == Place::Free
    }

    /// Takes the next data. Returns false if it has a request to another name.
    pub fn read(&mut self, mut data: &[u8]) -> bool {
        while !data.is_empty() && self.place != Place::Free {
            if let Place::Body(left) = self.place {
                let skip = left.min(data.len() as u64);
                data = &data[skip as usize..];
                self.place = match left - skip {
                    0 if self.chunked => Place::Break,
                    0 => Place::Start,
                    left => Place::Body(left),
                };
                continue;
            }
            let Some(end) = data.iter().position(|&byte| byte == b'\n') else {
                self.line.extend(data);
                // Nobody writes lines this long, and a request does not begin with a small letter: this is not HTTP.
                let odd = self.place == Place::Start && !matches!(self.line.first(), Some(b'A'..=b'Z' | b'\r'));
                if odd || self.line.len() > 64 << 10 {
                    self.place = Place::Free;
                }
                break;
            };
            let same = if self.line.is_empty() {
                self.next(&data[..end])
            } else {
                self.line.extend(&data[..end]);
                let line = take(&mut self.line);
                self.next(&line)
            };
            if !same {
                return false;
            }
            data = &data[end + 1..];
        }
        true
    }

    /// The same, but also copies the stream into `to` and passes the first line of each request through `first`.
    pub fn copy(&mut self, mut data: &[u8], first: impl Fn(&[u8]) -> Vec<u8>, to: &mut Vec<u8>) -> bool {
        while !data.is_empty() {
            let begins = self.place == Place::Start;
            let (part, rest) = data.split_at(self.piece(data));
            let line = if begins { [&self.line, part].concat() } else { Vec::new() };
            if !self.read(part) {
                return false;
            }
            match self.place {
                _ if !begins => to.extend(part),
                Place::Headers => to.extend(first(&line)),
                Place::Start if !line.ends_with(b"\n") => {} // the line has not come whole, it is in self.line
                _ => to.extend(line),
            }
            data = rest;
        }
        true
    }

    /// Whether every server understands this header the same way. If we take for a body what the server takes for a request,
    /// a stranger can say there whatever we would not let through.
    fn plain(&mut self, name: &str, value: &str) -> bool {
        let sound = match name {
            // Some servers count in fewer bits, and for some a zero at the beginning is another kind of number.
            "content-length" => value == "0" || !value.starts_with(['0', '+']) && value.len() < 19 && value.parse::<u64>().is_ok(),
            "transfer-encoding" => value.eq_ignore_ascii_case("chunked"),
            // Only the characters that the standard has for names (RFC 9110).
            _ => return !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)),
        };
        sound && !replace(&mut self.measured, true)
    }

    /// The first line of a request, with nothing to argue about. The name of the site is only in Host: a server would take it
    /// from a whole address here, and we would not know.
    fn clear(line: &str) -> bool {
        match line.split(' ').collect::<Vec<_>>()[..] {
            [method, target, "HTTP/1.0" | "HTTP/1.1"] => {
                !method.is_empty() && (target.starts_with('/') || target == "*") && !target.contains('\t')
            }
            _ => false,
        }
    }

    /// The next line, without the line break.
    fn next(&mut self, line: &[u8]) -> bool {
        let whole = line.strip_suffix(b"\r");
        // For some servers a line ends at a lone \r or at a zero too.
        let torn = |line: &[u8]| line.iter().any(|&byte| byte.is_ascii_control() && byte != b'\t');
        if self.strict && whole.is_none_or(torn) {
            return false;
        }
        let line = &*String::from_utf8_lossy(whole.unwrap_or(line));
        let (name, value) = line.split_once(':').unwrap_or_default();
        let (name, value) = (name.to_ascii_lowercase(), value.trim_matches([' ', '\t']));
        let judged = match self.place {
            // Sites may write there whatever they like, but nobody may doubt where the answer ends.
            Place::Headers if self.answers => matches!(name.trim(), "content-length" | "transfer-encoding"),
            Place::Headers | Place::Trailer => self.strict && !line.is_empty(),
            _ => false,
        };
        if judged && !self.plain(&name, value) {
            return false;
        }
        match self.place {
            Place::Start if line.is_empty() => {} // an extra line break between requests is allowed
            Place::Start if self.answers => {
                let mut words = line.split(' ');
                let known = words.next().is_some_and(|version| version.starts_with("HTTP/1."));
                self.status = words.next().and_then(|code| code.parse().ok()).unwrap_or(0);
                self.place = if known { Place::Headers } else { Place::Free };
                // Without a length the body goes on until the connection ends.
                (self.body, self.chunked, self.measured) = (u64::MAX, false, false);
            }
            Place::Headers if line.is_empty() && self.answers => {
                self.place = match self.body {
                    _ if self.status == 101 => Place::Free,
                    // After an answer like 100 Continue comes the real one.
                    _ if self.bare || matches!(self.status, 0..200 | 204 | 304) => Place::Start,
                    _ if self.chunked => Place::Size,
                    0 => Place::Start,
                    size => Place::Body(size),
                };
            }
            Place::Start if self.strict && !Self::clear(line) => return false,
            Place::Start => {
                let version = line.rsplit(' ').next().unwrap_or_default();
                let method = line.split(' ').next().unwrap_or_default();
                let request = version.starts_with("HTTP/1.") && method.bytes().all(|b| b.is_ascii_uppercase() || b == b'-');
                self.place = if request { Place::Headers } else { Place::Free };
                (self.body, self.chunked, self.upgrade, self.measured) = (0, false, method == "CONNECT", false);
            }
            Place::Headers if line.is_empty() => {
                if self.strict && self.upgrade && (self.chunked || self.body > 0) {
                    return false; // the container waits for the body, and we wait for its consent
                }
                self.place = match self.body {
                    _ if self.upgrade || self.host.is_none() => Place::Free,
                    _ if self.chunked => Place::Size,
                    0 => Place::Start,
                    size => Place::Body(size),
                };
            }
            Place::Headers => match name.as_str() {
                "host" => match &self.host {
                    Some(host) => return host.eq_ignore_ascii_case(value),
                    None => self.host = Some(value.into()),
                },
                "content-length" => self.body = value.parse().unwrap_or(0),
                "transfer-encoding" => self.chunked = value.to_ascii_lowercase().ends_with("chunked"),
                // Any other upgrade is not passed on to a site, see src/server/intake.rs.
                "upgrade" => self.upgrade |= !self.strict || value.eq_ignore_ascii_case("websocket"),
                _ => {}
            },
            Place::Size => {
                let size = line.split(';').next().unwrap_or_default().trim_matches([' ', '\t']);
                self.place = match u64::from_str_radix(size, 16) {
                    _ if size.starts_with('+') => Place::Free,
                    Ok(size) if self.strict && size >> 60 > 0 => Place::Free,
                    Ok(0) => Place::Trailer,
                    Ok(size) => Place::Body(size),
                    Err(_) => Place::Free,
                };
            }
            Place::Break => self.place = if line.is_empty() { Place::Size } else { Place::Free },
            Place::Trailer if line.is_empty() => self.place = Place::Start,
            _ => {}
        }
        true
    }
}
