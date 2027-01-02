use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use kwati_core::{
    extract_archive, list_archive_entries, ArchiveError, ConflictPolicy, CopyOutcome,
    ExtractOptions,
};

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path =
            std::env::temp_dir().join(format!("kwati_archive_rar_{}_{id}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/rar")
        .join(name)
}

fn options() -> ExtractOptions {
    ExtractOptions::new(ConflictPolicy::Replace, Arc::new(AtomicBool::new(false)))
}

fn extract(archive: &Path, dest: &Path, options: &ExtractOptions) -> Result<(), ArchiveError> {
    extract_archive(archive, dest, options, &mut |_| {}).map(|outcome| {
        assert_eq!(outcome, CopyOutcome::Completed);
    })
}

/// Nothing was delivered, and the staging directory next to the destination is gone too.
fn assert_nothing_left(dest: &Path) {
    let left: Vec<_> = [dest, dest.parent().unwrap()]
        .into_iter()
        .filter_map(|dir| fs::read_dir(dir).ok())
        .flatten()
        .map(|child| child.unwrap().path())
        .filter(|path| path != dest && path.extension().is_none_or(|ext| ext != "rar"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(!0u32, |crc, byte| {
        (0..8).fold(crc ^ u32::from(*byte), |crc, _| {
            (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg())
        })
    })
}

/// A RAR 5 block whose sizes all fit in one byte.
fn rar5_block(body: &[u8]) -> Vec<u8> {
    let mut sized = vec![u8::try_from(body.len()).unwrap()];
    assert!(body.len() < 0x80);
    sized.extend_from_slice(body);
    let mut block = crc32(&sized).to_le_bytes().to_vec();
    block.extend(sized);
    block
}

enum Content<'a> {
    Stored(&'a [u8]),
    Directory,
    SymlinkTo(&'a str),
}

fn rar5_archive(entries: &[(&str, Content)]) -> Vec<u8> {
    const FILE: u8 = 2;
    const HAS_EXTRA: u8 = 1;
    const HAS_DATA: u8 = 2;
    const IS_DIRECTORY: u8 = 1;
    const HAS_CRC: u8 = 4;
    const MODE_755: [u8; 2] = [0xED, 0x03];
    const UNIX: u8 = 1;
    const REDIRECTION: u8 = 5;
    const UNIX_SYMLINK: u8 = 1;

    let mut archive = b"Rar!\x1A\x07\x01\x00".to_vec();
    archive.extend(rar5_block(&[1, 0, 0]));
    for (name, content) in entries {
        let (data, extra) = match content {
            Content::Stored(data) => (*data, Vec::new()),
            Content::Directory => (&[][..], Vec::new()),
            Content::SymlinkTo(target) => {
                let mut record = vec![REDIRECTION, UNIX_SYMLINK, 0, target.len() as u8];
                record.extend_from_slice(target.as_bytes());
                record.insert(0, record.len() as u8);
                (&[][..], record)
            }
        };
        let mut header = vec![FILE];
        if extra.is_empty() {
            header.extend([HAS_DATA, data.len() as u8]);
        } else {
            header.extend([HAS_EXTRA | HAS_DATA, extra.len() as u8, data.len() as u8]);
        }
        if matches!(content, Content::Directory) {
            header.extend([IS_DIRECTORY, 0]);
            header.extend(MODE_755);
        } else {
            header.extend([HAS_CRC, data.len() as u8]);
            header.extend(MODE_755);
            header.extend(crc32(data).to_le_bytes());
        }
        header.extend([0, UNIX, name.len() as u8]);
        header.extend_from_slice(name.as_bytes());
        header.extend(extra);
        archive.extend(rar5_block(&header));
        archive.extend_from_slice(data);
    }
    archive.extend(rar5_block(&[5, 0, 0]));
    archive
}

#[test]
fn lists_names_sizes_and_encryption() {
    let entries = list_archive_entries(&fixture("test_read_format_rar.rar"), &options()).unwrap();
    let text = entries
        .iter()
        .find(|entry| entry.path == Path::new("testdir/test.txt"))
        .unwrap();
    assert_eq!((text.size, text.is_dir, text.encrypted), (20, false, false));
    assert!(entries
        .iter()
        .any(|entry| entry.path == Path::new("testemptydir") && entry.is_dir));

    let encrypted =
        list_archive_entries(&fixture("test_read_format_rar4_encrypted.rar"), &options()).unwrap();
    assert!(encrypted.iter().any(|entry| entry.encrypted));

    assert!(matches!(
        list_archive_entries(
            &fixture("test_read_format_rar_encryption_header.rar"),
            &options()
        ),
        Err(ArchiveError::PasswordRequired)
    ));
}

#[test]
fn extracts_rar4_with_directories_and_links() {
    let tmp = TestDir::new();
    let out = tmp.join("out");
    extract(&fixture("test_read_format_rar.rar"), &out, &options()).unwrap();

    assert_eq!(
        fs::read(out.join("test.txt")).unwrap(),
        b"test text document\r\n"
    );
    assert_eq!(
        fs::read(out.join("testdir/test.txt")).unwrap(),
        b"test text document\r\n"
    );
    assert!(out.join("testemptydir").is_dir());
    #[cfg(unix)]
    assert_eq!(
        fs::read_link(out.join("testlink")).unwrap(),
        Path::new("test.txt")
    );
}

#[test]
fn extracts_rar5_solid_streams_and_hard_links() {
    let tmp = TestDir::new();
    let solid = tmp.join("solid");
    extract(
        &fixture("test_read_format_rar5_multiple_files_solid.rar"),
        &solid,
        &options(),
    )
    .unwrap();
    for name in ["test1.bin", "test2.bin", "test3.bin", "test4.bin"] {
        assert_eq!(fs::metadata(solid.join(name)).unwrap().len(), 4096);
    }

    let linked = tmp.join("linked");
    extract(
        &fixture("test_read_format_rar5_hardlink.rar"),
        &linked,
        &options(),
    )
    .unwrap();
    let original = fs::read(linked.join("file.txt")).unwrap();
    assert_eq!(original.len(), 5);
    assert_eq!(fs::read(linked.join("hardlink.txt")).unwrap(), original);
}

#[test]
fn keeps_the_modification_time() {
    let tmp = TestDir::new();
    let out = tmp.join("out");
    extract(
        &fixture("test_read_format_rar5_hardlink.rar"),
        &out,
        &options(),
    )
    .unwrap();
    let modified = fs::metadata(out.join("file.txt"))
        .unwrap()
        .modified()
        .unwrap();
    let day = UNIX_EPOCH + Duration::from_secs(1_555_459_200);
    assert!(modified >= day && modified < day + Duration::from_secs(86_400));
}

#[test]
fn volumes_are_joined_and_a_missing_one_is_an_error() {
    let volume = |n: u8| format!("test_read_format_rar5_multiarchive_solid.part0{n}.rar");
    let tmp = TestDir::new();
    let out = tmp.join("out");
    extract(&fixture(&volume(1)), &out, &options()).unwrap();
    assert_eq!(fs::read_dir(&out).unwrap().count(), 9);
    assert_eq!(
        fs::metadata(out.join("elf-Linux-ARMv7-ls")).unwrap().len(),
        90_808
    );

    let partial = TestDir::new();
    for n in [1, 2, 4] {
        fs::copy(fixture(&volume(n)), partial.join(&volume(n))).unwrap();
    }
    let out = partial.join("out");
    extract(&partial.join(&volume(1)), &out, &options()).unwrap_err();
    assert_nothing_left(&out);
}

#[test]
fn a_damaged_archive_leaves_nothing_behind() {
    let tmp = TestDir::new();
    let archive = tmp.join("damaged.rar");
    let mut bytes = rar5_archive(&[("a.txt", Content::Stored(b"some content"))]);
    let data = bytes
        .windows(4)
        .position(|window| window == b"some")
        .unwrap();
    fs::write(&archive, &bytes).unwrap();
    extract(&archive, &tmp.join("intact"), &options()).unwrap();
    fs::remove_dir_all(tmp.join("intact")).unwrap();

    bytes[data] ^= 1;
    fs::write(&archive, &bytes).unwrap();
    let out = tmp.join("out");
    assert!(matches!(
        extract(&archive, &out, &options()),
        Err(ArchiveError::InvalidArchive(_))
    ));
    assert_nothing_left(&out);
}

#[test]
fn entries_cannot_leave_the_destination() {
    let tmp = TestDir::new();
    let archive = tmp.join("evil.rar");
    for entry in [
        ("../evil.txt", Content::Stored(b"")),
        ("/evil.txt", Content::Stored(b"")),
        ("link", Content::SymlinkTo("../../outside")),
        ("link", Content::SymlinkTo("/etc")),
    ] {
        let name = entry.0;
        fs::write(&archive, rar5_archive(&[entry])).unwrap();
        let out = tmp.join("out");
        let result = extract(&archive, &out, &options());
        assert!(
            matches!(result, Err(ArchiveError::UnsafePath { .. })),
            "{name}: {result:?}"
        );
        assert_nothing_left(&out);
    }
}

/// Each link alone stays inside, but together they lead to the parent of the staging directory.
#[cfg(unix)]
#[test]
fn an_entry_replaces_a_link_instead_of_following_it() {
    use std::os::unix::fs::PermissionsExt;

    for content in [Content::Directory, Content::Stored(b"data")] {
        let tmp = TestDir::new();
        let archive = tmp.join("links.rar");
        let bytes = rar5_archive(&[
            ("a/b/up", Content::SymlinkTo("../..")),
            ("out", Content::SymlinkTo("a/b/up/..")),
            ("out", content),
        ]);
        fs::write(&archive, bytes).unwrap();
        fs::set_permissions(&tmp.0, fs::Permissions::from_mode(0o700)).unwrap();

        let dest = tmp.join("dest");
        let result = extract(&archive, &dest, &options());

        let mode = fs::metadata(&tmp.0).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700, "{result:?}");
        result.unwrap();
        assert!(!fs::symlink_metadata(dest.join("out")).unwrap().is_symlink());
    }
}

#[test]
fn limits_apply_to_what_is_decompressed() {
    let tmp = TestDir::new();
    let archive = fixture("test_read_format_rar5_multiple_files_solid.rar");
    let out = tmp.join("out");

    let mut file = options();
    file.limits.max_file_bytes = 4095;
    let mut total = options();
    total.limits.max_total_bytes = 3 * 4096;
    let mut entries = options();
    entries.limits.max_entries = 3;
    for (options, expected) in [
        (file, "file_size"),
        (total, "total_size"),
        (entries, "entries"),
    ] {
        match extract(&archive, &out, &options) {
            Err(ArchiveError::LimitExceeded { kind, .. }) => assert_eq!(kind, expected),
            other => panic!("{expected}: {other:?}"),
        }
        assert_nothing_left(&out);
    }
}

#[test]
fn cancelling_midway_leaves_nothing_behind() {
    let tmp = TestDir::new();
    let out = tmp.join("out");
    let options = options();
    let outcome = extract_archive(
        &fixture("test_read_format_rar5_multiple_files_solid.rar"),
        &out,
        &options,
        &mut |progress| {
            if progress.bytes_done > 0 {
                options.cancel.store(true, Ordering::Relaxed);
            }
        },
    )
    .unwrap();
    assert_eq!(outcome, CopyOutcome::Cancelled);
    assert_nothing_left(&out);
}

/// One test, because `PATH` belongs to the whole process.
#[cfg(unix)]
#[test]
fn only_encrypted_archives_need_an_external_tool() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TestDir::new();
    let bin = tmp.join("bin");
    fs::create_dir(&bin).unwrap();
    std::env::set_var("PATH", &bin);

    let plain = tmp.join("plain");
    extract(&fixture("test_read_format_rar.rar"), &plain, &options()).unwrap();

    let archive = fixture("test_read_format_rar4_encrypted.rar");
    let out = tmp.join("out");
    assert!(matches!(
        extract(&archive, &out, &options()),
        Err(ArchiveError::ToolMissing { .. })
    ));

    let tool = bin.join("unrar");
    fs::write(
        &tool,
        "#!/bin/sh\nfor last; do :; done\nprintf '%s' \"$*\" > \"${last}args.txt\"\n",
    )
    .unwrap();
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(matches!(
        extract(&archive, &out, &options()),
        Err(ArchiveError::PasswordRequired)
    ));

    let mut with_password = options();
    with_password.password = Some("segredo".to_string());
    extract(&archive, &out, &with_password).unwrap();
    let args = fs::read_to_string(out.join("args.txt")).unwrap();
    assert!(args.contains("-psegredo"), "{args}");
}
