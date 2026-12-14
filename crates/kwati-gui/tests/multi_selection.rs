//! Multi-selection, rubber-band, status size, and multi-item operations (#54).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use gpui::{
    point, px, size, AppContext as _, Entity, Modifiers, MouseButton, Pixels, Point,
    TestAppContext, VisualTestContext,
};
use kwati_core::{Entry, ListDensity, Location, ViewMode};
use kwati_gui::actions::operations::{
    clear_clipboard, copy_locations_to_clipboard, cut_location_set, cut_locations_to_clipboard,
    get_location_clipboard,
};
use kwati_gui::actions::register_keybindings;
use kwati_gui::components::register_text_input_keybindings;
use kwati_gui::state::AppState;
use kwati_gui::views::{format_selection_summary, DialogKind, MainView};

fn clipboard() -> MutexGuard<'static, ()> {
    static CLIPBOARD_IN_USE: Mutex<()> = Mutex::new(());
    let guard = CLIPBOARD_IN_USE.lock().unwrap_or_else(|e| e.into_inner());
    clear_clipboard();
    guard
}

fn fixture(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("kwati_test_multi_{name}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::write(root.join("alpha.txt"), "aaaa").unwrap(); // 4 bytes
    fs::write(root.join("bravo.txt"), "bbbbbb").unwrap(); // 6 bytes
    fs::write(root.join("charlie.txt"), "cccccccccc").unwrap(); // 10 bytes
    fs::write(root.join("delta.txt"), "dd").unwrap(); // 2 bytes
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

fn selected_names(main: &Entity<MainView>, cx: &mut VisualTestContext) -> Vec<String> {
    main.read_with(cx, |main, cx| {
        let state = main.app_state.read(cx);
        state
            .selection
            .selected_in_order(&state.entries)
            .into_iter()
            .map(|entry| entry.name().to_string_lossy().into_owned())
            .collect()
    })
}

fn click_at(cx: &mut VisualTestContext, pos: Point<Pixels>, modifiers: Modifiers) {
    cx.simulate_mouse_move(pos, None, modifiers);
    cx.simulate_mouse_down(pos, MouseButton::Left, modifiers);
    cx.simulate_mouse_up(pos, MouseButton::Left, modifiers);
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
        assert!(
            bounds.size.width > px(0.) && bounds.size.height > px(0.),
            "list has no painted bounds: {bounds:?}"
        );
        point(
            bounds.left() + px(80.),
            bounds.top() + row_h * (ix as f32) + row_h / 2.0 + offset.y,
        )
    })
}

fn list_bounds(main: &Entity<MainView>, cx: &mut VisualTestContext) -> gpui::Bounds<Pixels> {
    main.read_with(cx, |main, cx| {
        main.list
            .read(cx)
            .scroll_handle
            .0
            .borrow()
            .base_handle
            .bounds()
    })
}

#[gpui::test]
fn ctrl_a_selects_all_and_escape_clears_selection(cx: &mut TestAppContext) {
    let root = fixture("ctrl_a_escape");
    let (main, cx) = open_window(cx, &root);

    cx.simulate_keystrokes("ctrl-a");
    assert_eq!(
        selected_names(&main, cx),
        ["sub", "alpha.txt", "bravo.txt", "charlie.txt", "delta.txt"]
    );

    cx.simulate_keystrokes("escape");
    assert!(selected_names(&main, cx).is_empty());

    // Ctrl-A inside the address bar selects text, not files.
    main.update_in(cx, |main, window, cx| {
        main.header
            .update(cx, |header, cx| header.focus_address(window, cx))
    });
    cx.simulate_keystrokes("ctrl-a");
    assert!(selected_names(&main, cx).is_empty());

    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn ctrl_click_toggles_and_shift_click_selects_range_from_anchor(cx: &mut TestAppContext) {
    let root = fixture("modifiers");
    let (main, cx) = open_window(cx, &root);

    let secondary = Modifiers::secondary_key();
    let shift = Modifiers {
        shift: true,
        ..Default::default()
    };

    // Entries: 0=sub, 1=alpha.txt, 2=bravo.txt, 3=charlie.txt, 4=delta.txt
    let p1 = row_center(&main, cx, 1);
    let p3 = row_center(&main, cx, 3);
    let p4 = row_center(&main, cx, 4);

    // Click row 1 (alpha.txt) -> anchor=1
    click_at(cx, p1, Modifiers::none());
    assert_eq!(selected_names(&main, cx), ["alpha.txt"]);

    // Ctrl/Cmd-click row 3 (charlie.txt) -> toggles on, anchor moves to 3
    click_at(cx, p3, secondary);
    assert_eq!(selected_names(&main, cx), ["alpha.txt", "charlie.txt"]);

    // Ctrl/Cmd-click row 1 again -> toggles off
    click_at(cx, p1, secondary);
    assert_eq!(selected_names(&main, cx), ["charlie.txt"]);

    // Click row 1 (alpha.txt) to set anchor=1, then Shift-click row 3 -> range [1..=3]
    click_at(cx, p1, Modifiers::none());
    click_at(cx, p3, shift);
    assert_eq!(
        selected_names(&main, cx),
        ["alpha.txt", "bravo.txt", "charlie.txt"]
    );

    // Shift-click row 4 while anchor stays at row 1 -> range [1..=4]
    click_at(cx, p4, shift);
    assert_eq!(
        selected_names(&main, cx),
        ["alpha.txt", "bravo.txt", "charlie.txt", "delta.txt"]
    );

    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn rubber_band_drag_selects_exact_touched_rows(cx: &mut TestAppContext) {
    let root = fixture("rubber_band");
    let (main, cx) = open_window(cx, &root);

    let bounds = list_bounds(&main, cx);
    let r2 = row_center(&main, cx, 2);
    let r3 = row_center(&main, cx, 3);
    // Start in empty space below row 4 (index 4 is the last row out of 5).
    let empty_y = row_center(&main, cx, 4).y + px(40.);
    let start = point(bounds.left() + px(40.), empty_y);
    let drag_end = point(bounds.left() + px(220.), r2.y);

    cx.simulate_mouse_move(start, None, Modifiers::none());
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        point(start.x + px(6.), r3.y),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.simulate_mouse_move(drag_end, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(drag_end, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();

    assert_eq!(
        selected_names(&main, cx),
        ["bravo.txt", "charlie.txt", "delta.txt"]
    );

    let _ = fs::remove_dir_all(&root);
}

// Rows end 6 px before the sheet's edge, and the pointer in that gap is on empty space.
#[gpui::test]
fn the_gap_beside_the_rows_acts_as_empty_space(cx: &mut TestAppContext) {
    let root = fixture("row_gutter");
    let (main, cx) = open_window(cx, &root);
    for view_mode in [ViewMode::Details, ViewMode::CompactList] {
        main.update(cx, |main, cx| {
            main.app_state.update(cx, |state, cx| {
                state.set_view_mode(view_mode);
                cx.notify();
            })
        });
        cx.run_until_parked();
        let bounds = list_bounds(&main, cx);
        let y = |cx: &mut VisualTestContext, ix| row_center(&main, cx, ix).y;

        for (gap, row) in [
            (bounds.left() + px(5.), bounds.left() + px(7.)),
            (bounds.right() - px(5.), bounds.right() - px(7.)),
        ] {
            let y1 = y(cx, 1);
            click_at(cx, point(row, y1), Modifiers::none());
            cx.run_until_parked();
            assert_eq!(selected_names(&main, cx), ["alpha.txt"], "{view_mode:?}");
            click_at(cx, point(gap, y1), Modifiers::none());
            cx.run_until_parked();
            assert!(selected_names(&main, cx).is_empty(), "{view_mode:?}");

            // A rubber band may start there, and selects the rows it crosses.
            let y3 = y(cx, 3);
            let end = point(bounds.center().x, y3);
            let start = point(gap, y1);
            cx.simulate_mouse_move(start, None, Modifiers::none());
            cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::none());
            assert_eq!(
                selected_names(&main, cx),
                ["alpha.txt", "bravo.txt", "charlie.txt"],
                "{view_mode:?}"
            );
            // Pulled back into the gap, it crosses no row any more.
            let back = point(gap, y3);
            cx.simulate_mouse_move(back, MouseButton::Left, Modifiers::none());
            assert!(selected_names(&main, cx).is_empty(), "{view_mode:?}");
            cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
            cx.run_until_parked();
            cx.simulate_mouse_move(point(row, y1), None, Modifiers::none());
            cx.simulate_mouse_down(point(gap, y1), MouseButton::Right, Modifiers::none());
            cx.run_until_parked();
            assert!(
                selected_names(&main, cx).is_empty(),
                "a right click there opens the folder's menu, not the row's"
            );
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
        }
    }
    let _ = fs::remove_dir_all(&root);
}

// The scrollbar shares the sheet's edge with the rows and must not take their clicks.
#[gpui::test]
fn the_whole_width_of_a_row_selects_it_when_the_list_scrolls(cx: &mut TestAppContext) {
    let root = fixture("row_beside_scrollbar");
    for ix in 0..60 {
        fs::write(root.join(format!("extra_{ix:02}.txt")), "").unwrap();
    }
    let (main, cx) = open_window(cx, &root);
    let bounds = list_bounds(&main, cx);
    let y = row_center(&main, cx, 15).y;
    click_at(cx, point(bounds.right() - px(7.), y), Modifiers::none());
    cx.run_until_parked();
    assert_eq!(selected_names(&main, cx), ["extra_10.txt"]);
    let offset = |cx: &mut VisualTestContext| {
        main.read_with(cx, |m, cx| {
            m.list
                .read(cx)
                .scroll_handle
                .0
                .borrow()
                .base_handle
                .offset()
                .y
        })
    };
    assert_eq!(offset(cx), px(0.));

    click_at(cx, point(bounds.right() - px(5.), y), Modifiers::none());
    cx.run_until_parked();
    assert!(
        offset(cx) < px(0.),
        "a click beside the row is on the scrollbar"
    );
    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn rubber_band_drag_selects_exact_touched_rows_in_comfortable_density(cx: &mut TestAppContext) {
    let root = fixture("rubber_band_comfortable");
    let (main, cx) = open_window(cx, &root);
    main.update(cx, |main, cx| {
        main.settings
            .update(cx, |view, cx| {
                view.set_list_density(ListDensity::Comfortable, cx)
            })
            .unwrap()
    });
    cx.run_until_parked();

    let bounds = list_bounds(&main, cx);
    let start = point(bounds.left() + px(40.), bounds.top() + px(28. * 5. + 20.));
    // Inside row 2 at 28 px, but inside row 3 if the rows were still hit at 24 px.
    let end = point(bounds.left() + px(220.), bounds.top() + px(28. * 2. + 22.));

    cx.simulate_mouse_move(start, None, Modifiers::none());
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        point(start.x + px(6.), start.y - px(30.)),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();

    assert_eq!(
        selected_names(&main, cx),
        ["bravo.txt", "charlie.txt", "delta.txt"]
    );

    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn three_selected_entries_report_count_and_total_size(cx: &mut TestAppContext) {
    let root = fixture("status_size");
    let (main, cx) = open_window(cx, &root);

    let p1 = row_center(&main, cx, 1);
    let p3 = row_center(&main, cx, 3);
    let shift = Modifiers {
        shift: true,
        ..Default::default()
    };

    click_at(cx, p1, Modifiers::none());
    click_at(cx, p3, shift);

    let (count, total_size) = main.read_with(cx, |main, cx| {
        let state = main.app_state.read(cx);
        (state.selected_count(), state.selected_total_size())
    });
    assert_eq!(count, 3);
    assert_eq!(total_size, 4 + 6 + 10);
    assert_eq!(
        format_selection_summary(count, total_size),
        "3 selecionados (20 B)"
    );

    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn three_selected_entries_copy_paste_and_prompt_once_on_delete(cx: &mut TestAppContext) {
    let root = fixture("multi_ops");
    let _clipboard = clipboard();
    let (main, cx) = open_window(cx, &root);

    let p1 = row_center(&main, cx, 1);
    let p3 = row_center(&main, cx, 3);
    let shift = Modifiers {
        shift: true,
        ..Default::default()
    };

    click_at(cx, p1, Modifiers::none());
    click_at(cx, p3, shift);

    // Copy 3 items and paste into sub/
    cx.simulate_keystrokes("ctrl-c");
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, _| {
            state.navigate_to(Location::Local(root.join("sub")))
        })
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-v");
    cx.run_until_parked();

    assert!(root.join("sub/alpha.txt").exists());
    assert!(root.join("sub/bravo.txt").exists());
    assert!(root.join("sub/charlie.txt").exists());

    // Select all 3 copied files inside sub/ and press Delete -> asks once with all 3 targets.
    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_keystrokes("delete");
    let asked = main.read_with(cx, |main, cx| main.dialogs.read(cx).current_dialog.clone());
    match asked {
        DialogKind::ConfirmTrash { locations } | DialogKind::ConfirmDelete { locations } => {
            assert_eq!(locations.len(), 3);
        }
        other => panic!("expected single confirmation dialog for 3 items, got {other:?}"),
    }

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn large_directory_selection_lookups_total_size_and_cut_cache() {
    let _clipboard = clipboard();
    let dir = PathBuf::from("/tmp/kwati_large_selection_in_memory");
    let mut state = AppState::new(Location::Local(dir.clone()));

    let entries: Vec<Entry> = (0..5_000usize)
        .map(|i| {
            let is_dir = i % 10 == 0;
            let name = format!("item_{i:04}");
            let mut entry = Entry::new(name.clone().into(), dir.join(&name), is_dir);
            if !is_dir {
                entry = entry.with_size((i as u64) + 1);
            }
            entry
        })
        .collect();
    let total_all_files: u64 = entries
        .iter()
        .filter(|e| !e.is_dir())
        .filter_map(|e| e.size)
        .sum();
    state.set_entries(entries);

    assert_eq!(state.selected_index(), None);
    assert_eq!(state.selected_total_size(), 0);
    assert!(state.entry_by_path(&dir.join("item_4321")).is_some());

    let rev_0 = state.selection.revision();
    state.select_index(4_321);
    assert!(state.selection.revision() > rev_0);
    assert_eq!(state.selected_index(), Some(4_321));
    assert_eq!(state.selected_total_size(), 4_322);

    state.select_range_to(4_325, false);
    assert_eq!(state.selected_count(), 5);
    assert_eq!(state.selected_index(), Some(4_321));
    // 4321..=4325 are all non-dirs (none divisible by 10): sizes 4322..=4326
    assert_eq!(
        state.selected_total_size(),
        4_322 + 4_323 + 4_324 + 4_325 + 4_326
    );

    state.select_all_entries();
    assert_eq!(state.selected_count(), 5_000);
    assert_eq!(state.selected_index(), Some(0));
    assert_eq!(state.selected_total_size(), total_all_files);

    let locs = state.selected_locations();
    copy_locations_to_clipboard(locs.clone());
    assert!(get_location_clipboard().is_some());
    assert!(cut_location_set().is_none());

    cut_locations_to_clipboard(locs.clone());
    assert!(get_location_clipboard().is_some());
    let set_1 = cut_location_set().expect("cut set should be cached");
    let set_2 = cut_location_set().expect("cut set should be shared via Arc");
    assert!(std::sync::Arc::ptr_eq(&set_1, &set_2));
    assert_eq!(set_1.len(), 5_000);
    assert!(set_1.contains(&locs[0]));
    assert!(set_1.contains(&locs[4_999]));

    clear_clipboard();
    assert!(get_location_clipboard().is_none());
    assert!(cut_location_set().is_none());
}
