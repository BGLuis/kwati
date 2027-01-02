//! Multi-selection, rubber-band, status size, and multi-item operations (#54).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use gpui::{
    black, font, point, px, size, AppContext as _, Bounds, Entity, Modifiers, MouseButton, Pixels,
    Point, TestAppContext, TextRun, VisualTestContext,
};
use kwati_core::{Entry, ListDensity, Location, SortColumn, ViewMode};
use kwati_gui::actions::operations::{
    clear_clipboard, copy_locations_to_clipboard, cut_location_set, cut_locations_to_clipboard,
    get_location_clipboard,
};
use kwati_gui::actions::register_keybindings;
use kwati_gui::components::register_text_input_keybindings;
use kwati_gui::layout::WINDOW_MIN_WIDTH;
use kwati_gui::state::AppState;
use kwati_gui::tokens::Fonts;
use kwati_gui::views::list_view::{GRID_GAP, GRID_PAD_X, GRID_TILE_HEIGHT, GRID_TILE_WIDTH};
use kwati_gui::views::{format_selection_summary, DialogKind, MainView, SettingsView};

/// How long gpui waits before it shows a tooltip (`TOOLTIP_SHOW_DELAY`).
const TOOLTIP_DELAY: Duration = Duration::from_millis(500);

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

fn press_at(cx: &mut VisualTestContext, pos: Point<Pixels>, button: MouseButton) {
    cx.simulate_mouse_move(pos, None, Modifiers::none());
    cx.simulate_mouse_down(pos, button, Modifiers::none());
    cx.simulate_mouse_up(pos, button, Modifiers::none());
    cx.run_until_parked();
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

/// Replaces the listing with `count` files, `file_000.txt` first.
fn list_files(main: &Entity<MainView>, cx: &mut VisualTestContext, count: usize) {
    let entries = (0..count)
        .map(|i| {
            let name = format!("file_{i:03}.txt");
            Entry::new(name.clone().into(), PathBuf::from("/tmp").join(name), false)
        })
        .collect();
    update_state(main, cx, |state| state.set_entries(entries));
}

fn update_state(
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

/// Positions of the selected entries in the listing.
fn selected_rows(main: &Entity<MainView>, cx: &mut VisualTestContext) -> Vec<usize> {
    main.read_with(cx, |main, cx| {
        let state = main.app_state.read(cx);
        (0..state.entries.len())
            .filter(|&ix| state.is_entry_selected(&state.entries[ix]))
            .collect()
    })
}

fn rows_after(main: &Entity<MainView>, cx: &mut VisualTestContext, keys: &str) -> Vec<usize> {
    cx.simulate_keystrokes(keys);
    selected_rows(main, cx)
}

fn rows(range: std::ops::RangeInclusive<usize>) -> Vec<usize> {
    range.collect()
}

#[gpui::test]
fn shift_home_and_end_extend_from_the_anchor(cx: &mut TestAppContext) {
    let root = fixture("shift_home_end");
    let (main, cx) = open_window(cx, &root);
    list_files(&main, cx, 100);
    let scrolled = |cx: &mut VisualTestContext| {
        main.read_with(cx, |main, cx| {
            let scroll = main.list.read(cx).scroll_handle.0.borrow();
            scroll.base_handle.offset().y
        })
    };

    assert_eq!(rows_after(&main, cx, "home"), [0]);
    let top = scrolled(cx);
    assert_eq!(rows_after(&main, cx, "shift-end"), rows(0..=99));
    assert!(scrolled(cx) < top, "the last row must come into view");
    assert_eq!(rows_after(&main, cx, "shift-home"), [0]);
    assert_eq!(scrolled(cx), top);

    // From the middle, both sides of the anchor, mixed with the arrows.
    update_state(&main, cx, |state| state.select_index(50));
    assert_eq!(rows_after(&main, cx, "shift-end"), rows(50..=99));
    assert_eq!(rows_after(&main, cx, "shift-up"), rows(50..=98));
    assert_eq!(rows_after(&main, cx, "shift-home"), rows(0..=50));
    assert_eq!(rows_after(&main, cx, "shift-down"), rows(1..=50));
    assert_eq!(rows_after(&main, cx, "shift-pagedown"), rows(21..=50));
    assert_eq!(
        rows_after(&main, cx, "shift-pagedown shift-pagedown"),
        rows(50..=61)
    );
    assert_eq!(rows_after(&main, cx, "shift-pageup"), rows(41..=50));

    // Only `Shift` alone extends.
    assert_eq!(rows_after(&main, cx, "secondary-shift-end"), [99]);
    assert_eq!(rows_after(&main, cx, "end home"), [0]);

    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn shift_keys_with_nothing_to_extend_from(cx: &mut TestAppContext) {
    let root = fixture("shift_nothing");
    let (main, cx) = open_window(cx, &root);
    let keys = ["shift-home", "shift-end", "shift-pageup", "shift-pagedown"];

    list_files(&main, cx, 0);
    for key in keys {
        assert!(rows_after(&main, cx, key).is_empty(), "{key}");
    }

    list_files(&main, cx, 1);
    for key in keys {
        assert_eq!(rows_after(&main, cx, key), [0], "{key}");
    }

    // With no selection, `Shift` changes nothing about where the key lands.
    list_files(&main, cx, 100);
    for key in keys {
        cx.simulate_keystrokes("escape");
        let alone = rows_after(&main, cx, key.trim_start_matches("shift-"));
        cx.simulate_keystrokes("escape");
        assert_eq!(rows_after(&main, cx, key), alone, "{key}");
    }

    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn the_moving_end_is_forgotten_when_the_selection_changes_another_way(cx: &mut TestAppContext) {
    let root = fixture("moving_end");
    let (main, cx) = open_window(cx, &root);
    let extend_10_to_15 = |cx: &mut VisualTestContext| {
        list_files(&main, cx, 100);
        update_state(&main, cx, |state| {
            state.select_index(10);
            state.select_range_to(15, false);
        });
    };

    // `Shift` with the mouse moves the same end as `Shift` with the keys.
    extend_10_to_15(cx);
    assert_eq!(rows_after(&main, cx, "shift-down"), rows(10..=16));

    extend_10_to_15(cx);
    update_state(&main, cx, |state| state.select_index(30));
    assert_eq!(rows_after(&main, cx, "shift-down"), [30, 31]);

    extend_10_to_15(cx);
    update_state(&main, cx, |state| {
        let row_5 = state.location_of(&state.entries[5]);
        state.toggle_select_location(row_5);
    });
    assert_eq!(rows_after(&main, cx, "shift-end"), rows(5..=99));

    // The rubber band leaves its anchor on the first row it touched.
    extend_10_to_15(cx);
    update_state(&main, cx, |state| state.select_indices(40..=45, None));
    assert_eq!(rows_after(&main, cx, "shift-down"), rows(40..=46));

    // One that added nothing to the selection it started with has no row to leave it on.
    extend_10_to_15(cx);
    update_state(&main, cx, |state| {
        let base = state.selection.locations().clone();
        state.select_indices([], Some(&base));
    });
    assert_eq!(rows_after(&main, cx, "shift-down"), rows(10..=11));

    // The last three rows of the selection leave the folder.
    extend_10_to_15(cx);
    update_state(&main, cx, |state| {
        let mut entries = state.entries.to_vec();
        entries.drain(13..=15);
        state.set_entries(entries);
    });
    assert_eq!(rows_after(&main, cx, "shift-down"), rows(10..=13));

    // Reversed, the anchor is the last selected row and the moving end the first.
    extend_10_to_15(cx);
    update_state(&main, cx, |state| {
        let mut entries = state.entries.to_vec();
        entries.reverse();
        state.set_entries(entries);
    });
    assert_eq!(selected_rows(&main, cx), rows(84..=89));
    assert_eq!(rows_after(&main, cx, "shift-up"), rows(83..=89));

    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn shift_moves_the_end_of_a_range_added_to_another_selection(cx: &mut TestAppContext) {
    let root = fixture("added_range");
    let (main, cx) = open_window(cx, &root);
    list_files(&main, cx, 100);
    let secondary = Modifiers::secondary_key();
    let secondary_shift = Modifiers {
        shift: true,
        ..secondary
    };

    for (key, last) in [("shift-down", 16), ("shift-up", 14), ("shift-pagedown", 35)] {
        cx.simulate_keystrokes("home");
        cx.run_until_parked();
        let (row_10, row_15) = (row_center(&main, cx, 10), row_center(&main, cx, 15));
        update_state(&main, cx, |state| state.select_index(50));
        click_at(cx, row_10, secondary);
        click_at(cx, row_15, secondary_shift);
        assert_eq!(selected_rows(&main, cx), [rows(10..=15), vec![50]].concat());

        assert_eq!(rows_after(&main, cx, key), rows(10..=last), "{key}");
    }

    let _ = fs::remove_dir_all(&root);
}

/// Lists 100 files and selects `first..=last`, as a click on `first` and `Shift` on `last` do.
fn select_range(main: &Entity<MainView>, cx: &mut VisualTestContext, first: usize, last: usize) {
    list_files(main, cx, 100);
    update_state(main, cx, |state| {
        state.select_index(first);
        state.select_range_to(last, false);
    });
}

fn toggle_row(main: &Entity<MainView>, cx: &mut VisualTestContext, ix: usize) {
    update_state(main, cx, |state| {
        let row = state.location_of(&state.entries[ix]);
        state.toggle_select_location(row);
    });
}

fn reload_without(main: &Entity<MainView>, cx: &mut VisualTestContext, gone: &[usize]) {
    update_state(main, cx, |state| {
        let mut entries = state.entries.to_vec();
        for &ix in gone.iter().rev() {
            entries.remove(ix);
        }
        state.set_entries(entries);
    });
}

#[gpui::test]
fn selecting_everything_does_not_move_the_ends_of_the_range(cx: &mut TestAppContext) {
    let root = fixture("select_all_ends");
    let (main, cx) = open_window(cx, &root);

    for (key, expected) in [
        ("shift-end", rows(10..=99)),
        ("shift-home", rows(0..=10)),
        ("shift-down", rows(10..=16)),
    ] {
        select_range(&main, cx, 10, 15);
        cx.simulate_keystrokes("ctrl-a");
        assert_eq!(rows_after(&main, cx, key), expected, "{key}");
    }

    // With nothing picked before, the range starts at the top.
    for (key, expected) in [
        ("shift-end", rows(0..=99)),
        ("shift-down", rows(0..=1)),
        ("shift-home", vec![0]),
    ] {
        cx.simulate_keystrokes("escape ctrl-a");
        assert_eq!(rows_after(&main, cx, key), expected, "{key}");
    }

    let shift = Modifiers {
        shift: true,
        ..Default::default()
    };
    cx.simulate_keystrokes("home");
    cx.run_until_parked();
    let (row_3, row_6) = (row_center(&main, cx, 3), row_center(&main, cx, 6));
    click_at(cx, row_3, Modifiers::none());
    cx.simulate_keystrokes("ctrl-a");
    click_at(cx, row_6, shift);
    assert_eq!(selected_rows(&main, cx), rows(3..=6));

    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn an_end_of_the_range_that_leaves_the_folder_goes_to_the_nearest_selected_entry(
    cx: &mut TestAppContext,
) {
    let root = fixture("lost_end");
    let (main, cx) = open_window(cx, &root);

    select_range(&main, cx, 10, 15);
    reload_without(&main, cx, &[10, 11]);
    assert_eq!(rows_after(&main, cx, "shift-down"), rows(10..=14));

    // Backwards, the end that `Shift` moves is the first row.
    select_range(&main, cx, 15, 10);
    reload_without(&main, cx, &[14, 15]);
    assert_eq!(rows_after(&main, cx, "shift-up"), rows(9..=13));

    select_range(&main, cx, 10, 15);
    reload_without(&main, cx, &[10, 15]);
    assert_eq!(rows_after(&main, cx, "shift-down"), rows(10..=14));

    list_files(&main, cx, 100);
    cx.simulate_keystrokes("escape");
    for ix in [20, 30, 40] {
        toggle_row(&main, cx, ix);
    }
    reload_without(&main, cx, &[40]);
    assert_eq!(rows_after(&main, cx, "shift-down"), rows(30..=31));

    // Nothing of the selection is left to extend.
    select_range(&main, cx, 10, 11);
    reload_without(&main, cx, &[10, 11]);
    assert_eq!(rows_after(&main, cx, "shift-down"), [0]);

    // A deletion that fails for some of the items takes the others out of the selection.
    select_range(&main, cx, 10, 15);
    update_state(&main, cx, |state| {
        let anchor = state.location_of(&state.entries[10]);
        state.selection.deselect(&anchor);
    });
    reload_without(&main, cx, &[10]);
    assert_eq!(rows_after(&main, cx, "shift-end"), rows(10..=98));

    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn shift_extends_from_the_entry_last_toggled(cx: &mut TestAppContext) {
    let root = fixture("toggled_anchor");
    let (main, cx) = open_window(cx, &root);
    let secondary = Modifiers::secondary_key();
    list_files(&main, cx, 100);
    let (row_2, row_8) = (row_center(&main, cx, 2), row_center(&main, cx, 8));

    for (key, expected) in [
        ("shift-down", rows(8..=9)),
        ("shift-up", rows(7..=8)),
        ("shift-pagedown", rows(8..=28)),
    ] {
        cx.simulate_keystrokes("home escape");
        cx.run_until_parked();
        click_at(cx, row_2, secondary);
        click_at(cx, row_8, secondary);
        assert_eq!(selected_rows(&main, cx), [2, 8]);
        assert_eq!(rows_after(&main, cx, key), expected, "{key}");

        cx.simulate_keystrokes("home escape");
        cx.run_until_parked();
        click_at(cx, row_8, secondary);
        click_at(cx, row_8, secondary);
        assert!(selected_rows(&main, cx).is_empty());
        assert_eq!(rows_after(&main, cx, key), expected, "{key} on nothing");
    }

    // A click on the only entry still selected picks it again, in the menu of the right button too.
    for button in [MouseButton::Left, MouseButton::Right] {
        cx.simulate_keystrokes("home escape");
        cx.run_until_parked();
        for row in [row_2, row_8, row_8] {
            click_at(cx, row, secondary);
        }
        press_at(cx, row_2, button);
        if button == MouseButton::Right {
            cx.simulate_keystrokes("escape");
        }
        assert_eq!(selected_rows(&main, cx), [2]);
        assert_eq!(
            rows_after(&main, cx, "shift-down"),
            rows(2..=3),
            "{button:?}"
        );
    }

    // A reload and a sort leave the anchor on the same file, selected or not.
    for is_selected in [true, false] {
        list_files(&main, cx, 100);
        cx.simulate_keystrokes("escape");
        toggle_row(&main, cx, 2);
        toggle_row(&main, cx, 8);
        if !is_selected {
            toggle_row(&main, cx, 8);
        }
        reload_without(&main, cx, &[0]);
        update_state(&main, cx, |state| {
            let mut entries = state.entries.to_vec();
            entries.reverse();
            state.set_entries(entries);
        });
        // The row of `file_008.txt` now.
        assert_eq!(rows_after(&main, cx, "shift-down"), rows(91..=92));
    }

    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn a_range_after_an_explicit_clear_starts_as_with_no_selection(cx: &mut TestAppContext) {
    let root = fixture("clear_anchor");
    let (main, cx) = open_window(cx, &root);
    let secondary = Modifiers::secondary_key();
    let row_3 = row_center(&main, cx, 3);
    let empty = row_center(&main, cx, 4) + point(px(0.), px(60.));

    for clear in ["escape", "left press", "right press"] {
        for (keys, expected) in [("shift-down", vec![0]), ("ctrl-a shift-end", rows(0..=4))] {
            click_at(cx, row_3, secondary);
            click_at(cx, row_3, secondary);
            assert!(selected_rows(&main, cx).is_empty());
            match clear {
                "left press" => press_at(cx, empty, MouseButton::Left),
                "right press" => {
                    press_at(cx, empty, MouseButton::Right);
                    cx.simulate_keystrokes("escape");
                }
                _ => cx.simulate_keystrokes("escape"),
            }
            assert_eq!(
                rows_after(&main, cx, keys),
                expected,
                "{keys} after {clear}"
            );
            cx.simulate_keystrokes("escape");
        }
    }

    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn shift_extends_from_the_rows_a_rubber_band_adds(cx: &mut TestAppContext) {
    let root = fixture("added_rubber_band");
    let (main, cx) = open_window(cx, &root);
    let secondary = Modifiers::secondary_key();
    let band = |cx: &mut VisualTestContext, from: Point<Pixels>, to: Point<Pixels>| {
        cx.simulate_mouse_move(from, None, secondary);
        cx.simulate_mouse_down(from, MouseButton::Left, secondary);
        cx.simulate_mouse_move(to, MouseButton::Left, secondary);
        cx.simulate_mouse_up(to, MouseButton::Left, secondary);
        cx.run_until_parked();
    };
    let (row_0, row_3) = (row_center(&main, cx, 0), row_center(&main, cx, 3));
    let empty = row_center(&main, cx, 4) + point(px(0.), px(40.));

    click_at(cx, row_0, Modifiers::none());
    band(cx, empty, row_3);
    assert_eq!(selected_rows(&main, cx), [0, 3, 4]);
    assert_eq!(rows_after(&main, cx, "shift-up"), [3]);

    // One that touches nothing keeps the selection, and the range starts at its first row.
    for _ in 0..5 {
        click_at(cx, row_0, Modifiers::none());
        click_at(cx, row_3, secondary);
        band(cx, empty, empty + point(px(30.), px(20.)));
        assert_eq!(selected_rows(&main, cx), [0, 3]);
        assert_eq!(rows_after(&main, cx, "shift-down"), rows(0..=1));
    }

    let _ = fs::remove_dir_all(&root);
}

/// Center of the tile at `ix` in the first row of a grid that is not grouped.
fn first_row_tile_center(
    main: &Entity<MainView>,
    cx: &mut VisualTestContext,
    ix: usize,
) -> Point<Pixels> {
    main.read_with(cx, |main, cx| {
        let list = main.list.read(cx);
        assert!(ix < list.grid_columns());
        let bounds = list.scroll_handle.0.borrow().base_handle.bounds();
        bounds.origin
            + point(
                GRID_PAD_X + (GRID_TILE_WIDTH + GRID_GAP) * ix as f32 + GRID_TILE_WIDTH / 2.,
                GRID_GAP / 2. + GRID_TILE_HEIGHT / 2.,
            )
    })
}

#[gpui::test]
fn the_grid_extends_from_the_same_anchor_as_the_list(cx: &mut TestAppContext) {
    let root = fixture("grid_anchor");
    let (main, cx) = open_window(cx, &root);

    for is_grouped in [false, true] {
        update_state(&main, cx, |state| {
            state.set_view_mode(ViewMode::Grid);
            if is_grouped {
                state.toggle_group_items();
            }
        });
        list_files(&main, cx, 100);
        assert_eq!(
            main.read_with(cx, |main, cx| main.app_state.read(cx).is_grouped_grid()),
            is_grouped
        );

        cx.simulate_keystrokes("escape");
        if !is_grouped {
            let [tile_1, tile_3] = [1, 3].map(|ix| first_row_tile_center(&main, cx, ix));
            for tile in [tile_1, tile_3, tile_3] {
                click_at(cx, tile, Modifiers::secondary_key());
            }
            click_at(cx, tile_1, Modifiers::none());
            assert_eq!(rows_after(&main, cx, "shift-right"), rows(1..=2));
            cx.simulate_keystrokes("escape");
        }

        toggle_row(&main, cx, 20);
        toggle_row(&main, cx, 80);
        assert_eq!(rows_after(&main, cx, "shift-right"), rows(80..=81));

        cx.simulate_keystrokes("escape");
        toggle_row(&main, cx, 20);
        toggle_row(&main, cx, 20);
        assert_eq!(rows_after(&main, cx, "shift-right"), rows(20..=21));

        update_state(&main, cx, |state| state.select_index(50));
        cx.simulate_keystrokes("ctrl-a");
        assert_eq!(rows_after(&main, cx, "shift-end"), rows(50..=99));

        select_range(&main, cx, 10, 15);
        reload_without(&main, cx, &[10]);
        assert_eq!(rows_after(&main, cx, "shift-right"), rows(10..=15));
    }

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

#[gpui::test]
fn a_rubber_band_selects_what_a_sort_puts_under_it(cx: &mut TestAppContext) {
    let root = fixture("rubber_band_sort");
    let (main, cx) = open_window(cx, &root);
    let start = row_center(&main, cx, 4) + point(px(0.), px(40.));
    let end = row_center(&main, cx, 3);
    cx.simulate_mouse_move(start, None, Modifiers::none());
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::none());
    assert_eq!(selected_names(&main, cx), ["charlie.txt", "delta.txt"]);

    update_state(&main, cx, |state| {
        state.toggle_sort(SortColumn::Name);
    });
    // The pointer has not moved since.
    assert_eq!(selected_names(&main, cx), ["bravo.txt", "alpha.txt"]);
    cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
    assert_eq!(selected_names(&main, cx), ["bravo.txt", "alpha.txt"]);

    update_state(&main, cx, |state| {
        state.toggle_sort(SortColumn::Name);
    });
    assert_eq!(
        selected_names(&main, cx),
        ["alpha.txt", "bravo.txt"],
        "a rectangle that is gone selects nothing more"
    );

    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn a_rubber_band_ends_when_another_folder_opens(cx: &mut TestAppContext) {
    let root = fixture("rubber_band_navigation");
    for name in ["one.txt", "two.txt", "three.txt", "four.txt"] {
        fs::write(root.join("sub").join(name), "").unwrap();
    }
    let (main, cx) = open_window(cx, &root);
    let start = row_center(&main, cx, 4) + point(px(0.), px(40.));
    let end = row_center(&main, cx, 1);
    cx.simulate_mouse_move(start, None, Modifiers::none());
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::none());
    assert_eq!(selected_names(&main, cx).len(), 4);

    update_state(&main, cx, |state| {
        state.navigate_to(Location::Local(root.join("sub")));
    });
    assert_eq!(
        main.read_with(cx, |main, cx| main.app_state.read(cx).entries.len()),
        4
    );
    assert!(selected_names(&main, cx).is_empty());
    let end = end + point(px(6.), px(6.));
    cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
    assert!(selected_names(&main, cx).is_empty());

    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn a_rubber_band_does_not_select_a_deleted_file_again(cx: &mut TestAppContext) {
    let root = fixture("rubber_band_deletion");
    let (main, cx) = open_window(cx, &root);
    let secondary = Modifiers::secondary_key();
    for (row, modifiers) in [(1, Modifiers::none()), (2, secondary)] {
        let row = row_center(&main, cx, row);
        click_at(cx, row, modifiers);
        cx.run_until_parked();
    }

    let start = row_center(&main, cx, 4) + point(px(0.), px(40.));
    let end = row_center(&main, cx, 4);
    cx.simulate_mouse_move(start, None, secondary);
    cx.simulate_mouse_down(start, MouseButton::Left, secondary);
    cx.simulate_mouse_move(end, MouseButton::Left, secondary);
    assert_eq!(
        selected_names(&main, cx),
        ["alpha.txt", "bravo.txt", "delta.txt"]
    );

    fs::remove_file(root.join("alpha.txt")).unwrap();
    update_state(&main, cx, AppState::reload_entries);
    cx.simulate_mouse_up(end, MouseButton::Left, secondary);
    // The other files moved up, out of the rectangle.
    assert_eq!(selected_names(&main, cx), ["bravo.txt"]);
    assert_eq!(
        main.read_with(cx, |main, cx| main.app_state.read(cx).selection.len()),
        1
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
        cx.new(|cx| SettingsView::new(main.app_state.clone(), cx))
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

/// A failure message of exactly 200 characters, whose last word appears nowhere else.
fn long_message() -> String {
    let mut message = "Passwords cannot be saved: ".to_string();
    while message.len() < 190 {
        message.push_str("credential store unavailable, ");
    }
    message.truncate(190);
    message.push_str(" endofline");
    assert_eq!(message.chars().count(), 200);
    message
}

fn set_status(main: &Entity<MainView>, cx: &mut VisualTestContext, message: &str) {
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state.set_status(message);
            cx.notify();
        });
    });
    cx.run_until_parked();
}

fn select_three(main: &Entity<MainView>, cx: &mut VisualTestContext) {
    let first = row_center(main, cx, 1);
    let last = row_center(main, cx, 3);
    click_at(cx, first, Modifiers::none());
    click_at(cx, last, Modifiers::shift());
    assert_eq!(selected_names(main, cx).len(), 3);
}

fn bounds_of(cx: &mut VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} was not drawn"))
}

/// Where the tooltip holding exactly `text` was drawn, if one is open.
fn tooltip_bounds(cx: &mut VisualTestContext, text: &str) -> Option<Bounds<Pixels>> {
    cx.debug_bounds(format!("tooltip: {text}").leak())
}

fn hover_status_message(cx: &mut VisualTestContext) {
    let message = bounds_of(cx, "status-message");
    cx.simulate_mouse_move(message.center(), None, Modifiers::none());
    cx.executor().advance_clock(TOOLTIP_DELAY);
    cx.run_until_parked();
}

#[gpui::test]
fn a_long_message_does_not_cover_the_selection(cx: &mut TestAppContext) {
    let root = fixture("status_overlap");
    let (main, cx) = open_window(cx, &root);
    let message = long_message();

    for width in [px(1280.), WINDOW_MIN_WIDTH] {
        cx.simulate_resize(size(width, px(720.)));
        main.update(cx, |main, cx| {
            main.app_state.update(cx, |state, cx| {
                state.clear_status();
                cx.notify();
            });
        });
        select_three(&main, cx);
        let count_alone = bounds_of(cx, "status-item-count");
        let summary_alone = bounds_of(cx, "status-selection");

        set_status(&main, cx, &message);
        let count = bounds_of(cx, "status-item-count");
        let summary = bounds_of(cx, "status-selection");
        let shown = bounds_of(cx, "status-message");

        assert_eq!(count, count_alone, "the item count moved at {width}");
        assert_eq!(summary, summary_alone, "the summary moved at {width}");
        assert!(count.right() < summary.left());
        assert!(
            !summary.intersects(&shown) && summary.right() < shown.left(),
            "at {width} the message {shown:?} covers the selection {summary:?}"
        );
        assert!(
            shown.right() <= width && shown.size.width > px(100.),
            "at {width} the message is not readable: {shown:?}"
        );
    }

    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn a_long_file_name_does_not_cut_a_short_message(cx: &mut TestAppContext) {
    let root = fixture("status_long_name");
    let long_name = format!("aaa {}.txt", "nome comprido ".repeat(8));
    fs::write(root.join(&long_name), "a").unwrap();
    let (main, cx) = open_window(cx, &root);
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state.view_mode = ViewMode::Grid;
            cx.notify();
        });
    });
    cx.simulate_resize(size(WINDOW_MIN_WIDTH, px(720.)));
    set_status(&main, cx, "Copied 1 item(s)");
    let alone = bounds_of(cx, "status-message").size;

    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            let path = Location::Local(root.join(&long_name));
            state.select_location(path);
            cx.notify();
        });
    });
    cx.run_until_parked();

    assert_eq!(selected_names(&main, cx), [long_name]);
    assert_eq!(bounds_of(cx, "status-message").size, alone);

    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn view_details_with_no_room_left_disappear_whole(cx: &mut TestAppContext) {
    let root = fixture("status_details");
    let (main, cx) = open_window(cx, &root);
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state.view_mode = ViewMode::Grid;
            cx.notify();
        });
    });

    for width in [px(1280.), WINDOW_MIN_WIDTH] {
        cx.simulate_resize(size(width, px(720.)));
        let window = Bounds::new(point(px(0.), px(0.)), size(width, px(720.)));

        set_status(&main, cx, "ok");
        let details = bounds_of(cx, "status-view-details");
        assert!(details.top() >= bounds_of(cx, "status-message").top() - px(1.));
        assert!(details.bottom() <= window.bottom() && details.size.width > px(150.));

        set_status(&main, cx, &long_message());
        let details = bounds_of(cx, "status-view-details");
        assert!(
            !details.intersects(&window),
            "at {width} a stub of the view details is left: {details:?}"
        );
    }

    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn the_tooltip_holds_the_whole_message(cx: &mut TestAppContext) {
    let root = fixture("status_tooltip");
    let (main, cx) = open_window(cx, &root);
    let message = long_message();

    for width in [px(1280.), WINDOW_MIN_WIDTH] {
        cx.simulate_resize(size(width, px(720.)));
        set_status(&main, cx, &message);
        hover_status_message(cx);

        let tooltip = tooltip_bounds(cx, &message)
            .unwrap_or_else(|| panic!("no tooltip with the whole message at {width}"));
        assert!(
            tooltip.left() >= px(0.)
                && tooltip.top() >= px(0.)
                && tooltip.right() <= width
                && tooltip.bottom() <= px(720.),
            "at {width} the tooltip leaves the window: {tooltip:?}"
        );
        let single_line = cx.update(|window, cx| {
            let run = TextRun {
                len: message.len(),
                font: font(Fonts::get(cx).sans),
                color: black(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            window
                .text_system()
                .shape_line(message.clone().into(), px(13.), &[run], None)
                .width
        });
        let lines = (single_line / tooltip.size.width).ceil();
        assert!(
            tooltip.size.height >= px(13.) * lines,
            "at {width} {lines} lines of text do not fit in the tooltip: {tooltip:?}"
        );

        cx.simulate_mouse_move(point(px(1.), px(1.)), None, Modifiers::none());
        cx.run_until_parked();
        assert_eq!(tooltip_bounds(cx, &message), None);
    }

    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn the_tooltip_never_keeps_a_message_that_was_replaced(cx: &mut TestAppContext) {
    let root = fixture("status_tooltip_replaced");
    let (main, cx) = open_window(cx, &root);

    set_status(&main, cx, "first message in the status bar");
    hover_status_message(cx);
    assert!(tooltip_bounds(cx, "first message in the status bar").is_some());

    set_status(&main, cx, "other message in the status bar");
    assert_eq!(tooltip_bounds(cx, "first message in the status bar"), None);
    hover_status_message(cx);
    assert!(tooltip_bounds(cx, "other message in the status bar").is_some());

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
