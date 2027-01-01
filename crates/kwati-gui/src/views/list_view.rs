//! File list view (owned by guinav-worker for #7, #12).
//!
//! Uses `uniform_list` to render only visible rows, with support for columns
//! (name, size, date), sort headers, and scrollbar synchronization.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use gpui::{
    canvas, div, font, img, list, point, prelude::*, px, svg, transparent_black, uniform_list,
    Bounds, ClickEvent, Context, CursorStyle, DispatchPhase, Div, DragIconBuffer, Entity,
    EventEmitter, ExternalPaths, FocusHandle, Focusable, Font, FontWeight, HitboxBehavior, Hsla,
    KeyDownEvent, LineFragment, LineWrapper, ListAlignment, ListOffset, ListState, Modifiers,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, PathBuilder, Pixels,
    Point, RenderGlyphParams, RenderImage, Rgba, ScrollDelta, ScrollStrategy, ScrollWheelEvent,
    SharedString, Stateful, Task, TextRun, UniformListScrollHandle, Window,
};
use kwati_core::drag_preview::{
    render_drag_preview, DragPreviewLayout, DragPreviewTheme, ImageSlice, TextBitmap,
};
use kwati_core::grouping::{
    build_entry_groups_with_date, local_today, system_time_to_local_date, EntryGroup,
};
use kwati_core::thumbnail::{generate_thumbnail, has_embedded_icon_path, wants_thumbnail};
use kwati_core::{
    format_date, format_size, inspect_folder_preview, load_folder_preview_thumbnails,
    render_folder_pile_preview, Backend, Entry, ExecutableOpenPolicy, FolderPreviewItem,
    FolderPreviewItemKind, FolderPreviewPalette, FolderPreviewSummary, IconPreferences,
    IconResolver, ListDensity, Local, Location, NaiveDate, RemoteFileCache, ResolvedIcon,
    SortColumn, SortDirection, ViewMode, DEFAULT_GRID_ICON_SIZE, GRID_ICON_SIZE_STEP,
    LIST_ICON_SIZE_STEP, MAX_GRID_ICON_SIZE, MAX_LIST_ICON_SIZE, MIN_GRID_ICON_SIZE,
    MIN_LIST_ICON_SIZE,
};
use unicode_segmentation::UnicodeSegmentation as _;

use crate::actions::navigation::{
    open_with_system, ClearSelection, GoBack, GoForward, GoUp, OpenContextMenu, OpenSelected,
    PageDown, PageUp, Refresh, SelectAll, SelectFirst, SelectLast, SelectNext, SelectPrevious,
    ToggleHidden,
};
use crate::actions::open_with::{
    executable_kind, launch_application, launch_executable, menu_applications_for, AppInfo,
    ExecutableKind,
};
use crate::actions::operations::{
    apply_rename_result, cut_location_set, rename_location_on_backend, validate_entry_name,
};
use crate::components::icon::render_duotone_folder_icon;
use crate::components::interactive::focus_ring_color;
use crate::components::text_input::TextInput;
use crate::components::thumbnails::{
    global_thumbnail_pool, render_image_from_rgba, FolderPreviewCache, FolderPreviewData,
    FolderPreviewJob, FolderPreviewKey, ThumbnailCache, ThumbnailJob, ThumbnailKey,
};
use crate::components::{
    animated_icon_sized, fast_icon_for_entry, probe_entry_icon, render_resolved_icon,
    rescale_scroll_y, resolve_icon_color, scroll_list_to_px, uniform_list_scroll_metrics,
    uniform_list_scrollbar, variable_list_scroll_metrics, variable_list_scrollbar, Ellipsize,
    IconMotion, IconName, ScrollbarDrag, ScrollbarState, SpecialFolders, UniformListScrollMetrics,
};
use crate::layout::SHEET_BORDER;
use crate::motion::{
    color_lerp, is_reduced_motion, lerp_f32, request_frame_if_active, Curve, MotionKind,
    MotionTracker, DELETE_THROW, DELETE_THROW_PX, INSTANT, LIST_CASCADE_CAP, LIST_CASCADE_STEP,
    LIST_ENTER_OFFSET_PX, PRESS_SCALE, QUICK, ROW_INSERT_START_SCALE, SETTLE,
};
use crate::state::{
    entry_location, AppState, EntryChangeOrigin, NavigationDirection, PreparedListing,
};
use crate::theme::Theme;
use crate::tokens::{radius, size, space, Fonts, TextRole, BODY_SIZE};
use crate::views::drag_drop::{
    is_copy_modifier, resolve_drop_operation, resolve_drop_operation_for_drag,
    validate_external_drop, validate_external_drop_fast, validate_internal_drop,
    validate_internal_drop_fast, DropOperation, DropRejection,
};
use crate::views::preview_view::fetch_remote_preview_copy;

fn size_text(entry: &Entry) -> String {
    format_size(entry.size.filter(|_| !entry.is_dir()))
}

pub(super) fn path_needs_exec_bit(path: &Path, kind: ExecutableKind) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if matches!(
            kind,
            ExecutableKind::Script | ExecutableKind::AppImage | ExecutableKind::NativeBinary
        ) {
            return std::fs::metadata(path)
                .map(|m| m.permissions().mode() & 0o111 == 0)
                .unwrap_or(false);
        }
        false
    }
    #[cfg(not(unix))]
    {
        let _ = (path, kind);
        false
    }
}

fn is_wine_app(app: &AppInfo) -> bool {
    if app.id.trim().to_ascii_lowercase().starts_with("wine") {
        return true;
    }
    app.executable
        .split_whitespace()
        .next()
        .and_then(|bin| Path::new(bin).file_name().and_then(|n| n.to_str()))
        .is_some_and(|name| name.to_ascii_lowercase().starts_with("wine"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RubberBandSelection {
    Range(usize, usize),
    Indices(Vec<usize>),
}

/// Active rubber-band drag rectangle in window coordinates.
#[derive(Clone, Debug)]
struct RubberBand {
    start: Point<Pixels>,
    current: Point<Pixels>,
    base_selection: Option<Arc<HashSet<Location>>>,
    last_touched: Option<RubberBandSelection>,
}

impl RubberBand {
    fn rect(&self) -> (Pixels, Pixels, Pixels, Pixels) {
        let left = self.start.x.min(self.current.x);
        let top = self.start.y.min(self.current.y);
        let right = self.start.x.max(self.current.x);
        let bottom = self.start.y.max(self.current.y);
        (left, top, right, bottom)
    }

    fn is_drag(&self) -> bool {
        let (left, top, right, bottom) = self.rect();
        (right - left) > px(2.) || (bottom - top) > px(2.)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum ListMotionKey {
    Hover(Location),
    Press(Location),
    SelectBg(Location),
    FocusRing(Location),
    CutFade(Location),
    InsertEnter(Location),
    FolderOpen(Location),
    HeaderHover(u8),
}

#[derive(Clone, Debug)]
struct ExitingRow {
    name: String,
    icon: IconName,
    is_dir: bool,
    is_hidden: bool,
    size_str: String,
    date_str: String,
    top_px: f32,
    started_at: Instant,
}

/// Rows held by [`RowCache`] before the ones that are off screen are dropped.
const MAX_CACHED_ROWS: usize = 2_048;

/// How many files above the screen a grouped grid looks at, once the listing changed, for one to
/// follow when none on screen is left. Only a folder of up to as many files is searched whole, to
/// show its start when none of them is left.
const MAX_FILES_TO_FOLLOW: usize = 1_000;

/// What the listing tells of an entry that the size, date, or icon of its row depends on.
#[derive(Clone, Debug, PartialEq, Eq)]
struct RowStamp {
    is_dir: bool,
    size: Option<u64>,
    modified: Option<SystemTime>,
}

impl RowStamp {
    fn of(entry: &Entry) -> Self {
        Self {
            is_dir: entry.is_dir(),
            size: entry.size,
            modified: entry.modified,
        }
    }
}

struct CachedRow {
    stamp: RowStamp,
    last_frame: u64,
    icon: Option<IconName>,
    is_icon_checked: bool,
    // The frame that asked for the check that found the icon.
    icon_frame: u64,
    text: Option<(SharedString, SharedString, SharedString)>,
    grid_label: Option<(SharedString, Option<SharedString>)>,
}

impl CachedRow {
    fn new(stamp: RowStamp) -> Self {
        Self {
            stamp,
            last_frame: 0,
            icon: None,
            is_icon_checked: false,
            icon_frame: 0,
            text: None,
            grid_label: None,
        }
    }
}

/// What was worked out for the rows drawn so far, by location: a change in the folder moves rows,
/// but leaves what most of them show as it was.
#[derive(Default)]
struct RowCache {
    rows: HashMap<Location, CachedRow>,
    frame: u64,
}

impl RowCache {
    fn begin_frame(&mut self) {
        if self.rows.len() > MAX_CACHED_ROWS {
            let frame = self.frame;
            self.rows.retain(|_, row| row.last_frame == frame);
        }
        self.frame = self.frame.wrapping_add(1);
    }

    /// The row of `entry`, empty when what the listing tells of it changed.
    fn row(&mut self, loc: &Location, entry: &Entry) -> &mut CachedRow {
        let stamp = RowStamp::of(entry);
        let row = self
            .rows
            .entry(loc.clone())
            .or_insert_with(|| CachedRow::new(stamp.clone()));
        if row.stamp != stamp {
            *row = CachedRow::new(stamp);
        }
        row.last_frame = self.frame;
        row
    }

    /// Has the icons looked up on disk again, and shows the old ones until then: neither a new
    /// `.git` folder in a repository nor a file made executable shows in what the listing tells.
    fn listing_changed(&mut self) {
        self.rows
            .values_mut()
            .for_each(|row| row.is_icon_checked = false);
    }

    fn clear_text(&mut self) {
        self.rows.values_mut().for_each(|row| row.text = None);
    }

    fn clear_grid_labels(&mut self) {
        self.rows.values_mut().for_each(|row| row.grid_label = None);
    }

    /// Takes the icon that `probe` found, unless the entry changed since or a later probe ended
    /// first. Returns whether it is another one.
    fn set_icon(&mut self, probe: &IconProbe, icon: IconName) -> bool {
        match self.rows.get_mut(&probe.location) {
            Some(row) if row.stamp == probe.stamp && row.icon_frame <= probe.frame => {
                row.icon_frame = probe.frame;
                row.icon.replace(icon) != Some(icon)
            }
            _ => false,
        }
    }
}

/// Whether an entry goes in the same place among entries that did not change, given what the
/// listing told of it before and tells now.
fn sorts_the_same(before: &Entry, now: &Entry, column: SortColumn) -> bool {
    before.is_dir == now.is_dir
        && match column {
            SortColumn::Name | SortColumn::Type => true,
            SortColumn::Size => before.size == now.size,
            SortColumn::Date => before.modified == now.modified,
            SortColumn::Created => before.created == now.created,
            SortColumn::Accessed => before.accessed == now.accessed,
        }
}

/// An icon that only a look at the disk can tell.
struct IconProbe {
    location: Location,
    stamp: RowStamp,
    frame: u64,
    base: IconName,
}

#[derive(Clone, Debug)]
struct ReorderOffset {
    from_delta_px: f32,
    started_at: Instant,
}

#[derive(Clone, Debug)]
enum GroupedGridRow {
    Header { label: SharedString, is_first: bool },
    Tiles { start: usize, count: usize },
}

#[derive(Clone, Debug, Default)]
struct GroupedGridLayout {
    revision: u64,
    sort_column: SortColumn,
    sort_direction: SortDirection,
    cols: usize,
    tile_row_height: f32,
    rows: Vec<GroupedGridRow>,
    row_tops: Arc<Vec<f32>>,
    entry_pos: Vec<(usize, usize)>,
    tile_row_indices: Vec<usize>,
    row_to_tile_row: Vec<Option<usize>>,
}

/// The file on screen that a grouped grid keeps at the same height when its listing changes. It
/// stays the same one until something else scrolls the grid: the first file of a row moves by a
/// whole row when one above it is deleted, so following whichever comes first would add up to more
/// than the files moved.
struct FollowedFile {
    path: PathBuf,
    /// Where its row starts, measured down from the top of the visible area.
    y: Pixels,
    /// How far that scrolls the grid.
    scroll: Pixels,
}

impl GroupedGridLayout {
    fn build(sections: &[EntryGroup], state: &AppState, cols: usize, grid_row_h: f32) -> Self {
        let cols = cols.max(1);
        let mut rows = Vec::new();
        let mut tops = Vec::new();
        let mut entry_pos = vec![(0, 0); state.entries.len()];
        let mut tile_row_indices = Vec::new();
        let mut row_to_tile_row = Vec::new();
        let mut y = 0.0f32;
        let first_hdr_h = GROUP_HEADER_FIRST_HEIGHT / px(1.);
        let hdr_h = GROUP_HEADER_HEIGHT / px(1.);

        for (group_ix, group) in sections.iter().enumerate() {
            let is_first = group_ix == 0;
            tops.push(y);
            rows.push(GroupedGridRow::Header {
                label: SharedString::from(&group.label),
                is_first,
            });
            row_to_tile_row.push(None);
            y += if is_first { first_hdr_h } else { hdr_h };

            let mut start = group.start;
            while start < group.end {
                let count = (group.end - start).min(cols);
                let row_ix = rows.len();
                let tile_row_idx = tile_row_indices.len();
                tops.push(y);
                rows.push(GroupedGridRow::Tiles { start, count });
                tile_row_indices.push(row_ix);
                row_to_tile_row.push(Some(tile_row_idx));
                for c in 0..count {
                    entry_pos[start + c] = (row_ix, c);
                }
                y += grid_row_h;
                start += count;
            }
        }
        tops.push(y);

        Self {
            revision: state.listing_revision,
            sort_column: state.sort_column,
            sort_direction: state.sort_direction,
            cols,
            tile_row_height: grid_row_h,
            rows,
            row_tops: Arc::new(tops),
            entry_pos,
            tile_row_indices,
            row_to_tile_row,
        }
    }

    /// Where the row of the entry at `ix` starts.
    fn entry_top(&self, ix: usize) -> Option<Pixels> {
        let &(row_ix, _) = self.entry_pos.get(ix)?;
        self.row_tops.get(row_ix).copied().map(px)
    }

    fn first_entry_from(&self, row_ix: usize) -> Option<usize> {
        self.rows.get(row_ix..)?.iter().find_map(|row| match row {
            GroupedGridRow::Tiles { start, .. } => Some(*start),
            GroupedGridRow::Header { .. } => None,
        })
    }

    fn row_at_y(&self, y: f32) -> Option<usize> {
        let count = self.rows.len();
        if count == 0 || y < 0.0 || y >= *self.row_tops.last().unwrap_or(&0.0) {
            return None;
        }
        let ix = self.row_tops[..count]
            .partition_point(|&top| top <= y)
            .saturating_sub(1);
        (ix < count).then_some(ix)
    }

    fn vertical_step(&self, cursor: Option<usize>, down: bool) -> Option<usize> {
        if self.entry_pos.is_empty() || self.tile_row_indices.is_empty() {
            return None;
        }
        let Some(ix) = cursor else {
            return Some(if down { 0 } else { self.entry_pos.len() - 1 });
        };
        let (row_ix, col) = *self.entry_pos.get(ix)?;
        let tile_idx = self.row_to_tile_row.get(row_ix).copied().flatten()?;
        let next_tile_idx = if down {
            if tile_idx + 1 < self.tile_row_indices.len() {
                tile_idx + 1
            } else {
                return Some(ix);
            }
        } else if tile_idx > 0 {
            tile_idx - 1
        } else {
            return Some(ix);
        };
        let target_row_ix = self.tile_row_indices[next_tile_idx];
        match self.rows[target_row_ix] {
            GroupedGridRow::Tiles { start, count } => Some(start + col.min(count - 1)),
            GroupedGridRow::Header { .. } => Some(ix),
        }
    }

    fn page_step(&self, cursor: Option<usize>, viewport_h: f32, down: bool) -> Option<usize> {
        if self.entry_pos.is_empty() || self.tile_row_indices.is_empty() {
            return None;
        }
        let Some(ix) = cursor else {
            return Some(if down { 0 } else { self.entry_pos.len() - 1 });
        };
        let (row_ix, col) = *self.entry_pos.get(ix)?;
        let cur_y = self.row_tops.get(row_ix).copied().unwrap_or(0.0);
        let span = viewport_h.max(self.tile_row_height.max(1.0));
        let max_y = (*self.row_tops.last().unwrap_or(&0.0) - 1.0).max(0.0);
        let target_y = if down {
            (cur_y + span).min(max_y)
        } else {
            (cur_y - span).max(0.0)
        };
        let mut r = self
            .row_at_y(target_y)
            .unwrap_or(if down { self.rows.len() - 1 } else { 0 });
        if matches!(self.rows[r], GroupedGridRow::Header { .. }) {
            if down {
                if r + 1 < self.rows.len() {
                    r += 1;
                } else {
                    r = r.saturating_sub(1);
                }
            } else if r > 0 {
                r -= 1;
            } else if r + 1 < self.rows.len() {
                r += 1;
            }
        }
        match self.rows.get(r) {
            Some(GroupedGridRow::Tiles { start, count }) => Some(start + col.min(count - 1)),
            _ => Some(ix),
        }
    }
}

struct InlineRenameState {
    source: Location,
    original_name: String,
    pending: bool,
    generation: u64,
}

/// Selects the filename stem without its extension (or the full name for folders and dotfiles).
fn rename_initial_selection(name: &str, is_dir: bool) -> std::ops::Range<usize> {
    if is_dir {
        return 0..name.len();
    }
    match name.rfind('.') {
        Some(dot) if dot > 0 => 0..dot,
        _ => 0..name.len(),
    }
}

/// Events emitted by [`ListView`] to [`super::MainView`].
#[derive(Clone, Debug, PartialEq)]
pub enum ListViewEvent {
    OpenContextMenu {
        position: Point<Pixels>,
    },
    DropTransfer {
        sources: Vec<Location>,
        dest_dir: Location,
        operation: DropOperation,
    },
    OpenExecutablePrompt {
        path: PathBuf,
        kind: ExecutableKind,
        needs_exec_bit: bool,
    },
}

/// View rendering directory entries in Details, Compact List, or Grid mode with a draggable scrollbar.
pub struct ListView {
    pub app_state: Entity<AppState>,
    /// Source of the current local date, read once per render.
    pub clock: Box<dyn Fn() -> NaiveDate>,
    today: NaiveDate,
    pub focus_handle: FocusHandle,
    pub scroll_handle: UniformListScrollHandle,
    pub grouped_list_state: ListState,
    grouped_layout: GroupedGridLayout,
    /// The rows of `drawn_listing` and how far they were scrolled, once those of a new listing
    /// replaced them.
    replaced_grouped_layout: Option<(GroupedGridLayout, Pixels)>,
    followed_file: Option<FollowedFile>,
    pub scrollbar_state: ScrollbarState,
    pub scrollbar_drag: Rc<RefCell<ScrollbarDrag>>,
    pub row_height: Pixels,
    grid_metrics: GridMetrics,
    grid_columns: usize,
    pending_list_width: Option<Pixels>,
    last_expected_list_width: Option<Pixels>,
    last_view_mode: ViewMode,
    last_grouped_grid: bool,
    ctrl_scroll_accum_y: f32,
    rubber_band: Option<RubberBand>,
    dragging_locations: Arc<HashSet<Location>>,
    hovered_location: Option<Location>,
    pressed_location: Option<Location>,
    hovered_header: Option<u8>,
    last_listing_revision: u64,
    last_location: Option<Location>,
    /// The listing drawn last, which a new one is compared with row by row.
    drawn_listing: PreparedListing,
    prev_deletion_watermark: Option<Instant>,
    nav_anim: Option<(Instant, NavigationDirection)>,
    reorder_offsets: HashMap<Location, ReorderOffset>,
    flash_inserts: HashMap<Location, Instant>,
    calm_inserts: HashMap<Location, Instant>,
    exiting_rows: Vec<ExitingRow>,
    exiting_scroll_top: usize,
    motion: MotionTracker<ListMotionKey>,
    special_folders: SpecialFolders,
    row_cache: RowCache,
    pending_icon_probes: Vec<IconProbe>,
    resolved_icon_cache: HashMap<(IconName, u16), ResolvedIcon>,
    base_icon_color_cache: HashMap<IconName, Hsla>,
    cached_icon_prefs: IconPreferences,
    cached_icon_generation: u64,
    thumbnails: ThumbnailCache,
    thumbnail_bucket_px: u32,
    thumbnail_generation: Arc<AtomicU64>,
    folder_previews: FolderPreviewCache,
    folder_preview_bucket: (u32, u32),
    folder_preview_generation: Arc<AtomicU64>,
    thumbnail_notify_task: Option<Task<()>>,
    cached_theme: Option<Theme>,
    cached_grid_font: Option<SharedString>,
    rename_input: Entity<TextInput>,
    rename_state: Option<InlineRenameState>,
    rename_generation: u64,
    restore_focus_after_rename: bool,
    requested_frame_in_render: bool,
    animation_frame_requests: usize,
    last_frame_requested_view: Option<gpui::EntityId>,
    /// How many times this view was drawn, for tests of what a change draws again.
    #[doc(hidden)]
    pub render_count: usize,
}

impl EventEmitter<ListViewEvent> for ListView {}

impl Focusable for ListView {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ListView {
    pub fn new(app_state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        cx.observe(&app_state, |_, _, cx| cx.notify()).detach();
        let (
            initial_rev,
            initial_loc,
            initial_listing,
            initial_mode,
            initial_grouped,
            initial_icon_prefs,
            initial_grid_metrics,
            initial_thumbnail_bucket_px,
            initial_folder_preview_bucket,
            initial_row_height,
        ) = {
            let state = app_state.read(cx);
            let cur = state.current_location.clone();
            let grid_icon_px = state.settings.grid_icon_size;
            let list_icon_px = state.settings.list_icon_size;
            (
                state.listing_revision,
                cur,
                state.listing(),
                state.view_mode,
                state.is_grouped_grid(),
                state.icon_config.active.clone(),
                GridMetrics::for_icon_px(grid_icon_px),
                thumbnail_bucket_px(grid_icon_px),
                folder_preview_bucket_px(grid_icon_px),
                base_row_height(
                    state.view_mode,
                    state.settings.list_density,
                    grid_icon_px,
                    list_icon_px,
                ),
            )
        };
        Self {
            app_state,
            clock: Box::new(local_today),
            today: local_today(),
            focus_handle: cx.focus_handle(),
            scroll_handle: UniformListScrollHandle::new(),
            grouped_list_state: ListState::new(0, ListAlignment::Top, px(320.)),
            grouped_layout: GroupedGridLayout::default(),
            replaced_grouped_layout: None,
            followed_file: None,
            scrollbar_state: ScrollbarState::default(),
            scrollbar_drag: Rc::new(RefCell::new(ScrollbarDrag::default())),
            row_height: initial_row_height,
            grid_metrics: initial_grid_metrics,
            grid_columns: DEFAULT_GRID_COLUMNS,
            pending_list_width: None,
            last_expected_list_width: None,
            last_view_mode: initial_mode,
            last_grouped_grid: initial_grouped,
            ctrl_scroll_accum_y: 0.0,
            rubber_band: None,
            dragging_locations: Arc::new(HashSet::new()),
            hovered_location: None,
            pressed_location: None,
            hovered_header: None,
            last_listing_revision: initial_rev,
            last_location: Some(initial_loc),
            drawn_listing: initial_listing,
            prev_deletion_watermark: None,
            nav_anim: None,
            reorder_offsets: HashMap::new(),
            flash_inserts: HashMap::new(),
            calm_inserts: HashMap::new(),
            exiting_rows: Vec::new(),
            exiting_scroll_top: 0,
            motion: MotionTracker::new(),
            special_folders: SpecialFolders::from_system(),
            row_cache: RowCache::default(),
            pending_icon_probes: Vec::new(),
            resolved_icon_cache: HashMap::new(),
            base_icon_color_cache: HashMap::new(),
            cached_icon_prefs: initial_icon_prefs,
            cached_icon_generation: 0,
            thumbnails: ThumbnailCache::default(),
            thumbnail_bucket_px: initial_thumbnail_bucket_px,
            thumbnail_generation: Arc::new(AtomicU64::new(0)),
            folder_previews: FolderPreviewCache::default(),
            folder_preview_bucket: initial_folder_preview_bucket,
            folder_preview_generation: Arc::new(AtomicU64::new(0)),
            thumbnail_notify_task: None,
            cached_theme: None,
            cached_grid_font: None,
            rename_input: cx.new(TextInput::inline),
            rename_state: None,
            rename_generation: 0,
            restore_focus_after_rename: false,
            requested_frame_in_render: false,
            animation_frame_requests: 0,
            last_frame_requested_view: None,
            render_count: 0,
        }
    }

    /// Active column count when rendering in [`ViewMode::Grid`].
    pub fn grid_columns(&self) -> usize {
        self.grid_columns
    }

    /// Returns the entry currently held in a pressed visual state, if any.
    pub fn pressed_location(&self) -> Option<&Location> {
        self.pressed_location.as_ref()
    }

    /// Returns `true` while an inline rename input is active in the file list.
    pub fn is_renaming(&self) -> bool {
        self.rename_state.is_some()
    }

    /// Location currently being renamed inline, if any.
    pub fn renaming_location(&self) -> Option<&Location> {
        self.rename_state.as_ref().map(|r| &r.source)
    }

    /// Inline rename text input entity (for focus and selection inspection).
    pub fn rename_input(&self) -> &Entity<TextInput> {
        &self.rename_input
    }

    fn is_renaming_location(&self, loc: &Location) -> bool {
        self.rename_state.as_ref().is_some_and(|r| r.source == *loc)
    }

    /// Starts inline renaming for the currently selected single entry, if any.
    pub fn begin_rename_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let target = {
            let state = self.app_state.read(cx);
            let selected = state.selected_locations();
            let [loc] = selected.as_slice() else {
                return false;
            };
            let ix = state.entry_index_of(loc.path());
            let entry = ix.and_then(|i| state.entries.get(i));
            match (ix, entry) {
                (Some(ix), Some(entry)) => Some((
                    ix,
                    loc.clone(),
                    entry.name.to_string_lossy().into_owned(),
                    entry.is_dir(),
                )),
                _ => None,
            }
        };
        let Some((ix, source, name, is_dir)) = target else {
            return false;
        };
        self.scroll_to_item(ix);
        let selection = rename_initial_selection(&name, is_dir);
        self.rename_generation = self.rename_generation.wrapping_add(1);
        self.rename_state = Some(InlineRenameState {
            source,
            original_name: name.clone(),
            pending: false,
            generation: self.rename_generation,
        });
        self.restore_focus_after_rename = false;
        self.rename_input.update(cx, |input, cx| {
            input.set_text_with_selection(name, selection, cx);
        });
        self.rename_input.read(cx).focus_handle.focus(window);
        cx.notify();
        true
    }

    /// Validates and submits the active inline rename asynchronously on the background executor.
    pub fn commit_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(active) = self.rename_state.as_ref() else {
            return;
        };
        if active.pending {
            return;
        }
        let source = active.source.clone();
        let original_name = active.original_name.clone();
        let raw_text = self.rename_input.read(cx).text().to_string();

        let valid_name = match validate_entry_name(&raw_text) {
            Ok(name) => name.to_string(),
            Err(err) => {
                self.app_state.update(cx, |state, _| state.set_status(err));
                self.rename_input.update(cx, |input, cx| {
                    input.trigger_shake(cx);
                });
                self.rename_input.read(cx).focus_handle.focus(window);
                cx.notify();
                return;
            }
        };

        if valid_name == original_name {
            self.cancel_rename(window, cx);
            return;
        }

        let Some(backend) = self.app_state.read(cx).backend_for(&source) else {
            self.app_state.update(cx, |state, _| {
                state.set_error("Servidor não está conectado")
            });
            self.rename_input.update(cx, |input, cx| {
                input.trigger_shake(cx);
            });
            self.rename_input.read(cx).focus_handle.focus(window);
            cx.notify();
            return;
        };

        self.rename_generation = self.rename_generation.wrapping_add(1);
        let gen = self.rename_generation;
        if let Some(state) = self.rename_state.as_mut() {
            state.pending = true;
            state.generation = gen;
        }
        let source_bg = source.clone();
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(
                    async move { rename_location_on_backend(&*backend, &source_bg, &valid_name) },
                )
                .await;

            let _ = this.update(cx, |this, cx| {
                if this.rename_generation != gen {
                    return;
                }
                match result {
                    Ok(target) => {
                        this.rename_state = None;
                        this.restore_focus_after_rename = true;
                        this.app_state.update(cx, |state, cx| {
                            apply_rename_result(state, &source, &target);
                            cx.notify();
                        });
                        cx.notify();
                    }
                    Err(err) => {
                        if let Some(state) = this.rename_state.as_mut() {
                            state.pending = false;
                        }
                        this.app_state.update(cx, |state, _| state.set_error(err));
                        this.rename_input.update(cx, |input, cx| {
                            input.trigger_shake(cx);
                        });
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    /// Cancels inline renaming without modifying the entry and restores focus to the list.
    pub fn cancel_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.rename_state.take().is_some() {
            self.rename_generation = self.rename_generation.wrapping_add(1);
            self.restore_focus_after_rename = false;
            self.focus_handle.focus(window);
            cx.notify();
        }
    }

    /// Records the list viewport width derived from the shell layout so grid columns reflow
    /// in the same frame as a window or pane resize instead of lagging behind painted bounds.
    pub(crate) fn set_expected_list_width(&mut self, width: Pixels) {
        let width = width.max(px(0.));
        if self.last_expected_list_width != Some(width) {
            self.last_expected_list_width = Some(width);
            self.pending_list_width = Some(width);
        }
    }

    /// Group section headings currently built for grouped grid mode.
    pub fn grouped_section_labels(&self) -> Vec<String> {
        self.grouped_layout
            .rows
            .iter()
            .filter_map(|row| match row {
                GroupedGridRow::Header { label, .. } => Some(label.to_string()),
                GroupedGridRow::Tiles { .. } => None,
            })
            .collect()
    }

    /// Grid thumbnails decoded and held in memory.
    pub fn ready_thumbnail_count(&self) -> usize {
        self.thumbnails.ready_count()
    }

    /// Grid folder previews decoded and held in memory.
    pub fn ready_folder_preview_count(&self) -> usize {
        self.folder_previews.ready_count()
    }

    /// Number of individual item thumbnails cached for a ready folder preview of `location`.
    pub fn ready_folder_preview_item_image_count(&self, location: &Location) -> Option<usize> {
        self.folder_previews.ready_item_image_count(location)
    }

    /// Size and date text held for the row at `ix`, or `None` until that row is rendered.
    pub fn cached_row_details(&self, ix: usize) -> Option<(SharedString, SharedString)> {
        let (_, size, date) = self.cached_row(ix)?.text.as_ref()?;
        Some((size.clone(), date.clone()))
    }

    /// The icon held for the row at `ix`, or `None` until that row is rendered.
    #[doc(hidden)]
    pub fn cached_icon(&self, ix: usize) -> Option<IconName> {
        self.cached_row(ix)?.icon
    }

    /// The lines of the label held for the tile at `ix`, or `None` until that tile is rendered.
    #[doc(hidden)]
    pub fn cached_label(&self, ix: usize) -> Option<(SharedString, Option<SharedString>)> {
        self.cached_row(ix)?.grid_label.clone()
    }

    fn cached_row(&self, ix: usize) -> Option<&CachedRow> {
        let entry = self.drawn_listing.entries.get(ix)?;
        let location = entry_location(self.last_location.as_ref()?, entry);
        let row = self.row_cache.rows.get(&location)?;
        (row.stamp == RowStamp::of(entry)).then_some(row)
    }

    #[doc(hidden)]
    pub fn cached_row_count(&self) -> usize {
        self.row_cache.rows.len()
    }

    /// Whether the row of `location` is playing the entrance of a new item.
    #[doc(hidden)]
    pub fn is_row_entering(&self, location: &Location) -> bool {
        self.flash_inserts.contains_key(location) || self.calm_inserts.contains_key(location)
    }

    pub fn animation_frame_requests(&self) -> usize {
        self.animation_frame_requests
    }

    pub fn last_frame_requested_view(&self) -> Option<gpui::EntityId> {
        self.last_frame_requested_view
    }

    pub fn row_hover_value(&self, loc: &Location, now: Instant, reduced: bool) -> f32 {
        self.motion
            .scalar_or(&ListMotionKey::Hover(loc.clone()), 0.0, now, reduced)
    }

    pub fn row_select_value(&self, loc: &Location, now: Instant, reduced: bool) -> f32 {
        self.motion
            .scalar_or(&ListMotionKey::SelectBg(loc.clone()), 0.0, now, reduced)
    }

    fn current_view_mode(&self, cx: &gpui::App) -> ViewMode {
        self.app_state.read(cx).view_mode
    }

    fn is_grouped_grid(&self, cx: &gpui::App) -> bool {
        self.app_state.read(cx).is_grouped_grid()
    }

    fn sync_today(&mut self, cx: &mut Context<Self>) {
        let today = (self.clock)();
        if today == self.today {
            return;
        }
        self.today = today;
        self.row_cache.clear_text();
        self.app_state
            .update(cx, |state, _| state.regroup_by_date(today));
    }

    /// Where to scroll so that what was on screen stays there, now that `self.grouped_layout`
    /// replaced `old`, which was scrolled by `scroll` with `top_row` first, and the file that this
    /// follows. That is `followed`, or else the first file on screen that is still in its place
    /// among the others, or the nearest one above the screen, which is not remembered. `None` when
    /// none of the files is left and they were at most [`MAX_FILES_TO_FOLLOW`].
    fn kept_grouped_scroll(
        &self,
        old: &GroupedGridLayout,
        top_row: usize,
        scroll: Pixels,
        followed: Option<FollowedFile>,
        state: &AppState,
    ) -> Option<(Pixels, Option<FollowedFile>)> {
        let drawn = &self.drawn_listing;
        let new = &self.grouped_layout;
        // Where the row of the file at `ix` starts now, if that file is still in its place.
        let new_top = |ix: usize| {
            let entry = drawn.entries.get(ix)?;
            let new_ix = state.entry_index_of(&entry.path)?;
            sorts_the_same(entry, state.entries.get(new_ix)?, state.sort_column)
                .then(|| px(new.row_tops[new.entry_pos[new_ix].0]))
        };
        if let Some(followed) = followed {
            if let Some(top) = drawn.index.get(&followed.path).and_then(|ix| new_top(*ix)) {
                return Some((top - followed.y, Some(followed)));
            }
        }

        if old.revision != self.last_listing_revision {
            // Rows of a listing that was itself replaced before it was drawn.
            return Some((scroll, None));
        }
        let first = old.first_entry_from(top_row)?;
        let old_top = |ix: usize| px(old.row_tops[old.entry_pos[ix].0]);
        let screen_end = scroll + self.grouped_list_state.viewport_bounds().size.height;
        let on_screen = (first..old.entry_pos.len()).take_while(|ix| old_top(*ix) < screen_end);
        let above = (0..first).rev().take(MAX_FILES_TO_FOLLOW);
        let found = on_screen
            .chain(above)
            .find_map(|ix| Some((ix, new_top(ix)?)));
        if let Some((ix, top)) = found {
            let y = old_top(ix) - scroll;
            let path = drawn.entries[ix].path.clone();
            // A file from above only stands in for those that left the screen. Files created
            // after it must not push away the ones seen now, so the next one is chosen from them.
            let followed = (ix >= first).then_some(FollowedFile { path, y, scroll });
            return Some((top - y, followed));
        }
        let is_other_folder = drawn.entries.len() <= MAX_FILES_TO_FOLLOW
            && !drawn
                .entries
                .iter()
                .any(|entry| state.entry_index_of(&entry.path).is_some());
        (!is_other_folder).then_some((scroll, None))
    }

    /// Where the row of the entry at `ix` starts in the grouped grid, measured down from the top
    /// of the visible area; negative when the row starts above it.
    pub fn grouped_row_y(&self, ix: usize) -> Option<Pixels> {
        Some(self.grouped_layout.entry_top(ix)? - self.grouped_scroll_px())
    }

    fn grouped_scroll_px(&self) -> Pixels {
        let top = self.grouped_list_state.logical_scroll_top();
        let row_top = self.grouped_layout.row_tops.get(top.item_ix);
        px(row_top.copied().unwrap_or(0.)) + top.offset_in_item
    }

    fn sync_grouped_layout(&mut self, state: &AppState, cols: usize, force_reset: bool) {
        let cols = cols.max(1);
        let grid_row_h = self.grid_metrics.row_height / px(1.);
        let needs_rebuild = force_reset
            || self.grouped_layout.revision != state.listing_revision
            || self.grouped_layout.sort_column != state.sort_column
            || self.grouped_layout.cols != cols
            || (self.grouped_layout.tile_row_height - grid_row_h).abs() > f32::EPSILON
            || self.grouped_layout.entry_pos.len() != state.entries.len();
        if needs_rebuild {
            let is_new_listing = self.grouped_layout.revision != state.listing_revision
                && self.last_location.as_ref() == Some(&state.current_location)
                && self.grouped_layout.sort_column == state.sort_column
                && self.grouped_layout.sort_direction == state.sort_direction;
            let top_row = self.grouped_list_state.logical_scroll_top().item_ix;
            let scroll = self.grouped_scroll_px();
            // Any other scroll since then is a new place to keep, also where the end of a shorter
            // list stopped the grid: files created there later must not pull it back.
            let followed = self
                .followed_file
                .take()
                .filter(|followed| (followed.scroll - scroll).abs() < px(0.5));
            let prepared = state
                .listing()
                .groups
                .filter(|groups| groups.column == state.sort_column && groups.today == self.today);
            let built;
            let sections = match &prepared {
                Some(groups) => &groups.sections,
                None => {
                    built = build_entry_groups_with_date(
                        &state.entries,
                        state.sort_column,
                        self.today,
                        system_time_to_local_date,
                    );
                    &built
                }
            };
            let layout = GroupedGridLayout::build(sections, state, cols, grid_row_h);
            let old = std::mem::replace(&mut self.grouped_layout, layout);
            self.grouped_list_state
                .reset(self.grouped_layout.rows.len());
            // A list at its start stays there.
            let kept = if is_new_listing && scroll > px(0.) {
                self.kept_grouped_scroll(&old, top_row, scroll, followed, state)
            } else {
                None
            };
            if !force_reset && old.revision == self.last_listing_revision {
                self.replaced_grouped_layout = Some((old, scroll));
            }
            if let Some((target, followed)) = kept {
                let row_tops = &self.grouped_layout.row_tops;
                scroll_list_to_px(&self.grouped_list_state, row_tops, target);
                let scroll = self.grouped_scroll_px();
                self.followed_file = followed.map(|file| FollowedFile { scroll, ..file });
            }
        }
    }

    fn active_grid_columns(&self, grouped: bool) -> usize {
        let primary = if grouped {
            self.grouped_list_state.viewport_bounds().size.width
        } else {
            self.scroll_handle
                .0
                .borrow()
                .base_handle
                .bounds()
                .size
                .width
        };
        let width = if primary > px(0.) {
            primary
        } else if grouped {
            self.scroll_handle
                .0
                .borrow()
                .base_handle
                .bounds()
                .size
                .width
        } else {
            self.grouped_list_state.viewport_bounds().size.width
        };
        if width > px(0.) {
            grid_columns_for_width_with_tile(width, self.grid_metrics.tile_width)
        } else {
            self.grid_columns
        }
    }

    fn effective_row_height(&self, item_count: usize) -> Pixels {
        let fallback = self.row_height;
        if item_count == 0 {
            return fallback;
        }
        self.scroll_handle
            .0
            .borrow()
            .last_item_size
            .map(|s| s.contents.height / (item_count as f32))
            .filter(|h| *h > px(0.))
            .unwrap_or(fallback)
    }

    fn visible_row_count(&self, view_mode: ViewMode, item_count: usize) -> usize {
        let list_h = self
            .scroll_handle
            .0
            .borrow()
            .base_handle
            .bounds()
            .size
            .height;
        let row_h = self.effective_row_height(item_count);
        if list_h > px(0.) && row_h > px(0.) {
            ((list_h / row_h).floor() as usize).max(1)
        } else if view_mode == ViewMode::Grid {
            6
        } else {
            25
        }
    }

    /// Scrolls to bring the entry at index `ix` into view (converting to row index in Grid mode).
    pub fn scroll_to_item(&self, ix: usize) {
        if self.last_grouped_grid {
            if let Some(&(row_ix, _)) = self.grouped_layout.entry_pos.get(ix) {
                let metrics = variable_list_scroll_metrics(
                    &self.grouped_list_state,
                    &self.grouped_layout.row_tops,
                    6,
                );
                let item_top = px(self
                    .grouped_layout
                    .row_tops
                    .get(row_ix)
                    .copied()
                    .unwrap_or(0.0));
                let item_bottom = px(self
                    .grouped_layout
                    .row_tops
                    .get(row_ix + 1)
                    .copied()
                    .unwrap_or(item_top / px(1.)));
                if metrics.viewport_height <= px(0.) {
                    let target_row = if row_ix > 0
                        && matches!(
                            self.grouped_layout.rows.get(row_ix - 1),
                            Some(GroupedGridRow::Header { .. })
                        ) {
                        row_ix - 1
                    } else {
                        row_ix
                    };
                    self.grouped_list_state.scroll_to(ListOffset {
                        item_ix: target_row,
                        offset_in_item: px(0.),
                    });
                } else if item_top < metrics.scroll_px {
                    let target_row = if row_ix > 0
                        && matches!(
                            self.grouped_layout.rows.get(row_ix - 1),
                            Some(GroupedGridRow::Header { .. })
                        ) {
                        row_ix - 1
                    } else {
                        row_ix
                    };
                    let top_px = px(self
                        .grouped_layout
                        .row_tops
                        .get(target_row)
                        .copied()
                        .unwrap_or(0.0));
                    scroll_list_to_px(
                        &self.grouped_list_state,
                        &self.grouped_layout.row_tops,
                        top_px.clamp(px(0.), metrics.max_scroll_px),
                    );
                } else if item_bottom > metrics.scroll_px + metrics.viewport_height {
                    let target = (item_bottom - metrics.viewport_height)
                        .clamp(px(0.), metrics.max_scroll_px);
                    scroll_list_to_px(
                        &self.grouped_list_state,
                        &self.grouped_layout.row_tops,
                        target,
                    );
                }
            }
            return;
        }
        let row_ix = if self.last_view_mode == ViewMode::Grid {
            ix / self.grid_columns.max(1)
        } else {
            ix
        };
        self.scroll_handle
            .scroll_to_item(row_ix, ScrollStrategy::Top);
    }

    /// Scrolls strictly to the top item.
    pub fn scroll_to_top(&self) {
        if self.last_grouped_grid {
            self.grouped_list_state.scroll_to(ListOffset {
                item_ix: 0,
                offset_in_item: px(0.),
            });
            return;
        }
        self.scroll_handle
            .scroll_to_item_strict(0, ScrollStrategy::Top);
    }

    /// Scrolls strictly to the bottom item.
    pub fn scroll_to_bottom(&self) {
        if self.last_grouped_grid {
            let metrics = variable_list_scroll_metrics(
                &self.grouped_list_state,
                &self.grouped_layout.row_tops,
                6,
            );
            if metrics.can_scroll {
                scroll_list_to_px(
                    &self.grouped_list_state,
                    &self.grouped_layout.row_tops,
                    metrics.max_scroll_px,
                );
            } else if !self.grouped_layout.rows.is_empty() {
                self.grouped_list_state.scroll_to(ListOffset {
                    item_ix: self.grouped_layout.rows.len() - 1,
                    offset_in_item: px(0.),
                });
            }
            return;
        }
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
            let prev = state.selected_index();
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

    fn on_entry_click_at(
        &mut self,
        ix: usize,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(entry) = self.app_state.read(cx).entries.get(ix).cloned() {
            self.on_entry_click(ix, entry, event, window, cx);
        }
    }

    pub fn on_entry_click(
        &mut self,
        ix: usize,
        entry: Entry,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_rename(window, cx);
        self.focus_handle.focus(window);
        cx.stop_propagation();

        if event.button != MouseButton::Left {
            return;
        }

        if event.click_count == 2 && !event.modifiers.shift && !event.modifiers.secondary() {
            self.open_entry(entry, cx);
            return;
        }

        self.app_state.update(cx, |state, cx| {
            let location = state.location_of(&entry);
            if event.modifiers.shift {
                state.select_range_to(ix, event.modifiers.secondary());
                cx.notify();
            } else if event.modifiers.secondary() {
                state.toggle_select_location(location);
                cx.notify();
            } else if state.press_location(location) {
                // A multi-selection stays intact on press so dragging moves all selected items;
                // a plain click without drag collapses it on mouse release.
                cx.notify();
            }
        });
        cx.notify();
    }

    fn on_entry_right_click_at(
        &mut self,
        ix: usize,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(entry) = self.app_state.read(cx).entries.get(ix).cloned() {
            self.on_entry_right_click(entry, event, window, cx);
        }
    }

    pub fn on_entry_right_click(
        &mut self,
        entry: Entry,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_rename(window, cx);
        self.focus_handle.focus(window);
        cx.stop_propagation();

        self.app_state.update(cx, |state, cx| {
            let location = state.location_of(&entry);
            if state.press_location(location) {
                cx.notify();
            }
        });
        cx.emit(ListViewEvent::OpenContextMenu {
            position: event.position,
        });
    }

    fn on_list_right_click(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_rename(window, cx);
        self.focus_handle.focus(window);
        let (entry_count, view_mode, grouped) = {
            let state = self.app_state.read(cx);
            (
                state.entries.len(),
                state.view_mode,
                state.is_grouped_grid(),
            )
        };
        if let Some(ix) = self.entry_index_at(event.position, entry_count, view_mode, grouped) {
            if let Some(entry) = self.app_state.read(cx).entries.get(ix).cloned() {
                self.on_entry_right_click(entry, event, window, cx);
                return;
            }
        }
        self.app_state.update(cx, |state, cx| {
            if state.clear_selection() {
                cx.notify();
            }
        });
        cx.emit(ListViewEvent::OpenContextMenu {
            position: event.position,
        });
    }

    pub fn open_context_menu_from_keyboard(&mut self, cx: &mut Context<Self>) {
        let (entry_count, selected_ix, view_mode, grouped) = {
            let state = self.app_state.read(cx);
            (
                state.entries.len(),
                state.selected_index(),
                state.view_mode,
                state.is_grouped_grid(),
            )
        };
        let cols = self.active_grid_columns(grouped);
        if grouped {
            let state = self.app_state.read(cx);
            self.sync_grouped_layout(state, cols, false);
            let list_bounds = self.grouped_list_state.viewport_bounds();
            let metrics = variable_list_scroll_metrics(
                &self.grouped_list_state,
                &self.grouped_layout.row_tops,
                6,
            );
            let position = if list_bounds.size.width > px(0.) && list_bounds.size.height > px(0.) {
                if let Some((row_ix, col)) =
                    selected_ix.and_then(|ix| self.grouped_layout.entry_pos.get(ix).copied())
                {
                    let row_top = px(self
                        .grouped_layout
                        .row_tops
                        .get(row_ix)
                        .copied()
                        .unwrap_or(0.0));
                    let tile_x = list_bounds.left()
                        + GRID_PAD_X
                        + (self.grid_metrics.tile_width + GRID_GAP) * (col as f32)
                        + self.grid_metrics.tile_width / 2.0;
                    let tile_y = list_bounds.top() + row_top - metrics.scroll_px
                        + GRID_GAP / 2.0
                        + self.grid_metrics.tile_height / 2.0;
                    point(
                        tile_x.clamp(list_bounds.left(), list_bounds.right()),
                        tile_y.clamp(list_bounds.top(), list_bounds.bottom()),
                    )
                } else {
                    point(list_bounds.left() + px(16.), list_bounds.top() + px(16.))
                }
            } else {
                point(px(120.), px(120.))
            };
            cx.emit(ListViewEvent::OpenContextMenu { position });
            return;
        }
        let item_count = if view_mode == ViewMode::Grid {
            entry_count.div_ceil(cols)
        } else {
            entry_count
        };
        let row_h = self.effective_row_height(item_count);
        let (list_bounds, scroll_offset) = {
            let scroll = self.scroll_handle.0.borrow();
            (scroll.base_handle.bounds(), scroll.base_handle.offset())
        };
        let position = if list_bounds.size.width > px(0.) && list_bounds.size.height > px(0.) {
            match (view_mode, selected_ix) {
                (ViewMode::Grid, Some(ix)) => {
                    let row = ix / cols;
                    let col = ix % cols;
                    let tile_x = list_bounds.left()
                        + GRID_PAD_X
                        + (self.grid_metrics.tile_width + GRID_GAP) * (col as f32)
                        + self.grid_metrics.tile_width / 2.0;
                    let tile_y = list_bounds.top()
                        + row_h * (row as f32)
                        + GRID_GAP / 2.0
                        + self.grid_metrics.tile_height / 2.0
                        + scroll_offset.y;
                    point(
                        tile_x.clamp(list_bounds.left(), list_bounds.right()),
                        tile_y.clamp(list_bounds.top(), list_bounds.bottom()),
                    )
                }
                (_, Some(ix)) => point(
                    list_bounds.left() + px(120.),
                    (list_bounds.top() + row_h * ((ix + 1) as f32) + scroll_offset.y)
                        .clamp(list_bounds.top(), list_bounds.bottom()),
                ),
                (_, None) => point(list_bounds.left() + px(16.), list_bounds.top() + px(16.)),
            }
        } else {
            point(px(120.), px(120.))
        };
        cx.emit(ListViewEvent::OpenContextMenu { position });
    }

    pub fn select_all(&mut self, cx: &mut Context<Self>) {
        self.app_state.update(cx, |state, cx| {
            state.select_all_entries();
            cx.notify();
        });
        cx.notify();
    }

    pub fn clear_selection(&mut self, cx: &mut Context<Self>) {
        self.app_state.update(cx, |state, cx| {
            if state.clear_selection() {
                cx.notify();
            }
        });
        cx.notify();
    }

    fn entry_index_at(
        &self,
        position: Point<Pixels>,
        entry_count: usize,
        view_mode: ViewMode,
        grouped: bool,
    ) -> Option<usize> {
        if grouped {
            let list_bounds = self.grouped_list_state.viewport_bounds();
            if position.x < list_bounds.left()
                || position.x > list_bounds.right()
                || position.y < list_bounds.top()
                || position.y > list_bounds.bottom()
            {
                return None;
            }
            let metrics = variable_list_scroll_metrics(
                &self.grouped_list_state,
                &self.grouped_layout.row_tops,
                6,
            );
            let rel_y = (position.y - list_bounds.top() + metrics.scroll_px) / px(1.);
            let row_ix = self.grouped_layout.row_at_y(rel_y)?;
            let GroupedGridRow::Tiles { start, count } = self.grouped_layout.rows[row_ix] else {
                return None;
            };
            let in_row_y = px(rel_y - self.grouped_layout.row_tops[row_ix]);
            let tile_top_pad = GRID_GAP / 2.0;
            if in_row_y < tile_top_pad || in_row_y > tile_top_pad + self.grid_metrics.tile_height {
                return None;
            }
            let rel_x = position.x - list_bounds.left() - GRID_PAD_X;
            if rel_x < px(0.) {
                return None;
            }
            let stride_x = self.grid_metrics.tile_width + GRID_GAP;
            let col = (rel_x / stride_x).floor() as usize;
            if col >= count {
                return None;
            }
            let in_col_x = rel_x - stride_x * (col as f32);
            if in_col_x > self.grid_metrics.tile_width {
                return None;
            }
            let ix = start + col;
            return (ix < entry_count).then_some(ix);
        }
        let state = self.scroll_handle.0.borrow();
        let list_bounds = state.base_handle.bounds();
        let scroll_offset = state.base_handle.offset();
        drop(state);
        if position.x < list_bounds.left()
            || position.x > list_bounds.right()
            || position.y < list_bounds.top()
            || position.y > list_bounds.bottom()
        {
            return None;
        }
        let rel_y = position.y - list_bounds.top() - scroll_offset.y;
        if rel_y < px(0.) {
            return None;
        }
        if view_mode == ViewMode::Grid {
            let cols = self.active_grid_columns(false);
            let row_count = entry_count.div_ceil(cols);
            let row_h = self.effective_row_height(row_count);
            if row_h <= px(0.) {
                return None;
            }
            let row = (rel_y / row_h).floor() as usize;
            let in_row_y = rel_y - row_h * (row as f32);
            let tile_top_pad = GRID_GAP / 2.0;
            if in_row_y < tile_top_pad || in_row_y > tile_top_pad + self.grid_metrics.tile_height {
                return None;
            }
            let rel_x = position.x - list_bounds.left() - GRID_PAD_X;
            if rel_x < px(0.) {
                return None;
            }
            let stride_x = self.grid_metrics.tile_width + GRID_GAP;
            let col = (rel_x / stride_x).floor() as usize;
            if col >= cols {
                return None;
            }
            let in_col_x = rel_x - stride_x * (col as f32);
            if in_col_x > self.grid_metrics.tile_width {
                return None;
            }
            let ix = row * cols + col;
            return (ix < entry_count).then_some(ix);
        }
        if position.x < list_bounds.left() + size::ROW_INSET
            || position.x > list_bounds.right() - size::ROW_INSET
        {
            return None;
        }
        let row_h = self.effective_row_height(entry_count);
        if row_h <= px(0.) {
            return None;
        }
        let ix = (rel_y / row_h).floor() as usize;
        (ix < entry_count).then_some(ix)
    }

    fn on_list_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.button != MouseButton::Left {
            return;
        }
        let (entry_count, view_mode, grouped) = {
            let state = self.app_state.read(cx);
            (
                state.entries.len(),
                state.view_mode,
                state.is_grouped_grid(),
            )
        };
        if self
            .entry_index_at(event.position, entry_count, view_mode, grouped)
            .is_some()
        {
            return;
        }
        self.cancel_rename(window, cx);
        self.focus_handle.focus(window);
        let base_selection = if event.modifiers.secondary() {
            Some(Arc::new(
                self.app_state.read(cx).selection.locations().clone(),
            ))
        } else {
            self.app_state.update(cx, |state, cx| {
                if state.clear_selection() {
                    cx.notify();
                }
            });
            None
        };
        self.rubber_band = Some(RubberBand {
            start: event.position,
            current: event.position,
            base_selection,
            last_touched: None,
        });
        cx.notify();
    }

    fn on_list_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ref mut rb) = self.rubber_band else {
            return;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            self.rubber_band = None;
            cx.notify();
            return;
        }
        rb.current = event.position;
        self.select_under_rubber_band(cx);
    }

    fn select_under_rubber_band(&mut self, cx: &mut Context<Self>) {
        let Some(rb) = self.rubber_band.as_ref().filter(|rb| rb.is_drag()) else {
            return;
        };
        if self.app_state.read(cx).listing_revision != self.last_listing_revision {
            // Where the new rows are is not known yet. The next frame selects them.
            return;
        }

        let (left, top, right, bottom) = rb.rect();
        let base_selection = rb.base_selection.clone();
        let (entry_count, view_mode, grouped) = {
            let state = self.app_state.read(cx);
            (
                state.entries.len(),
                state.view_mode,
                state.is_grouped_grid(),
            )
        };
        let (list_bounds, scroll_offset) = if grouped {
            let metrics = variable_list_scroll_metrics(
                &self.grouped_list_state,
                &self.grouped_layout.row_tops,
                6,
            );
            (
                self.grouped_list_state.viewport_bounds(),
                point(px(0.), -metrics.scroll_px),
            )
        } else {
            let state = self.scroll_handle.0.borrow();
            (state.base_handle.bounds(), state.base_handle.offset())
        };

        if list_bounds.size.width > px(0.)
            && right > list_bounds.left()
            && left < list_bounds.right()
        {
            if grouped {
                let row_count = self.grouped_layout.rows.len();
                if row_count > 0 {
                    let top_rel =
                        ((top - list_bounds.top() - scroll_offset.y).max(px(0.))) / px(1.);
                    let bottom_rel =
                        ((bottom - list_bounds.top() - scroll_offset.y).max(px(0.))) / px(1.);
                    let r_start = self.grouped_layout.row_tops[..row_count]
                        .partition_point(|&t| t <= top_rel)
                        .saturating_sub(1)
                        .min(row_count - 1);
                    let r_end = self.grouped_layout.row_tops[..row_count]
                        .partition_point(|&t| t <= bottom_rel)
                        .saturating_sub(1)
                        .min(row_count - 1);
                    let stride_x = self.grid_metrics.tile_width + GRID_GAP;
                    let mut touched = Vec::new();
                    for r in r_start..=r_end {
                        let GroupedGridRow::Tiles { start, count } = self.grouped_layout.rows[r]
                        else {
                            continue;
                        };
                        let tile_top = list_bounds.top()
                            + px(self.grouped_layout.row_tops[r])
                            + GRID_GAP / 2.0
                            + scroll_offset.y;
                        let tile_bottom = tile_top + self.grid_metrics.tile_height;
                        if tile_bottom <= top || tile_top >= bottom {
                            continue;
                        }
                        for c in 0..count {
                            let ix = start + c;
                            if ix >= entry_count {
                                break;
                            }
                            let tile_left = list_bounds.left() + GRID_PAD_X + stride_x * (c as f32);
                            let tile_right = tile_left + self.grid_metrics.tile_width;
                            if tile_right > left && tile_left < right {
                                touched.push(ix);
                            }
                        }
                    }
                    let next = RubberBandSelection::Indices(touched);
                    let changed = self
                        .rubber_band
                        .as_ref()
                        .is_some_and(|rb| rb.last_touched.as_ref() != Some(&next));
                    if changed {
                        if let Some(rb) = self.rubber_band.as_mut() {
                            rb.last_touched = Some(next);
                        }
                        if let Some(RubberBandSelection::Indices(indices)) = self
                            .rubber_band
                            .as_ref()
                            .and_then(|rb| rb.last_touched.as_ref())
                        {
                            self.app_state.update(cx, |state, cx| {
                                state.select_indices(
                                    indices.iter().copied(),
                                    base_selection.as_deref(),
                                );
                                cx.notify();
                            });
                        }
                    }
                }
            } else if view_mode == ViewMode::Grid {
                let cols = self.active_grid_columns(false);
                let row_count = entry_count.div_ceil(cols);
                let row_h = self.effective_row_height(row_count);
                if row_h > px(0.) && row_count > 0 {
                    let top_rel = (top - list_bounds.top() - scroll_offset.y).max(px(0.));
                    let bottom_rel = (bottom - list_bounds.top() - scroll_offset.y).max(px(0.));
                    let r_start = ((top_rel / row_h).floor() as usize).min(row_count - 1);
                    let r_end = ((bottom_rel / row_h).floor() as usize).min(row_count - 1);
                    let stride_x = self.grid_metrics.tile_width + GRID_GAP;
                    let mut touched = Vec::new();
                    for r in r_start..=r_end {
                        let tile_top = list_bounds.top()
                            + row_h * (r as f32)
                            + GRID_GAP / 2.0
                            + scroll_offset.y;
                        let tile_bottom = tile_top + self.grid_metrics.tile_height;
                        if tile_bottom <= top || tile_top >= bottom {
                            continue;
                        }
                        for c in 0..cols {
                            let ix = r * cols + c;
                            if ix >= entry_count {
                                break;
                            }
                            let tile_left = list_bounds.left() + GRID_PAD_X + stride_x * (c as f32);
                            let tile_right = tile_left + self.grid_metrics.tile_width;
                            if tile_right > left && tile_left < right {
                                touched.push(ix);
                            }
                        }
                    }
                    let next = RubberBandSelection::Indices(touched);
                    let changed = self
                        .rubber_band
                        .as_ref()
                        .is_some_and(|rb| rb.last_touched.as_ref() != Some(&next));
                    if changed {
                        if let Some(rb) = self.rubber_band.as_mut() {
                            rb.last_touched = Some(next);
                        }
                        if let Some(RubberBandSelection::Indices(indices)) = self
                            .rubber_band
                            .as_ref()
                            .and_then(|rb| rb.last_touched.as_ref())
                        {
                            self.app_state.update(cx, |state, cx| {
                                state.select_indices(
                                    indices.iter().copied(),
                                    base_selection.as_deref(),
                                );
                                cx.notify();
                            });
                        }
                    }
                }
            } else {
                let row_h = self.effective_row_height(entry_count);
                if row_h > px(0.) && entry_count > 0 {
                    let top_rel = (top - list_bounds.top() - scroll_offset.y).max(px(0.));
                    let bottom_rel = (bottom - list_bounds.top() - scroll_offset.y).max(px(0.));
                    let r_start = ((top_rel / row_h).floor() as usize).min(entry_count - 1);
                    let r_end = ((bottom_rel / row_h).floor() as usize).min(entry_count - 1);
                    let crosses_rows = right > list_bounds.left() + size::ROW_INSET
                        && left < list_bounds.right() - size::ROW_INSET;
                    let mut range_opt: Option<(usize, usize)> = None;
                    for ix in r_start..=r_end {
                        let row_top = list_bounds.top() + row_h * (ix as f32) + scroll_offset.y;
                        let row_bottom = row_top + row_h;
                        if crosses_rows && row_bottom > top && row_top < bottom {
                            match &mut range_opt {
                                Some((_, end)) => *end = ix,
                                None => range_opt = Some((ix, ix)),
                            }
                        }
                    }
                    let next = match range_opt {
                        Some((start, end)) => RubberBandSelection::Range(start, end),
                        None => RubberBandSelection::Indices(Vec::new()),
                    };
                    let changed = self
                        .rubber_band
                        .as_ref()
                        .is_some_and(|rb| rb.last_touched.as_ref() != Some(&next));
                    if changed {
                        if let Some(rb) = self.rubber_band.as_mut() {
                            rb.last_touched = Some(next);
                        }
                        self.app_state.update(cx, |state, cx| {
                            match range_opt {
                                Some((start, end)) => {
                                    state.select_indices(start..=end, base_selection.as_deref())
                                }
                                None => state
                                    .select_indices(std::iter::empty(), base_selection.as_deref()),
                            }
                            cx.notify();
                        });
                    }
                }
            }
        }
        cx.notify();
    }

    fn on_list_mouse_up(
        &mut self,
        _event: &MouseUpEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.rubber_band.take().is_some() {
            cx.notify();
        }
    }

    pub fn select_next(&mut self, cx: &mut Context<Self>) {
        if self.is_grouped_grid(cx) {
            let cols = self.active_grid_columns(true);
            let target = {
                let state = self.app_state.read(cx);
                self.sync_grouped_layout(state, cols, false);
                self.grouped_layout
                    .vertical_step(state.selected_index(), true)
            };
            self.update_selection(
                cx,
                |s| {
                    let ix = target?;
                    s.select_index(ix);
                    Some(ix)
                },
                Self::scroll_to_item,
            );
        } else if self.current_view_mode(cx) == ViewMode::Grid {
            let cols = self.active_grid_columns(false);
            self.update_selection(cx, |s| s.select_down_by(cols), Self::scroll_to_item);
        } else {
            self.update_selection(cx, AppState::select_next, Self::scroll_to_item);
        }
    }

    pub fn select_previous(&mut self, cx: &mut Context<Self>) {
        if self.is_grouped_grid(cx) {
            let cols = self.active_grid_columns(true);
            let target = {
                let state = self.app_state.read(cx);
                self.sync_grouped_layout(state, cols, false);
                self.grouped_layout
                    .vertical_step(state.selected_index(), false)
            };
            self.update_selection(
                cx,
                |s| {
                    let ix = target?;
                    s.select_index(ix);
                    Some(ix)
                },
                Self::scroll_to_item,
            );
        } else if self.current_view_mode(cx) == ViewMode::Grid {
            let cols = self.active_grid_columns(false);
            self.update_selection(cx, |s| s.select_up_by(cols), Self::scroll_to_item);
        } else {
            self.update_selection(cx, AppState::select_previous, Self::scroll_to_item);
        }
    }

    pub fn select_right(&mut self, cx: &mut Context<Self>) {
        if self.current_view_mode(cx) == ViewMode::Grid {
            self.update_selection(cx, AppState::select_next, Self::scroll_to_item);
        }
    }

    pub fn select_left(&mut self, cx: &mut Context<Self>) {
        if self.current_view_mode(cx) == ViewMode::Grid {
            self.update_selection(cx, AppState::select_previous, Self::scroll_to_item);
        }
    }

    /// Where `key` takes the moving end of the selection while `Shift` is held.
    fn shift_target(&mut self, key: &str, cx: &gpui::App) -> Option<usize> {
        let view_mode = self.current_view_mode(cx);
        let grouped = self.is_grouped_grid(cx);
        let cols = self.active_grid_columns(grouped);
        let state = self.app_state.read(cx);
        if grouped {
            self.sync_grouped_layout(state, cols, false);
        }
        let len = state.entries.len();
        if len == 0 {
            return None;
        }
        let cursor = state.selection_cursor_index();
        let target = match (view_mode, key) {
            (_, "home") => 0,
            (_, "end") => len - 1,
            (_, "pageup" | "pagedown") => {
                let down = key == "pagedown";
                if grouped {
                    self.grouped_page_target(cursor, down, cx)?
                } else {
                    state.page_target(cursor, self.page_size(cx), down)?
                }
            }
            (ViewMode::Grid, "right") => cursor.map_or(0, |ix| (ix + 1).min(len - 1)),
            (ViewMode::Grid, "left") => cursor.map_or(len - 1, |ix| ix.saturating_sub(1)),
            (ViewMode::Grid, "down") => {
                if grouped {
                    self.grouped_layout.vertical_step(cursor, true)?
                } else {
                    let last_ix = len - 1;
                    let last_row = last_ix / cols;
                    cursor.map_or(0, |ix| {
                        if ix / cols < last_row {
                            (ix + cols).min(last_ix)
                        } else {
                            ix
                        }
                    })
                }
            }
            (ViewMode::Grid, "up") => {
                if grouped {
                    self.grouped_layout.vertical_step(cursor, false)?
                } else {
                    cursor.map_or(len - 1, |ix| if ix >= cols { ix - cols } else { ix })
                }
            }
            (_, "down") => cursor.map_or(0, |ix| (ix + 1).min(len - 1)),
            (_, "up") => cursor.map_or(len - 1, |ix| ix.saturating_sub(1)),
            _ => return None,
        };
        Some(target)
    }

    fn shift_extend_selection(&mut self, key: &str, cx: &mut Context<Self>) {
        if let Some(target) = self.shift_target(key, cx) {
            self.app_state.update(cx, |state, cx| {
                state.select_range_to(target, false);
                cx.notify();
            });
            match key {
                "home" => self.scroll_to_top(),
                "end" => self.scroll_to_bottom(),
                _ => self.scroll_to_item(target),
            }
        }
        cx.notify();
    }

    pub fn select_first(&mut self, cx: &mut Context<Self>) {
        self.update_selection(cx, AppState::select_first, |this, _| this.scroll_to_top());
    }

    pub fn select_last(&mut self, cx: &mut Context<Self>) {
        self.update_selection(cx, AppState::select_last, |this, _| this.scroll_to_bottom());
    }

    /// Entries that `pageup` and `pagedown` pass outside the grouped grid.
    fn page_size(&self, cx: &gpui::App) -> usize {
        let view_mode = self.current_view_mode(cx);
        if view_mode != ViewMode::Grid {
            return 20;
        }
        let cols = self.active_grid_columns(false);
        let row_count = self.app_state.read(cx).entries.len().div_ceil(cols);
        self.visible_row_count(view_mode, row_count) * cols
    }

    /// Where `pageup` and `pagedown` land from `cursor` in the grouped grid.
    fn grouped_page_target(
        &mut self,
        cursor: Option<usize>,
        down: bool,
        cx: &gpui::App,
    ) -> Option<usize> {
        let cols = self.active_grid_columns(true);
        let state = self.app_state.read(cx);
        self.sync_grouped_layout(state, cols, false);
        let vp_h = self.grouped_list_state.viewport_bounds().size.height / px(1.);
        let fallback_h = (self.grid_metrics.row_height / px(1.)) * 6.0;
        self.grouped_layout
            .page_step(cursor, if vp_h > 0.0 { vp_h } else { fallback_h }, down)
    }

    pub fn select_page_up(&mut self, cx: &mut Context<Self>) {
        if self.is_grouped_grid(cx) {
            let selected_ix = self.app_state.read(cx).selected_index();
            let target = self.grouped_page_target(selected_ix, false, cx);
            self.update_selection(
                cx,
                |s| {
                    let ix = target?;
                    s.select_index(ix);
                    Some(ix)
                },
                Self::scroll_to_item,
            );
            return;
        }
        let step = self.page_size(cx);
        self.update_selection(cx, |s| s.select_page_up(step), Self::scroll_to_item);
    }

    pub fn select_page_down(&mut self, cx: &mut Context<Self>) {
        if self.is_grouped_grid(cx) {
            let selected_ix = self.app_state.read(cx).selected_index();
            let target = self.grouped_page_target(selected_ix, true, cx);
            self.update_selection(
                cx,
                |s| {
                    let ix = target?;
                    s.select_index(ix);
                    Some(ix)
                },
                Self::scroll_to_item,
            );
            return;
        }
        let step = self.page_size(cx);
        self.update_selection(cx, |s| s.select_page_down(step), Self::scroll_to_item);
    }

    pub fn open_selected(&mut self, cx: &mut Context<Self>) {
        let entry_opt = self.app_state.read(cx).selected_entry().cloned();
        if let Some(entry) = entry_opt {
            self.open_entry(entry, cx);
        }
        cx.notify();
    }

    /// Enters a folder, opens a local file with the system's default application, or opens
    /// a remote file (streaming seekable media or caching + auto-syncing edits).
    fn open_entry(&mut self, entry: Entry, cx: &mut Context<Self>) {
        if entry.is_dir() {
            self.app_state.update(cx, |state, cx| {
                let location = state.location_of(&entry);
                state.navigate_to(location);
                cx.notify();
            });
            return;
        }
        let location = self.app_state.read(cx).location_of(&entry);
        match location {
            Location::Local(path) => {
                let (policy, has_override) = {
                    let state = self.app_state.read(cx);
                    (
                        state.executable_open_policy(),
                        state.has_local_opener_override(),
                    )
                };
                if has_override || policy == ExecutableOpenPolicy::OpenWithDefault {
                    let open = self.app_state.read(cx).local_opener();
                    if let Err(err) = open(&path) {
                        self.app_state.update(cx, |state, _cx| {
                            state.set_error(format!(
                                "Não foi possível abrir {}: {err}",
                                path.display()
                            ));
                        });
                    }
                    return;
                }
                cx.spawn(async move |this, cx| {
                    enum OpenOutcome {
                        Prompt {
                            path: PathBuf,
                            kind: ExecutableKind,
                            needs_exec_bit: bool,
                        },
                        Done(Result<(), String>),
                    }
                    let outcome = cx
                        .background_executor()
                        .spawn(async move {
                            let kind = executable_kind(&path);
                            let needs_exec_bit = path_needs_exec_bit(&path, kind);
                            if kind == ExecutableKind::None {
                                return OpenOutcome::Done(open_with_system(&path).map_err(|err| {
                                    format!("Não foi possível abrir {}: {err}", path.display())
                                }));
                            }
                            let policy = if needs_exec_bit {
                                ExecutableOpenPolicy::Ask
                            } else {
                                policy
                            };
                            match policy {
                                ExecutableOpenPolicy::Ask => OpenOutcome::Prompt {
                                    path,
                                    kind,
                                    needs_exec_bit,
                                },
                                ExecutableOpenPolicy::Run => {
                                    let res = if kind == ExecutableKind::WindowsExecutable {
                                        let wine_app = menu_applications_for(&path)
                                            .into_iter()
                                            .find(is_wine_app);
                                        if let Some(app) = wine_app {
                                            launch_application(&app, &path)
                                        } else {
                                            open_with_system(&path)
                                        }
                                    } else {
                                        launch_executable(&path, false)
                                    };
                                    OpenOutcome::Done(res.map_err(|err| {
                                        format!(
                                            "Não foi possível executar {}: {err}",
                                            path.display()
                                        )
                                    }))
                                }
                                ExecutableOpenPolicy::OpenWithDefault => unreachable!(),
                            }
                        })
                        .await;
                    let _ = this.update(cx, |this, cx| match outcome {
                        OpenOutcome::Prompt {
                            path,
                            kind,
                            needs_exec_bit,
                        } => {
                            cx.emit(ListViewEvent::OpenExecutablePrompt {
                                path,
                                kind,
                                needs_exec_bit,
                            });
                        }
                        OpenOutcome::Done(Err(msg)) => {
                            this.app_state.update(cx, |state, cx| {
                                state.set_error(msg);
                                cx.notify();
                            });
                        }
                        OpenOutcome::Done(Ok(())) => {}
                    });
                })
                .detach();
            }
            remote @ Location::Remote { .. } => {
                self.app_state.update(cx, |state, cx| {
                    crate::actions::open_remote_file(state, remote);
                    cx.notify();
                });
            }
        }
    }

    pub fn go_up(&mut self, cx: &mut Context<Self>) {
        self.app_state.update(cx, |state, cx| {
            state.go_up();
            cx.notify();
        });
        cx.notify();
    }

    fn on_sort_column_click(&mut self, column: SortColumn, cx: &mut Context<Self>) {
        self.app_state.update(cx, |state, cx| {
            state.toggle_sort(column);
            cx.notify();
        });
        cx.notify();
    }

    fn on_toggle_hidden_click(&mut self, cx: &mut Context<Self>) {
        self.app_state.update(cx, |state, cx| {
            state.toggle_hidden();
            cx.notify();
        });
        cx.notify();
    }

    fn handle_ctrl_scroll(&mut self, event: &ScrollWheelEvent, cx: &mut Context<Self>) {
        let steps = match event.delta {
            ScrollDelta::Lines(delta) => {
                self.ctrl_scroll_accum_y = 0.0;
                if delta.y > 0.0 {
                    1
                } else if delta.y < 0.0 {
                    -1
                } else {
                    0
                }
            }
            ScrollDelta::Pixels(delta) => {
                let dy = delta.y / px(1.);
                if dy == 0.0 {
                    0
                } else {
                    if (dy > 0.0 && self.ctrl_scroll_accum_y < 0.0)
                        || (dy < 0.0 && self.ctrl_scroll_accum_y > 0.0)
                    {
                        self.ctrl_scroll_accum_y = 0.0;
                    }
                    self.ctrl_scroll_accum_y += dy;
                    let steps =
                        (self.ctrl_scroll_accum_y / CTRL_SCROLL_THRESHOLD_PX).trunc() as i32;
                    if steps != 0 {
                        self.ctrl_scroll_accum_y -= steps as f32 * CTRL_SCROLL_THRESHOLD_PX;
                    }
                    steps
                }
            }
        };
        if steps != 0 {
            self.step_icon_size(steps, cx);
        }
    }

    fn step_icon_size(&mut self, steps: i32, cx: &mut Context<Self>) {
        let changed = self.app_state.update(cx, |state, cx| {
            let changed = match state.view_mode {
                ViewMode::Grid => {
                    let cur = state.settings.grid_icon_size as i32;
                    let next = (cur + steps.saturating_mul(GRID_ICON_SIZE_STEP as i32))
                        .clamp(MIN_GRID_ICON_SIZE as i32, MAX_GRID_ICON_SIZE as i32)
                        as u32;
                    if next != state.settings.grid_icon_size {
                        let _ = state.update_settings(|s| {
                            s.grid_icon_size = next;
                            Ok(())
                        });
                        true
                    } else {
                        false
                    }
                }
                ViewMode::Details | ViewMode::CompactList => {
                    let cur = state.settings.list_icon_size as i32;
                    let next = (cur + steps.saturating_mul(LIST_ICON_SIZE_STEP as i32))
                        .clamp(MIN_LIST_ICON_SIZE as i32, MAX_LIST_ICON_SIZE as i32)
                        as u32;
                    if next != state.settings.list_icon_size {
                        let _ = state.update_settings(|s| {
                            s.list_icon_size = next;
                            Ok(())
                        });
                        true
                    } else {
                        false
                    }
                }
            };
            if changed {
                cx.notify();
            }
            changed
        });
        if changed {
            cx.notify();
        }
    }
}

const CTRL_SCROLL_THRESHOLD_PX: f32 = 20.0;

const SIZE_COLUMN: Pixels = px(72.);
const DATE_COLUMN: Pixels = px(128.);
/// Fills the gap beside the rows, so it takes no click from them.
const SCROLLBAR_WIDTH: Pixels = size::ROW_INSET;
/// Where a row's content starts inside the row: past its focus ring and its padding. The column
/// header adds it too, so its titles sit over their columns.
pub(crate) const ROW_CONTENT_INSET: Pixels = px(9.);

pub const COMPACT_ROW_HEIGHT: Pixels = px(22.);
pub const GRID_TILE_WIDTH: Pixels = px(104.);
pub const GRID_TILE_HEIGHT: Pixels = px(96.);
pub const GRID_ICON_SIZE: Pixels = px(DEFAULT_GRID_ICON_SIZE as f32);
pub const GRID_PAD_X: Pixels = space::S12;
pub const GRID_GAP: Pixels = space::S8;
pub const GRID_ROW_HEIGHT: Pixels = px(104.);
pub const GROUP_HEADER_FIRST_HEIGHT: Pixels = px(28.);
pub const GROUP_HEADER_HEIGHT: Pixels = px(36.);
const DEFAULT_GRID_COLUMNS: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq)]
struct GridMetrics {
    icon_size: Pixels,
    tile_width: Pixels,
    tile_height: Pixels,
    row_height: Pixels,
    label_max_width: Pixels,
}

impl GridMetrics {
    fn for_icon_px(icon_px: u32) -> Self {
        let icon_px = icon_px.clamp(MIN_GRID_ICON_SIZE, MAX_GRID_ICON_SIZE) as f32;
        let tile_width = px(icon_px + 64.);
        let tile_height = px(icon_px + 56.);
        Self {
            icon_size: px(icon_px),
            tile_width,
            tile_height,
            row_height: tile_height + GRID_GAP,
            // 8 px horizontal padding + 2 px border + 2 px subpixel safety margin.
            label_max_width: (tile_width - px(12.)).max(px(40.)),
        }
    }
}

fn thumbnail_bucket_px(icon_px: u32) -> u32 {
    if icon_px <= 48 {
        48
    } else if icon_px <= 96 {
        96
    } else {
        128
    }
}

fn folder_preview_bucket_px(icon_px: u32) -> (u32, u32) {
    if icon_px <= 48 {
        (96, 64)
    } else if icon_px <= 96 {
        (152, 100)
    } else {
        (184, 124)
    }
}

fn rgba_bytes([r, g, b, a]: [u8; 4]) -> Hsla {
    Rgba {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a: a as f32 / 255.0,
    }
    .into()
}

fn with_alpha_hsla(color: impl Into<Hsla>, alpha: f32) -> Hsla {
    let mut c: Hsla = color.into();
    c.a = alpha.clamp(0.0, 1.0);
    c
}

fn is_special_folder_icon(glyph: IconName) -> bool {
    matches!(
        glyph,
        IconName::FolderDesktop
            | IconName::FolderDocuments
            | IconName::FolderDownloads
            | IconName::FolderHome
            | IconName::FolderMusic
            | IconName::FolderNetwork
            | IconName::FolderPictures
            | IconName::FolderProjects
            | IconName::FolderPublic
            | IconName::FolderVideos
    )
}

fn folder_item_count_label(summary: Option<&FolderPreviewSummary>) -> Option<SharedString> {
    let summary = summary?;
    Some(if summary.total_items == 0 {
        if summary.truncated {
            SharedString::from("Sem itens visíveis")
        } else {
            SharedString::from("Pasta vazia")
        }
    } else if summary.truncated {
        SharedString::from(format!("{}+ itens", summary.total_items))
    } else if summary.total_items == 1 {
        SharedString::from("1 item")
    } else {
        SharedString::from(format!("{} itens", summary.total_items))
    })
}

fn mini_item_badge_label(item: &FolderPreviewItem) -> String {
    if item.is_dir {
        return "DIR".to_string();
    }
    if let Some(ext) = item.ext.as_deref() {
        let trimmed = ext.trim();
        if !trimmed.is_empty() {
            return trimmed
                .chars()
                .take(3)
                .collect::<String>()
                .to_ascii_uppercase();
        }
    }
    match item.kind {
        FolderPreviewItemKind::Image => "IMG",
        FolderPreviewItemKind::Pdf => "PDF",
        FolderPreviewItemKind::Document => "DOC",
        FolderPreviewItemKind::Note => "TXT",
        FolderPreviewItemKind::Spreadsheet => "XLS",
        FolderPreviewItemKind::Presentation => "PPT",
        FolderPreviewItemKind::Archive => "ZIP",
        FolderPreviewItemKind::Executable => "EXE",
        FolderPreviewItemKind::Code => "DEV",
        FolderPreviewItemKind::Config => "CFG",
        FolderPreviewItemKind::Audio => "AUD",
        FolderPreviewItemKind::Video => "VID",
        FolderPreviewItemKind::Subfolder => "DIR",
        FolderPreviewItemKind::Other => "ARQ",
    }
    .to_string()
}

fn mini_item_accent(kind: FolderPreviewItemKind, palette: &FolderPreviewPalette) -> Hsla {
    rgba_bytes(match kind {
        FolderPreviewItemKind::Image => palette.image_accent,
        FolderPreviewItemKind::Pdf => palette.pdf_badge,
        FolderPreviewItemKind::Document => palette.doc_accent,
        FolderPreviewItemKind::Note => palette.note_header,
        FolderPreviewItemKind::Spreadsheet => palette.spreadsheet_accent,
        FolderPreviewItemKind::Presentation => palette.presentation_accent,
        FolderPreviewItemKind::Archive => palette.archive_accent,
        FolderPreviewItemKind::Executable => palette.app_tile_border,
        FolderPreviewItemKind::Code => palette.code_accent,
        FolderPreviewItemKind::Config => palette.config_accent,
        FolderPreviewItemKind::Audio | FolderPreviewItemKind::Video => palette.media_accent,
        FolderPreviewItemKind::Subfolder => palette.folder_tab,
        FolderPreviewItemKind::Other => palette.ink_muted,
    })
}

fn mini_item_fill(kind: FolderPreviewItemKind, palette: &FolderPreviewPalette) -> Hsla {
    rgba_bytes(match kind {
        FolderPreviewItemKind::Note => palette.note_fill,
        FolderPreviewItemKind::Archive => palette.kraft_fill,
        FolderPreviewItemKind::Subfolder => palette.folder_fill,
        FolderPreviewItemKind::Executable => palette.app_tile_fill,
        _ => palette.paper_fill,
    })
}

struct FolderCardColors {
    back_fill: Hsla,
    tab_fill: Hsla,
    back_border: Hsla,
    pocket_fill: Hsla,
    pocket_highlight: Hsla,
    pocket_border: Hsla,
    pill_bg: Hsla,
    pill_fg: Hsla,
}

fn folder_card_colors(theme: &Theme, select_t: f32, is_selected: bool) -> FolderCardColors {
    let accent: Hsla = theme.accent.into();
    let (back_fill, tab_fill, back_border, base_pocket, pocket_highlight, pocket_border) =
        if theme.is_dark() {
            let back = color_lerp(theme.surface_raised, accent, 0.20);
            let tab = color_lerp(theme.surface_raised, accent, 0.30);
            let border = color_lerp(theme.border, accent, 0.26);
            let pocket = with_alpha_hsla(theme.surface_raised, 0.80);
            let highlight = with_alpha_hsla(theme.on_accent, 0.14);
            let p_border = color_lerp(theme.border, accent, 0.20);
            (back, tab, border, pocket, highlight, p_border)
        } else {
            let back = color_lerp(theme.surface_raised, accent, 0.16);
            let tab = color_lerp(theme.surface_raised, accent, 0.28);
            let border = color_lerp(theme.border, accent, 0.28);
            let pocket = with_alpha_hsla(theme.surface, 0.82);
            let highlight = with_alpha_hsla(gpui::white(), 0.60);
            let p_border = color_lerp(theme.border, accent, 0.22);
            (back, tab, border, pocket, highlight, p_border)
        };
    let selected_pocket = with_alpha_hsla(theme.selection, 0.90);
    let pocket_fill = color_lerp(base_pocket, selected_pocket, select_t);
    let (pill_bg, pill_fg) = if is_selected {
        (with_alpha_hsla(theme.text, 0.10), theme.text.into())
    } else {
        (with_alpha_hsla(accent, 0.16), accent)
    };
    FolderCardColors {
        back_fill,
        tab_fill,
        back_border,
        pocket_fill,
        pocket_highlight,
        pocket_border,
        pill_bg,
        pill_fg,
    }
}

fn render_neat_folder_row(
    summary: &FolderPreviewSummary,
    item_images: Option<&HashMap<PathBuf, Arc<RenderImage>>>,
    card_w: f32,
    max_h: f32,
    palette: &FolderPreviewPalette,
) -> gpui::AnyElement {
    let max_cards = if card_w < 116.0 {
        3
    } else if card_w < 152.0 {
        4
    } else {
        5
    };
    let visible = &summary.items[..summary.items.len().min(max_cards)];
    let avail_w = (card_w - 10.0).max(40.0);
    let gap = if card_w < 116.0 { 3.0 } else { 4.0 };
    let mini_w = ((avail_w - gap * (max_cards.saturating_sub(1) as f32)) / max_cards as f32)
        .clamp(20.0, 34.0);
    let mini_h = (mini_w * 1.24).min(max_h).max(24.0);
    let edge = rgba_bytes(palette.paper_edge);
    let ink = rgba_bytes(palette.ink);

    div()
        .flex()
        .flex_row()
        .items_end()
        .justify_center()
        .gap(px(gap))
        .children(visible.iter().map(|item| {
            let thumb = item_images
                .and_then(|images| images.get(&item.path))
                .cloned();
            match (item.kind, thumb) {
                (FolderPreviewItemKind::Image, Some(thumb)) => div()
                    .w(px(mini_w))
                    .h(px(mini_h))
                    .flex_none()
                    .overflow_hidden()
                    .rounded(px(3.))
                    .bg(rgba_bytes(palette.paper_fill))
                    .border_1()
                    .border_color(edge)
                    .p(px(1.5))
                    .child(
                        div()
                            .size_full()
                            .overflow_hidden()
                            .rounded(px(1.5))
                            .child(img(thumb).size_full().object_fit(ObjectFit::Cover)),
                    ),
                (FolderPreviewItemKind::Pdf, Some(thumb)) => div()
                    .relative()
                    .w(px(mini_w))
                    .h(px(mini_h))
                    .flex_none()
                    .overflow_hidden()
                    .rounded(px(3.))
                    .bg(rgba_bytes(palette.paper_fill))
                    .border_1()
                    .border_color(edge)
                    .child(img(thumb).size_full().object_fit(ObjectFit::Cover))
                    .child(
                        div()
                            .absolute()
                            .bottom(px(1.))
                            .right(px(1.))
                            .px(px(2.))
                            .rounded(px(1.5))
                            .bg(rgba_bytes(palette.pdf_badge))
                            .text_size(px(6.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(gpui::white())
                            .child("PDF"),
                    ),
                (FolderPreviewItemKind::Executable, Some(thumb)) => div()
                    .w(px(mini_w))
                    .h(px(mini_h))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .overflow_hidden()
                    .rounded(px(4.))
                    .bg(rgba_bytes(palette.app_tile_fill))
                    .border_1()
                    .border_color(rgba_bytes(palette.app_tile_border))
                    .p(px(2.))
                    .child(img(thumb).size_full().object_fit(ObjectFit::Contain)),
                _ => {
                    let accent = mini_item_accent(item.kind, palette);
                    let fill = mini_item_fill(item.kind, palette);
                    let badge = mini_item_badge_label(item);
                    div()
                        .w(px(mini_w))
                        .h(px(mini_h))
                        .flex_none()
                        .flex()
                        .flex_col()
                        .overflow_hidden()
                        .rounded(px(3.))
                        .bg(fill)
                        .border_1()
                        .border_color(edge)
                        .child(div().w_full().h(px(3.)).flex_none().bg(accent))
                        .child(
                            div()
                                .flex_1()
                                .w_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(9.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(ink)
                                .child(badge),
                        )
                }
            }
        }))
        .into_any_element()
}

fn render_empty_folder_card(width: f32, height: f32, theme: &Theme) -> gpui::AnyElement {
    let stroke_color = with_alpha_hsla(theme.border_strong, 0.55);
    let fill_color = with_alpha_hsla(theme.surface, if theme.is_dark() { 0.14 } else { 0.35 });
    div()
        .w(px(width))
        .h(px(height))
        .relative()
        .rounded(px(4.))
        .bg(fill_color)
        .child(
            canvas(
                move |_, _, _| {},
                move |bounds: Bounds<Pixels>, _, window: &mut Window, _| {
                    let x0 = bounds.left() + px(0.5);
                    let y0 = bounds.top() + px(0.5);
                    let x1 = bounds.right() - px(0.5);
                    let y1 = bounds.bottom() - px(0.5);
                    let dash = px(4.);
                    let step = px(7.);
                    let mut path = PathBuilder::stroke(px(1.));
                    let mut x = x0;
                    while x < x1 {
                        let end = (x + dash).min(x1);
                        path.move_to(point(x, y0));
                        path.line_to(point(end, y0));
                        path.move_to(point(x, y1));
                        path.line_to(point(end, y1));
                        x += step;
                    }
                    let mut y = y0;
                    while y < y1 {
                        let end = (y + dash).min(y1);
                        path.move_to(point(x0, y));
                        path.line_to(point(x0, end));
                        path.move_to(point(x1, y));
                        path.line_to(point(x1, end));
                        y += step;
                    }
                    if let Ok(built) = path.build() {
                        window.paint_path(built, stroke_color);
                    }
                },
            )
            .size_full(),
        )
        .into_any_element()
}

fn build_folder_preview_data(
    job: &FolderPreviewJob,
    width_px: u32,
    height_px: u32,
) -> Option<FolderPreviewData> {
    let Location::Local(path) = &job.key.location else {
        return None;
    };
    let summary = inspect_folder_preview(path, job.key.show_hidden).ok()?;
    if summary.total_items == 0 {
        return Some(FolderPreviewData {
            summary,
            pile_image: None,
            item_images: HashMap::new(),
        });
    }
    let thumb_px = (width_px.min(height_px) * 2 / 3).clamp(24, 96);
    let item_thumbs = load_folder_preview_thumbnails(&summary, thumb_px);
    let palette = if job.key.is_dark {
        FolderPreviewPalette::dark()
    } else {
        FolderPreviewPalette::light()
    };
    let dir_key = path.to_string_lossy();
    let rgba = render_folder_pile_preview(
        &dir_key,
        &summary,
        width_px,
        height_px,
        palette,
        &item_thumbs,
    );
    let item_images = item_thumbs
        .into_iter()
        .map(|(item_path, img)| (item_path, render_image_from_rgba(img)))
        .collect();
    Some(FolderPreviewData {
        summary,
        pile_image: Some(render_image_from_rgba(rgba)),
        item_images,
    })
}

/// Splits `name` into at most two lines that each fit inside `max_width` at `font_size`,
/// truncating the second line with an ellipsis (`…`) when the full name does not fit.
pub fn fit_two_line_label(
    name: &str,
    max_width: Pixels,
    font: Font,
    font_size: Pixels,
    window: &Window,
) -> (String, Option<String>) {
    let clean: std::borrow::Cow<'_, str> = if name.contains(['\r', '\n']) {
        std::borrow::Cow::Owned(name.replace(['\r', '\n'], " "))
    } else {
        std::borrow::Cow::Borrowed(name)
    };
    if clean.is_empty() {
        return (String::new(), None);
    }

    let safe_width = (max_width - px(1.)).max(px(0.));
    let mut wrapper = window.text_system().line_wrapper(font, font_size);
    let Some(boundary) = wrapper
        .wrap_line(&[LineFragment::text(&clean)], safe_width)
        .next()
    else {
        return (clean.into_owned(), None);
    };

    let split_ix = readable_split(&clean, boundary.ix, |rest| {
        truncate_line_with_wrapper(&mut wrapper, rest, safe_width) == rest
    });
    if split_ix == 0 || split_ix >= clean.len() {
        return (
            truncate_line_with_wrapper(&mut wrapper, &clean, safe_width),
            None,
        );
    }

    let line1 = clean[..split_ix].trim_end();
    let rest = clean[split_ix..].trim_start();
    if line1.is_empty() {
        return if rest.is_empty() {
            (String::new(), None)
        } else {
            (
                truncate_line_with_wrapper(&mut wrapper, rest, safe_width),
                None,
            )
        };
    }
    if rest.is_empty() {
        return (line1.to_string(), None);
    }
    if wrapper
        .wrap_line(&[LineFragment::text(rest)], safe_width)
        .next()
        .is_none()
    {
        return (line1.to_string(), Some(rest.to_string()));
    }
    (
        line1.to_string(),
        Some(truncate_line_with_wrapper(&mut wrapper, rest, safe_width)),
    )
}

fn truncate_line_with_wrapper(wrapper: &mut LineWrapper, text: &str, max_width: Pixels) -> String {
    let mut runs = Vec::new();
    // Returns `text` whole when it is wider than `max_width` by less than 1 px, which is the margin
    // that `fit_two_line_label` leaves.
    wrapper
        .truncate_line(
            SharedString::from(text.to_owned()),
            max_width,
            "…",
            &mut runs,
        )
        .to_string()
}

/// Moves `split_ix`, where the line wrapper cuts `text`, back to where no closing mark starts the
/// second line: the wrapper cuts before any character that is not part of a word. That is the
/// nearest space or opening bracket, or else the character before the marks. Neither may cut off
/// the end of a second line that `fits` as the wrapper cut it.
fn readable_split(text: &str, split_ix: usize, mut fits: impl FnMut(&str) -> bool) -> usize {
    let is_closing = |c| ")]}!?;’”»…、。，．）］｝」』】》〉！？：；".contains::<char>(c);
    let is_opening = |c| "([{‘“«（［｛「『【《〈".contains::<char>(c);
    if !text[split_ix..].trim_start().starts_with(is_closing) {
        return split_ix;
    }
    let mut between_words = None;
    let mut before_marks = None;
    let mut characters = text[..split_ix].grapheme_indices(true).rev().peekable();
    while let Some((ix, character)) = characters.next() {
        let Some(&(_, previous)) = characters.peek() else {
            break;
        };
        if character.starts_with(is_closing)
            || character.starts_with(char::is_whitespace)
            || previous.starts_with(is_opening)
        {
            continue;
        }
        if character.starts_with(is_opening) || previous.starts_with(char::is_whitespace) {
            between_words = Some(ix).filter(|ix| !text[..*ix].trim().is_empty());
            break;
        }
        before_marks.get_or_insert(ix);
    }
    let mut fits_from = |ix: &usize| fits(text[*ix..].trim_start());
    between_words
        .filter(&mut fits_from)
        .or_else(|| before_marks.filter(&mut fits_from))
        .or_else(|| Some(split_ix).filter(&mut fits_from))
        .or(before_marks)
        .or(between_words)
        .unwrap_or(split_ix)
}

/// Computes how many `104 px` tiles fit horizontally inside `width` with `12 px` outer
/// padding and `8 px` tile spacing.
pub fn grid_columns_for_width(width: Pixels) -> usize {
    grid_columns_for_width_with_tile(width, GRID_TILE_WIDTH)
}

fn grid_columns_for_width_with_tile(width: Pixels, tile_width: Pixels) -> usize {
    if width <= px(0.) {
        return DEFAULT_GRID_COLUMNS;
    }
    let usable = (width - GRID_PAD_X * 2.0).max(tile_width);
    (((usable + GRID_GAP) / (tile_width + GRID_GAP)).floor() as usize).max(1)
}

/// Reads the file (downloading a remote one to the preview cache first) and renders its picture.
fn build_thumbnail(
    job: &ThumbnailJob,
    remote: Option<(Arc<dyn Backend>, Arc<RemoteFileCache>)>,
    max_px: u32,
) -> std::io::Result<image::RgbaImage> {
    let location = &job.key.location;
    let local_path = match remote {
        Some((backend, cache)) => {
            let size = job.key.size.unwrap_or_default();
            fetch_remote_preview_copy(&*backend, location, &cache, size)?
        }
        None => location.path().to_path_buf(),
    };
    generate_thumbnail(&local_path, max_px)
}

/// Holds a scrollbar over the right edge of a list in the sheet: the thumb runs in the gutter
/// left by [`size::ROW_INSET`], so the rows keep the same inset on both sides.
pub(crate) fn sheet_scrollbar_lane() -> Div {
    div().absolute().top_0().right_0().bottom_0()
}

fn base_row_height(
    mode: ViewMode,
    density: ListDensity,
    grid_icon_px: u32,
    list_icon_px: u32,
) -> Pixels {
    match mode {
        ViewMode::Details => size::list_row(density).max(px(list_icon_px as f32 + 8.)),
        ViewMode::CompactList => COMPACT_ROW_HEIGHT.max(px(list_icon_px as f32 + 6.)),
        ViewMode::Grid => GridMetrics::for_icon_px(grid_icon_px).row_height,
    }
}

struct ItemVisuals {
    bg: Hsla,
    border_col: Hsla,
    opacity: f32,
    x_offset: f32,
    y_offset: f32,
    icon_scale: f32,
    hover_t: f32,
    select_t: f32,
    folder_open_t: f32,
    icon_motion: IconMotion,
    glyph: IconName,
    resolved_icon: ResolvedIcon,
    glyph_col: Hsla,
    text_col: Hsla,
}

/// A single entry carried inside a file-list drag operation.
#[derive(Clone, Debug)]
pub struct DraggedEntry {
    pub location: Location,
    pub is_dir: bool,
    pub name: String,
    pub icon: IconName,
}

#[derive(Debug)]
struct DragEntriesPayload {
    items: Vec<DraggedEntry>,
    locations: Arc<HashSet<Location>>,
    common_parent: Option<Location>,
    dir_locations: HashSet<Location>,
}

impl DragEntriesPayload {
    fn from_items(items: Vec<DraggedEntry>) -> Self {
        let locations = Arc::new(items.iter().map(|i| i.location.clone()).collect());
        let common_parent = items.first().and_then(|first| {
            let parent = first.location.parent()?;
            items
                .iter()
                .all(|i| i.location.parent().as_ref() == Some(&parent))
                .then_some(parent)
        });
        let dir_locations = items
            .iter()
            .filter(|i| i.is_dir)
            .map(|i| i.location.clone())
            .collect();
        Self {
            items,
            locations,
            common_parent,
            dir_locations,
        }
    }
}

/// Drag payload produced when dragging one or more entries from [`ListView`].
///
/// Pre-drag row rendering attaches lightweight lazy handles without cloning all selected items;
/// the full payload and O(1) lookup indices are resolved once in `.on_drag`.
#[derive(Clone, Debug)]
pub struct DragEntries {
    payload: Arc<OnceLock<DragEntriesPayload>>,
    pending_single: Option<DraggedEntry>,
}

impl DragEntries {
    /// Creates a resolved drag payload from an explicit list of entries.
    pub fn from_items(items: Vec<DraggedEntry>) -> Self {
        let lock = OnceLock::new();
        let _ = lock.set(DragEntriesPayload::from_items(items));
        Self {
            payload: Arc::new(lock),
            pending_single: None,
        }
    }

    pub(crate) fn pending_single(item: DraggedEntry) -> Self {
        Self {
            payload: Arc::new(OnceLock::new()),
            pending_single: Some(item),
        }
    }

    pub(crate) fn pending_selection() -> Self {
        Self {
            payload: Arc::new(OnceLock::new()),
            pending_single: None,
        }
    }

    fn resolve_on_drag_start(
        &self,
        state: &AppState,
        row_cache: &RowCache,
        special_folders: &SpecialFolders,
    ) {
        let is_remote = matches!(state.current_location, Location::Remote { .. });
        self.payload.get_or_init(|| {
            if let Some(single) = &self.pending_single {
                DragEntriesPayload::from_items(vec![single.clone()])
            } else {
                let items = state
                    .selected_entries()
                    .into_iter()
                    .map(|e| {
                        let location = state.location_of(e);
                        let is_dir = e.is_dir();
                        let icon = row_cache
                            .rows
                            .get(&location)
                            .and_then(|row| row.icon)
                            .unwrap_or_else(|| {
                                fast_icon_for_entry(&e.path, is_dir, is_remote, special_folders).0
                            });
                        DraggedEntry {
                            location,
                            is_dir,
                            name: e.display_name().to_string(),
                            icon,
                        }
                    })
                    .collect();
                DragEntriesPayload::from_items(items)
            }
        });
    }

    /// Returns all carried entries (or the single pending entry prior to drag start).
    pub fn items(&self) -> &[DraggedEntry] {
        if let Some(payload) = self.payload.get() {
            &payload.items
        } else {
            self.pending_single.as_slice()
        }
    }

    pub fn is_empty(&self) -> bool {
        self.items().is_empty()
    }

    pub fn len(&self) -> usize {
        self.items().len()
    }

    /// Returns the path and name if this drag carries a single local directory.
    pub fn single_local_folder(&self) -> Option<(&Path, &str)> {
        let [item] = self.items() else {
            return None;
        };
        if !item.is_dir {
            return None;
        }
        match &item.location {
            Location::Local(path) => Some((path.as_path(), item.name.as_str())),
            Location::Remote { .. } => None,
        }
    }

    pub fn locations(&self) -> Vec<Location> {
        self.items().iter().map(|i| i.location.clone()).collect()
    }

    pub(crate) fn locations_set(&self) -> Option<Arc<HashSet<Location>>> {
        self.payload.get().map(|p| Arc::clone(&p.locations))
    }

    pub(crate) fn is_payload_resolved(&self) -> bool {
        self.payload.get().is_some()
    }

    pub(crate) fn common_parent(&self) -> Option<&Location> {
        self.payload.get().and_then(|p| p.common_parent.as_ref())
    }

    pub(crate) fn dir_locations(&self) -> Option<&HashSet<Location>> {
        self.payload.get().map(|p| &p.dir_locations)
    }

    pub(crate) fn contains_location(&self, loc: &Location) -> bool {
        if let Some(payload) = self.payload.get() {
            payload.locations.contains(loc)
        } else {
            self.items().iter().any(|i| &i.location == loc)
        }
    }
}

fn rgba_u8(c: impl Into<Rgba>) -> [u8; 4] {
    let c: Rgba = c.into();
    [
        (c.r.clamp(0.0, 1.0) * 255.0).round() as u8,
        (c.g.clamp(0.0, 1.0) * 255.0).round() as u8,
        (c.b.clamp(0.0, 1.0) * 255.0).round() as u8,
        (c.a.clamp(0.0, 1.0) * 255.0).round() as u8,
    ]
}

fn rasterize_line_alpha(
    window: &Window,
    text: &str,
    font: Font,
    font_size: Pixels,
    max_width: Option<Pixels>,
    scale: f32,
) -> Option<TextBitmap> {
    if text.is_empty() {
        return None;
    }
    let ts = window.text_system();
    let (display, mut runs) = if let Some(max_w) = max_width {
        let mut wrapper = ts.line_wrapper(font.clone(), font_size);
        let mut runs = vec![TextRun {
            len: text.len(),
            font,
            color: Rgba::default().into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        }];
        let truncated =
            wrapper.truncate_line(SharedString::from(text.to_string()), max_w, "…", &mut runs);
        (truncated, runs)
    } else {
        (
            SharedString::from(text.to_string()),
            vec![TextRun {
                len: text.len(),
                font,
                color: Rgba::default().into(),
                background_color: None,
                underline: None,
                strikethrough: None,
            }],
        )
    };
    if display.is_empty() {
        return None;
    }
    if runs.is_empty() {
        return None;
    }
    let line = ts.shape_line(display, font_size, &runs, None);
    let _ = &mut runs;
    let line_h = (line.ascent + line.descent).max(font_size);
    let width = ((line.width * scale) / px(1.)).ceil().max(1.0) as usize;
    let height = ((line_h * scale) / px(1.)).ceil().max(1.0) as usize;
    let mut alpha = vec![0u8; width * height];
    let baseline_y = (line.ascent * scale) / px(1.);

    for shaped_run in &line.runs {
        for glyph in &shaped_run.glyphs {
            if glyph.is_emoji {
                continue;
            }
            let gx = (glyph.position.x * scale) / px(1.);
            let gy = baseline_y + (glyph.position.y * scale) / px(1.);
            let params = RenderGlyphParams {
                font_id: shaped_run.font_id,
                glyph_id: glyph.id,
                font_size,
                subpixel_variant: point(0, 0),
                scale_factor: scale,
                is_emoji: false,
            };
            let Ok(bounds) = ts.raster_bounds(&params) else {
                continue;
            };
            if bounds.size.width.0 == 0 || bounds.size.height.0 == 0 {
                continue;
            }
            let Ok((size, bytes)) = ts.rasterize_glyph(&params) else {
                continue;
            };
            let gw = size.width.0.max(0) as usize;
            let gh = size.height.0.max(0) as usize;
            if gw == 0 || gh == 0 || bytes.len() < gw * gh {
                continue;
            }
            let ox = gx.floor() as i32 + bounds.origin.x.0;
            let oy = gy.floor() as i32 + bounds.origin.y.0;
            for sy in 0..gh {
                let dy = oy + sy as i32;
                if dy < 0 || dy >= height as i32 {
                    continue;
                }
                for sx in 0..gw {
                    let dx = ox + sx as i32;
                    if dx < 0 || dx >= width as i32 {
                        continue;
                    }
                    let src_a = bytes[sy * gw + sx];
                    let dst = &mut alpha[dy as usize * width + dx as usize];
                    if src_a > *dst {
                        *dst = src_a;
                    }
                }
            }
        }
    }

    Some(TextBitmap {
        width: width as u32,
        height: height as u32,
        alpha,
    })
}

fn image_slice_of(image: &RenderImage) -> Option<ImageSlice<'_>> {
    let bytes = image.as_bytes(0)?;
    let size = image.size(0);
    let width = u32::try_from(size.width.0).ok()?;
    let height = u32::try_from(size.height.0).ok()?;
    Some(ImageSlice {
        width,
        height,
        bgra: bytes,
    })
}

#[allow(clippy::too_many_arguments)]
fn build_wayland_drag_icon(
    window: &Window,
    cx: &gpui::App,
    view_mode: ViewMode,
    grid_metrics: GridMetrics,
    list_icon_size: Pixels,
    row_height: Pixels,
    is_dir: bool,
    icon: IconName,
    icon_color: Hsla,
    name: &str,
    label: &str,
    line1: &str,
    line2: Option<&str>,
    extra_count: usize,
    thumbnail: Option<&RenderImage>,
    folder_preview: Option<&FolderPreviewData>,
    theme: &Theme,
) -> Option<DragIconBuffer> {
    let scale_f = window.scale_factor().clamp(1.0, 3.0);
    let scale_u32 = scale_f.round().clamp(1.0, 3.0) as u32;
    let scale = scale_u32 as f32;
    let fonts = Fonts::get(cx);
    let body_font = font(fonts.sans.clone());
    let mut medium_font = font(fonts.sans.clone());
    medium_font.weight = FontWeight::MEDIUM;
    let copy_mode = is_copy_modifier(window.modifiers());

    let folder_colors = folder_card_colors(theme, 1.0, true);
    let dp_theme = DragPreviewTheme {
        surface_raised: rgba_u8(theme.surface_raised),
        accent: rgba_u8(theme.accent),
        on_accent: rgba_u8(theme.on_accent),
        text: rgba_u8(theme.text),
        text_muted: rgba_u8(theme.text_muted),
        shadow: rgba_u8(
            theme
                .floating_shadow()
                .first()
                .map(|s| s.color)
                .unwrap_or_default(),
        ),
        tab_fill: rgba_u8(folder_colors.tab_fill),
        back_fill: rgba_u8(folder_colors.back_fill),
        back_border: rgba_u8(folder_colors.back_border),
        pocket_fill: rgba_u8(folder_colors.pocket_fill),
        pocket_border: rgba_u8(folder_colors.pocket_border),
        pocket_highlight: rgba_u8(folder_colors.pocket_highlight),
        pill_bg: rgba_u8(folder_colors.pill_bg),
        pill_fg: rgba_u8(folder_colors.pill_fg),
    };

    let copy_badge = copy_mode
        .then(|| rasterize_line_alpha(window, "Copiar", body_font.clone(), px(11.), None, scale))
        .flatten();
    let extra_badge = (extra_count > 0)
        .then(|| {
            rasterize_line_alpha(
                window,
                &format!("+{extra_count}"),
                body_font.clone(),
                px(11.),
                None,
                scale,
            )
        })
        .flatten();

    let bmp = if view_mode == ViewMode::Grid && is_dir {
        let tile_w = grid_metrics.tile_width / px(1.);
        let tile_h = grid_metrics.tile_height / px(1.);
        let card_w = (tile_w - 10.0).max(60.0);
        let has_special = is_special_folder_icon(icon);
        let name_max = px((card_w - 12.0 - if has_special { 20.0 } else { 0.0 }).max(12.0));
        let summary = folder_preview.map(|d| &d.summary);
        let is_empty = summary.is_some_and(|s| s.total_items == 0 && !s.truncated);
        let count_str = folder_item_count_label(summary);
        let name_bmp =
            rasterize_line_alpha(window, name, medium_font, px(12.), Some(name_max), scale);
        let count_bmp = count_str.as_deref().and_then(|c| {
            rasterize_line_alpha(
                window,
                c,
                body_font.clone(),
                px(11.),
                Some(px((card_w - 12.0).max(12.0))),
                scale,
            )
        });
        let pile_image = folder_preview
            .and_then(|d| d.pile_image.as_deref())
            .and_then(image_slice_of);
        render_drag_preview(
            DragPreviewLayout::GridFolder {
                tile_w,
                tile_h,
                pile_image,
                is_empty,
                name: name_bmp,
                count: count_bmp,
                special_svg: has_special.then(|| icon.svg_bytes()),
                extra_badge,
                copy_badge,
            },
            &dp_theme,
            scale_u32,
        )?
    } else if view_mode == ViewMode::Grid {
        let tile_w = grid_metrics.tile_width / px(1.);
        let tile_h = grid_metrics.tile_height / px(1.);
        let max_text = px((tile_w - 12.0).max(20.0));
        let l1 = rasterize_line_alpha(
            window,
            line1,
            body_font.clone(),
            BODY_SIZE,
            Some(max_text),
            scale,
        );
        let l2 = line2.and_then(|s| {
            rasterize_line_alpha(
                window,
                s,
                body_font.clone(),
                BODY_SIZE,
                Some(max_text),
                scale,
            )
        });
        render_drag_preview(
            DragPreviewLayout::GridFile {
                tile_w,
                tile_h,
                icon_size: grid_metrics.icon_size / px(1.),
                thumbnail: thumbnail.and_then(image_slice_of),
                svg: Some(icon.svg_bytes()),
                icon_color: rgba_u8(icon_color),
                line1: l1,
                line2: l2,
                extra_badge,
                copy_badge,
            },
            &dp_theme,
            scale_u32,
        )?
    } else {
        let icon_px = list_icon_size.max(size::ICON) / px(1.);
        let row_px = row_height / px(1.);
        let label_bmp =
            rasterize_line_alpha(window, label, body_font, BODY_SIZE, Some(px(280.)), scale);
        render_drag_preview(
            DragPreviewLayout::ListRow {
                row_height: row_px,
                icon_size: icon_px,
                thumbnail: thumbnail.and_then(image_slice_of),
                svg: Some(icon.svg_bytes()),
                icon_color: rgba_u8(icon_color),
                label: label_bmp,
                copy_badge,
            },
            &dp_theme,
            scale_u32,
        )?
    };

    Some(DragIconBuffer {
        width: bmp.width,
        height: bmp.height,
        offset_x: bmp.offset_x,
        offset_y: bmp.offset_y,
        scale_factor: bmp.scale_factor,
        bgra_premul: bmp.bgra_premul,
    })
}

fn entry_element_id(loc: &Location) -> (&'static str, u64) {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    loc.hash(&mut hasher);
    ("dir-entry", hasher.finish())
}

#[allow(clippy::too_many_arguments)]
fn build_folder_card(
    name: SharedString,
    glyph: IconName,
    is_selected: bool,
    select_t: f32,
    hover_t: f32,
    folder_open_t: f32,
    text_col: Hsla,
    folder_preview: Option<&FolderPreviewData>,
    grid_metrics: GridMetrics,
    theme: &Theme,
    rename_input: Option<gpui::AnyElement>,
) -> gpui::Div {
    let colors = folder_card_colors(theme, select_t, is_selected);
    let palette = if theme.is_dark() {
        FolderPreviewPalette::dark()
    } else {
        FolderPreviewPalette::light()
    };

    let card_w = ((grid_metrics.tile_width - px(10.)) / px(1.)).max(60.0);
    let card_h = ((grid_metrics.tile_height - px(10.)) / px(1.)).max(56.0);
    let tab_h = (card_h * 0.11).clamp(8.0, 14.0);
    let tab_w = (card_w * 0.36).clamp(30.0, 62.0);
    let back_top = tab_h - 3.0;
    let back_h = card_h - back_top;
    let pocket_base_h = (card_h * 0.44).clamp(39.0, 64.0);
    let open_visual = folder_open_t.clamp(0.0, 1.15);
    let pocket_drop = (card_h * 0.045).clamp(3.0, 6.0) * open_visual;
    let pocket_h = (pocket_base_h - pocket_drop).max(35.0);
    let pile_h = (card_h - pocket_base_h + 14.0).clamp(44.0, card_h * 0.76);
    let has_special_pill = is_special_folder_icon(glyph);

    let summary = folder_preview.map(|d| &d.summary);
    let is_empty = summary.is_some_and(|s| s.total_items == 0 && !s.truncated);
    let has_items = summary.is_some_and(|s| !s.items.is_empty());
    let pile_image = folder_preview.and_then(|d| d.pile_image.clone());
    let item_images = folder_preview.map(|d| &d.item_images);
    let count_label = folder_item_count_label(summary);
    let count_col: Hsla = if is_selected {
        theme.text.into()
    } else {
        theme.text_muted.into()
    };

    let pile_opacity = (1.0 - hover_t).clamp(0.0, 1.0);
    let neat_opacity = hover_t.clamp(0.0, 1.0);
    let neat_bottom = pocket_base_h - 4.0 + 4.0 * open_visual;
    let neat_max_h = (card_h - pocket_base_h - 2.0).max(24.0);

    let mut card = div()
        .relative()
        .w(px(card_w))
        .h(px(card_h))
        .flex_none()
        // Top-left folder tab
        .child(
            div()
                .absolute()
                .top_0()
                .left(px(0.))
                .w(px(tab_w))
                .h(px(tab_h))
                .rounded_t(px(5.))
                .bg(colors.tab_fill)
                .border_t_1()
                .border_l_1()
                .border_r_1()
                .border_color(colors.back_border),
        )
        // Warm earthy back plate
        .child(
            div()
                .absolute()
                .top(px(back_top))
                .left_0()
                .w(px(card_w))
                .h(px(back_h))
                .rounded(radius::CONTROL)
                .bg(colors.back_fill)
                .border_1()
                .border_color(colors.back_border),
        );

    if is_empty {
        let empty_w = (card_w * 0.44).clamp(32.0, 58.0);
        let empty_h = (card_h - pocket_base_h - 4.0).clamp(24.0, 52.0);
        card = card.child(
            div()
                .absolute()
                .bottom(px(pocket_base_h - 2.0))
                .left_0()
                .w(px(card_w))
                .flex()
                .justify_center()
                .child(render_empty_folder_card(empty_w, empty_h, theme)),
        );
    } else {
        if let Some(image) = pile_image {
            if pile_opacity > 0.01 {
                card = card.child(
                    div()
                        .absolute()
                        .top_0()
                        .left(px(2.))
                        .w(px((card_w - 4.0).max(20.0)))
                        .h(px(pile_h))
                        .flex()
                        .items_center()
                        .justify_center()
                        .opacity(pile_opacity)
                        .child(img(image).size_full().object_fit(ObjectFit::Contain)),
                );
            }
        }
        if has_items && neat_opacity > 0.01 {
            if let Some(summary) = summary {
                card = card.child(
                    div()
                        .absolute()
                        .bottom(px(neat_bottom))
                        .left_0()
                        .w(px(card_w))
                        .flex()
                        .justify_center()
                        .opacity(neat_opacity)
                        .child(render_neat_folder_row(
                            summary,
                            item_images,
                            card_w,
                            neat_max_h,
                            &palette,
                        )),
                );
            }
        }
    }

    // Semi-opaque vellum front pocket
    card.child(
        div()
            .absolute()
            .bottom_0()
            .left_0()
            .w(px(card_w))
            .h(px(pocket_h))
            .rounded(radius::CONTROL)
            .bg(colors.pocket_fill)
            .border_1()
            .border_color(colors.pocket_border)
            .overflow_hidden()
            .flex()
            .flex_col()
            .justify_center()
            .px(px(6.))
            .py(px(3.))
            .gap(px(1.))
            // Crisp 1 px top highlight rim
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left(px(4.))
                    .right(px(4.))
                    .h(px(1.))
                    .bg(colors.pocket_highlight),
            )
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.))
                    .when(has_special_pill, |row| {
                        row.child(
                            div()
                                .size(px(16.))
                                .flex_none()
                                .rounded(radius::PART)
                                .bg(colors.pill_bg)
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(
                                    svg()
                                        .path(glyph.path())
                                        .size(px(11.))
                                        .text_color(colors.pill_fg),
                                ),
                        )
                    })
                    .child(match rename_input {
                        Some(input) => div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .child(input)
                            .into_any_element(),
                        None => div()
                            .flex_1()
                            .min_w_0()
                            .h(px(16.))
                            .line_height(px(16.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_size(px(12.))
                            .ellipsize()
                            .text_color(text_col)
                            .child(name)
                            .into_any_element(),
                    }),
            )
            .when_some(count_label, |col, label| {
                col.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .h(px(14.))
                        .line_height(px(14.))
                        .text_label()
                        .text_color(count_col)
                        .ellipsize()
                        .child(label),
                )
            }),
    )
}

struct DragEntriesPreview {
    name: SharedString,
    label: String,
    line1: SharedString,
    line2: Option<SharedString>,
    extra_count: usize,
    view_mode: ViewMode,
    grid_metrics: GridMetrics,
    list_icon_size: Pixels,
    row_height: Pixels,
    icon: IconName,
    is_dir: bool,
    resolved_icon: ResolvedIcon,
    icon_color: Hsla,
    thumbnail: Option<Arc<RenderImage>>,
    folder_preview: Option<FolderPreviewData>,
    cursor_offset: Point<Pixels>,
}

impl Render for DragEntriesPreview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.label.is_empty() {
            return div().into_any_element();
        }
        let theme = Theme::get(cx);
        let copy_mode = is_copy_modifier(window.modifiers());

        if self.view_mode == ViewMode::Grid {
            let gm = self.grid_metrics;
            let left = self.cursor_offset.x - gm.tile_width / 2.0;
            let top = self.cursor_offset.y - gm.tile_height / 2.0;
            let content = if self.is_dir {
                div()
                    .debug_selector(|| "drag-entries-preview".into())
                    .relative()
                    .w(gm.tile_width)
                    .h(gm.tile_height)
                    .flex()
                    .items_center()
                    .justify_center()
                    .p(space::S4)
                    .rounded(radius::CONTROL)
                    .border_1()
                    .border_color(theme.accent)
                    .shadow(theme.floating_shadow())
                    .opacity(0.92)
                    .child(
                        div()
                            .debug_selector(|| "drag-entries-preview-icon".into())
                            .flex_none()
                            .child(build_folder_card(
                                self.name.clone(),
                                self.icon,
                                true,
                                1.0,
                                0.0,
                                0.0,
                                theme.text.into(),
                                self.folder_preview.as_ref(),
                                gm,
                                &theme,
                                None,
                            )),
                    )
            } else {
                let icon_el = if let Some(image) = self.thumbnail.clone() {
                    img(image)
                        .size(gm.icon_size)
                        .object_fit(ObjectFit::Contain)
                        .into_any_element()
                } else {
                    render_resolved_icon(
                        &self.resolved_icon,
                        self.icon,
                        IconMotion::Rest,
                        gm.icon_size,
                        self.icon_color,
                    )
                };
                div()
                    .debug_selector(|| "drag-entries-preview".into())
                    .relative()
                    .w(gm.tile_width)
                    .h(gm.tile_height)
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_start()
                    .p(space::S4)
                    .gap(space::S4)
                    .rounded(radius::CONTROL)
                    .bg(theme.surface_raised)
                    .border_1()
                    .border_color(theme.accent)
                    .shadow(theme.floating_shadow())
                    .opacity(0.92)
                    .overflow_hidden()
                    .text_body()
                    .text_color(theme.text)
                    .child(
                        div()
                            .debug_selector(|| "drag-entries-preview-icon".into())
                            .size(gm.icon_size)
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(icon_el),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .items_center()
                            .overflow_hidden()
                            .child(
                                div()
                                    .w_full()
                                    .h(px(16.))
                                    .line_height(px(16.))
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_center()
                                    .child(self.line1.clone()),
                            )
                            .when_some(self.line2.clone(), |col, second| {
                                col.child(
                                    div()
                                        .w_full()
                                        .h(px(16.))
                                        .line_height(px(16.))
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_center()
                                        .child(second),
                                )
                            }),
                    )
            };

            let card = content
                .when(self.extra_count > 0, |el| {
                    el.child(
                        div()
                            .absolute()
                            .top(space::S4)
                            .right(space::S4)
                            .px(space::S4)
                            .rounded(radius::PART)
                            .bg(theme.accent)
                            .text_label()
                            .text_color(theme.on_accent)
                            .whitespace_nowrap()
                            .child(format!("+{}", self.extra_count)),
                    )
                })
                .when(copy_mode, |el| {
                    el.child(
                        div()
                            .absolute()
                            .top(space::S4)
                            .left(space::S4)
                            .px(space::S4)
                            .rounded(radius::PART)
                            .bg(theme.accent)
                            .text_label()
                            .text_color(theme.on_accent)
                            .whitespace_nowrap()
                            .child("Copiar"),
                    )
                });

            return div()
                .child(div().relative().left(left).top(top).child(card))
                .into_any_element();
        }

        let preview_icon_size = self.list_icon_size.max(size::ICON);
        let preview_height = self.row_height.max(preview_icon_size + space::S8);
        let icon_el = if let Some(image) = self.thumbnail.clone() {
            img(image)
                .size(preview_icon_size)
                .rounded(px(2.))
                .flex_none()
                .object_fit(ObjectFit::Contain)
                .into_any_element()
        } else if self.is_dir && matches!(self.resolved_icon, ResolvedIcon::BuiltIn) {
            render_duotone_folder_icon(self.icon, preview_icon_size, 0.0, &theme)
        } else {
            render_resolved_icon(
                &self.resolved_icon,
                self.icon,
                IconMotion::Rest,
                preview_icon_size,
                self.icon_color,
            )
        };

        div()
            .child(
                div()
                    .relative()
                    .left(self.cursor_offset.x + px(12.))
                    .top(self.cursor_offset.y - preview_height / 2.0)
                    .debug_selector(|| "drag-entries-preview".into())
                    .h(preview_height)
                    .px(space::S8)
                    .rounded(radius::CONTROL)
                    .bg(theme.surface_raised)
                    .border_1()
                    .border_color(theme.accent)
                    .shadow(theme.floating_shadow())
                    .opacity(0.96)
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(space::S8)
                    .text_body()
                    .text_color(theme.text)
                    .child(
                        div()
                            .debug_selector(|| "drag-entries-preview-icon".into())
                            .size(preview_icon_size)
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(icon_el),
                    )
                    .child(div().whitespace_nowrap().child(self.label.clone()))
                    .when(copy_mode, |preview| {
                        preview.child(
                            div()
                                .flex_none()
                                .whitespace_nowrap()
                                .px(space::S4)
                                .rounded(radius::PART)
                                .bg(theme.accent)
                                .text_label()
                                .text_color(theme.on_accent)
                                .child("Copiar"),
                        )
                    }),
            )
            .into_any_element()
    }
}

const THUMBNAIL_NOTIFY_COALESCE: Duration = Duration::from_millis(16);

impl ListView {
    fn cached_entry_icon(&mut self, loc: &Location, entry: &Entry, is_remote: bool) -> IconName {
        let row = self.row_cache.row(loc, entry);
        if let (Some(icon), true) = (row.icon, row.is_icon_checked) {
            return icon;
        }
        let (base, needs_probe) = fast_icon_for_entry(
            &entry.path,
            entry.is_dir(),
            is_remote,
            &self.special_folders,
        );
        row.is_icon_checked = true;
        if needs_probe {
            self.pending_icon_probes.push(IconProbe {
                location: loc.clone(),
                stamp: row.stamp.clone(),
                frame: row.last_frame,
                base,
            });
        }
        *row.icon.get_or_insert(base)
    }

    fn flush_icon_probes(&mut self, cx: &mut Context<Self>) {
        if self.pending_icon_probes.is_empty() {
            return;
        }
        let batch = std::mem::take(&mut self.pending_icon_probes);
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_executor()
                .spawn(async move {
                    batch
                        .into_iter()
                        .map(|probe| {
                            let path = probe.location.path();
                            let icon = probe_entry_icon(path, probe.stamp.is_dir, probe.base);
                            (probe, icon)
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let mut changed = false;
                for (probe, icon) in &found {
                    changed |= this.row_cache.set_icon(probe, *icon);
                }
                if changed {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The thumbnail or embedded icon for `entry` when ready; queues it on first display.
    /// Grid mode thumbnails all enabled extensions; Details and CompactList only extract embedded
    /// PE/desktop icons so regular images keep their file type icons.
    fn entry_thumbnail(
        &mut self,
        entry: &Entry,
        loc: &Location,
        is_remote: bool,
        view_mode: ViewMode,
        cx: &gpui::App,
    ) -> Option<Arc<RenderImage>> {
        if entry.is_dir() || (view_mode != ViewMode::Grid && !has_embedded_icon_path(&entry.path)) {
            return None;
        }
        let settings = &self.app_state.read(cx).settings;
        if !wants_thumbnail(settings, &entry.path, entry.size, is_remote) {
            return None;
        }
        self.thumbnails
            .get_or_request(&ThumbnailKey::for_entry(loc.clone(), entry))
    }

    fn folder_preview(
        &mut self,
        entry: &Entry,
        loc: &Location,
        is_remote: bool,
        show_hidden: bool,
        is_dark: bool,
        cx: &gpui::App,
    ) -> Option<FolderPreviewData> {
        if !entry.is_dir() || is_remote {
            return None;
        }
        let settings = &self.app_state.read(cx).settings;
        if !settings.thumbnails_enabled {
            return None;
        }
        let key = FolderPreviewKey::for_entry(loc.clone(), entry, show_hidden, is_dark);
        self.folder_previews.get_or_request(&key)
    }

    fn sync_thumbnail_generation(&self) {
        self.thumbnail_generation
            .store(self.thumbnails.generation(), Ordering::Relaxed);
    }

    fn sync_folder_preview_generation(&self) {
        self.folder_preview_generation
            .store(self.folder_previews.generation(), Ordering::Relaxed);
    }

    fn cancel_pending_thumbnails(&mut self) {
        self.thumbnails.cancel_pending();
        self.sync_thumbnail_generation();
        self.folder_previews.cancel_pending();
        self.sync_folder_preview_generation();
        self.thumbnail_notify_task = None;
    }

    fn schedule_thumbnail_notify(&mut self, cx: &mut Context<Self>) {
        if self.thumbnails.in_flight_count() == 0
            && self.thumbnails.queued_count() == 0
            && self.folder_previews.in_flight_count() == 0
            && self.folder_previews.queued_count() == 0
        {
            self.thumbnail_notify_task = None;
            cx.notify();
            return;
        }
        if self.thumbnail_notify_task.is_some() {
            return;
        }
        self.thumbnail_notify_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(THUMBNAIL_NOTIFY_COALESCE)
                .await;
            let _ = this.update(cx, |this, cx| {
                this.thumbnail_notify_task = None;
                cx.notify();
            });
        }));
    }

    fn start_pending_thumbnails(&mut self, cx: &mut Context<Self>) {
        let jobs = self.thumbnails.start_jobs();
        if jobs.is_empty() {
            return;
        }
        let max_px = self.thumbnails.max_px();
        let pool = global_thumbnail_pool();
        for job in jobs {
            let remote = match &job.key.location {
                Location::Local(_) => None,
                Location::Remote { .. } => {
                    let state = self.app_state.read(cx);
                    match state.backend_for(&job.key.location) {
                        Some(backend) => Some((backend, state.remote_cache.clone())),
                        None => {
                            self.thumbnails.finish(&job, None);
                            continue;
                        }
                    }
                }
            };
            let work = job.clone();
            let rx = pool.submit(
                Some((Arc::clone(&self.thumbnail_generation), job.generation)),
                move || {
                    build_thumbnail(&work, remote, max_px)
                        .ok()
                        .map(render_image_from_rgba)
                },
            );
            cx.spawn(async move |this, cx| {
                let image = rx.await.ok().flatten();
                let _ = this.update(cx, |this, cx| {
                    let applied = this.thumbnails.finish(&job, image);
                    this.start_pending_thumbnails(cx);
                    if applied {
                        this.schedule_thumbnail_notify(cx);
                    }
                });
            })
            .detach();
        }
    }

    fn start_pending_folder_previews(&mut self, cx: &mut Context<Self>) {
        let jobs = self.folder_previews.start_jobs();
        if jobs.is_empty() {
            return;
        }
        let width_px = self.folder_previews.width_px();
        let height_px = self.folder_previews.height_px();
        let pool = global_thumbnail_pool();
        for job in jobs {
            if !matches!(job.key.location, Location::Local(_)) {
                self.folder_previews.finish(&job, None);
                continue;
            }
            let work = job.clone();
            let rx = pool.submit_value(
                Some((Arc::clone(&self.folder_preview_generation), job.generation)),
                move || build_folder_preview_data(&work, width_px, height_px),
            );
            cx.spawn(async move |this, cx| {
                let data = rx.await.ok().flatten().flatten();
                let _ = this.update(cx, |this, cx| {
                    let applied = this.folder_previews.finish(&job, data);
                    this.start_pending_folder_previews(cx);
                    if applied {
                        this.schedule_thumbnail_notify(cx);
                    }
                });
            })
            .detach();
        }
    }

    fn drop_evicted_thumbnails(&mut self, window: &mut Window) {
        for image in self.thumbnails.take_evicted() {
            let _ = window.drop_image(image);
        }
        for image in self.folder_previews.take_evicted() {
            let _ = window.drop_image(image);
        }
    }

    fn flush_thumbnails(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.drop_evicted_thumbnails(window);
        self.start_pending_thumbnails(cx);
        self.start_pending_folder_previews(cx);
    }

    fn cached_row_text(
        &mut self,
        loc: &Location,
        entry: &Entry,
    ) -> (SharedString, SharedString, SharedString) {
        let today = self.today;
        let row = self.row_cache.row(loc, entry);
        row.text
            .get_or_insert_with(|| {
                (
                    entry.display_name().into(),
                    size_text(entry).into(),
                    format_date(entry.modified, today, &Local).into(),
                )
            })
            .clone()
    }

    fn cached_resolved_icon(
        &mut self,
        glyph: IconName,
        icon_size: Pixels,
        icon_prefs: &IconPreferences,
        icon_resolver: &IconResolver,
    ) -> ResolvedIcon {
        let size_px = (icon_size / px(1.0)).round().max(1.0) as u16;
        let key = (glyph, size_px);
        if let Some(resolved) = self.resolved_icon_cache.get(&key) {
            return resolved.clone();
        }
        let resolved = icon_resolver.resolve(icon_prefs, glyph.key_name(), size_px);
        self.resolved_icon_cache.insert(key, resolved.clone());
        resolved
    }

    fn cached_base_icon_color(
        &mut self,
        glyph: IconName,
        icon_prefs: &IconPreferences,
        theme: &Theme,
    ) -> Hsla {
        if let Some(&col) = self.base_icon_color_cache.get(&glyph) {
            return col;
        }
        let col = resolve_icon_color(glyph.key_name(), icon_prefs, theme);
        self.base_icon_color_cache.insert(glyph, col);
        col
    }

    fn cached_grid_label(
        &mut self,
        loc: &Location,
        entry: &Entry,
        name: &str,
        font: Font,
        window: &Window,
    ) -> (SharedString, Option<SharedString>) {
        let max_width = self.grid_metrics.label_max_width;
        let row = self.row_cache.row(loc, entry);
        row.grid_label
            .get_or_insert_with(|| {
                let (l1, l2) = fit_two_line_label(name, max_width, font, BODY_SIZE, window);
                (l1.into(), l2.map(SharedString::from))
            })
            .clone()
    }

    #[allow(clippy::too_many_arguments)]
    fn compute_item_visuals(
        &mut self,
        ix: usize,
        entry: &Entry,
        loc: &Location,
        is_selected: bool,
        is_focused_row: bool,
        is_cut: bool,
        is_dragged: bool,
        is_remote: bool,
        base_icon_size: Pixels,
        scroll_top_entry: usize,
        now: Instant,
        reduced: bool,
        theme: &Theme,
        icon_prefs: &IconPreferences,
        icon_resolver: &IconResolver,
    ) -> ItemVisuals {
        let is_hovered = self.hovered_location.as_ref() == Some(loc);
        let is_pressed = self.pressed_location.as_ref() == Some(loc);
        let is_dir = entry.is_dir();
        let is_hidden = entry.is_hidden;
        let has_scalars = self.motion.has_scalars();

        let hover_t = if is_hovered || has_scalars {
            self.motion.step_scalar_or_zero(
                ListMotionKey::Hover(loc.clone()),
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
            self.motion.step_scalar_or_zero(
                ListMotionKey::Press(loc.clone()),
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
            self.motion.step_scalar_or_zero(
                ListMotionKey::SelectBg(loc.clone()),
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
            self.motion.step_scalar_or_zero(
                ListMotionKey::FocusRing(loc.clone()),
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
        let cut_t = if is_cut || has_scalars {
            self.motion.step_scalar_or_zero(
                ListMotionKey::CutFade(loc.clone()),
                if is_cut { 1.0 } else { 0.0 },
                INSTANT,
                Curve::EaseOut,
                MotionKind::OpacityOrColor,
                now,
                reduced,
            )
        } else {
            0.0
        };
        let folder_open_t = if is_dir && (is_hovered || has_scalars) {
            self.motion.step_scalar_or_zero(
                ListMotionKey::FolderOpen(loc.clone()),
                if is_hovered { 1.0 } else { 0.0 },
                QUICK,
                Curve::Spring,
                MotionKind::MovementOrScale,
                now,
                reduced,
            )
        } else {
            0.0
        };

        let (mut x_offset, mut item_opacity) = if let Some((start, dir)) = self.nav_anim {
            let rel_ix = ix.saturating_sub(scroll_top_entry);
            let delay = LIST_CASCADE_STEP * (rel_ix.min(LIST_CASCADE_CAP) as u32);
            let elapsed = now.saturating_duration_since(start);
            let sign = match dir {
                NavigationDirection::Back => -1.0,
                _ => 1.0,
            };
            if elapsed < delay {
                (sign * LIST_ENTER_OFFSET_PX, 0.0)
            } else {
                let raw_t = (elapsed - delay).as_secs_f32() / SETTLE.as_secs_f32();
                let spring = Curve::Spring.sample(raw_t.clamp(0.0, 1.0));
                let op = Curve::EaseOut.sample(raw_t.clamp(0.0, 1.0));
                (sign * LIST_ENTER_OFFSET_PX * (1.0 - spring), op)
            }
        } else {
            (0.0, 1.0)
        };

        let mut insert_flash_a = 0.0_f32;
        let mut insert_box_scale = 1.0_f32;
        if let Some(&ts) = self.flash_inserts.get(loc) {
            let t = (now.saturating_duration_since(ts).as_secs_f32() / SETTLE.as_secs_f32())
                .clamp(0.0, 1.0);
            let spring = Curve::Spring.sample(t);
            x_offset += -24.0 * (1.0 - spring);
            insert_box_scale = lerp_f32(ROW_INSERT_START_SCALE, 1.0, spring);
            insert_flash_a = 0.22 * (1.0 - Curve::EaseOut.sample(t));
            item_opacity *= Curve::EaseOut.sample(t);
            let _ = self.motion.step_scalar(
                ListMotionKey::InsertEnter(loc.clone()),
                0.0,
                1.0,
                SETTLE,
                Curve::Spring,
                MotionKind::MovementOrScale,
                now,
                reduced,
            );
        } else if let Some(&ts) = self.calm_inserts.get(loc) {
            let t = (now.saturating_duration_since(ts).as_secs_f32() / SETTLE.as_secs_f32())
                .clamp(0.0, 1.0);
            let spring = Curve::Spring.sample(t);
            x_offset += -18.0 * (1.0 - spring);
            item_opacity *= Curve::EaseOut.sample(t);
        }

        let y_offset = if let Some(ro) = self.reorder_offsets.get(loc) {
            let t = (now.saturating_duration_since(ro.started_at).as_secs_f32()
                / SETTLE.as_secs_f32())
            .clamp(0.0, 1.0);
            ro.from_delta_px * (1.0 - Curve::Spring.sample(t))
        } else {
            0.0
        };

        item_opacity *= lerp_f32(1.0, 0.5, cut_t);
        if is_dragged {
            item_opacity *= 0.5;
        }

        let base_hover = color_lerp(transparent_black(), theme.surface_raised, hover_t);
        let mut bg: Hsla = color_lerp(base_hover, theme.selection, select_t);
        if insert_flash_a > 0.005 {
            bg = color_lerp(bg, theme.accent, insert_flash_a.min(0.35));
        }
        let border_col = focus_ring_color(transparent_black(), focus_t, theme);
        let icon_scale = if reduced {
            1.0
        } else {
            lerp_f32(1.0, PRESS_SCALE, press_t) * insert_box_scale
        };
        let icon_motion = if is_dir {
            if !reduced && folder_open_t > 0.01 {
                IconMotion::State(folder_open_t)
            } else {
                IconMotion::Rest
            }
        } else if !reduced && hover_t > 0.01 {
            IconMotion::State(hover_t)
        } else {
            IconMotion::Rest
        };
        let glyph = self.cached_entry_icon(loc, entry, is_remote);
        let resolved_icon = self.cached_resolved_icon(
            glyph,
            base_icon_size * icon_scale,
            icon_prefs,
            icon_resolver,
        );
        let mut glyph_col = self.cached_base_icon_color(glyph, icon_prefs, theme);
        if !is_dir && is_hidden && !is_selected {
            let neutral: Hsla = theme.text.into();
            if glyph_col == neutral {
                glyph_col = theme.text_muted.into();
            } else {
                glyph_col.a *= 0.65;
            }
        }
        let text_col: Hsla = if is_hidden && !is_selected {
            theme.text_muted.into()
        } else {
            theme.text.into()
        };

        ItemVisuals {
            bg,
            border_col,
            opacity: item_opacity.clamp(0.0, 1.0),
            x_offset,
            y_offset,
            icon_scale,
            hover_t,
            select_t,
            folder_open_t,
            icon_motion,
            glyph,
            resolved_icon,
            glyph_col,
            text_col,
        }
    }

    fn single_drag_entry(entry: &Entry, loc: &Location, glyph: IconName) -> DragEntries {
        DragEntries::pending_single(DraggedEntry {
            location: loc.clone(),
            is_dir: entry.is_dir(),
            name: entry.display_name().to_string(),
            icon: glyph,
        })
    }

    pub fn handle_entries_drop(
        &mut self,
        dragged: &DragEntries,
        dest_dir: Location,
        modifiers: Modifiers,
        report_already_in_folder: bool,
        cx: &mut Context<Self>,
    ) {
        let mounts = self.app_state.read(cx).volume_mounts.clone();
        let sources = dragged.locations();
        let op = resolve_drop_operation(&sources, &dest_dir, modifiers, &mounts);
        match validate_internal_drop(dragged, &dest_dir, op) {
            Ok(()) => {
                cx.emit(ListViewEvent::DropTransfer {
                    sources,
                    dest_dir,
                    operation: op,
                });
            }
            Err(DropRejection::AlreadyInFolder) if !report_already_in_folder => {}
            Err(reason) => {
                if let Some(msg) = reason.status_message() {
                    self.app_state.update(cx, |state, _| state.set_status(msg));
                    cx.notify();
                }
            }
        }
    }

    /// Copies external OS files dropped from another app into `dest_dir`, refusing dropping
    /// a folder into itself or one of its subfolders.
    pub fn handle_external_paths_drop(
        &mut self,
        paths: &[PathBuf],
        dest_dir: Location,
        cx: &mut Context<Self>,
    ) {
        match validate_external_drop(paths, &dest_dir) {
            Ok(()) => {
                let sources = paths.iter().cloned().map(Location::Local).collect();
                cx.emit(ListViewEvent::DropTransfer {
                    sources,
                    dest_dir,
                    operation: DropOperation::Copy,
                });
            }
            Err(DropRejection::AlreadyInFolder) => {}
            Err(reason) => {
                if let Some(msg) = reason.status_message() {
                    self.app_state.update(cx, |state, _| state.set_status(msg));
                    cx.notify();
                }
            }
        }
    }

    fn is_pointer_over_dir(&self, position: Point<Pixels>, cx: &gpui::App) -> bool {
        let state = self.app_state.read(cx);
        self.entry_index_at(
            position,
            state.entries.len(),
            state.view_mode,
            state.is_grouped_grid(),
        )
        .and_then(|ix| state.entries.get(ix))
        .is_some_and(Entry::is_dir)
    }

    #[allow(clippy::too_many_arguments)]
    fn attach_entry_interactions(
        &self,
        el: Stateful<Div>,
        ix: usize,
        loc: Location,
        is_dir: bool,
        drag_entries: Option<DragEntries>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let loc_hover = loc.clone();
        let loc_press = loc.clone();
        let loc_click = loc.clone();
        let list_handle = cx.entity().downgrade();
        let app_state_for_drag = self.app_state.clone();

        let el = el
            .on_hover(cx.listener(move |this, hovered, _, cx| {
                if *hovered {
                    this.hovered_location = Some(loc_hover.clone());
                    cx.notify();
                } else if this.hovered_location.as_ref() == Some(&loc_hover) {
                    this.hovered_location = None;
                    this.pressed_location = None;
                    cx.notify();
                }
            }))
            .when_some(drag_entries, |el, drag_entries| {
                el.on_drag(drag_entries, move |dragged, cursor_offset, window, cx| {
                    let theme = Theme::get(cx);
                    let is_dark = theme.is_dark();
                    let snapshot = list_handle
                        .update(cx, |this, cx| {
                            let state = this.app_state.read(cx);
                            dragged.resolve_on_drag_start(
                                state,
                                &this.row_cache,
                                &this.special_folders,
                            );
                            this.dragging_locations =
                                dragged.locations_set().unwrap_or_else(|| {
                                    Arc::new(dragged.locations().into_iter().collect())
                                });
                            this.pressed_location = None;
                            let view_mode = state.view_mode;
                            let grid_metrics = this.grid_metrics;
                            let list_icon_size = px(state.settings.list_icon_size as f32);
                            let row_height = this.row_height;
                            let is_remote =
                                matches!(state.current_location, Location::Remote { .. });
                            let show_hidden = state.show_hidden;
                            let (thumbnail, folder_preview, line1, line2) = dragged
                                .items()
                                .first()
                                .map(|first| {
                                    let entry_opt = state.entry_by_path(first.location.path());
                                    let thumb = if !first.is_dir {
                                        entry_opt.and_then(|entry| {
                                            this.thumbnails.get_cached(&ThumbnailKey::for_entry(
                                                first.location.clone(),
                                                entry,
                                            ))
                                        })
                                    } else {
                                        None
                                    };
                                    let fp = if first.is_dir
                                        && !is_remote
                                        && view_mode == ViewMode::Grid
                                    {
                                        entry_opt.and_then(|entry| {
                                            this.folder_previews.get_cached(
                                                &FolderPreviewKey::for_entry(
                                                    first.location.clone(),
                                                    entry,
                                                    show_hidden,
                                                    is_dark,
                                                ),
                                            )
                                        })
                                    } else {
                                        None
                                    };
                                    let (l1, l2) = this
                                        .row_cache
                                        .rows
                                        .get(&first.location)
                                        .and_then(|row| row.grid_label.clone())
                                        .unwrap_or_else(|| {
                                            (SharedString::from(first.name.clone()), None)
                                        });
                                    (thumb, fp, l1, l2)
                                })
                                .unwrap_or_else(|| (None, None, SharedString::default(), None));
                            cx.notify();
                            (
                                view_mode,
                                grid_metrics,
                                list_icon_size,
                                row_height,
                                thumbnail,
                                folder_preview,
                                line1,
                                line2,
                            )
                        })
                        .ok();
                    let (
                        view_mode,
                        grid_metrics,
                        list_icon_size,
                        row_height,
                        thumbnail,
                        folder_preview,
                        line1,
                        line2,
                    ) = snapshot.unwrap_or_else(|| {
                        (
                            ViewMode::Details,
                            GridMetrics::for_icon_px(DEFAULT_GRID_ICON_SIZE),
                            size::ICON,
                            size::ROW,
                            None,
                            None,
                            SharedString::default(),
                            None,
                        )
                    });
                    let (icon_prefs, icon_resolver) = {
                        let state = app_state_for_drag.read(cx);
                        (
                            state.icon_config.active.clone(),
                            state.icon_resolver.clone(),
                        )
                    };
                    let items = dragged.items();
                    let local_paths: Vec<PathBuf> = items
                        .iter()
                        .filter_map(|item| match &item.location {
                            Location::Local(p) => Some(p.clone()),
                            Location::Remote { .. } => None,
                        })
                        .collect();
                    let extra_count = items.len().saturating_sub(1);
                    let label = match items {
                        [only] => only.name.clone(),
                        [first, ..] => format!("{} (+{})", first.name, extra_count),
                        [] => String::new(),
                    };
                    let first = items.first();
                    let name = first
                        .map(|i| SharedString::from(i.name.clone()))
                        .unwrap_or_default();
                    let line1 = if line1.is_empty() {
                        name.clone()
                    } else {
                        line1
                    };
                    let icon = first.map(|i| i.icon).unwrap_or(IconName::File);
                    let is_dir = first.is_some_and(|i| i.is_dir);
                    let icon_color = resolve_icon_color(icon.key_name(), &icon_prefs, &theme);
                    let wayland_icon = if !local_paths.is_empty() {
                        build_wayland_drag_icon(
                            window,
                            cx,
                            view_mode,
                            grid_metrics,
                            list_icon_size,
                            row_height,
                            is_dir,
                            icon,
                            icon_color,
                            &name,
                            &label,
                            &line1,
                            line2.as_deref().map(|v| &**v),
                            extra_count,
                            thumbnail.as_deref(),
                            folder_preview.as_ref(),
                            &theme,
                        )
                    } else {
                        None
                    };
                    cx.set_pending_file_drag(local_paths, wayland_icon);
                    let resolve_size_px = if view_mode == ViewMode::Grid {
                        (grid_metrics.icon_size / px(1.0)).round().max(1.0) as u16
                    } else {
                        (list_icon_size.max(size::ICON) / px(1.0)).round().max(1.0) as u16
                    };
                    let resolved_icon =
                        icon_resolver.resolve(&icon_prefs, icon.key_name(), resolve_size_px);
                    cx.new(|_| DragEntriesPreview {
                        name,
                        label,
                        line1,
                        line2,
                        extra_count,
                        view_mode,
                        grid_metrics,
                        list_icon_size,
                        row_height,
                        icon,
                        is_dir,
                        resolved_icon,
                        icon_color,
                        thumbnail,
                        folder_preview,
                        cursor_offset,
                    })
                })
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.pressed_location = Some(loc_press.clone());
                    this.on_entry_click_at(ix, event, window, cx);
                }),
            )
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                if let ClickEvent::Mouse(mouse) = event {
                    if !mouse.down.modifiers.shift && !mouse.down.modifiers.secondary() {
                        this.app_state.update(cx, |state, cx| {
                            if state.selection.len() > 1 && state.selection.contains(&loc_click) {
                                state.selection.select_only(loc_click.clone());
                                cx.notify();
                            }
                        });
                    }
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    if this.pressed_location.is_some() {
                        this.pressed_location = None;
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    if this.pressed_location.is_some() {
                        this.pressed_location = None;
                        cx.notify();
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.on_entry_right_click_at(ix, event, window, cx);
                }),
            );

        if is_dir {
            let app_state_drag = self.app_state.clone();
            let dest_drag = loc.clone();
            let dest_drop = loc.clone();
            let dest_ext_drag = loc.clone();
            let dest_ext_drop = loc;
            el.drag_over::<DragEntries>(move |style, dragged, window, cx| {
                let mounts = &app_state_drag.read(cx).volume_mounts;
                let op = resolve_drop_operation_for_drag(
                    dragged,
                    &dest_drag,
                    window.modifiers(),
                    mounts,
                );
                if validate_internal_drop_fast(dragged, &dest_drag, op).is_ok() {
                    let theme = Theme::get(cx);
                    style
                        .bg(theme.surface_raised)
                        .border_1()
                        .border_color(theme.accent)
                } else {
                    style
                }
            })
            .on_drop(cx.listener(move |this, dragged: &DragEntries, window, cx| {
                this.pressed_location = None;
                this.handle_entries_drop(dragged, dest_drop.clone(), window.modifiers(), true, cx);
            }))
            .drag_over::<ExternalPaths>(move |style, paths, _, cx| {
                if validate_external_drop_fast(paths.paths(), &dest_ext_drag).is_ok() {
                    let theme = Theme::get(cx);
                    style
                        .bg(theme.surface_raised)
                        .border_1()
                        .border_color(theme.accent)
                } else {
                    style
                }
            })
            .on_drop(cx.listener(move |this, paths: &ExternalPaths, _, cx| {
                this.pressed_location = None;
                this.handle_external_paths_drop(paths.paths(), dest_ext_drop.clone(), cx);
            }))
        } else {
            el
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_inline_rename_input(
        &self,
        height: Pixels,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        div()
            .id("inline-rename-input")
            .w_full()
            .min_w_0()
            .h(height)
            .flex()
            .items_center()
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_mouse_down(MouseButton::Right, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_click(|_, _, cx| {
                cx.stop_propagation();
            })
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                match ev.keystroke.key.as_str() {
                    "enter" => {
                        cx.stop_propagation();
                        this.commit_rename(window, cx);
                    }
                    "escape" => {
                        cx.stop_propagation();
                        this.cancel_rename(window, cx);
                    }
                    _ => {}
                }
            }))
            .child(self.rename_input.clone())
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_details_row(
        &mut self,
        ix: usize,
        entry: &Entry,
        loc: Location,
        is_selected: bool,
        drag_entries: Option<DragEntries>,
        vis: ItemVisuals,
        thumbnail: Option<Arc<RenderImage>>,
        base_icon_size: Pixels,
        theme: &Theme,
        fonts: &Fonts,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let is_renaming = self.is_renaming_location(&loc);
        let drag_entries = if is_renaming { None } else { drag_entries };
        let (name, size_str, date_str) = self.cached_row_text(&loc, entry);
        let secondary_col: Hsla = if is_selected {
            theme.text.into()
        } else {
            theme.text_muted.into()
        };

        let base = div()
            .id(entry_element_id(&loc))
            .relative()
            .left(px(vis.x_offset))
            .top(px(vis.y_offset))
            .flex()
            .flex_row()
            .w_full()
            .h(self.row_height)
            .px(space::S8)
            .gap(space::S8)
            .rounded(radius::CONTROL)
            .border_1()
            .border_color(vis.border_col)
            .bg(vis.bg)
            .opacity(vis.opacity)
            .items_center()
            .cursor_pointer()
            .text_body()
            .text_color(vis.text_col);

        let name_el = if is_renaming {
            let input_h = (self.row_height - px(2.)).max(px(20.));
            div()
                .flex_1()
                .min_w_0()
                .child(self.render_inline_rename_input(input_h, cx))
                .into_any_element()
        } else {
            div().flex_1().ellipsize().child(name).into_any_element()
        };

        self.attach_entry_interactions(base, ix, loc, entry.is_dir(), drag_entries, cx)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .when(!is_renaming, |el| el.overflow_hidden())
                    .flex()
                    .items_center()
                    .gap(space::S8)
                    .child(match thumbnail {
                        Some(image) => img(image)
                            .size(base_icon_size * vis.icon_scale)
                            .flex_none()
                            .object_fit(ObjectFit::Contain)
                            .into_any_element(),
                        None if entry.is_dir()
                            && matches!(vis.resolved_icon, ResolvedIcon::BuiltIn) =>
                        {
                            render_duotone_folder_icon(
                                vis.glyph,
                                base_icon_size * vis.icon_scale,
                                vis.folder_open_t,
                                theme,
                            )
                        }
                        None => render_resolved_icon(
                            &vis.resolved_icon,
                            vis.glyph,
                            vis.icon_motion,
                            base_icon_size * vis.icon_scale,
                            vis.glyph_col,
                        ),
                    })
                    .child(name_el),
            )
            .child(
                div()
                    .w(SIZE_COLUMN)
                    .flex()
                    .justify_end()
                    .text_data(fonts)
                    .text_color(secondary_col)
                    .child(size_str),
            )
            .child(
                div()
                    .w(DATE_COLUMN)
                    .text_data(fonts)
                    .text_color(secondary_col)
                    .child(date_str),
            )
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_compact_row(
        &mut self,
        ix: usize,
        entry: &Entry,
        loc: Location,
        drag_entries: Option<DragEntries>,
        vis: ItemVisuals,
        thumbnail: Option<Arc<RenderImage>>,
        base_icon_size: Pixels,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let is_renaming = self.is_renaming_location(&loc);
        let drag_entries = if is_renaming { None } else { drag_entries };
        let (name, _, _) = self.cached_row_text(&loc, entry);
        let base = div()
            .id(entry_element_id(&loc))
            .relative()
            .left(px(vis.x_offset))
            .top(px(vis.y_offset))
            .flex()
            .flex_row()
            .w_full()
            .h(self.row_height)
            .px(space::S8)
            .gap(space::S8)
            .rounded(radius::CONTROL)
            .border_1()
            .border_color(vis.border_col)
            .bg(vis.bg)
            .opacity(vis.opacity)
            .items_center()
            .cursor_pointer()
            .text_body()
            .text_color(vis.text_col);

        let name_el = if is_renaming {
            let input_h = (self.row_height - px(2.)).max(px(20.));
            div()
                .flex_1()
                .min_w_0()
                .child(self.render_inline_rename_input(input_h, cx))
                .into_any_element()
        } else {
            div().flex_1().ellipsize().child(name).into_any_element()
        };

        self.attach_entry_interactions(base, ix, loc, entry.is_dir(), drag_entries, cx)
            .child(match thumbnail {
                Some(image) => img(image)
                    .size(base_icon_size * vis.icon_scale)
                    .flex_none()
                    .object_fit(ObjectFit::Contain)
                    .into_any_element(),
                None if entry.is_dir() && matches!(vis.resolved_icon, ResolvedIcon::BuiltIn) => {
                    render_duotone_folder_icon(
                        vis.glyph,
                        base_icon_size * vis.icon_scale,
                        vis.folder_open_t,
                        theme,
                    )
                }
                None => render_resolved_icon(
                    &vis.resolved_icon,
                    vis.glyph,
                    vis.icon_motion,
                    base_icon_size * vis.icon_scale,
                    vis.glyph_col,
                ),
            })
            .child(name_el)
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_folder_grid_tile(
        &mut self,
        ix: usize,
        entry: &Entry,
        loc: Location,
        is_selected: bool,
        drag_entries: Option<DragEntries>,
        vis: ItemVisuals,
        folder_preview: Option<FolderPreviewData>,
        grid_metrics: GridMetrics,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let is_renaming = self.is_renaming_location(&loc);
        let drag_entries = if is_renaming { None } else { drag_entries };
        let (name, _, _) = self.cached_row_text(&loc, entry);

        let base = div()
            .id(entry_element_id(&loc))
            .relative()
            .left(px(vis.x_offset))
            .top(px(vis.y_offset))
            .w(grid_metrics.tile_width)
            .h(grid_metrics.tile_height)
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .p(space::S4)
            .rounded(radius::CONTROL)
            .border_1()
            .border_color(vis.border_col)
            .bg(vis.bg)
            .opacity(vis.opacity)
            .when(!is_renaming, |el| el.overflow_hidden())
            .cursor_pointer()
            .text_body()
            .text_color(vis.text_col);

        let rename_input = is_renaming.then(|| self.render_inline_rename_input(px(20.), cx));
        let card = build_folder_card(
            name,
            vis.glyph,
            is_selected,
            vis.select_t,
            vis.hover_t,
            vis.folder_open_t,
            vis.text_col,
            folder_preview.as_ref(),
            grid_metrics,
            theme,
            rename_input,
        );

        self.attach_entry_interactions(base, ix, loc, true, drag_entries, cx)
            .child(card)
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_grid_tile(
        &mut self,
        ix: usize,
        entry: &Entry,
        loc: Location,
        is_selected: bool,
        drag_entries: Option<DragEntries>,
        vis: ItemVisuals,
        thumbnail: Option<Arc<RenderImage>>,
        folder_preview: Option<FolderPreviewData>,
        grid_metrics: GridMetrics,
        theme: &Theme,
        fonts: &Fonts,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        if entry.is_dir() {
            return self.render_folder_grid_tile(
                ix,
                entry,
                loc,
                is_selected,
                drag_entries,
                vis,
                folder_preview,
                grid_metrics,
                theme,
                cx,
            );
        }
        let is_renaming = self.is_renaming_location(&loc);
        let drag_entries = if is_renaming { None } else { drag_entries };
        let (name, _, _) = self.cached_row_text(&loc, entry);
        let (line1, line2) =
            self.cached_grid_label(&loc, entry, &name, font(fonts.sans.clone()), window);
        let base = div()
            .id(entry_element_id(&loc))
            .relative()
            .left(px(vis.x_offset))
            .top(px(vis.y_offset))
            .w(grid_metrics.tile_width)
            .h(grid_metrics.tile_height)
            .flex_none()
            .flex()
            .flex_col()
            .items_center()
            .justify_start()
            .p(space::S4)
            .gap(space::S4)
            .rounded(radius::CONTROL)
            .border_1()
            .border_color(vis.border_col)
            .bg(vis.bg)
            .opacity(vis.opacity)
            .when(!is_renaming, |el| el.overflow_hidden())
            .cursor_pointer()
            .text_body()
            .text_color(vis.text_col);

        let label_el = if is_renaming {
            div()
                .w_full()
                .min_w_0()
                .child(self.render_inline_rename_input(px(22.), cx))
                .into_any_element()
        } else {
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_col()
                .items_center()
                .overflow_hidden()
                .child(
                    div()
                        .w_full()
                        .h(px(16.))
                        .line_height(px(16.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_center()
                        .child(line1),
                )
                .when_some(line2, |col, second| {
                    col.child(
                        div()
                            .w_full()
                            .h(px(16.))
                            .line_height(px(16.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_center()
                            .child(second),
                    )
                })
                .into_any_element()
        };

        self.attach_entry_interactions(base, ix, loc, entry.is_dir(), drag_entries, cx)
            .child(
                div()
                    .size(grid_metrics.icon_size)
                    .flex()
                    .items_center()
                    .justify_center()
                    .flex_none()
                    .child(match thumbnail {
                        Some(image) => img(image)
                            .size(grid_metrics.icon_size * vis.icon_scale)
                            .object_fit(ObjectFit::Contain)
                            .into_any_element(),
                        None => render_resolved_icon(
                            &vis.resolved_icon,
                            vis.glyph,
                            vis.icon_motion,
                            grid_metrics.icon_size * vis.icon_scale,
                            vis.glyph_col,
                        ),
                    }),
            )
            .child(label_el)
            .into_any_element()
    }

    /// Detects navigation, sort/filter reorders, user/watcher inserts, and deletions on revision change.
    /// Returns the listing drawn before, which takes long to free when it is large.
    #[allow(clippy::too_many_arguments)]
    fn sync_listing_transitions(
        &mut self,
        state: &AppState,
        view_mode: ViewMode,
        cols: usize,
        scroll: &UniformListScrollMetrics,
        row_h_px: f32,
        now: Instant,
        reduced: bool,
    ) -> Option<PreparedListing> {
        let replaced_layout = self.replaced_grouped_layout.take();
        if state.listing_revision == self.last_listing_revision
            && self.last_location.as_ref() == Some(&state.current_location)
        {
            return None;
        }

        let dir_changed = self.last_location.as_ref() != Some(&state.current_location);
        let has_arrived = state.arrival_revision > self.last_listing_revision;
        self.last_listing_revision = state.listing_revision;
        self.last_location = Some(state.current_location.clone());
        if let Some(rubber_band) = &mut self.rubber_band {
            // The same rows may now be of other files.
            rubber_band.last_touched = None;
            if let Some(base) = &mut rubber_band.base_selection {
                Arc::make_mut(base).retain(|loc| state.entry_index_of(loc.path()).is_some());
            }
        }
        if dir_changed {
            self.rubber_band = None;
            self.pending_icon_probes.clear();
            self.cancel_pending_thumbnails();
            self.rename_state = None;
            self.rename_generation = self.rename_generation.wrapping_add(1);
            self.restore_focus_after_rename = false;
        } else if let Some(active) = self.rename_state.as_ref() {
            if !active.pending && state.entry_index_of(active.source.path()).is_none() {
                self.rename_state = None;
                self.rename_generation = self.rename_generation.wrapping_add(1);
                self.restore_focus_after_rename = true;
            }
        }
        self.row_cache.listing_changed();

        let previous = std::mem::replace(&mut self.drawn_listing, state.listing());

        if dir_changed || has_arrived {
            self.hovered_location = None;
            self.pressed_location = None;
            self.reorder_offsets.clear();
            self.flash_inserts.clear();
            self.calm_inserts.clear();
            self.exiting_rows.clear();
            self.motion.clear();
            self.nav_anim = if reduced
                || matches!(
                    state.last_arrival,
                    NavigationDirection::Initial | NavigationDirection::Reload
                ) {
                None
            } else {
                Some((now, state.last_arrival))
            };
            return Some(previous);
        }

        // Same directory update (sort, filter, insert, or delete).
        if !reduced {
            let scroll_top = scroll.current_top;
            let is_grouped = state.is_grouped_grid();
            let entry_scroll_top = if is_grouped {
                let layout = &self.grouped_layout;
                layout
                    .row_at_y(scroll.scroll_px / px(1.))
                    .and_then(|row_ix| layout.first_entry_from(row_ix))
                    .unwrap_or(0)
            } else if view_mode == ViewMode::Grid {
                scroll_top * cols
            } else {
                scroll_top
            };
            let win_span = if view_mode == ViewMode::Grid {
                cols * 12
            } else {
                64
            };
            let win_start = entry_scroll_top.saturating_sub(32);
            let win_end = (entry_scroll_top + win_span).min(state.entries.len());

            // Record recent deletions that were near the visible viewport so they can throw right + fade.
            let del_set: HashSet<&Location> = state
                .recent_deletions
                .iter()
                .filter(|(_, ts)| self.prev_deletion_watermark.is_none_or(|wm| **ts > wm))
                .map(|(loc, _)| loc)
                .collect();
            if let Some(max_ts) = state.recent_deletions.values().copied().max() {
                self.prev_deletion_watermark = Some(max_ts);
            }

            if !del_set.is_empty() && view_mode != ViewMode::Grid {
                let is_remote = matches!(state.current_location, Location::Remote { .. });
                self.exiting_scroll_top = scroll_top;
                for (old_ix, entry) in previous
                    .entries
                    .iter()
                    .enumerate()
                    .take(scroll_top + 48)
                    .skip(scroll_top.saturating_sub(8))
                {
                    if del_set.contains(&entry_location(&state.current_location, entry))
                        && state.entry_index_of(&entry.path).is_none()
                    {
                        let (icon, _) = fast_icon_for_entry(
                            &entry.path,
                            entry.is_dir(),
                            is_remote,
                            &self.special_folders,
                        );
                        self.exiting_rows.push(ExitingRow {
                            name: entry.display_name(),
                            icon,
                            is_dir: entry.is_dir(),
                            is_hidden: entry.is_hidden,
                            size_str: size_text(entry),
                            date_str: format_date(entry.modified, self.today, &Local),
                            top_px: (old_ix as isize - scroll_top as isize) as f32 * row_h_px,
                            started_at: now,
                        });
                    }
                }
            }

            for (new_ix, entry) in state
                .entries
                .iter()
                .enumerate()
                .take(win_end)
                .skip(win_start)
            {
                let loc = entry_location(&state.current_location, entry);
                if let Some(&old_ix) = previous.index.get(&entry.path) {
                    let grouped_delta = replaced_layout.as_ref().filter(|_| is_grouped).and_then(
                        |(old, old_scroll)| {
                            let old_y = old.entry_top(old_ix)? - *old_scroll;
                            let new_y = self.grouped_layout.entry_top(new_ix)? - scroll.scroll_px;
                            Some((old_y - new_y) / px(1.))
                        },
                    );
                    let from_delta_px = grouped_delta.unwrap_or_else(|| {
                        let delta_rows = if view_mode == ViewMode::Grid {
                            (old_ix / cols) as isize - (new_ix / cols) as isize
                        } else {
                            old_ix as isize - new_ix as isize
                        };
                        delta_rows as f32 * row_h_px
                    });
                    if from_delta_px.abs() >= 0.5 {
                        self.reorder_offsets.insert(
                            loc,
                            ReorderOffset {
                                from_delta_px,
                                started_at: now,
                            },
                        );
                    }
                } else if state.highlighted_inserts.contains_key(&loc)
                    || state.last_change_origin == EntryChangeOrigin::UserAction
                {
                    self.flash_inserts.insert(loc, now);
                } else {
                    self.calm_inserts.insert(loc, now);
                }
            }
        }

        Some(previous)
    }

    fn prune_list_motion(&mut self, now: Instant, reduced: bool) {
        self.motion.prune_settled(now, reduced);
        self.reorder_offsets
            .retain(|_, r| !reduced && now.saturating_duration_since(r.started_at) < SETTLE);
        self.flash_inserts
            .retain(|_, ts| !reduced && now.saturating_duration_since(*ts) < SETTLE);
        self.calm_inserts
            .retain(|_, ts| !reduced && now.saturating_duration_since(*ts) < SETTLE);
        self.exiting_rows
            .retain(|r| !reduced && now.saturating_duration_since(r.started_at) < DELETE_THROW);
        if let Some((start, _)) = self.nav_anim {
            let max_nav = LIST_CASCADE_STEP * (LIST_CASCADE_CAP as u32) + SETTLE;
            if reduced || now.saturating_duration_since(start) >= max_nav {
                self.nav_anim = None;
            }
        }
    }

    fn has_active_list_motion(&self, now: Instant, reduced: bool) -> bool {
        self.motion.has_active(now, reduced)
            || (!reduced
                && (self.nav_anim.is_some()
                    || !self.reorder_offsets.is_empty()
                    || !self.flash_inserts.is_empty()
                    || !self.calm_inserts.is_empty()
                    || !self.exiting_rows.is_empty()))
    }
}

impl Render for ListView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.render_count += 1;
        if self.restore_focus_after_rename {
            self.restore_focus_after_rename = false;
            self.focus_handle.focus(window);
        }
        if !cx.has_active_drag() && !self.dragging_locations.is_empty() {
            self.dragging_locations = Arc::new(HashSet::new());
            cx.set_pending_file_drag(Vec::new(), None);
        }
        let has_active_drag = cx.has_active_drag();
        let theme = Theme::get(cx);
        let fonts = Fonts::get(cx);
        let now = Instant::now();
        self.row_cache.begin_frame();
        self.sync_today(cx);

        let (view_mode, is_grouped_grid, grid_icon_px, list_icon_px, row_height) = {
            let state = self.app_state.read(cx);
            let grid_icon_px = state.settings.grid_icon_size;
            let list_icon_px = state.settings.list_icon_size;
            (
                state.view_mode,
                state.is_grouped_grid(),
                grid_icon_px,
                list_icon_px,
                base_row_height(
                    state.view_mode,
                    state.settings.list_density,
                    grid_icon_px,
                    list_icon_px,
                ),
            )
        };
        let grid_metrics = GridMetrics::for_icon_px(grid_icon_px);
        if grid_metrics.label_max_width != self.grid_metrics.label_max_width {
            self.row_cache.clear_grid_labels();
        }
        self.grid_metrics = grid_metrics;
        let pending_width = self.pending_list_width.take();
        let cols = match pending_width {
            Some(width) if width > px(0.) => {
                grid_columns_for_width_with_tile(width, self.grid_metrics.tile_width)
            }
            _ => self.active_grid_columns(is_grouped_grid),
        };
        self.grid_columns = cols;

        let mode_changed =
            self.last_view_mode != view_mode || self.last_grouped_grid != is_grouped_grid;
        if mode_changed {
            self.last_view_mode = view_mode;
            self.last_grouped_grid = is_grouped_grid;
            self.exiting_rows.clear();
            self.hovered_location = None;
            self.pressed_location = None;
            if view_mode != ViewMode::Grid {
                self.cancel_pending_thumbnails();
            }
        } else if row_height != self.row_height {
            rescale_scroll_y(
                &self.scroll_handle.0.borrow().base_handle,
                self.row_height,
                row_height,
            );
        }
        self.row_height = row_height;

        let row_h_px = self.row_height / px(1.);
        let fallback_visible = if view_mode == ViewMode::Grid { 6 } else { 25 };

        let (
            entries,
            current,
            sort_column,
            sort_direction,
            show_hidden,
            reduced,
            focused_location,
            icon_resolver,
            list_item_count,
            scroll_metrics,
            replaced_listing,
        ) = {
            let state: &AppState = self.app_state.read(cx);
            let r = is_reduced_motion(state.settings.motion_preference);
            let chosen = state.chosen_folder_settings();
            let entry_count = state.entries.len();
            if is_grouped_grid {
                self.sync_grouped_layout(state, cols, mode_changed);
            }
            let list_item_count = if is_grouped_grid {
                self.grouped_layout.rows.len()
            } else if view_mode == ViewMode::Grid {
                entry_count.div_ceil(cols)
            } else {
                entry_count
            };
            let scroll_metrics = if is_grouped_grid {
                variable_list_scroll_metrics(
                    &self.grouped_list_state,
                    &self.grouped_layout.row_tops,
                    fallback_visible,
                )
            } else {
                uniform_list_scroll_metrics(
                    &self.scroll_handle,
                    self.row_height,
                    list_item_count,
                    fallback_visible,
                )
            };
            let dir_changed = self.last_location.as_ref() != Some(&state.current_location);
            let replaced_listing = self.sync_listing_transitions(
                state,
                view_mode,
                cols,
                &scroll_metrics,
                row_h_px,
                now,
                r,
            );
            if mode_changed {
                // The rows of the previous view had other heights.
                self.reorder_offsets.clear();
            }
            if state.icon_config.active != self.cached_icon_prefs {
                self.cached_icon_prefs = state.icon_config.active.clone();
                self.resolved_icon_cache.clear();
                self.base_icon_color_cache.clear();
            }
            let icon_generation = state.icon_resolver.generation();
            if icon_generation != self.cached_icon_generation {
                self.cached_icon_generation = icon_generation;
                self.resolved_icon_cache.clear();
            }
            let desired_bucket = thumbnail_bucket_px(grid_icon_px);
            let desired_folder_bucket = folder_preview_bucket_px(grid_icon_px);
            if mode_changed || dir_changed || view_mode != ViewMode::Grid {
                self.thumbnail_bucket_px = desired_bucket;
                self.folder_preview_bucket = desired_folder_bucket;
            } else {
                self.thumbnail_bucket_px = self.thumbnail_bucket_px.max(desired_bucket);
                self.folder_preview_bucket = (
                    self.folder_preview_bucket.0.max(desired_folder_bucket.0),
                    self.folder_preview_bucket.1.max(desired_folder_bucket.1),
                );
            }
            let scale = window.scale_factor();
            let thumbnail_px = (self.thumbnail_bucket_px as f32 * scale).round() as u32;
            let folder_w_px =
                ((self.folder_preview_bucket.0 as f32 * scale).round() as u32).clamp(64, 384);
            let folder_h_px =
                ((self.folder_preview_bucket.1 as f32 * scale).round() as u32).clamp(48, 256);
            self.thumbnails.sync_settings(&state.settings, thumbnail_px);
            self.sync_thumbnail_generation();
            self.folder_previews
                .sync_settings(&state.settings, folder_w_px, folder_h_px);
            self.sync_folder_preview_generation();
            self.thumbnails.begin_frame();
            self.folder_previews.begin_frame();
            (
                state.entries.clone(),
                state.current_location.clone(),
                chosen.sort_column,
                chosen.sort_direction,
                state.show_hidden,
                r,
                state.selection.anchor().cloned().or_else(|| {
                    state
                        .selected_index()
                        .and_then(|ix| state.entries.get(ix))
                        .map(|e| entry_location(&state.current_location, e))
                }),
                state.icon_resolver.clone(),
                list_item_count,
                scroll_metrics,
                replaced_listing,
            )
        };
        if let Some(listing) = replaced_listing {
            if self.rubber_band.is_some() {
                // This frame tells where the new rows are.
                cx.defer_in(window, |list, _, cx| list.select_under_rubber_band(cx));
            }
            cx.background_executor()
                .spawn(async move { drop(listing) })
                .detach();
        }
        self.drop_evicted_thumbnails(window);
        if mode_changed {
            if let Some(ix) = self.app_state.read(cx).selected_index() {
                self.scroll_to_item(ix);
            } else {
                self.scroll_to_top();
            }
        }
        if self.cached_theme.as_ref() != Some(&theme) {
            self.cached_theme = Some(theme);
            self.base_icon_color_cache.clear();
        }
        if self.cached_grid_font.as_ref() != Some(&fonts.sans) {
            self.cached_grid_font = Some(fonts.sans.clone());
            self.row_cache.clear_grid_labels();
        }
        let entry_count = entries.len();
        let current_top = scroll_metrics.current_top;
        if scroll_metrics.scroll_px > px(0.) {
            self.nav_anim = None;
        }
        self.scrollbar_state.set_metrics(
            list_item_count,
            scroll_metrics.visible_items,
            current_top,
        );
        self.scrollbar_state.is_dragging = self.scrollbar_drag.borrow().is_dragging;

        let cut_sources = cut_location_set();
        let list_focused = self.focus_handle.is_focused(window);

        let header_hovers = [
            self.motion.step_scalar(
                ListMotionKey::HeaderHover(0),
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
                ListMotionKey::HeaderHover(1),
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
                ListMotionKey::HeaderHover(2),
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
            self.motion.step_scalar(
                ListMotionKey::HeaderHover(3),
                0.0,
                if self.hovered_header == Some(3) {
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

        let is_remote = matches!(current, Location::Remote { .. });
        let entries_clone = entries;
        let (row_text, row_muted) = (theme.text, theme.text_muted);
        let row_fonts = fonts.clone();
        let icon_prefs_for_rows = self.cached_icon_prefs.clone();
        let base_icon_size = if view_mode == ViewMode::Grid {
            grid_metrics.icon_size
        } else {
            px(list_icon_px as f32)
        };

        let sort_indicator = |col: SortColumn| -> &'static str {
            if sort_column == col {
                match sort_direction {
                    SortDirection::Ascending => " ▲",
                    SortDirection::Descending => " ▼",
                }
            } else {
                ""
            }
        };

        let exiting_elements: Vec<_> = if view_mode == ViewMode::Grid {
            Vec::new()
        } else {
            self.exiting_rows
                .iter()
                .map(|ex| {
                    let t = (now.saturating_duration_since(ex.started_at).as_secs_f32()
                        / DELETE_THROW.as_secs_f32())
                    .clamp(0.0, 1.0);
                    let exit_eased = Curve::Exit.sample(t);
                    let x_throw = DELETE_THROW_PX * exit_eased;
                    let opacity = (1.0 - exit_eased).clamp(0.0, 1.0);
                    let scroll_shift_px =
                        (self.exiting_scroll_top as isize - current_top as isize) as f32 * row_h_px;
                    let top_px = ex.top_px + scroll_shift_px;
                    let glyph = ex.icon;
                    let mut glyph_col =
                        resolve_icon_color(glyph.key_name(), &icon_prefs_for_rows, &theme);
                    if !ex.is_dir && ex.is_hidden {
                        let neutral: Hsla = row_text.into();
                        if glyph_col == neutral {
                            glyph_col = row_muted.into();
                        } else {
                            glyph_col.a *= 0.65;
                        }
                    }
                    let resolved_exiting_icon = icon_resolver.resolve(
                        &icon_prefs_for_rows,
                        glyph.key_name(),
                        (base_icon_size / px(1.0)).round().max(1.0) as u16,
                    );

                    div()
                        .debug_selector(|| format!("exiting-row-{}", ex.name))
                        .absolute()
                        .left(size::ROW_INSET + px(x_throw))
                        .right(size::ROW_INSET - px(x_throw))
                        .top(px(top_px))
                        .h(self.row_height)
                        .px(space::S8)
                        .gap(space::S8)
                        .flex()
                        .flex_row()
                        .items_center()
                        .rounded(radius::CONTROL)
                        .opacity(opacity)
                        .text_body()
                        .text_color(if ex.is_hidden { row_muted } else { row_text })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap(space::S8)
                                .child(render_resolved_icon(
                                    &resolved_exiting_icon,
                                    glyph,
                                    IconMotion::Rest,
                                    base_icon_size,
                                    glyph_col,
                                ))
                                .child(div().flex_1().ellipsize().child(ex.name.clone())),
                        )
                        .when(view_mode == ViewMode::Details, |row| {
                            row.child(
                                div()
                                    .w(SIZE_COLUMN)
                                    .flex()
                                    .justify_end()
                                    .text_data(&fonts)
                                    .text_color(row_muted)
                                    .child(ex.size_str.clone()),
                            )
                            .child(
                                div()
                                    .w(DATE_COLUMN)
                                    .text_data(&fonts)
                                    .text_color(row_muted)
                                    .child(ex.date_str.clone()),
                            )
                        })
                })
                .collect()
        };

        let show_empty_state = entries_clone.is_empty() && exiting_elements.is_empty();
        let scroll_zoom_entity = cx.entity();
        let resize_sync_entity = cx.entity_id();
        let is_grid = view_mode == ViewMode::Grid;
        let rendered_cols = cols;
        let rendered_tile_width = grid_metrics.tile_width;
        let scroll_zoom_capture = canvas(
            move |bounds, window, _cx| {
                // Re-render on the next frame if actual painted bounds yield a different column
                // count (for example, when ListView is resized outside MainView).
                if is_grid && bounds.size.width > px(0.) {
                    let actual_cols =
                        grid_columns_for_width_with_tile(bounds.size.width, rendered_tile_width);
                    if actual_cols != rendered_cols {
                        window.on_next_frame(move |_, cx| {
                            cx.notify(resize_sync_entity);
                        });
                    }
                }
                window.insert_hitbox(bounds, HitboxBehavior::Normal)
            },
            move |_bounds, hitbox, window, _cx| {
                let entity = scroll_zoom_entity.clone();
                // Capture phase runs before `list`/`uniform_list` bubble handlers so Ctrl+Scroll
                // zooms icons instead of scrolling the listing.
                window.on_mouse_event(move |event: &ScrollWheelEvent, phase, window, cx| {
                    if phase != DispatchPhase::Capture
                        || !event.modifiers.control
                        || event.modifiers.alt
                        || event.modifiers.platform
                        || !hitbox.should_handle_scroll(window)
                    {
                        return;
                    }
                    let has_delta = match event.delta {
                        ScrollDelta::Lines(d) => d.y != 0.0,
                        ScrollDelta::Pixels(d) => d.y != px(0.),
                    };
                    if !has_delta {
                        return;
                    }
                    cx.stop_propagation();
                    entity.update(cx, |this, cx| {
                        this.handle_ctrl_scroll(event, cx);
                    });
                });
            },
        )
        .absolute()
        .inset_0();
        let theme_for_rows = theme;
        let list_entity_drag = cx.entity();
        let list_entity_ext_drag = cx.entity();
        let app_state_list_drag = self.app_state.clone();
        let app_state_list_ext_drag = self.app_state.clone();
        let scroll_top_entry = if is_grouped_grid {
            self.grouped_layout
                .first_entry_from(current_top)
                .unwrap_or(0)
        } else if view_mode == ViewMode::Grid {
            current_top * cols
        } else {
            current_top
        };

        let root = div()
            .flex()
            .flex_col()
            .size_full()
            .key_context("ListView")
            .track_focus(&self.focus_handle(cx))
            .on_action(cx.listener(|this, _: &SelectAll, _window, cx| {
                if !this.is_renaming() {
                    this.select_all(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ClearSelection, window, cx| {
                if this.is_renaming() {
                    this.cancel_rename(window, cx);
                    return;
                }
                this.clear_selection(cx);
            }))
            .on_action(cx.listener(|this, _: &OpenContextMenu, _window, cx| {
                if !this.is_renaming() {
                    this.open_context_menu_from_keyboard(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &SelectNext, _window, cx| {
                if !this.is_renaming() {
                    this.select_next(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &SelectPrevious, _window, cx| {
                if !this.is_renaming() {
                    this.select_previous(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &SelectFirst, _window, cx| {
                if !this.is_renaming() {
                    this.select_first(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &SelectLast, _window, cx| {
                if !this.is_renaming() {
                    this.select_last(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &PageUp, _window, cx| {
                if !this.is_renaming() {
                    this.select_page_up(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &PageDown, _window, cx| {
                if !this.is_renaming() {
                    this.select_page_down(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &OpenSelected, window, cx| {
                if this.is_renaming() {
                    this.commit_rename(window, cx);
                    return;
                }
                this.open_selected(cx);
            }))
            .on_action(cx.listener(|this, _: &GoUp, _window, cx| {
                if !this.is_renaming() {
                    this.go_up(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &GoBack, _window, cx| {
                if this.is_renaming() {
                    return;
                }
                this.app_state.update(cx, |state, cx| {
                    state.go_back();
                    cx.notify();
                });
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &GoForward, _window, cx| {
                if this.is_renaming() {
                    return;
                }
                this.app_state.update(cx, |state, cx| {
                    state.go_forward();
                    cx.notify();
                });
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleHidden, _window, cx| {
                if !this.is_renaming() {
                    this.on_toggle_hidden_click(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Refresh, _window, cx| {
                if this.is_renaming() {
                    return;
                }
                this.app_state.update(cx, |state, cx| {
                    state.reload_entries();
                    cx.notify();
                });
                cx.notify();
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                if this.is_renaming() {
                    return;
                }
                let modifiers = event.keystroke.modifiers;
                let shift = modifiers.shift;
                match event.keystroke.key.as_str() {
                    "down" if shift => this.shift_extend_selection("down", cx),
                    "up" if shift => this.shift_extend_selection("up", cx),
                    "left" if shift => this.shift_extend_selection("left", cx),
                    "right" if shift => this.shift_extend_selection("right", cx),
                    key @ ("home" | "end" | "pageup" | "pagedown")
                        if shift && !modifiers.secondary() =>
                    {
                        this.shift_extend_selection(key, cx)
                    }
                    "down" => this.select_next(cx),
                    "up" => this.select_previous(cx),
                    "left" => this.select_left(cx),
                    "right" => this.select_right(cx),
                    "home" => this.select_first(cx),
                    "end" => this.select_last(cx),
                    "pageup" => this.select_page_up(cx),
                    "pagedown" => this.select_page_down(cx),
                    "enter" => this.open_selected(cx),
                    "backspace" => this.go_up(cx),
                    "." => this.on_toggle_hidden_click(cx),
                    "h" if event.keystroke.modifiers.control => this.on_toggle_hidden_click(cx),
                    _ => {}
                }
            }))
            // Column Headers Bar (shown only in Details mode where Size/Modified columns exist)
            .when(view_mode == ViewMode::Details, |root| {
                root.child(
                    div()
                        .flex()
                        .flex_row()
                        .h(size::ROW)
                        .mx(size::ROW_INSET)
                        .pl(ROW_CONTENT_INSET + base_icon_size + space::S8)
                        .pr(ROW_CONTENT_INSET)
                        .gap(space::S8)
                        .items_center()
                        .border_b_1()
                        .border_color(theme.border)
                        .text_color(theme.text_muted)
                        .text_label()
                        // Name column header (with inline hidden-files toggle on the right so rows
                        // keep the full width instead of reserving an empty column)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(space::S8)
                                .child(
                                    div()
                                        .id("col-sort-name")
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .items_center()
                                        .cursor(CursorStyle::PointingHand)
                                        .text_color(color_lerp(
                                            theme.text_muted,
                                            theme.text,
                                            header_hovers[0],
                                        ))
                                        .on_hover(cx.listener(|this, hovered, _, cx| {
                                            this.hovered_header =
                                                if *hovered { Some(0) } else { None };
                                            cx.notify();
                                        }))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                this.on_sort_column_click(SortColumn::Name, cx)
                                            }),
                                        )
                                        .child(format!("Nome{}", sort_indicator(SortColumn::Name))),
                                )
                                .child(
                                    div()
                                        .id("col-toggle-hidden")
                                        .px(space::S4)
                                        .flex_none()
                                        .rounded(radius::PART)
                                        .cursor(CursorStyle::PointingHand)
                                        .bg(if show_hidden {
                                            theme.selection.into()
                                        } else {
                                            color_lerp(
                                                transparent_black(),
                                                theme.surface_raised,
                                                header_hovers[3],
                                            )
                                        })
                                        .text_color(if show_hidden {
                                            theme.text
                                        } else {
                                            color_lerp(
                                                theme.text_muted,
                                                theme.text,
                                                header_hovers[3],
                                            )
                                            .into()
                                        })
                                        .on_hover(cx.listener(|this, hovered, _, cx| {
                                            this.hovered_header =
                                                if *hovered { Some(3) } else { None };
                                            cx.notify();
                                        }))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|this, _, _, cx| {
                                                this.on_toggle_hidden_click(cx)
                                            }),
                                        )
                                        .child(if show_hidden {
                                            "Ocultos: Sim"
                                        } else {
                                            "Ocultos: Não"
                                        }),
                                ),
                        )
                        // Size column header
                        .child(
                            div()
                                .id("col-sort-size")
                                .debug_selector(|| {
                                    format!("col-sort-size{}", sort_indicator(SortColumn::Size))
                                })
                                .w(SIZE_COLUMN)
                                .flex()
                                .justify_end()
                                .items_center()
                                .cursor(CursorStyle::PointingHand)
                                .text_color(color_lerp(
                                    theme.text_muted,
                                    theme.text,
                                    header_hovers[1],
                                ))
                                .on_hover(cx.listener(|this, hovered, _, cx| {
                                    this.hovered_header = if *hovered { Some(1) } else { None };
                                    cx.notify();
                                }))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.on_sort_column_click(SortColumn::Size, cx)
                                    }),
                                )
                                .child(format!("Tamanho{}", sort_indicator(SortColumn::Size))),
                        )
                        // Modified column header
                        .child(
                            div()
                                .id("col-sort-date")
                                .w(DATE_COLUMN)
                                .flex()
                                .items_center()
                                .cursor(CursorStyle::PointingHand)
                                .text_color(color_lerp(
                                    theme.text_muted,
                                    theme.text,
                                    header_hovers[2],
                                ))
                                .on_hover(cx.listener(|this, hovered, _, cx| {
                                    this.hovered_header = if *hovered { Some(2) } else { None };
                                    cx.notify();
                                }))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.on_sort_column_click(SortColumn::Date, cx)
                                    }),
                                )
                                .child(format!("Modificado{}", sort_indicator(SortColumn::Date))),
                        ),
                )
            })
            // Row / Grid list + Scrollbar container
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .size_full()
                    .overflow_hidden()
                    .child(
                        div()
                            .id("list-drop-zone")
                            .debug_selector(|| "list-drop-zone".into())
                            .relative()
                            .rounded(radius::PANEL - SHEET_BORDER)
                            .flex_1()
                            .h_full()
                            .drag_over::<DragEntries>(move |style, dragged, window, cx| {
                                if list_entity_drag
                                    .read(cx)
                                    .is_pointer_over_dir(window.mouse_position(), cx)
                                {
                                    return style;
                                }
                                let state = app_state_list_drag.read(cx);
                                let dest = &state.current_location;
                                let op = resolve_drop_operation_for_drag(
                                    dragged,
                                    dest,
                                    window.modifiers(),
                                    &state.volume_mounts,
                                );
                                if validate_internal_drop_fast(dragged, dest, op).is_ok() {
                                    let theme = Theme::get(cx);
                                    style.border_1().border_color(theme.accent)
                                } else {
                                    style
                                }
                            })
                            .on_drop(cx.listener(|this, dragged: &DragEntries, window, cx| {
                                let dest = this.app_state.read(cx).current_location.clone();
                                this.handle_entries_drop(
                                    dragged,
                                    dest,
                                    window.modifiers(),
                                    false,
                                    cx,
                                );
                            }))
                            .drag_over::<ExternalPaths>(move |style, paths, window, cx| {
                                if list_entity_ext_drag
                                    .read(cx)
                                    .is_pointer_over_dir(window.mouse_position(), cx)
                                {
                                    return style;
                                }
                                let dest = &app_state_list_ext_drag.read(cx).current_location;
                                if validate_external_drop_fast(paths.paths(), dest).is_ok() {
                                    let theme = Theme::get(cx);
                                    style.border_1().border_color(theme.accent)
                                } else {
                                    style
                                }
                            })
                            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                                let dest = this.app_state.read(cx).current_location.clone();
                                this.handle_external_paths_drop(paths.paths(), dest, cx);
                            }))
                            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_list_mouse_down))
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(Self::on_list_right_click),
                            )
                            .on_mouse_move(cx.listener(Self::on_list_mouse_move))
                            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_list_mouse_up))
                            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_list_mouse_up))
                            .child(scroll_zoom_capture)
                            .child(if is_grouped_grid {
                                let view_entity = cx.entity();
                                list(
                                    self.grouped_list_state.clone(),
                                    move |row_ix, window, cx| {
                                        view_entity.update(cx, |this, cx| {
                                            let Some(row) =
                                                this.grouped_layout.rows.get(row_ix).cloned()
                                            else {
                                                return div().into_any_element();
                                            };
                                            match row {
                                                GroupedGridRow::Header { label, is_first } => {
                                                    if is_first {
                                                        div()
                                                            .w_full()
                                                            .h(GROUP_HEADER_FIRST_HEIGHT)
                                                            .px(GRID_PAD_X)
                                                            .pb(space::S4)
                                                            .flex()
                                                            .flex_col()
                                                            .justify_end()
                                                            .text_label()
                                                            .text_color(theme_for_rows.text_muted)
                                                            .child(label)
                                                            .into_any_element()
                                                    } else {
                                                        div()
                                                            .w_full()
                                                            .h(GROUP_HEADER_HEIGHT)
                                                            .pt(space::S8)
                                                            .px(GRID_PAD_X)
                                                            .flex()
                                                            .flex_col()
                                                            .gap(space::S4)
                                                            .child(
                                                                div()
                                                                    .w_full()
                                                                    .h(px(1.))
                                                                    .bg(theme_for_rows.border),
                                                            )
                                                            .child(
                                                                div()
                                                                    .text_label()
                                                                    .text_color(
                                                                        theme_for_rows.text_muted,
                                                                    )
                                                                    .child(label),
                                                            )
                                                            .into_any_element()
                                                    }
                                                }
                                                GroupedGridRow::Tiles { start, count } => {
                                                    let (tile_metas, selected_count): (
                                                        Vec<_>,
                                                        usize,
                                                    ) = {
                                                        let state = this.app_state.read(cx);
                                                        let sel = &state.selection;
                                                        let end = (start + count).min(entry_count);
                                                        let mut out =
                                                            Vec::with_capacity(end - start);
                                                        for ix in start..end {
                                                            if let Some(entry) =
                                                                entries_clone.get(ix)
                                                            {
                                                                let loc = entry_location(
                                                                    &current, entry,
                                                                );
                                                                let is_selected =
                                                                    sel.contains(&loc);
                                                                let is_focused = list_focused
                                                                    && focused_location.as_ref()
                                                                        == Some(&loc);
                                                                let is_cut = cut_sources
                                                                    .as_deref()
                                                                    .is_some_and(|s| {
                                                                        s.contains(&loc)
                                                                    });
                                                                out.push((
                                                                    ix,
                                                                    loc,
                                                                    is_selected,
                                                                    is_focused,
                                                                    is_cut,
                                                                ));
                                                            }
                                                        }
                                                        (out, sel.len())
                                                    };
                                                    let multi_drag =
                                                        (!has_active_drag && selected_count > 1)
                                                            .then(DragEntries::pending_selection);
                                                    let mut row_tiles =
                                                        Vec::with_capacity(tile_metas.len());
                                                    for (
                                                        ix,
                                                        loc,
                                                        is_selected,
                                                        is_focused_row,
                                                        is_cut,
                                                    ) in tile_metas
                                                    {
                                                        if let Some(entry) = entries_clone.get(ix) {
                                                            let is_dragged = has_active_drag
                                                                && this
                                                                    .dragging_locations
                                                                    .contains(&loc);
                                                            let vis = this.compute_item_visuals(
                                                                ix,
                                                                entry,
                                                                &loc,
                                                                is_selected,
                                                                is_focused_row,
                                                                is_cut,
                                                                is_dragged,
                                                                is_remote,
                                                                base_icon_size,
                                                                scroll_top_entry,
                                                                now,
                                                                reduced,
                                                                &theme_for_rows,
                                                                &icon_prefs_for_rows,
                                                                &icon_resolver,
                                                            );
                                                            let drag_entries = if has_active_drag {
                                                                None
                                                            } else if is_selected {
                                                                Some(
                                                                    multi_drag
                                                                        .clone()
                                                                        .unwrap_or_else(|| {
                                                                            Self::single_drag_entry(
                                                                                entry, &loc,
                                                                                vis.glyph,
                                                                            )
                                                                        }),
                                                                )
                                                            } else {
                                                                Some(Self::single_drag_entry(
                                                                    entry, &loc, vis.glyph,
                                                                ))
                                                            };
                                                            let thumbnail = this.entry_thumbnail(
                                                                entry,
                                                                &loc,
                                                                is_remote,
                                                                ViewMode::Grid,
                                                                cx,
                                                            );
                                                            let folder_preview = this
                                                                .folder_preview(
                                                                    entry,
                                                                    &loc,
                                                                    is_remote,
                                                                    show_hidden,
                                                                    theme_for_rows.is_dark(),
                                                                    cx,
                                                                );
                                                            row_tiles.push(this.render_grid_tile(
                                                                ix,
                                                                entry,
                                                                loc,
                                                                is_selected,
                                                                drag_entries,
                                                                vis,
                                                                thumbnail,
                                                                folder_preview,
                                                                grid_metrics,
                                                                &theme_for_rows,
                                                                &row_fonts,
                                                                window,
                                                                cx,
                                                            ));
                                                        }
                                                    }
                                                    this.flush_icon_probes(cx);
                                                    this.flush_thumbnails(window, cx);
                                                    if !this.requested_frame_in_render
                                                        && request_frame_if_active(
                                                            this.motion.has_active(now, reduced),
                                                            window,
                                                        )
                                                    {
                                                        this.requested_frame_in_render = true;
                                                        this.animation_frame_requests += 1;
                                                        this.last_frame_requested_view =
                                                            Some(window.current_view());
                                                    }
                                                    div()
                                                        .flex()
                                                        .flex_row()
                                                        .items_start()
                                                        .w_full()
                                                        .h(grid_metrics.row_height)
                                                        .px(GRID_PAD_X)
                                                        .py(GRID_GAP / 2.0)
                                                        .gap(GRID_GAP)
                                                        .children(row_tiles)
                                                        .into_any_element()
                                                }
                                            }
                                        })
                                    },
                                )
                                .size_full()
                                .into_any_element()
                            } else {
                                // The list renders one row just to measure it, which queues that
                                // row's thumbnails first, so it has to be a row on screen. A mode
                                // change scrolled after `current_top` was read.
                                let measured_row = uniform_list_scroll_metrics(
                                    &self.scroll_handle,
                                    self.row_height,
                                    list_item_count,
                                    scroll_metrics.visible_items,
                                )
                                .current_top;
                                uniform_list(
                                    "directory_entries",
                                    list_item_count,
                                    cx.processor(
                                        move |this: &mut ListView,
                                              range: std::ops::Range<usize>,
                                              window,
                                              cx| {
                                            let mut items: Vec<gpui::AnyElement> =
                                                Vec::with_capacity(range.len());
                                            let (visible_rows, selected_count): (Vec<_>, usize) = {
                                                let state = this.app_state.read(cx);
                                                let sel = &state.selection;
                                                let rows = match view_mode {
                                                    ViewMode::Details | ViewMode::CompactList => {
                                                        range
                                                            .clone()
                                                            .filter_map(|ix| {
                                                                entries_clone.get(ix).map(|entry| {
                                                                    let loc = entry_location(
                                                                        &current, entry,
                                                                    );
                                                                    let is_selected =
                                                                        sel.contains(&loc);
                                                                    let is_focused = list_focused
                                                                        && focused_location
                                                                            .as_ref()
                                                                            == Some(&loc);
                                                                    let is_cut = cut_sources
                                                                        .as_deref()
                                                                        .is_some_and(|s| {
                                                                            s.contains(&loc)
                                                                        });
                                                                    (
                                                                        ix,
                                                                        loc,
                                                                        is_selected,
                                                                        is_focused,
                                                                        is_cut,
                                                                    )
                                                                })
                                                            })
                                                            .collect()
                                                    }
                                                    ViewMode::Grid => {
                                                        let mut out =
                                                            Vec::with_capacity(range.len() * cols);
                                                        for row_ix in range.clone() {
                                                            let start = row_ix * cols;
                                                            let end =
                                                                (start + cols).min(entry_count);
                                                            for ix in start..end {
                                                                if let Some(entry) =
                                                                    entries_clone.get(ix)
                                                                {
                                                                    let loc = entry_location(
                                                                        &current, entry,
                                                                    );
                                                                    let is_selected =
                                                                        sel.contains(&loc);
                                                                    let is_focused = list_focused
                                                                        && focused_location
                                                                            .as_ref()
                                                                            == Some(&loc);
                                                                    let is_cut = cut_sources
                                                                        .as_deref()
                                                                        .is_some_and(|s| {
                                                                            s.contains(&loc)
                                                                        });
                                                                    out.push((
                                                                        ix,
                                                                        loc,
                                                                        is_selected,
                                                                        is_focused,
                                                                        is_cut,
                                                                    ));
                                                                }
                                                            }
                                                        }
                                                        out
                                                    }
                                                };
                                                (rows, sel.len())
                                            };

                                            let multi_drag = (!has_active_drag && selected_count > 1)
                                                .then(DragEntries::pending_selection);

                                            match view_mode {
                                                ViewMode::Details | ViewMode::CompactList => {
                                                    for (
                                                        ix,
                                                        loc,
                                                        is_selected,
                                                        is_focused_row,
                                                        is_cut,
                                                    ) in visible_rows
                                                    {
                                                        if let Some(entry) = entries_clone.get(ix) {
                                                            let is_dragged = has_active_drag
                                                                && this
                                                                    .dragging_locations
                                                                    .contains(&loc);
                                                            let vis = this.compute_item_visuals(
                                                                ix,
                                                                entry,
                                                                &loc,
                                                                is_selected,
                                                                is_focused_row,
                                                                is_cut,
                                                                is_dragged,
                                                                is_remote,
                                                                base_icon_size,
                                                                scroll_top_entry,
                                                                now,
                                                                reduced,
                                                                &theme_for_rows,
                                                                &icon_prefs_for_rows,
                                                                &icon_resolver,
                                                            );
                                                            let drag_entries = if has_active_drag {
                                                                None
                                                            } else if is_selected {
                                                                Some(
                                                                    multi_drag
                                                                        .clone()
                                                                        .unwrap_or_else(|| {
                                                                            Self::single_drag_entry(
                                                                                entry, &loc,
                                                                                vis.glyph,
                                                                            )
                                                                        }),
                                                                )
                                                            } else {
                                                                Some(Self::single_drag_entry(
                                                                    entry, &loc, vis.glyph,
                                                                ))
                                                            };
                                                            let thumbnail = this.entry_thumbnail(
                                                                entry, &loc, is_remote, view_mode,
                                                                cx,
                                                            );
                                                            if view_mode == ViewMode::Details {
                                                                items.push(
                                                                    this.render_details_row(
                                                                        ix,
                                                                        entry,
                                                                        loc,
                                                                        is_selected,
                                                                        drag_entries,
                                                                        vis,
                                                                        thumbnail,
                                                                        base_icon_size,
                                                                        &theme_for_rows,
                                                                        &row_fonts,
                                                                        cx,
                                                                    ),
                                                                );
                                                            } else {
                                                                items.push(
                                                                    this.render_compact_row(
                                                                        ix,
                                                                        entry,
                                                                        loc,
                                                                        drag_entries,
                                                                        vis,
                                                                        thumbnail,
                                                                        base_icon_size,
                                                                        &theme_for_rows,
                                                                        cx,
                                                                    ),
                                                                );
                                                            }
                                                        }
                                                    }
                                                }
                                                ViewMode::Grid => {
                                                    let mut meta_iter = visible_rows.into_iter();
                                                    for row_ix in range {
                                                        let start = row_ix * cols;
                                                        let end = (start + cols).min(entry_count);
                                                        let count = end.saturating_sub(start);
                                                        let mut row_tiles =
                                                            Vec::with_capacity(count);
                                                        for _ in 0..count {
                                                            if let Some((
                                                                ix,
                                                                loc,
                                                                is_selected,
                                                                is_focused_row,
                                                                is_cut,
                                                            )) = meta_iter.next()
                                                            {
                                                                if let Some(entry) =
                                                                    entries_clone.get(ix)
                                                                {
                                                                    let is_dragged = has_active_drag
                                                                        && this
                                                                            .dragging_locations
                                                                            .contains(&loc);
                                                                    let vis = this
                                                                        .compute_item_visuals(
                                                                            ix,
                                                                            entry,
                                                                            &loc,
                                                                            is_selected,
                                                                            is_focused_row,
                                                                            is_cut,
                                                                            is_dragged,
                                                                            is_remote,
                                                                            base_icon_size,
                                                                            scroll_top_entry,
                                                                            now,
                                                                            reduced,
                                                                            &theme_for_rows,
                                                                            &icon_prefs_for_rows,
                                                                            &icon_resolver,
                                                                        );
                                                                    let drag_entries =
                                                                        if has_active_drag {
                                                                            None
                                                                        } else if is_selected {
                                                                            Some(
                                                                                multi_drag
                                                                                    .clone()
                                                                                    .unwrap_or_else(
                                                                                        || {
                                                                                            Self::single_drag_entry(
                                                                                                entry,
                                                                                                &loc,
                                                                                                vis.glyph,
                                                                                            )
                                                                                        },
                                                                                    ),
                                                                            )
                                                                        } else {
                                                                            Some(
                                                                                Self::single_drag_entry(
                                                                                    entry,
                                                                                    &loc,
                                                                                    vis.glyph,
                                                                                ),
                                                                            )
                                                                        };
                                                                    let thumbnail = this
                                                                        .entry_thumbnail(
                                                                            entry,
                                                                            &loc,
                                                                            is_remote,
                                                                            ViewMode::Grid,
                                                                            cx,
                                                                        );
                                                                    let folder_preview = this
                                                                        .folder_preview(
                                                                            entry,
                                                                            &loc,
                                                                            is_remote,
                                                                            show_hidden,
                                                                            theme_for_rows
                                                                                .is_dark(),
                                                                            cx,
                                                                        );
                                                                    row_tiles.push(
                                                                        this.render_grid_tile(
                                                                            ix,
                                                                            entry,
                                                                            loc,
                                                                            is_selected,
                                                                            drag_entries,
                                                                            vis,
                                                                            thumbnail,
                                                                            folder_preview,
                                                                            grid_metrics,
                                                                            &theme_for_rows,
                                                                            &row_fonts,
                                                                            window,
                                                                            cx,
                                                                        ),
                                                                    );
                                                                }
                                                            }
                                                        }
                                                        items.push(
                                                            div()
                                                                .flex()
                                                                .flex_row()
                                                                .items_start()
                                                                .w_full()
                                                                .h(grid_metrics.row_height)
                                                                .px(GRID_PAD_X)
                                                                .py(GRID_GAP / 2.0)
                                                                .gap(GRID_GAP)
                                                                .children(row_tiles)
                                                                .into_any_element(),
                                                        );
                                                    }
                                                }
                                            }
                                            this.flush_icon_probes(cx);
                                            this.flush_thumbnails(window, cx);
                                            if !this.requested_frame_in_render
                                                && request_frame_if_active(
                                                    this.motion.has_active(now, reduced),
                                                    window,
                                                )
                                            {
                                                this.requested_frame_in_render = true;
                                                this.animation_frame_requests += 1;
                                                this.last_frame_requested_view =
                                                    Some(window.current_view());
                                            }
                                            items
                                        },
                                    ),
                                )
                                .with_width_from_item(Some(measured_row))
                                .track_scroll(self.scroll_handle.clone())
                                .when(view_mode != ViewMode::Grid, |rows| {
                                    rows.px(size::ROW_INSET)
                                })
                                .size_full()
                                .into_any_element()
                            })
                            .children(exiting_elements)
                            .when(show_empty_state, |container| {
                                container.child(
                                    div()
                                        .id("list-empty-state")
                                        .absolute()
                                        .top_0()
                                        .left_0()
                                        .size_full()
                                        .flex()
                                        .flex_col()
                                        .items_center()
                                        .justify_center()
                                        .gap(space::S8)
                                        .child(animated_icon_sized(
                                            IconName::Folder,
                                            IconMotion::Rest,
                                            size::ICON * 2.0,
                                            theme.text_muted,
                                        ))
                                        .child(
                                            div()
                                                .text_body()
                                                .text_color(theme.text_muted)
                                                .child("Esta pasta está vazia."),
                                        )
                                        .child(
                                            div()
                                                .text_label()
                                                .text_color(theme.text_muted)
                                                .child("Arraste arquivos para cá ou clique com o botão direito para mais opções."),
                                        ),
                                )
                            })
                            .when_some(
                                self.rubber_band.as_ref().filter(|rb| rb.is_drag()),
                                |container, rb| {
                                    let list_bounds = if is_grouped_grid {
                                        self.grouped_list_state.viewport_bounds()
                                    } else {
                                        self.scroll_handle.0.borrow().base_handle.bounds()
                                    };
                                    let (left, top, right, bottom) = rb.rect();
                                    // Off the edges, so its corners stay inside the sheet's.
                                    let edge = space::S4;
                                    let rel_left = (left - list_bounds.left()).max(edge);
                                    let rel_top = (top - list_bounds.top()).max(edge);
                                    let rel_right = (right - list_bounds.left())
                                        .min(list_bounds.size.width - edge);
                                    let rel_bottom = (bottom - list_bounds.top())
                                        .min(list_bounds.size.height - edge);
                                    let w = (rel_right - rel_left).max(px(0.));
                                    let h = (rel_bottom - rel_top).max(px(0.));
                                    let mut fill = theme.accent;
                                    fill.a = 0.16;
                                    container.child(
                                        div()
                                            .absolute()
                                            .left(rel_left)
                                            .top(rel_top)
                                            .w(w)
                                            .h(h)
                                            .border_1()
                                            .border_color(theme.accent)
                                            .bg(fill)
                                            .rounded(px(2.)),
                                    )
                                },
                            ),
                    )
                    .child(sheet_scrollbar_lane().child(if is_grouped_grid {
                        variable_list_scrollbar(
                            self.grouped_list_state.clone(),
                            Rc::clone(&self.scrollbar_drag),
                            Arc::clone(&self.grouped_layout.row_tops),
                            fallback_visible,
                            SCROLLBAR_WIDTH,
                            &theme,
                        )
                        .into_any_element()
                    } else {
                        uniform_list_scrollbar(
                            self.scroll_handle.clone(),
                            Rc::clone(&self.scrollbar_drag),
                            self.row_height,
                            list_item_count,
                            fallback_visible,
                            SCROLLBAR_WIDTH,
                            &theme,
                        )
                        .into_any_element()
                    })),
            );

        self.prune_list_motion(now, reduced);
        let animating = self.has_active_list_motion(now, reduced);
        self.requested_frame_in_render = request_frame_if_active(animating, window);
        if self.requested_frame_in_render {
            self.animation_frame_requests += 1;
            self.last_frame_requested_view = Some(window.current_view());
        }
        root
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use gpui::TestAppContext;

    use super::*;

    /// The window handles a pointer event before it draws, so both may come after a new listing
    /// that is not on screen yet.
    #[gpui::test]
    fn a_rubber_band_selects_nothing_in_rows_not_drawn_yet(cx: &mut TestAppContext) {
        let root = std::env::temp_dir().join(format!("kwati_rubber_band_{}", std::process::id()));
        type Change = fn(&mut AppState, &Path);
        let deletion: Change = |state, root| {
            fs::remove_file(root.join("a.txt")).unwrap();
            state.reload_entries();
        };
        let navigation: Change =
            |state, root| state.navigate_to(Location::Local(root.join("folder")));

        for (change, expected) in [(deletion, vec!["b.txt", "d.txt"]), (navigation, vec![])] {
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(root.join("folder")).unwrap();
            for name in ["a.txt", "b.txt", "c.txt", "d.txt"] {
                fs::write(root.join(name), "").unwrap();
                fs::write(root.join("folder").join(name), "").unwrap();
            }
            let (list, cx) = cx.add_window_view(|_, cx| {
                let state = cx.new(|_| {
                    let mut state = AppState::new(Location::Local(root.clone()));
                    state.reload_entries();
                    state.select_indices(1..=2, None);
                    state
                });
                ListView::new(state, cx)
            });
            let (bounds, row_height) = list.read_with(cx, |list, _| {
                let bounds = list.scroll_handle.0.borrow().base_handle.bounds();
                (bounds, list.row_height)
            });
            let middle_of = |row: f32| {
                let y = bounds.top() + row_height * (row + 0.5);
                point(bounds.center().x, y)
            };
            let modifiers = Modifiers::secondary_key();
            cx.simulate_mouse_down(middle_of(6.), MouseButton::Left, modifiers);
            cx.simulate_mouse_move(middle_of(4.), MouseButton::Left, modifiers);

            cx.update(|window, cx| {
                list.update(cx, |list, cx| {
                    list.app_state.update(cx, |state, _| change(state, &root));
                    let to_row_3 = MouseMoveEvent {
                        position: middle_of(3.),
                        pressed_button: Some(MouseButton::Left),
                        modifiers,
                    };
                    list.on_list_mouse_move(&to_row_3, window, cx);
                    list.on_list_mouse_up(&MouseUpEvent::default(), window, cx);
                })
            });
            cx.run_until_parked();
            let mut selected: Vec<_> = list.read_with(cx, |list, cx| {
                let selection = &list.app_state.read(cx).selection;
                let names = selection.iter().filter_map(|loc| loc.path().file_name());
                names
                    .map(|name| name.to_string_lossy().into_owned())
                    .collect()
            });
            selected.sort();
            assert_eq!(selected, expected);
        }

        let _ = fs::remove_dir_all(&root);
    }

    fn list_of_two_folders_and_two_files<'a>(
        root: &Path,
        view_mode: ViewMode,
        group_items: bool,
        cx: &'a mut TestAppContext,
    ) -> (Entity<ListView>, &'a mut gpui::VisualTestContext) {
        let _ = fs::remove_dir_all(root);
        for folder in ["folder_a", "folder_b"] {
            fs::create_dir_all(root.join(folder)).unwrap();
        }
        for file in ["m.txt", "n.txt"] {
            fs::write(root.join(file), "").unwrap();
        }
        let root = root.to_path_buf();
        cx.add_window_view(|_, cx| {
            let state = cx.new(|_| {
                let mut state = AppState::new(Location::Local(root));
                // Rows that slide to their new place would not be under the pointer yet.
                state.settings.motion_preference = kwati_core::MotionPreference::Reduced;
                state.set_view_mode(view_mode);
                state.set_group_items(group_items);
                state.reload_entries();
                state
            });
            ListView::new(state, cx)
        })
    }

    fn point_on(list: &ListView, location: &Location, cx: &gpui::App) -> Point<Pixels> {
        let state = list.app_state.read(cx);
        let ix = state.entry_index_of(location.path());
        assert!(ix.is_some());
        let (count, grouped) = (state.entries.len(), state.is_grouped_grid());
        (0..200)
            .flat_map(|y| (0..200).map(move |x| point(px(x as f32 * 10.), px(y as f32 * 10.))))
            .find(|at| list.entry_index_at(*at, count, state.view_mode, grouped) == ix)
            .expect("the entry is on screen")
    }

    /// GPUI keeps the press of a row under its element id: with an id taken from the position,
    /// the drag would take, and the drop would move, another file.
    #[gpui::test]
    fn a_drag_takes_the_pressed_entry_after_the_listing_moved_it(cx: &mut TestAppContext) {
        let root = std::env::temp_dir().join(format!("kwati_row_id_drag_{}", std::process::id()));
        type Change = fn(&mut AppState, &Path);
        let changes: [(&str, Change); 3] = [
            ("insert", |state, root| {
                fs::create_dir(root.join("folder_0")).unwrap();
                state.reload_entries();
            }),
            ("delete", |state, root| {
                fs::remove_dir(root.join("folder_a")).unwrap();
                state.reload_entries();
            }),
            ("sort", |state, _| {
                state.set_sort(SortColumn::Name, SortDirection::Descending)
            }),
        ];
        for (view_mode, group_items) in [
            (ViewMode::Details, false),
            (ViewMode::CompactList, false),
            (ViewMode::Grid, false),
            (ViewMode::Grid, true),
        ] {
            for (change_name, change) in changes {
                for name in ["folder_b", "n.txt"] {
                    let (list, cx) =
                        list_of_two_folders_and_two_files(&root, view_mode, group_items, cx);
                    let pressed = Location::Local(root.join(name));
                    let index = |list: &ListView, cx: &gpui::App| {
                        let state = list.app_state.read(cx);
                        state.entry_index_of(pressed.path())
                    };
                    let (at, index_before) = list.read_with(cx, |list, cx| {
                        (point_on(list, &pressed, cx), index(list, cx))
                    });

                    cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
                    list.update(cx, |list, cx| {
                        list.app_state.update(cx, |state, _| change(state, &root));
                        cx.notify();
                    });
                    cx.run_until_parked();
                    cx.simulate_mouse_move(
                        point(at.x + px(12.), at.y),
                        MouseButton::Left,
                        Modifiers::none(),
                    );

                    let case = format!("{view_mode:?}, grouped {group_items}, {change_name}");
                    list.read_with(cx, |list, cx| {
                        assert_ne!(index(list, cx), index_before, "{case}: {name} did not move");
                        let dragged: Vec<_> = list.dragging_locations.iter().collect();
                        assert_eq!(dragged, [&pressed], "{case}");
                    });
                    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
                }
            }
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[gpui::test]
    fn a_release_does_not_click_the_entry_that_came_under_the_pointer(cx: &mut TestAppContext) {
        let root = std::env::temp_dir().join(format!("kwati_row_id_click_{}", std::process::id()));
        let (list, cx) = list_of_two_folders_and_two_files(&root, ViewMode::Details, false, cx);
        let pressed = Location::Local(root.join("m.txt"));
        let at = list.read_with(cx, |list, cx| point_on(list, &pressed, cx));
        list.update(cx, |list, cx| {
            list.app_state
                .update(cx, |state, _| state.select_indices(2..=3, None));
            cx.notify();
        });

        cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
        fs::remove_dir(root.join("folder_a")).unwrap();
        list.update(cx, |list, cx| {
            list.app_state.update(cx, |state, _| state.reload_entries());
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());

        list.read_with(cx, |list, cx| {
            let under_pointer = Location::Local(root.join("n.txt"));
            assert_eq!(point_on(list, &under_pointer, cx).y, at.y);
            assert_eq!(list.app_state.read(cx).selection.len(), 2);
        });

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn entries_with_the_same_name_have_different_element_ids() {
        let remote = |profile: &str| Location::Remote {
            profile_id: profile.into(),
            path: "/srv/a.txt".into(),
        };
        let locations = [
            Location::Local("/srv/a.txt".into()),
            remote("one"),
            remote("two"),
        ];
        let ids: HashSet<gpui::ElementId> = locations
            .iter()
            .map(|location| entry_element_id(location).into())
            .collect();
        assert_eq!(ids.len(), locations.len());
    }

    #[cfg(unix)]
    #[test]
    fn names_that_look_the_same_but_differ_in_bytes_have_different_element_ids() {
        use std::os::unix::ffi::OsStringExt;

        let entry = |byte| {
            let name = std::ffi::OsString::from_vec(vec![b'a', byte]);
            let path = Path::new("/srv").join(&name);
            Entry::new(name, path, false)
        };
        let (first, second) = (entry(0xfe), entry(0xff));
        assert_eq!(first.display_name(), second.display_name());
        assert_ne!(
            entry_element_id(&Location::from(&first)),
            entry_element_id(&Location::from(&second))
        );
    }

    #[test]
    fn a_probe_that_ends_after_a_later_one_does_not_bring_back_the_old_icon() {
        let entry = Entry::new("repo".into(), "/repo".into(), true);
        let location = Location::from(&entry);
        let probe = |frame| IconProbe {
            location: location.clone(),
            stamp: RowStamp::of(&entry),
            frame,
            base: IconName::Folder,
        };
        let mut cache = RowCache::default();
        cache.row(&location, &entry);

        assert!(cache.set_icon(&probe(2), IconName::Folder));
        assert!(!cache.set_icon(&probe(1), IconName::FolderProjects));
        assert_eq!(cache.rows[&location].icon, Some(IconName::Folder));
    }

    #[test]
    fn a_probe_of_a_folder_is_not_shown_for_the_file_that_replaced_it() {
        let folder = Entry::new("repo".into(), "/repo".into(), true);
        let file = Entry::new("repo".into(), "/repo".into(), false);
        let location = Location::from(&folder);
        let mut cache = RowCache::default();
        cache.row(&location, &folder);
        let probe = IconProbe {
            location: location.clone(),
            stamp: RowStamp::of(&folder),
            frame: 1,
            base: IconName::Folder,
        };

        cache.row(&location, &file);
        assert!(!cache.set_icon(&probe, IconName::FolderProjects));
        assert_eq!(cache.rows[&location].icon, None);
    }

    #[test]
    fn only_the_value_a_column_sorts_by_moves_an_entry() {
        let entry = Entry::new("a.txt".into(), "/a.txt".into(), false);
        let time = Some(SystemTime::UNIX_EPOCH);
        type Change = fn(&mut Entry, Option<SystemTime>);
        let changes: [(Option<SortColumn>, Change); 5] = [
            (Some(SortColumn::Size), |entry, _| entry.size = Some(1)),
            (Some(SortColumn::Date), |entry, time| entry.modified = time),
            (Some(SortColumn::Created), |entry, time| {
                entry.created = time
            }),
            (Some(SortColumn::Accessed), |entry, time| {
                entry.accessed = time
            }),
            // Folders have their own place in every order.
            (None, |entry, _| entry.is_dir = true),
        ];
        for (sorted_by, change) in changes {
            let mut changed = entry.clone();
            change(&mut changed, time);
            for column in [
                SortColumn::Name,
                SortColumn::Size,
                SortColumn::Date,
                SortColumn::Created,
                SortColumn::Accessed,
                SortColumn::Type,
            ] {
                let moves = sorted_by.is_none_or(|sorted_by| sorted_by == column);
                assert_eq!(
                    sorts_the_same(&entry, &changed, column),
                    !moves,
                    "{column:?}"
                );
            }
        }
    }

    /// Shows a list on its own, in a window of 1000 x 700 px and with full motion.
    fn show_list(
        cx: &mut TestAppContext,
        set_up: impl FnOnce(&mut AppState),
    ) -> (Entity<ListView>, &mut gpui::VisualTestContext) {
        let (list, cx) = cx.add_window_view(|_, cx| {
            let state = cx.new(|_| {
                let mut state = AppState::new(Location::Local("/nowhere".into()));
                state.settings.motion_preference = kwati_core::MotionPreference::Full;
                set_up(&mut state);
                state
            });
            ListView::new(state, cx)
        });
        cx.simulate_resize(gpui::size(px(1000.), px(700.)));
        cx.run_until_parked();
        // The columns of a grid follow the width of the frame before.
        list.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        (list, cx)
    }

    fn change(
        list: &Entity<ListView>,
        cx: &mut gpui::VisualTestContext,
        change: impl FnOnce(&mut AppState),
    ) {
        list.update(cx, |list, cx| {
            list.app_state.update(cx, |state, cx| {
                change(state);
                cx.notify();
            })
        });
        cx.run_until_parked();
    }

    /// Pictures of a large zoom take more memory, so a folder opened after zooming out again must
    /// not ask for them.
    #[gpui::test]
    fn a_folder_opened_after_zooming_out_gets_small_pictures(cx: &mut TestAppContext) {
        let root = std::env::temp_dir().join(format!("kwati_zoomed_out_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("folder")).unwrap();
        let (list, cx) = show_list(cx, |state| {
            state.settings.view_mode = ViewMode::Grid;
            state.settings.grid_icon_size = 48;
            state.navigate_to(Location::Local(root.clone()));
        });
        let sizes = |cx: &mut gpui::VisualTestContext| {
            list.read_with(cx, |list, _| {
                (list.thumbnails.max_px(), list.folder_previews.width_px())
            })
        };
        let small = sizes(cx);
        change(&list, cx, |state| state.settings.grid_icon_size = 128);
        let large = sizes(cx);
        assert!(large.0 > small.0 && large.1 > small.1);
        change(&list, cx, |state| state.settings.grid_icon_size = 48);
        assert_eq!(sizes(cx), large, "the pictures on screen stay as they are");

        change(&list, cx, |state| {
            state.navigate_to(Location::Local(root.join("folder")));
        });
        assert_eq!(sizes(cx), small);

        let _ = fs::remove_dir_all(&root);
    }

    #[gpui::test]
    fn sorting_does_not_play_the_entrance_of_a_folder_again(cx: &mut TestAppContext) {
        let root = std::env::temp_dir().join(format!("kwati_sort_entrance_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("folder")).unwrap();
        for name in ["a.txt", "b.txt"] {
            fs::write(root.join("folder").join(name), "").unwrap();
        }
        let folder = Location::Local(root.join("folder"));
        for reduced in [false, true] {
            let (list, cx) = show_list(cx, |state| {
                if reduced {
                    state.settings.motion_preference = kwati_core::MotionPreference::Reduced;
                }
                state.navigate_to(Location::Local(root.clone()));
            });
            let entrance = |cx: &mut gpui::VisualTestContext| {
                list.read_with(cx, |list, _| list.nav_anim.map(|(start, _)| start))
            };
            let sliding = |cx: &mut gpui::VisualTestContext| {
                list.read_with(cx, |list, _| list.reorder_offsets.len())
            };
            change(&list, cx, |state| state.navigate_to(folder.clone()));
            let opened = entrance(cx);
            assert_eq!(opened.is_some(), !reduced);

            change(&list, cx, |state| {
                state.set_current_sort(SortColumn::Name, SortDirection::Descending)
            });
            assert!(entrance(cx).is_none_or(|start| Some(start) == opened));
            assert_eq!(sliding(cx), if reduced { 0 } else { 2 });

            // Opening the folder that is already shown is an entrance of its own.
            change(&list, cx, |state| state.navigate_to(folder.clone()));
            assert_eq!(entrance(cx).is_some(), !reduced);
            assert!(reduced || entrance(cx) != opened);
            assert_eq!(sliding(cx), 0);
        }

        let _ = fs::remove_dir_all(&root);
    }

    /// The rows of the previous view had other heights, so no tile has a place to slide from.
    #[gpui::test]
    fn nothing_slides_when_the_view_changes(cx: &mut TestAppContext) {
        let list_as = |view_mode, is_grouped| {
            move |state: &mut AppState| {
                state.set_group_items(is_grouped);
                state.set_view_mode(view_mode);
            }
        };
        let grid = list_as(ViewMode::Grid, false);
        let grouped_grid = list_as(ViewMode::Grid, true);
        let details = list_as(ViewMode::Details, true);
        for (case, before, after) in [
            ("grouped", grid, grouped_grid),
            ("ungrouped", grouped_grid, grid),
            ("from details", details, grouped_grid),
            ("to details", grouped_grid, details),
        ] {
            // A folder comes first, or under its letter in a grouped grid, so the order changes.
            let (list, cx) = show_list(cx, |state| {
                let file = |name: String| {
                    let path = Path::new("/nowhere").join(&name);
                    Entry::new(name.into(), path, false)
                };
                let folder = Entry::new("z".into(), "/nowhere/z".into(), true);
                let files = ('a'..='y').map(|letter| file(format!("{letter}.txt")));
                state.set_entries(std::iter::once(folder).chain(files).collect());
                before(state);
            });
            let first = |cx: &mut gpui::VisualTestContext| {
                list.read_with(cx, |list, _| list.drawn_listing.entries[0].display_name())
            };
            let first_before = first(cx);
            change(&list, cx, after);
            assert_ne!(first(cx), first_before, "{case}");
            list.read_with(cx, |list, _| {
                assert!(list.reorder_offsets.is_empty(), "{case}");
            });
        }
    }

    /// The screen starts in the middle of the list, where as many rows are titles as are tiles.
    #[gpui::test]
    fn tiles_of_a_grouped_grid_slide_from_where_they_were(cx: &mut TestAppContext) {
        let files = |names: &[String]| -> Vec<Entry> {
            let mut names = names.to_vec();
            names.sort();
            names
                .iter()
                .map(|name| Entry::new(name.into(), Path::new("/nowhere").join(name), false))
                .collect()
        };
        let letters: Vec<_> = ('a'..='z').map(|letter| format!("{letter}.txt")).collect();
        let without_o: Vec<_> = letters.iter().filter(|n| *n != "o.txt").cloned().collect();
        let more = |letter: char| {
            let new = (0..30).map(|i| format!("{letter}{i:02}.txt"));
            letters.iter().cloned().chain(new).collect::<Vec<_>>()
        };
        let until_n = letters[..14].to_vec();

        type Change = Box<dyn FnOnce(&mut AppState)>;
        let list_them = |names: &[String]| -> Change {
            let entries = files(names);
            Box::new(move |state| state.set_entries(entries))
        };
        let reverse: Change =
            Box::new(|state| state.set_current_sort(SortColumn::Name, SortDirection::Descending));
        let cases = [
            ("a file on screen leaves", list_them(&without_o), true),
            ("files arrive on screen", list_them(&more('o')), true),
            (
                "files arrive above the screen",
                list_them(&more('b')),
                false,
            ),
            (
                "the end of the list comes closer",
                list_them(&until_n),
                true,
            ),
            ("the order is reversed", reverse, true),
        ];
        for (case, new_listing, moves_tiles) in cases {
            let (list, cx) = show_list(cx, |state| {
                state.settings.group_items = true;
                state.settings.view_mode = ViewMode::Grid;
                state.group_items = true;
                state.view_mode = ViewMode::Grid;
                state.set_entries(files(&letters));
            });
            let heights = |cx: &mut gpui::VisualTestContext| -> HashMap<Location, f32> {
                list.read_with(cx, |list, cx| {
                    let entries = list.app_state.read(cx).entries.iter().enumerate();
                    entries
                        .map(|(ix, e)| (e.into(), list.grouped_row_y(ix).unwrap() / px(1.)))
                        .collect()
                })
            };
            list.update(cx, |list, cx| {
                list.grouped_list_state.scroll_to(ListOffset {
                    item_ix: 26,
                    offset_in_item: px(0.),
                });
                cx.notify();
            });
            cx.run_until_parked();
            let before = heights(cx);
            let n = Location::Local("/nowhere/n.txt".into());
            assert!((0. ..200.).contains(&before[&n]), "{}", before[&n]);

            change(&list, cx, new_listing);

            let after = heights(cx);
            let (slides, screen) = list.read_with(cx, |list, _| {
                let slides: HashMap<_, _> = list
                    .reorder_offsets
                    .iter()
                    .map(|(location, slide)| (location.clone(), slide.from_delta_px))
                    .collect();
                let screen = list.grouped_list_state.viewport_bounds().size.height;
                (slides, screen / px(1.))
            });
            let on_screen = after.iter().filter(|(location, y)| {
                before.contains_key(location) && (0. ..screen).contains(*y)
            });
            let mut moved = 0;
            for (location, y) in on_screen {
                let expected = before[location] - y;
                let slide = slides.get(location).copied().unwrap_or(0.);
                assert!(
                    (slide - expected).abs() < 1.,
                    "{case}: {location:?} slides {slide} px instead of {expected} px"
                );
                moved += usize::from(expected.abs() >= 1.);
            }
            assert_eq!(moved > 0, moves_tiles, "{case}: {moved} tiles moved");
        }
    }
}
