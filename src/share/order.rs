//! The order "an edit on the Mac before any message from the Mac": one test for each promise.
//!
//! Files and macOS events are real. In place of Linux there is the page of counters by which the driver decides
//! whether to trust what it remembers. Times are not checked: the order must not depend on whether a second has passed.

use std::{
    fs::{self, File as Real, OpenOptions, Permissions},
    io::Write,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::PathBuf,
    sync::{MutexGuard, atomic::AtomicUsize},
};

use super::{fuzz::alone, *};

/// A folder on the Mac and everything needed to ask about it.
struct Folder {
    path: PathBuf,
    id: u64,
    share: &'static Share,
    _alone: MutexGuard<'static, ()>,
}

fn wait(what: &str, done: impl Fn() -> bool) {
    let began = Instant::now();
    while !done() {
        assert!(began.elapsed() < Duration::from_secs(10), "did not happen in time: {what}");
        sleep(Duration::from_millis(1));
    }
}

impl Folder {
    fn new() -> Folder {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        static COUNTS: [AtomicU32; COUNTERS as usize + 1] = [const { AtomicU32::new(0) }; COUNTERS as usize + 1];
        let _alone = alone();
        let root = std::env::temp_dir().canonicalize().unwrap();
        let last = SHARES.len() - 1; // `install` takes the first ones
        let share = SHARES[last].get_or_init(|| Arc::new(Share::new(&root, last)));
        share.counters.store(COUNTS.as_ptr().cast_mut(), SeqCst);
        watch([root.to_str().unwrap()].into_iter()); // otherwise Linux would not remember that there is no such file
        let name = format!("geckon-order-{}-{}", std::process::id(), NEXT.fetch_add(1, SeqCst));
        fs::create_dir(root.join(&name)).unwrap();
        let mut folder = Folder { path: root.join(&name), id: ROOT, share, _alone };
        folder.id = folder.look(&name).nodeid;
        folder
    }

    /// Linux asks about a name in a folder. Watching does not start on its own: the test does it explicitly.
    fn look(&self, name: &str) -> EntryOut {
        self.share.first_request(self.id, 0);
        let entry = self.share.lookup(self.id, &CString::new(name).unwrap()).unwrap();
        self.share.first_request(entry.nodeid, 0);
        entry
    }

    fn cover(&self, id: u64) {
        if id != 0 && !self.share.node(id).unwrap().covered {
            self.share.cover(id);
        }
    }

    /// Linux asks for the attributes of a file and gets an answer of this length.
    fn ask(&self, nodeid: u64) -> usize {
        let head = size_of::<Header>() as u32;
        let mut ask: Header = unsafe { zeroed() };
        (ask.len, ask.opcode, ask.nodeid) = (head + 16, GETATTR, nodeid);
        let (args, mut answer) = ([0u64; 2], [0u64; 2 + size_of::<AttrOut>() / 8]);
        let part = |from: *const u64, size| iovec { iov_base: from.cast_mut().cast(), iov_len: size };
        let request = [part((&raw const ask).cast(), size_of::<Header>()), part(args.as_ptr(), 16)];
        let to = [part(answer.as_mut_ptr(), 16), part(answer[2..].as_mut_ptr(), size_of::<AttrOut>())];
        self.share.handle(&request, &to, false, &|_, _| None)
    }

    /// Does Linux still trust that the name leads to the same place, and what it has learned about the file itself.
    fn trusts(&self, entry: &EntryOut) -> (bool, bool) {
        let same = |id, change| (self.share.change(id) ^ change) & (u32::MAX >> CHANGE_SHIFT) == 0;
        let (attr, message) = (entry.attr, self.share.slot(MESSAGES, |count| count.load(SeqCst)));
        let valid = attr.flags & UNTIL_MESSAGE == 0 || attr.rdev == message;
        let file = entry.nodeid == 0 || valid && same(entry.nodeid, attr.flags >> CHANGE_SHIFT);
        (same(self.id, (entry.generation >> 32) as u32), file)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

type Edit = fn(&Path) -> std::io::Result<()>;

/// Edits after which the file with this name is a different one.
const NAMES: [(&str, &str, Edit); 5] = [
    ("replaced", "f", |d| fs::write(d.join("t"), "4").and_then(|()| fs::rename(d.join("t"), d.join("f")))),
    ("created", "new", |d| fs::write(d.join("new"), "5")),
    ("renamed", "f", |d| fs::rename(d.join("f"), d.join("away"))),
    ("moved back", "f", |d| fs::rename(d.join("away"), d.join("f"))),
    ("deleted", "f", |d| fs::remove_file(d.join("f"))),
];

/// Edits of the file itself.
const FILES: [(&str, &str, Edit); 6] = [
    ("rewritten", "f", |d| fs::write(d.join("f"), "12")),
    ("appended", "f", |d| OpenOptions::new().append(true).open(d.join("f"))?.write_all(b"3")),
    ("truncated", "f", |d| OpenOptions::new().write(true).open(d.join("f"))?.set_len(0)),
    ("changed permissions", "f", |d| fs::set_permissions(d.join("f"), Permissions::from_mode(0o600))),
    ("gave a second name", "f", |d| fs::hard_link(d.join("f"), d.join("g"))),
    ("deleted the second name", "f", |d| fs::remove_file(d.join("g"))),
];

/// `eyes`: do we watch the file and the folder, `signal`: what Linux gets after an edit.
fn every_edit_is_noticed(eyes: bool, signal: fn(&Folder)) {
    let folder = Folder::new();
    fs::write(folder.path.join("f"), "1").unwrap();
    for (what, name, edit) in FILES.into_iter().chain(NAMES) {
        let file = folder.look(name).nodeid;
        if eyes {
            folder.cover(folder.id);
            folder.cover(file);
            settle(true); // everything that Linux learned before this is forgotten
        }
        let mut known = folder.look(name);
        // Nothing has changed. The tests next to this one can make Linux forget too, but not every time.
        let kept = !eyes
            || (0..100).any(|_| {
                known = folder.look(name);
                signal(&folder);
                folder.trusts(&known) == (true, true)
            });
        assert!(kept, "{what}: nothing has changed, but Linux will ask again");
        edit(&folder.path).unwrap();
        signal(&folder);
        let (name, file) = folder.trusts(&known);
        assert!(!file || known.nodeid == 0, "{what}: Linux trusts old facts about the file");
        assert!(!name || !NAMES.iter().any(|edit| edit.0 == what), "{what}: Linux trusts the old name");
    }
}

#[test]
fn a_message_brings_every_edit() {
    every_edit_is_noticed(true, |_| arrived(true));
}

/// Having seen something new in one file, a program must not find the old in another.
#[test]
fn a_reply_is_a_message_too() {
    every_edit_is_noticed(true, |folder| assert!(folder.ask(ROOT) > 16));
}

/// "No such file" is news too.
#[test]
fn a_refusal_is_a_message_too() {
    every_edit_is_noticed(true, |folder| assert_eq!(folder.ask(u64::MAX), 16));
}

/// Watching has not begun yet, or there were not enough descriptors.
#[test]
fn a_message_brings_every_edit_without_eyes() {
    every_edit_is_noticed(false, |_| arrived(true));
}

/// Somebody else's edit could have merged with the event about our own write.
#[test]
fn our_change_does_not_hide_a_foreign_one() {
    let folder = Folder::new();
    fs::write(folder.path.join("f"), "1").unwrap();
    folder.cover(folder.look("f").nodeid);
    let write = || {
        let known = folder.look("f");
        let ours = folder.share.ours([known.nodeid, 0], false);
        fs::write(folder.path.join("f"), "12").unwrap();
        drop(ours);
        known
    };
    // A network test runs nearby, and a message from it makes Linux ask again too, but not every time.
    let kept = (0..100).any(|_| folder.trusts(&write()).1);
    assert!(kept, "Linux would forget the file after every write of its own");
    let known = write();
    arrived(true);
    assert!(!folder.trusts(&known).1);
}

/// The eye opened when the attributes had already been read: it did not see an edit between the two.
#[test]
fn a_late_eye_does_not_count() {
    let folder = Folder::new();
    let path = CString::new(folder.path.join("f").as_os_str().as_bytes()).unwrap();
    fs::write(folder.path.join("f"), "1").unwrap();
    let id = folder.look("f").nodeid;
    let dir = folder.share.node(folder.id).unwrap();
    let sample = folder.share.sample(&dir);
    let old = Place::Path(&path).stat().unwrap();
    fs::write(folder.path.join("f"), "12").unwrap();
    folder.cover(id);
    let late = folder.share.entry(&dir, c"f", &sample, &old, None, &Place::Path(&path));
    arrived(true);
    assert!(!folder.trusts(&late).1);
}

/// Somebody else has handled the events.
fn forget_events() {
    let mut event: libc::kevent64_s = unsafe { zeroed() };
    let now = libc::KEVENT_FLAG_IMMEDIATE;
    while unsafe { libc::kevent64(*EVENTS, std::ptr::null(), 0, &mut event, 1, now, std::ptr::null()) } > 0 {}
}

/// While an eye was being opened for the folder, both we and a program on the Mac changed it.
#[test]
fn a_mixed_change_is_not_lost() {
    let folder = Folder::new();
    let known = folder.look("new");
    std::thread::scope(|scope| {
        let mut mixed = MIXED.lock().unwrap();
        scope.spawn(|| folder.share.cover(folder.id));
        wait("an eye", || folder.share.node(folder.id).unwrap().covered);
        sleep(Duration::from_millis(50)); // and now `cover` waits for the lock
        fs::write(folder.path.join("new"), "1").unwrap();
        forget_events();
        mixed.insert((folder.share.index, folder.id)); // as `settle` does during our write to a folder
    });
    arrived(true);
    assert!(!folder.trusts(&known).0);
}

/// `tar` and `rsync` give a folder its previous time back, and it does not show that something new has appeared there.
#[test]
fn a_restored_time_does_not_hide_a_change() {
    let folder = Folder::new();
    let known = folder.look("new");
    let before = fs::metadata(&folder.path).unwrap().modified().unwrap();
    fs::write(folder.path.join("new"), "1").unwrap();
    Real::open(&folder.path).unwrap().set_modified(before).unwrap();
    folder.cover(folder.id);
    arrived(true);
    assert!(!folder.trusts(&known).0);
}

/// A deleted file takes no space on the disk, although it was being watched.
#[test]
fn a_deleted_file_is_closed() {
    let folder = Folder::new();
    let path = folder.path.join("f");
    fs::write(&path, "1").unwrap();
    let number = fs::metadata(&path).unwrap().ino();
    let held = || {
        let mut st: libc::stat = unsafe { zeroed() };
        (0..10_000).any(|fd| unsafe { libc::fstat(fd, &mut st) } == 0 && st.st_ino == number)
    };
    folder.cover(folder.look("f").nodeid);
    assert!(held());
    fs::remove_file(&path).unwrap();
    folder.ask(ROOT);
    wait("the descriptor of the deleted file is closed", || !held());
}

/// The file was deleted while an eye was being opened for it: no event will come, but Linux will ask again.
#[test]
fn a_file_deleted_too_early_is_closed() {
    let folder = Folder::new();
    let path = folder.path.join("f");
    fs::write(&path, "1").unwrap();
    let id = folder.look("f").nodeid;
    folder.cover(folder.id);
    let known = std::thread::scope(|scope| {
        let _mixed = MIXED.lock().unwrap();
        scope.spawn(|| folder.share.cover(id));
        wait("an eye", || folder.share.node(id).unwrap().covered);
        let known = folder.look("f");
        fs::remove_file(&path).unwrap();
        forget_events();
        known
    });
    wait("the eye of the deleted file is closed", || !folder.share.node(id).unwrap().covered);
    assert!(!folder.trusts(&known).1, "Linux trusts what it knew about the deleted file");
}

/// A deleted file is wiped when the containers are not busy with names. If they never rest, after a second, and a large one at once.
#[test]
fn deleted_files_are_wiped_when_nobody_waits() {
    let wipe = |calm: bool, large: bool| {
        let (sender, work) = channel();
        let files: Vec<Arc<()>> = (0..100).map(|_| Arc::default()).collect();
        let names = AtomicU64::new(0);
        std::thread::scope(|scope| {
            scope.spawn(move || edits::close_in_calm(&work, || names.fetch_add(u64::from(!calm), SeqCst), |_| large));
            let began = Instant::now();
            files.iter().for_each(|file| sender.send(file.clone()).unwrap());
            wait("wiped", || files.iter().all(|file| Arc::strong_count(file) == 1));
            drop(sender);
            began.elapsed()
        })
    };
    assert!(wipe(false, false) >= edits::WIPED_IN);
    // On a busy Mac a thread wakes up whenever it pleases, so one lucky try is enough.
    for (calm, large) in [(true, false), (false, true)] {
        wait("at once", || wipe(calm, large) < edits::WIPED_IN);
    }
}

/// Eyes do not take descriptors away from the other programs on the Mac.
#[test]
fn eyes_leave_room_for_others() {
    let folder = Folder::new();
    fs::write(folder.path.join("f"), "1").unwrap();
    EYES.fetch_add(*MOST_EYES, SeqCst);
    folder.cover(folder.look("f").nodeid);
    EYES.fetch_sub(*MOST_EYES, SeqCst);
    assert!(!folder.share.node(folder.look("f").nodeid).unwrap().covered);
}

/// What the programs in containers would be told.
static HEARD: Mutex<Vec<(PathBuf, Sight)>> = Mutex::new(Vec::new());
/// And who else needs it.
static ALSO: Mutex<Option<Sender<(PathBuf, Sight)>>> = Mutex::new(None);

/// A watched folder for the tests of `folders`: `to` also gets everything heard. Lives while the second value does.
pub(crate) fn watched_folder(files: &[&str], to: Sender<(PathBuf, Sight)>) -> (PathBuf, impl Drop) {
    Folder::listen(); // or the first news would be lost
    *ALSO.lock().unwrap() = Some(to);
    let folder = Folder::heeded(files);
    (folder.path.clone(), folder)
}

impl Folder {
    /// A new folder, and everything that happens in it is heard.
    fn listen() -> Folder {
        on_edit(|path, sight| {
            HEARD.lock().unwrap().push((path.into(), sight));
            let _ = ALSO.lock().unwrap().as_ref().map(|to| to.send((path.into(), sight)));
        });
        Folder::new()
    }

    /// The same, and a program watches it. These files lie in it.
    fn heeded(files: &[&str]) -> Folder {
        let folder = Folder::listen();
        files.iter().for_each(|name| fs::write(folder.path.join(name), "1").unwrap());
        heed::asked(folder.share.index, folder.id);
        let paths: Vec<PathBuf> = files.iter().map(|name| folder.path.join(name)).chain([folder.path.clone()]).collect();
        folder.eyes(&paths.iter().map(|path| &**path).collect::<Vec<_>>());
        sleep(Duration::from_millis(10));
        assert_eq!(folder.news(), [], "nothing has been changed yet");
        folder
    }

    /// Changes these files and folders the way a container does.
    fn own(&self, ids: [u64; 2], rename: bool, change: impl FnOnce()) {
        let _ours = self.share.ours(ids, rename);
        change();
    }

    /// Waits until there is an eye on what lies here now, and on nothing else.
    fn eyes(&self, files: &[&Path]) {
        let key = |path: &Path| Place::Path(&CString::new(path.as_os_str().as_bytes()).ok()?).stat().ok().map(|st| Key::of(&st));
        let seen = |path: &&Path| {
            let holders = key(path).map(holders).unwrap_or_default();
            holders.iter().any(|(share, id)| share.node(*id).is_ok_and(|node| node.covered)) && heed::count(path) > 0
        };
        wait("the eyes are in place", || files.iter().all(seen) && heed::count(&self.path) == files.len());
    }

    /// All the news of this folder since the last question, in order.
    fn news(&self) -> Vec<(String, Sight)> {
        let heard = std::mem::take(&mut *HEARD.lock().unwrap()).into_iter();
        // News of the folder itself comes from the one it lies in.
        let heard = heard.filter(|(path, sight)| *path != self.path && !matches!(sight, Sight::Seen(_)));
        heard.filter_map(|(path, sight)| Some((path.strip_prefix(&self.path).ok()?.to_str()?.into(), sight))).collect()
    }

    /// After this edit everything named here has to be heard.
    fn hears(&self, what: &str, expected: &[(&str, Sight)], edit: impl FnOnce(&Path) -> std::io::Result<()>) {
        self.news();
        edit(&self.path).unwrap();
        let news = std::cell::RefCell::new(Vec::new());
        wait(what, || {
            news.borrow_mut().extend(self.news());
            expected.iter().all(|(name, sight)| news.borrow().contains(&(name.to_string(), *sight)))
        });
    }
}

/// We know without FSEvents what happens in a folder watched by a program, even to files Linux has not read.
#[test]
fn a_watched_folder_tells_everything() {
    use Sight::{Appeared, Moved, Written};
    let folder = Folder::heeded(&["old", "gone", "away"]);
    let replace = |d: &Path| fs::write(d.join("t"), "new").and_then(|()| fs::rename(d.join("t"), d.join("old")));
    folder.hears("an edit", &[("old", Written)], |d| fs::write(d.join("old"), "12"));
    folder.hears("a new file", &[("new", Appeared)], |d| fs::write(d.join("new"), "1"));
    folder.hears("an edit of the new one", &[("new", Written)], |d| fs::write(d.join("new"), "12"));
    folder.hears("a replacement", &[("old", Appeared)], replace);
    folder.hears("an edit after a replacement", &[("old", Written)], |d| fs::write(d.join("old"), "123"));
    folder.hears("a removal", &[("gone", Moved)], |d| fs::remove_file(d.join("gone")));
    folder.hears("a new name", &[("away", Moved), ("here", Appeared)], |d| fs::rename(d.join("away"), d.join("here")));
    folder.hears("an edit under the new name", &[("here", Written)], |d| fs::write(d.join("here"), "12"));
    folder.hears("a new folder", &[("dir", Moved)], |d| fs::create_dir(d.join("dir")));
    folder.hears("all is deleted", &[("old", Moved), ("new", Moved), ("here", Moved)], |d| fs::remove_dir_all(d));
    wait("there is nothing to watch any more", || heed::count(&folder.path) == 0);
}

/// Editors and git put a new file in place of the old one. However many times in a row, we watch the last one.
#[test]
fn a_chain_of_replacements_is_followed() {
    let folder = Folder::heeded(&["f"]);
    let [path, new] = ["f", "t"].map(|name| folder.path.join(name));
    for save in 0..200 {
        fs::write(&new, format!("{save}")).unwrap();
        fs::rename(&new, &path).unwrap();
        if save % 3 == 0 {
            sleep(Duration::from_micros(save * 20));
        }
        if save % 20 == 0 {
            // This edit comes right after a replacement, and there may be no eye on the new file yet.
            folder.news();
            fs::write(&path, format!("{save} and more")).unwrap();
            wait("an edit right after a replacement", || !folder.news().is_empty());
        }
    }
    folder.eyes(&[&folder.path, &path]); // and the old files are not watched any more
    folder.hears("an edit", &[("f", Sight::Written)], |d| fs::write(d.join("f"), "end"));
    let adopted = |shard: &RwLock<Nodes>| shard.read().unwrap().nodes.values().filter(|node| node.child && node.dir == folder.id).count();
    wait("and we do not remember them", || folder.share.nodes.iter().map(adopted).sum::<usize>() == 1);
}

/// A build in a container writes to a folder it watches itself. It knows its own work, an edit on the Mac is not lost.
#[test]
fn own_changes_are_not_news() {
    let folder = Folder::heeded(&["mac"]);
    let (share, id) = (folder.share, folder.id);
    for number in 0..600 {
        let [name, ready] = ["own", "ready"].map(|name| CString::new(format!("{name}{number}")).unwrap());
        let path = folder.path.join(name.to_str().unwrap());
        folder.own([id, 0], false, || _ = share.make(id, &name, 0o644, |path| open(path, libc::O_CREAT, 0o644).map(drop)).unwrap());
        let file = share.find(&Key { dev: share.dev, ino: fs::metadata(&path).unwrap().ino() }).unwrap();
        (0..3).for_each(|part| folder.own([file, 0], false, || fs::write(&path, format!("{number} {part}")).unwrap()));
        match number % 3 {
            0 => folder.own([id, id], true, || share.rename(id, RenameIn { newdir: id, flags: 0 }, &name, &ready, false).unwrap()),
            1 => folder.own([id, 0], false, || share.unlink(&share.node(id).unwrap(), &name, false).unwrap()),
            _ => {}
        }
        if number % 100 == 50 {
            fs::write(folder.path.join("mac"), number.to_string()).unwrap();
            fs::write(folder.path.join(format!("mac{number}")), "1").unwrap();
        }
    }
    let mut news = Vec::new();
    let mac = |number: i32| (format!("mac{number}"), Sight::Appeared);
    wait("edits from the Mac", || {
        let mut all = HEARD.lock().unwrap().clone();
        all.retain(|(path, _)| path.starts_with(&folder.path));
        let heard = |name: String, sight| all.contains(&(folder.path.join(name), sight));
        heard("mac".into(), Sight::Written) && (50..600).step_by(100).all(|number| heard(mac(number).0, Sight::Appeared))
    });
    sleep(Duration::from_millis(100));
    news.extend(folder.news());
    news.retain(|(name, _)| !name.starts_with("mac"));
    assert_eq!(news, [], "its own writes came back as somebody else's");
}

/// One file is watched, and an editor each time puts another in its place or writes it anew.
#[test]
fn a_watched_file_is_followed_when_replaced() {
    let folder = Folder::listen();
    fs::write(folder.path.join("f"), "1").unwrap();
    heed::asked(folder.share.index, folder.look("f").nodeid);
    let path = folder.path.join("f");
    folder.eyes(&[&path]);
    for save in 0..5 {
        folder.hears("a replacement", &[("f", Sight::Replaced)], |d| {
            if save % 2 == 0 {
                fs::remove_file(d.join("f"))?;
                sleep(Duration::from_millis(save * 5));
                return fs::write(d.join("f"), "again");
            }
            fs::write(d.join("t"), "another").and_then(|()| fs::rename(d.join("t"), d.join("f")))
        });
        folder.eyes(&[&path]);
        folder.hears("an edit", &[("f", Sight::Written)], |d| fs::write(d.join("f"), save.to_string()));
    }
}

/// A file is edited when a program has already asked to watch it or its folder, and there is no eye on it yet. The program has
/// to hear about it. What was edited before the request, and what the container has done itself, it knows without us.
#[test]
fn an_edit_right_after_the_request_is_not_lost() {
    for by_folder in [false, true] {
        let folder = Folder::listen();
        let (share, id) = (folder.share, folder.id);
        let [before, own, mac, _] = ["before", "own", "mac", "old"].map(|name| {
            fs::write(folder.path.join(name), "1").unwrap();
            folder.look(name).nodeid
        });
        let write = |name| fs::write(folder.path.join(name), "12").unwrap();

        let busy = heed::stall();
        write("before");
        [before, own, mac].iter().for_each(|&file| heed::asked(share.index, if by_folder { id } else { file }));
        folder.own([own, 0], false, || write("own"));
        folder.own([id, 0], false, || _ = share.make(id, c"made", 0o644, |path| open(path, libc::O_CREAT, 0o644).map(drop)).unwrap());
        folder.own([id, id], true, || share.rename(id, RenameIn { newdir: id, flags: 0 }, c"old", c"new", false).unwrap());
        write("mac");
        drop(busy);

        let watched = ["before", "own", "mac", "made", "new", ""].map(|name| folder.path.join(name));
        folder.eyes(&watched.iter().take(if by_folder { 6 } else { 3 }).map(|path| &**path).collect::<Vec<_>>());
        sleep(Duration::from_millis(10));
        assert_eq!(folder.news(), [("mac".to_string(), Sight::Written)], "watched by folder: {by_folder}");
    }
}

/// A program asks for the same without end, and the turn of its requests has not come yet.
#[test]
fn the_same_request_waits_only_once() {
    let folder = Folder::listen();
    fs::write(folder.path.join("f"), "1").unwrap();
    let file = folder.look("f").nodeid;
    let _busy = heed::stall();
    let before = heed::waiting();
    (0..1000).for_each(|_| heed::asked(folder.share.index, file));
    assert!(heed::waiting() <= before + 1);
}

/// A build deletes a thousand files, and each one is watched. One thread is enough to wait if they come back:
/// macOS gives a program 6144 in all, and without them the connections of containers would get no answer.
#[test]
fn a_crowd_of_deleted_files_needs_no_crowd_of_threads() {
    let threads = || {
        // SAFETY: a structure of numbers, zeros are fine for it.
        let mut info: libc::proc_taskinfo = unsafe { zeroed() };
        let size = size_of::<libc::proc_taskinfo>() as c_int;
        // SAFETY: macOS writes no more than `size`.
        unsafe { libc::proc_pidinfo(libc::getpid(), libc::PROC_PIDTASKINFO, 0, (&raw mut info).cast(), size) };
        info.pti_threadnum
    };
    let folder = Folder::listen();
    for n in 0..1000 {
        fs::write(folder.path.join(n.to_string()), "1").unwrap();
        heed::asked(folder.share.index, folder.look(&n.to_string()).nodeid);
    }
    wait("the eyes", || heed::count(&folder.path) == 1000);
    let before = threads();
    (0..1000).for_each(|n| fs::remove_file(folder.path.join(n.to_string())).unwrap());
    let most = (0..200)
        .map(|_| {
            sleep(Duration::from_millis(1));
            threads()
        })
        .max()
        .unwrap();
    assert!(most < before + 500, "there were {before} threads, now {most}");
}

/// Linux forgets a folder at the very moment when it is asked to be watched again. One thread holds its node and waits
/// for HEEDED, and the other must not hold HEEDED and wait for the node. They meet so rarely that we arrange it.
#[test]
fn forgetting_and_asking_do_not_wait_for_each_other() {
    let folder = Folder::listen();
    fs::create_dir(folder.path.join("d")).unwrap();
    let share = folder.share;
    for _ in 0..20 {
        let id = folder.look("d").nodeid;
        heed::asked(share.index, id);
        wait("we watch", || heed::count(&folder.path) == 1);
        let busy = heed::hold();
        heed::asked(share.index, id);
        sleep(Duration::from_millis(3)); // the request is being handled, and it stands first in line for this lock
        let forgetting = std::thread::spawn(move || share.forget(id, u64::MAX >> 2));
        wait("the node is held", || share.shard(id).try_read().is_err());
        drop(busy);
        wait("both are done", || forgetting.is_finished() && heed::count(&folder.path) == 0);
    }
}

/// A file goes to a folder that nobody watches: on the Mac or in the container. An eye on it would hold a descriptor.
#[test]
fn a_file_taken_away_is_not_watched() {
    let folder = Folder::listen();
    let [from, to] = ["in", "out"].map(|name| {
        fs::create_dir(folder.path.join(name)).unwrap();
        folder.look(name).nodeid
    });
    let [here, there] = ["in", "out"].map(|name| folder.path.join(name));
    ["mac", "own", "stays"].iter().for_each(|name| fs::write(here.join(name), "1").unwrap());
    heed::asked(folder.share.index, from);
    wait("we watch them all", || heed::count(&here) == 4);
    fs::rename(here.join("mac"), there.join("mac")).unwrap();
    let ours = folder.share.ours([from, to], true);
    folder.share.rename(from, RenameIn { newdir: to, flags: 0 }, c"own", c"own", false).unwrap();
    drop(ours);
    wait("we do not watch those taken away", || (heed::count(&here), heed::count(&there)) == (2, 0));
    folder.hears("an edit of the one that stays", &[("in/stays", Sight::Written)], |d| fs::write(d.join("in/stays"), "12"));
}

/// A queue of jobs: a container puts a file into a folder that it watches and moves it to where nobody watches. Linux
/// remembers such files for a long time, but they must leave no eyes: in a day the others would run out of descriptors.
#[test]
fn a_queue_does_not_collect_eyes() {
    let folder = Folder::heeded(&["f"]);
    let (share, id) = (folder.share, folder.id);
    fs::create_dir(folder.path.join("done")).unwrap();
    let done = folder.look("done").nodeid;
    let before = EYES.load(SeqCst);
    for number in 0..100 {
        let name = CString::new(format!("job{number}")).unwrap();
        let ours = share.ours([id, 0], false);
        share.make(id, &name, 0o644, |path| open(path, libc::O_CREAT, 0o644).map(drop)).unwrap();
        drop(ours);
        let place = CString::new(folder.path.join(name.to_str().unwrap()).as_os_str().as_bytes()).unwrap();
        let eye = || share.find(&Key::of(&Place::Path(&place).stat().unwrap())).is_some_and(|id| share.node(id).unwrap().covered);
        if number % 2 == 0 {
            wait("an eye", eye); // or else it is taken away before the eye opens
        }
        let ours = share.ours([id, done], true);
        share.rename(id, RenameIn { newdir: done, flags: 0 }, &name, &name, false).unwrap();
        drop(ours);
    }
    wait("the eyes have closed", || EYES.load(SeqCst) <= before);
}

/// A folder with thousands of files is mounted into a container, and nobody asked to watch it. Reading it again at
/// every new file, which the container itself creates, is costly for both: macOS is enough to wake a sleeping project.
#[test]
fn a_huge_mounted_folder_is_left_to_macos() {
    let folder = Folder::listen();
    (0..600).for_each(|number| fs::write(folder.path.join(number.to_string()), "1").unwrap());
    let key = Key::of(&Place::Path(&CString::new(folder.path.as_os_str().as_bytes()).unwrap()).stat().unwrap());
    heed::mounted([key].into_iter());
    wait("it is read", || heed::waiting() == 0 && folder.share.node(folder.id).unwrap().covered);
    wait("and we do not watch it any more", || heed::count(&folder.path) == 0);
    // And if a program asks, we watch such a folder too.
    heed::asked(folder.share.index, folder.id);
    wait("we watch", || heed::count(&folder.path) == 601);
}

/// A container creates files right in the folder mounted into it, and nobody has asked to watch it. Eyes on them open
/// not at once but together, a little later, or each file would cost it more. And if a program asks, we do not wait.
#[test]
fn files_made_in_an_idle_folder_are_watched_later() {
    let folder = Folder::listen();
    let share = folder.share;
    let key = Key::of(&Place::Path(&CString::new(folder.path.as_os_str().as_bytes()).unwrap()).stat().unwrap());
    heed::mounted([key].into_iter());
    wait("the folder is read", || heed::is_read(&folder.path));
    let make = |name: &CStr| {
        let ours = share.ours([folder.id, 0], false);
        share.make(folder.id, name, 0o644, |path| open(path, libc::O_CREAT, 0o644).map(drop)).unwrap();
        drop(ours);
    };
    let began = Instant::now();
    (0..50).for_each(|number| make(&CString::new(number.to_string()).unwrap()));
    sleep(Duration::from_millis(30));
    let early = heed::count(&folder.path);
    assert!(early == 1 || began.elapsed() > heed::IDLE_PACE, "the new files are watched at once: {early}");
    wait("we watch them all", || heed::count(&folder.path) == 51);
    folder.hears("an edit from the Mac", &[("7", Sight::Written)], |d| fs::write(d.join("7"), "12"));
    make(c"late");
    heed::asked(share.index, folder.id);
    let began = Instant::now();
    wait("the program watches the last one too", || heed::count(&folder.path) == 52);
    assert!(began.elapsed() < heed::IDLE_PACE, "the program waited {:?}", began.elapsed());
    assert!(!folder.news().iter().any(|(name, _)| name == "late"), "the container has created it itself");
}

/// The folder or file itself is mounted into a container. They are deleted and created anew, it must see the new ones.
#[test]
fn a_mounted_folder_and_file_are_followed_when_replaced() {
    let folder = Folder::listen();
    let [dist, conf] = ["dist", "conf"].map(|name| folder.path.join(name));
    let build = |round: u64| {
        fs::create_dir(&dist).unwrap();
        fs::write(dist.join("page"), round.to_string()).unwrap();
    };
    build(0);
    fs::write(&conf, "0").unwrap();
    let [page, file] = ["dist", "conf"].map(|name| folder.look(name).nodeid);
    watch([folder.path.parent().unwrap(), &dist, &conf].map(|path| path.to_str().unwrap()).into_iter());
    let page_file = dist.join("page");
    folder.eyes(&[&dist, &page_file, &conf]);
    for round in 1..4 {
        folder.news();
        fs::remove_dir_all(&dist).unwrap();
        sleep(Duration::from_millis(round * 3));
        build(round);
        let new = OpenOptions::new().write(true).create(true).truncate(true).open(folder.path.join("t"));
        new.unwrap().write_all(b"new").unwrap();
        fs::rename(folder.path.join("t"), &conf).unwrap();
        let now = |path: &Path| Key::of(&Place::Path(&CString::new(path.as_os_str().as_bytes()).unwrap()).stat().unwrap());
        wait("new files stand behind the old numbers", || {
            [(page, &dist), (file, &conf)].iter().all(|(id, path)| folder.share.node(*id).is_ok_and(|node| node.key == now(path)))
        });
        folder.eyes(&[&dist, &page_file, &conf]);
        folder.hears("an edit in the new folder", &[("dist/page", Sight::Written)], |_| fs::write(dist.join("page"), "more"));
        folder.hears("an edit of the new file", &[("conf", Sight::Written)], |_| fs::write(&conf, "more"));
    }
}

/// The folder was renamed, and now we have to tell about the new paths.
#[test]
fn a_renamed_folder_is_followed() {
    let folder = Folder::listen();
    fs::create_dir(folder.path.join("a")).unwrap();
    fs::write(folder.path.join("a/f"), "1").unwrap();
    heed::asked(folder.share.index, folder.look("a").nodeid);
    wait("the folder is read", || heed::count(&folder.path.join("a")) == 2);
    fs::rename(folder.path.join("a"), folder.path.join("b")).unwrap();
    wait("the new path", || heed::count(&folder.path.join("b")) == 2);
    folder.hears("an edit", &[("b/f", Sight::Written)], |d| fs::write(d.join("b/f"), "12"));
}

/// When Linux forgets a folder or no container has it any more, the eyes close. And on a new request they open again.
#[test]
fn nobody_watches_a_forgotten_folder() {
    let folder = Folder::heeded(&["a", "b", "c"]);
    let read = folder.look("a").nodeid;
    let inode = |name: &str| fs::metadata(folder.path.join(name)).unwrap().ino();
    let known = |name: &str| folder.share.find(&Key { dev: folder.share.dev, ino: inode(name) });
    for forgetting in [false, true] {
        if forgetting {
            folder.share.forget(folder.id, u64::MAX >> 2);
        } else {
            watch(["/usr/local"].into_iter());
        }
        wait("it is forgotten", || heed::count(&folder.path) == 0 && known("b").is_none() && known("c").is_none());
        assert!(folder.share.node(read).is_ok(), "Linux still remembers this file");
        if !forgetting {
            heed::asked(folder.share.index, folder.id);
            wait("we watch again", || heed::count(&folder.path) == 4);
            folder.hears("an edit", &[("b", Sight::Written)], |d| fs::write(d.join("b"), "12"));
        }
    }
}

/// One of the shared folders was deleted on the Mac. What lies in the others Linux neither forgets nor asks about again.
#[test]
fn a_lost_folder_takes_only_its_own_files() {
    let folder = Folder::new();
    let [kept, lost] = ["kept", "lost"].map(|name| folder.path.join(name));
    for dir in [&kept, &lost] {
        fs::create_dir_all(dir.join("deep")).unwrap();
        fs::write(dir.join("deep/f"), "1").unwrap();
    }
    watch([&kept, &lost].map(|path| path.to_str().unwrap()).into_iter());
    let look = |dir, name: &str| {
        folder.share.first_request(dir, 0);
        let id = folder.share.lookup(dir, &CString::new(name).unwrap()).unwrap().nodeid;
        folder.share.first_request(id, 0);
        folder.cover(id);
        id
    };
    let ids = ["kept", "lost"].map(|name| {
        let deep = look(look(folder.id, name), "deep");
        [deep, look(deep, "f")]
    });
    let watched = |id| folder.share.node(id).unwrap().watched != 0;
    assert!(ids.iter().flatten().all(|&id| watched(id)));
    let before = ids[0].map(|id| folder.share.change(id));
    fs::remove_dir_all(&lost).unwrap();
    find_roots();
    assert!(ids[0].iter().all(|&id| watched(id)), "the neighboring folder was forgotten");
    assert_eq!(ids[0].map(|id| folder.share.change(id)), before, "the neighboring folder will be asked about again");
    assert!(!ids[1].iter().any(|&id| watched(id)), "nobody watches the deleted folder any more");
}

/// An event has come about something that is gone together with its folder. Linux asks only about what has changed.
#[test]
fn a_doubt_is_checked_not_believed() {
    let folder = Folder::new();
    for name in ["same", "other"] {
        fs::write(folder.path.join(name), "1").unwrap();
    }
    let [same, other] = ["same", "other"].map(|name| folder.look(name).nodeid);
    assert!([same, other].iter().all(|&id| !folder.share.node(id).unwrap().covered));
    fs::write(folder.path.join("other"), "12").unwrap();
    let before = [same, other].map(|id| folder.share.change(id));
    changed(&folder.path.join("gone/file"), true);
    wait("the changed file is noticed", || folder.share.change(other) != before[1]);
    assert_eq!(folder.share.change(same), before[0], "there is no need to ask about this file again");
}

/// Deletions in a row are answered before they are done. But what is forbidden is not promised, and what was promised is not seen.
#[test]
fn a_promise_to_delete_is_kept() {
    let folder = Folder::new();
    let there = || fs::read_dir(&folder.path).unwrap().count();
    let ask = |opcode, name: &str| {
        let name = CString::new(name).unwrap();
        let mut ask: Header = unsafe { zeroed() };
        (ask.len, ask.opcode, ask.nodeid) = ((size_of::<Header>() + name.count_bytes() + 1) as u32, opcode, folder.id);
        (ask.unique, ask.pid) = (2, 77);
        let mut answer = [0u32; 4 + size_of::<EntryOut>() / 4];
        let part = |from: *const u8, size| iovec { iov_base: from.cast_mut().cast(), iov_len: size };
        let request = [part((&raw const ask).cast(), size_of::<Header>()), part(name.as_ptr().cast(), name.count_bytes() + 1)];
        let to = [part(answer.as_mut_ptr().cast(), 16), part(answer[4..].as_mut_ptr().cast(), size_of::<EntryOut>())];
        folder.share.handle(&request, &to, true, &|_, _| None);
        answer[1] as i32
    };
    for round in 0..20 {
        for n in 0..50 {
            fs::write(folder.path.join(format!("f{n}")), "1").unwrap();
            fs::create_dir(folder.path.join(format!("d{n}"))).unwrap();
        }
        assert!((0..50).all(|n| ask(UNLINK, &format!("f{n}")) == 0 && ask(RMDIR, &format!("d{n}")) == 0));
        if round % 2 == 0 {
            settle_debts(); // everything that leaves the virtual machine does so
        } else {
            folder.ask(folder.id); // and any question about the folder itself
        }
        assert_eq!(there(), 0);
    }

    fs::create_dir(folder.path.join("full")).unwrap();
    fs::write(folder.path.join("full/f"), "1").unwrap();
    fs::write(folder.path.join("locked"), "1").unwrap();
    let locked = CString::new(folder.path.join("locked").as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::chflags(locked.as_ptr(), libc::UF_IMMUTABLE) }, 0);
    for _ in 0..5 {
        assert!(ask(RMDIR, "full") < 0 && ask(UNLINK, "locked") < 0 && ask(UNLINK, "none") < 0);
    }
    assert_eq!(unsafe { libc::chflags(locked.as_ptr(), 0) }, 0);
    assert_eq!(there(), 2);
    // On a busy Mac a deletion may take long, and for a minute after that nothing is promised.
    wait("the deletion is promised", || {
        posted::NOT_BEFORE.store(0, SeqCst);
        folder.share.promise(folder.id, c"locked", false)
    });
    assert!(!folder.share.promise(folder.id, c"full", true));
    settle_debts();
    assert_eq!(there(), 1);
}

/// About an empty directory we answer without opening it. What was just created in it Linux has to see.
#[test]
fn an_empty_folder_is_not_taken_on_trust() {
    let folder = Folder::new();
    let dir = folder.path.join("d");
    fs::create_dir(&dir).unwrap();
    let id = folder.look("d").nodeid;
    let empty = |id| folder.share.is_empty(&folder.share.node(id).unwrap());
    assert!(empty(id));
    fs::write(dir.join("f"), "1").unwrap();
    assert!(!empty(id));
    fs::remove_file(dir.join("f")).unwrap();
    assert!(empty(id));
    fs::remove_dir(&dir).unwrap();
    assert!(!empty(id), "the directory is gone, and macOS has to say so");
}

/// Descriptors run out: we watch what we can, macOS tells about the rest. Once there are more, a new request is enough.
#[test]
fn without_descriptors_the_rest_is_left_to_macos() {
    let folder = Folder::listen();
    (0..9).for_each(|number| fs::write(folder.path.join(number.to_string()), "1").unwrap());
    sleep(Duration::from_millis(40)); // this was long before the request
    for (room, watched) in [(0, 0..1), (3, 1..4), (100, 10..11)] {
        let taken = *MOST_EYES - EYES.load(SeqCst) - room;
        EYES.fetch_add(taken, SeqCst);
        heed::asked(folder.share.index, folder.id);
        wait("we watch what we can", || watched.contains(&heed::count(&folder.path)));
        sleep(Duration::from_millis(30));
        EYES.fetch_sub(taken, SeqCst);
        assert!(watched.contains(&heed::count(&folder.path)), "there is room for {room}, and we watch {}", heed::count(&folder.path));
        if room > 0 {
            folder.hears("a new file", &[("new", Sight::Appeared)], |d| fs::write(d.join("new"), "1"));
            fs::remove_file(folder.path.join("new")).unwrap();
            watch(["/usr/local"].into_iter());
            wait("it is forgotten", || heed::count(&folder.path) == 0);
        }
    }
}

/// On other disks and in network folders kqueue may stay silent. We do not watch there, and everything goes as before.
#[test]
fn another_disk_is_left_to_macos() {
    let folder = Folder::listen();
    fs::write(folder.path.join("f"), "1").unwrap();
    let index = SHARES.len() - 2;
    let mut share = Share::new(&folder.path, index);
    share.dev += 1; // the same folder, but as if it were on another disk than the rest
    let share = SHARES[index].get_or_init(|| Arc::new(share));
    heed::asked(index, ROOT);
    sleep(Duration::from_millis(50));
    assert!(heed::count(&folder.path) == 0 && !share.node(ROOT).unwrap().covered);
}

/// Somebody else's edit of an expected file is known at once and without messages from the Mac, our own write never.
#[test]
fn an_expected_edit_is_reported() {
    let folder = Folder::listen();
    let [path, new] = ["f", "new"].map(|name| folder.path.join(name));
    let heard = |gone| HEARD.lock().unwrap().iter().any(|(at, sight)| *at == path && (*sight == Sight::Replaced) == gone);
    fs::write(&path, "1").unwrap();
    let id = folder.look("f").nodeid;
    folder.cover(id);
    fs::write(&path, "12").unwrap();
    arrived(true);
    assert!(!heard(false), "nobody expected this edit");
    expect(&path);
    for text in ["123", "1234"] {
        let ours = folder.share.ours([id, 0], false);
        fs::write(&path, text).unwrap();
        sleep(Duration::from_millis(20));
        drop(ours);
    }
    sleep(REST * 4);
    assert!(!heard(false), "Linux knows about a write from a container on its own");
    fs::write(&path, "12345").unwrap();
    wait("news about the edit", || heard(false));
    fs::write(&new, "2").unwrap();
    fs::rename(&new, &path).unwrap();
    wait("news about the replacement", || heard(true));
    assert!(!EXPECTED.lock().unwrap().contains_key(&(folder.share.index, id)));
}

/// A file mounted into a container on its own could have been replaced, and Linux first has to learn by which one.
#[test]
fn a_mounted_file_is_not_reported_early() {
    let folder = Folder::new();
    let path = folder.path.join("f");
    fs::write(&path, "1").unwrap();
    let id = folder.look("f").nodeid;
    watch([folder.path.parent().unwrap(), &path].map(|path| path.to_str().unwrap()).into_iter());
    expect(&path);
    assert!(!EXPECTED.lock().unwrap().contains_key(&(folder.share.index, id)));
}

/// Another thread has taken the edit to handle it. A message that comes right behind
/// has to wait for it, or Linux would get it while still trusting the old content.
#[test]
fn a_message_waits_for_an_edit_in_other_hands() {
    let folder = Folder::new();
    let path = folder.path.join("f");
    fs::write(&path, "1").unwrap();
    folder.cover(folder.id);
    folder.cover(folder.look("f").nodeid);
    expect(&path);
    settle(true); // everything that Linux learned before this is forgotten
    // We append with one call: `fs::write` truncates the file first, and the second event would go to the message.
    let mut file = OpenOptions::new().append(true).open(&path).unwrap();
    for _ in 0..3 {
        let mut known = folder.look("f");
        // Checks that run next to this one can make Linux forget too, but not every time.
        let kept = (0..100).any(|_| {
            known = folder.look("f");
            arrived(true);
            folder.trusts(&known).1
        });
        assert!(kept, "nothing has changed, but Linux will ask again");
        let busy = EXPECTED.lock().unwrap(); // `look_out` gets stuck here with the event in its hands
        file.write_all(b"2").unwrap();
        sleep(Duration::from_millis(30));
        std::thread::scope(|scope| {
            let message = scope.spawn(|| {
                arrived(true);
                folder.trusts(&known).1
            });
            sleep(Duration::from_millis(30));
            drop(busy);
            assert!(!message.join().unwrap(), "the message has overtaken the edit");
        });
    }
}

/// An edit in an editor is handled without delays, but nonstop writing to a file does not take the whole processor.
#[test]
fn nonstop_writing_does_not_keep_us_busy() {
    let start = Instant::now();
    let at = |micros| start + Duration::from_micros(micros);
    let mut pace = Pace { since: start, turns: 0 };
    for edit in 1..5 {
        assert!((0..6).all(|event| !pace.is_time_to_rest(true, at(edit * 100_000 + event * 300))));
    }
    assert!(pace.is_time_to_rest(false, at(900_000)), "writes of the container itself come one after another");
    let (mut now, mut turns) = (1_000_000, 0);
    while now < 2_000_000 {
        turns += 1;
        now += 20 + if pace.is_time_to_rest(true, at(now)) { REST.as_micros() as u64 } else { 0 };
    }
    assert!(turns < 4000, "woke up {turns} times in a second");
}

/// A symbolic link had three names, one was replaced by another file, one deleted. macOS cannot find it by number now.
#[test]
fn a_link_is_found_when_macos_loses_its_number() {
    let folder = Folder::new();
    let at = |name: &str| folder.path.join(name);
    std::os::unix::fs::symlink("no such file", at("a")).unwrap();
    for name in ["b", "c"] {
        fs::hard_link(at("a"), at(name)).unwrap();
    }
    let id = folder.look("c").nodeid;
    fs::write(at("x"), "").unwrap();
    fs::rename(at("x"), at("a")).unwrap();
    fs::remove_file(at("b")).unwrap();
    let names = || folder.share.getattr(id, None).map(|answer| answer.attr.nlink);
    assert_eq!(names(), Ok(1));
    // It was renamed, so the old name is no good. On ESTALE Linux asks for the name again.
    fs::rename(at("c"), at("d")).unwrap();
    assert!(matches!(names(), Ok(1) | Err(libc::ESTALE)));
    assert_eq!(folder.look("d").nodeid, id);
    assert_eq!(names(), Ok(1));
}

/// The number by which Linux knows an edit by somebody else. None: it should judge by the time of the file.
fn seal(attr: &Attr) -> Option<u32> {
    (attr.flags & SEALED != 0).then_some(attr.blksize)
}

impl Folder {
    /// A new file that Linux has opened for writing.
    fn create(&self, name: &str) -> (EntryOut, u64) {
        let args = CreateIn { flags: libc::O_RDWR as u32, mode: 0o100_644, umask: 0, open_flags: 0 };
        self.share.create(self.id, args, &CString::new(name).unwrap()).unwrap()
    }

    fn write(&self, id: u64, fh: u64, offset: u64, text: &str) {
        let args = WriteIn { fh, offset, size: text.len() as u32, write_flags: 0, lock_owner: 0, flags: 0, padding: 0 };
        let halves = text.as_bytes().split_at(text.len() / 2);
        let data = [halves.0, halves.1].map(|half| iovec { iov_base: half.as_ptr().cast_mut().cast(), iov_len: half.len() });
        assert_eq!(self.share.write(id, args, &data).unwrap().size, text.len() as u32);
    }

    fn seal(&self, id: u64) -> Option<u32> {
        seal(&self.share.getattr(id, None).unwrap().attr)
    }

    /// A part of the list of a folder from this place on: the names, what is said about them and where to go on from.
    fn list(&self, offset: u64, size: u32) -> Vec<(String, EntryOut, u64)> {
        let args = ReadIn { fh: 0, offset, size, read_flags: 0, lock_owner: 0, flags: 0, padding: 0 };
        let (mut out, mut list) = (Vec::new(), Vec::new());
        self.share.readdir(self.id, args, true, &mut out).unwrap();
        let mut rest = &out[..];
        while !rest.is_empty() {
            const HEAD: usize = size_of::<EntryOut>() + size_of::<Dirent>();
            let entry: EntryOut = unsafe { read_unaligned(rest.as_ptr().cast()) };
            let dirent: Dirent = unsafe { read_unaligned(rest.as_ptr().add(size_of::<EntryOut>()).cast()) };
            self.share.forget(entry.nodeid, 1);
            let name = String::from_utf8(rest[HEAD..HEAD + dirent.namelen as usize].into()).unwrap();
            list.push((name, entry, dirent.off));
            rest = &rest[HEAD + (dirent.namelen as usize).next_multiple_of(8)..];
        }
        list
    }

    /// The seal of a file from the list of its folder.
    fn listed(&self, name: &str) -> Option<u32> {
        let list = self.list(0, 1 << 16);
        seal(&list.iter().find(|entry| entry.0 == name).unwrap_or_else(|| panic!("{name} is not in the list")).1.attr)
    }
}

/// Linux gets a big list in parts, and we read ahead. If it has changed files itself in the meantime, the next part must say what is new
/// about them: Linux will trust it for an hour.
#[test]
fn the_rest_of_a_list_is_not_older_than_the_question() {
    let folder = Folder::new();
    let name = |n: usize| format!("f{n:02}");
    (0..60).for_each(|n| fs::write(folder.path.join(name(n)), "1").unwrap());
    let ids: Vec<u64> = (0..60).map(|n| folder.look(&name(n)).nodeid).collect();
    let mut seen = folder.list(0, 4096);
    assert!(seen.len() < 40, "everything has fit into the first part");
    let first = seen.len();
    let mut change: SetattrIn = unsafe { zeroed() };
    (change.valid, change.size) = (1 << 3, 5); // FATTR_SIZE
    let head: Header = unsafe { zeroed() };
    let write = |id: u64| {
        let _ours = folder.share.ours([id, 0], false); // as in `serve`
        folder.share.setattr(id, &head, unsafe { read_unaligned(&raw const change) }).unwrap();
    };
    ids.iter().for_each(|&id| write(id));
    while let Some(&(.., next)) = seen.last() {
        let more = folder.list(next, 4096);
        if more.is_empty() {
            break;
        }
        seen.extend(more);
    }
    assert_eq!(seen.len(), 62, "names together with the dots");
    let old = seen[first..].iter().filter(|(_, entry, _)| entry.nodeid != 0 && entry.attr.size != 5);
    assert_eq!(old.map(|entry| &entry.0[..]).collect::<Vec<_>>(), [""; 0], "old news in the rest of the list");
}

/// Our own writes do not touch the seal, but every edit of the contents by others changes it, wherever Linux asks about the file.
#[test]
fn only_foreign_edits_break_the_seal() {
    let folder = Folder::new();
    let (entry, fh) = folder.create("f");
    let mut before = seal(&entry.attr).expect("a new file has to have a seal");
    let same = |what: &str, before: u32| {
        assert_eq!(folder.seal(entry.nodeid), Some(before), "{what}: asked about the file");
        assert_eq!(seal(&folder.look("f").attr), Some(before), "{what}: asked about the name");
        assert_eq!(folder.listed("f"), Some(before), "{what}: read the folder");
    };
    same("created", before);
    for (what, _, edit) in FILES {
        for i in 0..5 {
            folder.write(entry.nodeid, fh, i * 3000, "ours");
        }
        same("written by ourselves", before);
        edit(&folder.path).unwrap();
        folder.write(entry.nodeid, fh, 1, "and ours again");
        let after = folder.seal(entry.nodeid).unwrap();
        assert_eq!(after == before, !matches!(what, "rewritten" | "appended" | "truncated"), "{what}");
        same(what, after);
        before = after;
    }
}

/// A file that a container has only read gets its seal from the list of the folder, and the very first write does not spoil it.
#[test]
fn a_listed_file_is_sealed_before_the_first_write() {
    let folder = Folder::new();
    fs::write(folder.path.join("f"), "1").unwrap();
    let before = folder.listed("f");
    assert!(before.is_some());
    let id = folder.look("f").nodeid;
    assert_eq!(folder.seal(id), None, "while we do not write ourselves, the count is not worth its price");
    let fh = folder.share.open(id, libc::O_RDWR as u32).unwrap();
    folder.write(id, fh, 0, "2");
    assert_eq!((folder.seal(id), folder.listed("f")), (before, before));
}

/// While a write of ours is under way, it is unknown whether macOS has counted it. And after a failed one the count is not trusted.
#[test]
fn an_unfinished_write_leaves_no_seal() {
    let folder = Folder::new();
    let (entry, _) = folder.create("f");
    let before = seal(&entry.attr);
    let own = folder.share.own(entry.nodeid).unwrap();
    own.begin();
    assert_eq!((folder.seal(entry.nodeid), folder.listed("f")), (None, None));
    own.end(false);
    let after = folder.seal(entry.nodeid);
    assert!(after.is_some() && after != before);
    let since = seal::now();
    own.begin();
    own.end(true);
    assert_eq!(own.seal(1, since), None, "a write began and ended while the list was being read");
}

/// The file was mapped into memory for writing: what is done to it then, macOS does not count.
#[test]
fn a_mapped_file_has_no_seal() {
    let folder = Folder::new();
    let (entry, fh) = folder.create("f");
    folder.write(entry.nodeid, fh, 0, "the contents");
    let before = folder.seal(entry.nodeid).unwrap();
    let real = OpenOptions::new().read(true).write(true).open(folder.path.join("f")).unwrap();
    let access = libc::PROT_READ | libc::PROT_WRITE;
    let map = unsafe { libc::mmap(null_mut(), 4096, access, libc::MAP_SHARED, real.as_raw_fd(), 0) };
    assert_ne!(map, libc::MAP_FAILED);
    assert_eq!((folder.seal(entry.nodeid), folder.listed("f")), (None, None));
    unsafe {
        map.cast::<u8>().write_volatile(b'!');
        libc::munmap(map, 4096);
    }
    drop(real);
    assert_ne!(folder.seal(entry.nodeid), Some(before));
}

/// While an eye is on a file, there is no need to ask about it again every minute. Unless it is mapped on the Mac: macOS does
/// not tell about the writes there, but it does tell about the mapping.
#[test]
fn a_watched_file_is_trusted_for_an_hour_unless_it_is_mapped() {
    let folder = Folder::new();
    let path = folder.path.join("f");
    fs::write(&path, "the contents").unwrap();
    let id = folder.look("f").nodeid;
    let ask = |id| folder.share.getattr(id, None).unwrap();
    assert_eq!(ask(id).valid, SHORT);
    folder.cover(folder.id);
    folder.cover(id);
    let real = OpenOptions::new().read(true).write(true).open(&path).unwrap();
    // Writing can be allowed later, and mprotect does not tell, so a mapping for reading is enough.
    for access in [libc::PROT_READ, libc::PROT_READ | libc::PROT_WRITE] {
        let (mut entry, mut before) = (folder.look("f"), ask(id));
        assert_eq!((entry.entry_valid, ask(folder.id).valid, before.valid), (SURE, SURE, SURE));
        // The tests next to this one can make Linux forget too, but not every time.
        let kept = (0..100).any(|_| {
            (entry, before) = (folder.look("f"), ask(id));
            folder.trusts(&entry) == (true, true)
        });
        assert!(kept, "nothing has changed, but Linux will ask again");
        let map = unsafe { libc::mmap(null_mut(), 4096, access, libc::MAP_SHARED, real.as_raw_fd(), 0) };
        assert_ne!(map, libc::MAP_FAILED);
        settle(false);
        assert!(!folder.trusts(&entry).1, "Linux was not told about the mapping");
        let mapped = ask(id);
        assert_eq!((mapped.valid, seal(&mapped.attr)), (SHORT, None));
        unsafe { libc::munmap(map, 4096) };
        let after = ask(id);
        assert_eq!(after.valid, SURE);
        assert_ne!(seal(&after.attr), seal(&before.attr), "it may have changed while it was mapped");
    }
}

/// A name is looked up for the second time: next Linux will ask about the file itself, so it is watched from now on.
#[test]
fn a_file_looked_up_twice_is_watched() {
    let folder = Folder::new();
    fs::write(folder.path.join("f"), "").unwrap();
    let look = || folder.share.lookup(folder.id, c"f").unwrap().nodeid;
    let id = look();
    let covered = || folder.share.node(id).unwrap().covered;
    assert!(!covered(), "asked only once");
    sleep(Duration::from_millis(2 * AGAIN));
    look();
    wait("an eye on the file", covered);
}

/// A shared file was replaced by another one that has as many edits.
#[test]
fn a_replaced_file_has_another_seal() {
    let folder = Folder::new();
    let (old, new) = (folder.path.join("f"), folder.path.join("t"));
    fs::write(&old, "first").unwrap();
    watch([old.to_str().unwrap()].into_iter());
    let before = folder.listed("f").unwrap();
    let id = folder.look("f").nodeid;
    fs::write(&new, "other").unwrap();
    assert_eq!(folder.listed("t"), Some(before), "both were written once");
    fs::rename(&new, &old).unwrap();
    find_roots();
    let after = folder.seal(id);
    assert!(after.is_some() && after != Some(before), "{before} {after:?}");
}
