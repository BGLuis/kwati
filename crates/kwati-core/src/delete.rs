use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Proof that the user was asked and agreed to a permanent delete.
///
/// The field is private, so code outside this crate cannot build one by accident; only the
/// interface layer should call [`Confirmed::user_confirmed`], after showing the prompt.
#[derive(Debug, Clone, Copy)]
pub struct Confirmed(());

impl Confirmed {
    pub fn user_confirmed() -> Self {
        Self(())
    }
}

/// Deletes each path permanently, bypassing the trash.
///
/// A symlink is removed itself and never followed. Directories are removed with their
/// contents. Stops at the first failure; paths after it are left untouched.
///
/// ```
/// use kwati_core::{delete_permanently, Confirmed};
///
/// delete_permanently(&[], Confirmed::user_confirmed()).unwrap();
/// ```
pub fn delete_permanently(paths: &[PathBuf], _confirmed: Confirmed) -> io::Result<()> {
    for path in paths {
        let file_type = fs::symlink_metadata(path)?.file_type();
        if file_type.is_dir() {
            fs::remove_dir_all(path)?;
        } else {
            remove_file_or_link(path, file_type)?;
        }
    }
    Ok(())
}

/// Removes what is not a folder. Of a link, never what it leads to.
pub(crate) fn remove_file_or_link(path: &Path, file_type: fs::FileType) -> io::Result<()> {
    if is_dir_link(file_type) {
        fs::remove_dir(path)
    } else {
        fs::remove_file(path)
    }
}

#[cfg(not(windows))]
fn is_dir_link(_file_type: fs::FileType) -> bool {
    false
}

/// Windows removes a symlink to a folder, and a junction, only as a folder.
#[cfg(windows)]
fn is_dir_link(file_type: fs::FileType) -> bool {
    use std::os::windows::fs::FileTypeExt;

    file_type.is_symlink_dir()
}

#[cfg(not(windows))]
pub(crate) fn remove_dir(path: &Path) -> io::Result<()> {
    fs::remove_dir(path)
}

/// Windows refuses to remove a folder with the read-only attribute, which Explorer sets on those
/// with an icon of their own. Unlike `fs::remove_dir_all`, `fs::remove_dir` does not ignore it.
#[cfg(windows)]
pub(crate) fn remove_dir(path: &Path) -> io::Result<()> {
    use crate::apply_windows_readonly;

    let Err(err) = fs::remove_dir(path) else {
        return Ok(());
    };
    let is_read_only_dir =
        fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir() && meta.permissions().readonly());
    if err.kind() != io::ErrorKind::PermissionDenied
        || !is_read_only_dir
        || apply_windows_readonly(path, false).is_err()
    {
        return Err(err);
    }
    let removed = fs::remove_dir(path);
    if removed.is_err() {
        let _ = apply_windows_readonly(path, true);
    }
    removed
}

/// ```compile_fail,E0061
/// use kwati_core::delete_permanently;
///
/// let _ = delete_permanently(&[]);
/// ```
#[cfg(doctest)]
mod delete_requires_confirmation {}
