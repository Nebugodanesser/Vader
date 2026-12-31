//! Minimal read-only SquashFS reader used for Alpine's `modloop` images.
//!
//! Alpine keeps its kernel modules in a SquashFS image on the ISO. The
//! standard ISO initrd does not include `ntfs3`, so Vader extracts `ntfs3.ko`
//! from `modloop-lts` before starting the kernel. Only the pieces required for
//! that lookup are implemented: SquashFS 4.0 metadata and data blocks with XZ
//! compression, directories, regular files and fragment tables.
//!
//! Everything operates on an [`IsoView`] by file range, so a large modloop is
//! never loaded into memory as a whole.

use alloc::string::String;
use alloc::vec::Vec;

use vader_iso::Error as IsoError;

use crate::deb;
use crate::profile::IsoView;

const MAGIC: u32 = 0x7371_7368; // "hsqs" in little endian
const SUPERBLOCK_LEN: usize = 96;
const METADATA_SIZE: usize = 8192;
const XZ_COMPRESSION: u16 = 4;
const INVALID_FRAGMENT: u32 = 0xffff_ffff;
const MAX_METADATA_BLOCK: usize = 16 * 1024;
const MAX_FILE_SIZE: u64 = 16 * 1024 * 1024;

/// Why a SquashFS file could not be extracted.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// The image does not start with the SquashFS magic.
    NotSquashfs,
    /// The image uses a SquashFS version or compression not supported here.
    Unsupported(&'static str),
    /// The filesystem structure is malformed.
    Corrupt(&'static str),
    /// Reading from the surrounding ISO failed.
    Iso(IsoError),
    /// An XZ block could not be decompressed.
    Decompress,
    /// The requested path does not exist in the image.
    NotFound,
    /// The file is larger than this reader is willing to allocate.
    TooLarge,
}

impl From<IsoError> for Error {
    fn from(err: IsoError) -> Self {
        Error::Iso(err)
    }
}

/// Extract a regular file from a SquashFS image stored as a file on the ISO.
pub fn extract_file<V: IsoView>(
    volume: &mut V,
    image_path: &str,
    inner_path: &str,
) -> Result<Vec<u8>, Error> {
    let mut fs = SquashFs::open(volume, image_path)?;
    fs.read_file(inner_path)
}

/// A single entry returned while walking a SquashFS directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub is_dir: bool,
}

/// Parse a SquashFS image and expose its files by path.
struct SquashFs<'a, V: IsoView> {
    volume: &'a mut V,
    path: String,
    block_size: usize,
    root_inode: u64,
    inode_table_start: u64,
    directory_table_start: u64,
    fragment_table_start: u64,
    fragment_count: u32,
    bytes_used: u64,
}

enum Inode {
    Dir {
        start_block: u32,
        file_size: u32,
        offset: u16,
    },
    LDir {
        start_block: u32,
        file_size: u32,
        offset: u16,
    },
    Reg {
        start_block: u64,
        file_size: u64,
        fragment: u32,
        frag_offset: u32,
        blocks: Vec<u32>,
    },
}

impl<'a, V: IsoView> SquashFs<'a, V> {
    fn open(volume: &'a mut V, image_path: &str) -> Result<Self, Error> {
        let sb = volume.read_file_range(image_path, 0, SUPERBLOCK_LEN)?;
        if le32(&sb, 0) != MAGIC {
            return Err(Error::NotSquashfs);
        }
        let block_size = le32(&sb, 12) as usize;
        let fragments = le32(&sb, 16);
        let compression = le16(&sb, 20);
        let block_log = le16(&sb, 22);
        let major = le16(&sb, 28);
        let minor = le16(&sb, 30);
        if major != 4 || minor != 0 {
            return Err(Error::Unsupported("unsupported SquashFS version"));
        }
        if compression != XZ_COMPRESSION {
            return Err(Error::Unsupported(
                "unsupported SquashFS compression (only XZ is supported)",
            ));
        }
        if block_size == 0
            || !block_size.is_power_of_two()
            || block_size > 1 << 20
            || block_log as u32 != block_size.trailing_zeros()
        {
            return Err(Error::Corrupt("invalid SquashFS block size"));
        }
        let bytes_used = le64(&sb, 40);
        if bytes_used < SUPERBLOCK_LEN as u64 {
            return Err(Error::Corrupt("invalid SquashFS size"));
        }
        Ok(Self {
            volume,
            path: String::from(image_path),
            block_size,
            root_inode: le64(&sb, 32),
            inode_table_start: le64(&sb, 64),
            directory_table_start: le64(&sb, 72),
            fragment_table_start: le64(&sb, 80),
            fragment_count: fragments,
            bytes_used,
        })
    }

    fn read_at(&mut self, offset: u64, len: usize) -> Result<Vec<u8>, Error> {
        let end = offset
            .checked_add(len as u64)
            .ok_or(Error::Corrupt("overflow"))?;
        if end > self.bytes_used {
            return Err(Error::Corrupt("read past end of SquashFS image"));
        }
        Ok(self.volume.read_file_range(&self.path, offset, len)?)
    }

    fn read_u16(&mut self, offset: u64) -> Result<u16, Error> {
        let data = self.read_at(offset, 2)?;
        Ok(u16::from_le_bytes([data[0], data[1]]))
    }

    /// Read and decompress one metadata block, returning its bytes and the
    /// offset of the next block on disk.
    fn metadata_block(&mut self, addr: u64) -> Result<(Vec<u8>, u64), Error> {
        let header = self.read_u16(addr)?;
        let stored = (header & 0x7fff) as usize;
        if stored == 0 || stored > MAX_METADATA_BLOCK {
            return Err(Error::Corrupt("invalid metadata block size"));
        }
        let raw = self.read_at(addr + 2, stored)?;
        let data = if header & 0x8000 != 0 {
            raw
        } else {
            decompress_xz(&raw)?
        };
        if data.is_empty() || data.len() > METADATA_SIZE {
            return Err(Error::Corrupt("invalid decompressed metadata block"));
        }
        Ok((data, addr + 2 + stored as u64))
    }

    /// Read `len` bytes starting at a metadata cursor `<addr, offset>`.
    fn metadata_read(
        &mut self,
        mut addr: u64,
        mut offset: usize,
        len: usize,
    ) -> Result<Vec<u8>, Error> {
        let mut out = Vec::with_capacity(len);
        while out.len() < len {
            let (block, next) = self.metadata_block(addr)?;
            if offset >= block.len() {
                return Err(Error::Corrupt("metadata offset out of range"));
            }
            let take = (len - out.len()).min(block.len() - offset);
            out.extend_from_slice(&block[offset..offset + take]);
            offset += take;
            if offset == block.len() {
                addr = next;
                offset = 0;
            }
        }
        Ok(out)
    }

    fn read_inode(&mut self, reference: u64) -> Result<Inode, Error> {
        let addr = self
            .inode_table_start
            .checked_add(reference >> 16)
            .ok_or(Error::Corrupt("inode address overflow"))?;
        let offset = (reference & 0xffff) as usize;
        let base = self.metadata_read(addr, offset, 16)?;
        let inode_type = le16(&base, 0);
        let rest_offset = offset + 16;
        match inode_type {
            1 => {
                let rest = self.metadata_read(addr, rest_offset, 16)?;
                Ok(Inode::Dir {
                    start_block: le32(&rest, 0),
                    file_size: le16(&rest, 8) as u32,
                    offset: le16(&rest, 10),
                })
            }
            8 => {
                let rest = self.metadata_read(addr, rest_offset, 24)?;
                Ok(Inode::LDir {
                    start_block: le32(&rest, 8),
                    file_size: le32(&rest, 4),
                    offset: le16(&rest, 18),
                })
            }
            2 => {
                let rest = self.metadata_read(addr, rest_offset, 16)?;
                let start_block = le32(&rest, 0) as u64;
                let fragment = le32(&rest, 4);
                let frag_offset = le32(&rest, 8);
                let file_size = le32(&rest, 12) as u64;
                let blocks = self.read_block_list(addr, rest_offset + 16, file_size, fragment)?;
                Ok(Inode::Reg {
                    start_block,
                    file_size,
                    fragment,
                    frag_offset,
                    blocks,
                })
            }
            9 => {
                let rest = self.metadata_read(addr, rest_offset, 40)?;
                let start_block = le64(&rest, 0);
                let file_size = le64(&rest, 8);
                let fragment = le32(&rest, 28);
                let frag_offset = le32(&rest, 32);
                let blocks = self.read_block_list(addr, rest_offset + 40, file_size, fragment)?;
                Ok(Inode::Reg {
                    start_block,
                    file_size,
                    fragment,
                    frag_offset,
                    blocks,
                })
            }
            3 | 10 => Err(Error::Unsupported("symlinks are not followed in SquashFS")),
            _ => Err(Error::Unsupported("unsupported SquashFS inode type")),
        }
    }

    fn read_block_list(
        &mut self,
        inode_addr: u64,
        list_offset: usize,
        file_size: u64,
        fragment: u32,
    ) -> Result<Vec<u32>, Error> {
        if file_size > MAX_FILE_SIZE {
            return Err(Error::TooLarge);
        }
        let size = file_size as usize;
        let block_count = if fragment == INVALID_FRAGMENT {
            size.div_ceil(self.block_size)
        } else {
            size / self.block_size
        };
        if block_count > 0 {
            let raw = self.metadata_read(inode_addr, list_offset, block_count * 4)?;
            let mut blocks = Vec::with_capacity(block_count);
            for chunk in raw.chunks_exact(4) {
                blocks.push(u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
            }
            Ok(blocks)
        } else {
            Ok(Vec::new())
        }
    }

    fn directory_entries(&mut self, inode: &Inode) -> Result<Vec<(String, bool, u64)>, Error> {
        let (start_block, file_size, offset) = match inode {
            Inode::Dir {
                start_block,
                file_size,
                offset,
            }
            | Inode::LDir {
                start_block,
                file_size,
                offset,
            } => (*start_block, *file_size, *offset as usize),
            Inode::Reg { .. } => return Err(Error::Corrupt("not a directory")),
        };
        if file_size < 3 {
            return Err(Error::Corrupt("invalid directory size"));
        }
        // The stored size includes the two synthetic "." and ".." entries
        // which occupy three bytes in SquashFS's logical position tracking.
        let data_len = (file_size - 3) as usize;
        let addr = self
            .directory_table_start
            .checked_add(start_block as u64)
            .ok_or(Error::Corrupt("directory address overflow"))?;
        let data = self.metadata_read(addr, offset, data_len)?;
        let mut pos = 0usize;
        let mut entries = Vec::new();
        while pos < data.len() {
            if pos + 12 > data.len() {
                return Err(Error::Corrupt("truncated directory header"));
            }
            let count = le32(&data, pos);
            let inode_block = le32(&data, pos + 4);
            let inode_base = le32(&data, pos + 8);
            pos += 12;
            if count >= 256 {
                return Err(Error::Corrupt("invalid directory entry count"));
            }
            for _ in 0..=count {
                if pos + 8 > data.len() {
                    return Err(Error::Corrupt("truncated directory entry"));
                }
                let inode_offset = le16(&data, pos);
                let inode_delta = le16(&data, pos + 2) as i16;
                let entry_type = le16(&data, pos + 4);
                let name_size = le16(&data, pos + 6) as usize + 1;
                pos += 8;
                if name_size > 256 || pos + name_size > data.len() {
                    return Err(Error::Corrupt("invalid directory name"));
                }
                let name = core::str::from_utf8(&data[pos..pos + name_size])
                    .map_err(|_| Error::Corrupt("directory name is not UTF-8"))?;
                pos += name_size;
                let _inode_number = inode_base.wrapping_add(inode_delta as u32);
                let reference = ((inode_block as u64) << 16) | inode_offset as u64;
                let is_dir = matches!(entry_type, 1 | 8);
                entries.push((String::from(name), is_dir, reference));
            }
        }
        Ok(entries)
    }

    fn lookup(&mut self, path: &str) -> Result<Inode, Error> {
        let mut inode = self.read_inode(self.root_inode)?;
        for component in path.split('/').filter(|c| !c.is_empty()) {
            let entries = self.directory_entries(&inode)?;
            let reference = entries
                .into_iter()
                .find(|(name, _, _)| name == component)
                .map(|(_, _, reference)| reference)
                .ok_or(Error::NotFound)?;
            inode = self.read_inode(reference)?;
        }
        Ok(inode)
    }

    fn read_file(&mut self, path: &str) -> Result<Vec<u8>, Error> {
        let inode = self.lookup(path)?;
        let Inode::Reg {
            mut start_block,
            file_size,
            fragment,
            frag_offset,
            blocks,
        } = inode
        else {
            return Err(Error::Corrupt("path is not a regular file"));
        };
        let size = usize::try_from(file_size).map_err(|_| Error::TooLarge)?;
        let mut out = Vec::with_capacity(size);
        for (index, size_word) in blocks.iter().copied().enumerate() {
            let stored = (size_word & 0x00ff_ffff) as usize;
            let uncompressed = size_word & 0x0100_0000 != 0;
            let remaining = size.saturating_sub(out.len());
            let expected = remaining.min(self.block_size);
            if stored == 0 {
                // A zero-length data block is a sparse hole.
                out.resize(out.len() + expected, 0);
                continue;
            }
            if stored > self.block_size {
                return Err(Error::Corrupt("data block is larger than block size"));
            }
            let raw = self.read_at(start_block, stored)?;
            let data = if uncompressed {
                raw
            } else {
                decompress_xz(&raw)?
            };
            if data.len() > self.block_size
                || (index + 1 == blocks.len()
                    && fragment == INVALID_FRAGMENT
                    && data.len() != expected)
            {
                return Err(Error::Corrupt("invalid decompressed data block size"));
            }
            start_block = start_block
                .checked_add(stored as u64)
                .ok_or(Error::Corrupt("data block address overflow"))?;
            let take = data.len().min(expected);
            out.extend_from_slice(&data[..take]);
        }
        if fragment != INVALID_FRAGMENT {
            if fragment >= self.fragment_count {
                return Err(Error::Corrupt("fragment index out of range"));
            }
            let frag_addr = self
                .fragment_table_start
                .checked_add(fragment as u64 * 16)
                .ok_or(Error::Corrupt("fragment table overflow"))?;
            let entry = self.read_at(frag_addr, 16)?;
            let frag_block = le64(&entry, 0);
            let frag_size_word = le32(&entry, 8);
            let stored = (frag_size_word & 0x00ff_ffff) as usize;
            let uncompressed = frag_size_word & 0x0100_0000 != 0;
            if stored == 0 || stored > self.block_size {
                return Err(Error::Corrupt("invalid fragment block size"));
            }
            let raw = self.read_at(frag_block, stored)?;
            let data = if uncompressed {
                raw
            } else {
                decompress_xz(&raw)?
            };
            if data.len() > self.block_size {
                return Err(Error::Corrupt("invalid decompressed fragment block"));
            }
            let tail = size
                .checked_sub(out.len())
                .ok_or(Error::Corrupt("file data exceeds declared size"))?;
            let start = frag_offset as usize;
            let end = start
                .checked_add(tail)
                .ok_or(Error::Corrupt("fragment offset overflow"))?;
            if end > data.len() {
                return Err(Error::Corrupt("fragment tail exceeds block"));
            }
            out.extend_from_slice(&data[start..end]);
        }
        if out.len() != size {
            return Err(Error::Corrupt("file size mismatch"));
        }
        Ok(out)
    }
}

fn decompress_xz(input: &[u8]) -> Result<Vec<u8>, Error> {
    deb::xz_decompress(input).map_err(|_| Error::Decompress)
}

fn le16(data: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([data[offset], data[offset + 1]])
}

fn le32(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        data[offset],
        data[offset + 1],
        data[offset + 2],
        data[offset + 3],
    ])
}

fn le64(data: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes([
        data[offset],
        data[offset + 1],
        data[offset + 2],
        data[offset + 3],
        data[offset + 4],
        data[offset + 5],
        data[offset + 6],
        data[offset + 7],
    ])
}

#[cfg(test)]
pub(crate) mod test_util {
    use alloc::collections::{BTreeMap, BTreeSet};
    use alloc::format;
    use alloc::string::String;
    use alloc::vec;
    use alloc::vec::Vec;

    use super::MAGIC;
    use crate::profile::IsoView;
    use vader_iso::Error as IsoError;

    /// In-memory file tree implementing [`IsoView`] for SquashFS tests.
    pub(crate) struct MemoryIso {
        pub(crate) files: BTreeMap<String, Vec<u8>>,
    }

    impl MemoryIso {
        pub(crate) fn new() -> Self {
            Self {
                files: BTreeMap::new(),
            }
        }
    }

    impl IsoView for MemoryIso {
        fn volume_label(&self) -> &str {
            "test"
        }

        fn has_file(&mut self, path: &str) -> Result<bool, IsoError> {
            Ok(self.files.contains_key(path))
        }

        fn list_dir(&mut self, path: &str) -> Result<Vec<String>, IsoError> {
            let prefix = format!("{}/", path.trim_end_matches('/'));
            let mut names = BTreeSet::new();
            for key in self.files.keys() {
                if let Some(rest) = key.strip_prefix(&prefix) {
                    if let Some((first, _)) = rest.split_once('/') {
                        names.insert(String::from(first));
                    } else if !rest.is_empty() {
                        names.insert(String::from(rest));
                    }
                }
            }
            Ok(names.into_iter().collect())
        }

        fn read_file(&mut self, path: &str) -> Result<Vec<u8>, IsoError> {
            self.files
                .get(path)
                .cloned()
                .ok_or(IsoError::InvalidArgument)
        }

        fn read_file_range(
            &mut self,
            path: &str,
            offset: u64,
            len: usize,
        ) -> Result<Vec<u8>, IsoError> {
            let data = self.files.get(path).ok_or(IsoError::InvalidArgument)?;
            let start = offset as usize;
            let end = start.checked_add(len).ok_or(IsoError::InvalidArgument)?;
            data.get(start..end)
                .map(|slice| slice.to_vec())
                .ok_or(IsoError::InvalidArgument)
        }
    }

    fn put_u16(out: &mut [u8], value: u16) {
        out[..2].copy_from_slice(&value.to_le_bytes());
    }

    fn put_u32(out: &mut [u8], value: u32) {
        out[..4].copy_from_slice(&value.to_le_bytes());
    }

    fn put_u64(out: &mut [u8], value: u64) {
        out[..8].copy_from_slice(&value.to_le_bytes());
    }

    fn append_u16(out: &mut Vec<u8>, value: u16) {
        out.extend_from_slice(&value.to_le_bytes());
    }

    fn append_u32(out: &mut Vec<u8>, value: u32) {
        out.extend_from_slice(&value.to_le_bytes());
    }

    fn append_u64(out: &mut Vec<u8>, value: u64) {
        out.extend_from_slice(&value.to_le_bytes());
    }

    /// Build a tiny uncompressed SquashFS 4.0 image containing one file at
    /// `modules/7.3.9-0-lts/kernel/fs/ntfs3/ntfs3.ko`.
    pub(crate) fn single_file_image(data: &[u8], with_fragment: bool) -> Vec<u8> {
        const BLOCK_SIZE: usize = 4096;
        const HEADER: usize = 96;
        let path = [
            "modules",
            "7.3.9-0-lts",
            "kernel",
            "fs",
            "ntfs3",
            "ntfs3.ko",
        ];
        let inodes_count = path.len() + 1;

        let (main_data, tail) = if with_fragment && !data.is_empty() {
            let split = data.len() / BLOCK_SIZE * BLOCK_SIZE;
            data.split_at(split)
        } else {
            (data, &[][..])
        };
        let block_count = main_data.len().div_ceil(BLOCK_SIZE);
        let mut block_sizes = Vec::with_capacity(block_count);
        for chunk in main_data.chunks(BLOCK_SIZE) {
            block_sizes.push((chunk.len() as u32) | (1 << 24));
        }

        let mut dir_data = Vec::new();
        let mut dir_offsets = vec![0usize; path.len()];
        let mut dir_lengths = vec![0usize; path.len()];
        for (index, name) in path.iter().enumerate() {
            dir_offsets[index] = dir_data.len();
            let start = dir_data.len();
            let bytes = name.as_bytes();
            append_u32(&mut dir_data, 0); // count - 1
            append_u32(&mut dir_data, 0); // inode metadata block offset
            append_u32(&mut dir_data, (index + 1) as u32);
            append_u16(&mut dir_data, ((index + 1) * 32) as u16);
            append_u16(&mut dir_data, 0); // inode number delta
            append_u16(&mut dir_data, if index + 1 == path.len() { 2 } else { 1 });
            append_u16(&mut dir_data, (bytes.len() - 1) as u16);
            dir_data.extend_from_slice(bytes);
            dir_lengths[index] = dir_data.len() - start;
        }

        let mut inodes = vec![0u8; inodes_count * 32];
        for (index, header) in inodes.chunks_exact_mut(32).enumerate() {
            let is_file = index + 1 == inodes_count;
            put_u16(header, if is_file { 2 } else { 1 });
            put_u16(&mut header[2..], if is_file { 0o644 } else { 0o755 });
            put_u32(&mut header[12..], (index + 1) as u32);
            if is_file {
                put_u32(&mut header[16..], HEADER as u32);
                put_u32(
                    &mut header[20..],
                    if with_fragment && !tail.is_empty() {
                        0
                    } else {
                        super::INVALID_FRAGMENT
                    },
                );
                put_u32(&mut header[24..], 0);
                put_u32(&mut header[28..], data.len() as u32);
            } else {
                put_u32(&mut header[16..], 0); // directory metadata block offset
                put_u32(&mut header[20..], 2);
                put_u16(
                    &mut header[24..],
                    (dir_lengths[index] as u32 + 3).min(u16::MAX as u32) as u16,
                );
                put_u16(&mut header[26..], dir_offsets[index] as u16);
                put_u32(&mut header[28..], 1);
            }
        }
        for size in block_sizes {
            append_u32(&mut inodes, size);
        }

        let mut image = vec![0u8; HEADER];
        image.extend_from_slice(main_data);
        let tail_offset = image.len();
        image.extend_from_slice(tail);
        let fragment_table_offset = image.len();
        if with_fragment {
            append_u64(&mut image, tail_offset as u64);
            append_u32(&mut image, (tail.len() as u32) | (1 << 24));
            append_u32(&mut image, 0);
        }
        let inode_table_start = image.len() as u64;
        append_u16(&mut image, 0x8000 | inodes.len() as u16);
        image.extend_from_slice(&inodes);
        let dir_table_start = image.len() as u64;
        append_u16(&mut image, 0x8000 | dir_data.len() as u16);
        image.extend_from_slice(&dir_data);

        let bytes_used = image.len() as u64;
        let sb = &mut image[..HEADER];
        put_u32(sb, MAGIC);
        put_u32(&mut sb[4..], inodes_count as u32);
        put_u32(&mut sb[12..], BLOCK_SIZE as u32);
        put_u32(&mut sb[16..], if with_fragment { 1 } else { 0 });
        put_u16(&mut sb[20..], super::XZ_COMPRESSION);
        put_u16(&mut sb[22..], BLOCK_SIZE.trailing_zeros() as u16);
        put_u16(&mut sb[28..], 4);
        put_u16(&mut sb[30..], 0);
        put_u64(&mut sb[32..], 0);
        put_u64(&mut sb[40..], bytes_used);
        put_u64(&mut sb[64..], inode_table_start);
        put_u64(&mut sb[72..], dir_table_start);
        put_u64(
            &mut sb[80..],
            if with_fragment {
                fragment_table_offset as u64
            } else {
                u64::MAX
            },
        );
        image
    }

    pub(crate) fn extract_fixture(data: &[u8], with_fragment: bool) -> Vec<u8> {
        let mut iso = MemoryIso::new();
        iso.files.insert(
            String::from("/boot/modloop-lts"),
            single_file_image(data, with_fragment),
        );
        super::extract_file(
            &mut iso,
            "/boot/modloop-lts",
            "modules/7.3.9-0-lts/kernel/fs/ntfs3/ntfs3.ko",
        )
        .unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::test_util::{extract_fixture, single_file_image, MemoryIso};
    use super::{extract_file, Error};
    use alloc::string::String;
    use alloc::vec;

    #[test]
    fn extracts_files_from_squashfs_data_blocks() {
        let data: alloc::vec::Vec<u8> = (0..9000u32).map(|i| (i % 251) as u8).collect();
        assert_eq!(extract_fixture(&data, false), data);
    }

    #[test]
    fn extracts_files_from_squashfs_fragments() {
        let data: alloc::vec::Vec<u8> = (0..5000u32).map(|i| (i % 241) as u8).collect();
        assert_eq!(extract_fixture(&data, true), data);
    }

    #[test]
    fn rejects_non_squashfs_and_missing_paths() {
        let mut iso = MemoryIso::new();
        iso.files.insert(String::from("/modloop"), vec![0u8; 128]);
        assert_eq!(
            extract_file(&mut iso, "/modloop", "anything"),
            Err(Error::NotSquashfs)
        );
        iso.files
            .insert(String::from("/modloop"), single_file_image(b"abc", false));
        assert_eq!(
            extract_file(&mut iso, "/modloop", "missing"),
            Err(Error::NotFound)
        );
    }
}
