use kwati_core::{
    call_bounded, is_call_refused, list_dir, list_dir_bounded, list_dir_bounded_with,
    list_dir_bounded_with_options, list_dir_finding_volume, volume_timeout, ListOptions, Listing,
    VolumeKind, DEFAULT_MAX_ABANDONED,
};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct TestDir {
    path: PathBuf,
}

impl TestDir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("kwati_test_{}_{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("failed to create test dir");
        Self { path }
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// A listing that blocks until the returned sender is used or dropped.
fn blocked_listing() -> (
    mpsc::Sender<()>,
    impl Fn(&Path) -> io::Result<Listing> + Send + 'static,
) {
    let (release, gate) = mpsc::channel::<()>();
    let gate = Mutex::new(gate);
    let list = move |_: &Path| {
        let _ = gate.lock().unwrap().recv();
        Ok(Listing::new(Vec::new()))
    };
    (release, list)
}

#[test]
fn bounded_list_times_out() {
    let (release, list) = blocked_listing();
    let deadline = Duration::from_millis(50);

    let start = Instant::now();
    let err = list_dir_bounded_with(
        Path::new("/unused"),
        PathBuf::from("mount_times_out"),
        deadline,
        1,
        list,
    )
    .unwrap_err();
    let elapsed = start.elapsed();

    assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    assert!(elapsed >= deadline, "returned early: {elapsed:?}");
    assert!(
        elapsed < deadline + Duration::from_millis(200),
        "returned late: {elapsed:?}"
    );
    drop(release);
}

#[test]
fn bounded_list_caps_threads() {
    let mount = PathBuf::from("mount_caps_threads");
    let (release, list) = blocked_listing();
    let first = list_dir_bounded_with(
        Path::new("/unused"),
        mount.clone(),
        Duration::from_millis(20),
        1,
        list,
    )
    .unwrap_err();
    assert_eq!(first.kind(), io::ErrorKind::TimedOut);

    let called = Arc::new(Mutex::new(false));
    let probe = Arc::clone(&called);
    let start = Instant::now();
    let err = list_dir_bounded_with(
        Path::new("/unused"),
        mount.clone(),
        Duration::from_secs(5),
        1,
        move |_| {
            *probe.lock().unwrap() = true;
            Ok(Listing::new(Vec::new()))
        },
    )
    .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::ResourceBusy);
    assert!(start.elapsed() < Duration::from_millis(100));
    assert!(!*called.lock().unwrap(), "a refused read must not list");

    drop(release);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let retry = list_dir_bounded_with(
            Path::new("/unused"),
            mount.clone(),
            Duration::from_secs(5),
            1,
            |_| Ok(Listing::new(Vec::new())),
        );
        if retry.is_ok() {
            break;
        }
        assert!(Instant::now() < deadline, "slot was never released");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn bounded_list_matches() {
    let dir = TestDir::new("bounded_list_matches");
    std::fs::create_dir(dir.path.join("sub")).unwrap();
    std::fs::write(dir.path.join("a.txt"), b"").unwrap();
    std::fs::write(dir.path.join("b.txt"), b"").unwrap();

    let bounded = list_dir_bounded(&dir.path, Duration::from_secs(5)).unwrap();
    assert_eq!(bounded, list_dir(&dir.path).unwrap());
    assert_eq!(bounded.len(), 3);
}

#[cfg(unix)]
#[test]
fn bounded_list_shows_hidden_entries_when_asked() {
    let dir = TestDir::new("bounded_hidden");
    std::fs::write(dir.path.join(".hidden"), b"").unwrap();
    std::fs::write(dir.path.join("visible"), b"").unwrap();
    let timeout = Duration::from_secs(5);

    let default = list_dir_bounded(&dir.path, timeout).unwrap();
    assert_eq!(default.len(), 1);

    let options = ListOptions::default().show_hidden(true);
    let with_hidden = list_dir_bounded_with_options(&dir.path, timeout, options).unwrap();
    assert_eq!(with_hidden.len(), 2);
}

#[test]
fn a_volume_that_does_not_answer_times_out_and_is_not_asked_forever() {
    let dir = TestDir::new("silent_volume");
    let timeout = Duration::from_secs(1);
    let (releases, gates): (Vec<_>, Vec<_>) = (0..DEFAULT_MAX_ABANDONED)
        .map(|_| mpsc::channel::<()>())
        .unzip();
    std::thread::scope(|scope| {
        for gate in gates {
            scope.spawn(|| {
                let start = Instant::now();
                let err = list_dir_finding_volume(
                    &dir.path,
                    timeout,
                    timeout,
                    ListOptions::default(),
                    move |_| {
                        let _ = gate.recv();
                        VolumeKind::Local
                    },
                )
                .unwrap_err();
                assert_eq!(err.kind(), io::ErrorKind::TimedOut);
                assert!(start.elapsed() >= timeout, "returned early");
            });
        }
    });

    let refused =
        list_dir_finding_volume(&dir.path, timeout, timeout, ListOptions::default(), |_| {
            panic!("a refused question must not be asked")
        })
        .unwrap_err();
    assert_eq!(refused.kind(), io::ErrorKind::ResourceBusy);

    drop(releases);
    let deadline = Instant::now() + Duration::from_secs(5);
    while list_dir_finding_volume(&dir.path, timeout, timeout, ListOptions::default(), |_| {
        VolumeKind::Local
    })
    .is_err()
    {
        assert!(
            Instant::now() < deadline,
            "the volume was never asked again"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn a_sleeping_disk_gets_time_to_wake() {
    let dir = TestDir::new("sleeping_disk");
    let short = Duration::from_secs(1);
    assert!(volume_timeout(&dir.path, short) >= Duration::from_secs(20));
}

#[test]
fn reads_that_answer_are_never_refused() {
    let mount = PathBuf::from("mount_healthy");
    std::thread::scope(|scope| {
        for _ in 0..16 {
            scope.spawn(|| {
                for _ in 0..1000 {
                    list_dir_bounded_with(
                        Path::new("/unused"),
                        mount.clone(),
                        Duration::from_secs(30),
                        1,
                        |_| Ok(Listing::new(Vec::new())),
                    )
                    .expect("no read was ever left unanswered");
                }
            });
        }
    });
}

#[test]
fn a_volume_that_answers_late_still_has_its_folder_listed() {
    let dir = TestDir::new("late_volume");
    let timeout = Duration::from_secs(1);
    let list = |path: &Path| {
        list_dir_finding_volume(
            path,
            Duration::from_secs(30),
            timeout,
            ListOptions::default(),
            move |_| {
                std::thread::sleep(timeout + Duration::from_millis(100));
                VolumeKind::Network
            },
        )
    };

    assert!(list(&dir.path).is_ok());
    let err = list(&dir.path.join("missing")).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::NotFound);
}

#[test]
fn a_read_that_panics_does_not_count_as_unanswered() {
    let dir = TestDir::new("panicking_volume");
    let timeout = Duration::from_secs(5);
    for _ in 0..=DEFAULT_MAX_ABANDONED {
        let _ =
            list_dir_finding_volume(&dir.path, timeout, timeout, ListOptions::default(), |_| {
                panic!("the volume lookup failed")
            });
    }
    list_dir_finding_volume(&dir.path, timeout, timeout, ListOptions::default(), |_| {
        VolumeKind::Local
    })
    .unwrap();
}

#[test]
fn questions_given_up_on_do_not_refuse_a_listing() {
    let dir = TestDir::new("impatient_clicks");
    let (release, gate) = mpsc::channel::<()>();
    let gate = Arc::new(Mutex::new(gate));
    for _ in 0..DEFAULT_MAX_ABANDONED {
        let gate = Arc::clone(&gate);
        let question = move || {
            let _ = gate.lock().unwrap().recv();
        };
        drop(call_bounded(&dir.path, question, |()| {}).unwrap());
    }

    assert!(is_call_refused(&dir.path));
    let timeout = Duration::from_secs(30);
    list_dir_finding_volume(&dir.path, timeout, timeout, ListOptions::default(), |_| {
        VolumeKind::Local
    })
    .unwrap();
    drop(release);
}
