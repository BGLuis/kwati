use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::ThreadId;
#[cfg(unix)]
use std::time::UNIX_EPOCH;
use std::time::{Duration, Instant};

use gpui::{AppContext as _, BackgroundExecutor, Entity, TestAppContext};
use kwati_core::{
    call_bounded, is_call_refused, AuthMethod, Backend, BackendError, BoundedCall,
    ConnectionProfile, Entry, FolderSettingsScope, Listing, Location, Protocol,
    ReconnectingBackend, RetryPolicy, SortColumn, SortDirection, ViewMode, VolumeKind,
    DEFAULT_MAX_ABANDONED,
};
use kwati_gui::state::{AppState, EntryChangeOrigin, NavigationDirection, NetworkMountStatus};

fn fixture(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("kwati_test_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("first")).unwrap();
    std::fs::create_dir_all(root.join("second")).unwrap();
    std::fs::write(root.join("second").join("inside.txt"), "x").unwrap();
    root
}

#[gpui::test]
fn attached_state_reads_off_the_main_thread(cx: &mut TestAppContext) {
    let root = fixture("background_read");
    let state = cx.new(|cx| {
        let mut state = AppState::new(Location::Local(root.clone()));
        state.attach(cx);
        state
    });

    state.update(cx, |state, _| {
        state.navigate_to(Location::Local(root.join("second")));
        // The window stays on the old directory until the read comes back.
        assert_eq!(state.current_location, Location::Local(root.clone()));
        assert!(state.entries.is_empty());
    });

    cx.run_until_parked();

    state.read_with(cx, |state, _| {
        assert_eq!(state.current_location, Location::Local(root.join("second")));
        assert_eq!(state.entries.len(), 1);
        assert!(state.history.can_go_back());
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[gpui::test]
fn a_newer_navigation_cancels_the_one_still_loading(cx: &mut TestAppContext) {
    let root = fixture("superseded_read");
    let state = cx.new(|cx| {
        let mut state = AppState::new(Location::Local(root.clone()));
        state.attach(cx);
        state
    });

    state.update(cx, |state, _| {
        state.navigate_to(Location::Local(root.join("second")));
        state.navigate_to(Location::Local(root.join("first")));
    });
    cx.run_until_parked();

    state.read_with(cx, |state, _| {
        assert_eq!(state.current_location, Location::Local(root.join("first")));
        assert!(state.entries.is_empty());
        assert_eq!(state.history.len(), 2);
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[gpui::test]
fn a_refresh_does_not_cancel_a_navigation_still_loading(cx: &mut TestAppContext) {
    let root = fixture("refresh_during_read");
    let state = cx.new(|cx| {
        let mut state = AppState::new(Location::Local(root.clone()));
        state.attach(cx);
        state
    });

    state.update(cx, |state, _| {
        state.navigate_to(Location::Local(root.join("second")));
        state.reload_entries();
    });
    cx.run_until_parked();

    state.read_with(cx, |state, _| {
        assert_eq!(state.current_location, Location::Local(root.join("second")));
        assert_eq!(state.entries.len(), 1);
    });
    let _ = std::fs::remove_dir_all(&root);
}

/// Serves folders from memory and records every read, in order.
#[derive(Default)]
struct RecordingBackend {
    folders: Mutex<HashMap<PathBuf, Vec<&'static str>>>,
    timing_out: Mutex<HashSet<PathBuf>>,
    // How long the next read takes on the clock of the test.
    next_delay: Mutex<Option<(BackgroundExecutor, Duration)>>,
    reads: Mutex<Vec<PathBuf>>,
}

impl RecordingBackend {
    fn set_folder(&self, path: &str, names: &[&'static str]) {
        self.folders
            .lock()
            .unwrap()
            .insert(PathBuf::from(path), names.to_vec());
    }

    fn time_out(&self, path: &str) {
        self.timing_out.lock().unwrap().insert(PathBuf::from(path));
    }

    fn delay_next_read(&self, cx: &TestAppContext, delay: Duration) {
        *self.next_delay.lock().unwrap() = Some((cx.executor(), delay));
    }

    fn answer(&self, path: &str) {
        self.timing_out.lock().unwrap().remove(Path::new(path));
    }

    fn take_reads(&self) -> Vec<PathBuf> {
        std::mem::take(&mut *self.reads.lock().unwrap())
    }

    fn was_read(&self, path: &str) -> bool {
        self.reads
            .lock()
            .unwrap()
            .iter()
            .any(|read| read == Path::new(path))
    }
}

struct SharedBackend(Arc<RecordingBackend>);

impl Backend for SharedBackend {
    fn list(&self, location: &Location) -> Result<Listing, BackendError> {
        let path = location.path().to_path_buf();
        self.0.reads.lock().unwrap().push(path.clone());
        let delay = self.0.next_delay.lock().unwrap().take();
        if let Some((executor, delay)) = delay {
            executor.advance_clock(delay);
        }
        if self.0.timing_out.lock().unwrap().contains(&path) {
            return Err(BackendError::Io(io::ErrorKind::TimedOut.into()));
        }
        let folders = self.0.folders.lock().unwrap();
        let names = folders
            .get(&path)
            .ok_or_else(|| BackendError::Io(io::ErrorKind::NotFound.into()))?;
        Ok(Listing::new(
            names
                .iter()
                .map(|name| Entry::new((*name).into(), path.join(name), false))
                .collect(),
        ))
    }
}

fn remote(path: &str) -> Location {
    Location::Remote {
        profile_id: "srv".into(),
        path: path.into(),
    }
}

fn connect(state: &mut AppState, backend: &Arc<RecordingBackend>) {
    let shared = Arc::clone(backend);
    let connection = ReconnectingBackend::new(
        move || Ok(Box::new(SharedBackend(Arc::clone(&shared)))),
        RetryPolicy::new(Duration::ZERO, 1),
    )
    .unwrap();
    state.remote.add_connection("srv", connection);
}

/// An attached state showing `/old`, which holds `a.txt`, next to `/target`.
fn state_on_old_folder(cx: &mut TestAppContext) -> (Entity<AppState>, Arc<RecordingBackend>) {
    let backend = Arc::new(RecordingBackend::default());
    backend.set_folder("/old", &["a.txt"]);
    backend.set_folder("/target", &["inside.txt"]);
    let state = cx.new(|cx| {
        let mut state = AppState::new(remote("/old"));
        state.attach(cx);
        let profile = ConnectionProfile {
            id: "srv".into(),
            name: "Test Server".into(),
            protocol: Protocol::Sftp,
            host: "example.invalid".into(),
            port: 22,
            user: "tester".into(),
            start_path: "/old".into(),
            auth: AuthMethod::Password,
            private_key_path: None,
            allow_insecure: false,
        };
        state.remote.save_profile(profile, None).unwrap();
        connect(&mut state, &backend);
        state.reload_entries();
        state
    });
    cx.run_until_parked();
    assert_eq!(names(&state, cx), ["a.txt"]);
    backend.take_reads();
    (state, backend)
}

fn names(state: &Entity<AppState>, cx: &TestAppContext) -> Vec<String> {
    state.read_with(cx, |state, _| {
        state
            .entries
            .iter()
            .map(|entry| entry.name.to_string_lossy().into_owned())
            .collect()
    })
}

/// Runs the executor until `path` was read, but its listing has not reached the state yet.
fn read_without_delivering(cx: &TestAppContext, backend: &RecordingBackend, path: &str) {
    while !backend.was_read(path) {
        assert!(cx.executor().tick(), "{path} was never read");
    }
}

#[gpui::test]
fn background_changes_do_not_restart_a_navigation(cx: &mut TestAppContext) {
    let (state, backend) = state_on_old_folder(cx);

    state.update(cx, |state, _| state.navigate_to(remote("/target")));
    read_without_delivering(cx, &backend, "/target");
    for _ in 0..3 {
        state.update(cx, |state, _| state.reload_entries_from_background());
    }
    cx.run_until_parked();

    assert_eq!(names(&state, cx), ["inside.txt"]);
    assert_eq!(backend.take_reads(), [PathBuf::from("/target")]);
}

/// Tells `state` that its folder changed.
fn change(state: &Entity<AppState>, cx: &mut TestAppContext) {
    state.update(cx, |state, _| state.reload_entries_from_background());
}

/// Reads the folder again after a change, in 100 ms, so the next change waits for 400 ms.
fn reload_in_100_ms(state: &Entity<AppState>, cx: &mut TestAppContext, backend: &RecordingBackend) {
    backend.delay_next_read(cx, Duration::from_millis(100));
    change(state, cx);
    cx.run_until_parked();
    assert_eq!(backend.take_reads(), [PathBuf::from("/old")]);
}

#[gpui::test]
fn the_last_change_of_a_burst_is_listed(cx: &mut TestAppContext) {
    let (state, backend) = state_on_old_folder(cx);
    let bursts: [&[&'static str]; 4] = [&["1"], &["1", "2"], &["1", "2", "3"], &["4"]];
    let mut listed = Vec::new();

    for files in bursts {
        backend.set_folder("/old", files);
        change(&state, cx);
        // The folder changes again before what was read is shown.
        read_without_delivering(cx, &backend, "/old");
        backend.take_reads();
        listed.push(names(&state, cx));
    }
    assert_eq!(listed[1..3], [vec!["1"], vec!["1", "2"]], "none restarts");

    cx.run_until_parked();
    assert_eq!(names(&state, cx), ["4"]);
}

#[gpui::test]
fn changes_after_a_reload_wait_for_a_multiple_of_its_time(cx: &mut TestAppContext) {
    let (state, backend) = state_on_old_folder(cx);
    reload_in_100_ms(&state, cx, &backend);

    backend.set_folder("/old", &["b.txt"]);
    for _ in 0..10 {
        change(&state, cx);
        cx.executor().advance_clock(Duration::from_millis(39));
        cx.run_until_parked();
    }
    assert!(backend.take_reads().is_empty());
    assert_eq!(names(&state, cx), ["a.txt"]);

    cx.executor().advance_clock(Duration::from_millis(10));
    cx.run_until_parked();
    assert_eq!(names(&state, cx), ["b.txt"]);
    assert_eq!(backend.take_reads(), [PathBuf::from("/old")], "one for all");

    // The user does not wait, and what waited needs no reload of its own any more.
    reload_in_100_ms(&state, cx, &backend);
    backend.set_folder("/old", &["c.txt"]);
    change(&state, cx);
    state.update(cx, |state, _| state.reload_entries());
    cx.run_until_parked();
    assert_eq!(names(&state, cx), ["c.txt"]);
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(backend.take_reads(), [PathBuf::from("/old")]);
}

#[gpui::test]
fn one_slow_reload_does_not_hide_changes_for_long(cx: &mut TestAppContext) {
    let (state, backend) = state_on_old_folder(cx);
    backend.delay_next_read(cx, Duration::from_secs(9));
    change(&state, cx);
    cx.run_until_parked();

    backend.set_folder("/old", &["b.txt"]);
    change(&state, cx);
    cx.executor().advance_clock(Duration::from_millis(4_990));
    cx.run_until_parked();
    assert_eq!(names(&state, cx), ["a.txt"]);
    cx.executor().advance_clock(Duration::from_millis(10));
    cx.run_until_parked();
    assert_eq!(names(&state, cx), ["b.txt"]);
}

#[gpui::test]
fn a_reload_stuck_for_longer_than_a_listing_may_take_is_replaced(cx: &mut TestAppContext) {
    let (state, backend) = state_on_old_folder(cx);
    let timeout = state.read_with(cx, |state, _| state.list_timeout());
    backend.delay_next_read(cx, timeout);
    change(&state, cx);
    read_without_delivering(cx, &backend, "/old");
    backend.take_reads();
    backend.set_folder("/old", &["b.txt"]);

    change(&state, cx);
    read_without_delivering(cx, &backend, "/old");
    assert_eq!(names(&state, cx), ["a.txt"], "the first one was given up");
    cx.run_until_parked();
    assert_eq!(names(&state, cx), ["b.txt"]);
}

#[gpui::test]
fn a_change_that_waits_is_read_unless_the_folder_is_left(cx: &mut TestAppContext) {
    type Action = fn(&mut AppState);
    let actions: [(Action, &[&str]); 5] = [
        (|state| state.cancel_load(), &["/old"]),
        (
            |state| state.navigate_to(remote("/missing")),
            &["/missing", "/old"],
        ),
        (|state| state.navigate_to(remote("/target")), &["/target"]),
        (|state| state.disconnect_profile("srv"), &[]),
        (|state| state.open_trash(), &[]),
    ];
    for (action, reads) in actions {
        let (state, backend) = state_on_old_folder(cx);
        reload_in_100_ms(&state, cx, &backend);
        change(&state, cx);
        state.update(cx, |state, _| action(state));
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert_eq!(
            backend.take_reads(),
            reads.iter().map(PathBuf::from).collect::<Vec<_>>()
        );
    }
}

#[gpui::test]
fn a_reload_that_never_ends_does_not_hide_later_changes(cx: &mut TestAppContext) {
    type Interrupt = fn(&mut AppState, &Arc<RecordingBackend>);
    let interrupts: [(Interrupt, &str); 3] = [
        (|state, _| state.cancel_load(), "/old"),
        (|state, _| state.navigate_to(remote("/target")), "/target"),
        (
            |state, backend| {
                state.disconnect_profile("srv");
                connect(state, backend);
            },
            "/old",
        ),
    ];
    for (interrupt, folder) in interrupts {
        let (state, backend) = state_on_old_folder(cx);
        backend.delay_next_read(cx, Duration::from_millis(100));
        change(&state, cx);
        read_without_delivering(cx, &backend, "/old");
        change(&state, cx);
        state.update(cx, |state, _| interrupt(state, &backend));
        cx.run_until_parked();
        backend.take_reads();

        backend.set_folder(folder, &["b.txt"]);
        change(&state, cx);
        cx.run_until_parked();
        assert_eq!(names(&state, cx), ["b.txt"]);
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert_eq!(backend.take_reads(), [PathBuf::from(folder)], "only once");
    }
}

#[gpui::test]
fn a_reload_keeps_the_order_chosen_while_it_was_read(cx: &mut TestAppContext) {
    let (state, backend) = state_on_old_folder(cx);
    backend.set_folder("/old", &["a.txt", "b.txt", "c.txt"]);
    change(&state, cx);
    read_without_delivering(cx, &backend, "/old");

    state.update(cx, |state, _| {
        state.set_current_sort(SortColumn::Name, SortDirection::Descending);
    });
    cx.run_until_parked();
    assert_eq!(names(&state, cx), ["c.txt", "b.txt", "a.txt"]);
}

const BY_NAME: [&str; 3] = ["a.txt", "b.png", "c.zip"];
const BY_NAME_DESCENDING: [&str; 3] = ["c.zip", "b.png", "a.txt"];
const BY_TYPE: [&str; 3] = ["b.png", "a.txt", "c.zip"];

/// Like [`state_on_old_folder`], with the files of `BY_NAME` in the folder.
fn state_on_three_files(cx: &mut TestAppContext) -> (Entity<AppState>, Arc<RecordingBackend>) {
    let (state, backend) = state_on_old_folder(cx);
    backend.set_folder("/old", &BY_NAME);
    change(&state, cx);
    cx.run_until_parked();
    assert_eq!(names(&state, cx), BY_NAME);
    backend.take_reads();
    (state, backend)
}

fn sort_by(
    state: &Entity<AppState>,
    cx: &mut TestAppContext,
    column: SortColumn,
    direction: SortDirection,
) {
    state.update(cx, |state, _| state.set_current_sort(column, direction));
}

/// Runs everything there is to run, one task at a time, and returns each listing that was on
/// screen, in order.
fn listings_shown(state: &Entity<AppState>, cx: &TestAppContext) -> Vec<Vec<String>> {
    let mut shown = vec![names(state, cx)];
    while cx.executor().tick() {
        shown.push(names(state, cx));
    }
    shown.dedup();
    shown
}

/// More than the number of tasks that a sort or a reload takes.
const TASKS: usize = 8;

#[gpui::test]
fn the_last_sort_wins(cx: &mut TestAppContext) {
    for tasks_between in 0..TASKS {
        let (state, _) = state_on_three_files(cx);
        sort_by(&state, cx, SortColumn::Name, SortDirection::Descending);
        assert_eq!(names(&state, cx), BY_NAME, "sorted in the background");
        for _ in 0..tasks_between {
            cx.executor().tick();
        }
        let before = names(&state, cx);

        sort_by(&state, cx, SortColumn::Type, SortDirection::Ascending);
        assert_eq!(
            listings_shown(&state, cx),
            [before, BY_TYPE.map(String::from).into()]
        );
        state.read_with(cx, |state, _| {
            assert_eq!(state.sort_column, SortColumn::Type);
            let saved = state.settings.resolve_folder_settings(&remote("/old"));
            assert_eq!(saved.sort_column, SortColumn::Type);
        });
    }
}

#[gpui::test]
fn quick_sorts_run_one_at_a_time(cx: &mut TestAppContext) {
    for tasks_between in 0..TASKS {
        let (state, _) = state_on_three_files(cx);
        // Each sort holds the listing that it starts from.
        let sorts = |cx: &TestAppContext| {
            state.read_with(cx, |state, _| Arc::strong_count(&state.entries) - 1)
        };
        for _ in 0..5 {
            for column in [SortColumn::Type, SortColumn::Name] {
                sort_by(&state, cx, column, SortDirection::Descending);
                for _ in 0..tasks_between {
                    assert!(sorts(cx) <= 1, "after {tasks_between}: {}", sorts(cx));
                    cx.executor().tick();
                }
            }
        }
        assert!(sorts(cx) <= 1, "after {tasks_between}: {}", sorts(cx));
        cx.run_until_parked();
        assert_eq!(names(&state, cx), BY_NAME_DESCENDING);
        assert_eq!(sorts(cx), 0);
    }
}

#[gpui::test]
fn a_sort_that_comes_too_late_is_not_shown_and_does_not_stop_the_next(cx: &mut TestAppContext) {
    for tasks_between in 0..TASKS {
        let (state, backend) = state_on_three_files(cx);
        backend.set_folder("/target", &["x.txt", "y.txt"]);
        state
            .update(cx, |state, _| {
                state.set_folder_settings_scope(FolderSettingsScope::AllFolders)
            })
            .unwrap();
        sort_by(&state, cx, SortColumn::Type, SortDirection::Ascending);
        state.update(cx, |state, _| state.navigate_to(remote("/target")));
        for _ in 0..tasks_between {
            cx.executor().tick();
        }
        sort_by(&state, cx, SortColumn::Name, SortDirection::Descending);
        cx.run_until_parked();
        assert_eq!(names(&state, cx), ["y.txt", "x.txt"], "{tasks_between}");

        sort_by(&state, cx, SortColumn::Type, SortDirection::Ascending);
        state.update(cx, |state, _| state.open_trash());
        for _ in 0..tasks_between {
            cx.executor().tick();
        }
        // The folder does not answer when it is read again.
        backend.time_out("/target");
        state.update(cx, |state, _| state.exit_trash());
        cx.run_until_parked();
        assert_eq!(names(&state, cx), ["x.txt", "y.txt"], "{tasks_between}");
    }
}

#[gpui::test]
fn a_reload_follows_every_order_chosen_until_it_is_shown(cx: &mut TestAppContext) {
    for tasks_between in 0..2 * TASKS {
        let (state, backend) = state_on_three_files(cx);
        backend.set_folder("/old", &["a.txt", "b.png", "c.zip", "d.gif"]);
        change(&state, cx);
        read_without_delivering(cx, &backend, "/old");
        sort_by(&state, cx, SortColumn::Name, SortDirection::Descending);

        let mut tasks = 0;
        loop {
            if tasks == tasks_between {
                sort_by(&state, cx, SortColumn::Type, SortDirection::Ascending);
            }
            let mut shown = names(&state, cx);
            shown.retain(|name| name != "d.gif");
            let order = state.read_with(cx, |state, _| (state.sort_column, state.sort_direction));
            let expected = match order {
                (SortColumn::Type, _) => BY_TYPE,
                (_, SortDirection::Ascending) => BY_NAME,
                (_, SortDirection::Descending) => BY_NAME_DESCENDING,
            };
            assert_eq!(
                shown, expected,
                "{order:?}, after {tasks} of {tasks_between}"
            );
            if !cx.executor().tick() && tasks >= tasks_between {
                break;
            }
            tasks += 1;
        }
        assert_eq!(names(&state, cx), ["d.gif", "b.png", "a.txt", "c.zip"]);
        assert_eq!(backend.take_reads().len(), 1, "read once");
    }
}

#[gpui::test]
fn a_reload_during_a_sort_keeps_both(cx: &mut TestAppContext) {
    let with_new_file = ["d.gif", "c.zip", "b.png", "a.txt"];
    for reload_starts_first in [true, false] {
        for tasks_between in 0..TASKS {
            let context = format!("reload first: {reload_starts_first}, after {tasks_between}");
            let (state, backend) = state_on_three_files(cx);
            backend.set_folder("/old", &["a.txt", "b.png", "c.zip", "d.gif"]);
            if reload_starts_first {
                change(&state, cx);
            } else {
                sort_by(&state, cx, SortColumn::Name, SortDirection::Descending);
            }
            for _ in 0..tasks_between {
                cx.executor().tick();
            }
            if reload_starts_first {
                sort_by(&state, cx, SortColumn::Name, SortDirection::Descending);
            } else {
                change(&state, cx);
            }

            let shown = listings_shown(&state, cx);
            assert_eq!(shown.last().unwrap(), &with_new_file, "{context}");
            assert!(shown.len() <= 3, "{context}: {shown:?}");
            assert_eq!(backend.take_reads().len(), 1, "{context}: read once");
            state.read_with(cx, |state, _| {
                assert_eq!(state.sort_direction, SortDirection::Descending);
            });
        }
    }
}

#[gpui::test]
fn a_folder_opens_in_the_order_chosen_while_it_was_read(cx: &mut TestAppContext) {
    let (state, backend) = state_on_three_files(cx);
    backend.set_folder("/target", &["x.txt", "y.txt"]);
    state.update(cx, |state, _| {
        state
            .set_folder_settings_scope(FolderSettingsScope::AllFolders)
            .unwrap();
        state.navigate_to(remote("/target"));
    });
    read_without_delivering(cx, &backend, "/target");
    sort_by(&state, cx, SortColumn::Name, SortDirection::Descending);

    let shown = listings_shown(&state, cx);
    assert_eq!(shown.last().unwrap(), &["y.txt", "x.txt"]);
    assert!(!shown.contains(&vec!["x.txt".into(), "y.txt".into()]));
}

#[gpui::test]
fn each_folder_opens_in_its_own_order(cx: &mut TestAppContext) {
    let (state, backend) = state_on_three_files(cx);
    backend.set_folder("/target", &["x.txt", "y.txt"]);
    let open = |path: &str, cx: &mut TestAppContext| {
        state.update(cx, |state, _| state.navigate_to(remote(path)));
        listings_shown(&state, cx)
    };
    open("/target", cx);
    sort_by(&state, cx, SortColumn::Name, SortDirection::Descending);
    cx.run_until_parked();

    let (old, target) = (BY_NAME.map(String::from), ["y.txt", "x.txt"]);
    assert_eq!(
        open("/old", cx),
        [target.map(String::from).to_vec(), old.to_vec()]
    );
    assert_eq!(
        open("/target", cx),
        [old.to_vec(), target.map(String::from).to_vec()]
    );
}

#[gpui::test]
fn leaving_the_folder_drops_its_sort(cx: &mut TestAppContext) {
    for tasks_between in 0..TASKS {
        let (state, _) = state_on_three_files(cx);
        state.update(cx, |state, _| state.navigate_to(remote("/target")));
        for _ in 0..tasks_between {
            cx.executor().tick();
        }
        sort_by(&state, cx, SortColumn::Name, SortDirection::Descending);
        cx.run_until_parked();
        assert_eq!(names(&state, cx), ["inside.txt"]);
    }
}

#[gpui::test]
fn a_navigation_that_fails_leaves_the_folder_sorted(cx: &mut TestAppContext) {
    let (state, backend) = state_on_three_files(cx);
    backend.time_out("/target");
    sort_by(&state, cx, SortColumn::Name, SortDirection::Descending);
    state.update(cx, |state, _| state.navigate_to(remote("/target")));
    cx.run_until_parked();
    assert_eq!(names(&state, cx), BY_NAME_DESCENDING);
}

#[gpui::test]
fn a_listing_set_during_a_sort_replaces_it(cx: &mut TestAppContext) {
    for sorts_again in [false, true] {
        for tasks_between in 0..TASKS {
            let (state, _) = state_on_three_files(cx);
            sort_by(&state, cx, SortColumn::Name, SortDirection::Descending);
            for _ in 0..tasks_between {
                cx.executor().tick();
            }
            state.update(cx, |state, _| {
                state.set_entries(vec![Entry::new(
                    "new.txt".into(),
                    "/old/new.txt".into(),
                    false,
                )]);
                assert_eq!(state.sort_direction, SortDirection::Descending);
            });
            if sorts_again {
                sort_by(&state, cx, SortColumn::Name, SortDirection::Descending);
            }
            cx.run_until_parked();
            assert_eq!(names(&state, cx), ["new.txt"], "after {tasks_between}");
        }
    }
}

#[gpui::test]
fn a_folder_sorted_as_the_trash_opens_is_in_order_afterwards(cx: &mut TestAppContext) {
    for tasks_between in 0..TASKS {
        let (state, backend) = state_on_three_files(cx);
        sort_by(&state, cx, SortColumn::Name, SortDirection::Descending);
        for _ in 0..tasks_between {
            cx.executor().tick();
        }
        state.update(cx, |state, _| state.open_trash());
        let revision = state.read_with(cx, |state, _| state.listing_revision);
        while cx.executor().tick() {}
        assert_eq!(
            state.read_with(cx, |state, _| state.listing_revision),
            revision,
            "after {tasks_between}"
        );

        // The folder does not answer when it is read again.
        backend.time_out("/old");
        state.update(cx, |state, _| state.exit_trash());
        cx.run_until_parked();
        assert_eq!(names(&state, cx), BY_NAME_DESCENDING);
    }
}

#[gpui::test]
fn an_item_selected_during_a_sort_stays_selected(cx: &mut TestAppContext) {
    let (state, _) = state_on_three_files(cx);
    sort_by(&state, cx, SortColumn::Name, SortDirection::Descending);
    state.update(cx, |state, _| {
        state.select_index(0);
        state.select_range_to(1, false);
    });
    cx.run_until_parked();
    state.read_with(cx, |state, _| {
        let selected: Vec<_> = state.selected_entries().iter().map(|e| e.name()).collect();
        assert_eq!(selected, ["b.png", "a.txt"]);
        assert_eq!(state.selection.anchor(), Some(&remote("/old/a.txt")));
    });
}

#[gpui::test]
fn going_back_to_the_order_on_screen_cancels_the_sort(cx: &mut TestAppContext) {
    let (state, _) = state_on_three_files(cx);
    let entry = |name: &str, is_dir| Entry::new(name.into(), Path::new("/old").join(name), is_dir);
    let shown = |cx: &TestAppContext| state.read_with(cx, |state, _| state.listing_revision);
    state.update(cx, |state, _| {
        state.set_entries(vec![entry("folder", true), entry("a.txt", false)]);
    });
    let before = shown(cx);
    state.update(cx, |state, _| {
        state.toggle_folders_first();
        state.toggle_folders_first();
    });
    cx.run_until_parked();
    assert_eq!(names(&state, cx), ["folder", "a.txt"]);
    assert_eq!(shown(cx), before, "not sorted again");

    // With the sort already running, it is not shown and no other follows it.
    sort_by(&state, cx, SortColumn::Name, SortDirection::Descending);
    while state.read_with(cx, |state, _| Arc::strong_count(&state.entries)) == 1 {
        assert!(cx.executor().tick(), "the sort never started");
    }
    sort_by(&state, cx, SortColumn::Name, SortDirection::Ascending);
    cx.run_until_parked();
    assert_eq!(shown(cx), before);

    // What does not depend on the order follows the choice all the same.
    state.update(cx, |state, _| {
        state.set_current_view_mode(ViewMode::Grid);
        state.set_current_sort_direction(SortDirection::Descending);
        state.reset_settings().unwrap();
        assert_eq!(state.view_mode, state.chosen_folder_settings().view_mode);
    });
}

#[gpui::test]
fn choices_made_during_a_sort_build_on_the_one_before(cx: &mut TestAppContext) {
    let (state, _) = state_on_three_files(cx);
    state.update(cx, |state, _| {
        state.toggle_sort(SortColumn::Type);
        state.toggle_sort(SortColumn::Type);
        let chosen = state.chosen_folder_settings();
        assert_eq!(chosen.sort_column, SortColumn::Type);
        assert_eq!(chosen.sort_direction, SortDirection::Descending);

        state.set_current_sort_direction(SortDirection::Ascending);
        state.set_current_sort_column(SortColumn::Size);
        state.set_current_sort_direction(SortDirection::Descending);
        state.set_current_view_mode(ViewMode::Grid);
        for toggle in [
            AppState::toggle_folders_first,
            AppState::toggle_hidden_last,
            AppState::toggle_group_items,
        ] {
            toggle(state);
            toggle(state);
        }
        state.toggle_folders_first();
    });
    cx.run_until_parked();
    state.read_with(cx, |state, _| {
        assert_eq!(state.sort_column, SortColumn::Size);
        assert_eq!(state.sort_direction, SortDirection::Descending);
        assert!(!state.folders_first);
        assert!(!state.hidden_last);
        assert!(!state.group_items);
    });
}

#[gpui::test]
fn a_change_that_waits_does_not_bring_back_a_cancelled_banner(cx: &mut TestAppContext) {
    for is_cancelled in [false, true] {
        let (state, backend) = state_on_old_folder(cx);
        backend.time_out("/old");
        backend.delay_next_read(cx, Duration::from_millis(100));
        change(&state, cx);
        read_without_delivering(cx, &backend, "/old");
        change(&state, cx);
        cx.run_until_parked();
        state.read_with(cx, |state, _| {
            assert_eq!(state.network_status, NetworkMountStatus::TimedOut);
        });

        if is_cancelled {
            state.update(cx, |state, _| state.cancel_load());
        }
        let shown = Rc::new(RefCell::new(Vec::new()));
        let log = Rc::clone(&shown);
        cx.update(|cx| {
            cx.observe(&state, move |state, cx| {
                log.borrow_mut().push(state.read(cx).network_status);
            })
            .detach();
        });
        backend.answer("/old");
        backend.set_folder("/old", &["b.txt"]);
        cx.executor().advance_clock(Duration::from_millis(400));
        cx.run_until_parked();

        assert_eq!(names(&state, cx), ["b.txt"]);
        let shows_connecting = shown.borrow().contains(&NetworkMountStatus::Connecting);
        assert_eq!(shows_connecting, !is_cancelled);
    }
}

#[gpui::test]
fn a_reload_keeps_only_the_selected_files_that_it_lists(cx: &mut TestAppContext) {
    let (state, backend) = state_on_old_folder(cx);
    backend.set_folder("/old", &["a.txt", "b.txt"]);
    state.update(cx, |state, _| state.reload_entries());
    cx.run_until_parked();
    let on_server = remote("/old/a.txt");
    state.update(cx, |state, _| {
        state.select_location(on_server.clone());
        state.toggle_select_location(remote("/old/b.txt"));
        // A file of this computer with the path of one on the server.
        state.toggle_select_location(Location::Local("/old/a.txt".into()));
        assert_eq!(state.selected_count(), 3);
    });

    backend.set_folder("/old", &["a.txt"]);
    state.update(cx, |state, _| state.reload_entries());
    cx.run_until_parked();
    state.read_with(cx, |state, _| {
        assert_eq!(state.selected_locations(), [on_server]);
        assert_eq!(state.selected_count(), 1);
    });
}

#[gpui::test]
fn a_folder_just_opened_does_not_wait_for_the_one_before(cx: &mut TestAppContext) {
    let (state, backend) = state_on_old_folder(cx);
    reload_in_100_ms(&state, cx, &backend);
    state.update(cx, |state, _| state.navigate_to(remote("/target")));
    cx.run_until_parked();

    backend.set_folder("/target", &["b.txt"]);
    change(&state, cx);
    cx.run_until_parked();
    assert_eq!(names(&state, cx), ["b.txt"]);
}

#[gpui::test]
fn a_failed_navigation_reloads_the_stale_folder(cx: &mut TestAppContext) {
    let (state, backend) = state_on_old_folder(cx);

    state.update(cx, |state, _| state.navigate_to(remote("/missing")));
    read_without_delivering(cx, &backend, "/missing");
    backend.set_folder("/old", &["a.txt", "b.txt"]);
    state.update(cx, |state, _| {
        state.reload_entries_from_background();
        state.reload_entries_from_background();
    });
    cx.run_until_parked();

    assert_eq!(names(&state, cx), ["a.txt", "b.txt"]);
    assert_eq!(
        backend.take_reads(),
        [PathBuf::from("/missing"), PathBuf::from("/old")]
    );
    assert_failure_shown(&state, cx, "/missing");

    // Writes that go on after the failure must not take the message away either.
    state.update(cx, |state, _| state.reload_entries_from_background());
    cx.run_until_parked();
    assert_failure_shown(&state, cx, "/missing");
    state.read_with(cx, |state, _| {
        assert_eq!(state.network_status, NetworkMountStatus::Connected)
    });

    state.update(cx, |state, _| state.reload_entries());
    cx.run_until_parked();
    state.read_with(cx, |state, _| assert_eq!(state.status_message, None));
}

fn assert_failure_shown(state: &Entity<AppState>, cx: &TestAppContext, path: &str) {
    state.read_with(cx, |state, _| {
        let status = state.status_message.as_deref().unwrap_or_default();
        assert!(
            status.starts_with(&format!("Cannot open {path}")),
            "status was {status:?}"
        );
    });
}

#[gpui::test]
fn a_cancelled_navigation_reloads_the_stale_folder(cx: &mut TestAppContext) {
    let (state, backend) = state_on_old_folder(cx);

    state.update(cx, |state, _| state.navigate_to(remote("/target")));
    read_without_delivering(cx, &backend, "/target");
    backend.set_folder("/old", &["a.txt", "b.txt"]);
    state.update(cx, |state, _| {
        state.reload_entries_from_background();
        state.cancel_load();
        // The banner that was just cancelled does not come back for the reload.
        assert_eq!(state.network_status, NetworkMountStatus::Connected);
    });
    cx.run_until_parked();

    assert_eq!(names(&state, cx), ["a.txt", "b.txt"]);
    assert_eq!(
        backend.take_reads(),
        [PathBuf::from("/target"), PathBuf::from("/old")]
    );
    state.read_with(cx, |state, _| {
        assert_eq!(state.network_status, NetworkMountStatus::Connected)
    });
}

#[gpui::test]
fn a_cancelled_reload_does_not_start_again(cx: &mut TestAppContext) {
    let (state, backend) = state_on_old_folder(cx);

    state.update(cx, |state, _| {
        state.reload_entries();
        state.cancel_load();
    });
    cx.run_until_parked();

    assert!(backend.take_reads().is_empty());
}

#[gpui::test]
fn opening_the_trash_does_not_reload_the_stale_folder(cx: &mut TestAppContext) {
    let (state, backend) = state_on_old_folder(cx);

    state.update(cx, |state, _| {
        state.navigate_to(remote("/target"));
        state.reload_entries_from_background();
        state.open_trash();
    });
    cx.run_until_parked();

    assert!(backend.take_reads().is_empty());
}

#[gpui::test]
fn a_stale_folder_reload_keeps_the_timeout_of_a_failed_navigation(cx: &mut TestAppContext) {
    let (state, backend) = state_on_old_folder(cx);
    backend.time_out("/slow");

    state.update(cx, |state, _| state.navigate_to(remote("/slow")));
    read_without_delivering(cx, &backend, "/slow");
    state.update(cx, |state, _| state.reload_entries_from_background());
    cx.run_until_parked();

    assert!(backend.was_read("/old"));
    assert_failure_shown(&state, cx, "/slow");
    state.read_with(cx, |state, _| {
        assert_eq!(state.network_status, NetworkMountStatus::TimedOut)
    });

    state.update(cx, |state, _| state.reload_entries());
    cx.run_until_parked();
    state.read_with(cx, |state, _| {
        assert_eq!(state.network_status, NetworkMountStatus::Connected)
    });
}

#[gpui::test]
fn a_failure_to_read_the_current_folder_is_reported_after_a_failed_navigation(
    cx: &mut TestAppContext,
) {
    let (state, backend) = state_on_old_folder(cx);
    state.update(cx, |state, _| state.navigate_to(remote("/missing")));
    cx.run_until_parked();
    assert_failure_shown(&state, cx, "/missing");

    backend.time_out("/old");
    state.update(cx, |state, _| state.reload_entries_from_background());
    cx.run_until_parked();

    assert_failure_shown(&state, cx, "/old");
    state.read_with(cx, |state, _| {
        assert_eq!(state.network_status, NetworkMountStatus::TimedOut)
    });

    // Once the folder can be read again, its own report has nothing left to say.
    backend.answer("/old");
    state.update(cx, |state, _| state.reload_entries_from_background());
    cx.run_until_parked();
    state.read_with(cx, |state, _| {
        assert_eq!(state.status_message, None);
        assert_eq!(state.network_status, NetworkMountStatus::Connected);
    });
}

#[gpui::test]
fn a_disconnected_folder_does_not_hide_why_a_navigation_failed(cx: &mut TestAppContext) {
    let (state, _backend) = state_on_old_folder(cx);
    let gone = std::env::temp_dir().join(format!("kwati_test_gone_{}", std::process::id()));

    state.update(cx, |state, _| {
        state.disconnect_profile("srv");
        state.navigate_to(Location::Local(gone.clone()));
        state.reload_entries();
    });
    cx.run_until_parked();

    assert_failure_shown(&state, cx, &gone.display().to_string());
}

#[gpui::test]
fn a_refresh_after_a_failed_navigation_keeps_a_newer_message(cx: &mut TestAppContext) {
    let (state, _backend) = state_on_old_folder(cx);

    state.update(cx, |state, _| state.navigate_to(remote("/missing")));
    cx.run_until_parked();
    // File operations refresh the folder first and report their result right after.
    state.update(cx, |state, _| {
        state.reload_entries();
        state.set_status("Failed to move to trash");
    });
    cx.run_until_parked();

    state.read_with(cx, |state, _| {
        assert_eq!(
            state.status_message.as_deref(),
            Some("Failed to move to trash")
        );
    });
}

#[gpui::test]
fn a_reload_dropped_by_a_failed_navigation_runs_afterwards(cx: &mut TestAppContext) {
    let (state, backend) = state_on_old_folder(cx);
    backend.set_folder("/old", &["a.txt", "b.txt"]);

    state.update(cx, |state, _| {
        state.reload_entries_from_background();
        state.navigate_to(remote("/missing"));
    });
    cx.run_until_parked();

    assert_eq!(names(&state, cx), ["a.txt", "b.txt"]);
    assert_eq!(
        backend.take_reads(),
        [PathBuf::from("/missing"), PathBuf::from("/old")]
    );
}

#[gpui::test]
fn a_refresh_during_a_failed_navigation_still_happens(cx: &mut TestAppContext) {
    let (state, backend) = state_on_old_folder(cx);

    state.update(cx, |state, _| {
        state.navigate_to(remote("/missing"));
        state.reload_entries();
    });
    backend.set_folder("/old", &["a.txt", "b.txt"]);
    cx.run_until_parked();

    assert_eq!(names(&state, cx), ["a.txt", "b.txt"]);
    assert_failure_shown(&state, cx, "/missing");
}

#[gpui::test]
fn navigating_to_the_same_folder_does_not_lose_a_change(cx: &mut TestAppContext) {
    let (state, backend) = state_on_old_folder(cx);

    state.update(cx, |state, _| state.navigate_to(remote("/old")));
    read_without_delivering(cx, &backend, "/old");
    backend.set_folder("/old", &["a.txt", "b.txt"]);
    state.update(cx, |state, _| state.reload_entries_from_background());
    cx.run_until_parked();

    assert_eq!(names(&state, cx), ["a.txt", "b.txt"]);
}

#[gpui::test]
fn a_navigation_to_a_disconnected_server_replaces_the_pending_one(cx: &mut TestAppContext) {
    for folder_changed in [false, true] {
        let (state, backend) = state_on_old_folder(cx);

        state.update(cx, |state, _| state.navigate_to(remote("/target")));
        read_without_delivering(cx, &backend, "/target");
        backend.set_folder("/old", &["a.txt", "b.txt"]);
        state.update(cx, |state, _| {
            if folder_changed {
                state.reload_entries_from_background();
            }
            state.navigate_to(Location::Remote {
                profile_id: "offline".into(),
                path: "/".into(),
            });
        });
        cx.run_until_parked();

        let expected: &[&str] = if folder_changed {
            &["a.txt", "b.txt"]
        } else {
            &["a.txt"]
        };
        assert_eq!(names(&state, cx), expected);
        state.read_with(cx, |state, _| {
            assert_eq!(state.current_location, remote("/old"));
            assert_eq!(
                state.status_message.as_deref(),
                Some("Not connected to this server")
            );
        });
    }
}

#[gpui::test]
fn disconnecting_does_not_reload_the_stale_folder(cx: &mut TestAppContext) {
    let (state, backend) = state_on_old_folder(cx);

    state.update(cx, |state, _| state.navigate_to(remote("/target")));
    read_without_delivering(cx, &backend, "/target");
    backend.take_reads();
    state.update(cx, |state, _| {
        state.reload_entries_from_background();
        state.disconnect_profile("srv");
    });
    cx.run_until_parked();

    assert!(backend.take_reads().is_empty());
    state.read_with(cx, |state, _| {
        assert_eq!(
            state.status_message.as_deref(),
            Some("Disconnected from Test Server")
        );
    });
}

#[gpui::test]
fn a_reload_owed_before_a_disconnect_is_forgotten(cx: &mut TestAppContext) {
    let (state, backend) = state_on_old_folder(cx);

    state.update(cx, |state, _| {
        state.navigate_to(remote("/target"));
        state.reload_entries_from_background();
        state.disconnect_profile("srv");
        connect(state, &backend);
        state.navigate_to(remote("/missing"));
    });
    cx.run_until_parked();

    assert_eq!(backend.take_reads(), [PathBuf::from("/missing")]);
}

/// Volume questions run on threads of their own, which the test executor does not wait for.
fn wait_until(
    state: &Entity<AppState>,
    cx: &mut TestAppContext,
    what: &str,
    reached: impl Fn(&AppState) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        cx.run_until_parked();
        if state.read_with(cx, |state, _| reached(state)) {
            return;
        }
        assert!(Instant::now() < deadline, "{what} never happened");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// A volume that answers only once the test releases it. Any other folder is on `others`.
struct SilentVolume {
    release: mpsc::Sender<()>,
    answered: Arc<AtomicUsize>,
}

fn state_with_silent_volume(
    cx: &mut TestAppContext,
    current: PathBuf,
    silent: PathBuf,
    kind: VolumeKind,
    others: VolumeKind,
) -> (Entity<AppState>, SilentVolume) {
    let (release, gate) = mpsc::channel::<()>();
    let gate = Mutex::new(gate);
    let answered = Arc::new(AtomicUsize::new(0));
    let answers = Arc::clone(&answered);
    let state = cx.new(|cx| {
        let mut state = AppState::new(Location::Local(current));
        state.set_volume_query_for_test(Arc::new(move |path: &Path| {
            if path != silent {
                return others;
            }
            let _ = gate.lock().unwrap().recv();
            answers.fetch_add(1, Ordering::SeqCst);
            kind
        }));
        state.never_watch_for_test();
        state.attach(cx);
        state
    });
    (state, SilentVolume { release, answered })
}

impl SilentVolume {
    /// Lets the question be answered, and gives an answer nobody waits for time to arrive.
    fn answer(&self, cx: &mut TestAppContext) {
        self.release.send(()).unwrap();
        while self.answered.load(Ordering::SeqCst) == 0 {
            std::thread::sleep(Duration::from_millis(1));
        }
        for _ in 0..10 {
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

/// The status at each change of the state from here on.
fn record_statuses(
    state: &Entity<AppState>,
    cx: &mut TestAppContext,
) -> Arc<Mutex<Vec<NetworkMountStatus>>> {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&seen);
    cx.update(|cx| {
        cx.observe(state, move |state, cx| {
            record.lock().unwrap().push(state.read(cx).network_status)
        })
        .detach()
    });
    seen
}

#[gpui::test]
fn a_silent_mount_does_not_block_the_next_navigation(cx: &mut TestAppContext) {
    let root = fixture("silent_mount");
    let (first, second) = (root.join("first"), root.join("second"));
    let (state, silent) = state_with_silent_volume(
        cx,
        root.clone(),
        first.clone(),
        VolumeKind::Network,
        VolumeKind::Local,
    );

    state.update(cx, |state, _| state.navigate_to(first.clone().into()));
    cx.run_until_parked();
    let seen = record_statuses(&state, cx);
    state.update(cx, |state, _| {
        assert_eq!(state.current_location, root.clone().into());
        state.navigate_to(second.clone().into());
    });
    wait_until(&state, cx, "the second navigation", |state| {
        state.current_location == Location::Local(second.clone())
    });

    silent.answer(cx);
    state.read_with(cx, |state, _| {
        assert_eq!(state.current_location, second.clone().into());
        assert_eq!(state.current_volume_kind(), Some(VolumeKind::Local));
        assert_eq!(state.network_status, NetworkMountStatus::Disconnected);
    });
    // Only the second folder opening is news, not the answer of either volume.
    assert_eq!(*seen.lock().unwrap(), [NetworkMountStatus::Disconnected]);
    let _ = std::fs::remove_dir_all(&root);
}

#[gpui::test]
fn a_folder_that_takes_long_to_answer_shows_it_until_it_opens(cx: &mut TestAppContext) {
    for (folder, answer, opens) in [
        ("second", VolumeKind::Local, true),
        ("gone", VolumeKind::Unknown, false),
    ] {
        let root = fixture("slow_volume");
        let target = root.join(folder);
        let (state, silent) =
            state_with_silent_volume(cx, root.clone(), target.clone(), answer, VolumeKind::Local);
        let seen = record_statuses(&state, cx);
        cx.update(|cx| {
            cx.observe(&state, |state, cx| {
                let state = state.read(cx);
                assert!(
                    state.network_status != NetworkMountStatus::Connecting
                        || !state.is_banner_about_network(),
                    "a folder not known to be on the network was announced as a share"
                );
            })
            .detach()
        });

        state.update(cx, |state, _| state.navigate_to(target.clone().into()));
        cx.run_until_parked();
        assert_eq!(*seen.lock().unwrap(), [], "a quick answer shows nothing");
        // The question reaches its thread through the executor, so only its answer is missing.
        cx.executor().advance_clock(Duration::from_millis(300));
        cx.run_until_parked();
        state.read_with(cx, |state, _| {
            assert_eq!(state.network_status, NetworkMountStatus::Connecting);
            assert!(!state.is_banner_about_network());
        });

        silent.answer(cx);
        wait_until(&state, cx, "the end of the navigation", |state| {
            state.network_status == NetworkMountStatus::Disconnected
        });
        state.read_with(cx, |state, _| {
            assert_eq!(state.current_location == target.clone().into(), opens);
        });
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[gpui::test]
fn a_cancelled_banner_stays_away_when_the_volume_answers(cx: &mut TestAppContext) {
    let root = fixture("cancelled_banner");
    let slow = root.join("first");
    // The open folder is on the network too, but no read of it finished yet.
    let (state, silent) = state_with_silent_volume(
        cx,
        root.clone(),
        slow.clone(),
        VolumeKind::Network,
        VolumeKind::Network,
    );
    state.update(cx, |state, _| state.navigate_to(slow.clone().into()));
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(300));
    cx.run_until_parked();

    let seen = record_statuses(&state, cx);
    state.update(cx, |state, cx| {
        assert_eq!(state.network_status, NetworkMountStatus::Connecting);
        state.reload_entries_from_background();
        state.cancel_load();
        cx.notify();
    });
    silent.answer(cx);
    wait_until(&state, cx, "the reload of the open folder", |state| {
        !state.entries.is_empty()
    });

    state.read_with(cx, |state, _| {
        assert_eq!(state.current_location, root.clone().into());
        assert_eq!(state.current_volume_kind(), Some(VolumeKind::Network));
        assert_eq!(state.network_status, NetworkMountStatus::Connected);
    });
    assert!(!seen
        .lock()
        .unwrap()
        .contains(&NetworkMountStatus::Connecting));
    let _ = std::fs::remove_dir_all(&root);
}

#[gpui::test]
fn a_folder_opens_when_its_volume_answers_after_the_listing_timeout(cx: &mut TestAppContext) {
    for (folder, opens) in [("second", true), ("gone", false)] {
        let root = fixture("late_volume");
        let target = root.join(folder);
        let (state, silent) = state_with_silent_volume(
            cx,
            root.clone(),
            target.clone(),
            VolumeKind::Network,
            VolumeKind::Local,
        );
        state.update(cx, |state, _| state.navigate_to(target.clone().into()));
        cx.run_until_parked();
        let timeout = state.read_with(cx, |state, _| state.list_timeout());
        cx.executor()
            .advance_clock(timeout + Duration::from_secs(2));
        cx.run_until_parked();

        silent.answer(cx);
        wait_until(&state, cx, "the end of the navigation", |state| {
            state.network_status != NetworkMountStatus::Connecting
        });
        state.read_with(cx, |state, _| {
            assert_ne!(state.network_status, NetworkMountStatus::TimedOut);
            assert_eq!(state.current_location == target.clone().into(), opens);
        });
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[gpui::test]
fn a_failed_navigation_leaves_the_volume_of_the_open_folder(cx: &mut TestAppContext) {
    let root = fixture("volume_of_open_folder");
    let gone = root.join("gone");
    let (state, silent) = state_with_silent_volume(
        cx,
        root.clone(),
        gone.clone(),
        VolumeKind::Local,
        VolumeKind::Network,
    );
    state.update(cx, |state, _| state.reload_entries());
    wait_until(&state, cx, "the first read", |state| {
        !state.entries.is_empty()
    });

    state.update(cx, |state, _| state.navigate_to(gone.into()));
    cx.run_until_parked();
    silent.answer(cx);
    wait_until(&state, cx, "the failure", |state| {
        state.status_message.is_some()
    });

    state.read_with(cx, |state, _| {
        assert_eq!(state.current_volume_kind(), Some(VolumeKind::Network));
        assert!(state.is_current_network_location());
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[gpui::test]
fn a_dropped_slow_folder_leaves_nothing_to_the_next_banner(cx: &mut TestAppContext) {
    let disconnect: fn(&mut AppState) = |state| state.disconnect_profile("srv");
    let open_unconnected: fn(&mut AppState) = |state| {
        state.navigate_to(Location::Remote {
            profile_id: "other".into(),
            path: "/".into(),
        })
    };
    for drop_load in [disconnect, open_unconnected] {
        let (state, _) = state_on_old_folder(cx);
        let (_release, gate) = mpsc::channel::<()>();
        let gate = Mutex::new(gate);
        state.update(cx, |state, _| {
            state.set_volume_query_for_test(Arc::new(move |_: &Path| {
                let _ = gate.lock().unwrap().recv();
                VolumeKind::Local
            }));
            state.navigate_to(std::env::temp_dir().join("kwati_slow").into());
        });
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_millis(300));
        cx.run_until_parked();

        state.update(cx, |state, _| {
            assert!(!state.is_banner_about_network());
            drop_load(state);
            assert_eq!(state.network_status, NetworkMountStatus::Disconnected);
            assert!(state.is_banner_about_network());
        });
    }
}

const IMPATIENT_CLICKS: usize = DEFAULT_MAX_ABANDONED + 1;

/// Navigates to `target` until its last question is refused for the ones given up on.
fn click_impatiently(state: &Entity<AppState>, cx: &mut TestAppContext, target: &Path) {
    for _ in 0..IMPATIENT_CLICKS {
        state.update(cx, |state, _| {
            state.navigate_to(target.to_path_buf().into())
        });
        cx.run_until_parked();
    }
}

fn pass_time(cx: &mut TestAppContext) {
    cx.executor().advance_clock(Duration::from_millis(100));
    cx.run_until_parked();
}

#[gpui::test]
fn a_folder_that_was_never_asked_is_not_reported_as_silent(cx: &mut TestAppContext) {
    let root = fixture("refused_clicks");
    let target = root.join("second");
    let (state, _silent) = state_with_silent_volume(
        cx,
        root.clone(),
        target.clone(),
        VolumeKind::Local,
        VolumeKind::Local,
    );
    click_impatiently(&state, cx, &target);
    for _ in 0..310 {
        pass_time(cx);
    }

    state.read_with(cx, |state, _| {
        assert_eq!(state.network_status, NetworkMountStatus::MountBusy);
        assert!(!state.is_banner_about_network());
        assert_eq!(state.current_location, root.clone().into());
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[gpui::test]
fn a_folder_clicked_again_and_again_opens_when_its_disk_wakes(cx: &mut TestAppContext) {
    let root = fixture("impatient_clicks");
    let target = root.join("second");
    let (state, sleeping) = state_with_silent_volume(
        cx,
        root.clone(),
        target.clone(),
        VolumeKind::Local,
        VolumeKind::Local,
    );
    click_impatiently(&state, cx, &target);
    for _ in 0..80 {
        pass_time(cx);
    }
    state.read_with(cx, |state, _| assert_eq!(state.status_message, None));

    for _ in 0..IMPATIENT_CLICKS {
        sleeping.release.send(()).unwrap();
    }
    for _ in 0..100 {
        pass_time(cx);
        std::thread::sleep(Duration::from_millis(2));
    }
    state.read_with(cx, |state, _| {
        assert_eq!(state.current_location, target.clone().into());
    });
    let _ = std::fs::remove_dir_all(&root);
}

/// Asks the volume of `path` a question that lasts until the sender it returns is dropped.
fn hold_question(path: &Path) -> (BoundedCall, mpsc::Sender<()>) {
    let (release, gate) = mpsc::channel::<()>();
    let question = move || {
        let _ = gate.recv();
    };
    (call_bounded(path, question, |()| ()).unwrap(), release)
}

#[gpui::test]
fn a_question_given_up_on_at_any_moment_does_not_refuse_the_next(cx: &mut TestAppContext) {
    // The last question is given up on after each number of steps of the navigation in turn.
    for steps in 0..20 {
        let root = fixture("given_up_meanwhile");
        let target = root.join("second");
        let (state, _silent) = state_with_silent_volume(
            cx,
            root.clone(),
            target.clone(),
            VolumeKind::Local,
            VolumeKind::Local,
        );
        let (mut calls, held): (Vec<_>, Vec<_>) = (0..DEFAULT_MAX_ABANDONED)
            .map(|_| hold_question(&target))
            .unzip();
        let last = calls.pop();
        drop(calls);

        state.update(cx, |state, _| state.navigate_to(target.clone().into()));
        for _ in 0..steps {
            cx.executor().tick();
        }
        drop(last);
        cx.run_until_parked();

        state.read_with(cx, |state, _| {
            assert_eq!(state.status_message, None, "after {steps} steps");
        });
        drop(held);
        wait_until(&state, cx, "the end of the held questions", |_| {
            !is_call_refused(&target)
        });
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// State started on `given`, whose volume is silent, before the disk said which folder that is.
fn state_started_on(cx: &mut TestAppContext, given: &Path) -> (Entity<AppState>, SilentVolume) {
    let (state, silent) = state_with_silent_volume(
        cx,
        given.to_path_buf(),
        given.to_path_buf(),
        VolumeKind::Local,
        VolumeKind::Local,
    );
    state.update(cx, |state, _| state.open_initial_folder());
    cx.run_until_parked();
    (state, silent)
}

#[gpui::test]
fn the_folder_given_at_startup_is_shown_before_its_disk_answers(cx: &mut TestAppContext) {
    let root = fixture("startup_folder");
    let given = root.join("second");
    let (state, silent) = state_started_on(cx, &given);
    state.read_with(cx, |state, _| {
        assert_eq!(state.current_location, given.clone().into());
        assert!(state.entries.is_empty());
    });

    drop(silent);
    wait_until(&state, cx, "the first listing", |state| {
        !state.entries.is_empty()
    });
    assert_eq!(names(&state, cx), ["inside.txt"]);
    state.read_with(cx, |state, _| {
        assert_eq!(state.current_location, given.clone().into());
        assert_eq!(state.history.entries(), [given.clone().into()]);
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[gpui::test]
fn a_path_given_at_startup_opens_the_folder_the_disk_resolves_it_to(cx: &mut TestAppContext) {
    let root = fixture("startup_resolved").canonicalize().unwrap();
    let second = root.join("second");
    std::os::unix::fs::symlink(&second, root.join("first/link")).unwrap();
    for (given, opened) in [
        (root.join("first/link/.."), &root),
        (second.join("inside.txt"), &second),
    ] {
        let (state, silent) = state_started_on(cx, &given);
        // A refresh meanwhile must not read the path as it was given.
        state.update(cx, |state, _| state.reload_entries());
        drop(silent);
        wait_until(&state, cx, "the first listing", |state| {
            !state.entries.is_empty()
        });
        state.read_with(cx, |state, _| {
            assert_eq!(state.current_location, opened.clone().into());
            assert_eq!(state.history.entries(), [opened.clone().into()]);
            assert_eq!(state.status_message, None);
        });
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[gpui::test]
fn a_startup_path_on_a_silent_disk_is_resolved_when_read_again(cx: &mut TestAppContext) {
    let root = fixture("startup_silent");
    let second = root.join("second");
    let (state, silent) = state_started_on(cx, &second.join("inside.txt"));
    cx.executor().advance_clock(Duration::from_millis(300));
    cx.run_until_parked();
    state.read_with(cx, |state, _| {
        assert_eq!(state.network_status, NetworkMountStatus::Connecting);
    });
    cx.executor().advance_clock(Duration::from_secs(30));
    cx.run_until_parked();
    state.read_with(cx, |state, _| {
        assert_eq!(state.network_status, NetworkMountStatus::TimedOut);
    });

    drop(silent);
    state.update(cx, |state, _| state.reload_entries());
    wait_until(&state, cx, "the listing", |state| !state.entries.is_empty());
    state.read_with(cx, |state, _| {
        assert_eq!(state.current_location, second.clone().into());
        assert_eq!(state.status_message, None);
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[gpui::test]
fn another_folder_opens_while_the_startup_one_does_not_answer(cx: &mut TestAppContext) {
    let root = fixture("startup_left");
    let (given, other) = (root.join("first"), root.join("second"));
    let (state, silent) = state_started_on(cx, &given);
    state.update(cx, |state, _| state.navigate_to(other.clone().into()));
    wait_until(&state, cx, "the other folder", |state| {
        state.current_location == other.clone().into()
    });

    silent.answer(cx);
    state.update(cx, |state, _| state.reload_entries());
    cx.run_until_parked();
    state.read_with(cx, |state, _| {
        assert_eq!(state.current_location, other.clone().into());
        assert_eq!(state.status_message, None);
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[gpui::test]
fn cancelling_the_wait_for_the_startup_folder_ends_it(cx: &mut TestAppContext) {
    let root = fixture("startup_cancelled");
    let (state, silent) = state_started_on(cx, &root.join("second"));
    cx.executor().advance_clock(Duration::from_millis(300));
    cx.run_until_parked();
    state.update(cx, |state, _| {
        assert_eq!(state.network_status, NetworkMountStatus::Connecting);
        state.cancel_load();
    });
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(31));
    cx.run_until_parked();
    state.read_with(cx, |state, _| {
        assert_eq!(state.network_status, NetworkMountStatus::Disconnected);
        assert_eq!(state.status_message, None);
    });

    drop(silent);
    state.update(cx, |state, _| state.reload_entries());
    wait_until(&state, cx, "the listing asked for again", |state| {
        !state.entries.is_empty()
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[gpui::test]
fn a_missing_typed_folder_does_not_lose_the_startup_one(cx: &mut TestAppContext) {
    let root = fixture("startup_typed");
    let second = root.join("second");
    let (state, silent) = state_started_on(cx, &second.join("inside.txt"));
    let _is_folder = state.update(cx, |state, _| state.open_typed_folder(root.join("missing")));
    drop(silent);
    wait_until(&state, cx, "the first listing", |state| {
        !state.entries.is_empty()
    });
    state.read_with(cx, |state, _| {
        assert_eq!(state.current_location, second.clone().into());
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[gpui::test]
fn a_remote_folder_opened_before_the_startup_one_answers_is_not_read_as_local(
    cx: &mut TestAppContext,
) {
    let root = fixture("startup_remote");
    let (state, _silent) = state_started_on(cx, &root.join("first"));
    let backend = Arc::new(RecordingBackend::default());
    backend.set_folder("/target", &["inside.txt"]);
    state.update(cx, |state, _| {
        connect(state, &backend);
        state.navigate_to(remote("/target"));
    });
    cx.run_until_parked();
    backend.take_reads();

    state.update(cx, |state, _| state.reload_entries());
    cx.run_until_parked();
    assert!(backend.was_read("/target"));
    state.read_with(cx, |state, _| {
        assert_eq!(state.current_location, remote("/target"));
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[gpui::test]
fn opening_the_trash_drops_the_check_of_a_typed_folder(cx: &mut TestAppContext) {
    let root = fixture("typed_then_trash");
    let typed = root.join("second");
    let (state, silent) = state_with_silent_volume(
        cx,
        root.clone(),
        typed.clone(),
        VolumeKind::Local,
        VolumeKind::Local,
    );
    let mut is_folder = state.update(cx, |state, _| state.open_typed_folder(typed));
    cx.run_until_parked();
    state.update(cx, |state, _| state.open_trash());

    silent.answer(cx);
    assert!(is_folder.try_recv().is_err());
    state.read_with(cx, |state, _| {
        assert!(state.trash_active);
        assert_eq!(state.current_location, root.clone().into());
    });
    let _ = std::fs::remove_dir_all(&root);
}

/// What the banner says from here on: the status, and whether it is about the network.
fn record_banner(
    state: &Entity<AppState>,
    cx: &mut TestAppContext,
) -> Arc<Mutex<Vec<(NetworkMountStatus, bool)>>> {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&seen);
    cx.update(|cx| {
        cx.observe(state, move |state, cx| {
            let state = state.read(cx);
            let shown = (state.network_status, state.is_banner_about_network());
            record.lock().unwrap().push(shown)
        })
        .detach()
    });
    seen
}

fn wait_out_the_volume(cx: &mut TestAppContext) {
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(300));
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(30));
    cx.run_until_parked();
}

#[gpui::test]
fn the_waiting_banner_names_the_network_once_the_volume_does(cx: &mut TestAppContext) {
    let root = fixture("late_network");
    let share = root.join("second");
    let (state, silent) = state_with_silent_volume(
        cx,
        root.clone(),
        share.clone(),
        VolumeKind::Network,
        VolumeKind::Local,
    );
    let seen = record_banner(&state, cx);
    state.update(cx, |state, _| state.navigate_to(share.clone().into()));
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(300));
    cx.run_until_parked();
    silent.answer(cx);
    wait_until(&state, cx, "the navigation", |state| {
        state.current_location == share.clone().into()
    });

    assert_eq!(
        *seen.lock().unwrap(),
        [
            (NetworkMountStatus::Connecting, false),
            (NetworkMountStatus::Connecting, true),
            (NetworkMountStatus::Connected, true),
        ]
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// State on `root`, read once with the answer `kind`, whose volume is silent from then on.
fn state_on_a_folder_gone_silent(
    cx: &mut TestAppContext,
    root: &Path,
    kind: VolumeKind,
) -> (Entity<AppState>, SilentVolume) {
    let (state, silent) =
        state_with_silent_volume(cx, root.to_path_buf(), root.to_path_buf(), kind, kind);
    state.update(cx, |state, _| state.reload_entries());
    cx.run_until_parked();
    silent.answer(cx);
    wait_until(&state, cx, "the first read", |state| {
        !state.entries.is_empty()
    });
    (state, silent)
}

#[gpui::test]
fn reading_a_known_local_folder_again_shows_no_banner(cx: &mut TestAppContext) {
    let root = fixture("known_local");
    let (state, _silent) = state_on_a_folder_gone_silent(cx, &root, VolumeKind::Local);
    let seen = record_banner(&state, cx);

    state.update(cx, |state, _| state.reload_entries());
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();

    assert_eq!(*seen.lock().unwrap(), []);
    let _ = std::fs::remove_dir_all(&root);
}

#[gpui::test]
fn a_known_share_that_goes_silent_is_still_a_share(cx: &mut TestAppContext) {
    let root = fixture("known_share");
    let (state, _silent) = state_on_a_folder_gone_silent(cx, &root, VolumeKind::Network);

    state.update(cx, |state, _| state.reload_entries());
    cx.run_until_parked();
    // The limit that the banner names, not the longer one of a disk that may be asleep.
    let limit = state.read_with(cx, |state, _| state.list_timeout());
    cx.executor().advance_clock(limit);
    cx.run_until_parked();

    state.read_with(cx, |state, _| {
        assert_eq!(state.network_status, NetworkMountStatus::TimedOut);
        assert!(state.is_banner_about_network());
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[gpui::test]
fn a_mount_named_in_the_table_is_on_the_network_without_an_answer(cx: &mut TestAppContext) {
    for answers in [false, true] {
        let root = fixture("named_share");
        let gone = root.join("gone");
        let (state, silent) = state_with_silent_volume(
            cx,
            root.clone(),
            gone.clone(),
            VolumeKind::Unknown,
            VolumeKind::Local,
        );
        state.update(cx, |state, _| {
            state.name_network_mount_for_test(gone.clone())
        });
        let seen = record_banner(&state, cx);

        state.update(cx, |state, _| state.navigate_to(gone.into()));
        if answers {
            cx.run_until_parked();
            cx.executor().advance_clock(Duration::from_millis(300));
            cx.run_until_parked();
            silent.answer(cx);
            wait_until(&state, cx, "the failure", |state| {
                state.status_message.is_some()
            });
        } else {
            wait_out_the_volume(cx);
        }

        let end = if answers {
            NetworkMountStatus::Disconnected
        } else {
            NetworkMountStatus::TimedOut
        };
        assert_eq!(
            *seen.lock().unwrap(),
            [(NetworkMountStatus::Connecting, true), (end, true)]
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[gpui::test]
fn a_silent_folder_is_not_a_share_while_a_server_connects(cx: &mut TestAppContext) {
    let root = fixture("silent_while_connecting");
    let slow = root.join("second");
    let (state, _silent) = state_with_silent_volume(
        cx,
        root.clone(),
        slow.clone(),
        VolumeKind::Local,
        VolumeKind::Local,
    );
    state.update(cx, |state, _| {
        state.connecting = Some("srv".into());
        state.navigate_to(slow.into());
    });
    wait_out_the_volume(cx);

    state.read_with(cx, |state, _| {
        assert_eq!(state.network_status, NetworkMountStatus::TimedOut);
        assert!(!state.is_banner_about_network());
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[gpui::test]
fn a_share_that_cannot_be_identified_is_connected_only_while_it_lists(cx: &mut TestAppContext) {
    let root = fixture("failing_share");
    let fails = Arc::new(AtomicBool::new(false));
    let is_failing = Arc::clone(&fails);
    let state = cx.new(|cx| {
        let mut state = AppState::new(Location::Local(root.clone()));
        state.set_volume_query_for_test(Arc::new(move |_: &Path| {
            if is_failing.load(Ordering::SeqCst) {
                VolumeKind::Unknown
            } else {
                VolumeKind::Network
            }
        }));
        state.never_watch_for_test();
        state.attach(cx);
        state
    });
    state.update(cx, |state, _| state.reload_entries());
    wait_until(&state, cx, "the first read", |state| {
        !state.entries.is_empty()
    });

    let kinds = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&kinds);
    cx.update(|cx| {
        cx.observe(&state, move |state, cx| {
            let kind = state.read(cx).current_volume_kind();
            seen.lock().unwrap().push(kind)
        })
        .detach()
    });
    fails.store(true, Ordering::SeqCst);
    std::fs::create_dir(root.join("made_later")).unwrap();
    state.update(cx, |state, _| state.reload_entries());
    wait_until(&state, cx, "the second read", |state| {
        state.entries.iter().any(|entry| entry.name == "made_later")
    });

    state.read_with(cx, |state, _| {
        assert_eq!(state.current_volume_kind(), Some(VolumeKind::Network));
        assert_eq!(state.network_status, NetworkMountStatus::Connected);
    });

    let kinds = std::mem::take(&mut *kinds.lock().unwrap());
    assert!(!kinds.is_empty());
    assert!(
        kinds.iter().all(|kind| *kind == Some(VolumeKind::Network)),
        "{kinds:?}"
    );

    std::fs::remove_dir_all(&root).unwrap();
    state.update(cx, |state, _| state.reload_entries());
    wait_until(&state, cx, "the failure", |state| {
        state.status_message.is_some()
    });
    state.read_with(cx, |state, _| {
        assert_eq!(state.network_status, NetworkMountStatus::Disconnected)
    });
}

#[gpui::test]
fn a_deleted_folder_does_not_disconnect_its_share(cx: &mut TestAppContext) {
    let root = fixture("deleted_on_share");
    let gone = root.join("gone");
    let (state, silent) = state_with_silent_volume(
        cx,
        root.clone(),
        gone.clone(),
        VolumeKind::Unknown,
        VolumeKind::Network,
    );
    state.update(cx, |state, _| {
        state.name_network_mount_for_test(root.clone());
        state.reload_entries();
    });
    wait_until(&state, cx, "the first read", |state| {
        state.network_status == NetworkMountStatus::Connected
    });

    state.update(cx, |state, _| state.navigate_to(gone.into()));
    cx.run_until_parked();
    silent.answer(cx);
    wait_until(&state, cx, "the failure", |state| {
        state.status_message.is_some()
    });

    state.read_with(cx, |state, _| {
        assert_eq!(state.network_status, NetworkMountStatus::Connected)
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[gpui::test]
fn a_share_that_was_not_identified_shows_the_banner_when_it_goes_silent(cx: &mut TestAppContext) {
    let root = fixture("unidentified_share");
    let (state, _silent) = state_on_a_folder_gone_silent(cx, &root, VolumeKind::Unknown);
    let seen = record_banner(&state, cx);

    state.update(cx, |state, _| {
        state.name_network_mount_for_test(root.clone());
        state.reload_entries();
    });
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(300));
    cx.run_until_parked();

    assert_eq!(
        *seen.lock().unwrap(),
        [(NetworkMountStatus::Connecting, true)]
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[gpui::test]
fn going_back_to_a_slow_local_folder_ends_the_banner_of_a_share(cx: &mut TestAppContext) {
    let root = fixture("back_from_share");
    let share = root.join("second");
    let is_silent = Arc::new(AtomicBool::new(false));
    let silent = Arc::clone(&is_silent);
    let (_release, gate) = mpsc::channel::<()>();
    let gate = Mutex::new(gate);
    let state = cx.new(|cx| {
        let mut state = AppState::new(Location::Local(root.clone()));
        state.set_volume_query_for_test(Arc::new(move |_: &Path| {
            if silent.load(Ordering::SeqCst) {
                let _ = gate.lock().unwrap().recv();
            }
            VolumeKind::Local
        }));
        state.name_network_mount_for_test(share.clone());
        state.never_watch_for_test();
        state.attach(cx);
        state
    });
    state.update(cx, |state, _| state.reload_entries());
    wait_until(&state, cx, "the first read", |state| {
        !state.entries.is_empty()
    });
    is_silent.store(true, Ordering::SeqCst);
    let seen = record_banner(&state, cx);

    for folder in [share, root.clone()] {
        state.update(cx, |state, _| state.navigate_to(folder.into()));
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_millis(300));
        cx.run_until_parked();
    }

    assert_eq!(
        *seen.lock().unwrap(),
        [
            (NetworkMountStatus::Connecting, true),
            (NetworkMountStatus::Connecting, false),
        ]
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[gpui::test]
fn a_share_mounted_over_a_known_local_folder_shows_the_banner(cx: &mut TestAppContext) {
    let root = fixture("mounted_over");
    let (state, _silent) = state_on_a_folder_gone_silent(cx, &root, VolumeKind::Local);
    let seen = record_banner(&state, cx);

    state.update(cx, |state, _| {
        state.name_network_mount_for_test(root.clone());
        state.reload_entries();
    });
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(300));
    cx.run_until_parked();

    assert_eq!(
        *seen.lock().unwrap(),
        [(NetworkMountStatus::Connecting, true)]
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// What the watchers of a test did, each on the thread that did it.
#[derive(Default)]
struct WatcherLog {
    started: Mutex<Vec<(PathBuf, VolumeKind, ThreadId)>>,
    stopped: Mutex<Vec<(PathBuf, ThreadId)>>,
    on_change: Mutex<Option<Box<dyn FnMut() + Send>>>,
    reads: AtomicUsize,
}

struct LoggedWatcher {
    folder: PathBuf,
    log: Arc<WatcherLog>,
}

impl Drop for LoggedWatcher {
    fn drop(&mut self) {
        let stopped = (self.folder.clone(), std::thread::current().id());
        self.log.stopped.lock().unwrap().push(stopped);
    }
}

impl WatcherLog {
    fn starts(&self, folder: &Path) -> usize {
        let started = self.started.lock().unwrap();
        started.iter().filter(|(path, ..)| path == folder).count()
    }

    fn stops(&self, folder: &Path) -> usize {
        let stopped = self.stopped.lock().unwrap();
        stopped.iter().filter(|(path, _)| path == folder).count()
    }
}

/// State in `current`, on a volume of `kind`, whose watchers report nothing by themselves and
/// call `starting` before they start.
fn state_with_logged_watchers(
    cx: &mut TestAppContext,
    current: PathBuf,
    kind: VolumeKind,
    starting: impl Fn(&Path) + Send + Sync + 'static,
) -> (Entity<AppState>, Arc<WatcherLog>) {
    let log = Arc::new(WatcherLog::default());
    let (reads, watchers) = (Arc::clone(&log), Arc::clone(&log));
    let state = cx.new(|cx| {
        let mut state = AppState::new(Location::Local(current));
        state.set_volume_query_for_test(Arc::new(move |_: &Path| {
            reads.reads.fetch_add(1, Ordering::SeqCst);
            kind
        }));
        state.set_watcher_factory_for_test(Arc::new(move |folder, kind, on_change| {
            let log = Arc::clone(&watchers);
            let start = (folder.to_path_buf(), kind, std::thread::current().id());
            log.started.lock().unwrap().push(start);
            starting(folder);
            *log.on_change.lock().unwrap() = Some(on_change);
            Some(Box::new(LoggedWatcher {
                folder: folder.to_path_buf(),
                log,
            }))
        }));
        state.attach(cx);
        state
    });
    (state, log)
}

/// Holds watchers of `folder` back until the sender it returns is dropped, for 10 s at most.
fn held_back(folder: PathBuf) -> (mpsc::Sender<()>, impl Fn(&Path) + Send + Sync + 'static) {
    let (release, gate) = mpsc::channel::<()>();
    let gate = Mutex::new(gate);
    let hold = move |path: &Path| {
        if path == folder {
            let _ = gate.lock().unwrap().recv_timeout(Duration::from_secs(10));
        }
    };
    (release, hold)
}

/// Gives what other threads sent, and nobody is known to wait for, time to be handled.
fn settle(cx: &mut TestAppContext) {
    for _ in 0..20 {
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[gpui::test]
fn the_watcher_lives_off_the_ui_thread(cx: &mut TestAppContext) {
    let root = fixture("watcher_thread");
    let (first, second) = (root.join("first"), root.join("second"));
    let (state, log) =
        state_with_logged_watchers(cx, root.clone(), VolumeKind::Network, |_: &Path| {});

    state.update(cx, |state, _| state.navigate_to(second.clone().into()));
    wait_until(&state, cx, "the start of the watcher", |_| {
        log.starts(&second) == 1
    });
    state.update(cx, |state, _| state.navigate_to(first.clone().into()));
    wait_until(&state, cx, "the end of the watcher", |_| {
        log.stops(&second) == 1
    });

    // The test executor runs everything on this thread, the shared background executor too.
    let ui = std::thread::current().id();
    let started = log.started.lock().unwrap();
    assert!(started.iter().all(|(_, _, thread)| *thread != ui));
    assert!(log.stopped.lock().unwrap().iter().all(|(_, t)| *t != ui));
    assert!(
        started
            .iter()
            .all(|(_, kind, _)| *kind == VolumeKind::Network),
        "the volume comes from the state"
    );
    drop(started);
    let _ = std::fs::remove_dir_all(&root);
}

#[gpui::test]
fn a_folder_of_unknown_volume_is_never_watched_as_local(cx: &mut TestAppContext) {
    for (is_named, expected) in [(true, VolumeKind::Network), (false, VolumeKind::Unknown)] {
        let root = fixture("unknown_volume");
        let second = root.join("second");
        let (state, log) =
            state_with_logged_watchers(cx, root.clone(), VolumeKind::Unknown, |_: &Path| {});
        let mount = if is_named {
            root.clone()
        } else {
            "/none".into()
        };
        state.update(cx, |state, _| {
            state.name_network_mount_for_test(mount);
            state.navigate_to(second.clone().into());
        });
        wait_until(&state, cx, "the start of the watcher", |_| {
            log.starts(&second) == 1
        });
        assert_eq!(log.started.lock().unwrap()[0].1, expected);
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[gpui::test]
fn a_late_watcher_is_discarded(cx: &mut TestAppContext) {
    let root = fixture("late_watcher");
    let (first, second) = (root.join("first"), root.join("second"));
    let (release, hold) = held_back(second.clone());
    let (state, log) = state_with_logged_watchers(cx, root.clone(), VolumeKind::Network, hold);

    state.update(cx, |state, _| state.navigate_to(second.clone().into()));
    wait_until(&state, cx, "the folder to open", |state| {
        state.current_location == second.clone().into() && log.starts(&second) == 1
    });
    assert!(
        log.on_change.lock().unwrap().is_none(),
        "the folder opened only after its watcher had started"
    );
    state.update(cx, |state, _| state.reload_entries());
    settle(cx);
    assert_eq!(log.starts(&second), 1, "a reload asked for another watcher");

    state.update(cx, |state, _| state.navigate_to(first.clone().into()));
    wait_until(&state, cx, "the watcher of the next folder", |_| {
        log.on_change.lock().unwrap().is_some()
    });
    settle(cx);
    let reads = log.reads.load(Ordering::SeqCst);
    // The folder left behind changed while its watcher was starting.
    std::fs::write(second.join("late.txt"), "x").unwrap();
    drop(release);
    wait_until(&state, cx, "the end of the late watcher", |_| {
        log.stops(&second) == 1
    });
    (log.on_change.lock().unwrap().as_mut().unwrap())();
    settle(cx);

    assert_eq!(log.stops(&first), 0);
    assert_eq!(log.reads.load(Ordering::SeqCst), reads);
    state.read_with(cx, |state, _| {
        assert_eq!(state.current_location, first.clone().into());
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[gpui::test]
fn changes_before_the_watcher_are_not_lost(cx: &mut TestAppContext) {
    let root = fixture("change_before_watcher");
    let second = root.join("second");
    let (state, log) =
        state_with_logged_watchers(cx, root.clone(), VolumeKind::Network, |folder: &Path| {
            // Clear of the clock tick in which the fixture was made.
            std::thread::sleep(Duration::from_millis(30));
            std::fs::write(folder.join("created.txt"), "x").unwrap();
        });

    state.update(cx, |state, _| state.navigate_to(second.clone().into()));
    wait_until(&state, cx, "the listing of the new file", |state| {
        state.entries.len() == 2
    });
    settle(cx);
    assert_eq!(log.reads.load(Ordering::SeqCst), 2, "one reload is enough");
    assert_eq!(log.starts(&second), 1);
    let _ = std::fs::remove_dir_all(&root);
}

/// Makes the volume of `folder`, and of what it holds, answer only once the sender it returns is
/// dropped, from the question after the first `answered` on. Counts them. Each message sent lets
/// one answer through.
fn silence_volume(
    state: &Entity<AppState>,
    cx: &mut TestAppContext,
    folder: PathBuf,
    kind: VolumeKind,
    answered: usize,
) -> (mpsc::Sender<()>, Arc<AtomicUsize>) {
    let (release, gate) = mpsc::channel::<()>();
    let gate = Mutex::new(gate);
    let asked = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&asked);
    let query = move |path: &Path| {
        if path.starts_with(&folder) && count.fetch_add(1, Ordering::SeqCst) >= answered {
            let _ = gate.lock().unwrap().recv_timeout(Duration::from_secs(10));
        }
        kind
    };
    state.update(cx, |state, _| {
        state.set_volume_query_for_test(Arc::new(query))
    });
    (release, asked)
}

#[gpui::test]
fn catching_up_with_the_watcher_shows_only_how_it_ended(cx: &mut TestAppContext) {
    for ending in ["read", "asked by the user", "timed out"] {
        let root = fixture("quiet_catch_up");
        let second = root.join("second");
        let (state, _log) =
            state_with_logged_watchers(cx, root.clone(), VolumeKind::Network, |folder: &Path| {
                std::thread::sleep(Duration::from_millis(30));
                std::fs::write(folder.join("created.txt"), "x").unwrap();
            });
        let (release, asked) = silence_volume(&state, cx, second.clone(), VolumeKind::Network, 1);
        state.update(cx, |state, _| state.navigate_to(second.clone().into()));
        wait_until(&state, cx, "the read that catches up", |_| {
            asked.load(Ordering::SeqCst) == 2
        });
        state.read_with(cx, |state, _| {
            assert_eq!(state.current_location, second.clone().into());
            assert_eq!(state.network_status, NetworkMountStatus::Connected);
        });

        let (status, items) = match ending {
            "read" => (NetworkMountStatus::Connected, 2),
            "asked by the user" => {
                state.update(cx, |state, _| {
                    state.reload_entries();
                    assert_eq!(state.network_status, NetworkMountStatus::Connecting);
                });
                (NetworkMountStatus::Connected, 2)
            }
            _ => {
                cx.executor().advance_clock(Duration::from_secs(30));
                (NetworkMountStatus::TimedOut, 1)
            }
        };
        if status == NetworkMountStatus::Connected {
            drop(release);
        }
        wait_until(&state, cx, ending, |state| {
            state.network_status == status && state.entries.len() == items
        });
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// State in the folder `second` of `root`, whose watcher starts only once the sender is dropped.
fn state_before_its_watcher(
    cx: &mut TestAppContext,
    root: &Path,
    kind: VolumeKind,
) -> (Entity<AppState>, Arc<WatcherLog>, mpsc::Sender<()>) {
    let second = root.join("second");
    let (start, hold) = held_back(second.clone());
    let (state, log) = state_with_logged_watchers(cx, root.to_path_buf(), kind, hold);
    state.update(cx, |state, _| state.navigate_to(second.clone().into()));
    wait_until(&state, cx, "the start of the watcher", |_| {
        log.starts(&second) == 1
    });
    (state, log, start)
}

#[gpui::test]
fn catching_up_does_not_silence_a_reload_it_replaces(cx: &mut TestAppContext) {
    // The banner of either folder comes only after 300 ms. The local one is now a mount point.
    for (kind, user_reloads) in [
        (VolumeKind::Unknown, true),
        (VolumeKind::Unknown, false),
        (VolumeKind::Local, true),
        (VolumeKind::Local, false),
    ] {
        let root = fixture("catch_up_in_reload");
        let second = root.join("second");
        let (state, _log, start) = state_before_its_watcher(cx, &root, kind);

        let (_release, asked) = silence_volume(&state, cx, second.clone(), kind, 0);
        if kind == VolumeKind::Local {
            state.update(cx, |state, _| {
                state.name_network_mount_for_test(root.clone())
            });
        }
        if user_reloads {
            state.update(cx, |state, _| state.reload_entries());
            wait_until(&state, cx, "the reload", |_| {
                asked.load(Ordering::SeqCst) == 1
            });
        }
        std::thread::sleep(Duration::from_millis(30));
        std::fs::write(second.join("created.txt"), "x").unwrap();
        drop(start);
        wait_until(&state, cx, "the read that catches up", |_| {
            asked.load(Ordering::SeqCst) == 1 + usize::from(user_reloads)
        });
        cx.executor().advance_clock(Duration::from_millis(300));
        cx.run_until_parked();
        state.read_with(cx, |state, _| {
            let is_shown = state.network_status == NetworkMountStatus::Connecting;
            assert_eq!(is_shown, user_reloads, "{kind:?}");
        });
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[gpui::test]
fn a_catch_up_put_off_by_a_navigation_leaves_its_banner(cx: &mut TestAppContext) {
    let root = fixture("catch_up_in_navigation");
    let (first, second) = (root.join("first"), root.join("second"));
    let (state, log, start) = state_before_its_watcher(cx, &root, VolumeKind::Network);

    let (release, asked) = silence_volume(&state, cx, first.clone(), VolumeKind::Network, 0);
    std::fs::write(second.join("created.txt"), "x").unwrap();
    state.update(cx, |state, _| state.navigate_to(first.clone().into()));
    wait_until(&state, cx, "the navigation", |_| {
        asked.load(Ordering::SeqCst) == 1
    });
    drop(start);
    wait_until(&state, cx, "the watcher to be ready", |_| {
        log.on_change.lock().unwrap().is_some()
    });
    settle(cx);
    cx.executor().advance_clock(Duration::from_millis(300));
    cx.run_until_parked();
    state.read_with(cx, |state, _| {
        assert_eq!(state.current_location, second.clone().into());
        assert_eq!(state.network_status, NetworkMountStatus::Connecting);
    });

    drop(release);
    wait_until(&state, cx, "the end of the navigation", |state| {
        state.current_location == first.clone().into()
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[gpui::test]
fn a_reload_put_off_by_a_navigation_is_shown_unless_it_only_catches_up(cx: &mut TestAppContext) {
    let all_requests: [(&[&str], bool); 6] = [
        (&["catch-up"], false),
        (&["catch-up", "change"], true),
        (&["change", "catch-up"], true),
        (&["catch-up", "user"], true),
        (&["user", "catch-up"], true),
        (&["interrupted reload", "catch-up"], true),
    ];
    // The folder known as local is now a mount point.
    let kinds = [VolumeKind::Network, VolumeKind::Unknown, VolumeKind::Local];
    let endings = ["fails", "stays in the folder", "is cancelled"];
    for (kind, ending) in kinds
        .iter()
        .flat_map(|kind| endings.map(|ending| (*kind, ending)))
    {
        for (requests, is_asked) in all_requests {
            let root = fixture("put_off_reload");
            let second = root.join("second");
            let (state, log, start) = state_before_its_watcher(cx, &root, kind);
            let mut start = Some(start);
            std::thread::sleep(Duration::from_millis(30));
            std::fs::write(second.join("created.txt"), "x").unwrap();

            let target = match ending {
                "stays in the folder" => second.clone(),
                _ => root.join("missing"),
            };
            let (release, asked) = silence_volume(&state, cx, root.clone(), kind, 0);
            if kind == VolumeKind::Local {
                state.update(cx, |state, _| {
                    state.name_network_mount_for_test(root.clone())
                });
            }
            state.update(cx, |state, _| {
                if requests[0] == "interrupted reload" {
                    state.reload_entries();
                }
                state.navigate_to(target.into());
            });
            wait_until(&state, cx, "the navigation", |_| {
                asked.load(Ordering::SeqCst) == 1
            });
            for request in requests {
                match *request {
                    "catch-up" => {
                        start = None;
                        wait_until(&state, cx, "the watcher to be ready", |_| {
                            log.on_change.lock().unwrap().is_some()
                        });
                        settle(cx);
                    }
                    "change" => state.update(cx, |state, _| state.reload_entries_from_background()),
                    "user" => state.update(cx, |state, _| state.reload_entries()),
                    _ => {}
                }
            }

            settle(cx);
            let questions = asked.load(Ordering::SeqCst);
            if ending == "is cancelled" {
                state.update(cx, |state, _| state.cancel_load());
            } else {
                (0..questions).for_each(|_| release.send(()).unwrap());
            }
            wait_until(&state, cx, "the reload", |_| {
                asked.load(Ordering::SeqCst) == questions + 1
            });
            cx.executor().advance_clock(Duration::from_millis(300));
            cx.run_until_parked();
            state.read_with(cx, |state, _| {
                assert_eq!(state.current_location, second.clone().into());
                assert_eq!(
                    state.network_status == NetworkMountStatus::Connecting,
                    is_asked && ending != "is cancelled",
                    "{kind:?}: {requests:?}, and the navigation {ending}"
                );
            });

            drop(release);
            wait_until(&state, cx, "the listing of the new file", |state| {
                state.entries.len() == 2
            });
            drop(start);
            let _ = std::fs::remove_dir_all(&root);
        }
    }
}

#[gpui::test]
fn catching_up_does_not_bring_back_a_cancelled_banner(cx: &mut TestAppContext) {
    let root = fixture("catch_up_after_cancel");
    let second = root.join("second");
    let (state, _log, start) = state_before_its_watcher(cx, &root, VolumeKind::Network);
    std::thread::sleep(Duration::from_millis(30));
    std::fs::write(second.join("created.txt"), "x").unwrap();

    let (release, asked) = silence_volume(&state, cx, second.clone(), VolumeKind::Network, 0);
    state.update(cx, |state, _| {
        state.navigate_to(root.join("first").into());
        state.reload_entries_from_background();
        state.cancel_load();
    });
    wait_until(&state, cx, "the reload after the cancelled one", |_| {
        asked.load(Ordering::SeqCst) == 1
    });
    drop(start);
    wait_until(&state, cx, "the read that catches up", |_| {
        asked.load(Ordering::SeqCst) == 2
    });
    cx.executor().advance_clock(Duration::from_millis(300));
    cx.run_until_parked();
    state.read_with(cx, |state, _| {
        assert_eq!(state.network_status, NetworkMountStatus::Connected);
    });

    drop(release);
    wait_until(&state, cx, "the listing of the new file", |state| {
        state.entries.len() == 2
    });
    let _ = std::fs::remove_dir_all(&root);
}

/// Opening a folder to change its times works on Unix only.
#[cfg(unix)]
#[gpui::test]
fn a_folder_time_that_does_not_move_hides_no_change(cx: &mut TestAppContext) {
    // The root of a FAT drive always says the epoch. The other is a time in whole seconds, too
    // recent to tell two changes apart: up to a second ahead, so that a slow run finds it so.
    let now = UNIX_EPOCH.elapsed().unwrap().as_secs();
    let recent = UNIX_EPOCH + Duration::from_secs(now + 1);
    for time in [UNIX_EPOCH, recent] {
        let root = fixture("fixed_folder_time");
        let second = root.join("second");
        let set_time = move |folder: &Path| {
            let folder = std::fs::File::open(folder).unwrap();
            folder.set_modified(time).unwrap();
        };
        set_time(&second);
        let (state, log) = state_with_logged_watchers(
            cx,
            root.clone(),
            VolumeKind::Local,
            move |folder: &Path| {
                std::fs::write(folder.join("created.txt"), "x").unwrap();
                set_time(folder);
            },
        );

        state.update(cx, |state, _| state.navigate_to(second.clone().into()));
        wait_until(&state, cx, "the listing of the new file", |state| {
            state.entries.len() == 2
        });
        settle(cx);
        assert_eq!(log.reads.load(Ordering::SeqCst), 2, "one reload is enough");

        // Nor does each later reload ask for one more.
        (log.on_change.lock().unwrap().as_mut().unwrap())();
        settle(cx);
        assert_eq!(log.reads.load(Ordering::SeqCst), 3);
        assert_eq!(log.starts(&second), 1);
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[gpui::test]
fn a_folder_that_did_not_change_is_not_read_again(cx: &mut TestAppContext) {
    let root = fixture("unchanged_before_watcher");
    let second = root.join("second");
    let (state, log) =
        state_with_logged_watchers(cx, root.clone(), VolumeKind::Network, |_: &Path| {});
    let seen = record_statuses(&state, cx);

    state.update(cx, |state, _| state.navigate_to(second.clone().into()));
    wait_until(&state, cx, "the start of the watcher", |_| {
        log.on_change.lock().unwrap().is_some()
    });
    settle(cx);
    assert_eq!(log.reads.load(Ordering::SeqCst), 1);
    assert_eq!(
        seen.lock().unwrap().last(),
        Some(&NetworkMountStatus::Connected)
    );

    // A change that alters nothing shown reads the folder, and leaves the last arrival alone.
    (log.on_change.lock().unwrap().as_mut().unwrap())();
    wait_until(&state, cx, "the reload", |_| {
        log.reads.load(Ordering::SeqCst) == 2
    });
    settle(cx);
    state.read_with(cx, |state, _| {
        assert_eq!(state.last_arrival, NavigationDirection::Visit);
        assert_eq!(state.last_change_origin, EntryChangeOrigin::WatcherOrPoll);
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[gpui::test]
fn watchers_that_never_start_do_not_pile_up(cx: &mut TestAppContext) {
    let root = fixture("stuck_watchers");
    let (first, second) = (root.join("first"), root.join("second"));
    let (release, hold) = held_back(first.clone());
    let (state, log) = state_with_logged_watchers(cx, root.clone(), VolumeKind::Network, hold);

    for visit in 1..=DEFAULT_MAX_ABANDONED + 2 {
        state.update(cx, |state, _| state.navigate_to(first.clone().into()));
        wait_until(&state, cx, "the stuck folder to open", |state| {
            state.current_location == first.clone().into()
                && log.starts(&first) >= visit.min(DEFAULT_MAX_ABANDONED)
        });
        settle(cx);
        assert_eq!(log.starts(&first), visit.min(DEFAULT_MAX_ABANDONED));
        if visit <= DEFAULT_MAX_ABANDONED + 1 {
            state.update(cx, |state, _| state.navigate_to(second.clone().into()));
            wait_until(&state, cx, "the watcher of the other folder", |_| {
                log.starts(&second) == visit
            });
        }
    }

    let reads = log.reads.load(Ordering::SeqCst);
    drop(release);
    wait_until(&state, cx, "the stuck watchers to end", |_| {
        log.stops(&first) == DEFAULT_MAX_ABANDONED
    });
    cx.executor().advance_clock(Duration::from_secs(1));
    wait_until(&state, cx, "the watcher that had to wait", |_| {
        log.starts(&first) == DEFAULT_MAX_ABANDONED + 1
    });
    // An edit inside a file, missed meanwhile, would not show in the time of the folder.
    wait_until(&state, cx, "the reload after the wait", |_| {
        log.reads.load(Ordering::SeqCst) == reads + 1
    });
    let _ = std::fs::remove_dir_all(&root);
}
