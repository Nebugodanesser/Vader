use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;

use vader_ntfs::{BlockDevice, Error, Ntfs};

struct FileDevice {
    file: File,
}

impl BlockDevice for FileDevice {
    fn read(&mut self, offset: u64, buf: &mut [u8]) -> Result<(), Error> {
        self.file
            .seek(SeekFrom::Start(offset))
            .map_err(|_| Error::Io)?;
        self.file.read_exact(buf).map_err(|_| Error::Io)
    }
}

fn fixture_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/fixture.ntfs")
}

fn open_fixture() -> Ntfs<FileDevice> {
    let file = File::open(fixture_path()).expect("fixture image");
    Ntfs::open(FileDevice { file }).expect("fixture must be valid NTFS")
}

fn pattern(n: usize, seed: u8) -> Vec<u8> {
    (0..n)
        .map(|i| ((i * 31 + seed as usize) & 0xff) as u8)
        .collect()
}

#[test]
fn opens_volume_and_lists_root() {
    let mut ntfs = open_fixture();
    assert_eq!(ntfs.cluster_size(), 4096);
    assert_eq!(ntfs.mft_record_size(), 1024);
    assert!(ntfs.volume_serial() != 0);
    let image_len = std::fs::metadata(fixture_path()).unwrap().len();
    assert_eq!(ntfs.volume_size(), image_len - 512);

    let root = ntfs.list_dir(vader_ntfs::ROOT_RECORD).unwrap();
    let names: Vec<&str> = root.iter().map(|e| e.name.as_str()).collect();
    assert!(names.contains(&"ISO"), "root entries: {names:?}");
    assert!(names.contains(&"hello.txt"), "root entries: {names:?}");
    let iso = root.iter().find(|e| e.name == "ISO").unwrap();
    assert!(iso.is_dir);
    assert!(root.iter().any(|e| e.name.eq_ignore_ascii_case("iso")));
}

#[test]
fn lists_iso_directory_without_dos_aliases() {
    let mut ntfs = open_fixture();
    let iso = ntfs.lookup("ISO").unwrap().expect("ISO directory");
    assert!(iso.is_dir);
    let entries = ntfs.list_dir(iso.record).unwrap();
    let mut names: Vec<String> = entries.iter().map(|e| e.name.clone()).collect();
    names.sort();
    assert_eq!(
        names,
        vec![
            "Fedora-Workstation-Live-45-1.4.x86_64.iso",
            "Win10_22H2_Russian_x64v1.iso",
            "notes with spaces.txt",
            "subdir",
            "ubuntu-24.04.4-desktop-amd64.iso",
        ]
    );
    // No 8.3 DOS alias leaked through.
    assert!(!names
        .iter()
        .any(|n| n.ends_with("~1.ISO") || n.ends_with("~1.TXT")));

    let fedora = entries
        .iter()
        .find(|e| e.name.starts_with("Fedora"))
        .unwrap();
    assert!(!fedora.is_dir);
    assert_eq!(fedora.size, 300_000);

    let subdir = entries.iter().find(|e| e.name == "subdir").unwrap();
    assert!(subdir.is_dir);
}

#[test]
fn reads_resident_and_non_resident_files() {
    let mut ntfs = open_fixture();

    // Resident $DATA (fits inside the MFT record).
    let hello = ntfs.lookup("hello.txt").unwrap().unwrap();
    let hello_file = ntfs.open_file(hello.record).unwrap();
    assert_eq!(hello_file.size(), 17);
    assert_eq!(ntfs.read_file(&hello_file).unwrap(), b"Hello from NTFS!\n");

    // Non-resident $DATA spread over many clusters.
    let ubuntu = ntfs
        .lookup("ISO/ubuntu-24.04.4-desktop-amd64.iso")
        .unwrap()
        .unwrap();
    let file = ntfs.open_file(ubuntu.record).unwrap();
    assert_eq!(file.size(), 1_500_000);
    let whole = ntfs.read_file(&file).unwrap();
    assert_eq!(whole, pattern(1_500_000, 7));

    // Unaligned partial reads across cluster boundaries.
    let mut buf = [0u8; 5000];
    let n = ntfs.read_file_at(&file, 4090, &mut buf).unwrap();
    assert_eq!(n, 5000);
    let start = 4090usize;
    let expected: Vec<u8> = (start..start + 5000)
        .map(|i| ((i * 31 + 7) & 0xff) as u8)
        .collect();
    assert_eq!(&buf[..], &expected[..]);

    // Reading past EOF returns zero bytes.
    let mut tail = [0xAAu8; 16];
    assert_eq!(ntfs.read_file_at(&file, 1_500_000, &mut tail).unwrap(), 0);
    let n = ntfs.read_file_at(&file, 1_499_990, &mut tail).unwrap();
    assert_eq!(n, 10);
    assert_eq!(&tail[..10], &pattern(1_500_000, 7)[1_499_990..]);
}

#[test]
fn handles_64bit_sparse_file() {
    let mut ntfs = open_fixture();
    let entry = ntfs
        .lookup("ISO/Win10_22H2_Russian_x64v1.iso")
        .unwrap()
        .unwrap();
    assert_eq!(entry.size, 5 * 1024 * 1024 * 1024 + 12345);
    let file = ntfs.open_file(entry.record).unwrap();
    assert_eq!(file.size(), 5 * 1024 * 1024 * 1024 + 12345);

    let mut buf = [0x55u8; 8192];
    let n = ntfs.read_file_at(&file, 0, &mut buf).unwrap();
    assert_eq!(n, 8192);
    assert!(
        buf.iter().all(|&b| b == 0),
        "sparse region must read as zero"
    );

    let near_end = file.size() - 100;
    let mut tail = [0x55u8; 200];
    let n = ntfs.read_file_at(&file, near_end, &mut tail).unwrap();
    assert_eq!(n, 100);
    assert!(tail[..100].iter().all(|&b| b == 0));
}

#[test]
fn resolves_nested_paths_and_case() {
    let mut ntfs = open_fixture();
    let nested = ntfs
        .lookup(r"iso\SUBDIR\Nested.BIN")
        .unwrap()
        .expect("nested file");
    assert_eq!(nested.size, 70_000);
    let file = ntfs.open_file(nested.record).unwrap();
    assert_eq!(ntfs.read_file(&file).unwrap(), pattern(70_000, 99));

    let spaced = ntfs
        .lookup("ISO/notes with spaces.txt")
        .unwrap()
        .expect("spaces in name");
    let file = ntfs.open_file(spaced.record).unwrap();
    assert_eq!(ntfs.read_file(&file).unwrap(), b"spaces in the name\n");

    assert!(ntfs.lookup("ISO/does-not-exist.iso").unwrap().is_none());
    assert!(ntfs.lookup("missing/dir/file.iso").unwrap().is_none());
}

#[test]
fn exposes_physical_extents_of_files() {
    let mut ntfs = open_fixture();
    let ubuntu = ntfs
        .lookup("ISO/ubuntu-24.04.4-desktop-amd64.iso")
        .unwrap()
        .unwrap();
    let file = ntfs.open_file(ubuntu.record).unwrap();
    let extents = file.data_extents().unwrap();
    assert!(!extents.is_empty());
    let total: u64 = extents.iter().map(|e| e.len).sum();
    assert_eq!(total, file.size());

    // Every extent must be cluster aligned and non-overlapping.
    for extent in &extents {
        assert_eq!(extent.offset % 4096, 0);
        assert!(extent.len > 0);
    }
    for pair in extents.windows(2) {
        assert!(pair[0].offset + pair[0].len < pair[1].offset);
    }

    // The bytes at the physical extents are the file contents, in order.
    let expected = pattern(1_500_000, 7);
    let mut assembled = Vec::new();
    for extent in &extents {
        let mut buf = vec![0u8; extent.len as usize];
        ntfs.device_mut().read(extent.offset, &mut buf).unwrap();
        assembled.extend_from_slice(&buf);
    }
    assembled.truncate(file.size() as usize);
    assert_eq!(assembled, expected);

    // Sparse and resident files cannot be described as plain extents.
    let sparse = ntfs
        .lookup("ISO/Win10_22H2_Russian_x64v1.iso")
        .unwrap()
        .unwrap();
    let sparse = ntfs.open_file(sparse.record).unwrap();
    assert!(matches!(sparse.data_extents(), Err(Error::Unsupported(_))));

    let hello = ntfs.lookup("hello.txt").unwrap().unwrap();
    let hello = ntfs.open_file(hello.record).unwrap();
    assert!(matches!(hello.data_extents(), Err(Error::Unsupported(_))));
}

#[test]
fn rejects_non_ntfs_data() {
    struct ZeroDevice;
    impl BlockDevice for ZeroDevice {
        fn read(&mut self, _offset: u64, buf: &mut [u8]) -> Result<(), Error> {
            buf.fill(0);
            Ok(())
        }
    }
    match Ntfs::open(ZeroDevice) {
        Err(Error::Corrupt(_)) => {}
        other => panic!("expected Corrupt, got {:?}", other.err()),
    }
}
