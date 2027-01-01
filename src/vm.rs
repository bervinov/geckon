//! The virtual machine on libkrun (Hypervisor.framework).

use std::{
    error::Error,
    fs::{File, OpenOptions},
    os::{fd::AsFd, unix::ffi::OsStrExt},
    path::Path,
    sync::atomic::Ordering,
};

use krun::{
    BalloonDevice, BlockDevice, ConsoleDevice, DeviceManager, DiskFormat, FreePageReportingMode, FsDevice, KernelFormat, MmioDeviceManager,
    NetDevice, NetFlags, Payload, RngDevice, SyncMode, TermSize, TsiFlags, VmmBuilder, VsockDevice,
};

use crate::{
    home::{Home, hold},
    text::note,
};

/// The exit code if the guest did a reboot: this is how the initrd reports an error.
const GUEST_FAILED: u8 = 3;

/// How many address bits the virtual machine needs to fit the whole disk besides memory. Smaller chips (M1, M2) have
/// 36, that is 64 GB for all. There Linux sees only as much of the disk as fits. libkrun calculates it the same way.
const WINDOW_BITS: u32 = 40;
/// Where memory begins in the addresses of the virtual machine, and where the addresses end on the smaller chips.
const MEMORY_START: u64 = 2 << 30;
const LITTLE_END: u64 = 64 << 30;
/// What lies on the disk beyond this is read by ordinary requests on the bigger chips too. The Linux driver keeps a mark
/// for every 16 KB of the disk, the kernel gives them 4 MB in one piece at most: almost 512 GB. With memory it is 40 bits.
const WINDOW_LARGEST: u64 = 511 << 30;

#[link(name = "Hypervisor", kind = "framework")]
unsafe extern "C" {
    fn hv_vm_config_get_max_ipa_size(bits: *mut u32) -> i32;
}

/// Mac folders that Linux sees under the same paths (see guest/initrd/rootfs/geckon-start).
const SHARES: [(&str, &str); 5] =
    [("users", "/Users"), ("private", "/private"), ("volumes", "/Volumes"), ("opt", "/opt"), ("local", "/usr/local")];

/// vsock ports on which geckon-docker, socat and geckon-helper listen inside (see guest/initrd/rootfs/geckon-start).
const DOCKER_PORT: u32 = 2375;
const CONTROL_PORT: u32 = 1;
const HELPER_PORT: u32 = 2;
/// Linux itself connects here: the SSH agent on the Mac. Without an agent a container is refused, as by a closed port.
const SSH_PORT: u32 = 22;

/// Starts Linux, its console goes to stdout. When the guest shuts down, the process ends.
pub fn run(guest: &Path, home: &Home, disk: &Path, setup: bool) -> Result<(), Box<dyn Error>> {
    crate::daemon::hold_sigterm(); // the background process is in charge of shutting down
    stop_on_panic();
    krun_devices::group::create(); // a share of the processor of its own, not a part of what Terminal gets
    if std::env::var_os("GECKON_DUE").is_none_or(|value| value != "0") {
        krun_devices::due::begin(); // macOS will know that somebody on the Mac waits for an answer
    }
    // macOS takes up to 20 ms to say which certificates it trusts. Let it look while we prepare the rest.
    let (its, plain) = (Home(home.0.clone()), guest.join("initrd"));
    let initrd = std::thread::spawn(move || crate::roots::initrd(&its, plain));

    let cpus = std::thread::available_parallelism()?.get().min(255) as u8;
    let cpus = home.setting("cpus").and_then(|v| v.parse().ok()).unwrap_or(cpus);
    // Half of the Mac's memory is a ceiling, not consumption: the guest gives back what it does not use.
    let memory = home.setting("memory_mb").and_then(|v| v.parse().ok()).unwrap_or(half_of_memory());
    // On the smaller chips an address covers 64 GB, and devices take the first 2 of them.
    let little = address_bits() < WINDOW_BITS;
    let memory = if little { memory.min(60 << 10) } else { memory };
    // How much room in the addresses of the virtual machine can go to the disk (see block/window.rs).
    let room = if little { room_after(memory) } else { WINDOW_LARGEST };

    let stdout = std::io::stdout();
    let mut devices = MmioDeviceManager::new();

    let mut console = ConsoleDevice::builder();
    let size = TermSize { cols: 0, rows: 0 };
    console.add_inout_port("", None, Some(stdout.as_fd()), Some(&size))?;
    devices.add(console.build()?);

    let disk = add_disks(&mut devices, guest, home, disk, setup, little)?;
    add_shares(&mut devices, disk.size.min(room))?;
    add_network(&mut devices, home)?;
    devices.add(RngDevice::new()?);

    // Without Replace macOS does not take back pages that the guest has already written to.
    let mut balloon = BalloonDevice::new()?;
    balloon.set_free_page_reporting_mode(FreePageReportingMode::Replace);
    devices.add(balloon);

    let cmdline = command_line(home, setup, disk.grow);
    let kernel = Payload::load_external(
        &guest.join("Image"),
        KernelFormat::Raw,
        Some(&initrd.join().unwrap_or_else(|_| guest.join("initrd"))),
        &cmdline,
    )?;

    let mut vm = VmmBuilder::new();
    vm.vcpus(cpus)?.ram_mib(memory)?;
    vm.payload(kernel).devices(devices).reset_exit_code(GUEST_FAILED);
    crate::folders::watch(home);
    match vm.build()?.run_and_exit()? {}
}

/// The disk that this virtual machine has got.
struct Disk {
    /// Two virtual machines on one disk would ruin it. It is locked while this process is alive.
    _held: File,
    size: u64,
    /// How many blocks Linux will stretch the file system to if the file has grown.
    grow: Option<u64>,
}

/// The disk of Linux, the modules of its kernel and swap.
fn add_disks(
    devices: &mut MmioDeviceManager,
    guest: &Path,
    home: &Home,
    disk: &Path,
    setup: bool,
    little: bool,
) -> Result<Disk, Box<dyn Error>> {
    let used = OpenOptions::new().read(true).write(true).open(disk)?;
    if !hold(&used) {
        let disk = disk.display();
        return Err(format!("another virtual machine is using {disk}").into());
    }
    let grow = if setup { None } else { crate::disk::prepare(home, disk)? };
    let size = used.metadata()?.len();
    // If a write fails while ext4 grows, the disk does not change any more until the next start (see block/direct.rs).
    krun_devices::virtio::block::GROWS.store(grow.is_some(), Ordering::Relaxed);
    krun_devices::virtio::block::LITTLE.store(little, Ordering::Relaxed);
    devices.add(BlockDevice::new("disk", disk, DiskFormat::Raw)?);
    let mut modules = BlockDevice::new("modules", &guest.join("modloop"), DiskFormat::Raw)?;
    modules.set_read_only(true);
    devices.add(modules);
    // The contents of swap do not survive a restart, so there is no need to flush it to the disk.
    let mut swap = BlockDevice::new("swap", &home.swap(), DiskFormat::Raw)?;
    swap.set_sync_mode(SyncMode::None);
    devices.add(swap);
    Ok(Disk { _held: used, size, grow })
}

/// Mac folders. The first also has a window of `window` bytes: through it Linux reads the disk (see block/window.rs).
fn add_shares(devices: &mut MmioDeviceManager, window: u64) -> Result<(), Box<dyn Error>> {
    crate::share::install();
    for (index, (tag, path)) in SHARES.into_iter().filter(|(_, path)| Path::new(path).is_dir()).enumerate() {
        let mut share = FsDevice::new(tag, Path::new(path))?;
        if index == 0 {
            share.set_dax_window_size(window);
        }
        devices.add(share);
    }
    Ok(())
}

/// The network and the sockets through which the service talks to Linux.
fn add_network(devices: &mut MmioDeviceManager, home: &Home) -> Result<(), Box<dyn Error>> {
    crate::proxy::install(home.setting("proxy"));
    crate::net::install();
    let (mac, features) = (crate::net::GUEST_MAC, crate::net::FEATURES);
    // The path to the socket is not used: src/net.rs takes the frames.
    devices.add(NetDevice::new_unixgram_path("net", Path::new("geckon"), mac, features, NetFlags::VNET_HDR)?);
    let mut vsock = VsockDevice::new(3, TsiFlags::empty())?;
    vsock.add_unix_port(DOCKER_PORT, &home.vm_docker(), true);
    vsock.add_unix_port(CONTROL_PORT, &home.control(), true);
    vsock.add_unix_port(HELPER_PORT, &home.helper(), true);
    vsock.add_unix_port(SSH_PORT, &home.ssh_agent(), false);
    devices.add(vsock);
    Ok(())
}

/// The kernel parameters of Linux. Those that start with geckon are read by the scripts in guest/initrd.
fn command_line(home: &Home, setup: bool, grow: Option<u64>) -> String {
    // panic=-1: when the kernel panics, the virtual machine exits with an error instead of hanging.
    // swiotlb=noforce: 64 MB for exchange with old devices, and there are none here.
    // kfence and watchdog are the kernel's checks of itself, which wake all processors many times a second.
    // init_on_alloc=0: an ordinary kernel does not zero its own memory that it will overwrite at once, Alpine's does.
    // Programs get only empty pages anyway.
    let mut cmdline = String::from("console=hvc0 quiet panic=-1 swiotlb=noforce kfence.sample_interval=0 nowatchdog init_on_alloc=0");
    if setup {
        cmdline.push_str(" geckon.setup");
    }
    if let Some(blocks) = grow {
        cmdline.push_str(&format!(" geckon.grow={:016x}", blocks.swap_bytes())); // in Linux memory the low byte is first
    }
    // Normally Linux describes all memory at boot, 216 MB for 12 GB, even if it is never needed. With
    // this it does so for 4 MB at a time, once it gets to them (guest/modules/kernel.patch, item 19).
    if home.setting("lazy_memory").as_deref() == Some("on") {
        cmdline.push_str(" lazy_memmap=on");
    }
    // Somebody asked to change nothing in a program of others (guest/modules/geckon_pulse.c), to start containers with the usual runc
    // (guest/modules/runc.c) and to lead data between neighboring containers the usual way (guest/modules/kernel.patch, item 29).
    for (setting, option) in [
        (home.setting("quiet_redis"), " geckon.redis"),
        (home.setting("crun"), " geckon.runc"),
        (home.setting("quick_neighbors"), " tcp_door=0"),
    ] {
        if setting.as_deref() == Some("off") {
            cmdline.push_str(option);
        }
    }
    cmdline.push_str(crate::intel::options(home));
    // A path may have spaces and non-Latin letters, so it is encoded for printf.
    let docker = home.docker().as_os_str().as_bytes().iter().map(|byte| format!("\\x{byte:02x}")).collect::<String>();
    cmdline.push_str(&format!(" geckon.docker={docker}"));
    cmdline
}

/// A panic in any thread stops the whole virtual machine. Without this one thread would die, say, the network
/// one: containers work, nobody can reach them, and nobody learns about it. For the disk this is no worse than
/// a power failure: writes for which a container has already heard "done" in answer to an fsync are in place.
fn stop_on_panic() {
    std::panic::set_hook(Box::new(|panic| {
        let what = panic.to_string().replace('\n', " "); // the place in the code and the reason
        note(&format!("internal error, the virtual machine stops: {what}"));
        std::process::abort(); // and macOS leaves a report: what each thread was busy with
    }));
}

/// How many address bits macOS gives a virtual machine on this chip.
fn address_bits() -> u32 {
    let mut bits = 0;
    // SAFETY: the function only writes a number into `bits`.
    match unsafe { hv_vm_config_get_max_ipa_size(&mut bits) } {
        0 => bits,
        _ => 36,
    }
}

/// How many addresses are left after memory on a smaller chip: libkrun begins from the next whole gigabyte.
fn room_after(memory: u32) -> u64 {
    let end = MEMORY_START + (u64::from(memory) << 20);
    LITTLE_END.saturating_sub(((end >> 30) + 1) << 30)
}

fn half_of_memory() -> u32 {
    // SAFETY: asks for two numbers, does not touch memory.
    let bytes = unsafe { libc::sysconf(libc::_SC_PHYS_PAGES) * libc::sysconf(libc::_SC_PAGESIZE) };
    ((bytes as u64 / 2) >> 20) as u32
}

#[cfg(test)]
mod tests {
    use std::{
        env,
        mem::MaybeUninit,
        os::unix::process::ExitStatusExt,
        process::{Command, exit},
        sync::mpsc,
        thread::Builder,
    };

    /// The check starts itself once more: the whole process has to end, not one thread.
    #[test]
    fn a_panic_in_any_thread_stops_the_whole_process() {
        const CHILD: &str = "GECKON_TEST_PANIC";
        if env::var_os(CHILD).is_some() {
            no_crash_report();
            super::stop_on_panic();
            let _ = Builder::new().spawn(|| panic!("a test")).unwrap().join();
            exit(0); // we cannot get here
        }
        let name = "vm::tests::a_panic_in_any_thread_stops_the_whole_process";
        let child = Command::new(env::current_exe().unwrap()).args([name, "--exact", "--nocapture"]).env(CHILD, "1").output().unwrap();
        let log = String::from_utf8_lossy(&child.stdout);
        assert_eq!(child.status.signal(), Some(libc::SIGABRT), "{log}");
        assert!(log.lines().any(|line| line.starts_with("geckon: ") && line.contains("src/vm.rs:") && line.ends_with("a test")), "{log}");
    }

    /// So that the check does not leave crash reports on the Mac.
    fn no_crash_report() {
        unsafe extern "C" {
            static mach_task_self_: u32;
            fn task_set_exception_ports(task: u32, kinds: u32, port: u32, behavior: i32, flavor: i32) -> i32;
        }
        const CRASH: u32 = 1 << 10;
        const DEFAULT: i32 = 1;
        const REGISTERS: i32 = 6;
        assert_eq!(unsafe { task_set_exception_ports(mach_task_self_, CRASH, 0, DEFAULT, REGISTERS) }, 0);
    }

    /// The memory on a Mac with 8, 16 and 24 GB and the biggest one: the window ends at 64 GB, small chips go no further.
    #[test]
    fn the_window_ends_where_the_addresses_of_a_little_chip_do() {
        assert_eq!([4, 8, 12, 60].map(|memory| super::room_after(memory << 10) >> 30), [57, 53, 49, 1]);
    }

    /// The priority of the calling thread and the precision of its timers, as macOS sees them.
    fn thread() -> (i32, i32) {
        unsafe {
            let me = libc::pthread_mach_thread_np(libc::pthread_self());
            let mut info = MaybeUninit::<libc::thread_extended_info>::zeroed();
            let mut count = libc::THREAD_EXTENDED_INFO_COUNT;
            let flavor = libc::THREAD_EXTENDED_INFO as libc::thread_flavor_t;
            assert_eq!(libc::thread_info(me, flavor, info.as_mut_ptr().cast(), &mut count), libc::KERN_SUCCESS);
            let (mut tier, mut count, mut default) = (0, 1, 0);
            let flavor = libc::THREAD_LATENCY_QOS_POLICY as libc::thread_policy_flavor_t;
            assert_eq!(libc::thread_policy_get(me, flavor, &mut tier, &mut count, &mut default), libc::KERN_SUCCESS);
            (info.assume_init().pth_priority, tier)
        }
    }

    /// On a busy Mac a thread with a lower priority than the others gets
    /// almost no CPU time, and zsh starts everything with & at nice 5.
    #[test]
    fn exact_timers_keep_the_priority() {
        for nice in [0, 5, 10, 19] {
            // There is no way back without rights, but threads with a QoS class, like the other checks, ignore nice.
            unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, nice) };
            let (sender, receiver) = mpsc::channel();
            // Not join: macOS gives a thread the priority of the one waiting for it, and the error would not be seen.
            std::thread::spawn(move || {
                let before = thread();
                krun_devices::group::exact_timers();
                sender.send((before, thread(), unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) })).unwrap();
            });
            let ((before, _), (after, tier), nice) = receiver.recv().unwrap();
            assert_eq!(after, before, "nice {nice}");
            assert_eq!(tier & 0xFFFF, 1, "nice {nice}, LATENCY_QOS_TIER_0");
        }
    }
}
