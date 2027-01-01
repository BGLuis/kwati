//! File preview side panel view (owned by inspect-worker for #15).
//!
//! Renders textual previews or image previews (via `img`) for the currently selected file,
//! with binary file fallback and metadata summary.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use futures::channel::oneshot;
use gpui::{
    div, img, prelude::*, px, uniform_list, App, Context, Div, Entity, EventEmitter, FocusHandle,
    ObjectFit, Pixels, Point, RenderImage, ScrollHandle, ScrollStrategy, SharedString,
    Subscription, Task, UniformListScrollHandle, Window,
};
use kwati_core::folder_preview::{
    inspect_folder_preview, load_folder_preview_thumbnails, render_folder_pile_preview,
    FolderPreviewPalette, FolderPreviewSummary,
};
use kwati_core::preview::{preview_from_reader_bounded, read_preview_bounded, Preview};
use kwati_core::thumbnail::{generate_preview_image, generate_thumbnail, is_pe_icon_path};
use kwati_core::{
    file_access, format_count_pt, format_size, is_archive_path, is_streamable_media,
    preview_archive, ArchiveListing, ArchivePreview, ArchivePreviewLimits, Backend, Entry,
    EntryKind, FileAccess, IconConfig, Local, Location, RemoteFileCache,
};

use crate::components::icon::render_duotone_folder_icon;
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
const FOLDER_PILE_WIDTH: u32 = 220;
const FOLDER_PILE_HEIGHT: u32 = 152;
const FOLDER_PILE_THUMB_PX: u32 = 128;
/// Maximum bytes read from disk or remote server for a text preview snippet.
pub const MAX_PREVIEW_TEXT_BYTES: usize = 8 * 1024;
/// Maximum visual lines prepared and rendered in the text preview pane.
pub const MAX_PREVIEW_LINES: usize = 80;
const MAX_PREVIEW_LINE_CHARS: usize = 200;
const PREVIEW_DEBOUNCE: Duration = Duration::from_millis(50);
const PREVIEW_LINE_HEIGHT: Pixels = px(18.);
/// Deeper folders in an archive are drawn at this level, so their names keep some width.
const MAX_ARCHIVE_INDENT: usize = 8;
/// In a short panel the content keeps this height and the information below it scrolls.
const CONTENT_MIN_HEIGHT: Pixels = px(96.);

/// Formats a concise Portuguese count label for a folder preview summary.
pub fn format_folder_preview_count(summary: &FolderPreviewSummary) -> String {
    if summary.total_items == 0 {
        return if summary.truncated {
            "Sem itens visíveis".into()
        } else {
            "Pasta vazia".into()
        };
    }
    if summary.truncated {
        return format!("{}+ itens", summary.total_items);
    }
    match (summary.subfolder_count, summary.file_count) {
        (0, files) => {
            if files == 1 {
                "1 arquivo".into()
            } else {
                format!("{files} arquivos")
            }
        }
        (dirs, 0) => {
            if dirs == 1 {
                "1 subpasta".into()
            } else {
                format!("{dirs} subpastas")
            }
        }
        (dirs, files) => {
            let sub_label = if dirs == 1 { "subpasta" } else { "subpastas" };
            let file_label = if files == 1 { "arquivo" } else { "arquivos" };
            format!("{dirs} {sub_label}, {files} {file_label}")
        }
    }
}

fn with_alpha(color: gpui::Rgba, alpha: f32) -> gpui::Hsla {
    let mut hsla: gpui::Hsla = color.into();
    hsla.a = alpha.clamp(0.0, 1.0);
    hsla
}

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
        _ if is_archive_path(path) => "Arquivo compactado",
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

/// Bounded visual lines prepared for the text preview pane, plus whether the file was cut short.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedPreviewText {
    pub lines: Vec<SharedString>,
    pub truncated: bool,
}

/// Strips ANSI/VT escape sequences (CSI/OSC/2-byte ESC), expands tabs, and removes remaining
/// control characters so terminal logs like `nohup.out` never trigger cosmic-text font-fallback
/// storms for unmapped control glyphs (`U+001B`, etc.) on the GPUI UI thread.
fn sanitize_preview_line(line: &str) -> std::borrow::Cow<'_, str> {
    let needs_clean =
        line.bytes().any(|b| b < 0x20 || b == 0x7f) || line.chars().any(char::is_control);
    if !needs_clean {
        return std::borrow::Cow::Borrowed(line);
    }

    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == 0x1b {
            // ESC sequence
            if let Some(&next) = bytes.get(i + 1) {
                if next == b'[' {
                    // CSI: ESC [ <0x30..=0x3F>* <0x20..=0x2F>* <0x40..=0x7E>
                    i += 2;
                    while i < bytes.len() && (0x20..=0x3f).contains(&bytes[i]) {
                        i += 1;
                    }
                    if i < bytes.len() && (0x40..=0x7e).contains(&bytes[i]) {
                        i += 1;
                    }
                    continue;
                } else if next == b']' {
                    // OSC: ESC ] ... (BEL | ST)
                    i += 2;
                    while i < bytes.len() {
                        if bytes[i] == 0x07 {
                            i += 1;
                            break;
                        }
                        if bytes[i] == 0x1b && bytes.get(i + 1) == Some(&b'\\') {
                            i += 2;
                            break;
                        }
                        i += 1;
                    }
                    continue;
                } else if (0x20..=0x2f).contains(&next) {
                    // nF escape sequence: ESC <0x20..=0x2F>+ <0x30..=0x7E>
                    i += 2;
                    while i < bytes.len() && (0x20..=0x2f).contains(&bytes[i]) {
                        i += 1;
                    }
                    if i < bytes.len() && (0x30..=0x7e).contains(&bytes[i]) {
                        i += 1;
                    }
                    continue;
                } else if (0x30..=0x7e).contains(&next) {
                    // 2-byte ESC sequence (e.g. ESC c, ESC M, ESC =, ESC >)
                    i += 2;
                    continue;
                }
            }
            i += 1;
            continue;
        }
        if b == b'\t' {
            out.push_str("    ");
            i += 1;
            continue;
        }
        if b < 0x20 || b == 0x7f {
            i += 1;
            continue;
        }
        // Valid UTF-8 scalar from `line`
        let ch = line[i..].chars().next().unwrap();
        let ch_len = ch.len_utf8();
        if !ch.is_control() {
            out.push(ch);
        }
        i += ch_len;
    }

    std::borrow::Cow::Owned(out)
}

/// Splits preview text into at most [`MAX_PREVIEW_LINES`] bounded visual lines (and at most
/// [`MAX_PREVIEW_TEXT_BYTES`] bytes) so huge text files never stall shaping or layout.
pub fn prepare_preview_text(text: &str, total_file_bytes: Option<u64>) -> PreparedPreviewText {
    let mut truncated = total_file_bytes.is_some_and(|total| total > text.len() as u64);
    if text.is_empty() {
        return PreparedPreviewText {
            lines: Vec::new(),
            truncated,
        };
    }

    let capped_text = if text.len() > MAX_PREVIEW_TEXT_BYTES {
        truncated = true;
        let mut end = MAX_PREVIEW_TEXT_BYTES;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        &text[..end]
    } else {
        text
    };

    let trimmed = capped_text.strip_suffix('\n').unwrap_or(capped_text);
    let mut lines = Vec::with_capacity(MAX_PREVIEW_LINES.min(64));

    'outer: for raw_line in trimmed.split('\n') {
        if lines.len() >= MAX_PREVIEW_LINES {
            truncated = true;
            break;
        }

        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let expanded = sanitize_preview_line(line);

        if expanded.is_empty() {
            lines.push(SharedString::from(""));
            continue;
        }

        let mut chunk_start = 0;
        let mut char_count = 0;
        for (byte_idx, _) in expanded.char_indices() {
            if char_count == MAX_PREVIEW_LINE_CHARS {
                if lines.len() >= MAX_PREVIEW_LINES {
                    truncated = true;
                    break 'outer;
                }
                lines.push(SharedString::from(
                    expanded[chunk_start..byte_idx].to_owned(),
                ));
                chunk_start = byte_idx;
                char_count = 0;
            }
            char_count += 1;
        }
        if lines.len() >= MAX_PREVIEW_LINES {
            truncated = true;
            break;
        }
        lines.push(SharedString::from(expanded[chunk_start..].to_owned()));
    }

    PreparedPreviewText { lines, truncated }
}

/// Splits preview text into bounded visual lines so GPUI only shapes visible rows.
pub fn prepare_preview_lines(text: &str) -> Vec<SharedString> {
    prepare_preview_text(text, None).lines
}

fn clip_lines_to_max_chars(lines: &[SharedString], max_chars: usize) -> Vec<SharedString> {
    lines
        .iter()
        .map(|line| {
            let s = line.as_ref();
            match s.char_indices().nth(max_chars) {
                Some((cut_idx, _)) => SharedString::from(s[..cut_idx].to_owned()),
                None => line.clone(),
            }
        })
        .collect()
}

/// Computes the preview data and metadata summary for a given path.
pub fn generate_preview_for(path: &Path) -> (PreviewData, MetadataSummary) {
    generate_preview_for_with_options(path, false)
}

/// Computes the preview data and metadata summary for a given path, honoring `show_hidden`
/// when inspecting local folders.
pub fn generate_preview_for_with_options(
    path: &Path,
    show_hidden: bool,
) -> (PreviewData, MetadataSummary) {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let meta = fs::metadata(path).ok();
    let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
    let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);

    if is_dir {
        let summary = MetadataSummary::from_metadata(path, meta.as_ref(), false);
        let folder_summary = inspect_folder_preview(path, show_hidden).ok();
        return (
            PreviewData {
                path: path.to_path_buf(),
                kind: PreviewKind::Folder {
                    name,
                    summary: folder_summary,
                },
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

    match read_preview_bounded(path, MAX_PREVIEW_TEXT_BYTES) {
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

/// Looks inside a local archive. It can take as long as [`ArchivePreviewLimits::time`], so it runs
/// on a thread of its own.
pub fn generate_archive_preview(
    path: &Path,
    limits: &ArchivePreviewLimits,
    cancel: &AtomicBool,
) -> (PreviewKind, PreparedPreviewText) {
    let mut text = PreparedPreviewText {
        lines: Vec::new(),
        truncated: false,
    };
    let kind = match preview_archive(path, limits, cancel) {
        Ok(ArchivePreview::Listing(mut listing)) => {
            for row in &mut listing.rows {
                row.name = sanitize_preview_line(&row.name)
                    .chars()
                    .take(MAX_PREVIEW_LINE_CHARS)
                    .collect();
            }
            PreviewKind::Archive(Arc::new(listing))
        }
        Ok(ArchivePreview::File(Preview::Text(content))) => {
            text = prepare_preview_text(&content, None);
            PreviewKind::Text(content)
        }
        Ok(ArchivePreview::File(Preview::Binary)) => {
            PreviewKind::Unavailable("O arquivo compactado contém dados binários".into())
        }
        Err(err) if err.is_password_error() => {
            PreviewKind::Unavailable("Conteúdo protegido por senha".into())
        }
        Err(_) => PreviewKind::Unavailable("Não foi possível ler o arquivo compactado".into()),
    };
    (kind, text)
}

/// The totals of an archive, and what the list above them leaves out.
pub fn archive_listing_summary(listing: &ArchiveListing) -> (String, Option<String>) {
    let count = |n: usize, one: &str, many: &str| {
        format!(
            "{} {}",
            format_count_pt(n as u64),
            if n == 1 { one } else { many }
        )
    };
    let totals = format!(
        "{}, {} · {}",
        count(listing.file_count, "arquivo", "arquivos"),
        count(listing.dir_count, "pasta", "pastas"),
        format_size(Some(listing.total_size)),
    );

    let items = listing.file_count + listing.dir_count;
    let mut notes = Vec::new();
    if listing.incomplete {
        notes.push("Listagem parcial".to_string());
    }
    if listing.rows.len() < items {
        notes.push(format!(
            "Mostrando {} de {} itens",
            format_count_pt(listing.rows.len() as u64),
            format_count_pt(items as u64)
        ));
    }
    if listing.encrypted {
        notes.push("Protegido por senha".to_string());
    }
    (totals, (!notes.is_empty()).then(|| notes.join(" · ")))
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
                kind: PreviewKind::Folder {
                    name,
                    summary: None,
                },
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
        .and_then(|reader| preview_from_reader_bounded(reader, MAX_PREVIEW_TEXT_BYTES).ok());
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
    text_truncated: bool,
    clipped_text_cache: Option<(PathBuf, usize, Arc<Vec<SharedString>>)>,
    decoded_image: Option<(PathBuf, Arc<RenderImage>)>,
    decoded_folder_is_dark: Option<bool>,
    decoded_image_failed_path: Option<PathBuf>,
    text_scroll_handle: UniformListScrollHandle,
    load_task: Option<Task<()>>,
    /// The entry behind `current_location` when the panel last took its size and dates.
    listed: Option<Entry>,
    request_generation: u64,
    preview_generation: Arc<AtomicU64>,
    /// Stops the look inside an archive when its preview is no longer wanted.
    #[doc(hidden)]
    pub archive_cancel: Arc<AtomicBool>,
    last_icon_config: IconConfig,
    last_show_hidden: bool,
    last_is_dark: bool,
    special_folders: SpecialFolders,
    _subscription: Subscription,
    _theme_subscription: Subscription,
    /// How many times this view was drawn, for tests of what a change draws again.
    #[doc(hidden)]
    pub render_count: usize,
}

impl PreviewView {
    pub fn new(app_state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let (last_icon_config, last_show_hidden) = {
            let state = app_state.read(cx);
            (state.icon_config.clone(), state.show_hidden)
        };
        let last_is_dark = Theme::get(cx).is_dark();
        let subscription = cx.observe(&app_state, |this, app_state, cx| {
            this.sync_with_selection(app_state, cx);
            cx.notify();
        });
        let theme_subscription = cx.observe_global::<Theme>(|this, cx| {
            let is_dark = Theme::get(cx).is_dark();
            if is_dark == this.last_is_dark {
                return;
            }
            this.last_is_dark = is_dark;
            this.rebuild_folder_pile_for_theme(cx);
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
            text_truncated: false,
            clipped_text_cache: None,
            decoded_image: None,
            decoded_folder_is_dark: None,
            decoded_image_failed_path: None,
            text_scroll_handle: UniformListScrollHandle::new(),
            load_task: None,
            listed: None,
            request_generation: 0,
            preview_generation: Arc::new(AtomicU64::new(0)),
            archive_cancel: Arc::new(AtomicBool::new(false)),
            last_icon_config,
            last_show_hidden,
            last_is_dark,
            special_folders: SpecialFolders::from_system(),
            _subscription: subscription,
            _theme_subscription: theme_subscription,
            render_count: 0,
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

    pub fn decoded_folder_is_dark(&self) -> Option<bool> {
        self.decoded_folder_is_dark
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
        self.text_truncated = false;
        self.clipped_text_cache = None;
    }

    pub fn is_text_truncated(&self) -> bool {
        self.text_truncated
    }

    pub fn cached_text_line_count(&self) -> usize {
        self.text_lines.len()
    }

    fn visible_text_lines_for_width(
        &mut self,
        path: &Path,
        preview_width_px: f32,
    ) -> Arc<Vec<SharedString>> {
        // Quantize to 16-char buckets so resizing the preview pane does not rebuild on every pixel.
        let approx_chars = ((preview_width_px - 40.0).max(120.0) / 6.5).ceil() as usize + 8;
        let bucket = approx_chars.div_ceil(16) * 16;
        let max_chars = bucket.clamp(48, MAX_PREVIEW_LINE_CHARS);
        if max_chars >= MAX_PREVIEW_LINE_CHARS {
            return Arc::clone(&self.text_lines);
        }
        if let Some((cached_path, cached_max, cached_lines)) = &self.clipped_text_cache {
            if cached_path == path && *cached_max == max_chars {
                return Arc::clone(cached_lines);
            }
        }
        let clipped = Arc::new(clip_lines_to_max_chars(&self.text_lines, max_chars));
        self.clipped_text_cache = Some((path.to_path_buf(), max_chars, Arc::clone(&clipped)));
        clipped
    }

    fn clear_image_cache(&mut self, cx: &mut Context<Self>) {
        if let Some((_, old)) = self.decoded_image.take() {
            cx.drop_image(old, None);
        }
        self.decoded_folder_is_dark = None;
        self.decoded_image_failed_path = None;
    }

    fn rebuild_folder_pile_for_theme(&mut self, cx: &mut Context<Self>) {
        let is_dark = Theme::get(cx).is_dark();
        let (preview_open, folder_snapshot) = {
            let state = self.app_state.read(cx);
            let snapshot = state.preview_state.as_ref().map(|preview| {
                let kind = match &preview.kind {
                    PreviewKind::Folder {
                        summary: Some(summary),
                        ..
                    } if !summary.items.is_empty() => Some(Ok(summary.clone())),
                    PreviewKind::Loading => Some(Err(())),
                    _ => None,
                };
                (preview.path.clone(), kind)
            });
            (state.panels.preview_open, snapshot)
        };
        if !preview_open {
            return;
        }
        let Some((preview_path, Some(target))) = folder_snapshot else {
            return;
        };
        match target {
            Ok(summary) => {
                if self.decoded_folder_is_dark == Some(is_dark) {
                    return;
                }
                self.cancel_pending_load();
                let generation = self.request_generation;
                let preview_gen = Arc::clone(&self.preview_generation);
                let dir_key = preview_path.to_string_lossy().into_owned();
                let palette = if is_dark {
                    FolderPreviewPalette::dark()
                } else {
                    FolderPreviewPalette::light()
                };
                self.load_task = Some(cx.spawn(async move |this, cx| {
                    let pile_image = global_thumbnail_pool()
                        .submit(Some((preview_gen, generation)), move || {
                            let thumbs =
                                load_folder_preview_thumbnails(&summary, FOLDER_PILE_THUMB_PX);
                            let pile = render_folder_pile_preview(
                                &dir_key,
                                &summary,
                                FOLDER_PILE_WIDTH,
                                FOLDER_PILE_HEIGHT,
                                palette,
                                &thumbs,
                            );
                            Some(render_image_from_rgba(pile))
                        })
                        .await
                        .ok()
                        .flatten();

                    let _ = this.update(cx, |view, cx| {
                        if view.request_generation != generation {
                            if let Some(unused) = pile_image {
                                cx.drop_image(unused, None);
                            }
                            return;
                        }
                        if let Some(img) = pile_image {
                            view.clear_image_cache(cx);
                            view.decoded_image = Some((preview_path, img));
                            view.decoded_folder_is_dark = Some(is_dark);
                            cx.notify();
                        }
                    });
                }));
            }
            Err(()) => {
                if !self.metadata.as_ref().is_some_and(|m| m.is_dir) {
                    return;
                }
                if !matches!(self.current_location, Some(Location::Local(_))) {
                    return;
                }
                self.cancel_pending_load();
                let show_hidden = self.last_show_hidden;
                let path_for_bg = preview_path.clone();
                self.spawn_preview_load(
                    preview_path,
                    true,
                    cx,
                    move || generate_preview_for_with_options(&path_for_bg, show_hidden),
                    || None,
                );
            }
        }
    }

    /// `read_modified` runs after the content is shown, and only if the date is still unknown:
    /// an FTP server answers it by listing the whole folder again.
    fn spawn_preview_load(
        &mut self,
        target_path: PathBuf,
        is_local: bool,
        cx: &mut Context<Self>,
        compute: impl FnOnce() -> (PreviewData, MetadataSummary) + Send + 'static,
        read_modified: impl FnOnce() -> Option<SystemTime> + Send + 'static,
    ) {
        let generation = self.request_generation;
        let preview_gen = Arc::clone(&self.preview_generation);
        let archive_cancel = Arc::clone(&self.archive_cancel);
        let listed_before = self.listed.clone();
        let is_dark = Theme::get(cx).is_dark();
        self.load_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PREVIEW_DEBOUNCE).await;
            let still_current = this
                .read_with(cx, |view, _| view.request_generation == generation)
                .unwrap_or(false);
            if !still_current {
                return;
            }

            let (mut preview_data, summary, mut prepared_text) = cx
                .background_executor()
                .spawn(async move {
                    let (preview_data, summary) = compute();
                    let prepared_text = match &preview_data.kind {
                        PreviewKind::Text(text) => prepare_preview_text(text, summary.size),
                        _ => PreparedPreviewText {
                            lines: Vec::new(),
                            truncated: false,
                        },
                    };
                    (preview_data, summary, prepared_text)
                })
                .await;

            if is_local
                && matches!(preview_data.kind, PreviewKind::Binary { .. })
                && is_archive_path(&preview_data.path)
            {
                let (tx, rx) = oneshot::channel();
                let archive_path = preview_data.path.clone();
                let limits = ArchivePreviewLimits {
                    // Room for one more character, which tells that the text goes on.
                    max_file_bytes: MAX_PREVIEW_TEXT_BYTES + 4,
                    ..ArchivePreviewLimits::default()
                };
                let _ = std::thread::Builder::new()
                    .name("kwati-archive-preview".into())
                    .spawn(move || {
                        let _ = tx.send(generate_archive_preview(
                            &archive_path,
                            &limits,
                            &archive_cancel,
                        ));
                    });
                if let Ok((kind, text)) = rx.await {
                    preview_data.kind = kind;
                    prepared_text = text;
                }
            }

            enum DecodeTarget {
                Image(PathBuf),
                PeIcon(PathBuf),
                FolderPile {
                    dir_key: String,
                    summary: FolderPreviewSummary,
                    palette: FolderPreviewPalette,
                },
            }

            let decode_target = match &preview_data.kind {
                PreviewKind::Image(img_path) => Some(DecodeTarget::Image(img_path.clone())),
                PreviewKind::Binary { .. }
                    if is_local && !summary.is_dir && is_pe_icon_path(&preview_data.path) =>
                {
                    Some(DecodeTarget::PeIcon(preview_data.path.clone()))
                }
                PreviewKind::Folder {
                    summary: Some(folder_summary),
                    ..
                } if !folder_summary.items.is_empty() => Some(DecodeTarget::FolderPile {
                    dir_key: preview_data.path.to_string_lossy().into_owned(),
                    summary: folder_summary.clone(),
                    palette: if is_dark {
                        FolderPreviewPalette::dark()
                    } else {
                        FolderPreviewPalette::light()
                    },
                }),
                _ => None,
            };
            let decoded_image = if let Some(target) = decode_target {
                global_thumbnail_pool()
                    .submit(Some((preview_gen, generation)), move || match target {
                        DecodeTarget::Image(decode_path) => {
                            generate_preview_image(&decode_path, MAX_PREVIEW_IMAGE_PX)
                                .ok()
                                .map(render_image_from_rgba)
                        }
                        DecodeTarget::PeIcon(decode_path) => {
                            generate_thumbnail(&decode_path, MAX_PREVIEW_ICON_PX)
                                .ok()
                                .map(render_image_from_rgba)
                        }
                        DecodeTarget::FolderPile {
                            dir_key,
                            summary,
                            palette,
                        } => {
                            let thumbs =
                                load_folder_preview_thumbnails(&summary, FOLDER_PILE_THUMB_PX);
                            let pile = render_folder_pile_preview(
                                &dir_key,
                                &summary,
                                FOLDER_PILE_WIDTH,
                                FOLDER_PILE_HEIGHT,
                                palette,
                                &thumbs,
                            );
                            Some(render_image_from_rgba(pile))
                        }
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
                view.text_lines = Arc::new(prepared_text.lines);
                view.text_lines_path = Some(target_path.clone());
                view.text_truncated = prepared_text.truncated;
                view.clipped_text_cache = None;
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
                    PreviewKind::Folder { .. } => {
                        if let Some(img) = decoded_image {
                            view.decoded_image = Some((preview_data.path.clone(), img));
                            view.decoded_folder_is_dark = Some(is_dark);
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
        self.archive_cancel.store(true, Ordering::Relaxed);
        self.archive_cancel = Arc::new(AtomicBool::new(false));
    }

    /// Synchronizes preview with the currently selected entry in AppState.
    pub fn sync_with_selection(&mut self, app_state: Entity<AppState>, cx: &mut Context<Self>) {
        let (preview_open, selected_location, icons_changed, totals_changed, show_hidden) = {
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
            (
                state.panels.preview_open,
                selected,
                changed,
                totals_changed,
                state.show_hidden,
            )
        };
        let show_hidden_changed = show_hidden != self.last_show_hidden;
        self.last_show_hidden = show_hidden;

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
        let reload_folder_for_hidden = show_hidden_changed
            && matches!(location, Location::Local(_))
            && self.metadata.as_ref().is_some_and(|m| m.is_dir);
        if self.current_location.as_ref() == Some(&location) && !reload_folder_for_hidden {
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
                            kind: PreviewKind::Folder {
                                name,
                                summary: None,
                            },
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
                    move || generate_preview_for_with_options(&path_for_bg, show_hidden),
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
    Folder {
        summary: Option<FolderPreviewSummary>,
        pile_image: Option<Arc<RenderImage>>,
    },
    Archive(Arc<ArchiveListing>),
    Unavailable(String),
    Loading,
}

impl Render for PreviewView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.render_count += 1;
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
                    PreviewKind::Folder { summary, .. } => {
                        let pile_image = self
                            .decoded_image
                            .as_ref()
                            .filter(|(cached_path, _)| cached_path == &path)
                            .map(|(_, image)| Arc::clone(image));
                        Ok(RenderPreviewBody::Folder {
                            summary: summary.clone(),
                            pile_image,
                        })
                    }
                    PreviewKind::Archive(listing) => {
                        Ok(RenderPreviewBody::Archive(Arc::clone(listing)))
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
                let prepared =
                    prepare_preview_text(&text, self.metadata.as_ref().and_then(|m| m.size));
                let lines = Arc::new(prepared.lines);
                self.text_lines = lines.clone();
                self.text_lines_path = Some(path);
                self.text_truncated = prepared.truncated;
                self.clipped_text_cache = None;
                RenderPreviewBody::Text(lines)
            }
        };

        let preview_pane_width = self
            .app_state
            .read(cx)
            .panels
            .resolve(window.viewport_size().width)
            .preview
            .map_or(280.0, |w| w / px(1.));
        let body = match body {
            RenderPreviewBody::Text(_) => {
                let clipped = self.visible_text_lines_for_width(&preview_path, preview_pane_width);
                RenderPreviewBody::Text(clipped)
            }
            other => other,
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

        let can_open_with = !is_remote && self.metadata.is_some();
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
                    let truncation_notice = self.text_truncated.then(|| {
                        let line_word = if line_count == 1 { "linha" } else { "linhas" };
                        // The size of an archive is not the size of the text in it.
                        let total = self
                            .metadata
                            .as_ref()
                            .and_then(|m| m.size)
                            .filter(|_| !is_archive_path(&preview_path));
                        match total {
                            Some(total) => format!(
                                "Prévia parcial ({line_count} {line_word} de {}) · Abra para ver completo",
                                format_size(Some(total))
                            ),
                            None => format!(
                                "Prévia parcial ({line_count} {line_word}) · Abra para ver completo"
                            ),
                        }
                    });
                    content
                        .flex()
                        .flex_col()
                        .gap(space::S4)
                        .child(
                            div().flex_1().min_h_0().w_full().child(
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
                            ),
                        )
                        .when_some(truncation_notice, |card, notice| {
                            card.child(
                                div()
                                    .debug_selector(|| "preview-text-truncated".into())
                                    .flex_none()
                                    .pt(space::S4)
                                    .border_t_1()
                                    .border_color(theme.border)
                                    .text_label()
                                    .text_color(theme.text_muted)
                                    .ellipsize()
                                    .child(notice),
                            )
                        })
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
                            px(64.),
                            header_icon_color,
                            &icon_prefs,
                            &icon_resolver,
                        ),
                    })
                    .when(!is_dir, |content| {
                        content.child("Arquivo binário — pré-visualização indisponível")
                    }),
                RenderPreviewBody::Folder {
                    summary,
                    pile_image,
                } => match summary {
                    Some(folder_summary) if !folder_summary.items.is_empty() => {
                        let is_dark = theme.is_dark();
                        let count_label = format_folder_preview_count(&folder_summary);
                        let visual_card = match pile_image {
                            Some(image) => div()
                                .debug_selector(|| "preview-folder-card".into())
                                .relative()
                                .w(px(FOLDER_PILE_WIDTH as f32))
                                .h(px(FOLDER_PILE_HEIGHT as f32))
                                .max_w_full()
                                .flex_none()
                                .flex()
                                .items_center()
                                .justify_center()
                                .overflow_hidden()
                                .child(
                                    div()
                                        .absolute()
                                        .left(px(10.))
                                        .right(px(10.))
                                        .top(px(16.))
                                        .bottom(px(10.))
                                        .rounded(radius::CONTROL)
                                        .bg(with_alpha(
                                            theme.accent,
                                            if is_dark { 0.20 } else { 0.13 },
                                        ))
                                        .border_1()
                                        .border_color(with_alpha(
                                            theme.accent,
                                            if is_dark { 0.34 } else { 0.25 },
                                        )),
                                )
                                .child(
                                    div()
                                        .absolute()
                                        .left(px(18.))
                                        .top(px(8.))
                                        .w(px(58.))
                                        .h(px(10.))
                                        .rounded_t(radius::PART)
                                        .bg(with_alpha(
                                            theme.accent,
                                            if is_dark { 0.28 } else { 0.20 },
                                        ))
                                        .border_t_1()
                                        .border_l_1()
                                        .border_r_1()
                                        .border_color(with_alpha(
                                            theme.accent,
                                            if is_dark { 0.38 } else { 0.28 },
                                        )),
                                )
                                .child(
                                    img(image)
                                        .relative()
                                        .w(px(FOLDER_PILE_WIDTH as f32))
                                        .h(px(FOLDER_PILE_HEIGHT as f32))
                                        .max_w_full()
                                        .max_h_full()
                                        .object_fit(ObjectFit::Contain),
                                )
                                .child(
                                    div()
                                        .absolute()
                                        .left(px(14.))
                                        .right(px(14.))
                                        .bottom(px(6.))
                                        .px(space::S8)
                                        .py(space::S4)
                                        .rounded(radius::CONTROL)
                                        .bg(with_alpha(
                                            theme.surface,
                                            if is_dark { 0.86 } else { 0.90 },
                                        ))
                                        .border_1()
                                        .border_color(with_alpha(theme.border, 0.85))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .gap(space::S8)
                                        .child(render_duotone_folder_icon(
                                            header_icon,
                                            size::ICON,
                                            0.18,
                                            &theme,
                                        ))
                                        .child(
                                            div()
                                                .ellipsize()
                                                .text_label()
                                                .text_color(theme.text)
                                                .child(count_label),
                                        ),
                                )
                                .into_any_element(),
                            None => div()
                                .debug_selector(|| "preview-folder-card".into())
                                .w_full()
                                .flex_none()
                                .py(space::S8)
                                .flex()
                                .flex_col()
                                .items_center()
                                .justify_center()
                                .gap(space::S8)
                                .child(render_duotone_folder_icon(
                                    header_icon,
                                    px(64.),
                                    0.25,
                                    &theme,
                                ))
                                .child(
                                    div()
                                        .text_label()
                                        .text_color(theme.text_muted)
                                        .child(count_label),
                                )
                                .into_any_element(),
                        };

                        let mini_rows = folder_summary.items.iter().map(|item| {
                            let item_icon = fast_icon_for_entry(
                                &item.path,
                                item.is_dir,
                                false,
                                &self.special_folders,
                            )
                            .0;
                            let item_color =
                                resolve_icon_color(item_icon.key_name(), &icon_prefs, &theme);
                            let meta_label: SharedString = if item.is_dir {
                                "Pasta".into()
                            } else {
                                format_size(item.size).into()
                            };
                            div()
                                .w_full()
                                .h(px(22.))
                                .flex_none()
                                .px(space::S4)
                                .rounded(radius::PART)
                                .flex()
                                .items_center()
                                .gap(space::S8)
                                .child(resolved_icon(
                                    item_icon,
                                    IconMotion::Rest,
                                    size::ICON,
                                    item_color,
                                    &icon_prefs,
                                    &icon_resolver,
                                ))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .ellipsize()
                                        .text_size(DATA_SIZE)
                                        .text_color(theme.text)
                                        .child(item.name.clone()),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .text_data(&fonts)
                                        .text_color(theme.text_muted)
                                        .child(meta_label),
                                )
                        });

                        content
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(space::S8)
                            .child(visual_card)
                            .child(
                                div()
                                    .debug_selector(|| "preview-folder-list".into())
                                    .flex_1()
                                    .min_h_0()
                                    .w_full()
                                    .pt(space::S4)
                                    .border_t_1()
                                    .border_color(with_alpha(theme.border, 0.75))
                                    .flex()
                                    .flex_col()
                                    .gap(space::S2)
                                    .overflow_hidden()
                                    .children(mini_rows),
                            )
                    }
                    Some(folder_summary) => centered(content)
                        .child(render_duotone_folder_icon(
                            header_icon,
                            px(64.),
                            0.0,
                            &theme,
                        ))
                        .child(format_folder_preview_count(&folder_summary)),
                    None => centered(content)
                        .child(render_duotone_folder_icon(
                            header_icon,
                            px(64.),
                            0.0,
                            &theme,
                        ))
                        .child(if is_remote {
                            "Prévia indisponível em pastas remotas"
                        } else {
                            "Não foi possível ler o conteúdo da pasta"
                        }),
                },
                RenderPreviewBody::Archive(listing) if listing.rows.is_empty() => {
                    centered(content).child(if listing.incomplete {
                        "Não foi possível listar o conteúdo do arquivo"
                    } else {
                        "Arquivo compactado vazio"
                    })
                }
                RenderPreviewBody::Archive(listing) => {
                    let (totals, note) = archive_listing_summary(&listing);
                    let row_theme = theme;
                    let row_fonts = fonts.clone();
                    content
                        .flex()
                        .flex_col()
                        .gap(space::S4)
                        .child(
                            div()
                                .debug_selector(|| "preview-archive-list".into())
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .child(
                                    uniform_list(
                                        "preview_archive_rows",
                                        listing.rows.len(),
                                        cx.processor(
                                            move |this: &mut PreviewView,
                                                  range: std::ops::Range<usize>,
                                                  _window,
                                                  _cx| {
                                                listing.rows[range]
                                                    .iter()
                                                    .map(|row| {
                                                        let row_icon = fast_icon_for_entry(
                                                            Path::new(&row.name),
                                                            row.is_dir,
                                                            false,
                                                            &this.special_folders,
                                                        )
                                                        .0;
                                                        let icon_color = resolve_icon_color(
                                                            row_icon.key_name(),
                                                            &icon_prefs,
                                                            &row_theme,
                                                        );
                                                        let indent =
                                                            row.depth.min(MAX_ARCHIVE_INDENT);
                                                        div()
                                                            .w_full()
                                                            .h(size::ROW)
                                                            .pl(space::S12 * indent as f32)
                                                            .flex()
                                                            .items_center()
                                                            .gap(space::S8)
                                                            .child(resolved_icon(
                                                                row_icon,
                                                                IconMotion::Rest,
                                                                size::ICON,
                                                                icon_color,
                                                                &icon_prefs,
                                                                &icon_resolver,
                                                            ))
                                                            .child(
                                                                div()
                                                                    .flex_1()
                                                                    .min_w_0()
                                                                    .ellipsize()
                                                                    .text_size(DATA_SIZE)
                                                                    .text_color(row_theme.text)
                                                                    .child(row.name.clone()),
                                                            )
                                                            .when(!row.is_dir, |line| {
                                                                line.child(
                                                                    div()
                                                                        .flex_none()
                                                                        .text_data(&row_fonts)
                                                                        .text_color(
                                                                            row_theme.text_muted,
                                                                        )
                                                                        .child(format_size(Some(
                                                                            row.size,
                                                                        ))),
                                                                )
                                                            })
                                                            .into_any_element()
                                                    })
                                                    .collect()
                                            },
                                        ),
                                    )
                                    .track_scroll(self.text_scroll_handle.clone())
                                    .size_full(),
                                ),
                        )
                        .child(
                            div()
                                .debug_selector(|| "preview-archive-summary".into())
                                .flex_none()
                                .pt(space::S4)
                                .border_t_1()
                                .border_color(theme.border)
                                .text_label()
                                .text_color(theme.text_muted)
                                .child(div().ellipsize().child(totals))
                                .children(note.map(|note| div().ellipsize().child(note))),
                        )
                }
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
