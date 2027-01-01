use crate::copy::{copy_entry_with, CopyOptions, CopyOutcome, Progress};
use crate::delete::remove_dir;
use crate::rename_noreplace;
use crate::same_dir::is_local_already_in;
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Moves `src` into `dest_dir` under its own name.
///
/// Tries a plain rename first. If the target already exists, or the rename fails with
/// [`io::ErrorKind::CrossesDevices`], falls back to [`crate::copy_entry`] (so `options` and
/// `on_progress` behave as there) and removes `src` only after the copy completed. A failed or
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
    move_entry_with(src, dest_dir, options, on_progress, &rename_noreplace)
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
    let name = src
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "source has no file name"))?;
    // Replacing the target with `src` and then removing `src` would delete the only copy.
    if is_local_already_in(src, dest_dir) {
        return Ok(CopyOutcome::Completed);
    }
    let target = dest_dir.join(name);
    if fs::symlink_metadata(&target).is_err() {
        match rename(src, &target) {
            Ok(()) => return Ok(CopyOutcome::Completed),
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::CrossesDevices | io::ErrorKind::AlreadyExists
                ) => {}
            Err(err) => return Err(err),
        }
    }
    let mut copied = HashMap::new();
    let outcome = copy_entry_with(src, dest_dir, options, on_progress, &mut |path, meta| {
        copied.insert(path.to_path_buf(), Version::of(meta));
    })?;
    if outcome == CopyOutcome::Completed {
        remove_copied(src, &copied)?;
    }
    Ok(outcome)
}

/// Tells whether an entry is still the one that was copied.
#[derive(PartialEq)]
struct Version {
    file_type: fs::FileType,
    /// Length and modification time. `None` for a folder, which changes as it is emptied.
    content: Option<(u64, Option<SystemTime>)>,
}

impl Version {
    fn of(meta: &fs::Metadata) -> Self {
        Self {
            file_type: meta.file_type(),
            content: (!meta.is_dir()).then(|| (meta.len(), meta.modified().ok())),
        }
    }
}

/// Removes what is in `copied` and did not change since, then the folders left empty, bottom-up.
/// Returns whether `path` was removed.
fn remove_copied(path: &Path, copied: &HashMap<PathBuf, Version>) -> io::Result<bool> {
    let Some(version) = copied.get(path) else {
        return Ok(false);
    };
    let meta = fs::symlink_metadata(path)?;
    if Version::of(&meta) != *version {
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
