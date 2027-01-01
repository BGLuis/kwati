use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    point, px, size, AppContext as _, Entity, Modifiers, MouseButton, TestAppContext,
    VisualTestContext,
};
use kwati_core::{
    is_trash_browsing_supported, list_trash, purge_trash_items, trash, Confirmed, FixedOffset,
    ListDensity, Location, NaiveDate, SortDirection, TrashItem,
};
use kwati_gui::actions::register_keybindings;
use kwati_gui::components::register_text_input_keybindings;
use kwati_gui::motion::INSTANT;
use kwati_gui::state::{AppState, TrashSortColumn};
use kwati_gui::views::dialogs::confirm_empty_trash_message;
use kwati_gui::views::settings_view::SettingsView;
use kwati_gui::views::trash_view::deleted_text;
use kwati_gui::views::{DialogKind, MainView};

fn normalize_test_dir(raw: PathBuf) -> PathBuf {
    let canon = raw.canonicalize().unwrap_or(raw);
    #[cfg(windows)]
    {
        let s = canon.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    canon
}

struct TrashFixture {
    root: PathBuf,
}

impl TrashFixture {
    fn new(name: &str) -> Self {
        let raw =
            std::env::temp_dir().join(format!("kwati_gui_trash_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&raw);
        fs::create_dir_all(&raw).unwrap();
        let root = normalize_test_dir(raw);
        Self { root }
    }
}

impl Drop for TrashFixture {
    fn drop(&mut self) {
        if is_trash_browsing_supported() {
            if let Ok(items) = list_trash() {
                let ours: Vec<TrashItem> = items
                    .into_iter()
                    .filter(|item| item.original_parent == self.root)
                    .collect();
                if !ours.is_empty() {
                    let _ = purge_trash_items(&ours, Confirmed::user_confirmed());
                }
            }
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn open_window<'a>(
    cx: &'a mut TestAppContext,
    dir: &std::path::Path,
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

#[gpui::test]
fn sidebar_opens_system_trash_when_browsing_unsupported(cx: &mut TestAppContext) {
    let fixture = TrashFixture::new("macos_open");
    let (main, cx) = open_window(cx, &fixture.root);

    let system_opened = Arc::new(AtomicBool::new(false));
    let flag = system_opened.clone();
    main.update(cx, |main, cx| {
        main.sidebar.update(cx, |sidebar, cx| {
            sidebar.open_trash_with(
                false,
                move || {
                    flag.store(true, Ordering::SeqCst);
                    Ok(())
                },
                cx,
            );
        });
    });
    cx.run_until_parked();

    assert!(system_opened.load(Ordering::SeqCst));
    let trash_active = main.read_with(cx, |main, cx| main.app_state.read(cx).trash_active);
    assert!(!trash_active, "in-app trash view must stay closed on macOS");

    main.update(cx, |main, cx| {
        main.sidebar.update(cx, |sidebar, cx| {
            sidebar.open_trash_with(
                false,
                || Err(std::io::Error::other("finder unavailable")),
                cx,
            );
        });
    });
    cx.run_until_parked();
    let status = main.read_with(cx, |main, cx| {
        main.app_state
            .read(cx)
            .status_message
            .clone()
            .unwrap_or_default()
    });
    assert!(status.contains("Não foi possível abrir a lixeira do sistema"));
}

#[cfg(any(
    target_os = "windows",
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    )
))]
#[gpui::test]
fn trash_view_restores_selected_item_to_original_folder(cx: &mut TestAppContext) {
    let fixture = TrashFixture::new("gui_restore");
    let file = fixture.root.join("restorable.txt");
    fs::write(&file, b"gui payload").unwrap();
    trash(&file).unwrap();
    assert!(!file.exists());

    let (main, cx) = open_window(cx, &fixture.root);

    main.update(cx, |main, cx| {
        main.sidebar
            .update(cx, |sidebar, cx| sidebar.open_trash(cx));
    });
    cx.run_until_parked();

    let (trash_active, addr_text, item) = main.read_with(cx, |main, cx| {
        let state = main.app_state.read(cx);
        let addr = main
            .header
            .read(cx)
            .address_input
            .read(cx)
            .text()
            .to_string();
        let item = state
            .trash_items
            .iter()
            .find(|i| i.original_path() == file)
            .cloned();
        (state.trash_active, addr, item)
    });
    assert!(trash_active);
    assert_eq!(addr_text, "Lixeira");
    let item = item.expect("trashed item should appear in TrashView");
    assert_eq!(item.original_parent, fixture.root);
    assert!(item.deleted_at().is_some());

    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state.select_trash_only(item.id.clone());
            cx.notify();
        });
        main.trash
            .update(cx, |trash, cx| trash.restore_selected(cx));
    });
    cx.run_until_parked();

    assert_eq!(fs::read(&file).unwrap(), b"gui payload");
    let still_in_trash = main.read_with(cx, |main, cx| {
        main.app_state
            .read(cx)
            .trash_items
            .iter()
            .any(|i| i.id == item.id)
    });
    assert!(!still_in_trash, "restored item should leave the trash view");

    // Returning to the original folder shows the restored file.
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, _| {
            assert!(state.go_back());
        });
    });
    cx.run_until_parked();

    let (trash_active, restored_listed) = main.read_with(cx, |main, cx| {
        let state = main.app_state.read(cx);
        (
            state.trash_active,
            state.entries.iter().any(|e| e.name() == "restorable.txt"),
        )
    });
    assert!(!trash_active);
    assert!(restored_listed);
}

#[cfg(any(
    target_os = "windows",
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    )
))]
#[gpui::test]
fn trash_view_restore_conflict_shows_both_names_and_changes_nothing(cx: &mut TestAppContext) {
    let fixture = TrashFixture::new("gui_conflict");
    let file = fixture.root.join("clash.txt");
    fs::write(&file, b"trashed version").unwrap();
    trash(&file).unwrap();
    fs::write(&file, b"existing version").unwrap();

    let (main, cx) = open_window(cx, &fixture.root);
    main.update(cx, |main, cx| {
        main.sidebar
            .update(cx, |sidebar, cx| sidebar.open_trash(cx));
    });
    cx.run_until_parked();

    let item = main
        .read_with(cx, |main, cx| {
            main.app_state
                .read(cx)
                .trash_items
                .iter()
                .find(|i| i.original_path() == file)
                .cloned()
        })
        .expect("trashed item should appear in TrashView");

    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state.select_trash_only(item.id.clone());
            cx.notify();
        });
        main.trash
            .update(cx, |trash, cx| trash.restore_selected(cx));
    });
    cx.run_until_parked();

    let (dialog, status, still_in_trash) = main.read_with(cx, |main, cx| {
        let state = main.app_state.read(cx);
        (
            main.dialogs.read(cx).current_dialog.clone(),
            state.status_message.clone().unwrap_or_default(),
            state.trash_items.iter().any(|i| i.id == item.id),
        )
    });

    assert_eq!(
        dialog,
        DialogKind::RestoreConflict {
            item_name: "clash.txt".to_string(),
            destination: file.clone(),
        }
    );
    assert!(status.contains("clash.txt"));
    assert!(status.contains(&file.display().to_string()));
    assert_eq!(fs::read(&file).unwrap(), b"existing version");
    assert!(still_in_trash);
}

#[cfg(any(
    target_os = "windows",
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    )
))]
#[gpui::test]
fn empty_trash_requires_confirmation_and_cancel_keeps_items(cx: &mut TestAppContext) {
    let fixture = TrashFixture::new("gui_empty");
    let first = fixture.root.join("first.txt");
    let second = fixture.root.join("second.txt");
    fs::write(&first, b"one").unwrap();
    fs::write(&second, b"two").unwrap();
    trash(&first).unwrap();
    trash(&second).unwrap();

    let (main, cx) = open_window(cx, &fixture.root);
    main.update(cx, |main, cx| {
        main.sidebar
            .update(cx, |sidebar, cx| sidebar.open_trash(cx));
    });
    cx.run_until_parked();

    // Scope the view's items to this fixture so parallel tests / host trash items are untouched.
    let our_items: Vec<TrashItem> = main.read_with(cx, |main, cx| {
        main.app_state
            .read(cx)
            .trash_items
            .iter()
            .filter(|item| item.original_parent == fixture.root)
            .cloned()
            .collect()
    });
    assert_eq!(our_items.len(), 2);

    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state.set_trash_items(our_items.clone());
            cx.notify();
        });
        main.trash
            .update(cx, |trash, cx| trash.request_empty_trash(cx));
    });
    cx.run_until_parked();

    let dialog = main.read_with(cx, |main, cx| main.dialogs.read(cx).current_dialog.clone());
    assert!(matches!(
        &dialog,
        DialogKind::ConfirmEmptyTrash { items } if items.len() == 2
    ));
    assert!(confirm_empty_trash_message(2).contains("não pode ser desfeita"));

    // Pressing Enter must never confirm Empty Trash.
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let still_open = main.read_with(cx, |main, cx| {
        matches!(
            main.dialogs.read(cx).current_dialog,
            DialogKind::ConfirmEmptyTrash { .. }
        )
    });
    assert!(still_open);

    // Cancelling (Escape) closes the dialog and keeps every item.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    let after_cancel_dialog =
        main.read_with(cx, |main, cx| main.dialogs.read(cx).current_dialog.clone());
    assert_eq!(after_cancel_dialog, DialogKind::None);
    let listed = list_trash().unwrap();
    assert!(our_items
        .iter()
        .all(|ours| listed.iter().any(|item| item.id == ours.id)));

    // Confirming via the button handler purges the items.
    main.update(cx, |main, cx| {
        main.trash
            .update(cx, |trash, cx| trash.request_empty_trash(cx));
    });
    cx.run_until_parked();
    main.update(cx, |main, cx| {
        main.dialogs
            .update(cx, |dialogs, cx| dialogs.confirm_empty_trash(cx));
    });
    cx.run_until_parked();

    let after_confirm_dialog =
        main.read_with(cx, |main, cx| main.dialogs.read(cx).current_dialog.clone());
    assert_eq!(after_confirm_dialog, DialogKind::None);
    let remaining = list_trash().unwrap();
    assert!(our_items
        .iter()
        .all(|ours| !remaining.iter().any(|item| item.id == ours.id)));
}

#[cfg(all(
    unix,
    not(target_os = "macos"),
    not(target_os = "ios"),
    not(target_os = "android")
))]
#[gpui::test]
fn emptying_the_trash_reports_its_result_after_its_dialog_is_closed(cx: &mut TestAppContext) {
    use kwati_gui::views::dialogs::DialogsView;

    let root = std::env::temp_dir().join(format!("kwati_gui_closed_empty_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    // An item is purged beside its `.trashinfo`, so this folder stands for the system trash.
    let (info, files) = (root.join("Trash/info"), root.join("Trash/files"));
    fs::create_dir_all(&info).unwrap();
    fs::create_dir_all(&files).unwrap();
    let item = |name: &str| TrashItem {
        id: info.join(format!("{name}.trashinfo")).into(),
        name: name.into(),
        original_parent: root.clone(),
        time_deleted: 100,
    };
    let (removable, missing) = (item("removable.txt"), item("missing.txt"));
    let trashed = files.join("removable.txt");
    fs::write(&trashed, "vanish").unwrap();
    fs::write(&removable.id, "[Trash Info]\n").unwrap();

    let items = vec![removable, missing.clone()];
    let state = cx.new(|_| {
        let mut state = AppState::new(Location::Local(root.clone()));
        state.set_trash_items(items.clone());
        state
    });
    let dialogs = cx.new(|cx| DialogsView::new(state.clone(), cx));
    dialogs.update(cx, |dialogs, cx| {
        dialogs.open_confirm_empty_trash(items, cx);
        dialogs.confirm_empty_trash(cx);
        dialogs.close(cx);
        dialogs.open_new_folder(root.clone(), cx);
    });
    assert!(trashed.exists(), "the trash was emptied before the close");
    cx.run_until_parked();

    assert!(!trashed.exists());
    state.read_with(cx, |state, _| {
        assert_eq!(*state.trash_items, vec![missing]);
        let status = state.status_message.as_deref().unwrap_or_default();
        assert!(
            status.contains("Deleted 1 item(s) from trash") && status.contains("missing.txt"),
            "{status:?}"
        );
    });
    assert!(matches!(
        dialogs.read_with(cx, |dialogs, _| dialogs.current_dialog.clone()),
        DialogKind::NewFolder { error: None, .. }
    ));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn trash_sorting_and_selection_work_in_app_state() {
    let mut state = AppState::new(Location::Local(PathBuf::from("/tmp")));
    let items = vec![
        TrashItem {
            id: "1".into(),
            name: "zeta.txt".into(),
            original_parent: PathBuf::from("/b"),
            time_deleted: 100,
        },
        TrashItem {
            id: "2".into(),
            name: "alpha.txt".into(),
            original_parent: PathBuf::from("/a"),
            time_deleted: 300,
        },
        TrashItem {
            id: "3".into(),
            name: "mid.txt".into(),
            original_parent: PathBuf::from("/c"),
            time_deleted: 200,
        },
    ];
    state.set_trash_items(items);

    state.toggle_trash_sort(TrashSortColumn::Name);
    assert_eq!(state.trash_sort_direction, SortDirection::Ascending);
    let names: Vec<String> = state.trash_items.iter().map(|i| i.display_name()).collect();
    assert_eq!(names, vec!["alpha.txt", "mid.txt", "zeta.txt"]);

    state.select_trash_index(0);
    state.select_trash_range_to(2, false);
    assert_eq!(state.trash_selection.len(), 3);

    state.toggle_trash_item("2".into());
    assert_eq!(state.trash_selection.len(), 2);

    state.clear_trash_selection();
    assert!(state.trash_selection.is_empty());
}

#[test]
fn apply_empty_trash_result_removes_purged_items_and_reports_partial_failures() {
    use kwati_core::{PurgeTrashFailure, PurgeTrashReport};
    use kwati_gui::actions::apply_empty_trash_result;

    let mut state = AppState::new(Location::Local(PathBuf::from("/tmp")));
    let locked = TrashItem {
        id: "locked".into(),
        name: "tucaVR-180".into(),
        original_parent: PathBuf::from("/home/user"),
        time_deleted: 300,
    };
    let removable = TrashItem {
        id: "ok".into(),
        name: "notes.txt".into(),
        original_parent: PathBuf::from("/home/user"),
        time_deleted: 200,
    };
    state.set_trash_items(vec![locked.clone(), removable.clone()]);

    let report = PurgeTrashReport {
        purged_ids: vec![removable.id.clone()],
        failed: vec![PurgeTrashFailure {
            item: locked.clone(),
            message: "Permission denied (os error 13)".to_string(),
            kind: std::io::ErrorKind::PermissionDenied,
        }],
    };

    let err = apply_empty_trash_result(&mut state, report).unwrap_err();
    assert!(err.contains("Deleted 1 item(s) from trash"));
    assert!(err.contains("tucaVR-180"));
    assert!(err.contains("Permission denied"));
    assert_eq!(state.trash_items.len(), 1);
    assert_eq!(state.trash_items[0].id, locked.id);
    assert_eq!(state.status_message.as_deref(), Some(err.as_str()));
}

#[cfg(any(
    target_os = "windows",
    all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    )
))]
#[gpui::test]
fn trash_view_selection_animates_uniform_list_and_enter_restores(cx: &mut TestAppContext) {
    let fixture = TrashFixture::new("gui_motion_enter");
    let file = fixture.root.join("enter_restore.txt");
    fs::write(&file, b"keyboard restore").unwrap();
    trash(&file).unwrap();

    let (main, cx) = open_window(cx, &fixture.root);
    main.update(cx, |main, cx| {
        main.sidebar
            .update(cx, |sidebar, cx| sidebar.open_trash(cx));
    });
    cx.run_until_parked();

    let trash_view = main.read_with(cx, |m, _| m.trash.clone());
    let item = main
        .read_with(cx, |main, cx| {
            main.app_state
                .read(cx)
                .trash_items
                .iter()
                .find(|i| i.original_path() == file)
                .cloned()
        })
        .expect("trashed item should appear in TrashView");

    // Idle frame must not schedule animation frames.
    let idle_before = trash_view.read_with(cx, |v, _| v.animation_frame_requests());
    trash_view.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    let idle_after = trash_view.read_with(cx, |v, _| v.animation_frame_requests());
    assert_eq!(
        idle_after, idle_before,
        "idle TrashView must not call request_animation_frame"
    );

    // Selecting a row starts SelectBg from 0.0 and schedules animation frames from inside uniform_list.
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state.select_trash_only(item.id.clone());
            cx.notify();
        });
    });
    cx.run_until_parked();

    let reqs_after_select = trash_view.read_with(cx, |v, _| v.animation_frame_requests());
    assert!(
        reqs_after_select > idle_after,
        "selecting a row in uniform_list must schedule an animation frame"
    );
    let mid_val = trash_view.read_with(cx, |v, _| {
        v.row_select_value(&item.id, Instant::now(), false)
    });
    assert!(
        mid_val < 0.99,
        "SelectBg must fade from 0.0 instead of snapping to 1.0, got {mid_val}"
    );

    // Once INSTANT has elapsed and one pump runs, settled selection stops requesting frames.
    std::thread::sleep(INSTANT + Duration::from_millis(20));
    trash_view.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    let settled_reqs = trash_view.read_with(cx, |v, _| v.animation_frame_requests());
    trash_view.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    assert_eq!(
        trash_view.read_with(cx, |v, _| v.animation_frame_requests()),
        settled_reqs,
        "settled TrashView must stop requesting animation frames"
    );

    // Pressing Enter while TrashView is focused restores the selected item.
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(fs::read(&file).unwrap(), b"keyboard restore");
}

// The trash scrollbar stays in the 6 px gutter so rows answer across their whole width.
#[gpui::test]
fn the_whole_width_of_a_trash_row_selects_it_when_trash_scrolls(cx: &mut TestAppContext) {
    let fixture = TrashFixture::new("row_beside_scrollbar");
    let (main, cx) = open_window(cx, &fixture.root);
    let items: Vec<TrashItem> = (0..60)
        .map(|ix| TrashItem {
            id: format!("item-{ix:02}").into(),
            name: format!("trashed_{ix:02}.txt").into(),
            original_parent: fixture.root.clone(),
            time_deleted: 1_700_000_000 + ix,
        })
        .collect();
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state.trash_active = true;
            state.set_trash_items(items);
            cx.notify();
        });
    });
    cx.run_until_parked();

    let (bounds, offset_fn) = main.read_with(cx, |m, cx| {
        let handle = m.trash.read(cx).scroll_handle.clone();
        let bounds = handle.0.borrow().base_handle.bounds();
        (bounds, handle)
    });
    let y = bounds.top() + px(12.);
    let click = |cx: &mut VisualTestContext, pos| {
        cx.simulate_mouse_move(pos, None, Modifiers::none());
        cx.simulate_mouse_down(pos, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(pos, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
    };

    click(cx, point(bounds.right() - px(7.), y));
    let selected: Vec<String> = main.read_with(cx, |m, cx| {
        m.app_state
            .read(cx)
            .trash_selection
            .iter()
            .map(|id| id.to_string_lossy().into_owned())
            .collect()
    });
    assert_eq!(selected, ["item-00"]);
    assert_eq!(offset_fn.0.borrow().base_handle.offset().y, px(0.));

    click(cx, point(bounds.right() - px(5.), bounds.center().y));
    assert!(
        offset_fn.0.borrow().base_handle.offset().y < px(0.),
        "a click beside the trash row is on the scrollbar"
    );
}

/// Opens the trash with `item-00` to `item-59`, which the real trash has no part in.
fn show_trash_rows(main: &Entity<MainView>, cx: &mut VisualTestContext) {
    main.update_in(cx, |main, window, cx| {
        main.app_state.update(cx, |state, cx| {
            state.trash_active = true;
            state.clear_trash_selection();
            state.set_trash_items(
                (0..60)
                    .map(|ix| TrashItem {
                        id: format!("item-{ix:02}").into(),
                        name: format!("trashed_{ix:02}.txt").into(),
                        original_parent: PathBuf::from("/a"),
                        time_deleted: ix,
                    })
                    .collect(),
            );
            cx.notify();
        });
        main.trash.read(cx).focus_handle.focus(window);
    });
    cx.run_until_parked();
}

fn change_trash(
    main: &Entity<MainView>,
    cx: &mut VisualTestContext,
    change: impl FnOnce(&mut AppState),
) {
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            change(state);
            cx.notify();
        })
    });
    cx.run_until_parked();
}

fn trash_rows_after(main: &Entity<MainView>, cx: &mut VisualTestContext, keys: &str) -> Vec<usize> {
    cx.simulate_keystrokes(keys);
    main.read_with(cx, |main, cx| {
        let state = main.app_state.read(cx);
        (0..state.trash_items.len())
            .filter(|&ix| state.trash_selection.contains(&state.trash_items[ix].id))
            .collect()
    })
}

fn rows(range: std::ops::RangeInclusive<usize>) -> Vec<usize> {
    range.collect()
}

#[gpui::test]
fn shift_extends_the_trash_selection_with_the_keys(cx: &mut TestAppContext) {
    let fixture = TrashFixture::new("shift_keys");
    let (main, cx) = open_window(cx, &fixture.root);
    show_trash_rows(&main, cx);

    change_trash(&main, cx, |state| state.select_trash_index(30));
    for (key, expected) in [
        ("shift-down", rows(30..=31)),
        ("shift-down", rows(30..=32)),
        ("shift-up", rows(30..=31)),
        ("shift-pagedown", rows(30..=51)),
        ("shift-end", rows(30..=59)),
        ("shift-home", rows(0..=30)),
        ("shift-pagedown", rows(20..=30)),
        ("shift-pageup", rows(0..=30)),
        ("end", vec![59]),
        ("shift-up", rows(58..=59)),
    ] {
        assert_eq!(trash_rows_after(&main, cx, key), expected, "{key}");
    }

    let offset = |cx: &mut VisualTestContext| {
        main.read_with(cx, |main, cx| {
            let scroll = main.trash.read(cx).scroll_handle.0.borrow();
            scroll.base_handle.offset().y
        })
    };
    cx.simulate_keystrokes("home");
    cx.run_until_parked();
    assert_eq!(offset(cx), px(0.));
    cx.simulate_keystrokes("shift-end");
    cx.run_until_parked();
    assert!(offset(cx) < px(0.), "the last row must come into view");

    change_trash(&main, cx, |state| state.set_trash_items(Vec::new()));
    for key in ["shift-down", "shift-up", "shift-end", "shift-pagedown"] {
        assert!(trash_rows_after(&main, cx, key).is_empty(), "{key}");
    }
}

// The same anchor as in a folder.
#[gpui::test]
fn the_trash_extends_from_the_item_last_picked(cx: &mut TestAppContext) {
    let fixture = TrashFixture::new("shift_anchor");
    let (main, cx) = open_window(cx, &fixture.root);

    show_trash_rows(&main, cx);
    change_trash(&main, cx, |state| {
        state.toggle_trash_item("item-02".into());
        state.toggle_trash_item("item-08".into());
    });
    assert_eq!(trash_rows_after(&main, cx, "shift-down"), rows(8..=9));

    show_trash_rows(&main, cx);
    change_trash(&main, cx, |state| {
        state.toggle_trash_item("item-02".into());
        state.toggle_trash_item("item-08".into());
        state.toggle_trash_item("item-08".into());
    });
    assert_eq!(trash_rows_after(&main, cx, "shift-pagedown"), rows(8..=28));

    assert_eq!(
        trash_rows_after(&main, cx, "ctrl-a shift-end"),
        rows(8..=59)
    );

    // With the mouse: a click on the only item still selected picks it again, and Escape leaves
    // nothing to extend from.
    show_trash_rows(&main, cx);
    let origin = main.read_with(cx, |main, cx| {
        let scroll = main.trash.read(cx).scroll_handle.0.borrow();
        scroll.base_handle.bounds().origin
    });
    let click = |cx: &mut VisualTestContext, ix: usize, modifiers: Modifiers| {
        let position = origin + point(px(80.), px(24.) * ix as f32 + px(12.));
        cx.simulate_mouse_move(position, None, modifiers);
        cx.simulate_mouse_down(position, MouseButton::Left, modifiers);
        cx.simulate_mouse_up(position, MouseButton::Left, modifiers);
        cx.run_until_parked();
    };
    let toggle_5_and_twice_8 = |cx: &mut VisualTestContext| {
        cx.simulate_keystrokes("home escape");
        cx.run_until_parked();
        for ix in [5, 8, 8] {
            click(cx, ix, Modifiers::secondary_key());
        }
    };
    toggle_5_and_twice_8(cx);
    click(cx, 5, Modifiers::none());
    assert_eq!(trash_rows_after(&main, cx, "shift-down"), rows(5..=6));
    toggle_5_and_twice_8(cx);
    click(cx, 5, Modifiers::secondary_key());
    assert_eq!(trash_rows_after(&main, cx, "escape shift-down"), [0]);

    for (first, last, gone, key, expected) in [
        (10, 15, 10, "shift-down", rows(10..=15)),
        (15, 10, 15, "shift-up", rows(9..=14)),
        (10, 15, 15, "shift-down", rows(10..=15)),
    ] {
        show_trash_rows(&main, cx);
        change_trash(&main, cx, |state| {
            state.select_trash_index(first);
            state.select_trash_range_to(last, false);
            let mut items = state.trash_items.to_vec();
            items.remove(gone);
            state.set_trash_items(items);
        });
        assert_eq!(
            trash_rows_after(&main, cx, key),
            expected,
            "{first} to {last} without {gone}"
        );
    }
}

#[gpui::test]
fn comfortable_density_applies_to_trash_rows_and_scrollbar(cx: &mut TestAppContext) {
    let fixture = TrashFixture::new("density");
    let (main, cx) = open_window(cx, &fixture.root);
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state.trash_active = true;
            state.set_trash_items(
                (0..60)
                    .map(|i| TrashItem {
                        id: format!("{i:02}").into(),
                        name: format!("item_{i:02}.txt").into(),
                        original_parent: PathBuf::from("/a"),
                        time_deleted: i,
                    })
                    .collect(),
            );
            cx.notify();
        });
    });
    cx.run_until_parked();
    let trash_view = main.read_with(cx, |main, _| main.trash.clone());
    trash_view.update(cx, |view, cx| {
        let handle = view.scroll_handle.0.borrow().base_handle.clone();
        handle.set_offset(point(px(0.), px(-24. * 10.)));
        cx.notify();
    });
    cx.run_until_parked();

    main.update(cx, |main, cx| {
        cx.new(|cx| SettingsView::new(main.app_state.clone(), cx))
            .update(cx, |view, cx| {
                view.set_list_density(ListDensity::Comfortable, cx)
            })
            .unwrap()
    });
    cx.run_until_parked();

    trash_view.read_with(cx, |view, _| {
        let handle = view.scroll_handle.0.borrow();
        assert_eq!(
            handle.last_item_size.unwrap().contents.height,
            px(28. * 60.)
        );
        assert_eq!(handle.base_handle.offset().y, px(-28. * 10.));
        assert_eq!(view.scrollbar_state.current_offset, 10);
    });

    let track = trash_view.read_with(cx, |view, _| view.scrollbar_drag.borrow().track_bounds);
    let track_end = point(track.center().x, track.bottom() - px(1.));
    cx.simulate_mouse_move(track_end, None, Modifiers::none());
    cx.simulate_mouse_down(track_end, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(track_end, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    trash_view.read_with(cx, |view, _| {
        let handle = view.scroll_handle.0.borrow().base_handle.clone();
        assert_eq!(
            handle.offset().y,
            handle.bounds().size.height - px(28. * 60.)
        );
    });
}

#[test]
fn an_item_trashed_at_night_keeps_its_local_day() {
    let tz = FixedOffset::west_opt(3 * 3600).unwrap();
    let day = |day| NaiveDate::from_ymd_opt(2026, 12, day).unwrap();
    let mut item = TrashItem {
        id: "1".into(),
        name: "notes.txt".into(),
        original_parent: PathBuf::from("/docs"),
        time_deleted: 1_797_121_800, // 2026-12-13 00:30 UTC
    };
    assert_eq!(deleted_text(&item, day(12), &tz), "Hoje 21:30");
    assert_eq!(deleted_text(&item, day(13), &tz), "Ontem 21:30");
    assert_eq!(deleted_text(&item, day(14), &tz), "12 dez 2026");

    item.time_deleted = -1;
    assert_eq!(deleted_text(&item, day(12), &tz), "—");
}
