//! File preview side panel view (owned by inspect-worker for #15).
//!
//! Renders textual previews or image previews (via `img`) for the currently selected file,
//! with binary file fallback and metadata summary.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use gpui::{
    div, img, prelude::*, px, uniform_list, App, Context, Div, Entity, EventEmitter, FocusHandle,
    ObjectFit, Pixels, Point, RenderImage, ScrollHandle, ScrollStrategy, SharedString,
    Subscription, Task, UniformListScrollHandle, Window,
};
use kwati_core::preview::{preview_from_reader, read_preview, Preview};
use kwati_core::thumbnail::{generate_preview_image, generate_thumbnail, is_pe_icon_path};
use kwati_core::{
    file_access, format_size, is_streamable_media, Backend, Entry, EntryKind, FileAccess,
    IconConfig, Local, Location, RemoteFileCache,
};

use crate::components::thumbnails::{global_thumbnail_pool, render_image_from_rgba};
use crate::components::{
    fast_icon_for_entry, icon, resolve_icon_color, resolved_icon, ui_button, Ellipsize, IconMotion,
    IconName, SpecialFolders, UiButtonTone,
};
use crate::state::{AppState, PreviewData, PreviewKind};
use crate::theme::Theme;
use crate::tokens::{radius, size, space, Fonts, TextRole, DATA_SIZE};
use crate::views::preview_info::{information_rows, information_table, InfoRow, SelectionTotals};
use crate::views::sidebar_view::system_home_dir;

const MAX_IMAGE_PREVIEW_BYTES: u64 = 50 * 1024 * 1024;
const MAX_PREVIEW_IMAGE_PX: u32 = 1024;
const MAX_PREVIEW_ICON_PX: u32 = 256;
const MAX_PREVIEW_LINE_CHARS: usize = 200;
const PREVIEW_DEBOUNCE: Duration = Duration::from_millis(50);
const PREVIEW_LINE_HEIGHT: Pixels = px(18.);
/// In a short panel the content keeps this height and the information below it scrolls.
const CONTENT_MIN_HEIGHT: Pixels = px(96.);

/// Checks if a file path is a supported image extension for `img` rendering.
pub fn is_image_path(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    matches!(
        ext.as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "bmp" | "ico" | "tiff" | "tif" | "avif"
    )
}

/// Returns a human-friendly description of the file kind based on path and classification.
pub fn file_kind_label(path: &Path, is_dir: bool, is_binary: bool) -> &'static str {
    if is_dir {
        return "Pasta";
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico" | "tiff" | "tif" | "avif" => {
            "Imagem"
        }
        "svg" => "Imagem vetorial SVG",
        "rs" => "Código-fonte Rust",
        "toml" => "Documento TOML",
        "json" => "Documento JSON",
        "md" => "Documento Markdown",
        "txt" => "Documento de texto",
        "html" | "htm" => "Documento HTML",
        "css" => "Folha de estilo CSS",
        "js" | "mjs" | "cjs" => "Arquivo JavaScript",
        "ts" => "Arquivo TypeScript",
        "py" => "Script Python",
        "sh" | "bash" | "zsh" => "Script Shell",
        "c" | "h" => "Código-fonte C",
        "cpp" | "hpp" | "cc" => "Código-fonte C++",
        "pdf" => "Documento PDF",
        "zip" | "tar" | "gz" | "bz2" | "xz" | "7z" => "Arquivo compactado",
        _ => {
            if is_binary {
                "Arquivo binário"
            } else {
                "Arquivo de texto"
            }
        }
    }
}

/// Metadata summary for the selected entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetadataSummary {
    pub name: String,
    pub path: PathBuf,
    /// `None` for folders and when the size is unknown.
    pub size: Option<u64>,
    pub modified: Option<SystemTime>,
    pub created: Option<SystemTime>,
    /// `None` until the file is read, and for remote files.
    pub access: Option<FileAccess>,
    pub is_dir: bool,
    pub is_image: bool,
    pub is_binary: bool,
    pub kind_label: String,
}

impl MetadataSummary {
    pub fn from_path(path: &Path, is_binary: bool) -> Self {
        let meta = fs::metadata(path).ok();
        Self::from_metadata(path, meta.as_ref(), is_binary)
    }

    fn from_metadata(path: &Path, meta: Option<&fs::Metadata>, is_binary: bool) -> Self {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| path.to_string_lossy().to_string());
        let is_dir = meta.map(|m| m.is_dir()).unwrap_or(false);
        let size = meta.map(|m| m.len()).filter(|_| !is_dir);
        let is_image = is_image_path(path);
        let kind_label = file_kind_label(path, is_dir, is_binary).to_string();

        Self {
            name,
            path: path.to_path_buf(),
            size,
            modified: meta.and_then(|m| m.modified().ok()),
            created: meta.and_then(|m| m.created().ok()),
            access: meta.and_then(|m| file_access(path, m)),
            is_dir,
            is_image,
            is_binary,
            kind_label,
        }
    }

    pub fn size_text(&self) -> String {
        format_size(self.size)
    }

    /// What the listing already says about an entry; the file itself is not read.
    pub fn from_listing(entry: &Entry) -> Self {
        let is_dir = entry.is_dir();
        Self {
            name: entry.display_name(),
            path: entry.path.clone(),
            size: entry.size.filter(|_| !is_dir),
            modified: entry.modified,
            created: entry.created,
            access: None,
            is_dir,
            is_image: is_image_path(&entry.path),
            is_binary: false,
            kind_label: file_kind_label(&entry.path, is_dir, false).to_string(),
        }
    }

    /// Takes the size and the dates of a listing that was just reloaded. Returns whether
    /// anything changed.
    pub fn apply_listing(&mut self, entry: &Entry) -> bool {
        let size = entry.size.or(self.size).filter(|_| !self.is_dir);
        let modified = entry.modified.or(self.modified);
        let created = entry.created.or(self.created);
        let changed = (size, modified, created) != (self.size, self.modified, self.created);
        (self.size, self.modified, self.created) = (size, modified, created);
        changed
    }

    /// Completes what a load read with what the listing said before it. The load is the fresher
    /// of the two.
    pub fn complete_from_listing(&mut self, entry: &Entry) {
        let could_not_read = !self.is_dir && self.size.is_none();
        if could_not_read && entry.is_dir() {
            self.is_dir = true;
            self.is_binary = false;
            self.kind_label = file_kind_label(&self.path, true, false).to_string();
        }
        self.size = self.size.or(entry.size).filter(|_| !self.is_dir);
        self.modified = self.modified.or(entry.modified);
        self.created = self.created.or(entry.created);
    }
}

/// Splits preview text into bounded visual lines so GPUI only shapes visible rows.
pub fn prepare_preview_lines(text: &str) -> Vec<SharedString> {
    if text.is_empty() {
        return Vec::new();
    }

    let trimmed = text.strip_suffix('\n').unwrap_or(text);
    let mut lines = Vec::new();

    for raw_line in trimmed.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let expanded: std::borrow::Cow<'_, str> = if line.contains('\t') {
            std::borrow::Cow::Owned(line.replace('\t', "    "))
        } else {
            std::borrow::Cow::Borrowed(line)
        };

        if expanded.is_empty() {
            lines.push(SharedString::from(""));
            continue;
        }

        let mut chunk_start = 0;
        let mut char_count = 0;
        for (byte_idx, _) in expanded.char_indices() {
            if char_count == MAX_PREVIEW_LINE_CHARS {
                lines.push(SharedString::from(
                    expanded[chunk_start..byte_idx].to_owned(),
                ));
                chunk_start = byte_idx;
                char_count = 0;
            }
            char_count += 1;
        }
        lines.push(SharedString::from(expanded[chunk_start..].to_owned()));
    }

    lines
}

/// Computes the preview data and metadata summary for a given path.
pub fn generate_preview_for(path: &Path) -> (PreviewData, MetadataSummary) {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let meta = fs::metadata(path).ok();
    let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
    let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);

    if is_dir {
        let summary = MetadataSummary::from_metadata(path, meta.as_ref(), false);
        return (
            PreviewData {
                path: path.to_path_buf(),
                kind: PreviewKind::Binary { name, size },
            },
            summary,
        );
    }

    let is_regular = meta.as_ref().is_some_and(|m| m.file_type().is_file());
    if let Some(ref m) = meta {
        if !m.file_type().is_file() {
            let summary = MetadataSummary::from_metadata(path, Some(m), true);
            return (
                PreviewData {
                    path: path.to_path_buf(),
                    kind: PreviewKind::Unavailable(
                        "Arquivo especial — pré-visualização indisponível".into(),
                    ),
                },
                summary,
            );
        }
    }

    if is_regular && is_image_path(path) {
        let summary = MetadataSummary::from_metadata(path, meta.as_ref(), false);
        let kind = if size > MAX_IMAGE_PREVIEW_BYTES {
            PreviewKind::Unavailable("Imagem grande demais para pré-visualizar".into())
        } else {
            PreviewKind::Image(path.to_path_buf())
        };
        return (
            PreviewData {
                path: path.to_path_buf(),
                kind,
            },
            summary,
        );
    }

    match read_preview(path) {
        Ok(Preview::Text(text)) => {
            let summary = MetadataSummary::from_metadata(path, meta.as_ref(), false);
            (
                PreviewData {
                    path: path.to_path_buf(),
                    kind: PreviewKind::Text(text),
                },
                summary,
            )
        }
        Ok(Preview::Binary) | Err(_) => {
            let summary = MetadataSummary::from_metadata(path, meta.as_ref(), true);
            (
                PreviewData {
                    path: path.to_path_buf(),
                    kind: PreviewKind::Binary { name, size },
                },
                summary,
            )
        }
    }
}

/// Computes preview data and metadata summary for a remote file via its [`Backend`].
pub fn generate_remote_preview_for(
    backend: &dyn Backend,
    location: &Location,
    cache: &RemoteFileCache,
    listed: Option<&Entry>,
) -> (PreviewData, MetadataSummary) {
    let path = location.path();
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();

    let (is_dir, size, is_regular) = match listed.and_then(|e| e.size.map(|s| (e.is_dir(), s))) {
        Some((dir, s)) => (dir, Some(s), !dir),
        None => match backend.stat(location).ok() {
            Some(m) => (
                m.kind == EntryKind::Dir,
                (m.kind == EntryKind::File).then_some(m.len),
                m.kind == EntryKind::File,
            ),
            None => match listed {
                Some(entry) => (entry.is_dir(), entry.size, !entry.is_dir()),
                None => {
                    let summary = MetadataSummary {
                        name,
                        path: path.to_path_buf(),
                        size: None,
                        modified: None,
                        created: None,
                        access: None,
                        is_dir: false,
                        is_image: is_image_path(path),
                        is_binary: true,
                        kind_label: file_kind_label(path, false, true).to_string(),
                    };
                    return (
                        PreviewData {
                            path: path.to_path_buf(),
                            kind: PreviewKind::Unavailable(
                                "Não foi possível ler o arquivo remoto".into(),
                            ),
                        },
                        summary,
                    );
                }
            },
        },
    };

    let shown_size = size.filter(|_| !is_dir);
    let size = size.unwrap_or(0);

    let build_summary = |is_binary: bool| MetadataSummary {
        name: name.clone(),
        path: path.to_path_buf(),
        size: shown_size,
        modified: listed.and_then(|entry| entry.modified),
        created: listed.and_then(|entry| entry.created),
        access: None,
        is_dir,
        is_image: is_image_path(path),
        is_binary,
        kind_label: file_kind_label(path, is_dir, is_binary).to_string(),
    };

    if is_dir {
        let summary = build_summary(false);
        return (
            PreviewData {
                path: path.to_path_buf(),
                kind: PreviewKind::Binary { name, size: 0 },
            },
            summary,
        );
    }

    if !is_regular {
        let summary = build_summary(true);
        return (
            PreviewData {
                path: path.to_path_buf(),
                kind: PreviewKind::Unavailable("Special file — preview not available".into()),
            },
            summary,
        );
    }

    if is_image_path(path) {
        let summary = build_summary(false);
        let kind = if size > MAX_IMAGE_PREVIEW_BYTES {
            PreviewKind::Unavailable("Imagem grande demais para pré-visualizar".into())
        } else {
            match fetch_remote_preview_copy(backend, location, cache, size) {
                Ok(preview_path) => PreviewKind::Image(preview_path),
                Err(_) => PreviewKind::Binary { name, size },
            }
        };
        return (
            PreviewData {
                path: path.to_path_buf(),
                kind,
            },
            summary,
        );
    }

    if is_streamable_media(path) {
        let summary = build_summary(true);
        return (
            PreviewData {
                path: path.to_path_buf(),
                kind: PreviewKind::Binary { name, size },
            },
            summary,
        );
    }

    let preview = backend
        .open_read(location)
        .ok()
        .and_then(|reader| preview_from_reader(reader).ok());
    match preview {
        Some(Preview::Text(text)) => {
            let summary = build_summary(false);
            (
                PreviewData {
                    path: path.to_path_buf(),
                    kind: PreviewKind::Text(text),
                },
                summary,
            )
        }
        _ => {
            let summary = build_summary(true);
            (
                PreviewData {
                    path: path.to_path_buf(),
                    kind: PreviewKind::Binary { name, size },
                },
                summary,
            )
        }
    }
}

/// The local copy of a remote file in the preview cache, downloaded unless a copy of the same
/// size is already there. Shared by the preview pane and grid thumbnails.
pub(crate) fn fetch_remote_preview_copy(
    backend: &dyn Backend,
    location: &Location,
    cache: &RemoteFileCache,
    size: u64,
) -> std::io::Result<PathBuf> {
    let preview_path = cache.preview_path_for(location);
    if !fs::metadata(&preview_path).is_ok_and(|m| m.len() == size) {
        download_preview_file(backend, location, &preview_path)?;
    }
    Ok(preview_path)
}

fn download_preview_file(
    backend: &dyn Backend,
    location: &Location,
    dest: &Path,
) -> std::io::Result<()> {
    static DOWNLOAD_ID: AtomicU64 = AtomicU64::new(0);
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    // The preview pane and a grid thumbnail can fetch the same file at once; separate partial
    // files keep the two downloads from writing into each other.
    let tmp = dest.with_extension(format!(
        "kwati-preview-part-{}",
        DOWNLOAD_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let mut reader = backend
        .open_read(location)
        .map_err(|e| std::io::Error::other(e.to_string()))?;
    let result = fs::File::create(&tmp)
        .and_then(|mut file| std::io::copy(&mut reader, &mut file))
        .and_then(|_| fs::rename(&tmp, dest));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

pub enum PreviewViewEvent {
    Open,
    OpenWith,
}

impl EventEmitter<PreviewViewEvent> for PreviewView {}

pub struct PreviewView {
    pub app_state: Entity<AppState>,
    pub current_path: Option<PathBuf>,
    current_location: Option<Location>,
    pub metadata: Option<MetadataSummary>,
    /// Built when `metadata` changes: reading the time zone can touch the disk.
    pub information: Vec<InfoRow>,
    pub selection_totals: Option<SelectionTotals>,
    information_scroll: ScrollHandle,
    open_handle: FocusHandle,
    open_with_handle: FocusHandle,
    text_lines: Arc<Vec<SharedString>>,
    text_lines_path: Option<PathBuf>,
    decoded_image: Option<(PathBuf, Arc<RenderImage>)>,
    decoded_image_failed_path: Option<PathBuf>,
    text_scroll_handle: UniformListScrollHandle,
    load_task: Option<Task<()>>,
    /// The entry behind `current_location` when the panel last took its size and dates.
    listed: Option<Entry>,
    request_generation: u64,
    preview_generation: Arc<AtomicU64>,
    last_icon_config: IconConfig,
    special_folders: SpecialFolders,
    _subscription: Subscription,
}

impl PreviewView {
    pub fn new(app_state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let last_icon_config = app_state.read(cx).icon_config.clone();
        let subscription = cx.observe(&app_state, |this, app_state, cx| {
            this.sync_with_selection(app_state, cx);
        });

        Self {
            app_state,
            current_path: None,
            current_location: None,
            metadata: None,
            information: Vec::new(),
            selection_totals: None,
            information_scroll: ScrollHandle::new(),
            open_handle: cx.focus_handle(),
            open_with_handle: cx.focus_handle(),
            text_lines: Arc::new(Vec::new()),
            text_lines_path: None,
            decoded_image: None,
            decoded_image_failed_path: None,
            text_scroll_handle: UniformListScrollHandle::new(),
            load_task: None,
            listed: None,
            request_generation: 0,
            preview_generation: Arc::new(AtomicU64::new(0)),
            last_icon_config,
            special_folders: SpecialFolders::from_system(),
            _subscription: subscription,
        }
    }

    pub fn has_decoded_image(&self) -> bool {
        self.decoded_image.is_some()
    }

    pub fn decoded_image_dimensions(&self) -> Option<(i32, i32)> {
        self.decoded_image.as_ref().map(|(_, img)| {
            let size = img.size(0);
            (size.width.0, size.height.0)
        })
    }

    fn set_metadata(&mut self, metadata: Option<MetadataSummary>) {
        self.metadata = metadata;
        self.rebuild_information();
    }

    fn rebuild_information(&mut self) {
        self.information = match (&self.metadata, &self.current_location) {
            (Some(summary), Some(location)) => {
                information_rows(summary, location, system_home_dir().as_deref(), &Local)
            }
            _ => Vec::new(),
        };
    }

    fn clear_text_cache(&mut self) {
        if !self.text_lines.is_empty() {
            self.text_lines = Arc::new(Vec::new());
        }
        self.text_lines_path = None;
    }

    fn clear_image_cache(&mut self, cx: &mut Context<Self>) {
        if let Some((_, old)) = self.decoded_image.take() {
            cx.drop_image(old, None);
        }
        self.decoded_image_failed_path = None;
    }

    /// `read_modified` runs after the content is shown, and only if the date is still unknown:
    /// an FTP server answers it by listing the whole folder again.
    fn spawn_preview_load(
        &mut self,
        target_path: PathBuf,
        allow_local_pe_icon: bool,
        cx: &mut Context<Self>,
        compute: impl FnOnce() -> (PreviewData, MetadataSummary) + Send + 'static,
        read_modified: impl FnOnce() -> Option<SystemTime> + Send + 'static,
    ) {
        let generation = self.request_generation;
        let preview_gen = Arc::clone(&self.preview_generation);
        let listed_before = self.listed.clone();
        self.load_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PREVIEW_DEBOUNCE).await;
            let still_current = this
                .read_with(cx, |view, _| view.request_generation == generation)
                .unwrap_or(false);
            if !still_current {
                return;
            }

            let (preview_data, summary, lines) = cx
                .background_executor()
                .spawn(async move {
                    let (preview_data, summary) = compute();
                    let lines = match &preview_data.kind {
                        PreviewKind::Text(text) => prepare_preview_lines(text),
                        _ => Vec::new(),
                    };
                    (preview_data, summary, lines)
                })
                .await;

            let decode_target = match &preview_data.kind {
                PreviewKind::Image(img_path) => Some((img_path.clone(), false)),
                PreviewKind::Binary { .. }
                    if allow_local_pe_icon
                        && !summary.is_dir
                        && is_pe_icon_path(&preview_data.path) =>
                {
                    Some((preview_data.path.clone(), true))
                }
                _ => None,
            };
            let decoded_image = if let Some((decode_path, is_pe_icon)) = decode_target {
                global_thumbnail_pool()
                    .submit(Some((preview_gen, generation)), move || {
                        let rgba = if is_pe_icon {
                            generate_thumbnail(&decode_path, MAX_PREVIEW_ICON_PX)
                        } else {
                            generate_preview_image(&decode_path, MAX_PREVIEW_IMAGE_PX)
                        };
                        rgba.ok().map(render_image_from_rgba)
                    })
                    .await
                    .ok()
                    .flatten()
            } else {
                None
            };

            let wants_date = this.update(cx, |view, cx| {
                if view.request_generation != generation {
                    if let Some(unused) = decoded_image {
                        cx.drop_image(unused, None);
                    }
                    return false;
                }
                let mut summary = summary;
                if let Some(entry) = &view.listed {
                    summary.complete_from_listing(entry);
                    if view.listed != listed_before {
                        summary.apply_listing(entry);
                    }
                }
                // A remote file of unknown size is a link or could not be reached.
                let wants_date = summary.modified.is_none() && summary.size.is_some();
                view.set_metadata(Some(summary));
                view.text_lines = Arc::new(lines);
                view.text_lines_path = Some(target_path.clone());
                view.clear_image_cache(cx);
                match &preview_data.kind {
                    PreviewKind::Image(img_path) => match decoded_image {
                        Some(img) => {
                            view.decoded_image = Some((img_path.clone(), img));
                        }
                        None => {
                            view.decoded_image_failed_path = Some(img_path.clone());
                        }
                    },
                    PreviewKind::Binary { .. } => {
                        if let Some(img) = decoded_image {
                            view.decoded_image = Some((preview_data.path.clone(), img));
                        }
                    }
                    _ => {}
                }
                view.text_scroll_handle
                    .scroll_to_item(0, ScrollStrategy::Top);
                view.app_state.update(cx, |state, _cx| {
                    state.set_preview(Some(preview_data));
                });
                cx.notify();
                wants_date
            });
            if !wants_date.unwrap_or(false) {
                return;
            }

            let modified = cx
                .background_executor()
                .spawn(async move { read_modified() })
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.request_generation != generation {
                    return;
                }
                if let Some(summary) = &mut view.metadata {
                    summary.modified = summary.modified.or(modified);
                    view.rebuild_information();
                    cx.notify();
                }
            });
        }));
    }

    fn cancel_pending_load(&mut self) {
        self.load_task = None;
        self.request_generation = self.request_generation.wrapping_add(1);
        self.preview_generation
            .store(self.request_generation, Ordering::Relaxed);
    }

    /// Synchronizes preview with the currently selected entry in AppState.
    pub fn sync_with_selection(&mut self, app_state: Entity<AppState>, cx: &mut Context<Self>) {
        let (preview_open, selected_location, icons_changed, totals_changed) = {
            let state = app_state.read(cx);
            let selected = if state.selection.len() == 1 && !state.trash_active {
                state.selection.iter().next().cloned()
            } else {
                None
            };
            let changed = state.icon_config != self.last_icon_config;
            if changed {
                self.last_icon_config = state.icon_config.clone();
            }
            let totals_changed = SelectionTotals::refresh(&mut self.selection_totals, state);
            (state.panels.preview_open, selected, changed, totals_changed)
        };

        if !preview_open {
            self.cancel_pending_load();
            self.clear_image_cache(cx);
            if self.current_path.is_some()
                || self.current_location.is_some()
                || self.metadata.is_some()
                || self.text_lines_path.is_some()
            {
                self.current_path = None;
                self.current_location = None;
                self.set_metadata(None);
                self.clear_text_cache();
            }
            return;
        }

        let Some(location) = selected_location else {
            self.cancel_pending_load();
            self.clear_image_cache(cx);
            let had_preview = app_state.read(cx).preview_state.is_some();
            if self.current_path.is_some()
                || self.current_location.is_some()
                || self.metadata.is_some()
                || had_preview
            {
                self.current_path = None;
                self.current_location = None;
                self.set_metadata(None);
                self.clear_text_cache();
                app_state.update(cx, |state, _cx| {
                    state.set_preview(None);
                });
                cx.notify();
            } else if icons_changed || totals_changed {
                cx.notify();
            }
            return;
        };

        let path = location.path().to_path_buf();
        if self.current_location.as_ref() == Some(&location) {
            let listed = app_state.read(cx).entry_by_path(&path);
            let mut information_changed = false;
            if listed != self.listed.as_ref() {
                self.listed = listed.cloned();
                if let (Some(summary), Some(entry)) = (&mut self.metadata, &self.listed) {
                    information_changed = summary.apply_listing(entry);
                }
            }
            if information_changed {
                self.rebuild_information();
            }
            if icons_changed || information_changed {
                cx.notify();
            }
            return;
        }
        self.information_scroll.set_offset(Point::default());

        let (listed, remote_ctx) = {
            let state = app_state.read(cx);
            let listed = state.entry_by_path(&path).cloned();
            let remote_ctx = if matches!(location, Location::Remote { .. }) {
                Some((
                    state.backend_for(&location),
                    Arc::clone(&state.remote_cache),
                ))
            } else {
                None
            };
            (listed, remote_ctx)
        };

        self.listed = listed.clone();

        match location {
            remote_loc @ Location::Remote { .. } => {
                self.cancel_pending_load();
                self.current_path = Some(path.clone());
                self.current_location = Some(remote_loc.clone());
                self.set_metadata(listed.as_ref().map(MetadataSummary::from_listing));
                self.clear_text_cache();
                self.clear_image_cache(cx);

                if listed.as_ref().is_some_and(|e| e.is_dir()) {
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    app_state.update(cx, |state, _cx| {
                        state.set_preview(Some(PreviewData {
                            path,
                            kind: PreviewKind::Binary { name, size: 0 },
                        }));
                    });
                    cx.notify();
                    return;
                }

                let Some((Some(backend), cache)) = remote_ctx else {
                    app_state.update(cx, |state, _cx| {
                        state.set_preview(Some(PreviewData {
                            path,
                            kind: PreviewKind::Unavailable("Servidor desconectado".into()),
                        }));
                    });
                    cx.notify();
                    return;
                };

                app_state.update(cx, |state, _cx| {
                    state.set_preview(Some(PreviewData {
                        path: path.clone(),
                        kind: PreviewKind::Loading,
                    }));
                });
                cx.notify();

                let dated_backend = Arc::clone(&backend);
                let dated_location = remote_loc.clone();
                self.spawn_preview_load(
                    path,
                    false,
                    cx,
                    move || {
                        generate_remote_preview_for(&*backend, &remote_loc, &cache, listed.as_ref())
                    },
                    move || dated_backend.stat_modified(&dated_location).ok().flatten(),
                );
            }
            local_loc @ Location::Local(_) => {
                self.cancel_pending_load();
                self.current_path = Some(path.clone());
                self.current_location = Some(local_loc);
                self.set_metadata(listed.as_ref().map(MetadataSummary::from_listing));
                self.clear_text_cache();
                self.clear_image_cache(cx);

                app_state.update(cx, |state, _cx| {
                    state.set_preview(Some(PreviewData {
                        path: path.clone(),
                        kind: PreviewKind::Loading,
                    }));
                });
                cx.notify();

                let path_for_bg = path.clone();
                self.spawn_preview_load(
                    path,
                    true,
                    cx,
                    move || generate_preview_for(&path_for_bg),
                    || None,
                );
            }
        }
    }
}

enum RenderPreviewBody {
    Text(Arc<Vec<SharedString>>),
    Image(Arc<RenderImage>),
    Binary(Option<Arc<RenderImage>>),
    Unavailable(String),
    Loading,
}

impl Render for PreviewView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx);
        let fonts = Fonts::get(cx);

        let (preview_snapshot, icon_prefs, icon_resolver) = {
            let state = self.app_state.read(cx);
            let snap = state.preview_state.as_ref().map(|preview_data| {
                let path = preview_data.path.clone();
                let body = match &preview_data.kind {
                    PreviewKind::Text(text) => {
                        if self.text_lines_path.as_ref() == Some(&path) {
                            Ok(RenderPreviewBody::Text(self.text_lines.clone()))
                        } else {
                            Err((path.clone(), text.clone()))
                        }
                    }
                    PreviewKind::Image(img_path) => {
                        if let Some((cached_path, image)) = &self.decoded_image {
                            if cached_path == img_path {
                                Ok(RenderPreviewBody::Image(Arc::clone(image)))
                            } else {
                                Ok(RenderPreviewBody::Loading)
                            }
                        } else if self.decoded_image_failed_path.as_ref() == Some(img_path) {
                            Ok(RenderPreviewBody::Unavailable(
                                "Não foi possível pré-visualizar a imagem".into(),
                            ))
                        } else {
                            Ok(RenderPreviewBody::Loading)
                        }
                    }
                    PreviewKind::Binary { .. } => {
                        let icon_image = self
                            .decoded_image
                            .as_ref()
                            .filter(|(cached_path, _)| cached_path == &path)
                            .map(|(_, image)| Arc::clone(image));
                        Ok(RenderPreviewBody::Binary(icon_image))
                    }
                    PreviewKind::Unavailable(reason) => {
                        Ok(RenderPreviewBody::Unavailable(reason.clone()))
                    }
                    PreviewKind::Loading => Ok(RenderPreviewBody::Loading),
                };
                (path, body)
            });
            (
                snap,
                state.icon_config.active.clone(),
                state.icon_resolver.clone(),
            )
        };

        let Some((preview_path, body_or_uncached)) = preview_snapshot else {
            let (message, size) = match &self.selection_totals {
                Some(totals) => (
                    format!("{} itens selecionados", totals.count).into(),
                    totals.size.clone(),
                ),
                None => (SharedString::from("Nenhum arquivo selecionado"), None),
            };
            return div()
                .size_full()
                .p_4()
                .border_l_1()
                .border_color(theme.border)
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_2()
                .child(icon(IconName::File).text_color(theme.border_strong))
                .child(
                    div()
                        .text_body()
                        .text_color(theme.text_muted)
                        .child(message),
                )
                .children(size.map(|size| {
                    div()
                        .text_data(&fonts)
                        .text_color(theme.text_muted)
                        .child(size)
                }));
        };

        let body = match body_or_uncached {
            Ok(body) => body,
            Err((path, text)) => {
                let lines = Arc::new(prepare_preview_lines(&text));
                self.text_lines = lines.clone();
                self.text_lines_path = Some(path);
                RenderPreviewBody::Text(lines)
            }
        };

        let file_name = preview_path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| preview_path.to_string_lossy().to_string());

        let summary_text = self.metadata.as_ref().map(|summary| match summary.size {
            Some(_) => format!("{} · {}", summary.kind_label, summary.size_text()),
            None => summary.kind_label.clone(),
        });
        let is_dir = self.metadata.as_ref().is_some_and(|m| m.is_dir);
        let is_remote = matches!(self.current_location, Some(Location::Remote { .. }));
        let header_icon =
            fast_icon_for_entry(&preview_path, is_dir, is_remote, &self.special_folders).0;
        let header_icon_color = resolve_icon_color(header_icon.key_name(), &icon_prefs, &theme);

        let can_open_with = !is_remote && self.metadata.as_ref().is_some_and(|m| !m.is_dir);
        let open_focused = self.open_handle.is_focused(window);
        let open_with_focused = self.open_with_handle.is_focused(window);
        let emit = |event: fn() -> PreviewViewEvent| {
            let view = cx.entity();
            move |_: &mut Window, cx: &mut App| view.update(cx, |_, cx| cx.emit(event()))
        };
        let actions = div()
            .flex()
            .flex_wrap()
            .gap(space::S4)
            .child(
                ui_button(
                    "preview-open",
                    "Abrir",
                    UiButtonTone::Primary,
                    &self.open_handle,
                    open_focused,
                    &theme,
                    emit(|| PreviewViewEvent::Open),
                )
                .debug_selector(|| "preview-open".into()),
            )
            .when(can_open_with, |actions| {
                actions.child(
                    ui_button(
                        "preview-open-with",
                        "Abrir com…",
                        UiButtonTone::Ghost,
                        &self.open_with_handle,
                        open_with_focused,
                        &theme,
                        emit(|| PreviewViewEvent::OpenWith),
                    )
                    .debug_selector(|| "preview-open-with".into()),
                )
            });

        let content = div()
            .debug_selector(|| "preview-content".into())
            .flex_1()
            .min_h(CONTENT_MIN_HEIGHT)
            .p(space::S8)
            .rounded(radius::CONTROL)
            .bg(theme.surface_raised)
            .overflow_hidden();
        let centered = |content: Div| {
            content
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(space::S8)
                .text_center()
                .text_body()
                .text_color(theme.text_muted)
        };

        div()
            .size_full()
            .p(space::S12)
            .border_l_1()
            .border_color(theme.border)
            .flex()
            .flex_col()
            .gap(space::S12)
            .overflow_hidden()
            .child(match body {
                RenderPreviewBody::Text(lines) if lines.is_empty() => {
                    centered(content).child("Arquivo vazio")
                }
                RenderPreviewBody::Text(lines) => {
                    let line_count = lines.len();
                    let line_color = theme.text;
                    let mono_font = fonts.mono.clone();
                    content.child(
                        uniform_list(
                            "preview_text_lines",
                            line_count,
                            cx.processor(
                                move |_this: &mut PreviewView,
                                      range: std::ops::Range<usize>,
                                      _window,
                                      _cx| {
                                    range
                                        .filter_map(|ix| {
                                            lines.get(ix).map(|line| {
                                                div()
                                                    .id(ix)
                                                    .w_full()
                                                    .h(PREVIEW_LINE_HEIGHT)
                                                    .font_family(mono_font.clone())
                                                    .text_size(DATA_SIZE)
                                                    .text_color(line_color)
                                                    .whitespace_nowrap()
                                                    .overflow_hidden()
                                                    .child(line.clone())
                                                    .into_any_element()
                                            })
                                        })
                                        .collect()
                                },
                            ),
                        )
                        .track_scroll(self.text_scroll_handle.clone())
                        .size_full(),
                    )
                }
                RenderPreviewBody::Image(image) => centered(content).child(
                    img(image)
                        .max_w_full()
                        .max_h_full()
                        .object_fit(ObjectFit::Contain),
                ),
                RenderPreviewBody::Binary(icon_image) => centered(content)
                    .child(match icon_image {
                        Some(image) => img(image)
                            .size(px(96.))
                            .max_w_full()
                            .max_h_full()
                            .object_fit(ObjectFit::Contain)
                            .into_any_element(),
                        None => resolved_icon(
                            header_icon,
                            IconMotion::Rest,
                            size::ICON,
                            header_icon_color,
                            &icon_prefs,
                            &icon_resolver,
                        ),
                    })
                    .when(!is_dir, |content| {
                        content.child("Arquivo binário — pré-visualização indisponível")
                    }),
                RenderPreviewBody::Unavailable(reason) => centered(content).child(reason),
                RenderPreviewBody::Loading => {
                    centered(content).child("Carregando pré-visualização...")
                }
            })
            .child(
                div()
                    .id("preview-information")
                    .debug_selector(|| "preview-information".into())
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.information_scroll)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(space::S12)
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(space::S4)
                                    .child(
                                        div()
                                            .ellipsize()
                                            .text_title()
                                            .text_color(theme.text)
                                            .child(file_name),
                                    )
                                    .children(summary_text.map(|text| {
                                        div()
                                            .ellipsize()
                                            .text_label()
                                            .text_color(theme.text_muted)
                                            .child(text)
                                    })),
                            )
                            .child(actions)
                            .child(information_table(&self.information, &theme, &fonts)),
                    ),
            )
    }
}
