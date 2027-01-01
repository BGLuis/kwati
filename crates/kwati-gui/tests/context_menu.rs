//! Context menu for entries and empty space (#55).

use std::borrow::Cow;
use std::ffi::OsString;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use gpui::{
    point, px, size, AppContext as _, Bounds, Entity, Modifiers, MouseButton, Pixels, Point,
    ScrollDelta, ScrollWheelEvent, TestAppContext, VisualTestContext,
};
use kwati_core::{
    AuthMethod, Backend, BackendError, Confirmed, ConnectionProfile, Entry, EntryMeta,
    FolderSettingsScope, Listing, Location, MotionPreference, Protocol, ReconnectingBackend,
    RetryPolicy, Settings, SortColumn, SortDirection, SortOrder, ViewMode, VolumeKind,
    DEFAULT_MAX_ABANDONED,
};
#[cfg(target_os = "linux")]
use kwati_gui::actions::operations::get_location_clipboard;
use kwati_gui::actions::operations::{clear_clipboard, execute_rename};
use kwati_gui::actions::register_keybindings;
use kwati_gui::components::register_text_input_keybindings;
use kwati_gui::state::AppState;
use kwati_gui::views::{
    menu_action_icon, ContextMenuAction, ContextMenuEntry, ContextMenuEvent, DialogKind, MainView,
    SettingsView,
};

fn clipboard() -> MutexGuard<'static, ()> {
    static CLIPBOARD_IN_USE: Mutex<()> = Mutex::new(());
    let guard = CLIPBOARD_IN_USE.lock().unwrap_or_else(|e| e.into_inner());
    clear_clipboard();
    guard
}

fn fixture(name: &str) -> PathBuf {
    let root =
        std::env::temp_dir().join(format!("kwati_test_ctxmenu_{name}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::write(root.join("alpha.txt"), "alpha").unwrap();
    fs::write(root.join("bravo.txt"), "bravo").unwrap();
    root
}

fn open_window<'a>(
    cx: &'a mut TestAppContext,
    dir: &Path,
) -> (Entity<MainView>, &'a mut VisualTestContext) {
    cx.update(|cx| {
        register_keybindings(cx);
        register_text_input_keybindings(cx);
    });
    let location = Location::Local(dir.to_path_buf());
    let (main, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            let mut state = AppState::new(location);
            state.attach(cx);
            state.reload_entries();
            state
        });
        MainView::new(state, window, cx)
    });
    cx.simulate_resize(size(px(1024.), px(720.)));
    cx.run_until_parked();
    (main, cx)
}

fn row_center(main: &Entity<MainView>, cx: &mut VisualTestContext, ix: usize) -> Point<Pixels> {
    main.read_with(cx, |main, cx| {
        let list = main.list.read(cx);
        let entry_count = main.app_state.read(cx).entries.len().max(1);
        let state = list.scroll_handle.0.borrow();
        let bounds = state.base_handle.bounds();
        let offset = state.base_handle.offset();
        let row_h = state
            .last_item_size
            .map(|s| s.contents.height / (entry_count as f32))
            .filter(|h| *h > px(0.))
            .unwrap_or(list.row_height);
        point(
            bounds.left() + px(80.),
            bounds.top() + row_h * (ix as f32) + row_h / 2.0 + offset.y,
        )
    })
}

fn right_click(cx: &mut VisualTestContext, pos: Point<Pixels>) {
    cx.simulate_mouse_move(pos, None, Modifiers::none());
    cx.simulate_mouse_down(pos, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(pos, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
}

fn left_click(cx: &mut VisualTestContext, pos: Point<Pixels>, modifiers: Modifiers) {
    cx.simulate_mouse_move(pos, None, modifiers);
    cx.simulate_mouse_down(pos, MouseButton::Left, modifiers);
    cx.simulate_mouse_up(pos, MouseButton::Left, modifiers);
    cx.run_until_parked();
}

fn selected_names(main: &Entity<MainView>, cx: &mut VisualTestContext) -> Vec<String> {
    main.read_with(cx, |main, cx| {
        let state = main.app_state.read(cx);
        state
            .selected_entries()
            .into_iter()
            .map(|entry| entry.name().to_string_lossy().into_owned())
            .collect()
    })
}

fn menu_actions(main: &Entity<MainView>, cx: &mut VisualTestContext) -> Vec<ContextMenuAction> {
    main.read_with(cx, |main, cx| {
        main.context_menu
            .read(cx)
            .entries()
            .iter()
            .filter_map(|e| match e {
                ContextMenuEntry::Item { action, .. } => Some(*action),
                ContextMenuEntry::Submenu { .. } | ContextMenuEntry::Separator => None,
            })
            .collect()
    })
}

fn menu_submenu_labels(main: &Entity<MainView>, cx: &mut VisualTestContext) -> Vec<String> {
    main.read_with(cx, |main, cx| {
        main.context_menu
            .read(cx)
            .entries()
            .iter()
            .filter_map(|e| match e {
                ContextMenuEntry::Submenu { label, .. } => Some(label.to_string()),
                _ => None,
            })
            .collect()
    })
}

fn menu_submenu_icons(main: &Entity<MainView>, cx: &mut VisualTestContext) -> Vec<&'static str> {
    main.read_with(cx, |main, cx| {
        let entries = main.context_menu.read(cx).entries().iter();
        entries
            .filter_map(|entry| match entry {
                ContextMenuEntry::Submenu { icon, .. } => Some(icon.path()),
                _ => None,
            })
            .collect()
    })
}

fn submenu_entries_for(
    main: &Entity<MainView>,
    cx: &mut VisualTestContext,
    submenu_label: &str,
) -> Vec<ContextMenuEntry> {
    main.read_with(cx, |main, cx| {
        main.context_menu
            .read(cx)
            .entries()
            .iter()
            .find_map(|e| match e {
                ContextMenuEntry::Submenu { label, items, .. } if label == submenu_label => {
                    Some(items.clone())
                }
                _ => None,
            })
            .unwrap_or_default()
    })
}

fn is_menu_open(main: &Entity<MainView>, cx: &mut VisualTestContext) -> bool {
    main.read_with(cx, |main, cx| main.context_menu.read(cx).is_open())
}

#[gpui::test]
fn right_click_unselected_entry_selects_only_it_and_opens_at_pointer(cx: &mut TestAppContext) {
    let root = fixture("entry");
    let _clipboard = clipboard();
    let (main, cx) = open_window(cx, &root);

    // Pre-select row 2 (bravo.txt), then right-click row 1 (alpha.txt).
    let r2 = row_center(&main, cx, 2);
    left_click(cx, r2, Modifiers::none());
    assert_eq!(selected_names(&main, cx), ["bravo.txt"]);

    let target = row_center(&main, cx, 1);
    right_click(cx, target);

    assert!(is_menu_open(&main, cx));
    assert_eq!(selected_names(&main, cx), ["alpha.txt"]);
    let menu_pos = main.read_with(cx, |main, cx| main.context_menu.read(cx).position());
    assert_eq!(menu_pos, target);
    assert_eq!(
        menu_actions(&main, cx),
        [
            ContextMenuAction::Open,
            ContextMenuAction::Rename,
            ContextMenuAction::Compress,
            ContextMenuAction::Copy,
            ContextMenuAction::CopyLocation,
            ContextMenuAction::Cut,
            ContextMenuAction::Paste,
            ContextMenuAction::Remove,
            ContextMenuAction::Properties,
        ]
    );

    // Right-clicking outside the menu card closes it and returns focus to the list.
    left_click(cx, point(px(10.), px(10.)), Modifiers::none());
    assert!(!is_menu_open(&main, cx));

    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn right_click_inside_multi_selection_preserves_selection(cx: &mut TestAppContext) {
    let root = fixture("multi");
    let _clipboard = clipboard();
    let (main, cx) = open_window(cx, &root);

    let r1 = row_center(&main, cx, 1);
    let r2 = row_center(&main, cx, 2);
    left_click(cx, r1, Modifiers::none());
    left_click(cx, r2, Modifiers::secondary_key());
    assert_eq!(selected_names(&main, cx), ["alpha.txt", "bravo.txt"]);

    right_click(cx, r2);
    assert!(is_menu_open(&main, cx));
    assert_eq!(selected_names(&main, cx), ["alpha.txt", "bravo.txt"]);
    assert_eq!(
        menu_actions(&main, cx),
        [
            ContextMenuAction::Copy,
            ContextMenuAction::CopyLocation,
            ContextMenuAction::Cut,
            ContextMenuAction::Compress,
            ContextMenuAction::Remove,
            ContextMenuAction::Properties,
        ]
    );

    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn right_click_empty_space_shows_folder_actions(cx: &mut TestAppContext) {
    let root = fixture("empty_space");
    let _clipboard = clipboard();
    let (main, cx) = open_window(cx, &root);

    let r1 = row_center(&main, cx, 1);
    left_click(cx, r1, Modifiers::none());
    assert_eq!(selected_names(&main, cx), ["alpha.txt"]);

    let r2 = row_center(&main, cx, 2);
    let empty = point(r2.x, r2.y + px(48.));
    right_click(cx, empty);

    assert!(is_menu_open(&main, cx));
    assert!(selected_names(&main, cx).is_empty());
    assert_eq!(
        menu_actions(&main, cx),
        [
            ContextMenuAction::Paste,
            ContextMenuAction::NewFolder,
            ContextMenuAction::NewFile,
            ContextMenuAction::Undo,
            ContextMenuAction::ToggleShowHidden,
            ContextMenuAction::ApplyFolderSettingsToAll,
            ContextMenuAction::Bookmark,
            ContextMenuAction::CopyLocation,
            ContextMenuAction::Refresh,
            ContextMenuAction::Properties,
        ]
    );
    let undo_item = main.read_with(cx, |main, cx| {
        main.context_menu
            .read(cx)
            .entries()
            .iter()
            .find_map(|entry| match entry {
                ContextMenuEntry::Item {
                    action: ContextMenuAction::Undo,
                    label,
                    enabled,
                    ..
                } => Some((label.to_string(), *enabled)),
                _ => None,
            })
    });
    assert_eq!(undo_item, Some(("Desfazer".to_string(), false)));
    assert_eq!(
        menu_submenu_labels(&main, cx),
        ["Exibir", "Ordenar por", "Abrir com"]
    );
    assert_eq!(
        menu_submenu_icons(&main, cx),
        [
            "icons/view-grid.svg",
            "icons/sort.svg",
            "icons/open-with.svg"
        ]
    );

    let view_items = submenu_entries_for(&main, cx, "Exibir");
    assert!(view_items.contains(&ContextMenuEntry::Item {
        action: ContextMenuAction::SetViewMode(ViewMode::Details),
        label: Cow::Borrowed("Detalhes"),
        shortcut: Some("Ctrl+1"),
        enabled: true,
        destructive: false,
        checked: true,
    }));
    assert!(view_items.contains(&ContextMenuEntry::Item {
        action: ContextMenuAction::SetViewMode(ViewMode::Grid),
        label: Cow::Borrowed("Grade"),
        shortcut: Some("Ctrl+2"),
        enabled: true,
        destructive: false,
        checked: false,
    }));
    assert!(view_items.contains(&ContextMenuEntry::Item {
        action: ContextMenuAction::ToggleSidebar,
        label: Cow::Borrowed("Mostrar barra lateral"),
        shortcut: Some("F9"),
        enabled: true,
        destructive: false,
        checked: true,
    }));
    assert!(view_items.contains(&ContextMenuEntry::Item {
        action: ContextMenuAction::TogglePreview,
        label: Cow::Borrowed("Mostrar pré-visualização"),
        shortcut: Some("Alt+P"),
        enabled: true,
        destructive: false,
        checked: true,
    }));

    let sort_items = submenu_entries_for(&main, cx, "Ordenar por");
    assert!(sort_items.contains(&ContextMenuEntry::Item {
        action: ContextMenuAction::SetSortColumn(SortColumn::Name),
        label: Cow::Borrowed("Nome"),
        shortcut: None,
        enabled: true,
        destructive: false,
        checked: true,
    }));
    assert!(sort_items.contains(&ContextMenuEntry::Item {
        action: ContextMenuAction::SetSortColumn(SortColumn::Created),
        label: Cow::Borrowed("Criado"),
        shortcut: None,
        enabled: true,
        destructive: false,
        checked: false,
    }));
    assert!(sort_items.contains(&ContextMenuEntry::Item {
        action: ContextMenuAction::SetSortColumn(SortColumn::Accessed),
        label: Cow::Borrowed("Acessado"),
        shortcut: None,
        enabled: true,
        destructive: false,
        checked: false,
    }));
    assert!(sort_items.contains(&ContextMenuEntry::Item {
        action: ContextMenuAction::SetSortColumn(SortColumn::Type),
        label: Cow::Borrowed("Tipo"),
        shortcut: None,
        enabled: true,
        destructive: false,
        checked: false,
    }));
    assert!(sort_items.contains(&ContextMenuEntry::Item {
        action: ContextMenuAction::SetSortDirection(SortDirection::Ascending),
        label: Cow::Borrowed("A a Z"),
        shortcut: None,
        enabled: true,
        destructive: false,
        checked: true,
    }));
    assert!(sort_items.contains(&ContextMenuEntry::Item {
        action: ContextMenuAction::ToggleFoldersFirst,
        label: Cow::Borrowed("Pastas primeiro"),
        shortcut: None,
        enabled: true,
        destructive: false,
        checked: true,
    }));
    assert!(sort_items.contains(&ContextMenuEntry::Item {
        action: ContextMenuAction::ToggleHiddenLast,
        label: Cow::Borrowed("Arquivos ocultos por último"),
        shortcut: None,
        enabled: true,
        destructive: false,
        checked: false,
    }));

    let _ = fs::remove_dir_all(&root);
}

fn row_of(main: &Entity<MainView>, cx: &mut VisualTestContext, name: &str) -> usize {
    main.read_with(cx, |main, cx| {
        main.app_state
            .read(cx)
            .entries
            .iter()
            .position(|e| e.name().to_string_lossy() == name)
            .unwrap()
    })
}

fn bookmark_item_enabled(main: &Entity<MainView>, cx: &mut VisualTestContext) -> Option<bool> {
    main.read_with(cx, |main, cx| {
        main.context_menu
            .read(cx)
            .entries()
            .iter()
            .find_map(|e| match e {
                ContextMenuEntry::Item {
                    action: ContextMenuAction::Bookmark,
                    enabled,
                    ..
                } => Some(*enabled),
                _ => None,
            })
    })
}

#[gpui::test]
fn bookmark_folder_adds_it_to_the_sidebar_and_it_survives_a_restart(cx: &mut TestAppContext) {
    let root = fixture("bookmark");
    let _clipboard = clipboard();
    let settings_file = root.join("settings.toml");
    let (main, cx) = open_window(cx, &root);
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, _| {
            state.set_settings_path(Some(settings_file.clone()))
        })
    });

    // Files cannot be bookmarked.
    let ix = row_of(&main, cx, "alpha.txt");
    let file = row_center(&main, cx, ix);
    right_click(cx, file);
    assert_eq!(bookmark_item_enabled(&main, cx), None);
    cx.simulate_keystrokes("escape");

    let ix = row_of(&main, cx, "sub");
    let folder = row_center(&main, cx, ix);
    right_click(cx, folder);
    assert_eq!(bookmark_item_enabled(&main, cx), Some(true));
    // Open, Rename, Bookmark Folder.
    cx.simulate_keystrokes("down down enter");
    cx.run_until_parked();

    let sub = root.join("sub");
    let has_sub = main.read_with(cx, |main, cx| {
        main.sidebar
            .read(cx)
            .places
            .iter()
            .any(|p| p.name == "sub" && p.path() == Some(sub.as_path()))
    });
    assert!(has_sub);

    let (disk, _) = kwati_core::Settings::load_from(&settings_file).unwrap();
    assert!(disk
        .resolved_places()
        .iter()
        .any(|p| p.path() == Some(sub.as_path())));

    // The same folder is offered again only as a disabled item.
    right_click(cx, folder);
    assert_eq!(bookmark_item_enabled(&main, cx), Some(false));

    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn shift_f10_and_escape_toggle_context_menu_and_keyboard_runs_action(cx: &mut TestAppContext) {
    let root = fixture("keyboard");
    let _clipboard = clipboard();
    let (main, cx) = open_window(cx, &root);

    let r1 = row_center(&main, cx, 1);
    left_click(cx, r1, Modifiers::none());
    cx.simulate_keystrokes("shift-f10");
    assert!(is_menu_open(&main, cx));

    // Escape closes the menu and restores keyboard focus to the list.
    cx.simulate_keystrokes("escape");
    assert!(!is_menu_open(&main, cx));

    // Menu key also opens it; Down moves focus to Rename, Enter starts inline rename.
    cx.simulate_keystrokes("menu");
    assert!(is_menu_open(&main, cx));
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();

    assert!(!is_menu_open(&main, cx));
    let (dialog, is_renaming) = main.read_with(cx, |main, cx| {
        (
            main.dialogs.read(cx).current_dialog.clone(),
            main.list.read(cx).is_renaming(),
        )
    });
    assert_eq!(dialog, DialogKind::None);
    assert!(is_renaming);

    let _ = fs::remove_dir_all(&root);
}

fn element_bounds(cx: &mut VisualTestContext, selector: &str) -> Bounds<Pixels> {
    cx.debug_bounds(Box::leak(selector.to_string().into_boxed_str()))
        .unwrap_or_else(|| panic!("missing bounds for {selector}"))
}

fn menu_item_bounds(cx: &mut VisualTestContext, selector: &str) -> Point<Pixels> {
    element_bounds(cx, selector).center()
}

fn contains(outer: Bounds<Pixels>, inner: Bounds<Pixels>) -> bool {
    outer.contains(&inner.origin)
        && inner.right() <= outer.right()
        && inner.bottom() <= outer.bottom()
}

/// Opens the empty-space menu at the bottom right corner of a `width` by `height` window,
/// with reduced motion so the cards have their final size at once.
fn open_menu_in_corner<'a>(
    cx: &'a mut TestAppContext,
    root: &Path,
    width: f32,
    height: f32,
) -> (Entity<MainView>, &'a mut VisualTestContext) {
    let (main, cx) = open_window(cx, root);
    cx.simulate_resize(size(px(width), px(height)));
    cx.update(|window, cx| {
        main.update(cx, |main, cx| {
            main.app_state.update(cx, |state, _| {
                state.settings.motion_preference = MotionPreference::Reduced;
            });
            main.context_menu.update(cx, |menu, cx| {
                menu.open_at(point(px(width - 1.), px(height - 1.)), window, cx);
            });
        });
    });
    cx.run_until_parked();
    (main, cx)
}

// The cards are pushed back inside by gpui, whatever the height this view estimates for them.
// The estimate is covered by the tests on where a submenu opens.
#[gpui::test]
fn menu_and_submenus_stay_inside_the_window_at_the_bottom_right_corner(cx: &mut TestAppContext) {
    let root = fixture("corner");
    let _clipboard = clipboard();

    for (width, height) in [(1024., 720.), (540., 480.)] {
        let window = Bounds::new(point(px(0.), px(0.)), size(px(width), px(height)));
        let (main, cx) = open_menu_in_corner(cx, &root, width, height);
        let card = element_bounds(cx, "context-menu-card");
        assert!(contains(window, card), "menu {card:?} leaves {window:?}");

        let entries = main.read_with(cx, |main, cx| main.context_menu.read(cx).entries().to_vec());
        for (ix, entry) in entries.iter().enumerate() {
            if matches!(entry, ContextMenuEntry::Separator) {
                continue;
            }
            let row = element_bounds(cx, &format!("context-menu-item-{ix}"));
            assert_eq!(row.size.height, px(28.));
            assert!(contains(card, row), "row {ix} {row:?} leaves {card:?}");

            let ContextMenuEntry::Submenu { label, items, .. } = entry else {
                continue;
            };
            left_click(cx, row.center(), Modifiers::none());
            let sub_card = element_bounds(cx, "context-submenu-card");
            assert!(
                contains(window, sub_card),
                "submenu {label} {sub_card:?} leaves {window:?}"
            );
            for (sub_ix, sub_entry) in items.iter().enumerate() {
                if matches!(sub_entry, ContextMenuEntry::Separator) {
                    continue;
                }
                let sub_row = element_bounds(cx, &format!("context-menu-subitem-{sub_ix}"));
                assert_eq!(sub_row.size.height, px(28.));
                assert!(
                    contains(sub_card, sub_row),
                    "row {sub_ix} of {label} {sub_row:?} leaves {sub_card:?}"
                );
            }
        }
    }

    let _ = fs::remove_dir_all(&root);
}

fn assert_submenu_beside(cx: &mut VisualTestContext, parent_ix: usize) {
    let row = element_bounds(cx, &format!("context-menu-item-{parent_ix}"));
    let first = element_bounds(cx, "context-menu-subitem-0");
    assert!(
        (first.top() - row.top()).abs() <= px(1.),
        "submenu of row {parent_ix} starts at {:?}, its row at {:?}",
        first.top(),
        row.top()
    );
}

// Away from the bottom edge nothing clamps the submenu, so this is where a wrong row offset
// shows: the first submenu row must line up with the row that opened it.
#[gpui::test]
fn submenu_opens_beside_its_parent_row(cx: &mut TestAppContext) {
    let root = fixture("beside");
    let _clipboard = clipboard();
    let (main, cx) = open_menu_in_corner(cx, &root, 1024., 720.);
    open_menu_at(&main, cx, 300., 40.);

    let entries = main.read_with(cx, |main, cx| main.context_menu.read(cx).entries().to_vec());
    for (ix, entry) in entries.iter().enumerate() {
        if matches!(entry, ContextMenuEntry::Submenu { .. }) {
            let row = menu_item_bounds(cx, &format!("context-menu-item-{ix}"));
            left_click(cx, row, Modifiers::none());
            assert_submenu_beside(cx, ix);
        }
    }

    let _ = fs::remove_dir_all(&root);
}

/// Opens the menu of `alpha.txt` at the bottom right corner, with no application installed:
/// its "Abrir com" submenu has one row, so only the main menu touches the bottom edge.
#[cfg(target_os = "linux")]
fn open_file_menu_in_corner<'a>(
    cx: &'a mut TestAppContext,
    root: &Path,
    height: f32,
) -> (Entity<MainView>, &'a mut VisualTestContext) {
    let (main, cx) = open_menu_in_corner(cx, root, 1024., 720.);
    cx.simulate_keystrokes("escape");
    let file = row_center(&main, cx, 1);
    left_click(cx, file, Modifiers::none());
    assert_eq!(selected_names(&main, cx), ["alpha.txt"]);
    cx.simulate_resize(size(px(1024.), px(height)));
    open_menu_at(&main, cx, 1023., height - 1.);
    (main, cx)
}

// The menu is pushed up by its estimated height, and the submenu is placed from that. A wrong
// estimate leaves both inside the window but detaches the submenu from its row.
#[cfg(target_os = "linux")]
#[gpui::test]
fn submenu_opens_beside_its_parent_row_in_a_menu_pushed_up_by_the_edge(cx: &mut TestAppContext) {
    let root = fixture("pushed_up");
    let _xdg_lock = xdg_env_lock();
    let _clipboard = clipboard();
    let _env = XdgEnvGuard::isolate(&root, &root, &root, &root);
    let (main, cx) = open_file_menu_in_corner(cx, &root, 720.);

    let ix = hover_submenu_row(&main, cx);
    assert_submenu_beside(cx, ix);

    let _ = fs::remove_dir_all(&root);
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn submenu_follows_its_parent_row_when_the_menu_scrolls(cx: &mut TestAppContext) {
    let root = fixture("follows");
    let _xdg_lock = xdg_env_lock();
    let _clipboard = clipboard();
    let _env = XdgEnvGuard::isolate(&root, &root, &root, &root);
    let (main, cx) = open_file_menu_in_corner(cx, &root, 150.);

    let ix = hover_submenu_row(&main, cx);
    let selector = format!("context-menu-item-{ix}");
    let before = menu_item_bounds(cx, &selector);
    scroll_wheel(cx, before, -20.);
    assert_eq!(menu_item_bounds(cx, &selector).y, before.y - px(20.));
    assert_eq!(open_submenu(&main, cx), Some(ix));
    assert_submenu_beside(cx, ix);

    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn submenu_closes_when_its_parent_row_scrolls_out_of_view(cx: &mut TestAppContext) {
    let root = fixture("parent_gone");
    let _clipboard = clipboard();
    let (main, cx) = open_menu_in_corner(cx, &root, 1024., 180.);

    let ix = hover_submenu_row(&main, cx);
    let row = menu_item_bounds(cx, &format!("context-menu-item-{ix}"));
    scroll_wheel(cx, row, -500.);
    assert_eq!(open_submenu(&main, cx), None);

    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn a_menu_taller_than_the_window_scrolls_to_the_focused_row(cx: &mut TestAppContext) {
    let root = fixture("scroll");
    let _clipboard = clipboard();
    let (main, cx) = open_menu_in_corner(cx, &root, 1024., 200.);
    let window = Bounds::new(point(px(0.), px(0.)), size(px(1024.), px(200.)));
    let last = main.read_with(cx, |main, cx| {
        main.context_menu.read(cx).entries().len() - 1
    });
    let last_row = format!("context-menu-item-{last}");

    let card = element_bounds(cx, "context-menu-card");
    assert!(contains(window, card), "menu {card:?} leaves {window:?}");
    let row = element_bounds(cx, &last_row);
    assert_eq!(row.size.height, px(28.));
    assert!(!contains(card, row), "the menu was meant to overflow");

    // Up from the first enabled row wraps to the last one.
    cx.simulate_keystrokes("up");
    cx.run_until_parked();
    assert_in_card(cx, "context-menu-card", &last_row);

    // A menu opened again starts at the top.
    cx.simulate_keystrokes("escape");
    open_menu_at(&main, cx, 1023., 199.);
    assert_in_card(cx, "context-menu-card", "context-menu-item-0");

    // Entry 4 is a separator, which must not be squeezed to make the rows fit.
    let gap_around_separator = |cx: &mut VisualTestContext| {
        let above = element_bounds(cx, "context-menu-item-3");
        element_bounds(cx, "context-menu-item-5").top() - above.bottom()
    };
    let overflowing = gap_around_separator(cx);
    cx.simulate_resize(size(px(1024.), px(720.)));
    cx.run_until_parked();
    assert_eq!(overflowing, gap_around_separator(cx));

    let _ = fs::remove_dir_all(&root);
}

fn open_menu_at(main: &Entity<MainView>, cx: &mut VisualTestContext, x: f32, y: f32) {
    cx.update(|window, cx| {
        main.read(cx).context_menu.clone().update(cx, |menu, cx| {
            menu.open_at(point(px(x), px(y)), window, cx);
        });
    });
    cx.run_until_parked();
}

fn assert_in_card(cx: &mut VisualTestContext, card: &str, row: &str) {
    let card_bounds = element_bounds(cx, card);
    let row_bounds = element_bounds(cx, row);
    assert!(
        contains(card_bounds, row_bounds),
        "{row} {row_bounds:?} is outside {card} {card_bounds:?}"
    );
}

fn scroll_wheel(cx: &mut VisualTestContext, position: Point<Pixels>, delta_y: f32) {
    cx.simulate_event(ScrollWheelEvent {
        position,
        delta: ScrollDelta::Pixels(point(px(0.), px(delta_y))),
        ..Default::default()
    });
    cx.run_until_parked();
}

fn hover(cx: &mut VisualTestContext, position: Point<Pixels>) {
    cx.simulate_mouse_move(position, None, Modifiers::none());
    cx.run_until_parked();
}

fn submenu_rows(main: &Entity<MainView>, cx: &mut VisualTestContext) -> Vec<usize> {
    main.read_with(cx, |main, cx| {
        let entries = main.context_menu.read(cx).entries().iter().enumerate();
        entries
            .filter(|(_, entry)| matches!(entry, ContextMenuEntry::Submenu { .. }))
            .map(|(ix, _)| ix)
            .collect()
    })
}

/// Points at the first row that opens a submenu.
fn hover_submenu_row(main: &Entity<MainView>, cx: &mut VisualTestContext) -> usize {
    let ix = submenu_rows(main, cx)[0];
    let row = menu_item_bounds(cx, &format!("context-menu-item-{ix}"));
    hover(cx, row);
    assert_eq!(open_submenu(main, cx), Some(ix));
    ix
}

fn open_submenu(main: &Entity<MainView>, cx: &mut VisualTestContext) -> Option<usize> {
    main.read_with(cx, |main, cx| main.context_menu.read(cx).open_submenu())
}

fn hovered_rows(
    main: &Entity<MainView>,
    cx: &mut VisualTestContext,
) -> (Option<usize>, Option<usize>) {
    main.read_with(cx, |main, cx| main.context_menu.read(cx).hovered_rows())
}

// gpui adds the wheel delta to the scroll offset without a limit until the next prepaint, so
// the raw offset moves even when there is nothing left to scroll.
#[gpui::test]
fn a_wheel_that_moves_nothing_changes_nothing(cx: &mut TestAppContext) {
    let root = fixture("wheel_idle");
    let _clipboard = clipboard();

    for height in [720., 200.] {
        let (main, cx) = open_menu_in_corner(cx, &root, 1024., height);
        let over_menu = element_bounds(cx, "context-menu-card").center();
        scroll_wheel(cx, over_menu, -500.);

        let ix = *submenu_rows(&main, cx).last().unwrap();
        let row = menu_item_bounds(cx, &format!("context-menu-item-{ix}"));
        hover(cx, row);
        assert_eq!(open_submenu(&main, cx), Some(ix));
        let submenu = element_bounds(cx, "context-submenu-card");
        for delta in [-60., 0.] {
            scroll_wheel(cx, row, delta);
            assert_eq!(hovered_rows(&main, cx), (Some(ix), None));
            assert_eq!(open_submenu(&main, cx), Some(ix));
            assert_eq!(element_bounds(cx, "context-submenu-card"), submenu);
        }

        scroll_wheel(cx, submenu.center(), -500.);
        let sub_ix = main.read_with(cx, |main, cx| {
            main.context_menu
                .read(cx)
                .open_submenu_entries()
                .unwrap()
                .iter()
                .rposition(|e| !matches!(e, ContextMenuEntry::Separator))
                .unwrap()
        });
        let sub_row = menu_item_bounds(cx, &format!("context-menu-subitem-{sub_ix}"));
        hover(cx, sub_row);
        for delta in [-60., 0.] {
            scroll_wheel(cx, sub_row, delta);
            assert_eq!(hovered_rows(&main, cx), (None, Some(sub_ix)));
        }
    }

    let _ = fs::remove_dir_all(&root);
}

// Rows move under a still pointer, which gets no hover event: a highlight kept from before
// would name one action while a click runs another.
#[gpui::test]
fn rows_that_scroll_drop_the_hover_until_the_pointer_moves(cx: &mut TestAppContext) {
    let root = fixture("hover_drop");
    let _clipboard = clipboard();
    let (main, cx) = open_menu_in_corner(cx, &root, 1024., 200.);
    let nudge = point(px(1.), px(0.));

    let ix = hover_submenu_row(&main, cx);
    let pointer = menu_item_bounds(cx, &format!("context-menu-item-{ix}"));
    scroll_wheel(cx, pointer, -5.);
    assert_eq!(hovered_rows(&main, cx).0, None, "menu, wheel");
    hover(cx, pointer + nudge);
    assert_eq!(hovered_rows(&main, cx).0, Some(ix), "menu, pointer");

    // Up from the first enabled row wraps to the last one, which is out of view.
    cx.simulate_keystrokes("up");
    cx.run_until_parked();
    assert_eq!(hovered_rows(&main, cx).0, None, "menu, key");

    // Not the last submenu: "Abrir com" is as long as the installed apps, and may not scroll.
    let parent = main.read_with(cx, |main, cx| {
        let mut entries = main.context_menu.read(cx).entries().iter();
        entries
            .position(|entry| {
                matches!(entry, ContextMenuEntry::Submenu { label, .. } if label == "Ordenar por")
            })
            .unwrap()
    });
    let parent = format!("context-menu-item-{parent}");
    let view = element_bounds(cx, "context-menu-card").center();
    let into_view = view.y - menu_item_bounds(cx, &parent).y;
    scroll_wheel(cx, view, into_view.into());
    let parent = menu_item_bounds(cx, &parent);
    left_click(cx, parent, Modifiers::none());
    let pointer = menu_item_bounds(cx, "context-menu-subitem-1");
    hover(cx, pointer);
    assert_eq!(hovered_rows(&main, cx).1, Some(1));
    scroll_wheel(cx, pointer, -5.);
    assert_eq!(hovered_rows(&main, cx).1, None, "submenu, wheel");
    hover(cx, pointer + nudge);
    assert_eq!(hovered_rows(&main, cx).1, Some(1), "submenu, pointer");

    let last = main.read_with(cx, |main, cx| {
        main.context_menu
            .read(cx)
            .open_submenu_entries()
            .unwrap()
            .len()
            - 1
    });
    cx.simulate_keystrokes("up");
    cx.run_until_parked();
    assert_eq!(hovered_rows(&main, cx).1, None, "submenu, key");
    assert_in_card(
        cx,
        "context-submenu-card",
        &format!("context-menu-subitem-{last}"),
    );

    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn the_pointer_does_not_take_the_keyboard_out_of_the_submenu_it_opened(cx: &mut TestAppContext) {
    let root = fixture("keyboard_stays");
    let _clipboard = clipboard();
    let (main, cx) = open_menu_in_corner(cx, &root, 1024., 200.);

    let ix = hover_submenu_row(&main, cx);
    let pointer = menu_item_bounds(cx, &format!("context-menu-item-{ix}"));
    scroll_wheel(cx, pointer, -5.);
    cx.simulate_keystrokes("down down right");
    cx.run_until_parked();
    hover(cx, pointer + point(px(1.), px(0.)));

    // With the keyboard back in the main menu, Down would leave the row and close the submenu.
    cx.simulate_keystrokes("down");
    cx.run_until_parked();
    assert_eq!(open_submenu(&main, cx), Some(ix));

    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn a_submenu_shows_its_first_row_when_it_is_entered(cx: &mut TestAppContext) {
    let root = fixture("submenu_enter");
    let _clipboard = clipboard();
    let (main, cx) = open_menu_in_corner(cx, &root, 1024., 200.);

    let ix = hover_submenu_row(&main, cx);
    let parent = menu_item_bounds(cx, &format!("context-menu-item-{ix}"));
    let card = element_bounds(cx, "context-submenu-card");
    scroll_wheel(cx, card.center(), -500.);
    let first = element_bounds(cx, "context-menu-subitem-0");
    assert!(!contains(card, first), "the submenu was meant to scroll");

    left_click(cx, parent, Modifiers::none());
    assert_in_card(cx, "context-submenu-card", "context-menu-subitem-0");

    // The scroll of one submenu does not carry over to the next.
    scroll_wheel(cx, card.center(), -500.);
    let other = submenu_rows(&main, cx)[1];
    let other_row = menu_item_bounds(cx, &format!("context-menu-item-{other}"));
    hover(cx, other_row);
    assert_eq!(open_submenu(&main, cx), Some(other));
    assert_in_card(cx, "context-submenu-card", "context-menu-subitem-0");

    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn a_key_shows_a_focused_row_out_of_view_before_it_acts_on_it(cx: &mut TestAppContext) {
    let root = fixture("hidden_focus");
    let _clipboard = clipboard();
    let (main, cx) = open_menu_in_corner(cx, &root, 1024., 180.);
    let over_menu = element_bounds(cx, "context-menu-card").center();

    let ix = submenu_rows(&main, cx)[0];
    cx.simulate_keystrokes("down down");
    scroll_wheel(cx, over_menu, -500.);
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
    assert_in_card(cx, "context-menu-card", &format!("context-menu-item-{ix}"));
    assert_eq!(open_submenu(&main, cx), None);
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
    assert_eq!(open_submenu(&main, cx), Some(ix));

    // "Nova pasta", the first enabled row, would open a dialog.
    cx.simulate_keystrokes("left up up");
    scroll_wheel(cx, over_menu, -500.);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(is_menu_open(&main, cx));
    assert_in_card(cx, "context-menu-card", "context-menu-item-1");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(!is_menu_open(&main, cx));

    // The same holds for a row of the submenu.
    cx.simulate_keystrokes("escape");
    open_menu_at(&main, cx, 1023., 179.);
    cx.simulate_keystrokes("down down right");
    cx.run_until_parked();
    let over_submenu = element_bounds(cx, "context-submenu-card").center();
    scroll_wheel(cx, over_submenu, -500.);
    let card = element_bounds(cx, "context-submenu-card");
    let row = element_bounds(cx, "context-menu-subitem-0");
    assert!(!contains(card, row), "the submenu was meant to scroll");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(is_menu_open(&main, cx));
    assert_in_card(cx, "context-submenu-card", "context-menu-subitem-0");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(!is_menu_open(&main, cx));

    // A submenu that closes because its parent row left gives the keyboard back to that row.
    open_menu_at(&main, cx, 1023., 179.);
    cx.simulate_keystrokes("down down right");
    cx.run_until_parked();
    assert_eq!(open_submenu(&main, cx), Some(ix));
    let over_menu = element_bounds(cx, "context-menu-card").center();
    scroll_wheel(cx, over_menu, -500.);
    assert_eq!(open_submenu(&main, cx), None);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_in_card(cx, "context-menu-card", &format!("context-menu-item-{ix}"));
    assert_eq!(open_submenu(&main, cx), None);
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
    assert_eq!(open_submenu(&main, cx), Some(ix));

    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn the_pointer_leaves_no_hover_or_submenu_behind(cx: &mut TestAppContext) {
    let root = fixture("pointer_leaves");
    let _clipboard = clipboard();
    let (main, cx) = open_menu_in_corner(cx, &root, 1024., 720.);
    let outside = point(px(20.), px(20.));

    hover_submenu_row(&main, cx);
    let sub_row = menu_item_bounds(cx, "context-menu-subitem-1");
    hover(cx, sub_row);
    assert_eq!(hovered_rows(&main, cx), (None, Some(1)));
    hover(cx, outside);
    assert_eq!(hovered_rows(&main, cx), (None, None));

    // Row 1 is "Nova pasta", which opens no submenu.
    let plain_row = menu_item_bounds(cx, "context-menu-item-1");
    hover(cx, plain_row);
    assert_eq!(hovered_rows(&main, cx), (Some(1), None));
    assert_eq!(open_submenu(&main, cx), None);
    hover(cx, outside);
    assert_eq!(hovered_rows(&main, cx), (None, None));

    // The keyboard was in the submenu that the pointer closes.
    cx.simulate_keystrokes("down down right");
    cx.run_until_parked();
    let opened = open_submenu(&main, cx);
    assert!(opened.is_some());
    hover(cx, plain_row);
    assert_eq!(open_submenu(&main, cx), None);
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
    assert_eq!(open_submenu(&main, cx), opened);

    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn a_submenu_stays_open_while_part_of_its_parent_row_is_in_view(cx: &mut TestAppContext) {
    let root = fixture("parent_cut");
    let _clipboard = clipboard();
    let (main, cx) = open_menu_in_corner(cx, &root, 1024., 180.);

    let first = element_bounds(cx, "context-menu-item-0");
    let ix = hover_submenu_row(&main, cx);
    let selector = format!("context-menu-item-{ix}");
    let row = element_bounds(cx, &selector);
    let past_the_top = row.top() - first.top() + px(5.);
    scroll_wheel(cx, row.center(), -(past_the_top / px(1.)));
    assert_eq!(
        element_bounds(cx, &selector).top(),
        first.top() - px(5.),
        "the row was meant to be cut"
    );
    assert_eq!(open_submenu(&main, cx), Some(ix));

    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn the_wheel_does_not_scroll_the_list_behind_an_open_menu(cx: &mut TestAppContext) {
    let root = fixture("list_behind");
    for i in 0..100 {
        fs::write(root.join(format!("file{i:03}.txt")), "").unwrap();
    }
    let _clipboard = clipboard();
    let (main, cx) = open_menu_in_corner(cx, &root, 1024., 360.);
    open_menu_at(&main, cx, 300., 60.);
    let card = element_bounds(cx, "context-menu-card");
    let beside = point(card.right() + px(20.), card.center().y);
    let list_offset = |cx: &mut VisualTestContext| {
        main.read_with(cx, |main, cx| {
            let list = main.list.read(cx);
            let state = list.scroll_handle.0.borrow();
            state.base_handle.offset().y
        })
    };

    for position in [card.center(), beside] {
        scroll_wheel(cx, position, -60.);
        assert_eq!(list_offset(cx), px(0.));
    }

    cx.simulate_keystrokes("escape");
    for (position, offset) in [(card.center(), px(-60.)), (beside, px(-120.))] {
        scroll_wheel(cx, position, -60.);
        assert_eq!(list_offset(cx), offset, "the list was meant to scroll");
    }

    let _ = fs::remove_dir_all(&root);
}

// With room on neither side of the menu, the submenu covers part of it.
#[gpui::test]
fn a_submenu_over_the_menu_keeps_the_pointer_to_itself(cx: &mut TestAppContext) {
    let root = fixture("covering");
    let _clipboard = clipboard();
    let (main, cx) = open_menu_in_corner(cx, &root, 540., 360.);
    open_menu_at(&main, cx, 100., 40.);

    let ix = *submenu_rows(&main, cx).last().unwrap();
    let parent = element_bounds(cx, &format!("context-menu-item-{ix}"));
    let submenu_right = px(240.);
    hover(cx, point(submenu_right + px(20.), parent.center().y));
    assert_eq!(open_submenu(&main, cx), Some(ix));
    let submenu = element_bounds(cx, "context-submenu-card");
    let menu = element_bounds(cx, "context-menu-card");
    assert!(submenu.right() <= submenu_right && menu.left() < submenu.right() - px(40.));

    let items = main.read_with(cx, |main, cx| {
        main.context_menu
            .read(cx)
            .open_submenu_entries()
            .unwrap()
            .to_vec()
    });
    for (sub_ix, entry) in items.iter().enumerate() {
        if matches!(entry, ContextMenuEntry::Separator) {
            continue;
        }
        let row = menu_item_bounds(cx, &format!("context-menu-subitem-{sub_ix}"));
        hover(cx, point(menu.left() + px(20.), row.y));
        assert_eq!(open_submenu(&main, cx), Some(ix), "over row {sub_ix}");
        assert_eq!(hovered_rows(&main, cx), (None, Some(sub_ix)));
    }

    let _ = fs::remove_dir_all(&root);
}

/// The action after `action` in a walk over every variant. The match is exhaustive so that a
/// new variant does not compile until it joins the walk.
fn next_action(action: ContextMenuAction) -> Option<ContextMenuAction> {
    use ContextMenuAction::*;
    Some(match action {
        Open => RunExecutable,
        RunExecutable => RunExecutableInTerminal,
        RunExecutableInTerminal => OpenWithApp(0),
        OpenWithApp(_) => OpenWithDialog,
        OpenWithDialog => OpenWithOther,
        OpenWithOther => ExtractHere,
        ExtractHere => ExtractToSubdir,
        ExtractToSubdir => Compress,
        Compress => Rename,
        Rename => Bookmark,
        Bookmark => Copy,
        Copy => CopyLocation,
        CopyLocation => Cut,
        Cut => Paste,
        Paste => Remove,
        Remove => NewFolder,
        NewFolder => NewFile,
        NewFile => Undo,
        Undo => Refresh,
        Refresh => Properties,
        Properties => SidebarOpen(0),
        SidebarOpen(_) => SidebarRename(0),
        SidebarRename(_) => SidebarRemove(0),
        SidebarRemove(_) => SidebarPlaceProperties(0),
        SidebarPlaceProperties(_) => DriveOpen(0),
        DriveOpen(_) => DriveCopyLocation(0),
        DriveCopyLocation(_) => DrivePin(0),
        DrivePin(_) => DriveEject(0),
        DriveEject(_) => DriveProperties(0),
        DriveProperties(_) => UnmountedDriveMount(0),
        UnmountedDriveMount(_) => UnmountedDriveCopyDevice(0),
        UnmountedDriveCopyDevice(_) => UnmountedDriveProperties(0),
        UnmountedDriveProperties(_) => NetworkShareOpen(0),
        NetworkShareOpen(_) => NetworkShareCopyLocation(0),
        NetworkShareCopyLocation(_) => NetworkShareProperties(0),
        NetworkShareProperties(_) => OpenPathSegment(0),
        OpenPathSegment(_) => ApplyFolderSettingsToAll,
        ApplyFolderSettingsToAll => SetViewMode(ViewMode::Grid),
        SetViewMode(_) => SetSortColumn(SortColumn::Name),
        SetSortColumn(_) => SetSortDirection(SortDirection::Ascending),
        SetSortDirection(_) => ToggleShowHidden,
        ToggleShowHidden => ToggleFoldersFirst,
        ToggleFoldersFirst => ToggleHiddenLast,
        ToggleHiddenLast => ToggleGroupItems,
        ToggleGroupItems => ToggleSidebar,
        ToggleSidebar => TogglePreview,
        TogglePreview => return None,
    })
}

#[test]
fn every_action_has_an_icon_unless_it_is_a_checked_option() {
    let walk = std::iter::successors(Some(ContextMenuAction::Open), |a| next_action(*a));
    let without_icon: Vec<_> = walk.filter(|a| menu_action_icon(*a).is_none()).collect();
    assert_eq!(
        without_icon,
        [
            ContextMenuAction::SetViewMode(ViewMode::Grid),
            ContextMenuAction::SetSortColumn(SortColumn::Name),
            ContextMenuAction::SetSortDirection(SortDirection::Ascending),
            ContextMenuAction::ToggleShowHidden,
            ContextMenuAction::ToggleFoldersFirst,
            ContextMenuAction::ToggleHiddenLast,
            ContextMenuAction::ToggleGroupItems,
            ContextMenuAction::ToggleSidebar,
            ContextMenuAction::TogglePreview,
        ]
    );
}

#[test]
fn each_action_shows_its_own_icon() {
    use ContextMenuAction::*;
    for (action, file) in [
        (Rename, "icons/rename.svg"),
        (SidebarRename(0), "icons/rename.svg"),
        (Cut, "icons/cut.svg"),
        (Copy, "icons/copy.svg"),
        (CopyLocation, "icons/copy.svg"),
        (Paste, "icons/paste.svg"),
        (Undo, "icons/undo.svg"),
        (Bookmark, "icons/bookmark.svg"),
        (RunExecutable, "icons/file-binary.svg"),
        (RunExecutableInTerminal, "icons/file-script.svg"),
        (OpenWithApp(0), "icons/open-with.svg"),
        (OpenWithDialog, "icons/open-with.svg"),
        (OpenWithOther, "icons/open-with.svg"),
        (ExtractHere, "icons/file-archive.svg"),
        (ExtractToSubdir, "icons/folder.svg"),
        (Compress, "icons/file-archive.svg"),
    ] {
        let icon = menu_action_icon(action).map(|icon| icon.path());
        assert_eq!(icon, Some(file), "{action:?}");
    }
}

#[cfg(windows)]
fn mark_hidden(path: &Path) {
    // Windows hides by file attribute, not by a leading dot.
    let status = std::process::Command::new("attrib")
        .arg("+h")
        .arg(path)
        .status()
        .expect("attrib command failed");
    assert!(status.success(), "attrib +h must succeed");
}

#[cfg(not(windows))]
fn mark_hidden(_path: &Path) {}

#[gpui::test]
fn empty_space_context_menu_submenus_apply_per_folder_and_persist(cx: &mut TestAppContext) {
    let root = fixture("per_folder");
    let _clipboard = clipboard();
    let dir_a = root.join("folder_a");
    let dir_b = root.join("folder_b");
    fs::create_dir_all(&dir_a).unwrap();
    fs::create_dir_all(&dir_b).unwrap();
    fs::write(dir_a.join("small.txt"), "1").unwrap();
    fs::write(dir_a.join("large.txt"), "1234567890").unwrap();
    let secret_a = dir_a.join(".secret_a");
    fs::write(&secret_a, "hidden").unwrap();
    mark_hidden(&secret_a);
    fs::write(dir_b.join("only_b.txt"), "b").unwrap();
    let secret_b = dir_b.join(".secret_b");
    fs::write(&secret_b, "hidden").unwrap();
    mark_hidden(&secret_b);
    let settings_file = root.join("settings.toml");

    let (main, cx) = open_window(cx, &dir_a);
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, _| {
            state.set_settings_path(Some(settings_file.clone()));
        });
    });

    // Open empty-space context menu and hover "View" submenu (entry index 5), click "Grid" (subitem 1).
    let empty = point(px(500.), px(400.));
    right_click(cx, empty);
    assert!(is_menu_open(&main, cx));
    let view_row = menu_item_bounds(cx, "context-menu-item-5");
    cx.simulate_mouse_move(view_row, None, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(
        main.read_with(cx, |m, cx| m.context_menu.read(cx).open_submenu()),
        Some(5)
    );
    let grid_item = menu_item_bounds(cx, "context-menu-subitem-1");
    left_click(cx, grid_item, Modifiers::none());

    main.read_with(cx, |m, cx| {
        let s = m.app_state.read(cx);
        assert_eq!(s.view_mode, ViewMode::Grid);
        assert_eq!(s.settings.view_mode, ViewMode::Details);
    });

    // Open via Shift+F10 with no selection and use keyboard into "Sort by" -> "Size" -> "Descending".
    cx.simulate_keystrokes("shift-f10");
    assert!(is_menu_open(&main, cx));
    // Items: Paste(0, disabled), New Folder(1), New File(2), Undo(3, disabled), View(5), Sort by(6), Show Hidden(7).
    // Initial focus is on New Folder(1). Down -> New File(2), Down -> View(5), Down -> Sort by(6), Right -> Name(0), Down -> Size(1), Enter.
    cx.simulate_keystrokes("down down down right down enter");
    cx.run_until_parked();
    main.read_with(cx, |m, cx| {
        assert_eq!(m.app_state.read(cx).sort_column, SortColumn::Size);
    });

    cx.simulate_keystrokes("shift-f10");
    // Open Sort by(6) -> Down x7 -> Descending(8) -> Enter.
    cx.simulate_keystrokes("down down down right down down down down down down down enter");
    cx.run_until_parked();
    main.read_with(cx, |m, cx| {
        assert_eq!(
            m.app_state.read(cx).sort_direction,
            SortDirection::Descending
        );
    });

    // Verify contextual direction labels update to Menor/Maior primeiro when SortColumn::Size is active.
    right_click(cx, empty);
    let sort_items = submenu_entries_for(&main, cx, "Ordenar por");
    assert!(sort_items.contains(&ContextMenuEntry::Item {
        action: ContextMenuAction::SetSortDirection(SortDirection::Descending),
        label: Cow::Borrowed("Maior primeiro"),
        shortcut: None,
        enabled: true,
        destructive: false,
        checked: true,
    }));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    // Toggle "Folders First" off and "Hidden Files Last" on via Sort by submenu.
    right_click(cx, empty);
    let sort_row = menu_item_bounds(cx, "context-menu-item-6");
    cx.simulate_mouse_move(sort_row, None, Modifiers::none());
    cx.run_until_parked();
    let folders_first_item = menu_item_bounds(cx, "context-menu-subitem-10");
    left_click(cx, folders_first_item, Modifiers::none());

    right_click(cx, empty);
    let sort_row = menu_item_bounds(cx, "context-menu-item-6");
    cx.simulate_mouse_move(sort_row, None, Modifiers::none());
    cx.run_until_parked();
    let hidden_last_item = menu_item_bounds(cx, "context-menu-subitem-11");
    left_click(cx, hidden_last_item, Modifiers::none());

    main.read_with(cx, |m, cx| {
        let s = m.app_state.read(cx);
        assert!(!s.folders_first);
        assert!(s.hidden_last);
        assert!(s.settings.folders_first);
        assert!(!s.settings.hidden_last);
    });

    // Toggle "Show Hidden Files" from context menu.
    right_click(cx, empty);
    let hidden_row = menu_item_bounds(cx, "context-menu-item-7");
    left_click(cx, hidden_row, Modifiers::none());
    main.read_with(cx, |m, cx| {
        let s = m.app_state.read(cx);
        assert!(s.show_hidden);
        assert!(!s.settings.show_hidden);
        assert!(s.entries.iter().any(|e| e.name() == ".secret_a"));
    });

    // Navigating to folder_b keeps global defaults (Details, Name Asc, hidden false).
    main.update(cx, |m, cx| {
        m.app_state
            .update(cx, |s, _| s.navigate_to(Location::Local(dir_b.clone())));
    });
    cx.run_until_parked();
    main.read_with(cx, |m, cx| {
        let s = m.app_state.read(cx);
        assert_eq!(s.view_mode, ViewMode::Details);
        assert_eq!(s.sort_column, SortColumn::Name);
        assert_eq!(s.sort_direction, SortDirection::Ascending);
        assert!(!s.show_hidden);
        assert!(!s.entries.iter().any(|e| e.name() == ".secret_b"));
    });

    // Navigating back to folder_a restores its per-folder settings.
    main.update(cx, |m, cx| {
        m.app_state
            .update(cx, |s, _| s.navigate_to(Location::Local(dir_a.clone())));
    });
    cx.run_until_parked();
    main.read_with(cx, |m, cx| {
        let s = m.app_state.read(cx);
        assert_eq!(s.view_mode, ViewMode::Grid);
        assert_eq!(s.sort_column, SortColumn::Size);
        assert_eq!(s.sort_direction, SortDirection::Descending);
        assert!(s.show_hidden);
    });

    // Persisted settings load properly into a fresh AppState starting at folder_a.
    let mut reloaded = AppState::new(Location::Local(dir_a.clone()));
    reloaded.load_settings_from(&settings_file).unwrap();
    assert_eq!(reloaded.view_mode, ViewMode::Grid);
    assert_eq!(reloaded.sort_column, SortColumn::Size);
    assert_eq!(reloaded.sort_direction, SortDirection::Descending);
    assert!(reloaded.show_hidden);

    // Clicking "Apply to All Folders" (index 8) in folder_a applies settings globally.
    right_click(cx, empty);
    let apply_all_row = menu_item_bounds(cx, "context-menu-item-8");
    left_click(cx, apply_all_row, Modifiers::none());
    let (disk, warnings) = Settings::load_from(&settings_file).unwrap();
    assert!(warnings.is_empty());
    assert_eq!(disk.view_mode, ViewMode::Grid);
    assert_eq!(
        disk.default_sort,
        SortOrder::new(SortColumn::Size, SortDirection::Descending)
    );
    assert!(disk.show_hidden);
    assert!(disk.folder_preferences.is_empty());

    // Navigating to folder_b now uses those promoted global settings.
    main.update(cx, |m, cx| {
        m.app_state
            .update(cx, |s, _| s.navigate_to(Location::Local(dir_b.clone())));
    });
    cx.run_until_parked();
    main.read_with(cx, |m, cx| {
        let s = m.app_state.read(cx);
        assert_eq!(s.view_mode, ViewMode::Grid);
        assert_eq!(s.sort_column, SortColumn::Size);
        assert_eq!(s.sort_direction, SortDirection::Descending);
        assert!(s.show_hidden);
    });

    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn settings_scope_all_folders_applies_context_menu_changes_globally(cx: &mut TestAppContext) {
    let root = fixture("scope_all");
    let _clipboard = clipboard();
    let dir_a = root.join("folder_a");
    let dir_b = root.join("folder_b");
    fs::create_dir_all(&dir_a).unwrap();
    fs::create_dir_all(&dir_b).unwrap();
    let settings_file = root.join("settings.toml");

    let (main, cx) = open_window(cx, &dir_a);
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, _| {
            state.set_settings_path(Some(settings_file.clone()));
        });
        cx.new(|cx| SettingsView::new(main.app_state.clone(), cx))
            .update(cx, |sv, cx| {
                sv.set_folder_settings_scope(FolderSettingsScope::AllFolders, cx)
                    .unwrap();
            });
    });

    let empty = point(px(500.), px(400.));
    right_click(cx, empty);
    let view_row = menu_item_bounds(cx, "context-menu-item-5");
    cx.simulate_mouse_move(view_row, None, Modifiers::none());
    cx.run_until_parked();
    let compact_item = menu_item_bounds(cx, "context-menu-subitem-2");
    left_click(cx, compact_item, Modifiers::none());

    main.read_with(cx, |m, cx| {
        let s = m.app_state.read(cx);
        assert_eq!(s.view_mode, ViewMode::CompactList);
        assert_eq!(s.settings.view_mode, ViewMode::CompactList);
        assert!(s.settings.folder_preferences.is_empty());
    });

    main.update(cx, |m, cx| {
        m.app_state
            .update(cx, |s, _| s.navigate_to(Location::Local(dir_b.clone())));
    });
    cx.run_until_parked();
    main.read_with(cx, |m, cx| {
        assert_eq!(m.app_state.read(cx).view_mode, ViewMode::CompactList);
    });

    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn empty_space_context_menu_undo_names_operation_and_restores_rename(cx: &mut TestAppContext) {
    let root = fixture("undo_ctxmenu");
    let _clipboard = clipboard();
    let (main, cx) = open_window(cx, &root);

    let original = root.join("alpha.txt");
    let renamed = main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, _| {
            execute_rename(state, &original, "alpha-renamed.txt").unwrap()
        })
    });
    cx.run_until_parked();
    assert!(renamed.exists());
    assert!(!original.exists());

    // Open empty-space context menu and verify the Undo item shows the top operation label.
    let empty = point(px(500.), px(400.));
    right_click(cx, empty);
    assert!(is_menu_open(&main, cx));

    let undo_item = main.read_with(cx, |main, cx| {
        main.context_menu
            .read(cx)
            .entries()
            .iter()
            .find_map(|entry| match entry {
                ContextMenuEntry::Item {
                    action: ContextMenuAction::Undo,
                    label,
                    enabled,
                    ..
                } => Some((label.to_string(), *enabled)),
                _ => None,
            })
    });
    assert_eq!(undo_item, Some(("Desfazer renomeação".to_string(), true)));

    // Navigate down from New Folder past New File to Undo rename and press Enter.
    cx.simulate_keystrokes("down down enter");
    cx.run_until_parked();

    assert!(!is_menu_open(&main, cx));
    assert!(original.exists());
    assert!(!renamed.exists());
    let status = main.read_with(cx, |main, cx| {
        main.app_state.read(cx).status_message.clone()
    });
    assert_eq!(status.as_deref(), Some("Undid rename of 'alpha.txt'"));

    let _ = fs::remove_dir_all(&root);
}

#[cfg(target_os = "linux")]
fn xdg_env_lock() -> MutexGuard<'static, ()> {
    static XDG_ENV_LOCK: Mutex<()> = Mutex::new(());
    XDG_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(target_os = "linux")]
struct XdgEnvGuard {
    saved: Vec<(&'static str, Option<OsString>)>,
}

#[cfg(target_os = "linux")]
impl XdgEnvGuard {
    fn isolate(data_home: &Path, config_home: &Path, sys_data: &Path, sys_config: &Path) -> Self {
        let vars = [
            ("XDG_DATA_HOME", data_home.as_os_str()),
            ("XDG_CONFIG_HOME", config_home.as_os_str()),
            ("XDG_DATA_DIRS", sys_data.as_os_str()),
            ("XDG_CONFIG_DIRS", sys_config.as_os_str()),
            ("XDG_CURRENT_DESKTOP", std::ffi::OsStr::new("")),
        ];
        let mut saved = Vec::with_capacity(vars.len());
        for (key, val) in vars {
            saved.push((key, std::env::var_os(key)));
            std::env::set_var(key, val);
        }
        Self { saved }
    }
}

#[cfg(target_os = "linux")]
impl Drop for XdgEnvGuard {
    fn drop(&mut self) {
        for (key, prev) in self.saved.drain(..).rev() {
            match prev {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn write_executable_script(path: &Path, marker: &Path) {
    use std::os::unix::fs::PermissionsExt;

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let script = format!("#!/bin/sh\nprintf '%s' \"$1\" > '{}'\n", marker.display());
    fs::write(path, script).unwrap();
    let mut perms = fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).unwrap();
}

#[derive(Clone)]
struct StubRemoteBackend {
    entries: Vec<Entry>,
}

impl Backend for StubRemoteBackend {
    fn list(&self, _location: &Location) -> Result<Listing, BackendError> {
        Ok(Listing::new(self.entries.clone()))
    }

    fn stat(&self, _location: &Location) -> Result<EntryMeta, BackendError> {
        Err(BackendError::Unsupported)
    }

    fn open_read(&self, _location: &Location) -> Result<Box<dyn Read + Send>, BackendError> {
        Err(BackendError::Unsupported)
    }

    fn open_write(&self, _location: &Location) -> Result<Box<dyn Write + Send>, BackendError> {
        Err(BackendError::Unsupported)
    }

    fn rename(&self, _from: &Location, _to: &Location) -> Result<(), BackendError> {
        Err(BackendError::Unsupported)
    }

    fn delete_permanently(
        &self,
        _location: &Location,
        _confirmed: Confirmed,
    ) -> Result<(), BackendError> {
        Err(BackendError::Unsupported)
    }
}

#[gpui::test]
#[cfg(target_os = "linux")]
fn single_local_file_has_open_with_submenu_while_dir_and_multi_do_not(cx: &mut TestAppContext) {
    let _xdg_lock = xdg_env_lock();
    let _clipboard = clipboard();
    let root = fixture("open_with_submenu");
    let data_home = root.join("xdg_data");
    let config_home = root.join("xdg_config");
    let sys_data = root.join("sys_data");
    let sys_config = root.join("sys_config");
    fs::create_dir_all(data_home.join("mime")).unwrap();
    fs::create_dir_all(data_home.join("applications")).unwrap();
    fs::create_dir_all(&config_home).unwrap();
    fs::create_dir_all(&sys_data).unwrap();
    fs::create_dir_all(&sys_config).unwrap();
    let _env = XdgEnvGuard::isolate(&data_home, &config_home, &sys_data, &sys_config);

    fs::write(
        data_home.join("mime/globs2"),
        "50:application/x-kwatictx:*.kwatictx\n",
    )
    .unwrap();
    fs::write(
        data_home.join("applications/alpha.desktop"),
        "[Desktop Entry]\nType=Application\nName=Alpha Editor\nExec=/bin/true %f\nMimeType=application/x-kwatictx;\n",
    )
    .unwrap();
    fs::write(
        data_home.join("applications/zulu-def.desktop"),
        "[Desktop Entry]\nType=Application\nName=Zulu Viewer\nExec=/bin/true %f\nNoDisplay=true\nMimeType=application/x-kwatictx;\n",
    )
    .unwrap();
    fs::write(
        data_home.join("applications/hidden-other.desktop"),
        "[Desktop Entry]\nType=Application\nName=Hidden Other\nExec=/bin/true %f\nNoDisplay=true\nMimeType=application/x-kwatictx;\n",
    )
    .unwrap();
    fs::write(
        config_home.join("mimeapps.list"),
        "[Default Applications]\napplication/x-kwatictx=zulu-def.desktop;\n",
    )
    .unwrap();

    fs::write(root.join("note.kwatictx"), "note").unwrap();
    fs::write(root.join("plain.unknown_kwati_999"), "raw").unwrap();

    let (main, cx) = open_window(cx, &root);

    // 1. Single local file with registered apps: "Open With" submenu has default first, non-default,
    // separator, and "Other application...", excluding non-default NoDisplay=true entries.
    let note_ix = row_of(&main, cx, "note.kwatictx");
    let note_pos = row_center(&main, cx, note_ix);
    right_click(cx, note_pos);
    assert_eq!(menu_submenu_labels(&main, cx), ["Abrir com"]);
    assert_eq!(menu_submenu_icons(&main, cx), ["icons/open-with.svg"]);
    assert_eq!(
        submenu_entries_for(&main, cx, "Abrir com"),
        vec![
            ContextMenuEntry::Item {
                action: ContextMenuAction::OpenWithApp(0),
                label: Cow::Owned("Zulu Viewer (Padrão)".to_string()),
                shortcut: None,
                enabled: true,
                destructive: false,
                checked: false,
            },
            ContextMenuEntry::Item {
                action: ContextMenuAction::OpenWithApp(1),
                label: Cow::Owned("Alpha Editor".to_string()),
                shortcut: None,
                enabled: true,
                destructive: false,
                checked: false,
            },
            ContextMenuEntry::Separator,
            ContextMenuEntry::Item {
                action: ContextMenuAction::OpenWithDialog,
                label: Cow::Borrowed("Escolher / definir padrão..."),
                shortcut: None,
                enabled: true,
                destructive: false,
                checked: false,
            },
            ContextMenuEntry::Item {
                action: ContextMenuAction::OpenWithOther,
                label: Cow::Borrowed("Outro aplicativo..."),
                shortcut: None,
                enabled: true,
                destructive: false,
                checked: false,
            },
        ]
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    // 2. Single local file with no registered apps: "Escolher / definir padrão..." and "Outro aplicativo..." (no separator).
    let unknown_ix = row_of(&main, cx, "plain.unknown_kwati_999");
    let unknown_pos = row_center(&main, cx, unknown_ix);
    right_click(cx, unknown_pos);
    assert_eq!(menu_submenu_labels(&main, cx), ["Abrir com"]);
    assert_eq!(
        submenu_entries_for(&main, cx, "Abrir com"),
        vec![
            ContextMenuEntry::Item {
                action: ContextMenuAction::OpenWithDialog,
                label: Cow::Borrowed("Escolher / definir padrão..."),
                shortcut: None,
                enabled: true,
                destructive: false,
                checked: false,
            },
            ContextMenuEntry::Item {
                action: ContextMenuAction::OpenWithOther,
                label: Cow::Borrowed("Outro aplicativo..."),
                shortcut: None,
                enabled: true,
                destructive: false,
                checked: false,
            },
        ]
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    // 3. Single local directory ALSO includes "Abrir com" (inode/directory).
    let sub_ix = row_of(&main, cx, "sub");
    let sub_pos = row_center(&main, cx, sub_ix);
    right_click(cx, sub_pos);
    assert_eq!(menu_submenu_labels(&main, cx), ["Abrir com"]);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    // 4. Multi-selection does NOT include "Open With".
    let alpha_ix = row_of(&main, cx, "alpha.txt");
    let bravo_ix = row_of(&main, cx, "bravo.txt");
    let alpha_pos = row_center(&main, cx, alpha_ix);
    let bravo_pos = row_center(&main, cx, bravo_ix);
    left_click(cx, alpha_pos, Modifiers::none());
    left_click(cx, bravo_pos, Modifiers::secondary_key());
    right_click(cx, bravo_pos);
    assert!(menu_submenu_labels(&main, cx).is_empty());

    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn remote_file_context_menu_does_not_include_open_with(cx: &mut TestAppContext) {
    let _clipboard = clipboard();
    cx.update(|cx| {
        register_keybindings(cx);
        register_text_input_keybindings(cx);
    });

    let profile_id = "nas-ctx-test";
    let remote_dir = Location::Remote {
        profile_id: profile_id.to_owned(),
        path: PathBuf::from("/share"),
    };
    let remote_file = Entry::new(
        "remote.txt".into(),
        PathBuf::from("/share/remote.txt"),
        false,
    )
    .with_size(12);
    let backend = StubRemoteBackend {
        entries: vec![remote_file],
    };

    let (main, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            let mut st = AppState::new(remote_dir.clone());
            st.attach(cx);
            let profile = ConnectionProfile {
                id: profile_id.to_owned(),
                name: "NAS".to_owned(),
                protocol: Protocol::Smb,
                host: "nas.local".to_owned(),
                port: 445,
                user: "luis".to_owned(),
                start_path: "/share".to_owned(),
                auth: AuthMethod::Password,
                private_key_path: None,
                allow_insecure: false,
            };
            let _ = st.remote.save_profile(profile, None);
            let reconnecting = ReconnectingBackend::new(
                move || Ok(Box::new(backend.clone())),
                RetryPolicy::new(Duration::from_millis(1), 1),
            )
            .unwrap();
            st.remote.add_connection(profile_id, reconnecting);
            st.reload_entries();
            st
        });
        MainView::new(state, window, cx)
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while std::time::Instant::now() < deadline {
        cx.run_until_parked();
        let loaded = main.read_with(cx, |main, cx| !main.app_state.read(cx).entries.is_empty());
        if loaded {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    cx.simulate_resize(size(px(1024.), px(720.)));
    cx.run_until_parked();

    let row_ix = row_of(&main, cx, "remote.txt");
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state.select_index(row_ix);
            cx.notify();
        });
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("shift-f10");
    cx.run_until_parked();
    assert!(is_menu_open(&main, cx));
    assert_eq!(selected_names(&main, cx), ["remote.txt"]);
    assert_eq!(
        menu_actions(&main, cx),
        [
            ContextMenuAction::Open,
            ContextMenuAction::Rename,
            ContextMenuAction::Copy,
            ContextMenuAction::CopyLocation,
            ContextMenuAction::Cut,
            ContextMenuAction::Paste,
            ContextMenuAction::Remove,
            ContextMenuAction::Properties,
        ]
    );
    assert!(menu_submenu_labels(&main, cx).is_empty());
}

#[gpui::test]
#[cfg(target_os = "linux")]
fn open_with_submenu_launches_desktop_script_and_reports_missing_executable(
    cx: &mut TestAppContext,
) {
    let _xdg_lock = xdg_env_lock();
    let _clipboard = clipboard();
    let root = fixture("open_with_launch");
    let data_home = root.join("xdg_data");
    let config_home = root.join("xdg_config");
    let sys_data = root.join("sys_data");
    let sys_config = root.join("sys_config");
    fs::create_dir_all(data_home.join("mime")).unwrap();
    fs::create_dir_all(data_home.join("applications")).unwrap();
    fs::create_dir_all(&config_home).unwrap();
    fs::create_dir_all(&sys_data).unwrap();
    fs::create_dir_all(&sys_config).unwrap();
    let _env = XdgEnvGuard::isolate(&data_home, &config_home, &sys_data, &sys_config);

    // Outside the listed folder, whose reload would shift the rows before the second click.
    let marker = root.join("sub/launched_arg.txt");
    let script = root.join("open_script.sh");
    write_executable_script(&script, &marker);

    fs::write(
        data_home.join("mime/globs2"),
        "50:application/x-kwatirun:*.kwatirun\n",
    )
    .unwrap();
    fs::write(
        data_home.join("applications/good.desktop"),
        format!(
            "[Desktop Entry]\nType=Application\nName=Good Runner\nExec={} %f\nMimeType=application/x-kwatirun;\n",
            script.display()
        ),
    )
    .unwrap();
    fs::write(
        data_home.join("applications/broken.desktop"),
        "[Desktop Entry]\nType=Application\nName=Broken Runner\nExec=/nonexistent/kwati/missing_exec_999 %f\nMimeType=application/x-kwatirun;\n",
    )
    .unwrap();
    fs::write(
        config_home.join("mimeapps.list"),
        "[Default Applications]\napplication/x-kwatirun=good.desktop;\n",
    )
    .unwrap();

    let target = root.join("sample.kwatirun");
    fs::write(&target, "payload").unwrap();

    let (main, cx) = open_window(cx, &root);
    let ix = row_of(&main, cx, "sample.kwatirun");
    let target_pos = row_center(&main, cx, ix);

    // Launch valid .desktop script via "Open With" submenu (index 2: Open, Rename, Open With).
    right_click(cx, target_pos);
    let open_with_row = menu_item_bounds(cx, "context-menu-item-2");
    cx.simulate_mouse_move(open_with_row, None, Modifiers::none());
    cx.run_until_parked();
    let good_subitem = menu_item_bounds(cx, "context-menu-subitem-0");
    left_click(cx, good_subitem, Modifiers::none());

    let deadline = Instant::now() + Duration::from_secs(5);
    let recorded = loop {
        let content = fs::read_to_string(&marker).unwrap_or_default();
        if !content.is_empty() {
            break content;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for the script to write the marker file"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(recorded, target.display().to_string());

    // Launch broken .desktop entry and verify error surfaces in state.status_message.
    right_click(cx, target_pos);
    let open_with_row = menu_item_bounds(cx, "context-menu-item-2");
    cx.simulate_mouse_move(open_with_row, None, Modifiers::none());
    cx.run_until_parked();
    let broken_subitem = menu_item_bounds(cx, "context-menu-subitem-1");
    left_click(cx, broken_subitem, Modifiers::none());
    cx.run_until_parked();

    let status = main.read_with(cx, |main, cx| {
        main.app_state.read(cx).status_message.clone()
    });
    let status = status.expect("expected error in status_message");
    assert!(
        status.contains("Broken Runner") && status.contains("not found"),
        "unexpected status message: {status}"
    );

    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
#[cfg(target_os = "linux")]
fn executable_local_file_shows_run_actions_while_regular_file_does_not(cx: &mut TestAppContext) {
    let _xdg_lock = xdg_env_lock();
    let _clipboard = clipboard();
    let root = fixture("exec_menu_actions");
    let data_home = root.join("xdg_data");
    let config_home = root.join("xdg_config");
    let sys_data = root.join("sys_data");
    let sys_config = root.join("sys_config");
    fs::create_dir_all(data_home.join("mime")).unwrap();
    fs::create_dir_all(data_home.join("applications")).unwrap();
    fs::create_dir_all(&config_home).unwrap();
    fs::create_dir_all(&sys_data).unwrap();
    fs::create_dir_all(&sys_config).unwrap();
    let _env = XdgEnvGuard::isolate(&data_home, &config_home, &sys_data, &sys_config);

    let script = root.join("run_me.sh");
    write_executable_script(&script, &root.join("sub/unused.txt"));

    let (main, cx) = open_window(cx, &root);

    let script_ix = row_of(&main, cx, "run_me.sh");
    let script_pos = row_center(&main, cx, script_ix);
    right_click(cx, script_pos);
    cx.run_until_parked();
    let entries = main.read_with(cx, |main, cx| main.context_menu.read(cx).entries().to_vec());
    let run_ix = entries.iter().position(|e| {
        matches!(
            e,
            ContextMenuEntry::Item {
                action: ContextMenuAction::RunExecutable,
                label,
                ..
            } if label == "Executar"
        )
    });
    let term_ix = entries.iter().position(|e| {
        matches!(
            e,
            ContextMenuEntry::Item {
                action: ContextMenuAction::RunExecutableInTerminal,
                label,
                ..
            } if label == "Executar no terminal"
        )
    });
    let open_with_ix = entries.iter().position(|e| {
        matches!(
            e,
            ContextMenuEntry::Submenu { label, .. } if label == "Abrir com"
        )
    });
    let (run_ix, term_ix, open_with_ix) = (
        run_ix.expect("Executar item missing"),
        term_ix.expect("Executar no terminal item missing"),
        open_with_ix.expect("Abrir com submenu missing"),
    );
    assert!(run_ix < term_ix && term_ix < open_with_ix);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    let plain_ix = row_of(&main, cx, "alpha.txt");
    let plain_pos = row_center(&main, cx, plain_ix);
    right_click(cx, plain_pos);
    cx.run_until_parked();
    let actions = menu_actions(&main, cx);
    assert!(!actions.contains(&ContextMenuAction::RunExecutable));
    assert!(!actions.contains(&ContextMenuAction::RunExecutableInTerminal));

    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn context_menu_open_at_handles_large_multi_selection_without_open_with(cx: &mut TestAppContext) {
    let _clipboard = clipboard();
    let root = fixture("large_multi_menu");
    let (main, cx) = open_window(cx, &root);

    let synthetic_entries: Vec<Entry> = (0..2_000usize)
        .map(|i| {
            let name = format!("bulk_{i:04}.txt");
            Entry::new(name.clone().into(), root.join(&name), false).with_size(1)
        })
        .collect();

    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state.set_entries(synthetic_entries);
            state.select_all_entries();
            cx.notify();
        });
    });
    cx.run_until_parked();

    cx.simulate_keystrokes("shift-f10");
    cx.run_until_parked();

    assert!(is_menu_open(&main, cx));
    assert_eq!(
        menu_actions(&main, cx),
        [
            ContextMenuAction::Copy,
            ContextMenuAction::CopyLocation,
            ContextMenuAction::Cut,
            ContextMenuAction::Compress,
            ContextMenuAction::Remove,
            ContextMenuAction::Properties,
        ]
    );
    assert!(menu_submenu_labels(&main, cx).is_empty());
    let has_open_with_apps = main.read_with(cx, |main, cx| {
        !main.context_menu.read(cx).open_with_apps().is_empty()
            || main.context_menu.read(cx).open_with_target().is_some()
    });
    assert!(!has_open_with_apps);

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    // Clearing selection switches back to the empty-space context menu.
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state.clear_selection();
            cx.notify();
        });
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("shift-f10");
    cx.run_until_parked();
    assert!(is_menu_open(&main, cx));
    assert!(menu_actions(&main, cx).contains(&ContextMenuAction::Paste));
    assert!(menu_actions(&main, cx).contains(&ContextMenuAction::NewFolder));
    assert!(menu_actions(&main, cx).contains(&ContextMenuAction::NewFile));

    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn copy_location_works_for_file_and_folder(cx: &mut TestAppContext) {
    let _clipboard = clipboard();
    let root = fixture("copy_location");
    let file_path = root.join("hello.txt");
    let folder_path = root.join("sub");
    fs::write(&file_path, "hi").unwrap();

    let (main, cx) = open_window(cx, &root);

    // Single file
    let file_ix = row_of(&main, cx, "hello.txt");
    let file_pos = row_center(&main, cx, file_ix);
    right_click(cx, file_pos);
    let actions = menu_actions(&main, cx);
    assert!(actions.contains(&ContextMenuAction::CopyLocation));
    let copy_loc_ix = main.read_with(cx, |main, cx| {
        main.context_menu
            .read(cx)
            .entries()
            .iter()
            .position(|e| {
                matches!(
                    e,
                    ContextMenuEntry::Item {
                        action: ContextMenuAction::CopyLocation,
                        ..
                    }
                )
            })
            .unwrap()
    });
    let item_center = menu_item_bounds(cx, &format!("context-menu-item-{copy_loc_ix}"));
    cx.simulate_mouse_down(item_center, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(item_center, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(
        cx.read_from_clipboard().and_then(|c| c.text()),
        Some(file_path.to_string_lossy().into_owned())
    );

    // Single folder
    let folder_ix = row_of(&main, cx, "sub");
    let folder_pos = row_center(&main, cx, folder_ix);
    right_click(cx, folder_pos);
    let copy_loc_ix = main.read_with(cx, |main, cx| {
        main.context_menu
            .read(cx)
            .entries()
            .iter()
            .position(|e| {
                matches!(
                    e,
                    ContextMenuEntry::Item {
                        action: ContextMenuAction::CopyLocation,
                        ..
                    }
                )
            })
            .unwrap()
    });
    let item_center = menu_item_bounds(cx, &format!("context-menu-item-{copy_loc_ix}"));
    cx.simulate_mouse_down(item_center, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(item_center, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(
        cx.read_from_clipboard().and_then(|c| c.text()),
        Some(folder_path.to_string_lossy().into_owned())
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn archive_actions_appear_only_for_local_archive_files() {
    use kwati_gui::views::context_menu::{build_context_menu_entries, FolderMenuState};

    let folder_state = FolderMenuState::default();

    let zip_entries = build_context_menu_entries(
        &[Location::Local(PathBuf::from("/tmp/bundle.zip"))],
        false,
        None,
        Some(&[]),
        folder_state,
        None,
    );
    let zip_actions: Vec<_> = zip_entries
        .iter()
        .filter_map(|e| match e {
            ContextMenuEntry::Item { action, .. } => Some(*action),
            _ => None,
        })
        .collect();
    assert!(zip_actions.contains(&ContextMenuAction::ExtractHere));
    assert!(zip_actions.contains(&ContextMenuAction::ExtractToSubdir));
    assert!(zip_actions.contains(&ContextMenuAction::Compress));
    assert!(zip_entries.iter().any(|e| matches!(
        e,
        ContextMenuEntry::Item {
            action: ContextMenuAction::ExtractToSubdir,
            label,
            ..
        } if label == "Extrair para bundle…"
    )));

    let targz_entries = build_context_menu_entries(
        &[Location::Local(PathBuf::from("/tmp/backup.tar.gz"))],
        false,
        None,
        Some(&[]),
        folder_state,
        None,
    );
    let targz_actions: Vec<_> = targz_entries
        .iter()
        .filter_map(|e| match e {
            ContextMenuEntry::Item { action, .. } => Some(*action),
            _ => None,
        })
        .collect();
    assert!(targz_actions.contains(&ContextMenuAction::ExtractHere));
    assert!(targz_actions.contains(&ContextMenuAction::ExtractToSubdir));
    assert!(targz_actions.contains(&ContextMenuAction::Compress));

    let txt_entries = build_context_menu_entries(
        &[Location::Local(PathBuf::from("/tmp/notes.txt"))],
        false,
        None,
        Some(&[]),
        folder_state,
        None,
    );
    let txt_actions: Vec<_> = txt_entries
        .iter()
        .filter_map(|e| match e {
            ContextMenuEntry::Item { action, .. } => Some(*action),
            _ => None,
        })
        .collect();
    assert!(!txt_actions.contains(&ContextMenuAction::ExtractHere));
    assert!(!txt_actions.contains(&ContextMenuAction::ExtractToSubdir));
    assert!(txt_actions.contains(&ContextMenuAction::Compress));

    // A local folder named `.zip` is a folder (`folder_bookmarked.is_some()`), not an archive file.
    let dir_entries = build_context_menu_entries(
        &[Location::Local(PathBuf::from("/tmp/folder.zip"))],
        false,
        Some(false),
        Some(&[]),
        folder_state,
        None,
    );
    let dir_actions: Vec<_> = dir_entries
        .iter()
        .filter_map(|e| match e {
            ContextMenuEntry::Item { action, .. } => Some(*action),
            _ => None,
        })
        .collect();
    assert!(!dir_actions.contains(&ContextMenuAction::ExtractHere));
    assert!(!dir_actions.contains(&ContextMenuAction::ExtractToSubdir));
    assert!(dir_actions.contains(&ContextMenuAction::Compress));

    // Remote archive files must never expose local-only archive actions.
    let remote_entries = build_context_menu_entries(
        &[Location::Remote {
            profile_id: "srv".into(),
            path: PathBuf::from("/backup.tar.gz"),
        }],
        false,
        None,
        None,
        folder_state,
        None,
    );
    let remote_actions: Vec<_> = remote_entries
        .iter()
        .filter_map(|e| match e {
            ContextMenuEntry::Item { action, .. } => Some(*action),
            _ => None,
        })
        .collect();
    assert!(!remote_actions.contains(&ContextMenuAction::ExtractHere));
    assert!(!remote_actions.contains(&ContextMenuAction::ExtractToSubdir));
    assert!(!remote_actions.contains(&ContextMenuAction::Compress));

    // Mixed local + remote multi-selection must hide Compress.
    let mixed_entries = build_context_menu_entries(
        &[
            Location::Local(PathBuf::from("/tmp/a.txt")),
            Location::Remote {
                profile_id: "srv".into(),
                path: PathBuf::from("/b.txt"),
            },
        ],
        false,
        None,
        None,
        folder_state,
        None,
    );
    let mixed_actions: Vec<_> = mixed_entries
        .iter()
        .filter_map(|e| match e {
            ContextMenuEntry::Item { action, .. } => Some(*action),
            _ => None,
        })
        .collect();
    assert!(!mixed_actions.contains(&ContextMenuAction::Compress));
}

#[gpui::test]
fn empty_space_context_menu_current_folder_actions(cx: &mut TestAppContext) {
    let _clipboard = clipboard();
    let root = fixture("empty_space_folder_ops");
    let settings_file = root.join("settings.toml");
    let (main, cx) = open_window(cx, &root);
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, _| {
            state.set_settings_path(Some(settings_file.clone()));
        });
    });

    let empty = point(px(500.), px(400.));

    // Copy location copies the current directory path when nothing is selected.
    right_click(cx, empty);
    let copy_loc_ix = main.read_with(cx, |main, cx| {
        main.context_menu
            .read(cx)
            .entries()
            .iter()
            .position(|e| {
                matches!(
                    e,
                    ContextMenuEntry::Item {
                        action: ContextMenuAction::CopyLocation,
                        ..
                    }
                )
            })
            .unwrap()
    });
    let copy_loc_pos = menu_item_bounds(cx, &format!("context-menu-item-{copy_loc_ix}"));
    left_click(cx, copy_loc_pos, Modifiers::none());
    assert_eq!(
        cx.read_from_clipboard().and_then(|c| c.text()),
        Some(root.to_string_lossy().into_owned())
    );

    // Bookmark pins the current folder and becomes disabled afterwards.
    right_click(cx, empty);
    assert_eq!(bookmark_item_enabled(&main, cx), Some(true));
    let bookmark_ix = main.read_with(cx, |main, cx| {
        main.context_menu
            .read(cx)
            .entries()
            .iter()
            .position(|e| {
                matches!(
                    e,
                    ContextMenuEntry::Item {
                        action: ContextMenuAction::Bookmark,
                        ..
                    }
                )
            })
            .unwrap()
    });
    let bookmark_pos = menu_item_bounds(cx, &format!("context-menu-item-{bookmark_ix}"));
    left_click(cx, bookmark_pos, Modifiers::none());
    main.read_with(cx, |main, cx| {
        assert!(main.app_state.read(cx).is_place_pinned(&root));
    });

    right_click(cx, empty);
    assert_eq!(bookmark_item_enabled(&main, cx), Some(false));

    // "Abrir com" -> "Escolher / definir padrão..." targets the current directory.
    let open_with_ix = main.read_with(cx, |main, cx| {
        main.context_menu
            .read(cx)
            .entries()
            .iter()
            .position(|e| {
                matches!(
                    e,
                    ContextMenuEntry::Submenu { label, .. } if label == "Abrir com"
                )
            })
            .unwrap()
    });
    let open_with_pos = menu_item_bounds(cx, &format!("context-menu-item-{open_with_ix}"));
    cx.simulate_mouse_move(open_with_pos, None, Modifiers::none());
    cx.run_until_parked();
    let dialog_sub_ix = main.read_with(cx, |main, cx| {
        main.context_menu
            .read(cx)
            .open_submenu_entries()
            .unwrap()
            .iter()
            .position(|e| {
                matches!(
                    e,
                    ContextMenuEntry::Item {
                        action: ContextMenuAction::OpenWithDialog,
                        ..
                    }
                )
            })
            .unwrap()
    });
    let dialog_sub_pos = menu_item_bounds(cx, &format!("context-menu-subitem-{dialog_sub_ix}"));
    left_click(cx, dialog_sub_pos, Modifiers::none());
    main.read_with(cx, |main, cx| match &main.dialogs.read(cx).current_dialog {
        kwati_gui::views::DialogKind::OpenWith { target_path, .. } => {
            assert_eq!(target_path, &root);
        }
        other => panic!("expected OpenWith dialog for current folder, got {other:?}"),
    });

    // Remote empty-space menu (no open_with_apps / folder_bookmarked) omits local-only actions.
    let remote_empty = kwati_gui::views::context_menu::build_context_menu_entries(
        &[],
        false,
        None,
        None,
        kwati_gui::views::context_menu::FolderMenuState::default(),
        None,
    );
    assert!(!remote_empty.iter().any(|e| matches!(
        e,
        ContextMenuEntry::Submenu { label, .. } if label == "Abrir com"
    )));
    assert!(!remote_empty.iter().any(|e| matches!(
        e,
        ContextMenuEntry::Item {
            action: ContextMenuAction::Bookmark,
            ..
        }
    )));
    assert!(remote_empty.iter().any(|e| matches!(
        e,
        ContextMenuEntry::Item {
            action: ContextMenuAction::CopyLocation,
            ..
        }
    )));

    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn background_menu_creates_new_file_refuses_overwrite_and_offers_undo(cx: &mut TestAppContext) {
    let _clipboard = clipboard();
    let root = fixture("bg_new_file");
    let existing = root.join("existing.txt");
    fs::write(&existing, "keep me").unwrap();
    let (main, cx) = open_window(cx, &root);

    let empty = point(px(500.), px(400.));
    right_click(cx, empty);
    assert!(is_menu_open(&main, cx));

    let new_file_ix = main.read_with(cx, |main, cx| {
        main.context_menu
            .read(cx)
            .entries()
            .iter()
            .position(|e| {
                matches!(
                    e,
                    ContextMenuEntry::Item {
                        action: ContextMenuAction::NewFile,
                        ..
                    }
                )
            })
            .expect("NewFile item missing from background menu")
    });
    let pos = menu_item_bounds(cx, &format!("context-menu-item-{new_file_ix}"));
    left_click(cx, pos, Modifiers::none());

    assert!(matches!(
        main.read_with(cx, |m, cx| m.dialogs.read(cx).current_dialog.clone()),
        DialogKind::NewFile { .. }
    ));

    // Trying to overwrite an existing file stays open with an error and preserves content.
    cx.simulate_input("existing.txt");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(matches!(
        main.read_with(cx, |m, cx| m.dialogs.read(cx).current_dialog.clone()),
        DialogKind::NewFile { error: Some(_), .. }
    ));
    assert_eq!(fs::read_to_string(&existing).unwrap(), "keep me");

    // Creating a new file succeeds, closes the dialog, and enables localized undo.
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("notas.txt");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        main.read_with(cx, |m, cx| m.dialogs.read(cx).current_dialog.clone()),
        DialogKind::None
    );
    let created = root.join("notas.txt");
    assert!(created.is_file());
    assert_eq!(fs::read(&created).unwrap(), b"");

    right_click(cx, empty);
    let undo_item = main.read_with(cx, |main, cx| {
        main.context_menu
            .read(cx)
            .entries()
            .iter()
            .find_map(|entry| match entry {
                ContextMenuEntry::Item {
                    action: ContextMenuAction::Undo,
                    label,
                    enabled,
                    ..
                } => Some((label.to_string(), *enabled)),
                _ => None,
            })
    });
    assert_eq!(undo_item, Some(("Desfazer novo arquivo".to_string(), true)));

    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn a_menu_opened_again_and_again_gets_its_answer_when_the_volume_wakes(cx: &mut TestAppContext) {
    let root = fixture("impatient_menu");
    let (main, cx) = open_window(cx, &root);
    let (release, gate) = mpsc::channel::<()>();
    let gate = Mutex::new(gate);
    let state = main.read_with(cx, |main, _| main.app_state.clone());
    state.update(cx, |state, _| {
        state.select_all_entries();
        state.set_volume_query_for_test(Arc::new(move |_: &Path| {
            let _ = gate.lock().unwrap().recv();
            VolumeKind::Network
        }));
    });
    let offers_trash = |cx: &mut VisualTestContext| {
        main.read_with(cx, |main, cx| {
            main.context_menu.read(cx).entries().iter().any(|entry| {
                matches!(entry, ContextMenuEntry::Item { label, .. } if label == "Mover para a Lixeira")
            })
        })
    };
    for _ in 0..=DEFAULT_MAX_ABANDONED {
        open_menu_at(&main, cx, 400., 300.);
    }
    let pass_time = |cx: &mut VisualTestContext| {
        for _ in 0..50 {
            cx.executor().advance_clock(Duration::from_millis(100));
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    pass_time(cx);
    assert!(offers_trash(cx));

    drop(release);
    pass_time(cx);
    assert!(!offers_trash(cx));
    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn the_menu_marks_the_order_clicked_before_the_rows_change(cx: &mut TestAppContext) {
    let root = fixture("menu_during_a_sort");
    let _clipboard = clipboard();
    let (main, cx) = open_window(cx, &root);
    cx.update(|window, cx| {
        let (state, menu) = {
            let main = main.read(cx);
            (main.app_state.clone(), main.context_menu.clone())
        };
        state.update(cx, |state, _| {
            state.set_current_sort_column(SortColumn::Size);
            assert_eq!(state.sort_column, SortColumn::Name);
        });
        menu.update(cx, |menu, cx| {
            menu.open_at(point(px(500.), px(400.)), window, cx)
        });
    });
    let checked: Vec<_> = submenu_entries_for(&main, cx, "Ordenar por")
        .into_iter()
        .filter_map(|entry| match entry {
            ContextMenuEntry::Item {
                action: ContextMenuAction::SetSortColumn(column),
                checked: true,
                ..
            } => Some(column),
            _ => None,
        })
        .collect();
    assert_eq!(checked, [SortColumn::Size]);

    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn the_menu_ungroups_a_grid_whose_groups_are_not_ready(cx: &mut TestAppContext) {
    let root = fixture("menu_ungroups_during_a_sort");
    let _clipboard = clipboard();
    let (main, cx) = open_window(cx, &root);
    let (state, menu) = main.read_with(cx, |main, _| {
        (main.app_state.clone(), main.context_menu.clone())
    });
    state.update(cx, |state, _| state.set_current_group_items(true));
    cx.run_until_parked();

    for action in [
        ContextMenuAction::SetViewMode(ViewMode::Grid),
        ContextMenuAction::ToggleGroupItems,
    ] {
        menu.update(cx, |_, cx| cx.emit(ContextMenuEvent::Execute(action)));
    }
    cx.run_until_parked();
    state.read_with(cx, |state, _| {
        assert_eq!(state.view_mode, ViewMode::Grid);
        assert!(!state.group_items);
    });

    let _ = fs::remove_dir_all(&root);
}

/// A folder whose `run_me.sh` and `alpha.txt` open with one application, which does not exist.
#[cfg(target_os = "linux")]
fn fixture_with_an_application(name: &str) -> (PathBuf, XdgEnvGuard) {
    let root = fixture(name);
    let data_home = root.join("sub/xdg_data");
    let empty = root.join("sub/xdg_empty");
    fs::create_dir_all(data_home.join("mime")).unwrap();
    fs::create_dir_all(data_home.join("applications")).unwrap();
    fs::create_dir_all(&empty).unwrap();
    let env = XdgEnvGuard::isolate(&data_home, &empty, &empty, &empty);
    fs::write(
        data_home.join("mime/globs2"),
        "50:application/x-kwatimenu:*.sh\n50:application/x-kwatimenu:*.txt\n",
    )
    .unwrap();
    add_application(&root, "first");
    write_executable_script(&root.join("run_me.sh"), &root.join("sub/ran.txt"));
    (root, env)
}

#[cfg(target_os = "linux")]
fn add_application(root: &Path, name: &str) {
    fs::write(
        root.join(format!("sub/xdg_data/applications/{name}.desktop")),
        format!("[Desktop Entry]\nType=Application\nName={name}\nExec=/nonexistent/kwati/{name} %f\nMimeType=application/x-kwatimenu;\n"),
    )
    .unwrap();
}

/// Selects `name` and opens its menu on a volume that answers once the sender is dropped.
#[cfg(target_os = "linux")]
fn open_menu_on_a_slow_volume(
    main: &Entity<MainView>,
    cx: &mut VisualTestContext,
    name: &str,
    height: f32,
) -> mpsc::Sender<()> {
    let ix = row_of(main, cx, name);
    let row = row_center(main, cx, ix);
    left_click(cx, row, Modifiers::none());
    assert_eq!(selected_names(main, cx), [name]);
    let (release, gate) = mpsc::channel::<()>();
    let gate = Mutex::new(gate);
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, _| {
            state.settings.motion_preference = MotionPreference::Reduced;
            state.set_volume_query_for_test(Arc::new(move |_: &Path| {
                let _ = gate.lock().unwrap().recv();
                VolumeKind::Local
            }));
        });
    });
    cx.simulate_resize(size(px(1024.), px(height)));
    open_menu_at(main, cx, 300., 10.);
    assert!(!menu_actions(main, cx).contains(&ContextMenuAction::RunExecutable));
    release
}

#[cfg(target_os = "linux")]
fn let_the_volume_answer(
    main: &Entity<MainView>,
    cx: &mut VisualTestContext,
    release: mpsc::Sender<()>,
) {
    drop(release);
    for _ in 0..500 {
        cx.run_until_parked();
        if main.read_with(cx, |main, cx| {
            !main.context_menu.read(cx).open_with_apps().is_empty()
        }) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("the menu never got its answer");
}

#[cfg(target_os = "linux")]
fn row_of_action(
    main: &Entity<MainView>,
    cx: &mut VisualTestContext,
    wanted: ContextMenuAction,
) -> usize {
    main.read_with(cx, |main, cx| {
        let mut entries = main.context_menu.read(cx).entries().iter();
        entries.position(
            |entry| matches!(entry, ContextMenuEntry::Item { action, .. } if *action == wanted),
        )
    })
    .unwrap_or_else(|| panic!("no row for {wanted:?}"))
}

/// Collects the actions the menu runs from now on.
#[cfg(target_os = "linux")]
fn record_actions(
    main: &Entity<MainView>,
    cx: &mut VisualTestContext,
) -> Arc<Mutex<Vec<ContextMenuAction>>> {
    let ran = Arc::new(Mutex::new(Vec::new()));
    let menu = main.read_with(cx, |main, _| main.context_menu.clone());
    let record = ran.clone();
    cx.update(|_, cx| {
        cx.subscribe(&menu, move |_, event, _| {
            if let ContextMenuEvent::Execute(action) = event {
                record.lock().unwrap().push(*action);
            }
        })
        .detach();
    });
    ran
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn the_focus_stays_on_open_with_when_the_run_actions_arrive(cx: &mut TestAppContext) {
    let _xdg_lock = xdg_env_lock();
    let _clipboard = clipboard();
    let (root, _env) = fixture_with_an_application("focus_submenu_row");
    let (main, cx) = open_window(cx, &root);
    let ran = record_actions(&main, cx);

    let release = open_menu_on_a_slow_volume(&main, cx, "run_me.sh", 720.);
    cx.simulate_keystrokes("down down");
    let before = submenu_rows(&main, cx)[0];
    let_the_volume_answer(&main, cx, release);
    let after = submenu_rows(&main, cx)[0];
    assert_eq!(
        row_of_action(&main, cx, ContextMenuAction::RunExecutable),
        before
    );

    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(*ran.lock().unwrap(), []);
    assert_eq!(open_submenu(&main, cx), Some(after));

    let _ = fs::remove_dir_all(&root);
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn enter_copies_the_file_when_copy_had_the_focus_before_the_run_actions_arrive(
    cx: &mut TestAppContext,
) {
    let _xdg_lock = xdg_env_lock();
    let _clipboard = clipboard();
    let (root, _env) = fixture_with_an_application("focus_copy");
    let (main, cx) = open_window(cx, &root);
    let ran = record_actions(&main, cx);

    let release = open_menu_on_a_slow_volume(&main, cx, "run_me.sh", 720.);
    cx.simulate_keystrokes("down down down down");
    let_the_volume_answer(&main, cx, release);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    assert_eq!(*ran.lock().unwrap(), [ContextMenuAction::Copy]);
    let copied = get_location_clipboard().expect("nothing was copied");
    assert_eq!(copied.sources, [Location::Local(root.join("run_me.sh"))]);
    assert!(!copied.is_cut);

    let _ = fs::remove_dir_all(&root);
}

// The rows of the menu move for the script only, and those of the submenu for both files.
#[cfg(target_os = "linux")]
#[gpui::test]
fn an_open_submenu_keeps_its_focus_when_the_applications_arrive(cx: &mut TestAppContext) {
    let _xdg_lock = xdg_env_lock();
    let _clipboard = clipboard();
    let (root, _env) = fixture_with_an_application("focus_in_submenu");
    let (main, cx) = open_window(cx, &root);
    let ran = record_actions(&main, cx);

    for name in ["run_me.sh", "alpha.txt"] {
        let release = open_menu_on_a_slow_volume(&main, cx, name, 720.);
        cx.simulate_keystrokes("down down right");
        let_the_volume_answer(&main, cx, release);

        let parent = submenu_rows(&main, cx)[0];
        assert_eq!(open_submenu(&main, cx), Some(parent), "{name}");
        assert_submenu_beside(cx, parent);

        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let ran = std::mem::take(&mut *ran.lock().unwrap());
        assert_eq!(ran, [ContextMenuAction::OpenWithDialog], "{name}");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
    }

    let _ = fs::remove_dir_all(&root);
}

// The pointer gets no event when the rows move under it: a hover kept there would leave the
// submenu of "Abrir com" open while the pointer is on "Executar".
#[cfg(target_os = "linux")]
#[gpui::test]
fn rows_that_move_under_the_pointer_drop_the_hover(cx: &mut TestAppContext) {
    let _xdg_lock = xdg_env_lock();
    let _clipboard = clipboard();
    let (root, _env) = fixture_with_an_application("hover_moves");
    let (main, cx) = open_window(cx, &root);

    let release = open_menu_on_a_slow_volume(&main, cx, "run_me.sh", 720.);
    let ix = hover_submenu_row(&main, cx);
    let pointer = menu_item_bounds(cx, &format!("context-menu-item-{ix}"));
    let_the_volume_answer(&main, cx, release);
    let parent = submenu_rows(&main, cx)[0];
    assert_eq!(hovered_rows(&main, cx), (None, None));
    assert_eq!(open_submenu(&main, cx), Some(parent));
    hover(cx, pointer + point(px(1.), px(0.)));
    assert_eq!(hovered_rows(&main, cx), (Some(ix), None));
    assert_eq!(open_submenu(&main, cx), None);
    cx.simulate_keystrokes("escape");

    // Nothing moves in the menu of a file that cannot be run, only in its submenu.
    let release = open_menu_on_a_slow_volume(&main, cx, "alpha.txt", 720.);
    let ix = hover_submenu_row(&main, cx);
    let_the_volume_answer(&main, cx, release);
    assert_eq!(hovered_rows(&main, cx), (Some(ix), None));
    assert_eq!(open_submenu(&main, cx), Some(ix));
    cx.simulate_keystrokes("escape");

    let release = open_menu_on_a_slow_volume(&main, cx, "alpha.txt", 720.);
    hover_submenu_row(&main, cx);
    let first = menu_item_bounds(cx, "context-menu-subitem-0");
    hover(cx, first);
    assert_eq!(hovered_rows(&main, cx), (None, Some(0)));
    let_the_volume_answer(&main, cx, release);
    assert_eq!(hovered_rows(&main, cx), (None, None));

    let _ = fs::remove_dir_all(&root);
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn the_focused_row_stays_in_view_when_rows_arrive_above_it(cx: &mut TestAppContext) {
    let _xdg_lock = xdg_env_lock();
    let _clipboard = clipboard();
    let (root, _env) = fixture_with_an_application("focus_in_view");
    for ix in 0..12 {
        add_application(&root, &format!("app{ix}"));
    }
    let (main, cx) = open_window(cx, &root);

    let release = open_menu_on_a_slow_volume(&main, cx, "run_me.sh", 200.);
    cx.simulate_keystrokes("up");
    let_the_volume_answer(&main, cx, release);
    let last = row_of_action(&main, cx, ContextMenuAction::Properties);
    assert_in_card(
        cx,
        "context-menu-card",
        &format!("context-menu-item-{last}"),
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    let release = open_menu_on_a_slow_volume(&main, cx, "run_me.sh", 130.);
    cx.simulate_keystrokes("down down right");
    let_the_volume_answer(&main, cx, release);
    let parent = submenu_rows(&main, cx)[0];
    assert_eq!(open_submenu(&main, cx), Some(parent));
    assert_in_card(
        cx,
        "context-menu-card",
        &format!("context-menu-item-{parent}"),
    );
    // The 13 applications and the separator come first.
    assert_in_card(cx, "context-submenu-card", "context-menu-subitem-14");

    let _ = fs::remove_dir_all(&root);
}
