//! UEFI block device access and ISO discovery on NTFS volumes.
//!
//! Vader does not rely on a firmware NTFS driver. Instead it reads the raw
//! `BlockIO` protocol of every present disk/partition, looks for an NTFS boot
//! sector and lists `\*.iso` in the volume root using the `vader-ntfs` reader.

use alloc::vec;
use alloc::vec::Vec;

use uefi::boot::{self, OpenProtocolAttributes, OpenProtocolParams};
use uefi::proto::media::block::BlockIO;
use uefi::Handle;
use vader_iso::{Error as IsoError, ReadAt};
use vader_ntfs::{is_iso_file_name, is_ntfs_boot_sector, BlockDevice, Ntfs, NtfsFile};

const READ_CHUNK: usize = 128 * 1024;

/// An ISO image found on an NTFS volume.
#[derive(Clone, Debug)]
#[allow(dead_code)] // `volume` and `record` are consumed by the boot engine.
pub struct FoundIso {
    /// Handle of the partition's `BlockIO` protocol.
    pub volume: Handle,
    /// MFT record number of the ISO file.
    pub record: u64,
    /// File name without any directory components.
    pub name: alloc::string::String,
    /// Logical file size in bytes.
    pub size: u64,
}

/// An ISO image file on an NTFS volume, adapted for random-access reads.
pub struct IsoSource {
    ntfs: Ntfs<UefiBlockDevice>,
    file: NtfsFile,
    size: u64,
}

impl IsoSource {
    /// Wrap an opened NTFS file as an ISO byte source.
    pub fn new(ntfs: Ntfs<UefiBlockDevice>, file: NtfsFile) -> Self {
        let size = file.size();
        Self { ntfs, file, size }
    }

    /// Logical size of the ISO file in bytes.
    pub fn size(&self) -> u64 {
        self.size
    }
}

impl ReadAt for IsoSource {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), IsoError> {
        if offset >= self.size {
            buf.fill(0);
            return Ok(());
        }
        let available = (self.size - offset).min(buf.len() as u64) as usize;
        let read = self
            .ntfs
            .read_file_at(&self.file, offset, &mut buf[..available])
            .map_err(|_| IsoError::Io)?;
        if read < available {
            return Err(IsoError::Io);
        }
        if available < buf.len() {
            buf[available..].fill(0);
        }
        Ok(())
    }
}

/// A raw block device backed by UEFI `BlockIO`.
///
/// Reads are performed into an alignment-safe internal buffer and copied to
/// the caller, so arbitrary offsets and unaligned buffers are supported.
pub struct UefiBlockDevice {
    protocol: uefi::boot::ScopedProtocol<BlockIO>,
    block_size: usize,
    media_id: u32,
    blocks: u64,
    chunk_len: usize,
    scratch: Vec<u8>,
    scratch_offset: usize,
}

impl UefiBlockDevice {
    /// Open `BlockIO` on `handle` in shared mode.
    ///
    /// Returns `None` when the handle has no usable media.
    pub fn open(handle: Handle) -> Option<Self> {
        // SAFETY: the shared GetProtocol open is read-only, and the protocol
        // stays valid for as long as the ScopedProtocol lives.
        let protocol = unsafe {
            boot::open_protocol::<BlockIO>(
                OpenProtocolParams {
                    handle,
                    agent: boot::image_handle(),
                    controller: None,
                },
                OpenProtocolAttributes::GetProtocol,
            )
        }
        .ok()?;
        let media = protocol.media();
        if !media.is_media_present() {
            return None;
        }
        let block_size = media.block_size() as usize;
        if block_size == 0 {
            return None;
        }
        let blocks = media.last_block().checked_add(1)?;
        let media_id = media.media_id();
        let io_align = (media.io_align() as usize).max(1);

        let blocks_per_chunk = (READ_CHUNK / block_size).max(1);
        let chunk_len = blocks_per_chunk.saturating_mul(block_size);
        // Extra `io_align` bytes allow aligning the start of the slice.
        let scratch = vec![0u8; chunk_len.checked_add(io_align)?];
        let addr = scratch.as_ptr() as usize;
        let scratch_offset = (io_align - (addr % io_align)) % io_align;

        Some(Self {
            protocol,
            block_size,
            media_id,
            blocks,
            chunk_len,
            scratch,
            scratch_offset,
        })
    }

    fn read_aligned_blocks(&mut self, lba: u64, bytes: usize) -> Result<(), vader_ntfs::Error> {
        let buf = &mut self.scratch[self.scratch_offset..self.scratch_offset + bytes];
        self.protocol
            .read_blocks(self.media_id, lba, buf)
            .map_err(|_| vader_ntfs::Error::Io)
    }
}

impl BlockDevice for UefiBlockDevice {
    fn read(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), vader_ntfs::Error> {
        if buf.is_empty() {
            return Ok(());
        }
        let end = offset
            .checked_add(buf.len() as u64)
            .ok_or(vader_ntfs::Error::Io)?;
        let device_bytes = self.blocks.saturating_mul(self.block_size as u64);
        if end > device_bytes {
            return Err(vader_ntfs::Error::Io);
        }
        // `scratch` may include alignment slack before the usable window, so
        // the window length is tracked separately from the backing vector.
        let chunk_len = self.chunk_len;
        let mut pos = offset;
        let mut copied = 0usize;
        while copied < buf.len() {
            let block = pos / self.block_size as u64;
            let in_block = (pos % self.block_size as u64) as usize;
            let remaining = buf.len() - copied;
            let bytes_this_chunk = remaining.min(chunk_len - in_block);
            let blocks_needed =
                (in_block + bytes_this_chunk + self.block_size - 1) / self.block_size;
            let bytes = blocks_needed * self.block_size;
            self.read_aligned_blocks(block, bytes)?;
            buf[copied..copied + bytes_this_chunk].copy_from_slice(
                &self.scratch[self.scratch_offset + in_block..][..bytes_this_chunk],
            );
            pos += bytes_this_chunk as u64;
            copied += bytes_this_chunk;
        }
        Ok(())
    }
}

/// Read the first sector from a block device without consuming it.
fn read_boot_sector(device: &mut UefiBlockDevice) -> Option<[u8; 512]> {
    let mut sector = [0u8; 512];
    device.read(0, &mut sector).ok()?;
    Some(sector)
}

/// Summary of storage discovery together with the discovered ISO files.
#[derive(Clone, Debug, Default)]
pub struct Discovery {
    /// Root `\*.iso` files found on all NTFS volumes.
    pub isos: Vec<FoundIso>,
    /// Number of `BlockIO` handles inspected.
    pub block_devices: usize,
    /// Number of volumes with a valid NTFS boot sector.
    pub ntfs_volumes: usize,
    /// True when an `Autounattend.xml` file exists on an NTFS volume root.
    pub has_autounattend: bool,
}

/// Scan every `BlockIO` handle for NTFS volumes and collect root `\*.iso` files.
///
/// The ISO list is sorted case-insensitively by file name.
pub fn discover() -> Discovery {
    let mut discovery = Discovery::default();
    let Ok(handles) = boot::find_handles::<BlockIO>() else {
        return discovery;
    };
    discovery.block_devices = handles.len();

    for handle in handles {
        let Some(mut device) = UefiBlockDevice::open(handle) else {
            continue;
        };
        let Some(sector) = read_boot_sector(&mut device) else {
            continue;
        };
        if !is_ntfs_boot_sector(&sector) {
            continue;
        }
        discovery.ntfs_volumes += 1;
        let Ok(mut ntfs) = Ntfs::open(device) else {
            continue;
        };
        let Ok(entries) = ntfs.list_dir(vader_ntfs::ROOT_RECORD) else {
            continue;
        };
        for entry in entries {
            if !entry.is_dir && entry.name.eq_ignore_ascii_case("Autounattend.xml") {
                discovery.has_autounattend = true;
            }
            if entry.is_dir || !is_iso_file_name(&entry.name) {
                continue;
            }
            discovery.isos.push(FoundIso {
                volume: handle,
                record: entry.record,
                name: entry.name,
                size: entry.size,
            });
        }
    }

    discovery.isos.sort_by(|a, b| {
        let a_lower = a.name.to_ascii_lowercase();
        let b_lower = b.name.to_ascii_lowercase();
        a_lower.cmp(&b_lower).then_with(|| a.name.cmp(&b.name))
    });
    discovery
}
