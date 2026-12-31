//! Read-only ISO 9660 reader used by Vader to locate kernels and initrds
//! inside ISO images stored on the NTFS data volume.
//!
//! Supports:
//! - the Primary Volume Descriptor and a 2048-byte logical block size;
//! - Rock Ridge names through SUSP (`NM`, `CE`, `SP`, `ST`) for POSIX paths;
//! - Joliet supplementary descriptors as a fallback when Rock Ridge is absent;
//! - plain ISO 9660 identifiers (`NAME.EXT;1`) as the last resort;
//! - multi-extent files (ISO level 3).
//!
//! The reader works over a small random-access [`ReadAt`] trait so the same
//! code runs on the host (tests, tools) and in the UEFI application on top of
//! the NTFS reader.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

/// ISO 9660 logical block size supported by Vader.
pub const LOGICAL_BLOCK_SIZE: u64 = 2048;

/// Maximum number of volume descriptors scanned starting at sector 16.
const MAX_DESCRIPTORS: usize = 32;

/// Maximum size of a SUSP continuation area accepted from an image.
const MAX_SUSP_AREA: usize = 1 << 20;

/// Errors returned by the ISO reader.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// The underlying random-access source failed.
    Io,
    /// The image is not a valid or supported ISO 9660 filesystem.
    Corrupt(&'static str),
    /// The requested operation is not valid for the given entry.
    InvalidArgument,
}

/// Random-access byte source for an ISO image.
pub trait ReadAt {
    /// Fill `buf` with bytes starting at `offset` within the ISO image.
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), Error>;
}

impl ReadAt for &[u8] {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
        let start = usize::try_from(offset).map_err(|_| Error::Io)?;
        let end = start.checked_add(buf.len()).ok_or(Error::Io)?;
        let bytes = self.get(start..end).ok_or(Error::Io)?;
        buf.copy_from_slice(bytes);
        Ok(())
    }
}

impl ReadAt for Vec<u8> {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
        (self.as_slice()).read_at(offset, buf)
    }
}

/// A contiguous run of bytes stored on the ISO image.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct IsoExtent {
    /// Logical block address (in 2048-byte blocks) of the first byte.
    pub lba: u32,
    /// Number of bytes in this run.
    pub len: u32,
}

/// A file or directory found on an ISO image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IsoFile {
    /// Name without path components, in the filesystem's preferred encoding.
    pub name: String,
    /// Logical size in bytes.
    pub size: u64,
    /// True for directories.
    pub is_dir: bool,
    /// Data runs backing the entry. Regular files have one run unless they
    /// are stored as multi-extent ISO level 3 files.
    pub extents: Vec<IsoExtent>,
}

/// Name encoding selected for directory records.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum NameEncoding {
    Iso,
    Joliet,
}

#[derive(Clone, Debug)]
enum RecordName {
    Current,
    Parent,
    Normal(String),
}

struct ParsedRecord {
    extent: u32,
    size: u32,
    flags: u8,
    name: RecordName,
}

/// A byte-range replacement applied to an ISO image in memory at boot time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IsoPatch {
    /// Byte offset from the start of the ISO image.
    pub offset: u64,
    /// Replacement bytes for this range.
    pub data: Vec<u8>,
}

/// An opened ISO 9660 image.
pub struct IsoImage<R: ReadAt> {
    reader: R,
    volume_label: String,
    root: IsoFile,
    rock_ridge: bool,
    joliet: bool,
    encoding: NameEncoding,
    udf: bool,
}

fn le16(data: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([data[off], data[off + 1]])
}

fn le32(data: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]])
}

/// Offset of the system use area inside a directory record.
fn system_use_offset(name_len: usize) -> usize {
    // The identifier starts at 33. A padding byte follows an even-length name
    // so that the system use area starts at an even offset.
    if name_len % 2 == 0 {
        33 + name_len + 1
    } else {
        33 + name_len
    }
}

fn trim_spaces(bytes: &[u8]) -> &[u8] {
    let mut end = bytes.len();
    while end > 0 && (bytes[end - 1] == b' ' || bytes[end - 1] == 0) {
        end -= 1;
    }
    &bytes[..end]
}

fn decode_iso_name(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let end = text.find(';').unwrap_or(text.len());
    let mut name = String::from(text[..end].trim_end_matches('.'));
    // Space-padded identifiers are not expected inside a record, but be safe.
    while name.ends_with(' ') {
        name.pop();
    }
    name
}

fn decode_joliet_name(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
        .collect();
    let mut text = String::new();
    for ch in char::decode_utf16(units.iter().copied()) {
        text.push(ch.unwrap_or(char::REPLACEMENT_CHARACTER));
    }
    // Joliet file identifiers may still carry the ";1" version suffix.
    if let Some(end) = text.find(';') {
        text.truncate(end);
    }
    let trimmed = text.trim_end_matches('.');
    if trimmed.len() != text.len() {
        text.truncate(trimmed.len());
    }
    text
}

fn root_from_descriptor(descriptor: &[u8]) -> Result<(u32, u32), Error> {
    let record = descriptor
        .get(156..156 + 34)
        .ok_or(Error::Corrupt("volume descriptor too short"))?;
    if record[0] < 34 || record[32] != 1 || record[33] != 0 {
        return Err(Error::Corrupt("invalid root directory record"));
    }
    let extent = le32(record, 2);
    let size = le32(record, 10);
    if record[25] & 0x02 == 0 {
        return Err(Error::Corrupt("root record is not a directory"));
    }
    Ok((extent, size))
}

fn is_joliet_descriptor(descriptor: &[u8]) -> bool {
    let escape = &descriptor[88..120];
    escape.starts_with(b"%/@") || escape.starts_with(b"%/C") || escape.starts_with(b"%/E")
}

/// Scan the volume recognition sequence after the ISO 9660 descriptors for a
/// UDF announcement (`BEA01` / `NSR02` / `NSR03`).
fn detect_udf<R: ReadAt>(reader: &mut R) -> bool {
    let mut block = [0u8; LOGICAL_BLOCK_SIZE as usize];
    for sector in 16..(16 + MAX_DESCRIPTORS as u64) {
        if reader
            .read_at(sector * LOGICAL_BLOCK_SIZE, &mut block)
            .is_err()
        {
            return false;
        }
        if matches!(&block[1..6], b"BEA01" | b"NSR02" | b"NSR03") {
            return true;
        }
    }
    false
}

fn detect_rock_ridge<R: ReadAt>(reader: &mut R, root_extent: u32) -> Result<bool, Error> {
    let mut block = [0u8; LOGICAL_BLOCK_SIZE as usize];
    reader.read_at(root_extent as u64 * LOGICAL_BLOCK_SIZE, &mut block)?;
    let rec_len = block[0] as usize;
    if rec_len < 34 || rec_len > block.len() {
        return Ok(false);
    }
    let name_len = block[32] as usize;
    let mut pos = system_use_offset(name_len);
    while pos + 4 <= rec_len {
        let sig = &block[pos..pos + 2];
        let len = block[pos + 2] as usize;
        if len < 4 || pos + len > rec_len {
            break;
        }
        if sig == b"SP" && len >= 7 && block[pos + 4] == 0xBE && block[pos + 5] == 0xEF {
            return Ok(true);
        }
        if sig == b"ST" {
            break;
        }
        pos += len;
    }
    Ok(false)
}

impl<R: ReadAt> IsoImage<R> {
    /// Open an ISO image and parse its volume descriptors.
    pub fn open(mut reader: R) -> Result<Self, Error> {
        let mut pvd_root: Option<(u32, u32)> = None;
        let mut joliet_root: Option<(u32, u32)> = None;
        let mut volume_label = String::new();

        let mut descriptor = [0u8; LOGICAL_BLOCK_SIZE as usize];
        let mut found_terminator = false;
        for index in 0..MAX_DESCRIPTORS {
            let sector = 16 + index as u64;
            reader.read_at(sector * LOGICAL_BLOCK_SIZE, &mut descriptor)?;
            if &descriptor[1..6] != b"CD001" {
                if index == 0 {
                    return Err(Error::Corrupt("not an ISO 9660 image"));
                }
                break;
            }
            match descriptor[0] {
                1 => {
                    let block_size = le16(&descriptor, 128);
                    if block_size as u64 != LOGICAL_BLOCK_SIZE {
                        return Err(Error::Corrupt("unsupported logical block size"));
                    }
                    pvd_root = Some(root_from_descriptor(&descriptor)?);
                    volume_label =
                        String::from_utf8_lossy(trim_spaces(&descriptor[40..72])).into_owned();
                }
                2 => {
                    if joliet_root.is_none() && is_joliet_descriptor(&descriptor) {
                        joliet_root = Some(root_from_descriptor(&descriptor)?);
                    }
                }
                255 => {
                    found_terminator = true;
                    break;
                }
                _ => {}
            }
        }
        if pvd_root.is_none() && !found_terminator {
            return Err(Error::Corrupt("missing primary volume descriptor"));
        }
        let udf = detect_udf(&mut reader);

        let (pvd_extent, pvd_size) =
            pvd_root.ok_or(Error::Corrupt("missing primary volume descriptor"))?;
        let rock_ridge = detect_rock_ridge(&mut reader, pvd_extent)?;

        let (root_extent, root_size, joliet, encoding) = if !rock_ridge {
            if let Some((extent, size)) = joliet_root {
                (extent, size, true, NameEncoding::Joliet)
            } else {
                (pvd_extent, pvd_size, false, NameEncoding::Iso)
            }
        } else {
            (pvd_extent, pvd_size, false, NameEncoding::Iso)
        };

        let root = IsoFile {
            name: String::new(),
            size: root_size as u64,
            is_dir: true,
            extents: vec![IsoExtent {
                lba: root_extent,
                len: root_size,
            }],
        };

        Ok(Self {
            reader,
            volume_label,
            root,
            rock_ridge,
            joliet,
            encoding,
            udf,
        })
    }

    /// True when the volume recognition sequence announces a UDF volume.
    ///
    /// Windows install media carry only a minimal ISO 9660 descriptor and
    /// store their files in the UDF filesystem.
    pub fn has_udf(&self) -> bool {
        self.udf
    }

    /// Volume identifier from the primary volume descriptor.
    pub fn volume_label(&self) -> &str {
        &self.volume_label
    }

    /// True when Rock Ridge names are in use.
    pub fn has_rock_ridge(&self) -> bool {
        self.rock_ridge
    }

    /// True when the Joliet supplementary descriptor is in use.
    pub fn has_joliet(&self) -> bool {
        self.joliet
    }

    /// Root directory entry.
    pub fn root(&self) -> &IsoFile {
        &self.root
    }

    /// Access the underlying byte source.
    pub fn reader_mut(&mut self) -> &mut R {
        &mut self.reader
    }

    /// Consume the image and return the underlying byte source.
    pub fn into_inner(self) -> R {
        self.reader
    }

    fn suspend_name(&mut self, area: &[u8], name: &mut String, depth: u8) -> Result<(), Error> {
        if depth > 4 {
            return Err(Error::Corrupt("SUSP continuation nested too deeply"));
        }
        let mut pos = 0usize;
        while pos + 4 <= area.len() {
            let sig = &area[pos..pos + 2];
            let len = area[pos + 2] as usize;
            if len < 4 || pos + len > area.len() {
                break;
            }
            let entry = &area[pos..pos + len];
            pos += len;
            match sig {
                b"NM" => {
                    if len < 5 {
                        continue;
                    }
                    let flags = entry[4];
                    if flags & 0x02 != 0 {
                        name.push('.');
                    } else if flags & 0x04 != 0 {
                        name.push_str("..");
                    } else {
                        name.push_str(&String::from_utf8_lossy(&entry[5..]));
                    }
                }
                b"CE" => {
                    // CE carries each 32-bit field in both byte orders:
                    // block (5-12), offset (13-20), length (21-28).
                    if len < 28 {
                        return Err(Error::Corrupt("short SUSP continuation entry"));
                    }
                    let block = le32(entry, 4) as u64;
                    let offset = le32(entry, 12) as u64;
                    let cont_len = le32(entry, 20) as usize;
                    if cont_len > MAX_SUSP_AREA {
                        return Err(Error::Corrupt("SUSP continuation area too large"));
                    }
                    let mut continuation = vec![0u8; cont_len];
                    self.reader
                        .read_at(block * LOGICAL_BLOCK_SIZE + offset, &mut continuation)?;
                    self.suspend_name(&continuation, name, depth + 1)?;
                }
                b"ST" => break,
                _ => {}
            }
        }
        Ok(())
    }

    fn parse_record(&mut self, record: &[u8]) -> Result<ParsedRecord, Error> {
        if record.len() < 34 {
            return Err(Error::Corrupt("directory record too short"));
        }
        let extent = le32(record, 2);
        let size = le32(record, 10);
        let flags = record[25];
        let name_len = record[32] as usize;
        let name_end = 33usize
            .checked_add(name_len)
            .ok_or(Error::Corrupt("invalid identifier length"))?;
        if name_end > record.len() {
            return Err(Error::Corrupt("identifier runs past directory record"));
        }
        let raw_name = &record[33..name_end];
        if name_len == 1 && raw_name[0] == 0 {
            return Ok(ParsedRecord {
                extent,
                size,
                flags,
                name: RecordName::Current,
            });
        }
        if name_len == 1 && raw_name[0] == 1 {
            return Ok(ParsedRecord {
                extent,
                size,
                flags,
                name: RecordName::Parent,
            });
        }

        let fallback = match self.encoding {
            NameEncoding::Iso => decode_iso_name(raw_name),
            NameEncoding::Joliet => decode_joliet_name(raw_name),
        };
        let mut name = None;
        if self.rock_ridge {
            let su_offset = system_use_offset(name_len);
            if su_offset < record.len() {
                let mut rr_name = String::new();
                self.suspend_name(&record[su_offset..], &mut rr_name, 0)?;
                if !rr_name.is_empty() {
                    name = Some(rr_name);
                }
            }
        }
        Ok(ParsedRecord {
            extent,
            size,
            flags,
            name: RecordName::Normal(name.unwrap_or(fallback)),
        })
    }

    fn read_extents(
        &mut self,
        extents: &[IsoExtent],
        offset: u64,
        buf: &mut [u8],
    ) -> Result<usize, Error> {
        let mut done = 0usize;
        let mut skip = offset;
        for extent in extents {
            let extent_len = extent.len as u64;
            if skip >= extent_len {
                skip -= extent_len;
                continue;
            }
            let extent_offset = skip;
            skip = 0;
            let available = (extent_len - extent_offset) as usize;
            let take = available.min(buf.len() - done);
            if take == 0 {
                break;
            }
            let byte_offset = extent.lba as u64 * LOGICAL_BLOCK_SIZE + extent_offset;
            self.reader
                .read_at(byte_offset, &mut buf[done..done + take])?;
            done += take;
            if done == buf.len() {
                break;
            }
        }
        Ok(done)
    }

    /// List the entries of a directory. The `.` and `..` records are omitted.
    pub fn list(&mut self, dir: &IsoFile) -> Result<Vec<IsoFile>, Error> {
        if !dir.is_dir {
            return Err(Error::InvalidArgument);
        }
        let size = usize::try_from(dir.size).map_err(|_| Error::Corrupt("directory too large"))?;
        let mut data = vec![0u8; size];
        let read = self.read_extents(&dir.extents, 0, &mut data)?;
        if read != size {
            return Err(Error::Corrupt("truncated directory data"));
        }

        let block = LOGICAL_BLOCK_SIZE as usize;
        let mut entries: Vec<IsoFile> = Vec::new();
        let mut pending_multi = false;
        let mut pos = 0usize;
        while pos < data.len() {
            let rec_len = data[pos] as usize;
            if rec_len == 0 {
                pos = (pos / block + 1) * block;
                continue;
            }
            if rec_len < 34 || pos + rec_len > data.len() {
                return Err(Error::Corrupt("invalid directory record length"));
            }
            let record = &data[pos..pos + rec_len];
            pos += rec_len;
            let parsed = self.parse_record(record)?;
            let name = match parsed.name {
                RecordName::Current => continue,
                RecordName::Parent => {
                    pending_multi = false;
                    continue;
                }
                RecordName::Normal(name) => name,
            };
            let extent = IsoExtent {
                lba: parsed.extent,
                len: parsed.size,
            };
            if pending_multi {
                if let Some(last) = entries.last_mut() {
                    if last.name == name && !last.is_dir {
                        last.extents.push(extent);
                        last.size += parsed.size as u64;
                        pending_multi = parsed.flags & 0x80 != 0;
                        continue;
                    }
                }
            }
            entries.push(IsoFile {
                name,
                size: parsed.size as u64,
                is_dir: parsed.flags & 0x02 != 0,
                extents: vec![extent],
            });
            pending_multi = parsed.flags & 0x80 != 0;
        }
        Ok(entries)
    }

    /// Resolve a `/` or `\` separated path relative to the volume root.
    ///
    /// Matching prefers exact names and falls back to ASCII case-insensitive
    /// comparison, which keeps lookups working for plain ISO 9660 images.
    pub fn lookup(&mut self, path: &str) -> Result<Option<IsoFile>, Error> {
        let mut current = self.root.clone();
        for component in path
            .split(['/', '\\'])
            .filter(|c| !c.is_empty() && *c != ".")
        {
            if !current.is_dir {
                return Ok(None);
            }
            let entries = self.list(&current)?;
            let found = entries.iter().find(|e| e.name == component).or_else(|| {
                entries
                    .iter()
                    .find(|e| e.name.eq_ignore_ascii_case(component))
            });
            match found {
                Some(entry) => current = entry.clone(),
                None => return Ok(None),
            }
        }
        Ok(Some(current))
    }

    /// Read up to `buf.len()` bytes of a file starting at `offset`.
    pub fn read_file_at(
        &mut self,
        file: &IsoFile,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<usize, Error> {
        if file.is_dir {
            return Err(Error::InvalidArgument);
        }
        if offset >= file.size {
            return Ok(0);
        }
        let available = (file.size - offset).min(buf.len() as u64) as usize;
        self.read_extents(&file.extents, offset, &mut buf[..available])
    }

    /// Build a patch that adds a Rock Ridge file entry to the volume root.
    ///
    /// The entry points at `target_lba`/`target_size` in the same image and
    /// can be used to expose a range of the image as a synthetic file without
    /// moving any existing bytes. The new directory record is written into
    /// unused space at the end of a root directory block.
    pub fn root_alias_patch(
        &mut self,
        iso_name: &[u8],
        rock_ridge_name: &[u8],
        target_lba: u32,
        target_size: u32,
    ) -> Result<IsoPatch, Error> {
        if !self.rock_ridge {
            return Err(Error::InvalidArgument);
        }
        if iso_name.is_empty() || iso_name.len() > 255 {
            return Err(Error::InvalidArgument);
        }
        if rock_ridge_name.is_empty() || rock_ridge_name.len() > 250 {
            return Err(Error::InvalidArgument);
        }
        let name_len = iso_name.len();
        let name_pad = usize::from(name_len % 2 == 0);
        let susp_len = 5 + rock_ridge_name.len();
        let record_len = (33 + name_len + name_pad + susp_len + 1) & !1;
        if record_len > 255 {
            return Err(Error::InvalidArgument);
        }

        let root = self.root.clone();
        let extent = root
            .extents
            .first()
            .ok_or(Error::Corrupt("root directory has no extent"))?;
        let root_lba = extent.lba;
        let root_size = usize::try_from(root.size).map_err(|_| Error::Corrupt("root too large"))?;
        let block_count = root_size.div_ceil(LOGICAL_BLOCK_SIZE as usize);
        let mut block = [0u8; LOGICAL_BLOCK_SIZE as usize];
        let mut date = None;
        for block_index in 0..block_count {
            let offset = (u64::from(root_lba) + block_index as u64) * LOGICAL_BLOCK_SIZE;
            self.reader.read_at(offset, &mut block)?;
            if date.is_none() {
                if block[0] < 34 {
                    return Err(Error::Corrupt("invalid root directory record"));
                }
                let mut value = [0u8; 7];
                value.copy_from_slice(&block[18..25]);
                date = Some(value);
            }
            let mut used = 0usize;
            while used < block.len() && block[used] != 0 {
                let len = block[used] as usize;
                if len < 34 || used + len > block.len() {
                    return Err(Error::Corrupt("invalid root directory record length"));
                }
                used += len;
            }
            if used < block.len()
                && block.len() - used >= record_len
                && block[used..].iter().all(|&byte| byte == 0)
            {
                let mut record = vec![0u8; record_len];
                record[0] = record_len as u8;
                record[2..6].copy_from_slice(&target_lba.to_le_bytes());
                record[6..10].copy_from_slice(&target_lba.to_be_bytes());
                record[10..14].copy_from_slice(&target_size.to_le_bytes());
                record[14..18].copy_from_slice(&target_size.to_be_bytes());
                record[18..25].copy_from_slice(&date.unwrap_or([0; 7]));
                record[28..30].copy_from_slice(&1u16.to_le_bytes());
                record[30..32].copy_from_slice(&1u16.to_be_bytes());
                record[32] = name_len as u8;
                record[33..33 + name_len].copy_from_slice(iso_name);
                let susp = 33 + name_len + name_pad;
                record[susp..susp + 2].copy_from_slice(b"NM");
                record[susp + 2] = susp_len as u8;
                record[susp + 3] = 1;
                record[susp + 4] = 0;
                record[susp + 5..susp + susp_len].copy_from_slice(rock_ridge_name);
                return Ok(IsoPatch {
                    offset: offset + used as u64,
                    data: record,
                });
            }
        }
        Err(Error::Corrupt("no space in root directory"))
    }

    /// Read a whole file into memory.
    pub fn read_file(&mut self, file: &IsoFile) -> Result<Vec<u8>, Error> {
        if file.is_dir {
            return Err(Error::InvalidArgument);
        }
        let size = usize::try_from(file.size).map_err(|_| Error::Corrupt("file too large"))?;
        let mut data = vec![0u8; size];
        let read = self.read_extents(&file.extents, 0, &mut data)?;
        if read != size {
            return Err(Error::Corrupt("truncated file data"));
        }
        Ok(data)
    }
}
