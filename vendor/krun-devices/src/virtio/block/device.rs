// Changed for geckon, see vendor/krun-devices.patch.
// Copyright 2020 Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
//
// Portions Copyright 2017 The Chromium OS Authors. All rights reserved.
// Use of this source code is governed by a BSD-style license that can be
// found in the THIRD-PARTY file.

use std::cmp;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::mem::size_of;
use std::num::NonZeroUsize;
#[cfg(target_os = "linux")]
use std::os::linux::fs::MetadataExt;
#[cfg(target_os = "macos")]
use std::os::fd::AsRawFd;
#[cfg(target_os = "macos")]
use std::os::macos::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::result;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::thread::JoinHandle;

use imago::{
    DynStorage, FormatAccess, FormatDriverBuilder, PermissiveImplicitOpenGate, Storage,
    StorageOpenOptions, file::File as ImagoFile, qcow2::Qcow2, raw::Raw, vmdk::Vmdk,
};
use log::{error, warn};
use utils::eventfd::{EFD_NONBLOCK, EventFd};
use virtio_bindings::{
    virtio_blk::*, virtio_config::VIRTIO_F_VERSION_1, virtio_ring::VIRTIO_RING_F_EVENT_IDX,
};
use vm_memory::{ByteValued, GuestMemoryMmap};

#[cfg(target_os = "windows")]
use std::mem::MaybeUninit;
#[cfg(target_os = "windows")]
use std::os::windows::io::AsRawHandle;
#[cfg(target_os = "windows")]
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
};

use super::worker::BlockWorker;
use super::{
    super::{ActivateResult, DeviceQueue, DeviceState, QueueConfig, TYPE_BLOCK, VirtioDevice},
    Error, NUM_QUEUES, QUEUE_CONFIG, SECTOR_SHIFT, SECTOR_SIZE,
};

use crate::virtio::{
    ActivateError, InterruptTransport,
    block::{DiskFormat, SyncMode},
};

/// Configuration options for disk caching.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CacheType {
    /// Flushing mechanic will be advertised to the guest driver, but
    /// the operation will be a noop.
    #[default]
    Unsafe,
    /// Flushing mechanic will be advertised to the guest driver and
    /// flush requests coming from the guest will be performed using
    /// `fsync`.
    Writeback,
}

impl CacheType {
    /// Picks the appropriate cache type based on disk image or device path.
    /// Special files like `/dev/rdisk*` on macOS do not support flush/sync.
    pub fn auto(_path: &Path) -> CacheType {
        #[cfg(target_os = "macos")]
        if _path
            .as_os_str()
            .as_encoded_bytes()
            .starts_with(b"/dev/rdisk")
        {
            return CacheType::Unsafe;
        }
        CacheType::Writeback
    }
}

/// Helper object for setting up all `Block` fields derived from its backing file.
pub(crate) struct DiskProperties {
    cache_type: CacheType,
    pub(crate) file: Arc<RwLock<FormatAccess<Box<dyn DynStorage>>>>,
    nsectors: u64,
    image_id: Vec<u8>,
    /// geckon: set by the first flush that fails, see give_up()
    pub(super) broken: Arc<AtomicBool>,
    /// geckon: the guest has lost its journal, so nothing may be discarded
    pub(super) keep: Arc<AtomicBool>,
    #[cfg(target_os = "macos")]
    pub(super) barrier: Option<File>,
}

/// geckon: whether there is no room on the Mac. This passes, and nothing is lost: a write has left its data with the guest,
/// and what a flush could not write stays in the memory of macOS, which says the same to every flush until all of it is on
/// the drive.
pub(super) fn is_full(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(libc::ENOSPC | libc::EDQUOT))
}

/// geckon: a line for the log of geckon, what error!() says doesn't get there. eprintln!() panics when it can't write, and
/// it can't if the Mac is out of space.
pub(super) fn say(text: &str) {
    let _ = writeln!(io::stderr(), "{text}");
}

/// geckon: flushes with a barrier. A file system that has none gets F_FULLFSYNC, which waits for the
/// drive and takes longer. None if it has neither. The second attempt is not for other errors:
/// they are reported once, and another flush would hide them.
#[cfg(target_os = "macos")]
pub(super) fn ordered_sync(mut fcntl: impl FnMut(libc::c_int) -> libc::c_int) -> Option<io::Result<()>> {
    for way in [libc::F_BARRIERFSYNC, libc::F_FULLFSYNC] {
        loop {
            if fcntl(way) == 0 {
                return Some(Ok(()));
            }
            let error = io::Error::last_os_error();
            match error.raw_os_error() {
                Some(libc::EINTR) => {}
                Some(libc::ENOTSUP | libc::ENOTTY | libc::EINVAL) => break,
                _ => return Some(Err(error)),
            }
        }
    }
    None
}

/// geckon: what a cheap flush needs. F_BARRIERFSYNC on the image itself begins with an fsync, which hands the new time of
/// the image to APFS, and then the barrier has to complete a transaction: 15 writes of the drive for one of ours. So
/// msync() brings the data to the drive, and the barrier goes to another file, a clean one. It covers everything that the
/// drive has got before, and if APFS has given the image new places, it completes the transaction with them as well.
#[cfg(target_os = "macos")]
pub(super) struct Aside {
    pub near: File,
    pub last: Last,
}

/// geckon: a small write of our own right before the barrier. APFS leaves a barrier out if it has sent nothing to the
/// drive since the last one, no matter which program that was for. So if another one flushes while our data is on its
/// way, the drive gets that barrier before it has our data, and ours not at all. But this write is on its way after the
/// data has arrived, and nobody needs what is in it, so there is no reason to wait for it.
#[cfg(target_os = "macos")]
pub(super) struct Last {
    pub file: File,
    /// Its only page in the memory of this process.
    page: u64,
}

#[cfg(target_os = "macos")]
impl Last {
    const PAGE: usize = 16 << 10;

    fn new(file: File) -> Option<Self> {
        let fd = file.as_raw_fd();
        let page = unsafe { libc::mmap(std::ptr::null_mut(), Self::PAGE, libc::PROT_READ, libc::MAP_SHARED, fd, 0) };
        (page != libc::MAP_FAILED).then_some(Self { file, page: page as u64 })
    }

    pub fn send(&self) -> bool {
        let written = std::os::unix::fs::FileExt::write_all_at(&self.file, &[1; 4096], 0).is_ok();
        written && unsafe { libc::msync(self.page as *mut _, Self::PAGE, libc::MS_ASYNC) } == 0
    }

    /// After the barrier the drive has it, or almost. Or there was no place for it: after a snapshot it needs a new one,
    /// and nobody has told us. Then the barrier may have been left out.
    pub fn arrived(&self) -> bool {
        super::dirty::is_clean(self.page, Self::PAGE)
    }
}

#[cfg(target_os = "macos")]
impl Drop for Last {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.page as *mut _, Self::PAGE) };
    }
}

/// geckon: nobody promises what Aside relies on. These are the versions of macOS where it has gone through imitated cuts of
/// the power (see docs/speed.md), others get the ordinary flush. GECKON_NEAR=1 is for trying out a new one.
#[cfg(target_os = "macos")]
const TRIED: [&str; 1] = ["27.0.1"];

#[cfg(target_os = "macos")]
pub(super) fn tried(asked: Option<&str>, version: Option<&str>) -> bool {
    match asked {
        Some(value) => value == "1",
        None => version.is_some_and(|version| TRIED.contains(&version)),
    }
}

#[cfg(target_os = "macos")]
fn version() -> Option<String> {
    let (mut text, mut size) = ([0u8; 32], 32);
    let name = c"kern.osproductversion".as_ptr();
    let result = unsafe { libc::sysctlbyname(name, text.as_mut_ptr().cast(), &mut size, std::ptr::null_mut(), 0) };
    let text = std::ffi::CStr::from_bytes_until_nul(&text).ok().filter(|_| result == 0)?;
    text.to_str().ok().map(str::to_owned)
}

#[cfg(target_os = "macos")]
impl Aside {
    pub fn new(image: &std::path::Path) -> Option<Self> {
        let asked = std::env::var("GECKON_NEAR").ok();
        let version = version().filter(|_| !super::LITTLE.load(Ordering::Relaxed));
        if tried(asked.as_deref(), version.as_deref()) { Self::open(image) } else { None }
    }

    /// None if the file system is another one, there nobody has tried it.
    pub fn open(image: &std::path::Path) -> Option<Self> {
        use std::os::unix::fs::{FileExt, MetadataExt};
        let path = std::ffi::CString::new(image.as_os_str().as_encoded_bytes()).ok()?;
        let mut about: libc::statfs = unsafe { std::mem::zeroed() };
        let known = unsafe { libc::statfs(path.as_ptr(), &mut about) } == 0;
        if !known || unsafe { std::ffi::CStr::from_ptr(about.f_fstypename.as_ptr()) } != c"apfs" {
            return None;
        }
        // Nobody else needs them, so they keep no name.
        let mut name = image.as_os_str().to_owned();
        name.push(".barrier");
        let create = || {
            let file = OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&name).ok()?;
            std::fs::remove_file(&name).ok().map(|()| file)
        };
        let (near, last) = (create()?, create()?);
        // Now it has a place, and there is nothing left to do for the other one either.
        last.write_all_at(&[1; Last::PAGE], 0).and_then(|()| last.sync_all()).ok()?;
        // The image can be a link to another drive.
        let same = near.metadata().ok()?.dev() == std::fs::metadata(image).ok()?.dev();
        Some(Self { near, last: Last::new(last)? }).filter(|_| same)
    }
}

impl DiskProperties {
    pub fn new(
        disk_image: Arc<RwLock<FormatAccess<Box<dyn DynStorage>>>>,
        disk_image_id: Vec<u8>,
        cache_type: CacheType,
    ) -> io::Result<Self> {
        let disk_size = disk_image.read().unwrap().size();

        // We only support disk size, which uses the first two words of the configuration space.
        // If the image is not a multiple of the sector size, the tail bits are not exposed.
        if !disk_size.is_multiple_of(SECTOR_SIZE) {
            warn!(
                "Disk size {disk_size} is not a multiple of sector size {SECTOR_SIZE}; \
                 the remainder will not be visible to the guest."
            );
        }

        Ok(Self {
            cache_type,
            nsectors: disk_size >> SECTOR_SHIFT,
            image_id: disk_image_id,
            file: disk_image,
            broken: Arc::default(),
            keep: Arc::default(),
            #[cfg(target_os = "macos")]
            barrier: None,
        })
    }

    /// geckon: what a flush of the guest ends with
    pub(super) fn sync(&self) -> io::Result<()> {
        self.check()?;
        self.try_sync().inspect_err(|e| self.give_up(e))
    }

    /// geckon: the same after everything has been brought to the drive, see Aside.
    #[cfg(target_os = "macos")]
    pub(super) fn order(&self, aside: &Aside) -> io::Result<()> {
        self.check()?;
        let sent = aside.last.send();
        match ordered_sync(|way| unsafe { libc::fcntl(aside.near.as_raw_fd(), way) }) {
            Some(Ok(())) if sent && aside.last.arrived() => Ok(()),
            Some(Err(e)) => {
                self.give_up(&e);
                Err(e)
            }
            _ => self.sync(),
        }
    }

    /// geckon: the first failure is final, as in QEMU. macOS tells about it once and may take the
    /// pages for clean, then the next flush would succeed without them. So nobody hears that the
    /// data is safe any more, until the virtual machine starts again. A full Mac is no failure.
    pub(super) fn give_up(&self, error: &io::Error) {
        if !is_full(error) && !self.broken.swap(true, Ordering::SeqCst) {
            say(&format!("geckon: cannot flush the disk, every fsync fails until the next start: {error}"));
        }
    }

    pub(super) fn check(&self) -> io::Result<()> {
        if self.broken.load(Ordering::SeqCst) {
            return Err(io::Error::other("an earlier flush has failed"));
        }
        Ok(())
    }

    /// Writes out everything and keeps it in front of the writes that follow. A plain
    /// fsync leaves the order to the drive, and a power failure could then break the guest's
    /// file system. So it is only for a drive that has nothing better, such as one on the network.
    fn try_sync(&self) -> io::Result<()> {
        #[cfg(target_os = "macos")]
        if let Some(file) = &self.barrier
            && let Some(done) = ordered_sync(|way| unsafe { libc::fcntl(file.as_raw_fd(), way) })
        {
            return done;
        }
        self.file.write().unwrap().sync()
    }

    pub fn nsectors(&self) -> u64 {
        self.nsectors
    }

    pub fn image_id(&self) -> &[u8] {
        &self.image_id
    }

    fn build_device_id(disk_file: &File) -> result::Result<String, Error> {
        // This is how kvmtool does it.
        #[cfg(unix)]
        let device_id = {
            let blk_metadata = disk_file.metadata().map_err(Error::GetFileMetadata)?;
            format!(
                "{}{}{}",
                blk_metadata.st_dev(),
                blk_metadata.st_rdev(),
                blk_metadata.st_ino()
            )
        };
        #[cfg(target_os = "windows")]
        let device_id = {
            let mut info = MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::zeroed();
            let ret =
                unsafe { GetFileInformationByHandle(disk_file.as_raw_handle(), info.as_mut_ptr()) };
            if ret != 0 {
                let info = unsafe { info.assume_init() };
                format!(
                    "{}{}{}",
                    info.dwVolumeSerialNumber, info.nFileIndexHigh, info.nFileIndexLow
                )
            } else {
                return Err(Error::GetFileMetadata(io::Error::last_os_error()));
            }
        };
        Ok(device_id)
    }

    fn build_disk_image_id(disk_file: &File, block_id: &str) -> Vec<u8> {
        let mut default_id = vec![0; VIRTIO_BLK_ID_BYTES as usize];

        // The public libkrun disk API accepts a caller-provided block_id. Make
        // that the virtio-blk GET_ID value so Linux can expose it as
        // /sys/block/<dev>/serial. Fall back to the historical backing-file
        // derived id only for callers that pass an empty block_id.
        let disk_id = if block_id.is_empty() {
            match Self::build_device_id(disk_file) {
                Err(_) => {
                    warn!("Could not generate device id. We'll use a default.");
                    return default_id;
                }
                Ok(m) => m,
            }
        } else {
            block_id.to_string()
        };

        // The kernel only knows to read a maximum of VIRTIO_BLK_ID_BYTES.
        // This will also zero out any leftover bytes.
        let disk_id = disk_id.as_bytes();
        let bytes_to_copy = cmp::min(disk_id.len(), VIRTIO_BLK_ID_BYTES as usize);
        default_id[..bytes_to_copy].clone_from_slice(&disk_id[..bytes_to_copy]);
        default_id
    }

    pub fn cache_type(&self) -> CacheType {
        self.cache_type
    }
}

impl Drop for DiskProperties {
    fn drop(&mut self) {
        match self.cache_type {
            CacheType::Writeback => {
                // flush() first to force any cached data out.
                if let Err(e) = self.file.write().unwrap().flush() {
                    self.give_up(&e);
                }
                // Sync data out to physical media on host.
                if let Err(e) = self.file.write().unwrap().sync() {
                    self.give_up(&e);
                }
            }
            CacheType::Unsafe => {
                // This is a noop.
            }
        };
    }
}

#[derive(Copy, Clone, Debug, Default)]
#[repr(C, packed)]
struct VirtioBlkGeometry {
    cylinders: u16,
    heads: u8,
    sectors: u8,
}

#[derive(Copy, Clone, Debug, Default)]
#[repr(C, packed)]
struct VirtioBlkTopology {
    physical_block_exp: u8,
    alignment_offset: u8,
    min_io_size: u16,
    opt_io_size: u32,
}

#[derive(Copy, Clone, Debug, Default)]
#[repr(C, packed)]
struct VirtioBlkConfig {
    capacity: u64,
    size_max: u32,
    seg_max: u32,
    geometry: VirtioBlkGeometry,
    blk_size: u32,
    topology: VirtioBlkTopology,
    writeback: u8,
    unused0: u8,
    num_queues: u16,
    max_discard_sectors: u32,
    max_discard_seg: u32,
    discard_sector_alignment: u32,
    max_write_zeroes_sectors: u32,
    max_write_zeroes_seg: u32,
    write_zeroes_may_unmap: u8,
}

// Safe because it only has data and has no implicit padding.
unsafe impl ByteValued for VirtioBlkConfig {}

/// Virtio device for exposing block level read/write operations on a host file.
pub struct Block {
    // Host file and properties.
    disk: Option<DiskProperties>,
    pub(super) cache_type: CacheType,
    disk_image: Arc<RwLock<FormatAccess<Box<dyn DynStorage>>>>,
    disk_image_id: Vec<u8>,
    /// geckon: the guest may reset the device, but that doesn't bring the data back
    pub(super) broken: Arc<AtomicBool>,
    pub(super) keep: Arc<AtomicBool>,
    worker_thread: Option<JoinHandle<()>>,
    worker_stopfd: EventFd,
    parallel_reads: bool,
    read_pool_size: Option<NonZeroUsize>,
    #[cfg(target_os = "macos")]
    window: Option<super::window::Window>,
    #[cfg(target_os = "macos")]
    window_file: File,
    #[cfg(target_os = "macos")]
    aside: Option<Aside>,
    #[cfg(target_os = "macos")]
    relaxed_sync: bool,
    /// geckon: only raw images can do without the worker
    #[cfg(target_os = "macos")]
    raw: bool,
    #[cfg(target_os = "macos")]
    direct: Option<super::direct::Direct>,

    // Virtio fields.
    pub(crate) avail_features: u64,
    pub(crate) acked_features: u64,
    config: VirtioBlkConfig,

    // Transport related fields.
    pub(crate) device_state: DeviceState,

    // Implementation specific fields.
    pub(crate) id: String,
    pub(crate) partuuid: Option<String>,
}

impl Block {
    /// Create a new virtio block device that operates on the given file.
    ///
    /// The given file must be seekable and sizable.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: String,
        partuuid: Option<String>,
        cache_type: CacheType,
        disk_image_path: PathBuf,
        disk_image_format: DiskFormat,
        is_disk_read_only: bool,
        direct_io: bool,
        sync_mode: SyncMode,
        parallel_reads: bool,
        read_pool_size: Option<NonZeroUsize>,
    ) -> io::Result<Block> {
        let disk_image = OpenOptions::new()
            .read(true)
            .write(!is_disk_read_only)
            .open(&disk_image_path)?;

        let disk_image_id = DiskProperties::build_disk_image_id(&disk_image, &id);
        #[cfg(target_os = "macos")]
        let window_file = disk_image;
        #[cfg(target_os = "macos")]
        let aside = (!is_disk_read_only && sync_mode == SyncMode::Relaxed).then(|| Aside::new(&disk_image_path)).flatten();

        let file_opts = StorageOpenOptions::new()
            .write(!is_disk_read_only)
            .filename(disk_image_path)
            .direct(direct_io);

        #[cfg(target_os = "macos")]
        let file_opts = file_opts.relaxed_sync(sync_mode == SyncMode::Relaxed);
        let file = ImagoFile::open(file_opts)?;
        let discard_alignment = file.discard_align();

        let disk_image = match disk_image_format {
            DiskFormat::Qcow2 => {
                let mut qcow2 =
                    Qcow2::<Box<dyn DynStorage>, Arc<imago::FormatAccess<_>>>::open_image(
                        Box::new(file),
                        !is_disk_read_only,
                    )?;
                qcow2.open_implicit_dependencies()?;
                FormatAccess::new(qcow2)
            }
            DiskFormat::Raw => {
                let raw =
                    Raw::<Box<dyn DynStorage>>::open_image(Box::new(file), !is_disk_read_only)?;
                FormatAccess::new(raw)
            }
            DiskFormat::Vmdk => {
                let vmdk = Vmdk::<Box<dyn DynStorage>, Arc<imago::FormatAccess<_>>>::builder(
                    Box::new(file),
                )
                .open(PermissiveImplicitOpenGate::default())?;
                FormatAccess::new(vmdk)
            }
        };

        let disk_image = Arc::new(RwLock::new(disk_image));

        // geckon: the guest doesn't flush such a disk, so nor do we.
        let cache_type = if sync_mode == SyncMode::None { CacheType::Unsafe } else { cache_type };
        let disk_properties =
            DiskProperties::new(disk_image.clone(), disk_image_id.clone(), cache_type)?;

        let mut avail_features = (1u64 << VIRTIO_F_VERSION_1)
            | (1u64 << VIRTIO_BLK_F_SEG_MAX)
            | (1u64 << VIRTIO_BLK_F_DISCARD)
            | (1u64 << VIRTIO_BLK_F_WRITE_ZEROES)
            | (1u64 << VIRTIO_RING_F_EVENT_IDX);

        if sync_mode != SyncMode::None {
            avail_features |= 1u64 << VIRTIO_BLK_F_FLUSH;
        }

        if is_disk_read_only {
            avail_features |= 1u64 << VIRTIO_BLK_F_RO;
        };

        let config = VirtioBlkConfig {
            capacity: disk_properties.nsectors(),
            size_max: 0,
            // QUEUE_SIZE - 2
            seg_max: 254,
            max_discard_sectors: u32::MAX,
            max_discard_seg: 1,
            discard_sector_alignment: discard_alignment as u32 / 512,
            max_write_zeroes_sectors: u32::MAX,
            max_write_zeroes_seg: 1,
            write_zeroes_may_unmap: 1,
            ..Default::default()
        };

        #[cfg(target_os = "macos")]
        let raw = disk_image_format == DiskFormat::Raw && !direct_io;
        #[cfg(target_os = "macos")]
        let config = if raw {
            // Our driver means a flush before the write, see Job::barrier.
            avail_features |= 1u64 << VIRTIO_BLK_F_MQ | 1u64 << VIRTIO_BLK_F_BARRIER;
            VirtioBlkConfig {
                num_queues: super::DIRECT_QUEUES as u16,
                ..config
            }
        } else {
            config
        };

        Ok(Block {
            id,
            partuuid,
            config,
            disk: Some(disk_properties),
            cache_type,
            disk_image,
            disk_image_id,
            avail_features,
            acked_features: 0u64,
            device_state: DeviceState::Inactive,
            broken: Arc::default(),
            keep: Arc::default(),
            worker_thread: None,
            worker_stopfd: EventFd::new(EFD_NONBLOCK)?,
            parallel_reads,
            read_pool_size,
            #[cfg(target_os = "macos")]
            window: None,
            #[cfg(target_os = "macos")]
            window_file,
            #[cfg(target_os = "macos")]
            aside,
            #[cfg(target_os = "macos")]
            relaxed_sync: sync_mode == SyncMode::Relaxed,
            #[cfg(target_os = "macos")]
            raw,
            #[cfg(target_os = "macos")]
            direct: None,
        })
    }

    /// Provides the ID of this block device.
    pub fn id(&self) -> &String {
        &self.id
    }

    /// Provides the PARTUUID of this block device.
    pub fn partuuid(&self) -> Option<&String> {
        self.partuuid.as_ref()
    }

    /// Specifies if this block device is read only.
    pub fn is_read_only(&self) -> bool {
        self.avail_features & (1u64 << VIRTIO_BLK_F_RO) != 0
    }
}

impl VirtioDevice for Block {
    fn device_type(&self) -> u32 {
        TYPE_BLOCK
    }

    fn device_name(&self) -> &str {
        "block"
    }

    fn queue_config(&self) -> &[QueueConfig] {
        #[cfg(target_os = "macos")]
        if self.raw {
            return &super::DIRECT_QUEUE_CONFIG;
        }
        &QUEUE_CONFIG
    }

    fn config_len(&self) -> Option<u32> {
        Some(size_of::<VirtioBlkConfig>() as u32)
    }

    fn avail_features(&self) -> u64 {
        self.avail_features
    }

    fn acked_features(&self) -> u64 {
        self.acked_features
    }

    fn set_acked_features(&mut self, acked_features: u64) {
        self.acked_features = acked_features;
    }

    fn read_config(&self, offset: u64, mut data: &mut [u8]) {
        let config_slice = self.config.as_slice();
        let config_len = config_slice.len() as u64;
        if offset >= config_len {
            error!("Failed to read config space");
            return;
        }
        if let Some(end) = offset.checked_add(data.len() as u64) {
            // This write can't fail, offset and end are checked against config_len.
            data.write_all(&config_slice[offset as usize..cmp::min(end, config_len) as usize])
                .unwrap();
        }
    }

    fn write_config(&mut self, _offset: u64, _data: &[u8]) {
        error!("Guest attempted to write config");
    }

    fn is_activated(&self) -> bool {
        self.device_state.is_activated()
    }

    fn activate(
        &mut self,
        mem: GuestMemoryMmap,
        interrupt: InterruptTransport,
        queues: Vec<DeviceQueue>,
    ) -> ActivateResult {
        if self.worker_thread.is_some() {
            panic!("virtio_blk: worker thread already exists");
        }
        #[cfg(target_os = "macos")]
        if self.window.is_none() {
            let size = self.config.capacity * SECTOR_SIZE;
            self.window = super::window::Window::open(&self.window_file, size);
        }

        #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
        let mut disk = match self.disk.take() {
            Some(d) => d,
            None => DiskProperties::new(
                Arc::clone(&self.disk_image),
                self.disk_image_id.clone(),
                self.cache_type,
            )
            .map_err(|_| ActivateError::BadActivate)?,
        };
        disk.broken = self.broken.clone();
        disk.keep = self.keep.clone();
        #[cfg(target_os = "macos")]
        if self.relaxed_sync {
            disk.barrier = self.window_file.try_clone().ok();
        }

        #[cfg(target_os = "macos")]
        if self.raw {
            let window = self.window.as_ref().map(|window| window.view());
            let file = self.window_file.try_clone();
            let clone = |Aside { near, last }: &Aside| {
                let last = Last::new(last.file.try_clone().ok()?)?;
                Some(Aside { near: near.try_clone().ok()?, last })
            };
            let aside = self.aside.as_ref().and_then(clone);
            let direct = file.and_then(|file| {
                super::direct::Direct::new(queues, interrupt.clone(), mem.clone(), disk, file, window, aside)
            });
            self.direct = Some(direct.map_err(|e| {
                error!("cannot start block workers: {e}");
                ActivateError::BadActivate
            })?);
            self.device_state = DeviceState::Activated(mem, interrupt);
            return Ok(());
        }

        let [blk_q]: [_; NUM_QUEUES] = queues.try_into().map_err(|_| {
            error!("Cannot perform activate. Expected {} queue(s)", NUM_QUEUES);
            ActivateError::BadActivate
        })?;
        let worker = BlockWorker::new(
            blk_q,
            interrupt.clone(),
            mem.clone(),
            disk,
            self.worker_stopfd.try_clone().unwrap(),
            self.parallel_reads,
            self.read_pool_size,
        );
        self.worker_thread = Some(worker.run());

        self.device_state = DeviceState::Activated(mem, interrupt);
        Ok(())
    }

    #[cfg(target_os = "macos")]
    fn shm_region(&self) -> Option<&crate::virtio::VirtioShmRegion> {
        self.window.as_ref().map(|window| window.region())
    }

    #[cfg(target_os = "macos")]
    fn sync_queue(&self, queue_idx: u32) -> Option<Arc<dyn crate::BusWriteAction>> {
        self.direct.as_ref()?.action(queue_idx)
    }

    fn reset(&mut self) -> bool {
        #[cfg(target_os = "macos")]
        self.direct.take();
        if let Some(worker) = self.worker_thread.take() {
            let _ = self.worker_stopfd.write(1);
            if let Err(e) = worker.join() {
                error!("error waiting for worker thread: {e:?}");
            }
        }
        self.device_state = DeviceState::Inactive;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempfile;

    fn backing_file() -> File {
        let file = tempfile().expect("create backing file");
        file.set_len(SECTOR_SIZE).expect("size backing file");
        file
    }

    /// A file system without barriers gets F_FULLFSYNC, and only a failure that says "I don't know this" leads there.
    #[cfg(target_os = "macos")]
    #[test]
    fn flush_keeps_the_order_without_barriers() {
        use libc::{EINTR, EINVAL, EIO, ENOSPC, ENOTSUP, ENOTTY, F_BARRIERFSYNC, F_FULLFSYNC};
        let flush = |answers: &[i32]| {
            let mut asked = Vec::new();
            let result = ordered_sync(|way| {
                let error = answers[asked.len()];
                asked.push(way);
                unsafe { *libc::__error() = error };
                if error == 0 { 0 } else { -1 }
            });
            let result = result.map(|done| done.map_err(|e| e.raw_os_error().unwrap()));
            (asked, result)
        };
        assert_eq!(flush(&[0]), (vec![F_BARRIERFSYNC], Some(Ok(()))));
        assert_eq!(flush(&[EINTR, 0]), (vec![F_BARRIERFSYNC; 2], Some(Ok(()))));
        for unknown in [ENOTSUP, ENOTTY, EINVAL] {
            let both = vec![F_BARRIERFSYNC, F_FULLFSYNC];
            assert_eq!(flush(&[unknown, 0]), (both.clone(), Some(Ok(()))));
            assert_eq!(flush(&[unknown, EIO]), (both.clone(), Some(Err(EIO))));
            assert_eq!(flush(&[unknown, unknown]), (both, None));
        }
        for failure in [EIO, ENOSPC] {
            assert_eq!(flush(&[failure, 0]), (vec![F_BARRIERFSYNC], Some(Err(failure))));
        }
    }

    #[test]
    fn disk_image_id_prefers_supplied_block_id() {
        let image_id = DiskProperties::build_disk_image_id(&backing_file(), "workload-rootfs");

        assert_eq!(image_id.len(), VIRTIO_BLK_ID_BYTES as usize);
        assert_eq!(&image_id[..b"workload-rootfs".len()], b"workload-rootfs");
        assert!(
            image_id[b"workload-rootfs".len()..]
                .iter()
                .all(|byte| *byte == 0)
        );
    }

    #[test]
    fn disk_image_id_truncates_supplied_block_id_to_virtio_limit() {
        let long_id = "volume-name-that-is-longer-than-virtio-limit";

        let image_id = DiskProperties::build_disk_image_id(&backing_file(), long_id);

        assert_eq!(image_id.len(), VIRTIO_BLK_ID_BYTES as usize);
        assert_eq!(
            &image_id,
            &long_id.as_bytes()[..VIRTIO_BLK_ID_BYTES as usize]
        );
    }

    #[test]
    fn disk_image_id_accepts_empty_block_id() {
        let image_id = DiskProperties::build_disk_image_id(&backing_file(), "");

        assert_eq!(image_id.len(), VIRTIO_BLK_ID_BYTES as usize);
    }
}
