//! The clock of Linux: we check it against the clock of the Mac.

use std::{
    io::{Read, Write},
    thread::sleep,
    time::{Duration, Instant, SystemTime},
};

use crate::{home::Home, http};

/// At the start Linux learns the time to within half a second, and while the Mac sleeps its clock stands still. We
/// compare the clocks right after the start, after waking up and every 10 minutes.
pub fn watch(home: &Home) {
    let (mut wall, mut awake, mut exact) = (SystemTime::now(), Instant::now(), false);
    loop {
        sleep(if exact { Duration::from_secs(5) } else { Duration::from_millis(100) });
        let slept = wall.elapsed().unwrap_or_default().abs_diff(awake.elapsed());
        if !exact || slept > Duration::from_millis(500) || awake.elapsed() > Duration::from_secs(600) {
            // While Linux is still booting there is nobody to answer: try again.
            exact = set(home, if exact { 0.1 } else { 0.01 }).is_some();
            (wall, awake) = (SystemTime::now(), Instant::now());
        }
    }
}

/// A difference of more than `small` seconds is removed at once, a smaller one smoothly, half a millisecond per second:
/// programs must not see time going back. Right after the start there are hardly any yet, so `small` is smaller then.
fn set(home: &Home, small: f64) -> Option<()> {
    // The faster the answer came, the more precisely the difference is known.
    let ahead = || (0..5).filter_map(|_| send(home, 0, "")).min_by(|a, b| a.1.total_cmp(&b.1)).map(|best| best.0);
    let (mut gap, mut limit) = (ahead()?, small);
    for _ in 0..4 {
        if gap.abs() <= limit {
            break;
        }
        // Linux takes whole seconds, so we send the command at the start of the next one.
        let next = (seconds() + 0.03) as u64 + 1;
        send(home, next, &next.to_string())?;
        gap = ahead()?;
        limit = 0.1; // a larger one remains only if the Mac is busy and the command came late: then we try once more
    }
    send(home, 0, &format!("{:+}", (gap * -1e6) as i64)).map(|_| ())
}

/// Sends a command to Linux's clock, not before the second `at`. Returns how many seconds it is ahead of the Mac and
/// how long the answer took.
fn send(home: &Home, at: u64, command: &str) -> Option<(f64, f64)> {
    let mut stream = http::connect(&home.control()).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    // By then geckon-ctl has started in Linux, so its start does not get into the difference.
    sleep(Duration::from_secs_f64((at as f64 - seconds()).max(0.02)));
    let sent = seconds();
    writeln!(stream, "clock {command}").ok()?;
    let mut answer = String::new();
    http::Socket(stream).read_to_string(&mut answer).ok()?;
    let took = seconds() - sent;
    let value = |name| answer.lines().find_map(|line| line.trim().strip_prefix(name)?.trim().parse::<f64>().ok());
    Some((value("time.tv_sec:")? + value("time.tv_usec:")? / 1e6 - sent - took / 2.0, took))
}

/// A clock that keeps going while the Mac sleeps. `Instant` stands still then.
pub fn always() -> Duration {
    read(libc::CLOCK_MONOTONIC)
}

/// What the macOS clock with this number shows, `man clock_gettime` describes them all.
pub fn read(clock: libc::clockid_t) -> Duration {
    let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: macOS writes into `time`.
    unsafe { libc::clock_gettime(clock, &mut time) };
    Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
}

/// The clock of the Mac.
fn seconds() -> f64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_secs_f64()
}
