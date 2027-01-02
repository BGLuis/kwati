use kwati_core::{
    is_trash_browsing_supported, is_undo_refused, list_trash, match_trashed, purge_trash_items,
    trash, Confirmed, ConflictPolicy, CopyOptions, CopyOutcome, TrashItem, UndoAction, UndoStack,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Deletion dates in the trash have a resolution of one second.
const NEXT_DELETION_DATE: Duration = Duration::from_millis(1_100);

fn normalize_test_dir(raw: PathBuf) -> PathBuf {
    let canon = raw.canonicalize().unwrap_or(raw);
    #[cfg(windows)]
    {
        let s = canon.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    canon
}

struct TestDir {
    path: PathBuf,
}

impl TestDir {
    fn new(name: &str) -> Self {
        let raw = std::env::temp_dir().join(format!("kwati_undo_{}_{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&raw);
        std::fs::create_dir_all(&raw).expect("failed to create test dir");
        // trash::delete canonicalizes parent directories (and strips \\?\ on Windows), so match
        // the exact form stored in the system trash.
        let path = normalize_test_dir(raw);
        Self { path }
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        if is_trash_browsing_supported() {
            if let Ok(items) = list_trash() {
                let leftovers: Vec<TrashItem> = items
                    .into_iter()
                    .filter(|item| item.original_path().starts_with(&self.path))
                    .collect();
                if !leftovers.is_empty() {
                    let _ = purge_trash_items(&leftovers, Confirmed::user_confirmed());
                }
            }
        }
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn default_copy_options() -> CopyOptions {
    CopyOptions::new(ConflictPolicy::Skip, Arc::new(AtomicBool::new(false)))
}

#[test]
fn undo_rename() {
    let dir = TestDir::new("undo_rename");
    let original = dir.path.join("before.txt");
    std::fs::write(&original, b"rename payload").unwrap();

    let mut stack = UndoStack::new();
    assert_eq!(stack.undo_label(), None);

    let renamed = stack
        .rename_and_record(&original, Path::new("after.txt"))
        .unwrap();

    assert!(!original.exists());
    assert!(renamed.exists());
    assert_eq!(stack.len(), 1);
    assert_eq!(stack.undo_label(), Some("Undo rename"));

    let action = stack.undo().unwrap();
    assert!(matches!(action, UndoAction::Rename { .. }));
    assert!(!renamed.exists());
    assert_eq!(std::fs::read(&original).unwrap(), b"rename payload");
    assert!(stack.is_empty());
    assert_eq!(stack.undo_label(), None);
}

#[test]
fn undo_move() {
    let dir = TestDir::new("undo_move");
    let src_dir = dir.path.join("src");
    let dest_dir = dir.path.join("dest");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&dest_dir).unwrap();

    let first = src_dir.join("alpha.txt");
    let second = src_dir.join("beta.txt");
    std::fs::write(&first, b"alpha").unwrap();
    std::fs::write(&second, b"beta").unwrap();

    let mut stack = UndoStack::new();
    let outcome = stack
        .move_and_record(
            &[first.clone(), second.clone()],
            &dest_dir,
            &default_copy_options(),
            &mut |_| {},
        )
        .unwrap();
    assert_eq!(outcome, CopyOutcome::Completed);
    assert_eq!(stack.undo_label(), Some("Undo move"));

    assert!(!first.exists());
    assert!(!second.exists());
    assert!(dest_dir.join("alpha.txt").exists());
    assert!(dest_dir.join("beta.txt").exists());

    let action = stack.undo().unwrap();
    assert!(matches!(action, UndoAction::Move { .. }));
    assert!(!dest_dir.join("alpha.txt").exists());
    assert!(!dest_dir.join("beta.txt").exists());
    assert_eq!(std::fs::read(&first).unwrap(), b"alpha");
    assert_eq!(std::fs::read(&second).unwrap(), b"beta");
}

/// Two spellings of one folder give the two items the same place to go back to, which shows once the
/// first is there.
#[cfg(unix)]
#[test]
fn undoing_a_move_never_writes_over_what_came_to_the_original_path_meanwhile() {
    let dir = TestDir::new("undo_move_taken");
    let (src, alias) = (dir.path.join("src"), dir.path.join("alias"));
    std::fs::create_dir(&src).unwrap();
    std::os::unix::fs::symlink(&src, &alias).unwrap();
    let moved = [("one", src.join("f")), ("two", alias.join("f"))].map(|(name, original)| {
        let current = dir.path.join(name);
        std::fs::write(&current, name).unwrap();
        let snapshot = kwati_core::PathSnapshot::capture(&current).unwrap();
        (original, current, snapshot)
    });
    let mut stack = UndoStack::new();
    stack.record_move(moved.into());

    let err = stack.undo().unwrap_err().to_string();

    assert!(err.contains("now exists"), "{err}");
    assert_eq!(std::fs::read(src.join("f")).unwrap(), b"one");
    assert_eq!(std::fs::read(dir.path.join("two")).unwrap(), b"two");
}

/// `/dev/shm` is a file system of its own, so the move copies.
#[cfg(target_os = "linux")]
#[test]
fn undoing_a_move_across_drives_never_writes_over_what_stayed_behind() {
    let dir = TestDir::new("undo_partial_move");
    let other = PathBuf::from(format!(
        "/dev/shm/kwati_undo_partial_{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&other).unwrap();
    let dest = TestDir { path: other };
    let src = dir.path.join("docs");
    for folder in ["a", "b"] {
        std::fs::create_dir_all(src.join(folder)).unwrap();
        std::fs::write(src.join(folder).join("f"), folder).unwrap();
    }
    let late = ["a/late", "b/late"];
    let mut stack = UndoStack::new();

    stack
        .move_and_record(
            std::slice::from_ref(&src),
            &dest.path,
            &default_copy_options(),
            &mut |progress| {
                if progress.bytes_done == progress.bytes_total {
                    for path in late {
                        std::fs::write(src.join(path), "late").unwrap();
                    }
                }
            },
        )
        .unwrap();

    let moved = dest.path.join("docs");
    let is_left = |path: &&str| src.join(path).exists();
    assert!(late.iter().any(is_left));
    assert!(late.iter().all(|p| is_left(p) || moved.join(p).exists()));
    assert!(is_undo_refused(&stack.undo().unwrap_err()));
    assert_eq!(stack.len(), 1);
    for folder in ["a", "b"] {
        let content = std::fs::read_to_string(moved.join(folder).join("f")).unwrap();
        assert_eq!(content, folder);
    }

    std::fs::rename(&src, dir.path.join("left")).unwrap();
    stack.undo().unwrap();

    assert!(!moved.exists());
    for folder in ["a", "b"] {
        let content = std::fs::read_to_string(src.join(folder).join("f")).unwrap();
        assert_eq!(content, folder);
    }
}

#[test]
fn undo_copy() {
    let dir = TestDir::new("undo_copy");
    let src_dir = dir.path.join("src");
    let dest_dir = dir.path.join("dest");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&dest_dir).unwrap();

    let src1 = src_dir.join("doc1.txt");
    let src2 = src_dir.join("doc2.txt");
    std::fs::write(&src1, b"first source").unwrap();
    std::fs::write(&src2, b"second source").unwrap();

    let mut stack = UndoStack::new();
    let outcome = stack
        .copy_and_record(
            &[src1.clone(), src2.clone()],
            &dest_dir,
            &default_copy_options(),
            &mut |_| {},
        )
        .unwrap();
    assert_eq!(outcome, CopyOutcome::Completed);
    assert_eq!(stack.undo_label(), Some("Undo copy"));

    let copy1 = dest_dir.join("doc1.txt");
    let copy2 = dest_dir.join("doc2.txt");
    assert!(copy1.exists());
    assert!(copy2.exists());

    let action = stack.undo().unwrap();
    assert!(matches!(action, UndoAction::Copy { .. }));
    assert!(!copy1.exists(), "copied doc1 should be trashed");
    assert!(!copy2.exists(), "copied doc2 should be trashed");
    assert_eq!(std::fs::read(&src1).unwrap(), b"first source");
    assert_eq!(std::fs::read(&src2).unwrap(), b"second source");
}

#[test]
fn undo_trash() {
    let dir = TestDir::new("undo_trash");
    let doomed = dir.path.join("trashed.txt");
    std::fs::write(&doomed, b"recycle bin contents").unwrap();

    let mut stack = UndoStack::new();
    stack
        .trash_and_record(std::slice::from_ref(&doomed))
        .unwrap();
    assert!(!doomed.exists());
    assert_eq!(stack.len(), 1);
    assert_eq!(stack.undo_label(), Some("Undo trash"));

    if is_trash_browsing_supported() {
        let action = stack.undo().unwrap();
        assert!(matches!(action, UndoAction::Trash { .. }));
        assert_eq!(std::fs::read(&doomed).unwrap(), b"recycle bin contents");
        assert!(stack.is_empty());
    } else {
        let err = stack.undo().unwrap_err();
        assert!(is_undo_refused(&err), "got: {err}");
        assert_eq!(err.kind(), std::io::ErrorKind::Unsupported);
        assert!(!doomed.exists());
    }
}

fn trash_item(id: &str, original: &Path, time_deleted: i64) -> TrashItem {
    TrashItem {
        id: id.into(),
        name: original.file_name().unwrap().into(),
        original_parent: original.parent().unwrap().into(),
        time_deleted,
    }
}

fn matched_ids(paths: &[PathBuf], items: &[TrashItem]) -> Vec<Option<String>> {
    match_trashed(paths, items)
        .into_iter()
        .map(|target| Some(target.trash_id?.into_string().unwrap()))
        .collect()
}

#[test]
fn undo_picks_the_newest_item_of_a_path() {
    let path = PathBuf::from("/kwati-nowhere/notes.txt");
    let other = PathBuf::from("/kwati-nowhere/other.txt");
    let items = [
        trash_item("older", &path, 10),
        trash_item("newest", &path, 30),
        trash_item("other", &other, 40),
        trash_item("middle", &path, 20),
    ];
    assert_eq!(
        matched_ids(&[path.clone(), path], &items),
        [Some("newest".into()), Some("middle".into())]
    );

    if !is_trash_browsing_supported() {
        return;
    }
    let dir = TestDir::new("undo_newest");
    let doomed = dir.path.join("notes.txt");
    std::fs::write(&doomed, b"older").unwrap();
    trash(&doomed).unwrap();
    std::thread::sleep(NEXT_DELETION_DATE);
    std::fs::write(&doomed, b"just trashed").unwrap();
    let mut stack = UndoStack::new();
    stack
        .trash_and_record(std::slice::from_ref(&doomed))
        .unwrap();

    stack.undo().unwrap();
    assert_eq!(std::fs::read(&doomed).unwrap(), b"just trashed");
}

#[test]
#[cfg(unix)]
fn trash_items_match_a_path_through_a_symlink() {
    let dir = TestDir::new("undo_symlink");
    let real = dir.path.join("real");
    let link = dir.path.join("link");
    std::fs::create_dir(&real).unwrap();
    std::os::unix::fs::symlink(&real, &link).unwrap();

    let through_link = link.join("a.txt");
    let items = [
        trash_item("as given", &through_link, 10),
        trash_item("resolved", &real.join("a.txt"), 20),
        trash_item("resolved b", &real.join("b.txt"), 20),
    ];
    assert_eq!(
        matched_ids(
            &[
                through_link.clone(),
                link.join("b.txt"),
                through_link,
                link.join("c.txt")
            ],
            &items
        ),
        [
            Some("resolved".into()),
            Some("resolved b".into()),
            Some("as given".into()),
            None
        ]
    );
}

#[test]
fn undo_refuses_when_the_trashed_item_is_gone() {
    if !is_trash_browsing_supported() {
        return;
    }
    let dir = TestDir::new("undo_item_gone");
    // A name no other test trashes, so that the ID is free again once this item is purged.
    let doomed = dir.path.join(format!("gone_{}.txt", std::process::id()));
    std::fs::write(&doomed, b"trashed here").unwrap();
    let mut stack = UndoStack::new();
    stack
        .trash_and_record(std::slice::from_ref(&doomed))
        .unwrap();

    let recorded: Vec<TrashItem> = list_trash()
        .unwrap()
        .into_iter()
        .filter(|item| item.original_path() == doomed)
        .collect();
    assert_eq!(recorded.len(), 1);
    purge_trash_items(&recorded, Confirmed::user_confirmed()).unwrap();
    std::thread::sleep(NEXT_DELETION_DATE);
    // On Linux this one gets the ID that the purged item had.
    std::fs::write(&doomed, b"trashed by another program").unwrap();
    trash(&doomed).unwrap();

    let err = stack.undo().unwrap_err();
    assert!(is_undo_refused(&err), "got: {err}");
    assert!(!doomed.exists(), "another file was restored");
    assert_eq!(stack.len(), 1);
}

#[test]
fn undo_refuses_when_the_deletion_was_not_found_in_the_trash() {
    if !is_trash_browsing_supported() {
        return;
    }
    let dir = TestDir::new("undo_not_found");
    let doomed = dir.path.join("notes.txt");
    let mut stack = UndoStack::new();
    stack.record_trash(std::slice::from_ref(&doomed));

    std::fs::write(&doomed, b"trashed by another program").unwrap();
    trash(&doomed).unwrap();

    let err = stack.undo().unwrap_err();
    assert!(is_undo_refused(&err), "got: {err}");
    assert!(!doomed.exists(), "another file was restored");
}

#[test]
#[cfg(unix)]
fn undo_tells_apart_items_trashed_in_the_same_second() {
    if !is_trash_browsing_supported() {
        return;
    }
    let dir = TestDir::new("undo_same_second");
    let doomed = dir.path.join("notes.txt");
    let mut stack = UndoStack::new();
    for content in ["first", "second", "third"] {
        std::fs::write(&doomed, content).unwrap();
        stack
            .trash_and_record(std::slice::from_ref(&doomed))
            .unwrap();
        // Longer than the resolution of file times, far shorter than that of deletion dates.
        std::thread::sleep(Duration::from_millis(50));
    }

    for content in ["third", "second", "first"] {
        stack.undo().unwrap();
        assert_eq!(std::fs::read_to_string(&doomed).unwrap(), content);
        std::fs::remove_file(&doomed).unwrap();
    }
}

/// Time this thread has spent running, without what a busy machine gives to other programs.
#[cfg(unix)]
fn thread_time() -> Duration {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `time` is valid for the write.
    let result = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time) };
    assert_eq!(result, 0);
    Duration::new(time.tv_sec as u64, time.tv_nsec as u32)
}

/// The time threads run is only known in steps of about 16 ms there, so this is the clock.
#[cfg(windows)]
fn thread_time() -> Duration {
    static START: std::sync::LazyLock<Instant> = std::sync::LazyLock::new(Instant::now);
    START.elapsed()
}

#[test]
fn trash_ids_scale_with_the_number_of_items() {
    let trashed = |count: usize| -> (Vec<PathBuf>, Vec<TrashItem>) {
        (0..count)
            .map(|i| {
                let path = PathBuf::from(format!("/kwati-nowhere/file_{i:05}.txt"));
                let item = trash_item(&format!("id {i}"), &path, 10);
                (path, item)
            })
            .unzip()
    };
    let time = |trashes: &[(Vec<PathBuf>, Vec<TrashItem>)]| {
        let start = thread_time();
        let targets: Vec<_> = trashes
            .iter()
            .flat_map(|(paths, items)| match_trashed(paths, items))
            .collect();
        let elapsed = thread_time() - start;
        assert!(targets.iter().all(|target| target.trash_id.is_some()));
        elapsed
    };

    // Both look up as many items, so `together` takes about as long as `apart`. They are many so
    // that even a cheap search for each item shows.
    let apart: Vec<_> = (0..20).map(|_| trashed(1_000)).collect();
    let together = [trashed(20_000)];
    let (mut apart_time, mut together_time) = (Duration::MAX, Duration::MAX);
    let started = Instant::now();
    for _ in 0..12 {
        apart_time = apart_time.min(time(&apart));
        together_time = together_time.min(time(&together));
        // A search of the whole trash for each item takes minutes per try.
        if started.elapsed() > Duration::from_secs(20) {
            break;
        }
    }
    assert!(
        together_time <= apart_time * 5 / 2,
        "20,000 items take {together_time:?} together but {apart_time:?} in 20 parts"
    );
}

#[test]
fn undo_create_dir() {
    let dir = TestDir::new("undo_create_dir");
    let created = dir.path.join("new-folder");

    let mut stack = UndoStack::new();
    stack.create_dir_and_record(&created).unwrap();
    assert!(created.is_dir());
    assert_eq!(stack.undo_label(), Some("Undo new folder"));

    let child = created.join("inside.txt");
    std::fs::write(&child, b"keep folder").unwrap();

    let err = stack.undo().unwrap_err();
    assert!(is_undo_refused(&err), "got: {err}");
    assert!(created.is_dir(), "non-empty folder must remain on disk");
    assert_eq!(std::fs::read(&child).unwrap(), b"keep folder");
    assert_eq!(stack.len(), 1);

    std::fs::remove_file(&child).unwrap();
    stack.undo().unwrap();
    assert!(!created.exists(), "empty folder should now be removed");
    assert!(stack.is_empty());
}

#[test]
fn undo_refuses_stale() {
    let dir = TestDir::new("undo_refuses_stale");

    // Modified content (same byte length to prove snapshot detects in-place edits).
    let orig_a = dir.path.join("a-old.txt");
    std::fs::write(&orig_a, b"aaaa").unwrap();
    let mut stack_mod = UndoStack::new();
    let renamed_a = stack_mod
        .rename_and_record(&orig_a, Path::new("a-new.txt"))
        .unwrap();
    std::fs::write(&renamed_a, b"bbbb").unwrap();

    let err_mod = stack_mod.undo().unwrap_err();
    assert!(is_undo_refused(&err_mod), "got: {err_mod}");
    assert!(!orig_a.exists());
    assert_eq!(std::fs::read(&renamed_a).unwrap(), b"bbbb");
    assert_eq!(stack_mod.len(), 1);

    // Moved away since the rename.
    let orig_b = dir.path.join("b-old.txt");
    std::fs::write(&orig_b, b"moving").unwrap();
    let mut stack_moved = UndoStack::new();
    let renamed_b = stack_moved
        .rename_and_record(&orig_b, Path::new("b-new.txt"))
        .unwrap();
    let elsewhere = dir.path.join("b-elsewhere.txt");
    std::fs::rename(&renamed_b, &elsewhere).unwrap();

    let err_moved = stack_moved.undo().unwrap_err();
    assert!(is_undo_refused(&err_moved), "got: {err_moved}");
    assert!(!orig_b.exists());
    assert!(!renamed_b.exists());
    assert_eq!(std::fs::read(&elsewhere).unwrap(), b"moving");
    assert_eq!(stack_moved.len(), 1);

    // Collision on trash restore refuses safely without overwriting.
    if is_trash_browsing_supported() {
        let trashed_path = dir.path.join("collision.txt");
        std::fs::write(&trashed_path, b"trashed").unwrap();
        let mut stack_trash = UndoStack::new();
        stack_trash
            .trash_and_record(std::slice::from_ref(&trashed_path))
            .unwrap();
        std::fs::write(&trashed_path, b"replacement").unwrap();

        let err_trash = stack_trash.undo().unwrap_err();
        assert!(is_undo_refused(&err_trash), "got: {err_trash}");
        assert_eq!(std::fs::read(&trashed_path).unwrap(), b"replacement");
        assert_eq!(stack_trash.len(), 1);
    }
}

#[test]
fn undo_skips_permanent() {
    let dir = TestDir::new("undo_skips_permanent");
    let folder = dir.path.join("folder");
    let doomed = dir.path.join("permanent.txt");
    std::fs::write(&doomed, b"bye").unwrap();

    let mut stack = UndoStack::new();
    stack.create_dir_and_record(&folder).unwrap();
    assert_eq!(stack.len(), 1);

    stack
        .delete_permanently_and_record(std::slice::from_ref(&doomed), Confirmed::user_confirmed())
        .unwrap();
    stack.record_permanent_delete();

    assert!(!doomed.exists());
    assert_eq!(stack.len(), 1);
    assert_eq!(
        stack.peek(),
        Some(&UndoAction::CreateDir {
            path: folder.clone()
        })
    );

    stack.undo().unwrap();
    assert!(!folder.exists());
    assert!(stack.is_empty());
}

#[test]
fn create_file_and_undo_only_removes_empty_regular_file() {
    let dir = TestDir::new("undo_create_file");
    let created = dir.path.join("notes.txt");
    let existing = dir.path.join("existing.txt");
    std::fs::write(&existing, b"keep").unwrap();

    let mut stack = UndoStack::new();
    let err = stack.create_file_and_record(&existing).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read(&existing).unwrap(), b"keep");
    assert!(stack.is_empty());

    stack.create_file_and_record(&created).unwrap();
    assert_eq!(std::fs::read(&created).unwrap(), b"");
    assert_eq!(stack.undo_label(), Some("Undo new file"));
    assert_eq!(
        stack.peek(),
        Some(&UndoAction::CreateFile {
            path: created.clone()
        })
    );

    // Refuse undo once the user has written content to the file.
    std::fs::write(&created, b"edited").unwrap();
    assert!(stack.undo().is_err());
    assert_eq!(std::fs::read(&created).unwrap(), b"edited");
    assert_eq!(stack.len(), 1);

    // Succeed once empty again.
    std::fs::write(&created, b"").unwrap();
    assert!(matches!(
        stack.undo().unwrap(),
        UndoAction::CreateFile { .. }
    ));
    assert!(!created.exists());
    assert!(stack.is_empty());
}

#[test]
fn undo_leaves_what_took_the_name_during_a_copy() {
    for (policy, arrived) in [
        (ConflictPolicy::Replace, Some("f (1).txt")),
        (ConflictPolicy::Skip, None),
    ] {
        let dir = TestDir::new("undo_late_name");
        let (src, dest) = (dir.path.join("f.txt"), dir.path.join("dest"));
        std::fs::write(&src, "mine").unwrap();
        std::fs::create_dir(&dest).unwrap();
        let theirs = dest.join("f.txt");
        let mut stack = UndoStack::new();

        stack
            .copy_and_record(
                std::slice::from_ref(&src),
                &dest,
                &CopyOptions::new(policy, Arc::new(AtomicBool::new(false))),
                &mut |progress| {
                    if progress.bytes_done > 0 {
                        std::fs::write(&theirs, "theirs").unwrap();
                    }
                },
            )
            .unwrap();

        let recorded = stack.peek().map(|action| match action {
            UndoAction::Copy { entries } => entries[0].destination_path.clone(),
            action => panic!("{action:?}"),
        });
        assert_eq!(recorded, arrived.map(|name| dest.join(name)), "{policy:?}");
    }
}

/// `/dev/shm` is a file system of its own, so the way back copies under the name that the file has
/// there.
#[cfg(target_os = "linux")]
#[test]
fn undoing_a_move_across_drives_leaves_others_under_the_new_name() {
    let dir = TestDir::new("undo_new_name");
    let other = format!("/dev/shm/kwati_undo_new_name_{}", std::process::id());
    let dest = TestDir { path: other.into() };
    std::fs::create_dir_all(&dest.path).unwrap();
    std::fs::write(dest.path.join("f"), "there before").unwrap();
    let (src, theirs) = (dir.path.join("f"), dir.path.join("f (1)"));
    std::fs::write(&src, "mine").unwrap();
    let mut stack = UndoStack::new();
    let options = CopyOptions::new(ConflictPolicy::KeepBoth, Arc::default());
    stack
        .move_and_record(
            std::slice::from_ref(&src),
            &dest.path,
            &options,
            &mut |_| {},
        )
        .unwrap();
    assert!(dest.path.join("f (1)").exists());
    std::fs::write(&theirs, "theirs").unwrap();

    stack.undo().unwrap();

    assert_eq!(std::fs::read_to_string(&src).unwrap(), "mine");
    assert_eq!(std::fs::read_to_string(&theirs).unwrap(), "theirs");
    assert_eq!(std::fs::read_dir(&dest.path).unwrap().count(), 1);
}
