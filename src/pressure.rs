//! When the Mac is short of memory, Linux gives back at once all the files it has cached. Without a shortage it does that
//! little by little (guest/initrd/rootfs/geckon-cache): a cache saves work, and nobody else needs its place.

use std::{env, fs, thread::sleep, time::Duration};

use crate::{clock::always, helper::control, home::Home, system::number, text::note};

/// How often we look, this costs microseconds. macOS also sends word of a shortage, but to one program after another,
/// the least important first and a quarter of a second apart: it could take a minute to come to us.
const PERIOD: Duration = Duration::from_secs(5);
/// If a shortage lasts, we ask again, each time after twice as long, but at least this often. What programs read all the
/// time is back in a moment, and to take it from them over and over would only slow them down.
const LONGEST: Duration = Duration::from_secs(300);
/// So many MB are worth a line in the log.
const NOTABLE: u64 = 100;

pub fn watch(home: &Home) {
    let mut turns = Turns::default();
    loop {
        sleep(PERIOD);
        if !turns.come(short(), always()) {
            continue;
        }
        // While Linux starts or shuts down, there is nobody to answer.
        let given = control(home, "short").ok().and_then(|answer| answer.trim().parse::<u64>().ok()).unwrap_or(0) >> 10;
        if given >= NOTABLE {
            note(&format!("the Mac is short of memory, Linux gave back {given} MB of cached files"));
        }
    }
}

/// What macOS thinks of its memory: 1 is enough, 2 is a warning, 4 is critical. With 24 GB the warning came at 42 % free
/// (see `memory_pressure`). The checks put a file in its place: a real shortage would hurt whoever works on this Mac.
fn short() -> bool {
    let level = match env::var_os("GECKON_PRESSURE") {
        Some(file) => fs::read_to_string(file).ok().and_then(|level| level.trim().parse().ok()),
        None => number(c"kern.memorystatus_vm_pressure_level"),
    };
    level.is_some_and(|level| level > 1)
}

/// When it is time to ask Linux.
#[derive(Default)]
struct Turns {
    /// How long to wait after the last time, zero without a shortage.
    pause: Duration,
    next: Duration,
}

impl Turns {
    fn come(&mut self, short: bool, now: Duration) -> bool {
        if !short {
            *self = Turns::default();
        }
        let come = short && now >= self.next;
        if come {
            self.pause = (self.pause * 2).clamp(PERIOD, LONGEST);
            self.next = now + self.pause;
        }
        come
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lasting_shortage_is_answered_less_and_less_often() {
        let mut turns = Turns::default();
        // A look every 5 seconds: enough memory, a shortage of 20 minutes, a moment of rest and a shortage again.
        let asked: Vec<u64> = (0..260)
            .map(|look| look * 5)
            .filter(|&now| turns.come((100..1290).contains(&now) || now >= 1295, Duration::from_secs(now)))
            .collect();
        assert_eq!(asked, [100, 105, 115, 135, 175, 255, 415, 715, 1015, 1295]);
    }

    #[test]
    fn macos_tells_its_level() {
        let level = number(c"kern.memorystatus_vm_pressure_level");
        assert!(matches!(level, Some(1 | 2 | 4)), "{level:?}");
    }
}
