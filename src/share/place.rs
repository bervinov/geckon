//! How to reach a macOS file: by a short name from the current folder, by number through /.vol or by an open
//! descriptor. Here are also permissions that a Mac cannot have, and the rules for names that Linux has sent.

use super::*;

/// An owner and a mode that cannot exist on the Mac are kept in an attribute of the file. The nodump flag
/// marks such files: looking for the attribute on each of them takes too long.
const OWNER: &CStr = c"user.containers.override_stat";
pub(super) const CAPABILITY: &CStr = c"security.capability";
pub(super) const MARK: u32 = libc::UF_NODUMP;

/// A file may exist only in iCloud. The processor of the VM does not wait for the download: macOS answers
/// EDEADLK, and the driver repeats the request through a queue that a separate thread handles.
pub(super) fn fail_downloads() {
    unsafe extern "C" {
        fn setiopolicy_np(kind: c_int, scope: c_int, policy: c_int) -> c_int;
    }
    const MATERIALIZE_DATALESS_FILES: c_int = 3;
    const THREAD: c_int = 1;
    const OFF: c_int = 1;
    thread_local!(static DONE: Cell<bool> = const { Cell::new(false) });
    if !DONE.replace(true) {
        // SAFETY: changes a rule of its own thread, does not touch memory.
        unsafe { setiopolicy_np(MATERIALIZE_DATALESS_FILES, THREAD, OFF) };
    }
}

/// macOS resolves a short name faster than a path through /.vol, so a thread that is asked about the same
/// folder twice in a row makes it its current one. The action learns whether the file may be called by its name.
/// The current folder does not let a disk be ejected, so we do this only on the built-in one.
pub(super) fn in_dir<T>(dir: &Key, action: impl FnOnce(bool) -> T) -> T {
    unsafe extern "C" {
        fn pthread_chdir_np(path: *const libc::c_char) -> c_int;
    }
    static BUILT_IN: LazyLock<Option<i32>> = LazyLock::new(|| Place::Path(c"/System/Volumes/Data").stat().ok().map(|st| st.st_dev));
    thread_local! {
        static LAST: Cell<Option<Key>> = const { Cell::new(None) };
        static HERE: Cell<Option<Key>> = const { Cell::new(None) };
        static INSIDE: Cell<bool> = const { Cell::new(false) };
    }
    if INSIDE.get() {
        return action(HERE.get() == Some(*dir)); // a rename: the first file has already chosen the folder
    }
    if LAST.replace(Some(*dir)) == Some(*dir) && HERE.get() != Some(*dir) && *BUILT_IN == Some(dir.dev) {
        // SAFETY: the path ends with a zero, only the folder of this thread changes.
        let moved = Name::new(*dir, c"").is_ok_and(|path| unsafe { pthread_chdir_np(path.path().as_ptr()) } == 0);
        if moved {
            HERE.set(Some(*dir));
        }
    }
    INSIDE.set(true);
    let result = action(HERE.get() == Some(*dir));
    INSIDE.set(false);
    result
}

/// While rights are lent, nobody else may change them.
pub(super) fn alone<T>(action: impl FnOnce() -> T) -> T {
    static LENDING: [Mutex<()>; 2] = [const { Mutex::new(()) }; 2]; // second: for distant volumes, may never come back
    thread_local!(static INSIDE: Cell<bool> = const { Cell::new(false) });
    if INSIDE.get() {
        return action();
    }
    let _guard = LENDING[usize::from(distant::AWAY.get())].lock().unwrap();
    INSIDE.set(true);
    let result = action();
    INSIDE.set(false);
    result
}

/// Root in Linux pays no attention to the mode, but geckon works as the Mac user.
/// If the owner of the file lacks some right, they get it for the time of the action.
pub(super) fn lend<T>(place: &Place, mut action: impl FnMut() -> Res<T>) -> Res<T> {
    match action() {
        Err(libc::EACCES) => {}
        result => return result,
    }
    alone(|| {
        let st = place.stat()?;
        let needed = if st.st_mode & libc::S_IFMT == libc::S_IFDIR { 0o700 } else { 0o600 };
        let mode = u32::from(st.st_mode) & 0o7777;
        // SAFETY: only returns the number of the user.
        if st.st_uid != unsafe { libc::geteuid() } || mode & needed == needed {
            return action();
        }
        place.chmod(mode | needed)?;
        let result = action();
        let _ = place.chmod(mode); // the file may no longer exist
        result
    })
}

/// A file that is reached by name or by an open descriptor.
pub(super) enum Place<'a> {
    Path(&'a CStr),
    File(&'a File),
}

impl Place<'_> {
    /// One and the same call for a name and for a descriptor.
    fn call(&self, by_path: impl FnOnce(*const libc::c_char) -> c_int, by_fd: impl FnOnce(c_int) -> c_int) -> Res<()> {
        check(match self {
            Place::Path(path) => by_path(path.as_ptr()),
            Place::File(file) => by_fd(file.fd.as_raw_fd()),
        })
    }

    pub(super) fn stat(&self) -> Res<stat> {
        // SAFETY: a structure of numbers, zeros are fine for it.
        let mut st: stat = unsafe { zeroed() };
        let to = &raw mut st;
        // SAFETY: the path ends with a zero, the descriptor is open while `file` lives. macOS writes only into `st`.
        self.call(|path| unsafe { libc::lstat(path, to) }, |fd| unsafe { libc::fstat(fd, to) })?;
        Ok(st)
    }

    /// The same as `stat`, and how many times the contents of the file were changed. None: it is easier to ask in the usual way.
    pub(super) fn counted(&self) -> Option<(stat, u32)> {
        #[repr(C, packed(4))]
        struct Answer {
            length: u32,
            returned: libc::attribute_set_t,
            facts: Facts,
            count: u32,
            tail: Tail,
        }
        let mut wanted = libc::attrlist {
            bitmapcount: libc::ATTR_BIT_MAP_COUNT,
            reserved: 0,
            commonattr: libc::ATTR_CMN_RETURNED_ATTRS | Facts::COMMON | libc::ATTR_CMN_GEN_COUNT,
            volattr: 0,
            dirattr: Tail::DIR,
            fileattr: Tail::FILE,
            forkattr: 0,
        };
        // SAFETY: a structure of numbers, zeros are fine for it.
        let mut answer: Answer = unsafe { zeroed() };
        let (list, to, size) = ((&raw mut wanted).cast(), (&raw mut answer).cast(), size_of::<Answer>());
        let options = libc::FSOPT_NOFOLLOW | libc::FSOPT_PACK_INVAL_ATTRS | libc::FSOPT_ATTR_CMN_EXTENDED;
        self.call(
            // SAFETY: the path ends with a zero, `wanted` lives longer than the call, and macOS writes no further than the end of `answer`.
            |path| unsafe { libc::getattrlist(path, list, to, size, options) },
            // SAFETY: the descriptor is open while `file` lives, the rest is the same.
            |fd| unsafe { libc::fgetattrlist(fd, list, to, size, options) },
        )
        .ok()?;
        let (returned, count) = (answer.returned, answer.count);
        let known = returned.commonattr & libc::ATTR_CMN_GEN_COUNT != 0 && count != 0; // 0: the file is mapped into memory for writing
        known.then_some(())?;
        let (facts, tail) = (answer.facts, answer.tail);
        Some((facts.stat(tail, returned)?, count))
    }

    pub(super) fn statfs(&self) -> Res<StatfsOut> {
        // SAFETY: a structure of numbers, zeros are fine for it.
        let mut st: libc::statfs = unsafe { zeroed() };
        let to = &raw mut st;
        // SAFETY: the path ends with a zero, the descriptor is open while `file` lives. macOS writes only into `st`.
        self.call(|path| unsafe { libc::statfs(path, to) }, |fd| unsafe { libc::fstatfs(fd, to) })?;
        Ok(StatfsOut {
            blocks: st.f_blocks,
            bfree: st.f_bfree,
            bavail: st.f_bavail,
            files: st.f_files,
            ffree: st.f_ffree,
            bsize: st.f_bsize,
            namelen: 255,
            frsize: st.f_bsize,
            ..StatfsOut::default()
        })
    }

    pub(super) fn open(&self, flags: c_int) -> Res<OwnedFd> {
        match self {
            Place::Path(path) => open(path, flags, 0),
            Place::File(_) => Err(libc::ESTALE),
        }
    }

    pub(super) fn chmod(&self, mode: u32) -> Res<()> {
        // The same, but a microsecond or two faster. Not every disk can do it.
        if let Place::Path(path) = self {
            // SAFETY: a structure of numbers, zeros are fine for it.
            let mut wanted: libc::attrlist = unsafe { zeroed() };
            (wanted.bitmapcount, wanted.commonattr) = (libc::ATTR_BIT_MAP_COUNT, libc::ATTR_CMN_ACCESSMASK);
            let list = (&raw mut wanted).cast();
            let value = (&raw const mode).cast_mut().cast();
            // SAFETY: the path ends with a zero, `list` describes one number, and just that lies at `value`.
            if unsafe { libc::setattrlist(path.as_ptr(), list, value, size_of::<u32>(), libc::FSOPT_NOFOLLOW) } == 0 {
                return Ok(());
            }
        }
        let mode = mode as u16;
        // SAFETY: the path ends with a zero, the descriptor is open while `file` lives.
        self.call(|path| unsafe { libc::chmod(path, mode) }, |fd| unsafe { libc::fchmod(fd, mode) })
    }

    pub(super) fn truncate(&self, size: i64) -> Res<()> {
        match self {
            // The length cannot be changed this way, but the file may still have another name: let Linux ask by it.
            Place::File(file) if file.access() == libc::O_RDONLY => Err(libc::ESTALE),
            // SAFETY: the path ends with a zero, the descriptor is open while `file` lives.
            _ => self.call(|path| unsafe { libc::truncate(path, size) }, |fd| unsafe { libc::ftruncate(fd, size) }),
        }
    }

    pub(super) fn set_times(&self, times: &[libc::timespec; 2]) -> Res<()> {
        let times = times.as_ptr();
        self.call(
            // SAFETY: the path ends with a zero, the descriptor is open while
            // `file` lives, and `times` points to two times of this function.
            |path| unsafe { libc::utimensat(libc::AT_FDCWD, path, times, libc::AT_SYMLINK_NOFOLLOW) },
            // SAFETY: the same.
            |fd| unsafe { libc::futimens(fd, times) },
        )
    }

    pub(super) fn mark(&self) -> Res<()> {
        let flags = self.stat()?.st_flags;
        if flags & MARK != 0 {
            return Ok(());
        }
        self.call(
            // SAFETY: the path ends with a zero, the descriptor is open while `file` lives.
            |path| unsafe { libc::lchflags(path, flags | MARK) },
            // SAFETY: the same.
            |fd| unsafe { libc::fchflags(fd, flags | MARK) },
        )
    }

    pub(super) fn xattr(&self, name: &CStr) -> Res<Vec<u8>> {
        let mut value = vec![0; 256];
        loop {
            let (to, size) = (value.as_mut_ptr().cast::<c_void>(), value.len());
            let size = match self {
                // SAFETY: the path ends with a zero, `file` keeps the descriptor open, writes end within `value`.
                Place::Path(path) => unsafe { libc::getxattr(path.as_ptr(), name.as_ptr(), to, size, 0, libc::XATTR_NOFOLLOW) },
                // SAFETY: the same.
                Place::File(file) => unsafe { libc::fgetxattr(file.fd.as_raw_fd(), name.as_ptr(), to, size, 0, 0) },
            };
            match length(size) {
                Err(libc::ERANGE) if value.len() < 1 << 20 => value.resize(value.len() * 16, 0),
                size => {
                    value.truncate(size?);
                    return Ok(value);
                }
            }
        }
    }

    pub(super) fn xattrs(&self) -> Res<Vec<u8>> {
        let mut names = vec![0; 65536];
        let (to, size) = (names.as_mut_ptr().cast(), names.len());
        let size = match self {
            // SAFETY: the path ends with a zero, the descriptor is open while `file` lives, writes end within `names`.
            Place::Path(path) => unsafe { libc::listxattr(path.as_ptr(), to, size, libc::XATTR_NOFOLLOW) },
            // SAFETY: the same.
            Place::File(file) => unsafe { libc::flistxattr(file.fd.as_raw_fd(), to, size, 0) },
        };
        names.truncate(length(size)?);
        Ok(names)
    }

    pub(super) fn set_xattr(&self, name: &CStr, value: &[u8], flags: c_int) -> Res<()> {
        let (name, from, size) = (name.as_ptr(), value.as_ptr().cast(), value.len());
        self.call(
            // SAFETY: the path ends with a zero, `file` keeps the descriptor open, and `size` is the length of `value`.
            |path| unsafe { libc::setxattr(path, name, from, size, 0, flags | libc::XATTR_NOFOLLOW) },
            // SAFETY: the same.
            |fd| unsafe { libc::fsetxattr(fd, name, from, size, 0, flags) },
        )
    }

    pub(super) fn remove_xattr(&self, name: &CStr) -> Res<()> {
        self.call(
            // SAFETY: the path ends with a zero, the descriptor is open while `file` lives.
            |path| unsafe { libc::removexattr(path, name.as_ptr(), libc::XATTR_NOFOLLOW) },
            // SAFETY: the same.
            |fd| unsafe { libc::fremovexattr(fd, name.as_ptr(), 0) },
        )
    }
}

/// What only Linux remembers about the file: "owner:group:mode", an unknown part is x.
#[derive(Default)]
pub(super) struct Owner {
    pub(super) uid: Option<u32>,
    pub(super) gid: Option<u32>,
    pub(super) mode: Option<u32>,
}

impl Owner {
    pub(super) fn read(place: &Place) -> Owner {
        let text = lend(place, || place.xattr(OWNER)).ok().and_then(|value| String::from_utf8(value).ok()).unwrap_or_default();
        let mut parts = text.split(':');
        let mut number = |radix| u32::from_str_radix(parts.next()?, radix).ok();
        Owner { uid: number(10), gid: number(10), mode: number(8) }
    }

    pub(super) fn write(&self, place: &Place) -> Res<()> {
        let text = |value: Option<u32>| value.map_or("x".into(), |value| value.to_string());
        let mode = self.mode.map_or("x".into(), |mode| format!("0{mode:o}"));
        place.set_xattr(OWNER, format!("{}:{}:{mode}", text(self.uid), text(self.gid)).as_bytes(), 0)?;
        place.mark()
    }
}

/// The mode the file gets on the Mac. A folder stays passable: macOS checks the whole path.
pub(super) fn on_mac(mode: u32) -> u32 {
    let is_dir = mode & u32::from(libc::S_IFMT) == u32::from(libc::S_IFDIR);
    mode & 0o777 | if is_dir { 0o100 } else { 0 }
}

/// A socket or a device: an empty file stands for them on the Mac.
pub(super) fn is_special(mode: u32) -> bool {
    let kind = mode & u32::from(libc::S_IFMT);
    ![0, libc::S_IFREG, libc::S_IFDIR, libc::S_IFLNK].contains(&(kind as u16))
}

/// A container sees only the attributes of Linux, and it must not touch the internal ones.
pub(super) fn visible(name: &CStr, errno: c_int) -> Res<&CStr> {
    let linux = [&b"user."[..], b"trusted.", b"security."].iter().any(|prefix| name.to_bytes().starts_with(prefix));
    if linux && name != OWNER { Ok(name) } else { Err(errno) }
}

/// A path by the number of the file: /.vol/disk/number/name. It does not depend on where the file was moved.
pub(super) struct Name {
    text: [u8; 1100],
    dir: usize,
    len: usize,
}

impl Name {
    pub(super) fn new(dir: Key, name: &CStr) -> Res<Name> {
        let mut path = Name { text: [0; 1100], dir: 0, len: 0 };
        path.push(b"/.vol/");
        path.number(dir.dev as u32 as u64);
        path.push(b"/");
        path.number(dir.ino);
        path.dir = path.len;
        path.set(name.to_bytes())?;
        Ok(path)
    }

    fn push(&mut self, bytes: &[u8]) {
        self.text[self.len..][..bytes.len()].copy_from_slice(bytes);
        self.len += bytes.len();
    }

    fn number(&mut self, mut number: u64) {
        let mut digits = [0; 20];
        let mut start = digits.len();
        while start == digits.len() || number > 0 {
            start -= 1;
            digits[start] = b'0' + (number % 10) as u8;
            number /= 10;
        }
        self.push(&digits[start..]);
    }

    /// The name comes from the virtual machine, it must not lead out of the folder.
    pub(super) fn set(&mut self, name: &[u8]) -> Res<()> {
        self.len = self.dir;
        if name.len() > 1024 {
            return Err(libc::ENAMETOOLONG);
        }
        if name == b"." || name == b".." || name.contains(&b'/') {
            return Err(libc::EINVAL);
        }
        if !name.is_empty() {
            self.push(b"/");
            self.push(name);
        }
        self.text[self.len] = 0;
        Ok(())
    }

    pub(super) fn path(&self) -> &CStr {
        // SAFETY: `new` puts a zero at `len` and does not let one into the name itself.
        unsafe { CStr::from_bytes_with_nul_unchecked(&self.text[..=self.len]) }
    }

    pub(super) fn name(&self) -> &CStr {
        // SAFETY: the same, and the name begins right after the folder.
        unsafe { CStr::from_bytes_with_nul_unchecked(&self.text[self.dir + 1..=self.len]) }
    }
}

pub(super) fn open(path: &CStr, flags: c_int, mode: u32) -> Res<OwnedFd> {
    // SAFETY: the path ends with a zero.
    let fd = unsafe { libc::open(path.as_ptr(), flags | libc::O_NOFOLLOW | libc::O_CLOEXEC, mode) };
    check(fd)?;
    // SAFETY: open has just returned it, it has no other owners.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

pub(super) fn errno() -> c_int {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)
}

pub(super) fn check(result: c_int) -> Res<()> {
    if result < 0 { Err(errno()) } else { Ok(()) }
}

pub(super) fn length(result: isize) -> Res<usize> {
    usize::try_from(result).map_err(|_| errno())
}
