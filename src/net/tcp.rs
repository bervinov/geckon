//! One connection: chunks from Linux, data to it, acknowledgements, repeats and the end.

use super::*;

/// How much unsent Linux data we hold for a slow receiver.
pub(super) const WINDOW: usize = 4 << 20;
pub(super) const SCALE: u8 = 7;
/// How much data may be on the way to Linux per connection.
pub(super) const BUFFER: usize = 1 << 20;
/// So much we take from the socket ahead, while Linux confirms what was sent. Otherwise the program on the Mac and Linux would wait
/// for each other more than half of the time. It takes a lot of memory, so only those get it that got big socket buffers (Tcp::widen).
const AHEAD: usize = 4 << 20;
/// The same for all of them together. The shorter the queue in Linux, the less short requests wait.
const FLYING: usize = 4 << 20;

/// How long after a reset we wait for a program that sends data and does not read the answers.
pub(super) const STUCK: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 10 });

/// A keepalive check is always shorter.
const SHORT: usize = 1024;

impl Net {
    /// A TCP frame from Linux.
    pub(super) fn segment(&mut self, from: Ipv4Addr, to: Ipv4Addr, header: &[u8], body: &[iovec], length: usize) {
        let flow = (SocketAddrV4::new(from, be16(header)), SocketAddrV4::new(to, be16(&header[2..])));
        let (seq, ack, flags) = (be32(&header[4..]), be32(&header[8..]), header[13]);
        let window = be16(&header[14..]) as usize;
        let id = self.flows.get(&flow).copied().unwrap_or(0);
        let Some(tcp) = self.tcp.get_mut(&id) else {
            if flags & (SYN | ACK | RST) == SYN && from == GUEST {
                self.call(flow, seq, header, window);
            } else if flags & RST == 0 {
                let next = seq.wrapping_add(length as u32 + (flags & (SYN | FIN) != 0) as u32);
                self.reject(flow, ack, next);
            }
            return;
        };
        if flags & RST != 0 {
            return self.rst(id, seq, flags);
        }
        if flags & SYN != 0 {
            return self.syn(id, flow, seq, header, window);
        }
        if flags & ACK == 0 || tcp.stage == Stage::Connecting {
            return;
        }
        if tcp.stage == Stage::Greeting && (tcp.published || ack != tcp.first) {
            // Linux remembers an old connection with the same ports. We reset it and greet
            // again (RFC 9293, 3.10.7.3 and 3.10.7.4).
            tcp.greeted = false;
            let head = tcp_header(&flow, 1460, ack, 0, RST, 0, &[], 0);
            self.emit(&head, [&[], &[]]);
            return self.wake(id);
        }
        if tcp.alien(seq) {
            return;
        }
        if tcp.stage == Stage::Greeting {
            tcp.opened();
        }
        let empty = length == 0 && flags & FIN == 0;
        tcp.acknowledged(ack, window << tcp.scale, empty);

        let known = tcp.expected.wrapping_sub(seq) as i32;
        if empty {
            // An old number without data asks if the connection is alive and the window open. After several
            // with no answer Linux cuts it. An acknowledgement overtaken by data has an even older number.
            if known == 1 {
                tcp.vouch();
            }
        } else if known < 0 {
            // An acknowledgement would make Linux repeat for nothing: the missing
            // part is already on the way. And if it is lost, Linux itself repeats it.
            tcp.keep(seq, body, length, flags & FIN != 0);
            return self.wake(id);
        } else {
            tcp.ack = true;
            if known <= length as i32 && !tcp.guest_done {
                let fresh = length - known as usize;
                tcp.guest_done = flags & FIN != 0;
                tcp.expected = tcp.expected.wrapping_add(fresh as u32 + tcp.guest_done as u32);
                if tcp.batch.length + fresh >= 32 << 10 {
                    if !tcp.bulk {
                        self.bulk += 1;
                        self.lent += tcp.widen(LENT - self.lent);
                    }
                    (tcp.bulk, tcp.recent) = (true, true);
                }
                if fresh > 0 {
                    let used = tcp.take_in(id, body, known as usize, fresh) && tcp.published;
                    self.holder = Some(id);
                    if used {
                        self.touch(flow.0);
                    }
                }
            }
        }
        self.wake(id);
        self.cut_off(id, false);
    }

    /// A reset from Linux.
    fn rst(&mut self, id: u64, seq: u32, flags: u8) {
        let Some(tcp) = self.tcp.get_mut(&id) else { return };
        if tcp.talk.is_some() && tcp.stage == Stage::Greeting {
            // What is left unread would turn our answer into a reset.
            let space = tcp.buffer.space(BUFFER);
            // SAFETY: `space` is two pieces of our buffer. While the connection says hello (Greeting), nobody else
            // reads into it.
            unsafe { readv(tcp.socket.as_raw_fd(), space.as_ptr(), 2) };
            names::refused(&tcp.socket, tcp.flow.0.port());
            return self.close(id, false);
        }
        // Linux sends frames of one connection from different CPUs, and earlier data may still be on its way. A
        // reset without ACK answers our frame: the connection is gone, FIN or a reset with ACK tells its end.
        let end = (flags & ACK != 0).then_some(seq);
        let linked = tcp.stage == Stage::Open || tcp.stage == Stage::Greeting && !tcp.published;
        if linked && tcp.alien(seq) {
            return;
        }
        if linked && !tcp.whole(end) {
            let (known, _) = tcp.cut.get_or_insert((end, Instant::now()));
            *known = known.or(end);
            return soon(&mut self.check);
        }
        self.abort(id);
    }

    /// A SYN from Linux in a connection we have: an answer to ours, a repeat, or a new connection on the same port.
    fn syn(&mut self, id: u64, flow: Flow, seq: u32, header: &[u8], window: usize) {
        let Some(tcp) = self.tcp.get_mut(&id) else { return };
        let answer = header[13] & ACK != 0;
        match tcp.stage {
            Stage::Connecting => return, // Linux repeats while the socket is still connecting
            Stage::Greeting if tcp.published && answer => {
                (tcp.start, tcp.expected) = (seq, seq.wrapping_add(1));
                tcp.window = window;
                tcp.options(header);
                tcp.opened();
            }
            Stage::Greeting if seq.wrapping_add(1) == tcp.expected => tcp.greeted = false,
            Stage::Open if seq == tcp.start => tcp.ack = true,
            // Linux has taken the same port again.
            _ => {
                self.abort(id);
                if !answer {
                    self.call(flow, seq, header, window);
                }
                return;
            }
        }
        self.wake(id);
    }

    /// Resets a connection that Linux reset before its last data arrived. `late`: there is no point in waiting for it.
    pub(super) fn cut_off(&mut self, id: u64, late: bool) {
        if let Some(tcp) = self.tcp.get_mut(&id)
            && tcp.cut.is_some_and(|(end, _)| late || tcp.whole(end))
        {
            tcp.cut = None;
            self.abort(id);
        }
    }

    /// Puts a connection in the queue for processing.
    pub(super) fn wake(&mut self, id: u64) {
        if let Some(tcp) = self.tcp.get_mut(&id)
            && !tcp.queued
        {
            tcp.queued = true;
            self.queue.push_back(id);
        }
    }

    /// Passes everything that can be passed now, both ways.
    pub(super) fn serve(&mut self, id: u64, turn: usize) {
        let Some(tcp) = self.tcp.get_mut(&id) else { return };
        tcp.queued = false;
        if tcp.stage == Stage::Connecting && !tcp.aborted {
            return;
        }
        soon(&mut self.check);
        if tcp.stage == Stage::Greeting && !tcp.aborted {
            return self.greet(id);
        }

        tcp.give(id, &mut self.wire, &mut self.work);
        let waiting = tcp.waiting();
        if tcp.aborted {
            return self.linger(id, waiting);
        }
        if tcp.broken.is_some() && tcp.buffer.len == 0 {
            return self.reset(id);
        }
        if tcp.guest_done && waiting == 0 && !tcp.shut {
            tcp.shut = true;
            finish(&tcp.socket);
        }
        let room = tcp.room(waiting, self.bulk);
        let again = tcp.send(id, turn, room, &mut self.wire, &mut self.places, &mut self.full, &mut self.flying, &mut self.work);
        tcp.confirm(room, &mut self.wire, &mut self.places, &mut self.full);
        tcp.fetch(id, &mut self.work);
        // Linux has already forgotten this connection, what is left is to send the data to the socket.
        let over = tcp.fin_received && tcp.guest_done && !tcp.ack;
        if over && self.flows.get(&tcp.flow) == Some(&id) {
            self.flows.remove(&tcp.flow);
        }
        let over = over && tcp.shut;
        let unfinished = again || tcp.ack;
        if over && tcp.share.is_some() && unsent(&tcp.socket) > 0 {
            self.abort(id); // the neighbor has not taken all of it, and macOS would hold a closed socket over its share
        } else if over {
            self.close(id, false);
        } else if unfinished {
            self.wake(id);
        }
    }

    /// Greets Linux: sends a SYN or answers its SYN.
    fn greet(&mut self, id: u64) {
        let Some(tcp) = self.tcp.get_mut(&id).filter(|tcp| !tcp.greeted) else { return };
        let flags = if tcp.published { SYN } else { SYN | ACK };
        let seq = tcp.first.wrapping_sub(1);
        let options = [2, 4, 5, 180, 1, 3, 3, SCALE]; // MSS 1460 and window scale
        let head = tcp.header(seq, flags, 65535, &options, 0);
        self.full = !emit(&mut self.wire, &mut self.places, &head, [&[], &[]]);
        tcp.greeted = !self.full;
        if self.full {
            self.wake(id);
        }
    }

    /// Linux has already reset the connection. Closes the socket once the program on the Mac has taken the rest.
    fn linger(&mut self, id: u64, waiting: usize) {
        let Some(tcp) = self.tcp.get_mut(&id) else { return };
        // Closing would also throw away what the program on the Mac has not taken from the socket yet.
        let left = unsent(&tcp.socket);
        if waiting == 0 && left == 0 {
            // If Linux managed to finish the stream itself, for the program this is an ordinary end.
            let finished = tcp.guest_done;
            return self.close(id, !finished);
        }
        // A program that writes but does not read the answers would hang forever: nobody makes room for its data.
        // In a direct connection it would hear of the reset at once, and the rest would be lost just the same.
        if replace(&mut tcp.left, left) != left {
            tcp.since = Instant::now();
        } else if tcp.since.elapsed() > STUCK && number(&tcp.socket, libc::SO_NREAD) > 0 {
            return self.close(id, true);
        }
        // There are no events when it takes the data: we check ourselves, less and less often.
        let at = Instant::now() + Duration::from_millis(1 << tcp.tries.min(8));
        tcp.tries += 1;
        self.check = self.check.map(|check| check.min(at));
    }

    /// Linux has broken the connection. The program on the Mac will still receive everything it sent before that.
    fn abort(&mut self, id: u64) {
        let Some(tcp) = self.tcp.get_mut(&id) else { return };
        (tcp.aborted, tcp.tries, tcp.since) = (true, 0, Instant::now());
        if self.flows.get(&tcp.flow) == Some(&id) {
            self.flows.remove(&tcp.flow);
        }
        self.wake(id);
    }

    /// Breaks the connection on both sides.
    pub(super) fn reset(&mut self, id: u64) {
        self.break_off(id);
        self.close(id, true);
    }

    /// The client from the Mac asked for another name in the same connection. For it the connection ends as usual, and
    /// it repeats the request in a new one: a server has the right to close a connection between requests. If it did
    /// not wait for the last answer either, it gets everything that has come of it, and a reset.
    pub(super) fn dismiss(&mut self, id: u64) {
        self.break_off(id);
        match self.tcp.get(&id).is_some_and(|tcp| tcp.waiting() > 0) {
            true => self.abort(id),
            false => self.close(id, false),
        }
    }

    fn break_off(&mut self, id: u64) {
        if let Some(tcp) = self.tcp.get(&id).filter(|tcp| !tcp.aborted) {
            let (flow, expected) = (tcp.flow, tcp.expected);
            let seq = tcp.first.wrapping_add(tcp.sent as u32);
            self.reject(flow, seq, expected);
        }
    }

    pub(super) fn reject(&mut self, flow: Flow, seq: u32, ack: u32) {
        let head = tcp_header(&flow, 1460, seq, ack, RST | ACK, 0, &[], 0);
        self.emit(&head, [&[], &[]]);
    }

    pub(super) fn close(&mut self, id: u64, abort: bool) {
        if let Some(tcp) = self.tcp.remove(&id) {
            due::answered(id);
            self.bulk -= tcp.bulk as usize;
            self.flying -= tcp.counted;
            self.lent -= tcp.lent;
            if self.flows.get(&tcp.flow) == Some(&id) {
                self.flows.remove(&tcp.flow);
            }
            for frame in tcp.batch.frames {
                self.wire.release(frame);
            }
            if abort {
                sever(&tcp.socket);
            } else if !tcp.shut {
                unsever(&tcp.socket);
            } else if *tcp.flow.1.ip() == HOST && self.leaving.len() < MANY && state(&tcp.socket) == TIME_WAIT {
                // macOS has 16 thousand ports for all programs and would keep them longer itself. TIME_WAIT means that
                // the program got everything and finished on its own, and frames of one connection on loopback do not
                // overtake each other. Even if the last acknowledgment is lost, a reset in LAST_ACK is no error for it.
                self.leaving.push_back((tcp.socket, Instant::now()));
                self.check_by(Instant::now() + LEAVE);
            }
        }
    }
}

impl Tcp {
    /// From the greeting of Linux we take the packet size and the window scale.
    pub(super) fn options(&mut self, header: &[u8]) {
        let mut rest = &header[20..];
        while let [kind, tail @ ..] = rest {
            match (kind, tail) {
                (0, _) => break,
                (1, _) => rest = tail,
                (2, [4, a, b, ..]) => {
                    self.mss = (u16::from_be_bytes([*a, *b]) as usize).clamp(536, 1460);
                    rest = &tail[3..];
                }
                (3, [3, scale, ..]) => {
                    self.scale = (*scale).min(14);
                    rest = &tail[2..];
                }
                (_, [size, ..]) if *size >= 2 && *size as usize - 1 <= tail.len() => rest = &tail[*size as usize - 1..],
                _ => break,
            }
        }
    }

    /// Large chunks are about to be moved into Linux.
    pub(super) fn heavy(&self) -> bool {
        self.buffer.data.len() > SHORT_TURN && (self.readable || self.buffer.len > self.sent)
    }

    /// Gives the socket larger buffers if `left` is still free. Returns how much it took.
    pub(super) fn widen(&mut self, left: usize) -> usize {
        let size = WIDE.min(left / 4);
        // For the internet macOS chooses the buffer size itself.
        let near = self.published && self.peer.is_none() || *self.flow.1.ip() == HOST;
        if self.lent > 0 || size <= NARROW || !near {
            return 0;
        }
        resize(&self.socket, size, INPUT.max(size / 2));
        self.lent = size;
        size
    }

    pub(super) fn opened(&mut self) {
        self.stage = Stage::Open;
        (self.passed, self.tight) = (self.through(), 0);
        self.edge = self.expected;
        self.tries = 0;
        self.ack = true;
        self.readable = true;
    }

    /// New data from Linux: `fresh` bytes after the `known` we have. false: the program only checked the link.
    #[inline]
    fn take_in(&mut self, id: u64, body: &[iovec], known: usize, fresh: usize) -> bool {
        let mut rest = Vec::new();
        let body = if known == 0 {
            body
        } else {
            cut(body, known, fresh, &mut rest);
            &rest
        };
        let used = self.answers(body, fresh);
        due::answered(id);
        self.batch.parts.extend_from_slice(body);
        self.batch.length += fresh;
        self.reorder();
        used
    }

    /// Gives the socket what came from Linux. If it has no room, copies the data to return the frames to Linux.
    #[inline]
    fn give(&mut self, id: u64, wire: &mut Wire, work: &mut Vec<Work>) {
        if self.blocked {
            self.save();
            for frame in self.batch.frames.drain(..) {
                wire.release(frame);
            }
        } else if self.writing == 0 && self.batch.length + self.backlog.len() > 0 {
            let (backlog, batch) = (take(&mut self.backlog), take(&mut self.batch));
            self.writing = backlog.len() + batch.length;
            let (socket, slow) = (self.socket.clone(), !backlog.is_empty());
            work.push(Work::Write { id, socket, backlog, batch, slow, broken: false });
        }
    }

    /// Which window to promise Linux if the socket has yet to take `waiting` bytes and `bulk` connections send a lot.
    #[inline]
    fn room(&mut self, waiting: usize, bulk: usize) -> usize {
        let most = self.most() / if self.bulk { bulk } else { 1 };
        let most = most.max(self.most().min(256 << 10));
        let left = (self.edge.wrapping_sub(self.expected) as i32).max(0) as usize;
        let room = left.max(most.saturating_sub(waiting));
        if room >= left + most / 4 && !self.guest_done {
            self.ack = true;
        }
        room
    }

    /// Sends Linux what has not been sent yet, not more than `turn` bytes. Returns true if there is more to send. A large piece is
    /// copied by the thread carry after it has let the lock go, and another thread reads the next one from the socket meanwhile. When
    /// there are several large streams, the threads carry are busy anyway, each with its own.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn send(
        &mut self,
        id: u64,
        turn: usize,
        room: usize,
        wire: &mut Wire,
        places: &mut Vec<(u16, iovec)>,
        full: &mut bool,
        flying: &mut usize,
        work: &mut Vec<Work>,
    ) -> bool {
        if self.filling {
            return false; // the order of the frames: those go first
        }
        let mut pieces = Vec::new();
        // A repeat is copied at once: Linux may confirm its beginning while the frame is being prepared, and new data would take the place.
        let fresh = self.sent == self.highest;
        let alone = *flying - self.counted < 128 << 10;
        let much = alone && fresh && turn > SHORT_TURN && self.buffer.len - self.sent > SHORT_TURN;
        // The window is closed: an extra byte makes Linux remind us what it is now.
        if take(&mut self.probe) && self.window == 0 && self.sent == 0 && self.buffer.len > 0 {
            let head = self.header(self.first, ACK, room, &[], 1);
            emit(wire, places, &head, self.buffer.part(0, 1));
            self.highest = self.highest.max(1);
        }

        let mut left = turn;
        let again = loop {
            let waiting = self.buffer.len - self.sent;
            let allowed = self.window.saturating_sub(self.sent);
            let most = 65000 / self.mss * self.mss;
            let size = waiting.min(allowed).min(most);
            if size == 0 || left == 0 {
                break left == 0 && size > 0;
            }
            // There is a lot in the queue without this connection. The next acknowledgment will wake it.
            let flying = *flying + self.sent - self.counted;
            if self.sent + size > 128 << 10 && flying + size > FLYING {
                break false;
            }
            // So much on the way is enough. The rest waits here and not in the queue of Linux in front of short requests.
            if self.sent + size > BUFFER {
                break false;
            }
            // The window is almost closed: wait until it opens instead of sending crumbs.
            if size < self.mss && size < waiting && self.sent > 0 {
                break false;
            }
            let seq = self.first.wrapping_add(self.sent as u32);
            let push = if size == waiting { PSH } else { 0 };
            let head = self.header(seq, ACK | push, room, &[], size);
            let body = self.buffer.part(self.sent, size);
            if much {
                let mut places = Vec::with_capacity(20);
                if !wire.reserve(head.len() + size, &mut places) {
                    *full = true;
                    break true;
                }
                let body = body.map(|part| iovec { iov_base: part.as_ptr() as _, iov_len: part.len() });
                pieces.push(Piece { head, places, body });
            } else if !emit(wire, places, &head, body) {
                *full = true;
                break true;
            }
            if self.sent == 0 {
                self.since = Instant::now();
            }
            // A repeat is older than what Linux has seen, so it takes the window only from an acknowledgement.
            (self.ack, self.edge) = (self.sent < self.farthest, self.expected.wrapping_add(room as u32));
            self.sent += size;
            self.highest = self.highest.max(self.sent);
            self.farthest = self.farthest.max(self.sent);
            left = left.saturating_sub(size);
        };
        *flying = *flying + self.sent - self.counted;
        self.counted = self.sent;
        if pieces.is_empty() {
            return again;
        }
        self.filling = true;
        work.push(Work::Fill { id, _memory: self.buffer.data.clone(), pieces });
        false // the rest, when these are gone
    }

    /// Sends an acknowledgement if one is awaited, and the end of the stream if everything is sent.
    #[inline]
    fn confirm(&mut self, room: usize, wire: &mut Wire, places: &mut Vec<(u16, iovec)>, full: &mut bool) {
        let fin = self.socket_done && self.sent == self.buffer.len && !self.fin_sent && !self.filling;
        if !fin && !self.ack {
            return;
        }
        // Linux takes a new window only from a frame no older than those it has seen, so a repeat carries the farthest
        // number sent: with an old one it would stall forever. The end of the stream takes a number too, but only the
        // end may pass the edge of the window. Nobody knows which fits, so both go until the end is repeated.
        let far = self.sent.max(self.farthest);
        let end = self.ended as usize;
        let [head, more] = if fin { [(far, FIN | ACK), (far + end, ACK)] } else { [(far + end, ACK), (far, ACK)] };
        let more = (self.ended && !self.fin_sent).then_some(more);
        for (sent, flags) in [Some(head), more].into_iter().flatten() {
            let head = self.header(self.first.wrapping_add(sent as u32), flags, room, &[], 0);
            if *full || !emit(wire, places, &head, [&[], &[]]) {
                (*full, self.ack) = (true, true);
                break;
            }
            if flags & FIN != 0 {
                (self.fin_sent, self.ended) = (true, true);
                if self.sent == 0 {
                    self.since = Instant::now();
                }
            }
            (self.ack, self.edge) = (false, self.expected.wrapping_add(room as u32));
        }
    }

    /// Asks for the socket to be read if there is something in it and buffer has enough room.
    #[inline]
    fn fetch(&mut self, id: u64, work: &mut Vec<Work>) {
        if !self.readable || self.reading || self.socket_done || self.broken.is_some() {
            return;
        }
        let ahead = if self.lent > 0 { AHEAD } else { BUFFER };
        let space = self.buffer.space(self.most().min(ahead));
        if space[0].iov_len > 0 {
            (self.reading, self.readable) = (true, false);
            let (socket, _memory) = (self.socket.clone(), self.buffer.data.clone());
            let near = self.published || *self.flow.1.ip() == HOST;
            work.push(Work::Read { id, socket, _memory, space, near, size: Ok(None) });
        }
    }

    /// Puts aside a chunk that has a gap before it. We hold no more than the window we promised.
    fn keep(&mut self, seq: u32, body: &[iovec], length: usize, fin: bool) {
        let ahead = seq.wrapping_sub(self.expected) as usize;
        let kept: usize = self.later.iter().map(|later| later.data.len()).sum();
        let again = self.later.iter().any(|l| l.seq == seq && l.data.len() == length && l.fin == fin);
        if again || self.guest_done || self.later.len() >= 1024 || ahead.max(kept) + length > self.most() {
            return;
        }
        let mut data = vec![0; length];
        gather(body, &mut data);
        self.later.push(Later { seq, data, fin });
    }

    /// Adds to batch the chunks whose turn has come.
    fn reorder(&mut self) {
        while !self.guest_done
            && let Some(at) = self.later.iter().position(|later| self.expected.wrapping_sub(later.seq) as i32 >= 0)
        {
            let Later { seq, data, fin } = self.later.swap_remove(at);
            let known = self.expected.wrapping_sub(seq) as usize;
            if known > data.len() {
                continue;
            }
            let fresh = data.len() - known;
            self.guest_done = fin;
            self.expected = self.expected.wrapping_add(fresh as u32 + fin as u32);
            if fresh > 0 {
                self.batch.parts.push(iovec { iov_base: data[known..].as_ptr() as _, iov_len: fresh });
                self.batch.length += fresh;
                self.batch.copies.push(data);
            }
        }
    }

    /// The connection has not had such a number and cannot have it yet: the frame is left from an old one on its ports.
    fn alien(&mut self, seq: u32) -> bool {
        // The numbers repeat every 4 GB.
        if self.expected.wrapping_sub(self.start) > 1 << 30 {
            self.start = self.expected.wrapping_sub(1 << 29);
        }
        seq.wrapping_sub(self.start) > self.expected.wrapping_sub(self.start) + WINDOW as u32
    }

    /// Whether everything sent before the reset has arrived. `end` is the number where Linux reset it, if known.
    fn whole(&self, end: Option<u32>) -> bool {
        self.guest_done || end.is_some_and(|end| self.expected.wrapping_sub(end) as i32 >= 0)
    }

    fn acknowledged(&mut self, ack: u32, window: usize, empty: bool) {
        let done = ack.wrapping_sub(self.first) as usize;
        if done > self.highest + self.ended as usize {
            return;
        }
        // While the program in the container does not read, the window is closed and may be checked less often.
        self.tries = if window == 0 { self.tries.min(6) } else { 0 };
        if done == 0 {
            // Three identical acknowledgements in a row: Linux did not get a chunk.
            if empty && window == self.window && self.sent > 0 {
                self.repeats += 1;
                if self.repeats == 3 {
                    self.rewind();
                }
            }
        } else {
            let data = done.min(self.buffer.len);
            self.fin_received |= done > data;
            self.fin_sent |= self.fin_received; // the acknowledgement may come after the repeat has begun
            self.buffer.drop_first(data);
            self.first = self.first.wrapping_add(data as u32);
            self.sent = self.sent.saturating_sub(data);
            self.highest = self.highest.saturating_sub(data);
            self.farthest = self.farthest.saturating_sub(data);
            self.repeats = 0;
            self.since = Instant::now();
        }
        self.window = window;
    }

    /// Start sending again from the first unacknowledged byte.
    fn rewind(&mut self) {
        self.sent = 0;
        self.greeted = false;
        self.fin_sent &= self.fin_received;
    }

    /// Linux did not acknowledge the data in time: we send it again. false: we have repeated it enough already.
    pub(super) fn retry(&mut self, now: Instant, mute: &mut usize) -> bool {
        self.tries += 1;
        if self.tries > 12 {
            // If the container is finished and removed, there may be nobody to acknowledge our end of stream.
            if self.stage == Stage::Open && !self.guest_done {
                *mute += 1;
                if *mute <= 20 {
                    note(&self.silence());
                }
            }
            return false;
        }
        self.since = now;
        self.rewind();
        self.probe = self.window == 0;
        true
    }

    /// Is a neighbor's share too small for it: checked every `elapsed`, and it must be so several times in a row.
    pub(super) fn cramped(&mut self, share: usize, elapsed: Duration) -> bool {
        // How much data was on the way at a time. If more than half of the share, the share may be what holds it.
        // With one who does not read this happens once: it fills everything on the way and stops.
        let passed = self.through().wrapping_sub(self.passed) as usize;
        let tight = passed * self.delay / elapsed.as_millis() as usize > share / 2;
        (self.passed, self.tight) = (self.through(), if tight { self.tight.saturating_add(1) } else { 0 });
        self.tight >= 3
    }

    /// Tells Linux that the other side is alive. We know it from macOS, so macOS has to ask almost as often as Linux
    /// does. On its own it would begin after two hours, but an internet connection may have died while the Mac slept.
    fn vouch(&mut self) {
        self.ack = true;
        let Some(last) = self.vouched.replace(Instant::now()) else { return };
        let pause = SILENCE.max(last.elapsed().as_secs() as i32);
        let (socket, mut now, mut size) = (self.socket.as_raw_fd(), 0i32, 4);
        // SAFETY: `size` is the size of `now`, macOS writes no more.
        unsafe { libc::getsockopt(socket, libc::IPPROTO_TCP, libc::TCP_KEEPALIVE, (&raw mut now).cast(), &mut size) };
        // Every change of the setting starts the count anew, so change it only to ask more often.
        if pause < now {
            option(socket, libc::IPPROTO_TCP, libc::TCP_KEEPALIVE, &pause);
        }
    }

    /// How much unsent data we can keep.
    pub(super) fn most(&self) -> usize {
        self.share.unwrap_or(WINDOW)
    }

    /// How much data of Linux the socket has not taken yet, including what is being given to it now.
    pub(super) fn waiting(&self) -> usize {
        self.backlog.len() + self.batch.length + self.writing
    }

    /// What the socket has long been ready for without a word of it. Then we wait a little: it may be in the queue.
    pub(super) fn unsaid(&mut self, now: Instant) -> i16 {
        let through = self.through();
        if through != self.seen {
            (self.seen, self.look, self.looks, self.unsaid) = (through, now + STILL, 0, false);
        }
        // We look at all those whose time is near at once, so as not to wake up for each.
        let near = if self.unsaid { Duration::ZERO } else { STILL * (1 << self.looks) / 2 };
        if now + near < self.look {
            return 0;
        }
        let over = self.socket_done || self.broken.is_some() || self.aborted;
        let deaf = self.stage == Stage::Open && !(self.readable || self.reading || over);
        let stuck = self.stage == Stage::Connecting || self.blocked;
        let events = if deaf { libc::POLLIN } else { 0 } | if stuck { libc::POLLOUT } else { 0 };
        let mut socket = libc::pollfd { fd: self.socket.as_raw_fd(), events, revents: 0 };
        let mut ready = 0;
        // SAFETY: one entry, and it lives longer than the call.
        if events != 0 && unsafe { libc::poll(&mut socket, 1, 0) } > 0 {
            // poll has its own word for a cut connection, even if nobody asked about it. Then everything is ready.
            ready = if socket.revents & events != 0 { socket.revents & events } else { events };
        }
        if ready != 0 && !replace(&mut self.unsaid, true) {
            self.look = now + RETRY;
            return 0;
        }
        self.unsaid = false;
        self.looks = if ready == 0 { 3.min(self.looks + 1) } else { 0 };
        self.look = now + STILL * (1 << self.looks);
        ready
    }

    /// For the log: Linux acknowledged none of the repeats, the connection has to end. These numbers help to find out why.
    fn silence(&self) -> String {
        format!(
            "Linux doesn't answer in the connection {:?}, so it ends: sent {} of {} bytes (the most {}), window {}, {} bytes for the Mac, blocked {}",
            self.flow,
            self.sent,
            self.buffer.len,
            self.highest,
            self.window,
            self.waiting(),
            self.blocked
        )
    }

    /// How many bytes went through the socket in both directions. Every connection counts from its own start.
    pub(super) fn through(&self) -> u32 {
        let sent = self.expected.wrapping_sub(self.waiting() as u32);
        sent.wrapping_add(self.first).wrapping_add(self.buffer.len as u32)
    }

    /// Copies data out of the memory of Linux in order to give the frames back to it.
    fn save(&mut self) {
        copy(&mut self.batch.parts, &mut self.backlog);
        self.batch.copies.clear();
        self.batch.length = 0;
    }

    /// `size` bytes have just been read. Returns false if they have a request to another name.
    pub(super) fn same_name(&mut self, size: usize) -> bool {
        let Some(talk) = &mut self.talk else { return true };
        self.buffer.part(self.buffer.len - size, size).into_iter().all(|part| talk.read(part))
    }

    /// The client from the Mac sent `size` more bytes, they are at the end of buffer. false: it only checked the link.
    pub(super) fn asks(&mut self, size: usize) -> bool {
        if !self.published || self.web == Some(true) && size > SHORT {
            return self.published;
        }
        let tail = |size: usize| self.buffer.part(self.buffer.len - size, size).concat();
        let web = *self.web.get_or_insert_with(|| {
            let head = String::from_utf8_lossy(&tail(size.min(16 << 10))).to_ascii_lowercase();
            head.contains("\r\nupgrade: websocket\r\n")
        });
        self.asked = (!web).then(Instant::now);
        !(web && self.said[1].again(&tail(size), Instant::now()))
    }

    /// The program in the container sent `size` bytes. false: it only checked the link.
    fn answers(&mut self, body: &[iovec], size: usize) -> bool {
        self.asked = None;
        if self.web != Some(true) || size > SHORT {
            return true;
        }
        let mut data = vec![0; size];
        gather(body, &mut data);
        !self.said[0].again(&data, Instant::now())
    }

    fn header(&self, seq: u32, flags: u8, room: usize, options: &[u8], length: usize) -> Vec<u8> {
        let window = if flags & SYN != 0 { room } else { room >> SCALE };
        let ack = if flags & ACK != 0 { self.expected } else { 0 };
        tcp_header(&self.flow, self.mss, seq, ack, flags, window.min(65535) as u16, options, length)
    }
}

/// The last WebSocket message one way: which one, when and how long after the previous one.
#[derive(Default)]
pub(super) struct Said {
    pub(super) hash: u64,
    pub(super) at: Option<Instant>,
    pub(super) gap: Duration,
}

impl Said {
    /// The same message at the usual time? This is how an open tab checks the link (Vite every 30 seconds,
    /// Next.js every 2.5), and that does not count as use of the project.
    pub(super) fn again(&mut self, frame: &[u8], now: Instant) -> bool {
        // The client encrypts a message with a new key every time, the key lies before the text.
        let start = if frame.get(1).is_some_and(|size| size & 0x7f == 126) { 4 } else { 2 };
        let mut hasher = DefaultHasher::new();
        match (frame.get(1), frame.get(start..start + 4)) {
            (Some(size), Some(key)) if size & 0x80 != 0 => {
                let text = frame[start + 4..].iter().zip(key.iter().cycle()).map(|(byte, key)| byte ^ key);
                (&frame[..start], text.collect::<Vec<u8>>()).hash(&mut hasher);
            }
            _ => frame.hash(&mut hasher),
        }
        let hash = hasher.finish();
        let gap = self.at.map_or(Duration::ZERO, |at| now - at);
        let usual = hash == self.hash && !self.gap.is_zero() && gap <= self.gap * 2 + Duration::from_secs(1);
        *self = Said { hash, at: Some(now), gap };
        usual
    }
}
