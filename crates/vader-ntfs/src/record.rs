//! On-disk NTFS structures needed for read-only access.
//!
//! This module knows about update sequence (fixup) arrays, attribute headers,
//! data runs and `$FILE_NAME` index entries. It has no I/O and no dependency on
//! `std` or UEFI, which makes it easy to unit test on the host.

use alloc::string::String;
use alloc::vec::Vec;

pub const ATTR_STANDARD_INFORMATION: u32 = 0x10;
pub const ATTR_ATTRIBUTE_LIST: u32 = 0x20;
pub const ATTR_FILE_NAME: u32 = 0x30;
pub const ATTR_VOLUME_NAME: u32 = 0x60;
pub const ATTR_DATA: u32 = 0x80;
pub const ATTR_INDEX_ROOT: u32 = 0x90;
pub const ATTR_INDEX_ALLOCATION: u32 = 0xA0;
pub const ATTR_BITMAP: u32 = 0xB0;
pub const ATTR_END: u32 = 0xFFFFFFFF;

pub const FILE_ATTR_DIRECTORY: u32 = 0x1000_0000;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct FormatError(pub &'static str);

fn u16_at(data: &[u8], off: usize) -> Result<u16, FormatError> {
    data.get(off..off + 2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .ok_or(FormatError("read u16 out of bounds"))
}

fn u32_at(data: &[u8], off: usize) -> Result<u32, FormatError> {
    data.get(off..off + 4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .ok_or(FormatError("read u32 out of bounds"))
}

fn u64_at(data: &[u8], off: usize) -> Result<u64, FormatError> {
    data.get(off..off + 8)
        .map(|b| u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
        .ok_or(FormatError("read u64 out of bounds"))
}

/// Apply the NTFS update sequence array (fixups) to a multi-sector record.
///
/// Returns the offset of the update sequence array so callers that need it
/// (like `INDX` blocks) can reuse the layout. The signature and length checks
/// are done by the caller; this only validates the fixup values.
pub fn apply_fixups(
    buf: &mut [u8],
    sector_size: usize,
    usa_offset: usize,
    usa_count: usize,
) -> Result<(), FormatError> {
    if sector_size < 2 || usa_count < 1 {
        return Err(FormatError("invalid fixup parameters"));
    }
    let array_len = usa_count * 2;
    let array = buf
        .get(usa_offset..usa_offset + array_len)
        .ok_or(FormatError("fixup array out of bounds"))?
        .to_vec();
    let usn = [array[0], array[1]];
    for i in 1..usa_count {
        let sector_end = i * sector_size;
        if sector_end > buf.len() {
            return Err(FormatError("fixup covers past end of record"));
        }
        let pos = sector_end - 2;
        if buf[pos] != usn[0] || buf[pos + 1] != usn[1] {
            return Err(FormatError("update sequence number mismatch"));
        }
        buf[pos] = array[i * 2];
        buf[pos + 1] = array[i * 2 + 1];
    }
    Ok(())
}

/// Validate a `FILE` record and apply its fixups in place.
pub fn fixup_file_record(buf: &mut [u8], sector_size: usize) -> Result<(), FormatError> {
    if buf.len() < 42 || &buf[0..4] != b"FILE" {
        return Err(FormatError("not a FILE record"));
    }
    let usa_offset = u16_at(buf, 4)? as usize;
    let usa_count = u16_at(buf, 6)? as usize;
    apply_fixups(buf, sector_size, usa_offset, usa_count)
}

/// Validate an `INDX` block and apply its fixups in place.
pub fn fixup_index_block(buf: &mut [u8], sector_size: usize) -> Result<(), FormatError> {
    if buf.len() < 40 || &buf[0..4] != b"INDX" {
        return Err(FormatError("not an INDX block"));
    }
    let usa_offset = u16_at(buf, 4)? as usize;
    let usa_count = u16_at(buf, 6)? as usize;
    apply_fixups(buf, sector_size, usa_offset, usa_count)
}

/// First attribute offset in a fixed-up `FILE` record.
pub fn first_attribute_offset(record: &[u8]) -> Result<usize, FormatError> {
    Ok(u16_at(record, 20)? as usize)
}

/// One decoded NTFS data run.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Run {
    /// First virtual cluster number covered by this run.
    pub vcn: u64,
    /// Logical cluster number on disk, or `None` for a sparse run.
    pub lcn: Option<u64>,
    /// Number of clusters in this run.
    pub clusters: u64,
}

/// Decode an NTFS mapping-pairs array into absolute data runs.
pub fn decode_runs(data: &[u8]) -> Result<Vec<Run>, FormatError> {
    let mut runs = Vec::new();
    let mut pos = 0usize;
    let mut vcn = 0u64;
    let mut lcn = 0i64;
    while pos < data.len() {
        let header = data[pos];
        pos += 1;
        if header == 0 {
            break;
        }
        let len_size = (header & 0x0f) as usize;
        let off_size = (header >> 4) as usize;
        if len_size == 0 || len_size > 8 || off_size > 8 {
            return Err(FormatError("invalid run header"));
        }
        if pos + len_size + off_size > data.len() {
            return Err(FormatError("run data out of bounds"));
        }
        let mut len = 0u64;
        for i in 0..len_size {
            len |= (data[pos + i] as u64) << (8 * i);
        }
        pos += len_size;
        if len == 0 {
            return Err(FormatError("zero-length run"));
        }
        let (run_lcn, clusters) = if off_size == 0 {
            (None, len)
        } else {
            let mut raw = 0i64;
            for i in 0..off_size {
                raw |= (data[pos + i] as i64) << (8 * i);
            }
            // Sign-extend the most significant byte.
            let shift = 64 - 8 * off_size;
            let delta = (raw << shift) >> shift;
            pos += off_size;
            lcn += delta;
            if lcn < 0 {
                return Err(FormatError("negative LCN"));
            }
            (Some(lcn as u64), len)
        };
        runs.push(Run {
            vcn,
            lcn: run_lcn,
            clusters,
        });
        vcn += clusters;
    }
    Ok(runs)
}

/// A decoded attribute from a file record.
#[derive(Clone, Debug)]
pub struct Attribute {
    pub kind: u32,
    /// `None` for the unnamed attribute, otherwise the attribute name.
    pub name: Option<String>,
    pub value: AttributeValue,
}

#[derive(Clone, Debug)]
pub enum AttributeValue {
    Resident {
        value: Vec<u8>,
    },
    NonResident {
        lowest_vcn: u64,
        allocated_size: u64,
        real_size: u64,
        initialized_size: u64,
        runs: Vec<Run>,
    },
}

/// Parse all attributes out of a fixed-up `FILE` record into owned values.
pub fn parse_attributes(record: &[u8]) -> Result<Vec<Attribute>, FormatError> {
    let mut attrs = Vec::new();
    let mut pos = first_attribute_offset(record)?;
    loop {
        if pos + 4 > record.len() {
            return Err(FormatError("attribute header out of bounds"));
        }
        let kind = u32_at(record, pos)?;
        if kind == ATTR_END {
            break;
        }
        if pos + 16 > record.len() {
            return Err(FormatError("attribute header out of bounds"));
        }
        let length = u32_at(record, pos + 4)? as usize;
        if length < 16 || pos + length > record.len() {
            return Err(FormatError("invalid attribute length"));
        }
        let raw = &record[pos..pos + length];
        let non_resident = raw[8] != 0;
        let name_length = raw[9] as usize;
        let name_offset = u16_at(raw, 10)? as usize;
        let name = if name_length > 0 {
            let bytes_len = name_length * 2;
            let name_bytes = raw
                .get(name_offset..name_offset + bytes_len)
                .ok_or(FormatError("attribute name out of bounds"))?;
            Some(utf16le_to_string(name_bytes))
        } else {
            None
        };

        let value = if !non_resident {
            let value_length = u32_at(raw, 16)? as usize;
            let value_offset = u16_at(raw, 20)? as usize;
            let value = raw
                .get(value_offset..value_offset + value_length)
                .ok_or(FormatError("resident value out of bounds"))?
                .to_vec();
            AttributeValue::Resident { value }
        } else {
            if raw.len() < 64 {
                return Err(FormatError("non-resident attribute too short"));
            }
            let flags = u16_at(raw, 12)?;
            let lowest_vcn = u64_at(raw, 16)?;
            let mapping_pairs_offset = u16_at(raw, 32)? as usize;
            let allocated_size = u64_at(raw, 40)?;
            let real_size = u64_at(raw, 48)?;
            let initialized_size = u64_at(raw, 56)?;
            // 0x0001 = compressed, 0x4000 = encrypted. Sparse (0x8000) files
            // may also carry a non-zero compression unit without being
            // compressed, so only the flag bits decide.
            if flags & 0x4001 != 0 {
                return Err(FormatError(
                    "compressed or encrypted attributes are not supported",
                ));
            }
            let runs = decode_runs(
                raw.get(mapping_pairs_offset..)
                    .ok_or(FormatError("mapping pairs offset out of bounds"))?,
            )?;
            AttributeValue::NonResident {
                lowest_vcn,
                allocated_size,
                real_size,
                initialized_size,
                runs,
            }
        };
        attrs.push(Attribute { kind, name, value });
        pos += length;
    }
    Ok(attrs)
}

/// Decoded `$FILE_NAME` value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileName {
    pub parent_record: u64,
    pub allocated_size: u64,
    pub real_size: u64,
    pub flags: u32,
    pub namespace: u8,
    pub name: String,
}

impl FileName {
    pub fn is_directory(&self) -> bool {
        self.flags & FILE_ATTR_DIRECTORY != 0
    }
}

/// Parse a `$FILE_NAME` attribute value (length >= 66).
pub fn parse_file_name(key: &[u8]) -> Result<FileName, FormatError> {
    if key.len() < 66 {
        return Err(FormatError("$FILE_NAME too short"));
    }
    let parent_record = u64_at(key, 0)? & 0x0000_ffff_ffff_ffff;
    let allocated_size = u64_at(key, 40)?;
    let real_size = u64_at(key, 48)?;
    let flags = u32_at(key, 56)?;
    let name_len = key[64] as usize;
    let namespace = key[65];
    let end = 66usize
        .checked_add(name_len * 2)
        .ok_or(FormatError("$FILE_NAME name overflow"))?;
    let name_bytes = key
        .get(66..end)
        .ok_or(FormatError("$FILE_NAME name out of bounds"))?;
    Ok(FileName {
        parent_record,
        allocated_size,
        real_size,
        flags,
        namespace,
        name: utf16le_to_string(name_bytes),
    })
}

/// One entry of an index (either from `$INDEX_ROOT` or an `INDX` block).
#[derive(Clone, Debug)]
pub struct IndexEntry {
    pub record: u64,
    pub file_name: Option<FileName>,
    pub has_subnode: bool,
    pub subnode_vcn: u64,
}

/// Parse the entries of an index header located at `header_offset`.
///
/// `entries_offset` is relative to the start of the index header, and
/// `total_size` covers the header plus entries.
pub fn parse_index_entries(
    block: &[u8],
    header_offset: usize,
    entries_offset: usize,
    total_size: usize,
) -> Result<Vec<IndexEntry>, FormatError> {
    let mut entries = Vec::new();
    let mut pos = header_offset
        .checked_add(entries_offset)
        .ok_or(FormatError("index entries offset overflow"))?;
    let end_limit = header_offset
        .checked_add(total_size)
        .ok_or(FormatError("index total size overflow"))?
        .min(block.len());
    while pos + 16 <= end_limit {
        let record_ref = u64_at(block, pos)?;
        let entry_len = u16_at(block, pos + 8)? as usize;
        let key_len = u16_at(block, pos + 10)? as usize;
        let flags = u16_at(block, pos + 12)?;
        if entry_len < 16 || pos + entry_len > end_limit {
            return Err(FormatError("invalid index entry length"));
        }
        let last = flags & 0x02 != 0;
        let has_subnode = flags & 0x01 != 0;
        let key_start = pos + 16;
        let key_end = key_start
            .checked_add(key_len)
            .ok_or(FormatError("index key overflow"))?;
        let file_name = if !last && key_len >= 66 && key_end <= pos + entry_len {
            Some(parse_file_name(&block[key_start..key_end])?)
        } else {
            None
        };
        let subnode_vcn = if has_subnode && entry_len >= 24 {
            u64_at(block, pos + entry_len - 8)?
        } else {
            0
        };
        entries.push(IndexEntry {
            record: record_ref & 0x0000_ffff_ffff_ffff,
            file_name,
            has_subnode,
            subnode_vcn,
        });
        if last {
            break;
        }
        pos += entry_len;
    }
    Ok(entries)
}

/// Decode UTF-16LE bytes, replacing unpaired surrogates with U+FFFD.
pub fn utf16le_to_string(bytes: &[u8]) -> String {
    let mut units = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        units.push(u16::from_le_bytes([pair[0], pair[1]]));
    }
    char::decode_utf16(units.into_iter())
        .map(|r| r.unwrap_or('\u{FFFD}'))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_positive_and_negative_run_deltas() {
        // Length 0x21 clusters, 3-byte offset 0x012345.
        let data = [0x32, 0x21, 0x00, 0x45, 0x23, 0x01, 0x00];
        let runs = decode_runs(&data).unwrap();
        assert_eq!(
            runs,
            vec![Run {
                vcn: 0,
                lcn: Some(0x12345),
                clusters: 0x21
            }]
        );

        // Delta encoding: LCN 0x10, then 2 clusters at LCN 0x08 (delta -8).
        let data2 = [0x11, 0x21, 0x10, 0x11, 0x02, 0xf8, 0x00];
        let runs2 = decode_runs(&data2).unwrap();
        assert_eq!(runs2.len(), 2);
        assert_eq!(runs2[0].lcn, Some(0x10));
        assert_eq!(runs2[1].lcn, Some(0x08));
        assert_eq!(runs2[1].vcn, 0x21);
        assert_eq!(runs2[1].clusters, 2);
    }

    #[test]
    fn decodes_sparse_runs() {
        let data = [0x01, 0x05, 0x11, 0x03, 0x20, 0x00];
        let runs = decode_runs(&data).unwrap();
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].lcn, None);
        assert_eq!(runs[0].clusters, 5);
        assert_eq!(runs[1].lcn, Some(0x20));
        assert_eq!(runs[1].clusters, 3);
        assert_eq!(runs[1].vcn, 5);
    }

    #[test]
    fn fixups_replace_last_two_bytes_of_each_sector() {
        let mut buf = vec![0u8; 1024];
        // Two sectors of 512 bytes; USN 0xAA55 at offset 0x30.
        buf[0x30] = 0x55;
        buf[0x31] = 0xAA;
        buf[0x32] = 0x11;
        buf[0x33] = 0x22;
        buf[0x34] = 0x33;
        buf[0x35] = 0x44;
        buf[510] = 0x55;
        buf[511] = 0xAA;
        buf[1022] = 0x55;
        buf[1023] = 0xAA;
        apply_fixups(&mut buf, 512, 0x30, 3).unwrap();
        assert_eq!(&buf[510..512], &[0x11, 0x22]);
        assert_eq!(&buf[1022..1024], &[0x33, 0x44]);
        // A corrupted sector tail must fail.
        buf[1022] = 0;
        assert!(apply_fixups(&mut buf, 512, 0x30, 3).is_err());
    }

    #[test]
    fn parses_file_name_attribute() {
        let mut key = vec![0u8; 66 + 10];
        key[0..8].copy_from_slice(&(5u64 | (3u64 << 48)).to_le_bytes());
        key[40..48].copy_from_slice(&4096u64.to_le_bytes());
        key[48..56].copy_from_slice(&1234u64.to_le_bytes());
        key[56..60].copy_from_slice(&FILE_ATTR_DIRECTORY.to_le_bytes());
        key[64] = 5;
        key[65] = 1;
        for (i, ch) in "hello".encode_utf16().enumerate() {
            key[66 + i * 2..68 + i * 2].copy_from_slice(&ch.to_le_bytes());
        }
        let name = parse_file_name(&key).unwrap();
        assert_eq!(name.name, "hello");
        assert_eq!(name.parent_record, 5);
        assert_eq!(name.real_size, 1234);
        assert!(name.is_directory());
        assert_eq!(name.namespace, 1);
    }
}
