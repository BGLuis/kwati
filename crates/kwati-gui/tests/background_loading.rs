use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{AppContext as _, Entity, TestAppContext};
use kwati_core::{
    AuthMethod, Backend, BackendError, ConnectionProfile, Entry, Listing, Location, Protocol,
    ReconnectingBackend, RetryPolicy,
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
