use crate::delete::Confirmed;
use crate::volume::{volume_kind, VolumeKind};
use std::collections::HashSet;
use std::ffi::OsString;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The trash was not used because the path is not known to be on a local disk.
///
/// Carried inside an [`io::Error`] of kind [`io::ErrorKind::Unsupported`]; detect it with
/// [`is_trash_unavailable`]. The caller can then offer [`crate::delete_permanently`].
#[derive(Debug)]
pub struct TrashUnavailable {
    pub path: PathBuf,
}

impl fmt::Display for TrashUnavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "cannot trash {}: no trash on a network or unidentified volume",
            self.path.display()
        )
    }
}

impl std::error::Error for TrashUnavailable {}

/// Whether `err` was produced because the trash is unavailable for the path.
pub fn is_trash_unavailable(err: &io::Error) -> bool {
    err.get_ref()
        .is_some_and(|inner| inner.is::<TrashUnavailable>())
}

/// Restoring a trashed item would overwrite an existing entry at its original location.
///
/// Carried inside an [`io::Error`] of kind [`io::ErrorKind::AlreadyExists`]; detect it with
/// [`restore_conflict`] or [`is_restore_conflict`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreConflict {
    pub item_name: OsString,
    pub destination: PathBuf,
}

impl fmt::Display for RestoreConflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "cannot restore '{}': '{}' already exists",
            self.item_name.to_string_lossy(),
            self.destination.display()
        )
    }
}

impl std::error::Error for RestoreConflict {}

/// Extracts the [`RestoreConflict`] details from `err`, if restoring failed due to an existing
/// entry at the original destination.
pub fn restore_conflict(err: &io::Error) -> Option<&RestoreConflict> {
    err.get_ref()?.downcast_ref()
}

/// Whether `err` was produced because restoring would collide with an existing destination entry.
pub fn is_restore_conflict(err: &io::Error) -> bool {
    restore_conflict(err).is_some()
}

/// Metadata for an item currently inside the system trash.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TrashItem {
    pub id: OsString,
    pub name: OsString,
    pub original_parent: PathBuf,
    /// Seconds elapsed since the Unix epoch when the item was trashed, or negative if unknown.
    pub time_deleted: i64,
}

/// Failure recorded for a single item when purging from the system trash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PurgeTrashFailure {
    pub item: TrashItem,
    pub message: String,
    pub kind: io::ErrorKind,
}

/// Summary of permanently deleting a batch of items from the system trash.
///
/// Purging continues past individual failures so one unremovable entry (for example, a folder
/// containing files owned by another user) does not block removing the rest of the trash.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PurgeTrashReport {
    pub purged_ids: Vec<OsString>,
    pub failed: Vec<PurgeTrashFailure>,
}

impl TrashItem {
    /// Full path where the item lived before being moved to the trash.
    pub fn original_path(&self) -> PathBuf {
        self.original_parent.join(&self.name)
    }

    /// Deletion timestamp as a [`SystemTime`], if available.
    pub fn deleted_at(&self) -> Option<SystemTime> {
        u64::try_from(self.time_deleted)
            .ok()
            .and_then(|secs| UNIX_EPOCH.checked_add(Duration::from_secs(secs)))
    }

    /// Returns a lossy string representation of the item name with control characters replaced
    /// by `\u{FFFD}`.
    pub fn display_name(&self) -> String {
        self.name
            .to_string_lossy()
            .chars()
            .map(|c| if c.is_control() { '\u{FFFD}' } else { c })
            .collect()
    }
}

/// Whether listing, restoring, and purging trash items in-process is supported on this OS.
pub fn is_trash_browsing_supported() -> bool {
    cfg!(any(
        target_os = "windows",
        all(
            unix,
            not(target_os = "macos"),
            not(target_os = "ios"),
            not(target_os = "android")
        )
    ))
}

#[cfg(any(
    target_os = "windows",
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    )
))]
mod platform {
    use super::*;

    fn to_core_item(item: ::trash::TrashItem) -> TrashItem {
        TrashItem {
            id: item.id,
            name: item.name,
            original_parent: item.original_parent,
            time_deleted: item.time_deleted,
        }
    }

    fn to_crate_item(item: &TrashItem) -> ::trash::TrashItem {
        ::trash::TrashItem {
            id: item.id.clone(),
            name: item.name.clone(),
            original_parent: item.original_parent.clone(),
            time_deleted: item.time_deleted,
        }
    }

    fn conflict_error(item_name: OsString, destination: PathBuf) -> io::Error {
        io::Error::new(
            io::ErrorKind::AlreadyExists,
            RestoreConflict {
                item_name,
                destination,
            },
        )
    }

    pub fn list_trash() -> io::Result<Vec<TrashItem>> {
        ::trash::os_limited::list()
            .map(|items| items.into_iter().map(to_core_item).collect())
            .map_err(|err| io::Error::other(format!("cannot list trash: {err}")))
    }

    pub fn restore_trash_items(items: &[TrashItem]) -> io::Result<()> {
        if items.is_empty() {
            return Ok(());
        }

        // Pre-check every item before restoring any so a conflict in a multi-item batch leaves
        // both the trash and the filesystem untouched.
        let mut seen_destinations = HashSet::with_capacity(items.len());
        for item in items {
            let dest = item.original_path();
            if !seen_destinations.insert(dest.clone()) || dest.symlink_metadata().is_ok() {
                return Err(conflict_error(item.name.clone(), dest));
            }
        }

        let converted: Vec<::trash::TrashItem> = items.iter().map(to_crate_item).collect();
        ::trash::os_limited::restore_all(converted).map_err(|err| match err {
            ::trash::Error::RestoreCollision {
                path,
                remaining_items,
            } => {
                let item_name = remaining_items
                    .first()
                    .map(|i| i.name.clone())
                    .unwrap_or_else(|| path.file_name().unwrap_or_default().to_os_string());
                conflict_error(item_name, path)
            }
            ::trash::Error::RestoreTwins { path, items } => {
                let item_name = items
                    .first()
                    .map(|i| i.name.clone())
                    .unwrap_or_else(|| path.file_name().unwrap_or_default().to_os_string());
                conflict_error(item_name, path)
            }
            other => io::Error::other(format!("cannot restore trash items: {other}")),
        })
    }

    #[cfg(all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    ))]
    fn make_owned_dirs_writable_from_info(info_file: &std::ffi::OsStr) {
        use std::os::unix::fs::PermissionsExt;

        let info_path = Path::new(info_file);
        let (Some(trash_dir), Some(name_in_trash)) = (
            info_path.parent().and_then(Path::parent),
            info_path.file_stem(),
        ) else {
            return;
        };
        let root = trash_dir.join("files").join(name_in_trash);
        let mut stack = vec![root];
        while let Some(dir) = stack.pop() {
            let Ok(meta) = std::fs::symlink_metadata(&dir) else {
                continue;
            };
            if !meta.file_type().is_dir() {
                continue;
            }
            let mode = meta.permissions().mode();
            if mode & 0o700 != 0o700 {
                let _ =
                    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode | 0o700));
            }
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                if entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                    stack.push(entry.path());
                }
            }
        }
    }

    fn format_trash_error(err: ::trash::Error) -> (io::ErrorKind, String) {
        match err {
            #[cfg(all(
                unix,
                not(target_os = "macos"),
                not(target_os = "ios"),
                not(target_os = "android")
            ))]
            ::trash::Error::FileSystem { source, .. } => (source.kind(), source.to_string()),
            other => (io::ErrorKind::Other, other.to_string()),
        }
    }

    fn purge_single_item(item: &TrashItem) -> Result<(), (io::ErrorKind, String)> {
        let first = ::trash::os_limited::purge_all(std::iter::once(to_crate_item(item)));
        match first {
            Ok(()) => Ok(()),
            #[cfg(all(
                unix,
                not(target_os = "macos"),
                not(target_os = "ios"),
                not(target_os = "android")
            ))]
            Err(::trash::Error::FileSystem { ref source, .. })
                if source.kind() == io::ErrorKind::PermissionDenied =>
            {
                make_owned_dirs_writable_from_info(&item.id);
                ::trash::os_limited::purge_all(std::iter::once(to_crate_item(item)))
                    .map_err(format_trash_error)
            }
            Err(err) => Err(format_trash_error(err)),
        }
    }

    pub fn purge_trash_items_report(items: &[TrashItem]) -> PurgeTrashReport {
        purge_trash_items_report_with(items, purge_single_item)
    }
}

#[cfg(not(any(
    target_os = "windows",
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    )
)))]
mod platform {
    use super::*;

    pub fn list_trash() -> io::Result<Vec<TrashItem>> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "listing trash items is not supported on this platform",
        ))
    }

    pub fn restore_trash_items(_items: &[TrashItem]) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "restoring trash items is not supported on this platform",
        ))
    }

    pub fn purge_trash_items_report(items: &[TrashItem]) -> PurgeTrashReport {
        PurgeTrashReport {
            purged_ids: Vec::new(),
            failed: items
                .iter()
                .map(|item| PurgeTrashFailure {
                    item: item.clone(),
                    message: "purging trash items is not supported on this platform".to_string(),
                    kind: io::ErrorKind::Unsupported,
                })
                .collect(),
        }
    }
}

fn purge_trash_items_report_with(
    items: &[TrashItem],
    mut purge_one: impl FnMut(&TrashItem) -> Result<(), (io::ErrorKind, String)>,
) -> PurgeTrashReport {
    let mut report = PurgeTrashReport::default();
    for item in items {
        match purge_one(item) {
            Ok(()) => report.purged_ids.push(item.id.clone()),
            Err((kind, message)) => report.failed.push(PurgeTrashFailure {
                item: item.clone(),
                message,
                kind,
            }),
        }
    }
    report
}

/// Lists all items currently in the system trash.
///
/// Returns [`io::ErrorKind::Unsupported`] on macOS, where the OS does not expose trash listing;
/// callers should offer to open the system trash instead.
pub fn list_trash() -> io::Result<Vec<TrashItem>> {
    platform::list_trash()
}

/// Restores `items` from the system trash back to their original paths.
///
/// Never overwrites existing entries: if any item's original destination already exists (or two
/// selected items share the same original path), returns an [`io::Error`] of kind
/// [`io::ErrorKind::AlreadyExists`] wrapping [`RestoreConflict`] without modifying anything.
pub fn restore_trash_items(items: &[TrashItem]) -> io::Result<()> {
    platform::restore_trash_items(items)
}

/// Permanently deletes `items` from the system trash, continuing past individual failures and
/// reporting both succeeded IDs and per-item failures.
pub fn purge_trash_items_report(items: &[TrashItem], _confirmed: Confirmed) -> PurgeTrashReport {
    if items.is_empty() {
        return PurgeTrashReport::default();
    }
    platform::purge_trash_items_report(items)
}

/// Permanently deletes `items` from the system trash.
pub fn purge_trash_items(items: &[TrashItem], confirmed: Confirmed) -> io::Result<()> {
    let report = purge_trash_items_report(items, confirmed);
    if let Some(first) = report.failed.first() {
        return Err(io::Error::new(
            first.kind,
            format!(
                "cannot purge trash item '{}': {}",
                first.item.display_name(),
                first.message
            ),
        ));
    }
    Ok(())
}

/// Permanently deletes every item currently in the system trash.
pub fn empty_trash(confirmed: Confirmed) -> io::Result<()> {
    let items = list_trash()?;
    purge_trash_items(&items, confirmed)
}

/// Moves the file or directory at `path` to the system trash.
///
/// Never deletes permanently. Paths on a network or unidentified volume are refused with
/// [`TrashUnavailable`] without touching them, because it is not established that the
/// platform trash recycles there instead of destroying. The error message always includes
/// `path`, because the `trash` crate's errors do not consistently name the offending path.
pub fn trash(path: &Path) -> io::Result<()> {
    trash_with(path, volume_kind)
}

#[doc(hidden)]
pub fn trash_with(path: &Path, kind: impl Fn(&Path) -> VolumeKind) -> io::Result<()> {
    std::fs::symlink_metadata(path).map_err(|err| {
        io::Error::new(
            err.kind(),
            format!("cannot trash {}: {err}", path.display()),
        )
    })?;
    if kind(path) != VolumeKind::Local {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            TrashUnavailable {
                path: path.to_path_buf(),
            },
        ));
    }
    ::trash::delete(path)
        .map_err(|err| io::Error::other(format!("cannot trash {}: {err}", path.display())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_item(id: &str, name: &str) -> TrashItem {
        TrashItem {
            id: id.into(),
            name: name.into(),
            original_parent: PathBuf::from("/tmp"),
            time_deleted: 100,
        }
    }

    #[test]
    fn purge_report_continues_after_individual_item_failure() {
        let items = vec![
            sample_item("1", "root-owned"),
            sample_item("2", "normal-a.txt"),
            sample_item("3", "also-locked"),
            sample_item("4", "normal-b.txt"),
        ];

        let report = purge_trash_items_report_with(&items, |item| {
            if item.id == "1" || item.id == "3" {
                Err((io::ErrorKind::PermissionDenied, "Permission denied".into()))
            } else {
                Ok(())
            }
        });

        assert_eq!(
            report.purged_ids,
            vec![OsString::from("2"), OsString::from("4")]
        );
        assert_eq!(report.failed.len(), 2);
        assert_eq!(report.failed[0].item.name, "root-owned");
        assert_eq!(report.failed[0].kind, io::ErrorKind::PermissionDenied);
        assert_eq!(report.failed[1].item.name, "also-locked");
    }
}
