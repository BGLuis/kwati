//! Operation dialogs view (#17, #19, #35, #48).
//!
//! Provides modals and inline prompts for rename, new folder, trash confirmation,
//! permanent delete warnings, conflict resolution, and open-with selection.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use gpui::{
    div, prelude::*, px, transparent_black, App, Context, Entity, FocusHandle, KeyDownEvent,
    MouseButton, ScrollHandle, Task, Window,
};
use kwati_core::{
    is_already_in, volume_kind, Backend, Confirmed, ConflictPolicy, Location, TrashItem, VolumeKind,
};

use crate::actions::open_with::{
    launch_application, launch_custom_command, menu_applications_for, AppInfo,
};
use crate::actions::operations::{
    apply_create_folder_result, apply_delete_report, apply_empty_trash_result, apply_rename_result,
    apply_trash_report, check_paste_conflict_at, create_folder_on_backend,
    delete_locations_permanently_with_backends, format_restore_conflict_message,
    location_display_name, purge_trash_items_op, rename_location_on_backend, start_transfer,
    trash_locations_on_backends, validate_entry_name, Transfer, TrashOutcome,
};
use crate::components::{
    animated_icon, cycle_focus_handles, modal_card_shell, modal_scrim_color,
    scroll_handle_scrollbar, ui_button, ui_icon_button, wrap_modal_card_entrance, IconMotion,
    IconName, ScrollbarDrag, TextInput, UiButtonTone,
};
use crate::motion::{
    is_reduced_motion, request_frame_if_active, Curve, MotionKind, MotionTracker, QUICK, SETTLE,
};
use crate::state::AppState;
use crate::theme::Theme;
use crate::tokens::{radius, size, space, TextRole};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DialogKind {
    None,
    NewFolder {
        parent: Location,
        error: Option<String>,
    },
    Rename {
        source: Location,
        current_name: String,
        error: Option<String>,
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
        available_apps: Vec<AppInfo>,
        selected_index: Option<usize>,
        error: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum DialogMotionKey {
    ModalOpen,
    ConfirmHover,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum DialogFocusKey {
    HeaderClose,
    AppItem(usize),
    Cancel,
    Skip,
    KeepBoth,
    Replace,
    Confirm,
}

pub struct DialogsView {
    pub app_state: Entity<AppState>,
    pub input: Entity<TextInput>,
    pub current_dialog: DialogKind,
    focus_handle: FocusHandle,
    focus_handles: HashMap<DialogFocusKey, FocusHandle>,
    focus_order: Vec<FocusHandle>,
    open_with_scroll: ScrollHandle,
    open_with_scroll_drag: Rc<RefCell<ScrollbarDrag>>,
    pending_op: bool,
    op_generation: u64,
    open_with_load: Option<Task<()>>,
    was_open: bool,
    confirm_hovered: bool,
    motion: MotionTracker<DialogMotionKey>,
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
        Self {
            app_state,
            input,
            current_dialog: DialogKind::None,
            focus_handle: cx.focus_handle(),
            focus_handles: HashMap::new(),
            focus_order: Vec::new(),
            open_with_scroll: ScrollHandle::new(),
            open_with_scroll_drag: Rc::new(RefCell::new(ScrollbarDrag::default())),
            pending_op: false,
            op_generation: 0,
            open_with_load: None,
            was_open: false,
            confirm_hovered: false,
            motion: MotionTracker::new(),
        }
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
            DialogKind::NewFolder { .. } | DialogKind::Rename { .. } => {
                self.input.read(cx).focus_handle.focus(window)
            }
            _ => self.focus_handle.focus(window),
        }
    }

    fn step_open_with_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        if let DialogKind::OpenWith {
            ref available_apps,
            ref mut selected_index,
            ..
        } = self.current_dialog
        {
            if available_apps.is_empty() {
                return;
            }
            let len = available_apps.len() as isize;
            let next = match *selected_index {
                Some(cur) => (cur as isize + delta).rem_euclid(len) as usize,
                None => {
                    if delta >= 0 {
                        0
                    } else {
                        available_apps.len() - 1
                    }
                }
            };
            *selected_index = Some(next);
            self.open_with_scroll.scroll_to_item(next);
            cx.notify();
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        match key {
            "tab" => {
                cx.stop_propagation();
                cycle_focus_handles(&self.focus_order, event.keystroke.modifiers.shift, window);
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
            // Enter never confirms a permanent deletion or emptying trash, and a name conflict
            // has no default policy: all need Tab+Enter/Space on the specific button or a click.
            "enter"
                if !matches!(
                    self.current_dialog,
                    DialogKind::ConfirmDelete { .. }
                        | DialogKind::ConfirmEmptyTrash { .. }
                        | DialogKind::ConflictResolution { .. }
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
        self.focus_order.clear();
        self.current_dialog = dialog;
        cx.notify();
    }

    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.pending_op = false;
        self.op_generation = self.op_generation.wrapping_add(1);
        self.open_with_load = None;
        self.focus_order.clear();
        self.current_dialog = DialogKind::None;
        cx.notify();
    }

    /// Opens the New Folder dialog under `parent` (local or remote).
    pub fn open_new_folder(&mut self, parent: impl Into<Location>, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| {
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

    /// Opens the Rename dialog for a local or remote `source` location.
    pub fn open_rename(&mut self, source: impl Into<Location>, cx: &mut Context<Self>) {
        let source = source.into();
        let current_name = location_display_name(&source);
        let name_clone = current_name.clone();
        self.input.update(cx, |input, cx| {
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
    pub fn open_remove_confirmation(
        &mut self,
        targets: impl IntoIterator<Item = impl Into<Location>>,
        cx: &mut Context<Self>,
    ) {
        let locations: Vec<Location> = targets.into_iter().map(Into::into).collect();
        if locations.is_empty() {
            return;
        }
        let trash_available = locations.iter().all(
            |loc| matches!(loc, Location::Local(path) if volume_kind(path) == VolumeKind::Local),
        );
        if trash_available {
            self.open_confirm_trash(locations, cx);
        } else {
            self.open_confirm_delete(locations, cx);
        }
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
                state.set_status("Servidor de destino não está conectado");
            });
            return;
        };

        let dest_check = dest_dir.clone();
        cx.spawn(async move |this, cx| {
            let (sources, nothing_to_do, conflict_res) = cx
                .background_executor()
                .spawn(async move {
                    let mut arriving = sources.clone();
                    if is_cut {
                        arriving.retain(|source| !is_already_in(source, &dest_check));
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
                    this.app_state
                        .update(cx, |state, _| start_transfer(state, transfer));
                }
                Err(err) => {
                    this.app_state.update(cx, |state, _| {
                        state.set_status(format!("Falha ao colar: {err}"));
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
            self.app_state
                .update(cx, |state, _cx| start_transfer(state, transfer));
        }
        self.close(cx);
    }

    /// Opens the "Open With..." application picker dialog at once and lists the applications
    /// for `target` in the background.
    pub fn open_open_with(&mut self, target: PathBuf, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| {
            input.set_text("", cx);
        });
        self.show(
            DialogKind::OpenWith {
                target_path: target.clone(),
                available_apps: Vec::new(),
                selected_index: None,
                error: None,
            },
            cx,
        );

        let gen = self.op_generation;
        self.open_with_load = Some(cx.spawn(async move |this, cx| {
            let apps = cx
                .background_executor()
                .spawn(async move { menu_applications_for(&target) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.op_generation != gen {
                    return;
                }
                this.open_with_load = None;
                if let DialogKind::OpenWith {
                    available_apps,
                    selected_index,
                    ..
                } = &mut this.current_dialog
                {
                    *selected_index = (!apps.is_empty()).then_some(0);
                    *available_apps = apps;
                }
                cx.notify();
            });
        }));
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
                state.set_status("Falha ao excluir permanentemente: servidor não está conectado");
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
                if this.op_generation != gen {
                    return;
                }
                this.pending_op = false;
                this.app_state.update(cx, |state, _| {
                    let _ = apply_delete_report(state, report);
                });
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
        let purged_ids: Vec<_> = targets.iter().map(|item| item.id.clone()).collect();

        self.pending_op = true;
        self.op_generation = self.op_generation.wrapping_add(1);
        let gen = self.op_generation;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { purge_trash_items_op(&targets, confirmed) })
                .await;

            let _ = this.update(cx, |this, cx| {
                if this.op_generation != gen {
                    return;
                }
                this.pending_op = false;
                this.app_state.update(cx, |state, _| {
                    let _ = apply_empty_trash_result(state, &purged_ids, result);
                });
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
                        .update(cx, |state, _| state.set_status(err.clone()));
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
                                this.app_state.update(cx, |state, _| {
                                    apply_create_folder_result(state, &parent, &target);
                                });
                                this.close(cx);
                            }
                            Err(err) => {
                                this.app_state
                                    .update(cx, |state, _| state.set_status(err.clone()));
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
                        .update(cx, |state, _| state.set_status(err.clone()));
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
                                this.app_state.update(cx, |state, _| {
                                    apply_rename_result(state, &source, &target);
                                });
                                this.close(cx);
                            }
                            Err(err) => {
                                this.app_state
                                    .update(cx, |state, _| state.set_status(err.clone()));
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
                        state.set_status(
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
                        if this.op_generation != gen {
                            return;
                        }
                        this.pending_op = false;
                        let outcome = this
                            .app_state
                            .update(cx, |state, _| apply_trash_report(state, report));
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
            DialogKind::ConfirmDelete { .. } | DialogKind::ConfirmEmptyTrash { .. } => {
                // Never confirm permanent deletion or emptying trash via generic submit;
                // requires clicking the destructive confirmation button.
            }
            DialogKind::RestoreConflict { .. } | DialogKind::ConflictResolution { .. } => {
                self.close(cx);
            }
            DialogKind::OpenWith {
                target_path,
                available_apps,
                selected_index,
                ..
            } => {
                let custom_cmd = self.input.read(cx).text().trim().to_string();
                // Nothing to launch until the list arrives and selects the default application.
                if custom_cmd.is_empty() && self.is_loading_open_with_apps() {
                    return;
                }
                let target = target_path.clone();
                let app = selected_index.and_then(|idx| available_apps.get(idx).cloned());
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
                                launch_custom_command(&custom_cmd, &target)
                            } else if let Some(app) = app {
                                launch_application(&app, &target)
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
                                .update(cx, |state, _| state.set_status(msg.clone()));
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
            DialogKind::None => {}
        }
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

        let is_conflict_dialog =
            matches!(self.current_dialog, DialogKind::ConflictResolution { .. });
        let is_delete_dialog = matches!(self.current_dialog, DialogKind::ConfirmDelete { .. });
        let is_empty_trash_dialog =
            matches!(self.current_dialog, DialogKind::ConfirmEmptyTrash { .. });
        let is_restore_conflict_dialog =
            matches!(self.current_dialog, DialogKind::RestoreConflict { .. });
        let is_trash_dialog = matches!(self.current_dialog, DialogKind::ConfirmTrash { .. });
        let is_open_with = matches!(self.current_dialog, DialogKind::OpenWith { .. });
        let is_destructive_dialog = is_delete_dialog || is_empty_trash_dialog;

        let (title, error_msg, is_input_dialog, prompt_text) = match &self.current_dialog {
            DialogKind::NewFolder { error, .. } => ("Nova pasta", error.clone(), true, None),
            DialogKind::Rename { error, .. } => ("Renomear item", error.clone(), true, None),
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
            DialogKind::None => ("", None, false, None),
        };

        let trash_icon = if is_destructive_dialog || is_trash_dialog {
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
            available_apps,
            selected_index,
            error,
            ..
        } = self.current_dialog.clone()
        {
            let mut app_nodes = Vec::with_capacity(available_apps.len());
            for (ix, app) in available_apps.iter().enumerate() {
                let is_sel = selected_index == Some(ix);
                let item_handle = self.ensure_focus_handle(DialogFocusKey::AppItem(ix), cx);
                self.register_focus(&item_handle);
                let item_focused = item_handle.is_focused(window);
                let app_name = app.name.clone();
                let is_default = app.is_default;
                let entity = cx.entity();
                let entity_key = entity.clone();

                let radio_dot = div()
                    .size(px(14.))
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

                app_nodes.push(
                    div()
                        .id(("open-with-app", ix))
                        .track_focus(&item_handle)
                        .h(size::ROW)
                        .px(space::S8)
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
                        .text_body()
                        .text_color(theme.text)
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(space::S8)
                                .min_w_0()
                                .child(radio_dot)
                                .child(div().truncate().child(app_name)),
                        )
                        .when(is_default, |row| {
                            row.child(
                                div()
                                    .px(space::S4)
                                    .py(space::S2)
                                    .rounded(radius::CONTROL)
                                    .bg(theme.surface)
                                    .text_label()
                                    .text_color(theme.text_muted)
                                    .child("Padrão"),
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
                        }),
                );
            }

            self.register_focus(&self.input.read(cx).focus_handle);

            Some(
                div()
                    .flex()
                    .flex_col()
                    .gap(space::S8)
                    .when(self.is_loading_open_with_apps(), |list| {
                        list.child(
                            div()
                                .text_body()
                                .text_color(theme.text_muted)
                                .child("Carregando aplicativos..."),
                        )
                    })
                    .child(
                        div()
                            .max_h(px(168.))
                            .rounded(radius::CONTROL)
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.bg)
                            .flex()
                            .flex_row()
                            .overflow_hidden()
                            .child(
                                div()
                                    .id("open-with-apps-scroll")
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_y_scroll()
                                    .track_scroll(&self.open_with_scroll)
                                    .p(space::S4)
                                    .flex()
                                    .flex_col()
                                    .gap(space::S2)
                                    .children(app_nodes),
                            )
                            .child(scroll_handle_scrollbar(
                                self.open_with_scroll.clone(),
                                Rc::clone(&self.open_with_scroll_drag),
                                px(10.),
                                &theme,
                            )),
                    )
                    .child(
                        div()
                            .text_label()
                            .text_color(theme.text_muted)
                            .child("Ou informe um comando / executável personalizado:"),
                    )
                    .child(self.input.clone())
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
        } else {
            let cancel_h = if !is_restore_conflict_dialog {
                let h = self.ensure_focus_handle(DialogFocusKey::Cancel, cx);
                self.register_focus(&h);
                Some(h)
            } else {
                None
            };
            let confirm_h = self.ensure_focus_handle(DialogFocusKey::Confirm, cx);
            self.register_focus(&confirm_h);
            let confirm_focused = confirm_h.is_focused(window);

            let confirm_label = if is_delete_dialog {
                "Excluir permanentemente"
            } else if is_empty_trash_dialog {
                "Esvaziar lixeira"
            } else if is_restore_conflict_dialog {
                "OK"
            } else if is_open_with {
                "Abrir"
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
                    row.child(ui_button(
                        "dialog-cancel-btn",
                        "Cancelar",
                        UiButtonTone::Ghost,
                        &h,
                        focused,
                        &theme,
                        move |_, cx| {
                            e_cancel.update(cx, |this, cx| this.close(cx));
                        },
                    ))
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
                    .children(trash_icon)
                    .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                        this.confirm_hovered = *hovered;
                        cx.notify();
                    })),
                )
        };

        let card_width = if is_conflict_dialog || is_open_with {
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
