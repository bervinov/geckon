//! Does this Mac fit: macOS version, virtualization, disk space.

use std::{
    ffi::{CStr, CString},
    os::unix::ffi::OsStrExt,
    path::Path,
};

use crate::{Result, home::Home, proxy, roots};

/// From this version on macOS handles the interrupts of the VM itself. On older ones libkrun does it its own way,
/// and nobody has tested geckon there.
const MACOS: u32 = 15;
/// The first start needs this much, with a margin. After that the disk grows as needed.
const SPACE_TO_PREPARE: u64 = 3 << 30;
/// When space on the Mac runs out, whatever containers write waits for some, and they would hang at once.
const SPACE_TO_WORK: u64 = 1 << 30;
/// How much we leave untouched when the memory of sleeping projects goes to the disk: an almost full one is left to the databases.
const SPACE_TO_SLEEP: u64 = 5 << 30;
/// And here it is gone already: macOS refuses to write even when it still counts tens of MB as free. The disk of Linux
/// goes on when there is as much again, see ROOM in vendor/krun-devices/src/virtio/block/direct.rs.
const SPACE_GONE: u64 = 100 << 20;

/// Settings that are numbers and their limits. macOS gives a virtual machine no more than 64 processors.
const NUMBERS: [(&str, u32, u32); 6] = [
    ("cpus", 1, 64),
    ("memory_mb", 1024, 1 << 20),
    ("disk_gb", 64, 2048),
    ("names_port", 0, 65535),
    ("https_port", 0, 65535),
    ("sleep_after", 0, u32::MAX),
];

/// Checks everything that could prevent the start, to say what to do instead of an unclear error.
pub fn check(home: &Home) -> Result {
    let version = macos();
    if version.split('.').next().and_then(|major| major.parse().ok()).is_some_and(|major: u32| major < MACOS) {
        return Err(format!(
            "macOS {MACOS} or newer is needed, this is {version}. Update it in System Settings > General > Software Update"
        )
        .into());
    }
    // Inside a virtual machine this number is 0, and macOS 15 does not even have it there.
    let inside = number(c"kern.hv_vmm_present") == Some(1);
    if number(c"kern.hv_support").map_or(inside, |able| able == 0) {
        return Err("this Mac cannot run virtual machines. Inside another virtual machine geckon does not work".into());
    }
    for (name, least, most) in NUMBERS {
        if let Some(value) = home.setting(name).filter(|value| !value.parse().is_ok_and(|number: u32| (least..=most).contains(&number))) {
            return Err(format!("the setting {name}={value} is wrong: a number from {least} to {most} is needed").into());
        }
    }
    for name in ["crun", "lan", "quick_edits", "quick_neighbors", "quick_ps", "quick_stats", "quiet_redis", "lazy_memory", "update"] {
        if let Some(value) = home.setting(name).filter(|value| !["on", "off"].contains(&value.as_str())) {
            return Err(format!("the setting {name}={value} is wrong: on or off is needed").into());
        }
    }
    if let Some(value) = home.setting("intel").filter(|value| !["qemu", "fex"].contains(&value.as_str())) {
        return Err(format!("the setting intel={value} is wrong: qemu or fex is needed").into());
    }
    // The value itself is not shown: the address of a proxy may have a password in it.
    if home.setting("proxy").is_some_and(|value| !proxy::understood(&value)) {
        return Err("the setting proxy is wrong: on, off or an address like http://host:port is needed".into());
    }
    if let Some(value) = home.setting("certificates").filter(|value| !roots::understood(value)) {
        return Err(format!("the setting certificates={value} is wrong: on, off or a PEM file with certificates is needed").into());
    }
    let need = if home.disk().exists() { SPACE_TO_WORK } else { SPACE_TO_PREPARE };
    if let Some(free) = free_space(&home.0).filter(|&free| free < need) {
        let (need, free) = (need >> 30, free as f64 / f64::from(1 << 30));
        return Err(format!(
            "not enough disk space: {need} GB is needed, {free:.1} GB is free. Free some space and run geckon start again"
        )
        .into());
    }
    Ok(())
}

/// Whether there is no space left where the disk of Linux lies. Whatever containers write waits for some then.
pub fn full(home: &Home) -> Option<String> {
    let free = free_space(&home.disk()).filter(|&free| free < SPACE_GONE || home.waits())? >> 20;
    let need = SPACE_TO_WORK >> 30;
    Some(format!(
        "this Mac has run out of disk space, {free} MB is free. Whatever containers write waits: free at least {need} GB, and they go on by themselves"
    ))
}

/// Where the memory of sleeping projects goes, for status.
pub const PLACE: &str = "on disk";

/// Why it stays where it is. None: there is room for it.
pub fn tight(home: &Home) -> Option<&'static str> {
    free_space(&home.0).is_some_and(|free| free <= SPACE_TO_SLEEP).then_some("the Mac disk is almost full")
}

/// Free space on the disk where the folder or file lies, or its parent if it does not exist yet.
pub fn free_space(folder: &Path) -> Option<u64> {
    let folder = folder.ancestors().find(|folder| folder.exists())?;
    let path = CString::new(folder.as_os_str().as_bytes()).ok()?;
    // SAFETY: statfs has numbers and letters, zeros are fine for them. The path ends with a zero, it is a CString.
    unsafe {
        let mut disk: libc::statfs = std::mem::zeroed();
        (libc::statfs(path.as_ptr(), &mut disk) == 0).then(|| disk.f_bavail * u64::from(disk.f_bsize))
    }
}

fn macos() -> String {
    let mut text = [0u8; 32];
    let mut size = text.len();
    // SAFETY: `size` is the size of `text`, macOS writes no more.
    unsafe { libc::sysctlbyname(c"kern.osproductversion".as_ptr(), text.as_mut_ptr().cast(), &mut size, std::ptr::null_mut(), 0) };
    CStr::from_bytes_until_nul(&text).map(|text| text.to_string_lossy().into_owned()).unwrap_or_default()
}

/// A number that macOS tells about itself, `sysctl` prints them all.
pub fn number(name: &CStr) -> Option<i32> {
    let (mut value, mut size) = (0i32, size_of::<i32>());
    // SAFETY: `size` is the size of `value`, macOS writes no more.
    let result = unsafe { libc::sysctlbyname(name.as_ptr(), (&raw mut value).cast(), &mut size, std::ptr::null_mut(), 0) };
    (result == 0).then_some(value)
}
