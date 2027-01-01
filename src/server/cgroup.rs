//! The group of a container in Linux (cgroup v2): its programs, its memory and whether it is frozen.

use std::{
    ffi::CString,
    fmt::Display,
    fs, io,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    ptr::null_mut,
    sync::Mutex,
};

use crate::threads::lock;

const ROOT: &str = "/sys/fs/cgroup";
/// How deep to look for a group of an unusual place.
const DEPTH: u32 = 6;
/// Folders with groups of containers. Usually it is system.slice with the systemd driver and docker with cgroupfs. The option
/// --cgroup-parent gives another one: it is searched for once, when its first container comes.
static PLACES: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

#[derive(Clone)]
pub struct Group(PathBuf);

impl Group {
    /// None: the container does not run.
    pub fn find(id: &str) -> Option<Self> {
        if id.is_empty() {
            return None;
        }
        let mut places = lock(&PLACES);
        if places.is_empty() {
            places.extend(["system.slice", "docker"].map(|name| Path::new(ROOT).join(name)));
        }
        if let Some(group) = places.iter().find_map(|place| within(place, id)) {
            return Some(Group(group));
        }
        let group = search(Path::new(ROOT), id, DEPTH)?;
        places.push(group.parent()?.into());
        Some(Group(group))
    }

    /// The one that all others are in. Its marks are about Linux as a whole, whose settings have a full path instead of a file name.
    pub fn root() -> Self {
        Group(ROOT.into())
    }

    /// A number that no other group has had since the start of Linux: a container gets a new one whenever it starts.
    pub fn birth(&self) -> Option<u64> {
        Some(fs::metadata(&self.0).ok()?.ino())
    }

    pub fn read(&self, file: &str) -> Option<String> {
        Some(fs::read_to_string(self.0.join(file)).ok()?.trim_end().into())
    }

    pub fn number(&self, file: &str) -> Option<u64> {
        self.read(file)?.parse().ok()
    }

    /// A number from a file with lines like "inactive_file 4096".
    pub fn line(&self, file: &str, name: &str) -> Option<u64> {
        self.read(file)?.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix(' ')?.parse().ok())
    }

    pub fn write(&self, file: &str, value: impl Display) -> io::Result<()> {
        // Not fs::write: that would create the file, and an old kernel without it would answer with another error.
        io::Write::write_all(&mut fs::OpenOptions::new().write(true).open(self.0.join(file))?, value.to_string().as_bytes())
    }

    pub fn frozen(&self) -> bool {
        self.number("cgroup.freeze") == Some(1)
    }

    /// The programs of the container. Docker and systemd inside it put theirs into groups further down, those are not here.
    pub fn programs(&self) -> Vec<u32> {
        self.read("cgroup.procs").unwrap_or_default().lines().filter_map(|pid| pid.parse().ok()).collect()
    }

    /// Any program of the container, even one from a group further down: all of them see its network.
    pub fn anyone(&self) -> Option<u32> {
        let below =
            || fs::read_dir(&self.0).ok()?.flatten().filter(|entry| entry.path().is_dir()).find_map(|entry| Group(entry.path()).anyone());
        self.programs().first().copied().or_else(below)
    }

    /// Leaves a mark on the group itself: it is there even if geckon has been killed, and goes away together with the container.
    pub fn mark(&self, name: &str, value: &str) {
        let Some((path, name)) = self.names(name) else { return };
        // SAFETY: the path and the name end with a zero, they are CString. The length given is the real length of the value.
        unsafe { libc::setxattr(path.as_ptr(), name.as_ptr(), value.as_ptr().cast(), value.len(), 0) };
    }

    pub fn marked(&self, name: &str) -> Option<String> {
        let (path, name) = self.names(name)?;
        let mut value = vec![0u8; 1024];
        // SAFETY: Linux writes no more than the size of `value`. The path and the name end with a zero.
        let size = unsafe { libc::getxattr(path.as_ptr(), name.as_ptr(), value.as_mut_ptr().cast(), value.len()) };
        value.truncate(usize::try_from(size).ok()?);
        String::from_utf8(value).ok()
    }

    pub fn unmark(&self, name: &str) {
        let Some((path, name)) = self.names(name) else { return };
        // SAFETY: the path and the name end with a zero, they are CString.
        unsafe { libc::removexattr(path.as_ptr(), name.as_ptr()) };
    }

    /// Changes a limit for a while. The old one stays in a mark: if geckon is killed now, the next start puts it back.
    pub fn lift(&self, limit: &str, value: &str) {
        if let Some(old) = self.read(limit).filter(|old| old != value) {
            self.mark(limit, &old);
            let _ = self.write(limit, value);
        }
    }

    pub fn put_back(&self, limit: &str) {
        if let Some(old) = self.marked(limit) {
            let _ = self.write(limit, old);
            self.unmark(limit);
        }
    }

    fn names(&self, name: &str) -> Option<(CString, CString)> {
        Some((CString::new(self.0.as_os_str().as_bytes()).ok()?, CString::new(format!("trusted.geckon.{name}")).ok()?))
    }

    /// Whether this Linux can keep marks: without them a container that slept when geckon was killed would never wake.
    pub fn keeps_marks() -> bool {
        // SAFETY: the path and the name end with a zero. A null pointer and a zero size mean that nothing is written.
        let size = unsafe { libc::getxattr(c"/sys/fs/cgroup".as_ptr(), c"trusted.geckon.any".as_ptr(), null_mut(), 0) };
        size >= 0 || io::Error::last_os_error().raw_os_error() == Some(libc::ENODATA)
    }
}

/// The group of this container in this folder, whichever driver has made it.
fn within(place: &Path, id: &str) -> Option<PathBuf> {
    [format!("docker-{id}.scope"), id.to_string()].iter().map(|name| place.join(name)).find(|group| group.is_dir())
}

fn search(place: &Path, id: &str, depth: u32) -> Option<PathBuf> {
    let folders =
        || fs::read_dir(place).ok().into_iter().flatten().flatten().filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()));
    within(place, id).or_else(|| folders().filter(|_| depth > 0).find_map(|entry| search(&entry.path(), id, depth - 1)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_group_of_either_driver_and_of_an_unusual_place() {
        let root = std::env::temp_dir().join(format!("geckon-groups-{}", std::process::id()));
        let groups = ["system.slice/docker-aa.scope", "docker/bb", "my.slice/my-site.slice/docker-cc.scope", "my/site/dd"];
        groups.iter().for_each(|group| fs::create_dir_all(root.join(group)).unwrap());
        for (id, group) in ["aa", "bb", "cc", "dd"].iter().zip(groups) {
            assert_eq!(search(&root, id, DEPTH), Some(root.join(group)));
        }
        assert_eq!(search(&root, "ee", DEPTH), None);
        assert_eq!(search(&root, "cc", 1), None, "this one is deeper");
        fs::remove_dir_all(root).unwrap();
    }
}
