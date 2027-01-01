//! Large buffers are taken straight from macOS and given back at once. The usual malloc keeps them after they are
//! freed: the kernel and the initrd, read at the start, would take 50 MB until geckon stops.

use std::{
    alloc::{GlobalAlloc, Layout, System},
    ptr::null_mut,
};

const BIG: usize = 8 << 20;

struct Memory;

#[global_allocator]
static MEMORY: Memory = Memory;

fn big(layout: Layout) -> bool {
    layout.size() >= BIG && layout.align() <= 16384 // mmap aligns to a page
}

// SAFETY: `big` decides by the layout alone who gets the memory back, and the layout is the same
// when memory is freed as when it was given. mmap aligns to a page, that is, no worse than asked.
unsafe impl GlobalAlloc for Memory {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if !big(layout) {
            // SAFETY: the call has the same conditions as ours, we do not change the layout.
            return unsafe { System.alloc(layout) };
        }
        let (access, kind) = (libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANON);
        // SAFETY: new memory does not lie over anything, macOS chooses the address.
        match unsafe { libc::mmap(null_mut(), layout.size(), access, kind, -1, 0) } {
            libc::MAP_FAILED => null_mut(),
            memory => memory.cast(),
        }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // Memory from mmap is already filled with zeros.
        // SAFETY: the call has the same conditions as ours, we do not change the layout.
        if big(layout) { unsafe { self.alloc(layout) } } else { unsafe { System.alloc_zeroed(layout) } }
    }

    unsafe fn dealloc(&self, memory: *mut u8, layout: Layout) {
        if big(layout) {
            // SAFETY: this is as much as mmap gave in `alloc`: small memory cannot get here.
            unsafe { libc::munmap(memory.cast(), layout.size()) };
        } else {
            // SAFETY: System gave this memory with the same layout.
            unsafe { System.dealloc(memory, layout) };
        }
    }

    unsafe fn realloc(&self, memory: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        // SAFETY: the layout describes the old memory, the new one does not overlap it, so the smaller length is copied.
        unsafe {
            let Ok(new) = Layout::from_size_align(size, layout.align()) else { return null_mut() };
            if !big(layout) && !big(new) {
                return System.realloc(memory, layout, size);
            }
            let moved = self.alloc(new);
            if !moved.is_null() {
                memory.copy_to_nonoverlapping(moved, size.min(layout.size()));
                self.dealloc(memory, layout);
            }
            moved
        }
    }
}
