//! Alone in its process: the limit it reaches counts the calls of every mount together.

use std::io;
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

use kwati_core::{call_bounded, list_dir_bounded, MAX_ABANDONED_TOTAL};

#[test]
fn abandoned_calls_have_a_limit_over_all_mounts() {
    let mut releases = Vec::new();
    for ix in 0..MAX_ABANDONED_TOTAL {
        let (release, gate) = mpsc::channel::<()>();
        let call = call_bounded(
            Path::new(&format!("/linked/{ix}")),
            move || {
                let _ = gate.recv();
            },
            |()| {},
        );
        drop(call.unwrap());
        releases.push(release);
    }

    let refused = call_bounded(Path::new("/linked/one-more"), || {}, |()| {}).unwrap_err();
    assert_eq!(refused.kind(), io::ErrorKind::ResourceBusy);

    // Questions of the interface must not stop a copy, which lists folders.
    let timeout = Duration::from_secs(30);
    list_dir_bounded(&std::env::temp_dir(), timeout).unwrap();
}
