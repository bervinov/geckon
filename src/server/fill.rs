//! Brings the memory of a container back from the swap before its programs ask for it.
//!
//! They ask page by page and wait for each one. And the disk of a small server is often limited to a few thousand requests a
//! second, large or small. So we ask for much at once, and in the order in which the pages lie on the disk: Linux makes one
//! request of those that are next to each other there.

use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, File},
    mem::forget,
    os::unix::fs::FileExt,
    sync::Mutex,
};

use crate::{
    cgroup::Group,
    process::{fetch, page},
    system::available,
    threads::{lock, together},
};

/// A page of a program that is in the swap: where it lies there, whose it is and its address.
type Page = (u64, u32, u64);

/// A part of a program's memory of which something is in the swap.
#[derive(Debug, PartialEq)]
struct Range {
    start: u64,
    end: u64,
    /// Several programs share it, as in PostgreSQL: which memory this is and where the part begins in it.
    common: Option<(String, u64)>,
}

/// How Linux reads the swap while memory is coming back: in large pieces and what lies together on the disk. Usually it does
/// so only with hard disks, and in small pieces. With the others it takes along the neighbours by address, which may be anywhere
/// on the disk: on one with 3,000 requests a second a Redis of 290 MB did not get its memory in 10 seconds, this way in 3.
const READING: [(&str, &str); 2] = [("/sys/kernel/mm/swap/vma_ra_enabled", "false"), ("/proc/sys/vm/page-cluster", "5")];
/// How many are bringing memory back now. These settings are common to all.
static READERS: Mutex<u32> = Mutex::new(0);

struct Reader;

impl Reader {
    fn new() -> Self {
        let mut readers = lock(&READERS);
        if *readers == 0 {
            READING.iter().for_each(|(setting, value)| Group::root().lift(setting, value));
        }
        *readers += 1;
        Reader
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        let mut readers = lock(&READERS);
        *readers -= 1;
        if *readers == 0 {
            mend();
        }
    }
}

/// Puts the usual settings back.
pub fn mend() {
    READING.iter().for_each(|(setting, _)| Group::root().put_back(setting));
}

/// geckon is leaving: they are back for good, and whoever is still bringing memory back goes on without them.
pub fn leave() {
    forget(lock(&READERS));
    mend();
}

/// For a container that is being stopped. On SIGTERM Redis saves all keys, visiting them in no order. Page by page this takes
/// minutes, and Docker kills it after 10 seconds.
pub fn fill(group: &Group) {
    fill_while(group, &|| true);
}

/// The second pass picks up what the last portion of reclaim was moving out meanwhile.
pub fn fill_while(group: &Group, needed: &(dyn Fn() -> bool + Sync)) {
    for _ in 0..2 {
        let size = group.number("memory.swap.current").unwrap_or(0);
        // If there is no room for all of it, the first pages would leave again because of the last ones.
        if size <= 16 << 20 || size > available() {
            return;
        }
        let _reader = Reader::new();
        let programs = group.programs().into_iter().filter_map(|pid| Some((pid, File::open(format!("/proc/{pid}/mem")).ok()?)));
        let programs: HashMap<u32, File> = programs.collect();
        let (mut pages, mut common) = (Vec::new(), BTreeMap::new());
        for &pid in programs.keys() {
            for Range { start, end, common: shared } in swapped(&fs::read_to_string(format!("/proc/{pid}/smaps")).unwrap_or_default()) {
                match shared {
                    None => find(pid, start, end, &mut pages),
                    Some(which) => _ = common.entry(which).or_insert((pid, start, end)),
                }
            }
        }
        pages.sort_unstable();
        pages.dedup_by_key(|page| page.0); // after a fork several programs have the same one
        share(&pages.chunks(64).collect::<Vec<_>>(), needed, |portion| {
            parts(portion, page())
                .iter()
                .filter(|(_, from, end)| end - from >= 64 << 10)
                .for_each(|&(pid, from, end)| fetch(pid, from, end));
            // These we only wait for. The others come now, and Linux takes their neighbours on the disk along. A single byte at a
            // time: meanwhile a program that asks for more memory has to wait.
            portion.iter().for_each(|(_, pid, at)| _ = programs[pid].read_at(&mut [0], *at));
        });
        for ((_, offset), (pid, start, end)) in common {
            // Linux does not tell where these pages are, but it has a file for them.
            let Ok(file) = File::open(format!("/proc/{pid}/map_files/{start:x}-{end:x}")) else { continue };
            const PIECE: usize = 256 << 10;
            share(&(start..end).step_by(PIECE).collect::<Vec<_>>(), needed, |&from| {
                let end = end.min(from + PIECE as u64);
                fetch(pid, from, end);
                (from..end).step_by(page() as usize).for_each(|at| _ = file.read_at(&mut [0], at - start + offset));
            });
        }
    }
}

/// Several threads do this with the pieces of the list, one after another, while it is needed. Each waits until its piece is
/// here: if we asked for everything at once, everybody else would wait long for this disk.
fn share<T: Sync>(list: &[T], needed: &(dyn Fn() -> bool + Sync), work: impl Fn(&T) + Sync) {
    let queue = Mutex::new(list.iter());
    together(&[(); 32], |()| {
        loop {
            let next = lock(&queue).next();
            let Some(piece) = next.filter(|_| needed()) else { return };
            work(piece);
        }
    });
}

/// Parts of a program's memory of which something is in the swap, from /proc/PID/smaps. A few pages are not worth it, and in an
/// enormous part that is nearly empty we would look for them too long.
fn swapped(maps: &str) -> Vec<Range> {
    let (mut found, mut range, mut size) = (Vec::new(), None, 0);
    for line in maps.lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        let kilobytes = || words[1].parse::<u64>().unwrap_or(0);
        match words[..] {
            ["Size:", ..] => size = kilobytes(),
            ["Swap:", ..] if kilobytes() > 64 && kilobytes() > size / 256 => found.extend(range.take()),
            [place, rights, offset, device, inode, ..] if !place.ends_with(':') => {
                let number = |text| u64::from_str_radix(text, 16).unwrap_or(0);
                let (start, end) = place.split_once('-').map_or((0, 0), |(start, end)| (number(start), number(end)));
                let common = rights.ends_with('s').then(|| (format!("{device} {inode}"), number(offset)));
                range = Some(Range { start, end, common });
            }
            _ => {}
        }
    }
    found
}

/// Adds the pages of this part that are in the swap.
fn find(pid: u32, start: u64, end: u64, pages: &mut Vec<Page>) {
    let Ok(map) = File::open(format!("/proc/{pid}/pagemap")) else { return };
    let (mut at, mut entries) = (start, [0; 4096]);
    while at < end {
        let Ok(size @ 8..) = map.read_at(&mut entries, at / page() * 8) else { return };
        for &entry in entries[..size].as_chunks().0.iter().take(((end - at) / page()) as usize) {
            pages.extend(place(u64::from_ne_bytes(entry)).map(|place| (place, pid, at)));
            at += page();
        }
    }
}

/// Where in the swap a page is, from its number in /proc/PID/pagemap.
fn place(entry: u64) -> Option<u64> {
    (entry >> 62 & 1 == 1).then_some(entry & ((1 << 55) - 1))
}

/// Joins pages that come one after another in the memory of a program too: its number, the beginning and the end.
fn parts(pages: &[Page], size: u64) -> Vec<(u32, u64, u64)> {
    let mut parts: Vec<(u32, u64, u64)> = Vec::new();
    for &(_, pid, at) in pages {
        match parts.last_mut() {
            Some((same, _, end)) if *same == pid && *end == at => *end += size,
            _ => parts.push((pid, at, at + size)),
        }
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_is_worth_reading_comes_back() {
        let part = |range: &str, size: u32, swap: u32| {
            format!("{range}\nSize:   {size} kB\nKernelPageSize: 4 kB\nSwap:   {swap} kB\nSwapPss: 0 kB\nVmFlags: rd wr mr mw me ac sd\n")
        };
        let maps = [
            part("00400000-00410000 rw-p 00000000 00:00 0    [heap]", 64, 64),
            part("ffff00000000-ffff10000000 rw-p 00000000 00:00 0", 262144, 200000),
            part("ffff20000000-ffff30000000 rw-p 00000000 00:00 0", 262144, 1000),
            part("ffff40000000-ffff40100000 rw-s 00002000 00:01 1058    /dev/zero (deleted)", 1024, 128),
        ];
        let range = |start, end, common| Range { start, end, common };
        let common = Some(("00:01 1058".to_string(), 0x2000));
        assert_eq!(swapped(&maps.concat()), [range(0xffff00000000, 0xffff10000000, None), range(0xffff40000000, 0xffff40100000, common)]);
    }

    #[test]
    fn the_last_reader_puts_the_settings_back() {
        let now = || READING.map(|(setting, _)| Group::root().read(setting));
        let usual = now();
        let (first, second) = (Reader::new(), Reader::new());
        drop(first);
        // An ordinary user cannot change them.
        assert!(now() == usual || now() == READING.map(|(_, value)| Some(value.into())), "{:?}", now());
        drop(second);
        assert_eq!(now(), usual);
    }

    #[test]
    fn neighbours_come_together() {
        assert_eq!(
            [0x4000_0000_0000_0a20, 0x4180_0000_0000_0a20, 0x8180_0000_0000_0a20, 0].map(place),
            [Some(0xa20), Some(0xa20), None, None]
        );
        let pages = [(5, 1, 0x1000), (6, 1, 0x2000), (7, 2, 0x3000), (8, 1, 0x3000), (9, 1, 0x4000), (10, 1, 0x8000)];
        assert_eq!(parts(&pages, 0x1000), [(1, 0x1000, 0x3000), (2, 0x3000, 0x4000), (1, 0x3000, 0x5000), (1, 0x8000, 0x9000)]);
    }
}
