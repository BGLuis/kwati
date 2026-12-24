use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use kwati_core::{
    apply_unix_permissions, compress_entries, compute_dir_stats, compute_file_hashes,
    format_size_with_bytes, inspect_content_details, inspect_mount_properties,
    inspect_path_properties, inspect_unmounted_drive_properties, match_expected_hash,
    ArchiveFormat, CompressOptions, UnmountedDrive,
};
use lzma_rust2::{XzOptions, XzWriter};

static COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "kwati_core_props_{label}_{}_{}",
            std::process::id(),
            id
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
#[cfg(unix)]
fn script_is_reported_as_executable_only_with_the_permission() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new("exec_badge");
    let script = dir.path().join("run.sh");
    fs::write(&script, "#!/bin/sh\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(!inspect_path_properties(&script).unwrap().is_executable);

    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(inspect_path_properties(&script).unwrap().is_executable);
}

#[test]
fn inspects_file_folder_and_symlink_properties() {
    let dir = TempDir::new("basic");
    let file = dir.path().join("notes.txt");
    fs::write(&file, "linha um\nlinha dois\n").unwrap();

    let props = inspect_path_properties(&file).unwrap();
    assert_eq!(props.name, "notes.txt");
    assert!(props.is_file);
    assert!(!props.is_dir);
    assert!(!props.is_symlink);
    assert_eq!(props.size_bytes, 20);
    assert_eq!(props.parent.as_deref(), Some(dir.path()));
    assert!(props.modified.is_some());
    assert!(props.mount.is_some());

    #[cfg(unix)]
    {
        assert!(props.unix_permissions.is_some());
        assert!(props.inode.is_some());

        let link = dir.path().join("notes-link.txt");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        let link_props = inspect_path_properties(&link).unwrap();
        assert!(link_props.is_symlink);
        assert!(!link_props.symlink_broken);
        assert_eq!(link_props.symlink_target.as_deref(), Some(file.as_path()));

        let broken = dir.path().join("broken-link");
        std::os::unix::fs::symlink(dir.path().join("missing.txt"), &broken).unwrap();
        let broken_props = inspect_path_properties(&broken).unwrap();
        assert!(broken_props.is_symlink);
        assert!(broken_props.symlink_broken);
    }
}

#[test]
fn compute_dir_stats_counts_recursively_without_following_symlinks_and_dedups_hardlinks() {
    let dir = TempDir::new("dir_stats");
    let sub = dir.path().join("sub");
    fs::create_dir_all(&sub).unwrap();
    let f1 = dir.path().join("a.bin");
    let f2 = sub.join("b.bin");
    fs::write(&f1, vec![1u8; 1000]).unwrap();
    fs::write(&f2, vec![2u8; 500]).unwrap();

    #[cfg(unix)]
    {
        // Hard link to f1 should not double-count bytes.
        fs::hard_link(&f1, sub.join("a-hard.bin")).unwrap();
        // Symlink loop back to root must not cause infinite recursion.
        std::os::unix::fs::symlink(dir.path(), sub.join("loop")).unwrap();
    }

    let cancel = AtomicBool::new(false);
    let stats = compute_dir_stats(&[dir.path().to_path_buf()], &cancel, |_| {});
    assert!(stats.completed);
    assert!(!stats.cancelled);
    assert_eq!(stats.dir_count, 1);
    #[cfg(unix)]
    {
        assert_eq!(stats.file_count, 3);
        assert_eq!(stats.symlink_count, 1);
        // Logical bytes = 1000 (f1, deduped) + 500 (f2) + symlink target length.
        assert!(stats.total_bytes >= 1500 && stats.total_bytes < 2000);
    }
    #[cfg(not(unix))]
    {
        assert_eq!(stats.file_count, 2);
        assert_eq!(stats.total_bytes, 1500);
    }
}

#[test]
fn compute_dir_stats_respects_cancellation() {
    let dir = TempDir::new("cancel");
    fs::write(dir.path().join("x.txt"), "hello").unwrap();
    let cancel = AtomicBool::new(true);
    let stats = compute_dir_stats(&[dir.path().to_path_buf()], &cancel, |_| {});
    assert!(stats.cancelled);
    assert!(!stats.completed);
}

#[test]
fn computes_rfc_hashes_in_single_pass_and_supports_cancel() {
    let dir = TempDir::new("hashes");
    let file = dir.path().join("abc.txt");
    fs::write(&file, b"abc").unwrap();

    let cancel = AtomicBool::new(false);
    let hashes = compute_file_hashes(&file, &cancel, |_| {})
        .unwrap()
        .unwrap();
    assert_eq!(hashes.bytes_hashed, 3);
    assert_eq!(hashes.crc32, "352441c2");
    assert_eq!(hashes.md5, "900150983cd24fb0d6963f7d28e17f72");
    assert_eq!(hashes.sha1, "a9993e364706816aba3e25717850c26c9cd0d89d");
    assert_eq!(
        hashes.sha256,
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        hashes.sha512,
        "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
    );
    assert_eq!(
        match_expected_hash(&hashes, &hashes.sha256.to_uppercase()),
        Some("SHA-256")
    );
    assert_eq!(match_expected_hash(&hashes, "352441c2"), Some("CRC32"));

    let cancelled = AtomicBool::new(true);
    assert!(compute_file_hashes(&file, &cancelled, |_| {})
        .unwrap()
        .is_none());
}

#[test]
fn inspects_rich_content_details_for_text_svg_png_and_desktop() {
    let dir = TempDir::new("details");
    let no_cancel = Arc::new(AtomicBool::new(false));

    // Text file
    let txt = dir.path().join("sample.rs");
    fs::write(&txt, "fn main() {\r\n    println!(\"olá\");\r\n}\r\n").unwrap();
    let txt_secs = inspect_content_details(&txt, &no_cancel);
    let txt_sec = txt_secs.iter().find(|s| s.title == "Texto").unwrap();
    assert!(txt_sec
        .rows
        .iter()
        .any(|r| r.label == "Codificação" && r.value == "UTF-8"));
    assert!(txt_sec
        .rows
        .iter()
        .any(|r| r.label == "Quebra de linha" && r.value == "CRLF (Windows)"));
    assert!(txt_sec
        .rows
        .iter()
        .any(|r| r.label == "Linhas" && r.value == "3"));

    // SVG file
    let svg = dir.path().join("icon.svg");
    fs::write(
        &svg,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="64" height="32"><rect width="64" height="32"/></svg>"#,
    )
    .unwrap();
    let svg_secs = inspect_content_details(&svg, &no_cancel);
    let svg_sec = svg_secs
        .iter()
        .find(|s| s.title == "Imagem vetorial SVG")
        .unwrap();
    assert!(svg_sec
        .rows
        .iter()
        .any(|r| r.label == "Dimensões" && r.value == "64 × 32 px"));

    // PNG file
    let png = dir.path().join("pixel.png");
    let img = image::RgbaImage::new(16, 9);
    img.save(&png).unwrap();
    let png_secs = inspect_content_details(&png, &no_cancel);
    let img_sec = png_secs.iter().find(|s| s.title == "Imagem").unwrap();
    assert!(img_sec
        .rows
        .iter()
        .any(|r| r.label == "Formato" && r.value == "PNG"));
    assert!(img_sec
        .rows
        .iter()
        .any(|r| r.label == "Dimensões" && r.value == "16 × 9 px"));
    assert!(img_sec
        .rows
        .iter()
        .any(|r| r.label == "Proporção" && r.value == "16:9"));

    // .desktop file
    let desktop = dir.path().join("demo.desktop");
    fs::write(
        &desktop,
        "[Desktop Entry]\nName=Demo App\nExec=demo %u\nTerminal=false\n",
    )
    .unwrap();
    let desk_secs = inspect_content_details(&desktop, &no_cancel);
    let desk_sec = desk_secs
        .iter()
        .find(|s| s.title == "Atalho .desktop")
        .unwrap();
    assert!(desk_sec
        .rows
        .iter()
        .any(|r| r.label == "Nome do aplicativo" && r.value == "Demo App"));
}

/// Writes a `.tar.xz` holding one entry of `entry_mib` MiB. The entry is a single compressed
/// block repeated as concatenated xz streams, so that building it stays much cheaper than
/// listing it.
fn write_single_entry_tar_xz(path: &Path, entry_mib: usize) {
    fn xz_stream(data: &[u8]) -> Vec<u8> {
        let mut writer = XzWriter::new(Vec::new(), XzOptions::with_preset(0)).unwrap();
        writer.write_all(data).unwrap();
        writer.finish().unwrap()
    }

    let mut header = tar::Header::new_gnu();
    header.set_path("big.txt").unwrap();
    header.set_size((entry_mib * 1024 * 1024) as u64);
    header.set_mode(0o644);
    header.set_cksum();

    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let block: Vec<u8> = (0..1024 * 1024)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            b"kwat"[(seed >> 60) as usize & 3]
        })
        .collect();
    let block = xz_stream(&block);

    let mut file = File::create(path).unwrap();
    file.write_all(&xz_stream(header.as_bytes())).unwrap();
    for _ in 0..entry_mib {
        file.write_all(&block).unwrap();
    }
    file.write_all(&xz_stream(&[0u8; 1024])).unwrap();
}

#[test]
fn details_stop_when_cancelled() {
    let dir = TempDir::new("details_cancel");
    let archive = dir.path().join("big.tar.xz");
    write_single_entry_tar_xz(&archive, 200);

    // A busy machine only makes an inspection end later, so one that ends in time is enough.
    let mut delays = Vec::new();
    for _ in 0..5 {
        let cancel = Arc::new(AtomicBool::new(false));
        let (worker_archive, worker_cancel) = (archive.clone(), Arc::clone(&cancel));
        let worker = thread::spawn(move || {
            let sections = inspect_content_details(&worker_archive, &worker_cancel);
            (sections, Instant::now())
        });
        thread::sleep(Duration::from_millis(200));
        assert!(
            !worker.is_finished(),
            "the listing ended before it could be cancelled"
        );
        let cancelled_at = Instant::now();
        cancel.store(true, Ordering::Relaxed);

        let (sections, ended_at) = worker.join().unwrap();
        assert!(
            sections.is_empty(),
            "a cancelled inspection must not report partial counts: {sections:?}"
        );
        let delay = ended_at.duration_since(cancelled_at);
        if delay < Duration::from_millis(100) {
            return;
        }
        delays.push(delay);
    }
    panic!("the inspection went on after each cancellation: {delays:?}");
}

#[test]
fn cancelled_details_of_a_text_file_are_empty() {
    let dir = TempDir::new("details_cancel_text");
    let file = dir.path().join("notes.txt");
    fs::write(&file, "linha um\nlinha dois\n").unwrap();

    let cancel = Arc::new(AtomicBool::new(false));
    assert!(!inspect_content_details(&file, &cancel).is_empty());
    cancel.store(true, Ordering::Relaxed);
    let sections = inspect_content_details(&file, &cancel);
    assert!(sections.is_empty(), "{sections:?}");
}

#[test]
fn details_of_a_small_tar_are_complete() {
    let dir = TempDir::new("details_tar");
    let root = dir.path().join("docs");
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::write(root.join("a.txt"), vec![b'a'; 1000]).unwrap();
    fs::write(root.join("sub/b.txt"), vec![b'b'; 500]).unwrap();
    let archive = dir.path().join("docs.tar.xz");
    compress_entries(
        std::slice::from_ref(&root),
        &archive,
        &CompressOptions::new(ArchiveFormat::TarXz, Arc::new(AtomicBool::new(false))),
        &mut |_| {},
    )
    .unwrap();

    let sections = inspect_content_details(&archive, &Arc::new(AtomicBool::new(false)));
    let section = sections
        .iter()
        .find(|s| s.title == "Arquivo compactado")
        .unwrap();
    let value = |label: &str| {
        let row = section.rows.iter().find(|r| r.label == label).unwrap();
        row.value.clone()
    };
    assert_eq!(value("Conteúdo"), "2 arquivos, 2 pastas");
    assert_eq!(value("Tamanho descomprimido"), format_size_with_bytes(1500));
}

#[test]
fn inspects_mount_and_unmounted_drive_properties() {
    let dir = TempDir::new("mount");
    let mount = inspect_mount_properties(dir.path()).unwrap();
    assert!(!mount.filesystem_type.is_empty());
    assert!(mount.total_bytes > 0);

    let unmounted = UnmountedDrive {
        id: "/org/freedesktop/UDisks2/block_devices/sdb1".into(),
        drive_id: None,
        name: "BACKUP".into(),
        device: "/dev/nonexistent-kwati-test".into(),
        file_system: "exfat".into(),
        total_space: 64 * 1024 * 1024 * 1024,
    };
    let drive_props = inspect_unmounted_drive_properties(&unmounted);
    assert!(!drive_props.is_mounted);
    assert_eq!(drive_props.name, "BACKUP");
    assert_eq!(drive_props.unmounted_filesystem.as_deref(), Some("exfat"));
    assert_eq!(
        drive_props.unmounted_total_bytes,
        Some(64 * 1024 * 1024 * 1024)
    );
}

#[cfg(unix)]
#[test]
fn applies_unix_permissions_single_and_recursive() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new("chmod");
    let file = dir.path().join("script.sh");
    fs::write(&file, "#!/bin/sh\n").unwrap();

    let cancel = AtomicBool::new(false);
    let updated = apply_unix_permissions(&file, 0o754, false, &cancel).unwrap();
    assert_eq!(updated, 1);
    assert_eq!(
        fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o754
    );

    let sub = dir.path().join("folder");
    fs::create_dir_all(&sub).unwrap();
    let nested = sub.join("nested.txt");
    fs::write(&nested, "ok").unwrap();
    let count = apply_unix_permissions(&sub, 0o750, true, &cancel).unwrap();
    assert_eq!(count, 2);
    assert_eq!(
        fs::metadata(&sub).unwrap().permissions().mode() & 0o777,
        0o750
    );
    assert_eq!(
        fs::metadata(&nested).unwrap().permissions().mode() & 0o777,
        0o750
    );
}

#[cfg(unix)]
#[test]
fn recursive_permissions_reach_unreadable_files_but_not_symlink_targets() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let dir = TempDir::new("chmod_links");
    let mode_of = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    let outside = dir.path().join("outside");
    fs::write(&outside, "x").unwrap();
    fs::set_permissions(&outside, fs::Permissions::from_mode(0o600)).unwrap();

    let tree = dir.path().join("tree");
    let deep = tree.join("a/b");
    fs::create_dir_all(&deep).unwrap();
    fs::create_dir_all(tree.join("c")).unwrap();
    let locked = deep.join("locked");
    fs::write(&locked, "x").unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    symlink(&outside, tree.join("link")).unwrap();

    let updated = apply_unix_permissions(&tree, 0o755, true, &AtomicBool::new(false)).unwrap();
    assert_eq!(updated, 5, "tree, a, a/b, a/b/locked and c");
    assert_eq!(mode_of(&locked), 0o755);
    assert_eq!(mode_of(&outside), 0o600);
}
