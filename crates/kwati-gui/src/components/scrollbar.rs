//! # Scrollbar Component
//!
//! **Chosen Option:** Reusable draggable GPUI 0.2.2 Scrollbar element.
//! - **Source:** Native GPUI 0.2.2 element implementation
//! - **Crate Version:** `gpui = "=0.2.2"`
//! - **License:** Apache-2.0
//! - **Capabilities:** Draggable thumb, track click navigation, ratio calculations for
//!   `uniform_list` and scrollable containers, custom styling tokens.
//! - **Platforms:** Passes build on Linux (Wayland/X11), macOS, and Windows.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    canvas, div, fill, point, prelude::*, px, relative, size, transparent_black, Bounds, Context,
    CursorStyle, DispatchPhase, HitboxBehavior, ListOffset, ListState, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Rgba, ScrollHandle, ScrollStrategy,
    UniformListScrollHandle, Window,
};

use crate::theme::Theme;

/// Configuration and current scroll position for a Scrollbar.
#[derive(Debug, Clone)]
pub struct ScrollbarState {
    pub total_items: usize,
    pub visible_items: usize,
    pub current_offset: usize,
    pub is_dragging: bool,
    pub drag_start_y: Pixels,
    pub drag_start_offset: usize,
}

impl Default for ScrollbarState {
    fn default() -> Self {
        Self {
            total_items: 0,
            visible_items: 0,
            current_offset: 0,
            is_dragging: false,
            drag_start_y: px(0.),
            drag_start_offset: 0,
        }
    }
}

impl ScrollbarState {
    pub fn new(total_items: usize, visible_items: usize) -> Self {
        Self {
            total_items,
            visible_items,
            current_offset: 0,
            is_dragging: false,
            drag_start_y: px(0.),
            drag_start_offset: 0,
        }
    }

    pub fn set_metrics(&mut self, total_items: usize, visible_items: usize, offset: usize) {
        self.total_items = total_items;
        self.visible_items = visible_items;
        self.current_offset = offset.min(total_items.saturating_sub(visible_items));
    }

    pub fn can_scroll(&self) -> bool {
        self.total_items > self.visible_items && self.visible_items > 0
    }

    pub fn scroll_ratio(&self) -> f32 {
        if !self.can_scroll() {
            return 0.0;
        }
        let max_offset = (self.total_items - self.visible_items) as f32;
        (self.current_offset as f32 / max_offset).clamp(0.0, 1.0)
    }

    pub fn thumb_ratio(&self) -> f32 {
        if self.total_items == 0 {
            return 1.0;
        }
        (self.visible_items as f32 / self.total_items as f32).clamp(0.05, 1.0)
    }
}

/// Live scroll metrics derived from a [`UniformListScrollHandle`].
#[derive(Debug, Clone, Copy, Default)]
pub struct UniformListScrollMetrics {
    pub viewport_height: Pixels,
    pub content_height: Pixels,
    pub scroll_px: Pixels,
    pub max_scroll_px: Pixels,
    pub visible_items: usize,
    pub current_top: usize,
    pub thumb_ratio: f32,
    pub scroll_ratio: f32,
    pub can_scroll: bool,
}

/// Interactive drag and bounds state for a `uniform_list` scrollbar.
#[derive(Debug, Clone, Default)]
pub struct ScrollbarDrag {
    pub is_dragging: bool,
    pub drag_start_y: Pixels,
    pub drag_start_scroll_px: Pixels,
    pub is_hovered: bool,
    pub track_bounds: Bounds<Pixels>,
}

/// Computes live pixel and item scroll metrics for a `uniform_list` handle.
///
/// GPUI's `UniformList` does not populate `ScrollHandle::child_bounds`, so
/// `base_handle.logical_scroll_top()` always returns `0`. Reading `offset().y`
/// and `last_item_size` / `bounds()` gives the true scroll position.
pub fn uniform_list_scroll_metrics(
    scroll_handle: &UniformListScrollHandle,
    row_height: Pixels,
    item_count: usize,
    fallback_visible: usize,
) -> UniformListScrollMetrics {
    let state = scroll_handle.0.borrow();
    let viewport_height = state
        .last_item_size
        .map(|s| s.item.height)
        .filter(|h| *h > px(0.))
        .unwrap_or_else(|| state.base_handle.bounds().size.height)
        .max(px(0.));

    let content_height = if item_count == 0 {
        px(0.)
    } else if row_height > px(0.) {
        row_height * (item_count as f32)
    } else {
        state
            .last_item_size
            .map(|s| s.contents.height)
            .unwrap_or(px(0.))
    };

    let visible_items = if viewport_height > px(0.) && row_height > px(0.) {
        ((viewport_height / row_height).floor() as usize).max(1)
    } else {
        fallback_visible
    };

    let max_scroll_px = (content_height - viewport_height).max(px(0.));
    let mut scroll_px = (-state.base_handle.offset().y).clamp(px(0.), max_scroll_px);
    if let Some(deferred) = state.deferred_scroll_to_item {
        if viewport_height > px(0.) && row_height > px(0.) && item_count > 0 {
            let mut ix = deferred.item_index.min(item_count - 1);
            if state.y_flipped {
                ix = item_count.saturating_sub(ix + 1);
            }
            let item_top = row_height * (ix as f32);
            let item_bottom = item_top + row_height;
            let offset_px = row_height * (deferred.offset as f32);
            let needs_scroll = deferred.scroll_strict
                || item_top < scroll_px + offset_px
                || item_bottom > scroll_px + viewport_height;
            if needs_scroll {
                let target = match deferred.strategy {
                    ScrollStrategy::Top => item_top - offset_px,
                    ScrollStrategy::Center => {
                        let item_center = item_top + row_height / 2.0;
                        let vp_center = offset_px + (viewport_height - offset_px) / 2.0;
                        item_center - vp_center
                    }
                    ScrollStrategy::Bottom => item_bottom - viewport_height + offset_px,
                };
                scroll_px = target.clamp(px(0.), max_scroll_px);
            }
        }
    }
    let can_scroll = viewport_height > px(0.) && max_scroll_px > px(0.);

    let current_top = if row_height > px(0.) {
        ((scroll_px / row_height).floor() as usize).min(item_count.saturating_sub(visible_items))
    } else {
        0
    };

    let thumb_ratio = if !can_scroll || content_height <= px(0.) {
        1.0
    } else {
        (viewport_height / content_height).clamp(0.05, 1.0)
    };

    let scroll_ratio = if !can_scroll {
        0.0
    } else if max_scroll_px - scroll_px <= px(0.05) {
        1.0
    } else {
        (scroll_px / max_scroll_px).clamp(0.0, 1.0)
    };

    UniformListScrollMetrics {
        viewport_height,
        content_height,
        scroll_px,
        max_scroll_px,
        visible_items,
        current_top,
        thumb_ratio,
        scroll_ratio,
        can_scroll,
    }
}

/// Keeps the same row at the top when every row goes from `from` to `to` pixels tall.
pub fn rescale_scroll_y(scroll_handle: &ScrollHandle, from: Pixels, to: Pixels) {
    let offset = scroll_handle.offset();
    scroll_handle.set_offset(point(offset.x, to * (offset.y / from)));
}

fn set_uniform_list_scroll_y(scroll_handle: &UniformListScrollHandle, offset_y: Pixels) {
    let mut state = scroll_handle.0.borrow_mut();
    state.deferred_scroll_to_item = None;
    let current_x = state.base_handle.offset().x;
    state.base_handle.set_offset(point(current_x, offset_y));
}

const THUMB_WIDTH: Pixels = px(4.);
const THUMB_EDGE_GAP: Pixels = px(2.);
const THUMB_END_GAP: Pixels = px(4.);

/// The part of a track the thumb moves along. It stops short of both ends, so the thumb stays
/// inside the rounded corners of the sheet.
fn thumb_lane(track: Bounds<Pixels>) -> Bounds<Pixels> {
    Bounds::from_corners(
        track.origin + point(px(0.), THUMB_END_GAP),
        track.bottom_right() - point(px(0.), THUMB_END_GAP),
    )
}

/// The painted thumb, which is narrower than the area that answers the pointer.
fn thumb_quad(grab_area: Bounds<Pixels>) -> Bounds<Pixels> {
    Bounds::new(
        point(
            grab_area.right() - THUMB_EDGE_GAP - THUMB_WIDTH,
            grab_area.top(),
        ),
        size(THUMB_WIDTH, grab_area.size.height),
    )
}

fn thumb_geometry(
    track_bounds: Bounds<Pixels>,
    thumb_ratio: f32,
    scroll_ratio: f32,
) -> (Pixels, Pixels, Pixels) {
    let track_h = track_bounds.size.height.max(px(0.));
    let min_thumb = px(16.).min(track_h);
    let thumb_h = (track_h * thumb_ratio).clamp(min_thumb, track_h);
    let usable_h = (track_h - thumb_h).max(px(0.));
    let thumb_top = track_bounds.top() + usable_h * scroll_ratio.clamp(0.0, 1.0);
    (thumb_top, thumb_h, usable_h)
}

/// Renders a synchronized vertical scrollbar for a `uniform_list`.
///
/// Painting via `canvas` after the sibling `uniform_list` prepaints ensures the
/// thumb reads the post-layout scroll offset (including deferred `scroll_to_item`
/// updates) in the same frame, and window-level drag listeners keep dragging
/// smooth even when the pointer moves horizontally outside the narrow track.
pub fn uniform_list_scrollbar(
    scroll_handle: UniformListScrollHandle,
    drag: Rc<RefCell<ScrollbarDrag>>,
    row_height: Pixels,
    item_count: usize,
    fallback_visible: usize,
    width: Pixels,
    theme: &Theme,
) -> impl IntoElement {
    let thumb_color = theme.border_strong;
    let thumb_hover_color = theme.text_muted;

    let drag_for_prepaint = Rc::clone(&drag);
    let drag_for_paint = drag;

    div().w(width).h_full().child(
        canvas(
            move |track_bounds, window, _cx| {
                drag_for_prepaint.borrow_mut().track_bounds = track_bounds;
                window.insert_hitbox(track_bounds, HitboxBehavior::Normal)
            },
            move |track_bounds, hitbox, window, _cx| {
                let track_bounds = thumb_lane(track_bounds);
                let metrics = uniform_list_scroll_metrics(
                    &scroll_handle,
                    row_height,
                    item_count,
                    fallback_visible,
                );
                if !metrics.can_scroll {
                    drag_for_paint.borrow_mut().is_dragging = false;
                    return;
                }

                let (thumb_top, thumb_h, _) =
                    thumb_geometry(track_bounds, metrics.thumb_ratio, metrics.scroll_ratio);
                let thumb_bounds = Bounds::new(
                    point(track_bounds.left(), thumb_top),
                    size(track_bounds.size.width, thumb_h),
                );

                let is_dragging = drag_for_paint.borrow().is_dragging;
                let is_hovered =
                    hitbox.is_hovered(window) && thumb_bounds.contains(&window.mouse_position());
                drag_for_paint.borrow_mut().is_hovered = is_hovered;

                if hitbox.is_hovered(window) || is_dragging {
                    window.set_cursor_style(CursorStyle::Arrow, &hitbox);
                }

                let color = if is_dragging || is_hovered {
                    thumb_hover_color
                } else {
                    thumb_color
                };
                window.paint_quad(
                    fill(thumb_quad(thumb_bounds), color).corner_radii(THUMB_WIDTH / 2.),
                );

                let current_view = window.current_view();

                let scroll_down = scroll_handle.clone();
                let drag_down = Rc::clone(&drag_for_paint);
                let hitbox_down = hitbox.clone();
                window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                    if phase == DispatchPhase::Bubble
                        && event.button == MouseButton::Left
                        && hitbox_down.is_hovered(window)
                    {
                        cx.stop_propagation();
                        let cur = uniform_list_scroll_metrics(
                            &scroll_down,
                            row_height,
                            item_count,
                            fallback_visible,
                        );
                        if !cur.can_scroll {
                            return;
                        }
                        let (cur_thumb_top, cur_thumb_h, cur_usable_h) =
                            thumb_geometry(track_bounds, cur.thumb_ratio, cur.scroll_ratio);
                        let on_thumb = event.position.y >= cur_thumb_top
                            && event.position.y <= cur_thumb_top + cur_thumb_h;

                        let start_scroll_px = if on_thumb {
                            cur.scroll_px
                        } else {
                            let click_y = event.position.y - track_bounds.top();
                            let target_top =
                                (click_y - cur_thumb_h / 2.0).clamp(px(0.), cur_usable_h);
                            let ratio = if cur_usable_h > px(0.) {
                                target_top / cur_usable_h
                            } else {
                                0.0
                            };
                            let target_scroll_px = cur.max_scroll_px * ratio;
                            set_uniform_list_scroll_y(&scroll_down, -target_scroll_px);
                            target_scroll_px
                        };

                        let mut d = drag_down.borrow_mut();
                        d.is_dragging = true;
                        d.drag_start_y = event.position.y;
                        d.drag_start_scroll_px = start_scroll_px;
                        cx.notify(current_view);
                    }
                });

                let scroll_move = scroll_handle;
                let drag_move = Rc::clone(&drag_for_paint);
                let hitbox_move = hitbox;
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    let is_dragging = drag_move.borrow().is_dragging;
                    if is_dragging {
                        if phase != DispatchPhase::Capture {
                            return;
                        }
                        if event.pressed_button != Some(MouseButton::Left) {
                            drag_move.borrow_mut().is_dragging = false;
                            cx.notify(current_view);
                            return;
                        }
                        cx.stop_propagation();
                        let cur = uniform_list_scroll_metrics(
                            &scroll_move,
                            row_height,
                            item_count,
                            fallback_visible,
                        );
                        if !cur.can_scroll {
                            return;
                        }
                        let (_, _, cur_usable_h) =
                            thumb_geometry(track_bounds, cur.thumb_ratio, cur.scroll_ratio);
                        if cur_usable_h <= px(0.) {
                            return;
                        }
                        let d = drag_move.borrow();
                        let delta_y = event.position.y - d.drag_start_y;
                        let delta_ratio = delta_y / cur_usable_h;
                        let new_scroll_px = (d.drag_start_scroll_px
                            + cur.max_scroll_px * delta_ratio)
                            .clamp(px(0.), cur.max_scroll_px);
                        drop(d);
                        set_uniform_list_scroll_y(&scroll_move, -new_scroll_px);
                        cx.notify(current_view);
                    } else if phase == DispatchPhase::Bubble {
                        let now_hovered = hitbox_move.is_hovered(window)
                            && thumb_bounds.contains(&event.position);
                        let mut d = drag_move.borrow_mut();
                        if d.is_hovered != now_hovered {
                            d.is_hovered = now_hovered;
                            cx.notify(current_view);
                        }
                    }
                });

                let drag_up = drag_for_paint;
                window.on_mouse_event(move |event: &MouseUpEvent, phase, _window, cx| {
                    if phase == DispatchPhase::Capture
                        && event.button == MouseButton::Left
                        && drag_up.borrow().is_dragging
                    {
                        drag_up.borrow_mut().is_dragging = false;
                        cx.notify(current_view);
                    }
                });
            },
        )
        .size_full(),
    )
}

/// Computes exact scroll metrics for a variable-height GPUI [`ListState`] using precomputed
/// cumulative item top offsets (`row_tops`, length `item_count + 1`).
pub fn variable_list_scroll_metrics(
    list_state: &ListState,
    row_tops: &[f32],
    fallback_visible: usize,
) -> UniformListScrollMetrics {
    let item_count = row_tops.len().saturating_sub(1);
    let viewport_height = list_state.viewport_bounds().size.height.max(px(0.));
    let total_px = *row_tops.last().unwrap_or(&0.0);
    let content_height = px(total_px);
    let max_scroll_px = (content_height - viewport_height).max(px(0.));

    let logical = list_state.logical_scroll_top();
    let base_top = row_tops.get(logical.item_ix).copied().unwrap_or(total_px);
    let scroll_px = (px(base_top) + logical.offset_in_item).clamp(px(0.), max_scroll_px);

    let can_scroll = viewport_height > px(0.) && max_scroll_px > px(0.);
    let current_top = logical.item_ix.min(item_count.saturating_sub(1));

    let visible_items = if viewport_height > px(0.) && item_count > 0 {
        let end_y = (scroll_px + viewport_height) / px(1.);
        let end_ix = row_tops[..item_count]
            .partition_point(|&top| top < end_y)
            .min(item_count);
        end_ix.saturating_sub(current_top).max(1)
    } else {
        fallback_visible
    };

    let thumb_ratio = if !can_scroll || content_height <= px(0.) {
        1.0
    } else {
        (viewport_height / content_height).clamp(0.05, 1.0)
    };

    let scroll_ratio = if !can_scroll {
        0.0
    } else if max_scroll_px - scroll_px <= px(0.05) {
        1.0
    } else {
        (scroll_px / max_scroll_px).clamp(0.0, 1.0)
    };

    UniformListScrollMetrics {
        viewport_height,
        content_height,
        scroll_px,
        max_scroll_px,
        visible_items,
        current_top,
        thumb_ratio,
        scroll_ratio,
        can_scroll,
    }
}

/// Scrolls a variable-height [`ListState`] directly to pixel offset `target_px` using precomputed
/// cumulative row tops.
pub fn scroll_list_to_px(list_state: &ListState, row_tops: &[f32], target_px: Pixels) {
    let row_count = row_tops.len().saturating_sub(1);
    if row_count == 0 {
        return;
    }
    let y = (target_px / px(1.)).max(0.0);
    let ix = row_tops[..row_count]
        .partition_point(|&top| top <= y)
        .saturating_sub(1)
        .min(row_count - 1);
    let offset_in_item = px((y - row_tops[ix]).max(0.0));
    list_state.scroll_to(ListOffset {
        item_ix: ix,
        offset_in_item,
    });
}

/// Scrolls a variable-height [`ListState`] just enough to show the whole row at `row_ix`.
pub fn reveal_list_row(list_state: &ListState, row_tops: &[f32], row_ix: usize) {
    let (Some(&top), Some(&bottom)) = (row_tops.get(row_ix), row_tops.get(row_ix + 1)) else {
        return;
    };
    let metrics = variable_list_scroll_metrics(list_state, row_tops, 0);
    if px(top) < metrics.scroll_px {
        scroll_list_to_px(list_state, row_tops, px(top));
    } else if px(bottom) > metrics.scroll_px + metrics.viewport_height {
        scroll_list_to_px(list_state, row_tops, px(bottom) - metrics.viewport_height);
    }
}

/// Renders a synchronized vertical scrollbar for a variable-height GPUI [`ListState`] whose item
/// heights are known ahead of time (`row_tops`).
pub fn variable_list_scrollbar(
    list_state: ListState,
    drag: Rc<RefCell<ScrollbarDrag>>,
    row_tops: Arc<Vec<f32>>,
    fallback_visible: usize,
    width: Pixels,
    theme: &Theme,
) -> impl IntoElement {
    let thumb_color = theme.border_strong;
    let thumb_hover_color = theme.text_muted;

    let drag_for_prepaint = Rc::clone(&drag);
    let drag_for_paint = drag;

    div().w(width).h_full().child(
        canvas(
            move |track_bounds, window, _cx| {
                drag_for_prepaint.borrow_mut().track_bounds = track_bounds;
                window.insert_hitbox(track_bounds, HitboxBehavior::Normal)
            },
            move |track_bounds, hitbox, window, _cx| {
                let track_bounds = thumb_lane(track_bounds);
                let metrics =
                    variable_list_scroll_metrics(&list_state, &row_tops, fallback_visible);
                if !metrics.can_scroll {
                    drag_for_paint.borrow_mut().is_dragging = false;
                    return;
                }

                let (thumb_top, thumb_h, _) =
                    thumb_geometry(track_bounds, metrics.thumb_ratio, metrics.scroll_ratio);
                let thumb_bounds = Bounds::new(
                    point(track_bounds.left(), thumb_top),
                    size(track_bounds.size.width, thumb_h),
                );

                let is_dragging = drag_for_paint.borrow().is_dragging;
                let is_hovered =
                    hitbox.is_hovered(window) && thumb_bounds.contains(&window.mouse_position());
                drag_for_paint.borrow_mut().is_hovered = is_hovered;

                if hitbox.is_hovered(window) || is_dragging {
                    window.set_cursor_style(CursorStyle::Arrow, &hitbox);
                }

                let color = if is_dragging || is_hovered {
                    thumb_hover_color
                } else {
                    thumb_color
                };
                window.paint_quad(
                    fill(thumb_quad(thumb_bounds), color).corner_radii(THUMB_WIDTH / 2.),
                );

                let current_view = window.current_view();

                let list_down = list_state.clone();
                let tops_down = Arc::clone(&row_tops);
                let drag_down = Rc::clone(&drag_for_paint);
                let hitbox_down = hitbox.clone();
                window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                    if phase == DispatchPhase::Bubble
                        && event.button == MouseButton::Left
                        && hitbox_down.is_hovered(window)
                    {
                        cx.stop_propagation();
                        let cur =
                            variable_list_scroll_metrics(&list_down, &tops_down, fallback_visible);
                        if !cur.can_scroll {
                            return;
                        }
                        let (cur_thumb_top, cur_thumb_h, cur_usable_h) =
                            thumb_geometry(track_bounds, cur.thumb_ratio, cur.scroll_ratio);
                        let on_thumb = event.position.y >= cur_thumb_top
                            && event.position.y <= cur_thumb_top + cur_thumb_h;

                        let start_scroll_px = if on_thumb {
                            cur.scroll_px
                        } else {
                            let click_y = event.position.y - track_bounds.top();
                            let target_top =
                                (click_y - cur_thumb_h / 2.0).clamp(px(0.), cur_usable_h);
                            let ratio = if cur_usable_h > px(0.) {
                                target_top / cur_usable_h
                            } else {
                                0.0
                            };
                            let target_scroll_px = cur.max_scroll_px * ratio;
                            scroll_list_to_px(&list_down, &tops_down, target_scroll_px);
                            target_scroll_px
                        };

                        let mut d = drag_down.borrow_mut();
                        d.is_dragging = true;
                        d.drag_start_y = event.position.y;
                        d.drag_start_scroll_px = start_scroll_px;
                        cx.notify(current_view);
                    }
                });

                let list_move = list_state;
                let tops_move = row_tops;
                let drag_move = Rc::clone(&drag_for_paint);
                let hitbox_move = hitbox;
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    let is_dragging = drag_move.borrow().is_dragging;
                    if is_dragging {
                        if phase != DispatchPhase::Capture {
                            return;
                        }
                        if event.pressed_button != Some(MouseButton::Left) {
                            drag_move.borrow_mut().is_dragging = false;
                            cx.notify(current_view);
                            return;
                        }
                        cx.stop_propagation();
                        let cur =
                            variable_list_scroll_metrics(&list_move, &tops_move, fallback_visible);
                        if !cur.can_scroll {
                            return;
                        }
                        let (_, _, cur_usable_h) =
                            thumb_geometry(track_bounds, cur.thumb_ratio, cur.scroll_ratio);
                        if cur_usable_h <= px(0.) {
                            return;
                        }
                        let d = drag_move.borrow();
                        let delta_y = event.position.y - d.drag_start_y;
                        let delta_ratio = delta_y / cur_usable_h;
                        let new_scroll_px = (d.drag_start_scroll_px
                            + cur.max_scroll_px * delta_ratio)
                            .clamp(px(0.), cur.max_scroll_px);
                        drop(d);
                        scroll_list_to_px(&list_move, &tops_move, new_scroll_px);
                        cx.notify(current_view);
                    } else if phase == DispatchPhase::Bubble {
                        let now_hovered = hitbox_move.is_hovered(window)
                            && thumb_bounds.contains(&event.position);
                        let mut d = drag_move.borrow_mut();
                        if d.is_hovered != now_hovered {
                            d.is_hovered = now_hovered;
                            cx.notify(current_view);
                        }
                    }
                });

                let drag_up = drag_for_paint;
                window.on_mouse_event(move |event: &MouseUpEvent, phase, _window, cx| {
                    if phase == DispatchPhase::Capture
                        && event.button == MouseButton::Left
                        && drag_up.borrow().is_dragging
                    {
                        drag_up.borrow_mut().is_dragging = false;
                        cx.notify(current_view);
                    }
                });
            },
        )
        .size_full(),
    )
}

/// A draggable vertical scrollbar view.
pub struct Scrollbar {
    pub state: ScrollbarState,
    pub track_color: Rgba,
    pub thumb_color: Rgba,
    pub thumb_hover_color: Rgba,
    pub width: Pixels,
}

impl Default for Scrollbar {
    fn default() -> Self {
        let theme = Theme::default();
        Self {
            state: ScrollbarState::default(),
            track_color: transparent_black().into(),
            thumb_color: theme.border_strong,
            thumb_hover_color: theme.text_muted,
            width: px(8.),
        }
    }
}

impl Scrollbar {
    pub fn new(state: ScrollbarState) -> Self {
        Self {
            state,
            ..Default::default()
        }
    }

    pub fn width(mut self, width: Pixels) -> Self {
        self.width = width;
        self
    }
}

fn scroll_handle_metrics(handle: &ScrollHandle) -> UniformListScrollMetrics {
    let viewport_height = handle.bounds().size.height.max(px(0.));
    let max_scroll_px = handle.max_offset().height.max(px(0.));
    let content_height = viewport_height + max_scroll_px;
    let scroll_px = (-handle.offset().y).clamp(px(0.), max_scroll_px);
    let can_scroll = viewport_height > px(0.) && max_scroll_px > px(0.);
    let thumb_ratio = if !can_scroll || content_height <= px(0.) {
        1.0
    } else {
        (viewport_height / content_height).clamp(0.08, 1.0)
    };
    let scroll_ratio = if !can_scroll {
        0.0
    } else if max_scroll_px - scroll_px <= px(0.05) {
        1.0
    } else {
        (scroll_px / max_scroll_px).clamp(0.0, 1.0)
    };

    UniformListScrollMetrics {
        viewport_height,
        content_height,
        scroll_px,
        max_scroll_px,
        visible_items: 0,
        current_top: 0,
        thumb_ratio,
        scroll_ratio,
        can_scroll,
    }
}

/// Renders a synchronized draggable vertical scrollbar for any `overflow_y_scroll` container
/// tracked by a GPUI [`ScrollHandle`].
pub fn scroll_handle_scrollbar(
    scroll_handle: ScrollHandle,
    drag: Rc<RefCell<ScrollbarDrag>>,
    width: Pixels,
    theme: &Theme,
) -> impl IntoElement {
    let thumb_color = theme.border_strong;
    let thumb_hover_color = theme.text_muted;

    let drag_for_prepaint = Rc::clone(&drag);
    let drag_for_paint = drag;

    div().w(width).h_full().child(
        canvas(
            move |track_bounds, window, _cx| {
                drag_for_prepaint.borrow_mut().track_bounds = track_bounds;
                window.insert_hitbox(track_bounds, HitboxBehavior::Normal)
            },
            move |track_bounds, hitbox, window, _cx| {
                let track_bounds = thumb_lane(track_bounds);
                let metrics = scroll_handle_metrics(&scroll_handle);
                if !metrics.can_scroll {
                    drag_for_paint.borrow_mut().is_dragging = false;
                    return;
                }

                let (thumb_top, thumb_h, _) =
                    thumb_geometry(track_bounds, metrics.thumb_ratio, metrics.scroll_ratio);
                let thumb_bounds = Bounds::new(
                    point(track_bounds.left(), thumb_top),
                    size(track_bounds.size.width, thumb_h),
                );

                let is_dragging = drag_for_paint.borrow().is_dragging;
                let is_hovered =
                    hitbox.is_hovered(window) && thumb_bounds.contains(&window.mouse_position());
                drag_for_paint.borrow_mut().is_hovered = is_hovered;

                if hitbox.is_hovered(window) || is_dragging {
                    window.set_cursor_style(CursorStyle::Arrow, &hitbox);
                }

                let color = if is_dragging || is_hovered {
                    thumb_hover_color
                } else {
                    thumb_color
                };
                window.paint_quad(
                    fill(thumb_quad(thumb_bounds), color).corner_radii(THUMB_WIDTH / 2.),
                );

                let current_view = window.current_view();

                let scroll_down = scroll_handle.clone();
                let drag_down = Rc::clone(&drag_for_paint);
                let hitbox_down = hitbox.clone();
                window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                    if phase == DispatchPhase::Bubble
                        && event.button == MouseButton::Left
                        && hitbox_down.is_hovered(window)
                    {
                        cx.stop_propagation();
                        let cur = scroll_handle_metrics(&scroll_down);
                        if !cur.can_scroll {
                            return;
                        }
                        let (cur_thumb_top, cur_thumb_h, cur_usable_h) =
                            thumb_geometry(track_bounds, cur.thumb_ratio, cur.scroll_ratio);
                        let on_thumb = event.position.y >= cur_thumb_top
                            && event.position.y <= cur_thumb_top + cur_thumb_h;

                        let start_scroll_px = if on_thumb {
                            cur.scroll_px
                        } else {
                            let click_y = event.position.y - track_bounds.top();
                            let target_top =
                                (click_y - cur_thumb_h / 2.0).clamp(px(0.), cur_usable_h);
                            let ratio = if cur_usable_h > px(0.) {
                                target_top / cur_usable_h
                            } else {
                                0.0
                            };
                            let target_scroll_px = cur.max_scroll_px * ratio;
                            let x = scroll_down.offset().x;
                            scroll_down.set_offset(point(x, -target_scroll_px));
                            target_scroll_px
                        };

                        let mut d = drag_down.borrow_mut();
                        d.is_dragging = true;
                        d.drag_start_y = event.position.y;
                        d.drag_start_scroll_px = start_scroll_px;
                        cx.notify(current_view);
                    }
                });

                let scroll_move = scroll_handle;
                let drag_move = Rc::clone(&drag_for_paint);
                let hitbox_move = hitbox;
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    let is_dragging = drag_move.borrow().is_dragging;
                    if is_dragging {
                        if phase != DispatchPhase::Capture {
                            return;
                        }
                        if event.pressed_button != Some(MouseButton::Left) {
                            drag_move.borrow_mut().is_dragging = false;
                            cx.notify(current_view);
                            return;
                        }
                        cx.stop_propagation();
                        let cur = scroll_handle_metrics(&scroll_move);
                        if !cur.can_scroll {
                            return;
                        }
                        let (_, _, cur_usable_h) =
                            thumb_geometry(track_bounds, cur.thumb_ratio, cur.scroll_ratio);
                        if cur_usable_h <= px(0.) {
                            return;
                        }
                        let d = drag_move.borrow();
                        let delta_y = event.position.y - d.drag_start_y;
                        let delta_ratio = delta_y / cur_usable_h;
                        let new_scroll_px = (d.drag_start_scroll_px
                            + cur.max_scroll_px * delta_ratio)
                            .clamp(px(0.), cur.max_scroll_px);
                        drop(d);
                        let x = scroll_move.offset().x;
                        scroll_move.set_offset(point(x, -new_scroll_px));
                        cx.notify(current_view);
                    } else if phase == DispatchPhase::Bubble {
                        let now_hovered = hitbox_move.is_hovered(window)
                            && thumb_bounds.contains(&event.position);
                        let mut d = drag_move.borrow_mut();
                        if d.is_hovered != now_hovered {
                            d.is_hovered = now_hovered;
                            cx.notify(current_view);
                        }
                    }
                });

                let drag_up = drag_for_paint;
                window.on_mouse_event(move |event: &MouseUpEvent, phase, _window, cx| {
                    if phase == DispatchPhase::Capture
                        && event.button == MouseButton::Left
                        && drag_up.borrow().is_dragging
                    {
                        drag_up.borrow_mut().is_dragging = false;
                        cx.notify(current_view);
                    }
                });
            },
        )
        .size_full(),
    )
}

impl Render for Scrollbar {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        if !self.state.can_scroll() {
            return div().w(self.width).h_full();
        }

        let thumb_ratio = self.state.thumb_ratio();
        let scroll_ratio = self.state.scroll_ratio();

        div()
            .w(self.width)
            .h_full()
            .bg(self.track_color)
            .rounded_sm()
            .relative()
            .child(
                div()
                    .w_full()
                    .h(relative(thumb_ratio))
                    .top(relative(scroll_ratio * (1.0 - thumb_ratio)))
                    .rounded_sm()
                    .bg(self.thumb_color)
                    .hover(|s| s.bg(self.thumb_hover_color))
                    .cursor(CursorStyle::Arrow),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::SHEET_BORDER;
    use crate::tokens::radius;

    // gpui clips children to a rectangle, so nothing else keeps the thumb inside the corner.
    #[test]
    fn the_thumb_at_the_end_of_its_lane_stays_inside_the_sheets_corner() {
        let track = Bounds::new(point(px(90.), px(0.)), size(px(10.), px(100.)));
        let lane = thumb_lane(track);
        let (top, height, _) = thumb_geometry(lane, 0.2, 1.0);
        let thumb = thumb_quad(Bounds::new(
            point(lane.left(), top),
            size(lane.size.width, height),
        ));
        assert!(thumb.left() >= track.left() && thumb.right() <= track.right());

        let corner = radius::PANEL - SHEET_BORDER;
        let cap = THUMB_WIDTH / 2.;
        let from_centre = |x: Pixels, y: Pixels| {
            let dx = (x - (track.right() - corner)) / px(1.);
            let dy = (y - (track.bottom() - corner)) / px(1.);
            px(dx.hypot(dy))
        };
        let reach = from_centre(thumb.right() - cap, thumb.bottom() - cap) + cap;
        assert!(reach <= corner, "the thumb reaches {reach:?} of {corner:?}");
    }
}
