//! Distant volumes: network folders and everything macOS does not call its own disk. The server may be gone, and then each
//! request waits, sometimes forever. A processor of the virtual machine must not wait like that: all of it would stop.
//! So it answers EDEADLK at once, as about a file from iCloud (`fail_downloads`), and the driver sends the request through
//! the queue. There distant volumes wait in their own threads and hold up no other file (fs/worker.rs in krun-devices).

use super::*;

/// Are there any in our folders. While there are none, a request pays for all this with one read.
static ANY: AtomicBool = AtomicBool::new(false);
static VOLUMES: RwLock<Vec<Volume>> = RwLock::new(Vec::new());

thread_local! {
    /// The thread is busy with a distant volume and may never return. It must not take a lock that others need too.
    pub(super) static AWAY: Cell<bool> = const { Cell::new(false) };
}

pub(super) struct Volume {
    pub(super) dev: i32,
    pub(super) path: PathBuf,
    /// The folder where the mount point is. It is a local one, but lstat of the point itself is answered by the server.
    pub(super) dir: Option<Key>,
}

pub fn any() -> bool {
    ANY.load(SeqCst)
}

fn some(test: impl Fn(&Volume) -> bool) -> bool {
    any() && VOLUMES.read().unwrap().iter().any(test)
}

pub(super) fn holds(key: Key) -> bool {
    some(|volume| volume.dev == key.dev)
}

/// Is this path on a distant volume, or is it the mount point itself.
pub fn is_distant(path: &Path) -> bool {
    some(|volume| path.starts_with(&volume.path))
}

/// Is a distant volume mounted under this name. macOS does not tell capital letters from small ones
/// and can write é in two ways, so we take any two names that are not plain ASCII for the same.
pub(super) fn is_point(dir: Key, name: &[u8]) -> bool {
    let same = |point: &[u8]| point.is_ascii() == name.is_ascii() && (!point.is_ascii() || point.eq_ignore_ascii_case(name));
    some(|volume| volume.dir == Some(dir) && volume.path.file_name().is_some_and(|point| same(point.as_bytes())))
}

pub(super) fn set(volumes: Vec<Volume>) {
    let any = !volumes.is_empty();
    *VOLUMES.write().unwrap() = volumes;
    ANY.store(any, SeqCst);
}

/// Asks macOS what is mounted, and from then on follows the changes itself.
pub(super) fn watch() {
    static START: Once = Once::new();
    START.call_once(|| {
        spawn(|| {
            const MOUNT: u32 = 8; // VQ_MOUNT and VQ_UNMOUNT
            const UNMOUNT: u32 = 16;
            let flags = libc::EV_ADD | libc::EV_CLEAR;
            let mut event = libc::kevent { ident: 0, filter: libc::EVFILT_FS, flags, fflags: MOUNT | UNMOUNT, data: 0, udata: null_mut() };
            // SAFETY: creates a queue, `event` lives longer than the call, we ask for nothing back.
            let queue = unsafe {
                let queue = libc::kqueue();
                libc::kevent(queue, &event, 1, null_mut(), 0, std::ptr::null());
                queue
            };
            loop {
                refresh();
                // SAFETY: there is room for exactly one event.
                if unsafe { libc::kevent(queue, std::ptr::null(), 0, &mut event, 1, std::ptr::null()) } < 0 {
                    return;
                }
            }
        });
    });
    refresh();
}

fn refresh() {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap(); // or an old list could be put over a new one
    let ours = |path: &Path| shares().any(|share| path.starts_with(&share.root));
    let found: Vec<_> = mounted().into_iter().filter(|(_, path, local)| !local && ours(path)).collect();
    let volumes = found.iter().map(|(dev, path, _)| {
        // A volume inside another distant one: its folder must not be asked, and requests to it are distant anyway.
        let inside = found.iter().any(|(_, other, _)| other != path && path.starts_with(other));
        let dir = path.parent().filter(|_| !inside).and_then(|dir| CString::new(dir.as_os_str().as_bytes()).ok());
        let dir = dir.and_then(|dir| Place::Path(&dir).stat().ok()).map(|st| Key::of(&st));
        Volume { dev: *dev, path: path.clone(), dir }
    });
    set(volumes.collect());
}

/// All volumes: the number, the mount point and whether it is local.
fn mounted() -> Vec<(i32, PathBuf, bool)> {
    let mut list: Vec<libc::statfs> = Vec::new();
    loop {
        let (to, room) = if list.capacity() == 0 { (null_mut(), 0) } else { (list.as_mut_ptr(), list.capacity()) };
        // MNT_NOWAIT: answers from memory, not touching the volumes. Without it the call would wait for a lost server.
        // SAFETY: macOS writes no more than `room` entries.
        let count = unsafe { libc::getfsstat(to, (room * size_of::<libc::statfs>()) as c_int, libc::MNT_NOWAIT) };
        let count = count.max(0) as usize;
        if count < room {
            // SAFETY: macOS has filled exactly this many entries.
            unsafe { list.set_len(count) };
            break;
        }
        list.reserve(count + 8); // more could be mounted between the calls
    }
    let about = |volume: &libc::statfs| {
        // SAFETY: the number of a volume is two numbers, the first of them is st_dev of its files.
        let [dev, _] = unsafe { std::mem::transmute::<libc::fsid_t, [i32; 2]>(volume.f_fsid) };
        // SAFETY: macOS ends the path with a zero.
        let path = unsafe { CStr::from_ptr(volume.f_mntonname.as_ptr()) };
        (dev, PathBuf::from(OsStr::from_bytes(path.to_bytes())), volume.f_flags & libc::MNT_LOCAL as u32 != 0)
    };
    list.iter().map(about).collect()
}

impl Share {
    /// Is the file that Linux knows by this number on a distant volume.
    pub(super) fn is_far(&self, id: u64) -> bool {
        any() && self.shard(id).read().unwrap().nodes.get(&id).is_some_and(|node| holds(current(node.key)))
    }

    /// It is a distant volume that would have to answer this request.
    pub(super) fn is_distant(&self, header: &Header, args: Args) -> bool {
        if matches!(header.opcode, FORGET | BATCH_FORGET) {
            return false; // the server is not needed here, and files are closed by a thread of their own
        }
        let key = |id: u64| self.shard(id).read().unwrap().nodes.get(&id).map(|node| current(node.key));
        let distant = |id: u64| key(id).is_some_and(holds);
        distant(header.nodeid)
            || match header.opcode {
                LOOKUP => key(header.nodeid).zip(Args(args.0).name().ok()).is_some_and(|(dir, name)| is_point(dir, name.to_bytes())),
                LINK | RENAME | RENAME2 => Args(args.0).take().is_ok_and(distant), // the second file or folder comes first
                _ => false,
            }
    }
}

/// The thread is busy with a distant volume until the end of the request.
pub(super) struct Away;

impl Away {
    pub(super) fn begin() -> Away {
        AWAY.set(true);
        Away
    }
}

impl Drop for Away {
    fn drop(&mut self) {
        AWAY.set(false);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        super::hostile::{Shared, words},
        *,
    };

    /// After the test there are no distant volumes again.
    struct Pretend;

    impl Pretend {
        fn new(volume: Volume) -> Pretend {
            set(vec![volume]);
            Pretend
        }
    }

    impl Drop for Pretend {
        fn drop(&mut self) {
            set(Vec::new());
        }
    }

    /// An ordinary folder plays a distant volume: a processor has to refuse the request, the queue has to carry it out.
    #[test]
    fn a_processor_does_not_wait_for_a_distant_volume() {
        let shared = Shared::new("distant");
        let (share, folder) = (&shared.share, shared.around.join("shared"));
        std::fs::create_dir(folder.join("nas")).unwrap();
        let name = |text: &[u8; 8]| words([u64::from_ne_bytes(*text)]);
        let [nas, big, file, accented] = [b"nas\0\0\0\0\0", b"NaS\0\0\0\0\0", b"in\0\0\0\0\0\0", &[0xc3, 0xa9, 0, 0, 0, 0, 0, 0]].map(name);
        let asked = |opcode, id, args: &[_]| [true, false].map(|waiting| shared.answer(opcode, id, args, waiting).0);
        let (id, dir) = (share.lookup(ROOT, c"in").unwrap().nodeid, share.lookup(ROOT, c"nas").unwrap().nodeid);
        let (nobody, all) = ([0, 0], words([0; 5]));
        let list = words([0, 0, 2000, 0, 0]);
        let shown = |plus| {
            let (error, room) = shared.answer(plus, ROOT, &list, true);
            assert_eq!(error, 0);
            let text = room.iter().flat_map(|word| word.to_ne_bytes()).collect::<Vec<u8>>();
            text.windows(3).any(|name| name == b"nas")
        };
        for (opcode, id, args) in
            [(LOOKUP, ROOT, &nas[..]), (LOOKUP, ROOT, &file), (GETATTR, id, &all), (GETATTR, dir, &all), (OPEN, id, &all)]
        {
            assert_eq!(asked(opcode, id, args), nobody, "there are no distant volumes, but request {opcode} is not carried out");
        }

        let refused = [-linux(libc::EDEADLK), 0];
        let root = share.node(ROOT).unwrap().key;
        {
            // There is a mount point in a local folder. We must not ask about it, but may ask about the rest.
            let _pretend = Pretend::new(Volume { dev: -1, path: folder.join("nas"), dir: Some(root) });
            assert_eq!([asked(LOOKUP, ROOT, &nas), asked(LOOKUP, ROOT, &big)], [refused; 2]);
            assert_eq!([asked(LOOKUP, ROOT, &file), asked(GETATTR, ROOT, &all), asked(OPEN, id, &all)], [nobody; 3]);
            assert_eq!(asked(LOOKUP, ROOT, &accented), [-linux(libc::ENOENT); 2]);
            assert!(is_distant(&folder.join("nas/file")) && !is_distant(&folder.join("nas2")));
            let known = |share: &Share| share.shard(dir).read().unwrap().nodes[&dir].refs;
            let before = known(share);
            assert!(shown(READDIR) && shown(READDIRPLUS), "a folder with a mount point is read whole");
            assert_eq!(known(share), before, "the list has nothing about the point itself: the server would have to be asked");
        }
        {
            let _pretend = Pretend::new(Volume { dev: root.dev, path: folder.clone(), dir: None });
            let second = words([id, 0, 0, 0]);
            for (opcode, id, args) in [(LOOKUP, ROOT, &file[..]), (GETATTR, id, &all), (OPEN, id, &all), (READDIRPLUS, ROOT, &list)] {
                assert_eq!(asked(opcode, id, args), refused, "request {opcode} to a distant volume");
            }
            let refused_too = shared.answer(LINK, u64::MAX, &second, true).0;
            assert_eq!(refused_too, -linux(libc::EDEADLK), "the second file of a request can be distant too");
            assert!(!share.is_slow(&mut std::iter::empty()), "an empty request brings nobody down");
        }
        assert_eq!(asked(LOOKUP, ROOT, &nas), nobody, "the volume is unmounted, and everything is as before");
    }

    /// A descriptor that takes half a second to close, like a folder of a lost server: a terminal whose output nobody read.
    fn slow_to_close() -> (OwnedFd, OwnedFd) {
        use std::os::fd::FromRawFd;
        let (mut reader, mut writer) = (0, 0);
        // SAFETY: macOS writes only to the two numbers, and the descriptors are new and belong to nobody else.
        unsafe {
            assert_eq!(libc::openpty(&mut reader, &mut writer, null_mut(), null_mut(), null_mut()), 0);
            assert_eq!(libc::write(writer, c"unread".as_ptr().cast(), 6), 6);
            (OwnedFd::from_raw_fd(writer), OwnedFd::from_raw_fd(reader))
        }
    }

    /// A list that was not read to the end keeps the folder open. Closing may take forever, and nobody must wait for
    /// it: not the one whose list pushed it out, not the one who forgets the folder, nor others who need the locks.
    #[test]
    fn nobody_waits_while_a_distant_folder_closes() {
        let shared = Shared::new("closing");
        let (share, folder) = (&shared.share, shared.around.join("shared"));
        for number in 0..400 {
            std::fs::write(folder.join(format!("{number}-{}", "a".repeat(60))), "").unwrap();
        }
        std::fs::create_dir(folder.join("nas")).unwrap();
        // The volume that holds the whole folder plays a distant one.
        let _pretend = Pretend::new(Volume { dev: share.node(ROOT).unwrap().key.dev, path: folder.clone(), dir: None });
        let nas = share.lookup(ROOT, c"nas").unwrap().nodeid;
        let unfinished = || assert_eq!(shared.answer(READDIR, ROOT, &words([0, 0, 2000, 0, 0]), false).0, 0);
        let late = RefCell::new(Vec::new());
        let quick = |what: &'static str, action: &mut dyn FnMut()| {
            let start = std::time::Instant::now();
            action();
            late.borrow_mut().extend((start.elapsed().as_millis() >= 300).then(|| (what, start.elapsed())));
        };
        // On a busy Mac such a descriptor sometimes closes at once after all, so we try several times.
        let slow = (0..5).any(|_| {
            let mut itself = Some(slow_to_close());
            quick("the instrument", &mut || drop(itself.take().map(|(fd, other)| (drop(fd), other))));
            late.take().len() == 1
        });
        assert!(slow, "such a descriptor has to take a long time to close, or the test means nothing");
        let mut others = Vec::new();
        let mut abandon = |node| {
            unfinished();
            let (fd, other) = slow_to_close();
            others.push(other);
            let mut listings = share.listings.lock().unwrap();
            let mut listing = listings.pop().unwrap();
            (listing.node, listing.dir) = (node, fd);
            listings.insert(0, listing);
        };
        abandon(nas);
        (0..31).for_each(|_| unfinished());
        assert!(share.listings.lock().unwrap().iter().any(|listing| listing.node == nas), "the list still waits");
        quick("pushed out", &mut || unfinished());
        assert!(share.listings.lock().unwrap().iter().all(|listing| listing.node != nas), "it is pushed out");

        abandon(nas);
        quick("forgotten", &mut || share.forget(nas, 1));
        assert!(share.listings.lock().unwrap().iter().all(|listing| listing.node != nas), "it is forgotten");
        assert!(late.borrow().is_empty(), "had to wait for the closing: {late:?}");
    }

    /// The server does not answer FORGET, but it holds a place in the queue until it is done. It must wait for nothing.
    #[test]
    fn a_message_without_an_answer_does_not_wait_for_the_server() {
        let shared = Shared::new("unanswered");
        let share = &shared.share;
        let id = share.lookup(ROOT, c"in").unwrap().nodeid;
        let _pretend = Pretend::new(Volume { dev: share.node(ROOT).unwrap().key.dev, path: shared.around.join("shared"), dir: None });
        let slow = |opcode| {
            let mut ask: Header = unsafe { std::mem::zeroed() };
            (ask.opcode, ask.nodeid) = (opcode, id);
            let (head, args) = ([ask], words([1]));
            let part = |from: *const c_void, size| iovec { iov_base: from.cast_mut(), iov_len: size };
            let request = [part(head.as_ptr().cast(), size_of::<Header>()), part(args.as_ptr().cast(), 8)];
            share.is_slow(&mut request.into_iter())
        };
        assert_eq!([slow(GETATTR), slow(FORGET)], [true, false]);
    }

    /// The number of a volume that macOS names is st_dev of its files. A local disk is not taken for a distant one.
    #[test]
    fn volumes_are_told_apart() {
        let volume = mounted().into_iter().find(|(_, path, _)| path == Path::new("/dev")).unwrap();
        assert_eq!((volume.0, volume.2), (Place::Path(c"/dev").stat().unwrap().st_dev, true));
    }
}
