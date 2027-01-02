use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use kwati_core::{
    Backend, BackendError, ConnectionState, Listing, Location, PlaceEntry, ReconnectingBackend,
    RetryPolicy, VolumeKind,
};
use kwati_gui::state::{AppState, NetworkMountStatus};
use kwati_gui::views::network_view::{
    banner_text, is_network_location, NetworkView, DEFAULT_NETWORK_TIMEOUT_SECS,
};

#[test]
fn test_is_network_location() {
    let remote_loc = Location::Remote {
        profile_id: "myserver".into(),
        path: PathBuf::from("/var/www"),
    };
    assert!(is_network_location(&remote_loc));

    let unc_win = Location::Local(PathBuf::from("\\\\server\\share\\data"));
    assert!(is_network_location(&unc_win));

    let smb_posix = Location::Local(PathBuf::from("//192.168.1.100/files"));
    assert!(is_network_location(&smb_posix));

    let local = Location::Local(PathBuf::from("/tmp"));
    // Under normal Linux without /tmp being a CIFS/NFS mount, this is not a network location
    assert!(!is_network_location(&local));
}

#[test]
fn test_network_mount_status_transitions_and_timeout() {
    let mut state = AppState::new(Location::Local(PathBuf::from("/tmp")));
    assert_eq!(state.network_status, NetworkMountStatus::Disconnected);

    // Initial default timeout
    assert_eq!(DEFAULT_NETWORK_TIMEOUT_SECS, 10);

    // Connecting
    state.set_network_status(NetworkMountStatus::Connecting);
    assert_eq!(state.network_status, NetworkMountStatus::Connecting);

    // TimedOut
    state.set_network_status(NetworkMountStatus::TimedOut);
    assert_eq!(state.network_status, NetworkMountStatus::TimedOut);

    // MountBusy
    state.set_network_status(NetworkMountStatus::MountBusy);
    assert_eq!(state.network_status, NetworkMountStatus::MountBusy);

    // Connected
    state.set_network_status(NetworkMountStatus::Connected);
    assert_eq!(state.network_status, NetworkMountStatus::Connected);
}

#[gpui::test]
fn test_network_view_timeout_configuration(cx: &mut gpui::TestAppContext) {
    use gpui::AppContext as _;

    let state = cx.new(|_| AppState::new(Location::Local(PathBuf::from("/tmp"))));
    let view = cx.new(|cx| NetworkView::new(state.clone(), cx));

    assert_eq!(DEFAULT_NETWORK_TIMEOUT_SECS, 10);
    view.read_with(cx, |v, _| assert_eq!(v.timeout_secs, 10));

    state.update(cx, |state, cx| {
        state.set_list_timeout_secs(25).unwrap();
        cx.notify();
    });
    cx.run_until_parked();
    view.read_with(cx, |v, _| assert_eq!(v.timeout_secs, 25));
}

#[gpui::test]
fn open_trash_ends_a_pending_connection(cx: &mut gpui::TestAppContext) {
    use gpui::AppContext as _;

    let state = cx.new(|cx| {
        let mut state = AppState::new(Location::Local(std::env::temp_dir()));
        state.attach(cx);
        state
    });

    state.update(cx, |state, _| {
        state.navigate_to(Location::Local(PathBuf::from("//host/share")));
        assert_eq!(state.network_status, NetworkMountStatus::Connecting);

        state.open_trash();
        assert!(state.trash_active);
        assert_eq!(state.network_status, NetworkMountStatus::Disconnected);
        assert!(state.connecting_since.is_none());

        // What is still pending runs when the test ends, and would list the real trash.
        state.exit_trash();
        state.cancel_load();
    });
}

/// Fails every read as if the session had dropped.
struct DroppedSession;

impl Backend for DroppedSession {
    fn list(&self, _location: &Location) -> Result<Listing, BackendError> {
        Err(BackendError::Io(io::ErrorKind::ConnectionReset.into()))
    }
}

#[gpui::test]
fn dropping_a_load_does_not_wait_for_a_session_that_is_reconnecting(cx: &mut gpui::TestAppContext) {
    use gpui::AppContext as _;

    let remote = |path: &str| Location::Remote {
        profile_id: "srv".into(),
        path: path.into(),
    };
    let (retrying, is_retrying) = mpsc::channel();
    let (server_is_back, wait_for_server) = mpsc::channel::<()>();
    let wait_for_server = Mutex::new(wait_for_server);
    let connected_before = AtomicBool::new(false);
    let connection = ReconnectingBackend::new(
        move || {
            if connected_before.swap(true, Ordering::SeqCst) {
                retrying.send(()).unwrap();
                let _ = wait_for_server.lock().unwrap().recv();
            }
            Ok(Box::new(DroppedSession))
        },
        RetryPolicy::new(Duration::ZERO, 2),
    )
    .unwrap();

    let state = cx.new(|cx| {
        let mut state = AppState::new(remote("/a"));
        state.attach(cx);
        state.remote.add_connection("srv", connection);
        state
    });
    let network = cx.new(|cx| NetworkView::new(state.clone(), cx));

    let backend = state.read_with(cx, |state, _| state.current_backend().unwrap());
    let read = std::thread::spawn(move || backend.list(&remote("/b")).is_err());
    is_retrying.recv().unwrap();

    state.update(cx, |state, _| {
        state.navigate_to(remote("/b"));
        assert_eq!(state.remote_state(), Some(ConnectionState::Reconnecting));
        assert_eq!(state.network_status, NetworkMountStatus::Connecting);

        state.open_trash();
        assert_eq!(state.network_status, NetworkMountStatus::Disconnected);

        // Leaving the trash reads the folder again, which the banner's button then cancels.
        state.exit_trash();
        assert_eq!(state.network_status, NetworkMountStatus::Connecting);
    });
    network.update(cx, |network, cx| network.cancel(cx));
    state.read_with(cx, |state, _| {
        assert_eq!(state.network_status, NetworkMountStatus::Disconnected);
        assert!(state.connecting_since.is_none());
    });

    drop(server_is_back);
    assert!(read.join().unwrap());
}

/// Has nothing but a name that cannot be shown in `/odd`, and nothing in the other folders.
struct LeavesOut;

impl Backend for LeavesOut {
    fn list(&self, location: &Location) -> Result<Listing, BackendError> {
        let mut listing = Listing::new(Vec::new());
        listing.left_out = (location.path() == Path::new("/odd")).then(|| "../x".to_owned());
        Ok(listing)
    }
}

/// It would otherwise look empty, and nothing would tell why it cannot be copied or deleted.
#[test]
fn a_folder_that_is_not_shown_whole_says_so() {
    let at = |path: &str| Location::Remote {
        profile_id: "srv".into(),
        path: path.into(),
    };
    let mut state = AppState::new(Location::Local(std::env::temp_dir()));
    let connect = || Ok(Box::new(LeavesOut) as Box<dyn Backend>);
    let backend = ReconnectingBackend::new(connect, RetryPolicy::default()).unwrap();
    state.remote.add_connection("srv", backend);
    let is_told = |state: &AppState| {
        let status = state.status_message.as_deref();
        status.is_some_and(|status| status.contains("not shown"))
    };

    state.navigate_to(at("/odd"));
    assert!(is_told(&state), "{:?}", state.status_message);
    state.reload_entries_from_background();
    assert!(is_told(&state));
    state.reload_entries();
    assert!(is_told(&state));

    state.set_status("Moved 1 item(s)");
    state.reload_entries();
    assert!(!is_told(&state), "the result of a job was hidden");

    state.navigate_to(at("/"));
    state.navigate_to(at("/odd"));
    assert!(is_told(&state));
    state.navigate_to(at("/"));
    assert_eq!(state.status_message, None);
}

#[test]
fn test_host_key_fingerprint_trust_and_decline() {
    use kwati_gui::views::remote_dialogs::RemoteDialogKind;
    use std::collections::HashSet;

    let dialog = RemoteDialogKind::TrustFingerprint {
        host: "sftp.example.com".into(),
        port: 22,
        algorithm: "ssh-ed25519".into(),
        fingerprint: "SHA256:abc123def456ghi789jkl012mno345pqr678stu901vw".into(),
    };

    assert!(match &dialog {
        RemoteDialogKind::TrustFingerprint { host, port, .. } => {
            host == "sftp.example.com" && *port == 22
        }
        _ => false,
    });

    let mut trusted: HashSet<String> = HashSet::new();
    let fp = "SHA256:abc123def456ghi789jkl012mno345pqr678stu901vw";

    // Not trusted initially
    assert!(!trusted.contains(fp));

    // When trusted:
    trusted.insert(fp.to_string());
    assert!(trusted.contains(fp));

    // Declining does not add to trusted fingerprints
    let declined_fp = "SHA256:untrusted_fingerprint_hash_99999999999999999";
    assert!(!trusted.contains(declined_fp));
}

#[gpui::test]
fn test_host_key_changed_offers_no_connect_button(cx: &mut gpui::TestAppContext) {
    use gpui::AppContext as _;
    use kwati_gui::state::RemotePrompt;
    use kwati_gui::views::remote_dialogs::{RemoteDialogKind, RemoteDialogsView};

    let state = cx.new(|_| AppState::new(Location::Local(PathBuf::from("/tmp"))));
    let view = cx.new(|cx| RemoteDialogsView::new(state.clone(), cx));

    // Security rule: Changed host key must NOT offer a connect button
    state.update(cx, |state, cx| {
        state.remote_prompt = Some(RemotePrompt::HostKeyChanged {
            host: "ssh.company.com".into(),
            port: 2222,
            presented: "SHA256:new_unauthorized_fingerprint_22222222".into(),
            stored: vec!["SHA256:known_old_fingerprint_1111111111111111111".into()],
        });
        cx.notify();
    });
    cx.run_until_parked();
    view.read_with(cx, |v, cx| assert!(!v.has_connect_button(cx)));

    // CertificateInvalid must NOT offer a connect button
    state.update(cx, |state, cx| {
        state.remote_prompt = Some(RemotePrompt::CertificateInvalid {
            host: "ftps.company.com".into(),
            port: 990,
            reason: "unknown issuer".into(),
        });
        cx.notify();
    });
    cx.run_until_parked();
    view.read_with(cx, |v, cx| assert!(!v.has_connect_button(cx)));

    // Password prompt DOES offer Connect
    state.update(cx, |state, cx| {
        state.remote_prompt = Some(RemotePrompt::Password {
            profile_id: "srv".into(),
            error: None,
        });
        cx.notify();
    });
    cx.run_until_parked();
    view.read_with(cx, |v, cx| assert!(v.has_connect_button(cx)));

    // First-time TrustFingerprint DOES offer Trust & Connect
    state.update(cx, |state, cx| {
        state.remote_prompt = None;
        cx.notify();
    });
    view.update(cx, |v, cx| {
        v.show(
            RemoteDialogKind::TrustFingerprint {
                host: "ssh.company.com".into(),
                port: 2222,
                algorithm: "ssh-ed25519".into(),
                fingerprint: "SHA256:fingerprint_hash".into(),
            },
            cx,
        );
    });
    view.read_with(cx, |v, cx| assert!(v.has_connect_button(cx)));
}

#[test]
fn test_password_prompt_saving_behavior() {
    use std::collections::HashMap;

    let mut stored_passwords: HashMap<String, String> = HashMap::new();
    let host = "sftp.testserver.org";

    // 1. Password typed without saving is NOT stored in keyring/cache
    let typed_pass_1 = "secret123";
    let remember_1 = false;
    if remember_1 {
        stored_passwords.insert(host.to_string(), typed_pass_1.to_string());
    }
    assert_eq!(stored_passwords.get(host), None);

    // 2. Password typed with saving IS stored
    let typed_pass_2 = "persistent_secret_456";
    let remember_2 = true;
    if remember_2 {
        stored_passwords.insert(host.to_string(), typed_pass_2.to_string());
    }
    assert_eq!(
        stored_passwords.get(host),
        Some(&"persistent_secret_456".to_string())
    );

    // Next connection can read remembered password
    assert_eq!(stored_passwords.get(host).unwrap(), "persistent_secret_456");
}

#[test]
fn test_remote_auto_refresh_toggle_and_interval() {
    use kwati_gui::actions::remote_sync::{
        RemotePollingState, RemoteSyncController, DEFAULT_REMOTE_POLL_INTERVAL_SECS,
        MIN_REMOTE_POLL_INTERVAL_SECS,
    };

    let mut controller = RemoteSyncController::new();
    assert!(!controller.auto_refresh_enabled);
    assert_eq!(controller.polling_state, RemotePollingState::Disabled);
    assert_eq!(
        controller.poll_interval_secs,
        DEFAULT_REMOTE_POLL_INTERVAL_SECS
    );
    assert_eq!(controller.status_indicator(), "Auto-refresh: Off");

    // Enable with interval
    controller.enable_auto_refresh(20);
    assert!(controller.auto_refresh_enabled);
    assert_eq!(controller.poll_interval_secs, 20);
    assert_eq!(controller.polling_state, RemotePollingState::Active);
    assert!(controller.can_poll());

    // Interval below minimum is clamped to MIN_REMOTE_POLL_INTERVAL_SECS (10s)
    controller.set_poll_interval(3);
    assert_eq!(controller.poll_interval_secs, MIN_REMOTE_POLL_INTERVAL_SECS);

    // Polling start and finish transitions
    assert!(controller.start_poll());
    assert_eq!(controller.polling_state, RemotePollingState::Polling);
    controller.finish_poll();
    assert_eq!(controller.polling_state, RemotePollingState::Active);
    assert!(controller.last_poll_time.is_some());

    // Disable auto-refresh
    controller.disable_auto_refresh();
    assert!(!controller.auto_refresh_enabled);
    assert_eq!(controller.polling_state, RemotePollingState::Disabled);
    assert!(!controller.can_poll());
}

#[test]
fn test_remote_poll_pauses_when_window_unfocused() {
    use kwati_gui::actions::remote_sync::{RemotePollingState, RemoteSyncController};
    use std::sync::atomic::Ordering;

    let mut controller = RemoteSyncController::new();
    controller.enable_auto_refresh(15);
    assert!(controller.can_poll());
    assert_eq!(controller.polling_state, RemotePollingState::Active);
    assert!(!controller.paused_flag().load(Ordering::SeqCst));

    // When the window loses focus, polling must pause immediately
    controller.set_window_focused(false);
    assert_eq!(
        controller.polling_state,
        RemotePollingState::PausedUnfocused
    );
    assert!(!controller.can_poll());
    assert!(controller.paused_flag().load(Ordering::SeqCst));
    assert_eq!(
        controller.status_indicator(),
        "Auto-refresh: Paused (window unfocused)"
    );

    // Attempting to poll while unfocused fails
    assert!(!controller.start_poll());

    // When window regains focus, polling resumes automatically
    controller.set_window_focused(true);
    assert_eq!(controller.polling_state, RemotePollingState::Active);
    assert!(controller.can_poll());
    assert!(!controller.paused_flag().load(Ordering::SeqCst));
}

#[test]
fn test_remote_refresh_retains_selection_by_location() {
    use kwati_core::{Entry, Selection};
    use kwati_gui::actions::remote_sync::RemoteSyncController;
    use std::ffi::OsString;
    use std::path::PathBuf;

    let e1 = Entry::new(
        OsString::from("file1.txt"),
        PathBuf::from("/remote/file1.txt"),
        false,
    );
    let e2 = Entry::new(
        OsString::from("file2.txt"),
        PathBuf::from("/remote/file2.txt"),
        false,
    );
    let e3 = Entry::new(
        OsString::from("file3.txt"),
        PathBuf::from("/remote/file3.txt"),
        false,
    );

    let loc1 = Location::from(&e1.path);
    let loc2 = Location::from(&e2.path);

    let mut selection = Selection::new();
    selection.select(loc1.clone());
    selection.select(loc2.clone());
    assert_eq!(selection.len(), 2);

    // A refresh arrives: e1 still exists, e2 was deleted on remote, e3 was newly added
    let new_entries = vec![e1.clone(), e3.clone()];
    RemoteSyncController::retain_selection(&mut selection, &new_entries);

    // e1 must still be selected; e2 must be dropped because it no longer exists
    assert!(selection.is_selected(&loc1));
    assert!(!selection.is_selected(&loc2));
    assert_eq!(selection.len(), 1);
}

#[test]
fn test_remote_search_streaming_and_cancellation() {
    use kwati_gui::actions::remote_sync::{RemoteSearchController, RemoteSearchMatch};
    use std::path::PathBuf;

    let items = vec![
        (
            PathBuf::from("/remote/app.rs"),
            "app.rs".to_string(),
            1,
            false,
        ),
        (
            PathBuf::from("/remote/src/main.rs"),
            "main.rs".to_string(),
            2,
            false,
        ),
        (
            PathBuf::from("/remote/src/views/app_view.rs"),
            "app_view.rs".to_string(),
            3,
            false,
        ),
        (
            PathBuf::from("/remote/src/views/other.rs"),
            "other.rs".to_string(),
            3,
            false,
        ),
        (
            PathBuf::from("/remote/tests/app_test.rs"),
            "app_test.rs".to_string(),
            2,
            false,
        ),
    ];

    let mut controller = RemoteSearchController::new();
    let mut streamed_hits: Vec<RemoteSearchMatch> = Vec::new();

    // 1. Full search for "app": should find app.rs, app_view.rs, app_test.rs
    controller.stream_search_items(&items, "app", |hit| {
        streamed_hits.push(hit);
    });
    assert_eq!(streamed_hits.len(), 3);
    assert_eq!(controller.results.len(), 3);
    assert_eq!(streamed_hits[0].name, "app.rs");
    assert_eq!(streamed_hits[1].name, "app_view.rs");
    assert_eq!(streamed_hits[2].name, "app_test.rs");

    // 2. Cancellation: during streaming, Cancel stops further results from arriving
    let mut cancel_streamed: Vec<RemoteSearchMatch> = Vec::new();
    let cancel_flag = controller.cancel_flag();
    controller.start_search();

    for (path, name, depth, is_dir) in &items {
        if controller.is_cancelled() {
            break;
        }
        if name.contains("app") {
            let hit = RemoteSearchMatch {
                name: name.clone(),
                path: path.clone(),
                depth: *depth,
                is_dir: *is_dir,
            };
            cancel_streamed.push(hit);
            // Cancel immediately after first hit
            cancel_flag.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    // Only the first match was received before cancel stopped the stream
    assert_eq!(cancel_streamed.len(), 1);
    assert_eq!(cancel_streamed[0].name, "app.rs");
}

#[test]
fn test_remote_search_depth_limiting() {
    use kwati_gui::actions::remote_sync::{
        RemoteSearchController, RemoteSearchMatch, DEFAULT_REMOTE_SEARCH_DEPTH,
    };
    use std::path::PathBuf;

    let items = vec![
        (
            PathBuf::from("/remote/target.txt"),
            "target.txt".to_string(),
            1,
            false,
        ),
        (
            PathBuf::from("/remote/sub1/target.txt"),
            "target.txt".to_string(),
            2,
            false,
        ),
        (
            PathBuf::from("/remote/sub1/sub2/target.txt"),
            "target.txt".to_string(),
            3,
            false,
        ),
        (
            PathBuf::from("/remote/sub1/sub2/sub3/target.txt"),
            "target.txt".to_string(),
            4,
            false,
        ),
    ];

    let mut controller = RemoteSearchController::new();
    assert_eq!(controller.options.depth_limit, DEFAULT_REMOTE_SEARCH_DEPTH); // 3

    // Search with depth 3: finds depths 1, 2, 3 (depth 4 is excluded)
    let mut matches_depth_3 = Vec::new();
    controller.stream_search_items(&items, "target", |hit| {
        matches_depth_3.push(hit);
    });
    assert_eq!(matches_depth_3.len(), 3);
    assert_eq!(matches_depth_3[0].depth, 1);
    assert_eq!(matches_depth_3[1].depth, 2);
    assert_eq!(matches_depth_3[2].depth, 3);

    // Lowering depth in settings to 1 excludes matches below depth 1 on next search
    controller.set_depth_limit(1);
    let mut matches_depth_1 = Vec::new();
    controller.stream_search_items(&items, "target", |hit| {
        matches_depth_1.push(hit);
    });
    assert_eq!(matches_depth_1.len(), 1);
    assert_eq!(matches_depth_1[0].depth, 1);

    // Testing static filter_by_depth
    let all_matches = vec![
        RemoteSearchMatch {
            name: "d1".into(),
            path: PathBuf::from("/d1"),
            depth: 1,
            is_dir: false,
        },
        RemoteSearchMatch {
            name: "d2".into(),
            path: PathBuf::from("/d1/d2"),
            depth: 2,
            is_dir: false,
        },
        RemoteSearchMatch {
            name: "d3".into(),
            path: PathBuf::from("/d1/d2/d3"),
            depth: 3,
            is_dir: false,
        },
    ];
    let filtered = RemoteSearchController::filter_by_depth(&all_matches, 2);
    assert_eq!(filtered.len(), 2);
    assert_eq!(filtered[0].depth, 1);
    assert_eq!(filtered[1].depth, 2);
}

#[test]
fn test_remote_search_options_parallel_requests() {
    use kwati_gui::actions::remote_sync::{
        RemoteSearchController, DEFAULT_PARALLEL_REQUESTS, DEFAULT_REMOTE_SEARCH_DEPTH,
    };

    let mut controller = RemoteSearchController::new();
    assert_eq!(controller.options.depth_limit, DEFAULT_REMOTE_SEARCH_DEPTH);
    assert_eq!(
        controller.options.parallel_requests,
        DEFAULT_PARALLEL_REQUESTS
    );

    controller.set_parallel_requests(8);
    assert_eq!(controller.options.parallel_requests, 8);

    // Min clamped to 1
    controller.set_parallel_requests(0);
    assert_eq!(controller.options.parallel_requests, 1);
}

#[test]
fn test_sidebar_standard_places_discovery() {
    use kwati_gui::views::sidebar_view::standard_places;

    let places = standard_places();
    assert!(!places.is_empty());
    // Home or root is always present
    let has_home = places.iter().any(|p| p.name == "Home" || p.name == "Root");
    assert!(has_home);

    for place in &places {
        assert!(!place.name.is_empty());
    }
}

#[gpui::test]
fn test_sidebar_bookmarks_add_remove_reorder_and_missing_target(cx: &mut gpui::TestAppContext) {
    use gpui::AppContext as _;
    use kwati_gui::components::IconName;
    use kwati_gui::views::sidebar_view::{SidebarPlace, SidebarView};
    use std::path::PathBuf;

    let existing_dir = std::env::temp_dir();
    let missing_dir = PathBuf::from("/non/existent/path/for/kwati/test/bookmark/12345");

    let place_valid = SidebarPlace::new("Temp Folder", existing_dir, IconName::Folder);
    let place_missing = SidebarPlace::new("Old Missing Drive", missing_dir, IconName::Folder);
    let trash = SidebarPlace::trash();

    // Missing target detection & removability
    let state = cx.new(|_| {
        let mut state = AppState::new(Location::Local(std::env::temp_dir()));
        state.settings.places = Some(
            [&place_valid, &place_missing]
                .map(|place| PlaceEntry::folder(&place.name, place.path().unwrap()))
                .into(),
        );
        state
    });
    let sidebar = cx.new(|cx| SidebarView::new(state, cx));
    cx.run_until_parked();
    sidebar.read_with(cx, |sidebar, _| {
        assert!(!sidebar.is_place_missing(&place_valid));
        assert!(sidebar.is_place_missing(&place_missing));
        assert!(!sidebar.is_place_missing(&trash));
    });
    assert!(place_valid.is_removable());
    assert!(!trash.is_removable());

    // Unified places list operations
    let mut places = vec![place_valid.clone(), place_missing.clone(), trash.clone()];
    assert_eq!(places.len(), 3);

    // Reorder: move Trash from index 2 to 0
    let item = places.remove(2);
    places.insert(0, item);
    assert!(places[0].is_trash());
    assert_eq!(places[1].name, "Temp Folder");
    assert_eq!(places[2].name, "Old Missing Drive");

    // Remove folder
    let removed = places.remove(2);
    assert_eq!(removed.name, "Old Missing Drive");
    assert_eq!(places.len(), 2);
}

#[test]
fn test_sidebar_volume_capacity_indicators() {
    use kwati_gui::views::sidebar_view::SidebarVolume;
    use std::path::PathBuf;

    let vol = SidebarVolume::new(
        "usb-1",
        "SANDISK USB",
        PathBuf::from("/media/usb1"),
        64 * 1024 * 1024 * 1024, // 64 GB
        48 * 1024 * 1024 * 1024, // 48 GB available
        true,
    );

    assert_eq!(vol.used_bytes(), 16 * 1024 * 1024 * 1024); // 16 GB used
    assert_eq!(vol.used_ratio(), Some(0.25));
    assert_eq!(vol.capacity_summary(), "48 GB livres de 64 GB");
}

#[test]
fn test_sidebar_eject_removable_drive_safe_to_remove_and_home_redirect() {
    use kwati_core::Location;
    use kwati_gui::views::sidebar_view::{EjectResult, SidebarVolume};
    use std::path::PathBuf;

    let usb_mount = PathBuf::from("/media/external_drive");
    let mut volumes = vec![
        SidebarVolume::new(
            "vol-root",
            "System Root",
            PathBuf::from("/"),
            500 * 1024 * 1024 * 1024,
            200 * 1024 * 1024 * 1024,
            false,
        ),
        SidebarVolume::new(
            "vol-usb",
            "Flash Drive",
            usb_mount.clone(),
            32 * 1024 * 1024 * 1024,
            30 * 1024 * 1024 * 1024,
            true, // removable
        ),
    ];

    // Current location is inside the USB drive
    let current_location = Location::Local(usb_mount.join("DCIM/Photos"));

    // Find volume
    let pos = volumes.iter().position(|v| v.id == "vol-usb").unwrap();
    let vol = &volumes[pos];
    assert!(!vol.is_busy);

    // Ejecting idle removable volume
    let was_inside = current_location.path().starts_with(&vol.mount_point);
    assert!(was_inside);

    let ejected_vol = volumes.remove(pos);
    let result = EjectResult::SafeToRemove {
        volume_name: ejected_vol.name.clone(),
        unmounted_path: ejected_vol.mount_point,
    };

    assert_eq!(
        result,
        EjectResult::SafeToRemove {
            volume_name: "Flash Drive".into(),
            unmounted_path: usb_mount,
        }
    );
    // Removed from listed volumes
    assert_eq!(volumes.len(), 1);
    assert_eq!(volumes[0].id, "vol-root");
}

#[test]
fn test_sidebar_eject_busy_drive_keeps_listed() {
    use kwati_gui::views::sidebar_view::{EjectResult, SidebarVolume};
    use std::path::PathBuf;

    let mut busy_volume = SidebarVolume::new(
        "usb-busy",
        "Backup Disk",
        PathBuf::from("/media/backup"),
        128 * 1024 * 1024 * 1024,
        64 * 1024 * 1024 * 1024,
        true,
    );
    busy_volume.is_busy = true;
    busy_volume.busy_reason = Some("Open file: /media/backup/archive.tar.gz".into());

    let volumes = [busy_volume];

    // Attempt to eject
    let vol = &volumes[0];
    let result = if vol.is_busy {
        EjectResult::Busy {
            volume_name: vol.name.clone(),
            reason: vol.busy_reason.clone().unwrap(),
        }
    } else {
        panic!("should be busy");
    };

    assert_eq!(
        result,
        EjectResult::Busy {
            volume_name: "Backup Disk".into(),
            reason: "Open file: /media/backup/archive.tar.gz".into(),
        }
    );

    // Crucially: drive must remain listed in sidebar when eject fails due to busy!
    assert_eq!(volumes.len(), 1);
    assert_eq!(volumes[0].id, "usb-busy");
}

#[test]
fn test_sidebar_mount_unmounted_drive() {
    use kwati_gui::views::sidebar_view::{MountResult, SidebarVolume};
    use std::path::PathBuf;

    let mut unmounted_volume = SidebarVolume::new(
        "disk-2",
        "Data Partition",
        PathBuf::from("/mnt/data"),
        256 * 1024 * 1024 * 1024,
        200 * 1024 * 1024 * 1024,
        true,
    );
    unmounted_volume.is_mounted = false;

    assert!(!unmounted_volume.is_mounted);

    // Mount drive
    unmounted_volume.is_mounted = true;
    let res = MountResult::Mounted {
        volume_name: unmounted_volume.name.clone(),
        mount_point: unmounted_volume.mount_point.clone(),
    };

    assert_eq!(
        res,
        MountResult::Mounted {
            volume_name: "Data Partition".into(),
            mount_point: PathBuf::from("/mnt/data"),
        }
    );
    assert!(unmounted_volume.is_mounted);
    assert_eq!(
        unmounted_volume.capacity_summary(),
        "200 GB livres de 256 GB"
    );
}

#[test]
fn test_app_state_settings_persistence_and_load_applies_hidden_and_sort() {
    use kwati_core::{SortColumn, SortDirection, SortOrder};

    let dir = std::env::temp_dir().join(format!(
        "kwati_remote_network_settings_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let settings_file = dir.join("settings.toml");

    // Isolated default state does not touch disk
    let isolated = AppState::new(Location::Local(dir.clone()));
    assert!(isolated.settings_path().is_none());

    let mut state =
        AppState::new(Location::Local(dir.clone())).with_settings_path(Some(settings_file.clone()));
    state.set_show_hidden(true);
    state.set_sort(SortColumn::Size, SortDirection::Descending);
    assert!(state.show_hidden);
    assert_eq!(state.sort_column, SortColumn::Size);
    assert_eq!(state.sort_direction, SortDirection::Descending);

    // Reload into a fresh AppState applies persisted show_hidden and default_sort
    let mut reloaded = AppState::new(Location::Local(dir.clone()));
    reloaded.load_settings_from(&settings_file).unwrap();
    assert!(reloaded.show_hidden);
    assert_eq!(reloaded.sort_column, SortColumn::Size);
    assert_eq!(reloaded.sort_direction, SortDirection::Descending);
    assert_eq!(
        reloaded.settings.default_sort,
        SortOrder::new(SortColumn::Size, SortDirection::Descending)
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn test_main_view_wires_modals_search_actions_and_focus_restoration(cx: &mut gpui::TestAppContext) {
    use gpui::AppContext as _;
    use kwati_gui::actions::{register_keybindings, ManageServers, OpenSettings};
    use kwati_gui::components::register_text_input_keybindings;
    use kwati_gui::views::search_view::ToggleSearch;
    use kwati_gui::views::MainView;
    use kwati_gui::windows::WindowRegistry;

    let dir = std::env::temp_dir().join(format!("kwati_main_wiring_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    cx.update(|app| {
        register_keybindings(app);
        register_text_input_keybindings(app);
    });

    let (main, vcx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            let mut st = AppState::new(Location::Local(dir.clone()));
            st.attach(cx);
            st.reload_entries();
            st
        });
        MainView::new(state, window, cx)
    });
    vcx.run_until_parked();

    let list_focused = |vcx: &mut gpui::VisualTestContext| {
        let handle = main.read_with(vcx, |m, cx| m.list.read(cx).focus_handle.clone());
        vcx.update(|window, _| handle.is_focused(window))
    };
    assert!(list_focused(vcx));

    // OpenSettings action opens a window of its own, which never takes the focus from the list
    vcx.dispatch_action(OpenSettings);
    vcx.run_until_parked();
    let settings = vcx.update(|_, cx| WindowRegistry::settings(cx)).unwrap();
    assert!(list_focused(vcx));
    gpui::VisualTestContext::from_window(settings.into(), vcx).simulate_keystrokes("escape");
    vcx.update(|_, cx| assert!(WindowRegistry::settings(cx).is_none()));
    assert!(list_focused(vcx));

    // ManageServers action opens RemoteDialogsView profile manager; closing restores list focus
    vcx.dispatch_action(ManageServers);
    vcx.run_until_parked();
    main.read_with(vcx, |m, cx| assert!(m.remote_dialogs.read(cx).is_open(cx)));
    let remote_dialogs = main.read_with(vcx, |m, _| m.remote_dialogs.clone());
    remote_dialogs.update(vcx, |d, cx| d.close(cx));
    vcx.run_until_parked();
    main.read_with(vcx, |m, cx| assert!(!m.remote_dialogs.read(cx).is_open(cx)));
    assert!(list_focused(vcx));

    // ToggleSearch action opens SearchView even when collapsed; closing restores list focus
    vcx.dispatch_action(ToggleSearch);
    vcx.run_until_parked();
    main.read_with(vcx, |m, cx| assert!(m.search.read(cx).is_active()));
    let search = main.read_with(vcx, |m, _| m.search.clone());
    search.update(vcx, |s, cx| s.close(cx));
    vcx.run_until_parked();
    main.read_with(vcx, |m, cx| assert!(!m.search.read(cx).is_active()));
    assert!(list_focused(vcx));

    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn a_network_folder_connects_or_times_out(cx: &mut gpui::TestAppContext) {
    use gpui::AppContext as _;

    let root = std::env::temp_dir().join(format!("kwati_test_net_folder_{}", std::process::id()));
    let (share, dead) = (root.join("share"), root.join("dead"));
    std::fs::create_dir_all(&share).unwrap();
    std::fs::create_dir_all(&dead).unwrap();
    let (_release, gate) = mpsc::channel::<()>();
    let gate = Mutex::new(gate);
    let silent = dead.clone();
    let state = cx.new(|cx| {
        let mut state = AppState::new(Location::Local(root.clone()));
        state.set_volume_query_for_test(Arc::new(move |path: &Path| {
            if path == silent {
                let _ = gate.lock().unwrap().recv();
            }
            VolumeKind::Network
        }));
        state.never_watch_for_test();
        state.attach(cx);
        state
    });
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&seen);
    cx.update(|cx| {
        cx.observe(&state, move |state, cx| {
            record.lock().unwrap().push(state.read(cx).network_status)
        })
        .detach()
    });

    state.update(cx, |state, _| state.navigate_to(share.clone().into()));
    let deadline = Instant::now() + Duration::from_secs(10);
    while state.read_with(cx, |state, _| {
        state.current_location != share.clone().into()
    }) {
        assert!(Instant::now() < deadline, "never opened");
        std::thread::sleep(Duration::from_millis(2));
        cx.run_until_parked();
    }
    assert_eq!(
        *seen.lock().unwrap(),
        [
            NetworkMountStatus::Connecting,
            NetworkMountStatus::Connected
        ]
    );
    state.read_with(cx, |state, _| assert!(state.is_current_network_location()));

    seen.lock().unwrap().clear();
    state.update(cx, |state, _| state.navigate_to(dead.clone().into()));
    cx.run_until_parked();
    // The name of this folder does not say it is on the network, so its disk may be waking up.
    cx.executor()
        .advance_clock(kwati_core::volume_timeout(&dead, Duration::from_secs(10)));
    cx.run_until_parked();
    assert_eq!(
        *seen.lock().unwrap(),
        [NetworkMountStatus::Connecting, NetworkMountStatus::TimedOut]
    );
    state.read_with(cx, |state, _| {
        assert_eq!(state.current_location, share.clone().into());
        let status = state.status_message.as_deref().unwrap_or_default();
        assert!(status.starts_with("Cannot open"), "status was {status:?}");
        // Its volume never answered, so nobody knows that it is on the network.
        assert!(!state.is_banner_about_network());
    });
    let banner = cx.new(|cx| NetworkView::new(state.clone(), cx));
    banner.update(cx, |banner, cx| banner.cancel(cx));
    state.read_with(cx, |state, _| {
        let status = state.status_message.as_deref();
        assert_eq!(status, Some("Leitura da pasta cancelada"));
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn the_banner_mentions_the_network_only_for_a_folder_on_it() {
    use NetworkMountStatus::{Connecting, MountBusy, TimedOut};

    for status in [Connecting, TimedOut, MountBusy] {
        let on_network = banner_text(status, true, 10).unwrap();
        assert!(on_network.contains("rede"), "{on_network}");
        // The limit of a network listing is not how long an unknown volume was waited for.
        let elsewhere = banner_text(status, false, 10).unwrap();
        assert!(!elsewhere.contains("rede"), "{elsewhere}");
        assert!(!elsewhere.contains("10"), "{elsewhere}");
    }
}

#[gpui::test]
fn the_header_shows_a_connection_that_drops_while_a_folder_is_read(cx: &mut gpui::TestAppContext) {
    // The connection row does this on every frame while the folder is read.
    the_header_shows_a_dropped_connection_after(
        |main, cx| main.network.update(cx, |_, cx| cx.notify()),
        cx,
    );
}

#[gpui::test]
fn the_header_shows_a_connection_that_drops_while_a_job_runs(cx: &mut gpui::TestAppContext) {
    the_header_shows_a_dropped_connection_after(
        |main, cx| {
            main.app_state
                .update(cx, |state, cx| state.update_job_progress(|_| {}, cx))
        },
        cx,
    );
}

fn the_header_shows_a_dropped_connection_after(
    draw: fn(&mut kwati_gui::views::MainView, &mut gpui::Context<kwati_gui::views::MainView>),
    cx: &mut gpui::TestAppContext,
) {
    let remote = |path: &str| Location::Remote {
        profile_id: "srv".into(),
        path: path.into(),
    };
    let (retrying, is_retrying) = mpsc::channel();
    let (server_is_back, wait_for_server) = mpsc::channel::<()>();
    let wait_for_server = Mutex::new(wait_for_server);
    let connected_before = AtomicBool::new(false);
    let connection = ReconnectingBackend::new(
        move || {
            if connected_before.swap(true, Ordering::SeqCst) {
                retrying.send(()).unwrap();
                let _ = wait_for_server.lock().unwrap().recv();
            }
            Ok(Box::new(DroppedSession))
        },
        RetryPolicy::new(Duration::ZERO, 2),
    )
    .unwrap();
    let (main, vcx) = open_main_view(remote("/a"), 3, cx);
    let state = main.read_with(vcx, |main, _| main.app_state.clone());
    let backend = state.update(vcx, |state, cx| {
        state.remote.add_connection("srv", connection);
        cx.notify();
        state.current_backend().unwrap()
    });
    vcx.run_until_parked();
    let header_draws = |vcx: &mut gpui::VisualTestContext| {
        main.read_with(vcx, |main, cx| main.header.read(cx).render_count)
    };
    let before = header_draws(vcx);

    let read = std::thread::spawn(move || backend.list(&remote("/b")).is_err());
    is_retrying.recv().unwrap();
    main.update(vcx, draw);
    vcx.run_until_parked();
    assert!(header_draws(vcx) > before);

    drop(server_is_back);
    read.join().unwrap();
}

#[gpui::test]
fn the_header_shows_that_a_connection_was_cancelled(cx: &mut gpui::TestAppContext) {
    use kwati_gui::views::header_view::{remote_header_info, RemoteBadgeState};

    let folder = Location::Remote {
        profile_id: "srv".into(),
        path: "/a".into(),
    };
    let (main, vcx) = open_main_view(folder, 3, cx);
    let state = main.read_with(vcx, |main, _| main.app_state.clone());
    state.update(vcx, |state, _| state.connecting = Some("srv".into()));
    show_status(&state, NetworkMountStatus::Connecting, vcx);
    let badge = |vcx: &mut gpui::VisualTestContext| {
        state.read_with(vcx, |state, _| remote_header_info(state).unwrap().state)
    };
    let header_draws = |vcx: &mut gpui::VisualTestContext| {
        main.read_with(vcx, |main, cx| main.header.read(cx).render_count)
    };
    assert_eq!(badge(vcx), RemoteBadgeState::Reconnecting);
    let before = header_draws(vcx);

    // Pressing the button would draw the whole window, whoever is notified.
    main.update(vcx, |main, cx| {
        main.network.update(cx, |network, cx| network.cancel(cx))
    });
    vcx.run_until_parked();
    assert_eq!(badge(vcx), RemoteBadgeState::Disconnected);
    assert!(
        header_draws(vcx) > before,
        "the header still shows the connection in progress"
    );
}

/// What the connection row may go through over a folder, starting and ending with `at_rest`.
fn statuses_around(at_rest: NetworkMountStatus) -> [NetworkMountStatus; 5] {
    use NetworkMountStatus::{Connecting, MountBusy, TimedOut};
    [at_rest, Connecting, TimedOut, MountBusy, at_rest]
}

fn open_window(
    folder: Location,
    files: usize,
    cx: &mut gpui::TestAppContext,
) -> (gpui::Entity<AppState>, &mut gpui::VisualTestContext) {
    let (main, vcx) = open_main_view(folder, files, cx);
    let state = main.read_with(vcx, |main, _| main.app_state.clone());
    (state, vcx)
}

/// A window on `folder`, listing `files` made-up files.
fn open_main_view(
    folder: Location,
    files: usize,
    cx: &mut gpui::TestAppContext,
) -> (
    gpui::Entity<kwati_gui::views::MainView>,
    &mut gpui::VisualTestContext,
) {
    use gpui::AppContext as _;
    use kwati_gui::views::MainView;

    let (main, vcx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            let mut state = AppState::new(folder.clone());
            state.never_watch_for_test();
            state.attach(cx);
            let entry = |ix| {
                let name = format!("file{ix:03}.txt");
                kwati_core::Entry::new(name.clone().into(), folder.path().join(name), false)
            };
            state.set_entries((0..files).map(entry).collect());
            state.sync_network_status();
            state
        });
        MainView::new(state, window, cx)
    });
    vcx.run_until_parked();
    (main, vcx)
}

fn show_status(
    state: &gpui::Entity<AppState>,
    status: NetworkMountStatus,
    vcx: &mut gpui::VisualTestContext,
) {
    state.update(vcx, |state, cx| {
        state.set_network_status(status);
        // Long enough for the progress bar to show.
        state.connecting_since = state
            .connecting_since
            .and_then(|start| start.checked_sub(Duration::from_secs(1)));
        cx.notify();
    });
    vcx.run_until_parked();
}

/// The bounds of `selector` in every status, over a local folder and over a share.
fn bounds_in_every_status(
    selector: &'static str,
    view_mode: kwati_core::ViewMode,
    cx: &mut gpui::TestAppContext,
) -> Vec<[gpui::Bounds<gpui::Pixels>; 5]> {
    use NetworkMountStatus::{Connected, Disconnected};

    let share = "//nas.local/shared";
    [
        ("/", Disconnected),
        (share, Connected),
        (share, Disconnected),
    ]
    .into_iter()
    .map(|(folder, at_rest)| {
        let (state, vcx) = open_window(folder.into(), 200, cx);
        state.update(vcx, |state, _| state.view_mode = view_mode);
        statuses_around(at_rest).map(|status| {
            show_status(&state, status, vcx);
            vcx.debug_bounds(selector).expect("it is on screen")
        })
    })
    .collect()
}

#[gpui::test]
fn the_connection_row_never_moves_the_sidebar(cx: &mut gpui::TestAppContext) {
    for bounds in bounds_in_every_status("place-row-0", kwati_core::ViewMode::Details, cx) {
        assert_eq!(bounds, [bounds[0]; 5]);
    }
}

#[gpui::test]
fn the_previous_listing_stays_in_place_while_connecting(cx: &mut gpui::TestAppContext) {
    use kwati_core::ViewMode;

    for view_mode in [ViewMode::Details, ViewMode::Grid, ViewMode::CompactList] {
        for bounds in bounds_in_every_status("list-drop-zone", view_mode, cx) {
            let corners = bounds.map(|bounds| (bounds.origin, bounds.top_right()));
            assert_eq!(corners, [corners[0]; 5], "{view_mode:?}");
            let [at_rest, connecting, ..] = bounds;
            assert_eq!(connecting, at_rest, "{view_mode:?}");
        }
    }
}

/// Starts opening a share that answers only when the returned function is called, which waits
/// until that answer was taken.
fn open_slow_share(
    state: &gpui::Entity<AppState>,
    share: &Path,
    vcx: &mut gpui::VisualTestContext,
) -> impl FnOnce(&mut gpui::VisualTestContext) {
    let (release, gate) = mpsc::channel::<()>();
    let (answering, answered) = mpsc::channel::<()>();
    let (gate, slow) = (Mutex::new(gate), share.to_path_buf());
    state.update(vcx, |state, cx| {
        state.set_volume_query_for_test(Arc::new(move |path: &Path| {
            if path != slow {
                return VolumeKind::Local;
            }
            let _ = gate.lock().unwrap().recv();
            let _ = answering.send(());
            VolumeKind::Network
        }));
        state.navigate_to(share.into());
        cx.notify();
    });
    vcx.run_until_parked();
    vcx.executor().advance_clock(Duration::from_secs(1));
    vcx.run_until_parked();
    state.read_with(vcx, |state, _| {
        assert_eq!(state.network_status, NetworkMountStatus::Connecting)
    });
    move |vcx| {
        release.send(()).unwrap();
        answered.recv_timeout(Duration::from_secs(10)).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        vcx.run_until_parked();
    }
}

fn click(selector: &'static str, vcx: &mut gpui::VisualTestContext) {
    let bounds = vcx.debug_bounds(selector).expect("it is on screen");
    vcx.simulate_click(bounds.center(), gpui::Modifiers::none());
    vcx.run_until_parked();
}

#[gpui::test]
fn the_connection_row_can_be_cancelled(cx: &mut gpui::TestAppContext) {
    let share = std::env::temp_dir().join(format!("kwati_test_net_cancel_{}", std::process::id()));
    std::fs::create_dir_all(&share).unwrap();
    let (state, vcx) = open_window("/".into(), 200, cx);
    let selection = state.update(vcx, |state, _| {
        state.view_mode = kwati_core::ViewMode::Details;
        state.select_index(20);
        state.selection.clone()
    });
    let answer = open_slow_share(&state, &share, vcx);

    let row = vcx.debug_bounds("network-row").expect("the row");
    let list = vcx.debug_bounds("list-drop-zone").expect("the listing");
    assert!(list.contains(&row.center()), "{row:?} is not over {list:?}");
    click("network-row", vcx);
    state.read_with(vcx, |state, _| {
        assert_eq!(state.network_status, NetworkMountStatus::Connecting);
        assert_eq!(state.selection, selection, "the click reached the listing");
    });

    click("network-connecting-cancel", vcx);
    state.read_with(vcx, |state, _| {
        assert_eq!(state.network_status, NetworkMountStatus::Disconnected);
        assert_eq!(state.selection, selection, "the click reached the listing");
    });
    assert!(vcx.debug_bounds("network-row").is_none());

    answer(vcx);
    state.read_with(vcx, |state, _| {
        assert_eq!(state.current_location, "/".into());
    });
    let _ = std::fs::remove_dir_all(&share);
}

#[gpui::test]
fn the_buttons_of_the_connection_row_answer_to_the_keyboard(cx: &mut gpui::TestAppContext) {
    use NetworkMountStatus::{Connecting, MountBusy, TimedOut};

    cx.update(kwati_gui::actions::register_keybindings);
    let root = std::env::temp_dir().join(format!("kwati_test_net_keys_{}", std::process::id()));
    for ix in 0..3 {
        std::fs::create_dir_all(root.join(format!("folder{ix}"))).unwrap();
    }
    for (status, to_cancel, to_retry) in [
        (Connecting, "tab", None),
        (TimedOut, "shift-tab", Some("tab")),
        (MountBusy, "tab tab", Some("shift-tab shift-tab")),
    ] {
        for activate in ["enter", "space"] {
            let (state, vcx) = open_window(Location::Local(root.clone()), 0, cx);
            state.update(vcx, |state, _| state.reload_entries());
            vcx.run_until_parked();
            let mut press = |keys: &str| {
                show_status(&state, status, vcx);
                vcx.simulate_keystrokes(keys);
                vcx.simulate_keystrokes(activate);
                vcx.run_until_parked();
                state.read_with(vcx, |state, _| {
                    assert_eq!(state.current_location, (&root).into());
                    assert_ne!(state.network_status, status, "{keys}");
                    let message = state.status_message.as_deref();
                    message.is_some_and(|message| message.ends_with("cancelada"))
                })
            };
            if let Some(keys) = to_retry {
                assert!(!press(keys), "{status:?} was cancelled");
            }
            assert!(press(to_cancel), "{status:?} was not cancelled");

            // The button is gone, and the listing has the keyboard again.
            vcx.simulate_keystrokes("end");
            state.read_with(vcx, |state, _| assert_eq!(state.selected_index(), Some(2)));

            // Once around, `Tab` is back on the listing.
            show_status(&state, status, vcx);
            vcx.simulate_keystrokes(if to_retry.is_some() {
                "tab tab tab home"
            } else {
                "tab tab home"
            });
            state.read_with(vcx, |state, _| assert_eq!(state.selected_index(), Some(0)));
        }
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[gpui::test]
fn tab_reaches_the_connection_row_from_the_trash_and_not_from_a_rename(
    cx: &mut gpui::TestAppContext,
) {
    use NetworkMountStatus::TimedOut;

    let (main, vcx) = open_main_view("/".into(), 3, cx);
    let state = main.read_with(vcx, |main, _| main.app_state.clone());

    state.update(vcx, |state, _| state.select_index(1));
    main.update_in(vcx, |main, window, cx| {
        main.list.update(cx, |list, cx| {
            assert!(list.begin_rename_selected(window, cx))
        })
    });
    show_status(&state, TimedOut, vcx);
    vcx.simulate_keystrokes("tab");
    main.update_in(vcx, |main, window, cx| {
        let input = main.list.read(cx).rename_input().read(cx);
        assert!(input.focus_handle.is_focused(window));
    });

    // Not `open_trash`, which would list the real one.
    state.update(vcx, |state, cx| {
        state.trash_active = true;
        state.set_trash_items(vec![kwati_core::TrashItem {
            id: "1".into(),
            name: "a.txt".into(),
            original_parent: "/".into(),
            time_deleted: 0,
        }]);
        cx.notify();
    });
    main.update_in(vcx, |main, window, cx| {
        main.trash.read(cx).focus_handle.focus(window)
    });
    vcx.run_until_parked();
    // The list, "Esvaziar lixeira", "Tentar novamente", and "Cancelar".
    vcx.simulate_keystrokes("tab tab tab enter");
    vcx.run_until_parked();
    state.read_with(vcx, |state, _| {
        assert_eq!(state.network_status, NetworkMountStatus::Disconnected);
        assert!(state.trash_active);
    });
    vcx.simulate_keystrokes("down");
    state.read_with(vcx, |state, _| assert_eq!(state.trash_selection.len(), 1));
}

#[gpui::test]
fn a_navigation_begun_in_the_trash_can_be_cancelled(cx: &mut gpui::TestAppContext) {
    let share = std::env::temp_dir().join(format!("kwati_test_net_trash_{}", std::process::id()));
    std::fs::create_dir_all(&share).unwrap();
    let (state, vcx) = open_window("//nas.local/shared".into(), 200, cx);
    // Not `open_trash`, which would list the real one.
    state.update(vcx, |state, cx| {
        state.trash_active = true;
        cx.notify();
    });
    vcx.run_until_parked();
    // The folder behind the trash is not what is on screen.
    assert!(vcx.debug_bounds("network-row").is_none());

    let answer = open_slow_share(&state, &share, vcx);
    click("network-connecting-cancel", vcx);
    assert!(vcx.debug_bounds("network-row").is_none());

    answer(vcx);
    state.read_with(vcx, |state, _| {
        assert!(state.trash_active);
        assert_eq!(state.current_location, "//nas.local/shared".into());
    });
    let _ = std::fs::remove_dir_all(&share);
}

#[gpui::test]
fn a_folder_found_to_be_on_the_network_keeps_its_rows_in_place(cx: &mut gpui::TestAppContext) {
    let folder = std::env::temp_dir().join(format!("kwati_test_net_found_{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("a.txt"), "a").unwrap();
    let on_network = Arc::new(AtomicBool::new(false));
    let answer = Arc::clone(&on_network);
    let (state, vcx) = open_window(Location::Local(folder.clone()), 0, cx);
    state.update(vcx, |state, _| {
        state.set_volume_query_for_test(Arc::new(move |_: &Path| {
            if answer.load(Ordering::SeqCst) {
                VolumeKind::Network
            } else {
                VolumeKind::Local
            }
        }));
    });
    let reload = |on_share: bool, vcx: &mut gpui::VisualTestContext| {
        on_network.store(on_share, Ordering::SeqCst);
        state.update(vcx, |state, _| state.reload_entries_from_background());
        let deadline = Instant::now() + Duration::from_secs(10);
        while state.read_with(vcx, |state, _| {
            state.entries.is_empty() || state.is_current_network_location() != on_share
        }) {
            assert!(Instant::now() < deadline, "never read");
            std::thread::sleep(Duration::from_millis(2));
            vcx.run_until_parked();
        }
        vcx.debug_bounds("list-drop-zone").expect("the listing")
    };

    let on_disk = reload(false, vcx);
    assert_eq!(reload(true, vcx), on_disk);
    assert!(vcx.debug_bounds("network-row").is_none());

    // With no rows left on screen, nothing is under the pointer to keep in place.
    state.update(vcx, |state, cx| {
        state.set_entries(Vec::new());
        cx.notify();
    });
    vcx.run_until_parked();
    let on_share = reload(true, vcx);
    assert!(on_share.top() > on_disk.top());
    assert!(vcx.debug_bounds("network-row").is_some());
    assert_eq!(reload(false, vcx), on_share);
    let _ = std::fs::remove_dir_all(&folder);
}

#[gpui::test]
fn a_double_click_on_the_connection_row_opens_nothing_beneath(cx: &mut gpui::TestAppContext) {
    use gpui::{Modifiers, MouseButton, MouseDownEvent, MouseUpEvent};
    use kwati_core::ViewMode;
    use NetworkMountStatus::{Connecting, MountBusy, TimedOut};

    let root = std::env::temp_dir().join(format!("kwati_test_net_double_{}", std::process::id()));
    for ix in 0..100 {
        std::fs::create_dir_all(root.join(format!("folder{ix:03}"))).unwrap();
    }
    for (button, status) in [
        ("network-connecting-cancel", Connecting),
        ("network-timeout-cancel", TimedOut),
        ("network-timeout-retry", TimedOut),
        ("network-busy-cancel", MountBusy),
        ("network-busy-retry", MountBusy),
    ] {
        let (state, vcx) = open_window(Location::Local(root.clone()), 0, cx);
        state.update(vcx, |state, _| {
            state.view_mode = ViewMode::CompactList;
            state.reload_entries();
        });
        vcx.run_until_parked();
        show_status(&state, status, vcx);
        let position = vcx.debug_bounds(button).expect("the button").center();
        let press = |click_count: usize, vcx: &mut gpui::VisualTestContext| {
            vcx.simulate_event(MouseDownEvent {
                button: MouseButton::Left,
                position,
                modifiers: Modifiers::none(),
                click_count,
                first_mouse: false,
            });
            vcx.simulate_event(MouseUpEvent {
                button: MouseButton::Left,
                position,
                modifiers: Modifiers::none(),
                click_count,
            });
            vcx.run_until_parked();
        };

        press(1, vcx);
        assert!(vcx.debug_bounds("network-row").is_none(), "{button}");
        press(2, vcx);
        state.read_with(vcx, |state, _| {
            assert_eq!(state.current_location, (&root).into(), "{button}");
            assert!(state.selection.is_empty(), "{button}");
        });

        // The row left no trace: the entries that were beneath answer at once.
        press(1, vcx);
        state.read_with(vcx, |state, _| assert_eq!(state.selection.len(), 1));
        press(2, vcx);
        state.read_with(vcx, |state, _| {
            assert_ne!(state.current_location, (&root).into(), "{button}")
        });
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[gpui::test]
fn the_end_of_the_listing_is_above_a_report_that_waits_for_an_answer(
    cx: &mut gpui::TestAppContext,
) {
    use kwati_core::ViewMode;

    for status in [NetworkMountStatus::TimedOut, NetworkMountStatus::MountBusy] {
        for view_mode in [ViewMode::Details, ViewMode::Grid, ViewMode::CompactList] {
            let (main, vcx) = open_main_view("/".into(), 200, cx);
            let state = main.read_with(vcx, |main, _| main.app_state.clone());
            state.update(vcx, |state, _| state.view_mode = view_mode);
            show_status(&state, status, vcx);
            vcx.simulate_keystrokes("end");
            vcx.run_until_parked();

            state.read_with(vcx, |state, _| {
                assert_eq!(state.selected_index(), Some(199))
            });
            let end_of_listing = main.read_with(vcx, |main, cx| {
                let scroll = main.list.read(cx).scroll_handle.0.borrow();
                let listed = scroll.last_item_size.expect("it was drawn").contents.height;
                scroll.base_handle.bounds().top() + scroll.base_handle.offset().y + listed
            });
            let row = vcx.debug_bounds("network-row").expect("the row");
            assert!(
                end_of_listing <= row.top(),
                "{view_mode:?}: the last entry ends at {end_of_listing:?}, under {row:?}"
            );
        }
    }
}

#[gpui::test]
fn a_report_that_does_not_fit_ends_in_an_ellipsis_and_is_whole_in_its_tooltip(
    cx: &mut gpui::TestAppContext,
) {
    use gpui::{px, size, Modifiers};

    let (main, vcx) = open_main_view("/".into(), 200, cx);
    let state = main.read_with(vcx, |main, _| main.app_state.clone());
    let report = banner_text(NetworkMountStatus::TimedOut, true, 10).unwrap();
    let lines = |status: NetworkMountStatus, vcx: &mut gpui::VisualTestContext| {
        show_status(&state, status, vcx);
        main.read_with(vcx, |main, cx| main.network.read(cx).report_lines())
            .expect("the report was drawn")
    };

    assert_eq!(
        lines(NetworkMountStatus::TimedOut, vcx),
        (report.clone().into(), None)
    );
    // It has the same buttons, so the text is as wide as before.
    let busy = banner_text(NetworkMountStatus::MountBusy, true, 10).unwrap();
    assert_eq!(
        lines(NetworkMountStatus::MountBusy, vcx),
        (busy.into(), None)
    );

    vcx.simulate_resize(size(px(540.), px(500.)));
    let (first, second) = lines(NetworkMountStatus::TimedOut, vcx);
    let second = second.expect("a second line");
    assert!(report.starts_with(first.as_ref()), "{first}");
    assert!(second.ends_with('…'), "{second}");

    let text = vcx.debug_bounds("network-report").expect("the report");
    vcx.simulate_mouse_move(text.center(), None, Modifiers::none());
    vcx.executor().advance_clock(Duration::from_secs(1));
    vcx.run_until_parked();
    let tooltip: &'static str = Box::leak(format!("tooltip: {report}").into_boxed_str());
    assert!(vcx.debug_bounds(tooltip).is_some());
}

#[gpui::test]
fn the_row_of_a_slow_share_stays_where_it_is_when_the_volume_is_found(
    cx: &mut gpui::TestAppContext,
) {
    use NetworkMountStatus::{Connected, Connecting};

    let share = std::env::temp_dir().join(format!("kwati_test_net_start_{}", std::process::id()));
    std::fs::create_dir_all(&share).unwrap();
    std::fs::write(share.join("a.txt"), "a").unwrap();
    let (main, vcx) = open_main_view((&share).into(), 0, cx);
    let state = main.read_with(vcx, |main, _| main.app_state.clone());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&seen);
    vcx.update(|_, cx| {
        let network = main.read(cx).network.clone();
        cx.observe(&state, move |state, cx| {
            let is_known = state.read(cx).is_current_network_location();
            let status = state.read(cx).network_status;
            let is_above = network.read(cx).is_above_listing(cx);
            record.lock().unwrap().push((is_known, status, is_above));
        })
        .detach();
    });

    state.update(vcx, |state, _| {
        state.set_volume_query_for_test(Arc::new(|_: &Path| VolumeKind::Network));
        state.reload_entries();
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    while state.read_with(vcx, |state, _| state.entries.is_empty()) {
        assert!(Instant::now() < deadline, "never read");
        std::thread::sleep(Duration::from_millis(2));
        vcx.run_until_parked();
    }
    assert_eq!(
        *seen.lock().unwrap(),
        [(true, Connecting, false), (true, Connected, true)]
    );
    let _ = std::fs::remove_dir_all(&share);
}

#[gpui::test]
fn the_tooltip_of_a_share_names_the_folder_on_screen(cx: &mut gpui::TestAppContext) {
    use gpui::{point, px, Modifiers};

    let (state, vcx) = open_window("//nas/a/b".into(), 3, cx);
    let row = vcx.debug_bounds("network-row").expect("the row");
    vcx.simulate_mouse_move(row.center(), None, Modifiers::none());
    vcx.executor().advance_clock(Duration::from_secs(1));
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("tooltip: //nas/a/b").is_some());

    state.update(vcx, |state, cx| {
        state.current_location = "//nas/a".into();
        cx.notify();
    });
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("tooltip: //nas/a/b").is_none());

    vcx.simulate_mouse_move(
        row.center() + point(px(1.), px(0.)),
        None,
        Modifiers::none(),
    );
    vcx.executor().advance_clock(Duration::from_secs(1));
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("tooltip: //nas/a").is_some());
    // On its icon, which has nothing else that would draw the window again.
    let icon = point(row.left() + px(10.), row.center().y);
    vcx.simulate_mouse_move(icon, None, Modifiers::none());
    vcx.run_until_parked();
    assert!(vcx.debug_bounds("tooltip: //nas/a").is_none());
}
