mod access;
pub mod archive;
mod arrivals;
mod bounded;
pub mod chunking;
mod connection;
mod copy;
mod delete;
pub mod drag_preview;
pub mod drive_health;
pub mod drives;
mod folder_ids;
pub mod folder_preview;
mod format;
mod ftp;
pub mod grouping;
pub mod icons;
mod memory;
mod move_batch;
mod move_entry;
pub mod open_with;
pub mod places;
pub mod prefetch;
mod profiles;
pub mod properties;
mod remote;
mod remote_edit;
pub mod remote_poll;
mod same_dir;
mod search;
mod secrets;
mod settings;
mod sftp;
mod smb;
mod stream;
pub mod thumbnail;
mod transfer;
mod trash;
pub mod undo;
pub mod volume;
pub mod volumes;
mod watcher;

pub use chrono::{FixedOffset, Local, NaiveDate, TimeZone};

pub use access::{file_access, FileAccess};
pub use archive::{
    compress_entries, detect_archive_format, detect_archive_format_by_extension,
    detect_archive_format_by_magic, extract_archive, has_single_root_dir, is_archive_path,
    list_archive_entries, preview_archive, suggested_archive_name, suggested_extract_dir,
    ArchiveEntryInfo, ArchiveError, ArchiveFormat, ArchiveLimits, ArchiveListing,
    ArchiveListingRow, ArchivePreview, ArchivePreviewLimits, CompressOptions, ExtractOptions,
    DEFAULT_MAX_ENTRIES, DEFAULT_MAX_FILE_BYTES, DEFAULT_MAX_MEMORY_KB, DEFAULT_MAX_TOTAL_BYTES,
};
pub use bounded::{
    call_bounded, is_call_refused, list_dir_bounded, list_dir_bounded_with,
    list_dir_bounded_with_options, list_dir_finding_volume, list_dir_on_volume, volume_timeout,
    BoundedCall, DEFAULT_MAX_ABANDONED, MAX_ABANDONED_TOTAL,
};
pub use connection::{is_dropped_connection, ConnectionState, ReconnectingBackend, RetryPolicy};
pub use copy::{
    copy_entry, copy_entry_tracked, ConflictPolicy, CopyOptions, CopyOutcome, Progress,
    Transferred, DEFAULT_CHUNK_SIZE,
};
pub use delete::{delete_permanently, Confirmed};
pub use drive_health::{
    format_iops, format_mb_s, format_temp_c, inspect_drive_health, resolve_benchmark_dir,
    run_drive_benchmark, BenchmarkProgress, BenchmarkReport, BenchmarkRowKind, BenchmarkRowResult,
    BenchmarkSize, DriveHealthReport, DriveHealthStatus, SmartAttrStatus, SmartAttribute,
};
pub use drives::{eject, mount, unmounted_drives, DriveError, UnmountedDrive};
pub use folder_ids::FolderId;
pub use folder_preview::{
    inspect_folder_preview, load_folder_preview_thumbnails, render_folder_pile_preview,
    FolderPreviewItem, FolderPreviewItemKind, FolderPreviewPalette, FolderPreviewSummary,
    MAX_FOLDER_PREVIEW_ITEMS, MAX_FOLDER_PREVIEW_THUMBNAILS, MAX_FOLDER_SCAN_ENTRIES,
};
pub use format::{format_date, format_date_long, format_size, time_until_next_day};
pub use ftp::{CertificateInvalid, FtpBackend, TlsUnavailable};
pub use grouping::{sort_entries_grouped, EntryGroup};
pub use icons::{
    default_icon_color, default_icons_path, freedesktop_candidates, group_for_type_key,
    is_symbolic_icon_path, list_installed_themes, normalize_type_key, type_key_for_extension,
    IconColor, IconConfig, IconGroup, IconPreferences, IconResolver, IconSource, IconTypeSpec,
    ResolvedIcon, ICON_TYPE_SPECS,
};
pub use memory::release_freed_memory;
pub use move_batch::MoveBatch;
pub use move_entry::{move_entry, move_entry_tracked, move_entry_with};
pub use open_with::{
    add_association, all_applications, applications_for, applications_for_mime,
    clear_default_application, create_custom_desktop_entry, detect_mime_for_path, executable_kind,
    is_likely_hidden_handler, launch_executable, list_default_associations, open_with,
    open_with_executable, remove_association, resolve_desktop_entry_by_id, resolve_mime_info,
    set_default_application, set_executable_bit, which_in_path, AppInfo, AppMatchKind,
    ExecutableKind, MimeDefaultEntry, MimeResolution,
};
pub use places::{
    default_place_entries, default_place_entries_with, ensure_trash_present, list_places,
    resolve_bookmarks, standard_places, standard_places_from, Bookmark, Place, PlaceEntry,
    PlaceKind, ResolvedBookmark, SidebarPlaces,
};
pub use prefetch::{
    PrefetchReader, RangeSource, ReadSeekRangeSource, DEFAULT_PREFETCH_BLOCK_SIZE,
    DEFAULT_SEEK_BLOCK_SIZE,
};
pub use profiles::{
    default_path as profiles_path, AuthMethod, ConnectionProfile, ConnectionProfiles,
    PendingSecret, Protocol,
};
pub use properties::{
    apply_unix_permissions, apply_windows_readonly, compute_dir_stats, compute_file_hashes,
    describe_file_type, format_bytes_exact, format_count_pt, format_date_full,
    format_size_with_bytes, inspect_content_details, inspect_mount_properties,
    inspect_mounted_drive_properties, inspect_path_properties, inspect_unmounted_drive_properties,
    match_expected_hash, DetailRow, DetailSection, DirSizeStats, DriveHardwareInfo,
    DriveProperties, FileHashes, FileProperties, HashProgress, InodeInfo, MountProperties,
    UnixPermissionsInfo, WindowsAttributesInfo,
};
pub use remote::connect_profile;
pub use remote_edit::{
    content_digest, PrepareOutcome, RemoteEditWatcher, RemoteFileCache, SyncOutcome,
};
pub use remote_poll::{RemotePoller, MIN_POLL_INTERVAL};
pub use same_dir::AlreadyIn;
pub use search::{RemoteSearchOptions, SearchHandle, SearchHit, SearchOptions, Searcher};
pub use secrets::{KeyringSecrets, Secrets, SecretsError};
pub use settings::{
    default_path as settings_path, ExecutableOpenPolicy, FolderPreferences, FolderSettingsScope,
    ListDensity, MotionPreference, ResolvedFolderSettings, Settings, SettingsWarning,
    ThemePreference, ViewMode, DEFAULT_GRID_ICON_SIZE, DEFAULT_LIST_ICON_SIZE,
    DEFAULT_REFRESH_INTERVAL_SECS, DEFAULT_REMOTE_POLL_INTERVAL_SECS, DEFAULT_REMOTE_SEARCH_DEPTH,
    DEFAULT_REMOTE_SEARCH_PARALLEL, DEFAULT_WINDOW_SHEET_TRANSPARENCY_OPACITY,
    DEFAULT_WINDOW_TRANSPARENCY_OPACITY, GRID_ICON_SIZE_STEP, LIST_ICON_SIZE_STEP,
    MAX_GRID_ICON_SIZE, MAX_LIST_ICON_SIZE, MIN_GRID_ICON_SIZE, MIN_LIST_ICON_SIZE,
    MIN_REMOTE_POLL_INTERVAL_SECS,
};
pub use sftp::{known_hosts_path, HostKeyChanged, HostKeyUnknown, KnownHosts, SftpBackend};
pub use smb::SmbBackend;
pub use stream::{
    is_browser_native_media, is_streamable_media, media_mime_type, RemoteStreamServer,
};
pub use transfer::{copy_between, move_between};
pub use trash::{
    empty_trash, is_restore_conflict, is_trash_browsing_supported, is_trash_unavailable,
    list_trash, purge_trash_items, purge_trash_items_report, restore_conflict, restore_trash_items,
    trash, trash_with, PurgeTrashFailure, PurgeTrashReport, RestoreConflict, TrashItem,
    TrashUnavailable,
};
pub use undo::{
    find_trashed, is_undo_refused, match_trashed, CopiedEntry, MovedEntry, PathSnapshot,
    TrashedTarget, UndoAction, UndoRefused, UndoStack, DEFAULT_MAX_UNDO,
};
pub use volume::{all_local_volumes, call_key, is_named_on_network, volume_kind, VolumeKind};
pub use volumes::{
    device_volumes, filter_volumes, gvfs_share_name, is_pseudo_filesystem, list_volumes,
    mounted_volumes, network_mounts, parse_network_mounts, user_facing_volumes, NetworkMount,
    Volume, VolumeManager,
};
pub use watcher::{DirWatcher, WatcherBackend};

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::ops::Deref;
use std::path::{Component, Path, PathBuf};

pub mod selection;
pub use selection::Selection;

/// A directory entry discovered during listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: OsString,
    pub path: PathBuf,
    pub is_dir: bool,
    pub size: Option<u64>,
    pub modified: Option<std::time::SystemTime>,
    pub created: Option<std::time::SystemTime>,
    pub accessed: Option<std::time::SystemTime>,
    pub is_hidden: bool,
}

impl Entry {
    pub fn new(name: OsString, path: PathBuf, is_dir: bool) -> Self {
        let is_hidden = is_hidden_entry(&name, None) || name.to_string_lossy().starts_with('.');
        Self {
            name,
            path,
            is_dir,
            size: None,
            modified: None,
            created: None,
            accessed: None,
            is_hidden,
        }
    }

    pub fn with_size(mut self, size: u64) -> Self {
        self.size = Some(size);
        self
    }

    pub fn with_modified(mut self, modified: std::time::SystemTime) -> Self {
        self.modified = Some(modified);
        self
    }

    pub fn with_created(mut self, created: std::time::SystemTime) -> Self {
        self.created = Some(created);
        self
    }

    pub fn with_accessed(mut self, accessed: std::time::SystemTime) -> Self {
        self.accessed = Some(accessed);
        self
    }

    pub fn with_hidden(mut self, is_hidden: bool) -> Self {
        self.is_hidden = is_hidden;
        self
    }

    pub fn name(&self) -> &OsStr {
        &self.name
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn is_dir(&self) -> bool {
        self.is_dir
    }

    pub fn size(&self) -> Option<u64> {
        self.size
    }

    pub fn modified(&self) -> Option<std::time::SystemTime> {
        self.modified
    }

    pub fn created(&self) -> Option<std::time::SystemTime> {
        self.created
    }

    pub fn accessed(&self) -> Option<std::time::SystemTime> {
        self.accessed
    }

    pub fn is_hidden(&self) -> bool {
        self.is_hidden
    }

    /// Returns the [`Location`] corresponding to this entry.
    pub fn location(&self) -> Location {
        Location::Local(self.path.clone())
    }

    /// Returns a lossy string representation of the entry name with control characters replaced
    /// by the Unicode replacement character (`\u{FFFD}`).
    pub fn display_name(&self) -> String {
        self.name
            .to_string_lossy()
            .chars()
            .map(|c| if c.is_control() { '\u{FFFD}' } else { c })
            .collect()
    }
}

/// Determines whether an entry is hidden based on platform conventions.
#[cfg_attr(windows, allow(unused_variables))]
pub fn is_hidden_entry(name: &OsStr, _metadata: Option<&fs::Metadata>) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_HIDDEN: u32 = 0x00000002;
        if let Some(meta) = _metadata {
            if (meta.file_attributes() & FILE_ATTRIBUTE_HIDDEN) != 0 {
                return true;
            }
        }
        false
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        name.as_bytes().starts_with(b".")
    }
    #[cfg(not(any(unix, windows)))]
    {
        name.to_string_lossy().starts_with('.')
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortColumn {
    #[default]
    Name,
    Size,
    Date,
    Created,
    Accessed,
    Type,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortDirection {
    #[default]
    Ascending,
    Descending,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SortOrder {
    pub column: SortColumn,
    pub direction: SortDirection,
}

impl SortOrder {
    pub fn new(column: SortColumn, direction: SortDirection) -> Self {
        Self { column, direction }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListOptions {
    pub show_hidden: bool,
    pub sort_column: SortColumn,
    pub sort_direction: SortDirection,
    pub folders_first: bool,
    pub hidden_last: bool,
}

impl Default for ListOptions {
    fn default() -> Self {
        Self {
            show_hidden: false,
            sort_column: SortColumn::Name,
            sort_direction: SortDirection::Ascending,
            folders_first: true,
            hidden_last: false,
        }
    }
}

impl ListOptions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn show_hidden(mut self, show: bool) -> Self {
        self.show_hidden = show;
        self
    }

    pub fn sort(mut self, column: SortColumn, direction: SortDirection) -> Self {
        self.sort_column = column;
        self.sort_direction = direction;
        self
    }

    pub fn folders_first(mut self, folders_first: bool) -> Self {
        self.folders_first = folders_first;
        self
    }

    pub fn hidden_last(mut self, hidden_last: bool) -> Self {
        self.hidden_last = hidden_last;
        self
    }
}

pub fn sort_entries(entries: &mut [Entry]) {
    sort_entries_by(entries, SortColumn::Name, SortDirection::Ascending);
}

pub fn sort_entries_by(entries: &mut [Entry], column: SortColumn, direction: SortDirection) {
    sort_entries_with(entries, column, direction, true, false);
}

fn entry_type_sort_key(entry: &Entry) -> (u8, String) {
    if entry.is_dir {
        return (0, String::new());
    }
    let ext = entry
        .path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if ext.is_empty() {
        (1, ext)
    } else {
        (2, ext)
    }
}

/// Sorts `entries` by `column` and `direction`, optionally grouping folders first and hidden entries last.
pub fn sort_entries_with(
    entries: &mut [Entry],
    column: SortColumn,
    direction: SortDirection,
    folders_first: bool,
    hidden_last: bool,
) {
    entries.sort_by(|a, b| {
        let dir_ord = if folders_first {
            b.is_dir.cmp(&a.is_dir)
        } else {
            std::cmp::Ordering::Equal
        };
        let hidden_ord = if hidden_last {
            a.is_hidden.cmp(&b.is_hidden)
        } else {
            std::cmp::Ordering::Equal
        };
        dir_ord
            .then(hidden_ord)
            .then_with(|| {
                let ord = match column {
                    SortColumn::Name => {
                        let a_lower = a.name.to_string_lossy().to_lowercase();
                        let b_lower = b.name.to_string_lossy().to_lowercase();
                        a_lower.cmp(&b_lower)
                    }
                    SortColumn::Size => a.size.unwrap_or(0).cmp(&b.size.unwrap_or(0)),
                    SortColumn::Date => a.modified.cmp(&b.modified),
                    SortColumn::Created => a.created.cmp(&b.created),
                    SortColumn::Accessed => a.accessed.cmp(&b.accessed),
                    SortColumn::Type => entry_type_sort_key(a).cmp(&entry_type_sort_key(b)),
                };
                match direction {
                    SortDirection::Ascending => ord,
                    SortDirection::Descending => ord.reverse(),
                }
            })
            .then_with(|| {
                let a_lower = a.name.to_string_lossy().to_lowercase();
                let b_lower = b.name.to_string_lossy().to_lowercase();
                a_lower.cmp(&b_lower)
            })
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.path.cmp(&b.path))
    });
}

/// A collection of sorted directory entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listing {
    pub entries: Vec<Entry>,
    /// When the folder itself last changed, as of just before its entries were read, so another
    /// time later means that they changed since. `None` when that cannot be told, as for a remote
    /// folder.
    pub folder_modified: Option<std::time::SystemTime>,
    /// A name that the server gave and that is not in `entries`, because it leads out of the folder
    /// or to nothing in it. The folder is then not as empty, nor as complete, as it looks.
    pub left_out: Option<String>,
}

impl Listing {
    pub fn new(mut entries: Vec<Entry>) -> Self {
        sort_entries(&mut entries);
        Self {
            entries,
            folder_modified: None,
            left_out: None,
        }
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn into_entries(self) -> Vec<Entry> {
        self.entries
    }

    pub fn sort(&mut self) {
        sort_entries(&mut self.entries);
    }

    pub fn sort_by(&mut self, column: SortColumn, direction: SortDirection) {
        sort_entries_by(&mut self.entries, column, direction);
    }
}

impl Deref for Listing {
    type Target = [Entry];

    fn deref(&self) -> &Self::Target {
        &self.entries
    }
}

impl IntoIterator for Listing {
    type Item = Entry;
    type IntoIter = std::vec::IntoIter<Entry>;

    fn into_iter(self) -> Self::IntoIter {
        self.entries.into_iter()
    }
}

impl<'a> IntoIterator for &'a Listing {
    type Item = &'a Entry;
    type IntoIter = std::slice::Iter<'a, Entry>;

    fn into_iter(self) -> Self::IntoIter {
        self.entries.iter()
    }
}

impl From<Vec<Entry>> for Listing {
    fn from(entries: Vec<Entry>) -> Self {
        Self::new(entries)
    }
}

/// Lists a directory at the given path.
///
/// Follows symlinks to determine if an entry is a directory. Dangling symlinks are listed
/// as non-directories without failing the listing. Unreadable entries are skipped.
pub fn list_dir(path: &Path) -> io::Result<Listing> {
    list_dir_with_options(path, &ListOptions::default())
}

pub fn list_dir_with_options(path: &Path, options: &ListOptions) -> io::Result<Listing> {
    let folder_modified = fs::metadata(path)
        .and_then(|folder| folder.modified())
        .ok()
        .filter(|modified| !may_repeat(*modified, std::time::SystemTime::now()));
    let read_dir = fs::read_dir(path)?;
    let mut entries = Vec::new();

    for item in read_dir {
        let entry = match item {
            Ok(e) => e,
            Err(_) => continue,
        };
        let name = entry.file_name();
        let entry_path = path.join(&name);
        let metadata = fs::metadata(&entry_path).ok();

        let is_hidden = is_hidden_entry(&name, metadata.as_ref());
        if !options.show_hidden && is_hidden {
            continue;
        }

        let is_dir = metadata.as_ref().map(|meta| meta.is_dir()).unwrap_or(false);
        let size = if is_dir {
            None
        } else {
            metadata.as_ref().map(|meta| meta.len())
        };
        let modified = metadata.as_ref().and_then(|meta| meta.modified().ok());
        let created = metadata.as_ref().and_then(|meta| meta.created().ok());
        let accessed = metadata.as_ref().and_then(|meta| meta.accessed().ok());

        entries.push(Entry {
            name,
            path: entry_path,
            is_dir,
            size,
            modified,
            created,
            accessed,
            is_hidden,
        });
    }

    sort_entries_with(
        &mut entries,
        options.sort_column,
        options.sort_direction,
        options.folders_first,
        options.hidden_last,
    );
    Ok(Listing {
        entries,
        folder_modified,
        left_out: None,
    })
}

/// Whether a change after `now` may leave the same modification time as the last one: some
/// filesystems keep whole seconds, FAT only the even ones, and the root of a FAT drive none at
/// all, which Linux reports as the epoch.
fn may_repeat(modified: std::time::SystemTime, now: std::time::SystemTime) -> bool {
    if modified <= std::time::UNIX_EPOCH {
        return true;
    }
    let whole_seconds = modified
        .duration_since(std::time::UNIX_EPOCH)
        .is_ok_and(|time| time.subsec_nanos() == 0);
    let settled = now
        .duration_since(modified)
        .is_ok_and(|age| age >= std::time::Duration::from_secs(2));
    whole_seconds && !settled
}

fn contains_path_separator(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str()
            .as_bytes()
            .iter()
            .any(|&b| b == b'/' || b == b'\\')
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        path.as_os_str()
            .encode_wide()
            .any(|c| c == b'/' as u16 || c == b'\\' as u16)
    }
    #[cfg(not(any(unix, windows)))]
    {
        path.to_string_lossy()
            .chars()
            .any(|c| c == '/' || c == '\\' || std::path::is_separator(c))
    }
}

fn rename_noreplace(from: &Path, target: &Path) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;

        if let (Ok(c_from), Ok(c_to)) = (
            CString::new(from.as_os_str().as_bytes()),
            CString::new(target.as_os_str().as_bytes()),
        ) {
            let rc = unsafe {
                libc::renameat2(
                    libc::AT_FDCWD,
                    c_from.as_ptr(),
                    libc::AT_FDCWD,
                    c_to.as_ptr(),
                    libc::RENAME_NOREPLACE,
                )
            };
            if rc == 0 {
                return Ok(());
            }
            let err = io::Error::last_os_error();
            // Some filesystems (e.g. ntfs-3g/FUSE) reject RENAME_NOREPLACE with EINVAL/ENOSYS/
            // EOPNOTSUPP. Fall back to the metadata check + plain rename for compatibility; note
            // that this fallback is not atomic in directories shared with untrusted writers.
            if !matches!(
                err.raw_os_error(),
                Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP)
            ) {
                return Err(err);
            }
        }
    }

    from.symlink_metadata()?;
    if target.symlink_metadata().is_ok() {
        return Err(already_exists());
    }
    fs::rename(from, target)
}

/// Renames a directory entry to a new name.
///
/// Refuses to rename if the target already exists or if the new name contains a path separator.
pub fn rename_entry(from: impl AsRef<Path>, new_name: impl AsRef<Path>) -> io::Result<()> {
    let from = from.as_ref();
    let new_name = new_name.as_ref();

    if from.as_os_str().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "source path cannot be empty",
        ));
    }

    if new_name.as_os_str().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "new name cannot be empty",
        ));
    }

    let parent = match from.parent() {
        Some(p) => p,
        None => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cannot rename filesystem root",
            ));
        }
    };

    let (target, candidate_name) = if from.parent().is_some() && new_name.parent() == from.parent()
    {
        let file_name = match new_name.file_name() {
            Some(name) => Path::new(name),
            None => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid destination path",
                ));
            }
        };
        (new_name.to_path_buf(), file_name)
    } else {
        (parent.join(new_name), new_name)
    };

    if candidate_name == Path::new(".") || candidate_name == Path::new("..") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid entry name",
        ));
    }

    if contains_path_separator(candidate_name) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "entry name cannot contain path separators",
        ));
    }

    rename_noreplace(from, &target)
}

/// Creates a new directory at the given path.
///
/// Refuses to create the directory if a file or directory already exists at the target path.
pub fn create_dir(path: impl AsRef<Path>) -> io::Result<()> {
    let path = path.as_ref();

    if path.as_os_str().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path cannot be empty",
        ));
    }

    fs::create_dir(path)
}

/// Creates a new empty file at the given path.
///
/// Refuses to create or truncate the file if an entry already exists at the target path.
pub fn create_file(path: impl AsRef<Path>) -> io::Result<()> {
    let path = path.as_ref();

    if path.as_os_str().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path cannot be empty",
        ));
    }

    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    Ok(())
}

/// Identifies a target location to be browsed or operated on.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Location {
    Local(PathBuf),
    Remote { profile_id: String, path: PathBuf },
}

impl Location {
    /// Returns the filesystem path for this location.
    pub fn path(&self) -> &Path {
        match self {
            Location::Local(path) => path,
            Location::Remote { path, .. } => path,
        }
    }

    /// The last component of the path, if any.
    pub fn file_name(&self) -> Option<&OsStr> {
        self.path().file_name()
    }

    /// The folder holding this location, on the same side (and profile), or `None` at a root.
    pub fn parent(&self) -> Option<Location> {
        let parent = self.path().parent()?;
        Some(match self {
            Location::Local(_) => Location::Local(parent.to_path_buf()),
            Location::Remote { profile_id, .. } => Location::Remote {
                profile_id: profile_id.clone(),
                path: parent.to_path_buf(),
            },
        })
    }

    /// The same location kind (and profile) with `name` appended to the path.
    pub fn join(&self, name: &OsStr) -> Location {
        match self {
            Location::Local(path) => Location::Local(path.join(name)),
            Location::Remote { profile_id, path } => Location::Remote {
                profile_id: profile_id.clone(),
                path: path.join(name),
            },
        }
    }
}

impl From<PathBuf> for Location {
    fn from(path: PathBuf) -> Self {
        Location::Local(path)
    }
}

impl From<&PathBuf> for Location {
    fn from(path: &PathBuf) -> Self {
        Location::Local(path.clone())
    }
}

impl From<&Path> for Location {
    fn from(path: &Path) -> Self {
        Location::Local(path.to_path_buf())
    }
}

impl From<&str> for Location {
    fn from(path: &str) -> Self {
        Location::Local(PathBuf::from(path))
    }
}

impl From<&Entry> for Location {
    fn from(entry: &Entry) -> Self {
        Location::Local(entry.path.clone())
    }
}

impl From<Entry> for Location {
    fn from(entry: Entry) -> Self {
        Location::Local(entry.path)
    }
}

impl From<&Location> for Location {
    fn from(loc: &Location) -> Self {
        loc.clone()
    }
}

/// Errors that can occur during backend operations.
#[derive(Debug)]
pub enum BackendError {
    Io(io::Error),
    Unsupported,
}

impl std::fmt::Display for BackendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BackendError::Io(err) => write!(f, "I/O error: {}", err),
            BackendError::Unsupported => write!(f, "operation unsupported"),
        }
    }
}

impl std::error::Error for BackendError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            BackendError::Io(err) => Some(err),
            BackendError::Unsupported => None,
        }
    }
}

impl From<io::Error> for BackendError {
    fn from(err: io::Error) -> Self {
        BackendError::Io(err)
    }
}

impl PartialEq for BackendError {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (BackendError::Unsupported, BackendError::Unsupported) => true,
            (BackendError::Io(a), BackendError::Io(b)) => a.kind() == b.kind(),
            _ => false,
        }
    }
}

impl BackendError {
    pub fn is_unsupported(&self) -> bool {
        matches!(self, BackendError::Unsupported)
    }

    /// Whether the backend refused to trash because it has no trash for the location.
    pub fn is_trash_unavailable(&self) -> bool {
        matches!(self, BackendError::Io(err) if is_trash_unavailable(err))
    }

    /// The rejection behind this error, if the server refused the user name and credential.
    pub fn authentication_failed(&self) -> Option<&AuthenticationFailed> {
        match self {
            BackendError::Io(err) => err.get_ref()?.downcast_ref(),
            BackendError::Unsupported => None,
        }
    }
}

/// The server refused the user name and the password, key or passphrase sent with it.
///
/// Carried inside an [`io::Error`] of kind [`io::ErrorKind::PermissionDenied`]; detect it with
/// [`BackendError::authentication_failed`]. Backends never retry it on their own, so a wrong
/// password does not lock the account; the interface asks the user again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthenticationFailed {
    pub host: String,
    pub port: u16,
    pub user: String,
}

impl AuthenticationFailed {
    pub(crate) fn error(profile: &ConnectionProfile) -> io::Error {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            Self {
                host: profile.host.clone(),
                port: profile.port,
                user: profile.user.clone(),
            },
        )
    }
}

impl std::fmt::Display for AuthenticationFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}:{} rejected the credentials of {}",
            self.host, self.port, self.user
        )
    }
}

impl std::error::Error for AuthenticationFailed {}

/// What a backend reports about one entry, without following symlinks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Dir,
    Symlink,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntryMeta {
    pub kind: EntryKind,
    /// Size in bytes for files; 0 for the other kinds, but a local link has the length of its path.
    pub len: u64,
}

/// What tells that an entry changed, as far as the server tells it: some give the time to the minute
/// or not at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntryVersion {
    pub meta: EntryMeta,
    pub modified: Option<std::time::SystemTime>,
}

impl EntryVersion {
    fn of(meta: &fs::Metadata) -> Self {
        let (kind, len) = if meta.is_dir() {
            (EntryKind::Dir, 0)
        } else if meta.is_file() {
            (EntryKind::File, meta.len())
        } else {
            (EntryKind::Symlink, meta.len())
        };
        Self {
            meta: EntryMeta { kind, len },
            modified: meta.modified().ok(),
        }
    }
}

/// Fails when a server holds another size than what was `written` to the file, if it tells.
fn check_written(written: u64, held: Option<u64>) -> io::Result<()> {
    match held {
        Some(held) if held != written => Err(io::Error::other(format!(
            "the server holds {held} of the {written} bytes that were written"
        ))),
        _ => Ok(()),
    }
}

/// A local file to write, whose errors on closing are not lost after a flush.
struct LocalFile(Option<fs::File>);

impl io::Write for LocalFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let file = self.0.as_mut().ok_or(io::ErrorKind::BrokenPipe)?;
        file.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.take().map_or(Ok(()), copy::close)
    }
}

/// Whether the file is not as `version` says. One that is not found is a link, if it can be deleted:
/// what it led to may have gone first in the same move.
fn is_changed(
    now: Result<EntryVersion, BackendError>,
    version: &EntryVersion,
) -> Result<bool, BackendError> {
    match now {
        Err(BackendError::Io(err)) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        now => Ok(now? != *version),
    }
}

/// Whether `name`, as a server lists it, leads to an entry of the listed folder and not elsewhere,
/// where a path is parted at the slashes.
fn is_single_name(name: &str) -> bool {
    !matches!(name, "" | "." | "..") && !name.contains(['/', '\0'])
}

/// [`is_single_name`] for a path of this system.
fn is_plain_name(name: impl AsRef<OsStr>) -> bool {
    let name = name.as_ref();
    let mut parts = Path::new(name).components();
    matches!(
        (parts.next(), parts.next()),
        (Some(Component::Normal(part)), None) if part == name
    )
}

fn not_plain(name: &str) -> io::Error {
    let message = format!("the server lists {name:?}, which is not the name of an entry");
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn already_exists() -> io::Error {
    io::Error::new(io::ErrorKind::AlreadyExists, "target already exists")
}

fn refuse_existing(found: Result<EntryMeta, BackendError>) -> Result<(), BackendError> {
    match found {
        Ok(_) => Err(already_exists().into()),
        Err(BackendError::Io(err)) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(BackendError::Unsupported) => Ok(()),
        Err(err) => Err(err),
    }
}

/// A readable and seekable stream returned by [`Backend::open_read_seek`].
pub trait ReadSeek: io::Read + io::Seek + Send {}
impl<T: io::Read + io::Seek + Send> ReadSeek for T {}

/// A storage backend. Only [`Backend::list`] is required; every other operation defaults to
/// [`BackendError::Unsupported`], and [`Backend::trash`] to a trash-unavailable error, so a
/// backend implements what its protocol supports.
pub trait Backend: Send + Sync {
    /// Whether the last operation reached the server. Tells an operation that the server refused
    /// from a new connection that failed, for a backend that opens one by itself.
    fn is_connected(&self) -> bool {
        true
    }

    fn list(&self, location: &Location) -> Result<Listing, BackendError>;

    fn list_with_options(
        &self,
        location: &Location,
        options: &ListOptions,
    ) -> Result<Listing, BackendError> {
        match location {
            Location::Local(path) => Ok(list_dir_with_options(path, options)?),
            Location::Remote { .. } => {
                let Listing {
                    mut entries,
                    left_out,
                    ..
                } = self.list(location)?;
                entries.retain(|entry| options.show_hidden || !entry.is_hidden);
                sort_entries_with(
                    &mut entries,
                    options.sort_column,
                    options.sort_direction,
                    options.folders_first,
                    options.hidden_last,
                );
                Ok(Listing {
                    entries,
                    folder_modified: None,
                    left_out,
                })
            }
        }
    }

    fn stat(&self, _location: &Location) -> Result<EntryMeta, BackendError> {
        Err(BackendError::Unsupported)
    }

    fn open_read(&self, _location: &Location) -> Result<Box<dyn io::Read + Send>, BackendError> {
        Err(BackendError::Unsupported)
    }

    /// Opens a seekable reader when the protocol supports random-access reads.
    fn open_read_seek(&self, _location: &Location) -> Result<Box<dyn ReadSeek>, BackendError> {
        Err(BackendError::Unsupported)
    }

    /// Opens a positional [`RangeSource`] for buffered/parallel streaming. Defaults to adapting
    /// [`Backend::open_read_seek`] + [`Backend::stat`].
    fn open_range_source(&self, location: &Location) -> Result<Box<dyn RangeSource>, BackendError> {
        let reader = self.open_read_seek(location)?;
        let len = self.stat(location).ok().map(|m| m.len);
        Ok(Box::new(ReadSeekRangeSource::new(reader, len)))
    }

    /// Returns the last modification timestamp of `location` when available.
    fn stat_modified(
        &self,
        _location: &Location,
    ) -> Result<Option<std::time::SystemTime>, BackendError> {
        Ok(None)
    }

    /// [`Backend::stat`] and [`Backend::stat_modified`] in one, for no more than the first costs.
    fn version(&self, location: &Location) -> Result<EntryVersion, BackendError> {
        Ok(EntryVersion {
            meta: self.stat(location)?,
            modified: self.stat_modified(location)?,
        })
    }

    /// The path the server itself gives to the existing `location`, with the symlinks on the way
    /// resolved when the protocol can tell.
    fn canonicalize(&self, _location: &Location) -> Result<Location, BackendError> {
        Err(BackendError::Unsupported)
    }

    /// Recognises a folder however its path is spelled, for a protocol that follows symlinks
    /// without telling where they lead. `None` when `location` is not a folder or has no id; an id
    /// that cannot be read is an error, because the folder may be any other.
    fn folder_id(&self, _location: &Location) -> Result<Option<FolderId>, BackendError> {
        Ok(None)
    }

    /// Creates the file, or truncates it if it exists. Only a flush tells whether the file was
    /// stored: it finishes the file, and nothing can be written after it.
    fn open_write(&self, _location: &Location) -> Result<Box<dyn io::Write + Send>, BackendError> {
        Err(BackendError::Unsupported)
    }

    /// Creates the file. Fails with [`io::ErrorKind::AlreadyExists`] when something has the name.
    fn create_write(&self, location: &Location) -> Result<Box<dyn io::Write + Send>, BackendError> {
        refuse_existing(self.stat(location))?;
        self.open_write(location)
    }

    /// Renames within this backend, replacing `to` when it is an existing file.
    fn rename(&self, _from: &Location, _to: &Location) -> Result<(), BackendError> {
        Err(BackendError::Unsupported)
    }

    /// Renames within this backend. Fails with [`io::ErrorKind::AlreadyExists`] when something has
    /// the name `to`, and leaves it as it is.
    fn rename_new(&self, from: &Location, to: &Location) -> Result<(), BackendError> {
        refuse_existing(self.stat(to))?;
        self.rename(from, to)
    }

    fn create_dir(&self, _location: &Location) -> Result<(), BackendError> {
        Err(BackendError::Unsupported)
    }

    /// Creates a new empty file, refusing to overwrite an existing entry.
    fn create_file(&self, location: &Location) -> Result<(), BackendError> {
        let mut file = self.create_write(location)?;
        file.flush()?;
        Ok(())
    }

    /// Removes an empty folder. Fails, without deleting anything, when it holds an entry.
    fn remove_dir(&self, _location: &Location) -> Result<(), BackendError> {
        Err(BackendError::Unsupported)
    }

    /// Removes those of `names`, which [`Backend::list`] shows as folders in `folder`, that are
    /// links to one, and returns them. What they lead to stays as it is. Fails when the server does
    /// not tell or refuses.
    ///
    /// A move calls this before it empties a folder, and enters what is not returned. Return
    /// nothing only when [`Backend::stat`] calls every link [`EntryKind::Symlink`].
    fn remove_links(
        &self,
        _folder: &Location,
        _names: &[OsString],
    ) -> Result<Vec<OsString>, BackendError> {
        Err(BackendError::Unsupported)
    }

    /// Deletes a file, a symlink (never followed) or a folder with its contents. Fails, naming it,
    /// at a link that the server does not let be removed or does not tell from a folder.
    fn delete_permanently(
        &self,
        _location: &Location,
        _confirmed: Confirmed,
    ) -> Result<(), BackendError> {
        Err(BackendError::Unsupported)
    }

    fn trash(&self, location: &Location) -> Result<(), BackendError> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            TrashUnavailable {
                path: location.path().to_path_buf(),
            },
        )
        .into())
    }

    /// Deletes the file or link at `location` unless it is no longer as `version` says, and returns
    /// whether it did. What changes just before the delete may go unnoticed, so a backend that
    /// deletes folders with their contents must not do it here.
    fn delete_unchanged(
        &self,
        location: &Location,
        version: &EntryVersion,
        confirmed: Confirmed,
    ) -> Result<bool, BackendError> {
        if is_changed(self.version(location), version)? {
            return Ok(false);
        }
        self.delete_permanently(location, confirmed).map(|()| true)
    }
}

/// The local filesystem backend.
///
/// Folders on a network or unidentified volume are listed with [`list_dir_bounded`], so a
/// share that stops answering fails with a timeout instead of hanging the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalBackend {
    list_timeout: std::time::Duration,
    options: ListOptions,
}

impl Default for LocalBackend {
    fn default() -> Self {
        Self {
            list_timeout: std::time::Duration::from_secs(u64::from(
                settings::DEFAULT_LIST_TIMEOUT_SECS,
            )),
            options: ListOptions::default(),
        }
    }
}

impl LocalBackend {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_list_timeout(list_timeout: std::time::Duration) -> Self {
        Self {
            list_timeout,
            options: ListOptions::default(),
        }
    }

    pub fn with_options(options: ListOptions) -> Self {
        Self {
            options,
            ..Self::default()
        }
    }
}

fn local_path(location: &Location) -> Result<&Path, BackendError> {
    match location {
        Location::Local(path) => Ok(path),
        Location::Remote { .. } => Err(BackendError::Unsupported),
    }
}

impl Backend for LocalBackend {
    fn list(&self, location: &Location) -> Result<Listing, BackendError> {
        self.list_with_options(location, &self.options)
    }

    fn list_with_options(
        &self,
        location: &Location,
        options: &ListOptions,
    ) -> Result<Listing, BackendError> {
        let path = local_path(location)?;
        Ok(list_dir_finding_volume(
            path,
            volume_timeout(path, self.list_timeout),
            self.list_timeout,
            *options,
            volume_kind,
        )?)
    }

    fn stat(&self, location: &Location) -> Result<EntryMeta, BackendError> {
        self.version(location).map(|version| version.meta)
    }

    fn version(&self, location: &Location) -> Result<EntryVersion, BackendError> {
        let meta = fs::symlink_metadata(local_path(location)?)?;
        Ok(EntryVersion::of(&meta))
    }

    fn open_read(&self, location: &Location) -> Result<Box<dyn io::Read + Send>, BackendError> {
        Ok(Box::new(fs::File::open(local_path(location)?)?))
    }

    fn open_read_seek(&self, location: &Location) -> Result<Box<dyn ReadSeek>, BackendError> {
        Ok(Box::new(fs::File::open(local_path(location)?)?))
    }

    fn stat_modified(
        &self,
        location: &Location,
    ) -> Result<Option<std::time::SystemTime>, BackendError> {
        Ok(fs::symlink_metadata(local_path(location)?)?.modified().ok())
    }

    fn open_write(&self, location: &Location) -> Result<Box<dyn io::Write + Send>, BackendError> {
        let file = fs::File::create(local_path(location)?)?;
        Ok(Box::new(LocalFile(Some(file))))
    }

    fn create_write(&self, location: &Location) -> Result<Box<dyn io::Write + Send>, BackendError> {
        let file = fs::File::create_new(local_path(location)?)?;
        Ok(Box::new(LocalFile(Some(file))))
    }

    fn rename(&self, from: &Location, to: &Location) -> Result<(), BackendError> {
        Ok(fs::rename(local_path(from)?, local_path(to)?)?)
    }

    fn rename_new(&self, from: &Location, to: &Location) -> Result<(), BackendError> {
        Ok(rename_noreplace(local_path(from)?, local_path(to)?)?)
    }

    fn create_dir(&self, location: &Location) -> Result<(), BackendError> {
        Ok(create_dir(local_path(location)?)?)
    }

    fn create_file(&self, location: &Location) -> Result<(), BackendError> {
        Ok(create_file(local_path(location)?)?)
    }

    fn remove_dir(&self, location: &Location) -> Result<(), BackendError> {
        Ok(delete::remove_dir(local_path(location)?)?)
    }

    fn remove_links(&self, _: &Location, _: &[OsString]) -> Result<Vec<OsString>, BackendError> {
        Ok(Vec::new())
    }

    fn delete_unchanged(
        &self,
        location: &Location,
        version: &EntryVersion,
        _confirmed: Confirmed,
    ) -> Result<bool, BackendError> {
        if is_changed(self.version(location), version)? {
            return Ok(false);
        }
        let path = local_path(location)?;
        delete::remove_file_or_link(path, fs::symlink_metadata(path)?.file_type())?;
        Ok(true)
    }

    fn delete_permanently(
        &self,
        location: &Location,
        confirmed: Confirmed,
    ) -> Result<(), BackendError> {
        Ok(delete_permanently(
            &[local_path(location)?.to_path_buf()],
            confirmed,
        )?)
    }

    fn trash(&self, location: &Location) -> Result<(), BackendError> {
        Ok(trash(local_path(location)?)?)
    }
}

pub mod preview;
pub use preview::*;

pub mod history;
pub use history::History;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_recent_time_in_whole_seconds_may_repeat() {
        use std::time::{Duration, UNIX_EPOCH};

        let written = UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        // The coarsest step below a second, that of exFAT. Windows drops one of a nanosecond.
        let fine = written + Duration::from_millis(10);
        for (modified, now, expected) in [
            (written, written + Duration::from_millis(1_999), true),
            (written, written + Duration::from_secs(2), false),
            // The clock of a server that is ahead does not tell how old the time is.
            (written, written - Duration::from_secs(1), true),
            (fine, fine, false),
            (UNIX_EPOCH, written, true),
        ] {
            assert_eq!(may_repeat(modified, now), expected, "{modified:?} {now:?}");
        }
    }

    #[test]
    fn entry_new_marks_dotfiles_hidden_across_platforms() {
        let secret = Entry::new(".secret".into(), PathBuf::from("/.secret"), false);
        assert!(secret.is_hidden);

        let visible = Entry::new("visible.txt".into(), PathBuf::from("/visible.txt"), false);
        assert!(!visible.is_hidden);
    }
}
