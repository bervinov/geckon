//! What Linux tells about programs in /proc.

use std::fs;

pub struct Stat {
    /// R: works, D: waits for the disk, S: sleeps.
    pub state: u8,
    pub parent: u32,
    /// How many times it had to wait until a part of its memory was read from the disk.
    pub waits: u64,
    /// The processor time of the program itself, in hundredths of a second.
    pub worked: u64,
    /// The same with its children that have ended.
    pub ticks: u64,
    /// When it was started, in hundredths of a second since the start of Linux.
    pub born: u64,
}

/// About a program or one of its threads: "10", "10/task/12".
pub fn stat(who: &str) -> Option<Stat> {
    let text = fs::read(format!("/proc/{who}/stat")).ok()?;
    parse(&String::from_utf8_lossy(&text))
}

fn parse(text: &str) -> Option<Stat> {
    // The name of a program comes in brackets, and it can have spaces and brackets of its own.
    let fields: Vec<&str> = text.rsplit_once(") ")?.1.split(' ').collect();
    let number = |at: usize| fields.get(at)?.parse::<u64>().ok();
    let worked = number(11)? + number(12)?;
    Some(Stat {
        state: *fields.first()?.as_bytes().first()?,
        parent: number(1)? as u32,
        waits: number(9)?,
        worked,
        ticks: worked + number(13)? + number(14)?,
        born: number(19)?,
    })
}

/// The command of a program with its arguments, as ps shows it.
pub fn command(pid: u32) -> String {
    let command = fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    let text = String::from_utf8_lossy(&command).replace(['\0', '\n'], " ");
    match text.trim_end() {
        "" => fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default().trim_end().into(),
        text => text.into(),
    }
}

/// The size of a page of memory, almost everywhere 4 KB.
pub fn page() -> u64 {
    // SAFETY: only returns a number.
    unsafe { libc::sysconf(libc::_SC_PAGESIZE) as u64 }
}

/// Asks Linux to begin reading this part of a program's memory from the swap, the whole of it at once, and does not wait for it.
pub fn fetch(pid: u32, start: u64, end: u64) {
    let part = libc::iovec { iov_base: start as *mut _, iov_len: (end - start) as usize };
    // SAFETY: Linux only reads `part`, and it lives until the end of the function. The address in it belongs to the other program,
    // and this advice does not change what is there.
    unsafe {
        let program = libc::syscall(libc::SYS_pidfd_open, pid, 0);
        if program >= 0 {
            libc::syscall(libc::SYS_process_madvise, program, &part, 1, libc::MADV_WILLNEED, 0);
            libc::close(program as i32);
        }
    }
}

pub fn signal(pid: u32, signal: i32) {
    // SAFETY: only sends a signal, does not touch memory.
    unsafe { libc::kill(pid as i32, signal) };
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::clock::always;

    #[test]
    fn names_with_brackets_do_not_confuse() {
        let stat = parse("12 (a b) c) S 3 3 4 5 6 7 8 9 10 11 100 20 7 1 16 17 18 19 5000 0 0\n").unwrap();
        assert_eq!((stat.state, stat.parent, stat.waits), (b'S', 3, 10));
        assert_eq!((stat.worked, stat.ticks, stat.born), (120, 128, 5000));
        assert!(parse("12 (short) S 3").is_none());
    }

    #[test]
    fn this_program_is_seen() {
        let own = std::process::id();
        let stat = stat(&own.to_string()).unwrap();
        assert!(stat.parent > 0 && Duration::from_millis(stat.born * 10) <= always());
        assert!(command(own).starts_with(&std::env::args().next().unwrap()), "{}", command(own));
        assert_eq!(command(u32::MAX), "");
    }
}
