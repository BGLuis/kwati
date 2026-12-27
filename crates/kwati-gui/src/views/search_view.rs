//! Search overlay view (#27 local search, #52 remote search).
//!
//! Provides interactive recursive file search for both local and remote locations,
//! background streaming with cancellation, ignore-file toggle (local), depth-limit
//! indicator (remote), and keyboard/mouse result navigation.
//!
//! ## MainView integration (`views/mod.rs`)
//! - Handle global [`ToggleSearch`] (`Ctrl/Cmd+F`) on `MainView`'s root element by
//!   calling `self.search.update(cx, |search, cx| search.toggle(window, cx))` so
//!   pressing `Ctrl/Cmd+F` opens the bar even when collapsed.
//! - Observe `&search` (via `cx.observe_in(&search, window, ...)`) and return focus
//!   to `this.list.read(cx).focus_handle.focus(window)` when `search.read(cx).is_active()`
//!   becomes `false` (unless a dialog is open).
//! - `SearchView` automatically observes `AppState` and calls
//!   [`SearchView::stop_for_location_change`]; `MainView` may also call it explicitly
//!   on location transitions if desired.

use std::cell::RefCell;
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::channel::mpsc;
use futures::StreamExt;

use gpui::{
    actions, div, prelude::*, px, transparent_black, uniform_list, AnyElement, App, Context,
    Entity, FocusHandle, Focusable, FontWeight, KeyBinding, KeyDownEvent, MouseButton, Pixels,
    ScrollStrategy, Subscription, Task, UniformListScrollHandle, Window,
};
use kwati_core::{Location, RemoteSearchOptions, SearchHandle, SearchHit, SearchOptions, Searcher};

use crate::components::interactive::hover_bg;
use crate::components::{
    animated_icon_sized, entry_extension, icon_for_entry, rescale_scroll_y, resolve_entry_color,
    resolved_entry_icon, ui_icon_button, uniform_list_scrollbar, Ellipsize, IconMotion, IconName,
    ScrollbarDrag, SpecialFolders, TextInput,
};
use crate::motion::{
    color_lerp, is_reduced_motion, request_frame_if_active, Curve, MotionKind, MotionTracker,
    INSTANT, QUICK,
};
use crate::state::AppState;
use crate::theme::Theme;
use crate::tokens::{radius, size, space, TextRole};

actions!(
    search,
    [
        ToggleSearch,
        CloseSearch,
        NextSearchResult,
        PreviousSearchResult,
        OpenSearchResult,
        ToggleRespectIgnore,
    ]
);

const SEARCH_DEBOUNCE: Duration = Duration::from_millis(50);
const SEARCH_NOTIFY_COALESCE: Duration = Duration::from_millis(16);
const MAX_LISTED_RESULTS: usize = 100;
const RESULTS_MAX_HEIGHT: Pixels = px(220.);

/// Registers search-specific keybindings.
pub fn register_search_keybindings(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-f", ToggleSearch, None),
        KeyBinding::new("cmd-f", ToggleSearch, None),
        KeyBinding::new("escape", CloseSearch, Some("SearchView")),
        KeyBinding::new("down", NextSearchResult, Some("SearchView")),
        KeyBinding::new("up", PreviousSearchResult, Some("SearchView")),
        KeyBinding::new("enter", OpenSearchResult, Some("SearchView")),
        KeyBinding::new("ctrl-i", ToggleRespectIgnore, Some("SearchView")),
    ]);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum SearchMotionKey {
    BarOpen,
    LensTilt,
    RowHover(usize),
}

/// Hits collected between two updates of the view: only the best are kept, all are counted.
#[derive(Default)]
pub struct HitBatch {
    best: Vec<SearchHit>,
    total: usize,
}

impl HitBatch {
    pub fn push(&mut self, hit: SearchHit) {
        self.total += 1;
        insert_ranked(&mut self.best, hit);
    }
}

/// Between equal scores, the first hit to arrive stays ahead.
fn insert_ranked(ranked: &mut Vec<SearchHit>, hit: SearchHit) {
    let index = ranked.partition_point(|kept| kept.score >= hit.score);
    if index < MAX_LISTED_RESULTS {
        ranked.insert(index, hit);
        ranked.truncate(MAX_LISTED_RESULTS);
    }
}

pub struct SearchView {
    pub app_state: Entity<AppState>,
    pub search_input: Entity<TextInput>,
    pub focus_handle: FocusHandle,
    pub is_active: bool,
    /// The best hits found so far, best first, up to `MAX_LISTED_RESULTS`.
    pub results: Vec<SearchHit>,
    /// Every hit found so far, including those not kept in `results`.
    pub total_hits: usize,
    pub selected_index: Option<usize>,
    pub respect_ignore: bool,
    pub is_searching: bool,
    pub last_query: String,
    pub current_root: Option<PathBuf>,
    pub current_location: Option<Location>,
    pub search_error: Option<String>,
    searcher: Searcher,
    search_handle: Option<SearchHandle>,
    stream_task: Option<Task<()>>,
    search_generation: u64,
    pending_reveal: Option<(Location, Location)>,
    hovered_row: Option<usize>,
    lens_hovered: bool,
    results_scroll: UniformListScrollHandle,
    row_height: Pixels,
    results_scroll_drag: Rc<RefCell<ScrollbarDrag>>,
    ignore_focus_handle: FocusHandle,
    cancel_focus_handle: FocusHandle,
    close_focus_handle: FocusHandle,
    motion: MotionTracker<SearchMotionKey>,
    _input_sub: Subscription,
    _state_sub: Subscription,
}

impl Focusable for SearchView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl SearchView {
    pub fn new(app_state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let search_input = cx.new(|cx| TextInput::with_placeholder("Buscar nesta pasta...", cx));
        let focus_handle = cx.focus_handle();

        let input_sub = cx.observe(&search_input, |this, input, cx| {
            let text = input.read(cx).text().to_string();
            if text != this.last_query {
                this.last_query = text.clone();
                this.schedule_search(text, cx);
            }
        });

        let state_sub = cx.observe(&app_state, |this, app_state, cx| {
            let current_loc = app_state.read(cx).current_location().clone();
            if let Some((expected_parent, target_loc)) = this.pending_reveal.clone() {
                if current_loc == expected_parent {
                    this.pending_reveal = None;
                    app_state.update(cx, |state, cx| {
                        state.select_location(target_loc);
                        cx.notify();
                    });
                    return;
                }
            }
            this.stop_for_location_change(&current_loc, cx);
            if this.is_active {
                cx.notify();
            }
        });

        let row_height = size::list_row(app_state.read(cx).settings.list_density);

        Self {
            app_state,
            search_input,
            focus_handle,
            is_active: false,
            results: Vec::new(),
            total_hits: 0,
            selected_index: None,
            respect_ignore: true,
            is_searching: false,
            last_query: String::new(),
            current_root: None,
            current_location: None,
            search_error: None,
            searcher: Searcher::new(),
            search_handle: None,
            stream_task: None,
            search_generation: 0,
            pending_reveal: None,
            hovered_row: None,
            lens_hovered: false,
            results_scroll: UniformListScrollHandle::new(),
            row_height,
            results_scroll_drag: Rc::new(RefCell::new(ScrollbarDrag::default())),
            ignore_focus_handle: cx.focus_handle(),
            cancel_focus_handle: cx.focus_handle(),
            close_focus_handle: cx.focus_handle(),
            motion: MotionTracker::new(),
            _input_sub: input_sub,
            _state_sub: state_sub,
        }
    }

    /// Returns whether the search bar is currently expanded.
    pub fn is_active(&self) -> bool {
        self.is_active
    }

    /// Focuses the search input field in `window`.
    pub fn focus_input(&self, window: &mut Window, cx: &App) {
        self.search_input.read(cx).focus_handle.focus(window);
    }

    /// Toggles the search bar visibility, focusing the input when opened.
    pub fn toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_active {
            self.close(cx);
        } else {
            self.open(window, cx);
        }
    }

    /// Opens the search bar and focuses `search_input`.
    pub fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.is_active = true;
        self.search_error = None;
        let loc = self.app_state.read(cx).current_location().clone();
        self.current_root = Some(loc.path().to_path_buf());
        self.current_location = Some(loc);
        self.focus_input(window, cx);
        cx.notify();
    }

    /// Closes the search bar, cancels any in-flight search, and clears active query state.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.stop_search();
        self.is_active = false;
        self.clear_results();
        self.pending_reveal = None;
        self.last_query.clear();
        self.search_input.update(cx, |input, cx| {
            input.set_text("", cx);
        });
        self.app_state.update(cx, |state, _cx| {
            state.set_search_query(None);
        });
        cx.notify();
    }

    /// Cancels an in-flight search while keeping the search bar and any hits received so far.
    pub fn cancel_search(&mut self, cx: &mut Context<Self>) {
        self.stop_search();
        cx.notify();
    }

    /// Stops any running background search and its UI streaming task.
    pub fn stop_search(&mut self) {
        self.search_generation = self.search_generation.wrapping_add(1);
        self.stream_task = None;
        if let Some(handle) = self.search_handle.take() {
            handle.stop();
        }
        self.is_searching = false;
    }

    fn clear_results(&mut self) {
        self.results.clear();
        self.total_hits = 0;
        self.selected_index = None;
        self.search_error = None;
    }

    /// Returns the configured remote depth limit when browsing a remote location, or `None` locally.
    pub fn remote_depth_limit(&self, cx: &App) -> Option<u32> {
        let state = self.app_state.read(cx);
        match state.current_location() {
            Location::Remote { .. } => Some(state.settings.remote_search_depth.max(1)),
            Location::Local(_) => None,
        }
    }

    /// Starts the search once typing pauses. The previous search and its results go away at once.
    fn schedule_search(&mut self, query: String, cx: &mut Context<Self>) {
        if query.trim().is_empty() {
            self.start_search(query, cx);
            return;
        }
        self.stop_search();
        self.clear_results();
        self.is_searching = true;
        self.stream_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SEARCH_DEBOUNCE).await;
            let _ = this.update(cx, |view, cx| view.start_search(query, cx));
        }));
        cx.notify();
    }

    /// Starts a new recursive search below the current browsing location (local or remote).
    pub fn start_search(&mut self, query: String, cx: &mut Context<Self>) {
        self.stop_search();
        self.clear_results();

        if query.trim().is_empty() {
            self.app_state.update(cx, |state, _cx| {
                state.set_search_query(None);
            });
            cx.notify();
            return;
        }

        self.app_state.update(cx, |state, _cx| {
            state.set_search_query(Some(query.clone()));
        });

        let (root_location, remote_depth, remote_parallel, remote_backend) = {
            let state = self.app_state.read(cx);
            (
                state.current_location().clone(),
                state.settings.remote_search_depth.max(1),
                state.settings.remote_search_parallel.max(1) as usize,
                state.current_backend(),
            )
        };
        self.current_root = Some(root_location.path().to_path_buf());
        self.current_location = Some(root_location.clone());

        // Ranked on the walk's threads: a fast walk finds more hits per update than the UI thread
        // can take in within a frame.
        let pending = Arc::new(Mutex::new(HitBatch::default()));
        let (batch_started, mut batches) = mpsc::unbounded::<()>();
        let on_hit = {
            let pending = Arc::clone(&pending);
            move |hit| {
                let mut batch = pending.lock().unwrap_or_else(|e| e.into_inner());
                batch.push(hit);
                if batch.total == 1 {
                    let _ = batch_started.unbounded_send(());
                }
            }
        };
        let handle = match root_location {
            Location::Local(root_path) => {
                let options = SearchOptions {
                    respect_ignore: self.respect_ignore,
                };
                self.searcher.search(&root_path, &query, options, on_hit)
            }
            Location::Remote { .. } => {
                let Some(backend) = remote_backend else {
                    self.is_searching = false;
                    self.search_error = Some("Not connected to remote server".to_string());
                    cx.notify();
                    return;
                };
                let options = RemoteSearchOptions {
                    max_depth: remote_depth,
                    parallel_requests: remote_parallel,
                };
                self.searcher
                    .search_remote(backend, root_location, &query, options, on_hit)
            }
        };

        self.is_searching = true;
        self.search_handle = Some(handle);
        self.motion.trigger_pulse(
            SearchMotionKey::LensTilt,
            QUICK,
            MotionKind::MovementOrScale,
            Instant::now(),
        );
        let generation = self.search_generation;

        // Stream hits onto the UI thread as the background walk discovers them.
        self.stream_task = Some(cx.spawn(async move |this, cx| {
            while batches.next().await.is_some() {
                cx.background_executor().timer(SEARCH_NOTIFY_COALESCE).await;
                let batch = std::mem::take(&mut *pending.lock().unwrap_or_else(|e| e.into_inner()));

                let update_res = this.update(cx, |view, cx| {
                    if view.search_generation != generation {
                        return;
                    }
                    view.add_hits(batch);
                    cx.notify();
                });
                if update_res.is_err() {
                    return;
                }
            }

            let _ = this.update(cx, |view, cx| {
                if view.search_generation != generation {
                    return;
                }
                view.is_searching = false;
                view.search_handle = None;
                view.stream_task = None;
                cx.notify();
            });
        }));

        cx.notify();
    }

    /// Merges the hits found since the last update, keeping only the best ones listed.
    pub fn add_hits(&mut self, batch: HitBatch) {
        self.total_hits += batch.total;
        for hit in batch.best {
            insert_ranked(&mut self.results, hit);
        }
        if self.selected_index.is_none() && !self.results.is_empty() {
            self.selected_index = Some(0);
        }
    }

    /// Sets the search query programmatically and runs the search.
    pub fn set_query(&mut self, query: impl Into<String>, cx: &mut Context<Self>) {
        let q = query.into();
        self.search_input.update(cx, |input, cx| {
            input.set_text(q.clone(), cx);
        });
        self.last_query = q.clone();
        self.start_search(q, cx);
    }

    /// Toggles the ignore files setting (local searches).
    pub fn toggle_respect_ignore(&mut self, cx: &mut Context<Self>) {
        self.set_respect_ignore(!self.respect_ignore, cx);
    }

    /// Sets the ignore files setting and re-runs search if active.
    pub fn set_respect_ignore(&mut self, respect: bool, cx: &mut Context<Self>) {
        self.respect_ignore = respect;
        if !self.last_query.is_empty() {
            let q = self.last_query.clone();
            self.start_search(q, cx);
        } else {
            cx.notify();
        }
    }

    /// Stops any running search and clears results when the user navigates to another location.
    pub fn stop_for_location_change(&mut self, new_location: &Location, cx: &mut Context<Self>) {
        let changed = match &self.current_location {
            Some(current) => current != new_location,
            None => match &self.current_root {
                Some(root) => root != new_location.path(),
                None => false,
            },
        };
        if changed {
            self.stop_search();
            self.clear_results();
            self.current_root = Some(new_location.path().to_path_buf());
            self.current_location = Some(new_location.clone());
            cx.notify();
        }
    }

    /// Alias for [`Self::stop_for_location_change`].
    pub fn handle_location_change(&mut self, new_location: &Location, cx: &mut Context<Self>) {
        self.stop_for_location_change(new_location, cx);
    }

    /// Selects the next result in the list.
    pub fn select_next(&mut self, cx: &mut Context<Self>) {
        if self.results.is_empty() {
            return;
        }
        let max_len = self.results.len();
        let next = match self.selected_index {
            Some(i) if i + 1 < max_len => i + 1,
            _ => 0,
        };
        self.selected_index = Some(next);
        self.reveal_result(next);
        cx.notify();
    }

    /// Selects the previous result in the list.
    pub fn select_previous(&mut self, cx: &mut Context<Self>) {
        if self.results.is_empty() {
            return;
        }
        let max_len = self.results.len();
        let prev = match self.selected_index {
            Some(i) if i > 0 => i - 1,
            _ => max_len - 1,
        };
        self.selected_index = Some(prev);
        self.reveal_result(prev);
        cx.notify();
    }

    /// Scrolls just enough to show the result at `ix`.
    fn reveal_result(&self, ix: usize) {
        let scrolled = -self.results_scroll.0.borrow().base_handle.offset().y;
        let strategy = if self.row_height * (ix as f32) < scrolled {
            ScrollStrategy::Top
        } else {
            ScrollStrategy::Bottom
        };
        self.results_scroll.scroll_to_item(ix, strategy);
    }

    /// Opens the currently selected search result, navigating to its folder and selecting it.
    pub fn open_selected_result(&mut self, cx: &mut Context<Self>) -> Option<PathBuf> {
        let index = self.selected_index.unwrap_or(0);
        self.open_result_at(index, cx)
    }

    /// Opens the search result at `index`, navigating to its parent folder and selecting the item
    /// for both local and remote locations.
    pub fn open_result_at(&mut self, index: usize, cx: &mut Context<Self>) -> Option<PathBuf> {
        let hit = self.results.get(index).cloned()?;
        self.stop_search();

        let target_path = hit.path.clone();
        let base_location = self
            .current_location
            .clone()
            .unwrap_or_else(|| self.app_state.read(cx).current_location().clone());
        let target_loc = location_with_path(&base_location, target_path.clone());
        let parent_loc = target_loc.parent().unwrap_or_else(|| target_loc.clone());

        self.current_root = Some(parent_loc.path().to_path_buf());
        self.current_location = Some(parent_loc.clone());
        self.pending_reveal = None;

        self.app_state.update(cx, |state, cx| {
            state.set_search_query(None);
            if state.current_location() != &parent_loc {
                state.navigate_to(parent_loc.clone());
            }
            state.select_location(target_loc.clone());
            cx.notify();
        });

        // If `navigate_to` ran asynchronously on background executor, `arrive` will clear
        // selection once the load completes; remember `target_loc` to re-apply on arrival.
        if self.app_state.read(cx).current_location() != &parent_loc {
            self.pending_reveal = Some((parent_loc, target_loc));
        }

        self.is_active = false;
        cx.notify();
        Some(target_path)
    }

    /// Returns the listed hits; [`Self::total_hits`] counts all of them.
    pub fn hits(&self) -> &[SearchHit] {
        &self.results
    }
}

fn location_with_path(base: &Location, path: PathBuf) -> Location {
    match base {
        Location::Local(_) => Location::Local(path),
        Location::Remote { profile_id, .. } => Location::Remote {
            profile_id: profile_id.clone(),
            path,
        },
    }
}

impl SearchView {
    /// Starts the fade-out of the row the pointer left right away: if that row is off screen,
    /// [`Self::render_results`] does not reach it, and it would come back still highlighted.
    fn set_hovered_row(&mut self, row: Option<usize>, cx: &App) {
        let left = std::mem::replace(&mut self.hovered_row, row);
        if let Some(ix) = left.filter(|_| left != row) {
            self.motion.step_scalar_or_zero(
                SearchMotionKey::RowHover(ix),
                0.0,
                INSTANT,
                Curve::EaseOut,
                MotionKind::OpacityOrColor,
                Instant::now(),
                is_reduced_motion(self.app_state.read(cx).settings.motion_preference),
            );
        }
    }

    fn render_results(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let theme = Theme::get(cx);
        let (is_remote, reduced, icon_prefs, icon_resolver) = {
            let state = self.app_state.read(cx);
            (
                matches!(state.current_location(), Location::Remote { .. }),
                is_reduced_motion(state.settings.motion_preference),
                state.icon_preferences().into_owned(),
                state.icon_resolver.clone(),
            )
        };
        let now = Instant::now();
        let no_specials = SpecialFolders::default();
        let row_height = self.row_height;

        let mut results_elements = Vec::with_capacity(range.len());
        for ix in range {
            let Some(hit) = self.results.get(ix) else {
                break;
            };
            let is_selected = self.selected_index == Some(ix);
            let hover_t = self.motion.step_scalar_or_zero(
                SearchMotionKey::RowHover(ix),
                if self.hovered_row == Some(ix) {
                    1.0
                } else {
                    0.0
                },
                INSTANT,
                Curve::EaseOut,
                MotionKind::OpacityOrColor,
                now,
                reduced,
            );
            let row_bg: gpui::Hsla = if is_selected {
                color_lerp(theme.selection, theme.surface_raised, hover_t * 0.25)
            } else {
                hover_bg(transparent_black(), hover_t, &theme)
            };
            let hit_path = hit.path.clone();
            let display_name = hit_path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| hit_path.to_string_lossy().to_string());

            let rel_path = self
                .current_root
                .as_ref()
                .and_then(|r| hit_path.strip_prefix(r).ok())
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|| hit_path.to_string_lossy().to_string());
            let hit_icon = icon_for_entry(&hit_path, false, is_remote, &no_specials);
            let extension = hit_path
                .file_name()
                .and_then(|name| entry_extension(&icon_prefs, &name.to_string_lossy(), false));
            let hit_icon_color = resolve_entry_color(
                hit_icon.key_name(),
                extension.as_deref(),
                &icon_prefs,
                &theme,
            );

            results_elements.push(
                div()
                    .id(ix)
                    .debug_selector(move || format!("search-result-{ix}"))
                    .flex()
                    .flex_none()
                    .flex_row()
                    .justify_between()
                    .items_center()
                    .w_full()
                    .h(row_height)
                    .px(space::S8)
                    .cursor_pointer()
                    .bg(row_bg)
                    .text_body()
                    .on_hover(cx.listener(move |this, hovered, _, cx| {
                        if *hovered {
                            this.set_hovered_row(Some(ix), cx);
                            cx.notify();
                        } else if this.hovered_row == Some(ix) {
                            this.set_hovered_row(None, cx);
                            cx.notify();
                        }
                    }))
                    .gap(space::S8)
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(space::S8)
                            .child(resolved_entry_icon(
                                hit_icon,
                                extension.as_deref(),
                                IconMotion::Rest,
                                size::ICON,
                                hit_icon_color,
                                &icon_prefs,
                                &icon_resolver,
                            ))
                            .child(
                                div()
                                    .flex_shrink()
                                    .ellipsize()
                                    .text_color(theme.text)
                                    .font_weight(if is_selected {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .child(display_name),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .ellipsize()
                                    .text_label()
                                    .text_color(theme.text_muted)
                                    .child(format!("({})", rel_path)),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_label()
                            .text_color(theme.text_muted)
                            .child(format!("{} pts", hit.score)),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.open_result_at(ix, cx);
                        }),
                    )
                    .into_any_element(),
            );
        }

        request_frame_if_active(self.motion.has_active(now, reduced), window);
        results_elements
    }
}

impl Render for SearchView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx);
        let now = Instant::now();
        let (is_remote, max_depth, reduced, row_height) = {
            let state = self.app_state.read(cx);
            (
                matches!(state.current_location(), Location::Remote { .. }),
                state.settings.remote_search_depth.max(1),
                is_reduced_motion(state.settings.motion_preference),
                size::list_row(state.settings.list_density),
            )
        };
        if row_height != self.row_height {
            rescale_scroll_y(
                &self.results_scroll.0.borrow().base_handle,
                self.row_height,
                row_height,
            );
            self.row_height = row_height;
        }

        let open_t = self.motion.step_scalar(
            SearchMotionKey::BarOpen,
            0.0,
            if self.is_active { 1.0 } else { 0.0 },
            QUICK,
            if self.is_active {
                Curve::Spring
            } else {
                Curve::Exit
            },
            MotionKind::OpacityOrColor,
            now,
            reduced,
        );

        if !self.is_active && open_t <= 0.001 {
            self.set_hovered_row(None, cx);
            self.motion.prune_settled(now, reduced);
            return div()
                .key_context("SearchView")
                .track_focus(&self.focus_handle)
                .on_action(cx.listener(|this, _: &ToggleSearch, window, cx| {
                    this.toggle(window, cx);
                }));
        }

        let lens_pulse = self
            .motion
            .pulse_progress(&SearchMotionKey::LensTilt, now, reduced)
            .map(|t| (t * std::f32::consts::PI).sin())
            .unwrap_or(0.0);
        let lens_hover = self.motion.step_scalar(
            SearchMotionKey::RowHover(usize::MAX),
            0.0,
            if self.lens_hovered { 1.0 } else { 0.0 },
            INSTANT,
            Curve::EaseOut,
            MotionKind::MovementOrScale,
            now,
            reduced,
        );
        let lens_motion = if !reduced && (lens_pulse > 1e-3 || lens_hover > 1e-3) {
            IconMotion::State(lens_pulse.max(lens_hover))
        } else {
            IconMotion::Rest
        };

        let query = self.last_query.clone();
        let hit_count = self.total_hits;
        let status_text = if let Some(err) = &self.search_error {
            err.clone()
        } else if self.is_searching {
            if is_remote {
                if hit_count == 0 {
                    format!("Buscando remoto (profundidade máx.: {max_depth})...")
                } else {
                    format!(
                        "Buscando remoto (profundidade máx.: {max_depth})... ({hit_count} resultados)"
                    )
                }
            } else if hit_count == 0 {
                "Buscando...".to_string()
            } else {
                format!("Buscando... ({hit_count} resultados)")
            }
        } else if !query.is_empty() {
            if is_remote {
                format!("{hit_count} resultados para \"{query}\" (profundidade máx.: {max_depth})")
            } else {
                format!("{hit_count} resultados para \"{query}\"")
            }
        } else if is_remote {
            format!("Digite para buscar na pasta remota (profundidade máx.: {max_depth})...")
        } else {
            "Digite para buscar nesta pasta...".to_string()
        };

        let animating = self.motion.has_active(now, reduced);
        self.motion.prune_settled(now, reduced);
        request_frame_if_active(animating, window);
        let result_count = self.results.len();

        let ignore_focused = self.ignore_focus_handle.is_focused(window);
        let cancel_focused = self.cancel_focus_handle.is_focused(window);
        let close_focused = self.close_focus_handle.is_focused(window);

        let scope_control = if is_remote {
            div()
                .id("remote-search-depth-badge")
                .px(space::S8)
                .py(space::S4)
                .rounded(radius::PART)
                .bg(theme.surface)
                .border_1()
                .border_color(theme.border)
                .text_color(theme.text_muted)
                .text_label()
                .child(format!("Profundidade máx.: {max_depth}"))
                .into_any_element()
        } else {
            div()
                .id("toggle-respect-ignore-btn")
                .track_focus(&self.ignore_focus_handle)
                .px(space::S8)
                .py(space::S4)
                .rounded(radius::CONTROL)
                .border_1()
                .border_color(if ignore_focused {
                    theme.accent
                } else if self.respect_ignore {
                    theme.border
                } else {
                    theme.accent
                })
                .bg(if self.respect_ignore {
                    theme.surface
                } else {
                    theme.selection
                })
                .text_color(if self.respect_ignore {
                    theme.text_muted
                } else {
                    theme.text
                })
                .text_label()
                .cursor_pointer()
                .hover(|s| s.bg(theme.surface_raised))
                .child(if self.respect_ignore {
                    "Respeitar ignore: Ativo"
                } else {
                    "Respeitar ignore: Desativado"
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.toggle_respect_ignore(cx);
                    }),
                )
                .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                    if matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                        cx.stop_propagation();
                        this.toggle_respect_ignore(cx);
                    }
                }))
                .into_any_element()
        };

        let search_entity = cx.entity();

        div()
            .w_full()
            .flex()
            .flex_col()
            .opacity(open_t.clamp(0.0, 1.0))
            .relative()
            .top(px(if reduced { 0.0 } else { (1.0 - open_t) * -8.0 }))
            .key_context("SearchView")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &ToggleSearch, window, cx| {
                this.toggle(window, cx);
            }))
            .on_action(cx.listener(|this, _: &CloseSearch, _, cx| this.close(cx)))
            .on_action(cx.listener(|this, _: &NextSearchResult, _, cx| this.select_next(cx)))
            .on_action(
                cx.listener(|this, _: &PreviousSearchResult, _, cx| this.select_previous(cx)),
            )
            .on_action(cx.listener(|this, _: &OpenSearchResult, _, cx| {
                this.open_selected_result(cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleRespectIgnore, _, cx| {
                this.toggle_respect_ignore(cx);
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    this.close(cx);
                }
            }))
            .child(
                // Search Input Header Bar
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(space::S8)
                    .p(space::S8)
                    .child(
                        div()
                            .id("search-lens-icon")
                            .on_hover(cx.listener(|this, hovered, _, cx| {
                                this.lens_hovered = *hovered;
                                cx.notify();
                            }))
                            .child(animated_icon_sized(
                                IconName::Search,
                                lens_motion,
                                size::ICON,
                                theme.text_muted,
                            )),
                    )
                    .child(div().flex_1().min_w_0().child(self.search_input.clone()))
                    .child(scope_control)
                    .when(self.is_searching, |row| {
                        row.child(
                            div()
                                .id("search-cancel-btn")
                                .track_focus(&self.cancel_focus_handle)
                                .px(space::S8)
                                .py(space::S4)
                                .rounded(radius::CONTROL)
                                .bg(theme.surface_raised)
                                .border_1()
                                .border_color(if cancel_focused {
                                    theme.accent
                                } else {
                                    theme.border
                                })
                                .text_color(theme.text)
                                .text_label()
                                .cursor_pointer()
                                .hover(|s| s.bg(theme.selection))
                                .child("Cancelar")
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.cancel_search(cx);
                                    }),
                                )
                                .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                                    if matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                                        cx.stop_propagation();
                                        this.cancel_search(cx);
                                    }
                                })),
                        )
                    })
                    .child(ui_icon_button(
                        "search-close-btn",
                        IconName::Close,
                        theme.text_muted,
                        &self.close_focus_handle,
                        close_focused,
                        &theme,
                        move |_, cx| {
                            search_entity.update(cx, |this, cx| this.close(cx));
                        },
                    )),
            )
            .child(
                // Status Bar
                div()
                    .px(space::S12)
                    .py(space::S4)
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_label()
                    .text_color(if self.search_error.is_some() {
                        theme.danger
                    } else {
                        theme.text_muted
                    })
                    .border_t_1()
                    .border_color(theme.border)
                    .child(status_text)
                    .when(result_count > 0, |row| {
                        row.child("↑↓ navegar · Enter abrir · Esc fechar")
                    }),
            )
            .child(if result_count > 0 {
                let border = px(1.);
                div()
                    .h((row_height * (result_count as f32) + border).min(RESULTS_MAX_HEIGHT))
                    .border_t(border)
                    .border_color(theme.border)
                    .flex()
                    .flex_row()
                    .overflow_hidden()
                    .child(
                        div()
                            .id("search-results")
                            .flex_1()
                            .min_w_0()
                            // A row that scrolled out from under the pointer is no longer there
                            // to report that the pointer left.
                            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                                if !*hovered && this.hovered_row.is_some() {
                                    this.set_hovered_row(None, cx);
                                    cx.notify();
                                }
                            }))
                            .child(
                                uniform_list(
                                    "search-results-scroll",
                                    result_count,
                                    cx.processor(Self::render_results),
                                )
                                .track_scroll(self.results_scroll.clone())
                                .size_full(),
                            ),
                    )
                    .child(uniform_list_scrollbar(
                        self.results_scroll.clone(),
                        Rc::clone(&self.results_scroll_drag),
                        row_height,
                        result_count,
                        1,
                        px(10.),
                        &theme,
                    ))
                    .into_any_element()
            } else if !query.is_empty() && !self.is_searching && self.search_error.is_none() {
                div()
                    .px(space::S12)
                    .py(space::S8)
                    .border_t_1()
                    .border_color(theme.border)
                    .text_body()
                    .text_color(theme.text_muted)
                    .child(format!("Nenhum arquivo corresponde a \"{query}\"."))
                    .into_any_element()
            } else {
                div().into_any_element()
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, Modifiers, ScrollDelta, ScrollWheelEvent, TestAppContext};
    use kwati_core::MotionPreference;

    #[gpui::test]
    fn a_row_scrolled_away_loses_its_highlight_when_the_pointer_leaves(cx: &mut TestAppContext) {
        let dir = PathBuf::from("/kwati-search-hover");
        let state = cx.new(|_| {
            let mut state = AppState::new(Location::Local(dir.clone()));
            state.settings.motion_preference = MotionPreference::Reduced;
            state
        });
        let (search, cx) = cx.add_window_view(|_, cx| SearchView::new(state, cx));
        search.update(cx, |search, cx| {
            search.is_active = true;
            search.results = (0..100)
                .map(|i| SearchHit {
                    path: dir.join(format!("hit_{i}.txt")),
                    score: 1,
                })
                .collect();
            cx.notify();
        });
        cx.run_until_parked();

        // Where the fade ends, whatever the time this test takes.
        let highlight = |search: &SearchView| {
            let settled = Instant::now() + INSTANT * 2;
            let key = SearchMotionKey::RowHover(2);
            search.motion.scalar_or(&key, 0.0, settled, true)
        };
        let row = cx.debug_bounds("search-result-2").unwrap();
        cx.simulate_mouse_move(row.center(), None, Modifiers::default());
        cx.run_until_parked();
        search.read_with(cx, |search, _| {
            assert_eq!(search.hovered_row, Some(2));
            assert_eq!(highlight(search), 1.0);
        });

        cx.simulate_event(ScrollWheelEvent {
            position: row.center(),
            delta: ScrollDelta::Pixels(point(px(0.), row.size.height * -40.)),
            ..Default::default()
        });
        cx.run_until_parked();
        assert_eq!(cx.debug_bounds("search-result-2"), None);

        let scrollbar = point(row.right() + px(5.), row.center().y);
        cx.simulate_mouse_move(scrollbar, None, Modifiers::default());
        cx.run_until_parked();
        search.read_with(cx, |search, _| {
            assert_eq!(search.hovered_row, None);
            assert_eq!(highlight(search), 0.0);
        });
    }
}
