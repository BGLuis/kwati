//! Operation dialogs view (#17, #19, #35, #48).
//!
//! Provides modals and inline prompts for rename, new folder, trash confirmation,
//! permanent delete warnings, conflict resolution, and open-with selection.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use futures::StreamExt;
use gpui::{
    div, font, list, prelude::*, px, transparent_black, AnyElement, App, Context, Entity,
    FocusHandle, KeyDownEvent, LineFragment, ListAlignment, ListState, MouseButton, Pixels,
    Subscription, Task, Window,
};
use kwati_core::{
    suggested_archive_name, AlreadyIn, ArchiveFormat, Backend, Confirmed, ConflictPolicy,
    ExecutableOpenPolicy, Location, TrashItem,
};

use crate::actions::archive::{start_compress, start_extract};

use crate::actions::open_with::{
    all_applications_for_picker, clear_default_application, create_custom_desktop_entry,
    disambiguate_app_label, launch_application, launch_custom_command, launch_executable,
    menu_applications_for, menu_applications_for_options, resolve_mime_info,
    set_default_application, set_executable_bit, AppInfo, AppMatchKind, ExecutableKind,
    MimeResolution,
};
use crate::actions::operations::{
    apply_create_file_result, apply_create_folder_result, apply_delete_report,
    apply_empty_trash_result, apply_rename_result, apply_trash_report, check_paste_conflict_at,
    create_file_on_backend, create_folder_on_backend, delete_locations_permanently_with_backends,
    describe_backend_error, format_restore_conflict_message, location_display_name,
    purge_trash_items_op, rename_location_on_backend, start_transfer, trash_locations_on_backends,
    validate_entry_name, Transfer, TrashOutcome,
};
use crate::components::thumbnails::{render_app_icon_slot, AppIconCache};
use crate::components::{
    animated_checkbox_row, animated_icon, cycle_focus_handles, modal_card_shell, modal_scrim_color,
    reveal_list_row, ui_button, ui_icon_button, ui_option_pill, variable_list_scrollbar,
    wrap_modal_card_entrance, IconMotion, IconName, ScrollbarDrag, TextInput, UiButtonTone,
};
use crate::diagnostics::{save_report, SavedReport};
use crate::motion::{
    is_reduced_motion, request_frame_if_active, Curve, MotionKind, MotionTracker, QUICK, SETTLE,
};
use crate::state::AppState;
use crate::theme::Theme;
use crate::tokens::{radius, space, Fonts, TextRole, BODY_SIZE};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DialogKind {
    None,
    NewFolder {
        parent: Location,
        error: Option<String>,
    },
    NewFile {
        parent: Location,
        error: Option<String>,
    },
    Rename {
        source: Location,
        current_name: String,
        error: Option<String>,
    },
    /// Asked to remove local items; whether all of them have a trash is still being read.
    CheckingTrash {
        locations: Vec<Location>,
    },
    ConfirmTrash {
        locations: Vec<Location>,
    },
    ConfirmDelete {
        locations: Vec<Location>,
    },
    ConfirmEmptyTrash {
        items: Vec<TrashItem>,
    },
    RestoreConflict {
        item_name: String,
        destination: PathBuf,
    },
    ConflictResolution {
        sources: Vec<Location>,
        dest_dir: Location,
        is_cut: bool,
        conflict_name: String,
    },
    OpenWith {
        target_path: PathBuf,
        mime_info: Option<MimeResolution>,
        available_apps: Vec<AppInfo>,
        all_apps: Vec<AppInfo>,
        selected_index: Option<usize>,
        show_hidden: bool,
        set_as_default: bool,
        remember_custom: bool,
        error: Option<String>,
    },
    ConfirmExecutable {
        target_path: PathBuf,
        kind: ExecutableKind,
        needs_exec_bit: bool,
        remember_run: bool,
        error: Option<String>,
    },
    Compress {
        sources: Vec<PathBuf>,
        dest_dir: PathBuf,
        format: ArchiveFormat,
        error: Option<String>,
    },
    ArchivePassword {
        archive: PathBuf,
        dest_dir: PathBuf,
        policy: ConflictPolicy,
        select_target: Option<PathBuf>,
        error: Option<String>,
    },
    /// `report` is `None` while it is being written.
    ReportProblem {
        report: Option<SavedReport>,
        error: Option<String>,
    },
}

const DIALOG_COMPRESS_FORMATS: &[ArchiveFormat] = &[
    ArchiveFormat::Zip,
    ArchiveFormat::TarGz,
    ArchiveFormat::TarXz,
    ArchiveFormat::TarZst,
    ArchiveFormat::TarBz2,
    ArchiveFormat::SevenZ,
];

fn replace_archive_extension(name: &str, format: ArchiveFormat) -> String {
    let trimmed = name.trim();
    let lower = trimmed.to_ascii_lowercase();
    let mut stem = trimmed;
    for suffix in [
        ".tar.gz",
        ".tar.xz",
        ".tar.lzma",
        ".tar.zst",
        ".tar.bz2",
        ".tgz",
        ".txz",
        ".tlz",
        ".tbz2",
        ".tbz",
        ".tzst",
        ".zip",
        ".tar",
        ".7z",
        ".gz",
        ".xz",
        ".zst",
        ".bz2",
    ] {
        if lower.ends_with(suffix) && trimmed.len() > suffix.len() {
            stem = &trimmed[..trimmed.len() - suffix.len()];
            break;
        }
    }
    format!("{stem}.{}", format.extension())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum DialogMotionKey {
    ModalOpen,
    ConfirmHover,
    ShowHiddenCheck,
    SetDefaultCheck,
    RememberCustomCheck,
    RememberRunCheck,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum DialogFocusKey {
    HeaderClose,
    ShowHidden,
    RemoveDefault,
    AppItem(usize),
    RememberCustom,
    SetDefault,
    RememberRun,
    OpenWithBtn,
    RunInTerminal,
    RunExec,
    ReviewReport,
    CompressFormat(usize),
    Cancel,
    Skip,
    KeepBoth,
    Replace,
    Confirm,
}

pub struct DialogsView {
    pub app_state: Entity<AppState>,
    pub input: Entity<TextInput>,
    pub filter_input: Entity<TextInput>,
    pub password_input: Entity<TextInput>,
    pub current_dialog: DialogKind,
    focus_handle: FocusHandle,
    focus_handles: HashMap<DialogFocusKey, FocusHandle>,
    focus_order: Vec<FocusHandle>,
    open_with_rows: Option<OpenWithRows>,
    open_with_list: ListState,
    open_with_scroll_drag: Rc<RefCell<ScrollbarDrag>>,
    last_open_with_filter: String,
    last_open_with_custom_empty: bool,
    pending_op: bool,
    op_generation: u64,
    // Dropped with its dialog, which gives up on a volume that does not answer.
    trash_check: Option<Task<()>>,
    open_with_load: Option<Task<()>>,
    app_icons: AppIconCache,
    app_icon_inflight: Vec<String>,
    app_icon_task: Option<Task<()>>,
    was_open: bool,
    confirm_hovered: bool,
    motion: MotionTracker<DialogMotionKey>,
    _subscriptions: Vec<Subscription>,
}

fn executable_kind_label(kind: ExecutableKind) -> &'static str {
    match kind {
        ExecutableKind::NativeBinary => "Binário nativo",
        ExecutableKind::Script => "Script",
        ExecutableKind::AppImage => "AppImage",
        ExecutableKind::DesktopEntry => "Atalho .desktop",
        ExecutableKind::WindowsExecutable => "Executável Windows (.exe)",
        ExecutableKind::None => "Arquivo",
    }
}

fn custom_command_name(command: &str) -> String {
    let trimmed = command.trim();
    let first = if let Some(rest) = trimmed.strip_prefix('"') {
        rest.split('"').next().unwrap_or(rest)
    } else if let Some(rest) = trimmed.strip_prefix('\'') {
        rest.split('\'').next().unwrap_or(rest)
    } else {
        trimmed.split_whitespace().next().unwrap_or(trimmed)
    };
    Path::new(first)
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Comando personalizado")
        .to_string()
}

fn dedup_other_apps(recommended: &[AppInfo], all: Vec<AppInfo>) -> Vec<AppInfo> {
    let rec_ids: HashSet<&str> = recommended
        .iter()
        .map(|a| a.id.as_str())
        .filter(|id| !id.is_empty())
        .collect();
    let rec_keys: HashSet<(String, String)> = recommended
        .iter()
        .filter(|a| a.id.is_empty())
        .map(|a| (a.name.to_lowercase(), a.executable.to_lowercase()))
        .collect();
    all.into_iter()
        .filter(|a| {
            if !a.id.is_empty() {
                !rec_ids.contains(a.id.as_str())
            } else {
                !rec_keys.contains(&(a.name.to_lowercase(), a.executable.to_lowercase()))
            }
        })
        .collect()
}

fn app_matches_filter(app: &AppInfo, query_lower: &str) -> bool {
    if query_lower.is_empty() {
        return true;
    }
    app.name.to_lowercase().contains(query_lower)
        || app
            .generic_name
            .as_deref()
            .is_some_and(|g| g.to_lowercase().contains(query_lower))
        || app.id.to_lowercase().contains(query_lower)
        || app.executable.to_lowercase().contains(query_lower)
}

fn filter_open_with_sections(
    recommended: &[AppInfo],
    others: &[AppInfo],
    query: &str,
) -> (Vec<AppInfo>, Vec<AppInfo>) {
    let query_lower = query.trim().to_lowercase();
    let rec = recommended
        .iter()
        .filter(|a| app_matches_filter(a, &query_lower))
        .cloned()
        .collect();
    let oth = others
        .iter()
        .filter(|a| app_matches_filter(a, &query_lower))
        .cloned()
        .collect();
    (rec, oth)
}

const OPEN_WITH_LIST_MAX_HEIGHT: Pixels = px(220.);
const NAME_LINE: Pixels = px(16.);
const SUBTEXT_LINE: Pixels = px(14.);
const LABEL_LINE: Pixels = px(18.);
const BODY_LINE: Pixels = px(21.);
const APP_ICON: Pixels = px(18.);
const APP_ROW_PAD_Y: Pixels = px(6.);
const APP_ROW_BORDER: Pixels = px(1.);
const OPEN_WITH_ROW_GAP: Pixels = space::S4;
/// Room for text in a row: the 480 px card less its padding, its borders, and the scrollbar.
const OPEN_WITH_TEXT_WIDTH: Pixels = px(410.);
const NONE_RECOMMENDED: &str = "Nenhum aplicativo recomendado para este tipo de arquivo.";

#[derive(Debug, Clone, Copy, PartialEq)]
enum OpenWithRow {
    Heading {
        label: &'static str,
        pad_top: Pixels,
    },
    NoneRecommended {
        text_height: Pixels,
    },
    App(usize),
}

/// What the Open With list shows for one filter, kept between frames.
struct OpenWithRows {
    filter: String,
    loading: bool,
    /// The recommended applications that match the filter, then the others.
    apps: Vec<AppInfo>,
    subtexts: Vec<Option<String>>,
    focus_handles: Vec<FocusHandle>,
    rows: Vec<OpenWithRow>,
    /// Top of each row, then the end of the last: the list's height and the scrollbar need them
    /// before GPUI has measured any row.
    row_tops: Arc<Vec<f32>>,
}

impl OpenWithRows {
    fn new(
        recommended: Vec<AppInfo>,
        others: Vec<AppInfo>,
        filter: String,
        loading: bool,
        focus_handles: Vec<FocusHandle>,
        none_recommended_height: Pixels,
    ) -> Self {
        let has_filter = !filter.trim().is_empty();
        let rec_len = recommended.len();
        let mut apps = recommended;
        apps.extend(others);

        let mut name_counts: HashMap<String, usize> = HashMap::with_capacity(apps.len());
        for app in &apps {
            *name_counts
                .entry(app.name.trim().to_lowercase())
                .or_insert(0) += 1;
        }
        let subtexts: Vec<_> = apps
            .iter()
            .map(|app| app_subtext(app, &apps, &name_counts))
            .collect();

        let recommended_heading = OpenWithRow::Heading {
            label: "Recomendados",
            pad_top: space::S4,
        };
        let mut rows = Vec::with_capacity(apps.len() + 3);
        if rec_len > 0 {
            rows.push(recommended_heading);
            rows.extend((0..rec_len).map(OpenWithRow::App));
        } else if !loading && !has_filter && !apps.is_empty() {
            rows.push(recommended_heading);
            rows.push(OpenWithRow::NoneRecommended {
                text_height: none_recommended_height,
            });
        }
        if apps.len() > rec_len {
            rows.push(OpenWithRow::Heading {
                label: "Todos os aplicativos",
                pad_top: if rec_len == 0 && has_filter {
                    space::S4
                } else {
                    space::S8
                },
            });
            rows.extend((rec_len..apps.len()).map(OpenWithRow::App));
        }

        let mut list = Self {
            filter,
            loading,
            apps,
            subtexts,
            focus_handles,
            rows,
            row_tops: Arc::default(),
        };
        let mut top = px(0.);
        let mut row_tops = vec![0.];
        for ix in 0..list.rows.len() {
            top += list.row_height(ix);
            row_tops.push(top / px(1.));
        }
        list.row_tops = Arc::new(row_tops);
        list
    }

    /// Height of the row at `ix`, with the space that separates it from its neighbours.
    fn row_height(&self, ix: usize) -> Pixels {
        let content = match self.rows[ix] {
            OpenWithRow::Heading { pad_top, .. } => pad_top + LABEL_LINE + space::S2,
            OpenWithRow::NoneRecommended { text_height } => text_height + space::S4 * 2.,
            OpenWithRow::App(app_ix) => {
                let text = match self.subtexts[app_ix] {
                    Some(_) => NAME_LINE + space::S2 + SUBTEXT_LINE,
                    None => NAME_LINE,
                };
                let beside = if app_badges(&self.apps[app_ix]).is_empty() {
                    APP_ICON
                } else {
                    LABEL_LINE + space::S2 * 2.
                };
                text.max(beside) + (APP_ROW_PAD_Y + APP_ROW_BORDER) * 2.
            }
        };
        Self::pad_top(ix) + content + OPEN_WITH_ROW_GAP
    }

    fn pad_top(ix: usize) -> Pixels {
        if ix == 0 {
            OPEN_WITH_ROW_GAP
        } else {
            px(0.)
        }
    }

    fn content_height(&self) -> Pixels {
        px(self.row_tops.last().copied().unwrap_or(0.))
    }

    fn row_of_app(&self, app_ix: usize) -> Option<usize> {
        self.rows
            .iter()
            .position(|row| *row == OpenWithRow::App(app_ix))
    }
}

fn app_subtext(
    app: &AppInfo,
    combined: &[AppInfo],
    name_counts: &HashMap<String, usize>,
) -> Option<String> {
    let key = app.name.trim().to_lowercase();
    if name_counts.get(&key).copied().unwrap_or(0) >= 2 {
        if let Some(label) = disambiguate_app_label(app, combined) {
            return Some(label);
        }
    }
    app.generic_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn app_badges(app: &AppInfo) -> Vec<&'static str> {
    let mut badges = Vec::new();
    if app.is_default {
        badges.push("Padrão");
    }
    match app.match_kind {
        AppMatchKind::Alias => badges.push("Alias"),
        AppMatchKind::Subclass => badges.push("Subtipo"),
        _ => {}
    }
    if app.terminal {
        badges.push("Terminal");
    }
    if app.no_display {
        badges.push("Oculto");
    }
    badges
}

fn format_item_names(locations: &[Location]) -> String {
    match locations {
        [] => "0 itens".to_string(),
        [single] => format!("\"{}\"", location_display_name(single)),
        many => {
            let shown: Vec<String> = many.iter().take(5).map(location_display_name).collect();
            if many.len() <= 5 {
                format!("{} itens selecionados ({})", many.len(), shown.join(", "))
            } else {
                format!(
                    "{} itens selecionados ({}, e mais {})",
                    many.len(),
                    shown.join(", "),
                    many.len() - 5
                )
            }
        }
    }
}

/// Formats the permanent-deletion prompt naming the target items and warning it cannot be undone.
pub fn confirm_delete_message(locations: &[Location]) -> String {
    format!(
        "Excluir {} permanentemente? Esta ação é irreversível e não pode ser desfeita.",
        format_item_names(locations)
    )
}

/// Formats the empty-trash confirmation prompt warning that it cannot be undone.
pub fn confirm_empty_trash_message(count: usize) -> String {
    if count == 1 {
        "Excluir permanentemente 1 item da lixeira? Esta ação não pode ser desfeita.".to_string()
    } else {
        format!(
            "Excluir permanentemente todos os {} itens da lixeira? Esta ação não pode ser desfeita.",
            count
        )
    }
}

impl DialogsView {
    pub fn new(app_state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let input = cx.new(TextInput::new);
        let filter_input = cx.new(|cx| TextInput::with_placeholder("Filtrar aplicativos…", cx));
        let password_input = cx.new(|cx| TextInput::password("Senha…", cx));
        let filter_sub = cx.observe(&filter_input, |this, _, cx| {
            this.on_open_with_filter_changed(cx);
        });
        let input_sub = cx.observe(&input, |this, input, cx| {
            if matches!(this.current_dialog, DialogKind::OpenWith { .. }) {
                let is_empty = input.read(cx).text().trim().is_empty();
                if is_empty != this.last_open_with_custom_empty {
                    this.last_open_with_custom_empty = is_empty;
                    cx.notify();
                }
            }
        });
        Self {
            app_state,
            input,
            filter_input,
            password_input,
            current_dialog: DialogKind::None,
            focus_handle: cx.focus_handle(),
            focus_handles: HashMap::new(),
            focus_order: Vec::new(),
            open_with_rows: None,
            // Without `measure_all`, the wheel counts rows that were never drawn as 0 px tall.
            open_with_list: ListState::new(0, ListAlignment::Top, px(0.)).measure_all(),
            open_with_scroll_drag: Rc::new(RefCell::new(ScrollbarDrag::default())),
            last_open_with_filter: String::new(),
            last_open_with_custom_empty: true,
            pending_op: false,
            op_generation: 0,
            trash_check: None,
            open_with_load: None,
            app_icons: AppIconCache::default(),
            app_icon_inflight: Vec::new(),
            app_icon_task: None,
            was_open: false,
            confirm_hovered: false,
            motion: MotionTracker::new(),
            _subscriptions: vec![filter_sub, input_sub],
        }
    }

    fn on_open_with_filter_changed(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.current_dialog, DialogKind::OpenWith { .. }) {
            return;
        }
        let query = self.filter_input.read(cx).text().to_string();
        if query == self.last_open_with_filter {
            return;
        }
        self.last_open_with_filter = query;
        let total = self.sync_open_with_rows(cx);
        if let DialogKind::OpenWith { selected_index, .. } = &mut self.current_dialog {
            *selected_index = (total > 0).then_some(0);
            cx.notify();
        }
    }

    /// Rebuilds the Open With rows if the applications, the filter, or the loading state changed,
    /// which also takes the list back to its top. Returns how many applications match.
    fn sync_open_with_rows(&mut self, cx: &mut Context<Self>) -> usize {
        let loading = self.is_loading_open_with_apps();
        if let Some(rows) = &self.open_with_rows {
            if rows.loading == loading && rows.filter == self.filter_input.read(cx).text() {
                return rows.apps.len();
            }
        }
        let DialogKind::OpenWith {
            available_apps,
            all_apps,
            ..
        } = &self.current_dialog
        else {
            return 0;
        };
        let filter = self.filter_input.read(cx).text().to_string();
        let (recommended, others) = filter_open_with_sections(available_apps, all_apps, &filter);
        let total = recommended.len() + others.len();
        let focus_handles = (0..total)
            .map(|ix| self.ensure_focus_handle(DialogFocusKey::AppItem(ix), cx))
            .collect();
        let none_recommended_breaks = cx
            .text_system()
            .line_wrapper(font(Fonts::get(cx).sans), BODY_SIZE)
            .wrap_line(
                &[LineFragment::text(NONE_RECOMMENDED)],
                OPEN_WITH_TEXT_WIDTH,
            )
            .count();
        let rows = OpenWithRows::new(
            recommended,
            others,
            filter,
            loading,
            focus_handles,
            BODY_LINE * (none_recommended_breaks + 1) as f32,
        );

        self.open_with_list.reset(0);
        self.open_with_list.splice_focusable(
            0..0,
            rows.rows.iter().map(|row| match row {
                OpenWithRow::App(ix) => Some(rows.focus_handles[*ix].clone()),
                _ => None,
            }),
        );
        self.open_with_rows = Some(rows);
        total
    }

    fn ensure_focus_handle(&mut self, key: DialogFocusKey, cx: &mut Context<Self>) -> FocusHandle {
        self.focus_handles
            .entry(key)
            .or_insert_with(|| cx.focus_handle())
            .clone()
    }

    fn register_focus(&mut self, handle: &FocusHandle) {
        self.focus_order.push(handle.clone());
    }

    /// Gives the open dialog the keyboard: its text field when it has one, so the name can
    /// be typed at once, otherwise the dialog itself, so Tab, Enter, and Escape reach it.
    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        match self.current_dialog {
            DialogKind::None => {}
            DialogKind::NewFolder { .. }
            | DialogKind::NewFile { .. }
            | DialogKind::Rename { .. }
            | DialogKind::Compress { .. } => self.input.read(cx).focus_handle.focus(window),
            DialogKind::ArchivePassword { .. } => {
                self.password_input.read(cx).focus_handle.focus(window)
            }
            DialogKind::OpenWith { .. } => self.filter_input.read(cx).focus_handle.focus(window),
            _ => self.focus_handle.focus(window),
        }
    }

    fn step_open_with_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        let total = self.sync_open_with_rows(cx);
        if total == 0 {
            return;
        }
        if let DialogKind::OpenWith { selected_index, .. } = &mut self.current_dialog {
            let len = total as isize;
            let next = match *selected_index {
                Some(cur) if cur < total => (cur as isize + delta).rem_euclid(len) as usize,
                _ => {
                    if delta >= 0 {
                        0
                    } else {
                        total - 1
                    }
                }
            };
            *selected_index = Some(next);
            if let Some(rows) = &self.open_with_rows {
                if let Some(row_ix) = rows.row_of_app(next) {
                    reveal_list_row(&self.open_with_list, &rows.row_tops, row_ix);
                }
            }
            cx.notify();
        }
    }

    fn reveal_focused_app(&self, window: &Window) {
        let Some(rows) = &self.open_with_rows else {
            return;
        };
        let focused = rows.focus_handles.iter().position(|h| h.is_focused(window));
        if let Some(row_ix) = focused.and_then(|app_ix| rows.row_of_app(app_ix)) {
            reveal_list_row(&self.open_with_list, &rows.row_tops, row_ix);
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        match key {
            "tab" => {
                cx.stop_propagation();
                cycle_focus_handles(&self.focus_order, event.keystroke.modifiers.shift, window);
                self.reveal_focused_app(window);
                cx.notify();
            }
            "escape" => {
                cx.stop_propagation();
                self.close(cx);
            }
            "up" | "down" if matches!(self.current_dialog, DialogKind::OpenWith { .. }) => {
                cx.stop_propagation();
                self.step_open_with_selection(if key == "up" { -1 } else { 1 }, cx);
            }
            // Enter never confirms a permanent deletion, emptying trash, running an executable,
            // or a name conflict without a default policy: all require explicit button activation.
            "enter"
                if !matches!(
                    self.current_dialog,
                    DialogKind::ConfirmDelete { .. }
                        | DialogKind::ConfirmEmptyTrash { .. }
                        | DialogKind::ConflictResolution { .. }
                        | DialogKind::ConfirmExecutable { .. }
                        | DialogKind::ReportProblem { .. }
                ) =>
            {
                cx.stop_propagation();
                self.submit(cx);
            }
            _ => {}
        }
    }

    pub fn show(&mut self, dialog: DialogKind, cx: &mut Context<Self>) {
        self.pending_op = false;
        self.op_generation = self.op_generation.wrapping_add(1);
        self.open_with_load = None;
        self.trash_check = None;
        self.open_with_rows = None;
        self.focus_order.clear();
        self.current_dialog = dialog;
        cx.notify();
    }

    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.pending_op = false;
        self.op_generation = self.op_generation.wrapping_add(1);
        self.open_with_load = None;
        self.trash_check = None;
        self.password_input.update(cx, |input, cx| input.clear(cx));
        self.open_with_rows = None;
        self.focus_order.clear();
        self.current_dialog = DialogKind::None;
        cx.notify();
    }

    /// Saves a report beside the log at `log_path` and offers to review it and to open an issue.
    pub fn open_report_problem(&mut self, log_path: Option<PathBuf>, cx: &mut Context<Self>) {
        self.show(
            DialogKind::ReportProblem {
                report: None,
                error: None,
            },
            cx,
        );
        let gen = self.op_generation;
        cx.spawn(async move |this, cx| {
            let saved = cx
                .background_executor()
                .spawn(async move {
                    let log_path = log_path.ok_or("pasta de dados não encontrada")?;
                    save_report(&log_path).map_err(|err| err.to_string())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.op_generation != gen {
                    return;
                }
                let (report, error) = match saved {
                    Ok(report) => (Some(report), None),
                    Err(err) => (None, Some(format!("Falha ao salvar o relatório: {err}"))),
                };
                this.current_dialog = DialogKind::ReportProblem { report, error };
                cx.notify();
            });
        })
        .detach();
    }

    fn review_report(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let open = self.app_state.read(cx).local_opener();
        cx.spawn(async move |this, cx| {
            let opened = cx
                .background_executor()
                .spawn(async move { open(&path) })
                .await;
            let Err(err) = opened else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                if let DialogKind::ReportProblem { error, .. } = &mut this.current_dialog {
                    *error = Some(format!("Falha ao abrir o relatório: {err}"));
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Opens the Compress dialog for local `sources`, writing the archive under `dest_dir`.
    pub fn open_compress(
        &mut self,
        sources: Vec<PathBuf>,
        dest_dir: PathBuf,
        cx: &mut Context<Self>,
    ) {
        if sources.is_empty() {
            return;
        }
        let format = ArchiveFormat::Zip;
        let suggested = suggested_archive_name(&sources, format);
        self.input.update(cx, |input, cx| {
            input.set_placeholder("arquivo.zip", cx);
            input.set_text(suggested, cx);
        });
        self.password_input.update(cx, |input, cx| {
            input.set_placeholder("Senha (opcional)", cx);
            input.clear(cx);
        });
        self.show(
            DialogKind::Compress {
                sources,
                dest_dir,
                format,
                error: None,
            },
            cx,
        );
    }

    /// Updates the selected compression format and swaps the filename extension accordingly.
    pub fn set_compress_format(&mut self, format: ArchiveFormat, cx: &mut Context<Self>) {
        let current_name = self.input.read(cx).text().to_string();
        let next_name = match &mut self.current_dialog {
            DialogKind::Compress {
                sources,
                format: slot,
                error,
                ..
            } => {
                *slot = format;
                *error = None;
                if current_name.trim().is_empty() {
                    suggested_archive_name(sources, format)
                } else {
                    replace_archive_extension(&current_name, format)
                }
            }
            _ => return,
        };
        self.input.update(cx, |input, cx| {
            input.set_text(next_name, cx);
        });
        if !format.supports_password() {
            self.password_input.update(cx, |input, cx| input.clear(cx));
        }
        cx.notify();
    }

    /// Opens the password prompt for an encrypted archive extraction.
    pub fn open_archive_password(
        &mut self,
        archive: PathBuf,
        dest_dir: PathBuf,
        policy: ConflictPolicy,
        select_target: Option<PathBuf>,
        error: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.password_input.update(cx, |input, cx| {
            input.set_placeholder("Senha do arquivo", cx);
            input.clear(cx);
        });
        self.show(
            DialogKind::ArchivePassword {
                archive,
                dest_dir,
                policy,
                select_target,
                error,
            },
            cx,
        );
    }

    /// Opens the New Folder dialog under `parent` (local or remote).
    pub fn open_new_folder(&mut self, parent: impl Into<Location>, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| {
            input.set_placeholder("", cx);
            input.set_text("Nova pasta", cx);
        });
        self.show(
            DialogKind::NewFolder {
                parent: parent.into(),
                error: None,
            },
            cx,
        );
    }

    /// Opens the New File dialog under `parent` (local or remote).
    pub fn open_new_file(&mut self, parent: impl Into<Location>, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| {
            input.set_placeholder("nome-do-arquivo.txt", cx);
            input.set_text("", cx);
        });
        self.show(
            DialogKind::NewFile {
                parent: parent.into(),
                error: None,
            },
            cx,
        );
    }

    /// Opens the Rename dialog for a local or remote `source` location.
    pub fn open_rename(&mut self, source: impl Into<Location>, cx: &mut Context<Self>) {
        let source = source.into();
        let current_name = location_display_name(&source);
        let name_clone = current_name.clone();
        self.input.update(cx, |input, cx| {
            input.set_placeholder("", cx);
            input.set_text(name_clone, cx);
        });
        self.show(
            DialogKind::Rename {
                source,
                current_name,
                error: None,
            },
            cx,
        );
    }

    /// Opens the Move to Trash confirmation prompt.
    pub fn open_confirm_trash(
        &mut self,
        targets: impl IntoIterator<Item = impl Into<Location>>,
        cx: &mut Context<Self>,
    ) {
        let locations: Vec<Location> = targets.into_iter().map(Into::into).collect();
        self.show(DialogKind::ConfirmTrash { locations }, cx);
    }

    /// Opens the permanent deletion confirmation modal with irreversible warning.
    pub fn open_confirm_delete(
        &mut self,
        targets: impl IntoIterator<Item = impl Into<Location>>,
        cx: &mut Context<Self>,
    ) {
        let locations: Vec<Location> = targets.into_iter().map(Into::into).collect();
        self.show(DialogKind::ConfirmDelete { locations }, cx);
    }

    /// Opens the Empty Trash confirmation modal stating that the action cannot be undone.
    pub fn open_confirm_empty_trash(&mut self, items: Vec<TrashItem>, cx: &mut Context<Self>) {
        if items.is_empty() {
            return;
        }
        self.show(DialogKind::ConfirmEmptyTrash { items }, cx);
    }

    /// Opens an informational dialog describing a restore destination conflict.
    pub fn open_restore_conflict(
        &mut self,
        item_name: String,
        destination: PathBuf,
        cx: &mut Context<Self>,
    ) {
        self.show(
            DialogKind::RestoreConflict {
                item_name,
                destination,
            },
            cx,
        );
    }

    /// Chooses the appropriate deletion confirmation prompt: trash for local-disk entries,
    /// or permanent-delete confirmation when any target is remote or on a non-local volume.
    ///
    /// The volumes are read in the background. [`DialogKind::CheckingTrash`] holds the keyboard
    /// and the pointer meanwhile, so nothing pressed after Delete reaches the list, and closing
    /// it drops the answer.
    pub fn open_remove_confirmation(
        &mut self,
        targets: impl IntoIterator<Item = impl Into<Location>>,
        cx: &mut Context<Self>,
    ) {
        let locations: Vec<Location> = targets.into_iter().map(Into::into).collect();
        if locations.is_empty() {
            return;
        }
        let local_paths: Option<Vec<PathBuf>> = locations
            .iter()
            .map(|loc| match loc {
                Location::Local(path) => Some(path.clone()),
                Location::Remote { .. } => None,
            })
            .collect();
        let Some(local_paths) = local_paths else {
            self.open_confirm_delete(locations, cx);
            return;
        };

        self.show(DialogKind::CheckingTrash { locations }, cx);
        let gen = self.op_generation;
        let shown_folder = self.shown_folder(cx);
        let queries = self.app_state.read(cx).volume_queries();
        // Not their folder: a link to a dead mount must not hold back the items next to it.
        let asked = local_paths[0].clone();
        let question = {
            let queries = queries.clone();
            move || {
                let paths: Vec<&Path> = local_paths.iter().map(PathBuf::as_path).collect();
                queries.all_local(&paths)
            }
        };
        self.trash_check = Some(cx.spawn(async move |this, cx| {
            let answer = queries.ask(cx.background_executor(), asked, question).await;

            let _ = this.update(cx, |this, cx| {
                if this.op_generation != gen {
                    return;
                }
                let trash_available = match answer {
                    Ok(available) => available,
                    Err(_) => {
                        this.app_state.update(cx, |state, cx| {
                            state.set_error("O volume destes itens não responde");
                            cx.notify();
                        });
                        this.close(cx);
                        return;
                    }
                };
                let DialogKind::CheckingTrash { locations } = &mut this.current_dialog else {
                    return;
                };
                let locations = std::mem::take(locations);
                if this.shown_folder(cx) != shown_folder {
                    this.close(cx);
                } else if trash_available {
                    this.open_confirm_trash(locations, cx);
                } else {
                    this.open_confirm_delete(locations, cx);
                }
            });
        }));
    }

    /// The folder on screen, or `None` while the trash is.
    fn shown_folder(&self, cx: &App) -> Option<Location> {
        let state = self.app_state.read(cx);
        (!state.trash_active).then(|| state.current_location.clone())
    }

    /// Opens the conflict resolution dialog when paste encounters an existing target.
    pub fn open_conflict_resolution(
        &mut self,
        sources: impl IntoIterator<Item = impl Into<Location>>,
        dest_dir: impl Into<Location>,
        is_cut: bool,
        conflict_name: String,
        cx: &mut Context<Self>,
    ) {
        self.show(
            DialogKind::ConflictResolution {
                sources: sources.into_iter().map(Into::into).collect(),
                dest_dir: dest_dir.into(),
                is_cut,
                conflict_name,
            },
            cx,
        );
    }

    /// Checks for paste conflicts on the background executor and either opens
    /// `ConflictResolution` or starts the transfer immediately. Cut entries that are already in
    /// `dest_dir` stay there, so they cause no conflict.
    pub fn begin_paste(
        &mut self,
        sources: impl IntoIterator<Item = impl Into<Location>>,
        dest_dir: impl Into<Location>,
        is_cut: bool,
        cx: &mut Context<Self>,
    ) {
        let sources: Vec<Location> = sources.into_iter().map(Into::into).collect();
        let dest_dir = dest_dir.into();
        if sources.is_empty() {
            return;
        }

        let Some(dest_backend) = self.app_state.read(cx).backend_for(&dest_dir) else {
            self.app_state.update(cx, |state, _| {
                state.set_error("Servidor de destino não está conectado");
            });
            return;
        };

        let dest_check = dest_dir.clone();
        cx.spawn(async move |this, cx| {
            let (sources, nothing_to_do, conflict_res) = cx
                .background_executor()
                .spawn(async move {
                    let mut arriving = Vec::new();
                    let mut already_in = AlreadyIn::new(&dest_check, &*dest_backend);
                    for source in &sources {
                        match is_cut.then(|| already_in.holds(source)).transpose() {
                            Ok(Some(true)) => {}
                            Ok(_) => arriving.push(source.clone()),
                            Err(err) => return (sources, false, Err(describe_backend_error(&err))),
                        }
                    }
                    let conflict = check_paste_conflict_at(&arriving, &dest_check, &*dest_backend);
                    (sources, arriving.is_empty(), conflict)
                })
                .await;
            if nothing_to_do {
                let _ = this.update(cx, |this, cx| {
                    this.app_state.update(cx, |state, cx| {
                        state.set_status("Os itens já estão nesta pasta");
                        cx.notify();
                    });
                });
                return;
            }

            let _ = this.update(cx, |this, cx| match conflict_res {
                Ok(Some(conflict)) => {
                    this.open_conflict_resolution(sources, dest_dir, is_cut, conflict, cx);
                }
                Ok(None) => {
                    let transfer = if is_cut {
                        Transfer::moving(sources, dest_dir, ConflictPolicy::Skip)
                    } else {
                        Transfer::copy(sources, dest_dir, ConflictPolicy::Skip)
                    };
                    this.app_state.update(cx, |state, cx| {
                        start_transfer(state, transfer);
                        cx.notify();
                    });
                }
                Err(err) => {
                    this.app_state.update(cx, |state, _| {
                        state.set_error(format!("Falha ao colar: {err}"));
                    });
                }
            });
        })
        .detach();
    }

    /// Resolves the current conflict with the chosen ConflictPolicy.
    pub fn resolve_conflict(&mut self, policy: ConflictPolicy, cx: &mut Context<Self>) {
        if let DialogKind::ConflictResolution {
            sources,
            dest_dir,
            is_cut,
            ..
        } = &self.current_dialog
        {
            let transfer = if *is_cut {
                Transfer::moving(sources.clone(), dest_dir.clone(), policy)
            } else {
                Transfer::copy(sources.clone(), dest_dir.clone(), policy)
            };
            self.app_state.update(cx, |state, cx| {
                start_transfer(state, transfer);
                cx.notify();
            });
        }
        self.close(cx);
    }

    /// Opens the "Open With..." application picker dialog at once and loads MIME metadata,
    /// recommended applications, and the full application list in the background.
    pub fn open_open_with(&mut self, target: PathBuf, cx: &mut Context<Self>) {
        self.last_open_with_filter.clear();
        self.last_open_with_custom_empty = true;
        self.filter_input.update(cx, |input, cx| {
            input.set_placeholder("Filtrar aplicativos…", cx);
            input.set_text("", cx);
        });
        self.input.update(cx, |input, cx| {
            input.set_placeholder("Ex.: code %f ou mpv --loop %f", cx);
            input.set_text("", cx);
        });
        self.show(
            DialogKind::OpenWith {
                target_path: target.clone(),
                mime_info: None,
                available_apps: Vec::new(),
                all_apps: Vec::new(),
                selected_index: None,
                show_hidden: false,
                set_as_default: false,
                remember_custom: false,
                error: None,
            },
            cx,
        );
        self.spawn_open_with_load(target, false, cx);
    }

    fn spawn_open_with_load(&mut self, target: PathBuf, show_hidden: bool, cx: &mut Context<Self>) {
        let gen = self.op_generation;
        self.open_with_load = Some(cx.spawn(async move |this, cx| {
            let (mime_info, recommended, others) = cx
                .background_executor()
                .spawn(async move {
                    let mime_info = resolve_mime_info(&target);
                    let recommended = menu_applications_for_options(&target, show_hidden);
                    let all = all_applications_for_picker(show_hidden);
                    let others = dedup_other_apps(&recommended, all);
                    (mime_info, recommended, others)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.op_generation != gen {
                    return;
                }
                this.open_with_load = None;
                let icon_refs: Vec<Option<String>> = if let DialogKind::OpenWith {
                    mime_info: slot_mime,
                    available_apps,
                    all_apps,
                    ..
                } = &mut this.current_dialog
                {
                    let refs: Vec<Option<String>> = recommended
                        .iter()
                        .chain(others.iter())
                        .map(|app| app.icon_name.clone())
                        .collect();
                    *slot_mime = mime_info;
                    *available_apps = recommended;
                    *all_apps = others;
                    refs
                } else {
                    Vec::new()
                };
                this.open_with_rows = None;
                let total = this.sync_open_with_rows(cx);
                if let DialogKind::OpenWith { selected_index, .. } = &mut this.current_dialog {
                    *selected_index = (total > 0).then_some(0);
                }
                this.schedule_app_icons(icon_refs, cx);
                cx.notify();
            });
        }));
    }

    fn schedule_app_icons(&mut self, refs: Vec<Option<String>>, cx: &mut Context<Self>) {
        if !self.app_icon_inflight.is_empty() {
            let old = std::mem::take(&mut self.app_icon_inflight);
            self.app_icons.release_loading(&old);
        }
        let missing = self.app_icons.take_missing(refs);
        if missing.is_empty() {
            return;
        }
        self.app_icon_inflight = missing.clone();
        let gen = self.app_icons.next_generation();
        let mut rx = AppIconCache::decode_batched(missing, gen);
        self.app_icon_task = Some(cx.spawn(async move |this, cx| {
            while let Some(batch) = rx.next().await {
                let updated = this
                    .update(cx, |this, cx| {
                        this.app_icons.insert_batch(batch, cx);
                        cx.notify();
                    })
                    .is_ok();
                if !updated {
                    break;
                }
            }
            let _ = this.update(cx, |this, _| {
                let remaining = std::mem::take(&mut this.app_icon_inflight);
                this.app_icons.release_loading(&remaining);
                this.app_icon_task = None;
            });
        }));
    }

    /// Toggles showing hidden (`NoDisplay=true`) applications in the Open With dialog and
    /// reloads both lists in the background.
    pub fn toggle_open_with_show_hidden(&mut self, cx: &mut Context<Self>) {
        let reload = if let DialogKind::OpenWith {
            target_path,
            show_hidden,
            error,
            ..
        } = &mut self.current_dialog
        {
            *show_hidden = !*show_hidden;
            *error = None;
            Some((target_path.clone(), *show_hidden))
        } else {
            None
        };
        if let Some((target, show_hidden)) = reload {
            self.op_generation = self.op_generation.wrapping_add(1);
            self.open_with_load = None;
            self.spawn_open_with_load(target, show_hidden, cx);
            cx.notify();
        }
    }

    /// Toggles the "always use this application" checkbox in the Open With dialog.
    pub fn toggle_open_with_set_as_default(&mut self, cx: &mut Context<Self>) {
        if let DialogKind::OpenWith { set_as_default, .. } = &mut self.current_dialog {
            *set_as_default = !*set_as_default;
            cx.notify();
        }
    }

    /// Toggles remembering a custom command in the Open With dialog.
    pub fn toggle_open_with_remember_custom(&mut self, cx: &mut Context<Self>) {
        if let DialogKind::OpenWith {
            remember_custom, ..
        } = &mut self.current_dialog
        {
            *remember_custom = !*remember_custom;
            cx.notify();
        }
    }

    /// Removes the configured default application for the current Open With MIME type in the
    /// background and reloads the list.
    pub fn clear_open_with_default(&mut self, cx: &mut Context<Self>) {
        if self.pending_op {
            return;
        }
        let DialogKind::OpenWith {
            target_path,
            mime_info: Some(mime_info),
            show_hidden,
            ..
        } = &self.current_dialog
        else {
            return;
        };
        let mime = mime_info.mime.clone();
        let target = target_path.clone();
        let show_hidden = *show_hidden;
        self.op_generation = self.op_generation.wrapping_add(1);
        let gen = self.op_generation;
        self.pending_op = true;
        self.open_with_load = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { clear_default_application(&mime) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.op_generation != gen {
                    return;
                }
                this.pending_op = false;
                match result {
                    Ok(()) => {
                        if let DialogKind::OpenWith { error, .. } = &mut this.current_dialog {
                            *error = None;
                        }
                        this.spawn_open_with_load(target, show_hidden, cx);
                    }
                    Err(err) => {
                        let msg = format!("Falha ao remover aplicativo padrão: {err}");
                        this.app_state
                            .update(cx, |state, _| state.set_error(msg.clone()));
                        if let DialogKind::OpenWith { error, .. } = &mut this.current_dialog {
                            *error = Some(msg);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Opens the confirmation dialog before running an executable file.
    pub fn open_confirm_executable(
        &mut self,
        target: PathBuf,
        kind: ExecutableKind,
        needs_exec_bit: bool,
        cx: &mut Context<Self>,
    ) {
        self.show(
            DialogKind::ConfirmExecutable {
                target_path: target,
                kind,
                needs_exec_bit,
                remember_run: false,
                error: None,
            },
            cx,
        );
    }

    /// Toggles the "remember choice (always run)" checkbox in [`DialogKind::ConfirmExecutable`].
    pub fn toggle_remember_run(&mut self, cx: &mut Context<Self>) {
        if let DialogKind::ConfirmExecutable { remember_run, .. } = &mut self.current_dialog {
            *remember_run = !*remember_run;
            cx.notify();
        }
    }

    /// Runs the target of [`DialogKind::ConfirmExecutable`] in the background, optionally adding
    /// the executable bit or launching inside a terminal emulator.
    pub fn run_executable(&mut self, in_terminal: bool, cx: &mut Context<Self>) {
        if self.pending_op {
            return;
        }
        let DialogKind::ConfirmExecutable {
            target_path,
            kind,
            needs_exec_bit,
            remember_run,
            ..
        } = &self.current_dialog
        else {
            return;
        };
        let target = target_path.clone();
        let kind = *kind;
        let needs_exec_bit = *needs_exec_bit;
        let remember_run = *remember_run;
        let gen = self.op_generation;
        self.pending_op = true;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    if kind == ExecutableKind::WindowsExecutable {
                        let apps = menu_applications_for(&target);
                        if let Some(app) = apps.first() {
                            launch_application(app, &target)
                        } else {
                            Err(std::io::Error::new(
                                std::io::ErrorKind::NotFound,
                                "Wine não encontrado. Instale o Wine ou escolha um aplicativo em \"Abrir com…\".",
                            ))
                        }
                    } else {
                        if needs_exec_bit {
                            set_executable_bit(&target)?;
                        }
                        launch_executable(&target, in_terminal)
                    }
                })
                .await;

            let _ = this.update(cx, |this, cx| {
                let err_msg = result.err().map(|err| err.to_string());
                if let Some(msg) = &err_msg {
                    this.app_state
                        .update(cx, |state, _| state.set_error(msg.clone()));
                }
                if this.op_generation != gen {
                    return;
                }
                this.pending_op = false;
                match err_msg {
                    None => {
                        if remember_run {
                            if let Err(err) = this
                                .app_state
                                .update(cx, |state, _| {
                                    state.set_executable_open_policy(ExecutableOpenPolicy::Run)
                                })
                            {
                                this.app_state
                                    .update(cx, |state, _| state.set_error(err));
                            }
                        }
                        this.close(cx);
                    }
                    Some(msg) => {
                        if let DialogKind::ConfirmExecutable { error, .. } =
                            &mut this.current_dialog
                        {
                            *error = Some(msg);
                        }
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    /// Whether the Open With dialog is still listing the applications for its file.
    pub fn is_loading_open_with_apps(&self) -> bool {
        self.open_with_load.is_some()
    }

    /// Selects an application in the Open With dialog.
    pub fn select_app(&mut self, index: usize, cx: &mut Context<Self>) {
        if let DialogKind::OpenWith {
            ref mut selected_index,
            ..
        } = self.current_dialog
        {
            *selected_index = Some(index);
            cx.notify();
        }
    }

    fn resolve_backend_items(
        &self,
        targets: &[Location],
        cx: &App,
    ) -> Option<Vec<(Location, Arc<dyn Backend>)>> {
        let state = self.app_state.read(cx);
        targets
            .iter()
            .map(|loc| state.backend_for(loc).map(|b| (loc.clone(), b)))
            .collect()
    }

    /// Runs permanent deletion after the user explicitly clicks the confirmation button.
    /// This is the only dialog handler that constructs [`Confirmed::user_confirmed`].
    pub fn confirm_permanent_delete(&mut self, cx: &mut Context<Self>) {
        if self.pending_op {
            return;
        }
        let DialogKind::ConfirmDelete { locations } = &self.current_dialog else {
            return;
        };
        let targets = locations.clone();
        if targets.is_empty() {
            self.close(cx);
            return;
        }

        let confirmed = Confirmed::user_confirmed();
        let Some(items) = self.resolve_backend_items(&targets, cx) else {
            self.app_state.update(cx, |state, _| {
                state.set_error("Falha ao excluir permanentemente: servidor não está conectado");
            });
            self.close(cx);
            return;
        };

        self.pending_op = true;
        self.op_generation = self.op_generation.wrapping_add(1);
        let gen = self.op_generation;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let report = cx
                .background_executor()
                .spawn(async move { delete_locations_permanently_with_backends(&items, confirmed) })
                .await;

            let _ = this.update(cx, |this, cx| {
                // The deletion goes on even if the dialog was closed meanwhile.
                this.app_state.update(cx, |state, cx| {
                    let _ = apply_delete_report(state, report);
                    cx.notify();
                });
                if this.op_generation != gen {
                    return;
                }
                this.pending_op = false;
                this.close(cx);
            });
        })
        .detach();
    }

    /// Permanently empties the trash items shown in [`DialogKind::ConfirmEmptyTrash`] after the
    /// user explicitly clicks the confirmation button.
    pub fn confirm_empty_trash(&mut self, cx: &mut Context<Self>) {
        if self.pending_op {
            return;
        }
        let DialogKind::ConfirmEmptyTrash { items } = &self.current_dialog else {
            return;
        };
        let targets = items.clone();
        if targets.is_empty() {
            self.close(cx);
            return;
        }

        let confirmed = Confirmed::user_confirmed();

        self.pending_op = true;
        self.op_generation = self.op_generation.wrapping_add(1);
        let gen = self.op_generation;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let report = cx
                .background_executor()
                .spawn(async move { purge_trash_items_op(&targets, confirmed) })
                .await;

            let _ = this.update(cx, |this, cx| {
                // The deletion goes on even if the dialog was closed meanwhile.
                this.app_state.update(cx, |state, cx| {
                    let _ = apply_empty_trash_result(state, report);
                    cx.notify();
                });
                if this.op_generation != gen {
                    return;
                }
                this.pending_op = false;
                this.close(cx);
            });
        })
        .detach();
    }

    /// Submits the current active dialog (NewFolder, Rename, ConfirmTrash, RestoreConflict, or OpenWith).
    /// `ConfirmDelete` and `ConfirmEmptyTrash` are intentionally ignored here and require
    /// [`Self::confirm_permanent_delete`] / [`Self::confirm_empty_trash`].
    pub fn submit(&mut self, cx: &mut Context<Self>) {
        if self.pending_op {
            return;
        }
        let input_text = self.input.read(cx).text().to_string();

        match &self.current_dialog {
            DialogKind::NewFolder { parent, .. } => {
                let parent = parent.clone();
                if let Err(err) = validate_entry_name(&input_text) {
                    self.app_state
                        .update(cx, |state, _| state.set_status(err.clone()));
                    self.current_dialog = DialogKind::NewFolder {
                        parent,
                        error: Some(err),
                    };
                    self.input.update(cx, |input, cx| input.trigger_shake(cx));
                    cx.notify();
                    return;
                }

                let Some(backend) = self.app_state.read(cx).backend_for(&parent) else {
                    let err = "Servidor não está conectado".to_string();
                    self.app_state
                        .update(cx, |state, _| state.set_error(err.clone()));
                    self.current_dialog = DialogKind::NewFolder {
                        parent,
                        error: Some(err),
                    };
                    self.input.update(cx, |input, cx| input.trigger_shake(cx));
                    cx.notify();
                    return;
                };

                self.pending_op = true;
                self.op_generation = self.op_generation.wrapping_add(1);
                let gen = self.op_generation;
                let parent_bg = parent.clone();
                cx.notify();

                cx.spawn(async move |this, cx| {
                    let result = cx
                        .background_executor()
                        .spawn(async move {
                            create_folder_on_backend(&*backend, &parent_bg, &input_text)
                        })
                        .await;

                    let _ = this.update(cx, |this, cx| {
                        if this.op_generation != gen {
                            return;
                        }
                        this.pending_op = false;
                        match result {
                            Ok(target) => {
                                this.app_state.update(cx, |state, cx| {
                                    apply_create_folder_result(state, &parent, &target);
                                    cx.notify();
                                });
                                this.close(cx);
                            }
                            Err(err) => {
                                this.app_state
                                    .update(cx, |state, _| state.set_error(err.clone()));
                                this.current_dialog = DialogKind::NewFolder {
                                    parent,
                                    error: Some(err),
                                };
                                this.input.update(cx, |input, cx| input.trigger_shake(cx));
                                cx.notify();
                            }
                        }
                    });
                })
                .detach();
            }
            DialogKind::NewFile { parent, .. } => {
                let parent = parent.clone();
                if let Err(err) = validate_entry_name(&input_text) {
                    self.app_state
                        .update(cx, |state, _| state.set_status(err.clone()));
                    self.current_dialog = DialogKind::NewFile {
                        parent,
                        error: Some(err),
                    };
                    self.input.update(cx, |input, cx| input.trigger_shake(cx));
                    cx.notify();
                    return;
                }

                let Some(backend) = self.app_state.read(cx).backend_for(&parent) else {
                    let err = "Servidor não está conectado".to_string();
                    self.app_state
                        .update(cx, |state, _| state.set_error(err.clone()));
                    self.current_dialog = DialogKind::NewFile {
                        parent,
                        error: Some(err),
                    };
                    self.input.update(cx, |input, cx| input.trigger_shake(cx));
                    cx.notify();
                    return;
                };

                self.pending_op = true;
                self.op_generation = self.op_generation.wrapping_add(1);
                let gen = self.op_generation;
                let parent_bg = parent.clone();
                cx.notify();

                cx.spawn(async move |this, cx| {
                    let result =
                        cx.background_executor()
                            .spawn(async move {
                                create_file_on_backend(&*backend, &parent_bg, &input_text)
                            })
                            .await;

                    let _ = this.update(cx, |this, cx| {
                        if this.op_generation != gen {
                            return;
                        }
                        this.pending_op = false;
                        match result {
                            Ok(target) => {
                                this.app_state.update(cx, |state, cx| {
                                    apply_create_file_result(state, &parent, &target);
                                    cx.notify();
                                });
                                this.close(cx);
                            }
                            Err(err) => {
                                this.app_state
                                    .update(cx, |state, _| state.set_error(err.clone()));
                                this.current_dialog = DialogKind::NewFile {
                                    parent,
                                    error: Some(err),
                                };
                                this.input.update(cx, |input, cx| input.trigger_shake(cx));
                                cx.notify();
                            }
                        }
                    });
                })
                .detach();
            }
            DialogKind::Rename {
                source,
                current_name,
                ..
            } => {
                let source = source.clone();
                let original_name = current_name.clone();
                if let Err(err) = validate_entry_name(&input_text) {
                    self.app_state
                        .update(cx, |state, _| state.set_status(err.clone()));
                    self.current_dialog = DialogKind::Rename {
                        source,
                        current_name: original_name,
                        error: Some(err),
                    };
                    self.input.update(cx, |input, cx| input.trigger_shake(cx));
                    cx.notify();
                    return;
                }

                let Some(backend) = self.app_state.read(cx).backend_for(&source) else {
                    let err = "Servidor não está conectado".to_string();
                    self.app_state
                        .update(cx, |state, _| state.set_error(err.clone()));
                    self.current_dialog = DialogKind::Rename {
                        source,
                        current_name: original_name,
                        error: Some(err),
                    };
                    self.input.update(cx, |input, cx| input.trigger_shake(cx));
                    cx.notify();
                    return;
                };

                self.pending_op = true;
                self.op_generation = self.op_generation.wrapping_add(1);
                let gen = self.op_generation;
                let source_bg = source.clone();
                cx.notify();

                cx.spawn(async move |this, cx| {
                    let result = cx
                        .background_executor()
                        .spawn(async move {
                            rename_location_on_backend(&*backend, &source_bg, &input_text)
                        })
                        .await;

                    let _ = this.update(cx, |this, cx| {
                        if this.op_generation != gen {
                            return;
                        }
                        this.pending_op = false;
                        match result {
                            Ok(target) => {
                                this.app_state.update(cx, |state, cx| {
                                    apply_rename_result(state, &source, &target);
                                    cx.notify();
                                });
                                this.close(cx);
                            }
                            Err(err) => {
                                this.app_state
                                    .update(cx, |state, _| state.set_error(err.clone()));
                                this.current_dialog = DialogKind::Rename {
                                    source,
                                    current_name: original_name,
                                    error: Some(err),
                                };
                                this.input.update(cx, |input, cx| input.trigger_shake(cx));
                                cx.notify();
                            }
                        }
                    });
                })
                .detach();
            }
            DialogKind::ConfirmTrash { locations } => {
                let targets = locations.clone();
                if targets.is_empty() {
                    self.close(cx);
                    return;
                }

                let Some(items) = self.resolve_backend_items(&targets, cx) else {
                    self.app_state.update(cx, |state, _| {
                        state.set_error(
                            "Falha ao mover para a lixeira: servidor não está conectado",
                        );
                    });
                    self.close(cx);
                    return;
                };

                self.pending_op = true;
                self.op_generation = self.op_generation.wrapping_add(1);
                let gen = self.op_generation;
                cx.notify();

                cx.spawn(async move |this, cx| {
                    let report = cx
                        .background_executor()
                        .spawn(async move { trash_locations_on_backends(&items) })
                        .await;

                    let _ = this.update(cx, |this, cx| {
                        // The items are in the trash even if the dialog was closed meanwhile.
                        let outcome = this.app_state.update(cx, |state, cx| {
                            cx.notify();
                            apply_trash_report(state, report)
                        });
                        if this.op_generation != gen {
                            return;
                        }
                        this.pending_op = false;
                        match outcome {
                            TrashOutcome::Unavailable(unavailable) => {
                                // Only TrashUnavailable opens the second ConfirmDelete modal;
                                // generic trash failures close without offering permanent delete.
                                this.open_confirm_delete(unavailable, cx);
                            }
                            TrashOutcome::Trashed(_) | TrashOutcome::Failed(_) => {
                                this.close(cx);
                            }
                        }
                    });
                })
                .detach();
            }
            DialogKind::ConfirmDelete { .. }
            | DialogKind::ConfirmEmptyTrash { .. }
            | DialogKind::ConfirmExecutable { .. } => {
                // Never confirm permanent deletion, emptying trash, or running an executable via
                // generic submit; each requires clicking its explicit confirmation button.
            }
            DialogKind::RestoreConflict { .. } | DialogKind::ConflictResolution { .. } => {
                self.close(cx);
            }
            DialogKind::OpenWith {
                target_path,
                mime_info,
                available_apps,
                all_apps,
                selected_index,
                set_as_default,
                remember_custom,
                ..
            } => {
                let custom_cmd = self.input.read(cx).text().trim().to_string();
                // Nothing to launch until the list arrives and selects the default application.
                if custom_cmd.is_empty() && self.is_loading_open_with_apps() {
                    return;
                }
                let filter_query = self.filter_input.read(cx).text().to_string();
                let (filtered_rec, filtered_other) =
                    filter_open_with_sections(available_apps, all_apps, &filter_query);
                let app = selected_index.and_then(|idx| {
                    if idx < filtered_rec.len() {
                        filtered_rec.get(idx).cloned()
                    } else {
                        filtered_other.get(idx - filtered_rec.len()).cloned()
                    }
                });
                let target = target_path.clone();
                let mime = mime_info.as_ref().map(|m| m.mime.clone());
                let set_as_default = *set_as_default;
                let remember_custom = *remember_custom;
                // Unlike the other dialogs, the generation is not bumped here: the application
                // list may still be loading for this same dialog and must not be discarded.
                let gen = self.op_generation;
                self.pending_op = true;
                cx.notify();

                cx.spawn(async move |this, cx| {
                    let result = cx
                        .background_executor()
                        .spawn(async move {
                            if !custom_cmd.is_empty() {
                                launch_custom_command(&custom_cmd, &target)?;
                                if remember_custom || set_as_default {
                                    let entry_name = custom_command_name(&custom_cmd);
                                    let desktop_id = create_custom_desktop_entry(
                                        &entry_name,
                                        &custom_cmd,
                                        mime.as_deref(),
                                        false,
                                    )?;
                                    if set_as_default {
                                        if let Some(ref m) = mime {
                                            set_default_application(m, &desktop_id)?;
                                        }
                                    }
                                }
                                Ok(())
                            } else if let Some(app) = app {
                                launch_application(&app, &target)?;
                                if set_as_default {
                                    if let Some(ref m) = mime {
                                        if !app.id.is_empty() {
                                            set_default_application(m, &app.id)?;
                                        }
                                    }
                                }
                                Ok(())
                            } else {
                                Err(std::io::Error::new(
                                    std::io::ErrorKind::NotFound,
                                    "nenhum aplicativo selecionado",
                                ))
                            }
                        })
                        .await;

                    let _ = this.update(cx, |this, cx| {
                        let err_msg = result.err().map(|err| err.to_string());
                        // The status bar still reports a failed launch after the dialog closed.
                        if let Some(msg) = &err_msg {
                            this.app_state
                                .update(cx, |state, _| state.set_error(msg.clone()));
                        }
                        if this.op_generation != gen {
                            return;
                        }
                        this.pending_op = false;
                        match err_msg {
                            None => this.close(cx),
                            Some(msg) => {
                                if let DialogKind::OpenWith { error, .. } = &mut this.current_dialog
                                {
                                    *error = Some(msg);
                                }
                                cx.notify();
                            }
                        }
                    });
                })
                .detach();
            }
            DialogKind::Compress {
                sources,
                dest_dir,
                format,
                ..
            } => {
                let sources = sources.clone();
                let dest_dir = dest_dir.clone();
                let format = *format;
                let file_name = self.input.read(cx).text().trim().to_string();
                if let Err(err) = validate_entry_name(&file_name) {
                    self.current_dialog = DialogKind::Compress {
                        sources,
                        dest_dir,
                        format,
                        error: Some(err.to_string()),
                    };
                    self.input.update(cx, |input, cx| input.trigger_shake(cx));
                    cx.notify();
                    return;
                }
                let output_path = dest_dir.join(file_name);
                let check_path = output_path.clone();
                self.pending_op = true;
                self.op_generation = self.op_generation.wrapping_add(1);
                let gen = self.op_generation;
                cx.notify();

                cx.spawn(async move |this, cx| {
                    let exists = cx
                        .background_executor()
                        .spawn(async move { std::fs::symlink_metadata(&check_path).is_ok() })
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        if this.op_generation != gen {
                            return;
                        }
                        this.pending_op = false;
                        if exists {
                            this.current_dialog = DialogKind::Compress {
                                sources,
                                dest_dir,
                                format,
                                error: Some(
                                    "Já existe um arquivo com esse nome nesta pasta.".to_string(),
                                ),
                            };
                            this.input.update(cx, |input, cx| input.trigger_shake(cx));
                            cx.notify();
                            return;
                        }
                        let password = if format.supports_password() {
                            let raw = this.password_input.read(cx).text().to_string();
                            (!raw.is_empty()).then_some(raw)
                        } else {
                            None
                        };
                        this.password_input.update(cx, |input, cx| input.clear(cx));
                        this.app_state.update(cx, |state, cx| {
                            start_compress(state, sources, output_path, format, password);
                            cx.notify();
                        });
                        this.close(cx);
                    });
                })
                .detach();
            }
            DialogKind::ArchivePassword {
                archive,
                dest_dir,
                policy,
                select_target,
                ..
            } => {
                let archive = archive.clone();
                let dest_dir = dest_dir.clone();
                let policy = *policy;
                let select_target = select_target.clone();
                let password = self.password_input.read(cx).text().to_string();
                self.password_input.update(cx, |input, cx| input.clear(cx));
                if password.is_empty() {
                    self.current_dialog = DialogKind::ArchivePassword {
                        archive,
                        dest_dir,
                        policy,
                        select_target,
                        error: Some("Digite a senha do arquivo.".to_string()),
                    };
                    self.password_input
                        .update(cx, |input, cx| input.trigger_shake(cx));
                    cx.notify();
                    return;
                }
                self.app_state.update(cx, |state, cx| {
                    start_extract(
                        state,
                        archive,
                        dest_dir,
                        policy,
                        Some(password),
                        select_target,
                    );
                    cx.notify();
                });
                self.close(cx);
            }
            DialogKind::CheckingTrash { .. }
            | DialogKind::ReportProblem { .. }
            | DialogKind::None => {}
        }
    }
}

impl DialogsView {
    fn render_open_with_apps(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let container = div()
            .debug_selector(|| "open-with-apps".into())
            .rounded(radius::CONTROL)
            .border_1()
            .border_color(theme.border)
            .bg(theme.bg);
        let Some(rows) = &self.open_with_rows else {
            return container.into_any_element();
        };

        if rows.apps.is_empty() {
            let filter = rows.filter.trim();
            let empty_msg = (!rows.loading).then(|| {
                if filter.is_empty() {
                    "Nenhum aplicativo disponível.".to_string()
                } else {
                    format!("Nenhum aplicativo encontrado para \"{filter}\".")
                }
            });
            return container
                .id("open-with-apps-empty")
                .max_h(OPEN_WITH_LIST_MAX_HEIGHT)
                .overflow_y_scroll()
                .p(space::S4)
                .children(empty_msg.map(|msg| {
                    div()
                        .p(space::S8)
                        .text_body()
                        .text_color(theme.text_muted)
                        .child(msg)
                }))
                .into_any_element();
        }

        let borders = px(2.);
        container
            .h((rows.content_height() + borders).min(OPEN_WITH_LIST_MAX_HEIGHT))
            .flex()
            .flex_row()
            .overflow_hidden()
            .child(
                list(
                    self.open_with_list.clone(),
                    cx.processor(|this, ix, window, cx| this.render_open_with_row(ix, window, cx)),
                )
                .flex_1()
                .h_full(),
            )
            .child(variable_list_scrollbar(
                self.open_with_list.clone(),
                Rc::clone(&self.open_with_scroll_drag),
                Arc::clone(&rows.row_tops),
                0,
                px(10.),
                theme,
            ))
            .into_any_element()
    }

    fn render_open_with_row(
        &self,
        row_ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(rows) = &self.open_with_rows else {
            return div().into_any_element();
        };
        let Some(&row) = rows.rows.get(row_ix) else {
            return div().into_any_element();
        };
        let theme = Theme::get(cx);
        let content = match row {
            OpenWithRow::Heading { label, pad_top } => div()
                .px(space::S8)
                .pt(pad_top)
                .pb(space::S2)
                .text_label()
                .line_height(LABEL_LINE)
                .text_color(theme.text_muted)
                .child(label)
                .into_any_element(),
            OpenWithRow::NoneRecommended { .. } => div()
                .px(space::S8)
                .py(space::S4)
                .text_body()
                .line_height(BODY_LINE)
                .text_color(theme.text_muted)
                .child(NONE_RECOMMENDED)
                .into_any_element(),
            OpenWithRow::App(ix) => self.render_open_with_app(rows, ix, &theme, window, cx),
        };
        div()
            .h(rows.row_height(row_ix))
            .px(space::S4)
            .pt(OpenWithRows::pad_top(row_ix))
            .pb(OPEN_WITH_ROW_GAP)
            .child(content)
            .into_any_element()
    }

    fn render_open_with_app(
        &self,
        rows: &OpenWithRows,
        ix: usize,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let app = &rows.apps[ix];
        let is_sel = matches!(
            self.current_dialog,
            DialogKind::OpenWith { selected_index, .. } if selected_index == Some(ix)
        );
        let item_handle = &rows.focus_handles[ix];
        let item_focused = item_handle.is_focused(window);
        let app_name = app.name.clone();
        let icon_slot = render_app_icon_slot(
            self.app_icons.get(app.icon_name.as_deref()),
            APP_ICON,
            theme,
        );
        let subtext = rows.subtexts[ix].clone();
        let badges = app_badges(app);
        let subtext_color = if is_sel { theme.text } else { theme.text_muted };
        let badge_fg = if is_sel { theme.text } else { theme.text_muted };
        let entity = cx.entity();
        let entity_key = entity.clone();

        let radio_dot = div()
            .size(px(14.))
            .flex_none()
            .rounded_full()
            .border_1()
            .border_color(if is_sel {
                theme.accent
            } else {
                theme.border_strong
            })
            .bg(if is_sel { theme.accent } else { theme.surface })
            .flex()
            .items_center()
            .justify_center()
            .when(is_sel, |el| {
                el.child(div().size(px(6.)).rounded_full().bg(theme.on_accent))
            });

        div()
            .id(("open-with-app", ix))
            .debug_selector(move || format!("open-with-app-{ix}"))
            .track_focus(item_handle)
            .size_full()
            .px(space::S8)
            .py(APP_ROW_PAD_Y)
            .rounded(radius::CONTROL)
            .border_1()
            .border_color(if item_focused {
                theme.accent
            } else {
                transparent_black().into()
            })
            .bg(if is_sel {
                theme.selection
            } else {
                transparent_black().into()
            })
            .hover(|s| {
                s.bg(if is_sel {
                    theme.selection
                } else {
                    theme.surface_raised
                })
            })
            .cursor_pointer()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(space::S8)
            .text_body()
            .text_color(theme.text)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(space::S8)
                    .min_w_0()
                    .flex_1()
                    .child(radio_dot)
                    .child(icon_slot)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap(space::S2)
                            .child(div().truncate().line_height(NAME_LINE).child(app_name))
                            .when_some(subtext, |col, sub| {
                                col.child(
                                    div()
                                        .truncate()
                                        .text_label()
                                        .line_height(SUBTEXT_LINE)
                                        .text_color(subtext_color)
                                        .child(sub),
                                )
                            }),
                    ),
            )
            .when(!badges.is_empty(), |row| {
                row.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(space::S4)
                        .children(badges.into_iter().map(|badge| {
                            div()
                                .px(space::S4)
                                .py(space::S2)
                                .rounded(radius::PART)
                                .bg(theme.surface)
                                .text_label()
                                .line_height(LABEL_LINE)
                                .text_color(badge_fg)
                                .child(badge)
                        })),
                )
            })
            .on_mouse_down(MouseButton::Left, move |ev, _, cx| {
                cx.stop_propagation();
                entity.update(cx, |this, cx| {
                    this.select_app(ix, cx);
                    if ev.click_count >= 2 {
                        this.submit(cx);
                    }
                });
            })
            .on_key_down(move |ev: &KeyDownEvent, _, cx| {
                if matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                    cx.stop_propagation();
                    entity_key.update(cx, |this, cx| {
                        this.select_app(ix, cx);
                        if ev.keystroke.key == "enter" {
                            this.submit(cx);
                        }
                    });
                }
            })
            .into_any_element()
    }
}

impl Render for DialogsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx);
        if self.current_dialog == DialogKind::None {
            self.was_open = false;
            self.confirm_hovered = false;
            return div();
        }

        let now = Instant::now();
        let reduced = is_reduced_motion(self.app_state.read(cx).settings.motion_preference);
        if !self.was_open {
            self.was_open = true;
            self.motion
                .set_immediate(DialogMotionKey::ModalOpen, 0.0, MotionKind::MovementOrScale);
        }

        let open_t = self.motion.step_scalar(
            DialogMotionKey::ModalOpen,
            0.0,
            1.0,
            SETTLE,
            Curve::Linear,
            MotionKind::OpacityOrColor,
            now,
            reduced,
        );
        let confirm_hover_t = self.motion.step_scalar(
            DialogMotionKey::ConfirmHover,
            0.0,
            if self.confirm_hovered { 1.0 } else { 0.0 },
            QUICK,
            Curve::Spring,
            MotionKind::MovementOrScale,
            now,
            reduced,
        );

        let fonts = Fonts::get(cx);
        let is_conflict_dialog =
            matches!(self.current_dialog, DialogKind::ConflictResolution { .. });
        let is_delete_dialog = matches!(self.current_dialog, DialogKind::ConfirmDelete { .. });
        let is_empty_trash_dialog =
            matches!(self.current_dialog, DialogKind::ConfirmEmptyTrash { .. });
        let is_restore_conflict_dialog =
            matches!(self.current_dialog, DialogKind::RestoreConflict { .. });
        let is_checking_trash = matches!(self.current_dialog, DialogKind::CheckingTrash { .. });
        let is_trash_dialog = matches!(self.current_dialog, DialogKind::ConfirmTrash { .. });
        let is_open_with = matches!(self.current_dialog, DialogKind::OpenWith { .. });
        let is_confirm_exec = matches!(self.current_dialog, DialogKind::ConfirmExecutable { .. });
        let is_compress_dialog = matches!(self.current_dialog, DialogKind::Compress { .. });
        let is_archive_password = matches!(self.current_dialog, DialogKind::ArchivePassword { .. });
        let is_report_problem = matches!(self.current_dialog, DialogKind::ReportProblem { .. });
        let is_destructive_dialog = is_delete_dialog || is_empty_trash_dialog;

        let (title, error_msg, is_input_dialog, prompt_text) = match &self.current_dialog {
            DialogKind::NewFolder { error, .. } => ("Nova pasta", error.clone(), true, None),
            DialogKind::NewFile { error, .. } => ("Novo arquivo", error.clone(), true, None),
            DialogKind::Rename { error, .. } => ("Renomear item", error.clone(), true, None),
            DialogKind::CheckingTrash { locations } => {
                let msg = format!("Para remover {}.", format_item_names(locations));
                ("Verificando a lixeira…", None, false, Some(msg))
            }
            DialogKind::ConfirmTrash { locations } => {
                let msg = format!(
                    "Mover {} para a lixeira do sistema?",
                    format_item_names(locations)
                );
                ("Mover para a lixeira?", None, false, Some(msg))
            }
            DialogKind::ConfirmDelete { locations } => (
                "Excluir permanentemente?",
                None,
                false,
                Some(confirm_delete_message(locations)),
            ),
            DialogKind::ConfirmEmptyTrash { items } => (
                "Esvaziar lixeira?",
                None,
                false,
                Some(confirm_empty_trash_message(items.len())),
            ),
            DialogKind::RestoreConflict {
                item_name,
                destination,
            } => {
                let msg = format!(
                    "{}. Remova ou renomeie o item existente e tente novamente.",
                    format_restore_conflict_message(item_name, destination)
                );
                ("Não foi possível restaurar", None, false, Some(msg))
            }
            DialogKind::ConflictResolution { conflict_name, .. } => {
                let msg = format!(
                    "O destino já possui \"{}\". Escolha uma ação:",
                    conflict_name
                );
                ("Conflito de nome", None, false, Some(msg))
            }
            DialogKind::OpenWith { target_path, .. } => {
                let file_name = target_path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| target_path.to_string_lossy().to_string());
                let msg = format!("Escolha um aplicativo para abrir \"{}\":", file_name);
                ("Abrir com…", None, false, Some(msg))
            }
            DialogKind::ConfirmExecutable { target_path, .. } => {
                let file_name = target_path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| target_path.to_string_lossy().to_string());
                let msg = format!(
                    "O arquivo \"{}\" é um programa executável. Deseja executá-lo?",
                    file_name
                );
                ("Executar arquivo?", None, false, Some(msg))
            }
            DialogKind::ReportProblem { report, error } => {
                let msg = match (report, error) {
                    (_, Some(err)) => err.clone(),
                    (Some(report), None) => format!(
                        "O relatório foi salvo em {} com a versão, os dados do sistema e o fim do \
                         log. Servidores salvos e o seu usuário foram ocultados, mas nomes de \
                         arquivos podem aparecer. Revise-o e depois anexe-o à issue: nada é \
                         enviado automaticamente.",
                        report.path.display()
                    ),
                    (None, None) => "Preparando o relatório…".to_string(),
                };
                ("Relatar problema", None, false, Some(msg))
            }
            DialogKind::Compress {
                sources,
                dest_dir,
                error,
                ..
            } => {
                let title = if sources.len() == 1 {
                    "Compactar"
                } else {
                    "Compactar itens"
                };
                let dest_name = dest_dir
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| dest_dir.to_string_lossy().to_string());
                let count_label = if sources.len() == 1 {
                    "1 item".to_string()
                } else {
                    format!("{} itens", sources.len())
                };
                let msg = format!("Criar arquivo compactado com {count_label} em \"{dest_name}\".");
                (title, error.clone(), false, Some(msg))
            }
            DialogKind::ArchivePassword { archive, error, .. } => {
                let file_name = archive
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| archive.to_string_lossy().to_string());
                let msg = format!("O arquivo \"{file_name}\" é protegido por senha.");
                ("Senha necessária", error.clone(), false, Some(msg))
            }
            DialogKind::None => ("", None, false, None),
        };

        let trash_icon = if is_destructive_dialog || is_trash_dialog || is_checking_trash {
            Some(animated_icon(
                IconName::Trash,
                IconMotion::State(confirm_hover_t),
                theme.on_accent,
            ))
        } else {
            None
        };

        self.focus_order.clear();
        let header_close_handle = self.ensure_focus_handle(DialogFocusKey::HeaderClose, cx);
        let header_close_focused = header_close_handle.is_focused(window);

        if is_input_dialog {
            self.register_focus(&self.input.read(cx).focus_handle);
        }

        let open_with_section = if let DialogKind::OpenWith {
            mime_info,
            show_hidden,
            set_as_default,
            remember_custom,
            error,
            ..
        } = &self.current_dialog
        {
            let mime_info = mime_info.clone();
            let (show_hidden, set_as_default) = (*show_hidden, *set_as_default);
            let remember_custom = *remember_custom;
            let error = error.clone();
            let has_custom_cmd = !self.input.read(cx).text().trim().is_empty();
            let show_hidden_t = self.motion.step_scalar(
                DialogMotionKey::ShowHiddenCheck,
                0.0,
                if show_hidden { 1.0 } else { 0.0 },
                QUICK,
                Curve::Spring,
                MotionKind::MovementOrScale,
                now,
                reduced,
            );
            let set_default_t = self.motion.step_scalar(
                DialogMotionKey::SetDefaultCheck,
                0.0,
                if set_as_default { 1.0 } else { 0.0 },
                QUICK,
                Curve::Spring,
                MotionKind::MovementOrScale,
                now,
                reduced,
            );
            let remember_custom_t = self.motion.step_scalar(
                DialogMotionKey::RememberCustomCheck,
                0.0,
                if remember_custom { 1.0 } else { 0.0 },
                QUICK,
                Curve::Spring,
                MotionKind::MovementOrScale,
                now,
                reduced,
            );

            let has_active_default = mime_info.as_ref().is_some_and(|m| {
                m.configured_default_id.is_some() && !m.configured_default_missing
            });
            let missing_default_id = mime_info.as_ref().and_then(|m| {
                m.configured_default_missing
                    .then(|| m.configured_default_id.clone())
                    .flatten()
            });
            let mime_label = mime_info.as_ref().map(|m| m.mime.clone());

            self.register_focus(&self.filter_input.read(cx).focus_handle);

            let show_hidden_h = self.ensure_focus_handle(DialogFocusKey::ShowHidden, cx);
            self.register_focus(&show_hidden_h);
            let show_hidden_focused = show_hidden_h.is_focused(window);
            let e_hidden = cx.entity();
            let e_hidden_key = e_hidden.clone();

            let remove_default_el = if has_active_default {
                let h = self.ensure_focus_handle(DialogFocusKey::RemoveDefault, cx);
                self.register_focus(&h);
                let focused = h.is_focused(window);
                let e_rm = cx.entity();
                Some(ui_button(
                    "open-with-remove-default",
                    "Remover padrão",
                    UiButtonTone::Ghost,
                    &h,
                    focused,
                    &theme,
                    move |_, cx| {
                        e_rm.update(cx, |this, cx| this.clear_open_with_default(cx));
                    },
                ))
            } else {
                None
            };

            let is_loading = self.is_loading_open_with_apps();
            self.sync_open_with_rows(cx);
            if let Some(rows) = &self.open_with_rows {
                self.focus_order.extend(rows.focus_handles.iter().cloned());
            }
            let apps_el = self.render_open_with_apps(&theme, cx);

            self.register_focus(&self.input.read(cx).focus_handle);

            let remember_custom_el = if has_custom_cmd {
                let h = self.ensure_focus_handle(DialogFocusKey::RememberCustom, cx);
                self.register_focus(&h);
                let focused = h.is_focused(window);
                let e_rc = cx.entity();
                let e_rc_key = e_rc.clone();
                Some(
                    div()
                        .track_focus(&h)
                        .p(space::S4)
                        .rounded(radius::CONTROL)
                        .border_1()
                        .border_color(if focused {
                            theme.accent
                        } else {
                            transparent_black().into()
                        })
                        .child(
                            animated_checkbox_row(
                                "open-with-remember-custom",
                                remember_custom_t,
                                "Lembrar na lista Abrir com",
                                &theme,
                                reduced,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                move |_, _, cx| {
                                    cx.stop_propagation();
                                    e_rc.update(cx, |this, cx| {
                                        this.toggle_open_with_remember_custom(cx)
                                    });
                                },
                            ),
                        )
                        .on_key_down(move |ev: &KeyDownEvent, _, cx| {
                            if matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                                cx.stop_propagation();
                                e_rc_key.update(cx, |this, cx| {
                                    this.toggle_open_with_remember_custom(cx);
                                });
                            }
                        }),
                )
            } else {
                None
            };

            let set_default_el = if mime_label.is_some() {
                let h = self.ensure_focus_handle(DialogFocusKey::SetDefault, cx);
                self.register_focus(&h);
                let focused = h.is_focused(window);
                let e_sd = cx.entity();
                let e_sd_key = e_sd.clone();
                Some(
                    div()
                        .track_focus(&h)
                        .p(space::S4)
                        .rounded(radius::CONTROL)
                        .border_1()
                        .border_color(if focused {
                            theme.accent
                        } else {
                            transparent_black().into()
                        })
                        .child(
                            animated_checkbox_row(
                                "open-with-set-default",
                                set_default_t,
                                "Sempre usar este aplicativo para este tipo de arquivo",
                                &theme,
                                reduced,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                move |_, _, cx| {
                                    cx.stop_propagation();
                                    e_sd.update(cx, |this, cx| {
                                        this.toggle_open_with_set_as_default(cx)
                                    });
                                },
                            ),
                        )
                        .on_key_down(move |ev: &KeyDownEvent, _, cx| {
                            if matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                                cx.stop_propagation();
                                e_sd_key.update(cx, |this, cx| {
                                    this.toggle_open_with_set_as_default(cx);
                                });
                            }
                        }),
                )
            } else {
                None
            };

            Some(
                div()
                    .flex()
                    .flex_col()
                    .gap(space::S8)
                    .when_some(mime_label, |col, mime| {
                        col.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(space::S8)
                                .child(
                                    div()
                                        .text_label()
                                        .text_color(theme.text_muted)
                                        .child("Tipo detectado:"),
                                )
                                .child(
                                    div()
                                        .px(space::S8)
                                        .py(space::S2)
                                        .rounded(radius::PART)
                                        .border_1()
                                        .border_color(theme.border)
                                        .bg(theme.surface_raised)
                                        .text_data(&fonts)
                                        .text_color(theme.text)
                                        .child(mime),
                                ),
                        )
                    })
                    .when_some(missing_default_id, |col, missing_id| {
                        col.child(
                            div()
                                .px(space::S8)
                                .py(space::S4)
                                .rounded(radius::CONTROL)
                                .border_1()
                                .border_color(theme.warning)
                                .bg(theme.surface_raised)
                                .text_label()
                                .text_color(theme.warning)
                                .child(format!(
                                    "Aviso: o padrão anterior ({missing_id}) não existe mais. Escolha um novo aplicativo."
                                )),
                        )
                    })
                    .child(self.filter_input.clone())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(space::S8)
                            .child(
                                div()
                                    .track_focus(&show_hidden_h)
                                    .p(space::S4)
                                    .rounded(radius::CONTROL)
                                    .border_1()
                                    .border_color(if show_hidden_focused {
                                        theme.accent
                                    } else {
                                        transparent_black().into()
                                    })
                                    .child(
                                        animated_checkbox_row(
                                            "open-with-show-hidden",
                                            show_hidden_t,
                                            "Mostrar aplicativos ocultos",
                                            &theme,
                                            reduced,
                                        )
                                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                            cx.stop_propagation();
                                            e_hidden.update(cx, |this, cx| {
                                                this.toggle_open_with_show_hidden(cx);
                                            });
                                        }),
                                    )
                                    .on_key_down(move |ev: &KeyDownEvent, _, cx| {
                                        if matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                                            cx.stop_propagation();
                                            e_hidden_key.update(cx, |this, cx| {
                                                this.toggle_open_with_show_hidden(cx);
                                            });
                                        }
                                    }),
                            )
                            .children(remove_default_el),
                    )
                    .when(is_loading, |col| {
                        col.child(
                            div()
                                .text_body()
                                .text_color(theme.text_muted)
                                .child("Carregando aplicativos..."),
                        )
                    })
                    .child(apps_el)
                    .child(
                        div()
                            .text_label()
                            .text_color(theme.text_muted)
                            .child("Ou informe um comando / executável personalizado:"),
                    )
                    .child(self.input.clone())
                    .children(remember_custom_el)
                    .children(set_default_el)
                    .when_some(error, |col, err| {
                        col.child(div().text_label().text_color(theme.danger).child(err))
                    }),
            )
        } else {
            None
        };

        let confirm_exec_section = if let DialogKind::ConfirmExecutable {
            kind,
            needs_exec_bit,
            remember_run,
            error,
            ..
        } = &self.current_dialog
        {
            let (kind, needs_exec_bit, remember_run) = (*kind, *needs_exec_bit, *remember_run);
            let error = error.clone();
            let remember_run_t = self.motion.step_scalar(
                DialogMotionKey::RememberRunCheck,
                0.0,
                if remember_run { 1.0 } else { 0.0 },
                QUICK,
                Curve::Spring,
                MotionKind::MovementOrScale,
                now,
                reduced,
            );
            let show_perm_warning = needs_exec_bit && kind != ExecutableKind::WindowsExecutable;
            let remember_h = self.ensure_focus_handle(DialogFocusKey::RememberRun, cx);
            self.register_focus(&remember_h);
            let remember_focused = remember_h.is_focused(window);
            let e_rem = cx.entity();
            let e_rem_key = e_rem.clone();

            Some(
                div()
                    .flex()
                    .flex_col()
                    .gap(space::S8)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(space::S8)
                            .child(
                                div()
                                    .text_label()
                                    .text_color(theme.text_muted)
                                    .child("Tipo:"),
                            )
                            .child(
                                div()
                                    .px(space::S8)
                                    .py(space::S2)
                                    .rounded(radius::PART)
                                    .border_1()
                                    .border_color(theme.border)
                                    .bg(theme.surface_raised)
                                    .text_label()
                                    .text_color(theme.text)
                                    .child(executable_kind_label(kind)),
                            ),
                    )
                    .when(show_perm_warning, |col| {
                        col.child(
                            div()
                                .px(space::S8)
                                .py(space::S4)
                                .rounded(radius::CONTROL)
                                .border_1()
                                .border_color(theme.warning)
                                .bg(theme.surface_raised)
                                .text_label()
                                .text_color(theme.warning)
                                .child(
                                    "Aviso: este arquivo não tem permissão de execução. A permissão será concedida antes de executar.",
                                ),
                        )
                    })
                    .child(
                        div()
                            .track_focus(&remember_h)
                            .p(space::S4)
                            .rounded(radius::CONTROL)
                            .border_1()
                            .border_color(if remember_focused {
                                theme.accent
                            } else {
                                transparent_black().into()
                            })
                            .child(
                                animated_checkbox_row(
                                    "confirm-exec-remember",
                                    remember_run_t,
                                    "Lembrar escolha (executar sempre)",
                                    &theme,
                                    reduced,
                                )
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    cx.stop_propagation();
                                    e_rem.update(cx, |this, cx| this.toggle_remember_run(cx));
                                }),
                            )
                            .on_key_down(move |ev: &KeyDownEvent, _, cx| {
                                if matches!(ev.keystroke.key.as_str(), "enter" | "space") {
                                    cx.stop_propagation();
                                    e_rem_key.update(cx, |this, cx| this.toggle_remember_run(cx));
                                }
                            }),
                    )
                    .when_some(error, |col, err| {
                        col.child(div().text_label().text_color(theme.danger).child(err))
                    }),
            )
        } else {
            None
        };

        let compress_section =
            if let DialogKind::Compress { format, error, .. } = &self.current_dialog {
                let format = *format;
                let error = error.clone();
                let mut pills = Vec::with_capacity(DIALOG_COMPRESS_FORMATS.len());
                for (ix, &fmt) in DIALOG_COMPRESS_FORMATS.iter().enumerate() {
                    let handle = self.ensure_focus_handle(DialogFocusKey::CompressFormat(ix), cx);
                    self.register_focus(&handle);
                    let focused = handle.is_focused(window);
                    let entity = cx.entity();
                    pills.push(ui_option_pill(
                        ("dialog-compress-format", ix),
                        format!(".{}", fmt.extension()),
                        format == fmt,
                        focused,
                        &handle,
                        &theme,
                        move |_, cx| {
                            entity.update(cx, |this, cx| this.set_compress_format(fmt, cx));
                        },
                    ));
                }
                self.register_focus(&self.input.read(cx).focus_handle);
                let show_password = format.supports_password();
                if show_password {
                    self.register_focus(&self.password_input.read(cx).focus_handle);
                }
                Some(
                    div()
                        .flex()
                        .flex_col()
                        .gap(space::S8)
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(space::S4)
                                .child(
                                    div()
                                        .text_label()
                                        .text_color(theme.text_muted)
                                        .child("Formato"),
                                )
                                .child(div().flex().flex_wrap().gap(space::S4).children(pills)),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(space::S4)
                                .child(
                                    div()
                                        .text_label()
                                        .text_color(theme.text_muted)
                                        .child("Nome do arquivo"),
                                )
                                .child(self.input.clone()),
                        )
                        .when(show_password, |col| {
                            col.child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(space::S4)
                                    .child(
                                        div()
                                            .text_label()
                                            .text_color(theme.text_muted)
                                            .child("Senha (opcional)"),
                                    )
                                    .child(self.password_input.clone()),
                            )
                        })
                        .when_some(error, |col, err| {
                            col.child(div().text_label().text_color(theme.danger).child(err))
                        }),
                )
            } else {
                None
            };

        let archive_password_section =
            if let DialogKind::ArchivePassword { error, .. } = &self.current_dialog {
                let error = error.clone();
                self.register_focus(&self.password_input.read(cx).focus_handle);
                Some(
                    div()
                        .flex()
                        .flex_col()
                        .gap(space::S4)
                        .child(self.password_input.clone())
                        .when_some(error, |col, err| {
                            col.child(div().text_label().text_color(theme.danger).child(err))
                        }),
                )
            } else {
                None
            };

        let actions_row = if is_conflict_dialog {
            let cancel_h = self.ensure_focus_handle(DialogFocusKey::Cancel, cx);
            self.register_focus(&cancel_h);
            let skip_h = self.ensure_focus_handle(DialogFocusKey::Skip, cx);
            self.register_focus(&skip_h);
            let keep_h = self.ensure_focus_handle(DialogFocusKey::KeepBoth, cx);
            self.register_focus(&keep_h);
            let replace_h = self.ensure_focus_handle(DialogFocusKey::Replace, cx);
            self.register_focus(&replace_h);

            let e_cancel = cx.entity();
            let e_skip = cx.entity();
            let e_keep = cx.entity();
            let e_replace = cx.entity();

            div()
                .flex()
                .flex_row()
                .justify_end()
                .gap(space::S8)
                .child(ui_button(
                    "dialog-conflict-cancel",
                    "Cancelar",
                    UiButtonTone::Ghost,
                    &cancel_h,
                    cancel_h.is_focused(window),
                    &theme,
                    move |_, cx| {
                        e_cancel.update(cx, |this, cx| this.close(cx));
                    },
                ))
                .child(ui_button(
                    "dialog-conflict-skip",
                    "Ignorar",
                    UiButtonTone::Secondary,
                    &skip_h,
                    skip_h.is_focused(window),
                    &theme,
                    move |_, cx| {
                        e_skip.update(cx, |this, cx| {
                            this.resolve_conflict(ConflictPolicy::Skip, cx);
                        });
                    },
                ))
                .child(ui_button(
                    "dialog-conflict-keep",
                    "Manter ambos",
                    UiButtonTone::Secondary,
                    &keep_h,
                    keep_h.is_focused(window),
                    &theme,
                    move |_, cx| {
                        e_keep.update(cx, |this, cx| {
                            this.resolve_conflict(ConflictPolicy::KeepBoth, cx);
                        });
                    },
                ))
                .child(ui_button(
                    "dialog-conflict-replace",
                    "Substituir",
                    UiButtonTone::Primary,
                    &replace_h,
                    replace_h.is_focused(window),
                    &theme,
                    move |_, cx| {
                        e_replace.update(cx, |this, cx| {
                            this.resolve_conflict(ConflictPolicy::Replace, cx);
                        });
                    },
                ))
        } else if let DialogKind::ConfirmExecutable {
            target_path,
            kind,
            needs_exec_bit,
            ..
        } = &self.current_dialog
        {
            let target_path = target_path.clone();
            let needs_exec_bit = *needs_exec_bit;
            let is_windows = *kind == ExecutableKind::WindowsExecutable;
            let run_label = if needs_exec_bit && !is_windows {
                "Dar permissão e executar"
            } else {
                "Executar"
            };
            let cancel_h = self.ensure_focus_handle(DialogFocusKey::Cancel, cx);
            self.register_focus(&cancel_h);
            let open_with_h = self.ensure_focus_handle(DialogFocusKey::OpenWithBtn, cx);
            self.register_focus(&open_with_h);
            let terminal_h = if !is_windows {
                let h = self.ensure_focus_handle(DialogFocusKey::RunInTerminal, cx);
                self.register_focus(&h);
                Some(h)
            } else {
                None
            };
            let run_h = self.ensure_focus_handle(DialogFocusKey::RunExec, cx);
            self.register_focus(&run_h);

            let e_cancel = cx.entity();
            let e_open_with = cx.entity();
            let e_term = cx.entity();
            let e_run = cx.entity();

            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .justify_end()
                .gap(space::S8)
                .child(ui_button(
                    "dialog-exec-cancel",
                    "Cancelar",
                    UiButtonTone::Ghost,
                    &cancel_h,
                    cancel_h.is_focused(window),
                    &theme,
                    move |_, cx| {
                        e_cancel.update(cx, |this, cx| this.close(cx));
                    },
                ))
                .child(
                    ui_button(
                        "dialog-exec-open-with",
                        "Abrir com…",
                        UiButtonTone::Secondary,
                        &open_with_h,
                        open_with_h.is_focused(window),
                        &theme,
                        move |_, cx| {
                            let target = target_path.clone();
                            e_open_with.update(cx, |this, cx| this.open_open_with(target, cx));
                        },
                    )
                    .debug_selector(|| "dialog-exec-open-with".into()),
                )
                .when_some(terminal_h, |row, h| {
                    let focused = h.is_focused(window);
                    row.child(
                        ui_button(
                            "dialog-exec-terminal",
                            "Executar no terminal",
                            UiButtonTone::Secondary,
                            &h,
                            focused,
                            &theme,
                            move |_, cx| {
                                e_term.update(cx, |this, cx| this.run_executable(true, cx));
                            },
                        )
                        .debug_selector(|| "dialog-exec-terminal".into()),
                    )
                })
                .child(
                    ui_button(
                        "dialog-exec-run",
                        run_label,
                        UiButtonTone::Primary,
                        &run_h,
                        run_h.is_focused(window),
                        &theme,
                        move |_, cx| {
                            e_run.update(cx, |this, cx| this.run_executable(false, cx));
                        },
                    )
                    .debug_selector(|| "dialog-exec-run".into()),
                )
        } else if let DialogKind::ReportProblem { report, .. } = &self.current_dialog {
            let report = report.clone();
            let close_h = self.ensure_focus_handle(DialogFocusKey::Cancel, cx);
            self.register_focus(&close_h);
            let review_h = self.ensure_focus_handle(DialogFocusKey::ReviewReport, cx);
            let issue_h = self.ensure_focus_handle(DialogFocusKey::Confirm, cx);
            if report.is_some() {
                self.register_focus(&review_h);
                self.register_focus(&issue_h);
            }
            let e_close = cx.entity();
            let e_review = cx.entity();

            div()
                .flex()
                .flex_row()
                .justify_end()
                .gap(space::S8)
                .child(ui_button(
                    "dialog-report-close",
                    "Fechar",
                    UiButtonTone::Ghost,
                    &close_h,
                    close_h.is_focused(window),
                    &theme,
                    move |_, cx| {
                        e_close.update(cx, |this, cx| this.close(cx));
                    },
                ))
                .when_some(report, |row, SavedReport { path, issue_url }| {
                    row.child(
                        ui_button(
                            "dialog-report-review",
                            "Revisar relatório",
                            UiButtonTone::Secondary,
                            &review_h,
                            review_h.is_focused(window),
                            &theme,
                            move |_, cx| {
                                let path = path.clone();
                                e_review.update(cx, |this, cx| this.review_report(path, cx));
                            },
                        )
                        .debug_selector(|| "dialog-report-review".into()),
                    )
                    .child(
                        ui_button(
                            "dialog-report-issue",
                            "Abrir issue no GitHub",
                            UiButtonTone::Primary,
                            &issue_h,
                            issue_h.is_focused(window),
                            &theme,
                            move |_, cx| cx.open_url(&issue_url),
                        )
                        .debug_selector(|| "dialog-report-issue".into()),
                    )
                })
        } else {
            let cancel_h = if !is_restore_conflict_dialog {
                let h = self.ensure_focus_handle(DialogFocusKey::Cancel, cx);
                self.register_focus(&h);
                Some(h)
            } else {
                None
            };
            let confirm_h = self.ensure_focus_handle(DialogFocusKey::Confirm, cx);
            if !is_checking_trash {
                self.register_focus(&confirm_h);
            }
            let confirm_focused = confirm_h.is_focused(window);

            let confirm_label = if is_delete_dialog || is_checking_trash {
                "Excluir permanentemente"
            } else if is_empty_trash_dialog {
                "Esvaziar lixeira"
            } else if is_restore_conflict_dialog {
                "OK"
            } else if is_open_with {
                "Abrir"
            } else if is_compress_dialog {
                "Compactar"
            } else if is_archive_password {
                "Extrair"
            } else {
                "Confirmar"
            };
            let confirm_tone = if is_destructive_dialog {
                UiButtonTone::Danger
            } else {
                UiButtonTone::Primary
            };

            let e_cancel = cx.entity();
            let e_confirm = cx.entity();

            div()
                .flex()
                .flex_row()
                .justify_end()
                .gap(space::S8)
                .when_some(cancel_h, |row, h| {
                    let focused = h.is_focused(window);
                    row.child(
                        ui_button(
                            "dialog-cancel-btn",
                            "Cancelar",
                            UiButtonTone::Ghost,
                            &h,
                            focused,
                            &theme,
                            move |_, cx| {
                                e_cancel.update(cx, |this, cx| this.close(cx));
                            },
                        )
                        .debug_selector(|| "dialog-cancel-btn".into()),
                    )
                })
                .child(
                    ui_button(
                        "dialog-confirm-btn",
                        confirm_label,
                        confirm_tone,
                        &confirm_h,
                        confirm_focused,
                        &theme,
                        move |_, cx| {
                            e_confirm.update(cx, |this, cx| {
                                this.confirm_hovered = false;
                                if is_delete_dialog {
                                    this.confirm_permanent_delete(cx);
                                } else if is_empty_trash_dialog {
                                    this.confirm_empty_trash(cx);
                                } else {
                                    this.submit(cx);
                                }
                            });
                        },
                    )
                    .children(trash_icon.map(|icon| {
                        div()
                            .debug_selector(|| "dialog-confirm-icon".into())
                            .child(icon)
                    }))
                    .debug_selector(|| "dialog-confirm-btn".into())
                    // Keeps "Cancelar" away from where either prompt will have its confirm button,
                    // so that a click already on its way when the prompt arrives confirms nothing.
                    .when(is_checking_trash, |button| button.invisible())
                    .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                        this.confirm_hovered = *hovered;
                        cx.notify();
                    })),
                )
        };

        let card_width = if is_confirm_exec {
            px(520.)
        } else if is_open_with || is_compress_dialog || is_report_problem {
            px(480.)
        } else if is_conflict_dialog {
            px(460.)
        } else {
            px(420.)
        };
        let e_header_close = cx.entity();
        self.register_focus(&header_close_handle);

        request_frame_if_active(self.motion.has_active(now, reduced), window);

        let card = modal_card_shell("dialogs-modal-card", card_width, theme.border, &theme)
            .p(space::S16)
            .gap(space::S12)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(space::S8)
                    .child(div().text_title().text_color(theme.text).child(title))
                    .child(ui_icon_button(
                        "dialog-header-close",
                        IconName::Close,
                        theme.text_muted,
                        &header_close_handle,
                        header_close_focused,
                        &theme,
                        move |_, cx| {
                            e_header_close.update(cx, |this, cx| this.close(cx));
                        },
                    )),
            )
            .children(
                prompt_text
                    .map(|prompt| div().text_body().text_color(theme.text_muted).child(prompt)),
            )
            .children(if is_input_dialog {
                Some(
                    div()
                        .flex()
                        .flex_col()
                        .gap(space::S4)
                        .child(self.input.clone())
                        .children(
                            error_msg
                                .map(|err| div().text_label().text_color(theme.danger).child(err)),
                        ),
                )
            } else {
                None
            })
            .children(open_with_section)
            .children(confirm_exec_section)
            .children(compress_section)
            .children(archive_password_section)
            .child(actions_row)
            .into_any_element();

        div()
            .absolute()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(modal_scrim_color(&theme, open_t))
            .occlude()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .child(wrap_modal_card_entrance(card, card_width, open_t, reduced))
    }
}
