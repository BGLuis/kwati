//! Tests for Details, CompactList, and Grid view modes, shortcuts, virtualization,
//! 2D keyboard navigation, mouse/rubber-band selection, and status bar metadata.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use gpui::{
    point, px, size, AppContext as _, Entity, ListOffset, Modifiers, MouseButton, MouseDownEvent,
    MouseUpEvent, Pixels, Point, ScrollDelta, ScrollWheelEvent, TestAppContext, VisualTestContext,
};
use kwati_core::grouping::{
    local_today, sort_entries_grouped_with_date, system_time_to_local_date,
};
use kwati_core::{
    format_date, Entry, FixedOffset, ListDensity, Local, Location, MotionPreference, NaiveDate,
    Settings, SortColumn, SortDirection, ViewMode, DEFAULT_GRID_ICON_SIZE, DEFAULT_LIST_ICON_SIZE,
    GRID_ICON_SIZE_STEP, LIST_ICON_SIZE_STEP, MAX_GRID_ICON_SIZE, MAX_LIST_ICON_SIZE,
    MIN_GRID_ICON_SIZE, MIN_LIST_ICON_SIZE,
};
use kwati_gui::actions::register_keybindings;
use kwati_gui::components::{register_text_input_keybindings, IconName};
use kwati_gui::state::{AppState, PreparedListing};
use kwati_gui::tokens::{size as token_size, Fonts, BODY_SIZE};
use kwati_gui::views::list_view::{
    fit_two_line_label, grid_columns_for_width, COMPACT_ROW_HEIGHT, GRID_GAP, GRID_PAD_X,
    GRID_ROW_HEIGHT, GRID_TILE_HEIGHT, GRID_TILE_WIDTH, GROUP_HEADER_FIRST_HEIGHT,
};
use kwati_gui::views::settings_view::SettingsView;
use kwati_gui::views::{format_status_selection_metadata, MainView};

fn fixture(name: &str, count: usize) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "kwati_test_viewmodes_{name}_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("a_sub")).unwrap();
    for i in 0..count {
        fs::write(
            root.join(format!("file_{:02}.txt", i)),
            format!("payload_{i}"),
        )
        .unwrap();
    }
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
    cx.run_until_parked();
}

fn right_click_at(cx: &mut VisualTestContext, pos: Point<Pixels>) {
    cx.simulate_mouse_move(pos, None, Modifiers::none());
    cx.simulate_mouse_down(pos, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(pos, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
}

fn grid_tile_center(
    main: &Entity<MainView>,
    cx: &mut VisualTestContext,
    ix: usize,
) -> Point<Pixels> {
    main.read_with(cx, |main, cx| {
        let list = main.list.read(cx);
        let cols = list.grid_columns().max(1);
        let row = ix / cols;
        let col = ix % cols;
        let scroll = list.scroll_handle.0.borrow();
        let bounds = scroll.base_handle.bounds();
        let offset = scroll.base_handle.offset();
        assert!(
            bounds.size.width > px(0.) && bounds.size.height > px(0.),
            "grid has no painted bounds: {bounds:?}"
        );
        point(
            bounds.left()
                + GRID_PAD_X
                + (GRID_TILE_WIDTH + GRID_GAP) * (col as f32)
                + GRID_TILE_WIDTH / 2.0,
            bounds.top()
                + GRID_ROW_HEIGHT * (row as f32)
                + GRID_GAP / 2.0
                + GRID_TILE_HEIGHT / 2.0
                + offset.y,
        )
    })
}

fn compact_row_center(
    main: &Entity<MainView>,
    cx: &mut VisualTestContext,
    ix: usize,
) -> Point<Pixels> {
    main.read_with(cx, |main, cx| {
        let list = main.list.read(cx);
        let scroll = list.scroll_handle.0.borrow();
        let bounds = scroll.base_handle.bounds();
        let offset = scroll.base_handle.offset();
        point(
            bounds.left() + px(80.),
            bounds.top() + COMPACT_ROW_HEIGHT * (ix as f32) + COMPACT_ROW_HEIGHT / 2.0 + offset.y,
        )
    })
}

#[test]
fn grid_columns_for_width_calculations() {
    assert_eq!(grid_columns_for_width(px(0.)), 4);
    assert_eq!(grid_columns_for_width(px(100.)), 1);
    assert_eq!(grid_columns_for_width(px(200.)), 1);
    // 480 px minus 24 px padding = 456 px -> 4 * 104 + 3 * 8 = 440 px <= 456 px
    assert_eq!(grid_columns_for_width(px(480.)), 4);
    // 524 px minus 24 px padding = 500 px -> 4 columns
    assert_eq!(grid_columns_for_width(px(524.)), 4);
    // 800 px minus 24 px padding = 776 px -> 7 * 104 + 6 * 8 = 776 px -> 7 columns
    assert_eq!(grid_columns_for_width(px(800.)), 7);
}

#[test]
fn status_bar_metadata_when_size_and_date_columns_hidden() {
    let tz = FixedOffset::west_opt(3 * 3600).unwrap();
    let mut state = AppState::new(Location::Local(PathBuf::from("/tmp")));
    let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(86400 * 365 + 3600 * 14);
    let dir = Entry::new(OsString::from("docs"), PathBuf::from("/tmp/docs"), true)
        .with_modified(modified);
    let file = Entry::new(
        OsString::from("report.txt"),
        PathBuf::from("/tmp/report.txt"),
        false,
    )
    .with_size(2048)
    .with_modified(modified);
    state.set_entries(vec![dir.clone(), file.clone()]);

    // Details mode already shows Size and Modified columns, so no extra metadata is needed.
    assert_eq!(state.view_mode, ViewMode::Details);
    assert_eq!(format_status_selection_metadata(&state, &tz), "");

    // Grid and CompactList surface sort state when nothing is selected, and entry details on single selection.
    for mode in [ViewMode::Grid, ViewMode::CompactList] {
        state.set_view_mode(mode);
        state.clear_selection();
        assert_eq!(
            format_status_selection_metadata(&state, &tz),
            "Ordenação: Nome ▲"
        );

        state.select_index(1);
        assert_eq!(
            format_status_selection_metadata(&state, &tz),
            "report.txt · 2,0 KB · 01 jan 1971 11:00"
        );

        state.select_index(0);
        assert_eq!(
            format_status_selection_metadata(&state, &tz),
            "docs · Pasta · 01 jan 1971 11:00"
        );

        state.select_all_entries();
        assert_eq!(
            format_status_selection_metadata(&state, &tz),
            "Ordenação: Nome ▲"
        );
    }

    state.clear_selection();
    state.set_sort(SortColumn::Size, SortDirection::Descending);
    state.show_hidden = true;
    assert_eq!(
        format_status_selection_metadata(&state, &tz),
        "Ordenação: Tamanho ▼ · Ocultos"
    );
}

#[gpui::test]
fn settings_view_mode_persists_and_loads(cx: &mut TestAppContext) {
    let dir = fixture("persist", 2);
    let settings_file = dir.join("settings.toml");

    let state = cx.new(|_| {
        AppState::new(Location::Local(dir.clone())).with_settings_path(Some(settings_file.clone()))
    });
    let settings_view = cx.new(|cx| SettingsView::new(state.clone(), cx));

    settings_view.update(cx, |view, cx| {
        view.set_view_mode(ViewMode::Grid, cx).unwrap();
    });
    state.read_with(cx, |s, _| {
        assert_eq!(s.view_mode, ViewMode::Grid);
        assert_eq!(s.settings.view_mode, ViewMode::Grid);
    });

    let (disk, warnings) = Settings::load_from(&settings_file).unwrap();
    assert!(warnings.is_empty());
    assert_eq!(disk.view_mode, ViewMode::Grid);

    // Reloading into a fresh AppState restores the persisted view mode.
    let mut restored = AppState::new(Location::Local(dir.clone()));
    restored.load_settings_from(&settings_file).unwrap();
    assert_eq!(restored.view_mode, ViewMode::Grid);

    settings_view.update(cx, |view, cx| {
        view.reset_to_defaults(None, cx).unwrap();
    });
    state.read_with(cx, |s, _| {
        assert_eq!(s.view_mode, ViewMode::Details);
        assert_eq!(s.settings.view_mode, ViewMode::Details);
    });

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn shortcuts_and_header_switcher_switch_view_modes(cx: &mut TestAppContext) {
    let dir = fixture("shortcuts", 6);
    let (main, cx) = open_window(cx, &dir);

    main.read_with(cx, |main, cx| {
        assert_eq!(main.app_state.read(cx).view_mode, ViewMode::Details);
        assert_eq!(main.list.read(cx).row_height, token_size::ROW);
    });

    // Ctrl+2 -> Grid
    cx.simulate_keystrokes("ctrl-2");
    cx.run_until_parked();
    main.read_with(cx, |main, cx| {
        assert_eq!(main.app_state.read(cx).view_mode, ViewMode::Grid);
        assert_eq!(main.list.read(cx).row_height, GRID_ROW_HEIGHT);
        assert!(main.list.read(cx).grid_columns() >= 1);
    });

    // Ctrl+3 -> CompactList
    cx.simulate_keystrokes("ctrl-3");
    cx.run_until_parked();
    main.read_with(cx, |main, cx| {
        assert_eq!(main.app_state.read(cx).view_mode, ViewMode::CompactList);
        assert_eq!(main.list.read(cx).row_height, COMPACT_ROW_HEIGHT);
    });

    // Ctrl+1 -> Details
    cx.simulate_keystrokes("ctrl-1");
    cx.run_until_parked();
    main.read_with(cx, |main, cx| {
        assert_eq!(main.app_state.read(cx).view_mode, ViewMode::Details);
        assert_eq!(main.list.read(cx).row_height, token_size::ROW);
    });

    // Clicking HeaderView switcher segments updates AppState and ListView
    let grid_btn = cx
        .debug_bounds("#view-mode-grid")
        .expect("#view-mode-grid bounds");
    click_at(cx, grid_btn.center(), Modifiers::none());
    main.read_with(cx, |main, cx| {
        assert_eq!(main.app_state.read(cx).view_mode, ViewMode::Grid);
        assert_eq!(main.list.read(cx).row_height, GRID_ROW_HEIGHT);
    });

    let compact_btn = cx
        .debug_bounds("#view-mode-compact")
        .expect("#view-mode-compact bounds");
    click_at(cx, compact_btn.center(), Modifiers::none());
    main.read_with(cx, |main, cx| {
        assert_eq!(main.app_state.read(cx).view_mode, ViewMode::CompactList);
        assert_eq!(main.list.read(cx).row_height, COMPACT_ROW_HEIGHT);
    });

    let details_btn = cx
        .debug_bounds("#view-mode-details")
        .expect("#view-mode-details bounds");
    click_at(cx, details_btn.center(), Modifiers::none());
    main.read_with(cx, |main, cx| {
        assert_eq!(main.app_state.read(cx).view_mode, ViewMode::Details);
        assert_eq!(main.list.read(cx).row_height, token_size::ROW);
    });

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn grid_mode_keyboard_navigation_2d_arrows_and_shift_selection(cx: &mut TestAppContext) {
    // 1 folder ("a_sub") + 9 files ("file_00.txt"..="file_08.txt") = 10 entries.
    let dir = fixture("grid_keynav", 9);
    let (main, cx) = open_window(cx, &dir);

    cx.simulate_keystrokes("ctrl-2");
    cx.run_until_parked();

    let cols = main.read_with(cx, |main, cx| main.list.read(cx).grid_columns());
    assert_eq!(
        cols, 4,
        "1024px window with default sidebar & preview yields 4 grid columns"
    );

    // Down from no selection selects index 0 ("a_sub")
    cx.simulate_keystrokes("down");
    assert_eq!(selected_names(&main, cx), ["a_sub"]);

    // Up on row 0 stays on row 0
    cx.simulate_keystrokes("up");
    assert_eq!(selected_names(&main, cx), ["a_sub"]);

    // Right moves across columns
    cx.simulate_keystrokes("right");
    assert_eq!(selected_names(&main, cx), ["file_00.txt"]);
    cx.simulate_keystrokes("right right");
    assert_eq!(selected_names(&main, cx), ["file_02.txt"]); // index 3

    // Down from index 3 moves to index 3 + 4 = 7 ("file_06.txt")
    cx.simulate_keystrokes("down");
    assert_eq!(selected_names(&main, cx), ["file_06.txt"]);

    // Down from index 7 (row 1, col 3) to shorter row 2 [8, 9] clamps to index 9 ("file_08.txt")
    cx.simulate_keystrokes("down");
    assert_eq!(selected_names(&main, cx), ["file_08.txt"]);

    // Down on last row stays on index 9
    cx.simulate_keystrokes("down");
    assert_eq!(selected_names(&main, cx), ["file_08.txt"]);

    // Left moves back to index 8 ("file_07.txt")
    cx.simulate_keystrokes("left");
    assert_eq!(selected_names(&main, cx), ["file_07.txt"]);

    // Up moves from index 8 to index 4 ("file_03.txt")
    cx.simulate_keystrokes("up");
    assert_eq!(selected_names(&main, cx), ["file_03.txt"]);

    // Home -> index 0, Shift+Right -> [0, 1], Shift+Down -> [0..=5]
    cx.simulate_keystrokes("home");
    assert_eq!(selected_names(&main, cx), ["a_sub"]);
    cx.simulate_keystrokes("shift-right");
    assert_eq!(selected_names(&main, cx), ["a_sub", "file_00.txt"]);
    cx.simulate_keystrokes("shift-down");
    assert_eq!(
        selected_names(&main, cx),
        [
            "a_sub",
            "file_00.txt",
            "file_01.txt",
            "file_02.txt",
            "file_03.txt",
            "file_04.txt"
        ]
    );

    // Home then Enter enters "a_sub", Backspace returns to root
    cx.simulate_keystrokes("home enter");
    cx.run_until_parked();
    main.read_with(cx, |main, cx| {
        assert_eq!(
            main.app_state.read(cx).current_location,
            Location::Local(dir.join("a_sub"))
        );
    });
    cx.simulate_keystrokes("backspace");
    cx.run_until_parked();
    main.read_with(cx, |main, cx| {
        assert_eq!(
            main.app_state.read(cx).current_location,
            Location::Local(dir.clone())
        );
    });

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn shift_page_keys_extend_the_selection(cx: &mut TestAppContext) {
    const START: usize = 200;
    let dir = fixture("shift_page", 0);
    let (main, cx) = open_window(cx, &dir);
    let entries: Vec<Entry> = (0..400)
        .map(|i| {
            let name = format!("{}_{i:03}.txt", (b'a' + (i / 40) as u8) as char);
            Entry::new(OsString::from(&name), dir.join(&name), false)
        })
        .collect();
    let start_over = |cx: &mut VisualTestContext| {
        main.update(cx, |main, cx| {
            main.app_state.update(cx, |state, cx| {
                state.select_index(START);
                cx.notify();
            })
        });
        cx.run_until_parked();
    };
    let ends = |cx: &mut VisualTestContext| {
        main.read_with(cx, |main, cx| {
            let state = main.app_state.read(cx);
            let first = state.selected_index().unwrap();
            let last = first + state.selected_count() - 1;
            assert!(state.is_entry_selected(&state.entries[last]));
            (first, last)
        })
    };

    for (mode, grouped) in [
        (ViewMode::Details, false),
        (ViewMode::CompactList, false),
        (ViewMode::Grid, false),
        (ViewMode::Grid, true),
    ] {
        main.update(cx, |main, cx| {
            main.app_state.update(cx, |state, cx| {
                state.set_current_view_mode(mode);
                state.set_current_group_items(grouped);
                state.set_entries(entries.clone());
                state.set_current_sort(SortColumn::Name, SortDirection::Ascending);
                cx.notify();
            })
        });
        cx.run_until_parked();

        for (key, other_key) in [("pagedown", "pageup"), ("pageup", "pagedown")] {
            let context = format!("{key} in {mode:?}, grouped: {grouped}");
            // Where the key alone lands after one press, two presses, and one press back.
            start_over(cx);
            let landings = [key, key, other_key].map(|key| {
                cx.simulate_keystrokes(key);
                let (first, last) = ends(cx);
                assert_eq!(first, last, "{context}");
                first
            });
            assert_ne!(landings[0], START, "{context}");
            assert_ne!(landings[0], landings[1], "{context}");

            start_over(cx);
            for (key, landing) in [key, key, other_key].into_iter().zip(landings) {
                cx.simulate_keystrokes(&format!("shift-{key}"));
                assert_eq!(
                    ends(cx),
                    (START.min(landing), START.max(landing)),
                    "{context}"
                );
            }
        }
    }

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn grid_mode_mouse_multi_select_rubber_band_context_menu_and_double_click(cx: &mut TestAppContext) {
    let dir = fixture("grid_mouse", 7); // 0=a_sub, 1..=7=file_00..file_06
    let (main, cx) = open_window(cx, &dir);

    cx.simulate_keystrokes("ctrl-2");
    cx.run_until_parked();

    let t1 = grid_tile_center(&main, cx, 1);
    let t2 = grid_tile_center(&main, cx, 2);
    let t5 = grid_tile_center(&main, cx, 5);

    // Click tile 1 -> selects file_00.txt
    click_at(cx, t1, Modifiers::none());
    assert_eq!(selected_names(&main, cx), ["file_00.txt"]);

    // Ctrl-click tile 5 (row 1, col 1) -> toggles both
    click_at(cx, t5, Modifiers::secondary_key());
    assert_eq!(selected_names(&main, cx), ["file_00.txt", "file_04.txt"]);

    // Shift-click from tile 1 -> range [1..=2]
    click_at(cx, t1, Modifiers::none());
    click_at(
        cx,
        t2,
        Modifiers {
            shift: true,
            ..Default::default()
        },
    );
    assert_eq!(selected_names(&main, cx), ["file_00.txt", "file_01.txt"]);

    // Right-click tile 5 -> selects only tile 5 and opens context menu
    right_click_at(cx, t5);
    main.read_with(cx, |main, cx| {
        assert!(main.context_menu.read(cx).is_open());
    });
    assert_eq!(selected_names(&main, cx), ["file_04.txt"]);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    // Rubber-band drag from empty space below row 1 up through row 1 cols 1..=2 (indices 5, 6)
    let list_bounds = main.read_with(cx, |main, cx| {
        main.list
            .read(cx)
            .scroll_handle
            .0
            .borrow()
            .base_handle
            .bounds()
    });
    let t6 = grid_tile_center(&main, cx, 6);
    let start = point(t6.x, list_bounds.top() + GRID_ROW_HEIGHT * 2.0 + px(24.));
    cx.simulate_mouse_move(start, None, Modifiers::none());
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(point(t5.x, t5.y), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(point(t5.x, t5.y), MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(selected_names(&main, cx), ["file_04.txt", "file_05.txt"]);

    // Double-click folder tile 0 ("a_sub") navigates into it
    let t0 = grid_tile_center(&main, cx, 0);
    cx.simulate_mouse_move(t0, None, Modifiers::none());
    cx.simulate_event(MouseDownEvent {
        position: t0,
        modifiers: Modifiers::none(),
        button: MouseButton::Left,
        click_count: 2,
        first_mouse: false,
    });
    cx.simulate_event(MouseUpEvent {
        position: t0,
        modifiers: Modifiers::none(),
        button: MouseButton::Left,
        click_count: 2,
    });
    cx.run_until_parked();
    main.read_with(cx, |main, cx| {
        assert_eq!(
            main.app_state.read(cx).current_location,
            Location::Local(dir.join("a_sub"))
        );
    });

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn compact_list_mode_navigation_selection_and_reduced_motion(cx: &mut TestAppContext) {
    let dir = fixture("compact", 5);
    let (main, cx) = open_window(cx, &dir);

    cx.simulate_keystrokes("ctrl-3");
    cx.run_until_parked();

    main.read_with(cx, |main, cx| {
        assert_eq!(main.app_state.read(cx).view_mode, ViewMode::CompactList);
        assert_eq!(main.list.read(cx).row_height, COMPACT_ROW_HEIGHT);
    });

    let r1 = compact_row_center(&main, cx, 1);
    let r3 = compact_row_center(&main, cx, 3);
    click_at(cx, r1, Modifiers::none());
    assert_eq!(selected_names(&main, cx), ["file_00.txt"]);

    click_at(cx, r3, Modifiers::secondary_key());
    assert_eq!(selected_names(&main, cx), ["file_00.txt", "file_02.txt"]);

    // Reduced motion renders cleanly in CompactList and Grid without errors
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, _| {
            state
                .update_settings(|s| {
                    s.motion_preference = MotionPreference::Reduced;
                    Ok(())
                })
                .unwrap();
        });
    });
    cx.simulate_keystrokes("down");
    cx.simulate_keystrokes("ctrl-2");
    cx.run_until_parked();
    main.read_with(cx, |main, cx| {
        assert_eq!(main.app_state.read(cx).view_mode, ViewMode::Grid);
    });

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn grid_mode_virtualizes_100k_entries(cx: &mut TestAppContext) {
    let dir = fixture("grid_100k", 0);
    let (main, cx) = open_window(cx, &dir);

    let entries: Vec<Entry> = (0..100_000)
        .map(|i| {
            Entry::new(
                OsString::from(format!("entry_{:06}.txt", i)),
                dir.join(format!("entry_{:06}.txt", i)),
                i % 10 == 0,
            )
            .with_size(i as u64)
        })
        .collect();

    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state.set_view_mode(ViewMode::Grid);
            state.set_entries(entries);
            cx.notify();
        });
    });
    cx.run_until_parked();

    let (cols, total_rows) = main.read_with(cx, |main, cx| {
        let list = main.list.read(cx);
        (list.grid_columns(), list.scrollbar_state.total_items)
    });
    assert_eq!(total_rows, 100_000usize.div_ceil(cols));

    cx.simulate_keystrokes("end");
    cx.run_until_parked();
    assert_eq!(selected_names(&main, cx), ["entry_099999.txt"]);

    cx.simulate_keystrokes("home");
    cx.run_until_parked();
    assert_eq!(selected_names(&main, cx), ["entry_000000.txt"]);

    let _ = fs::remove_dir_all(&dir);
}

fn entry_in(dir: &Path, name: &str, is_dir: bool) -> Entry {
    Entry::new(name.into(), dir.join(name), is_dir)
}

/// Lists `entries` and draws them. Nothing that runs in the background gets a turn.
fn show_entries(main: &Entity<MainView>, entries: Vec<Entry>, cx: &mut VisualTestContext) {
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state.set_entries(entries);
            cx.notify();
        });
    });
}

#[gpui::test]
fn a_change_keeps_the_cache_of_other_rows(cx: &mut TestAppContext) {
    let dir = fixture("row_cache", 3);
    fs::create_dir(dir.join("a_sub").join(".git")).unwrap();
    let (main, cx) = open_window(cx, &dir);
    let listed = main.read_with(cx, |main, cx| main.app_state.read(cx).entries.to_vec());
    let icon = |ix: usize, cx: &mut VisualTestContext| {
        main.read_with(cx, |main, cx| main.list.read(cx).cached_icon(ix))
    };
    let details = |ix: usize, cx: &mut VisualTestContext| {
        main.read_with(cx, |main, cx| main.list.read(cx).cached_row_details(ix))
            .unwrap()
    };
    // Only a look at the disk tells a repository from any other folder.
    assert_eq!(icon(0, cx), Some(IconName::FolderProjects));
    let (size, date) = details(1, cx);

    // The new row moves every other one down.
    let mut entries = listed.clone();
    entries.insert(0, entry_in(&dir, "0_new", true));
    entries[3].size = Some(4_096);
    let days_400 = Duration::from_secs(400 * 24 * 60 * 60);
    entries[4].modified = Some(SystemTime::now() - days_400);
    let expected_date = format_date(entries[4].modified, local_today(), &Local);
    show_entries(&main, entries, cx);

    assert_eq!(icon(0, cx), Some(IconName::Folder));
    assert_eq!(icon(1, cx), Some(IconName::FolderProjects));
    let (size_after, date_after) = details(2, cx);
    assert_eq!(size_after.as_ptr(), size.as_ptr(), "not worked out again");
    assert_eq!(date_after.as_ptr(), date.as_ptr(), "not worked out again");
    assert_eq!(details(3, cx).0, "4,0 KB");
    assert_eq!(details(4, cx).1, expected_date);
    assert_ne!(expected_date, date);

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn an_icon_found_after_the_listing_changed_is_shown(cx: &mut TestAppContext) {
    let dir = fixture("late_icon", 0);
    fs::create_dir_all(dir.join("repo").join(".git")).unwrap();
    let (main, cx) = open_window(cx, &dir);
    let icon = |ix: usize, cx: &mut VisualTestContext| {
        main.read_with(cx, |main, cx| main.list.read(cx).cached_icon(ix))
    };

    let repo = entry_in(&dir, "repo", true);
    show_entries(&main, vec![repo.clone()], cx);
    show_entries(&main, vec![entry_in(&dir, "0_new", true), repo.clone()], cx);
    cx.run_until_parked();
    assert_eq!(icon(1, cx), Some(IconName::FolderProjects));

    // A folder that is no longer a repository, which its listed metadata does not tell.
    fs::remove_dir(dir.join("repo").join(".git")).unwrap();
    show_entries(&main, vec![repo], cx);
    assert_eq!(
        icon(0, cx),
        Some(IconName::FolderProjects),
        "until it is known"
    );
    cx.run_until_parked();
    assert_eq!(icon(0, cx), Some(IconName::Folder));

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn rows_far_from_the_screen_leave_the_cache(cx: &mut TestAppContext) {
    let dir = fixture("row_cache_bound", 0);
    let (main, cx) = open_window(cx, &dir);
    let names = (0..4_000).map(|i| format!("file_{i:04}.txt"));
    let entries = names.map(|name| entry_in(&dir, &name, false)).collect();
    show_entries(&main, entries, cx);

    for top in (0..4_000).step_by(15) {
        main.update(cx, |main, cx| {
            main.list.update(cx, |list, cx| {
                list.scroll_to_item(top);
                cx.notify();
            })
        });
    }
    main.read_with(cx, |main, cx| {
        let list = main.list.read(cx);
        assert!(list.cached_row_details(3_990).is_some(), "still on screen");
        let count = list.cached_row_count();
        assert!(count < 2_500, "{count} rows are cached");
    });

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn a_reload_keeps_selection_and_scroll(cx: &mut TestAppContext) {
    type Reload = fn(&mut AppState);
    let automatic: Reload = |state| state.reload_entries_from_background();
    let by_the_user: Reload = |state| state.reload_entries();
    for (grouped, reload) in [
        (false, automatic),
        (false, by_the_user),
        (true, automatic),
        (true, by_the_user),
    ] {
        let dir = fixture("reload_keeps_place", 90);
        let (main, cx) = open_window(&mut *cx, &dir);
        main.update(cx, |main, cx| {
            main.app_state.update(cx, |state, cx| {
                state.settings.motion_preference = MotionPreference::Full;
                if grouped {
                    state.set_group_items(true);
                    state.set_view_mode(ViewMode::Grid);
                }
                // Ends the entrance of the rows that opening the window listed.
                state.navigate_to(dir.clone().into());
                cx.notify();
            });
        });
        cx.run_until_parked();
        main.update(cx, |main, cx| {
            let selected = Location::Local(dir.join("file_60.txt"));
            main.app_state
                .update(cx, |state, _| state.select_location(selected));
            main.list.update(cx, |list, cx| {
                list.scroll_to_item(60);
                cx.notify();
            });
        });
        cx.run_until_parked();
        let top = |cx: &mut VisualTestContext| {
            main.read_with(cx, |main, cx| {
                let list = main.list.read(cx);
                match grouped {
                    true => list.grouped_list_state.logical_scroll_top().item_ix,
                    false => list.scrollbar_state.current_offset,
                }
            })
        };
        let top_before = top(cx);
        assert!(top_before > 3, "scrolled to {top_before}");

        fs::write(dir.join("file_61_new.txt"), "x").unwrap();
        main.update(cx, |main, cx| {
            main.app_state.update(cx, |state, cx| {
                reload(state);
                cx.notify();
            })
        });
        cx.run_until_parked();

        assert_eq!(selected_names(&main, cx), ["file_60.txt"]);
        assert_eq!(top(cx), top_before, "grouped: {grouped}");
        main.read_with(cx, |main, cx| {
            let list = main.list.read(cx);
            let entries = &main.app_state.read(cx).entries;
            assert_eq!(entries.len(), 92);
            let entering: Vec<_> = entries
                .iter()
                .filter(|entry| list.is_row_entering(&Location::from(*entry)))
                .map(|entry| entry.display_name())
                .collect();
            assert_eq!(entering, ["file_61_new.txt"]);
        });

        // Now nothing changed.
        main.update(cx, |main, cx| {
            main.app_state.update(cx, |state, cx| {
                reload(state);
                cx.notify();
            })
        });
        cx.run_until_parked();
        assert_eq!(selected_names(&main, cx), ["file_60.txt"]);
        assert_eq!(top(cx), top_before, "grouped: {grouped}");

        let _ = fs::remove_dir_all(&dir);
    }
}

#[gpui::test]
fn grid_two_line_labels_fit_within_tile_width_and_ellipsize_on_overflow(cx: &mut TestAppContext) {
    let dir = fixture("grid_labels", 0);
    let (_main, cx) = open_window(cx, &dir);

    let max_width = px(92.);
    let window_handle = cx.windows()[0];
    cx.update_window(window_handle, |_, window, cx| {
        let font = gpui::font(Fonts::get(cx).sans);
        let measure = |s: &str| {
            window
                .text_system()
                .shape_line(
                    s.to_string().into(),
                    BODY_SIZE,
                    &[gpui::TextRun {
                        len: s.len(),
                        font: font.clone(),
                        color: gpui::black(),
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    }],
                    None,
                )
                .width
        };

        // Short name stays on one line untouched.
        let (l1, l2) = fit_two_line_label("notes.txt", max_width, font.clone(), BODY_SIZE, window);
        assert_eq!(l1, "notes.txt");
        assert_eq!(l2, None);

        // Multi-word name where line 1 wraps early and line 2 still overflows gets truncated with "…".
        let (l1, l2) = fit_two_line_label(
            "My VeryLongDocumentName.pdf",
            max_width,
            font.clone(),
            BODY_SIZE,
            window,
        );
        let l2 = l2.expect("should wrap onto second line");
        assert!(measure(&l1) <= max_width, "line 1 overflowed: {l1:?}");
        assert!(measure(&l2) <= max_width, "line 2 overflowed: {l2:?}");
        assert!(l2.ends_with('…'), "expected ellipsis on line 2, got {l2:?}");

        // Single long token without spaces also fits both lines and ends with "…".
        let (l1, l2) = fit_two_line_label(
            "relatorio_financeiro_anual_2026_final.pdf",
            max_width,
            font.clone(),
            BODY_SIZE,
            window,
        );
        let l2 = l2.expect("long token should wrap onto second line");
        assert!(measure(&l1) <= max_width, "line 1 overflowed: {l1:?}");
        assert!(measure(&l2) <= max_width, "line 2 overflowed: {l2:?}");
        assert!(l2.ends_with('…'), "expected ellipsis on line 2, got {l2:?}");

        // Realistic long filenames from Pictures and Downloads wrap and stay within tile width.
        for sample in [
            "2025-12-30-113111_hyprshot.png",
            "AQNCo5X-yUh38y7xls57FwY6B9mHOBRaF8ljml85KBej.mp4",
        ] {
            let (l1, l2) = fit_two_line_label(sample, max_width, font.clone(), BODY_SIZE, window);
            let l2 = l2.expect("realistic long name should wrap onto second line");
            assert!(
                measure(&l1) <= max_width,
                "line 1 overflowed for {sample}: {l1:?}"
            );
            assert!(
                measure(&l2) <= max_width,
                "line 2 overflowed for {sample}: {l2:?}"
            );
            assert!(
                l2.ends_with('…'),
                "expected ellipsis on line 2 for {sample}, got {l2:?}"
            );
        }
    })
    .unwrap();

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn the_second_line_of_a_label_starts_with_something_to_read(cx: &mut TestAppContext) {
    let dir = fixture("grid_label_breaks", 0);
    let (_main, cx) = open_window(cx, &dir);

    cx.update(|window, cx| {
        let font = gpui::font(Fonts::get(cx).sans);
        let width_of = |text: &str| -> Pixels {
            let mut wrapper = window.text_system().line_wrapper(font.clone(), BODY_SIZE);
            // A line is as wide as the narrowest space that it is not cut in.
            (1..4000)
                .map(|quarters| px(quarters as f32 / 4.))
                .find(|width| {
                    let fragments = [gpui::LineFragment::text(text)];
                    let is_cut = wrapper.wrap_line(&fragments, *width).next().is_some();
                    !is_cut
                })
                .unwrap()
        };
        let label = |name: &str, width: Pixels| {
            fit_two_line_label(name, width, font.clone(), BODY_SIZE, window)
        };

        for (name, line1, line2) in [
            ("Foto da praia (2).jpg", "Foto da praia", "(2).jpg"),
            ("IMG_20261230(1).jpg", "IMG_20261230", "(1).jpg"),
            ("Feliz ano novo!.png", "Feliz ano", "novo!.png"),
            ("fotografias).zip", "fotografia", "s).zip"),
            ("relatorio ((x)).zip", "relatorio", "((x)).zip"),
            ("fotografe\u{301}).zip", "fotograf", "e\u{301}).zip"),
        ] {
            let mark = name.rfind([')', '!']).unwrap();
            // The line has no room for the mark, or none for what follows it.
            for end in [mark, mark + 1] {
                let width = width_of(&name[..end]) + px(2.);
                let (l1, l2) = label(name, width);
                assert_eq!((l1.as_str(), l2.as_deref()), (line1, Some(line2)), "{name}");
            }
        }

        // A mark that does not fit takes the character before it along.
        let (l1, l2) = label("你好世界！你好", width_of("你好世界") + px(2.));
        assert_eq!((l1.as_str(), l2.as_deref()), ("你好世", Some("界！你好")));

        // A better place that would cut off the end of the name is not taken.
        for (name, line1, line2) in [
            (
                "CV (Joao_da_Silva_2026).docx",
                "CV (Joao_da_Silva_202",
                "6).docx",
            ),
            (
                "a(relatorio_final_2026).pdf",
                "a(relatorio_final_202",
                "6).pdf",
            ),
            (" (123456789012345).jpg", " (12345678901234", "5).jpg"),
            ("foto!2026_12_30.jpg", "foto", "!2026_12_30.jpg"),
        ] {
            let mark = name.find([')', '!']).unwrap();
            let (l1, l2) = label(
                name,
                width_of(&name[..mark + 1]).max(width_of(line2)) + px(2.),
            );
            let (l1_tight, l2_tight) =
                label(name, width_of(&name[..mark]).max(width_of(line2)) + px(2.));
            assert_eq!((l1.as_str(), l2.as_deref()), (line1, Some(line2)), "{name}");
            assert_eq!((l1_tight, l2_tight), (l1, l2), "{name}");
        }

        // A name that is cut off anyway is not split inside a word.
        let (l1, l2) = label(
            "Feliz ano novo! Mensagem para todos.txt",
            width_of("Feliz ano novo") + px(2.),
        );
        let l2 = l2.unwrap();
        assert_eq!(l1, "Feliz ano");
        assert!(l2.starts_with("novo! ") && l2.ends_with('…'), "{l2}");

        for name in ["Meu relatorio.pdf", "relatorio_anual_2026.pdf"] {
            for quarters in 80..800 {
                let width = px(quarters as f32 / 4.);
                let (l1, l2) = label(name, width);
                for line in [Some(l1), l2].into_iter().flatten() {
                    assert_ne!(line, "…", "{name} in {width}");
                    assert!(width_of(&line) <= width + px(0.25), "{line} in {width}");
                }
            }
        }
    });

    let _ = fs::remove_dir_all(&dir);
}

/// Compares every label with the one that the line wrapper alone would give.
#[gpui::test]
fn labels_hide_no_more_than_the_line_wrapper_does(cx: &mut TestAppContext) {
    let dir = fixture("grid_label_sweep", 0);
    let (_main, cx) = open_window(cx, &dir);
    let closing = [')', ']', '}', '!', '?', ';', '”', '！', '）', '。'];
    let opening = ['(', '[', '{', '“', '（'];
    let visible = |text: &str| -> String { text.split_whitespace().collect() };
    let mut leading_marks = 0;

    cx.update(|window, cx| {
        let font = gpui::font(Fonts::get(cx).sans);
        let mut wrapper = window.text_system().line_wrapper(font.clone(), BODY_SIZE);
        for name in [
            "Foto da praia (2).jpg",
            "CV (Joao_da_Silva_2026).docx",
            "a(relatorio_final_2026).pdf",
            " (123456789012345).jpg",
            " relatorio_final_2026!.pdf",
            "  a).relatorio_final.pdf",
            "(abc).relatorio_final_2026.pdf",
            "foto ((2)).relatorio_final.pdf",
            "foto!2026_12_30.jpg",
            "Feliz ano novo!!! [2026].png",
            "fotografe\u{301}).zip",
            "你好世界！你好（二）。你好世界",
            "“Ata” da reuniao; versao {final}?.odt",
            "relatorio_financeiro_anual_2026_final.pdf",
        ] {
            for half_pixels in 80..520 {
                let width = px(half_pixels as f32 / 2.);
                let inner = width - px(1.);
                let mut fits = |text: &str| {
                    let text = gpui::SharedString::from(text.trim_start().to_owned());
                    wrapper.truncate_line(text.clone(), inner, "…", &mut Vec::new()) == text
                };
                let (l1, l2) = fit_two_line_label(name, width, font.clone(), BODY_SIZE, window);
                let shown = format!("{l1}{}", l2.as_deref().unwrap_or_default());
                let case = format!("{name:?} in {width}: {l1:?} / {l2:?}");
                assert!(fits(&l1) && l2.as_deref().is_none_or(&mut fits), "{case}");
                assert_ne!(l2.as_deref(), Some("…"), "{case}");

                let fragments = [gpui::LineFragment::text(name)];
                let cut = window
                    .text_system()
                    .line_wrapper(font.clone(), BODY_SIZE)
                    .wrap_line(&fragments, inner)
                    .next()
                    .map(|boundary| boundary.ix);
                let is_whole = cut.is_none_or(|ix| fits(&name[ix..]));
                if is_whole {
                    assert_eq!(visible(&shown), visible(name), "{case}");
                }
                if l2.is_some_and(|line| line.starts_with(closing)) {
                    leading_marks += 1;
                    let is_avoidable = name[..cut.unwrap()].char_indices().any(|(ix, c)| {
                        let before = &name[..ix];
                        !before.trim().is_empty()
                            && !before.ends_with(opening)
                            && !c.is_whitespace()
                            && !closing.contains(&c)
                            && (!is_whole || fits(&name[ix..]))
                    });
                    assert!(!is_avoidable, "{case}");
                }
            }
        }
    });
    assert!(leading_marks > 0, "no name had to start a line with a mark");

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn scrollbar_follows_scroll_and_supports_track_click_and_drag(cx: &mut TestAppContext) {
    let dir = fixture("scrollbar_sync", 120);
    let (main, cx) = open_window(cx, &dir);

    let (list_bounds, track_bounds, initial_offset, initial_ratio) =
        main.read_with(cx, |main, cx| {
            let list = main.list.read(cx);
            (
                list.scroll_handle.0.borrow().base_handle.bounds(),
                list.scrollbar_drag.borrow().track_bounds,
                list.scrollbar_state.current_offset,
                list.scrollbar_state.scroll_ratio(),
            )
        });
    assert!(track_bounds.size.height > px(0.));
    assert_eq!(initial_offset, 0);
    assert_eq!(initial_ratio, 0.0);

    // 1. Mouse wheel scroll down -> scrollbar_state follows page scroll
    let list_center = list_bounds.center();
    cx.simulate_mouse_move(list_center, None, Modifiers::none());
    cx.simulate_event(ScrollWheelEvent {
        position: list_center,
        delta: ScrollDelta::Pixels(point(px(0.), px(-420.))),
        ..Default::default()
    });
    cx.run_until_parked();

    let (wheel_scroll_y, wheel_offset, wheel_ratio) = main.read_with(cx, |main, cx| {
        let list = main.list.read(cx);
        (
            list.scroll_handle.0.borrow().base_handle.offset().y,
            list.scrollbar_state.current_offset,
            list.scrollbar_state.scroll_ratio(),
        )
    });
    assert!(wheel_scroll_y < px(0.), "wheel should scroll list down");
    assert!(
        wheel_offset > 0 && wheel_ratio > 0.0,
        "scrollbar must follow wheel scroll: offset={wheel_offset}, ratio={wheel_ratio}"
    );

    // 2. Keyboard End / Home -> scrollbar_state follows keyboard scroll
    cx.simulate_keystrokes("end");
    cx.run_until_parked();
    let end_ratio = main.read_with(cx, |main, cx| {
        main.list.read(cx).scrollbar_state.scroll_ratio()
    });
    assert!(
        end_ratio > 0.9,
        "scrollbar must reach near bottom on End key, got {end_ratio}"
    );

    cx.simulate_keystrokes("home");
    cx.run_until_parked();
    let home_offset = main.read_with(cx, |main, cx| {
        main.list.read(cx).scrollbar_state.current_offset
    });
    assert_eq!(home_offset, 0, "scrollbar must return to top on Home key");

    // 3. Dragging the thumb down while cursor moves horizontally outside the 10px track
    let track_x = track_bounds.center().x;
    let thumb_grab = point(track_x, track_bounds.top() + px(8.));
    cx.simulate_mouse_move(thumb_grab, None, Modifiers::none());
    cx.simulate_mouse_down(thumb_grab, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        point(track_x - px(48.), track_bounds.top() + px(180.)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    cx.simulate_mouse_up(
        point(track_x - px(48.), track_bounds.top() + px(180.)),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.run_until_parked();

    let (drag_scroll_y, drag_offset, still_dragging) = main.read_with(cx, |main, cx| {
        let list = main.list.read(cx);
        (
            list.scroll_handle.0.borrow().base_handle.offset().y,
            list.scrollbar_state.current_offset,
            list.scrollbar_drag.borrow().is_dragging,
        )
    });
    assert!(drag_scroll_y < px(0.), "thumb drag must scroll list down");
    assert!(drag_offset > 0, "scrollbar offset must update on drag");
    assert!(!still_dragging, "mouse up must end scrollbar drag");

    // 4. Clicking on the lower track jumps near the bottom
    let lower_track = point(track_x, track_bounds.bottom() - px(24.));
    cx.simulate_mouse_move(lower_track, None, Modifiers::none());
    cx.simulate_mouse_down(lower_track, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(lower_track, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();

    let jump_ratio = main.read_with(cx, |main, cx| {
        main.list.read(cx).scrollbar_state.scroll_ratio()
    });
    assert!(
        jump_ratio > 0.7,
        "clicking lower track must jump near bottom, got {jump_ratio}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn comfortable_density_keeps_the_scrolled_row_and_its_targets(cx: &mut TestAppContext) {
    let dir = fixture("density_scroll", 120);
    let (main, cx) = open_window(cx, &dir);
    let row = token_size::ROW_COMFORTABLE;
    let set_density = |cx: &mut VisualTestContext, density| {
        main.update(cx, |main, cx| {
            cx.new(|cx| SettingsView::new(main.app_state.clone(), cx))
                .update(cx, |view, cx| view.set_list_density(density, cx))
                .unwrap()
        });
        cx.run_until_parked();
    };
    let selected_index = |cx: &mut VisualTestContext| {
        main.read_with(cx, |main, cx| main.app_state.read(cx).selected_index())
    };
    let scroll = |cx: &mut VisualTestContext| {
        main.read_with(cx, |main, cx| {
            let list = main.list.read(cx);
            let handle = list.scroll_handle.0.borrow();
            (
                list.scrollbar_state.current_offset,
                handle.base_handle.offset().y,
                handle.base_handle.bounds(),
            )
        })
    };

    let center = scroll(cx).2.center();
    cx.simulate_mouse_move(center, None, Modifiers::none());
    cx.simulate_event(ScrollWheelEvent {
        position: center,
        delta: ScrollDelta::Pixels(point(px(0.), px(-420.))),
        ..Default::default()
    });
    cx.run_until_parked();
    assert_eq!(scroll(cx).0, 17);

    // Row 17 is half scrolled past the top, at either height.
    set_density(cx, ListDensity::Comfortable);
    let (top_row, offset, bounds) = scroll(cx);
    assert_eq!(top_row, 17);
    assert_eq!(offset, -row * 17.5);
    click_at(
        cx,
        point(bounds.left() + px(80.), bounds.top() + row * 10.4),
        Modifiers::none(),
    );
    assert_eq!(selected_index(cx), Some(27));

    set_density(cx, ListDensity::Compact);
    let (top_row, offset, _) = scroll(cx);
    assert_eq!(top_row, 17);
    assert_eq!(offset, -token_size::ROW * 17.5);

    set_density(cx, ListDensity::Comfortable);
    cx.simulate_keystrokes("home");
    for _ in 0..40 {
        cx.simulate_keystrokes("down");
    }
    cx.run_until_parked();
    let (_, offset, bounds) = scroll(cx);
    let selected_top = row * 40. + offset;
    assert_eq!(selected_index(cx), Some(40));
    assert!(
        selected_top >= px(0.) && selected_top + row <= bounds.size.height,
        "the selected row must be fully visible, its top is at {selected_top:?}"
    );

    let track = main.read_with(cx, |main, cx| {
        main.list.read(cx).scrollbar_drag.borrow().track_bounds
    });
    click_at(
        cx,
        point(track.center().x, track.bottom() - px(1.)),
        Modifiers::none(),
    );
    let (_, offset, bounds) = scroll(cx);
    assert_eq!(offset, bounds.size.height - row * 121.);

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn comfortable_density_leaves_compact_list_and_grid_unchanged(cx: &mut TestAppContext) {
    let dir = fixture("density_modes", 5);
    let (main, cx) = open_window(cx, &dir);
    main.update(cx, |main, cx| {
        cx.new(|cx| SettingsView::new(main.app_state.clone(), cx))
            .update(cx, |view, cx| {
                view.set_list_density(ListDensity::Comfortable, cx)
            })
            .unwrap()
    });

    for (mode, height) in [
        (ViewMode::CompactList, COMPACT_ROW_HEIGHT),
        (ViewMode::Grid, GRID_ROW_HEIGHT),
        (ViewMode::Details, token_size::ROW_COMFORTABLE),
    ] {
        main.update(cx, |main, cx| {
            main.app_state.update(cx, |state, cx| {
                state.set_view_mode(mode);
                cx.notify();
            })
        });
        cx.run_until_parked();
        main.read_with(cx, |main, cx| {
            assert_eq!(main.list.read(cx).row_height, height, "{mode:?}");
        });
    }

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn grouped_grid_date_sections_keyboard_nav_and_mode_switching(cx: &mut TestAppContext) {
    let dir = fixture("grouped_grid", 0);
    let (main, cx) = open_window(cx, &dir);

    let today = local_today();
    show_on(&main, today, cx);
    let ten_days_ago = noon(days_before(today, 10));
    let entries = vec![
        // Today (2 items)
        Entry::new(
            OsString::from("today_a.png"),
            dir.join("today_a.png"),
            false,
        )
        .with_size(120)
        .with_modified(noon(today)),
        Entry::new(
            OsString::from("today_b.zip"),
            dir.join("today_b.zip"),
            false,
        )
        .with_size(240)
        .with_modified(noon(today) - Duration::from_secs(60)),
        // Yesterday (1 file)
        Entry::new(OsString::from("yest.pdf"), dir.join("yest.pdf"), false)
            .with_size(500)
            .with_modified(noon(days_before(today, 1))),
        // 10 days ago ("Uma semana atrás"): 1 folder + 2 files -> folder must stay inside this group
        Entry::new(OsString::from("week1_dir"), dir.join("week1_dir"), true)
            .with_modified(ten_days_ago - Duration::from_secs(120)),
        Entry::new(
            OsString::from("week1_a.pdf"),
            dir.join("week1_a.pdf"),
            false,
        )
        .with_size(900)
        .with_modified(ten_days_ago),
        Entry::new(
            OsString::from("week1_b.pdf"),
            dir.join("week1_b.pdf"),
            false,
        )
        .with_size(900)
        .with_modified(ten_days_ago - Duration::from_secs(30)),
    ];

    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state.set_entries(entries);
            state.set_current_sort(SortColumn::Date, SortDirection::Descending);
            cx.notify();
        });
    });
    cx.run_until_parked();

    // In Details mode (ungrouped), folders_first places week1_dir at index 0; Ctrl+G is a no-op outside Grid.
    cx.simulate_keystrokes("ctrl-g");
    cx.run_until_parked();
    main.read_with(cx, |main, cx| {
        let state = main.app_state.read(cx);
        assert_eq!(state.view_mode, ViewMode::Details);
        assert!(!state.group_items);
        assert_eq!(state.entries[0].display_name(), "week1_dir");
    });

    // Switch to Grid and toggle grouping with Ctrl+G.
    cx.simulate_keystrokes("ctrl-2 ctrl-g");
    cx.run_until_parked();

    main.read_with(cx, |main, cx| {
        let state = main.app_state.read(cx);
        assert!(state.is_grouped_grid());
        assert!(format_status_selection_metadata(state, &Local).contains("Agrupado"));
        // Entries are now grouped by date, with week1_dir inside "Uma semana atrás" before its files.
        let names: Vec<String> = state.entries.iter().map(Entry::display_name).collect();
        assert_eq!(
            names,
            vec![
                "today_a.png",
                "today_b.zip",
                "yest.pdf",
                "week1_dir",
                "week1_a.pdf",
                "week1_b.pdf",
            ]
        );
        let labels = main.list.read(cx).grouped_section_labels();
        assert_eq!(labels.len(), 3);
        assert!(labels[0].starts_with("Hoje ("));
        assert!(labels[1].starts_with("Ontem ("));
        assert!(labels[2].starts_with("Uma semana atrás ("));
    });

    // Keyboard navigation in grouped Grid:
    // Group 0 row: [today_a.png (col 0), today_b.zip (col 1)]
    // Group 1 row: [yest.pdf (col 0)]
    // Group 2 row: [week1_dir (col 0), week1_a.pdf (col 1), week1_b.pdf (col 2)]
    cx.simulate_keystrokes("home");
    assert_eq!(selected_names(&main, cx), ["today_a.png"]);

    // Right moves to col 1 in Group 0
    cx.simulate_keystrokes("right");
    assert_eq!(selected_names(&main, cx), ["today_b.zip"]);

    // Down skips the Group 1 header and clamps col 1 -> col 0 ("yest.pdf")
    cx.simulate_keystrokes("down");
    assert_eq!(selected_names(&main, cx), ["yest.pdf"]);

    // Down skips the Group 2 header and lands on col 0 ("week1_dir")
    cx.simulate_keystrokes("down");
    assert_eq!(selected_names(&main, cx), ["week1_dir"]);

    // Right twice -> col 2 ("week1_b.pdf"), then Up clamps col 2 -> col 0 ("yest.pdf")
    cx.simulate_keystrokes("right right up");
    assert_eq!(selected_names(&main, cx), ["yest.pdf"]);

    // Shift+Down extends selection across group boundary
    cx.simulate_keystrokes("shift-down");
    assert_eq!(selected_names(&main, cx), ["yest.pdf", "week1_dir"]);

    // Switching back to Details restores flat folders_first order even though group_items stays saved.
    cx.simulate_keystrokes("ctrl-1");
    cx.run_until_parked();
    main.read_with(cx, |main, cx| {
        let state = main.app_state.read(cx);
        assert_eq!(state.view_mode, ViewMode::Details);
        assert!(state.group_items);
        assert!(!state.is_grouped_grid());
        assert_eq!(state.entries[0].display_name(), "week1_dir");
    });

    // Switching back to Grid re-applies grouped order automatically.
    cx.simulate_keystrokes("ctrl-2");
    cx.run_until_parked();
    main.read_with(cx, |main, cx| {
        let state = main.app_state.read(cx);
        assert!(state.is_grouped_grid());
        assert_eq!(state.entries[0].display_name(), "today_a.png");
    });

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn grouped_grid_virtualizes_large_directory_and_switches_sort_columns(cx: &mut TestAppContext) {
    let dir = fixture("grouped_grid_large", 0);
    let (main, cx) = open_window(cx, &dir);

    let entries: Vec<Entry> = (0..2_000)
        .map(|i| {
            let prefix = (b'a' + (i % 26) as u8) as char;
            let name = format!("{prefix}_{i:04}.txt");
            Entry::new(OsString::from(&name), dir.join(&name), i % 25 == 0)
                .with_size((i as u64) * 1024)
        })
        .collect();

    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state.set_current_view_mode(ViewMode::Grid);
            state.set_current_group_items(true);
            state.set_entries(entries);
            state.set_current_sort(SortColumn::Name, SortDirection::Ascending);
            cx.notify();
        });
    });
    cx.run_until_parked();

    main.read_with(cx, |main, cx| {
        let labels = main.list.read(cx).grouped_section_labels();
        assert_eq!(labels.len(), 26);
        assert_eq!(labels.first().map(String::as_str), Some("A"));
        assert_eq!(labels.last().map(String::as_str), Some("Z"));
    });

    cx.simulate_keystrokes("end");
    cx.run_until_parked();
    let sel = selected_names(&main, cx);
    assert_eq!(sel.len(), 1);
    assert!(sel[0].starts_with('z'));

    // Switch sort column to Type while grouped -> labels update to Pastas + TXT.
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state.set_current_sort(SortColumn::Type, SortDirection::Ascending);
            cx.notify();
        });
    });
    cx.run_until_parked();
    main.read_with(cx, |main, cx| {
        let labels = main.list.read(cx).grouped_section_labels();
        assert_eq!(labels, vec!["Pastas", "TXT"]);
    });

    let _ = fs::remove_dir_all(&dir);
}

/// The section headings of the grouped grid at each step until there is nothing left to run.
fn headings_shown(main: &Entity<MainView>, cx: &mut VisualTestContext) -> Vec<Vec<String>> {
    let mut shown = Vec::new();
    loop {
        shown.push(main.read_with(cx, |main, cx| {
            if main.app_state.read(cx).is_grouped_grid() {
                main.list.read(cx).grouped_section_labels()
            } else {
                Vec::new()
            }
        }));
        if !cx.executor().tick() {
            shown.dedup();
            return shown;
        }
    }
}

#[gpui::test]
fn a_grouped_grid_changes_its_groups_with_its_order(cx: &mut TestAppContext) {
    let dir = fixture("grouped_grid_sorts_in_background", 0);
    let (main, cx) = open_window(cx, &dir);
    // No two files next to each other by name share an extension, nor do two by type a letter.
    let entries = ["a.zip", "a.txt", "b.zip", "b.txt", "c.zip", "c.txt"]
        .map(|name| Entry::new(OsString::from(name), dir.join(name), false));
    let change = |cx: &mut VisualTestContext, change: fn(&mut AppState)| {
        main.update(cx, |main, cx| {
            main.app_state.update(cx, |state, cx| {
                change(state);
                cx.notify();
            })
        })
    };
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state.set_entries(entries.to_vec());
            state.set_current_group_items(true);
            cx.notify();
        })
    });
    cx.run_until_parked();
    let (none, by_name, by_type) = (vec![], vec!["A", "B", "C"], vec!["TXT", "ZIP"]);

    change(cx, |state| state.set_current_view_mode(ViewMode::Grid));
    assert!(cx.debug_bounds("header-group-items").is_some(), "at once");
    assert_eq!(headings_shown(&main, cx), [none.clone(), by_name.clone()]);

    change(cx, |state| state.set_current_sort_column(SortColumn::Type));
    assert_eq!(headings_shown(&main, cx), [by_name, by_type.clone()]);

    change(cx, |state| {
        state.set_current_sort_direction(SortDirection::Descending)
    });
    let descending = vec!["ZIP", "TXT"];
    assert_eq!(headings_shown(&main, cx), [by_type, descending.clone()]);

    change(cx, |state| state.set_current_view_mode(ViewMode::Details));
    assert_eq!(headings_shown(&main, cx), [descending, none]);

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn ctrl_g_works_on_a_grid_whose_groups_are_not_ready(cx: &mut TestAppContext) {
    let dir = fixture("ungrouped_during_a_sort", 2);
    let (main, cx) = open_window(cx, &dir);
    let state = main.read_with(cx, |main, _| main.app_state.clone());
    state.update(cx, |state, _| state.set_current_group_items(true));
    cx.run_until_parked();

    cx.simulate_keystrokes("ctrl-2 ctrl-g");
    state.read_with(cx, |state, _| {
        assert_eq!(state.view_mode, ViewMode::Grid);
        assert!(!state.group_items);
    });

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn the_header_shows_the_order_clicked_before_the_rows_change(cx: &mut TestAppContext) {
    let dir = fixture("header_during_a_sort", 2);
    let (main, cx) = open_window(cx, &dir);
    let state = main.read_with(cx, |main, _| main.app_state.clone());
    for arrow in ["col-sort-size ▲", "col-sort-size ▼"] {
        let shown = state.update(cx, |state, cx| {
            state.toggle_sort(SortColumn::Size);
            cx.notify();
            state.listing_revision
        });
        assert!(cx.debug_bounds(arrow).is_some(), "{arrow}");
        state.read_with(cx, |state, _| assert_eq!(state.listing_revision, shown));
        cx.run_until_parked();
        assert!(cx.debug_bounds(arrow).is_some(), "{arrow}");
    }

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn a_view_that_keeps_the_order_is_shown_at_once(cx: &mut TestAppContext) {
    let dir = fixture("view_during_a_sort", 0);
    let (main, cx) = open_window(cx, &dir);
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, _| {
            state.set_current_sort_column(SortColumn::Size);
            state.set_current_view_mode(ViewMode::CompactList);
            assert_eq!(state.view_mode, ViewMode::CompactList);
            assert_eq!(state.sort_column, SortColumn::Name);

            state.set_current_group_items(true);
            state.set_current_view_mode(ViewMode::Grid);
            assert_eq!(state.view_mode, ViewMode::CompactList);
            assert!(!state.is_grouped_grid());
            state.toggle_group_items();
            assert_eq!(state.view_mode, ViewMode::Grid);
        })
    });
    cx.run_until_parked();
    main.read_with(cx, |main, cx| {
        let state = main.app_state.read(cx);
        assert_eq!(state.view_mode, ViewMode::Grid);
        assert_eq!(state.sort_column, SortColumn::Size);
        assert!(!state.is_grouped_grid());
    });

    let _ = fs::remove_dir_all(&dir);
}

fn noon(date: NaiveDate) -> SystemTime {
    date.and_hms_opt(12, 0, 0)
        .unwrap()
        .and_local_timezone(Local)
        .unwrap()
        .into()
}

fn days_before(today: NaiveDate, days: usize) -> NaiveDate {
    today.iter_days().rev().nth(days).unwrap()
}

fn saved_on(name: &str, date: NaiveDate) -> Entry {
    Entry::new(
        OsString::from(name),
        PathBuf::from("/tmp").join(name),
        false,
    )
    .with_modified(noon(date))
}

fn show_on(main: &Entity<MainView>, today: NaiveDate, cx: &mut VisualTestContext) {
    main.update(cx, |main, cx| {
        main.list.update(cx, |list, cx| {
            list.clock = Box::new(move || today);
            cx.notify();
        })
    });
    cx.run_until_parked();
}

/// Shows `entries` in a grid grouped by `column`, newest first, on the day `today`.
fn show_grouped(
    main: &Entity<MainView>,
    column: SortColumn,
    mut entries: Vec<Entry>,
    today: NaiveDate,
    cx: &mut VisualTestContext,
) {
    let newest_first = SortDirection::Descending;
    sort_entries_grouped_with_date(
        &mut entries,
        column,
        newest_first,
        true,
        false,
        today,
        system_time_to_local_date,
    );
    show_on(main, today, cx);
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state.set_current_view_mode(ViewMode::Grid);
            state.set_current_group_items(true);
            state.set_current_sort(column, newest_first);
            state.set_entries(entries);
            cx.notify();
        })
    });
    cx.run_until_parked();
}

fn scroll_grouped_to(
    main: &Entity<MainView>,
    item_ix: usize,
    offset_in_item: Pixels,
    cx: &mut VisualTestContext,
) {
    main.update(cx, |main, cx| {
        main.list.update(cx, |list, cx| {
            list.grouped_list_state.scroll_to(ListOffset {
                item_ix,
                offset_in_item,
            });
            cx.notify();
        })
    });
    cx.run_until_parked();
}

fn grouped_scroll_top(main: &Entity<MainView>, cx: &mut VisualTestContext) -> (usize, Pixels) {
    main.read_with(cx, |main, cx| {
        let top = main.list.read(cx).grouped_list_state.logical_scroll_top();
        (top.item_ix, top.offset_in_item)
    })
}

fn listed_names(main: &Entity<MainView>, cx: &mut VisualTestContext) -> Vec<String> {
    main.read_with(cx, |main, cx| {
        let entries = &main.app_state.read(cx).entries;
        entries.iter().map(Entry::display_name).collect()
    })
}

#[gpui::test]
fn date_groups_are_rebuilt_when_the_local_day_changes(cx: &mut TestAppContext) {
    let dir = fixture("grouped_grid_midnight", 0);
    let (main, cx) = open_window(cx, &dir);
    let day = |day| NaiveDate::from_ymd_opt(2026, 12, day).unwrap();
    let labels = |cx: &mut VisualTestContext| {
        main.read_with(cx, |main, cx| main.list.read(cx).grouped_section_labels())
    };

    for column in [SortColumn::Date, SortColumn::Created, SortColumn::Accessed] {
        let entry = |name: &str, is_dir, time| {
            let mut entry = Entry::new(OsString::from(name), dir.join(name), is_dir);
            match column {
                SortColumn::Created => entry.created = Some(time),
                SortColumn::Accessed => entry.accessed = Some(time),
                _ => entry.modified = Some(time),
            }
            entry
        };
        // The text of the two files is the same, so only their times can tell them apart.
        let entries = vec![
            entry("a_sub", true, noon(day(7))),
            entry("newer.txt", false, noon(day(13)) + Duration::from_secs(1)),
            entry("a.txt", false, noon(day(13))),
        ];

        // All are 7 to 13 days old: one group, with the folder first.
        show_grouped(&main, column, entries, day(20), cx);
        assert_eq!(
            listed_names(&main, cx),
            ["a_sub", "newer.txt", "a.txt"],
            "{column:?}"
        );
        assert_eq!(labels(cx), ["Uma semana atrás (Dezembro, 2026)"]);

        // A day later the folder leaves the group, so the order has to change with the headings.
        show_on(&main, day(21), cx);
        assert_eq!(
            listed_names(&main, cx),
            ["newer.txt", "a.txt", "a_sub"],
            "{column:?}"
        );
        assert_eq!(
            labels(cx),
            [
                "Uma semana atrás (Dezembro, 2026)",
                "Duas semanas atrás (Dezembro, 2026)"
            ]
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn rebuilding_date_groups_at_midnight_keeps_the_files_on_screen(cx: &mut TestAppContext) {
    let dir = fixture("grouped_grid_midnight_scroll", 0);
    let (main, cx) = open_window(cx, &dir);
    let today = NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();

    // Except at the start, groups above these rows merge or split overnight.
    for (files_per_day, top_rows) in [(1, [0, 14, 17, 20]), (5, [0, 20, 33, 50])] {
        let days = today.iter_days().rev().take(60);
        let entries: Vec<Entry> = days
            .flat_map(|day| (0..files_per_day).map(move |_| day))
            .enumerate()
            .map(|(i, day)| saved_on(&format!("file_{i:03}.txt"), day))
            .collect();
        show_grouped(&main, SortColumn::Date, entries, today, cx);

        for (top_row, hidden_part) in top_rows.map(|row| [(row, px(0.)), (row, px(20.))]).concat() {
            show_on(&main, today, cx);
            scroll_grouped_to(&main, top_row, hidden_part, cx);

            // The first file whose tile is at least partly visible.
            let (name, height) = main.read_with(cx, |main, cx| {
                let entries = &main.app_state.read(cx).entries;
                let list = main.list.read(cx);
                let (ix, y) = (0..entries.len())
                    .map(|ix| (ix, list.grouped_row_y(ix).unwrap()))
                    .find(|(_, y)| *y + GRID_ROW_HEIGHT > px(0.))
                    .unwrap();
                (entries[ix].display_name(), y)
            });

            show_on(&main, today.succ_opt().unwrap(), cx);
            let height_after = main.read_with(cx, |main, cx| {
                let entries = &main.app_state.read(cx).entries;
                let ix = entries.iter().position(|e| e.display_name() == name);
                main.list.read(cx).grouped_row_y(ix.unwrap()).unwrap()
            });
            assert!(
                (height_after - height).abs() < px(0.5),
                "{files_per_day} files a day, from row {top_row} + {hidden_part}: \
                 {name} moved from {height} to {height_after}"
            );
        }
    }

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn a_list_at_its_start_stays_there_when_date_groups_are_rebuilt(cx: &mut TestAppContext) {
    let dir = fixture("grouped_grid_midnight_start", 0);
    let (main, cx) = open_window(cx, &dir);
    let today = NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();
    let mut entries: Vec<Entry> = days_before(today, 7)
        .iter_days()
        .rev()
        .take(30)
        .enumerate()
        .map(|(i, day)| saved_on(&format!("file_{i:03}.txt"), day))
        .collect();
    entries[6].is_dir = true;

    show_grouped(&main, SortColumn::Date, entries, today, cx);
    scroll_grouped_to(&main, 0, px(0.), cx);
    assert_eq!(listed_names(&main, cx)[0], "file_006.txt");

    // The folder that led the first group is now in a later one.
    show_on(&main, today.succ_opt().unwrap(), cx);
    assert_eq!(listed_names(&main, cx)[0], "file_000.txt");
    assert_eq!(grouped_scroll_top(&main, cx), (0, px(0.)));

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn a_sort_by_date_that_midnight_interrupts_uses_the_new_day(cx: &mut TestAppContext) {
    let dir = fixture("grouped_grid_midnight_sort", 0);
    let (main, cx) = open_window(cx, &dir);
    let today = local_today();
    // Both are from the last week today, and in different groups tomorrow.
    let entries = vec![
        saved_on("newer.txt", days_before(today, 5)),
        saved_on("older.txt", days_before(today, 6)),
    ];
    show_grouped(&main, SortColumn::Name, entries, today, cx);
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, _| {
            state.set_current_sort(SortColumn::Date, SortDirection::Ascending);
            state.regroup_by_date(today.succ_opt().unwrap());
            assert_eq!(state.sort_column, SortColumn::Date);
            assert_eq!(state.entries[0].name(), "older.txt");
        })
    });
    let revision = |cx: &mut VisualTestContext| {
        main.read_with(cx, |main, cx| main.app_state.read(cx).listing_revision)
    };
    let regrouped = revision(cx);
    cx.run_until_parked();
    assert_eq!(revision(cx), regrouped, "the sort is over");

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn a_folder_read_before_midnight_is_grouped_by_the_new_day(cx: &mut TestAppContext) {
    let dir = fixture("grouped_grid_read_before_midnight", 2);
    let (main, cx) = open_window(cx, &dir);
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, _| {
            state.set_group_items(true);
            state.set_view_mode(ViewMode::Grid);
            state.set_sort(SortColumn::Date, SortDirection::Descending);
        });
        main.list.update(cx, |list, cx| {
            list.clock = Box::new(|| local_today().succ_opt().unwrap());
            cx.notify();
        });
    });
    cx.run_until_parked();
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, _| state.reload_entries())
    });
    cx.run_until_parked();
    let labels = main.read_with(cx, |main, cx| main.list.read(cx).grouped_section_labels());
    assert!(labels[0].starts_with("Ontem"), "{labels:?}");

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn a_listing_that_arrives_with_the_new_day_opens_at_its_start(cx: &mut TestAppContext) {
    let dir = fixture("grouped_grid_midnight_listing", 0);
    let (main, cx) = open_window(cx, &dir);
    let today = NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();
    let files = |prefix: &str| -> Vec<Entry> {
        (0..60)
            .map(|i| saved_on(&format!("{prefix}_{i:02}.txt"), days_before(today, i)))
            .collect()
    };
    show_grouped(&main, SortColumn::Date, files("old"), today, cx);
    scroll_grouped_to(&main, 14, px(0.), cx);

    main.update(cx, |main, cx| {
        main.app_state
            .update(cx, |state, _| state.set_entries(files("new")))
    });
    show_on(&main, today.succ_opt().unwrap(), cx);
    assert_eq!(grouped_scroll_top(&main, cx), (0, px(0.)));

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn a_folder_with_the_paths_of_the_one_before_opens_at_its_start(cx: &mut TestAppContext) {
    let dir = fixture("grouped_grid_same_paths", 60);
    let (main, cx) = open_window(cx, &dir);
    let today = local_today();
    let entries = main.read_with(cx, |main, cx| (*main.app_state.read(cx).entries).clone());
    show_grouped(&main, SortColumn::Name, entries.clone(), today, cx);
    scroll_grouped_to(&main, 5, px(0.), cx);

    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state.current_location = Location::Remote {
                profile_id: "srv".into(),
                path: dir.clone(),
            };
            state.set_entries(entries);
            cx.notify();
        })
    });
    cx.run_until_parked();
    assert_eq!(grouped_scroll_top(&main, cx), (0, px(0.)));

    let _ = fs::remove_dir_all(&dir);
}

/// A grid grouped by date of 60 files, one a day, scrolled down.
fn show_scrolled_groups(
    main: &Entity<MainView>,
    today: NaiveDate,
    cx: &mut VisualTestContext,
) -> Vec<Entry> {
    let entries: Vec<_> = (0..60)
        .map(|i| saved_on(&format!("old_{i:02}.txt"), days_before(today, i)))
        .collect();
    show_grouped(main, SortColumn::Date, entries, today, cx);
    scroll_grouped_to(main, 14, px(0.), cx);
    main.read_with(cx, |main, cx| main.app_state.read(cx).entries.to_vec())
}

/// The names of the files whose tiles are at least partly on screen, and where their rows start.
fn grouped_files_on_screen(
    main: &Entity<MainView>,
    cx: &mut VisualTestContext,
) -> Vec<(String, Pixels)> {
    main.read_with(cx, |main, cx| {
        let list = main.list.read(cx);
        let height = list.grouped_list_state.viewport_bounds().size.height;
        let entries = main.app_state.read(cx).entries.iter().enumerate();
        entries
            .map(|(ix, entry)| (entry.display_name(), list.grouped_row_y(ix).unwrap()))
            .filter(|(_, y)| *y + GRID_ROW_HEIGHT > px(0.) && *y < height)
            .collect()
    })
}

#[gpui::test]
fn a_grouped_grid_keeps_its_place_when_the_first_files_on_screen_leave_it(cx: &mut TestAppContext) {
    let dir = fixture("grouped_grid_first_leaves", 0);
    let (main, cx) = open_window(cx, &dir);
    let today = NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();
    type Change = fn(&mut Entry, NaiveDate) -> bool;
    let deleted: Change = |_, _| false;
    let written_today: Change = |entry, today| {
        entry.modified = Some(noon(today));
        true
    };

    for change in [deleted, written_today] {
        for changed_files in [1, 2] {
            let mut entries = show_scrolled_groups(&main, today, cx);
            let before = grouped_files_on_screen(&main, cx);
            let changed: Vec<_> = before[..changed_files]
                .iter()
                .map(|(name, _)| name)
                .collect();
            entries.retain_mut(|entry| {
                !changed.contains(&&entry.display_name()) || change(entry, today)
            });
            // Those written today come first, under the heading of the day.
            entries.sort_by_key(|entry| std::cmp::Reverse(entry.modified));
            show_entries(&main, entries, cx);
            cx.run_until_parked();

            let (name, y) = &before[changed_files];
            let after = grouped_files_on_screen(&main, cx);
            let y_after = after
                .iter()
                .find(|(other, _)| other == name)
                .map(|(_, y)| *y);
            assert!(
                y_after.is_some_and(|after| (after - *y).abs() < px(0.5)),
                "{name} moved from {y} to {y_after:?}"
            );
        }
    }

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn a_grouped_grid_keeps_its_offset_when_every_file_on_screen_leaves_it(cx: &mut TestAppContext) {
    let dir = fixture("grouped_grid_all_leave", 0);
    let (main, cx) = open_window(cx, &dir);
    let today = NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();
    let height_of = |name: &str, cx: &mut VisualTestContext| {
        main.read_with(cx, |main, cx| {
            let entries = &main.app_state.read(cx).entries;
            let ix = entries.iter().position(|e| e.display_name() == name);
            main.list.read(cx).grouped_row_y(ix.unwrap()).unwrap()
        })
    };

    // Those on screen are deleted. The ones below take their place, and the one above stays,
    // whether or not files arrive at the start.
    for new_files in [0, 40] {
        let old = show_scrolled_groups(&main, today, cx);
        let on_screen = grouped_files_on_screen(&main, cx);
        let first = old.iter().position(|e| e.display_name() == on_screen[0].0);
        let above = old[first.unwrap() - 1].display_name();
        let before = height_of(&above, cx);
        let new = (0..new_files).map(|i| saved_on(&format!("new_{i:02}.txt"), today));
        let kept = old.into_iter().filter(|entry| {
            !on_screen
                .iter()
                .any(|(name, _)| *name == entry.display_name())
        });
        show_entries(&main, new.chain(kept).collect(), cx);
        cx.run_until_parked();
        let after = height_of(&above, cx);
        assert!((after - before).abs() < px(0.5), "{before} became {after}");
    }

    // All the files are written again, in the opposite order.
    let mut entries = show_scrolled_groups(&main, today, cx);
    let scrolled = |cx: &mut VisualTestContext| {
        main.read_with(cx, |main, cx| -main.list.read(cx).grouped_row_y(0).unwrap())
    };
    let before = scrolled(cx);
    for (i, entry) in entries.iter_mut().enumerate() {
        entry.modified = Some(noon(days_before(today, 60 - i)));
    }
    entries.reverse();
    show_entries(&main, entries, cx);
    cx.run_until_parked();
    let after = scrolled(cx);
    assert!((after - before).abs() < px(0.5), "{before} became {after}");

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn a_grouped_grid_keeps_its_place_when_two_listings_arrive_before_a_frame(cx: &mut TestAppContext) {
    let dir = fixture("grouped_grid_two_listings", 0);
    let (main, cx) = open_window(cx, &dir);
    let today = NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();
    let old = show_scrolled_groups(&main, today, cx);
    let before = grouped_files_on_screen(&main, cx);
    let new = (0..30).map(|i| saved_on(&format!("new_{i:02}.txt"), today));
    let entries: Vec<_> = new.chain(old).collect();

    main.update(cx, |main, cx| {
        let selected = entries.iter().position(|e| e.display_name() == before[0].0);
        main.app_state
            .update(cx, |state, _| state.set_entries(entries.clone()));
        main.list.update(cx, |list, cx| {
            list.app_state
                .update(cx, |state, _| state.select_index(selected.unwrap()));
            // A key works out the rows of the first listing, which is never drawn.
            list.select_next(cx);
        });
        main.app_state.update(cx, |state, cx| {
            state.set_entries(entries);
            cx.notify();
        });
    });
    cx.run_until_parked();
    assert_eq!(grouped_files_on_screen(&main, cx)[0], before[0]);

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn sorting_a_grouped_grid_shows_its_start(cx: &mut TestAppContext) {
    let dir = fixture("grouped_grid_sorted", 0);
    let (main, cx) = open_window(cx, &dir);
    let today = NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();
    for (column, direction) in [
        (SortColumn::Date, SortDirection::Ascending),
        (SortColumn::Name, SortDirection::Descending),
    ] {
        show_scrolled_groups(&main, today, cx);
        main.update(cx, |main, cx| {
            main.app_state.update(cx, |state, cx| {
                state.set_current_sort(column, direction);
                cx.notify();
            })
        });
        cx.run_until_parked();
        assert_eq!(grouped_scroll_top(&main, cx), (0, px(0.)), "{column:?}");
    }

    let _ = fs::remove_dir_all(&dir);
}

/// `count` files of `today`, in the order of a grouped grid.
fn files_of(today: NaiveDate, prefix: &str, count: usize) -> Vec<Entry> {
    (0..count)
        .map(|i| saved_on(&format!("{prefix}_{i:04}.txt"), today))
        .collect()
}

fn grouped_scroll_px(main: &Entity<MainView>, cx: &mut VisualTestContext) -> Pixels {
    main.read_with(cx, |main, cx| {
        GROUP_HEADER_FIRST_HEIGHT - main.list.read(cx).grouped_row_y(0).unwrap()
    })
}

/// Lists `entries` and lets everything that follows from it end.
fn land(main: &Entity<MainView>, entries: &[Entry], cx: &mut VisualTestContext) {
    show_entries(main, entries.to_vec(), cx);
    cx.run_until_parked();
}

fn assert_scrolled_to(
    main: &Entity<MainView>,
    expected: Pixels,
    when: &str,
    cx: &mut VisualTestContext,
) {
    let scroll = grouped_scroll_px(main, cx);
    assert!(
        (scroll - expected).abs() < px(0.5),
        "{when}: at {scroll} instead of {expected}"
    );
}

#[gpui::test]
fn files_that_come_and_go_above_the_screen_do_not_move_a_grouped_grid(cx: &mut TestAppContext) {
    let dir = fixture("grouped_grid_come_and_go", 0);
    let (main, cx) = open_window(cx, &dir);
    let today = NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();
    let files = files_of(today, "file", 300);
    let with_download = [files_of(today, "download", 1), files.clone()].concat();
    show_grouped(&main, SortColumn::Date, files.clone(), today, cx);

    let tops = [(20, px(0.)), (20, px(30.)), (usize::MAX, px(0.))];
    for (top_row, hidden_part) in tops {
        // The second time, the user has scrolled since the file to follow was chosen.
        scroll_grouped_to(&main, top_row, hidden_part, cx);
        let before = grouped_scroll_px(&main, cx);
        for _ in 0..8 {
            land(&main, &with_download, cx);
            land(&main, &files, cx);
        }
        assert_scrolled_to(&main, before, &format!("{top_row} + {hidden_part}"), cx);
    }

    // The end of the list takes a row away once, and the grid stays there.
    let with_last = [files.clone(), files_of(today, "last", 1)].concat();
    land(&main, &with_last, cx);
    scroll_grouped_to(&main, usize::MAX, px(0.), cx);
    let before = grouped_scroll_px(&main, cx);
    for _ in 0..8 {
        land(&main, &files, cx);
        assert_scrolled_to(&main, before - GRID_ROW_HEIGHT, "one row less", cx);
        land(&main, &with_last, cx);
        assert_scrolled_to(&main, before - GRID_ROW_HEIGHT, "the last is back", cx);
    }

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn a_sort_that_is_undone_does_not_move_a_grouped_grid(cx: &mut TestAppContext) {
    let dir = fixture("grouped_grid_undone_sort", 0);
    let (main, cx) = open_window(cx, &dir);
    let today = NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();
    let files = files_of(today, "file", 300);
    let with_download = [files_of(today, "download", 1), files.clone()].concat();
    let sort = |column, cx: &mut VisualTestContext| {
        main.update(cx, |main, cx| {
            main.app_state.update(cx, |state, cx| {
                state.set_current_sort(column, SortDirection::Descending);
                cx.notify();
            })
        })
    };
    show_grouped(&main, SortColumn::Date, files.clone(), today, cx);
    scroll_grouped_to(&main, 20, px(30.), cx);
    let before = grouped_scroll_px(&main, cx);

    // A sort is shown by its third task.
    for tasks_between in 0..3 {
        land(&main, &with_download, cx);
        sort(SortColumn::Name, cx);
        let shown = |cx: &mut VisualTestContext| {
            main.read_with(cx, |main, cx| main.app_state.read(cx).listing_revision)
        };
        let revision = shown(cx);
        for _ in 0..tasks_between {
            cx.executor().tick();
        }
        assert_eq!(shown(cx), revision, "not shown yet");
        sort(SortColumn::Date, cx);
        land(&main, &files, cx);
        assert_scrolled_to(&main, before, &format!("after {tasks_between}"), cx);
    }

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn files_deleted_above_the_screen_move_a_grouped_grid_as_much_as_its_files(
    cx: &mut TestAppContext,
) {
    let dir = fixture("grouped_grid_deleted_above", 0);
    let (main, cx) = open_window(cx, &dir);
    let today = NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();
    let mut files = files_of(today, "file", 300);
    show_grouped(&main, SortColumn::Date, files.clone(), today, cx);
    let cols = main.read_with(cx, |main, cx| main.list.read(cx).grid_columns());
    assert!(cols > 1);

    for top_row in [30, 20] {
        scroll_grouped_to(&main, top_row, px(0.), cx);
        let before = grouped_scroll_px(&main, cx);
        for _ in 0..2 * cols {
            files.remove(0);
            land(&main, &files, cx);
        }
        assert_scrolled_to(&main, before - GRID_ROW_HEIGHT * 2., "two rows deleted", cx);
    }

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn files_created_at_the_end_do_not_pull_a_grouped_grid_along(cx: &mut TestAppContext) {
    let dir = fixture("grouped_grid_new_end", 0);
    let (main, cx) = open_window(cx, &dir);
    let today = NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();
    let files = files_of(today, "file", 300);
    let new = files_of(today, "new", 100);
    show_grouped(&main, SortColumn::Date, files.clone(), today, cx);
    let cols = main.read_with(cx, |main, cx| main.list.read(cx).grid_columns());

    // How many files each listing still has: none of those on screen, some of them, and fewer
    // and fewer.
    let one_by_one: Vec<usize> = (200..300).rev().collect();
    for listings in [&[200][..], &[300 - 2 * cols], &[290, 200], &one_by_one] {
        land(&main, &files, cx);
        scroll_grouped_to(&main, usize::MAX, px(0.), cx);
        let at_end = grouped_scroll_px(&main, cx);
        for left in listings {
            land(&main, &files[..*left], cx);
        }
        let left = *listings.last().unwrap();
        let shorter = grouped_scroll_px(&main, cx);
        let rows_gone = (300_usize.div_ceil(cols) - left.div_ceil(cols)) as f32;
        let expected = at_end - GRID_ROW_HEIGHT * rows_gone;
        assert_scrolled_to(&main, expected, "at the new end", cx);
        for count in 1..=100 {
            land(&main, &[&files[..left], &new[..count]].concat(), cx);
            let when = format!("{} listings, {left} left, {count} created", listings.len());
            assert_scrolled_to(&main, shorter, &when, cx);
        }
    }

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn files_created_where_the_ones_on_screen_were_do_not_push_those_seen_now(cx: &mut TestAppContext) {
    let dir = fixture("grouped_grid_new_middle", 0);
    let (main, cx) = open_window(cx, &dir);
    let today = NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();
    let files = files_of(today, "file", 300);
    show_grouped(&main, SortColumn::Date, files.clone(), today, cx);
    scroll_grouped_to(&main, 20, px(0.), cx);
    let gone = grouped_files_on_screen(&main, cx);
    let first = files
        .iter()
        .position(|entry| entry.display_name() == gone[0].0)
        .unwrap();
    let (above, below) = (&files[..first], &files[first + gone.len()..]);
    land(&main, &[above, below].concat(), cx);

    let seen = grouped_files_on_screen(&main, cx);
    let new = files_of(today, "new", 40);
    land(&main, &[above, &new[..], below].concat(), cx);
    assert_eq!(grouped_files_on_screen(&main, cx), seen);

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn a_grouped_grid_forgets_the_file_it_followed_once_it_was_at_its_start(cx: &mut TestAppContext) {
    let dir = fixture("grouped_grid_forgets", 0);
    let (main, cx) = open_window(cx, &dir);
    let today = NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();
    let files = files_of(today, "file", 300);
    show_grouped(&main, SortColumn::Date, files.clone(), today, cx);
    scroll_grouped_to(&main, 20, px(0.), cx);
    let before = grouped_scroll_px(&main, cx);
    land(&main, &files, cx);

    scroll_grouped_to(&main, 0, px(0.), cx);
    let more = [files_of(today, "a_new", 100), files].concat();
    land(&main, &more, cx);
    scroll_grouped_to(&main, 20, px(0.), cx);
    land(&main, &more, cx);
    assert_scrolled_to(&main, before, "at the same height as the first time", cx);

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn a_grouped_grid_follows_its_file_past_a_listing_that_was_never_drawn(cx: &mut TestAppContext) {
    let dir = fixture("grouped_grid_never_drawn", 0);
    let (main, cx) = open_window(cx, &dir);
    let today = NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();
    let files = files_of(today, "file", 300);
    let with_download = [files_of(today, "download", 1), files.clone()].concat();
    show_grouped(&main, SortColumn::Date, files.clone(), today, cx);
    scroll_grouped_to(&main, 20, px(0.), cx);
    let before = grouped_scroll_px(&main, cx);
    let on_screen = grouped_files_on_screen(&main, cx)[0].0.clone();
    let selected = files.iter().position(|e| e.display_name() == on_screen);

    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, _| {
            state.set_entries(with_download);
            state.select_index(selected.unwrap() + 1);
        });
        // A key works out the rows of the first listing, which is never drawn.
        main.list.update(cx, |list, cx| list.select_next(cx));
        main.app_state.update(cx, |state, cx| {
            state.set_entries(files.clone());
            cx.notify();
        });
    });
    cx.run_until_parked();
    assert_scrolled_to(&main, before, "the file is where it was", cx);

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn a_key_pressed_between_two_listings_keeps_what_it_shows(cx: &mut TestAppContext) {
    let dir = fixture("grouped_grid_key_between", 0);
    let (main, cx) = open_window(cx, &dir);
    let today = NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();
    let files = files_of(today, "file", 300);
    show_grouped(&main, SortColumn::Date, files.clone(), today, cx);
    scroll_grouped_to(&main, 5, px(0.), cx);

    let more = [files_of(today, "a_new", 100), files].concat();
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, _| {
            state.set_entries(more.clone());
            state.select_index(250);
        });
        main.list.update(cx, |list, cx| list.select_next(cx));
        main.app_state.update(cx, |state, cx| {
            state.set_entries(more);
            cx.notify();
        });
    });
    cx.run_until_parked();
    let selected = selected_names(&main, cx);
    let on_screen = grouped_files_on_screen(&main, cx);
    assert!(
        on_screen.iter().any(|(name, _)| *name == selected[0]),
        "{selected:?} is not among {on_screen:?}"
    );

    let _ = fs::remove_dir_all(&dir);
}

/// Looking for a file to follow must not cost more in a larger folder.
#[gpui::test]
fn a_grouped_grid_looks_for_a_file_to_follow_only_nearby(cx: &mut TestAppContext) {
    let dir = fixture("grouped_grid_far_files", 0);
    let (main, cx) = open_window(cx, &dir);
    let today = NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();
    let files = files_of(today, "file", 6_000);
    show_grouped(&main, SortColumn::Date, files.clone(), today, cx);
    let cols = main.read_with(cx, |main, cx| main.list.read(cx).grid_columns());
    scroll_grouped_to(&main, 2_500 / cols, px(0.), cx);
    let before = grouped_scroll_px(&main, cx);

    // The nearest file left above the screen moved down, but it is too far away to be followed.
    let new = files_of(today, "a_new", 10 * cols);
    land(
        &main,
        &[&new[..], &files[..1_400], &files[2_700..]].concat(),
        cx,
    );
    assert_scrolled_to(&main, before, "1,300 files deleted", cx);

    land(&main, &files_of(today, "other", 6_000), cx);
    assert_scrolled_to(&main, before, "all of them replaced", cx);

    let _ = fs::remove_dir_all(&dir);
}

/// Only a change of the listing keeps the place.
#[gpui::test]
fn a_grouped_grid_drawn_in_another_way_shows_its_start(cx: &mut TestAppContext) {
    let dir = fixture("grouped_grid_other_way", 0);
    let (main, cx) = open_window(cx, &dir);
    let today = NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();
    type Change = fn(&mut AppState);
    let change = |change: Change, cx: &mut VisualTestContext| {
        main.update(cx, |main, cx| {
            main.app_state.update(cx, |state, cx| {
                change(state);
                cx.notify();
            })
        });
        cx.run_until_parked();
    };

    show_scrolled_groups(&main, today, cx);
    change(
        |state| state.settings.grid_icon_size = MAX_GRID_ICON_SIZE,
        cx,
    );
    assert_eq!(grouped_scroll_top(&main, cx), (0, px(0.)), "tile size");

    let mut entries = show_scrolled_groups(&main, today, cx);
    change(|state| state.set_current_view_mode(ViewMode::Details), cx);
    entries.pop();
    show_entries(&main, entries, cx);
    change(|state| state.set_current_view_mode(ViewMode::Grid), cx);
    assert_eq!(grouped_scroll_top(&main, cx), (0, px(0.)), "view mode");

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn grid_labels_are_cut_again_for_another_width_or_font(cx: &mut TestAppContext) {
    let dir = fixture("grid_labels_again", 1);
    let (main, cx) = open_window(cx, &dir);
    let label = |cx: &mut VisualTestContext| {
        main.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        let label = main.read_with(cx, |main, cx| main.list.read(cx).cached_label(1));
        // Held by the caller, so that no later label can take its address.
        label.unwrap().0
    };
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state.set_view_mode(ViewMode::Grid);
            cx.notify();
        })
    });
    let first = label(cx);
    assert_eq!(label(cx).as_ptr(), first.as_ptr(), "nothing changed");

    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state.settings.grid_icon_size = MAX_GRID_ICON_SIZE;
            cx.notify();
        })
    });
    let wider = label(cx);
    assert_ne!(wider.as_ptr(), first.as_ptr());

    cx.update(|_, cx| {
        let mut fonts = Fonts::get(cx);
        fonts.sans = "Another Font".into();
        cx.set_global(fonts);
    });
    assert_ne!(label(cx).as_ptr(), wider.as_ptr());

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn groups_prepared_for_another_column_are_not_shown(cx: &mut TestAppContext) {
    let dir = fixture("grouped_grid_other_column", 0);
    let (main, cx) = open_window(cx, &dir);
    let entries = vec![
        entry_in(&dir, "b.txt", false),
        entry_in(&dir, "a.txt", false),
    ];
    show_grouped(&main, SortColumn::Name, entries.clone(), local_today(), cx);
    let labels = |cx: &mut VisualTestContext| {
        main.read_with(cx, |main, cx| main.list.read(cx).grouped_section_labels())
    };
    let by_name = labels(cx);

    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state.apply_listing(PreparedListing::new(entries, Some(SortColumn::Size)));
            cx.notify();
        })
    });
    cx.run_until_parked();
    assert_eq!(labels(cx), by_name);

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn the_ends_of_the_list_limit_the_scroll_when_date_groups_are_rebuilt(cx: &mut TestAppContext) {
    let dir = fixture("grouped_grid_midnight_ends", 0);
    let (main, cx) = open_window(cx, &dir);
    let today = NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();
    let files = |prefix: &'static str, count: usize, age: usize| {
        (0..count).map(move |i| saved_on(&format!("{prefix}_{i:02}.txt"), days_before(today, age)))
    };

    // The last two groups merge, so the list gets shorter below the files on screen.
    let entries = files("a", 60, 1)
        .chain(files("b", 1, 6))
        .chain(files("c", 1, 7));
    show_grouped(&main, SortColumn::Date, entries.collect(), today, cx);
    scroll_grouped_to(&main, usize::MAX, px(0.), cx);
    let space_below = |cx: &mut VisualTestContext| {
        main.read_with(cx, |main, cx| {
            let list = main.list.read(cx);
            let last = main.app_state.read(cx).entries.len() - 1;
            let visible = list.grouped_list_state.viewport_bounds().size.height;
            visible - list.grouped_row_y(last).unwrap() - GRID_ROW_HEIGHT
        })
    };
    assert!(space_below(cx).abs() < px(0.5), "{}", space_below(cx));
    show_on(&main, today.succ_opt().unwrap(), cx);
    assert!(space_below(cx).abs() < px(0.5), "{}", space_below(cx));

    // The first two groups merge, and the heading of the first one is the shorter.
    let entries = files("a", 1, 6).chain(files("b", 60, 7));
    show_grouped(&main, SortColumn::Date, entries.collect(), today, cx);
    scroll_grouped_to(&main, 2, px(0.), cx);
    show_on(&main, today.succ_opt().unwrap(), cx);
    assert_eq!(grouped_scroll_top(&main, cx), (0, px(0.)));

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn the_height_of_a_grouped_row_is_where_it_is_painted(cx: &mut TestAppContext) {
    let dir = fixture("grouped_grid_row_height", 0);
    let (main, cx) = open_window(cx, &dir);
    let today = NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();
    let entries = (0..60).map(|i| saved_on(&format!("file_{i:02}.txt"), today));
    show_grouped(&main, SortColumn::Date, entries.collect(), today, cx);
    scroll_grouped_to(&main, 1, px(20.), cx);

    main.read_with(cx, |main, cx| {
        let list = main.list.read(cx);
        let painted = |row| {
            let rows = &list.grouped_list_state;
            rows.bounds_for_item(row).unwrap().top() - rows.viewport_bounds().top()
        };
        let first_row = list.grouped_row_y(0).unwrap();
        let second_row = (1..60)
            .map(|ix| list.grouped_row_y(ix).unwrap())
            .find(|y| *y != first_row);
        assert_eq!((first_row, painted(1)), (px(-20.), px(-20.)));
        assert_eq!(second_row, Some(painted(2)));
    });

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn ctrl_scroll_zooms_grid_icons_without_scrolling(cx: &mut TestAppContext) {
    let dir = fixture("ctrl_scroll_grid", 60);
    let (main, cx) = open_window(cx, &dir);
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state.set_view_mode(ViewMode::Grid);
            cx.notify();
        });
        cx.notify();
    });
    cx.run_until_parked();

    let (list_center, initial_cols) = main.read_with(cx, |main, cx| {
        let list = main.list.read(cx);
        let bounds = list.scroll_handle.0.borrow().base_handle.bounds();
        assert_eq!(
            main.app_state.read(cx).settings.grid_icon_size,
            DEFAULT_GRID_ICON_SIZE
        );
        assert_eq!(list.row_height, GRID_ROW_HEIGHT);
        (bounds.center(), list.grid_columns())
    });

    let ctrl_scroll = |cx: &mut VisualTestContext, delta: ScrollDelta| {
        cx.simulate_event(ScrollWheelEvent {
            position: list_center,
            delta,
            modifiers: Modifiers {
                control: true,
                ..Modifiers::none()
            },
            ..Default::default()
        });
        cx.run_until_parked();
    };

    // Ctrl+Scroll up increases icon size, tile height, and row height without scrolling.
    ctrl_scroll(cx, ScrollDelta::Lines(point(0., 1.)));
    main.read_with(cx, |main, cx| {
        let list = main.list.read(cx);
        let state = main.app_state.read(cx);
        assert_eq!(
            state.settings.grid_icon_size,
            DEFAULT_GRID_ICON_SIZE + GRID_ICON_SIZE_STEP
        );
        assert_eq!(
            list.row_height,
            GRID_ROW_HEIGHT + px(GRID_ICON_SIZE_STEP as f32)
        );
        assert_eq!(list.scroll_handle.0.borrow().base_handle.offset().y, px(0.));
    });

    // Sub-threshold touchpad deltas accumulate instead of jumping immediately.
    ctrl_scroll(cx, ScrollDelta::Pixels(point(px(0.), px(10.))));
    main.read_with(cx, |main, cx| {
        assert_eq!(
            main.app_state.read(cx).settings.grid_icon_size,
            DEFAULT_GRID_ICON_SIZE + GRID_ICON_SIZE_STEP
        );
    });
    ctrl_scroll(cx, ScrollDelta::Pixels(point(px(0.), px(10.))));
    main.read_with(cx, |main, cx| {
        assert_eq!(
            main.app_state.read(cx).settings.grid_icon_size,
            DEFAULT_GRID_ICON_SIZE + GRID_ICON_SIZE_STEP * 2
        );
    });

    // Zooming down clamps at MIN_GRID_ICON_SIZE and fits at least as many columns.
    for _ in 0..20 {
        ctrl_scroll(cx, ScrollDelta::Lines(point(0., -1.)));
    }
    main.read_with(cx, |main, cx| {
        let list = main.list.read(cx);
        assert_eq!(
            main.app_state.read(cx).settings.grid_icon_size,
            MIN_GRID_ICON_SIZE
        );
        assert!(list.grid_columns() >= initial_cols);
        assert_eq!(list.scroll_handle.0.borrow().base_handle.offset().y, px(0.));
    });

    // Zooming up clamps at MAX_GRID_ICON_SIZE and reduces column count.
    for _ in 0..20 {
        ctrl_scroll(cx, ScrollDelta::Lines(point(0., 1.)));
    }
    main.read_with(cx, |main, cx| {
        let list = main.list.read(cx);
        assert_eq!(
            main.app_state.read(cx).settings.grid_icon_size,
            MAX_GRID_ICON_SIZE
        );
        assert!(list.grid_columns() < initial_cols);
        assert_eq!(list.scroll_handle.0.borrow().base_handle.offset().y, px(0.));
    });

    // Regular scroll without Ctrl moves the list and keeps icon size unchanged.
    cx.simulate_event(ScrollWheelEvent {
        position: list_center,
        delta: ScrollDelta::Pixels(point(px(0.), px(-240.))),
        modifiers: Modifiers::none(),
        ..Default::default()
    });
    cx.run_until_parked();
    main.read_with(cx, |main, cx| {
        let list = main.list.read(cx);
        assert_eq!(
            main.app_state.read(cx).settings.grid_icon_size,
            MAX_GRID_ICON_SIZE
        );
        assert!(list.scroll_handle.0.borrow().base_handle.offset().y < px(0.));
    });

    // Grouped grid mode also updates tile row height on Ctrl+Scroll without scrolling.
    let today = NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();
    let entries = (0..40).map(|i| saved_on(&format!("g_{i:02}.txt"), today));
    show_grouped(&main, SortColumn::Date, entries.collect(), today, cx);
    let grouped_center = main.read_with(cx, |main, cx| {
        main.list
            .read(cx)
            .grouped_list_state
            .viewport_bounds()
            .center()
    });
    cx.simulate_event(ScrollWheelEvent {
        position: grouped_center,
        delta: ScrollDelta::Lines(point(0., -1.)),
        modifiers: Modifiers {
            control: true,
            ..Modifiers::none()
        },
        ..Default::default()
    });
    cx.run_until_parked();
    main.read_with(cx, |main, cx| {
        let list = main.list.read(cx);
        assert_eq!(
            main.app_state.read(cx).settings.grid_icon_size,
            MAX_GRID_ICON_SIZE - GRID_ICON_SIZE_STEP
        );
        assert_eq!(list.grouped_list_state.logical_scroll_top().item_ix, 0);
        assert_eq!(
            list.grouped_list_state.logical_scroll_top().offset_in_item,
            px(0.)
        );
    });

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn ctrl_scroll_zooms_details_and_compact_icons_without_scrolling(cx: &mut TestAppContext) {
    let dir = fixture("ctrl_scroll_list", 60);
    let (main, cx) = open_window(cx, &dir);

    let list_center = main.read_with(cx, |main, cx| {
        let list = main.list.read(cx);
        assert_eq!(
            main.app_state.read(cx).settings.list_icon_size,
            DEFAULT_LIST_ICON_SIZE
        );
        assert_eq!(list.row_height, token_size::ROW);
        list.scroll_handle.0.borrow().base_handle.bounds().center()
    });

    let ctrl_scroll = |cx: &mut VisualTestContext, lines_y: f32| {
        cx.simulate_event(ScrollWheelEvent {
            position: list_center,
            delta: ScrollDelta::Lines(point(0., lines_y)),
            modifiers: Modifiers {
                control: true,
                ..Modifiers::none()
            },
            ..Default::default()
        });
        cx.run_until_parked();
    };

    // Details mode grows both icon size and row height without scrolling.
    ctrl_scroll(cx, 1.);
    main.read_with(cx, |main, cx| {
        let list = main.list.read(cx);
        assert_eq!(
            main.app_state.read(cx).settings.list_icon_size,
            DEFAULT_LIST_ICON_SIZE + LIST_ICON_SIZE_STEP
        );
        assert_eq!(
            list.row_height,
            px((DEFAULT_LIST_ICON_SIZE + LIST_ICON_SIZE_STEP) as f32 + 8.)
        );
        assert_eq!(list.scroll_handle.0.borrow().base_handle.offset().y, px(0.));
    });

    // Clamps at MAX_LIST_ICON_SIZE.
    for _ in 0..15 {
        ctrl_scroll(cx, 1.);
    }
    main.read_with(cx, |main, cx| {
        let list = main.list.read(cx);
        assert_eq!(
            main.app_state.read(cx).settings.list_icon_size,
            MAX_LIST_ICON_SIZE
        );
        assert_eq!(list.row_height, px(MAX_LIST_ICON_SIZE as f32 + 8.));
    });

    // Clamps at MIN_LIST_ICON_SIZE while preserving minimum row height.
    for _ in 0..15 {
        ctrl_scroll(cx, -1.);
    }
    main.read_with(cx, |main, cx| {
        let list = main.list.read(cx);
        assert_eq!(
            main.app_state.read(cx).settings.list_icon_size,
            MIN_LIST_ICON_SIZE
        );
        assert_eq!(list.row_height, token_size::ROW);
    });

    // Compact list mode scales row height once the icon exceeds the compact row floor.
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state.set_view_mode(ViewMode::CompactList);
            cx.notify();
        });
        cx.notify();
    });
    cx.run_until_parked();
    main.read_with(cx, |main, cx| {
        assert_eq!(main.list.read(cx).row_height, COMPACT_ROW_HEIGHT);
    });

    // 12 -> 16 -> 20 -> 24 px.
    for _ in 0..3 {
        ctrl_scroll(cx, 1.);
    }
    main.read_with(cx, |main, cx| {
        let list = main.list.read(cx);
        assert_eq!(main.app_state.read(cx).settings.list_icon_size, 24);
        assert_eq!(list.row_height, px(30.));
        assert_eq!(list.scroll_handle.0.borrow().base_handle.offset().y, px(0.));
    });

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn grid_columns_reflow_immediately_on_window_resize(cx: &mut TestAppContext) {
    let dir = fixture("grid_resize_reflow", 40);
    let (main, cx) = open_window(cx, &dir);

    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state.set_view_mode(ViewMode::Grid);
            cx.notify();
        });
        cx.notify();
    });
    cx.run_until_parked();

    let expected_cols = |main: &Entity<MainView>, cx: &mut VisualTestContext| {
        main.read_with(cx, |main, cx| {
            let list = main.list.read(cx);
            let width = list
                .scroll_handle
                .0
                .borrow()
                .base_handle
                .bounds()
                .size
                .width;
            (list.grid_columns(), grid_columns_for_width(width))
        })
    };

    let (cols_1024, painted_1024) = expected_cols(&main, cx);
    assert_eq!(cols_1024, painted_1024);

    // Resize wide (e.g. closing a tiled executable window beside Kwatí) without any extra event.
    cx.simulate_resize(size(px(1600.), px(900.)));
    let (cols_1600, painted_1600) = expected_cols(&main, cx);
    assert_eq!(cols_1600, painted_1600);
    assert!(cols_1600 > cols_1024);

    // Resize narrow (e.g. a tiled executable window opening beside Kwatí) without any extra event.
    cx.simulate_resize(size(px(720.), px(720.)));
    let (cols_720, painted_720) = expected_cols(&main, cx);
    assert_eq!(cols_720, painted_720);
    assert!(cols_720 < cols_1600);

    // Same invariant holds for grouped grid mode.
    let today = NaiveDate::from_ymd_opt(2026, 12, 20).unwrap();
    let entries = (0..40).map(|i| saved_on(&format!("g_{i:02}.txt"), today));
    show_grouped(&main, SortColumn::Date, entries.collect(), today, cx);

    cx.simulate_resize(size(px(1700.), px(900.)));
    let (grouped_cols_1700, grouped_painted_1700) = main.read_with(cx, |main, cx| {
        let list = main.list.read(cx);
        let width = list.grouped_list_state.viewport_bounds().size.width;
        (list.grid_columns(), grid_columns_for_width(width))
    });
    assert_eq!(grouped_cols_1700, grouped_painted_1700);

    cx.simulate_resize(size(px(800.), px(720.)));
    let (grouped_cols_800, grouped_painted_800) = main.read_with(cx, |main, cx| {
        let list = main.list.read(cx);
        let width = list.grouped_list_state.viewport_bounds().size.width;
        (list.grid_columns(), grid_columns_for_width(width))
    });
    assert_eq!(grouped_cols_800, grouped_painted_800);
    assert!(grouped_cols_800 < grouped_cols_1700);

    let _ = fs::remove_dir_all(&dir);
}
