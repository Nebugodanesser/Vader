//! UEFI Linux boot engine.
//!
//! Loads a kernel and initrd out of an ISO file stored on the NTFS data
//! partition, appends Vader's injected setup archive to the initrd, exposes
//! the initrd to the Linux EFI stub through `EFI_LOAD_FILE2_PROTOCOL`, and
//! starts the kernel with a UTF-16 command line.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::ffi::c_void;
use core::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};

use uefi::boot::{self, LoadImageSource};
use uefi::proto::loaded_image::LoadedImage;
use uefi::{Guid, Status};
use vader_boot::cpio;
use vader_boot::dm;
use vader_boot::profile::{self, InjectedFile, ProfileContext};
use vader_iso::IsoImage;
use vader_ntfs::Ntfs;

use crate::log;
use crate::volume::{FoundIso, IsoSource, UefiBlockDevice};
use crate::win;

/// `EFI_DEVICE_PATH_PROTOCOL` GUID.
const DEVICE_PATH_GUID: Guid = Guid::parse_or_panic("09576e91-6d3f-11d2-8e39-00a0c969723b");
/// `EFI_LOAD_FILE2_PROTOCOL` GUID.
const LOAD_FILE2_GUID: Guid = Guid::parse_or_panic("4006c0c1-fcb3-403e-996d-4a6c8724e06d");

/// Vendor media device path node for `LINUX_EFI_INITRD_MEDIA_GUID`
/// (`5568e427-68fc-4f3d-ac74-ca555231cc68`) followed by an End Entire node.
/// The Linux EFI stub locates the initrd through this device path.
#[repr(C, align(4))]
struct InitrdDevicePath([u8; 24]);

static INITRD_DEVICE_PATH: InitrdDevicePath = InitrdDevicePath([
    0x04, 0x03, 0x14, 0x00, // Media device path, vendor subtype, length 20
    0x27, 0xe4, 0x68, 0x55, 0xfc, 0x68, 0x3d, 0x4f, 0xac, 0x74, 0xca, 0x55, 0x52, 0x31, 0xcc,
    0x68, // LINUX_EFI_INITRD_MEDIA_GUID
    0x7f, 0xff, 0x04, 0x00, // End Entire device path node
]);

#[repr(C)]
struct LoadFile2 {
    load_file: unsafe extern "efiapi" fn(
        this: *mut LoadFile2,
        file_path: *const c_void,
        boot_policy: u8,
        buffer_size: *mut usize,
        buffer: *mut c_void,
    ) -> Status,
}

static LOAD_FILE2: LoadFile2 = LoadFile2 {
    load_file: load_file2,
};

static INITRD_PTR: AtomicPtr<u8> = AtomicPtr::new(core::ptr::null_mut());
static INITRD_LEN: AtomicUsize = AtomicUsize::new(0);

unsafe extern "efiapi" fn load_file2(
    _this: *mut LoadFile2,
    _file_path: *const c_void,
    boot_policy: u8,
    buffer_size: *mut usize,
    buffer: *mut c_void,
) -> Status {
    if boot_policy != 0 {
        return Status::UNSUPPORTED;
    }
    if buffer_size.is_null() {
        return Status::INVALID_PARAMETER;
    }
    let ptr = INITRD_PTR.load(Ordering::SeqCst);
    let len = INITRD_LEN.load(Ordering::SeqCst);
    if ptr.is_null() {
        return Status::DEVICE_ERROR;
    }
    // SAFETY: buffer_size is non-null and checked by the caller (Linux stub).
    let capacity = unsafe { *buffer_size };
    if buffer.is_null() || capacity < len {
        // SAFETY: buffer_size is a valid out-pointer.
        unsafe { *buffer_size = len };
        return Status::BUFFER_TOO_SMALL;
    }
    // SAFETY: buffer has room for `len` bytes per the check above and does
    // not overlap the initrd buffer, which was allocated separately.
    unsafe {
        core::ptr::copy_nonoverlapping(ptr, buffer.cast::<u8>(), len);
        *buffer_size = len;
    }
    Status::SUCCESS
}

/// Boot the ISO described by `iso` (found on an NTFS volume).
///
/// On success this never returns: the Linux kernel takes over the machine.
/// Any error is returned as a short message for the picker to display and is
/// also recorded in the persistent boot log.
pub fn boot_iso(iso: &FoundIso) -> Result<(), String> {
    log::line(&format!("boot: selected {} ({} bytes)", iso.name, iso.size));
    let result = boot_iso_inner(iso);
    if let Err(err) = &result {
        log::line(&format!("boot: failed: {err}"));
    }
    result
}

fn family_name(family: profile::Family) -> &'static str {
    match family {
        profile::Family::Casper => "casper",
        profile::Family::DracutLive => "dracut-live",
        profile::Family::Archiso => "archiso",
        profile::Family::Anaconda => "anaconda",
        profile::Family::Debian => "debian",
        profile::Family::Kali => "kali",
        profile::Family::Proxmox => "proxmox",
        profile::Family::DebianLive => "debian-live",
        profile::Family::Alpine => "alpine",
        profile::Family::Guess => "guess",
    }
}

fn boot_iso_inner(iso: &FoundIso) -> Result<(), String> {
    let device = UefiBlockDevice::open(iso.volume)
        .ok_or_else(|| String::from("The NTFS volume is no longer available"))?;
    let mut ntfs =
        Ntfs::open(device).map_err(|err| format!("Cannot open the NTFS volume: {err:?}"))?;
    log::line(&format!(
        "ntfs: volume serial {:016X}, cluster {} bytes, MFT record {} bytes",
        ntfs.volume_serial(),
        ntfs.cluster_size(),
        ntfs.mft_record_size()
    ));
    let file = ntfs
        .open_file(iso.record)
        .map_err(|err| format!("Cannot open the ISO file: {err:?}"))?;
    let extents = file
        .data_extents()
        .map_err(|err| format!("Cannot map the ISO file: {err:?}"))?;

    let uuid = dm::uuid_for_serial(ntfs.volume_serial());
    let target = format!("/dev/disk/by-uuid/{uuid}");
    let table_lines = dm::table(&extents, &target)
        .map_err(|err| format!("Cannot build a device-mapper table: {err:?}"))?;
    let mut table = String::new();
    for (index, line) in table_lines.iter().enumerate() {
        if index > 0 {
            table.push('\n');
        }
        table.push_str(line);
    }
    log::line(&format!(
        "dm: {} NTFS extent(s) -> {} ({} table line(s))",
        extents.len(),
        target,
        table_lines.len()
    ));

    let reader = IsoSource::new(ntfs, file);
    let mut image =
        IsoImage::open(reader).map_err(|err| format!("Cannot read the ISO filesystem: {err:?}"))?;
    log::line(&format!(
        "iso: label '{}', RockRidge={}, Joliet={}, UDF={}",
        image.volume_label(),
        image.has_rock_ridge(),
        image.has_joliet(),
        image.has_udf()
    ));

    // Windows media store their filesystem in UDF and carry only a minimal
    // ISO 9660 descriptor, so Vader's ISO reader sees an empty root for them.
    // Boot them through a virtual read-only CD-ROM. Linux ISOs also ship
    // `/efi/boot/bootx64.efi`, so that file must not be used to detect Windows.
    if image.has_udf() && !image.has_rock_ridge() && !image.has_joliet() {
        let source = image.into_inner();
        log::line("boot: UDF Windows media detected, using virtual CD-ROM");
        return win::boot_windows(source, &iso.name, Vec::new());
    }

    // FreeBSD install media boot their UEFI El Torito image, which in turn
    // finds /boot/loader.efi and the kernel on the ISO filesystem. Expose the
    // ISO as a virtual CD-ROM just like Windows media.
    let freebsd_loader = image
        .lookup("/boot/loader.efi")
        .map_err(|err| format!("Cannot read the ISO filesystem: {err:?}"))?
        .is_some();
    let freebsd_kernel = image
        .lookup("/boot/kernel/kernel")
        .map_err(|err| format!("Cannot read the ISO filesystem: {err:?}"))?
        .is_some();
    if freebsd_loader && freebsd_kernel {
        let patches = win::freebsd_patches(&mut image, iso.size)?;
        let source = image.into_inner();
        log::line("boot: FreeBSD media detected, using virtual CD-ROM with ramdisk root");
        return win::boot_freebsd(source, &iso.name, patches);
    }

    let context = ProfileContext {
        ntfs_uuid: &uuid,
        dm_table: &table,
        iso_name: &iso.name,
    };
    let plan = profile::plan(&mut image, &context)
        .map_err(|err| format!("Cannot boot this ISO: {err:?}"))?;
    log::line(&format!(
        "profile: {}, kernel {}, initrd {}",
        family_name(plan.family),
        plan.kernel,
        plan.initrd
    ));
    log::line(&format!("cmdline: {}", plan.cmdline));

    let kernel_entry = image
        .lookup(&plan.kernel)
        .map_err(|err| format!("Cannot read the kernel: {err:?}"))?
        .ok_or_else(|| format!("Kernel not found in the ISO: {}", plan.kernel))?;
    let kernel = image
        .read_file(&kernel_entry)
        .map_err(|err| format!("Cannot load the kernel: {err:?}"))?;
    let initrd_entry = image
        .lookup(&plan.initrd)
        .map_err(|err| format!("Cannot read the initrd: {err:?}"))?
        .ok_or_else(|| format!("Initrd not found in the ISO: {}", plan.initrd))?;
    let mut initrd = image
        .read_file(&initrd_entry)
        .map_err(|err| format!("Cannot load the initrd: {err:?}"))?;
    drop(image);
    log::line(&format!("kernel: loaded {} bytes", kernel.len()));

    let entries: Vec<cpio::Entry> = plan.files.iter().map(injected_entry).collect();
    let archive = cpio::build(&entries);
    let initrd_bytes = initrd.len();
    cpio::append_to_initrd(&mut initrd, &archive);
    log::line(&format!(
        "initrd: loaded {initrd_bytes} bytes, appended {} bytes cpio ({} entries)",
        archive.len(),
        entries.len()
    ));

    // The initrd must stay alive until the kernel has copied it; leaking the
    // buffer guarantees its address remains valid even across retries.
    let leaked: &'static mut [u8] = Box::leak(initrd.into_boxed_slice());
    INITRD_PTR.store(leaked.as_mut_ptr(), Ordering::SeqCst);
    INITRD_LEN.store(leaked.len(), Ordering::SeqCst);
    log::line(&format!(
        "initrd: exposed {} bytes through EFI_LOAD_FILE2",
        leaked.len()
    ));

    let mut cmdline: Vec<u16> = plan.cmdline.encode_utf16().collect();
    cmdline.push(0);
    let cmdline_size = (cmdline.len() * 2) as u32;

    log::line("firmware: loading Linux kernel image");
    let kernel_handle = boot::load_image(
        boot::image_handle(),
        LoadImageSource::FromBuffer {
            buffer: &kernel,
            file_path: None,
        },
    )
    .map_err(|err| format!("Firmware rejected the kernel image: {err:?}"))?;

    {
        let mut loaded = boot::open_protocol_exclusive::<LoadedImage>(kernel_handle)
            .map_err(|err| format!("Cannot open the kernel image protocol: {err:?}"))?;
        // SAFETY: cmdline stays alive until start_image returns; the kernel
        // copies the load options during startup. Size includes the NUL.
        unsafe {
            loaded.set_load_options(cmdline.as_ptr().cast::<u8>(), cmdline_size);
        }
    }

    let dp_ptr = INITRD_DEVICE_PATH.0.as_ptr().cast::<c_void>();
    // SAFETY: the device path buffer is static and valid for the lifetime of
    // the firmware; the GUID identifies EFI_DEVICE_PATH_PROTOCOL.
    let initrd_handle =
        unsafe { boot::install_protocol_interface(None, &DEVICE_PATH_GUID, dp_ptr) }
            .map_err(|err| format!("Cannot create the initrd device handle: {err:?}"))?;
    let lf2_ptr = (&LOAD_FILE2 as *const LoadFile2).cast::<c_void>();
    // SAFETY: LOAD_FILE2 is a static protocol structure valid forever.
    unsafe { boot::install_protocol_interface(Some(initrd_handle), &LOAD_FILE2_GUID, lf2_ptr) }
        .map_err(|err| format!("Cannot install the initrd loader: {err:?}"))?;

    log::line("firmware: starting Linux kernel");
    match boot::start_image(kernel_handle) {
        Ok(()) => Err(String::from("The kernel returned without booting")),
        Err(err) => {
            let _ = boot::unload_image(kernel_handle);
            Err(format!("Kernel start failed: {err:?}"))
        }
    }
}

fn injected_entry(file: &InjectedFile) -> cpio::Entry {
    cpio::Entry {
        path: file.path.clone(),
        mode: file.mode,
        is_dir: file.is_dir,
        data: file.data.clone(),
    }
}
