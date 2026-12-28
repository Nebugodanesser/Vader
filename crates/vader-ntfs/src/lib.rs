//! Read-only NTFS reader used by Vader to discover and read ISO images on the
//! NTFS data partition.
//!
//! Supports the NTFS 3.x on-disk format as produced by Windows and `mkntfs`:
//! MFT records with update sequence arrays, resident and non-resident
//! attributes, data runs (including sparse runs), and `$INDEX_ROOT` /
//! `$INDEX_ALLOCATION` directory indexes.
//!
//! Compressed and encrypted files are rejected; ISO images never use either.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod record;

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use record::{
    fixup_index_block, parse_attributes, parse_index_entries, Attribute, AttributeValue, FileName,
    FormatError, Run, ATTR_DATA, ATTR_FILE_NAME, ATTR_INDEX_ALLOCATION, ATTR_INDEX_ROOT,
};

/// NTFS root directory MFT record number.
pub const ROOT_RECORD: u64 = 5;

/// True when `name` has a `.iso` extension (ASCII case-insensitive).
pub fn is_iso_file_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.len() > 4 && bytes[bytes.len() - 4..].eq_ignore_ascii_case(b".iso")
}

/// Directory indexes for `$FILE_NAME` are stored in the named `$I30`
/// attribute. Some tools omit the name on `$INDEX_ROOT`; accept both forms.
fn is_file_name_index(attr: &Attribute) -> bool {
    match attr.name.as_deref() {
        None => true,
        Some(name) => name == "$I30",
    }
}

/// A random-access block device underneath [`Ntfs`].
pub trait BlockDevice {
    /// Fill `buf` with bytes starting at byte `offset`.
    fn read(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), Error>;
}

/// Errors returned by the reader.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// The underlying device failed.
    Io,
    /// The boot sector or an on-disk structure is malformed.
    Corrupt(&'static str),
    /// A feature used by the volume is not implemented.
    Unsupported(&'static str),
    /// The requested record or file attribute does not exist.
    NotFound,
    /// The caller supplied an invalid argument.
    InvalidArgument,
}

impl From<FormatError> for Error {
    fn from(err: FormatError) -> Self {
        Error::Corrupt(err.0)
    }
}

/// An entry returned when listing a directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    /// MFT record number.
    pub record: u64,
    /// Logical file size in bytes.
    pub size: u64,
    pub is_dir: bool,
    /// NTFS namespace: 0 POSIX, 1 Win32, 2 DOS 8.3, 3 Win32 & DOS.
    pub namespace: u8,
    /// MFT record number of the parent directory.
    pub parent_record: u64,
}

/// A contiguous physical byte range of an NTFS file.
///
/// `offset` is relative to the start of the NTFS volume (the partition), which
/// is the same origin used by device-mapper linear targets on Linux.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Extent {
    pub offset: u64,
    pub len: u64,
}

#[derive(Clone)]
enum FileStorage {
    Resident(Vec<u8>),
    Runs(Vec<Run>),
}

/// An opened file. Holds the extracted data runs, so reading does not need to
/// re-parse the MFT record.
#[derive(Clone)]
pub struct NtfsFile {
    size: u64,
    initialized_size: u64,
    is_directory: bool,
    cluster_size: u64,
    storage: FileStorage,
}

impl NtfsFile {
    /// Logical size in bytes.
    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn is_directory(&self) -> bool {
        self.is_directory
    }

    /// Physical extents backing the file, in logical order.
    ///
    /// Adjacent extents are merged and the last extent is trimmed to the
    /// logical file size. Sparse and resident files (other than empty ones)
    /// have no plain disk extent list and return [`Error::Unsupported`], as
    /// do runs that would overflow the address space.
    pub fn data_extents(&self) -> Result<Vec<Extent>, Error> {
        if self.is_directory {
            return Ok(Vec::new());
        }
        match &self.storage {
            FileStorage::Resident(value) => {
                if value.is_empty() {
                    Ok(Vec::new())
                } else {
                    Err(Error::Unsupported("resident files have no disk extents"))
                }
            }
            FileStorage::Runs(runs) => {
                let mut extents: Vec<Extent> = Vec::new();
                for run in runs {
                    let run_start = run
                        .vcn
                        .checked_mul(self.cluster_size)
                        .ok_or(Error::Corrupt("run offset overflow"))?;
                    if run_start >= self.size {
                        break;
                    }
                    let run_bytes = run
                        .clusters
                        .checked_mul(self.cluster_size)
                        .ok_or(Error::Corrupt("run length overflow"))?;
                    let len = run_bytes.min(self.size - run_start);
                    let Some(lcn) = run.lcn else {
                        return Err(Error::Unsupported("sparse files have no disk extents"));
                    };
                    let offset = lcn
                        .checked_mul(self.cluster_size)
                        .ok_or(Error::Corrupt("extent offset overflow"))?;
                    if offset.checked_add(len).is_none() {
                        return Err(Error::Corrupt("extent end overflow"));
                    }
                    if let Some(last) = extents.last_mut() {
                        if last.offset.checked_add(last.len) == Some(offset) {
                            last.len += len;
                            continue;
                        }
                    }
                    extents.push(Extent { offset, len });
                }
                Ok(extents)
            }
        }
    }
}

/// Read-only NTFS volume over a [`BlockDevice`].
pub struct Ntfs<D: BlockDevice> {
    device: D,
    bytes_per_sector: u64,
    cluster_size: u64,
    mft_record_size: u64,
    index_buffer_size: u64,
    total_sectors: u64,
    volume_serial: u64,
    mft_runs: Vec<Run>,
}

fn le16(data: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([data[off], data[off + 1]])
}

fn le32(data: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]])
}

fn le64(data: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        data[off],
        data[off + 1],
        data[off + 2],
        data[off + 3],
        data[off + 4],
        data[off + 5],
        data[off + 6],
        data[off + 7],
    ])
}

/// True when `buf` begins with an NTFS boot sector for a supported layout.
///
/// `buf` should contain at least the first 512 bytes of the volume.
pub fn is_ntfs_boot_sector(buf: &[u8]) -> bool {
    buf.len() >= 512 && &buf[3..11] == b"NTFS    " && buf[510] == 0x55 && buf[511] == 0xAA
}

impl<D: BlockDevice> Ntfs<D> {
    /// Open an NTFS volume and load the MFT data runs.
    pub fn open(mut device: D) -> Result<Self, Error> {
        let mut sector = vec![0u8; 4096];
        // Read as much of the boot sector as the device allows; some tiny test
        // devices might be smaller than 4 KiB, so fall back to 512 bytes.
        if device.read(0, &mut sector).is_err() {
            sector.truncate(512);
            device.read(0, &mut sector)?;
        } else {
            let bps = le16(&sector, 0x0B) as usize;
            if (bps == 1024 || bps == 2048 || bps == 4096) && sector.len() >= bps {
                sector.truncate(bps);
            } else {
                sector.truncate(512);
            }
        }
        if !is_ntfs_boot_sector(&sector) {
            return Err(Error::Corrupt("not an NTFS boot sector"));
        }
        let bytes_per_sector = le16(&sector, 0x0B) as u64;
        if !matches!(bytes_per_sector, 512 | 1024 | 2048 | 4096) {
            return Err(Error::Corrupt("invalid sector size"));
        }
        let sectors_per_cluster = sector[0x0D] as u64;
        if sectors_per_cluster == 0 || !sectors_per_cluster.is_power_of_two() {
            return Err(Error::Corrupt("invalid cluster size"));
        }
        let cluster_size = bytes_per_sector * sectors_per_cluster;
        let total_sectors = le64(&sector, 0x28);
        let mft_lcn = le64(&sector, 0x30);
        // Each field occupies four bytes, but the value lives in the first
        // byte (signed for the MFT record size, unsigned for the index size).
        let clusters_per_mft = sector[0x40] as i8 as i32;
        let clusters_per_index = sector[0x44] as i8 as i32;
        let volume_serial = le64(&sector, 0x48);

        let mft_record_size = record_size(clusters_per_mft, cluster_size)?;
        let index_buffer_size = record_size(clusters_per_index, cluster_size)?;
        if mft_record_size < 512 || mft_record_size > 65536 {
            return Err(Error::Corrupt("unsupported MFT record size"));
        }

        let mut ntfs = Self {
            device,
            bytes_per_sector,
            cluster_size,
            mft_record_size,
            index_buffer_size,
            total_sectors,
            volume_serial,
            mft_runs: Vec::new(),
        };

        // Read MFT record 0 straight from its boot-sector LCN and pull out the
        // $DATA runlist that maps the whole MFT.
        let mut record0 = vec![0u8; mft_record_size as usize];
        ntfs.device.read(mft_lcn * cluster_size, &mut record0)?;
        record::fixup_file_record(&mut record0, bytes_per_sector as usize)?;
        let attrs = parse_attributes(&record0)?;
        let mut mft_runs = None;
        for attr in &attrs {
            if attr.kind == ATTR_DATA && attr.name.is_none() {
                if let AttributeValue::NonResident { runs, .. } = &attr.value {
                    mft_runs = Some(runs.clone());
                    break;
                }
            }
        }
        ntfs.mft_runs = mft_runs.ok_or(Error::Corrupt("MFT has no data runs"))?;
        if ntfs.mft_runs.is_empty() {
            return Err(Error::Corrupt("MFT runlist is empty"));
        }
        Ok(ntfs)
    }

    pub fn device(&self) -> &D {
        &self.device
    }

    pub fn device_mut(&mut self) -> &mut D {
        &mut self.device
    }

    pub fn volume_serial(&self) -> u64 {
        self.volume_serial
    }

    pub fn bytes_per_sector(&self) -> u64 {
        self.bytes_per_sector
    }

    pub fn cluster_size(&self) -> u64 {
        self.cluster_size
    }

    pub fn mft_record_size(&self) -> u64 {
        self.mft_record_size
    }

    pub fn index_buffer_size(&self) -> u64 {
        self.index_buffer_size
    }

    /// Volume size in bytes according to the boot sector.
    pub fn volume_size(&self) -> u64 {
        self.total_sectors.saturating_mul(self.bytes_per_sector)
    }

    fn read_record(&mut self, record_no: u64) -> Result<Vec<u8>, Error> {
        let mut buf = vec![0u8; self.mft_record_size as usize];
        let offset = record_no
            .checked_mul(self.mft_record_size)
            .ok_or(Error::Corrupt("MFT record offset overflow"))?;
        read_stream(
            &mut self.device,
            &self.mft_runs,
            self.cluster_size,
            offset,
            &mut buf,
        )?;
        record::fixup_file_record(&mut buf, self.bytes_per_sector as usize)?;
        Ok(buf)
    }

    /// List a directory by MFT record number.
    ///
    /// DOS 8.3 aliases are omitted when a long name exists for the same file.
    pub fn list_dir(&mut self, dir_record: u64) -> Result<Vec<DirEntry>, Error> {
        let record = self.read_record(dir_record)?;
        let attrs = parse_attributes(&record)?;

        let mut pairs: Vec<(u64, FileName)> = Vec::new();
        let mut index_block_size = self.index_buffer_size;

        for attr in &attrs {
            if attr.kind == ATTR_INDEX_ROOT && is_file_name_index(attr) {
                if let AttributeValue::Resident { value } = &attr.value {
                    if value.len() < 32 {
                        continue;
                    }
                    if le32(value, 0) != ATTR_FILE_NAME {
                        continue;
                    }
                    let block_size = le32(value, 8) as u64;
                    if block_size >= 512 && block_size.is_power_of_two() {
                        index_block_size = block_size;
                    }
                    // The index header starts right after the 16-byte root header.
                    let header = 16usize;
                    let entries_off = le32(value, header) as usize;
                    let total = le32(value, header + 4) as usize;
                    for entry in parse_index_entries(value, header, entries_off, total)? {
                        if let Some(name) = entry.file_name {
                            pairs.push((entry.record, name));
                        }
                    }
                }
            }
        }

        let mut allocation_runs: Vec<Run> = Vec::new();
        for attr in &attrs {
            if attr.kind == ATTR_INDEX_ALLOCATION && is_file_name_index(attr) {
                if let AttributeValue::NonResident { runs, .. } = &attr.value {
                    allocation_runs.extend_from_slice(runs);
                }
            }
        }

        if !allocation_runs.is_empty() {
            let total_clusters: u64 = allocation_runs.iter().map(|r| r.clusters).sum();
            let stream_len = total_clusters * self.cluster_size;
            let block_size = index_block_size.max(512);
            let blocks = stream_len / block_size;
            let mut block = vec![0u8; block_size as usize];
            for block_index in 0..blocks {
                let offset = block_index * block_size;
                read_stream(
                    &mut self.device,
                    &allocation_runs,
                    self.cluster_size,
                    offset,
                    &mut block,
                )?;
                if &block[0..4] != b"INDX" {
                    continue;
                }
                fixup_index_block(&mut block, self.bytes_per_sector as usize)?;
                if block.len() < 40 {
                    continue;
                }
                // INDX: 24-byte header, then the standard index header.
                let entries_off = le32(&block, 24) as usize;
                let total = le32(&block, 28) as usize;
                for entry in parse_index_entries(&block, 24, entries_off, total)? {
                    if let Some(name) = entry.file_name {
                        pairs.push((entry.record, name));
                    }
                }
            }
        }

        // Drop DOS-only aliases when the same record also has a long name.
        let mut has_long: Vec<u64> = pairs
            .iter()
            .filter(|(_, n)| n.namespace != 2)
            .map(|(r, _)| *r)
            .collect();
        has_long.sort_unstable();
        has_long.dedup();

        let mut entries: Vec<DirEntry> = Vec::new();
        for (record, name) in pairs {
            if name.namespace == 2 && has_long.binary_search(&record).is_ok() {
                continue;
            }
            if entries
                .iter()
                .any(|e| e.record == record && e.name == name.name)
            {
                continue;
            }
            let is_dir = name.is_directory();
            let namespace = name.namespace;
            let parent_record = name.parent_record;
            entries.push(DirEntry {
                name: name.name,
                record,
                size: name.real_size,
                is_dir,
                namespace,
                parent_record,
            });
        }
        Ok(entries)
    }

    /// Find a child entry by name (case-insensitive) in a directory.
    pub fn find_child(&mut self, dir_record: u64, name: &str) -> Result<Option<DirEntry>, Error> {
        let entries = self.list_dir(dir_record)?;
        Ok(entries
            .into_iter()
            .find(|e| e.name.eq_ignore_ascii_case(name)))
    }

    /// Resolve a `\`- or `/`-separated path relative to the volume root.
    pub fn lookup(&mut self, path: &str) -> Result<Option<DirEntry>, Error> {
        let mut current = ROOT_RECORD;
        let mut last: Option<DirEntry> = None;
        let mut any = false;
        for component in path.split(['\\', '/']).filter(|c| !c.is_empty()) {
            any = true;
            let Some(entry) = self.find_child(current, component)? else {
                return Ok(None);
            };
            current = entry.record;
            last = Some(entry);
        }
        if !any {
            return Ok(Some(DirEntry {
                name: String::new(),
                record: ROOT_RECORD,
                size: 0,
                is_dir: true,
                namespace: 3,
                parent_record: ROOT_RECORD,
            }));
        }
        Ok(last)
    }

    /// Open a file (or directory metadata) by MFT record number.
    pub fn open_file(&mut self, record_no: u64) -> Result<NtfsFile, Error> {
        let record = self.read_record(record_no)?;
        let attrs = parse_attributes(&record)?;
        self.file_from_attrs(&attrs)
    }

    fn file_from_attrs(&self, attrs: &[Attribute]) -> Result<NtfsFile, Error> {
        let mut is_directory = false;
        let mut data: Option<&Attribute> = None;
        let mut data_size = 0u64;

        for attr in attrs {
            match attr.kind {
                ATTR_FILE_NAME if attr.name.is_none() => {
                    // Prefer any long name's directory flag.
                    if let AttributeValue::Resident { value } = &attr.value {
                        if let Ok(name) = record::parse_file_name(value) {
                            if name.namespace != 2 {
                                is_directory = name.is_directory();
                            } else {
                                is_directory |= name.is_directory();
                            }
                        }
                    }
                }
                ATTR_DATA if attr.name.is_none() => {
                    data = Some(attr);
                    match &attr.value {
                        AttributeValue::Resident { value } => {
                            data_size = value.len() as u64;
                        }
                        AttributeValue::NonResident { real_size, .. } => {
                            data_size = *real_size;
                        }
                    }
                }
                _ => {}
            }
        }

        let (storage, initialized_size) = match data {
            Some(attr) => match &attr.value {
                AttributeValue::Resident { value } => {
                    (FileStorage::Resident(value.clone()), data_size)
                }
                AttributeValue::NonResident {
                    runs,
                    initialized_size,
                    ..
                } => (FileStorage::Runs(runs.clone()), *initialized_size),
            },
            None => {
                if is_directory {
                    (FileStorage::Resident(Vec::new()), 0)
                } else {
                    // Empty files can lack a $DATA attribute entirely.
                    (FileStorage::Resident(Vec::new()), 0)
                }
            }
        };

        Ok(NtfsFile {
            size: data_size,
            initialized_size: initialized_size.min(data_size),
            is_directory,
            cluster_size: self.cluster_size,
            storage,
        })
    }

    /// Read up to `buf.len()` bytes from `file` starting at `offset`.
    ///
    /// Returns the number of bytes copied. Bytes beyond the logical file size
    /// are not returned; uninitialized and sparse regions read as zero.
    pub fn read_file_at(
        &mut self,
        file: &NtfsFile,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<usize, Error> {
        if offset >= file.size || file.is_directory {
            return Ok(0);
        }
        let available = (file.size - offset).min(buf.len() as u64) as usize;
        let dst = &mut buf[..available];
        match &file.storage {
            FileStorage::Resident(value) => {
                let start = offset as usize;
                let end = (start + available).min(value.len());
                if start < value.len() {
                    dst[..end - start].copy_from_slice(&value[start..end]);
                    dst[end - start..].fill(0);
                } else {
                    dst.fill(0);
                }
            }
            FileStorage::Runs(runs) => {
                dst.fill(0);
                let init_end = file
                    .initialized_size
                    .saturating_sub(offset)
                    .min(available as u64) as usize;
                if init_end > 0 {
                    read_stream(
                        &mut self.device,
                        runs,
                        self.cluster_size,
                        offset,
                        &mut dst[..init_end],
                    )?;
                }
            }
        }
        Ok(available)
    }

    /// Read a whole file into memory.
    pub fn read_file(&mut self, file: &NtfsFile) -> Result<Vec<u8>, Error> {
        if file.is_directory {
            return Err(Error::InvalidArgument);
        }
        let size = usize::try_from(file.size)
            .map_err(|_| Error::Unsupported("file too large for memory"))?;
        let mut buf = vec![0u8; size];
        let read = self.read_file_at(file, 0, &mut buf)?;
        buf.truncate(read);
        Ok(buf)
    }
}

fn record_size(clusters_per_record: i32, cluster_size: u64) -> Result<u64, Error> {
    if clusters_per_record > 0 {
        Ok(clusters_per_record as u64 * cluster_size)
    } else if clusters_per_record < 0 {
        let shift = (-clusters_per_record) as u32;
        if shift > 20 {
            return Err(Error::Corrupt("invalid record size exponent"));
        }
        Ok(1u64 << shift)
    } else {
        Err(Error::Corrupt("zero clusters per record"))
    }
}

/// Read from an NTFS stream described by `runs` at an arbitrary byte offset.
pub fn read_stream<D: BlockDevice>(
    device: &mut D,
    runs: &[Run],
    cluster_size: u64,
    offset: u64,
    buf: &mut [u8],
) -> Result<(), Error> {
    buf.fill(0);
    if buf.is_empty() {
        return Ok(());
    }
    let end = offset
        .checked_add(buf.len() as u64)
        .ok_or(Error::InvalidArgument)?;
    for run in runs {
        let run_start = run
            .vcn
            .checked_mul(cluster_size)
            .ok_or(Error::Corrupt("run start overflow"))?;
        let run_end = run_start
            .checked_add(run.clusters.saturating_mul(cluster_size))
            .ok_or(Error::Corrupt("run end overflow"))?;
        if run_end <= offset || run_start >= end {
            continue;
        }
        let seg_start = run_start.max(offset);
        let seg_end = run_end.min(end);
        let seg_len = (seg_end - seg_start) as usize;
        let dst_start = (seg_start - offset) as usize;
        if let Some(lcn) = run.lcn {
            let disk_offset = lcn
                .checked_mul(cluster_size)
                .and_then(|v| v.checked_add(seg_start - run_start))
                .ok_or(Error::Corrupt("disk offset overflow"))?;
            device.read(disk_offset, &mut buf[dst_start..dst_start + seg_len])?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_extension_is_case_insensitive() {
        assert!(is_iso_file_name("ubuntu.iso"));
        assert!(is_iso_file_name("Ubuntu.ISO"));
        assert!(is_iso_file_name("a.Iso"));
        assert!(!is_iso_file_name(".iso"));
        assert!(!is_iso_file_name("iso"));
        assert!(!is_iso_file_name("notes.txt"));
        assert!(is_iso_file_name("образ.iso"));
    }

    #[test]
    fn boot_sector_detection() {
        let mut b = [0u8; 512];
        assert!(!is_ntfs_boot_sector(&b));
        b[3..11].copy_from_slice(b"NTFS    ");
        b[510] = 0x55;
        b[511] = 0xAA;
        assert!(is_ntfs_boot_sector(&b));
    }

    #[test]
    fn record_size_uses_negative_power_of_two() {
        assert_eq!(record_size(-10, 4096).unwrap(), 1024);
        assert_eq!(record_size(1, 4096).unwrap(), 4096);
        assert!(record_size(0, 4096).is_err());
    }
}
