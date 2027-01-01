//! The witness: finds out if fseventsd is late, the macOS service that tells all programs on the Mac about file edits.
//!
//! It can break on the go: it takes a whole CPU core, and news comes seconds later or never
//! (https://developer.apple.com/forums/thread/849819). Two see an edit in a file that a container watches: the eye (see
//! share/heed.rs) and the service. If only the eye has, this is not an illness yet: the service tells about a write
//! only when the file is closed. On such a suspicion the witness changes a file in its own folder and waits for news.

use std::{
    ffi::{CStr, CString, c_char, c_void},
    fs,
    io::Write,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering::SeqCst},
        mpsc::{Receiver, Sender, channel},
    },
    thread::sleep,
    time::{Duration, Instant},
};

use crate::{
    folders,
    home::Home,
    threads::{lock, spawn},
};

/// Usually the news comes in 10-30 ms, on a busy Mac in a hundred. Containers need not wait for it any longer.
const LATE: Duration = Duration::from_millis(500);
/// We tell the user only if the news was this late twice in a row: a healthy Mac needs no restart,
/// and on a busy one a healthy service can be too slow too, for example after a git checkout.
const SICK: Duration = Duration::from_secs(1);
const SECOND: Duration = Duration::from_secs(10);
/// We do not wait longer: nobody needs such news any more.
const PATIENCE: Duration = Duration::from_secs(20);
/// We do not check a healthy service more often than this, and do not ask a sick one more often if it is well again.
const REST: Duration = Duration::from_secs(600);
const AGAIN: Duration = Duration::from_secs(30);

static BUSY: AtomicBool = AtomicBool::new(false);
static CHECKED: Mutex<Option<Instant>> = Mutex::new(None);
static LATENESS: AtomicBool = AtomicBool::new(false);

/// Is the service late.
pub fn late() -> bool {
    LATENESS.load(SeqCst)
}

/// An eye has seen an edit, and the service is still silent about it.
pub fn doubt(home: &Home) {
    let rested = lock(&CHECKED).is_none_or(|checked| checked.elapsed() > REST);
    if !rested || BUSY.swap(true, SeqCst) {
        return;
    }
    let home = home.clone();
    spawn(move || {
        let (sender, heard) = channel();
        let sender: &'static Sender<()> = Box::leak(Box::new(sender)); // the service may call us even after the stop
        let (mut sick, mut told) = (0, false);
        loop {
            let delay = probe(&home, sender, &heard);
            let late = delay.is_none_or(|delay| delay > LATE);
            LATENESS.store(late, SeqCst);
            sick = if delay.is_none_or(|delay| delay > SICK) { sick + 1 } else { 0 };
            let trouble = if told { late } else { sick > 1 };
            if trouble != told {
                say(trouble);
                told = trouble;
            }
            if !late {
                break;
            }
            sleep(if told { AGAIN } else { SECOND });
        }
        *lock(&CHECKED) = Some(Instant::now());
        BUSY.store(false, SeqCst);
    });
}

/// Tells the log about a change, once. geckon status takes it from there.
fn say(late: bool) {
    // When the disk of the Mac is full, eprintln! would bring down the thread and all of Linux, see `stop_on_panic`.
    let _ = writeln!(
        std::io::stderr(),
        "{MARK}{}",
        if late {
            "macOS tells programs about edited files late, its service fseventsd is overloaded. geckon itself watches the files \
             containers wait for. Restarting the Mac helps other programs"
                .to_string()
        } else {
            FINE.into()
        }
    );
}

const MARK: &str = "geckon-watch: ";
const FINE: &str = "ok";

/// What to tell the user.
pub fn trouble(home: &Home) -> Option<String> {
    home.last_message(MARK).filter(|text| text != FINE)
}

/// How long it takes the service to tell about a new file. None: it has not told in time.
fn probe(home: &Home, sender: &'static Sender<()>, heard: &Receiver<()>) -> Option<Duration> {
    let folder = home.0.join("probe");
    let _ = fs::create_dir(&folder);
    let folder = fs::canonicalize(folder).ok()?;
    let stream = folders::listen(&[CString::new(folder.to_str()?).ok()?], on_probe, (&raw const *sender).cast_mut().cast(), 0)?;
    sleep(Duration::from_millis(100)); // it may also tell about what was before the start
    while heard.try_recv().is_ok() {}
    let (file, began) = (folder.join("file"), Instant::now());
    let _ = fs::write(&file, "");
    let delay = heard.recv_timeout(LATE).or_else(|_| {
        LATENESS.store(true, SeqCst); // this is clear already, and how late it is we learn later
        heard.recv_timeout(PATIENCE)
    });
    let delay = delay.ok().map(|()| began.elapsed());
    folders::drop_stream(stream);
    let _ = fs::remove_dir_all(folder);
    delay
}

extern "C" fn on_probe(_: folders::Ref, info: *mut c_void, count: usize, paths: *const *const c_char, _: *const u32, _: folders::Ref) {
    // SAFETY: macOS promises `count` paths until the handler returns.
    let named = |i| unsafe { CStr::from_ptr(*paths.add(i)) }.to_bytes().ends_with(b"/probe/file");
    if (0..count).any(named) {
        // SAFETY: `info` is `sender`, it lives as long as the process.
        let _ = unsafe { &*info.cast::<Sender<()>>() }.send(());
    }
}
