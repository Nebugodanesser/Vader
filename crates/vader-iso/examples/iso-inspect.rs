//! Small host tool to inspect an ISO image with the Vader ISO reader.
//!
//! Usage: `cargo run -p vader-iso --example iso-inspect -- IMAGE [PATH...]`

use std::env;
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::process::ExitCode;

use vader_iso::{Error, IsoImage, ReadAt};

struct FileReader(File);

impl ReadAt for FileReader {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
        self.0.read_exact_at(buf, offset).map_err(|_| Error::Io)
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let Some(image) = args.first() else {
        eprintln!("usage: iso-inspect IMAGE [PATH...]");
        return ExitCode::from(2);
    };
    let file = match File::open(image) {
        Ok(file) => file,
        Err(err) => {
            eprintln!("open {image}: {err}");
            return ExitCode::FAILURE;
        }
    };
    let mut iso = match IsoImage::open(FileReader(file)) {
        Ok(iso) => iso,
        Err(err) => {
            eprintln!("parse {image}: {err:?}");
            return ExitCode::FAILURE;
        }
    };
    println!(
        "label={:?} rock_ridge={} joliet={}",
        iso.volume_label(),
        iso.has_rock_ridge(),
        iso.has_joliet()
    );
    let paths: Vec<String> = if args.len() > 1 {
        args[1..].to_vec()
    } else {
        let root = iso.root().clone();
        match iso.list(&root) {
            Ok(entries) => entries
                .into_iter()
                .map(|entry| entry.name)
                .collect::<Vec<_>>(),
            Err(err) => {
                eprintln!("list root: {err:?}");
                return ExitCode::FAILURE;
            }
        }
    };
    let mut failed = false;
    for path in paths {
        match iso.lookup(&path) {
            Ok(Some(entry)) => {
                let kind = if entry.is_dir { "dir " } else { "file" };
                let extents: Vec<String> = entry
                    .extents
                    .iter()
                    .map(|e| format!("{}@{}", e.len, e.lba))
                    .collect();
                println!("{kind} {:>12} {path} [{}]", entry.size, extents.join(","));
                if !entry.is_dir && entry.size > 0 && entry.size <= 64 * 1024 * 1024 {
                    match iso.read_file(&entry) {
                        Ok(data) => {
                            let digest = fnv1a(&data);
                            println!("     read {} bytes fnv1a={digest:016x}", data.len());
                        }
                        Err(err) => {
                            println!("     read failed: {err:?}");
                            failed = true;
                        }
                    }
                }
            }
            Ok(None) => {
                println!("missing {path}");
                failed = true;
            }
            Err(err) => {
                println!("error {path}: {err:?}");
                failed = true;
            }
        }
    }
    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn fnv1a(data: &[u8]) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for &byte in data {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}
