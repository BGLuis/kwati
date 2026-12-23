use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{AppContext as _, Entity, TestAppContext};
use kwati_core::{
    call_bounded, is_call_refused, AuthMethod, Backend, BackendError, BoundedCall,
    ConnectionProfile, Entry, Listing, Location, Protocol, ReconnectingBackend, RetryPolicy,
    VolumeKind, DEFAULT_MAX_ABANDONED,
};
use kwati_gui::state::{AppState, NetworkMountStatus};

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
