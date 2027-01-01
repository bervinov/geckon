//! A ring buffer for data from a socket until Linux acknowledges it.

use super::*;

/// Memory that one thread reads into while another takes from it what was read before.
pub(super) type Memory = Arc<Vec<UnsafeCell<u8>>>;

// Arc, not Rc: the thread that reads the socket shares it with Net. UnsafeCell is not Sync, we keep order (Tcp::reading).
#[allow(clippy::arc_with_non_send_sync)]
pub(super) fn memory(size: usize) -> Memory {
    let mut data = ManuallyDrop::new(vec![0u8; size]);
    // SAFETY: UnsafeCell<u8> is the same as u8 in memory. The memory is from a real Vec of
    // the same length and capacity, and that one will not free it: it is in ManuallyDrop.
    Arc::new(unsafe { Vec::from_raw_parts(data.as_mut_ptr().cast(), size, size) })
}

/// A ring buffer that grows up to BUFFER.
#[derive(Default)]
pub(super) struct Ring {
    pub(super) data: Memory,
    pub(super) start: usize,
    pub(super) len: usize,
}

impl Ring {
    /// Free room, the buffer grows when there is not enough, but not beyond `most`.
    pub(super) fn space(&mut self, most: usize) -> [iovec; 2] {
        let size = self.data.len();
        if self.len * 2 >= size && size < most {
            let data = memory((size * 4).clamp(64 << 10, most));
            let mut to = data.as_ptr() as *mut u8;
            for part in self.part(0, self.len) {
                // SAFETY: the new buffer is bigger, and both parts together are `self.len`. `to` does not leave it either.
                unsafe { std::ptr::copy_nonoverlapping(part.as_ptr(), to, part.len()) };
                // SAFETY: the same.
                to = unsafe { to.add(part.len()) };
            }
            (self.data, self.start) = (data, 0);
        }
        if self.len == 0 {
            self.start = 0;
        }
        let size = self.data.len();
        let end = (self.start + self.len) % size;
        let free = size - self.len;
        let first = free.min(size - end);
        let base = self.data.as_ptr() as *mut u8;
        [
            // SAFETY: `end` is less than the size of the buffer: it is a remainder of division by it.
            iovec { iov_base: unsafe { base.add(end) }.cast(), iov_len: first },
            iovec { iov_base: base.cast(), iov_len: free - first },
        ]
    }

    pub(super) fn part(&self, offset: usize, length: usize) -> [&[u8]; 2] {
        if length == 0 {
            return [&[], &[]];
        }
        let start = (self.start + offset) % self.data.len();
        let first = length.min(self.data.len() - start);
        let base = self.data.as_ptr().cast::<u8>();
        // SAFETY: both pieces are inside the buffer: `start` is less than its size, `first` goes to its end,
        // the rest is from its beginning. Nobody writes to the taken part until drop_first gives it back.
        unsafe { [std::slice::from_raw_parts(base.add(start), first), std::slice::from_raw_parts(base, length - first)] }
    }

    pub(super) fn drop_first(&mut self, length: usize) {
        if length > 0 {
            self.start = (self.start + length) % self.data.len();
            self.len -= length;
        }
    }
}
