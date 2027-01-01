use kwati_core::{
    copy_entry, move_entry, move_entry_with, ConflictPolicy, CopyOptions, CopyOutcome,
};
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

struct TestDir {
    path: PathBuf,
}

impl TestDir {
    fn new(name: &str) -> Self {
        use std::sync::atomic::AtomicUsize;
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path =
            std::env::temp_dir().join(format!("kwati_test_{}_{}_{}", name, std::process::id(), id));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("failed to create test dir");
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

fn options() -> CopyOptions {
    CopyOptions::new(ConflictPolicy::KeepBoth, Arc::new(AtomicBool::new(false)))
}

fn crosses_devices(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::ErrorKind::CrossesDevices.into())
}

fn tree(root: &Path) -> (PathBuf, PathBuf) {
    let src = root.join("src");
    let dest = root.join("dest");
    fs::create_dir_all(src.join("sub")).unwrap();
    fs::create_dir(&dest).unwrap();
    fs::write(src.join("sub/big.bin"), [7u8; 64]).unwrap();
    fs::write(src.join("small.txt"), b"hi").unwrap();
    (src, dest)
}

#[test]
fn move_same_fs() {
    let t = TestDir::new("move_same_fs");
    let (src, dest) = tree(t.path());

    let outcome = move_entry(&src, &dest, &options(), &mut |_| {}).unwrap();

    assert_eq!(outcome, CopyOutcome::Completed);
    assert!(!src.exists());
    assert_eq!(fs::read(dest.join("src/sub/big.bin")).unwrap(), [7u8; 64]);
    assert_eq!(fs::read(dest.join("src/small.txt")).unwrap(), b"hi");
}

#[test]
fn move_cross_device_fallback() {
    let t = TestDir::new("move_cross_device_fallback");
    let (src, dest) = tree(t.path());
    let mut src_present_at_last_progress = false;

    let outcome = move_entry_with(
        &src,
        &dest,
        &options(),
        &mut |p| {
            if p.bytes_done == p.bytes_total {
                src_present_at_last_progress = src.exists();
            }
        },
        &crosses_devices,
    )
    .unwrap();

    assert_eq!(outcome, CopyOutcome::Completed);
    assert!(src_present_at_last_progress);
    assert!(!src.exists());
    assert_eq!(fs::read(dest.join("src/sub/big.bin")).unwrap(), [7u8; 64]);
    assert_eq!(fs::read(dest.join("src/small.txt")).unwrap(), b"hi");
}

#[test]
fn move_failure_keeps_source() {
    let t = TestDir::new("move_failure_keeps_source");
    let (src, dest) = tree(t.path());

    let mut opts = options();
    opts.chunk_size = 4;
    let cancel = opts.cancel.clone();
    let outcome = move_entry_with(
        &src,
        &dest,
        &opts,
        &mut |p| {
            if p.bytes_done > 0 {
                cancel.store(true, Ordering::Relaxed);
            }
        },
        &crosses_devices,
    )
    .unwrap();
    assert_eq!(outcome, CopyOutcome::Cancelled);
    assert_eq!(fs::read(src.join("sub/big.bin")).unwrap(), [7u8; 64]);
    assert_eq!(fs::read(src.join("small.txt")).unwrap(), b"hi");
    assert_eq!(fs::read_dir(&dest).unwrap().count(), 0);

    let missing_dest = t.path().join("missing");
    let err = move_entry_with(
        &src,
        &missing_dest,
        &options(),
        &mut |_| {},
        &crosses_devices,
    );
    assert!(err.is_err());
    assert_eq!(fs::read(src.join("small.txt")).unwrap(), b"hi");
}

#[test]
fn move_skip_keeps_skipped_source() {
    let t = TestDir::new("move_skip_keeps_skipped_source");
    let (src, dest) = tree(t.path());
    fs::create_dir_all(dest.join("src/sub")).unwrap();
    fs::write(dest.join("src/small.txt"), b"existing").unwrap();
    let opts = CopyOptions::new(ConflictPolicy::Skip, Arc::new(AtomicBool::new(false)));

    let outcome = move_entry_with(&src, &dest, &opts, &mut |_| {}, &crosses_devices).unwrap();

    assert_eq!(outcome, CopyOutcome::Completed);
    assert_eq!(fs::read(src.join("small.txt")).unwrap(), b"hi");
    assert!(!src.join("sub").exists());
    assert_eq!(fs::read(dest.join("src/sub/big.bin")).unwrap(), [7u8; 64]);
    assert_eq!(fs::read(dest.join("src/small.txt")).unwrap(), b"existing");
}

fn replace() -> CopyOptions {
    CopyOptions::new(ConflictPolicy::Replace, Arc::new(AtomicBool::new(false)))
}

#[test]
fn replacing_an_entry_with_itself_keeps_it() {
    let t = TestDir::new("move_onto_itself");
    let (src, _) = tree(t.path());

    let outcome = move_entry(&src.join("small.txt"), &src, &replace(), &mut |_| {}).unwrap();
    assert_eq!(outcome, CopyOutcome::Completed);
    move_entry(&src, t.path(), &replace(), &mut |_| {}).unwrap();

    assert_eq!(fs::read(src.join("small.txt")).unwrap(), b"hi");
    assert_eq!(fs::read(src.join("sub/big.bin")).unwrap(), [7u8; 64]);
}

#[cfg(unix)]
#[test]
fn replacing_an_entry_with_itself_through_a_symlinked_folder_keeps_it() {
    let t = TestDir::new("move_onto_itself_symlink");
    let (src, _) = tree(t.path());
    let alias = t.path().join("alias");
    std::os::unix::fs::symlink(&src, &alias).unwrap();

    move_entry(&src.join("small.txt"), &alias, &replace(), &mut |_| {}).unwrap();

    assert_eq!(fs::read(src.join("small.txt")).unwrap(), b"hi");
}

#[cfg(unix)]
#[test]
fn replacing_another_hard_link_moves_the_entry() {
    let t = TestDir::new("move_hard_link");
    let (src, dest) = tree(t.path());
    fs::hard_link(src.join("small.txt"), dest.join("small.txt")).unwrap();

    move_entry(&src.join("small.txt"), &dest, &replace(), &mut |_| {}).unwrap();

    assert!(!src.join("small.txt").exists());
    assert_eq!(fs::read(dest.join("small.txt")).unwrap(), b"hi");
}

#[test]
fn replacing_the_folder_that_holds_the_source_is_refused() {
    let t = TestDir::new("move_replaces_parent");
    let holder = t.path().join("app");
    fs::create_dir(&holder).unwrap();
    fs::write(holder.join("app"), b"binary").unwrap();
    fs::write(holder.join("other.txt"), b"other").unwrap();

    let result = move_entry(&holder.join("app"), t.path(), &replace(), &mut |_| {});

    assert!(result.is_err());
    assert_eq!(fs::read(holder.join("app")).unwrap(), b"binary");
    assert_eq!(fs::read(holder.join("other.txt")).unwrap(), b"other");
}

/// Moving or copying `a/x/x` into `a` merges it into `a/x`, where its own `x` lands on the source.
#[test]
fn a_merge_that_reaches_its_own_source_is_refused() {
    for inner in ["x", "b/x"] {
        for policy in [ConflictPolicy::Skip, ConflictPolicy::Replace] {
            for transfer in [move_entry, copy_entry] {
                let t = TestDir::new("merge_reaches_source");
                let holder = t.path().join("a");
                let src = holder.join("x").join(inner);
                let files = [
                    (holder.join("x/kept"), "holder"),
                    (src.join("f"), "outer"),
                    (src.join(inner).join("f"), "inner"),
                    (src.join(inner).join("g"), "only"),
                ];
                for (path, content) in &files {
                    fs::create_dir_all(path.parent().unwrap()).unwrap();
                    fs::write(path, content).unwrap();
                }
                let opts = CopyOptions::new(policy, Arc::new(AtomicBool::new(false)));

                let result = transfer(&src, &holder, &opts, &mut |_| {});

                assert!(result.is_err(), "{inner} {policy:?}");
                for (path, content) in &files {
                    assert_eq!(fs::read_to_string(path).unwrap(), *content, "{path:?}");
                }
                assert!(!src.join("g").exists());
                assert!(!holder.join("x/f").exists());
            }
        }
    }
}

#[test]
fn a_folder_without_the_inner_folder_still_merges_into_its_holder() {
    for policy in [ConflictPolicy::Skip, ConflictPolicy::Replace] {
        let t = TestDir::new("merge_into_holder");
        let src = t.path().join("x/b/x");
        fs::create_dir_all(src.join("b")).unwrap();
        fs::write(src.join("b/f"), "f").unwrap();
        let opts = CopyOptions::new(policy, Arc::new(AtomicBool::new(false)));

        move_entry(&src, t.path(), &opts, &mut |_| {}).unwrap();

        assert_eq!(fs::read_to_string(t.path().join("x/b/f")).unwrap(), "f");
        assert!(!src.exists());
    }
}

/// `a/x` is a link, so the transfer never merges into the folder it points to.
#[cfg(unix)]
#[test]
fn a_link_to_the_holder_is_replaced_instead_of_refused() {
    let t = TestDir::new("link_to_holder");
    let (real, dest) = (t.path().join("real"), t.path().join("a"));
    fs::create_dir_all(real.join("x/x")).unwrap();
    fs::create_dir(&dest).unwrap();
    fs::write(real.join("x/x/g"), "only").unwrap();
    std::os::unix::fs::symlink(&real, dest.join("x")).unwrap();

    move_entry(&real.join("x"), &dest, &replace(), &mut |_| {}).unwrap();

    assert!(!dest.join("x").is_symlink());
    assert_eq!(fs::read_to_string(dest.join("x/x/g")).unwrap(), "only");
}

#[test]
fn keeping_both_moves_the_folder_out_of_its_holder() {
    let t = TestDir::new("keep_both_out_of_holder");
    fs::create_dir_all(t.path().join("x/x/x")).unwrap();
    fs::write(t.path().join("x/x/x/g"), "only").unwrap();

    move_entry(&t.path().join("x/x"), t.path(), &options(), &mut |_| {}).unwrap();

    let moved = t.path().join("x (1)/x/g");
    assert_eq!(fs::read_to_string(moved).unwrap(), "only");
    assert!(!t.path().join("x/x").exists());
}

/// Every entry below `root`, with the content of the files.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut entries = BTreeMap::new();
    for entry in fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            entries.extend(snapshot(&path));
            entries.insert(path, None);
        } else {
            let content = fs::read(&path).unwrap();
            entries.insert(path, Some(content));
        }
    }
    entries
}

/// Replacing the folder that holds the source with a file is refused before the other entries
/// replace anything, whatever order the folder is read in.
#[test]
fn a_file_facing_the_folder_that_holds_the_source_is_refused_up_front() {
    for (source, file) in [("a/x/x", "x"), ("a/x/b/x", "b")] {
        for transfer in [move_entry, copy_entry] {
            let t = TestDir::new("file_faces_holder");
            let src = t.path().join(source);
            let target = t.path().join("a/x");
            fs::create_dir_all(&src).unwrap();
            fs::write(src.join(file), "file").unwrap();
            for n in 0..8 {
                fs::create_dir(target.join(format!("d{n}"))).unwrap();
                fs::write(target.join(format!("d{n}/old")), "old").unwrap();
                fs::write(src.join(format!("d{n}")), "new").unwrap();
                fs::write(target.join(format!("k{n}")), "old").unwrap();
                fs::write(src.join(format!("k{n}")), "new").unwrap();
            }
            let before = snapshot(t.path());

            let result = transfer(&src, &t.path().join("a"), &replace(), &mut |_| {});

            assert!(result.is_err(), "{source}");
            assert_eq!(snapshot(t.path()), before, "{source}");
        }
    }
}

#[test]
fn skipping_a_file_that_faces_the_source_still_merges_the_rest() {
    let t = TestDir::new("skip_file_facing_source");
    let src = t.path().join("x/x");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("x"), "file").unwrap();
    fs::write(src.join("f"), "f").unwrap();
    let opts = CopyOptions::new(ConflictPolicy::Skip, Arc::new(AtomicBool::new(false)));

    move_entry(&src, t.path(), &opts, &mut |_| {}).unwrap();

    assert_eq!(fs::read_to_string(src.join("x")).unwrap(), "file");
    assert_eq!(fs::read_to_string(t.path().join("x/f")).unwrap(), "f");
    assert!(!src.join("f").exists());
}
