//! Reading from a socket and writing to it: another thread carries big pieces.

use super::*;

/// A write of this size takes so long that another thread should do it.
const BIG: usize = 128 << 10;

/// A frame whose place in the memory of Linux is already taken, but the data is not copied yet.
pub(super) struct Piece {
    pub(super) head: Vec<u8>,
    pub(super) places: Vec<(u16, iovec)>,
    pub(super) body: [iovec; 2],
}

impl Piece {
    /// Copies the frame to its place. Returns what to give to Linux.
    pub(super) fn copy(&self) -> Vec<(u16, u32)> {
        // SAFETY: this is a part of the buffer of that connection, Work::Fill holds the memory. The place
        // is freed only after Linux has confirmed these bytes, and it has never seen them yet (Tcp::send).
        let body = self.body.map(|part| unsafe { std::slice::from_raw_parts(part.iov_base.cast::<u8>(), part.iov_len) });
        fill(&self.places, &self.head, body)
    }
}

/// Reading or writing a socket, or copying into the memory of Linux. The lock is free meanwhile.
pub(super) enum Work {
    Fill {
        id: u64,
        /// Holds the memory that we copy from.
        _memory: Memory,
        pieces: Vec<Piece>,
    },
    Read {
        id: u64,
        socket: Arc<OwnedFd>,
        /// Keeps the memory while it is being read into.
        _memory: Memory,
        space: [iovec; 2],
        /// The other side is on this Mac too.
        near: bool,
        /// How much was read. None means nothing yet, an error means the socket is broken.
        size: Result<Option<usize>, ()>,
    },
    Write {
        id: u64,
        socket: Arc<OwnedFd>,
        /// First this, then batch.
        backlog: VecDeque<u8>,
        batch: Batch,
        /// The receiver did not keep up last time either, there is no point in waiting for it.
        slow: bool,
        broken: bool,
    },
}

impl Work {
    /// Takes so long that other connections should not wait for it.
    pub(super) fn heavy(&self) -> bool {
        match self {
            Work::Fill { .. } => true,
            Work::Read { space, .. } => space[0].iov_len + space[1].iov_len > SHORT_TURN,
            Work::Write { backlog, batch, .. } => backlog.len() + batch.length >= BIG,
        }
    }

    /// patient: a receiver that is slightly behind may be given a little time.
    pub(super) fn run(&mut self, patient: bool) {
        match self {
            Work::Fill { .. } => {} // Shared::fill gives the frames away
            Work::Read { socket, space, near, size, .. } => {
                // SAFETY: `space` is the free part of the buffer, `_memory` holds it. Meanwhile others take from it
                // only what was read before, and a new read does not begin until this one is over (Tcp::reading).
                let result = unsafe { readv(socket.as_raw_fd(), space.as_ptr(), 2) };
                *size = match result {
                    0.. => Ok(Some(result as usize)),
                    _ if would_block() => Ok(None),
                    _ => Err(()),
                };
                if *size != Ok(None) {
                    arrived(*near);
                }
            }
            Work::Write { socket, backlog, batch, slow, broken, .. } => {
                let mut patient = patient && !*slow;
                while backlog.len() + batch.length > 0 {
                    let (first, second) = backlog.as_slices();
                    let copied = [first, second].map(|part| iovec { iov_base: part.as_ptr() as _, iov_len: part.len() });
                    let parts = if backlog.is_empty() { &batch.parts[..] } else { &copied };
                    let length = if backlog.is_empty() { batch.length } else { backlog.len() };
                    let Some(size) = write(socket, parts, length) else {
                        *broken = true;
                        return;
                    };
                    if !backlog.is_empty() {
                        backlog.drain(..size);
                    } else {
                        let mut rest = Vec::new();
                        cut(&batch.parts, size, batch.length - size, &mut rest);
                        (batch.parts, batch.length) = (rest, batch.length - size);
                    }
                    if size == 0 {
                        // Usually there will be room any moment, and the rest need not be copied.
                        let mut event = libc::pollfd { fd: socket.as_raw_fd(), events: libc::POLLOUT, revents: 0 };
                        // SAFETY: one entry, and it lives longer than the call.
                        if !take(&mut patient) || unsafe { libc::poll(&mut event, 1, 2) } <= 0 {
                            break;
                        }
                    }
                }
                copy(&mut batch.parts, backlog);
            }
        }
    }
}

pub(super) fn copy(parts: &mut Vec<iovec>, to: &mut VecDeque<u8>) {
    for part in parts.drain(..) {
        // SAFETY: pieces of a frame not returned yet (Batch::frames) or of our copies. Only Linux
        // itself can spoil the frame, and then it will send something other than it wanted.
        to.extend(unsafe { std::slice::from_raw_parts(part.iov_base.cast::<u8>(), part.iov_len) });
    }
}
