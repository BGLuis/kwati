use kwati_core::{
    copy_entry, move_entry, move_entry_with, ConflictPolicy, CopyOptions, CopyOutcome, Progress,
};
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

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

/// Runs `action` once the last byte of the source was copied.
fn when_all_is_copied(mut action: impl FnMut()) -> impl FnMut(Progress) {
    move |progress| {
        if progress.bytes_done == progress.bytes_total {
            action();
        }
    }
}

#[test]
fn what_appears_in_the_source_during_a_move_is_kept() {
    let late = ["late.txt", ".late", "late/deep/file", ".late.d/file"];
    for policy in [
        ConflictPolicy::Skip,
        ConflictPolicy::Replace,
        ConflictPolicy::KeepBoth,
    ] {
        for target_exists in [false, true] {
            let case = format!("{policy:?}, target exists: {target_exists}");
            let t = TestDir::new("move_late_entries");
            let (src, dest) = (t.path().join("src"), t.path().join("dest"));
            let folders = ["a", "b", "c/deep", ".d"];
            for folder in folders {
                fs::create_dir_all(src.join(folder)).unwrap();
                fs::write(src.join(folder).join("f"), folder).unwrap();
            }
            fs::create_dir(&dest).unwrap();
            if target_exists {
                fs::create_dir(dest.join("src")).unwrap();
            }
            let arrived = match policy {
                ConflictPolicy::KeepBoth if target_exists => dest.join("src (1)"),
                _ => dest.join("src"),
            };
            let opts = CopyOptions::new(policy, Arc::new(AtomicBool::new(false)));

            let outcome = move_entry_with(
                &src,
                &dest,
                &opts,
                &mut when_all_is_copied(|| {
                    for folder in folders.iter().chain(&[""]) {
                        for name in late {
                            let path = src.join(folder).join(name);
                            fs::create_dir_all(path.parent().unwrap()).unwrap();
                            fs::write(path, "late").unwrap();
                        }
                        fs::create_dir(src.join(folder).join("empty")).unwrap();
                    }
                }),
                &crosses_devices,
            )
            .unwrap();

            assert_eq!(outcome, CopyOutcome::Completed, "{case}");
            let mut untouched = 0;
            for folder in folders {
                let (from, to) = (src.join(folder), arrived.join(folder));
                assert!(!from.join("f").exists(), "{case}");
                assert_eq!(fs::read_to_string(to.join("f")).unwrap(), folder, "{case}");
                // The folder that was being read may still have shown them to the copy.
                for name in late {
                    let place = [&from, &to].into_iter().find(|dir| dir.join(name).exists());
                    let place = place.unwrap_or_else(|| panic!("{case}: {folder}/{name} is lost"));
                    assert_eq!(fs::read_to_string(place.join(name)).unwrap(), "late");
                    untouched += usize::from(*place == from);
                }
                assert!(from.join("empty").exists() || to.join("empty").exists());
            }
            assert!(untouched >= (folders.len() - 1) * late.len(), "{case}");
            for name in late {
                let kept = src.join(name).exists() || arrived.join(name).exists();
                assert!(kept, "{case}: {name} is lost");
            }
        }
    }
}

#[test]
fn a_target_that_appears_during_a_move_keeps_the_source_that_it_skips() {
    let t = TestDir::new("move_late_target");
    let (src, dest) = tree(t.path());
    let theirs = dest.join("src/sub/big.bin");
    let opts = CopyOptions::new(ConflictPolicy::Skip, Arc::new(AtomicBool::new(false)));

    move_entry_with(
        &src,
        &dest,
        &opts,
        &mut |progress| {
            if progress.bytes_done == 0 {
                fs::create_dir_all(theirs.parent().unwrap()).unwrap();
                fs::write(&theirs, "theirs").unwrap();
            }
        },
        &crosses_devices,
    )
    .unwrap();

    assert_eq!(fs::read_to_string(&theirs).unwrap(), "theirs");
    assert_eq!(fs::read(src.join("sub/big.bin")).unwrap(), [7u8; 64]);
    assert!(!src.join("small.txt").exists());
    assert_eq!(fs::read(dest.join("src/small.txt")).unwrap(), b"hi");
}

#[test]
fn a_file_changed_after_it_was_copied_stays_in_the_source() {
    let minute = Duration::from_secs(60);
    for (edited, later) in [("x", Duration::ZERO), ("edited", minute)] {
        let t = TestDir::new("move_changed_file");
        let (src, dest) = (t.path().join("f"), t.path().join("dest"));
        fs::create_dir(&dest).unwrap();
        fs::write(&src, "before").unwrap();
        let modified = fs::metadata(&src).unwrap().modified().unwrap();

        let outcome = move_entry_with(
            &src,
            &dest,
            &options(),
            &mut when_all_is_copied(|| {
                fs::write(&src, edited).unwrap();
                let file = fs::File::options().write(true).open(&src).unwrap();
                file.set_modified(modified + later).unwrap();
            }),
            &crosses_devices,
        )
        .unwrap();

        assert_eq!(outcome, CopyOutcome::Completed);
        assert_eq!(fs::read_to_string(&src).unwrap(), edited);
        assert_eq!(fs::read_to_string(dest.join("f")).unwrap(), "before");
    }
}

#[cfg(unix)]
#[test]
fn links_are_moved_without_what_they_lead_to() {
    let t = TestDir::new("move_links");
    let (src, dest) = tree(t.path());
    let outside = t.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("keep.txt"), "keep").unwrap();
    let links = [
        ("folder", outside.clone()),
        ("file", outside.join("keep.txt")),
        ("broken", outside.join("missing")),
    ];
    for (name, target) in &links {
        std::os::unix::fs::symlink(target, src.join(name)).unwrap();
    }

    move_entry_with(&src, &dest, &options(), &mut |_| {}, &crosses_devices).unwrap();

    assert!(!src.exists());
    for (name, target) in &links {
        let moved = fs::read_link(dest.join("src").join(name)).unwrap();
        assert_eq!(moved, *target);
    }
    assert_eq!(fs::read(outside.join("keep.txt")).unwrap(), b"keep");
}

/// Explorer sets the attribute on every folder with an icon of its own.
#[cfg(windows)]
#[test]
fn a_read_only_folder_is_moved_to_another_drive() {
    let t = TestDir::new("move_read_only");
    let (src, dest) = tree(t.path());
    kwati_core::apply_windows_readonly(&src.join("sub"), true).unwrap();
    kwati_core::apply_windows_readonly(&src, true).unwrap();

    move_entry_with(&src, &dest, &options(), &mut |_| {}, &crosses_devices).unwrap();

    assert!(!src.exists());
    assert_eq!(fs::read(dest.join("src/sub/big.bin")).unwrap(), [7u8; 64]);
    assert_eq!(fs::read(dest.join("src/small.txt")).unwrap(), b"hi");
}

/// Links to `target`: to a folder, to the file `keep.txt` in it, and a junction.
#[cfg(windows)]
fn windows_links(dir: &Path, target: &Path) -> [PathBuf; 3] {
    let links = ["folder", "file", "junction"].map(|name| dir.join(name));
    std::os::windows::fs::symlink_dir(target, &links[0]).unwrap();
    std::os::windows::fs::symlink_file(target.join("keep.txt"), &links[1]).unwrap();
    let junction = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&links[2])
        .arg(target)
        .status()
        .unwrap();
    assert!(junction.success());
    links
}

/// They are not copied there, so removing them would lose them.
#[cfg(windows)]
#[test]
fn links_stay_behind_when_their_folder_is_moved_to_another_drive() {
    let t = TestDir::new("move_windows_links");
    let (src, dest) = tree(t.path());
    let outside = t.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("keep.txt"), "keep").unwrap();
    let links = windows_links(&src, &outside);
    fs::create_dir(dest.join("src")).unwrap();
    for link in &links {
        let facing = dest.join("src").join(link.file_name().unwrap());
        fs::write(facing, "theirs").unwrap();
    }

    let outcome = move_entry_with(&src, &dest, &replace(), &mut |_| {}, &crosses_devices).unwrap();

    assert_eq!(outcome, CopyOutcome::Completed);
    assert!(!src.join("sub").exists());
    assert!(!src.join("small.txt").exists());
    assert_eq!(fs::read(dest.join("src/sub/big.bin")).unwrap(), [7u8; 64]);
    for link in &links {
        assert!(link.is_symlink(), "{link:?}");
        let facing = dest.join("src").join(link.file_name().unwrap());
        assert_eq!(fs::read_to_string(facing).unwrap(), "theirs");
    }
    assert_eq!(fs::read(outside.join("keep.txt")).unwrap(), b"keep");
}

#[cfg(windows)]
#[test]
fn replacing_a_link_to_a_folder_keeps_what_it_leads_to() {
    let t = TestDir::new("replace_windows_links");
    let (src, dest) = (t.path().join("src"), t.path().join("dest"));
    let outside = t.path().join("outside");
    for dir in [&src, &dest, &outside] {
        fs::create_dir(dir).unwrap();
    }
    fs::write(outside.join("keep.txt"), "keep").unwrap();
    for link in windows_links(&dest, &outside) {
        let from = src.join(link.file_name().unwrap());
        fs::create_dir(&from).unwrap();
        fs::write(from.join("new.txt"), "new").unwrap();

        copy_entry(&from, &dest, &replace(), &mut |_| {}).unwrap();

        assert!(!link.is_symlink(), "{link:?}");
        assert_eq!(fs::read_to_string(link.join("new.txt")).unwrap(), "new");
    }
    assert_eq!(fs::read(outside.join("keep.txt")).unwrap(), b"keep");
    assert!(!outside.join("new.txt").exists());
}

/// Every file below `root`, by content.
fn contents(root: &Path) -> Vec<String> {
    let mut contents = Vec::new();
    for entry in fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        if path.symlink_metadata().unwrap().is_dir() {
            contents.extend(self::contents(&path));
        } else {
            contents.push(fs::read_to_string(&path).unwrap());
        }
    }
    contents.sort();
    contents
}

/// The names `a`, `b` and `c` stand for two that the target takes for one: while the second file
/// is copied, the first one gets the name of the third.
#[test]
fn a_file_that_the_move_itself_wrote_is_not_replaced() {
    for policy in [ConflictPolicy::Replace, ConflictPolicy::Skip] {
        for transfer in [Transfer::Move, Transfer::Copy] {
            let case = format!("{policy:?} {transfer:?}");
            let t = TestDir::new("move_onto_written");
            let (src, dest) = (t.path().join("src"), t.path().join("dest"));
            fs::create_dir(&src).unwrap();
            fs::create_dir(&dest).unwrap();
            for name in ["a", "b", "c"] {
                fs::write(src.join(name), format!("content of {name}")).unwrap();
            }
            let arrived = dest.join("src");
            let opts = CopyOptions::new(policy, Arc::new(AtomicBool::new(false)));
            let mut renamed = false;

            let outcome = transfer.run(&src, &dest, &opts, &mut |_| {
                let names = ["a", "b", "c"];
                let Some(first) = names.iter().find(|name| arrived.join(name).exists()) else {
                    return;
                };
                let is_partial =
                    |name: &&&str| arrived.join(format!(".{name}.kwati-partial")).exists();
                let Some(second) = names.iter().find(is_partial) else {
                    return;
                };
                if !renamed {
                    let third = names.iter().find(|name| ![first, second].contains(name));
                    fs::rename(arrived.join(first), arrived.join(third.unwrap())).unwrap();
                    renamed = true;
                }
            });

            assert_eq!(outcome.unwrap(), CopyOutcome::Completed, "{case}");
            assert!(renamed, "{case}");
            let expected = ["content of a", "content of b", "content of c"];
            assert_eq!(contents(&arrived), expected, "{case}");
            assert_eq!(src.exists(), transfer == Transfer::Copy, "{case}");
        }
    }
}

/// On FAT the times are two seconds apart, and some mounts have none, so an old file may have the
/// length and the time of one that the move has just written.
#[test]
fn an_old_target_with_the_time_of_a_new_file_is_still_replaced_or_skipped() {
    for policy in [ConflictPolicy::Replace, ConflictPolicy::Skip] {
        for transfer in [Transfer::Move, Transfer::Copy] {
            let case = format!("{policy:?} {transfer:?}");
            let t = TestDir::new("same_time");
            let (src, dest) = (t.path().join("src"), t.path().join("dest"));
            let arrived = dest.join("src");
            fs::create_dir(&src).unwrap();
            fs::create_dir_all(&arrived).unwrap();
            let names = ["a", "b", "c", "d", "e", "f"];
            for name in names {
                fs::write(src.join(name), format!("new {name}")).unwrap();
            }
            let in_target = match policy {
                ConflictPolicy::Skip => &names[..3],
                _ => &names,
            };
            for name in in_target {
                fs::write(arrived.join(name), format!("old {name}")).unwrap();
            }
            let opts = CopyOptions::new(policy, Arc::new(AtomicBool::new(false)));
            let read = |name: &str| fs::read_to_string(arrived.join(name)).unwrap_or_default();

            let outcome = transfer.run(&src, &dest, &opts, &mut |_| {
                let is_new = |name: &&&str| read(name).starts_with("new");
                let Some(new) = names.iter().find(is_new) else {
                    return;
                };
                let meta = fs::metadata(arrived.join(new)).unwrap();
                for old in names.iter().filter(|name| read(name).starts_with("old")) {
                    let file = fs::File::options().write(true).open(arrived.join(old));
                    file.unwrap()
                        .set_modified(meta.modified().unwrap())
                        .unwrap();
                }
            });

            assert_eq!(outcome.unwrap(), CopyOutcome::Completed, "{case}");
            assert_eq!(
                fs::read_dir(&arrived).unwrap().count(),
                names.len(),
                "{case}"
            );
            for name in names {
                let skips = policy == ConflictPolicy::Skip && in_target.contains(&name);
                let age = if skips { "old" } else { "new" };
                assert_eq!(read(name), format!("{age} {name}"), "{case}");
                let stays = skips || transfer == Transfer::Copy;
                assert_eq!(src.join(name).exists(), stays, "{case}: {name}");
            }
        }
    }
}

#[test]
fn a_target_that_appears_while_its_file_is_copied_is_not_replaced() {
    for policy in [
        ConflictPolicy::Replace,
        ConflictPolicy::Skip,
        ConflictPolicy::KeepBoth,
    ] {
        for transfer in [Transfer::Move, Transfer::Copy] {
            let case = format!("{policy:?} {transfer:?}");
            let t = TestDir::new("late_target");
            let (src, dest) = (t.path().join("f.txt"), t.path().join("dest"));
            fs::create_dir(&dest).unwrap();
            fs::write(&src, "mine").unwrap();
            let opts = CopyOptions::new(policy, Arc::new(AtomicBool::new(false)));
            let mut take_name =
                when_all_is_copied(|| fs::write(dest.join("f.txt"), "theirs").unwrap());

            let outcome = transfer.run(&src, &dest, &opts, &mut take_name);

            assert_eq!(outcome.unwrap(), CopyOutcome::Completed, "{case}");
            let theirs = fs::read_to_string(dest.join("f.txt")).unwrap();
            assert_eq!(theirs, "theirs", "{case}");
            let skips = policy == ConflictPolicy::Skip;
            let arrived: &[&str] = if skips {
                &["theirs"]
            } else {
                &["mine", "theirs"]
            };
            assert_eq!(contents(&dest), arrived, "{case}");
            assert_eq!(src.exists(), skips || transfer == Transfer::Copy, "{case}");
        }
    }
}

#[test]
fn a_free_name_taken_late_gives_the_next_number() {
    let t = TestDir::new("late_free_name");
    let (src, dest) = (t.path().join("f.txt"), t.path().join("dest"));
    fs::create_dir(&dest).unwrap();
    fs::write(&src, "mine").unwrap();
    fs::write(dest.join("f.txt"), "old").unwrap();
    let mut take_name = when_all_is_copied(|| fs::write(dest.join("f (1).txt"), "theirs").unwrap());

    copy_entry(&src, &dest, &options(), &mut take_name).unwrap();

    assert_eq!(fs::read_to_string(dest.join("f (2).txt")).unwrap(), "mine");
    assert_eq!(contents(&dest), ["mine", "old", "theirs"]);
}

#[test]
fn a_late_target_survives_a_cancelled_copy() {
    let t = TestDir::new("late_target_cancelled");
    let (src, dest) = tree(t.path());
    let opts = replace();
    let cancel = opts.cancel.clone();
    let arrived = dest.join("src");
    let mut theirs = None;

    let outcome = copy_entry(&src, &dest, &opts, &mut |_| {
        for name in ["small.txt", "sub/big.bin"] {
            let path = arrived.join(name);
            let partial = format!(".{}.kwati-partial", path.file_name().unwrap().display());
            if !path.with_file_name(partial).exists() {
                continue;
            }
            if theirs.is_some() {
                cancel.store(true, Ordering::Relaxed);
            } else {
                fs::write(&path, "theirs").unwrap();
                theirs = Some(path);
            }
        }
    });

    assert_eq!(outcome.unwrap(), CopyOutcome::Cancelled);
    assert_eq!(fs::read_to_string(theirs.unwrap()).unwrap(), "theirs");
    assert_eq!(contents(&dest), ["theirs"]);
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Transfer {
    Copy,
    Move,
}

impl Transfer {
    fn run(
        self,
        src: &Path,
        dest: &Path,
        options: &CopyOptions,
        on_progress: &mut dyn FnMut(Progress),
    ) -> io::Result<CopyOutcome> {
        match self {
            Self::Copy => copy_entry(src, dest, options, on_progress),
            Self::Move => move_entry_with(src, dest, options, on_progress, &crosses_devices),
        }
    }
}

#[cfg(target_os = "linux")]
const CASEFOLD_DIR: &str = "KWATI_TEST_CASEFOLD_DIR";

/// Runs itself again in a namespace of its own, with a file system that ignores case. Skips itself
/// where the system does not allow that.
#[cfg(target_os = "linux")]
#[test]
fn names_that_differ_only_in_case_are_all_kept() {
    if let Some(root) = std::env::var_os(CASEFOLD_DIR) {
        return keep_names_that_differ_in_case(Path::new(&root));
    }
    let t = TestDir::new("casefold");
    let in_namespace = |script: &str| {
        std::process::Command::new("unshare")
            .args(["--user", "--map-root-user", "--mount", "sh", "-c"])
            .arg(format!(
                "mount -t tmpfs -o casefold tmpfs \"$0\" && mkdir \"$0/fold\" \
                 && chattr +F \"$0/fold\" && {script}"
            ))
            .arg(t.path())
            .arg(std::env::current_exe().unwrap())
            .env(CASEFOLD_DIR, t.path().join("fold"))
            .output()
    };
    if !in_namespace("true").is_ok_and(|output| output.status.success()) {
        eprintln!("skipped: no file system that ignores case can be mounted here");
        return;
    }
    let script = "exec \"$1\" --exact names_that_differ_only_in_case_are_all_kept";
    let output = in_namespace(script).unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
}

#[cfg(target_os = "linux")]
fn keep_names_that_differ_in_case(dest: &Path) {
    fs::write(dest.join("probe"), "").unwrap();
    assert!(dest.join("PROBE").exists());
    let sources: [&[&str]; 6] = [
        &["A", "a"],
        // One letter in its two Unicode forms.
        &["\u{e9}", "e\u{301}"],
        &["\u{e9}/f", "e\u{301}/f"],
        &["D/f", "d/F", "D/only", "d/sub/f"],
        &["D/f", "d"],
        &["D/x/f", "d/X"],
    ];
    let targets: [&[&str]; 4] = [&[], &["a"], &["D/f", "D/x/f"], &["A", "d/f"]];
    for (files, in_target) in sources
        .iter()
        .flat_map(|files| targets.iter().map(move |target| (files, target)))
    {
        for policy in [
            ConflictPolicy::Replace,
            ConflictPolicy::Skip,
            ConflictPolicy::KeepBoth,
        ] {
            for transfer in [Transfer::Move, Transfer::Copy] {
                let case = format!("{files:?} onto {in_target:?}, {policy:?} {transfer:?}");
                let t = TestDir::new("casefold_source");
                let src = t.path().join("src");
                let arrived = dest.join("src");
                fs::create_dir(&src).unwrap();
                fs::create_dir(&arrived).unwrap();
                let long_ago = std::time::UNIX_EPOCH + Duration::from_secs(1_000_000);
                for path in *in_target {
                    let path = arrived.join(path);
                    fs::create_dir_all(path.parent().unwrap()).unwrap();
                    fs::write(&path, "old").unwrap();
                    let file = fs::File::options().write(true).open(&path).unwrap();
                    file.set_modified(long_ago).unwrap();
                }
                let mut expected = Vec::new();
                for path in *files {
                    let content = format!("new {path}");
                    let path = src.join(path);
                    fs::create_dir_all(path.parent().unwrap()).unwrap();
                    fs::write(path, &content).unwrap();
                    expected.push(content);
                }
                let opts = CopyOptions::new(policy, Arc::new(AtomicBool::new(false)));

                let outcome = transfer.run(&src, dest, &opts, &mut |_| {});

                assert_eq!(outcome.unwrap(), CopyOutcome::Completed, "{case}");
                // KeepBoth puts all in `src (1)`.
                let mut kept = contents(dest);
                if src.exists() {
                    kept.extend(contents(&src));
                }
                for content in &expected {
                    assert!(kept.contains(content), "{case}: {content} is lost");
                }
                if in_target.is_empty() || policy != ConflictPolicy::Skip {
                    let arrived = contents(dest);
                    for content in &expected {
                        assert!(
                            arrived.contains(content),
                            "{case}: {content} did not arrive"
                        );
                    }
                }
                if policy == ConflictPolicy::KeepBoth || policy == ConflictPolicy::Skip {
                    let old = contents(dest).iter().filter(|c| *c == "old").count();
                    assert_eq!(old, in_target.len(), "{case}");
                }
                for entry in fs::read_dir(dest).unwrap() {
                    let path = entry.unwrap().path();
                    if path.is_dir() {
                        fs::remove_dir_all(path).unwrap();
                    }
                }
            }
        }
    }
}
