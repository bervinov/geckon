// Changed for geckon, see vendor/krun-devices.patch.
#[cfg(target_os = "macos")]
use crossbeam_channel::Sender;
#[cfg(target_os = "macos")]
use utils::worker_message::WorkerMessage;

#[cfg(unix)]
use std::os::fd::AsRawFd;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::thread;
#[cfg(windows)]
use utils::windows::AsRawFd;

use utils::epoll::{ControlOperation, Epoll, EpollEvent, EventSet};
use utils::eventfd::EventFd;
use vm_memory::GuestMemoryMmap;

use super::super::{DescriptorChain, FsError, Queue};
use super::augment_fs::AugmentFs;
use super::backend::{Backend, is_slow, serve};
use super::descriptor_utils::{Reader, Writer};
use super::null_fs::NullFs;
use super::passthrough::PassthroughFs;
use super::read_only::PassthroughFsRo;
use super::server::Server;
use crate::virtio::{DeviceShm, InterruptTransport, VirtioShmRegion};

pub(super) enum FsServer {
    ReadWrite(Server<AugmentFs<PassthroughFs>>),
    ReadOnly(Server<AugmentFs<PassthroughFsRo>>),
    Null(Server<AugmentFs<NullFs>>),
    Own(Arc<dyn Backend>),
}

impl FsServer {
    pub(super) fn handle_message(
        &self,
        r: Reader,
        w: Writer,
        allow_idmap: bool,
        shm_region: Option<&VirtioShmRegion>,
        #[cfg(target_os = "macos")] map_sender: &Option<Sender<WorkerMessage>>,
    ) -> super::Result<usize> {
        match self {
            FsServer::ReadWrite(s) => s.handle_message(
                r,
                w,
                allow_idmap,
                shm_region,
                #[cfg(target_os = "macos")]
                map_sender,
            ),
            FsServer::ReadOnly(s) => s.handle_message(
                r,
                w,
                allow_idmap,
                shm_region,
                #[cfg(target_os = "macos")]
                map_sender,
            ),
            FsServer::Null(s) => s.handle_message(
                r,
                w,
                allow_idmap,
                shm_region,
                #[cfg(target_os = "macos")]
                map_sender,
            ),
            FsServer::Own(_) => Ok(0), // see backend::serve
        }
    }
}

/// geckon: what it takes to answer a request from any thread.
struct Lines {
    queues: Vec<Mutex<Queue>>,
    interrupt: InterruptTransport,
    mem: GuestMemoryMmap,
    server: Arc<FsServer>,
    slow: Mutex<Slow>,
}

/// geckon: requests that wait for a server on the network. It may be gone for good, so they get
/// threads of their own, and nobody waits for these threads.
#[derive(Default)]
struct Slow {
    /// The queue and the head of the chain.
    waiting: VecDeque<(usize, u16)>,
    threads: usize,
}

const SLOW_THREADS: usize = 16;

impl Lines {
    fn finish(&self, index: usize, head: u16, len: usize) {
        let mut queue = self.queues[index].lock().unwrap();
        if !queue.ready {
            return; // the device has been reset meanwhile
        }
        if let Err(e) = queue.add_used(&self.mem, head, len as u32) {
            error!("failed to add used elements to the queue: {e:?}");
        }
        if queue.needs_notification(&self.mem).unwrap() {
            self.interrupt.signal_used_queue();
        }
    }

    fn put_aside(self: &Arc<Self>, index: usize, head: u16) {
        let mut slow = self.slow.lock().unwrap();
        slow.waiting.push_back((index, head));
        if slow.threads < SLOW_THREADS {
            slow.threads += 1;
            let lines = self.clone();
            thread::Builder::new()
                .name("fs slow".into())
                .spawn(move || while lines.serve_slow() {})
                .unwrap();
        }
    }

    fn serve_slow(&self) -> bool {
        let mut slow = self.slow.lock().unwrap();
        let Some((index, head)) = slow.waiting.pop_front() else {
            slow.threads -= 1;
            return false;
        };
        drop(slow);
        let queue = self.queues[index].lock().unwrap();
        let (ready, table, size) = (queue.ready, queue.desc_table, queue.actual_size());
        drop(queue);
        let chain = DescriptorChain::checked_new(&self.mem, table, size, head).filter(|_| ready);
        if let (Some(chain), FsServer::Own(backend)) = (chain, &*self.server) {
            let len = serve(&**backend, &self.mem, chain, false);
            self.finish(index, head, len);
        }
        true
    }
}

pub struct FsWorker {
    lines: Arc<Lines>,
    queue_evts: Vec<Arc<EventFd>>,
    allow_idmap: bool,
    shm_region: Option<DeviceShm>,
    stop_fd: EventFd,
    #[cfg(target_os = "macos")]
    map_sender: Option<Sender<WorkerMessage>>,
}

impl FsWorker {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        queues: Vec<Queue>,
        queue_evts: Vec<Arc<EventFd>>,
        interrupt: InterruptTransport,
        mem: GuestMemoryMmap,
        allow_idmap: bool,
        shm_region: Option<DeviceShm>,
        server: Arc<FsServer>,
        stop_fd: EventFd,
        #[cfg(target_os = "macos")] map_sender: Option<Sender<WorkerMessage>>,
    ) -> Self {
        Self {
            lines: Arc::new(Lines {
                queues: queues.into_iter().map(Mutex::new).collect(),
                interrupt,
                mem,
                server,
                slow: Mutex::default(),
            }),
            queue_evts,
            allow_idmap,
            shm_region,
            stop_fd,
            #[cfg(target_os = "macos")]
            map_sender,
        }
    }

    pub fn run(self) -> thread::JoinHandle<()> {
        thread::Builder::new()
            .name("fs worker".into())
            .spawn(|| self.work())
            .unwrap()
    }

    fn work(mut self) {
        let stop_ev_fd = self.stop_fd.as_raw_fd();
        let stop_token = self.lines.queues.len() as u64;

        let mut epoll = Epoll::new().unwrap();

        for (index, (queue, event)) in self.lines.queues.iter().zip(&self.queue_evts).enumerate() {
            if queue.lock().unwrap().ready {
                let _ = epoll.ctl(
                    ControlOperation::Add,
                    event.as_raw_fd(),
                    &EpollEvent::new(EventSet::IN, index as u64),
                );
            }
        }
        let _ = epoll.ctl(
            ControlOperation::Add,
            stop_ev_fd,
            &EpollEvent::new(EventSet::IN, stop_token),
        );

        let mut epoll_events = vec![EpollEvent::new(EventSet::empty(), 0); 32];
        loop {
            #[cfg(target_os = "macos")]
            crate::group::join();
            match epoll.wait(epoll_events.len(), -1, epoll_events.as_mut_slice()) {
                Ok(ev_cnt) => {
                    for event in &epoll_events[0..ev_cnt] {
                        let source = event.data();
                        let event_set = event.event_set();
                        match event_set {
                            EventSet::IN if source < stop_token => {
                                self.handle_event(source as usize);
                            }
                            EventSet::IN if source == stop_token => {
                                debug!("stopping worker thread");
                                let _ = self.stop_fd.read();
                                for queue in &self.lines.queues {
                                    queue.lock().unwrap().ready = false;
                                }
                                return;
                            }
                            _ => {
                                log::warn!(
                                    "Received unknown event: {event_set:?} from source: {source:?}"
                                );
                            }
                        }
                    }
                }
                Err(e) => {
                    debug!("failed to consume muxer epoll event: {e}");
                }
            }
        }
    }

    fn handle_event(&mut self, queue_index: usize) {
        debug!("Fs: queue event: {queue_index}");
        if let Err(e) = self.queue_evts[queue_index].read() {
            error!("Failed to get queue event: {e:?}");
        }

        let lines = self.lines.clone();
        let queue = &lines.queues[queue_index];
        loop {
            queue.lock().unwrap().disable_notification(&lines.mem).unwrap();

            self.process_queue(queue_index);

            if !queue.lock().unwrap().enable_notification(&lines.mem).unwrap() {
                break;
            }
        }
    }

    fn process_queue(&mut self, queue_index: usize) {
        let lines = self.lines.clone();
        let next = || lines.queues[queue_index].lock().unwrap().pop(&lines.mem);
        while let Some(head) = next() {
            if let FsServer::Own(backend) = &*lines.server {
                if is_slow(&**backend, &lines.mem, head.clone()) {
                    lines.put_aside(queue_index, head.index);
                } else {
                    let len = serve(&**backend, &lines.mem, head.clone(), false);
                    lines.finish(queue_index, head.index, len);
                }
                continue;
            }
            let reader = Reader::new(&lines.mem, head.clone())
                .map_err(FsError::QueueReader)
                .unwrap();
            let writer = Writer::new(&lines.mem, head.clone())
                .map_err(FsError::QueueWriter)
                .unwrap();

            let len = match lines.server.handle_message(
                reader,
                writer,
                self.allow_idmap,
                self.shm_region.as_ref().map(|shm| &shm.region),
                #[cfg(target_os = "macos")]
                &self.map_sender,
            ) {
                Ok(len) => len,
                Err(e) => {
                    error!("error handling message: {e:?}");
                    0
                }
            };

            lines.finish(queue_index, head.index, len);
        }
    }
}
