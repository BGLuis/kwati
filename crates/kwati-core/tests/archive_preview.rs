use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use kwati_core::preview::Preview;
use kwati_core::{
    compress_entries, preview_archive, ArchiveError, ArchiveFormat, ArchiveListing, ArchivePreview,
    ArchivePreviewLimits, CompressOptions,
};

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path =
            std::env::temp_dir().join(format!("kwati_archive_preview_{}_{id}", std::process::id()));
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

fn compress(source: &Path, output: &Path, options: CompressOptions) {
    compress_entries(&[source.to_path_buf()], output, &options, &mut |_| {}).unwrap();
}

fn options(format: ArchiveFormat) -> CompressOptions {
    CompressOptions::new(format, Arc::new(AtomicBool::new(false)))
}

/// Without a tight deadline, so that a busy machine does not change the result.
fn patient() -> ArchivePreviewLimits {
    ArchivePreviewLimits {
        time: Duration::from_secs(60),
        ..ArchivePreviewLimits::default()
    }
}

fn preview(path: &Path, limits: &ArchivePreviewLimits) -> Result<ArchivePreview, ArchiveError> {
    preview_archive(path, limits, &AtomicBool::new(false))
}

fn listing(path: &Path, limits: &ArchivePreviewLimits) -> ArchiveListing {
    match preview(path, limits).unwrap() {
        ArchivePreview::Listing(listing) => listing,
        other => panic!("{}: expected a listing, got {other:?}", path.display()),
    }
}

fn outline(listing: &ArchiveListing) -> Vec<String> {
    listing
        .rows
        .iter()
        .map(|row| {
            let slash = if row.is_dir { "/" } else { "" };
            format!("{}{}{slash}", "  ".repeat(row.depth), row.name)
        })
        .collect()
}

fn tar_entry(
    builder: &mut tar::Builder<impl Write>,
    kind: tar::EntryType,
    name: &[u8],
    data: &[u8],
) {
    let mut header = tar::Header::new_ustar();
    // `set_path` refuses the unsafe names some of these tests need.
    header.as_old_mut().name[..name.len()].copy_from_slice(name);
    header.set_entry_type(kind);
    header.set_mode(0o644);
    header.set_size(data.len() as u64);
    header.set_cksum();
    builder.append(&header, data).unwrap();
}

/// Gzip members of 1 MiB of zeros: a file of a few megabytes that expands to `mib` MiB.
fn append_gzip_zeros(file: &mut File, mib: usize) {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    encoder.write_all(&vec![0; 1024 * 1024]).unwrap();
    let member = encoder.finish().unwrap();
    for _ in 0..mib {
        file.write_all(&member).unwrap();
    }
}

fn gzip(data: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

/// Writes the same tar twice, plain and compressed: one is read by seeking, the other is not.
fn write_tars(dir: &TestDir, tar: &[u8]) -> [PathBuf; 2] {
    let paths = [dir.join("t.tar"), dir.join("t.tar.gz")];
    fs::write(&paths[0], tar).unwrap();
    fs::write(&paths[1], gzip(tar)).unwrap();
    paths
}

#[test]
fn every_container_format_shows_the_same_tree() {
    let dir = TestDir::new();
    let source = dir.join("projeto");
    fs::create_dir_all(source.join("src/views")).unwrap();
    fs::create_dir_all(source.join("vazia")).unwrap();
    fs::write(source.join("src/views/lista.rs"), "abc").unwrap();
    fs::write(source.join("src/main.rs"), "hello").unwrap();
    fs::write(source.join("Zebra.txt"), "z").unwrap();
    fs::write(source.join("relatório.txt"), "12").unwrap();

    for format in [
        ArchiveFormat::Zip,
        ArchiveFormat::SevenZ,
        ArchiveFormat::Tar,
        ArchiveFormat::TarGz,
        ArchiveFormat::TarXz,
        ArchiveFormat::TarZst,
        ArchiveFormat::TarBz2,
        ArchiveFormat::TarLzma,
    ] {
        let archive = dir.join(&format!("a.{}", format.extension()));
        compress(&source, &archive, options(format));
        let listing = listing(&archive, &patient());
        assert_eq!(
            outline(&listing),
            [
                "projeto/",
                "  src/",
                "    views/",
                "      lista.rs",
                "    main.rs",
                "  vazia/",
                "  relatório.txt",
                "  Zebra.txt",
            ],
            "{format:?}"
        );
        assert_eq!(
            (listing.file_count, listing.dir_count, listing.total_size),
            (4, 4, 11),
            "{format:?}"
        );
        assert!(!listing.incomplete && !listing.encrypted, "{format:?}");
    }
}

#[test]
fn a_compressed_file_shows_the_beginning_of_its_text() {
    let dir = TestDir::new();
    let text = dir.join("notas.txt");
    let binary = dir.join("dados.bin");
    fs::write(&text, "linha\n".repeat(1000)).unwrap();
    fs::write(&binary, [0, 1, 2, 3]).unwrap();
    let limits = ArchivePreviewLimits {
        max_file_bytes: 12,
        ..patient()
    };
    for format in [
        ArchiveFormat::Gz,
        ArchiveFormat::Xz,
        ArchiveFormat::Zst,
        ArchiveFormat::Bz2,
    ] {
        for (source, expected) in [
            (&text, Preview::Text("linha\nlinha\n".into())),
            (&binary, Preview::Binary),
        ] {
            let archive = dir.join(&format!("a.{}", format.extension()));
            let _ = fs::remove_file(&archive);
            compress(source, &archive, options(format));
            assert_eq!(
                preview(&archive, &limits).unwrap(),
                ArchivePreview::File(expected),
                "{format:?}"
            );
        }
    }
}

#[test]
fn counts_go_on_after_the_last_row_and_stop_at_the_item_limit() {
    let dir = TestDir::new();
    let mut tar = tar::Builder::new(Vec::new());
    for ix in 0..50 {
        tar_entry(
            &mut tar,
            tar::EntryType::Regular,
            format!("f{ix:02}").as_bytes(),
            b"x",
        );
    }
    for path in write_tars(&dir, &tar.into_inner().unwrap()) {
        let few_rows = ArchivePreviewLimits {
            max_rows: 10,
            ..patient()
        };
        let all = listing(&path, &few_rows);
        assert_eq!((all.rows.len(), all.file_count), (10, 50));
        assert!(!all.incomplete);

        let few_items = ArchivePreviewLimits {
            max_items: 20,
            ..patient()
        };
        let some = listing(&path, &few_items);
        assert_eq!((some.rows.len(), some.file_count), (20, 20));
        assert!(some.incomplete);
    }
}

#[test]
fn running_out_of_time_keeps_what_was_read() {
    let dir = TestDir::new();
    let path = dir.join("bomba.tar.gz");
    let mut tar = tar::Builder::new(Vec::new());
    tar_entry(&mut tar, tar::EntryType::Regular, b"a.txt", b"hello");
    let mut head = tar.into_inner().unwrap();
    head.truncate(1024);
    let huge_mib = 64 * 1024;
    let mut header = tar::Header::new_gnu();
    header.set_path("enorme.bin").unwrap();
    header.set_size(huge_mib as u64 * 1024 * 1024);
    header.set_cksum();
    head.extend_from_slice(header.as_bytes());
    let mut file = File::create(&path).unwrap();
    file.write_all(&gzip(&head)).unwrap();
    append_gzip_zeros(&mut file, huge_mib);
    drop(file);

    let limits = ArchivePreviewLimits {
        time: Duration::from_millis(300),
        ..ArchivePreviewLimits::default()
    };
    let started = Instant::now();
    let found = listing(&path, &limits);
    let elapsed = started.elapsed();
    assert_eq!(outline(&found), ["a.txt", "enorme.bin"]);
    assert!(found.incomplete);
    assert!(elapsed < Duration::from_secs(5), "took {elapsed:?}");
}

#[test]
fn a_cancelled_preview_is_an_error() {
    let dir = TestDir::new();
    let source = dir.join("a.txt");
    fs::write(&source, "hello").unwrap();
    for format in [
        ArchiveFormat::Zip,
        ArchiveFormat::SevenZ,
        ArchiveFormat::Tar,
        ArchiveFormat::TarGz,
        ArchiveFormat::Gz,
    ] {
        let archive = dir.join(&format!("a.{}", format.extension()));
        compress(&source, &archive, options(format));
        let result = preview_archive(&archive, &patient(), &AtomicBool::new(true));
        assert!(
            matches!(result, Err(ArchiveError::Cancelled)),
            "{format:?}: {result:?}"
        );
    }
}

#[test]
fn a_huge_extension_header_is_not_loaded_but_a_big_file_is_skipped() {
    let dir = TestDir::new();
    let big = vec![b'x'; 3 * 1024 * 1024];
    let build = |extension: &[u8]| {
        let mut tar = tar::Builder::new(Vec::new());
        tar_entry(&mut tar, tar::EntryType::Regular, b"grande.bin", &big);
        tar_entry(&mut tar, tar::EntryType::GNULongName, b"longo", extension);
        tar_entry(&mut tar, tar::EntryType::Regular, b"depois.txt", b"x");
        tar.into_inner().unwrap()
    };

    for path in write_tars(&dir, &build(b"nome-longo.txt\0")) {
        let found = listing(&path, &patient());
        assert_eq!(outline(&found), ["grande.bin", "nome-longo.txt"]);
        assert!(!found.incomplete, "{}", path.display());
    }
    for path in write_tars(&dir, &build(&big)) {
        let found = listing(&path, &patient());
        assert_eq!(outline(&found), ["grande.bin"], "{}", path.display());
        assert!(found.incomplete, "{}", path.display());
    }
}

#[test]
fn unsafe_names_are_left_out_and_reported() {
    let dir = TestDir::new();
    let mut tar = tar::Builder::new(Vec::new());
    tar_entry(&mut tar, tar::EntryType::Regular, b"../fora.txt", b"x");
    tar_entry(&mut tar, tar::EntryType::Regular, b"/etc/passwd", b"x");
    tar_entry(&mut tar, tar::EntryType::Regular, b"./dentro.txt", b"x");
    for path in write_tars(&dir, &tar.into_inner().unwrap()) {
        let found = listing(&path, &patient());
        assert_eq!(outline(&found), ["dentro.txt"]);
        assert!(found.incomplete);
    }
}

#[test]
fn the_global_header_git_archive_writes_is_not_a_file() {
    let dir = TestDir::new();
    let mut tar = tar::Builder::new(Vec::new());
    tar_entry(
        &mut tar,
        tar::EntryType::XGlobalHeader,
        b"pax_global_header",
        b"19 comment=abcdefg\n",
    );
    tar_entry(&mut tar, tar::EntryType::Regular, b"README.md", b"x");
    for path in write_tars(&dir, &tar.into_inner().unwrap()) {
        let found = listing(&path, &patient());
        assert_eq!(outline(&found), ["README.md"]);
        assert!(!found.incomplete);
    }
}

#[test]
fn folders_nested_deeper_than_the_stack_are_listed() {
    let dir = TestDir::new();
    let depth = 40_000;
    let mut name = "a/".repeat(depth).into_bytes();
    name.push(0);
    let mut tar = tar::Builder::new(Vec::new());
    tar_entry(&mut tar, tar::EntryType::GNULongName, b"longo", &name);
    tar_entry(&mut tar, tar::EntryType::Directory, b"a", b"");
    for path in write_tars(&dir, &tar.into_inner().unwrap()) {
        let found = listing(&path, &patient());
        assert_eq!((found.dir_count, found.rows.len()), (depth, 1000));
    }
}

#[test]
fn a_password_hides_the_names_only_when_the_format_encrypts_them() {
    let dir = TestDir::new();
    let source = dir.join("segredo.txt");
    fs::write(&source, "hello").unwrap();

    let zip = dir.join("a.zip");
    compress(
        &source,
        &zip,
        options(ArchiveFormat::Zip).with_password("x"),
    );
    let found = listing(&zip, &patient());
    assert_eq!(outline(&found), ["segredo.txt"]);
    assert!(found.encrypted);

    let seven = dir.join("a.7z");
    compress(
        &source,
        &seven,
        options(ArchiveFormat::SevenZ).with_password("x"),
    );
    let err = preview(&seven, &patient()).unwrap_err();
    assert!(err.is_password_error(), "{err:?}");
}

#[test]
fn a_file_that_is_not_what_its_name_says_is_an_error() {
    let dir = TestDir::new();
    for name in ["a.zip", "a.7z", "a.tar", "a.tar.gz", "a.tar.xz", "a.gz"] {
        let path = dir.join(name);
        fs::write(&path, [0xAB; 4096]).unwrap();
        assert!(preview(&path, &patient()).is_err(), "{name}");
    }
    assert!(preview(&dir.join("nada.zip"), &patient()).is_err());
}

#[test]
fn rar_is_listed_and_its_encryption_reported() {
    let fixture = |name: &str| {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/rar")
            .join(name)
    };

    let rar4 = listing(&fixture("test_read_format_rar.rar"), &patient());
    assert_eq!(
        (rar4.dir_count, rar4.encrypted, rar4.incomplete),
        (2, false, false)
    );
    assert!(rar4
        .rows
        .iter()
        .any(|row| row.name == "test.txt" && row.depth == 1 && row.size == 20));

    let volumes = listing(
        &fixture("test_read_format_rar5_multiarchive_solid.part01.rar"),
        &patient(),
    );
    assert_eq!(volumes.file_count, 9);

    assert!(listing(&fixture("test_read_format_rar4_encrypted.rar"), &patient()).encrypted);
    assert!(matches!(
        preview(
            &fixture("test_read_format_rar5_encrypted_filenames.rar"),
            &patient()
        ),
        Err(ArchiveError::PasswordRequired)
    ));
}
