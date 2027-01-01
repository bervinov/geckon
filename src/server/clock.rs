//! The clock for sleeping projects.

use std::time::Duration;

/// It keeps going while the server itself sleeps, and counts from the start of Linux.
pub fn always() -> Duration {
    let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: Linux writes into `time`.
    unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut time) };
    Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
}
