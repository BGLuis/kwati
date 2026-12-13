use std::fs::Metadata;
use std::path::Path;

/// What the current user may do with a local file or folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileAccess {
    ReadWrite,
    ReadOnly,
}

/// Asks the system whether the current user can write to `path`, following symlinks as a listing
/// does. `metadata` is what `path` points at. `None` when the user cannot read it, and for
/// Windows folders, where the read-only attribute does not prevent writing.
#[allow(unused_variables)] // Each platform needs only one of the two.
pub fn file_access(path: &Path, metadata: &Metadata) -> Option<FileAccess> {
    #[cfg(unix)]
    {
        // The mode bits alone miss the owner, the groups, access lists and read-only mounts.
        use std::os::unix::ffi::OsStrExt;
        let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
        let allowed = |mode| unsafe { libc::access(path.as_ptr(), mode) } == 0;
        if !allowed(libc::R_OK) {
            None
        } else if allowed(libc::W_OK) {
            Some(FileAccess::ReadWrite)
        } else {
            Some(FileAccess::ReadOnly)
        }
    }
    #[cfg(not(unix))]
    {
        if metadata.is_dir() {
            None
        } else if metadata.permissions().readonly() {
            Some(FileAccess::ReadOnly)
        } else {
            Some(FileAccess::ReadWrite)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, OpenOptions};

    fn access(path: &Path) -> Option<FileAccess> {
        file_access(path, &fs::metadata(path).unwrap())
    }

    /// What opening the file shows; root can write to all of them.
    fn opened_access(path: &Path) -> Option<FileAccess> {
        Some(match OpenOptions::new().write(true).open(path) {
            Ok(_) => FileAccess::ReadWrite,
            Err(_) => FileAccess::ReadOnly,
        })
    }

    fn set_readonly(path: &Path, readonly: bool) {
        let mut permissions = fs::metadata(path).unwrap().permissions();
        permissions.set_readonly(readonly);
        fs::set_permissions(path, permissions).unwrap();
    }

    #[test]
    fn a_read_only_file_is_told_apart_from_a_writable_one() {
        let file = std::env::temp_dir().join(format!("kwati_access_{}", std::process::id()));
        fs::write(&file, "x").unwrap();
        assert_eq!(access(&file), Some(FileAccess::ReadWrite));

        set_readonly(&file, true);
        assert_eq!(access(&file), opened_access(&file));

        set_readonly(&file, false);
        fs::remove_file(&file).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_file_only_its_owner_can_write_is_read_only_for_other_users() {
        let file = Path::new("/etc/passwd");
        assert!(!fs::metadata(file).unwrap().permissions().readonly());
        assert_eq!(access(file), opened_access(file));
    }

    #[cfg(unix)]
    #[test]
    fn a_file_the_user_cannot_read_has_no_access_to_show() {
        use std::os::unix::fs::PermissionsExt;
        let file = std::env::temp_dir().join(format!("kwati_no_access_{}", std::process::id()));
        fs::write(&file, "x").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o200)).unwrap();
        let readable = fs::File::open(&file).is_ok();
        assert_eq!(access(&file).is_some(), readable);
        fs::remove_file(&file).unwrap();
    }
}
