//! geckon: lets the application serve the shared directories itself, without the generic server.

use std::cell::RefCell;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use libc::{c_void, iovec};
use utils::eventfd::EventFd;
use vm_memory::{GuestAddress, GuestMemoryBackend, GuestMemoryMmap};

use super::super::DescriptorChain;

/// Finds that many bytes of the guest's memory by their physical address, if all of them are there.
pub type Ram<'a> = &'a dyn Fn(u64, usize) -> Option<*mut u8>;

pub trait Backend: Send + Sync {
    /// Serves one FUSE request and returns the length of the reply. `waiting` tells that a vCPU
    /// stands still meanwhile.
    fn handle(
        &self,
        request: &[iovec],
        reply: &[iovec],
        waiting: bool,
        ram: Ram,
    ) -> usize;

    /// Whether a server on the network has to answer first. It may be gone, and nothing else should
    /// wait for it.
    fn is_slow(&self, request: &mut dyn Iterator<Item = iovec>) -> bool;
}

/// Creates the backend for a shared directory.
pub static BACKEND: OnceLock<fn(&Path) -> Arc<dyn Backend>> = OnceLock::new();

/// The queues with FORGETs, one for each shared directory.
pub(super) static FORGETS: Mutex<Vec<Arc<EventFd>>> = Mutex::new(Vec::new());

/// Makes the workers take the FORGETs, among them closed files, that are in the queues already: the
/// guest is in no hurry to tell about them. Does not wait for it.
pub fn hurry() {
    for event in &*FORGETS.lock().unwrap() {
        let _ = event.write(1);
    }
}

/// See `Backend::is_slow`.
pub(super) fn is_slow(backend: &dyn Backend, mem: &GuestMemoryMmap, head: DescriptorChain) -> bool {
    backend.is_slow(&mut head.into_iter().readable().map_while(|part| {
        let slice = mem.get_slice(part.addr, part.len as usize).ok()?;
        Some(iovec {
            iov_base: slice.ptr_guard_mut().as_ptr().cast::<c_void>(),
            iov_len: part.len as usize,
        })
    }))
}

pub(super) fn serve(
    backend: &dyn Backend,
    mem: &GuestMemoryMmap,
    head: DescriptorChain,
    waiting: bool,
) -> usize {
    thread_local!(static PARTS: RefCell<[Vec<iovec>; 2]> = const { RefCell::new([Vec::new(), Vec::new()]) });
    let find = |address: GuestAddress, size: usize| {
        let slice = mem.get_slice(address, size).ok()?;
        Some(slice.ptr_guard_mut().as_ptr())
    };
    PARTS.with_borrow_mut(|[request, reply]| {
        request.clear();
        reply.clear();
        for part in head.into_iter() {
            let Some(start) = find(part.addr, part.len as usize) else {
                return 0;
            };
            let list = if part.is_write_only() { &mut *reply } else { &mut *request };
            list.push(iovec {
                iov_base: start.cast::<c_void>(),
                iov_len: part.len as usize,
            });
        }
        backend.handle(request, reply, waiting, &|address, size| {
            find(GuestAddress(address), size)
        })
    })
}
