//! Print the Vader boot plan for an ISO image using the host filesystem.
//!
//! Usage: `cargo run -p vader-boot --example boot-plan -- IMAGE [UUID] [--dump]`

use std::env;
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::process::ExitCode;

use vader_boot::dm;
use vader_boot::profile::{self, ProfileContext};
use vader_iso::{Error as IsoError, IsoImage, ReadAt};
use vader_ntfs::Extent;

struct FileReader(File);

impl ReadAt for FileReader {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), IsoError> {
        self.0.read_exact_at(buf, offset).map_err(|_| IsoError::Io)
    }
}

fn main() -> ExitCode {
    let mut args = env::args().skip(1);
    let Some(path) = args.next() else {
        eprintln!("usage: boot-plan IMAGE [UUID] [--dump]");
        return ExitCode::from(2);
    };
    let mut uuid = String::from("088EA7E0469FBE94");
    let mut dump = false;
    for arg in args {
        if arg == "--dump" {
            dump = true;
        } else {
            uuid = arg;
        }
    }
    let file = match File::open(&path) {
        Ok(file) => file,
        Err(err) => {
            eprintln!("open {path}: {err}");
            return ExitCode::FAILURE;
        }
    };
    let size = file.metadata().map(|m| m.len()).unwrap_or(0);
    let target = format!("/dev/disk/by-uuid/{uuid}");
    // A plain file is contiguous on disk from the test tool's point of view.
    let extents = vec![Extent {
        offset: 0,
        len: size - size % 512,
    }];
    let table = match dm::table(&extents, &target) {
        Ok(lines) => lines.join("\n"),
        Err(err) => {
            eprintln!("dm table: {err:?}");
            return ExitCode::FAILURE;
        }
    };
    let mut iso = match IsoImage::open(FileReader(file)) {
        Ok(iso) => iso,
        Err(err) => {
            eprintln!("parse {path}: {err:?}");
            return ExitCode::FAILURE;
        }
    };
    println!(
        "label={:?} rock_ridge={} joliet={}",
        iso.volume_label(),
        iso.has_rock_ridge(),
        iso.has_joliet()
    );
    println!("dm_table: {table}");
    let ctx = ProfileContext {
        ntfs_uuid: &uuid,
        dm_table: &table,
        iso_name: std::path::Path::new(&path)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("image.iso"),
    };
    match profile::plan(&mut iso, &ctx) {
        Ok(plan) => {
            println!("family={:?}", plan.family);
            println!("kernel={}", plan.kernel);
            println!("initrd={}", plan.initrd);
            println!("cmdline={}", plan.cmdline);
            for entry in &plan.files {
                println!(
                    "file {} mode={:o} len={}",
                    entry.path,
                    entry.mode,
                    entry.data.len()
                );
                if dump {
                    println!("{}", String::from_utf8_lossy(&entry.data));
                }
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            println!("unsupported: {err:?}");
            ExitCode::from(3)
        }
    }
}
