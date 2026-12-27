//! Icon decoding on the thumbnail pool: it must lose nothing to a full queue and leave room for
//! thumbnails and previews. A binary of its own, as these tests hold the workers of the pool.

use std::fs;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Sender};
use std::time::{Duration, Instant};

use gpui::{AppContext as _, Entity, TestAppContext};
use kwati_core::Location;
use kwati_gui::components::thumbnails::{
    global_thumbnail_pool, MAX_QUEUED_THUMBNAILS, MAX_THUMBNAIL_JOBS,
};
use kwati_gui::state::AppState;

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Keeps every worker busy until the returned senders are used or dropped.
fn hold_the_workers() -> Vec<Sender<()>> {
    let (started, starts) = channel();
    let releases = (0..MAX_THUMBNAIL_JOBS)
        .map(|_| {
            let (release, released) = channel::<()>();
            let started = started.clone();
            drop(global_thumbnail_pool().submit_value(None, move || {
                let _ = started.send(());
                let _ = released.recv();
            }));
            release
        })
        .collect();
    for _ in 0..MAX_THUMBNAIL_JOBS {
        starts.recv_timeout(Duration::from_secs(30)).unwrap();
    }
    releases
}

fn flood_the_queue() {
    for _ in 0..=MAX_QUEUED_THUMBNAILS {
        drop(global_thumbnail_pool().submit_value(None, || ()));
    }
}

fn settle(state: &Entity<AppState>, cx: &mut TestAppContext) {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        cx.run_until_parked();
        if !state.read_with(cx, |state, _| state.icon_work_pending()) {
            return;
        }
        assert!(Instant::now() < deadline, "icon work never ended");
        std::thread::sleep(Duration::from_millis(2));
    }
}

// One test, so that no other one shares the held pool.
#[gpui::test]
fn icon_work_waits_on_the_pool_and_survives_a_full_queue(cx: &mut TestAppContext) {
    let dir =
        TempDir(std::env::temp_dir().join(format!("kwati_gui_icon_pool_{}", std::process::id())));
    let _ = fs::remove_dir_all(&dir.0);
    let set = dir.0.join("icons/mine");
    fs::create_dir_all(&set).unwrap();
    let picture = dir.0.join("star.png");
    image::RgbaImage::from_pixel(8, 8, image::Rgba([1, 2, 3, 255]))
        .save(&picture)
        .unwrap();
    fs::copy(&picture, set.join("a.png")).unwrap();
    fs::write(
        set.join("set.toml"),
        "[types]\nfile-pdf = { image = \"a.png\" }\n",
    )
    .unwrap();
    let state = cx.new(|_| {
        AppState::new(Location::Local(dir.0.clone()))
            .with_icons_path(Some(dir.0.join("icons.toml")))
    });

    let workers = hold_the_workers();
    // Two operations that decode: an add, and a read of the sets.
    state.update(cx, |state, cx| {
        state.add_icons(vec![picture.clone()], None, cx);
        state.refresh_icons(cx);
    });
    cx.run_until_parked();
    assert_eq!(
        global_thumbnail_pool().queued(),
        1,
        "one icon job at a time"
    );

    // The queue drops its oldest job, the icon one.
    flood_the_queue();
    cx.run_until_parked();
    assert!(
        !dir.0.join("icons/library").exists(),
        "decoded off the pool"
    );
    assert!(state.read_with(cx, |state, _| state.icon_library.is_empty()
        && state.icon_sets.sets.is_empty()));
    assert!(state.read_with(cx, |state, _| state.icon_work_pending()));

    drop(workers);
    settle(&state, cx);
    state.read_with(cx, |state, _| {
        assert_eq!(state.icon_notice, None);
        assert_eq!(state.icon_library.len(), 1);
        assert_eq!(state.icon_sets.sets.len(), 1);
    });
}
