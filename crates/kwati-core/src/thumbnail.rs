//! Small pictures of image, SVG, and PDF files, drawn in place of their icon in the grid view.

use std::fs::{self, File};
use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use flate2::read::GzDecoder;
use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::Pdf;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::vello_cpu::peniko::ImageAlphaType;
use hayro::{PixmapSettings, RenderCache, RenderSettings};
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, RgbaImage};
use resvg::{tiny_skia, usvg};

use crate::properties::count_svg_nodes;
use crate::Settings;

/// Extensions a thumbnail can be built for: the raster formats `image` decodes with its default
/// features, SVG through `resvg`, the first page of a PDF through `hayro`, the primary embedded
/// icon of Windows PE binaries (`.exe`, `.dll`, `.scr`, `.mun`), and `.desktop` launcher icons.
pub const SUPPORTED_THUMBNAIL_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "bmp", "ico", "tif", "tiff", "tga", "qoi", "pnm", "svg",
    "pdf", "exe", "dll", "scr", "mun", "desktop",
];

/// Returns `true` when `path` has a `.exe` extension (ASCII case-insensitive).
pub fn is_exe_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
}

/// Returns `true` when `path` is a Windows PE format that may carry `RT_GROUP_ICON` resources
/// (`.exe`, `.dll`, `.scr`, or Windows 10/11 `.mun` resource containers).
pub fn is_pe_icon_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case("exe")
                || ext.eq_ignore_ascii_case("dll")
                || ext.eq_ignore_ascii_case("scr")
                || ext.eq_ignore_ascii_case("mun")
        })
}

/// Returns `true` when `path` has a `.desktop` extension (ASCII case-insensitive).
pub fn is_desktop_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("desktop"))
}

/// Returns `true` for file types whose embedded/referenced icon replaces the generic file icon
/// in every view mode (Grid, Details, and CompactList).
pub fn has_embedded_icon_path(path: &Path) -> bool {
    is_pe_icon_path(path) || is_desktop_path(path)
}

/// Decoding a hostile or huge raster (a "decompression bomb") stops at this allocation.
const MAX_DECODE_ALLOC: u64 = 96 * 1024 * 1024;
/// Maximum raster width or height accepted before decoding pixel buffers.
const MAX_DECODE_DIMENSION: u32 = 16_384;
/// Maximum SVG file size read into memory for thumbnailing or previewing.
const MAX_SVG_BYTES: u64 = 4 * 1024 * 1024;
/// Maximum SVG tree nodes tolerated before aborting CPU rasterization.
const MAX_SVG_NODES: usize = 10_000;
/// Maximum SVG filter primitives/chains tolerated before aborting CPU rasterization.
const MAX_SVG_FILTERS: usize = 32;
/// Maximum bytes of embedded images kept while parsing an SVG, counting each `<use>` of one.
const MAX_SVG_EMBEDDED_BYTES: u64 = 32 * 1024 * 1024;
/// Maximum bytes an SVG's XML entities may expand to.
const MAX_SVG_ENTITY_BYTES: u64 = 32 * 1024 * 1024;
const GZIP_MAGIC: &[u8] = &[0x1f, 0x8b];
/// Maximum bytes of layers, pattern tiles, and filter passes computed over a whole SVG, which
/// bounds the time.
const MAX_SVG_TOTAL_BITMAP_BYTES: f64 = 2.0 * 1024.0 * 1024.0 * 1024.0;
/// Hard safety cap on frame background image file bytes read into memory.
pub const MAX_FRAME_IMAGE_BYTES: u64 = 50 * 1024 * 1024;
/// Maximum width or height (in pixels) for the decoded frame background texture.
pub const FRAME_IMAGE_MAX_PX: u32 = 1024;
/// Gaussian blur sigma applied to the downscaled frame background image.
pub const FRAME_IMAGE_BLUR_SIGMA: f32 = 24.0;
/// Hard safety cap on PDF file bytes read into memory for page-1 thumbnailing.
const MAX_PDF_BYTES: u64 = 32 * 1024 * 1024;
/// Maximum PDF page-1 content stream size tolerated by the unoptimized CPU rasterizer.
const MAX_PDF_PAGE_STREAM_BYTES: usize = 4 * 1024 * 1024;
/// Maximum number of PE sections accepted when parsing `.rsrc` for `.exe` icons.
const MAX_PE_SECTIONS: usize = 96;
/// Maximum number of PE resource directory entries scanned while locating the primary icon.
const MAX_PE_RESOURCE_ENTRIES: usize = 1024;
/// Maximum number of entries accepted inside a single `RT_GROUP_ICON` resource.
const MAX_PE_GROUP_ICON_COUNT: usize = 64;
/// Hard safety cap on a single `RT_ICON` payload read from a PE executable.
const MAX_PE_ICON_BYTES: usize = 4 * 1024 * 1024;
/// Maximum UTF-16 code units read for a named PE resource directory entry.
const MAX_PE_NAME_LEN: usize = 256;
/// Hard safety cap on a `.desktop` file read into memory to resolve its `Icon=` key.
const MAX_DESKTOP_BYTES: u64 = 256 * 1024;
const PE_RT_ICON: u32 = 3;
const PE_RT_GROUP_ICON: u32 = 14;
const PE_NAME_OR_SUBDIR_FLAG: u32 = 0x8000_0000;
const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

/// Every supported extension, the default for `Settings::thumbnail_extensions`.
pub fn default_thumbnail_extensions() -> Vec<String> {
    SUPPORTED_THUMBNAIL_EXTENSIONS
        .iter()
        .map(|ext| (*ext).to_owned())
        .collect()
}

/// Normalizes extensions (trimmed, lower case, no leading dot, no duplicates, empty entries
/// dropped) and splits them into `(supported, unsupported)`, both in input order.
pub fn split_thumbnail_extensions<'a>(
    items: impl IntoIterator<Item = &'a str>,
) -> (Vec<String>, Vec<String>) {
    let mut supported = Vec::new();
    let mut unsupported = Vec::new();
    for item in items {
        let ext = item.trim().trim_start_matches('.').to_ascii_lowercase();
        if ext.is_empty() || supported.contains(&ext) || unsupported.contains(&ext) {
            continue;
        }
        if SUPPORTED_THUMBNAIL_EXTENSIONS.contains(&ext.as_str()) {
            supported.push(ext);
        } else {
            unsupported.push(ext);
        }
    }
    (supported, unsupported)
}

/// Parses a list typed by the user, separated by commas or whitespace (`"png, .JPG pdf"`).
/// Returns the unsupported entries as the error.
pub fn parse_thumbnail_extensions(raw: &str) -> Result<Vec<String>, Vec<String>> {
    let (supported, unsupported) =
        split_thumbnail_extensions(raw.split(|c: char| c == ',' || c.is_whitespace()));
    if unsupported.is_empty() {
        Ok(supported)
    } else {
        Err(unsupported)
    }
}

/// Whether the file at `path` should show a thumbnail under `settings`. A file of unknown size
/// never does, because the size limit could not be enforced before reading or downloading it.
/// Local PE icon files (`.exe`, `.dll`, `.scr`, `.mun`) bypass `thumbnail_max_file_size_mb`
/// because PE extraction seeks directly to `.rsrc` and bounds icon reads instead of reading the
/// whole binary; remote PE files keep the limit because they are downloaded in full first.
pub fn wants_thumbnail(
    settings: &Settings,
    path: &Path,
    size: Option<u64>,
    is_remote: bool,
) -> bool {
    if !settings.thumbnails_enabled || (is_remote && !settings.thumbnail_remote_enabled) {
        return false;
    }
    let max_bytes = u64::from(settings.thumbnail_max_file_size_mb) * 1024 * 1024;
    let size_ok = match size {
        Some(s) => (!is_remote && is_pe_icon_path(path)) || s <= max_bytes,
        None => false,
    };
    if !size_ok {
        return false;
    }
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            settings
                .thumbnail_extensions
                .iter()
                .any(|allowed| allowed.eq_ignore_ascii_case(ext))
        })
}

/// Renders the local file at `path` into an RGBA picture that fits in `max_px` × `max_px`,
/// keeping its aspect ratio. A PDF yields its first page on a white background.
pub fn generate_thumbnail(path: &Path, max_px: u32) -> io::Result<RgbaImage> {
    let max_px = max_px.max(1);
    let ext = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    // The decoders run on arbitrary files from disk or a server; a panic inside one of them
    // must cost a thumbnail, not the whole file manager.
    panic::catch_unwind(AssertUnwindSafe(|| match ext.as_str() {
        "svg" => svg_thumbnail(path, max_px),
        "pdf" => pdf_thumbnail(path, max_px),
        "exe" | "dll" | "scr" | "mun" => pe_icon_thumbnail(path, max_px),
        "desktop" => desktop_thumbnail(path, max_px),
        _ => raster_thumbnail(path, max_px),
    }))
    .unwrap_or_else(|_| Err(invalid_data("thumbnail decoder panicked")))
}

/// Decodes and downscales a local image or SVG for the preview pane inside `max_px` × `max_px`,
/// enforcing strict allocation/complexity bounds and without upscaling small raster images.
pub fn generate_preview_image(path: &Path, max_px: u32) -> io::Result<RgbaImage> {
    panic::catch_unwind(AssertUnwindSafe(|| decode_image_bounded(path, max_px)))
        .unwrap_or_else(|_| Err(invalid_data("preview image decoder panicked")))
}

/// Decodes, downscales to at most `max_px` × `max_px`, and blurs a local image or SVG for the
/// window frame background under strict byte, dimension, and allocation limits.
pub fn generate_frame_background(
    path: &Path,
    max_px: u32,
    blur_sigma: f32,
) -> io::Result<RgbaImage> {
    let meta = fs::metadata(path)?;
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "background image path is not a file",
        ));
    }
    if meta.len() > MAX_FRAME_IMAGE_BYTES {
        return Err(invalid_data("background image exceeds 50 MB limit"));
    }
    panic::catch_unwind(AssertUnwindSafe(|| {
        let rgba = decode_image_bounded(path, max_px)?;
        if !(blur_sigma.is_finite() && blur_sigma > 0.0) {
            return Ok(rgba);
        }
        Ok(blur_rgba(&rgba, blur_sigma))
    }))
    .unwrap_or_else(|_| Err(invalid_data("frame background decoder panicked")))
}

fn decode_image_bounded(path: &Path, max_px: u32) -> io::Result<RgbaImage> {
    let max_px = max_px.max(1);
    let ext = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match ext.as_str() {
        "svg" => svg_thumbnail(path, max_px),
        _ => raster_image_bounded(path, max_px, false),
    }
}

fn blur_rgba(rgba: &RgbaImage, sigma: f32) -> RgbaImage {
    let has_transparency = rgba.pixels().any(|p| p.0[3] < 255);
    if !has_transparency {
        return image::imageops::fast_blur(rgba, sigma);
    }
    // `fast_blur` requires premultiplied alpha when alpha varies so transparent borders
    // do not bleed black/arbitrary RGB values into opaque regions.
    let mut premul = rgba.clone();
    for pixel in premul.pixels_mut() {
        let a = f32::from(pixel.0[3]) / 255.0;
        pixel.0[0] = (f32::from(pixel.0[0]) * a).round() as u8;
        pixel.0[1] = (f32::from(pixel.0[1]) * a).round() as u8;
        pixel.0[2] = (f32::from(pixel.0[2]) * a).round() as u8;
    }
    let mut blurred = image::imageops::fast_blur(&premul, sigma);
    for pixel in blurred.pixels_mut() {
        let a = pixel.0[3];
        if a == 0 {
            pixel.0[0] = 0;
            pixel.0[1] = 0;
            pixel.0[2] = 0;
        } else if a < 255 {
            let inv = 255.0 / f32::from(a);
            pixel.0[0] = (f32::from(pixel.0[0]) * inv).round().clamp(0.0, 255.0) as u8;
            pixel.0[1] = (f32::from(pixel.0[1]) * inv).round().clamp(0.0, 255.0) as u8;
            pixel.0[2] = (f32::from(pixel.0[2]) * inv).round().clamp(0.0, 255.0) as u8;
        }
    }
    blurred
}

fn raster_thumbnail(path: &Path, max_px: u32) -> io::Result<RgbaImage> {
    raster_image_bounded(path, max_px, true)
}

fn raster_image_bounded(path: &Path, max_px: u32, allow_upscale: bool) -> io::Result<RgbaImage> {
    let mut reader = ImageReader::open(path)?.with_guessed_format()?;
    let mut limits = Limits::default();
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    limits.max_image_width = Some(MAX_DECODE_DIMENSION);
    limits.max_image_height = Some(MAX_DECODE_DIMENSION);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(invalid_data)?;
    let orientation = decoder.orientation().map_err(invalid_data)?;
    let mut image = DynamicImage::from_decoder(decoder).map_err(invalid_data)?;
    image.apply_orientation(orientation);
    if !allow_upscale && image.width() <= max_px && image.height() <= max_px {
        return Ok(image.into_rgba8());
    }
    Ok(image.thumbnail(max_px, max_px).into_rgba8())
}

/// Parses an untrusted SVG. By default usvg reads any file an `<image>` points to; only embedded
/// `data:` images are resolved here.
pub(crate) fn parse_untrusted_svg(data: &[u8]) -> io::Result<usvg::Tree> {
    let mut inflated = Vec::new();
    let data = if data.starts_with(GZIP_MAGIC) {
        // usvg would inflate it without a limit.
        GzDecoder::new(data)
            .take(MAX_SVG_BYTES + 1)
            .read_to_end(&mut inflated)?;
        if inflated.len() as u64 > MAX_SVG_BYTES {
            return Err(invalid_data("SVG too large"));
        }
        inflated.as_slice()
    } else {
        data
    };
    check_svg_entities(data)?;
    let text = std::str::from_utf8(data).map_err(invalid_data)?;

    let resolve_data = usvg::ImageHrefResolver::default_data_resolver();
    let embedded = Mutex::new((0u64, 0usize));
    let options = usvg::Options {
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: Box::new(move |mime, data, options| {
                if data.starts_with(GZIP_MAGIC) || check_svg_entities(&data).is_err() {
                    return None;
                }
                let mut embedded = embedded.lock().ok()?;
                let (bytes, nodes) = &mut *embedded;
                *bytes += data.len() as u64;
                let image = (*bytes <= MAX_SVG_EMBEDDED_BYTES)
                    .then(|| resolve_data(mime, data, options))
                    .flatten();
                if let Some(usvg::ImageKind::SVG(tree)) = &image {
                    *nodes += count_svg_nodes(tree.root()).0;
                }
                if *bytes > MAX_SVG_EMBEDDED_BYTES || *nodes > MAX_SVG_NODES {
                    // usvg copies an image again for each `<use>` and offers no way to stop it.
                    // Unlike `panic!`, this does not run the panic hook.
                    panic::resume_unwind(Box::new("SVG embeds too much data"));
                }
                image
            }),
            resolve_string: Box::new(|_, _| None),
        },
        ..Default::default()
    };
    panic::catch_unwind(AssertUnwindSafe(|| usvg::Tree::from_str(text, &options)))
        .map_err(|_| invalid_data("SVG embeds too much data"))?
        .map_err(invalid_data)
}

/// The XML parser copies an entity's text for each reference to it, without a limit on the total.
fn check_svg_entities(data: &[u8]) -> io::Result<()> {
    const DECLARATION: &[u8] = b"<!ENTITY";
    let mut longest = 0;
    for (start, _) in data
        .windows(DECLARATION.len())
        .enumerate()
        .filter(|(_, window)| *window == DECLARATION)
    {
        let rest = &data[start..];
        let Some(open) = rest.iter().position(|b| matches!(b, b'"' | b'\'')) else {
            continue;
        };
        let value = rest[open + 1..].split(|&b| b == rest[open]).next();
        let value = value.unwrap_or_default();
        // Nested references multiply; real files only name XML namespaces.
        if value.contains(&b'&') {
            return Err(invalid_data("SVG entities refer to other entities"));
        }
        longest = longest.max(value.len() as u64);
    }
    let references = data.iter().filter(|&&byte| byte == b'&').count() as u64;
    if longest.saturating_mul(references) > MAX_SVG_ENTITY_BYTES {
        return Err(invalid_data("SVG entities expand too much"));
    }
    Ok(())
}

/// Where resvg is drawing: the transform so far, the bitmap being drawn on, and the canvas whose
/// size limits the layers.
#[derive(Clone, Copy)]
struct SvgScope {
    transform: tiny_skia::Transform,
    target: (f32, f32),
    canvas: (f32, f32),
}

/// The work resvg needs to draw an SVG, found by following the same steps without drawing.
///
/// resvg allocates a bitmap for each layer and pattern tile, of a size the file chooses, and a
/// failed allocation aborts the process. It also draws a shared pattern, mask or clip path, and
/// decodes the images in it, again for each element that uses it, so each use counts.
struct SvgCost {
    nodes: usize,
    filters: usize,
    decoded_bytes: u64,
    live_bitmap_bytes: f64,
    total_bitmap_bytes: f64,
    max_live_bitmap_bytes: f64,
}

impl SvgCost {
    fn check(
        tree: &usvg::Tree,
        transform: tiny_skia::Transform,
        width: u32,
        height: u32,
    ) -> io::Result<()> {
        let canvas = (width as f32, height as f32);
        let mut cost = Self {
            nodes: 0,
            filters: 0,
            decoded_bytes: 0,
            live_bitmap_bytes: 0.0,
            total_bitmap_bytes: 0.0,
            // Large frame backgrounds need room for a few full-size layers.
            max_live_bitmap_bytes: (16.0 * bitmap_bytes(canvas)).max(MAX_DECODE_ALLOC as f64),
        };
        let scope = SvgScope {
            transform,
            target: canvas,
            canvas,
        };
        cost.add_children(tree.root(), scope)
    }

    fn add_group(&mut self, group: &usvg::Group, mut scope: SvgScope) -> io::Result<()> {
        self.add_node()?;
        scope.transform = scope.transform.pre_concat(group.transform());
        if !group.should_isolate() {
            return self.add_children(group, scope);
        }
        let Some(bounds) = group.layer_bounding_box().transform(scope.transform) else {
            return Ok(()); // resvg does not draw it either
        };
        // resvg adds 2 px on each side and cuts layers to 5 times the canvas.
        scope.target = (
            (bounds.width().ceil() + 4.0).min(scope.canvas.0 * 5.0),
            (bounds.height().ceil() + 4.0).min(scope.canvas.1 * 5.0),
        );

        self.filters = self.filters.saturating_add(group.filters().len());
        if self.filters > MAX_SVG_FILTERS {
            return Err(invalid_data("SVG has too many filters"));
        }

        let clips = clip_chain(group.clip_path());
        let masks = std::iter::successors(group.mask(), |mask| mask.mask());
        let bitmaps = 1 + clips.clone().count() + masks.clone().count();
        let bytes = bitmaps as f64 * bitmap_bytes(scope.target);
        self.with_bitmap(bytes, |cost| {
            for filter in group.filters() {
                cost.add_filter(filter, scope)?;
            }
            for clip in clips {
                cost.add_clip_children(clip.root(), scope.target)?;
            }
            for mask in masks {
                cost.add_group(mask.root(), scope)?;
            }
            cost.add_children(group, scope)
        })
    }

    fn add_filter(&mut self, filter: &usvg::filter::Filter, scope: SvgScope) -> io::Result<()> {
        // Unlike a layer, the region is not cut to the canvas.
        let Some(region) = filter.rect().transform(scope.transform) else {
            return Ok(());
        };
        let target = (region.width().ceil() + 1.0, region.height().ceil() + 1.0);
        // An input taken from the layer keeps the layer's size.
        let bytes = bitmap_bytes(target).max(bitmap_bytes(scope.target));
        // resvg keeps the result of every primitive, and needs up to two more bitmaps for one.
        let results = filter.primitives().len() + 2;
        let (sx, sy) = scope.transform.get_scale();
        self.with_bitmap(results as f64 * bytes, |cost| {
            for primitive in filter.primitives() {
                // How many times each pixel is computed.
                let passes = match primitive.kind() {
                    usvg::filter::Kind::Image(image) => {
                        let content = SvgScope {
                            transform: tiny_skia::Transform::from_scale(sx, sy),
                            target,
                            canvas: target,
                        };
                        cost.add_children(image.root(), content)?;
                        1.0
                    }
                    usvg::filter::Kind::Merge(merge) => merge.inputs().len() as f64,
                    // Noise takes far longer than copying a pixel.
                    usvg::filter::Kind::Turbulence(noise) => 8.0 * f64::from(noise.num_octaves()),
                    usvg::filter::Kind::ConvolveMatrix(convolve) => {
                        f64::from(convolve.matrix().columns()) * f64::from(convolve.matrix().rows())
                    }
                    usvg::filter::Kind::Morphology(shape) => {
                        let window = |radius: f32, scale: f32, side: f32| {
                            f64::from(((radius * scale).ceil() * 2.0).clamp(1.0, side.max(1.0)))
                        };
                        window(shape.radius_x().get(), sx, target.0)
                            * window(shape.radius_y().get(), sy, target.1)
                    }
                    // The rest take a constant time per pixel.
                    _ => 1.0,
                };
                cost.spend(passes * bytes)?;
            }
            Ok(())
        })
    }

    /// Clip paths are drawn differently: only a group that is itself clipped gets a bitmap, as
    /// large as the one it is drawn on.
    fn add_clip_children(&mut self, group: &usvg::Group, target: (f32, f32)) -> io::Result<()> {
        for child in group.children() {
            self.add_node()?;
            match child {
                usvg::Node::Group(subgroup) => {
                    let clips = clip_chain(subgroup.clip_path());
                    let bitmaps = match clips.clone().count() {
                        0 => 0,
                        clips => 1 + clips,
                    };
                    self.with_bitmap(bitmaps as f64 * bitmap_bytes(target), |cost| {
                        for clip in clips {
                            cost.add_clip_children(clip.root(), target)?;
                        }
                        cost.add_clip_children(subgroup, target)
                    })?;
                }
                usvg::Node::Text(text) => self.add_clip_children(text.flattened(), target)?,
                usvg::Node::Path(_) | usvg::Node::Image(_) => {}
            }
        }
        Ok(())
    }

    fn add_children(&mut self, group: &usvg::Group, scope: SvgScope) -> io::Result<()> {
        for child in group.children() {
            match child {
                usvg::Node::Group(subgroup) => self.add_group(subgroup, scope)?,
                usvg::Node::Text(text) => self.add_group(text.flattened(), scope)?,
                usvg::Node::Image(image) => self.add_image(image.kind(), scope)?,
                usvg::Node::Path(path) => {
                    self.add_node()?;
                    let fill = path.fill().map(|fill| fill.paint());
                    let stroke = path.stroke().map(|stroke| stroke.paint());
                    for paint in [fill, stroke].into_iter().flatten() {
                        if let usvg::Paint::Pattern(pattern) = paint {
                            self.add_pattern(pattern, scope)?;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn add_pattern(&mut self, pattern: &usvg::Pattern, scope: SvgScope) -> io::Result<()> {
        let (sx, sy) = scope.transform.pre_concat(pattern.transform()).get_scale();
        let rect = pattern.rect();
        let tile = SvgScope {
            transform: tiny_skia::Transform::from_scale(sx, sy),
            target: ((rect.width() * sx).round(), (rect.height() * sy).round()),
            canvas: scope.canvas,
        };
        self.with_bitmap(bitmap_bytes(tile.target), |cost| {
            cost.add_children(pattern.root(), tile)
        })
    }

    fn add_node(&mut self) -> io::Result<()> {
        self.nodes += 1;
        if self.nodes > MAX_SVG_NODES {
            return Err(invalid_data("SVG has too many nodes"));
        }
        Ok(())
    }

    fn spend(&mut self, bytes: f64) -> io::Result<()> {
        self.total_bitmap_bytes += bytes;
        // The sum is NaN if any size was.
        if self.total_bitmap_bytes.is_nan() || self.total_bitmap_bytes > MAX_SVG_TOTAL_BITMAP_BYTES
        {
            return Err(invalid_data("SVG takes too long to draw"));
        }
        Ok(())
    }

    fn with_bitmap(
        &mut self,
        bytes: f64,
        contents: impl FnOnce(&mut Self) -> io::Result<()>,
    ) -> io::Result<()> {
        self.spend(bytes)?;
        self.live_bitmap_bytes += bytes;
        if self.live_bitmap_bytes > self.max_live_bitmap_bytes {
            return Err(invalid_data("SVG needs too much memory"));
        }
        contents(self)?;
        self.live_bitmap_bytes -= bytes;
        Ok(())
    }

    fn add_image(&mut self, image: &usvg::ImageKind, scope: SvgScope) -> io::Result<()> {
        use usvg::ImageKind::{GIF, JPEG, PNG, SVG, WEBP};
        self.add_node()?;
        let (width, height) = match image {
            SVG(tree) => {
                let nested = SvgScope {
                    canvas: scope.target,
                    ..scope
                };
                return self.with_bitmap(bitmap_bytes(scope.target), |cost| {
                    cost.add_children(tree.root(), nested)
                });
            }
            // resvg allocates the first frame, which may be larger than the size in the header.
            GIF(data) => {
                let mut decoder = gif::DecodeOptions::new()
                    .read_info(data.as_slice())
                    .map_err(invalid_data)?;
                let frame = decoder.next_frame_info().map_err(invalid_data)?;
                frame.map_or((0, 0), |f| (f.width.into(), f.height.into()))
            }
            JPEG(data) | PNG(data) | WEBP(data) => ImageReader::new(Cursor::new(data.as_slice()))
                .with_guessed_format()?
                .into_dimensions()
                .map_err(invalid_data)?,
        };
        self.decoded_bytes = self
            .decoded_bytes
            .saturating_add(u64::from(width) * u64::from(height) * 4);
        if width.max(height) > MAX_DECODE_DIMENSION || self.decoded_bytes > MAX_DECODE_ALLOC {
            return Err(invalid_data("SVG has too much embedded image data"));
        }
        Ok(())
    }
}

fn clip_chain(clip: Option<&usvg::ClipPath>) -> impl Iterator<Item = &usvg::ClipPath> + Clone + '_ {
    std::iter::successors(clip, |clip| clip.clip_path())
}

fn bitmap_bytes((width, height): (f32, f32)) -> f64 {
    f64::from(width) * f64::from(height) * 4.0
}

fn svg_thumbnail(path: &Path, max_px: u32) -> io::Result<RgbaImage> {
    let len = fs::metadata(path)?.len();
    if len > MAX_SVG_BYTES {
        return Err(invalid_data("SVG too large"));
    }
    let data = fs::read(path)?;
    let tree = parse_untrusted_svg(&data)?;
    let size = tree.size();
    if !(size.width().is_finite()
        && size.height().is_finite()
        && size.width() > 0.0
        && size.height() > 0.0)
    {
        return Err(invalid_data("SVG has invalid dimensions"));
    }

    let scale = max_px as f32 / size.width().max(size.height());
    let width = ((size.width() * scale).round() as u32).clamp(1, max_px);
    let height = ((size.height() * scale).round() as u32).clamp(1, max_px);
    let transform = tiny_skia::Transform::from_scale(scale, scale);
    SvgCost::check(&tree, transform, width, height)?;
    let mut pixmap =
        tiny_skia::Pixmap::new(width, height).ok_or_else(|| invalid_data("empty SVG canvas"))?;
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    let rgba = pixmap
        .pixels()
        .iter()
        .flat_map(|pixel| {
            let c = pixel.demultiply();
            [c.red(), c.green(), c.blue(), c.alpha()]
        })
        .collect();
    RgbaImage::from_raw(width, height, rgba).ok_or_else(|| invalid_data("SVG buffer size"))
}

fn pdf_thumbnail(path: &Path, max_px: u32) -> io::Result<RgbaImage> {
    let len = fs::metadata(path)?.len();
    if len > MAX_PDF_BYTES {
        return Err(invalid_data("PDF too large"));
    }
    let pdf = Pdf::new(fs::read(path)?).map_err(|err| invalid_data(format!("{err:?}")))?;
    let page = pdf
        .pages()
        .first()
        .ok_or_else(|| invalid_data("PDF has no pages"))?;
    let (width, height) = page.render_dimensions();
    if !(width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0) {
        return Err(invalid_data("PDF page has no area"));
    }
    if page
        .page_stream()
        .is_some_and(|stream| stream.len() > MAX_PDF_PAGE_STREAM_BYTES)
    {
        return Err(invalid_data("PDF page content stream too complex"));
    }
    let scale = max_px as f32 / width.max(height);
    let pixmap = hayro::render(
        page,
        &RenderCache::new(),
        &InterpreterSettings::default(),
        &RenderSettings::default(),
        &PixmapSettings {
            x_scale: scale,
            y_scale: scale,
            bg_color: WHITE,
        },
    );
    let (width, height) = (u32::from(pixmap.width()), u32::from(pixmap.height()));
    RgbaImage::from_raw(width, height, pixmap.take_rgba8(ImageAlphaType::Alpha))
        .ok_or_else(|| invalid_data("PDF buffer size"))
}

fn invalid_data(err: impl ToString) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, err.to_string())
}

#[derive(Clone, Copy)]
struct PeSection {
    virtual_address: u32,
    size_of_raw_data: u32,
    pointer_to_raw_data: u32,
}

#[derive(Clone, Copy)]
struct GroupIconEntry {
    width: u8,
    height: u8,
    color_count: u8,
    planes: u16,
    bit_count: u16,
    icon_id: u16,
}

impl GroupIconEntry {
    fn side(self) -> u32 {
        let w = if self.width == 0 {
            256
        } else {
            u32::from(self.width)
        };
        let h = if self.height == 0 {
            256
        } else {
            u32::from(self.height)
        };
        w.max(h)
    }
}

fn read_u16_le(bytes: &[u8], off: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        bytes.get(off..off + 2)?.try_into().ok()?,
    ))
}

fn read_u32_le(bytes: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        bytes.get(off..off + 4)?.try_into().ok()?,
    ))
}

fn read_at_exact(file: &mut File, file_len: u64, offset: u64, buf: &mut [u8]) -> io::Result<()> {
    let end = offset
        .checked_add(buf.len() as u64)
        .ok_or_else(|| invalid_data("PE offset overflow"))?;
    if end > file_len {
        return Err(invalid_data("PE read past EOF"));
    }
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(buf)
}

fn find_rva_to_file_offset(
    sections: &[PeSection],
    rva: u32,
    len: u64,
    file_len: u64,
) -> Option<u64> {
    sections.iter().find_map(|section| {
        let delta = rva.checked_sub(section.virtual_address)?;
        let raw_size = u64::from(section.size_of_raw_data);
        let end_in_section = u64::from(delta).checked_add(len)?;
        if end_in_section <= raw_size {
            let file_off = u64::from(section.pointer_to_raw_data).checked_add(u64::from(delta))?;
            if file_off.checked_add(len)? <= file_len {
                return Some(file_off);
            }
        }
        None
    })
}

fn read_pe_dir_entries(
    file: &mut File,
    file_len: u64,
    rsrc_base: u64,
    dir_rel: u32,
    budget: &mut usize,
) -> io::Result<Vec<(u32, u32)>> {
    let dir_off = rsrc_base
        .checked_add(u64::from(dir_rel))
        .ok_or_else(|| invalid_data("PE resource dir overflow"))?;
    let mut header = [0u8; 16];
    read_at_exact(file, file_len, dir_off, &mut header)?;
    let named = read_u16_le(&header, 12).unwrap_or(0) as usize;
    let ids = read_u16_le(&header, 14).unwrap_or(0) as usize;
    let count = named
        .checked_add(ids)
        .ok_or_else(|| invalid_data("PE resource entry count overflow"))?;
    if count > *budget {
        return Err(invalid_data("PE resource table too complex"));
    }
    *budget -= count;
    let mut raw = vec![0u8; count * 8];
    read_at_exact(file, file_len, dir_off + 16, &mut raw)?;
    let mut entries = Vec::with_capacity(count);
    for i in 0..count {
        let name_or_id = read_u32_le(&raw, i * 8).unwrap_or(0);
        let data_or_subdir = read_u32_le(&raw, i * 8 + 4).unwrap_or(0);
        entries.push((name_or_id, data_or_subdir));
    }
    Ok(entries)
}

fn read_pe_data_entry(
    file: &mut File,
    file_len: u64,
    rsrc_base: u64,
    entry_rel: u32,
) -> io::Result<(u32, u32)> {
    let off = rsrc_base
        .checked_add(u64::from(entry_rel))
        .ok_or_else(|| invalid_data("PE data entry overflow"))?;
    let mut raw = [0u8; 16];
    read_at_exact(file, file_len, off, &mut raw)?;
    let data_rva = read_u32_le(&raw, 0).ok_or_else(|| invalid_data("PE data RVA missing"))?;
    let data_size = read_u32_le(&raw, 4).ok_or_else(|| invalid_data("PE data size missing"))?;
    Ok((data_rva, data_size))
}

fn find_first_leaf(
    file: &mut File,
    file_len: u64,
    rsrc_base: u64,
    entry_val: u32,
    preferred_lang: Option<u32>,
    budget: &mut usize,
) -> io::Result<(u32, u32, Option<u32>)> {
    const SUBDIR_FLAG: u32 = 0x8000_0000;
    if entry_val & SUBDIR_FLAG == 0 {
        let (rva, size) = read_pe_data_entry(file, file_len, rsrc_base, entry_val)?;
        return Ok((rva, size, None));
    }
    let langs = read_pe_dir_entries(file, file_len, rsrc_base, entry_val & !SUBDIR_FLAG, budget)?;
    let chosen = preferred_lang
        .and_then(|lang| langs.iter().find(|(id, _)| *id == lang))
        .or_else(|| langs.first())
        .ok_or_else(|| invalid_data("PE resource has no language entry"))?;
    if chosen.1 & SUBDIR_FLAG != 0 {
        return Err(invalid_data("PE resource nesting too deep"));
    }
    let (rva, size) = read_pe_data_entry(file, file_len, rsrc_base, chosen.1)?;
    Ok((rva, size, Some(chosen.0)))
}

fn decode_pe_icon_payload(entry: GroupIconEntry, payload: &[u8]) -> io::Result<DynamicImage> {
    let mut limits = Limits::default();
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    limits.max_image_width = Some(MAX_DECODE_DIMENSION);
    limits.max_image_height = Some(MAX_DECODE_DIMENSION);

    if payload.starts_with(PNG_MAGIC) {
        let mut reader = ImageReader::with_format(Cursor::new(payload), ImageFormat::Png);
        reader.limits(limits);
        return reader.decode().map_err(invalid_data);
    }

    // Wrap classic DIB/BMP RT_ICON data in a single-entry ICO container so `image`'s ICO decoder
    // handles XOR/AND masks and 32bpp alpha uniformly.
    let payload_len =
        u32::try_from(payload.len()).map_err(|_| invalid_data("PE icon payload too large"))?;
    let mut ico = Vec::with_capacity(22 + payload.len());
    ico.extend_from_slice(&0u16.to_le_bytes()); // reserved
    ico.extend_from_slice(&1u16.to_le_bytes()); // type = icon
    ico.extend_from_slice(&1u16.to_le_bytes()); // count = 1
    ico.push(entry.width);
    ico.push(entry.height);
    ico.push(entry.color_count);
    ico.push(0); // reserved
    ico.extend_from_slice(&entry.planes.to_le_bytes());
    ico.extend_from_slice(&entry.bit_count.to_le_bytes());
    ico.extend_from_slice(&payload_len.to_le_bytes());
    ico.extend_from_slice(&22u32.to_le_bytes()); // image offset
    ico.extend_from_slice(payload);

    let mut reader = ImageReader::with_format(Cursor::new(ico), ImageFormat::Ico);
    reader.limits(limits);
    reader.decode().map_err(invalid_data)
}

fn read_pe_resource_name(
    file: &mut File,
    file_len: u64,
    rsrc_base: u64,
    name_or_id: u32,
) -> Option<String> {
    if name_or_id & PE_NAME_OR_SUBDIR_FLAG == 0 {
        return None;
    }
    let off = rsrc_base.checked_add(u64::from(name_or_id & !PE_NAME_OR_SUBDIR_FLAG))?;
    let mut len_buf = [0u8; 2];
    read_at_exact(file, file_len, off, &mut len_buf).ok()?;
    let unit_count = u16::from_le_bytes(len_buf) as usize;
    if unit_count == 0 || unit_count > MAX_PE_NAME_LEN {
        return Some(String::new());
    }
    let mut raw = vec![0u8; unit_count * 2];
    read_at_exact(file, file_len, off + 2, &mut raw).ok()?;
    let units: Vec<u16> = raw
        .as_chunks::<2>()
        .0
        .iter()
        .map(|chunk| u16::from_le_bytes(*chunk))
        .collect();
    Some(String::from_utf16_lossy(&units).to_lowercase())
}

fn pe_icon_thumbnail(path: &Path, max_px: u32) -> io::Result<RgbaImage> {
    let mut file = File::open(path)?;
    let file_len = file.metadata()?.len();
    if file_len < 64 {
        return Err(invalid_data("not a PE executable"));
    }

    let mut dos = [0u8; 64];
    read_at_exact(&mut file, file_len, 0, &mut dos)?;
    if &dos[0..2] != b"MZ" {
        return Err(invalid_data("missing MZ signature"));
    }
    let pe_off =
        u64::from(read_u32_le(&dos, 0x3c).ok_or_else(|| invalid_data("missing PE offset"))?);

    let mut coff = [0u8; 24];
    read_at_exact(&mut file, file_len, pe_off, &mut coff)?;
    if &coff[0..4] != b"PE\0\0" {
        return Err(invalid_data("missing PE signature"));
    }
    let num_sections = read_u16_le(&coff, 6).unwrap_or(0) as usize;
    let opt_size = read_u16_le(&coff, 20).unwrap_or(0) as usize;
    if num_sections == 0 || num_sections > MAX_PE_SECTIONS || opt_size < 104 {
        return Err(invalid_data("unsupported PE header layout"));
    }

    let mut opt = vec![0u8; opt_size];
    read_at_exact(&mut file, file_len, pe_off + 24, &mut opt)?;
    let opt_magic = read_u16_le(&opt, 0).unwrap_or(0);
    let (num_dirs_off, data_dirs_off) = match opt_magic {
        0x10b => (92, 96),   // PE32
        0x20b => (108, 112), // PE32+
        _ => return Err(invalid_data("unsupported PE optional header magic")),
    };
    let num_dirs = read_u32_le(&opt, num_dirs_off).unwrap_or(0);
    if num_dirs <= 2 {
        return Err(invalid_data("PE has no resource directory"));
    }
    let rsrc_dir_off = data_dirs_off + 2 * 8;
    let rsrc_rva = read_u32_le(&opt, rsrc_dir_off).unwrap_or(0);
    let rsrc_size = read_u32_le(&opt, rsrc_dir_off + 4).unwrap_or(0);
    if rsrc_rva == 0 || rsrc_size == 0 {
        return Err(invalid_data("PE resource directory is empty"));
    }

    let sec_table_off = pe_off
        .checked_add(24)
        .and_then(|o| o.checked_add(opt_size as u64))
        .ok_or_else(|| invalid_data("PE section table overflow"))?;
    let mut sec_raw = vec![0u8; num_sections * 40];
    read_at_exact(&mut file, file_len, sec_table_off, &mut sec_raw)?;
    let mut sections = Vec::with_capacity(num_sections);
    for i in 0..num_sections {
        let base = i * 40;
        sections.push(PeSection {
            virtual_address: read_u32_le(&sec_raw, base + 12).unwrap_or(0),
            size_of_raw_data: read_u32_le(&sec_raw, base + 16).unwrap_or(0),
            pointer_to_raw_data: read_u32_le(&sec_raw, base + 20).unwrap_or(0),
        });
    }

    let rsrc_base = find_rva_to_file_offset(&sections, rsrc_rva, 16, file_len)
        .ok_or_else(|| invalid_data("PE resource section not mapped"))?;

    let mut budget = MAX_PE_RESOURCE_ENTRIES;
    let root_entries = read_pe_dir_entries(&mut file, file_len, rsrc_base, 0, &mut budget)?;
    const SUBDIR_FLAG: u32 = 0x8000_0000;

    let group_dir_entry = root_entries
        .iter()
        .find(|(id, val)| *id == PE_RT_GROUP_ICON && (*val & SUBDIR_FLAG) != 0)
        .ok_or_else(|| invalid_data("PE has no RT_GROUP_ICON"))?;
    let icon_dir_entry = root_entries
        .iter()
        .find(|(id, val)| *id == PE_RT_ICON && (*val & SUBDIR_FLAG) != 0)
        .ok_or_else(|| invalid_data("PE has no RT_ICON"))?;

    let mut groups = read_pe_dir_entries(
        &mut file,
        file_len,
        rsrc_base,
        group_dir_entry.1 & !SUBDIR_FLAG,
        &mut budget,
    )?;
    if groups.is_empty() {
        return Err(invalid_data("PE RT_GROUP_ICON is empty"));
    }
    // Windows picks named RT_GROUP_ICON entries (alphabetically, case-insensitive) before
    // numeric IDs (ascending), regardless of physical order in non-standard PE files.
    let mut keyed_groups: Vec<(Option<String>, u32, u32)> = groups
        .drain(..)
        .map(|(id, val)| {
            let name = read_pe_resource_name(&mut file, file_len, rsrc_base, id);
            (name, id, val)
        })
        .collect();
    keyed_groups.sort_by(
        |(name_a, id_a, _), (name_b, id_b, _)| match (name_a, name_b) {
            (Some(a), Some(b)) => a.cmp(b),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => id_a.cmp(id_b),
        },
    );

    let icons = read_pe_dir_entries(
        &mut file,
        file_len,
        rsrc_base,
        icon_dir_entry.1 & !SUBDIR_FLAG,
        &mut budget,
    )?;
    let mut last_err = invalid_data("no decodable PE icon entry");
    for (_, _, group_val) in keyed_groups {
        let Ok((group_rva, group_size, group_lang)) =
            find_first_leaf(&mut file, file_len, rsrc_base, group_val, None, &mut budget)
        else {
            last_err = invalid_data("PE RT_GROUP_ICON leaf missing");
            continue;
        };
        if !(6..=6 + MAX_PE_GROUP_ICON_COUNT * 14).contains(&(group_size as usize)) {
            last_err = invalid_data("invalid PE GRPICONDIR size");
            continue;
        }
        let Some(group_off) =
            find_rva_to_file_offset(&sections, group_rva, u64::from(group_size), file_len)
        else {
            last_err = invalid_data("PE GRPICONDIR not mapped");
            continue;
        };
        let mut group_raw = vec![0u8; group_size as usize];
        if read_at_exact(&mut file, file_len, group_off, &mut group_raw).is_err() {
            last_err = invalid_data("PE GRPICONDIR read failed");
            continue;
        }
        if read_u16_le(&group_raw, 0) != Some(0) || read_u16_le(&group_raw, 2) != Some(1) {
            last_err = invalid_data("invalid PE GRPICONDIR header");
            continue;
        }
        let icon_count = read_u16_le(&group_raw, 4).unwrap_or(0) as usize;
        if icon_count == 0
            || icon_count > MAX_PE_GROUP_ICON_COUNT
            || group_raw.len() < 6 + icon_count * 14
        {
            last_err = invalid_data("invalid PE GRPICONDIR entry count");
            continue;
        }

        let mut candidates = Vec::with_capacity(icon_count);
        for i in 0..icon_count {
            let base = 6 + i * 14;
            candidates.push(GroupIconEntry {
                width: group_raw[base],
                height: group_raw[base + 1],
                color_count: group_raw[base + 2],
                planes: read_u16_le(&group_raw, base + 4).unwrap_or(1),
                bit_count: read_u16_le(&group_raw, base + 6).unwrap_or(32),
                icon_id: read_u16_le(&group_raw, base + 12).unwrap_or(0),
            });
        }
        // Prefer the smallest image that is at least `max_px`, otherwise the largest available;
        // break ties by highest bit depth so 32bpp beats 8bpp/4bpp.
        candidates.sort_by_key(|entry| {
            let side = entry.side();
            let tier = if side >= max_px { 0u8 } else { 1u8 };
            let dist = side.abs_diff(max_px);
            (tier, dist, std::cmp::Reverse(entry.bit_count))
        });

        for candidate in candidates {
            let Some((_, icon_val)) = icons
                .iter()
                .find(|(id, _)| *id == u32::from(candidate.icon_id))
            else {
                continue;
            };
            let Ok((icon_rva, icon_size, _)) = find_first_leaf(
                &mut file,
                file_len,
                rsrc_base,
                *icon_val,
                group_lang,
                &mut budget,
            ) else {
                continue;
            };
            let icon_len = icon_size as usize;
            if icon_len == 0 || icon_len > MAX_PE_ICON_BYTES {
                continue;
            }
            let Some(icon_off) =
                find_rva_to_file_offset(&sections, icon_rva, u64::from(icon_size), file_len)
            else {
                continue;
            };
            let mut payload = vec![0u8; icon_len];
            if read_at_exact(&mut file, file_len, icon_off, &mut payload).is_err() {
                continue;
            }
            match decode_pe_icon_payload(candidate, &payload) {
                Ok(image) => return Ok(image.thumbnail(max_px, max_px).into_rgba8()),
                Err(err) => last_err = err,
            }
        }
    }
    Err(last_err)
}

fn parse_desktop_icon_value(contents: &str) -> Option<String> {
    let mut in_desktop_entry = false;
    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(section) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            if in_desktop_entry {
                break;
            }
            in_desktop_entry = section.trim() == "Desktop Entry";
            continue;
        }
        if !in_desktop_entry {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            if key.trim() == "Icon" {
                let value = value.trim();
                if !value.is_empty() {
                    return Some(value.to_owned());
                }
            }
        }
    }
    None
}

fn decode_resolved_icon_file(path: &Path, max_px: u32) -> io::Result<RgbaImage> {
    let ext = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match ext.as_str() {
        "svg" => svg_thumbnail(path, max_px),
        // Refuse recursive `.desktop` or unrelated non-image targets.
        "desktop" | "exe" | "dll" | "scr" | "mun" | "pdf" => {
            Err(invalid_data("unsupported desktop icon target"))
        }
        _ => raster_thumbnail(path, max_px),
    }
}

#[cfg(target_os = "linux")]
fn lookup_desktop_icon_path(icon_name: &str, max_px: u32) -> Option<PathBuf> {
    let trimmed = icon_name
        .strip_suffix(".png")
        .or_else(|| icon_name.strip_suffix(".svg"))
        .or_else(|| icon_name.strip_suffix(".xpm"))
        .unwrap_or(icon_name);
    let size = max_px.clamp(16, 512) as u16;
    if let Some(theme) = freedesktop_icons::default_theme_gtk() {
        if let Some(path) = freedesktop_icons::lookup(trimmed)
            .with_size(size)
            .with_theme(&theme)
            .with_cache()
            .find()
            .filter(|p| p.is_file())
        {
            return Some(path);
        }
    }
    freedesktop_icons::lookup(trimmed)
        .with_size(size)
        .with_cache()
        .find()
        .filter(|p| p.is_file())
}

#[cfg(not(target_os = "linux"))]
fn lookup_desktop_icon_path(_icon_name: &str, _max_px: u32) -> Option<PathBuf> {
    None
}

fn desktop_thumbnail(path: &Path, max_px: u32) -> io::Result<RgbaImage> {
    let len = fs::metadata(path)?.len();
    if len > MAX_DESKTOP_BYTES {
        return Err(invalid_data("desktop entry too large"));
    }
    let contents = fs::read_to_string(path)?;
    let icon_value = parse_desktop_icon_value(&contents)
        .ok_or_else(|| invalid_data("desktop entry has no Icon"))?;
    generate_app_icon(&icon_value, max_px)
}

/// Resolves and safely decodes a `.desktop` `Icon=` value (absolute path or freedesktop theme
/// icon name) into a bounded `RgbaImage`.
pub fn generate_app_icon(icon_ref: &str, max_px: u32) -> io::Result<RgbaImage> {
    let trimmed = icon_ref.trim();
    if trimmed.is_empty() {
        return Err(invalid_data("desktop icon reference is empty"));
    }
    let clamped = max_px.clamp(16, 128);
    let candidate = Path::new(trimmed);
    if candidate.is_absolute() {
        return decode_resolved_icon_file(candidate, clamped);
    }
    let resolved = lookup_desktop_icon_path(trimmed, clamped)
        .ok_or_else(|| invalid_data("desktop icon not found in icon theme"))?;
    decode_resolved_icon_file(&resolved, clamped)
}
