//! The background process: holds the virtual machine and its network.

use std::{
    ffi::{CStr, CString},
    fs::{self, File, OpenOptions},
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::MetadataExt,
            net::UnixStream,
            process::{CommandExt, ExitStatusExt},
        },
    },
    path::Path,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    thread::{self, sleep},
    time::{Duration, Instant},
};

use crate::{
    Result, autostart, clock, docker,
    helper::control,
    home::{Home, guest, hold},
    https, lan,
    net::CONTROL_FD,
    ports, pressure,
    projects::{Projects, poweroff},
    text::note,
    update,
};

const DISK_SIZE: u64 = 64 << 30; // the file is sparse: only what is written takes space. src/disk.rs makes it larger
const SWAP_SIZE: u64 = 16 << 30;
/// Linux begins a log line with this when it tells why it could not start (see guest/initrd).
const GUEST_ERROR: &str = "geckon-error: ";

/// Starts a background process that survives closing the terminal.
pub fn spawn(home: &Home) -> Result<Child> {
    if let Some(launchctl) = autostart::launch(home) {
        return Ok(launchctl);
    }
    let log = OpenOptions::new().create(true).append(true).open(home.log())?;
    let mut command = Command::new(std::env::current_exe()?);
    command.arg("daemon").stdin(Stdio::null()).stdout(log.try_clone()?).stderr(log);
    // Otherwise an external disk from whose folder geckon was started could not be ejected.
    command.current_dir("/").env("GECKON_HOME", &home.0);
    // SAFETY: between fork and exec we call only setsid, which is allowed there: it takes no locks, allocates nothing.
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    Ok(command.spawn()?)
}

pub fn run(home: &Home) -> Result {
    hold_sigterm();
    // Every connection and every open file takes a descriptor, and the usual limit is 256.
    // The virtual machine inherits the new one.
    // SAFETY: rlimit is two numbers, zeros are fine for them. macOS can write only to the variables named in the call,
    // and they live longer than it.
    unsafe {
        let mut limit: libc::rlimit = std::mem::zeroed();
        libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit);
        limit.rlim_cur = limit.rlim_max.min(80_000);
        libc::setrlimit(libc::RLIMIT_NOFILE, &limit);
    }
    let leaving = home.clone();
    thread::spawn(move || {
        // The Mac is shutting down or the user is logging out: let the databases in containers finish.
        // A Linux that is still booting does not hear the command, so we repeat it.
        let mut signal = 0;
        // SAFETY: the set of signals lives until the end of the call, macOS writes the
        // number to `signal`. SIGTERM is blocked in all threads, see hold_sigterm.
        unsafe { libc::sigwait(&sigterm(), &mut signal) };
        update::leaving(&leaving);
        let poweroff = poweroff(&leaving);
        loop {
            let _ = control(&leaving, &poweroff);
            sleep(Duration::from_millis(200));
        }
    });
    let lock = update::lock(home)?;
    if !hold(&lock) {
        return Ok(()); // a second start is running, it will do the job
    }
    fs::write(home.0.join("pids"), std::process::id().to_string())?;
    // Every start begins the log anew. We keep the previous one: after a failure people restart first, then complain.
    // We do not rename it: our output already goes to this file.
    let _ = fs::copy(home.log(), home.0.join("geckon.old.log"));
    reserve(&File::create(home.log())?);
    guest()?;

    let disk = home.disk();
    if !disk.exists() {
        if disk.is_symlink() {
            let disk = disk.display();
            return Err(format!("{disk} points to a file that is not there. Is the external drive connected?").into());
        }
        // Prepare in a temporary file: an interrupted preparation does not become the working disk.
        let new = home.new_disk();
        File::create(&new)?.set_len(DISK_SIZE)?;
        run_vm(home, &lock, &new, "setup", UnixStream::pair()?.0)?;
        fs::rename(&new, &disk)?;
    }

    let projects = Arc::new(Projects::new(home.clone()));
    let ports = Arc::new(Mutex::new(String::new()));
    let _ = fs::remove_file(home.docker());
    let (report, place) = (ports.clone(), home.clone());
    let status = move || report.lock().map(|text| ports::status(&text, lan::address)).unwrap_or_default();
    docker::serve(home, projects.clone(), move || status() + &https::trouble(&place).unwrap_or_default())?;
    let (idle, watched, clock, scarce, fresh) = (projects.clone(), home.clone(), home.clone(), home.clone(), home.clone());
    thread::spawn(move || idle.watch_idle());
    thread::spawn(move || clock::watch(&clock));
    thread::spawn(move || pressure::watch(&scarce));
    thread::spawn(move || update::watch(&fresh));
    let (control_side, vm_side) = UnixStream::pair()?;
    thread::spawn(move || ports::watch(&watched, control_side, &projects, &ports));

    let result = run_vm(home, &lock, &disk, "boot", vm_side);
    let _ = fs::remove_file(home.docker());
    update::again(home, &lock)?;
    result
}

/// Takes room for the log in advance: if the Mac runs out of space, the log still gets to know why containers wait.
fn reserve(log: &File) {
    const ROOM: i64 = 256 << 10;
    // macOS keeps the room of an earlier run that wrote nothing, and would add more to it.
    if log.metadata().is_ok_and(|log| log.blocks() as i64 * 512 >= ROOM) {
        return;
    }
    let mut place = libc::fstore_t {
        fst_flags: libc::F_ALLOCATEALL | libc::F_ALLOCATEPERSIST,
        fst_posmode: libc::F_PEOFPOSMODE,
        fst_offset: 0,
        fst_length: ROOM,
        fst_bytesalloc: 0,
    };
    // SAFETY: the file is open while `log` lives, and this command reads and fills exactly one fstore_t.
    unsafe { libc::fcntl(log.as_raw_fd(), libc::F_PREALLOCATE, &mut place) };
}

fn sigterm() -> libc::sigset_t {
    // SAFETY: sigset_t is a number, zero is fine for it, and it is ours.
    unsafe {
        let mut set = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGTERM);
        set
    }
}

/// The process and its threads do not end on SIGTERM. Call before creating threads.
pub fn hold_sigterm() {
    // SAFETY: the set of signals lives until the end of the call, we do not need the old one, a null pointer says so.
    unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, &sigterm(), std::ptr::null_mut()) };
}

/// This file holds the memory of containers, it has no place in Time Machine copies. Sets the same mark as tmutil.
fn skip_in_backups(file: &Path) {
    const NAME: &CStr = c"com.apple.metadata:com_apple_backup_excludeItem";
    const VALUE: &[u8] = b"bplist00_\x10\x11com.apple.backupd\x08\0\0\0\0\0\0\x01\x01\0\0\0\0\0\0\0\x01\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\x1c";
    if let Ok(file) = CString::new(file.as_os_str().as_bytes()) {
        // SAFETY: the path and the name end with a zero, they are CStr. The length given is the value's real length.
        unsafe { libc::setxattr(file.as_ptr(), NAME.as_ptr(), VALUE.as_ptr().cast(), VALUE.len(), 0, 0) };
    }
}

fn launch(home: &Home, lock: &File, disk: &Path, mode: &str, network: &UnixStream) -> Result<Child> {
    for name in ["vm-docker.sock", "control.sock", "helper.sock"] {
        let _ = fs::remove_file(home.0.join(name)); // may be left after a crash
    }
    // A new empty file every time: memory moved out in the previous run does not take space on the Mac.
    let _ = fs::remove_file(home.swap());
    let swap = File::create(home.swap())?;
    swap.set_len(SWAP_SIZE)?;
    let _ = crate::disk::keep_gaps(&swap); // if this fails, the file takes more space, but the start goes on
    skip_in_backups(&home.swap());
    // libkrun ends the process together with the virtual machine, so the VM is a separate process.
    // It inherits the lock through stdin: if this process is killed, a second VM on the same disk
    // does not appear, and stop and status go on working.
    let mut command = Command::new(std::env::current_exe()?);
    command.arg("vm").arg(disk).arg(mode).stdin(lock.try_clone()?);
    let socket = network.as_raw_fd();
    // SAFETY: only dup2 and fcntl between fork and exec, both are allowed there. `socket` is open while `network` lives.
    unsafe {
        command.pre_exec(move || match libc::dup2(socket, CONTROL_FD) {
            CONTROL_FD => Ok(_ = libc::fcntl(CONTROL_FD, libc::F_SETFD, 0)),
            _ => Err(std::io::Error::last_os_error()),
        });
    }
    let mut vm = command.spawn()?;
    // Without its pid start and status would not see the VM left alone. Linux has not begun to boot, nothing is lost.
    fs::write(home.0.join("pids"), format!("{} {}", std::process::id(), vm.id())).inspect_err(|_| _ = vm.kill())?;
    Ok(vm)
}

/// Through `network` the background process passes container ports to the virtual machine (see src/ports.rs).
fn run_vm(home: &Home, lock: &File, disk: &Path, mode: &str, network: UnixStream) -> Result {
    crate::disk::fill_end(disk); // from here on any write to the disk means that Linux has come to life
    let written = || fs::metadata(disk).and_then(|disk| disk.modified()).ok();
    let before = written();
    let mut vm = launch(home, lock, disk, mode, &network)?;
    // Once in a while Linux hangs when it has barely begun to boot. Until a single byte is written to the disk there is
    // nothing to lose, and it can be started again. But only once: the Mac may simply be very busy.
    let begin = Instant::now();
    while mode == "boot" && written() == before && vm.try_wait()?.is_none() {
        sleep(Duration::from_millis(200));
        if begin.elapsed() > Duration::from_secs(30) {
            // This file shows where it hung.
            let (id, file) = (vm.id().to_string(), home.0.join("hang.txt"));
            let _ = Command::new("sample").args([&id, "1", "-file"]).arg(file).stdout(Stdio::null()).stderr(Stdio::null()).status();
            if written() != before {
                break; // it came back to life while we were sampling it
            }
            note("Linux hung at the very beginning, starting it again");
            vm.kill()?;
            vm.wait()?; // two virtual machines on one disk would ruin it
            vm = launch(home, lock, disk, mode, &network)?;
            break;
        }
    }
    drop(network);

    let status = vm.wait()?;
    let _ = fs::remove_file(home.swap()); // it has the memory of projects that slept, sometimes gigabytes
    let _ = fs::remove_file(home.vm_docker());
    let _ = fs::remove_file(home.control());
    let _ = fs::remove_file(home.helper());
    match (status.success(), status.signal()) {
        (true, _) => Ok(()),
        (_, Some(signal)) => {
            // It aborts itself only on a panic, and before that tells the log about it (see stop_on_panic in src/vm.rs).
            let why = home.last_message("geckon: ").filter(|_| signal == libc::SIGABRT).map_or(String::new(), |why| format!(": {why}"));
            Err(format!("the virtual machine was killed by signal {signal}{why}").into())
        }
        // With code 1 the virtual machine process exits on its own, and it has written the reason into the log.
        _ => Err(home
            .last_message(if status.code() == Some(1) { "geckon: " } else { GUEST_ERROR })
            .unwrap_or_else(|| format!("the virtual machine failed ({status})"))
            .into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_has_room_of_its_own() {
        let path = std::env::temp_dir().join(format!("geckon-log-{}", std::process::id()));
        // Every start begins the log anew.
        for _ in 0..3 {
            reserve(&File::create(&path).unwrap());
            let log = fs::metadata(&path).unwrap();
            assert_eq!((log.len(), log.blocks() * 512 / 1024), (0, 256));
        }
        fs::remove_file(&path).unwrap();
    }
}
