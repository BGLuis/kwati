//! Tabbed Properties modal for files, folders, multi-selections, and storage drives.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use futures::channel::mpsc;
use futures::StreamExt;
use gpui::{
    div, prelude::*, px, relative, transparent_black, AnyElement, ClipboardItem, Context, Entity,
    EventEmitter, FocusHandle, KeyDownEvent, MouseButton, Pixels, ScrollHandle, SharedString,
    Subscription, Task, Window,
};
use kwati_core::{
    apply_unix_permissions, apply_windows_readonly, compute_dir_stats, compute_file_hashes,
    format_count_pt, format_date_full, format_iops, format_mb_s, format_size,
    format_size_with_bytes, format_temp_c, inspect_content_details, inspect_drive_health,
    inspect_mount_properties, inspect_mounted_drive_properties, inspect_path_properties,
    inspect_unmounted_drive_properties, match_expected_hash, rename_entry, run_drive_benchmark,
    BenchmarkProgress, BenchmarkReport, BenchmarkRowKind, BenchmarkRowResult, BenchmarkSize,
    DetailRow, DetailSection, DirSizeStats, DriveHealthReport, DriveHealthStatus, DriveProperties,
    Entry, FileAccess, FileHashes, FileProperties, HashProgress, Local, Location, MountProperties,
    SmartAttrStatus, UnmountedDrive,
};

use crate::actions::operations::validate_entry_name;
use crate::components::{
    animated_checkbox_row, animated_icon_sized, entry_extension, icon, modal_card_shell,
    modal_scrim_color, resolve_entry_color, resolved_entry_icon, scroll_handle_scrollbar,
    ui_button, ui_icon_button, wrap_modal_card_entrance, Ellipsize, IconMotion, IconName,
    ScrollbarDrag, SpecialFolders, TextInput, Tooltip, UiButtonTone,
};
use crate::motion::{
    is_reduced_motion, request_frame_if_active, Curve, MotionKind, MotionTracker, QUICK, SETTLE,
};
use crate::state::AppState;
use crate::theme::Theme;
use crate::tokens::{radius, size, space, Fonts, TextRole};

const MODAL_WIDTH: Pixels = px(564.);
const LABEL_COL_W: Pixels = px(148.);
const ROW_LINE_HEIGHT: Pixels = px(18.);

/// Active tab in the Properties dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PropertiesTab {
    General,
    Permissions,
    Details,
    Checksums,
    Health,
    Benchmark,
}

impl PropertiesTab {
    pub fn label(self) -> &'static str {
        match self {
            Self::General => "Geral",
            Self::Permissions => "Permissões",
            Self::Details => "Detalhes",
            Self::Checksums => "Verificação",
            Self::Health => "Saúde",
            Self::Benchmark => "Desempenho",
        }
    }
}

/// What the Properties dialog is currently inspecting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PropertiesTarget {
    None,
    LocalPath(PathBuf),
    MultiLocal(Vec<PathBuf>),
    MountedDrive {
        mount_point: PathBuf,
        name: String,
        is_removable: bool,
    },
    UnmountedDrive(UnmountedDrive),
    Remote {
        location: Location,
        entry: Option<Entry>,
        is_dir: bool,
    },
    MultiRemote {
        locations: Vec<Location>,
        total_known_bytes: Option<u64>,
    },
}

/// Events emitted by [`PropertiesView`] to [`super::MainView`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PropertiesViewEvent {
    OpenWith(PathBuf),
    MountDrive(UnmountedDrive),
    EjectDrive { mount_point: PathBuf, name: String },
}

impl EventEmitter<PropertiesViewEvent> for PropertiesView {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum PropertiesMotionKey {
    ModalOpen,
    RecursiveCheck,
}

/// Snapshot of a multi-selection's static properties (common parent & mount).
#[derive(Debug, Clone, PartialEq, Eq)]
struct MultiLocalSummary {
    count: usize,
    common_parent: Option<PathBuf>,
    mount: Option<MountProperties>,
    file_count_immediate: usize,
    dir_count_immediate: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum HashState {
    Idle,
    Running(HashProgress),
    Done(FileHashes),
    Error(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum HealthState {
    Idle,
    Loading,
    Loaded(Box<DriveHealthReport>),
}

#[derive(Debug, Clone, PartialEq)]
enum BenchmarkState {
    Idle,
    Running(BenchmarkProgress),
    Done(BenchmarkReport),
    Error(String),
}

pub struct PropertiesView {
    app_state: Entity<AppState>,
    focus_handle: FocusHandle,
    scroll_handle: ScrollHandle,
    scroll_drag: Rc<RefCell<ScrollbarDrag>>,
    special_folders: SpecialFolders,

    pub target: PropertiesTarget,
    pub active_tab: PropertiesTab,

    // Inputs
    name_input: Entity<TextInput>,
    expected_hash_input: Entity<TextInput>,
    original_name: String,
    can_rename: bool,

    // Loaded metadata
    loading_basic: bool,
    load_error: Option<String>,
    file_props: Option<FileProperties>,
    drive_props: Option<DriveProperties>,
    multi_summary: Option<MultiLocalSummary>,

    // Recursive folder/multi size calculation
    size_stats: Option<DirSizeStats>,
    size_running: bool,
    size_cancel: Arc<AtomicBool>,
    size_task: Option<Task<()>>,

    // Content-specific Details tab
    details_loading: bool,
    content_details: Vec<DetailSection>,
    details_cancel: Arc<AtomicBool>,
    details_task: Option<Task<()>>,

    // Permissions editing state
    edited_unix_mode: Option<u32>,
    initial_unix_mode: Option<u32>,
    recursive_permissions: bool,
    edited_windows_readonly: Option<bool>,
    initial_windows_readonly: Option<bool>,

    // Checksums tab
    hash_state: HashState,
    hash_cancel: Arc<AtomicBool>,
    hash_task: Option<Task<()>>,

    // Drive Health (CrystalDiskInfo) tab
    health_state: HealthState,
    health_task: Option<Task<()>>,

    // Drive Benchmark (CrystalDiskMark) tab
    benchmark_size: BenchmarkSize,
    benchmark_state: BenchmarkState,
    benchmark_cancel: Arc<AtomicBool>,
    benchmark_task: Option<Task<()>>,

    // Apply/save state & transient UI feedback
    saving: bool,
    action_error: Option<String>,
    copied_hint: Option<(String, Instant)>,

    // Generation & motion
    generation: u64,
    load_task: Option<Task<()>>,
    was_open: bool,
    motion: MotionTracker<PropertiesMotionKey>,
    _subs: Vec<Subscription>,
}

impl PropertiesView {
    pub fn new(app_state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let name_input = cx.new(|cx| TextInput::with_placeholder("Nome", cx));
        let expected_hash_input = cx.new(|cx| {
            TextInput::with_placeholder(
                "Cole um hash para comparar (MD5, SHA-1, SHA-256, SHA-512, CRC32)…",
                cx,
            )
        });
        let name_sub = cx.observe(&name_input, |_, _, cx| cx.notify());
        let hash_sub = cx.observe(&expected_hash_input, |_, _, cx| cx.notify());
        Self {
            app_state,
            focus_handle: cx.focus_handle(),
            scroll_handle: ScrollHandle::new(),
            scroll_drag: Rc::new(RefCell::new(ScrollbarDrag::default())),
            special_folders: SpecialFolders::from_system(),
            target: PropertiesTarget::None,
            active_tab: PropertiesTab::General,
            name_input,
            expected_hash_input,
            original_name: String::new(),
            can_rename: false,
            loading_basic: false,
            load_error: None,
            file_props: None,
            drive_props: None,
            multi_summary: None,
            size_stats: None,
            size_running: false,
            size_cancel: Arc::new(AtomicBool::new(false)),
            size_task: None,
            details_loading: false,
            content_details: Vec::new(),
            details_cancel: Arc::new(AtomicBool::new(false)),
            details_task: None,
            edited_unix_mode: None,
            initial_unix_mode: None,
            recursive_permissions: false,
            edited_windows_readonly: None,
            initial_windows_readonly: None,
            hash_state: HashState::Idle,
            hash_cancel: Arc::new(AtomicBool::new(false)),
            hash_task: None,
            health_state: HealthState::Idle,
            health_task: None,
            benchmark_size: BenchmarkSize::default(),
            benchmark_state: BenchmarkState::Idle,
            benchmark_cancel: Arc::new(AtomicBool::new(false)),
            benchmark_task: None,
            saving: false,
            action_error: None,
            copied_hint: None,
            generation: 0,
            load_task: None,
            was_open: false,
            motion: MotionTracker::new(),
            _subs: vec![name_sub, hash_sub],
        }
    }

    pub fn is_open(&self) -> bool {
        !matches!(self.target, PropertiesTarget::None)
    }

    pub fn focus(&self, window: &mut Window, _cx: &mut Context<Self>) {
        self.focus_handle.focus(window);
    }

    pub fn file_properties(&self) -> Option<&FileProperties> {
        self.file_props.as_ref()
    }

    pub fn drive_properties(&self) -> Option<&DriveProperties> {
        self.drive_props.as_ref()
    }

    pub fn dir_size_stats(&self) -> Option<&DirSizeStats> {
        self.size_stats.as_ref()
    }

    pub fn content_details(&self) -> &[DetailSection] {
        &self.content_details
    }

    pub fn computed_hashes(&self) -> Option<&FileHashes> {
        match &self.hash_state {
            HashState::Done(h) => Some(h),
            _ => None,
        }
    }

    pub fn drive_health(&self) -> Option<&DriveHealthReport> {
        match &self.health_state {
            HealthState::Loaded(report) => Some(report.as_ref()),
            _ => None,
        }
    }

    pub fn benchmark_report(&self) -> Option<&BenchmarkReport> {
        match &self.benchmark_state {
            BenchmarkState::Done(report) => Some(report),
            _ => None,
        }
    }

    pub fn set_benchmark_size(&mut self, size: BenchmarkSize, cx: &mut Context<Self>) {
        if matches!(self.benchmark_state, BenchmarkState::Running(_)) {
            return;
        }
        if self.benchmark_size != size {
            self.benchmark_size = size;
            cx.notify();
        }
    }

    pub fn available_tabs(&self) -> Vec<PropertiesTab> {
        match &self.target {
            PropertiesTarget::None => Vec::new(),
            PropertiesTarget::LocalPath(_) => {
                let mut tabs = vec![
                    PropertiesTab::General,
                    PropertiesTab::Permissions,
                    PropertiesTab::Details,
                ];
                if self
                    .file_props
                    .as_ref()
                    .is_some_and(|p| p.is_file && !p.symlink_broken)
                {
                    tabs.push(PropertiesTab::Checksums);
                }
                tabs
            }
            PropertiesTarget::MountedDrive { .. } => vec![
                PropertiesTab::General,
                PropertiesTab::Permissions,
                PropertiesTab::Details,
                PropertiesTab::Health,
                PropertiesTab::Benchmark,
            ],
            PropertiesTarget::UnmountedDrive(_) => vec![
                PropertiesTab::General,
                PropertiesTab::Details,
                PropertiesTab::Health,
            ],
            PropertiesTarget::MultiLocal(_) => vec![PropertiesTab::General],
            PropertiesTarget::Remote { .. } => vec![PropertiesTab::General, PropertiesTab::Details],
            PropertiesTarget::MultiRemote { .. } => vec![PropertiesTab::General],
        }
    }

    pub fn set_tab(&mut self, tab: PropertiesTab, cx: &mut Context<Self>) {
        if self.available_tabs().contains(&tab) && self.active_tab != tab {
            self.active_tab = tab;
            self.scroll_handle.set_offset(gpui::point(px(0.), px(0.)));
            if tab == PropertiesTab::Health && matches!(self.health_state, HealthState::Idle) {
                self.refresh_drive_health(cx);
            }
            cx.notify();
        }
    }

    fn cancel_background_jobs(&mut self) {
        self.size_cancel.store(true, Ordering::Relaxed);
        self.details_cancel.store(true, Ordering::Relaxed);
        self.hash_cancel.store(true, Ordering::Relaxed);
        self.benchmark_cancel.store(true, Ordering::Relaxed);
        self.load_task = None;
        self.size_task = None;
        self.details_task = None;
        self.hash_task = None;
        self.health_task = None;
        self.benchmark_task = None;
        self.size_running = false;
        self.details_loading = false;
    }

    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.cancel_background_jobs();
        self.generation = self.generation.wrapping_add(1);
        self.target = PropertiesTarget::None;
        self.file_props = None;
        self.drive_props = None;
        self.multi_summary = None;
        self.size_stats = None;
        self.content_details.clear();
        self.hash_state = HashState::Idle;
        self.health_state = HealthState::Idle;
        self.benchmark_state = BenchmarkState::Idle;
        self.load_error = None;
        self.action_error = None;
        self.saving = false;
        self.copied_hint = None;
        self.edited_unix_mode = None;
        self.initial_unix_mode = None;
        self.edited_windows_readonly = None;
        self.initial_windows_readonly = None;
        self.recursive_permissions = false;
        self.expected_hash_input.update(cx, |inp, cx| inp.clear(cx));
        cx.notify();
    }

    /// Opens Properties for a single local file or directory.
    pub fn open_local_path(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.begin_open(PropertiesTarget::LocalPath(path.clone()), cx);
        let generation = self.generation;

        self.load_task = Some(cx.spawn(async move |this, cx| {
            let p = path.clone();
            let result = cx
                .background_executor()
                .spawn(async move { inspect_path_properties(&p) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.loading_basic = false;
                match result {
                    Ok(props) => {
                        this.original_name = props.name.clone();
                        this.can_rename = props.parent.is_some();
                        let name = props.name.clone();
                        this.name_input.update(cx, |inp, cx| inp.set_text(name, cx));
                        this.initial_unix_mode = props.unix_permissions.as_ref().map(|u| u.mode);
                        this.edited_unix_mode = this.initial_unix_mode;
                        this.initial_windows_readonly =
                            props.windows_attributes.map(|w| w.readonly);
                        this.edited_windows_readonly = this.initial_windows_readonly;
                        let is_dir = props.is_dir;
                        let is_file = props.is_file && !props.symlink_broken;
                        let target_path = props.path.clone();
                        this.file_props = Some(props);
                        if is_dir {
                            this.start_dir_size_scan(vec![target_path], cx);
                        } else if is_file {
                            this.start_content_details(target_path, cx);
                        }
                    }
                    Err(err) => {
                        this.load_error =
                            Some(format!("Não foi possível ler as propriedades: {err}"));
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Opens Properties for multiple local files/folders.
    pub fn open_multi_local(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }
        if paths.len() == 1 {
            self.open_local_path(paths[0].clone(), cx);
            return;
        }
        self.begin_open(PropertiesTarget::MultiLocal(paths.clone()), cx);
        let generation = self.generation;
        let scan_paths = paths.clone();

        self.load_task = Some(cx.spawn(async move |this, cx| {
            let summary = cx
                .background_executor()
                .spawn(async move {
                    let first_parent = paths[0].parent().map(Path::to_path_buf);
                    let common_parent = if paths
                        .iter()
                        .all(|p| p.parent().map(Path::to_path_buf) == first_parent)
                    {
                        first_parent
                    } else {
                        None
                    };
                    let mount = inspect_mount_properties(&paths[0]);
                    let mut dirs = 0usize;
                    let mut files = 0usize;
                    for p in &paths {
                        if std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir()) {
                            dirs += 1;
                        } else {
                            files += 1;
                        }
                    }
                    MultiLocalSummary {
                        count: paths.len(),
                        common_parent,
                        mount,
                        file_count_immediate: files,
                        dir_count_immediate: dirs,
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.loading_basic = false;
                this.multi_summary = Some(summary);
                this.start_dir_size_scan(scan_paths, cx);
                cx.notify();
            });
        }));
    }

    /// Opens Properties for a mounted storage drive from the sidebar.
    pub fn open_mounted_drive(
        &mut self,
        mount_point: PathBuf,
        name: String,
        is_removable: bool,
        cx: &mut Context<Self>,
    ) {
        self.begin_open(
            PropertiesTarget::MountedDrive {
                mount_point: mount_point.clone(),
                name: name.clone(),
                is_removable,
            },
            cx,
        );
        let generation = self.generation;

        self.load_task = Some(cx.spawn(async move |this, cx| {
            let mp = mount_point.clone();
            let fallback = name.clone();
            let (drive, path_props) = cx
                .background_executor()
                .spawn(async move {
                    let drive = inspect_mounted_drive_properties(&mp, &fallback, is_removable);
                    let path_props = inspect_path_properties(&mp).ok();
                    (drive, path_props)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.loading_basic = false;
                this.original_name = drive.name.clone();
                this.can_rename = false;
                if let Some(ref props) = path_props {
                    this.initial_unix_mode = props.unix_permissions.as_ref().map(|u| u.mode);
                    this.edited_unix_mode = this.initial_unix_mode;
                    this.initial_windows_readonly = props.windows_attributes.map(|w| w.readonly);
                    this.edited_windows_readonly = this.initial_windows_readonly;
                }
                this.drive_props = Some(drive);
                this.file_props = path_props;
                this.refresh_drive_health(cx);
                cx.notify();
            });
        }));
    }

    /// Opens Properties for an unmounted removable drive from the sidebar.
    pub fn open_unmounted_drive(&mut self, drive: UnmountedDrive, cx: &mut Context<Self>) {
        self.begin_open(PropertiesTarget::UnmountedDrive(drive.clone()), cx);
        let generation = self.generation;

        self.load_task = Some(cx.spawn(async move |this, cx| {
            let props = cx
                .background_executor()
                .spawn(async move { inspect_unmounted_drive_properties(&drive) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.loading_basic = false;
                this.original_name = props.name.clone();
                this.can_rename = false;
                this.drive_props = Some(props);
                this.refresh_drive_health(cx);
                cx.notify();
            });
        }));
    }

    /// Opens Properties for a remote entry or remote current directory.
    pub fn open_remote(
        &mut self,
        location: Location,
        entry: Option<Entry>,
        is_dir: bool,
        cx: &mut Context<Self>,
    ) {
        let name = entry
            .as_ref()
            .map(Entry::display_name)
            .or_else(|| {
                location
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| location.path().display().to_string());
        self.begin_open(
            PropertiesTarget::Remote {
                location,
                entry,
                is_dir,
            },
            cx,
        );
        self.loading_basic = false;
        self.original_name = name;
        self.can_rename = false;
        cx.notify();
    }

    /// Opens Properties for multiple remote locations.
    pub fn open_multi_remote(
        &mut self,
        locations: Vec<Location>,
        total_known_bytes: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        self.begin_open(
            PropertiesTarget::MultiRemote {
                locations,
                total_known_bytes,
            },
            cx,
        );
        self.loading_basic = false;
        self.can_rename = false;
        cx.notify();
    }

    /// Refreshes basic metadata (e.g., after changing the default application in OpenWith).
    pub fn refresh_current(&mut self, cx: &mut Context<Self>) {
        match self.target.clone() {
            PropertiesTarget::LocalPath(path) => self.open_local_path(path, cx),
            PropertiesTarget::MultiLocal(paths) => self.open_multi_local(paths, cx),
            PropertiesTarget::MountedDrive {
                mount_point,
                name,
                is_removable,
            } => self.open_mounted_drive(mount_point, name, is_removable, cx),
            PropertiesTarget::UnmountedDrive(drive) => self.open_unmounted_drive(drive, cx),
            _ => {}
        }
    }

    fn begin_open(&mut self, target: PropertiesTarget, cx: &mut Context<Self>) {
        self.cancel_background_jobs();
        self.generation = self.generation.wrapping_add(1);
        self.target = target;
        self.active_tab = PropertiesTab::General;
        self.loading_basic = true;
        self.load_error = None;
        self.action_error = None;
        self.file_props = None;
        self.drive_props = None;
        self.multi_summary = None;
        self.size_stats = None;
        self.content_details.clear();
        self.hash_state = HashState::Idle;
        self.health_state = HealthState::Idle;
        self.benchmark_state = BenchmarkState::Idle;
        self.saving = false;
        self.copied_hint = None;
        self.can_rename = false;
        self.original_name.clear();
        self.edited_unix_mode = None;
        self.initial_unix_mode = None;
        self.edited_windows_readonly = None;
        self.initial_windows_readonly = None;
        self.recursive_permissions = false;
        self.name_input.update(cx, |inp, cx| inp.clear(cx));
        self.expected_hash_input.update(cx, |inp, cx| inp.clear(cx));
        self.scroll_handle.set_offset(gpui::point(px(0.), px(0.)));
        cx.notify();
    }

    /// Starts (or restarts) the cancellable recursive size calculation on a dedicated thread.
    pub fn start_dir_size_scan(&mut self, roots: Vec<PathBuf>, cx: &mut Context<Self>) {
        self.size_cancel.store(true, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        self.size_cancel = Arc::clone(&cancel);
        self.size_running = true;
        self.size_stats = Some(DirSizeStats::default());
        let generation = self.generation;

        let (tx, mut rx) = mpsc::unbounded::<DirSizeStats>();
        let worker_cancel = Arc::clone(&cancel);
        let _ = std::thread::Builder::new()
            .name("kwati-props-size".to_string())
            .spawn(move || {
                let final_stats = compute_dir_stats(&roots, &worker_cancel, |snapshot| {
                    let _ = tx.unbounded_send(snapshot.clone());
                });
                let _ = tx.unbounded_send(final_stats);
            });

        self.size_task = Some(cx.spawn(async move |this, cx| {
            while let Some(snapshot) = rx.next().await {
                let done = snapshot.completed || snapshot.cancelled;
                let ok = this
                    .update(cx, |this, cx| {
                        if this.generation != generation {
                            return;
                        }
                        this.size_stats = Some(snapshot);
                        if done {
                            this.size_running = false;
                        }
                        cx.notify();
                    })
                    .is_ok();
                if !ok || done {
                    break;
                }
            }
            let _ = this.update(cx, |this, cx| {
                if this.generation == generation {
                    this.size_running = false;
                    this.size_task = None;
                    cx.notify();
                }
            });
        }));
    }

    pub fn stop_dir_size_scan(&mut self, cx: &mut Context<Self>) {
        self.size_cancel.store(true, Ordering::Relaxed);
        self.size_running = false;
        if let Some(stats) = &mut self.size_stats {
            if !stats.completed {
                stats.cancelled = true;
            }
        }
        cx.notify();
    }

    fn start_content_details(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.details_cancel.store(true, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        self.details_cancel = Arc::clone(&cancel);
        self.details_loading = true;
        let generation = self.generation;

        let (tx, mut rx) = mpsc::unbounded::<Vec<DetailSection>>();
        let _ = std::thread::Builder::new()
            .name("kwati-props-meta".to_string())
            .spawn(move || {
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                let sections = inspect_content_details(&path, &cancel);
                let _ = tx.unbounded_send(sections);
            });

        self.details_task = Some(cx.spawn(async move |this, cx| {
            if let Some(sections) = rx.next().await {
                let _ = this.update(cx, |this, cx| {
                    if this.generation != generation {
                        return;
                    }
                    this.details_loading = false;
                    this.content_details = sections;
                    this.details_task = None;
                    cx.notify();
                });
            }
        }));
    }

    /// Starts streaming multi-algorithm checksum calculation for the active local file.
    pub fn start_hash_calculation(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self
            .file_props
            .as_ref()
            .filter(|p| p.is_file && !p.symlink_broken)
            .map(|p| p.path.clone())
        else {
            return;
        };
        let total = self.file_props.as_ref().map_or(0, |p| p.size_bytes);
        self.hash_cancel.store(true, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        self.hash_cancel = Arc::clone(&cancel);
        self.hash_state = HashState::Running(HashProgress {
            bytes_hashed: 0,
            total_bytes: total,
        });
        let generation = self.generation;

        enum HashMsg {
            Progress(HashProgress),
            Done(Result<Option<FileHashes>, String>),
        }

        let (tx, mut rx) = mpsc::unbounded::<HashMsg>();
        let worker_cancel = Arc::clone(&cancel);
        let _ = std::thread::Builder::new()
            .name("kwati-props-hash".to_string())
            .spawn(move || {
                let res = compute_file_hashes(&path, &worker_cancel, |progress| {
                    let _ = tx.unbounded_send(HashMsg::Progress(progress));
                })
                .map_err(|err| err.to_string());
                let _ = tx.unbounded_send(HashMsg::Done(res));
            });

        self.hash_task = Some(cx.spawn(async move |this, cx| {
            while let Some(msg) = rx.next().await {
                let stop = matches!(msg, HashMsg::Done(_));
                let ok = this
                    .update(cx, |this, cx| {
                        if this.generation != generation {
                            return;
                        }
                        match msg {
                            HashMsg::Progress(p) => {
                                this.hash_state = HashState::Running(p);
                            }
                            HashMsg::Done(Ok(Some(hashes))) => {
                                this.hash_state = HashState::Done(hashes);
                                this.hash_task = None;
                            }
                            HashMsg::Done(Ok(None)) => {
                                this.hash_state = HashState::Idle;
                                this.hash_task = None;
                            }
                            HashMsg::Done(Err(err)) => {
                                this.hash_state =
                                    HashState::Error(format!("Falha ao calcular hashes: {err}"));
                                this.hash_task = None;
                            }
                        }
                        cx.notify();
                    })
                    .is_ok();
                if !ok || stop {
                    break;
                }
            }
        }));
        cx.notify();
    }

    pub fn stop_hash_calculation(&mut self, cx: &mut Context<Self>) {
        self.hash_cancel.store(true, Ordering::Relaxed);
        if matches!(self.hash_state, HashState::Running(_)) {
            self.hash_state = HashState::Idle;
        }
        cx.notify();
    }

    /// Queries SMART / NVMe drive health off the UI thread (CrystalDiskInfo-style).
    pub fn refresh_drive_health(&mut self, cx: &mut Context<Self>) {
        let (mount_point, device) = match &self.target {
            PropertiesTarget::MountedDrive { mount_point, .. } => (
                Some(mount_point.clone()),
                self.drive_props
                    .as_ref()
                    .and_then(|d| d.hardware.device.clone()),
            ),
            PropertiesTarget::UnmountedDrive(unmounted) => (
                None,
                (!unmounted.device.is_empty()).then(|| unmounted.device.clone()),
            ),
            _ => return,
        };

        self.health_state = HealthState::Loading;
        let generation = self.generation;
        let (tx, mut rx) = mpsc::unbounded::<DriveHealthReport>();

        let _ = std::thread::Builder::new()
            .name("kwati-drive-health".into())
            .spawn(move || {
                let report = inspect_drive_health(mount_point.as_deref(), device.as_deref());
                let _ = tx.unbounded_send(report);
            });

        self.health_task = Some(cx.spawn(async move |this, cx| {
            if let Some(report) = rx.next().await {
                let _ = this.update(cx, |this, cx| {
                    if this.generation != generation {
                        return;
                    }
                    this.health_state = HealthState::Loaded(Box::new(report));
                    this.health_task = None;
                    cx.notify();
                });
            }
        }));
        cx.notify();
    }

    /// Starts the cancellable CrystalDiskMark 8-style benchmark on a dedicated worker thread.
    pub fn start_drive_benchmark(&mut self, cx: &mut Context<Self>) {
        let PropertiesTarget::MountedDrive { mount_point, .. } = &self.target else {
            return;
        };
        let mount_point = mount_point.clone();
        let size = self.benchmark_size;

        self.benchmark_cancel.store(true, Ordering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        self.benchmark_cancel = Arc::clone(&cancel);

        let initial_rows = BenchmarkRowKind::ALL
            .into_iter()
            .map(BenchmarkRowResult::empty)
            .collect();
        self.benchmark_state = BenchmarkState::Running(BenchmarkProgress {
            completed_steps: 0,
            total_steps: 8,
            current_label: format!("Preparando arquivo de teste ({})…", size.label()),
            rows: initial_rows,
            direct_io: false,
        });

        let generation = self.generation;
        enum BenchMsg {
            Progress(BenchmarkProgress),
            Done(std::io::Result<Option<BenchmarkReport>>),
        }
        let (tx, mut rx) = mpsc::unbounded::<BenchMsg>();

        let _ = std::thread::Builder::new()
            .name("kwati-drive-bench".into())
            .spawn(move || {
                let tx_prog = tx.clone();
                let res = run_drive_benchmark(&mount_point, size, &cancel, move |p| {
                    let _ = tx_prog.unbounded_send(BenchMsg::Progress(p));
                });
                let _ = tx.unbounded_send(BenchMsg::Done(res));
            });

        self.benchmark_task = Some(cx.spawn(async move |this, cx| {
            while let Some(msg) = rx.next().await {
                let stop = matches!(msg, BenchMsg::Done(_));
                let ok = this
                    .update(cx, |this, cx| {
                        if this.generation != generation {
                            return;
                        }
                        match msg {
                            BenchMsg::Progress(p) => {
                                this.benchmark_state = BenchmarkState::Running(p);
                            }
                            BenchMsg::Done(Ok(Some(report))) => {
                                this.benchmark_state = BenchmarkState::Done(report);
                                this.benchmark_task = None;
                            }
                            BenchMsg::Done(Ok(None)) => {
                                this.benchmark_state = BenchmarkState::Idle;
                                this.benchmark_task = None;
                            }
                            BenchMsg::Done(Err(err)) => {
                                this.benchmark_state = BenchmarkState::Error(err.to_string());
                                this.benchmark_task = None;
                            }
                        }
                        cx.notify();
                    })
                    .is_ok();
                if !ok || stop {
                    break;
                }
            }
        }));
        cx.notify();
    }

    /// Cancels an active benchmark run and deletes its temporary test file.
    pub fn stop_drive_benchmark(&mut self, cx: &mut Context<Self>) {
        self.benchmark_cancel.store(true, Ordering::Relaxed);
        if matches!(self.benchmark_state, BenchmarkState::Running(_)) {
            self.benchmark_state = BenchmarkState::Idle;
        }
        cx.notify();
    }

    pub fn has_pending_changes(&self, cx: &gpui::App) -> bool {
        let name_dirty = self.can_rename && {
            let current = self.name_input.read(cx).text().trim();
            !current.is_empty() && current != self.original_name
        };
        let unix_dirty = self.edited_unix_mode != self.initial_unix_mode
            || (self.recursive_permissions
                && self.file_props.as_ref().is_some_and(|p| {
                    p.is_dir && p.unix_permissions.as_ref().is_some_and(|u| u.can_modify)
                }));
        let win_dirty = self.edited_windows_readonly != self.initial_windows_readonly;
        name_dirty || unix_dirty || win_dirty
    }

    pub fn toggle_unix_bit(&mut self, bit: u32, cx: &mut Context<Self>) {
        let can_modify = self
            .file_props
            .as_ref()
            .and_then(|p| p.unix_permissions.as_ref())
            .is_some_and(|u| u.can_modify);
        if !can_modify {
            return;
        }
        if let Some(mode) = &mut self.edited_unix_mode {
            *mode ^= bit;
            self.action_error = None;
            cx.notify();
        }
    }

    /// Commits pending rename and/or permission changes, closing the modal if `close_after` is true.
    pub fn apply_changes(&mut self, close_after: bool, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        if !self.has_pending_changes(cx) {
            if close_after {
                self.close(cx);
            }
            return;
        }

        let Some(base_path) = self.file_props.as_ref().map(|p| p.path.clone()) else {
            if close_after {
                self.close(cx);
            }
            return;
        };

        let new_name = if self.can_rename {
            let text = self.name_input.read(cx).text().trim().to_string();
            if text != self.original_name {
                if let Err(err) = validate_entry_name(&text) {
                    self.action_error = Some(err);
                    cx.notify();
                    return;
                }
                Some(text)
            } else {
                None
            }
        } else {
            None
        };

        let unix_mode_to_apply =
            if self.edited_unix_mode != self.initial_unix_mode || self.recursive_permissions {
                self.edited_unix_mode
            } else {
                None
            };
        let recursive = self.recursive_permissions;
        let win_readonly_to_apply = if self.edited_windows_readonly != self.initial_windows_readonly
        {
            self.edited_windows_readonly
        } else {
            None
        };

        self.saving = true;
        self.action_error = None;
        let generation = self.generation;
        let cancel = Arc::new(AtomicBool::new(false));
        cx.notify();

        cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    let mut final_path = base_path.clone();
                    if let Some(ref name) = new_name {
                        rename_entry(&base_path, name)
                            .map_err(|err| format!("Falha ao renomear: {err}"))?;
                        if let Some(parent) = base_path.parent() {
                            final_path = parent.join(name);
                        }
                    }
                    if let Some(mode) = unix_mode_to_apply {
                        apply_unix_permissions(&final_path, mode, recursive, &cancel)
                            .map_err(|err| format!("Falha ao aplicar permissões: {err}"))?;
                    }
                    if let Some(ro) = win_readonly_to_apply {
                        apply_windows_readonly(&final_path, ro)
                            .map_err(|err| format!("Falha ao atualizar atributo: {err}"))?;
                    }
                    Ok::<PathBuf, String>(final_path)
                })
                .await;

            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.saving = false;
                match outcome {
                    Ok(final_path) => {
                        this.app_state.update(cx, |state, cx| {
                            state.refresh_current();
                            state.set_completion_status("Propriedades atualizadas");
                            cx.notify();
                        });
                        if close_after {
                            this.close(cx);
                        } else if matches!(this.target, PropertiesTarget::LocalPath(_)) {
                            this.open_local_path(final_path, cx);
                        } else {
                            this.refresh_current(cx);
                        }
                    }
                    Err(err) => {
                        this.action_error = Some(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn copy_text(&mut self, label: &str, text: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.copied_hint = Some((format!("{label} copiado"), Instant::now()));
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "escape" => {
                cx.stop_propagation();
                self.close(cx);
            }
            "tab" if event.keystroke.modifiers.control => {
                cx.stop_propagation();
                let tabs = self.available_tabs();
                if let Some(pos) = tabs.iter().position(|t| *t == self.active_tab) {
                    let next = if event.keystroke.modifiers.shift {
                        (pos + tabs.len() - 1) % tabs.len()
                    } else {
                        (pos + 1) % tabs.len()
                    };
                    self.set_tab(tabs[next], cx);
                }
            }
            "enter" if !self.saving => {
                let name_focused = self.name_input.read(cx).focus_handle.is_focused(_window);
                let hash_focused = self
                    .expected_hash_input
                    .read(cx)
                    .focus_handle
                    .is_focused(_window);
                if name_focused || !hash_focused {
                    cx.stop_propagation();
                    self.apply_changes(true, cx);
                }
            }
            _ => {}
        }
    }

    fn dialog_title(&self) -> String {
        match &self.target {
            PropertiesTarget::None => "Propriedades".to_string(),
            PropertiesTarget::LocalPath(p) => {
                let name = self
                    .file_props
                    .as_ref()
                    .map(|fp| fp.name.as_str())
                    .or_else(|| p.file_name().and_then(|n| n.to_str()))
                    .unwrap_or("Item");
                format!("Propriedades — {name}")
            }
            PropertiesTarget::MultiLocal(paths) => {
                format!(
                    "Propriedades — {} itens",
                    format_count_pt(paths.len() as u64)
                )
            }
            PropertiesTarget::MountedDrive { name, .. } => {
                let n = self
                    .drive_props
                    .as_ref()
                    .map(|d| d.name.as_str())
                    .unwrap_or(name.as_str());
                format!("Propriedades — {n}")
            }
            PropertiesTarget::UnmountedDrive(drive) => {
                format!("Propriedades — {}", drive.name)
            }
            PropertiesTarget::Remote { .. } => {
                format!("Propriedades — {}", self.original_name)
            }
            PropertiesTarget::MultiRemote { locations, .. } => {
                format!(
                    "Propriedades — {} itens remotos",
                    format_count_pt(locations.len() as u64)
                )
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_row(
        &self,
        label: impl Into<SharedString>,
        value: impl Into<SharedString>,
        is_mono: bool,
        copy_id: Option<(&'static str, String)>,
        theme: &Theme,
        fonts: &Fonts,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let label_str: SharedString = label.into();
        let value_str: SharedString = value.into();
        let mut val_row = div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_start()
            .justify_between()
            .gap(space::S8)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .when(is_mono, |el| el.text_data(fonts))
                    .text_color(theme.text)
                    .child(value_str),
            );

        if let Some((id_tag, copy_val)) = copy_id {
            let copy_label = label_str.to_string();
            val_row = val_row.child(
                div()
                    .id(SharedString::from(format!("props-copy-{id_tag}")))
                    .px(space::S4)
                    .py(px(1.))
                    .rounded(radius::PART)
                    .cursor_pointer()
                    .hover(|s| s.bg(theme.surface_raised))
                    .tooltip(Tooltip::text(format!("Copiar {copy_label}")))
                    .child(icon(IconName::Copy).text_color(theme.text_muted))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.copy_text(&copy_label, copy_val.clone(), cx);
                        }),
                    ),
            );
        }

        div()
            .flex()
            .items_start()
            .gap(space::S8)
            .text_body()
            .line_height(ROW_LINE_HEIGHT)
            .child(
                div()
                    .w(LABEL_COL_W)
                    .flex_none()
                    .text_color(theme.text_muted)
                    .child(label_str),
            )
            .child(val_row)
            .into_any_element()
    }

    fn render_divider(&self, theme: &Theme) -> AnyElement {
        div()
            .h(px(1.))
            .w_full()
            .my(space::S8)
            .bg(theme.border)
            .into_any_element()
    }

    fn render_badge(&self, text: &str, color: gpui::Rgba, theme: &Theme) -> AnyElement {
        div()
            .px(space::S8)
            .py(px(1.))
            .rounded(radius::PART)
            .bg(theme.surface_raised)
            .border_1()
            .border_color(theme.border)
            .text_label()
            .text_color(color)
            .child(text.to_string())
            .into_any_element()
    }

    fn render_mount_block(
        &self,
        mount: &MountProperties,
        theme: &Theme,
        fonts: &Fonts,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let used_ratio = mount.used_ratio();
        let bar_color = if used_ratio.is_some_and(|r| r > 0.9) {
            theme.danger
        } else {
            theme.accent
        };

        let mut col = div()
            .flex()
            .flex_col()
            .gap(space::S8)
            .child(self.render_row(
                "Sistema de arquivos",
                mount.filesystem_type.clone(),
                true,
                None,
                theme,
                fonts,
                cx,
            ))
            .child(self.render_row(
                "Montado em",
                mount.mount_point.display().to_string(),
                true,
                Some(("mount-point", mount.mount_point.display().to_string())),
                theme,
                fonts,
                cx,
            ));

        if !mount.mounted_from.is_empty() {
            col = col.child(self.render_row(
                "Montado de",
                mount.mounted_from.clone(),
                true,
                Some(("mounted-from", mount.mounted_from.clone())),
                theme,
                fonts,
                cx,
            ));
        }

        if mount.total_bytes > 0 {
            let summary = mount.free_space_summary();
            col = col.child(
                div()
                    .flex()
                    .items_center()
                    .gap(space::S8)
                    .text_body()
                    .line_height(ROW_LINE_HEIGHT)
                    .child(
                        div()
                            .w(LABEL_COL_W)
                            .flex_none()
                            .text_color(theme.text_muted)
                            .child("Espaço livre"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .flex_col()
                            .gap(space::S4)
                            .child(
                                div()
                                    .w_full()
                                    .h(px(6.))
                                    .rounded_full()
                                    .bg(theme.surface_raised)
                                    .border_1()
                                    .border_color(theme.border)
                                    .overflow_hidden()
                                    .when_some(used_ratio, |track, ratio| {
                                        track.child(div().w(relative(ratio)).h_full().bg(bar_color))
                                    }),
                            )
                            .child(div().text_data(fonts).text_color(theme.text).child(summary)),
                    ),
            );
        }

        col.into_any_element()
    }

    fn render_general_tab(
        &mut self,
        theme: &Theme,
        fonts: &Fonts,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.loading_basic {
            return div()
                .py(space::S24)
                .text_body()
                .text_color(theme.text_muted)
                .child("Carregando propriedades…")
                .into_any_element();
        }
        if let Some(err) = &self.load_error {
            return div()
                .py(space::S16)
                .text_body()
                .text_color(theme.danger)
                .child(err.clone())
                .into_any_element();
        }

        match self.target.clone() {
            PropertiesTarget::LocalPath(_) => self.render_general_local(theme, fonts, cx),
            PropertiesTarget::MultiLocal(_) => self.render_general_multi_local(theme, fonts, cx),
            PropertiesTarget::MountedDrive { .. } | PropertiesTarget::UnmountedDrive(_) => {
                self.render_general_drive(theme, fonts, cx)
            }
            PropertiesTarget::Remote {
                location,
                entry,
                is_dir,
            } => self.render_general_remote(&location, entry.as_ref(), is_dir, theme, fonts, cx),
            PropertiesTarget::MultiRemote {
                locations,
                total_known_bytes,
            } => self.render_general_multi_remote(&locations, total_known_bytes, theme, fonts, cx),
            PropertiesTarget::None => div().into_any_element(),
        }
    }

    fn render_general_local(
        &mut self,
        theme: &Theme,
        fonts: &Fonts,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(props) = self.file_props.clone() else {
            return div().into_any_element();
        };
        let (icon_prefs, icon_resolver) = {
            let state = self.app_state.read(cx);
            (
                state.icon_preferences().into_owned(),
                state.icon_resolver.clone(),
            )
        };
        let icon_name =
            crate::components::icon_for_with(&props.path, props.is_dir, &self.special_folders);
        let extension = props
            .path
            .file_name()
            .and_then(|name| entry_extension(&icon_prefs, &name.to_string_lossy(), props.is_dir));
        let icon_color = resolve_entry_color(
            icon_name.key_name(),
            extension.as_deref(),
            &icon_prefs,
            theme,
        );
        let icon_el = resolved_entry_icon(
            icon_name,
            extension.as_deref(),
            IconMotion::Rest,
            px(44.),
            icon_color,
            &icon_prefs,
            &icon_resolver,
        );

        let mut badges: Vec<AnyElement> = Vec::new();
        if props.is_symlink {
            if props.symlink_broken {
                badges.push(self.render_badge("Link quebrado", theme.danger, theme));
            } else {
                badges.push(self.render_badge("Link simbólico", theme.accent, theme));
            }
        }
        if props.is_hidden {
            badges.push(self.render_badge("Oculto", theme.text_muted, theme));
        }
        if props.is_executable {
            badges.push(self.render_badge("Executável", theme.secondary, theme));
        }
        if props.access == Some(FileAccess::ReadOnly) {
            badges.push(self.render_badge("Somente leitura", theme.warning, theme));
        }
        if props.is_sparse {
            badges.push(self.render_badge("Arquivo esparso", theme.text_muted, theme));
        }

        let header = div()
            .flex()
            .items_center()
            .gap(space::S16)
            .child(
                div()
                    .size(px(56.))
                    .flex_none()
                    .rounded(radius::CONTROL)
                    .bg(theme.surface_raised)
                    .border_1()
                    .border_color(theme.border)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon_el),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .flex_col()
                    .gap(space::S4)
                    .child(if self.can_rename {
                        self.name_input.clone().into_any_element()
                    } else {
                        div()
                            .text_title()
                            .text_color(theme.text)
                            .ellipsize()
                            .child(props.name.clone())
                            .into_any_element()
                    })
                    .when(!badges.is_empty(), |el| {
                        el.child(div().flex().flex_wrap().gap(space::S4).children(badges))
                    }),
            );

        let type_text = match &props.mime_type {
            Some(mime) => format!("{} ({mime})", props.type_label),
            None => props.type_label.clone(),
        };

        let mut body = div()
            .flex()
            .flex_col()
            .gap(space::S8)
            .child(header)
            .child(self.render_divider(theme))
            .child(self.render_row("Tipo", type_text, false, None, theme, fonts, cx));

        // "Abrir com" row + Alterar... button
        if !props.symlink_broken {
            let app_label = props
                .default_app
                .as_ref()
                .map(|a| a.name.clone())
                .unwrap_or_else(|| "Nenhum padrão definido".to_string());
            let open_with_path = props.path.clone();
            let change_focus = self.focus_handle.clone();
            let this_entity = cx.entity().clone();
            body = body.child(
                div()
                    .flex()
                    .items_center()
                    .gap(space::S8)
                    .text_body()
                    .line_height(ROW_LINE_HEIGHT)
                    .child(
                        div()
                            .w(LABEL_COL_W)
                            .flex_none()
                            .text_color(theme.text_muted)
                            .child("Abrir com"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .justify_between()
                            .gap(space::S8)
                            .child(
                                div()
                                    .flex_1()
                                    .ellipsize()
                                    .text_color(theme.text)
                                    .child(app_label),
                            )
                            .child(ui_button(
                                "props-change-open-with",
                                "Alterar…",
                                UiButtonTone::Secondary,
                                &change_focus,
                                false,
                                theme,
                                move |_, cx| {
                                    this_entity.update(cx, |_, cx| {
                                        cx.emit(PropertiesViewEvent::OpenWith(
                                            open_with_path.clone(),
                                        ));
                                    });
                                },
                            )),
                    ),
            );
        }

        // Location & symlink target
        let loc_text = props
            .parent
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| props.path.display().to_string());
        body = body.child(self.render_row(
            "Localização",
            loc_text.clone(),
            true,
            Some(("location", props.path.display().to_string())),
            theme,
            fonts,
            cx,
        ));

        if let Some(target) = &props.symlink_target {
            let target_str = target.display().to_string();
            body = body.child(self.render_row(
                "Destino do link",
                target_str.clone(),
                true,
                Some(("symlink-target", target_str)),
                theme,
                fonts,
                cx,
            ));
            if let Some(resolved) = &props.symlink_resolved {
                if resolved != target {
                    let res_str = resolved.display().to_string();
                    body = body.child(self.render_row(
                        "Destino real",
                        res_str.clone(),
                        true,
                        Some(("symlink-resolved", res_str)),
                        theme,
                        fonts,
                        cx,
                    ));
                }
            }
        }

        // Size & Size on disk
        if props.is_dir {
            let stats = self.size_stats.clone().unwrap_or_default();
            let size_line = if self.size_running && stats.file_count == 0 && stats.dir_count == 0 {
                "Calculando…".to_string()
            } else {
                let mut s = format_size_with_bytes(stats.total_bytes);
                if self.size_running {
                    s.push_str(" (calculando…)");
                } else if stats.cancelled {
                    s.push_str(" (interrompido)");
                }
                s
            };
            let counts_line = stats.items_summary();
            let disk_line = format_size_with_bytes(stats.size_on_disk_bytes);

            body = body
                .child(
                    div()
                        .flex()
                        .items_start()
                        .gap(space::S8)
                        .text_body()
                        .line_height(ROW_LINE_HEIGHT)
                        .child(
                            div()
                                .w(LABEL_COL_W)
                                .flex_none()
                                .text_color(theme.text_muted)
                                .child("Tamanho"),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_1()
                                .min_w_0()
                                .flex_col()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .text_data(fonts)
                                        .text_color(theme.text)
                                        .child(size_line),
                                )
                                .child(
                                    div()
                                        .text_body()
                                        .text_color(theme.text_muted)
                                        .child(counts_line),
                                ),
                        ),
                )
                .child(self.render_row(
                    "Tamanho em disco",
                    disk_line,
                    true,
                    None,
                    theme,
                    fonts,
                    cx,
                ));

            let scan_path = props.path.clone();
            let is_running = self.size_running;
            let focus = self.focus_handle.clone();
            let this_entity = cx.entity().clone();
            let this_stop = cx.entity().clone();
            body = body.child(
                div()
                    .flex()
                    .items_center()
                    .gap(space::S8)
                    .pl(LABEL_COL_W + space::S8)
                    .child(ui_button(
                        "props-dir-refresh",
                        "Atualizar",
                        UiButtonTone::Secondary,
                        &focus,
                        false,
                        theme,
                        move |_, cx| {
                            this_entity.update(cx, |this, cx| {
                                this.start_dir_size_scan(vec![scan_path.clone()], cx);
                            });
                        },
                    ))
                    .when(is_running, |row| {
                        row.child(ui_button(
                            "props-dir-stop",
                            "Parar",
                            UiButtonTone::Ghost,
                            &focus,
                            false,
                            theme,
                            move |_, cx| {
                                this_stop.update(cx, |this, cx| {
                                    this.stop_dir_size_scan(cx);
                                });
                            },
                        ))
                    }),
            );
        } else {
            body = body.child(self.render_row(
                "Tamanho",
                format_size_with_bytes(props.size_bytes),
                true,
                None,
                theme,
                fonts,
                cx,
            ));
            if let Some(disk) = props.size_on_disk_bytes {
                body = body.child(self.render_row(
                    "Tamanho em disco",
                    format_size_with_bytes(disk),
                    true,
                    None,
                    theme,
                    fonts,
                    cx,
                ));
            }
        }

        // Timestamps
        body = body
            .child(self.render_divider(theme))
            .child(self.render_row(
                "Criado em",
                format_date_full(props.created, &Local),
                true,
                None,
                theme,
                fonts,
                cx,
            ))
            .child(self.render_row(
                "Modificado em",
                format_date_full(props.modified, &Local),
                true,
                None,
                theme,
                fonts,
                cx,
            ))
            .child(self.render_row(
                "Acessado em",
                format_date_full(props.accessed, &Local),
                true,
                None,
                theme,
                fonts,
                cx,
            ));

        if props.changed.is_some() {
            body = body.child(self.render_row(
                "Metadados alterados",
                format_date_full(props.changed, &Local),
                true,
                None,
                theme,
                fonts,
                cx,
            ));
        }

        // Filesystem / Mount block
        if let Some(ref mount) = props.mount {
            body = body
                .child(self.render_divider(theme))
                .child(self.render_mount_block(mount, theme, fonts, cx));
        }

        body.into_any_element()
    }

    fn render_general_multi_local(
        &mut self,
        theme: &Theme,
        fonts: &Fonts,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(summary) = self.multi_summary.clone() else {
            return div().into_any_element();
        };
        let stats = self.size_stats.clone().unwrap_or_default();
        let subtitle = match (summary.file_count_immediate, summary.dir_count_immediate) {
            (f, 0) => format!("{} arquivos selecionados", format_count_pt(f as u64)),
            (0, d) => format!("{} pastas selecionadas", format_count_pt(d as u64)),
            (f, d) => format!(
                "{} arquivos, {} pastas selecionados",
                format_count_pt(f as u64),
                format_count_pt(d as u64)
            ),
        };

        let mut size_line = format_size_with_bytes(stats.total_bytes);
        if self.size_running {
            size_line.push_str(" (calculando…)");
        } else if stats.cancelled {
            size_line.push_str(" (interrompido)");
        }

        let mut body = div()
            .flex()
            .flex_col()
            .gap(space::S8)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(space::S16)
                    .child(
                        div()
                            .size(px(56.))
                            .flex_none()
                            .rounded(radius::CONTROL)
                            .bg(theme.surface_raised)
                            .border_1()
                            .border_color(theme.border)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(animated_icon_sized(
                                IconName::Copy,
                                IconMotion::Rest,
                                px(32.),
                                theme.accent,
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(space::S4)
                            .child(div().text_title().text_color(theme.text).child(format!(
                                "{} itens selecionados",
                                format_count_pt(summary.count as u64)
                            )))
                            .child(
                                div()
                                    .text_body()
                                    .text_color(theme.text_muted)
                                    .child(subtitle),
                            ),
                    ),
            )
            .child(self.render_divider(theme));

        if let Some(parent) = &summary.common_parent {
            let p_str = parent.display().to_string();
            body = body.child(self.render_row(
                "Localização",
                p_str.clone(),
                true,
                Some(("multi-location", p_str)),
                theme,
                fonts,
                cx,
            ));
        }

        body = body
            .child(self.render_row("Tamanho total", size_line, true, None, theme, fonts, cx))
            .child(self.render_row(
                "Conteúdo total",
                stats.items_summary(),
                false,
                None,
                theme,
                fonts,
                cx,
            ))
            .child(self.render_row(
                "Tamanho em disco",
                format_size_with_bytes(stats.size_on_disk_bytes),
                true,
                None,
                theme,
                fonts,
                cx,
            ));

        if let PropertiesTarget::MultiLocal(paths) = self.target.clone() {
            let focus = self.focus_handle.clone();
            let this_ref = cx.entity().clone();
            let this_stop = cx.entity().clone();
            let is_running = self.size_running;
            body = body.child(
                div()
                    .flex()
                    .items_center()
                    .gap(space::S8)
                    .pl(LABEL_COL_W + space::S8)
                    .child(ui_button(
                        "props-multi-refresh",
                        "Atualizar",
                        UiButtonTone::Secondary,
                        &focus,
                        false,
                        theme,
                        move |_, cx| {
                            this_ref.update(cx, |this, cx| {
                                this.start_dir_size_scan(paths.clone(), cx);
                            });
                        },
                    ))
                    .when(is_running, |row| {
                        row.child(ui_button(
                            "props-multi-stop",
                            "Parar",
                            UiButtonTone::Ghost,
                            &focus,
                            false,
                            theme,
                            move |_, cx| {
                                this_stop.update(cx, |this, cx| this.stop_dir_size_scan(cx));
                            },
                        ))
                    }),
            );
        }

        if let Some(ref mount) = summary.mount {
            body = body
                .child(self.render_divider(theme))
                .child(self.render_mount_block(mount, theme, fonts, cx));
        }

        body.into_any_element()
    }

    fn render_general_drive(
        &mut self,
        theme: &Theme,
        fonts: &Fonts,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(drive) = self.drive_props.clone() else {
            return div().into_any_element();
        };

        let mut badges: Vec<AnyElement> = Vec::new();
        if drive.is_mounted {
            badges.push(self.render_badge("Montada", theme.secondary, theme));
        } else {
            badges.push(self.render_badge("Não montada", theme.text_muted, theme));
        }
        if drive.hardware.removable {
            badges.push(self.render_badge("Removível", theme.accent, theme));
        }
        if let Some(kind) = &drive.hardware.disk_kind {
            if kind != "Desconhecido" {
                badges.push(self.render_badge(kind, theme.text, theme));
            }
        }
        if drive.mount.as_ref().is_some_and(|m| m.is_read_only) {
            badges.push(self.render_badge("Somente leitura", theme.warning, theme));
        }

        let header = div()
            .flex()
            .items_center()
            .gap(space::S16)
            .child(
                div()
                    .size(px(56.))
                    .flex_none()
                    .rounded(radius::CONTROL)
                    .bg(theme.surface_raised)
                    .border_1()
                    .border_color(theme.border)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(animated_icon_sized(
                        IconName::Drive,
                        IconMotion::Rest,
                        px(36.),
                        if drive.is_mounted {
                            theme.accent
                        } else {
                            theme.text_muted
                        },
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .flex_col()
                    .gap(space::S4)
                    .child(
                        div()
                            .text_title()
                            .text_color(theme.text)
                            .ellipsize()
                            .child(drive.name.clone()),
                    )
                    .child(div().flex().flex_wrap().gap(space::S4).children(badges)),
            );

        let mut body = div()
            .flex()
            .flex_col()
            .gap(space::S8)
            .child(header)
            .child(self.render_divider(theme));

        if let Some(dev) = &drive.hardware.device {
            body = body.child(self.render_row(
                "Dispositivo",
                dev.clone(),
                true,
                Some(("drive-device", dev.clone())),
                theme,
                fonts,
                cx,
            ));
        }
        if let Some(label) = &drive.hardware.label {
            body =
                body.child(self.render_row("Rótulo", label.clone(), false, None, theme, fonts, cx));
        }
        if let Some(uuid) = &drive.hardware.uuid {
            body = body.child(self.render_row(
                "UUID",
                uuid.clone(),
                true,
                Some(("drive-uuid", uuid.clone())),
                theme,
                fonts,
                cx,
            ));
        }

        if let Some(ref mount) = drive.mount {
            body = body
                .child(self.render_divider(theme))
                .child(self.render_mount_block(mount, theme, fonts, cx));
            if mount.total_bytes > 0 {
                body = body
                    .child(self.render_row(
                        "Capacidade total",
                        format_size_with_bytes(mount.total_bytes),
                        true,
                        None,
                        theme,
                        fonts,
                        cx,
                    ))
                    .child(self.render_row(
                        "Espaço usado",
                        format_size_with_bytes(mount.used_bytes()),
                        true,
                        None,
                        theme,
                        fonts,
                        cx,
                    ))
                    .child(self.render_row(
                        "Disponível",
                        format_size_with_bytes(mount.available_bytes),
                        true,
                        None,
                        theme,
                        fonts,
                        cx,
                    ));
            }
        } else {
            if let Some(fs) = &drive.unmounted_filesystem {
                body = body.child(self.render_row(
                    "Sistema de arquivos",
                    fs.clone(),
                    true,
                    None,
                    theme,
                    fonts,
                    cx,
                ));
            }
            if let Some(total) = drive.unmounted_total_bytes {
                body = body.child(self.render_row(
                    "Capacidade total",
                    format_size_with_bytes(total),
                    true,
                    None,
                    theme,
                    fonts,
                    cx,
                ));
            }
        }

        // Quick action button for removable/unmounted drives
        let focus = self.focus_handle.clone();
        match self.target.clone() {
            PropertiesTarget::UnmountedDrive(unmounted) => {
                let this_entity = cx.entity().clone();
                body =
                    body.child(self.render_divider(theme))
                        .child(div().flex().justify_end().child(ui_button(
                            "props-mount-drive",
                            "Montar unidade",
                            UiButtonTone::Secondary,
                            &focus,
                            false,
                            theme,
                            move |_, cx| {
                                this_entity.update(cx, |this, cx| {
                                    cx.emit(PropertiesViewEvent::MountDrive(unmounted.clone()));
                                    this.close(cx);
                                });
                            },
                        )));
            }
            PropertiesTarget::MountedDrive {
                mount_point,
                name,
                is_removable: true,
            } => {
                let this_entity = cx.entity().clone();
                body =
                    body.child(self.render_divider(theme))
                        .child(div().flex().justify_end().child(ui_button(
                            "props-eject-drive",
                            "Ejetar com segurança",
                            UiButtonTone::Secondary,
                            &focus,
                            false,
                            theme,
                            move |_, cx| {
                                this_entity.update(cx, |this, cx| {
                                    cx.emit(PropertiesViewEvent::EjectDrive {
                                        mount_point: mount_point.clone(),
                                        name: name.clone(),
                                    });
                                    this.close(cx);
                                });
                            },
                        )));
            }
            _ => {}
        }

        body.into_any_element()
    }

    fn render_general_remote(
        &self,
        location: &Location,
        entry: Option<&Entry>,
        is_dir: bool,
        theme: &Theme,
        fonts: &Fonts,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let icon_name = if is_dir {
            IconName::FolderNetwork
        } else {
            IconName::File
        };
        let path_str = location.path().display().to_string();
        let parent_str = location
            .path()
            .parent()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "/".to_string());

        let mut body = div()
            .flex()
            .flex_col()
            .gap(space::S8)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(space::S16)
                    .child(
                        div()
                            .size(px(56.))
                            .flex_none()
                            .rounded(radius::CONTROL)
                            .bg(theme.surface_raised)
                            .border_1()
                            .border_color(theme.border)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(animated_icon_sized(
                                icon_name,
                                IconMotion::Rest,
                                px(36.),
                                theme.accent,
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .flex_col()
                            .gap(space::S4)
                            .child(
                                div()
                                    .text_title()
                                    .text_color(theme.text)
                                    .ellipsize()
                                    .child(self.original_name.clone()),
                            )
                            .child(self.render_badge("Remoto", theme.accent, theme)),
                    ),
            )
            .child(self.render_divider(theme))
            .child(self.render_row(
                "Tipo",
                if is_dir {
                    "Pasta remota"
                } else {
                    "Arquivo remoto"
                },
                false,
                None,
                theme,
                fonts,
                cx,
            ))
            .child(self.render_row(
                "Localização",
                parent_str,
                true,
                Some(("remote-path", path_str)),
                theme,
                fonts,
                cx,
            ));

        if let Some(entry) = entry {
            if let Some(size) = entry.size {
                body = body.child(self.render_row(
                    "Tamanho",
                    format_size_with_bytes(size),
                    true,
                    None,
                    theme,
                    fonts,
                    cx,
                ));
            }
            body = body
                .child(self.render_divider(theme))
                .child(self.render_row(
                    "Criado em",
                    format_date_full(entry.created, &Local),
                    true,
                    None,
                    theme,
                    fonts,
                    cx,
                ))
                .child(self.render_row(
                    "Modificado em",
                    format_date_full(entry.modified, &Local),
                    true,
                    None,
                    theme,
                    fonts,
                    cx,
                ))
                .child(self.render_row(
                    "Acessado em",
                    format_date_full(entry.accessed, &Local),
                    true,
                    None,
                    theme,
                    fonts,
                    cx,
                ));
        }

        body.into_any_element()
    }

    fn render_general_multi_remote(
        &self,
        locations: &[Location],
        total_known_bytes: Option<u64>,
        theme: &Theme,
        fonts: &Fonts,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut body = div()
            .flex()
            .flex_col()
            .gap(space::S8)
            .child(self.render_row(
                "Itens selecionados",
                format_count_pt(locations.len() as u64),
                true,
                None,
                theme,
                fonts,
                cx,
            ));
        if let Some(bytes) = total_known_bytes {
            body = body.child(self.render_row(
                "Tamanho conhecido",
                format_size_with_bytes(bytes),
                true,
                None,
                theme,
                fonts,
                cx,
            ));
        }
        body.into_any_element()
    }

    fn render_permissions_tab(
        &mut self,
        theme: &Theme,
        fonts: &Fonts,
        now: Instant,
        reduced: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(props) = self.file_props.clone() else {
            return div()
                .py(space::S16)
                .text_body()
                .text_color(theme.text_muted)
                .child("Permissões indisponíveis para este item.")
                .into_any_element();
        };

        let access_str = match props.access {
            Some(FileAccess::ReadWrite) => "Leitura e escrita",
            Some(FileAccess::ReadOnly) => "Somente leitura",
            None => "Sem permissão de leitura",
        };

        let mut body = div()
            .flex()
            .flex_col()
            .gap(space::S8)
            .child(self.render_row("Acesso efetivo", access_str, false, None, theme, fonts, cx));

        if let Some(unix) = &props.unix_permissions {
            let mode = self.edited_unix_mode.unwrap_or(unix.mode);
            let mut preview_info = unix.clone();
            preview_info.mode = mode;
            let can_modify = unix.can_modify;

            body = body
                .child(self.render_row(
                    "Proprietário",
                    unix.owner_display(),
                    true,
                    None,
                    theme,
                    fonts,
                    cx,
                ))
                .child(self.render_row("Grupo", unix.group_display(), true, None, theme, fonts, cx))
                .child(self.render_row(
                    "Modo POSIX",
                    format!(
                        "{} ({})",
                        preview_info.octal_string(),
                        preview_info.symbolic_string()
                    ),
                    true,
                    Some(("unix-mode", preview_info.octal_string())),
                    theme,
                    fonts,
                    cx,
                ))
                .child(self.render_divider(theme));

            // Matrix header
            let perm_cell =
                |id: (&'static str, u32), checked: bool, bit: u32, cx: &mut Context<Self>| {
                    div().id(id).w(px(76.)).flex().justify_center().child(
                        div()
                            .size(px(18.))
                            .rounded(radius::PART)
                            .border_1()
                            .border_color(if checked {
                                theme.accent
                            } else {
                                theme.border_strong
                            })
                            .bg(if checked {
                                theme.accent
                            } else {
                                theme.surface_raised
                            })
                            .when(!can_modify, |el| el.opacity(0.5))
                            .when(can_modify, |el| el.cursor_pointer())
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(checked, |el| {
                                el.child(icon(IconName::Check).text_color(theme.on_accent))
                            })
                            .when(can_modify, |el| {
                                el.on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.toggle_unix_bit(bit, cx);
                                    }),
                                )
                            }),
                    )
                };

            let matrix_header = div()
                .flex()
                .items_center()
                .text_label()
                .text_color(theme.text_muted)
                .child(div().flex_1().child("Escopo"))
                .child(div().w(px(76.)).text_center().child("Ler"))
                .child(div().w(px(76.)).text_center().child("Escrever"))
                .child(div().w(px(76.)).text_center().child(if props.is_dir {
                    "Entrar"
                } else {
                    "Executar"
                }));

            let make_perm_row = |title: &'static str,
                                 r_bit: u32,
                                 w_bit: u32,
                                 x_bit: u32,
                                 cx: &mut Context<Self>| {
                div()
                    .flex()
                    .items_center()
                    .py(space::S4)
                    .rounded(radius::CONTROL)
                    .child(
                        div()
                            .flex_1()
                            .text_body()
                            .text_color(theme.text)
                            .child(title),
                    )
                    .child(perm_cell(("perm-r", r_bit), (mode & r_bit) != 0, r_bit, cx))
                    .child(perm_cell(("perm-w", w_bit), (mode & w_bit) != 0, w_bit, cx))
                    .child(perm_cell(("perm-x", x_bit), (mode & x_bit) != 0, x_bit, cx))
            };

            body = body
                .child(matrix_header)
                .child(make_perm_row("Proprietário", 0o400, 0o200, 0o100, cx))
                .child(make_perm_row("Grupo", 0o040, 0o020, 0o010, cx))
                .child(make_perm_row("Outros", 0o004, 0o002, 0o001, cx))
                .child(self.render_divider(theme))
                .child(
                    div()
                        .text_label()
                        .text_color(theme.text_muted)
                        .child("Bits especiais"),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(space::S16)
                        .child(self.render_special_bit_toggle(
                            "Setuid (SUID)",
                            if props.is_dir {
                                "Bit Setuid (octal 4000): em executáveis, roda como o proprietário; ignorado em pastas no Linux."
                            } else {
                                "Executa o arquivo com as permissões do proprietário em vez das do usuário atual (octal 4000)."
                            },
                            0o4000,
                            (mode & 0o4000) != 0,
                            can_modify,
                            theme,
                            cx,
                        ))
                        .child(self.render_special_bit_toggle(
                            "Setgid (SGID)",
                            if props.is_dir {
                                "Novos arquivos e subpastas criados aqui herdam o grupo desta pasta (octal 2000)."
                            } else {
                                "Executa o arquivo com as permissões do grupo do arquivo (octal 2000)."
                            },
                            0o2000,
                            (mode & 0o2000) != 0,
                            can_modify,
                            theme,
                            cx,
                        ))
                        .child(self.render_special_bit_toggle(
                            "Sticky bit",
                            if props.is_dir {
                                "Apenas o dono de cada item, o dono da pasta ou o root pode apagar ou renomear arquivos aqui (octal 1000)."
                            } else {
                                "Sticky bit (octal 1000): usado em pastas compartilhadas; ignorado em arquivos comuns no Linux."
                            },
                            0o1000,
                            (mode & 0o1000) != 0,
                            can_modify,
                            theme,
                            cx,
                        )),
                );

            if props.is_dir && can_modify {
                let rec_t = self.motion.step_scalar(
                    PropertiesMotionKey::RecursiveCheck,
                    0.0,
                    if self.recursive_permissions { 1.0 } else { 0.0 },
                    QUICK,
                    Curve::Spring,
                    MotionKind::MovementOrScale,
                    now,
                    reduced,
                );
                body = body.child(self.render_divider(theme)).child(
                    animated_checkbox_row(
                        "props-perm-recursive",
                        rec_t,
                        "Aplicar também às subpastas e arquivos",
                        theme,
                        reduced,
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            cx.stop_propagation();
                            this.recursive_permissions = !this.recursive_permissions;
                            cx.notify();
                        }),
                    ),
                );
            }

            if !can_modify {
                body = body.child(
                    div()
                        .mt(space::S4)
                        .text_label()
                        .text_color(theme.text_muted)
                        .child("Somente o proprietário ou administrador pode alterar estas permissões."),
                );
            }
        } else if let Some(win) = props.windows_attributes {
            let ro = self.edited_windows_readonly.unwrap_or(win.readonly);
            body = body
                .child(self.render_divider(theme))
                .child(
                    div()
                        .id("props-win-readonly")
                        .flex()
                        .items_center()
                        .gap(space::S8)
                        .cursor_pointer()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                if let Some(cur) = &mut this.edited_windows_readonly {
                                    *cur = !*cur;
                                    cx.notify();
                                }
                            }),
                        )
                        .child(
                            div()
                                .size(size::ICON)
                                .rounded(radius::PART)
                                .border_1()
                                .border_color(if ro {
                                    theme.accent
                                } else {
                                    theme.border_strong
                                })
                                .bg(if ro {
                                    theme.accent
                                } else {
                                    theme.surface_raised
                                })
                                .flex()
                                .items_center()
                                .justify_center()
                                .when(ro, |el| {
                                    el.child(icon(IconName::Check).text_color(theme.on_accent))
                                }),
                        )
                        .child(
                            div()
                                .text_body()
                                .text_color(theme.text)
                                .child("Somente leitura"),
                        ),
                )
                .child(self.render_row(
                    "Oculto",
                    if win.hidden { "Sim" } else { "Não" },
                    false,
                    None,
                    theme,
                    fonts,
                    cx,
                ))
                .child(self.render_row(
                    "Sistema",
                    if win.system { "Sim" } else { "Não" },
                    false,
                    None,
                    theme,
                    fonts,
                    cx,
                ))
                .child(self.render_row(
                    "Compactado (NTFS)",
                    if win.compressed { "Sim" } else { "Não" },
                    false,
                    None,
                    theme,
                    fonts,
                    cx,
                ))
                .child(self.render_row(
                    "Criptografado (EFS)",
                    if win.encrypted { "Sim" } else { "Não" },
                    false,
                    None,
                    theme,
                    fonts,
                    cx,
                ));
        }

        body.into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_special_bit_toggle(
        &self,
        label: &'static str,
        tooltip: &'static str,
        bit: u32,
        checked: bool,
        can_modify: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id(("perm-special", bit))
            .flex()
            .items_center()
            .gap(space::S8)
            .tooltip(Tooltip::text(tooltip))
            .when(!can_modify, |el| el.opacity(0.5))
            .when(can_modify, |el| {
                el.cursor_pointer().on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.toggle_unix_bit(bit, cx);
                    }),
                )
            })
            .child(
                div()
                    .size(size::ICON)
                    .rounded(radius::PART)
                    .border_1()
                    .border_color(if checked {
                        theme.accent
                    } else {
                        theme.border_strong
                    })
                    .bg(if checked {
                        theme.accent
                    } else {
                        theme.surface_raised
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(checked, |el| {
                        el.child(icon(IconName::Check).text_color(theme.on_accent))
                    }),
            )
            .child(div().text_body().text_color(theme.text).child(label))
            .into_any_element()
    }

    fn render_details_tab(
        &self,
        theme: &Theme,
        fonts: &Fonts,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut sections: Vec<DetailSection> = Vec::new();

        // 1. Content-specific sections (Image/EXIF, SVG, PDF, Archive, Audio/Video, ELF/PE/.desktop, Text)
        sections.extend(self.content_details.clone());

        // 2. Drive hardware & storage details
        if let Some(ref drive) = self.drive_props {
            let mut hw_rows = Vec::new();
            let hw = &drive.hardware;
            if let Some(v) = &hw.vendor {
                hw_rows.push(DetailRow::text("Fabricante", v.clone()));
            }
            if let Some(m) = &hw.model {
                hw_rows.push(DetailRow::text("Modelo", m.clone()));
            }
            if let Some(s) = &hw.serial {
                hw_rows.push(DetailRow::copyable_data("Número de série", s.clone()));
            }
            if let Some(bus) = &hw.connection_bus {
                hw_rows.push(DetailRow::data("Barramento", bus.clone()));
            }
            if let Some(kind) = &hw.disk_kind {
                hw_rows.push(DetailRow::text("Tipo de mídia", kind.clone()));
            }
            if let Some(rpm) = hw.rotation_rate {
                hw_rows.push(DetailRow::data(
                    "Rotação",
                    format!("{} RPM", format_count_pt(u64::from(rpm))),
                ));
            }
            if let Some(pt) = &hw.partition_table {
                hw_rows.push(DetailRow::data("Tabela de partições", pt.clone()));
            }
            if let Some(ptype) = &hw.partition_type {
                hw_rows.push(DetailRow::data("Tipo de partição", ptype.clone()));
            }
            if let Some(uuid) = &hw.uuid {
                hw_rows.push(DetailRow::copyable_data("UUID", uuid.clone()));
            }
            if let Some(puuid) = &hw.part_uuid {
                hw_rows.push(DetailRow::copyable_data("PARTUUID", puuid.clone()));
            }
            if !hw_rows.is_empty() {
                sections.push(DetailSection {
                    title: "Hardware e partição".to_string(),
                    rows: hw_rows,
                });
            }

            if let Some(ref mount) = drive.mount {
                let mut fs_rows = Vec::new();
                if let Some(bsize) = mount.block_size {
                    fs_rows.push(DetailRow::data(
                        "Tamanho do bloco",
                        format_size_with_bytes(bsize),
                    ));
                }
                if let (Some(total), Some(free)) = (mount.total_inodes, mount.free_inodes) {
                    let used = total.saturating_sub(free);
                    let pct = if total > 0 {
                        ((used as f64 / total as f64) * 100.0).round() as u32
                    } else {
                        0
                    };
                    fs_rows.push(DetailRow::data(
                        "Inodes",
                        format!(
                            "{} livres de {} ({pct}% usados)",
                            format_count_pt(free),
                            format_count_pt(total)
                        ),
                    ));
                }
                if let Some(opts) = &mount.mount_options {
                    fs_rows.push(DetailRow::copyable_data("Opções de montagem", opts.clone()));
                }
                if !fs_rows.is_empty() {
                    sections.push(DetailSection {
                        title: "Sistema de arquivos".to_string(),
                        rows: fs_rows,
                    });
                }
            }
        }

        // 3. Local file/folder system internals (inode, hard links, blocks, mount options, xattrs)
        if let Some(ref props) = self.file_props {
            if let Some(ino) = props.inode {
                let mut sys_rows = vec![
                    DetailRow::copyable_data("Inode", ino.inode.to_string()),
                    DetailRow::data("ID do dispositivo", ino.device_id.to_string()),
                    DetailRow::data("Links físicos", format_count_pt(ino.hard_links)),
                    DetailRow::data("Blocos (512 B)", format_count_pt(ino.blocks)),
                    DetailRow::data("Bloco de E/S", format_size_with_bytes(ino.io_block_size)),
                ];
                if let Some(ref m) = props.mount {
                    if let Some(ref opts) = m.mount_options {
                        sys_rows.push(DetailRow::data("Opções de montagem", opts.clone()));
                    }
                }
                sections.push(DetailSection {
                    title: "Sistema de arquivos".to_string(),
                    rows: sys_rows,
                });
            }

            if !props.xattrs.is_empty() {
                let rows = props
                    .xattrs
                    .iter()
                    .map(|(k, v)| DetailRow::copyable_data(k.clone(), v.clone()))
                    .collect();
                sections.push(DetailSection {
                    title: format!("Atributos estendidos ({})", props.xattrs.len()),
                    rows,
                });
            }
        }

        // 4. Remote details
        if let PropertiesTarget::Remote {
            location: Location::Remote { profile_id, path },
            ..
        } = &self.target
        {
            let profile = self.app_state.read(cx).remote.profile(profile_id).cloned();
            let mut rows = vec![DetailRow::copyable_data(
                "Caminho remoto",
                path.display().to_string(),
            )];
            if let Some(p) = profile {
                rows.push(DetailRow::text("Servidor", p.name));
                rows.push(DetailRow::data("Host", format!("{}:{}", p.host, p.port)));
                rows.push(DetailRow::data("Protocolo", format!("{:?}", p.protocol)));
            }
            sections.push(DetailSection {
                title: "Conexão remota".to_string(),
                rows,
            });
        }

        if self.details_loading && sections.is_empty() {
            return div()
                .py(space::S24)
                .text_body()
                .text_color(theme.text_muted)
                .child("Analisando metadados do arquivo…")
                .into_any_element();
        }

        if sections.is_empty() {
            return div()
                .py(space::S24)
                .text_body()
                .text_color(theme.text_muted)
                .child("Nenhum detalhe adicional disponível para este item.")
                .into_any_element();
        }

        let mut container = div().flex().flex_col().gap(space::S16);
        if self.details_loading {
            container = container.child(
                div()
                    .text_label()
                    .text_color(theme.text_muted)
                    .child("Extraindo metadados adicionais…"),
            );
        }

        for (sec_ix, sec) in sections.into_iter().enumerate() {
            let mut card = div()
                .flex()
                .flex_col()
                .gap(space::S8)
                .p(space::S12)
                .rounded(radius::CONTROL)
                .bg(theme.surface_raised)
                .border_1()
                .border_color(theme.border)
                .child(
                    div()
                        .text_label()
                        .text_color(theme.text_muted)
                        .child(sec.title),
                );
            for (row_ix, row) in sec.rows.into_iter().enumerate() {
                let copy_val = row.copyable.then(|| row.value.clone());
                let label_for_copy = row.label.clone();
                let mut val_row = div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_start()
                    .justify_between()
                    .gap(space::S8)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .when(row.is_mono, |el| el.text_data(fonts))
                            .text_color(theme.text)
                            .child(row.value),
                    );
                if let Some(cv) = copy_val {
                    val_row = val_row.child(
                        div()
                            .id(("props-detail-copy", sec_ix * 1000 + row_ix))
                            .px(space::S4)
                            .py(px(1.))
                            .rounded(radius::PART)
                            .cursor_pointer()
                            .hover(|s| s.bg(theme.surface))
                            .tooltip(Tooltip::text(format!("Copiar {label_for_copy}")))
                            .child(icon(IconName::Copy).text_color(theme.text_muted))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.copy_text(&label_for_copy, cv.clone(), cx);
                                }),
                            ),
                    );
                }
                card = card.child(
                    div()
                        .flex()
                        .items_start()
                        .gap(space::S8)
                        .text_body()
                        .line_height(ROW_LINE_HEIGHT)
                        .child(
                            div()
                                .w(LABEL_COL_W)
                                .flex_none()
                                .text_color(theme.text_muted)
                                .child(row.label),
                        )
                        .child(val_row),
                );
            }
            container = container.child(card);
        }

        container.into_any_element()
    }

    fn render_checksums_tab(
        &self,
        theme: &Theme,
        fonts: &Fonts,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let focus = self.focus_handle.clone();
        let this_start = cx.entity().clone();
        let this_stop = cx.entity().clone();

        let mut body = div().flex().flex_col().gap(space::S12).child(
            div()
                .text_body()
                .text_color(theme.text_muted)
                .child("Calcule somas de verificação para confirmar a integridade do arquivo. Todos os algoritmos são calculados em uma única leitura."),
        );

        match &self.hash_state {
            HashState::Idle => {
                body = body.child(div().flex().child(ui_button(
                    "props-calc-hashes",
                    "Calcular hashes",
                    UiButtonTone::Primary,
                    &focus,
                    false,
                    theme,
                    move |_, cx| {
                        this_start.update(cx, |this, cx| this.start_hash_calculation(cx));
                    },
                )));
            }
            HashState::Running(progress) => {
                let ratio = if progress.total_bytes > 0 {
                    (progress.bytes_hashed as f64 / progress.total_bytes as f64).clamp(0.0, 1.0)
                        as f32
                } else {
                    1.0
                };
                let pct = (ratio * 100.0).round() as u32;
                body = body
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(space::S4)
                            .child(
                                div()
                                    .w_full()
                                    .h(px(4.))
                                    .rounded_full()
                                    .bg(theme.surface_raised)
                                    .overflow_hidden()
                                    .child(div().w(relative(ratio)).h_full().bg(theme.accent)),
                            )
                            .child(div().text_data(fonts).text_color(theme.text_muted).child(
                                format!(
                                    "Calculando… {pct}% ({} / {})",
                                    format_size(Some(progress.bytes_hashed)),
                                    format_size(Some(progress.total_bytes)),
                                ),
                            )),
                    )
                    .child(div().flex().child(ui_button(
                        "props-stop-hashes",
                        "Parar",
                        UiButtonTone::Secondary,
                        &focus,
                        false,
                        theme,
                        move |_, cx| {
                            this_stop.update(cx, |this, cx| this.stop_hash_calculation(cx));
                        },
                    )));
            }
            HashState::Error(err) => {
                body = body
                    .child(
                        div()
                            .text_body()
                            .text_color(theme.danger)
                            .child(err.clone()),
                    )
                    .child(div().flex().child(ui_button(
                        "props-retry-hashes",
                        "Tentar novamente",
                        UiButtonTone::Secondary,
                        &focus,
                        false,
                        theme,
                        move |_, cx| {
                            this_start.update(cx, |this, cx| this.start_hash_calculation(cx));
                        },
                    )));
            }
            HashState::Done(hashes) => {
                let rows = [
                    ("SHA-256", hashes.sha256.clone(), "hash-sha256"),
                    ("SHA-512", hashes.sha512.clone(), "hash-sha512"),
                    ("SHA-1", hashes.sha1.clone(), "hash-sha1"),
                    ("MD5", hashes.md5.clone(), "hash-md5"),
                    ("CRC32", hashes.crc32.clone(), "hash-crc32"),
                ];
                let mut list = div()
                    .flex()
                    .flex_col()
                    .gap(space::S8)
                    .p(space::S12)
                    .rounded(radius::CONTROL)
                    .bg(theme.surface_raised)
                    .border_1()
                    .border_color(theme.border);
                for (alg, val, id) in rows {
                    let alg_str = alg.to_string();
                    let copy_val = val.clone();
                    list = list.child(
                        div()
                            .flex()
                            .items_start()
                            .gap(space::S8)
                            .child(
                                div()
                                    .w(px(68.))
                                    .flex_none()
                                    .text_label()
                                    .text_color(theme.text_muted)
                                    .pt(px(2.))
                                    .child(alg),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_data(fonts)
                                    .text_color(theme.text)
                                    .child(val),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!("props-copy-{id}")))
                                    .px(space::S4)
                                    .py(px(1.))
                                    .rounded(radius::PART)
                                    .cursor_pointer()
                                    .hover(|s| s.bg(theme.surface))
                                    .tooltip(Tooltip::text(format!("Copiar {alg}")))
                                    .child(icon(IconName::Copy).text_color(theme.text_muted))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.copy_text(&alg_str, copy_val.clone(), cx);
                                        }),
                                    ),
                            ),
                    );
                }

                // Expected hash comparison
                let expected = self.expected_hash_input.read(cx).text().to_string();
                let compare_result = if expected.trim().is_empty() {
                    None
                } else {
                    Some(match_expected_hash(hashes, &expected))
                };

                body = body
                    .child(list)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(space::S4)
                            .child(
                                div()
                                    .text_label()
                                    .text_color(theme.text_muted)
                                    .child("Comparar com hash esperado"),
                            )
                            .child(self.expected_hash_input.clone())
                            .when_some(compare_result, |el, matched| {
                                el.child(match matched {
                                    Some(alg) => div()
                                        .flex()
                                        .items_center()
                                        .gap(space::S4)
                                        .text_body()
                                        .text_color(theme.secondary)
                                        .child(icon(IconName::Check).text_color(theme.secondary))
                                        .child(format!("Corresponde ({alg})")),
                                    None => div()
                                        .flex()
                                        .items_center()
                                        .gap(space::S4)
                                        .text_body()
                                        .text_color(theme.danger)
                                        .child(icon(IconName::Alert).text_color(theme.danger))
                                        .child("Não corresponde a nenhum hash calculado"),
                                })
                            }),
                    )
                    .child(div().flex().justify_end().child(ui_button(
                        "props-recalc-hashes",
                        "Recalcular",
                        UiButtonTone::Ghost,
                        &focus,
                        false,
                        theme,
                        move |_, cx| {
                            this_start.update(cx, |this, cx| this.start_hash_calculation(cx));
                        },
                    )));
            }
        }

        body.into_any_element()
    }

    fn render_health_tab(
        &self,
        theme: &Theme,
        fonts: &Fonts,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let focus = self.focus_handle.clone();
        let this_refresh = cx.entity().clone();

        match &self.health_state {
            HealthState::Idle | HealthState::Loading => div()
                .py(space::S24)
                .flex()
                .items_center()
                .gap(space::S8)
                .text_body()
                .text_color(theme.text_muted)
                .child(icon(IconName::Drive).text_color(theme.text_muted))
                .child("Consultando telemetria SMART do dispositivo…")
                .into_any_element(),
            HealthState::Loaded(report) => {
                let (status_color, status_icon) = match report.status {
                    DriveHealthStatus::Good => (theme.secondary, IconName::Check),
                    DriveHealthStatus::Caution => (theme.warning, IconName::Alert),
                    DriveHealthStatus::Bad => (theme.danger, IconName::Alert),
                    DriveHealthStatus::Unavailable => (theme.text_muted, IconName::Info),
                };

                let status_headline = match report.health_percent {
                    Some(pct) => format!("{} · {pct}%", report.status.label()),
                    None => report.status.label().to_string(),
                };

                let temp_color = match report.temperature_c {
                    Some(t) if report.critical_temp_c.is_some_and(|c| t >= c) => theme.danger,
                    Some(t) if report.warning_temp_c.is_some_and(|w| t >= w) => theme.warning,
                    Some(_) => theme.secondary,
                    None => theme.text_muted,
                };

                // 1. Hero status card (CrystalDiskInfo-inspired)
                let mut hero = div()
                    .flex()
                    .flex_col()
                    .gap(space::S12)
                    .p(space::S12)
                    .rounded(radius::CONTROL)
                    .bg(theme.surface_raised)
                    .border_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(space::S12)
                            .child(
                                div()
                                    .flex()
                                    .flex_1()
                                    .min_w_0()
                                    .flex_col()
                                    .gap(space::S4)
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(space::S8)
                                            .child(
                                                div()
                                                    .px(space::S8)
                                                    .py(px(3.))
                                                    .rounded(radius::CONTROL)
                                                    .bg(theme.surface)
                                                    .border_1()
                                                    .border_color(status_color)
                                                    .flex()
                                                    .items_center()
                                                    .gap(space::S4)
                                                    .child(
                                                        icon(status_icon).text_color(status_color),
                                                    )
                                                    .child(
                                                        div()
                                                            .text_body()
                                                            .text_color(status_color)
                                                            .child(status_headline),
                                                    ),
                                            )
                                            .when_some(report.temperature_c, |row, temp_c| {
                                                row.child(
                                                    div()
                                                        .px(space::S8)
                                                        .py(px(3.))
                                                        .rounded(radius::CONTROL)
                                                        .bg(theme.surface)
                                                        .border_1()
                                                        .border_color(theme.border)
                                                        .flex()
                                                        .items_center()
                                                        .gap(space::S4)
                                                        .child(
                                                            div()
                                                                .text_data(fonts)
                                                                .text_color(temp_color)
                                                                .child(format_temp_c(temp_c)),
                                                        ),
                                                )
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_label()
                                            .text_color(theme.text_muted)
                                            .child(report.status_reason.clone()),
                                    ),
                            )
                            .child(ui_button(
                                "props-refresh-health",
                                "Atualizar",
                                UiButtonTone::Ghost,
                                &focus,
                                false,
                                theme,
                                move |_, cx| {
                                    this_refresh
                                        .update(cx, |this, cx| this.refresh_drive_health(cx));
                                },
                            )),
                    );

                // Health percentage bar when reported (NVMe / SATA SSD)
                if let Some(pct) = report.health_percent {
                    let ratio = (f32::from(pct) / 100.0).clamp(0.0, 1.0);
                    hero = hero.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(space::S4)
                            .child(
                                div()
                                    .w_full()
                                    .h(px(4.))
                                    .rounded_full()
                                    .bg(theme.surface)
                                    .overflow_hidden()
                                    .child(div().w(relative(ratio)).h_full().bg(status_color)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .text_label()
                                    .text_color(theme.text_muted)
                                    .child("Vida útil estimada")
                                    .child(
                                        div()
                                            .text_data(fonts)
                                            .text_color(theme.text)
                                            .child(format!("{pct}%")),
                                    ),
                            ),
                    );
                }

                // Drive identity metadata rows inside hero card
                struct IdRow {
                    label: &'static str,
                    value: String,
                    is_mono: bool,
                    copy: Option<(&'static str, String)>,
                }
                let mut id_rows: Vec<IdRow> = Vec::new();
                if let Some(model) = &report.model {
                    id_rows.push(IdRow {
                        label: "Modelo",
                        value: model.clone(),
                        is_mono: false,
                        copy: None,
                    });
                }
                if let Some(fw) = &report.firmware {
                    id_rows.push(IdRow {
                        label: "Firmware",
                        value: fw.clone(),
                        is_mono: true,
                        copy: None,
                    });
                }
                let mut proto_parts = Vec::new();
                if let Some(p) = &report.protocol {
                    proto_parts.push(p.clone());
                }
                if let Some(kind) = &report.disk_kind {
                    proto_parts.push(kind.clone());
                }
                if let Some(rpm) = report.rotation_rate {
                    proto_parts.push(format!("{} RPM", format_count_pt(u64::from(rpm))));
                }
                if !proto_parts.is_empty() {
                    id_rows.push(IdRow {
                        label: "Interface",
                        value: proto_parts.join(" · "),
                        is_mono: true,
                        copy: None,
                    });
                }
                if let Some(serial) = &report.serial {
                    id_rows.push(IdRow {
                        label: "Número de série",
                        value: serial.clone(),
                        is_mono: true,
                        copy: Some(("health-serial", serial.clone())),
                    });
                }
                if !report.source.is_empty() {
                    id_rows.push(IdRow {
                        label: "Origem",
                        value: report.source.clone(),
                        is_mono: false,
                        copy: None,
                    });
                }

                if !id_rows.is_empty() {
                    hero = hero.child(self.render_divider(theme));
                    for row in id_rows {
                        hero = hero.child(self.render_row(
                            row.label,
                            row.value,
                            row.is_mono,
                            row.copy,
                            theme,
                            fonts,
                            cx,
                        ));
                    }
                }

                let mut container = div().flex().flex_col().gap(space::S12).child(hero);

                // 2. Key telemetry metric tiles (2-column grid)
                let mut metrics: Vec<(&str, String, gpui::Rgba)> = Vec::new();
                if let Some(poh) = report.power_on_display() {
                    metrics.push(("Horas ligado", poh, theme.text));
                }
                if let Some(cycles) = report.power_cycles {
                    metrics.push(("Ciclos de energia", format_count_pt(cycles), theme.text));
                }
                if let Some(read) = report.total_read_bytes {
                    metrics.push(("Total lido", format_size(Some(read)), theme.text));
                }
                if let Some(written) = report.total_written_bytes {
                    metrics.push(("Total escrito", format_size(Some(written)), theme.text));
                }
                if let Some(spare) = report.available_spare_percent {
                    let spare_text = match report.spare_threshold_percent {
                        Some(th) if th > 0 => format!("{spare}% (limiar {th}%)"),
                        _ => format!("{spare}%"),
                    };
                    let col = if report
                        .spare_threshold_percent
                        .is_some_and(|th| th > 0 && spare < th)
                    {
                        theme.danger
                    } else {
                        theme.text
                    };
                    metrics.push(("Reserva disponível", spare_text, col));
                }
                if let Some(bad) = report.bad_sectors {
                    metrics.push((
                        "Setores defeituosos",
                        format_count_pt(bad),
                        if bad > 0 { theme.warning } else { theme.text },
                    ));
                }
                if let Some(media) = report.media_errors {
                    metrics.push((
                        "Erros de mídia",
                        format_count_pt(media),
                        if media > 0 { theme.warning } else { theme.text },
                    ));
                }
                if let Some(unsafe_sd) = report.unsafe_shutdowns {
                    metrics.push((
                        "Desligamentos inseguros",
                        format_count_pt(unsafe_sd),
                        theme.text,
                    ));
                }
                if let Some(st) = &report.selftest_status {
                    metrics.push(("Auto-teste SMART", st.clone(), theme.text));
                }

                if !metrics.is_empty() {
                    let mut grid = div().flex().flex_col().gap(space::S8);
                    for pair in metrics.chunks(2) {
                        let mut row = div().flex().gap(space::S8);
                        for (label, value, val_color) in pair {
                            row = row.child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .p(space::S8)
                                    .rounded(radius::CONTROL)
                                    .bg(theme.surface_raised)
                                    .border_1()
                                    .border_color(theme.border)
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.))
                                    .child(
                                        div()
                                            .text_label()
                                            .text_color(theme.text_muted)
                                            .child(*label),
                                    )
                                    .child(
                                        div()
                                            .text_data(fonts)
                                            .text_color(*val_color)
                                            .ellipsize()
                                            .child(value.clone()),
                                    ),
                            );
                        }
                        if pair.len() == 1 {
                            row = row.child(div().flex_1());
                        }
                        grid = grid.child(row);
                    }
                    container = container.child(grid);
                }

                // 3. SMART attributes table (CrystalDiskInfo-style)
                if !report.attributes.is_empty() {
                    let has_normalized = report
                        .attributes
                        .iter()
                        .any(|a| a.worst.is_some() || a.current.is_some());

                    let mut table = div()
                        .flex()
                        .flex_col()
                        .p(space::S12)
                        .rounded(radius::CONTROL)
                        .bg(theme.surface_raised)
                        .border_1()
                        .border_color(theme.border)
                        .child(
                            div()
                                .pb(space::S8)
                                .text_label()
                                .text_color(theme.text_muted)
                                .child(format!("Atributos SMART ({})", report.attributes.len())),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(space::S8)
                                .pb(space::S4)
                                .border_b_1()
                                .border_color(theme.border)
                                .text_label()
                                .text_color(theme.text_muted)
                                .child(div().w(px(32.)).flex_none().child("ID"))
                                .child(div().flex_1().min_w_0().child("Atributo"))
                                .when(has_normalized, |hdr| {
                                    hdr.child(
                                        div().w(px(38.)).flex_none().text_right().child("Atual"),
                                    )
                                    .child(div().w(px(38.)).flex_none().text_right().child("Pior"))
                                    .child(div().w(px(38.)).flex_none().text_right().child("Lim."))
                                })
                                .child(div().w(px(96.)).flex_none().text_right().child("Valor")),
                        );

                    for (ix, attr) in report.attributes.iter().enumerate() {
                        let (attr_color, attr_icon) = match attr.status {
                            SmartAttrStatus::Ok => (theme.text, None),
                            SmartAttrStatus::Warning => (theme.warning, Some(IconName::Alert)),
                            SmartAttrStatus::Failing => (theme.danger, Some(IconName::Alert)),
                        };
                        let fmt_opt = |v: Option<i32>| {
                            v.map(|n| n.to_string()).unwrap_or_else(|| "—".to_string())
                        };
                        table = table.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(space::S8)
                                .py(px(4.))
                                .when(ix + 1 < report.attributes.len(), |r| {
                                    r.border_b_1().border_color(theme.border)
                                })
                                .child(
                                    div()
                                        .w(px(32.))
                                        .flex_none()
                                        .text_data(fonts)
                                        .text_color(theme.text_muted)
                                        .child(attr.id_hex.clone()),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .items_center()
                                        .gap(space::S4)
                                        .when_some(attr_icon, |el, ic| {
                                            el.child(icon(ic).text_color(attr_color))
                                        })
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .text_body()
                                                .text_color(attr_color)
                                                .ellipsize()
                                                .child(attr.name.clone()),
                                        ),
                                )
                                .when(has_normalized, |row| {
                                    row.child(
                                        div()
                                            .w(px(38.))
                                            .flex_none()
                                            .text_right()
                                            .text_data(fonts)
                                            .text_color(theme.text_muted)
                                            .child(fmt_opt(attr.current)),
                                    )
                                    .child(
                                        div()
                                            .w(px(38.))
                                            .flex_none()
                                            .text_right()
                                            .text_data(fonts)
                                            .text_color(theme.text_muted)
                                            .child(fmt_opt(attr.worst)),
                                    )
                                    .child(
                                        div()
                                            .w(px(38.))
                                            .flex_none()
                                            .text_right()
                                            .text_data(fonts)
                                            .text_color(theme.text_muted)
                                            .child(fmt_opt(attr.threshold)),
                                    )
                                })
                                .child(
                                    div()
                                        .w(px(96.))
                                        .flex_none()
                                        .text_right()
                                        .text_data(fonts)
                                        .text_color(attr_color)
                                        .ellipsize()
                                        .child(attr.raw_display.clone()),
                                ),
                        );
                    }
                    container = container.child(table);
                }

                container.into_any_element()
            }
        }
    }

    fn render_benchmark_tab(
        &self,
        theme: &Theme,
        fonts: &Fonts,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let focus = self.focus_handle.clone();
        let this_start = cx.entity().clone();
        let this_stop = cx.entity().clone();

        let is_running = matches!(self.benchmark_state, BenchmarkState::Running(_));
        let is_read_only = self
            .drive_props
            .as_ref()
            .and_then(|d| d.mount.as_ref())
            .is_some_and(|m| m.is_read_only);

        // Size selector segmented bar + Start/Stop action
        let size_selector = div()
            .p(px(2.))
            .rounded(radius::CONTROL)
            .bg(theme.surface_raised)
            .border_1()
            .border_color(theme.border)
            .flex()
            .items_center()
            .gap(px(2.))
            .children(
                BenchmarkSize::ALL
                    .into_iter()
                    .enumerate()
                    .map(|(ix, preset)| {
                        let selected = preset == self.benchmark_size;
                        div()
                            .id(("props-bench-size", ix))
                            .px(space::S8)
                            .py(px(3.))
                            .rounded(radius::PART)
                            .border_1()
                            .border_color(if selected {
                                theme.accent
                            } else {
                                transparent_black().into()
                            })
                            .bg(if selected {
                                theme.selection
                            } else {
                                transparent_black().into()
                            })
                            .when(!is_running, |el| {
                                el.cursor_pointer().hover(|s| {
                                    if selected {
                                        s.bg(theme.selection)
                                    } else {
                                        s.bg(theme.surface)
                                    }
                                })
                            })
                            .text_data(fonts)
                            .text_color(if selected {
                                theme.text
                            } else {
                                theme.text_muted
                            })
                            .child(preset.label())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.set_benchmark_size(preset, cx);
                                }),
                            )
                    }),
            );

        let action_btn = if is_running {
            ui_button(
                "props-bench-stop",
                "Parar teste",
                UiButtonTone::Secondary,
                &focus,
                false,
                theme,
                move |_, cx| {
                    this_stop.update(cx, |this, cx| this.stop_drive_benchmark(cx));
                },
            )
        } else {
            ui_button(
                "props-bench-start",
                "Iniciar teste",
                UiButtonTone::Primary,
                &focus,
                is_read_only,
                theme,
                move |_, cx| {
                    this_start.update(cx, |this, cx| this.start_drive_benchmark(cx));
                },
            )
        };

        let controls = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(space::S8)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(space::S8)
                    .child(
                        div()
                            .text_label()
                            .text_color(theme.text_muted)
                            .child("Tamanho"),
                    )
                    .child(size_selector),
            )
            .child(action_btn);

        let mut body = div().flex().flex_col().gap(space::S12).child(controls);

        // Progress / summary / error banner
        match &self.benchmark_state {
            BenchmarkState::Idle => {
                if is_read_only {
                    body = body.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(space::S4)
                            .text_body()
                            .text_color(theme.warning)
                            .child(icon(IconName::Alert).text_color(theme.warning))
                            .child("Unidade montada em modo somente leitura — o teste de desempenho requer permissão de escrita."),
                    );
                }
            }
            BenchmarkState::Running(progress) => {
                let ratio = if progress.total_steps > 0 {
                    (progress.completed_steps as f32 / progress.total_steps as f32).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let mode_tag = if progress.completed_steps == 0 {
                    String::new()
                } else if progress.direct_io {
                    " · Direct I/O".to_string()
                } else {
                    " · Buffered + fsync".to_string()
                };
                body = body.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(space::S4)
                        .child(
                            div()
                                .w_full()
                                .h(px(4.))
                                .rounded_full()
                                .bg(theme.surface_raised)
                                .overflow_hidden()
                                .child(div().w(relative(ratio)).h_full().bg(theme.accent)),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .text_data(fonts)
                                .text_color(theme.text_muted)
                                .child(progress.current_label.clone())
                                .child(format!(
                                    "{}/{}{mode_tag}",
                                    progress.completed_steps, progress.total_steps
                                )),
                        ),
                );
            }
            BenchmarkState::Done(report) => {
                let mode_label = if report.direct_io {
                    "Direct I/O"
                } else {
                    "Buffered + fsync"
                };
                let secs = report.elapsed.as_secs_f64();
                let secs_text = format!("{:.1} s", secs).replace('.', ",");
                body = body.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(space::S4)
                        .child(
                            div()
                                .w_full()
                                .h(px(4.))
                                .rounded_full()
                                .bg(theme.surface_raised)
                                .overflow_hidden()
                                .child(div().w_full().h_full().bg(theme.secondary)),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(space::S8)
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(space::S4)
                                        .text_label()
                                        .text_color(theme.secondary)
                                        .child(icon(IconName::Check).text_color(theme.secondary))
                                        .child(format!(
                                            "Concluído em {secs_text} · {} · {mode_label}",
                                            report.size.label()
                                        )),
                                ),
                        ),
                );
            }
            BenchmarkState::Error(err) => {
                body = body.child(
                    div()
                        .p(space::S8)
                        .rounded(radius::CONTROL)
                        .bg(theme.surface_raised)
                        .border_1()
                        .border_color(theme.danger)
                        .flex()
                        .items_center()
                        .gap(space::S8)
                        .child(icon(IconName::Alert).text_color(theme.danger))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_body()
                                .text_color(theme.danger)
                                .child(err.clone()),
                        ),
                );
            }
        }

        // CrystalDiskMark 8 results table
        let default_rows: Vec<BenchmarkRowResult> = BenchmarkRowKind::ALL
            .into_iter()
            .map(BenchmarkRowResult::empty)
            .collect();
        let rows: &[BenchmarkRowResult] = match &self.benchmark_state {
            BenchmarkState::Running(p) => &p.rows,
            BenchmarkState::Done(r) => &r.rows,
            BenchmarkState::Idle | BenchmarkState::Error(_) => &default_rows,
        };

        let max_mb_s = rows
            .iter()
            .flat_map(|r| [r.read_mb_s, r.write_mb_s])
            .flatten()
            .fold(0.0_f64, f64::max)
            .max(1.0);

        let mut table = div()
            .flex()
            .flex_col()
            .p(space::S12)
            .rounded(radius::CONTROL)
            .bg(theme.surface_raised)
            .border_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(space::S12)
                    .pb(space::S8)
                    .border_b_1()
                    .border_color(theme.border)
                    .text_label()
                    .text_color(theme.text_muted)
                    .child(div().w(px(164.)).flex_none().child("Perfil"))
                    .child(div().flex_1().text_right().child("Leitura"))
                    .child(div().flex_1().text_right().child("Escrita")),
            );

        for (ix, row) in rows.iter().enumerate() {
            let render_metric_cell =
                |mb_s: Option<f64>, iops: Option<f64>, bar_color: gpui::Rgba| {
                    let ratio = mb_s
                        .map(|v| (v / max_mb_s).clamp(0.0, 1.0) as f32)
                        .unwrap_or(0.0);
                    let primary = mb_s.map(format_mb_s).unwrap_or_else(|| "—".to_string());
                    let sub = if row.kind.is_random_4k() {
                        iops.map(format_iops)
                    } else {
                        None
                    };
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .items_end()
                        .gap(px(3.))
                        .child(
                            div()
                                .text_data(fonts)
                                .text_color(if mb_s.is_some() {
                                    theme.text
                                } else {
                                    theme.text_muted
                                })
                                .child(primary),
                        )
                        .when_some(sub, |col, iops_str| {
                            col.child(
                                div()
                                    .text_label()
                                    .text_color(theme.text_muted)
                                    .child(iops_str),
                            )
                        })
                        .child(
                            div()
                                .w_full()
                                .h(px(3.))
                                .rounded_full()
                                .bg(theme.surface)
                                .overflow_hidden()
                                .child(div().w(relative(ratio)).h_full().bg(bar_color)),
                        )
                };

            table = table.child(
                div()
                    .flex()
                    .items_center()
                    .gap(space::S12)
                    .py(space::S8)
                    .when(ix + 1 < rows.len(), |r| {
                        r.border_b_1().border_color(theme.border)
                    })
                    .child(
                        div()
                            .w(px(164.))
                            .flex_none()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_data(fonts)
                                    .text_color(theme.text)
                                    .child(row.kind.code()),
                            )
                            .child(
                                div()
                                    .text_label()
                                    .text_color(theme.text_muted)
                                    .child(row.kind.subtitle()),
                            ),
                    )
                    .child(render_metric_cell(
                        row.read_mb_s,
                        row.read_iops,
                        theme.accent,
                    ))
                    .child(render_metric_cell(
                        row.write_mb_s,
                        row.write_iops,
                        theme.secondary,
                    )),
            );
        }

        body = body.child(table).child(
            div()
                .text_label()
                .text_color(theme.text_muted)
                .child("Cria um arquivo temporário incompressível na unidade para medir leitura e escrita reais (sem cache) e o remove automaticamente ao concluir ou cancelar."),
        );

        body.into_any_element()
    }
}

impl Render for PropertiesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.is_open() {
            self.was_open = false;
            return div().into_any_element();
        }

        let theme = Theme::get(cx);
        let fonts = Fonts::get(cx);
        let now = Instant::now();
        let reduced = is_reduced_motion(self.app_state.read(cx).settings.motion_preference);

        if !self.was_open {
            self.was_open = true;
            self.motion.clear();
        }

        let open_t = self.motion.step_scalar(
            PropertiesMotionKey::ModalOpen,
            0.0,
            1.0,
            SETTLE,
            Curve::Linear,
            MotionKind::MovementOrScale,
            now,
            reduced,
        );

        // Expire copied hint after 2 seconds
        if let Some((_, at)) = &self.copied_hint {
            if now.saturating_duration_since(*at) >= std::time::Duration::from_secs(2) {
                self.copied_hint = None;
            }
        }

        let tabs = self.available_tabs();
        if !tabs.contains(&self.active_tab) {
            self.active_tab = PropertiesTab::General;
        }

        let title = self.dialog_title();
        let dirty = self.has_pending_changes(cx);
        let saving = self.saving;
        let max_body_h = (window.viewport_size().height - px(210.)).max(px(220.));
        let focus = self.focus_handle.clone();

        let close_entity = cx.entity().clone();
        let cancel_entity = cx.entity().clone();
        let apply_entity = cx.entity().clone();
        let ok_entity = cx.entity().clone();

        let tab_bar = div()
            .px(space::S16)
            .pt(space::S8)
            .pb(space::S8)
            .border_b_1()
            .border_color(theme.border)
            .flex()
            .flex_wrap()
            .items_center()
            .gap(space::S4)
            .children(tabs.into_iter().enumerate().map(|(tab_ix, tab)| {
                let active = tab == self.active_tab;
                div()
                    .id(("props-tab", tab_ix))
                    .debug_selector(move || format!("props-tab-{}", tab.label()))
                    .px(space::S12)
                    .py(space::S4)
                    .rounded(radius::CONTROL)
                    .cursor_pointer()
                    .border_1()
                    .border_color(if active {
                        theme.accent
                    } else {
                        transparent_black().into()
                    })
                    .bg(if active {
                        theme.selection
                    } else {
                        transparent_black().into()
                    })
                    .hover(|s| {
                        if active {
                            s.bg(theme.selection)
                        } else {
                            s.bg(theme.surface_raised)
                        }
                    })
                    .text_body()
                    .text_color(if active { theme.text } else { theme.text_muted })
                    .child(tab.label())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.set_tab(tab, cx);
                        }),
                    )
            }));

        let tab_content = match self.active_tab {
            PropertiesTab::General => self.render_general_tab(&theme, &fonts, cx),
            PropertiesTab::Permissions => {
                self.render_permissions_tab(&theme, &fonts, now, reduced, cx)
            }
            PropertiesTab::Details => self.render_details_tab(&theme, &fonts, cx),
            PropertiesTab::Checksums => self.render_checksums_tab(&theme, &fonts, cx),
            PropertiesTab::Health => self.render_health_tab(&theme, &fonts, cx),
            PropertiesTab::Benchmark => self.render_benchmark_tab(&theme, &fonts, cx),
        };

        let footer_note: Option<(String, gpui::Rgba)> = if let Some(err) = &self.action_error {
            Some((err.clone(), theme.danger))
        } else {
            self.copied_hint
                .as_ref()
                .map(|(msg, _)| (msg.clone(), theme.secondary))
        };

        let card = modal_card_shell(
            "properties-dialog-card",
            MODAL_WIDTH,
            theme.border_strong,
            &theme,
        )
        .debug_selector(|| "properties-dialog".into())
        // Header
        .child(
            div()
                .px(space::S16)
                .py(space::S12)
                .border_b_1()
                .border_color(theme.border)
                .flex()
                .items_center()
                .justify_between()
                .gap(space::S8)
                .child(
                    div()
                        .flex_1()
                        .ellipsize()
                        .text_title()
                        .text_color(theme.text)
                        .child(title),
                )
                .child(ui_icon_button(
                    "props-close",
                    IconName::Close,
                    theme.text_muted,
                    &focus,
                    false,
                    &theme,
                    move |_, cx| {
                        close_entity.update(cx, |this, cx| this.close(cx));
                    },
                )),
        )
        // Tabs
        .child(tab_bar)
        // Scrollable body
        .child(
            div()
                .relative()
                .w_full()
                .max_h(max_body_h)
                .child(
                    div()
                        .id("properties-body-scroll")
                        .w_full()
                        .max_h(max_body_h)
                        .overflow_y_scroll()
                        .track_scroll(&self.scroll_handle)
                        .p(space::S16)
                        .child(tab_content),
                )
                .child(scroll_handle_scrollbar(
                    self.scroll_handle.clone(),
                    self.scroll_drag.clone(),
                    px(8.),
                    &theme,
                )),
        )
        // Footer
        .child(
            div()
                .px(space::S16)
                .py(space::S12)
                .border_t_1()
                .border_color(theme.border)
                .flex()
                .items_center()
                .justify_between()
                .gap(space::S8)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .ellipsize()
                        .text_label()
                        .when_some(footer_note, |el, (msg, col)| el.text_color(col).child(msg)),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(space::S8)
                        .child(ui_button(
                            "props-cancel",
                            "Cancelar",
                            UiButtonTone::Ghost,
                            &focus,
                            false,
                            &theme,
                            move |_, cx| {
                                cancel_entity.update(cx, |this, cx| this.close(cx));
                            },
                        ))
                        .when(dirty && !saving, |row| {
                            row.child(ui_button(
                                "props-apply",
                                "Aplicar",
                                UiButtonTone::Secondary,
                                &focus,
                                false,
                                &theme,
                                move |_, cx| {
                                    apply_entity.update(cx, |this, cx| {
                                        this.apply_changes(false, cx);
                                    });
                                },
                            ))
                        })
                        .child(ui_button(
                            "props-ok",
                            if saving { "Salvando…" } else { "OK" },
                            UiButtonTone::Primary,
                            &focus,
                            false,
                            &theme,
                            move |_, cx| {
                                ok_entity.update(cx, |this, cx| {
                                    this.apply_changes(true, cx);
                                });
                            },
                        )),
                ),
        )
        .into_any_element();

        let animating = self.motion.has_active(now, reduced);
        self.motion.prune_settled(now, reduced);
        request_frame_if_active(animating, window);

        div()
            .id("properties-modal-backdrop")
            .absolute()
            .inset_0()
            .size_full()
            .bg(modal_scrim_color(&theme, open_t))
            .occlude()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.close(cx);
                }),
            )
            .flex()
            .items_center()
            .justify_center()
            .child(wrap_modal_card_entrance(card, MODAL_WIDTH, open_t, reduced))
            .into_any_element()
    }
}
