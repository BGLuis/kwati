//! Open with actions and application launcher (owned by inspect-worker for #68).
//!
//! Queries system and desktop applications associated with files, manages application
//! selection dialog, and launches files with default, chosen, or custom executables.

use std::fs;
use std::path::{Path, PathBuf};

use gpui::actions;
pub use kwati_core::{AppMatchKind, ExecutableKind, MimeDefaultEntry, MimeResolution};

actions!(open_with, [OpenWithDefault, OpenWithPicker]);

/// Metadata for an application that can open a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppInfo {
    pub id: String,
    pub name: String,
    pub executable: String,
    pub is_default: bool,
    pub icon_name: Option<String>,
    pub no_display: bool,
    pub terminal: bool,
    pub generic_name: Option<String>,
    pub comment: Option<String>,
    pub match_kind: AppMatchKind,
}

impl AppInfo {
    pub fn new(name: impl Into<String>, executable: impl Into<String>, is_default: bool) -> Self {
        Self {
            id: String::new(),
            name: name.into(),
            executable: executable.into(),
            is_default,
            icon_name: None,
            no_display: false,
            terminal: false,
            generic_name: None,
            comment: None,
            match_kind: AppMatchKind::default(),
        }
    }

    pub fn with_icon(mut self, icon: impl Into<String>) -> Self {
        self.icon_name = Some(icon.into());
        self
    }

    fn to_core(&self) -> kwati_core::AppInfo {
        kwati_core::AppInfo {
            id: self.id.clone(),
            name: self.name.clone(),
            executable: self.executable.clone(),
            icon: self.icon_name.clone(),
            is_default: self.is_default,
            no_display: self.no_display,
            terminal: self.terminal,
            generic_name: self.generic_name.clone(),
            comment: self.comment.clone(),
            match_kind: self.match_kind,
        }
    }
}

impl From<kwati_core::AppInfo> for AppInfo {
    fn from(app: kwati_core::AppInfo) -> Self {
        Self {
            id: app.id,
            name: app.name,
            executable: app.executable,
            is_default: app.is_default,
            icon_name: app.icon,
            no_display: app.no_display,
            terminal: app.terminal,
            generic_name: app.generic_name,
            comment: app.comment,
            match_kind: app.match_kind,
        }
    }
}

/// Finds the default (or first URL-capable) application capable of opening an HTTP stream URL
/// directly for `path`, if one is configured on the system.
pub fn stream_launcher_for(path: &Path) -> Option<AppInfo> {
    #[cfg(target_os = "linux")]
    {
        let mime = kwati_core::media_mime_type(path);
        if mime == "application/octet-stream" {
            return None;
        }
        kwati_core::applications_for_mime(mime)
            .into_iter()
            .filter(|app| app.is_default || !app.no_display)
            .find_map(|app| validate_stream_launcher(path, AppInfo::from(app)))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        None
    }
}

/// Resolves a `.desktop` file id in `search_dirs` as a URL-capable stream launcher for `path`.
pub fn stream_launcher_from_desktop_id(
    path: &Path,
    desktop_id: &str,
    search_dirs: &[PathBuf],
) -> Option<AppInfo> {
    let relative = desktop_id.replace('-', "/");
    let content = search_dirs.iter().find_map(|dir| {
        fs::read_to_string(dir.join(desktop_id))
            .ok()
            .or_else(|| fs::read_to_string(dir.join(&relative)).ok())
    })?;
    let mut in_desktop_entry = false;
    let mut name = None;
    let mut exec = None;
    let mut icon = None;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_desktop_entry = trimmed == "[Desktop Entry]";
            continue;
        }
        if !in_desktop_entry {
            continue;
        }
        if let Some((key, val)) = trimmed.split_once('=') {
            match key.trim() {
                "Name" if name.is_none() => name = Some(val.trim().to_string()),
                "Exec" if exec.is_none() => exec = Some(val.trim().to_string()),
                "Icon" if icon.is_none() => icon = Some(val.trim().to_string()),
                "NoDisplay" if val.trim().eq_ignore_ascii_case("true") => return None,
                "Hidden" if val.trim().eq_ignore_ascii_case("true") => return None,
                _ => {}
            }
        }
    }
    let app = AppInfo {
        id: desktop_id.to_string(),
        name: name?,
        executable: exec?,
        is_default: true,
        icon_name: icon,
        no_display: false,
        terminal: false,
        generic_name: None,
        comment: None,
        match_kind: AppMatchKind::Default,
    };
    validate_stream_launcher(path, app)
}

fn validate_stream_launcher(path: &Path, app: AppInfo) -> Option<AppInfo> {
    let tokens = split_exec_tokens(&app.executable);
    let bin = tokens.first()?;
    if !tokens.iter().any(|t| t == "%u" || t == "%U") {
        return None;
    }
    if !kwati_core::is_browser_native_media(path) && is_browser_executable(bin, &app.id) {
        return None;
    }
    if !which_in_path(bin) {
        return None;
    }
    Some(app)
}

fn is_browser_executable(bin: &str, desktop_id: &str) -> bool {
    let bin_name = Path::new(bin)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(bin)
        .to_ascii_lowercase();
    let id_lower = desktop_id.to_ascii_lowercase();
    const BROWSERS: &[&str] = &[
        "firefox",
        "chromium",
        "google-chrome",
        "chrome",
        "brave",
        "vivaldi",
        "opera",
        "epiphany",
        "microsoft-edge",
    ];
    BROWSERS
        .iter()
        .any(|b| bin_name.contains(b) || id_lower.contains(b))
}

fn split_exec_tokens(exec: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;

    for ch in exec.chars() {
        match (quote, ch) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => current.push(c),
            (None, '"' | '\'') => quote = Some(ch),
            (None, c) if c.is_whitespace() => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            (None, c) => current.push(c),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

fn move_default_first(mut apps: Vec<AppInfo>) -> Vec<AppInfo> {
    if let Some(default_ix) = apps.iter().position(|app| app.is_default) {
        if default_ix != 0 {
            let default_app = apps.remove(default_ix);
            apps.insert(0, default_app);
        }
    }
    apps
}

/// Lists all applications capable of opening the given file, ordered with the default application first.
pub fn applications_for(path: &Path) -> Vec<AppInfo> {
    kwati_core::applications_for(path)
        .into_iter()
        .map(AppInfo::from)
        .collect()
}

fn is_wine_handler(app: &AppInfo) -> bool {
    if !matches!(app.match_kind, AppMatchKind::Exact | AppMatchKind::Alias) {
        return false;
    }
    let id_lower = app.id.trim().to_ascii_lowercase();
    if id_lower == "wine.desktop" || id_lower.starts_with("wine") {
        return true;
    }
    let tokens = split_exec_tokens(&app.executable);
    tokens
        .first()
        .and_then(|bin| Path::new(bin).file_name().and_then(|n| n.to_str()))
        .is_some_and(|name| name.to_ascii_lowercase().starts_with("wine"))
}

/// Filters discovered applications for UI menus, keeping hidden (`NoDisplay=true`) entries
/// when they are the configured default, explicitly added in `[Added Associations]`, or a Wine
/// handler for exact/alias matches, and ensuring the default application comes first.
pub fn filter_menu_applications(apps: impl IntoIterator<Item = AppInfo>) -> Vec<AppInfo> {
    let filtered: Vec<AppInfo> = apps
        .into_iter()
        .filter(|app| {
            app.is_default
                || !app.no_display
                || app.match_kind == AppMatchKind::Added
                || is_wine_handler(app)
        })
        .collect();
    move_default_first(filtered)
}

/// Lists applications suitable for display in UI "Open With" menus and dialogs for `path`.
pub fn menu_applications_for(path: &Path) -> Vec<AppInfo> {
    filter_menu_applications(applications_for(path))
}

/// Lists applications for `path`, optionally including all `NoDisplay=true` entries.
pub fn menu_applications_for_options(path: &Path, include_hidden: bool) -> Vec<AppInfo> {
    let apps = applications_for(path);
    if include_hidden {
        move_default_first(apps)
    } else {
        filter_menu_applications(apps)
    }
}

/// Lists all installed applications for the application picker.
pub fn all_applications_for_picker(include_hidden: bool) -> Vec<AppInfo> {
    kwati_core::all_applications(include_hidden)
        .into_iter()
        .map(AppInfo::from)
        .collect()
}

/// Lists applications registered for a MIME type, optionally including hidden entries.
pub fn applications_for_mime_id(mime: &str, include_hidden: bool) -> Vec<AppInfo> {
    let apps: Vec<AppInfo> = kwati_core::applications_for_mime(mime)
        .into_iter()
        .map(AppInfo::from)
        .collect();
    if include_hidden {
        move_default_first(apps)
    } else {
        filter_menu_applications(apps)
    }
}

/// Resolves MIME type metadata (aliases, subclasses, and configured default) for `path`.
pub fn resolve_mime_info(path: &Path) -> Option<MimeResolution> {
    kwati_core::resolve_mime_info(path)
}

/// Lists effective default MIME associations from `mimeapps.list`.
pub fn list_default_associations() -> Vec<MimeDefaultEntry> {
    kwati_core::list_default_associations()
}

/// Sets the default application for `mime` in `mimeapps.list`.
pub fn set_default_application(mime: &str, desktop_id: &str) -> std::io::Result<()> {
    kwati_core::set_default_application(mime, desktop_id)
}

/// Clears the default application for `mime` in `mimeapps.list`.
pub fn clear_default_application(mime: &str) -> std::io::Result<()> {
    kwati_core::clear_default_application(mime)
}

/// Adds an association between `mime` and `desktop_id` in `mimeapps.list`.
pub fn add_association(mime: &str, desktop_id: &str) -> std::io::Result<()> {
    kwati_core::add_association(mime, desktop_id)
}

/// Removes an association between `mime` and `desktop_id` in `mimeapps.list`.
pub fn remove_association(mime: &str, desktop_id: &str) -> std::io::Result<()> {
    kwati_core::remove_association(mime, desktop_id)
}

/// Creates a custom `.desktop` entry and optionally associates it with `mime`.
pub fn create_custom_desktop_entry(
    name: &str,
    exec: &str,
    mime: Option<&str>,
    terminal: bool,
) -> std::io::Result<String> {
    kwati_core::create_custom_desktop_entry(name, exec, mime, terminal)
}

/// Classifies whether `path` is an executable-like file.
pub fn executable_kind(path: &Path) -> ExecutableKind {
    kwati_core::executable_kind(path)
}

/// Launches an executable file directly or inside a terminal emulator.
pub fn launch_executable(path: &Path, in_terminal: bool) -> std::io::Result<()> {
    kwati_core::launch_executable(path, in_terminal)
}

/// Sets the executable permission bit on `path`.
pub fn set_executable_bit(path: &Path) -> std::io::Result<()> {
    kwati_core::set_executable_bit(path)
}

/// Returns `true` when `app` is hidden (`NoDisplay=true`) yet explicitly registered as a handler.
pub fn is_likely_hidden_handler(app: &AppInfo) -> bool {
    kwati_core::is_likely_hidden_handler(&app.to_core())
}

/// Returns a subtle secondary label (`generic_name`, `id`, or executable name) when another
/// entry in `all` shares `app.name` (case-insensitive).
pub fn disambiguate_app_label(app: &AppInfo, all: &[AppInfo]) -> Option<String> {
    let target_name = app.name.trim().to_lowercase();
    let name_count = all
        .iter()
        .filter(|other| other.name.trim().to_lowercase() == target_name)
        .take(2)
        .count();
    if name_count < 2 {
        return None;
    }

    if let Some(generic) = app
        .generic_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let generic_lower = generic.to_lowercase();
        let generic_count = all
            .iter()
            .filter(|other| {
                other.name.trim().to_lowercase() == target_name
                    && other
                        .generic_name
                        .as_deref()
                        .map(|g| g.trim().to_lowercase())
                        .as_deref()
                        == Some(generic_lower.as_str())
            })
            .take(2)
            .count();
        if generic_count == 1 {
            return Some(generic.to_string());
        }
    }

    let id = app.id.trim();
    if !id.is_empty() {
        return Some(id.to_string());
    }

    let exec = app.executable.trim();
    if !exec.is_empty() {
        let tokens = split_exec_tokens(exec);
        let bin = tokens.first().map(String::as_str).unwrap_or(exec);
        let label = Path::new(bin)
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(bin);
        return Some(label.to_string());
    }

    None
}

/// Checks if an executable exists either as a path or in PATH.
pub fn which_in_path(bin: &str) -> bool {
    kwati_core::which_in_path(bin)
}

/// Launches a file or HTTP stream URL with the selected application.
///
/// Returns an error if the executable does not exist or fails to spawn.
pub fn launch_application(app: &AppInfo, path: &Path) -> std::io::Result<()> {
    // kwati_core::open_with expands %u/%U to file:// URIs for local paths, so HTTP stream URLs
    // must pass through without file:// rewriting.
    if path
        .to_str()
        .is_some_and(|s| s.starts_with("http://") || s.starts_with("https://"))
    {
        return launch_stream_url(app, path);
    }
    kwati_core::open_with(&app.to_core(), &[path])
}

fn launch_stream_url(app: &AppInfo, url: &Path) -> std::io::Result<()> {
    let exec = app.executable.trim();
    if exec.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "executable not specified",
        ));
    }

    let parts = split_exec_tokens(exec);
    let Some(bin_name) = parts.first() else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "executable not specified",
        ));
    };
    if !which_in_path(bin_name) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("Application executable '{bin_name}' not found"),
        ));
    }

    let mut cmd = std::process::Command::new(bin_name);
    let mut url_added = false;
    for arg in parts.iter().skip(1) {
        if arg == "%f" || arg == "%F" || arg == "%u" || arg == "%U" {
            cmd.arg(url);
            url_added = true;
        } else if !arg.starts_with('%') {
            cmd.arg(arg);
        }
    }
    if !url_added {
        cmd.arg(url);
    }

    crate::actions::spawn_detached(&mut cmd)
}

/// Launches a file with a custom command line or executable path.
pub fn launch_custom_command(command_line: &str, path: &Path) -> std::io::Result<()> {
    kwati_core::open_with_executable(command_line, &[path])
}
