use crate::copy::{
    copy_entry_with, CopyOptions, CopyOutcome, Disk, OnEntry, Progress, Syncs, Transferred,
};
use crate::delete::remove_dir;
use crate::same_dir::is_local_already_in;
use crate::{rename_noreplace, EntryVersion};
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Moves `src` into `dest_dir` under its own name.
///
/// Tries a plain rename first. If the target already exists, or the rename fails with
/// [`io::ErrorKind::CrossesDevices`], falls back to [`crate::copy_entry`] (so `options` and
/// `on_progress` behave as there) and removes `src` only after the copy completed and the system
/// wrote it to the disk, which comes after the last progress and cannot be cancelled. A failed or
/// cancelled copy leaves `src` intact. Only what was copied is removed: entries skipped under
/// `Skip`, those that appeared in `src` during the move, and files that changed since they were
/// copied stay there, and so do the folders that hold them. The outcome is `Completed` all the
/// same. Symlinks stay as well on the platforms where they are not copied. An entry that is already
/// in `dest_dir` is left alone.
pub fn move_entry(
    src: &Path,
    dest_dir: &Path,
    options: &CopyOptions,
    on_progress: &mut dyn FnMut(Progress),
) -> io::Result<CopyOutcome> {
    move_entry_tracked(src, dest_dir, options, on_progress).map(|moved| moved.outcome)
}

/// [`move_entry`] for a caller that needs to know where the entry went.
pub fn move_entry_tracked(
    src: &Path,
    dest_dir: &Path,
    options: &CopyOptions,
    on_progress: &mut dyn FnMut(Progress),
) -> io::Result<Transferred> {
    let rename = &rename_noreplace;
    move_entry_on(src, dest_dir, options, on_progress, rename, &Disk::REAL)
}

/// [`move_entry`] with the rename operation supplied, so callers can simulate a failure.
#[doc(hidden)]
pub fn move_entry_with(
    src: &Path,
    dest_dir: &Path,
    options: &CopyOptions,
    on_progress: &mut dyn FnMut(Progress),
    rename: &dyn Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<CopyOutcome> {
    move_entry_on(src, dest_dir, options, on_progress, rename, &Disk::REAL)
        .map(|moved| moved.outcome)
}

fn move_entry_on(
    src: &Path,
    dest_dir: &Path,
    options: &CopyOptions,
    on_progress: &mut dyn FnMut(Progress),
    rename: &dyn Fn(&Path, &Path) -> io::Result<()>,
    disk: &Disk,
) -> io::Result<Transferred> {
    let syncs = &mut Syncs::new(*disk, false);
    let (moved, copied) = copy_to_move(src, dest_dir, options, on_progress, rename, syncs)?;
    if let Some(copied) = copied {
        copied.remove_source()?;
    }
    Ok(moved)
}

/// All of a move but the removal of the source, which is left to do when this returns what was
/// copied. `syncs` has to finish before.
pub(crate) fn copy_to_move(
    src: &Path,
    dest_dir: &Path,
    options: &CopyOptions,
    on_progress: &mut dyn FnMut(Progress),
    rename: &dyn Fn(&Path, &Path) -> io::Result<()>,
    syncs: &mut Syncs,
) -> io::Result<(Transferred, Option<Copied>)> {
    let completed = |created| Transferred {
        outcome: CopyOutcome::Completed,
        created,
    };
    let name = src
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "source has no file name"))?;
    // Replacing the target with `src` and then removing `src` would delete the only copy.
    if is_local_already_in(src, dest_dir) {
        return Ok((completed(None), None));
    }
    let target = dest_dir.join(name);
    if fs::symlink_metadata(&target).is_err() {
        match rename(src, &target) {
            Ok(()) => return Ok((completed(Some(target)), None)),
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::CrossesDevices | io::ErrorKind::AlreadyExists
                ) => {}
            Err(err) => return Err(err),
        }
    }
    let mut versions = HashMap::new();
    let mut on_entry = |path: &Path, meta: &fs::Metadata| {
        versions.insert(path.to_path_buf(), EntryVersion::of(meta));
    };
    let moving: (OnEntry, _) = (&mut on_entry, syncs);
    let moved = copy_entry_with(src, dest_dir, options, on_progress, Some(moving))?;
    let copied = (moved.outcome == CopyOutcome::Completed).then(|| Copied {
        src: src.to_path_buf(),
        versions,
    });
    Ok((moved, copied))
}

/// The source of a move whose copy is complete.
pub(crate) struct Copied {
    src: PathBuf,
    versions: HashMap<PathBuf, EntryVersion>,
}

impl Copied {
    pub(crate) fn remove_source(&self) -> io::Result<()> {
        remove_copied(&self.src, &self.versions).map(drop)
    }
}

/// Removes what is in `copied` and did not change since, then the folders left empty, bottom-up.
/// Returns whether `path` was removed.
fn remove_copied(path: &Path, copied: &HashMap<PathBuf, EntryVersion>) -> io::Result<bool> {
    let Some(version) = copied.get(path) else {
        return Ok(false);
    };
    let meta = fs::symlink_metadata(path)?;
    let now = EntryVersion::of(&meta);
    // A folder gets another time as it is emptied.
    let is_same = if meta.is_dir() {
        now.meta == version.meta
    } else {
        now == *version
    };
    if !is_same {
        return Ok(false);
    }
    if !meta.is_dir() {
        fs::remove_file(path)?;
        return Ok(true);
    }
    let mut emptied = true;
    for child in fs::read_dir(path)? {
        emptied &= remove_copied(&child?.path(), copied)?;
    }
    if !emptied {
        return Ok(false);
    }
    match remove_dir(path) {
        Ok(()) => Ok(true),
        // Something appeared in it after it was read.
        Err(_) if fs::read_dir(path).is_ok_and(|mut left| left.next().is_some()) => Ok(false),
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::copy::ConflictPolicy;

    fn full(_: &fs::File) -> io::Result<()> {
        Err(io::ErrorKind::StorageFull.into())
    }

    /// Moves a folder, and a file alone, to a disk that fails as `disk` does.
    fn move_to_failing_disk(name: &str, disk: &Disk) {
        let root = std::env::temp_dir().join(format!("kwati_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (src, dest) = (root.join("src"), root.join("dest"));
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::create_dir(&dest).unwrap();
        let files = [src.join("a.txt"), src.join("sub/b.txt")];
        for file in &files {
            fs::write(file, "content").unwrap();
        }
        let options = CopyOptions::new(ConflictPolicy::Replace, Default::default());

        let results = [&src, &files[0]].map(|moved| {
            move_entry_on(
                moved,
                &dest,
                &options,
                &mut |_| {},
                &|_, _| Err(io::ErrorKind::CrossesDevices.into()),
                disk,
            )
        });

        let arrived = fs::read_dir(&dest).unwrap().count();
        let kept = files.map(|file| fs::read(file).is_ok());
        fs::remove_dir_all(&root).unwrap();
        for result in results {
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::StorageFull);
        }
        assert_eq!(kept, [true, true]);
        assert_eq!(arrived, 0);
    }

    #[test]
    fn a_disk_found_full_when_a_file_is_closed_keeps_the_source() {
        let mut disk = Disk::REAL;
        disk.close = |_| Err(io::ErrorKind::StorageFull.into());
        move_to_failing_disk("close_full", &disk);
    }

    /// The name of a file alone is written with its folder.
    #[cfg(unix)]
    #[test]
    fn a_folder_that_cannot_be_written_keeps_the_source_of_a_file() {
        let mut disk = Disk::REAL;
        disk.sync = |file| match file.metadata()?.is_dir() {
            true => full(file),
            false => Ok(()),
        };
        disk.sync_file_system = full;
        move_to_failing_disk("folder_full", &disk);
    }

    /// A folder to merge into may be on a file system of its own, so each has to be looked at. One
    /// that cannot be opened for that has its files synced one by one.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_folder_that_is_merged_into_is_synced_too() {
        use std::os::unix::fs::PermissionsExt;

        let root = std::env::temp_dir().join(format!("kwati_merged_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (src, dest) = (root.join("src"), root.join("dest"));
        let merged = dest.join("src");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&merged).unwrap();
        fs::write(src.join("a.txt"), "content").unwrap();
        fs::set_permissions(&merged, fs::Permissions::from_mode(0o300)).unwrap();
        let is_root = fs::read_dir(&merged).is_ok();
        let mut disk = Disk::REAL;
        disk.sync = full;
        let options = CopyOptions::new(ConflictPolicy::Replace, Default::default());

        let result = move_entry_on(
            &src,
            &dest,
            &options,
            &mut |_| {},
            &|_, _| Err(io::ErrorKind::CrossesDevices.into()),
            &disk,
        );

        let kept = src.join("a.txt").exists();
        fs::set_permissions(&merged, fs::Permissions::from_mode(0o700)).unwrap();
        fs::remove_dir_all(&root).unwrap();
        if is_root {
            eprintln!("skipped: root can open every folder");
            return;
        }
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::StorageFull);
        assert!(kept);
    }

    #[test]
    fn a_disk_found_full_when_the_copy_is_synced_keeps_the_source() {
        let mut disk = Disk::REAL;
        disk.sync = full;
        disk.sync_file_system = full;
        move_to_failing_disk("sync_full", &disk);
    }

    /// As `rsync -a` or `cp -a` do with a link that they update.
    #[cfg(unix)]
    #[test]
    fn a_link_changed_after_it_was_copied_stays_even_with_its_old_time() {
        use std::os::unix::fs::symlink;
        let root = std::env::temp_dir().join(format!("kwati_moved_link_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (src, dest) = (root.join("src"), root.join("dest"));
        fs::create_dir_all(&src).unwrap();
        fs::create_dir(&dest).unwrap();
        let link = src.join("link");
        let set_link = |target: &str| {
            let _ = fs::remove_file(&link);
            symlink(target, &link).unwrap();
            let touch = ["-h", "-t", "202401010000"];
            let status = std::process::Command::new("touch")
                .args(touch)
                .arg(&link)
                .status();
            assert!(status.unwrap().success());
        };
        set_link("old");
        let syncs = &mut Syncs::new(Disk::REAL, false);
        let crosses = |_: &Path, _: &Path| Err(io::ErrorKind::CrossesDevices.into());
        let options = CopyOptions::new(ConflictPolicy::Replace, Default::default());

        let (_, copied) =
            copy_to_move(&src, &dest, &options, &mut |_| {}, &crosses, syncs).unwrap();
        set_link("another");
        copied.unwrap().remove_source().unwrap();

        let left = fs::read_link(&link);
        let arrived = fs::read_link(dest.join("src/link"));
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(left.unwrap(), Path::new("another"));
        assert_eq!(arrived.unwrap(), Path::new("old"));
    }
}
