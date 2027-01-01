//! Cross-platform discovery, association management, and launching of applications for local files.

use std::env;
use std::io;
use std::path::{Path, PathBuf};

/// How an application was matched to a queried file or MIME type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AppMatchKind {
    Default,
    Added,
    Exact,
    Alias,
    Subclass,
    #[default]
    Other,
}

impl AppMatchKind {
    #[cfg(target_os = "linux")]
    fn rank(self) -> u8 {
        match self {
            AppMatchKind::Default => 0,
            AppMatchKind::Added => 1,
            AppMatchKind::Exact => 2,
            AppMatchKind::Alias => 3,
            AppMatchKind::Subclass => 4,
            AppMatchKind::Other => 5,
        }
    }
}

/// Metadata for an application capable of opening a local file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppInfo {
    /// Platform identifier (`.desktop` ID on Linux, handler name/AUMID on Windows, `.app` bundle path on macOS).
    pub id: String,
    /// Human-readable application name.
    pub name: String,
    /// Launch command, executable, or `.app` bundle path.
    pub executable: String,
    /// Platform icon reference (freedesktop icon name/path on Linux, `"path,index"` on Windows, `.app` bundle path on macOS).
    pub icon: Option<String>,
    /// Whether this application is the system default for the queried file.
    pub is_default: bool,
    /// Whether the application is hidden from normal app menus (`NoDisplay=true` on Linux).
    pub no_display: bool,
    /// Whether the application expects a terminal (`Terminal=true` on Linux).
    pub terminal: bool,
    /// Optional generic application description (`GenericName` on Linux).
    pub generic_name: Option<String>,
    /// Optional tooltip/summary description (`Comment` on Linux).
    pub comment: Option<String>,
    /// How this application matched the queried file or MIME type.
    pub match_kind: AppMatchKind,
}

/// Resolved MIME information for a file, including bidirectional aliases, subclasses, and default status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MimeResolution {
    pub mime: String,
    pub aliases: Vec<String>,
    pub subclasses: Vec<String>,
    pub configured_default_id: Option<String>,
    pub configured_default_missing: bool,
}

/// Effective default application association entry from `mimeapps.list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MimeDefaultEntry {
    pub mime: String,
    pub desktop_id: String,
    pub app_name: Option<String>,
    pub executable: Option<String>,
    pub icon: Option<String>,
    pub missing: bool,
    pub source: PathBuf,
    pub candidate_count: usize,
}

/// Classification of a local executable-like file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExecutableKind {
    #[default]
    None,
    NativeBinary,
    Script,
    AppImage,
    DesktopEntry,
    WindowsExecutable,
}

/// Returns `true` when `app` has `NoDisplay=true` yet is explicitly registered for the queried
/// MIME type (or one of its aliases), such as `wine.desktop` for `.exe` files.
pub fn is_likely_hidden_handler(app: &AppInfo) -> bool {
    app.no_display
        && matches!(
            app.match_kind,
            AppMatchKind::Default | AppMatchKind::Added | AppMatchKind::Exact | AppMatchKind::Alias
        )
}

/// Lists applications registered to open local `path` (including directories as `inode/directory`
/// on Linux), ordered by match strength: `Default > Added > Exact > Alias > Subclass > Other`.
///
/// On Linux, `OnlyShowIn`/`NotShowIn` leave out the applications of other desktops, except those
/// that `mimeapps.list` names as the default or as an added association.
///
/// Returns an empty list when no registered application matches.
pub fn applications_for(path: &Path) -> Vec<AppInfo> {
    if path.as_os_str().is_empty() {
        return Vec::new();
    }

    #[cfg(target_os = "linux")]
    {
        linux::applications_for(path)
    }
    #[cfg(windows)]
    {
        windows::applications_for(path)
    }
    #[cfg(target_os = "macos")]
    {
        macos::applications_for(path)
    }
    #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
    {
        Vec::new()
    }
}

/// Lists applications registered to open `mime` (including bidirectional aliases and subclasses).
pub fn applications_for_mime(mime: &str) -> Vec<AppInfo> {
    if mime.trim().is_empty() {
        return Vec::new();
    }

    #[cfg(target_os = "linux")]
    {
        linux::applications_for_mime(mime)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = mime;
        Vec::new()
    }
}

/// Lists installed applications across XDG `applications/` directories.
///
/// Respects directory shadowing, `Hidden=true`, `OnlyShowIn`/`NotShowIn`, and `TryExec`.
/// Entries with `NoDisplay=true` are excluded unless `include_hidden` is `true`.
pub fn all_applications(include_hidden: bool) -> Vec<AppInfo> {
    #[cfg(target_os = "linux")]
    {
        linux::all_applications(include_hidden)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = include_hidden;
        Vec::new()
    }
}

/// Resolves a single desktop entry by its desktop ID (for example `org.gnome.TextEditor.desktop`).
pub fn resolve_desktop_entry_by_id(desktop_id: &str) -> Option<AppInfo> {
    if desktop_id.trim().is_empty() {
        return None;
    }

    #[cfg(target_os = "linux")]
    {
        linux::resolve_desktop_entry_by_id(desktop_id)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = desktop_id;
        None
    }
}

/// Detects the canonical MIME type for `path` (including `inode/directory` for directories on
/// Linux) using XDG `globs2`, aliases, fallback extensions, and content magic bytes for
/// extensionless or unknown files.
pub fn detect_mime_for_path(path: &Path) -> Option<String> {
    if path.as_os_str().is_empty() {
        return None;
    }

    #[cfg(target_os = "linux")]
    {
        linux::detect_mime_type(path)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        None
    }
}

/// Resolves MIME metadata, aliases, subclasses, and configured default status for `path`
/// (including directories as `inode/directory` on Linux).
pub fn resolve_mime_info(path: &Path) -> Option<MimeResolution> {
    if path.as_os_str().is_empty() {
        return None;
    }

    #[cfg(target_os = "linux")]
    {
        linux::resolve_mime_info(path)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        None
    }
}

/// Lists effective `[Default Applications]` entries across `mimeapps.list` in XDG precedence order.
pub fn list_default_associations() -> Vec<MimeDefaultEntry> {
    #[cfg(target_os = "linux")]
    {
        linux::list_default_associations()
    }
    #[cfg(not(target_os = "linux"))]
    {
        Vec::new()
    }
}

/// Sets `desktop_id` as the default application for `mime` in `mimeapps.list` (and any existing
/// `{desktop}-mimeapps.list` in `$XDG_CONFIG_HOME` that already overrides `mime`).
pub fn set_default_application(mime: &str, desktop_id: &str) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        linux::set_default_application(mime, desktop_id)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (mime, desktop_id);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "set_default_application is not supported on this platform",
        ))
    }
}

/// Removes the `[Default Applications]` entry for `mime` from user `mimeapps.list` files.
pub fn clear_default_application(mime: &str) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        linux::clear_default_application(mime)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = mime;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "clear_default_application is not supported on this platform",
        ))
    }
}

/// Adds `desktop_id` to `[Added Associations]` for `mime` and removes it from `[Removed Associations]`.
pub fn add_association(mime: &str, desktop_id: &str) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        linux::add_association(mime, desktop_id)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (mime, desktop_id);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "add_association is not supported on this platform",
        ))
    }
}

/// Removes `desktop_id` from `[Added Associations]` and `[Default Applications]` for `mime`,
/// and records it in `[Removed Associations]` when it originates from system/lower-precedence sources.
pub fn remove_association(mime: &str, desktop_id: &str) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        linux::remove_association(mime, desktop_id)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (mime, desktop_id);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "remove_association is not supported on this platform",
        ))
    }
}

/// Creates a custom `.desktop` entry in `$XDG_DATA_HOME/applications/kwati-custom-<slug>.desktop`
/// without overwriting existing files, optionally associating it with `mime`.
///
/// Returns the created desktop ID.
pub fn create_custom_desktop_entry(
    name: &str,
    exec: &str,
    mime: Option<&str>,
    terminal: bool,
) -> io::Result<String> {
    #[cfg(target_os = "linux")]
    {
        linux::create_custom_desktop_entry(name, exec, mime, terminal)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (name, exec, mime, terminal);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "create_custom_desktop_entry is not supported on this platform",
        ))
    }
}

/// Classifies whether `path` is an executable binary, script, AppImage, desktop entry, or Windows executable.
///
/// A program or script without the execute permission is classified too, so that callers can offer
/// to grant it: [`launch_executable`] refuses to run it until then.
pub fn executable_kind(path: &Path) -> ExecutableKind {
    if path.as_os_str().is_empty() || !path.is_file() {
        return ExecutableKind::None;
    }

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase());

    match ext.as_deref() {
        Some("exe") | Some("msi") => return ExecutableKind::WindowsExecutable,
        Some("appimage") => return ExecutableKind::AppImage,
        Some("desktop") => return ExecutableKind::DesktopEntry,
        _ => {}
    }

    let header = read_header_bytes(path, 512);
    if !is_executable_file(path) {
        return kind_without_exec_bit(&header);
    }

    if header.starts_with(b"#!") {
        return ExecutableKind::Script;
    }
    if header.starts_with(b"\x7fELF") || is_mach_o_magic(&header) {
        return ExecutableKind::NativeBinary;
    }
    if header.starts_with(b"MZ") {
        return ExecutableKind::WindowsExecutable;
    }
    if matches!(
        ext.as_deref(),
        Some("sh" | "bash" | "zsh" | "fish" | "dash" | "ksh" | "py" | "rb" | "pl" | "js")
    ) {
        return ExecutableKind::Script;
    }

    ExecutableKind::None
}

/// Launches `path` as an executable, `.desktop` entry, or inside a terminal emulator when `in_terminal` is `true`.
pub fn launch_executable(path: &Path, in_terminal: bool) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        linux::launch_executable(path, in_terminal)
    }
    #[cfg(windows)]
    {
        let _ = in_terminal;
        let path_str = path.to_string_lossy();
        windows::open_with_executable(&path_str, &[])
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = (path, in_terminal);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "launch_executable is not supported on this platform",
        ))
    }
}

/// Adds execute permission bits to `path` on Unix (respecting existing read bits for group/other).
pub fn set_executable_bit(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = std::fs::metadata(path)?;
        let mut perms = meta.permissions();
        let mode = perms.mode();
        let mut add = 0o100;
        if mode & 0o040 != 0 {
            add |= 0o010;
        }
        if mode & 0o004 != 0 {
            add |= 0o001;
        }
        perms.set_mode(mode | add);
        std::fs::set_permissions(path, perms)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

/// Launches `app` with `paths`.
///
/// Returns an error (such as [`io::ErrorKind::NotFound`]) if the application or executable no
/// longer exists or cannot be spawned, and never falls back to opening with the system default.
pub fn open_with(app: &AppInfo, paths: &[impl AsRef<Path>]) -> io::Result<()> {
    let path_refs: Vec<&Path> = paths.iter().map(AsRef::as_ref).collect();

    #[cfg(target_os = "linux")]
    {
        linux::open_with(app, &path_refs)
    }
    #[cfg(windows)]
    {
        windows::open_with(app, &path_refs)
    }
    #[cfg(target_os = "macos")]
    {
        macos::open_with(app, &path_refs)
    }
    #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
    {
        let _ = (app, path_refs);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "open_with is not supported on this platform",
        ))
    }
}

/// Launches `paths` using a custom executable path or command line.
///
/// Returns an error if `executable` is empty or cannot be found on disk or in `PATH`.
pub fn open_with_executable(executable: &str, paths: &[impl AsRef<Path>]) -> io::Result<()> {
    let path_refs: Vec<&Path> = paths.iter().map(AsRef::as_ref).collect();

    #[cfg(target_os = "linux")]
    {
        linux::open_with_executable(executable, &path_refs)
    }
    #[cfg(windows)]
    {
        windows::open_with_executable(executable, &path_refs)
    }
    #[cfg(target_os = "macos")]
    {
        macos::open_with_executable(executable, &path_refs)
    }
    #[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
    {
        let _ = (executable, path_refs);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "open_with_executable is not supported on this platform",
        ))
    }
}

/// Checks if an executable exists either as a file path or on `PATH` (and is executable on Unix).
pub fn which_in_path(bin: &str) -> bool {
    resolve_executable(bin).is_some()
}

pub(crate) fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = path.metadata() else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn read_header_bytes(path: &Path, limit: usize) -> Vec<u8> {
    use std::io::Read;
    let Ok(file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let mut buf = Vec::with_capacity(limit.min(4096));
    let _ = file.take(limit as u64).read_to_end(&mut buf);
    buf
}

/// Stricter than the check for files that have the execute permission, because libraries, object
/// files, and Rust sources that open with `#![...]` normally lack it and are not meant to run.
fn kind_without_exec_bit(header: &[u8]) -> ExecutableKind {
    if is_elf_program(header) {
        return ExecutableKind::NativeBinary;
    }
    let is_script = header
        .strip_prefix(b"#!")
        .is_some_and(|rest| rest.trim_ascii_start().starts_with(b"/"));
    if is_script {
        ExecutableKind::Script
    } else {
        ExecutableKind::None
    }
}

/// Whether `header` starts a little-endian ELF program. Position-independent programs share their
/// ELF type with shared libraries, and only the interpreter segment tells them apart.
fn is_elf_program(header: &[u8]) -> bool {
    const ET_EXEC: usize = 2;
    const ET_DYN: usize = 3;
    const PT_INTERP: usize = 3;

    let read = |offset: usize, len: usize| -> Option<usize> {
        let bytes = header.get(offset..offset.checked_add(len)?)?;
        Some(bytes.iter().rev().fold(0, |n, b| (n << 8) | *b as usize))
    };
    if !header.starts_with(b"\x7fELF") || read(5, 1) != Some(1) {
        return false;
    }
    let (table, entry_size, count) = match read(4, 1) {
        Some(1) => (read(28, 4), read(42, 2), read(44, 2)),
        Some(2) => (read(32, 8), read(54, 2), read(56, 2)),
        _ => return false,
    };
    match read(16, 2) {
        Some(ET_EXEC) => true,
        Some(ET_DYN) => {
            let (Some(table), Some(entry_size), Some(count)) = (table, entry_size, count) else {
                return false;
            };
            (0..count)
                .map_while(|ix| read(table.checked_add(ix * entry_size)?, 4))
                .any(|segment| segment == PT_INTERP)
        }
        _ => false,
    }
}

fn is_mach_o_magic(bytes: &[u8]) -> bool {
    if bytes.len() < 4 {
        return false;
    }
    matches!(
        [bytes[0], bytes[1], bytes[2], bytes[3]],
        [0xFE, 0xED, 0xFA, 0xCE]
            | [0xFE, 0xED, 0xFA, 0xCF]
            | [0xCE, 0xFA, 0xED, 0xFE]
            | [0xCF, 0xFA, 0xED, 0xFE]
            | [0xCA, 0xFE, 0xBA, 0xBE]
    )
}

pub(crate) fn resolve_executable(bin: &str) -> Option<PathBuf> {
    let bin = bin.trim();
    if bin.is_empty() {
        return None;
    }

    let path = Path::new(bin);
    let has_separator = bin.contains('/') || (cfg!(windows) && bin.contains('\\'));
    if has_separator {
        return is_executable_file(path).then(|| path.to_path_buf());
    }

    if is_executable_file(path) {
        return Some(path.to_path_buf());
    }

    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let candidate = dir.join(bin);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
        #[cfg(windows)]
        if path.extension().is_none() {
            let pathext = env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string());
            for ext in pathext.split(';').filter(|e| !e.is_empty()) {
                let with_ext = dir.join(format!("{bin}{ext}"));
                if is_executable_file(&with_ext) {
                    return Some(with_ext);
                }
            }
        }
    }

    None
}

/// Linux XDG MIME detection, `mimeapps.list` resolution/persistence, `.desktop` parsing, and launching.
#[cfg(target_os = "linux")]
mod linux {
    use std::collections::{HashMap, HashSet, VecDeque};
    use std::env;
    use std::ffi::OsString;
    use std::fs;
    use std::io::{self, Read, Write};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, OnceLock};
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::{
        executable_kind, is_executable_file, resolve_executable, which_in_path, AppInfo,
        AppMatchKind, ExecutableKind, MimeDefaultEntry, MimeResolution,
    };

    #[derive(Debug, Clone)]
    struct DesktopEntry {
        id: String,
        name: String,
        generic_name: Option<String>,
        comment: Option<String>,
        exec: String,
        icon: Option<String>,
        mimes: Vec<String>,
        no_display: bool,
        terminal: bool,
        shown_in_desktop: bool,
    }

    fn exec_basename_for_icon(exec: &str) -> Option<String> {
        let tokens = split_exec_tokens(exec);
        let first = tokens.first()?;
        let base = Path::new(first)
            .file_name()
            .and_then(|n| n.to_str())?
            .trim()
            .to_ascii_lowercase();
        if base.is_empty()
            || matches!(
                base.as_str(),
                "sh" | "bash"
                    | "zsh"
                    | "fish"
                    | "dash"
                    | "env"
                    | "python"
                    | "python2"
                    | "python3"
                    | "perl"
                    | "ruby"
                    | "node"
                    | "java"
                    | "wine"
                    | "wine64"
                    | "flatpak"
                    | "snap"
                    | "xdg-open"
                    | "gio"
                    | "true"
                    | "false"
                    | "echo"
                    | "cat"
            )
        {
            return None;
        }
        Some(base)
    }

    type ExecIconCacheKey = Vec<(PathBuf, Option<std::time::SystemTime>)>;
    type ExecIconCache = Option<(ExecIconCacheKey, HashMap<String, String>)>;

    /// Maps executable basenames (e.g. `code`, `qview`) to an `Icon=` from a matching `.desktop`
    /// entry so minimal user wrappers without `Icon=` (like `code-2.desktop`) reuse the real icon.
    fn fallback_icon_for_exec(exec: &str) -> Option<String> {
        let bin = exec_basename_for_icon(exec)?;
        let data_dirs = xdg_data_dirs();
        let key: ExecIconCacheKey = data_dirs
            .iter()
            .map(|dir| {
                let app_dir = dir.join("applications");
                let mtime = fs::metadata(&app_dir).ok().and_then(|m| m.modified().ok());
                (app_dir, mtime)
            })
            .collect();

        static CACHE: std::sync::OnceLock<std::sync::Mutex<ExecIconCache>> =
            std::sync::OnceLock::new();

        let mutex = CACHE.get_or_init(|| std::sync::Mutex::new(None));
        let mut guard = mutex.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((cached_key, map)) = guard.as_ref() {
            if cached_key == &key {
                return map.get(&bin).cloned();
            }
        }

        let mut preferred: HashMap<String, String> = HashMap::new();
        let mut hidden: HashMap<String, String> = HashMap::new();
        for (app_dir, _) in &key {
            let Ok(read_dir) = fs::read_dir(app_dir) else {
                continue;
            };
            for path in read_dir.flatten().map(|e| e.path()) {
                if path.extension().and_then(|e| e.to_str()) != Some("desktop") {
                    continue;
                }
                let Ok(content) = fs::read_to_string(&path) else {
                    continue;
                };
                let Some(id) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                let Some(Some(entry)) = parse_desktop_file(id.to_string(), &content) else {
                    continue;
                };
                if !entry.shown_in_desktop {
                    continue;
                }
                let Some(icon) = entry.icon.filter(|s| !s.trim().is_empty()) else {
                    continue;
                };
                let Some(entry_bin) = exec_basename_for_icon(&entry.exec) else {
                    continue;
                };
                if entry.no_display {
                    hidden.entry(entry_bin).or_insert(icon);
                } else {
                    preferred.entry(entry_bin).or_insert(icon);
                }
            }
        }
        for (k, v) in hidden {
            preferred.entry(k).or_insert(v);
        }
        let found = preferred.get(&bin).cloned();
        *guard = Some((key, preferred));
        found
    }

    impl DesktopEntry {
        fn into_app_info(self, is_default: bool, match_kind: AppMatchKind) -> AppInfo {
            let icon = self.icon.or_else(|| fallback_icon_for_exec(&self.exec));
            AppInfo {
                id: self.id,
                name: self.name,
                executable: self.exec,
                icon,
                is_default,
                no_display: self.no_display,
                terminal: self.terminal,
                generic_name: self.generic_name,
                comment: self.comment,
                match_kind,
            }
        }
    }

    #[derive(Debug, Default)]
    struct MimeAppsData {
        default_apps: HashMap<String, Vec<String>>,
        added: HashMap<String, Vec<String>>,
        removed: HashMap<String, Vec<String>>,
    }

    #[derive(Debug, Clone)]
    struct GlobRule {
        weight: u32,
        mime: String,
        pattern: String,
        case_sensitive: bool,
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct MimeDbKey {
        data_dirs: Vec<PathBuf>,
        files: Vec<(PathBuf, Option<SystemTime>, Option<u64>)>,
    }

    #[derive(Debug, Default)]
    struct MimeDb {
        globs: Vec<GlobRule>,
        alias_to_canon: HashMap<String, String>,
        alias_adj: HashMap<String, Vec<String>>,
        subclasses: HashMap<String, Vec<String>>,
    }

    const FALLBACK_TERMINALS: &[&str] = &[
        "xdg-terminal-exec",
        "x-terminal-emulator",
        "kitty",
        "alacritty",
        "foot",
        "wezterm",
        "gnome-terminal",
        "konsole",
        "xfce4-terminal",
        "xterm",
    ];

    /// Returns XDG data directories (`$XDG_DATA_HOME`, then `$XDG_DATA_DIRS`) in precedence order.
    fn xdg_data_dirs() -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        dirs.push(xdg_data_home());

        if let Some(data_dirs) = env::var_os("XDG_DATA_DIRS").filter(|v| !v.is_empty()) {
            dirs.extend(env::split_paths(&data_dirs));
        } else {
            dirs.push(PathBuf::from("/usr/local/share"));
            dirs.push(PathBuf::from("/usr/share"));
        }
        dirs
    }

    fn xdg_data_home() -> PathBuf {
        if let Some(home_data) = env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
            PathBuf::from(home_data)
        } else if let Some(home) = env::var_os("HOME").filter(|v| !v.is_empty()) {
            PathBuf::from(home).join(".local/share")
        } else {
            PathBuf::from(".local/share")
        }
    }

    fn xdg_config_home() -> PathBuf {
        if let Some(cfg_home) = env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            PathBuf::from(cfg_home)
        } else if let Some(home) = env::var_os("HOME").filter(|v| !v.is_empty()) {
            PathBuf::from(home).join(".config")
        } else {
            PathBuf::from(".config")
        }
    }

    /// Returns XDG config directories (`$XDG_CONFIG_HOME`, then `$XDG_CONFIG_DIRS`) in precedence order.
    fn xdg_config_dirs() -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        dirs.push(xdg_config_home());

        if let Some(cfg_dirs) = env::var_os("XDG_CONFIG_DIRS").filter(|v| !v.is_empty()) {
            dirs.extend(env::split_paths(&cfg_dirs));
        } else {
            dirs.push(PathBuf::from("/etc/xdg"));
        }
        dirs
    }

    /// Returns lowercased desktop names from `$XDG_CURRENT_DESKTOP`.
    fn current_desktops() -> Vec<String> {
        env::var("XDG_CURRENT_DESKTOP")
            .unwrap_or_default()
            .split(':')
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect()
    }

    /// Returns the active locale parsed from `LC_ALL`, `LC_MESSAGES`, or `LANG` (ignoring `C`/`POSIX`).
    fn current_locale() -> Option<LocaleSpec> {
        for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
            if let Ok(val) = env::var(var) {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    return LocaleSpec::parse(trimmed);
                }
            }
        }
        None
    }

    #[derive(Debug, Clone)]
    struct LocaleSpec {
        lang: String,
        country: Option<String>,
        modifier: Option<String>,
    }

    impl LocaleSpec {
        fn parse(raw: &str) -> Option<Self> {
            let trimmed = raw.trim();
            if trimmed.is_empty()
                || trimmed.eq_ignore_ascii_case("C")
                || trimmed.eq_ignore_ascii_case("POSIX")
            {
                return None;
            }
            // Strip optional .CODESET while preserving optional @MODIFIER.
            let (before_mod, modifier) = match trimmed.split_once('@') {
                Some((b, m)) => (
                    b,
                    (!m.trim().is_empty()).then(|| m.trim().to_ascii_lowercase()),
                ),
                None => (trimmed, None),
            };
            let base = before_mod.split('.').next().unwrap_or(before_mod).trim();
            if base.is_empty()
                || base.eq_ignore_ascii_case("C")
                || base.eq_ignore_ascii_case("POSIX")
            {
                return None;
            }
            let (lang, country) = match base.split_once('_') {
                Some((l, c)) => (
                    l.to_ascii_lowercase(),
                    (!c.is_empty()).then(|| c.to_ascii_lowercase()),
                ),
                None => (base.to_ascii_lowercase(), None),
            };
            Some(Self {
                lang,
                country,
                modifier,
            })
        }

        /// Returns a priority rank (0 = best exact match, 3 = language-only), or `None` if incompatible.
        fn match_rank(&self, key_locale: &str) -> Option<u8> {
            let key = key_locale.trim();
            let (before_mod, key_mod) = match key.split_once('@') {
                Some((b, m)) => (b, Some(m.to_ascii_lowercase())),
                None => (key, None),
            };
            let base = before_mod.split('.').next().unwrap_or(before_mod);
            let (key_lang, key_country) = match base.split_once('_') {
                Some((l, c)) => (l.to_ascii_lowercase(), Some(c.to_ascii_lowercase())),
                None => (base.to_ascii_lowercase(), None),
            };
            if key_lang != self.lang {
                return None;
            }
            match (key_country.as_deref(), key_mod.as_deref()) {
                (Some(kc), Some(km))
                    if self.country.as_deref() == Some(kc)
                        && self.modifier.as_deref() == Some(km) =>
                {
                    Some(0)
                }
                (Some(kc), None) if self.country.as_deref() == Some(kc) => Some(1),
                (None, Some(km)) if self.modifier.as_deref() == Some(km) => Some(2),
                (None, None) => Some(3),
                _ => None,
            }
        }
    }

    fn update_localized_field(
        slot: &mut Option<(u8, String)>,
        key: &str,
        base: &str,
        val: &str,
        locale: Option<&LocaleSpec>,
    ) -> bool {
        if key == base {
            if !val.is_empty() && slot.as_ref().is_none_or(|(r, _)| *r > 4) {
                *slot = Some((4, val.to_string()));
            }
            return true;
        }
        if let Some(rest) = key
            .strip_prefix(base)
            .and_then(|r| r.strip_prefix('['))
            .and_then(|r| r.strip_suffix(']'))
        {
            if let (Some(loc), false) = (locale, val.is_empty()) {
                if let Some(rank) = loc.match_rank(rest) {
                    if slot.as_ref().is_none_or(|(r, _)| rank < *r) {
                        *slot = Some((rank, val.to_string()));
                    }
                }
            }
            return true;
        }
        false
    }

    /// Ordered list of `mimeapps.list` paths per XDG MIME Apps Specification 1.0.1.
    fn mimeapps_list_paths() -> Vec<PathBuf> {
        let desktops = current_desktops();
        let cfg_dirs = xdg_config_dirs();
        let data_dirs = xdg_data_dirs();
        let mut out = Vec::new();

        for dir in &cfg_dirs {
            for desktop in &desktops {
                out.push(dir.join(format!("{desktop}-mimeapps.list")));
            }
            out.push(dir.join("mimeapps.list"));
        }
        for dir in &data_dirs {
            let app_dir = dir.join("applications");
            for desktop in &desktops {
                out.push(app_dir.join(format!("{desktop}-mimeapps.list")));
            }
            out.push(app_dir.join("mimeapps.list"));
        }
        out
    }

    fn user_mimeapps_path() -> PathBuf {
        xdg_config_home().join("mimeapps.list")
    }

    fn user_desktop_mimeapps_paths() -> Vec<PathBuf> {
        let cfg_home = xdg_config_home();
        current_desktops()
            .into_iter()
            .map(|d| cfg_home.join(format!("{d}-mimeapps.list")))
            .collect()
    }

    fn mime_db_key(data_dirs: &[PathBuf]) -> MimeDbKey {
        let mut files = Vec::with_capacity(data_dirs.len() * 3);
        for dir in data_dirs {
            for rel in ["mime/globs2", "mime/aliases", "mime/subclasses"] {
                let path = dir.join(rel);
                let (mtime, len) = match fs::metadata(&path) {
                    Ok(meta) => (meta.modified().ok(), Some(meta.len())),
                    Err(_) => (None, None),
                };
                files.push((path, mtime, len));
            }
        }
        MimeDbKey {
            data_dirs: data_dirs.to_vec(),
            files,
        }
    }

    fn load_mime_db(data_dirs: &[PathBuf]) -> Arc<MimeDb> {
        type MimeDbCache = Mutex<Option<(MimeDbKey, Arc<MimeDb>)>>;
        static CACHE: OnceLock<MimeDbCache> = OnceLock::new();
        let key = mime_db_key(data_dirs);
        let cache = CACHE.get_or_init(|| Mutex::new(None));
        if let Ok(guard) = cache.lock() {
            if let Some((ref cached_key, ref db)) = *guard {
                if *cached_key == key {
                    return Arc::clone(db);
                }
            }
        }

        let mut db = MimeDb::default();
        for dir in data_dirs {
            if let Ok(content) = fs::read_to_string(dir.join("mime/globs2")) {
                for line in content.lines() {
                    let line = line.trim();
                    if line.is_empty() || line.starts_with('#') {
                        continue;
                    }
                    let mut parts = line.split(':');
                    let (Some(weight_str), Some(mime), Some(pattern)) =
                        (parts.next(), parts.next(), parts.next())
                    else {
                        continue;
                    };
                    let flags = parts.next().unwrap_or("");
                    if pattern == "__NOGLOBS__" {
                        continue;
                    }
                    let Ok(weight) = weight_str.parse::<u32>() else {
                        continue;
                    };
                    db.globs.push(GlobRule {
                        weight,
                        mime: mime.to_ascii_lowercase(),
                        pattern: pattern.to_string(),
                        case_sensitive: flags.split(',').any(|f| f == "cs"),
                    });
                }
            }

            if let Ok(content) = fs::read_to_string(dir.join("mime/aliases")) {
                for line in content.lines() {
                    let line = line.trim();
                    if line.is_empty() || line.starts_with('#') {
                        continue;
                    }
                    let mut parts = line.split_whitespace();
                    if let (Some(alias), Some(canon)) = (parts.next(), parts.next()) {
                        let alias = alias.to_ascii_lowercase();
                        let canon = canon.to_ascii_lowercase();
                        if alias == canon {
                            continue;
                        }
                        db.alias_to_canon
                            .entry(alias.clone())
                            .or_insert_with(|| canon.clone());
                        let adj_a = db.alias_adj.entry(alias.clone()).or_default();
                        if !adj_a.contains(&canon) {
                            adj_a.push(canon.clone());
                        }
                        let adj_c = db.alias_adj.entry(canon).or_default();
                        if !adj_c.contains(&alias) {
                            adj_c.push(alias);
                        }
                    }
                }
            }

            if let Ok(content) = fs::read_to_string(dir.join("mime/subclasses")) {
                for line in content.lines() {
                    let line = line.trim();
                    if line.is_empty() || line.starts_with('#') {
                        continue;
                    }
                    let mut parts = line.split_whitespace();
                    if let (Some(child), Some(parent)) = (parts.next(), parts.next()) {
                        let child = child.to_ascii_lowercase();
                        let parent = parent.to_ascii_lowercase();
                        if child == parent {
                            continue;
                        }
                        let list = db.subclasses.entry(child).or_default();
                        if !list.contains(&parent) {
                            list.push(parent);
                        }
                    }
                }
            }
        }

        let arc = Arc::new(db);
        if let Ok(mut guard) = cache.lock() {
            *guard = Some((key, Arc::clone(&arc)));
        }
        arc
    }

    impl MimeDb {
        fn canonicalize(&self, mime: &str) -> String {
            let mut cur = mime.trim().to_ascii_lowercase();
            let mut visited = HashSet::new();
            visited.insert(cur.clone());
            while let Some(next) = self.alias_to_canon.get(&cur) {
                if !visited.insert(next.clone()) {
                    break;
                }
                cur = next.clone();
            }
            cur
        }

        /// Expands all equivalent MIME types reachable bidirectionally through `mime/aliases`,
        /// excluding `canonical` itself.
        fn expand_aliases(&self, canonical: &str) -> Vec<String> {
            let mut visited = HashSet::new();
            let mut queue = VecDeque::new();
            let mut out = Vec::new();
            visited.insert(canonical.to_string());
            queue.push_back(canonical.to_string());
            while let Some(cur) = queue.pop_front() {
                if let Some(neighbors) = self.alias_adj.get(&cur) {
                    for n in neighbors {
                        if visited.insert(n.clone()) {
                            out.push(n.clone());
                            queue.push_back(n.clone());
                        }
                    }
                }
            }
            out
        }

        /// Expands ancestor MIME types via BFS over `mime/subclasses` (cycle-safe),
        /// starting from `canonical` and its `aliases`, and also following aliases of ancestors.
        fn expand_subclasses(&self, canonical: &str, aliases: &[String]) -> Vec<String> {
            let mut exact_and_aliases: HashSet<String> = HashSet::new();
            exact_and_aliases.insert(canonical.to_string());
            for a in aliases {
                exact_and_aliases.insert(a.clone());
            }

            let mut visited = exact_and_aliases.clone();
            let mut queue: VecDeque<String> = VecDeque::new();
            queue.push_back(canonical.to_string());
            for a in aliases {
                queue.push_back(a.clone());
            }

            let mut out = Vec::new();
            while let Some(cur) = queue.pop_front() {
                if let Some(parents) = self.subclasses.get(&cur) {
                    for parent in parents {
                        let parent_canon = self.canonicalize(parent);
                        for candidate in std::iter::once(parent_canon.clone())
                            .chain(std::iter::once(parent.clone()))
                            .chain(self.expand_aliases(&parent_canon))
                        {
                            if visited.insert(candidate.clone()) {
                                out.push(candidate.clone());
                                queue.push_back(candidate);
                            }
                        }
                    }
                }
            }
            out
        }

        fn match_globs(&self, file_name: &str) -> Option<String> {
            let mut best: Option<(u32, usize, &str)> = None;
            for rule in &self.globs {
                if glob_matches(&rule.pattern, file_name, rule.case_sensitive) {
                    let specificity = rule.pattern.len();
                    let replace = match best {
                        None => true,
                        Some((bw, bs, _)) => (rule.weight, specificity) > (bw, bs),
                    };
                    if replace {
                        best = Some((rule.weight, specificity, rule.mime.as_str()));
                    }
                }
            }
            best.map(|(_, _, m)| m.to_string())
        }
    }

    /// Detects the canonical MIME type for `path` (`inode/directory` for directories, otherwise
    /// cached XDG `mime/globs2` and `mime/aliases`, falling back to common extensions and then
    /// content magic bytes).
    pub(super) fn detect_mime_type(path: &Path) -> Option<String> {
        if path.is_dir() {
            return Some("inode/directory".to_string());
        }
        let data_dirs = xdg_data_dirs();
        let db = load_mime_db(&data_dirs);

        let raw_mime = path
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|name| db.match_globs(name))
            .or_else(|| fallback_mime_for_extension(path))
            .or_else(|| detect_mime_by_content(path))?;

        Some(db.canonicalize(&raw_mime))
    }

    fn detect_mime_by_content(path: &Path) -> Option<String> {
        if !path.is_file() {
            return None;
        }
        const SAMPLE_LIMIT: usize = 4096;
        let file = fs::File::open(path).ok()?;
        let mut buf = Vec::with_capacity(SAMPLE_LIMIT);
        file.take((SAMPLE_LIMIT + 1) as u64)
            .read_to_end(&mut buf)
            .ok()?;
        if buf.is_empty() {
            return None;
        }
        let truncated = buf.len() > SAMPLE_LIMIT;
        if truncated {
            buf.truncate(SAMPLE_LIMIT);
        }

        let mime = detect_mime_from_bytes(&buf, !truncated)?;
        Some(mime.to_string())
    }

    fn detect_mime_from_bytes(buf: &[u8], is_complete: bool) -> Option<&'static str> {
        if buf.is_empty() {
            return None;
        }
        if buf.starts_with(b"MZ") {
            return Some("application/x-msdownload");
        }
        if buf.starts_with(b"\x7fELF") {
            return Some("application/x-executable");
        }
        if buf.starts_with(b"%PDF-") {
            return Some("application/pdf");
        }
        if buf.starts_with(b"\x89PNG\r\n\x1a\n") {
            return Some("image/png");
        }
        if buf.starts_with(b"\xff\xd8\xff") {
            return Some("image/jpeg");
        }
        if buf.starts_with(b"GIF87a") || buf.starts_with(b"GIF89a") {
            return Some("image/gif");
        }
        if buf.len() >= 12 && &buf[0..4] == b"RIFF" && &buf[8..12] == b"WEBP" {
            return Some("image/webp");
        }
        if buf.starts_with(b"#!") {
            let first_line = buf
                .split(|&b| b == b'\n')
                .next()
                .and_then(|l| std::str::from_utf8(l).ok())
                .unwrap_or("")
                .to_ascii_lowercase();
            if first_line.contains("python") {
                return Some("text/x-python");
            }
            return Some("text/x-shellscript");
        }

        if buf.contains(&0) {
            return None;
        }

        // Validate UTF-8, allowing an incomplete multi-byte sequence at the sample boundary.
        let text = match std::str::from_utf8(buf) {
            Ok(s) => s,
            Err(err) if !is_complete && err.error_len().is_none() => {
                std::str::from_utf8(&buf[..err.valid_up_to()]).ok()?
            }
            Err(_) => return None,
        };

        let trimmed = text.trim_start_matches('\u{feff}').trim_start();
        let lower_prefix: String = trimmed
            .chars()
            .take(512)
            .collect::<String>()
            .to_ascii_lowercase();
        if lower_prefix.starts_with("<svg")
            || (lower_prefix.starts_with("<?xml") && lower_prefix.contains("<svg"))
        {
            return Some("image/svg+xml");
        }
        if is_complete
            && (trimmed.starts_with('{') || trimmed.starts_with('['))
            && serde_json::from_str::<serde_json::Value>(trimmed).is_ok()
        {
            return Some("application/json");
        }
        Some("text/plain")
    }

    fn glob_matches(pattern: &str, name: &str, case_sensitive: bool) -> bool {
        wildcard_match(pattern.as_bytes(), name.as_bytes(), !case_sensitive)
    }

    fn wildcard_match(pat: &[u8], text: &[u8], ignore_ascii_case: bool) -> bool {
        if let Some(suffix) = pat.strip_prefix(b"*") {
            if !suffix.contains(&b'*') && !suffix.contains(&b'?') && !suffix.contains(&b'[') {
                return if ignore_ascii_case {
                    text.len() >= suffix.len()
                        && text[text.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
                } else {
                    text.ends_with(suffix)
                };
            }
        }
        let eq = |a: u8, b: u8| {
            if ignore_ascii_case {
                a.eq_ignore_ascii_case(&b)
            } else {
                a == b
            }
        };
        let (mut pi, mut ti) = (0, 0);
        let (mut star, mut match_ti) = (None, 0);
        while ti < text.len() {
            if pi < pat.len() && (pat[pi] == b'?' || eq(pat[pi], text[ti])) {
                pi += 1;
                ti += 1;
            } else if pi < pat.len() && pat[pi] == b'*' {
                star = Some(pi);
                pi += 1;
                match_ti = ti;
            } else if let Some(s) = star {
                pi = s + 1;
                match_ti += 1;
                ti = match_ti;
            } else {
                return false;
            }
        }
        while pi < pat.len() && pat[pi] == b'*' {
            pi += 1;
        }
        pi == pat.len()
    }

    fn fallback_mime_for_extension(path: &Path) -> Option<String> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        let mime = match ext.as_str() {
            "txt" | "log" | "csv" => "text/plain",
            "md" => "text/markdown",
            "rs" => "text/rust",
            "json" => "application/json",
            "html" | "htm" => "text/html",
            "png" => "image/png",
            "jpg" | "jpeg" => "image/jpeg",
            "svg" => "image/svg+xml",
            "webp" => "image/webp",
            "gif" => "image/gif",
            "pdf" => "application/pdf",
            "exe" | "dll" => "application/x-msdownload",
            "msi" => "application/x-msi",
            "sh" => "text/x-shellscript",
            "py" => "text/x-python",
            "desktop" => "application/x-desktop",
            "appimage" => "application/vnd.appimage",
            _ => return None,
        };
        Some(mime.to_string())
    }

    /// Parses a `mimeapps.list` file into its three sections.
    fn parse_mimeapps_file(content: &str) -> MimeAppsData {
        #[derive(Copy, Clone, PartialEq, Eq)]
        enum Section {
            None,
            Default,
            Added,
            Removed,
        }

        let mut data = MimeAppsData::default();
        let mut section = Section::None;

        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                section = match trimmed {
                    "[Default Applications]" => Section::Default,
                    "[Added Associations]" => Section::Added,
                    "[Removed Associations]" => Section::Removed,
                    _ => Section::None,
                };
                continue;
            }
            if section == Section::None {
                continue;
            }
            let Some((mime, list)) = trimmed.split_once('=') else {
                continue;
            };
            let mime = mime.trim().to_ascii_lowercase();
            let ids: Vec<String> = list
                .split(';')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .collect();
            if ids.is_empty() {
                continue;
            }
            let map = match section {
                Section::Default => &mut data.default_apps,
                Section::Added => &mut data.added,
                Section::Removed => &mut data.removed,
                Section::None => unreachable!(),
            };
            map.entry(mime).or_default().extend(ids);
        }
        data
    }

    fn parse_desktop_list(val: &str) -> Vec<String> {
        val.split(';')
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect()
    }

    /// Whether `OnlyShowIn`/`NotShowIn` let an entry be listed in `desktops`, where the first
    /// desktop named by either key decides.
    fn is_shown_in(
        desktops: &[String],
        only_show_in: Option<&[String]>,
        not_show_in: &[String],
    ) -> bool {
        for desktop in desktops {
            if only_show_in.is_some_and(|only| only.contains(desktop)) {
                return true;
            }
            if not_show_in.contains(desktop) {
                return false;
            }
        }
        only_show_in.is_none()
    }

    /// Parses a `.desktop` file `[Desktop Entry]` section.
    ///
    /// Returns `Some(None)` if `Hidden=true` (so the caller masks lower-precedence entries with the
    /// same desktop ID), `None` if invalid or `TryExec` is missing, or `Some(Some(entry))`.
    ///
    /// `OnlyShowIn`/`NotShowIn` only say where an entry is listed, so they are left in
    /// `shown_in_desktop` for the caller: an application the user chose still opens its files.
    fn parse_desktop_file(id: String, content: &str) -> Option<Option<DesktopEntry>> {
        let locale = current_locale();
        let desktops = current_desktops();
        parse_desktop_file_with_env(id, content, locale.as_ref(), &desktops)
    }

    fn parse_desktop_file_with_env(
        id: String,
        content: &str,
        locale: Option<&LocaleSpec>,
        desktops: &[String],
    ) -> Option<Option<DesktopEntry>> {
        let mut in_entry = false;
        let mut entry_type: Option<String> = None;
        let mut name: Option<(u8, String)> = None;
        let mut generic_name: Option<(u8, String)> = None;
        let mut comment: Option<(u8, String)> = None;
        let mut exec: Option<String> = None;
        let mut try_exec: Option<String> = None;
        let mut icon: Option<String> = None;
        let mut mimes = Vec::new();
        let mut only_show_in: Option<Vec<String>> = None;
        let mut not_show_in: Vec<String> = Vec::new();
        let mut hidden = false;
        let mut no_display = false;
        let mut terminal = false;

        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if trimmed.starts_with('[') {
                in_entry = trimmed == "[Desktop Entry]";
                continue;
            }
            if !in_entry {
                continue;
            }
            let Some((key, val)) = trimmed.split_once('=') else {
                continue;
            };
            let key = key.trim();
            let val = val.trim();

            if update_localized_field(&mut name, key, "Name", val, locale) {
                continue;
            }
            if update_localized_field(&mut generic_name, key, "GenericName", val, locale) {
                continue;
            }
            if update_localized_field(&mut comment, key, "Comment", val, locale) {
                continue;
            }

            match key {
                "Type" => entry_type = Some(val.to_string()),
                "Exec" if exec.is_none() => exec = Some(val.to_string()),
                "TryExec" if try_exec.is_none() => try_exec = Some(val.to_string()),
                "Icon" if icon.is_none() => icon = Some(val.to_string()),
                "Hidden" => hidden = val.eq_ignore_ascii_case("true"),
                "NoDisplay" => no_display = val.eq_ignore_ascii_case("true"),
                "Terminal" => terminal = val.eq_ignore_ascii_case("true"),
                "OnlyShowIn" => only_show_in = Some(parse_desktop_list(val)),
                "NotShowIn" => not_show_in = parse_desktop_list(val),
                "MimeType" => {
                    for m in val.split(';') {
                        let m = m.trim().to_ascii_lowercase();
                        if !m.is_empty() {
                            mimes.push(m);
                        }
                    }
                }
                _ => {}
            }
        }

        if hidden {
            return Some(None);
        }
        if entry_type.as_deref() != Some("Application") {
            return None;
        }
        if let Some(ref te) = try_exec {
            if !which_in_path(te) {
                return None;
            }
        }

        let name = name.map(|(_, v)| v)?;
        let exec = exec?;
        Some(Some(DesktopEntry {
            id,
            name,
            generic_name: generic_name.map(|(_, v)| v),
            comment: comment.map(|(_, v)| v),
            exec,
            icon,
            mimes,
            no_display,
            terminal,
            shown_in_desktop: is_shown_in(desktops, only_show_in.as_deref(), &not_show_in),
        }))
    }

    /// Resolves a single desktop ID across `data_dirs` in precedence order, respecting XDG
    /// desktop-ID shadowing (including `Hidden=true` and subdirectory `-` mapping).
    /// Returns `true` if a file for `desktop_id` was found in `data_dirs`.
    fn resolve_desktop_entry(
        desktop_id: &str,
        data_dirs: &[PathBuf],
        seen_ids: &mut HashSet<String>,
        entries: &mut HashMap<String, DesktopEntry>,
    ) -> bool {
        if seen_ids.contains(desktop_id) {
            return true;
        }
        for data_dir in data_dirs {
            let app_dir = data_dir.join("applications");
            let content = fs::read_to_string(app_dir.join(desktop_id))
                .ok()
                .or_else(|| read_hyphenated_desktop(&app_dir, desktop_id));
            if let Some(content) = content {
                seen_ids.insert(desktop_id.to_string());
                if let Some(Some(entry)) = parse_desktop_file(desktop_id.to_string(), &content) {
                    entries.insert(desktop_id.to_string(), entry);
                }
                return true;
            }
        }
        false
    }

    fn read_hyphenated_desktop(app_dir: &Path, desktop_id: &str) -> Option<String> {
        let mut start = 0;
        while let Some(rel_idx) = desktop_id[start..].find('-') {
            let split_at = start + rel_idx;
            let mut candidate = app_dir.to_path_buf();
            let prefix = &desktop_id[..split_at];
            let rest = &desktop_id[split_at + 1..];
            for segment in prefix.split('-') {
                candidate.push(segment);
            }
            candidate.push(rest);
            if let Ok(content) = fs::read_to_string(&candidate) {
                return Some(content);
            }
            start = split_at + 1;
        }
        None
    }

    fn collect_desktop_dir(
        root: &Path,
        dir: &Path,
        higher_data_dirs: &[PathBuf],
        seen_ids: &mut HashSet<String>,
        entries: &mut HashMap<String, DesktopEntry>,
    ) {
        let Ok(read_dir) = fs::read_dir(dir) else {
            return;
        };
        let mut dir_entries: Vec<PathBuf> = read_dir.flatten().map(|e| e.path()).collect();
        dir_entries.sort();

        for path in dir_entries {
            if path.is_dir() {
                collect_desktop_dir(root, &path, higher_data_dirs, seen_ids, entries);
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("desktop") {
                continue;
            }
            let Ok(rel) = path.strip_prefix(root) else {
                continue;
            };
            let desktop_id = rel
                .components()
                .filter_map(|c| c.as_os_str().to_str())
                .collect::<Vec<_>>()
                .join("-");

            if seen_ids.contains(&desktop_id) {
                continue;
            }
            if !higher_data_dirs.is_empty()
                && resolve_desktop_entry(&desktop_id, higher_data_dirs, seen_ids, entries)
            {
                continue;
            }
            let Ok(content) = fs::read_to_string(&path) else {
                continue;
            };
            seen_ids.insert(desktop_id.clone());
            if let Some(Some(entry)) = parse_desktop_file(desktop_id.clone(), &content) {
                entries.insert(desktop_id, entry);
            }
        }
    }

    /// Reads all `[MIME Cache]` entries for the requested `mimes` (or all MIMEs if `filter` is `None`).
    fn parse_mimeinfo_cache_multi(
        content: &str,
        filter: Option<&HashSet<String>>,
    ) -> HashMap<String, Vec<String>> {
        let mut out: HashMap<String, Vec<String>> = HashMap::new();
        let mut in_cache = false;
        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with('[') {
                in_cache = trimmed == "[MIME Cache]";
                continue;
            }
            if !in_cache {
                continue;
            }
            if let Some((m, val)) = trimmed.split_once('=') {
                let mime = m.trim().to_ascii_lowercase();
                if let Some(allowed) = filter {
                    if !allowed.contains(&mime) {
                        continue;
                    }
                }
                let list = out.entry(mime).or_default();
                for id in val.split(';').map(str::trim).filter(|s| !s.is_empty()) {
                    list.push(id.to_string());
                }
            }
        }
        out
    }

    struct ResolvedMimeApps {
        apps: Vec<AppInfo>,
        configured_default_id: Option<String>,
        configured_default_missing: bool,
    }

    struct MimeLookupCtx<'a> {
        data_dirs: &'a [PathBuf],
        parsed_mimeapps: &'a [MimeAppsData],
        mimeinfo_caches: &'a [HashMap<String, Vec<String>>],
    }

    fn resolve_for_mime_context(
        canonical_mime: &str,
        aliases: &[String],
        subclasses: &[String],
        ctx: &MimeLookupCtx<'_>,
        seen_ids: &mut HashSet<String>,
        entries: &mut HashMap<String, DesktopEntry>,
    ) -> ResolvedMimeApps {
        let MimeLookupCtx {
            data_dirs,
            parsed_mimeapps,
            mimeinfo_caches,
        } = *ctx;
        let mut mime_priority: Vec<(&str, AppMatchKind)> = Vec::new();
        mime_priority.push((canonical_mime, AppMatchKind::Exact));
        for a in aliases {
            mime_priority.push((a.as_str(), AppMatchKind::Alias));
        }
        for s in subclasses {
            mime_priority.push((s.as_str(), AppMatchKind::Subclass));
        }

        let mut candidate_ids: Vec<String> = Vec::new();
        let mut candidate_seen: HashSet<String> = HashSet::new();

        for parsed in parsed_mimeapps {
            for &(m, _) in &mime_priority {
                for id in parsed
                    .default_apps
                    .get(m)
                    .into_iter()
                    .flatten()
                    .chain(parsed.added.get(m).into_iter().flatten())
                {
                    if candidate_seen.insert(id.clone()) {
                        candidate_ids.push(id.clone());
                    }
                }
            }
        }

        for cache_map in mimeinfo_caches {
            for &(m, _) in &mime_priority {
                if let Some(ids) = cache_map.get(m) {
                    for id in ids {
                        if candidate_seen.insert(id.clone()) {
                            candidate_ids.push(id.clone());
                        }
                    }
                }
            }
        }

        for id in &candidate_ids {
            let _ = resolve_desktop_entry(id, data_dirs, seen_ids, entries);
        }

        let mut configured_default_id: Option<String> = None;
        let mut configured_default_missing = false;
        let mut active_default: Option<String> = None;
        let mut added_order: HashMap<String, usize> = HashMap::new();
        let mut next_added = 0usize;
        let mut removed: HashSet<String> = HashSet::new();
        let mut match_kinds: HashMap<String, AppMatchKind> = HashMap::new();

        let record_kind =
            |kinds: &mut HashMap<String, AppMatchKind>, id: &str, kind: AppMatchKind| {
                kinds
                    .entry(id.to_string())
                    .and_modify(|existing| {
                        if kind.rank() < existing.rank() {
                            *existing = kind;
                        }
                    })
                    .or_insert(kind);
            };

        for parsed in parsed_mimeapps {
            // Check defaults in priority order: exact, then alias, then subclass.
            if active_default.is_none() {
                for &(m, mkind) in &mime_priority {
                    if let Some(defs) = parsed.default_apps.get(m) {
                        for id in defs {
                            if removed.contains(id) {
                                continue;
                            }
                            if configured_default_id.is_none()
                                && matches!(mkind, AppMatchKind::Exact | AppMatchKind::Alias)
                            {
                                configured_default_id = Some(id.clone());
                                configured_default_missing = !entries.contains_key(id);
                            }
                            if entries.contains_key(id) {
                                active_default = Some(id.clone());
                                break;
                            }
                        }
                    }
                    if active_default.is_some() {
                        break;
                    }
                }
            }

            for &(m, _) in &mime_priority {
                if let Some(added) = parsed.added.get(m) {
                    for id in added {
                        if !removed.contains(id) && entries.contains_key(id) {
                            added_order.entry(id.clone()).or_insert_with(|| {
                                let idx = next_added;
                                next_added += 1;
                                idx
                            });
                            record_kind(&mut match_kinds, id, AppMatchKind::Added);
                        }
                    }
                }
            }

            for &(m, _) in &mime_priority {
                if let Some(rems) = parsed.removed.get(m) {
                    for id in rems {
                        removed.insert(id.clone());
                    }
                }
            }
        }

        for cache_map in mimeinfo_caches {
            for &(m, mkind) in &mime_priority {
                if let Some(ids) = cache_map.get(m) {
                    for id in ids {
                        if !removed.contains(id) && entries.contains_key(id) {
                            record_kind(&mut match_kinds, id, mkind);
                        }
                    }
                }
            }
        }

        // Supplement from .desktop MimeType= lines discovered in uncached directories.
        let mime_rank_map: HashMap<&str, AppMatchKind> = mime_priority.iter().copied().collect();
        for entry in entries.values() {
            if removed.contains(&entry.id) {
                continue;
            }
            for m in &entry.mimes {
                if let Some(&mkind) = mime_rank_map.get(m.as_str()) {
                    record_kind(&mut match_kinds, &entry.id, mkind);
                }
            }
        }

        if let Some(ref def_id) = active_default {
            record_kind(&mut match_kinds, def_id, AppMatchKind::Default);
        }

        let mut apps: Vec<AppInfo> = match_kinds
            .into_iter()
            .filter_map(|(id, kind)| {
                if kind != AppMatchKind::Default && removed.contains(&id) {
                    return None;
                }
                let entry = entries.get(&id)?.clone();
                let is_listed_in_mimeapps =
                    matches!(kind, AppMatchKind::Default | AppMatchKind::Added);
                if !entry.shown_in_desktop && !is_listed_in_mimeapps {
                    return None;
                }
                let is_default = active_default.as_deref() == Some(id.as_str());
                Some(entry.into_app_info(is_default, kind))
            })
            .collect();

        apps.sort_by(|a, b| {
            a.match_kind
                .rank()
                .cmp(&b.match_kind.rank())
                .then_with(|| {
                    if a.match_kind == AppMatchKind::Added {
                        added_order
                            .get(&a.id)
                            .unwrap_or(&usize::MAX)
                            .cmp(added_order.get(&b.id).unwrap_or(&usize::MAX))
                    } else {
                        std::cmp::Ordering::Equal
                    }
                })
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                .then_with(|| a.id.cmp(&b.id))
        });

        ResolvedMimeApps {
            apps,
            configured_default_id,
            configured_default_missing,
        }
    }

    fn resolve_mime_apps(mime: &str) -> (String, Vec<String>, Vec<String>, ResolvedMimeApps) {
        let data_dirs = xdg_data_dirs();
        let db = load_mime_db(&data_dirs);
        let canonical = db.canonicalize(mime);
        let aliases = db.expand_aliases(&canonical);
        let subclasses = db.expand_subclasses(&canonical, &aliases);

        let mut target_set: HashSet<String> = HashSet::new();
        target_set.insert(canonical.clone());
        target_set.extend(aliases.iter().cloned());
        target_set.extend(subclasses.iter().cloned());

        let parsed_mimeapps: Vec<MimeAppsData> = mimeapps_list_paths()
            .into_iter()
            .filter_map(|p| fs::read_to_string(p).ok())
            .map(|c| parse_mimeapps_file(&c))
            .collect();

        let mut seen_ids = HashSet::new();
        let mut entries = HashMap::new();
        let mut mimeinfo_caches = Vec::new();

        for (dir_ix, data_dir) in data_dirs.iter().enumerate() {
            let app_dir = data_dir.join("applications");
            if !app_dir.is_dir() {
                continue;
            }
            let cache_path = app_dir.join("mimeinfo.cache");
            if let Ok(cache_content) = fs::read_to_string(&cache_path) {
                mimeinfo_caches.push(parse_mimeinfo_cache_multi(
                    &cache_content,
                    Some(&target_set),
                ));
            } else {
                collect_desktop_dir(
                    &app_dir,
                    &app_dir,
                    &data_dirs[..dir_ix],
                    &mut seen_ids,
                    &mut entries,
                );
            }
        }

        let ctx = MimeLookupCtx {
            data_dirs: &data_dirs,
            parsed_mimeapps: &parsed_mimeapps,
            mimeinfo_caches: &mimeinfo_caches,
        };
        let resolved = resolve_for_mime_context(
            &canonical,
            &aliases,
            &subclasses,
            &ctx,
            &mut seen_ids,
            &mut entries,
        );
        (canonical, aliases, subclasses, resolved)
    }

    pub(super) fn applications_for(path: &Path) -> Vec<AppInfo> {
        let Some(mime) = detect_mime_type(path) else {
            return Vec::new();
        };
        let (_, _, _, resolved) = resolve_mime_apps(&mime);
        resolved.apps
    }

    pub(super) fn applications_for_mime(mime: &str) -> Vec<AppInfo> {
        let (_, _, _, resolved) = resolve_mime_apps(mime);
        resolved.apps
    }

    pub(super) fn resolve_mime_info(path: &Path) -> Option<MimeResolution> {
        let mime = detect_mime_type(path)?;
        let (canonical, aliases, subclasses, resolved) = resolve_mime_apps(&mime);
        Some(MimeResolution {
            mime: canonical,
            aliases,
            subclasses,
            configured_default_id: resolved.configured_default_id,
            configured_default_missing: resolved.configured_default_missing,
        })
    }

    pub(super) fn all_applications(include_hidden: bool) -> Vec<AppInfo> {
        let data_dirs = xdg_data_dirs();
        let mut seen_ids = HashSet::new();
        let mut entries = HashMap::new();
        for (dir_ix, data_dir) in data_dirs.iter().enumerate() {
            let app_dir = data_dir.join("applications");
            if app_dir.is_dir() {
                collect_desktop_dir(
                    &app_dir,
                    &app_dir,
                    &data_dirs[..dir_ix],
                    &mut seen_ids,
                    &mut entries,
                );
            }
        }
        let mut apps: Vec<AppInfo> = entries
            .into_values()
            .filter(|e| e.shown_in_desktop && (include_hidden || !e.no_display))
            .map(|e| e.into_app_info(false, AppMatchKind::Other))
            .collect();
        apps.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then_with(|| a.id.cmp(&b.id))
        });
        apps
    }

    pub(super) fn resolve_desktop_entry_by_id(desktop_id: &str) -> Option<AppInfo> {
        let data_dirs = xdg_data_dirs();
        let mut seen_ids = HashSet::new();
        let mut entries = HashMap::new();
        let _ = resolve_desktop_entry(desktop_id.trim(), &data_dirs, &mut seen_ids, &mut entries);
        entries
            .remove(desktop_id.trim())
            .map(|e| e.into_app_info(false, AppMatchKind::Other))
    }

    pub(super) fn list_default_associations() -> Vec<MimeDefaultEntry> {
        let data_dirs = xdg_data_dirs();
        let db = load_mime_db(&data_dirs);

        let mut parsed_mimeapps = Vec::new();
        let mut effective_defaults: HashMap<String, (String, PathBuf)> = HashMap::new();

        for ma_path in mimeapps_list_paths() {
            let Ok(content) = fs::read_to_string(&ma_path) else {
                continue;
            };
            let parsed = parse_mimeapps_file(&content);
            for (mime, ids) in &parsed.default_apps {
                if !effective_defaults.contains_key(mime) {
                    if let Some(first_id) = ids.first() {
                        effective_defaults
                            .insert(mime.clone(), (first_id.clone(), ma_path.clone()));
                    }
                }
            }
            parsed_mimeapps.push(parsed);
        }

        if effective_defaults.is_empty() {
            return Vec::new();
        }

        let mut seen_ids = HashSet::new();
        let mut entries = HashMap::new();
        let mut mimeinfo_caches = Vec::new();

        for (dir_ix, data_dir) in data_dirs.iter().enumerate() {
            let app_dir = data_dir.join("applications");
            if !app_dir.is_dir() {
                continue;
            }
            let cache_path = app_dir.join("mimeinfo.cache");
            if let Ok(cache_content) = fs::read_to_string(&cache_path) {
                mimeinfo_caches.push(parse_mimeinfo_cache_multi(&cache_content, None));
            } else {
                collect_desktop_dir(
                    &app_dir,
                    &app_dir,
                    &data_dirs[..dir_ix],
                    &mut seen_ids,
                    &mut entries,
                );
            }
        }

        let ctx = MimeLookupCtx {
            data_dirs: &data_dirs,
            parsed_mimeapps: &parsed_mimeapps,
            mimeinfo_caches: &mimeinfo_caches,
        };
        let mut result: Vec<MimeDefaultEntry> = Vec::with_capacity(effective_defaults.len());
        for (mime, (desktop_id, source)) in effective_defaults {
            let _ = resolve_desktop_entry(&desktop_id, &data_dirs, &mut seen_ids, &mut entries);
            let canonical = db.canonicalize(&mime);
            let aliases = db.expand_aliases(&canonical);
            let subclasses = db.expand_subclasses(&canonical, &aliases);
            let resolved = resolve_for_mime_context(
                &canonical,
                &aliases,
                &subclasses,
                &ctx,
                &mut seen_ids,
                &mut entries,
            );
            let entry = entries.get(&desktop_id);
            result.push(MimeDefaultEntry {
                mime,
                desktop_id,
                app_name: entry.map(|e| e.name.clone()),
                executable: entry.map(|e| e.exec.clone()),
                icon: entry
                    .and_then(|e| e.icon.clone().or_else(|| fallback_icon_for_exec(&e.exec))),
                missing: entry.is_none(),
                source,
                candidate_count: resolved.apps.len(),
            });
        }
        result.sort_by(|a, b| a.mime.cmp(&b.mime));
        result
    }

    fn validate_mimeapps_token(val: &str, label: &str) -> io::Result<String> {
        let trimmed = val.trim();
        if trimmed.is_empty() || trimmed.contains(['\n', '\r', '=', ';']) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid {label}: '{val}'"),
            ));
        }
        Ok(trimmed.to_string())
    }

    struct MimeAppsEditor {
        lines: Vec<String>,
        changed: bool,
    }

    impl MimeAppsEditor {
        fn from_content(content: &str) -> Self {
            let lines = if content.is_empty() {
                Vec::new()
            } else {
                content.lines().map(ToString::to_string).collect()
            };
            Self {
                lines,
                changed: false,
            }
        }

        fn has_entry(&self, section_header: &str, mime: &str) -> bool {
            let Some((start, end)) = self.find_section(section_header) else {
                return false;
            };
            for line in &self.lines[start + 1..end] {
                let trimmed = line.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    continue;
                }
                if let Some((k, v)) = trimmed.split_once('=') {
                    if k.trim().eq_ignore_ascii_case(mime)
                        && v.split(';').any(|s| !s.trim().is_empty())
                    {
                        return true;
                    }
                }
            }
            false
        }

        fn find_section(&self, section_header: &str) -> Option<(usize, usize)> {
            let start = self.lines.iter().position(|l| l.trim() == section_header)?;
            let end = self.lines[start + 1..]
                .iter()
                .position(|l| {
                    let t = l.trim();
                    t.starts_with('[') && t.ends_with(']')
                })
                .map(|rel| start + 1 + rel)
                .unwrap_or(self.lines.len());
            Some((start, end))
        }

        fn edit_mime<F>(&mut self, section_header: &str, mime: &str, f: F)
        where
            F: FnOnce(Vec<String>) -> Vec<String>,
        {
            if let Some((start, end)) = self.find_section(section_header) {
                let mut matching_indices = Vec::new();
                let mut existing: Vec<String> = Vec::new();
                for (idx, line) in self.lines.iter().enumerate().take(end).skip(start + 1) {
                    let trimmed = line.trim();
                    if trimmed.is_empty() || trimmed.starts_with('#') {
                        continue;
                    }
                    if let Some((k, v)) = trimmed.split_once('=') {
                        if k.trim().eq_ignore_ascii_case(mime) {
                            matching_indices.push(idx);
                            for id in v.split(';').map(str::trim).filter(|s| !s.is_empty()) {
                                if !existing.iter().any(|e| e == id) {
                                    existing.push(id.to_string());
                                }
                            }
                        }
                    }
                }

                let mut updated = Vec::new();
                for id in f(existing) {
                    if !id.is_empty() && !updated.contains(&id) {
                        updated.push(id);
                    }
                }

                if matching_indices.is_empty() {
                    if !updated.is_empty() {
                        let new_line = format!("{mime}={};", updated.join(";"));
                        let insert_at = self.lines[start + 1..end]
                            .iter()
                            .rposition(|l| !l.trim().is_empty())
                            .map_or(start + 1, |rel| start + 2 + rel);
                        self.lines.insert(insert_at, new_line);
                        self.changed = true;
                    }
                } else {
                    let first_idx = matching_indices[0];
                    if updated.is_empty() {
                        for &idx in matching_indices.iter().rev() {
                            self.lines.remove(idx);
                        }
                        self.changed = true;
                    } else {
                        let new_line = format!("{mime}={};", updated.join(";"));
                        if self.lines[first_idx] != new_line || matching_indices.len() > 1 {
                            self.lines[first_idx] = new_line;
                            for &idx in matching_indices[1..].iter().rev() {
                                self.lines.remove(idx);
                            }
                            self.changed = true;
                        }
                    }
                }
            } else {
                let mut updated = Vec::new();
                for id in f(Vec::new()) {
                    if !id.is_empty() && !updated.contains(&id) {
                        updated.push(id);
                    }
                }
                if !updated.is_empty() {
                    if !self.lines.is_empty()
                        && self.lines.last().is_some_and(|l| !l.trim().is_empty())
                    {
                        self.lines.push(String::new());
                    }
                    self.lines.push(section_header.to_string());
                    self.lines.push(format!("{mime}={};", updated.join(";")));
                    self.changed = true;
                }
            }
        }

        fn to_content(&self) -> String {
            if self.lines.is_empty() {
                String::new()
            } else {
                let mut out = self.lines.join("\n");
                out.push('\n');
                out
            }
        }
    }

    fn atomic_write(path: &Path, content: &str) -> io::Result<()> {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent)?;
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("mimeapps.list");
        static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
        let pid = std::process::id();
        let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let tmp_path = parent.join(format!(".{file_name}.kwati.{pid}.{seq}.{nanos}.tmp"));

        let write_res = (|| -> io::Result<()> {
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp_path)?;
            file.write_all(content.as_bytes())?;
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp_path, path)?;
            Ok(())
        })();

        if write_res.is_err() {
            let _ = fs::remove_file(&tmp_path);
        }
        write_res
    }

    fn read_mimeapps_or_empty(path: &Path) -> io::Result<String> {
        match fs::read_to_string(path) {
            Ok(c) => Ok(c),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(String::new()),
            Err(err) => Err(err),
        }
    }

    pub(super) fn set_default_application(mime: &str, desktop_id: &str) -> io::Result<()> {
        let mime = validate_mimeapps_token(mime, "mime")?.to_ascii_lowercase();
        let desktop_id = validate_mimeapps_token(desktop_id, "desktop_id")?;

        let user_path = user_mimeapps_path();
        let mut editor = MimeAppsEditor::from_content(&read_mimeapps_or_empty(&user_path)?);
        editor.edit_mime("[Default Applications]", &mime, |mut ids| {
            ids.retain(|id| id != &desktop_id);
            ids.insert(0, desktop_id.clone());
            ids
        });
        editor.edit_mime("[Added Associations]", &mime, |mut ids| {
            if !ids.contains(&desktop_id) {
                ids.push(desktop_id.clone());
            }
            ids
        });
        editor.edit_mime("[Removed Associations]", &mime, |mut ids| {
            ids.retain(|id| id != &desktop_id);
            ids
        });
        if editor.changed {
            atomic_write(&user_path, &editor.to_content())?;
        }

        // Keep any existing desktop-specific override in $XDG_CONFIG_HOME coherent.
        for desk_path in user_desktop_mimeapps_paths() {
            let Ok(content) = fs::read_to_string(&desk_path) else {
                continue;
            };
            let mut desk_editor = MimeAppsEditor::from_content(&content);
            if desk_editor.has_entry("[Default Applications]", &mime) {
                desk_editor.edit_mime("[Default Applications]", &mime, |mut ids| {
                    ids.retain(|id| id != &desktop_id);
                    ids.insert(0, desktop_id.clone());
                    ids
                });
                desk_editor.edit_mime("[Removed Associations]", &mime, |mut ids| {
                    ids.retain(|id| id != &desktop_id);
                    ids
                });
                if desk_editor.changed {
                    atomic_write(&desk_path, &desk_editor.to_content())?;
                }
            }
        }
        Ok(())
    }

    pub(super) fn clear_default_application(mime: &str) -> io::Result<()> {
        let mime = validate_mimeapps_token(mime, "mime")?.to_ascii_lowercase();
        let mut paths = vec![user_mimeapps_path()];
        paths.extend(user_desktop_mimeapps_paths());

        for path in paths {
            let Ok(content) = fs::read_to_string(&path) else {
                continue;
            };
            let mut editor = MimeAppsEditor::from_content(&content);
            editor.edit_mime("[Default Applications]", &mime, |_| Vec::new());
            if editor.changed {
                atomic_write(&path, &editor.to_content())?;
            }
        }
        Ok(())
    }

    pub(super) fn add_association(mime: &str, desktop_id: &str) -> io::Result<()> {
        let mime = validate_mimeapps_token(mime, "mime")?.to_ascii_lowercase();
        let desktop_id = validate_mimeapps_token(desktop_id, "desktop_id")?;

        let user_path = user_mimeapps_path();
        let mut editor = MimeAppsEditor::from_content(&read_mimeapps_or_empty(&user_path)?);
        editor.edit_mime("[Added Associations]", &mime, |mut ids| {
            if !ids.contains(&desktop_id) {
                ids.push(desktop_id.clone());
            }
            ids
        });
        editor.edit_mime("[Removed Associations]", &mime, |mut ids| {
            ids.retain(|id| id != &desktop_id);
            ids
        });
        if editor.changed {
            atomic_write(&user_path, &editor.to_content())?;
        }

        for desk_path in user_desktop_mimeapps_paths() {
            let Ok(content) = fs::read_to_string(&desk_path) else {
                continue;
            };
            let mut desk_editor = MimeAppsEditor::from_content(&content);
            desk_editor.edit_mime("[Removed Associations]", &mime, |mut ids| {
                ids.retain(|id| id != &desktop_id);
                ids
            });
            if desk_editor.changed {
                atomic_write(&desk_path, &desk_editor.to_content())?;
            }
        }
        Ok(())
    }

    fn is_system_associated(mime: &str, desktop_id: &str, user_path: &Path) -> bool {
        let data_dirs = xdg_data_dirs();
        let desk_paths = user_desktop_mimeapps_paths();

        for ma_path in mimeapps_list_paths() {
            if ma_path == user_path || desk_paths.contains(&ma_path) {
                continue;
            }
            if let Ok(content) = fs::read_to_string(&ma_path) {
                let parsed = parse_mimeapps_file(&content);
                if parsed
                    .default_apps
                    .get(mime)
                    .into_iter()
                    .flatten()
                    .chain(parsed.added.get(mime).into_iter().flatten())
                    .any(|id| id == desktop_id)
                {
                    return true;
                }
            }
        }

        let mut filter = HashSet::new();
        filter.insert(mime.to_string());
        let mut seen_ids = HashSet::new();
        let mut entries = HashMap::new();

        for (dir_ix, data_dir) in data_dirs.iter().enumerate() {
            let app_dir = data_dir.join("applications");
            if !app_dir.is_dir() {
                continue;
            }
            let cache_path = app_dir.join("mimeinfo.cache");
            if let Ok(content) = fs::read_to_string(&cache_path) {
                let parsed = parse_mimeinfo_cache_multi(&content, Some(&filter));
                if parsed
                    .get(mime)
                    .is_some_and(|ids| ids.iter().any(|id| id == desktop_id))
                {
                    return true;
                }
            } else {
                collect_desktop_dir(
                    &app_dir,
                    &app_dir,
                    &data_dirs[..dir_ix],
                    &mut seen_ids,
                    &mut entries,
                );
            }
        }

        entries
            .get(desktop_id)
            .is_some_and(|e| e.mimes.iter().any(|m| m == mime))
    }

    pub(super) fn remove_association(mime: &str, desktop_id: &str) -> io::Result<()> {
        let mime = validate_mimeapps_token(mime, "mime")?.to_ascii_lowercase();
        let desktop_id = validate_mimeapps_token(desktop_id, "desktop_id")?;

        let user_path = user_mimeapps_path();
        let from_system = is_system_associated(&mime, &desktop_id, &user_path);

        let mut editor = MimeAppsEditor::from_content(&read_mimeapps_or_empty(&user_path)?);
        editor.edit_mime("[Default Applications]", &mime, |mut ids| {
            ids.retain(|id| id != &desktop_id);
            ids
        });
        editor.edit_mime("[Added Associations]", &mime, |mut ids| {
            ids.retain(|id| id != &desktop_id);
            ids
        });
        if from_system {
            editor.edit_mime("[Removed Associations]", &mime, |mut ids| {
                if !ids.contains(&desktop_id) {
                    ids.push(desktop_id.clone());
                }
                ids
            });
        }
        if editor.changed {
            atomic_write(&user_path, &editor.to_content())?;
        }

        for desk_path in user_desktop_mimeapps_paths() {
            let Ok(content) = fs::read_to_string(&desk_path) else {
                continue;
            };
            let mut desk_editor = MimeAppsEditor::from_content(&content);
            desk_editor.edit_mime("[Default Applications]", &mime, |mut ids| {
                ids.retain(|id| id != &desktop_id);
                ids
            });
            desk_editor.edit_mime("[Added Associations]", &mime, |mut ids| {
                ids.retain(|id| id != &desktop_id);
                ids
            });
            if desk_editor.changed {
                atomic_write(&desk_path, &desk_editor.to_content())?;
            }
        }
        Ok(())
    }

    fn slugify_name(name: &str) -> String {
        let mut slug = String::new();
        let mut prev_dash = false;
        for ch in name.chars() {
            if ch.is_ascii_alphanumeric() {
                slug.push(ch.to_ascii_lowercase());
                prev_dash = false;
            } else if !prev_dash && !slug.is_empty() {
                slug.push('-');
                prev_dash = true;
            }
            if slug.len() >= 48 {
                break;
            }
        }
        let trimmed = slug.trim_matches('-').to_string();
        if trimmed.is_empty() {
            "app".to_string()
        } else {
            trimmed
        }
    }

    pub(super) fn create_custom_desktop_entry(
        name: &str,
        exec: &str,
        mime: Option<&str>,
        terminal: bool,
    ) -> io::Result<String> {
        let name = name.trim().replace(['\n', '\r'], " ");
        let exec = exec.trim().replace(['\n', '\r'], " ");
        if name.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "application name cannot be empty",
            ));
        }
        if exec.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "application exec cannot be empty",
            ));
        }

        let clean_mime = match mime {
            Some(m) if !m.trim().is_empty() => {
                Some(validate_mimeapps_token(m, "mime")?.to_ascii_lowercase())
            }
            _ => None,
        };

        let app_dir = xdg_data_home().join("applications");
        fs::create_dir_all(&app_dir)?;
        let slug = slugify_name(&name);

        let mut content = String::new();
        content.push_str("[Desktop Entry]\n");
        content.push_str("Type=Application\n");
        content.push_str(&format!("Name={name}\n"));
        content.push_str(&format!("Exec={exec}\n"));
        content.push_str(&format!("Terminal={terminal}\n"));
        if let Some(ref m) = clean_mime {
            content.push_str(&format!("MimeType={m};\n"));
        }

        let mut suffix = 1usize;
        let desktop_id = loop {
            let candidate_id = if suffix == 1 {
                format!("kwati-custom-{slug}.desktop")
            } else {
                format!("kwati-custom-{slug}-{suffix}.desktop")
            };
            let path = app_dir.join(&candidate_id);
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(mut file) => {
                    file.write_all(content.as_bytes())?;
                    file.sync_all()?;
                    break candidate_id;
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                    suffix += 1;
                }
                Err(err) => return Err(err),
            }
        };

        if let Some(ref m) = clean_mime {
            add_association(m, &desktop_id)?;
        }
        Ok(desktop_id)
    }

    /// Tokenizes a `.desktop` `Exec` line according to FreeDesktop Desktop Entry Spec quoting rules.
    fn split_exec_tokens(exec: &str) -> Vec<String> {
        let mut tokens = Vec::new();
        let mut current = String::new();
        let mut in_quotes = false;
        let mut chars = exec.chars();

        while let Some(ch) = chars.next() {
            if in_quotes {
                match ch {
                    '"' => in_quotes = false,
                    '\\' => {
                        if let Some(next) = chars.next() {
                            current.push(next);
                        }
                    }
                    c => current.push(c),
                }
            } else {
                match ch {
                    '"' => in_quotes = true,
                    c if c.is_whitespace() => {
                        if !current.is_empty() {
                            tokens.push(std::mem::take(&mut current));
                        }
                    }
                    c => current.push(c),
                }
            }
        }
        if !current.is_empty() {
            tokens.push(current);
        }
        tokens
    }

    fn path_to_file_uri(path: &Path) -> String {
        let abs = if path.is_absolute() {
            path.to_path_buf()
        } else {
            env::current_dir()
                .map(|cwd| cwd.join(path))
                .unwrap_or_else(|_| path.to_path_buf())
        };
        let mut uri = String::from("file://");
        for byte in abs.as_os_str().as_encoded_bytes() {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~' | b'/') {
                uri.push(*byte as char);
            } else {
                uri.push_str(&format!("%{byte:02X}"));
            }
        }
        uri
    }

    fn detect_terminal_emulator() -> Option<PathBuf> {
        if let Some(term) = env::var_os("TERMINAL").filter(|v| !v.is_empty()) {
            let term_str = term.to_string_lossy();
            let first = split_exec_tokens(&term_str).into_iter().next();
            if let Some(bin) = first {
                if let Some(resolved) = resolve_executable(&bin) {
                    return Some(resolved);
                }
            }
        }
        for candidate in FALLBACK_TERMINALS {
            if let Some(resolved) = resolve_executable(candidate) {
                return Some(resolved);
            }
        }
        None
    }

    fn build_terminal_command(target_bin: &Path, target_args: &[OsString]) -> io::Result<Command> {
        let term = detect_terminal_emulator().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "no terminal emulator found (set $TERMINAL or install kitty, alacritty, foot, wezterm, gnome-terminal, konsole, xfce4-terminal, or xterm)",
            )
        })?;
        let name = term
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();

        let mut cmd = Command::new(&term);
        match name.as_str() {
            "xdg-terminal-exec" => {}
            "kitty" | "gnome-terminal" | "foot" | "ptyxis" => {
                cmd.arg("--");
            }
            "wezterm" => {
                cmd.arg("start").arg("--");
            }
            "xfce4-terminal" | "mate-terminal" | "terminator" => {
                cmd.arg("-x");
            }
            _ => {
                cmd.arg("-e");
            }
        }
        cmd.arg(target_bin).args(target_args);
        Ok(cmd)
    }

    /// Launches `path` according to its [`ExecutableKind`].
    pub(super) fn launch_executable(path: &Path, in_terminal: bool) -> io::Result<()> {
        if !path.exists() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("executable '{}' not found", path.display()),
            ));
        }
        match executable_kind(path) {
            ExecutableKind::DesktopEntry => {
                let content = fs::read_to_string(path)?;
                let id = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("entry.desktop")
                    .to_string();
                let entry = parse_desktop_file(id, &content)
                    .and_then(|opt| opt)
                    .ok_or_else(|| {
                        io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!("invalid or hidden desktop entry '{}'", path.display()),
                        )
                    })?;
                let mut app = entry.into_app_info(false, AppMatchKind::Other);
                app.terminal |= in_terminal;
                open_with(&app, &[])
            }
            ExecutableKind::NativeBinary | ExecutableKind::Script | ExecutableKind::AppImage => {
                if !is_executable_file(path) {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!("'{}' does not have execute permission", path.display()),
                    ));
                }
                let mut cmd = if in_terminal {
                    build_terminal_command(path, &[])?
                } else {
                    Command::new(path)
                };
                if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                    cmd.current_dir(parent);
                }
                spawn_detached(&mut cmd)
            }
            ExecutableKind::WindowsExecutable => {
                let apps = applications_for(path);
                if let Some(app) = apps.first() {
                    let mut app = app.clone();
                    app.terminal |= in_terminal;
                    open_with(&app, &[path])
                } else {
                    Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        format!("no handler registered to run '{}'", path.display()),
                    ))
                }
            }
            ExecutableKind::None => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("'{}' is not executable", path.display()),
            )),
        }
    }

    /// Launches `app` with `paths`, expanding `%f/%F/%u/%U/%i/%c/%k/%%` field codes.
    pub(super) fn open_with(app: &AppInfo, paths: &[&Path]) -> io::Result<()> {
        let trimmed = app.executable.trim();
        if trimmed.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "application executable not specified",
            ));
        }

        let tokens = if Path::new(trimmed).is_file() {
            vec![trimmed.to_string()]
        } else {
            split_exec_tokens(trimmed)
        };
        let Some(bin) = tokens.first() else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "application executable not specified",
            ));
        };
        if !which_in_path(bin) {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("application executable '{bin}' not found"),
            ));
        }

        let wants_single = tokens.iter().any(|t| t == "%f" || t == "%u");
        if wants_single && paths.len() > 1 {
            for &p in paths {
                spawn_exec_tokens(&tokens, app, &[p])?;
            }
            return Ok(());
        }
        spawn_exec_tokens(&tokens, app, paths)
    }

    fn spawn_exec_tokens(tokens: &[String], app: &AppInfo, paths: &[&Path]) -> io::Result<()> {
        let bin = &tokens[0];
        let mut args: Vec<OsString> = Vec::new();
        let mut added_paths = false;

        for token in &tokens[1..] {
            match token.as_str() {
                "%f" => {
                    if let Some(p) = paths.first() {
                        args.push(p.as_os_str().to_os_string());
                    }
                    added_paths = true;
                }
                "%F" => {
                    for p in paths {
                        args.push(p.as_os_str().to_os_string());
                    }
                    added_paths = true;
                }
                "%u" => {
                    if let Some(p) = paths.first() {
                        args.push(OsString::from(path_to_file_uri(p)));
                    }
                    added_paths = true;
                }
                "%U" => {
                    for p in paths {
                        args.push(OsString::from(path_to_file_uri(p)));
                    }
                    added_paths = true;
                }
                "%i" => {
                    if let Some(ref icon) = app.icon {
                        args.push(OsString::from("--icon"));
                        args.push(OsString::from(icon));
                    }
                }
                "%c" => {
                    args.push(OsString::from(&app.name));
                }
                "%k" | "%d" | "%D" | "%n" | "%N" | "%v" | "%m" => {}
                other => {
                    if other.contains("%%") {
                        args.push(OsString::from(other.replace("%%", "%")));
                    } else {
                        args.push(OsString::from(other));
                    }
                }
            }
        }

        if !added_paths {
            for p in paths {
                args.push(p.as_os_str().to_os_string());
            }
        }

        let mut cmd = if app.terminal {
            build_terminal_command(Path::new(bin), &args)?
        } else {
            let mut c = Command::new(bin);
            c.args(&args);
            c
        };

        spawn_detached(&mut cmd)
    }

    /// Launches a custom command line or executable path with `paths`.
    pub(super) fn open_with_executable(command_line: &str, paths: &[&Path]) -> io::Result<()> {
        let trimmed = command_line.trim();
        if trimmed.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "executable command cannot be empty",
            ));
        }

        let tokens = if Path::new(trimmed).is_file() {
            vec![trimmed.to_string()]
        } else {
            split_exec_tokens(trimmed)
        };
        let Some(bin) = tokens.first() else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "executable command cannot be empty",
            ));
        };
        if resolve_executable(bin).is_none() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("executable '{bin}' not found"),
            ));
        }

        let app = AppInfo {
            id: bin.clone(),
            name: bin.clone(),
            executable: command_line.to_string(),
            icon: None,
            is_default: false,
            no_display: false,
            terminal: false,
            generic_name: None,
            comment: None,
            match_kind: AppMatchKind::Other,
        };
        let wants_single = tokens.iter().any(|t| t == "%f" || t == "%u");
        if wants_single && paths.len() > 1 {
            for &p in paths {
                spawn_exec_tokens(&tokens, &app, &[p])?;
            }
            return Ok(());
        }
        spawn_exec_tokens(&tokens, &app, paths)
    }

    fn spawn_detached(cmd: &mut Command) -> io::Result<()> {
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = cmd.spawn()?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn parses_desktop_entry_ignoring_actions() {
            let content = "\
[Desktop Entry]
Type=Application
Name=Firefox
GenericName=Web Browser
Comment=Browse the Web
Exec=/usr/lib/firefox/firefox %u
Icon=firefox
MimeType=text/html;image/png;

[Desktop Action NewWindow]
Name=New Window
Exec=/usr/lib/firefox/firefox --new-window %u
";
            let parsed = parse_desktop_file_with_env("firefox.desktop".into(), content, None, &[])
                .unwrap()
                .unwrap();
            assert_eq!(parsed.name, "Firefox");
            assert_eq!(parsed.generic_name.as_deref(), Some("Web Browser"));
            assert_eq!(parsed.comment.as_deref(), Some("Browse the Web"));
            assert_eq!(parsed.exec, "/usr/lib/firefox/firefox %u");
            assert_eq!(parsed.mimes, vec!["text/html", "image/png"]);
        }

        #[test]
        fn parses_localized_fields_case_insensitively() {
            let content = "\
[Desktop Entry]
Type=Application
Name=Wine
Name[pt]=Carregador Wine
Name[pt_br]=Carregador PT-BR
GenericName=Emulator
GenericName[pt_BR]=Emulador Windows
Comment=Run Windows programs
Comment[pt]=Executa programas Windows
Exec=/bin/sh %f
";
            let locale = LocaleSpec::parse("pt_BR.UTF-8").unwrap();
            let parsed =
                parse_desktop_file_with_env("wine.desktop".into(), content, Some(&locale), &[])
                    .unwrap()
                    .unwrap();
            assert_eq!(parsed.name, "Carregador PT-BR");
            assert_eq!(parsed.generic_name.as_deref(), Some("Emulador Windows"));
            assert_eq!(parsed.comment.as_deref(), Some("Executa programas Windows"));
        }

        #[test]
        fn only_show_in_and_not_show_in_follow_the_order_of_the_current_desktops() {
            let shown = |keys: &str, desktops: &[&str]| {
                let content =
                    format!("[Desktop Entry]\nType=Application\nName=Tool\nExec=tool\n{keys}\n");
                let desktops: Vec<String> = desktops.iter().map(|d| d.to_string()).collect();
                parse_desktop_file_with_env("tool.desktop".into(), &content, None, &desktops)
                    .unwrap()
                    .unwrap()
                    .shown_in_desktop
            };

            assert!(shown("", &[]));
            assert!(shown("", &["kde"]));

            assert!(shown("OnlyShowIn=GNOME;", &["ubuntu", "gnome"]));
            assert!(!shown("OnlyShowIn=GNOME;", &["kde"]));
            assert!(!shown("OnlyShowIn=GNOME;", &[]));
            assert!(!shown("OnlyShowIn=", &["kde"]));

            assert!(!shown("NotShowIn=KDE;", &["kde"]));
            assert!(shown("NotShowIn=KDE;", &["hyprland"]));
            assert!(shown("NotShowIn=KDE;", &[]));

            let both = "OnlyShowIn=GNOME;\nNotShowIn=Ubuntu;";
            assert!(shown(both, &["gnome", "ubuntu"]));
            assert!(!shown(both, &["ubuntu", "gnome"]));
        }

        #[test]
        fn hidden_true_masks_entry() {
            let content = "[Desktop Entry]\nType=Application\nName=Gone\nExec=true\nHidden=true\n";
            let parsed = parse_desktop_file_with_env("gone.desktop".into(), content, None, &[]);
            assert!(matches!(parsed, Some(None)));
        }

        #[test]
        fn mimeapps_parses_sections() {
            let data = parse_mimeapps_file(
                "\
[Default Applications]
text/plain=user-nodisplay.desktop;

[Added Associations]
text/plain=extra.desktop;

[Removed Associations]
text/plain=unwanted.desktop;
",
            );
            assert_eq!(
                data.default_apps.get("text/plain").unwrap(),
                &vec!["user-nodisplay.desktop".to_string()]
            );
            assert_eq!(
                data.added.get("text/plain").unwrap(),
                &vec!["extra.desktop".to_string()]
            );
            assert_eq!(
                data.removed.get("text/plain").unwrap(),
                &vec!["unwanted.desktop".to_string()]
            );
        }

        #[test]
        fn exec_tokenizer_handles_quotes_and_field_codes() {
            let tokens = split_exec_tokens("\"/opt/My App/bin\" --flag %F \"arg two\"");
            assert_eq!(tokens, vec!["/opt/My App/bin", "--flag", "%F", "arg two"]);
        }

        #[test]
        fn magic_bytes_detect_common_formats() {
            assert_eq!(
                detect_mime_from_bytes(b"MZ\x90\x00", true),
                Some("application/x-msdownload")
            );
            assert_eq!(
                detect_mime_from_bytes(b"\x7fELF\x02\x01", true),
                Some("application/x-executable")
            );
            assert_eq!(
                detect_mime_from_bytes(b"%PDF-1.7\n", true),
                Some("application/pdf")
            );
            assert_eq!(
                detect_mime_from_bytes(b"\x89PNG\r\n\x1a\n\x00\x00", true),
                Some("image/png")
            );
            assert_eq!(
                detect_mime_from_bytes(b"\xff\xd8\xff\xe0", true),
                Some("image/jpeg")
            );
            assert_eq!(detect_mime_from_bytes(b"GIF89a", true), Some("image/gif"));
            assert_eq!(
                detect_mime_from_bytes(b"RIFF\x00\x00\x00\x00WEBP", true),
                Some("image/webp")
            );
            assert_eq!(
                detect_mime_from_bytes(b"#!/bin/sh\necho hi\n", true),
                Some("text/x-shellscript")
            );
            assert_eq!(
                detect_mime_from_bytes(b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>", true),
                Some("image/svg+xml")
            );
            assert_eq!(
                detect_mime_from_bytes(b"{\"hello\": 1}", true),
                Some("application/json")
            );
            assert_eq!(
                detect_mime_from_bytes(b"just plain utf8 text\n", true),
                Some("text/plain")
            );
            assert_eq!(detect_mime_from_bytes(b"\x00\x01\x02", true), None);
        }

        #[test]
        fn mimeapps_editor_preserves_comments_and_other_sections() {
            let original = "# Header comment\n[Custom Section]\nfoo=bar\n\n[Default Applications]\n# keep me\nimage/png=viewer.desktop;\n";
            let mut editor = MimeAppsEditor::from_content(original);
            editor.edit_mime("[Default Applications]", "text/plain", |mut ids| {
                ids.insert(0, "editor.desktop".into());
                ids
            });
            let out = editor.to_content();
            assert!(out.contains("# Header comment\n"));
            assert!(out.contains("[Custom Section]\nfoo=bar\n"));
            assert!(out.contains("# keep me\n"));
            assert!(out.contains("image/png=viewer.desktop;\n"));
            assert!(out.contains("text/plain=editor.desktop;\n"));
        }
    }
}

/// Marks the default among `handlers`, each paired with its AppUserModelID, and moves it to the
/// front.
///
/// The AppUserModelID wins over the executable because packaged apps can share an executable, and
/// the executable settles which handler it is when several declare the same AppUserModelID.
#[cfg(any(windows, test))]
fn default_handler_first(
    handlers: Vec<(AppInfo, Option<String>)>,
    default_executable: Option<&str>,
    default_app_id: Option<&str>,
) -> Vec<AppInfo> {
    let same = |a: Option<&str>, b: Option<&str>| {
        a.zip(b)
            .is_some_and(|(a, b)| !a.is_empty() && a.eq_ignore_ascii_case(b))
    };
    let by_app_id = |(app, app_id): &(AppInfo, Option<String>)| {
        same(app_id.as_deref(), default_app_id) || same(Some(&app.id), default_app_id)
    };
    let by_executable =
        |(app, _): &(AppInfo, Option<String>)| same(Some(&app.id), default_executable);
    let default = handlers
        .iter()
        .position(|handler| by_app_id(handler) && by_executable(handler))
        .or_else(|| handlers.iter().position(by_app_id))
        .or_else(|| handlers.iter().position(by_executable));

    let mut apps: Vec<AppInfo> = handlers.into_iter().map(|(app, _)| app).collect();
    if let Some(index) = default {
        let mut app = apps.remove(index);
        app.is_default = true;
        app.match_kind = AppMatchKind::Default;
        apps.insert(0, app);
    }
    apps
}

/// Windows Shell association backend (`SHAssocEnumHandlers` / `IAssocHandler` + `AssocQueryStringW`).
#[cfg(windows)]
mod windows {
    use std::collections::HashSet;
    use std::ffi::OsStr;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use windows::core::{Interface, PCWSTR, PWSTR};
    use windows::Win32::Foundation::{S_FALSE, S_OK};
    use windows::Win32::System::Com::{
        CoInitializeEx, CoTaskMemFree, CoUninitialize, IDataObject, COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows::Win32::UI::Shell::{
        AssocQueryStringW, BHID_DataObject, IAssocHandler, IEnumAssocHandlers, ILCreateFromPathW,
        ILFree, IObjectWithAppUserModelID, IShellItem, SHAssocEnumHandlers,
        SHCreateItemFromParsingName, SHCreateShellItemArrayFromIDLists, ShellExecuteExW,
        ASSOCF_INIT_IGNOREUNKNOWN, ASSOCSTR, ASSOCSTR_APPID, ASSOCSTR_EXECUTABLE,
        ASSOC_FILTER_NONE, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW,
    };
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    use super::{default_handler_first, resolve_executable, AppInfo, AppMatchKind};

    struct ComGuard {
        initialized: bool,
    }

    impl ComGuard {
        fn enter() -> io::Result<Self> {
            // S_OK or S_FALSE means COM is initialized on this thread and must be balanced.
            let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            if hr == S_OK || hr == S_FALSE {
                Ok(Self { initialized: true })
            } else if hr.0 == -2147417850i32 {
                // RPC_E_CHANGED_MODE (0x80010106) means the thread already initialized COM in MTA.
                Ok(Self { initialized: false })
            } else {
                Err(io::Error::from_raw_os_error(hr.0))
            }
        }
    }

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.initialized {
                unsafe { CoUninitialize() };
            }
        }
    }

    fn to_wide_null(s: &OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    unsafe fn take_pwstr(pwstr: PWSTR) -> Option<String> {
        if pwstr.is_null() {
            return None;
        }
        let s = unsafe { pwstr.to_string().ok() };
        unsafe { CoTaskMemFree(Some(pwstr.as_ptr().cast())) };
        s
    }

    fn association_string(ext_with_dot: &[u16], kind: ASSOCSTR) -> Option<String> {
        let mut len = 0u32;
        let hr = unsafe {
            AssocQueryStringW(
                ASSOCF_INIT_IGNOREUNKNOWN,
                kind,
                PCWSTR::from_raw(ext_with_dot.as_ptr()),
                None,
                None,
                &mut len,
            )
        };
        if hr.is_err() || len == 0 {
            return None;
        }
        let mut buf = vec![0u16; len as usize];
        let hr = unsafe {
            AssocQueryStringW(
                ASSOCF_INIT_IGNOREUNKNOWN,
                kind,
                PCWSTR::from_raw(ext_with_dot.as_ptr()),
                None,
                Some(PWSTR::from_raw(buf.as_mut_ptr())),
                &mut len,
            )
        };
        if hr.is_err() {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..end]))
    }

    /// `GetName` of a packaged app can be its display name, so only this identifies it.
    fn app_user_model_id(handler: &IAssocHandler) -> Option<String> {
        let object = handler.cast::<IObjectWithAppUserModelID>().ok()?;
        unsafe { object.GetAppID().ok().and_then(|p| take_pwstr(p)) }
    }

    /// Lists handlers registered for `path`'s extension via `SHAssocEnumHandlers`.
    pub(super) fn applications_for(path: &Path) -> Vec<AppInfo> {
        if path.is_dir() {
            return Vec::new();
        }
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            return Vec::new();
        };
        let ext_dot = format!(".{ext}");
        let ext_wide = to_wide_null(OsStr::new(&ext_dot));

        let Ok(_com) = ComGuard::enter() else {
            return Vec::new();
        };

        let default_executable = association_string(&ext_wide, ASSOCSTR_EXECUTABLE);
        let default_app_id = association_string(&ext_wide, ASSOCSTR_APPID);

        let Ok(enumerator): Result<IEnumAssocHandlers, _> = (unsafe {
            SHAssocEnumHandlers(PCWSTR::from_raw(ext_wide.as_ptr()), ASSOC_FILTER_NONE)
        }) else {
            return Vec::new();
        };

        let mut handlers = Vec::new();
        let mut seen_ids = HashSet::new();
        loop {
            let mut slot = [None];
            let mut fetched = 0u32;
            let hr = unsafe { enumerator.Next(&mut slot, Some(&mut fetched)) };
            if hr.is_err() || fetched == 0 {
                break;
            }
            let Some(handler) = slot[0].take() else {
                break;
            };

            let Some(raw_name) = (unsafe { handler.GetName().ok().and_then(|p| take_pwstr(p)) })
            else {
                continue;
            };
            if !seen_ids.insert(raw_name.to_ascii_lowercase()) {
                continue;
            }

            let ui_name = unsafe { handler.GetUIName().ok().and_then(|p| take_pwstr(p)) }
                .unwrap_or_else(|| raw_name.clone());

            let mut icon_pwstr = PWSTR::null();
            let mut icon_idx = 0i32;
            let icon = unsafe {
                if handler
                    .GetIconLocation(&mut icon_pwstr, &mut icon_idx)
                    .is_ok()
                {
                    take_pwstr(icon_pwstr).map(|p| format!("{p},{icon_idx}"))
                } else {
                    None
                }
            };

            let app = AppInfo {
                id: raw_name.clone(),
                name: ui_name,
                executable: raw_name,
                icon,
                is_default: false,
                no_display: false,
                terminal: false,
                generic_name: None,
                comment: None,
                match_kind: AppMatchKind::Exact,
            };
            handlers.push((app, app_user_model_id(&handler)));
        }

        default_handler_first(
            handlers,
            default_executable.as_deref(),
            default_app_id.as_deref(),
        )
    }

    /// Launches `paths` via `IAssocHandler::CreateInvoker` / `Invoke`.
    pub(super) fn open_with(app: &AppInfo, paths: &[&Path]) -> io::Result<()> {
        let Some(first) = paths.first().copied() else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "at least one path is required",
            ));
        };
        let Some(ext) = first.extension().and_then(|e| e.to_str()) else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("application handler '{}' not found", app.id),
            ));
        };

        let _com = ComGuard::enter()?;
        let ext_wide = to_wide_null(OsStr::new(&format!(".{ext}")));
        let enumerator =
            unsafe { SHAssocEnumHandlers(PCWSTR::from_raw(ext_wide.as_ptr()), ASSOC_FILTER_NONE) }
                .map_err(|e| io::Error::from_raw_os_error(e.code().0))?;

        let mut matched: Option<IAssocHandler> = None;
        loop {
            let mut slot = [None];
            let mut fetched = 0u32;
            let hr = unsafe { enumerator.Next(&mut slot, Some(&mut fetched)) };
            if hr.is_err() || fetched == 0 {
                break;
            }
            if let Some(handler) = slot[0].take() {
                let name = unsafe { handler.GetName().ok().and_then(|p| take_pwstr(p)) };
                if name
                    .as_deref()
                    .is_some_and(|n| n.eq_ignore_ascii_case(&app.id))
                {
                    matched = Some(handler);
                    break;
                }
            }
        }

        let Some(handler) = matched else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("application '{}' is no longer registered", app.name),
            ));
        };

        let mut pidls: Vec<*mut ITEMIDLIST> = Vec::with_capacity(paths.len());
        for p in paths {
            let wide = to_wide_null(p.as_os_str());
            let pidl = unsafe { ILCreateFromPathW(PCWSTR::from_raw(wide.as_ptr())) };
            if pidl.is_null() {
                for prev in pidls {
                    unsafe { ILFree(Some(prev)) };
                }
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("path '{}' not found", p.display()),
                ));
            }
            pidls.push(pidl);
        }

        let const_pidls: Vec<*const ITEMIDLIST> = pidls.iter().map(|&p| p.cast_const()).collect();
        let item_array = unsafe { SHCreateShellItemArrayFromIDLists(&const_pidls) };
        for pidl in pidls {
            unsafe { ILFree(Some(pidl)) };
        }
        let item_array = item_array.map_err(|e| io::Error::from_raw_os_error(e.code().0))?;
        let data_obj: IDataObject = unsafe { item_array.BindToHandler(None, &BHID_DataObject) }
            .map_err(|e| io::Error::from_raw_os_error(e.code().0))?;

        if let Ok(invoker) = unsafe { handler.CreateInvoker(&data_obj) } {
            if unsafe { invoker.SupportsSelection() }.is_ok() {
                return unsafe { invoker.Invoke() }
                    .map_err(|e| io::Error::from_raw_os_error(e.code().0));
            }
        }

        let first_wide = to_wide_null(first.as_os_str());
        let shell_item: IShellItem =
            unsafe { SHCreateItemFromParsingName(PCWSTR::from_raw(first_wide.as_ptr()), None) }
                .map_err(|e| io::Error::from_raw_os_error(e.code().0))?;
        let single_obj: IDataObject = unsafe { shell_item.BindToHandler(None, &BHID_DataObject) }
            .map_err(|e| io::Error::from_raw_os_error(e.code().0))?;
        unsafe { handler.Invoke(&single_obj) }.map_err(|e| io::Error::from_raw_os_error(e.code().0))
    }

    /// Launches `paths` using a custom executable path via `ShellExecuteExW`.
    pub(super) fn open_with_executable(executable: &str, paths: &[&Path]) -> io::Result<()> {
        let trimmed = executable.trim();
        if trimmed.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "executable command cannot be empty",
            ));
        }
        let Some(exe_path) = resolve_executable(trimmed) else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("executable '{executable}' not found"),
            ));
        };

        let exe_wide = to_wide_null(exe_path.as_os_str());
        let params_str = paths
            .iter()
            .map(|p| format!("\"{}\"", p.display()))
            .collect::<Vec<_>>()
            .join(" ");
        let params_wide = to_wide_null(OsStr::new(&params_str));
        let verb_wide = to_wide_null(OsStr::new("open"));

        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOASYNC,
            lpVerb: PCWSTR::from_raw(verb_wide.as_ptr()),
            lpFile: PCWSTR::from_raw(exe_wide.as_ptr()),
            lpParameters: PCWSTR::from_raw(params_wide.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };

        unsafe { ShellExecuteExW(&mut info) }.map_err(|e| io::Error::from_raw_os_error(e.code().0))
    }
}

/// macOS Launch Services / `NSWorkspace` backend (`objc2-app-kit` + `/usr/bin/open -a`).
#[cfg(target_os = "macos")]
mod macos {
    use std::collections::HashSet;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};

    use objc2_app_kit::NSWorkspace;
    use objc2_foundation::{NSString, NSURL};

    use super::{AppInfo, AppMatchKind};

    /// Lists applications registered to open `path` via `NSWorkspace::URLsForApplicationsToOpenURL:`.
    pub(super) fn applications_for(path: &Path) -> Vec<AppInfo> {
        let Some(path_str) = path.to_str() else {
            return Vec::new();
        };
        let ns_path = NSString::from_str(path_str);
        let file_url = NSURL::fileURLWithPath(&ns_path);
        let workspace = NSWorkspace::sharedWorkspace();

        let default_path = workspace
            .URLForApplicationToOpenURL(&file_url)
            .and_then(|u| u.path())
            .map(|p| PathBuf::from(p.to_string()));

        let app_urls = workspace.URLsForApplicationsToOpenURL(&file_url);
        let mut apps = Vec::with_capacity(app_urls.count());
        let mut seen_ids = HashSet::new();

        for i in 0..app_urls.count() {
            let app_url = app_urls.objectAtIndex(i);
            let Some(bundle_ns) = app_url.path() else {
                continue;
            };
            let bundle_path = PathBuf::from(bundle_ns.to_string());
            let id = bundle_path.to_string_lossy().into_owned();
            if !seen_ids.insert(id.clone()) {
                continue;
            }
            let name = bundle_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Application")
                .to_string();
            let is_default = default_path.as_ref().is_some_and(|d| d == &bundle_path);

            apps.push(AppInfo {
                id: id.clone(),
                name,
                executable: id.clone(),
                icon: Some(id),
                is_default,
                no_display: false,
                terminal: false,
                generic_name: None,
                comment: None,
                match_kind: if is_default {
                    AppMatchKind::Default
                } else {
                    AppMatchKind::Exact
                },
            });
        }

        if let Some(idx) = apps.iter().position(|a| a.is_default) {
            if idx != 0 {
                let def = apps.remove(idx);
                apps.insert(0, def);
            }
        }

        apps
    }

    /// Launches `app` with `paths` via `/usr/bin/open -a <app_bundle>`.
    /// Fails with `NotFound` if the `.app` bundle or executable no longer exists.
    pub(super) fn open_with(app: &AppInfo, paths: &[&Path]) -> io::Result<()> {
        let app_path = Path::new(&app.executable);
        if !app_path.exists() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("application '{}' not found", app.executable),
            ));
        }
        open_with_executable(&app.executable, paths)
    }

    /// Launches `paths` using an explicit `.app` bundle path or executable via `/usr/bin/open -a`.
    pub(super) fn open_with_executable(app_or_exec: &str, paths: &[&Path]) -> io::Result<()> {
        let target = app_or_exec.trim();
        if target.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "application path cannot be empty",
            ));
        }
        if target.contains('/') && !Path::new(target).exists() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("application '{target}' not found"),
            ));
        }

        let mut cmd = Command::new("/usr/bin/open");
        cmd.arg("-a").arg(target);
        if !paths.is_empty() {
            cmd.arg("--").args(paths);
        }
        let status = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .status()?;

        if !status.success() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("open -a '{target}' exited with {status}"),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod default_handler_tests {
    use super::{default_handler_first, AppInfo, AppMatchKind};

    const PHOTOS: &str = "Microsoft.Windows.Photos_8wekyb3d8bbwe!App";
    const PAINT: &str = "Microsoft.Paint_8wekyb3d8bbwe!App";
    const VIEWER: &str = r"C:\Program Files\Viewer\viewer.exe";

    fn handler(name: &str, app_id: Option<&str>) -> (AppInfo, Option<String>) {
        let app = AppInfo {
            id: name.to_string(),
            name: name.to_string(),
            executable: name.to_string(),
            icon: None,
            is_default: false,
            no_display: false,
            terminal: false,
            generic_name: None,
            comment: None,
            match_kind: AppMatchKind::Exact,
        };
        (app, app_id.map(str::to_string))
    }

    fn ids(apps: &[AppInfo]) -> Vec<&str> {
        apps.iter().map(|app| app.id.as_str()).collect()
    }

    #[track_caller]
    fn assert_only_first_is_default(apps: &[AppInfo]) {
        for (index, app) in apps.iter().enumerate() {
            assert_eq!(app.is_default, index == 0, "{} at {index}", app.id);
            assert_eq!(app.match_kind == AppMatchKind::Default, index == 0);
        }
    }

    #[test]
    fn packaged_default_is_found_by_app_id_when_its_name_is_not_a_path() {
        let apps = default_handler_first(
            vec![
                handler(VIEWER, None),
                handler("Paint", Some(PAINT)),
                handler("Photos", Some(PHOTOS)),
            ],
            None,
            Some(&PHOTOS.to_uppercase()),
        );

        assert_eq!(ids(&apps), ["Photos", VIEWER, "Paint"]);
        assert_only_first_is_default(&apps);
    }

    #[test]
    fn handler_named_by_its_app_id_is_the_default() {
        let apps = default_handler_first(
            vec![handler(VIEWER, None), handler(PHOTOS, None)],
            None,
            Some(PHOTOS),
        );

        assert_eq!(ids(&apps), [PHOTOS, VIEWER]);
        assert_only_first_is_default(&apps);
    }

    #[test]
    fn classic_default_is_found_by_executable_in_any_case() {
        let apps = default_handler_first(
            vec![handler("Photos", Some(PHOTOS)), handler(VIEWER, None)],
            Some(&VIEWER.to_uppercase()),
            None,
        );

        assert_eq!(ids(&apps), [VIEWER, "Photos"]);
        assert_only_first_is_default(&apps);
    }

    #[test]
    fn classic_default_is_found_by_executable_when_its_app_id_matches_no_handler() {
        let apps = default_handler_first(
            vec![handler("Photos", Some(PHOTOS)), handler(VIEWER, None)],
            Some(VIEWER),
            Some("Vendor.Viewer"),
        );

        assert_eq!(ids(&apps), [VIEWER, "Photos"]);
        assert_only_first_is_default(&apps);
    }

    #[test]
    fn app_id_wins_when_another_handler_has_the_default_executable() {
        let apps = default_handler_first(
            vec![handler(VIEWER, None), handler("Photos", Some(PHOTOS))],
            Some(VIEWER),
            Some(PHOTOS),
        );

        assert_eq!(ids(&apps), ["Photos", VIEWER]);
        assert_only_first_is_default(&apps);
    }

    #[test]
    fn executable_chooses_between_handlers_that_share_an_app_id() {
        let writer = r"C:\Suite\writer.exe";
        let apps = default_handler_first(
            vec![
                handler(writer, Some("Vendor.Suite")),
                handler(VIEWER, Some("Vendor.Suite")),
            ],
            Some(VIEWER),
            Some("Vendor.Suite"),
        );

        assert_eq!(ids(&apps), [VIEWER, writer]);
        assert_only_first_is_default(&apps);
    }

    #[test]
    fn no_handler_is_the_default_without_a_match() {
        for (executable, app_id) in [
            (None, None),
            (Some(""), Some("")),
            (Some(r"C:\other.exe"), Some("Other!App")),
        ] {
            let apps = default_handler_first(
                vec![handler("", Some("")), handler("Photos", Some(PHOTOS))],
                executable,
                app_id,
            );

            assert_eq!(ids(&apps), ["", "Photos"]);
            assert!(apps.iter().all(|app| !app.is_default));
        }
    }
}
