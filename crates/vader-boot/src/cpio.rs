//! Writer for `newc` (SVR4) cpio archives, the initramfs format understood by
//! the Linux kernel.
//!
//! The Linux initramfs unpacker accepts concatenated archives, so Vader
//! aligns the original initrd to four bytes and appends an archive produced
//! here. Later entries replace earlier ones in the unpacked root filesystem.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

const HEADER_LEN: usize = 110;
const S_IFREG: u32 = 0o100000;
const S_IFDIR: u32 = 0o040000;
const TRAILER_NAME: &str = "TRAILER!!!";

/// One entry to append to a cpio archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Path inside the initramfs. A leading `/` is optional.
    pub path: String,
    /// Permission bits (for example `0o644` or `0o755`). The file type is
    /// supplied by the writer from `is_dir`.
    pub mode: u32,
    /// True to create a directory instead of a regular file.
    pub is_dir: bool,
    /// File contents. Ignored for directories.
    pub data: Vec<u8>,
}

/// Build a complete `newc` archive for `entries`.
///
/// Only the listed entries are written, followed by the `TRAILER!!!`
/// record. Entries with `is_dir` set become explicit directory records,
/// which is only safe for brand-new paths. Parent directories of regular
/// files are deliberately not synthesized: the archive is unpacked over the
/// distro's existing initramfs, and a directory entry for a path that is a
/// symlink there (for example `/usr/sbin -> bin`) would make the kernel
/// remove the symlink and create a real directory instead. Callers must
/// therefore target paths whose parent directories already exist in the
/// initrd unless they also emit the directory entry. All headers, names, and
/// file bodies are padded to four-byte boundaries.
pub fn build(entries: &[Entry]) -> Vec<u8> {
    let mut archive = Vec::new();
    let mut ino: u32 = 1;

    for entry in entries {
        let path = normalize_path(&entry.path);
        if path.is_empty() {
            continue;
        }
        let (file_type, data): (u32, &[u8]) = if entry.is_dir {
            (S_IFDIR, &[])
        } else {
            (S_IFREG, &entry.data)
        };
        write_record(
            &mut archive,
            &path,
            ino,
            file_type | (entry.mode & 0o7777),
            data,
        );
        ino += 1;
    }

    write_record(&mut archive, TRAILER_NAME, 0, 0, &[]);
    archive
}

/// Append a `newc` archive to an existing initrd image.
///
/// The Linux initramfs unpacker expects the next archive to start on a
/// four-byte boundary and skips NUL padding between concatenated archives, so
/// `initrd` is zero-padded to a multiple of four before `archive` is added.
pub fn append_to_initrd(initrd: &mut Vec<u8>, archive: &[u8]) {
    pad_to_four(initrd);
    initrd.extend_from_slice(archive);
}

/// Pad `data` with zero bytes so that its length is a multiple of four.
pub fn pad_to_four(data: &mut Vec<u8>) {
    let padding = (4 - data.len() % 4) % 4;
    data.resize(data.len() + padding, 0);
}

fn normalize_path(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for component in path.split('/') {
        match component {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    let mut joined = String::new();
    for (index, part) in parts.iter().enumerate() {
        if index > 0 {
            joined.push('/');
        }
        joined.push_str(part);
    }
    joined
}

fn write_record(out: &mut Vec<u8>, name: &str, ino: u32, mode: u32, data: &[u8]) {
    let name_bytes = name.as_bytes();
    let namesize = name_bytes.len() as u32 + 1;
    let filesize = data.len() as u32;
    let nlink = if mode & 0o170000 == S_IFDIR {
        2u32
    } else {
        1u32
    };
    let header = format!(
        "070701{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}{:08x}",
        ino,
        mode,
        0u32, // uid
        0u32, // gid
        nlink,
        0u32, // mtime
        filesize,
        0u32, // devmajor
        0u32, // devminor
        0u32, // rdevmajor
        0u32, // rdevminor
        namesize,
        0u32, // check
    );
    debug_assert_eq!(header.len(), HEADER_LEN);
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(name_bytes);
    out.push(0);
    pad_to_four(out);
    out.extend_from_slice(data);
    pad_to_four(out);
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Parsed<'a> {
        name: String,
        mode: u32,
        nlink: u32,
        data: &'a [u8],
    }

    fn parse(archive: &[u8]) -> Vec<Parsed<'_>> {
        let mut entries = Vec::new();
        let mut pos = 0usize;
        loop {
            assert_eq!(&archive[pos..pos + 6], b"070701");
            let field = |index: usize| -> usize {
                let start = pos + 6 + index * 8;
                let text = core::str::from_utf8(&archive[start..start + 8]).unwrap();
                usize::from_str_radix(text, 16).unwrap()
            };
            let mode = field(1) as u32;
            let nlink = field(4) as u32;
            let filesize = field(6);
            let namesize = field(11);
            pos += HEADER_LEN;
            let name = core::str::from_utf8(&archive[pos..pos + namesize - 1])
                .unwrap()
                .to_string();
            assert_eq!(archive[pos + namesize - 1], 0);
            pos = (pos + namesize + 3) & !3;
            let data = &archive[pos..pos + filesize];
            pos = (pos + filesize + 3) & !3;
            if name == TRAILER_NAME {
                assert_eq!(filesize, 0);
                break;
            }
            entries.push(Parsed {
                name,
                mode,
                nlink,
                data,
            });
        }
        assert_eq!(pos, archive.len());
        entries
    }

    #[test]
    fn writes_regular_file_headers_and_trailer_without_directory_entries() {
        let archive = build(&[
            Entry {
                path: "/conf/param.conf".into(),
                mode: 0o644,
                is_dir: false,
                data: b"LIVEMEDIA=/dev/mapper/vader\n".to_vec(),
            },
            Entry {
                path: "scripts/casper-premount/20iso_scan".into(),
                mode: 0o755,
                is_dir: false,
                data: b"#!/bin/sh\necho hi\n".to_vec(),
            },
            Entry {
                path: "/etc/udev/rules.d/99-vader.rules".into(),
                mode: 0o644,
                is_dir: false,
                data: b"RULE\n".to_vec(),
            },
        ]);
        assert_eq!(archive.len() % 4, 0);
        let entries = parse(&archive);
        let by_name: Vec<(&str, u32, u32, usize)> = entries
            .iter()
            .map(|e| (e.name.as_str(), e.mode, e.nlink, e.data.len()))
            .collect();
        assert_eq!(
            by_name,
            vec![
                ("conf/param.conf", 0o100644, 1, 28),
                ("scripts/casper-premount/20iso_scan", 0o100755, 1, 18),
                ("etc/udev/rules.d/99-vader.rules", 0o100644, 1, 5),
            ]
        );
        assert_eq!(entries[0].data, b"LIVEMEDIA=/dev/mapper/vader\n");
        assert_eq!(entries[1].data, b"#!/bin/sh\necho hi\n");
        assert_eq!(entries[2].data, b"RULE\n");
    }

    #[test]
    fn writes_explicit_directory_entries() {
        let archive = build(&[
            Entry {
                path: "vader".into(),
                mode: 0o755,
                is_dir: true,
                data: Vec::new(),
            },
            Entry {
                path: "/vader/dm-mod.ko".into(),
                mode: 0o644,
                is_dir: false,
                data: b"module".to_vec(),
            },
        ]);
        let entries = parse(&archive);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].name, "vader");
        assert_eq!(entries[0].mode, 0o040755);
        assert_eq!(entries[0].nlink, 2);
        assert!(entries[0].data.is_empty());
        assert_eq!(entries[1].name, "vader/dm-mod.ko");
        assert_eq!(entries[1].mode, 0o100644);
        assert_eq!(entries[1].nlink, 1);
        assert_eq!(entries[1].data, b"module");
    }

    #[test]
    fn appends_archive_after_four_byte_alignment_padding() {
        for initial_len in 0..9usize {
            let archive = build(&[Entry {
                path: "conf/param.conf".into(),
                mode: 0o644,
                is_dir: false,
                data: b"LIVEMEDIA=/dev/mapper/vader\n".to_vec(),
            }]);
            let mut initrd: Vec<u8> = (0..initial_len).map(|i| 0x40 + i as u8).collect();
            append_to_initrd(&mut initrd, &archive);
            let start = (initial_len + 3) & !3;
            assert!(initrd[initial_len..start].iter().all(|&b| b == 0));
            assert_eq!(&initrd[start..], &archive[..]);
            assert_eq!(start % 4, 0);
            let entries = parse(&initrd[start..]);
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].name, "conf/param.conf");
        }
    }

    #[test]
    fn handles_odd_name_and_data_lengths_and_empty_entries() {
        let archive = build(&[
            Entry {
                path: "/a".into(),
                mode: 0o644,
                is_dir: false,
                data: vec![0xAA; 1],
            },
            Entry {
                path: "/abc".into(),
                mode: 0o644,
                is_dir: false,
                data: vec![0xBB; 2],
            },
            Entry {
                path: "/".into(),
                mode: 0o644,
                is_dir: false,
                data: vec![0xCC; 3],
            },
        ]);
        let entries = parse(&archive);
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["a", "abc"]);
        assert_eq!(entries[0].data, &[0xAA]);
        assert_eq!(entries[1].data, &[0xBB, 0xBB]);
        let empty = build(&[]);
        assert_eq!(empty.len(), 124);
        assert!(parse(&empty).is_empty());
    }
}
