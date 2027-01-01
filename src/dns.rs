//! DNS for the virtual machine through the macOS service, so names from a VPN, /etc/hosts and
//! /etc/resolver are visible in containers too.

use std::{
    collections::{HashMap, VecDeque},
    ffi::{CStr, CString, c_char, c_void},
    ptr::null_mut,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use crate::{
    clock,
    net::HOST,
    proxy,
    threads::{lock, try_spawn},
};

const PATIENCE: Duration = Duration::from_secs(8);
/// How many questions we look into at once, each in a thread of its own. The rest wait in a queue: a
/// container may ask any number of them, and the macOS service can be busy with each for up to PATIENCE.
pub const TOGETHER: usize = if cfg!(test) { 4 } else { 256 };
const QUEUE: usize = 4096;
/// After this time Linux asks again (resolv.conf, timeout), and the old question is not needed any more.
const STALE: Duration = Duration::from_secs(5);
/// So many open lines we keep (see Lines): each has a descriptor here and a question of its own in the service of macOS.
const LINES: usize = if cfg!(test) { 4 } else { 64 };
/// For so long a line waits for the next question like it.
const LINGER: Duration = Duration::from_secs(30);
/// Longer than this we do not answer from it, even if the service is silent. Past an alias (CNAME) the service stops watching.
const LIFE: Duration = Duration::from_secs(60);
const ALIAS_LIFE: Duration = Duration::from_secs(5);
const HEADER: usize = 12;
const A: u16 = 1;
const CNAME: u16 = 5;
const AAAA: u16 = 28;
const OPT: u16 = 41;

// dns_sd.h
const MORE: u32 = 0x1;
const ADDED: u32 = 0x2;
const INTERMEDIATES: u32 = 0x1000;
const NO_NAME: i32 = -65538;
const NO_RECORD: i32 = -65554;
type Reply = extern "C" fn(*mut c_void, u32, u32, i32, *const c_char, u16, u16, u16, *const c_void, u32, *mut c_void);

unsafe extern "C" {
    fn DNSServiceQueryRecord(
        service: *mut *mut c_void,
        flags: u32,
        interface: u32,
        name: *const c_char,
        kind: u16,
        class: u16,
        reply: Reply,
        context: *mut c_void,
    ) -> i32;
    fn DNSServiceRefSockFD(service: *mut c_void) -> i32;
    fn DNSServiceProcessResult(service: *mut c_void) -> i32;
    fn DNSServiceRefDeallocate(service: *mut c_void);
}

#[derive(Default)]
struct Answers {
    kind: u16,
    records: Vec<u8>,
    count: u16,
    /// Where in records the lifetimes of the records are.
    ages: Vec<usize>,
    /// The shortest lifetime of a record. For a name without an address, how long that is true. In seconds.
    ttl: u32,
    alias: bool,
    /// DNS response code, once the answer is complete.
    code: Option<u8>,
    /// After a complete answer the service has said something else.
    changed: bool,
}

/// A question that the service of macOS still keeps open.
struct Service(*mut c_void);

// SAFETY: only the one who has this question now talks to the service, and there is always one.
unsafe impl Send for Service {}

impl Drop for Service {
    fn drop(&mut self) {
        // SAFETY: we have opened it (ask) and close it once. The handler is called only from DNSServiceProcessResult, not from here.
        unsafe { DNSServiceRefDeallocate(self.0) }
    }
}

/// An open line: an answer and the questions it rests on. Having got the answer, we do not hang up. Then the service itself says
/// when it is no longer true: its time is over, the network has changed, a VPN is on, /etc/hosts was edited. While the service is
/// silent, the answer is what it would say now, and there is no need to ask.
pub struct Line {
    services: Vec<Service>,
    answers: Answers,
    /// By a clock that goes on while the Mac sleeps: it may wake up in another network.
    since: Duration,
    used: Instant,
}

impl Line {
    fn new(services: Vec<Service>, answers: Answers) -> Option<Self> {
        let fit = !services.is_empty() && matches!(answers.code, Some(0 | 3)) && !answers.changed && answers.ttl > 0;
        fit.then(|| Line { services, answers, since: clock::always(), used: Instant::now() })
    }

    fn age(&self) -> Duration {
        clock::always().saturating_sub(self.since)
    }

    /// Is the answer still true? Any word of the service means that we have to ask anew.
    fn holds(&self) -> bool {
        let life = if self.answers.alias { ALIAS_LIFE } else { LIFE };
        if self.age() >= life.min(Duration::from_secs(self.answers.ttl.into())) {
            return false;
        }
        // Behind a proxy a name without an address may get one (proxy::stand_in).
        if self.answers.count == 0 && proxy::active() {
            return false;
        }
        self.services.iter().all(|service| {
            // SAFETY: the question is open while `service` lives. One record, and it lives longer than the call.
            unsafe {
                let mut poll = libc::pollfd { fd: DNSServiceRefSockFD(service.0), events: libc::POLLIN, revents: 0 };
                libc::poll(&mut poll, 1, 0) == 0
            }
        })
    }
}

/// Open lines by question, word for word. The same processor of Linux that has brought the question answers from them.
#[derive(Default)]
pub struct Lines(HashMap<Vec<u8>, Line>);

impl Lines {
    pub fn keep(&mut self, query: &[u8], line: Line) {
        let Some((_, end)) = question(query) else { return };
        if self.0.len() >= LINES && !self.0.contains_key(&query[HEADER..end]) {
            let oldest = self.0.iter().min_by_key(|(_, line)| line.used).map(|(key, _)| key.clone());
            oldest.and_then(|key| self.0.remove(&key));
        }
        self.0.insert(query[HEADER..end].to_vec(), line);
    }

    /// The answer, if a line is open for this question and it is still true.
    pub fn answer(&mut self, query: &[u8]) -> Option<Vec<u8>> {
        if self.0.is_empty() || query.get(2)? & 0x78 != 0 {
            return None;
        }
        let (_, end) = question(query)?;
        let line = self.0.get_mut(&query[HEADER..end])?;
        if !line.holds() {
            self.0.remove(&query[HEADER..end]);
            return None;
        }
        line.used = Instant::now();
        Some(reply(query, end, &line.answers, line.age().as_secs() as u32, udp_limit(query)))
    }

    /// Hangs up where nobody has asked for a while.
    pub fn hang_up(&mut self, now: Instant) {
        self.0.retain(|_, line| now.saturating_duration_since(line.used) < LINGER);
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

type Question = Box<dyn FnOnce() + Send>;

/// Questions that are answered in threads of their own.
#[derive(Default)]
pub struct Questions(Mutex<Waiting>);

#[derive(Default)]
struct Waiting {
    /// How many threads are answering now.
    busy: usize,
    queue: VecDeque<(Instant, Question)>,
}

impl Questions {
    /// A question too many is dropped, as a network would do: the program will repeat it.
    pub fn ask(self: &Arc<Self>, question: Question) {
        let mut waiting = lock(&self.0);
        if waiting.busy == TOGETHER {
            if waiting.queue.len() < QUEUE {
                waiting.queue.push_back((Instant::now(), question));
            }
            return;
        }
        waiting.busy += 1;
        drop(waiting);
        let questions = self.clone();
        let started = try_spawn(move || {
            question();
            while let Some(question) = questions.next() {
                question();
            }
        });
        if started.is_err() {
            lock(&self.0).busy -= 1;
        }
    }

    /// The next one in the queue. None: there are no more questions, and the thread is not needed.
    fn next(&self) -> Option<Question> {
        let mut waiting = lock(&self.0);
        while let Some((asked, question)) = waiting.queue.pop_front() {
            if asked.elapsed() < STALE {
                return Some(question);
            }
        }
        waiting.busy -= 1;
        None
    }
}

/// Answers a request. An answer longer than `limit` is replaced by a request to repeat over TCP. With the answer it returns the
/// line that it rests on, if that is worth keeping open.
pub fn answer(query: &[u8], limit: usize) -> Option<(Vec<u8>, Option<Line>)> {
    let (name, end) = question(query)?;
    let kind = u16::from_be_bytes([query[end - 4], query[end - 3]]);
    let mut answers = Answers { kind, ..Default::default() };
    let mut services = Vec::new();
    if query[2] & 0x78 != 0 {
        answers.code = Some(4); // not a name query
    } else if is_host(&name) {
        if kind == A {
            answers.add(&name, A, 1, 60, &HOST.octets());
        }
        answers.code = Some(0);
    } else if kind == AAAA {
        answers.code = Some(0); // the virtual machine has no IPv6
    } else {
        let service;
        (service, answers) = ask(&name, kind);
        services.extend(service);
        // macOS does not tell a name without an address from a name that does not exist, but programs do.
        if kind == A && answers.code == Some(0) && answers.count == 0 {
            let (service, other) = ask(&name, AAAA);
            services.extend(service);
            if other.code == Some(0) && other.count == 0 {
                answers.code = Some(3);
            }
            answers.changed |= other.changed || other.code.is_none();
            answers.ttl = answers.ttl.min(other.ttl);
        }
        if kind == A
            && answers.count == 0
            && let Some(address) = proxy::stand_in(&name)
        {
            answers.add(&name, A, 1, 5, &address);
            answers.code = Some(0);
            services.clear(); // the service does not know about this address
        }
    }
    let reply = reply(query, end, &answers, 0, limit);
    Some((reply, Line::new(services, answers)))
}

/// Puts an answer together from records that are already `age` seconds old.
fn reply(query: &[u8], end: usize, answers: &Answers, age: u32, limit: usize) -> Vec<u8> {
    let mut reply = query[..end].to_vec();
    reply[2] = 0x80 | query[2] & 0x79; // an answer, with recursion if the client asked for it
    reply[3] = 0x80 | answers.code.unwrap_or(2); // 2: the service did not answer
    reply[6..HEADER].fill(0);
    if end + answers.records.len() > limit {
        reply[2] |= 2;
        return reply;
    }
    reply[6..8].copy_from_slice(&answers.count.to_be_bytes());
    reply.extend(&answers.records);
    for at in answers.ages.iter().map(|at| end + at) {
        let ttl = u32::from_be_bytes([reply[at], reply[at + 1], reply[at + 2], reply[at + 3]]);
        reply[at..at + 4].copy_from_slice(&ttl.saturating_sub(age).to_be_bytes());
    }
    reply
}

/// Whether we can answer without asking macOS.
pub fn known(query: &[u8]) -> bool {
    let ours = |(name, end): (String, usize)| is_host(&name) || query[end - 4..end - 2] == AAAA.to_be_bytes();
    question(query).is_none_or(ours)
}

/// How large an answer the client accepts over UDP.
pub fn udp_limit(query: &[u8]) -> usize {
    let Some((_, end)) = question(query) else { return 512 };
    match query[end..] {
        [0, a, b, c, d, ..] if u16::from_be_bytes([a, b]) == OPT => (u16::from_be_bytes([c, d]) as usize).max(512),
        _ => 512,
    }
}

/// The name from the query as text and the place where the question ends.
fn question(query: &[u8]) -> Option<(String, usize)> {
    if query.len() < HEADER || query[4..6] != [0, 1] || query[2] & 0x80 != 0 {
        return None;
    }
    let (mut name, mut at) = (String::new(), HEADER);
    loop {
        let size = *query.get(at).filter(|_| at < HEADER + 255)? as usize; // names are never longer
        at += 1;
        if size == 0 {
            break;
        }
        for &byte in query.get(at..at + size).filter(|_| size < 64)? {
            match byte {
                b'.' | b'\\' => name.extend(['\\', byte as char]),
                b'!'..=b'~' => name.push(byte as char),
                _ => name.push_str(&format!("\\{byte:03}")),
            }
        }
        name.push('.');
        at += size;
    }
    if name.is_empty() {
        name.push('.');
    }
    (query.len() >= at + 4).then_some((name, at + 4))
}

/// The names by which containers know the Mac: in Docker Desktop, current and old, in Podman and in OrbStack.
/// macOS itself would resolve docker.for.mac.localhost to 127.0.0.1, and that is the container itself.
fn is_host(name: &str) -> bool {
    const HOST_NAMES: [&str; 6] = [
        "host.docker.internal.", "gateway.docker.internal.", "docker.for.mac.localhost.", "docker.for.mac.host.internal.",
        "host.containers.internal.", "host.orb.internal.",
    ];
    HOST_NAMES.iter().any(|own| own.eq_ignore_ascii_case(name))
}

/// Asks the service of macOS. With the answer it returns the question itself, still open.
fn ask(name: &str, kind: u16) -> (Option<Service>, Answers) {
    let mut answers = Answers { kind, ttl: u32::MAX, ..Default::default() };
    let Ok(name) = CString::new(name) else { return (None, answers) };
    let mut service = null_mut();
    let context = (&raw mut answers).cast();
    // SAFETY: `answers` lives longer than this conversation, and the handler is called only from DNSServiceProcessResult, that is in
    // this thread and before the loop ends. Nobody else calls this function: an open line is only listened to (Line::holds).
    unsafe {
        if DNSServiceQueryRecord(&mut service, INTERMEDIATES, 0, name.as_ptr(), kind, 1, on_record, context) != 0 {
            return (None, answers);
        }
        let service = Service(service);
        // Behind a proxy, only the proxy may know the name, and then there is nothing to wait for.
        let patience = if proxy::active() { PATIENCE / 4 } else { PATIENCE };
        let started = Instant::now();
        // Through context the reply changes answers while the service works.
        while (*context.cast::<Answers>()).code.is_none() {
            let left = patience.saturating_sub(started.elapsed()).as_millis() as i32;
            let mut poll = libc::pollfd { fd: DNSServiceRefSockFD(service.0), events: libc::POLLIN, revents: 0 };
            if left == 0 || libc::poll(&mut poll, 1, left) <= 0 || DNSServiceProcessResult(service.0) != 0 {
                break;
            }
        }
        (Some(service), answers)
    }
}

extern "C" fn on_record(
    _: *mut c_void,
    flags: u32,
    _: u32,
    error: i32,
    name: *const c_char,
    kind: u16,
    class: u16,
    size: u16,
    data: *const c_void,
    ttl: u32,
    context: *mut c_void,
) {
    // SAFETY: this is `answers` from `ask`: while the handler runs, `ask` stands still and does not touch it.
    let answers = unsafe { &mut *context.cast::<Answers>() };
    if answers.code.is_some() {
        answers.changed = true;
    }
    match error {
        0 => {
            if flags & ADDED == 0 {
                answers.changed = true;
            } else {
                // SAFETY: macOS keeps the name with a zero at the end until the handler returns.
                let name = unsafe { CStr::from_ptr(name) }.to_string_lossy();
                let data = match data.is_null() {
                    true => &[],
                    // SAFETY: macOS keeps `size` bytes at this address until the handler returns.
                    false => unsafe { std::slice::from_raw_parts(data.cast(), size as usize) },
                };
                answers.add(&name, kind, class, ttl, data);
            }
            // Aliases arrive before the record itself.
            if flags & MORE == 0 && kind == answers.kind {
                answers.code = Some(0);
            }
        }
        NO_NAME => (answers.code, answers.ttl) = (Some(3), answers.ttl.min(ttl)),
        NO_RECORD => (answers.code, answers.ttl) = (Some(0), answers.ttl.min(ttl)),
        _ => answers.code = Some(2),
    }
}

impl Answers {
    fn add(&mut self, name: &str, kind: u16, class: u16, ttl: u32, data: &[u8]) {
        encode(name, &mut self.records);
        self.records.extend(kind.to_be_bytes());
        self.records.extend(class.to_be_bytes());
        self.ages.push(self.records.len());
        self.records.extend(ttl.to_be_bytes());
        self.records.extend((data.len() as u16).to_be_bytes());
        self.records.extend(data);
        self.count += 1;
        self.ttl = self.ttl.min(ttl);
        self.alias |= kind == CNAME;
    }
}

/// A name as text in DNS format. A dot inside a label is written as `\.`, other bytes as `\DDD`.
fn encode(name: &str, to: &mut Vec<u8>) {
    let mut label = Vec::new();
    let mut bytes = name.bytes();
    while let Some(byte) = bytes.next() {
        match byte {
            b'.' if !label.is_empty() => {
                to.push(label.len().min(63) as u8);
                to.extend(label.drain(..).take(63));
            }
            b'.' => {}
            b'\\' => match bytes.next() {
                Some(digit @ b'0'..=b'9') => {
                    let mut value = (digit - b'0') as u32;
                    for next in bytes.by_ref().take(2) {
                        value = value * 10 + next.wrapping_sub(b'0') as u32;
                    }
                    label.push(value as u8);
                }
                Some(other) => label.push(other),
                None => {}
            },
            _ => label.push(byte),
        }
    }
    if !label.is_empty() {
        to.push(label.len().min(63) as u8);
        to.extend(label.into_iter().take(63));
    }
    to.push(0);
}

#[cfg(test)]
mod tests {
    use std::{
        process::{Command, Stdio},
        sync::{
            RwLock,
            atomic::{AtomicUsize, Ordering::Relaxed},
        },
        thread::sleep,
    };

    use super::*;

    /// The network has changed or a VPN is on, and the same name has another address. The old one is not kept anywhere.
    #[test]
    fn forgets_old_addresses() {
        let name = format!("geckon-{}.local.", std::process::id());
        let mut query = vec![0, 7, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0];
        encode(&name, &mut query);
        query.extend([0, A as u8, 0, 1]);
        for address in ["10.1.2.3", "10.9.8.7"] {
            // With -lo the name is visible only on this Mac, the network is not told about it.
            let mut publisher = Command::new("dns-sd")
                .args(["-lo", "-P", "geckon", "_http._tcp", "local", "80", &name, address])
                .stdout(Stdio::null())
                .spawn()
                .unwrap();
            let wanted = address.parse::<std::net::Ipv4Addr>().unwrap().octets();
            let found = (0..10).any(|_| answer(&query, 512).is_some_and(|(reply, _)| reply.ends_with(&wanted)));
            publisher.kill().and_then(|_| publisher.wait()).unwrap();
            assert!(found, "{address}");
        }
    }

    /// While the service of macOS is silent, the open line answers, and as soon as the address has changed, there is silence on it.
    #[test]
    fn an_open_line_hears_changes() {
        let name = format!("geckon-line-{}.local.", std::process::id());
        let mut query = vec![0, 7, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0];
        encode(&name, &mut query);
        query.extend([0, A as u8, 0, 1]);
        let mut lines = Lines::default();
        for address in ["10.1.2.3", "10.9.8.7"] {
            let mut publisher = Command::new("dns-sd")
                .args(["-lo", "-P", "geckon-line", "_http._tcp", "local", "80", &name, address])
                .stdout(Stdio::null())
                .spawn()
                .unwrap();
            let wanted = address.parse::<std::net::Ipv4Addr>().unwrap().octets();
            let found = (0..10).any(|_| {
                let Some((reply, line)) = answer(&query, 512) else { return false };
                line.into_iter().for_each(|line| lines.keep(&query, line));
                reply.ends_with(&wanted)
            });
            let held = (0..20).all(|_| {
                sleep(Duration::from_millis(5));
                lines.answer(&query).is_some_and(|reply| reply.ends_with(&wanted))
            });
            publisher.kill().and_then(|_| publisher.wait()).unwrap();
            assert!(found && held, "{address}");
            let late = Instant::now() + Duration::from_secs(20);
            while lines.answer(&query).is_some() {
                assert!(Instant::now() < late, "{address} is not true any more");
                sleep(Duration::from_millis(1));
            }
        }
    }

    #[test]
    fn lines_age_and_give_way() {
        let query = |letter: u8| [0, 7, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 1, letter, 0, 0, A as u8, 0, 1];
        let line = |ttl: u32, age: u64| {
            let mut answers = Answers { kind: A, ttl: u32::MAX, code: Some(0), ..Default::default() };
            answers.add("a.", A, 1, ttl, &[10, 1, 2, 3]);
            let age = Duration::from_secs(age);
            Line { services: Vec::new(), answers, since: clock::always() - age, used: Instant::now() - age }
        };
        let mut lines = Lines::default();
        // The lifetime of a record goes on here too, and when it is over, we ask again.
        lines.keep(&query(b'a'), line(50, 20));
        assert!(lines.answer(&query(b'a')).unwrap().ends_with(&[0, 0, 0, 30, 0, 4, 10, 1, 2, 3]));
        lines.keep(&query(b'a'), line(20, 20));
        assert!(lines.answer(&query(b'a')).is_none() && lines.is_empty());
        lines.keep(&query(b'a'), line(9999, LIFE.as_secs()));
        assert!(lines.answer(&query(b'a')).is_none());

        // The one that was asked longest ago makes room.
        for letter in 0..=LINES as u8 {
            lines.keep(&query(b'a' + letter), line(50, 20 - letter as u64));
        }
        assert!(lines.answer(&query(b'a')).is_none() && lines.answer(&query(b'b')).is_some());
        assert_eq!(lines.0.len(), LINES);
        lines.hang_up(Instant::now() + LINGER - Duration::from_secs(5));
        assert_eq!(lines.0.len(), 1);
        lines.hang_up(Instant::now() + LINGER);
        assert!(lines.is_empty());
    }

    #[test]
    fn a_crowd_of_questions_waits_its_turn() {
        let (questions, gate) = (Arc::new(Questions::default()), Arc::new(RwLock::new(())));
        let counts = Arc::new([const { AtomicUsize::new(0) }; 3]);
        let [now, most, answered] = &*counts;
        let until = |ready: &dyn Fn() -> bool| {
            let late = Instant::now() + Duration::from_secs(20);
            while !ready() {
                assert!(Instant::now() < late);
                sleep(Duration::from_millis(1));
            }
        };

        let shut = gate.write().unwrap();
        for _ in 0..TOGETHER * 3 {
            let (gate, counts) = (gate.clone(), counts.clone());
            questions.ask(Box::new(move || {
                let [now, most, answered] = &*counts;
                most.fetch_max(now.fetch_add(1, Relaxed) + 1, Relaxed);
                drop(gate.read());
                now.fetch_sub(1, Relaxed);
                answered.fetch_add(1, Relaxed);
            }));
        }
        until(&|| now.load(Relaxed) == TOGETHER);
        {
            let mut waiting = lock(&questions.0);
            assert_eq!(waiting.queue.len(), TOGETHER * 2);
            waiting.queue[0].0 -= STALE; // this one has waited too long, the rest have not, even if the Mac is busy now
            waiting.queue.iter_mut().skip(1).for_each(|(asked, _)| *asked += Duration::from_secs(60));
        }
        drop(shut);
        until(&|| lock(&questions.0).busy == 0);
        assert_eq!((most.load(Relaxed), answered.load(Relaxed)), (TOGETHER, TOGETHER * 3 - 1));

        // The threads are gone, and the next question starts a new one.
        let counts = counts.clone();
        questions.ask(Box::new(move || _ = counts[0].fetch_add(1, Relaxed)));
        until(&|| now.load(Relaxed) == 1);
    }
}
