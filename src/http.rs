//! Exactly as much HTTP as the Docker API over a unix socket needs.

use std::{
    io::{BufRead, BufReader, ErrorKind, Read, Write},
    ops::Deref,
    os::{fd::AsRawFd, unix::net::UnixStream},
    path::Path,
    thread::sleep,
    time::{Duration, Instant},
};

#[cfg(not(all(test, target_os = "macos")))]
use libc::write;
use serde_json::Value;
#[cfg(all(test, target_os = "macos"))]
use tests::write;

use crate::{Result, socket::whole};

/// Read from unix sockets and write to them only through this. If the peer finishes sending (shutdown) at the very moment
/// when we fall asleep in read(), macOS 27 may never wake us up. poll() does not have this bug.
pub struct Socket(pub UnixStream);

impl Read for Socket {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if cfg!(target_os = "linux") {
            return self.0.read(buffer); // it always wakes us up
        }
        // Usually there is something to read already, and poll() is not cheap in macOS.
        // SAFETY: the socket is open while `self` lives, nothing is written past the end of `buffer`.
        match unsafe { libc::recv(self.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len(), libc::MSG_DONTWAIT) } {
            length @ 0.. => return Ok(length as usize),
            _ => match std::io::Error::last_os_error() {
                error if error.kind() != ErrorKind::WouldBlock => return Err(error),
                _ => {}
            },
        }
        let limit = self.read_timeout()?.map_or(-1, |limit| limit.as_millis() as i32);
        let mut event = libc::pollfd { fd: self.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one entry, and it lives longer than the call.
        match unsafe { libc::poll(&mut event, 1, limit) } {
            0 => Err(ErrorKind::WouldBlock.into()),
            1 => self.0.read(buffer),
            _ => Err(std::io::Error::last_os_error()),
        }
    }
}

/// When macOS runs out of network memory for a moment, write() answers ENOBUFS. Part of a long chunk may be gone by then,
/// nobody says how much. The kernel takes a chunk up to SO_SNDLOWAT whole or not at all (sosend), so it can be repeated.
impl Write for Socket {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let size = data.len().min(whole(&self.0));
        loop {
            // SAFETY: the socket is open while `self` lives, `size` bytes of `data` are read, it has as many or more.
            let sent = unsafe { write(self.as_raw_fd(), data.as_ptr().cast(), size) };
            if sent >= 0 {
                return Ok(sent as usize);
            }
            let error = std::io::Error::last_os_error();
            if !scarce(&error) {
                return Err(error);
            }
            sleep(Duration::from_millis(1));
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// There was not enough network memory. This passes, and docker takes a broken connection for the end of the output.
fn scarce(error: &std::io::Error) -> bool {
    matches!(error.raw_os_error(), Some(libc::ENOBUFS | libc::ENOMEM))
}

/// For the gateway to Docker (src/docker.rs), a server has none.
#[cfg(target_os = "macos")]
impl Socket {
    /// Sends a piece and a socket with it: the receiver gets a copy of the same
    /// socket. A piece no longer than SO_SNDLOWAT goes as a whole or not at all.
    pub fn write_with(&self, data: &[u8], passed: &UnixStream) -> std::io::Result<()> {
        use std::os::fd::RawFd;
        // SAFETY: only calculates a size.
        const SPACE: usize = unsafe { libc::CMSG_SPACE(size_of::<RawFd>() as u32) } as usize;
        let mut control = [0u32; SPACE.div_ceil(4)]; // cmsghdr has to start at an aligned address
        let mut part = libc::iovec { iov_base: data.as_ptr().cast_mut().cast(), iov_len: data.len() };
        // SAFETY: a structure of numbers and pointers, zeros are fine for it.
        let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
        (message.msg_iov, message.msg_iovlen) = (&raw mut part, 1);
        (message.msg_control, message.msg_controllen) = (control.as_mut_ptr().cast(), SPACE as u32);
        // SAFETY: `control` has room for exactly one message with one descriptor, and its start is aligned.
        unsafe {
            let header = libc::CMSG_FIRSTHDR(&message);
            (*header).cmsg_len = libc::CMSG_LEN(size_of::<RawFd>() as u32);
            ((*header).cmsg_level, (*header).cmsg_type) = (libc::SOL_SOCKET, libc::SCM_RIGHTS);
            libc::CMSG_DATA(header).cast::<RawFd>().write_unaligned(passed.as_raw_fd());
        }
        loop {
            // SAFETY: everything `message` points to lives in this function.
            match unsafe { libc::sendmsg(self.as_raw_fd(), &message, 0) } {
                sent if sent == data.len() as isize => return Ok(()),
                0.. => return Err(ErrorKind::WriteZero.into()),
                _ => match std::io::Error::last_os_error() {
                    error if scarce(&error) => sleep(Duration::from_millis(1)),
                    error => return Err(error),
                },
            }
        }
    }

    /// Usually a macOS socket holds 8 KB, and every such piece of a large answer would wake both sides in turn.
    pub fn widen(&self) {
        crate::socket::option(self.as_raw_fd(), libc::SOL_SOCKET, libc::SO_SNDBUF, &(256i32 << 10));
        crate::socket::option(self.as_raw_fd(), libc::SOL_SOCKET, libc::SO_SNDLOWAT, &(64i32 << 10));
    }
}

impl Deref for Socket {
    type Target = UnixStream;

    fn deref(&self) -> &UnixStream {
        &self.0
    }
}

/// In a rush the socket's queue fills up, and macOS refuses at once, although there will be room a millisecond later. Linux
/// waits by itself.
fn full(error: &std::io::Error) -> bool {
    cfg!(target_os = "macos") && error.kind() == ErrorKind::ConnectionRefused
}

/// A connection to Docker.
pub fn connect(socket: &Path) -> std::io::Result<UnixStream> {
    let begin = Instant::now();
    loop {
        match UnixStream::connect(socket) {
            Err(error) if (full(&error) || scarce(&error)) && begin.elapsed() < Duration::from_secs(5) => {
                sleep(Duration::from_millis(1));
            }
            result => return result,
        }
    }
}

/// Sends a request and returns the body of the answer. HTTP/1.0 saves us from chunked encoding.
pub fn open(socket: &Path, method: &str, path: &str, body: &str) -> Result<BufReader<Socket>> {
    wait(socket, method, path, body, Duration::from_secs(5)) // Linux may have hung
}

/// The same, but with another limit for waiting.
pub fn wait(socket: &Path, method: &str, path: &str, body: &str, limit: Duration) -> Result<BufReader<Socket>> {
    let mut stream = Socket(connect(socket)?);
    stream.set_read_timeout(Some(limit))?;
    let kind = if body.is_empty() { "" } else { "Content-Type: application/json\r\n" }; // Docker refuses a body without it
    // In one write: every write is a separate packet in Linux.
    let request = format!("{method} {path} HTTP/1.0\r\n{kind}Content-Length: {}\r\n\r\n{body}", body.len());
    stream.write_all(request.as_bytes())?;

    let mut answer = BufReader::new(stream);
    let mut status = String::new();
    answer.read_line(&mut status).map_err(|error| match error.kind() {
        ErrorKind::WouldBlock => format!("no answer in {} seconds", limit.as_secs()).into(),
        _ => Box::<dyn std::error::Error>::from(error),
    })?;
    let mut line = String::new();
    while answer.read_line(&mut line)? > 2 {
        line.clear();
    }
    if status.split(' ').nth(1).is_some_and(|code| code.starts_with('2')) {
        return Ok(answer);
    }
    let mut error = String::new();
    answer.read_to_string(&mut error)?;
    let error = error.trim();
    // What geckon itself refuses (see own_command in src/docker.rs) is a phrase for the user.
    Err(if path.starts_with("/geckon/") { error.into() } else { format!("{path}: {} {error}", status.trim()).into() })
}

pub fn json(socket: &Path, path: &str) -> Result<Value> {
    Ok(serde_json::from_reader(open(socket, "GET", path, "")?)?)
}

pub fn each(list: &Value) -> impl Iterator<Item = &Value> {
    list.as_array().into_iter().flatten()
}

pub fn encode(text: &str) -> String {
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"-._~".contains(&byte);
    text.bytes().map(|byte| if plain(byte) { char::from(byte).to_string() } else { format!("%{byte:02X}") }).collect()
}

/// The opposite. Many put a plus in the place of a space.
pub fn decode(text: &str) -> Option<String> {
    let plain = |part: &str| part.replace('+', " ").into_bytes();
    let mut parts = text.split('%');
    let mut bytes = plain(parts.next()?);
    for part in parts {
        bytes.push(u8::from_str_radix(part.get(..2)?, 16).ok()?);
        bytes.extend(plain(&part[2..]));
    }
    String::from_utf8(bytes).ok()
}

/// `change` sees every piece before it is passed on and may correct it. Returns false if nobody is left to receive.
pub fn copy(mut from: impl Read, mut to: impl Write, mut change: impl FnMut(&mut [u8])) -> bool {
    let mut buffer = vec![0; 64 * 1024];
    while let Ok(length @ 1..) = read(&mut from, &mut buffer) {
        change(&mut buffer[..length]);
        if to.write_all(&buffer[..length]).is_err() {
            return false;
        }
    }
    true
}

/// A read interrupted by a signal is repeated: this is not the end of the connection.
pub fn read(from: &mut impl Read, buffer: &mut [u8]) -> std::io::Result<usize> {
    loop {
        match from.read(buffer) {
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            result => return result,
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use std::{
        cell::Cell,
        ffi::c_void,
        hint::spin_loop,
        sync::atomic::{AtomicI32, Ordering::SeqCst},
        thread,
    };

    use super::*;
    use crate::socket::number;

    thread_local! {
        /// How many more times there will not be enough network memory.
        static SCARCE: Cell<usize> = const { Cell::new(0) };
    }

    /// Like the real macOS, short of memory it takes a part of a chunk longer than SO_SNDLOWAT and does not say so.
    pub unsafe fn write(socket: i32, data: *const c_void, size: usize) -> isize {
        let left = SCARCE.get();
        if left == 0 {
            return unsafe { libc::write(socket, data, size) };
        }
        SCARCE.set(left - 1);
        if size > number(&socket, libc::SO_SNDLOWAT) as usize {
            assert_eq!(unsafe { libc::write(socket, data, 1000) }, 1000);
        }
        unsafe { *libc::__error() = [libc::ENOBUFS, libc::ENOMEM][left % 2] };
        -1
    }

    #[test]
    fn a_refusal_of_geckon_is_a_phrase_for_the_user() {
        let socket = std::env::temp_dir().join(format!("geckon-refusal-{}", std::process::id()));
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        thread::spawn(move || {
            for mut client in listener.incoming().flatten() {
                let _ = client.read(&mut [0; 4096]);
                client.write_all(b"HTTP/1.0 409 Conflict\r\n\r\nno running project shop\n").unwrap();
            }
        });
        let refusal = |path| open(&socket, "POST", path, "").err().unwrap().to_string();
        assert_eq!(refusal("/geckon/sleep/shop"), "no running project shop");
        assert_eq!(refusal("/containers/shop/pause"), "/containers/shop/pause: HTTP/1.0 409 Conflict no running project shop");
        std::fs::remove_file(&socket).unwrap();
    }

    #[test]
    fn a_shortage_of_network_memory_loses_nothing() {
        let data: Vec<u8> = (0..2_000_000u32).map(|at| (at ^ at >> 8 ^ at >> 16) as u8).collect();
        for wide in [false, true] {
            let (ours, mut theirs) = UnixStream::pair().unwrap();
            let mut ours = Socket(ours);
            if wide {
                ours.widen();
                assert_eq!(number(&ours.0, libc::SO_SNDLOWAT), 64 << 10);
            }
            let reader = thread::spawn(move || {
                let mut got = Vec::new();
                theirs.read_to_end(&mut got).map(|_| got)
            });
            for (at, chunk) in data.chunks(100_000).enumerate() {
                SCARCE.set(at % 4);
                ours.write_all(chunk).unwrap();
            }
            drop(ours);
            assert!(reader.join().unwrap().unwrap() == data, "large buffer: {wide}");
        }
    }

    /// An ordinary read() loses the end of the stream here about once in 150 attempts.
    #[test]
    fn the_end_of_a_stream_is_not_lost() {
        let turn = AtomicI32::new(-1); // the socket whose sending it is time to finish
        let lost = thread::scope(|scope| {
            scope.spawn(|| {
                loop {
                    match turn.swap(-1, SeqCst) {
                        -1 => spin_loop(),
                        0 => break,
                        socket => _ = unsafe { libc::shutdown(socket, libc::SHUT_WR) },
                    }
                }
            });
            let lost = (0..3000).any(|_| {
                let (ours, theirs) = UnixStream::pair().unwrap();
                ours.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                turn.store(theirs.as_raw_fd(), SeqCst);
                Socket(ours).read(&mut [0]).is_err()
            });
            turn.store(0, SeqCst);
            lost
        });
        assert!(!lost);
    }

    #[test]
    fn silence_has_a_limit() {
        let (ours, _theirs) = UnixStream::pair().unwrap();
        ours.set_read_timeout(Some(Duration::from_millis(20))).unwrap();
        assert_eq!(Socket(ours).read(&mut [0]).unwrap_err().kind(), ErrorKind::WouldBlock);
    }
}
