//! Context menu view for file list entries and empty space (#55).

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use futures::StreamExt;
use gpui::{
    anchored, deferred, div, point, prelude::*, px, AnyElement, Context, CursorStyle, Entity,
    EventEmitter, FocusHandle, Focusable, Hsla, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, Pixels, Point, ScrollHandle, SharedString, Size, Task, Window,
};
use kwati_core::{all_local_volumes, Location, SortColumn, SortDirection, ViewMode, VolumeKind};

use crate::actions::open_with::{
    disambiguate_app_label, executable_kind, menu_applications_for, AppInfo, ExecutableKind,
};
use crate::actions::operations::can_paste;
use crate::components::thumbnails::{render_app_icon_slot, AppIconCache};
use crate::components::{animated_icon, popup_entrance_metrics, Ellipsize, IconMotion, IconName};
use crate::motion::{
    color_lerp, is_reduced_motion, request_frame_if_active, Curve, MotionKind, MotionTracker,
    INSTANT, MENU_CASCADE_STEP, QUICK,
};
use crate::state::AppState;
use crate::theme::Theme;
use crate::tokens::{radius, size, space, Fonts, TextRole};
use crate::views::path_bar::PathSegment;

/// Actions offered by the context menu of the file list, the sidebar Places or the path bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextMenuAction {
    Open,
    RunExecutable,
    RunExecutableInTerminal,
    OpenWithApp(usize),
    OpenWithDialog,
    OpenWithOther,
    ExtractHere,
    ExtractToSubdir,
    Compress,
    Rename,
    Bookmark,
    Copy,
    CopyLocation,
    Cut,
    Paste,
    Remove,
    NewFolder,
    NewFile,
    Undo,
    Refresh,
    Properties,
    SidebarOpen(usize),
    SidebarRename(usize),
    SidebarRemove(usize),
    SidebarPlaceProperties(usize),
    DriveOpen(usize),
    DriveCopyLocation(usize),
    DrivePin(usize),
    DriveEject(usize),
    DriveProperties(usize),
    UnmountedDriveMount(usize),
    UnmountedDriveCopyDevice(usize),
    UnmountedDriveProperties(usize),
    NetworkShareOpen(usize),
    NetworkShareCopyLocation(usize),
    NetworkShareProperties(usize),
    OpenPathSegment(usize),
    SetViewMode(ViewMode),
    SetSortColumn(SortColumn),
    SetSortDirection(SortDirection),
    ToggleShowHidden,
    ToggleFoldersFirst,
    ToggleHiddenLast,
    ToggleGroupItems,
    ToggleSidebar,
    TogglePreview,
    ApplyFolderSettingsToAll,
}

/// Active listing options for the current directory shown in the empty-space context menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FolderMenuState {
    pub view_mode: ViewMode,
    pub sort_column: SortColumn,
    pub sort_direction: SortDirection,
    pub show_hidden: bool,
    pub folders_first: bool,
    pub hidden_last: bool,
    pub group_items: bool,
    pub show_sidebar: bool,
    pub show_preview: bool,
}

impl Default for FolderMenuState {
    fn default() -> Self {
        Self {
            view_mode: ViewMode::default(),
            sort_column: SortColumn::default(),
            sort_direction: SortDirection::default(),
            show_hidden: false,
            folders_first: true,
            hidden_last: false,
            group_items: false,
            show_sidebar: true,
            show_preview: false,
        }
    }
}

/// An item, submenu, or separator inside the context menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContextMenuEntry {
    Item {
        action: ContextMenuAction,
        label: Cow<'static, str>,
        shortcut: Option<&'static str>,
        enabled: bool,
        destructive: bool,
        checked: bool,
    },
    Submenu {
        icon: IconName,
        label: Cow<'static, str>,
        items: Vec<ContextMenuEntry>,
    },
    Separator,
}

/// Events emitted by [`ContextMenuView`] to [`super::MainView`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextMenuEvent {
    Execute(ContextMenuAction),
    Closed,
}

fn menu_item(
    action: ContextMenuAction,
    label: impl Into<Cow<'static, str>>,
    shortcut: Option<&'static str>,
    enabled: bool,
    destructive: bool,
) -> ContextMenuEntry {
    ContextMenuEntry::Item {
        action,
        label: label.into(),
        shortcut,
        enabled,
        destructive,
        checked: false,
    }
}

fn checked_menu_item(
    action: ContextMenuAction,
    label: impl Into<Cow<'static, str>>,
    shortcut: Option<&'static str>,
    checked: bool,
) -> ContextMenuEntry {
    ContextMenuEntry::Item {
        action,
        label: label.into(),
        shortcut,
        enabled: true,
        destructive: false,
        checked,
    }
}

fn submenu(
    icon: IconName,
    label: impl Into<Cow<'static, str>>,
    items: Vec<ContextMenuEntry>,
) -> ContextMenuEntry {
    ContextMenuEntry::Submenu {
        icon,
        label: label.into(),
        items,
    }
}

fn direction_labels_for_column(column: SortColumn) -> (&'static str, &'static str) {
    match column {
        SortColumn::Name | SortColumn::Type => ("A a Z", "Z a A"),
        SortColumn::Size => ("Menor primeiro", "Maior primeiro"),
        SortColumn::Date | SortColumn::Created | SortColumn::Accessed => {
            ("Mais antigo primeiro", "Mais recente primeiro")
        }
    }
}

fn localize_undo_label(label: Option<&'static str>) -> &'static str {
    match label {
        Some("Undo rename") => "Desfazer renomeação",
        Some("Undo new folder") => "Desfazer nova pasta",
        Some("Undo new file") => "Desfazer novo arquivo",
        Some("Undo copy") => "Desfazer cópia",
        Some("Undo move") => "Desfazer movimentação",
        Some("Undo trash") => "Desfazer envio à lixeira",
        Some(other) => other,
        None => "Desfazer",
    }
}

const UNDO_SHORTCUT: &str = if cfg!(target_os = "macos") {
    "Cmd+Z"
} else {
    "Ctrl+Z"
};

const PROPERTIES_SHORTCUT: &str = if cfg!(target_os = "macos") {
    "Cmd+I"
} else {
    "Alt+Enter"
};

fn build_multi_selection_menu_entries(
    trash_available: bool,
    all_local: bool,
) -> Vec<ContextMenuEntry> {
    let remove_label = if trash_available {
        "Mover para a Lixeira"
    } else {
        "Excluir permanentemente"
    };
    let mut entries = vec![
        menu_item(
            ContextMenuAction::Copy,
            "Copiar",
            Some("Ctrl+C"),
            true,
            false,
        ),
        menu_item(
            ContextMenuAction::CopyLocation,
            "Copiar localização",
            None,
            true,
            false,
        ),
        menu_item(
            ContextMenuAction::Cut,
            "Recortar",
            Some("Ctrl+X"),
            true,
            false,
        ),
    ];
    if all_local {
        entries.push(menu_item(
            ContextMenuAction::Compress,
            "Compactar…",
            None,
            true,
            false,
        ));
    }
    entries.push(ContextMenuEntry::Separator);
    entries.push(menu_item(
        ContextMenuAction::Remove,
        remove_label,
        Some("Delete"),
        true,
        true,
    ));
    entries.push(ContextMenuEntry::Separator);
    entries.push(menu_item(
        ContextMenuAction::Properties,
        "Propriedades",
        Some(PROPERTIES_SHORTCUT),
        true,
        false,
    ));
    entries
}

/// Builds the context menu entries applicable to the current selection, clipboard, and undo stack.
/// `folder_bookmarked` is `Some` when the selection is a single local folder, telling whether
/// the sidebar already lists it. `open_with_apps` is `Some` when the selection is a single local
/// file, listing the applications to display in the "Open With" submenu.
pub fn build_context_menu_entries(
    selected: &[Location],
    has_clipboard: bool,
    folder_bookmarked: Option<bool>,
    open_with_apps: Option<&[AppInfo]>,
    folder_state: FolderMenuState,
    undo_label: Option<&'static str>,
) -> Vec<ContextMenuEntry> {
    let local_paths = local_paths(selected);
    let trash_available = local_paths.len() == selected.len() && all_local_volumes(&local_paths);
    build_context_menu_entries_with_executable(
        selected,
        trash_available,
        has_clipboard,
        folder_bookmarked,
        open_with_apps,
        ExecutableKind::None,
        folder_state,
        undo_label,
    )
}

fn local_paths(selected: &[Location]) -> Vec<&Path> {
    selected
        .iter()
        .filter_map(|loc| match loc {
            Location::Local(path) => Some(path.as_path()),
            Location::Remote { .. } => None,
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn build_context_menu_entries_with_executable(
    selected: &[Location],
    trash_available: bool,
    has_clipboard: bool,
    folder_bookmarked: Option<bool>,
    open_with_apps: Option<&[AppInfo]>,
    exec_kind: ExecutableKind,
    folder_state: FolderMenuState,
    undo_label: Option<&'static str>,
) -> Vec<ContextMenuEntry> {
    if selected.is_empty() {
        let (asc_label, desc_label) = direction_labels_for_column(folder_state.sort_column);
        let mut entries = vec![
            menu_item(
                ContextMenuAction::Paste,
                "Colar",
                Some("Ctrl+V"),
                has_clipboard,
                false,
            ),
            menu_item(
                ContextMenuAction::NewFolder,
                "Nova pasta",
                Some("Ctrl+Shift+N"),
                true,
                false,
            ),
            menu_item(
                ContextMenuAction::NewFile,
                "Novo arquivo",
                None,
                true,
                false,
            ),
            menu_item(
                ContextMenuAction::Undo,
                localize_undo_label(undo_label),
                Some(UNDO_SHORTCUT),
                undo_label.is_some(),
                false,
            ),
            ContextMenuEntry::Separator,
            submenu(
                IconName::ViewGrid,
                "Exibir",
                vec![
                    checked_menu_item(
                        ContextMenuAction::SetViewMode(ViewMode::Details),
                        "Detalhes",
                        Some("Ctrl+1"),
                        folder_state.view_mode == ViewMode::Details,
                    ),
                    checked_menu_item(
                        ContextMenuAction::SetViewMode(ViewMode::Grid),
                        "Grade",
                        Some("Ctrl+2"),
                        folder_state.view_mode == ViewMode::Grid,
                    ),
                    checked_menu_item(
                        ContextMenuAction::SetViewMode(ViewMode::CompactList),
                        "Lista compacta",
                        Some("Ctrl+3"),
                        folder_state.view_mode == ViewMode::CompactList,
                    ),
                    ContextMenuEntry::Separator,
                    checked_menu_item(
                        ContextMenuAction::ToggleSidebar,
                        "Mostrar barra lateral",
                        Some("F9"),
                        folder_state.show_sidebar,
                    ),
                    checked_menu_item(
                        ContextMenuAction::TogglePreview,
                        "Mostrar pré-visualização",
                        Some("Alt+P"),
                        folder_state.show_preview,
                    ),
                    ContextMenuEntry::Separator,
                    ContextMenuEntry::Item {
                        action: ContextMenuAction::ToggleGroupItems,
                        label: Cow::Borrowed("Mostrar em grupos"),
                        shortcut: Some("Ctrl+G"),
                        enabled: folder_state.view_mode == ViewMode::Grid,
                        destructive: false,
                        checked: folder_state.view_mode == ViewMode::Grid
                            && folder_state.group_items,
                    },
                ],
            ),
            submenu(
                IconName::Sort,
                "Ordenar por",
                vec![
                    checked_menu_item(
                        ContextMenuAction::SetSortColumn(SortColumn::Name),
                        "Nome",
                        None,
                        folder_state.sort_column == SortColumn::Name,
                    ),
                    checked_menu_item(
                        ContextMenuAction::SetSortColumn(SortColumn::Size),
                        "Tamanho",
                        None,
                        folder_state.sort_column == SortColumn::Size,
                    ),
                    checked_menu_item(
                        ContextMenuAction::SetSortColumn(SortColumn::Date),
                        "Modificado",
                        None,
                        folder_state.sort_column == SortColumn::Date,
                    ),
                    checked_menu_item(
                        ContextMenuAction::SetSortColumn(SortColumn::Created),
                        "Criado",
                        None,
                        folder_state.sort_column == SortColumn::Created,
                    ),
                    checked_menu_item(
                        ContextMenuAction::SetSortColumn(SortColumn::Accessed),
                        "Acessado",
                        None,
                        folder_state.sort_column == SortColumn::Accessed,
                    ),
                    checked_menu_item(
                        ContextMenuAction::SetSortColumn(SortColumn::Type),
                        "Tipo",
                        None,
                        folder_state.sort_column == SortColumn::Type,
                    ),
                    ContextMenuEntry::Separator,
                    checked_menu_item(
                        ContextMenuAction::SetSortDirection(SortDirection::Ascending),
                        asc_label,
                        None,
                        folder_state.sort_direction == SortDirection::Ascending,
                    ),
                    checked_menu_item(
                        ContextMenuAction::SetSortDirection(SortDirection::Descending),
                        desc_label,
                        None,
                        folder_state.sort_direction == SortDirection::Descending,
                    ),
                    ContextMenuEntry::Separator,
                    checked_menu_item(
                        ContextMenuAction::ToggleFoldersFirst,
                        "Pastas primeiro",
                        None,
                        folder_state.folders_first,
                    ),
                    checked_menu_item(
                        ContextMenuAction::ToggleHiddenLast,
                        "Arquivos ocultos por último",
                        None,
                        folder_state.hidden_last,
                    ),
                ],
            ),
            checked_menu_item(
                ContextMenuAction::ToggleShowHidden,
                "Mostrar arquivos ocultos",
                Some("Ctrl+H"),
                folder_state.show_hidden,
            ),
            menu_item(
                ContextMenuAction::ApplyFolderSettingsToAll,
                "Aplicar a todas as pastas",
                None,
                true,
                false,
            ),
            ContextMenuEntry::Separator,
        ];
        if let Some(apps) = open_with_apps {
            entries.push(submenu(
                IconName::OpenWith,
                "Abrir com",
                build_open_with_submenu_items(apps),
            ));
        }
        if let Some(bookmarked) = folder_bookmarked {
            entries.push(menu_item(
                ContextMenuAction::Bookmark,
                "Adicionar aos Locais",
                None,
                !bookmarked,
                false,
            ));
        }
        entries.push(menu_item(
            ContextMenuAction::CopyLocation,
            "Copiar localização",
            None,
            true,
            false,
        ));
        entries.push(ContextMenuEntry::Separator);
        entries.push(menu_item(
            ContextMenuAction::Refresh,
            "Atualizar",
            Some("F5"),
            true,
            false,
        ));
        entries.push(ContextMenuEntry::Separator);
        entries.push(menu_item(
            ContextMenuAction::Properties,
            "Propriedades",
            Some(PROPERTIES_SHORTCUT),
            true,
            false,
        ));
        return entries;
    }

    let local_paths = local_paths(selected);
    let remove_label = if trash_available {
        "Mover para a Lixeira"
    } else {
        "Excluir permanentemente"
    };

    if selected.len() == 1 {
        let mut entries = vec![
            menu_item(ContextMenuAction::Open, "Abrir", Some("Enter"), true, false),
            menu_item(
                ContextMenuAction::Rename,
                "Renomear",
                Some("F2"),
                true,
                false,
            ),
        ];
        if let Some(bookmarked) = folder_bookmarked {
            entries.push(menu_item(
                ContextMenuAction::Bookmark,
                "Adicionar aos Locais",
                None,
                !bookmarked,
                false,
            ));
        }
        if !matches!(
            exec_kind,
            ExecutableKind::None | ExecutableKind::WindowsExecutable
        ) {
            entries.push(menu_item(
                ContextMenuAction::RunExecutable,
                "Executar",
                None,
                true,
                false,
            ));
            entries.push(menu_item(
                ContextMenuAction::RunExecutableInTerminal,
                "Executar no terminal",
                None,
                true,
                false,
            ));
        }
        if let Some(apps) = open_with_apps {
            entries.push(submenu(
                IconName::OpenWith,
                "Abrir com",
                build_open_with_submenu_items(apps),
            ));
        }
        if let Location::Local(path) = &selected[0] {
            if folder_bookmarked.is_none() && kwati_core::is_archive_path(path) {
                let subdir_name = kwati_core::suggested_extract_dir(path)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "pasta".to_string());
                entries.push(menu_item(
                    ContextMenuAction::ExtractHere,
                    "Extrair aqui",
                    None,
                    true,
                    false,
                ));
                entries.push(menu_item(
                    ContextMenuAction::ExtractToSubdir,
                    format!("Extrair para {subdir_name}…"),
                    None,
                    true,
                    false,
                ));
            }
            entries.push(menu_item(
                ContextMenuAction::Compress,
                "Compactar…",
                None,
                true,
                false,
            ));
        }
        entries.extend([
            ContextMenuEntry::Separator,
            menu_item(
                ContextMenuAction::Copy,
                "Copiar",
                Some("Ctrl+C"),
                true,
                false,
            ),
            menu_item(
                ContextMenuAction::CopyLocation,
                "Copiar localização",
                None,
                true,
                false,
            ),
            menu_item(
                ContextMenuAction::Cut,
                "Recortar",
                Some("Ctrl+X"),
                true,
                false,
            ),
            menu_item(
                ContextMenuAction::Paste,
                "Colar",
                Some("Ctrl+V"),
                has_clipboard,
                false,
            ),
            ContextMenuEntry::Separator,
            menu_item(
                ContextMenuAction::Remove,
                remove_label,
                Some("Delete"),
                true,
                true,
            ),
            ContextMenuEntry::Separator,
            menu_item(
                ContextMenuAction::Properties,
                "Propriedades",
                Some(PROPERTIES_SHORTCUT),
                true,
                false,
            ),
        ]);
        entries
    } else {
        let all_local = local_paths.len() == selected.len();
        build_multi_selection_menu_entries(trash_available, all_local)
    }
}

fn build_open_with_submenu_items(apps: &[AppInfo]) -> Vec<ContextMenuEntry> {
    let mut items = Vec::with_capacity(apps.len() + 3);
    if !apps.is_empty() {
        for (ix, app) in apps.iter().enumerate() {
            let base = match disambiguate_app_label(app, apps) {
                Some(sub) => format!("{} — {sub}", app.name),
                None => app.name.clone(),
            };
            let label: Cow<'static, str> = if app.is_default {
                Cow::Owned(format!("{base} (Padrão)"))
            } else {
                Cow::Owned(base)
            };
            items.push(menu_item(
                ContextMenuAction::OpenWithApp(ix),
                label,
                None,
                true,
                false,
            ));
        }
        items.push(ContextMenuEntry::Separator);
    }
    items.push(menu_item(
        ContextMenuAction::OpenWithDialog,
        "Escolher / definir padrão...",
        None,
        true,
        false,
    ));
    items.push(menu_item(
        ContextMenuAction::OpenWithOther,
        "Outro aplicativo...",
        None,
        true,
        false,
    ));
    items
}

/// Builds the context menu entries for a sidebar Places item at `index`.
/// Trash can be opened, while folders can be opened, renamed, removed from Places, or inspected.
pub fn build_sidebar_place_menu_entries(index: usize, is_trash: bool) -> Vec<ContextMenuEntry> {
    if is_trash {
        return vec![menu_item(
            ContextMenuAction::SidebarOpen(index),
            "Abrir",
            None,
            true,
            false,
        )];
    }
    vec![
        menu_item(
            ContextMenuAction::SidebarOpen(index),
            "Abrir",
            None,
            true,
            false,
        ),
        menu_item(
            ContextMenuAction::SidebarRename(index),
            "Renomear",
            None,
            true,
            false,
        ),
        ContextMenuEntry::Separator,
        menu_item(
            ContextMenuAction::SidebarRemove(index),
            "Remover dos Locais",
            None,
            true,
            false,
        ),
        ContextMenuEntry::Separator,
        menu_item(
            ContextMenuAction::SidebarPlaceProperties(index),
            "Propriedades",
            None,
            true,
            false,
        ),
    ]
}

/// Builds the context menu entries for a mounted storage drive in the sidebar.
pub fn build_drive_menu_entries(
    index: usize,
    is_mounted: bool,
    is_removable: bool,
    is_ejecting: bool,
    is_pinned: bool,
) -> Vec<ContextMenuEntry> {
    let mut entries = vec![
        menu_item(
            ContextMenuAction::DriveOpen(index),
            "Abrir",
            None,
            is_mounted,
            false,
        ),
        menu_item(
            ContextMenuAction::DriveCopyLocation(index),
            "Copiar localização",
            None,
            is_mounted,
            false,
        ),
        menu_item(
            ContextMenuAction::DrivePin(index),
            "Adicionar aos Locais",
            None,
            is_mounted && !is_pinned,
            false,
        ),
    ];
    if is_removable && is_mounted {
        entries.push(ContextMenuEntry::Separator);
        entries.push(menu_item(
            ContextMenuAction::DriveEject(index),
            if is_ejecting { "Ejetando…" } else { "Ejetar" },
            None,
            !is_ejecting,
            false,
        ));
    }
    entries.push(ContextMenuEntry::Separator);
    entries.push(menu_item(
        ContextMenuAction::DriveProperties(index),
        "Propriedades",
        None,
        true,
        false,
    ));
    entries
}

/// Builds the context menu entries for an unmounted removable drive in the sidebar.
pub fn build_unmounted_drive_menu_entries(
    index: usize,
    is_mounting: bool,
    has_device: bool,
) -> Vec<ContextMenuEntry> {
    vec![
        menu_item(
            ContextMenuAction::UnmountedDriveMount(index),
            if is_mounting { "Montando…" } else { "Montar" },
            None,
            !is_mounting,
            false,
        ),
        menu_item(
            ContextMenuAction::UnmountedDriveCopyDevice(index),
            "Copiar dispositivo",
            None,
            has_device,
            false,
        ),
        ContextMenuEntry::Separator,
        menu_item(
            ContextMenuAction::UnmountedDriveProperties(index),
            "Propriedades",
            None,
            true,
            false,
        ),
    ]
}

/// Builds the context menu entries for a mounted network share in the sidebar.
pub fn build_network_share_menu_entries(index: usize) -> Vec<ContextMenuEntry> {
    vec![
        menu_item(
            ContextMenuAction::NetworkShareOpen(index),
            "Abrir",
            None,
            true,
            false,
        ),
        menu_item(
            ContextMenuAction::NetworkShareCopyLocation(index),
            "Copiar localização",
            None,
            true,
            false,
        ),
        ContextMenuEntry::Separator,
        menu_item(
            ContextMenuAction::NetworkShareProperties(index),
            "Propriedades",
            None,
            true,
            false,
        ),
    ]
}

const CARD_W: f32 = 256.0;
const SUBMENU_W: f32 = 232.0;

fn is_entry_navigable(entry: &ContextMenuEntry) -> bool {
    match entry {
        ContextMenuEntry::Item { enabled, .. } => *enabled,
        ContextMenuEntry::Submenu { items, .. } => items.iter().any(is_entry_navigable),
        ContextMenuEntry::Separator => false,
    }
}

fn first_enabled_index_in(entries: &[ContextMenuEntry]) -> Option<usize> {
    entries.iter().position(is_entry_navigable)
}

fn next_enabled_index_in(
    entries: &[ContextMenuEntry],
    current: Option<usize>,
    forward: bool,
) -> Option<usize> {
    let len = entries.len();
    if len == 0 {
        return None;
    }
    let start = current.unwrap_or(0);
    for step in 1..=len {
        let candidate = if forward {
            (start + step) % len
        } else {
            (start + len - (step % len)) % len
        };
        if entries.get(candidate).is_some_and(is_entry_navigable) {
            return Some(candidate);
        }
    }
    None
}

fn estimated_menu_height(entries: &[ContextMenuEntry]) -> Pixels {
    let pad = space::S4 * 2.0 + px(2.);
    let gaps = if entries.len() > 1 {
        space::S2 * ((entries.len() - 1) as f32)
    } else {
        px(0.)
    };
    let rows: Pixels = entries.iter().fold(px(0.), |acc, entry| {
        acc + match entry {
            ContextMenuEntry::Separator => px(1.) + space::S2 * 2.0,
            ContextMenuEntry::Item { .. } | ContextMenuEntry::Submenu { .. } => size::MENU_ROW,
        }
    });
    pad + rows + gaps
}

fn row_y_offset(entries: &[ContextMenuEntry], target_ix: usize) -> Pixels {
    let mut y = space::S4 + px(1.);
    for entry in entries.iter().take(target_ix) {
        y += match entry {
            ContextMenuEntry::Separator => px(1.) + space::S2 * 2.0,
            ContextMenuEntry::Item { .. } | ContextMenuEntry::Submenu { .. } => size::MENU_ROW,
        };
        y += space::S2;
    }
    y
}

fn menu_max_height(viewport: Size<Pixels>) -> Pixels {
    (viewport.height - px(16.)).max(size::MENU_ROW * 4.0)
}

/// The scroll state of one card. A key moves the offset at once, not on the next prepaint, so
/// that every way of scrolling looks the same to the render that follows it.
#[derive(Default)]
struct MenuScroll {
    handle: ScrollHandle,
    drawn_y: Pixels,
}

impl MenuScroll {
    /// The offset within its limits, which the wheel overshoots until the next prepaint.
    fn y(&self) -> Pixels {
        self.handle
            .offset()
            .y
            .clamp(-self.handle.max_offset().height, px(0.))
    }

    fn moved_since_last_render(&mut self) -> bool {
        let y = self.y();
        std::mem::replace(&mut self.drawn_y, y) != y
    }

    /// The distance from the top of the visible area to the row, and from the row to its bottom.
    fn room_around(&self, ix: usize) -> Option<(Pixels, Pixels)> {
        let row = self.handle.bounds_for_item(ix)?;
        let view = self.handle.bounds();
        let y = self.y();
        Some((row.top() + y - view.top(), view.bottom() - row.bottom() - y))
    }

    fn hides(&self, ix: usize) -> bool {
        self.room_around(ix)
            .is_some_and(|(above, below)| above.min(below) <= -size::MENU_ROW)
    }

    fn reveal(&self, ix: usize) {
        let Some((above, below)) = self.room_around(ix) else {
            return;
        };
        let shift = if above < px(0.) {
            -above
        } else {
            below.min(px(0.))
        };
        self.handle.set_offset(point(px(0.), self.y() + shift));
    }
}

/// Whether both entries are the same row of the menu, whatever its label or state says now.
fn is_same_row(a: &ContextMenuEntry, b: &ContextMenuEntry) -> bool {
    match (a, b) {
        (ContextMenuEntry::Item { action: a, .. }, ContextMenuEntry::Item { action: b, .. }) => {
            a == b
        }
        (
            ContextMenuEntry::Submenu { label: a, .. },
            ContextMenuEntry::Submenu { label: b, .. },
        ) => a == b,
        (ContextMenuEntry::Separator, ContextMenuEntry::Separator) => true,
        _ => false,
    }
}

fn same_rows(a: &[ContextMenuEntry], b: &[ContextMenuEntry]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| is_same_row(a, b))
}

/// Where the row at `ix` of `old` is in `new`.
fn moved_row(old: &[ContextMenuEntry], new: &[ContextMenuEntry], ix: usize) -> Option<usize> {
    let row = old.get(ix)?;
    new.iter().position(|entry| is_same_row(entry, row))
}

/// Where the focus at `ix` of `old` goes in `new`: to the same row, kept in view if it was, or to
/// the first row that takes the focus when that one is gone.
fn follow_focus(
    old: &[ContextMenuEntry],
    new: &[ContextMenuEntry],
    ix: usize,
    scroll: &MenuScroll,
) -> Option<usize> {
    let followed = moved_row(old, new, ix)
        .filter(|&ix| is_entry_navigable(&new[ix]))
        .or_else(|| first_enabled_index_in(new))?;
    if followed != ix && !scroll.hides(ix) {
        // The new row has no bounds until it is laid out, so `MenuScroll::reveal` cannot see it.
        scroll.handle.scroll_to_item(followed);
    }
    Some(followed)
}

fn submenu_items(
    entries: &[ContextMenuEntry],
    parent_ix: Option<usize>,
) -> Option<&[ContextMenuEntry]> {
    match entries.get(parent_ix?) {
        Some(ContextMenuEntry::Submenu { items, .. }) => Some(items),
        _ => None,
    }
}

fn submenu_anchor_position(
    menu_pos: Point<Pixels>,
    main_entries: &[ContextMenuEntry],
    main_scroll_y: Pixels,
    parent_ix: usize,
    submenu_entries: &[ContextMenuEntry],
    viewport: Size<Pixels>,
) -> Point<Pixels> {
    let margin = px(8.);
    let main_h = estimated_menu_height(main_entries);
    let sub_h = estimated_menu_height(submenu_entries);
    let main_x = menu_pos
        .x
        .min((viewport.width - px(CARD_W) - margin).max(margin))
        .max(margin);
    let main_y = menu_pos
        .y
        .min((viewport.height - main_h - margin).max(margin))
        .max(margin);

    let sub_x = if main_x + px(CARD_W) + px(SUBMENU_W) + margin <= viewport.width {
        main_x + px(CARD_W) - px(2.)
    } else {
        (main_x - px(SUBMENU_W) + px(2.)).max(margin)
    };
    let raw_sub_y = main_y + main_scroll_y + row_y_offset(main_entries, parent_ix) - space::S4;
    let sub_y = raw_sub_y
        .min((viewport.height - sub_h - margin).max(margin))
        .max(margin);
    point(sub_x, sub_y)
}

/// Floating context menu anchored at the pointer or focused list row.
pub struct ContextMenuView {
    app_state: Entity<AppState>,
    focus_handle: FocusHandle,
    is_open: bool,
    position: Point<Pixels>,
    entries: Vec<ContextMenuEntry>,
    open_with_target: Option<PathBuf>,
    open_with_apps: Vec<AppInfo>,
    path_targets: Vec<Location>,
    focused_index: Option<usize>,
    hovered_index: Option<usize>,
    open_submenu: Option<usize>,
    submenu_focused_index: Option<usize>,
    submenu_hovered_index: Option<usize>,
    menu_scroll: MenuScroll,
    submenu_scroll: MenuScroll,
    opened_at: Option<Instant>,
    motion: MotionTracker<usize>,
    load_generation: u64,
    load_task: Option<Task<()>>,
    app_icons: AppIconCache,
    app_icon_inflight: Vec<String>,
    app_icon_task: Option<Task<()>>,
}

impl EventEmitter<ContextMenuEvent> for ContextMenuView {}

impl Focusable for ContextMenuView {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ContextMenuView {
    pub fn new(app_state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        Self {
            app_state,
            focus_handle: cx.focus_handle(),
            is_open: false,
            position: point(px(0.), px(0.)),
            entries: Vec::new(),
            open_with_target: None,
            open_with_apps: Vec::new(),
            path_targets: Vec::new(),
            focused_index: None,
            hovered_index: None,
            open_submenu: None,
            submenu_focused_index: None,
            submenu_hovered_index: None,
            menu_scroll: MenuScroll::default(),
            submenu_scroll: MenuScroll::default(),
            opened_at: None,
            motion: MotionTracker::new(),
            load_generation: 0,
            load_task: None,
            app_icons: AppIconCache::default(),
            app_icon_inflight: Vec::new(),
            app_icon_task: None,
        }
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
                    .update(cx, |menu, cx| {
                        menu.app_icons.insert_batch(batch, cx);
                        cx.notify();
                    })
                    .is_ok();
                if !updated {
                    break;
                }
            }
            let _ = this.update(cx, |menu, _| {
                let remaining = std::mem::take(&mut menu.app_icon_inflight);
                menu.app_icons.release_loading(&remaining);
                menu.app_icon_task = None;
            });
        }));
    }

    fn cancel_pending_load(&mut self) {
        self.load_task = None;
        self.load_generation = self.load_generation.wrapping_add(1);
    }

    /// Replaces the rows of the open menu. The focus and the open submenu follow their rows, so
    /// that Enter runs the action that had the focus.
    fn replace_entries(&mut self, entries: Vec<ContextMenuEntry>) {
        let old = std::mem::replace(&mut self.entries, entries);
        if !same_rows(&old, &self.entries) {
            self.hovered_index = None;
            self.submenu_hovered_index = None;
        }
        self.focused_index = self
            .focused_index
            .and_then(|ix| follow_focus(&old, &self.entries, ix, &self.menu_scroll));

        let Some(old_parent) = self.open_submenu else {
            return;
        };
        self.open_submenu = moved_row(&old, &self.entries, old_parent);
        let (Some(old_items), Some(items)) = (
            submenu_items(&old, Some(old_parent)),
            submenu_items(&self.entries, self.open_submenu),
        ) else {
            self.open_submenu = None;
            self.submenu_focused_index = None;
            self.submenu_hovered_index = None;
            return;
        };
        if !same_rows(old_items, items) {
            self.submenu_hovered_index = None;
        }
        self.submenu_focused_index = self
            .submenu_focused_index
            .and_then(|ix| follow_focus(old_items, items, ix, &self.submenu_scroll));
    }

    pub fn is_open(&self) -> bool {
        self.is_open
    }

    pub fn entries(&self) -> &[ContextMenuEntry] {
        &self.entries
    }

    pub fn open_with_target(&self) -> Option<&PathBuf> {
        self.open_with_target.as_ref()
    }

    pub fn open_with_apps(&self) -> &[AppInfo] {
        &self.open_with_apps
    }

    pub fn path_targets(&self) -> &[Location] {
        &self.path_targets
    }

    pub fn position(&self) -> Point<Pixels> {
        self.position
    }

    pub fn open_submenu(&self) -> Option<usize> {
        self.open_submenu
    }

    /// The rows highlighted by the pointer, in the menu and in its submenu.
    pub fn hovered_rows(&self) -> (Option<usize>, Option<usize>) {
        (self.hovered_index, self.submenu_hovered_index)
    }

    pub fn open_submenu_entries(&self) -> Option<&[ContextMenuEntry]> {
        submenu_items(&self.entries, self.open_submenu)
    }

    /// Opens the menu at `position` with items matching the current selection and clipboard.
    pub fn open_at(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_pending_load();

        enum MenuSelectionKind {
            Empty {
                folder_bookmarked: Option<bool>,
                open_with_target: Option<PathBuf>,
            },
            Single {
                location: Location,
                folder_bookmarked: Option<bool>,
                open_with_target: Option<PathBuf>,
            },
            Multi {
                local_dir: Option<PathBuf>,
                all_local: bool,
            },
        }

        let (selection_kind, folder_state, undo_label) = {
            let state = self.app_state.read(cx);
            let current_folder_targets = || match &state.current_location {
                Location::Local(path) => (Some(state.is_place_pinned(path)), Some(path.clone())),
                Location::Remote { .. } => (None, None),
            };
            let selection_kind = match state.selection.len() {
                0 => {
                    let (folder_bookmarked, open_with_target) = current_folder_targets();
                    MenuSelectionKind::Empty {
                        folder_bookmarked,
                        open_with_target,
                    }
                }
                1 => match state.selected_entry() {
                    Some(entry) => {
                        let location = state.location_of(entry);
                        let (folder_bookmarked, open_with_target) = match &location {
                            Location::Local(path) => {
                                let bookmarked =
                                    entry.is_dir().then(|| state.is_place_pinned(path));
                                (bookmarked, Some(path.clone()))
                            }
                            Location::Remote { .. } => (None, None),
                        };
                        MenuSelectionKind::Single {
                            location,
                            folder_bookmarked,
                            open_with_target,
                        }
                    }
                    None => {
                        let (folder_bookmarked, open_with_target) = current_folder_targets();
                        MenuSelectionKind::Empty {
                            folder_bookmarked,
                            open_with_target,
                        }
                    }
                },
                _ => {
                    let local_dir = match &state.current_location {
                        Location::Local(dir) => Some(dir.clone()),
                        Location::Remote { .. } => None,
                    };
                    let all_local = local_dir.is_some()
                        && state
                            .selected_locations()
                            .iter()
                            .all(|loc| matches!(loc, Location::Local(_)));
                    MenuSelectionKind::Multi {
                        local_dir,
                        all_local,
                    }
                }
            };
            let chosen = state.chosen_folder_settings();
            let folder_state = FolderMenuState {
                view_mode: chosen.view_mode,
                sort_column: chosen.sort_column,
                sort_direction: chosen.sort_direction,
                show_hidden: chosen.show_hidden,
                folders_first: chosen.folders_first,
                hidden_last: chosen.hidden_last,
                group_items: chosen.group_items,
                show_sidebar: state.panels.sidebar_open,
                show_preview: state.panels.preview_open,
            };
            (selection_kind, folder_state, state.undo_stack.undo_label())
        };
        let has_clipboard = can_paste(cx);
        match selection_kind {
            MenuSelectionKind::Empty {
                folder_bookmarked,
                open_with_target,
            } => {
                self.open_with_target = open_with_target.clone();
                self.open_with_apps.clear();
                self.entries = build_context_menu_entries(
                    &[],
                    has_clipboard,
                    folder_bookmarked,
                    self.open_with_target.as_ref().map(|_| [].as_slice()),
                    folder_state,
                    undo_label,
                );
                if let Some(target_path) = open_with_target {
                    let generation = self.load_generation;
                    let queries = self.app_state.read(cx).volume_queries();
                    self.load_task = Some(cx.spawn(async move |this, cx| {
                        let question = {
                            let target_path = target_path.clone();
                            move || menu_applications_for(&target_path)
                        };
                        let Ok(apps) = queries
                            .ask_within(
                                Duration::MAX,
                                cx.background_executor(),
                                target_path,
                                question,
                            )
                            .await
                        else {
                            return;
                        };
                        let _ = this.update(cx, |menu, cx| {
                            if !menu.is_open || menu.load_generation != generation {
                                return;
                            }
                            menu.load_task = None;
                            let icon_refs = apps.iter().map(|app| app.icon_name.clone()).collect();
                            menu.open_with_apps = apps;
                            let entries = build_context_menu_entries(
                                &[],
                                has_clipboard,
                                folder_bookmarked,
                                Some(menu.open_with_apps.as_slice()),
                                folder_state,
                                undo_label,
                            );
                            menu.replace_entries(entries);
                            menu.schedule_app_icons(icon_refs, cx);
                            cx.notify();
                        });
                    }));
                }
            }
            MenuSelectionKind::Single {
                location,
                folder_bookmarked,
                open_with_target,
            } => {
                self.open_with_target = open_with_target.clone();
                self.open_with_apps.clear();
                self.entries = build_context_menu_entries_with_executable(
                    std::slice::from_ref(&location),
                    matches!(location, Location::Local(_)),
                    has_clipboard,
                    folder_bookmarked,
                    self.open_with_target.as_ref().map(|_| [].as_slice()),
                    ExecutableKind::None,
                    folder_state,
                    undo_label,
                );
                if let Some(target_path) = open_with_target {
                    let generation = self.load_generation;
                    let loc = location;
                    let queries = self.app_state.read(cx).volume_queries();
                    self.load_task = Some(cx.spawn(async move |this, cx| {
                        let question = {
                            let (queries, target_path) = (queries.clone(), target_path.clone());
                            move || {
                                let trash_available = queries.all_local(&[&target_path]);
                                let apps = menu_applications_for(&target_path);
                                (trash_available, apps, executable_kind(&target_path))
                            }
                        };
                        let Ok((trash_available, apps, exec_kind)) = queries
                            .ask_within(
                                Duration::MAX,
                                cx.background_executor(),
                                target_path,
                                question,
                            )
                            .await
                        else {
                            return;
                        };
                        let _ = this.update(cx, |menu, cx| {
                            if !menu.is_open || menu.load_generation != generation {
                                return;
                            }
                            menu.load_task = None;
                            let icon_refs = apps.iter().map(|app| app.icon_name.clone()).collect();
                            menu.open_with_apps = apps;
                            let entries = build_context_menu_entries_with_executable(
                                std::slice::from_ref(&loc),
                                trash_available,
                                has_clipboard,
                                folder_bookmarked,
                                Some(menu.open_with_apps.as_slice()),
                                exec_kind,
                                folder_state,
                                undo_label,
                            );
                            menu.replace_entries(entries);
                            menu.schedule_app_icons(icon_refs, cx);
                            cx.notify();
                        });
                    }));
                }
            }
            MenuSelectionKind::Multi {
                local_dir,
                all_local,
            } => {
                self.open_with_target = None;
                self.open_with_apps.clear();
                let initial_trash = all_local;
                self.entries = build_multi_selection_menu_entries(initial_trash, all_local);
                if let Some(dir) = local_dir {
                    let generation = self.load_generation;
                    let queries = self.app_state.read(cx).volume_queries();
                    self.load_task = Some(cx.spawn(async move |this, cx| {
                        let question = {
                            let (queries, dir) = (queries.clone(), dir.clone());
                            move || all_local && queries.kind(&dir) == VolumeKind::Local
                        };
                        let Ok(trash_available) = queries
                            .ask_within(Duration::MAX, cx.background_executor(), dir, question)
                            .await
                        else {
                            return;
                        };
                        let _ = this.update(cx, |menu, cx| {
                            if !menu.is_open || menu.load_generation != generation {
                                return;
                            }
                            menu.load_task = None;
                            if trash_available != initial_trash {
                                let entries =
                                    build_multi_selection_menu_entries(trash_available, all_local);
                                menu.replace_entries(entries);
                                cx.notify();
                            }
                        });
                    }));
                }
            }
        }
        self.position = position;
        self.focused_index = first_enabled_index_in(&self.entries);
        self.hovered_index = None;
        self.open_submenu = None;
        self.submenu_focused_index = None;
        self.submenu_hovered_index = None;
        self.menu_scroll = MenuScroll::default();
        self.opened_at = Some(Instant::now());
        self.motion.clear();
        self.is_open = true;
        self.focus_handle.focus(window);
        cx.notify();
    }

    /// Opens the menu at `position` for a sidebar Places item.
    pub fn open_for_sidebar_place_at(
        &mut self,
        index: usize,
        is_trash: bool,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_entries(
            build_sidebar_place_menu_entries(index, is_trash),
            position,
            window,
            cx,
        );
    }

    /// Opens the menu at `position` for a mounted drive in the sidebar.
    #[allow(clippy::too_many_arguments)]
    pub fn open_for_drive_at(
        &mut self,
        index: usize,
        is_mounted: bool,
        is_removable: bool,
        is_ejecting: bool,
        is_pinned: bool,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_entries(
            build_drive_menu_entries(index, is_mounted, is_removable, is_ejecting, is_pinned),
            position,
            window,
            cx,
        );
    }

    /// Opens the menu at `position` for an unmounted drive in the sidebar.
    pub fn open_for_unmounted_drive_at(
        &mut self,
        index: usize,
        is_mounting: bool,
        has_device: bool,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_entries(
            build_unmounted_drive_menu_entries(index, is_mounting, has_device),
            position,
            window,
            cx,
        );
    }

    /// Opens the menu at `position` for a mounted network share in the sidebar.
    pub fn open_for_network_share_at(
        &mut self,
        index: usize,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_entries(
            build_network_share_menu_entries(index),
            position,
            window,
            cx,
        );
    }

    /// Opens the menu at `position` with the path bar's collapsed `segments`.
    pub fn open_for_path_segments_at(
        &mut self,
        segments: Vec<PathSegment>,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (labels, targets): (Vec<_>, Vec<_>) = segments
            .into_iter()
            .filter_map(|segment| Some((segment.label, segment.target?)))
            .unzip();
        let entries = labels
            .into_iter()
            .enumerate()
            .map(|(ix, label)| {
                menu_item(
                    ContextMenuAction::OpenPathSegment(ix),
                    label.to_string(),
                    None,
                    true,
                    false,
                )
            })
            .collect();
        self.path_targets = targets;
        self.open_entries(entries, position, window, cx);
    }

    fn open_entries(
        &mut self,
        entries: Vec<ContextMenuEntry>,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_pending_load();
        self.open_with_target = None;
        self.open_with_apps.clear();
        self.entries = entries;
        self.position = position;
        self.focused_index = first_enabled_index_in(&self.entries);
        self.hovered_index = None;
        self.open_submenu = None;
        self.submenu_focused_index = None;
        self.submenu_hovered_index = None;
        self.menu_scroll = MenuScroll::default();
        self.opened_at = Some(Instant::now());
        self.motion.clear();
        self.is_open = true;
        self.focus_handle.focus(window);
        cx.notify();
    }

    /// Closes the menu and notifies listeners to restore focus.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.cancel_pending_load();
        if !self.is_open {
            return;
        }
        self.is_open = false;
        self.entries.clear();
        self.open_with_target = None;
        self.open_with_apps.clear();
        self.focused_index = None;
        self.hovered_index = None;
        self.open_submenu = None;
        self.submenu_focused_index = None;
        self.submenu_hovered_index = None;
        self.opened_at = None;
        self.motion.clear();
        cx.emit(ContextMenuEvent::Closed);
        cx.notify();
    }

    fn trigger(&mut self, action: ContextMenuAction, cx: &mut Context<Self>) {
        self.cancel_pending_load();
        self.is_open = false;
        self.entries.clear();
        self.focused_index = None;
        self.hovered_index = None;
        self.open_submenu = None;
        self.submenu_focused_index = None;
        self.submenu_hovered_index = None;
        cx.emit(ContextMenuEvent::Execute(action));
        cx.notify();
    }

    fn open_submenu_at(&mut self, ix: usize, focus_first: bool, cx: &mut Context<Self>) {
        let Some(ContextMenuEntry::Submenu { items, .. }) = self.entries.get(ix) else {
            return;
        };
        if self.open_submenu != Some(ix) {
            self.submenu_scroll = MenuScroll::default();
        }
        self.open_submenu = Some(ix);
        self.submenu_hovered_index = None;
        self.submenu_focused_index = if focus_first {
            first_enabled_index_in(items)
        } else {
            None
        };
        if let Some(first) = self.submenu_focused_index {
            self.submenu_scroll.reveal(first);
        }
        cx.notify();
    }

    fn move_focus(&mut self, forward: bool, cx: &mut Context<Self>) {
        if let (Some(parent_ix), Some(_)) = (self.open_submenu, self.submenu_focused_index) {
            if let Some(ContextMenuEntry::Submenu { items, .. }) = self.entries.get(parent_ix) {
                if let Some(next) =
                    next_enabled_index_in(items, self.submenu_focused_index, forward)
                {
                    self.submenu_focused_index = Some(next);
                    self.submenu_scroll.reveal(next);
                    cx.notify();
                }
            }
            return;
        }

        if let Some(next) = next_enabled_index_in(&self.entries, self.focused_index, forward) {
            self.focused_index = Some(next);
            self.menu_scroll.reveal(next);
            if self.open_submenu != Some(next) {
                self.open_submenu = None;
                self.submenu_focused_index = None;
                self.submenu_hovered_index = None;
            }
            cx.notify();
        }
    }

    /// The pointer gets no event when rows move under it, so a hover kept from before would
    /// highlight one action while a click ran another.
    fn drop_what_scrolled_away(&mut self) {
        if self.menu_scroll.moved_since_last_render() {
            self.hovered_index = None;
            if self
                .open_submenu
                .is_some_and(|ix| self.menu_scroll.hides(ix))
            {
                self.open_submenu = None;
                self.submenu_focused_index = None;
                self.submenu_hovered_index = None;
            }
        }
        if self.submenu_scroll.moved_since_last_render() {
            self.submenu_hovered_index = None;
        }
    }

    /// Brings the focused row back when the wheel took it out of view. Returns whether it did.
    fn reveal_hidden_focus(&self) -> bool {
        let (scroll, focused) = match self.submenu_focused_index {
            Some(ix) => (&self.submenu_scroll, Some(ix)),
            None => (&self.menu_scroll, self.focused_index),
        };
        let hidden = focused.filter(|ix| scroll.hides(*ix));
        if let Some(ix) = hidden {
            scroll.reveal(ix);
        }
        hidden.is_some()
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_open {
            return;
        }
        let key = event.keystroke.key.as_str();
        // The first press only shows the row: nobody should run an action they cannot see.
        if matches!(key, "right" | "enter" | "space") && self.reveal_hidden_focus() {
            cx.stop_propagation();
            cx.notify();
            return;
        }
        match key {
            "escape" => {
                cx.stop_propagation();
                self.close(cx);
            }
            "down" => {
                cx.stop_propagation();
                self.move_focus(true, cx);
            }
            "up" => {
                cx.stop_propagation();
                self.move_focus(false, cx);
            }
            "right" => {
                if self.submenu_focused_index.is_none() {
                    if let Some(ix) = self.focused_index {
                        if matches!(self.entries.get(ix), Some(ContextMenuEntry::Submenu { .. })) {
                            cx.stop_propagation();
                            self.open_submenu_at(ix, true, cx);
                        }
                    }
                }
            }
            "left" => {
                if self.open_submenu.is_some() && self.submenu_focused_index.is_some() {
                    cx.stop_propagation();
                    self.open_submenu = None;
                    self.submenu_focused_index = None;
                    self.submenu_hovered_index = None;
                    cx.notify();
                }
            }
            "enter" | "space" => {
                cx.stop_propagation();
                if let (Some(parent_ix), Some(sub_ix)) =
                    (self.open_submenu, self.submenu_focused_index)
                {
                    if let Some(ContextMenuEntry::Submenu { items, .. }) =
                        self.entries.get(parent_ix)
                    {
                        if let Some(ContextMenuEntry::Item {
                            action,
                            enabled: true,
                            ..
                        }) = items.get(sub_ix)
                        {
                            self.trigger(*action, cx);
                            return;
                        }
                    }
                }
                if let Some(ix) = self.focused_index {
                    match self.entries.get(ix) {
                        Some(ContextMenuEntry::Item {
                            action,
                            enabled: true,
                            ..
                        }) => {
                            let action = *action;
                            self.trigger(action, cx);
                        }
                        Some(ContextMenuEntry::Submenu { .. }) => {
                            self.open_submenu_at(ix, true, cx);
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
}

/// The leading icon of `action`, or `None` for an option that shows a check mark in its place.
pub fn menu_action_icon(action: ContextMenuAction) -> Option<IconName> {
    match action {
        ContextMenuAction::Open
        | ContextMenuAction::OpenPathSegment(_)
        | ContextMenuAction::DriveOpen(_)
        | ContextMenuAction::NetworkShareOpen(_) => Some(IconName::Folder),
        ContextMenuAction::RunExecutable => Some(IconName::FileBinary),
        ContextMenuAction::RunExecutableInTerminal => Some(IconName::FileScript),
        ContextMenuAction::Copy
        | ContextMenuAction::CopyLocation
        | ContextMenuAction::DriveCopyLocation(_)
        | ContextMenuAction::UnmountedDriveCopyDevice(_)
        | ContextMenuAction::NetworkShareCopyLocation(_) => Some(IconName::Copy),
        ContextMenuAction::Remove => Some(IconName::Trash),
        ContextMenuAction::NewFolder => Some(IconName::Folder),
        ContextMenuAction::NewFile => Some(IconName::File),
        ContextMenuAction::Refresh => Some(IconName::Refresh),
        ContextMenuAction::Properties
        | ContextMenuAction::SidebarPlaceProperties(_)
        | ContextMenuAction::DriveProperties(_)
        | ContextMenuAction::UnmountedDriveProperties(_)
        | ContextMenuAction::NetworkShareProperties(_) => Some(IconName::Info),
        ContextMenuAction::DriveEject(_) => Some(IconName::Eject),
        ContextMenuAction::UnmountedDriveMount(_) => Some(IconName::Drive),
        ContextMenuAction::SidebarRemove(_) => Some(IconName::Close),
        ContextMenuAction::OpenWithApp(_)
        | ContextMenuAction::OpenWithDialog
        | ContextMenuAction::OpenWithOther => Some(IconName::OpenWith),
        ContextMenuAction::ExtractHere | ContextMenuAction::Compress => Some(IconName::FileArchive),
        ContextMenuAction::ExtractToSubdir => Some(IconName::Folder),
        ContextMenuAction::Rename | ContextMenuAction::SidebarRename(_) => Some(IconName::Rename),
        ContextMenuAction::Bookmark | ContextMenuAction::DrivePin(_) => Some(IconName::Bookmark),
        ContextMenuAction::Cut => Some(IconName::Cut),
        ContextMenuAction::Paste => Some(IconName::Paste),
        ContextMenuAction::Undo => Some(IconName::Undo),
        ContextMenuAction::SidebarOpen(_) => Some(IconName::Folder),
        ContextMenuAction::ApplyFolderSettingsToAll => Some(IconName::Settings),
        ContextMenuAction::SetViewMode(_)
        | ContextMenuAction::SetSortColumn(_)
        | ContextMenuAction::SetSortDirection(_)
        | ContextMenuAction::ToggleShowHidden
        | ContextMenuAction::ToggleFoldersFirst
        | ContextMenuAction::ToggleHiddenLast
        | ContextMenuAction::ToggleGroupItems
        | ContextMenuAction::ToggleSidebar
        | ContextMenuAction::TogglePreview => None,
    }
}

fn render_leading_icon(
    action: ContextMenuAction,
    checked: bool,
    reserve_check_slot: bool,
    icon_t: f32,
    label_color: Hsla,
) -> Option<AnyElement> {
    if checked {
        return Some(
            animated_icon(IconName::Check, IconMotion::Rest, label_color).into_any_element(),
        );
    }
    if let Some(icon_name) = menu_action_icon(action) {
        let motion = if matches!(icon_name, IconName::Refresh) {
            if icon_t > 0.01 && icon_t < 0.99 {
                IconMotion::Pulse(icon_t)
            } else {
                IconMotion::Rest
            }
        } else {
            IconMotion::State(icon_t)
        };
        return Some(animated_icon(icon_name, motion, label_color).into_any_element());
    }
    if reserve_check_slot {
        return Some(
            div()
                .w(size::ICON)
                .h(size::ICON)
                .flex_none()
                .into_any_element(),
        );
    }
    None
}

impl Render for ContextMenuView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.is_open {
            return div().into_any_element();
        }

        self.drop_what_scrolled_away();

        let now = Instant::now();
        let theme = Theme::get(cx);
        let fonts = Fonts::get(cx);
        let reduced = is_reduced_motion(self.app_state.read(cx).settings.motion_preference);
        let focused = self.focused_index;

        let open_elapsed = self
            .opened_at
            .map_or(QUICK, |t| now.saturating_duration_since(t));
        let open_dur = if reduced { INSTANT } else { QUICK };
        let open_t = (open_elapsed.as_secs_f32() / open_dur.as_secs_f32()).clamp(0.0, 1.0);
        let (card_scale, card_opacity) = popup_entrance_metrics(open_t, reduced);

        let visible_w = px(CARD_W * card_scale);

        let max_h = menu_max_height(window.viewport_size());
        // The card holds the padding, not the scroll area, so a row cut by the scroll edge
        // stays clear of the rounded corners.
        let card_shell = |id: &'static str, width: f32| {
            div()
                .id(id)
                .debug_selector(move || id.into())
                .w(px(width))
                .max_h(max_h)
                .p(space::S4)
                .rounded(radius::PANEL)
                .bg(theme.menu)
                .border_1()
                .border_color(theme.border_strong)
                .flex()
                .flex_col()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        };
        let scroll_area = |id: &'static str, handle: &ScrollHandle| {
            div()
                .id(id)
                .overflow_y_scroll()
                .track_scroll(handle)
                .flex()
                .flex_col()
                .gap(space::S2)
        };

        let separator = || div().h(px(1.)).flex_none().my(space::S2).bg(theme.border);

        let mut rows = scroll_area("context-menu-scroll", &self.menu_scroll.handle);

        let mut cascade_animating = open_t < 1.0;
        let mut item_slot: usize = 0;

        for (ix, entry) in self.entries.iter().enumerate() {
            match entry {
                ContextMenuEntry::Separator => {
                    rows = rows.child(separator());
                }
                ContextMenuEntry::Submenu { icon, label, items } => {
                    let has_enabled = items.iter().any(is_entry_navigable);
                    let is_open_sub = self.open_submenu == Some(ix);
                    let is_focused = focused == Some(ix);
                    let is_hovered = self.hovered_index == Some(ix);
                    let active_t = self.motion.step_scalar(
                        ix,
                        0.0,
                        if has_enabled && (is_focused || is_hovered || is_open_sub) {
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

                    let (item_opacity, item_dx) = if reduced {
                        (card_opacity, 0.0)
                    } else {
                        let delay = MENU_CASCADE_STEP.saturating_mul(item_slot as u32);
                        let since_delay = open_elapsed.saturating_sub(delay);
                        let p = (since_delay.as_secs_f32() / QUICK.as_secs_f32()).clamp(0.0, 1.0);
                        if p < 1.0 {
                            cascade_animating = true;
                        }
                        let spring = Curve::Spring.sample(p);
                        (Curve::EaseOut.sample(p), -6.0 * (1.0 - spring))
                    };
                    item_slot += 1;

                    let label_color = if has_enabled {
                        theme.text
                    } else {
                        theme.text_muted
                    };
                    let row_bg = color_lerp(theme.menu, theme.menu_hover, active_t);

                    let row = div()
                        .id(("context-menu-item", ix))
                        .debug_selector(move || format!("context-menu-item-{ix}"))
                        .relative()
                        .left(px(item_dx))
                        .opacity(item_opacity)
                        .h(size::MENU_ROW)
                        .flex_none()
                        .px(space::S8)
                        .rounded(radius::CONTROL)
                        .bg(row_bg)
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .text_body()
                        .text_color(label_color)
                        .when(has_enabled, |el| {
                            el.cursor(CursorStyle::PointingHand)
                                .on_mouse_move(cx.listener(
                                    move |this, _: &MouseMoveEvent, _, cx| {
                                        if this.hovered_index != Some(ix) {
                                            this.hovered_index = Some(ix);
                                            if this.open_submenu != Some(ix) {
                                                this.open_submenu_at(ix, false, cx);
                                            }
                                            cx.notify();
                                        }
                                    },
                                ))
                                .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                                    if !*hovered && this.hovered_index == Some(ix) {
                                        this.hovered_index = None;
                                        cx.notify();
                                    }
                                }))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                                        cx.stop_propagation();
                                        this.focused_index = Some(ix);
                                        this.open_submenu_at(ix, true, cx);
                                    }),
                                )
                        })
                        .child(
                            div()
                                .flex()
                                .flex_1()
                                .min_w_0()
                                .items_center()
                                .gap(space::S8)
                                .child(animated_icon(*icon, IconMotion::Rest, label_color))
                                .child(
                                    div()
                                        .flex_1()
                                        .ellipsize()
                                        .child(SharedString::from(label.clone())),
                                ),
                        )
                        .child(animated_icon(
                            IconName::ChevronRight,
                            IconMotion::Rest,
                            theme.text_muted,
                        ));

                    rows = rows.child(row);
                }
                ContextMenuEntry::Item {
                    action,
                    label,
                    shortcut,
                    enabled,
                    destructive,
                    checked,
                } => {
                    let action = *action;
                    let enabled = *enabled;
                    let destructive = *destructive;
                    let checked = *checked;
                    let is_focused = focused == Some(ix);
                    let is_hovered = self.hovered_index == Some(ix);
                    let active_t = self.motion.step_scalar(
                        ix,
                        0.0,
                        if enabled && (is_focused || is_hovered) {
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
                    let icon_t = self.motion.step_scalar(
                        10_000 + ix,
                        0.0,
                        if enabled && is_hovered { 1.0 } else { 0.0 },
                        QUICK,
                        Curve::Spring,
                        MotionKind::MovementOrScale,
                        now,
                        reduced,
                    );

                    let (item_opacity, item_dx) = if reduced {
                        (card_opacity, 0.0)
                    } else {
                        let delay = MENU_CASCADE_STEP.saturating_mul(item_slot as u32);
                        let since_delay = open_elapsed.saturating_sub(delay);
                        let p = (since_delay.as_secs_f32() / QUICK.as_secs_f32()).clamp(0.0, 1.0);
                        if p < 1.0 {
                            cascade_animating = true;
                        }
                        let spring = Curve::Spring.sample(p);
                        (Curve::EaseOut.sample(p), -6.0 * (1.0 - spring))
                    };
                    item_slot += 1;

                    let label_color = if !enabled {
                        theme.text_muted
                    } else if destructive {
                        theme.danger
                    } else {
                        theme.text
                    };
                    let row_bg = color_lerp(theme.menu, theme.menu_hover, active_t);
                    let icon_el =
                        render_leading_icon(action, checked, true, icon_t, label_color.into());

                    let row = div()
                        .id(("context-menu-item", ix))
                        .debug_selector(move || format!("context-menu-item-{ix}"))
                        .relative()
                        .left(px(item_dx))
                        .opacity(item_opacity)
                        .h(size::MENU_ROW)
                        .flex_none()
                        .px(space::S8)
                        .rounded(radius::CONTROL)
                        .bg(row_bg)
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .text_body()
                        .text_color(label_color)
                        .when(enabled, |el| {
                            el.cursor(CursorStyle::PointingHand)
                                .on_mouse_move(cx.listener(
                                    move |this, _: &MouseMoveEvent, _, cx| {
                                        if this.hovered_index != Some(ix) {
                                            this.hovered_index = Some(ix);
                                            this.open_submenu = None;
                                            this.submenu_focused_index = None;
                                            this.submenu_hovered_index = None;
                                            cx.notify();
                                        }
                                    },
                                ))
                                .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                                    if !*hovered && this.hovered_index == Some(ix) {
                                        this.hovered_index = None;
                                        cx.notify();
                                    }
                                }))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                                        cx.stop_propagation();
                                        this.trigger(action, cx);
                                    }),
                                )
                        })
                        .child(
                            div()
                                .flex()
                                .flex_1()
                                .min_w_0()
                                .items_center()
                                .gap(space::S8)
                                .children(icon_el)
                                .child(
                                    div()
                                        .debug_selector(move || format!("context-menu-label-{ix}"))
                                        .flex_1()
                                        .ellipsize()
                                        .child(SharedString::from(label.clone())),
                                ),
                        )
                        .when_some(*shortcut, |el, key| {
                            el.child(
                                div()
                                    .text_data(&fonts)
                                    .text_color(color_lerp(theme.text_muted, theme.text, active_t))
                                    .child(key),
                            )
                        });

                    rows = rows.child(row);
                }
            }
        }

        let submenu_element = if let Some(parent_ix) = self.open_submenu {
            if let Some(ContextMenuEntry::Submenu { items, .. }) = self.entries.get(parent_ix) {
                let submenu_pos = submenu_anchor_position(
                    self.position,
                    &self.entries,
                    self.menu_scroll.y(),
                    parent_ix,
                    items,
                    window.viewport_size(),
                );
                let mut sub_rows =
                    scroll_area("context-submenu-scroll", &self.submenu_scroll.handle);

                for (sub_ix, sub_entry) in items.iter().enumerate() {
                    match sub_entry {
                        ContextMenuEntry::Separator => {
                            sub_rows = sub_rows.child(separator());
                        }
                        ContextMenuEntry::Item {
                            action,
                            label,
                            shortcut,
                            enabled,
                            destructive,
                            checked,
                        } => {
                            let action = *action;
                            let enabled = *enabled;
                            let destructive = *destructive;
                            let checked = *checked;
                            let is_focused = self.submenu_focused_index == Some(sub_ix);
                            let is_hovered = self.submenu_hovered_index == Some(sub_ix);
                            let active_t = self.motion.step_scalar(
                                20_000 + sub_ix,
                                0.0,
                                if enabled && (is_focused || is_hovered) {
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
                            let label_color = if !enabled {
                                theme.text_muted
                            } else if destructive {
                                theme.danger
                            } else {
                                theme.text
                            };
                            let row_bg = color_lerp(theme.menu, theme.menu_hover, active_t);
                            let icon_el = match action {
                                ContextMenuAction::OpenWithApp(app_ix) => {
                                    Some(render_app_icon_slot(
                                        self.app_icons.get(
                                            self.open_with_apps
                                                .get(app_ix)
                                                .and_then(|app| app.icon_name.as_deref()),
                                        ),
                                        size::ICON,
                                        &theme,
                                    ))
                                }
                                _ => render_leading_icon(
                                    action,
                                    checked,
                                    true,
                                    0.0,
                                    label_color.into(),
                                ),
                            };

                            let row = div()
                                .id(("context-menu-subitem", sub_ix))
                                .debug_selector(move || format!("context-menu-subitem-{sub_ix}"))
                                .h(size::MENU_ROW)
                                .flex_none()
                                .px(space::S8)
                                .rounded(radius::CONTROL)
                                .bg(row_bg)
                                .flex()
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .text_body()
                                .text_color(label_color)
                                .when(enabled, |el| {
                                    el.cursor(CursorStyle::PointingHand)
                                        .on_mouse_move(cx.listener(
                                            move |this, _: &MouseMoveEvent, _, cx| {
                                                if this.submenu_hovered_index != Some(sub_ix) {
                                                    this.submenu_hovered_index = Some(sub_ix);
                                                    cx.notify();
                                                }
                                            },
                                        ))
                                        .on_hover(cx.listener(
                                            move |this, hovered: &bool, _, cx| {
                                                if !*hovered
                                                    && this.submenu_hovered_index == Some(sub_ix)
                                                {
                                                    this.submenu_hovered_index = None;
                                                    cx.notify();
                                                }
                                            },
                                        ))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                                                cx.stop_propagation();
                                                this.trigger(action, cx);
                                            }),
                                        )
                                })
                                .child(
                                    div()
                                        .flex()
                                        .flex_1()
                                        .min_w_0()
                                        .items_center()
                                        .gap(space::S8)
                                        .children(icon_el)
                                        .child(
                                            div()
                                                .flex_1()
                                                .ellipsize()
                                                .child(SharedString::from(label.clone())),
                                        ),
                                )
                                .when_some(*shortcut, |el, key| {
                                    el.child(
                                        div()
                                            .text_data(&fonts)
                                            .text_color(color_lerp(
                                                theme.text_muted,
                                                theme.text,
                                                active_t,
                                            ))
                                            .child(key),
                                    )
                                });

                            sub_rows = sub_rows.child(row);
                        }
                        ContextMenuEntry::Submenu { .. } => {}
                    }
                }

                let sub_card = card_shell("context-submenu-card", SUBMENU_W)
                    .occlude()
                    .shadow(theme.floating_shadow())
                    .child(sub_rows);

                Some(
                    anchored()
                        .position(submenu_pos)
                        .snap_to_window_with_margin(px(8.))
                        .child(sub_card),
                )
            } else {
                None
            }
        } else {
            None
        };

        self.motion.prune_settled(now, reduced);
        request_frame_if_active(
            cascade_animating || self.motion.has_active(now, reduced),
            window,
        );

        let animated_card = div()
            .w(visible_w)
            .rounded(radius::PANEL)
            .shadow(theme.floating_shadow())
            .overflow_hidden()
            .opacity(card_opacity)
            .child(card_shell("context-menu-card", CARD_W).child(rows));

        deferred(
            div()
                .id("context-menu-backdrop")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .occlude()
                .track_focus(&self.focus_handle)
                .on_key_down(cx.listener(Self::on_key_down))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.close(cx);
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(|this, _: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.close(cx);
                    }),
                )
                .child(
                    anchored()
                        .position(self.position)
                        .snap_to_window_with_margin(px(8.))
                        .child(animated_card),
                )
                .children(submenu_element),
        )
        .with_priority(1)
        .into_any_element()
    }
}
