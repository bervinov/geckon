//! geckon: lets the application be the network itself, without a socket in between.

use std::sync::{Arc, OnceLock};

use libc::iovec;
use vm_memory::{GuestAddress, GuestMemoryBackend, GuestMemoryMmap};

use crate::BusWriteAction;
use crate::virtio::{DeviceQueue, InterruptTransport};

/// What to do when the guest has added room for frames, and frames, respectively. Runs in the
/// thread of the virtual CPU that tells about it.
pub type Notified = [Arc<dyn BusWriteAction>; 2];

/// Called with the queues of the device once the guest has set them up.
pub static START: OnceLock<fn(Wire) -> Notified> = OnceLock::new();

/// The two queues of a network device. Frames start with a `virtio_net_hdr_v1`.
pub struct Wire {
    to_guest: DeviceQueue,
    from_guest: DeviceQueue,
    interrupt: InterruptTransport,
    mem: GuestMemoryMmap,
}

impl Wire {
    pub(super) fn new(
        to_guest: DeviceQueue,
        from_guest: DeviceQueue,
        interrupt: InterruptTransport,
        mem: GuestMemoryMmap,
    ) -> Self {
        Self {
            to_guest,
            from_guest,
            interrupt,
            mem,
        }
    }

    /// Takes the next frame from the guest. Its memory stays valid until [`Wire::release`].
    pub fn receive(&mut self, parts: &mut Vec<iovec>) -> Option<u16> {
        parts.clear();
        let head = self.from_guest.queue.pop(&self.mem)?;
        let index = head.index;
        for part in head.into_iter() {
            parts.extend(place(&self.mem, part.addr, part.len));
        }
        Some(index)
    }

    /// Leaves the frame that has just been received for the next time.
    pub fn leave(&mut self) {
        self.from_guest.queue.undo_pop();
    }

    pub fn release(&mut self, head: u16) {
        let _ = self.from_guest.queue.add_used(&self.mem, head, 0);
    }

    /// Asks the guest to tell about new frames. Returns true if there are some already.
    pub fn listen(&mut self) -> bool {
        let queue = &mut self.from_guest.queue;
        queue.enable_notification(&self.mem).unwrap_or(false)
    }

    /// Takes room for a frame of `size` bytes. If there isn't enough, returns false, and the
    /// guest tells when there is more.
    pub fn reserve(&mut self, size: usize, parts: &mut Vec<(u16, iovec)>) -> bool {
        loop {
            parts.clear();
            let (mut found, mut taken) = (0, 0);
            while found < size {
                let Some(head) = self.to_guest.queue.pop(&self.mem) else {
                    break;
                };
                taken += 1;
                let index = head.index;
                for part in head.into_iter() {
                    if let Some(part) = place(&self.mem, part.addr, part.len) {
                        found += part.iov_len;
                        parts.push((index, part));
                    }
                }
            }
            if found >= size {
                return true;
            }
            // Everything available has been popped, so this asks for the next addition.
            let more = self.to_guest.queue.enable_notification(&self.mem);
            for _ in 0..taken {
                self.to_guest.queue.undo_pop();
            }
            if !more.unwrap_or(false) {
                return false;
            }
        }
    }

    /// Gives the guest a frame: the buffers it is in and how much of it is in each of them.
    pub fn send(&mut self, buffers: &[(u16, u32)]) {
        let _ = self.to_guest.queue.add_used_together(&self.mem, buffers);
    }

    /// Interrupts the guest if it waits for what has been done. Returns whether it does.
    pub fn signal(&mut self) -> bool {
        let sent = self.to_guest.queue.needs_notification(&self.mem);
        let released = self.from_guest.queue.needs_notification(&self.mem);
        let needed = sent.unwrap_or(true) | released.unwrap_or(true);
        if needed {
            self.interrupt.signal_used_queue();
        }
        needed
    }
}

fn place(mem: &GuestMemoryMmap, address: GuestAddress, size: u32) -> Option<iovec> {
    let slice = mem.get_slice(address, size as usize).ok()?;
    Some(iovec {
        iov_base: slice.ptr_guard_mut().as_ptr().cast(),
        iov_len: size as usize,
    })
}
