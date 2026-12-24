//! The sidebar and preview give way to the file list as the window narrows, and follow the
//! pointer when their edges are dragged.

use std::fs;
use std::path::PathBuf;

use gpui::{
    point, px, size, AppContext as _, Entity, ExternalPaths, FileDropEvent, Modifiers, MouseButton,
    Pixels, TestAppContext, VisualTestContext,
};
use kwati_core::{Location, MotionPreference, ViewMode};
use kwati_gui::layout::{
    sheet_left_margin, PanelLayout, ResolvedLayout, SidebarWidth, LIST_MIN, PREVIEW_DEFAULT,
    PREVIEW_MIN, SHEET_BORDER, SHEET_MARGIN, SIDEBAR_COMPACT, SIDEBAR_DEFAULT, SIDEBAR_MIN,
    WINDOW_MIN_WIDTH,
};
use kwati_gui::state::AppState;
use kwati_gui::views::MainView;

/// What the sheet takes from the width beside the sidebar: its right margin and its outline.
fn sheet_edges() -> Pixels {
    SHEET_MARGIN + SHEET_BORDER * 2.
}

/// The preview's left edge, with the window 1024 px wide and the preview this wide.
fn preview_edge(preview: Pixels) -> Pixels {
    px(1024.) - SHEET_MARGIN - SHEET_BORDER - preview
}

fn expanded(sidebar: Pixels, preview: Pixels) -> ResolvedLayout {
    ResolvedLayout {
        sidebar,
        sidebar_compact: false,
        preview: Some(preview),
    }
}

#[test]
fn a_wide_window_shows_the_widths_the_user_chose() {
    let layout = PanelLayout::default();
    assert_eq!(
        layout.resolve(px(1400.)),
        expanded(SIDEBAR_DEFAULT, PREVIEW_DEFAULT)
    );
}

#[test]
fn the_preview_narrows_before_the_sidebar_does() {
    let layout = PanelLayout::default();
    // 40 px short of the chosen widths: all of it comes out of the preview.
    let width = LIST_MIN + SIDEBAR_DEFAULT + PREVIEW_DEFAULT + sheet_edges() - px(40.);
    assert_eq!(
        layout.resolve(width),
        expanded(SIDEBAR_DEFAULT, PREVIEW_DEFAULT - px(40.))
    );
}

#[test]
fn the_sidebar_narrows_once_the_preview_is_at_its_minimum() {
    let layout = PanelLayout::default();
    let width = LIST_MIN + SIDEBAR_MIN + PREVIEW_MIN + sheet_edges() + px(10.);
    assert_eq!(
        layout.resolve(width),
        expanded(SIDEBAR_MIN + px(10.), PREVIEW_MIN)
    );
}

#[test]
fn the_sidebar_drops_to_icons_before_the_preview_hides() {
    let layout = PanelLayout::default();
    let width = LIST_MIN + SIDEBAR_MIN + PREVIEW_MIN + sheet_edges() - px(1.);
    let resolved = layout.resolve(width);
    assert!(resolved.sidebar_compact);
    assert_eq!(resolved.sidebar, SIDEBAR_COMPACT);
    assert!(resolved.preview.is_some());
}

#[test]
fn the_narrowest_window_keeps_the_list_and_icon_sidebar_only() {
    let resolved = PanelLayout::default().resolve(WINDOW_MIN_WIDTH);
    assert!(resolved.sidebar_compact);
    assert_eq!(resolved.preview, None);
    assert!(WINDOW_MIN_WIDTH - sheet_edges() - resolved.sidebar >= LIST_MIN);
}

#[test]
fn the_list_never_gets_less_than_its_minimum_while_both_panes_show() {
    let layout = PanelLayout {
        sidebar: SidebarWidth::Expanded(px(360.)),
        preview: px(600.),
        preview_open: true,
        sidebar_open: true,
    };
    for width in (540..=1600).step_by(7) {
        let width = px(width as f32);
        let resolved = layout.resolve(width);
        let panes = resolved.sidebar + resolved.preview.unwrap_or(px(0.));
        assert!(
            width - sheet_edges() - panes >= LIST_MIN,
            "list squeezed at {width:?}"
        );
    }
}

#[test]
fn widening_the_window_restores_the_chosen_widths() {
    let layout = PanelLayout::default();
    layout.resolve(WINDOW_MIN_WIDTH);
    assert_eq!(
        layout.resolve(px(1400.)),
        expanded(SIDEBAR_DEFAULT, PREVIEW_DEFAULT)
    );
}

#[test]
fn dragging_the_sidebar_near_the_window_edge_collapses_it_to_icons() {
    let mut layout = PanelLayout::default();
    layout.drag_sidebar(px(60.), px(1200.));
    assert_eq!(layout.sidebar, SidebarWidth::Compact);
    layout.drag_sidebar(px(240.), px(1200.));
    assert_eq!(layout.sidebar, SidebarWidth::Expanded(px(240.)));
}

#[test]
fn a_drag_cannot_squeeze_the_list_below_its_minimum() {
    let mut layout = PanelLayout::default();
    let window = px(1000.);
    layout.drag_sidebar(px(900.), window);
    layout.drag_preview(px(900.), window);
    let resolved = layout.resolve(window);
    let panes = resolved.sidebar + resolved.preview.unwrap();
    assert!(window - sheet_edges() - panes >= LIST_MIN);
}

fn open_window(cx: &mut TestAppContext) -> (Entity<MainView>, &mut VisualTestContext) {
    let dir: PathBuf =
        std::env::temp_dir().join(format!("kwati_test_panels_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let (main, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|_| AppState::new(Location::Local(dir)));
        MainView::new(state, window, cx)
    });
    cx.simulate_resize(size(px(1024.), px(720.)));
    cx.run_until_parked();
    (main, cx)
}

fn drag(cx: &mut VisualTestContext, from: Pixels, to: Pixels) {
    let y = px(300.);
    cx.simulate_mouse_move(point(from, y), None, Modifiers::none());
    cx.simulate_mouse_down(point(from, y), MouseButton::Left, Modifiers::none());
    // gpui starts the drag on the first move past its 6 px threshold and reports positions
    // from the next one.
    cx.simulate_mouse_move(
        point(from + px(7.), y),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.simulate_mouse_move(point(to, y), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(point(to, y), MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
}

fn panels(main: &Entity<MainView>, cx: &mut VisualTestContext) -> PanelLayout {
    main.update(cx, |main, cx| main.app_state.read(cx).panels)
}

#[gpui::test]
fn dragging_the_sidebar_edge_resizes_and_collapses_it(cx: &mut TestAppContext) {
    let (main, cx) = open_window(cx);
    let edge = SIDEBAR_DEFAULT - px(2.);

    drag(cx, edge, px(280.));
    assert_eq!(panels(&main, cx).sidebar, SidebarWidth::Expanded(px(280.)));

    drag(cx, px(278.), px(40.));
    assert_eq!(panels(&main, cx).sidebar, SidebarWidth::Compact);
}

#[gpui::test]
fn dragging_the_preview_edge_resizes_it(cx: &mut TestAppContext) {
    let (main, cx) = open_window(cx);
    let edge = preview_edge(PREVIEW_DEFAULT) + px(2.);

    drag(cx, edge, preview_edge(px(320.)));
    assert_eq!(panels(&main, cx).preview, px(320.));

    // Past the point where the list would drop below its minimum, the edge stops.
    drag(cx, preview_edge(px(320.)) + px(2.), px(100.));
    assert_eq!(
        panels(&main, cx).preview,
        px(1024.) - LIST_MIN - SIDEBAR_DEFAULT - sheet_edges()
    );
}

/// A window on a folder with these files, which are gone once it is read.
fn open_window_on<'a>(
    files: &[&str],
    name: &str,
    cx: &'a mut TestAppContext,
) -> (Entity<MainView>, &'a mut VisualTestContext) {
    let dir = std::env::temp_dir().join(format!("kwati_test_{name}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    for file in files {
        fs::write(dir.join(file), file).unwrap();
    }
    let (main, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|_| {
            let mut state = AppState::new(Location::Local(dir.clone()));
            state.settings.motion_preference = MotionPreference::Reduced;
            state.reload_entries();
            state
        });
        MainView::new(state, window, cx)
    });
    let _ = fs::remove_dir_all(&dir);
    cx.simulate_resize(size(px(1024.), px(720.)));
    cx.run_until_parked();
    (main, cx)
}

/// How many times the sidebar, the header, the preview and the list were drawn.
fn draws(main: &Entity<MainView>, cx: &mut VisualTestContext) -> [usize; 4] {
    main.read_with(cx, |main, cx| {
        [
            main.sidebar.read(cx).render_count,
            main.header.read(cx).render_count,
            main.preview.read(cx).render_count,
            main.list.read(cx).render_count,
        ]
    })
}

#[gpui::test]
fn a_hover_draws_only_its_own_pane(cx: &mut TestAppContext) {
    let (main, cx) = open_window_on(&["a.txt", "b.txt", "c.txt"], "hover", cx);

    let place = |cx: &mut VisualTestContext, name| cx.debug_bounds(name).unwrap().center();
    let first_place = place(cx, "place-row-0");
    let second_place = place(cx, "place-row-1");
    let row = |cx: &mut VisualTestContext, ix: f32| {
        main.read_with(cx, |main, cx| {
            let list = main.list.read(cx);
            let bounds = list.scroll_handle.0.borrow().base_handle.bounds();
            bounds.origin + point(px(40.), list.row_height * (ix + 0.5))
        })
    };
    let (first_row, second_row) = (row(cx, 0.), row(cx, 1.));

    cx.simulate_mouse_move(first_place, None, Modifiers::none());
    let before = draws(&main, cx);
    cx.simulate_mouse_move(second_place, None, Modifiers::none());
    let [sidebar, header, preview, list] = draws(&main, cx);
    assert!(sidebar > before[0], "the sidebar shows what is hovered");
    assert_eq!([header, preview, list], before[1..]);

    cx.simulate_mouse_move(first_row, None, Modifiers::none());
    let before = draws(&main, cx);
    cx.simulate_mouse_move(second_row, None, Modifiers::none());
    let after = draws(&main, cx);
    assert!(after[3] > before[3], "the list shows what is hovered");
    assert_eq!(after[..3], before[..3]);
}

#[gpui::test]
fn a_drag_of_files_that_leaves_the_window_takes_its_mark_with_it(cx: &mut TestAppContext) {
    let (main, cx) = open_window_on(&["a.txt"], "drag_out", cx);
    let position = cx.debug_bounds("place-row-0").unwrap().center();
    cx.simulate_event(FileDropEvent::Entered {
        position,
        paths: ExternalPaths::default(),
    });
    cx.simulate_event(FileDropEvent::Pending { position });
    let before = draws(&main, cx);
    cx.simulate_event(FileDropEvent::Exited);
    let after = draws(&main, cx);
    assert!(
        after[0] > before[0],
        "the sidebar still marks where to drop"
    );
    assert!(after[3] > before[3], "the list still marks where to drop");
}

#[gpui::test]
fn a_modifier_pressed_during_a_drag_shows_where_it_now_drops(cx: &mut TestAppContext) {
    let (main, cx) = open_window_on(&["a.txt"], "drag_modifier", cx);
    let state = main.read_with(cx, |main, _| main.app_state.clone());
    state.update(cx, |state, _| state.view_mode = ViewMode::Details);
    cx.update(|window, _| window.refresh());
    let zone = cx.debug_bounds("list-drop-zone").unwrap();
    let row = main.read_with(cx, |main, cx| {
        let list = main.list.read(cx);
        let bounds = list.scroll_handle.0.borrow().base_handle.bounds();
        bounds.origin + point(px(40.), list.row_height * 0.5)
    });
    let left = Some(MouseButton::Left);
    cx.simulate_mouse_move(row, None, Modifiers::none());
    cx.simulate_mouse_down(row, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(row + point(px(8.), px(0.)), left, Modifiers::none());
    cx.simulate_mouse_move(zone.center(), left, Modifiers::none());
    assert!(cx.update(|_, cx| cx.has_active_drag()));

    // The pressed row fades to its selected look.
    std::thread::sleep(kwati_gui::motion::SETTLE);
    cx.update(|window, _| window.refresh());

    let copy_modifier = if cfg!(target_os = "macos") {
        Modifiers::alt()
    } else {
        Modifiers::control()
    };
    // The file is already in this folder: it cannot be moved here, but it can be copied.
    let moving = cx.painted();
    for modifiers in [copy_modifier, Modifiers::none()] {
        cx.simulate_modifiers_change(modifiers);
        let shown = cx.painted();
        assert_eq!(shown != moving, modifiers == copy_modifier);
        cx.update(|window, _| window.refresh());
        assert!(
            shown == cx.painted(),
            "drawn anew, the drop looks different"
        );
    }
}

#[gpui::test]
fn what_is_cut_is_dimmed_at_once(cx: &mut TestAppContext) {
    cx.update(kwati_gui::actions::register_keybindings);
    let (main, cx) = open_window_on(&["a.txt", "b.txt"], "cut", cx);
    main.update_in(cx, |main, window, cx| {
        main.list.read(cx).focus_handle.focus(window)
    });
    // The row fades to its new look, and each of its frames asks for the next until it is there.
    let fades_after = |keys: &str, cx: &mut VisualTestContext| {
        std::thread::sleep(kwati_gui::motion::SETTLE);
        cx.update(|window, _| window.refresh());
        let frames = |cx: &mut VisualTestContext| {
            main.read_with(cx, |main, cx| main.list.read(cx).animation_frame_requests())
        };
        let before = frames(cx);
        cx.simulate_keystrokes(keys);
        frames(cx) > before
    };
    cx.simulate_keystrokes("down");
    assert!(!fades_after("f12", cx), "the listing was not settled");
    assert!(fades_after("ctrl-x", cx), "the cut row is not dimmed");
    assert!(fades_after("ctrl-c", cx), "the copied row stays dimmed");
}

#[gpui::test]
fn a_preview_that_closes_shows_no_dropped_picture(cx: &mut TestAppContext) {
    cx.update(kwati_gui::actions::register_keybindings);
    let (main, cx) = open_window_on(&["a.txt"], "closing", cx);
    let state = main.read_with(cx, |main, _| main.app_state.clone());
    state.update(cx, |state, _| {
        state.settings.motion_preference = MotionPreference::Full
    });
    main.update_in(cx, |main, window, cx| {
        main.list.read(cx).focus_handle.focus(window)
    });
    let [_, _, before, _] = draws(&main, cx);
    // Its width takes a while to reach zero, and it is on screen until then.
    cx.simulate_keystrokes("alt-p");
    let [_, _, after, _] = draws(&main, cx);
    assert!(after > before);
}

#[test]
fn a_closed_preview_gives_its_room_to_the_list_and_keeps_its_width() {
    let mut layout = PanelLayout {
        preview: px(350.),
        ..PanelLayout::default()
    };
    layout.toggle_preview();
    let resolved = layout.resolve(px(1024.));
    assert_eq!(resolved.preview, None);
    assert_eq!(resolved.sidebar, SIDEBAR_DEFAULT);

    layout.toggle_preview();
    assert_eq!(layout.resolve(px(1400.)).preview, Some(px(350.)));
}

#[test]
fn with_the_preview_closed_the_sidebar_stays_full_in_a_narrower_window() {
    let mut layout = PanelLayout::default();
    let width = LIST_MIN + SIDEBAR_DEFAULT + sheet_edges();
    assert!(layout.resolve(width).sidebar_compact);
    layout.toggle_preview();
    assert_eq!(
        layout.resolve(width),
        ResolvedLayout {
            sidebar: SIDEBAR_DEFAULT,
            sidebar_compact: false,
            preview: None,
        }
    );
}

#[gpui::test]
fn dragging_the_preview_edge_to_the_window_edge_closes_it(cx: &mut TestAppContext) {
    let (main, cx) = open_window(cx);
    let edge = preview_edge(PREVIEW_DEFAULT) + px(2.);

    // It closes less than 100 px from the window's edge, not from the sheet's.
    drag(cx, edge, px(1024. - 100.));
    assert!(panels(&main, cx).preview_open);
    let edge = preview_edge(PREVIEW_MIN) + px(2.);
    drag(cx, edge, px(1024. - 99.));
    let layout = panels(&main, cx);
    assert!(!layout.preview_open);
    assert_eq!(layout.preview, PREVIEW_MIN);
}

#[gpui::test]
fn grabbing_the_preview_edge_does_not_make_it_jump(cx: &mut TestAppContext) {
    let (main, cx) = open_window(cx);
    let edge = preview_edge(PREVIEW_DEFAULT);

    drag(cx, edge + px(2.), edge);
    assert_eq!(panels(&main, cx).preview, PREVIEW_DEFAULT);
}

#[gpui::test]
fn the_sheet_touches_the_sidebar_and_keeps_its_margin_elsewhere(cx: &mut TestAppContext) {
    let (main, cx) = open_window(cx);
    let sheet = cx.debug_bounds("sheet").unwrap();
    assert_eq!(sheet.left(), SIDEBAR_DEFAULT);
    assert_eq!(sheet.right(), px(1024.) - SHEET_MARGIN);
    assert_eq!(sheet.top(), px(48.));
    assert_eq!(sheet.bottom(), px(720. - 28.));

    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state.settings.motion_preference = kwati_core::MotionPreference::Reduced;
            state.panels.sidebar_open = false;
            cx.notify();
        })
    });
    cx.run_until_parked();
    let sheet = cx.debug_bounds("sheet").unwrap();
    assert_eq!(sheet.left(), SHEET_MARGIN);
    assert_eq!(sheet.right(), px(1024.) - SHEET_MARGIN);
}

#[test]
fn the_sheets_left_margin_never_exceeds_itself_while_the_sidebar_slides() {
    assert_eq!(sheet_left_margin(SIDEBAR_DEFAULT), px(0.));
    assert_eq!(sheet_left_margin(px(3.)), SHEET_MARGIN - px(3.));
    // The spring overshoots: the sidebar is briefly "narrower" than nothing.
    assert_eq!(sheet_left_margin(px(-20.)), SHEET_MARGIN);
}

// `resolve` only promises a width: this is the width the list gets on screen, at the narrowest
// window of each arrangement of the panes.
#[gpui::test]
fn the_list_on_screen_keeps_its_minimum_width(cx: &mut TestAppContext) {
    let (main, cx) = open_window(cx);
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, _| {
            state.settings.motion_preference = kwati_core::MotionPreference::Reduced;
        })
    });
    let both_panes = LIST_MIN + SIDEBAR_MIN + PREVIEW_MIN + sheet_edges();
    let preview_only = LIST_MIN + PREVIEW_MIN + sheet_edges() + SHEET_MARGIN;
    for (sidebar_open, width) in [
        (true, both_panes),
        (true, WINDOW_MIN_WIDTH),
        (false, preview_only),
    ] {
        main.update(cx, |main, cx| {
            main.app_state.update(cx, |state, cx| {
                state.panels.sidebar_open = sidebar_open;
                cx.notify();
            })
        });
        cx.simulate_resize(size(width, px(720.)));
        cx.run_until_parked();
        let list = cx.debug_bounds("list-drop-zone").unwrap();
        assert!(
            list.size.width >= LIST_MIN,
            "list is {:?} wide in a window of {width:?}",
            list.size.width
        );
        if width != WINDOW_MIN_WIDTH {
            assert_eq!(list.size.width, LIST_MIN, "the preview hid at {width:?}");
        }
    }
}

#[test]
fn a_hidden_sidebar_leaves_its_room_to_the_other_panes_and_returns_at_its_width() {
    let mut layout = PanelLayout {
        sidebar: SidebarWidth::Expanded(px(240.)),
        ..PanelLayout::default()
    };
    layout.sidebar_open = false;
    let hidden = layout.resolve(px(1400.));
    assert_eq!(hidden.sidebar, px(0.));
    assert_eq!(hidden.preview, Some(PREVIEW_DEFAULT));

    // Without the sidebar, a window too narrow for both panes still fits the preview.
    let narrow = LIST_MIN + PREVIEW_MIN + sheet_edges() + SHEET_MARGIN;
    assert_eq!(layout.resolve(narrow).preview, Some(PREVIEW_MIN));
    assert_eq!(layout.resolve(narrow - px(1.)).preview, None);

    layout.sidebar_open = true;
    assert_eq!(layout.resolve(px(1400.)).sidebar, px(240.));
}

#[gpui::test]
fn f9_hides_the_sidebar_and_the_choice_survives_a_restart(cx: &mut TestAppContext) {
    cx.update(kwati_gui::actions::register_keybindings);
    let dir = std::env::temp_dir().join(format!("kwati_test_sidebar_f9_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let settings_file = dir.join("settings.toml");
    let path = settings_file.clone();
    let location = Location::Local(dir.clone());
    let (main, cx) = cx.add_window_view(|window, cx| {
        let state =
            cx.new(|_| AppState::new(location).with_settings_path(Some(settings_file.clone())));
        MainView::new(state, window, cx)
    });
    cx.simulate_resize(size(px(1024.), px(720.)));
    cx.run_until_parked();
    main.update_in(cx, |main, window, cx| {
        main.list.read(cx).focus_handle.focus(window)
    });

    cx.simulate_keystrokes("f9");
    assert!(!panels(&main, cx).sidebar_open);

    let mut restarted = AppState::new(Location::Local(dir.clone()));
    restarted.load_settings_from(&path).unwrap();
    assert!(!restarted.panels.sidebar_open);

    cx.simulate_keystrokes("f9");
    assert!(panels(&main, cx).sidebar_open);
    let mut restarted = AppState::new(Location::Local(dir.clone()));
    restarted.load_settings_from(&path).unwrap();
    assert!(restarted.panels.sidebar_open);

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn alt_p_hides_and_shows_the_preview(cx: &mut TestAppContext) {
    cx.update(kwati_gui::actions::register_keybindings);
    let (main, cx) = open_window(cx);
    main.update_in(cx, |main, window, cx| {
        main.list.read(cx).focus_handle.focus(window)
    });

    cx.simulate_keystrokes("alt-p");
    assert!(!panels(&main, cx).preview_open);
    cx.simulate_keystrokes("alt-p");
    assert!(panels(&main, cx).preview_open);
}

#[test]
fn standard_places_give_special_folders_their_own_icons() {
    use kwati_gui::components::{icon_for_with, IconName, SpecialFolders};
    use kwati_gui::views::sidebar_view::standard_places;

    let expected = [
        ("Home", IconName::FolderHome),
        ("Desktop", IconName::FolderDesktop),
        ("Documents", IconName::FolderDocuments),
        ("Downloads", IconName::FolderDownloads),
        ("Pictures", IconName::FolderPictures),
        ("Music", IconName::FolderMusic),
        ("Videos", IconName::FolderVideos),
    ];

    let places = standard_places();
    for (name, expected_icon) in expected {
        if let Some(place) = places.iter().find(|p| p.name == name) {
            assert_eq!(
                place.icon, expected_icon,
                "standard place {name} should use {expected_icon:?}"
            );
        }
    }

    // Also verify the special-folder icon resolution directly for all standard user dirs
    // regardless of which XDG user dirs exist on the test host.
    let base = PathBuf::from("/home/kwati-test-user");
    let specials = SpecialFolders {
        home: Some(base.clone()),
        desktop: Some(base.join("Desktop")),
        documents: Some(base.join("Documents")),
        downloads: Some(base.join("Downloads")),
        pictures: Some(base.join("Pictures")),
        music: Some(base.join("Music")),
        videos: Some(base.join("Videos")),
        public: Some(base.join("Public")),
    };
    assert_eq!(icon_for_with(&base, true, &specials), IconName::FolderHome);
    assert_eq!(
        icon_for_with(&base.join("Desktop"), true, &specials),
        IconName::FolderDesktop
    );
    assert_eq!(
        icon_for_with(&base.join("Documents"), true, &specials),
        IconName::FolderDocuments
    );
    assert_eq!(
        icon_for_with(&base.join("Downloads"), true, &specials),
        IconName::FolderDownloads
    );
    assert_eq!(
        icon_for_with(&base.join("Pictures"), true, &specials),
        IconName::FolderPictures
    );
    assert_eq!(
        icon_for_with(&base.join("Music"), true, &specials),
        IconName::FolderMusic
    );
    assert_eq!(
        icon_for_with(&base.join("Videos"), true, &specials),
        IconName::FolderVideos
    );
    assert_eq!(
        icon_for_with(&base.join("Public"), true, &specials),
        IconName::FolderPublic
    );
}
