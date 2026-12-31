//! Windows ISO boot: expose the ISO file as a virtual read-only CD-ROM.
//!
//! Windows' `bootx64.efi` runs as a UEFI application. Vader installs a
//! `BlockIo` + `DiskIo` protocol backed by the ISO file's bytes on the NTFS
//! partition, describes it as an optical drive behind a synthetic SATA device
//! path, and lets the firmware's own partition and UDF drivers create the
//! El Torito and volume child handles. Vader then loads and starts the El
//! Torito `BOOTX64.EFI` from that mounted virtual CD, just like a firmware
//! boot manager would.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::ffi::c_void;
use core::mem::offset_of;
use core::ptr::addr_of_mut;

use uefi::boot::{self, LoadImageSource, OpenProtocolAttributes, OpenProtocolParams};
use uefi::fs::{FileSystem, PathBuf};
use uefi::proto::device_path::DevicePath;
use uefi::proto::media::fs::SimpleFileSystem;
use uefi::proto::BootPolicy;
use uefi::{CString16, Handle, Status};
use uefi_raw::protocol::block::{BlockIoMedia, BlockIoProtocol};
use uefi_raw::protocol::device_path::DevicePathProtocol;
use uefi_raw::protocol::disk::DiskIoProtocol;
use uefi_raw::Boolean;
use vader_iso::{IsoImage, ReadAt};

use crate::log::line;
use crate::volume::IsoSource;

/// Logical block size of the virtual CD-ROM.
const BLOCK_SIZE: u64 = 2048;
/// First byte of a `Media(CdRom)` device path node.
const CDROM_NODE_TYPE: u8 = 0x04;
/// Subtype of a `Media(CdRom)` device path node.
const CDROM_NODE_SUBTYPE: u8 = 0x02;
/// Size of a `Media(CdRom)` device path node, including its header.
const CDROM_NODE_LEN: usize = 24;
/// Hardware device path prefix of the virtual drive.
///
/// The drive looks like a SATA optical drive behind a PCI bridge. The prefix
/// must not include a `Media(CdRom)` node: the firmware's partition driver
/// appends those itself when it discovers the El Torito and volume children,
/// exactly as it does for a real CD-ROM. Windows Boot Manager expects that
/// layout and returns `EFI_NO_MAPPING` when given a nested CD-ROM node.
const DEVICE_PATH_PREFIX: [u8; 28] = [
    // ACPI(PNP0A03, 0)
    0x02, 0x01, 0x0c, 0x00, 0xd0, 0x41, 0x03, 0x0a, 0x00, 0x00, 0x00, 0x00,
    // Pci(0x1f, 0x2)
    0x01, 0x01, 0x06, 0x00, 0x02, 0x1f, // Sata(5, 0xffff, 0)
    0x03, 0x12, 0x0a, 0x00, 0x05, 0x00, 0xff, 0xff, 0x00, 0x00,
];
/// Device path of the Windows UEFI boot loader on the ISO.
const WINDOWS_BOOT_LOADER: &str = "\\EFI\\BOOT\\BOOTX64.EFI";
/// Configuration file on the ESP read by the WinPE helper.
const WINPE_CONFIG_PATH: &str = "\\EFI\\VADER\\winpe.cfg";

/// A byte range replaced by custom data while serving the ISO image.
#[derive(Clone)]
pub struct OverlayPatch {
    /// Byte offset from the start of the ISO file.
    pub offset: u64,
    /// Replacement bytes for this range.
    pub data: Vec<u8>,
}

/// Mutable state behind the block protocols.
struct CdState {
    source: IsoSource,
    /// Logical ISO size in bytes.
    size: u64,
    /// Optional replacements for bytes of the ISO (used for patched WIMs).
    patches: Vec<OverlayPatch>,
}

impl CdState {
    fn read(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), ()> {
        if buf.is_empty() {
            return Ok(());
        }
        let size = self.size;
        let total_end = offset.checked_add(buf.len() as u64).ok_or(())?;
        if offset >= size {
            buf.fill(0);
            return Ok(());
        }
        let available = (size - offset).min(buf.len() as u64) as usize;
        self.source
            .read_at(offset, &mut buf[..available])
            .map_err(|_| ())?;
        if available < buf.len() {
            buf[available..].fill(0);
        }
        for patch in &self.patches {
            let patch_start = patch.offset;
            let patch_end = patch.offset + patch.data.len() as u64;
            let from = patch_start.max(offset);
            let to = patch_end.min(total_end);
            if from >= to {
                continue;
            }
            let src_start = (from - patch_start) as usize;
            let dst_start = (from - offset) as usize;
            let len = (to - from) as usize;
            buf[dst_start..dst_start + len]
                .copy_from_slice(&patch.data[src_start..src_start + len]);
        }
        Ok(())
    }
}

/// Layout of the leaked virtual CD object. `block_io` must stay first so the
/// `BlockIoProtocol` pointer doubles as the object pointer.
#[repr(C)]
struct VirtualCd {
    block_io: BlockIoProtocol,
    disk_io: DiskIoProtocol,
    media: BlockIoMedia,
    device_path: [u8; DEVICE_PATH_PREFIX.len() + 4],
    state: UnsafeCell<CdState>,
}

/// Services of one virtual CD-ROM handle.
struct VirtualCdHandle {
    context: *mut VirtualCd,
    handle: Handle,
}

unsafe extern "efiapi" fn block_reset(
    _this: *mut BlockIoProtocol,
    _extended_verification: Boolean,
) -> Status {
    Status::SUCCESS
}

unsafe extern "efiapi" fn block_read(
    this: *const BlockIoProtocol,
    media_id: u32,
    lba: u64,
    buffer_size: usize,
    buffer: *mut c_void,
) -> Status {
    if this.is_null() || buffer.is_null() {
        return Status::INVALID_PARAMETER;
    }
    // SAFETY: `this` is a live VirtualCd block protocol.
    let cd = unsafe { &*(this as *const VirtualCd) };
    if media_id != cd.media.media_id {
        return Status::MEDIA_CHANGED;
    }
    if buffer_size == 0 || buffer_size as u64 % BLOCK_SIZE != 0 {
        return Status::INVALID_PARAMETER;
    }
    let blocks = buffer_size as u64 / BLOCK_SIZE;
    let end = match lba.checked_add(blocks) {
        Some(end) => end,
        None => return Status::INVALID_PARAMETER,
    };
    if end > cd.media.last_block + 1 {
        return Status::INVALID_PARAMETER;
    }
    let offset = lba * BLOCK_SIZE;
    // SAFETY: the firmware supplies a valid buffer of `buffer_size` bytes.
    let target = unsafe { core::slice::from_raw_parts_mut(buffer.cast::<u8>(), buffer_size) };
    // SAFETY: `this` points into a leaked VirtualCd; calls are serialized.
    let vc = this as *mut VirtualCd;
    let state = unsafe { &mut *(*vc).state.get() };
    match state.read(offset, target) {
        Ok(()) => Status::SUCCESS,
        Err(()) => Status::DEVICE_ERROR,
    }
}

unsafe extern "efiapi" fn block_write(
    _this: *mut BlockIoProtocol,
    _media_id: u32,
    _lba: u64,
    _buffer_size: usize,
    _buffer: *const c_void,
) -> Status {
    Status::WRITE_PROTECTED
}

unsafe extern "efiapi" fn block_flush(_this: *mut BlockIoProtocol) -> Status {
    Status::SUCCESS
}

unsafe extern "efiapi" fn disk_read(
    this: *const DiskIoProtocol,
    media_id: u32,
    offset: u64,
    buffer_size: usize,
    buffer: *mut c_void,
) -> Status {
    if this.is_null() || buffer.is_null() {
        return Status::INVALID_PARAMETER;
    }
    // SAFETY: `this` points at the `disk_io` field of a leaked VirtualCd.
    let cd =
        unsafe { &*((this as *const u8).sub(offset_of!(VirtualCd, disk_io)) as *const VirtualCd) };
    if media_id != cd.media.media_id {
        return Status::MEDIA_CHANGED;
    }
    let end = match offset.checked_add(buffer_size as u64) {
        Some(end) => end,
        None => return Status::INVALID_PARAMETER,
    };
    if end > (cd.media.last_block + 1) * BLOCK_SIZE {
        return Status::INVALID_PARAMETER;
    }
    // SAFETY: the firmware supplies a valid buffer of `buffer_size` bytes.
    let target = unsafe { core::slice::from_raw_parts_mut(buffer.cast::<u8>(), buffer_size) };
    // SAFETY: `this` points into a leaked VirtualCd; calls are serialized.
    let vc = (this as *const u8).sub(offset_of!(VirtualCd, disk_io)) as *mut VirtualCd;
    let state = unsafe { &mut *(*vc).state.get() };
    match state.read(offset, target) {
        Ok(()) => Status::SUCCESS,
        Err(()) => Status::DEVICE_ERROR,
    }
}

unsafe extern "efiapi" fn disk_write(
    _this: *mut DiskIoProtocol,
    _media_id: u32,
    _offset: u64,
    _buffer_size: usize,
    _buffer: *const c_void,
) -> Status {
    Status::WRITE_PROTECTED
}

impl VirtualCd {
    fn device_path() -> [u8; DEVICE_PATH_PREFIX.len() + 4] {
        let mut path = [0u8; DEVICE_PATH_PREFIX.len() + 4];
        path[..DEVICE_PATH_PREFIX.len()].copy_from_slice(&DEVICE_PATH_PREFIX);
        let end = DEVICE_PATH_PREFIX.len();
        path[end..end + 4].copy_from_slice(&[0x7f, 0xff, 0x04, 0x00]);
        path
    }
}

/// Install a virtual CD-ROM backed by `source` and connect firmware drivers.
///
/// `patches` optionally replace byte ranges of the ISO (for a patched
/// `boot.wim`). The returned object owns the leaked protocol state for the
/// rest of the firmware session.
fn install_virtual_cd(
    source: IsoSource,
    patches: Vec<OverlayPatch>,
) -> Result<VirtualCdHandle, String> {
    let size = source.size();
    if size < BLOCK_SIZE {
        return Err(String::from("The ISO image is too small"));
    }
    let blocks = (size + BLOCK_SIZE - 1) / BLOCK_SIZE;
    let last_block = blocks - 1;
    let state = CdState {
        source,
        size,
        patches,
    };
    let cd = Box::new(VirtualCd {
        block_io: BlockIoProtocol {
            revision: BlockIoProtocol::REVISION,
            media: core::ptr::null_mut(),
            reset: block_reset,
            read_blocks: block_read,
            write_blocks: block_write,
            flush_blocks: block_flush,
        },
        disk_io: DiskIoProtocol {
            revision: DiskIoProtocol::REVISION,
            read_disk: disk_read,
            write_disk: disk_write,
        },
        media: BlockIoMedia {
            media_id: 0x5644_0001,
            removable_media: Boolean::TRUE,
            media_present: Boolean::TRUE,
            logical_partition: Boolean::FALSE,
            read_only: Boolean::TRUE,
            write_caching: Boolean::FALSE,
            block_size: BLOCK_SIZE as u32,
            io_align: 0,
            last_block,
            lowest_aligned_lba: 0,
            logical_blocks_per_physical_block: 1,
            optimal_transfer_length_granularity: 0,
        },
        device_path: VirtualCd::device_path(),
        state: UnsafeCell::new(state),
    });
    let context = Box::into_raw(cd);
    // SAFETY: the boxed object stays alive forever; point the media field at
    // the media struct embedded at a stable address.
    unsafe {
        (*context).block_io.media = core::ptr::addr_of_mut!((*context).media);
    }

    let dp_ptr = unsafe { addr_of_mut!((*context).device_path).cast::<c_void>() };
    // SAFETY: the device path lives in the leaked object.
    let handle =
        unsafe { boot::install_protocol_interface(None, &DevicePathProtocol::GUID, dp_ptr) }
            .map_err(|err| format!("Cannot create the virtual CD handle: {err:?}"))?;

    let block_ptr = unsafe { addr_of_mut!((*context).block_io).cast::<c_void>() };
    // SAFETY: the BlockIO protocol lives in the leaked object.
    if let Err(err) =
        unsafe { boot::install_protocol_interface(Some(handle), &BlockIoProtocol::GUID, block_ptr) }
    {
        return Err(format!(
            "Cannot install the virtual BlockIO protocol: {err:?}"
        ));
    }

    let disk_ptr = unsafe { addr_of_mut!((*context).disk_io).cast::<c_void>() };
    // SAFETY: the DiskIO protocol lives in the leaked object.
    if let Err(err) =
        unsafe { boot::install_protocol_interface(Some(handle), &DiskIoProtocol::GUID, disk_ptr) }
    {
        return Err(format!(
            "Cannot install the virtual DiskIO protocol: {err:?}"
        ));
    }

    if let Err(err) = boot::connect_controller(handle, &[], None, true) {
        line(&format!("win: ConnectController: {err:?}"));
    }
    Ok(VirtualCdHandle { context, handle })
}

/// Device path bytes of `handle`, if it exposes a device path protocol.
fn device_path_bytes(handle: Handle) -> Option<Vec<u8>> {
    // SAFETY: opening the read-only device path protocol in shared mode.
    let dp = unsafe {
        boot::open_protocol::<DevicePath>(
            OpenProtocolParams {
                handle,
                agent: boot::image_handle(),
                controller: None,
            },
            OpenProtocolAttributes::GetProtocol,
        )
    }
    .ok()?;
    Some(dp.as_bytes().to_vec())
}

/// Return the boot loader path that exists on the filesystem `handle`.
///
/// FAT images are case-insensitive, but the firmware's UDF driver is not, so
/// the lowercase Windows Boot Manager path is checked as a fallback.
fn boot_loader_path(handle: Handle) -> Option<&'static str> {
    let proto = boot::open_protocol_exclusive::<SimpleFileSystem>(handle).ok()?;
    let mut fs = FileSystem::new(proto);
    for candidate in [WINDOWS_BOOT_LOADER, "\\efi\\boot\\bootx64.efi"] {
        let Ok(path) = CString16::try_from(candidate) else {
            continue;
        };
        let path = PathBuf::from(path);
        if let Ok(true) = fs.try_exists(&path) {
            return Some(candidate);
        }
    }
    None
}

/// Filesystems created by the firmware for the virtual CD.
struct BootFilesystem {
    path: Vec<u8>,
    loader: &'static str,
    eltorito_start_lba: Option<u64>,
    outer_handles: Vec<Handle>,
}

/// Locate the El Torito filesystem created by the firmware for our virtual CD.
///
/// The El Torito child (`CDROM(...)`) is preferred; the outer volume is used
/// to read the no-prompt El Torito image that Windows ISOs ship alongside the
/// prompting one.
fn find_boot_filesystem(cd: &VirtualCdHandle) -> Result<BootFilesystem, String> {
    // SAFETY: the context is a leaked VirtualCd.
    let parent_node = unsafe { (*(cd.context as *const VirtualCd)).device_path };
    const PREFIX_LEN: usize = DEVICE_PATH_PREFIX.len();
    let prefix = &parent_node[..PREFIX_LEN];
    let handles = boot::find_handles::<SimpleFileSystem>()
        .map_err(|err| format!("Cannot enumerate filesystems: {err:?}"))?;
    let mut eltorito: Option<BootFilesystem> = None;
    let mut outer_handles = Vec::new();
    let mut fallback: Option<(Vec<u8>, &'static str)> = None;
    for handle in handles {
        if handle == cd.handle {
            continue;
        }
        let Some(path) = device_path_bytes(handle) else {
            continue;
        };
        if path.len() < PREFIX_LEN || &path[..PREFIX_LEN] != prefix {
            continue;
        }
        // A child handle created for an El Torito image has a CdRom node
        // right after the hardware prefix; its start LBA follows BootEntry.
        let cdrom_start = if path.len() >= PREFIX_LEN + CDROM_NODE_LEN
            && path[PREFIX_LEN] == CDROM_NODE_TYPE
            && path[PREFIX_LEN + 1] == CDROM_NODE_SUBTYPE
        {
            let mut bytes = [0u8; 8];
            bytes.copy_from_slice(&path[PREFIX_LEN + 8..PREFIX_LEN + 16]);
            Some(u64::from_le_bytes(bytes))
        } else {
            None
        };
        if cdrom_start.is_some() {
            if eltorito.is_none() {
                if let Some(loader) = boot_loader_path(handle) {
                    eltorito = Some(BootFilesystem {
                        path,
                        loader,
                        eltorito_start_lba: cdrom_start,
                        outer_handles: Vec::new(),
                    });
                }
            }
        } else {
            outer_handles.push(handle);
            if fallback.is_none() {
                if let Some(loader) = boot_loader_path(handle) {
                    fallback = Some((path, loader));
                }
            }
        }
    }
    if let Some(mut fs) = eltorito {
        fs.outer_handles = outer_handles;
        return Ok(fs);
    }
    fallback
        .map(|(path, loader)| BootFilesystem {
            path,
            loader,
            eltorito_start_lba: None,
            outer_handles,
        })
        .ok_or_else(|| String::from("The virtual CD filesystem did not appear"))
}

/// Read `efisys_noprompt.bin` from the ISO's outer filesystem, if present.
///
/// Windows ISOs include a second El Torito FAT image whose `BOOTX64.EFI`
/// skips the "Press any key to boot from CD or DVD" prompt. Serving it in
/// place of the prompting image lets Windows start unattended.
fn read_noprompt_image(handles: &[Handle]) -> Option<Vec<u8>> {
    for &handle in handles {
        let Ok(proto) = boot::open_protocol_exclusive::<SimpleFileSystem>(handle) else {
            continue;
        };
        let mut fs = FileSystem::new(proto);
        for candidate in [
            "\\efi\\microsoft\\boot\\efisys_noprompt.bin",
            "\\EFI\\Microsoft\\Boot\\efisys_noprompt.bin",
        ] {
            let Ok(path) = CString16::try_from(candidate) else {
                continue;
            };
            let path = PathBuf::from(path);
            if let Ok(data) = fs.read(&path) {
                if data.len() >= 4096 && data.len() as u64 % BLOCK_SIZE == 0 {
                    return Some(data);
                }
            }
        }
    }
    None
}

impl VirtualCdHandle {
    /// Add a byte-range patch to the ISO served by this virtual drive.
    fn add_patch(&self, offset: u64, data: Vec<u8>) {
        // SAFETY: the leaked object lives for the firmware session and the
        // virtual drive is not being read while this is called.
        let state = unsafe { &mut *(*self.context).state.get() };
        state.patches.push(OverlayPatch { offset, data });
    }
}

/// Append a `FilePath` node and the end node to a device path.
fn build_file_path(device_path: &[u8], file: &str) -> Result<Vec<u8>, String> {
    if device_path.len() < 4 {
        return Err(String::from("The virtual CD device path is empty"));
    }
    // Drop the trailing End Entire node and append a FilePath node + End.
    let mut path = Vec::with_capacity(device_path.len() + 64);
    path.extend_from_slice(&device_path[..device_path.len() - 4]);
    let units: Vec<u16> = file.encode_utf16().collect();
    let node_len = 4 + (units.len() + 1) * 2;
    let node_len = u16::try_from(node_len).map_err(|_| String::from("File path too long"))?;
    path.push(0x04); // Media device path
    path.push(0x04); // File path media subtype
    path.extend_from_slice(&node_len.to_le_bytes());
    for unit in units {
        path.extend_from_slice(&unit.to_le_bytes());
    }
    path.extend_from_slice(&[0, 0]); // NUL terminator
    path.extend_from_slice(&[0x7f, 0xff, 0x04, 0x00]); // End Entire
    Ok(path)
}

/// Store the selected ISO file name on the ESP for the WinPE helper.
fn write_winpe_config(iso_name: &str) -> Result<(), String> {
    let content = format!("{iso_name}\n");
    crate::esp::write_file(WINPE_CONFIG_PATH, content.as_bytes())
}

/// Boot a bootable UEFI ISO through the virtual read-only CD-ROM.
///
/// `tag` prefixes diagnostic lines and `os_name` names the target in user
/// visible errors. Windows additionally writes its WinPE helper config and
/// replaces the prompting El Torito image with `efisys_noprompt.bin`.
fn boot_virtual_cd(
    source: IsoSource,
    iso_name: &str,
    patches: Vec<OverlayPatch>,
    tag: &str,
    os_name: &str,
    windows: bool,
) -> Result<(), String> {
    let source_bytes = source.size();
    let patch_count = patches.len();
    line(&format!(
        "{tag}: preparing virtual CD for {iso_name} ({source_bytes} bytes, {patch_count} patch(es))"
    ));
    let cd = install_virtual_cd(source, patches)?;
    line(&format!("{tag}: virtual CD installed"));
    let mut fs = find_boot_filesystem(&cd)?;
    line(&format!(
        "{tag}: boot filesystem ready (loader {}, eltorito LBA {:?}, {} outer handle(s))",
        fs.loader,
        fs.eltorito_start_lba,
        fs.outer_handles.len()
    ));
    if windows {
        if let Some(start_lba) = fs.eltorito_start_lba {
            if let Some(image) = read_noprompt_image(&fs.outer_handles) {
                let image_len = image.len();
                line(&format!(
                    "{tag}: applying efisys_noprompt.bin ({image_len} bytes) at LBA {start_lba}"
                ));
                cd.add_patch(start_lba * BLOCK_SIZE, image);
                // Reconnect the controller so the firmware's El Torito and FAT
                // drivers reread the replaced boot image and drop cached sectors.
                let _ = boot::disconnect_controller(cd.handle, None, None);
                if let Err(err) = boot::connect_controller(cd.handle, &[], None, true) {
                    return Err(format!("Cannot mount the virtual CD-ROM: {err:?}"));
                }
                line(&format!(
                    "{tag}: virtual CD reconnected after noprompt patch"
                ));
                fs = find_boot_filesystem(&cd)?;
                line(&format!(
                    "{tag}: boot filesystem reloaded (loader {})",
                    fs.loader
                ));
            } else {
                line(&format!(
                    "{tag}: efisys_noprompt.bin not found, keeping default boot image"
                ));
            }
        }
    }
    let full_path = build_file_path(&fs.path, fs.loader)?;
    let device_path: &DevicePath = full_path
        .as_slice()
        .try_into()
        .map_err(|_| format!("Invalid {os_name} boot device path"))?;
    line(&format!(
        "{tag}: loading {os_name} boot loader {}",
        fs.loader
    ));

    let image = boot::load_image(
        boot::image_handle(),
        LoadImageSource::FromDevicePath {
            device_path,
            boot_policy: BootPolicy::ExactMatch,
        },
    )
    .map_err(|err| format!("Firmware rejected the {os_name} boot loader: {err:?}"))?;
    line(&format!("{tag}: starting {os_name} boot loader"));
    match boot::start_image(image) {
        Ok(()) => Err(format!("{os_name} boot loader returned without booting")),
        Err(err) => {
            let _ = boot::unload_image(image);
            Err(format!("{os_name} boot loader failed to start: {err:?}"))
        }
    }
}

/// Boot a Windows ISO from a virtual read-only CD-ROM.
///
/// On success this never returns normally: Windows `bootmgr`/WinPE takes over.
pub fn boot_windows(
    source: IsoSource,
    iso_name: &str,
    patches: Vec<OverlayPatch>,
) -> Result<(), String> {
    write_winpe_config(iso_name)?;
    line(&format!("winpe: wrote {iso_name} to {WINPE_CONFIG_PATH}"));
    boot_virtual_cd(source, iso_name, patches, "win", "Windows", true)
}

/// Build the in-memory ISO patches needed to boot FreeBSD from a virtual CD.
///
/// FreeBSD's loader can install a preloaded `md(4)` image as the root disk.
/// Vader adds a synthetic `/v` file at the ISO root that points at the whole
/// ISO image, then points `/boot/loader.conf` at that file and asks the kernel
/// to mount it as `cd9660:/dev/md0`. This keeps the ISO itself untouched on
/// the NTFS volume while giving the FreeBSD kernel a block device it can read.
pub fn freebsd_patches<R: ReadAt>(
    image: &mut IsoImage<R>,
    image_size: u64,
) -> Result<Vec<OverlayPatch>, String> {
    let image_size =
        u32::try_from(image_size).map_err(|_| String::from("FreeBSD ISO is larger than 4 GiB"))?;
    let alias = image
        .root_alias_patch(b"V.ISO;1", b"v", 0, image_size)
        .map_err(|err| format!("Cannot add the FreeBSD memory-disk alias: {err:?}"))?;
    let mut patches = vec![OverlayPatch {
        offset: alias.offset,
        data: alias.data,
    }];

    let conf = image
        .lookup("/boot/loader.conf")
        .map_err(|err| format!("Cannot read /boot/loader.conf: {err:?}"))?
        .ok_or_else(|| String::from("FreeBSD ISO has no /boot/loader.conf"))?;
    if conf.is_dir {
        return Err(String::from("/boot/loader.conf is a directory"));
    }
    if conf.extents.len() != 1 || conf.size > conf.extents[0].len as u64 {
        return Err(String::from("/boot/loader.conf is not contiguous"));
    }
    let conf_len =
        usize::try_from(conf.size).map_err(|_| String::from("/boot/loader.conf is too large"))?;
    let mut content = Vec::from(
        &b"mdroot_load=\"YES\"\nmdroot_type=\"md_image\"\nmdroot_name=\"/v\"\nvfs.root.mountfrom=\"cd9660:/dev/md0\"\n"[..],
    );
    if content.len() > conf_len {
        return Err(format!(
            "/boot/loader.conf is too small ({} bytes, need {} bytes)",
            conf_len,
            content.len()
        ));
    }
    content.resize(conf_len, b'\n');
    patches.push(OverlayPatch {
        offset: u64::from(conf.extents[0].lba) * vader_iso::LOGICAL_BLOCK_SIZE,
        data: content,
    });
    Ok(patches)
}

/// Boot FreeBSD install media from a virtual read-only CD-ROM.
///
/// The El Torito UEFI image (`boot1.efi`) locates `/boot/loader.efi` and the
/// kernel on the ISO filesystem exposed by the virtual drive. `patches` add a
/// synthetic root file that points at the whole ISO and configure the loader
/// to preload it as the root `md(4)` device.
pub fn boot_freebsd(
    source: IsoSource,
    iso_name: &str,
    patches: Vec<OverlayPatch>,
) -> Result<(), String> {
    boot_virtual_cd(source, iso_name, patches, "freebsd", "FreeBSD", false)
}
