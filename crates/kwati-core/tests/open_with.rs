use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use kwati_core::{
    add_association, all_applications, applications_for, applications_for_mime,
    clear_default_application, create_custom_desktop_entry, detect_mime_for_path, executable_kind,
    is_likely_hidden_handler, launch_executable, list_default_associations, open_with,
    open_with_executable, remove_association, resolve_desktop_entry_by_id, resolve_mime_info,
    set_default_application, set_executable_bit, which_in_path, AppInfo, AppMatchKind,
    ExecutableKind,
};

struct TestDir {
    path: PathBuf,
}

impl TestDir {
    fn new(name: &str) -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "kwati_test_open_with_{}_{}_{}",
            name,
            std::process::id(),
            id
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("failed to create test dir");
        Self { path }
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[cfg(target_os = "linux")]
static ENV_LOCK: Mutex<()> = Mutex::new(());

#[cfg(target_os = "linux")]
struct EnvGuard {
    saved: Vec<(&'static str, Option<OsString>)>,
}

#[cfg(target_os = "linux")]
impl EnvGuard {
    fn set(vars: &[(&'static str, &Path)]) -> Self {
        let mut saved = Vec::with_capacity(vars.len() + 1);
        for &(key, val) in vars {
            saved.push((key, std::env::var_os(key)));
            std::env::set_var(key, val);
        }
        saved.push((
            "XDG_CURRENT_DESKTOP",
            std::env::var_os("XDG_CURRENT_DESKTOP"),
        ));
        std::env::set_var("XDG_CURRENT_DESKTOP", "");
        Self { saved }
    }

    fn set_str(&mut self, key: &'static str, val: &str) {
        self.saved.push((key, std::env::var_os(key)));
        std::env::set_var(key, val);
    }
}

#[cfg(target_os = "linux")]
impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (key, prev) in self.saved.drain(..).rev() {
            match prev {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(path, content).expect("write test file");
}

#[cfg(all(test, target_os = "linux"))]
fn write_executable_script(path: &Path, marker: &Path) {
    use std::os::unix::fs::PermissionsExt;

    let script = format!("#!/bin/sh\nprintf '%s' \"$1\" > '{}'\n", marker.display());
    write_file(path, &script);
    let mut perms = fs::metadata(path).expect("script metadata").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).expect("chmod script");
}

#[cfg(target_os = "linux")]
fn wait_for_marker(marker: &Path) -> String {
    for _ in 0..200 {
        if let Ok(contents) = fs::read_to_string(marker) {
            if !contents.is_empty() {
                return contents;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("timed out waiting for marker file {}", marker.display());
}

#[test]
#[cfg(target_os = "linux")]
fn open_with_lists_default() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = TestDir::new("lists_default");
    let data_home = root.path.join("data");
    let config_home = root.path.join("config");
    let sys_data = root.path.join("sys_data");
    let sys_config = root.path.join("sys_config");
    let _env = EnvGuard::set(&[
        ("XDG_DATA_HOME", &data_home),
        ("XDG_CONFIG_HOME", &config_home),
        ("XDG_DATA_DIRS", &sys_data),
        ("XDG_CONFIG_DIRS", &sys_config),
    ]);

    write_file(
        &data_home.join("mime/globs2"),
        "50:application/x-kwatitest:*.kwatitest\n",
    );
    write_file(
        &data_home.join("applications/alpha.desktop"),
        "[Desktop Entry]\nType=Application\nName=Alpha Viewer\nExec=/bin/true %f\nIcon=alpha\nMimeType=application/x-kwatitest;\n",
    );
    write_file(
        &data_home.join("applications/zulu-default.desktop"),
        "[Desktop Entry]\nType=Application\nName=Zulu Default\nExec=/bin/true %f\nIcon=zulu\nMimeType=application/x-kwatitest;\n",
    );
    write_file(
        &config_home.join("mimeapps.list"),
        "[Default Applications]\napplication/x-kwatitest=zulu-default.desktop;\n",
    );

    let target = root.path.join("sample.kwatitest");
    write_file(&target, "hello");

    let apps = applications_for(&target);
    assert_eq!(apps.len(), 2, "expected 2 apps, got {apps:?}");
    assert_eq!(apps[0].id, "zulu-default.desktop");
    assert_eq!(apps[0].name, "Zulu Default");
    assert!(apps[0].is_default);
    assert_eq!(apps[0].icon.as_deref(), Some("zulu"));

    assert_eq!(apps[1].id, "alpha.desktop");
    assert!(!apps[1].is_default);
}

#[test]
#[cfg(windows)]
fn windows_default_handler_is_first_and_unique() {
    for name in ["sample.txt", "sample.png"] {
        let apps = applications_for(Path::new(name));
        let defaults = apps.iter().filter(|app| app.is_default).count();

        assert!(defaults <= 1, "{name}: {apps:#?}");
        assert!(
            defaults == 0 || apps[0].is_default,
            "{name}: the default must come first: {apps:#?}"
        );
        assert!(
            defaults == 1 || name != "sample.txt",
            "{name}: Windows always has a default for text files: {apps:#?}"
        );
    }
}

#[test]
fn open_with_missing_app() {
    let root = TestDir::new("missing_app");
    let target = root.path.join("sample.txt");
    fs::write(&target, "hello").expect("write target");

    let missing = AppInfo {
        id: "nonexistent.desktop".to_string(),
        name: "Nonexistent App".to_string(),
        executable: root
            .path
            .join("definitely-does-not-exist-kwati-bin")
            .display()
            .to_string(),
        icon: None,
        is_default: false,
        no_display: false,
        terminal: false,
        generic_name: None,
        comment: None,
        match_kind: AppMatchKind::Other,
    };

    let err = open_with(&missing, &[target.as_path()]).expect_err("missing app must fail");
    assert_eq!(err.kind(), ErrorKind::NotFound);

    let empty_exec = AppInfo {
        executable: "   ".to_string(),
        ..missing
    };
    let err = open_with(&empty_exec, &[target.as_path()]).expect_err("empty exec must fail");
    assert_eq!(err.kind(), ErrorKind::NotFound);
}

#[test]
#[cfg(target_os = "linux")]
fn open_with_launches_non_default_script_with_target_path() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = TestDir::new("launch_non_default");
    let data_home = root.path.join("data");
    let config_home = root.path.join("config");
    let sys_data = root.path.join("sys_data");
    let sys_config = root.path.join("sys_config");
    let _env = EnvGuard::set(&[
        ("XDG_DATA_HOME", &data_home),
        ("XDG_CONFIG_HOME", &config_home),
        ("XDG_DATA_DIRS", &sys_data),
        ("XDG_CONFIG_DIRS", &sys_config),
    ]);

    let default_marker = root.path.join("default_marker.txt");
    let secondary_marker = root.path.join("secondary_marker.txt");
    let default_script = root.path.join("default_runner.sh");
    let secondary_script = root.path.join("secondary_runner.sh");
    write_executable_script(&default_script, &default_marker);
    write_executable_script(&secondary_script, &secondary_marker);

    write_file(
        &data_home.join("mime/globs2"),
        "50:application/x-kwatilaunch:*.kwatilaunch\n",
    );
    write_file(
        &data_home.join("applications/def.desktop"),
        &format!(
            "[Desktop Entry]\nType=Application\nName=Default Runner\nExec={} %f\nMimeType=application/x-kwatilaunch;\n",
            default_script.display()
        ),
    );
    write_file(
        &data_home.join("applications/alt.desktop"),
        &format!(
            "[Desktop Entry]\nType=Application\nName=Alt Runner\nExec={} %f\nMimeType=application/x-kwatilaunch;\n",
            secondary_script.display()
        ),
    );
    write_file(
        &config_home.join("mimeapps.list"),
        "[Default Applications]\napplication/x-kwatilaunch=def.desktop;\n",
    );

    let target = root.path.join("document.kwatilaunch");
    write_file(&target, "payload");

    let apps = applications_for(&target);
    let alt = apps
        .iter()
        .find(|a| a.id == "alt.desktop")
        .expect("alt.desktop should be listed");
    assert!(!alt.is_default);

    open_with(alt, &[target.as_path()]).expect("launch alt.desktop");
    let recorded = wait_for_marker(&secondary_marker);
    assert_eq!(recorded, target.display().to_string());
    assert!(
        !default_marker.exists(),
        "default app must not be invoked when launching non-default app"
    );
}

#[test]
#[cfg(target_os = "linux")]
fn open_with_respects_nodisplay_hidden_tryexec_and_removed_associations() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = TestDir::new("xdg_filters");
    let data_home = root.path.join("data");
    let config_home = root.path.join("config");
    let sys_data = root.path.join("sys_data");
    let sys_config = root.path.join("sys_config");
    let _env = EnvGuard::set(&[
        ("XDG_DATA_HOME", &data_home),
        ("XDG_CONFIG_HOME", &config_home),
        ("XDG_DATA_DIRS", &sys_data),
        ("XDG_CONFIG_DIRS", &sys_config),
    ]);

    write_file(
        &data_home.join("mime/globs2"),
        "50:application/x-kwatifilter-alias:*.kwatifilter\n",
    );
    write_file(
        &data_home.join("mime/aliases"),
        "application/x-kwatifilter-alias application/x-kwatifilter\n",
    );

    // NoDisplay=true stays in the list with no_display == true.
    write_file(
        &data_home.join("applications/nodisp.desktop"),
        "[Desktop Entry]\nType=Application\nName=NoDisplay App\nExec=/bin/true %f\nNoDisplay=true\nTerminal=true\nMimeType=application/x-kwatifilter;\n",
    );
    // Hidden=true in XDG_DATA_HOME shadows the same ID in XDG_DATA_DIRS.
    write_file(
        &data_home.join("applications/masked.desktop"),
        "[Desktop Entry]\nHidden=true\n",
    );
    write_file(
        &sys_data.join("applications/masked.desktop"),
        "[Desktop Entry]\nType=Application\nName=Masked App\nExec=/bin/true %f\nMimeType=application/x-kwatifilter;\n",
    );
    // Missing TryExec excludes the entry.
    write_file(
        &data_home.join("applications/missing-tryexec.desktop"),
        "[Desktop Entry]\nType=Application\nName=Missing TryExec\nExec=/bin/true %f\nTryExec=/nonexistent/kwati/binary\nMimeType=application/x-kwatifilter;\n",
    );
    // Removed association is excluded even when listed in mimeinfo.cache and MimeType=.
    write_file(
        &data_home.join("applications/removed.desktop"),
        "[Desktop Entry]\nType=Application\nName=Removed App\nExec=/bin/true %f\nMimeType=application/x-kwatifilter;\n",
    );
    write_file(
        &data_home.join("applications/mimeinfo.cache"),
        "[MIME Cache]\napplication/x-kwatifilter=removed.desktop;nodisp.desktop;\n",
    );
    write_file(
        &config_home.join("mimeapps.list"),
        "[Removed Associations]\napplication/x-kwatifilter=removed.desktop;\n",
    );

    let target = root.path.join("item.kwatifilter");
    write_file(&target, "data");

    let apps = applications_for(&target);
    assert_eq!(apps.len(), 1, "expected only nodisp.desktop, got {apps:?}");
    assert_eq!(apps[0].id, "nodisp.desktop");
    assert!(apps[0].no_display);
    assert!(apps[0].terminal);
    assert!(!apps[0].is_default);
}

#[test]
fn open_with_executable_validates_and_launches() {
    let root = TestDir::new("custom_exec");
    let target = root.path.join("file.txt");
    fs::write(&target, "hello").expect("write target");

    let missing_err = open_with_executable(
        &root.path.join("missing-binary-kwati").display().to_string(),
        &[target.as_path()],
    )
    .expect_err("missing custom executable must fail");
    assert_eq!(missing_err.kind(), ErrorKind::NotFound);

    let empty_err =
        open_with_executable("   ", &[target.as_path()]).expect_err("empty executable must fail");
    assert_eq!(empty_err.kind(), ErrorKind::InvalidInput);

    assert!(!which_in_path("definitely-missing-kwati-binary-xyz"));

    #[cfg(target_os = "linux")]
    {
        let marker = root.path.join("custom_marker.txt");
        let script = root.path.join("custom runner.sh");
        write_executable_script(&script, &marker);

        open_with_executable(&script.display().to_string(), &[target.as_path()])
            .expect("launch custom executable with space in path");
        let recorded = wait_for_marker(&marker);
        assert_eq!(recorded, target.display().to_string());
    }
}

#[test]
#[cfg(target_os = "linux")]
fn applications_for_handles_directory_as_inode_directory_and_empty_for_unknown() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = TestDir::new("empty_cases");
    let data_home = root.path.join("data");
    let config_home = root.path.join("config");
    let sys_data = root.path.join("sys_data");
    let sys_config = root.path.join("sys_config");
    let _env = EnvGuard::set(&[
        ("XDG_DATA_HOME", &data_home),
        ("XDG_CONFIG_HOME", &config_home),
        ("XDG_DATA_DIRS", &sys_data),
        ("XDG_CONFIG_DIRS", &sys_config),
    ]);

    assert_eq!(
        detect_mime_for_path(&root.path).as_deref(),
        Some("inode/directory")
    );
    assert!(applications_for(&root.path).is_empty());

    write_file(
        &data_home.join("applications/dir-opener.desktop"),
        "[Desktop Entry]\nType=Application\nName=Dir Opener\nExec=/bin/true %f\nMimeType=inode/directory;\n",
    );
    write_file(
        &config_home.join("mimeapps.list"),
        "[Default Applications]\ninode/directory=dir-opener.desktop;\n",
    );
    let dir_apps = applications_for(&root.path);
    assert_eq!(dir_apps.len(), 1);
    assert_eq!(dir_apps[0].id, "dir-opener.desktop");
    assert!(dir_apps[0].is_default);

    let unknown = root.path.join("file.unknown_kwati_ext_999");
    write_file(&unknown, "x");
    assert!(applications_for(&unknown).is_empty());
}

#[test]
#[cfg(target_os = "linux")]
fn applications_for_uses_mimeinfo_cache_and_respects_hidden_shadowing() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = TestDir::new("mimeinfo_cache");
    let data_home = root.path.join("data");
    let config_home = root.path.join("config");
    let sys_data = root.path.join("sys_data");
    let sys_config = root.path.join("sys_config");
    let _env = EnvGuard::set(&[
        ("XDG_DATA_HOME", &data_home),
        ("XDG_CONFIG_HOME", &config_home),
        ("XDG_DATA_DIRS", &sys_data),
        ("XDG_CONFIG_DIRS", &sys_config),
    ]);

    let target = root.path.join("note.txt");
    write_file(&target, "hello");

    write_file(
        &sys_data.join("applications/mimeinfo.cache"),
        "[MIME Cache]\ntext/plain=cached-app.desktop;shadowed.desktop;missing-tryexec.desktop;\n",
    );
    write_file(
        &sys_data.join("applications/cached-app.desktop"),
        "[Desktop Entry]\nType=Application\nName=Cached App\nExec=sh %f\nMimeType=text/plain;\n",
    );
    write_file(
        &sys_data.join("applications/shadowed.desktop"),
        "[Desktop Entry]\nType=Application\nName=Shadowed App\nExec=sh %f\nMimeType=text/plain;\n",
    );
    write_file(
        &sys_data.join("applications/missing-tryexec.desktop"),
        "[Desktop Entry]\nType=Application\nName=Missing TryExec\nExec=sh %f\nTryExec=definitely-missing-kwati-tryexec-999\nMimeType=text/plain;\n",
    );
    // Higher-precedence XDG_DATA_HOME masks shadowed.desktop with Hidden=true.
    write_file(
        &data_home.join("applications/shadowed.desktop"),
        "[Desktop Entry]\nType=Application\nName=Shadowed Hidden\nHidden=true\n",
    );
    // Unrelated cached entry not listed in mimeinfo.cache for text/plain.
    write_file(
        &sys_data.join("applications/other-app.desktop"),
        "[Desktop Entry]\nType=Application\nName=Other\nExec=sh %f\nMimeType=image/png;\n",
    );

    let apps = applications_for(&target);
    assert_eq!(
        apps.len(),
        1,
        "expected only cached-app.desktop, got {apps:?}"
    );
    assert_eq!(apps[0].id, "cached-app.desktop");
}

#[cfg(target_os = "linux")]
fn write_executable_bytes(path: &Path, bytes: &[u8]) {
    use std::os::unix::fs::PermissionsExt;

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(path, bytes).expect("write bytes");
    let mut perms = fs::metadata(path).expect("metadata").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).expect("chmod");
}

#[test]
#[cfg(target_os = "linux")]
fn bidirectional_aliases_find_wine_for_exe() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = TestDir::new("wine_alias");
    let data_home = root.path.join("data");
    let config_home = root.path.join("config");
    let sys_data = root.path.join("sys_data");
    let sys_config = root.path.join("sys_config");
    let _env = EnvGuard::set(&[
        ("XDG_DATA_HOME", &data_home),
        ("XDG_CONFIG_HOME", &config_home),
        ("XDG_DATA_DIRS", &sys_data),
        ("XDG_CONFIG_DIRS", &sys_config),
    ]);

    write_file(
        &sys_data.join("mime/globs2"),
        "50:application/x-msdownload:*.exe\n",
    );
    write_file(
        &sys_data.join("mime/aliases"),
        "application/x-ms-dos-executable application/x-msdownload\n",
    );
    write_file(
        &sys_data.join("applications/wine.desktop"),
        "[Desktop Entry]\nType=Application\nName=Wine\nExec=/bin/true start /unix %f\nIcon=wine\nNoDisplay=true\nMimeType=application/x-ms-dos-executable;\n",
    );

    let exe = root.path.join("setup.exe");
    fs::write(&exe, b"MZ\x90\x00").unwrap();

    let apps = applications_for(&exe);
    assert_eq!(apps.len(), 1, "expected wine.desktop, got {apps:?}");
    assert_eq!(apps[0].id, "wine.desktop");
    assert_eq!(apps[0].match_kind, AppMatchKind::Alias);
    assert!(apps[0].no_display);
    assert!(is_likely_hidden_handler(&apps[0]));

    let info = resolve_mime_info(&exe).expect("mime info");
    assert_eq!(info.mime, "application/x-msdownload");
    assert!(info
        .aliases
        .contains(&"application/x-ms-dos-executable".to_string()));
    assert_eq!(info.configured_default_id, None);
    assert!(!info.configured_default_missing);
}

#[test]
#[cfg(target_os = "linux")]
fn subclasses_cycle_safe_and_match_kind_ordering() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = TestDir::new("subclasses_order");
    let data_home = root.path.join("data");
    let config_home = root.path.join("config");
    let sys_data = root.path.join("sys_data");
    let sys_config = root.path.join("sys_config");
    let _env = EnvGuard::set(&[
        ("XDG_DATA_HOME", &data_home),
        ("XDG_CONFIG_HOME", &config_home),
        ("XDG_DATA_DIRS", &sys_data),
        ("XDG_CONFIG_DIRS", &sys_config),
    ]);

    write_file(&sys_data.join("mime/globs2"), "50:text/x-python:*.py\n");
    write_file(
        &sys_data.join("mime/aliases"),
        "text/x-python3 text/x-python\ntext/x-python-cycle text/x-python3\ntext/x-python3 text/x-python-cycle\n",
    );
    write_file(
        &sys_data.join("mime/subclasses"),
        "text/x-python text/plain\ntext/plain text/x-python\n",
    );

    for (id, name, mime) in [
        ("def.desktop", "Default App", "text/x-python"),
        ("added.desktop", "Added App", "text/plain"),
        ("exact.desktop", "Exact App", "text/x-python"),
        ("alias.desktop", "Alias App", "text/x-python3"),
        ("sub.desktop", "Subclass App", "text/plain"),
    ] {
        write_file(
            &data_home.join(format!("applications/{id}")),
            &format!("[Desktop Entry]\nType=Application\nName={name}\nExec=/bin/true %f\nMimeType={mime};\n"),
        );
    }
    write_file(
        &config_home.join("mimeapps.list"),
        "[Default Applications]\ntext/x-python=def.desktop;\n\n[Added Associations]\ntext/x-python=added.desktop;\n",
    );

    let py = root.path.join("script.py");
    write_file(&py, "print('hi')\n");

    let apps = applications_for(&py);
    let summary: Vec<(&str, AppMatchKind)> =
        apps.iter().map(|a| (a.id.as_str(), a.match_kind)).collect();
    assert_eq!(
        summary,
        vec![
            ("def.desktop", AppMatchKind::Default),
            ("added.desktop", AppMatchKind::Added),
            ("exact.desktop", AppMatchKind::Exact),
            ("alias.desktop", AppMatchKind::Alias),
            ("sub.desktop", AppMatchKind::Subclass),
        ]
    );

    let via_mime = applications_for_mime("text/x-python3");
    assert_eq!(via_mime.len(), 5);
    assert_eq!(via_mime[0].id, "def.desktop");
}

#[test]
#[cfg(target_os = "linux")]
fn resolve_mime_info_reports_missing_configured_default() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = TestDir::new("missing_default");
    let data_home = root.path.join("data");
    let config_home = root.path.join("config");
    let sys_data = root.path.join("sys_data");
    let sys_config = root.path.join("sys_config");
    let _env = EnvGuard::set(&[
        ("XDG_DATA_HOME", &data_home),
        ("XDG_CONFIG_HOME", &config_home),
        ("XDG_DATA_DIRS", &sys_data),
        ("XDG_CONFIG_DIRS", &sys_config),
    ]);

    write_file(&data_home.join("mime/globs2"), "50:text/plain:*.txt\n");
    write_file(
        &data_home.join("applications/real.desktop"),
        "[Desktop Entry]\nType=Application\nName=Real Editor\nExec=/bin/true %f\nMimeType=text/plain;\n",
    );
    write_file(
        &config_home.join("mimeapps.list"),
        "[Default Applications]\ntext/plain=code.desktop;real.desktop;\n",
    );

    let txt = root.path.join("note.txt");
    write_file(&txt, "hello");

    let info = resolve_mime_info(&txt).expect("mime info");
    assert_eq!(info.mime, "text/plain");
    assert_eq!(info.configured_default_id.as_deref(), Some("code.desktop"));
    assert!(info.configured_default_missing);

    let apps = applications_for(&txt);
    assert_eq!(apps.len(), 1);
    assert_eq!(apps[0].id, "real.desktop");
    assert!(apps[0].is_default);
}

#[test]
#[cfg(target_os = "linux")]
fn all_applications_filters_hidden_and_desktop_env_and_localizes() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = TestDir::new("all_apps");
    let data_home = root.path.join("data");
    let config_home = root.path.join("config");
    let sys_data = root.path.join("sys_data");
    let sys_config = root.path.join("sys_config");
    let mut env = EnvGuard::set(&[
        ("XDG_DATA_HOME", &data_home),
        ("XDG_CONFIG_HOME", &config_home),
        ("XDG_DATA_DIRS", &sys_data),
        ("XDG_CONFIG_DIRS", &sys_config),
    ]);
    env.set_str("XDG_CURRENT_DESKTOP", "GNOME");
    env.set_str("LC_ALL", "pt_BR.UTF-8");

    write_file(
        &data_home.join("applications/visible.desktop"),
        "[Desktop Entry]\nType=Application\nName=Visible\nName[pt_br]=Visivel\nGenericName=Tool\nGenericName[pt_BR]=Ferramenta\nComment=Desc\nComment[pt]=Descricao\nExec=/bin/true %f\nOnlyShowIn=GNOME;\n",
    );
    write_file(
        &data_home.join("applications/nodisplay.desktop"),
        "[Desktop Entry]\nType=Application\nName=Hidden UI\nExec=/bin/true %f\nNoDisplay=true\n",
    );
    write_file(
        &data_home.join("applications/kde-only.desktop"),
        "[Desktop Entry]\nType=Application\nName=KDE Only\nExec=/bin/true %f\nOnlyShowIn=KDE;\n",
    );
    write_file(
        &data_home.join("applications/not-gnome.desktop"),
        "[Desktop Entry]\nType=Application\nName=Not Gnome\nExec=/bin/true %f\nNotShowIn=gnome;\n",
    );
    write_file(
        &sys_data.join("applications/sub/nested.desktop"),
        "[Desktop Entry]\nType=Application\nName=Nested App\nExec=/bin/true %f\n",
    );

    let visible = all_applications(false);
    let ids: Vec<&str> = visible.iter().map(|a| a.id.as_str()).collect();
    assert_eq!(ids, vec!["sub-nested.desktop", "visible.desktop"]);
    assert_eq!(visible[1].name, "Visivel");
    assert_eq!(visible[1].generic_name.as_deref(), Some("Ferramenta"));
    assert_eq!(visible[1].comment.as_deref(), Some("Descricao"));

    let with_hidden = all_applications(true);
    assert!(with_hidden.iter().any(|a| a.id == "nodisplay.desktop"));
    assert!(!with_hidden.iter().any(|a| a.id == "kde-only.desktop"));
    assert!(!with_hidden.iter().any(|a| a.id == "not-gnome.desktop"));

    let nested = resolve_desktop_entry_by_id("sub-nested.desktop").expect("resolve nested");
    assert_eq!(nested.name, "Nested App");
}

#[test]
#[cfg(target_os = "linux")]
fn mimeapps_persistence_preserves_comments_and_handles_overrides() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = TestDir::new("mimeapps_persist");
    let data_home = root.path.join("data");
    let config_home = root.path.join("config");
    let sys_data = root.path.join("sys_data");
    let sys_config = root.path.join("sys_config");
    let mut env = EnvGuard::set(&[
        ("XDG_DATA_HOME", &data_home),
        ("XDG_CONFIG_HOME", &config_home),
        ("XDG_DATA_DIRS", &sys_data),
        ("XDG_CONFIG_DIRS", &sys_config),
    ]);
    env.set_str("XDG_CURRENT_DESKTOP", "Hyprland");

    write_file(
        &sys_data.join("applications/sys.desktop"),
        "[Desktop Entry]\nType=Application\nName=Sys App\nExec=/bin/true %f\nMimeType=text/plain;\n",
    );
    write_file(
        &sys_data.join("applications/mimeinfo.cache"),
        "[MIME Cache]\ntext/plain=sys.desktop;\n",
    );
    write_file(
        &data_home.join("applications/user.desktop"),
        "[Desktop Entry]\nType=Application\nName=User App\nExec=/bin/true %f\nMimeType=text/plain;\n",
    );
    write_file(
        &config_home.join("mimeapps.list"),
        "# keep top comment\n[Custom]\nflag=1\n\n[Default Applications]\n# keep section comment\nimage/png=viewer.desktop;\n",
    );
    write_file(
        &config_home.join("hyprland-mimeapps.list"),
        "[Default Applications]\ntext/plain=sys.desktop;\n",
    );

    set_default_application("text/plain", "user.desktop").expect("set default");

    let content = fs::read_to_string(config_home.join("mimeapps.list")).unwrap();
    assert!(content.contains("# keep top comment"));
    assert!(content.contains("[Custom]\nflag=1"));
    assert!(content.contains("# keep section comment"));
    assert!(content.contains("image/png=viewer.desktop;"));
    assert!(content.contains("text/plain=user.desktop;"));

    let desk_content = fs::read_to_string(config_home.join("hyprland-mimeapps.list")).unwrap();
    assert!(desk_content.contains("text/plain=user.desktop;sys.desktop;"));

    let defaults = list_default_associations();
    let txt_def = defaults.iter().find(|d| d.mime == "text/plain").unwrap();
    assert_eq!(txt_def.desktop_id, "user.desktop");
    assert!(!txt_def.missing);
    assert_eq!(txt_def.app_name.as_deref(), Some("User App"));
    assert_eq!(txt_def.candidate_count, 2);

    let png_def = defaults.iter().find(|d| d.mime == "image/png").unwrap();
    assert_eq!(png_def.desktop_id, "viewer.desktop");
    assert!(png_def.missing);

    add_association("text/plain", "extra.desktop").expect("add assoc");
    let content = fs::read_to_string(config_home.join("mimeapps.list")).unwrap();
    assert!(content.contains("extra.desktop"));

    remove_association("text/plain", "sys.desktop").expect("remove sys assoc");
    let content = fs::read_to_string(config_home.join("mimeapps.list")).unwrap();
    assert!(content.contains("[Removed Associations]\ntext/plain=sys.desktop;"));

    clear_default_application("text/plain").expect("clear default");
    let defaults_after = list_default_associations();
    assert!(!defaults_after.iter().any(|d| d.mime == "text/plain"));
}

#[test]
#[cfg(target_os = "linux")]
fn create_custom_desktop_entry_avoids_collision_and_associates() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = TestDir::new("custom_desktop");
    let data_home = root.path.join("data");
    let config_home = root.path.join("config");
    let sys_data = root.path.join("sys_data");
    let sys_config = root.path.join("sys_config");
    let _env = EnvGuard::set(&[
        ("XDG_DATA_HOME", &data_home),
        ("XDG_CONFIG_HOME", &config_home),
        ("XDG_DATA_DIRS", &sys_data),
        ("XDG_CONFIG_DIRS", &sys_config),
    ]);

    let id1 = create_custom_desktop_entry(
        "My Tool!",
        "/bin/true %f",
        Some("application/x-mytool"),
        true,
    )
    .expect("create first");
    let id2 = create_custom_desktop_entry("My Tool!", "/bin/true %f", None, false)
        .expect("create second");

    assert_eq!(id1, "kwati-custom-my-tool.desktop");
    assert_eq!(id2, "kwati-custom-my-tool-2.desktop");
    assert!(data_home.join("applications").join(&id1).is_file());
    assert!(data_home.join("applications").join(&id2).is_file());

    let apps = applications_for_mime("application/x-mytool");
    assert_eq!(apps.len(), 1);
    assert_eq!(apps[0].id, id1);
    assert!(apps[0].terminal);
}

#[test]
#[cfg(target_os = "linux")]
fn magic_bytes_and_executable_kind_detection() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = TestDir::new("magic_and_exec");
    let data_home = root.path.join("data");
    let config_home = root.path.join("config");
    let sys_data = root.path.join("sys_data");
    let sys_config = root.path.join("sys_config");
    let _env = EnvGuard::set(&[
        ("XDG_DATA_HOME", &data_home),
        ("XDG_CONFIG_HOME", &config_home),
        ("XDG_DATA_DIRS", &sys_data),
        ("XDG_CONFIG_DIRS", &sys_config),
    ]);

    let elf = root.path.join("mybin");
    write_executable_bytes(&elf, b"\x7fELF\x02\x01\x01\x00");
    assert_eq!(
        detect_mime_for_path(&elf).as_deref(),
        Some("application/x-executable")
    );
    assert_eq!(executable_kind(&elf), ExecutableKind::NativeBinary);

    let pe = root.path.join("installer_noext");
    fs::write(&pe, b"MZ\x90\x00\x03\x00").unwrap();
    assert_eq!(
        detect_mime_for_path(&pe).as_deref(),
        Some("application/x-msdownload")
    );

    let shebang = root.path.join("runme");
    write_executable_bytes(&shebang, b"#!/bin/sh\necho hi\n");
    assert_eq!(
        detect_mime_for_path(&shebang).as_deref(),
        Some("text/x-shellscript")
    );
    assert_eq!(executable_kind(&shebang), ExecutableKind::Script);

    let pdf = root.path.join("doc_noext");
    fs::write(&pdf, b"%PDF-1.7\n").unwrap();
    assert_eq!(
        detect_mime_for_path(&pdf).as_deref(),
        Some("application/pdf")
    );

    let text = root.path.join("readme_noext");
    fs::write(&text, b"hello plain text\n").unwrap();
    assert_eq!(detect_mime_for_path(&text).as_deref(), Some("text/plain"));

    let appimage = root.path.join("App.AppImage");
    fs::write(&appimage, b"x").unwrap();
    assert_eq!(executable_kind(&appimage), ExecutableKind::AppImage);

    let desktop = root.path.join("foo.desktop");
    fs::write(&desktop, b"[Desktop Entry]\n").unwrap();
    assert_eq!(executable_kind(&desktop), ExecutableKind::DesktopEntry);

    let exe = root.path.join("prog.exe");
    fs::write(&exe, b"MZ").unwrap();
    assert_eq!(executable_kind(&exe), ExecutableKind::WindowsExecutable);

    assert_eq!(executable_kind(&root.path), ExecutableKind::None);
}

/// Little-endian ELF header followed by one program header per entry of `segments`.
#[cfg(target_os = "linux")]
fn elf_header(is_64_bit: bool, elf_type: u16, segments: &[u32]) -> Vec<u8> {
    let (header_len, entry_len, table_at, entry_len_at, count_at) = if is_64_bit {
        (64, 56, 32, 54, 56)
    } else {
        (52, 32, 28, 42, 44)
    };
    let mut bytes = vec![0; header_len + entry_len * segments.len()];
    bytes[..7].copy_from_slice(&[0x7f, b'E', b'L', b'F', 1 + is_64_bit as u8, 1, 1]);
    bytes[16..18].copy_from_slice(&elf_type.to_le_bytes());
    bytes[table_at] = header_len as u8;
    bytes[entry_len_at] = entry_len as u8;
    bytes[count_at] = segments.len() as u8;
    for (ix, segment) in segments.iter().enumerate() {
        let at = header_len + ix * entry_len;
        bytes[at..at + 4].copy_from_slice(&segment.to_le_bytes());
    }
    bytes
}

/// Archives made on Windows extract programs without the execute permission, and they must still be
/// offered to run, unlike the libraries and sources that normally lack it.
#[test]
#[cfg(target_os = "linux")]
fn executable_kind_recognizes_programs_without_exec_permission() {
    const REL: u16 = 1;
    const EXEC: u16 = 2;
    const DYN: u16 = 3;
    const LOAD: u32 = 1;
    const INTERP: u32 = 3;
    const PHDR: u32 = 6;

    let root = TestDir::new("kind_without_exec_bit");
    let mut huge_table = elf_header(true, DYN, &[LOAD]);
    huge_table[32..40].fill(0xff);
    huge_table[54..58].fill(0xff);

    let cases: &[(&str, Vec<u8>, ExecutableKind)] = &[
        (
            "game.x86_64",
            elf_header(true, EXEC, &[PHDR, INTERP, LOAD]),
            ExecutableKind::NativeBinary,
        ),
        (
            "pie",
            elf_header(true, DYN, &[PHDR, INTERP, LOAD]),
            ExecutableKind::NativeBinary,
        ),
        (
            "pie32",
            elf_header(false, DYN, &[PHDR, INTERP, LOAD]),
            ExecutableKind::NativeBinary,
        ),
        (
            "libfoo.so",
            elf_header(true, DYN, &[LOAD, LOAD]),
            ExecutableKind::None,
        ),
        ("foo.o", elf_header(true, REL, &[]), ExecutableKind::None),
        ("huge_table", huge_table, ExecutableKind::None),
        (
            "truncated",
            b"\x7fELF\x02\x01".to_vec(),
            ExecutableKind::None,
        ),
        (
            "install",
            b"#!/bin/sh\nexit 0\n".to_vec(),
            ExecutableKind::Script,
        ),
        (
            "spaced",
            b"#! /usr/bin/env python3\n".to_vec(),
            ExecutableKind::Script,
        ),
        (
            "lib.rs",
            b"#![allow(dead_code)]\n".to_vec(),
            ExecutableKind::None,
        ),
        ("module.py", b"import os\n".to_vec(), ExecutableKind::None),
    ];
    for (name, bytes, expected) in cases {
        let path = root.path.join(name);
        fs::write(&path, bytes).unwrap();
        assert_eq!(executable_kind(&path), *expected, "{name}");
    }

    let script = root.path.join("install");
    let err = launch_executable(&script, false).expect_err("must not run without the permission");
    assert_eq!(err.kind(), ErrorKind::PermissionDenied);
    set_executable_bit(&script).unwrap();
    assert_eq!(executable_kind(&script), ExecutableKind::Script);
    launch_executable(&script, false).expect("runs once the permission is granted");
}

#[test]
#[cfg(target_os = "linux")]
fn non_executable_file_rejected_and_terminal_launch_uses_env_terminal() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = TestDir::new("term_launch");
    let data_home = root.path.join("data");
    let config_home = root.path.join("config");
    let sys_data = root.path.join("sys_data");
    let sys_config = root.path.join("sys_config");
    let mut env = EnvGuard::set(&[
        ("XDG_DATA_HOME", &data_home),
        ("XDG_CONFIG_HOME", &config_home),
        ("XDG_DATA_DIRS", &sys_data),
        ("XDG_CONFIG_DIRS", &sys_config),
    ]);

    let not_exec = root.path.join("not_exec.sh");
    write_file(&not_exec, "#!/bin/sh\necho hi\n");
    assert!(!which_in_path(&not_exec.display().to_string()));
    let err = open_with_executable(&not_exec.display().to_string(), &[] as &[&Path])
        .expect_err("non-executable script must be rejected");
    assert_eq!(err.kind(), ErrorKind::NotFound);

    let marker = root.path.join("term_marker.txt");
    let fake_term = root.path.join("fake_term.sh");
    {
        use std::os::unix::fs::PermissionsExt;
        let script = format!("#!/bin/sh\nprintf '%s' \"$*\" > '{}'\n", marker.display());
        write_file(&fake_term, &script);
        let mut perms = fs::metadata(&fake_term).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&fake_term, perms).unwrap();
    }
    env.set_str("TERMINAL", &fake_term.display().to_string());

    let app_script = root.path.join("cli_app.sh");
    write_executable_bytes(&app_script, b"#!/bin/sh\nexit 0\n");

    let app = AppInfo {
        id: "cli.desktop".into(),
        name: "CLI".into(),
        executable: format!("{} %f", app_script.display()),
        icon: None,
        is_default: false,
        no_display: false,
        terminal: true,
        generic_name: None,
        comment: None,
        match_kind: AppMatchKind::Exact,
    };
    let target = root.path.join("input.txt");
    write_file(&target, "abc");

    open_with(&app, &[target.as_path()]).expect("launch terminal app");
    let recorded = wait_for_marker(&marker);
    assert!(recorded.contains("-e"), "expected -e flag, got: {recorded}");
    assert!(recorded.contains(&app_script.display().to_string()));
    assert!(recorded.contains(&target.display().to_string()));

    // Also verify launch_executable with in_terminal=true.
    let marker2 = root.path.join("term_marker2.txt");
    {
        use std::os::unix::fs::PermissionsExt;
        let script = format!("#!/bin/sh\nprintf '%s' \"$*\" > '{}'\n", marker2.display());
        write_file(&fake_term, &script);
        let mut perms = fs::metadata(&fake_term).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&fake_term, perms).unwrap();
    }
    launch_executable(&app_script, true).expect("launch_executable in terminal");
    let recorded2 = wait_for_marker(&marker2);
    assert!(recorded2.contains(&app_script.display().to_string()));
}

#[test]
#[cfg(target_os = "linux")]
fn desktop_entry_without_icon_inherits_icon_by_exec_basename() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = TestDir::new("fallback_icon_exec");
    let data_home = root.path.join("data");
    let config_home = root.path.join("config");
    let sys_data = root.path.join("sys_data");
    let sys_config = root.path.join("sys_config");
    let _env = EnvGuard::set(&[
        ("XDG_DATA_HOME", &data_home),
        ("XDG_CONFIG_HOME", &config_home),
        ("XDG_DATA_DIRS", &sys_data),
        ("XDG_CONFIG_DIRS", &sys_config),
    ]);

    write_file(
        &sys_data.join("applications/com.example.Editor.desktop"),
        "[Desktop Entry]\nType=Application\nName=Example Editor\nExec=myeditor %F\nIcon=myeditor-icon\nMimeType=application/x-example;\n",
    );
    write_file(
        &data_home.join("applications/kde-editor.desktop"),
        "[Desktop Entry]\nType=Application\nName=KDE Editor\nExec=myeditor %F\nIcon=kde-icon\nOnlyShowIn=KDE;\n",
    );
    write_file(
        &data_home.join("applications/myeditor-2.desktop"),
        "[Desktop Entry]\nType=Application\nName=myeditor\nExec=myeditor\nMimeType=text/plain;\nNoDisplay=true\n",
    );
    write_file(
        &config_home.join("mimeapps.list"),
        "[Default Applications]\ntext/plain=myeditor-2.desktop;\n",
    );

    let wrapper = resolve_desktop_entry_by_id("myeditor-2.desktop").expect("wrapper found");
    assert_eq!(wrapper.icon.as_deref(), Some("myeditor-icon"));

    let defaults = list_default_associations();
    let txt = defaults
        .iter()
        .find(|d| d.mime == "text/plain")
        .expect("text/plain default");
    assert_eq!(txt.icon.as_deref(), Some("myeditor-icon"));
}

#[cfg(target_os = "linux")]
fn write_argv_recorder(path: &Path, marker: &Path) {
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"${{0##*/}}\" \"$@\" > '{}'\n",
        marker.display()
    );
    write_executable_bytes(path, script.as_bytes());
}

#[cfg(target_os = "linux")]
fn terminal_app(executable: String) -> AppInfo {
    AppInfo {
        id: "cli.desktop".into(),
        name: "CLI".into(),
        executable,
        icon: None,
        is_default: false,
        no_display: false,
        terminal: true,
        generic_name: None,
        comment: None,
        match_kind: AppMatchKind::Exact,
    }
}

#[test]
#[cfg(target_os = "linux")]
fn terminal_apps_run_in_each_terminal_with_the_flags_it_documents() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = TestDir::new("term_flags");
    let target = root.path.join("a file.txt");
    write_file(&target, "abc");
    let app_bin = root.path.join("cli_app");
    write_executable_bytes(&app_bin, b"#!/bin/sh\nexit 0\n");
    let app = terminal_app(format!("{} --flag %f", app_bin.display()));

    let cases: &[(&str, &[&str])] = &[
        ("xdg-terminal-exec", &[]),
        ("x-terminal-emulator", &["-e"]),
        ("kitty", &["--"]),
        ("alacritty", &["-e"]),
        ("foot", &["--"]),
        ("wezterm", &["start", "--"]),
        ("gnome-terminal", &["--"]),
        ("ptyxis", &["--"]),
        ("konsole", &["-e"]),
        ("xfce4-terminal", &["-x"]),
        ("mate-terminal", &["-x"]),
        ("terminator", &["-x"]),
        ("xterm", &["-e"]),
    ];
    for &(terminal, flags) in cases {
        let bin_dir = root.path.join(format!("bin-{terminal}"));
        let marker = root.path.join(format!("{terminal}.argv"));
        write_argv_recorder(&bin_dir.join(terminal), &marker);
        let mut env = EnvGuard::set(&[("PATH", &bin_dir)]);
        env.set_str("TERMINAL", terminal);

        open_with(&app, &[target.as_path()]).expect("launch terminal app");

        let app_path = app_bin.display().to_string();
        let target_path = target.display().to_string();
        let mut expected = vec![terminal];
        expected.extend(flags);
        expected.extend([app_path.as_str(), "--flag", target_path.as_str()]);
        let recorded = wait_for_marker(&marker);
        assert_eq!(recorded.lines().collect::<Vec<_>>(), expected);
    }
}

#[test]
#[cfg(target_os = "linux")]
fn terminal_discovery_prefers_the_choice_of_the_user_then_of_the_system() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = TestDir::new("term_order");
    let bin_dir = root.path.join("bin");
    let app_bin = root.path.join("cli_app");
    write_executable_bytes(&app_bin, b"#!/bin/sh\nexit 0\n");
    let app = terminal_app(app_bin.display().to_string());
    let by_preference = [
        "my-terminal",
        "xdg-terminal-exec",
        "x-terminal-emulator",
        "kitty",
    ];
    for terminal in by_preference {
        write_argv_recorder(
            &bin_dir.join(terminal),
            &root.path.join(format!("{terminal}.argv")),
        );
    }
    let mut env = EnvGuard::set(&[("PATH", &bin_dir)]);
    env.set_str("TERMINAL", "my-terminal");

    for terminal in by_preference {
        open_with(&app, &[] as &[&Path]).expect("launch terminal app");
        let recorded = wait_for_marker(&root.path.join(format!("{terminal}.argv")));
        assert_eq!(recorded.lines().next(), Some(terminal));
        fs::remove_file(bin_dir.join(terminal)).expect("uninstall the terminal");
    }
}

#[test]
#[cfg(target_os = "linux")]
fn terminal_app_without_any_terminal_fails_instead_of_running_unseen() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = TestDir::new("term_missing");
    let empty_bin = root.path.join("bin");
    fs::create_dir_all(&empty_bin).expect("create bin dir");
    let marker = root.path.join("app.argv");
    let app_bin = root.path.join("cli_app");
    write_argv_recorder(&app_bin, &marker);
    let app = terminal_app(app_bin.display().to_string());
    let mut env = EnvGuard::set(&[("PATH", &empty_bin)]);

    for terminal in ["", "not-installed-terminal"] {
        env.set_str("TERMINAL", terminal);
        let err = open_with(&app, &[] as &[&Path]).expect_err("there is no terminal to use");
        assert_eq!(err.kind(), ErrorKind::NotFound);
    }
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert!(!marker.exists(), "the application ran without a terminal");
}

#[cfg(target_os = "linux")]
fn write_desktop_specific_apps(data_home: &Path) {
    write_file(
        &data_home.join("mime/globs2"),
        "50:application/x-kwatidesk:*.kwatidesk\n",
    );
    for (id, show_in) in [
        ("anywhere", ""),
        ("kde-only", "OnlyShowIn=KDE;\n"),
        ("not-hyprland", "NotShowIn=Hyprland;\n"),
    ] {
        write_file(
            &data_home.join(format!("applications/{id}.desktop")),
            &format!(
                "[Desktop Entry]\nType=Application\nName={id}\nExec=/bin/true %f\n{show_in}MimeType=application/x-kwatidesk;\n"
            ),
        );
    }
}

#[test]
#[cfg(target_os = "linux")]
fn open_with_lists_only_apps_shown_in_the_current_desktop() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = TestDir::new("show_in");
    let data_home = root.path.join("data");
    let mut env = EnvGuard::set(&[
        ("XDG_DATA_HOME", &data_home),
        ("XDG_CONFIG_HOME", &root.path.join("config")),
        ("XDG_DATA_DIRS", &root.path.join("sys_data")),
        ("XDG_CONFIG_DIRS", &root.path.join("sys_config")),
    ]);
    write_desktop_specific_apps(&data_home);
    let file = root.path.join("a.kwatidesk");
    write_file(&file, "abc");

    for (desktop, expected) in [
        ("Hyprland", vec!["anywhere.desktop"]),
        (
            "KDE",
            vec![
                "anywhere.desktop",
                "kde-only.desktop",
                "not-hyprland.desktop",
            ],
        ),
        ("", vec!["anywhere.desktop", "not-hyprland.desktop"]),
    ] {
        env.set_str("XDG_CURRENT_DESKTOP", desktop);
        let ids: Vec<String> = applications_for(&file).into_iter().map(|a| a.id).collect();
        assert_eq!(ids, expected, "XDG_CURRENT_DESKTOP={desktop}");
    }
}

#[test]
#[cfg(target_os = "linux")]
fn app_chosen_by_the_user_is_kept_on_a_desktop_that_does_not_show_it() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = TestDir::new("show_in_chosen");
    let data_home = root.path.join("data");
    let mut env = EnvGuard::set(&[
        ("XDG_DATA_HOME", &data_home),
        ("XDG_CONFIG_HOME", &root.path.join("config")),
        ("XDG_DATA_DIRS", &root.path.join("sys_data")),
        ("XDG_CONFIG_DIRS", &root.path.join("sys_config")),
    ]);
    write_desktop_specific_apps(&data_home);
    let file = root.path.join("a.kwatidesk");
    write_file(&file, "abc");
    env.set_str("XDG_CURRENT_DESKTOP", "Hyprland");

    set_default_application("application/x-kwatidesk", "kde-only.desktop").expect("set default");
    add_association("application/x-kwatidesk", "not-hyprland.desktop").expect("associate");

    let apps = applications_for(&file);
    let ids: Vec<&str> = apps.iter().map(|a| a.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "kde-only.desktop",
            "not-hyprland.desktop",
            "anywhere.desktop"
        ]
    );
    assert!(apps[0].is_default);
    let info = resolve_mime_info(&file).expect("mime info");
    assert!(!info.configured_default_missing, "it is installed");
    let defaults = list_default_associations();
    assert_eq!(defaults.len(), 1);
    assert!(!defaults[0].missing, "it is installed");
    assert!(resolve_desktop_entry_by_id("kde-only.desktop").is_some());
}

#[test]
#[cfg(target_os = "linux")]
fn desktop_file_run_by_the_user_launches_on_a_desktop_that_does_not_show_it() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = TestDir::new("show_in_run");
    let marker = root.path.join("app.argv");
    let app_bin = root.path.join("gui_app");
    write_argv_recorder(&app_bin, &marker);
    let entry = root.path.join("kde-only.desktop");
    write_file(
        &entry,
        &format!(
            "[Desktop Entry]\nType=Application\nName=KDE Only\nIcon=kde\nExec={}\nOnlyShowIn=KDE;\n",
            app_bin.display()
        ),
    );
    let mut env = EnvGuard::set(&[]);
    env.set_str("XDG_CURRENT_DESKTOP", "Hyprland");

    launch_executable(&entry, false).expect("run the desktop file");
    assert_eq!(wait_for_marker(&marker).trim(), "gui_app");
}
