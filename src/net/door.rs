//! Accepts the clients of container ports in a thread of its own.
//!
//! The queue of connections in macOS is short, 128, and once it is full, open connections get reset. A thousand at once
//! fill it in 2 ms, but on a busy Mac an ordinary thread may wait 5-20 ms for the processor: up to a third got lost.
//! The real-time thread was never over 1.5 ms late, and it needs only a fraction of a millisecond each time.

use std::{
    collections::HashMap,
    io::ErrorKind,
    mem::zeroed,
    net::{IpAddr, TcpListener, TcpStream},
    os::fd::{AsRawFd, RawFd},
    sync::mpsc::{Receiver, Sender, channel},
    thread,
    time::Duration,
};

use super::{FRAMES, LEAST, own, queue, resize, sever, trigger, wait, watch};

unsafe extern "C" {
    fn mach_timebase_info(info: *mut [u32; 2]) -> i32;
}

pub enum News {
    /// A client has connected to the port with this number.
    Client(u64, TcpStream, IpAddr),
    /// The port is closed. This is the message to send when that is done.
    Closed([u8; 4]),
}

enum Order {
    Open(u64, TcpListener),
    Close(Vec<u64>, [u8; 4]),
}

pub struct Door {
    events: RawFd,
    orders: Sender<Order>,
    pub news: Receiver<News>,
}

impl Door {
    /// Tells the event queue `net` when there is news.
    pub fn new(net: RawFd) -> Self {
        let events = queue();
        watch(events, 0, libc::EVFILT_USER, libc::EV_CLEAR, 0);
        let ((orders, todo), (tell, news)) = (channel(), channel());
        thread::Builder::new().name("door".into()).spawn(move || guard(events, net, &todo, &tell)).expect("door");
        Door { events, orders, news }
    }

    pub fn open(&self, id: u64, port: TcpListener) {
        self.order(Order::Open(id, port));
    }

    pub fn close(&self, ids: Vec<u64>, message: [u8; 4]) {
        self.order(Order::Close(ids, message));
    }

    fn order(&self, order: Order) {
        let _ = self.orders.send(order);
        trigger(self.events, 0);
    }
}

fn guard(events: RawFd, net: RawFd, orders: &Receiver<Order>, tell: &Sender<News>) {
    punctual();
    let mut ports: HashMap<u64, TcpListener> = HashMap::new();
    // SAFETY: a structure of numbers, zeros are fine for it.
    let mut list: [libc::kevent64_s; 16] = unsafe { zeroed() };
    loop {
        let count = wait(events, &mut list, None);
        for event in &list[..count] {
            let id = event.udata;
            if let Some(port) = ports.get(&id) {
                welcome(port, |client, from| {
                    sever(&client);
                    if !own(from) {
                        resize(&client, LEAST, LEAST); // else macOS takes up to 4 MB before the neighbor gets a share
                    }
                    let _ = tell.send(News::Client(id, client, from));
                });
            }
            while id == 0
                && let Ok(order) = orders.try_recv()
            {
                match order {
                    Order::Open(id, port) => {
                        watch(events, port.as_raw_fd(), libc::EVFILT_READ, 0, id);
                        ports.insert(id, port);
                    }
                    Order::Close(ids, message) => {
                        ids.iter().for_each(|id| _ = ports.remove(id));
                        let _ = tell.send(News::Closed(message));
                    }
                }
            }
        }
        trigger(net, super::ANSWER);
    }
}

/// Lets in everyone who has connected so far.
pub fn welcome(port: &TcpListener, mut meet: impl FnMut(TcpStream, IpAddr)) {
    for _ in 0..FRAMES {
        match port.accept() {
            Ok((client, from)) => meet(client, from.ip()),
            Err(error) if error.kind() == ErrorKind::ConnectionAborted => {} // has already changed its mind
            Err(error) => {
                if error.kind() != ErrorKind::WouldBlock {
                    thread::sleep(Duration::from_millis(1)); // for example, we ran out of descriptors
                }
                return;
            }
        }
    }
}

/// Asks macOS for the processor as soon as it is needed. If macOS refuses, the thread stays an ordinary one.
pub fn punctual() {
    // SAFETY: we ask about and change only our own thread, and `policy` is just as long as the last parameter says.
    unsafe {
        let mut base = [0; 2];
        mach_timebase_info(&mut base);
        let ms = 1_000_000 * base[1] / base[0];
        let mut policy = libc::thread_time_constraint_policy { period: 0, computation: ms, constraint: 5 * ms, preemptible: 1 };
        let (thread, flavor) = (libc::pthread_mach_thread_np(libc::pthread_self()), libc::THREAD_TIME_CONSTRAINT_POLICY);
        libc::thread_policy_set(thread, flavor as _, (&raw mut policy).cast(), libc::THREAD_TIME_CONSTRAINT_POLICY_COUNT);
    }
}
