//! Line icons exported from the Figma "Icons" page (16 px, 1.15 px stroke),
//! plus animated icon renderers (`quick` 300 ms, once per trigger).
//!
//! The SVGs are compiled into the binary and served through [`Assets`]. gpui paints an SVG
//! as a mask in the svg element's own text colour, which is not inherited from the parent,
//! so every icon needs an explicit `.text_color(..)`.

use std::borrow::Cow;
use std::collections::HashMap;
use std::f32::consts::{PI, TAU};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use gpui::{
    canvas, div, img, point, px, radians, svg, AnyElement, AssetSource, Bounds, Hsla, IntoElement,
    ParentElement, PathBuilder, Pixels, Point, Result, SharedString, Size, Styled, Svg,
    Transformation, Window,
};
use kwati_core::{IconPreferences, IconResolver, ResolvedIcon};

use crate::motion::Curve;
use crate::theme::Theme;
use crate::tokens::size;

macro_rules! icons {
    ($($variant:ident => $file:literal),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum IconName {
            $($variant),+
        }

        impl IconName {
            pub const ALL: &'static [IconName] = &[$(IconName::$variant),+];

            pub const fn key_name(self) -> &'static str {
                match self {
                    $(IconName::$variant => $file),+
                }
            }

            pub fn from_key_name(key: &str) -> Option<IconName> {
                match key {
                    $($file => Some(IconName::$variant),)+
                    _ => None,
                }
            }

            pub fn path(self) -> &'static str {
                match self {
                    $(IconName::$variant => concat!("icons/", $file, ".svg")),+
                }
            }

            fn svg(self) -> &'static [u8] {
                match self {
                    $(IconName::$variant => include_bytes!(concat!("../../assets/icons/", $file, ".svg"))),+
                }
            }

            pub fn svg_bytes(self) -> &'static [u8] {
                self.svg()
            }
        }
    };
}

macro_rules! icon_parts {
    ($($variant:ident => $file:literal),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum IconPart {
            $($variant),+
        }

        impl IconPart {
            pub const ALL: &'static [IconPart] = &[$(IconPart::$variant),+];

            pub const fn path(self) -> &'static str {
                match self {
                    $(IconPart::$variant => concat!("icons/parts/", $file, ".svg")),+
                }
            }

            fn svg(self) -> &'static [u8] {
                match self {
                    $(IconPart::$variant => include_bytes!(concat!("../../assets/icons/parts/", $file, ".svg"))),+
                }
            }
        }
    };
}

icons! {
    Alert => "alert",
    ArrowLeft => "arrow-left",
    ArrowRight => "arrow-right",
    ArrowUp => "arrow-up",
    Bookmark => "bookmark",
    Check => "check",
    ChevronRight => "chevron-right",
    Close => "close",
    Copy => "copy",
    Cut => "cut",
    Drive => "drive",
    Eject => "eject",
    File => "file",
    FileArchive => "file-archive",
    FileAudio => "file-audio",
    FileBinary => "file-binary",
    FileCode => "file-code",
    FileConfig => "file-config",
    FileData => "file-data",
    FileDatabase => "file-database",
    FileDiskImage => "file-disk-image",
    FileDocument => "file-document",
    FileEbook => "file-ebook",
    FileFont => "file-font",
    FileImage => "file-image",
    FileKey => "file-key",
    FileLog => "file-log",
    FileMarkdown => "file-markdown",
    FilePackage => "file-package",
    FilePartial => "file-partial",
    FilePdf => "file-pdf",
    FilePresentation => "file-presentation",
    FileScript => "file-script",
    FileSpreadsheet => "file-spreadsheet",
    FileSymlink => "file-symlink",
    FileText => "file-text",
    FileVector => "file-vector",
    FileVideo => "file-video",
    FileWeb => "file-web",
    Folder => "folder",
    FolderDesktop => "folder-desktop",
    FolderDocuments => "folder-documents",
    FolderDownloads => "folder-downloads",
    FolderHome => "folder-home",
    FolderMusic => "folder-music",
    FolderNetwork => "folder-network",
    FolderPictures => "folder-pictures",
    FolderProjects => "folder-projects",
    FolderPublic => "folder-public",
    FolderVideos => "folder-videos",
    Home => "home",
    Image => "image",
    Info => "info",
    Network => "network",
    OpenWith => "open-with",
    PanelLeft => "panel-left",
    PanelRight => "panel-right",
    Paste => "paste",
    Plus => "plus",
    Refresh => "refresh",
    Rename => "rename",
    Search => "search",
    Settings => "settings",
    Sort => "sort",
    Trash => "trash",
    Undo => "undo",
    ViewCompact => "view-compact",
    ViewGrid => "view-grid",
    ViewGroups => "view-groups",
    ViewList => "view-list",
}

icon_parts! {
    FolderBack => "folder-back",
    FolderFlap => "folder-flap",
    FolderDesktopMark => "folder-desktop-mark",
    FolderDocumentsMark => "folder-documents-mark",
    FolderDownloadsMark => "folder-downloads-mark",
    FolderHomeMark => "folder-home-mark",
    FolderMusicMark => "folder-music-mark",
    FolderNetworkMark => "folder-network-mark",
    FolderPicturesMark => "folder-pictures-mark",
    FolderProjectsMark => "folder-projects-mark",
    FolderPublicMark => "folder-public-mark",
    FolderVideosMark => "folder-videos-mark",
    FileBody => "file-body",
    FileCorner => "file-corner",
    FileArchiveMark => "file-archive-mark",
    FileAudioMark => "file-audio-mark",
    FileBinaryMark => "file-binary-mark",
    FileCodeMark => "file-code-mark",
    FileConfigMark => "file-config-mark",
    FileDataMark => "file-data-mark",
    FileDatabaseMark => "file-database-mark",
    FileDiskImageMark => "file-disk-image-mark",
    FileDocumentMark => "file-document-mark",
    FileEbookMark => "file-ebook-mark",
    FileFontMark => "file-font-mark",
    FileImageMark => "file-image-mark",
    FileKeyMark => "file-key-mark",
    FileLogMark => "file-log-mark",
    FileMarkdownMark => "file-markdown-mark",
    FilePackageMark => "file-package-mark",
    FilePartialMark => "file-partial-mark",
    FilePdfMark => "file-pdf-mark",
    FilePresentationMark => "file-presentation-mark",
    FileScriptMark => "file-script-mark",
    FileSpreadsheetMark => "file-spreadsheet-mark",
    FileSymlinkMark => "file-symlink-mark",
    FileTextMark => "file-text-mark",
    FileVectorMark => "file-vector-mark",
    FileVideoMark => "file-video-mark",
    FileWebMark => "file-web-mark",
    TrashBody => "trash-body",
    TrashLid => "trash-lid",
    CopyBack => "copy-back",
    CopyFront => "copy-front",
    EjectBar => "eject-bar",
    EjectTriangle => "eject-triangle",
}

impl IconName {
    /// Returns `true` for the plain folder and all special folder icons (`folder-*`).
    pub const fn is_folder(self) -> bool {
        matches!(
            self,
            Self::Folder
                | Self::FolderDesktop
                | Self::FolderDocuments
                | Self::FolderDownloads
                | Self::FolderHome
                | Self::FolderMusic
                | Self::FolderNetwork
                | Self::FolderPictures
                | Self::FolderProjects
                | Self::FolderPublic
                | Self::FolderVideos
        )
    }

    const fn folder_mark_part(self) -> Option<IconPart> {
        match self {
            Self::FolderDesktop => Some(IconPart::FolderDesktopMark),
            Self::FolderDocuments => Some(IconPart::FolderDocumentsMark),
            Self::FolderDownloads => Some(IconPart::FolderDownloadsMark),
            Self::FolderHome => Some(IconPart::FolderHomeMark),
            Self::FolderMusic => Some(IconPart::FolderMusicMark),
            Self::FolderNetwork => Some(IconPart::FolderNetworkMark),
            Self::FolderPictures => Some(IconPart::FolderPicturesMark),
            Self::FolderProjects => Some(IconPart::FolderProjectsMark),
            Self::FolderPublic => Some(IconPart::FolderPublicMark),
            Self::FolderVideos => Some(IconPart::FolderVideosMark),
            _ => None,
        }
    }

    const fn file_mark_part(self) -> Option<IconPart> {
        match self {
            Self::FileArchive => Some(IconPart::FileArchiveMark),
            Self::FileAudio => Some(IconPart::FileAudioMark),
            Self::FileBinary => Some(IconPart::FileBinaryMark),
            Self::FileCode => Some(IconPart::FileCodeMark),
            Self::FileConfig => Some(IconPart::FileConfigMark),
            Self::FileData => Some(IconPart::FileDataMark),
            Self::FileDatabase => Some(IconPart::FileDatabaseMark),
            Self::FileDiskImage => Some(IconPart::FileDiskImageMark),
            Self::FileDocument => Some(IconPart::FileDocumentMark),
            Self::FileEbook => Some(IconPart::FileEbookMark),
            Self::FileFont => Some(IconPart::FileFontMark),
            Self::FileImage => Some(IconPart::FileImageMark),
            Self::FileKey => Some(IconPart::FileKeyMark),
            Self::FileLog => Some(IconPart::FileLogMark),
            Self::FileMarkdown => Some(IconPart::FileMarkdownMark),
            Self::FilePackage => Some(IconPart::FilePackageMark),
            Self::FilePartial => Some(IconPart::FilePartialMark),
            Self::FilePdf => Some(IconPart::FilePdfMark),
            Self::FilePresentation => Some(IconPart::FilePresentationMark),
            Self::FileScript => Some(IconPart::FileScriptMark),
            Self::FileSpreadsheet => Some(IconPart::FileSpreadsheetMark),
            Self::FileSymlink => Some(IconPart::FileSymlinkMark),
            Self::FileText => Some(IconPart::FileTextMark),
            Self::FileVector => Some(IconPart::FileVectorMark),
            Self::FileVideo => Some(IconPart::FileVideoMark),
            Self::FileWeb => Some(IconPart::FileWebMark),
            _ => None,
        }
    }
}

/// Instantaneous normalized progress (`0.0` at rest, `1.0` peak/complete) driving an animated icon.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum IconMotion {
    /// Rest state — renders the static single-path SVG.
    Rest,
    /// Stateful open/separate/tilt factor (`0.0` at rest .. `1.0` active).
    State(f32),
    /// One-shot normalized pulse progress in `[0.0, 1.0)`.
    Pulse(f32),
    /// Progressive draw-in (`0.0` empty .. `1.0` complete).
    Draw(f32),
}

impl IconMotion {
    #[inline]
    fn factor(self) -> f32 {
        match self {
            Self::Rest => 0.0,
            Self::State(v) => v,
            Self::Pulse(t) => (Curve::Spring.sample(t) * PI).sin().max(0.0),
            Self::Draw(t) => t.clamp(0.0, 1.0),
        }
    }

    #[inline]
    fn linear_progress(self) -> f32 {
        match self {
            Self::Rest => 0.0,
            Self::State(v) | Self::Pulse(v) | Self::Draw(v) => v.clamp(0.0, 1.0),
        }
    }
}

/// A 16 px icon. It stays invisible until it is given a `.text_color(..)`.
pub fn icon(name: IconName) -> Svg {
    svg().path(name.path()).size(size::ICON).flex_none()
}

/// Renders an icon driven by `motion` at `size::ICON` (`16 px`) using `color`.
pub fn animated_icon(name: IconName, motion: IconMotion, color: impl Into<Hsla>) -> AnyElement {
    animated_icon_sized(name, motion, size::ICON, color)
}

/// Converts a 16×16 viewBox distance to pixels scaled proportionally to `icon_size`.
#[inline]
pub fn icon_unit_scale(icon_size: Pixels) -> f32 {
    icon_size / px(16.0)
}

/// Scales a 16×16 viewBox offset `(dx, dy)` proportionally to `icon_size`.
#[inline]
pub fn proportional_icon_offset(icon_size: Pixels, dx: f32, dy: f32) -> Point<Pixels> {
    let unit = icon_unit_scale(icon_size);
    point(px(dx * unit), px(dy * unit))
}

/// Triangle vertices `(hinge_top, tip, hinge_right)` in 16×16 viewBox space for the animated
/// page dog-ear flap. Both hinge vertices stay pinned to `FileBody`'s diagonal edge
/// `(8.75, 1.75) -> (11.75, 4.75)` across the full animation.
#[inline]
pub fn file_dog_ear_triangle(f: f32) -> ((f32, f32), (f32, f32), (f32, f32)) {
    let t = f.clamp(0.0, 1.0);
    let hinge_top = (8.75, 1.75);
    let hinge_right = (11.75, 4.75);
    let tip = (8.75 + (11.65 - 8.75) * t, 4.75 + (1.85 - 4.75) * t);
    (hinge_top, tip, hinge_right)
}

/// Key coordinates in 16×16 viewBox space for the bottom-anchored animated folder flap.
/// The bottom edge stays pinned at `y = 13.25` across every animation progress and icon size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FolderFlapGeometry {
    pub top_y: f32,
    pub bottom_y: f32,
    pub top_left_x: f32,
    pub top_right_x: f32,
    pub bottom_left_x: f32,
    pub bottom_right_x: f32,
    pub mark_scale_x: f32,
    pub mark_scale_y: f32,
    pub mark_translate_y: f32,
}

#[inline]
pub fn folder_flap_geometry(f: f32) -> FolderFlapGeometry {
    let t = f.clamp(0.0, 1.0);
    let top_y = 6.5 + 1.55 * t;
    let bottom_y = 13.25;
    let flare = 0.75 * t;
    let mark_scale_y = (bottom_y - top_y) / (bottom_y - 6.5);
    let mark_scale_x = 1.0 + 0.04 * t;
    // GPUI scales SVG parts around the viewBox center (y = 8.0); shift down so y = 13.25 stays pinned.
    let mark_translate_y = (bottom_y - 8.0) * (1.0 - mark_scale_y);
    FolderFlapGeometry {
        top_y,
        bottom_y,
        top_left_x: 1.75 - flare,
        top_right_x: 14.25 + flare,
        bottom_left_x: 1.75,
        bottom_right_x: 14.25,
        mark_scale_x,
        mark_scale_y,
        mark_translate_y,
    }
}

/// Renders an icon driven by `motion` at an explicit square size using `color`.
pub fn animated_icon_sized(
    name: IconName,
    motion: IconMotion,
    icon_size: Pixels,
    color: impl Into<Hsla>,
) -> AnyElement {
    let color = color.into();
    let f = motion.factor();
    let t = motion.linear_progress();

    match name {
        IconName::ArrowLeft if f.abs() > 1e-3 => transformed_svg(
            name,
            icon_size,
            color,
            Transformation::translate(proportional_icon_offset(icon_size, -3.0 * f, 0.0)),
        ),
        IconName::ArrowRight if f.abs() > 1e-3 => transformed_svg(
            name,
            icon_size,
            color,
            Transformation::translate(proportional_icon_offset(icon_size, 3.0 * f, 0.0)),
        ),
        IconName::ArrowUp if f.abs() > 1e-3 => transformed_svg(
            name,
            icon_size,
            color,
            Transformation::translate(proportional_icon_offset(icon_size, 0.0, -3.0 * f)),
        ),
        IconName::Refresh if t > 1e-3 && t < 0.999 => transformed_svg(
            name,
            icon_size,
            color,
            Transformation::rotate(radians(Curve::Spring.sample(t) * TAU)),
        ),
        IconName::Search if f.abs() > 1e-3 => transformed_svg(
            name,
            icon_size,
            color,
            Transformation::rotate(radians(-0.28 * f)),
        ),
        IconName::Folder if f.abs() > 1e-3 => layered_folder_animated(name, icon_size, color, f),
        name if name.folder_mark_part().is_some() && f.abs() > 1e-3 => {
            layered_folder_animated(name, icon_size, color, f)
        }
        IconName::File if f.abs() > 1e-3 => layered_file_animated(name, icon_size, color, f),
        name if name.file_mark_part().is_some() && f.abs() > 1e-3 => {
            layered_file_animated(name, icon_size, color, f)
        }
        IconName::Trash if f.abs() > 1e-3 => layered_parts(
            icon_size,
            color,
            [
                (IconPart::TrashBody, Transformation::default()),
                (
                    IconPart::TrashLid,
                    Transformation::rotate(radians(-0.24 * f))
                        .with_translation(proportional_icon_offset(icon_size, 0.0, -1.75 * f)),
                ),
            ],
        ),
        IconName::Copy if f.abs() > 1e-3 => layered_parts(
            icon_size,
            color,
            [
                (
                    IconPart::CopyBack,
                    Transformation::translate(proportional_icon_offset(icon_size, -f, -f)),
                ),
                (
                    IconPart::CopyFront,
                    Transformation::translate(proportional_icon_offset(icon_size, f, f)),
                ),
            ],
        ),
        IconName::Eject if f.abs() > 1e-3 => layered_parts(
            icon_size,
            color,
            [
                (IconPart::EjectBar, Transformation::default()),
                (
                    IconPart::EjectTriangle,
                    Transformation::translate(proportional_icon_offset(icon_size, 0.0, -2.4 * f)),
                ),
            ],
        ),
        IconName::Settings if f.abs() > 1e-3 => draw_settings_canvas(icon_size, color, f),
        IconName::Check if matches!(motion, IconMotion::Draw(_)) && t < 0.999 => {
            draw_check_canvas(icon_size, color, t)
        }
        IconName::Network if matches!(motion, IconMotion::Draw(_)) && t > 1e-3 && t < 0.999 => {
            draw_network_canvas(icon_size, color, t)
        }
        _ => svg()
            .path(svg_path_for_size(name.path(), icon_size))
            .size(icon_size)
            .flex_none()
            .text_color(color)
            .into_any_element(),
    }
}

/// Renders Kwatí's two-tone warm rust folder at compact sizes (`16 px..24 px`) with a solid
/// darker back tab, a lighter bottom-anchored front flap, and an optional debossed mark.
pub fn render_duotone_folder_icon(
    name: IconName,
    icon_size: Pixels,
    open_t: f32,
    theme: &Theme,
) -> AnyElement {
    let t = open_t.clamp(0.0, 1.0);
    let geom = folder_flap_geometry(t);
    let (back_color, front_color, mark_color) = duotone_folder_colors(theme);
    let paper_color = {
        let mut c: Hsla = theme.on_accent.into();
        c.a = 0.88;
        c
    };
    let highlight_color = {
        let mut c: Hsla = theme.on_accent.into();
        c.a = 0.24;
        c
    };

    let mut container = div().relative().size(icon_size).flex_none().child(
        canvas(
            move |_, _, _| {},
            move |bounds: Bounds<Pixels>, _, window: &mut Window, _| {
                let mut back = PathBuilder::fill();
                back.move_to(map_pt(bounds, 1.75, 4.25));
                back.cubic_bezier_to(
                    map_pt(bounds, 3.25, 2.75),
                    map_pt(bounds, 1.75, 3.42),
                    map_pt(bounds, 2.42, 2.75),
                );
                back.line_to(map_pt(bounds, 6.15, 2.75));
                back.line_to(map_pt(bounds, 7.75, 4.5));
                back.line_to(map_pt(bounds, 12.75, 4.5));
                back.cubic_bezier_to(
                    map_pt(bounds, 14.25, 6.0),
                    map_pt(bounds, 13.58, 4.5),
                    map_pt(bounds, 14.25, 5.17),
                );
                back.line_to(map_pt(bounds, 14.25, 11.75));
                back.cubic_bezier_to(
                    map_pt(bounds, 12.75, 13.25),
                    map_pt(bounds, 14.25, 12.58),
                    map_pt(bounds, 13.58, 13.25),
                );
                back.line_to(map_pt(bounds, 3.25, 13.25));
                back.cubic_bezier_to(
                    map_pt(bounds, 1.75, 11.75),
                    map_pt(bounds, 2.42, 13.25),
                    map_pt(bounds, 1.75, 12.58),
                );
                back.close();
                if let Ok(path) = back.build() {
                    window.paint_path(path, back_color);
                }

                if t > 0.02 {
                    let mut paper = PathBuilder::fill();
                    let inset_top = 6.2 - 0.55 * t;
                    let paper_bottom = geom.top_y + 1.0;
                    paper.move_to(map_pt(bounds, 3.0, inset_top));
                    paper.line_to(map_pt(bounds, 13.0, inset_top));
                    paper.line_to(map_pt(bounds, 13.0, paper_bottom));
                    paper.line_to(map_pt(bounds, 3.0, paper_bottom));
                    paper.close();
                    if let Ok(path) = paper.build() {
                        window.paint_path(path, paper_color);
                    }
                }

                let mut flap = PathBuilder::fill();
                append_folder_flap_path(&mut flap, bounds, geom);
                if let Ok(path) = flap.build() {
                    window.paint_path(path, front_color);
                }

                let mut lip = PathBuilder::stroke(bounds.size.width * (0.65 / 16.0));
                lip.move_to(map_pt(bounds, geom.top_left_x + 0.5, geom.top_y + 0.35));
                lip.line_to(map_pt(bounds, geom.top_right_x - 0.5, geom.top_y + 0.35));
                if let Ok(path) = lip.build() {
                    window.paint_path(path, highlight_color);
                }
            },
        )
        .absolute()
        .inset_0()
        .size(icon_size),
    );

    if let Some(mark) = name.folder_mark_part() {
        container = container.child(
            svg()
                .path(svg_path_for_size(mark.path(), icon_size))
                .absolute()
                .inset_0()
                .size(icon_size)
                .text_color(mark_color)
                .with_transformation(
                    Transformation::scale(Size::new(geom.mark_scale_x, geom.mark_scale_y))
                        .with_translation(proportional_icon_offset(
                            icon_size,
                            0.0,
                            geom.mark_translate_y,
                        )),
                ),
        );
    }

    container.into_any_element()
}

fn duotone_folder_colors(theme: &Theme) -> (Hsla, Hsla, Hsla) {
    let base: Hsla = theme.accent.into();
    if theme.is_dark() {
        let back = Hsla {
            l: (base.l - 0.14).clamp(0.08, 0.92),
            s: (base.s * 0.95).clamp(0.0, 1.0),
            ..base
        };
        let front = Hsla {
            l: (base.l + 0.02).clamp(0.12, 0.94),
            ..base
        };
        let mark = Hsla {
            l: (base.l - 0.34).clamp(0.06, 0.45),
            s: (base.s * 0.7).clamp(0.0, 1.0),
            a: 0.78,
            ..base
        };
        (back, front, mark)
    } else {
        let back = Hsla {
            l: (base.l - 0.08).clamp(0.08, 0.92),
            s: (base.s * 0.96).clamp(0.0, 1.0),
            ..base
        };
        let front = Hsla {
            l: (base.l + 0.11).clamp(0.12, 0.92),
            s: (base.s * 0.98).clamp(0.0, 1.0),
            ..base
        };
        let mark = Hsla {
            l: (base.l - 0.20).clamp(0.06, 0.45),
            s: (base.s * 0.75).clamp(0.0, 1.0),
            a: 0.72,
            ..base
        };
        (back, front, mark)
    }
}

fn transformed_svg(
    name: IconName,
    icon_size: Pixels,
    color: Hsla,
    transformation: Transformation,
) -> AnyElement {
    svg()
        .path(svg_path_for_size(name.path(), icon_size))
        .size(icon_size)
        .flex_none()
        .text_color(color)
        .with_transformation(transformation)
        .into_any_element()
}

fn layered_parts<const N: usize>(
    icon_size: Pixels,
    color: Hsla,
    parts: [(IconPart, Transformation); N],
) -> AnyElement {
    let mut container = div().relative().size(icon_size).flex_none();
    for (part, transform) in parts {
        container = container.child(
            svg()
                .path(svg_path_for_size(part.path(), icon_size))
                .absolute()
                .inset_0()
                .size(icon_size)
                .text_color(color)
                .with_transformation(transform),
        );
    }
    container.into_any_element()
}

const BASE_STROKE_WIDTH: f32 = 1.15;

#[inline]
fn viewbox_stroke_for_size(icon_size: Pixels) -> Option<f32> {
    let size_px = icon_size / px(1.0);
    if size_px <= 24.0 {
        return None;
    }
    // Scale physical stroke sublinearly above 16 px so large grid/empty icons stay crisp
    // instead of ballooning to 3-4 px thick.
    let physical = BASE_STROKE_WIDTH * (size_px / 16.0).powf(0.55);
    Some((physical * (16.0 / size_px)).clamp(0.5, BASE_STROKE_WIDTH))
}

#[inline]
fn svg_path_for_size(base_path: &'static str, icon_size: Pixels) -> SharedString {
    match viewbox_stroke_for_size(icon_size) {
        Some(stroke) => format!("stroke:{stroke:.2}:{base_path}").into(),
        None => SharedString::from(base_path),
    }
}

#[inline]
fn map_pt(bounds: Bounds<Pixels>, x: f32, y: f32) -> Point<Pixels> {
    point(
        bounds.origin.x + bounds.size.width * (x / 16.0),
        bounds.origin.y + bounds.size.height * (y / 16.0),
    )
}

#[inline]
fn scaled_stroke(bounds: Bounds<Pixels>) -> Pixels {
    match viewbox_stroke_for_size(bounds.size.width) {
        Some(stroke) => bounds.size.width * (stroke / 16.0),
        None => bounds.size.width * (BASE_STROKE_WIDTH / 16.0),
    }
}

fn layered_file_animated(name: IconName, icon_size: Pixels, color: Hsla, f: f32) -> AnyElement {
    let mut container = div().relative().size(icon_size).flex_none().child(
        svg()
            .path(svg_path_for_size(IconPart::FileBody.path(), icon_size))
            .absolute()
            .inset_0()
            .size(icon_size)
            .text_color(color),
    );
    if let Some(mark) = name.file_mark_part() {
        container = container.child(
            svg()
                .path(svg_path_for_size(mark.path(), icon_size))
                .absolute()
                .inset_0()
                .size(icon_size)
                .text_color(color),
        );
    }
    container
        .child(draw_file_corner_canvas(icon_size, color, f))
        .into_any_element()
}

fn draw_file_corner_canvas(icon_size: Pixels, color: Hsla, f: f32) -> AnyElement {
    let t = f.clamp(0.0, 1.0);
    let (h0, tip, h1) = file_dog_ear_triangle(t);
    let fill_color = Hsla {
        a: color.a * (0.14 + 0.10 * t),
        ..color
    };
    let tri_area = ((tip.0 - h0.0) * (h1.1 - h0.1) - (tip.1 - h0.1) * (h1.0 - h0.0)).abs();

    canvas(
        move |_, _, _| {},
        move |bounds: Bounds<Pixels>, _, window: &mut Window, _| {
            let p0 = map_pt(bounds, h0.0, h0.1);
            let p_tip = map_pt(bounds, tip.0, tip.1);
            let p1 = map_pt(bounds, h1.0, h1.1);

            if tri_area > 0.05 {
                let mut fill = PathBuilder::fill();
                fill.move_to(p0);
                fill.line_to(p_tip);
                fill.line_to(p1);
                fill.close();
                if let Ok(path) = fill.build() {
                    window.paint_path(path, fill_color);
                }
            }

            let mut stroke = PathBuilder::stroke(scaled_stroke(bounds));
            stroke.move_to(p0);
            stroke.line_to(p_tip);
            stroke.line_to(p1);
            if let Ok(path) = stroke.build() {
                window.paint_path(path, color);
            }
        },
    )
    .absolute()
    .inset_0()
    .size(icon_size)
    .into_any_element()
}

fn layered_folder_animated(name: IconName, icon_size: Pixels, color: Hsla, f: f32) -> AnyElement {
    let t = f.clamp(0.0, 1.0);
    let geom = folder_flap_geometry(t);
    let mut container = div()
        .relative()
        .size(icon_size)
        .flex_none()
        .child(
            svg()
                .path(svg_path_for_size(IconPart::FolderBack.path(), icon_size))
                .absolute()
                .inset_0()
                .size(icon_size)
                .text_color(color),
        )
        .child(draw_folder_flap_canvas(icon_size, color, t, geom));

    if let Some(mark) = name.folder_mark_part() {
        container = container.child(
            svg()
                .path(svg_path_for_size(mark.path(), icon_size))
                .absolute()
                .inset_0()
                .size(icon_size)
                .text_color(color)
                .with_transformation(
                    Transformation::scale(Size::new(geom.mark_scale_x, geom.mark_scale_y))
                        .with_translation(proportional_icon_offset(
                            icon_size,
                            0.0,
                            geom.mark_translate_y,
                        )),
                ),
        );
    }

    container.into_any_element()
}

fn append_folder_flap_path(
    builder: &mut PathBuilder,
    bounds: Bounds<Pixels>,
    geom: FolderFlapGeometry,
) {
    builder.move_to(map_pt(bounds, geom.top_left_x, geom.top_y));
    builder.line_to(map_pt(bounds, geom.top_right_x, geom.top_y));
    builder.line_to(map_pt(bounds, geom.bottom_right_x, geom.bottom_y - 1.5));
    builder.cubic_bezier_to(
        map_pt(bounds, geom.bottom_right_x - 1.5, geom.bottom_y),
        map_pt(bounds, geom.bottom_right_x, geom.bottom_y - 0.67),
        map_pt(bounds, geom.bottom_right_x - 0.67, geom.bottom_y),
    );
    builder.line_to(map_pt(bounds, geom.bottom_left_x + 1.5, geom.bottom_y));
    builder.cubic_bezier_to(
        map_pt(bounds, geom.bottom_left_x, geom.bottom_y - 1.5),
        map_pt(bounds, geom.bottom_left_x + 0.67, geom.bottom_y),
        map_pt(bounds, geom.bottom_left_x, geom.bottom_y - 0.67),
    );
    builder.close();
}

fn draw_folder_flap_canvas(
    icon_size: Pixels,
    color: Hsla,
    t: f32,
    geom: FolderFlapGeometry,
) -> AnyElement {
    let pocket_fill = Hsla {
        a: color.a * (0.06 * t),
        ..color
    };
    let flap_fill = Hsla {
        a: color.a * (0.10 + 0.08 * t),
        ..color
    };

    canvas(
        move |_, _, _| {},
        move |bounds: Bounds<Pixels>, _, window: &mut Window, _| {
            let stroke_w = scaled_stroke(bounds);

            // Subtle inner shadow across the revealed gap between the back tab and flared flap.
            if geom.top_y > 6.51 {
                let mut pocket = PathBuilder::fill();
                pocket.move_to(map_pt(bounds, geom.bottom_left_x, 6.5));
                pocket.line_to(map_pt(bounds, geom.bottom_right_x, 6.5));
                pocket.line_to(map_pt(bounds, geom.bottom_right_x, geom.top_y));
                pocket.line_to(map_pt(bounds, geom.bottom_left_x, geom.top_y));
                pocket.close();
                if let Ok(path) = pocket.build() {
                    window.paint_path(path, pocket_fill);
                }

                // Extend back side walls down to the flap's top edge so no gap ever opens.
                let mut walls = PathBuilder::stroke(stroke_w);
                walls.move_to(map_pt(bounds, geom.bottom_left_x, 6.5));
                walls.line_to(map_pt(bounds, geom.bottom_left_x, geom.top_y));
                walls.move_to(map_pt(bounds, geom.bottom_right_x, 6.5));
                walls.line_to(map_pt(bounds, geom.bottom_right_x, geom.top_y));
                if let Ok(path) = walls.build() {
                    window.paint_path(path, color);
                }
            }

            let mut fill = PathBuilder::fill();
            append_folder_flap_path(&mut fill, bounds, geom);
            if let Ok(path) = fill.build() {
                window.paint_path(path, flap_fill);
            }

            let mut stroke = PathBuilder::stroke(stroke_w);
            append_folder_flap_path(&mut stroke, bounds, geom);
            if let Ok(path) = stroke.build() {
                window.paint_path(path, color);
            }
        },
    )
    .absolute()
    .inset_0()
    .size(icon_size)
    .into_any_element()
}

fn draw_check_canvas(icon_size: Pixels, color: Hsla, progress: f32) -> AnyElement {
    let p = progress.clamp(0.0, 1.0);
    canvas(
        move |_, _, _| {},
        move |bounds: Bounds<Pixels>, _, window: &mut Window, _| {
            if p <= 0.01 {
                return;
            }
            let mut builder = PathBuilder::stroke(scaled_stroke(bounds));
            // Total normalized length split: leg 1 is ~0.325, leg 2 is ~0.675.
            const SPLIT: f32 = 0.325;
            builder.move_to(map_pt(bounds, 3.0, 8.5));
            if p <= SPLIT {
                let f = p / SPLIT;
                builder.line_to(map_pt(bounds, 3.0 + 3.25 * f, 8.5 + 3.25 * f));
            } else {
                let f = (p - SPLIT) / (1.0 - SPLIT);
                builder.line_to(map_pt(bounds, 6.25, 11.75));
                builder.line_to(map_pt(bounds, 6.25 + 6.75 * f, 11.75 - 6.75 * f));
            }
            if let Ok(path) = builder.build() {
                window.paint_path(path, color);
            }
        },
    )
    .size(icon_size)
    .flex_none()
    .into_any_element()
}

fn draw_settings_canvas(icon_size: Pixels, color: Hsla, slide: f32) -> AnyElement {
    canvas(
        move |_, _, _| {},
        move |bounds: Bounds<Pixels>, _, window: &mut Window, _| {
            let mut builder = PathBuilder::stroke(scaled_stroke(bounds));
            let k1_x = 10.75 - 4.75 * slide;
            let k2_x = 5.25 + 4.75 * slide;

            draw_slider_track(&mut builder, bounds, 5.0, k1_x);
            draw_slider_track(&mut builder, bounds, 11.0, k2_x);

            if let Ok(path) = builder.build() {
                window.paint_path(path, color);
            }
        },
    )
    .size(icon_size)
    .flex_none()
    .into_any_element()
}

fn draw_slider_track(builder: &mut PathBuilder, bounds: Bounds<Pixels>, y: f32, knob_x: f32) {
    const R: f32 = 1.25;
    if knob_x - R > 2.5 {
        builder.move_to(map_pt(bounds, 2.5, y));
        builder.line_to(map_pt(bounds, knob_x - R, y));
    }
    if knob_x + R < 13.5 {
        builder.move_to(map_pt(bounds, knob_x + R, y));
        builder.line_to(map_pt(bounds, 13.5, y));
    }
    // 16-segment circle around (knob_x, y).
    const SEGS: usize = 16;
    for i in 0..=SEGS {
        let angle = (i as f32 / SEGS as f32) * TAU;
        let pt = map_pt(bounds, knob_x + R * angle.cos(), y + R * angle.sin());
        if i == 0 {
            builder.move_to(pt);
        } else {
            builder.line_to(pt);
        }
    }
}

fn draw_network_canvas(icon_size: Pixels, color: Hsla, progress: f32) -> AnyElement {
    let p = progress.clamp(0.0, 1.0);
    canvas(
        move |_, _, _| {},
        move |bounds: Bounds<Pixels>, _, window: &mut Window, _| {
            let mut builder = PathBuilder::stroke(scaled_stroke(bounds));

            // Stage 1 (0..0.55): outer globe ring draws in clockwise from top.
            let ring_p = (p / 0.55).clamp(0.0, 1.0);
            const SEGS: usize = 24;
            let count = ((SEGS as f32) * ring_p).ceil() as usize;
            for i in 0..=count.max(1) {
                let frac = (i as f32 / SEGS as f32).min(ring_p);
                let angle = -PI * 0.5 + frac * TAU;
                let pt = map_pt(bounds, 8.0 + 6.0 * angle.cos(), 8.0 + 6.0 * angle.sin());
                if i == 0 {
                    builder.move_to(pt);
                } else {
                    builder.line_to(pt);
                }
            }

            // Stage 2 (0.35..0.85): meridian curves draw top-to-bottom.
            let mer_p = ((p - 0.35) / 0.5).clamp(0.0, 1.0);
            if mer_p > 0.01 {
                for sign in [-1.0_f32, 1.0_f32] {
                    const STEPS: usize = 10;
                    let m_count = ((STEPS as f32) * mer_p).ceil() as usize;
                    for i in 0..=m_count {
                        let u = (i as f32 / STEPS as f32).min(mer_p);
                        let y = 2.0 + 12.0 * u;
                        let bulge = (u * PI).sin() * 2.0 * sign;
                        let pt = map_pt(bounds, 8.0 + bulge, y);
                        if i == 0 {
                            builder.move_to(pt);
                        } else {
                            builder.line_to(pt);
                        }
                    }
                }
            }

            // Stage 3 (0.5..1.0): equator draws left-to-right.
            let eq_p = ((p - 0.5) / 0.5).clamp(0.0, 1.0);
            if eq_p > 0.01 {
                builder.move_to(map_pt(bounds, 2.0, 8.0));
                builder.line_to(map_pt(bounds, 2.0 + 12.0 * eq_p, 8.0));
            }

            if let Ok(path) = builder.build() {
                window.paint_path(path, color);
            }
        },
    )
    .size(icon_size)
    .flex_none()
    .into_any_element()
}

/// Resolves the foreground color for `type_key` from `prefs` (type -> group -> base -> default)
/// and adapts theme tokens / light-dark pairs to the active `theme`.
pub fn resolve_icon_color(type_key: &str, prefs: &IconPreferences, theme: &Theme) -> Hsla {
    resolve_entry_color(type_key, None, prefs, theme)
}

/// The extension key of the file or folder `name`, for the calls that take one. Folders have none.
pub fn entry_extension(prefs: &IconPreferences, name: &str, is_dir: bool) -> Option<String> {
    (!is_dir).then(|| prefs.extension_key(name)).flatten()
}

/// [`resolve_icon_color`] for a file with the extension key [`entry_extension`] gave.
pub fn resolve_entry_color(
    type_key: &str,
    extension: Option<&str>,
    prefs: &IconPreferences,
    theme: &Theme,
) -> Hsla {
    theme
        .resolve_icon_color(prefs.color_for(type_key, extension))
        .into()
}

/// Renders a pre-resolved icon driven by `motion` at an explicit square size using `color`.
pub fn render_resolved_icon(
    resolved: &ResolvedIcon,
    builtin: IconName,
    motion: IconMotion,
    icon_size: Pixels,
    color: impl Into<Hsla>,
) -> AnyElement {
    let color = color.into();
    match resolved {
        ResolvedIcon::BuiltIn => animated_icon_sized(builtin, motion, icon_size, color),
        ResolvedIcon::Image { path, is_symbolic } => {
            if *is_symbolic {
                svg()
                    .path(format!("fs-symbolic:{}", path.display()))
                    .size(icon_size)
                    .flex_none()
                    .text_color(color)
                    .into_any_element()
            } else {
                img(path.clone())
                    .size(icon_size)
                    .flex_none()
                    .into_any_element()
            }
        }
    }
}

/// Renders an icon driven by `motion` at an explicit square size using `color`, or loads a
/// custom theme/image icon when configured in `prefs`.
///
/// Built-in icons and `-symbolic` SVGs are tinted with `color`; full-colour theme/custom images
/// are rendered via `img(path)`.
pub fn resolved_icon(
    builtin: IconName,
    motion: IconMotion,
    icon_size: Pixels,
    color: impl Into<Hsla>,
    prefs: &IconPreferences,
    resolver: &IconResolver,
) -> AnyElement {
    resolved_entry_icon(builtin, None, motion, icon_size, color, prefs, resolver)
}

/// [`resolved_icon`] for a file with the extension key [`entry_extension`] gave.
pub fn resolved_entry_icon(
    builtin: IconName,
    extension: Option<&str>,
    motion: IconMotion,
    icon_size: Pixels,
    color: impl Into<Hsla>,
    prefs: &IconPreferences,
    resolver: &IconResolver,
) -> AnyElement {
    let size_px = (icon_size / px(1.0)).round().max(1.0) as u16;
    let resolved = resolver.resolve_entry(prefs, builtin.key_name(), extension, size_px);
    render_resolved_icon(&resolved, builtin, motion, icon_size, color)
}

fn load_builtin_svg(path: &str) -> Option<&'static [u8]> {
    if let Some(found) = IconName::ALL.iter().find(|name| name.path() == path) {
        return Some(found.svg());
    }
    IconPart::ALL
        .iter()
        .find(|part| part.path() == path)
        .map(|part| part.svg())
}

/// Reads a symbolic icon into the cache of [`Assets`], so that painting it reads nothing. Reads
/// the disk.
pub(crate) fn preload_symbolic_icon(path: &std::path::Path) {
    let _ = Assets.load(&format!("fs-symbolic:{}", path.display()));
}

/// The app's bundled assets, registered with `Application::with_assets`.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(fs_path) = path.strip_prefix("fs-symbolic:") {
            type SymbolicSvgCache = Mutex<HashMap<PathBuf, Option<Arc<[u8]>>>>;
            const MAX_SYMBOLIC_SVG_CACHE: usize = 256;
            static SYMBOLIC_SVG_CACHE: OnceLock<SymbolicSvgCache> = OnceLock::new();

            let p = std::path::Path::new(fs_path);
            if p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("svg"))
            {
                let cache = SYMBOLIC_SVG_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
                {
                    let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(cached) = guard.get(p) {
                        return Ok(cached.as_ref().map(|b| Cow::Owned(b.to_vec())));
                    }
                }
                let loaded: Option<Arc<[u8]>> = std::fs::read(p).ok().map(Arc::from);
                let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
                if guard.len() >= MAX_SYMBOLIC_SVG_CACHE {
                    guard.clear();
                }
                guard.insert(p.to_path_buf(), loaded.clone());
                return Ok(loaded.map(|b| Cow::Owned(b.to_vec())));
            }
            return Ok(None);
        }
        if let Some(rest) = path.strip_prefix("stroke:") {
            if let Some((stroke_str, inner_path)) = rest.split_once(':') {
                if stroke_str
                    .parse::<f32>()
                    .is_ok_and(|v| v.is_finite() && v > 0.0 && v <= 4.0)
                {
                    if let Some(bytes) = load_builtin_svg(inner_path) {
                        if let Ok(text) = std::str::from_utf8(bytes) {
                            let rewritten = text.replace(
                                "stroke-width=\"1.15\"",
                                &format!("stroke-width=\"{stroke_str}\""),
                            );
                            return Ok(Some(Cow::Owned(rewritten.into_bytes())));
                        }
                        return Ok(Some(Cow::Borrowed(bytes)));
                    }
                }
            }
            return Ok(None);
        }
        Ok(load_builtin_svg(path).map(Cow::Borrowed))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut out: Vec<SharedString> = IconName::ALL
            .iter()
            .map(|name| name.path())
            .filter(|p| p.starts_with(path))
            .map(SharedString::from)
            .collect();
        out.extend(
            IconPart::ALL
                .iter()
                .map(|part| part.path())
                .filter(|p| p.starts_with(path))
                .map(SharedString::from),
        );
        Ok(out)
    }
}
