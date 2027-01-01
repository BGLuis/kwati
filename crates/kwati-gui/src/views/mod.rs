pub mod context_menu;
pub mod dialogs;
pub mod drag_drop;
pub mod header_view;
pub mod jobs_view;
pub mod list_view;
pub mod network_view;
pub mod path_bar;
pub mod preview_info;
pub mod preview_view;
pub mod properties_view;
pub mod remote_dialogs;
pub mod search_view;
pub mod settings_view;
pub mod sidebar_view;
pub mod trash_view;

pub use context_menu::{
    menu_action_icon, ContextMenuAction, ContextMenuEntry, ContextMenuEvent, ContextMenuView,
    FolderMenuState,
};
pub use dialogs::{DialogKind, DialogsView};
pub use drag_drop::{DropOperation, DropRejection};
pub use header_view::{HeaderView, HeaderViewEvent};
pub use jobs_view::JobsView;
pub use list_view::{DragEntries, ListView, ListViewEvent};
pub use network_view::NetworkView;
pub use preview_view::{PreviewView, PreviewViewEvent};
pub use properties_view::{PropertiesTab, PropertiesTarget, PropertiesView, PropertiesViewEvent};
pub use remote_dialogs::{RemoteDialogKind, RemoteDialogsView};
pub use search_view::SearchView;
pub use settings_view::SettingsView;
pub use sidebar_view::{SidebarView, SidebarViewEvent};
pub use trash_view::{TrashView, TrashViewEvent};

use std::collections::HashMap;
use std::time::{Duration, Instant};

use gpui::{
    canvas, div, img, point, prelude::*, px, AnyElement, AnyView, App, Bounds, Context,
    CursorStyle, DragMoveEvent, EmptyView, Entity, KeyDownEvent, MouseDownEvent, ObjectFit,
    PathBuilder, Pixels, Rgba, SharedString, StyleRefinement, Task, Window,
    WindowBackgroundAppearance,
};
use kwati_core::{
    format_date_long, format_size, is_archive_path, suggested_extract_dir, time_until_next_day,
    ConflictPolicy, ConnectionState, Local, Location, SortColumn, SortDirection, TimeZone,
    ViewMode,
};

use crate::actions::archive::start_extract;

use crate::actions::navigation::{
    FocusAddress, SetViewCompact, SetViewDetails, SetViewGrid, ToggleGroupItems,
};
use crate::actions::open_with::{
    executable_kind, launch_application, launch_executable, OpenWithPicker,
};
use crate::actions::operations::{
    self, apply_undo_result, clear_moved_cut_from_os_clipboard, read_clipboard, run_undo_step,
    write_clipboard,
};
use crate::actions::remote_sync::RemotePollerHost;
use crate::actions::{
    DisconnectRemote, ManageServers, OpenProperties, OpenSettings, ReconnectRemote, RefreshListing,
    ReportProblem, TogglePreview, ToggleSidebar,
};
use crate::components::{cycle_focus_handles, Ellipsize, Tooltip};
use crate::layout::{
    sheet_left_margin, PanelLayout, PREVIEW_DEFAULT, SHEET_BORDER, SHEET_MARGIN, SIDEBAR_DEFAULT,
};
use crate::logging;
use crate::motion::{
    color_lerp, is_reduced_motion, lerp_f32, request_frame_if_active, Curve, MotionKind,
    ScalarTransition, SETTLE, STATUS_POP_START_SCALE,
};
use crate::state::AppState;
use crate::theme::Theme;
use crate::tokens::{radius, size, space, Fonts, TextRole};
use crate::views::network_view::ROW_HEIGHT;
use crate::views::search_view::ToggleSearch;

#[derive(Clone, PartialEq, Eq)]
struct StatusSummaryKey {
    listing_revision: u64,
    selection_revision: u64,
    trash_active: bool,
    view_mode: ViewMode,
    sort_column: SortColumn,
    sort_direction: SortDirection,
    show_hidden: bool,
}

/// A timer of zero is ready at once, so waiting on it in a loop would never yield the UI thread.
const MIN_MIDNIGHT_WAIT: Duration = Duration::from_secs(1);

const NETWORK_ROW_BORDER: Pixels = px(1.);

/// The narrowest the view details of the status bar are shown: a few letters and an ellipsis.
const STATUS_DETAILS_MIN: Pixels = px(40.);

/// The root shell view of kwati-gui.
pub struct MainView {
    pub app_state: Entity<AppState>,
    pub header: Entity<HeaderView>,
    pub sidebar: Entity<SidebarView>,
    pub list: Entity<ListView>,
    pub trash: Entity<TrashView>,
    pub preview: Entity<PreviewView>,
    pub jobs: Entity<JobsView>,
    pub search: Entity<SearchView>,
    pub network: Entity<NetworkView>,
    pub dialogs: Entity<DialogsView>,
    pub properties: Entity<PropertiesView>,
    pub remote_dialogs: Entity<RemoteDialogsView>,
    pub settings: Entity<SettingsView>,
    pub context_menu: Entity<ContextMenuView>,
    pub remote_sync: Entity<RemotePollerHost>,
    panel_initialized: bool,
    drag_bypass_once: bool,
    last_window_width: Pixels,
    sidebar_width_anim: ScalarTransition,
    preview_width_anim: ScalarTransition,
    last_status_revision: u64,
    status_pop_started_at: Option<Instant>,
    undo_in_flight: bool,
    cached_status_summary: Option<(StatusSummaryKey, u64, String)>,
    applied_window_transparency: bool,
    applied_blur_supported: bool,
    connection_states: HashMap<String, ConnectionState>,
    moved_while_inactive: Vec<Location>,
    /// The last press on the listing was on the connection row over it.
    pressed_network_row: bool,
    _midnight_refresh: Task<()>,
}

impl MainView {
    pub fn new(app_state: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let header = cx.new(|cx| HeaderView::new(app_state.clone(), cx));
        let sidebar = cx.new(|cx| SidebarView::new(app_state.clone(), cx));
        let list = cx.new(|cx| ListView::new(app_state.clone(), cx));
        let trash = cx.new(|cx| TrashView::new(app_state.clone(), cx));
        let preview = cx.new(|cx| PreviewView::new(app_state.clone(), cx));
        let jobs = cx.new(|cx| JobsView::new(app_state.clone(), cx));
        let search = cx.new(|cx| SearchView::new(app_state.clone(), cx));
        let network = cx.new(|cx| NetworkView::new(app_state.clone(), cx));
        let dialogs = cx.new(|cx| DialogsView::new(app_state.clone(), cx));
        let properties = cx.new(|cx| PropertiesView::new(app_state.clone(), cx));
        let remote_dialogs = cx.new(|cx| RemoteDialogsView::new(app_state.clone(), cx));
        let settings = cx.new(|cx| SettingsView::new(app_state.clone(), cx));
        let context_menu = cx.new(|cx| ContextMenuView::new(app_state.clone(), cx));
        let remote_sync = cx.new(|cx| RemotePollerHost::new(app_state.clone(), cx));

        let mut was_trash_active = app_state.read(cx).trash_active;
        cx.observe_in(&app_state, window, move |this, app_state, window, cx| {
            let preference = app_state.read(cx).settings.theme;
            Theme::apply(preference, window.appearance(), cx);
            let now_trash_active = app_state.read(cx).trash_active;
            if now_trash_active != was_trash_active {
                was_trash_active = now_trash_active;
                if !this.any_modal_or_search_open(cx) {
                    this.focus_active_content(window, cx);
                }
            }
            this.forget_moved_cut(window, cx);
            let password_prompt =
                app_state.update(cx, |state, _| state.archive_password_prompt.take());
            if let Some(prompt) = password_prompt {
                this.open_dialog(window, cx, |dialogs, cx| {
                    dialogs.open_archive_password(
                        prompt.archive,
                        prompt.dest_dir,
                        prompt.policy,
                        prompt.select_target,
                        prompt.error,
                        cx,
                    );
                });
            }
            cx.notify();
        })
        .detach();

        // The list (or trash view) owns the keyboard whenever no modal or search bar is open; only
        // restore focus on an actual open -> closed transition so unrelated updates do not steal focus.
        let mut dialog_was_open = false;
        cx.observe_in(&dialogs, window, move |this, dialogs, window, cx| {
            let now_open = dialogs.read(cx).current_dialog != DialogKind::None;
            if !dialog_was_open && now_open {
                dialogs.update(cx, |dialogs, cx| dialogs.focus(window, cx));
            } else if dialog_was_open && !now_open {
                if this.properties.read(cx).is_open() {
                    this.properties.update(cx, |props, cx| {
                        props.refresh_current(cx);
                        props.focus(window, cx);
                    });
                } else if !this.any_modal_or_search_open(cx) {
                    this.focus_active_content(window, cx);
                }
            }
            dialog_was_open = now_open;
            cx.notify();
        })
        .detach();

        let mut properties_was_open = false;
        cx.observe_in(&properties, window, move |this, properties, window, cx| {
            let now_open = properties.read(cx).is_open();
            if !properties_was_open && now_open {
                properties.update(cx, |props, cx| props.focus(window, cx));
            } else if properties_was_open && !now_open && !this.any_modal_or_search_open(cx) {
                this.focus_active_content(window, cx);
            }
            properties_was_open = now_open;
            cx.notify();
        })
        .detach();

        let mut remote_was_open = false;
        cx.observe_in(&remote_dialogs, window, move |this, remote, window, cx| {
            let now_open = remote.read(cx).is_open(cx);
            if remote_was_open && !now_open && !this.any_modal_or_search_open(cx) {
                this.focus_active_content(window, cx);
            }
            remote_was_open = now_open;
            cx.notify();
        })
        .detach();

        let mut settings_was_open = false;
        cx.observe_in(&settings, window, move |this, settings, window, cx| {
            let now_open = settings.read(cx).is_open(cx);
            if settings_was_open && !now_open && !this.any_modal_or_search_open(cx) {
                this.focus_active_content(window, cx);
            }
            settings_was_open = now_open;
            cx.notify();
        })
        .detach();

        let mut search_was_active = false;
        cx.observe_in(&search, window, move |this, search, window, cx| {
            let now_active = search.read(cx).is_active();
            if search_was_active && !now_active && !this.any_modal_or_search_open(cx) {
                this.focus_active_content(window, cx);
            }
            search_was_active = now_active;
            cx.notify();
        })
        .detach();

        if app_state.read(cx).trash_active {
            trash.read(cx).focus_handle.focus(window);
        } else {
            list.read(cx).focus_handle.focus(window);
        }
        // Read the appearance from the window: asking the platform (`cx.window_appearance()`)
        // from inside this callback re-borrows gpui's Wayland client and panics.
        cx.observe_window_appearance(window, |this, window, cx| {
            let preference = this.app_state.read(cx).settings.theme;
            Theme::apply(preference, window.appearance(), cx)
        })
        .detach();

        let remote_sync_for_window = remote_sync.clone();
        cx.observe_window_activation(window, move |this, window, cx| {
            let focused = window.is_window_active();
            if focused {
                let moved = std::mem::take(&mut this.moved_while_inactive);
                clear_moved_cut_from_os_clipboard(&moved, cx);
            }
            remote_sync_for_window.update(cx, |host, cx| host.on_window_activation(focused, cx));
        })
        .detach();

        cx.subscribe_in(&header, window, |this, _, event, window, cx| {
            match event {
                HeaderViewEvent::AddressClosed => this.focus_active_content(window, cx),
                HeaderViewEvent::ListHiddenSegments { segments, position } => {
                    if !this.any_blocking_modal_open(cx) {
                        this.context_menu.update(cx, |menu, cx| {
                            menu.open_for_path_segments_at(segments.clone(), *position, window, cx);
                        });
                    }
                }
            }
            cx.notify();
        })
        .detach();

        cx.subscribe_in(&list, window, |this, _, event, window, cx| match event {
            ListViewEvent::OpenContextMenu { position } => {
                if !this.any_blocking_modal_open(cx) {
                    this.context_menu
                        .update(cx, |menu, cx| menu.open_at(*position, window, cx));
                    cx.notify();
                }
            }
            ListViewEvent::DropTransfer {
                sources,
                dest_dir,
                operation,
            } => {
                this.execute_drop_transfer(sources.clone(), dest_dir.clone(), *operation, cx);
            }
            ListViewEvent::OpenExecutablePrompt {
                path,
                kind,
                needs_exec_bit,
            } => {
                let path = path.clone();
                let kind = *kind;
                let needs_exec_bit = *needs_exec_bit;
                this.open_dialog(window, cx, |dialogs, cx| {
                    dialogs.open_confirm_executable(path, kind, needs_exec_bit, cx)
                });
            }
        })
        .detach();

        cx.subscribe_in(&sidebar, window, |this, _, event, window, cx| {
            match event {
                SidebarViewEvent::DropTransfer {
                    sources,
                    dest_dir,
                    operation,
                } => {
                    this.execute_drop_transfer(sources.clone(), dest_dir.clone(), *operation, cx);
                }
                SidebarViewEvent::TrashEntries(locations) => {
                    let locations = locations.clone();
                    this.open_dialog(window, cx, |dialogs, cx| {
                        dialogs.open_remove_confirmation(locations, cx)
                    });
                }
                SidebarViewEvent::OpenPlaceContextMenu {
                    index,
                    is_trash,
                    position,
                } => {
                    if !this.any_blocking_modal_open(cx) {
                        this.context_menu.update(cx, |menu, cx| {
                            menu.open_for_sidebar_place_at(
                                *index, *is_trash, *position, window, cx,
                            );
                        });
                    }
                }
                SidebarViewEvent::OpenDriveContextMenu { index, position } => {
                    if !this.any_blocking_modal_open(cx) {
                        let drive_info = {
                            let sb = this.sidebar.read(cx);
                            sb.volumes.get(*index).map(|vol| {
                                let is_ejecting = sb.is_drive_ejecting(&vol.mount_point);
                                let is_pinned =
                                    this.app_state.read(cx).is_place_pinned(&vol.mount_point);
                                (vol.is_mounted, vol.is_removable, is_ejecting, is_pinned)
                            })
                        };
                        if let Some((is_mounted, is_removable, is_ejecting, is_pinned)) = drive_info
                        {
                            this.context_menu.update(cx, |menu, cx| {
                                menu.open_for_drive_at(
                                    *index,
                                    is_mounted,
                                    is_removable,
                                    is_ejecting,
                                    is_pinned,
                                    *position,
                                    window,
                                    cx,
                                );
                            });
                        }
                    }
                }
                SidebarViewEvent::OpenUnmountedDriveContextMenu { index, position } => {
                    if !this.any_blocking_modal_open(cx) {
                        let drive_info = {
                            let sb = this.sidebar.read(cx);
                            sb.unmounted_drives
                                .get(*index)
                                .map(|d| (sb.is_drive_mounting(&d.id), !d.device.trim().is_empty()))
                        };
                        if let Some((is_mounting, has_device)) = drive_info {
                            this.context_menu.update(cx, |menu, cx| {
                                menu.open_for_unmounted_drive_at(
                                    *index,
                                    is_mounting,
                                    has_device,
                                    *position,
                                    window,
                                    cx,
                                );
                            });
                        }
                    }
                }
                SidebarViewEvent::OpenNetworkShareContextMenu { index, position } => {
                    if !this.any_blocking_modal_open(cx)
                        && this.sidebar.read(cx).network.get(*index).is_some()
                    {
                        this.context_menu.update(cx, |menu, cx| {
                            menu.open_for_network_share_at(*index, *position, window, cx);
                        });
                    }
                }
            }
            cx.notify();
        })
        .detach();

        cx.subscribe_in(&properties, window, |this, _, event, window, cx| {
            match event {
                PropertiesViewEvent::OpenWith(path) => {
                    let path = path.clone();
                    this.open_dialog(window, cx, |dialogs, cx| {
                        dialogs.open_open_with(path, cx);
                    });
                }
                PropertiesViewEvent::MountDrive(drive) => {
                    let drive = drive.clone();
                    this.sidebar
                        .update(cx, |sidebar, cx| sidebar.mount_drive(drive, cx));
                }
                PropertiesViewEvent::EjectDrive { mount_point, name } => {
                    let mp = mount_point.clone();
                    let nm = name.clone();
                    this.sidebar
                        .update(cx, |sidebar, cx| sidebar.eject_drive(mp, nm, cx));
                }
            }
            cx.notify();
        })
        .detach();

        cx.subscribe_in(&preview, window, |this, _, event, window, cx| match event {
            PreviewViewEvent::Open => {
                this.execute_context_menu_action(ContextMenuAction::Open, window, cx)
            }
            PreviewViewEvent::OpenWith => this.open_with_for_selection(window, cx),
        })
        .detach();

        cx.subscribe_in(&trash, window, |this, _, event, window, cx| {
            match event {
                TrashViewEvent::ConfirmEmptyTrash { items } => {
                    let items = items.clone();
                    this.open_dialog(window, cx, |dialogs, cx| {
                        dialogs.open_confirm_empty_trash(items, cx);
                    });
                }
                TrashViewEvent::RestoreConflict {
                    item_name,
                    destination,
                } => {
                    let item_name = item_name.clone();
                    let destination = destination.clone();
                    this.open_dialog(window, cx, |dialogs, cx| {
                        dialogs.open_restore_conflict(item_name, destination, cx);
                    });
                }
            }
            cx.notify();
        })
        .detach();

        cx.subscribe_in(&context_menu, window, |this, _, event, window, cx| {
            match *event {
                ContextMenuEvent::Closed => {
                    if !this.any_modal_or_search_open(cx) {
                        this.focus_active_content(window, cx);
                    }
                }
                ContextMenuEvent::Execute(action) => {
                    this.execute_context_menu_action(action, window, cx);
                }
            }
            cx.notify();
        })
        .detach();

        // An idle window is not rendered, so without this "Hoje" would outlive the day.
        let midnight_refresh = cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(time_until_next_day(Local::now()).max(MIN_MIDNIGHT_WAIT))
                .await;
            let refreshed = this.update(cx, |this, cx| {
                this.app_state.update(cx, |_, cx| cx.notify());
            });
            if refreshed.is_err() {
                break;
            }
        });

        let initial_status_rev = app_state.read(cx).status_revision;
        let initial_transparency = app_state.update(cx, |state, cx| {
            state.sync_frame_background(Some(window), cx);
            state.settings.window_transparency
        });
        let initial_blur_supported = window.supports_background_blur();
        window.set_background_appearance(window_background_appearance(
            initial_transparency,
            initial_blur_supported,
        ));
        Self {
            app_state,
            header,
            sidebar,
            list,
            trash,
            preview,
            jobs,
            search,
            network,
            dialogs,
            properties,
            remote_dialogs,
            settings,
            context_menu,
            remote_sync,
            panel_initialized: false,
            drag_bypass_once: false,
            last_window_width: px(0.),
            sidebar_width_anim: ScalarTransition::settled(
                SIDEBAR_DEFAULT / px(1.),
                MotionKind::MovementOrScale,
            ),
            preview_width_anim: ScalarTransition::settled(
                PREVIEW_DEFAULT / px(1.),
                MotionKind::MovementOrScale,
            ),
            last_status_revision: initial_status_rev,
            status_pop_started_at: None,
            undo_in_flight: false,
            cached_status_summary: None,
            applied_window_transparency: initial_transparency,
            applied_blur_supported: initial_blur_supported,
            connection_states: HashMap::new(),
            moved_while_inactive: Vec::new(),
            pressed_network_row: false,
            _midnight_refresh: midnight_refresh,
        }
    }
}

impl MainView {
    fn focus_active_content(&self, window: &mut Window, cx: &App) {
        if self.app_state.read(cx).trash_active {
            self.trash.read(cx).focus_handle.focus(window);
        } else {
            self.list.read(cx).focus_handle.focus(window);
        }
    }

    /// Takes `Tab` to the buttons of the connection row, which are beside the listing and the
    /// trash and not in them.
    fn on_sheet_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let buttons = self.network.read(cx).tab_order(cx);
        if event.keystroke.key != "tab" || buttons.is_empty() {
            return;
        }
        let mut handles = if self.app_state.read(cx).trash_active {
            self.trash.read(cx).tab_order(cx)
        } else {
            vec![self.list.read(cx).focus_handle.clone()]
        };
        handles.extend(buttons);
        // The field of a rename in progress keeps the keyboard.
        if handles.iter().any(|handle| handle.is_focused(window)) {
            cx.stop_propagation();
            cycle_focus_handles(&handles, event.keystroke.modifiers.shift, window);
        }
    }

    fn any_blocking_modal_open(&self, cx: &App) -> bool {
        self.dialogs.read(cx).current_dialog != DialogKind::None
            || self.properties.read(cx).is_open()
            || self.remote_dialogs.read(cx).is_open(cx)
            || self.settings.read(cx).is_open(cx)
    }

    fn any_modal_or_search_open(&self, cx: &App) -> bool {
        self.any_blocking_modal_open(cx)
            || self.search.read(cx).is_active()
            || self.context_menu.read(cx).is_open()
    }

    // File shortcuts act on the list's selection, so they are ignored while the keyboard is
    // in the address bar, the search field, or a dialog.
    fn list_has_keyboard(&self, window: &Window, cx: &App) -> bool {
        self.list.read(cx).focus_handle.is_focused(window)
    }

    fn selected_locations(&self, cx: &App) -> Vec<Location> {
        self.app_state.read(cx).selected_locations()
    }

    fn current_location(&self, cx: &App) -> Location {
        self.app_state.read(cx).current_location().clone()
    }

    fn resize_panels(&mut self, cx: &mut Context<Self>, resize: impl FnOnce(&mut PanelLayout)) {
        self.app_state.update(cx, |state, cx| {
            let before = state.panels;
            resize(&mut state.panels);
            if state.panels != before {
                cx.notify();
            }
        });
    }

    fn on_sidebar_edge_drag(
        &mut self,
        event: &DragMoveEvent<SidebarEdge>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drag_bypass_once = true;
        let pointer = event.event.position.x - event.bounds.left();
        let width = event.bounds.size.width;
        self.resize_panels(cx, |panels| panels.drag_sidebar(pointer, width));
    }

    fn on_preview_edge_drag(
        &mut self,
        event: &DragMoveEvent<PreviewEdge>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drag_bypass_once = true;
        let pointer = event.bounds.right() - event.event.position.x;
        let width = event.bounds.size.width;
        self.resize_panels(cx, |panels| panels.drag_preview(pointer, width));
    }

    fn on_entries_drag_move(
        &mut self,
        event: &DragMoveEvent<DragEntries>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let viewport = window.viewport_size();
        let pos = event.event.position;
        let edge = px(4.);
        let near_or_outside = pos.x <= edge
            || pos.y <= edge
            || pos.x >= viewport.width - edge
            || pos.y >= viewport.height - edge;
        if !near_or_outside {
            return;
        }
        let local_paths: Vec<std::path::PathBuf> = event
            .drag(cx)
            .items()
            .iter()
            .filter_map(|item| match &item.location {
                Location::Local(p) => Some(p.clone()),
                Location::Remote { .. } => None,
            })
            .collect();
        if local_paths.is_empty() {
            return;
        }
        let copy_mode = drag_drop::is_copy_modifier(event.event.modifiers);
        if cx.start_file_drag(local_paths, !copy_mode) {
            cx.stop_active_drag(window);
        }
    }

    fn set_status(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        self.app_state
            .update(cx, |state, _| state.set_status(message));
        cx.notify();
    }

    fn set_error(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        self.app_state
            .update(cx, |state, _| state.set_error(message));
        cx.notify();
    }

    fn open_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        open: impl FnOnce(&mut DialogsView, &mut Context<DialogsView>),
    ) {
        self.dialogs.update(cx, |dialogs, cx| {
            open(dialogs, cx);
            dialogs.focus(window, cx);
        });
    }

    fn on_copy(&mut self, _: &operations::Copy, window: &mut Window, cx: &mut Context<Self>) {
        self.fill_clipboard(false, window, cx);
    }

    fn on_cut(&mut self, _: &operations::Cut, window: &mut Window, cx: &mut Context<Self>) {
        self.fill_clipboard(true, window, cx);
    }

    fn fill_clipboard(&mut self, is_cut: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.list_has_keyboard(window, cx) {
            return;
        }
        self.copy_selection_to_clipboard(is_cut, cx);
    }

    fn copy_selection_to_clipboard(&mut self, is_cut: bool, cx: &mut Context<Self>) {
        let locations = self.selected_locations(cx);
        if locations.is_empty() {
            return;
        }
        let count = locations.len();
        write_clipboard(locations, is_cut, cx);
        self.notify_cut_changed(cx);
        if is_cut {
            let msg = if count == 1 {
                "1 item recortado".to_string()
            } else {
                format!("{count} itens recortados")
            };
            self.set_status(msg, cx);
        } else {
            let msg = if count == 1 {
                "1 item copiado para a área de transferência".to_string()
            } else {
                format!("{count} itens copiados para a área de transferência")
            };
            self.set_status(msg, cx);
        }
    }

    /// The list dims what is cut, and the clipboard notifies no one.
    fn notify_cut_changed(&self, cx: &mut Context<Self>) {
        self.list.update(cx, |_, cx| cx.notify());
    }

    fn forget_moved_cut(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.app_state.read(cx).moved_sources.is_empty() {
            return;
        }
        let moved = self
            .app_state
            .update(cx, |state, _| std::mem::take(&mut state.moved_sources));
        clear_moved_cut_from_os_clipboard(&moved, cx);
        // On Wayland, another application's selection can only be cleared with keyboard focus.
        if !window.is_window_active() {
            self.moved_while_inactive.extend(moved);
        }
    }

    fn on_paste(&mut self, _: &operations::Paste, window: &mut Window, cx: &mut Context<Self>) {
        if !self.list_has_keyboard(window, cx) {
            return;
        }
        self.paste_into_current(cx);
    }

    fn paste_into_current(&mut self, cx: &mut Context<Self>) {
        let clipboard = read_clipboard(cx);
        self.notify_cut_changed(cx);
        let Some(clipboard) = clipboard else {
            self.set_status("Nada para colar", cx);
            return;
        };
        let dest_dir = self.current_location(cx);
        let operation = if clipboard.is_cut {
            DropOperation::Move
        } else {
            DropOperation::Copy
        };
        self.execute_drop_transfer(clipboard.sources, dest_dir, operation, cx);
    }

    fn execute_drop_transfer(
        &mut self,
        sources: Vec<Location>,
        dest_dir: Location,
        operation: DropOperation,
        cx: &mut Context<Self>,
    ) {
        if sources.is_empty() {
            return;
        }
        self.dialogs.update(cx, |dialogs, cx| {
            dialogs.begin_paste(sources, dest_dir, operation.is_move(), cx);
        });
        cx.notify();
    }

    fn on_trash(&mut self, _: &operations::Trash, window: &mut Window, cx: &mut Context<Self>) {
        self.ask_to_remove(window, cx);
    }

    fn on_delete(&mut self, _: &operations::Delete, window: &mut Window, cx: &mut Context<Self>) {
        self.ask_to_remove(window, cx);
    }

    /// Removal goes to the trash on local disks; permanent deletion is offered directly for
    /// remote servers and non-local volumes where trash is unavailable.
    fn ask_to_remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.list_has_keyboard(window, cx) {
            return;
        }
        self.ask_to_remove_selection(window, cx);
    }

    fn ask_to_remove_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let locations = self.selected_locations(cx);
        if locations.is_empty() {
            return;
        }
        self.open_dialog(window, cx, |dialogs, cx| {
            dialogs.open_remove_confirmation(locations, cx)
        });
    }

    fn on_rename(&mut self, _: &operations::Rename, window: &mut Window, cx: &mut Context<Self>) {
        if !self.list_has_keyboard(window, cx) {
            return;
        }
        self.open_rename_for_selection(window, cx);
    }

    fn open_rename_for_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.list.update(cx, |list, cx| {
            list.begin_rename_selected(window, cx);
        });
    }

    fn on_new_folder(
        &mut self,
        _: &operations::NewFolder,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.list_has_keyboard(window, cx) {
            return;
        }
        self.open_new_folder_in_current(window, cx);
    }

    fn open_new_folder_in_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let parent = self.current_location(cx);
        self.open_dialog(window, cx, |dialogs, cx| {
            dialogs.open_new_folder(parent, cx)
        });
    }

    fn open_new_file_in_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let parent = self.current_location(cx);
        self.open_dialog(window, cx, |dialogs, cx| dialogs.open_new_file(parent, cx));
    }

    fn on_open_with_picker(
        &mut self,
        _: &OpenWithPicker,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.list_has_keyboard(window, cx) {
            return;
        }
        self.open_with_for_selection(window, cx);
    }

    fn open_with_for_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = {
            let state = self.app_state.read(cx);
            let selected = state.selected_locations();
            match (state.selected_entries().as_slice(), selected.as_slice()) {
                ([_entry], [Location::Local(path)]) => Some(path.clone()),
                _ => None,
            }
        };
        if let Some(path) = target {
            self.open_dialog(window, cx, |dialogs, cx| dialogs.open_open_with(path, cx));
        }
    }

    fn launch_context_menu_executable(
        &mut self,
        in_terminal: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = self
            .context_menu
            .read(cx)
            .open_with_target()
            .cloned()
            .or_else(|| {
                let state = self.app_state.read(cx);
                let selected = state.selected_locations();
                match (state.selected_entries().as_slice(), selected.as_slice()) {
                    ([_entry], [Location::Local(path)]) => Some(path.clone()),
                    _ => None,
                }
            });
        self.list.read(cx).focus_handle.focus(window);
        let Some(target) = target else {
            self.set_status("Nenhum executável selecionado", cx);
            return;
        };
        let display_name = target.display().to_string();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let kind = executable_kind(&target);
                    if list_view::path_needs_exec_bit(&target, kind) {
                        return Ok(Some((target, kind)));
                    }
                    launch_executable(&target, in_terminal).map(|()| None)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| match result {
                Ok(None) => {}
                Ok(Some((path, kind))) => this.open_dialog(window, cx, |dialogs, cx| {
                    dialogs.open_confirm_executable(path, kind, true, cx)
                }),
                Err(err) => {
                    this.set_error(format!("Falha ao executar {display_name}: {err}"), cx);
                }
            });
        })
        .detach();
    }

    fn execute_context_menu_action(
        &mut self,
        action: ContextMenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            ContextMenuAction::Open => {
                self.list.update(cx, |list, cx| list.open_selected(cx));
                self.list.read(cx).focus_handle.focus(window);
            }
            ContextMenuAction::RunExecutable => {
                self.launch_context_menu_executable(false, window, cx);
            }
            ContextMenuAction::RunExecutableInTerminal => {
                self.launch_context_menu_executable(true, window, cx);
            }
            ContextMenuAction::OpenWithDialog => {
                if let Some(target) = self.context_menu.read(cx).open_with_target().cloned() {
                    self.open_dialog(window, cx, |dialogs, cx| dialogs.open_open_with(target, cx));
                } else {
                    self.open_with_for_selection(window, cx);
                }
            }
            ContextMenuAction::OpenWithApp(index) => {
                let (target, app) = {
                    let menu = self.context_menu.read(cx);
                    (
                        menu.open_with_target().cloned(),
                        menu.open_with_apps().get(index).cloned(),
                    )
                };
                self.list.read(cx).focus_handle.focus(window);
                if let (Some(target), Some(app)) = (target, app) {
                    let app_name = app.name.clone();
                    cx.spawn(async move |this, cx| {
                        let result = cx
                            .background_executor()
                            .spawn(async move { launch_application(&app, &target) })
                            .await;
                        if let Err(err) = result {
                            let _ = this.update(cx, |this, cx| {
                                this.set_error(format!("Falha ao abrir com {app_name}: {err}"), cx);
                            });
                        }
                    })
                    .detach();
                } else {
                    self.set_status("Nenhum aplicativo selecionado", cx);
                }
            }
            ContextMenuAction::OpenWithOther => {
                let target = self.context_menu.read(cx).open_with_target().cloned();
                self.list.read(cx).focus_handle.focus(window);
                let Some(target) = target else {
                    self.set_status("Nenhum arquivo local selecionado", cx);
                    return;
                };
                let rx = cx.prompt_for_paths(gpui::PathPromptOptions {
                    files: true,
                    directories: false,
                    multiple: false,
                    prompt: Some("Escolher aplicativo".into()),
                });
                cx.spawn(async move |this, cx| {
                    let chosen = match rx.await {
                        Ok(Ok(Some(paths))) => match paths.into_iter().next() {
                            Some(path) => path,
                            None => return,
                        },
                        Ok(Ok(None)) => return,
                        Ok(Err(err)) => {
                            let _ = this.update(cx, |this, cx| {
                                this.set_error(format!("Falha ao escolher aplicativo: {err}"), cx);
                            });
                            return;
                        }
                        Err(_) => return,
                    };
                    let exe = chosen.to_string_lossy().into_owned();
                    let result = cx
                        .background_executor()
                        .spawn(async move {
                            kwati_core::open_with_executable(&exe, &[target.as_path()])
                        })
                        .await;
                    if let Err(err) = result {
                        let _ = this.update(cx, |this, cx| {
                            this.set_error(format!("Falha ao abrir aplicativo: {err}"), cx);
                        });
                    }
                })
                .detach();
            }
            ContextMenuAction::ExtractHere => {
                let selected = self.selected_locations(cx);
                if let [Location::Local(archive)] = selected.as_slice() {
                    if is_archive_path(archive) {
                        let archive = archive.clone();
                        let dest_dir = match &self.app_state.read(cx).current_location {
                            Location::Local(dir) => dir.clone(),
                            Location::Remote { .. } => {
                                self.set_status(
                                    "Extração disponível apenas para arquivos locais.",
                                    cx,
                                );
                                self.list.read(cx).focus_handle.focus(window);
                                return;
                            }
                        };
                        self.app_state.update(cx, |state, cx| {
                            start_extract(
                                state,
                                archive,
                                dest_dir,
                                ConflictPolicy::KeepBoth,
                                None,
                                None,
                            );
                            cx.notify();
                        });
                    } else {
                        self.set_status("O item selecionado não é um arquivo compactado.", cx);
                    }
                } else {
                    self.set_status("Extração disponível apenas para arquivos locais.", cx);
                }
                self.list.read(cx).focus_handle.focus(window);
            }
            ContextMenuAction::ExtractToSubdir => {
                let selected = self.selected_locations(cx);
                if let [Location::Local(archive)] = selected.as_slice() {
                    if is_archive_path(archive) {
                        let archive = archive.clone();
                        let dest_dir = suggested_extract_dir(&archive);
                        let select_target = Some(dest_dir.clone());
                        self.app_state.update(cx, |state, cx| {
                            start_extract(
                                state,
                                archive,
                                dest_dir,
                                ConflictPolicy::KeepBoth,
                                None,
                                select_target,
                            );
                            cx.notify();
                        });
                    } else {
                        self.set_status("O item selecionado não é um arquivo compactado.", cx);
                    }
                } else {
                    self.set_status("Extração disponível apenas para arquivos locais.", cx);
                }
                self.list.read(cx).focus_handle.focus(window);
            }
            ContextMenuAction::Compress => {
                let selected = self.selected_locations(cx);
                if selected.is_empty() {
                    self.list.read(cx).focus_handle.focus(window);
                    return;
                }
                let local_sources: Option<Vec<_>> = selected
                    .iter()
                    .map(|loc| match loc {
                        Location::Local(path) => Some(path.clone()),
                        Location::Remote { .. } => None,
                    })
                    .collect();
                let dest_dir = match &self.app_state.read(cx).current_location {
                    Location::Local(dir) => Some(dir.clone()),
                    Location::Remote { .. } => None,
                };
                if let (Some(sources), Some(dest_dir)) = (local_sources, dest_dir) {
                    self.open_dialog(window, cx, |dialogs, cx| {
                        dialogs.open_compress(sources, dest_dir, cx);
                    });
                } else {
                    self.set_status("Compactação disponível apenas para arquivos locais.", cx);
                    self.list.read(cx).focus_handle.focus(window);
                }
            }
            ContextMenuAction::Rename => self.open_rename_for_selection(window, cx),
            ContextMenuAction::Bookmark => {
                let target = match self.selected_locations(cx).as_slice() {
                    [Location::Local(path)] => Some(path.clone()),
                    [] => match &self.app_state.read(cx).current_location {
                        Location::Local(path) => Some(path.clone()),
                        Location::Remote { .. } => None,
                    },
                    _ => None,
                };
                if let Some(path) = target {
                    let res = self
                        .sidebar
                        .update(cx, |sidebar, cx| sidebar.pin_folder(path, cx));
                    if let Err(err) = res {
                        self.set_error(err, cx);
                    }
                }
                self.list.read(cx).focus_handle.focus(window);
            }
            ContextMenuAction::Copy => {
                self.copy_selection_to_clipboard(false, cx);
                self.list.read(cx).focus_handle.focus(window);
            }
            ContextMenuAction::CopyLocation => {
                let locations = self.selected_locations(cx);
                let locations = if locations.is_empty() {
                    vec![self.current_location(cx)]
                } else {
                    locations
                };
                let text =
                    gpui::file_clipboard::paths_as_text(locations.iter().map(Location::path));
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                let msg = if locations.len() == 1 {
                    "Localização copiada"
                } else {
                    "Localizações copiadas"
                };
                self.app_state
                    .update(cx, |state, _| state.set_completion_status(msg));
                self.list.read(cx).focus_handle.focus(window);
            }
            ContextMenuAction::Cut => {
                self.copy_selection_to_clipboard(true, cx);
                self.list.read(cx).focus_handle.focus(window);
            }
            ContextMenuAction::Paste => {
                self.paste_into_current(cx);
                if !self.any_modal_or_search_open(cx) {
                    self.list.read(cx).focus_handle.focus(window);
                }
            }
            ContextMenuAction::Remove => self.ask_to_remove_selection(window, cx),
            ContextMenuAction::NewFolder => self.open_new_folder_in_current(window, cx),
            ContextMenuAction::NewFile => self.open_new_file_in_current(window, cx),
            ContextMenuAction::Undo => {
                self.trigger_undo(cx);
                self.list.read(cx).focus_handle.focus(window);
            }
            ContextMenuAction::Refresh => {
                self.app_state.update(cx, |state, cx| {
                    state.refresh_current();
                    cx.notify();
                });
                self.list.read(cx).focus_handle.focus(window);
            }
            ContextMenuAction::Properties => {
                self.open_properties_for_selection(window, cx);
            }
            ContextMenuAction::SidebarOpen(index) => {
                self.sidebar
                    .update(cx, |sidebar, cx| sidebar.open_place_at(index, cx));
                self.focus_active_content(window, cx);
            }
            ContextMenuAction::SidebarRename(index) => {
                self.sidebar.update(cx, |sidebar, cx| {
                    sidebar.begin_rename_place(index, window, cx)
                });
            }
            ContextMenuAction::SidebarRemove(index) => {
                let res = self
                    .sidebar
                    .update(cx, |sidebar, cx| sidebar.remove_place_in_state(index, cx));
                if let Err(err) = res {
                    self.set_error(err, cx);
                }
                self.focus_active_content(window, cx);
            }
            ContextMenuAction::SidebarPlaceProperties(index) => {
                let path = self
                    .sidebar
                    .read(cx)
                    .places
                    .get(index)
                    .and_then(|place| place.path().map(std::path::Path::to_path_buf));
                if let Some(path) = path {
                    self.properties.update(cx, |props, cx| {
                        props.open_local_path(path, cx);
                        props.focus(window, cx);
                    });
                }
            }
            ContextMenuAction::DriveOpen(index) => {
                self.sidebar
                    .update(cx, |sidebar, cx| sidebar.open_drive_at(index, cx));
                self.focus_active_content(window, cx);
            }
            ContextMenuAction::DriveCopyLocation(index) => {
                let path = self
                    .sidebar
                    .read(cx)
                    .volumes
                    .get(index)
                    .filter(|v| v.is_mounted)
                    .map(|v| v.mount_point.clone());
                if let Some(path) = path {
                    let text = gpui::file_clipboard::paths_as_text([path.as_path()]);
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                    self.app_state.update(cx, |state, _| {
                        state.set_completion_status("Localização copiada")
                    });
                }
                self.focus_active_content(window, cx);
            }
            ContextMenuAction::DrivePin(index) => {
                let path = self
                    .sidebar
                    .read(cx)
                    .volumes
                    .get(index)
                    .filter(|v| v.is_mounted)
                    .map(|v| v.mount_point.clone());
                if let Some(path) = path {
                    let res = self
                        .sidebar
                        .update(cx, |sidebar, cx| sidebar.pin_folder(path, cx));
                    if let Err(err) = res {
                        self.set_error(err, cx);
                    }
                }
                self.focus_active_content(window, cx);
            }
            ContextMenuAction::DriveEject(index) => {
                self.sidebar
                    .update(cx, |sidebar, cx| sidebar.eject_drive_at(index, cx));
                self.focus_active_content(window, cx);
            }
            ContextMenuAction::DriveProperties(index) => {
                let vol = self.sidebar.read(cx).volumes.get(index).cloned();
                if let Some(vol) = vol {
                    self.properties.update(cx, |props, cx| {
                        props.open_mounted_drive(vol.mount_point, vol.name, vol.is_removable, cx);
                        props.focus(window, cx);
                    });
                }
            }
            ContextMenuAction::UnmountedDriveMount(index) => {
                self.sidebar.update(cx, |sidebar, cx| {
                    sidebar.mount_unmounted_drive_at(index, cx)
                });
                self.focus_active_content(window, cx);
            }
            ContextMenuAction::UnmountedDriveCopyDevice(index) => {
                let device = self
                    .sidebar
                    .read(cx)
                    .unmounted_drives
                    .get(index)
                    .map(|d| d.device.clone())
                    .filter(|d| !d.is_empty());
                if let Some(device) = device {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(device));
                    self.app_state.update(cx, |state, _| {
                        state.set_completion_status("Dispositivo copiado")
                    });
                }
                self.focus_active_content(window, cx);
            }
            ContextMenuAction::UnmountedDriveProperties(index) => {
                let drive = self.sidebar.read(cx).unmounted_drives.get(index).cloned();
                if let Some(drive) = drive {
                    self.properties.update(cx, |props, cx| {
                        props.open_unmounted_drive(drive, cx);
                        props.focus(window, cx);
                    });
                }
            }
            ContextMenuAction::NetworkShareOpen(index) => {
                self.sidebar
                    .update(cx, |sidebar, cx| sidebar.open_network_share_at(index, cx));
                self.focus_active_content(window, cx);
            }
            ContextMenuAction::NetworkShareCopyLocation(index) => {
                let path = self
                    .sidebar
                    .read(cx)
                    .network
                    .get(index)
                    .map(|s| s.mount_point.clone());
                if let Some(path) = path {
                    let text = gpui::file_clipboard::paths_as_text([path.as_path()]);
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                    self.app_state.update(cx, |state, _| {
                        state.set_completion_status("Localização copiada")
                    });
                }
                self.focus_active_content(window, cx);
            }
            ContextMenuAction::NetworkShareProperties(index) => {
                let share = self.sidebar.read(cx).network.get(index).cloned();
                if let Some(share) = share {
                    self.properties.update(cx, |props, cx| {
                        props.open_mounted_drive(share.mount_point, share.name, false, cx);
                        props.focus(window, cx);
                    });
                }
            }
            ContextMenuAction::OpenPathSegment(index) => {
                let target = self
                    .context_menu
                    .read(cx)
                    .path_targets()
                    .get(index)
                    .cloned();
                self.focus_active_content(window, cx);
                if let Some(target) = target {
                    self.app_state.update(cx, |state, cx| {
                        state.navigate_to(target);
                        cx.notify();
                    });
                }
            }
            ContextMenuAction::SetViewMode(mode) => {
                self.set_view_mode(mode, cx);
                self.list.read(cx).focus_handle.focus(window);
            }
            ContextMenuAction::SetSortColumn(column) => {
                self.app_state.update(cx, |state, cx| {
                    state.set_current_sort_column(column);
                    cx.notify();
                });
                self.list.read(cx).focus_handle.focus(window);
            }
            ContextMenuAction::SetSortDirection(direction) => {
                self.app_state.update(cx, |state, cx| {
                    state.set_current_sort_direction(direction);
                    cx.notify();
                });
                self.list.read(cx).focus_handle.focus(window);
            }
            ContextMenuAction::ToggleShowHidden => {
                self.app_state.update(cx, |state, cx| {
                    state.toggle_hidden();
                    cx.notify();
                });
                self.list.read(cx).focus_handle.focus(window);
            }
            ContextMenuAction::ToggleFoldersFirst => {
                self.app_state.update(cx, |state, cx| {
                    state.toggle_folders_first();
                    cx.notify();
                });
                self.list.read(cx).focus_handle.focus(window);
            }
            ContextMenuAction::ToggleHiddenLast => {
                self.app_state.update(cx, |state, cx| {
                    state.toggle_hidden_last();
                    cx.notify();
                });
                self.list.read(cx).focus_handle.focus(window);
            }
            ContextMenuAction::ToggleGroupItems => {
                self.app_state.update(cx, |state, cx| {
                    if state.chosen_folder_settings().view_mode == ViewMode::Grid {
                        state.toggle_group_items();
                        cx.notify();
                    }
                });
                self.list.read(cx).focus_handle.focus(window);
            }
            ContextMenuAction::ToggleSidebar => {
                self.app_state.update(cx, |state, cx| {
                    state.toggle_sidebar();
                    cx.notify();
                });
                self.list.read(cx).focus_handle.focus(window);
            }
            ContextMenuAction::TogglePreview => {
                self.resize_panels(cx, PanelLayout::toggle_preview);
                self.list.read(cx).focus_handle.focus(window);
            }
            ContextMenuAction::ApplyFolderSettingsToAll => {
                self.app_state.update(cx, |state, cx| {
                    state.apply_current_folder_settings_to_all();
                    cx.notify();
                });
                self.list.read(cx).focus_handle.focus(window);
            }
        }
    }

    fn on_undo(&mut self, _: &operations::Undo, window: &mut Window, cx: &mut Context<Self>) {
        if !self.list_has_keyboard(window, cx) {
            return;
        }
        self.trigger_undo(cx);
    }

    fn trigger_undo(&mut self, cx: &mut Context<Self>) {
        if self.undo_in_flight {
            return;
        }
        let stack = self.app_state.read(cx).undo_stack.clone();
        if stack.is_empty() {
            self.set_status("Nada para desfazer", cx);
            return;
        }

        self.undo_in_flight = true;
        let app_state = self.app_state.clone();
        cx.spawn(async move |this, cx| {
            let (updated_stack, outcome) = cx
                .background_executor()
                .spawn(async move { run_undo_step(stack) })
                .await;
            let _ = app_state.update(cx, |state, cx| {
                let _ = apply_undo_result(state, Some(updated_stack), outcome);
                cx.notify();
            });
            let _ = this.update(cx, |this, cx| {
                this.undo_in_flight = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn on_open_settings(&mut self, _: &OpenSettings, window: &mut Window, cx: &mut Context<Self>) {
        let is_open = self.settings.read(cx).is_open(cx);
        self.settings.update(cx, |settings, cx| {
            if is_open {
                settings.close(cx);
            } else {
                settings.open(cx);
                settings.focus(window, cx);
            }
        });
    }

    fn on_report_problem(
        &mut self,
        _: &ReportProblem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings.update(cx, |settings, cx| settings.close(cx));
        self.open_dialog(window, cx, |dialogs, cx| {
            dialogs.open_report_problem(logging::default_path(), cx)
        });
    }

    fn on_open_properties(
        &mut self,
        _: &OpenProperties,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.list_has_keyboard(window, cx) || self.any_blocking_modal_open(cx) {
            return;
        }
        self.open_properties_for_selection(window, cx);
    }

    fn open_properties_for_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (selected, selected_entry, current_loc, total_known_bytes) = {
            let state = self.app_state.read(cx);
            if state.trash_active {
                return;
            }
            let selected = state.selected_locations();
            let selected_entry = state.selected_entry().cloned();
            let current_loc = state.current_location().clone();
            let total_known = if selected.len() > 1 {
                Some(state.selected_total_size())
            } else {
                None
            };
            (selected, selected_entry, current_loc, total_known)
        };

        self.properties.update(cx, |props, cx| {
            match selected.as_slice() {
                [] => match current_loc {
                    Location::Local(path) => props.open_local_path(path, cx),
                    Location::Remote { .. } => props.open_remote(current_loc, None, true, cx),
                },
                [Location::Local(path)] => props.open_local_path(path.clone(), cx),
                [loc @ Location::Remote { .. }] => {
                    let is_dir = selected_entry
                        .as_ref()
                        .is_some_and(kwati_core::Entry::is_dir);
                    props.open_remote(loc.clone(), selected_entry, is_dir, cx);
                }
                many => {
                    let local_paths: Vec<_> = many
                        .iter()
                        .filter_map(|loc| match loc {
                            Location::Local(p) => Some(p.clone()),
                            Location::Remote { .. } => None,
                        })
                        .collect();
                    if local_paths.len() == many.len() {
                        props.open_multi_local(local_paths, cx);
                    } else {
                        props.open_multi_remote(many.to_vec(), total_known_bytes, cx);
                    }
                }
            }
            props.focus(window, cx);
        });
    }

    fn on_manage_servers(
        &mut self,
        _: &ManageServers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.remote_dialogs.update(cx, |dialogs, cx| {
            dialogs.open_profile_manager(cx);
            dialogs.focus(window, cx);
        });
    }

    fn on_toggle_search(&mut self, _: &ToggleSearch, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |search, cx| {
            search.toggle(window, cx);
        });
    }

    fn on_refresh_listing(&mut self, _: &RefreshListing, _: &mut Window, cx: &mut Context<Self>) {
        self.app_state.update(cx, |state, cx| {
            state.refresh_current();
            cx.notify();
        });
    }

    fn on_reconnect_remote(&mut self, _: &ReconnectRemote, _: &mut Window, cx: &mut Context<Self>) {
        self.app_state.update(cx, |state, cx| {
            state.reconnect_current();
            cx.notify();
        });
    }

    fn on_disconnect_remote(
        &mut self,
        _: &DisconnectRemote,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.app_state.update(cx, |state, cx| {
            state.disconnect_current();
            cx.notify();
        });
    }

    fn set_view_mode(&mut self, mode: ViewMode, cx: &mut Context<Self>) {
        self.app_state.update(cx, |state, cx| {
            state.set_current_view_mode(mode);
            cx.notify();
        });
        cx.notify();
    }
}

/// Draws `pane` again only when it is notified, its place changes or the whole window is
/// refreshed. Whatever changes what it shows must notify it. Its place comes from `place` alone.
fn drawn_when_changed<V: Render>(
    pane: &Entity<V>,
    place: impl FnOnce(StyleRefinement) -> StyleRefinement,
) -> AnyElement {
    AnyView::from(pane.clone())
        .cached(place(StyleRefinement::default()))
        .into_any_element()
}

impl Render for MainView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::get(cx);
        let fonts = Fonts::get(cx);
        let now = Instant::now();
        let window_width = window.viewport_size().width;

        let (
            panels,
            trash_active,
            entry_count,
            selected_count,
            selected_bytes,
            view_metadata,
            status_msg,
            status_revision,
            status_is_completion,
            reduced,
            panel_preview_setting,
            shown_sidebar_width,
            frame_bg,
            frame_overlay_opacity,
            window_transparency,
            window_transparency_opacity,
            window_sheet_transparency,
            window_sheet_transparency_opacity,
        ) = {
            let state = self.app_state.read(cx);
            let summary_key = StatusSummaryKey {
                listing_revision: state.listing_revision,
                selection_revision: state.selection.revision(),
                trash_active: state.trash_active,
                view_mode: state.view_mode,
                sort_column: state.sort_column,
                sort_direction: state.sort_direction,
                show_hidden: state.show_hidden,
            };
            let (sel_bytes, view_metadata) = match &self.cached_status_summary {
                Some((cached_key, cached_bytes, cached_meta)) if cached_key == &summary_key => {
                    (*cached_bytes, cached_meta.clone())
                }
                _ => {
                    let bytes = if state.trash_active {
                        0
                    } else {
                        state.selected_total_size()
                    };
                    let meta = if state.trash_active {
                        String::new()
                    } else {
                        format_status_selection_metadata(state, &Local)
                    };
                    self.cached_status_summary = Some((summary_key, bytes, meta.clone()));
                    (bytes, meta)
                }
            };
            let (count, sel_count) = if state.trash_active {
                (state.trash_items.len(), state.trash_selection.len())
            } else {
                (state.entries.len(), state.selection.len())
            };
            let status_msg = state
                .status_message
                .clone()
                .or_else(|| state.settings_warnings.first().map(|w| w.message.clone()));
            let window_transparency = state.settings.window_transparency;
            let window_transparency_opacity =
                state.settings.effective_window_transparency_opacity();
            let window_sheet_transparency = state.settings.window_sheet_transparency;
            let window_sheet_transparency_opacity =
                state.settings.effective_window_sheet_transparency_opacity();
            let frame_bg = (!window_transparency)
                .then(|| state.frame_background.as_ref().map(|bg| bg.image.clone()))
                .flatten();
            let frame_overlay_opacity = state.effective_frame_overlay_opacity(&theme);
            (
                state.panels.resolve(window_width),
                state.trash_active,
                count,
                sel_count,
                sel_bytes,
                view_metadata,
                status_msg,
                state.status_revision,
                state.status_is_completion,
                is_reduced_motion(state.settings.motion_preference),
                state.panels.preview,
                state.panels.shown_sidebar(window_width).sidebar,
                frame_bg,
                frame_overlay_opacity,
                window_transparency,
                window_transparency_opacity,
                window_sheet_transparency,
                window_sheet_transparency_opacity,
            )
        };

        // A connection drops and comes back on the thread that uses it, which notifies no one.
        let connection_states = self.app_state.read(cx).remote.connection_states();
        if connection_states != self.connection_states {
            self.connection_states = connection_states;
            let app_state = self.app_state.clone();
            cx.defer(move |cx| app_state.update(cx, |_, cx| cx.notify()));
        }

        let blur_supported = window.supports_background_blur();
        if window_transparency != self.applied_window_transparency
            || blur_supported != self.applied_blur_supported
        {
            window.set_background_appearance(window_background_appearance(
                window_transparency,
                blur_supported,
            ));
            self.applied_window_transparency = window_transparency;
            self.applied_blur_supported = blur_supported;
        }

        let target_sidebar_px = panels.sidebar / px(1.);
        let target_preview_px = panels.preview.map_or(0.0, |w| w / px(1.));

        if !self.panel_initialized
            || self.drag_bypass_once
            || window_width != self.last_window_width
        {
            self.sidebar_width_anim =
                ScalarTransition::settled(target_sidebar_px, MotionKind::MovementOrScale);
            self.preview_width_anim =
                ScalarTransition::settled(target_preview_px, MotionKind::MovementOrScale);
            self.panel_initialized = true;
            self.drag_bypass_once = false;
            self.last_window_width = window_width;
        } else {
            self.sidebar_width_anim.retarget(
                target_sidebar_px,
                SETTLE,
                Curve::Spring,
                MotionKind::MovementOrScale,
                now,
                reduced,
            );
            self.preview_width_anim.retarget(
                target_preview_px,
                SETTLE,
                Curve::Spring,
                MotionKind::MovementOrScale,
                now,
                reduced,
            );
        }

        let display_sidebar = self.sidebar_width_anim.value_at(now, reduced);
        let display_preview = self.preview_width_anim.value_at(now, reduced);

        if status_revision != self.last_status_revision {
            self.last_status_revision = status_revision;
            if status_is_completion && !reduced {
                self.status_pop_started_at = Some(now);
            } else {
                self.status_pop_started_at = None;
            }
        }

        let mut status_pop_scale = 1.0_f32;
        let mut status_pop_opacity = 1.0_f32;
        let mut status_pop_offset = 0.0_f32;
        let mut status_pop_active = false;
        if let Some(start) = self.status_pop_started_at {
            let elapsed = now.saturating_duration_since(start);
            if reduced || elapsed >= SETTLE {
                self.status_pop_started_at = None;
            } else {
                let t = (elapsed.as_secs_f32() / SETTLE.as_secs_f32()).clamp(0.0, 1.0);
                let spring = Curve::Spring.sample(t);
                status_pop_scale = lerp_f32(STATUS_POP_START_SCALE, 1.0, spring).max(0.5);
                status_pop_opacity = Curve::EaseOut.sample(t);
                status_pop_offset = (1.0 - spring) * 5.0;
                status_pop_active = true;
            }
        }

        let animating = self.sidebar_width_anim.is_active_at(now, reduced)
            || self.preview_width_anim.is_active_at(now, reduced)
            || status_pop_active;
        request_frame_if_active(animating, window);

        let status_color: gpui::Hsla = if status_is_completion {
            color_lerp(theme.secondary, theme.text_muted, 0.2)
        } else if status_msg.is_some() {
            theme.warning.into()
        } else {
            theme.text_muted.into()
        };
        let inner_preview_width = panels.preview.unwrap_or(panel_preview_setting);

        let sheet_transparent = window_transparency && window_sheet_transparency;
        let frame_bg_color = if !window_transparency {
            theme.bg
        } else {
            Rgba {
                a: window_transparency_opacity,
                ..theme.bg
            }
        };
        let sheet_bg = if sheet_transparent {
            Rgba {
                a: window_sheet_transparency_opacity,
                ..theme.surface
            }
        } else {
            theme.surface
        };
        let left_margin = sheet_left_margin(px(display_sidebar));
        let preview_occupied = if display_preview > 1.0 {
            px(display_preview)
        } else {
            px(0.)
        };
        let expected_list_width = (window_width
            - px(display_sidebar.max(0.0))
            - preview_occupied
            - left_margin
            - SHEET_MARGIN
            - SHEET_BORDER * 2.0)
            .max(px(0.));
        self.list.update(cx, |list, _| {
            list.set_expected_list_width(expected_list_width)
        });
        if self.network.read(cx).is_focus_on_gone_button(window, cx) {
            self.focus_active_content(window, cx);
        }
        let network = self.network.read(cx);
        let is_network_above_listing = network.is_above_listing(cx);
        let is_network_over_listing = network.is_over_listing(cx);
        // A row that waits for an answer may stay for long, so the end of the listing must be
        // within reach above it. One that is only connecting leaves the listing as it is.
        let room_for_network = if is_network_over_listing && network.awaits_answer(cx) {
            ROW_HEIGHT + NETWORK_ROW_BORDER * 2. + size::ROW_INSET
        } else {
            px(0.)
        };
        let sheet_el = div()
            .debug_selector(|| "sheet".into())
            .flex()
            .flex_row()
            .size_full()
            .min_w_0()
            .overflow_hidden()
            .rounded(radius::PANEL)
            .border(SHEET_BORDER)
            .border_color(theme.border)
            .bg(sheet_bg)
            .when(!sheet_transparent, |el| el.shadow(theme.sheet_shadow()))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .capture_key_down(cx.listener(Self::on_sheet_key_down))
                    .when(is_network_above_listing, |column| {
                        column.child(
                            div()
                                .flex_shrink_0()
                                .mx(size::ROW_INSET)
                                .child(self.network.clone()),
                        )
                    })
                    .child(
                        div()
                            .relative()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_h_0()
                            .pb(room_for_network)
                            // A press on the row may take it away, and the next press of a double
                            // click must not open the entry that was beneath.
                            .capture_any_mouse_down(cx.listener(
                                |this, event: &MouseDownEvent, _, cx| {
                                    if event.click_count > 1 && this.pressed_network_row {
                                        cx.stop_propagation();
                                    } else {
                                        this.pressed_network_row = false;
                                    }
                                },
                            ))
                            .child(if trash_active {
                                self.trash.clone().into_any_element()
                            } else {
                                drawn_when_changed(&self.list, |style| {
                                    style.w_full().flex_1().min_h_0()
                                })
                            })
                            // At the bottom, clear of the column headers and the trash's buttons
                            .when(is_network_over_listing, |listing| {
                                listing.child(
                                    div()
                                        .absolute()
                                        .left(size::ROW_INSET)
                                        .right(size::ROW_INSET)
                                        .bottom(size::ROW_INSET)
                                        .rounded(radius::CONTROL)
                                        .border(NETWORK_ROW_BORDER)
                                        .border_color(theme.border)
                                        .bg(theme.surface)
                                        .occlude()
                                        .on_any_mouse_down(cx.listener(|this, _, _, _| {
                                            this.pressed_network_row = true
                                        }))
                                        .child(self.network.clone()),
                                )
                            }),
                    )
                    .child(self.jobs.clone()),
            )
            .when(display_preview > 1.0, |row| {
                row.child(
                    div()
                        .relative()
                        .flex_shrink_0()
                        .w(px(display_preview))
                        .h_full()
                        .overflow_hidden()
                        .child(
                            div()
                                .w(inner_preview_width)
                                .h_full()
                                .child(drawn_when_changed(&self.preview, Styled::size_full)),
                        )
                        .child(resize_handle(
                            "preview-edge",
                            PreviewEdge,
                            Edge::Left,
                            &theme,
                        )),
                )
            });

        div()
            .flex()
            .flex_col()
            .size_full()
            .when(!sheet_transparent, |root| root.bg(frame_bg_color))
            .font_family(fonts.sans.clone())
            .text_body()
            .text_color(theme.text)
            .relative()
            .when_some(frame_bg, |root, bg_image| {
                let overlay = Rgba {
                    a: frame_overlay_opacity,
                    ..theme.bg
                };
                root.child(
                    div()
                        .debug_selector(|| "frame-background-image".into())
                        .absolute()
                        .inset_0()
                        .size_full()
                        .overflow_hidden()
                        .child(img(bg_image).size_full().object_fit(ObjectFit::Cover)),
                )
                .child(
                    div()
                        .debug_selector(|| "frame-background-overlay".into())
                        .absolute()
                        .inset_0()
                        .size_full()
                        .bg(overlay),
                )
            })
            .on_action(cx.listener(Self::on_copy))
            .on_action(cx.listener(Self::on_cut))
            .on_action(cx.listener(Self::on_paste))
            .on_action(cx.listener(Self::on_trash))
            .on_action(cx.listener(Self::on_delete))
            .on_action(cx.listener(Self::on_rename))
            .on_action(cx.listener(Self::on_open_with_picker))
            .on_action(cx.listener(Self::on_new_folder))
            .on_action(cx.listener(Self::on_undo))
            .on_action(cx.listener(Self::on_open_settings))
            .on_action(cx.listener(Self::on_report_problem))
            .on_action(cx.listener(Self::on_open_properties))
            .on_action(cx.listener(Self::on_manage_servers))
            .on_action(cx.listener(Self::on_toggle_search))
            .on_action(cx.listener(Self::on_refresh_listing))
            .on_action(cx.listener(Self::on_reconnect_remote))
            .on_action(cx.listener(Self::on_disconnect_remote))
            .on_action(cx.listener(|this, _: &TogglePreview, _, cx| {
                this.resize_panels(cx, PanelLayout::toggle_preview)
            }))
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| {
                this.app_state.update(cx, |state, cx| {
                    state.toggle_sidebar();
                    cx.notify();
                })
            }))
            .on_action(cx.listener(|this, _: &SetViewDetails, _, cx| {
                this.set_view_mode(ViewMode::Details, cx)
            }))
            .on_action(
                cx.listener(|this, _: &SetViewGrid, _, cx| this.set_view_mode(ViewMode::Grid, cx)),
            )
            .on_action(cx.listener(|this, _: &SetViewCompact, _, cx| {
                this.set_view_mode(ViewMode::CompactList, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleGroupItems, _, cx| {
                this.app_state.update(cx, |state, cx| {
                    if state.chosen_folder_settings().view_mode == ViewMode::Grid {
                        state.toggle_group_items();
                        cx.notify();
                    }
                });
            }))
            .on_action(cx.listener(|this, _: &FocusAddress, window, cx| {
                if !this.any_blocking_modal_open(cx) {
                    this.header
                        .update(cx, |header, cx| header.focus_address(window, cx));
                }
            }))
            // Top frame: Header and search field
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .flex_shrink_0()
                    .when(sheet_transparent, |el| el.bg(frame_bg_color))
                    .child(drawn_when_changed(&self.header, |style| {
                        style.w_full().h(size::TOOLBAR)
                    }))
                    .child(self.search.clone()),
            )
            // Middle Body: Sidebar + Sheet (File List + Preview)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .w_full()
                    .min_h_0()
                    .on_drag_move(cx.listener(Self::on_sidebar_edge_drag))
                    .on_drag_move(cx.listener(Self::on_preview_edge_drag))
                    .on_drag_move(cx.listener(Self::on_entries_drag_move))
                    .child(
                        div()
                            .relative()
                            .flex_shrink_0()
                            .w(px(display_sidebar.max(0.0)))
                            .h_full()
                            .overflow_hidden()
                            .when(sheet_transparent, |el| el.bg(frame_bg_color))
                            .child(
                                div()
                                    .w(shown_sidebar_width)
                                    .h_full()
                                    .child(drawn_when_changed(&self.sidebar, Styled::size_full)),
                            )
                            .when(panels.sidebar > px(0.), |pane| {
                                pane.child(resize_handle(
                                    "sidebar-edge",
                                    SidebarEdge,
                                    Edge::Right,
                                    &theme,
                                ))
                            }),
                    )
                    .when(sheet_transparent && left_margin > px(0.), |row| {
                        row.child(
                            div()
                                .flex_shrink_0()
                                .w(left_margin)
                                .h_full()
                                .bg(frame_bg_color),
                        )
                    })
                    .child(if sheet_transparent {
                        div()
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .when(frame_bg_color.a > 0.0, |wrap| {
                                wrap.child(
                                    canvas(
                                        |_, _, _| (),
                                        move |bounds, _, window, _| {
                                            paint_sheet_outer_corners(
                                                bounds,
                                                radius::PANEL,
                                                frame_bg_color,
                                                window,
                                            );
                                        },
                                    )
                                    .absolute()
                                    .inset_0()
                                    .size_full(),
                                )
                            })
                            .child(sheet_el)
                            .into_any_element()
                    } else {
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .pl(left_margin)
                            .pr(SHEET_MARGIN)
                            .child(sheet_el)
                            .into_any_element()
                    })
                    .when(sheet_transparent, |row| {
                        row.child(
                            div()
                                .flex_shrink_0()
                                .w(SHEET_MARGIN)
                                .h_full()
                                .bg(frame_bg_color),
                        )
                    }),
            )
            // Footer: Status Bar
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(space::S16)
                    .h(size::STATUS_BAR)
                    .px(space::S16)
                    .when(sheet_transparent, |el| el.bg(frame_bg_color))
                    .text_data(&fonts)
                    .text_color(theme.text_muted)
                    .child(
                        div()
                            .debug_selector(|| "status-item-count".into())
                            .flex_none()
                            .whitespace_nowrap()
                            .child(if entry_count == 1 {
                                "1 item".to_string()
                            } else {
                                format!("{entry_count} itens")
                            }),
                    )
                    .child(
                        div()
                            .debug_selector(|| "status-selection".into())
                            .flex_none()
                            .whitespace_nowrap()
                            .child(if trash_active {
                                if selected_count == 0 {
                                    String::new()
                                } else if selected_count == 1 {
                                    "1 selecionado".to_string()
                                } else {
                                    format!("{selected_count} selecionados")
                                }
                            } else {
                                format_selection_summary(selected_count, selected_bytes)
                            }),
                    )
                    // Takes what the message leaves, so it is the first to be cut. It also pushes the
                    // message right: with `ml_auto` there, taffy drops the gaps. With less than
                    // `STATUS_DETAILS_MIN` left, the details wrap below the clipped line instead of
                    // leaving a lone ellipsis.
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .overflow_hidden()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .child(div().h_full())
                            .when(!trash_active && !view_metadata.is_empty(), |el| {
                                el.child(
                                    div()
                                        .debug_selector(|| "status-view-details".into())
                                        .flex_1()
                                        .ellipsize()
                                        .min_w(STATUS_DETAILS_MIN)
                                        .child(view_metadata),
                                )
                            }),
                    )
                    .when_some(status_msg, |el, message| {
                        let message = SharedString::from(message);
                        el.child(
                            div()
                                // Named after the message, so that a new one closes the tooltip
                                // still showing the old.
                                .id(message.clone())
                                .debug_selector(|| "status-message".into())
                                .relative()
                                .top(px(status_pop_offset))
                                .opacity(status_pop_opacity)
                                .when(status_pop_active, |el| {
                                    el.text_size(px(12.0 * status_pop_scale))
                                })
                                .text_color(status_color)
                                .ellipsize()
                                .tooltip(Tooltip::wrapping(message.clone()))
                                // An open tooltip only closes on the next frame.
                                .on_hover(cx.listener(|_, _, _, cx| cx.notify()))
                                .child(message),
                        )
                    }),
            )
            // Dialog overlays
            .child(self.properties.clone())
            .child(self.dialogs.clone())
            .child(self.remote_dialogs.clone())
            .child(self.settings.clone())
            .child(self.context_menu.clone())
    }
}

/// Formats the selection count and total byte size shown in the status bar.
pub fn format_selection_summary(count: usize, total_bytes: u64) -> String {
    if count == 0 {
        String::new()
    } else {
        let word = if count == 1 {
            "selecionado"
        } else {
            "selecionados"
        };
        format!("{count} {word} ({})", format_size(Some(total_bytes)))
    }
}

/// Formats selection/sort metadata shown in the status bar when Size and Modified columns
/// are hidden (`CompactList` and `Grid`).
pub fn format_status_selection_metadata<Tz: TimeZone>(state: &AppState, tz: &Tz) -> String {
    if state.view_mode == ViewMode::Details {
        return String::new();
    }
    if state.selection.len() == 1 {
        if let Some(entry) = state.selected_entry() {
            let name = entry.display_name();
            let size_or_kind = if entry.is_dir() {
                "Pasta".to_string()
            } else {
                format_size(entry.size)
            };
            return match entry.modified {
                Some(modified) => format!(
                    "{name} · {size_or_kind} · {}",
                    format_date_long(Some(modified), tz)
                ),
                None => format!("{name} · {size_or_kind}"),
            };
        }
    }
    let col = match state.sort_column {
        SortColumn::Name => "Nome",
        SortColumn::Size => "Tamanho",
        SortColumn::Date => "Modificado",
        SortColumn::Created => "Criado",
        SortColumn::Accessed => "Acessado",
        SortColumn::Type => "Tipo",
    };
    let dir = match state.sort_direction {
        SortDirection::Ascending => "▲",
        SortDirection::Descending => "▼",
    };
    let mut meta = format!("Ordenação: {col} {dir}");
    if state.is_grouped_grid() {
        meta.push_str(" · Agrupado");
    }
    if state.show_hidden {
        meta.push_str(" · Ocultos");
    }
    meta
}

/// Drag payload of the sidebar's right edge.
struct SidebarEdge;

/// Drag payload of the preview's left edge.
struct PreviewEdge;

enum Edge {
    Left,
    Right,
}

const RESIZE_HANDLE_WIDTH: Pixels = px(4.);

/// A strip along one edge of a pane that resizes it when dragged. It lies inside the pane so
/// it paints over the pane's own content rather than under the neighbouring pane.
fn resize_handle<T: 'static>(
    id: impl Into<SharedString>,
    payload: T,
    edge: Edge,
    theme: &Theme,
) -> impl IntoElement {
    let hover = theme.border_strong;
    div()
        .id(id.into())
        .absolute()
        .top_0()
        .bottom_0()
        .map(|handle| match edge {
            Edge::Left => handle.left_0(),
            Edge::Right => handle.right_0(),
        })
        .w(RESIZE_HANDLE_WIDTH)
        .cursor(CursorStyle::ResizeLeftRight)
        .hover(move |handle| handle.bg(hover))
        .on_drag(payload, |_, _, _, cx| cx.new(|_| EmptyView))
}

fn paint_sheet_outer_corners(
    bounds: Bounds<Pixels>,
    radius: Pixels,
    color: Rgba,
    window: &mut Window,
) {
    let r = radius
        .min(bounds.size.width * 0.5)
        .min(bounds.size.height * 0.5);
    if r <= px(0.) || color.a <= 0.0 {
        return;
    }
    let x0 = bounds.origin.x;
    let y0 = bounds.origin.y;
    let x1 = x0 + bounds.size.width;
    let y1 = y0 + bounds.size.height;
    let radii = point(r, r);

    let mut path = PathBuilder::fill();
    path.move_to(point(x0, y0));
    path.line_to(point(x0 + r, y0));
    path.arc_to(radii, px(0.), false, false, point(x0, y0 + r));
    path.close();

    path.move_to(point(x1, y0));
    path.line_to(point(x1, y0 + r));
    path.arc_to(radii, px(0.), false, false, point(x1 - r, y0));
    path.close();

    path.move_to(point(x1, y1));
    path.line_to(point(x1 - r, y1));
    path.arc_to(radii, px(0.), false, false, point(x1, y1 - r));
    path.close();

    path.move_to(point(x0, y1));
    path.line_to(point(x0, y1 - r));
    path.arc_to(radii, px(0.), false, false, point(x0 + r, y1));
    path.close();

    if let Ok(built) = path.build() {
        window.paint_path(built, color);
    }
}

fn window_background_appearance(enabled: bool, blur_supported: bool) -> WindowBackgroundAppearance {
    if !enabled {
        WindowBackgroundAppearance::Opaque
    } else if blur_supported {
        WindowBackgroundAppearance::Blurred
    } else {
        WindowBackgroundAppearance::Transparent
    }
}
