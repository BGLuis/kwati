//! Trash browser view (#63).
//!
//! Lists trashed items with their original location and deletion date, lets the user
//! restore selected items (reporting destination conflicts without overwriting), and
//! offers Empty Trash behind a destructive confirmation dialog.

use std::cell::RefCell;
use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Instant;

use gpui::{
    div, prelude::*, px, transparent_black, uniform_list, App, Context, CursorStyle, Entity,
    EventEmitter, FocusHandle, Focusable, KeyDownEvent, MouseButton, MouseDownEvent, Pixels,
    ScrollStrategy, UniformListScrollHandle, Window,
};
use kwati_core::grouping::local_today;
use kwati_core::{format_date, Local, NaiveDate, SortDirection, TimeZone, TrashItem};

use crate::actions::navigation::{
    ClearSelection, GoBack, PageDown, PageUp, Refresh, SelectAll, SelectFirst, SelectLast,
    SelectNext, SelectPrevious,
};
use crate::actions::operations::{
    apply_restore_trash_outcome, restore_trash_items_op, RestoreTrashOutcome,
};
use crate::components::interactive::{cycle_focus_handles, focus_ring_color};
use crate::components::{
    animated_icon_sized, icon_for_entry, rescale_scroll_y, resolve_icon_color, resolved_icon,
    uniform_list_scroll_metrics, uniform_list_scrollbar, Ellipsize, IconMotion, IconName,
    ScrollbarDrag, ScrollbarState, SpecialFolders,
};
use crate::motion::{
    color_lerp, is_reduced_motion, lerp_f32, request_frame_if_active, Curve, MotionKind,
    MotionTracker, INSTANT, PRESS_SCALE,
};
use crate::state::{AppState, TrashSortColumn};
use crate::theme::Theme;
use crate::tokens::{radius, size, space, Fonts, TextRole};
use crate::views::list_view::{sheet_scrollbar_lane, ROW_CONTENT_INSET};

/// Events emitted by [`TrashView`] to [`super::MainView`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrashViewEvent {
    ConfirmEmptyTrash {
        items: Vec<TrashItem>,
    },
    RestoreConflict {
        item_name: String,
        destination: PathBuf,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum TrashMotionKey {
    Hover(OsString),
    Press(OsString),
    SelectBg(OsString),
    FocusRing(OsString),
    HeaderHover(u8),
}

const DATE_COLUMN: Pixels = px(140.);
const SCROLLBAR_WIDTH: Pixels = size::ROW_INSET;
const ACTION_BAR_HEIGHT: Pixels = px(32.);
/// Items that `pageup` and `pagedown` pass.
const PAGE_SIZE: usize = 20;

/// Text of the deletion date column, as seen in `tz` on the day `today`.
pub fn deleted_text<Tz: TimeZone>(item: &TrashItem, today: NaiveDate, tz: &Tz) -> String {
    format_date(item.deleted_at(), today, tz)
}

/// View rendering system trash items with Restore and Empty Trash controls.
pub struct TrashView {
    pub app_state: Entity<AppState>,
    pub focus_handle: FocusHandle,
    restore_focus_handle: FocusHandle,
    empty_focus_handle: FocusHandle,
    pub scroll_handle: UniformListScrollHandle,
    row_height: Pixels,
    pub scrollbar_state: ScrollbarState,
    pub scrollbar_drag: Rc<RefCell<ScrollbarDrag>>,
    hovered_id: Option<OsString>,
    pressed_id: Option<OsString>,
    hovered_header: Option<u8>,
    hovered_button: Option<u8>,
    pending_restore: bool,
    op_generation: u64,
    motion: MotionTracker<TrashMotionKey>,
    requested_frame_in_render: bool,
    animation_frame_requests: usize,
}

impl EventEmitter<TrashViewEvent> for TrashView {}

impl Focusable for TrashView {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl TrashView {
    pub fn new(app_state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let row_height = size::list_row(app_state.read(cx).settings.list_density);
        Self {
            app_state,
            focus_handle: cx.focus_handle(),
            restore_focus_handle: cx.focus_handle(),
            empty_focus_handle: cx.focus_handle(),
            scroll_handle: UniformListScrollHandle::new(),
            row_height,
            scrollbar_state: ScrollbarState::default(),
            scrollbar_drag: Rc::new(RefCell::new(ScrollbarDrag::default())),
            hovered_id: None,
            pressed_id: None,
            hovered_header: None,
            hovered_button: None,
            pending_restore: false,
            op_generation: 0,
            motion: MotionTracker::new(),
            requested_frame_in_render: false,
            animation_frame_requests: 0,
        }
    }

    pub fn animation_frame_requests(&self) -> usize {
        self.animation_frame_requests
    }

    pub fn row_select_value(&self, id: &OsStr, now: Instant, reduced: bool) -> f32 {
        self.motion.scalar_or(
            &TrashMotionKey::SelectBg(id.to_os_string()),
            0.0,
            now,
            reduced,
        )
    }

    pub fn scroll_to_item(&self, ix: usize) {
        self.scroll_handle.scroll_to_item(ix, ScrollStrategy::Top);
    }

    pub fn scroll_to_top(&self) {
        self.scroll_handle
            .scroll_to_item_strict(0, ScrollStrategy::Top);
    }

    pub fn scroll_to_bottom(&self) {
        let total = self.scrollbar_state.total_items;
        if total > 0 {
            self.scroll_handle
                .scroll_to_item_strict(total.saturating_sub(1), ScrollStrategy::Bottom);
        }
    }

    fn update_selection(
        &mut self,
        cx: &mut Context<Self>,
        select: impl FnOnce(&mut AppState) -> Option<usize>,
        after: impl FnOnce(&Self, usize),
    ) {
        let new_ix = self.app_state.update(cx, |state, cx| {
            let prev = state.selected_trash_index();
            let ix = select(state);
            if ix.is_some() && ix != prev {
                cx.notify();
            }
            ix
        });
        if let Some(ix) = new_ix {
            after(self, ix);
        }
        cx.notify();
    }

    pub fn select_next(&mut self, cx: &mut Context<Self>) {
        self.update_selection(cx, AppState::select_next_trash, Self::scroll_to_item);
    }

    pub fn select_previous(&mut self, cx: &mut Context<Self>) {
        self.update_selection(cx, AppState::select_previous_trash, Self::scroll_to_item);
    }

    pub fn select_first(&mut self, cx: &mut Context<Self>) {
        self.update_selection(cx, AppState::select_first_trash, |this, _| {
            this.scroll_to_top()
        });
    }

    pub fn select_last(&mut self, cx: &mut Context<Self>) {
        self.update_selection(cx, AppState::select_last_trash, |this, _| {
            this.scroll_to_bottom()
        });
    }

    pub fn select_page_up(&mut self, cx: &mut Context<Self>) {
        self.update_selection(
            cx,
            |s| s.select_page_up_trash(PAGE_SIZE),
            Self::scroll_to_item,
        );
    }

    pub fn select_page_down(&mut self, cx: &mut Context<Self>) {
        self.update_selection(
            cx,
            |s| s.select_page_down_trash(PAGE_SIZE),
            Self::scroll_to_item,
        );
    }

    fn shift_extend_selection(&mut self, key: &str, cx: &mut Context<Self>) {
        let state = self.app_state.read(cx);
        let Some(last) = state.trash_items.len().checked_sub(1) else {
            return;
        };
        let cursor = state.trash_cursor_index();
        let target = match key {
            "home" => 0,
            "end" => last,
            "pageup" => cursor.map_or(0, |ix| ix.saturating_sub(PAGE_SIZE)),
            "pagedown" => (cursor.unwrap_or(0) + PAGE_SIZE).min(last),
            "up" => cursor.map_or(last, |ix| ix.saturating_sub(1)),
            _ => cursor.map_or(0, |ix| (ix + 1).min(last)),
        };
        self.app_state.update(cx, |state, cx| {
            state.select_trash_range_to(target, false);
            cx.notify();
        });
        match key {
            "home" => self.scroll_to_top(),
            "end" => self.scroll_to_bottom(),
            _ => self.scroll_to_item(target),
        }
        cx.notify();
    }

    pub fn select_all(&mut self, cx: &mut Context<Self>) {
        self.app_state.update(cx, |state, cx| {
            state.select_all_trash_items();
            cx.notify();
        });
        cx.notify();
    }

    pub fn clear_selection(&mut self, cx: &mut Context<Self>) {
        self.app_state.update(cx, |state, cx| {
            if state.clear_trash_selection() {
                cx.notify();
            }
        });
        cx.notify();
    }

    fn on_row_click(
        &mut self,
        ix: usize,
        id: OsString,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_handle.focus(window);
        cx.stop_propagation();
        if event.button != MouseButton::Left {
            return;
        }
        self.app_state.update(cx, |state, cx| {
            if event.modifiers.shift {
                state.select_trash_range_to(ix, event.modifiers.secondary());
                cx.notify();
            } else if event.modifiers.secondary() {
                state.toggle_trash_item(id);
                cx.notify();
            } else if state.trash_selection.len() != 1
                || !state.trash_selection.contains(&id)
                || state.trash_selection_anchor.as_ref() != Some(&id)
            {
                state.select_trash_only(id);
                cx.notify();
            }
        });
        cx.notify();
    }

    /// Restores the currently selected trash items on the background executor.
    pub fn restore_selected(&mut self, cx: &mut Context<Self>) {
        if self.pending_restore {
            return;
        }
        let selected = self.app_state.read(cx).selected_trash_items();
        if selected.is_empty() {
            return;
        }

        self.pending_restore = true;
        self.op_generation = self.op_generation.wrapping_add(1);
        let gen = self.op_generation;
        cx.notify();

        let items_bg = selected.clone();
        cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move { restore_trash_items_op(&items_bg) })
                .await;

            let _ = this.update(cx, |this, cx| {
                if this.op_generation != gen {
                    return;
                }
                this.pending_restore = false;
                this.app_state.update(cx, |state, cx| {
                    apply_restore_trash_outcome(state, &selected, &outcome);
                    cx.notify();
                });
                if let RestoreTrashOutcome::Conflict {
                    item_name,
                    destination,
                } = outcome
                {
                    cx.emit(TrashViewEvent::RestoreConflict {
                        item_name,
                        destination,
                    });
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Emits [`TrashViewEvent::ConfirmEmptyTrash`] so [`super::MainView`] opens the confirmation modal.
    pub fn request_empty_trash(&mut self, cx: &mut Context<Self>) {
        if self.pending_restore {
            return;
        }
        let items = (*self.app_state.read(cx).trash_items).clone();
        if items.is_empty() {
            return;
        }
        cx.emit(TrashViewEvent::ConfirmEmptyTrash { items });
    }

    /// Whether the selected items can be restored, and whether the trash can be emptied.
    fn enabled_buttons(&self, cx: &App) -> (bool, bool) {
        let state = self.app_state.read(cx);
        let is_idle = !state.trash_loading && !self.pending_restore;
        (
            is_idle && !state.trash_selection.is_empty(),
            is_idle && !state.trash_items.is_empty(),
        )
    }

    /// The list and the buttons on screen, in the order that `Tab` goes through them.
    pub fn tab_order(&self, cx: &App) -> Vec<FocusHandle> {
        let (can_restore, can_empty) = self.enabled_buttons(cx);
        let mut handles = vec![self.focus_handle.clone()];
        if can_restore {
            handles.push(self.restore_focus_handle.clone());
        }
        if can_empty {
            handles.push(self.empty_focus_handle.clone());
        }
        handles
    }

    fn on_sort_column_click(&mut self, column: TrashSortColumn, cx: &mut Context<Self>) {
        self.app_state.update(cx, |state, cx| {
            state.toggle_trash_sort(column);
            cx.notify();
        });
        cx.notify();
    }
}

impl Render for TrashView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx);
        let fonts = Fonts::get(cx);
        let now = Instant::now();
        let today = local_today();

        let (
            items,
            selection,
            sort_column,
            sort_direction,
            trash_loading,
            reduced,
            focused_id,
            icon_prefs,
            icon_resolver,
            row_height,
        ) = {
            let state = self.app_state.read(cx);
            let focused_id = state.trash_selection_anchor.clone().or_else(|| {
                state
                    .selected_trash_index()
                    .and_then(|ix| state.trash_items.get(ix))
                    .map(|item| item.id.clone())
            });
            (
                state.trash_items.clone(),
                state.trash_selection.clone(),
                state.trash_sort_column,
                state.trash_sort_direction,
                state.trash_loading,
                is_reduced_motion(state.settings.motion_preference),
                focused_id,
                state.icon_config.active.clone(),
                state.icon_resolver.clone(),
                size::list_row(state.settings.list_density),
            )
        };
        if row_height != self.row_height {
            rescale_scroll_y(
                &self.scroll_handle.0.borrow().base_handle,
                self.row_height,
                row_height,
            );
            self.row_height = row_height;
        }

        let item_count = items.len();
        let selected_count = selection.len();
        let scroll_metrics =
            uniform_list_scroll_metrics(&self.scroll_handle, row_height, item_count, 25);
        self.scrollbar_state.set_metrics(
            item_count,
            scroll_metrics.visible_items,
            scroll_metrics.current_top,
        );
        self.scrollbar_state.is_dragging = self.scrollbar_drag.borrow().is_dragging;

        let view_focused = self.focus_handle.is_focused(window);
        let can_restore = selected_count > 0 && !trash_loading && !self.pending_restore;
        let can_empty = item_count > 0 && !trash_loading && !self.pending_restore;

        let header_hovers = [
            self.motion.step_scalar(
                TrashMotionKey::HeaderHover(0),
                0.0,
                if self.hovered_header == Some(0) {
                    1.0
                } else {
                    0.0
                },
                INSTANT,
                Curve::EaseOut,
                MotionKind::OpacityOrColor,
                now,
                reduced,
            ),
            self.motion.step_scalar(
                TrashMotionKey::HeaderHover(1),
                0.0,
                if self.hovered_header == Some(1) {
                    1.0
                } else {
                    0.0
                },
                INSTANT,
                Curve::EaseOut,
                MotionKind::OpacityOrColor,
                now,
                reduced,
            ),
            self.motion.step_scalar(
                TrashMotionKey::HeaderHover(2),
                0.0,
                if self.hovered_header == Some(2) {
                    1.0
                } else {
                    0.0
                },
                INSTANT,
                Curve::EaseOut,
                MotionKind::OpacityOrColor,
                now,
                reduced,
            ),
        ];

        let sort_indicator = |col: TrashSortColumn| -> &'static str {
            if sort_column == col {
                match sort_direction {
                    SortDirection::Ascending => " ▲",
                    SortDirection::Descending => " ▼",
                }
            } else {
                ""
            }
        };

        let items_clone = items.clone();
        let selection_clone: HashSet<OsString> = selection;
        let (row_selected, row_hover, row_text, row_muted) = (
            theme.selection,
            theme.surface_raised,
            theme.text,
            theme.text_muted,
        );
        let row_fonts = fonts.clone();
        let theme_for_rows = theme;

        let body: gpui::AnyElement = if item_count == 0 {
            div()
                .flex_1()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(space::S8)
                .text_body()
                .text_color(theme.text_muted)
                .child(animated_icon_sized(
                    IconName::Trash,
                    IconMotion::Rest,
                    size::ICON * 2.0,
                    theme.text_muted,
                ))
                .child(if trash_loading {
                    "Carregando lixeira..."
                } else {
                    "A lixeira está vazia."
                })
                .into_any_element()
        } else {
            div()
                .relative()
                .flex()
                .flex_row()
                .flex_1()
                .size_full()
                .overflow_hidden()
                .child(
                    div().relative().flex_1().h_full().child(
                        uniform_list(
                            "trash_entries",
                            item_count,
                            cx.processor(
                                move |this: &mut TrashView,
                                      range: std::ops::Range<usize>,
                                      window,
                                      cx| {
                                    let mut rows: Vec<gpui::AnyElement> = Vec::new();
                                    for ix in range {
                                        if let Some(item) = items_clone.get(ix) {
                                            let id = item.id.clone();
                                            let is_selected = selection_clone.contains(&id);
                                            let is_focused_row =
                                                view_focused && focused_id.as_ref() == Some(&id);
                                            let is_hovered = this.hovered_id.as_ref() == Some(&id);
                                            let is_pressed = this.pressed_id.as_ref() == Some(&id);
                                            let name = item.display_name();
                                            let origin =
                                                item.original_parent.to_string_lossy().into_owned();
                                            let deleted_str = deleted_text(item, today, &Local);

                                            let has_scalars = this.motion.has_scalars();
                                            let hover_t = if is_hovered || has_scalars {
                                                this.motion.step_scalar_or_zero(
                                                    TrashMotionKey::Hover(id.clone()),
                                                    if is_hovered { 1.0 } else { 0.0 },
                                                    INSTANT,
                                                    Curve::EaseOut,
                                                    MotionKind::OpacityOrColor,
                                                    now,
                                                    reduced,
                                                )
                                            } else {
                                                0.0
                                            };
                                            let press_t = if is_pressed || has_scalars {
                                                this.motion.step_scalar_or_zero(
                                                    TrashMotionKey::Press(id.clone()),
                                                    if is_pressed { 1.0 } else { 0.0 },
                                                    INSTANT,
                                                    Curve::Spring,
                                                    MotionKind::MovementOrScale,
                                                    now,
                                                    reduced,
                                                )
                                            } else {
                                                0.0
                                            };
                                            let select_t = if is_selected || has_scalars {
                                                this.motion.step_scalar_or_zero(
                                                    TrashMotionKey::SelectBg(id.clone()),
                                                    if is_selected { 1.0 } else { 0.0 },
                                                    INSTANT,
                                                    Curve::EaseOut,
                                                    MotionKind::OpacityOrColor,
                                                    now,
                                                    reduced,
                                                )
                                            } else {
                                                0.0
                                            };
                                            let focus_t = if is_focused_row || has_scalars {
                                                this.motion.step_scalar_or_zero(
                                                    TrashMotionKey::FocusRing(id.clone()),
                                                    if is_focused_row { 1.0 } else { 0.0 },
                                                    INSTANT,
                                                    Curve::Spring,
                                                    MotionKind::OpacityOrColor,
                                                    now,
                                                    reduced,
                                                )
                                            } else {
                                                0.0
                                            };

                                            let base_hover =
                                                color_lerp(transparent_black(), row_hover, hover_t);
                                            let bg = color_lerp(base_hover, row_selected, select_t);
                                            let border_col = focus_ring_color(
                                                transparent_black(),
                                                focus_t,
                                                &theme_for_rows,
                                            );
                                            let icon_scale = if reduced {
                                                1.0
                                            } else {
                                                lerp_f32(1.0, PRESS_SCALE, press_t)
                                            };

                                            let id_hover = id.clone();
                                            let id_press = id.clone();
                                            let id_click = id.clone();

                                            rows.push(
                                                div()
                                                    .id(ix)
                                                    .flex()
                                                    .flex_row()
                                                    .w_full()
                                                    .h(row_height)
                                                    .px(space::S8)
                                                    .gap(space::S8)
                                                    .rounded(radius::CONTROL)
                                                    .border_1()
                                                    .border_color(border_col)
                                                    .bg(bg)
                                                    .items_center()
                                                    .cursor_pointer()
                                                    .text_body()
                                                    .text_color(row_text)
                                                    .on_hover(cx.listener(
                                                        move |this, hovered, _, cx| {
                                                            if *hovered {
                                                                this.hovered_id =
                                                                    Some(id_hover.clone());
                                                                cx.notify();
                                                            } else if this.hovered_id.as_ref()
                                                                == Some(&id_hover)
                                                            {
                                                                this.hovered_id = None;
                                                                this.pressed_id = None;
                                                                cx.notify();
                                                            }
                                                        },
                                                    ))
                                                    .on_mouse_down(
                                                        MouseButton::Left,
                                                        cx.listener(
                                                            move |this,
                                                                  event: &MouseDownEvent,
                                                                  window,
                                                                  cx| {
                                                                this.pressed_id =
                                                                    Some(id_press.clone());
                                                                this.on_row_click(
                                                                    ix,
                                                                    id_click.clone(),
                                                                    event,
                                                                    window,
                                                                    cx,
                                                                );
                                                            },
                                                        ),
                                                    )
                                                    .on_mouse_up(
                                                        MouseButton::Left,
                                                        cx.listener(move |this, _, _, cx| {
                                                            if this.pressed_id.is_some() {
                                                                this.pressed_id = None;
                                                                cx.notify();
                                                            }
                                                        }),
                                                    )
                                                    .on_mouse_up_out(
                                                        MouseButton::Left,
                                                        cx.listener(move |this, _, _, cx| {
                                                            if this.pressed_id.is_some() {
                                                                this.pressed_id = None;
                                                                cx.notify();
                                                            }
                                                        }),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .flex()
                                                            .items_center()
                                                            .gap(space::S8)
                                                            .child({
                                                                let item_icon = icon_for_entry(
                                                                    &PathBuf::from(&item.name),
                                                                    false,
                                                                    true,
                                                                    &SpecialFolders::default(),
                                                                );
                                                                let item_col = resolve_icon_color(
                                                                    item_icon.key_name(),
                                                                    &icon_prefs,
                                                                    &theme_for_rows,
                                                                );
                                                                resolved_icon(
                                                                    item_icon,
                                                                    IconMotion::Rest,
                                                                    size::ICON * icon_scale,
                                                                    item_col,
                                                                    &icon_prefs,
                                                                    &icon_resolver,
                                                                )
                                                            })
                                                            .child(div().flex_1().ellipsize().child(name)),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .text_data(&row_fonts)
                                                            .text_color(if is_selected {
                                                                row_text
                                                            } else {
                                                                row_muted
                                                            })
                                                            .ellipsize()
                                                            .child(origin),
                                                    )
                                                    .child(
                                                        div()
                                                            .w(DATE_COLUMN)
                                                            .text_data(&row_fonts)
                                                            .text_color(if is_selected {
                                                                row_text
                                                            } else {
                                                                row_muted
                                                            })
                                                            .child(deleted_str),
                                                    )
                                                    .into_any_element(),
                                            );
                                        }
                                    }
                                    let row_active = this.motion.has_active(now, reduced);
                                    if !this.requested_frame_in_render && row_active {
                                        request_frame_if_active(true, window);
                                        this.requested_frame_in_render = true;
                                        this.animation_frame_requests += 1;
                                    }
                                    rows
                                },
                            ),
                        )
                        .track_scroll(self.scroll_handle.clone())
                        .px(size::ROW_INSET)
                        .size_full(),
                    ),
                )
                .child(sheet_scrollbar_lane().child(uniform_list_scrollbar(
                    self.scroll_handle.clone(),
                    Rc::clone(&self.scrollbar_drag),
                    row_height,
                    item_count,
                    25,
                    SCROLLBAR_WIDTH,
                    &theme,
                )))
                .into_any_element()
        };

        self.motion.prune_settled(now, reduced);
        self.requested_frame_in_render = self.motion.has_active(now, reduced);
        if self.requested_frame_in_render {
            request_frame_if_active(true, window);
            self.animation_frame_requests += 1;
        }

        div()
            .flex()
            .flex_col()
            .size_full()
            .key_context("TrashView")
            .track_focus(&self.focus_handle(cx))
            .on_action(cx.listener(|this, _: &SelectAll, _window, cx| this.select_all(cx)))
            .on_action(
                cx.listener(|this, _: &ClearSelection, _window, cx| this.clear_selection(cx)),
            )
            .on_action(cx.listener(|this, _: &SelectNext, _window, cx| this.select_next(cx)))
            .on_action(
                cx.listener(|this, _: &SelectPrevious, _window, cx| this.select_previous(cx)),
            )
            .on_action(cx.listener(|this, _: &SelectFirst, _window, cx| this.select_first(cx)))
            .on_action(cx.listener(|this, _: &SelectLast, _window, cx| this.select_last(cx)))
            .on_action(cx.listener(|this, _: &PageUp, _window, cx| this.select_page_up(cx)))
            .on_action(cx.listener(|this, _: &PageDown, _window, cx| this.select_page_down(cx)))
            .on_action(cx.listener(|this, _: &GoBack, _window, cx| {
                this.app_state.update(cx, |state, cx| {
                    state.exit_trash();
                    cx.notify();
                });
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &Refresh, _window, cx| {
                this.app_state.update(cx, |state, cx| {
                    state.reload_trash();
                    cx.notify();
                });
                cx.notify();
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let restore_focused = this.restore_focus_handle.is_focused(window);
                let empty_focused = this.empty_focus_handle.is_focused(window);
                let (can_restore, can_empty) = this.enabled_buttons(cx);
                let modifiers = event.keystroke.modifiers;
                match event.keystroke.key.as_str() {
                    "tab" => {
                        let handles = this.tab_order(cx);
                        if handles.len() > 1 {
                            cx.stop_propagation();
                            cycle_focus_handles(&handles, modifiers.shift, window);
                        }
                    }
                    key @ ("down" | "up" | "home" | "end" | "pageup" | "pagedown")
                        if modifiers.shift && !modifiers.secondary() =>
                    {
                        this.shift_extend_selection(key, cx)
                    }
                    "down" => this.select_next(cx),
                    "up" => this.select_previous(cx),
                    "home" => this.select_first(cx),
                    "end" => this.select_last(cx),
                    "pageup" => this.select_page_up(cx),
                    "pagedown" => this.select_page_down(cx),
                    "enter" | "space" if restore_focused && can_restore => {
                        cx.stop_propagation();
                        this.restore_selected(cx);
                    }
                    "enter" | "space" if empty_focused && can_empty => {
                        cx.stop_propagation();
                        this.request_empty_trash(cx);
                    }
                    "enter" => this.restore_selected(cx),
                    "backspace" => {
                        this.app_state.update(cx, |state, cx| {
                            state.exit_trash();
                            cx.notify();
                        });
                        cx.notify();
                    }
                    _ => {}
                }
            }))
            // Action bar
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .h(ACTION_BAR_HEIGHT)
                    .px(size::ROW_INSET + ROW_CONTENT_INSET)
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(space::S8)
                            .child(animated_icon_sized(
                                IconName::Trash,
                                IconMotion::Rest,
                                size::ICON,
                                theme.text,
                            ))
                            .child(
                                div()
                                    .text_body()
                                    .text_color(theme.text)
                                    .child(format!("Lixeira ({item_count})")),
                            ),
                    )
                    .child({
                        let restore_focused = self.restore_focus_handle.is_focused(window);
                        let empty_focused = self.empty_focus_handle.is_focused(window);
                        let restore_hovered = can_restore && self.hovered_button == Some(0);
                        let empty_hovered = can_empty && self.hovered_button == Some(1);
                        let restore_bg = if !can_restore {
                            theme.surface_raised
                        } else if restore_hovered {
                            color_lerp(theme.accent, theme.surface_raised, 0.16).into()
                        } else {
                            theme.accent
                        };
                        let empty_bg = if !can_empty {
                            theme.surface_raised
                        } else if empty_hovered {
                            color_lerp(theme.danger, theme.surface_raised, 0.16).into()
                        } else {
                            theme.danger
                        };
                        div()
                            .flex()
                            .items_center()
                            .gap(space::S8)
                            .child(
                                div()
                                    .id("trash-restore-btn")
                                    .px(space::S8)
                                    .py(space::S4)
                                    .rounded(radius::CONTROL)
                                    .border_1()
                                    .border_color(if can_restore && restore_focused {
                                        focus_ring_color(theme.accent, 1.0, &theme)
                                    } else if can_restore {
                                        theme.accent.into()
                                    } else {
                                        theme.border.into()
                                    })
                                    .bg(restore_bg)
                                    .text_label()
                                    .text_color(if can_restore {
                                        theme.on_accent
                                    } else {
                                        theme.text_muted
                                    })
                                    .cursor(if can_restore {
                                        CursorStyle::PointingHand
                                    } else {
                                        CursorStyle::Arrow
                                    })
                                    .child("Restaurar")
                                    .when(can_restore, |btn| {
                                        btn.track_focus(&self.restore_focus_handle)
                                            .on_hover(cx.listener(|this, hovered, _, cx| {
                                                this.hovered_button =
                                                    if *hovered { Some(0) } else { None };
                                                cx.notify();
                                            }))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.restore_selected(cx);
                                                }),
                                            )
                                    }),
                            )
                            .child(
                                div()
                                    .id("trash-empty-btn")
                                    .flex()
                                    .items_center()
                                    .gap(space::S4)
                                    .px(space::S8)
                                    .py(space::S4)
                                    .rounded(radius::CONTROL)
                                    .border_1()
                                    .border_color(if can_empty && empty_focused {
                                        focus_ring_color(theme.danger, 1.0, &theme)
                                    } else if can_empty {
                                        theme.danger.into()
                                    } else {
                                        theme.border.into()
                                    })
                                    .bg(empty_bg)
                                    .text_label()
                                    .text_color(if can_empty {
                                        theme.on_accent
                                    } else {
                                        theme.text_muted
                                    })
                                    .cursor(if can_empty {
                                        CursorStyle::PointingHand
                                    } else {
                                        CursorStyle::Arrow
                                    })
                                    .child(animated_icon_sized(
                                        IconName::Trash,
                                        IconMotion::Rest,
                                        size::ICON,
                                        if can_empty {
                                            theme.on_accent
                                        } else {
                                            theme.text_muted
                                        },
                                    ))
                                    .child("Esvaziar lixeira")
                                    .when(can_empty, |btn| {
                                        btn.track_focus(&self.empty_focus_handle)
                                            .on_hover(cx.listener(|this, hovered, _, cx| {
                                                this.hovered_button =
                                                    if *hovered { Some(1) } else { None };
                                                cx.notify();
                                            }))
                                            .on_mouse_down(
                                                MouseButton::Left,
                                                cx.listener(|this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.request_empty_trash(cx);
                                                }),
                                            )
                                    }),
                            )
                    }),
            )
            // Column headers
            .child(
                div()
                    .flex()
                    .flex_row()
                    .h(size::ROW)
                    .mx(size::ROW_INSET)
                    .pl(ROW_CONTENT_INSET + size::ICON + space::S8)
                    .pr(ROW_CONTENT_INSET)
                    .gap(space::S8)
                    .items_center()
                    .border_b_1()
                    .border_color(theme.border)
                    .text_color(theme.text_muted)
                    .text_label()
                    .child(
                        div()
                            .id("trash-col-sort-name")
                            .flex_1()
                            .flex()
                            .items_center()
                            .cursor(CursorStyle::PointingHand)
                            .text_color(color_lerp(theme.text_muted, theme.text, header_hovers[0]))
                            .on_hover(cx.listener(|this, hovered, _, cx| {
                                this.hovered_header = if *hovered { Some(0) } else { None };
                                cx.notify();
                            }))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.on_sort_column_click(TrashSortColumn::Name, cx);
                                }),
                            )
                            .child(format!("Nome{}", sort_indicator(TrashSortColumn::Name))),
                    )
                    .child(
                        div()
                            .id("trash-col-sort-origin")
                            .flex_1()
                            .flex()
                            .items_center()
                            .cursor(CursorStyle::PointingHand)
                            .text_color(color_lerp(theme.text_muted, theme.text, header_hovers[1]))
                            .on_hover(cx.listener(|this, hovered, _, cx| {
                                this.hovered_header = if *hovered { Some(1) } else { None };
                                cx.notify();
                            }))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.on_sort_column_click(
                                        TrashSortColumn::OriginalLocation,
                                        cx,
                                    );
                                }),
                            )
                            .child(format!(
                                "Local original{}",
                                sort_indicator(TrashSortColumn::OriginalLocation)
                            )),
                    )
                    .child(
                        div()
                            .id("trash-col-sort-date")
                            .w(DATE_COLUMN)
                            .flex()
                            .items_center()
                            .cursor(CursorStyle::PointingHand)
                            .text_color(color_lerp(theme.text_muted, theme.text, header_hovers[2]))
                            .on_hover(cx.listener(|this, hovered, _, cx| {
                                this.hovered_header = if *hovered { Some(2) } else { None };
                                cx.notify();
                            }))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, _, cx| {
                                    this.on_sort_column_click(TrashSortColumn::DeletedAt, cx);
                                }),
                            )
                            .child(format!(
                                "Excluído em{}",
                                sort_indicator(TrashSortColumn::DeletedAt)
                            )),
                    ),
            )
            .child(body)
    }
}
