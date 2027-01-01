//! The geckon folder: where the disk, sockets, settings and the log lie, and whether its virtual machine is running now.

use std::{
    fs::{self, File, OpenOptions, Permissions, TryLockError},
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    path::PathBuf,
    thread::sleep,
    time::Duration,
};

use crate::{Result, settings, system};

const MAX_SOCKET_PATH: usize = 103;
/// Everything geckon keeps in its folder. `geckon uninstall` cleans it by this list.
pub const FILES: [&str; 22] = [
    "disk.img", "disk.img.new", "swap.img", "docker.sock", "vm-docker.sock", "control.sock", "helper.sock", "geckon.log", "geckon.lock",
    "pids", "config", "docker-context", "ssh-agent.sock", "import.lock", "hang.txt", "daemon.json", "geckon.old.log", "https.key",
    "https.crt", "initrd", "probe", "bin",
];

/// The kernel and the initrd. An installed program has them in ../share/geckon, one inside geckon.app in its Resources, one
/// built in the project in guest/build, and they can lie right next to it. The project path is not built in: it has the name of
/// whoever built it.
pub fn guest() -> Result<PathBuf> {
    let program = fs::canonicalize(std::env::current_exe()?)?;
    let near = ["../share/geckon", "../Resources/linux", "../../guest/build", "."].map(|path| program.with_file_name(path));
    let found = near
        .iter()
        .find(|folder| folder.join("initrd").exists())
        .ok_or("the Linux files are missing next to the program (share/geckon). Please install geckon again")?;
    Ok(fs::canonicalize(found)?)
}

/// The folder with the disk, the sockets and the log: ~/.geckon or $GECKON_HOME.
#[derive(Clone)]
pub struct Home(pub PathBuf);

impl Home {
    pub fn open() -> Result<Self> {
        let home = Home(match std::env::var_os("GECKON_HOME") {
            Some(path) => std::path::absolute(path)?,
            None => std::env::home_dir().ok_or("no home folder")?.join(".geckon"),
        });
        if home.vm_docker().as_os_str().len() > MAX_SOCKET_PATH {
            let path = home.0.display();
            return Err(format!("the path is too long for a socket: {path}. Choose a shorter one: export GECKON_HOME=/path").into());
        }
        Ok(home)
    }

    pub fn create(&self) -> Result {
        // Access to the Docker socket is full access to the virtual machine.
        let ours = fs::create_dir_all(&self.0).and_then(|()| fs::set_permissions(&self.0, Permissions::from_mode(0o700)));
        let folder = self.0.display();
        Ok(ours.map_err(|error| format!("cannot use the folder {folder}: {error}"))?)
    }

    pub fn setting(&self, name: &str) -> Option<String> {
        settings::read(&self.0, name)
    }

    /// After how many seconds without requests to fall asleep. 0: only by hand.
    pub fn sleep_after(&self) -> u64 {
        self.setting("sleep_after").and_then(|v| v.parse().ok()).unwrap_or(900)
    }

    pub fn disk(&self) -> PathBuf {
        self.0.join("disk.img")
    }
    pub fn docker(&self) -> PathBuf {
        self.0.join("docker.sock")
    }
    /// The direct way into dockerd, which does not count as use of a project.
    pub fn vm_docker(&self) -> PathBuf {
        self.0.join("vm-docker.sock")
    }
    /// Commands for the geckon-ctl script inside Linux.
    pub fn control(&self) -> PathBuf {
        self.0.join("control.sock")
    }
    /// The helper inside Linux (see src/helper.rs).
    pub fn helper(&self) -> PathBuf {
        self.0.join("helper.sock")
    }
    /// A link to the socket of the SSH agent: the socket itself has a new path every time.
    pub fn ssh_agent(&self) -> PathBuf {
        self.0.join("ssh-agent.sock")
    }
    /// Containers get the agent of the terminal where geckon start was run last.
    pub fn link_ssh_agent(&self) {
        if let Some(agent) = std::env::var_os("SSH_AUTH_SOCK").filter(|agent| !agent.is_empty()) {
            let _ = fs::remove_file(self.ssh_agent());
            let _ = symlink(agent, self.ssh_agent());
        }
    }
    /// The key of the certificate authority for *.localhost. If it is there, https is on (see src/https.rs).
    pub fn https_key(&self) -> PathBuf {
        self.0.join("https.key")
    }
    pub fn https_certificate(&self) -> PathBuf {
        self.0.join("https.crt")
    }
    /// What Linux starts from, together with the certificates of the company (see src/roots.rs).
    pub fn initrd(&self) -> PathBuf {
        self.0.join("initrd")
    }
    /// The docker command and its plugins, if geckon has brought them (see src/client.rs).
    pub fn bin(&self) -> PathBuf {
        self.0.join("bin")
    }
    /// A place for the memory of sleeping projects.
    pub fn swap(&self) -> PathBuf {
        self.0.join("swap.img")
    }
    pub fn log(&self) -> PathBuf {
        self.0.join("geckon.log")
    }
    /// The last log line with this prefix: "geckon: " is written by the background process, GUEST_ERROR by Linux.
    pub fn last_message(&self, mark: &str) -> Option<String> {
        let log = fs::read(self.log()).ok()?;
        let log = String::from_utf8_lossy(&log);
        log.lines().filter_map(|line| line.trim().strip_prefix(mark)).next_back().map(str::to_string)
    }
    /// Why Linux cannot write to its disk. After an error of the drive Docker does not start, no matter how long you wait.
    pub fn refused(&self) -> Option<String> {
        let log = fs::read(self.log()).unwrap_or_default();
        let log = String::from_utf8_lossy(&log);
        let failed = ["geckon: cannot flush the disk", "Detected aborted journal"].iter().any(|mark| log.contains(mark));
        let broken = "this Mac could not write to its drive, and the disk of Linux is read-only since then. \
            Run geckon stop and geckon start. If it happens again, check the drive with Disk Utility";
        failed.then(|| broken.to_string()).or_else(|| system::full(self))
    }
    /// Does the disk of Linux wait for space on this Mac? See watch() in vendor/krun-devices/src/virtio/block/direct.rs.
    pub fn waits(&self) -> bool {
        let log = fs::read(self.log()).unwrap_or_default();
        let log = String::from_utf8_lossy(&log);
        log.rfind("geckon: this Mac is full") > log.rfind("geckon: there is space again")
    }
    /// What happened to the Linux disk and what to do. The line with the geckon-disk: mark is written by initrd.
    pub fn disk_trouble(&self) -> Option<String> {
        self.refused().or_else(|| self.last_message("geckon-disk: "))
    }
    /// Have dockerd and containerd crashed since the start, and are they back? The line is written by geckon-engine.
    pub fn engine_trouble(&self) -> Option<String> {
        self.last_message("geckon-engine: ")
    }
    /// The disk that the first start is preparing.
    pub fn new_disk(&self) -> PathBuf {
        self.0.join("disk.img.new")
    }
    /// How much space it takes already.
    pub fn prepared(&self) -> u64 {
        fs::metadata(self.new_disk()).map_or(0, |disk| disk.blocks())
    }

    pub fn lock(&self) -> std::io::Result<File> {
        OpenOptions::new().create(true).append(true).open(self.0.join("geckon.lock"))
    }

    /// The background process and the virtual machine hold this lock. Unlike a file with a pid, it never goes stale.
    pub fn running(&self) -> bool {
        self.lock().is_ok_and(|lock| lock.try_lock_shared().is_err())
    }

    /// The background process and the virtual machine.
    pub fn pids(&self) -> Vec<i32> {
        let text = fs::read_to_string(self.0.join("pids")).unwrap_or_default();
        text.split_whitespace().filter_map(|pid| pid.parse().ok()).collect()
    }

    /// Is the background process alive? Without it the VM still works, but the ports and the Docker socket are closed.
    pub fn attended(&self) -> bool {
        self.pids().first().is_some_and(|&daemon| alive(daemon))
    }

    /// Is the virtual machine left alone? A missing background process is not enough: at the start it writes its number
    /// a little after it takes the lock, and seconds later if the disk is busy. The old machine is gone by then.
    pub fn orphaned(&self) -> bool {
        matches!(self.pids()[..], [daemon, vm] if !alive(daemon) && alive(vm))
    }

    pub fn kill_vm(&self) {
        if let Some(&vm) = self.pids().last() {
            // SAFETY: only sends a signal, does not touch memory.
            unsafe { libc::kill(vm, libc::SIGKILL) };
        }
    }
}

fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only asks if there is such a process.
    unsafe { libc::kill(pid, 0) == 0 }
}

/// The check in running() can take the lock for a moment, so we try several times.
/// Network disks may have no locks, then we do without them.
pub fn hold(file: &File) -> bool {
    (0..20).any(|_| {
        !matches!(file.try_lock(), Err(TryLockError::WouldBlock)) || {
            sleep(Duration::from_millis(25));
            false
        }
    })
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    #[test]
    fn trouble_with_the_disk_is_noticed() {
        let home = Home(std::env::temp_dir().join(format!("geckon-disk-{}", std::process::id())));
        home.create().unwrap();
        let trouble = |line: &str| {
            fs::write(home.log(), format!("geckon: docker is ready in 1.20 s\n{line}\ngeckon: one more line\n")).unwrap();
            home.disk_trouble()
        };
        assert_eq!(trouble("[    0.61] EXT4-fs (vda): warning: mounting fs with errors, running e2fsck is recommended"), None);
        assert_eq!(trouble("geckon-disk: the disk has errors").as_deref(), Some("the disk has errors"));
        for line in [
            "geckon: cannot flush the disk, every fsync fails until the next start: Input/output error (os error 5)",
            "[   26.15] EXT4-fs error (device vda): ext4_journal_check_start:94: comm dockerd: Detected aborted journal",
        ] {
            assert!(trouble(line).is_some_and(|text| text.contains("geckon stop")), "{line}");
        }
        // A full Mac is no such trouble: nothing has to be restarted, and when it is over only two lines in the log are left.
        let (full, over) = ("geckon: this Mac is full, whatever Linux writes to its disk waits", "geckon: there is space again");
        assert!(trouble(full).is_some_and(|text| text.contains("run out of disk space") && !text.contains("geckon stop")));
        assert_eq!(trouble(&format!("{full}\n{over}")), None);
        assert!(trouble(&format!("{full}\n{over}\n{full}")).is_some());
        assert_eq!(home.engine_trouble(), None);
        fs::write(
            home.log(),
            "geckon-engine: dockerd crashed, restarting\npanic: x\ngeckon-engine: dockerd crashed, Docker is back\nmore\n",
        )
        .unwrap();
        assert_eq!(home.engine_trouble().as_deref(), Some("dockerd crashed, Docker is back"));
        fs::remove_dir_all(&home.0).unwrap();
    }

    #[test]
    fn a_start_is_not_a_virtual_machine_left_alone() {
        let home = Home(std::env::temp_dir().join(format!("geckon-alone-{}", std::process::id())));
        home.create().unwrap();
        let mut child = Command::new("/usr/bin/true").spawn().unwrap();
        child.wait().unwrap();
        let (gone, here) = (child.id(), std::process::id());
        let orphaned = |pids: String| {
            fs::write(home.0.join("pids"), pids).unwrap();
            home.orphaned()
        };
        assert!(orphaned(format!("{gone} {here}")));
        assert!(!orphaned(format!("{here} {here}")));
        // The numbers of the last start, the number of a background process alone, and a file that is being written.
        assert!(!orphaned(format!("{gone} {gone}")));
        assert!(!orphaned(gone.to_string()));
        assert!(!orphaned(String::new()));
        fs::remove_dir_all(&home.0).unwrap();
    }

    #[test]
    fn config_from_the_readme_works() {
        let home = Home(std::env::temp_dir().join(format!("geckon-config-{}", std::process::id())));
        home.create().unwrap();
        fs::write(home.0.join("config"), "memory_mb=2048      # upper limit of memory\n# cpus=4\n").unwrap();
        assert_eq!(home.setting("memory_mb").as_deref(), Some("2048"));
        assert_eq!(home.setting("cpus"), None);
        fs::remove_dir_all(&home.0).unwrap();
    }
}
