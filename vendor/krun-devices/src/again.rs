//! geckon: an instruction of the guest that has to run again.
//!
//! The guest has touched its memory, and macOS had no page there. Either the balloon is just giving that piece back and
//! puts a new one in its place (balloon/macos.rs), or the memory is a file, and the drive with it has failed. The
//! hypervisor reports both the same way as an access to a device, and krun-hvf finishes the instruction like one: it
//! writes an answer into a register, for a pair of registers into a wrong one, and goes on behind the instruction. The
//! guest would work on with that and write it down somewhere.
//!
//! But the processor itself does nothing by halves, so the instruction can run again as after any page fault. For that all
//! the registers are kept, and come back when krun-hvf has written its answer and the guest has not run yet:
//!
//!   missing()  keeps the registers and cancels the next entry into the guest
//!   enters()   krun-hvf writes its answer after this, enters, and is back at once
//!   enters()   the registers come back, now the guest runs
//!
//! Devices notice nothing of this: missing() is only for addresses without a device, enters() only for a processor that
//! has rested, see group.rs.

use std::cell::RefCell;
use std::io::{self, Write};
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use arch::aarch64::layout::DRAM_MEM_START_KERNEL;

use processor::{cancel, get, set};

/// The balloon needs microseconds, so the first time try again at once, and then after this pause.
const PAUSE: Duration = Duration::from_millis(1);
/// Nobody will bring this page any more,
const LONG: Duration = Duration::from_secs(1);
/// if it was asked for that often. The time alone also passes while macOS doesn't let us run.
const TRIES: u32 = 100;
/// A drive may take seconds for every error, then these are enough.
const TOO_LONG: Duration = Duration::from_secs(30);
const FEW: u32 = 3;
/// That's also why there is so much time between two tries, and the guest runs other programs meanwhile. If it takes
/// even longer, the instruction has succeeded, and this is another hole.
const NEAR: Duration = Duration::from_secs(10);

/// X0 to X30 and the program counter, in the order of hv_reg_t.
type Registers = [u64; 32];
const PC: usize = 31;

struct Again {
    vcpu: u64,
    addr: u64,
    registers: Registers,
    /// How often it has entered the guest since: the second time with the registers from here.
    entries: u32,
}

thread_local! {
    static AGAIN: RefCell<Option<Again>> = const { RefCell::new(None) };
}

/// An instruction that waits for its page.
struct Hole {
    addr: u64,
    pc: u64,
    /// When it was here for the first and for the last time, and how often after that.
    since: Instant,
    last: Instant,
    tries: u32,
}

/// Of all processors: each may have several programs that wait, and a program may go on on another processor.
static HOLES: Mutex<Vec<Hole>> = Mutex::new(Vec::new());

/// The calling thread runs this processor, and there is no device at this address.
#[cold]
pub(crate) fn missing(vcpu: u64, addr: u64) {
    // All devices have lower addresses than the memory and the windows after it.
    if addr < DRAM_MEM_START_KERNEL {
        return;
    }
    let registers: Registers = std::array::from_fn(|number| get(vcpu, number));
    if tries(addr, registers[PC]) > 0 {
        thread::sleep(PAUSE);
    }
    AGAIN.set(Some(Again { vcpu, addr, registers, entries: 0 }));
    crate::group::rests();
    cancel(vcpu);
}

/// How often this instruction has already been here for the same page. Stops Linux if there is no hope.
fn tries(addr: u64, pc: u64) -> u32 {
    let mut holes = HOLES.lock().unwrap_or_else(PoisonError::into_inner);
    let now = Instant::now();
    holes.retain(|hole| now - hole.last < NEAR);
    let Some(hole) = holes.iter_mut().find(|hole| (hole.addr, hole.pc) == (addr, pc)) else {
        holes.push(Hole { addr, pc, since: now, last: now, tries: 0 });
        return 0;
    };
    hole.tries += 1;
    hole.last = now;
    let waited = now - hole.since;
    if hole.tries >= TRIES && waited >= LONG || hole.tries >= FEW && waited >= TOO_LONG {
        stop(addr);
    }
    hole.tries
}

/// The calling thread's processor goes into the guest after a rest. Whether to ask the next time too.
pub(crate) fn enters() -> bool {
    AGAIN.with_borrow_mut(|again| {
        let Some(Again { vcpu, addr, registers, entries, .. }) = again else {
            return false;
        };
        *entries = entries.saturating_add(1);
        match entries {
            1 => return true,
            2 => {}
            _ => return false, // it has run
        }
        if get(*vcpu, PC) != registers[PC] + 4 {
            stop(*addr); // the guest has run with the answer, this must not be
        }
        registers.iter().enumerate().for_each(|(number, &value)| set(*vcpu, number, value));
        true
    })
}

fn stop(addr: u64) -> ! {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock(); // several processors may wait for the same page, and the journal needs one line
    // The journal may lie on the same drive. eprintln!() panics when it can't write, and the others would run on.
    let text = "geckon: macOS cannot read a page of a file that Linux has in its memory";
    let _ = writeln!(io::stderr(), "{text} ({addr:#x}), so Linux is stopped");
    unsafe { libc::_exit(1) } // the other processors still run, and none of them may write anything more
}

#[cfg(not(test))]
mod processor {
    use hvf::bindings::{HV_SUCCESS, hv_vcpu_get_reg, hv_vcpu_set_reg};

    pub fn get(vcpu: u64, number: usize) -> u64 {
        let mut value = 0;
        assert_eq!(unsafe { hv_vcpu_get_reg(vcpu, number as u32, &mut value) }, HV_SUCCESS);
        value
    }

    pub fn set(vcpu: u64, number: usize, value: u64) {
        assert_eq!(unsafe { hv_vcpu_set_reg(vcpu, number as u32, value) }, HV_SUCCESS);
    }

    /// The next entry into the guest returns at once, and the guest does not run.
    pub fn cancel(vcpu: u64) {
        hvf::vcpu_request_exit(vcpu).unwrap();
    }
}

#[cfg(test)]
mod processor {
    use std::cell::Cell;

    thread_local! {
        pub static REGISTERS: Cell<super::Registers> = const { Cell::new([0; 32]) };
        pub static CANCELLED: Cell<bool> = const { Cell::new(false) };
    }

    pub fn get(_: u64, number: usize) -> u64 {
        REGISTERS.get()[number]
    }

    pub fn set(_: u64, number: usize, value: u64) {
        let mut all = REGISTERS.get();
        all[number] = value;
        REGISTERS.set(all);
    }

    pub fn cancel(_: u64) {
        CANCELLED.set(true);
    }
}

#[cfg(test)]
mod tests {
    use super::processor::{CANCELLED, REGISTERS};
    use super::*;
    use crate::Bus;

    const HOLE: u64 = DRAM_MEM_START_KERNEL + (5 << 21);

    /// What krun-hvf does before it enters the guest, and whether the guest runs then. The answer goes to the register
    /// that the hypervisor names, which is X0 for a pair, whatever its registers are.
    fn run(answer: Option<u64>) -> bool {
        crate::group::enters();
        if let Some(value) = answer {
            for number in [0, 7] {
                set(0, number, value);
            }
            set(0, PC, get(0, PC) + 4);
        }
        !CANCELLED.replace(false)
    }

    #[test]
    fn an_instruction_without_a_page_runs_again() {
        let registers: Registers = std::array::from_fn(|number| !(number as u64) << 20);
        REGISTERS.set(registers);
        let bus = Bus::new();
        for write in [false, true, false] {
            if write { bus.write(0, HOLE, &[1; 8]) } else { bus.read(0, HOLE, &mut [0; 8]) };
            assert!(!run(Some(3)), "the guest must not see the answer");
            assert!(run(None));
            assert!(REGISTERS.get() == registers, "it must find everything as before");
        }
        // It has succeeded, and the next instruction leaves the registers as it wants them.
        set(0, 7, 5);
        assert!(run(None) && run(None) && get(0, 7) == 5);
    }

    #[test]
    fn a_device_that_is_not_there_gets_no_second_try() {
        assert!(!Bus::new().read(0, DRAM_MEM_START_KERNEL - 1, &mut [0; 4]));
        assert!(run(Some(3)) && get(0, 7) == 3 && AGAIN.with_borrow(Option::is_none));
    }

    /// Tries count together only for one hole, or a guest that lives long enough would be stopped.
    #[test]
    fn a_new_hole_is_a_new_beginning() {
        let hole = HOLE + (1 << 21);
        let change = |addr, change: &dyn Fn(&mut Hole)| {
            let mut holes = HOLES.lock().unwrap();
            let hole = holes.iter_mut().find(|hole| hole.addr == addr).unwrap();
            change(hole);
            hole.tries
        };
        let fail = |addr| {
            missing(0, addr);
            assert!(!run(Some(0)) && run(None));
            change(addr, &|_| {})
        };
        assert_eq!([fail(hole), fail(hole), fail(hole)], [0, 1, 2]);
        assert_eq!([fail(hole + 8), fail(hole)], [0, 3], "another program waits too");
        assert!(run(None) && run(None)); // a processor with much to do serves its interrupts between two tries
        assert_eq!(fail(hole), 4);
        change(hole, &|hole| hole.last -= NEAR);
        assert_eq!(fail(hole), 0);
    }

    /// Linux has to be stopped, and stop() ends the process. So these run in one of their own, which says how it ended.
    fn ends(name: &str, stderr: impl Into<std::process::Stdio>) -> Option<i32> {
        let mut test = std::process::Command::new(std::env::current_exe().unwrap());
        test.args(["--exact", "again::tests::gives_up", "--nocapture"]).env("GECKON_TEST_HOLE", name);
        test.stdout(std::process::Stdio::null()).stderr(stderr).status().unwrap().code()
    }

    #[test]
    fn gives_up() {
        let fail = |addr| {
            missing(0, addr);
            assert!(!run(Some(0)) && run(None));
        };
        let start = Instant::now();
        let Some(name) = std::env::var_os("GECKON_TEST_HOLE") else {
            // The page is gone, and macOS says so at once. The drive takes its time for every error. Two programs on one
            // processor wait for different pages. The journal is on that drive too. The guest has seen the answer.
            let quiet = std::process::Stdio::null;
            let (reader, writer) = std::io::pipe().unwrap();
            drop(reader);
            let same = ["quick", "slow", "two"].map(|name| ends(name, quiet()));
            assert_eq!((same, ends("quick", writer), ends("ran", quiet())), ([Some(1); 3], Some(1), Some(1)));
            return;
        };
        if name == "ran" {
            missing(0, HOLE);
            run(Some(0));
            set(0, PC, get(0, PC) + 4);
            run(None);
            return;
        }
        while start.elapsed() < 30 * LONG {
            fail(HOLE);
            match name.to_str() {
                Some("slow") => thread::sleep(Duration::from_millis(30)),
                Some("two") => fail(HOLE + 8),
                _ => {}
            }
        }
    }
}
