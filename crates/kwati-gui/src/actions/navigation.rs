//! Navigation actions (owned by guinav-worker for #9, #13, #25).

use std::ffi::OsStr;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use gpui::actions;
use kwati_core::DirWatcher;

actions!(
    navigation,
    [
        GoUp,
        GoBack,
        GoForward,
        OpenSelected,
        SelectNext,
        SelectPrevious,
        SelectFirst,
        SelectLast,
        SelectAll,
        ClearSelection,
        PageUp,
        PageDown,
        Refresh,
        ToggleHidden,
        TogglePreview,
        ToggleSidebar,
        OpenContextMenu,
        SetViewDetails,
        SetViewGrid,
        SetViewCompact,
        ToggleGroupItems,
        FocusAddress,
    ]
);

/// Makes a path given by the user mean the same folder in the applications that get it through the
/// clipboard: they cannot resolve a relative one, and may take `link/..` for the folder that holds
/// the link.
pub fn resolve_typed_path(path: &Path) -> PathBuf {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    if path.components().any(|part| part == Component::ParentDir) {
        return path.canonicalize().unwrap_or(path);
    }
    path
}

/// Resolves the initial directory opened by the `kwati [path]` CLI entrypoint.
///
/// Opens the user's home directory when no path argument is supplied (falling back to the current
/// working directory if the home directory cannot be determined). Expands a leading `~`, resolves
/// relative paths against the current working directory, and opens the parent folder when given a
/// path to a regular file.
pub fn resolve_initial_path(arg: Option<&OsStr>) -> PathBuf {
    resolve_initial_path_with(arg, dirs::home_dir().as_deref())
}

fn resolve_initial_path_with(arg: Option<&OsStr>, home_dir: Option<&Path>) -> PathBuf {
    let raw = match arg {
        Some(raw) if !raw.is_empty() => expand_leading_tilde(Path::new(raw), home_dir),
        _ => home_dir
            .map(Path::to_path_buf)
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))),
    };

    let resolved = resolve_typed_path(&raw);
    if resolved.is_file() {
        if let Some(parent) = resolved.parent() {
            if !parent.as_os_str().is_empty() {
                return parent.to_path_buf();
            }
        }
    }
    resolved
}

fn expand_leading_tilde(path: &Path, home_dir: Option<&Path>) -> PathBuf {
    let Some(home) = home_dir else {
        return path.to_path_buf();
    };
    let mut components = path.components();
    if matches!(components.next(), Some(Component::Normal(first)) if first == "~") {
        let rest = components.as_path();
        if rest.as_os_str().is_empty() {
            return home.to_path_buf();
        }
        return home.join(rest);
    }
    path.to_path_buf()
}

/// Hook that opens a local file in an external application (overridable in tests).
pub type LocalOpener = Arc<dyn Fn(&Path) -> io::Result<()> + Send + Sync>;

/// Opens a file with the system default application.
///
/// On Linux/macOS/Windows, uses the standard system handler to open the given path
/// with its associated default program.
pub fn open_with_system(path: &Path) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        let mut cmd = std::process::Command::new("open");
        cmd.arg(path);
        crate::actions::spawn_detached(&mut cmd)
    }
    #[cfg(target_os = "windows")]
    {
        let mut cmd = std::process::Command::new("cmd");
        cmd.args(["/C", "start", "", &path.to_string_lossy()]);
        crate::actions::spawn_detached(&mut cmd)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let mut cmd = std::process::Command::new("xdg-open");
        cmd.arg(path);
        crate::actions::spawn_detached(&mut cmd)
    }
}

/// Opens the operating system's native trash / recycle bin window.
pub fn open_system_trash() -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        let mut cmd = std::process::Command::new("osascript");
        cmd.args([
            "-e",
            "tell application \"Finder\" to open trash",
            "-e",
            "tell application \"Finder\" to activate",
        ]);
        crate::actions::spawn_detached(&mut cmd)
    }
    #[cfg(target_os = "windows")]
    {
        let mut cmd = std::process::Command::new("explorer.exe");
        cmd.arg("shell:RecycleBinFolder");
        crate::actions::spawn_detached(&mut cmd)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let mut cmd = std::process::Command::new("xdg-open");
        cmd.arg("trash:///");
        crate::actions::spawn_detached(&mut cmd)
    }
}

/// Watches a directory for changes, coalescing events within the given debounce window.
///
/// Dropping the returned `DirWatcher` stops background watching immediately, ensuring
/// navigating away prevents stale reload callbacks.
pub fn watch_directory(
    dir: &Path,
    window: Duration,
    on_change: impl FnMut() + Send + 'static,
) -> io::Result<DirWatcher> {
    DirWatcher::new(dir, window, on_change).map_err(|e| io::Error::other(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initial_path_defaults_to_home_when_omitted_or_empty() {
        let home = std::env::temp_dir().join("kwati-test-home");
        assert_eq!(resolve_initial_path_with(None, Some(&home)), home);
        assert_eq!(
            resolve_initial_path_with(Some(OsStr::new("")), Some(&home)),
            home
        );
    }

    #[test]
    fn initial_path_falls_back_to_cwd_when_home_is_missing() {
        let cwd = std::env::current_dir().expect("current dir");
        assert_eq!(resolve_initial_path_with(None, None), cwd);
    }

    #[test]
    fn initial_path_resolves_explicit_and_relative_paths() {
        let home = std::env::temp_dir().join("kwati-test-home");
        let cwd = std::env::current_dir().expect("current dir");

        assert_eq!(
            resolve_initial_path_with(Some(OsStr::new(".")), Some(&home)),
            cwd
        );

        let sub = cwd.join("crates");
        assert_eq!(
            resolve_initial_path_with(Some(sub.as_os_str()), Some(&home)),
            sub
        );
    }

    #[test]
    fn initial_path_expands_leading_tilde_only() {
        let home = std::env::temp_dir().join("kwati-test-home");
        assert_eq!(
            resolve_initial_path_with(Some(OsStr::new("~")), Some(&home)),
            home
        );
        assert_eq!(
            resolve_initial_path_with(Some(OsStr::new("~/Documents")), Some(&home)),
            home.join("Documents")
        );

        let cwd = std::env::current_dir().expect("current dir");
        assert_eq!(
            resolve_initial_path_with(Some(OsStr::new("./~")), Some(&home)),
            cwd.join("~")
        );
    }

    #[test]
    fn initial_path_opens_parent_dir_when_given_file() {
        let base = std::env::temp_dir().join(format!(
            "kwati-initial-path-file-test-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&base).expect("create temp dir");
        let file = base.join("sample.txt");
        std::fs::write(&file, b"hello").expect("write temp file");

        let resolved = resolve_initial_path_with(Some(file.as_os_str()), None);
        let _ = std::fs::remove_dir_all(&base);

        assert_eq!(resolved, base);
    }
}
