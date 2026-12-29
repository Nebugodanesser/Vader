//! Vader WinPE helper.
//!
//! Vader boots Windows Setup from an ISO file without extracting it. WinPE
//! cannot see Vader's UEFI virtual CD-ROM, so Setup starts without access to
//! `install.wim`. This helper runs inside WinPE (triggered by
//! `Autounattend.xml` on the Vader data partition), reads the ISO file name
//! that Vader stored on the ESP, mounts that ISO file as a read-only Windows
//! virtual disk, and lets Setup continue with the mounted media.

#![cfg_attr(not(windows), allow(dead_code))]

use std::collections::HashSet;
use std::ffi::c_void;
use std::fs;
use std::path::{Path, PathBuf};
use std::ptr;
use std::thread;
use std::time::{Duration, Instant};

type Handle = *mut c_void;
const INVALID_HANDLE_VALUE: Handle = -1isize as *mut c_void;

/// `VIRTUAL_STORAGE_TYPE_DEVICE_ISO` from `virtdisk.h`.
const VIRTUAL_STORAGE_TYPE_DEVICE_ISO: u32 = 1;
/// `VIRTUAL_DISK_ACCESS_READ` from `virtdisk.h`.
const VIRTUAL_DISK_ACCESS_READ: u32 = 0x000d_0000;
/// `ATTACH_VIRTUAL_DISK_FLAG_READ_ONLY | ATTACH_VIRTUAL_DISK_FLAG_PERMANENT_LIFETIME`.
const ATTACH_READ_ONLY_PERMANENT: u32 = 0x1 | 0x4;
/// Value of `OPEN_VIRTUAL_DISK_VERSION_1` / `ATTACH_VIRTUAL_DISK_VERSION_1`.
const VIRTUAL_DISK_VERSION_1: u32 = 1;
/// Volume label of Vader's NTFS data partition.
const DATA_VOLUME_LABEL: &str = "VADER";
/// Name of the Vader state directory on the ESP.
const CONFIG_RELATIVE_PATH: &str = "EFI\\VADER\\winpe.cfg";
/// Log file next to the config on the ESP.
const LOG_RELATIVE_PATH: &str = "EFI\\VADER\\winpe.log";
/// How long to wait for Windows to assign a volume to the mounted ISO.
const MOUNT_TIMEOUT: Duration = Duration::from_secs(45);

#[repr(C)]
#[derive(Clone, Copy)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

/// `VIRTUAL_STORAGE_TYPE_VENDOR_MICROSOFT`.
const VENDOR_MICROSOFT: Guid = Guid {
    data1: 0xec98_4aec,
    data2: 0xa0f9,
    data3: 0x47e9,
    data4: [0x90, 0x1f, 0x71, 0x41, 0x5a, 0x66, 0x34, 0x5b],
};

/// `VIRTUAL_STORAGE_TYPE_VENDOR_UNKNOWN` (zeroed GUID).
const VENDOR_UNKNOWN: Guid = Guid {
    data1: 0,
    data2: 0,
    data3: 0,
    data4: [0; 8],
};

#[repr(C)]
struct VirtualStorageType {
    device_id: u32,
    vendor_id: Guid,
}

/// Oversized `OPEN_VIRTUAL_DISK_PARAMETERS`; version 1 only uses `Version`
/// and the first 32-bit field of the union.
#[repr(C)]
struct OpenVirtualDiskParameters {
    version: u32,
    version1_rw_depth: u32,
    reserved: [u32; 8],
}

/// `ATTACH_VIRTUAL_DISK_PARAMETERS` (version 1 has one reserved ULONG).
#[repr(C)]
struct AttachVirtualDiskParameters {
    version: u32,
    version1_reserved: u32,
}

#[link(name = "kernel32")]
extern "system" {
    fn FindFirstVolumeW(volume_name: *mut u16, buffer_length: u32) -> Handle;
    fn FindNextVolumeW(find_volume: Handle, volume_name: *mut u16, buffer_length: u32) -> i32;
    fn FindVolumeClose(find_volume: Handle) -> i32;
    fn GetVolumeInformationW(
        root_path_name: *const u16,
        volume_name_buffer: *mut u16,
        volume_name_size: u32,
        volume_serial_number: *mut u32,
        maximum_component_length: *mut u32,
        file_system_flags: *mut u32,
        file_system_name_buffer: *mut u16,
        file_system_name_size: u32,
    ) -> i32;
    fn CloseHandle(handle: Handle) -> i32;
}

#[link(name = "virtdisk")]
extern "system" {
    fn OpenVirtualDisk(
        virtual_storage_type: *const VirtualStorageType,
        path: *const u16,
        virtual_disk_access_mask: u32,
        flags: u32,
        parameters: *const OpenVirtualDiskParameters,
        handle: *mut Handle,
    ) -> u32;
    fn AttachVirtualDisk(
        virtual_disk_handle: Handle,
        security_descriptor: *const c_void,
        flags: u32,
        provider_specific_flags: u32,
        parameters: *const AttachVirtualDiskParameters,
        overlapped: *const c_void,
    ) -> u32;
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

struct Volume {
    root: String,
    label: String,
}

fn volume_label(root: &str) -> String {
    let root_wide = wide(root);
    let mut label = [0u16; 261];
    // SAFETY: all pointers refer to live buffers of the stated sizes.
    let ok = unsafe {
        GetVolumeInformationW(
            root_wide.as_ptr(),
            label.as_mut_ptr(),
            label.len() as u32,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            0,
        )
    };
    if ok == 0 {
        return String::new();
    }
    let len = label.iter().position(|&c| c == 0).unwrap_or(label.len());
    String::from_utf16_lossy(&label[..len])
}

fn list_volumes() -> Vec<Volume> {
    let mut volumes = Vec::new();
    let mut buffer = vec![0u16; 1024];
    // SAFETY: buffer is valid for the duration of the call.
    let search = unsafe { FindFirstVolumeW(buffer.as_mut_ptr(), buffer.len() as u32) };
    if search == INVALID_HANDLE_VALUE {
        return volumes;
    }
    loop {
        let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
        let root = String::from_utf16_lossy(&buffer[..len]);
        if !root.is_empty() {
            let label = volume_label(&root);
            volumes.push(Volume { root, label });
        }
        // SAFETY: search is a valid find-volume handle and buffer is writable.
        if unsafe { FindNextVolumeW(search, buffer.as_mut_ptr(), buffer.len() as u32) } == 0 {
            break;
        }
    }
    // SAFETY: closes the enumeration handle returned by FindFirstVolumeW.
    unsafe {
        FindVolumeClose(search);
    }
    volumes
}

struct Log {
    path: PathBuf,
    lines: Vec<String>,
}

impl Log {
    fn new(esp_root: &str) -> Self {
        let path = Path::new(&format!("{esp_root}{LOG_RELATIVE_PATH}")).to_path_buf();
        let _ = fs::remove_file(&path);
        Self {
            path,
            lines: Vec::new(),
        }
    }

    fn line(&mut self, message: impl Into<String>) {
        let line = message.into();
        self.lines.push(line.clone());
        let mut text = String::new();
        for entry in &self.lines {
            text.push_str(entry);
            text.push_str("\r\n");
        }
        let _ = fs::write(&self.path, text.as_bytes());
    }
}

struct Config {
    esp_root: String,
    iso_name: String,
}

fn read_config(volumes: &[Volume]) -> Result<Option<Config>, String> {
    for volume in volumes {
        let config_path = format!("{}{CONFIG_RELATIVE_PATH}", volume.root);
        if !Path::new(&config_path).is_file() {
            continue;
        }
        let data =
            fs::read(&config_path).map_err(|err| format!("cannot read {config_path}: {err}"))?;
        let text = String::from_utf8_lossy(&data);
        let name = text
            .lines()
            .next()
            .unwrap_or("")
            .trim()
            .trim_start_matches('\u{feff}')
            .to_string();
        if name.is_empty() || name.eq_ignore_ascii_case("none") {
            return Ok(None);
        }
        if name.contains('/') || name.contains('\\') || name.contains(':') {
            return Err(format!("invalid ISO file name in config: {name}"));
        }
        return Ok(Some(Config {
            esp_root: volume.root.clone(),
            iso_name: name,
        }));
    }
    Err(String::from(
        "Vader configuration file was not found on any volume",
    ))
}

fn find_iso(volumes: &[Volume], name: &str) -> Option<String> {
    let mut fallback = None;
    for volume in volumes {
        let candidate = format!("{}{name}", volume.root);
        if !Path::new(&candidate).is_file() {
            continue;
        }
        if volume.label.eq_ignore_ascii_case(DATA_VOLUME_LABEL) {
            return Some(candidate);
        }
        if fallback.is_none() {
            fallback = Some(candidate);
        }
    }
    fallback
}

fn has_setup_sources(root: &str) -> bool {
    let root = Path::new(root);
    let sources = root.join("sources");
    sources.join("boot.wim").is_file()
        && (sources.join("install.wim").is_file() || sources.join("install.esd").is_file())
}

fn wait_for_mounted_iso(before: &HashSet<String>) -> Option<String> {
    let start = Instant::now();
    while start.elapsed() < MOUNT_TIMEOUT {
        for volume in list_volumes() {
            if before.contains(&volume.root) {
                continue;
            }
            if has_setup_sources(&volume.root) {
                return Some(volume.root);
            }
        }
        thread::sleep(Duration::from_millis(200));
    }
    None
}

fn open_iso(iso_path: &str) -> Result<Handle, u32> {
    let path = wide(iso_path);
    let attempts = [
        VirtualStorageType {
            device_id: VIRTUAL_STORAGE_TYPE_DEVICE_ISO,
            vendor_id: VENDOR_MICROSOFT,
        },
        VirtualStorageType {
            device_id: 0,
            vendor_id: VENDOR_UNKNOWN,
        },
    ];
    let mut last = 0;
    for storage_type in attempts {
        let parameters = OpenVirtualDiskParameters {
            version: VIRTUAL_DISK_VERSION_1,
            version1_rw_depth: 0,
            reserved: [0; 8],
        };
        let mut handle: Handle = ptr::null_mut();
        // SAFETY: pointers reference valid structures for this call.
        let status = unsafe {
            OpenVirtualDisk(
                &storage_type,
                path.as_ptr(),
                VIRTUAL_DISK_ACCESS_READ,
                0,
                &parameters,
                &mut handle,
            )
        };
        if status == 0 && !handle.is_null() {
            return Ok(handle);
        }
        last = status;
    }
    Err(last)
}

fn attach_iso(handle: Handle) -> u32 {
    let parameters = AttachVirtualDiskParameters {
        version: VIRTUAL_DISK_VERSION_1,
        version1_reserved: 0,
    };
    // SAFETY: handle is a valid virtual disk handle; parameters is valid.
    unsafe {
        AttachVirtualDisk(
            handle,
            ptr::null(),
            ATTACH_READ_ONLY_PERMANENT,
            0,
            &parameters,
            ptr::null(),
        )
    }
}

fn run() -> Result<(), String> {
    let volumes = list_volumes();
    let config = match read_config(&volumes)? {
        Some(config) => config,
        None => return Ok(()),
    };
    let mut log = Log::new(&config.esp_root);
    log.line(format!(
        "Vader WinPE helper starting; selected ISO: {}",
        config.iso_name
    ));
    let result = mount_iso(&volumes, &config, &mut log);
    if let Err(message) = &result {
        log.line(format!("Vader WinPE helper failed: {message}"));
    }
    result
}

fn mount_iso(volumes: &[Volume], config: &Config, log: &mut Log) -> Result<(), String> {
    let iso_path = find_iso(volumes, &config.iso_name)
        .ok_or_else(|| format!("ISO file {} was not found on any volume", config.iso_name))?;
    log.line(format!("ISO path: {iso_path}"));

    let before: HashSet<String> = volumes.iter().map(|volume| volume.root.clone()).collect();
    let handle = open_iso(&iso_path)
        .map_err(|status| format!("OpenVirtualDisk failed with Win32 error {status}"))?;
    log.line("OpenVirtualDisk succeeded");
    let status = attach_iso(handle);
    // SAFETY: closes the handle returned by OpenVirtualDisk.
    unsafe {
        CloseHandle(handle);
    }
    if status != 0 {
        return Err(format!(
            "AttachVirtualDisk failed with Win32 error {status}"
        ));
    }
    log.line("AttachVirtualDisk succeeded; waiting for the mounted volume");

    match wait_for_mounted_iso(&before) {
        Some(root) => {
            log.line(format!("Mounted Windows media at {root}"));
            Ok(())
        }
        None => Err(String::from(
            "The mounted ISO volume did not appear in time",
        )),
    }
}

fn main() {
    if run().is_err() {
        std::process::exit(1);
    }
}
