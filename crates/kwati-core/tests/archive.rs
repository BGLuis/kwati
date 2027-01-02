use kwati_core::{
    compress_entries, detect_archive_format, detect_archive_format_by_extension, extract_archive,
    has_single_root_dir, is_archive_path, list_archive_entries, suggested_archive_name,
    suggested_extract_dir, ArchiveError, ArchiveFormat, ArchiveLimits, CompressOptions,
    ConflictPolicy, CopyOutcome, ExtractOptions, Progress,
};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

struct TestDir {
    path: PathBuf,
}

impl TestDir {
    fn new(name: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "kwati_archive_test_{name}_{}_{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create test dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn default_extract_opts(policy: ConflictPolicy) -> ExtractOptions {
    ExtractOptions::new(policy, Arc::new(AtomicBool::new(false)))
}

fn default_compress_opts(format: ArchiveFormat) -> CompressOptions {
    CompressOptions::new(format, Arc::new(AtomicBool::new(false)))
}

fn build_sample_tree(root: &Path) -> PathBuf {
    let base = root.join("sample");
    fs::create_dir_all(base.join("empty_dir")).unwrap();
    fs::create_dir_all(base.join("nested/relatório")).unwrap();
    fs::create_dir_all(base.join("日本語")).unwrap();
    fs::write(base.join("hello.txt"), b"Hello, Kwati archive!").unwrap();
    fs::write(base.join("empty.txt"), b"").unwrap();
    fs::write(
        base.join("nested/relatório/café.txt"),
        "café naïve — ok\n".as_bytes(),
    )
    .unwrap();
    fs::write(base.join("日本語/ファイル.txt"), "テスト内容".as_bytes()).unwrap();
    base
}

fn assert_sample_tree(extracted_root: &Path) {
    assert!(extracted_root.join("sample").is_dir());
    assert!(extracted_root.join("sample/empty_dir").is_dir());
    assert_eq!(
        fs::read(extracted_root.join("sample/hello.txt")).unwrap(),
        b"Hello, Kwati archive!"
    );
    assert_eq!(
        fs::read(extracted_root.join("sample/empty.txt")).unwrap(),
        b""
    );
    assert_eq!(
        fs::read(extracted_root.join("sample/nested/relatório/café.txt")).unwrap(),
        "café naïve — ok\n".as_bytes()
    );
    assert_eq!(
        fs::read(extracted_root.join("sample/日本語/ファイル.txt")).unwrap(),
        "テスト内容".as_bytes()
    );
}

#[test]
fn format_detection_extensions_and_magic() {
    let cases = [
        ("a.tar.gz", Some(ArchiveFormat::TarGz)),
        ("a.TAR.GZ", Some(ArchiveFormat::TarGz)),
        ("a.tgz", Some(ArchiveFormat::TarGz)),
        ("a.tar.xz", Some(ArchiveFormat::TarXz)),
        ("a.txz", Some(ArchiveFormat::TarXz)),
        ("a.tar.lzma", Some(ArchiveFormat::TarLzma)),
        ("a.tlz", Some(ArchiveFormat::TarLzma)),
        ("a.tar.zst", Some(ArchiveFormat::TarZst)),
        ("a.tzst", Some(ArchiveFormat::TarZst)),
        ("a.tar.bz2", Some(ArchiveFormat::TarBz2)),
        ("a.tbz2", Some(ArchiveFormat::TarBz2)),
        ("a.tbz", Some(ArchiveFormat::TarBz2)),
        ("a.zip", Some(ArchiveFormat::Zip)),
        ("a.ZIP", Some(ArchiveFormat::Zip)),
        ("a.tar", Some(ArchiveFormat::Tar)),
        ("a.gz", Some(ArchiveFormat::Gz)),
        ("a.xz", Some(ArchiveFormat::Xz)),
        ("a.zst", Some(ArchiveFormat::Zst)),
        ("a.bz2", Some(ArchiveFormat::Bz2)),
        ("a.7z", Some(ArchiveFormat::SevenZ)),
        ("a.rar", Some(ArchiveFormat::Rar)),
        (".zip", None),
        ("notes.txt", None),
        ("report.docx", None),
    ];
    for (name, expected) in cases {
        assert_eq!(
            detect_archive_format_by_extension(Path::new(name)),
            expected,
            "extension detection mismatch for {name}"
        );
        assert_eq!(is_archive_path(Path::new(name)), expected.is_some());
    }

    let tmp = TestDir::new("magic");
    let magic_cases: &[(&str, &[u8], Option<ArchiveFormat>)] = &[
        ("no_ext_zip", b"PK\x03\x04rest", Some(ArchiveFormat::Zip)),
        (
            "unknown.bin",
            b"7z\xBC\xAF\x27\x1C\x00\x04",
            Some(ArchiveFormat::SevenZ),
        ),
        (
            "no_ext_rar",
            b"Rar!\x1A\x07\x01\x00",
            Some(ArchiveFormat::Rar),
        ),
        ("no_ext_gz", b"\x1F\x8B\x08\x00", Some(ArchiveFormat::Gz)),
        ("no_ext_xz", b"\xFD7zXZ\x00rest", Some(ArchiveFormat::Xz)),
        (
            "no_ext_zst",
            b"\x28\xB5\x2F\xFDrest",
            Some(ArchiveFormat::Zst),
        ),
        ("no_ext_bz2", b"BZh9rest", Some(ArchiveFormat::Bz2)),
        // Office ZIP containers must NOT be misclassified as archives by magic fallback.
        ("report.docx", b"PK\x03\x04office", None),
        ("book.epub", b"PK\x03\x04epub", None),
        ("app.jar", b"PK\x03\x04jar", None),
    ];
    for (name, bytes, expected) in magic_cases {
        let p = tmp.path().join(name);
        fs::write(&p, bytes).unwrap();
        assert_eq!(
            detect_archive_format(&p),
            *expected,
            "magic detection mismatch for {name}"
        );
    }

    // TAR magic at offset 257.
    let mut tar_magic = vec![0u8; 265];
    tar_magic[257..262].copy_from_slice(b"ustar");
    let tar_path = tmp.path().join("no_ext_tar");
    fs::write(&tar_path, tar_magic).unwrap();
    assert_eq!(detect_archive_format(&tar_path), Some(ArchiveFormat::Tar));

    assert_eq!(
        suggested_extract_dir(Path::new("/tmp/foo.tar.gz")),
        PathBuf::from("/tmp/foo")
    );
    assert_eq!(
        suggested_extract_dir(Path::new("/tmp/archive.zip")),
        PathBuf::from("/tmp/archive")
    );
    assert_eq!(
        suggested_extract_dir(Path::new("/tmp/mystery")),
        PathBuf::from("/tmp/mystery-extracted")
    );

    assert_eq!(
        suggested_archive_name(&[PathBuf::from("/a/b/doc.txt")], ArchiveFormat::Zip),
        "doc.zip"
    );
    assert_eq!(
        suggested_archive_name(&[PathBuf::from("/a/b/doc.txt")], ArchiveFormat::Gz),
        "doc.txt.gz"
    );
    assert_eq!(
        suggested_archive_name(
            &[
                PathBuf::from("/a/proj/one.txt"),
                PathBuf::from("/a/proj/two.txt")
            ],
            ArchiveFormat::TarGz
        ),
        "proj.tar.gz"
    );
}

#[test]
fn round_trip_all_container_formats() {
    let formats = [
        ArchiveFormat::Zip,
        ArchiveFormat::Tar,
        ArchiveFormat::TarGz,
        ArchiveFormat::TarXz,
        ArchiveFormat::TarLzma,
        ArchiveFormat::TarZst,
        ArchiveFormat::TarBz2,
        ArchiveFormat::SevenZ,
    ];

    for format in formats {
        let tmp = TestDir::new(&format!("rt_{}", format.extension().replace('.', "_")));
        let sample = build_sample_tree(tmp.path());
        let archive_path = tmp.path().join(format!("out.{}", format.extension()));
        let extract_dir = tmp.path().join("extracted");

        let mut comp_progress: Vec<Progress> = Vec::new();
        let outcome = compress_entries(
            std::slice::from_ref(&sample),
            &archive_path,
            &default_compress_opts(format),
            &mut |p| comp_progress.push(p),
        )
        .unwrap_or_else(|e| panic!("compress failed for {format:?}: {e}"));
        assert_eq!(outcome, CopyOutcome::Completed);
        assert!(archive_path.is_file());
        let last_comp = comp_progress.last().expect("progress reported");
        assert_eq!(last_comp.bytes_done, last_comp.bytes_total);

        let root = has_single_root_dir(&archive_path, &default_extract_opts(ConflictPolicy::Skip))
            .unwrap_or_else(|e| panic!("has_single_root_dir failed for {format:?}: {e}"));
        assert_eq!(
            root.as_deref(),
            Some(std::ffi::OsStr::new("sample")),
            "single root mismatch for {format:?}"
        );

        let mut ext_progress: Vec<Progress> = Vec::new();
        let outcome = extract_archive(
            &archive_path,
            &extract_dir,
            &default_extract_opts(ConflictPolicy::Replace),
            &mut |p| ext_progress.push(p),
        )
        .unwrap_or_else(|e| panic!("extract failed for {format:?}: {e}"));
        assert_eq!(outcome, CopyOutcome::Completed);
        assert!(!ext_progress.is_empty());
        assert_sample_tree(&extract_dir);
    }
}

#[test]
fn round_trip_single_file_stream_formats() {
    let formats = [
        ArchiveFormat::Gz,
        ArchiveFormat::Xz,
        ArchiveFormat::Zst,
        ArchiveFormat::Bz2,
    ];
    let payload = b"The quick brown fox jumps over the lazy dog.\n".repeat(64);

    for format in formats {
        let tmp = TestDir::new(&format!("stream_{}", format.extension()));
        let src = tmp.path().join("notes.txt");
        fs::write(&src, &payload).unwrap();
        let archive_path = tmp.path().join(format!("notes.txt.{}", format.extension()));
        let extract_dir = tmp.path().join("out");

        let outcome = compress_entries(
            std::slice::from_ref(&src),
            &archive_path,
            &default_compress_opts(format),
            &mut |_| {},
        )
        .unwrap_or_else(|e| panic!("compress stream failed for {format:?}: {e}"));
        assert_eq!(outcome, CopyOutcome::Completed);

        let entries =
            list_archive_entries(&archive_path, &default_extract_opts(ConflictPolicy::Skip))
                .unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, PathBuf::from("notes.txt"));

        let outcome = extract_archive(
            &archive_path,
            &extract_dir,
            &default_extract_opts(ConflictPolicy::Replace),
            &mut |_| {},
        )
        .unwrap_or_else(|e| panic!("extract stream failed for {format:?}: {e}"));
        assert_eq!(outcome, CopyOutcome::Completed);
        assert_eq!(fs::read(extract_dir.join("notes.txt")).unwrap(), payload);

        // Single-file streams reject directories and multiple sources.
        let dir_src = tmp.path().join("dir");
        fs::create_dir(&dir_src).unwrap();
        assert!(compress_entries(
            &[dir_src],
            &tmp.path().join(format!("dir.{}", format.extension())),
            &default_compress_opts(format),
            &mut |_| {}
        )
        .is_err());
        assert!(compress_entries(
            &[src.clone(), src],
            &tmp.path().join(format!("multi.{}", format.extension())),
            &default_compress_opts(format),
            &mut |_| {}
        )
        .is_err());
    }
}

#[test]
fn rejects_zip_slip_paths() {
    let tmp = TestDir::new("zip_slip");
    let malicious_names = [
        "../escape.txt",
        "sub/../../escape.txt",
        "/etc/evil.txt",
        "C:\\Windows\\evil.txt",
        "foo\\..\\..\\escape.txt",
    ];

    for (idx, bad_name) in malicious_names.iter().enumerate() {
        let zip_path = tmp.path().join(format!("evil_{idx}.zip"));
        {
            let file = File::create(&zip_path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default();
            writer.start_file(*bad_name, opts).unwrap();
            writer.write_all(b"pwned").unwrap();
            writer.finish().unwrap();
        }
        let dest = tmp.path().join(format!("out_{idx}"));
        let err = extract_archive(
            &zip_path,
            &dest,
            &default_extract_opts(ConflictPolicy::Replace),
            &mut |_| {},
        )
        .unwrap_err();
        assert!(
            err.is_unsafe_path(),
            "expected UnsafePath for {bad_name}, got {err:?}"
        );
        assert!(!tmp.path().join("escape.txt").exists());
    }
}

#[test]
fn rejects_tar_slip_symlink_and_hardlink_escapes() {
    let tmp = TestDir::new("tar_slip");

    // 1. Raw tar header with ../escape.txt
    {
        let tar_path = tmp.path().join("traversal.tar");
        let _file = File::create(&tar_path).unwrap();
        let data = b"bad";
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        let name = b"../escape.txt";
        header.as_mut_bytes()[..name.len()].copy_from_slice(name);
        header.set_cksum();
        // Write raw header + padded payload directly so tar::Builder doesn't reject `..`.
        let mut raw = header.as_bytes().to_vec();
        let mut block = [0u8; 512];
        block[..data.len()].copy_from_slice(data);
        raw.extend_from_slice(&block);
        raw.extend_from_slice(&[0u8; 1024]);
        fs::write(&tar_path, raw).unwrap();

        let err = extract_archive(
            &tar_path,
            &tmp.path().join("out_trav"),
            &default_extract_opts(ConflictPolicy::Replace),
            &mut |_| {},
        )
        .unwrap_err();
        assert!(err.is_unsafe_path(), "expected UnsafePath, got {err:?}");
        assert!(!tmp.path().join("escape.txt").exists());
    }

    // 2. Symlink escaping root (relative ../../outside.txt)
    {
        let tar_path = tmp.path().join("sym_rel.tar");
        let file = File::create(&tar_path).unwrap();
        let mut builder = tar::Builder::new(file);
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        header.set_mode(0o777);
        builder
            .append_link(&mut header, "sub/link", "../../outside.txt")
            .unwrap();
        builder.finish().unwrap();

        let err = extract_archive(
            &tar_path,
            &tmp.path().join("out_sym_rel"),
            &default_extract_opts(ConflictPolicy::Replace),
            &mut |_| {},
        )
        .unwrap_err();
        assert!(
            err.is_unsafe_path(),
            "expected UnsafePath for relative symlink escape, got {err:?}"
        );
    }

    // 3. Symlink escaping root (absolute /etc/passwd)
    {
        let tar_path = tmp.path().join("sym_abs.tar");
        let file = File::create(&tar_path).unwrap();
        let mut builder = tar::Builder::new(file);
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        header.set_mode(0o777);
        builder
            .append_link(&mut header, "passwd_link", "/etc/passwd")
            .unwrap();
        builder.finish().unwrap();

        let err = extract_archive(
            &tar_path,
            &tmp.path().join("out_sym_abs"),
            &default_extract_opts(ConflictPolicy::Replace),
            &mut |_| {},
        )
        .unwrap_err();
        assert!(
            err.is_unsafe_path(),
            "expected UnsafePath for absolute symlink escape, got {err:?}"
        );
    }

    // 4. Hardlink escaping root
    {
        let tar_path = tmp.path().join("hardlink_escape.tar");
        let file = File::create(&tar_path).unwrap();
        let mut builder = tar::Builder::new(file);
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Link);
        header.set_size(0);
        header.set_mode(0o644);
        let name = b"evil_hard";
        header.as_mut_bytes()[..name.len()].copy_from_slice(name);
        header.set_link_name("../outside.txt").unwrap();
        header.set_cksum();
        builder.get_mut().write_all(header.as_bytes()).unwrap();
        builder.get_mut().write_all(&[0u8; 1024]).unwrap();
        builder.finish().unwrap();

        let err = extract_archive(
            &tar_path,
            &tmp.path().join("out_hard"),
            &default_extract_opts(ConflictPolicy::Replace),
            &mut |_| {},
        )
        .unwrap_err();
        assert!(
            err.is_unsafe_path(),
            "expected UnsafePath for hardlink escape, got {err:?}"
        );
    }

    // 5. Symlink directory followed by file inside it (symlinks are only materialised on unix)
    #[cfg(unix)]
    {
        let tar_path = tmp.path().join("sym_parent.tar");
        let file = File::create(&tar_path).unwrap();
        let mut builder = tar::Builder::new(file);
        let mut sym = tar::Header::new_gnu();
        sym.set_entry_type(tar::EntryType::Symlink);
        sym.set_size(0);
        sym.set_mode(0o777);
        builder.append_link(&mut sym, "dirlink", "real").unwrap();

        let data = b"sneaky";
        let mut fh = tar::Header::new_gnu();
        fh.set_size(data.len() as u64);
        fh.set_mode(0o644);
        builder
            .append_data(&mut fh, "dirlink/file.txt", &data[..])
            .unwrap();
        builder.finish().unwrap();

        let err = extract_archive(
            &tar_path,
            &tmp.path().join("out_sym_parent"),
            &default_extract_opts(ConflictPolicy::Replace),
            &mut |_| {},
        )
        .unwrap_err();
        assert!(
            err.is_unsafe_path(),
            "expected UnsafePath for symlink parent traversal, got {err:?}"
        );
    }
}

#[test]
fn rejects_7z_path_traversal() {
    let tmp = TestDir::new("7z_slip");
    let sz_path = tmp.path().join("evil.7z");
    {
        let mut writer = sevenz_rust2::ArchiveWriter::create(&sz_path).unwrap();
        let entry = sevenz_rust2::ArchiveEntry::new_file("../escape.txt");
        let data = b"evil";
        writer.push_archive_entry(entry, Some(&data[..])).unwrap();
        writer.finish().unwrap();
    }

    let err = extract_archive(
        &sz_path,
        &tmp.path().join("out"),
        &default_extract_opts(ConflictPolicy::Replace),
        &mut |_| {},
    )
    .unwrap_err();
    assert!(
        err.is_unsafe_path(),
        "expected UnsafePath for 7z traversal, got {err:?}"
    );
    assert!(!tmp.path().join("escape.txt").exists());
}

#[test]
fn compress_skips_self_and_symlinks() {
    let tmp = TestDir::new("self_and_symlink");
    let src_dir = tmp.path().join("folder");
    fs::create_dir_all(&src_dir).unwrap();
    fs::write(src_dir.join("keep.txt"), b"keep me").unwrap();

    let outside = tmp.path().join("outside.txt");
    fs::write(&outside, b"secret outside").unwrap();

    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, src_dir.join("link_out.txt")).unwrap();

    // Place output archive inside the source directory and pre-create it so self-inclusion is tested.
    let out_zip = src_dir.join("self.zip");
    fs::write(&out_zip, b"previous archive bytes").unwrap();

    let outcome = compress_entries(
        std::slice::from_ref(&src_dir),
        &out_zip,
        &default_compress_opts(ArchiveFormat::Zip),
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(outcome, CopyOutcome::Completed);

    let entries =
        list_archive_entries(&out_zip, &default_extract_opts(ConflictPolicy::Skip)).unwrap();
    let names: Vec<_> = entries
        .iter()
        .map(|e| e.path.to_string_lossy().replace('\\', "/"))
        .collect();
    assert!(names.contains(&"folder/keep.txt".to_string()));
    assert!(!names.contains(&"folder/self.zip".to_string()));
    assert!(!names.contains(&"folder/link_out.txt".to_string()));
}

#[cfg(unix)]
#[test]
fn sanitizes_suid_sgid_sticky_and_world_writable_permissions() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TestDir::new("perms");
    let tar_path = tmp.path().join("modes.tar");
    {
        let file = File::create(&tar_path).unwrap();
        let mut builder = tar::Builder::new(file);
        let mut dh = tar::Header::new_gnu();
        dh.set_entry_type(tar::EntryType::Directory);
        dh.set_size(0);
        dh.set_mode(0o4777);
        builder
            .append_data(&mut dh, "suid_dir", std::io::empty())
            .unwrap();

        let data = b"#!/bin/sh\necho hi\n";
        let mut fh = tar::Header::new_gnu();
        fh.set_size(data.len() as u64);
        fh.set_mode(0o6777);
        builder
            .append_data(&mut fh, "suid_dir/tool.sh", &data[..])
            .unwrap();
        builder.finish().unwrap();
    }

    let out = tmp.path().join("out");
    extract_archive(
        &tar_path,
        &out,
        &default_extract_opts(ConflictPolicy::Replace),
        &mut |_| {},
    )
    .unwrap();

    let dir_mode = fs::metadata(out.join("suid_dir"))
        .unwrap()
        .permissions()
        .mode()
        & 0o7777;
    let file_mode = fs::metadata(out.join("suid_dir/tool.sh"))
        .unwrap()
        .permissions()
        .mode()
        & 0o7777;
    assert_eq!(dir_mode & 0o7000, 0, "special bits must be stripped on dir");
    assert_eq!(
        dir_mode & 0o022,
        0,
        "group/other write must be stripped on dir"
    );
    assert_eq!(
        file_mode & 0o7000,
        0,
        "special bits must be stripped on file"
    );
    assert_eq!(
        file_mode & 0o022,
        0,
        "group/other write must be stripped on file"
    );
}

#[test]
fn enforces_decompression_limits() {
    let tmp = TestDir::new("limits");
    let src = tmp.path().join("data");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("a.bin"), vec![b'A'; 4096]).unwrap();
    fs::write(src.join("b.bin"), vec![b'B'; 4096]).unwrap();

    for format in [
        ArchiveFormat::Zip,
        ArchiveFormat::TarGz,
        ArchiveFormat::SevenZ,
    ] {
        let archive = tmp.path().join(format!("big.{}", format.extension()));
        compress_entries(
            std::slice::from_ref(&src),
            &archive,
            &default_compress_opts(format),
            &mut |_| {},
        )
        .unwrap();

        // File size cap
        let opts = default_extract_opts(ConflictPolicy::Replace).with_limits(ArchiveLimits {
            max_file_bytes: 1024,
            ..ArchiveLimits::default()
        });
        let err =
            extract_archive(&archive, &tmp.path().join("out_f"), &opts, &mut |_| {}).unwrap_err();
        assert!(
            err.is_limit_exceeded(),
            "expected file_size limit error for {format:?}, got {err:?}"
        );

        // Total size cap
        let opts = default_extract_opts(ConflictPolicy::Replace).with_limits(ArchiveLimits {
            max_file_bytes: 10_000,
            max_total_bytes: 5000,
            ..ArchiveLimits::default()
        });
        let err =
            extract_archive(&archive, &tmp.path().join("out_t"), &opts, &mut |_| {}).unwrap_err();
        assert!(
            err.is_limit_exceeded(),
            "expected total_size limit error for {format:?}, got {err:?}"
        );

        // Entry count cap
        let opts = default_extract_opts(ConflictPolicy::Replace).with_limits(ArchiveLimits {
            max_entries: 1,
            ..ArchiveLimits::default()
        });
        let err =
            extract_archive(&archive, &tmp.path().join("out_e"), &opts, &mut |_| {}).unwrap_err();
        assert!(
            err.is_limit_exceeded(),
            "expected entries limit error for {format:?}, got {err:?}"
        );
    }
}

#[test]
fn conflict_policies_skip_replace_keep_both() {
    let tmp = TestDir::new("conflicts");
    let src_dir = tmp.path().join("src");
    fs::create_dir_all(&src_dir).unwrap();
    fs::write(src_dir.join("same.txt"), b"new content").unwrap();
    fs::write(src_dir.join("added.txt"), b"added content").unwrap();

    let archive = tmp.path().join("bundle.zip");
    compress_entries(
        &[src_dir.join("same.txt"), src_dir.join("added.txt")],
        &archive,
        &default_compress_opts(ArchiveFormat::Zip),
        &mut |_| {},
    )
    .unwrap();

    // Skip
    let skip_dir = tmp.path().join("skip");
    fs::create_dir_all(&skip_dir).unwrap();
    fs::write(skip_dir.join("same.txt"), b"old content").unwrap();
    extract_archive(
        &archive,
        &skip_dir,
        &default_extract_opts(ConflictPolicy::Skip),
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(fs::read(skip_dir.join("same.txt")).unwrap(), b"old content");
    assert_eq!(
        fs::read(skip_dir.join("added.txt")).unwrap(),
        b"added content"
    );

    // Replace
    let rep_dir = tmp.path().join("replace");
    fs::create_dir_all(&rep_dir).unwrap();
    fs::write(rep_dir.join("same.txt"), b"old content").unwrap();
    extract_archive(
        &archive,
        &rep_dir,
        &default_extract_opts(ConflictPolicy::Replace),
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(fs::read(rep_dir.join("same.txt")).unwrap(), b"new content");
    assert_eq!(
        fs::read(rep_dir.join("added.txt")).unwrap(),
        b"added content"
    );

    // KeepBoth
    let kb_dir = tmp.path().join("keep_both");
    fs::create_dir_all(&kb_dir).unwrap();
    fs::write(kb_dir.join("same.txt"), b"old content").unwrap();
    extract_archive(
        &archive,
        &kb_dir,
        &default_extract_opts(ConflictPolicy::KeepBoth),
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(fs::read(kb_dir.join("same.txt")).unwrap(), b"old content");
    assert_eq!(
        fs::read(kb_dir.join("same (1).txt")).unwrap(),
        b"new content"
    );
    assert_eq!(
        fs::read(kb_dir.join("added.txt")).unwrap(),
        b"added content"
    );
}

#[test]
fn cancellation_cleans_up_staging_and_temp_files() {
    let tmp = TestDir::new("cancel");
    let src = tmp.path().join("big.bin");
    fs::write(&src, vec![0x5Au8; 256 * 1024]).unwrap();

    let archive = tmp.path().join("data.zip");
    compress_entries(
        std::slice::from_ref(&src),
        &archive,
        &default_compress_opts(ArchiveFormat::Zip),
        &mut |_| {},
    )
    .unwrap();

    // Mid-extraction cancellation
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_cb = Arc::clone(&cancel);
    let dest = tmp.path().join("out");
    let opts = ExtractOptions::new(ConflictPolicy::Replace, cancel);
    let outcome = extract_archive(&archive, &dest, &opts, &mut |p| {
        if p.bytes_done > 0 {
            cancel_cb.store(true, Ordering::Relaxed);
        }
    })
    .unwrap();
    assert_eq!(outcome, CopyOutcome::Cancelled);
    assert!(
        !dest.exists(),
        "cancelled extraction should not create destination"
    );
    let leftover: Vec<_> = fs::read_dir(tmp.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .contains("kwati-extract-tmp")
        })
        .collect();
    assert!(leftover.is_empty(), "staging temp dir leaked: {leftover:?}");

    // Mid-compression cancellation
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_cb = Arc::clone(&cancel);
    let cancelled_zip = tmp.path().join("cancelled.zip");
    let comp_opts = CompressOptions::new(ArchiveFormat::Zip, cancel);
    let outcome = compress_entries(&[src], &cancelled_zip, &comp_opts, &mut |p| {
        if p.bytes_done > 0 {
            cancel_cb.store(true, Ordering::Relaxed);
        }
    })
    .unwrap();
    assert_eq!(outcome, CopyOutcome::Cancelled);
    assert!(
        !cancelled_zip.exists(),
        "cancelled compression must not leave output file"
    );
    let leftover: Vec<_> = fs::read_dir(tmp.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .contains("kwati-compress-tmp")
        })
        .collect();
    assert!(
        leftover.is_empty(),
        "compress temp file leaked: {leftover:?}"
    );
}

#[test]
fn encrypted_zip_and_7z_password_handling_and_redaction() {
    let tmp = TestDir::new("encrypted");
    let src = tmp.path().join("secret.txt");
    fs::write(&src, b"top secret payload").unwrap();

    for format in [ArchiveFormat::Zip, ArchiveFormat::SevenZ] {
        let archive = tmp.path().join(format!("secret.{}", format.extension()));
        let comp_opts = default_compress_opts(format).with_password("super-secret-pw");
        assert!(!format!("{comp_opts:?}").contains("super-secret-pw"));

        compress_entries(
            std::slice::from_ref(&src),
            &archive,
            &comp_opts,
            &mut |_| {},
        )
        .unwrap();

        // Missing password -> PasswordRequired
        let err = extract_archive(
            &archive,
            &tmp.path().join(format!("out_none_{}", format.extension())),
            &default_extract_opts(ConflictPolicy::Replace),
            &mut |_| {},
        )
        .unwrap_err();
        assert!(
            matches!(err, ArchiveError::PasswordRequired),
            "expected PasswordRequired for {format:?}, got {err:?}"
        );

        // Wrong password -> InvalidPassword
        let wrong_opts = default_extract_opts(ConflictPolicy::Replace).with_password("wrong-pw");
        assert!(!format!("{wrong_opts:?}").contains("wrong-pw"));
        let err = extract_archive(
            &archive,
            &tmp.path().join(format!("out_wrong_{}", format.extension())),
            &wrong_opts,
            &mut |_| {},
        )
        .unwrap_err();
        assert!(
            matches!(err, ArchiveError::InvalidPassword),
            "expected InvalidPassword for {format:?}, got {err:?}"
        );

        // Valid password -> extracts plaintext
        let ok_opts =
            default_extract_opts(ConflictPolicy::Replace).with_password("super-secret-pw");
        let dest = tmp.path().join(format!("out_ok_{}", format.extension()));
        let outcome = extract_archive(&archive, &dest, &ok_opts, &mut |_| {}).unwrap();
        assert_eq!(outcome, CopyOutcome::Completed);
        assert_eq!(
            fs::read(dest.join("secret.txt")).unwrap(),
            b"top secret payload"
        );
    }

    // Unsupported encryption format rejected explicitly.
    let err = compress_entries(
        &[src],
        &tmp.path().join("nope.tar.gz"),
        &default_compress_opts(ArchiveFormat::TarGz).with_password("pw"),
        &mut |_| {},
    )
    .unwrap_err();
    assert!(matches!(err, ArchiveError::InvalidInput(_)));
}

#[test]
fn rar_cannot_compress_and_missing_tool_error() {
    assert!(!ArchiveFormat::Rar.can_compress());
    let tmp = TestDir::new("rar");
    let src = tmp.path().join("a.txt");
    fs::write(&src, b"hi").unwrap();
    let err = compress_entries(
        &[src],
        &tmp.path().join("out.rar"),
        &default_compress_opts(ArchiveFormat::Rar),
        &mut |_| {},
    )
    .unwrap_err();
    assert!(matches!(
        err,
        ArchiveError::CannotCompressFormat(ArchiveFormat::Rar)
    ));

    // Temporarily clear PATH to verify ToolMissing is returned cleanly when no RAR CLI is found.
    struct PathGuard(Option<std::ffi::OsString>);
    impl Drop for PathGuard {
        fn drop(&mut self) {
            if let Some(val) = self.0.take() {
                std::env::set_var("PATH", val);
            } else {
                std::env::remove_var("PATH");
            }
        }
    }
    let _guard = PathGuard(std::env::var_os("PATH"));
    std::env::set_var("PATH", "");

    let fake_rar = tmp.path().join("test.rar");
    fs::write(&fake_rar, b"Rar!\x1A\x07\x01\x00").unwrap();
    let err = extract_archive(
        &fake_rar,
        &tmp.path().join("rar_out"),
        &default_extract_opts(ConflictPolicy::Replace),
        &mut |_| {},
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            ArchiveError::ToolMissing {
                format: ArchiveFormat::Rar,
                ..
            }
        ),
        "expected ToolMissing for RAR with empty PATH, got {err:?}"
    );
}

#[cfg(unix)]
#[test]
fn rejects_chained_symlink_escapes_and_loops() {
    let tmp = TestDir::new("symlink_chain");

    // 1. Tar chained symlink escape: sub/dir/link1 -> ../.. (valid alone)
    //    followed by sub/link2 -> dir/link1/../../etc/passwd (escapes root).
    {
        let tar_path = tmp.path().join("chain.tar");
        let file = File::create(&tar_path).unwrap();
        let mut builder = tar::Builder::new(file);

        let mut h1 = tar::Header::new_gnu();
        h1.set_entry_type(tar::EntryType::Symlink);
        h1.set_size(0);
        h1.set_mode(0o777);
        builder
            .append_link(&mut h1, "sub/dir/link1", "../..")
            .unwrap();

        let mut h2 = tar::Header::new_gnu();
        h2.set_entry_type(tar::EntryType::Symlink);
        h2.set_size(0);
        h2.set_mode(0o777);
        builder
            .append_link(&mut h2, "sub/link2", "dir/link1/../../etc/passwd")
            .unwrap();
        builder.finish().unwrap();

        let out = tmp.path().join("out_tar_chain");
        let err = extract_archive(
            &tar_path,
            &out,
            &default_extract_opts(ConflictPolicy::Replace),
            &mut |_| {},
        )
        .unwrap_err();
        assert!(
            err.is_unsafe_path(),
            "expected UnsafePath for tar chained symlink, got {err:?}"
        );
        assert!(
            !out.exists(),
            "destination must not be created on rejected tar"
        );
    }

    // 2. Zip chained symlink escape with the same layout.
    {
        let zip_path = tmp.path().join("chain.zip");
        {
            let file = File::create(&zip_path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default();
            writer.add_symlink("sub/dir/link1", "../..", opts).unwrap();
            writer
                .add_symlink("sub/link2", "dir/link1/../../etc/passwd", opts)
                .unwrap();
            writer.finish().unwrap();
        }
        let out = tmp.path().join("out_zip_chain");
        let err = extract_archive(
            &zip_path,
            &out,
            &default_extract_opts(ConflictPolicy::Replace),
            &mut |_| {},
        )
        .unwrap_err();
        assert!(
            err.is_unsafe_path(),
            "expected UnsafePath for zip chained symlink, got {err:?}"
        );
        assert!(
            !out.exists(),
            "destination must not be created on rejected zip"
        );
    }

    // 3. Tar symlink loop: a -> b, b -> a
    {
        let tar_path = tmp.path().join("loop.tar");
        let file = File::create(&tar_path).unwrap();
        let mut builder = tar::Builder::new(file);

        let mut h1 = tar::Header::new_gnu();
        h1.set_entry_type(tar::EntryType::Symlink);
        h1.set_size(0);
        h1.set_mode(0o777);
        builder.append_link(&mut h1, "a", "b").unwrap();

        let mut h2 = tar::Header::new_gnu();
        h2.set_entry_type(tar::EntryType::Symlink);
        h2.set_size(0);
        h2.set_mode(0o777);
        builder.append_link(&mut h2, "b", "a").unwrap();
        builder.finish().unwrap();

        let out = tmp.path().join("out_loop");
        let err = extract_archive(
            &tar_path,
            &out,
            &default_extract_opts(ConflictPolicy::Replace),
            &mut |_| {},
        )
        .unwrap_err();
        assert!(
            err.is_unsafe_path(),
            "expected UnsafePath for symlink loop, got {err:?}"
        );
        assert!(!out.exists());
    }
}

/// Each link alone stays inside, but together they lead to the parent of the staging directory.
#[cfg(unix)]
#[test]
fn an_entry_replaces_an_earlier_link_instead_of_following_it() {
    use std::os::unix::fs::PermissionsExt;

    const INNER_LINK: (&str, &str) = ("a/b/up", "../..");

    fn tar_with(path: &Path, link_target: &str, content: Option<&[u8]>) {
        let mut builder = tar::Builder::new(File::create(path).unwrap());
        for (name, target) in [INNER_LINK, ("out", link_target)] {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_size(0);
            builder.append_link(&mut header, name, target).unwrap();
        }
        let mut header = tar::Header::new_gnu();
        header.set_mode(0o755);
        header.set_size(content.map_or(0, |data| data.len() as u64));
        if content.is_none() {
            header.set_entry_type(tar::EntryType::Directory);
        }
        builder
            .append_data(&mut header, "out", content.unwrap_or_default())
            .unwrap();
        builder.finish().unwrap();
    }

    fn zip_with(path: &Path, link_target: &str, content: Option<&[u8]>) {
        let mut writer = zip::ZipWriter::new(File::create(path).unwrap());
        let options = zip::write::SimpleFileOptions::default().unix_permissions(0o755);
        for (name, target) in [INNER_LINK, ("out", link_target)] {
            writer.add_symlink(name, target, options).unwrap();
        }
        // The same place under another name, because a zip does not hold a name twice.
        match content {
            Some(data) => {
                writer.start_file("./out", options).unwrap();
                writer.write_all(data).unwrap();
            }
            None => writer.add_directory("./out", options).unwrap(),
        }
        writer.finish().unwrap();
    }

    type Build = fn(&Path, &str, Option<&[u8]>);
    for (format, build) in [("tar", tar_with as Build), ("zip", zip_with as Build)] {
        for (link_target, content) in [
            ("a/b/up/../outside.txt", Some(&b"data"[..])),
            ("a/b/up/..", None),
        ] {
            let tmp = TestDir::new("entry_over_link");
            let archive = tmp.path().join(format!("links.{format}"));
            build(&archive, link_target, content);
            fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o700)).unwrap();

            let dest = tmp.path().join("dest");
            let result = extract_archive(
                &archive,
                &dest,
                &default_extract_opts(ConflictPolicy::Replace),
                &mut |_| {},
            );

            assert!(
                !tmp.path().join("outside.txt").exists(),
                "{format}: {result:?}"
            );
            let mode = fs::metadata(tmp.path()).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700, "{format}: {result:?}");
            result.unwrap();
            let out = fs::symlink_metadata(dest.join("out")).unwrap();
            assert_eq!(out.is_dir(), content.is_none(), "{format}");
            assert!(!out.is_symlink(), "{format}");
        }
    }
}

#[test]
fn list_tar_enforces_byte_limit() {
    let tmp = TestDir::new("list_tar_limit");
    let src = tmp.path().join("big.bin");
    fs::write(&src, vec![0x42u8; 8192]).unwrap();
    let tar_path = tmp.path().join("big.tar.gz");
    compress_entries(
        std::slice::from_ref(&src),
        &tar_path,
        &default_compress_opts(ArchiveFormat::TarGz),
        &mut |_| {},
    )
    .unwrap();

    let opts = default_extract_opts(ConflictPolicy::Skip).with_limits(ArchiveLimits {
        max_total_bytes: 1024,
        ..ArchiveLimits::default()
    });
    let err = list_archive_entries(&tar_path, &opts).unwrap_err();
    assert!(
        err.is_limit_exceeded(),
        "expected LimitExceeded from list_tar, got {err:?}"
    );
}

#[test]
fn cancelled_listing_is_an_error_not_a_short_list() {
    let tmp = TestDir::new("list_cancel");
    let src = build_sample_tree(tmp.path());
    let opts = ExtractOptions::new(ConflictPolicy::Skip, Arc::new(AtomicBool::new(true)));
    for format in [
        ArchiveFormat::Zip,
        ArchiveFormat::Tar,
        ArchiveFormat::TarGz,
        ArchiveFormat::TarXz,
        ArchiveFormat::TarZst,
        ArchiveFormat::TarBz2,
    ] {
        let archive = tmp.path().join(format!("a.{}", format.extension()));
        compress_entries(
            std::slice::from_ref(&src),
            &archive,
            &default_compress_opts(format),
            &mut |_| {},
        )
        .unwrap();
        let result = list_archive_entries(&archive, &opts);
        assert!(
            matches!(result, Err(ArchiveError::Cancelled)),
            "{format:?}: {result:?}"
        );
    }
}

#[test]
fn keep_both_preserves_dots_in_directory_names() {
    let tmp = TestDir::new("keep_both_dir");
    let src = tmp.path().join("foo.bar");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("inside.txt"), b"new").unwrap();

    let archive = tmp.path().join("dir.zip");
    compress_entries(
        std::slice::from_ref(&src),
        &archive,
        &default_compress_opts(ArchiveFormat::Zip),
        &mut |_| {},
    )
    .unwrap();

    let dest = tmp.path().join("dest");
    fs::create_dir_all(dest.join("foo.bar")).unwrap();
    fs::write(dest.join("foo.bar/inside.txt"), b"old").unwrap();

    extract_archive(
        &archive,
        &dest,
        &default_extract_opts(ConflictPolicy::KeepBoth),
        &mut |_| {},
    )
    .unwrap();

    assert_eq!(fs::read(dest.join("foo.bar/inside.txt")).unwrap(), b"old");
    assert_eq!(
        fs::read(dest.join("foo.bar (1)/inside.txt")).unwrap(),
        b"new"
    );
}
