//! The language in which the FUSE driver in Linux asks and we answer: numbers of requests, their fields, errors. The
//! fields and their order come from include/uapi/linux/fuse.h, and what we have added from guest/modules/geckon.patch.

use super::*;

/// The agreement with the driver, see guest/modules/geckon.patch.
pub const MAGIC: u32 = 0x786f_626d;
/// How many counters of edits Linux has. Several files share one, and the fewer there are, the more often an edit of one file
/// makes it ask about others: a thousand files deleted on the Mac must not remind it of all the rest.
pub const COUNTERS: u64 = 65_535;
/// The last place there: how many messages have come from the Mac.
pub const MESSAGES: u64 = COUNTERS;
pub const SUBMOUNT: u32 = 1;
pub const ANY_OWNER: u32 = 1 << 2;
pub const WATCHED: u32 = 1 << 3;
pub const NO_CAPS: u32 = 1 << 4;
/// Nobody watches the file, and what is known about it is good until the next message from the Mac.
pub const UNTIL_MESSAGE: u32 = 1 << 5;
/// In place of the block size is a number that changes at every edit of the contents by others, see seal.rs.
pub const SEALED: u32 = 1 << 6;
pub const CHANGE_SHIFT: u32 = 8;
pub const NO_FILE: u64 = u64::MAX;
pub const RELEASE: u64 = 1 << 63;

/// How many seconds Linux believes an answer. The service of macOS reports a write only when the file is closed,
/// so Linux checks the size and the time of files again, but not folders and names.
pub const SHORT: u64 = 1;
pub const LONG: u64 = 60;
/// The same for files and folders with an eye on them: the kernel of macOS reports every edit at once. The limit is only here in
/// case of a mistake, and a short one would cost questions about all files of a project after every minute without work.
pub const SURE: u64 = 3600;
/// A bit in the setattr request: only the mode changes, Linux has everything else about the file.
pub const KNOWN: u32 = 31;
/// The answer to it: the mode has changed, nothing else.
pub const MODE_ONLY: u32 = 1;
/// A mark in the place of the error code while the request is being carried out.
pub const TAKEN: u32 = 1;

pub const ROOT: u64 = 1;
pub const MAX_IO: u32 = 1 << 20;
pub const PAGE: u32 = 4096;
/// Arguments of this length are copied without allocating memory: this fits all but two long names and large attributes.
pub const FEW: usize = 512;

pub const LINUX_O_EXCL: u32 = 0o200;
pub const LINUX_O_TRUNC: u32 = 0o1000;
pub const LINUX_O_APPEND: u32 = 0o2000;
pub const KEEP_CACHE: u32 = 2;

pub fn open_flags(linux: u32) -> c_int {
    let mut flags = linux as c_int & libc::O_ACCMODE;
    for (from, to) in [(LINUX_O_TRUNC, libc::O_TRUNC), (LINUX_O_APPEND, libc::O_APPEND)] {
        flags |= if linux & from != 0 { to } else { 0 };
    }
    flags
}

/// The first 34 codes of macOS and Linux are the same, except EDEADLK.
pub fn linux(errno: c_int) -> c_int {
    match errno {
        libc::EDEADLK => 35,
        1..=34 => errno,
        libc::EAGAIN => 11,
        libc::ENOTSUP | libc::EOPNOTSUPP => 95,
        libc::ETIMEDOUT => 110,
        libc::ELOOP => 40,
        libc::ENAMETOOLONG => 36,
        libc::ENOTEMPTY => 39,
        libc::EDQUOT => 122,
        libc::ESTALE => 116,
        libc::ENOLCK => 37,
        libc::ENOSYS => 38,
        libc::EOVERFLOW => 75,
        libc::ECANCELED => 125,
        libc::EILSEQ => 84,
        libc::ENOATTR => 61,
        _ => 5,
    }
}

pub struct Args<'a>(pub &'a [u8]);

/// What can be made of any bytes and taken apart into bytes again: it holds only numbers and has no gaps between them.
///
/// # Safety
/// The type must be just like this, or `Args::take` and `bytes_of` read what is not there.
pub unsafe trait Plain {}

// SAFETY: equal values lie in an array without gaps.
unsafe impl<T: Plain, const N: usize> Plain for [T; N] {}
// SAFETY: it has no bytes at all. This is how the answer "done" looks when there is nothing to add.
unsafe impl Plain for () {}

macro_rules! plain {
    ($($name:ident $size:literal,)*) => { $(
        // SAFETY: the fields are numbers or other such structures, and together they take as much as the structure does.
        unsafe impl Plain for $name {}
        const _: () = assert!(size_of::<$name>() == $size);
    )* };
}

// The sizes are the same as in fuse.h.
plain! {
    u32 4, u64 8, Header 40, HeaderOut 16, Attr 88, EntryOut 128, AttrOut 104, GetattrIn 16, SetattrIn 88, CreateIn 16, OpenOut 16, CreateOut 144,
    ReadIn 40, WriteIn 40, WriteOut 8, FallocateIn 32, Dirent 24, StatfsOut 80, InitIn 64, InitOut 64,
}

impl<'a> Args<'a> {
    pub fn take<T: Plain>(&mut self) -> Res<T> {
        let (head, rest) = self.0.split_at_checked(size_of::<T>()).ok_or(libc::EINVAL)?;
        self.0 = rest;
        // SAFETY: `head` has exactly `size_of::<T>()` bytes, and any bytes are fine for `Plain`.
        Ok(unsafe { read_unaligned(head.as_ptr().cast()) })
    }

    pub fn name(&mut self) -> Res<&'a CStr> {
        let name = CStr::from_bytes_until_nul(self.0).map_err(|_| libc::EINVAL)?;
        self.0 = &self.0[name.to_bytes_with_nul().len()..];
        Ok(name)
    }
}

pub struct Reply<'a> {
    pub to: &'a [iovec],
    pub unique: u64,
}

impl Reply<'_> {
    pub const HEADER: usize = size_of::<HeaderOut>();

    pub fn head(&self, error: c_int, size: usize) -> usize {
        let Some(first) = self.to.first().filter(|part| part.iov_len >= Self::HEADER) else { return 0 };
        let len = Self::HEADER + size;
        // SAFETY: the first piece of the answer has at least `HEADER` bytes, the line above has checked it.
        unsafe { first.iov_base.cast::<HeaderOut>().write_unaligned(HeaderOut { len: len as u32, error, unique: self.unique }) };
        len
    }

    pub fn bytes(&self, mut from: &[u8]) -> usize {
        let size = from.len();
        for part in self.to.iter().skip(1) {
            let count = from.len().min(part.iov_len);
            // SAFETY: `count` is no more than either of them, and the memory of Linux does not overlap ours.
            unsafe { std::ptr::copy_nonoverlapping(from.as_ptr(), part.iov_base.cast(), count) };
            from = &from[count..];
        }
        self.head(0, size - from.len())
    }

    pub fn send<T: Plain>(&self, value: &T) -> usize {
        self.bytes(bytes_of(value))
    }

    /// Linux first asks for the size of an attribute, then for the attribute itself.
    pub fn sized(&self, size: u32, value: Vec<u8>) -> Res<usize> {
        match size as usize {
            0 => Ok(self.send(&[value.len() as u32, 0])),
            size if size < value.len() => Err(libc::ERANGE),
            _ => Ok(self.bytes(&value)),
        }
    }
}

pub fn bytes_of<T: Plain>(value: &T) -> &[u8] {
    // SAFETY: `Plain` has no gaps, so all these bytes hold something, and the length is the size of the value itself.
    unsafe { std::slice::from_raw_parts((&raw const *value).cast(), size_of::<T>()) }
}

pub const LOOKUP: u32 = 1;
pub const FORGET: u32 = 2;
pub const GETATTR: u32 = 3;
pub const SETATTR: u32 = 4;
pub const READLINK: u32 = 5;
pub const SYMLINK: u32 = 6;
pub const MKNOD: u32 = 8;
pub const MKDIR: u32 = 9;
pub const UNLINK: u32 = 10;
pub const RMDIR: u32 = 11;
pub const RENAME: u32 = 12;
pub const LINK: u32 = 13;
pub const OPEN: u32 = 14;
pub const READ: u32 = 15;
pub const WRITE: u32 = 16;
pub const STATFS: u32 = 17;
pub const RELEASE_FILE: u32 = 18;
pub const FSYNC: u32 = 20;
pub const SETXATTR: u32 = 21;
pub const GETXATTR: u32 = 22;
pub const LISTXATTR: u32 = 23;
pub const REMOVEXATTR: u32 = 24;
pub const INIT: u32 = 26;
pub const READDIR: u32 = 28;
pub const FSYNCDIR: u32 = 30;
pub const CREATE: u32 = 35;
pub const INTERRUPT: u32 = 36;
pub const DESTROY: u32 = 38;
pub const IOCTL: u32 = 39;
pub const BATCH_FORGET: u32 = 42;
pub const FALLOCATE: u32 = 43;
pub const READDIRPLUS: u32 = 44;
pub const RENAME2: u32 = 45;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Header {
    pub len: u32,
    pub opcode: u32,
    pub unique: u64,
    pub nodeid: u64,
    pub uid: u32,
    pub gid: u32,
    pub pid: u32,
    pub extensions: u16,
    /// The driver marks here that the file being deleted is open.
    pub padding: u16,
}

#[repr(C)]
pub struct HeaderOut {
    pub len: u32,
    pub error: i32,
    pub unique: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Attr {
    pub ino: u64,
    pub size: u64,
    pub blocks: u64,
    pub atime: u64,
    pub mtime: u64,
    pub ctime: u64,
    pub atimensec: u32,
    pub mtimensec: u32,
    pub ctimensec: u32,
    pub mode: u32,
    pub nlink: u32,
    pub uid: u32,
    pub gid: u32,
    pub rdev: u32,
    pub blksize: u32,
    pub flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct EntryOut {
    pub nodeid: u64,
    /// The upper half is the counter of changes of the folder.
    pub generation: u64,
    pub entry_valid: u64,
    pub attr_valid: u64,
    pub entry_valid_nsec: u32,
    pub attr_valid_nsec: u32,
    pub attr: Attr,
}

#[repr(C)]
#[derive(Default)]
pub struct AttrOut {
    pub valid: u64,
    pub valid_nsec: u32,
    pub dummy: u32,
    pub attr: Attr,
}

/// A bit in `GetattrIn::flags`: the question is about the open file `fh`.
pub const BY_HANDLE: u32 = 1;
/// A program is about to start watching this file.
pub const HEED: u32 = 1 << 31;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct GetattrIn {
    pub flags: u32,
    pub dummy: u32,
    pub fh: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct SetattrIn {
    pub valid: u32,
    pub padding: u32,
    pub fh: u64,
    pub size: u64,
    pub lock_owner: u64,
    pub atime: u64,
    pub mtime: u64,
    pub ctime: u64,
    pub atimensec: u32,
    pub mtimensec: u32,
    pub ctimensec: u32,
    pub mode: u32,
    pub unused: u32,
    pub uid: u32,
    pub gid: u32,
    pub unused_too: u32,
}

pub struct RenameIn {
    pub newdir: u64,
    pub flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CreateIn {
    pub flags: u32,
    pub mode: u32,
    pub umask: u32,
    pub open_flags: u32,
}

#[repr(C)]
pub struct OpenOut {
    pub fh: u64,
    pub flags: u32,
    /// If the file was to be emptied too, here is the same number as with `SEALED`.
    pub backing: i32,
}

#[repr(C)]
pub struct CreateOut {
    pub entry: EntryOut,
    pub open: OpenOut,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ReadIn {
    pub fh: u64,
    pub offset: u64,
    pub size: u32,
    pub read_flags: u32,
    pub lock_owner: u64,
    pub flags: u32,
    pub padding: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct WriteIn {
    pub fh: u64,
    pub offset: u64,
    pub size: u32,
    pub write_flags: u32,
    pub lock_owner: u64,
    pub flags: u32,
    pub padding: u32,
}

#[repr(C)]
pub struct WriteOut {
    pub size: u32,
    pub padding: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct FallocateIn {
    pub fh: u64,
    pub offset: u64,
    pub length: u64,
    pub mode: u32,
    pub padding: u32,
}

#[repr(C)]
pub struct Dirent {
    pub ino: u64,
    pub off: u64,
    pub namelen: u32,
    pub kind: u32,
}

#[repr(C)]
#[derive(Default)]
pub struct StatfsOut {
    pub blocks: u64,
    pub bfree: u64,
    pub bavail: u64,
    pub files: u64,
    pub ffree: u64,
    pub bsize: u32,
    pub namelen: u32,
    pub frsize: u32,
    pub padding: u32,
    pub spare: [u32; 6],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct InitIn {
    pub major: u32,
    pub minor: u32,
    pub max_readahead: u32,
    pub flags: u32,
    pub flags2: u32,
    pub magic: u32,
    pub counters_low: u32,
    pub counters_high: u32,
    pub unused: [u32; 8],
}

#[repr(C)]
pub struct InitOut {
    pub major: u32,
    pub minor: u32,
    pub max_readahead: u32,
    pub flags: u32,
    pub max_background: u16,
    pub congestion_threshold: u16,
    pub max_write: u32,
    pub time_gran: u32,
    pub max_pages: u16,
    pub map_alignment: u16,
    pub flags2: u32,
    pub unused: [u32; 7],
}
