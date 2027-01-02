use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::io;
use std::panic;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use futures::channel::{mpsc, oneshot};
use futures::{select_biased, FutureExt, StreamExt};
use gpui::{
    App, AsyncApp, BackgroundExecutor, Context, EventEmitter, RenderImage, Task, WeakEntity, Window,
};
use kwati_core::grouping::{
    build_entry_groups_with_date, local_today, sort_entries_grouped_with_date,
    system_time_to_local_date, EntryGroup,
};
use kwati_core::thumbnail::{
    generate_frame_background, FRAME_IMAGE_BLUR_SIGMA, FRAME_IMAGE_MAX_PX,
};
use kwati_core::{
    default_icons_path, default_place_entries_with, is_call_refused, list_dir_on_volume,
    list_trash, settings_path, sort_entries_grouped, sort_entries_with, standard_places,
    volume_timeout, Backend, BackendError, ConflictPolicy, ConnectionProfile, ConnectionState,
    Entry, ExecutableOpenPolicy, FolderSettingsScope, History, HostKeyUnknown, IconColor,
    IconConfig, IconGroup, IconResolver, IconSource, ListOptions, Listing, LocalBackend, Location,
    NaiveDate, Place, PlaceEntry, ReconnectingBackend, RemoteEditWatcher, RemoteFileCache,
    RemoteStreamServer, ResolvedFolderSettings, Selection, Settings, SettingsWarning, SortColumn,
    SortDirection, SortOrder, TrashItem, UndoStack, ViewMode, VolumeKind,
};

use crate::actions::navigation::{
    open_with_system, resolve_initial_folder, resolve_typed_path, LocalOpener,
};
use crate::actions::remote_files::{
    default_remote_opener, sync_remote_edit, RemoteExternalOpener, StreamLauncherResolver,
};
use crate::components::thumbnails::{global_thumbnail_pool, render_image_from_rgba};
use crate::layout::PanelLayout;
use crate::motion::{
    set_active_motion_preference, JOB_COMPLETE_HOLD, MOUNT_INDETERMINATE_DELAY, QUICK,
};
use crate::remote::{protocol_label, start_location, RemoteSessions};
use crate::theme::Theme;
use crate::volume::{VolumeKindQuery, VolumeQueries};
use crate::watch::{FolderWatchers, WatchEvent, WatcherFactory};

/// A question the user must answer before a connection can go on.
#[derive(Debug, Clone)]
pub enum RemotePrompt {
    /// No password is saved, or the server refused the one sent.
    Password {
        profile_id: String,
        error: Option<String>,
    },
    /// First contact with this server: trusting its key lets the connection go on.
    TrustHostKey {
        profile_id: String,
        unknown: HostKeyUnknown,
        password: Option<String>,
        remember: bool,
    },
    /// The server's key differs from the stored one; the connection was refused.
    HostKeyChanged {
        host: String,
        port: u16,
        presented: String,
        stored: Vec<String>,
    },
    /// Plain FTP is disabled and the server does not offer TLS; retrying sets `allow_insecure`.
    TlsUnavailable {
        profile_id: String,
        host: String,
        port: u16,
        reply: String,
        password: Option<String>,
        remember: bool,
    },
    /// The server's TLS certificate was rejected; connection is refused.
    CertificateInvalid {
        host: String,
        port: u16,
        reason: String,
    },
}

/// Classification of background file operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobKind {
    Copy,
    Move,
    Delete,
    Trash,
    Open,
    Extract,
    Compress,
}

/// Request queued by a background archive extraction that requires a password.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchivePasswordPrompt {
    pub archive: PathBuf,
    pub dest_dir: PathBuf,
    pub policy: ConflictPolicy,
    pub select_target: Option<PathBuf>,
    pub error: Option<String>,
}

/// Completed background job kept briefly for the `secondary` completion pulse and 1s fade.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletedJob {
    pub id: u64,
    pub title: String,
    pub kind: JobKind,
    pub completed_at: Instant,
}

/// Direction of navigation for list entrance transitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NavigationDirection {
    #[default]
    Initial,
    Visit,
    Back,
    Forward,
    Reload,
}

/// Distinguishes direct user modifications from watcher or remote polling updates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EntryChangeOrigin {
    #[default]
    UserAction,
    WatcherOrPoll,
}

/// Status of an active background file operation (owned by guiops-worker).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobStatus {
    pub id: u64,
    pub title: String,
    pub kind: JobKind,
    pub bytes_processed: u64,
    pub bytes_total: u64,
    pub progress_pct: u8,
    pub is_cancelled: bool,
}

impl JobStatus {
    pub fn new(id: u64, title: impl Into<String>, kind: JobKind, bytes_total: u64) -> Self {
        Self {
            id,
            title: title.into(),
            kind,
            bytes_processed: 0,
            bytes_total,
            progress_pct: 0,
            is_cancelled: false,
        }
    }

    pub fn update_progress(&mut self, processed: u64) {
        self.bytes_processed = processed;
        if self.bytes_total > 0 {
            self.progress_pct =
                ((processed as f64 / self.bytes_total as f64) * 100.0).min(100.0) as u8;
        }
    }
}

/// Emitted by [`AppState`] when nothing but the progress of its jobs may have changed.
pub struct JobsProgressed;

/// Kind of preview content (owned by inspect-worker).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewKind {
    Text(String),
    Image(PathBuf),
    Binary {
        name: String,
        size: u64,
    },
    Folder {
        name: String,
        summary: Option<kwati_core::FolderPreviewSummary>,
    },
    Archive(Arc<kwati_core::ArchiveListing>),
    Loading,
    /// The file cannot be read here, with the reason to show.
    Unavailable(String),
}

/// Preview data for the selected file (owned by inspect-worker).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewData {
    pub path: PathBuf,
    pub kind: PreviewKind,
}

/// Connection and health status for network mounts (owned by guinet-worker).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NetworkMountStatus {
    #[default]
    Disconnected,
    Connecting,
    Connected,
    TimedOut,
    MountBusy,
}

/// How long the volume of a folder may take to answer before the window says it is waiting.
const VOLUME_PATIENCE: Duration = MOUNT_INDETERMINATE_DELAY;

/// After a reload, changes in the folder wait this many times as long as it took, so that a folder
/// being written to is read for at most a fifth of the time.
const RELOAD_PAUSE_FACTOR: u32 = 4;

/// The longest such wait: one slow read must not hide for long what changes after it.
const MAX_RELOAD_PAUSE: Duration = Duration::from_secs(5);

const JOB_TICK: Duration = Duration::from_millis(100);

/// The size from which a freed listing, here of about 3 MB, is worth giving back to the system.
const LARGE_LISTING_ENTRIES: usize = 10_000;

/// How a finished directory load updates the browsing position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Arrival {
    Visit,
    Back,
    Forward,
    Reload,
}

/// A navigation that has not arrived yet.
enum PendingNavigation {
    /// The disk was asked about the path the user gave, and no folder is being read. This is not a
    /// navigation when it is an [`Arrival::Reload`]: it is the first read of the startup folder.
    Check(Arrival),
    Read(Location, Arrival),
}

/// Whether a reload of the current folder shows that it is connecting. How it ends always shows.
/// One asked for in both ways is `Shown`, the greater of the two.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum OwedReload {
    /// It only catches up with the watcher, or follows a navigation that was cancelled.
    Quiet,
    Shown,
}

/// What a listing tells about its folder besides the entries.
struct FolderFacts {
    modified: Option<SystemTime>,
    /// As [`Listing::left_out`] tells.
    is_incomplete: bool,
}

/// What the failed read shown in the status bar was for, which decides what clears it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReadFailure {
    /// Cleared by any later read that works.
    OnScreen,
    /// Reading the current folder again in the background says nothing about the folder that
    /// did not open, so that leaves this one shown. So it does for a folder that opened in part.
    Navigation,
}

/// A listing with what the window looks up in it, worked out before it is shown.
#[doc(hidden)]
#[derive(Clone)]
pub struct PreparedListing {
    pub(crate) entries: Arc<Vec<Entry>>,
    pub(crate) index: Arc<HashMap<PathBuf, usize>>,
    pub(crate) groups: Option<Arc<PreparedGroups>>,
}

/// The sections of a grid grouped by `column` on the day `today`.
pub(crate) struct PreparedGroups {
    pub(crate) column: SortColumn,
    pub(crate) today: NaiveDate,
    pub(crate) sections: Vec<EntryGroup>,
}

/// The folder settings that decide the order of a listing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ListingOrder {
    column: SortColumn,
    direction: SortDirection,
    folders_first: bool,
    hidden_last: bool,
    is_grouped: bool,
}

impl ListingOrder {
    fn of(settings: &ResolvedFolderSettings) -> Self {
        Self {
            column: settings.sort_column,
            direction: settings.sort_direction,
            folders_first: settings.folders_first,
            hidden_last: settings.hidden_last,
            is_grouped: settings.view_mode == ViewMode::Grid && settings.group_items,
        }
    }

    fn sort(self, entries: &mut [Entry]) {
        let sort = if self.is_grouped {
            sort_entries_grouped
        } else {
            sort_entries_with
        };
        sort(
            entries,
            self.column,
            self.direction,
            self.folders_first,
            self.hidden_last,
        );
    }

    fn group_by(self) -> Option<SortColumn> {
        self.is_grouped.then_some(self.column)
    }
}

impl PreparedListing {
    /// `group_by` is the column that `entries` are grouped and sorted by, if they are grouped.
    pub fn new(entries: Vec<Entry>, group_by: Option<SortColumn>) -> Self {
        let index = entries
            .iter()
            .enumerate()
            .map(|(ix, entry)| (entry.path.clone(), ix))
            .collect();
        let groups = group_by.map(|column| {
            let today = local_today();
            let sections =
                build_entry_groups_with_date(&entries, column, today, system_time_to_local_date);
            Arc::new(PreparedGroups {
                column,
                today,
                sections,
            })
        });
        Self {
            entries: Arc::new(entries),
            index: Arc::new(index),
            groups,
        }
    }

    fn sorted(self, order: ListingOrder) -> Self {
        let mut entries = Arc::unwrap_or_clone(self.entries);
        order.sort(&mut entries);
        Self::new(entries, order.group_by())
    }

    /// Takes the entries of `shown` when both list the same, so that
    /// [`Self::has_entries_of`] tells it without comparing them.
    fn or_shown(self, shown: &Self) -> Self {
        if *self.entries != *shown.entries {
            return self;
        }
        let groups = self.groups.clone();
        self.free();
        Self {
            groups,
            ..shown.clone()
        }
    }

    fn has_entries_of(&self, shown: &Self) -> bool {
        Arc::ptr_eq(&self.entries, &shown.entries)
    }

    /// Frees the listing on a background thread, because a large one takes long.
    pub(crate) fn free_on(self, background: &BackgroundExecutor) {
        background.spawn(async move { self.free() }).detach();
    }

    fn free(self) {
        let Self {
            entries,
            index,
            groups,
        } = self;
        drop((index, groups));
        // The state and the view each free the listing they showed. Only the last of them has
        // memory to give back.
        let Some(entries) = Arc::into_inner(entries) else {
            return;
        };
        let is_large = entries.len() >= LARGE_LISTING_ENTRIES;
        drop(entries);
        if is_large {
            kwati_core::release_freed_memory();
        }
    }
}

struct Foreground {
    cx: AsyncApp,
    this: WeakEntity<AppState>,
}

struct FolderWatch {
    // Dropping it tells the thread of the watcher to stop, or not to start.
    _stop: std::sync::mpsc::Sender<()>,
    _task: Task<()>,
}

/// Decoded and blurred frame background image with its precomputed theme contrast floors.
#[derive(Clone)]
pub struct LoadedFrameBackground {
    pub path: PathBuf,
    pub image: Arc<RenderImage>,
    pub min_opacity_light: f32,
    pub min_opacity_dark: f32,
}

impl LoadedFrameBackground {
    pub fn min_opacity_for(&self, theme: &Theme) -> f32 {
        if theme.is_dark() {
            self.min_opacity_dark
        } else {
            self.min_opacity_light
        }
    }
}

/// Sort columns supported by the trash browser.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TrashSortColumn {
    Name,
    OriginalLocation,
    #[default]
    DeletedAt,
}

/// Root application state shared across views and background tasks.
pub struct AppState {
    pub current_location: Location,
    pub entries: Arc<Vec<Entry>>,
    entry_index: Arc<HashMap<PathBuf, usize>>,
    entry_groups: Option<Arc<PreparedGroups>>,
    pub selection: Selection,
    /// The end of the last range that `Shift` moves, and the selection revision this holds for.
    /// After any other change of the selection, that end is the anchor.
    selection_cursor: Option<(Location, u64)>,
    pub trash_active: bool,
    pub trash_items: Arc<Vec<TrashItem>>,
    pub trash_selection: HashSet<OsString>,
    pub trash_selection_anchor: Option<OsString>,
    /// The end of a range that `Shift` moves, when it is not the anchor.
    trash_selection_cursor: Option<OsString>,
    pub trash_loading: bool,
    pub trash_revision: u64,
    pub trash_sort_column: TrashSortColumn,
    pub trash_sort_direction: SortDirection,
    pub history: History,
    pub settings: Settings,
    pub settings_warnings: Vec<SettingsWarning>,
    pub frame_background: Option<LoadedFrameBackground>,
    pub frame_background_drops: usize,
    pub icon_config: IconConfig,
    pub icon_resolver: Arc<IconResolver>,
    pub active_jobs: Vec<JobStatus>, // Owned by guiops-worker
    pub completed_jobs: Vec<CompletedJob>,
    pub undo_stack: UndoStack,              // Owned by guiops-worker
    pub preview_state: Option<PreviewData>, // Owned by inspect-worker
    pub search_query: Option<String>,       // Owned by inspect-worker
    pub network_status: NetworkMountStatus, // Owned by guinet-worker
    pub connecting_since: Option<Instant>,
    pub remote: RemoteSessions,
    /// Why the system keychain cannot be used, once that is known.
    keychain_problem: Option<oneshot::Receiver<String>>,
    /// Set when a connection needs an answer; the remote dialogs take it.
    pub remote_prompt: Option<RemotePrompt>,
    pub archive_password_prompt: Option<ArchivePasswordPrompt>,
    /// The profile being connected, while the attempt runs.
    pub connecting: Option<String>,
    pub status_message: Option<String>,
    pub status_revision: u64,
    pub status_is_completion: bool,
    pub listing_revision: u64,
    pub last_arrival: NavigationDirection,
    /// The `listing_revision` of the listing that the last navigation showed.
    pub arrival_revision: u64,
    pub last_change_origin: EntryChangeOrigin,
    pending_change_origin: EntryChangeOrigin,
    pub highlighted_inserts: HashMap<Location, Instant>,
    pub recent_deletions: HashMap<Location, Instant>,
    pub sort_column: SortColumn,
    pub sort_direction: SortDirection,
    pub show_hidden: bool,
    pub folders_first: bool,
    pub hidden_last: bool,
    pub group_items: bool,
    pub view_mode: ViewMode,
    pub panels: PanelLayout,
    pub volume_mounts: Arc<Vec<PathBuf>>,
    volume_mounts_locked: bool,
    volume_queries: VolumeQueries,
    // The volume of the folder it names, as of the last time that folder was read. Answers for
    // no other folder, and may be stale: nothing that deletes may rely on it.
    volume: Option<(PathBuf, VolumeKind)>,
    // The banner is about a folder not known to be on the network, so it must not mention one.
    // Every new status clears this.
    banner_off_network: bool,
    // Read from disk in the background after the first time: see [`Self::places`].
    standard_places: RefCell<Option<Vec<Place>>>,
    pub remote_cache: Arc<RemoteFileCache>,
    remote_stream_server: Arc<OnceLock<Result<RemoteStreamServer, String>>>,
    remote_edit_watchers: HashMap<Location, RemoteEditWatcher>,
    remote_edit_tx: mpsc::UnboundedSender<Location>,
    remote_edit_rx: Option<mpsc::UnboundedReceiver<Location>>,
    remote_edit_debounce: Duration,
    uploading_remote_edits: HashSet<Location>,
    pending_remote_edit_resync: HashSet<Location>,
    remote_opener: Option<RemoteExternalOpener>,
    local_opener: Option<LocalOpener>,
    stream_launcher_override: Option<StreamLauncherResolver>,
    settings_path: Option<PathBuf>,
    icons_path: Option<PathBuf>,
    /// Entries moved away since `MainView`, which can reach the OS clipboard, last took them.
    pub(crate) moved_sources: Vec<Location>,
    foreground: Option<Foreground>,
    pending_navigation: Option<PendingNavigation>,
    // The current location is the path Kwatí was started with, as given: the disk has not said yet
    // which folder that is.
    is_initial_unresolved: bool,
    reconnect_target: Option<Location>,
    connect_generation: u64,
    // Set while the status bar shows a failed read, so a later successful read clears that
    // message and no other.
    read_failure_shown: Option<ReadFailure>,
    // A reload of the current folder was asked for and has not finished. A navigation can take
    // its place, and one that stays in the folder leaves it still to be read again.
    reload_owed: Option<OwedReload>,
    // Set while a reload is being read.
    reload_started: Option<Instant>,
    // The folder changed after that reload started, so it is read again afterwards.
    changed_during_reload: bool,
    // When a change in the folder may next be read, and the task that reads one that is waiting.
    reload_pause_end: Option<Instant>,
    paused_reload: Option<(OwedReload, Task<()>)>,
    // Replacing either task drops, and so cancels, the one it supersedes.
    load_task: Option<Task<()>>,
    // The listing on screen is not yet in the order of `chosen_folder_settings`.
    is_sort_owed: bool,
    // Not the task above, or sorting would cancel a navigation. Never replaced while it runs:
    // a sort that has started cannot be stopped, and holds a copy of the listing until it ends.
    sort_task: Option<Task<()>>,
    trash_task: Option<Task<()>>,
    folder_watchers: FolderWatchers,
    // Set from the moment the watcher of the current folder is asked for, so that a reload while
    // it starts does not ask for another. Dropping it is what stops the watcher.
    folder_watch: Option<FolderWatch>,
    // The folder's own modification time, as of just before it was last listed.
    folder_modified: Option<SystemTime>,
    remote_edit_task: Option<Task<()>>,
    pending_settings_save: Arc<Mutex<Option<(PathBuf, Settings)>>>,
    pending_icons_save: Arc<Mutex<Option<(PathBuf, IconConfig)>>>,
    settings_save_task: Option<Task<()>>,
    icons_save_task: Option<Task<()>>,
    frame_bg_generation: Arc<AtomicU64>,
    frame_bg_requested_path: Option<PathBuf>,
    frame_bg_task: Option<Task<()>>,
}

impl EventEmitter<JobsProgressed> for AppState {}

impl AppState {
    /// Creates an isolated in-memory state suitable for headless tests (no disk config/keyring I/O).
    pub fn new(initial_location: Location) -> Self {
        let settings = Settings::default();
        let resolved = settings.resolve_folder_settings(&initial_location);
        set_active_motion_preference(settings.motion_preference);
        let (remote_edit_tx, remote_edit_rx) = mpsc::unbounded();
        Self {
            history: History::with_initial(initial_location.clone()),
            current_location: initial_location,
            entries: Arc::new(Vec::new()),
            entry_index: Arc::default(),
            entry_groups: None,
            selection: Selection::new(),
            selection_cursor: None,
            trash_active: false,
            trash_items: Arc::new(Vec::new()),
            trash_selection: HashSet::new(),
            trash_selection_anchor: None,
            trash_selection_cursor: None,
            trash_loading: false,
            trash_revision: 0,
            trash_sort_column: TrashSortColumn::DeletedAt,
            trash_sort_direction: SortDirection::Descending,
            settings,
            settings_warnings: Vec::new(),
            frame_background: None,
            frame_background_drops: 0,
            icon_config: IconConfig::default(),
            icon_resolver: Arc::new(IconResolver::new()),
            active_jobs: Vec::new(),
            completed_jobs: Vec::new(),
            undo_stack: UndoStack::new(),
            preview_state: None,
            search_query: None,
            network_status: NetworkMountStatus::Disconnected,
            connecting_since: None,
            remote: RemoteSessions::in_memory(),
            keychain_problem: None,
            remote_prompt: None,
            archive_password_prompt: None,
            connecting: None,
            status_message: None,
            status_revision: 0,
            status_is_completion: false,
            listing_revision: 0,
            last_arrival: NavigationDirection::Initial,
            arrival_revision: 0,
            last_change_origin: EntryChangeOrigin::UserAction,
            pending_change_origin: EntryChangeOrigin::UserAction,
            highlighted_inserts: HashMap::new(),
            recent_deletions: HashMap::new(),
            sort_column: resolved.sort_column,
            sort_direction: resolved.sort_direction,
            show_hidden: resolved.show_hidden,
            folders_first: resolved.folders_first,
            hidden_last: resolved.hidden_last,
            group_items: resolved.group_items,
            view_mode: resolved.view_mode,
            panels: PanelLayout::default(),
            volume_mounts: Arc::new(Vec::new()),
            volume_mounts_locked: false,
            volume_queries: VolumeQueries::default(),
            volume: None,
            banner_off_network: false,
            standard_places: RefCell::new(None),
            remote_cache: Arc::new(RemoteFileCache::new()),
            remote_stream_server: Arc::new(OnceLock::new()),
            remote_edit_watchers: HashMap::new(),
            remote_edit_tx,
            remote_edit_rx: Some(remote_edit_rx),
            remote_edit_debounce: Duration::from_millis(500),
            uploading_remote_edits: HashSet::new(),
            pending_remote_edit_resync: HashSet::new(),
            remote_opener: None,
            local_opener: None,
            moved_sources: Vec::new(),
            stream_launcher_override: None,
            settings_path: None,
            icons_path: None,
            foreground: None,
            pending_navigation: None,
            is_initial_unresolved: false,
            reconnect_target: None,
            connect_generation: 0,
            read_failure_shown: None,
            reload_owed: None,
            reload_started: None,
            changed_during_reload: false,
            reload_pause_end: None,
            paused_reload: None,
            load_task: None,
            is_sort_owed: false,
            sort_task: None,
            trash_task: None,
            folder_watchers: FolderWatchers::default(),
            folder_watch: None,
            folder_modified: None,
            remote_edit_task: None,
            pending_settings_save: Arc::new(Mutex::new(None)),
            pending_icons_save: Arc::new(Mutex::new(None)),
            settings_save_task: None,
            icons_save_task: None,
            frame_bg_generation: Arc::new(AtomicU64::new(0)),
            frame_bg_requested_path: None,
            frame_bg_task: None,
        }
    }

    /// Creates state backed by the user's native settings, profiles, known hosts, and keyring.
    pub fn load_native(initial_location: Location) -> Self {
        let mut state = Self::new(initial_location);
        state.volume_queries = VolumeQueries::on_own_threads();
        if let Some(path) = settings_path() {
            state.settings_path = Some(path.clone());
            match Settings::load_from(&path) {
                Ok((settings, warnings)) => {
                    state.apply_loaded_settings(settings, warnings);
                }
                Err(err) => {
                    state.status_message = Some(format!("Cannot load settings: {err}"));
                }
            }
        }
        if let Some(path) = default_icons_path() {
            state.icons_path = Some(path.clone());
            match IconConfig::load_from(&path) {
                Ok(icon_config) => {
                    state.icon_config = icon_config;
                }
                Err(err) if state.status_message.is_none() => {
                    state.status_message = Some(format!("Cannot load icon preferences: {err}"));
                }
                Err(_) => {}
            }
        }
        let (remote, problem, keychain_problem) = RemoteSessions::load_native();
        state.remote = remote;
        state.keychain_problem = Some(keychain_problem);
        if state.status_message.is_none() {
            state.status_message = problem;
        }
        if let Some(problem) = &state.status_message {
            log::error!("{problem}");
        }
        state
    }

    fn apply_loaded_settings(&mut self, settings: Settings, warnings: Vec<SettingsWarning>) {
        let resolved = settings.resolve_folder_settings(&self.current_location);
        self.show_hidden = resolved.show_hidden;
        self.folders_first = resolved.folders_first;
        self.hidden_last = resolved.hidden_last;
        self.group_items = resolved.group_items;
        self.sort_column = resolved.sort_column;
        self.sort_direction = resolved.sort_direction;
        self.view_mode = resolved.view_mode;
        self.panels.sidebar_open = settings.show_sidebar;
        set_active_motion_preference(settings.motion_preference);
        self.settings = settings;
        self.settings_warnings = warnings;
        self.frame_bg_requested_path = None;
        if let Some(fg) = &self.foreground {
            let this = fg.this.clone();
            let async_cx = fg.cx.clone();
            async_cx
                .spawn(async move |cx| {
                    let _ = this.update(cx, |state, cx| state.sync_frame_background(None, cx));
                })
                .detach();
        }
    }

    /// Associates a settings file path without touching disk (for tests or deferred saves).
    pub fn with_settings_path(mut self, path: Option<PathBuf>) -> Self {
        self.settings_path = path;
        self
    }

    /// Returns the configured settings persistence path, if any (`None` in isolated test mode).
    pub fn settings_path(&self) -> Option<&Path> {
        self.settings_path.as_deref()
    }

    /// Updates the settings persistence path (`None` disables writing to disk).
    pub fn set_settings_path(&mut self, path: Option<PathBuf>) {
        self.settings_path = path;
    }

    /// Loads settings from `path` and stores `path` as the persistence target.
    pub fn load_settings_from(&mut self, path: &Path) -> Result<Vec<SettingsWarning>, String> {
        let (settings, warnings) =
            Settings::load_from(path).map_err(|err| format!("Cannot load settings: {err}"))?;
        self.apply_loaded_settings(settings, warnings.clone());
        self.settings_path = Some(path.to_path_buf());
        Ok(warnings)
    }

    /// Saves the current `settings` to `settings_path` if one is configured.
    pub fn save_settings(&self) -> Result<(), String> {
        let Some(path) = &self.settings_path else {
            return Ok(());
        };
        self.settings
            .save_to(path)
            .map_err(|err| format!("Cannot save settings: {err}"))
    }

    /// Applies `f` to a copy of `settings`, persists if `settings_path` is set, and commits on success.
    /// When attached to the UI, disk writes are coalesced onto `background_executor`.
    pub fn update_settings(
        &mut self,
        f: impl FnOnce(&mut Settings) -> Result<(), String>,
    ) -> Result<(), String> {
        let mut next = self.settings.clone();
        f(&mut next)?;
        if let Some(path) = self.settings_path.clone() {
            if self.foreground.is_some() {
                set_active_motion_preference(next.motion_preference);
                self.settings = next.clone();
                *self
                    .pending_settings_save
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some((path, next));
                self.ensure_settings_save_task();
                return Ok(());
            }
            next.save_to(&path)
                .map_err(|err| format!("Cannot save settings: {err}"))?;
        }
        set_active_motion_preference(next.motion_preference);
        self.settings = next;
        Ok(())
    }

    fn ensure_settings_save_task(&mut self) {
        if self.settings_save_task.is_some() {
            return;
        }
        let Some(foreground) = &self.foreground else {
            return;
        };
        let this = foreground.this.clone();
        let background = foreground.cx.background_executor().clone();
        let pending = Arc::clone(&self.pending_settings_save);
        self.settings_save_task = Some(foreground.cx.spawn(async move |cx| loop {
            let next = pending.lock().unwrap_or_else(|e| e.into_inner()).take();
            let Some((path, snapshot)) = next else {
                let keep_going = this
                    .update(cx, |state, _| {
                        let has_more = state
                            .pending_settings_save
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .is_some();
                        if !has_more {
                            state.settings_save_task = None;
                        }
                        has_more
                    })
                    .unwrap_or(false);
                if keep_going {
                    continue;
                }
                break;
            };
            let res = background
                .spawn(async move { snapshot.save_to(&path) })
                .await;
            if let Err(err) = res {
                let _ = this.update(cx, |state, cx| {
                    state.set_error(format!("Cannot save settings: {err}"));
                    cx.notify();
                });
            }
        }));
    }

    /// Resets the options (see [`Settings::reset_options`]) and persists them if `settings_path`
    /// is configured.
    pub fn reset_settings(&mut self) -> Result<(), String> {
        self.update_settings(|settings| {
            settings.reset_options();
            Ok(())
        })?;
        let resolved = self.chosen_folder_settings();
        if self.show_hidden != resolved.show_hidden {
            self.show_hidden = resolved.show_hidden;
            self.reload_entries();
        } else {
            self.re_sort_entries();
        }
        self.panels.sidebar_open = self.settings.show_sidebar;
        self.settings_warnings.clear();
        self.frame_bg_requested_path = None;
        if let Some(fg) = &self.foreground {
            let this = fg.this.clone();
            let async_cx = fg.cx.clone();
            async_cx
                .spawn(async move |cx| {
                    let _ = this.update(cx, |state, cx| state.sync_frame_background(None, cx));
                })
                .detach();
        }
        Ok(())
    }

    /// Associates an `icons.toml` file path without touching disk (for tests).
    pub fn with_icons_path(mut self, path: Option<PathBuf>) -> Self {
        self.icons_path = path;
        self
    }

    /// Associates a custom [`IconResolver`] (for tests with temporary icon theme directories).
    pub fn with_icon_resolver(mut self, resolver: Arc<IconResolver>) -> Self {
        self.icon_resolver = resolver;
        self
    }

    /// Returns the configured `icons.toml` persistence path, if any.
    pub fn icons_path(&self) -> Option<&Path> {
        self.icons_path.as_deref()
    }

    /// Updates `icons_path` (`None` disables writing `icons.toml` to disk).
    pub fn set_icons_path(&mut self, path: Option<PathBuf>) {
        self.icons_path = path;
    }

    /// Loads icon preferences and presets from `path` and sets it as the persistence target.
    pub fn load_icons_from(&mut self, path: &Path) -> Result<(), String> {
        let config = IconConfig::load_from(path)
            .map_err(|err| format!("Cannot load icon preferences: {err}"))?;
        self.icon_config = config;
        self.icons_path = Some(path.to_path_buf());
        self.icon_resolver.clear_cache();
        Ok(())
    }

    /// Applies `f` to a copy of `icon_config`, persists if `icons_path` is set, and commits.
    /// When attached to the UI, disk writes are coalesced onto `background_executor`.
    pub fn update_icon_config(
        &mut self,
        f: impl FnOnce(&mut IconConfig) -> Result<(), String>,
    ) -> Result<(), String> {
        let mut next = self.icon_config.clone();
        f(&mut next)?;
        if let Some(path) = self.icons_path.clone() {
            if self.foreground.is_some() {
                self.icon_config = next.clone();
                self.icon_resolver.clear_cache();
                *self
                    .pending_icons_save
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some((path, next));
                self.ensure_icons_save_task();
                return Ok(());
            }
            next.save_to(&path)
                .map_err(|err| format!("Cannot save icon preferences: {err}"))?;
        }
        self.icon_config = next;
        self.icon_resolver.clear_cache();
        Ok(())
    }

    fn ensure_icons_save_task(&mut self) {
        if self.icons_save_task.is_some() {
            return;
        }
        let Some(foreground) = &self.foreground else {
            return;
        };
        let this = foreground.this.clone();
        let background = foreground.cx.background_executor().clone();
        let pending = Arc::clone(&self.pending_icons_save);
        self.icons_save_task = Some(foreground.cx.spawn(async move |cx| loop {
            let next = pending.lock().unwrap_or_else(|e| e.into_inner()).take();
            let Some((path, snapshot)) = next else {
                let keep_going = this
                    .update(cx, |state, _| {
                        let has_more = state
                            .pending_icons_save
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .is_some();
                        if !has_more {
                            state.icons_save_task = None;
                        }
                        has_more
                    })
                    .unwrap_or(false);
                if keep_going {
                    continue;
                }
                break;
            };
            let res = background
                .spawn(async move { snapshot.save_to(&path) })
                .await;
            if let Err(err) = res {
                let _ = this.update(cx, |state, cx| {
                    state.set_error(format!("Cannot save icon preferences: {err}"));
                    cx.notify();
                });
            }
        }));
    }

    pub fn set_icon_base(&mut self, source: IconSource) -> Result<(), String> {
        self.update_icon_config(|cfg| {
            cfg.active.base = source;
            Ok(())
        })
    }

    pub fn set_icon_group_override(
        &mut self,
        group: IconGroup,
        source: Option<IconSource>,
    ) -> Result<(), String> {
        self.update_icon_config(|cfg| {
            cfg.active.set_group_override(group, source);
            Ok(())
        })
    }

    pub fn set_icon_type_override(
        &mut self,
        type_key: &str,
        source: Option<IconSource>,
    ) -> Result<(), String> {
        self.update_icon_config(|cfg| {
            cfg.active.set_type_override(type_key, source);
            Ok(())
        })
    }

    pub fn set_icon_base_color(&mut self, color: Option<IconColor>) -> Result<(), String> {
        self.update_icon_config(|cfg| {
            cfg.active.set_base_color(color);
            Ok(())
        })
    }

    pub fn set_icon_group_color_override(
        &mut self,
        group: IconGroup,
        color: Option<IconColor>,
    ) -> Result<(), String> {
        self.update_icon_config(|cfg| {
            cfg.active.set_group_color_override(group, color);
            Ok(())
        })
    }

    pub fn set_icon_type_color_override(
        &mut self,
        type_key: &str,
        color: Option<IconColor>,
    ) -> Result<(), String> {
        self.update_icon_config(|cfg| {
            cfg.active.set_type_color_override(type_key, color);
            Ok(())
        })
    }

    pub fn save_icon_preset(&mut self, name: impl Into<String>) -> Result<(), String> {
        self.update_icon_config(|cfg| cfg.save_preset(name))
    }

    pub fn apply_icon_preset(&mut self, name: &str) -> Result<(), String> {
        self.update_icon_config(|cfg| cfg.apply_preset(name))
    }

    pub fn rename_icon_preset(
        &mut self,
        old_name: &str,
        new_name: impl Into<String>,
    ) -> Result<(), String> {
        self.update_icon_config(|cfg| cfg.rename_preset(old_name, new_name))
    }

    pub fn delete_icon_preset(&mut self, name: &str) -> Result<bool, String> {
        let mut deleted = false;
        self.update_icon_config(|cfg| {
            deleted = cfg.delete_preset(name);
            Ok(())
        })?;
        Ok(deleted)
    }

    pub fn reset_icon_preferences(&mut self) -> Result<(), String> {
        self.update_icon_config(|cfg| {
            cfg.reset_active();
            Ok(())
        })
    }

    /// Returns the configured listing timeout for local/mounted directories.
    pub fn list_timeout(&self) -> Duration {
        Duration::from_secs(u64::from(self.settings.list_timeout_secs.max(1)))
    }

    pub fn set_list_timeout_secs(&mut self, secs: u32) -> Result<(), String> {
        if secs == 0 {
            return Err("List timeout must be at least 1 second.".into());
        }
        self.update_settings(|s| {
            s.list_timeout_secs = secs;
            Ok(())
        })
    }

    pub fn set_remote_poll(&mut self, enabled: bool, interval_secs: u32) -> Result<(), String> {
        self.update_settings(|s| {
            s.set_remote_poll_interval_secs(interval_secs)
                .map_err(str::to_owned)?;
            s.remote_poll_enabled = enabled;
            Ok(())
        })
    }

    pub fn set_remote_search_limits(&mut self, depth: u32, parallel: u32) -> Result<(), String> {
        if depth == 0 || parallel == 0 {
            return Err("Remote search depth and parallelism must be at least 1.".into());
        }
        self.update_settings(|s| {
            s.remote_search_depth = depth;
            s.remote_search_parallel = parallel;
            Ok(())
        })
    }

    pub fn places(&self) -> Vec<PlaceEntry> {
        if self.settings.places.is_some() {
            return self.settings.resolved_places();
        }
        let mut standard = self.standard_places.borrow_mut();
        let standard = standard.get_or_insert_with(standard_places);
        default_place_entries_with(standard, &self.settings.bookmarks)
    }

    /// Takes the standard folders found on disk now, returning whether the places changed.
    pub(crate) fn set_standard_places(&mut self, standard: Vec<Place>) -> bool {
        let shown = self.places();
        self.standard_places.replace(Some(standard));
        self.places() != shown
    }

    /// Changes the places the user sees: an index into them must not be applied to the default
    /// places read again from disk.
    fn update_places(
        &mut self,
        change: impl FnOnce(&mut Settings) -> Result<(), String>,
    ) -> Result<(), String> {
        let shown = self.places();
        self.update_settings(|settings| {
            settings.places.get_or_insert(shown);
            change(settings)
        })
    }

    pub fn is_place_pinned(&self, path: &Path) -> bool {
        self.places()
            .iter()
            .any(|entry| entry.path().is_some_and(|p| p == path))
    }

    pub fn add_place(&mut self, name: impl Into<String>, path: PathBuf) -> Result<(), String> {
        let name = name.into();
        if name.trim().is_empty() {
            return Err("Place name cannot be empty.".into());
        }
        self.update_places(|s| {
            s.add_place(name, path);
            Ok(())
        })
    }

    pub fn rename_place(&mut self, index: usize, name: impl Into<String>) -> Result<(), String> {
        let name = name.into();
        if name.trim().is_empty() {
            return Err("Place name cannot be empty.".into());
        }
        self.update_places(|s| {
            if s.rename_place(index, name) {
                Ok(())
            } else {
                Err("Place cannot be renamed.".into())
            }
        })
    }

    pub fn remove_place(&mut self, index: usize) -> Result<PlaceEntry, String> {
        let mut removed = None;
        self.update_places(|s| {
            removed = Some(s.remove_place(index).map_err(str::to_string)?);
            Ok(())
        })?;
        Ok(removed.expect("checked above"))
    }

    pub fn reorder_places(&mut self, from: usize, to: usize) -> Result<(), String> {
        self.update_places(|s| {
            if s.reorder_places(from, to) {
                Ok(())
            } else {
                Err("Place index out of range.".into())
            }
        })
    }

    /// Returns `true` while a frame background decode/blur job is running on the thumbnail pool.
    pub fn is_frame_background_loading(&self) -> bool {
        self.frame_bg_task.is_some()
    }

    /// Minimum `bg` overlay opacity required to keep frame contrast compliant in `theme`.
    pub fn min_frame_overlay_opacity(&self, theme: &Theme) -> f32 {
        self.frame_background
            .as_ref()
            .map_or(1.0, |bg| bg.min_opacity_for(theme))
    }

    /// Effective `bg` overlay opacity for `theme`, never below the computed contrast floor.
    pub fn effective_frame_overlay_opacity(&self, theme: &Theme) -> f32 {
        self.settings
            .effective_background_image_opacity(self.min_frame_overlay_opacity(theme))
    }

    /// Active warning for the frame background image or opacity option, if any.
    pub fn frame_background_warning(&self) -> Option<&SettingsWarning> {
        self.settings_warnings
            .iter()
            .find(|w| w.key == "background_image" || w.key == "background_image_opacity")
    }

    fn clear_frame_background_image(&mut self, window: Option<&mut Window>, cx: &mut App) {
        if let Some(old) = self.frame_background.take() {
            cx.drop_image(old.image, window);
            self.frame_background_drops = self.frame_background_drops.saturating_add(1);
        }
    }

    fn clear_frame_background_warnings(&mut self, include_opacity: bool) {
        let mut cleared_messages = Vec::new();
        self.settings_warnings.retain(|w| {
            let is_bg = w.key == "background_image"
                || (include_opacity && w.key == "background_image_opacity");
            if is_bg {
                cleared_messages.push(w.message.clone());
            }
            !is_bg
        });
        if let Some(active) = &self.status_message {
            if cleared_messages.iter().any(|m| m == active) {
                self.clear_status();
            }
        }
    }

    fn record_frame_background_warning(&mut self, message: String) {
        self.settings_warnings
            .retain(|w| w.key != "background_image");
        self.settings_warnings.push(SettingsWarning {
            key: "background_image",
            message: message.clone(),
        });
        self.set_error(message);
    }

    /// Synchronizes the decoded/blurred frame background texture with `settings.background_image`.
    /// Heavy decoding and blurring run exclusively on `global_thumbnail_pool()`.
    pub fn sync_frame_background(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        let Some(target_path) = (!self.settings.window_transparency)
            .then(|| self.settings.background_image.clone())
            .flatten()
        else {
            if self.frame_bg_task.is_some()
                || self.frame_background.is_some()
                || self.frame_bg_requested_path.is_some()
            {
                self.frame_bg_generation.fetch_add(1, Ordering::Relaxed);
                self.frame_bg_task = None;
                self.frame_bg_requested_path = None;
                self.clear_frame_background_image(window, cx);
                cx.notify();
            }
            return;
        };

        if self.frame_bg_requested_path.as_ref() == Some(&target_path) {
            return;
        }

        self.frame_bg_requested_path = Some(target_path.clone());
        self.clear_frame_background_image(window, cx);
        self.clear_frame_background_warnings(false);

        let generation = self.frame_bg_generation.fetch_add(1, Ordering::Relaxed) + 1;
        let gen_counter = Arc::clone(&self.frame_bg_generation);
        let decode_path = target_path.clone();

        self.frame_bg_task = Some(cx.spawn(async move |this, cx| {
            let rx =
                global_thumbnail_pool().submit_value(Some((gen_counter, generation)), move || {
                    match generate_frame_background(
                        &decode_path,
                        FRAME_IMAGE_MAX_PX,
                        FRAME_IMAGE_BLUR_SIGMA,
                    ) {
                        Ok(rgba) => {
                            let min_opacity_light =
                                Theme::light().min_frame_overlay_opacity_for_image(&rgba);
                            let min_opacity_dark =
                                Theme::dark().min_frame_overlay_opacity_for_image(&rgba);
                            let image = render_image_from_rgba(rgba);
                            Ok(LoadedFrameBackground {
                                path: decode_path,
                                image,
                                min_opacity_light,
                                min_opacity_dark,
                            })
                        }
                        Err(err) => Err(format_frame_image_error(&decode_path, &err)),
                    }
                });
            let received = rx.await;

            let _ = this.update(cx, |state, cx| {
                if state.frame_bg_generation.load(Ordering::Relaxed) != generation {
                    if let Ok(Some(Ok(stale))) = received {
                        cx.drop_image(stale.image, None);
                        state.frame_background_drops =
                            state.frame_background_drops.saturating_add(1);
                    }
                    return;
                }
                state.frame_bg_task = None;
                match received {
                    Ok(Some(Ok(loaded))) => {
                        state.clear_frame_background_image(None, cx);
                        state.frame_background = Some(loaded);
                        state.clear_frame_background_warnings(false);
                    }
                    Ok(Some(Err(warning))) => {
                        state.clear_frame_background_image(None, cx);
                        state.record_frame_background_warning(warning);
                    }
                    Ok(None) | Err(_) => {
                        state.clear_frame_background_image(None, cx);
                        state.record_frame_background_warning(format_frame_image_unavailable(
                            &target_path,
                        ));
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Updates and persists `settings.background_image`, reloading or dropping the texture.
    pub fn set_background_image(
        &mut self,
        path: Option<PathBuf>,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let clear_opacity = path.is_none();
        self.update_settings(|s| {
            s.set_background_image(path);
            if clear_opacity {
                s.background_image_opacity = None;
            }
            Ok(())
        })?;
        self.frame_bg_requested_path = None;
        self.clear_frame_background_warnings(clear_opacity);
        self.sync_frame_background(window, cx);
        cx.notify();
        Ok(())
    }

    /// Updates and persists `settings.background_image_opacity`, clamped above the contrast floor.
    pub fn set_background_image_opacity(
        &mut self,
        opacity: Option<f32>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let min_safe = self.min_frame_overlay_opacity(theme);
        self.update_settings(|s| {
            s.set_background_image_opacity(opacity, min_safe)
                .map_err(str::to_owned)
        })?;
        self.settings_warnings
            .retain(|w| w.key != "background_image_opacity");
        cx.notify();
        Ok(())
    }

    /// Updates and persists `settings.window_transparency`.
    pub fn set_window_transparency(
        &mut self,
        enabled: bool,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.update_settings(|s| {
            s.window_transparency = enabled;
            Ok(())
        })?;
        self.settings_warnings
            .retain(|w| w.key != "window_transparency");
        self.sync_frame_background(window, cx);
        cx.notify();
        Ok(())
    }

    /// Updates and persists `settings.window_transparency_opacity`.
    pub fn set_window_transparency_opacity(
        &mut self,
        opacity: Option<f32>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.update_settings(|s| {
            s.set_window_transparency_opacity(opacity)
                .map_err(str::to_owned)
        })?;
        self.settings_warnings
            .retain(|w| w.key != "window_transparency_opacity");
        cx.notify();
        Ok(())
    }

    /// Updates and persists `settings.window_sheet_transparency`.
    pub fn set_window_sheet_transparency(
        &mut self,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.update_settings(|s| {
            s.window_sheet_transparency = enabled;
            Ok(())
        })?;
        self.settings_warnings
            .retain(|w| w.key != "window_sheet_transparency");
        cx.notify();
        Ok(())
    }

    /// Updates and persists `settings.window_sheet_transparency_opacity`.
    pub fn set_window_sheet_transparency_opacity(
        &mut self,
        opacity: Option<f32>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.update_settings(|s| {
            s.set_window_sheet_transparency_opacity(opacity)
                .map_err(str::to_owned)
        })?;
        self.settings_warnings
            .retain(|w| w.key != "window_sheet_transparency_opacity");
        cx.notify();
        Ok(())
    }

    /// Moves directory reads to the background executor and refreshes the listing when the
    /// current directory changes on disk. Without this call every read runs inline, which is
    /// what headless tests rely on.
    pub fn attach(&mut self, cx: &mut Context<Self>) {
        self.foreground = Some(Foreground {
            cx: cx.to_async(),
            this: cx.weak_entity(),
        });
        if let Some(mut rx) = self.remote_edit_rx.take() {
            let this = cx.weak_entity();
            self.remote_edit_task = Some(cx.spawn(async move |_, cx| {
                while let Some(location) = rx.next().await {
                    let updated = this.update(cx, |state, cx| {
                        sync_remote_edit(state, location);
                        cx.notify();
                    });
                    if updated.is_err() {
                        break;
                    }
                }
            }));
        }
        if let Some(problem) = self.keychain_problem.take() {
            cx.spawn(async move |this, cx| {
                let Ok(problem) = problem.await else {
                    return;
                };
                log::error!("{problem}");
                let _ = this.update(cx, |state, cx| {
                    if state.status_message.is_none() {
                        state.status_message = Some(problem);
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        self.sync_frame_background(None, cx);
    }

    pub(crate) fn stream_server_cell(&self) -> Arc<OnceLock<Result<RemoteStreamServer, String>>> {
        Arc::clone(&self.remote_stream_server)
    }

    pub(crate) fn remote_opener(&self) -> RemoteExternalOpener {
        self.remote_opener
            .clone()
            .unwrap_or_else(|| Arc::new(default_remote_opener))
    }

    pub(crate) fn local_opener(&self) -> LocalOpener {
        self.local_opener
            .clone()
            .unwrap_or_else(|| Arc::new(open_with_system))
    }

    pub(crate) fn has_local_opener_override(&self) -> bool {
        self.local_opener.is_some()
    }

    pub(crate) fn stream_launcher_override(&self) -> Option<StreamLauncherResolver> {
        self.stream_launcher_override.clone()
    }

    pub(crate) fn remote_edit_sender(&self) -> mpsc::UnboundedSender<Location> {
        self.remote_edit_tx.clone()
    }

    pub(crate) fn remote_edit_debounce(&self) -> Duration {
        self.remote_edit_debounce
    }

    pub(crate) fn has_remote_edit_watcher(&self, location: &Location) -> bool {
        self.remote_edit_watchers.contains_key(location)
    }

    pub(crate) fn insert_remote_edit_watcher(
        &mut self,
        location: Location,
        watcher: RemoteEditWatcher,
    ) {
        self.remote_edit_watchers.insert(location, watcher);
    }

    pub(crate) fn begin_remote_edit_upload(&mut self, location: &Location) -> bool {
        if self.uploading_remote_edits.contains(location) {
            self.pending_remote_edit_resync.insert(location.clone());
            return false;
        }
        self.uploading_remote_edits.insert(location.clone());
        true
    }

    pub(crate) fn finish_remote_edit_upload(&mut self, location: &Location) -> bool {
        self.uploading_remote_edits.remove(location);
        self.pending_remote_edit_resync.remove(location)
    }

    #[doc(hidden)]
    pub fn set_remote_opener_for_test(&mut self, opener: RemoteExternalOpener) {
        self.remote_opener = Some(opener);
    }

    #[doc(hidden)]
    pub fn set_local_opener_for_test(&mut self, opener: LocalOpener) {
        self.local_opener = Some(opener);
    }

    #[doc(hidden)]
    pub fn set_stream_launcher_for_test(&mut self, resolver: StreamLauncherResolver) {
        self.stream_launcher_override = Some(resolver);
    }

    #[doc(hidden)]
    pub fn set_remote_edit_debounce_for_test(&mut self, debounce: Duration) {
        self.remote_edit_debounce = debounce;
    }

    /// Updates cached local volume mount points from a background refresh unless locked by tests.
    pub fn set_volume_mounts(&mut self, mounts: Vec<PathBuf>) {
        if self.volume_mounts_locked {
            return;
        }
        if *self.volume_mounts != mounts {
            self.volume_mounts = Arc::new(mounts);
        }
    }

    /// Returns cached local volume mount points used for same- vs cross-volume drop decisions.
    pub fn volume_mounts(&self) -> &[PathBuf] {
        &self.volume_mounts
    }

    #[doc(hidden)]
    pub fn set_volume_mounts_for_test(&mut self, mounts: Vec<PathBuf>) {
        self.volume_mounts_locked = true;
        self.volume_mounts = Arc::new(mounts);
    }

    pub(crate) fn volume_queries(&self) -> VolumeQueries {
        self.volume_queries.clone()
    }

    #[doc(hidden)]
    pub fn set_volume_query_for_test(&mut self, query: VolumeKindQuery) {
        self.volume_queries = VolumeQueries::with_kind(query);
    }

    #[doc(hidden)]
    pub fn set_watcher_factory_for_test(&mut self, create: WatcherFactory) {
        self.folder_watchers = FolderWatchers::with_factory(create);
    }

    #[doc(hidden)]
    pub fn set_watcher_release_timeout_for_test(&mut self, timeout: Duration) {
        self.folder_watchers.release_timeout = timeout;
    }

    pub(crate) fn folder_watchers(&self) -> FolderWatchers {
        self.folder_watchers.clone()
    }

    /// Makes the mount table name `mount` as a network mount. Call it after
    /// [`Self::set_volume_query_for_test`].
    #[doc(hidden)]
    pub fn name_network_mount_for_test(&mut self, mount: PathBuf) {
        self.volume_queries.name_network_mount(mount);
    }

    /// Leaves the folders unwatched. A watcher may report the files a test created just before,
    /// and the reload that follows asks for the volume once more.
    #[doc(hidden)]
    pub fn never_watch_for_test(&mut self) {
        self.set_watcher_factory_for_test(Arc::new(|_, _, _| None));
    }

    /// The volume of the current folder, or `None` until it was found. Never asks the disk.
    pub fn current_volume_kind(&self) -> Option<VolumeKind> {
        let Location::Local(current) = &self.current_location else {
            return None;
        };
        let (path, kind) = self.volume.as_ref()?;
        (path == current).then_some(*kind)
    }

    /// Whether what the banner reports is known to be on the network: by its name or by the last
    /// answer of its volume. A folder that is only slow is not.
    pub fn is_banner_about_network(&self) -> bool {
        let is_connecting =
            self.network_status == NetworkMountStatus::Connecting && self.connecting.is_some();
        !self.banner_off_network || is_connecting
    }

    /// Returns a reference to the first currently selected entry, if any.
    pub fn selected_entry(&self) -> Option<&Entry> {
        let ix = self.selected_index()?;
        self.entries.get(ix)
    }

    /// Reloads the entries of the current location using current sort and hidden options,
    /// preserving selection by `Location`.
    pub fn reload_entries(&mut self) {
        if self.trash_active {
            self.reload_trash();
            return;
        }
        // Asking for a reload also dismisses the report of a failed navigation, once it works.
        if self.read_failure_shown.is_some() {
            self.read_failure_shown = Some(ReadFailure::OnScreen);
        }
        self.pending_change_origin = EntryChangeOrigin::UserAction;
        self.reload_owed = Some(OwedReload::Shown);
        self.begin_load(self.current_location.clone(), Arrival::Reload);
    }

    /// Reads the folder that Kwatí was started with for the first time. Its path may be a file, or
    /// have `..`, which only the disk can resolve.
    pub fn open_initial_folder(&mut self) {
        self.is_initial_unresolved = true;
        self.reload_entries();
    }

    /// Reloads from a filesystem watcher or background remote poll (no accent insert flash).
    /// While a navigation is pending the reload waits, and runs only if that navigation does
    /// not leave the current folder. A change during a reload is read after it, and changes that
    /// follow one another are read together, after a pause.
    pub fn reload_entries_from_background(&mut self) {
        if self.pending_navigation.is_none() {
            if let Some(foreground) = &self.foreground {
                let now = foreground.cx.background_executor().now();
                match self.reload_started {
                    // One that takes longer than a listing may is replaced.
                    Some(started) if now < started + self.list_timeout() => {
                        self.changed_during_reload = true;
                        return;
                    }
                    Some(_) => {}
                    None => {
                        if let Some(end) = self.reload_pause_end.filter(|end| now < *end) {
                            self.reload_after_pause(end - now);
                            return;
                        }
                    }
                }
            }
        }
        self.reload_from_background(OwedReload::Shown);
    }

    fn reload_after_pause(&mut self, pause: Duration) {
        let (Some(foreground), None) = (&self.foreground, &self.paused_reload) else {
            return;
        };
        let this = foreground.this.clone();
        let timer = foreground.cx.background_executor().timer(pause);
        let task = foreground.cx.spawn(async move |cx| {
            timer.await;
            this.update(cx, |state, cx| {
                let status = state.network_status;
                if let Some((reload, _)) = state.paused_reload.take() {
                    state.run_owed_reload(reload);
                }
                if state.network_status != status {
                    cx.notify();
                }
            })
            .ok();
        });
        self.paused_reload = Some((OwedReload::Shown, task));
    }

    /// Starts the pause after a reload that ended at `now`, and has the folder read again if it
    /// changed meanwhile.
    fn end_reload(&mut self, started: Instant, now: Instant) {
        let took = now.saturating_duration_since(started);
        self.reload_pause_end = Some(now + (took * RELOAD_PAUSE_FACTOR).min(MAX_RELOAD_PAUSE));
        if std::mem::take(&mut self.changed_during_reload) {
            self.reload_entries_from_background();
        }
    }

    /// Forgets every reload of the current folder that did not end, except one being read.
    fn forget_reloads(&mut self) {
        self.reload_owed = None;
        self.changed_during_reload = false;
        self.paused_reload = None;
    }

    fn reload_from_background(&mut self, reload: OwedReload) {
        self.reload_owed = self.reload_owed.max(Some(reload));
        if self.pending_navigation.is_some() {
            return;
        }
        self.pending_change_origin = EntryChangeOrigin::WatcherOrPoll;
        self.begin_load(self.current_location.clone(), Arrival::Reload);
    }

    /// Refreshes the current listing (alias for [`Self::reload_entries`]).
    pub fn refresh_current(&mut self) {
        self.reload_entries();
    }

    /// Opens the in-app trash browser and starts loading trashed items.
    pub fn open_trash(&mut self) {
        // `exit_trash` reads the folder again.
        self.forget_reloads();
        self.cancel_load();
        self.is_sort_owed = false;
        self.trash_active = true;
        self.clear_trash_selection();
        self.preview_state = None;
        self.reload_trash();
    }

    /// Leaves the trash browser and refreshes the underlying folder listing.
    pub fn exit_trash(&mut self) {
        if !self.trash_active {
            return;
        }
        self.trash_active = false;
        self.trash_task = None;
        self.trash_loading = false;
        self.clear_trash_selection();
        // Opening the trash may have cancelled a sort, and reading the folder may fail.
        self.arrange_as_chosen();
        self.reload_entries();
    }

    /// Reloads the system trash items (on the background executor when attached).
    pub fn reload_trash(&mut self) {
        let Some(foreground) = &self.foreground else {
            self.finish_trash_load(list_trash());
            return;
        };
        self.trash_loading = true;
        let this = foreground.this.clone();
        let background = foreground.cx.background_executor().clone();
        self.trash_task = Some(foreground.cx.spawn(async move |cx| {
            let result = background.spawn(async move { list_trash() }).await;
            this.update(cx, |state, cx| {
                state.finish_trash_load(result);
                cx.notify();
            })
            .ok();
        }));
    }

    fn finish_trash_load(&mut self, result: io::Result<Vec<TrashItem>>) {
        self.trash_loading = false;
        match result {
            Ok(mut items) => {
                sort_trash_items(
                    &mut items,
                    self.trash_sort_column,
                    self.trash_sort_direction,
                );
                self.set_trash_items(items);
                if self.read_failure_shown.is_some() {
                    self.clear_status();
                }
            }
            Err(err) => {
                self.set_error(format!("Cannot list trash: {err}"));
                self.read_failure_shown = Some(ReadFailure::OnScreen);
            }
        }
    }

    /// Replaces the listed trash items while preserving selection by `TrashItem::id`. An end of
    /// the range that left goes to the nearest item still selected.
    pub fn set_trash_items(&mut self, items: Vec<TrashItem>) {
        self.trash_revision = self.trash_revision.wrapping_add(1);
        let valid_ids: HashSet<OsString> = items.iter().map(|i| i.id.clone()).collect();
        self.trash_selection.retain(|id| valid_ids.contains(id));
        let still_listed = |end: OsString| {
            if valid_ids.contains(&end) {
                return Some(end);
            }
            let end_ix = self.trash_items.iter().position(|item| item.id == end)?;
            self.trash_items
                .iter()
                .enumerate()
                .filter(|(_, item)| self.trash_selection.contains(&item.id))
                .min_by_key(|(ix, _)| ix.abs_diff(end_ix))
                .map(|(_, item)| item.id.clone())
        };
        let anchor = self.trash_selection_anchor.clone().and_then(still_listed);
        let cursor = self.trash_selection_cursor.clone().and_then(still_listed);
        self.trash_selection_anchor = anchor;
        self.trash_selection_cursor = cursor;
        self.trash_items = Arc::new(items);
    }

    /// Toggles sorting on a trash view column.
    pub fn toggle_trash_sort(&mut self, column: TrashSortColumn) {
        if self.trash_sort_column == column {
            self.trash_sort_direction = match self.trash_sort_direction {
                SortDirection::Ascending => SortDirection::Descending,
                SortDirection::Descending => SortDirection::Ascending,
            };
        } else {
            self.trash_sort_column = column;
            self.trash_sort_direction = match column {
                TrashSortColumn::DeletedAt => SortDirection::Descending,
                TrashSortColumn::Name | TrashSortColumn::OriginalLocation => {
                    SortDirection::Ascending
                }
            };
        }
        let mut items = (*self.trash_items).clone();
        sort_trash_items(
            &mut items,
            self.trash_sort_column,
            self.trash_sort_direction,
        );
        self.set_trash_items(items);
    }

    pub fn selected_trash_items(&self) -> Vec<TrashItem> {
        if self.trash_selection.is_empty() {
            return Vec::new();
        }
        self.trash_items
            .iter()
            .filter(|item| self.trash_selection.contains(&item.id))
            .cloned()
            .collect()
    }

    pub fn selected_trash_index(&self) -> Option<usize> {
        if self.trash_selection.is_empty() {
            return None;
        }
        self.trash_items
            .iter()
            .position(|item| self.trash_selection.contains(&item.id))
    }

    pub fn select_trash_only(&mut self, id: OsString) {
        self.clear_trash_selection();
        self.trash_selection_anchor = Some(id.clone());
        self.trash_selection.insert(id);
    }

    pub fn toggle_trash_item(&mut self, id: OsString) {
        if !self.trash_selection.remove(&id) {
            self.trash_selection.insert(id.clone());
        }
        self.trash_selection_anchor = Some(id);
        self.trash_selection_cursor = None;
    }

    pub fn select_trash_index(&mut self, index: usize) {
        if let Some(item) = self.trash_items.get(index) {
            self.select_trash_only(item.id.clone());
        }
    }

    fn trash_index_of(&self, id: &OsStr) -> Option<usize> {
        self.trash_items.iter().position(|item| item.id == id)
    }

    fn trash_anchor_index(&self) -> Option<usize> {
        self.trash_selection_anchor
            .as_deref()
            .and_then(|anchor| self.trash_index_of(anchor))
            .or_else(|| self.selected_trash_index())
    }

    /// Returns the index of the end of the selection that `Shift` moves; the anchor is the other.
    pub fn trash_cursor_index(&self) -> Option<usize> {
        self.trash_selection_cursor
            .as_deref()
            .and_then(|cursor| self.trash_index_of(cursor))
            .or_else(|| self.trash_anchor_index())
    }

    pub fn select_trash_range_to(&mut self, target_index: usize, keep_existing: bool) {
        let Some(target_item) = self.trash_items.get(target_index) else {
            return;
        };
        let target_id = target_item.id.clone();
        let (start, end, preserved_anchor) = match self.trash_anchor_index() {
            Some(a_idx) => {
                let anchor_id = self.trash_items[a_idx].id.clone();
                if a_idx <= target_index {
                    (a_idx, target_index, anchor_id)
                } else {
                    (target_index, a_idx, anchor_id)
                }
            }
            None => (target_index, target_index, target_id.clone()),
        };
        if !keep_existing {
            self.trash_selection.clear();
        }
        for item in &self.trash_items[start..=end] {
            self.trash_selection.insert(item.id.clone());
        }
        self.trash_selection_anchor = Some(preserved_anchor);
        self.trash_selection_cursor = Some(target_id);
    }

    pub fn select_all_trash_items(&mut self) {
        for item in self.trash_items.iter() {
            self.trash_selection.insert(item.id.clone());
        }
        if self.trash_selection_anchor.is_none() {
            if let Some(first) = self.trash_items.first() {
                self.trash_selection_anchor = Some(first.id.clone());
            }
        }
    }

    /// Clears the selection and the anchor, which may be on an item that is not selected. Returns
    /// whether there was anything to clear.
    pub fn clear_trash_selection(&mut self) -> bool {
        let had_any = !self.trash_selection.is_empty() || self.trash_selection_anchor.is_some();
        self.trash_selection.clear();
        self.trash_selection_anchor = None;
        self.trash_selection_cursor = None;
        had_any
    }

    pub fn select_next_trash(&mut self) -> Option<usize> {
        if self.trash_items.is_empty() {
            return None;
        }
        let next_ix = match self.selected_trash_index() {
            Some(ix) => (ix + 1).min(self.trash_items.len() - 1),
            None => 0,
        };
        self.select_trash_index(next_ix);
        Some(next_ix)
    }

    pub fn select_previous_trash(&mut self) -> Option<usize> {
        if self.trash_items.is_empty() {
            return None;
        }
        let prev_ix = match self.selected_trash_index() {
            Some(ix) => ix.saturating_sub(1),
            None => self.trash_items.len() - 1,
        };
        self.select_trash_index(prev_ix);
        Some(prev_ix)
    }

    pub fn select_first_trash(&mut self) -> Option<usize> {
        if self.trash_items.is_empty() {
            return None;
        }
        self.select_trash_index(0);
        Some(0)
    }

    pub fn select_last_trash(&mut self) -> Option<usize> {
        if self.trash_items.is_empty() {
            return None;
        }
        let last_ix = self.trash_items.len() - 1;
        self.select_trash_index(last_ix);
        Some(last_ix)
    }

    pub fn select_page_up_trash(&mut self, page_size: usize) -> Option<usize> {
        if self.trash_items.is_empty() {
            return None;
        }
        let ix = self.selected_trash_index().unwrap_or(0);
        let target = ix.saturating_sub(page_size);
        self.select_trash_index(target);
        Some(target)
    }

    pub fn select_page_down_trash(&mut self, page_size: usize) -> Option<usize> {
        if self.trash_items.is_empty() {
            return None;
        }
        let ix = self.selected_trash_index().unwrap_or(0);
        let target = (ix + page_size).min(self.trash_items.len() - 1);
        self.select_trash_index(target);
        Some(target)
    }

    /// Cancels any in-flight directory load without altering the current listing. A reload that
    /// the cancelled navigation had put off starts now.
    pub fn cancel_load(&mut self) {
        self.load_task = None;
        self.reload_started = None;
        if let Some((reload, _)) = &mut self.paused_reload {
            *reload = OwedReload::Quiet;
        }
        let was_navigating = match self.pending_navigation.take() {
            Some(PendingNavigation::Check(arrival) | PendingNavigation::Read(_, arrival)) => {
                arrival != Arrival::Reload
            }
            None => false,
        };
        if self.reload_owed.take().is_some() && was_navigating {
            // Any other would bring back the banner that was just cancelled.
            self.run_owed_reload(OwedReload::Quiet);
        }
        self.end_connecting();
    }

    /// Gives up on the folder of [`Self::open_typed_folder`] while the disk has not answered, and on
    /// nothing else: another navigation may have taken its place already.
    pub fn cancel_typed_folder(&mut self) {
        if let Some(PendingNavigation::Check(Arrival::Visit)) = self.pending_navigation {
            self.cancel_load();
        }
    }

    /// Ends the `Connecting` status of a read that is over without reaching its folder.
    fn end_connecting(&mut self) {
        if self.connecting.is_none() && self.network_status == NetworkMountStatus::Connecting {
            self.sync_network_status();
            // A dropped read may still be reconnecting the session, but its outcome is
            // discarded, so nothing would end that status. A reload started meanwhile sets its
            // own when it finishes.
            if self.network_status == NetworkMountStatus::Connecting {
                self.set_network_status(NetworkMountStatus::Disconnected);
            }
        }
    }

    /// Lists `location` and, once the read succeeds, makes it the current location and adds it
    /// to history. A failed read reports in the status bar and leaves the listing as it was.
    pub fn navigate_to(&mut self, location: Location) {
        self.begin_load(location, Arrival::Visit);
    }

    /// Opens the folder at `path`, as typed by the user, once the disk says that it is one. The
    /// receiver gets whether it is. It gets nothing when something else took the place of this
    /// navigation, or when the disk did not answer, which is reported as for any other folder.
    pub fn open_typed_folder(&mut self, path: PathBuf) -> oneshot::Receiver<bool> {
        let (sender, is_folder) = oneshot::channel();
        let path = std::path::absolute(&path).unwrap_or(path);
        self.check_path(
            path,
            Arrival::Visit,
            |path| Some(resolve_typed_path(path)).filter(|folder| folder.is_dir()),
            move |state, folder| {
                let _ = sender.send(folder.is_some());
                match folder {
                    Some(folder) => {
                        state.clear_status();
                        state.navigate_to(folder.into());
                    }
                    None => state.cancel_load(),
                }
            },
        );
        is_folder
    }

    fn resolve_initial_location(&mut self) {
        let path = self.current_location.path().to_path_buf();
        self.check_path(
            path,
            Arrival::Reload,
            resolve_initial_folder,
            |state, folder| {
                state.is_initial_unresolved = false;
                state.pending_navigation = None;
                let folder = Location::Local(folder);
                if folder != state.current_location {
                    state.history = History::with_initial(folder.clone());
                    state.current_location = folder;
                }
                state.begin_load(state.current_location.clone(), Arrival::Reload);
            },
        );
    }

    /// Asks the disk about `path`, which the user gave, and hands the answer to `done`. Takes the
    /// place of any load, as the navigation to `path` would, and another one takes its place.
    fn check_path<T: Send + 'static>(
        &mut self,
        path: PathBuf,
        arrival: Arrival,
        check: impl FnOnce(&Path) -> T + Send + 'static,
        done: impl FnOnce(&mut Self, T) + 'static,
    ) {
        let Some(foreground) = &self.foreground else {
            let found = check(&path);
            done(self, found);
            return;
        };
        let this = foreground.this.clone();
        let background = foreground.cx.background_executor().clone();
        let queries = self.volume_queries();
        let timeout = self.list_timeout();
        self.pending_navigation = Some(PendingNavigation::Check(arrival));
        self.load_task = Some(foreground.cx.spawn(async move |cx| {
            let (expects_network, limit) = {
                let (queries, path) = (queries.clone(), path.clone());
                background
                    .spawn(async move {
                        let expects_network = queries.is_named_on_network(&path);
                        (expects_network, volume_timeout(&path, timeout))
                    })
                    .await
            };
            let question = {
                let (queries, path) = (queries.clone(), path.clone());
                move || queries.check(&path, check)
            };
            let found = ask_in_time(&queries, &background, &path, limit, question, || {
                this.update(cx, |state, cx| {
                    if state.show_connecting(arrival, expects_network) {
                        cx.notify();
                    }
                })
                .ok();
            })
            .await;
            this.update(cx, |state, cx| {
                match found {
                    Ok(found) => done(state, found),
                    Err(err) => {
                        let target = Location::Local(path);
                        state.finish_load(target, arrival, None, expects_network, Err(err));
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// Navigates back in history, returning true if there was a previous location.
    pub fn go_back(&mut self) -> bool {
        if self.trash_active {
            self.exit_trash();
            return true;
        }
        let Some(index) = self.history.index().checked_sub(1) else {
            return false;
        };
        let Some(prev) = self.history.entries().get(index).cloned() else {
            return false;
        };
        self.begin_load(prev, Arrival::Back);
        true
    }

    /// Navigates forward in history, returning true if there was a next location.
    pub fn go_forward(&mut self) -> bool {
        let Some(next) = self
            .history
            .entries()
            .get(self.history.index() + 1)
            .cloned()
        else {
            return false;
        };
        self.begin_load(next, Arrival::Forward);
        true
    }

    fn begin_load(&mut self, target: Location, arrival: Arrival) {
        // A reload must not cancel a navigation still being read; restart that navigation
        // instead so it picks up the current listing options.
        let (target, arrival) = match (arrival, self.pending_navigation.take()) {
            (Arrival::Reload, Some(PendingNavigation::Read(target, arrival))) => (target, arrival),
            // The folder is read after the check, with the options of that time.
            (Arrival::Reload, Some(check @ PendingNavigation::Check(_))) => {
                self.pending_navigation = Some(check);
                return;
            }
            _ => (target, arrival),
        };
        if arrival == Arrival::Reload && self.is_initial_unresolved {
            self.resolve_initial_location();
            return;
        }
        self.reload_started = None;
        let paused = self.paused_reload.take().map(|(reload, _)| reload);
        let unread_change = std::mem::take(&mut self.changed_during_reload)
            .then_some(OwedReload::Shown)
            .max(paused);
        if arrival != Arrival::Reload {
            self.reload_owed = self.reload_owed.max(unread_change);
        }
        let target_settings = self.settings.resolve_folder_settings(&target);
        let mut order = ListingOrder::of(&target_settings);
        let use_grouped_sort = order.is_grouped;
        let options = ListOptions {
            show_hidden: target_settings.show_hidden,
            sort_column: target_settings.sort_column,
            sort_direction: target_settings.sort_direction,
            folders_first: target_settings.folders_first,
            hidden_last: target_settings.hidden_last,
        };
        let timeout = self.list_timeout();
        let known_volume = (target == self.current_location)
            .then(|| self.current_volume_kind())
            .flatten();
        let is_network = is_network_location(&target) || known_volume == Some(VolumeKind::Network);
        type Read = Box<dyn FnOnce(VolumeKind) -> io::Result<Listing> + Send>;
        let read: Read = match &target {
            Location::Local(path) => {
                let path = path.clone();
                Box::new(move |volume| {
                    let mut listing = list_dir_on_volume(&path, volume, timeout, options)?;
                    if use_grouped_sort {
                        sort_entries_grouped(
                            &mut listing.entries,
                            options.sort_column,
                            options.sort_direction,
                            options.folders_first,
                            options.hidden_last,
                        );
                    }
                    Ok(listing)
                })
            }
            Location::Remote { profile_id, .. } => {
                let Some(backend) = self.remote.backend(profile_id) else {
                    let name = self.remote.profile(profile_id).map(|p| p.name.clone());
                    self.set_network_status(NetworkMountStatus::Disconnected);
                    self.set_error(format!(
                        "Not connected to {}",
                        name.as_deref().unwrap_or("this server")
                    ));
                    self.load_task = None;
                    if let Some(reload) = self.reload_owed.take() {
                        self.run_owed_reload(reload);
                    }
                    return;
                };
                let location = target.clone();
                Box::new(move |_| {
                    let mut listing = backend
                        .list_with_options(&location, &options)
                        .map_err(into_io)?;
                    if use_grouped_sort {
                        sort_entries_grouped(
                            &mut listing.entries,
                            options.sort_column,
                            options.sort_direction,
                            options.folders_first,
                            options.hidden_last,
                        );
                    }
                    Ok(listing)
                })
            }
        };

        let group_by = order.group_by();
        let shown = self.listing();
        let read = move |volume| -> io::Result<(PreparedListing, FolderFacts)> {
            let Listing {
                entries,
                folder_modified,
                left_out,
            } = read(volume)?;
            let listing = PreparedListing::new(entries, group_by).or_shown(&shown);
            let facts = FolderFacts {
                modified: folder_modified,
                is_incomplete: left_out.is_some(),
            };
            Ok((listing, facts))
        };

        if self.foreground.is_some() && is_network {
            self.show_connecting(arrival, true);
        }

        let queries = self.volume_queries();
        let Some(foreground) = &self.foreground else {
            let volume = match &target {
                Location::Local(path) => queries.kind(path),
                Location::Remote { .. } => VolumeKind::Network,
            };
            let result = read(volume);
            self.finish_load(target, arrival, Some(volume), is_network, result);
            return;
        };
        let this = foreground.this.clone();
        let background = foreground.cx.background_executor().clone();
        if arrival == Arrival::Reload {
            self.reload_started = Some(background.now());
        } else {
            self.pending_navigation = Some(PendingNavigation::Read(target.clone(), arrival));
        }
        self.load_task = Some(foreground.cx.spawn(async move |cx| {
            let (expects_network, volume) = match &target {
                Location::Remote { .. } => (true, Ok(VolumeKind::Network)),
                Location::Local(path) => {
                    // By its name or by the last answer. It holds until the volume says otherwise.
                    let expects_network = is_network || {
                        let (queries, path) = (queries.clone(), path.clone());
                        background
                            .spawn(async move { queries.is_named_on_network(&path) })
                            .await
                    };
                    let limit = if known_volume == Some(VolumeKind::Network) {
                        timeout
                    } else {
                        let path = path.clone();
                        background
                            .spawn(async move { volume_timeout(&path, timeout) })
                            .await
                    };
                    let question = {
                        let (queries, path) = (queries.clone(), path.clone());
                        move || queries.kind(&path)
                    };
                    let volume = ask_in_time(&queries, &background, path, limit, question, || {
                        this.update(cx, |state, cx| {
                            // A banner that is already up may be about another folder.
                            let needs_banner = known_volume != Some(VolumeKind::Local)
                                || expects_network
                                || state.network_status == NetworkMountStatus::Connecting;
                            if needs_banner && state.show_connecting(arrival, expects_network) {
                                cx.notify();
                            }
                        })
                        .ok();
                    })
                    .await;
                    if let Ok(kind) = volume {
                        this.update(cx, |state, cx| {
                            if state.volume_answered(&target, arrival, kind, expects_network) {
                                cx.notify();
                            }
                        })
                        .ok();
                    }
                    (expects_network, volume)
                }
            };
            let (volume, mut result) = match volume {
                Ok(kind) => {
                    let result = background.spawn(async move { read(kind) }).await;
                    (Some(kind), result)
                }
                Err(err) => (None, Err(err)),
            };
            // The order may be chosen again while the folder is read, or while it is sorted here.
            while let Ok((listing, facts)) = result {
                let chosen = this.update(cx, |state, _| {
                    ListingOrder::of(&state.settings.resolve_folder_settings(&target))
                });
                let Ok(chosen) = chosen else {
                    return;
                };
                if chosen == order {
                    result = Ok((listing, facts));
                    break;
                }
                order = chosen;
                let sorted = background.spawn(async move { listing.sorted(order) }).await;
                result = Ok((sorted, facts));
            }
            this.update(cx, |state, cx| {
                // Finishing may start another reload, which sets its own start.
                let reload_started = state.reload_started.take();
                if state.finish_load(target, arrival, volume, expects_network, result) {
                    cx.notify();
                }
                if let Some(started) = reload_started {
                    state.end_reload(started, cx.background_executor().now());
                }
            })
            .ok();
        }));
    }

    /// Shows that the folder being read is not reached yet, returning whether that is news.
    /// `on_network` is whether it is known to be on the network.
    fn show_connecting(&mut self, arrival: Arrival, on_network: bool) -> bool {
        if arrival == Arrival::Reload
            && (self.reload_owed == Some(OwedReload::Quiet)
                || self.banner_reports_failed_navigation())
        {
            return false;
        }
        let shown = (self.network_status, self.banner_off_network);
        if self.network_status != NetworkMountStatus::Connecting {
            self.set_network_status(NetworkMountStatus::Connecting);
        }
        self.banner_off_network = !on_network;
        shown != (self.network_status, self.banner_off_network)
    }

    /// Takes the volume of the folder being read, returning whether anything shown changed. The
    /// banner of a slow local folder stays until its listing ends.
    fn volume_answered(
        &mut self,
        target: &Location,
        arrival: Arrival,
        kind: VolumeKind,
        expects_network: bool,
    ) -> bool {
        let was_network = self.is_current_network_location();
        let on_network = is_on_network(Some(kind), expects_network);
        // A share that cannot be identified stays one until its listing fails too.
        let is_undecided = kind == VolumeKind::Unknown && on_network;
        if *target == self.current_location && !is_undecided {
            self.record_current_volume(kind);
        }
        let shows_connecting = (on_network
            || self.network_status == NetworkMountStatus::Connecting)
            && self.show_connecting(arrival, on_network);
        shows_connecting || was_network != self.is_current_network_location()
    }

    fn record_current_volume(&mut self, kind: VolumeKind) {
        if let Location::Local(path) = &self.current_location {
            self.volume = Some((path.clone(), kind));
        }
    }

    fn finish_load(
        &mut self,
        target: Location,
        arrival: Arrival,
        volume: Option<VolumeKind>,
        expects_network: bool,
        result: io::Result<(PreparedListing, FolderFacts)>,
    ) -> bool {
        self.pending_navigation = None;
        let reload_owed = self
            .reload_owed
            .take()
            .filter(|_| arrival != Arrival::Reload);
        let origin = std::mem::take(&mut self.pending_change_origin);
        match result {
            Ok((listing, facts)) => {
                let reads_same_folder = self.current_location == target;
                let is_noop_background_reload = arrival == Arrival::Reload
                    && origin == EntryChangeOrigin::WatcherOrPoll
                    && reads_same_folder
                    && listing.has_entries_of(&self.listing());
                if !is_noop_background_reload {
                    self.last_arrival = match arrival {
                        Arrival::Visit => NavigationDirection::Visit,
                        Arrival::Back => NavigationDirection::Back,
                        Arrival::Forward => NavigationDirection::Forward,
                        Arrival::Reload => NavigationDirection::Reload,
                    };
                }
                self.last_change_origin = origin;
                self.arrive(target, arrival);
                if is_on_network(volume, expects_network) {
                    self.record_current_volume(VolumeKind::Network);
                } else if let Some(kind) = volume {
                    self.record_current_volume(kind);
                }
                self.folder_modified = facts.modified;
                if arrival != Arrival::Reload || self.folder_watch.is_none() {
                    self.watch_for_changes();
                }
                if is_noop_background_reload {
                    let prev_net = self.network_status;
                    let cleared_err = self.settle_read_failure(arrival);
                    let tells = facts.is_incomplete && self.tell_incomplete(arrival);
                    return cleared_err || tells || self.network_status != prev_net;
                }
                self.show_as_chosen(listing);
                if arrival != Arrival::Reload {
                    self.arrival_revision = self.listing_revision;
                }
                self.settle_read_failure(arrival);
                if facts.is_incomplete {
                    self.tell_incomplete(arrival);
                }
                if let Some(reload) = reload_owed.filter(|_| reads_same_folder) {
                    self.run_owed_reload(reload);
                }
                true
            }
            Err(err) => {
                self.set_error(format!("Cannot open {}: {err}", target.path().display()));
                self.read_failure_shown = Some(if arrival == Arrival::Reload {
                    ReadFailure::OnScreen
                } else {
                    ReadFailure::Navigation
                });
                let is_known_network =
                    is_network_location(&target) || volume == Some(VolumeKind::Network);
                let next_net = match err.kind() {
                    io::ErrorKind::TimedOut => Some(NetworkMountStatus::TimedOut),
                    io::ErrorKind::ResourceBusy => Some(NetworkMountStatus::MountBusy),
                    _ if is_known_network => Some(match &target {
                        Location::Remote { profile_id, .. } => {
                            match self.remote.state(profile_id) {
                                Some(ConnectionState::Connected) => NetworkMountStatus::Connected,
                                Some(ConnectionState::Reconnecting) => {
                                    NetworkMountStatus::Connecting
                                }
                                Some(ConnectionState::Disconnected) | None => {
                                    NetworkMountStatus::Disconnected
                                }
                            }
                        }
                        Location::Local(_) => NetworkMountStatus::Disconnected,
                    }),
                    _ => None,
                };
                if let Some(status) = next_net {
                    self.set_network_status(status);
                    self.banner_off_network = !is_on_network(volume, expects_network);
                } else {
                    if target == self.current_location {
                        if let Some(kind) = volume {
                            self.record_current_volume(kind);
                        }
                    }
                    self.end_connecting();
                }
                if let Some(reload) = reload_owed {
                    self.run_owed_reload(reload);
                }
                true
            }
        }
    }

    /// Reads the current folder again after a navigation that did not leave it. A folder whose
    /// server is disconnected is skipped: that message would hide why the navigation failed.
    fn run_owed_reload(&mut self, reload: OwedReload) {
        let readable = match &self.current_location {
            Location::Remote { profile_id, .. } => self.remote.is_connected(profile_id),
            Location::Local(_) => true,
        };
        if readable {
            self.reload_from_background(reload);
        }
    }

    fn banner_reports_failed_navigation(&self) -> bool {
        self.read_failure_shown == Some(ReadFailure::Navigation)
            && matches!(
                self.network_status,
                NetworkMountStatus::TimedOut | NetworkMountStatus::MountBusy
            )
    }

    /// Clears the report of a failed read after a successful one, returning whether a status
    /// message was cleared. A background reload leaves the report of a failed navigation in
    /// place.
    fn settle_read_failure(&mut self, arrival: Arrival) -> bool {
        if arrival == Arrival::Reload && self.read_failure_shown == Some(ReadFailure::Navigation) {
            if !self.banner_reports_failed_navigation() {
                self.sync_network_status();
            }
            return false;
        }
        self.sync_network_status();
        let cleared = self.read_failure_shown.is_some();
        if cleared {
            self.clear_status();
        }
        cleared
    }

    /// Tells, in the log too, that the folder just read holds more than is shown. A reload does not
    /// hide another message with that. Returns whether it told.
    fn tell_incomplete(&mut self, arrival: Arrival) -> bool {
        if arrival == Arrival::Reload && self.status_message.is_some() {
            return false;
        }
        log::warn!("a folder on a server lists a name that cannot be used, which is not shown");
        self.set_status(
            "Part of this folder is not shown: the server lists a name that cannot be used",
        );
        self.read_failure_shown = Some(ReadFailure::Navigation);
        true
    }

    fn arrive(&mut self, target: Location, arrival: Arrival) {
        match arrival {
            Arrival::Reload => return,
            Arrival::Visit => self.history.visit(target.clone()),
            Arrival::Back => {
                self.history.back();
            }
            Arrival::Forward => {
                self.history.forward();
            }
        }
        self.is_initial_unresolved = false;
        self.reload_pause_end = None;
        self.trash_active = false;
        self.trash_task = None;
        self.trash_loading = false;
        self.current_location = target;
        self.selection.clear();
        self.preview_state = None;
    }

    pub(crate) fn has_foreground(&self) -> bool {
        self.foreground.is_some()
    }

    /// Tracks work already dispatched onto a dedicated thread pool (outside GPUI's shared
    /// `background_executor`) using the same `JOB_TICK` polling loop as [`Self::spawn_job`].
    pub(crate) fn track_job<T: Send + 'static>(
        &mut self,
        rx: futures::channel::oneshot::Receiver<T>,
        tick: impl Fn(&mut [JobStatus]) + 'static,
        done: impl FnOnce(&mut AppState, Option<T>) + 'static,
    ) {
        let Some(foreground) = &self.foreground else {
            return;
        };
        let this = foreground.this.clone();
        let timer = foreground.cx.background_executor().clone();
        foreground
            .cx
            .spawn(async move |cx| {
                let ticker = {
                    let this = this.clone();
                    cx.spawn(async move |cx| loop {
                        timer.timer(JOB_TICK).await;
                        let ticked =
                            this.update(cx, |state, cx| state.update_job_progress(&tick, cx));
                        if ticked.is_err() {
                            break;
                        }
                    })
                };
                let result = rx.await.ok();
                drop(ticker);
                this.update(cx, |state, cx| {
                    done(state, result);
                    cx.notify();
                })
                .ok();
            })
            .detach();
    }

    /// Runs blocking `work` and hands its result to `done`. Attached state runs it on the
    /// background executor and calls `tick` on the main thread while it runs, so progress can
    /// be shown; otherwise everything runs inline.
    pub(crate) fn spawn_job<T: Send + 'static>(
        &mut self,
        work: impl FnOnce() -> T + Send + 'static,
        tick: impl Fn(&mut [JobStatus]) + 'static,
        done: impl FnOnce(&mut AppState, T) + 'static,
    ) {
        let Some(foreground) = &self.foreground else {
            let result = work();
            done(self, result);
            return;
        };
        let this = foreground.this.clone();
        let background = foreground.cx.background_executor().clone();
        foreground
            .cx
            .spawn(async move |cx| {
                let ticker = {
                    let this = this.clone();
                    let timer = background.clone();
                    cx.spawn(async move |cx| loop {
                        timer.timer(JOB_TICK).await;
                        let ticked =
                            this.update(cx, |state, cx| state.update_job_progress(&tick, cx));
                        if ticked.is_err() {
                            break;
                        }
                    })
                };
                let result = background.spawn(async move { work() }).await;
                drop(ticker);
                this.update(cx, |state, cx| {
                    done(state, result);
                    cx.notify();
                })
                .ok();
            })
            .detach();
    }

    /// Starts watching the current folder, letting go of the one watched before.
    fn watch_for_changes(&mut self) {
        self.folder_watch = None;
        let (Some(foreground), Location::Local(folder)) =
            (&self.foreground, &self.current_location)
        else {
            return;
        };
        let folder = folder.clone();
        // Polling, which an unknown volume gets, sees the changes of any of them.
        let kind = self.current_volume_kind().unwrap_or(VolumeKind::Unknown);
        let this = foreground.this.clone();
        let background = foreground.cx.background_executor().clone();
        let watchers = self.folder_watchers();
        let (stop, stopped) = std::sync::mpsc::channel();
        let task = foreground.cx.spawn(async move |cx| {
            let mut events = watchers.watch(&background, folder, kind, stopped).await;
            while let Some(event) = events.next().await {
                let told = this.update(cx, |state, _| match event {
                    WatchEvent::Ready(modified) => state.catch_up_with_watcher(modified),
                    WatchEvent::Changed => state.reload_entries_from_background(),
                });
                if told.is_err() {
                    return;
                }
            }
            // The watcher could not start. The next reload asks for another.
            this.update(cx, |state, _| state.folder_watch = None).ok();
        });
        self.folder_watch = Some(FolderWatch {
            _stop: stop,
            _task: task,
        });
    }

    /// Lets go of the current folder without waiting; see [`FolderWatchers::wait_released`].
    pub(crate) fn stop_watching(&mut self) {
        self.folder_watch = None;
    }

    /// Reads the current folder again if it changed after it was listed and before its watcher
    /// started, when its modification time was `modified`, or if that cannot be told. The time
    /// tells of entries created, removed, or renamed, but not of an edit inside one: finding
    /// those takes another look at every file. The folder is already on screen, so this
    /// brings no banner that says that it is being reached.
    fn catch_up_with_watcher(&mut self, modified: Option<SystemTime>) {
        if self.folder_modified.is_none() || modified != self.folder_modified {
            self.reload_from_background(OwedReload::Quiet);
        }
    }

    /// Returns `true` when the active view displays entries in grouped grid sections.
    pub fn is_grouped_grid(&self) -> bool {
        self.view_mode == ViewMode::Grid && self.group_items
    }

    /// The settings last chosen for the current folder. The fields of the same names tell how the
    /// listing on screen is arranged, and follow these when it is sorted again.
    pub fn chosen_folder_settings(&self) -> ResolvedFolderSettings {
        self.settings
            .resolve_folder_settings(&self.current_location)
    }

    fn take_chosen_settings(&mut self) {
        let chosen = self.chosen_folder_settings();
        self.view_mode = chosen.view_mode;
        self.sort_column = chosen.sort_column;
        self.sort_direction = chosen.sort_direction;
        self.show_hidden = chosen.show_hidden;
        self.folders_first = chosen.folders_first;
        self.hidden_last = chosen.hidden_last;
        self.group_items = chosen.group_items;
    }

    /// Shows a `listing` that is in the order last chosen.
    fn show_as_chosen(&mut self, listing: PreparedListing) {
        self.take_chosen_settings();
        self.apply_listing(listing);
    }

    /// Takes the settings last chosen for the folder: at once, or with the listing sorted again
    /// when they change its order.
    fn arrange_as_chosen(&mut self) {
        let shown = self.shown_order();
        let chosen = self.chosen_folder_settings();
        let order = ListingOrder::of(&chosen);
        if order.is_grouped == shown.is_grouped {
            self.view_mode = chosen.view_mode;
            self.group_items = chosen.group_items;
        }
        if order != shown || self.is_sort_owed {
            self.re_sort_entries();
        }
    }

    fn shown_order(&self) -> ListingOrder {
        ListingOrder {
            column: self.sort_column,
            direction: self.sort_direction,
            folders_first: self.folders_first,
            hidden_last: self.hidden_last,
            is_grouped: self.is_grouped_grid(),
        }
    }

    /// Sorts the listing in the order last chosen, after any sort still running. The one on
    /// screen stays as it is until then.
    fn re_sort_entries(&mut self) {
        let order = ListingOrder::of(&self.chosen_folder_settings());
        let Some(foreground) = &self.foreground else {
            self.show_as_chosen(self.listing().sorted(order));
            return;
        };
        // The last choice may have gone back to the order on screen.
        if self.is_sort_owed && order == self.shown_order() {
            self.is_sort_owed = false;
            self.take_chosen_settings();
            return;
        }
        self.is_sort_owed = true;
        if self.sort_task.is_some() {
            return;
        }
        let this = foreground.this.clone();
        let background = foreground.cx.background_executor().clone();
        self.sort_task = Some(foreground.cx.spawn(async move |cx| {
            while let Ok(Some((order, revision, listing))) =
                this.update(cx, |state, _| state.next_sort())
            {
                let sorted = background.spawn(async move { listing.sorted(order) }).await;
                let unwanted = this.update(cx, |state, cx| {
                    let unwanted = state.finish_sort(order, revision, sorted);
                    if unwanted.is_none() {
                        cx.notify();
                    }
                    unwanted
                });
                if let Ok(Some(unwanted)) = unwanted {
                    unwanted.free_on(&background);
                }
            }
        }));
    }

    /// The order and the listing to sort next, with the revision of that listing. Without any,
    /// the task that sorts is over.
    fn next_sort(&mut self) -> Option<(ListingOrder, u64, PreparedListing)> {
        if !self.is_sort_owed {
            self.sort_task = None;
            return None;
        }
        let order = ListingOrder::of(&self.chosen_folder_settings());
        Some((order, self.listing_revision, self.listing()))
    }

    /// Shows the listing of `revision` in `order`, or returns it if that is no longer what the
    /// listing on screen waits for.
    fn finish_sort(
        &mut self,
        order: ListingOrder,
        revision: u64,
        sorted: PreparedListing,
    ) -> Option<PreparedListing> {
        let is_wanted = self.is_sort_owed
            && revision == self.listing_revision
            && order == ListingOrder::of(&self.chosen_folder_settings());
        if !is_wanted {
            return Some(sorted);
        }
        self.show_as_chosen(sorted);
        None
    }

    /// Re-sorts a grid grouped by date, whose groups depend on the current date. Call it when the
    /// local date becomes `today`.
    pub fn regroup_by_date(&mut self, today: NaiveDate) {
        let order = ListingOrder::of(&self.chosen_folder_settings());
        let is_by_date = matches!(
            order.column,
            SortColumn::Date | SortColumn::Created | SortColumn::Accessed
        );
        if !order.is_grouped || !is_by_date {
            return;
        }
        let mut entries = (*self.entries).clone();
        sort_entries_grouped_with_date(
            &mut entries,
            order.column,
            order.direction,
            order.folders_first,
            order.hidden_last,
            today,
            system_time_to_local_date,
        );
        self.set_entries(entries);
    }

    /// Toggles sorting on the given column for the active scope (current folder or global).
    /// Clicking the active column inverts direction; clicking another resets to Ascending.
    pub fn toggle_sort(&mut self, column: SortColumn) {
        let chosen = self.chosen_folder_settings();
        let direction = if chosen.sort_column == column {
            match chosen.sort_direction {
                SortDirection::Ascending => SortDirection::Descending,
                SortDirection::Descending => SortDirection::Ascending,
            }
        } else {
            SortDirection::Ascending
        };
        self.set_current_sort(column, direction);
    }

    /// Toggles the visibility of hidden files for the active scope and reloads the directory listing.
    pub fn toggle_hidden(&mut self) {
        self.set_current_show_hidden(!self.show_hidden);
    }

    /// Sets global hidden file visibility, persists when configured, and reloads the directory
    /// listing if the effective value for the current folder changed.
    pub fn set_show_hidden(&mut self, show: bool) {
        let clear_overrides =
            self.settings.folder_settings_scope == FolderSettingsScope::AllFolders;
        if self.settings.show_hidden != show || clear_overrides {
            if let Err(err) = self.update_settings(|s| {
                s.show_hidden = show;
                if clear_overrides {
                    s.clear_all_folder_show_hidden_overrides();
                }
                Ok(())
            }) {
                self.set_error(err);
            }
        }
        let effective = self
            .settings
            .resolve_folder_settings(&self.current_location)
            .show_hidden;
        if self.show_hidden != effective {
            self.show_hidden = effective;
            self.reload_entries();
        }
    }

    /// Sets global `folders_first` placement, persists, and re-sorts when effective for the current folder.
    pub fn set_folders_first(&mut self, folders_first: bool) {
        let clear_overrides =
            self.settings.folder_settings_scope == FolderSettingsScope::AllFolders;
        if self.settings.folders_first != folders_first || clear_overrides {
            if let Err(err) = self.update_settings(|s| {
                s.folders_first = folders_first;
                if clear_overrides {
                    s.clear_all_folder_folders_first_overrides();
                }
                Ok(())
            }) {
                self.set_error(err);
            }
        }
        self.arrange_as_chosen();
    }

    /// Sets global `hidden_last` placement, persists, and re-sorts when effective for the current folder.
    pub fn set_hidden_last(&mut self, hidden_last: bool) {
        let clear_overrides =
            self.settings.folder_settings_scope == FolderSettingsScope::AllFolders;
        if self.settings.hidden_last != hidden_last || clear_overrides {
            if let Err(err) = self.update_settings(|s| {
                s.hidden_last = hidden_last;
                if clear_overrides {
                    s.clear_all_folder_hidden_last_overrides();
                }
                Ok(())
            }) {
                self.set_error(err);
            }
        }
        self.arrange_as_chosen();
    }

    /// Sets the global sort column and direction, persists when configured, and re-sorts entries
    /// when effective for the current folder.
    pub fn set_sort(&mut self, column: SortColumn, direction: SortDirection) {
        let order = SortOrder { column, direction };
        let clear_overrides =
            self.settings.folder_settings_scope == FolderSettingsScope::AllFolders;
        if self.settings.default_sort != order || clear_overrides {
            if let Err(err) = self.update_settings(|s| {
                s.default_sort = order;
                if clear_overrides {
                    s.clear_all_folder_sort_overrides();
                }
                Ok(())
            }) {
                self.set_error(err);
            }
        }
        self.re_sort_entries();
    }

    /// Sets the global listing view mode and persists it when configured.
    pub fn set_view_mode(&mut self, mode: ViewMode) {
        let clear_overrides =
            self.settings.folder_settings_scope == FolderSettingsScope::AllFolders;
        if self.settings.view_mode != mode || clear_overrides {
            if let Err(err) = self.update_settings(|s| {
                s.view_mode = mode;
                if clear_overrides {
                    s.clear_all_folder_view_mode_overrides();
                }
                Ok(())
            }) {
                self.set_error(err);
            }
        }
        self.arrange_as_chosen();
    }

    /// Sets whether explorer view/sort/hidden changes apply per folder or to all folders.
    pub fn set_folder_settings_scope(&mut self, scope: FolderSettingsScope) -> Result<(), String> {
        self.update_settings(|s| {
            s.folder_settings_scope = scope;
            Ok(())
        })
    }

    /// Returns the configured policy for opening executable files.
    pub fn executable_open_policy(&self) -> ExecutableOpenPolicy {
        self.settings.executable_open_policy
    }

    /// Sets the policy for opening executable files, persisting it via `update_settings`.
    pub fn set_executable_open_policy(
        &mut self,
        policy: ExecutableOpenPolicy,
    ) -> Result<(), String> {
        self.update_settings(|s| {
            s.executable_open_policy = policy;
            Ok(())
        })
    }

    /// Sets view mode from the explorer UI (context menu, header switcher, shortcuts),
    /// persisting either for the current folder or globally according to `folder_settings_scope`.
    pub fn set_current_view_mode(&mut self, mode: ViewMode) {
        match self.settings.folder_settings_scope {
            FolderSettingsScope::PerFolder => {
                let location = self.current_location.clone();
                if let Err(err) = self.update_settings(|s| {
                    s.set_folder_view_mode(&location, mode);
                    Ok(())
                }) {
                    self.set_error(err);
                }
                self.arrange_as_chosen();
            }
            FolderSettingsScope::AllFolders => {
                self.set_view_mode(mode);
            }
        }
    }

    /// Sets sort column and direction from the explorer UI according to `folder_settings_scope`.
    pub fn set_current_sort(&mut self, column: SortColumn, direction: SortDirection) {
        match self.settings.folder_settings_scope {
            FolderSettingsScope::PerFolder => {
                let location = self.current_location.clone();
                if let Err(err) = self.update_settings(|s| {
                    s.set_folder_sort(&location, column, direction);
                    Ok(())
                }) {
                    self.set_error(err);
                }
                self.re_sort_entries();
            }
            FolderSettingsScope::AllFolders => {
                self.set_sort(column, direction);
            }
        }
    }

    /// Updates only the sort column in the explorer UI while keeping the current direction.
    pub fn set_current_sort_column(&mut self, column: SortColumn) {
        self.set_current_sort(column, self.chosen_folder_settings().sort_direction);
    }

    /// Updates only the sort direction in the explorer UI while keeping the current column.
    pub fn set_current_sort_direction(&mut self, direction: SortDirection) {
        self.set_current_sort(self.chosen_folder_settings().sort_column, direction);
    }

    /// Sets hidden-files visibility from the explorer UI according to `folder_settings_scope`.
    pub fn set_current_show_hidden(&mut self, show: bool) {
        match self.settings.folder_settings_scope {
            FolderSettingsScope::PerFolder => {
                let location = self.current_location.clone();
                if let Err(err) = self.update_settings(|s| {
                    s.set_folder_show_hidden(&location, show);
                    Ok(())
                }) {
                    self.set_error(err);
                }
                if self.show_hidden != show {
                    self.show_hidden = show;
                    self.reload_entries();
                }
            }
            FolderSettingsScope::AllFolders => {
                self.set_show_hidden(show);
            }
        }
    }

    /// Sets `folders_first` from the explorer UI according to `folder_settings_scope`.
    pub fn set_current_folders_first(&mut self, folders_first: bool) {
        match self.settings.folder_settings_scope {
            FolderSettingsScope::PerFolder => {
                let location = self.current_location.clone();
                if let Err(err) = self.update_settings(|s| {
                    s.set_folder_folders_first(&location, folders_first);
                    Ok(())
                }) {
                    self.set_error(err);
                }
                self.arrange_as_chosen();
            }
            FolderSettingsScope::AllFolders => {
                self.set_folders_first(folders_first);
            }
        }
    }

    /// Sets `hidden_last` from the explorer UI according to `folder_settings_scope`.
    pub fn set_current_hidden_last(&mut self, hidden_last: bool) {
        match self.settings.folder_settings_scope {
            FolderSettingsScope::PerFolder => {
                let location = self.current_location.clone();
                if let Err(err) = self.update_settings(|s| {
                    s.set_folder_hidden_last(&location, hidden_last);
                    Ok(())
                }) {
                    self.set_error(err);
                }
                self.arrange_as_chosen();
            }
            FolderSettingsScope::AllFolders => {
                self.set_hidden_last(hidden_last);
            }
        }
    }

    /// Sets global `group_items` (Dolphin-style grouping in Grid view), persists, and re-sorts
    /// when effective for the current folder.
    pub fn set_group_items(&mut self, group_items: bool) {
        let clear_overrides =
            self.settings.folder_settings_scope == FolderSettingsScope::AllFolders;
        if self.settings.group_items != group_items || clear_overrides {
            if let Err(err) = self.update_settings(|s| {
                s.group_items = group_items;
                if clear_overrides {
                    s.clear_all_folder_group_items_overrides();
                }
                Ok(())
            }) {
                self.set_error(err);
            }
        }
        self.arrange_as_chosen();
    }

    /// Sets `group_items` from the explorer UI according to `folder_settings_scope`.
    pub fn set_current_group_items(&mut self, group_items: bool) {
        match self.settings.folder_settings_scope {
            FolderSettingsScope::PerFolder => {
                let location = self.current_location.clone();
                if let Err(err) = self.update_settings(|s| {
                    s.set_folder_group_items(&location, group_items);
                    Ok(())
                }) {
                    self.set_error(err);
                }
                self.arrange_as_chosen();
            }
            FolderSettingsScope::AllFolders => {
                self.set_group_items(group_items);
            }
        }
    }

    /// Toggles `group_items` for the active scope and re-sorts when in Grid view.
    pub fn toggle_group_items(&mut self) {
        self.set_current_group_items(!self.chosen_folder_settings().group_items);
    }

    /// Toggles `folders_first` for the active scope and re-sorts the listing.
    pub fn toggle_folders_first(&mut self) {
        self.set_current_folders_first(!self.chosen_folder_settings().folders_first);
    }

    /// Toggles `hidden_last` for the active scope and re-sorts the listing.
    pub fn toggle_hidden_last(&mut self) {
        self.set_current_hidden_last(!self.chosen_folder_settings().hidden_last);
    }

    /// Promotes the active folder's view, sort, and hidden-file settings to global defaults
    /// and clears per-folder overrides so every folder shares them.
    pub fn apply_current_folder_settings_to_all(&mut self) {
        let resolved = self.chosen_folder_settings();
        if let Err(err) = self.update_settings(|s| {
            s.apply_folder_settings_to_all(resolved);
            Ok(())
        }) {
            self.set_error(err);
        } else {
            self.set_completion_status("Applied folder settings to all folders");
        }
    }

    /// Shows or hides the sidebar and persists the choice when configured.
    pub fn set_sidebar_open(&mut self, open: bool) {
        if self.settings.show_sidebar != open {
            if let Err(err) = self.update_settings(|s| {
                s.show_sidebar = open;
                Ok(())
            }) {
                self.set_error(err);
            }
        }
        self.panels.sidebar_open = open;
    }

    pub fn toggle_sidebar(&mut self) {
        self.set_sidebar_open(!self.panels.sidebar_open);
    }

    /// Cycles through `Details -> Grid -> CompactList -> Details` for the active scope.
    pub fn cycle_view_mode(&mut self) -> ViewMode {
        let next = match self.view_mode {
            ViewMode::Details => ViewMode::Grid,
            ViewMode::Grid => ViewMode::CompactList,
            ViewMode::CompactList => ViewMode::Details,
        };
        self.set_current_view_mode(next);
        next
    }

    /// Navigates up to the parent directory, returning true if parent exists.
    pub fn go_up(&mut self) -> bool {
        match self.current_location.parent() {
            Some(parent) if !parent.path().as_os_str().is_empty() => {
                self.navigate_to(parent);
                true
            }
            _ => false,
        }
    }

    /// Where a listed entry lives: on the server of the current location when it is remote.
    /// `Entry::location` alone is always local, which on a remote folder would name a local
    /// file of the same path.
    pub fn location_of(&self, entry: &Entry) -> Location {
        entry_location(&self.current_location, entry)
    }

    pub fn current_location(&self) -> &Location {
        &self.current_location
    }

    pub fn is_remote(&self) -> bool {
        matches!(self.current_location, Location::Remote { .. })
    }

    /// Whether the current location is a remote backend or a local OS network mount. A mount
    /// counts once its volume was found, see [`Self::current_volume_kind`].
    pub fn is_current_network_location(&self) -> bool {
        is_network_location(&self.current_location)
            || self.current_volume_kind() == Some(VolumeKind::Network)
    }

    /// Saved profile for the current remote location, if any.
    pub fn current_profile(&self) -> Option<&ConnectionProfile> {
        match &self.current_location {
            Location::Remote { profile_id, .. } => self.remote.profile(profile_id),
            Location::Local(_) => None,
        }
    }

    /// Backend handle for `location` (`LocalBackend` with `list_timeout` for local/mounts, or
    /// connected remote backend for remote locations).
    pub fn backend_for(&self, location: &Location) -> Option<Arc<dyn Backend>> {
        match location {
            Location::Local(_) => Some(Arc::new(LocalBackend::with_list_timeout(
                self.list_timeout(),
            ))),
            Location::Remote { profile_id, .. } => self
                .remote
                .backend(profile_id)
                .map(|b| b as Arc<dyn Backend>),
        }
    }

    /// Backend handle for the current location.
    pub fn current_backend(&self) -> Option<Arc<dyn Backend>> {
        self.backend_for(&self.current_location)
    }

    /// The connection state of the current remote location, if it is one.
    pub fn remote_state(&self) -> Option<ConnectionState> {
        match &self.current_location {
            Location::Remote { profile_id, .. } => self.remote.state(profile_id),
            Location::Local(_) => None,
        }
    }

    /// Recomputes `network_status` from `connecting`, `current_location`, and `remote` state.
    pub fn sync_network_status(&mut self) {
        if let Some(conn_id) = &self.connecting {
            if matches!(&self.current_location, Location::Remote { profile_id, .. } if profile_id == conn_id)
            {
                self.set_network_status(NetworkMountStatus::Connecting);
                return;
            }
        }
        let next = match &self.current_location {
            Location::Remote { profile_id, .. } => match self.remote.state(profile_id) {
                Some(ConnectionState::Connected) => NetworkMountStatus::Connected,
                Some(ConnectionState::Reconnecting) => NetworkMountStatus::Connecting,
                Some(ConnectionState::Disconnected) | None => NetworkMountStatus::Disconnected,
            },
            Location::Local(_) => {
                if self.is_current_network_location() {
                    NetworkMountStatus::Connected
                } else {
                    NetworkMountStatus::Disconnected
                }
            }
        };
        self.set_network_status(next);
    }

    /// Opens saved server `profile_id` and browses its start path (or pending reconnect target).
    /// Asks for a password first when none is saved; `password` is one the user just typed,
    /// saved only if `remember`.
    pub fn connect(&mut self, profile_id: &str, password: Option<String>, remember: bool) {
        let Some(profile) = self.remote.profile(profile_id).cloned() else {
            return;
        };
        if self.remote.is_connected(profile_id) {
            let dest = self
                .reconnect_target
                .take()
                .filter(|loc| matches!(loc, Location::Remote { profile_id: pid, .. } if pid == profile_id))
                .unwrap_or_else(|| start_location(&profile));
            self.navigate_to(dest);
            return;
        }
        if password.is_none() && self.remote.needs_password(profile_id) {
            self.remote_prompt = Some(RemotePrompt::Password {
                profile_id: profile_id.to_owned(),
                error: None,
            });
            return;
        }
        let Some(work) = self.remote.connector(profile_id, password.clone()) else {
            return;
        };
        self.connect_generation = self.connect_generation.wrapping_add(1);
        let generation = self.connect_generation;
        self.connecting = Some(profile_id.to_owned());
        self.set_network_status(NetworkMountStatus::Connecting);
        self.set_status(format!("Connecting to {}…", profile.name));
        let id = profile_id.to_owned();
        self.spawn_job(
            work,
            |_| {},
            move |state, result| state.finish_connect(&id, generation, password, remember, result),
        );
    }

    fn finish_connect(
        &mut self,
        profile_id: &str,
        generation: u64,
        password: Option<String>,
        remember: bool,
        result: Result<ReconnectingBackend, BackendError>,
    ) {
        if self.connect_generation != generation {
            return;
        }
        self.connecting = None;
        let Some(profile) = self.remote.profile(profile_id).cloned() else {
            return;
        };
        let err = match result {
            Ok(backend) => {
                self.remote.add_connection(profile_id, backend);
                self.clear_status();
                if let (true, Some(password)) = (remember, &password) {
                    if let Err(message) = self.remote.remember_password(profile_id, password) {
                        self.set_error(message);
                    }
                }
                let dest = self
                    .reconnect_target
                    .take()
                    .filter(|loc| matches!(loc, Location::Remote { profile_id: pid, .. } if pid == profile_id))
                    .unwrap_or_else(|| start_location(&profile));
                self.network_status = NetworkMountStatus::Connected;
                self.navigate_to(dest);
                return;
            }
            Err(err) => err,
        };
        self.sync_network_status();
        if let Some(unknown) = err.host_key_unknown() {
            self.clear_status();
            self.remote_prompt = Some(RemotePrompt::TrustHostKey {
                profile_id: profile_id.to_owned(),
                unknown: unknown.clone(),
                password,
                remember,
            });
        } else if let Some(changed) = err.host_key_changed() {
            self.reconnect_target = None;
            self.set_error(format!("Connection to {} refused", profile.name));
            self.remote_prompt = Some(RemotePrompt::HostKeyChanged {
                host: changed.host.clone(),
                port: changed.port,
                presented: changed.fingerprint.clone(),
                stored: changed.stored.clone(),
            });
        } else if err.authentication_failed().is_some() {
            self.clear_status();
            self.remote_prompt = Some(RemotePrompt::Password {
                profile_id: profile_id.to_owned(),
                error: Some("The server refused the user name or password.".into()),
            });
        } else if let Some(tls) = err.tls_unavailable() {
            self.clear_status();
            self.remote_prompt = Some(RemotePrompt::TlsUnavailable {
                profile_id: profile_id.to_owned(),
                host: tls.host.clone(),
                port: tls.port,
                reply: tls.reply.clone(),
                password,
                remember,
            });
        } else if let Some(cert) = err.certificate_invalid() {
            self.reconnect_target = None;
            self.set_error(format!("Connection to {} refused", profile.name));
            self.remote_prompt = Some(RemotePrompt::CertificateInvalid {
                host: cert.host.clone(),
                port: cert.port,
                reason: cert.reason.clone(),
            });
        } else {
            self.reconnect_target = None;
            self.set_error(format!(
                "Cannot connect to {}: {}",
                profile.name,
                describe(&err)
            ));
        }
    }

    /// Submits a prompted password for `profile_id` and retries connecting.
    pub fn submit_password(&mut self, profile_id: &str, password: String, remember: bool) {
        if matches!(
            &self.remote_prompt,
            Some(RemotePrompt::Password { profile_id: id, .. }) if id == profile_id
        ) {
            self.remote_prompt = None;
        }
        self.connect(profile_id, Some(password), remember);
    }

    /// Stores the key the user agreed to trust and connects again.
    pub fn trust_and_connect(
        &mut self,
        profile_id: &str,
        unknown: &HostKeyUnknown,
        password: Option<String>,
        remember: bool,
    ) {
        self.remote_prompt = None;
        match self.remote.trust(unknown) {
            Ok(()) => self.connect(profile_id, password, remember),
            Err(message) => {
                self.reconnect_target = None;
                self.set_error(message);
            }
        }
    }

    /// Marks `profile_id` as allowing plain FTP (`allow_insecure = true`) and retries connecting.
    pub fn allow_insecure_and_connect(
        &mut self,
        profile_id: &str,
        password: Option<String>,
        remember: bool,
    ) {
        self.remote_prompt = None;
        let Some(mut profile) = self.remote.profile(profile_id).cloned() else {
            return;
        };
        profile.allow_insecure = true;
        if let Err(message) = self.remote.save_profile(profile, None) {
            self.reconnect_target = None;
            self.set_error(message);
            return;
        }
        self.connect(profile_id, password, remember);
    }

    /// Dismisses the active remote prompt and cancels any pending reconnect target.
    pub fn dismiss_remote_prompt(&mut self) {
        self.remote_prompt = None;
        self.reconnect_target = None;
    }

    /// Cancels an in-flight connection attempt so its completion is ignored.
    pub fn cancel_connect(&mut self) {
        self.connect_generation = self.connect_generation.wrapping_add(1);
        self.connecting = None;
        self.reconnect_target = None;
        self.sync_network_status();
        self.clear_status();
    }

    /// Closes the active session for `profile_id`.
    pub fn disconnect_profile(&mut self, profile_id: &str) {
        self.remote.disconnect(profile_id);
        if let Some(Ok(server)) = self.remote_stream_server.get() {
            server.unregister_profile(profile_id);
        }
        if self.connecting.as_deref() == Some(profile_id) {
            self.connect_generation = self.connect_generation.wrapping_add(1);
            self.connecting = None;
        }
        if matches!(&self.current_location, Location::Remote { profile_id: cur, .. } if cur == profile_id)
        {
            self.load_task = None;
            self.reload_started = None;
            self.pending_navigation = None;
            self.forget_reloads();
            self.set_network_status(NetworkMountStatus::Disconnected);
            let name = self
                .remote
                .profile(profile_id)
                .map(|p| p.name.clone())
                .unwrap_or_else(|| "server".to_owned());
            self.set_status(format!("Disconnected from {name}"));
        }
    }

    /// Disconnects the current remote location, returning `true` if the current location is remote.
    pub fn disconnect_current(&mut self) -> bool {
        let Location::Remote { profile_id, .. } = &self.current_location else {
            return false;
        };
        let id = profile_id.clone();
        self.disconnect_profile(&id);
        true
    }

    /// Reconnects the current remote server (returning to `current_location`) or reloads a network
    /// mount. Returns `false` if the current location is a normal local directory.
    pub fn reconnect_current(&mut self) -> bool {
        match &self.current_location {
            Location::Remote { profile_id, .. } => {
                let id = profile_id.clone();
                self.reconnect_target = Some(self.current_location.clone());
                self.remote.disconnect(&id);
                self.connect(&id, None, false);
                true
            }
            Location::Local(_) if self.is_current_network_location() => {
                self.reload_entries();
                true
            }
            Location::Local(_) => false,
        }
    }

    /// Replaces the listed entries while preserving selection by `Location`.
    pub fn set_entries(&mut self, entries: Vec<Entry>) {
        self.apply_listing(PreparedListing::new(entries, None));
    }

    /// Shows `listing`, preserving selection by `Location`. What this costs depends on the
    /// selection, not on the size of the listing.
    #[doc(hidden)]
    pub fn apply_listing(&mut self, listing: PreparedListing) {
        if std::mem::take(&mut self.is_sort_owed) {
            self.take_chosen_settings();
        }
        self.listing_revision = self.listing_revision.wrapping_add(1);
        let now = Instant::now();
        self.highlighted_inserts
            .retain(|_, ts| now.saturating_duration_since(*ts) < JOB_COMPLETE_HOLD);
        self.recent_deletions
            .retain(|_, ts| now.saturating_duration_since(*ts) < JOB_COMPLETE_HOLD);
        let replaced = self.listing();
        self.entries = listing.entries;
        self.entry_index = listing.index;
        self.entry_groups = listing.groups;
        self.retain_listed_selection(&replaced.index);
        if let Some(foreground) = &self.foreground {
            replaced.free_on(foreground.cx.background_executor());
        }
    }

    /// Drops the selected entries that are no longer listed. An end of the range that is among
    /// them goes to the nearest entry still selected, by the order of `previous_index`.
    fn retain_listed_selection(&mut self, previous_index: &HashMap<PathBuf, usize>) {
        let anchor = self.selection.anchor().cloned();
        let cursor = self.range_cursor().cloned();
        let mut selection = std::mem::take(&mut self.selection);
        let is_listed = |location: &Location| {
            self.matches_current_backend(location) && self.entry_index.contains_key(location.path())
        };
        selection.retain(is_listed);
        let still_listed = |end: Location| {
            if is_listed(&end) {
                return Some(end);
            }
            let end_ix = *previous_index.get(end.path())?;
            selection
                .iter()
                .filter_map(|location| Some((*previous_index.get(location.path())?, location)))
                .min_by_key(|(ix, _)| (ix.abs_diff(end_ix), *ix))
                .map(|(_, location)| location.clone())
        };
        let (anchor, cursor) = (anchor.and_then(still_listed), cursor.and_then(still_listed));
        self.selection = selection;
        self.set_range_ends(anchor, cursor);
    }

    pub(crate) fn listing(&self) -> PreparedListing {
        PreparedListing {
            entries: Arc::clone(&self.entries),
            index: Arc::clone(&self.entry_index),
            groups: self.entry_groups.clone(),
        }
    }

    fn matches_current_backend(&self, loc: &Location) -> bool {
        match (&self.current_location, loc) {
            (Location::Local(_), Location::Local(_)) => true,
            (Location::Remote { profile_id: a, .. }, Location::Remote { profile_id: b, .. }) => {
                a == b
            }
            _ => false,
        }
    }

    /// Returns the listed index for `path` in O(1) when `entry_index` is synchronized.
    pub fn entry_index_of(&self, path: &Path) -> Option<usize> {
        if self.entry_index.len() == self.entries.len() {
            self.entry_index.get(path).copied()
        } else {
            self.entries.iter().position(|e| e.path == path)
        }
    }

    /// Returns the listed [`Entry`] for `path` in O(1) when `entry_index` is synchronized.
    pub fn entry_by_path(&self, path: &Path) -> Option<&Entry> {
        self.entry_index_of(path)
            .and_then(|ix| self.entries.get(ix))
    }

    /// Marks user-created, renamed, or pasted locations to receive the `accent` entrance flash.
    pub fn mark_highlighted_insert(&mut self, location: Location) {
        self.highlighted_inserts.insert(location, Instant::now());
    }

    /// Marks user-trashed or deleted locations so `ListView` animates their departure throw.
    pub fn mark_recent_deletions(&mut self, locations: impl IntoIterator<Item = Location>) {
        let now = Instant::now();
        self.recent_deletions
            .extend(locations.into_iter().map(|loc| (loc, now)));
    }

    /// Returns selected entries in listing order, working correctly for both local and remote
    /// locations (`Selection::selected_in_order` constructs local locations and misses remote ones).
    pub fn selected_entries(&self) -> Vec<&Entry> {
        if self.selection.is_empty() {
            return Vec::new();
        }
        self.entries
            .iter()
            .filter(|e| self.selection.contains(&self.location_of(e)))
            .collect()
    }

    /// Returns the `Location` of each selected entry in listing order.
    pub fn selected_locations(&self) -> Vec<Location> {
        if self.selection.is_empty() {
            return Vec::new();
        }
        self.entries
            .iter()
            .filter(|e| self.selection.contains(&self.location_of(e)))
            .map(|e| self.location_of(e))
            .collect()
    }

    /// Number of selected entries.
    pub fn selected_count(&self) -> usize {
        self.selection.len()
    }

    /// Total byte size of selected files (directories contribute 0 bytes).
    pub fn selected_total_size(&self) -> u64 {
        if self.selection.is_empty() {
            return 0;
        }
        if self.entry_index.len() == self.entries.len() {
            return self
                .selection
                .iter()
                .filter(|loc| self.matches_current_backend(loc))
                .filter_map(|loc| {
                    self.entry_index
                        .get(loc.path())
                        .and_then(|&ix| self.entries.get(ix))
                })
                .filter(|entry| !entry.is_dir())
                .filter_map(|entry| entry.size)
                .sum();
        }
        if self.selection.len() == 1 {
            return self
                .selected_entry()
                .filter(|entry| !entry.is_dir())
                .and_then(|entry| entry.size)
                .unwrap_or(0);
        }
        self.entries
            .iter()
            .filter(|entry| !entry.is_dir() && entry.size.is_some())
            .filter(|entry| self.selection.contains(&self.location_of(entry)))
            .filter_map(|entry| entry.size)
            .sum()
    }

    /// Selects only `location`.
    pub fn select_location(&mut self, location: Location) {
        self.selection.select_only(location);
    }

    /// Toggles selection of `location`.
    pub fn toggle_select_location(&mut self, location: Location) {
        self.selection.toggle(location);
    }

    /// Selects every listed entry using `location_of` so both local and remote entries work.
    /// The ends of the range stay where they were.
    pub fn select_all_entries(&mut self) {
        let anchor = self.selection.anchor().cloned();
        let cursor = self.range_cursor().cloned();
        for entry in self.entries.iter() {
            self.selection.select(self.location_of(entry));
        }
        self.set_range_ends(anchor, cursor);
    }

    /// Selects only `location`, as a press on it does. A larger selection that holds it stays, for
    /// a drag or a menu to act on all of it. Returns whether anything changed.
    pub fn press_location(&mut self, location: Location) -> bool {
        let is_picked = self.selection.len() > 1 || self.selection.anchor() == Some(&location);
        if is_picked && self.selection.contains(&location) {
            return false;
        }
        self.selection.select_only(location);
        true
    }

    /// Clears the selection and the anchor, which may be on an entry that is not selected. Returns
    /// whether there was anything to clear.
    pub fn clear_selection(&mut self) -> bool {
        if self.selection.is_empty() && self.selection.anchor().is_none() {
            return false;
        }
        self.selection.clear();
        true
    }

    fn listed_index(&self, location: &Location) -> Option<usize> {
        self.matches_current_backend(location)
            .then(|| self.entry_index_of(location.path()))
            .flatten()
    }

    fn range_cursor(&self) -> Option<&Location> {
        self.selection_cursor
            .as_ref()
            .filter(|(_, revision)| *revision == self.selection.revision())
            .map(|(cursor, _)| cursor)
    }

    fn set_range_ends(&mut self, anchor: Option<Location>, cursor: Option<Location>) {
        self.selection.set_anchor(anchor);
        self.selection_cursor = cursor.map(|cursor| (cursor, self.selection.revision()));
    }

    /// Returns the index of the anchor, the end of a range that `Shift` keeps in place: the entry
    /// last picked by itself, even if that took it out of the selection. Without one, a range
    /// starts at the first selected entry.
    fn selection_anchor_index(&self) -> Option<usize> {
        self.selection
            .anchor()
            .and_then(|anchor| self.listed_index(anchor))
            .or_else(|| self.selected_index())
    }

    /// Selects the range between the current anchor and `target_index`, preserving the anchor.
    /// When `keep_existing` is false, replaces the prior selection with that range.
    pub fn select_range_to(&mut self, target_index: usize, keep_existing: bool) {
        let Some(target_entry) = self.entries.get(target_index) else {
            return;
        };
        let target_loc = self.location_of(target_entry);
        let (start, end, preserved_anchor) = match self.selection_anchor_index() {
            Some(a_idx) => {
                let anchor_loc = self.location_of(&self.entries[a_idx]);
                if a_idx <= target_index {
                    (a_idx, target_index, anchor_loc)
                } else {
                    (target_index, a_idx, anchor_loc)
                }
            }
            None => (target_index, target_index, target_loc.clone()),
        };

        if !keep_existing {
            self.selection.clear();
        }
        for entry in &self.entries[start..=end] {
            self.selection.select(self.location_of(entry));
        }
        self.set_range_ends(Some(preserved_anchor), Some(target_loc));
    }

    /// Returns the index of the end of the selection that `Shift` moves; the anchor is the other.
    pub fn selection_cursor_index(&self) -> Option<usize> {
        self.range_cursor()
            .and_then(|cursor| self.listed_index(cursor))
            .or_else(|| self.selection_anchor_index())
    }

    /// Replaces (or merges into `base_locations`) the selection with the listed entries at `indices`.
    pub fn select_indices(
        &mut self,
        indices: impl IntoIterator<Item = usize>,
        base_locations: Option<&std::collections::HashSet<Location>>,
    ) {
        self.selection.clear();
        if let Some(base) = base_locations {
            for loc in base {
                self.selection.select(loc.clone());
            }
        }
        let (mut first, mut last) = (None, None);
        for ix in indices {
            if let Some(entry) = self.entries.get(ix) {
                first = first.or(Some(ix));
                last = Some(ix);
                self.selection.select(self.location_of(entry));
            }
        }
        let location_at = |ix: usize| self.location_of(&self.entries[ix]);
        self.set_range_ends(first.map(location_at), last.map(location_at));
    }

    /// Returns whether `entry` (under `current_location`) is selected.
    pub fn is_entry_selected(&self, entry: &Entry) -> bool {
        self.selection.contains(&self.location_of(entry))
    }

    /// Returns the index of the first selected entry in the listed entries, if any.
    pub fn selected_index(&self) -> Option<usize> {
        if self.selection.is_empty() {
            return None;
        }
        if self.entry_index.len() == self.entries.len() {
            if self.selection.len() == 1 {
                let loc = self.selection.iter().next()?;
                return self
                    .matches_current_backend(loc)
                    .then(|| self.entry_index.get(loc.path()).copied())
                    .flatten();
            }
            if self.selection.len().saturating_mul(4) < self.entries.len() {
                return self
                    .selection
                    .iter()
                    .filter(|loc| self.matches_current_backend(loc))
                    .filter_map(|loc| self.entry_index.get(loc.path()).copied())
                    .min();
            }
        }
        self.entries
            .iter()
            .position(|e| self.selection.contains(&self.location_of(e)))
    }

    /// Selects the entry at the given index.
    pub fn select_index(&mut self, index: usize) {
        if let Some(entry) = self.entries.get(index) {
            self.selection.select_only(self.location_of(entry));
        }
    }

    /// Moves the selection to the next entry in the list, returning the new index.
    pub fn select_next(&mut self) -> Option<usize> {
        if self.entries.is_empty() {
            return None;
        }
        let next_ix = match self.selected_index() {
            Some(ix) => (ix + 1).min(self.entries.len() - 1),
            None => 0,
        };
        self.select_index(next_ix);
        Some(next_ix)
    }

    /// Moves the selection to the previous entry in the list, returning the new index.
    pub fn select_previous(&mut self) -> Option<usize> {
        if self.entries.is_empty() {
            return None;
        }
        let prev_ix = match self.selected_index() {
            Some(ix) => ix.saturating_sub(1),
            None => self.entries.len() - 1,
        };
        self.select_index(prev_ix);
        Some(prev_ix)
    }

    /// Moves the selection to the first entry in the list.
    pub fn select_first(&mut self) -> Option<usize> {
        if self.entries.is_empty() {
            return None;
        }
        self.select_index(0);
        Some(0)
    }

    /// Moves the selection to the last entry in the list.
    pub fn select_last(&mut self) -> Option<usize> {
        if self.entries.is_empty() {
            return None;
        }
        let last_ix = self.entries.len() - 1;
        self.select_index(last_ix);
        Some(last_ix)
    }

    /// Returns the index `page_size` entries before or after `from`, within the list.
    pub fn page_target(&self, from: Option<usize>, page_size: usize, down: bool) -> Option<usize> {
        let last_ix = self.entries.len().checked_sub(1)?;
        let ix = from.unwrap_or(0);
        Some(if down {
            (ix + page_size).min(last_ix)
        } else {
            ix.saturating_sub(page_size)
        })
    }

    /// Moves the selection up by `page_size` entries.
    pub fn select_page_up(&mut self, page_size: usize) -> Option<usize> {
        let target = self.page_target(self.selected_index(), page_size, false)?;
        self.select_index(target);
        Some(target)
    }

    /// Moves the selection down by `page_size` entries.
    pub fn select_page_down(&mut self, page_size: usize) -> Option<usize> {
        let target = self.page_target(self.selected_index(), page_size, true)?;
        self.select_index(target);
        Some(target)
    }

    /// Moves selection up by one grid row (`cols` items), staying on the first row when already there.
    pub fn select_up_by(&mut self, cols: usize) -> Option<usize> {
        if self.entries.is_empty() {
            return None;
        }
        let cols = cols.max(1);
        let target = match self.selected_index() {
            Some(ix) if ix >= cols => ix - cols,
            Some(ix) => ix,
            None => self.entries.len() - 1,
        };
        self.select_index(target);
        Some(target)
    }

    /// Moves selection down by one grid row (`cols` items), clamping to the last entry when
    /// moving from a higher row onto a shorter final row, and staying put on the last row.
    pub fn select_down_by(&mut self, cols: usize) -> Option<usize> {
        if self.entries.is_empty() {
            return None;
        }
        let cols = cols.max(1);
        let last_ix = self.entries.len() - 1;
        let last_row = last_ix / cols;
        let target = match self.selected_index() {
            Some(ix) if ix / cols < last_row => (ix + cols).min(last_ix),
            Some(ix) => ix,
            None => 0,
        };
        self.select_index(target);
        Some(target)
    }

    /// Opens the currently selected entry: if directory, enters it; returns true if navigated.
    pub fn open_selected_entry(&mut self) -> bool {
        if let Some(ix) = self.selected_index() {
            if let Some(entry) = self.entries.get(ix).cloned() {
                if entry.is_dir() {
                    self.navigate_to(self.location_of(&entry));
                    return true;
                }
            }
        }
        false
    }

    /// Sets or clears the status message shown in the footer.
    pub fn set_status(&mut self, message: impl Into<String>) {
        self.status_message = Some(message.into());
        self.read_failure_shown = None;
        self.status_revision = self.status_revision.wrapping_add(1);
        self.status_is_completion = false;
    }

    /// Shows `message` in the footer like [`Self::set_status`] and logs it, for something that failed.
    #[track_caller]
    pub fn set_error(&mut self, message: impl Into<String>) {
        let message = message.into();
        // A folder that keeps failing to reload reports the same message every time.
        if self.status_message.as_ref() != Some(&message) {
            let folder = match &self.current_location {
                Location::Local(_) => "local",
                Location::Remote { profile_id, .. } => self
                    .remote
                    .profile(profile_id)
                    .map_or("remote", |profile| protocol_label(profile.protocol)),
            };
            log::error!(
                "{message} [{folder} folder shown, {}]",
                panic::Location::caller()
            );
        }
        self.set_status(message);
    }

    /// Sets a completion status message that pops into the footer (`460 ms`, from `0.7`).
    pub fn set_completion_status(&mut self, message: impl Into<String>) {
        self.status_message = Some(message.into());
        self.read_failure_shown = None;
        self.status_revision = self.status_revision.wrapping_add(1);
        self.status_is_completion = true;
    }

    pub fn clear_status(&mut self) {
        self.status_message = None;
        self.status_is_completion = false;
        self.read_failure_shown = None;
    }

    /// Appends a new active job.
    pub fn add_job(&mut self, job: JobStatus) {
        self.active_jobs.push(job);
    }

    /// Updates how far the running jobs are. Everything that observes the state draws again when
    /// it is notified, so this emits [`JobsProgressed`] instead.
    pub fn update_job_progress(
        &mut self,
        update: impl FnOnce(&mut [JobStatus]),
        cx: &mut Context<Self>,
    ) {
        update(&mut self.active_jobs);
        cx.emit(JobsProgressed);
    }

    /// Completes a job and keeps a transient summary record for the `secondary` 1s completion fade,
    /// while removing it from `active_jobs` immediately.
    pub fn complete_job(&mut self, id: u64) {
        if let Some(pos) = self.active_jobs.iter().position(|j| j.id == id) {
            let job = self.active_jobs.remove(pos);
            self.completed_jobs.push(CompletedJob {
                id: job.id,
                title: job.title,
                kind: job.kind,
                completed_at: Instant::now(),
            });
        }
    }

    /// Prunes expired completion pills once their 1s hold + fade-out has elapsed.
    pub fn prune_completed_jobs(&mut self, now: Instant) {
        let total = JOB_COMPLETE_HOLD + QUICK;
        self.completed_jobs
            .retain(|j| now.saturating_duration_since(j.completed_at) < total);
    }

    /// Removes an active job by ID.
    pub fn remove_job(&mut self, id: u64) {
        self.active_jobs.retain(|j| j.id != id);
    }

    /// Updates preview state.
    pub fn set_preview(&mut self, preview: Option<PreviewData>) {
        self.preview_state = preview;
    }

    /// Updates search query filter.
    pub fn set_search_query(&mut self, query: Option<String>) {
        self.search_query = query;
    }

    /// Updates network mount status and tracks when `Connecting` began for the 300ms bar delay.
    pub fn set_network_status(&mut self, status: NetworkMountStatus) {
        if status == NetworkMountStatus::Connecting {
            self.connecting_since.get_or_insert_with(Instant::now);
        } else {
            self.connecting_since = None;
        }
        self.network_status = status;
        self.banner_off_network = false;
    }
}

/// Asks `question`, about something at `path`, until `timeout`, calling `on_slow` once if it takes
/// long.
async fn ask_in_time<T: Send + 'static>(
    queries: &VolumeQueries,
    background: &BackgroundExecutor,
    path: &Path,
    timeout: Duration,
    question: impl FnOnce() -> T + Send + 'static,
    mut on_slow: impl FnMut(),
) -> io::Result<T> {
    // Clicking a folder again while its disk wakes must not make it fail, so only the deadline
    // below ends the wait.
    let mut answer = pin!(queries
        .ask_within(Duration::MAX, background, path.to_path_buf(), question)
        .fuse());
    let mut patience = background.timer(VOLUME_PATIENCE).fuse();
    let mut deadline = background.timer(timeout).fuse();
    loop {
        select_biased! {
            answer = answer => return answer,
            _ = patience => on_slow(),
            _ = deadline => {
                let path = path.to_path_buf();
                if background.spawn(async move { is_call_refused(&path) }).await {
                    return Err(io::Error::new(
                        io::ErrorKind::ResourceBusy,
                        "too many earlier reads are still unanswered",
                    ));
                }
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("its volume did not answer in {timeout:?}"),
                ));
            }
        }
    }
}

/// Whether a folder is on the network: what its volume answered, or else what is expected of it.
fn is_on_network(volume: Option<VolumeKind>, expected: bool) -> bool {
    match volume {
        None | Some(VolumeKind::Unknown) => expected,
        Some(kind) => kind == VolumeKind::Network,
    }
}

/// Whether the name alone of `location` puts it on the network: a remote backend or a UNC path.
/// [`AppState::is_current_network_location`] also knows the folders under a network mount.
pub fn is_network_location(location: &Location) -> bool {
    match location {
        Location::Remote { .. } => true,
        Location::Local(path) => {
            let raw = path.to_string_lossy();
            raw.starts_with(r"\\") || raw.starts_with("//")
        }
    }
}

/// Where `entry`, listed in folder `current`, lives: see [`AppState::location_of`].
pub fn entry_location(current: &Location, entry: &Entry) -> Location {
    match current {
        Location::Remote { profile_id, .. } => Location::Remote {
            profile_id: profile_id.clone(),
            path: entry.path.clone(),
        },
        Location::Local(_) => entry.location(),
    }
}

fn into_io(err: BackendError) -> io::Error {
    match err {
        BackendError::Io(err) => err,
        BackendError::Unsupported => io::ErrorKind::Unsupported.into(),
    }
}

/// Sorts trash items by `column` and `direction`.
pub fn sort_trash_items(
    items: &mut [TrashItem],
    column: TrashSortColumn,
    direction: SortDirection,
) {
    items.sort_by(|a, b| {
        let ord = match column {
            TrashSortColumn::Name => a
                .name
                .to_string_lossy()
                .to_lowercase()
                .cmp(&b.name.to_string_lossy().to_lowercase()),
            TrashSortColumn::OriginalLocation => a
                .original_parent
                .to_string_lossy()
                .to_lowercase()
                .cmp(&b.original_parent.to_string_lossy().to_lowercase()),
            TrashSortColumn::DeletedAt => a.time_deleted.cmp(&b.time_deleted),
        };
        let directed = match direction {
            SortDirection::Ascending => ord,
            SortDirection::Descending => ord.reverse(),
        };
        directed
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.id.cmp(&b.id))
    });
}

fn format_frame_image_error(path: &Path, err: &io::Error) -> String {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy())
        .unwrap_or_else(|| path.to_string_lossy());
    if err.kind() == io::ErrorKind::NotFound {
        format!("Imagem de fundo não encontrada ({name}); usando fundo sólido")
    } else if err.kind() == io::ErrorKind::InvalidInput {
        format!("Imagem de fundo inválida ({name}): não é um arquivo; usando fundo sólido")
    } else if err.to_string().contains("50 MB") {
        format!("Imagem de fundo grande demais ({name}, máx. 50 MB); usando fundo sólido")
    } else {
        format!("Não foi possível usar a imagem de fundo ({name}); usando fundo sólido")
    }
}

fn format_frame_image_unavailable(path: &Path) -> String {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy())
        .unwrap_or_else(|| path.to_string_lossy());
    format!("Não foi possível carregar a imagem de fundo ({name}); usando fundo sólido")
}

/// The reason without the `I/O error:` prefix `BackendError` adds.
fn describe(err: &BackendError) -> String {
    match err {
        BackendError::Io(err) => err.to_string(),
        BackendError::Unsupported => "the server does not support this".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::MainView;
    use gpui::{px, size, AppContext as _, TestAppContext, VisualTestContext};
    use kwati_core::{MotionPreference, PlaceKind};

    #[test]
    fn a_default_place_gone_from_disk_is_the_one_removed() {
        let mut state = AppState::new(Location::Local(std::env::temp_dir()));
        let shown = ["/kwati-gone", "/kwati-kept"];
        state.set_standard_places(shown.map(|p| Place::new(PlaceKind::Music, p, p)).into());

        let removed = state.remove_place(0).unwrap();

        assert_eq!(removed.path(), Some(Path::new("/kwati-gone")));
        assert_eq!(state.places()[0].path(), Some(Path::new("/kwati-kept")));
    }

    #[test]
    fn a_listing_equal_to_the_one_shown_brings_its_own_groups() {
        let entries = vec![Entry::new("a.txt".into(), "/a.txt".into(), false)];
        let shown = PreparedListing::new(entries.clone(), None);
        let listing = PreparedListing::new(entries, Some(SortColumn::Name)).or_shown(&shown);

        assert!(listing.has_entries_of(&shown));
        assert!(listing.groups.is_some());
    }

    #[gpui::test]
    fn the_ticks_of_a_job_draw_its_bar_and_not_the_list(cx: &mut TestAppContext) {
        let (main, cx) = cx.add_window_view(|window, cx| {
            let state = cx.new(|cx| {
                let mut state = AppState::new(Location::Local("/kwati-none".into()));
                state.settings.motion_preference = MotionPreference::Reduced;
                state.never_watch_for_test();
                state.attach(cx);
                state
            });
            MainView::new(state, window, cx)
        });
        cx.simulate_resize(size(px(1024.), px(700.)));
        cx.run_until_parked();
        let state = main.read_with(cx, |main, _| main.app_state.clone());
        let (_running, result) = oneshot::channel::<()>();
        state.update(cx, |state, cx| {
            state.add_job(JobStatus::new(1, "Copiando", JobKind::Copy, 100));
            let tick = |jobs: &mut [JobStatus]| {
                let processed = jobs[0].bytes_processed + 10;
                jobs[0].update_progress(processed);
            };
            state.track_job(result, tick, |_, _| {});
            cx.notify();
        });
        cx.run_until_parked();

        let list_draws = |cx: &mut VisualTestContext| {
            main.read_with(cx, |main, cx| main.list.read(cx).render_count)
        };
        let before = list_draws(cx);
        let mut shown = cx.debug_bounds("job-progress").unwrap().size.width;
        for _ in 0..10 {
            cx.executor().advance_clock(JOB_TICK);
            cx.run_until_parked();
            let width = cx.debug_bounds("job-progress").unwrap().size.width;
            assert!(width > shown, "the bar stayed at {width:?}");
            shown = width;
        }
        let drawn = list_draws(cx) - before;
        assert!(drawn <= 1, "the list was drawn {drawn} times in ten ticks");
    }
}
