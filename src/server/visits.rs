//! Clients that are connected to sites through our port now.
//!
//! Browsers keep connections open for the next request. Such a silent one must not keep the project awake, but a request
//! without its answer yet, a long download and a WebSocket must.

use std::{
    collections::HashSet,
    io::Result,
    net::{IpAddr, Shutdown, SocketAddr, TcpStream},
    ops::Deref,
    sync::{Arc, Mutex},
    time::Duration,
};

use crate::{clock::always, connections::Flow, socket, system::give_back, threads::lock};

/// How long we keep a connection on which nothing is asked. Browsers close them themselves after a minute or two.
const SPARE: Duration = Duration::from_secs(75);
/// How long nothing may come in the middle of a request, or of an answer when the client has already left.
const PATIENCE: Duration = Duration::from_secs(300);
/// How long the beginning of a request may take.
const GREETING: Duration = Duration::from_secs(30);
/// How many clients there may be at once: every one costs a thread and up to 200 KB of memory. server/geckon.service allows
/// twice as many threads, so there are always some left to wake the projects.
const MOST: usize = 2000;
/// After so many clients have come or left it is worth looking for memory that nobody uses. When nobody comes or leaves at the
/// moment, a few are enough.
const CROWD: usize = 100;
const FEW: usize = 10;

static VISITS: Mutex<Vec<Arc<Visit>>> = Mutex::new(Vec::new());
static COUNT: Mutex<Count> = Mutex::new(Count::NOBODY);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum State {
    /// The beginning of a request, up to the end of its headers.
    Greeting,
    /// The rest of a request.
    Asking,
    /// The answer has not come whole, or this is a WebSocket.
    Waiting,
    /// The same, but the client has ended its side: most likely it has left.
    Left,
    /// Everything has been said.
    Silent,
}

pub struct Visit {
    client: TcpStream,
    from: IpAddr,
    now: Mutex<Now>,
}

struct Now {
    state: State,
    /// When it became like this, and for Asking and Left when the last piece came.
    since: Duration,
    /// The connection with the container: our end of it and the other end.
    way: Option<(TcpStream, SocketAddr, SocketAddr)>,
}

/// A place among the visitors. It is free again as soon as this is gone, whatever has happened to the thread that had it.
pub struct Seat(Arc<Visit>);

impl Deref for Seat {
    type Target = Visit;

    fn deref(&self) -> &Visit {
        &self.0
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        lock(&VISITS).retain(|visit| !Arc::ptr_eq(visit, &self.0));
    }
}

impl Visit {
    /// None: there are too many.
    pub fn begin(client: &TcpStream, from: IpAddr) -> Option<Seat> {
        let now = Mutex::new(Now { state: State::Greeting, since: always(), way: None });
        let visit = Arc::new(Visit { client: client.try_clone().ok()?, from, now });
        let mut all = lock(&VISITS);
        make_room(&mut all, MOST).then(|| {
            all.push(visit.clone());
            let mut count = lock(&COUNT);
            count.most = count.most.max(all.len());
            Seat(visit)
        })
    }

    pub fn leads(&self, server: &TcpStream) -> Result<()> {
        let way = (server.try_clone()?, server.local_addr()?, server.peer_addr()?);
        lock(&self.now).way = Some(way);
        Ok(())
    }

    pub fn is(&self, state: State) {
        let mut now = lock(&self.now);
        if now.state != state || matches!(state, State::Asking | State::Left) {
            (now.state, now.since) = (state, always());
        }
    }

    fn overdue(&self, time: Duration) -> bool {
        let now = lock(&self.now);
        let limit = match now.state {
            State::Greeting => GREETING,
            State::Asking | State::Left => PATIENCE,
            State::Waiting => return false,
            State::Silent => SPARE,
        };
        // The container has said everything, but a client on a slow line may still be taking it.
        time.saturating_sub(now.since) > limit && !(now.state == State::Silent && socket::unsent(&self.client))
    }

    /// Ends the connection with the container. The thread that serves this client learns about it from its socket, passes on what
    /// is left of the answer and says goodbye.
    fn hang_up(&self) {
        if let Some((server, ..)) = &lock(&self.now).way {
            let _ = server.shutdown(Shutdown::Both);
        }
    }

    /// Ends both connections at once.
    fn close(&self) {
        let _ = self.client.shutdown(Shutdown::Both);
        self.hang_up();
    }
}

/// When all places are taken, the one on which nothing has happened for the longest time gives its own away. A browser connects
/// again as soon as it needs to, and a robot that only pretends to ask must not keep the others out. False: everybody is busy.
fn make_room(all: &mut Vec<Arc<Visit>>, most: usize) -> bool {
    if all.len() < most {
        return true;
    }
    let idle = |visit: &Visit| {
        let now = lock(&visit.now);
        (!matches!(now.state, State::Asking | State::Waiting)).then_some(now.since)
    };
    let oldest = all.iter().enumerate().filter_map(|(at, visit)| Some((idle(visit)?, at))).min();
    oldest.map(|(_, at)| all.swap_remove(at).close()).is_some()
}

/// Closes those that have been silent for too long. After a crowd has come or left, gives back the memory that nobody uses.
pub fn tidy() {
    let (time, all) = (always(), lock(&VISITS));
    all.iter().filter(|visit| visit.overdue(time)).for_each(|visit| visit.close());
    let now = all.len();
    drop(all);
    if lock(&COUNT).is_time(now) {
        give_back();
    }
}

/// How many clients there were, to know when to look for memory that nobody uses.
struct Count {
    /// When it was last given back, and the most at once since then.
    before: usize,
    most: usize,
    /// A second ago.
    last: usize,
    /// It was given back right after a crowd, and the threads of those who had just left may still have had some.
    early: bool,
}

impl Count {
    const NOBODY: Count = Count { before: 0, most: 0, last: 0, early: false };

    /// Asked every second: is it time to give memory back? `now` is how many there are.
    fn is_time(&mut self, now: usize) -> bool {
        let moved = self.most.saturating_sub(now.min(self.before)); // they have come, or left, or both
        let crowd = moved >= CROWD;
        let time = crowd || now == self.last && (self.early || moved >= FEW);
        if time {
            (self.before, self.most, self.early) = (now, now, crowd);
        }
        self.last = now;
        time
    }
}

/// The project falls asleep: its programs would not hear the next request on an old connection, or would take it for a late
/// one. The client opens a new one.
pub fn dismiss(addresses: &[IpAddr]) {
    let silent = |visit: &&Arc<Visit>| {
        let now = lock(&visit.now);
        now.state == State::Silent && now.way.as_ref().is_some_and(|(.., to)| addresses.contains(&to.ip()))
    };
    lock(&VISITS).iter().filter(silent).for_each(|visit| visit.hang_up());
}

/// Our ends of all connections with containers, and those visits that keep a project awake.
pub fn ways() -> (HashSet<SocketAddr>, HashSet<Flow>) {
    let (mut own, mut busy) = (HashSet::new(), HashSet::new());
    for visit in lock(&VISITS).iter() {
        let now = lock(&visit.now);
        if let Some((_, here, to)) = &now.way {
            own.insert(*here);
            (now.state != State::Silent).then(|| busy.insert((visit.from, to.ip(), to.port())));
        }
    }
    (own, busy)
}

/// The list of visitors is common to the whole program, and tests run at the same time.
#[cfg(test)]
pub static ALONE: Mutex<()> = Mutex::new(());

#[cfg(test)]
mod tests {
    use std::{
        io::{Read, Write},
        net::TcpListener,
        thread::sleep,
    };

    use super::*;

    #[test]
    fn only_a_silent_client_leaves() {
        let _alone = lock(&ALONE);
        let [door, site] = ["127.0.0.1:0", "127.0.0.2:0"].map(|address| TcpListener::bind(address).unwrap());
        let from: IpAddr = "203.0.113.7".parse().unwrap();
        let to = site.local_addr().unwrap();
        let gone = |end: &mut TcpStream| {
            end.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
            matches!(end.read(&mut [0]), Ok(0))
        };
        let connect = |state| {
            let client = TcpStream::connect(door.local_addr().unwrap()).unwrap();
            let visit = Visit::begin(&door.accept().unwrap().0, from).unwrap();
            let server = TcpStream::connect(to).unwrap();
            visit.leads(&server).unwrap();
            visit.is(state);
            (client, visit, server.local_addr().unwrap())
        };
        let (mut silent, one, here) = connect(State::Silent);
        let (mut waiting, two, there) = connect(State::Waiting);
        let busy = HashSet::from([(from, to.ip(), to.port())]);
        assert_eq!(ways(), (HashSet::from([here, there]), busy), "only the one that waits for its answer");

        dismiss(&["127.0.0.3".parse().unwrap()]);
        assert!(!gone(&mut silent), "another project falls asleep");
        dismiss(&[to.ip()]);
        let [mut first, mut second] = [(); 2].map(|()| site.accept().unwrap().0);
        assert!(gone(&mut first) && !gone(&mut second), "the client learns it from the thread that serves it, see intake.rs");

        let later = |visit: &Visit, seconds| visit.overdue(always() + Duration::from_secs(seconds));
        assert!(later(&one, 76) && !later(&one, 74) && !later(&two, 1_000_000));
        // The container has said everything, but the client is slow and is still taking it.
        one.client.set_nonblocking(true).unwrap();
        let mut sent = 0;
        while let Ok(size) = (&one.client).write(&[7; 1 << 16]) {
            sent += size;
        }
        assert!(!later(&one, 76));
        silent.set_read_timeout(None).unwrap();
        silent.read_exact(&mut vec![0; sent]).unwrap();
        sleep(Duration::from_millis(50)); // until Linux hears of it
        assert!(later(&one, 76));
        tidy();
        assert!(!gone(&mut silent), "it has not been 75 s yet");
        one.close();
        assert!(gone(&mut silent) && !gone(&mut waiting));
        for state in [State::Asking, State::Left] {
            two.is(state);
            assert!(later(&two, 301) && !later(&two, 299));
        }

        // All places are taken.
        two.is(State::Waiting);
        let [mut first, mut second, mut third] = [State::Greeting, State::Silent, State::Left].map(&connect);
        let mut all = [&two, &third.1, &second.1, &first.1].map(|seat| seat.0.clone()).to_vec();
        assert!(make_room(&mut all, 5) && all.len() == 4);
        assert!(make_room(&mut all, 4) && gone(&mut first.0) && !gone(&mut second.0), "the one that has been idle the longest");
        assert!(make_room(&mut all, 3) && gone(&mut second.0) && !gone(&mut third.0));
        assert!(make_room(&mut all, 2) && gone(&mut third.0) && all.len() == 1);
        for state in [State::Waiting, State::Asking] {
            two.is(state);
            assert!(!make_room(&mut all, 1) && !gone(&mut waiting), "everybody is busy");
        }
        drop((one, two, first, second, third));
        assert_eq!(ways(), Default::default());
    }

    #[test]
    fn a_crowd_leaves_no_memory_behind() {
        // The most at once since a second ago, and how many there are now.
        let looks = |looks: &[(usize, usize)]| {
            let mut count = Count::NOBODY;
            let look = |&(most, now): &(usize, usize)| {
                count.most = count.most.max(most);
                count.is_time(now)
            };
            looks.iter().map(look).collect::<Vec<bool>>()
        };
        let [yes, no] = [true, false];
        assert_eq!(looks(&[(9, 9), (9, 9), (0, 0), (0, 0)]), [no; 4], "these are too few");
        assert_eq!(looks(&[(99, 99), (0, 50), (0, 50), (0, 50)]), [no, no, yes, no], "not a crowd, but it is calm now");
        assert_eq!(looks(&[(100, 100), (150, 150), (150, 150), (150, 150)]), [yes, no, yes, no], "it has come");
        assert_eq!(looks(&[(2000, 0), (0, 0), (0, 0)]), [yes, yes, no], "it has come and left between two looks");
        assert_eq!(looks(&[(2000, 2000), (0, 1950), (0, 1900), (2050, 1950)]), [yes, no, yes, yes], "it is leaving");
        assert_eq!(looks(&[(1000, 1000), (0, 90), (0, 90), (0, 0), (0, 0), (0, 0)]), [yes, yes, yes, no, yes, no], "the last ninety stay");
    }
}
