//! Shallow folder inspection and deterministic tactile "messy pile" preview rendering.
//!
//! Designed so the GUI can layer the transparent pile PNG between a folder backplate and a
//! semi-opaque vellum front pocket without reading file contents or running expensive decoding
//! on the UI thread.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use image::RgbaImage;
use resvg::tiny_skia::{
    self, Color, FillRule, FilterQuality, LineCap, LineJoin, Paint, PathBuilder, Pattern, Pixmap,
    PremultipliedColorU8, Rect, SpreadMode, Stroke, Transform,
};

use crate::icons::type_key_for_extension;
use crate::is_hidden_entry;
use crate::thumbnail::{self, generate_thumbnail, is_desktop_path, is_pe_icon_path};

/// Maximum number of representative items kept in [`FolderPreviewSummary::items`].
pub const MAX_FOLDER_PREVIEW_ITEMS: usize = 6;
/// Maximum number of directory entries scanned during a shallow preview inspection.
pub const MAX_FOLDER_SCAN_ENTRIES: usize = 256;
/// Maximum number of visual item thumbnails loaded by [`load_folder_preview_thumbnails`].
pub const MAX_FOLDER_PREVIEW_THUMBNAILS: usize = 4;

/// Hard size cap for non-PE visual preview thumbnails fetched into a folder pile.
const MAX_PREVIEW_ITEM_BYTES: u64 = 16 * 1024 * 1024;
/// Hard size cap for `.desktop` launcher entries read while loading embedded app icons.
const MAX_DESKTOP_ICON_BYTES: u64 = 256 * 1024;

/// High-level visual category for a folder preview item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FolderPreviewItemKind {
    Image,
    Pdf,
    Document,
    Note,
    Spreadsheet,
    Presentation,
    Archive,
    Executable,
    Code,
    Config,
    Audio,
    Video,
    Subfolder,
    Other,
}

/// Metadata for a single shallow entry chosen to represent a folder's contents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderPreviewItem {
    pub name: String,
    pub path: PathBuf,
    pub kind: FolderPreviewItemKind,
    pub ext: Option<String>,
    pub size: Option<u64>,
    pub is_dir: bool,
}

/// Bounded shallow summary of a directory's immediate entries.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FolderPreviewSummary {
    pub items: Vec<FolderPreviewItem>,
    pub subfolder_count: usize,
    pub file_count: usize,
    pub total_items: usize,
    pub truncated: bool,
}

/// Theme-aware warm earthy RGBA palette aligned with `DESIGN.md` tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FolderPreviewPalette {
    pub is_dark: bool,
    pub paper_fill: [u8; 4],
    pub paper_edge: [u8; 4],
    pub polaroid_fill: [u8; 4],
    pub note_fill: [u8; 4],
    pub note_header: [u8; 4],
    pub note_line: [u8; 4],
    pub note_margin: [u8; 4],
    pub kraft_fill: [u8; 4],
    pub kraft_dark: [u8; 4],
    pub kraft_stamp: [u8; 4],
    pub folder_fill: [u8; 4],
    pub folder_tab: [u8; 4],
    pub ink: [u8; 4],
    pub ink_muted: [u8; 4],
    pub shadow: [u8; 4],
    pub pdf_badge: [u8; 4],
    pub doc_accent: [u8; 4],
    pub spreadsheet_accent: [u8; 4],
    pub presentation_accent: [u8; 4],
    pub image_accent: [u8; 4],
    pub code_accent: [u8; 4],
    pub config_accent: [u8; 4],
    pub media_accent: [u8; 4],
    pub archive_accent: [u8; 4],
    pub app_tile_fill: [u8; 4],
    pub app_tile_border: [u8; 4],
}

impl FolderPreviewPalette {
    /// Warm light-theme palette derived from `DESIGN.md`.
    pub const fn light() -> Self {
        Self {
            is_dark: false,
            paper_fill: [0xFB, 0xF7, 0xF0, 0xFF], // surface #FBF7F0
            paper_edge: [0xD9, 0xCC, 0xB8, 0xFF], // border #D9CCB8
            polaroid_fill: [0xFF, 0xFC, 0xF7, 0xFF], // warm photo paper
            note_fill: [0xF7, 0xE8, 0xB2, 0xFF],  // warm yellow legal pad
            note_header: [0xD4, 0x9B, 0x54, 0xFF], // kraft pad binding
            note_line: [0xB9, 0xC6, 0xCE, 0xCC],  // subtle ruled ink
            note_margin: [0xC9, 0x6A, 0x5B, 0xBB], // muted margin rule
            kraft_fill: [0xD4, 0xAE, 0x82, 0xFF], // kraft envelope
            kraft_dark: [0xB8, 0x8C, 0x5E, 0xFF], // envelope flap shade
            kraft_stamp: [0x8F, 0x53, 0x14, 0xFF], // archive #8F5314
            folder_fill: [0xE3, 0xBE, 0x8D, 0xFF], // warm manila
            folder_tab: [0xC9, 0x95, 0x61, 0xFF], // manila tab
            ink: [0x2B, 0x21, 0x1A, 0xFF],        // text #2B211A
            ink_muted: [0x6B, 0x5B, 0x4D, 0xFF],  // text-muted #6B5B4D
            shadow: [0x2B, 0x21, 0x1A, 0xFF],     // warm ink shadow
            pdf_badge: [0xB3, 0x26, 0x1E, 0xFF],  // danger #B3261E
            doc_accent: [0x1E, 0x5A, 0xA8, 0xFF], // documents #1E5AA8
            spreadsheet_accent: [0x3F, 0x6B, 0x4A, 0xFF], // secondary #3F6B4A
            presentation_accent: [0xA8, 0x48, 0x1F, 0xFF], // accent #A8481F
            image_accent: [0x0F, 0x6E, 0x6E, 0xFF], // images #0F6E6E
            code_accent: [0x43, 0x53, 0x99, 0xFF], // code #435399
            config_accent: [0x6B, 0x5B, 0x4D, 0xFF], // muted earthy slate
            media_accent: [0x76, 0x3D, 0x99, 0xFF], // media #763D99
            archive_accent: [0x8F, 0x53, 0x14, 0xFF], // archives #8F5314
            app_tile_fill: [0xEC, 0xE3, 0xD5, 0xFF], // surface-raised #ECE3D5
            app_tile_border: [0x8C, 0x7B, 0x69, 0xFF], // border-strong #8C7B69
        }
    }

    /// Warm dark-theme palette derived from `DESIGN.md`.
    pub const fn dark() -> Self {
        Self {
            is_dark: true,
            paper_fill: [0x3A, 0x31, 0x2A, 0xFF], // warm lifted paper
            paper_edge: [0x5C, 0x4D, 0x41, 0xFF], // subtle warm edge
            polaroid_fill: [0xE6, 0xDC, 0xCE, 0xFF], // softly muted photo frame
            note_fill: [0x4E, 0x42, 0x28, 0xFF],  // muted ochre pad
            note_header: [0x8C, 0x64, 0x36, 0xFF], // warm binding
            note_line: [0x7D, 0x87, 0x8E, 0x80],  // quiet ruled lines
            note_margin: [0xD9, 0x7A, 0x6A, 0x88], // muted margin rule
            kraft_fill: [0x6E, 0x53, 0x3B, 0xFF], // deep kraft envelope
            kraft_dark: [0x56, 0x3F, 0x2B, 0xFF], // envelope flap shade
            kraft_stamp: [0xE0, 0x9C, 0x52, 0xFF], // archive #E09C52
            folder_fill: [0x7C, 0x5A, 0x3D, 0xFF], // warm dark manila
            folder_tab: [0x61, 0x44, 0x2C, 0xFF], // manila tab
            ink: [0xED, 0xE4, 0xD8, 0xFF],        // text #EDE4D8
            ink_muted: [0xA8, 0x99, 0x8A, 0xFF],  // text-muted #A8998A
            shadow: [0x0E, 0x0A, 0x08, 0xFF],     // deep espresso shadow
            pdf_badge: [0xC9, 0x43, 0x3B, 0xFF],  // readable red badge
            doc_accent: [0x7A, 0xAE, 0xF2, 0xFF], // documents #7AAEF2
            spreadsheet_accent: [0x7F, 0xB0, 0x8A, 0xFF], // secondary #7FB08A
            presentation_accent: [0xE0, 0x82, 0x4F, 0xFF], // accent #E0824F
            image_accent: [0x5E, 0xC7, 0xBD, 0xFF], // images #5EC7BD
            code_accent: [0x92, 0xA4, 0xF0, 0xFF], // code #92A4F0
            config_accent: [0xA8, 0x99, 0x8A, 0xFF], // text-muted #A8998A
            media_accent: [0xC4, 0x8E, 0xE8, 0xFF], // media #C48EE8
            archive_accent: [0xE0, 0x9C, 0x52, 0xFF], // archives #E09C52
            app_tile_fill: [0x2C, 0x24, 0x20, 0xFF], // surface-raised #2C2420
            app_tile_border: [0x8A, 0x7A, 0x6B, 0xFF], // border-strong #8A7A6B
        }
    }
}

/// Inspects only the immediate children of `dir` without recursing or reading file contents.
///
/// Scans at most [`MAX_FOLDER_SCAN_ENTRIES`] raw directory entries, setting
/// [`FolderPreviewSummary::truncated`] if more entries remain. Picks up to
/// [`MAX_FOLDER_PREVIEW_ITEMS`] diverse, visually recognizable items in deterministic order.
pub fn inspect_folder_preview(dir: &Path, show_hidden: bool) -> io::Result<FolderPreviewSummary> {
    let read_dir = fs::read_dir(dir)?;
    let mut candidates = Vec::new();
    let mut subfolder_count = 0usize;
    let mut file_count = 0usize;
    let mut truncated = false;

    for (scanned, raw) in read_dir.enumerate() {
        if scanned >= MAX_FOLDER_SCAN_ENTRIES {
            truncated = true;
            break;
        }

        let Ok(entry) = raw else {
            continue;
        };
        let os_name = entry.file_name();
        let path = entry.path();
        // Never follow symlinks here: a link targeting a stalled network mount would pin a
        // ThumbnailWorkerPool thread inside `stat`.
        let metadata = fs::symlink_metadata(&path).ok();
        let file_type = metadata
            .as_ref()
            .map(fs::Metadata::file_type)
            .or_else(|| entry.file_type().ok());
        let is_symlink = file_type.is_some_and(|ft| ft.is_symlink());
        if !show_hidden && is_hidden_entry(&os_name, metadata.as_ref()) {
            continue;
        }

        let is_dir = !is_symlink && file_type.is_some_and(|ft| ft.is_dir());

        if is_dir {
            subfolder_count += 1;
        } else {
            file_count += 1;
        }

        let name = os_name.to_string_lossy().into_owned();
        let ext = if is_dir {
            None
        } else {
            path.extension()
                .and_then(|e| e.to_str())
                .map(str::to_ascii_lowercase)
                .filter(|s| !s.is_empty())
        };
        let size = if is_dir || is_symlink {
            None
        } else {
            metadata.as_ref().map(fs::Metadata::len)
        };
        let is_exec_bit =
            !is_dir && !is_symlink && ext.is_none() && is_executable_metadata(metadata.as_ref());
        let kind = classify_item_kind(&name, ext.as_deref(), is_dir, is_exec_bit);

        candidates.push(FolderPreviewItem {
            name,
            path,
            kind,
            ext,
            size,
            is_dir,
        });
    }

    let total_items = subfolder_count + file_count;
    let items = select_representative_items(candidates);

    Ok(FolderPreviewSummary {
        items,
        subfolder_count,
        file_count,
        total_items,
        truncated,
    })
}

/// Safely loads bounded thumbnails for up to [`MAX_FOLDER_PREVIEW_THUMBNAILS`] visual items
/// (images, PDFs, and `.exe`/`.dll`/`.scr`/`.mun`/`.desktop` embedded icons) using
/// [`thumbnail::generate_thumbnail`].
pub fn load_folder_preview_thumbnails(
    summary: &FolderPreviewSummary,
    max_px: u32,
) -> HashMap<PathBuf, RgbaImage> {
    let clamped_px = max_px.clamp(1, 256);
    let mut loaded = HashMap::new();

    for item in &summary.items {
        if loaded.len() >= MAX_FOLDER_PREVIEW_THUMBNAILS {
            break;
        }
        if !is_thumbnail_eligible(item) {
            continue;
        }
        if let Ok(img) = generate_thumbnail(&item.path, clamped_px) {
            loaded.insert(item.path.clone(), img);
        }
    }

    loaded
}

/// Renders a transparent RGBA canvas containing a deterministic, tactile "messy pile" of
/// rotated overlapping folder preview objects with soft layered drop shadows.
pub fn render_folder_pile_preview(
    dir_key: &str,
    summary: &FolderPreviewSummary,
    width: u32,
    height: u32,
    palette: FolderPreviewPalette,
    item_thumbnails: &HashMap<PathBuf, RgbaImage>,
) -> RgbaImage {
    if width == 0 || height == 0 {
        return RgbaImage::new(width, height);
    }
    let Some(mut pixmap) = Pixmap::new(width, height) else {
        return RgbaImage::new(width, height);
    };
    if summary.items.is_empty() {
        return RgbaImage::new(width, height);
    }

    let count = summary.items.len().min(MAX_FOLDER_PREVIEW_ITEMS);
    let seed = fnv1a_64(dir_key.as_bytes());
    let unit = (width.min(height) as f32).max(1.0);
    let w_f = width as f32;
    let h_f = height as f32;

    // Order back-to-front so hero thumbnails (images/PDFs/apps with real artwork) peek in front
    // instead of getting buried behind generic cards.
    let mut indices: Vec<usize> = (0..count).collect();
    indices.sort_by_key(|&i| {
        let item = &summary.items[i];
        let has_thumb = item_thumbnails.contains_key(&item.path);
        (draw_layer_rank(item.kind, has_thumb), i)
    });

    let slots = pile_slots(count);

    for (layer_pos, &item_idx) in indices.iter().enumerate() {
        let item = &summary.items[item_idx];
        let slot = slots[layer_pos];
        let item_hash = mix_hash(
            seed ^ (layer_pos as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15),
            item.name.as_bytes(),
        );

        let jitter_x = hash_unit_signed(item_hash, 0) * 0.032 * w_f;
        let jitter_y = hash_unit_signed(item_hash, 8) * 0.030 * h_f;
        let jitter_deg = hash_unit_signed(item_hash, 16) * 6.5;

        let cx = slot.cx * w_f + jitter_x;
        let cy = slot.cy * h_f + jitter_y;
        let angle_deg = (slot.angle_deg + jitter_deg).clamp(-32.0, 32.0);
        let scale = slot.scale;
        let base_dim = unit * scale;

        let thumb = item_thumbnails.get(&item.path);
        let (card_w, card_h) = card_dimensions(item.kind, base_dim, item_hash);

        let transform = Transform::from_rotate(angle_deg).post_translate(cx, cy);
        draw_item_shadow(&mut pixmap, transform, card_w, card_h, unit, &palette);
        draw_item_object(
            &mut pixmap,
            transform,
            item,
            card_w,
            card_h,
            unit,
            &palette,
            thumb,
            item_hash,
        );
    }

    pixmap_to_rgba_image(&pixmap)
}

fn is_thumbnail_eligible(item: &FolderPreviewItem) -> bool {
    if item.is_dir {
        return false;
    }
    if !matches!(
        item.kind,
        FolderPreviewItemKind::Image
            | FolderPreviewItemKind::Pdf
            | FolderPreviewItemKind::Executable
    ) {
        return false;
    }
    let Some(ext) = item.ext.as_deref() else {
        return false;
    };
    if !thumbnail::SUPPORTED_THUMBNAIL_EXTENSIONS
        .iter()
        .any(|allowed| allowed.eq_ignore_ascii_case(ext))
    {
        return false;
    }
    match item.size {
        Some(len) => {
            if is_pe_icon_path(&item.path) {
                true
            } else if is_desktop_path(&item.path) {
                len <= MAX_DESKTOP_ICON_BYTES
            } else {
                len <= MAX_PREVIEW_ITEM_BYTES
            }
        }
        None => false,
    }
}

#[cfg(unix)]
fn is_executable_metadata(meta: Option<&fs::Metadata>) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.is_some_and(|m| m.is_file() && (m.permissions().mode() & 0o111) != 0)
}

#[cfg(not(unix))]
fn is_executable_metadata(_meta: Option<&fs::Metadata>) -> bool {
    false
}

fn classify_item_kind(
    name: &str,
    ext: Option<&str>,
    is_dir: bool,
    is_exec_bit: bool,
) -> FolderPreviewItemKind {
    if is_dir {
        return FolderPreviewItemKind::Subfolder;
    }
    if let Some(ext) = ext {
        if ext.eq_ignore_ascii_case("desktop") || ext.eq_ignore_ascii_case("appimage") {
            return FolderPreviewItemKind::Executable;
        }
        if matches!(
            ext.to_ascii_lowercase().as_str(),
            "tga" | "qoi" | "pnm" | "raw"
        ) {
            return FolderPreviewItemKind::Image;
        }
        if let Some(type_key) = type_key_for_extension(ext) {
            return match type_key {
                "file-image" | "file-vector" => FolderPreviewItemKind::Image,
                "file-pdf" => FolderPreviewItemKind::Pdf,
                "file-document" | "file-ebook" => FolderPreviewItemKind::Document,
                "file-text" | "file-markdown" | "file-log" => FolderPreviewItemKind::Note,
                "file-spreadsheet" => FolderPreviewItemKind::Spreadsheet,
                "file-presentation" => FolderPreviewItemKind::Presentation,
                "file-archive" | "file-disk-image" | "file-package" => {
                    FolderPreviewItemKind::Archive
                }
                "file-binary" => FolderPreviewItemKind::Executable,
                "file-code" | "file-script" | "file-web" | "file-database" => {
                    FolderPreviewItemKind::Code
                }
                "file-data" | "file-config" | "file-key" => FolderPreviewItemKind::Config,
                "file-audio" => FolderPreviewItemKind::Audio,
                "file-video" => FolderPreviewItemKind::Video,
                _ => FolderPreviewItemKind::Other,
            };
        }
    }
    if is_exec_bit {
        return FolderPreviewItemKind::Executable;
    }
    if name.starts_with('.') && name != "." && name != ".." {
        return FolderPreviewItemKind::Config;
    }
    FolderPreviewItemKind::Other
}

fn kind_selection_priority(kind: FolderPreviewItemKind) -> u8 {
    match kind {
        FolderPreviewItemKind::Image => 0,
        FolderPreviewItemKind::Pdf => 1,
        FolderPreviewItemKind::Executable => 2,
        FolderPreviewItemKind::Archive => 3,
        FolderPreviewItemKind::Subfolder => 4,
        FolderPreviewItemKind::Document => 5,
        FolderPreviewItemKind::Presentation => 6,
        FolderPreviewItemKind::Spreadsheet => 7,
        FolderPreviewItemKind::Note => 8,
        FolderPreviewItemKind::Video => 9,
        FolderPreviewItemKind::Audio => 10,
        FolderPreviewItemKind::Code => 11,
        FolderPreviewItemKind::Config => 12,
        FolderPreviewItemKind::Other => 13,
    }
}

fn item_quality_rank(item: &FolderPreviewItem) -> u8 {
    match item.kind {
        FolderPreviewItemKind::Executable => match item.ext.as_deref() {
            Some("desktop" | "exe" | "appimage") => 0,
            Some("dll" | "scr" | "mun") => 1,
            None => 2,
            _ => 3,
        },
        FolderPreviewItemKind::Image => match item.ext.as_deref() {
            Some(ext)
                if thumbnail::SUPPORTED_THUMBNAIL_EXTENSIONS
                    .iter()
                    .any(|allowed| allowed.eq_ignore_ascii_case(ext)) =>
            {
                0
            }
            _ => 1,
        },
        _ => 0,
    }
}

fn select_representative_items(mut candidates: Vec<FolderPreviewItem>) -> Vec<FolderPreviewItem> {
    candidates.sort_by(|a, b| {
        kind_selection_priority(a.kind)
            .cmp(&kind_selection_priority(b.kind))
            .then_with(|| item_quality_rank(a).cmp(&item_quality_rank(b)))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.path.cmp(&b.path))
    });

    let mut selected = Vec::with_capacity(MAX_FOLDER_PREVIEW_ITEMS);
    let mut seen_kinds = HashSet::new();
    let mut deferred = Vec::new();

    for item in candidates {
        if selected.len() >= MAX_FOLDER_PREVIEW_ITEMS {
            break;
        }
        if seen_kinds.insert(item.kind) {
            selected.push(item);
        } else {
            deferred.push(item);
        }
    }

    for item in deferred {
        if selected.len() >= MAX_FOLDER_PREVIEW_ITEMS {
            break;
        }
        selected.push(item);
    }

    selected
}

fn draw_layer_rank(kind: FolderPreviewItemKind, has_thumb: bool) -> u8 {
    match (kind, has_thumb) {
        (FolderPreviewItemKind::Subfolder, _) => 0,
        (FolderPreviewItemKind::Archive, _) => 1,
        (FolderPreviewItemKind::Presentation, _) => 2,
        (FolderPreviewItemKind::Spreadsheet, _) => 3,
        (FolderPreviewItemKind::Document, _) => 4,
        (FolderPreviewItemKind::Config, _) => 5,
        (FolderPreviewItemKind::Code, _) => 6,
        (FolderPreviewItemKind::Other, _) => 7,
        (FolderPreviewItemKind::Note, _) => 8,
        (FolderPreviewItemKind::Audio | FolderPreviewItemKind::Video, _) => 9,
        (FolderPreviewItemKind::Executable, false) => 10,
        (FolderPreviewItemKind::Pdf, false) => 11,
        (FolderPreviewItemKind::Image, false) => 12,
        (FolderPreviewItemKind::Executable, true) => 13,
        (FolderPreviewItemKind::Pdf, true) => 14,
        (FolderPreviewItemKind::Image, true) => 15,
    }
}

#[derive(Clone, Copy)]
struct PileSlot {
    cx: f32,
    cy: f32,
    angle_deg: f32,
    scale: f32,
}

fn pile_slots(count: usize) -> Vec<PileSlot> {
    match count {
        0 => Vec::new(),
        1 => vec![PileSlot {
            cx: 0.50,
            cy: 0.50,
            angle_deg: -6.0,
            scale: 0.54,
        }],
        2 => vec![
            PileSlot {
                cx: 0.38,
                cy: 0.50,
                angle_deg: -16.0,
                scale: 0.48,
            },
            PileSlot {
                cx: 0.61,
                cy: 0.47,
                angle_deg: 13.0,
                scale: 0.50,
            },
        ],
        3 => vec![
            PileSlot {
                cx: 0.31,
                cy: 0.52,
                angle_deg: -22.0,
                scale: 0.44,
            },
            PileSlot {
                cx: 0.68,
                cy: 0.50,
                angle_deg: 19.0,
                scale: 0.45,
            },
            PileSlot {
                cx: 0.50,
                cy: 0.44,
                angle_deg: -3.0,
                scale: 0.48,
            },
        ],
        4 => vec![
            PileSlot {
                cx: 0.28,
                cy: 0.53,
                angle_deg: -25.0,
                scale: 0.41,
            },
            PileSlot {
                cx: 0.72,
                cy: 0.51,
                angle_deg: 23.0,
                scale: 0.41,
            },
            PileSlot {
                cx: 0.43,
                cy: 0.41,
                angle_deg: -8.0,
                scale: 0.44,
            },
            PileSlot {
                cx: 0.59,
                cy: 0.47,
                angle_deg: 9.0,
                scale: 0.45,
            },
        ],
        5 => vec![
            PileSlot {
                cx: 0.25,
                cy: 0.55,
                angle_deg: -27.0,
                scale: 0.39,
            },
            PileSlot {
                cx: 0.75,
                cy: 0.54,
                angle_deg: 25.0,
                scale: 0.39,
            },
            PileSlot {
                cx: 0.37,
                cy: 0.40,
                angle_deg: -13.0,
                scale: 0.41,
            },
            PileSlot {
                cx: 0.64,
                cy: 0.42,
                angle_deg: 14.0,
                scale: 0.41,
            },
            PileSlot {
                cx: 0.50,
                cy: 0.49,
                angle_deg: -2.0,
                scale: 0.44,
            },
        ],
        _ => vec![
            PileSlot {
                cx: 0.23,
                cy: 0.56,
                angle_deg: -28.0,
                scale: 0.37,
            },
            PileSlot {
                cx: 0.77,
                cy: 0.55,
                angle_deg: 27.0,
                scale: 0.37,
            },
            PileSlot {
                cx: 0.35,
                cy: 0.39,
                angle_deg: -16.0,
                scale: 0.39,
            },
            PileSlot {
                cx: 0.66,
                cy: 0.39,
                angle_deg: 15.0,
                scale: 0.39,
            },
            PileSlot {
                cx: 0.44,
                cy: 0.50,
                angle_deg: -6.0,
                scale: 0.41,
            },
            PileSlot {
                cx: 0.58,
                cy: 0.48,
                angle_deg: 7.0,
                scale: 0.42,
            },
        ],
    }
}

fn card_dimensions(kind: FolderPreviewItemKind, base: f32, item_hash: u64) -> (f32, f32) {
    let var = 1.0 + hash_unit_signed(item_hash, 24) * 0.06;
    let (w, h) = match kind {
        FolderPreviewItemKind::Image => (0.82 * base, 0.96 * base),
        FolderPreviewItemKind::Pdf | FolderPreviewItemKind::Document => (0.72 * base, 1.00 * base),
        FolderPreviewItemKind::Spreadsheet => (0.78 * base, 0.96 * base),
        FolderPreviewItemKind::Presentation => (1.02 * base, 0.72 * base),
        FolderPreviewItemKind::Note => {
            if (item_hash >> 32) & 1 == 0 {
                (0.72 * base, 0.96 * base) // ruled yellow legal pad
            } else {
                (0.54 * base, 0.98 * base) // narrow receipt/memo slip
            }
        }
        FolderPreviewItemKind::Archive => (0.98 * base, 0.72 * base),
        FolderPreviewItemKind::Executable => (0.68 * base, 0.68 * base),
        FolderPreviewItemKind::Subfolder => (0.96 * base, 0.72 * base),
        FolderPreviewItemKind::Code | FolderPreviewItemKind::Config => (0.74 * base, 0.92 * base),
        FolderPreviewItemKind::Video => (0.88 * base, 0.70 * base),
        FolderPreviewItemKind::Audio => (0.76 * base, 0.80 * base),
        FolderPreviewItemKind::Other => (0.72 * base, 0.92 * base),
    };
    (w * var, h * var)
}

fn draw_item_shadow(
    pixmap: &mut Pixmap,
    transform: Transform,
    w: f32,
    h: f32,
    unit: f32,
    palette: &FolderPreviewPalette,
) {
    let r = (unit * 0.025).max(1.5);
    let base_alpha = if palette.is_dark { 0.42 } else { 0.24 };
    let passes = [
        (0.012 * unit, 0.028 * unit, 0.026 * unit, 0.22),
        (0.008 * unit, 0.020 * unit, 0.016 * unit, 0.30),
        (0.005 * unit, 0.013 * unit, 0.008 * unit, 0.38),
        (0.002 * unit, 0.006 * unit, 0.002 * unit, 0.46),
    ];

    for (ox, oy, spread, factor) in passes {
        let sw = w + spread * 2.0;
        let sh = h + spread * 2.0;
        let path = rounded_rect_path(-sw * 0.5 + ox, -sh * 0.5 + oy, sw, sh, r + spread * 0.5);
        if let Some(path) = path {
            let paint = solid_paint(with_alpha(palette.shadow, base_alpha * factor));
            pixmap.fill_path(&path, &paint, FillRule::Winding, transform, None);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_item_object(
    pixmap: &mut Pixmap,
    transform: Transform,
    item: &FolderPreviewItem,
    w: f32,
    h: f32,
    unit: f32,
    palette: &FolderPreviewPalette,
    thumb: Option<&RgbaImage>,
    item_hash: u64,
) {
    match item.kind {
        FolderPreviewItemKind::Image => {
            draw_polaroid(pixmap, transform, w, h, unit, palette, thumb)
        }
        FolderPreviewItemKind::Pdf => draw_pdf_sheet(pixmap, transform, w, h, unit, palette, thumb),
        FolderPreviewItemKind::Document => {
            let label = match item.ext.as_deref() {
                Some("epub" | "mobi" | "azw3" | "djvu") => "EBK",
                _ => "DOC",
            };
            draw_document_sheet(
                pixmap,
                transform,
                w,
                h,
                unit,
                palette,
                palette.doc_accent,
                label,
            );
        }
        FolderPreviewItemKind::Spreadsheet => {
            let label = match item.ext.as_deref() {
                Some("csv" | "tsv") => "CSV",
                _ => "XLS",
            };
            draw_spreadsheet_sheet(pixmap, transform, w, h, unit, palette, label);
        }
        FolderPreviewItemKind::Presentation => {
            draw_presentation_slide(pixmap, transform, w, h, unit, palette);
        }
        FolderPreviewItemKind::Note => {
            let is_legal_pad = (item_hash >> 32) & 1 == 0;
            let label = match item.ext.as_deref() {
                Some("md" | "markdown" | "mdx") => "MD",
                Some("log") => "LOG",
                _ => "TXT",
            };
            if is_legal_pad {
                draw_legal_pad(pixmap, transform, w, h, unit, palette);
            } else {
                draw_receipt_slip(pixmap, transform, w, h, unit, palette, label);
            }
        }
        FolderPreviewItemKind::Archive => {
            let label = archive_stamp_label(item.ext.as_deref());
            draw_kraft_envelope(pixmap, transform, w, h, unit, palette, label);
        }
        FolderPreviewItemKind::Executable => {
            draw_app_tile(pixmap, transform, w, h, unit, palette, thumb);
        }
        FolderPreviewItemKind::Subfolder => {
            draw_mini_folder(pixmap, transform, w, h, unit, palette);
        }
        FolderPreviewItemKind::Code => {
            draw_symbol_card(
                pixmap,
                transform,
                w,
                h,
                unit,
                palette,
                palette.code_accent,
                true,
            );
        }
        FolderPreviewItemKind::Config => {
            draw_symbol_card(
                pixmap,
                transform,
                w,
                h,
                unit,
                palette,
                palette.config_accent,
                false,
            );
        }
        FolderPreviewItemKind::Video => {
            draw_video_card(pixmap, transform, w, h, unit, palette);
        }
        FolderPreviewItemKind::Audio => {
            draw_audio_card(pixmap, transform, w, h, unit, palette);
        }
        FolderPreviewItemKind::Other => {
            draw_generic_sheet(pixmap, transform, w, h, unit, palette);
        }
    }
}

fn draw_polaroid(
    pixmap: &mut Pixmap,
    transform: Transform,
    w: f32,
    h: f32,
    unit: f32,
    palette: &FolderPreviewPalette,
    thumb: Option<&RgbaImage>,
) {
    let x = -w * 0.5;
    let y = -h * 0.5;
    let r = (unit * 0.016).max(1.0);
    let edge = (unit * 0.008).max(0.75);

    if let Some(frame) = rounded_rect_path(x, y, w, h, r) {
        pixmap.fill_path(
            &frame,
            &solid_paint(palette.polaroid_fill),
            FillRule::Winding,
            transform,
            None,
        );
        pixmap.stroke_path(
            &frame,
            &solid_paint(palette.paper_edge),
            &basic_stroke(edge),
            transform,
            None,
        );
    }

    let pad = w * 0.09;
    let chin = h * 0.21;
    let ix = x + pad;
    let iy = y + pad;
    let iw = (w - pad * 2.0).max(2.0);
    let ih = (h - pad - chin).max(2.0);

    if let Some(img_path) = rounded_rect_path(ix, iy, iw, ih, (r * 0.4).max(0.5)) {
        if let Some(img) = thumb {
            draw_image_in_path(pixmap, transform, &img_path, img, ix, iy, iw, ih, true);
        } else {
            draw_placeholder_photo(pixmap, transform, &img_path, (ix, iy, iw, ih), palette);
        }
        pixmap.stroke_path(
            &img_path,
            &solid_paint(with_alpha(palette.ink, 0.14)),
            &basic_stroke((unit * 0.005).max(0.5)),
            transform,
            None,
        );
    }
}

fn draw_placeholder_photo(
    pixmap: &mut Pixmap,
    transform: Transform,
    clip_path: &tiny_skia::Path,
    rect: (f32, f32, f32, f32),
    palette: &FolderPreviewPalette,
) {
    let (x, y, w, h) = rect;
    let sky = mix_color(palette.image_accent, palette.paper_fill, 0.55);
    pixmap.fill_path(
        clip_path,
        &solid_paint(sky),
        FillRule::Winding,
        transform,
        None,
    );

    // Sun disc
    if let Some(sun) = circle_path(x + w * 0.72, y + h * 0.28, w.min(h) * 0.13) {
        pixmap.fill_path(
            &sun,
            &solid_paint(with_alpha([0xF7, 0xE2, 0xAE, 0xFF], 0.92)),
            FillRule::Winding,
            transform,
            None,
        );
    }

    // Layered mountains
    let mut pb = PathBuilder::new();
    pb.move_to(x, y + h);
    pb.line_to(x, y + h * 0.72);
    pb.line_to(x + w * 0.34, y + h * 0.42);
    pb.line_to(x + w * 0.62, y + h * 0.70);
    pb.line_to(x + w * 0.80, y + h * 0.54);
    pb.line_to(x + w, y + h * 0.74);
    pb.line_to(x + w, y + h);
    pb.close();
    if let Some(hills) = pb.finish() {
        pixmap.fill_path(
            &hills,
            &solid_paint(with_alpha(palette.image_accent, 0.85)),
            FillRule::Winding,
            transform,
            None,
        );
    }
}

fn draw_pdf_sheet(
    pixmap: &mut Pixmap,
    transform: Transform,
    w: f32,
    h: f32,
    unit: f32,
    palette: &FolderPreviewPalette,
    thumb: Option<&RgbaImage>,
) {
    let x = -w * 0.5;
    let y = -h * 0.5;
    let r = (unit * 0.014).max(1.0);
    let edge = (unit * 0.008).max(0.75);

    if let Some(sheet) = rounded_rect_path(x, y, w, h, r) {
        // Real PDFs render on white; fallback matches theme paper.
        let bg = if thumb.is_some() {
            [0xFF, 0xFD, 0xF9, 0xFF]
        } else {
            palette.paper_fill
        };
        pixmap.fill_path(&sheet, &solid_paint(bg), FillRule::Winding, transform, None);

        if let Some(img) = thumb {
            let pad = w * 0.05;
            if let Some(inner) = rounded_rect_path(
                x + pad,
                y + pad,
                w - pad * 2.0,
                h - pad * 2.0,
                (r * 0.5).max(0.5),
            ) {
                draw_image_in_path(
                    pixmap,
                    transform,
                    &inner,
                    img,
                    x + pad,
                    y + pad,
                    w - pad * 2.0,
                    h - pad * 2.0,
                    true,
                );
            }
        } else {
            // Clean A4 mock layout with header block + subtle ruled lines.
            if let Some(hdr) =
                rounded_rect_path(x + w * 0.12, y + h * 0.13, w * 0.52, h * 0.075, r * 0.5)
            {
                pixmap.fill_path(
                    &hdr,
                    &solid_paint(with_alpha(palette.pdf_badge, 0.24)),
                    FillRule::Winding,
                    transform,
                    None,
                );
            }
            draw_text_lines(
                pixmap,
                transform,
                x + w * 0.12,
                y + h * 0.27,
                w * 0.76,
                h * 0.44,
                5,
                unit,
                with_alpha(palette.ink_muted, 0.40),
            );
        }

        pixmap.stroke_path(
            &sheet,
            &solid_paint(palette.paper_edge),
            &basic_stroke(edge),
            transform,
            None,
        );
    }

    // Crisp red PDF pill badge in bottom-right corner.
    let badge_w = (w * 0.50).max(16.0);
    let badge_h = (h * 0.20).max(8.0);
    draw_badge_pill(
        pixmap,
        transform,
        x + w - badge_w - w * 0.08,
        y + h - badge_h - h * 0.07,
        badge_w,
        badge_h,
        palette.pdf_badge,
        [0xFF, 0xF8, 0xF0, 0xFF],
        "PDF",
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_document_sheet(
    pixmap: &mut Pixmap,
    transform: Transform,
    w: f32,
    h: f32,
    unit: f32,
    palette: &FolderPreviewPalette,
    accent: [u8; 4],
    badge: &str,
) {
    let x = -w * 0.5;
    let y = -h * 0.5;
    let r = (unit * 0.014).max(1.0);
    let edge = (unit * 0.008).max(0.75);

    if let Some(sheet) = rounded_rect_path(x, y, w, h, r) {
        pixmap.fill_path(
            &sheet,
            &solid_paint(palette.paper_fill),
            FillRule::Winding,
            transform,
            None,
        );
        if let Some(bar) =
            rounded_rect_path(x + w * 0.12, y + h * 0.12, w * 0.58, h * 0.07, r * 0.4)
        {
            pixmap.fill_path(
                &bar,
                &solid_paint(with_alpha(accent, 0.72)),
                FillRule::Winding,
                transform,
                None,
            );
        }
        draw_text_lines(
            pixmap,
            transform,
            x + w * 0.12,
            y + h * 0.26,
            w * 0.76,
            h * 0.42,
            5,
            unit,
            with_alpha(palette.ink_muted, 0.42),
        );
        pixmap.stroke_path(
            &sheet,
            &solid_paint(palette.paper_edge),
            &basic_stroke(edge),
            transform,
            None,
        );
    }

    let badge_w = (w * 0.50).max(16.0);
    let badge_h = (h * 0.20).max(8.0);
    draw_badge_pill(
        pixmap,
        transform,
        x + w - badge_w - w * 0.08,
        y + h - badge_h - h * 0.07,
        badge_w,
        badge_h,
        accent,
        [0xFF, 0xF8, 0xF0, 0xFF],
        badge,
    );
}

fn draw_spreadsheet_sheet(
    pixmap: &mut Pixmap,
    transform: Transform,
    w: f32,
    h: f32,
    unit: f32,
    palette: &FolderPreviewPalette,
    badge: &str,
) {
    let x = -w * 0.5;
    let y = -h * 0.5;
    let r = (unit * 0.014).max(1.0);
    let edge = (unit * 0.008).max(0.75);
    let accent = palette.spreadsheet_accent;

    if let Some(sheet) = rounded_rect_path(x, y, w, h, r) {
        pixmap.fill_path(
            &sheet,
            &solid_paint(palette.paper_fill),
            FillRule::Winding,
            transform,
            None,
        );

        // Mini spreadsheet table block
        let gx = x + w * 0.11;
        let gy = y + h * 0.13;
        let gw = w * 0.78;
        let gh = h * 0.52;
        if let Some(hdr) = rounded_rect_path(gx, gy, gw, gh * 0.24, r * 0.35) {
            pixmap.fill_path(
                &hdr,
                &solid_paint(with_alpha(accent, 0.65)),
                FillRule::Winding,
                transform,
                None,
            );
        }
        let line_paint = solid_paint(with_alpha(palette.ink_muted, 0.36));
        let stroke = basic_stroke((unit * 0.005).max(0.6));
        for row in 1..=3 {
            let ly = gy + gh * (row as f32 / 4.0);
            stroke_line(pixmap, transform, gx, ly, gx + gw, ly, &line_paint, &stroke);
        }
        for col in 1..=2 {
            let lx = gx + gw * (col as f32 / 3.0);
            stroke_line(pixmap, transform, lx, gy, lx, gy + gh, &line_paint, &stroke);
        }
        if let Some(outline) = rounded_rect_path(gx, gy, gw, gh, r * 0.35) {
            pixmap.stroke_path(&outline, &line_paint, &stroke, transform, None);
        }

        pixmap.stroke_path(
            &sheet,
            &solid_paint(palette.paper_edge),
            &basic_stroke(edge),
            transform,
            None,
        );
    }

    let badge_w = (w * 0.48).max(16.0);
    let badge_h = (h * 0.20).max(8.0);
    draw_badge_pill(
        pixmap,
        transform,
        x + w - badge_w - w * 0.08,
        y + h - badge_h - h * 0.07,
        badge_w,
        badge_h,
        accent,
        [0xFF, 0xF8, 0xF0, 0xFF],
        badge,
    );
}

fn draw_presentation_slide(
    pixmap: &mut Pixmap,
    transform: Transform,
    w: f32,
    h: f32,
    unit: f32,
    palette: &FolderPreviewPalette,
) {
    let x = -w * 0.5;
    let y = -h * 0.5;
    let r = (unit * 0.016).max(1.0);
    let edge = (unit * 0.008).max(0.75);
    let accent = palette.presentation_accent;

    if let Some(slide) = rounded_rect_path(x, y, w, h, r) {
        pixmap.fill_path(
            &slide,
            &solid_paint(palette.paper_fill),
            FillRule::Winding,
            transform,
            None,
        );
        // Title bar
        if let Some(hdr) =
            rounded_rect_path(x + w * 0.10, y + h * 0.14, w * 0.48, h * 0.11, r * 0.4)
        {
            pixmap.fill_path(
                &hdr,
                &solid_paint(with_alpha(accent, 0.80)),
                FillRule::Winding,
                transform,
                None,
            );
        }
        // Left bullets
        draw_text_lines(
            pixmap,
            transform,
            x + w * 0.10,
            y + h * 0.36,
            w * 0.38,
            h * 0.34,
            3,
            unit,
            with_alpha(palette.ink_muted, 0.42),
        );
        // Right mini bar chart
        let bar_heights = [0.22, 0.36, 0.29];
        for (i, bh) in bar_heights.iter().enumerate() {
            let bx = x + w * (0.58 + i as f32 * 0.11);
            let bw = w * 0.08;
            let bar_h = h * *bh;
            let by = y + h * 0.72 - bar_h;
            if let Some(bar) = rounded_rect_path(bx, by, bw, bar_h, r * 0.25) {
                let c = if i == 1 {
                    accent
                } else {
                    with_alpha(accent, 0.45)
                };
                pixmap.fill_path(&bar, &solid_paint(c), FillRule::Winding, transform, None);
            }
        }
        pixmap.stroke_path(
            &slide,
            &solid_paint(palette.paper_edge),
            &basic_stroke(edge),
            transform,
            None,
        );
    }

    let badge_w = (w * 0.38).max(16.0);
    let badge_h = (h * 0.24).max(8.0);
    draw_badge_pill(
        pixmap,
        transform,
        x + w - badge_w - w * 0.07,
        y + h - badge_h - h * 0.09,
        badge_w,
        badge_h,
        accent,
        [0xFF, 0xF8, 0xF0, 0xFF],
        "PPT",
    );
}

fn draw_legal_pad(
    pixmap: &mut Pixmap,
    transform: Transform,
    w: f32,
    h: f32,
    unit: f32,
    palette: &FolderPreviewPalette,
) {
    let x = -w * 0.5;
    let y = -h * 0.5;
    let r = (unit * 0.014).max(1.0);
    let edge = (unit * 0.008).max(0.75);

    if let Some(pad) = rounded_rect_path(x, y, w, h, r) {
        pixmap.fill_path(
            &pad,
            &solid_paint(palette.note_fill),
            FillRule::Winding,
            transform,
            None,
        );

        // Bound top header strip
        let hh = h * 0.14;
        if let Some(hdr) = top_rounded_rect_path(x, y, w, hh, r) {
            pixmap.fill_path(
                &hdr,
                &solid_paint(palette.note_header),
                FillRule::Winding,
                transform,
                None,
            );
        }

        // Ruled horizontal lines
        let line_paint = solid_paint(palette.note_line);
        let line_stroke = basic_stroke((unit * 0.005).max(0.55));
        let lines = 6;
        let top = y + hh + h * 0.10;
        let step = (h * 0.66) / lines as f32;
        for i in 0..lines {
            let ly = top + i as f32 * step;
            stroke_line(
                pixmap,
                transform,
                x + w * 0.06,
                ly,
                x + w * 0.94,
                ly,
                &line_paint,
                &line_stroke,
            );
        }

        // Vertical margin rule
        let mx = x + w * 0.21;
        stroke_line(
            pixmap,
            transform,
            mx,
            y + hh,
            mx,
            y + h - h * 0.04,
            &solid_paint(palette.note_margin),
            &basic_stroke((unit * 0.006).max(0.6)),
        );

        pixmap.stroke_path(
            &pad,
            &solid_paint(with_alpha(palette.note_header, 0.55)),
            &basic_stroke(edge),
            transform,
            None,
        );
    }
}

fn draw_receipt_slip(
    pixmap: &mut Pixmap,
    transform: Transform,
    w: f32,
    h: f32,
    unit: f32,
    palette: &FolderPreviewPalette,
    label: &str,
) {
    let x = -w * 0.5;
    let y = -h * 0.5;
    let edge = (unit * 0.008).max(0.75);
    let teeth = 5;
    let tooth_h = (h * 0.035).max(1.5);
    let tooth_w = w / teeth as f32;

    let mut pb = PathBuilder::new();
    pb.move_to(x, y + tooth_h);
    for i in 0..teeth {
        pb.line_to(x + (i as f32 + 0.5) * tooth_w, y);
        pb.line_to(x + (i as f32 + 1.0) * tooth_w, y + tooth_h);
    }
    pb.line_to(x + w, y + h - tooth_h);
    for i in (0..teeth).rev() {
        pb.line_to(x + (i as f32 + 0.5) * tooth_w, y + h);
        pb.line_to(x + i as f32 * tooth_w, y + h - tooth_h);
    }
    pb.close();

    if let Some(slip) = pb.finish() {
        pixmap.fill_path(
            &slip,
            &solid_paint(palette.paper_fill),
            FillRule::Winding,
            transform,
            None,
        );

        // Receipt header rule + paired lines
        let line_paint = solid_paint(with_alpha(palette.ink_muted, 0.45));
        let stroke = basic_stroke((unit * 0.007).max(0.75));
        for i in 0..5 {
            let ly = y + h * (0.28 + i as f32 * 0.105);
            stroke_line(
                pixmap,
                transform,
                x + w * 0.14,
                ly,
                x + w * 0.56,
                ly,
                &line_paint,
                &stroke,
            );
            stroke_line(
                pixmap,
                transform,
                x + w * 0.70,
                ly,
                x + w * 0.86,
                ly,
                &line_paint,
                &stroke,
            );
        }

        pixmap.stroke_path(
            &slip,
            &solid_paint(palette.paper_edge),
            &basic_stroke(edge),
            transform,
            None,
        );
    }

    let badge_w = (w * 0.68).max(16.0);
    let badge_h = (h * 0.16).max(8.0);
    draw_badge_pill(
        pixmap,
        transform,
        x + (w - badge_w) * 0.5,
        y + h * 0.09,
        badge_w,
        badge_h,
        palette.ink_muted,
        palette.paper_fill,
        label,
    );
}

fn draw_kraft_envelope(
    pixmap: &mut Pixmap,
    transform: Transform,
    w: f32,
    h: f32,
    unit: f32,
    palette: &FolderPreviewPalette,
    stamp: &str,
) {
    let x = -w * 0.5;
    let y = -h * 0.5;
    let r = (unit * 0.018).max(1.2);
    let edge = (unit * 0.009).max(0.8);

    if let Some(env) = rounded_rect_path(x, y, w, h, r) {
        pixmap.fill_path(
            &env,
            &solid_paint(palette.kraft_fill),
            FillRule::Winding,
            transform,
            None,
        );

        // Triangular envelope flap
        let mut pb = PathBuilder::new();
        pb.move_to(x + r * 0.4, y + r * 0.2);
        pb.line_to(x + w - r * 0.4, y + r * 0.2);
        pb.line_to(x + w * 0.5, y + h * 0.48);
        pb.close();
        if let Some(flap) = pb.finish() {
            pixmap.fill_path(
                &flap,
                &solid_paint(palette.kraft_dark),
                FillRule::Winding,
                transform,
                None,
            );
            pixmap.stroke_path(
                &flap,
                &solid_paint(with_alpha(palette.ink, 0.18)),
                &basic_stroke(edge * 0.7),
                transform,
                None,
            );
        }

        // Brass clasp disc
        if let Some(clasp) = circle_path(x + w * 0.5, y + h * 0.47, (w.min(h) * 0.08).max(2.0)) {
            pixmap.fill_path(
                &clasp,
                &solid_paint(palette.kraft_stamp),
                FillRule::Winding,
                transform,
                None,
            );
            pixmap.stroke_path(
                &clasp,
                &solid_paint(with_alpha(palette.paper_fill, 0.45)),
                &basic_stroke((unit * 0.006).max(0.6)),
                transform,
                None,
            );
        }

        pixmap.stroke_path(
            &env,
            &solid_paint(with_alpha(palette.kraft_dark, 0.90)),
            &basic_stroke(edge),
            transform,
            None,
        );
    }

    // Stamped badge (ZIP / TAR / 7Z / etc.)
    let badge_w = (w * 0.44).max(16.0);
    let badge_h = (h * 0.26).max(9.0);
    draw_badge_pill(
        pixmap,
        transform,
        x + w - badge_w - w * 0.08,
        y + h - badge_h - h * 0.10,
        badge_w,
        badge_h,
        palette.kraft_stamp,
        [0xFF, 0xF8, 0xF0, 0xFF],
        stamp,
    );
}

fn draw_app_tile(
    pixmap: &mut Pixmap,
    transform: Transform,
    w: f32,
    h: f32,
    unit: f32,
    palette: &FolderPreviewPalette,
    thumb: Option<&RgbaImage>,
) {
    let x = -w * 0.5;
    let y = -h * 0.5;
    let r = (w.min(h) * 0.22).max(2.0);
    let edge = (unit * 0.009).max(0.8);

    if let Some(tile) = rounded_rect_path(x, y, w, h, r) {
        pixmap.fill_path(
            &tile,
            &solid_paint(palette.app_tile_fill),
            FillRule::Winding,
            transform,
            None,
        );

        let pad = w * 0.14;
        if let Some(img) = thumb {
            if let Some(inner) =
                rounded_rect_path(x + pad, y + pad, w - pad * 2.0, h - pad * 2.0, r * 0.6)
            {
                draw_image_in_path(
                    pixmap,
                    transform,
                    &inner,
                    img,
                    x + pad,
                    y + pad,
                    w - pad * 2.0,
                    h - pad * 2.0,
                    false,
                );
            }
        } else {
            // Crisp geometric 2x2 app window glyph
            let cell = (w - pad * 2.6) * 0.5;
            let gap = w * 0.07;
            let start_x = x + (w - (cell * 2.0 + gap)) * 0.5;
            let start_y = y + (h - (cell * 2.0 + gap)) * 0.5;
            let cr = (cell * 0.25).max(1.0);
            let colors = [
                palette.presentation_accent,
                with_alpha(palette.doc_accent, 0.85),
                with_alpha(palette.spreadsheet_accent, 0.85),
                with_alpha(palette.ink_muted, 0.70),
            ];
            for (idx, color) in colors.into_iter().enumerate() {
                let col = (idx % 2) as f32;
                let row = (idx / 2) as f32;
                if let Some(rect) = rounded_rect_path(
                    start_x + col * (cell + gap),
                    start_y + row * (cell + gap),
                    cell,
                    cell,
                    cr,
                ) {
                    pixmap.fill_path(
                        &rect,
                        &solid_paint(color),
                        FillRule::Winding,
                        transform,
                        None,
                    );
                }
            }
        }

        pixmap.stroke_path(
            &tile,
            &solid_paint(with_alpha(palette.app_tile_border, 0.65)),
            &basic_stroke(edge),
            transform,
            None,
        );
    }
}

fn draw_mini_folder(
    pixmap: &mut Pixmap,
    transform: Transform,
    w: f32,
    h: f32,
    unit: f32,
    palette: &FolderPreviewPalette,
) {
    let x = -w * 0.5;
    let y = -h * 0.5;
    let r = (unit * 0.018).max(1.2);
    let edge = (unit * 0.008).max(0.75);
    let tab_h = h * 0.17;
    let tab_w = w * 0.42;

    // Back plate + raised left tab
    if let Some(tab) = rounded_rect_path(x, y, tab_w, tab_h + r * 2.0, r) {
        pixmap.fill_path(
            &tab,
            &solid_paint(palette.folder_tab),
            FillRule::Winding,
            transform,
            None,
        );
    }
    if let Some(body) = rounded_rect_path(x, y + tab_h * 0.75, w, h - tab_h * 0.75, r) {
        pixmap.fill_path(
            &body,
            &solid_paint(palette.folder_fill),
            FillRule::Winding,
            transform,
            None,
        );
        // Subtle top crease highlight
        stroke_line(
            pixmap,
            transform,
            x + r,
            y + tab_h * 0.75 + r * 0.6,
            x + w - r,
            y + tab_h * 0.75 + r * 0.6,
            &solid_paint(with_alpha([0xFF, 0xF8, 0xF0, 0xFF], 0.35)),
            &basic_stroke((unit * 0.006).max(0.6)),
        );
        pixmap.stroke_path(
            &body,
            &solid_paint(with_alpha(palette.folder_tab, 0.90)),
            &basic_stroke(edge),
            transform,
            None,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_symbol_card(
    pixmap: &mut Pixmap,
    transform: Transform,
    w: f32,
    h: f32,
    unit: f32,
    palette: &FolderPreviewPalette,
    accent: [u8; 4],
    is_code_brackets: bool,
) {
    let x = -w * 0.5;
    let y = -h * 0.5;
    let r = (unit * 0.020).max(1.2);
    let edge = (unit * 0.008).max(0.75);
    let fill = mix_color(
        accent,
        palette.paper_fill,
        if palette.is_dark { 0.72 } else { 0.84 },
    );

    if let Some(card) = rounded_rect_path(x, y, w, h, r) {
        pixmap.fill_path(
            &card,
            &solid_paint(fill),
            FillRule::Winding,
            transform,
            None,
        );

        // Minimal top accent strip
        if let Some(hdr) = top_rounded_rect_path(x, y, w, h * 0.16, r) {
            pixmap.fill_path(
                &hdr,
                &solid_paint(with_alpha(
                    accent,
                    if palette.is_dark { 0.50 } else { 0.28 },
                )),
                FillRule::Winding,
                transform,
                None,
            );
        }

        // Geometric bracket / brace glyph (no code text!)
        let stroke = Stroke {
            width: (w * 0.075).max(1.4),
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Stroke::default()
        };
        let paint = solid_paint(accent);
        let cy = y + h * 0.56;
        let gh = h * 0.26;
        let mut pb = PathBuilder::new();
        if is_code_brackets {
            // < / >
            pb.move_to(x + w * 0.34, cy - gh * 0.5);
            pb.line_to(x + w * 0.19, cy);
            pb.line_to(x + w * 0.34, cy + gh * 0.5);

            pb.move_to(x + w * 0.54, cy - gh * 0.58);
            pb.line_to(x + w * 0.46, cy + gh * 0.58);

            pb.move_to(x + w * 0.66, cy - gh * 0.5);
            pb.line_to(x + w * 0.81, cy);
            pb.line_to(x + w * 0.66, cy + gh * 0.5);
        } else {
            // { }
            pb.move_to(x + w * 0.39, cy - gh * 0.56);
            pb.line_to(x + w * 0.30, cy - gh * 0.50);
            pb.line_to(x + w * 0.30, cy - gh * 0.12);
            pb.line_to(x + w * 0.21, cy);
            pb.line_to(x + w * 0.30, cy + gh * 0.12);
            pb.line_to(x + w * 0.30, cy + gh * 0.50);
            pb.line_to(x + w * 0.39, cy + gh * 0.56);

            pb.move_to(x + w * 0.61, cy - gh * 0.56);
            pb.line_to(x + w * 0.70, cy - gh * 0.50);
            pb.line_to(x + w * 0.70, cy - gh * 0.12);
            pb.line_to(x + w * 0.79, cy);
            pb.line_to(x + w * 0.70, cy + gh * 0.12);
            pb.line_to(x + w * 0.70, cy + gh * 0.50);
            pb.line_to(x + w * 0.61, cy + gh * 0.56);
        }
        if let Some(glyph) = pb.finish() {
            pixmap.stroke_path(&glyph, &paint, &stroke, transform, None);
        }

        pixmap.stroke_path(
            &card,
            &solid_paint(with_alpha(accent, 0.45)),
            &basic_stroke(edge),
            transform,
            None,
        );
    }
}

fn draw_video_card(
    pixmap: &mut Pixmap,
    transform: Transform,
    w: f32,
    h: f32,
    unit: f32,
    palette: &FolderPreviewPalette,
) {
    let x = -w * 0.5;
    let y = -h * 0.5;
    let r = (unit * 0.020).max(1.2);
    let edge = (unit * 0.008).max(0.75);
    let accent = palette.media_accent;
    let fill = mix_color(
        accent,
        palette.paper_fill,
        if palette.is_dark { 0.68 } else { 0.80 },
    );

    if let Some(card) = rounded_rect_path(x, y, w, h, r) {
        pixmap.fill_path(
            &card,
            &solid_paint(fill),
            FillRule::Winding,
            transform,
            None,
        );

        // Film-strip sprocket holes top and bottom
        let hole_w = w * 0.09;
        let hole_h = h * 0.08;
        let hole_paint = solid_paint(with_alpha(accent, 0.35));
        for i in 0..4 {
            let hx = x + w * (0.14 + i as f32 * 0.21);
            if let Some(top_h) = rounded_rect_path(hx, y + h * 0.07, hole_w, hole_h, 1.0) {
                pixmap.fill_path(&top_h, &hole_paint, FillRule::Winding, transform, None);
            }
            if let Some(bot_h) = rounded_rect_path(hx, y + h * 0.85, hole_w, hole_h, 1.0) {
                pixmap.fill_path(&bot_h, &hole_paint, FillRule::Winding, transform, None);
            }
        }

        // Centered play triangle
        let mut pb = PathBuilder::new();
        pb.move_to(x + w * 0.40, y + h * 0.32);
        pb.line_to(x + w * 0.68, y + h * 0.50);
        pb.line_to(x + w * 0.40, y + h * 0.68);
        pb.close();
        if let Some(tri) = pb.finish() {
            pixmap.fill_path(
                &tri,
                &solid_paint(accent),
                FillRule::Winding,
                transform,
                None,
            );
        }

        pixmap.stroke_path(
            &card,
            &solid_paint(with_alpha(accent, 0.48)),
            &basic_stroke(edge),
            transform,
            None,
        );
    }
}

fn draw_audio_card(
    pixmap: &mut Pixmap,
    transform: Transform,
    w: f32,
    h: f32,
    unit: f32,
    palette: &FolderPreviewPalette,
) {
    let x = -w * 0.5;
    let y = -h * 0.5;
    let r = (unit * 0.022).max(1.2);
    let edge = (unit * 0.008).max(0.75);
    let accent = palette.media_accent;
    let fill = mix_color(
        accent,
        palette.paper_fill,
        if palette.is_dark { 0.68 } else { 0.82 },
    );

    if let Some(card) = rounded_rect_path(x, y, w, h, r) {
        pixmap.fill_path(
            &card,
            &solid_paint(fill),
            FillRule::Winding,
            transform,
            None,
        );

        // Clean equalizer bars
        let heights = [0.24, 0.48, 0.34, 0.56, 0.28];
        let bw = w * 0.09;
        let gap = w * 0.055;
        let total_w = bw * heights.len() as f32 + gap * (heights.len() - 1) as f32;
        let start_x = x + (w - total_w) * 0.5;
        let cy = y + h * 0.50;
        for (i, hf) in heights.iter().enumerate() {
            let bh = h * *hf;
            if let Some(bar) = rounded_rect_path(
                start_x + i as f32 * (bw + gap),
                cy - bh * 0.5,
                bw,
                bh,
                bw * 0.5,
            ) {
                pixmap.fill_path(
                    &bar,
                    &solid_paint(accent),
                    FillRule::Winding,
                    transform,
                    None,
                );
            }
        }

        pixmap.stroke_path(
            &card,
            &solid_paint(with_alpha(accent, 0.48)),
            &basic_stroke(edge),
            transform,
            None,
        );
    }
}

fn draw_generic_sheet(
    pixmap: &mut Pixmap,
    transform: Transform,
    w: f32,
    h: f32,
    unit: f32,
    palette: &FolderPreviewPalette,
) {
    let x = -w * 0.5;
    let y = -h * 0.5;
    let fold = (w * 0.24).max(3.0);
    let edge = (unit * 0.008).max(0.75);

    let mut pb = PathBuilder::new();
    pb.move_to(x, y);
    pb.line_to(x + w - fold, y);
    pb.line_to(x + w, y + fold);
    pb.line_to(x + w, y + h);
    pb.line_to(x, y + h);
    pb.close();

    if let Some(sheet) = pb.finish() {
        pixmap.fill_path(
            &sheet,
            &solid_paint(palette.paper_fill),
            FillRule::Winding,
            transform,
            None,
        );
        // Dog-ear corner
        let mut fpb = PathBuilder::new();
        fpb.move_to(x + w - fold, y);
        fpb.line_to(x + w - fold, y + fold);
        fpb.line_to(x + w, y + fold);
        fpb.close();
        if let Some(dog) = fpb.finish() {
            pixmap.fill_path(
                &dog,
                &solid_paint(palette.paper_edge),
                FillRule::Winding,
                transform,
                None,
            );
        }
        draw_text_lines(
            pixmap,
            transform,
            x + w * 0.14,
            y + h * 0.30,
            w * 0.72,
            h * 0.44,
            4,
            unit,
            with_alpha(palette.ink_muted, 0.35),
        );
        pixmap.stroke_path(
            &sheet,
            &solid_paint(palette.paper_edge),
            &basic_stroke(edge),
            transform,
            None,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_text_lines(
    pixmap: &mut Pixmap,
    transform: Transform,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    count: usize,
    unit: f32,
    color: [u8; 4],
) {
    if count == 0 {
        return;
    }
    let paint = solid_paint(color);
    let stroke = Stroke {
        width: (unit * 0.012).max(1.0),
        line_cap: LineCap::Round,
        ..Stroke::default()
    };
    let step = if count == 1 {
        0.0
    } else {
        h / (count - 1) as f32
    };
    for i in 0..count {
        let len_frac = if i + 1 == count { 0.62 } else { 0.96 };
        let ly = y + i as f32 * step;
        stroke_line(
            pixmap,
            transform,
            x,
            ly,
            x + w * len_frac,
            ly,
            &paint,
            &stroke,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_badge_pill(
    pixmap: &mut Pixmap,
    transform: Transform,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    bg: [u8; 4],
    fg: [u8; 4],
    text: &str,
) {
    let r = (h * 0.28).max(1.0);
    if let Some(pill) = rounded_rect_path(x, y, w, h, r) {
        pixmap.fill_path(&pill, &solid_paint(bg), FillRule::Winding, transform, None);
    }

    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return;
    }
    let glyph_h = h * 0.52;
    let glyph_w = glyph_h * 0.62;
    let gap = glyph_w * 0.36;
    let total_w = glyph_w * chars.len() as f32 + gap * (chars.len().saturating_sub(1)) as f32;
    let scale = if total_w > w * 0.80 {
        (w * 0.80) / total_w
    } else {
        1.0
    };
    let gw = glyph_w * scale;
    let gh = glyph_h * scale;
    let ggap = gap * scale;
    let start_x = x + (w - total_w * scale) * 0.5;
    let start_y = y + (h - gh) * 0.5;

    let mut pb = PathBuilder::new();
    for (idx, ch) in chars.iter().enumerate() {
        let gx = start_x + idx as f32 * (gw + ggap);
        append_vector_glyph(&mut pb, *ch, gx, start_y, gw, gh);
    }
    if let Some(path) = pb.finish() {
        let stroke = Stroke {
            width: (gh * 0.22).max(0.8),
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &solid_paint(fg), &stroke, transform, None);
    }
}

/// Minimal 3x5 vector stroke glyphs for crisp badge pills without loading system fonts.
fn append_vector_glyph(pb: &mut PathBuilder, ch: char, x: f32, y: f32, w: f32, h: f32) {
    let seg = |pb: &mut PathBuilder, x0: f32, y0: f32, x1: f32, y1: f32| {
        pb.move_to(x + x0 * w, y + y0 * h);
        pb.line_to(x + x1 * w, y + y1 * h);
    };
    match ch.to_ascii_uppercase() {
        'A' => {
            seg(pb, 0.0, 1.0, 0.5, 0.0);
            seg(pb, 0.5, 0.0, 1.0, 1.0);
            seg(pb, 0.2, 0.65, 0.8, 0.65);
        }
        'B' => {
            seg(pb, 0.0, 0.0, 0.0, 1.0);
            seg(pb, 0.0, 0.0, 0.75, 0.0);
            seg(pb, 0.75, 0.0, 0.9, 0.22);
            seg(pb, 0.9, 0.22, 0.7, 0.48);
            seg(pb, 0.0, 0.48, 0.8, 0.48);
            seg(pb, 0.8, 0.48, 0.95, 0.75);
            seg(pb, 0.95, 0.75, 0.75, 1.0);
            seg(pb, 0.0, 1.0, 0.75, 1.0);
        }
        'C' => {
            seg(pb, 0.95, 0.15, 0.65, 0.0);
            seg(pb, 0.65, 0.0, 0.25, 0.0);
            seg(pb, 0.25, 0.0, 0.0, 0.25);
            seg(pb, 0.0, 0.25, 0.0, 0.75);
            seg(pb, 0.0, 0.75, 0.25, 1.0);
            seg(pb, 0.25, 1.0, 0.65, 1.0);
            seg(pb, 0.65, 1.0, 0.95, 0.85);
        }
        'D' => {
            seg(pb, 0.0, 0.0, 0.0, 1.0);
            seg(pb, 0.0, 0.0, 0.6, 0.0);
            seg(pb, 0.6, 0.0, 1.0, 0.30);
            seg(pb, 1.0, 0.30, 1.0, 0.70);
            seg(pb, 1.0, 0.70, 0.6, 1.0);
            seg(pb, 0.6, 1.0, 0.0, 1.0);
        }
        'E' => {
            seg(pb, 0.95, 0.0, 0.0, 0.0);
            seg(pb, 0.0, 0.0, 0.0, 1.0);
            seg(pb, 0.0, 1.0, 0.95, 1.0);
            seg(pb, 0.0, 0.5, 0.75, 0.5);
        }
        'F' => {
            seg(pb, 0.95, 0.0, 0.0, 0.0);
            seg(pb, 0.0, 0.0, 0.0, 1.0);
            seg(pb, 0.0, 0.5, 0.75, 0.5);
        }
        'G' => {
            seg(pb, 0.95, 0.15, 0.65, 0.0);
            seg(pb, 0.65, 0.0, 0.25, 0.0);
            seg(pb, 0.25, 0.0, 0.0, 0.25);
            seg(pb, 0.0, 0.25, 0.0, 0.75);
            seg(pb, 0.0, 0.75, 0.25, 1.0);
            seg(pb, 0.25, 1.0, 0.85, 1.0);
            seg(pb, 0.85, 1.0, 0.95, 0.55);
            seg(pb, 0.55, 0.55, 0.95, 0.55);
        }
        'I' => {
            seg(pb, 0.5, 0.0, 0.5, 1.0);
            seg(pb, 0.15, 0.0, 0.85, 0.0);
            seg(pb, 0.15, 1.0, 0.85, 1.0);
        }
        'K' => {
            seg(pb, 0.0, 0.0, 0.0, 1.0);
            seg(pb, 0.95, 0.0, 0.05, 0.52);
            seg(pb, 0.25, 0.42, 0.95, 1.0);
        }
        'L' => {
            seg(pb, 0.0, 0.0, 0.0, 1.0);
            seg(pb, 0.0, 1.0, 0.95, 1.0);
        }
        'M' => {
            seg(pb, 0.0, 1.0, 0.0, 0.0);
            seg(pb, 0.0, 0.0, 0.5, 0.58);
            seg(pb, 0.5, 0.58, 1.0, 0.0);
            seg(pb, 1.0, 0.0, 1.0, 1.0);
        }
        'O' => {
            seg(pb, 0.25, 0.0, 0.75, 0.0);
            seg(pb, 0.75, 0.0, 1.0, 0.25);
            seg(pb, 1.0, 0.25, 1.0, 0.75);
            seg(pb, 1.0, 0.75, 0.75, 1.0);
            seg(pb, 0.75, 1.0, 0.25, 1.0);
            seg(pb, 0.25, 1.0, 0.0, 0.75);
            seg(pb, 0.0, 0.75, 0.0, 0.25);
            seg(pb, 0.0, 0.25, 0.25, 0.0);
        }
        'P' => {
            seg(pb, 0.0, 1.0, 0.0, 0.0);
            seg(pb, 0.0, 0.0, 0.72, 0.0);
            seg(pb, 0.72, 0.0, 1.0, 0.18);
            seg(pb, 1.0, 0.18, 1.0, 0.36);
            seg(pb, 1.0, 0.36, 0.72, 0.54);
            seg(pb, 0.72, 0.54, 0.0, 0.54);
        }
        'R' => {
            seg(pb, 0.0, 1.0, 0.0, 0.0);
            seg(pb, 0.0, 0.0, 0.72, 0.0);
            seg(pb, 0.72, 0.0, 1.0, 0.18);
            seg(pb, 1.0, 0.18, 1.0, 0.36);
            seg(pb, 1.0, 0.36, 0.72, 0.52);
            seg(pb, 0.72, 0.52, 0.0, 0.52);
            seg(pb, 0.50, 0.52, 1.0, 1.0);
        }
        'S' => {
            seg(pb, 0.95, 0.12, 0.70, 0.0);
            seg(pb, 0.70, 0.0, 0.25, 0.0);
            seg(pb, 0.25, 0.0, 0.0, 0.18);
            seg(pb, 0.0, 0.18, 0.0, 0.38);
            seg(pb, 0.0, 0.38, 1.0, 0.62);
            seg(pb, 1.0, 0.62, 1.0, 0.82);
            seg(pb, 1.0, 0.82, 0.75, 1.0);
            seg(pb, 0.75, 1.0, 0.25, 1.0);
            seg(pb, 0.25, 1.0, 0.0, 0.86);
        }
        'T' => {
            seg(pb, 0.0, 0.0, 1.0, 0.0);
            seg(pb, 0.5, 0.0, 0.5, 1.0);
        }
        'V' => {
            seg(pb, 0.0, 0.0, 0.5, 1.0);
            seg(pb, 0.5, 1.0, 1.0, 0.0);
        }
        'X' => {
            seg(pb, 0.0, 0.0, 1.0, 1.0);
            seg(pb, 1.0, 0.0, 0.0, 1.0);
        }
        'Z' => {
            seg(pb, 0.0, 0.0, 1.0, 0.0);
            seg(pb, 1.0, 0.0, 0.0, 1.0);
            seg(pb, 0.0, 1.0, 1.0, 1.0);
        }
        '7' => {
            seg(pb, 0.0, 0.0, 1.0, 0.0);
            seg(pb, 1.0, 0.0, 0.35, 1.0);
        }
        _ => {}
    }
}

fn archive_stamp_label(ext: Option<&str>) -> &'static str {
    match ext {
        Some("tar" | "tgz") => "TAR",
        Some("7z") => "7Z",
        Some("rar") => "RAR",
        Some("gz") => "GZ",
        Some("xz") => "XZ",
        Some("bz2") => "BZ",
        Some("iso" | "img" | "dmg") => "ISO",
        Some("deb" | "rpm" | "apk" | "msi" | "flatpak") => "PKG",
        _ => "ZIP",
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_image_in_path(
    pixmap: &mut Pixmap,
    transform: Transform,
    clip_path: &tiny_skia::Path,
    img: &RgbaImage,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    cover: bool,
) {
    let Some(src) = rgba_image_to_pixmap(img) else {
        return;
    };
    let sw = src.width() as f32;
    let sh = src.height() as f32;
    if sw <= 0.0 || sh <= 0.0 {
        return;
    }
    let scale = if cover {
        (w / sw).max(h / sh)
    } else {
        (w / sw).min(h / sh)
    };
    let dw = sw * scale;
    let dh = sh * scale;
    let tx = x + (w - dw) * 0.5;
    let ty = y + (h - dh) * 0.5;
    let pattern_transform = Transform::from_scale(scale, scale).post_translate(tx, ty);
    let paint = Paint {
        shader: Pattern::new(
            src.as_ref(),
            SpreadMode::Pad,
            FilterQuality::Bilinear,
            1.0,
            pattern_transform,
        ),
        anti_alias: true,
        ..Paint::default()
    };
    pixmap.fill_path(clip_path, &paint, FillRule::Winding, transform, None);
}

fn rgba_image_to_pixmap(img: &RgbaImage) -> Option<Pixmap> {
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    let mut pixmap = Pixmap::new(w, h)?;
    let dst = pixmap.pixels_mut();
    for (out, p) in dst.iter_mut().zip(img.pixels()) {
        *out = PremultipliedColorU8::from_rgba(p.0[0], p.0[1], p.0[2], p.0[3])
            .unwrap_or(PremultipliedColorU8::TRANSPARENT);
    }
    Some(pixmap)
}

fn pixmap_to_rgba_image(pixmap: &Pixmap) -> RgbaImage {
    let (w, h) = (pixmap.width(), pixmap.height());
    let mut rgba = Vec::with_capacity((w as usize) * (h as usize) * 4);
    for px in pixmap.pixels() {
        let c = px.demultiply();
        rgba.extend_from_slice(&[c.red(), c.green(), c.blue(), c.alpha()]);
    }
    RgbaImage::from_raw(w, h, rgba).unwrap_or_else(|| RgbaImage::new(w, h))
}

fn solid_paint(rgba: [u8; 4]) -> Paint<'static> {
    let mut paint = Paint::default();
    paint.set_color(Color::from_rgba8(rgba[0], rgba[1], rgba[2], rgba[3]));
    paint.anti_alias = true;
    paint
}

fn basic_stroke(width: f32) -> Stroke {
    Stroke {
        width,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Stroke::default()
    }
}

#[allow(clippy::too_many_arguments)]
fn stroke_line(
    pixmap: &mut Pixmap,
    transform: Transform,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    paint: &Paint<'_>,
    stroke: &Stroke,
) {
    let mut pb = PathBuilder::new();
    pb.move_to(x0, y0);
    pb.line_to(x1, y1);
    if let Some(line) = pb.finish() {
        pixmap.stroke_path(&line, paint, stroke, transform, None);
    }
}

fn rounded_rect_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let r = r.min(w * 0.5).min(h * 0.5).max(0.0);
    if r <= 0.01 {
        let rect = Rect::from_xywh(x, y, w, h)?;
        return Some(PathBuilder::from_rect(rect));
    }
    let k = r * 0.552_284_8;
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
    pb.finish()
}

fn top_rounded_rect_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let r = r.min(w * 0.5).min(h).max(0.0);
    let k = r * 0.552_284_8;
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    pb.line_to(x + w, y + h);
    pb.line_to(x, y + h);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
    pb.finish()
}

fn circle_path(cx: f32, cy: f32, r: f32) -> Option<tiny_skia::Path> {
    if r <= 0.0 {
        return None;
    }
    PathBuilder::from_circle(cx, cy, r)
}

fn with_alpha(rgba: [u8; 4], factor: f32) -> [u8; 4] {
    let a = ((rgba[3] as f32) * factor.clamp(0.0, 1.0)).round() as u8;
    [rgba[0], rgba[1], rgba[2], a]
}

fn mix_color(a: [u8; 4], b: [u8; 4], t: f32) -> [u8; 4] {
    let t = t.clamp(0.0, 1.0);
    let inv = 1.0 - t;
    [
        (a[0] as f32 * inv + b[0] as f32 * t).round() as u8,
        (a[1] as f32 * inv + b[1] as f32 * t).round() as u8,
        (a[2] as f32 * inv + b[2] as f32 * t).round() as u8,
        (a[3] as f32 * inv + b[3] as f32 * t).round() as u8,
    ]
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0100_0000_01b3;
    let mut hash = OFFSET;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

fn mix_hash(seed: u64, bytes: &[u8]) -> u64 {
    const PRIME: u64 = 0x0100_0000_01b3;
    let mut hash = seed ^ fnv1a_64(bytes);
    hash = hash.wrapping_mul(PRIME);
    hash ^ (hash >> 33)
}

fn hash_unit_signed(hash: u64, shift: u32) -> f32 {
    let byte = ((hash >> shift) & 0xFF) as f32;
    (byte / 127.5) - 1.0
}
