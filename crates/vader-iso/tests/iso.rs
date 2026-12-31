use std::fs;
use std::path::PathBuf;

use vader_iso::{Error, IsoFile, IsoImage};

fn fixture_bytes(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name);
    fs::read(path).expect("fixture image")
}

fn open_fixture(name: &str) -> IsoImage<Vec<u8>> {
    IsoImage::open(fixture_bytes(name)).expect("fixture must be a valid ISO")
}

fn pattern(n: usize, seed: u8) -> Vec<u8> {
    (0..n)
        .map(|i| ((i * 31 + seed as usize) & 0xff) as u8)
        .collect()
}

const LONG_NAME: &str = "this-is-a-long-rock-ridge-file-name-that-needs-a-susp-continuation-area-xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx.txt";

fn find<'a>(entries: &'a [IsoFile], name: &str) -> &'a IsoFile {
    entries
        .iter()
        .find(|e| e.name == name)
        .unwrap_or_else(|| panic!("missing entry {name}"))
}

#[test]
fn reads_rock_ridge_names_and_continuation_areas() {
    let mut iso = open_fixture("rr.iso");
    assert_eq!(iso.volume_label(), "VADER_RR");
    assert!(iso.has_rock_ridge());
    assert!(!iso.has_joliet());

    let root = iso.root().clone();
    let entries = iso.list(&root).unwrap();
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert!(names.contains(&"casper"));
    assert!(names.contains(&"NOTES.txt"));
    assert!(names.contains(&"boot"));
    assert!(names.contains(&LONG_NAME));
    assert!(!names.contains(&"."));
    assert!(!names.contains(&".."));

    let vmlinuz = iso.lookup("/casper/vmlinuz").unwrap().expect("vmlinuz");
    assert!(!vmlinuz.is_dir);
    assert_eq!(vmlinuz.size, 5000);
    assert_eq!(iso.read_file(&vmlinuz).unwrap(), pattern(5000, 1));

    // Partial reads across offset and EOF must follow file semantics.
    let mut tail = vec![0u8; 200];
    let n = iso.read_file_at(&vmlinuz, 4990, &mut tail).unwrap();
    assert_eq!(n, 10);
    assert_eq!(&tail[..10], &pattern(5000, 1)[4990..]);
    assert_eq!(iso.read_file_at(&vmlinuz, 5000, &mut tail).unwrap(), 0);

    // Nested directories and lookup fallback on case.
    let loader = iso
        .lookup("BOOT\\x86_64\\loader\\initrd")
        .unwrap()
        .expect("loader initrd");
    assert_eq!(loader.size, 4321);
    assert_eq!(iso.read_file(&loader).unwrap(), pattern(4321, 4));

    // A 216-byte name forces SUSP CE continuation areas.
    let long = iso.lookup(LONG_NAME).unwrap().expect("long name");
    assert_eq!(long.size, 300);
    assert_eq!(iso.read_file(&long).unwrap(), pattern(300, 8));

    // Directories can be listed and are not files.
    let casper = iso.lookup("casper").unwrap().unwrap();
    assert!(casper.is_dir);
    assert_eq!(iso.read_file(&casper), Err(Error::InvalidArgument));
    let casper_entries = iso.list(&casper).unwrap();
    assert_eq!(casper_entries.len(), 2);
    find(&casper_entries, "initrd");

    assert_eq!(iso.lookup("casper/missing").unwrap(), None);
    assert_eq!(iso.lookup("casper/vmlinuz/child").unwrap(), None);
}

#[test]
fn reads_joliet_names_without_rock_ridge() {
    let mut iso = open_fixture("joliet.iso");
    assert_eq!(iso.volume_label(), "VADER JOLIET");
    assert!(!iso.has_rock_ridge());
    assert!(iso.has_joliet());

    let root = iso.root().clone();
    let entries = iso.list(&root).unwrap();
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert!(names.contains(&"casper"), "names: {names:?}");
    assert!(names.contains(&"NOTES.txt"), "names: {names:?}");
    // Joliet names are limited to 64 UCS-2 characters (without -joliet-long).
    let truncated = "this-is-a-long-rock-ridge-file-name-that-needs-a-susp-continu.txt";
    assert!(names.contains(&truncated), "names: {names:?}");

    let vmlinuz = iso.lookup("casper/vmlinuz").unwrap().expect("vmlinuz");
    assert_eq!(vmlinuz.size, 5000);
    assert_eq!(iso.read_file(&vmlinuz).unwrap(), pattern(5000, 1));

    let long = iso
        .lookup(truncated)
        .unwrap()
        .expect("truncated Joliet name");
    assert_eq!(iso.read_file(&long).unwrap(), pattern(300, 8));

    let initrd = iso
        .lookup("CASPER/INITRD")
        .unwrap()
        .expect("case-insensitive fallback");
    assert_eq!(initrd.size, 20000);
    assert_eq!(iso.read_file(&initrd).unwrap(), pattern(20000, 2));
}

#[test]
fn reads_plain_iso_level_one_names() {
    let mut iso = open_fixture("plain.iso");
    assert_eq!(iso.volume_label(), "VADER_PLAIN");
    assert!(!iso.has_rock_ridge());
    assert!(!iso.has_joliet());

    let root = iso.root().clone();
    let entries = iso.list(&root).unwrap();
    let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names.len(), 4, "names: {names:?}");
    assert!(names.contains(&"CASPER"));
    assert!(names.contains(&"BOOT"));
    assert!(names.iter().all(|n| !n.contains(';')));

    // Plain ISO identifiers are upper-case; lookups stay case-insensitive.
    let vmlinuz = iso.lookup("casper/vmlinuz").unwrap().expect("vmlinuz");
    assert_eq!(vmlinuz.size, 5000);
    assert_eq!(iso.read_file(&vmlinuz).unwrap(), pattern(5000, 1));

    let readme = iso.lookup("boot/readme.txt").unwrap().expect("readme");
    assert_eq!(readme.size, 20);
    assert_eq!(iso.read_file(&readme).unwrap(), b"plain iso test file\n");
}

#[test]
fn root_alias_patch_adds_a_rock_ridge_file() {
    let mut image = open_fixture("rr.iso");
    let patch = image
        .root_alias_patch(b"V.ISO;1", b"v", 0, 0x12345)
        .unwrap();
    let mut bytes = fixture_bytes("rr.iso");
    let start = usize::try_from(patch.offset).unwrap();
    bytes[start..start + patch.data.len()].copy_from_slice(&patch.data);

    let mut patched = IsoImage::open(bytes).unwrap();
    let alias = patched.lookup("/v").unwrap().expect("root alias");
    assert!(!alias.is_dir);
    assert_eq!(alias.size, 0x12345);
    assert_eq!(alias.extents.len(), 1);
    assert_eq!(alias.extents[0].lba, 0);
    assert_eq!(alias.extents[0].len, 0x12345);
}

#[test]
fn rejects_non_iso_data() {
    let zeros = vec![0u8; 64 * 1024];
    match IsoImage::open(zeros) {
        Err(Error::Corrupt(_)) => {}
        Ok(_) => panic!("zeroed data must not open as ISO"),
        Err(other) => panic!("unexpected error: {other:?}"),
    }
}
