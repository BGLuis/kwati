//! Drive context menus and tabbed Properties modal workflows.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use gpui::{
    point, px, size, AppContext as _, Entity, Modifiers, MouseButton, Pixels, Point,
    TestAppContext, VisualTestContext,
};
use kwati_core::{BenchmarkSize, Location, NetworkMount, UnmountedDrive, Volume};
use kwati_gui::actions::register_keybindings;
use kwati_gui::components::register_text_input_keybindings;
use kwati_gui::state::AppState;
use kwati_gui::views::sidebar_view::SidebarVolume;
use kwati_gui::views::{
    ContextMenuAction, ContextMenuEntry, MainView, PropertiesTab, PropertiesTarget,
};

const GB: u64 = 1024 * 1024 * 1024;
static COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "kwati_gui_props_{label}_{}_{}",
            std::process::id(),
            id
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("hello.txt"), "olá kwatí\nsegunda linha\n").unwrap();
        fs::write(dir.join("sub").join("inside.txt"), "1234567890").unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn open_window<'a>(
    cx: &'a mut TestAppContext,
    dir: &Path,
) -> (Entity<MainView>, &'a mut VisualTestContext) {
    cx.update(|cx| {
        register_keybindings(cx);
        register_text_input_keybindings(cx);
    });
    let location = Location::Local(dir.to_path_buf());
    let (main, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            let mut state = AppState::new(location);
            state.attach(cx);
            state.reload_entries();
            state
        });
        MainView::new(state, window, cx)
    });
    cx.simulate_resize(size(px(1100.), px(760.)));
    cx.run_until_parked();
    (main, cx)
}

fn menu_actions(main: &Entity<MainView>, cx: &mut VisualTestContext) -> Vec<ContextMenuAction> {
    main.read_with(cx, |main, cx| {
        main.context_menu
            .read(cx)
            .entries()
            .iter()
            .filter_map(|e| match e {
                ContextMenuEntry::Item { action, .. } => Some(*action),
                _ => None,
            })
            .collect()
    })
}

fn click_menu_action(
    main: &Entity<MainView>,
    cx: &mut VisualTestContext,
    target_action: ContextMenuAction,
) {
    let ix = main.read_with(cx, |main, cx| {
        main.context_menu
            .read(cx)
            .entries()
            .iter()
            .position(|e| {
                matches!(
                    e,
                    ContextMenuEntry::Item { action, .. } if *action == target_action
                )
            })
            .unwrap_or_else(|| panic!("action {target_action:?} not found in menu"))
    });
    let selector: &'static str = Box::leak(format!("context-menu-item-{ix}").into_boxed_str());
    let center = cx
        .debug_bounds(selector)
        .expect("menu item bounds")
        .center();
    cx.simulate_mouse_down(center, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(center, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
}

fn right_click(cx: &mut VisualTestContext, pos: Point<Pixels>) {
    cx.simulate_mouse_move(pos, None, Modifiers::none());
    cx.simulate_mouse_down(pos, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(pos, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
}

#[gpui::test]
fn right_clicking_mounted_and_unmounted_drives_opens_context_menus_with_properties(
    cx: &mut TestAppContext,
) {
    let dir = TempDir::new("drive_menus");
    let (main, cx) = open_window(cx, dir.path());

    let mounted = Volume {
        name: "Pendrive".into(),
        mount_point: dir.path().to_path_buf(),
        total_space: 32 * GB,
        available_space: 12 * GB,
        free_space: 12 * GB,
        file_system: "exfat".into(),
        is_removable: true,
        is_read_only: false,
    };
    let unmounted = UnmountedDrive {
        id: "/org/freedesktop/UDisks2/block_devices/sdc1".into(),
        drive_id: None,
        name: "BackupUSB".into(),
        device: "/dev/sdc1".into(),
        file_system: "ext4".into(),
        total_space: 128 * GB,
    };
    let share = NetworkMount {
        name: "media on nas".into(),
        mount_point: dir.path().join("sub"),
        file_system: "cifs".into(),
    };

    main.update(cx, |main, cx| {
        main.sidebar.update(cx, |sb, cx| {
            sb.volumes = vec![SidebarVolume::from(mounted)];
            sb.unmounted_drives = vec![unmounted];
            sb.network = vec![share];
            cx.notify();
        });
    });
    cx.run_until_parked();

    // Mounted removable drive context menu
    let drive_center = cx
        .debug_bounds("drive-row-0")
        .expect("drive-row-0 bounds")
        .center();
    right_click(cx, drive_center);

    assert_eq!(
        menu_actions(&main, cx),
        [
            ContextMenuAction::DriveOpen(0),
            ContextMenuAction::DriveCopyLocation(0),
            ContextMenuAction::DrivePin(0),
            ContextMenuAction::DriveEject(0),
            ContextMenuAction::DriveProperties(0),
        ]
    );

    // Click "Propriedades" on the mounted drive
    click_menu_action(&main, cx, ContextMenuAction::DriveProperties(0));
    main.read_with(cx, |main, cx| {
        let props = main.properties.read(cx);
        assert!(props.is_open());
        assert!(matches!(
            props.target,
            PropertiesTarget::MountedDrive { .. }
        ));
        assert_eq!(
            props.available_tabs(),
            vec![
                PropertiesTab::General,
                PropertiesTab::Permissions,
                PropertiesTab::Details,
                PropertiesTab::Health,
                PropertiesTab::Benchmark,
            ]
        );
    });

    // Escape closes Properties
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    main.read_with(cx, |main, cx| assert!(!main.properties.read(cx).is_open()));

    // Unmounted drive context menu
    let unmounted_center = cx
        .debug_bounds("unmounted-drive-row-0")
        .expect("unmounted-drive-row-0 bounds")
        .center();
    right_click(cx, unmounted_center);
    assert_eq!(
        menu_actions(&main, cx),
        [
            ContextMenuAction::UnmountedDriveMount(0),
            ContextMenuAction::UnmountedDriveCopyDevice(0),
            ContextMenuAction::UnmountedDriveProperties(0),
        ]
    );

    click_menu_action(&main, cx, ContextMenuAction::UnmountedDriveProperties(0));
    main.read_with(cx, |main, cx| {
        let props = main.properties.read(cx);
        assert!(props.is_open());
        assert!(matches!(props.target, PropertiesTarget::UnmountedDrive(_)));
        assert_eq!(
            props.available_tabs(),
            vec![
                PropertiesTab::General,
                PropertiesTab::Details,
                PropertiesTab::Health,
            ]
        );
        let drive = props.drive_properties().expect("drive properties loaded");
        assert!(!drive.is_mounted);
        assert_eq!(drive.name, "BackupUSB");
    });
}

#[gpui::test]
fn properties_shortcut_opens_file_properties_with_tabs_details_and_hashes(cx: &mut TestAppContext) {
    let dir = TempDir::new("file_props");
    let (main, cx) = open_window(cx, dir.path());

    // Select hello.txt
    let hello_path = dir.path().join("hello.txt");
    main.update(cx, |main, cx| {
        main.app_state.update(cx, |state, cx| {
            let ix = state
                .entries
                .iter()
                .position(|e| e.path == hello_path)
                .expect("hello.txt in listing");
            state.select_index(ix);
            cx.notify();
        });
    });
    cx.run_until_parked();

    cx.simulate_keystrokes("alt-enter");
    cx.run_until_parked();

    main.read_with(cx, |main, cx| {
        let props = main.properties.read(cx);
        assert!(props.is_open());
        assert_eq!(
            props.target,
            PropertiesTarget::LocalPath(hello_path.clone())
        );
        assert_eq!(
            props.available_tabs(),
            vec![
                PropertiesTab::General,
                PropertiesTab::Permissions,
                PropertiesTab::Details,
                PropertiesTab::Checksums,
            ]
        );
        let fp = props.file_properties().expect("file properties loaded");
        assert_eq!(fp.name, "hello.txt");
        assert!(fp.is_file);
    });

    // Switch to Checksums tab and trigger hash calculation
    main.update(cx, |main, cx| {
        main.properties.update(cx, |props, cx| {
            props.set_tab(PropertiesTab::Checksums, cx);
            props.start_hash_calculation(cx);
        });
    });
    // Wait briefly for dedicated worker thread to finish hashing the small test file.
    for _ in 0..40 {
        cx.run_until_parked();
        let done = main.read_with(cx, |main, cx| {
            main.properties.read(cx).computed_hashes().is_some()
        });
        if done {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    main.read_with(cx, |main, cx| {
        let hashes = main
            .properties
            .read(cx)
            .computed_hashes()
            .expect("hashes computed");
        assert_eq!(hashes.sha256.len(), 64);
        assert_eq!(hashes.md5.len(), 32);
        assert_eq!(hashes.crc32.len(), 8);
    });
}

#[gpui::test]
fn folder_properties_computes_recursive_size_and_supports_rename(cx: &mut TestAppContext) {
    let dir = TempDir::new("folder_props");
    let sub_path = dir.path().join("sub");
    let (main, cx) = open_window(cx, dir.path());

    main.update(cx, |main, cx| {
        main.properties.update(cx, |props, cx| {
            props.open_local_path(sub_path.clone(), cx);
        });
    });

    for _ in 0..40 {
        cx.run_until_parked();
        let completed = main.read_with(cx, |main, cx| {
            main.properties
                .read(cx)
                .dir_size_stats()
                .is_some_and(|s| s.completed)
        });
        if completed {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    main.read_with(cx, |main, cx| {
        let stats = main
            .properties
            .read(cx)
            .dir_size_stats()
            .expect("dir size stats");
        assert!(stats.completed);
        assert_eq!(stats.file_count, 1);
        assert_eq!(stats.dir_count, 0);
        assert_eq!(stats.total_bytes, 10);
    });

    // Right-clicking empty space context menu has Properties
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    let place_pos = point(px(500.), px(500.));
    right_click(cx, place_pos);
    assert!(menu_actions(&main, cx).contains(&ContextMenuAction::Properties));
}

#[gpui::test]
fn drive_properties_health_and_benchmark_tabs_work_end_to_end(cx: &mut TestAppContext) {
    let dir = TempDir::new("drive_health_bench");
    let (main, cx) = open_window(cx, dir.path());

    main.update(cx, |main, cx| {
        main.properties.update(cx, |props, cx| {
            props.open_mounted_drive(dir.path().to_path_buf(), "TesteSSD".into(), false, cx);
        });
    });

    // Wait for off-thread SMART health inspection to resolve (even on tmpfs it returns a Loaded report).
    // Up to 30 s: on Windows it starts PowerShell, which takes seconds on a CI runner.
    for _ in 0..2000 {
        cx.run_until_parked();
        let ready = main.read_with(cx, |main, cx| {
            main.properties.read(cx).drive_health().is_some()
        });
        if ready {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }

    main.update(cx, |main, cx| {
        main.properties.update(cx, |props, cx| {
            assert!(props.drive_health().is_some());
            props.set_tab(PropertiesTab::Health, cx);
        });
    });
    cx.run_until_parked();

    // Switch to Benchmark tab, pick 64 MiB, and run the 4-profile CrystalDiskMark test.
    main.update(cx, |main, cx| {
        main.properties.update(cx, |props, cx| {
            props.set_tab(PropertiesTab::Benchmark, cx);
            props.set_benchmark_size(BenchmarkSize::MiB64, cx);
            props.start_drive_benchmark(cx);
        });
    });

    // Up to 60 s: the time caps of the benchmark passes alone add up to about 30 s.
    for _ in 0..2400 {
        cx.run_until_parked();
        let done = main.read_with(cx, |main, cx| {
            main.properties.read(cx).benchmark_report().is_some()
        });
        if done {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }

    main.read_with(cx, |main, cx| {
        let report = main
            .properties
            .read(cx)
            .benchmark_report()
            .expect("benchmark report should complete");
        assert_eq!(report.size, BenchmarkSize::MiB64);
        assert_eq!(report.rows.len(), 4);
        for row in &report.rows {
            assert!(row.read_mb_s.is_some_and(|v| v > 0.0));
            assert!(row.write_mb_s.is_some_and(|v| v > 0.0));
        }
    });
}
