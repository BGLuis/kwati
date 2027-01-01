//! Grid thumbnails: the cache's bookkeeping and the list view building pictures for image files.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{px, size, AppContext as _, Entity, TestAppContext, VisualTestContext};
use image::{Rgba, RgbaImage};
use kwati_core::{Entry, FolderPreviewSummary, Location, Settings, ViewMode};
use kwati_gui::components::thumbnails::{
    render_image_from_rgba, FolderPreviewCache, FolderPreviewData, FolderPreviewKey,
    ThumbnailCache, ThumbnailKey, MAX_FAILED_FOLDER_PREVIEWS, MAX_FAILED_THUMBNAILS,
    MAX_QUEUED_FOLDER_PREVIEWS, MAX_QUEUED_THUMBNAILS, MAX_READY_FOLDER_PREVIEWS,
    MAX_READY_THUMBNAILS, MAX_THUMBNAIL_JOBS,
};
use kwati_gui::state::AppState;
use kwati_gui::views::MainView;

fn key(name: &str) -> ThumbnailKey {
    ThumbnailKey::for_entry(
        Location::Local(PathBuf::from("/pics").join(name)),
        &Entry::new(name.into(), PathBuf::from("/pics").join(name), false).with_size(10),
    )
}

fn picture() -> Arc<gpui::RenderImage> {
    render_image_from_rgba(RgbaImage::from_pixel(2, 2, Rgba([255, 0, 0, 255])))
}

#[test]
fn render_image_swaps_to_bgra_for_gpui() {
    let image = render_image_from_rgba(RgbaImage::from_pixel(1, 1, Rgba([10, 20, 30, 40])));
    assert_eq!(image.as_bytes(0), Some(&[30, 20, 10, 40][..]));
}

#[test]
fn cache_requests_once_limits_jobs_and_serves_the_result() {
    let mut cache = ThumbnailCache::default();
    cache.sync_settings(&Settings::default(), 80);
    let keys: Vec<_> = (0..MAX_THUMBNAIL_JOBS + 2)
        .map(|i| key(&format!("{i}.png")))
        .collect();
    for k in &keys {
        assert!(cache.get_or_request(k).is_none());
        assert!(
            cache.get_or_request(k).is_none(),
            "a second sighting must not queue again"
        );
    }
    assert_eq!(cache.queued_count(), keys.len());

    let jobs = cache.start_jobs();
    assert_eq!(jobs.len(), MAX_THUMBNAIL_JOBS);
    assert_eq!(
        jobs[0].key, keys[0],
        "within one frame the first request starts first"
    );
    assert!(cache.start_jobs().is_empty(), "every worker is busy");

    cache.finish(&jobs[0], Some(picture()));
    cache.finish(&jobs[1], None);
    assert!(cache.get_or_request(&jobs[0].key).is_some());
    assert!(
        cache.get_or_request(&jobs[1].key).is_none(),
        "a failed file keeps its icon"
    );
    assert_eq!(cache.queued_count(), 2, "failures are not retried");
    assert_eq!(
        cache.start_jobs().len(),
        MAX_THUMBNAIL_JOBS,
        "finished jobs free their workers"
    );
}

#[test]
fn cache_drops_oldest_requests_and_evicts_oldest_pictures() {
    let mut cache = ThumbnailCache::default();
    cache.sync_settings(&Settings::default(), 80);
    for i in 0..MAX_QUEUED_THUMBNAILS + 1 {
        cache.get_or_request(&key(&format!("{i}.png")));
    }
    assert_eq!(cache.queued_count(), MAX_QUEUED_THUMBNAILS);

    let mut cache = ThumbnailCache::default();
    cache.sync_settings(&Settings::default(), 80);
    let first = key("first.png");
    cache.get_or_request(&first);
    let job = cache.start_jobs().remove(0);
    cache.finish(&job, Some(picture()));
    cache.begin_frame();
    for i in 0..MAX_READY_THUMBNAILS {
        let k = key(&format!("{i}.png"));
        cache.get_or_request(&k);
        for job in cache.start_jobs() {
            cache.finish(&job, Some(picture()));
        }
    }
    assert_eq!(cache.ready_count(), MAX_READY_THUMBNAILS);
    assert_eq!(
        cache.take_evicted().len(),
        1,
        "evicted pictures go back to the GPU atlas"
    );
    assert!(
        cache.get_or_request(&first).is_none(),
        "the oldest picture was evicted"
    );
}

#[test]
fn changing_settings_discards_pictures_and_late_results() {
    let mut settings = Settings::default();
    let mut cache = ThumbnailCache::default();
    cache.sync_settings(&settings, 80);
    let ready = key("ready.png");
    let late = key("late.png");
    cache.get_or_request(&ready);
    cache.get_or_request(&late);
    let jobs = cache.start_jobs();
    let (ready_job, late_job) = (&jobs[0], &jobs[1]);
    cache.finish(ready_job, Some(picture()));

    cache.sync_settings(&settings, 80);
    assert_eq!(cache.ready_count(), 1, "identical settings keep the cache");

    settings.thumbnail_max_file_size_mb = 5;
    cache.sync_settings(&settings, 80);
    assert_eq!(cache.ready_count(), 0);
    assert_eq!(cache.take_evicted().len(), 1);
    cache.finish(late_job, Some(picture()));
    assert_eq!(
        cache.ready_count(),
        0,
        "a result built under old settings is dropped"
    );

    cache.sync_settings(&settings, 160);
    assert_eq!(
        cache.max_px(),
        160,
        "a new display scale rebuilds at the new size"
    );
}

#[test]
fn sync_settings_preserves_in_flight_count_until_stale_jobs_finish() {
    let mut settings = Settings::default();
    let mut cache = ThumbnailCache::default();
    cache.sync_settings(&settings, 80);

    for i in 0..MAX_THUMBNAIL_JOBS + 1 {
        cache.get_or_request(&key(&format!("busy_{i}.png")));
    }
    let stale_jobs = cache.start_jobs();
    assert_eq!(stale_jobs.len(), MAX_THUMBNAIL_JOBS);
    assert_eq!(cache.in_flight_count(), MAX_THUMBNAIL_JOBS);

    settings.thumbnail_max_file_size_mb = 42;
    cache.sync_settings(&settings, 80);
    assert_eq!(cache.in_flight_count(), MAX_THUMBNAIL_JOBS);
    cache.get_or_request(&key("fresh.png"));
    assert!(
        cache.start_jobs().is_empty(),
        "stale workers still occupy the pool until they finish"
    );

    for job in stale_jobs {
        assert!(!cache.finish(&job, Some(picture())));
    }
    assert_eq!(cache.in_flight_count(), 0);
    assert_eq!(cache.ready_count(), 0, "stale results were dropped");
    assert_eq!(cache.start_jobs().len(), 1, "fresh job can now start");
}

#[test]
fn cancel_pending_clears_queue_and_keeps_ready_cache() {
    let mut cache = ThumbnailCache::default();
    cache.sync_settings(&Settings::default(), 80);
    let ready = key("ready.png");
    let queued = key("queued.png");
    cache.get_or_request(&ready);
    let job = cache.start_jobs().remove(0);
    assert!(cache.finish(&job, Some(picture())));

    assert!(cache.get_or_request(&queued).is_none());
    assert_eq!(cache.queued_count(), 1);
    cache.cancel_pending();
    assert_eq!(cache.queued_count(), 0);
    assert_eq!(cache.ready_count(), 1);
    assert!(cache.get_or_request(&ready).is_some());
}

#[test]
fn failed_slots_are_bounded() {
    let mut cache = ThumbnailCache::default();
    cache.sync_settings(&Settings::default(), 80);
    let first = key("broken_0.png");
    cache.get_or_request(&first);
    let job = cache.start_jobs().remove(0);
    assert!(cache.finish(&job, None));

    cache.begin_frame();
    for i in 1..=MAX_FAILED_THUMBNAILS + 10 {
        let k = key(&format!("broken_{i}.png"));
        cache.get_or_request(&k);
        for job in cache.start_jobs() {
            assert!(cache.finish(&job, None));
        }
    }

    assert!(cache.get_or_request(&first).is_none());
    assert_eq!(
        cache.queued_count(),
        1,
        "oldest failure was evicted and can be queued again"
    );
}

/// Runs every queued job, answering with `image`, and returns the keys in the order they started.
fn run_jobs(
    cache: &mut ThumbnailCache,
    image: impl Fn() -> Option<Arc<gpui::RenderImage>>,
) -> Vec<ThumbnailKey> {
    let mut started = Vec::new();
    loop {
        let jobs = cache.start_jobs();
        if jobs.is_empty() {
            return started;
        }
        for job in jobs {
            assert!(cache.finish(&job, image()));
            started.push(job.key);
        }
    }
}

fn keys(prefix: &str, count: usize) -> Vec<ThumbnailKey> {
    (0..count)
        .map(|i| key(&format!("{prefix}_{i}.png")))
        .collect()
}

#[test]
fn visible_tiles_start_from_the_top() {
    let mut cache = ThumbnailCache::default();
    cache.sync_settings(&Settings::default(), 80);
    let tiles = keys("tile", 9);

    cache.begin_frame();
    for k in &tiles[..6] {
        cache.get_or_request(k);
    }
    cache.begin_frame();
    for k in &tiles[3..] {
        cache.get_or_request(k);
    }
    assert_eq!(
        run_jobs(&mut cache, || Some(picture())),
        [&tiles[3..], &tiles[..3]].concat(),
        "the newest screen goes first, from its top row down"
    );
}

#[test]
fn a_full_queue_drops_what_is_furthest_from_the_top_of_the_screen() {
    let mut cache = ThumbnailCache::default();
    cache.sync_settings(&Settings::default(), 80);
    let old = keys("old", MAX_QUEUED_THUMBNAILS / 2);
    let screen = keys("screen", MAX_QUEUED_THUMBNAILS + 5);

    cache.begin_frame();
    for k in &old {
        cache.get_or_request(k);
    }
    cache.begin_frame();
    for k in &screen {
        cache.get_or_request(k);
    }
    assert_eq!(cache.queued_count(), MAX_QUEUED_THUMBNAILS);
    assert_eq!(
        run_jobs(&mut cache, || Some(picture())),
        screen[..MAX_QUEUED_THUMBNAILS]
    );
}

#[test]
fn a_size_change_keeps_pictures_until_replaced() {
    let settings = Settings::default();
    let mut cache = ThumbnailCache::default();
    cache.sync_settings(&settings, 80);
    // More than the queue holds, so some tiles wait without a place in it.
    let screen = keys("screen", MAX_QUEUED_THUMBNAILS + 40);
    let off_screen = keys("off", MAX_READY_THUMBNAILS - screen.len());
    let running = key("running.png");

    for tiles in [&off_screen, &screen] {
        for chunk in tiles.chunks(MAX_QUEUED_THUMBNAILS) {
            cache.begin_frame();
            for k in chunk {
                cache.get_or_request(k);
            }
            run_jobs(&mut cache, || Some(picture()));
        }
    }
    assert_eq!(cache.ready_count(), MAX_READY_THUMBNAILS);
    cache.get_or_request(&running);
    let late = cache.start_jobs().remove(0);

    cache.sync_settings(&settings, 160);
    cache.begin_frame();
    assert!(cache.get_or_request(&running).is_none());
    let old: Vec<_> = screen
        .iter()
        .map(|k| {
            cache
                .get_or_request(k)
                .expect("the picture of the old size is still shown")
        })
        .collect();
    assert!(
        cache.take_evicted().is_empty(),
        "nothing is released while it is still shown"
    );

    assert!(
        !cache.finish(&late, Some(picture())),
        "a late result of the previous size is ignored"
    );
    assert!(cache.get_cached(&running).is_none());

    let mut rebuilt = Vec::new();
    for _ in 0..2 {
        cache.begin_frame();
        cache.get_or_request(&running);
        for k in &screen {
            assert!(cache.get_or_request(k).is_some());
        }
        loop {
            let jobs = cache.start_jobs();
            if jobs.is_empty() {
                break;
            }
            for job in jobs {
                assert!(cache.finish(&job, Some(picture())));
                assert!(cache.ready_count() <= MAX_READY_THUMBNAILS);
                rebuilt.push(job.key);
            }
        }
    }
    assert_eq!(
        rebuilt[0], running,
        "a job cut short by the size change is requested again"
    );
    assert_eq!(rebuilt.len(), screen.len() + 1, "each tile is rebuilt once");

    let released: Vec<_> = cache.take_evicted().iter().map(|image| image.id).collect();
    assert!(
        old.iter().all(|image| released.contains(&image.id)),
        "replaced pictures go back to the GPU atlas"
    );
    assert_eq!(
        released.len(),
        screen.len() + 1,
        "and one picture off screen made room for the new tile"
    );
    for (k, old) in screen.iter().zip(&old) {
        assert_ne!(cache.get_cached(k).unwrap().id, old.id);
    }
}

#[test]
fn a_kept_picture_survives_navigation_and_a_failed_rebuild() {
    let mut settings = Settings::default();
    let mut cache = ThumbnailCache::default();
    cache.sync_settings(&settings, 80);
    let k = key("photo.png");
    cache.get_or_request(&k);
    run_jobs(&mut cache, || Some(picture()));

    cache.sync_settings(&settings, 160);
    assert!(cache.get_or_request(&k).is_some());
    cache.cancel_pending();
    assert!(cache.get_or_request(&k).is_some());
    assert_eq!(cache.queued_count(), 1, "the new size is asked for again");

    run_jobs(&mut cache, || None);
    assert!(cache.get_or_request(&k).is_some());
    assert_eq!(cache.queued_count(), 0, "failures are not retried");
    assert!(cache.take_evicted().is_empty());

    settings.thumbnails_enabled = false;
    cache.sync_settings(&settings, 160);
    assert!(cache.get_cached(&k).is_none());
    assert_eq!(cache.take_evicted().len(), 1);
}

/// Draws the same screen until it settles, and returns how many jobs it took.
fn settle_screen(
    cache: &mut ThumbnailCache,
    on_screen: &[ThumbnailKey],
    image: impl Fn() -> Option<Arc<gpui::RenderImage>>,
) -> usize {
    let mut jobs = 0;
    for _ in 0..on_screen.len().div_ceil(MAX_QUEUED_THUMBNAILS) {
        cache.begin_frame();
        for k in on_screen {
            cache.get_or_request(k);
        }
        jobs += run_jobs(cache, &image).len();
    }
    cache.begin_frame();
    for k in on_screen {
        cache.get_or_request(k);
    }
    assert_eq!(cache.queued_count(), 0, "a settled screen asks for nothing");
    jobs
}

#[test]
fn pictures_on_screen_are_never_evicted() {
    let mut cache = ThumbnailCache::default();
    cache.sync_settings(&Settings::default(), 80);
    let on_screen = keys("tile", MAX_READY_THUMBNAILS + 88);

    let jobs = settle_screen(&mut cache, &on_screen, || Some(picture()));
    assert_eq!(jobs, on_screen.len(), "a picture was built twice");
    assert!(on_screen.iter().all(|k| cache.get_cached(k).is_some()));
    assert!(cache.take_evicted().is_empty());

    cache.begin_frame();
    cache.get_or_request(&key("next_screen.png"));
    run_jobs(&mut cache, || Some(picture()));
    assert_eq!(
        cache.ready_count(),
        MAX_READY_THUMBNAILS,
        "pictures that left the screen go back under the cap"
    );
    assert_eq!(
        cache.take_evicted().len(),
        on_screen.len() + 1 - MAX_READY_THUMBNAILS
    );
}

#[test]
fn broken_files_on_screen_are_not_retried() {
    let mut cache = ThumbnailCache::default();
    cache.sync_settings(&Settings::default(), 80);
    let on_screen = keys("broken", MAX_FAILED_THUMBNAILS + 88);

    let jobs = settle_screen(&mut cache, &on_screen, || None);
    assert_eq!(jobs, on_screen.len(), "a broken file was tried twice");
}

#[test]
fn a_changed_file_is_a_new_key() {
    let path = PathBuf::from("/pics/a.png");
    let location = Location::Local(path.clone());
    let before = Entry::new("a.png".into(), path.clone(), false).with_size(10);
    let after = Entry::new("a.png".into(), path, false).with_size(11);
    assert_ne!(
        ThumbnailKey::for_entry(location.clone(), &before),
        ThumbnailKey::for_entry(location, &after)
    );
}

fn image_fixture(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "kwati_test_thumbnails_{name}_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("album.png")).unwrap();
    RgbaImage::from_pixel(64, 32, Rgba([0, 128, 255, 255]))
        .save(root.join("photo.png"))
        .unwrap();
    RgbaImage::from_pixel(8, 8, Rgba([0, 0, 0, 255]))
        .save(root.join("small.bmp"))
        .unwrap();
    fs::write(root.join("broken.png"), b"not a png").unwrap();
    fs::write(root.join("notes.txt"), b"text").unwrap();
    root
}

fn open_window<'a>(
    cx: &'a mut TestAppContext,
    dir: &Path,
    mode: ViewMode,
) -> (Entity<MainView>, &'a mut VisualTestContext) {
    let location = Location::Local(dir.to_path_buf());
    let (main, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            let mut state = AppState::new(location);
            state.attach(cx);
            state.reload_entries();
            state.set_view_mode(mode);
            state
        });
        MainView::new(state, window, cx)
    });
    cx.simulate_resize(size(px(1024.), px(720.)));
    cx.run_until_parked();
    (main, cx)
}

fn ready_thumbnails(main: &Entity<MainView>, cx: &mut VisualTestContext) -> usize {
    main.read_with(cx, |main, cx| main.list.read(cx).ready_thumbnail_count())
}

fn wait_until(
    cx: &mut VisualTestContext,
    timeout: Duration,
    mut condition: impl FnMut(&mut VisualTestContext) -> bool,
) {
    let deadline = Instant::now() + timeout;
    loop {
        cx.run_until_parked();
        if condition(cx) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for thumbnail condition"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[gpui::test]
fn grid_builds_thumbnails_only_for_decodable_listed_images(cx: &mut TestAppContext) {
    let dir = image_fixture("grid");
    let (main, cx) = open_window(cx, &dir, ViewMode::Grid);
    wait_until(cx, Duration::from_secs(5), |cx| {
        ready_thumbnails(&main, cx) == 2
    });
    assert_eq!(
        ready_thumbnails(&main, cx),
        2,
        "photo.png and small.bmp; not the folder, the text file, or the corrupt png"
    );

    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state
                .update_settings(|s| s.set_thumbnail_extensions("bmp").map_err(|e| e.join(",")))
                .unwrap();
            cx.notify();
        });
    });
    wait_until(cx, Duration::from_secs(5), |cx| {
        ready_thumbnails(&main, cx) == 1
    });
    assert_eq!(
        ready_thumbnails(&main, cx),
        1,
        "only the bmp is still wanted"
    );

    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state
                .update_settings(|s| {
                    s.thumbnails_enabled = false;
                    Ok(())
                })
                .unwrap();
            cx.notify();
        });
    });
    wait_until(cx, Duration::from_secs(5), |cx| {
        ready_thumbnails(&main, cx) == 0
    });
    assert_eq!(ready_thumbnails(&main, cx), 0);

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn list_modes_keep_icons_and_build_nothing(cx: &mut TestAppContext) {
    let dir = image_fixture("details");
    let (main, cx) = open_window(cx, &dir, ViewMode::Details);
    cx.run_until_parked();
    assert_eq!(ready_thumbnails(&main, cx), 0);

    let _ = fs::remove_dir_all(&dir);
}

fn minimal_pe_exe_with_png_icon(color: Rgba<u8>) -> Vec<u8> {
    let mut png_buf = std::io::Cursor::new(Vec::new());
    RgbaImage::from_pixel(32, 32, color)
        .write_to(&mut png_buf, image::ImageFormat::Png)
        .unwrap();
    let payload = png_buf.into_inner();
    let rsrc_rva: u32 = 0x2000;
    let rsrc_file_off: u32 = 0x200;
    const SUBDIR: u32 = 0x8000_0000;

    let mut rsrc = vec![0u8; 0x20];
    let write_dir_hdr = |buf: &mut [u8], off: usize, ids: u16| {
        buf[off + 14..off + 16].copy_from_slice(&ids.to_le_bytes());
    };
    let write_dir_entry = |buf: &mut [u8], off: usize, id: u32, val: u32| {
        buf[off..off + 4].copy_from_slice(&id.to_le_bytes());
        buf[off + 4..off + 8].copy_from_slice(&val.to_le_bytes());
    };
    let alloc = |buf: &mut Vec<u8>, len: usize| -> u32 {
        let off = buf.len() as u32;
        buf.resize(buf.len() + len, 0);
        off
    };

    write_dir_hdr(&mut rsrc, 0, 2);
    let icon_dir_off = alloc(&mut rsrc, 24);
    let group_dir_off = alloc(&mut rsrc, 24);
    write_dir_entry(&mut rsrc, 16, 3, SUBDIR | icon_dir_off);
    write_dir_entry(&mut rsrc, 24, 14, SUBDIR | group_dir_off);
    write_dir_hdr(&mut rsrc, icon_dir_off as usize, 1);
    write_dir_hdr(&mut rsrc, group_dir_off as usize, 1);

    let icon_lang_off = alloc(&mut rsrc, 24);
    let icon_data_off = alloc(&mut rsrc, 16);
    write_dir_entry(
        &mut rsrc,
        icon_dir_off as usize + 16,
        1,
        SUBDIR | icon_lang_off,
    );
    write_dir_hdr(&mut rsrc, icon_lang_off as usize, 1);
    write_dir_entry(&mut rsrc, icon_lang_off as usize + 16, 1033, icon_data_off);

    let group_lang_off = alloc(&mut rsrc, 24);
    let group_data_off = alloc(&mut rsrc, 16);
    write_dir_entry(
        &mut rsrc,
        group_dir_off as usize + 16,
        1,
        SUBDIR | group_lang_off,
    );
    write_dir_hdr(&mut rsrc, group_lang_off as usize, 1);
    write_dir_entry(
        &mut rsrc,
        group_lang_off as usize + 16,
        1033,
        group_data_off,
    );

    let mut grp = Vec::new();
    grp.extend_from_slice(&[0, 0, 1, 0, 1, 0]);
    grp.extend_from_slice(&[32, 32, 0, 0, 1, 0, 32, 0]);
    grp.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    grp.extend_from_slice(&1u16.to_le_bytes());
    let grp_off = rsrc.len() as u32;
    rsrc.extend_from_slice(&grp);
    rsrc[group_data_off as usize..group_data_off as usize + 4]
        .copy_from_slice(&(rsrc_rva + grp_off).to_le_bytes());
    rsrc[group_data_off as usize + 4..group_data_off as usize + 8]
        .copy_from_slice(&(grp.len() as u32).to_le_bytes());

    let payload_off = rsrc.len() as u32;
    rsrc.extend_from_slice(&payload);
    rsrc[icon_data_off as usize..icon_data_off as usize + 4]
        .copy_from_slice(&(rsrc_rva + payload_off).to_le_bytes());
    rsrc[icon_data_off as usize + 4..icon_data_off as usize + 8]
        .copy_from_slice(&(payload.len() as u32).to_le_bytes());

    let mut exe = vec![0u8; rsrc_file_off as usize + rsrc.len()];
    exe[0..2].copy_from_slice(b"MZ");
    let pe_off = 0x80usize;
    exe[0x3c..0x40].copy_from_slice(&(pe_off as u32).to_le_bytes());
    exe[pe_off..pe_off + 4].copy_from_slice(b"PE\0\0");
    exe[pe_off + 6..pe_off + 8].copy_from_slice(&1u16.to_le_bytes());
    exe[pe_off + 20..pe_off + 22].copy_from_slice(&240u16.to_le_bytes());
    let opt_off = pe_off + 24;
    exe[opt_off..opt_off + 2].copy_from_slice(&0x20bu16.to_le_bytes());
    exe[opt_off + 108..opt_off + 112].copy_from_slice(&16u32.to_le_bytes());
    let rsrc_dd_off = opt_off + 112 + 2 * 8;
    exe[rsrc_dd_off..rsrc_dd_off + 4].copy_from_slice(&rsrc_rva.to_le_bytes());
    exe[rsrc_dd_off + 4..rsrc_dd_off + 8].copy_from_slice(&(rsrc.len() as u32).to_le_bytes());
    let sec_off = opt_off + 240;
    exe[sec_off..sec_off + 5].copy_from_slice(b".rsrc");
    exe[sec_off + 8..sec_off + 12].copy_from_slice(&(rsrc.len() as u32).to_le_bytes());
    exe[sec_off + 12..sec_off + 16].copy_from_slice(&rsrc_rva.to_le_bytes());
    exe[sec_off + 16..sec_off + 20].copy_from_slice(&(rsrc.len() as u32).to_le_bytes());
    exe[sec_off + 20..sec_off + 24].copy_from_slice(&rsrc_file_off.to_le_bytes());
    exe[rsrc_file_off as usize..rsrc_file_off as usize + rsrc.len()].copy_from_slice(&rsrc);
    exe
}

#[gpui::test]
fn list_modes_extract_exe_icons_while_keeping_image_icons(cx: &mut TestAppContext) {
    let dir = image_fixture("list_exe");
    let icon_path = dir.join("launcher.svg");
    fs::write(
        dir.join("game.exe"),
        minimal_pe_exe_with_png_icon(Rgba([20, 120, 220, 255])),
    )
    .unwrap();
    fs::write(
        &icon_path,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="32"><rect width="32" height="32" fill="#00aa00"/></svg>"##,
    )
    .unwrap();
    fs::write(
        dir.join("app.desktop"),
        format!("[Desktop Entry]\nName=App\nIcon={}\n", icon_path.display()),
    )
    .unwrap();

    for mode in [ViewMode::Details, ViewMode::CompactList] {
        let (main, cx) = open_window(cx, &dir, mode);
        wait_until(cx, Duration::from_secs(5), |cx| {
            ready_thumbnails(&main, cx) == 2
        });
        assert_eq!(ready_thumbnails(&main, cx), 2);
    }

    let _ = fs::remove_dir_all(&dir);
}

fn folder_key(name: &str, show_hidden: bool, is_dark: bool) -> FolderPreviewKey {
    let path = PathBuf::from("/dirs").join(name);
    FolderPreviewKey::for_entry(
        Location::Local(path.clone()),
        &Entry::new(name.into(), path, true),
        show_hidden,
        is_dark,
    )
}

fn folder_data(total_items: usize, with_image: bool) -> FolderPreviewData {
    let mut item_images = HashMap::new();
    if with_image {
        item_images.insert(PathBuf::from("/dirs/item_0.png"), picture());
        item_images.insert(PathBuf::from("/dirs/item_1.pdf"), picture());
    }
    FolderPreviewData {
        summary: FolderPreviewSummary {
            total_items,
            file_count: total_items,
            ..Default::default()
        },
        pile_image: with_image.then(picture),
        item_images,
    }
}

#[test]
fn folder_preview_cache_limits_queue_and_evicts_pile_images() {
    let mut cache = FolderPreviewCache::default();
    cache.sync_settings(&Settings::default(), 96, 64);

    for i in 0..MAX_QUEUED_FOLDER_PREVIEWS + 5 {
        assert!(cache
            .get_or_request(&folder_key(&format!("q_{i}"), false, false))
            .is_none());
    }
    assert_eq!(cache.queued_count(), MAX_QUEUED_FOLDER_PREVIEWS);

    let mut cache = FolderPreviewCache::default();
    cache.sync_settings(&Settings::default(), 96, 64);
    let first = folder_key("first", false, false);
    cache.get_or_request(&first);
    let job = cache.start_jobs().remove(0);
    assert!(cache.finish(&job, Some(folder_data(3, true))));

    cache.begin_frame();
    for i in 0..MAX_READY_FOLDER_PREVIEWS {
        let k = folder_key(&format!("dir_{i}"), false, false);
        cache.get_or_request(&k);
        for job in cache.start_jobs() {
            assert!(cache.finish(&job, Some(folder_data(2, true))));
        }
    }

    assert_eq!(cache.ready_count(), MAX_READY_FOLDER_PREVIEWS);
    assert_eq!(
        cache.take_evicted().len(),
        3,
        "evicted folder pile image and all item_images must be returned for GPU atlas drop"
    );
    assert!(
        cache.get_or_request(&first).is_none(),
        "oldest folder preview was evicted"
    );
}

#[test]
fn folder_previews_on_screen_are_never_evicted() {
    let mut cache = FolderPreviewCache::default();
    cache.sync_settings(&Settings::default(), 96, 64);
    let on_screen: Vec<_> = (0..600)
        .map(|i| folder_key(&format!("dir_{i}"), false, false))
        .collect();

    let mut builds: HashMap<FolderPreviewKey, usize> = HashMap::new();
    for _ in 0..on_screen.len().div_ceil(MAX_QUEUED_FOLDER_PREVIEWS) {
        cache.begin_frame();
        for k in &on_screen {
            cache.get_or_request(k);
        }
        loop {
            let jobs = cache.start_jobs();
            if jobs.is_empty() {
                break;
            }
            for job in jobs {
                assert!(cache.finish(&job, Some(folder_data(2, true))));
                *builds.entry(job.key).or_default() += 1;
            }
        }
    }

    cache.begin_frame();
    for k in &on_screen {
        assert!(
            cache.get_or_request(k).is_some(),
            "a visible preview was evicted"
        );
    }
    assert!(
        cache.start_jobs().is_empty(),
        "a settled screen starts no job"
    );
    assert_eq!(builds.len(), on_screen.len());
    assert!(
        builds.values().all(|&n| n == 1),
        "a preview was built twice"
    );
    assert!(cache.take_evicted().is_empty());

    cache.begin_frame();
    cache.get_or_request(&folder_key("next_screen", false, false));
    let job = cache.start_jobs().remove(0);
    assert!(cache.finish(&job, Some(folder_data(2, true))));
    assert_eq!(
        cache.ready_count(),
        MAX_READY_FOLDER_PREVIEWS,
        "previews that left the screen go back under the cap"
    );
    assert_eq!(
        cache.take_evicted().len(),
        (on_screen.len() + 1 - MAX_READY_FOLDER_PREVIEWS) * 3,
        "their images are returned for GPU atlas drop"
    );
}

#[test]
fn unreadable_folders_on_screen_are_not_retried() {
    let mut cache = FolderPreviewCache::default();
    cache.sync_settings(&Settings::default(), 96, 64);
    let on_screen: Vec<_> = (0..MAX_FAILED_FOLDER_PREVIEWS + 40)
        .map(|i| folder_key(&format!("locked_{i}"), false, false))
        .collect();

    let mut attempts = 0;
    for _ in 0..on_screen.len().div_ceil(MAX_QUEUED_FOLDER_PREVIEWS) {
        cache.begin_frame();
        for k in &on_screen {
            cache.get_or_request(k);
        }
        loop {
            let jobs = cache.start_jobs();
            if jobs.is_empty() {
                break;
            }
            for job in jobs {
                assert!(cache.finish(&job, None));
                attempts += 1;
            }
        }
    }
    assert_eq!(attempts, on_screen.len());

    cache.begin_frame();
    for k in &on_screen {
        assert!(cache.get_or_request(k).is_none());
    }
    assert!(
        cache.start_jobs().is_empty(),
        "a visible unreadable folder was tried again"
    );

    cache.begin_frame();
    cache.get_or_request(&folder_key("next_screen", false, false));
    let job = cache.start_jobs().remove(0);
    assert!(cache.finish(&job, None));
    assert_eq!(
        cache.failed_count(),
        MAX_FAILED_FOLDER_PREVIEWS,
        "failures that left the screen go back under the cap"
    );
}

/// Draws `on_screen` and runs every job that follows, answering with `data`, until nothing is asked
/// for. Returns the keys built.
fn settle_folders(
    cache: &mut FolderPreviewCache,
    on_screen: &[FolderPreviewKey],
    data: impl Fn() -> Option<FolderPreviewData>,
) -> Vec<FolderPreviewKey> {
    let mut built = Vec::new();
    loop {
        cache.begin_frame();
        for k in on_screen {
            cache.get_or_request(k);
        }
        let built_before = built.len();
        loop {
            let jobs = cache.start_jobs();
            if jobs.is_empty() {
                break;
            }
            for job in jobs {
                assert!(cache.finish(&job, data()));
                assert!(cache.ready_count() <= MAX_READY_FOLDER_PREVIEWS);
                built.push(job.key);
            }
        }
        if built.len() == built_before {
            return built;
        }
    }
}

#[test]
fn a_size_change_keeps_folder_previews_until_replaced() {
    let mut settings = Settings::default();
    let mut cache = FolderPreviewCache::default();
    cache.sync_settings(&settings, 96, 64);
    let folders = |prefix: &str, count: usize| -> Vec<_> {
        (0..count)
            .map(|i| folder_key(&format!("{prefix}_{i}"), false, false))
            .collect()
    };
    // More than the queue holds, so some tiles wait without a place in it.
    let screen = folders("screen", MAX_QUEUED_FOLDER_PREVIEWS + 20);
    let off_screen = folders("off", MAX_READY_FOLDER_PREVIEWS - screen.len());
    for tiles in [&off_screen, &screen] {
        settle_folders(&mut cache, tiles, || Some(folder_data(2, true)));
    }
    assert_eq!(cache.ready_count(), MAX_READY_FOLDER_PREVIEWS);

    cache.sync_settings(&settings, 152, 100);
    cache.begin_frame();
    for k in &screen {
        assert!(
            cache.get_or_request(k).is_some(),
            "the preview of the old size is still shown"
        );
    }
    assert!(
        cache.take_evicted().is_empty(),
        "nothing is released while it is still shown"
    );

    let rebuilt = settle_folders(&mut cache, &screen, || Some(folder_data(2, true)));
    assert_eq!(rebuilt.len(), screen.len(), "each tile is rebuilt once");
    assert_eq!(cache.ready_count(), MAX_READY_FOLDER_PREVIEWS);
    assert_eq!(
        cache.take_evicted().len(),
        screen.len() * 3,
        "the pile and item images of replaced previews go back to the GPU atlas"
    );

    cache.sync_settings(&settings, 184, 124);
    let failed = settle_folders(&mut cache, &screen, || None);
    assert_eq!(failed.len(), screen.len(), "failures are not retried");
    assert!(cache.get_or_request(&screen[0]).is_some());
    assert!(cache.take_evicted().is_empty());

    settings.thumbnails_enabled = false;
    cache.sync_settings(&settings, 184, 124);
    assert!(cache.get_cached(&screen[0]).is_none());
    assert_eq!(cache.take_evicted().len(), MAX_READY_FOLDER_PREVIEWS * 3);
}

#[test]
fn folder_preview_cache_cancel_pending_bumps_generation_and_preserves_running() {
    let mut cache = FolderPreviewCache::default();
    cache.sync_settings(&Settings::default(), 96, 64);

    let ready = folder_key("ready", false, true);
    cache.get_or_request(&ready);
    let ready_job = cache.start_jobs().remove(0);
    assert!(cache.finish(&ready_job, Some(folder_data(5, true))));

    for i in 0..MAX_THUMBNAIL_JOBS + 2 {
        cache.get_or_request(&folder_key(&format!("busy_{i}"), false, true));
    }
    let stale_jobs = cache.start_jobs();
    assert_eq!(stale_jobs.len(), MAX_THUMBNAIL_JOBS);
    assert_eq!(cache.in_flight_count(), MAX_THUMBNAIL_JOBS);
    assert_eq!(cache.queued_count(), 2);

    let gen_before = cache.generation();
    cache.cancel_pending();
    assert_ne!(cache.generation(), gen_before);
    assert_eq!(cache.queued_count(), 0);
    assert_eq!(
        cache.in_flight_count(),
        MAX_THUMBNAIL_JOBS,
        "cancel_pending must never reset running worker count"
    );
    assert_eq!(cache.ready_count(), 1);
    assert!(cache.get_or_request(&ready).is_some());

    cache.get_or_request(&folder_key("fresh", false, true));
    assert!(
        cache.start_jobs().is_empty(),
        "stale workers still occupy slots until completion"
    );

    for job in stale_jobs {
        assert!(!cache.finish(&job, Some(folder_data(1, true))));
    }
    assert_eq!(cache.in_flight_count(), 0);
    assert_eq!(cache.ready_count(), 1, "stale results were dropped");
    assert_eq!(cache.start_jobs().len(), 1);
}

#[test]
fn folder_preview_cache_theme_and_hidden_change_invalidate_key() {
    let mut cache = FolderPreviewCache::default();
    cache.sync_settings(&Settings::default(), 96, 64);

    let light = folder_key("docs", false, false);
    let dark = folder_key("docs", false, true);
    let hidden = folder_key("docs", true, true);
    assert_ne!(light, dark);
    assert_ne!(dark, hidden);

    cache.get_or_request(&light);
    let job = cache.start_jobs().remove(0);
    assert!(cache.finish(&job, Some(folder_data(4, true))));
    assert!(cache.get_or_request(&light).is_some());
    assert!(
        cache.get_or_request(&dark).is_none(),
        "switching theme must miss and re-queue with the new palette"
    );
    assert!(
        cache.get_or_request(&hidden).is_none(),
        "toggling hidden files must miss and re-inspect"
    );
    assert_eq!(cache.queued_count(), 2);
}

#[test]
fn folder_preview_cache_sync_settings_and_failed_bounds() {
    let mut settings = Settings::default();
    let mut cache = FolderPreviewCache::default();
    cache.sync_settings(&settings, 96, 64);

    let ready = folder_key("ready", false, false);
    let busy = folder_key("busy", false, false);
    cache.get_or_request(&ready);
    let ready_job = cache.start_jobs().remove(0);
    assert!(cache.finish(&ready_job, Some(folder_data(3, true))));

    cache.get_or_request(&busy);
    let busy_job = cache.start_jobs().remove(0);
    assert_eq!(cache.in_flight_count(), 1);

    settings.thumbnails_enabled = false;
    cache.sync_settings(&settings, 96, 64);
    assert_eq!(cache.ready_count(), 0);
    assert_eq!(
        cache.take_evicted().len(),
        3,
        "sync_settings must return evicted pile image and all item_images"
    );
    assert_eq!(cache.in_flight_count(), 1);
    assert!(!cache.finish(&busy_job, Some(folder_data(1, true))));
    assert_eq!(cache.in_flight_count(), 0);

    settings.thumbnails_enabled = true;
    cache.sync_settings(&settings, 152, 100);
    assert_eq!((cache.width_px(), cache.height_px()), (152, 100));

    let first_fail = folder_key("fail_0", false, false);
    cache.get_or_request(&first_fail);
    let job = cache.start_jobs().remove(0);
    assert!(cache.finish(&job, None));
    cache.begin_frame();
    for i in 1..=MAX_FAILED_FOLDER_PREVIEWS + 5 {
        let k = folder_key(&format!("fail_{i}"), false, false);
        cache.get_or_request(&k);
        for job in cache.start_jobs() {
            assert!(cache.finish(&job, None));
        }
    }
    assert!(cache.get_or_request(&first_fail).is_none());
    assert_eq!(cache.queued_count(), 1);
}

fn ready_folder_previews(main: &Entity<MainView>, cx: &mut VisualTestContext) -> usize {
    main.read_with(cx, |main, cx| {
        main.list.read(cx).ready_folder_preview_count()
    })
}

#[gpui::test]
fn grid_builds_folder_previews_and_respects_toggle(cx: &mut TestAppContext) {
    let dir =
        std::env::temp_dir().join(format!("kwati_test_folder_previews_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let populated = dir.join("populated");
    let empty = dir.join("empty");
    fs::create_dir_all(&populated).unwrap();
    fs::create_dir_all(&empty).unwrap();
    fs::write(populated.join("notes.txt"), b"hello").unwrap();
    RgbaImage::from_pixel(32, 32, Rgba([10, 120, 200, 255]))
        .save(populated.join("pic.png"))
        .unwrap();

    let (main, cx) = open_window(cx, &dir, ViewMode::Details);
    cx.run_until_parked();
    assert_eq!(ready_folder_previews(&main, cx), 0);

    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state.set_view_mode(ViewMode::Grid);
            cx.notify();
        });
    });
    wait_until(cx, Duration::from_secs(5), |cx| {
        ready_folder_previews(&main, cx) == 2
    });
    assert_eq!(ready_folder_previews(&main, cx), 2);
    assert_eq!(
        main.read_with(cx, |main, cx| {
            main.list
                .read(cx)
                .ready_folder_preview_item_image_count(&Location::Local(populated.clone()))
        }),
        Some(1),
        "populated folder with pic.png must keep its decoded item thumbnail"
    );
    assert_eq!(
        main.read_with(cx, |main, cx| {
            main.list
                .read(cx)
                .ready_folder_preview_item_image_count(&Location::Local(empty.clone()))
        }),
        Some(0),
        "empty folder must have no item thumbnails"
    );

    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state
                .update_settings(|s| {
                    s.thumbnails_enabled = false;
                    Ok(())
                })
                .unwrap();
            cx.notify();
        });
    });
    wait_until(cx, Duration::from_secs(5), |cx| {
        ready_folder_previews(&main, cx) == 0
    });
    assert_eq!(ready_folder_previews(&main, cx), 0);

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn grid_keeps_visible_folder_previews_and_evicts_them_after_leaving(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("kwati_test_many_folders_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let many = dir.join("many");
    let next = dir.join("next");
    let on_screen = MAX_READY_FOLDER_PREVIEWS + 20;
    for i in 0..on_screen {
        fs::create_dir_all(many.join(format!("dir_{i}"))).unwrap();
    }
    fs::create_dir_all(next.join("inner")).unwrap();

    let (main, cx) = open_window(cx, &many, ViewMode::Grid);
    cx.simulate_resize(size(px(4000.), px(4000.)));
    wait_until(cx, Duration::from_secs(20), |cx| {
        ready_folder_previews(&main, cx) == on_screen
    });

    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state.navigate_to(Location::Local(next.clone()));
            cx.notify();
        });
    });
    wait_until(cx, Duration::from_secs(5), |cx| {
        ready_folder_previews(&main, cx) == MAX_READY_FOLDER_PREVIEWS
    });

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn grid_keeps_visible_pictures_and_evicts_them_after_leaving(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("kwati_test_many_pictures_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let many = dir.join("many");
    let next = dir.join("next");
    fs::create_dir_all(&many).unwrap();
    fs::create_dir_all(&next).unwrap();
    let on_screen = MAX_READY_THUMBNAILS + 20;
    for i in 0..on_screen {
        RgbaImage::from_pixel(1, 1, Rgba([0, 128, 255, 255]))
            .save(many.join(format!("dot_{i}.png")))
            .unwrap();
    }
    fs::copy(many.join("dot_0.png"), next.join("dot.png")).unwrap();

    let (main, cx) = open_window(cx, &many, ViewMode::Grid);
    cx.simulate_resize(size(px(4000.), px(4000.)));
    wait_until(cx, Duration::from_secs(20), |cx| {
        ready_thumbnails(&main, cx) == on_screen
    });

    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state.navigate_to(Location::Local(next.clone()));
            cx.notify();
        });
    });
    wait_until(cx, Duration::from_secs(5), |cx| {
        ready_thumbnails(&main, cx) == MAX_READY_THUMBNAILS
    });

    let _ = fs::remove_dir_all(&dir);
}

/// A folder of 300 files in which only those named in `pictures` are images.
fn long_folder(name: &str, pictures: impl Fn(usize) -> bool) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("kwati_test_{name}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    for i in 0..300 {
        if pictures(i) {
            RgbaImage::from_pixel(1, 1, Rgba([0, 128, 255, 255]))
                .save(dir.join(format!("{i:03}.png")))
                .unwrap();
        } else {
            fs::write(dir.join(format!("{i:03}.txt")), b"text").unwrap();
        }
    }
    dir
}

fn assert_loads_one_picture(main: &Entity<MainView>, cx: &mut VisualTestContext) {
    wait_until(cx, Duration::from_secs(5), |cx| {
        ready_thumbnails(main, cx) >= 1
    });
    std::thread::sleep(Duration::from_millis(200));
    cx.run_until_parked();
    assert_eq!(ready_thumbnails(main, cx), 1, "a row off screen was loaded");
}

#[gpui::test]
fn a_scrolled_grid_does_not_load_its_first_row(cx: &mut TestAppContext) {
    let dir = long_folder("scrolled_grid", |i| i < 100 || i == 299);
    let (main, cx) = open_window(cx, &dir, ViewMode::Details);
    let set_enabled = |enabled: bool, cx: &mut VisualTestContext| {
        main.update(cx, |main, cx| {
            main.app_state.update(cx, |state, cx| {
                state
                    .update_settings(|s| {
                        s.thumbnails_enabled = enabled;
                        Ok(())
                    })
                    .unwrap();
                state.set_view_mode(ViewMode::Grid);
                cx.notify();
            });
        });
        cx.run_until_parked();
    };
    set_enabled(false, cx);
    main.update(cx, |main, cx| {
        main.list.update(cx, |list, cx| {
            list.scroll_to_bottom();
            cx.notify();
        });
    });
    cx.run_until_parked();

    set_enabled(true, cx);
    assert_loads_one_picture(&main, cx);

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn a_grid_opened_from_a_scrolled_list_loads_only_its_top(cx: &mut TestAppContext) {
    let dir = long_folder("list_to_grid", |i| i == 0 || i >= 100);
    let (main, cx) = open_window(cx, &dir, ViewMode::Details);
    main.update(cx, |main, cx| {
        main.list.update(cx, |list, cx| {
            list.scroll_to_bottom();
            cx.notify();
        });
    });
    cx.run_until_parked();

    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            state.set_view_mode(ViewMode::Grid);
            cx.notify();
        });
    });
    assert_loads_one_picture(&main, cx);

    let _ = fs::remove_dir_all(&dir);
}
