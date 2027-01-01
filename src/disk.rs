//! The size of the Linux disk, the setting disk_gb. The first start prepares a disk of 64 GB, and from then on it only
//! grows: it cannot be made smaller without risk to the data.
//!
//! It grows in two steps. First the file on the Mac becomes longer, it is sparse, and only what is written takes space.
//! Then Linux stretches the file system over it (guest/initrd/init). This can be interrupted at any moment: as long as
//! the file system ends before the file does, every next start stretches it.

use std::{
    fs::{File, OpenOptions},
    io::{self, Write},
    os::{fd::AsRawFd, unix::fs::FileExt},
    path::Path,
};

use crate::{
    home::{Home, hold},
    text::note,
};

/// The last 4 KB of the file must not be a hole: if the Mac is short of memory, macOS may start to go over the whole
/// file at every fsync, 100 ms for 64 GB. A hole reads as zeros, so zeros in its place change nothing. While Linux runs,
/// block/direct.rs takes care of the end. If this fails, for example because the Mac is full, the start goes on.
pub fn fill_end(path: &Path) {
    let fill = || {
        let disk = OpenOptions::new().read(true).write(true).open(path)?;
        let size = disk.metadata()?.len();
        let (end, mut last) = (size.saturating_sub(4096), [0; 4096]);
        // An incomplete file is left alone: prepare will report it.
        let whole = size % (1 << 30) == 0 && filesystem(&disk)?.is_none_or(|(blocks, block)| blocks.saturating_mul(block) <= size);
        if whole && hold(&disk) {
            disk.read_exact_at(&mut last, end)?;
            if last == [0; 4096] {
                keep_gaps(&disk)?;
            }
        }
        Ok::<_, io::Error>(())
    };
    if let Err(error) = fill() {
        note(&format!("cannot write to the end of the disk file, fsync may be slow: {error}"));
    }
}

/// While the end of the file is a hole, every flush, also one by macOS itself, fills all gaps under 16 MB with zeros,
/// and the file takes many times more space than its data. So the last 4 KB are written and flushed ahead, in 0.1 ms.
pub fn keep_gaps(file: &File) -> io::Result<()> {
    file.write_all_at(&[0; 4096], file.metadata()?.len() - 4096)?;
    // SAFETY: the file is open while `file` lives.
    if unsafe { libc::fsync(file.as_raw_fd()) } == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// Makes the disk file as large as the setting asks. If the file system has to grow, returns the
/// new number of blocks. Call while the disk is locked and the virtual machine is not running yet.
pub fn prepare(home: &Home, path: &Path) -> io::Result<Option<u64>> {
    let disk = File::open(path)?;
    let mut size = disk.metadata()?.len();
    // The disk always takes a whole number of GB, and the file system fits in it. Otherwise it was not copied to the
    // end, or a newer version was interrupted: it keeps records at the end of the file, the disk is incomplete without
    // them, and it removes them when it is stopped.
    let whole = size > 0 && size % (1 << 30) == 0;
    let inside = if whole { filesystem(&disk)? } else { None };
    if !whole || inside.is_some_and(|(blocks, block)| blocks.saturating_mul(block) > size) {
        let path = path.display();
        return Err(io::Error::other(format!(
            "the disk file {path} is incomplete, Linux is not started so that nothing gets lost. Either a newer geckon was using it and was interrupted: install that version again, run geckon start and geckon stop. Or it was not copied to the end: copy it again"
        )));
    }
    let now = size >> 30;
    if let Some(asked) = home.setting("disk_gb").and_then(|value| value.parse::<u64>().ok()) {
        if asked < now {
            trouble(&format!(
                "the disk still has {now} GB: it only grows, and the setting disk_gb={asked} is less. Write disk_gb={now} or remove the setting"
            ));
        } else if asked > now {
            let grown = OpenOptions::new().write(true).open(path).and_then(|disk| {
                disk.set_len(asked << 30)?;
                let _ = disk.write_all_at(&[0; 4096], (asked << 30) - 4096); // see fill_end
                disk.sync_all() // after a power failure the file must not turn out shorter than the file system
            });
            match grown {
                Ok(()) => size = asked << 30,
                Err(error) => trouble(&format!("the disk still has {now} GB, macOS did not let it grow: {error}")),
            }
        }
    }
    Ok(inside.filter(|(blocks, block)| blocks * block < size).map(|(_, block)| size / block))
}

/// geckon start and geckon status show the line with this mark.
fn trouble(text: &str) {
    let _ = writeln!(io::stdout(), "geckon-disk: {text}");
}

/// How many blocks the file system has and how many bytes a block. None if this is not ext4.
fn filesystem(disk: &File) -> io::Result<Option<(u64, u64)>> {
    // Where things lie in struct ext4_super_block.
    const BLOCKS: usize = 0x4;
    const BLOCK_SIZE: usize = 0x18;
    const MAGIC: usize = 0x38;
    const INCOMPAT: usize = 0x60;
    const BLOCKS_HIGH: usize = 0x150;
    const WIDE: u32 = 0x80; // INCOMPAT_64BIT: the number of blocks has an upper half
    let mut head = [0; 1024];
    disk.read_exact_at(&mut head, 1024)?;
    let number = |at: usize| u32::from_le_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
    let high = if number(INCOMPAT) & WIDE != 0 { number(BLOCKS_HIGH) } else { 0 };
    let blocks = u64::from(high) << 32 | u64::from(number(BLOCKS));
    Ok((number(MAGIC) & 0xffff == 0xef53).then(|| (blocks, 1024 << (number(BLOCK_SIZE) & 7))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::fs::{MetadataExt, PermissionsExt},
    };

    /// A disk file with an ext4 file system of this many 4 KB blocks.
    fn disk(path: &Path, gigabytes: u64, blocks: u64) {
        let mut head = [0; 1024];
        head[4..8].copy_from_slice(&(blocks as u32).to_le_bytes());
        head[0x18] = 2;
        head[0x38..0x3a].copy_from_slice(&[0x53, 0xef]);
        head[0x60] = 0xc2;
        head[0x150..0x154].copy_from_slice(&((blocks >> 32) as u32).to_le_bytes());
        let file = File::create(path).unwrap();
        file.set_len(gigabytes << 30).unwrap();
        file.write_all_at(&head, 1024).unwrap();
    }

    #[test]
    fn only_grows() {
        let home = Home(std::env::temp_dir().join(format!("geckon-size-{}", std::process::id())));
        fs::create_dir_all(&home.0).unwrap();
        let path = home.disk();
        let set = |text: &str| fs::write(home.0.join("config"), text).unwrap();
        let size = || fs::metadata(&path).unwrap().len() >> 30;
        const GB: u64 = 1 << 18; // in blocks
        disk(&path, 64, 64 * GB);
        assert_eq!((prepare(&home, &path).unwrap(), size()), (None, 64));
        set("disk_gb=64");
        assert_eq!((prepare(&home, &path).unwrap(), size()), (None, 64));
        set("disk_gb=100");
        assert_eq!((prepare(&home, &path).unwrap(), size()), (Some(100 * GB), 100));
        assert!(end_is_there(&path));
        // The power went off before Linux had stretched the file system, and then the setting was removed or lowered.
        for text in ["", "disk_gb=100", "disk_gb=64"] {
            set(text);
            assert_eq!((prepare(&home, &path).unwrap(), size()), (Some(100 * GB), 100), "{text}");
        }
        // The file is shorter than the file system: it was not copied to the end.
        disk(&path, 64, 100 * GB);
        assert!(prepare(&home, &path).is_err() && size() == 64);
        disk(&path, 2048, 2048 * GB);
        assert_eq!(prepare(&home, &path).unwrap(), None);
        File::create(&path).unwrap().set_len(1 << 30).unwrap();
        set("");
        assert_eq!(prepare(&home, &path).unwrap(), None); // not ext4
        // A newer version was interrupted, its records are still at the end of the file. The size does not change then.
        File::options().write(true).open(&path).unwrap().set_len((1 << 30) + 4096).unwrap();
        set("disk_gb=100");
        assert!(prepare(&home, &path).is_err() && fs::metadata(&path).unwrap().len() == (1 << 30) + 4096);
        fs::remove_dir_all(&home.0).unwrap();
    }

    /// Whether the last block of the file takes any place on the Mac.
    fn end_is_there(path: &Path) -> bool {
        let file = File::open(path).unwrap();
        let end = file.metadata().unwrap().len() as i64 - 1;
        unsafe { libc::lseek(file.as_raw_fd(), end, libc::SEEK_DATA) == end }
    }

    #[test]
    fn end_is_filled_and_keeps_its_data() {
        let path = std::env::temp_dir().join(format!("geckon-last-{}", std::process::id()));
        const END: u64 = (64 << 30) - 4096;
        // The file was not fully copied: its size is not a whole number of GB, or the file system is longer than it.
        for (blocks, more) in [(64 << 18, 4096), (65 << 18, 0)] {
            disk(&path, 64, blocks);
            File::options().write(true).open(&path).unwrap().set_len((64 << 30) + more).unwrap();
            fill_end(&path);
            assert!(!end_is_there(&path));
        }
        disk(&path, 64, 64 << 18);
        let file = File::options().read(true).write(true).open(&path).unwrap();
        assert!(!end_is_there(&path));
        // Locked: Linux is running.
        let running = File::open(&path).unwrap();
        running.lock().unwrap();
        fill_end(&path);
        assert!(!end_is_there(&path));
        drop(running);
        // It cannot be written to: the start goes on, and the file stays the same.
        fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
        fill_end(&path);
        assert!(!end_is_there(&path));
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        fill_end(&path);
        let mut last = [1; 8192];
        file.read_exact_at(&mut last, END - 4096).unwrap();
        assert!(end_is_there(&path) && last == [0; 8192] && file.metadata().unwrap().len() == 64 << 30);
        // Any byte, even a single one, stays as it was.
        for place in [0, 1, 2047, 4095] {
            let mut data = [0; 4096];
            data[place] = 7;
            file.write_all_at(&data, END).unwrap();
            fill_end(&path);
            file.read_exact_at(&mut last, END - 4096).unwrap();
            assert!(last[..4096] == [0; 4096] && last[4096..] == data, "{place}");
        }
        file.set_len(0).unwrap();
        fill_end(&path);
        assert_eq!(file.metadata().unwrap().len(), 0);
        fs::remove_file(&path).unwrap();
        fill_end(&path);
        assert!(!path.exists());
    }

    #[test]
    fn gaps_take_no_space() {
        let path = std::env::temp_dir().join(format!("geckon-gaps-{}", std::process::id()));
        let file = File::create(&path).unwrap();
        file.set_len(1 << 30).unwrap();
        keep_gaps(&file).unwrap();
        // Sixteen pieces of 64 KB with almost a megabyte between them.
        for place in 0..16 {
            file.write_all_at(&[7; 64 << 10], place << 20).unwrap();
        }
        file.sync_all().unwrap();
        let taken = file.metadata().unwrap().blocks() * 512;
        assert!(((1 << 20)..(2 << 20)).contains(&taken), "{taken}");
        fs::remove_file(&path).unwrap();
    }
}
