//! Device-mapper linear tables mapping an ISO file's NTFS extents.
//!
//! Linux device-mapper works in 512-byte sectors and its linear target maps a
//! range of virtual sectors to a contiguous range of sectors on another block
//! device. NTFS extents are relative to the start of the NTFS partition, which
//! is the origin that device-mapper uses when the partition is named in the
//! table.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use vader_ntfs::Extent;

/// Device-mapper sector size in bytes.
pub const SECTOR_SIZE: u64 = 512;

/// Largest size accepted by a single dm-linear table line.
const MAX_SECTORS_PER_LINE: u64 = 1u64 << 40;

/// Errors while building a device-mapper table.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum DmError {
    /// The file has no physical extents.
    Empty,
    /// An extent is not aligned to a 512-byte sector in a way the linear
    /// target can represent.
    Unaligned,
    /// The table would overflow the sector counter or exceed dm-linear's
    /// per-target limit.
    Overflow,
}

/// Format an NTFS volume serial as the UUID udev and blkid report.
pub fn uuid_for_serial(serial: u64) -> String {
    format!("{serial:016X}")
}

/// Build `dmsetup` linear table lines for `extents`.
///
/// `target` is the backing device written into each line, typically
/// `/dev/disk/by-uuid/<uuid>`; it is resolved by `dmsetup` when the table is
/// loaded inside the initramfs. Every extent must start on a sector boundary.
/// All extents except the last must have a sector-aligned length; the last
/// extent is rounded up to cover the file's final partial sector.
pub fn table(extents: &[Extent], target: &str) -> Result<Vec<String>, DmError> {
    let mut lines = Vec::new();
    let mut virtual_sector: u64 = 0;
    let non_empty = extents.iter().filter(|extent| extent.len > 0).count();
    if non_empty == 0 {
        return Err(DmError::Empty);
    }

    let mut seen = 0usize;
    for extent in extents.iter().filter(|extent| extent.len > 0) {
        seen += 1;
        if extent.offset % SECTOR_SIZE != 0 {
            return Err(DmError::Unaligned);
        }
        let start_sector = extent.offset / SECTOR_SIZE;
        let is_last = seen == non_empty;
        let sectors = if extent.len % SECTOR_SIZE == 0 {
            extent.len / SECTOR_SIZE
        } else if is_last {
            extent.len.div_ceil(SECTOR_SIZE)
        } else {
            return Err(DmError::Unaligned);
        };
        if sectors > MAX_SECTORS_PER_LINE {
            return Err(DmError::Overflow);
        }
        if virtual_sector.checked_add(sectors).is_none() {
            return Err(DmError::Overflow);
        }
        lines.push(format!(
            "{virtual_sector} {sectors} linear {target} {start_sector}"
        ));
        virtual_sector += sectors;
    }
    Ok(lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn extent(offset: u64, len: u64) -> Extent {
        Extent { offset, len }
    }

    #[test]
    fn formats_volume_uuid_as_uppercase_hex() {
        assert_eq!(uuid_for_serial(0x088E_A7E0_469F_BE94), "088EA7E0469FBE94");
        assert_eq!(uuid_for_serial(0x1234), "0000000000001234");
    }

    #[test]
    fn maps_contiguous_file_with_one_line() {
        let uuid = uuid_for_serial(0x088E_A7E0_469F_BE94);
        let target = format!("/dev/disk/by-uuid/{uuid}");
        let lines = table(&[extent(4096, 6_291_699_712)], &target).unwrap();
        assert_eq!(
            lines,
            alloc::vec![format!(
                "0 12288476 linear /dev/disk/by-uuid/088EA7E0469FBE94 8"
            )]
        );
    }

    #[test]
    fn maps_fragmented_file_with_sequential_virtual_sectors() {
        let lines = table(
            &[
                extent(0x1000, 0x2000),
                extent(0x10000, 0x200),
                extent(0x20000, 0x600),
            ],
            "/dev/sda2",
        )
        .unwrap();
        assert_eq!(
            lines,
            alloc::vec![
                String::from("0 16 linear /dev/sda2 8"),
                String::from("16 1 linear /dev/sda2 128"),
                String::from("17 3 linear /dev/sda2 256"),
            ]
        );
    }

    #[test]
    fn rounds_up_last_extent_to_whole_sector() {
        let lines = table(&[extent(0, 2048), extent(4096, 1025)], "/dev/vda2").unwrap();
        assert_eq!(
            lines,
            alloc::vec![
                String::from("0 4 linear /dev/vda2 0"),
                String::from("4 3 linear /dev/vda2 8"),
            ]
        );
    }

    #[test]
    fn skips_empty_extents_and_rejects_bad_inputs() {
        assert_eq!(table(&[], "/dev/sda2"), Err(DmError::Empty));
        assert_eq!(table(&[extent(0, 0)], "/dev/sda2"), Err(DmError::Empty));
        assert_eq!(
            table(&[extent(100, 512)], "/dev/sda2"),
            Err(DmError::Unaligned)
        );
        assert_eq!(
            table(&[extent(0, 1000), extent(4096, 512)], "/dev/sda2"),
            Err(DmError::Unaligned)
        );
        let lines = table(&[extent(0, 0), extent(512, 1024)], "/dev/sda2").unwrap();
        assert_eq!(lines, alloc::vec![String::from("0 2 linear /dev/sda2 1")]);
    }
}
