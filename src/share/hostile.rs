//! A Linux that cannot be trusted. Whatever a request holds, it cannot leave the shared folder and cannot crash geckon.

use std::{
    fs,
    path::PathBuf,
    sync::{MutexGuard, atomic::AtomicU64 as Word},
    thread,
};

use super::{fuzz::alone, *};

/// A shared folder, and next to it a file that Linux must not know about.
pub(super) struct Shared {
    pub(super) around: PathBuf,
    pub(super) share: Share,
    _alone: MutexGuard<'static, ()>,
}

impl Shared {
    pub(super) fn new(name: &str) -> Shared {
        let _alone = alone();
        let around = std::env::temp_dir().canonicalize().unwrap().join(format!("geckon-{name}-{}", std::process::id()));
        fs::create_dir_all(around.join("shared")).unwrap();
        fs::write(around.join("out"), "secret").unwrap();
        fs::write(around.join("shared/in"), "1").unwrap();
        let share = Share::new(&around.join("shared"), SHARES.len() - 1);
        Shared { around, share, _alone }
    }

    /// A request with these arguments. Returns the error as Linux sees it, zero for an answer without an error.
    fn ask(&self, opcode: u32, nodeid: u64, args: &[Word]) -> i32 {
        self.answer(opcode, nodeid, args, false).0
    }

    /// The same with the answer itself. `waiting`: it is a processor of the virtual machine that asks, not the queue.
    pub(super) fn answer(&self, opcode: u32, nodeid: u64, args: &[Word], waiting: bool) -> (i32, [u64; 256]) {
        let mut ask: Header = unsafe { zeroed() };
        (ask.opcode, ask.nodeid) = (opcode, nodeid);
        let (head, mut room) = ([ask], [0u64; 256]);
        let part = |from: *mut c_void, size| iovec { iov_base: from, iov_len: size };
        let request =
            [part(head.as_ptr().cast_mut().cast(), size_of::<Header>()), part(args.as_ptr().cast_mut().cast(), size_of_val(args))];
        let answer = room.as_mut_ptr();
        let reply = [part(answer.cast(), 16), part(answer.wrapping_add(2).cast(), 254 * 8)];
        self.share.handle(&request, &reply, waiting, &|address, _| Some(std::ptr::without_provenance_mut(address as usize)));
        (unsafe { answer.cast::<i32>().add(1).read() }, room)
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.around);
    }
}

pub(super) fn words<const N: usize>(numbers: [u64; N]) -> [Word; N] {
    numbers.map(Word::new)
}

/// One CPU asks about a name, and another one changes it in memory meanwhile: a checked name to "../out" and back.
#[test]
fn a_name_changed_on_the_way_does_not_leave_the_folder() {
    let shared = Shared::new("swapped");
    let [good, bad] = [*b"aaaout\0\0", *b"../out\0\0"].map(u64::from_ne_bytes);
    let (name, done) = (words([good]), AtomicBool::new(false));
    let escaped = thread::scope(|scope| {
        scope.spawn(|| {
            while !done.load(SeqCst) {
                [bad, good].iter().for_each(|&text| name[0].store(text, SeqCst));
            }
        });
        let escaped = (0..100_000).find(|_| shared.ask(LOOKUP, ROOT, &name) == 0);
        done.store(true, SeqCst);
        escaped
    });
    assert_eq!(escaped, None, "Linux found a file next to the shared folder");
}

#[test]
fn strange_numbers_are_refused() {
    let shared = Shared::new("numbers");
    let id = shared.share.lookup(ROOT, c"in").unwrap().nodeid;
    let fh = shared.share.open(id, libc::O_RDWR as u32).unwrap();
    // The place for the answer is smaller than the mark of the end of a folder.
    assert_eq!(shared.ask(READDIR, ROOT, &words([0, 0, 1, 0, 1 << 32])), -linux(libc::EINVAL));
    assert_eq!(shared.ask(FALLOCATE, id, &words([fh, u64::MAX, 1, 0])), -linux(libc::EFBIG));
    // The counters begin in the middle of a number: an atomic addition at such an address would crash geckon.
    let init = |page: u64| words([7 | 38 << 32, 0, u64::from(MAGIC) << 32, page, 0, 0, 0, 0]);
    let _ = shared.ask(INIT, ROOT, &init(4097));
    assert!(shared.share.counters.load(SeqCst).is_null());
    // Or they do not fit into the memory of Linux: geckon would write behind its end.
    let mut args: InitIn = unsafe { zeroed() };
    args.magic = MAGIC;
    let room = std::cell::Cell::new(0);
    shared.share.init(args, &|_, size| {
        room.set(size);
        None
    });
    assert_eq!(room.get() as u64, (MESSAGES + 1) * 4);
    assert!(shared.share.counters.load(SeqCst).is_null());
}

/// Arguments that do not fit into the usual place arrive whole.
#[test]
fn long_arguments_arrive_whole() {
    let shared = Shared::new("long");
    let id = shared.share.lookup(ROOT, c"in").unwrap().nodeid;
    let value: Vec<u8> = (0..2 * FEW).map(|number| number as u8).collect();
    let mut args = [(value.len() as u32).to_ne_bytes(), [0; 4]].concat();
    args.extend(b"user.long\0");
    args.extend(&value);
    args.resize(args.len().next_multiple_of(8), 0);
    let args: Vec<Word> = args.as_chunks().0.iter().map(|&bytes| Word::new(u64::from_ne_bytes(bytes))).collect();
    assert_eq!(shared.ask(SETXATTR, id, &args), 0);
    assert_eq!(shared.share.at(id, |place| place.xattr(c"user.long")).unwrap(), value);
}
