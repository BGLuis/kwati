//! Drives the real window the way a user does (open, edit, delete) and holds every interaction
//! to a response-time budget, so a regression that blocks the UI thread fails here.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use kwati_core::{Entry, Location, MotionPreference, ViewMode};
use kwati_gui::actions::register_keybindings;
use kwati_gui::components::register_text_input_keybindings;
use kwati_gui::state::{AppState, PreparedListing};
use kwati_gui::views::dialogs::DialogsView;
use kwati_gui::views::list_view::ListView;
use kwati_gui::views::{DialogKind, MainView};

/// What a user may wait for one keystroke to be handled and drawn. A debug build takes about
/// 40-100 ms per interaction on a developer machine, most of it fixed per-frame layout cost,
/// and about 200 ms for the first switch to the grid, which draws two frames.
const INTERACTION_BUDGET: Duration = Duration::from_millis(250);
/// Wall-clock time includes what the system gives to other processes, so one slow reading
/// says nothing. A regression that repeats is slow in every round; a cost paid once per process
/// shows only in the first one and is not caught here.
const TIMING_ROUNDS: usize = 3;
const LARGE_DIRECTORY_ENTRIES: usize = 3_000;
/// Listed right after the `docs` folder, so there are rows below it to move to.
const FIRST_FILE: &str = "file_00000.txt";
const FIRST_FILE_ROW: usize = 1;

type Opened = Arc<Mutex<Vec<PathBuf>>>;
type Timings = Vec<(&'static str, Duration)>;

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

fn selected_row(main: &Entity<MainView>, cx: &mut VisualTestContext) -> Option<usize> {
    main.read_with(cx, |main, cx| main.app_state.read(cx).selected_index())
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

/// Times a fixed sequence of interactions in a new window showing `dir`, so the caches that
/// make a repeated interaction cheaper start empty.
fn time_interactions(cx: &mut TestAppContext, dir: &Path) -> Timings {
    let (opened, opener) = recording_opener();
    let (main, cx) = add_explorer_window(cx, dir, opener);
    assert_eq!(
        main.read_with(cx, |main, cx| main.app_state.read(cx).entries.len()),
        LARGE_DIRECTORY_ENTRIES + 3
    );
    select(&main, cx, FIRST_FILE);

    let mut timings = Timings::new();
    for _ in 0..20 {
        timings.push(("down", timed(cx, "down")));
    }
    for _ in 0..5 {
        timings.push(("up", timed(cx, "up")));
    }
    assert_eq!(selected_row(&main, cx), Some(FIRST_FILE_ROW + 20 - 5));
    timings.push(("end", timed(cx, "end")));
    assert_eq!(
        selected_row(&main, cx),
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

    timings
}

/// Fails when an interaction went over the budget in every round.
fn assert_within_budget(rounds: &[Timings]) {
    let (first, others) = rounds.split_first().expect("at least one round");
    let slow: Vec<_> = first
        .iter()
        .enumerate()
        .map(|(ix, &(name, took))| {
            let fastest = others
                .iter()
                .map(|round| round[ix].1)
                .fold(took, Duration::min);
            (name, fastest)
        })
        .filter(|(_, fastest)| *fastest > INTERACTION_BUDGET)
        .collect();
    assert!(
        slow.is_empty(),
        "interactions over {INTERACTION_BUDGET:?} in every round in a {LARGE_DIRECTORY_ENTRIES}-entry folder: {slow:?}"
    );
}

#[gpui::test]
fn a_large_directory_answers_every_interaction_within_budget(cx: &mut TestAppContext) {
    let fixture = Fixture::with_files("responsiveness", LARGE_DIRECTORY_ENTRIES);
    cx.update(|cx| {
        register_keybindings(cx);
        register_text_input_keybindings(cx);
    });

    let rounds: Vec<Timings> = (0..TIMING_ROUNDS)
        .map(|_| time_interactions(cx, &fixture.root))
        .collect();

    assert_within_budget(&rounds);
}

const FAST: Duration = Duration::from_millis(50);
const SLOW: Duration = Duration::from_millis(251);

#[test]
fn one_slow_round_is_ignored() {
    assert_within_budget(&[
        vec![("down", SLOW), ("ctrl-2 (grid)", FAST)],
        vec![("down", FAST), ("ctrl-2 (grid)", SLOW)],
        vec![("down", FAST), ("ctrl-2 (grid)", FAST)],
    ]);
}

#[test]
#[should_panic(expected = "[(\"ctrl-2 (grid)\", 251ms)]")]
fn an_interaction_slow_in_every_round_fails() {
    assert_within_budget(&[
        vec![("down", SLOW), ("ctrl-2 (grid)", SLOW)],
        vec![("down", FAST), ("ctrl-2 (grid)", SLOW)],
        vec![("down", FAST), ("ctrl-2 (grid)", SLOW)],
    ]);
}

/// A window showing `dir` that already drew a few steps of the selection.
fn warmed_up_window<'a>(
    cx: &'a mut TestAppContext,
    dir: &Path,
) -> (Entity<MainView>, &'a mut VisualTestContext) {
    let (_, opener) = recording_opener();
    let (main, cx) = add_explorer_window(cx, dir, opener);
    select(&main, cx, FIRST_FILE);
    cx.simulate_keystrokes("down down down");
    (main, cx)
}

/// The shortest of 15 presses of `key` in each window.
fn fastest_steps(
    small_cx: &mut VisualTestContext,
    huge_cx: &mut VisualTestContext,
    key: &str,
) -> (Duration, Duration) {
    // Alternating keeps a busy moment of the machine from falling on one folder only.
    let (mut small_step, mut huge_step) = (Duration::MAX, Duration::MAX);
    for _ in 0..15 {
        small_step = small_step.min(timed(small_cx, key));
        huge_step = huge_step.min(timed(huge_cx, key));
    }
    (small_step, huge_step)
}

#[gpui::test]
fn moving_the_selection_costs_no_more_in_a_huge_directory(cx: &mut TestAppContext) {
    // Render work must stay O(visible rows). Both times are about equal today; one `stat`
    // per entry per frame roughly doubles the huge folder's step on a local SSD.
    let small = Fixture::with_files("scaling_small", 50);
    let huge = Fixture::with_files("scaling_huge", 20_000);
    cx.update(|cx| {
        register_keybindings(cx);
        register_text_input_keybindings(cx);
    });

    let mut small_cx = cx.clone();
    let (small_main, small_cx) = warmed_up_window(&mut small_cx, &small.root);
    let (huge_main, huge_cx) = warmed_up_window(cx, &huge.root);

    let (small_step, huge_step) = fastest_steps(small_cx, huge_cx, "down");
    // One step that does not move the selection would hide the cost of the others.
    let last_row = Some(FIRST_FILE_ROW + 3 + 15);
    assert_eq!(selected_row(&small_main, small_cx), last_row);
    assert_eq!(selected_row(&huge_main, huge_cx), last_row);

    assert!(
        huge_step <= small_step * 3 / 2,
        "one step takes {huge_step:?} with 20,000 entries but {small_step:?} with 50"
    );
}

/// Like [`warmed_up_window`], but the listing is `count` files of which `dir` may hold only the
/// first ones. The folder is never read nor watched, so nothing replaces them.
fn warmed_up_window_in_memory<'a>(
    cx: &'a mut TestAppContext,
    dir: &Path,
    count: usize,
) -> (Entity<MainView>, &'a mut VisualTestContext) {
    let entries = (0..count)
        .map(|i| {
            let name = format!("file_{i:05}.txt");
            Entry::new(name.clone().into(), dir.join(name), false).with_size(1)
        })
        .collect();
    let (main, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            let mut state = AppState::new(Location::Local(dir.to_path_buf()));
            state.never_watch_for_test();
            state.attach(cx);
            state.set_entries(entries);
            state
        });
        MainView::new(state, window, cx)
    });
    cx.run_until_parked();
    select(&main, cx, FIRST_FILE);
    cx.simulate_keystrokes("down down down");
    (main, cx)
}

#[gpui::test]
fn extending_the_selection_costs_no_more_in_a_huge_directory(cx: &mut TestAppContext) {
    // Searching the listing for the end of the selection takes about 1.7 times as long with
    // 20,000 entries, too close to the limit below to fail every time.
    const HUGE: usize = 60_000;
    let fixture = Fixture::with_files("extending", 50);
    cx.update(|cx| {
        register_keybindings(cx);
        register_text_input_keybindings(cx);
    });

    let mut small_cx = cx.clone();
    let (small_main, small_cx) = warmed_up_window_in_memory(&mut small_cx, &fixture.root, 50);
    let (huge_main, huge_cx) = warmed_up_window_in_memory(cx, &fixture.root, HUGE);

    let (small_step, huge_step) = fastest_steps(small_cx, huge_cx, "shift-down");
    let listed_and_selected = |main: &Entity<MainView>, cx: &mut VisualTestContext| {
        main.read_with(cx, |main, cx| {
            let state = main.app_state.read(cx);
            (state.entries.len(), state.selected_count())
        })
    };
    assert_eq!(listed_and_selected(&small_main, small_cx), (50, 1 + 15));
    assert_eq!(listed_and_selected(&huge_main, huge_cx), (HUGE, 1 + 15));

    assert!(
        huge_step <= small_step * 3 / 2,
        "one step takes {huge_step:?} with 60,000 entries but {small_step:?} with 50"
    );
}

/// The permanent deletion dialog for `count` items, alone in its window so that the rest of the
/// interface does not hide what it costs.
fn deletion_dialog_window(
    cx: &mut TestAppContext,
    count: usize,
) -> (Entity<DialogsView>, &mut VisualTestContext) {
    let (dialogs, cx) = cx.add_window_view(|_, cx| {
        let state = cx.new(|_| AppState::new(Location::Local("/kwati-delete".into())));
        DialogsView::new(state, cx)
    });
    let items: Vec<Location> = (0..count)
        .map(|i| Location::Local(format!("/kwati-delete/file_{i:05}.txt").into()))
        .collect();
    dialogs.update(cx, |dialogs, cx| dialogs.open_confirm_delete(items, cx));
    cx.run_until_parked();
    (dialogs, cx)
}

fn timed_frame(dialogs: &Entity<DialogsView>, cx: &mut VisualTestContext) -> Duration {
    let start = Instant::now();
    dialogs.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    start.elapsed()
}

#[gpui::test]
fn the_deletion_dialog_does_not_depend_on_the_selection_size(cx: &mut TestAppContext) {
    let mut small_cx = cx.clone();
    let (small, small_cx) = deletion_dialog_window(&mut small_cx, 1_000);
    let (huge, huge_cx) = deletion_dialog_window(cx, 10_000);

    let (mut small_frame, mut huge_frame) = (Duration::MAX, Duration::MAX);
    for _ in 0..15 {
        small_frame = small_frame.min(timed_frame(&small, small_cx));
        huge_frame = huge_frame.min(timed_frame(&huge, huge_cx));
    }

    assert!(
        huge_frame <= small_frame * 3 / 2,
        "one frame takes {huge_frame:?} with 10,000 items but {small_frame:?} with 1,000"
    );
}

/// The list of a folder from which half of the rows are removed, over and over.
struct RemovalList<'a> {
    state: Entity<AppState>,
    all: Vec<Entry>,
    kept: Vec<Entry>,
    removed: Vec<Location>,
    drawing: Duration,
    cx: &'a mut VisualTestContext,
}

impl<'a> RemovalList<'a> {
    fn new(cx: &'a mut TestAppContext, count: usize) -> Self {
        let dir = PathBuf::from("/kwati-removal");
        let all: Vec<Entry> = (0..count)
            .map(|i| {
                let name = format!("file_{i:05}.txt");
                Entry::new(name.clone().into(), dir.join(name), false)
            })
            .collect();
        let (list, cx) = cx.add_window_view(|_, cx| {
            let state = cx.new(|_| AppState::new(Location::Local(dir)));
            ListView::new(state, cx)
        });
        Self {
            state: list.read_with(cx, |list, _| list.app_state.clone()),
            kept: all.iter().skip(1).step_by(2).cloned().collect(),
            removed: all.iter().step_by(2).map(Location::from).collect(),
            all,
            drawing: Duration::MAX,
            cx,
        }
    }

    fn show(&mut self, entries: Vec<Entry>) -> Duration {
        let start = Instant::now();
        self.state.update(self.cx, |state, cx| {
            state.set_entries(entries);
            cx.notify();
        });
        self.cx.run_until_parked();
        start.elapsed()
    }

    /// Removes half of the rows once and keeps the best time.
    fn remove_half(&mut self) {
        self.show(self.all.clone());
        let removed = self.removed.clone();
        self.state.update(self.cx, |state, _| {
            state.recent_deletions.clear();
            state.mark_recent_deletions(removed);
        });
        self.drawing = self.drawing.min(self.show(self.kept.clone()));
    }
}

#[gpui::test]
fn removing_many_rows_scales_with_their_number(cx: &mut TestAppContext) {
    let mut half_cx = cx.clone();
    let mut half = RemovalList::new(&mut half_cx, 20_000);
    let mut full = RemovalList::new(cx, 40_000);
    for _ in 0..12 {
        half.remove_half();
        full.remove_half();
    }

    assert!(
        full.drawing <= half.drawing * 5 / 2,
        "listing without 20,000 rows takes {:?} but without 10,000 {:?}",
        full.drawing,
        half.drawing
    );
}

/// A list of `count` files that a change to one of them reaches.
struct ChangingList<'a> {
    entries: Vec<Entry>,
    state: Entity<AppState>,
    cx: &'a mut VisualTestContext,
    fastest: Duration,
}

impl<'a> ChangingList<'a> {
    fn new(cx: &'a mut TestAppContext, count: usize) -> Self {
        let dir = PathBuf::from("/kwati-changing");
        let entries: Vec<Entry> = (0..count)
            .map(|i| {
                let name = format!("file_{i:06}.txt");
                Entry::new(name.clone().into(), dir.join(name), false).with_size(0)
            })
            .collect();
        let (list, cx) = cx.add_window_view(|_, cx| {
            let state = cx.new(|cx| {
                let mut state = AppState::new(Location::Local(dir));
                state.attach(cx);
                state.set_entries(entries.clone());
                state.select_index(2);
                state
            });
            ListView::new(state, cx)
        });
        cx.run_until_parked();
        Self {
            state: list.read_with(cx, |list, _| list.app_state.clone()),
            entries,
            cx,
            fastest: Duration::MAX,
        }
    }

    /// Times what the UI thread does for a changed file: showing the listing that was prepared
    /// for it, and the next frame.
    fn change_one_file(&mut self) {
        self.entries[1].size = self.entries[1].size.map(|size| size + 1);
        let listing = PreparedListing::new(self.entries.clone(), None);
        let start = Instant::now();
        self.state.update(self.cx, |state, cx| {
            state.apply_listing(listing);
            cx.notify();
        });
        self.fastest = self.fastest.min(start.elapsed());
        // The background, where the replaced listing is freed.
        self.cx.run_until_parked();
    }
}

#[gpui::test]
fn applying_a_change_does_not_depend_on_folder_size(cx: &mut TestAppContext) {
    let mut small_cx = cx.clone();
    let mut small = ChangingList::new(&mut small_cx, 1_000);
    let mut huge = ChangingList::new(cx, 100_000);
    for _ in 0..15 {
        small.change_one_file();
        huge.change_one_file();
    }

    assert_eq!(
        huge.state
            .read_with(huge.cx, |state, _| state.selected_index()),
        Some(2)
    );
    assert!(
        huge.fastest <= small.fastest * 3 / 2,
        "a change takes {:?} with 100,000 entries but {:?} with 1,000",
        huge.fastest,
        small.fastest
    );
}

#[gpui::test]
fn a_replaced_listing_is_freed_in_the_background(cx: &mut TestAppContext) {
    let list = ChangingList::new(cx, 10);
    let drawn = list
        .state
        .read_with(list.cx, |state, _| Arc::downgrade(&state.entries));
    // This one is replaced before a frame shows it.
    let never_drawn = list.state.update(list.cx, |state, _| {
        state.set_entries(list.entries[1..].to_vec());
        let never_drawn = Arc::downgrade(&state.entries);
        state.set_entries(list.entries[2..].to_vec());
        never_drawn
    });
    assert!(never_drawn.strong_count() > 0, "freed while applying");
    list.cx.run_until_parked();
    assert_eq!(never_drawn.strong_count(), 0);

    list.state.update(list.cx, |_, cx| cx.notify());
    assert!(drawn.strong_count() > 0, "freed while drawing");
    list.cx.run_until_parked();
    assert_eq!(drawn.strong_count(), 0);
}

const MARKED_ITEMS: usize = 1_000;

/// Time to `mark` 1,000 items, `per_state` in each state.
fn marking_time(per_state: usize, mark: fn(&mut AppState, Vec<Location>)) -> Duration {
    let batches: Vec<(AppState, Vec<Location>)> = (0..MARKED_ITEMS / per_state)
        .map(|_| {
            let items = (0..per_state)
                .map(|i| Location::Local(format!("/kwati-marks/file_{i:05}.txt").into()))
                .collect();
            (AppState::new(Location::Local("/kwati-marks".into())), items)
        })
        .collect();
    let mut marked = Vec::with_capacity(batches.len());
    let start = Instant::now();
    for (mut state, items) in batches {
        mark(&mut state, items);
        marked.push(state);
    }
    start.elapsed()
}

/// Both times are for as many items, so `together` is about `apart`. Searching the marked items
/// for each new one makes it 20 times as long.
fn assert_marking_searches_nothing(mark: fn(&mut AppState, Vec<Location>)) {
    let (mut apart, mut together) = (Duration::MAX, Duration::MAX);
    // A try is short, so that on a busy machine some of them run without an interruption.
    for _ in 0..40 {
        apart = apart.min(marking_time(MARKED_ITEMS / 20, mark));
        together = together.min(marking_time(MARKED_ITEMS, mark));
    }

    assert!(
        together <= apart * 4,
        "marking 1,000 items takes {together:?} together but {apart:?} in 20 parts"
    );
}

#[test]
fn marking_deletions_scales_with_their_number() {
    assert_marking_searches_nothing(|state, items| state.mark_recent_deletions(items));
}

#[test]
fn marking_new_items_scales_with_their_number() {
    // One at a time, as every caller does.
    assert_marking_searches_nothing(|state, items| {
        for item in items {
            state.mark_highlighted_insert(item);
        }
    });
}

#[gpui::test]
fn only_rows_that_left_the_list_are_thrown_out(cx: &mut TestAppContext) {
    let dir = PathBuf::from("/kwati-thrown");
    let entry = |name: &str| Entry::new(name.into(), dir.join(name), false);
    let (list, cx) = cx.add_window_view(|_, cx| {
        let state = cx.new(|_| {
            let mut state = AppState::new(Location::Local(dir.clone()));
            state.settings.motion_preference = MotionPreference::Full;
            state
        });
        ListView::new(state, cx)
    });
    let state = list.read_with(cx, |list, _| list.app_state.clone());
    let show = |cx: &mut VisualTestContext, entries: Vec<Entry>| {
        state.update(cx, |state, cx| {
            state.set_entries(entries);
            cx.notify();
        })
    };
    show(cx, vec![entry("back.txt"), entry("gone.txt")]);
    cx.run_until_parked();

    // Another program creates the file again before the folder is read.
    state.update(cx, |state, _| {
        state.mark_recent_deletions(["back.txt", "gone.txt"].map(|name| (&entry(name)).into()))
    });
    show(cx, vec![entry("back.txt")]);

    assert!(cx.debug_bounds("exiting-row-gone.txt").is_some());
    assert_eq!(cx.debug_bounds("exiting-row-back.txt"), None);
}
