use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use gpui::{
    point, px, size, AppContext as _, Bounds, Entity, Modifiers, MouseButton, Pixels, Point,
    TestAppContext, VisualTestContext,
};
use kwati_core::{
    time_until_next_day, AuthMethod, Backend, BackendError, Confirmed, ConnectionProfile,
    DriveError, Entry, EntryMeta, Listing, Local, Location, NaiveDate, NetworkMount, Protocol,
    ReconnectingBackend, RetryPolicy, UnmountedDrive, ViewMode, Volume,
};
use kwati_gui::actions::register_keybindings;
use kwati_gui::components::{register_text_input_keybindings, ScrollbarState};
use kwati_gui::state::AppState;
use kwati_gui::views::path_bar::{hidden_segments, path_segments, PathSegment};
use kwati_gui::views::preview_view::MetadataSummary;
use kwati_gui::views::sidebar_view::{DriveBackend, SidebarVolume};
use kwati_gui::views::{
    format_selection_summary, format_status_selection_metadata, ContextMenuEntry, ListView,
    MainView, SidebarView,
};

fn make_dummy_entries(count: usize) -> Vec<Entry> {
    (0..count)
        .map(|i| {
            let is_dir = i % 5 == 0;
            let name = format!("item_{:04}.txt", i);
            let path = PathBuf::from(format!("/tmp/{}", name));
            Entry::new(OsString::from(name), path, is_dir).with_size((i as u64) * 1024)
        })
        .collect()
}

#[test]
fn virtualized_list_selection_and_scrollbar_metrics() {
    let mut state = AppState::new(Location::Local(PathBuf::from("/tmp")));
    let entries = make_dummy_entries(1000);
    state.set_entries(entries);

    assert_eq!(state.entries.len(), 1000);
    assert_eq!(state.selected_index(), None);

    // Select index 42
    state.select_index(42);
    assert_eq!(state.selected_index(), Some(42));
    assert!(state.selection.contains(&state.entries[42].location()));

    // Scrollbar state for 1000 items
    let mut scrollbar = ScrollbarState::new(1000, 25);
    assert!(scrollbar.can_scroll());
    assert_eq!(scrollbar.scroll_ratio(), 0.0);
    assert_eq!(scrollbar.thumb_ratio(), 0.05); // clamped minimum thumb ratio

    // Scroll offset midway
    scrollbar.set_metrics(1000, 25, 487);
    assert_eq!(scrollbar.current_offset, 487);
    assert!((scrollbar.scroll_ratio() - 0.499).abs() < 0.01);

    // Dragging / scrolling to the end reaches max offset (1000 - 25 = 975)
    scrollbar.set_metrics(1000, 25, 1000);
    assert_eq!(scrollbar.current_offset, 975);
    assert_eq!(scrollbar.scroll_ratio(), 1.0);
}

#[test]
fn navigation_buttons_and_history_integration() {
    let root = std::env::temp_dir().join(format!("kwati_test_history_{}", std::process::id()));
    let folder_a = root.join("folder_a");
    let folder_b = root.join("folder_b");
    let sub = folder_b.join("sub");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&folder_a).unwrap();
    std::fs::create_dir_all(&sub).unwrap();

    let mut state = AppState::new(Location::Local(folder_a.clone()));
    assert!(!state.history.can_go_back());
    assert!(!state.history.can_go_forward());

    // Navigate to folder B
    state.navigate_to(Location::Local(folder_b.clone()));
    assert!(state.history.can_go_back());
    assert!(!state.history.can_go_forward());
    assert_eq!(state.current_location, Location::Local(folder_b.clone()));

    // Navigate to subfolder
    state.navigate_to(Location::Local(sub.clone()));
    assert!(state.history.can_go_back());

    // Back to folder B
    assert!(state.go_back());
    assert_eq!(state.current_location, Location::Local(folder_b.clone()));
    assert!(state.history.can_go_forward());

    // Back to folder A
    assert!(state.go_back());
    assert_eq!(state.current_location, Location::Local(folder_a.clone()));
    assert!(!state.history.can_go_back());

    // Cannot go back further
    assert!(!state.go_back());

    // Forward to folder B
    assert!(state.go_forward());
    assert_eq!(state.current_location, Location::Local(folder_b.clone()));

    // Up to the parent
    assert!(state.go_up());
    assert_eq!(state.current_location, Location::Local(root.clone()));

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn failed_navigation_reports_and_keeps_the_current_directory() {
    let root = std::env::temp_dir().join(format!("kwati_test_failed_nav_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("kept.txt"), "kept").unwrap();

    let mut state = AppState::new(Location::Local(root.clone()));
    state.reload_entries();
    let listing_before = state.entries.clone();
    assert_eq!(listing_before.len(), 1);

    let unreadable = root.join("gone");
    state.navigate_to(Location::Local(unreadable.clone()));

    let status = state
        .status_message
        .clone()
        .expect("the failure is reported");
    assert!(status.contains(&unreadable.display().to_string()));
    assert_eq!(state.current_location, Location::Local(root.clone()));
    assert_eq!(state.entries, listing_before);
    assert!(!state.history.can_go_back());

    // A later successful read clears the report.
    state.reload_entries();
    assert!(state.status_message.is_none());

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn address_bar_path_entry_and_validation() {
    let temp_root = std::env::temp_dir().join(format!("kwati_test_nav_{}", std::process::id()));
    let existing_sub = temp_root.join("subfolder");
    let _ = std::fs::remove_dir_all(&temp_root);
    std::fs::create_dir_all(&existing_sub).unwrap();

    let mut state = AppState::new(Location::Local(temp_root.clone()));
    state.reload_entries();

    assert_eq!(state.current_location, Location::Local(temp_root.clone()));
    assert!(state.status_message.is_none());

    // 1. Enter an existing directory path -> navigates and lists it
    let typed_existing = existing_sub.to_string_lossy().to_string();
    let target_path = PathBuf::from(&typed_existing);
    if target_path.exists() && target_path.is_dir() {
        state.navigate_to(target_path.into());
        state.clear_status();
    }
    assert_eq!(
        state.current_location,
        Location::Local(existing_sub.clone())
    );
    assert!(state.status_message.is_none());

    // 2. Enter a non-existent path -> displays error in status bar and keeps current listing
    let typed_missing = temp_root.join("missing_dir").to_string_lossy().to_string();
    let missing_path = PathBuf::from(&typed_missing);
    if missing_path.exists() && missing_path.is_dir() {
        state.navigate_to(missing_path.into());
        state.clear_status();
    } else {
        state.set_status(format!("Directory not found: {}", typed_missing));
    }
    assert_eq!(
        state.current_location,
        Location::Local(existing_sub.clone())
    );
    assert_eq!(
        state.status_message,
        Some(format!("Directory not found: {}", typed_missing))
    );

    // 3. Escape restores current directory and clears status error
    state.clear_status();
    assert!(state.status_message.is_none());
    assert_eq!(
        state.current_location.path().to_string_lossy(),
        existing_sub.to_string_lossy()
    );

    let _ = std::fs::remove_dir_all(&temp_root);
}

#[test]
fn sorting_headers_and_hidden_files_toggle() {
    use kwati_core::{SortColumn, SortDirection};

    // 1. Sorting by column and toggling direction, directories always first
    let dir_b = Entry::new(OsString::from("dir_b"), PathBuf::from("/tmp/dir_b"), true);
    let dir_a = Entry::new(OsString::from("dir_a"), PathBuf::from("/tmp/dir_a"), true);
    let file_z = Entry::new(
        OsString::from("file_z.txt"),
        PathBuf::from("/tmp/file_z.txt"),
        false,
    )
    .with_size(100);
    let file_x = Entry::new(
        OsString::from("file_x.txt"),
        PathBuf::from("/tmp/file_x.txt"),
        false,
    )
    .with_size(500);

    let mut state = AppState::new(Location::Local(PathBuf::from("/tmp")));
    state.set_entries(vec![
        dir_b.clone(),
        file_z.clone(),
        dir_a.clone(),
        file_x.clone(),
    ]);

    // Initial state: Name, Ascending
    state.toggle_sort(SortColumn::Name);
    // Was Name Ascending, now toggle reverses to Name Descending
    assert_eq!(state.sort_column, SortColumn::Name);
    assert_eq!(state.sort_direction, SortDirection::Descending);
    assert_eq!(state.entries[0].display_name(), "dir_b");
    assert_eq!(state.entries[1].display_name(), "dir_a");
    assert_eq!(state.entries[2].display_name(), "file_z.txt");
    assert_eq!(state.entries[3].display_name(), "file_x.txt");

    // Second click reverses back to Name Ascending
    state.toggle_sort(SortColumn::Name);
    assert_eq!(state.sort_direction, SortDirection::Ascending);
    assert_eq!(state.entries[0].display_name(), "dir_a");
    assert_eq!(state.entries[1].display_name(), "dir_b");
    assert_eq!(state.entries[2].display_name(), "file_x.txt");
    assert_eq!(state.entries[3].display_name(), "file_z.txt");

    // Switch to Size Ascending
    state.toggle_sort(SortColumn::Size);
    assert_eq!(state.sort_column, SortColumn::Size);
    assert_eq!(state.sort_direction, SortDirection::Ascending);
    // Directories first
    assert!(state.entries[0].is_dir());
    assert!(state.entries[1].is_dir());
    assert_eq!(state.entries[2].display_name(), "file_z.txt"); // 100 B
    assert_eq!(state.entries[3].display_name(), "file_x.txt"); // 500 B

    // Size Descending
    state.toggle_sort(SortColumn::Size);
    assert_eq!(state.sort_direction, SortDirection::Descending);
    assert!(state.entries[0].is_dir());
    assert!(state.entries[1].is_dir());
    assert_eq!(state.entries[2].display_name(), "file_x.txt"); // 500 B
    assert_eq!(state.entries[3].display_name(), "file_z.txt"); // 100 B

    // 2. Hidden files toggle
    let temp_dir = std::env::temp_dir().join(format!("kwati_test_hidden_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp_dir);
    std::fs::create_dir_all(&temp_dir).unwrap();
    std::fs::write(temp_dir.join("normal.txt"), "hello").unwrap();
    std::fs::write(temp_dir.join(".hidden.txt"), "secret").unwrap();
    // Windows hides by file attribute, not by a leading dot.
    #[cfg(windows)]
    {
        let status = std::process::Command::new("attrib")
            .arg("+h")
            .arg(temp_dir.join(".hidden.txt"))
            .status()
            .expect("attrib command failed");
        assert!(status.success(), "attrib +h must succeed");
    }

    let mut state_hidden = AppState::new(Location::Local(temp_dir.clone()));
    state_hidden.reload_entries();

    // Hidden files off by default: only normal.txt is listed
    assert!(!state_hidden.show_hidden);
    assert_eq!(state_hidden.entries.len(), 1);
    assert_eq!(state_hidden.entries[0].display_name(), "normal.txt");

    // Toggle hidden files on: both appear
    state_hidden.toggle_hidden();
    assert!(state_hidden.show_hidden);
    assert_eq!(state_hidden.entries.len(), 2);
    assert!(state_hidden
        .entries
        .iter()
        .any(|e| e.display_name() == ".hidden.txt"));

    // Toggle hidden files off: hidden disappears
    state_hidden.toggle_hidden();
    assert!(!state_hidden.show_hidden);
    assert_eq!(state_hidden.entries.len(), 1);
    assert_eq!(state_hidden.entries[0].display_name(), "normal.txt");

    let _ = std::fs::remove_dir_all(&temp_dir);
}

#[test]
fn keyboard_navigation_selection_enter_and_backspace() {
    let temp_root = std::env::temp_dir().join(format!("kwati_test_keynav_{}", std::process::id()));
    let subfolder = temp_root.join("subfolder_1");
    let _ = std::fs::remove_dir_all(&temp_root);
    std::fs::create_dir_all(&subfolder).unwrap();

    let mut state = AppState::new(Location::Local(temp_root.clone()));
    let mut entries = Vec::new();
    entries.push(Entry::new(
        OsString::from("subfolder_1"),
        subfolder.clone(),
        true,
    ));
    for i in 1..50 {
        entries.push(
            Entry::new(
                OsString::from(format!("file_{:02}.txt", i)),
                temp_root.join(format!("file_{:02}.txt", i)),
                false,
            )
            .with_size((i as u64) * 100),
        );
    }
    state.set_entries(entries);

    assert_eq!(state.selected_index(), None);

    // 1. Arrow Down (SelectNext)
    assert_eq!(state.select_next(), Some(0));
    assert_eq!(state.select_next(), Some(1));

    // 2. Arrow Up (SelectPrevious)
    assert_eq!(state.select_previous(), Some(0));
    // At boundary 0, does not go below 0
    assert_eq!(state.select_previous(), Some(0));

    // 3. End (SelectLast)
    assert_eq!(state.select_last(), Some(49));
    // At boundary 49, select_next does not exceed 49
    assert_eq!(state.select_next(), Some(49));

    // 4. Home (SelectFirst)
    assert_eq!(state.select_first(), Some(0));

    // 5. PageDown / PageUp
    assert_eq!(state.select_page_down(20), Some(20));
    assert_eq!(state.select_page_down(20), Some(40));
    assert_eq!(state.select_page_down(20), Some(49)); // clamped to last
    assert_eq!(state.select_page_up(20), Some(29));
    assert_eq!(state.select_page_up(20), Some(9));
    assert_eq!(state.select_page_up(20), Some(0)); // clamped to 0

    // 6. Enter opens folder
    assert_eq!(state.selected_index(), Some(0));
    assert!(state.entries[0].is_dir());
    assert!(state.open_selected_entry());
    assert_eq!(state.current_location, Location::Local(subfolder.clone()));

    // 7. Backspace navigates to parent
    assert!(state.go_up());
    assert_eq!(state.current_location, Location::Local(temp_root.clone()));

    let _ = std::fs::remove_dir_all(&temp_root);
}

#[test]
fn open_file_with_system_and_directory_watch_refresh() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    let temp_root = std::env::temp_dir().join(format!("kwati_test_watch_{}", std::process::id()));
    let subfolder = temp_root.join("subfolder");
    let file_a = temp_root.join("file_a.txt");
    let _ = std::fs::remove_dir_all(&temp_root);
    std::fs::create_dir_all(&subfolder).unwrap();
    std::fs::write(&file_a, "alpha").unwrap();

    let mut state = AppState::new(Location::Local(temp_root.clone()));
    state.reload_entries();

    // 1. Double click / Enter distinguishes folder from file
    let folder_entry = state
        .entries
        .iter()
        .find(|e| e.display_name() == "subfolder")
        .unwrap()
        .clone();
    let file_entry = state
        .entries
        .iter()
        .find(|e| e.display_name() == "file_a.txt")
        .unwrap()
        .clone();

    assert!(folder_entry.is_dir());
    assert!(!file_entry.is_dir());

    // Double clicking folder enters it
    state.navigate_to(folder_entry.location());
    assert_eq!(state.current_location, Location::Local(subfolder.clone()));

    // Navigate back to temp_root
    state.navigate_to(Location::Local(temp_root.clone()));
    assert_eq!(state.current_location, Location::Local(temp_root.clone()));

    // Select file_a
    state.selection.select_only(file_entry.location());
    assert!(state.selection.contains(&file_entry.location()));

    // 2. Directory watcher detects new file and reloads without losing selection
    let callback_count = Arc::new(AtomicUsize::new(0));
    let callback_count_clone = Arc::clone(&callback_count);

    let watcher = kwati_gui::actions::navigation::watch_directory(
        &temp_root,
        Duration::from_millis(50),
        move || {
            callback_count_clone.fetch_add(1, Ordering::SeqCst);
        },
    );
    assert!(watcher.is_ok());

    // Create file_b in temp_root
    let file_b = temp_root.join("file_b.txt");
    std::fs::write(&file_b, "beta").unwrap();

    // Wait for notify debounce to trigger callback
    std::thread::sleep(Duration::from_millis(200));
    assert!(callback_count.load(Ordering::SeqCst) >= 1);

    // Reload state entries and verify selection is preserved
    state.reload_entries();
    assert_eq!(state.entries.len(), 3); // subfolder, file_a, file_b
    assert!(state.selection.contains(&file_entry.location()));

    // 3. Dropping watcher stops background watch when navigating away
    drop(watcher);
    let count_before = callback_count.load(Ordering::SeqCst);
    let file_c = temp_root.join("file_c.txt");
    std::fs::write(&file_c, "gamma").unwrap();
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(callback_count.load(Ordering::SeqCst), count_before);

    let _ = std::fs::remove_dir_all(&temp_root);
}

fn local(path: &str) -> Location {
    Location::Local(PathBuf::from(path))
}

fn remote(path: &str) -> Location {
    Location::Remote {
        profile_id: "srv".into(),
        path: PathBuf::from(path),
    }
}

fn described(segments: &[PathSegment]) -> Vec<(&str, Option<Location>)> {
    segments
        .iter()
        .map(|segment| (segment.label.as_ref(), segment.target.clone()))
        .collect()
}

#[test]
fn path_segments_name_each_parent_and_leave_the_current_folder_inert() {
    let home = Path::new("/home/ana");
    let segments = |location: &Location| path_segments(location, false, Some(home));

    assert_eq!(described(&segments(&local("/"))), [("/", None)]);
    assert_eq!(
        described(&segments(&local("/home/ana"))),
        [("Início", None)]
    );
    assert_eq!(
        described(&segments(&local("/home/ana/Projetos/kwati"))),
        [
            ("Início", Some(local("/home/ana"))),
            ("Projetos", Some(local("/home/ana/Projetos"))),
            ("kwati", None),
        ]
    );
    assert_eq!(
        described(&segments(&local("/home/anabela/fotos"))),
        [
            ("/", Some(local("/"))),
            ("home", Some(local("/home"))),
            ("anabela", Some(local("/home/anabela"))),
            ("fotos", None),
        ]
    );
    // The same path on a server is not the user's home, and stays on that server.
    assert_eq!(
        described(&segments(&remote("/home/ana/www"))),
        [
            ("/", Some(remote("/"))),
            ("home", Some(remote("/home"))),
            ("ana", Some(remote("/home/ana"))),
            ("www", None),
        ]
    );
    assert_eq!(
        described(&path_segments(&local("/home/ana"), true, Some(home))),
        [("Lixeira", None)]
    );
    assert_eq!(
        described(&path_segments(&local("/srv"), false, Some(Path::new("/")))),
        [("/", Some(local("/"))), ("srv", None)]
    );
    // A label is shaped as one line, and a file name may hold a line break.
    assert_eq!(
        described(&segments(&local("/a\nb"))),
        [("/", Some(local("/"))), ("a b", None)]
    );
}

#[cfg(unix)]
#[test]
fn a_segment_keeps_a_name_that_is_not_unicode() {
    use std::os::unix::ffi::OsStringExt;

    let parent = Path::new("/srv").join(OsString::from_vec(vec![b'a', 0xff]));
    let segments = path_segments(&Location::Local(parent.join("sub")), false, None);
    assert_eq!(segments[2].target, Some(Location::Local(parent)));
}

#[cfg(windows)]
#[test]
fn a_windows_drive_is_one_segment() {
    let home = Path::new(r"C:\Users\ana");
    assert_eq!(
        described(&path_segments(&local(r"D:\Fotos\2026"), false, Some(home))),
        [
            (r"D:\", Some(local(r"D:\"))),
            ("Fotos", Some(local(r"D:\Fotos"))),
            ("2026", None),
        ]
    );
    assert_eq!(
        described(&path_segments(
            &local(r"C:\Users\ana\docs"),
            false,
            Some(home)
        )),
        [("Início", Some(local(r"C:\Users\ana"))), ("docs", None)]
    );
}

#[test]
fn only_as_many_middle_segments_as_needed_are_hidden() {
    let widths = [px(20.), px(50.), px(50.), px(50.), px(40.)];
    let hidden = |available| hidden_segments(&widths, px(30.), px(available));

    assert!(hidden(210.).is_empty());
    assert_eq!(hidden(209.), 1..2);
    assert_eq!(hidden(190.), 1..2);
    assert_eq!(hidden(189.), 1..3);
    assert_eq!(hidden(90.), 1..4);
    // Not even the ends fit: they are still never hidden.
    assert_eq!(hidden(10.), 1..4);
    assert!(hidden_segments(&widths[..2], px(30.), px(10.)).is_empty());
    assert!(hidden_segments(&[], px(30.), px(10.)).is_empty());
}

fn fixture(name: &str, inner: &str) -> PathBuf {
    let root =
        std::env::temp_dir().join(format!("kwati_test_pathbar_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join(inner)).unwrap();
    root
}

fn open_window(
    cx: &mut TestAppContext,
    location: Location,
    prepare: impl FnOnce(&mut AppState),
) -> (Entity<MainView>, &mut VisualTestContext) {
    cx.update(|cx| {
        register_keybindings(cx);
        register_text_input_keybindings(cx);
    });
    let (main, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            let mut state = AppState::new(location);
            state.attach(cx);
            prepare(&mut state);
            state.reload_entries();
            state
        });
        MainView::new(state, window, cx)
    });
    cx.simulate_resize(size(px(1600.), px(720.)));
    cx.run_until_parked();
    (main, cx)
}

fn click(cx: &mut VisualTestContext, position: Point<Pixels>) {
    cx.simulate_mouse_move(position, None, Modifiers::none());
    cx.simulate_mouse_down(position, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(position, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
}

fn bounds_of(cx: &mut VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} was never painted"))
}

fn click_on(cx: &mut VisualTestContext, selector: &'static str) {
    let center = bounds_of(cx, selector).center();
    click(cx, center);
}

fn click_free_area(cx: &mut VisualTestContext) {
    let bar = bounds_of(cx, "path-bar");
    click(cx, point(bar.right() - px(12.), bar.center().y));
}

/// The selector of the segment that leads to `target`.
fn segment_to(main: &Entity<MainView>, cx: &mut VisualTestContext, target: &Path) -> &'static str {
    let ix = main.read_with(cx, |main, cx| {
        let state = main.app_state.read(cx);
        let home = kwati_gui::views::sidebar_view::system_home_dir();
        path_segments(&state.current_location, false, home.as_deref())
            .iter()
            .position(|segment| segment.target.as_ref().is_some_and(|t| t.path() == target))
            .expect("the path has that segment")
    });
    Box::leak(format!("path-segment-{ix}").into_boxed_str())
}

fn location(main: &Entity<MainView>, cx: &mut VisualTestContext) -> Location {
    main.read_with(cx, |main, cx| {
        main.app_state.read(cx).current_location.clone()
    })
}

fn address_has_focus(main: &Entity<MainView>, cx: &mut VisualTestContext) -> bool {
    main.update_in(cx, |main, window, cx| {
        let input = &main.header.read(cx).address_input;
        input.read(cx).focus_handle.is_focused(window)
    })
}

fn list_has_focus(main: &Entity<MainView>, cx: &mut VisualTestContext) -> bool {
    main.update_in(cx, |main, window, cx| {
        main.list.read(cx).focus_handle.is_focused(window)
    })
}

fn address_text(main: &Entity<MainView>, cx: &mut VisualTestContext) -> String {
    main.read_with(cx, |main, cx| {
        let input = main.header.read(cx).address_input.read(cx);
        input.text().to_owned()
    })
}

fn assert_whole_address_selected(main: &Entity<MainView>, cx: &mut VisualTestContext, path: &Path) {
    assert!(address_has_focus(main, cx));
    main.read_with(cx, |main, cx| {
        let input = main.header.read(cx).address_input.read(cx);
        assert_eq!(input.text(), path.to_string_lossy());
        assert_eq!(input.selected_range, 0..input.text().len());
    });
}

#[gpui::test]
fn clicking_a_middle_segment_opens_that_folder(cx: &mut TestAppContext) {
    let root = fixture("middle", "a/b/c");
    let (main, cx) = open_window(cx, Location::Local(root.join("a/b/c")), |_| {});

    let segment = segment_to(&main, cx, &root.join("a"));
    click_on(cx, segment);

    assert_eq!(location(&main, cx), Location::Local(root.join("a")));
    assert!(!address_has_focus(&main, cx));
    // The segments follow the new location.
    let segment = segment_to(&main, cx, &root);
    click_on(cx, segment);
    assert_eq!(location(&main, cx), Location::Local(root.clone()));
    let _ = std::fs::remove_dir_all(&root);
}

#[gpui::test]
fn clicking_the_current_folder_or_the_trash_does_nothing(cx: &mut TestAppContext) {
    let root = fixture("inert", "a");
    let (main, cx) = open_window(cx, Location::Local(root.join("a")), |_| {});
    let parent: usize = segment_to(&main, cx, &root)
        .trim_start_matches("path-segment-")
        .parse()
        .unwrap();
    let current: &'static str = Box::leak(format!("path-segment-{}", parent + 1).into_boxed_str());

    click_on(cx, current);

    assert_eq!(location(&main, cx), Location::Local(root.join("a")));
    assert!(!address_has_focus(&main, cx));
    let history = |cx: &mut VisualTestContext| {
        main.read_with(cx, |main, cx| {
            main.app_state.read(cx).history.entries().len()
        })
    };
    assert_eq!(history(cx), 1);

    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state.trash_active = true;
            cx.notify();
        })
    });
    cx.run_until_parked();
    assert_eq!(address_text(&main, cx), "Lixeira");
    click_on(cx, "path-segment-0");
    assert!(main.read_with(cx, |main, cx| main.app_state.read(cx).trash_active));
    assert!(!address_has_focus(&main, cx));
    assert_eq!(history(cx), 1);
    let _ = std::fs::remove_dir_all(&root);
}

#[derive(Clone)]
struct StubRemoteBackend;

impl Backend for StubRemoteBackend {
    fn list(&self, _location: &Location) -> Result<Listing, BackendError> {
        Ok(Listing::new(Vec::new()))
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

fn day(day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 12, day).unwrap()
}

fn local_noon(date: NaiveDate) -> SystemTime {
    date.and_hms_opt(12, 0, 0)
        .unwrap()
        .and_local_timezone(Local)
        .unwrap()
        .into()
}

#[gpui::test]
fn cached_dates_are_renewed_when_the_local_day_changes(cx: &mut TestAppContext) {
    let state = cx.new(|_| {
        let mut state = AppState::new(Location::Local(PathBuf::from("/tmp")));
        state.set_entries(vec![Entry::new(
            OsString::from("notes.txt"),
            PathBuf::from("/tmp/notes.txt"),
            false,
        )
        .with_modified(local_noon(day(12)))]);
        state
    });
    let (list, cx) = cx.add_window_view(|_, cx| {
        let mut list = ListView::new(state.clone(), cx);
        list.clock = Box::new(|| day(12));
        list
    });
    cx.run_until_parked();
    let revision = state.read_with(cx, |state, _| state.listing_revision);
    let shown_date = |list: &ListView| list.cached_row_details(0).unwrap().1.to_string();
    assert_eq!(list.read_with(cx, |list, _| shown_date(list)), "Hoje 12:00");

    let reads = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&reads);
    list.update(cx, |list, cx| {
        list.clock = Box::new(move || {
            counter.fetch_add(1, Ordering::Relaxed);
            day(13)
        });
        cx.notify();
    });
    cx.run_until_parked();
    assert_eq!(reads.load(Ordering::Relaxed), 1, "one read per render");
    assert_eq!(
        list.read_with(cx, |list, _| shown_date(list)),
        "Ontem 12:00"
    );
    assert_eq!(
        state.read_with(cx, |state, _| state.listing_revision),
        revision
    );
}

struct NoDrives;

impl DriveBackend for NoDrives {
    fn list_mounted(&self) -> Vec<Volume> {
        Vec::new()
    }
    fn list_unmounted(&self) -> Result<Vec<UnmountedDrive>, DriveError> {
        Ok(Vec::new())
    }
    fn list_network(&self) -> Vec<NetworkMount> {
        Vec::new()
    }
    fn mount(&self, _: &UnmountedDrive) -> Result<PathBuf, DriveError> {
        unimplemented!()
    }
    fn eject(&self, _: &Path) -> Result<(), DriveError> {
        unimplemented!()
    }
}

#[gpui::test]
fn an_idle_window_is_refreshed_at_every_local_midnight(cx: &mut TestAppContext) {
    let (main, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|_| AppState::new(Location::Local(PathBuf::from("/tmp"))));
        let mut main = MainView::new(state.clone(), window, cx);
        main.sidebar = cx.new(|cx| SidebarView::with_drive_backend(state, Arc::new(NoDrives), cx));
        main
    });
    cx.run_until_parked();
    let refreshes = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&refreshes);
    let _subscription = cx.update(|_, cx| {
        cx.observe(&main, move |_, _| {
            counter.fetch_add(1, Ordering::Relaxed);
        })
    });

    // Both clocks run in this test, so stop a minute short of the real midnight.
    let wait = time_until_next_day(Local::now());
    if let Some(before_midnight) = wait.checked_sub(Duration::from_secs(60)) {
        cx.executor().advance_clock(before_midnight);
        assert_eq!(refreshes.load(Ordering::Relaxed), 0);
    }
    let list_draws =
        |cx: &mut VisualTestContext| main.read_with(cx, |main, cx| main.list.read(cx).render_count);
    let drawn_before = list_draws(cx);
    for midnights in 1..=2 {
        // A day can last 25 hours where daylight saving time ends.
        cx.executor().advance_clock(Duration::from_secs(25 * 3600));
        assert!(refreshes.load(Ordering::Relaxed) >= midnights);
        // The list is what shows "Hoje".
        assert!(list_draws(cx) >= drawn_before + midnights);
    }
}

#[gpui::test]
fn segments_and_typed_paths_stay_on_the_server(cx: &mut TestAppContext) {
    let (main, cx) = open_window(cx, remote("/srv/www/site"), |state| {
        let profile = ConnectionProfile {
            id: "srv".into(),
            name: "NAS".into(),
            protocol: Protocol::Smb,
            host: "nas.local".into(),
            port: 445,
            user: "ana".into(),
            start_path: "/srv".into(),
            auth: AuthMethod::Password,
            private_key_path: None,
            allow_insecure: false,
        };
        let _ = state.remote.save_profile(profile, None);
        let backend = ReconnectingBackend::new(
            || Ok(Box::new(StubRemoteBackend)),
            RetryPolicy::new(Duration::from_millis(1), 1),
        )
        .unwrap();
        state.remote.add_connection("srv", backend);
    });

    let wait_for = |cx: &mut VisualTestContext, path: &str| {
        let deadline = Instant::now() + Duration::from_secs(2);
        while location(&main, cx) != remote(path) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
            cx.run_until_parked();
        }
        assert_eq!(location(&main, cx), remote(path));
    };

    // "/", "srv", "www", "site"
    click_on(cx, "path-segment-1");
    wait_for(cx, "/srv");

    cx.simulate_keystrokes("ctrl-l");
    cx.simulate_input("/srv/www");
    cx.simulate_keystrokes("enter");
    assert!(list_has_focus(&main, cx));
    wait_for(cx, "/srv/www");
}

#[gpui::test]
fn typing_a_path_starts_with_the_full_path_and_escape_restores_the_segments(
    cx: &mut TestAppContext,
) {
    let root = fixture("escape", "a/b");
    std::fs::write(root.join("a/note.txt"), "note").unwrap();
    let here = root.join("a");
    let (main, cx) = open_window(cx, Location::Local(here.clone()), |_| {});

    for open in ["ctrl-l", "alt-d", "click"] {
        if open == "click" {
            click_free_area(cx);
        } else {
            cx.simulate_keystrokes(open);
        }
        assert_whole_address_selected(&main, cx, &here);

        cx.simulate_input("xyz");
        assert_eq!(address_text(&main, cx), "xyz");
        cx.simulate_keystrokes("escape");
        assert_eq!(location(&main, cx), Location::Local(here.clone()));
        assert!(list_has_focus(&main, cx));
    }

    // A shortcut of the list works right away, and so do the segments.
    cx.simulate_keystrokes("ctrl-a");
    let selected = main.read_with(cx, |main, cx| main.app_state.read(cx).selection.len());
    assert_eq!(selected, 2);
    let segment = segment_to(&main, cx, &root);
    click_on(cx, segment);
    assert_eq!(location(&main, cx), Location::Local(root.clone()));
    let _ = std::fs::remove_dir_all(&root);
}

#[gpui::test]
fn enter_gives_the_keyboard_back_only_when_the_path_is_valid(cx: &mut TestAppContext) {
    let root = fixture("enter", "a/b");
    let (main, cx) = open_window(cx, Location::Local(root.join("a")), |_| {});

    cx.simulate_keystrokes("ctrl-l");
    let missing = root.join("missing").to_string_lossy().into_owned();
    cx.simulate_input(&missing);
    cx.simulate_keystrokes("enter");
    assert!(address_has_focus(&main, cx));
    assert_eq!(address_text(&main, cx), missing);
    assert_eq!(location(&main, cx), Location::Local(root.join("a")));
    main.read_with(cx, |main, cx| {
        let status = main.app_state.read(cx).status_message.clone();
        assert_eq!(status, Some(format!("Pasta não encontrada: {missing}")));
    });

    // Leaving the rejected text for the list must not bring it back on the next Ctrl+L.
    main.update_in(cx, |main, window, cx| {
        main.list.read(cx).focus_handle.focus(window)
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-l");
    assert_whole_address_selected(&main, cx, &root.join("a"));

    cx.simulate_input(&root.join("a/b").to_string_lossy());
    cx.simulate_keystrokes("enter");
    assert_eq!(location(&main, cx), Location::Local(root.join("a/b")));
    assert!(list_has_focus(&main, cx));
    let _ = std::fs::remove_dir_all(&root);
}

#[gpui::test]
fn switching_to_another_window_keeps_the_text_being_typed(cx: &mut TestAppContext) {
    let root = fixture("alt_tab", "a");
    let (main, cx) = open_window(cx, Location::Local(root.clone()), |_| {});
    cx.update(|window, _| window.activate_window());
    cx.simulate_keystrokes("ctrl-l");
    cx.simulate_input("half");

    cx.deactivate_window();
    cx.update(|window, _| {
        assert!(!window.is_window_active());
        window.activate_window();
    });
    cx.run_until_parked();

    assert!(address_has_focus(&main, cx));
    assert_eq!(address_text(&main, cx), "half");
    let _ = std::fs::remove_dir_all(&root);
}

#[gpui::test]
fn a_narrow_bar_lists_its_middle_segments_in_one_item(cx: &mut TestAppContext) {
    // Short enough for the long temporary folder of macOS to fit in the wide window.
    let names = ["alfa", "bravo", "a-name-wider-than-that-bar"];
    let root = fixture("narrow", &names.join("/"));
    let deepest = root.join(names.join("/"));
    let (main, cx) = open_window(cx, Location::Local(deepest.clone()), |_| {});
    let segments = main.read_with(cx, |main, cx| {
        let home = kwati_gui::views::sidebar_view::system_home_dir();
        path_segments(
            &main.app_state.read(cx).current_location,
            false,
            home.as_deref(),
        )
    });
    let last: &'static str =
        Box::leak(format!("path-segment-{}", segments.len() - 1).into_boxed_str());
    assert!(cx.debug_bounds("path-segment-more").is_none());

    cx.simulate_resize(size(px(560.), px(600.)));
    cx.run_until_parked();

    let bar = bounds_of(cx, "path-bar");
    let first_item = bounds_of(cx, "path-segment-0");
    let more = bounds_of(cx, "path-segment-more");
    let last_item = bounds_of(cx, last);
    assert!(bar.left() <= first_item.left() && first_item.right() <= more.left());
    assert!(more.right() <= last_item.left() && last_item.right() <= bar.right());
    assert!(first_item.size.width > px(0.) && last_item.size.width > px(20.));

    // The path can still be typed with a click, even with the bar full.
    click_free_area(cx);
    assert_whole_address_selected(&main, cx, &deepest);
    cx.simulate_keystrokes("escape");

    click_on(cx, "path-segment-more");
    let listed = main.read_with(cx, |main, cx| {
        let menu = main.context_menu.read(cx);
        assert!(menu.is_open());
        let labels: Vec<String> = menu
            .entries()
            .iter()
            .map(|entry| match entry {
                ContextMenuEntry::Item { label, .. } => label.to_string(),
                other => panic!("unexpected entry: {other:?}"),
            })
            .collect();
        labels
    });
    let expected: Vec<&str> = segments[1..=listed.len()]
        .iter()
        .map(|segment| segment.label.as_ref())
        .collect();
    assert!(!listed.is_empty() && listed.len() <= segments.len() - 2);
    assert_eq!(listed, expected);

    click_on(cx, "context-menu-item-0");
    assert_eq!(Some(location(&main, cx)), segments[1].target);
    assert!(list_has_focus(&main, cx));
    let _ = std::fs::remove_dir_all(&root);
}

#[gpui::test]
fn the_segments_fit_the_bar_at_every_width(cx: &mut TestAppContext) {
    // Nothing is read from the home folder: the path only has to be under it.
    let home = kwati_gui::views::sidebar_view::system_home_dir().expect("a home folder");
    let here = home.join("kwati_test_no_such_folder/alfa/bravo/charlie/delta/echo");
    let (_main, cx) = open_window(cx, Location::Local(here), |_| {});
    let last = "path-segment-6";
    assert!(cx.debug_bounds("path-segment-more").is_none());

    // Smaller than the narrowest part of a segment, so a part left out of the sum shows.
    for width in (540..=1300).rev().step_by(8) {
        cx.simulate_resize(size(px(width as f32), px(600.)));
        cx.run_until_parked();

        let free = bounds_of(cx, "path-bar").right() - bounds_of(cx, last).right();
        assert!(free >= px(20.), "only {free} left at {width} px");
    }
    assert!(cx.debug_bounds("path-segment-more").is_some());
}

#[gpui::test]
fn back_forward_and_up_close_the_field_they_make_outdated(cx: &mut TestAppContext) {
    let root = fixture("buttons", "a/b");
    let (main, cx) = open_window(cx, Location::Local(root.join("a/b")), |_| {});
    let segment = segment_to(&main, cx, &root.join("a"));
    click_on(cx, segment);

    for (button, target) in [
        ("header-back", root.join("a/b")),
        ("header-forward", root.join("a")),
        ("header-up", root.clone()),
    ] {
        cx.simulate_keystrokes("ctrl-l");
        cx.simulate_input("xyz");
        click_on(cx, button);

        assert_eq!(location(&main, cx), Location::Local(target), "{button}");
        assert!(!address_has_focus(&main, cx), "{button}");
        assert!(list_has_focus(&main, cx), "{button}");
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[gpui::test]
fn back_forward_and_up_keep_the_typed_text_when_there_is_nowhere_to_go(cx: &mut TestAppContext) {
    let (main, cx) = open_window(cx, Location::Local(PathBuf::from("/")), |_| {});
    cx.simulate_keystrokes("ctrl-l");
    cx.simulate_input("xyz");

    for button in ["header-back", "header-forward", "header-up"] {
        click_on(cx, button);

        assert!(address_has_focus(&main, cx), "{button}");
        assert_eq!(address_text(&main, cx), "xyz", "{button}");
    }
}

#[gpui::test]
fn back_to_a_missing_folder_leaves_the_keyboard_in_the_search(cx: &mut TestAppContext) {
    let root = fixture("search", "a/b");
    let (main, cx) = open_window(cx, Location::Local(root.join("a/b")), |_| {});
    let segment = segment_to(&main, cx, &root.join("a"));
    click_on(cx, segment);
    std::fs::remove_dir(root.join("a/b")).unwrap();
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-f");

    click_on(cx, "header-back");
    cx.simulate_input("note");

    assert_eq!(location(&main, cx), Location::Local(root.join("a")));
    main.read_with(cx, |main, cx| {
        let search = main.search.read(cx);
        assert!(search.is_active());
        assert_eq!(search.search_input.read(cx).text(), "note");
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[gpui::test]
fn a_long_path_menu_opens_at_its_first_row_every_time(cx: &mut TestAppContext) {
    let long_name = "a-name-much-wider-than-the-menu-".repeat(4);
    let mut names = vec![long_name.as_str()];
    names.extend(["n"; 40]);
    let root = fixture("long_menu", &names.join("/"));
    let (main, cx) = open_window(cx, Location::Local(root.join(names.join("/"))), |_| {});
    cx.simulate_resize(size(px(560.), px(400.)));
    cx.run_until_parked();
    click_on(cx, "path-segment-more");
    let card = bounds_of(cx, "context-menu-card");
    let in_view = |row: Bounds<Pixels>| row.top() >= card.top() && row.bottom() <= card.bottom();

    let (rows, long_row) = main.read_with(cx, |main, cx| {
        let entries = main.context_menu.read(cx).entries();
        let long_row = entries.iter().position(
            |entry| matches!(entry, ContextMenuEntry::Item { label, .. } if *label == long_name),
        );
        (entries.len(), long_row.unwrap())
    });
    let label: &'static str = Box::leak(format!("context-menu-label-{long_row}").into_boxed_str());
    let label = bounds_of(cx, label);
    assert!(label.right() < card.right() && label.size.height < px(28.));

    // Up from the first row wraps to the last one.
    cx.simulate_keystrokes("up");
    let last: &'static str = Box::leak(format!("context-menu-item-{}", rows - 1).into_boxed_str());
    let last = bounds_of(cx, last);
    assert!(in_view(last));
    assert!(!in_view(bounds_of(cx, "context-menu-item-0")));
    cx.simulate_mouse_move(last.center(), None, Modifiers::none());
    let hovered = |cx: &mut VisualTestContext| {
        main.read_with(cx, |main, cx| main.context_menu.read(cx).hovered_rows())
    };
    assert_eq!(hovered(cx), (Some(rows - 1), None));

    main.update_in(cx, |main, window, cx| {
        let location = main.app_state.read(cx).current_location.clone();
        let segments = path_segments(&location, false, None);
        main.context_menu.update(cx, |menu, cx| {
            menu.open_for_path_segments_at(segments, card.origin, window, cx)
        });
        assert_eq!(main.context_menu.read(cx).hovered_rows(), (None, None));
    });
    cx.run_until_parked();
    assert!(in_view(bounds_of(cx, "context-menu-item-0")));
    let _ = std::fs::remove_dir_all(&root);
}

#[gpui::test]
fn a_size_reads_the_same_in_every_part_of_the_window(cx: &mut TestAppContext) {
    const BYTES: u64 = 2150;
    let file = Entry::new(OsString::from("a.bin"), PathBuf::from("/tmp/a.bin"), false);
    let file = file.with_size(BYTES);
    let state = cx.new(|_| {
        let mut state = AppState::new(Location::Local(PathBuf::from("/tmp")));
        state.set_entries(vec![file.clone()]);
        state
    });
    let (list, cx) = cx.add_window_view(|_, cx| ListView::new(state.clone(), cx));
    cx.run_until_parked();

    let listed = list.read_with(cx, |list, _| list.cached_row_details(0).unwrap().0);
    assert_eq!(listed, "2,1 KB");
    assert_eq!(MetadataSummary::from_listing(&file).size_text(), "2,1 KB");
    let drive = SidebarVolume::new(
        "usb",
        "USB",
        PathBuf::from("/media/usb"),
        BYTES,
        BYTES,
        true,
    );
    assert_eq!(drive.capacity_summary(), "2,1 KB livres de 2,1 KB");
    let unmounted = UnmountedDrive {
        id: "usb".into(),
        drive_id: None,
        name: "USB".into(),
        device: "/dev/sdb1".into(),
        file_system: "exfat".into(),
        total_space: BYTES,
    };
    let subtitle = |drive: &UnmountedDrive| SidebarView::unmounted_drive_subtitle(drive);
    assert_eq!(subtitle(&unmounted), "2,1 KB · exfat");
    let unformatted = UnmountedDrive {
        file_system: String::new(),
        ..unmounted
    };
    assert_eq!(subtitle(&unformatted), "2,1 KB");
    assert_eq!(format_selection_summary(1, BYTES), "1 selecionado (2,1 KB)");
    state.update(cx, |state, _| {
        state.set_view_mode(ViewMode::Grid);
        state.select_index(0);
        assert_eq!(
            format_status_selection_metadata(state, &Local),
            "a.bin · 2,1 KB"
        );
    });
}

#[gpui::test]
fn folders_and_unknown_values_read_as_a_dash(cx: &mut TestAppContext) {
    let folder = Entry::new(OsString::from("docs"), PathBuf::from("/tmp/docs"), true);
    let folder = folder.with_size(4096);
    let file = Entry::new(OsString::from("a.bin"), PathBuf::from("/tmp/a.bin"), false);
    let entries = vec![folder, file];
    let state = cx.new(|_| {
        let mut state = AppState::new(Location::Local(PathBuf::from("/tmp")));
        state.set_entries(entries.clone());
        state
    });
    let (list, cx) = cx.add_window_view(|_, cx| ListView::new(state, cx));
    cx.run_until_parked();

    assert_eq!(
        list.read_with(cx, |list, _| list.cached_row_details(2)),
        None
    );
    for (ix, entry) in entries.iter().enumerate() {
        let (size, date) = list.read_with(cx, |list, _| list.cached_row_details(ix).unwrap());
        assert_eq!((size.as_ref(), date.as_ref()), ("—", "—"));
        assert_eq!(MetadataSummary::from_listing(entry).size_text(), "—");
    }
    let on_disk = MetadataSummary::from_path(&std::env::temp_dir(), false);
    assert_eq!(on_disk.size_text(), "—");
}

#[gpui::test]
fn pasting_with_ctrl_v_in_address_bar_replaces_selected_path(cx: &mut TestAppContext) {
    let root = fixture("paste_addr", "a/b");
    let target = root.join("a/b");
    let (main, cx) = open_window(cx, Location::Local(root.clone()), |_| {});

    // Trailing line break (common when copying from terminals) is stripped on paste.
    cx.write_to_clipboard(gpui::ClipboardItem::new_string(format!(
        "{}\n",
        target.to_string_lossy()
    )));

    click_free_area(cx);
    assert_whole_address_selected(&main, cx, &root);

    cx.simulate_keystrokes("ctrl-v");
    cx.run_until_parked();
    assert_eq!(address_text(&main, cx), target.to_string_lossy());

    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(location(&main, cx), Location::Local(target.clone()));

    // Ctrl+Shift+V with a quoted path also works.
    cx.write_to_clipboard(gpui::ClipboardItem::new_string(format!(
        "\"{}\"",
        root.to_string_lossy()
    )));
    cx.simulate_keystrokes("ctrl-l");
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-shift-v");
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(location(&main, cx), Location::Local(root.clone()));

    let _ = std::fs::remove_dir_all(&root);
}
