//! What geckon needs from the server, and where the memory of sleeping projects goes.

use std::fs;

use crate::{Result, cgroup::Group, home::Home, http};

/// Of the swap we leave a tenth untouched: it is there for the programs that work, not only for those that sleep.
const RESERVE: u64 = 10;
/// Where this memory is, for status.
pub const PLACE: &str = "in swap";

/// Why the memory of sleeping projects stays where it is. None: there is room for it.
pub fn tight(_: &Home) -> Option<&'static str> {
    no_swap(&fs::read_to_string("/proc/meminfo").ok()?, &fs::read_to_string("/proc/sys/vm/swappiness").ok()?)
}

/// On a server nobody waits for a full disk: whoever writes to it gets an error at once.
pub fn full(_: &Home) -> Option<String> {
    None
}

/// How many bytes of memory programs can still take without pushing anybody out.
pub fn available() -> u64 {
    fs::read_to_string("/proc/meminfo").ok().and_then(|memory| line(&memory, "MemAvailable")).unwrap_or(0) << 10
}

/// glibc, the usual C library of Linux, keeps freed memory for later, and it makes up to eight stores of it for each processor:
/// 60 MB and more after 2,000 visitors. We ask it for eight in all and for no more than 128 KB at the end of each. What nobody
/// uses in the middle returns with `give_back`. musl keeps nothing.
pub fn keep_less() {
    #[cfg(target_env = "gnu")]
    // SAFETY: only numbers for malloc, and there are no other threads yet.
    unsafe {
        libc::mallopt(libc::M_ARENA_MAX, 8);
        libc::mallopt(libc::M_TRIM_THRESHOLD, 128 << 10);
    }
}

pub fn give_back() {
    #[cfg(target_env = "gnu")]
    // SAFETY: it only looks for pages that nobody uses.
    unsafe {
        libc::malloc_trim(0);
    }
}

/// Kilobytes from a line of /proc/meminfo.
fn line(memory: &str, name: &str) -> Option<u64> {
    memory.lines().find_map(|line| line.strip_prefix(name)?.split_whitespace().nth(1)?.parse().ok())
}

fn no_swap(memory: &str, swappiness: &str) -> Option<&'static str> {
    let (total, free) = (line(memory, "SwapTotal")?, line(memory, "SwapFree")?);
    match total {
        0 => Some("this server has no swap"),
        _ if swappiness.trim() == "0" => Some("vm.swappiness is 0, with it Linux does not use the swap"),
        _ if free < total / RESERVE => Some("the swap is almost full"),
        _ => None,
    }
}

/// Why geckon cannot work here.
pub fn check(home: &Home) -> Result {
    // SAFETY: only returns a number.
    if unsafe { libc::geteuid() } != 0 {
        return Err("run it as root: only root can freeze containers and move their memory".into());
    }
    if !fs::exists("/sys/fs/cgroup/cgroup.controllers")? {
        return Err("this Linux uses the old cgroup v1. geckon needs cgroup v2: Debian 11, Ubuntu 22.04 or newer have it".into());
    }
    let memory = fs::read_to_string("/sys/fs/cgroup/cgroup.controllers")?.split_whitespace().any(|name| name == "memory");
    if !memory {
        return Err("this Linux does not count the memory of containers. Add cgroup_enable=memory to its kernel command line".into());
    }
    if !Group::keeps_marks() {
        return Err("this Linux does not let geckon leave marks on containers, and without them one could stay asleep for good".into());
    }
    let docker = home.vm_docker();
    let info = http::json(&docker, "/info").map_err(|error| format!("Docker does not answer on {}: {error}", docker.display()))?;
    // Its containers have a network of their own that the rest of the server does not see.
    if info["SecurityOptions"].as_array().into_iter().flatten().any(|option| option.as_str().is_some_and(|o| o.contains("rootless"))) {
        return Err("this is a rootless Docker, geckon cannot see who comes to its containers. It needs the usual one".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_goes_only_where_there_is_room() {
        let memory =
            |total: u64, free: u64| format!("MemTotal:  4000000 kB\nSwapCached:   0 kB\nSwapTotal: {total} kB\nSwapFree:  {free} kB\n");
        assert_eq!(no_swap(&memory(1000, 1000), "60\n"), None);
        assert_eq!(no_swap(&memory(1000, 100), "1\n"), None);
        assert_eq!(no_swap(&memory(1000, 99), "60\n"), Some("the swap is almost full"));
        assert_eq!(no_swap(&memory(0, 0), "60\n"), Some("this server has no swap"));
        assert!(no_swap(&memory(1000, 1000), "0\n").unwrap().contains("swappiness"));
    }
}
