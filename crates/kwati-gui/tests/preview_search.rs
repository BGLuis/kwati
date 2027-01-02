use std::ffi::OsString;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::sync::Mutex;
use std::time::{Duration, UNIX_EPOCH};

use gpui::{
    point, px, size, AppContext as _, Entity, Modifiers, ScrollDelta, ScrollWheelEvent,
    TestAppContext, VisualTestContext,
};
use kwati_core::{
    compress_entries, ArchiveFormat, ArchiveListing, ArchiveListingRow, CompressOptions, Entry,
    FileAccess, FixedOffset, Local, Location, MotionPreference,
};
use kwati_gui::actions::register_keybindings;
use kwati_gui::components::register_text_input_keybindings;
use kwati_gui::state::{AppState, PreviewKind};
use kwati_gui::views::preview_info::{information_rows, SelectionTotals};
use kwati_gui::views::preview_view::{
    archive_listing_summary, file_kind_label, format_folder_preview_count, generate_preview_for,
    generate_preview_for_with_options, is_image_path, prepare_preview_lines, prepare_preview_text,
    MetadataSummary, MAX_PREVIEW_LINES, MAX_PREVIEW_TEXT_BYTES,
};
use kwati_gui::views::search_view::{HitBatch, SearchView};
use kwati_gui::views::MainView;

#[test]
fn is_image_path_extensions() {
    assert!(is_image_path(&PathBuf::from("photo.png")));
    assert!(is_image_path(&PathBuf::from("photo.PNG")));
    assert!(is_image_path(&PathBuf::from("/path/to/img.jpg")));
    assert!(is_image_path(&PathBuf::from("vector.svg")));
    assert!(is_image_path(&PathBuf::from("anim.gif")));
    assert!(is_image_path(&PathBuf::from("picture.webp")));

    assert!(!is_image_path(&PathBuf::from("document.txt")));
    assert!(!is_image_path(&PathBuf::from("code.rs")));
    assert!(!is_image_path(&PathBuf::from("program.bin")));
}

#[test]
fn file_kind_label_detection() {
    assert_eq!(file_kind_label(&PathBuf::from("dir"), true, false), "Pasta");
    assert_eq!(
        file_kind_label(&PathBuf::from("test.png"), false, false),
        "Imagem"
    );
    assert_eq!(
        file_kind_label(&PathBuf::from("code.rs"), false, false),
        "Código-fonte Rust"
    );
    assert_eq!(
        file_kind_label(&PathBuf::from("README.md"), false, false),
        "Documento Markdown"
    );
    assert_eq!(
        file_kind_label(&PathBuf::from("data.bin"), false, true),
        "Arquivo binário"
    );
}

#[test]
fn preview_png_image_shows_image() {
    let temp_dir = std::env::temp_dir().join("kwati_preview_test_png");
    let _ = fs::remove_dir_all(&temp_dir);
    fs::create_dir_all(&temp_dir).unwrap();

    let png_path = temp_dir.join("sample.png");
    // Minimal valid 1x1 PNG bytes
    let minimal_png: [u8; 67] = [
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f,
        0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];
    let mut file = File::create(&png_path).unwrap();
    file.write_all(&minimal_png).unwrap();

    let (preview_data, summary) = generate_preview_for(&png_path);
    assert!(matches!(preview_data.kind, PreviewKind::Image(ref p) if p == &png_path));
    assert_eq!(summary.name, "sample.png");
    assert_eq!(summary.size, Some(minimal_png.len() as u64));
    assert!(summary.is_image);
    assert!(!summary.is_binary);

    let _ = fs::remove_dir_all(&temp_dir);
}

// Dotfiles are only hidden by Unix convention; Windows hides by file attribute instead.
#[cfg(unix)]
#[test]
fn preview_local_folder_inspects_shallow_summary_and_counts() {
    let temp_dir =
        std::env::temp_dir().join(format!("kwati_preview_test_folder_{}", std::process::id()));
    let _ = fs::remove_dir_all(&temp_dir);
    let target_dir = temp_dir.join("projects");
    fs::create_dir_all(target_dir.join("sub")).unwrap();
    fs::write(target_dir.join("notes.txt"), b"hello").unwrap();
    fs::write(target_dir.join("nested.rs"), b"fn main() {}").unwrap();
    fs::write(target_dir.join(".hidden"), b"secret").unwrap();
    // Nested file inside sub/ must NOT be counted (shallow inspection only).
    fs::write(target_dir.join("sub/deep.txt"), b"deep").unwrap();

    let (preview_data, meta) = generate_preview_for(&target_dir);
    match preview_data.kind {
        PreviewKind::Folder {
            ref name,
            summary: Some(ref summary),
        } => {
            assert_eq!(name, "projects");
            assert_eq!(summary.subfolder_count, 1);
            assert_eq!(summary.file_count, 2);
            assert_eq!(summary.total_items, 3);
            assert!(!summary.truncated);
            assert_eq!(summary.items.len(), 3);
            assert!(!summary.items.iter().any(|i| i.name == ".hidden"));
            assert_eq!(
                format_folder_preview_count(summary),
                "1 subpasta, 2 arquivos"
            );
        }
        other => panic!("expected PreviewKind::Folder with summary, got {:?}", other),
    }
    assert!(meta.is_dir);
    assert_eq!(meta.size, None);

    let (hidden_preview, _) = generate_preview_for_with_options(&target_dir, true);
    match hidden_preview.kind {
        PreviewKind::Folder {
            summary: Some(ref summary),
            ..
        } => {
            assert_eq!(summary.subfolder_count, 1);
            assert_eq!(summary.file_count, 3);
            assert_eq!(summary.total_items, 4);
            assert!(summary.items.iter().any(|i| i.name == ".hidden"));
        }
        other => panic!(
            "expected PreviewKind::Folder with hidden item, got {:?}",
            other
        ),
    }

    let truncated_summary = kwati_core::FolderPreviewSummary {
        items: Vec::new(),
        subfolder_count: 10,
        file_count: 246,
        total_items: 256,
        truncated: true,
    };
    assert_eq!(
        format_folder_preview_count(&truncated_summary),
        "256+ itens"
    );

    let hidden_only_truncated = kwati_core::FolderPreviewSummary {
        items: Vec::new(),
        subfolder_count: 0,
        file_count: 0,
        total_items: 0,
        truncated: true,
    };
    assert_eq!(
        format_folder_preview_count(&hidden_only_truncated),
        "Sem itens visíveis"
    );

    let _ = fs::remove_dir_all(&temp_dir);
}

#[test]
fn preview_empty_folder_reports_zero_items() {
    let temp_dir = std::env::temp_dir().join(format!(
        "kwati_preview_test_empty_folder_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&temp_dir);
    let empty_dir = temp_dir.join("empty");
    fs::create_dir_all(&empty_dir).unwrap();

    let (preview_data, meta) = generate_preview_for(&empty_dir);
    match preview_data.kind {
        PreviewKind::Folder {
            ref name,
            summary: Some(ref summary),
        } => {
            assert_eq!(name, "empty");
            assert_eq!(summary.total_items, 0);
            assert_eq!(summary.subfolder_count, 0);
            assert_eq!(summary.file_count, 0);
            assert!(summary.items.is_empty());
            assert!(!summary.truncated);
            assert_eq!(format_folder_preview_count(summary), "Pasta vazia");
        }
        other => panic!("expected empty PreviewKind::Folder, got {:?}", other),
    }
    assert!(meta.is_dir);

    let _ = fs::remove_dir_all(&temp_dir);
}

#[gpui::test]
fn folder_preview_builds_pile_image_off_thread_and_clears_on_close(cx: &mut TestAppContext) {
    let temp_dir =
        std::env::temp_dir().join(format!("kwati_preview_folder_async_{}", std::process::id()));
    let _ = fs::remove_dir_all(&temp_dir);
    let docs_dir = temp_dir.join("docs");
    let empty_dir = temp_dir.join("empty");
    fs::create_dir_all(&docs_dir).unwrap();
    fs::create_dir_all(&empty_dir).unwrap();
    fs::write(docs_dir.join("notes.txt"), b"hello folder preview").unwrap();
    image::RgbaImage::from_pixel(64, 64, image::Rgba([180, 90, 50, 255]))
        .save(docs_dir.join("cover.png"))
        .unwrap();

    cx.update(|cx| {
        register_keybindings(cx);
        register_text_input_keybindings(cx);
    });

    let location = Location::Local(temp_dir.clone());
    let (main, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            let mut state = AppState::new(location);
            state.attach(cx);
            state.reload_entries();
            state
        });
        MainView::new(state, window, cx)
    });
    cx.run_until_parked();

    // Select `docs` (first sorted entry).
    main.update(cx, |main, cx| {
        main.list.update(cx, |list, cx| {
            list.select_next(cx);
        });
    });
    cx.executor().advance_clock(Duration::from_millis(60));

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        cx.run_until_parked();
        let ready = main.read_with(cx, |main, cx| main.preview.read(cx).has_decoded_image());
        if ready {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for folder pile preview image"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    let (dims, folder_total) = main.read_with(cx, |main, cx| {
        let dims = main.preview.read(cx).decoded_image_dimensions();
        let total = main
            .app_state
            .read(cx)
            .preview_state
            .as_ref()
            .and_then(|p| match &p.kind {
                PreviewKind::Folder {
                    summary: Some(s), ..
                } => Some(s.total_items),
                _ => None,
            });
        (dims, total)
    });
    assert_eq!(dims, Some((220, 152)));
    assert_eq!(folder_total, Some(2));

    // Toggling Light <-> Dark theme while a folder is selected rebuilds pile image palette.
    let initial_dark = main
        .read_with(cx, |main, cx| {
            main.preview.read(cx).decoded_folder_is_dark()
        })
        .expect("folder pile palette flag should be recorded");
    let next_pref = if initial_dark {
        kwati_core::ThemePreference::Light
    } else {
        kwati_core::ThemePreference::Dark
    };
    cx.update(|_window, cx| {
        kwati_gui::theme::Theme::apply(next_pref, gpui::WindowAppearance::Dark, cx);
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        cx.run_until_parked();
        let updated_dark = main.read_with(cx, |main, cx| {
            main.preview.read(cx).decoded_folder_is_dark()
        });
        if updated_dark == Some(!initial_dark) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for folder pile preview image to rebuild for theme change"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    // Switch to `empty` folder: pile image must be released and summary reports 0 items.
    main.update(cx, |main, cx| {
        main.list.update(cx, |list, cx| {
            list.select_next(cx);
        });
    });
    cx.executor().advance_clock(Duration::from_millis(60));
    cx.run_until_parked();

    let (empty_has_img, empty_total) = main.read_with(cx, |main, cx| {
        let has_img = main.preview.read(cx).has_decoded_image();
        let total = main
            .app_state
            .read(cx)
            .preview_state
            .as_ref()
            .and_then(|p| match &p.kind {
                PreviewKind::Folder {
                    summary: Some(s), ..
                } => Some(s.total_items),
                _ => None,
            });
        (has_img, total)
    });
    assert!(
        !empty_has_img,
        "empty folder must not retain a pile RenderImage"
    );
    assert_eq!(empty_total, Some(0));

    // Switch back to `docs` and close preview: pile image must be released.
    main.update(cx, |main, cx| {
        main.list.update(cx, |list, cx| {
            list.select_previous(cx);
        });
    });
    cx.executor().advance_clock(Duration::from_millis(60));
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        cx.run_until_parked();
        if main.read_with(cx, |main, cx| main.preview.read(cx).has_decoded_image()) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for folder pile preview image after switching back"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    cx.simulate_keystrokes("alt-p");
    cx.run_until_parked();
    let cleared = main.read_with(cx, |main, cx| !main.preview.read(cx).has_decoded_image());
    assert!(
        cleared,
        "closing preview must release folder pile RenderImage"
    );

    let _ = fs::remove_dir_all(&temp_dir);
}

#[test]
fn preview_text_file_bounded() {
    let temp_dir = std::env::temp_dir().join("kwati_preview_test_text");
    let _ = fs::remove_dir_all(&temp_dir);
    fs::create_dir_all(&temp_dir).unwrap();

    let text_path = temp_dir.join("sample.txt");
    let content = "Hello Kwati File Explorer\nThis is a bounded preview test.";
    let mut file = File::create(&text_path).unwrap();
    file.write_all(content.as_bytes()).unwrap();

    let (preview_data, summary) = generate_preview_for(&text_path);
    match preview_data.kind {
        PreviewKind::Text(ref text) => {
            assert_eq!(text, content);
        }
        other => panic!("expected PreviewKind::Text, got {:?}", other),
    }
    assert_eq!(summary.name, "sample.txt");
    assert_eq!(summary.size, Some(content.len() as u64));
    assert!(!summary.is_image);
    assert!(!summary.is_binary);

    // Large file test: truncated to MAX_PREVIEW_TEXT_BYTES (8 KiB) for fast UI preview
    let large_path = temp_dir.join("large.txt");
    let large_content = "A".repeat(100_000);
    let mut large_file = File::create(&large_path).unwrap();
    large_file.write_all(large_content.as_bytes()).unwrap();

    let (large_preview, large_summary) = generate_preview_for(&large_path);
    match large_preview.kind {
        PreviewKind::Text(ref text) => {
            assert_eq!(text.len(), MAX_PREVIEW_TEXT_BYTES);
        }
        other => panic!("expected PreviewKind::Text, got {:?}", other),
    }
    assert_eq!(large_summary.size, Some(100_000));

    let _ = fs::remove_dir_all(&temp_dir);
}

#[test]
fn preview_binary_file_shows_name_and_size_only() {
    let temp_dir = std::env::temp_dir().join("kwati_preview_test_binary");
    let _ = fs::remove_dir_all(&temp_dir);
    fs::create_dir_all(&temp_dir).unwrap();

    let bin_path = temp_dir.join("program.bin");
    let binary_bytes = vec![0x7f, 0x45, 0x4c, 0x46, 0x00, 0x01, 0x02, 0xff];
    let mut file = File::create(&bin_path).unwrap();
    file.write_all(&binary_bytes).unwrap();

    let (preview_data, summary) = generate_preview_for(&bin_path);
    match preview_data.kind {
        PreviewKind::Binary { ref name, size } => {
            assert_eq!(name, "program.bin");
            assert_eq!(size, binary_bytes.len() as u64);
        }
        other => panic!("expected PreviewKind::Binary, got {:?}", other),
    }
    assert_eq!(summary.name, "program.bin");
    assert_eq!(summary.size, Some(binary_bytes.len() as u64));
    assert!(summary.is_binary);
    assert!(!summary.is_image);

    let _ = fs::remove_dir_all(&temp_dir);
}

#[test]
fn preview_replacement_and_navigation() {
    let temp_dir = std::env::temp_dir().join("kwati_preview_test_replace");
    let _ = fs::remove_dir_all(&temp_dir);
    fs::create_dir_all(&temp_dir).unwrap();

    let png_path = temp_dir.join("image.png");
    fs::write(&png_path, b"fake png").unwrap();
    let txt_path = temp_dir.join("notes.txt");
    fs::write(&txt_path, b"hello notes").unwrap();

    let mut state = AppState::new(Location::Local(temp_dir.clone()));
    let entry_png = Entry::new("image.png".into(), png_path.clone(), false);
    let entry_txt = Entry::new("notes.txt".into(), txt_path.clone(), false);
    state.set_entries(vec![entry_png.clone(), entry_txt.clone()]);

    // Select PNG
    state.selection.select_only(entry_png.location());
    let (png_preview, _) = generate_preview_for(&png_path);
    state.set_preview(Some(png_preview));
    assert!(matches!(
        state.preview_state.as_ref().unwrap().kind,
        PreviewKind::Image(_)
    ));

    // Move to text file replaces preview
    state.selection.select_only(entry_txt.location());
    let (txt_preview, _) = generate_preview_for(&txt_path);
    state.set_preview(Some(txt_preview));
    assert!(matches!(
        state.preview_state.as_ref().unwrap().kind,
        PreviewKind::Text(_)
    ));

    // Navigating to new location clears preview
    let other_dir = temp_dir.join("sub");
    fs::create_dir_all(&other_dir).unwrap();
    state.navigate_to(Location::Local(other_dir));
    assert!(state.preview_state.is_none());

    let _ = fs::remove_dir_all(&temp_dir);
}

use kwati_core::{SearchHit, SearchOptions, Searcher};

#[test]
fn search_recursive_ranking() {
    let temp_dir = std::env::temp_dir().join("kwati_search_test_rank");
    let _ = fs::remove_dir_all(&temp_dir);
    fs::create_dir_all(&temp_dir).unwrap();

    let readme = temp_dir.join("README.md");
    let random = temp_dir.join("random.md");
    fs::write(&readme, b"docs").unwrap();
    fs::write(&random, b"other").unwrap();

    let mut searcher = Searcher::new();
    let (tx, rx) = std::sync::mpsc::channel();
    let handle = searcher.search(&temp_dir, "rdm", SearchOptions::default(), move |hit| {
        let _ = tx.send(hit);
    });
    handle.join();

    let mut hits = Vec::new();
    while let Ok(hit) = rx.try_recv() {
        hits.push(hit);
    }
    hits.sort_by_key(|b| std::cmp::Reverse(b.score));

    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].path, readme);
    assert!(hits[0].score > hits[1].score);

    let _ = fs::remove_dir_all(&temp_dir);
}

#[test]
fn search_ignore_toggle_finds_ignored_file() {
    let temp_dir = std::env::temp_dir().join("kwati_search_test_ignore");
    let _ = fs::remove_dir_all(&temp_dir);
    fs::create_dir_all(&temp_dir).unwrap();

    let gitignore = temp_dir.join(".gitignore");
    fs::write(&gitignore, b"ignored.txt\n").unwrap();
    let ignored_file = temp_dir.join("ignored.txt");
    fs::write(&ignored_file, b"secret").unwrap();
    let regular_file = temp_dir.join("regular.txt");
    fs::write(&regular_file, b"public").unwrap();

    // 1. With respect_ignore = true (default)
    let mut searcher = Searcher::new();
    let (tx1, rx1) = std::sync::mpsc::channel();
    let handle1 = searcher.search(
        &temp_dir,
        "txt",
        SearchOptions {
            respect_ignore: true,
        },
        move |hit| {
            let _ = tx1.send(hit);
        },
    );
    handle1.join();

    let mut hits1 = Vec::new();
    while let Ok(hit) = rx1.try_recv() {
        hits1.push(hit);
    }
    assert_eq!(hits1.len(), 1);
    assert_eq!(hits1[0].path, regular_file);

    // 2. With respect_ignore = false (toggle OFF)
    let (tx2, rx2) = std::sync::mpsc::channel();
    let handle2 = searcher.search(
        &temp_dir,
        "txt",
        SearchOptions {
            respect_ignore: false,
        },
        move |hit| {
            let _ = tx2.send(hit);
        },
    );
    handle2.join();

    let mut hits2 = Vec::new();
    while let Ok(hit) = rx2.try_recv() {
        hits2.push(hit);
    }
    assert!(hits2.len() >= 2);
    let paths: Vec<PathBuf> = hits2.into_iter().map(|h| h.path).collect();
    assert!(paths.contains(&ignored_file));
    assert!(paths.contains(&regular_file));

    let _ = fs::remove_dir_all(&temp_dir);
}

#[test]
fn search_navigation_and_jump_to_result() {
    let temp_dir = std::env::temp_dir().join("kwati_search_test_jump");
    let _ = fs::remove_dir_all(&temp_dir);
    let nested_dir = temp_dir.join("sub").join("nested");
    fs::create_dir_all(&nested_dir).unwrap();

    let target_file = nested_dir.join("target.rs");
    fs::write(&target_file, b"fn main() {}").unwrap();

    let mut state = AppState::new(Location::Local(temp_dir.clone()));

    // Simulate search hit
    let hit = SearchHit {
        path: target_file.clone(),
        score: 100,
    };

    // Jumping to hit opens its folder and selects the file
    let parent = hit.path.parent().unwrap().to_path_buf();
    state.navigate_to(Location::Local(parent.clone()));
    state
        .selection
        .select_only(Location::Local(hit.path.clone()));

    assert_eq!(state.current_location, Location::Local(nested_dir.clone()));
    assert_eq!(state.selection.len(), 1);
    assert!(state
        .selection
        .contains(&Location::Local(target_file.clone())));

    let _ = fs::remove_dir_all(&temp_dir);
}

#[test]
fn search_cancellation_on_directory_change() {
    let temp_dir = std::env::temp_dir().join("kwati_search_test_cancel");
    let _ = fs::remove_dir_all(&temp_dir);
    let dir_a = temp_dir.join("dir_a");
    let dir_b = temp_dir.join("dir_b");
    fs::create_dir_all(&dir_a).unwrap();
    fs::create_dir_all(&dir_b).unwrap();

    let file_a = dir_a.join("file_a.txt");
    fs::write(&file_a, b"content").unwrap();

    let mut searcher = Searcher::new();
    let handle = searcher.search(&dir_a, "file", SearchOptions::default(), |_| {});

    // Navigating to dir_b stops the running search
    handle.stop();
    handle.join();

    let _ = fs::remove_dir_all(&temp_dir);
}

#[gpui::test]
fn the_best_hundred_match_a_full_sort(cx: &mut TestAppContext) {
    const TOTAL: u32 = 400_000;
    // Few distinct scores, so the order also depends on which hit arrived first.
    let hits: Vec<SearchHit> = (0..TOTAL)
        .map(|i| SearchHit {
            path: PathBuf::from(format!("/root/{i}")),
            score: i.wrapping_mul(2_654_435_761) >> 20,
        })
        .collect();
    let mut sorted = hits.clone();
    sorted.sort_by_key(|hit| std::cmp::Reverse(hit.score));

    let state = cx.new(|_| AppState::new(Location::Local(PathBuf::from("/root"))));
    let search = cx.new(|cx| SearchView::new(state, cx));
    search.update(cx, |search, _| {
        for found in hits.chunks(7_000) {
            let mut batch = HitBatch::default();
            for hit in found {
                batch.push(hit.clone());
            }
            search.add_hits(batch);
        }
        assert_eq!(search.hits(), &sorted[..100]);
        assert_eq!(search.total_hits, TOTAL as usize);
    });
}

use kwati_gui::actions::open_with::{
    applications_for, launch_application, launch_custom_command, menu_applications_for,
    which_in_path, AppInfo, ExecutableKind,
};
use kwati_gui::views::context_menu::{ContextMenuAction, ContextMenuEvent};
use kwati_gui::views::dialogs::DialogKind;

static XDG_ENV_LOCK: Mutex<()> = Mutex::new(());

struct XdgEnvGuard {
    saved: Vec<(&'static str, Option<OsString>)>,
}

impl XdgEnvGuard {
    fn isolate(data_home: &Path, config_home: &Path, sys_data: &Path, sys_config: &Path) -> Self {
        let vars = [
            ("XDG_DATA_HOME", data_home.as_os_str()),
            ("XDG_CONFIG_HOME", config_home.as_os_str()),
            ("XDG_DATA_DIRS", sys_data.as_os_str()),
            ("XDG_CONFIG_DIRS", sys_config.as_os_str()),
            ("XDG_CURRENT_DESKTOP", std::ffi::OsStr::new("")),
        ];
        let mut saved = Vec::with_capacity(vars.len());
        for (key, val) in vars {
            saved.push((key, std::env::var_os(key)));
            std::env::set_var(key, val);
        }
        Self { saved }
    }
}

impl Drop for XdgEnvGuard {
    fn drop(&mut self) {
        for (key, prev) in self.saved.drain(..).rev() {
            match prev {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
        }
    }
}

#[test]
fn open_with_dialog_kind_state() {
    let target = PathBuf::from("document.pdf");
    let apps = applications_for(&target);
    let dialog = DialogKind::OpenWith {
        target_path: target.clone(),
        mime_info: None,
        available_apps: apps.clone(),
        all_apps: Vec::new(),
        selected_index: Some(0),
        show_hidden: false,
        set_as_default: false,
        remember_custom: false,
        error: None,
    };

    if let DialogKind::OpenWith {
        target_path,
        available_apps,
        selected_index,
        error,
        ..
    } = dialog
    {
        assert_eq!(target_path, target);
        assert_eq!(available_apps.len(), apps.len());
        assert_eq!(selected_index, Some(0));
        assert!(error.is_none());
    } else {
        panic!("expected DialogKind::OpenWith");
    }
}

#[test]
#[cfg(target_os = "linux")]
fn open_with_png_lists_image_applications_default_first_and_filters_nodisplay() {
    let _lock = XDG_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let temp_dir = std::env::temp_dir().join(format!("kwati_png_apps_{}", std::process::id()));
    let _ = fs::remove_dir_all(&temp_dir);
    let data_home = temp_dir.join("data");
    let config_home = temp_dir.join("config");
    let sys_data = temp_dir.join("sys_data");
    let sys_config = temp_dir.join("sys_config");
    fs::create_dir_all(data_home.join("applications")).unwrap();
    fs::create_dir_all(&config_home).unwrap();
    fs::create_dir_all(&sys_data).unwrap();
    fs::create_dir_all(&sys_config).unwrap();
    let _env = XdgEnvGuard::isolate(&data_home, &config_home, &sys_data, &sys_config);

    // User-set default with NoDisplay=true must still be kept first in menu_applications_for.
    fs::write(
        data_home.join("applications/zulu-viewer.desktop"),
        "[Desktop Entry]\nType=Application\nName=Zulu Image Viewer\nExec=/bin/true %f\nNoDisplay=true\nMimeType=image/png;\n",
    )
    .unwrap();
    fs::write(
        data_home.join("applications/alpha-editor.desktop"),
        "[Desktop Entry]\nType=Application\nName=Alpha Image Editor\nExec=/bin/true %f\nMimeType=image/png;\n",
    )
    .unwrap();
    fs::write(
        data_home.join("applications/hidden-helper.desktop"),
        "[Desktop Entry]\nType=Application\nName=Hidden Helper\nExec=/bin/true %f\nNoDisplay=true\nMimeType=image/png;\n",
    )
    .unwrap();
    fs::write(
        config_home.join("mimeapps.list"),
        "[Default Applications]\nimage/png=zulu-viewer.desktop;\n",
    )
    .unwrap();

    let png_path = PathBuf::from("picture.png");
    let all_apps = applications_for(&png_path);
    assert_eq!(all_apps.len(), 3);

    let apps = menu_applications_for(&png_path);
    assert_eq!(apps.len(), 2);
    assert_eq!(apps[0].name, "Zulu Image Viewer");
    assert!(apps[0].is_default);
    assert_eq!(apps[1].name, "Alpha Image Editor");
    assert!(!apps[1].is_default);
    assert!(!apps.iter().any(|a| a.name == "Hidden Helper"));

    let _ = fs::remove_dir_all(&temp_dir);
}

#[test]
fn open_with_missing_app_returns_error() {
    let missing_app = AppInfo::new(
        "Ghost Viewer",
        "ghost_viewer_binary_that_does_not_exist",
        false,
    );
    let target = PathBuf::from("test.png");

    let result = launch_application(&missing_app, &target);
    assert!(result.is_err());
    assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::NotFound);
}

#[test]
fn open_with_custom_command_missing_executable_returns_error() {
    let target = PathBuf::from("test.txt");
    let result = launch_custom_command("nonexistent_executable_12345 %f", &target);
    assert!(result.is_err());
    assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::NotFound);
}

#[test]
fn open_with_custom_command_launches_executable() {
    let temp_dir = std::env::temp_dir().join("kwati_openwith_custom_test");
    let _ = fs::remove_dir_all(&temp_dir);
    fs::create_dir_all(&temp_dir).unwrap();

    let file_path = temp_dir.join("input.txt");
    fs::write(&file_path, b"data").unwrap();

    // macOS launches custom commands through `open -a`, which only accepts applications, so a
    // bare executable like `true` is a Linux-only case (as in kwati-core's open_with tests).
    #[cfg(target_os = "linux")]
    {
        let result = launch_custom_command("true", &file_path);
        assert!(result.is_ok());
    }

    let _ = fs::remove_dir_all(&temp_dir);
}

#[test]
fn which_in_path_finds_standard_utilities() {
    #[cfg(unix)]
    {
        assert!(which_in_path("ls") || which_in_path("sh"));
        assert!(!which_in_path("nonexistent_binary_xyz_123456789"));
    }
}

#[test]
#[cfg(target_os = "linux")]
fn open_with_desktop_file_discovery_in_xdg_data_home() {
    let _lock = XDG_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let temp_dir = std::env::temp_dir().join(format!("kwati_xdg_test_{}", std::process::id()));
    let _ = fs::remove_dir_all(&temp_dir);
    let apps_dir = temp_dir.join("applications");
    let config_home = temp_dir.join("config");
    let sys_data = temp_dir.join("sys_data");
    let sys_config = temp_dir.join("sys_config");
    fs::create_dir_all(&apps_dir).unwrap();
    fs::create_dir_all(&config_home).unwrap();
    fs::create_dir_all(&sys_data).unwrap();
    fs::create_dir_all(&sys_config).unwrap();

    let desktop_content = "[Desktop Entry]\nType=Application\nName=CustomPhotoEditor\nExec=custom-editor %f\nMimeType=image/png;\n";
    let desktop_path = apps_dir.join("custom-photo.desktop");
    fs::write(&desktop_path, desktop_content).unwrap();

    let _env = XdgEnvGuard::isolate(&temp_dir, &config_home, &sys_data, &sys_config);

    let apps = applications_for(&PathBuf::from("sample.png"));
    let found = apps.iter().any(|a| a.name == "CustomPhotoEditor");

    assert!(
        found,
        "Should have discovered CustomPhotoEditor in XDG_DATA_HOME"
    );
    let _ = fs::remove_dir_all(&temp_dir);
}

#[test]
fn prepare_preview_lines_wraps_long_lines_and_handles_tabs_and_crlf() {
    assert!(prepare_preview_lines("").is_empty());

    let lines = prepare_preview_lines("first\r\n\tsecond\n");
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0].as_ref(), "first");
    assert_eq!(lines[1].as_ref(), "    second");

    // Single 600-char UTF-8 line (multibyte characters) splits cleanly at 200 chars per visual line
    let long_line = "á".repeat(450);
    let wrapped = prepare_preview_lines(&long_line);
    assert_eq!(wrapped.len(), 3);
    assert_eq!(wrapped[0].chars().count(), 200);
    assert_eq!(wrapped[1].chars().count(), 200);
    assert_eq!(wrapped[2].chars().count(), 50);

    // Many-line text is capped at MAX_PREVIEW_LINES and flagged as truncated
    let many_lines = (0..500)
        .map(|i| format!("line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let prepared = prepare_preview_text(&many_lines, Some(many_lines.len() as u64));
    assert_eq!(prepared.lines.len(), MAX_PREVIEW_LINES);
    assert!(prepared.truncated);
    assert_eq!(prepared.lines[0].as_ref(), "line 0");

    // Small text is not flagged as truncated when file size matches
    let small = prepare_preview_text("hello\nworld", Some(11));
    assert_eq!(small.lines.len(), 2);
    assert!(!small.truncated);

    // File larger than the read snippet is flagged as truncated even with few lines
    let partial = prepare_preview_text("short snippet", Some(10 * 1024 * 1024));
    assert_eq!(partial.lines.len(), 1);
    assert!(partial.truncated);

    // ANSI escape sequences and stray control characters (e.g. nohup.out logs) are stripped
    let ansi_log = "\x1b[37m[16:30:27.563] \x1b[32mINFO \x1b[0m - ok\x07\x7f\n\x1b]0;window title\x07second\u{0085}line\n";
    let clean = prepare_preview_lines(ansi_log);
    assert_eq!(clean.len(), 2);
    assert_eq!(clean[0].as_ref(), "[16:30:27.563] INFO  - ok");
    assert_eq!(clean[1].as_ref(), "secondline");
    assert!(clean.iter().all(|line| !line.chars().any(char::is_control)));
}

#[gpui::test]
fn preview_loads_asynchronously_cancels_stale_and_skips_when_closed(cx: &mut TestAppContext) {
    let temp_dir = std::env::temp_dir().join(format!("kwati_preview_async_{}", std::process::id()));
    let _ = fs::remove_dir_all(&temp_dir);
    fs::create_dir_all(&temp_dir).unwrap();

    let first_path = temp_dir.join("alpha.txt");
    let second_path = temp_dir.join("beta.txt");
    let third_path = temp_dir.join("gamma.txt");
    fs::write(&first_path, "alpha content").unwrap();
    fs::write(&second_path, "beta content").unwrap();
    fs::write(&third_path, "gamma content").unwrap();

    cx.update(|cx| {
        register_keybindings(cx);
        register_text_input_keybindings(cx);
    });

    let location = Location::Local(temp_dir.clone());
    let (main, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            let mut state = AppState::new(location);
            state.attach(cx);
            state.reload_entries();
            state
        });
        MainView::new(state, window, cx)
    });
    cx.run_until_parked();

    // Selecting alpha then immediately switching to beta cancels alpha's pending load.
    main.update(cx, |main, cx| {
        main.list.update(cx, |list, cx| {
            list.select_next(cx); // alpha.txt
            list.select_next(cx); // beta.txt
        });
    });

    assert_eq!(info(&main, cx, "Tamanho").as_deref(), Some("12 B"));

    // Immediately after selection, preview enters Loading state without blocking the UI thread.
    let loading_path = main.read_with(cx, |main, cx| {
        main.app_state
            .read(cx)
            .preview_state
            .as_ref()
            .map(|p| (p.path.clone(), matches!(p.kind, PreviewKind::Loading)))
    });
    assert_eq!(loading_path, Some((second_path.clone(), true)));

    // Advance past debounce and let background preview finish.
    cx.executor().advance_clock(Duration::from_millis(60));
    cx.run_until_parked();

    let loaded_text = main.read_with(cx, |main, cx| {
        main.app_state
            .read(cx)
            .preview_state
            .as_ref()
            .and_then(|p| {
                if let PreviewKind::Text(ref t) = p.kind {
                    Some((p.path.clone(), t.clone()))
                } else {
                    None
                }
            })
    });
    assert_eq!(
        loaded_text,
        Some((second_path.clone(), "beta content".into()))
    );
    assert_eq!(info(&main, cx, "Tamanho").as_deref(), Some("12 B"));

    // Closing the preview panel stops loading new selections until reopened.
    cx.simulate_keystrokes("alt-p");
    cx.run_until_parked();

    main.update(cx, |main, cx| {
        main.list.update(cx, |list, cx| {
            list.select_next(cx); // gamma.txt
        });
    });
    cx.executor().advance_clock(Duration::from_millis(60));
    cx.run_until_parked();

    let while_closed_path = main.read_with(cx, |main, cx| {
        main.app_state
            .read(cx)
            .preview_state
            .as_ref()
            .map(|p| p.path.clone())
    });
    assert_eq!(while_closed_path, Some(second_path));

    // Reopening the preview loads the currently selected gamma.txt.
    cx.simulate_keystrokes("alt-p");
    cx.executor().advance_clock(Duration::from_millis(60));
    cx.run_until_parked();

    let reopened_text = main.read_with(cx, |main, cx| {
        main.app_state
            .read(cx)
            .preview_state
            .as_ref()
            .and_then(|p| {
                if let PreviewKind::Text(ref t) = p.kind {
                    Some((p.path.clone(), t.clone()))
                } else {
                    None
                }
            })
    });
    assert_eq!(reopened_text, Some((third_path, "gamma content".into())));

    let _ = fs::remove_dir_all(&temp_dir);
}

#[gpui::test]
fn image_preview_decodes_off_thread_bounded_and_clears_on_close(cx: &mut TestAppContext) {
    let temp_dir = std::env::temp_dir().join(format!("kwati_preview_img_{}", std::process::id()));
    let _ = fs::remove_dir_all(&temp_dir);
    fs::create_dir_all(&temp_dir).unwrap();

    let large_png = temp_dir.join("wide.png");
    image::RgbaImage::from_pixel(1600, 800, image::Rgba([20, 120, 220, 255]))
        .save(&large_png)
        .unwrap();

    cx.update(|cx| {
        register_keybindings(cx);
        register_text_input_keybindings(cx);
    });

    let location = Location::Local(temp_dir.clone());
    let (main, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            let mut state = AppState::new(location);
            state.attach(cx);
            state.reload_entries();
            state
        });
        MainView::new(state, window, cx)
    });
    cx.run_until_parked();

    main.update(cx, |main, cx| {
        main.list.update(cx, |list, cx| {
            list.select_next(cx);
        });
    });
    cx.executor().advance_clock(Duration::from_millis(60));

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        cx.run_until_parked();
        let ready = main.read_with(cx, |main, cx| main.preview.read(cx).has_decoded_image());
        if ready {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for decoded preview image"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    let dims = main.read_with(cx, |main, cx| {
        main.preview.read(cx).decoded_image_dimensions()
    });
    assert_eq!(dims, Some((1024, 512)));

    cx.simulate_keystrokes("alt-p");
    cx.run_until_parked();
    let cleared = main.read_with(cx, |main, cx| !main.preview.read(cx).has_decoded_image());
    assert!(cleared, "closing preview must release decoded RenderImage");

    let _ = fs::remove_dir_all(&temp_dir);
}

#[cfg(target_os = "linux")]
fn isolated_open_with_env(name: &str) -> (PathBuf, XdgEnvGuard) {
    let temp_dir = std::env::temp_dir().join(format!("kwati_{name}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&temp_dir);
    let data_home = temp_dir.join("data");
    let config_home = temp_dir.join("config");
    let sys_data = temp_dir.join("sys_data");
    let sys_config = temp_dir.join("sys_config");
    fs::create_dir_all(data_home.join("applications")).unwrap();
    fs::create_dir_all(&config_home).unwrap();
    fs::create_dir_all(&sys_data).unwrap();
    fs::create_dir_all(&sys_config).unwrap();
    fs::create_dir_all(temp_dir.join("files")).unwrap();
    fs::write(
        data_home.join("applications/png-viewer.desktop"),
        "[Desktop Entry]\nType=Application\nName=Png Viewer\nExec=/bin/true %f\nMimeType=image/png;\n",
    )
    .unwrap();
    fs::write(
        data_home.join("applications/jpeg-viewer.desktop"),
        "[Desktop Entry]\nType=Application\nName=Jpeg Viewer\nExec=/bin/true %f\nMimeType=image/jpeg;\n",
    )
    .unwrap();
    let env = XdgEnvGuard::isolate(&data_home, &config_home, &sys_data, &sys_config);
    (temp_dir, env)
}

#[cfg(target_os = "linux")]
fn open_with_main_view(
    cx: &mut TestAppContext,
    dir: PathBuf,
) -> (gpui::Entity<MainView>, &mut gpui::VisualTestContext) {
    cx.update(|cx| {
        register_keybindings(cx);
        register_text_input_keybindings(cx);
    });
    let (main, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            let mut state = AppState::new(Location::Local(dir));
            state.attach(cx);
            state.reload_entries();
            state
        });
        MainView::new(state, window, cx)
    });
    cx.run_until_parked();
    (main, cx)
}

#[cfg(target_os = "linux")]
fn open_with_dialog_state(
    main: &gpui::Entity<MainView>,
    cx: &mut gpui::VisualTestContext,
) -> (DialogKind, bool) {
    main.read_with(cx, |main, cx| {
        let dialogs = main.dialogs.read(cx);
        (
            dialogs.current_dialog.clone(),
            dialogs.is_loading_open_with_apps(),
        )
    })
}

#[cfg(target_os = "linux")]
fn app_names(dialog: &DialogKind) -> Vec<String> {
    match dialog {
        DialogKind::OpenWith { available_apps, .. } => {
            available_apps.iter().map(|a| a.name.clone()).collect()
        }
        other => panic!("expected DialogKind::OpenWith, got {other:?}"),
    }
}

#[gpui::test]
#[cfg(target_os = "linux")]
fn open_with_dialog_loads_apps_off_ui_thread_and_discards_stale_results(cx: &mut TestAppContext) {
    let _lock = XDG_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (temp_dir, _env) = isolated_open_with_env("open_with_async_load");
    let files = temp_dir.join("files");
    let png = files.join("picture.png");
    let jpg = files.join("photo.jpg");
    let (main, cx) = open_with_main_view(cx, files);
    let dialogs = main.read_with(cx, |main, _| main.dialogs.clone());

    // The dialog opens at once, empty and loading: discovery has not run on the UI thread.
    dialogs.update(cx, |d, cx| d.open_open_with(png.clone(), cx));
    let (dialog, loading) = open_with_dialog_state(&main, cx);
    assert!(
        matches!(
            &dialog,
            DialogKind::OpenWith {
                target_path,
                available_apps,
                all_apps,
                selected_index: None,
                error: None,
                ..
            } if *target_path == png && available_apps.is_empty() && all_apps.is_empty()
        ),
        "discovery must not run on the UI thread inside open_open_with, got {dialog:?}"
    );
    assert!(
        loading,
        "discovery must still be pending right after opening"
    );

    cx.run_until_parked();
    let (dialog, loading) = open_with_dialog_state(&main, cx);
    assert!(!loading);
    assert_eq!(app_names(&dialog), ["Png Viewer"]);
    assert!(matches!(
        dialog,
        DialogKind::OpenWith {
            selected_index: Some(0),
            ..
        }
    ));

    // Closing before discovery finishes drops its result.
    dialogs.update(cx, |d, cx| {
        d.open_open_with(png.clone(), cx);
        d.close(cx);
    });
    cx.run_until_parked();
    assert_eq!(open_with_dialog_state(&main, cx), (DialogKind::None, false));

    // Reopening for another file before discovery finishes keeps only the new file's apps.
    dialogs.update(cx, |d, cx| {
        d.open_open_with(png.clone(), cx);
        d.open_open_with(jpg.clone(), cx);
    });
    cx.run_until_parked();
    let (dialog, loading) = open_with_dialog_state(&main, cx);
    assert!(!loading);
    assert!(matches!(&dialog, DialogKind::OpenWith { target_path, .. } if *target_path == jpg));
    assert_eq!(app_names(&dialog), ["Jpeg Viewer"]);

    let _ = fs::remove_dir_all(&temp_dir);
}

#[gpui::test]
#[cfg(target_os = "linux")]
fn open_with_dialog_launches_off_ui_thread_and_shows_spawn_errors(cx: &mut TestAppContext) {
    let _lock = XDG_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (temp_dir, _env) = isolated_open_with_env("open_with_async_launch");
    let files = temp_dir.join("files");
    let png = files.join("picture.png");
    fs::write(&png, b"not really a png").unwrap();
    let (main, cx) = open_with_main_view(cx, files);
    let dialogs = main.read_with(cx, |main, _| main.dialogs.clone());

    // Confirming before the list arrives, with no custom command, waits for the list instead
    // of failing with "no application selected".
    dialogs.update(cx, |d, cx| {
        d.open_open_with(png.clone(), cx);
        d.submit(cx);
    });
    cx.run_until_parked();
    let (dialog, _) = open_with_dialog_state(&main, cx);
    assert!(
        matches!(
            dialog,
            DialogKind::OpenWith {
                selected_index: Some(0),
                error: None,
                ..
            }
        ),
        "an early confirm must not leave an error once the list arrives, got {dialog:?}"
    );

    // A custom command that cannot spawn reports the error inside the still-open dialog.
    dialogs.update(cx, |d, cx| {
        d.input.update(cx, |input, cx| {
            input.set_text("nonexistent_executable_12345 %f", cx)
        });
        d.submit(cx);
    });
    let (dialog, _) = open_with_dialog_state(&main, cx);
    assert!(
        matches!(dialog, DialogKind::OpenWith { error: None, .. }),
        "the launch must not run on the UI thread inside submit"
    );
    cx.run_until_parked();
    let (dialog, _) = open_with_dialog_state(&main, cx);
    assert!(
        matches!(dialog, DialogKind::OpenWith { error: Some(_), .. }),
        "a failed spawn must be shown in the dialog, got {dialog:?}"
    );
    assert_eq!(app_names(&dialog), ["Png Viewer"]);

    // The selected application launches in the background and closes the dialog on success.
    dialogs.update(cx, |d, cx| {
        d.input.update(cx, |input, cx| input.set_text("", cx));
        d.submit(cx);
    });
    assert!(matches!(
        open_with_dialog_state(&main, cx).0,
        DialogKind::OpenWith { .. }
    ));
    cx.run_until_parked();
    assert_eq!(open_with_dialog_state(&main, cx).0, DialogKind::None);

    // Closing the dialog before a launch fails still reports the failure in the status bar.
    let status_before = main.read_with(cx, |main, cx| main.app_state.read(cx).status_revision);
    dialogs.update(cx, |d, cx| d.open_open_with(png.clone(), cx));
    cx.run_until_parked();
    dialogs.update(cx, |d, cx| {
        d.input.update(cx, |input, cx| {
            input.set_text("nonexistent_executable_12345 %f", cx)
        });
        d.submit(cx);
        d.close(cx);
    });
    cx.run_until_parked();
    assert_eq!(open_with_dialog_state(&main, cx).0, DialogKind::None);
    let status_after = main.read_with(cx, |main, cx| main.app_state.read(cx).status_revision);
    assert_ne!(
        status_before, status_after,
        "a launch that fails after the dialog closed must still reach the status bar"
    );

    // So does a custom command that spawns.
    dialogs.update(cx, |d, cx| d.open_open_with(png.clone(), cx));
    cx.run_until_parked();
    dialogs.update(cx, |d, cx| {
        d.input.update(cx, |input, cx| input.set_text("true", cx));
        d.submit(cx);
    });
    assert!(matches!(
        open_with_dialog_state(&main, cx).0,
        DialogKind::OpenWith { .. }
    ));
    cx.run_until_parked();
    assert_eq!(open_with_dialog_state(&main, cx).0, DialogKind::None);

    let _ = fs::remove_dir_all(&temp_dir);
}

#[gpui::test]
#[cfg(target_os = "linux")]
fn open_with_up_down_selects_between_apps(cx: &mut TestAppContext) {
    let _lock = XDG_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (temp_dir, _env) = isolated_open_with_env("open_with_keyboard_nav");
    fs::write(
        temp_dir.join("data/applications/png-editor.desktop"),
        "[Desktop Entry]\nType=Application\nName=Png Editor\nExec=/bin/true %f\nMimeType=image/png;\n",
    )
    .unwrap();
    let files = temp_dir.join("files");
    let png = files.join("picture.png");
    fs::write(&png, b"not really a png").unwrap();
    let (main, cx) = open_with_main_view(cx, files);
    let dialogs = main.read_with(cx, |main, _| main.dialogs.clone());

    dialogs.update_in(cx, |d, window, cx| {
        d.open_open_with(png.clone(), cx);
        d.focus(window, cx);
    });
    cx.run_until_parked();

    let (dialog, _) = open_with_dialog_state(&main, cx);
    assert_eq!(app_names(&dialog), ["Png Editor", "Png Viewer"]);
    assert!(matches!(
        dialog,
        DialogKind::OpenWith {
            selected_index: Some(0),
            ..
        }
    ));

    cx.simulate_keystrokes("down");
    cx.run_until_parked();
    let (dialog, _) = open_with_dialog_state(&main, cx);
    assert!(matches!(
        dialog,
        DialogKind::OpenWith {
            selected_index: Some(1),
            ..
        }
    ));

    cx.simulate_keystrokes("up");
    cx.run_until_parked();
    let (dialog, _) = open_with_dialog_state(&main, cx);
    assert!(matches!(
        dialog,
        DialogKind::OpenWith {
            selected_index: Some(0),
            ..
        }
    ));

    let _ = fs::remove_dir_all(&temp_dir);
}

fn info(main: &Entity<MainView>, cx: &VisualTestContext, label: &str) -> Option<String> {
    main.read_with(cx, |main, cx| {
        let rows = &main.preview.read(cx).information;
        let row = rows.iter().find(|row| row.label == label)?;
        Some(row.value.to_string())
    })
}

fn info_labels(main: &Entity<MainView>, cx: &VisualTestContext) -> Vec<&'static str> {
    main.read_with(cx, |main, cx| {
        let rows = &main.preview.read(cx).information;
        rows.iter().map(|row| row.label).collect()
    })
}

fn finish_preview_load(cx: &mut VisualTestContext) {
    cx.executor().advance_clock(Duration::from_millis(60));
    cx.run_until_parked();
}

/// A window that lists `entries` as the contents of `dir`, which need not exist.
fn window_listing(
    cx: &mut TestAppContext,
    dir: PathBuf,
    entries: Vec<Entry>,
) -> (Entity<MainView>, Entity<AppState>, &mut VisualTestContext) {
    cx.update(|cx| {
        register_keybindings(cx);
        register_text_input_keybindings(cx);
    });
    let state = cx.new(|_| {
        let mut state = AppState::new(Location::Local(dir));
        state.set_entries(entries);
        state
    });
    let for_view = state.clone();
    let (main, cx) = cx.add_window_view(|window, cx| MainView::new(for_view, window, cx));
    cx.simulate_resize(size(px(1200.), px(800.)));
    cx.run_until_parked();
    (main, state, cx)
}

fn select(state: &Entity<AppState>, cx: &mut VisualTestContext, ix: usize) {
    state.update(cx, |state, cx| {
        state.select_index(ix);
        cx.notify();
    });
    cx.run_until_parked();
}

fn click(cx: &mut VisualTestContext, selector: &'static str) {
    let bounds = cx.debug_bounds(selector).expect(selector);
    cx.simulate_click(bounds.center(), Modifiers::default());
    cx.run_until_parked();
}

fn known_entry(dir: &Path, name: &str) -> Entry {
    let day = Duration::from_secs(86_400);
    Entry::new(name.into(), dir.join(name), false)
        .with_size(2150)
        .with_modified(UNIX_EPOCH + day)
        .with_created(UNIX_EPOCH)
}

#[test]
fn information_rows_leave_out_what_is_unknown() {
    let tz = FixedOffset::west_opt(3 * 3600).unwrap();
    let home = Path::new("/home/ana");
    let rows = |summary: &MetadataSummary, location: &Location, home: &Path| {
        information_rows(summary, location, Some(home), &tz)
            .into_iter()
            .map(|row| (row.label, row.value.to_string()))
            .collect::<Vec<_>>()
    };
    let row = |label, value: &str| (label, value.to_string());

    let local = PathBuf::from("/home/ana/Projetos/README.md");
    let entry = known_entry(local.parent().unwrap(), "README.md");
    let mut summary = MetadataSummary::from_listing(&entry);
    summary.access = Some(FileAccess::ReadWrite);
    assert_eq!(
        rows(&summary, &Location::Local(local.clone()), home),
        [
            row("Tipo", "Documento Markdown"),
            row("Tamanho", "2,1 KB"),
            row("Modificado", "01 jan 1970 21:00"),
            row("Criado", "31 dez 1969 21:00"),
            row(
                "Local",
                &Path::new("~").join("Projetos").display().to_string()
            ),
            row("Permissões", "Leitura e escrita"),
        ]
    );

    summary.created = None;
    summary.access = None;
    let remote = Location::Remote {
        profile_id: "srv".into(),
        path: local,
    };
    assert_eq!(
        rows(&summary, &remote, home),
        [
            row("Tipo", "Documento Markdown"),
            row("Tamanho", "2,1 KB"),
            row("Modificado", "01 jan 1970 21:00"),
            row("Local", "/home/ana/Projetos"),
        ]
    );

    let folder = Entry::new("docs".into(), home.join("docs"), true).with_size(4096);
    let mut summary = MetadataSummary::from_listing(&folder);
    summary.access = Some(FileAccess::ReadOnly);
    let location = Location::Local(home.join("docs"));
    assert_eq!(
        rows(&summary, &location, home),
        [
            row("Tipo", "Pasta"),
            row("Local", "~"),
            row("Permissões", "Somente leitura"),
        ]
    );
    for not_a_home in ["/", ""] {
        assert!(
            rows(&summary, &location, Path::new(not_a_home)).contains(&row("Local", "/home/ana"))
        );
    }
}

#[test]
fn apply_listing_keeps_folder_without_size_and_preserves_fetched_dates() {
    let folder_path = PathBuf::from("/share/docs");
    let folder = Entry::new("docs".into(), folder_path.clone(), true);
    let mut folder_summary = MetadataSummary::from_listing(&folder);
    let reloaded_folder = Entry::new("docs".into(), folder_path, true).with_size(4096);
    assert!(!folder_summary.apply_listing(&reloaded_folder));
    assert_eq!(folder_summary.size, None);

    let file_path = PathBuf::from("/share/notes.txt");
    let file = Entry::new("notes.txt".into(), file_path.clone(), false).with_size(5);
    let mut file_summary = MetadataSummary::from_listing(&file);
    let fetched = UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    file_summary.modified = Some(fetched);

    let reloaded_without_date = Entry::new("notes.txt".into(), file_path, false).with_size(5);
    assert!(!file_summary.apply_listing(&reloaded_without_date));
    assert_eq!(file_summary.modified, Some(fetched));
}

#[gpui::test]
fn the_listing_fills_the_information_before_the_file_is_read(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("kwati_preview_info_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("notes.txt");
    fs::write(&path, "hello").unwrap();
    let entries = kwati_core::list_dir(&dir).unwrap().into_entries();
    let has_created = entries[0].created.is_some();
    let (main, state, cx) = window_listing(cx, dir.clone(), entries);

    select(&state, cx, 0);
    assert_eq!(info(&main, cx, "Tamanho").as_deref(), Some("5 B"));
    assert!(info(&main, cx, "Modificado").is_some());
    assert_eq!(info(&main, cx, "Permissões"), None);

    finish_preview_load(cx);
    let mut expected = vec![
        "Tipo",
        "Tamanho",
        "Modificado",
        "Criado",
        "Local",
        "Permissões",
    ];
    if !has_created {
        expected.retain(|label| *label != "Criado");
    }
    assert_eq!(info_labels(&main, cx), expected);
    assert_eq!(
        info(&main, cx, "Permissões").as_deref(),
        Some("Leitura e escrita")
    );

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn a_load_that_learns_nothing_keeps_what_the_listing_knew(cx: &mut TestAppContext) {
    let dir = PathBuf::from("/kwati-no-such-folder");
    let (main, state, cx) = window_listing(cx, dir.clone(), vec![known_entry(&dir, "a.txt")]);
    select(&state, cx, 0);
    let labels = ["Tipo", "Tamanho", "Modificado", "Criado", "Local"];
    assert_eq!(info_labels(&main, cx), labels);

    finish_preview_load(cx);
    let loaded = state.read_with(cx, |state, _| state.preview_state.clone().unwrap());
    assert!(!matches!(loaded.kind, PreviewKind::Loading));
    assert_eq!(info_labels(&main, cx), labels);
}

#[gpui::test]
fn the_last_read_of_the_file_is_the_one_shown(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("kwati_preview_newer_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("a.txt"), "hello").unwrap();
    let next_year = std::time::SystemTime::now() + Duration::from_secs(365 * 86_400);
    let outdated = known_entry(&dir, "a.txt").with_modified(next_year);
    let reloaded = known_entry(&dir, "a.txt").with_size(99);
    let (main, state, cx) = window_listing(cx, dir.clone(), vec![outdated.clone()]);
    let relist = |cx: &mut VisualTestContext, entry: &Entry| {
        state.update(cx, |state, cx| {
            state.set_entries(vec![entry.clone()]);
            cx.notify();
        });
        cx.run_until_parked();
    };

    // The file was replaced by an older one, and nothing told the listing.
    select(&state, cx, 0);
    assert_eq!(info(&main, cx, "Tamanho").as_deref(), Some("2,1 KB"));
    finish_preview_load(cx);
    assert_eq!(info(&main, cx, "Tamanho").as_deref(), Some("5 B"));
    // Sorting lists the same entries again.
    relist(cx, &outdated);
    assert_eq!(info(&main, cx, "Tamanho").as_deref(), Some("5 B"));

    state.update(cx, |state, cx| {
        state.selection.clear();
        cx.notify();
    });
    cx.run_until_parked();
    select(&state, cx, 0);
    relist(cx, &reloaded);
    finish_preview_load(cx);
    assert_eq!(
        info(&main, cx, "Tamanho").as_deref(),
        Some("99 B"),
        "the folder was read again after the load started"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[gpui::test]
fn a_folder_that_cannot_be_read_is_still_a_folder(cx: &mut TestAppContext) {
    let dir = PathBuf::from("/kwati-no-such-folder");
    let folder = Entry::new("docs".into(), dir.join("docs"), true);
    let (main, state, cx) = window_listing(cx, dir, vec![folder]);
    select(&state, cx, 0);
    finish_preview_load(cx);
    assert_eq!(info(&main, cx, "Tipo").as_deref(), Some("Pasta"));
    assert!(cx.debug_bounds("preview-open-with").is_some());
}

#[gpui::test]
fn a_load_that_ends_in_the_trash_shows_nothing(cx: &mut TestAppContext) {
    let dir = PathBuf::from("/kwati-no-such-folder");
    let (_main, state, cx) = window_listing(cx, dir.clone(), vec![known_entry(&dir, "a.txt")]);
    let show_trash = |cx: &mut VisualTestContext, active| {
        state.update(cx, |state, cx| {
            state.trash_active = active;
            state.preview_state = None;
            cx.notify();
        });
        finish_preview_load(cx);
    };
    select(&state, cx, 0);

    show_trash(cx, true);
    assert!(cx.debug_bounds("preview-open").is_none());

    show_trash(cx, false);
    assert!(cx.debug_bounds("preview-open").is_some());
}

#[gpui::test]
fn a_reloaded_listing_refreshes_the_information_and_keeps_the_content(cx: &mut TestAppContext) {
    let dir = PathBuf::from("/kwati-no-such-folder");
    let entry = known_entry(&dir, "a.txt");
    let (main, state, cx) = window_listing(cx, dir, vec![entry.clone()]);
    select(&state, cx, 0);
    finish_preview_load(cx);
    let content = state.read_with(cx, |state, _| state.preview_state.clone());

    let edited = UNIX_EPOCH + Duration::from_secs(90 * 86_400);
    state.update(cx, |state, cx| {
        state.set_entries(vec![entry.with_size(5).with_modified(edited)]);
        cx.notify();
    });
    cx.run_until_parked();

    assert_eq!(info(&main, cx, "Tamanho").as_deref(), Some("5 B"));
    assert_eq!(
        info(&main, cx, "Modificado"),
        Some(kwati_core::format_date_long(Some(edited), &Local))
    );
    assert_eq!(
        state.read_with(cx, |state, _| state.preview_state.clone()),
        content
    );
}

#[gpui::test]
fn the_open_button_opens_the_file_without_the_list_having_the_keyboard(cx: &mut TestAppContext) {
    let dir = PathBuf::from("/kwati-no-such-folder");
    let (main, state, cx) = window_listing(cx, dir.clone(), vec![known_entry(&dir, "a.txt")]);
    let opened = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&opened);
    state.update(cx, |state, _| {
        state.set_local_opener_for_test(Arc::new(move |path| {
            log.lock().unwrap().push(path.to_path_buf());
            Ok(())
        }))
    });
    select(&state, cx, 0);
    cx.simulate_keystrokes("ctrl-l");
    let list_focus = main.read_with(cx, |main, cx| main.list.read(cx).focus_handle.clone());
    assert!(!cx.update(|window, _| list_focus.is_focused(window)));

    click(cx, "preview-open");

    assert_eq!(*opened.lock().unwrap(), [dir.join("a.txt")]);
    assert!(
        cx.update(|window, _| list_focus.is_focused(window)),
        "the keyboard returns to the list, as after the context menu"
    );
}

#[gpui::test]
fn the_open_button_enters_a_folder_and_open_with_works_for_files_and_folders(
    cx: &mut TestAppContext,
) {
    let dir = PathBuf::from("/kwati-no-such-folder");
    let folder = Entry::new("docs".into(), dir.join("docs"), true);
    let (_main, state, cx) = window_listing(cx, dir.clone(), vec![folder, known_entry(&dir, "a")]);

    select(&state, cx, 1);
    assert!(cx.debug_bounds("preview-open-with").is_some());
    select(&state, cx, 0);
    assert!(cx.debug_bounds("preview-open-with").is_some());

    let target = std::env::temp_dir();
    let folder = Entry::new("tmp".into(), target.clone(), true);
    state.update(cx, |state, cx| {
        state.set_entries(vec![folder]);
        cx.notify();
    });
    select(&state, cx, 0);
    click(cx, "preview-open");
    state.read_with(cx, |state, _| {
        assert_eq!(*state.current_location(), Location::Local(target));
    });
}

#[gpui::test]
#[cfg(target_os = "linux")]
fn the_open_with_button_shows_the_application_dialog(cx: &mut TestAppContext) {
    let _lock = XDG_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (temp_dir, _env) = isolated_open_with_env("preview_open_with_button");
    let dir = PathBuf::from("/kwati-no-such-folder");
    let (main, state, cx) = window_listing(cx, dir.clone(), vec![known_entry(&dir, "a.png")]);
    select(&state, cx, 0);
    cx.simulate_keystrokes("ctrl-l");

    click(cx, "preview-open-with");

    let (dialog, _) = open_with_dialog_state(&main, cx);
    assert!(
        matches!(&dialog, DialogKind::OpenWith { target_path, .. } if *target_path == dir.join("a.png")),
        "got {dialog:?}"
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(
        open_with_dialog_state(&main, cx).0,
        DialogKind::None,
        "the dialog has the keyboard"
    );

    let _ = fs::remove_dir_all(&temp_dir);
}

#[gpui::test]
fn several_selected_items_show_their_count_and_total_size(cx: &mut TestAppContext) {
    let dir = PathBuf::from("/kwati-no-such-folder");
    let file = |name: &str, bytes| Entry::new(name.into(), dir.join(name), false).with_size(bytes);
    let folder = |name: &str| Entry::new(name.into(), dir.join(name), true).with_size(4096);
    let unknown = Entry::new("z".into(), dir.join("z"), false);
    let entries = vec![
        folder("a"),
        folder("b"),
        file("c", 1000),
        file("d", 1150),
        unknown,
    ];
    let (main, state, cx) = window_listing(cx, dir.clone(), entries);
    let totals = |cx: &mut VisualTestContext, names: &[&str]| {
        state.update(cx, |state, cx| {
            state.selection.clear();
            for name in names {
                state.selection.select(Location::Local(dir.join(name)));
            }
            cx.notify();
        });
        cx.run_until_parked();
        main.read_with(cx, |main, cx| {
            let preview = main.preview.read(cx);
            assert!(preview.information.is_empty());
            let totals = preview.selection_totals.as_ref().unwrap();
            (
                totals.count,
                totals.size.as_ref().map(|size| size.to_string()),
            )
        })
    };

    assert_eq!(totals(cx, &["c", "d"]), (2, Some("2,1 KB".into())));
    state.update(cx, |state, cx| {
        state.trash_active = true;
        state.preview_state = None;
        cx.notify();
    });
    cx.run_until_parked();
    main.read_with(cx, |main, cx| {
        assert_eq!(main.preview.read(cx).selection_totals, None);
    });
    state.read_with(cx, |state, _| {
        let mut counted = None;
        assert!(!SelectionTotals::refresh(&mut counted, state));
        assert_eq!(counted, None);
    });
    state.update(cx, |state, cx| {
        state.trash_active = false;
        cx.notify();
    });
    cx.run_until_parked();
    main.read_with(cx, |main, cx| {
        assert_eq!(
            main.preview
                .read(cx)
                .selection_totals
                .as_ref()
                .map(|t| (t.count, t.size.as_ref().map(|size| size.to_string()))),
            Some((2, Some("2,1 KB".into())))
        );
    });

    assert_eq!(totals(cx, &["a", "c", "d"]), (3, Some("2,1 KB".into())));
    assert_eq!(totals(cx, &["a", "b"]), (2, None));
    assert_eq!(totals(cx, &["c", "z"]), (2, None));

    state.read_with(cx, |state, _| {
        let mut counted = None;
        assert!(SelectionTotals::refresh(&mut counted, state));
        assert!(!SelectionTotals::refresh(&mut counted, state));
    });

    select(&state, cx, 2);
    main.read_with(cx, |main, cx| {
        assert_eq!(main.preview.read(cx).selection_totals, None);
    });
    assert_eq!(info(&main, cx, "Tamanho").as_deref(), Some("1000 B"));
}

#[gpui::test]
fn in_a_short_window_the_information_scrolls_and_starts_at_the_top(cx: &mut TestAppContext) {
    let dir = PathBuf::from("/kwati-no-such-folder").join("a-long-folder-name/".repeat(12));
    let entries = vec![known_entry(&dir, &"n".repeat(200)), known_entry(&dir, "b")];
    let (_main, state, cx) = window_listing(cx, dir, entries);
    cx.simulate_resize(size(px(900.), px(360.)));
    select(&state, cx, 0);

    let area = cx.debug_bounds("preview-information").unwrap();
    let folder = cx.debug_bounds("preview-info-Local").unwrap();
    assert!(area.bottom() <= px(360.));
    assert!(
        folder.right() <= area.right(),
        "a long path stays in the panel"
    );
    assert!(folder.bottom() > area.bottom(), "the rows do not fit");
    assert!(cx.debug_bounds("preview-content").unwrap().size.height >= px(96.));

    let top = cx.debug_bounds("preview-info-Tipo").unwrap().top();
    cx.simulate_event(ScrollWheelEvent {
        position: area.center(),
        delta: ScrollDelta::Pixels(point(px(0.), px(-2000.))),
        ..Default::default()
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("preview-info-Local").unwrap().bottom() <= area.bottom());

    select(&state, cx, 1);
    assert_eq!(cx.debug_bounds("preview-info-Tipo").unwrap().top(), top);
}

#[gpui::test]
#[cfg(target_os = "linux")]
fn open_with_dialog_filters_apps_across_recommended_and_all(cx: &mut TestAppContext) {
    let _lock = XDG_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (temp_dir, _env) = isolated_open_with_env("open_with_filter_all");
    fs::write(
        temp_dir.join("data/applications/code-editor.desktop"),
        "[Desktop Entry]\nType=Application\nName=Code Studio\nGenericName=Editor de Código\nExec=/usr/bin/true %f\nMimeType=text/plain;\n",
    )
    .unwrap();
    let files = temp_dir.join("files");
    let png = files.join("picture.png");
    fs::write(&png, b"not really a png").unwrap();
    let (main, cx) = open_with_main_view(cx, files);
    let dialogs = main.read_with(cx, |main, _| main.dialogs.clone());

    dialogs.update_in(cx, |d, window, cx| {
        d.open_open_with(png.clone(), cx);
        d.focus(window, cx);
    });
    cx.run_until_parked();

    let (dialog, loading) = open_with_dialog_state(&main, cx);
    assert!(!loading);
    let DialogKind::OpenWith {
        available_apps,
        all_apps,
        selected_index,
        ..
    } = dialog
    else {
        panic!("expected DialogKind::OpenWith");
    };
    assert_eq!(
        available_apps
            .iter()
            .map(|a| a.name.as_str())
            .collect::<Vec<_>>(),
        ["Png Viewer"]
    );
    // Deduplicated against recommended: Jpeg Viewer and Code Studio appear in all_apps, not Png Viewer.
    assert!(all_apps.iter().any(|a| a.name == "Code Studio"));
    assert!(all_apps.iter().any(|a| a.name == "Jpeg Viewer"));
    assert!(!all_apps.iter().any(|a| a.name == "Png Viewer"));
    assert_eq!(selected_index, Some(0));

    // Filtering by generic_name matches Code Studio in all_apps and resets selection to 0.
    dialogs.update(cx, |d, cx| {
        d.filter_input
            .update(cx, |input, cx| input.set_text("código", cx));
    });
    cx.run_until_parked();
    let (dialog, _) = open_with_dialog_state(&main, cx);
    assert!(matches!(
        dialog,
        DialogKind::OpenWith {
            selected_index: Some(0),
            ..
        }
    ));

    // Filtering by a query with no matches clears selection.
    dialogs.update(cx, |d, cx| {
        d.filter_input
            .update(cx, |input, cx| input.set_text("zzz_sem_match_zzz", cx));
    });
    cx.run_until_parked();
    let (dialog, _) = open_with_dialog_state(&main, cx);
    assert!(matches!(
        dialog,
        DialogKind::OpenWith {
            selected_index: None,
            ..
        }
    ));

    let _ = fs::remove_dir_all(&temp_dir);
}

#[gpui::test]
#[cfg(target_os = "linux")]
fn open_with_dialog_show_hidden_reloads_nodisplay_apps(cx: &mut TestAppContext) {
    let _lock = XDG_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (temp_dir, _env) = isolated_open_with_env("open_with_show_hidden");
    fs::write(
        temp_dir.join("data/applications/hidden-png.desktop"),
        "[Desktop Entry]\nType=Application\nName=Hidden Png Tool\nExec=/bin/true %f\nNoDisplay=true\nMimeType=image/png;\n",
    )
    .unwrap();
    let files = temp_dir.join("files");
    let png = files.join("picture.png");
    fs::write(&png, b"not really a png").unwrap();
    let (main, cx) = open_with_main_view(cx, files);
    let dialogs = main.read_with(cx, |main, _| main.dialogs.clone());

    dialogs.update(cx, |d, cx| d.open_open_with(png.clone(), cx));
    cx.run_until_parked();
    let (dialog, _) = open_with_dialog_state(&main, cx);
    assert!(!app_names(&dialog).iter().any(|n| n == "Hidden Png Tool"));

    dialogs.update(cx, |d, cx| d.toggle_open_with_show_hidden(cx));
    assert!(
        open_with_dialog_state(&main, cx).1,
        "toggle must reload in background"
    );
    cx.run_until_parked();
    let (dialog, loading) = open_with_dialog_state(&main, cx);
    assert!(!loading);
    assert!(matches!(
        dialog,
        DialogKind::OpenWith {
            show_hidden: true,
            ..
        }
    ));
    assert!(app_names(&dialog).iter().any(|n| n == "Hidden Png Tool"));

    let _ = fs::remove_dir_all(&temp_dir);
}

#[gpui::test]
#[cfg(target_os = "linux")]
fn open_with_dialog_persists_and_clears_default_in_mimeapps(cx: &mut TestAppContext) {
    let _lock = XDG_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (temp_dir, _env) = isolated_open_with_env("open_with_default_persist");
    let files = temp_dir.join("files");
    let png = files.join("picture.png");
    fs::write(&png, b"not really a png").unwrap();
    let (main, cx) = open_with_main_view(cx, files);
    let dialogs = main.read_with(cx, |main, _| main.dialogs.clone());

    dialogs.update(cx, |d, cx| d.open_open_with(png.clone(), cx));
    cx.run_until_parked();
    dialogs.update(cx, |d, cx| {
        d.toggle_open_with_set_as_default(cx);
        d.submit(cx);
    });
    cx.run_until_parked();
    assert_eq!(open_with_dialog_state(&main, cx).0, DialogKind::None);

    let mimeapps = fs::read_to_string(temp_dir.join("config/mimeapps.list")).unwrap();
    assert!(
        mimeapps.contains("image/png=png-viewer.desktop"),
        "expected persisted default in mimeapps.list, got:\n{mimeapps}"
    );

    // Reopening shows the configured default; clearing removes it and reloads.
    dialogs.update(cx, |d, cx| d.open_open_with(png.clone(), cx));
    cx.run_until_parked();
    let (dialog, _) = open_with_dialog_state(&main, cx);
    let DialogKind::OpenWith {
        mime_info: Some(mime),
        ..
    } = dialog
    else {
        panic!("expected mime_info on OpenWith dialog");
    };
    assert_eq!(
        mime.configured_default_id.as_deref(),
        Some("png-viewer.desktop")
    );
    assert!(!mime.configured_default_missing);

    dialogs.update(cx, |d, cx| d.clear_open_with_default(cx));
    cx.run_until_parked();
    let (dialog, loading) = open_with_dialog_state(&main, cx);
    assert!(!loading);
    let DialogKind::OpenWith {
        mime_info: Some(mime),
        ..
    } = dialog
    else {
        panic!("expected mime_info after clearing default");
    };
    assert!(mime.configured_default_id.is_none());

    let _ = fs::remove_dir_all(&temp_dir);
}

#[gpui::test]
#[cfg(target_os = "linux")]
fn open_with_dialog_detects_missing_configured_default(cx: &mut TestAppContext) {
    let _lock = XDG_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (temp_dir, _env) = isolated_open_with_env("open_with_missing_default");
    fs::write(
        temp_dir.join("config/mimeapps.list"),
        "[Default Applications]\nimage/png=deleted-app.desktop;\n",
    )
    .unwrap();
    let files = temp_dir.join("files");
    let png = files.join("picture.png");
    fs::write(&png, b"not really a png").unwrap();
    let (main, cx) = open_with_main_view(cx, files);
    let dialogs = main.read_with(cx, |main, _| main.dialogs.clone());

    dialogs.update(cx, |d, cx| d.open_open_with(png.clone(), cx));
    cx.run_until_parked();

    let (dialog, _) = open_with_dialog_state(&main, cx);
    let DialogKind::OpenWith {
        mime_info: Some(mime),
        ..
    } = dialog
    else {
        panic!("expected mime_info on OpenWith dialog");
    };
    assert_eq!(
        mime.configured_default_id.as_deref(),
        Some("deleted-app.desktop")
    );
    assert!(mime.configured_default_missing);

    let _ = fs::remove_dir_all(&temp_dir);
}

#[gpui::test]
#[cfg(target_os = "linux")]
fn open_with_dialog_remember_custom_creates_desktop_entry(cx: &mut TestAppContext) {
    let _lock = XDG_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (temp_dir, _env) = isolated_open_with_env("open_with_remember_custom");
    let files = temp_dir.join("files");
    let png = files.join("picture.png");
    fs::write(&png, b"not really a png").unwrap();
    let (main, cx) = open_with_main_view(cx, files);
    let dialogs = main.read_with(cx, |main, _| main.dialogs.clone());

    dialogs.update(cx, |d, cx| d.open_open_with(png.clone(), cx));
    cx.run_until_parked();
    dialogs.update(cx, |d, cx| {
        d.input.update(cx, |input, cx| input.set_text("true", cx));
        d.toggle_open_with_remember_custom(cx);
        d.submit(cx);
    });
    cx.run_until_parked();
    assert_eq!(open_with_dialog_state(&main, cx).0, DialogKind::None);

    let apps_dir = temp_dir.join("data/applications");
    let created = fs::read_dir(&apps_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .any(|e| e.file_name().to_string_lossy().starts_with("kwati-custom-"));
    assert!(created, "expected custom .desktop entry in {apps_dir:?}");

    let _ = fs::remove_dir_all(&temp_dir);
}

#[gpui::test]
#[cfg(target_os = "linux")]
fn confirm_executable_dialog_grants_exec_bit_and_saves_policy(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt;

    let _lock = XDG_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (temp_dir, _env) = isolated_open_with_env("confirm_exec");
    let files = temp_dir.join("files");
    let script = files.join("run.sh");
    fs::write(&script, "#!/bin/sh\nexit 0\n").unwrap();
    let mut perms = fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o644);
    fs::set_permissions(&script, perms).unwrap();

    let (main, cx) = open_with_main_view(cx, files);
    let dialogs = main.read_with(cx, |main, _| main.dialogs.clone());
    let app_state = main.read_with(cx, |main, _| main.app_state.clone());

    dialogs.update(cx, |d, cx| {
        d.open_confirm_executable(script.clone(), ExecutableKind::Script, true, cx);
    });
    cx.run_until_parked();
    let (dialog, _) = open_with_dialog_state(&main, cx);
    assert!(matches!(
        &dialog,
        DialogKind::ConfirmExecutable {
            target_path,
            kind: ExecutableKind::Script,
            needs_exec_bit: true,
            remember_run: false,
            error: None,
        } if *target_path == script
    ));

    // Generic submit() must NOT run executables.
    dialogs.update(cx, |d, cx| d.submit(cx));
    cx.run_until_parked();
    assert!(matches!(
        open_with_dialog_state(&main, cx).0,
        DialogKind::ConfirmExecutable { .. }
    ));

    // Toggling remember_run and calling run_executable sets +x, saves policy, and closes.
    dialogs.update(cx, |d, cx| {
        d.toggle_remember_run(cx);
        d.run_executable(false, cx);
    });
    cx.run_until_parked();
    assert_eq!(open_with_dialog_state(&main, cx).0, DialogKind::None);
    assert_ne!(
        fs::metadata(&script).unwrap().permissions().mode() & 0o111,
        0
    );
    assert_eq!(
        app_state.read_with(cx, |s, _| s.executable_open_policy()),
        kwati_core::ExecutableOpenPolicy::Run
    );

    let _ = fs::remove_dir_all(&temp_dir);
}

/// Even with "always run" remembered, granting the execute permission is the user's decision.
#[gpui::test]
#[cfg(target_os = "linux")]
fn running_a_file_without_exec_permission_asks_first(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt;

    let _lock = XDG_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (temp_dir, _env) = isolated_open_with_env("run_without_exec_bit");
    let files = temp_dir.join("files");
    let script = files.join("install");
    fs::write(&script, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o644)).unwrap();

    let (main, cx) = open_with_main_view(cx, files);
    let (app_state, dialogs, list, menu) = main.read_with(cx, |main, _| {
        (
            main.app_state.clone(),
            main.dialogs.clone(),
            main.list.clone(),
            main.context_menu.clone(),
        )
    });
    app_state.update(cx, |state, _| {
        state
            .set_executable_open_policy(kwati_core::ExecutableOpenPolicy::Run)
            .unwrap();
        state.select_index(0);
    });

    let assert_asks = |cx: &mut VisualTestContext, from: &str| {
        cx.run_until_parked();
        let (dialog, _) = open_with_dialog_state(&main, cx);
        assert!(
            matches!(
                &dialog,
                DialogKind::ConfirmExecutable {
                    target_path,
                    kind: ExecutableKind::Script,
                    needs_exec_bit: true,
                    ..
                } if *target_path == script
            ),
            "{from}: {dialog:?}"
        );
        assert_eq!(
            fs::metadata(&script).unwrap().permissions().mode() & 0o111,
            0,
            "{from}"
        );
        dialogs.update(cx, |d, cx| d.close(cx));
        cx.run_until_parked();
    };

    list.update(cx, |list, cx| list.open_selected(cx));
    assert_asks(cx, "open");

    for action in [
        ContextMenuAction::RunExecutable,
        ContextMenuAction::RunExecutableInTerminal,
    ] {
        let from = format!("{action:?}");
        menu.update(cx, |_, cx| cx.emit(ContextMenuEvent::Execute(action)));
        assert_asks(cx, &from);
    }

    let _ = fs::remove_dir_all(&temp_dir);
}

#[gpui::test]
#[cfg(target_os = "linux")]
fn confirm_executable_dialog_can_transition_to_open_with(cx: &mut TestAppContext) {
    let _lock = XDG_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (temp_dir, _env) = isolated_open_with_env("confirm_exec_open_with");
    let files = temp_dir.join("files");
    let exe = files.join("setup.exe");
    fs::write(&exe, b"MZfake").unwrap();

    let (main, cx) = open_with_main_view(cx, files);
    cx.simulate_resize(size(px(1200.), px(800.)));
    let dialogs = main.read_with(cx, |main, _| main.dialogs.clone());

    dialogs.update(cx, |d, cx| {
        d.open_confirm_executable(exe.clone(), ExecutableKind::Script, false, cx);
    });
    cx.executor().advance_clock(Duration::from_millis(500));
    cx.run_until_parked();
    assert!(cx.debug_bounds("dialog-exec-terminal").is_some());

    dialogs.update(cx, |d, cx| {
        d.open_confirm_executable(exe.clone(), ExecutableKind::WindowsExecutable, false, cx);
    });
    cx.executor().advance_clock(Duration::from_millis(500));
    cx.run_until_parked();
    assert!(cx.debug_bounds("dialog-exec-terminal").is_none());
    click(cx, "dialog-exec-open-with");
    assert!(matches!(
        open_with_dialog_state(&main, cx).0,
        DialogKind::OpenWith { target_path, .. } if target_path == exe
    ));

    let _ = fs::remove_dir_all(&temp_dir);
}

#[gpui::test]
#[cfg(target_os = "linux")]
fn open_with_app_rows_keep_height_and_do_not_overlap_when_scrolling(cx: &mut TestAppContext) {
    let _lock = XDG_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (temp_dir, _env) = isolated_open_with_env("open_with_row_layout");
    let apps_dir = temp_dir.join("data/applications");
    // Create enough entries with GenericName subtext to exceed the 220px scroll container.
    for i in 0..12 {
        fs::write(
            apps_dir.join(format!("app-{i:02}.desktop")),
            format!(
                "[Desktop Entry]\nType=Application\nName=Editor {i:02}\nGenericName=Text Editor\nExec=true %f\nMimeType=text/plain;\n"
            ),
        )
        .unwrap();
    }
    let files = temp_dir.join("files");
    let target = files.join("notes.txt");
    fs::write(&target, "hello").unwrap();

    let (main, cx) = open_with_main_view(cx, files);
    cx.simulate_resize(size(px(1200.), px(800.)));
    let dialogs = main.read_with(cx, |main, _| main.dialogs.clone());
    dialogs.update(cx, |d, cx| d.open_open_with(target, cx));
    cx.executor().advance_clock(Duration::from_millis(500));
    cx.run_until_parked();

    let first = cx
        .debug_bounds("open-with-app-0")
        .expect("first open-with row bounds");
    let second = cx
        .debug_bounds("open-with-app-1")
        .expect("second open-with row bounds");
    let third = cx
        .debug_bounds("open-with-app-2")
        .expect("third open-with row bounds");

    assert!(
        first.size.height >= px(36.),
        "two-line row should not shrink below its natural height: {first:?}"
    );
    assert!(
        second.top() >= first.bottom(),
        "second row overlaps first: first={first:?}, second={second:?}"
    );
    assert!(
        third.top() >= second.bottom(),
        "third row overlaps second: second={second:?}, third={third:?}"
    );

    let _ = fs::remove_dir_all(&temp_dir);
}

/// Opens "Abrir com…" on a text file that `count` applications can open, and no other
/// application installed.
#[cfg(target_os = "linux")]
fn open_with_many_apps<'a>(
    cx: &'a mut TestAppContext,
    temp_dir: &Path,
    count: usize,
) -> (Entity<MainView>, &'a mut VisualTestContext) {
    let apps_dir = temp_dir.join("data/applications");
    fs::remove_file(apps_dir.join("png-viewer.desktop")).unwrap();
    fs::remove_file(apps_dir.join("jpeg-viewer.desktop")).unwrap();
    for i in 0..count {
        fs::write(
            apps_dir.join(format!("app-{i:03}.desktop")),
            format!(
                "[Desktop Entry]\nType=Application\nName=Editor {i:03}\nGenericName=Text Editor\nExec=/bin/true %f\nMimeType=text/plain;\n"
            ),
        )
        .unwrap();
    }
    let files = temp_dir.join("files");
    let target = files.join("notes.txt");
    fs::write(&target, "hello").unwrap();

    let (main, cx) = open_with_main_view(cx, files);
    cx.simulate_resize(size(px(1200.), px(800.)));
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, _| {
            state.settings.motion_preference = MotionPreference::Reduced;
        })
    });
    let dialogs = main.read_with(cx, |main, _| main.dialogs.clone());
    dialogs.update_in(cx, |d, window, cx| {
        d.open_open_with(target, cx);
        d.focus(window, cx);
    });
    cx.executor().advance_clock(Duration::from_millis(500));
    cx.run_until_parked();
    (main, cx)
}

#[cfg(target_os = "linux")]
fn selected_app(main: &Entity<MainView>, cx: &mut VisualTestContext) -> Option<usize> {
    match open_with_dialog_state(main, cx).0 {
        DialogKind::OpenWith { selected_index, .. } => selected_index,
        other => panic!("expected DialogKind::OpenWith, got {other:?}"),
    }
}

#[gpui::test]
#[cfg(target_os = "linux")]
fn open_with_builds_only_visible_rows(cx: &mut TestAppContext) {
    let _lock = XDG_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (temp_dir, _env) = isolated_open_with_env("open_with_visible_rows");
    let (main, cx) = open_with_many_apps(cx, &temp_dir, 500);

    assert!(cx.debug_bounds("open-with-app-0").is_some());
    assert_eq!(cx.debug_bounds("open-with-app-499"), None);

    cx.simulate_keystrokes("up");
    assert_eq!(selected_app(&main, cx), Some(499));
    let last = cx.debug_bounds("open-with-app-499").unwrap();
    assert_eq!(cx.debug_bounds("open-with-app-0"), None);

    // The rows between the two ends were never on screen, and a fast wheel still counts them.
    cx.simulate_event(ScrollWheelEvent {
        position: last.center(),
        delta: ScrollDelta::Pixels(point(px(0.), (last.size.height + px(4.)) * 20.)),
        ..Default::default()
    });
    cx.run_until_parked();
    assert_eq!(cx.debug_bounds("open-with-app-479"), Some(last));

    let _ = fs::remove_dir_all(&temp_dir);
}

/// Fails unless the whole row at `selector` is in the visible part of the applications.
#[cfg(target_os = "linux")]
#[track_caller]
fn shown(cx: &mut VisualTestContext, selector: &'static str) {
    let list = cx.debug_bounds("open-with-apps").unwrap();
    let row = cx.debug_bounds(selector).expect(selector);
    assert!(
        row.top() >= list.top() && row.bottom() <= list.bottom(),
        "{selector} is cut: {row:?} in {list:?}"
    );
}

#[gpui::test]
#[cfg(target_os = "linux")]
fn open_with_keys_reach_every_app_in_a_long_list(cx: &mut TestAppContext) {
    let _lock = XDG_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (temp_dir, _env) = isolated_open_with_env("open_with_long_list_keys");
    let (main, cx) = open_with_many_apps(cx, &temp_dir, 30);
    cx.simulate_keystrokes("up");
    assert_eq!(selected_app(&main, cx), Some(29));
    shown(cx, "open-with-app-29");
    cx.simulate_keystrokes("down");
    assert_eq!(selected_app(&main, cx), Some(0));
    shown(cx, "open-with-app-0");
    cx.simulate_keystrokes(&["down"; 15].join(" "));
    assert_eq!(selected_app(&main, cx), Some(15));
    shown(cx, "open-with-app-15");

    // Tab goes through every application, on screen or not, and then on to what follows them.
    let tab = |cx: &mut VisualTestContext, times: usize| {
        cx.simulate_keystrokes(&vec!["tab"; times].join(" "));
    };
    let show_hidden = 1;
    tab(cx, show_hidden + 30);
    cx.simulate_keystrokes("space");
    assert_eq!(selected_app(&main, cx), Some(29));
    let custom_command = 1;
    tab(cx, custom_command + 1);
    cx.simulate_keystrokes("space");
    assert!(matches!(
        open_with_dialog_state(&main, cx).0,
        DialogKind::OpenWith {
            set_as_default: true,
            ..
        }
    ));
    tab(cx, 1);
    cx.simulate_keystrokes("enter");
    assert_eq!(open_with_dialog_state(&main, cx).0, DialogKind::None);

    let _ = fs::remove_dir_all(&temp_dir);
}

#[gpui::test]
#[cfg(target_os = "linux")]
fn tab_brings_the_focused_application_into_view(cx: &mut TestAppContext) {
    let _lock = XDG_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (temp_dir, _env) = isolated_open_with_env("open_with_tab_scrolls");
    let (_main, cx) = open_with_many_apps(cx, &temp_dir, 30);

    let show_hidden = 1;
    cx.simulate_keystrokes(&vec!["tab"; show_hidden + 21].join(" "));
    shown(cx, "open-with-app-20");
    cx.simulate_keystrokes(&["shift-tab"; 20].join(" "));
    shown(cx, "open-with-app-0");

    // From the other side, the last application comes first.
    let filter = 1;
    let controls_after_the_list = 5;
    let back = show_hidden + filter + controls_after_the_list + 1;
    cx.simulate_keystrokes(&vec!["shift-tab"; back].join(" "));
    shown(cx, "open-with-app-29");

    let _ = fs::remove_dir_all(&temp_dir);
}

#[gpui::test]
fn the_search_builds_only_visible_rows(cx: &mut TestAppContext) {
    let dir = PathBuf::from("/kwati-search-rows");
    let (main, state, cx) = window_listing(cx, dir.clone(), Vec::new());
    state.update(cx, |state, _| {
        state.settings.motion_preference = MotionPreference::Reduced;
    });
    let search = main.read_with(cx, |main, _| main.search.clone());
    search.update(cx, |search, cx| {
        search.is_active = true;
        search.results = (0..100)
            .map(|i| SearchHit {
                path: dir.join(format!("hit_{}.txt", "a".repeat(i))),
                score: 1,
            })
            .collect();
        cx.notify();
    });
    cx.run_until_parked();

    let first = cx.debug_bounds("search-result-0").unwrap();
    // Every row fills the panel, whatever the length of its name.
    assert_eq!(cx.debug_bounds("search-result-1").unwrap().size, first.size);
    assert_eq!(cx.debug_bounds("search-result-99"), None);

    search.update(cx, |search, cx| search.select_previous(cx));
    cx.run_until_parked();
    let last = cx.debug_bounds("search-result-99").unwrap();
    assert_eq!(cx.debug_bounds("search-result-0"), None);

    // A step that stays on screen does not move the list, in either direction.
    search.update(cx, |search, cx| search.select_previous(cx));
    cx.run_until_parked();
    assert_eq!(cx.debug_bounds("search-result-99"), Some(last));
    search.update(cx, |search, cx| {
        search.select_next(cx);
        search.select_next(cx);
    });
    cx.run_until_parked();
    assert_eq!(cx.debug_bounds("search-result-0"), Some(first));
    for _ in 0..12 {
        search.update(cx, |search, cx| search.select_next(cx));
        cx.run_until_parked();
    }
    // Going down past the edge brings in one row at a time.
    assert_eq!(
        cx.debug_bounds("search-result-12").unwrap().bottom(),
        last.bottom()
    );
}

#[test]
fn archive_summary_says_what_the_list_leaves_out() {
    let row = ArchiveListingRow {
        name: "a.txt".into(),
        depth: 0,
        is_dir: false,
        size: 5,
    };
    let whole = ArchiveListing {
        rows: vec![row.clone()],
        file_count: 1,
        total_size: 5,
        ..ArchiveListing::default()
    };
    assert_eq!(
        archive_listing_summary(&whole),
        ("1 arquivo, 0 pastas · 5 B".into(), None)
    );

    let cut = ArchiveListing {
        rows: vec![row],
        file_count: 1200,
        dir_count: 1,
        total_size: 5,
        encrypted: true,
        incomplete: true,
    };
    assert_eq!(
        archive_listing_summary(&cut),
        (
            "1.200 arquivos, 1 pasta · 5 B".into(),
            Some("Listagem parcial · Mostrando 1 de 1.201 itens · Protegido por senha".into())
        )
    );
}

#[gpui::test]
fn selecting_an_archive_lists_it_and_leaving_it_stops_the_work(cx: &mut TestAppContext) {
    let dir = std::env::temp_dir().join(format!("kwati_preview_archive_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("projeto")).unwrap();
    // Windows does not allow control characters in names, which the list must leave out.
    let name = if cfg!(windows) { "a.txt" } else { "a\u{7}.txt" };
    fs::write(dir.join("projeto").join(name), "hello").unwrap();
    fs::write(dir.join("notas.txt"), "texto compactado").unwrap();
    for (source, name, format) in [
        ("projeto", "a.zip", ArchiveFormat::Zip),
        ("notas.txt", "b.gz", ArchiveFormat::Gz),
    ] {
        compress_entries(
            &[dir.join(source)],
            &dir.join(name),
            &CompressOptions::new(format, Arc::new(AtomicBool::new(false))),
            &mut |_| {},
        )
        .unwrap();
    }
    fs::write(dir.join("c.7z"), [0xAB; 64]).unwrap();
    let entries =
        ["a.zip", "b.gz", "c.7z"].map(|name| Entry::new(name.into(), dir.join(name), false));
    let (main, state, cx) = window_listing(cx, dir.clone(), entries.to_vec());
    let load = |cx: &mut VisualTestContext, ix: usize| {
        select(&state, cx, ix);
        cx.executor().advance_clock(Duration::from_millis(60));
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            cx.run_until_parked();
            let kind = state.read_with(cx, |state, _| state.preview_state.clone().unwrap().kind);
            if !matches!(kind, PreviewKind::Loading) {
                return kind;
            }
            assert!(std::time::Instant::now() < deadline, "preview never loaded");
            std::thread::sleep(Duration::from_millis(5));
        }
    };

    let PreviewKind::Archive(listing) = load(cx, 0) else {
        panic!("expected the contents of the archive");
    };
    let names: Vec<_> = listing.rows.iter().map(|row| row.name.as_str()).collect();
    assert_eq!(names, ["projeto", "a.txt"]);
    assert!(cx.debug_bounds("preview-archive-list").is_some());
    assert!(cx.debug_bounds("preview-archive-summary").is_some());

    let cancel = main.read_with(cx, |main, cx| {
        Arc::clone(&main.preview.read(cx).archive_cancel)
    });
    assert!(!cancel.load(Ordering::Relaxed));
    assert_eq!(load(cx, 1), PreviewKind::Text("texto compactado".into()));
    assert!(cancel.load(Ordering::Relaxed));
    main.read_with(cx, |main, cx| {
        assert_eq!(main.preview.read(cx).cached_text_line_count(), 1);
    });

    assert!(matches!(load(cx, 2), PreviewKind::Unavailable(_)));

    let _ = fs::remove_dir_all(&dir);
}

/// A platform hands text to the input handler it took out of the window, and the window can be
/// drawn before the handler is back. The panes below the field are then reused without it.
#[gpui::test]
fn the_search_takes_text_when_the_window_is_drawn_while_it_arrives(cx: &mut TestAppContext) {
    let (main, _state, cx) = window_listing(cx, PathBuf::from("/kwati-search-typing"), Vec::new());

    cx.simulate_keystrokes("ctrl-f");
    for text in ["n", "o"] {
        cx.simulate_ime_commit(text);
    }
    cx.simulate_input("t");

    let typed = main.read_with(cx, |main, cx| {
        let search = main.search.read(cx);
        search.search_input.read(cx).text().to_string()
    });
    assert_eq!(typed, "not");
}
