//! Minimal reader for Debian packages (`.deb`/`.udeb`).
//!
//! Debian's installer initrd ships neither the `dm_mod` kernel module nor the
//! `dmsetup` userspace tools, so Vader takes them from the package pool that
//! is stored on the Debian ISO itself. Only the pieces needed for that are
//! implemented here: Unix `ar` member lookup, XZ decompression, and finding
//! regular files inside a tar archive.
//!
//! Everything works on in-memory slices and is `no_std` compatible so the
//! same code runs on the host and in the UEFI boot loader.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

/// Upper bound for decompressed package members.
const MAX_DECOMPRESSED: usize = 32 * 1024 * 1024;
/// Upper bound for the XZ dictionary (covers the presets used by dpkg).
const MAX_DICTIONARY: usize = 64 * 1024 * 1024;

/// Why a Debian package could not be read.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// The outer container is not an `ar` archive.
    NotAr,
    /// The package has no `data.tar` member.
    MissingData,
    /// The `data.tar` member uses an unsupported compression method.
    UnsupportedCompression,
    /// The XZ stream is malformed or truncated.
    Decompress,
    /// The decompressed payload exceeds [`MAX_DECOMPRESSED`].
    TooLarge,
    /// The tar stream is malformed.
    CorruptTar,
}

/// Look up a member by name in a Unix `ar` archive.
///
/// Symbol tables and GNU long-name members are skipped. Member names may be
/// stored with a trailing `/` and members are padded to even offsets.
pub fn ar_member<'a>(archive: &'a [u8], name: &str) -> Result<Option<&'a [u8]>, Error> {
    const MAGIC: &[u8] = b"!<arch>\n";
    if archive.len() < MAGIC.len() || &archive[..MAGIC.len()] != MAGIC {
        return Err(Error::NotAr);
    }
    let mut pos = MAGIC.len();
    while pos + 60 <= archive.len() {
        let header = &archive[pos..pos + 60];
        let raw_name = core::str::from_utf8(&header[0..16]).map_err(|_| Error::NotAr)?;
        let raw_size = core::str::from_utf8(&header[48..58]).map_err(|_| Error::NotAr)?;
        let size: usize = raw_size.trim().parse().map_err(|_| Error::NotAr)?;
        let data_start = pos + 60;
        let data_end = data_start.checked_add(size).ok_or(Error::NotAr)?;
        if data_end > archive.len() {
            return Err(Error::NotAr);
        }
        let member = raw_name.trim_end();
        if member == "/" || member == "//" || member == "/SYM64/" {
            pos = data_end + (data_end & 1);
            continue;
        }
        let resolved = member.trim_end_matches('/');
        if resolved == name {
            return Ok(Some(&archive[data_start..data_end]));
        }
        pos = data_end + (data_end & 1);
    }
    Ok(None)
}

/// Decompress one complete XZ stream.
pub fn xz_decompress(input: &[u8]) -> Result<Vec<u8>, Error> {
    let mut decoder = xz4rust::XzDecoder::in_heap_with_alloc_dict_size(64 * 1024, MAX_DICTIONARY);
    let mut output: Vec<u8> = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    let mut pos = 0usize;
    loop {
        let result = decoder
            .decode(&input[pos..], &mut chunk)
            .map_err(|_| Error::Decompress)?;
        let consumed = result.input_consumed();
        let produced = result.output_produced();
        pos += consumed;
        if output.len() + produced > MAX_DECOMPRESSED {
            return Err(Error::TooLarge);
        }
        output.extend_from_slice(&chunk[..produced]);
        if result.is_end_of_stream() {
            return Ok(output);
        }
        if consumed == 0 && produced == 0 {
            return Err(Error::Decompress);
        }
    }
}

/// Find the first regular file in a tar stream matching `wanted`.
///
/// GNU long-name entries are honoured and USTAR prefixes are joined to the
/// file name. Directories, links and metadata entries are skipped.
pub fn tar_file<'a>(
    tar: &'a [u8],
    wanted: &dyn Fn(&str) -> bool,
) -> Result<Option<(String, &'a [u8])>, Error> {
    let mut pos = 0usize;
    let mut long_name: Option<&[u8]> = None;
    while pos + 512 <= tar.len() {
        let header = &tar[pos..pos + 512];
        if header.iter().all(|&byte| byte == 0) {
            return Ok(None);
        }
        if !checksum_matches(header) {
            return Err(Error::CorruptTar);
        }
        let size = parse_octal(&header[124..136])?;
        let typeflag = header[156];
        let data_start = pos + 512;
        let data_end = data_start.checked_add(size).ok_or(Error::CorruptTar)?;
        if data_end > tar.len() {
            return Err(Error::CorruptTar);
        }
        let data = &tar[data_start..data_end];
        let next = data_start + ((size + 511) & !511);
        match typeflag {
            b'L' => {
                long_name = Some(trim_nul(data)?);
            }
            b'0' | 0 => {
                let path = if let Some(name) = long_name.take() {
                    core::str::from_utf8(name)
                        .map_err(|_| Error::CorruptTar)?
                        .into()
                } else {
                    let name = field_str(&header[0..100])?;
                    let prefix = field_str(&header[345..500])?;
                    if prefix.is_empty() {
                        String::from(name)
                    } else {
                        let mut joined = String::from(prefix);
                        joined.push('/');
                        joined.push_str(name);
                        joined
                    }
                };
                if wanted(&path) {
                    return Ok(Some((path, data)));
                }
            }
            _ => {}
        }
        if next <= pos {
            return Err(Error::CorruptTar);
        }
        pos = next;
    }
    Ok(None)
}

/// Extract one regular file from a Debian package's `data.tar.xz`.
///
/// An uncompressed `data.tar` member is accepted as well, which keeps unit
/// tests independent of an XZ encoder. Other compression methods are
/// reported as [`Error::UnsupportedCompression`].
pub fn package_file(
    package: &[u8],
    wanted: &dyn Fn(&str) -> bool,
) -> Result<Option<(String, Vec<u8>)>, Error> {
    let payload = if let Some(member) = ar_member(package, "data.tar.xz")? {
        xz_decompress(member)?
    } else if let Some(member) = ar_member(package, "data.tar")? {
        member.to_vec()
    } else if ar_member(package, "data.tar.gz")?.is_some()
        || ar_member(package, "data.tar.zst")?.is_some()
    {
        return Err(Error::UnsupportedCompression);
    } else {
        return Err(Error::MissingData);
    };
    Ok(tar_file(&payload, wanted)?.map(|(path, data)| (path, data.to_vec())))
}

fn field_str(field: &[u8]) -> Result<&str, Error> {
    let end = field
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(field.len());
    core::str::from_utf8(&field[..end]).map_err(|_| Error::CorruptTar)
}

fn trim_nul(data: &[u8]) -> Result<&[u8], Error> {
    let end = data
        .iter()
        .position(|&byte| byte == 0)
        .unwrap_or(data.len());
    Ok(&data[..end])
}

fn parse_octal(field: &[u8]) -> Result<usize, Error> {
    if field.first().is_some_and(|byte| byte & 0x80 != 0) {
        return Err(Error::CorruptTar);
    }
    let mut value = 0usize;
    let mut saw_digit = false;
    for &byte in field {
        match byte {
            b'0'..=b'7' => {
                saw_digit = true;
                value = value
                    .checked_mul(8)
                    .and_then(|v| v.checked_add(usize::from(byte - b'0')))
                    .ok_or(Error::CorruptTar)?;
            }
            b' ' | 0 => {
                if saw_digit {
                    break;
                }
            }
            _ => return Err(Error::CorruptTar),
        }
    }
    Ok(value)
}

fn checksum_matches(header: &[u8]) -> bool {
    let Ok(expected) = parse_octal(&header[148..156]) else {
        return false;
    };
    let sum: usize = header
        .iter()
        .enumerate()
        .map(|(index, &byte)| {
            if (148..156).contains(&index) {
                usize::from(b' ')
            } else {
                usize::from(byte)
            }
        })
        .sum();
    sum == expected
}

#[cfg(test)]
pub(crate) const XZ_FIXTURE: &[u8] = &[
    0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00, 0x00, 0x04, 0xe6, 0xd6, 0xb4, 0x46, 0x02, 0x00, 0x21, 0x01,
    0x16, 0x00, 0x00, 0x00, 0x74, 0x2f, 0xe5, 0xa3, 0x01, 0x00, 0x0b, 0x76, 0x61, 0x64, 0x65, 0x72,
    0x2d, 0x64, 0x6d, 0x2d, 0x6d, 0x6f, 0x64, 0x00, 0xa7, 0xcc, 0x26, 0xf8, 0x80, 0xc8, 0xb8, 0x82,
    0x00, 0x01, 0x24, 0x0c, 0xa6, 0x18, 0xd8, 0xd8, 0x1f, 0xb6, 0xf3, 0x7d, 0x01, 0x00, 0x00, 0x00,
    0x00, 0x04, 0x59, 0x5a, 0x04, 0x59, 0x5a,
];

#[cfg(test)]
pub(crate) mod test_util {
    use alloc::format;
    use alloc::vec::Vec;

    pub(crate) fn ar_archive(members: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = b"!<arch>\n".to_vec();
        for (name, data) in members {
            let header = format!(
                "{:<16}{:<12}{:<6}{:<6}{:<8}{:<10}`\n",
                format!("{name}/"),
                "0",
                "0",
                "0",
                "100644",
                data.len()
            );
            assert_eq!(header.len(), 60);
            out.extend_from_slice(header.as_bytes());
            out.extend_from_slice(data);
            if data.len() % 2 == 1 {
                out.push(b'\n');
            }
        }
        out
    }

    pub(crate) fn tar_archive(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        for (name, data) in files {
            let mut header = [0u8; 512];
            header[..name.len()].copy_from_slice(name.as_bytes());
            header[100..108].copy_from_slice(b"0000644\0");
            header[108..116].copy_from_slice(b"0000000\0");
            header[116..124].copy_from_slice(b"0000000\0");
            let size = format!("{:011o}\0", data.len());
            header[124..136].copy_from_slice(size.as_bytes());
            header[136..148].copy_from_slice(b"00000000000\0");
            header[148..156].copy_from_slice(b"        ");
            header[156] = b'0';
            header[257..263].copy_from_slice(b"ustar\0");
            header[263..265].copy_from_slice(b"00");
            let sum: usize = header.iter().map(|&b| usize::from(b)).sum();
            header[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
            out.extend_from_slice(&header);
            out.extend_from_slice(data);
            let pad = (512 - data.len() % 512) % 512;
            out.resize(out.len() + pad, 0);
        }
        out.resize(out.len() + 1024, 0);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const XZ_TAR_FIXTURE: &[u8] = &[
        0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00, 0x00, 0x04, 0xe6, 0xd6, 0xb4, 0x46, 0x02, 0x00, 0x21,
        0x01, 0x16, 0x00, 0x00, 0x00, 0x74, 0x2f, 0xe5, 0xa3, 0xe0, 0x27, 0xff, 0x00, 0x7a, 0x5d,
        0x00, 0x17, 0x0b, 0xcb, 0x27, 0x89, 0xf2, 0xed, 0x37, 0xe3, 0x0b, 0x90, 0x36, 0x0e, 0x11,
        0xd9, 0x69, 0x42, 0xf6, 0x52, 0xf9, 0xa2, 0x46, 0x11, 0x8b, 0x90, 0x4e, 0xd0, 0x0c, 0x76,
        0xa7, 0x43, 0x3e, 0x5a, 0x7d, 0x55, 0xb5, 0xb9, 0xe6, 0x8a, 0xc7, 0x22, 0x8e, 0x29, 0xa4,
        0x87, 0x6e, 0x96, 0xb3, 0x1a, 0xdc, 0x29, 0x75, 0x02, 0x5d, 0xc2, 0xc9, 0x0d, 0x10, 0x2d,
        0x88, 0xdc, 0x16, 0x39, 0x9d, 0x43, 0x4c, 0x55, 0x46, 0x7f, 0xf2, 0x0b, 0x54, 0x8b, 0x4b,
        0x03, 0x82, 0x3e, 0x28, 0x96, 0x5b, 0x42, 0xa4, 0xe7, 0x03, 0x9f, 0x69, 0x74, 0x4e, 0x6d,
        0xe9, 0xf4, 0xef, 0x83, 0x49, 0x72, 0xc9, 0x22, 0xc8, 0xed, 0xe7, 0x09, 0x20, 0x2c, 0x27,
        0x2e, 0x94, 0xdc, 0x29, 0x82, 0x84, 0x26, 0xd4, 0xbb, 0x39, 0xe5, 0xcb, 0x03, 0x58, 0x87,
        0xc9, 0xe0, 0x00, 0x00, 0x00, 0x00, 0x0d, 0xd0, 0x35, 0xd2, 0xd0, 0xc5, 0x9b, 0x3b, 0x00,
        0x01, 0x96, 0x01, 0x80, 0x50, 0x00, 0x00, 0xb8, 0x90, 0xef, 0xb4, 0xb1, 0xc4, 0x67, 0xfb,
        0x02, 0x00, 0x00, 0x00, 0x00, 0x04, 0x59, 0x5a,
    ];

    use super::test_util::{ar_archive, tar_archive};

    #[test]
    fn reads_ar_members_and_tolerates_padding() {
        let archive = ar_archive(&[("debian-binary", b"2.0\n"), ("data.tar", b"odd")]);
        assert_eq!(
            ar_member(&archive, "debian-binary").unwrap(),
            Some(&b"2.0\n"[..])
        );
        assert_eq!(ar_member(&archive, "data.tar").unwrap(), Some(&b"odd"[..]));
        assert_eq!(ar_member(&archive, "missing").unwrap(), None);
        assert_eq!(ar_member(b"not an archive", "x"), Err(Error::NotAr));
    }

    #[test]
    fn decompresses_xz_streams() {
        assert_eq!(xz_decompress(XZ_FIXTURE).unwrap(), b"vader-dm-mod");
        assert_eq!(xz_decompress(&XZ_FIXTURE[..20]), Err(Error::Decompress));
        assert_eq!(xz_decompress(b"garbage"), Err(Error::Decompress));
    }

    #[test]
    fn finds_files_in_tar_streams() {
        let tar = tar_archive(&[
            ("./usr/sbin/", b""),
            ("./usr/sbin/dmsetup", b"binary"),
            ("./etc/other", b"other"),
        ]);
        let found = tar_file(&tar, &|path| path.ends_with("dmsetup"))
            .unwrap()
            .unwrap();
        assert_eq!(found.0, "./usr/sbin/dmsetup");
        assert_eq!(found.1, b"binary");
        assert!(tar_file(&tar, &|path| path.ends_with("missing"))
            .unwrap()
            .is_none());

        let mut corrupt = tar;
        corrupt[10] ^= 0xff;
        assert_eq!(tar_file(&corrupt, &|_| true), Err(Error::CorruptTar));
    }

    #[test]
    fn extracts_files_from_uncompressed_and_xz_packages() {
        let tar = tar_archive(&[("./usr/sbin/dmsetup", b"#!/bin/sh\n")]);
        let plain = ar_archive(&[("debian-binary", b"2.0\n"), ("data.tar", &tar)]);
        let found = package_file(&plain, &|path| path.ends_with("dmsetup"))
            .unwrap()
            .unwrap();
        assert_eq!(found.0, "./usr/sbin/dmsetup");
        assert_eq!(found.1, b"#!/bin/sh\n");

        let compressed = ar_archive(&[
            ("debian-binary", b"2.0\n"),
            ("control.tar.xz", XZ_FIXTURE),
            ("data.tar.xz", XZ_TAR_FIXTURE),
        ]);
        let found = package_file(&compressed, &|path| path.ends_with("dmsetup"))
            .unwrap()
            .unwrap();
        assert_eq!(found.0, "./usr/sbin/dmsetup");
        assert_eq!(found.1, b"#!/bin/sh\necho vader\n");

        let unsupported = ar_archive(&[("data.tar.zst", b"x")]);
        assert_eq!(
            package_file(&unsupported, &|_| true),
            Err(Error::UnsupportedCompression)
        );
        let empty = ar_archive(&[("debian-binary", b"2.0\n")]);
        assert_eq!(package_file(&empty, &|_| true), Err(Error::MissingData));
    }
}
