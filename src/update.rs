//! A new Docker inside Linux. guest/initrd/rootfs/geckon-update does the work, and it is started here: by
//! a new version of geckon itself, soon after its start, or by the user with the command `geckon update`.

use std::{
    env,
    fs::File,
    io::{BufRead, BufReader, Error, Write, stdin},
    os::{fd::AsFd, unix::process::CommandExt},
    process::Command,
    thread::sleep,
    time::Duration,
};

use crate::{Result, helper::control, home::Home, http, system::free_space};

const VERSION: &str = env!("CARGO_PKG_VERSION");
/// This much must be free on the Mac to put the new programs next to the old ones and still leave room for containers.
const SPACE: u64 = 2 << 30;
/// With this variable the background process has started over, and the lock is its stdin.
const AGAIN: &str = "GECKON_AGAIN";
/// The line of the log that says geckon was asked to turn off begins with this.
const LEAVING: &str = "geckon-leaving: ";

/// Asks Linux to download a new Docker and waits. `agreed`: the Docker number that the user agrees to, with no way back.
pub fn run(home: &Home, agreed: &str) -> Result {
    if !crate::docker_ready(home) {
        return Err("it is not running, start it: geckon start".into());
    }
    if !room(home) {
        let need = SPACE >> 30;
        return Err(format!("not enough disk space on this Mac: {need} GB is needed").into());
    }
    let mut stream = http::connect(&home.control())?;
    writeln!(stream, "update {VERSION} {agreed}")?;
    for line in BufReader::new(http::Socket(stream)).lines() {
        let line = line?;
        match line.trim().strip_prefix("! ") {
            Some(error) => return Err(error.into()),
            None => println!("{}", line.trim()),
        }
    }
    Ok(())
}

/// Each version of geckon checks once on its own if there is a new Docker and downloads it, and the next start switches to
/// it. Not in the first minute: projects start then. No internet or no space: tries again in an hour and in six more.
pub fn watch(home: &Home) {
    for pause in [60, 3600, 6 * 3600] {
        sleep(Duration::from_secs(pause));
        if room(home) && home.setting("update").as_deref() != Some("off") {
            let _ = control(home, &format!("update {VERSION}")); // Linux itself remembers what is done already
        }
    }
}

fn room(home: &Home) -> bool {
    free_space(&home.disk()).is_none_or(|free| free >= SPACE)
}

/// What came of the new Docker. geckon-update writes a line with this mark.
pub fn news(home: &Home) -> Option<String> {
    home.last_message("geckon-update: ")
}

/// Versions of the Docker programs for `geckon status`.
pub fn versions(home: &Home) -> Option<String> {
    let answer = http::json(&home.docker(), "/version").ok()?;
    let parts = answer["Components"].as_array()?.iter().filter_map(|part| {
        let name = Some(part["Name"].as_str()?).filter(|name| *name != "docker-init")?;
        let version = part["Version"].as_str()?.trim_start_matches('v');
        Some(format!("{} {version}", if name == "Engine" { "Docker" } else { name }))
    });
    Some(parts.collect::<Vec<_>>().join(", "))
}

/// The lock for the background process: its own if it has started over.
pub fn lock(home: &Home) -> std::io::Result<File> {
    if env::var_os(AGAIN).is_some() { stdin().as_fd().try_clone_to_owned().map(File::from) } else { home.lock() }
}

/// The new Docker did not work, and Linux has shut down so that the next start brings the old one back (see fail in
/// geckon-update). We start it at once: this same process begins anew and keeps the lock. But not twice in a row, and
/// not at all if the user or the Mac itself asked to turn off: then the next geckon start brings the old Docker back.
pub fn again(home: &Home, lock: &File) -> std::io::Result<()> {
    let said = |mark| home.last_message(mark).is_some();
    if !said("geckon-again: ") || said(LEAVING) || env::var_os(AGAIN).is_some() {
        return Ok(());
    }
    Err::<(), Error>(Command::new(env::current_exe()?).arg("daemon").env(AGAIN, "1").stdin(lock.try_clone()?).exec())
}

/// geckon is asked to turn off. We write this to the log: every start has its own log, and `again` reads it.
pub fn leaving(home: &Home) {
    let log = File::options().append(true).open(home.log());
    let _ = log.and_then(|mut log| writeln!(log, "{LEAVING}asked to turn off"));
}
