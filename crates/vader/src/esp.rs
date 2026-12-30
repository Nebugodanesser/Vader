//! Access to files on Vader's FAT32 ESP.
//!
//! Vader locates the ESP by looking for its own boot files, so the same code
//! works for a real USB stick and for QEMU's `fat:rw:` ESP directory.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use uefi::boot::{self, OpenProtocolAttributes, OpenProtocolParams, ScopedProtocol};
use uefi::fs::{FileSystem, PathBuf};
use uefi::proto::loaded_image::LoadedImage;
use uefi::proto::media::file::{Directory, File, FileAttribute, FileInfo, FileMode, RegularFile};
use uefi::proto::media::fs::SimpleFileSystem;
use uefi::{CString16, Handle};

const ESP_MARKERS: [&str; 5] = [
    "\\EFI\\BOOT\\BOOTX64.EFI",
    "\\EFI\\VADER\\vader-winpe.exe",
    "\\EFI\\VADER\\winpe.cfg",
    "\\EFI\\VADER\\vader.cfg",
    "\\EFI\\VADER\\vader.log",
];

fn path_buf(path: &str) -> Option<PathBuf> {
    CString16::try_from(path).ok().map(PathBuf::from)
}

fn open_shared(handle: Handle) -> Option<ScopedProtocol<SimpleFileSystem>> {
    // SAFETY: the shared GetProtocol open is used only to access files on the
    // ESP; the protocol is released when the ScopedProtocol is dropped.
    unsafe {
        boot::open_protocol::<SimpleFileSystem>(
            OpenProtocolParams {
                handle,
                agent: boot::image_handle(),
                controller: None,
            },
            OpenProtocolAttributes::GetProtocol,
        )
    }
    .ok()
}

static mut ESP_SOURCE: u8 = 0;

fn source_slot() -> &'static mut u8 {
    // SAFETY: Vader is single-threaded.
    unsafe { &mut *core::ptr::addr_of_mut!(ESP_SOURCE) }
}

/// Where the ESP filesystem handle came from, for diagnostics.
pub fn source() -> &'static str {
    match *source_slot() {
        1 => "boot device",
        2 => "handle scan",
        _ => "unavailable",
    }
}

/// Handle of the device Vader was loaded from. Firmware always provides this
/// even when its FAT driver does not let us discover it by scanning for files.
fn boot_device_handle() -> Option<Handle> {
    let image = boot::image_handle();
    // SAFETY: the shared open only reads the loaded-image device handle and is
    // released before returning.
    let loaded = unsafe {
        boot::open_protocol::<LoadedImage>(
            OpenProtocolParams {
                handle: image,
                agent: image,
                controller: None,
            },
            OpenProtocolAttributes::GetProtocol,
        )
    }
    .ok()?;
    loaded.device()
}

fn find_esp_handle() -> Option<Handle> {
    if let Some(handle) = boot_device_handle() {
        if open_shared(handle).is_some() {
            *source_slot() = 1;
            return Some(handle);
        }
    }

    let handles = boot::find_handles::<SimpleFileSystem>().ok()?;
    for handle in handles {
        let Some(proto) = open_shared(handle) else {
            continue;
        };
        let mut fs = FileSystem::new(proto);
        for marker in ESP_MARKERS {
            let Some(path) = path_buf(marker) else {
                continue;
            };
            if fs.try_exists(&path).unwrap_or(false) {
                *source_slot() = 2;
                return Some(handle);
            }
        }
    }
    *source_slot() = 0;
    None
}

/// Open the ESP's SimpleFileSystem protocol.
///
/// Real firmware often keeps the ESP filesystem open itself (or opens it with
/// an attribute that blocks EFI_OPEN_PROTOCOL_EXCLUSIVE), so Vader must use a
/// shared GetProtocol open for both reads and writes. Exclusive opens work in
/// OVMF but fail on some physical machines, which would silently leave
/// `vader.cfg` unread and prevent `vader.log` from being created.
fn open_esp_proto() -> Option<ScopedProtocol<SimpleFileSystem>> {
    let handle = find_esp_handle()?;
    open_shared(handle)
}

fn open_esp_fs() -> Option<FileSystem> {
    Some(FileSystem::new(open_esp_proto()?))
}

/// Read an existing file from the ESP, distinguishing a missing file from an
/// ESP access error.
pub fn read_file(path: &str) -> Result<Option<Vec<u8>>, String> {
    let mut fs = open_esp_fs().ok_or_else(|| String::from("the ESP is unavailable"))?;
    let target = path_buf(path).ok_or_else(|| String::from("invalid ESP file path"))?;
    let exists = fs
        .try_exists(&target)
        .map_err(|err| format!("cannot inspect {path}: {err:?}"))?;
    if !exists {
        return Ok(None);
    }
    fs.read(&target)
        .map(Some)
        .map_err(|err| format!("cannot read {path}: {err:?}"))
}

/// True when the file exists on the ESP.
pub fn exists(path: &str) -> bool {
    let Some(mut fs) = open_esp_fs() else {
        return false;
    };
    let Some(path) = path_buf(path) else {
        return false;
    };
    fs.try_exists(&path).unwrap_or(false)
}

fn ensure_parent(fs: &mut FileSystem, path: &str) {
    if let Some((parent, _)) = path.rsplit_once('\\') {
        if !parent.is_empty() && parent != "\\" {
            if let Some(parent) = path_buf(parent) {
                let _ = fs.create_dir_all(&parent);
            }
        }
    }
}

/// Replace the contents of a file on the ESP, creating it when needed.
pub fn write_file(path: &str, data: &[u8]) -> Result<(), String> {
    let mut fs = open_esp_fs().ok_or_else(|| String::from("The ESP is unavailable"))?;
    let target = path_buf(path).ok_or_else(|| String::from("Invalid ESP file path"))?;
    ensure_parent(&mut fs, path);
    fs.write(&target, data)
        .map_err(|err| format!("Cannot write {path} on the ESP: {err:?}"))
}

fn open_root() -> Option<Directory> {
    let mut proto = open_esp_proto()?;
    proto.open_volume().ok()
}

fn cstring(path: &str) -> Option<CString16> {
    CString16::try_from(path).ok()
}

fn ensure_parent_dir(root: &mut Directory, path: &str) -> Result<(), String> {
    let Some((parent, _)) = path.rsplit_once('\\') else {
        return Ok(());
    };
    if parent.is_empty() || parent == "\\" {
        return Ok(());
    }
    let parent = cstring(parent).ok_or_else(|| String::from("Invalid ESP file path"))?;
    root.open(&parent, FileMode::CreateReadWrite, FileAttribute::DIRECTORY)
        .map(|_| ())
        .map_err(|err| format!("Cannot create {} on the ESP: {err:?}", path))
}

fn trim_log(old: &[u8], addition: &[u8], max_bytes: usize) -> Vec<u8> {
    let mut data = Vec::with_capacity(old.len() + addition.len());
    data.extend_from_slice(old);
    data.extend_from_slice(addition);
    if data.len() <= max_bytes {
        return data;
    }
    let mut start = data.len() - max_bytes;
    if let Some(offset) = data[start..].iter().position(|&b| b == b'\n') {
        if start + offset + 1 < data.len() {
            start += offset + 1;
        } else {
            start = data.len();
        }
    }
    data[start..].to_vec()
}

/// Append bytes to a file on the ESP, keeping at most `max_bytes` of history.
///
/// The file is opened once in read-write mode and extended in place, which
/// avoids repeated delete/create cycles in the firmware's FAT driver. Only
/// when the retained history has to be truncated is the file recreated.
pub fn append_file(path: &str, addition: &[u8], max_bytes: usize) -> Result<(), String> {
    let mut root = open_root().ok_or_else(|| String::from("The ESP is unavailable"))?;
    ensure_parent_dir(&mut root, path)?;
    let target = cstring(path).ok_or_else(|| String::from("Invalid ESP file path"))?;

    match root.open(&target, FileMode::ReadWrite, FileAttribute::empty()) {
        Ok(handle) => {
            let mut file = handle
                .into_regular_file()
                .ok_or_else(|| format!("{path} is not a regular file"))?;
            let size = file
                .get_boxed_info::<FileInfo>()
                .map_err(|err| format!("Cannot inspect {path}: {err:?}"))?
                .file_size() as usize;
            if size.saturating_add(addition.len()) <= max_bytes {
                file.set_position(RegularFile::END_OF_FILE)
                    .map_err(|err| format!("Cannot seek {path}: {err:?}"))?;
                file.write(addition)
                    .map_err(|err| format!("Cannot append to {path}: {err:?}"))?;
                file.flush()
                    .map_err(|err| format!("Cannot flush {path}: {err:?}"))?;
                return Ok(());
            }

            let mut old = Vec::with_capacity(size);
            let mut chunk = [0u8; 4096];
            loop {
                let read = file
                    .read(&mut chunk)
                    .map_err(|err| format!("Cannot read {path}: {err:?}"))?;
                if read == 0 {
                    break;
                }
                old.extend_from_slice(&chunk[..read]);
            }
            let trimmed = trim_log(&old, addition, max_bytes);
            // Delete and recreate only when trimming the retained history.
            file.delete()
                .map_err(|err| format!("Cannot truncate {path}: {err:?}"))?;
            let handle = root
                .open(&target, FileMode::CreateReadWrite, FileAttribute::empty())
                .map_err(|err| format!("Cannot recreate {path}: {err:?}"))?;
            let mut file = handle
                .into_regular_file()
                .ok_or_else(|| format!("{path} is not a regular file"))?;
            file.write(&trimmed)
                .map_err(|err| format!("Cannot write {path}: {err:?}"))?;
            file.flush()
                .map_err(|err| format!("Cannot flush {path}: {err:?}"))?;
            Ok(())
        }
        Err(err) if err == uefi::Status::NOT_FOUND.into() => {
            let handle = root
                .open(&target, FileMode::CreateReadWrite, FileAttribute::empty())
                .map_err(|err| format!("Cannot create {path}: {err:?}"))?;
            let mut file = handle
                .into_regular_file()
                .ok_or_else(|| format!("{path} is not a regular file"))?;
            let trimmed = trim_log(&[], addition, max_bytes);
            file.write(&trimmed)
                .map_err(|err| format!("Cannot write {path}: {err:?}"))?;
            file.flush()
                .map_err(|err| format!("Cannot flush {path}: {err:?}"))?;
            Ok(())
        }
        Err(err) => Err(format!("Cannot open {path}: {err:?}")),
    }
}
