use std::path::PathBuf;

use gpui::{
    point, px, size, AppContext as _, Modifiers, MouseButton, ScrollDelta, ScrollWheelEvent,
    TestAppContext, VisualTestContext,
};
use kwati_core::{
    group_for_type_key, AuthMethod, Bookmark, ConnectionProfile, ExecutableOpenPolicy,
    FolderSettingsScope, IconConfig, IconGroup, IconSource, ListDensity, Location,
    MotionPreference, PlaceEntry, Protocol, SearchHit, Settings, SortColumn, SortDirection,
    SortOrder, ThemePreference, ViewMode, ICON_TYPE_SPECS,
};
use kwati_gui::actions::OpenSettings;
use kwati_gui::motion::MOUNT_INDETERMINATE_DELAY;
use kwati_gui::state::{AppState, NetworkMountStatus};
use kwati_gui::theme::Theme;
use kwati_gui::views::header_view::{
    is_network_mount_badge_visible, remote_header_info, HeaderView, RemoteBadgeState,
};
use kwati_gui::views::network_view::NetworkView;
use kwati_gui::views::settings_view::{SettingKey, SettingsSectionId, SettingsView};
use kwati_gui::views::sidebar_view::{server_items, ServerConnectionStatus, SidebarView};
use kwati_gui::views::{ContextMenuAction, ContextMenuEntry, DialogKind, MainView};
use kwati_gui::windows::WindowRegistry;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("kwati_gui_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[gpui::test]
fn settings_view_applies_and_persists_changes(cx: &mut TestAppContext) {
    let dir = temp_dir("settings_persist");
    let settings_file = dir.join("settings.toml");
    let state = cx.new(|_| {
        AppState::new(Location::Local(dir.clone())).with_settings_path(Some(settings_file.clone()))
    });
    let view = cx.new(|cx| SettingsView::new(state.clone(), cx));

    view.update(cx, |view, cx| {
        view.toggle_bool_setting(SettingKey::ShowHidden, cx)
            .unwrap();
        view.set_sort_column(SortColumn::Size, cx).unwrap();
        view.set_sort_direction(SortDirection::Descending, cx)
            .unwrap();
        view.toggle_bool_setting(SettingKey::FoldersFirst, cx)
            .unwrap();
        view.toggle_bool_setting(SettingKey::HiddenLast, cx)
            .unwrap();
        view.set_folder_settings_scope(FolderSettingsScope::AllFolders, cx)
            .unwrap();
        view.toggle_bool_setting(SettingKey::RemotePollEnabled, cx)
            .unwrap();
        view.set_numeric_input(SettingKey::ListTimeoutSecs, "22", cx)
            .unwrap();
        view.set_numeric_input(SettingKey::RefreshIntervalSecs, "12", cx)
            .unwrap();
        view.set_numeric_input(SettingKey::RemotePollIntervalSecs, "45", cx)
            .unwrap();
        view.set_numeric_input(SettingKey::RemoteSearchDepth, "5", cx)
            .unwrap();
        view.set_numeric_input(SettingKey::RemoteSearchParallel, "4", cx)
            .unwrap();
    });

    state.read_with(cx, |state, _| {
        assert!(state.show_hidden);
        assert_eq!(state.sort_column, SortColumn::Size);
        assert_eq!(state.sort_direction, SortDirection::Descending);
        assert!(state.settings.show_hidden);
        assert_eq!(
            state.settings.default_sort,
            SortOrder::new(SortColumn::Size, SortDirection::Descending)
        );
        assert!(!state.folders_first);
        assert!(state.hidden_last);
        assert!(!state.settings.folders_first);
        assert!(state.settings.hidden_last);
        assert_eq!(
            state.settings.folder_settings_scope,
            FolderSettingsScope::AllFolders
        );
        assert!(state.settings.remote_poll_enabled);
        assert_eq!(state.settings.list_timeout_secs, 22);
        assert_eq!(state.settings.refresh_interval_secs, 12);
        assert_eq!(state.settings.remote_poll_interval_secs, 45);
        assert_eq!(state.settings.remote_search_depth, 5);
        assert_eq!(state.settings.remote_search_parallel, 4);
    });

    let (disk, warnings) = Settings::load_from(&settings_file).unwrap();
    assert!(warnings.is_empty());
    assert!(disk.show_hidden);
    assert_eq!(
        disk.default_sort,
        SortOrder::new(SortColumn::Size, SortDirection::Descending)
    );
    assert!(!disk.folders_first);
    assert!(disk.hidden_last);
    assert_eq!(disk.folder_settings_scope, FolderSettingsScope::AllFolders);
    assert!(disk.remote_poll_enabled);
    assert_eq!(disk.list_timeout_secs, 22);
    assert_eq!(disk.refresh_interval_secs, 12);
    assert_eq!(disk.remote_poll_interval_secs, 45);
    assert_eq!(disk.remote_search_depth, 5);
    assert_eq!(disk.remote_search_parallel, 4);

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn settings_view_thumbnail_options_validate_and_persist(cx: &mut TestAppContext) {
    let dir = temp_dir("settings_thumbnails");
    let settings_file = dir.join("settings.toml");
    let state = cx.new(|_| {
        AppState::new(Location::Local(dir.clone())).with_settings_path(Some(settings_file.clone()))
    });
    let view = cx.new(|cx| SettingsView::new(state.clone(), cx));

    view.update(cx, |view, cx| {
        view.toggle_bool_setting(SettingKey::ThumbnailsEnabled, cx)
            .unwrap();
        view.toggle_bool_setting(SettingKey::ThumbnailRemoteEnabled, cx)
            .unwrap();
        view.set_text_input(SettingKey::ThumbnailExtensions, "PNG, .pdf", cx)
            .unwrap();
        view.set_numeric_input(SettingKey::ThumbnailMaxFileSizeMb, "64", cx)
            .unwrap();

        let err = view
            .set_text_input(SettingKey::ThumbnailExtensions, "png, heic", cx)
            .unwrap_err();
        assert!(
            err.contains("heic"),
            "the message names what is unsupported: {err}"
        );
        assert!(view.field_error(SettingKey::ThumbnailExtensions).is_some());
        assert!(view
            .set_numeric_input(SettingKey::ThumbnailMaxFileSizeMb, "0", cx)
            .is_err());
    });

    let (disk, warnings) = Settings::load_from(&settings_file).unwrap();
    assert!(warnings.is_empty());
    assert!(!disk.thumbnails_enabled);
    assert!(disk.thumbnail_remote_enabled);
    assert_eq!(
        disk.thumbnail_extensions,
        ["png", "pdf"],
        "rejected input leaves the last valid list saved"
    );
    assert_eq!(disk.thumbnail_max_file_size_mb, 64);

    view.update(cx, |view, cx| {
        view.reset_to_defaults(None, cx).unwrap();
        let shown = view
            .input_entity(SettingKey::ThumbnailExtensions)
            .unwrap()
            .read(cx)
            .text()
            .to_string();
        assert_eq!(shown, Settings::default().thumbnail_extensions.join(", "));
    });

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn settings_view_rejects_out_of_range_inline_and_preserves_saved(cx: &mut TestAppContext) {
    let dir = temp_dir("settings_reject");
    let settings_file = dir.join("settings.toml");
    let state = cx.new(|_| {
        AppState::new(Location::Local(dir.clone())).with_settings_path(Some(settings_file.clone()))
    });
    let view = cx.new(|cx| SettingsView::new(state.clone(), cx));

    view.update(cx, |view, cx| {
        assert!(view
            .set_numeric_input(SettingKey::ListTimeoutSecs, "0", cx)
            .is_err());
        assert!(view.field_error(SettingKey::ListTimeoutSecs).is_some());

        assert!(view
            .set_numeric_input(SettingKey::RefreshIntervalSecs, "abc", cx)
            .is_err());
        assert!(view.field_error(SettingKey::RefreshIntervalSecs).is_some());

        // Minimum remote poll interval is 10s
        assert!(view
            .set_numeric_input(SettingKey::RemotePollIntervalSecs, "5", cx)
            .is_err());
        assert!(view
            .field_error(SettingKey::RemotePollIntervalSecs)
            .is_some());

        assert!(view
            .set_numeric_input(SettingKey::RemoteSearchDepth, "0", cx)
            .is_err());
        assert!(view.field_error(SettingKey::RemoteSearchDepth).is_some());

        assert!(view
            .set_numeric_input(SettingKey::RemoteSearchParallel, "99", cx)
            .is_err());
        assert!(view.field_error(SettingKey::RemoteSearchParallel).is_some());
    });

    // Saved defaults must remain untouched.
    state.read_with(cx, |state, _| {
        assert_eq!(state.settings, Settings::default());
    });

    // Providing a valid value clears the inline error.
    view.update(cx, |view, cx| {
        view.set_numeric_input(SettingKey::RemotePollIntervalSecs, "15", cx)
            .unwrap();
        assert!(view
            .field_error(SettingKey::RemotePollIntervalSecs)
            .is_none());
    });
    state.read_with(cx, |state, _| {
        assert_eq!(state.settings.remote_poll_interval_secs, 15);
    });

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn settings_view_reset_to_defaults_restores_all_and_persists(cx: &mut TestAppContext) {
    let dir = temp_dir("settings_reset");
    let settings_file = dir.join("settings.toml");
    let state = cx.new(|_| {
        AppState::new(Location::Local(dir.clone())).with_settings_path(Some(settings_file.clone()))
    });
    let view = cx.new(|cx| SettingsView::new(state.clone(), cx));

    view.update(cx, |view, cx| {
        view.toggle_bool_setting(SettingKey::ShowHidden, cx)
            .unwrap();
        view.toggle_bool_setting(SettingKey::ShowSidebar, cx)
            .unwrap();
        view.set_sort_column(SortColumn::Date, cx).unwrap();
        view.set_numeric_input(SettingKey::ListTimeoutSecs, "30", cx)
            .unwrap();
        let _ = view.set_numeric_input(SettingKey::RemoteSearchDepth, "0", cx);
        assert!(view.field_error(SettingKey::RemoteSearchDepth).is_some());

        view.reset_to_defaults(None, cx).unwrap();
        assert!(view.field_error(SettingKey::RemoteSearchDepth).is_none());
        let timeout_text = view
            .input_entity(SettingKey::ListTimeoutSecs)
            .unwrap()
            .read(cx)
            .text()
            .to_string();
        assert_eq!(timeout_text, "10");
    });

    state.read_with(cx, |state, _| {
        assert!(!state.show_hidden);
        assert!(state.panels.sidebar_open);
        assert_eq!(state.sort_column, SortColumn::Name);
        assert_eq!(state.sort_direction, SortDirection::Ascending);
        assert_eq!(state.settings, Settings::default());
    });

    let (disk, _) = Settings::load_from(&settings_file).unwrap();
    assert_eq!(disk, Settings::default());

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn settings_reset_button_keeps_places_bookmarks_and_folder_views(cx: &mut TestAppContext) {
    let dir = temp_dir("settings_reset_keeps_data");
    let settings_file = dir.join("settings.toml");
    let here = Location::Local(dir.clone());
    let elsewhere = Location::Local(dir.join("elsewhere"));

    let mut kept = Settings::default();
    kept.places = Some(vec![
        PlaceEntry::folder("Renomeado", dir.join("b")),
        PlaceEntry::Trash,
        PlaceEntry::folder("Projeto", dir.join("a")),
    ]);
    kept.add_bookmark(Bookmark::new("Segundo", dir.join("2")));
    kept.add_bookmark(Bookmark::new("Primeiro", dir.join("1")));
    kept.set_folder_view_mode(&here, ViewMode::Grid);
    kept.set_folder_sort(&elsewhere, SortColumn::Size, SortDirection::Descending);

    let mut changed = kept.clone();
    changed.show_hidden = true;
    changed.view_mode = ViewMode::CompactList;
    changed.default_sort = SortOrder::new(SortColumn::Date, SortDirection::Descending);
    changed.folder_settings_scope = FolderSettingsScope::AllFolders;
    changed.list_timeout_secs = 30;
    changed.motion_preference = MotionPreference::Reduced;
    changed.save_to(&settings_file).unwrap();

    let (main, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            let mut state = AppState::new(here.clone());
            state.load_settings_from(&settings_file).unwrap();
            state.attach(cx);
            state
        });
        MainView::new(state, window, cx)
    });
    cx.simulate_resize(size(px(1200.), px(720.)));
    let (_view, mut settings_cx) = open_settings(cx);

    let reset = settings_cx
        .debug_bounds("settings-reset")
        .expect("reset button bounds")
        .center();
    settings_cx.simulate_click(reset, Modifiers::none());
    cx.run_until_parked();

    main.read_with(cx, |main, cx| {
        let state = main.app_state.read(cx);
        assert_eq!(state.settings, kept);
        assert_eq!(
            state.view_mode,
            ViewMode::Grid,
            "the open folder is still shown in its own view"
        );
        let shown: Vec<_> = main
            .sidebar
            .read(cx)
            .places
            .iter()
            .filter(|place| !place.is_trash())
            .map(|place| place.name.to_string())
            .collect();
        assert_eq!(shown, ["Renomeado", "Projeto"]);
    });
    let (disk, warnings) = Settings::load_from(&settings_file).unwrap();
    assert!(warnings.is_empty());
    assert_eq!(disk, kept);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn settings_reset_keeps_what_a_newer_version_saved() {
    let dir = temp_dir("settings_reset_newer_file");
    let settings_file = dir.join("settings.toml");
    std::fs::write(
        &settings_file,
        "version = 7\nlist_timeout_secs = 30\nfuture_data = \"x\"\n",
    )
    .unwrap();

    let mut state = AppState::new(Location::Local(dir.clone()));
    state.load_settings_from(&settings_file).unwrap();
    state.reset_settings().unwrap();

    assert_eq!(state.settings.list_timeout_secs, 10);
    let saved = std::fs::read_to_string(&settings_file).unwrap();
    assert!(saved.contains("future_data = \"x\""), "{saved}");
    assert!(saved.contains("version = 7"), "{saved}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn settings_show_sidebar_toggle_hides_it_and_persists(cx: &mut TestAppContext) {
    let dir = temp_dir("settings_show_sidebar");
    let settings_file = dir.join("settings.toml");
    let state = cx.new(|_| {
        AppState::new(Location::Local(dir.clone())).with_settings_path(Some(settings_file.clone()))
    });
    let view = cx.new(|cx| SettingsView::new(state.clone(), cx));

    view.update(cx, |view, cx| {
        view.toggle_bool_setting(SettingKey::ShowSidebar, cx)
            .unwrap();
    });

    state.read_with(cx, |state, _| assert!(!state.panels.sidebar_open));
    let (disk, _) = Settings::load_from(&settings_file).unwrap();
    assert!(!disk.show_sidebar);

    let _ = std::fs::remove_dir_all(&dir);
}

fn open_main_with_settings<'a>(
    cx: &'a mut TestAppContext,
    dir: &std::path::Path,
    settings_file: &std::path::Path,
) -> (gpui::Entity<MainView>, &'a mut gpui::VisualTestContext) {
    let (main, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            let mut state = AppState::new(Location::Local(dir.to_path_buf()));
            state.load_settings_from(settings_file).unwrap();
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

fn open_settings(cx: &mut VisualTestContext) -> (gpui::Entity<SettingsView>, VisualTestContext) {
    cx.dispatch_action(OpenSettings);
    cx.run_until_parked();
    let window = cx
        .update(|_, cx| WindowRegistry::settings(cx))
        .expect("the Settings window is open");
    (
        window.root(cx).unwrap(),
        VisualTestContext::from_window(window.into(), cx),
    )
}

fn painted_row_height(
    main: &gpui::Entity<MainView>,
    cx: &mut gpui::VisualTestContext,
) -> gpui::Pixels {
    main.read_with(cx, |main, cx| {
        let count = main.app_state.read(cx).entries.len() as f32;
        let list = main.list.read(cx);
        let handle = list.scroll_handle.0.borrow();
        handle.last_item_size.unwrap().contents.height / count
    })
}

#[gpui::test]
fn list_density_changes_open_rows_and_survives_a_restart(cx: &mut TestAppContext) {
    let dir = temp_dir("settings_list_density");
    let settings_file = dir.join("settings.toml");
    std::fs::write(&settings_file, "version = 1\n").unwrap();
    for i in 0..3 {
        std::fs::write(dir.join(format!("file_{i}.txt")), "x").unwrap();
    }

    let (main, window) = open_main_with_settings(cx, &dir, &settings_file);
    assert_eq!(painted_row_height(&main, window), px(24.));
    main.update(window, |main, cx| {
        cx.new(|cx| SettingsView::new(main.app_state.clone(), cx))
            .update(cx, |view, cx| {
                view.set_list_density(ListDensity::Comfortable, cx)
            })
            .unwrap()
    });
    window.run_until_parked();
    assert_eq!(painted_row_height(&main, window), px(28.));

    let (restarted, window) = open_main_with_settings(cx, &dir, &settings_file);
    assert_eq!(painted_row_height(&restarted, window), px(28.));

    let _ = std::fs::remove_dir_all(&dir);
}

// The test window reports a light system, so only a forced dark theme differs from it.
#[gpui::test]
fn theme_choice_changes_the_open_window_and_survives_a_restart(cx: &mut TestAppContext) {
    let dir = temp_dir("settings_theme");
    let settings_file = dir.join("settings.toml");
    std::fs::write(&settings_file, "version = 1\n").unwrap();
    let (main, cx) = open_main_with_settings(cx, &dir, &settings_file);
    let settings = main.update(cx, |main, cx| {
        cx.new(|cx| SettingsView::new(main.app_state.clone(), cx))
    });
    let choose = |cx: &mut gpui::VisualTestContext, theme| {
        settings.update(cx, |view, cx| view.set_theme(theme, cx).unwrap());
        cx.run_until_parked();
        cx.update(|_, cx| Theme::get(cx))
    };

    assert_eq!(choose(cx, ThemePreference::Light), Theme::light());
    assert_eq!(choose(cx, ThemePreference::Dark), Theme::dark());
    assert_eq!(choose(cx, ThemePreference::System), Theme::light());

    assert_eq!(choose(cx, ThemePreference::Dark), Theme::dark());
    let (disk, warnings) = Settings::load_from(&settings_file).unwrap();
    assert!(warnings.is_empty());
    assert_eq!(disk.theme, ThemePreference::Dark);

    settings.update(cx, |view, cx| view.reset_to_defaults(None, cx).unwrap());
    cx.run_until_parked();
    assert_eq!(cx.update(|_, cx| Theme::get(cx)), Theme::light());

    let _ = std::fs::remove_dir_all(&dir);
}

// Opening a window always reports the system appearance (light here) to its observers. The folder
// is not listed: a finished listing notifies `AppState`, which would apply the theme once more and
// hide a wrong one.
#[gpui::test]
fn a_saved_dark_theme_survives_a_restart_on_a_light_system(cx: &mut TestAppContext) {
    let dir = temp_dir("settings_theme_restart");
    let settings_file = dir.join("settings.toml");
    std::fs::write(&settings_file, "theme = \"dark\"\n").unwrap();

    let (_main, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|_| {
            let mut state = AppState::new(Location::Local(dir.clone()));
            state.load_settings_from(&settings_file).unwrap();
            state
        });
        MainView::new(state, window, cx)
    });
    cx.run_until_parked();
    // `Theme::get` falls back to dark, so only the global proves that a theme was applied.
    assert_eq!(
        cx.update(|_, cx| cx.try_global::<Theme>().copied()),
        Some(Theme::dark())
    );

    let _ = std::fs::remove_dir_all(&dir);
}

fn show_search_hits(
    main: &gpui::Entity<MainView>,
    cx: &mut gpui::VisualTestContext,
    dir: &std::path::Path,
) {
    main.update(cx, |main, cx| {
        main.search.update(cx, |search, cx| {
            search.is_active = true;
            search.results = (0..40)
                .map(|i| SearchHit {
                    path: dir.join(format!("hit_{i:02}.txt")),
                    score: 1,
                })
                .collect();
            cx.notify();
        })
    });
    cx.run_until_parked();
}

#[gpui::test]
fn switching_density_keeps_the_first_visible_search_result(cx: &mut TestAppContext) {
    let dir = temp_dir("settings_density_search_scroll");
    let settings_file = dir.join("settings.toml");
    std::fs::write(&settings_file, "motion_preference = \"reduced\"\n").unwrap();
    let (main, cx) = open_main_with_settings(cx, &dir, &settings_file);
    show_search_hits(&main, cx, &dir);

    let first = cx.debug_bounds("search-result-0").unwrap();
    cx.simulate_mouse_move(first.center(), None, Modifiers::none());
    cx.simulate_event(ScrollWheelEvent {
        position: first.center(),
        delta: ScrollDelta::Pixels(point(px(0.), px(-24. * 10.))),
        ..Default::default()
    });
    cx.run_until_parked();
    assert_eq!(
        cx.debug_bounds("search-result-10").unwrap().top(),
        first.top()
    );

    for density in [ListDensity::Comfortable, ListDensity::Compact] {
        main.update(cx, |main, cx| {
            cx.new(|cx| SettingsView::new(main.app_state.clone(), cx))
                .update(cx, |view, cx| view.set_list_density(density, cx))
                .unwrap()
        });
        cx.run_until_parked();
        assert_eq!(
            cx.debug_bounds("search-result-10").unwrap().top(),
            first.top(),
            "{density:?}"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn list_density_applies_to_search_results(cx: &mut TestAppContext) {
    let dir = temp_dir("settings_density_search");
    let settings_file = dir.join("settings.toml");
    std::fs::write(&settings_file, "version = 1\n").unwrap();
    let (main, cx) = open_main_with_settings(cx, &dir, &settings_file);
    show_search_hits(&main, cx, &dir);

    for (density, height) in [
        (ListDensity::Compact, px(24.)),
        (ListDensity::Comfortable, px(28.)),
    ] {
        main.update(cx, |main, cx| {
            cx.new(|cx| SettingsView::new(main.app_state.clone(), cx))
                .update(cx, |view, cx| view.set_list_density(density, cx))
                .unwrap()
        });
        cx.run_until_parked();
        let first = cx.debug_bounds("search-result-0").unwrap();
        let second = cx.debug_bounds("search-result-1").unwrap();
        assert_eq!(first.size.height, height);
        assert_eq!(second.top() - first.top(), height);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

fn open_windows(cx: &mut VisualTestContext) -> usize {
    cx.update(|_, cx| cx.windows().len())
}

/// Buttons answer to the press, and there may be no window left to take the release.
fn press(cx: &mut VisualTestContext, selector: &'static str) {
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is not drawn"));
    cx.simulate_mouse_down(bounds.center(), MouseButton::Left, Modifiers::none());
}

#[gpui::test]
fn setting_label_keeps_its_room_at_the_minimum_window_width(cx: &mut TestAppContext) {
    let dir = temp_dir("settings_label_width");
    let (_main, cx) = open_main_with_settings(cx, &dir, &dir.join("settings.toml"));
    let (_view, mut settings_cx) = open_settings(cx);
    settings_cx.simulate_resize(size(px(520.), px(420.)));
    settings_cx.run_until_parked();

    // Its many choices would take the whole row.
    let label = settings_cx
        .debug_bounds("setting-label-DefaultSortColumn")
        .expect("the label is drawn");
    assert!(label.size.width >= px(120.), "{:?}", label.size);

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn settings_open_in_one_window_beside_the_explorer(cx: &mut TestAppContext) {
    let dir = temp_dir("settings_window_single");
    let (_main, cx) = open_main_with_settings(cx, &dir, &dir.join("settings.toml"));
    let explorer = cx.update(|window, _| window.window_handle());

    let (view, mut settings_cx) = open_settings(cx);
    assert_eq!(open_windows(cx), 2);
    assert_eq!(settings_cx.window_title().as_deref(), Some("Configurações"));

    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    assert!(cx.update(|_, cx| cx.active_window()) == Some(explorer));

    let (same_view, mut settings_cx) = open_settings(cx);
    assert_eq!(same_view, view);
    assert_eq!(open_windows(cx), 2);
    let settings = settings_cx.update(|window, _| window.window_handle());
    assert!(cx.update(|_, cx| cx.active_window()) == Some(settings));

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn settings_close_by_key_button_and_system_and_open_again(cx: &mut TestAppContext) {
    let dir = temp_dir("settings_window_close");
    cx.update(kwati_gui::actions::register_keybindings);
    let (_main, cx) = open_main_with_settings(cx, &dir, &dir.join("settings.toml"));

    type Close = fn(&mut VisualTestContext);
    let ways: [(&str, Close); 5] = [
        ("Escape", |cx| cx.simulate_keystrokes("escape")),
        ("Enter on the first control", |cx| {
            cx.simulate_keystrokes("tab enter")
        }),
        ("the header button", |cx| press(cx, "settings-header-close")),
        ("the footer button", |cx| press(cx, "settings-close")),
        // What gpui does when the system asks for it.
        ("the system", |cx| {
            cx.update(|window, _| window.remove_window())
        }),
    ];
    for (way, close) in ways {
        let (_, mut settings_cx) = open_settings(cx);
        assert_eq!(open_windows(cx), 2, "{way}");
        close(&mut settings_cx);
        cx.run_until_parked();
        assert_eq!(open_windows(cx), 1, "{way}");
        assert!(
            cx.update(|_, cx| WindowRegistry::settings(cx).is_none()),
            "{way}"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

// The application ends with its last window, so Settings left behind would keep it running.
#[gpui::test]
fn settings_close_with_the_last_explorer(cx: &mut TestAppContext) {
    let dir = temp_dir("settings_window_last_explorer");
    let settings_file = dir.join("settings.toml");
    let (_main, first) = open_main_with_settings(cx, &dir, &settings_file);
    let first = first.update(|window, _| window.window_handle());
    let (_other, second) = open_main_with_settings(cx, &dir, &settings_file);
    let (_, mut settings_cx) = open_settings(second);

    first
        .update(second, |_, window, _| window.remove_window())
        .unwrap();
    second.run_until_parked();
    assert_eq!(open_windows(second), 2, "one explorer is still open");

    // From inside an update of Settings, which can only be closed once that ends.
    let second = second.update(|window, _| window.window_handle());
    settings_cx.update(|_, cx| {
        second
            .update(cx, |_, window, _| window.remove_window())
            .unwrap()
    });
    cx.run_until_parked();
    assert!(cx.windows().is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn settings_window_leaves_the_explorer_usable_and_changes_it_at_once(cx: &mut TestAppContext) {
    let dir = temp_dir("settings_window_live");
    let settings_file = dir.join("settings.toml");
    std::fs::write(&settings_file, "motion_preference = \"reduced\"\n").unwrap();
    std::fs::write(dir.join("a.txt"), "x").unwrap();
    cx.update(kwati_gui::actions::register_keybindings);
    let (main, cx) = open_main_with_settings(cx, &dir, &settings_file);
    let (view, _settings_cx) = open_settings(cx);

    cx.simulate_keystrokes("down");
    main.read_with(cx, |main, cx| {
        assert_eq!(main.app_state.read(cx).selection.len(), 1)
    });

    view.update(cx, |view, cx| {
        view.set_list_density(ListDensity::Comfortable, cx).unwrap()
    });
    cx.run_until_parked();
    assert_eq!(painted_row_height(&main, cx), px(28.));

    let icon = dir.join("icon.svg");
    std::fs::write(
        &icon,
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="16" height="16"/></svg>"#,
    )
    .unwrap();
    let built_in = cx.painted();
    view.update(cx, |view, cx| {
        view.set_icon_group_override(IconGroup::Documents, Some(IconSource::Image(icon)), cx)
            .unwrap()
    });
    cx.run_until_parked();
    assert!(cx.painted() != built_in, "the explorer kept its old icons");

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn sidebar_servers_and_bookmarks_sync_with_state(cx: &mut TestAppContext) {
    let dir = temp_dir("sidebar_sync");
    let settings_file = dir.join("settings.toml");
    let profile = ConnectionProfile {
        id: "srv-1".into(),
        name: "Prod SFTP".into(),
        protocol: Protocol::Sftp,
        host: "files.example.com".into(),
        port: 22,
        user: "deploy".into(),
        start_path: "/var/www".into(),
        auth: AuthMethod::Password,
        private_key_path: None,
        allow_insecure: false,
    };

    let state = cx.new(|_| {
        let mut s = AppState::new(Location::Local(dir.clone()))
            .with_settings_path(Some(settings_file.clone()));
        s.remote.save_profile(profile.clone(), None).unwrap();
        s
    });
    let sidebar = cx.new(|cx| SidebarView::new(state.clone(), cx));

    state.read_with(cx, |state, _| {
        let items = server_items(state);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "Prod SFTP");
        assert_eq!(items[0].protocol, "SFTP");
        assert_eq!(items[0].status, ServerConnectionStatus::Disconnected);
    });

    sidebar.update(cx, |sidebar, cx| {
        let initial_len = sidebar.places.len();
        assert!(sidebar.places.iter().any(|p| p.is_trash()));

        sidebar
            .add_place_in_state("Workspace", dir.clone(), cx)
            .unwrap();
        assert_eq!(sidebar.places.len(), initial_len + 1);
        let added_ix = sidebar
            .places
            .iter()
            .position(|p| p.path() == Some(dir.as_path()))
            .unwrap();
        assert_eq!(sidebar.places[added_ix].name, "Workspace");

        sidebar
            .rename_place_in_state(added_ix, "Projeto", cx)
            .unwrap();
        assert_eq!(sidebar.places[added_ix].name, "Projeto");

        // Trash cannot be removed, only moved.
        let trash_ix = sidebar.places.iter().position(|p| p.is_trash()).unwrap();
        assert!(sidebar.remove_place_in_state(trash_ix, cx).is_err());
        assert!(sidebar.reorder_place_in_state(trash_ix, 0, cx).is_ok());
        assert!(sidebar.places[0].is_trash());

        sidebar.connect_server("srv-1", cx);
    });

    state.read_with(cx, |state, _| {
        let places = state.places();
        assert!(places[0].is_trash());
        assert!(places
            .iter()
            .any(|p| p.name() == "Projeto" && p.path() == Some(dir.as_path())));
        assert!(state.remote_prompt.is_some());
    });

    sidebar.update(cx, |sidebar, cx| {
        let proj_ix = sidebar
            .places
            .iter()
            .position(|p| p.path() == Some(dir.as_path()))
            .unwrap();
        sidebar.remove_place_in_state(proj_ix, cx).unwrap();
        assert!(!sidebar
            .places
            .iter()
            .any(|p| p.path() == Some(dir.as_path())));

        // Even standard places (everything except Trash) can be removed.
        let first_folder_ix = sidebar.places.iter().position(|p| !p.is_trash()).unwrap();
        let removed_path = sidebar.places[first_folder_ix]
            .path()
            .unwrap()
            .to_path_buf();
        sidebar.remove_place_in_state(first_folder_ix, cx).unwrap();
        assert!(!sidebar
            .places
            .iter()
            .any(|p| p.path() == Some(removed_path.as_path())));
    });

    let (disk, _) = Settings::load_from(&settings_file).unwrap();
    assert!(!disk
        .resolved_places()
        .iter()
        .any(|p| p.path() == Some(dir.as_path())));
    assert!(disk.resolved_places().iter().any(|p| p.is_trash()));

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn header_view_remote_and_network_mount_indicators(cx: &mut TestAppContext) {
    let dir = temp_dir("header_state");
    let profile = ConnectionProfile {
        id: "srv-sftp".into(),
        name: "Backup".into(),
        protocol: Protocol::Sftp,
        host: "backup.internal".into(),
        port: 22,
        user: "ops".into(),
        start_path: "/srv".into(),
        auth: AuthMethod::Password,
        private_key_path: None,
        allow_insecure: false,
    };

    let state = cx.new(|_| {
        let mut s = AppState::new(Location::Local(dir.clone()));
        s.remote.save_profile(profile, None).unwrap();
        s
    });
    let header = cx.new(|cx| HeaderView::new(state.clone(), cx));

    state.read_with(cx, |state, _| {
        // Local directory: neither remote badge nor network-mount badge
        assert!(remote_header_info(state).is_none());
        assert!(!is_network_mount_badge_visible(state));
    });

    // Local UNC / network share path: shows network-mount badge
    state.update(cx, |state, _| {
        state.current_location = Location::Local(PathBuf::from("//nas.local/shared"));
    });
    state.read_with(cx, |state, _| {
        assert!(remote_header_info(state).is_none());
        assert!(is_network_mount_badge_visible(state));
    });

    // Remote location (disconnected): shows protocol + host + Desconectado + Atualizar + Reconectar
    state.update(cx, |state, cx| {
        state.current_location = Location::Remote {
            profile_id: "srv-sftp".into(),
            path: PathBuf::from("/srv"),
        };
        cx.notify();
    });
    cx.run_until_parked();
    header.read_with(cx, |h, cx| {
        assert_eq!(h.address_input.read(cx).text(), "/srv");
    });
    state.read_with(cx, |state, _| {
        assert!(!is_network_mount_badge_visible(state));
        let info = remote_header_info(state).expect("remote header info");
        assert_eq!(info.protocol, "SFTP");
        assert_eq!(info.host, "backup.internal");
        assert_eq!(info.state, RemoteBadgeState::Disconnected);
        assert!(info.show_refresh);
        assert!(info.show_reconnect);
        assert!(!info.show_disconnect);
    });

    // Connecting/reconnecting state
    state.update(cx, |state, _| {
        state.connecting = Some("srv-sftp".into());
    });
    state.read_with(cx, |state, _| {
        let info_reconnecting = remote_header_info(state).expect("reconnecting info");
        assert_eq!(info_reconnecting.state, RemoteBadgeState::Reconnecting);
        assert!(!info_reconnecting.show_reconnect);
        assert!(info_reconnecting.show_disconnect);
    });

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn the_header_follows_what_it_draws(cx: &mut TestAppContext) {
    let dir = temp_dir("header_follows");
    std::fs::create_dir_all(dir.join("folder")).unwrap();
    cx.update(kwati_gui::actions::register_keybindings);
    let profile = ConnectionProfile {
        id: "srv".into(),
        name: "Backup".into(),
        protocol: Protocol::Sftp,
        host: "backup.internal".into(),
        port: 22,
        user: "ops".into(),
        start_path: "/srv".into(),
        auth: AuthMethod::Password,
        private_key_path: None,
        allow_insecure: false,
    };
    let state = cx.new(|_| {
        let mut state = AppState::new(Location::Local(dir.clone()));
        state.settings.motion_preference = MotionPreference::Reduced;
        state.remote.save_profile(profile, None).unwrap();
        state.reload_entries();
        state
    });
    let (main, cx) = cx.add_window_view({
        let state = state.clone();
        |window, cx| MainView::new(state, window, cx)
    });
    cx.simulate_resize(size(px(1200.), px(720.)));
    main.update_in(cx, |main, window, cx| {
        main.list.read(cx).focus_handle.focus(window)
    });
    cx.run_until_parked();

    let assert_follows = |what: &str, cx: &mut VisualTestContext| {
        cx.run_until_parked();
        let shown = cx.painted();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert!(shown == cx.painted(), "drawn anew, {what} looks different");
    };

    cx.simulate_keystrokes("down enter");
    state.read_with(cx, |state, _| assert!(state.history.can_go_back()));
    assert_follows("the history after opening a folder", cx);
    cx.simulate_keystrokes("alt-left");
    state.read_with(cx, |state, _| assert!(state.history.can_go_forward()));
    assert_follows("the history after going back", cx);

    cx.simulate_keystrokes("alt-p");
    state.read_with(cx, |state, _| assert!(!state.panels.preview_open));
    assert_follows("the preview button", cx);

    cx.simulate_keystrokes("ctrl-2");
    assert!(cx.debug_bounds("header-group-items").is_some());
    // The folder preview comes from a real thread, and draws the list again when it arrives.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while main.read_with(cx, |main, cx| {
        main.list.read(cx).ready_folder_preview_count() == 0
    }) {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for the folder preview"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
        cx.run_until_parked();
    }
    assert_follows("the view mode", cx);
    cx.simulate_keystrokes("ctrl-g");
    assert_follows("the grouping button", cx);

    let without_settings = cx.painted();
    cx.simulate_keystrokes("ctrl-,");
    let settings = cx.update(|_, cx| WindowRegistry::settings(cx)).unwrap();
    assert!(without_settings != cx.painted());
    assert_follows("the settings button", cx);
    VisualTestContext::from_window(settings.into(), cx).simulate_keystrokes("escape");
    cx.update(|_, cx| assert!(WindowRegistry::settings(cx).is_none()));
    assert!(without_settings == cx.painted());
    assert_follows("the settings button after closing them", cx);

    state.update(cx, |state, cx| {
        state.current_location = Location::Remote {
            profile_id: "srv".into(),
            path: PathBuf::from("/srv"),
        };
        state.connecting = Some("srv".into());
        state.set_network_status(NetworkMountStatus::Connecting);
        // The progress bar appears after a delay, which could end between the two drawings.
        state.connecting_since = state
            .connecting_since
            .and_then(|start| start.checked_sub(MOUNT_INDETERMINATE_DELAY));
        cx.notify();
    });
    assert_follows("a connection in progress", cx);
    let cancel = cx.debug_bounds("network-connecting-cancel").unwrap();
    cx.simulate_click(cancel.center(), Modifiers::none());
    state.read_with(cx, |state, _| assert!(state.connecting.is_none()));
    assert_follows("a cancelled connection", cx);

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn network_view_reads_timeout_from_state_and_triggers_retry_and_cancel(cx: &mut TestAppContext) {
    let dir = temp_dir("network_view");
    let profile = ConnectionProfile {
        id: "srv-1".into(),
        name: "Remote".into(),
        protocol: Protocol::Sftp,
        host: "remote.test".into(),
        port: 22,
        user: "user".into(),
        start_path: "/".into(),
        auth: AuthMethod::Password,
        private_key_path: None,
        allow_insecure: false,
    };

    let state = cx.new(|_| {
        let mut s = AppState::new(Location::Remote {
            profile_id: "srv-1".into(),
            path: PathBuf::from("/data"),
        });
        s.remote.save_profile(profile, None).unwrap();
        s
    });
    let network_view = cx.new(|cx| NetworkView::new(state.clone(), cx));

    state.update(cx, |state, cx| {
        state.set_list_timeout_secs(25).unwrap();
        cx.notify();
    });
    cx.run_until_parked();

    network_view.read_with(cx, |nv, cx| {
        assert_eq!(nv.timeout_secs, 25);
        assert_eq!(nv.effective_timeout_secs(state.read(cx)), 25);
    });

    // Retry on disconnected remote calls reconnect_current -> prompts for password when none saved
    network_view.update(cx, |nv, cx| {
        nv.retry(cx);
    });
    state.read_with(cx, |state, _| {
        assert!(state.remote_prompt.is_some());
    });

    // Cancel clears in-flight connection and sets status
    state.update(cx, |state, _| {
        state.connecting = Some("srv-1".into());
    });
    network_view.update(cx, |nv, cx| {
        nv.cancel(cx);
    });
    state.read_with(cx, |state, _| {
        assert!(state.connecting.is_none());
        assert_eq!(
            state.status_message.as_deref(),
            Some("Operação de rede cancelada")
        );
    });

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn settings_view_icons_overrides_presets_and_reset_keep_saved_presets(cx: &mut TestAppContext) {
    let dir = temp_dir("settings_icons_full");
    let settings_file = dir.join("settings.toml");
    let icons_file = dir.join("icons.toml");
    let custom_png = dir.join("custom.png");
    let pdf_svg = dir.join("pdf.svg");
    std::fs::write(&custom_png, b"png").unwrap();
    std::fs::write(&pdf_svg, b"<svg/>").unwrap();

    assert!(SettingsView::is_valid_icon_image_path(&custom_png));
    assert!(SettingsView::is_valid_icon_image_path(
        &dir.join("UPPER.SVG")
    ));
    assert!(!SettingsView::is_valid_icon_image_path(
        &dir.join("notes.txt")
    ));

    // Verify per-type specs carry their owning group next to them for the per-type list.
    let pdf_spec = ICON_TYPE_SPECS
        .iter()
        .find(|s| s.key == "file-pdf")
        .expect("file-pdf spec");
    assert_eq!(pdf_spec.group, IconGroup::Documents);
    assert_eq!(group_for_type_key("file-pdf"), IconGroup::Documents);

    let state = cx.new(|_| {
        AppState::new(Location::Local(dir.clone()))
            .with_settings_path(Some(settings_file.clone()))
            .with_icons_path(Some(icons_file.clone()))
    });
    let (view, cx) = cx.add_window_view(|_, cx| SettingsView::new(state.clone(), cx));

    view.update_in(cx, |view, window, cx| {
        view.set_installed_themes_for_test(Vec::new(), cx);
        view.focus_handle.focus(window);

        // Base + group + type overrides
        view.set_icon_base(IconSource::Theme("Breeze".into()), cx)
            .unwrap();
        view.set_icon_group_override(
            IconGroup::Images,
            Some(IconSource::Image(custom_png.clone())),
            cx,
        )
        .unwrap();
        view.set_icon_type_override("file-pdf", Some(IconSource::Image(pdf_svg.clone())), cx)
            .unwrap();

        // Save preset, modify, apply, rename, delete
        view.save_icon_preset("Escritorio", cx).unwrap();
        view.set_icon_type_override("file-pdf", None, cx).unwrap();
    });

    // Reset to inherit removes the per-type override from icons.toml
    let disk = IconConfig::load_from(&icons_file).unwrap();
    assert!(!disk.active.types.contains_key("file-pdf"));
    assert_eq!(
        disk.active.groups.get(&IconGroup::Images),
        Some(&IconSource::Image(custom_png.clone()))
    );
    assert!(disk.presets.contains_key("Escritorio"));

    view.update(cx, |view, cx| {
        view.apply_icon_preset("Escritorio", cx).unwrap();
    });
    let disk_after_apply = IconConfig::load_from(&icons_file).unwrap();
    assert_eq!(
        disk_after_apply.active.types.get("file-pdf"),
        Some(&IconSource::Image(pdf_svg.clone()))
    );

    view.update(cx, |view, cx| {
        view.rename_icon_preset("Escritorio", "Trabalho", cx)
            .unwrap();
    });
    let disk_after_rename = IconConfig::load_from(&icons_file).unwrap();
    assert!(!disk_after_rename.presets.contains_key("Escritorio"));
    assert!(disk_after_rename.presets.contains_key("Trabalho"));

    // Restaurar padrões returns every icon to built-in and keeps saved presets
    view.update(cx, |view, cx| {
        view.reset_to_defaults(None, cx).unwrap();
    });
    let disk_after_reset = IconConfig::load_from(&icons_file).unwrap();
    assert_eq!(disk_after_reset.active.base, IconSource::BuiltIn);
    assert!(disk_after_reset.active.groups.is_empty());
    assert!(disk_after_reset.active.types.is_empty());
    assert!(disk_after_reset.presets.contains_key("Trabalho"));

    view.update(cx, |view, cx| {
        assert!(view.delete_icon_preset("Trabalho", cx).unwrap());
    });
    let disk_after_delete = IconConfig::load_from(&icons_file).unwrap();
    assert!(!disk_after_delete.presets.contains_key("Trabalho"));

    // Verify keyboard focus order was populated on render and Tab cycles focus into the modal
    cx.run_until_parked();
    view.read_with(cx, |view, _| {
        assert!(view.focus_handles_count() > 10);
    });
    cx.simulate_keystrokes("tab");
    cx.simulate_keystrokes("escape");
    drop(view);
    assert!(cx.windows().is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn sidebar_unified_places_add_remove_and_drag_reorder_with_trash_pinned(cx: &mut TestAppContext) {
    let dir = temp_dir("sidebar_drag_places");
    let custom = dir.join("custom_folder");
    std::fs::create_dir_all(&custom).unwrap();
    let settings_file = dir.join("settings.toml");

    let (main, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|_| {
            AppState::new(Location::Local(custom.clone()))
                .with_settings_path(Some(settings_file.clone()))
        });
        MainView::new(state, window, cx)
    });
    cx.simulate_resize(size(px(1200.), px(720.)));
    cx.run_until_parked();

    // 1. Click "+" button in Places header to add the current folder (`custom_folder`).
    let add_bounds = cx
        .debug_bounds("sidebar-add-place")
        .expect("add button should be visible for unpinned local folder");
    let add_center = add_bounds.center();
    cx.simulate_mouse_move(add_center, None, Modifiers::none());
    cx.simulate_mouse_down(add_center, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(add_center, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();

    let (trash_ix, custom_ix) = main.read_with(cx, |main, cx| {
        let places = &main.sidebar.read(cx).places;
        let trash_ix = places.iter().position(|p| p.is_trash()).unwrap();
        let custom_ix = places
            .iter()
            .position(|p| p.path() == Some(custom.as_path()))
            .unwrap();
        (trash_ix, custom_ix)
    });
    assert!(custom_ix > trash_ix || places_contain_custom(&main, cx, &custom));

    // 2. Drag Trash from `trash_ix` to row 0 (top of Places).
    let from_bounds = cx
        .debug_bounds(Box::leak(format!("place-row-{trash_ix}").into_boxed_str()))
        .expect("trash row bounds");
    let to_bounds = cx.debug_bounds("place-row-0").expect("top row bounds");
    let from_pos = from_bounds.center();
    let to_pos = to_bounds.center();

    cx.simulate_mouse_move(from_pos, None, Modifiers::none());
    cx.simulate_mouse_down(from_pos, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        point(from_pos.x, from_pos.y - px(8.)),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.simulate_mouse_move(to_pos, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(to_pos, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();

    // Dragging Trash must move it to index 0 WITHOUT navigating into Trash.
    main.read_with(cx, |main, cx| {
        assert!(!main.app_state.read(cx).trash_active);
        assert!(main.sidebar.read(cx).places[0].is_trash());
    });

    // 3. Right-clicking Trash (row 0) opens context menu WITHOUT Remove from Places;
    // right-clicking row 1 (folder) offers Remove from Places, and clicking it removes the item.
    let row0 = cx.debug_bounds("place-row-0").unwrap().center();
    cx.simulate_mouse_move(row0, None, Modifiers::none());
    cx.simulate_mouse_down(row0, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(row0, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    main.read_with(cx, |main, cx| {
        let menu = main.context_menu.read(cx);
        assert!(menu.is_open());
        assert!(!menu.entries().iter().any(|e| matches!(
            e,
            ContextMenuEntry::Item {
                action: ContextMenuAction::SidebarRemove(_),
                ..
            }
        )));
    });
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    let removed_path = main.read_with(cx, |main, cx| {
        main.sidebar.read(cx).places[1]
            .path()
            .unwrap()
            .to_path_buf()
    });
    let row1 = cx.debug_bounds("place-row-1").unwrap().center();
    cx.simulate_mouse_move(row1, None, Modifiers::none());
    cx.simulate_mouse_down(row1, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(row1, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    let remove_ix = main.read_with(cx, |main, cx| {
        main.context_menu
            .read(cx)
            .entries()
            .iter()
            .position(|e| {
                matches!(
                    e,
                    ContextMenuEntry::Item {
                        action: ContextMenuAction::SidebarRemove(1),
                        ..
                    }
                )
            })
            .expect("SidebarRemove entry in context menu")
    });
    let remove_btn = cx
        .debug_bounds(Box::leak(
            format!("context-menu-item-{remove_ix}").into_boxed_str(),
        ))
        .expect("context menu item bounds")
        .center();
    cx.simulate_mouse_move(remove_btn, None, Modifiers::none());
    cx.simulate_mouse_down(remove_btn, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(remove_btn, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();

    main.read_with(cx, |main, cx| {
        let places = &main.sidebar.read(cx).places;
        assert!(!places
            .iter()
            .any(|p| p.path() == Some(removed_path.as_path())));
        assert!(places[0].is_trash());
    });

    // 4. Order and removal survive reload from disk.
    let (disk, _) = Settings::load_from(&settings_file).unwrap();
    let disk_places = disk.resolved_places();
    assert_eq!(disk_places[0], PlaceEntry::Trash);
    assert!(!disk_places
        .iter()
        .any(|p| p.path() == Some(removed_path.as_path())));
    assert!(disk_places
        .iter()
        .any(|p| p.path() == Some(custom.as_path())));

    let _ = std::fs::remove_dir_all(&dir);
}

fn places_contain_custom(
    main: &gpui::Entity<MainView>,
    cx: &gpui::VisualTestContext,
    custom: &std::path::Path,
) -> bool {
    main.read_with(cx, |main, cx| {
        main.sidebar
            .read(cx)
            .places
            .iter()
            .any(|p| p.path() == Some(custom))
    })
}

fn list_row_center(
    main: &gpui::Entity<MainView>,
    cx: &mut gpui::VisualTestContext,
    name: &str,
) -> gpui::Point<gpui::Pixels> {
    main.read_with(cx, |main, cx| {
        let ix = main
            .app_state
            .read(cx)
            .entries
            .iter()
            .position(|e| e.name().to_string_lossy() == name)
            .expect("entry in list");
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

fn pointer_drag(
    cx: &mut gpui::VisualTestContext,
    from: gpui::Point<gpui::Pixels>,
    to: gpui::Point<gpui::Pixels>,
) {
    cx.simulate_mouse_move(from, None, Modifiers::none());
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        point(from.x - px(8.), from.y),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
}

#[gpui::test]
fn drag_from_list_to_places_pins_folders_moves_files_and_trashes(cx: &mut TestAppContext) {
    let dir = temp_dir("drag_list_to_places");
    let workspace = dir.join("workspace");
    let sub_folder = workspace.join("projetos");
    let drop_target = dir.join("dest_place");
    std::fs::create_dir_all(&sub_folder).unwrap();
    std::fs::create_dir_all(&drop_target).unwrap();
    std::fs::write(workspace.join("doc.txt"), "hello").unwrap();
    std::fs::write(workspace.join("trashme.txt"), "bye").unwrap();
    let settings_file = dir.join("settings.toml");

    let (main, cx) = cx.add_window_view(|window, cx| {
        let mut settings = Settings::default();
        settings.places = Some(vec![
            PlaceEntry::folder("Destino", drop_target.clone()),
            PlaceEntry::Trash,
        ]);
        let state = cx.new(|cx| {
            let mut s = AppState::new(Location::Local(workspace.clone()))
                .with_settings_path(Some(settings_file.clone()));
            s.settings = settings;
            s.attach(cx);
            s.reload_entries();
            s
        });
        MainView::new(state, window, cx)
    });
    cx.simulate_resize(size(px(1200.), px(720.)));
    cx.run_until_parked();

    // 1. Dragging a folder from the file list onto the Places header pins it into Places.
    let folder_pos = list_row_center(&main, cx, "projetos");
    let header_pos = cx
        .debug_bounds("sidebar-places-header")
        .expect("places header bounds")
        .center();
    pointer_drag(cx, folder_pos, header_pos);
    assert!(places_contain_custom(&main, cx, &sub_folder));

    let (disk, _) = Settings::load_from(&settings_file).unwrap();
    assert!(disk
        .resolved_places()
        .iter()
        .any(|p| p.path() == Some(sub_folder.as_path())));

    // 2. Dragging a file from the file list onto a Place folder moves the file there.
    let doc_pos = list_row_center(&main, cx, "doc.txt");
    let dest_row_pos = cx
        .debug_bounds("place-row-0")
        .expect("Destino row bounds")
        .center();
    pointer_drag(cx, doc_pos, dest_row_pos);
    assert!(drop_target.join("doc.txt").exists());
    assert!(!workspace.join("doc.txt").exists());

    // 3. Dragging a file from the file list onto Trash in Places opens ConfirmTrash.
    let trash_file_pos = list_row_center(&main, cx, "trashme.txt");
    let trash_row_pos = cx
        .debug_bounds("place-row-1")
        .expect("Trash row bounds")
        .center();
    pointer_drag(cx, trash_file_pos, trash_row_pos);
    let dialog = main.read_with(cx, |main, cx| main.dialogs.read(cx).current_dialog.clone());
    assert!(matches!(
        dialog,
        DialogKind::ConfirmTrash { locations } if locations == vec![Location::Local(workspace.join("trashme.txt"))]
    ));

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn settings_view_section_navigation_and_keyboard_toggle(cx: &mut TestAppContext) {
    let dir = temp_dir("settings_sections_kbd");
    let state = cx.new(|_| AppState::new(Location::Local(dir.clone())));
    let (view, cx) = cx.add_window_view(|_, cx| SettingsView::new(state.clone(), cx));

    view.update_in(cx, |view, window, _| {
        view.focus_handle.focus(window);
        assert_eq!(view.active_section(), SettingsSectionId::General);
    });
    cx.run_until_parked();

    // Tab 1 -> HeaderClose, Tab 2 -> Section(General); Down moves to Icons, Up returns to General.
    cx.simulate_keystrokes("tab tab down");
    cx.run_until_parked();
    view.read_with(cx, |view, _| {
        assert_eq!(view.active_section(), SettingsSectionId::Icons);
    });

    cx.simulate_keystrokes("up");
    cx.run_until_parked();
    view.read_with(cx, |view, _| {
        assert_eq!(view.active_section(), SettingsSectionId::General);
    });

    // Tab through the remaining 5 sidebar items lands on the first General toggle (ShowHidden).
    cx.simulate_keystrokes("tab tab tab tab tab tab space");
    cx.run_until_parked();
    state.read_with(cx, |state, _| {
        assert!(state.settings.show_hidden);
    });

    let _ = std::fs::remove_dir_all(&dir);
}

fn wait_frame_background_idle(state: &gpui::Entity<AppState>, cx: &mut gpui::VisualTestContext) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        cx.run_until_parked();
        let loading = state.read_with(cx, |s, _| s.is_frame_background_loading());
        if !loading {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for frame background worker"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[gpui::test]
fn frame_background_off_by_default_decodes_nothing_and_renders_solid_bg(cx: &mut TestAppContext) {
    let dir = temp_dir("frame_bg_default_off");
    let (main, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            let mut s = AppState::new(Location::Local(dir.clone()));
            s.attach(cx);
            s
        });
        MainView::new(state, window, cx)
    });
    cx.simulate_resize(size(px(1200.), px(720.)));
    cx.run_until_parked();

    main.read_with(cx, |main, cx| {
        let state = main.app_state.read(cx);
        assert!(state.settings.background_image.is_none());
        assert!(state.frame_background.is_none());
        assert!(!state.is_frame_background_loading());
        assert!(state.settings_warnings.is_empty());
        assert_eq!(state.frame_background_drops, 0);
    });
    assert!(cx.debug_bounds("frame-background-image").is_none());
    assert!(cx.debug_bounds("frame-background-overlay").is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn frame_background_invalid_missing_and_oversized_fall_back_to_solid_with_one_warning(
    cx: &mut TestAppContext,
) {
    let dir = temp_dir("frame_bg_warnings");
    let settings_file = dir.join("settings.toml");
    let missing_path = dir.join("missing.png");
    let invalid_path = dir.join("not_an_image.txt");
    let oversized_path = dir.join("oversized.png");
    std::fs::write(&invalid_path, b"plain text, not an image").unwrap();
    image::RgbaImage::from_pixel(1, 1, image::Rgba([255, 0, 0, 255]))
        .save(&oversized_path)
        .unwrap();
    let f = std::fs::OpenOptions::new()
        .write(true)
        .open(&oversized_path)
        .unwrap();
    f.set_len(kwati_core::thumbnail::MAX_FRAME_IMAGE_BYTES + 1)
        .unwrap();

    let (main, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            let mut s = AppState::new(Location::Local(dir.clone()))
                .with_settings_path(Some(settings_file.clone()));
            s.attach(cx);
            s
        });
        MainView::new(state, window, cx)
    });
    cx.simulate_resize(size(px(1200.), px(720.)));
    cx.run_until_parked();

    let state = main.read_with(cx, |main, _| main.app_state.clone());
    let (settings_view, mut settings_cx) = open_settings(cx);
    let settings_cx = &mut settings_cx;

    for bad_path in [&missing_path, &invalid_path, &oversized_path] {
        settings_view.update(cx, |view, cx| {
            view.set_background_image(Some(bad_path.clone()), None, cx)
                .unwrap();
        });
        wait_frame_background_idle(&state, cx);
        cx.run_until_parked();

        state.read_with(cx, |s, _| {
            assert!(
                s.frame_background.is_none(),
                "bad path {} must fall back to solid bg",
                bad_path.display()
            );
            assert_eq!(s.settings_warnings.len(), 1);
            assert_eq!(s.settings_warnings[0].key, "background_image");
            assert_eq!(
                s.status_message.as_deref(),
                Some(s.settings_warnings[0].message.as_str())
            );
        });
        settings_view.read_with(cx, |view, cx| {
            assert!(view.frame_background_warning(cx).is_some());
        });
        assert!(cx.debug_bounds("frame-background-image").is_none());
        assert!(cx.debug_bounds("frame-background-overlay").is_none());
        assert!(settings_cx
            .debug_bounds("settings-frame-bg-warning")
            .is_some());
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn frame_background_replace_remove_and_stale_generation_drop_old_images(cx: &mut TestAppContext) {
    let dir = temp_dir("frame_bg_replace_drop");
    let settings_file = dir.join("settings.toml");
    let img_a = dir.join("a.png");
    let img_b = dir.join("b.png");
    let img_c = dir.join("c.png");
    image::RgbaImage::from_pixel(32, 32, image::Rgba([20, 40, 60, 255]))
        .save(&img_a)
        .unwrap();
    image::RgbaImage::from_pixel(32, 32, image::Rgba([220, 200, 180, 255]))
        .save(&img_b)
        .unwrap();
    image::RgbaImage::from_pixel(32, 32, image::Rgba([100, 180, 100, 255]))
        .save(&img_c)
        .unwrap();

    let (main, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            let mut s = AppState::new(Location::Local(dir.clone()))
                .with_settings_path(Some(settings_file.clone()));
            s.attach(cx);
            s
        });
        MainView::new(state, window, cx)
    });
    cx.simulate_resize(size(px(1200.), px(720.)));
    cx.run_until_parked();

    let state = main.read_with(cx, |main, _| main.app_state.clone());
    let settings_view = main.update(cx, |main, cx| {
        cx.new(|cx| SettingsView::new(main.app_state.clone(), cx))
    });

    // 1. Load image A.
    settings_view.update(cx, |view, cx| {
        view.set_background_image(Some(img_a.clone()), None, cx)
            .unwrap();
    });
    wait_frame_background_idle(&state, cx);
    cx.run_until_parked();

    let id_a = state.read_with(cx, |s, _| {
        let bg = s.frame_background.as_ref().expect("image A loaded");
        assert_eq!(bg.path, img_a);
        assert!(s.settings_warnings.is_empty());
        bg.image.id
    });
    assert!(cx.debug_bounds("frame-background-image").is_some());
    assert!(cx.debug_bounds("frame-background-overlay").is_some());
    assert!(cx.debug_bounds("sheet").is_some());

    // 2. Replace with image B: old texture A must be dropped via cx.drop_image.
    settings_view.update(cx, |view, cx| {
        view.set_background_image(Some(img_b.clone()), None, cx)
            .unwrap();
    });
    wait_frame_background_idle(&state, cx);
    cx.run_until_parked();

    state.read_with(cx, |s, _| {
        let bg = s.frame_background.as_ref().expect("image B loaded");
        assert_eq!(bg.path, img_b);
        assert_ne!(bg.image.id, id_a);
        assert_eq!(s.frame_background_drops, 1);
    });

    // 3. Rapidly replace C then immediately remove: stale C must never appear and B is dropped.
    settings_view.update(cx, |view, cx| {
        view.set_background_image(Some(img_c.clone()), None, cx)
            .unwrap();
        view.set_background_image(None, None, cx).unwrap();
    });
    wait_frame_background_idle(&state, cx);
    cx.run_until_parked();

    state.read_with(cx, |s, _| {
        assert!(s.frame_background.is_none());
        assert!(s.settings.background_image.is_none());
        assert!(s.settings.background_image_opacity.is_none());
        assert!(s.frame_background_drops >= 2);
    });
    assert!(cx.debug_bounds("frame-background-image").is_none());
    assert!(cx.debug_bounds("frame-background-overlay").is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn frame_background_opacity_clamps_to_safe_minimum_and_persists_across_reload(
    cx: &mut TestAppContext,
) {
    let dir = temp_dir("frame_bg_opacity");
    let settings_file = dir.join("settings.toml");
    let black_img = dir.join("black.png");
    image::RgbaImage::from_pixel(32, 32, image::Rgba([0, 0, 0, 255]))
        .save(&black_img)
        .unwrap();

    let (main, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            let mut s = AppState::new(Location::Local(dir.clone()))
                .with_settings_path(Some(settings_file.clone()));
            s.attach(cx);
            s
        });
        MainView::new(state, window, cx)
    });
    cx.simulate_resize(size(px(1200.), px(720.)));
    cx.run_until_parked();

    let state = main.read_with(cx, |main, _| main.app_state.clone());
    let (settings_view, mut settings_cx) = open_settings(cx);
    let settings_cx = &mut settings_cx;

    settings_view.update(cx, |view, cx| {
        view.set_background_image(Some(black_img.clone()), None, cx)
            .unwrap();
    });
    wait_frame_background_idle(&state, cx);
    cx.run_until_parked();

    let theme = cx.read(kwati_gui::theme::Theme::get);
    let min_safe = state.read_with(cx, |s, _| s.min_frame_overlay_opacity(&theme));
    assert!(
        min_safe > 0.90,
        "black image in test light theme needs >90%, got {min_safe}"
    );

    // Trying to lower below the contrast floor clamps to `min_safe`.
    settings_view.update(cx, |view, cx| {
        view.set_background_image_opacity(Some(0.25), cx).unwrap();
    });
    state.read_with(cx, |s, _| {
        assert!(s.effective_frame_overlay_opacity(&theme) >= min_safe - 1e-5);
    });

    // Stepping up raises above the floor; stepping down stops at the floor.
    settings_view.update(cx, |view, cx| {
        view.step_background_image_opacity(0.03, cx).unwrap();
    });
    cx.run_until_parked();
    let raised = state.read_with(cx, |s, _| s.effective_frame_overlay_opacity(&theme));
    assert!(raised > min_safe + 0.01);

    // Reloading settings from disk preserves the raised opacity and background image.
    let (disk, warnings) = Settings::load_from(&settings_file).unwrap();
    assert!(warnings.is_empty());
    assert_eq!(disk.background_image.as_ref(), Some(&black_img));
    assert!(
        (disk.effective_background_image_opacity(min_safe) - raised).abs() < 1e-3,
        "reloaded opacity should match raised value"
    );

    // Clicking `-` below minimum returns to floor and cannot go lower.
    settings_view.update(cx, |view, cx| {
        view.step_background_image_opacity(-0.50, cx).unwrap();
    });
    state.read_with(cx, |s, _| {
        assert!((s.effective_frame_overlay_opacity(&theme) - min_safe).abs() < 1e-4);
    });

    // Clicking `+`, `−`, and `Mínimo` in Settings UI exercises the rendered buttons.
    settings_view.update(cx, |view, cx| view.scroll_to_bottom(cx));
    cx.run_until_parked();
    let inc_center = settings_cx
        .debug_bounds("settings-frame-bg-opacity-inc")
        .expect("opacity + button bounds")
        .center();
    settings_cx.simulate_mouse_move(inc_center, None, Modifiers::none());
    settings_cx.simulate_mouse_down(inc_center, MouseButton::Left, Modifiers::none());
    settings_cx.simulate_mouse_up(inc_center, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    let after_inc = state.read_with(cx, |s, _| s.effective_frame_overlay_opacity(&theme));
    assert!(after_inc > min_safe + 0.01);

    let min_center = settings_cx
        .debug_bounds("settings-frame-bg-opacity-min")
        .expect("opacity minimum pill bounds")
        .center();
    settings_cx.simulate_mouse_move(min_center, None, Modifiers::none());
    settings_cx.simulate_mouse_down(min_center, MouseButton::Left, Modifiers::none());
    settings_cx.simulate_mouse_up(min_center, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    state.read_with(cx, |s, _| {
        assert!((s.effective_frame_overlay_opacity(&theme) - min_safe).abs() < 1e-4);
        assert!(s.settings.background_image_opacity.is_none());
    });

    // Clicking `Remover` clears the image and drops the texture.
    let remove_center = settings_cx
        .debug_bounds("settings-frame-bg-remove")
        .expect("remove background image button bounds")
        .center();
    settings_cx.simulate_mouse_move(remove_center, None, Modifiers::none());
    settings_cx.simulate_mouse_down(remove_center, MouseButton::Left, Modifiers::none());
    settings_cx.simulate_mouse_up(remove_center, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    state.read_with(cx, |s, _| {
        assert!(s.settings.background_image.is_none());
        assert!(s.frame_background.is_none());
        assert_eq!(s.frame_background_drops, 1);
    });

    // Corrupted opacity in settings.toml on reload emits ONE warning and falls back to default.
    std::fs::write(
        &settings_file,
        format!(
            "background_image = {:?}\nbackground_image_opacity = 5.0\n",
            black_img.to_string_lossy()
        ),
    )
    .unwrap();
    let mut reloaded = AppState::new(Location::Local(dir.clone()));
    let reload_warnings = reloaded.load_settings_from(&settings_file).unwrap();
    assert_eq!(reload_warnings.len(), 1);
    assert_eq!(reload_warnings[0].key, "background_image_opacity");
    assert_eq!(
        reloaded.settings.background_image.as_ref(),
        Some(&black_img)
    );
    assert_eq!(reloaded.settings.background_image_opacity, None);

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn frame_background_drops_active_window_atlas_on_remove_and_reset(cx: &mut TestAppContext) {
    let dir = temp_dir("frame_bg_atlas_drop");
    let settings_file = dir.join("settings.toml");
    let img_a = dir.join("a.png");
    let img_b = dir.join("b.png");
    let img_c = dir.join("c.png");
    image::RgbaImage::from_pixel(32, 32, image::Rgba([20, 40, 60, 255]))
        .save(&img_a)
        .unwrap();
    image::RgbaImage::from_pixel(32, 32, image::Rgba([200, 180, 160, 255]))
        .save(&img_b)
        .unwrap();
    image::RgbaImage::from_pixel(32, 32, image::Rgba([90, 140, 190, 255]))
        .save(&img_c)
        .unwrap();

    let (main, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            let mut s = AppState::new(Location::Local(dir.clone()))
                .with_settings_path(Some(settings_file.clone()));
            s.settings.motion_preference = kwati_core::MotionPreference::Reduced;
            s.attach(cx);
            s
        });
        MainView::new(state, window, cx)
    });
    cx.simulate_resize(size(px(1200.), px(720.)));
    cx.run_until_parked();

    let state = main.read_with(cx, |main, _| main.app_state.clone());
    let (settings_view, mut settings_cx) = open_settings(cx);
    let settings_cx = &mut settings_cx;

    // 1. Load image A and verify it is cached in the active window's sprite atlas.
    settings_view.update(cx, |view, cx| {
        view.set_background_image(Some(img_a.clone()), None, cx)
            .unwrap();
    });
    wait_frame_background_idle(&state, cx);
    cx.run_until_parked();

    let render_img_a = state.read_with(cx, |s, _| {
        s.frame_background
            .as_ref()
            .expect("image A loaded")
            .image
            .clone()
    });
    assert!(
        cx.update(|window, _| window.has_image_in_atlas(&render_img_a)),
        "image A must be cached in the active window sprite atlas after paint"
    );

    // 2. Click `Remover` via UI event dispatch (window popped from cx.windows): must drop A from atlas.
    settings_view.update(cx, |view, cx| view.scroll_to_bottom(cx));
    cx.run_until_parked();
    let remove_center = settings_cx
        .debug_bounds("settings-frame-bg-remove")
        .expect("remove button bounds")
        .center();
    settings_cx.simulate_mouse_move(remove_center, None, Modifiers::none());
    settings_cx.simulate_mouse_down(remove_center, MouseButton::Left, Modifiers::none());
    settings_cx.simulate_mouse_up(remove_center, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();

    assert!(
        !cx.update(|window, _| window.has_image_in_atlas(&render_img_a)),
        "clicking Remover must drop image A from the active window sprite atlas"
    );

    // 3. Load image B, then replace with image C inside an active window update callback: must drop B.
    settings_view.update(cx, |view, cx| {
        view.set_background_image(Some(img_b.clone()), None, cx)
            .unwrap();
    });
    wait_frame_background_idle(&state, cx);
    cx.run_until_parked();

    let render_img_b = state.read_with(cx, |s, _| {
        s.frame_background
            .as_ref()
            .expect("image B loaded")
            .image
            .clone()
    });
    assert!(
        cx.update(|window, _| window.has_image_in_atlas(&render_img_b)),
        "image B must be cached in the active window sprite atlas after paint"
    );

    settings_cx.update(|window, cx| {
        settings_view.update(cx, |view, cx| {
            view.set_background_image(Some(img_c.clone()), Some(window), cx)
                .unwrap();
        });
    });
    assert!(
        !cx.update(|window, _| window.has_image_in_atlas(&render_img_b)),
        "replacing background image during active window update must drop B from sprite atlas"
    );
    wait_frame_background_idle(&state, cx);
    cx.run_until_parked();

    let render_img_c = state.read_with(cx, |s, _| {
        s.frame_background
            .as_ref()
            .expect("image C loaded")
            .image
            .clone()
    });
    assert!(
        cx.update(|window, _| window.has_image_in_atlas(&render_img_c)),
        "image C must be cached in the active window sprite atlas after paint"
    );

    // 4. Click `Restaurar padrões` via UI event dispatch (window popped from cx.windows): must drop C.
    let reset_center = settings_cx
        .debug_bounds("settings-reset")
        .expect("reset button bounds")
        .center();
    settings_cx.simulate_mouse_move(reset_center, None, Modifiers::none());
    settings_cx.simulate_mouse_down(reset_center, MouseButton::Left, Modifiers::none());
    settings_cx.simulate_mouse_up(reset_center, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();

    assert!(
        !cx.update(|window, _| window.has_image_in_atlas(&render_img_c)),
        "clicking Restaurar padrões must drop image C from the active window sprite atlas"
    );
    state.read_with(cx, |s, _| {
        assert!(s.frame_background.is_none());
        assert!(s.settings.background_image.is_none());
    });

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn frame_background_remove_clears_stale_opacity_warning(cx: &mut TestAppContext) {
    let dir = temp_dir("frame_bg_remove_opacity_warning");
    let settings_file = dir.join("settings.toml");
    let img_path = dir.join("bg.png");
    image::RgbaImage::from_pixel(32, 32, image::Rgba([20, 40, 60, 255]))
        .save(&img_path)
        .unwrap();
    std::fs::write(
        &settings_file,
        format!(
            "motion_preference = \"reduced\"\nbackground_image = {:?}\nbackground_image_opacity = 5.0\n",
            img_path.to_string_lossy()
        ),
    )
    .unwrap();

    let (main, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            let mut s = AppState::new(Location::Local(dir.clone()));
            s.load_settings_from(&settings_file).unwrap();
            s.attach(cx);
            s
        });
        MainView::new(state, window, cx)
    });
    cx.simulate_resize(size(px(1200.), px(720.)));
    cx.run_until_parked();

    let state = main.read_with(cx, |main, _| main.app_state.clone());
    let (settings_view, mut settings_cx) = open_settings(cx);
    let settings_cx = &mut settings_cx;
    wait_frame_background_idle(&state, cx);

    settings_view.update(cx, |view, cx| {
        view.scroll_to_bottom(cx);
    });
    cx.run_until_parked();

    state.read_with(cx, |s, _| {
        assert!(s
            .settings_warnings
            .iter()
            .any(|w| w.key == "background_image_opacity"));
    });
    settings_view.read_with(cx, |view, cx| {
        assert!(view.frame_background_warning(cx).is_some());
    });
    assert!(settings_cx
        .debug_bounds("settings-frame-bg-warning")
        .is_some());

    let remove_center = settings_cx
        .debug_bounds("settings-frame-bg-remove")
        .expect("remove button bounds")
        .center();
    settings_cx.simulate_mouse_move(remove_center, None, Modifiers::none());
    settings_cx.simulate_mouse_down(remove_center, MouseButton::Left, Modifiers::none());
    settings_cx.simulate_mouse_up(remove_center, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();

    state.read_with(cx, |s, _| {
        assert!(
            s.settings.background_image.is_none(),
            "clicking Remover must clear background_image"
        );
        assert!(
            !s.settings_warnings
                .iter()
                .any(|w| w.key == "background_image_opacity"),
            "removing background image must clear stale background_image_opacity warning"
        );
    });
    settings_view.read_with(cx, |view, cx| {
        assert!(view.frame_background_warning(cx).is_none());
    });
    assert!(settings_cx
        .debug_bounds("settings-frame-bg-warning")
        .is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn frame_background_reloads_same_path_on_apply_loaded_settings(cx: &mut TestAppContext) {
    let dir = temp_dir("frame_bg_reload_same_path");
    let settings_file = dir.join("settings.toml");
    let img_path = dir.join("wall.png");
    std::fs::write(
        &settings_file,
        format!("background_image = {:?}\n", img_path.to_string_lossy()),
    )
    .unwrap();

    let (main, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            let mut s = AppState::new(Location::Local(dir.clone()));
            s.load_settings_from(&settings_file).unwrap();
            s.attach(cx);
            s
        });
        MainView::new(state, window, cx)
    });
    cx.simulate_resize(size(px(1200.), px(720.)));
    cx.run_until_parked();

    let state = main.read_with(cx, |main, _| main.app_state.clone());
    wait_frame_background_idle(&state, cx);
    cx.run_until_parked();

    // Initially missing on disk: no texture and one warning.
    state.read_with(cx, |s, _| {
        assert!(s.frame_background.is_none());
        assert!(s
            .settings_warnings
            .iter()
            .any(|w| w.key == "background_image"));
    });

    // Create the image at the exact same configured path and reload settings.toml.
    image::RgbaImage::from_pixel(32, 32, image::Rgba([240, 240, 240, 255]))
        .save(&img_path)
        .unwrap();
    state.update(cx, |s, _| {
        s.load_settings_from(&settings_file).unwrap();
    });
    wait_frame_background_idle(&state, cx);
    cx.run_until_parked();

    let first_id = state.read_with(cx, |s, _| {
        let bg = s
            .frame_background
            .as_ref()
            .expect("reloading same path after file creation must decode image");
        assert!(s.settings_warnings.is_empty());
        bg.image.id
    });

    // Replace the file on disk at the same path and reload settings.toml again.
    image::RgbaImage::from_pixel(32, 32, image::Rgba([0, 0, 0, 255]))
        .save(&img_path)
        .unwrap();
    state.update(cx, |s, _| {
        s.load_settings_from(&settings_file).unwrap();
    });
    wait_frame_background_idle(&state, cx);
    cx.run_until_parked();

    state.read_with(cx, |s, _| {
        let bg = s
            .frame_background
            .as_ref()
            .expect("reloading same path after file replacement must re-decode image");
        assert_ne!(
            bg.image.id, first_id,
            "reloading replaced image at same path must produce a new RenderImage"
        );
    });

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn window_transparency_controls_switch_mode_adjust_opacity_and_persist(cx: &mut TestAppContext) {
    let dir = temp_dir("window_transparency_controls");
    let settings_file = dir.join("settings.toml");
    let img_path = dir.join("wall.png");
    image::RgbaImage::from_pixel(32, 32, image::Rgba([200, 200, 200, 255]))
        .save(&img_path)
        .unwrap();
    std::fs::write(
        &settings_file,
        format!("background_image = {:?}\n", img_path.to_string_lossy()),
    )
    .unwrap();

    let (main, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            let mut s = AppState::new(Location::Local(dir.clone()));
            s.load_settings_from(&settings_file).unwrap();
            s.settings.motion_preference = kwati_core::MotionPreference::Reduced;
            s.attach(cx);
            s
        });
        MainView::new(state, window, cx)
    });
    cx.simulate_resize(size(px(1200.), px(720.)));
    cx.run_until_parked();

    let state = main.read_with(cx, |main, _| main.app_state.clone());
    let (settings_view, mut settings_cx) = open_settings(cx);
    let settings_cx = &mut settings_cx;
    wait_frame_background_idle(&state, cx);
    cx.run_until_parked();
    state.read_with(cx, |s, _| {
        assert!(s.frame_background.is_some());
    });

    settings_view.update(cx, |view, cx| {
        view.select_section(SettingsSectionId::General, cx);
    });
    cx.run_until_parked();
    settings_view.update(cx, |view, cx| view.scroll_to_bottom(cx));
    cx.run_until_parked();

    // Default is off; opacity row is hidden, image picker is visible.
    state.read_with(cx, |s, _| {
        assert!(!s.settings.window_transparency);
    });
    assert!(settings_cx
        .debug_bounds("settings-window-transparency-opacity-dec")
        .is_none());
    assert!(settings_cx.debug_bounds("settings-frame-bg-pick").is_some());

    let click = |cx: &mut gpui::VisualTestContext, selector: &'static str| {
        let center = cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("missing bounds for {selector}"))
            .center();
        cx.simulate_mouse_move(center, None, Modifiers::none());
        cx.simulate_mouse_down(center, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(center, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
    };

    click(settings_cx, "settings-window-transparency-on");
    state.read_with(cx, |s, _| {
        assert!(s.settings.window_transparency);
        assert!(!s.settings.window_sheet_transparency);
        assert!(
            s.frame_background.is_none(),
            "frame background texture must be dropped while real window transparency is active"
        );
        assert_eq!(s.frame_background_drops, 1);
        assert!(s.settings.background_image.is_some());
    });
    assert!(settings_cx
        .debug_bounds("settings-window-transparency-scope-both")
        .is_some());
    assert!(settings_cx
        .debug_bounds("settings-window-transparency-opacity-dec")
        .is_some());
    assert!(settings_cx
        .debug_bounds("settings-window-sheet-transparency-opacity-dec")
        .is_none());
    assert!(
        settings_cx.debug_bounds("settings-frame-bg-pick").is_none(),
        "frame background image controls must be hidden while real window transparency is active"
    );

    settings_view.update(cx, |view, cx| view.scroll_to_bottom(cx));
    cx.run_until_parked();
    click(settings_cx, "settings-window-transparency-opacity-dec");
    state.read_with(cx, |s, _| {
        assert!(s.settings.window_transparency);
        assert!((s.settings.effective_window_transparency_opacity() - 0.70).abs() < 1e-4);
    });

    click(settings_cx, "settings-window-transparency-scope-both");
    settings_view.update(cx, |view, cx| view.scroll_to_bottom(cx));
    cx.run_until_parked();
    state.read_with(cx, |s, _| {
        assert!(s.settings.window_sheet_transparency);
    });
    assert!(settings_cx
        .debug_bounds("settings-window-sheet-transparency-opacity-dec")
        .is_some());

    click(
        settings_cx,
        "settings-window-sheet-transparency-opacity-dec",
    );
    click(
        settings_cx,
        "settings-window-sheet-transparency-opacity-dec",
    );
    state.read_with(cx, |s, _| {
        assert!((s.settings.effective_window_transparency_opacity() - 0.70).abs() < 1e-4);
        assert!((s.settings.effective_window_sheet_transparency_opacity() - 0.65).abs() < 1e-4);
    });

    let (loaded, warnings) = Settings::load_from(&settings_file).unwrap();
    assert!(warnings.is_empty());
    assert!(loaded.window_transparency);
    assert!(loaded.window_sheet_transparency);
    assert!((loaded.effective_window_transparency_opacity() - 0.70).abs() < 1e-4);
    assert!((loaded.effective_window_sheet_transparency_opacity() - 0.65).abs() < 1e-4);

    click(
        settings_cx,
        "settings-window-sheet-transparency-opacity-default",
    );
    click(settings_cx, "settings-window-transparency-opacity-default");
    state.read_with(cx, |s, _| {
        assert_eq!(s.settings.window_transparency_opacity, None);
        assert_eq!(s.settings.window_sheet_transparency_opacity, None);
    });

    click(settings_cx, "settings-window-transparency-scope-frame");
    state.read_with(cx, |s, _| {
        assert!(!s.settings.window_sheet_transparency);
    });
    assert!(settings_cx
        .debug_bounds("settings-window-sheet-transparency-opacity-dec")
        .is_none());

    click(settings_cx, "settings-window-transparency-off");
    wait_frame_background_idle(&state, cx);
    cx.run_until_parked();
    state.read_with(cx, |s, _| {
        assert!(!s.settings.window_transparency);
        assert!(
            s.frame_background.is_some(),
            "frame background texture must reload after disabling real window transparency"
        );
    });
    assert!(settings_cx
        .debug_bounds("settings-window-transparency-scope-both")
        .is_none());
    assert!(settings_cx
        .debug_bounds("settings-window-transparency-opacity-dec")
        .is_none());
    assert!(settings_cx
        .debug_bounds("settings-window-sheet-transparency-opacity-dec")
        .is_none());
    assert!(settings_cx.debug_bounds("settings-frame-bg-pick").is_some());

    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(target_os = "linux")]
#[gpui::test]
fn settings_view_default_apps_policy_and_mime_associations(cx: &mut TestAppContext) {
    struct EnvGuard {
        saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
    }
    impl EnvGuard {
        fn set(pairs: &[(&'static str, std::ffi::OsString)]) -> Self {
            let mut saved = Vec::with_capacity(pairs.len());
            for (k, v) in pairs {
                saved.push((*k, std::env::var_os(k)));
                std::env::set_var(k, v);
            }
            Self { saved }
        }
    }
    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (k, v) in self.saved.drain(..) {
                match v {
                    Some(val) => std::env::set_var(k, val),
                    None => std::env::remove_var(k),
                }
            }
        }
    }

    let dir = temp_dir("settings_default_apps");
    let config_home = dir.join("config");
    let data_home = dir.join("data");
    let apps_dir = data_home.join("applications");
    std::fs::create_dir_all(&config_home).unwrap();
    std::fs::create_dir_all(&apps_dir).unwrap();

    std::fs::write(
        apps_dir.join("editor-a.desktop"),
        "[Desktop Entry]\nType=Application\nName=Editor A\nExec=sh %f\nMimeType=text/plain;application/json;\n",
    )
    .unwrap();
    std::fs::write(
        apps_dir.join("editor-b.desktop"),
        "[Desktop Entry]\nType=Application\nName=Editor B\nExec=sh %f\nMimeType=text/plain;\n",
    )
    .unwrap();
    std::fs::write(
        config_home.join("mimeapps.list"),
        "[Default Applications]\napplication/json=code.desktop;\ntext/plain=editor-a.desktop;\n",
    )
    .unwrap();

    let _env = EnvGuard::set(&[
        ("XDG_CONFIG_HOME", config_home.clone().into_os_string()),
        ("XDG_DATA_HOME", data_home.clone().into_os_string()),
        ("XDG_DATA_DIRS", data_home.clone().into_os_string()),
    ]);

    let settings_file = dir.join("settings.toml");
    let state = cx.new(|_| {
        AppState::new(Location::Local(dir.clone())).with_settings_path(Some(settings_file.clone()))
    });
    let (view, cx) = cx.add_window_view(|_, cx| SettingsView::new(state.clone(), cx));

    let wait_mime_idle = |view: &gpui::Entity<SettingsView>, cx: &mut gpui::VisualTestContext| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            let loading = view.read_with(cx, |v, _| v.is_mime_associations_loading());
            if !loading {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for mime associations task"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    };

    view.update(cx, |view, cx| {
        view.select_section(SettingsSectionId::DefaultApps, cx);
        assert_eq!(view.active_section(), SettingsSectionId::DefaultApps);
    });
    wait_mime_idle(&view, cx);

    // Executable policy persists cleanly.
    view.update(cx, |view, cx| {
        view.set_executable_open_policy(ExecutableOpenPolicy::Run, cx)
            .unwrap();
    });
    cx.run_until_parked();
    state.read_with(cx, |s, _| {
        assert_eq!(s.executable_open_policy(), ExecutableOpenPolicy::Run);
    });
    let (disk, warnings) = Settings::load_from(&settings_file).unwrap();
    assert!(warnings.is_empty());
    assert_eq!(disk.executable_open_policy, ExecutableOpenPolicy::Run);

    // Associations loaded asynchronously with missing default + conflict count.
    view.read_with(cx, |view, _| {
        let assocs = view.mime_associations();
        let json = assocs
            .iter()
            .find(|e| e.mime == "application/json")
            .expect("missing application/json entry");
        assert!(json.missing);
        assert_eq!(json.desktop_id, "code.desktop");

        let plain = assocs
            .iter()
            .find(|e| e.mime == "text/plain")
            .expect("missing text/plain entry");
        assert!(!plain.missing);
        assert!(plain.candidate_count >= 2);
    });

    // Escape takes the picker away and leaves the window.
    view.update_in(cx, |view, window, cx| {
        view.focus_handle.focus(window);
        view.open_mime_picker("application/json".to_string(), cx);
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("escape");
    assert_eq!(cx.windows().len(), 1);

    // An explorer shows the outcome, which it draws only when told that the state changed.
    let shown = std::rc::Rc::new(std::cell::RefCell::new(None));
    let shown_by_explorer = shown.clone();
    cx.update(|_, cx| {
        cx.observe(&state, move |state, cx| {
            *shown_by_explorer.borrow_mut() = state.read(cx).status_message.clone()
        })
        .detach()
    });

    // Assign valid replacement for application/json.
    view.update(cx, |view, cx| {
        view.open_mime_picker("application/json".to_string(), cx);
        view.assign_mime_default(
            "application/json".to_string(),
            "editor-a.desktop".to_string(),
            Some("Editor A".to_string()),
            cx,
        );
    });
    wait_mime_idle(&view, cx);
    view.read_with(cx, |view, _| {
        let json = view
            .mime_associations()
            .iter()
            .find(|e| e.mime == "application/json")
            .expect("application/json should remain present after assign");
        assert!(!json.missing);
        assert_eq!(json.desktop_id, "editor-a.desktop");
    });
    assert_eq!(
        shown.take().as_deref(),
        Some("Padrão de application/json definido como Editor A.")
    );

    // Remove association for application/json.
    view.update(cx, |view, cx| {
        view.clear_mime_default("application/json".to_string(), cx);
    });
    wait_mime_idle(&view, cx);
    view.read_with(cx, |view, _| {
        assert!(
            view.mime_associations()
                .iter()
                .all(|e| e.mime != "application/json"),
            "application/json should be gone after clear"
        );
    });
    assert_eq!(
        shown.take().as_deref(),
        Some("Associação padrão removida para application/json.")
    );

    // Closing Settings drops in-flight tasks without panic.
    view.update(cx, |view, cx| {
        view.set_executable_open_policy(ExecutableOpenPolicy::OpenWithDefault, cx)
            .unwrap();
        view.reload_mime_associations(cx);
    });
    cx.update(|window, _| window.remove_window());
    drop(view);
    cx.run_until_parked();
    state.read_with(cx, |s, _| {
        assert_eq!(
            s.executable_open_policy(),
            ExecutableOpenPolicy::OpenWithDefault
        );
    });

    let _ = std::fs::remove_dir_all(&dir);
}
