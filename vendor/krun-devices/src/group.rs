//! A scheduling group of its own for the threads of the virtual machine.
//!
//! macOS shares the processor between groups of threads first, and only then between the threads of a group.
//! The group comes from the app that started us, so a virtual machine started in a terminal shares one part of
//! the processor with every build that runs in that terminal. A workgroup of the audio library is the only
//! public way to a group of one's own. It says nothing about deadlines unless intervals are started in it.
//!
//! But macOS is slow to speed up for a group that has just rested: for the first 20 ms after a pause a request to
//! a shared folder takes two or three times longer than in the group of the terminal. So the threads are in the
//! group only while the Mac has almost no free processor, or while someone waits for an answer and we say so (due.rs).

use std::cell::{Cell, RefCell};
use std::ffi::{c_char, c_int, c_void};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::thread;

static GROUP: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static VCPUS: Mutex<Vec<u64>> = Mutex::new(Vec::new());

/// How often to look for free processors, in nanoseconds, and so how often the threads may move. macOS answers about
/// ten questions a second, to all the programs together, and then repeats the old answer.
const PERIOD: u64 = 1_000_000_000;
/// The group is needed if less than this percentage of all the processors is free,
const CROWDED: u32 = 10;
/// and not needed if more than this one is.
const SPACIOUS: u32 = 25;

/// os_workgroup_join_token_s from os/workgroup_base.h.
#[repr(C, align(8))]
struct Token([u8; 40]);

#[cfg_attr(test, link(name = "Hypervisor", kind = "framework"))]
unsafe extern "C" {
    fn os_workgroup_join(group: *mut c_void, token: *mut Token) -> c_int;
    fn os_workgroup_leave(group: *mut c_void, token: *mut Token);
    fn hv_vcpus_exit(vcpus: *const u64, count: u32) -> c_int;
    fn clock_gettime_nsec_np(clock: libc::clockid_t) -> u64;
}

/// What a thread got when it joined. A thread that ends in a workgroup takes the whole process down, so leave first.
struct Member(*mut c_void, Box<Token>);

impl Drop for Member {
    fn drop(&mut self) {
        unsafe { os_workgroup_leave(self.0, &mut *self.1) };
    }
}

thread_local! {
    static MEMBER: RefCell<Option<Option<Member>>> = const { RefCell::new(None) };
}

/// Loading the library takes a tenth of a second, so it happens aside. Without the group everything works as before.
pub fn create() {
    let _ = thread::Builder::new().name("group".into()).spawn(|| unsafe {
        let library = c"/System/Library/Frameworks/AudioToolbox.framework/AudioToolbox";
        let library = libc::dlopen(library.as_ptr(), libc::RTLD_LAZY);
        let function = if library.is_null() {
            library
        } else {
            libc::dlsym(library, c"AudioWorkIntervalCreate".as_ptr())
        };
        if function.is_null() {
            return;
        }
        type Create = unsafe extern "C" fn(*const c_char, u32, *mut c_void) -> *mut c_void;
        const OS_CLOCK_MACH_ABSOLUTE_TIME: u32 = 32;
        let create: Create = std::mem::transmute(function);
        GROUP.store(create(c"geckon".as_ptr(), OS_CLOCK_MACH_ABSOLUTE_TIME, null_mut()), Ordering::Release);
        call();
    });
}

/// A processor inside the guest would not look here until its next exit.
pub(crate) fn call() {
    #[cfg(test)]
    CALLS.fetch_add(1, Ordering::Relaxed);
    let vcpus = VCPUS.lock().unwrap();
    unsafe { hv_vcpus_exit(vcpus.as_ptr(), vcpus.len() as u32) };
}

#[cfg(test)]
pub(crate) static CALLS: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// Since when this thread's processor has been at work, 0 if it rests. For how long it has worked before that.
    static SINCE: Cell<u64> = const { Cell::new(0) };
    static SPENT: Cell<u64> = const { Cell::new(0) };
}

/// The threads share what they have worked, but not after every piece: they would wait for each other's caches.
const PIECE: u64 = 50_000;

/// The calling thread runs this processor, and it goes into the guest.
pub(crate) fn enters() {
    let now = now();
    join_at(now);
    if !works(now, now) && crate::again::enters() {
        SINCE.set(0); // it has not run there yet, so ask the next time too
    }
}

/// It has nothing to do there.
pub(crate) fn rests() {
    works(0, now());
}

/// Whether it was at work until now.
fn works(next: u64, now: u64) -> bool {
    let since = SINCE.replace(next);
    if since == 0 {
        return false;
    }
    let spent = SPENT.get() + now.saturating_sub(since);
    SPENT.set(if spent < PIECE { spent } else { 0 });
    if spent >= PIECE {
        crate::due::works(spent, now);
    }
    true
}

/// The calling thread runs this processor.
pub fn vcpu(id: u64) {
    exact_timers();
    VCPUS.lock().unwrap().push(id);
}

/// A timer in the guest is a timer of the thread that runs the processor. macOS may fire those of an ordinary thread
/// late by a quarter of the wait, 5 ms at most, so sleeping for 20 ms took 24. This level leaves an eighth and 1 ms
/// (kern.timer_coalesce_tier1_* and tier0_*).
///
/// Any such policy takes the quality of service class away from the thread, and only a class keeps the nice value of
/// the process out of its priority. zsh gives everything started with & a nice value of 5. On a busy Mac processors
/// with a priority of 26 instead of 31 hardly got to run, and the network was ten times slower. So first ask for as
/// much importance as the nice value takes away: the priority stays what it was. An error changes nothing.
pub fn exact_timers() {
    const LATENCY_QOS_TIER_0: libc::integer_t = 0xFF << 16 | 1; // mach/task_policy.h
    unsafe {
        let thread = libc::pthread_mach_thread_np(libc::pthread_self());
        let set = |policy: c_int, mut value: libc::integer_t| {
            libc::thread_policy_set(thread, policy as libc::thread_policy_flavor_t, &raw mut value, 1)
        };
        let nice = libc::getpriority(libc::PRIO_PROCESS, 0);
        if set(libc::THREAD_PRECEDENCE_POLICY, nice) == libc::KERN_SUCCESS {
            set(libc::THREAD_LATENCY_QOS_POLICY, LATENCY_QOS_TIER_0);
        }
    }
}

/// Nanoseconds since the start of the Mac, without the time when it slept.
pub(crate) fn now() -> u64 {
    unsafe { clock_gettime_nsec_np(libc::CLOCK_UPTIME_RAW) }
}

/// Whether the Mac has almost no free processor. No thread wakes up for this: one that runs anyway has a look.
fn crowded(now: u64) -> bool {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    static ANSWER: AtomicBool = AtomicBool::new(false);
    let next = NEXT.load(Ordering::Relaxed);
    if now >= next && NEXT.compare_exchange(next, now + PERIOD, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
        ANSWER.store(judge(ANSWER.load(Ordering::Relaxed), &spent()), Ordering::Relaxed);
    }
    ANSWER.load(Ordering::Relaxed)
}

/// What the processors have done since the last call, in ticks: user, system, idle, nice.
fn spent() -> [u32; 4] {
    #[allow(deprecated)] // the advice is to take another crate for the same function
    static HOST: LazyLock<libc::mach_port_t> = LazyLock::new(|| unsafe { libc::mach_host_self() });
    static SEEN: Mutex<[u32; 4]> = Mutex::new([0; 4]);
    let mut seen = SEEN.lock().unwrap();
    let (mut ticks, mut count) = (*seen, libc::HOST_CPU_LOAD_INFO_COUNT);
    unsafe { libc::host_statistics(*HOST, libc::HOST_CPU_LOAD_INFO, ticks.as_mut_ptr().cast(), &mut count) };
    let before = std::mem::replace(&mut *seen, ticks);
    std::array::from_fn(|i| ticks[i].wrapping_sub(before[i]))
}

/// No ticks at all mean an old answer, and between the two limits everything stays as it was.
pub(crate) fn judge(before: bool, spent: &[u32; 4]) -> bool {
    let all: u64 = spent.iter().map(|&ticks| u64::from(ticks)).sum();
    let free = u64::from(spent[libc::CPU_STATE_IDLE as usize]) * 100;
    if before { free <= all * u64::from(SPACIOUS) } else { free < all * u64::from(CROWDED) }
}

/// Keeps the calling thread in the group while it is needed. Cheap, call it in the thread's loop.
#[inline]
pub fn join() {
    join_at(now());
}

fn join_at(now: u64) {
    let group = GROUP.load(Ordering::Acquire);
    if group.is_null() {
        return;
    }
    let needed = crowded(now) || crate::due::expected(now);
    MEMBER.with_borrow_mut(|member| {
        if !needed {
            *member = None;
            return;
        }
        member.get_or_insert_with(|| {
            let mut token = Box::new(Token([0; 40]));
            (unsafe { os_workgroup_join(group, &mut *token) } == 0).then(|| Member(group, token))
        });
    });
}

/// The group, if the calling thread is in it. Only such a thread may speak for the group, for others it is a crash.
pub(crate) fn ours() -> Option<*mut c_void> {
    MEMBER.with_borrow(|member| member.as_ref()?.as_ref().map(|member| member.0))
}

#[cfg(test)]
pub(crate) fn handle() -> *mut c_void {
    GROUP.load(Ordering::Acquire)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// If macOS does not let this thread into the group, it must not speak for it: that would be a crash.
    #[test]
    fn an_outsider_keeps_silent() {
        MEMBER.with_borrow_mut(|member| *member = Some(None));
        assert!(ours().is_none());
        MEMBER.with_borrow_mut(|member| *member = None);
        assert!(ours().is_none());
    }

    #[test]
    fn the_group_is_only_for_a_crowded_mac() {
        let spent = |free: u32| [100 - free, 0, free, 0];
        assert!(judge(false, &spent(0)) && judge(false, &spent(9)));
        assert!(!judge(false, &spent(11)) && !judge(false, &spent(100)));
        assert!(judge(true, &spent(24)) && !judge(true, &spent(26)));
        // an old answer
        assert!(judge(true, &[0; 4]) && !judge(false, &[0; 4]));
        // the counters start anew after u32::MAX
        assert!(!judge(true, &[u32::MAX, 0, u32::MAX, 0]));
    }

    #[test]
    fn macos_tells_what_the_processors_do() {
        spent();
        // it may repeat the old answer for up to a second
        let moved = (0..20).any(|_| {
            thread::sleep(std::time::Duration::from_millis(200));
            spent().iter().any(|&ticks| ticks > 0)
        });
        assert!(moved);
    }
}
