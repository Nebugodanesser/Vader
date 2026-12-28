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
const S_IFMT: u32 = 0o170000;
const S_IFDIR: u32 = 0o040000;
const S_IFREG: u32 = 0o100000;
const DIR_MODE: u32 = S_IFDIR | 0o755;
const TRAILER_NAME: &str = "TRAILER!!!";

/// One entry to append to a cpio archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// Path inside the initramfs. A leading `/` is optional; parent
    /// directories are emitted automatically.
    pub path: String,
    /// Permission bits (for example `0o644` or `0o755`). The file type is
    /// supplied by the writer.
    pub mode: u32,
    /// File contents.
    pub data: Vec<u8>,
}

/// Build a complete `newc` archive for `entries`.
///
/// Parent directories missing from `entries` are added with mode `0755`, in
/// depth-first order, and the archive ends with the `TRAILER!!!` record. All
/// headers, names, and file bodies are padded to four-byte boundaries.
pub fn build(entries: &[Entry]) -> Vec<u8> {
    let mut archive = Archive::new();
    let mut dirs: Vec<String> = Vec::new();
    let mut ino: u32 = 1;

    for entry in entries {
        let path = normalize_path(&entry.path);
        if path.is_empty() {
            continue;
        }
        emit_parent_dirs(&mut archive, &path, &mut dirs, &mut ino);
        emit_entry(
            &mut archive,
            &path,
            S_IFREG | (entry.mode & 0o7777),
            &entry.data,
            &mut ino,
        );
    }

    archive.write_record(TRAILER_NAME, 0, 0, 0, &[]);
    archive.out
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

fn emit_parent_dirs(archive: &mut Archive, path: &str, emitted: &mut Vec<String>, ino: &mut u32) {
    let mut prefix = String::new();
    let components: Vec<&str> = path.split('/').collect();
    if components.len() < 2 {
        return;
    }
    for component in &components[..components.len() - 1] {
        if !prefix.is_empty() {
            prefix.push('/');
        }
        prefix.push_str(component);
        if emitted.iter().any(|seen| seen == &prefix) {
            continue;
        }
        emitted.push(prefix.clone());
        emit_entry(archive, &prefix, DIR_MODE, &[], ino);
    }
}

fn emit_entry(archive: &mut Archive, name: &str, mode: u32, data: &[u8], ino: &mut u32) {
    let nlink = if mode & S_IFMT == S_IFDIR { 2 } else { 1 };
    archive.write_record(name, *ino, mode, nlink, data);
    *ino += 1;
}

struct Archive {
    out: Vec<u8>,
}

impl Archive {
    fn new() -> Self {
        Self { out: Vec::new() }
    }

    fn write_record(&mut self, name: &str, ino: u32, mode: u32, nlink: u32, data: &[u8]) {
        let name_bytes = name.as_bytes();
        let namesize = name_bytes.len() as u32 + 1;
        let filesize = data.len() as u32;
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
        self.out.extend_from_slice(header.as_bytes());
        self.out.extend_from_slice(name_bytes);
        self.out.push(0);
        pad_to_four(&mut self.out);
        self.out.extend_from_slice(data);
        pad_to_four(&mut self.out);
    }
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
    fn writes_headers_directories_and_trailer() {
        let archive = build(&[
            Entry {
                path: "/conf/param.conf".into(),
                mode: 0o644,
                data: b"LIVEMEDIA=/dev/mapper/vader\n".to_vec(),
            },
            Entry {
                path: "scripts/casper-premount/20iso_scan".into(),
                mode: 0o755,
                data: b"#!/bin/sh\necho hi\n".to_vec(),
            },
            Entry {
                path: "/etc/udev/rules.d/99-vader.rules".into(),
                mode: 0o644,
                data: b"RULE\n".to_vec(),
            },
        ]);
        assert_eq!(archive.len() % 4, 0);
        let entries = parse(&archive);
        let by_name: Vec<(&str, u32, usize)> = entries
            .iter()
            .map(|e| (e.name.as_str(), e.mode, e.data.len()))
            .collect();
        assert_eq!(
            by_name,
            vec![
                ("conf", 0o040755, 0),
                ("conf/param.conf", 0o100644, 28),
                ("scripts", 0o040755, 0),
                ("scripts/casper-premount", 0o040755, 0),
                ("scripts/casper-premount/20iso_scan", 0o100755, 18),
                ("etc", 0o040755, 0),
                ("etc/udev", 0o040755, 0),
                ("etc/udev/rules.d", 0o040755, 0),
                ("etc/udev/rules.d/99-vader.rules", 0o100644, 5),
            ]
        );
        for entry in &entries {
            let expected_nlink = if entry.mode & S_IFMT == S_IFDIR { 2 } else { 1 };
            assert_eq!(entry.nlink, expected_nlink);
        }
        assert_eq!(entries[1].data, b"LIVEMEDIA=/dev/mapper/vader\n");
        assert_eq!(entries[4].data, b"#!/bin/sh\necho hi\n");
        assert_eq!(entries[8].data, b"RULE\n");
    }

    #[test]
    fn does_not_duplicate_existing_parent_directories() {
        let archive = build(&[
            Entry {
                path: "boot/grub/test.txt".into(),
                mode: 0o600,
                data: b"abc".to_vec(),
            },
            Entry {
                path: "boot/other.txt".into(),
                mode: 0o640,
                data: vec![1, 2, 3, 4, 5],
            },
        ]);
        let entries = parse(&archive);
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["boot", "boot/grub", "boot/grub/test.txt", "boot/other.txt"]
        );
        assert_eq!(entries[2].data, b"abc");
        assert_eq!(entries[3].data, &[1, 2, 3, 4, 5]);
    }

    #[test]
    fn appends_archive_after_four_byte_alignment_padding() {
        for initial_len in 0..9usize {
            let archive = build(&[Entry {
                path: "conf/param.conf".into(),
                mode: 0o644,
                data: b"LIVEMEDIA=/dev/mapper/vader\n".to_vec(),
            }]);
            let mut initrd: Vec<u8> = (0..initial_len).map(|i| 0x40 + i as u8).collect();
            append_to_initrd(&mut initrd, &archive);
            let start = (initial_len + 3) & !3;
            assert!(initrd[initial_len..start].iter().all(|&b| b == 0));
            assert_eq!(&initrd[start..], &archive[..]);
            assert_eq!(start % 4, 0);
            let entries = parse(&initrd[start..]);
            assert_eq!(entries[1].name, "conf/param.conf");
        }
    }

    #[test]
    fn handles_odd_name_and_data_lengths_and_empty_entries() {
        let archive = build(&[
            Entry {
                path: "/a".into(),
                mode: 0o644,
                data: vec![0xAA; 1],
            },
            Entry {
                path: "/abc".into(),
                mode: 0o644,
                data: vec![0xBB; 2],
            },
            Entry {
                path: "/".into(),
                mode: 0o644,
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
