//! Someone on the Mac waits for an answer, and macOS should know about it.
//!
//! An empty virtual machine lives on the small processors, and so does the answer to the first question after a pause.
//! macOS has a word for "someone waits": an interval with a deadline, the way audio programs name the time when the
//! sound has to be ready. A group of threads gets the fast ones while it is late, and for 30 to 50 ms after that.
//!
//! So an interval lasts from a question to its answer, both times are real, and the deadline is our own. Only this Mac
//! may ask, through a published port or docker.sock, or by saving a file, see edited(). Everything else, such as an open
//! page that checks its connection, says nothing, and the machine stays where it is.
//!
//! A docker command has many answers, and whoever has started it waits for the last one, see command(). A page asks for
//! its scripts, and they ask for their data, so after an answer of a port the next question is often near, see NEAR.
//!
//! What the guest does by itself has nobody who waits, but on mains power there is no battery to save. So there steady
//! work gets the fast processors too, see works().

use crate::group;
use std::ffi::{c_char, c_int, c_void};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Condvar, LazyLock, Mutex};
use std::thread;
use std::time::Duration;

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    /// The seconds until the battery is empty, -1 while macOS does not know them yet, -2 on mains power.
    fn IOPSGetTimeRemainingEstimate() -> f64;
}

unsafe extern "C" {
    fn notify_register_check(name: *const c_char, token: *mut c_int) -> u32;
    fn notify_check(token: c_int, changed: *mut c_int) -> u32;
}

#[link(name = "objc")]
unsafe extern "C" {
    fn objc_getClass(name: *const c_char) -> *mut c_void;
    fn sel_registerName(name: *const c_char) -> *mut c_void;
    fn objc_msgSend();
    fn os_workgroup_interval_start(group: *mut c_void, start: u64, deadline: u64, data: *mut c_void) -> c_int;
    fn os_workgroup_interval_finish(group: *mut c_void, data: *mut c_void) -> c_int;
}

/// Somebody has asked something: on which connection and at which port, since when, and until when we believe that it
/// is worth waiting for. All times are in nanoseconds, see group::now().
#[derive(Clone, Copy)]
struct Question {
    id: u64,
    port: u64,
    since: u64,
    until: u64,
}

struct Row {
    /// Questions without an answer, the oldest first.
    waiting: Vec<Question>,
    /// There is a question that macOS has not heard about.
    new: bool,
    /// The question the interval is about.
    open: Option<Question>,
    /// Ports that have had the fast processors, and when this will be forgotten.
    debts: Vec<(u64, u64)>,
    /// When we last told macOS about somebody who waits, or decided not to.
    last: u64,
    /// When to call the processors of the guest into the group.
    call: u64,
    /// When the timer looks here again.
    wakes: u64,
    /// Until when the next question would be near, see NEAR, and how often we have waited for one in vain, one time
    /// after another.
    near: u64,
    vain: u32,
}

static ROW: Mutex<Row> = Mutex::new(Row {
    waiting: Vec::new(),
    new: false,
    open: None,
    debts: Vec::new(),
    last: 0,
    call: u64::MAX,
    wakes: u64::MAX,
    near: 0,
    vain: 0,
});
static SOONER: Condvar = Condvar::new();
static ON: AtomicBool = AtomicBool::new(false);
/// Cheap answers for the threads that carry the data: is there anything to tell, how many questions there are, and
/// until when the threads stay in the group.
static NEWS: AtomicBool = AtomicBool::new(false);
static WAITING: AtomicUsize = AtomicUsize::new(0);
static UNTIL: AtomicU64 = AtomicU64::new(0);

const MILLISECOND: u64 = 1_000_000;
/// How soon we want to answer: a warm virtual machine on a fast processor manages it.
const DEADLINE: u64 = MILLISECOND / 10;
/// Two calls cost 8 us, as much as a small question gains. macOS remembers the last one longer than this.
const BEAT: u64 = 25 * MILLISECOND;
/// A question that has no answer by now is something else: a page that waits for news. It keeps its connection for
/// hours, and nobody waits for the page.
const LONG: u64 = 150 * MILLISECOND;
/// How long the threads stay in the group after a question. To be in the group gives a published port nothing, and
/// takes nothing away.
const STAY: u64 = 2000 * MILLISECOND;
/// After that a processor that works inside the guest joins only at its next exit, so we call them all. An answer that
/// takes less than this does not need it.
const CALL: u64 = MILLISECOND;
/// How often to look at the other programs.
const SECOND: u64 = 1000 * MILLISECOND;
/// The same work takes several times more energy on a fast processor, and a program that looks at a port ten times a
/// second is not in a hurry. So one port has them for a thirtieth of the time: an interval is forgotten after a time so
/// many times longer. A person who opens a page every five seconds never notices.
const PRICE: u64 = 30;
/// All ports together have them for a tenth of the time.
const PRICE_FOR_ALL: u64 = 10;
/// How much may wait to be forgotten. After a rest it is ten seconds of the fast processors at once, and thirty for all
/// ports: somebody may well open a page every two seconds for some minutes.
const CREDIT: u64 = 300 * SECOND;
/// The number under which all ports together have their debt.
const ALL: u64 = u64::MAX;
/// The number of docker.sock among the connections and the ports. The others count from one, and a port has an address
/// in its number.
const DOCKER: u64 = 0;
/// Its debt is its own, or a server that writes its log to a terminal all day long would take the fast processors away
/// from the pages. It is a tenth of the time too, but five minutes at once: most commands that somebody waits for end
/// sooner.
const PRICE_FOR_DOCKER: u64 = 10;
const CREDIT_FOR_DOCKER: u64 = 3000 * SECOND;
/// How long after an answer of a port we expect the next question, and tell macOS so every BEAT. This costs little by
/// itself, but whatever else works in the guest gets the fast processors too.
const NEAR: u64 = 250 * MILLISECOND;
/// If nobody has come so many times in a row, we stop waiting: a program looks at a port once a second. The first
/// question that is near again brings it back.
const VAIN: u32 = 3;
/// The number of this expectation among the connections and the ports. Its debt is its own, so a program that looks at
/// a port all day long ends it, and not the intervals of the questions: a tenth of the time, and half a minute at once.
const NEXT: u64 = u64::MAX - 1;
const PRICE_FOR_NEXT: u64 = 10;
/// The number of a saved file among them. It costs as much as a port does, but the ports do not pay for it.
const EDIT: u64 = u64::MAX - 2;
/// The number of the guest's own work among them. It has the fast processors for a third of the time, and a hundred
/// seconds at once. This is for work in many pieces: if one goes on for long, macOS moves it to them by itself.
const OWN: u64 = u64::MAX - 3;
const PRICE_FOR_OWN: u64 = 3;
/// The guest is at work if its processors together have been busy for so much of such a time, in percent of one
/// processor. A server that only looks whether there is something to do needs less than a millisecond for it.
const BUSY: u64 = 75;
const WINDOW: u64 = 4 * MILLISECOND;
/// Until when the processors need not count, because the answer would be no. What they have done since when.
static QUIET: AtomicU64 = AtomicU64::new(u64::MAX);
static WORK: AtomicU64 = AtomicU64::new(0);
static BEGAN: AtomicU64 = AtomicU64::new(0);

/// Without this nothing is said to macOS, and everything works as before.
pub fn begin() {
    if !ON.swap(true, Relaxed) {
        QUIET.store(0, Relaxed);
        let _ = thread::Builder::new().name("due".into()).spawn(timer);
    }
}

/// A question to this port has come on this connection. Costs nothing: first the guest gets the question, and then
/// tell() has time.
pub fn asks(id: u64, port: u64) {
    if !ON.load(Relaxed) {
        return;
    }
    let mut row = ROW.lock().unwrap();
    let now = group::now();
    if now < row.near && id != EDIT {
        row.vain = 0;
    }
    row.waiting.retain(|question| question.id != id);
    if row.affords(port, now) {
        row.waiting.push(Question { id, port, since: now, until: now + LONG });
        row.new = true;
    }
    row.count();
    NEWS.store(true, Relaxed);
}

/// Somebody has saved a file on this Mac, and the guest is about to hear of it. A development server makes the new page
/// now, and somebody looks at the screen. But nobody will say when the page is ready, so this is a question without an
/// answer, and it ends as they all do. The caller goes on to tell the guest, and the timer speaks.
pub fn edited() {
    asks(EDIT, EDIT);
    let mut row = ROW.lock().unwrap();
    if row.new {
        row.wakes = group::now();
        SOONER.notify_one();
    }
}

/// A docker command has been told something or has said something, and whoever has started it waits for its end. Its
/// programs work in small pieces with pauses between them, and each piece would start on a small processor. An interval
/// that goes on does not help them: macOS learns from the end of one, and soon forgets. So from the first word until
/// STAY after the last one there is an interval after another, BEAT each. The caller carries data, and the timer
/// speaks.
pub fn command() {
    if !ON.load(Relaxed) {
        return;
    }
    let mut row = ROW.lock().unwrap();
    let now = group::now();
    if !row.affords(DOCKER, now) {
        return;
    }
    if row.expects(DOCKER, now, now + STAY) {
        row.wakes = now;
        SOONER.notify_one();
    }
}

/// A processor of the guest has been at work for so long, see group::enters(). Its own thread says so, and it must not
/// wait here.
pub(crate) fn works(spent: u64, now: u64) {
    if now < QUIET.load(Relaxed) {
        return;
    }
    let began = BEGAN.load(Relaxed);
    let time = now.saturating_sub(began);
    let spent = spent.min(time); // the rest of it was before
    let work = WORK.fetch_add(spent, Relaxed) + spent;
    if time < WINDOW || BEGAN.compare_exchange(began, now, Relaxed, Relaxed).is_err() {
        return;
    }
    WORK.store(0, Relaxed);
    // A processor that works comes here with every tick of Linux. If nobody has come for long, there was a rest, or a
    // thread has waited for the Mac.
    if time > 5 * WINDOW || work * 100 < time * BUSY {
        return;
    }
    if let Ok(mut row) = ROW.try_lock()
        && row.expects(OWN, now, now + LONG)
    {
        row.wakes = now;
        SOONER.notify_one();
    }
}

/// The answer to it has come, or the connection is over.
pub fn answered(id: u64) {
    if WAITING.load(Relaxed) != 0 {
        let mut row = ROW.lock().unwrap();
        let before = row.waiting.len();
        row.waiting.retain(|question| question.id != id);
        let mut news = row.open.is_some_and(|open| open.id == id);
        if row.waiting.len() < before {
            let now = group::now();
            row.near = now + NEAR;
            news |= row.vain < VAIN && row.affords(NEXT, now) && row.expects(NEXT, now, now + NEAR);
        }
        row.count();
        if news {
            NEWS.store(true, Relaxed);
        }
    }
}

/// The guest has got its questions, and the Mac its answers: now nobody waits for this thread, and it can tell macOS.
pub fn tell() {
    if !NEWS.load(Relaxed) {
        return;
    }
    let mut row = ROW.lock().unwrap();
    NEWS.store(false, Relaxed);
    row.tell(group::now());
    let next = row.next();
    if next < row.wakes {
        row.wakes = next;
        SOONER.notify_one();
    }
}

/// Whether the threads should be in the group.
pub(crate) fn expected(now: u64) -> bool {
    now < UNTIL.load(Relaxed)
}

/// What happens without any news: see Row::next().
fn timer() {
    let mut row = ROW.lock().unwrap();
    loop {
        let now = group::now();
        row.tell(now);
        row.wakes = row.next();
        row = if row.wakes == u64::MAX {
            SOONER.wait(row).unwrap()
        } else {
            let pause = row.wakes.saturating_sub(now).max(MILLISECOND);
            SOONER.wait_timeout(row, Duration::from_nanos(pause)).unwrap().0
        };
    }
}

impl Row {
    fn tell(&mut self, now: u64) {
        let broke = !self.affords(DOCKER, now);
        if self.has(OWN) && !(self.affords(OWN, now) && plugged()) {
            self.rests(now);
        }
        self.vain += u32::from(self.waiting.iter().any(|question| question.id == NEXT && now >= question.until));
        self.waiting.retain(|question| now < question.until && !(question.id == DOCKER && broke));
        self.count();
        let asked = std::mem::take(&mut self.new) && now - self.last >= BEAT;
        let gone = self.open.is_some_and(|open| self.waiting.iter().all(|question| question.id != open.id));
        let beat = now - self.last >= BEAT;
        let goes_on =
            self.has(DOCKER) && (gone || self.open.is_none() || beat) || (self.has(NEXT) || self.has(OWN)) && beat;
        let mut question = self.waiting.last().copied().filter(|_| asked || goes_on);
        // If we come very late, the whole process has been standing still, and that costs nothing.
        let spent = (now - self.last).min(STAY);
        if now >= self.call {
            self.call = u64::MAX;
            group::call();
        }
        if question.is_some() {
            self.last = now;
        } else if !gone {
            return;
        }
        if question.is_some() && unwelcome() {
            question = None;
            self.waiting.retain(|question| question.id != NEXT); // nobody waits yet
            self.rests(now);
        }
        if question.is_some() {
            if UNTIL.swap(now + STAY, Relaxed) <= now {
                self.call = now + CALL;
            }
        } else if self.open.is_some() {
            // Only a member of the group may finish its interval.
            UNTIL.fetch_max(now + SECOND / 10, Relaxed);
        }
        group::join();
        let Some(group) = group::ours() else { return };
        if let Some(open) = self.open.take() {
            finish(group);
            self.charge(open.port, spent, now);
        }
        if let Some(Question { id, since, .. }) = question
            && let since = if matches!(id, DOCKER | NEXT | OWN) { now } else { since }
            && start(group, since, since + DEADLINE)
        {
            self.open = question;
        }
    }

    /// There is no question now, but until then there may be one, or work: DOCKER, NEXT or OWN. They come before the
    /// questions in the list, so a port gets the interval, and then it goes back to them. Returns true if we did not
    /// expect anything.
    fn expects(&mut self, id: u64, now: u64, until: u64) -> bool {
        if let Some(question) = self.waiting.iter_mut().find(|question| question.id == id) {
            question.until = until;
            return false;
        }
        self.waiting.insert(0, Question { id, port: id, since: now, until });
        self.count();
        true
    }

    /// The guest's own work goes on without the fast processors, and for a second nobody needs to look at it.
    fn rests(&mut self, now: u64) {
        self.waiting.retain(|question| question.id != OWN);
        QUIET.store(now + SECOND, Relaxed);
    }

    fn has(&self, id: u64) -> bool {
        self.waiting.iter().any(|question| question.id == id)
    }

    /// Whether this port may have the fast processors again.
    fn affords(&self, port: u64, now: u64) -> bool {
        let credit = if port == DOCKER { CREDIT_FOR_DOCKER } else { CREDIT };
        let ours = |other: u64| other == port || other == ALL && port != DOCKER && port < OWN;
        self.debts.iter().all(|&(other, until)| !ours(other) || until < now + credit)
    }

    /// This port has just had them for so long.
    fn charge(&mut self, port: u64, spent: u64, now: u64) {
        self.debts.retain(|&(_, until)| until > now);
        let prices = match port {
            DOCKER => &[(DOCKER, PRICE_FOR_DOCKER)][..],
            NEXT => &[(NEXT, PRICE_FOR_NEXT)],
            EDIT => &[(EDIT, PRICE)],
            OWN => &[(OWN, PRICE_FOR_OWN)],
            _ => &[(port, PRICE), (ALL, PRICE_FOR_ALL)],
        };
        for &(port, price) in prices {
            match self.debts.iter_mut().find(|(other, _)| *other == port) {
                Some((_, until)) => *until += spent * price,
                None => self.debts.push((port, now + spent * price)),
            }
        }
    }

    /// These have no answer that ends them, so the answers of the ports need not look here because of them.
    fn count(&self) {
        let endless = [DOCKER, NEXT, EDIT, OWN].iter().filter(|&&id| self.has(id)).count();
        WAITING.store(self.waiting.len() - endless, Relaxed);
    }

    /// When something happens without any news: a question gets old, or it is time for the call, or a command still
    /// runs, or a port has just answered, or the guest works.
    fn next(&self) -> u64 {
        let old = self.waiting.iter().map(|question| question.until).min().unwrap_or(u64::MAX);
        let beat = match self.open {
            _ if self.has(NEXT) || self.has(OWN) => self.last + BEAT,
            _ if !self.has(DOCKER) => u64::MAX,
            Some(_) => self.last + BEAT,
            None => self.last + SECOND, // the Mac is busy or saves energy, and we only look whether it still does
        };
        old.min(beat).min(self.call)
    }
}

fn start(group: *mut c_void, since: u64, until: u64) -> bool {
    let refused = unsafe { os_workgroup_interval_start(group, ticks(since), ticks(until), null_mut()) };
    #[cfg(test)]
    {
        tests::TOLD[usize::from(refused != 0)].fetch_add(1, Relaxed);
        tests::BEGUN.store(since, Relaxed);
    }
    refused == 0
}

fn finish(group: *mut c_void) {
    let _refused = unsafe { os_workgroup_interval_finish(group, null_mut()) };
    #[cfg(test)]
    tests::TOLD[1].fetch_add(u64::from(_refused != 0), Relaxed);
}

/// Both clocks count from the start of the Mac and stand still while it sleeps.
#[allow(deprecated)] // the advice is to take another crate for the same function
fn ticks(time: u64) -> u64 {
    static BASE: LazyLock<libc::mach_timebase_info> = LazyLock::new(|| {
        let mut base = libc::mach_timebase_info { numer: 1, denom: 1 };
        unsafe { libc::mach_timebase_info(&mut base) };
        base
    });
    (u128::from(time) * u128::from(BASE.denom) / u128::from(BASE.numer)) as u64
}

/// When we looked, what the fast processors had done by then, were they taken, and what the two answers were.
static SEEN: Mutex<(u64, [u32; 4], bool, bool, bool)> = Mutex::new((0, [0; 4], false, false, false));

/// Other programs have taken all the fast processors, so one for us would be taken from them. Or the owner of the Mac
/// has turned Low Power Mode on and prefers the battery.
fn unwelcome() -> bool {
    look().0
}

/// The Mac does not live on its battery.
fn plugged() -> bool {
    look().1
}

/// Looks once a second at most, and only if someone asks.
fn look() -> (bool, bool) {
    let mut seen = SEEN.lock().unwrap();
    let now = group::now();
    if now.saturating_sub(seen.0) >= SECOND {
        let done = fast_ones();
        let spent = std::array::from_fn(|i| done[i].wrapping_sub(seen.1[i]));
        let taken = group::judge(seen.2, &spent);
        *seen = (now, done, taken, taken || saving(), mains(seen.4));
    }
    (seen.3, seen.4)
}

/// Whether the Mac is on mains power, and it was so before. Another program of macOS keeps the answer, and while the Mac
/// is busy it takes milliseconds. The network waits for us meanwhile, so we ask again only after a change. To look for
/// one costs nothing, macOS writes it into memory that we can read. This is kIOPSNotifyTimeRemaining, not the rarer
/// kIOPSNotifyPowerSource: the answer is kept under this very name, so after the notification it is the new one.
fn mains(before: bool) -> bool {
    static CHANGES: LazyLock<c_int> = LazyLock::new(|| {
        let mut token = -1;
        unsafe { notify_register_check(c"com.apple.system.powersources.timeremaining".as_ptr(), &mut token) };
        token
    });
    let mut changed = 1; // so it is the first time, and if macOS does not want to tell us
    unsafe { notify_check(*CHANGES, &mut changed) };
    if changed == 0 {
        return before;
    }
    #[cfg(test)]
    tests::ASKED.fetch_add(1, Relaxed);
    unsafe { IOPSGetTimeRemainingEstimate() == -2.0 }
}

/// What the fast processors have done since the start of the Mac, in ticks: user, system, idle, nice. The small ones
/// come first in the list, and an Intel Mac has none.
fn fast_ones() -> [u32; 4] {
    #[allow(deprecated)] // the advice is to take another crate for the same functions
    static HOST: LazyLock<libc::mach_port_t> = LazyLock::new(|| unsafe { libc::mach_host_self() });
    static SMALL: LazyLock<usize> = LazyLock::new(|| {
        let (mut small, mut size) = (0 as c_int, size_of::<c_int>());
        let name = c"hw.perflevel1.logicalcpu".as_ptr();
        unsafe { libc::sysctlbyname(name, (&raw mut small).cast(), &mut size, null_mut(), 0) };
        small as usize
    });
    let mut sum = [0u32; 4];
    let (mut count, mut list, mut size) = (0, null_mut(), 0);
    unsafe {
        if libc::host_processor_info(*HOST, libc::PROCESSOR_CPU_LOAD_INFO, &mut count, &mut list, &mut size) != 0 {
            return sum;
        }
        for one in std::slice::from_raw_parts(list.cast::<[u32; 4]>(), count as usize).iter().skip(*SMALL) {
            (0..4).for_each(|i| sum[i] = sum[i].wrapping_add(one[i]));
        }
        #[allow(deprecated)]
        libc::vm_deallocate(libc::mach_task_self(), list as usize, size as usize * size_of::<c_int>());
    }
    sum
}

/// [[NSProcessInfo processInfo] isLowPowerModeEnabled]. The audio library has brought Foundation, see group.rs.
fn saving() -> bool {
    type Object = unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void;
    type Answer = unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool;
    unsafe {
        let class = objc_getClass(c"NSProcessInfo".as_ptr());
        if class.is_null() {
            return false;
        }
        let object: Object = std::mem::transmute(objc_msgSend as *const ());
        let answer: Answer = std::mem::transmute(objc_msgSend as *const ());
        let info = object(class, sel_registerName(c"processInfo".as_ptr()));
        answer(info, sel_registerName(c"isLowPowerModeEnabled".as_ptr()))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::cell::Cell;
    use std::sync::{MutexGuard, Once};

    /// How often we have asked another program where the power comes from.
    pub(super) static ASKED: AtomicU64 = AtomicU64::new(0);

    /// How many intervals macOS has accepted, and how often it has refused something.
    pub static TOLD: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    pub(super) static BEGUN: AtomicU64 = AtomicU64::new(0);

    fn sleep(ms: u64) {
        thread::sleep(Duration::from_millis(ms));
    }

    fn asks(id: u64) {
        super::asks(id, 80);
    }

    /// As long as the row has this debt, we expect no questions after an answer.
    const NOBODY_NEAR: (u64, u64) = (NEXT, u64::MAX);

    /// Loads the audio library, and Foundation with it. The tests wait for each other, and the Mac has no other work.
    pub(crate) fn alone() -> MutexGuard<'static, ()> {
        static ALONE: Mutex<()> = Mutex::new(());
        static ONCE: Once = Once::new();
        let alone = ALONE.lock().unwrap_or_else(|error| error.into_inner());
        ONCE.call_once(group::create);
        while group::handle().is_null() {
            sleep(5);
        }
        *SEEN.lock().unwrap() = (u64::MAX, [0; 4], false, false, true);
        begin();
        QUIET.store(0, Relaxed);
        ROW.lock().unwrap().waiting.clear(); // left by another test
        NEWS.store(true, Relaxed);
        tell();
        sleep(200);
        (0..60).take_while(|_| !rests()).for_each(|_| sleep(20));
        assert!(rests() && about().is_none());
        UNTIL.store(0, Relaxed);
        let mut row = ROW.lock().unwrap();
        row.last = 0;
        (row.near, row.vain) = (0, 0);
        row.debts = vec![NOBODY_NEAR];
        drop(row);
        TOLD.iter().for_each(|told| told.store(0, Relaxed));
        alone
    }

    fn expected() -> bool {
        super::expected(group::now())
    }

    fn told() -> [u64; 2] {
        [0, 1].map(|at| TOLD[at].load(Relaxed))
    }

    fn about() -> Option<u64> {
        ROW.lock().unwrap().open.map(|question| question.id)
    }

    pub(crate) fn runs() -> bool {
        ROW.lock().unwrap().has(DOCKER)
    }

    fn near() -> bool {
        ROW.lock().unwrap().has(NEXT)
    }

    fn rests() -> bool {
        ROW.lock().unwrap().wakes == u64::MAX
    }

    /// An interval lasts from a question to its answer, and macOS accepts it.
    #[test]
    fn questions() {
        let _alone = alone();
        ON.store(false, Relaxed);
        asks(1);
        assert!(ROW.lock().unwrap().waiting.is_empty(), "turned off");
        ON.store(true, Relaxed);

        asks(1);
        assert_eq!((told(), about()), ([0, 0], None), "first the guest gets the question");
        tell();
        assert_eq!((told(), about(), group::ours().is_some()), ([1, 0], Some(1), true));
        tell();
        answered(2);
        tell();
        assert_eq!((told(), about()), ([1, 0], Some(1)));
        answered(1);
        tell();
        assert_eq!((told(), about()), ([1, 0], None), "the end with the answer");
        asks(3);
        tell();
        assert_eq!((told(), about()), ([1, 0], None), "macOS still remembers the last one");
        sleep(30);
        asks(4);
        answered(4);
        tell();
        assert_eq!((told(), about()), ([2, 0], Some(3)), "the other one is still waiting");
        sleep(30);
        asks(5);
        tell();
        assert_eq!((told(), about()), ([3, 0], Some(5)), "the last question");
        answered(3);
        tell();
        assert_eq!(about(), Some(5));
        answered(5);
        tell();
        assert_eq!((told(), about(), WAITING.load(Relaxed)), ([3, 0], None, 0), "the end with the connection");
        sleep(30);
        asks(6);
        answered(6);
        tell();
        asks(7);
        tell();
        assert_eq!((told(), about()), ([4, 0], Some(7)), "the first one had its answer before we could tell");
        answered(7);
        tell();

        assert!(expected(), "the next question may be close");
        UNTIL.fetch_sub(STAY, Relaxed);
        assert!(!expected(), "nobody asks any more");
        sleep(30);
        SEEN.lock().unwrap().3 = true;
        asks(8);
        tell();
        assert_eq!((told(), about()), ([4, 0], None), "the Mac is busy, or saves energy");
        answered(8);
    }

    /// The owner of the Mac prefers the battery. Then a command that talks all day wakes nobody up 40 times a second,
    /// and no thread goes into the group.
    #[test]
    fn a_command_while_the_mac_saves_energy() {
        let _alone = alone();
        let saves = |saves: bool| SEEN.lock().unwrap().3 = saves;
        let calls = group::CALLS.load(Relaxed);
        saves(true);
        command();
        sleep(100);
        let pause = ROW.lock().unwrap().wakes - group::now();
        assert!(pause > SECOND / 2, "the timer looks here again only in {pause} ns");
        assert_eq!((told(), about(), expected(), group::CALLS.load(Relaxed)), ([0, 0], None, false, calls));
        asks(1);
        tell();
        assert_eq!((told(), about(), group::ours().is_some()), ([0, 0], None, false), "a port neither");
        answered(1);
        saves(false);
        command();
        sleep(1100);
        assert_eq!((about(), expected()), (Some(DOCKER), true), "it saves energy no more");
        saves(true);
        sleep(60);
        assert_eq!((about(), told()[1]), (None, 0), "and again, in the middle of an interval");
        saves(false);
    }

    /// The process stood still for an hour. The interval ends, and nobody pays for the hour.
    #[test]
    fn a_very_late_timer() {
        let _alone = alone();
        asks(1);
        tell();
        assert_eq!(about(), Some(1));
        UNTIL.store(0, Relaxed);
        let mut row = ROW.lock().unwrap();
        let now = group::now();
        row.last = now.saturating_sub(3600 * SECOND);
        row.waiting.clear();
        row.tell(now);
        row.debts.retain(|&debt| debt != NOBODY_NEAR);
        let most = row.debts.iter().map(|&(_, until)| until.saturating_sub(now)).max().unwrap();
        assert!(row.open.is_none() && most <= STAY * PRICE, "{most}");
        drop(row);
        assert_eq!(told(), [1, 0]);
    }

    /// After a silence the processors of the guest are not in the group, and come only if they are called.
    #[test]
    fn the_call() {
        let _alone = alone();
        let calls = || group::CALLS.load(Relaxed);
        let before = calls();
        asks(1);
        let mut row = ROW.lock().unwrap();
        row.tell(group::now());
        assert_eq!((row.call, calls()), (row.last + CALL, before), "a short answer does not need them");
        drop(row);
        asks(2);
        tell();
        sleep(20);
        assert_eq!(calls(), before + 1, "nobody has answered yet");
        sleep(10);
        asks(3);
        tell();
        sleep(20);
        assert_eq!((told(), calls()), ([2, 0], before + 1), "they are still here");
        sleep(10);
        UNTIL.fetch_sub(STAY, Relaxed);
        asks(4);
        tell();
        sleep(20);
        assert_eq!((told(), calls()), ([3, 0], before + 2));
        (1..5).for_each(answered);
        tell();
    }

    /// A page that waits for news: a question, no answer, and nothing else happens. The interval ends by itself.
    #[test]
    fn a_page_waits_for_news() {
        let _alone = alone();
        asks(1);
        sleep(10);
        asks(2);
        tell();
        sleep(90);
        assert_eq!((about(), WAITING.load(Relaxed)), (Some(2), 2), "the answers may still come");
        sleep(120);
        assert_eq!((told(), about(), WAITING.load(Relaxed), rests()), ([1, 0], None, 0, true));
        asks(1);
        tell();
        assert_eq!((told(), about()), ([2, 0], Some(1)), "new data");
        sleep(100);
        asks(1);
        tell();
        sleep(100);
        assert_eq!((told(), about()), ([3, 0], Some(1)), "more data, and one more wait");
        answered(1);
        tell();
        answered(2);
        sleep(200);
        assert_eq!((told(), about(), rests()), ([3, 0], None, true));
    }

    /// A saved file is a question that nobody answers. The page asks for the news next, and it comes first.
    #[test]
    fn a_saved_file() {
        let _alone = alone();
        ON.store(false, Relaxed);
        edited();
        assert!(ROW.lock().unwrap().waiting.is_empty(), "turned off");
        ON.store(true, Relaxed);

        let edited = || {
            super::edited();
            sleep(10);
        };
        let member = group::ours().is_some();
        super::edited();
        assert_eq!(group::ours().is_some(), member, "the timer speaks, not the caller");
        sleep(10);
        assert_eq!((told(), about()), ([1, 0], Some(EDIT)));
        assert_eq!(WAITING.load(Relaxed), 0, "no port waits for an answer");
        edited();
        assert_eq!((told(), about()), ([1, 0], Some(EDIT)), "an editor writes a file more than once");
        sleep(10);
        asks(1);
        tell();
        assert_eq!((told(), about()), ([2, 0], Some(1)), "the page asks for the news");
        let paid = || ROW.lock().unwrap().debts.iter().map(|&(port, _)| port).collect::<Vec<_>>();
        assert_eq!(paid(), [NEXT, EDIT], "the ports do not pay for the files");
        answered(1);
        tell();
        assert_eq!((told(), about()), ([2, 0], None), "and has it");
        sleep(200);
        assert_eq!((told(), rests()), ([2, 0], true));

        edited();
        sleep(90);
        assert_eq!((told(), about()), ([3, 0], Some(EDIT)), "the server still works");
        sleep(100);
        assert_eq!((told(), about(), rests()), ([3, 0], None, true), "it ends by itself");
        let mut row = ROW.lock().unwrap();
        let (now, much) = (group::now(), group::now() + 2 * CREDIT);
        row.debts = vec![(ALL, much)];
        assert!(row.affords(EDIT, now) && !row.affords(80, now), "nor the files for the ports");
        row.debts = vec![(EDIT, much), NOBODY_NEAR];
        assert!(row.affords(80, now));
        (row.near, row.vain) = (u64::MAX, 2);
        drop(row);
        edited();
        assert_eq!((told(), ROW.lock().unwrap().vain), ([3, 0], 2), "enough, and it is not the next question");
    }

    /// The guest works without a question: the processors count, and the timer speaks. Nobody pays for this but OWN.
    #[test]
    fn the_guest_works_on_its_own() {
        let _alone = alone();
        let begun = Cell::new(group::now());
        // So many processors work for so long out of every millisecond, and the tick of Linux comes each time.
        let work = |ms: u64, processors: u64, each: u64| {
            for _ in 0..ms {
                let now = begun.get();
                let each = each * MILLISECOND / 100;
                (0..processors).for_each(|_| works(each, now + each));
                begun.set(now + MILLISECOND);
                thread::sleep(Duration::from_nanos(begun.get().saturating_sub(group::now())));
            }
        };
        let member = group::ours().is_some();
        work(3, 1, 100);
        assert_eq!((told(), rests()), ([0, 0], true), "a server has looked whether there is something to do");
        begun.set(begun.get() + 100 * MILLISECOND);
        thread::sleep(Duration::from_millis(100));
        work(50, 1, 60);
        assert_eq!((told(), rests()), ([0, 0], true), "a processor that rests a lot");
        work(12, 2, 60);
        sleep(5);
        // On a busy Mac this lasts longer than one interval, and the next one has begun.
        assert!(matches!(told(), [1 | 2, 0]) && about() == Some(OWN), "two of them: {:?}", told());
        assert_eq!(group::ours().is_some(), member, "the timer speaks, not the processor");
        assert_eq!(WAITING.load(Relaxed), 0, "no port waits for an answer");
        begun.set(group::now());
        work(100, 1, 100);
        let many = told()[0];
        assert!((3..=6).contains(&many) && about() == Some(OWN), "an interval after another: {many}");
        asks(1);
        sleep(30);
        tell();
        assert_eq!(about(), Some(1), "a question comes first");
        answered(1);
        tell();
        sleep(200);
        assert_eq!((told()[1], about(), rests()), (0, None, true), "it ends by itself");
        let paid: Vec<_> = ROW.lock().unwrap().debts.iter().map(|&(port, _)| port).collect();
        assert!(paid.contains(&OWN) && paid.iter().all(|port| [NEXT, OWN, 80, ALL].contains(port)), "{paid:?}");

        // A thread has waited for the Mac for a second: this is not work.
        let (now, before) = (group::now(), told());
        BEGAN.store(now - SECOND, Relaxed);
        works(SECOND, now);
        sleep(5);
        assert_eq!(told(), before);
        // Whoever has been there for long counts only since the last look.
        works(SECOND, now + MILLISECOND);
        assert!(WORK.load(Relaxed) <= MILLISECOND);
    }

    /// Then the guest works as fast as macOS likes, and the processors do not even count.
    #[test]
    fn nobody_speaks_for_the_guest() {
        let _alone = alone();
        let speaks = || {
            ROW.lock().unwrap().last = 0; // macOS does not remember the last time
            BEGAN.store(group::now() - WINDOW, Relaxed);
            works(WINDOW, group::now());
            sleep(5);
            let speaks = about() == Some(OWN);
            let quiet = QUIET.load(Relaxed) > group::now() + SECOND / 2;
            assert!(speaks != quiet && speaks != rests(), "{speaks} {quiet}");
            ROW.lock().unwrap().waiting.clear();
            NEWS.store(true, Relaxed);
            tell();
            QUIET.store(0, Relaxed);
            speaks
        };
        assert!(speaks());
        SEEN.lock().unwrap().4 = false;
        assert!(!speaks(), "on battery");
        SEEN.lock().unwrap().4 = true;
        SEEN.lock().unwrap().3 = true;
        assert!(!speaks(), "the Mac is busy, or saves energy");
        SEEN.lock().unwrap().3 = false;
        let much = group::now() + 2 * CREDIT;
        ROW.lock().unwrap().debts = vec![(OWN, much), NOBODY_NEAR];
        assert!(!speaks(), "enough for now");
        assert!(ROW.lock().unwrap().affords(80, group::now()), "the ports do not notice");
        ROW.lock().unwrap().debts = vec![(ALL, much), NOBODY_NEAR];
        assert!(speaks(), "nor does the guest pay for them");
        QUIET.store(u64::MAX, Relaxed);
        BEGAN.store(group::now() - WINDOW, Relaxed);
        works(WINDOW, group::now());
        assert!(!ROW.lock().unwrap().has(OWN), "turned off");
        QUIET.store(0, Relaxed);
    }

    /// Another program answers where the power comes from, slowly, and the network waits meanwhile. So not every second.
    #[test]
    fn the_power_source_is_not_asked_all_the_time() {
        let _alone = alone();
        let look_again = || {
            SEEN.lock().unwrap().0 = 0; // a second later
            plugged()
        };
        let first = look_again();
        let asked = ASKED.load(Relaxed);
        assert!(asked > 0, "the first time");
        assert!((0..20).all(|_| look_again() == first));
        assert!(ASKED.load(Relaxed) <= asked + 1, "it changes once a minute at most");
        *SEEN.lock().unwrap() = (u64::MAX, [0; 4], false, false, true);
    }

    /// The thread of a processor says when it goes into the guest and when it rests.
    #[test]
    fn the_thread_of_a_processor() {
        let _alone = alone();
        let runs = |ms: u64| {
            let end = group::now() + ms * MILLISECOND;
            while group::now() < end {
                group::enters();
                (0..1000).for_each(|_| std::hint::spin_loop());
            }
            group::rests();
        };
        for _ in 0..20 {
            runs(1);
            sleep(3);
        }
        assert_eq!((told(), rests()), ([0, 0], true), "mostly it rests");
        runs(15);
        sleep(2);
        assert_eq!((told(), about()), ([1, 0], Some(OWN)));
        sleep(200);
        assert!(rests());
    }

    /// A program that asks all day long has the fast processors for a part of the time only, and its neighbour does not
    /// notice. A person never gets that far.
    #[test]
    fn a_program_asks_all_day() {
        let _alone = alone();
        let mut row = ROW.lock().unwrap();
        // An hour: for how many seconds these ports had the fast ones, how often they did not get them, and whether one
        // more port would.
        let mut hour = |ports: std::ops::Range<u64>, each: u64, pause: u64| {
            let port = |i: u64| ports.start + i % (ports.end - ports.start);
            row.debts.clear();
            let (start, mut spent, mut refused) = (group::now(), 0, 0);
            for i in 0..3600 * SECOND / pause {
                let now = start + i * pause;
                if row.affords(port(i), now) {
                    row.charge(port(i), each, now + each);
                    spent += each;
                } else {
                    refused += 1;
                }
            }
            let free = row.affords(ports.end, start + 3600 * SECOND);
            row.charge(1, 1, start + 3600 * SECOND + 2 * CREDIT_FOR_DOCKER);
            assert_eq!(row.debts.len(), 2, "all the others are forgotten");
            (spent / SECOND, refused, free)
        };
        assert_eq!(hour(1..2, LONG, 5 * SECOND), (108, 0, true), "a page every five seconds");
        let (spent, refused, free) = hour(1..2, 8 * MILLISECOND, 100 * MILLISECOND);
        assert!((129..=131).contains(&spent) && refused > 0 && free, "a thirtieth, and 10 s at once: {spent} s");
        let (spent, _, free) = hour(1..41, 8 * MILLISECOND, 10 * MILLISECOND);
        assert!((389..=391).contains(&spent) && !free, "forty such programs, a tenth, and 30 s at once: {spent} s");
        let (spent, _, free) = hour(DOCKER..1, BEAT, BEAT);
        assert!((659..=661).contains(&spent) && free, "a server in a terminal, a tenth, and 300 s at once: {spent} s");
        let (spent, _, free) = hour(NEXT..ALL, BEAT, BEAT);
        assert!((389..=391).contains(&spent) && free, "the next question is always near, 30 s at once: {spent} s");
        let (spent, _, free) = hour(EDIT..NEXT, LONG, SECOND);
        assert!((129..=131).contains(&spent) && free, "a program saves a file every second, as a port: {spent} s");
        let (spent, _, free) = hour(OWN..EDIT, BEAT, BEAT);
        assert!((1299..=1301).contains(&spent) && free, "the guest works all day, a third, 100 s at once: {spent} s");
        row.debts = vec![NOBODY_NEAR];
        drop(row);

        let begun = group::now();
        asks(1);
        tell();
        sleep(30);
        asks(2);
        tell();
        sleep(10);
        answered(1);
        answered(2);
        tell();
        let spent = (group::now() - begun) / MILLISECOND + 1;
        let debt = |port: u64| {
            let row = ROW.lock().unwrap();
            let until = row.debts.iter().find(|&&(other, _)| other == port).map_or(0, |&(_, until)| until);
            until.saturating_sub(group::now()) / MILLISECOND
        };
        let (one, all) = (debt(80), debt(ALL));
        assert!(
            (1000..=30 * spent).contains(&one) && (300..=10 * spent).contains(&all),
            "both intervals, {spent} ms, cost {one} and {all}"
        );

        sleep(20);
        asks(3);
        tell();
        assert_eq!((told(), about()), ([3, 0], Some(3)));
        ROW.lock().unwrap().debts = vec![(80, group::now() + 2 * CREDIT), NOBODY_NEAR];
        sleep(30);
        asks(3);
        tell();
        assert_eq!((told(), about()), ([3, 0], None), "enough, and the interval does not stay open");
        super::asks(4, 443);
        tell();
        assert_eq!((told(), about()), ([4, 0], Some(4)), "another port");
        answered(4);
        tell();
    }

    /// Nobody asks, but a command that somebody has started still runs. macOS hears about it again and again, a port
    /// comes first, and all this ends by itself.
    #[test]
    fn a_docker_command() {
        let _alone = alone();
        ON.store(false, Relaxed);
        command();
        assert!(ROW.lock().unwrap().waiting.is_empty(), "turned off");
        ON.store(true, Relaxed);

        let (calls, begun) = (group::CALLS.load(Relaxed), group::now());
        command();
        sleep(10);
        assert_eq!((about(), told()[1]), (Some(DOCKER), 0), "the timer speaks, not the caller");
        assert_eq!(WAITING.load(Relaxed), 0, "no port waits for an answer");
        assert_eq!(group::CALLS.load(Relaxed), calls + 1);
        sleep(500);
        assert!((10..=21).contains(&told()[0]), "a piece after another");
        assert!(BEGUN.load(Relaxed) > group::now() - 100 * MILLISECOND, "and each has its own beginning");
        ROW.lock().unwrap().last = group::now();
        asks(1);
        tell();
        assert_eq!(about(), Some(DOCKER), "macOS still remembers the last one");
        sleep(40);
        assert_eq!(about(), Some(1), "a port comes first");
        answered(1);
        tell();
        assert_eq!(about(), Some(DOCKER), "and the command still runs");
        command();
        sleep(600);
        assert!(UNTIL.load(Relaxed) > group::now() + STAY / 2 && expected(), "nobody leaves the group before the end");
        assert_eq!(group::CALLS.load(Relaxed), calls + 1, "all of them are still here");

        ROW.lock().unwrap().waiting[0].until = group::now() + 50 * MILLISECOND;
        command();
        assert!(ROW.lock().unwrap().waiting[0].until > group::now() + STAY / 2, "a new word");
        ROW.lock().unwrap().waiting[0].until = group::now() + 50 * MILLISECOND;
        asks(2);
        answered(2);
        sleep(300);
        assert_eq!((about(), rests(), WAITING.load(Relaxed)), (None, true, 0), "no word for a long time");

        let ms = (group::now() - begun) / MILLISECOND;
        let debts = std::mem::replace(&mut ROW.lock().unwrap().debts, vec![NOBODY_NEAR]);
        let debt = |port: u64| debts.iter().find(|&&(other, _)| other == port).map_or(0, |&(_, until)| until - begun);
        let (docker, ports) = (debt(DOCKER) / MILLISECOND, debt(ALL) / MILLISECOND);
        assert!((11000..=11 * ms).contains(&docker) && ports < 1000, "{ms} ms cost {docker}, the ports pay {ports}");

        asks(3);
        command();
        sleep(20);
        assert_eq!(about(), Some(3), "a port comes first, whoever was earlier");
        answered(3);
        tell();
        assert_eq!(about(), Some(DOCKER));

        ROW.lock().unwrap().debts = vec![(ALL, group::now() + 2 * CREDIT_FOR_DOCKER), NOBODY_NEAR];
        command();
        sleep(20);
        assert_eq!(about(), Some(DOCKER), "the ports have their own debt");
        let mut row = ROW.lock().unwrap();
        row.debts = vec![(DOCKER, group::now() + 2 * CREDIT_FOR_DOCKER), NOBODY_NEAR];
        row.last -= SECOND;
        drop(row);
        asks(1);
        tell();
        answered(1);
        tell();
        assert_eq!(about(), None, "enough");
        let mut words = 0..100;
        assert!(!words.any(|_| {
            command();
            runs()
        }));
        sleep(30);
        assert_eq!(about(), None, "and a new word changes nothing");
        asks(2);
        tell();
        assert_eq!((about(), told()[1]), (Some(2), 0), "a page does not pay for the command");
        answered(2);
        sleep(300);
        assert_eq!((about(), rests()), (None, true));
    }

    /// A port has answered, and the next question may be near. Until then there is an interval after another, for a
    /// while and for its own money.
    #[test]
    fn the_next_question_is_near() {
        let _alone = alone();
        let forgets = || ROW.lock().unwrap().debts.clear();
        forgets();
        asks(1);
        tell();
        assert_eq!((about(), near()), (Some(1), false));
        answered(2);
        assert!(!near(), "another connection");
        answered(1);
        tell();
        assert_eq!(
            (told(), about(), near(), WAITING.load(Relaxed)),
            ([1, 0], None, true, 0),
            "macOS remembers this one"
        );
        sleep(60);
        assert_eq!((about(), told()[1]), (Some(NEXT), 0), "and is told again before it forgets");
        assert!((2..=4).contains(&told()[0]) && BEGUN.load(Relaxed) > group::now() - 50 * MILLISECOND);
        for id in 3..23 {
            asks(id);
            tell();
            answered(id);
            tell();
            sleep(10);
        }
        assert!(near() && (5..=20).contains(&told()[0]), "a page asks for its scripts: {:?}", told());
        ROW.lock().unwrap().last -= BEAT;
        asks(23);
        tell();
        assert_eq!(about(), Some(23), "a question comes first");
        answered(23);
        tell();
        let before = told()[0];
        sleep(150);
        assert_eq!((about(), near()), (Some(NEXT), true));
        sleep(200);
        assert_eq!((about(), near(), rests(), told()[1]), (None, false, true, 0), "nobody has come");
        assert!((5..=11).contains(&(told()[0] - before)), "every BEAT: {}", told()[0] - before);
        let debts = ROW.lock().unwrap().debts.clone();
        let debt = |port: u64| {
            let until = debts.iter().find(|&&(other, _)| other == port).map_or(0, |&(_, until)| until);
            until.saturating_sub(group::now()) / MILLISECOND
        };
        assert!(
            (2000..8000).contains(&debt(NEXT)) && debt(ALL) < 500 && debt(80) < 1500,
            "each pays for itself: {} {} {}",
            debt(NEXT),
            debt(ALL),
            debt(80)
        );

        forgets();
        asks(1);
        tell();
        sleep(250);
        answered(1);
        tell();
        assert!(!near() && rests(), "this one has waited for news, and nobody has waited for it");
        ROW.lock().unwrap().debts = vec![(NEXT, group::now() + 2 * CREDIT)];
        asks(1);
        tell();
        assert_eq!(about(), Some(1), "a question does not pay for this");
        answered(1);
        tell();
        assert!(!near(), "enough");

        forgets();
        let question = |pause: u64| {
            asks(1);
            tell();
            answered(1);
            tell();
            let expected = near();
            sleep(pause);
            expected
        };
        let mut row = ROW.lock().unwrap();
        (row.last, row.vain) = (group::now(), 0);
        drop(row);
        asks(1);
        tell();
        sleep(5); // the timer has looked at it and sleeps
        assert_eq!(about(), None, "macOS still remembers the last one");
        answered(1);
        tell();
        sleep(60);
        assert_eq!(about(), Some(NEXT), "it does not matter whether the question had its own interval");
        sleep(300);
        ROW.lock().unwrap().vain = 0;
        assert_eq!(
            [400; 5].map(question),
            [true, true, true, false, false],
            "once in a while a program looks at a port"
        );
        assert_eq!([100, 400, 400, 400, 400].map(question), [false, true, true, true, false], "somebody opens a page");
        ROW.lock().unwrap().vain = 0;

        forgets();
        sleep(30);
        SEEN.lock().unwrap().3 = true;
        let before = told();
        asks(1);
        tell();
        answered(1);
        tell();
        sleep(200);
        assert_eq!((told(), near(), rests()), (before, false, true), "the owner prefers the battery");
        SEEN.lock().unwrap().3 = false;

        asks(1);
        tell();
        answered(1);
        tell();
        command();
        sleep(60);
        assert!(near() && runs() && about().is_some());
        asks(2);
        answered(2);
        ROW.lock().unwrap().waiting.retain(|question| question.id != DOCKER);
        sleep(60);
        assert_eq!(about(), Some(NEXT), "the command is over");
        sleep(300);
        assert_eq!((about(), rests()), (None, true));
    }

    /// The fast ones are a part of all, and each of them has been here since the start of the Mac.
    #[test]
    fn fast_processors() {
        let before = fast_ones();
        let start = group::now();
        while group::now() - start < 500 * MILLISECOND {}
        let after = fast_ones();
        let spent: [u32; 4] = std::array::from_fn(|i| after[i].wrapping_sub(before[i]));
        let count = |name: &std::ffi::CStr| {
            let (mut value, mut size) = (0 as c_int, size_of::<c_int>());
            unsafe { libc::sysctlbyname(name.as_ptr(), (&raw mut value).cast(), &mut size, null_mut(), 0) };
            value as u32
        };
        let fast = count(c"hw.perflevel0.logicalcpu");
        println!("{fast} fast of {}, spent {spent:?}", count(c"hw.logicalcpu"));
        let all: u32 = spent.iter().sum();
        assert!((fast * 40..=fast * 60).contains(&all), "half a second of {fast} processors: {all} ticks");
        assert!(spent[0] >= 30, "one of them was busy with this test: {spent:?}");
        let start = group::now();
        (0..100).for_each(|_| _ = fast_ones());
        println!("{} ns", (group::now() - start) / 100);
    }

    /// The same answer as in `pmset -g`, and it costs next to nothing.
    #[test]
    fn low_power_mode() {
        let _alone = alone();
        assert!(!unsafe { objc_getClass(c"NSProcessInfo".as_ptr()) }.is_null(), "no Foundation");
        let settings = std::process::Command::new("/usr/bin/pmset").arg("-g").output().unwrap().stdout;
        let settings = String::from_utf8_lossy(&settings).into_owned();
        let line = settings.lines().find(|line| line.contains("lowpowermode")).unwrap_or(" lowpowermode 0");
        assert_eq!(saving(), line.trim_end().ends_with('1'), "{line}");
        let start = group::now();
        (0..1000).for_each(|_| _ = saving());
        let each = (group::now() - start) / 1000;
        println!("{each} ns");
        assert!(each < 5000, "{each} ns");
    }
}
