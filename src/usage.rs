//! Memory and CPU of a process as macOS counts them (the Memory column in Activity Monitor).

use std::{mem::zeroed, time::Duration};

unsafe extern "C" {
    fn proc_pid_rusage(pid: i32, flavor: i32, buffer: *mut libc::rusage_info_v4) -> i32;
    fn mach_timebase_info(info: *mut [u32; 2]) -> i32;
}

/// Physical memory in bytes and total CPU time.
pub fn of(pid: i32) -> Option<(u64, Duration)> {
    // SAFETY: rusage_info_v4 has only numbers, zeros are fine for them. It is this
    // version that the call names, and the second call writes exactly two numbers.
    unsafe {
        let mut info: libc::rusage_info_v4 = zeroed();
        if proc_pid_rusage(pid, libc::RUSAGE_INFO_V4, &mut info) != 0 {
            return None;
        }
        // Time comes in mach ticks, not in nanoseconds.
        let mut base = [0u32; 2];
        mach_timebase_info(&mut base);
        let ticks = (info.ri_user_time + info.ri_system_time) as u128;
        let nanos = ticks * base[0] as u128 / base[1] as u128;
        Some((info.ri_phys_footprint, Duration::from_nanos(nanos as u64)))
    }
}
