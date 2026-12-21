//! Theme-aware, high-fidelity drag-preview rasterizer for native OS drag surfaces (e.g. Wayland `wl_shm`).
//!
//! Renders the exact same layout proportions, colors, cached thumbnails/folder piles, real SVG icons,
//! and pre-rasterized text bitmaps that the GPUI window uses internally, outputting premultiplied BGRA8888.

use resvg::tiny_skia::{
    self, Color, FillRule, FilterQuality, Paint, PathBuilder, Pixmap, PixmapPaint,
    PremultipliedColorU8, Rect, Stroke, Transform,
};
use resvg::usvg;

/// Margin around the card in logical pixels reserved for the soft drop shadow.
const SHADOW_PAD: f32 = 8.0;
const CARD_RADIUS: f32 = 8.0;
const BADGE_RADIUS: f32 = 4.0;
const BASE_STROKE_WIDTH: f32 = 1.15;

/// Premultiplied BGRA8888 bitmap ready for a Wayland `wl_shm` drag-icon surface.
#[derive(Clone, Debug)]
pub struct DragPreviewBitmap {
    pub width: u32,
    pub height: u32,
    pub offset_x: i32,
    pub offset_y: i32,
    pub scale_factor: u32,
    pub bgra_premul: Vec<u8>,
}

/// Coverage-alpha bitmap for a single shaped line of text (e.g. rasterized via GPUI's `TextSystem`).
#[derive(Clone, Debug)]
pub struct TextBitmap {
    pub width: u32,
    pub height: u32,
    pub alpha: Vec<u8>,
}

/// Borrowed BGRA8888 image slice (matches GPUI `RenderImage::as_bytes(0)`).
#[derive(Clone, Copy)]
pub struct ImageSlice<'a> {
    pub width: u32,
    pub height: u32,
    pub bgra: &'a [u8],
}

/// Active theme and folder-card colors in straight RGBA8888 order.
#[derive(Clone, Copy, Debug)]
pub struct DragPreviewTheme {
    pub surface_raised: [u8; 4],
    pub accent: [u8; 4],
    pub on_accent: [u8; 4],
    pub text: [u8; 4],
    pub text_muted: [u8; 4],
    pub shadow: [u8; 4],
    pub tab_fill: [u8; 4],
    pub back_fill: [u8; 4],
    pub back_border: [u8; 4],
    pub pocket_fill: [u8; 4],
    pub pocket_border: [u8; 4],
    pub pocket_highlight: [u8; 4],
    pub pill_bg: [u8; 4],
    pub pill_fg: [u8; 4],
}

/// Layout matching the active Kwatí view mode.
pub enum DragPreviewLayout<'a> {
    GridFolder {
        tile_w: f32,
        tile_h: f32,
        pile_image: Option<ImageSlice<'a>>,
        is_empty: bool,
        name: Option<TextBitmap>,
        count: Option<TextBitmap>,
        special_svg: Option<&'a [u8]>,
        extra_badge: Option<TextBitmap>,
        copy_badge: Option<TextBitmap>,
    },
    GridFile {
        tile_w: f32,
        tile_h: f32,
        icon_size: f32,
        thumbnail: Option<ImageSlice<'a>>,
        svg: Option<&'a [u8]>,
        icon_color: [u8; 4],
        line1: Option<TextBitmap>,
        line2: Option<TextBitmap>,
        extra_badge: Option<TextBitmap>,
        copy_badge: Option<TextBitmap>,
    },
    ListRow {
        row_height: f32,
        icon_size: f32,
        thumbnail: Option<ImageSlice<'a>>,
        svg: Option<&'a [u8]>,
        icon_color: [u8; 4],
        label: Option<TextBitmap>,
        copy_badge: Option<TextBitmap>,
    },
}

/// Renders `layout` into a premultiplied BGRA8888 drag preview bitmap at `scale_factor` (`1` or `2`+).
pub fn render_drag_preview(
    layout: DragPreviewLayout<'_>,
    theme: &DragPreviewTheme,
    scale_factor: u32,
) -> Option<DragPreviewBitmap> {
    let scale = scale_factor.clamp(1, 3) as f32;
    let inv_scale = 1.0 / scale;

    let (logical_w, logical_h, offset_x, offset_y) = match &layout {
        DragPreviewLayout::GridFolder { tile_w, tile_h, .. }
        | DragPreviewLayout::GridFile { tile_w, tile_h, .. } => {
            let lw = (*tile_w + SHADOW_PAD * 2.0).ceil().max(16.0);
            let lh = (*tile_h + SHADOW_PAD * 2.0).ceil().max(16.0);
            (
                lw,
                lh,
                -(lw * 0.5).round() as i32,
                -(lh * 0.5).round() as i32,
            )
        }
        DragPreviewLayout::ListRow {
            row_height,
            icon_size,
            label,
            copy_badge,
            ..
        } => {
            let h = (*row_height).max(*icon_size + 8.0).max(24.0);
            let label_w = label
                .as_ref()
                .map(|b| b.width as f32 * inv_scale)
                .unwrap_or(0.0);
            let copy_w = copy_badge
                .as_ref()
                .map(|b| b.width as f32 * inv_scale + 16.0)
                .unwrap_or(0.0);
            let content_w = 8.0 + *icon_size + 8.0 + label_w + copy_w + 8.0;
            let lw = (content_w.clamp(64.0, 420.0) + SHADOW_PAD * 2.0).ceil();
            let lh = (h + SHADOW_PAD * 2.0).ceil();
            (lw, lh, 12, -(lh * 0.5).round() as i32)
        }
    };

    let phys_w = (logical_w * scale).round().max(1.0) as u32;
    let phys_h = (logical_h * scale).round().max(1.0) as u32;
    let mut pixmap = Pixmap::new(phys_w, phys_h)?;

    let t = Transform::from_scale(scale, scale);

    match layout {
        DragPreviewLayout::GridFolder {
            tile_w,
            tile_h,
            pile_image,
            is_empty,
            name,
            count,
            special_svg,
            extra_badge,
            copy_badge,
        } => {
            let ox = SHADOW_PAD;
            let oy = SHADOW_PAD;
            draw_shadow(
                &mut pixmap,
                ox,
                oy,
                tile_w,
                tile_h,
                CARD_RADIUS,
                theme.shadow,
                t,
            );

            let card_w = (tile_w - 10.0).max(60.0);
            let card_h = (tile_h - 10.0).max(56.0);
            let cx = ox + (tile_w - card_w) * 0.5;
            let cy = oy + (tile_h - card_h) * 0.5;

            draw_folder_card(
                &mut pixmap,
                cx,
                cy,
                card_w,
                card_h,
                pile_image,
                is_empty,
                name.as_ref(),
                count.as_ref(),
                special_svg,
                theme,
                scale,
                t,
            );

            stroke_rounded_rect(
                &mut pixmap,
                ox + 0.5,
                oy + 0.5,
                tile_w - 1.0,
                tile_h - 1.0,
                CARD_RADIUS,
                1.0,
                theme.accent,
                t,
            );
            draw_corner_badges(
                &mut pixmap,
                ox,
                oy,
                tile_w,
                extra_badge.as_ref(),
                copy_badge.as_ref(),
                theme,
                scale,
                t,
            );
        }
        DragPreviewLayout::GridFile {
            tile_w,
            tile_h,
            icon_size,
            thumbnail,
            svg,
            icon_color,
            line1,
            line2,
            extra_badge,
            copy_badge,
        } => {
            let ox = SHADOW_PAD;
            let oy = SHADOW_PAD;
            draw_shadow(
                &mut pixmap,
                ox,
                oy,
                tile_w,
                tile_h,
                CARD_RADIUS,
                theme.shadow,
                t,
            );
            let mut bg = theme.surface_raised;
            bg[3] = ((bg[3] as f32) * 0.94).round() as u8;
            fill_rounded_rect(&mut pixmap, ox, oy, tile_w, tile_h, CARD_RADIUS, bg, t);
            stroke_rounded_rect(
                &mut pixmap,
                ox + 0.5,
                oy + 0.5,
                tile_w - 1.0,
                tile_h - 1.0,
                CARD_RADIUS,
                1.0,
                theme.accent,
                t,
            );

            let icon_x = ox + (tile_w - icon_size) * 0.5;
            let icon_y = oy + 4.0;
            if let Some(img) = thumbnail {
                draw_bgra_image_contain(
                    &mut pixmap,
                    img,
                    icon_x,
                    icon_y,
                    icon_size,
                    icon_size,
                    scale,
                );
            } else if let Some(svg_bytes) = svg {
                draw_svg(
                    &mut pixmap,
                    svg_bytes,
                    icon_x,
                    icon_y,
                    icon_size,
                    icon_color,
                    scale,
                );
            }

            let text_top = icon_y + icon_size + 4.0;
            let max_text_w = (tile_w - 12.0).max(20.0);
            if let Some(l1) = line1.as_ref() {
                let lw = l1.width as f32 * inv_scale;
                let lh = l1.height as f32 * inv_scale;
                let tx = ox + (tile_w - lw.min(max_text_w)) * 0.5;
                let ty = text_top + (16.0 - lh) * 0.5;
                draw_text_alpha_clipped(
                    &mut pixmap,
                    l1,
                    tx,
                    ty,
                    ox + 6.0,
                    max_text_w,
                    theme.text,
                    scale,
                );
            }
            if let Some(l2) = line2.as_ref() {
                let lw = l2.width as f32 * inv_scale;
                let lh = l2.height as f32 * inv_scale;
                let tx = ox + (tile_w - lw.min(max_text_w)) * 0.5;
                let ty = text_top + 16.0 + (16.0 - lh) * 0.5;
                draw_text_alpha_clipped(
                    &mut pixmap,
                    l2,
                    tx,
                    ty,
                    ox + 6.0,
                    max_text_w,
                    theme.text,
                    scale,
                );
            }

            draw_corner_badges(
                &mut pixmap,
                ox,
                oy,
                tile_w,
                extra_badge.as_ref(),
                copy_badge.as_ref(),
                theme,
                scale,
                t,
            );
        }
        DragPreviewLayout::ListRow {
            icon_size,
            thumbnail,
            svg,
            icon_color,
            label,
            copy_badge,
            ..
        } => {
            let ox = SHADOW_PAD;
            let oy = SHADOW_PAD;
            let pill_w = logical_w - SHADOW_PAD * 2.0;
            let pill_h = logical_h - SHADOW_PAD * 2.0;

            draw_shadow(
                &mut pixmap,
                ox,
                oy,
                pill_w,
                pill_h,
                CARD_RADIUS,
                theme.shadow,
                t,
            );
            let mut bg = theme.surface_raised;
            bg[3] = ((bg[3] as f32) * 0.96).round() as u8;
            fill_rounded_rect(&mut pixmap, ox, oy, pill_w, pill_h, CARD_RADIUS, bg, t);
            stroke_rounded_rect(
                &mut pixmap,
                ox + 0.5,
                oy + 0.5,
                pill_w - 1.0,
                pill_h - 1.0,
                CARD_RADIUS,
                1.0,
                theme.accent,
                t,
            );

            let icon_x = ox + 8.0;
            let icon_y = oy + (pill_h - icon_size) * 0.5;
            if let Some(img) = thumbnail {
                draw_bgra_image_contain(
                    &mut pixmap,
                    img,
                    icon_x,
                    icon_y,
                    icon_size,
                    icon_size,
                    scale,
                );
            } else if let Some(svg_bytes) = svg {
                draw_svg(
                    &mut pixmap,
                    svg_bytes,
                    icon_x,
                    icon_y,
                    icon_size,
                    icon_color,
                    scale,
                );
            }

            let copy_reserve = copy_badge
                .as_ref()
                .map(|b| b.width as f32 * inv_scale + 16.0)
                .unwrap_or(0.0);
            let text_x = icon_x + icon_size + 8.0;
            let max_text_w = (pill_w - 8.0 - icon_size - 8.0 - copy_reserve - 8.0).max(8.0);
            if let Some(lbl) = label.as_ref() {
                let lh = lbl.height as f32 * inv_scale;
                let ty = oy + (pill_h - lh) * 0.5;
                draw_text_alpha_clipped(
                    &mut pixmap,
                    lbl,
                    text_x,
                    ty,
                    text_x,
                    max_text_w,
                    theme.text,
                    scale,
                );
            }
            if let Some(cb) = copy_badge.as_ref() {
                let bw = cb.width as f32 * inv_scale + 8.0;
                let bh = 16.0;
                let bx = ox + pill_w - 8.0 - bw;
                let by = oy + (pill_h - bh) * 0.5;
                fill_rounded_rect(&mut pixmap, bx, by, bw, bh, BADGE_RADIUS, theme.accent, t);
                let lh = cb.height as f32 * inv_scale;
                draw_text_alpha_clipped(
                    &mut pixmap,
                    cb,
                    bx + 4.0,
                    by + (bh - lh) * 0.5,
                    bx + 4.0,
                    bw - 8.0,
                    theme.on_accent,
                    scale,
                );
            }
        }
    }

    let mut bgra_premul = pixmap.take();
    for px in bgra_premul.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }

    Some(DragPreviewBitmap {
        width: phys_w,
        height: phys_h,
        offset_x,
        offset_y,
        scale_factor: scale_factor.clamp(1, 3),
        bgra_premul,
    })
}

#[allow(clippy::too_many_arguments)]
fn draw_folder_card(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    card_w: f32,
    card_h: f32,
    pile_image: Option<ImageSlice<'_>>,
    is_empty: bool,
    name: Option<&TextBitmap>,
    count: Option<&TextBitmap>,
    special_svg: Option<&[u8]>,
    theme: &DragPreviewTheme,
    scale: f32,
    t: Transform,
) {
    let inv_scale = 1.0 / scale;
    let tab_h = (card_h * 0.11).clamp(8.0, 14.0);
    let tab_w = (card_w * 0.36).clamp(30.0, 62.0);
    let back_top = tab_h - 3.0;
    let back_h = card_h - back_top;
    let pocket_h = (card_h * 0.44).clamp(39.0, 64.0).max(35.0);
    let pile_h = (card_h - pocket_h + 14.0).clamp(44.0, card_h * 0.76);

    if let Some(tab_path) = top_rounded_rect_path(x, y, tab_w, tab_h, 5.0) {
        fill_path(pixmap, &tab_path, theme.tab_fill, t);
        stroke_path(pixmap, &tab_path, 1.0, theme.back_border, t);
    }
    fill_rounded_rect(
        pixmap,
        x,
        y + back_top,
        card_w,
        back_h,
        CARD_RADIUS,
        theme.back_fill,
        t,
    );
    stroke_rounded_rect(
        pixmap,
        x + 0.5,
        y + back_top + 0.5,
        card_w - 1.0,
        back_h - 1.0,
        CARD_RADIUS,
        1.0,
        theme.back_border,
        t,
    );

    if is_empty {
        let ew = (card_w * 0.44).clamp(32.0, 58.0);
        let eh = (card_h - pocket_h - 4.0).clamp(24.0, 52.0);
        let ex = x + (card_w - ew) * 0.5;
        let ey = y + card_h - (pocket_h - 2.0) - eh;
        let mut sheet = theme.surface_raised;
        sheet[3] = 0xE6;
        fill_rounded_rect(pixmap, ex, ey, ew, eh, 4.0, sheet, t);
        stroke_rounded_rect(
            pixmap,
            ex + 0.5,
            ey + 0.5,
            ew - 1.0,
            eh - 1.0,
            4.0,
            1.0,
            theme.back_border,
            t,
        );
    } else if let Some(pile) = pile_image {
        draw_bgra_image_contain(
            pixmap,
            pile,
            x + 2.0,
            y,
            (card_w - 4.0).max(20.0),
            pile_h,
            scale,
        );
    }

    let py = y + card_h - pocket_h;
    fill_rounded_rect(
        pixmap,
        x,
        py,
        card_w,
        pocket_h,
        CARD_RADIUS,
        theme.pocket_fill,
        t,
    );
    stroke_rounded_rect(
        pixmap,
        x + 0.5,
        py + 0.5,
        card_w - 1.0,
        pocket_h - 1.0,
        CARD_RADIUS,
        1.0,
        theme.pocket_border,
        t,
    );
    fill_rect(
        pixmap,
        x + 4.0,
        py + 1.0,
        (card_w - 8.0).max(0.0),
        1.0,
        theme.pocket_highlight,
        t,
    );

    let has_count = count.is_some();
    let content_h = if has_count { 31.0 } else { 16.0 };
    let row_y = py + (pocket_h - content_h) * 0.5;
    let mut text_x = x + 6.0;
    let mut max_text_w = (card_w - 12.0).max(12.0);

    if let Some(svg_bytes) = special_svg {
        fill_rounded_rect(
            pixmap,
            text_x,
            row_y,
            16.0,
            16.0,
            BADGE_RADIUS,
            theme.pill_bg,
            t,
        );
        draw_svg(
            pixmap,
            svg_bytes,
            text_x + 2.5,
            row_y + 2.5,
            11.0,
            theme.pill_fg,
            scale,
        );
        text_x += 20.0;
        max_text_w = (max_text_w - 20.0).max(8.0);
    }

    if let Some(name_bmp) = name {
        let lh = name_bmp.height as f32 * inv_scale;
        draw_text_alpha_clipped(
            pixmap,
            name_bmp,
            text_x,
            row_y + (16.0 - lh) * 0.5,
            text_x,
            max_text_w,
            theme.text,
            scale,
        );
    }
    if let Some(count_bmp) = count {
        let lh = count_bmp.height as f32 * inv_scale;
        draw_text_alpha_clipped(
            pixmap,
            count_bmp,
            x + 6.0,
            row_y + 17.0 + (14.0 - lh) * 0.5,
            x + 6.0,
            (card_w - 12.0).max(12.0),
            theme.text_muted,
            scale,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_corner_badges(
    pixmap: &mut Pixmap,
    ox: f32,
    oy: f32,
    tile_w: f32,
    extra_badge: Option<&TextBitmap>,
    copy_badge: Option<&TextBitmap>,
    theme: &DragPreviewTheme,
    scale: f32,
    t: Transform,
) {
    let inv_scale = 1.0 / scale;
    if let Some(badge) = extra_badge {
        let bw = badge.width as f32 * inv_scale + 8.0;
        let bh = 16.0;
        let bx = ox + tile_w - 4.0 - bw;
        let by = oy + 4.0;
        fill_rounded_rect(pixmap, bx, by, bw, bh, BADGE_RADIUS, theme.accent, t);
        let lh = badge.height as f32 * inv_scale;
        draw_text_alpha_clipped(
            pixmap,
            badge,
            bx + 4.0,
            by + (bh - lh) * 0.5,
            bx + 4.0,
            bw - 8.0,
            theme.on_accent,
            scale,
        );
    }
    if let Some(badge) = copy_badge {
        let bw = badge.width as f32 * inv_scale + 8.0;
        let bh = 16.0;
        let bx = ox + 4.0;
        let by = oy + 4.0;
        fill_rounded_rect(pixmap, bx, by, bw, bh, BADGE_RADIUS, theme.accent, t);
        let lh = badge.height as f32 * inv_scale;
        draw_text_alpha_clipped(
            pixmap,
            badge,
            bx + 4.0,
            by + (bh - lh) * 0.5,
            bx + 4.0,
            bw - 8.0,
            theme.on_accent,
            scale,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_shadow(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
    shadow_rgba: [u8; 4],
    t: Transform,
) {
    for (spread, dy, alpha_mul) in [
        (5.0_f32, 3.0_f32, 0.25_f32),
        (3.0, 2.0, 0.35),
        (1.0, 1.0, 0.45),
    ] {
        let mut c = shadow_rgba;
        c[3] = ((c[3] as f32) * alpha_mul).round().clamp(0.0, 255.0) as u8;
        fill_rounded_rect(
            pixmap,
            x - spread,
            y - spread + dy,
            w + spread * 2.0,
            h + spread * 2.0,
            r + spread * 0.6,
            c,
            t,
        );
    }
}

fn draw_svg(
    pixmap: &mut Pixmap,
    svg_bytes: &[u8],
    x: f32,
    y: f32,
    size: f32,
    color_rgba: [u8; 4],
    scale: f32,
) {
    let hex = format!(
        "#{:02X}{:02X}{:02X}",
        color_rgba[0], color_rgba[1], color_rgba[2]
    );
    let stroke_attr = if size > 24.0 {
        let physical = BASE_STROKE_WIDTH * (size / 16.0).powf(0.55);
        let sw = (physical * (16.0 / size)).clamp(0.5, BASE_STROKE_WIDTH);
        Some(format!("stroke-width=\"{sw:.2}\""))
    } else {
        None
    };
    let rewritten = std::str::from_utf8(svg_bytes).ok().map(|s| {
        let mut out = s.replace("#2B211A", &hex).replace("#2b211a", &hex);
        if let Some(attr) = stroke_attr {
            out = out.replace("stroke-width=\"1.15\"", &attr);
        }
        out.into_bytes()
    });
    let data = rewritten.as_deref().unwrap_or(svg_bytes);
    let Ok(tree) = usvg::Tree::from_data(data, &usvg::Options::default()) else {
        return;
    };
    let tree_size = tree.size();
    if tree_size.width() <= 0.0 || tree_size.height() <= 0.0 {
        return;
    }
    let sx = (size * scale) / tree_size.width();
    let sy = (size * scale) / tree_size.height();
    let transform = Transform::from_scale(sx, sy).post_translate(x * scale, y * scale);
    resvg::render(&tree, transform, &mut pixmap.as_mut());
}

fn draw_bgra_image_contain(
    pixmap: &mut Pixmap,
    image: ImageSlice<'_>,
    dst_x: f32,
    dst_y: f32,
    dst_w: f32,
    dst_h: f32,
    scale: f32,
) {
    let expected = (image.width as usize)
        .checked_mul(image.height as usize)
        .and_then(|n| n.checked_mul(4));
    let Some(expected) = expected else {
        return;
    };
    if image.width == 0 || image.height == 0 || image.bgra.len() < expected {
        return;
    }
    let Some(mut src_pix) = Pixmap::new(image.width, image.height) else {
        return;
    };
    let dst = src_pix.pixels_mut();
    for (i, px) in image.bgra[..expected].as_chunks::<4>().0.iter().enumerate() {
        let a = px[3] as u32;
        let r = ((px[2] as u32 * a + 127) / 255) as u8;
        let g = ((px[1] as u32 * a + 127) / 255) as u8;
        let b = ((px[0] as u32 * a + 127) / 255) as u8;
        if let Some(p) = PremultipliedColorU8::from_rgba(r, g, b, px[3]) {
            dst[i] = p;
        }
    }
    let fit = (dst_w / image.width as f32).min(dst_h / image.height as f32);
    let draw_w = image.width as f32 * fit;
    let draw_h = image.height as f32 * fit;
    let ox = dst_x + (dst_w - draw_w) * 0.5;
    let oy = dst_y + (dst_h - draw_h) * 0.5;
    let transform =
        Transform::from_scale(fit * scale, fit * scale).post_translate(ox * scale, oy * scale);
    pixmap.draw_pixmap(
        0,
        0,
        src_pix.as_ref(),
        &PixmapPaint {
            opacity: 1.0,
            blend_mode: tiny_skia::BlendMode::SourceOver,
            quality: FilterQuality::Bilinear,
        },
        transform,
        None,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_text_alpha_clipped(
    pixmap: &mut Pixmap,
    bmp: &TextBitmap,
    x: f32,
    y: f32,
    clip_x: f32,
    clip_w: f32,
    color_rgba: [u8; 4],
    scale: f32,
) {
    let bw = bmp.width as usize;
    let bh = bmp.height as usize;
    if bw == 0 || bh == 0 || bmp.alpha.len() < bw * bh {
        return;
    }
    let pw = pixmap.width() as usize;
    let ph = pixmap.height() as usize;
    let dst_x = (x * scale).round() as i32;
    let dst_y = (y * scale).round() as i32;
    let min_x = (clip_x * scale).floor().max(0.0) as i32;
    let max_x = ((clip_x + clip_w) * scale).ceil().min(pw as f32) as i32;
    let data = pixmap.data_mut();
    let ca = color_rgba[3] as u32;
    for sy in 0..bh {
        let py = dst_y + sy as i32;
        if py < 0 || py >= ph as i32 {
            continue;
        }
        for sx in 0..bw {
            let px = dst_x + sx as i32;
            if px < min_x || px >= max_x {
                continue;
            }
            let a = (bmp.alpha[sy * bw + sx] as u32 * ca + 127) / 255;
            if a == 0 {
                continue;
            }
            let idx = (py as usize * pw + px as usize) * 4;
            let sr = (color_rgba[0] as u32 * a + 127) / 255;
            let sg = (color_rgba[1] as u32 * a + 127) / 255;
            let sb = (color_rgba[2] as u32 * a + 127) / 255;
            let inv = 255 - a;
            data[idx] = (sr + (data[idx] as u32 * inv + 127) / 255).min(255) as u8;
            data[idx + 1] = (sg + (data[idx + 1] as u32 * inv + 127) / 255).min(255) as u8;
            data[idx + 2] = (sb + (data[idx + 2] as u32 * inv + 127) / 255).min(255) as u8;
            data[idx + 3] = (a + (data[idx + 3] as u32 * inv + 127) / 255).min(255) as u8;
        }
    }
}

fn to_color(c: [u8; 4]) -> Color {
    Color::from_rgba8(c[0], c[1], c[2], c[3])
}

fn fill_rect(pixmap: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, color: [u8; 4], t: Transform) {
    let Some(rect) = Rect::from_xywh(x, y, w, h) else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(to_color(color));
    paint.anti_alias = true;
    pixmap.fill_rect(rect, &paint, t, None);
}

#[allow(clippy::too_many_arguments)]
fn fill_rounded_rect(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
    color: [u8; 4],
    t: Transform,
) {
    if let Some(path) = rounded_rect_path(x, y, w, h, r) {
        fill_path(pixmap, &path, color, t);
    }
}

#[allow(clippy::too_many_arguments)]
fn stroke_rounded_rect(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
    width: f32,
    color: [u8; 4],
    t: Transform,
) {
    if let Some(path) = rounded_rect_path(x, y, w, h, r) {
        stroke_path(pixmap, &path, width, color, t);
    }
}

fn fill_path(pixmap: &mut Pixmap, path: &tiny_skia::Path, color: [u8; 4], t: Transform) {
    let mut paint = Paint::default();
    paint.set_color(to_color(color));
    paint.anti_alias = true;
    pixmap.fill_path(path, &paint, FillRule::Winding, t, None);
}

fn stroke_path(
    pixmap: &mut Pixmap,
    path: &tiny_skia::Path,
    width: f32,
    color: [u8; 4],
    t: Transform,
) {
    let mut paint = Paint::default();
    paint.set_color(to_color(color));
    paint.anti_alias = true;
    let stroke = Stroke {
        width,
        ..Stroke::default()
    };
    pixmap.stroke_path(path, &paint, &stroke, t, None);
}

fn rounded_rect_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let r = r.min(w * 0.5).min(h * 0.5).max(0.0);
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
    pb.move_to(x, y + h);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.line_to(x + w - r, y);
    pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    pb.line_to(x + w, y + h);
    pb.close();
    pb.finish()
}
