//! The logger and the panic hook are global to the process, so this file holds a single test.

use std::{env, fs, panic, process, thread};

use kwati_core::{AuthMethod, ConnectionProfile, Location, Protocol};
use kwati_gui::logging::init_at;
use kwati_gui::state::AppState;

#[test]
fn selected_records_and_panics_reach_the_file() {
    let dir = env::temp_dir().join(format!("kwati_test_logging_{}", process::id()));
    let _ = fs::remove_dir_all(&dir);
    let path = dir.join("state").join("kwati.log");
    init_at(path.clone(), "warn,kwati=info").unwrap();

    log::warn!(target: "gpui::platform", "lost the surface");
    log::info!(target: "gpui::platform", "chatter of a dependency");
    log::info!(target: "kwati_gui", "started");
    let mut state = AppState::new(Location::Local(dir.clone()));
    state.set_status("Nothing to undo");
    state.set_error("Copy failed: disk full");
    state.set_error("Copy failed: disk full");
    let mut profile = ConnectionProfile {
        id: "a1".into(),
        name: "Trabalho".into(),
        protocol: Protocol::Sftp,
        host: "nas.example.org".into(),
        port: 22,
        user: "bob".into(),
        start_path: "/".into(),
        auth: AuthMethod::Password,
        private_key_path: None,
        allow_insecure: false,
    };
    state.remote.save_profile(profile.clone(), None).unwrap();
    profile.host = "new.example.org".into();
    state.remote.save_profile(profile, None).unwrap();
    state.remote.remove_profile("a1").unwrap();
    log::warn!(target: "russh", "bob@nas.example.org and new.example.org (Trabalho) hung up");
    thread::Builder::new()
        .name("doomed".into())
        .spawn(|| panic!("broken invariant"))
        .unwrap()
        .join()
        .unwrap_err();

    // Not flushed here: the hook has to do it, because a real panic can end the process.
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains("lost the surface"), "{text}");
    assert!(text.contains("started"), "{text}");
    assert!(!text.contains("chatter"), "{text}");
    assert!(!text.contains("Nothing to undo"), "{text}");
    assert_eq!(text.matches("Copy failed: disk full").count(), 1, "{text}");
    assert!(text.contains("[local folder shown, "), "{text}");
    let removed_server = "<user>@<server a1> and <server a1> (<server a1>) hung up";
    assert!(text.contains(removed_server), "{text}");
    assert!(text.contains("thread 'doomed' panicked at"), "{text}");
    assert!(text.contains("broken invariant"), "{text}");
    assert!(text.contains(file!()), "{text}");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "other users can read the log: {mode:o}");
    }

    let _ = panic::take_hook();
    fs::remove_dir_all(&dir).unwrap();
}
