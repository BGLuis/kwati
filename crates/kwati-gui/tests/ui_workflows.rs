//! Drives the real window the way a user does (open, edit, delete) and holds every interaction
//! to a response-time budget, so a regression that blocks the UI thread fails here.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use kwati_core::{Location, ViewMode};
use kwati_gui::actions::register_keybindings;
use kwati_gui::components::register_text_input_keybindings;
use kwati_gui::state::AppState;
use kwati_gui::views::{DialogKind, MainView};

/// What a user may wait for one keystroke to be handled and drawn. A debug build takes about
/// 40-100 ms per interaction on a developer machine, most of it fixed per-frame layout cost.
const INTERACTION_BUDGET: Duration = Duration::from_millis(250);
const LARGE_DIRECTORY_ENTRIES: usize = 3_000;

type Opened = Arc<Mutex<Vec<PathBuf>>>;

struct Fixture {
    root: PathBuf,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let root =
            std::env::temp_dir().join(format!("kwati_test_ui_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("docs")).unwrap();
        fs::write(root.join("docs").join("inside.txt"), "inside").unwrap();
        fs::write(root.join("notes.txt"), "notes").unwrap();
        fs::write(root.join("other.txt"), "other").unwrap();
        Self { root }
    }

    fn with_files(name: &str, count: usize) -> Self {
        let fixture = Self::new(name);
        for i in 0..count {
            fs::write(fixture.root.join(format!("file_{i:05}.txt")), "x").unwrap();
        }
        fixture
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn open_window<'a>(
    cx: &'a mut TestAppContext,
    dir: &Path,
    opener: impl Fn(&Path) -> io::Result<()> + Send + Sync + 'static,
) -> (Entity<MainView>, &'a mut VisualTestContext) {
    cx.update(|cx| {
        register_keybindings(cx);
        register_text_input_keybindings(cx);
    });
    add_explorer_window(cx, dir, opener)
}

fn add_explorer_window<'a>(
    cx: &'a mut TestAppContext,
    dir: &Path,
    opener: impl Fn(&Path) -> io::Result<()> + Send + Sync + 'static,
) -> (Entity<MainView>, &'a mut VisualTestContext) {
    let location = Location::Local(dir.to_path_buf());
    let opener = Arc::new(opener);
    let (main, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            let mut state = AppState::new(location);
            state.attach(cx);
            state.set_local_opener_for_test(opener);
            state.reload_entries();
            state
        });
        MainView::new(state, window, cx)
    });
    cx.run_until_parked();
    (main, cx)
}

fn recording_opener() -> (
    Opened,
    impl Fn(&Path) -> io::Result<()> + Send + Sync + 'static,
) {
    let opened = Opened::default();
    let sink = Arc::clone(&opened);
    (opened, move |path: &Path| {
        sink.lock().unwrap().push(path.to_path_buf());
        Ok(())
    })
}

fn select(main: &Entity<MainView>, cx: &mut VisualTestContext, name: &str) {
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, _| {
            let index = state
                .entries
                .iter()
                .position(|entry| entry.name() == name)
                .unwrap_or_else(|| panic!("{name} is not listed"));
            state.select_index(index);
        })
    });
}

fn listed_size(main: &Entity<MainView>, cx: &mut VisualTestContext, name: &str) -> Option<u64> {
    main.read_with(cx, |main, cx| {
        main.app_state
            .read(cx)
            .entries
            .iter()
            .find(|entry| entry.name() == name)
            .and_then(|entry| entry.size())
    })
}

fn is_listed(main: &Entity<MainView>, cx: &mut VisualTestContext, name: &str) -> bool {
    main.read_with(cx, |main, cx| {
        main.app_state
            .read(cx)
            .entries
            .iter()
            .any(|entry| entry.name() == name)
    })
}

fn current_location(main: &Entity<MainView>, cx: &mut VisualTestContext) -> Location {
    main.read_with(cx, |main, cx| {
        main.app_state.read(cx).current_location.clone()
    })
}

fn status(main: &Entity<MainView>, cx: &mut VisualTestContext) -> String {
    main.read_with(cx, |main, cx| {
        main.app_state
            .read(cx)
            .status_message
            .clone()
            .unwrap_or_default()
    })
}

fn dialog(main: &Entity<MainView>, cx: &mut VisualTestContext) -> DialogKind {
    main.read_with(cx, |main, cx| main.dialogs.read(cx).current_dialog.clone())
}

#[gpui::test]
fn enter_opens_the_selected_file_in_its_application(cx: &mut TestAppContext) {
    let fixture = Fixture::new("open_file");
    let (opened, opener) = recording_opener();
    let (main, cx) = open_window(cx, &fixture.root, opener);
    select(&main, cx, "notes.txt");

    cx.simulate_keystrokes("enter");

    assert_eq!(*opened.lock().unwrap(), [fixture.root.join("notes.txt")]);
    assert_eq!(
        current_location(&main, cx),
        Location::Local(fixture.root.clone())
    );
    assert_eq!(status(&main, cx), "");
}

#[gpui::test]
fn a_file_that_cannot_be_opened_is_reported_in_the_status_bar(cx: &mut TestAppContext) {
    let fixture = Fixture::new("open_refused");
    let (main, cx) = open_window(cx, &fixture.root, |_: &Path| {
        Err(io::Error::new(io::ErrorKind::NotFound, "no application"))
    });
    select(&main, cx, "notes.txt");

    cx.simulate_keystrokes("enter");

    let message = status(&main, cx);
    assert!(
        message.starts_with("Não foi possível abrir"),
        "status was {message:?}"
    );
    assert!(message.contains("notes.txt"), "status was {message:?}");
}

#[gpui::test]
fn enter_on_a_folder_enters_it_and_backspace_comes_back(cx: &mut TestAppContext) {
    let fixture = Fixture::new("open_folder");
    let (opened, opener) = recording_opener();
    let (main, cx) = open_window(cx, &fixture.root, opener);
    select(&main, cx, "docs");

    cx.simulate_keystrokes("enter");
    assert_eq!(
        current_location(&main, cx),
        Location::Local(fixture.root.join("docs"))
    );
    assert!(is_listed(&main, cx, "inside.txt"));
    assert!(
        opened.lock().unwrap().is_empty(),
        "a folder is not handed to an app"
    );

    cx.simulate_keystrokes("backspace");
    assert_eq!(
        current_location(&main, cx),
        Location::Local(fixture.root.clone())
    );
}

#[gpui::test]
fn an_edit_saved_by_another_app_shows_after_refresh(cx: &mut TestAppContext) {
    let fixture = Fixture::new("edit_refresh");
    let (_, opener) = recording_opener();
    let (main, cx) = open_window(cx, &fixture.root, opener);
    assert_eq!(listed_size(&main, cx, "notes.txt"), Some(5));

    fs::write(fixture.root.join("notes.txt"), "notes, now edited").unwrap();
    cx.simulate_keystrokes("f5");

    assert_eq!(listed_size(&main, cx, "notes.txt"), Some(17));
}

#[gpui::test]
fn confirming_permanent_deletion_removes_the_file_and_its_row(cx: &mut TestAppContext) {
    let fixture = Fixture::new("delete");
    let (_, opener) = recording_opener();
    let (main, cx) = open_window(cx, &fixture.root, opener);
    let target = fixture.root.join("notes.txt");

    // The prompt the window shows when the volume has no trash; its button is the only way
    // to confirm, so this calls the button's handler.
    main.update(cx, |main, cx| {
        main.dialogs.update(cx, |dialogs, cx| {
            dialogs.open_confirm_delete(vec![Location::Local(target.clone())], cx)
        })
    });
    assert!(matches!(
        dialog(&main, cx),
        DialogKind::ConfirmDelete { .. }
    ));
    main.update(cx, |main, cx| {
        main.dialogs
            .update(cx, |dialogs, cx| dialogs.confirm_permanent_delete(cx))
    });
    cx.run_until_parked();

    assert_eq!(dialog(&main, cx), DialogKind::None);
    assert!(!target.exists());
    assert!(!is_listed(&main, cx, "notes.txt"));
    assert!(is_listed(&main, cx, "other.txt"));
}

/// Runs `keystrokes` and returns how long the window took to handle them and draw the frame.
fn timed(cx: &mut VisualTestContext, keystrokes: &str) -> Duration {
    let start = Instant::now();
    cx.simulate_keystrokes(keystrokes);
    start.elapsed()
}

#[gpui::test]
fn a_large_directory_answers_every_interaction_within_budget(cx: &mut TestAppContext) {
    let fixture = Fixture::with_files("responsiveness", LARGE_DIRECTORY_ENTRIES);
    let (opened, opener) = recording_opener();
    let (main, cx) = open_window(cx, &fixture.root, opener);
    assert_eq!(
        main.read_with(cx, |main, cx| main.app_state.read(cx).entries.len()),
        LARGE_DIRECTORY_ENTRIES + 3
    );
    select(&main, cx, "notes.txt");

    let mut timings: Vec<(&str, Duration)> = Vec::new();
    for _ in 0..20 {
        timings.push(("down", timed(cx, "down")));
    }
    for _ in 0..5 {
        timings.push(("up", timed(cx, "up")));
    }
    timings.push(("end", timed(cx, "end")));
    let last = main.read_with(cx, |main, cx| main.app_state.read(cx).selected_index());
    assert_eq!(
        last,
        Some(LARGE_DIRECTORY_ENTRIES + 2),
        "keys must reach the list"
    );
    timings.push(("home", timed(cx, "home")));
    timings.push(("pagedown", timed(cx, "pagedown")));
    timings.push(("ctrl-a", timed(cx, "ctrl-a")));
    timings.push(("escape", timed(cx, "escape")));
    timings.push(("ctrl-2 (grid)", timed(cx, "ctrl-2")));
    timings.push(("down (grid)", timed(cx, "down")));
    timings.push(("ctrl-3 (compact)", timed(cx, "ctrl-3")));
    timings.push(("ctrl-1 (details)", timed(cx, "ctrl-1")));
    main.read_with(cx, |main, cx| {
        assert_eq!(main.app_state.read(cx).view_mode, ViewMode::Details);
    });

    select(&main, cx, "notes.txt");
    timings.push(("f2 (inline rename)", timed(cx, "f2")));
    assert_eq!(dialog(&main, cx), DialogKind::None);
    assert!(main.read_with(cx, |main, cx| main.list.read(cx).is_renaming()));
    timings.push(("escape (cancel rename)", timed(cx, "escape")));
    assert!(!main.read_with(cx, |main, cx| main.list.read(cx).is_renaming()));
    assert_eq!(dialog(&main, cx), DialogKind::None);

    timings.push(("enter (open file)", timed(cx, "enter")));
    assert_eq!(opened.lock().unwrap().len(), 1);

    let slow: Vec<_> = timings
        .iter()
        .filter(|(_, took)| *took > INTERACTION_BUDGET)
        .collect();
    assert!(
        slow.is_empty(),
        "interactions over {INTERACTION_BUDGET:?} in a {LARGE_DIRECTORY_ENTRIES}-entry folder: {slow:?}"
    );
}

/// Median time to move the selection one row in a window showing `dir`, after a warm-up.
fn median_step(cx: &mut TestAppContext, dir: &Path) -> Duration {
    let (_, opener) = recording_opener();
    let (main, cx) = add_explorer_window(cx, dir, opener);
    select(&main, cx, "notes.txt");
    cx.simulate_keystrokes("down down down");

    let mut steps: Vec<Duration> = (0..15).map(|_| timed(cx, "down")).collect();
    steps.sort();
    steps[steps.len() / 2]
}

#[gpui::test]
fn moving_the_selection_costs_no_more_in_a_huge_directory(cx: &mut TestAppContext) {
    // Render work must stay O(visible rows). Both medians are about equal today; one `stat`
    // per entry per frame roughly doubles the huge folder's step on a local SSD.
    let small = Fixture::with_files("scaling_small", 50);
    let huge = Fixture::with_files("scaling_huge", 20_000);
    cx.update(|cx| {
        register_keybindings(cx);
        register_text_input_keybindings(cx);
    });

    let small_step = median_step(cx, &small.root);
    let huge_step = median_step(cx, &huge.root);

    assert!(
        huge_step <= small_step * 3 / 2,
        "one step takes {huge_step:?} with 20,000 entries but {small_step:?} with 50"
    );
}
