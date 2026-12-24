//! The Drives section of the sidebar (#60, #61).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{
    point, px, size, AppContext as _, Bounds, Entity, Modifiers, MouseButton, Pixels,
    TestAppContext, VisualTestContext,
};
use kwati_core::{
    DriveError, Location, NetworkMount, PlaceEntry, Settings, UnmountedDrive, Volume,
};
use kwati_gui::components::IconName;
use kwati_gui::layout::{SidebarWidth, SIDEBAR_DEFAULT, SIDEBAR_MIN};
use kwati_gui::state::AppState;
use kwati_gui::theme::Theme;
use kwati_gui::tokens::size::SIDEBAR_ROW;
use kwati_gui::views::sidebar_view::{
    system_home_dir, usage_bar_color, DriveBackend, SidebarView, SidebarViewEvent, SidebarVolume,
};
use kwati_gui::views::MainView;

const GB: u64 = 1024 * 1024 * 1024;

static COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "kwati_gui_drives_{label}_{}_{}",
            std::process::id(),
            id
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct MockDriveState {
    mounted: Vec<Volume>,
    unmounted: Result<Vec<UnmountedDrive>, DriveError>,
    network: Vec<NetworkMount>,
    eject_result: Option<Result<(), DriveError>>,
    mount_result: Option<Result<PathBuf, DriveError>>,
    ejected_paths: Vec<PathBuf>,
    mounted_ids: Vec<String>,
    remove_on_eject: bool,
    mounted_volume_on_mount: Option<Volume>,
    /// Watchers that hold a folder of the drive open: ejecting fails as busy while there are any.
    open_watchers: Arc<AtomicU64>,
}

impl Default for MockDriveState {
    fn default() -> Self {
        Self {
            mounted: Vec::new(),
            unmounted: Ok(Vec::new()),
            network: Vec::new(),
            eject_result: None,
            mount_result: None,
            ejected_paths: Vec::new(),
            mounted_ids: Vec::new(),
            remove_on_eject: false,
            mounted_volume_on_mount: None,
            open_watchers: Arc::default(),
        }
    }
}

struct MockDriveBackend {
    state: Mutex<MockDriveState>,
}

impl MockDriveBackend {
    fn new(state: MockDriveState) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(state),
        })
    }
}

impl DriveBackend for MockDriveBackend {
    fn list_mounted(&self) -> Vec<Volume> {
        self.state.lock().unwrap().mounted.clone()
    }

    fn list_unmounted(&self) -> Result<Vec<UnmountedDrive>, DriveError> {
        self.state.lock().unwrap().unmounted.clone()
    }

    fn list_network(&self) -> Vec<NetworkMount> {
        self.state.lock().unwrap().network.clone()
    }

    fn mount(&self, drive: &UnmountedDrive) -> Result<PathBuf, DriveError> {
        let mut guard = self.state.lock().unwrap();
        guard.mounted_ids.push(drive.id.clone());
        let res = guard
            .mount_result
            .clone()
            .unwrap_or_else(|| Err(DriveError::Backend("no mock mount configured".into())));
        if let Ok(ref mount_point) = res {
            if let Ok(ref mut unmounted) = guard.unmounted {
                unmounted.retain(|d| d.id != drive.id);
            }
            if let Some(vol) = guard.mounted_volume_on_mount.clone() {
                guard.mounted.push(vol);
            } else {
                guard.mounted.push(Volume {
                    name: drive.name.clone(),
                    mount_point: mount_point.clone(),
                    total_space: drive.total_space,
                    available_space: drive.total_space,
                    free_space: drive.total_space,
                    file_system: drive.file_system.clone(),
                    is_removable: true,
                    is_read_only: false,
                });
            }
        }
        res
    }

    fn eject(&self, mount_point: &Path) -> Result<(), DriveError> {
        let mut guard = self.state.lock().unwrap();
        guard.ejected_paths.push(mount_point.to_path_buf());
        if guard.open_watchers.load(Ordering::SeqCst) > 0 {
            return Err(DriveError::Busy("target is busy".into()));
        }
        let res = guard.eject_result.clone().unwrap_or(Ok(()));
        if res.is_ok() && guard.remove_on_eject {
            guard.mounted.retain(|v| v.mount_point != mount_point);
        }
        res
    }
}

fn removable_volume(name: &str, mount_point: PathBuf, total_gb: u64, free_gb: u64) -> Volume {
    Volume {
        name: name.into(),
        mount_point,
        total_space: total_gb * GB,
        available_space: free_gb * GB,
        free_space: free_gb * GB,
        file_system: "vfat".into(),
        is_removable: true,
        is_read_only: false,
    }
}

fn unmounted_usb(id: &str, name: &str, device: &str, total_gb: u64) -> UnmountedDrive {
    UnmountedDrive {
        id: id.into(),
        drive_id: Some("/org/freedesktop/UDisks2/drives/usb0".into()),
        name: name.into(),
        device: device.into(),
        file_system: "exfat".into(),
        total_space: total_gb * GB,
    }
}

#[gpui::test]
fn refreshing_drives_lists_a_newly_mounted_drive_with_its_free_space(cx: &mut TestAppContext) {
    let state = cx.new(|_| AppState::new(Location::Local(std::env::temp_dir())));
    let sidebar = cx.new(|cx| SidebarView::new(state.clone(), cx));
    // Lets the first poll finish; the next one waits on a timer the test clock never reaches.
    cx.run_until_parked();

    let usb = Volume {
        name: "USB".into(),
        mount_point: PathBuf::from("/media/usb"),
        total_space: 16 * GB,
        available_space: 3 * GB,
        free_space: 3 * GB,
        file_system: "vfat".into(),
        is_removable: true,
        is_read_only: false,
    };
    sidebar.update(cx, |sidebar, cx| {
        sidebar.refresh_devices_with(move || (vec![usb], Vec::new()), cx)
    });
    cx.run_until_parked();

    sidebar.read_with(cx, |sidebar, _| {
        assert_eq!(sidebar.volumes.len(), 1);
        assert_eq!(sidebar.volumes[0].name, "USB");
        assert_eq!(
            sidebar.volumes[0].capacity_summary(),
            "3,0 GB livres de 16 GB"
        );
    });
}

#[gpui::test]
fn refreshing_drives_lists_mounted_and_unmounted_and_survives_unmounted_errors(
    cx: &mut TestAppContext,
) {
    let usb_mount = PathBuf::from("/media/usb-data");
    let backend = MockDriveBackend::new(MockDriveState {
        mounted: vec![removable_volume("DATA", usb_mount, 16, 10)],
        unmounted: Ok(vec![unmounted_usb("block/sdb1", "BACKUP", "/dev/sdb1", 64)]),
        ..Default::default()
    });

    let state = cx.new(|_| AppState::new(Location::Local(std::env::temp_dir())));
    let sidebar = cx.new(|cx| SidebarView::with_drive_backend(state.clone(), backend.clone(), cx));
    cx.run_until_parked();

    sidebar.read_with(cx, |sidebar, _| {
        assert_eq!(sidebar.volumes.len(), 1);
        assert_eq!(sidebar.volumes[0].name, "DATA");
        assert_eq!(sidebar.unmounted_drives.len(), 1);
        assert_eq!(sidebar.unmounted_drives[0].name, "BACKUP");
    });

    // If unmounted_drives() errors, refreshing drives must not panic and still lists mounted volumes.
    {
        let mut guard = backend.state.lock().unwrap();
        guard.unmounted = Err(DriveError::Backend("udisks2 unavailable".into()));
    }
    sidebar.update(cx, |sidebar, cx| sidebar.refresh_devices(cx));
    cx.run_until_parked();

    sidebar.read_with(cx, |sidebar, _| {
        assert_eq!(sidebar.volumes.len(), 1);
        assert_eq!(sidebar.volumes[0].name, "DATA");
        assert!(sidebar.unmounted_drives.is_empty());
    });
}

#[gpui::test]
fn ejecting_idle_removable_drive_navigates_home_first_removes_drive_and_sets_safe_status(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new("idle_eject");
    let usb_mount = temp.path().join("usb");
    let dcim = usb_mount.join("DCIM");
    std::fs::create_dir_all(&dcim).unwrap();

    let backend = MockDriveBackend::new(MockDriveState {
        mounted: vec![removable_volume("FLASH_DRIVE", usb_mount.clone(), 32, 24)],
        unmounted: Ok(Vec::new()),
        eject_result: Some(Ok(())),
        remove_on_eject: true,
        ..Default::default()
    });

    let state_holder: Arc<Mutex<Option<gpui::Entity<AppState>>>> = Arc::new(Mutex::new(None));
    let state_holder_clone = Arc::clone(&state_holder);
    let backend_clone = Arc::clone(&backend);

    let (sidebar, cx) = cx.add_window_view(|_, cx| {
        let mut settings = Settings::default();
        settings.places = Some(vec![PlaceEntry::Trash]);
        let state = cx.new(|cx| {
            let mut s = AppState::new(Location::Local(dcim.clone()));
            s.settings = settings;
            s.attach(cx);
            s.reload_entries();
            s
        });
        *state_holder_clone.lock().unwrap() = Some(state.clone());
        SidebarView::with_drive_backend(state, backend_clone, cx)
    });
    cx.simulate_resize(size(px(1200.), px(720.)));
    cx.run_until_parked();

    let state = state_holder.lock().unwrap().clone().unwrap();
    let eject_bounds = cx
        .debug_bounds("drive-eject-0")
        .expect("eject button bounds for removable mounted drive");

    cx.simulate_mouse_down(eject_bounds.center(), MouseButton::Left, Default::default());
    cx.run_until_parked();

    let expected_home = system_home_dir()
        .filter(|p| p.is_dir())
        .unwrap_or_else(std::env::temp_dir);

    assert_eq!(backend.state.lock().unwrap().ejected_paths, vec![usb_mount]);
    sidebar.read_with(cx, |sidebar, _| {
        assert!(
            sidebar.volumes.is_empty(),
            "ejected drive should be removed from sidebar"
        );
    });
    state.read_with(cx, |state, _| {
        assert_eq!(state.current_location, Location::Local(expected_home));
        assert!(state.status_is_completion);
        let msg = state.status_message.as_deref().unwrap_or("");
        assert!(msg.contains("FLASH_DRIVE"), "status: {msg}");
        assert!(
            msg.to_ascii_lowercase().contains("remover com segurança"),
            "status should clearly state safe to remove: {msg}"
        );
    });
}

/// Holds its folder open from before it is ready until it is dropped, which takes a while.
struct SlowWatcher(Arc<AtomicU64>, Duration);

impl Drop for SlowWatcher {
    fn drop(&mut self) {
        std::thread::sleep(self.1);
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[gpui::test]
fn a_drive_is_ejected_only_after_its_watchers_let_go(cx: &mut TestAppContext) {
    // Its folder on screen and watched, its watcher still starting, its folder just left, and a
    // watcher that takes longer than the eject may wait, which then goes ahead.
    for case in ["watched", "starting", "left", "stuck"] {
        let release = Duration::from_millis(if case == "stuck" { 2000 } else { 100 });
        let temp = TempDir::new(case);
        let usb = temp.path().join("usb");
        let folder = usb.join("DCIM");
        let elsewhere = temp.path().join("elsewhere");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();

        let open_watchers = Arc::<AtomicU64>::default();
        let (starting, started) = std::sync::mpsc::channel();
        let backend = MockDriveBackend::new(MockDriveState {
            mounted: vec![removable_volume("USB", usb.clone(), 16, 10)],
            open_watchers: Arc::clone(&open_watchers),
            ..Default::default()
        });
        let state = cx.new(|cx| {
            let mut state = AppState::new(Location::Local(elsewhere.clone()));
            let (open, usb) = (Arc::clone(&open_watchers), usb.clone());
            state.set_watcher_factory_for_test(Arc::new(move |path, _, _| {
                if !path.starts_with(&usb) {
                    return Some(Box::new(()));
                }
                open.fetch_add(1, Ordering::SeqCst);
                let watcher = SlowWatcher(Arc::clone(&open), release);
                let _ = starting.send(());
                if case == "starting" {
                    std::thread::sleep(Duration::from_millis(100));
                }
                Some(Box::new(watcher))
            }));
            if case == "stuck" {
                state.set_watcher_release_timeout_for_test(Duration::from_millis(50));
            }
            state.attach(cx);
            state.navigate_to(Location::Local(folder.clone()));
            state
        });
        let sidebar =
            cx.new(|cx| SidebarView::with_drive_backend(state.clone(), backend.clone(), cx));
        cx.run_until_parked();
        started
            .recv_timeout(Duration::from_secs(10))
            .expect("the drive was never watched");
        if case == "left" {
            state.update(cx, |state, _| state.navigate_to(elsewhere.clone().into()));
            cx.run_until_parked();
        }

        sidebar.update(cx, |sidebar, cx| {
            sidebar.eject_drive(usb.clone(), "USB".into(), cx)
        });
        cx.run_until_parked();

        state.read_with(cx, |state, _| {
            let status = state.status_message.as_deref().unwrap_or("");
            assert_eq!(
                state.status_is_completion,
                case != "stuck",
                "{case}: {status}"
            );
            assert_eq!(status.contains("busy"), case == "stuck", "{case}: {status}");
        });
        assert_eq!(backend.state.lock().unwrap().ejected_paths, [usb]);
    }
}

#[gpui::test]
fn ejecting_busy_drive_keeps_drive_listed_and_shows_busy_reason(cx: &mut TestAppContext) {
    let temp = TempDir::new("busy_eject");
    let usb_mount = temp.path().join("backup_disk");
    std::fs::create_dir_all(&usb_mount).unwrap();

    let busy_reason = "target is busy: open handle on archive.tar";
    let backend = MockDriveBackend::new(MockDriveState {
        mounted: vec![removable_volume("BACKUP_DISK", usb_mount.clone(), 128, 64)],
        unmounted: Ok(Vec::new()),
        eject_result: Some(Err(DriveError::Busy(busy_reason.into()))),
        remove_on_eject: true,
        ..Default::default()
    });

    let state_holder: Arc<Mutex<Option<gpui::Entity<AppState>>>> = Arc::new(Mutex::new(None));
    let state_holder_clone = Arc::clone(&state_holder);
    let backend_clone = Arc::clone(&backend);

    let (sidebar, cx) = cx.add_window_view(|_, cx| {
        let mut settings = Settings::default();
        settings.places = Some(vec![PlaceEntry::Trash]);
        let state = cx.new(|cx| {
            let mut s = AppState::new(Location::Local(std::env::temp_dir()));
            s.settings = settings;
            s.attach(cx);
            s
        });
        *state_holder_clone.lock().unwrap() = Some(state.clone());
        SidebarView::with_drive_backend(state, backend_clone, cx)
    });
    cx.simulate_resize(size(px(1200.), px(720.)));
    cx.run_until_parked();

    let state = state_holder.lock().unwrap().clone().unwrap();
    let eject_bounds = cx
        .debug_bounds("drive-eject-0")
        .expect("eject button bounds for busy drive");

    cx.simulate_mouse_down(eject_bounds.center(), MouseButton::Left, Default::default());
    cx.run_until_parked();

    sidebar.read_with(cx, |sidebar, _| {
        assert_eq!(sidebar.volumes.len(), 1, "busy drive must remain listed");
        assert_eq!(sidebar.volumes[0].name, "BACKUP_DISK");
        assert!(sidebar.volumes[0].is_busy);
        assert_eq!(sidebar.volumes[0].busy_reason.as_deref(), Some(busy_reason));
    });
    state.read_with(cx, |state, _| {
        assert!(!state.status_is_completion);
        let msg = state.status_message.as_deref().unwrap_or("");
        assert!(
            msg.contains(busy_reason),
            "status bar must include busy reason: {msg}"
        );
    });
}

#[gpui::test]
fn mounting_unmounted_drive_refreshes_free_space_and_navigates_to_contents(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new("mount_drive");
    let usb_mount = temp.path().join("mounted_usb");
    std::fs::create_dir_all(usb_mount.join("photos")).unwrap();
    std::fs::write(usb_mount.join("readme.txt"), "hello usb").unwrap();

    let unmounted = unmounted_usb(
        "/org/freedesktop/UDisks2/block_devices/sdb1",
        "TRAVEL_USB",
        "/dev/sdb1",
        32,
    );
    let mounted_vol = removable_volume("TRAVEL_USB", usb_mount.clone(), 32, 20);

    let backend = MockDriveBackend::new(MockDriveState {
        mounted: Vec::new(),
        unmounted: Ok(vec![unmounted.clone()]),
        mount_result: Some(Ok(usb_mount.clone())),
        mounted_volume_on_mount: Some(mounted_vol),
        ..Default::default()
    });

    let state_holder: Arc<Mutex<Option<gpui::Entity<AppState>>>> = Arc::new(Mutex::new(None));
    let state_holder_clone = Arc::clone(&state_holder);
    let backend_clone = Arc::clone(&backend);

    let (sidebar, cx) = cx.add_window_view(|_, cx| {
        let mut settings = Settings::default();
        settings.places = Some(vec![PlaceEntry::Trash]);
        let state = cx.new(|cx| {
            let mut s = AppState::new(Location::Local(std::env::temp_dir()));
            s.settings = settings;
            s.attach(cx);
            s
        });
        *state_holder_clone.lock().unwrap() = Some(state.clone());
        SidebarView::with_drive_backend(state, backend_clone, cx)
    });
    cx.simulate_resize(size(px(1200.), px(720.)));
    cx.run_until_parked();

    let state = state_holder.lock().unwrap().clone().unwrap();
    let mount_bounds = cx
        .debug_bounds("drive-mount-0")
        .expect("mount button bounds for unmounted drive");

    cx.simulate_mouse_down(mount_bounds.center(), MouseButton::Left, Default::default());
    cx.run_until_parked();

    assert_eq!(
        backend.state.lock().unwrap().mounted_ids,
        vec![unmounted.id]
    );
    sidebar.read_with(cx, |sidebar, _| {
        assert!(sidebar.unmounted_drives.is_empty());
        assert_eq!(sidebar.volumes.len(), 1);
        assert_eq!(sidebar.volumes[0].name, "TRAVEL_USB");
        assert_eq!(
            sidebar.volumes[0].capacity_summary(),
            "20 GB livres de 32 GB"
        );
    });
    state.read_with(cx, |state, _| {
        assert_eq!(state.current_location, Location::Local(usb_mount.clone()));
        let names: Vec<String> = state.entries.iter().map(|e| e.display_name()).collect();
        assert!(names.contains(&"photos".to_string()), "entries: {names:?}");
        assert!(
            names.contains(&"readme.txt".to_string()),
            "entries: {names:?}"
        );
    });
}

#[gpui::test]
fn mounting_drive_error_keeps_unmounted_drive_and_reports_status(cx: &mut TestAppContext) {
    let unmounted = unmounted_usb(
        "/org/freedesktop/UDisks2/block_devices/sdc1",
        "LOCKED_USB",
        "/dev/sdc1",
        16,
    );
    let backend = MockDriveBackend::new(MockDriveState {
        mounted: Vec::new(),
        unmounted: Ok(vec![unmounted.clone()]),
        mount_result: Some(Err(DriveError::PermissionDenied(
            "Polkit authorization dismissed".into(),
        ))),
        ..Default::default()
    });

    let state = cx.new(|cx| {
        let mut s = AppState::new(Location::Local(std::env::temp_dir()));
        s.attach(cx);
        s
    });
    let sidebar = cx.new(|cx| SidebarView::with_drive_backend(state.clone(), backend, cx));
    cx.run_until_parked();

    sidebar.update(cx, |sidebar, cx| {
        sidebar.mount_drive(unmounted, cx);
    });
    cx.run_until_parked();

    sidebar.read_with(cx, |sidebar, _| {
        assert!(sidebar.volumes.is_empty());
        assert_eq!(sidebar.unmounted_drives.len(), 1);
    });
    state.read_with(cx, |state, _| {
        let msg = state.status_message.as_deref().unwrap_or("");
        assert!(
            msg.contains("Polkit authorization dismissed"),
            "status: {msg}"
        );
    });
}

/// Without `attach` the folder is read at once, and no finished read tells the header about it.
#[gpui::test]
fn the_header_shows_the_folder_of_a_drive_just_mounted(cx: &mut TestAppContext) {
    let temp = TempDir::new("mount_header");
    let usb = temp.path().join("usb");
    std::fs::create_dir_all(&usb).unwrap();
    let drive = unmounted_usb("sdb1", "USB", "/dev/sdb1", 32);
    let backend = MockDriveBackend::new(MockDriveState {
        unmounted: Ok(vec![drive.clone()]),
        mount_result: Some(Ok(usb.clone())),
        ..Default::default()
    });
    let (main, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|_| AppState::new(Location::Local(temp.path().to_path_buf())));
        let mut main = MainView::new(state.clone(), window, cx);
        main.sidebar = cx.new(|cx| SidebarView::with_drive_backend(state, backend, cx));
        main
    });
    cx.simulate_resize(size(px(1200.), px(720.)));
    cx.run_until_parked();
    let header_draws = |cx: &mut VisualTestContext| {
        main.read_with(cx, |main, cx| main.header.read(cx).render_count)
    };
    let before = header_draws(cx);

    let sidebar = main.read_with(cx, |main, _| main.sidebar.clone());
    sidebar.update(cx, |sidebar, cx| sidebar.mount_drive(drive, cx));
    cx.run_until_parked();
    main.read_with(cx, |main, cx| {
        assert_eq!(
            main.app_state.read(cx).current_location,
            Location::Local(usb)
        );
    });
    assert!(header_draws(cx) > before, "the header shows the old folder");
}

/// The window with only drives in the sidebar, which has the given width.
fn window_with_drives(
    cx: &mut TestAppContext,
    sidebar: SidebarWidth,
    location: PathBuf,
    mounted: Vec<Volume>,
) -> (Entity<MainView>, &mut VisualTestContext) {
    let backend = MockDriveBackend::new(MockDriveState {
        eject_result: Some(Err(DriveError::Busy("target is busy".into()))),
        mounted,
        ..Default::default()
    });
    let (main, cx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            let mut s = AppState::new(Location::Local(location));
            s.settings.places = Some(vec![PlaceEntry::Trash]);
            s.panels.sidebar = sidebar;
            s.attach(cx);
            s.reload_entries();
            s
        });
        let mut main = MainView::new(state.clone(), window, cx);
        main.sidebar = cx.new(|cx| SidebarView::with_drive_backend(state, backend, cx));
        main
    });
    cx.simulate_resize(size(px(1200.), px(720.)));
    cx.run_until_parked();
    (main, cx)
}

fn fixed_volume(name: &str, total_gb: u64, free_gb: u64) -> Volume {
    Volume {
        is_removable: false,
        ..removable_volume(name, PathBuf::from("/media").join(name), total_gb, free_gb)
    }
}

fn bounds(cx: &mut VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is not drawn"))
}

#[gpui::test]
fn a_mounted_drive_draws_the_part_in_use_and_a_drive_without_capacity_draws_no_bar(
    cx: &mut TestAppContext,
) {
    let (main, cx) = window_with_drives(
        cx,
        SidebarWidth::Expanded(SIDEBAR_DEFAULT),
        std::env::temp_dir(),
        vec![fixed_volume("Data", 64, 48), fixed_volume("Empty", 0, 0)],
    );

    let track = bounds(cx, "drive-usage-track-0");
    let fill = bounds(cx, "drive-usage-fill-0");
    let quarter = track.size.width * 0.25;
    assert!(
        (fill.size.width - quarter).abs() <= px(0.5),
        "{fill:?} in {track:?}"
    );
    assert_eq!(fill.origin, track.origin);
    assert_eq!(track.size.height, px(3.));
    assert_eq!(track.left(), bounds(cx, "drive-name-0").left());

    assert_eq!(cx.debug_bounds("drive-usage-track-1"), None);
    assert_eq!(cx.debug_bounds("drive-free-1"), None);
    assert_eq!(bounds(cx, "drive-row-1").size.height, SIDEBAR_ROW);
    assert_eq!(
        bounds(cx, "drive-row-0").size.height,
        SIDEBAR_ROW + px(5.),
        "the row grows by the bar and the gap above it"
    );

    main.update(cx, |main, cx| {
        main.sidebar.update(cx, |sidebar, cx| {
            let mut unmounted = sidebar.volumes[0].clone();
            unmounted.is_mounted = false;
            sidebar.volumes.push(unmounted);
            cx.notify();
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("drive-row-2").is_some());
    assert_eq!(cx.debug_bounds("drive-usage-track-2"), None);
    assert_eq!(cx.debug_bounds("drive-free-2"), None);
}

#[gpui::test]
fn the_compact_sidebar_draws_no_bar(cx: &mut TestAppContext) {
    let (main, cx) = window_with_drives(
        cx,
        SidebarWidth::Compact,
        std::env::temp_dir(),
        vec![fixed_volume("Data", 64, 48)],
    );
    main.read_with(cx, |main, cx| {
        assert_eq!(main.sidebar.read(cx).volumes.len(), 1);
    });
    assert_eq!(cx.debug_bounds("drive-usage-track-0"), None);
}

#[test]
fn the_part_in_use_goes_from_empty_to_full() {
    let used = |available| {
        SidebarVolume::new("id", "Data", PathBuf::from("/"), 1000, available, false).used_ratio()
    };
    assert_eq!(used(1000), Some(0.));
    assert_eq!(used(2000), Some(0.), "more free space than capacity");
    assert_eq!(used(0), Some(1.));
}

#[test]
fn the_tooltip_gives_the_full_name_the_place_and_the_capacity() {
    let mut drive = SidebarVolume::from(removable_volume(
        "Photos",
        PathBuf::from("/media/usb"),
        128,
        64,
    ));
    assert_eq!(
        drive.tooltip(),
        "Photos (/media/usb) — 64 GB livres de 128 GB"
    );
    drive.is_mounted = false;
    assert_eq!(drive.tooltip(), "Photos (não montado)");
}

#[test]
fn the_bar_turns_to_danger_only_above_90_percent_in_use() {
    let used = |total: u64, available: u64| {
        SidebarVolume::new("id", "Data", PathBuf::from("/"), total, available, false)
            .used_ratio()
            .unwrap()
    };
    for theme in [Theme::light(), Theme::dark()] {
        assert_eq!(
            usage_bar_color(used(1000, 91), false, &theme),
            theme.danger,
            "90.9 % is above 90 %"
        );
        assert_eq!(usage_bar_color(used(1000, 99), false, &theme), theme.danger);
        assert_eq!(
            usage_bar_color(used(1000, 100), false, &theme),
            theme.text_muted
        );
        assert_eq!(usage_bar_color(used(1000, 100), true, &theme), theme.text);
        assert_eq!(usage_bar_color(used(1000, 91), true, &theme), theme.danger);
    }
}

#[gpui::test]
fn the_name_shrinks_to_a_readable_part_before_the_free_space_is_dropped(cx: &mut TestAppContext) {
    const READABLE: Pixels = px(56.);
    const GAP: Pixels = px(8.);
    let (main, cx) = window_with_drives(
        cx,
        SidebarWidth::Expanded(SIDEBAR_DEFAULT),
        std::env::temp_dir(),
        vec![
            fixed_volume("File System of the family photos", 512, 107),
            fixed_volume("KINGSTON", 512, 107),
            fixed_volume("backup", 512, 107),
            fixed_volume("SAMSUNG", 512, 107),
        ],
    );
    let set_width = |cx: &mut VisualTestContext, width: Pixels| {
        main.update(cx, |main, cx| {
            main.app_state.update(cx, |state, cx| {
                state.panels.sidebar = SidebarWidth::Expanded(width);
                cx.notify();
            });
        });
        cx.run_until_parked();
    };
    let around_the_line = SIDEBAR_DEFAULT - bounds(cx, "drive-usage-track-0").size.width;
    let tightest = around_the_line + READABLE + GAP + bounds(cx, "drive-free-0").size.width;

    for (width, name_width) in [
        (tightest, READABLE),
        (tightest + px(20.), READABLE + px(20.)),
    ] {
        set_width(cx, width);
        let (name, free) = (bounds(cx, "drive-name-0"), bounds(cx, "drive-free-0"));
        assert_eq!(name.size.width, name_width, "at {width:?}");
        assert_eq!(free.top(), name.top(), "at {width:?}");
        assert_eq!(free.left(), name.right() + GAP, "at {width:?}");
        assert_eq!(free.right(), bounds(cx, "drive-usage-track-0").right());
        let (name, free) = (bounds(cx, "drive-name-1"), bounds(cx, "drive-free-1"));
        assert_eq!(free.top(), name.top(), "KINGSTON at {width:?}");
    }

    for width in [tightest - px(1.), SIDEBAR_MIN] {
        set_width(cx, width);
        let name = bounds(cx, "drive-name-0");
        assert!(
            bounds(cx, "drive-free-0").top() >= name.bottom(),
            "the free space leaves the line whole at {width:?}"
        );
        assert_eq!(
            name.size.width,
            bounds(cx, "drive-usage-track-0").size.width,
            "the name takes the whole line at {width:?}"
        );
    }

    set_width(cx, tightest - px(1.));
    assert_eq!(
        bounds(cx, "drive-free-2").top(),
        bounds(cx, "drive-name-2").top(),
        "a name of 6 characters reserves only its own width"
    );
    assert!(
        bounds(cx, "drive-free-3").top() >= bounds(cx, "drive-name-3").bottom(),
        "a name of 7 characters reserves the readable part"
    );
}

fn assert_the_free_space_is_beside_the_name(cx: &mut VisualTestContext) {
    let (name, free) = (bounds(cx, "drive-name-0"), bounds(cx, "drive-free-0"));
    assert_eq!(free.top(), name.top(), "{free:?} is not beside {name:?}");
    assert!(name.right() <= free.left());
}

#[gpui::test]
fn a_short_name_keeps_the_free_space_beside_the_eject_button(cx: &mut TestAppContext) {
    let usb = removable_volume("USB", PathBuf::from("/media/usb"), 64, 16);
    let width = SidebarWidth::Expanded(SIDEBAR_DEFAULT);
    let (_main, cx) = window_with_drives(cx, width, std::env::temp_dir(), vec![usb]);
    assert_the_free_space_is_beside_the_name(cx);
    assert!(bounds(cx, "drive-free-0").right() <= bounds(cx, "drive-eject-0").left());
}

#[gpui::test]
fn a_short_name_keeps_the_free_space_in_the_narrowest_sidebar(cx: &mut TestAppContext) {
    let width = SidebarWidth::Expanded(SIDEBAR_MIN);
    let drive = fixed_volume("w", 64, 16);
    let (_main, cx) = window_with_drives(cx, width, std::env::temp_dir(), vec![drive]);
    assert_the_free_space_is_beside_the_name(cx);
}

#[gpui::test]
fn a_busy_drive_says_so_in_the_row_and_gives_the_reason_in_the_tooltip(cx: &mut TestAppContext) {
    let (main, cx) = window_with_drives(
        cx,
        SidebarWidth::Expanded(SIDEBAR_MIN),
        std::env::temp_dir(),
        vec![removable_volume(
            "BACKUP_DISK",
            PathBuf::from("/media/backup"),
            128,
            64,
        )],
    );
    assert_eq!(cx.debug_bounds("drive-busy-0"), None);

    eject_fails_as_busy(&main, cx);

    let name = bounds(cx, "drive-name-0");
    let busy = bounds(cx, "drive-busy-0");
    assert_eq!(busy.top(), name.top());
    assert!(name.size.width >= px(24.), "{name:?}");
    assert!(name.right() <= busy.left());
    assert!(busy.right() <= bounds(cx, "drive-eject-0").left());

    // gpui keeps the bounds of elements that are gone, so the rest is read from a row that was
    // busy since its first frame.
    main.update(cx, |main, cx| {
        main.sidebar.update(cx, |sidebar, cx| {
            let busy = sidebar.volumes[0].clone();
            assert_eq!(
                busy.tooltip(),
                "BACKUP_DISK (/media/backup) — 64 GB livres de 128 GB (target is busy)"
            );
            sidebar.volumes.push(busy);
            cx.notify();
        });
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("drive-busy-1").is_some());
    assert!(cx.debug_bounds("drive-usage-track-1").is_some());
    assert_eq!(cx.debug_bounds("drive-free-1"), None);
}

fn eject_fails_as_busy(main: &Entity<MainView>, cx: &mut VisualTestContext) {
    let eject = bounds(cx, "drive-eject-0").center();
    cx.simulate_click(eject, Modifiers::none());
    cx.run_until_parked();
    assert!(shown_as_busy(main, cx));
}

fn shown_as_busy(main: &Entity<MainView>, cx: &mut VisualTestContext) -> bool {
    main.read_with(cx, |main, cx| main.sidebar.read(cx).volumes[0].is_busy)
}

#[gpui::test]
fn the_busy_mark_goes_away_by_itself_after_30_seconds(cx: &mut TestAppContext) {
    let usb = removable_volume("USB", PathBuf::from("/media/usb"), 16, 8);
    let (main, cx) = window_with_drives(
        cx,
        SidebarWidth::Expanded(SIDEBAR_DEFAULT),
        std::env::temp_dir(),
        vec![usb],
    );
    eject_fails_as_busy(&main, cx);

    for _ in 0..9 {
        cx.executor().advance_clock(Duration::from_secs(3));
        cx.run_until_parked();
    }
    assert!(shown_as_busy(&main, cx), "27 s after the eject");
    for _ in 0..2 {
        cx.executor().advance_clock(Duration::from_secs(3));
        cx.run_until_parked();
    }
    assert!(!shown_as_busy(&main, cx), "33 s after the eject");
}

#[gpui::test]
fn updating_the_drives_by_hand_clears_the_busy_mark(cx: &mut TestAppContext) {
    let usb = removable_volume("USB", PathBuf::from("/media/usb"), 16, 8);
    let (main, cx) = window_with_drives(
        cx,
        SidebarWidth::Expanded(SIDEBAR_DEFAULT),
        std::env::temp_dir(),
        vec![usb],
    );
    eject_fails_as_busy(&main, cx);

    let refresh = bounds(cx, "sidebar-refresh-drives").center();
    cx.simulate_click(refresh, Modifiers::none());
    cx.run_until_parked();
    assert!(!shown_as_busy(&main, cx));
}

#[gpui::test]
fn a_file_dropped_on_the_usage_bar_lands_on_the_drive(cx: &mut TestAppContext) {
    let temp = TempDir::new("drop_on_bar");
    let (source, usb) = (temp.path().join("source"), temp.path().join("usb"));
    std::fs::create_dir_all(&source).unwrap();
    std::fs::create_dir_all(&usb).unwrap();
    let file = source.join("a.txt");
    std::fs::write(&file, "one").unwrap();
    let (main, cx) = window_with_drives(
        cx,
        SidebarWidth::Expanded(SIDEBAR_DEFAULT),
        source,
        vec![removable_volume("USB", usb.clone(), 16, 8)],
    );

    let drops = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&drops);
    let _subscription = cx.update(|_, cx| {
        let sidebar = main.read(cx).sidebar.clone();
        cx.subscribe(&sidebar, move |_, event, _| {
            if let SidebarViewEvent::DropTransfer {
                sources, dest_dir, ..
            } = event
            {
                seen.lock()
                    .unwrap()
                    .push((sources.clone(), dest_dir.clone()));
            }
        })
    });

    let from = main.read_with(cx, |main, cx| {
        let list = main.list.read(cx);
        let rows = list.scroll_handle.0.borrow().base_handle.bounds();
        rows.origin + point(px(80.), list.row_height / 2.)
    });
    let to = bounds(cx, "drive-usage-track-0").center();
    let left = MouseButton::Left;
    cx.simulate_mouse_move(from, None, Modifiers::none());
    cx.simulate_mouse_down(from, left, Modifiers::none());
    cx.simulate_mouse_move(from + point(px(8.), px(0.)), left, Modifiers::none());
    cx.simulate_mouse_move(to, left, Modifiers::none());
    cx.simulate_mouse_up(to, left, Modifiers::none());
    cx.run_until_parked();

    assert_eq!(
        *drops.lock().unwrap(),
        vec![(vec![Location::Local(file)], Location::Local(usb))]
    );
}

#[gpui::test]
fn a_removed_place_is_shown_as_missing(cx: &mut TestAppContext) {
    let temp = TempDir::new("missing_place");
    let folder = temp.path().join("bookmark");
    std::fs::create_dir_all(&folder).unwrap();
    let place = folder.clone();
    let (sidebar, cx) = cx.add_window_view(|_, cx| {
        let state = cx.new(|_| {
            let mut state = AppState::new(Location::Local(std::env::temp_dir()));
            state.settings.places = Some(vec![PlaceEntry::folder("Trabalho", place)]);
            state
        });
        SidebarView::with_drive_backend(state, MockDriveBackend::new(MockDriveState::default()), cx)
    });
    let missing = |cx: &mut VisualTestContext| {
        cx.executor().advance_clock(Duration::from_secs(3));
        cx.run_until_parked();
        sidebar.read_with(cx, |sidebar, _| {
            sidebar.is_place_missing(&sidebar.places[0])
        })
    };
    assert!(!missing(cx));

    std::fs::remove_dir(&folder).unwrap();
    assert!(missing(cx));

    std::fs::create_dir_all(folder.join(".git")).unwrap();
    assert!(!missing(cx));
    sidebar.read_with(cx, |sidebar, _| {
        assert_eq!(sidebar.places[0].icon, IconName::FolderProjects);
    });
}
