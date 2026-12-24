//! File, folder, and drive properties inspection, recursive sizing, rich content metadata,
//! permission updates, and streaming checksum computation.

use std::collections::HashSet;
#[cfg(unix)]
use std::ffi::{CString, OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use chrono::{Datelike, TimeZone};
use crc32fast::Hasher as Crc32Hasher;
use hayro::hayro_syntax::Pdf;
use image::{ImageDecoder, ImageFormat, ImageReader, Limits};
use md5::{Digest as _, Md5};
use resvg::usvg;
use sha1::Sha1;
use sha2::{Sha256, Sha512};

use crate::archive::{is_archive_path, list_archive_entries, ExtractOptions};
use crate::drives::UnmountedDrive;
use crate::format::{format_date_long, format_size};
use crate::open_with::{
    applications_for, executable_kind, resolve_mime_info, AppInfo, ExecutableKind,
};
use crate::thumbnail::parse_untrusted_svg;
use crate::{file_access, is_hidden_entry, FileAccess};

const PROGRESS_THROTTLE: Duration = Duration::from_millis(80);
const HASH_CHUNK_SIZE: usize = 256 * 1024;
const MAX_TEXT_INSPECT_BYTES: u64 = 2 * 1024 * 1024;
const MAX_SVG_INSPECT_BYTES: u64 = 4 * 1024 * 1024;
const MAX_PDF_INSPECT_BYTES: u64 = 32 * 1024 * 1024;
const MAX_IMAGE_META_ALLOC: u64 = 64 * 1024 * 1024;
const MAX_MEDIA_HEADER_BYTES: usize = 128 * 1024;
const MAX_XATTR_COUNT: usize = 64;
const MAX_XATTR_PREVIEW_BYTES: usize = 256;

const MONTHS_PT: [&str; 12] = [
    "jan", "fev", "mar", "abr", "mai", "jun", "jul", "ago", "set", "out", "nov", "dez",
];

/// Formats an integer with `.` thousands separators (pt-BR convention), e.g. `85.484.953`.
pub fn format_count_pt(value: u64) -> String {
    let raw = value.to_string();
    let bytes = raw.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len + len / 3);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (len - i).is_multiple_of(3) {
            out.push('.');
        }
        out.push(b as char);
    }
    out
}

/// Formats an exact byte count in Portuguese (`0 bytes`, `1 byte`, `85.484.953 bytes`).
pub fn format_bytes_exact(bytes: u64) -> String {
    if bytes == 1 {
        "1 byte".to_string()
    } else {
        format!("{} bytes", format_count_pt(bytes))
    }
}

/// Formats human size alongside exact bytes, e.g. `81,5 MB (85.484.953 bytes)`.
pub fn format_size_with_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format_bytes_exact(bytes)
    } else {
        format!(
            "{} ({})",
            format_size(Some(bytes)),
            format_bytes_exact(bytes)
        )
    }
}

/// Formats a timestamp with seconds in the given timezone, e.g. `27 dez 2025 15:46:01`.
pub fn format_date_full<Tz: TimeZone>(time: Option<SystemTime>, tz: &Tz) -> String {
    let Some(time) = time else {
        return "—".to_string();
    };
    let dt = match time.duration_since(std::time::UNIX_EPOCH) {
        Ok(after) => chrono::DateTime::<chrono::Utc>::UNIX_EPOCH
            .checked_add_signed(chrono::TimeDelta::from_std(after).unwrap_or_default()),
        Err(before) => chrono::DateTime::<chrono::Utc>::UNIX_EPOCH
            .checked_sub_signed(chrono::TimeDelta::from_std(before.duration()).unwrap_or_default()),
    };
    let Some(utc) = dt else {
        return format_date_long(Some(time), tz);
    };
    let local = utc.with_timezone(tz).naive_local();
    let month = MONTHS_PT[local.month0() as usize];
    format!(
        "{:02} {month} {} {}",
        local.day(),
        local.year(),
        local.format("%H:%M:%S")
    )
}

/// POSIX permissions and ownership metadata for a local entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnixPermissionsInfo {
    /// Low 12 permission bits (`0o7777`: special bits + rwx for owner/group/other).
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub owner_name: Option<String>,
    pub group_name: Option<String>,
    /// True when the current effective user owns the entry or is root.
    pub can_modify: bool,
}

impl UnixPermissionsInfo {
    pub fn octal_string(&self) -> String {
        format!("{:04o}", self.mode & 0o7777)
    }

    pub fn symbolic_string(&self) -> String {
        let m = self.mode;
        let mut s = String::with_capacity(9);
        s.push(if m & 0o400 != 0 { 'r' } else { '-' });
        s.push(if m & 0o200 != 0 { 'w' } else { '-' });
        s.push(match (m & 0o100 != 0, m & 0o4000 != 0) {
            (true, true) => 's',
            (false, true) => 'S',
            (true, false) => 'x',
            (false, false) => '-',
        });
        s.push(if m & 0o040 != 0 { 'r' } else { '-' });
        s.push(if m & 0o020 != 0 { 'w' } else { '-' });
        s.push(match (m & 0o010 != 0, m & 0o2000 != 0) {
            (true, true) => 's',
            (false, true) => 'S',
            (true, false) => 'x',
            (false, false) => '-',
        });
        s.push(if m & 0o004 != 0 { 'r' } else { '-' });
        s.push(if m & 0o002 != 0 { 'w' } else { '-' });
        s.push(match (m & 0o001 != 0, m & 0o1000 != 0) {
            (true, true) => 't',
            (false, true) => 'T',
            (true, false) => 'x',
            (false, false) => '-',
        });
        s
    }

    pub fn owner_display(&self) -> String {
        match &self.owner_name {
            Some(name) => format!("{name} ({})", self.uid),
            None => self.uid.to_string(),
        }
    }

    pub fn group_display(&self) -> String {
        match &self.group_name {
            Some(name) => format!("{name} ({})", self.gid),
            None => self.gid.to_string(),
        }
    }
}

/// Windows file attribute flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowsAttributesInfo {
    pub readonly: bool,
    pub hidden: bool,
    pub system: bool,
    pub archive: bool,
    pub compressed: bool,
    pub encrypted: bool,
}

/// Low-level Unix inode and block allocation information.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InodeInfo {
    pub inode: u64,
    pub device_id: u64,
    pub hard_links: u64,
    pub blocks: u64,
    pub io_block_size: u64,
}

/// Filesystem and mount-point metadata for a mounted path or volume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountProperties {
    pub filesystem_type: String,
    pub mount_point: PathBuf,
    pub mounted_from: String,
    pub mount_options: Option<String>,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub available_bytes: u64,
    pub is_read_only: bool,
    pub block_size: Option<u64>,
    pub total_inodes: Option<u64>,
    pub free_inodes: Option<u64>,
}

impl MountProperties {
    pub fn used_bytes(&self) -> u64 {
        self.total_bytes.saturating_sub(self.available_bytes)
    }

    pub fn used_ratio(&self) -> Option<f32> {
        (self.total_bytes > 0)
            .then(|| (self.used_bytes() as f64 / self.total_bytes as f64).clamp(0.0, 1.0) as f32)
    }

    pub fn used_percent(&self) -> Option<u32> {
        self.used_ratio().map(|r| (r * 100.0).round() as u32)
    }

    pub fn free_space_summary(&self) -> String {
        if self.total_bytes == 0 {
            return "—".to_string();
        }
        let pct = self.used_percent().unwrap_or(0);
        format!(
            "{} livres de {} ({pct}% usados)",
            format_size(Some(self.available_bytes)),
            format_size(Some(self.total_bytes))
        )
    }
}

/// Hardware and partition-level details for a storage volume or drive.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DriveHardwareInfo {
    pub device: Option<String>,
    pub label: Option<String>,
    pub uuid: Option<String>,
    pub part_uuid: Option<String>,
    pub partition_table: Option<String>,
    pub partition_type: Option<String>,
    pub disk_kind: Option<String>,
    pub vendor: Option<String>,
    pub model: Option<String>,
    pub serial: Option<String>,
    pub connection_bus: Option<String>,
    pub rotation_rate: Option<u32>,
    pub removable: bool,
    pub ejectable: bool,
}

/// Complete properties snapshot for a mounted or unmounted storage drive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveProperties {
    pub name: String,
    pub is_mounted: bool,
    pub mount: Option<MountProperties>,
    pub hardware: DriveHardwareInfo,
    pub unmounted_total_bytes: Option<u64>,
    pub unmounted_filesystem: Option<String>,
}

/// Complete metadata snapshot for a local file, folder, or symlink.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileProperties {
    pub name: String,
    pub path: PathBuf,
    pub parent: Option<PathBuf>,
    pub is_dir: bool,
    pub is_file: bool,
    pub is_symlink: bool,
    pub is_hidden: bool,
    pub is_executable: bool,
    pub symlink_target: Option<PathBuf>,
    pub symlink_resolved: Option<PathBuf>,
    pub symlink_broken: bool,
    pub type_label: String,
    pub mime_type: Option<String>,
    pub default_app: Option<AppInfo>,
    pub size_bytes: u64,
    pub size_on_disk_bytes: Option<u64>,
    pub is_sparse: bool,
    pub created: Option<SystemTime>,
    pub modified: Option<SystemTime>,
    pub accessed: Option<SystemTime>,
    pub changed: Option<SystemTime>,
    pub access: Option<FileAccess>,
    pub unix_permissions: Option<UnixPermissionsInfo>,
    pub windows_attributes: Option<WindowsAttributesInfo>,
    pub inode: Option<InodeInfo>,
    pub xattrs: Vec<(String, String)>,
    pub mount: Option<MountProperties>,
}

/// Progress/final statistics from a recursive directory or multi-selection walk.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DirSizeStats {
    pub total_bytes: u64,
    pub size_on_disk_bytes: u64,
    pub file_count: u64,
    pub dir_count: u64,
    pub symlink_count: u64,
    pub error_count: u64,
    pub completed: bool,
    pub cancelled: bool,
}

impl DirSizeStats {
    pub fn items_summary(&self) -> String {
        let files = if self.file_count == 1 {
            "1 arquivo".to_string()
        } else {
            format!("{} arquivos", format_count_pt(self.file_count))
        };
        let dirs = if self.dir_count == 1 {
            "1 subpasta".to_string()
        } else {
            format!("{} subpastas", format_count_pt(self.dir_count))
        };
        let mut out = format!("{files}, {dirs}");
        if self.symlink_count > 0 {
            let links = if self.symlink_count == 1 {
                "1 link".to_string()
            } else {
                format!("{} links", format_count_pt(self.symlink_count))
            };
            out.push_str(&format!(", {links}"));
        }
        if self.error_count > 0 {
            let errs = if self.error_count == 1 {
                "1 item inacessível".to_string()
            } else {
                format!("{} itens inacessíveis", format_count_pt(self.error_count))
            };
            out.push_str(&format!(" ({errs})"));
        }
        out
    }
}

/// One labeled metadata entry in the Details tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetailRow {
    pub label: String,
    pub value: String,
    pub is_mono: bool,
    pub copyable: bool,
}

impl DetailRow {
    pub fn text(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
            is_mono: false,
            copyable: false,
        }
    }

    pub fn data(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
            is_mono: true,
            copyable: false,
        }
    }

    pub fn copyable_data(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
            is_mono: true,
            copyable: true,
        }
    }
}

/// A titled group of rows in the Details tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetailSection {
    pub title: String,
    pub rows: Vec<DetailRow>,
}

/// Multi-algorithm checksum digest computed in a single streaming pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileHashes {
    pub crc32: String,
    pub md5: String,
    pub sha1: String,
    pub sha256: String,
    pub sha512: String,
    pub bytes_hashed: u64,
}

/// Streaming progress during checksum calculation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HashProgress {
    pub bytes_hashed: u64,
    pub total_bytes: u64,
}

/// Matches a user-supplied hex hash string against all computed digests (case-insensitive).
pub fn match_expected_hash(hashes: &FileHashes, expected: &str) -> Option<&'static str> {
    let clean: String = expected
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-' && *c != ':')
        .map(|c| c.to_ascii_lowercase())
        .collect();
    if clean.is_empty() {
        return None;
    }
    if clean == hashes.sha256 {
        Some("SHA-256")
    } else if clean == hashes.sha512 {
        Some("SHA-512")
    } else if clean == hashes.sha1 {
        Some("SHA-1")
    } else if clean == hashes.md5 {
        Some("MD5")
    } else if clean == hashes.crc32 {
        Some("CRC32")
    } else {
        None
    }
}

/// Human-friendly Portuguese type description for a local path.
pub fn describe_file_type(
    path: &Path,
    is_dir: bool,
    is_symlink: bool,
    mime: Option<&str>,
) -> String {
    if is_symlink {
        if is_dir {
            return "Link simbólico para pasta".to_string();
        }
        return "Link simbólico".to_string();
    }
    if is_dir {
        return "Pasta".to_string();
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    let by_ext = match ext.as_str() {
        "png" => Some("Imagem PNG"),
        "jpg" | "jpeg" => Some("Imagem JPEG"),
        "webp" => Some("Imagem WebP"),
        "gif" => Some("Imagem GIF"),
        "svg" => Some("Imagem vetorial SVG"),
        "bmp" => Some("Imagem BMP"),
        "ico" => Some("Ícone"),
        "tif" | "tiff" => Some("Imagem TIFF"),
        "avif" => Some("Imagem AVIF"),
        "qoi" => Some("Imagem QOI"),
        "pdf" => Some("Documento PDF"),
        "md" | "markdown" => Some("Documento Markdown"),
        "txt" => Some("Documento de texto"),
        "json" => Some("Documento JSON"),
        "toml" => Some("Configuração TOML"),
        "yaml" | "yml" => Some("Configuração YAML"),
        "xml" => Some("Documento XML"),
        "html" | "htm" => Some("Página HTML"),
        "css" => Some("Folha de estilo CSS"),
        "rs" => Some("Código-fonte Rust"),
        "py" => Some("Script Python"),
        "js" | "mjs" | "cjs" => Some("Script JavaScript"),
        "ts" | "tsx" => Some("Código TypeScript"),
        "c" | "h" => Some("Código-fonte C"),
        "cpp" | "cc" | "cxx" | "hpp" => Some("Código-fonte C++"),
        "go" => Some("Código-fonte Go"),
        "java" => Some("Código-fonte Java"),
        "sh" | "bash" | "zsh" => Some("Script Shell"),
        "zip" => Some("Arquivo ZIP"),
        "7z" => Some("Arquivo 7-Zip"),
        "tar" => Some("Arquivo TAR"),
        "gz" | "tgz" => Some("Arquivo compactado Gzip"),
        "xz" | "txz" => Some("Arquivo compactado XZ"),
        "zst" | "tzst" => Some("Arquivo compactado Zstandard"),
        "bz2" | "tbz2" => Some("Arquivo compactado Bzip2"),
        "mp3" => Some("Áudio MP3"),
        "flac" => Some("Áudio FLAC"),
        "wav" => Some("Áudio WAV"),
        "ogg" | "opus" => Some("Áudio Ogg"),
        "m4a" | "aac" => Some("Áudio AAC"),
        "mp4" | "m4v" => Some("Vídeo MP4"),
        "mkv" => Some("Vídeo Matroska"),
        "webm" => Some("Vídeo WebM"),
        "mov" => Some("Vídeo QuickTime"),
        "avi" => Some("Vídeo AVI"),
        "desktop" => Some("Atalho de aplicativo (.desktop)"),
        "appimage" => Some("Aplicativo AppImage"),
        "exe" => Some("Executável Windows"),
        "dll" => Some("Biblioteca dinâmica Windows"),
        "so" => Some("Biblioteca compartilhada"),
        "iso" | "img" => Some("Imagem de disco"),
        "deb" => Some("Pacote Debian"),
        "rpm" => Some("Pacote RPM"),
        "ttf" | "otf" | "woff" | "woff2" => Some("Arquivo de fonte"),
        "csv" => Some("Planilha CSV"),
        "docx" | "odt" => Some("Documento de texto"),
        "xlsx" | "ods" => Some("Planilha"),
        "pptx" | "odp" => Some("Apresentação"),
        "db" | "sqlite" | "sqlite3" => Some("Banco de dados SQLite"),
        _ => None,
    };
    if let Some(label) = by_ext {
        return label.to_string();
    }
    if let Some(mime) = mime {
        if mime.starts_with("image/") {
            return "Imagem".to_string();
        }
        if mime.starts_with("audio/") {
            return "Arquivo de áudio".to_string();
        }
        if mime.starts_with("video/") {
            return "Arquivo de vídeo".to_string();
        }
        if mime.starts_with("text/") {
            return "Arquivo de texto".to_string();
        }
        if mime == "application/x-executable" || mime == "application/x-pie-executable" {
            return "Executável".to_string();
        }
    }
    "Arquivo".to_string()
}

/// Inspects basic, permission, inode, xattr, and mount properties of a local `path`.
///
/// Must be called off the UI thread.
pub fn inspect_path_properties(path: &Path) -> io::Result<FileProperties> {
    let sym_meta = fs::symlink_metadata(path)?;
    let is_symlink = sym_meta.file_type().is_symlink();
    let symlink_target = is_symlink.then(|| fs::read_link(path).ok()).flatten();
    let target_meta = if is_symlink {
        fs::metadata(path).ok()
    } else {
        Some(sym_meta.clone())
    };
    let symlink_broken = is_symlink && target_meta.is_none();
    let symlink_resolved = if is_symlink && !symlink_broken {
        fs::canonicalize(path).ok()
    } else {
        None
    };

    let effective_meta = target_meta.as_ref().unwrap_or(&sym_meta);
    let is_dir = effective_meta.is_dir();
    let is_file = effective_meta.is_file();

    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| path.display().to_string());
    let parent = path.parent().map(Path::to_path_buf);

    let is_hidden = path
        .file_name()
        .is_some_and(|n| is_hidden_entry(n, Some(effective_meta)));
    let exec_kind = if is_file && !symlink_broken {
        executable_kind(path)
    } else {
        ExecutableKind::None
    };
    let runs_without_exec_bit = match exec_kind {
        ExecutableKind::None => false,
        ExecutableKind::NativeBinary | ExecutableKind::Script => cfg!(not(unix)),
        ExecutableKind::AppImage
        | ExecutableKind::DesktopEntry
        | ExecutableKind::WindowsExecutable => true,
    };
    let is_executable = runs_without_exec_bit || is_unix_executable(effective_meta);

    let mime_type = if is_dir {
        Some("inode/directory".to_string())
    } else if symlink_broken {
        None
    } else {
        resolve_mime_info(path).map(|info| info.mime)
    };
    let type_label = describe_file_type(path, is_dir, is_symlink, mime_type.as_deref());

    let default_app = if symlink_broken {
        None
    } else {
        let apps = applications_for(path);
        apps.iter()
            .find(|a| a.is_default)
            .or_else(|| apps.first())
            .cloned()
    };

    let size_bytes = if is_symlink {
        target_meta
            .as_ref()
            .map_or(sym_meta.len(), fs::Metadata::len)
    } else {
        effective_meta.len()
    };
    let size_on_disk_bytes = size_on_disk(path, effective_meta);
    let is_sparse =
        is_file && size_bytes > 0 && size_on_disk_bytes.is_some_and(|disk| disk < size_bytes);

    let created = effective_meta.created().ok();
    let modified = effective_meta.modified().ok();
    let accessed = effective_meta.accessed().ok();
    let changed = unix_ctime(effective_meta);

    let access = if symlink_broken {
        None
    } else {
        file_access(path, effective_meta)
    };
    let unix_permissions = unix_permissions_info(effective_meta);
    let windows_attributes = windows_attributes_info(effective_meta);
    let inode = unix_inode_info(effective_meta);
    let xattrs = read_xattrs(path);
    let mount = inspect_mount_properties(path);

    Ok(FileProperties {
        name,
        path: path.to_path_buf(),
        parent,
        is_dir,
        is_file,
        is_symlink,
        is_hidden,
        is_executable,
        symlink_target,
        symlink_resolved,
        symlink_broken,
        type_label,
        mime_type,
        default_app,
        size_bytes,
        size_on_disk_bytes,
        is_sparse,
        created,
        modified,
        accessed,
        changed,
        access,
        unix_permissions,
        windows_attributes,
        inode,
        xattrs,
        mount,
    })
}

/// Inspects filesystem & mount-point statistics for the volume holding `path`.
pub fn inspect_mount_properties(path: &Path) -> Option<MountProperties> {
    #[cfg(target_os = "linux")]
    {
        inspect_mount_linux(path)
    }
    #[cfg(target_os = "macos")]
    {
        inspect_mount_macos(path)
    }
    #[cfg(windows)]
    {
        inspect_mount_windows(path)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = path;
        None
    }
}

/// Inspects a mounted storage volume for the Drive Properties view.
pub fn inspect_mounted_drive_properties(
    mount_point: &Path,
    fallback_name: &str,
    fallback_removable: bool,
) -> DriveProperties {
    let mount = inspect_mount_properties(mount_point);
    let mut hardware = DriveHardwareInfo {
        removable: fallback_removable,
        ..Default::default()
    };

    if let Some(ref m) = mount {
        if !m.mounted_from.is_empty() {
            hardware.device = Some(m.mounted_from.clone());
        }
    }

    enrich_drive_hardware_from_sysinfo(mount_point, &mut hardware);
    #[cfg(target_os = "linux")]
    enrich_linux_drive_hardware(
        Some(mount_point),
        hardware.device.clone().as_deref(),
        &mut hardware,
    );

    let name = hardware
        .label
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_name)
        .to_string();

    DriveProperties {
        name,
        is_mounted: true,
        mount,
        hardware,
        unmounted_total_bytes: None,
        unmounted_filesystem: None,
    }
}

/// Inspects an unmounted storage drive for the Drive Properties view.
pub fn inspect_unmounted_drive_properties(drive: &UnmountedDrive) -> DriveProperties {
    let mut hardware = DriveHardwareInfo {
        device: (!drive.device.is_empty()).then(|| drive.device.clone()),
        label: (!drive.name.is_empty()).then(|| drive.name.clone()),
        removable: true,
        ..Default::default()
    };

    #[cfg(target_os = "linux")]
    enrich_linux_drive_hardware(None, Some(drive.device.as_str()), &mut hardware);

    DriveProperties {
        name: drive.name.clone(),
        is_mounted: false,
        mount: None,
        hardware,
        unmounted_total_bytes: (drive.total_space > 0).then_some(drive.total_space),
        unmounted_filesystem: (!drive.file_system.is_empty()).then(|| drive.file_system.clone()),
    }
}

/// Walks `roots` recursively without following symlinks, accumulating total bytes, size on disk,
/// and entry counts while deduplicating hard links by `(dev, ino)` on Unix.
pub fn compute_dir_stats<F>(
    roots: &[PathBuf],
    cancel: &AtomicBool,
    mut on_progress: F,
) -> DirSizeStats
where
    F: FnMut(&DirSizeStats),
{
    let mut stats = DirSizeStats::default();
    let mut seen_hardlinks: HashSet<(u64, u64)> = HashSet::new();
    let mut stack: Vec<PathBuf> = Vec::new();
    let mut last_report = Instant::now();

    let single_dir_root =
        roots.len() == 1 && fs::symlink_metadata(&roots[0]).is_ok_and(|m| m.is_dir());

    for root in roots {
        if cancel.load(Ordering::Relaxed) {
            stats.cancelled = true;
            return stats;
        }
        match fs::symlink_metadata(root) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    stats.symlink_count += 1;
                    stats.total_bytes = stats.total_bytes.saturating_add(meta.len());
                    if let Some(disk) = size_on_disk(root, &meta) {
                        stats.size_on_disk_bytes = stats.size_on_disk_bytes.saturating_add(disk);
                    }
                } else if meta.is_dir() {
                    if !single_dir_root {
                        stats.dir_count += 1;
                    }
                    if let Some(disk) = size_on_disk(root, &meta) {
                        stats.size_on_disk_bytes = stats.size_on_disk_bytes.saturating_add(disk);
                    }
                    stack.push(root.clone());
                } else {
                    stats.file_count += 1;
                    if should_count_inode(&meta, &mut seen_hardlinks) {
                        stats.total_bytes = stats.total_bytes.saturating_add(meta.len());
                        if let Some(disk) = size_on_disk(root, &meta) {
                            stats.size_on_disk_bytes =
                                stats.size_on_disk_bytes.saturating_add(disk);
                        }
                    }
                }
            }
            Err(_) => {
                stats.error_count += 1;
            }
        }
    }

    while let Some(dir) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            stats.cancelled = true;
            return stats;
        }
        let read_dir = match fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(_) => {
                stats.error_count += 1;
                continue;
            }
        };
        for item in read_dir {
            if cancel.load(Ordering::Relaxed) {
                stats.cancelled = true;
                return stats;
            }
            let Ok(entry) = item else {
                stats.error_count += 1;
                continue;
            };
            let path = entry.path();
            let meta = match fs::symlink_metadata(&path) {
                Ok(m) => m,
                Err(_) => {
                    stats.error_count += 1;
                    continue;
                }
            };
            if meta.file_type().is_symlink() {
                stats.symlink_count += 1;
                stats.total_bytes = stats.total_bytes.saturating_add(meta.len());
                if let Some(disk) = size_on_disk(&path, &meta) {
                    stats.size_on_disk_bytes = stats.size_on_disk_bytes.saturating_add(disk);
                }
            } else if meta.is_dir() {
                stats.dir_count += 1;
                if let Some(disk) = size_on_disk(&path, &meta) {
                    stats.size_on_disk_bytes = stats.size_on_disk_bytes.saturating_add(disk);
                }
                stack.push(path);
            } else {
                stats.file_count += 1;
                if should_count_inode(&meta, &mut seen_hardlinks) {
                    stats.total_bytes = stats.total_bytes.saturating_add(meta.len());
                    if let Some(disk) = size_on_disk(&path, &meta) {
                        stats.size_on_disk_bytes = stats.size_on_disk_bytes.saturating_add(disk);
                    }
                }
            }

            if last_report.elapsed() >= PROGRESS_THROTTLE {
                on_progress(&stats);
                last_report = Instant::now();
            }
        }
    }

    stats.completed = true;
    on_progress(&stats);
    stats
}

/// Computes CRC32, MD5, SHA-1, SHA-256, and SHA-512 in a single streaming pass over `path`.
///
/// Returns `Ok(None)` when cancelled.
pub fn compute_file_hashes<F>(
    path: &Path,
    cancel: &AtomicBool,
    mut on_progress: F,
) -> io::Result<Option<FileHashes>>
where
    F: FnMut(HashProgress),
{
    let meta = fs::metadata(path)?;
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "checksums are only supported for regular files",
        ));
    }
    let total_bytes = meta.len();
    let mut file = File::open(path)?;
    let mut buf = vec![0u8; HASH_CHUNK_SIZE];

    let mut crc = Crc32Hasher::new();
    let mut md5 = Md5::new();
    let mut sha1 = Sha1::new();
    let mut sha256 = Sha256::new();
    let mut sha512 = Sha512::new();

    let mut bytes_hashed = 0u64;
    let mut last_report = Instant::now();

    loop {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        let chunk = &buf[..n];
        crc.update(chunk);
        md5.update(chunk);
        sha1.update(chunk);
        sha256.update(chunk);
        sha512.update(chunk);
        bytes_hashed = bytes_hashed.saturating_add(n as u64);

        if last_report.elapsed() >= PROGRESS_THROTTLE {
            on_progress(HashProgress {
                bytes_hashed,
                total_bytes,
            });
            last_report = Instant::now();
        }
    }

    on_progress(HashProgress {
        bytes_hashed,
        total_bytes,
    });

    Ok(Some(FileHashes {
        crc32: format!("{:08x}", crc.finalize()),
        md5: hex_lower(&md5.finalize()),
        sha1: hex_lower(&sha1.finalize()),
        sha256: hex_lower(&sha256.finalize()),
        sha512: hex_lower(&sha512.finalize()),
        bytes_hashed,
    }))
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Applies POSIX permission mode bits (`0o7777`) to `path`, optionally recursively on directories.
/// Returns the number of entries updated.
#[cfg(unix)]
pub fn apply_unix_permissions(
    path: &Path,
    mode: u32,
    recursive: bool,
    cancel: &AtomicBool,
) -> io::Result<u64> {
    use std::os::unix::fs::PermissionsExt;
    let mode = mode & 0o7777;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    let mut updated = 1u64;

    if !recursive {
        return Ok(updated);
    }
    let Ok(root) = open_dir_nofollow(path) else {
        return Ok(updated);
    };

    // Each directory stays open while its subtree is processed, so nobody can swap one for a
    // symlink and redirect the change outside `path`. Depth first keeps one descriptor per level.
    let subdirs = chmod_dir_entries(&root, path, mode, cancel, &mut updated);
    let mut stack = vec![(root, path.to_path_buf(), subdirs)];
    while let Some((dir, dir_path, subdirs)) = stack.last_mut() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let Some(name) = subdirs.pop() else {
            stack.pop();
            continue;
        };
        let Ok(child) = open_subdir_nofollow(dir, &name) else {
            continue;
        };
        let child_path = dir_path.join(&name);
        let child_subdirs = chmod_dir_entries(&child, &child_path, mode, cancel, &mut updated);
        stack.push((child, child_path, child_subdirs));
    }

    Ok(updated)
}

/// Changes the entries of the open directory `dir`, except symlinks, and returns the names of its
/// subdirectories. `path` only supplies the names: every change goes through `dir`.
#[cfg(unix)]
fn chmod_dir_entries(
    dir: &File,
    path: &Path,
    mode: u32,
    cancel: &AtomicBool,
    updated: &mut u64,
) -> Vec<OsString> {
    let mut subdirs = Vec::new();
    let Ok(read_dir) = fs::read_dir(path) else {
        return subdirs;
    };
    for item in read_dir.flatten() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let Ok(file_type) = item.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        if chmod_at_nofollow(dir, &item.file_name(), mode).is_ok() {
            *updated += 1;
        }
        if file_type.is_dir() {
            subdirs.push(item.file_name());
        }
    }
    subdirs
}

#[cfg(unix)]
fn open_dir_nofollow(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
}

#[cfg(unix)]
fn open_subdir_nofollow(dir: &File, name: &OsStr) -> io::Result<File> {
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    let name = CString::new(name.as_bytes())?;
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: `dir` is an open descriptor and `name` a NUL-terminated string, both alive here.
    let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `openat` just returned this descriptor and nothing else owns it.
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// Unlike `open` + `fchmod`, this also works on files the user owns but cannot read.
#[cfg(unix)]
fn chmod_at_nofollow(dir: &File, name: &OsStr, mode: u32) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    let name = CString::new(name.as_bytes())?;
    // SAFETY: `dir` is an open descriptor and `name` a NUL-terminated string, both alive here.
    let rc = unsafe {
        libc::fchmodat(
            dir.as_raw_fd(),
            name.as_ptr(),
            mode as libc::mode_t,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(unix))]
pub fn apply_unix_permissions(
    _path: &Path,
    _mode: u32,
    _recursive: bool,
    _cancel: &AtomicBool,
) -> io::Result<u64> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "POSIX permissions are not supported on this platform",
    ))
}

/// Sets or clears the read-only attribute on a local file.
pub fn apply_windows_readonly(path: &Path, readonly: bool) -> io::Result<()> {
    let mut perms = fs::metadata(path)?.permissions();
    perms.set_readonly(readonly);
    fs::set_permissions(path, perms)
}

/// Extracts rich, file-type-specific metadata sections (image/EXIF, SVG, PDF, archive, audio/video,
/// executable/desktop, text stats). Bounded and panic-safe; run off the UI thread.
///
/// Returns no sections if `cancel` is set before the inspection ends. Only tar and zip listings
/// are interrupted midway; any other step finishes first.
pub fn inspect_content_details(path: &Path, cancel: &Arc<AtomicBool>) -> Vec<DetailSection> {
    let Ok(meta) = fs::metadata(path) else {
        return Vec::new();
    };
    if !meta.is_file() {
        return Vec::new();
    }

    panic::catch_unwind(AssertUnwindSafe(|| {
        inspect_content_details_inner(path, meta.len(), cancel)
    }))
    .unwrap_or_default()
}

fn inspect_content_details_inner(
    path: &Path,
    file_len: u64,
    cancel: &Arc<AtomicBool>,
) -> Vec<DetailSection> {
    let mut sections = Vec::new();
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();

    // 1. SVG
    if ext == "svg" {
        if let Some(sec) = inspect_svg_details(path, file_len) {
            sections.push(sec);
        }
    }

    // 2. Raster images + EXIF
    if matches!(
        ext.as_str(),
        "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "webp"
            | "bmp"
            | "ico"
            | "tif"
            | "tiff"
            | "tga"
            | "qoi"
            | "pnm"
    ) {
        sections.extend(inspect_image_details(path));
    }

    // 3. PDF
    if ext == "pdf" {
        sections.extend(inspect_pdf_details(path, file_len));
    }

    // 4. Archives
    if is_archive_path(path) {
        if let Some(sec) = inspect_archive_details(path, file_len, cancel) {
            sections.push(sec);
        }
    }

    // 5. Audio / Video container headers
    if matches!(
        ext.as_str(),
        "wav" | "flac" | "mp3" | "mp4" | "m4a" | "m4v" | "mov"
    ) {
        if let Some(sec) = inspect_media_details(path, &ext) {
            sections.push(sec);
        }
    }

    // 6. Desktop entries
    if ext == "desktop" {
        if let Some(sec) = inspect_desktop_details(path, file_len) {
            sections.push(sec);
        }
    }

    // Steps 1 to 6 are exclusive by extension, so only 7 and 8 can follow a cancelled step.
    if cancel.load(Ordering::Relaxed) {
        return Vec::new();
    }

    // 7. Binaries (ELF / PE)
    if sections.is_empty() || matches!(ext.as_str(), "exe" | "dll" | "so" | "bin" | "appimage" | "")
    {
        if let Some(sec) = inspect_binary_header_details(path) {
            sections.push(sec);
        }
    }

    // 8. Text & code analysis (when not a known binary format)
    let skip_text = matches!(
        ext.as_str(),
        "png"
            | "jpg"
            | "jpeg"
            | "gif"
            | "webp"
            | "bmp"
            | "ico"
            | "tif"
            | "tiff"
            | "tga"
            | "qoi"
            | "pdf"
            | "zip"
            | "7z"
            | "tar"
            | "gz"
            | "xz"
            | "zst"
            | "bz2"
            | "mp3"
            | "flac"
            | "wav"
            | "ogg"
            | "mp4"
            | "mkv"
            | "webm"
            | "mov"
            | "exe"
            | "dll"
            | "so"
            | "iso"
    );
    if cancel.load(Ordering::Relaxed) {
        return Vec::new();
    }
    if !skip_text {
        if let Some(sec) = inspect_text_details(path, file_len) {
            sections.push(sec);
        }
    }

    if cancel.load(Ordering::Relaxed) {
        return Vec::new();
    }
    sections
}

// --- Image & EXIF inspection ---

fn inspect_image_details(path: &Path) -> Vec<DetailSection> {
    let Ok(file) = File::open(path) else {
        return Vec::new();
    };
    let Ok(mut reader) = ImageReader::new(BufReader::new(file)).with_guessed_format() else {
        return Vec::new();
    };
    let format = reader.format();
    let mut limits = Limits::default();
    limits.max_alloc = Some(MAX_IMAGE_META_ALLOC);
    reader.limits(limits);

    let Ok(mut decoder) = reader.into_decoder() else {
        return Vec::new();
    };
    let (w, h) = decoder.dimensions();
    let color = decoder.color_type();
    let orientation = decoder.orientation().ok();
    let icc = decoder.icc_profile().ok().flatten();
    let exif_bytes = decoder.exif_metadata().ok().flatten();

    let mut rows = Vec::new();
    if let Some(fmt) = format {
        rows.push(DetailRow::text("Formato", format_image_format(fmt)));
    }
    rows.push(DetailRow::data("Dimensões", format!("{w} × {h} px")));
    if w > 0 && h > 0 {
        let mp = (f64::from(w) * f64::from(h)) / 1_000_000.0;
        if mp >= 0.1 {
            rows.push(DetailRow::data(
                "Megapixels",
                format!("{:.1} MP", mp).replace('.', ","),
            ));
        }
        let g = gcd_u32(w, h);
        rows.push(DetailRow::data("Proporção", format!("{}:{}", w / g, h / g)));
    }
    rows.push(DetailRow::text(
        "Modelo de cor",
        format!("{color:?} ({} bits/pixel)", color.bits_per_pixel()),
    ));
    if let Some(orient) = orientation {
        rows.push(DetailRow::text("Orientação", format_orientation(orient)));
    }
    if let Some(profile) = icc {
        rows.push(DetailRow::text(
            "Perfil de cor ICC",
            format!("Embutido ({})", format_size(Some(profile.len() as u64))),
        ));
    }

    let mut sections = vec![DetailSection {
        title: "Imagem".to_string(),
        rows,
    }];

    if let Some(exif_raw) = exif_bytes {
        let exif_rows = parse_exif_rows(&exif_raw);
        if !exif_rows.is_empty() {
            sections.push(DetailSection {
                title: "Metadados EXIF".to_string(),
                rows: exif_rows,
            });
        }
    }

    sections
}

fn format_image_format(fmt: ImageFormat) -> &'static str {
    match fmt {
        ImageFormat::Png => "PNG",
        ImageFormat::Jpeg => "JPEG",
        ImageFormat::Gif => "GIF",
        ImageFormat::WebP => "WebP",
        ImageFormat::Pnm => "PNM",
        ImageFormat::Tiff => "TIFF",
        ImageFormat::Tga => "TGA",
        ImageFormat::Dds => "DDS",
        ImageFormat::Bmp => "BMP",
        ImageFormat::Ico => "ICO",
        ImageFormat::Hdr => "HDR",
        ImageFormat::OpenExr => "OpenEXR",
        ImageFormat::Farbfeld => "Farbfeld",
        ImageFormat::Avif => "AVIF",
        ImageFormat::Qoi => "QOI",
        _ => "Imagem",
    }
}

fn format_orientation(orient: image::metadata::Orientation) -> &'static str {
    use image::metadata::Orientation;
    match orient {
        Orientation::NoTransforms => "Normal",
        Orientation::Rotate90 => "Rotacionada 90° (horário)",
        Orientation::Rotate180 => "Rotacionada 180°",
        Orientation::Rotate270 => "Rotacionada 270° (horário)",
        Orientation::FlipHorizontal => "Espelhada horizontalmente",
        Orientation::FlipVertical => "Espelhada verticalmente",
        Orientation::Rotate90FlipH => "Rotacionada 90° e espelhada",
        Orientation::Rotate270FlipH => "Rotacionada 270° e espelhada",
    }
}

fn gcd_u32(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a.max(1)
}

/// Lightweight, bounds-checked TIFF/EXIF parser extracting common photography tags from raw EXIF bytes.
pub fn parse_exif_rows(raw: &[u8]) -> Vec<DetailRow> {
    let data = raw.strip_prefix(b"Exif\0\0").unwrap_or(raw);
    if data.len() < 8 {
        return Vec::new();
    }
    let le = match &data[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return Vec::new(),
    };
    let read_u16 = |off: usize| -> Option<u16> {
        let b: [u8; 2] = data.get(off..off + 2)?.try_into().ok()?;
        Some(if le {
            u16::from_le_bytes(b)
        } else {
            u16::from_be_bytes(b)
        })
    };
    let read_u32 = |off: usize| -> Option<u32> {
        let b: [u8; 4] = data.get(off..off + 4)?.try_into().ok()?;
        Some(if le {
            u32::from_le_bytes(b)
        } else {
            u32::from_be_bytes(b)
        })
    };
    let read_rational = |off: usize| -> Option<(u32, u32)> {
        let num = read_u32(off)?;
        let den = read_u32(off + 4)?;
        (den != 0).then_some((num, den))
    };

    if read_u16(2) != Some(42) {
        return Vec::new();
    }
    let ifd0_off = match read_u32(4) {
        Some(off) => off as usize,
        None => return Vec::new(),
    };

    let read_ascii = |val_off: usize, count: usize| -> Option<String> {
        let len = count.min(256);
        let slice = data.get(val_off..val_off + len)?;
        let trimmed = slice.split(|&b| b == 0).next().unwrap_or(slice);
        let s = String::from_utf8_lossy(trimmed).trim().to_string();
        (!s.is_empty()).then_some(s)
    };

    let mut make: Option<String> = None;
    let mut model: Option<String> = None;
    let mut software: Option<String> = None;
    let mut date_time: Option<String> = None;
    let mut date_original: Option<String> = None;
    let mut lens_model: Option<String> = None;
    let mut exposure: Option<(u32, u32)> = None;
    let mut f_number: Option<(u32, u32)> = None;
    let mut iso: Option<u32> = None;
    let mut focal_length: Option<(u32, u32)> = None;
    let mut exif_ifd_off: Option<usize> = None;
    let mut gps_ifd_off: Option<usize> = None;

    let parse_ifd = |ifd_off: usize, visitor: &mut dyn FnMut(u16, u16, u32, usize)| {
        let Some(count) = read_u16(ifd_off) else {
            return;
        };
        let count = (count as usize).min(128);
        for i in 0..count {
            let entry_off = ifd_off + 2 + i * 12;
            let (Some(tag), Some(ty), Some(cnt)) = (
                read_u16(entry_off),
                read_u16(entry_off + 2),
                read_u32(entry_off + 4),
            ) else {
                break;
            };
            let type_size: usize = match ty {
                1 | 2 | 6 | 7 => 1,
                3 | 8 => 2,
                4 | 9 | 11 => 4,
                5 | 10 | 12 => 8,
                _ => continue,
            };
            let total_bytes = (cnt as usize).saturating_mul(type_size);
            let value_offset = if total_bytes <= 4 {
                entry_off + 8
            } else {
                match read_u32(entry_off + 8) {
                    Some(off) => off as usize,
                    None => continue,
                }
            };
            visitor(tag, ty, cnt, value_offset);
        }
    };

    parse_ifd(ifd0_off, &mut |tag, ty, cnt, val_off| match tag {
        0x010F if ty == 2 => make = read_ascii(val_off, cnt as usize),
        0x0110 if ty == 2 => model = read_ascii(val_off, cnt as usize),
        0x0131 if ty == 2 => software = read_ascii(val_off, cnt as usize),
        0x0132 if ty == 2 => date_time = read_ascii(val_off, cnt as usize),
        0x8769 => {
            if let Some(off) = read_u32(val_off) {
                exif_ifd_off = Some(off as usize);
            }
        }
        0x8825 => {
            if let Some(off) = read_u32(val_off) {
                gps_ifd_off = Some(off as usize);
            }
        }
        _ => {}
    });

    if let Some(off) = exif_ifd_off {
        parse_ifd(off, &mut |tag, ty, cnt, val_off| match tag {
            0x829A if ty == 5 => exposure = read_rational(val_off),
            0x829D if ty == 5 => f_number = read_rational(val_off),
            0x8827 => {
                if ty == 3 {
                    iso = read_u16(val_off).map(u32::from);
                } else if ty == 4 {
                    iso = read_u32(val_off);
                }
            }
            0x9003 if ty == 2 => date_original = read_ascii(val_off, cnt as usize),
            0x920A if ty == 5 => focal_length = read_rational(val_off),
            0xA434 if ty == 2 => lens_model = read_ascii(val_off, cnt as usize),
            _ => {}
        });
    }

    let mut gps_lat_ref: Option<String> = None;
    let mut gps_lon_ref: Option<String> = None;
    let mut gps_lat: Option<f64> = None;
    let mut gps_lon: Option<f64> = None;
    if let Some(off) = gps_ifd_off {
        parse_ifd(off, &mut |tag, ty, cnt, val_off| match tag {
            0x0001 if ty == 2 => gps_lat_ref = read_ascii(val_off, cnt as usize),
            0x0003 if ty == 2 => gps_lon_ref = read_ascii(val_off, cnt as usize),
            0x0002 if ty == 5 && cnt >= 3 => {
                if let (Some((d1, d2)), Some((m1, m2)), Some((s1, s2))) = (
                    read_rational(val_off),
                    read_rational(val_off + 8),
                    read_rational(val_off + 16),
                ) {
                    gps_lat = Some(
                        f64::from(d1) / f64::from(d2)
                            + (f64::from(m1) / f64::from(m2)) / 60.0
                            + (f64::from(s1) / f64::from(s2)) / 3600.0,
                    );
                }
            }
            0x0004 if ty == 5 && cnt >= 3 => {
                if let (Some((d1, d2)), Some((m1, m2)), Some((s1, s2))) = (
                    read_rational(val_off),
                    read_rational(val_off + 8),
                    read_rational(val_off + 16),
                ) {
                    gps_lon = Some(
                        f64::from(d1) / f64::from(d2)
                            + (f64::from(m1) / f64::from(m2)) / 60.0
                            + (f64::from(s1) / f64::from(s2)) / 3600.0,
                    );
                }
            }
            _ => {}
        });
    }

    let mut rows = Vec::new();
    let camera = match (make.as_deref(), model.as_deref()) {
        (Some(mk), Some(md))
            if md
                .to_ascii_lowercase()
                .starts_with(&mk.to_ascii_lowercase()) =>
        {
            Some(md.to_string())
        }
        (Some(mk), Some(md)) => Some(format!("{mk} {md}")),
        (Some(mk), None) => Some(mk.to_string()),
        (None, Some(md)) => Some(md.to_string()),
        (None, None) => None,
    };
    if let Some(cam) = camera {
        rows.push(DetailRow::text("Câmera", cam));
    }
    if let Some(lens) = lens_model {
        rows.push(DetailRow::text("Lente", lens));
    }
    if let Some(dt) = date_original.or(date_time) {
        rows.push(DetailRow::data("Data da captura", dt));
    }
    if let Some((num, den)) = exposure {
        let text = if num == 0 {
            "0 s".to_string()
        } else if num < den {
            let inv = (f64::from(den) / f64::from(num)).round() as u32;
            format!("1/{inv} s")
        } else {
            format!("{:.1} s", f64::from(num) / f64::from(den)).replace('.', ",")
        };
        rows.push(DetailRow::data("Exposição", text));
    }
    if let Some((num, den)) = f_number {
        let val = f64::from(num) / f64::from(den);
        rows.push(DetailRow::data(
            "Abertura",
            format!("f/{val:.1}").replace('.', ","),
        ));
    }
    if let Some(iso_val) = iso {
        rows.push(DetailRow::data("ISO", iso_val.to_string()));
    }
    if let Some((num, den)) = focal_length {
        let val = f64::from(num) / f64::from(den);
        rows.push(DetailRow::data(
            "Distância focal",
            format!("{val:.1} mm").replace('.', ","),
        ));
    }
    if let Some(sw) = software {
        rows.push(DetailRow::text("Software", sw));
    }
    if let (Some(mut lat), Some(mut lon)) = (gps_lat, gps_lon) {
        if gps_lat_ref.as_deref() == Some("S") {
            lat = -lat;
        }
        if gps_lon_ref.as_deref() == Some("W") {
            lon = -lon;
        }
        rows.push(DetailRow::copyable_data(
            "Coordenadas GPS",
            format!("{lat:.6}, {lon:.6}"),
        ));
    }

    rows
}

// --- SVG inspection ---

fn inspect_svg_details(path: &Path, file_len: u64) -> Option<DetailSection> {
    if file_len > MAX_SVG_INSPECT_BYTES {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    let tree = parse_untrusted_svg(&bytes).ok()?;
    let size = tree.size();
    let (nodes, filters) = count_svg_nodes(tree.root());
    let mut rows = vec![
        DetailRow::data(
            "Dimensões",
            format!("{:.0} × {:.0} px", size.width(), size.height()),
        ),
        DetailRow::data("Elementos vetoriais", format_count_pt(nodes as u64)),
    ];
    if filters > 0 {
        rows.push(DetailRow::data(
            "Filtros SVG",
            format_count_pt(filters as u64),
        ));
    }
    Some(DetailSection {
        title: "Imagem vetorial SVG".to_string(),
        rows,
    })
}

pub(crate) fn count_svg_nodes(group: &usvg::Group) -> (usize, usize) {
    let mut nodes = 0usize;
    let mut filters = group.filters().len();
    for child in group.children() {
        nodes += 1;
        if let usvg::Node::Group(sub) = child {
            let (n, f) = count_svg_nodes(sub);
            nodes += n;
            filters += f;
        }
    }
    (nodes, filters)
}

// --- PDF inspection ---

fn inspect_pdf_details(path: &Path, file_len: u64) -> Vec<DetailSection> {
    if file_len > MAX_PDF_INSPECT_BYTES {
        return Vec::new();
    }
    let Ok(bytes) = fs::read(path) else {
        return Vec::new();
    };
    let Ok(pdf) = Pdf::new(bytes) else {
        return Vec::new();
    };
    let pages = pdf.pages();
    let mut rows = vec![
        DetailRow::data("Páginas", format_count_pt(pages.len() as u64)),
        DetailRow::data("Versão PDF", format!("{:?}", pdf.version())),
    ];
    if let Some(first) = pages.first() {
        let (w_pt, h_pt) = first.render_dimensions();
        let w_mm = f64::from(w_pt) * 25.4 / 72.0;
        let h_mm = f64::from(h_pt) * 25.4 / 72.0;
        rows.push(DetailRow::data(
            "Dimensões da página",
            format!("{w_mm:.0} × {h_mm:.0} mm ({w_pt:.0} × {h_pt:.0} pt)"),
        ));
    }

    let meta = pdf.metadata();
    let decode_pdf_text = |opt: &Option<Box<[u8]>>| -> Option<String> {
        let raw = opt.as_deref()?;
        if raw.is_empty() {
            return None;
        }
        let text = if raw.starts_with(&[0xFE, 0xFF]) && raw.len() >= 4 {
            let units: Vec<u16> = raw[2..]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_be_bytes(*c))
                .collect();
            String::from_utf16_lossy(&units)
        } else {
            String::from_utf8_lossy(raw).into_owned()
        };
        let trimmed = text.trim().to_string();
        (!trimmed.is_empty()).then_some(trimmed)
    };

    if let Some(title) = decode_pdf_text(&meta.title) {
        rows.push(DetailRow::text("Título", title));
    }
    if let Some(author) = decode_pdf_text(&meta.author) {
        rows.push(DetailRow::text("Autor", author));
    }
    if let Some(subject) = decode_pdf_text(&meta.subject) {
        rows.push(DetailRow::text("Assunto", subject));
    }
    if let Some(keywords) = decode_pdf_text(&meta.keywords) {
        rows.push(DetailRow::text("Palavras-chave", keywords));
    }
    if let Some(creator) = decode_pdf_text(&meta.creator) {
        rows.push(DetailRow::text("Aplicativo criador", creator));
    }
    if let Some(producer) = decode_pdf_text(&meta.producer) {
        rows.push(DetailRow::text("Produtor PDF", producer));
    }

    vec![DetailSection {
        title: "Documento PDF".to_string(),
        rows,
    }]
}

// --- Archive inspection ---

fn inspect_archive_details(
    path: &Path,
    compressed_bytes: u64,
    cancel: &Arc<AtomicBool>,
) -> Option<DetailSection> {
    let mut options = ExtractOptions::new(crate::ConflictPolicy::Skip, Arc::clone(cancel));
    options.limits.max_entries = 50_000;
    let entries = list_archive_entries(path, &options).ok()?;
    let mut files = 0u64;
    let mut dirs = 0u64;
    let mut uncompressed = 0u64;
    let mut encrypted = false;
    for entry in &entries {
        if entry.is_dir {
            dirs += 1;
        } else {
            files += 1;
            uncompressed = uncompressed.saturating_add(entry.size);
        }
        if entry.encrypted {
            encrypted = true;
        }
    }

    let mut rows = vec![
        DetailRow::data(
            "Conteúdo",
            format!(
                "{} arquivos, {} pastas",
                format_count_pt(files),
                format_count_pt(dirs)
            ),
        ),
        DetailRow::data(
            "Tamanho descomprimido",
            format_size_with_bytes(uncompressed),
        ),
    ];
    if uncompressed > 0 {
        let ratio = (1.0 - (compressed_bytes as f64 / uncompressed as f64)) * 100.0;
        rows.push(DetailRow::data(
            "Taxa de compressão",
            format!("{:.1}%", ratio.clamp(0.0, 99.9)).replace('.', ","),
        ));
    }
    rows.push(DetailRow::text(
        "Criptografado",
        if encrypted { "Sim" } else { "Não" },
    ));

    Some(DetailSection {
        title: "Arquivo compactado".to_string(),
        rows,
    })
}

// --- Audio / Video header inspection ---

fn inspect_media_details(path: &Path, ext: &str) -> Option<DetailSection> {
    let mut file = File::open(path).ok()?;
    let mut buf = vec![0u8; MAX_MEDIA_HEADER_BYTES];
    let n = file.read(&mut buf).ok()?;
    buf.truncate(n);

    match ext {
        "wav" => inspect_wav_header(&buf),
        "flac" => inspect_flac_header(&buf),
        "mp3" => inspect_mp3_id3v2(&buf),
        "mp4" | "m4a" | "m4v" | "mov" => inspect_mp4_header(&mut file, &buf),
        _ => None,
    }
}

fn format_duration_hms(total_secs: f64) -> String {
    if !total_secs.is_finite() || total_secs <= 0.0 {
        return "—".to_string();
    }
    let rounded = total_secs.round() as u64;
    let h = rounded / 3600;
    let m = (rounded % 3600) / 60;
    let s = rounded % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

fn inspect_wav_header(buf: &[u8]) -> Option<DetailSection> {
    if buf.len() < 44 || &buf[0..4] != b"RIFF" || &buf[8..12] != b"WAVE" {
        return None;
    }
    let mut off = 12usize;
    let mut channels = 0u16;
    let mut sample_rate = 0u32;
    let mut byte_rate = 0u32;
    let mut bits_per_sample = 0u16;
    let mut data_size = None;

    while off + 8 <= buf.len() {
        let id = &buf[off..off + 4];
        let size = u32::from_le_bytes(buf[off + 4..off + 8].try_into().ok()?) as usize;
        let payload = off + 8;
        if id == b"fmt " && payload + 16 <= buf.len() {
            channels = u16::from_le_bytes(buf[payload + 2..payload + 4].try_into().ok()?);
            sample_rate = u32::from_le_bytes(buf[payload + 4..payload + 8].try_into().ok()?);
            byte_rate = u32::from_le_bytes(buf[payload + 8..payload + 12].try_into().ok()?);
            bits_per_sample = u16::from_le_bytes(buf[payload + 14..payload + 16].try_into().ok()?);
        } else if id == b"data" {
            data_size = Some(size as u64);
            break;
        }
        off = payload.saturating_add(size + (size % 2));
    }

    if sample_rate == 0 {
        return None;
    }
    let mut rows = vec![
        DetailRow::data(
            "Taxa de amostragem",
            format!("{} Hz", format_count_pt(u64::from(sample_rate))),
        ),
        DetailRow::text(
            "Canais",
            match channels {
                1 => "1 (Mono)".to_string(),
                2 => "2 (Estéreo)".to_string(),
                c => c.to_string(),
            },
        ),
    ];
    if bits_per_sample > 0 {
        rows.push(DetailRow::data(
            "Profundidade",
            format!("{bits_per_sample} bits"),
        ));
    }
    if byte_rate > 0 {
        rows.push(DetailRow::data(
            "Taxa de bits",
            format!("{} kbps", (u64::from(byte_rate) * 8) / 1000),
        ));
        if let Some(ds) = data_size {
            rows.push(DetailRow::data(
                "Duração",
                format_duration_hms(ds as f64 / f64::from(byte_rate)),
            ));
        }
    }
    Some(DetailSection {
        title: "Áudio WAV".to_string(),
        rows,
    })
}

fn inspect_flac_header(buf: &[u8]) -> Option<DetailSection> {
    if buf.len() < 42 || &buf[0..4] != b"fLaC" {
        return None;
    }
    let block_type = buf[4] & 0x7F;
    if block_type != 0 {
        return None;
    }
    let info = &buf[8..42];
    let sr = (u32::from(info[10]) << 12) | (u32::from(info[11]) << 4) | (u32::from(info[12]) >> 4);
    let channels = ((info[12] >> 1) & 0x07) + 1;
    let bps = (((info[12] & 0x01) << 4) | (info[13] >> 4)) + 1;
    let total_samples = (u64::from(info[13] & 0x0F) << 32)
        | (u64::from(info[14]) << 24)
        | (u64::from(info[15]) << 16)
        | (u64::from(info[16]) << 8)
        | u64::from(info[17]);

    if sr == 0 {
        return None;
    }
    let mut rows = vec![
        DetailRow::data(
            "Taxa de amostragem",
            format!("{} Hz", format_count_pt(u64::from(sr))),
        ),
        DetailRow::text(
            "Canais",
            match channels {
                1 => "1 (Mono)".to_string(),
                2 => "2 (Estéreo)".to_string(),
                c => c.to_string(),
            },
        ),
        DetailRow::data("Profundidade", format!("{bps} bits")),
    ];
    if total_samples > 0 {
        rows.push(DetailRow::data(
            "Duração",
            format_duration_hms(total_samples as f64 / f64::from(sr)),
        ));
    }
    Some(DetailSection {
        title: "Áudio FLAC".to_string(),
        rows,
    })
}

fn inspect_mp3_id3v2(buf: &[u8]) -> Option<DetailSection> {
    if buf.len() < 10 || &buf[0..3] != b"ID3" {
        return None;
    }
    let version = buf[3];
    if !(3..=4).contains(&version) {
        return None;
    }
    let tag_size = ((u32::from(buf[6] & 0x7F) << 21)
        | (u32::from(buf[7] & 0x7F) << 14)
        | (u32::from(buf[8] & 0x7F) << 7)
        | u32::from(buf[9] & 0x7F)) as usize;
    let end = (10 + tag_size).min(buf.len());
    let mut pos = 10usize;
    let mut rows = Vec::new();

    while pos + 10 <= end {
        let frame_id = &buf[pos..pos + 4];
        if frame_id[0] == 0 {
            break;
        }
        let frame_size = if version == 4 {
            ((u32::from(buf[pos + 4] & 0x7F) << 21)
                | (u32::from(buf[pos + 5] & 0x7F) << 14)
                | (u32::from(buf[pos + 6] & 0x7F) << 7)
                | u32::from(buf[pos + 7] & 0x7F)) as usize
        } else {
            u32::from_be_bytes(buf[pos + 4..pos + 8].try_into().ok()?) as usize
        };
        let body_start = pos + 10;
        let body_end = body_start.saturating_add(frame_size);
        if frame_size == 0 || body_end > end {
            break;
        }
        let label = match frame_id {
            b"TIT2" => Some("Título"),
            b"TPE1" => Some("Artista"),
            b"TALB" => Some("Álbum"),
            b"TYER" | b"TDRC" => Some("Ano"),
            b"TRCK" => Some("Faixa"),
            b"TCON" => Some("Gênero"),
            _ => None,
        };
        if let Some(label) = label {
            if let Some(text) = decode_id3_text(&buf[body_start..body_end]) {
                rows.push(DetailRow::text(label, text));
            }
        }
        pos = body_end;
    }

    (!rows.is_empty()).then_some(DetailSection {
        title: "Tags de áudio (ID3v2)".to_string(),
        rows,
    })
}

fn decode_id3_text(body: &[u8]) -> Option<String> {
    let (&enc, payload) = body.split_first()?;
    let decoded = match enc {
        0 => payload.iter().map(|&b| b as char).collect::<String>(),
        1 => {
            if payload.starts_with(&[0xFF, 0xFE]) {
                let u16s: Vec<u16> = payload[2..]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| u16::from_le_bytes(*c))
                    .collect();
                String::from_utf16_lossy(&u16s)
            } else if payload.starts_with(&[0xFE, 0xFF]) {
                let u16s: Vec<u16> = payload[2..]
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| u16::from_be_bytes(*c))
                    .collect();
                String::from_utf16_lossy(&u16s)
            } else {
                return None;
            }
        }
        2 => {
            let u16s: Vec<u16> = payload
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_be_bytes(*c))
                .collect();
            String::from_utf16_lossy(&u16s)
        }
        3 => String::from_utf8_lossy(payload).into_owned(),
        _ => return None,
    };
    let clean = decoded.trim_matches('\0').trim().to_string();
    (!clean.is_empty()).then_some(clean)
}

fn inspect_mp4_header(file: &mut File, buf: &[u8]) -> Option<DetailSection> {
    if buf.len() < 12 || &buf[4..8] != b"ftyp" {
        return None;
    }
    let brand = String::from_utf8_lossy(&buf[8..12]).trim().to_string();
    let mut rows = vec![DetailRow::data("Contêiner ISO/MP4", brand)];

    // Walk top-level atoms to locate `moov` -> `mvhd` for duration (bounded to 64 atoms).
    let file_len = file.metadata().ok()?.len();
    let mut offset = 0u64;
    let mut hdr = [0u8; 8];
    for _ in 0..64 {
        if offset + 8 > file_len {
            break;
        }
        file.seek(SeekFrom::Start(offset)).ok()?;
        file.read_exact(&mut hdr).ok()?;
        let size32 = u32::from_be_bytes(hdr[0..4].try_into().ok()?);
        let kind = &hdr[4..8];
        let (atom_size, header_len) = if size32 == 1 {
            let mut ext = [0u8; 8];
            file.read_exact(&mut ext).ok()?;
            (u64::from_be_bytes(ext), 16u64)
        } else if size32 == 0 {
            (file_len.saturating_sub(offset), 8u64)
        } else {
            (u64::from(size32), 8u64)
        };
        if atom_size < header_len {
            break;
        }
        if kind == b"moov" {
            let moov_end = (offset + atom_size).min(file_len);
            let mut cur = offset + header_len;
            for _ in 0..32 {
                if cur + 8 > moov_end {
                    break;
                }
                file.seek(SeekFrom::Start(cur)).ok()?;
                file.read_exact(&mut hdr).ok()?;
                let sub_size = u32::from_be_bytes(hdr[0..4].try_into().ok()?) as u64;
                if sub_size < 8 {
                    break;
                }
                if &hdr[4..8] == b"mvhd" && sub_size >= 28 {
                    let mut mvhd = [0u8; 32];
                    let to_read = (sub_size - 8).min(32) as usize;
                    file.read_exact(&mut mvhd[..to_read]).ok()?;
                    let ver = mvhd[0];
                    let duration_secs = if ver == 0 && to_read >= 20 {
                        let ts = u32::from_be_bytes(mvhd[12..16].try_into().ok()?);
                        let dur = u32::from_be_bytes(mvhd[16..20].try_into().ok()?);
                        (ts > 0).then(|| f64::from(dur) / f64::from(ts))
                    } else if ver == 1 && to_read >= 32 {
                        let ts = u32::from_be_bytes(mvhd[20..24].try_into().ok()?);
                        let dur = u64::from_be_bytes(mvhd[24..32].try_into().ok()?);
                        (ts > 0).then(|| dur as f64 / f64::from(ts))
                    } else {
                        None
                    };
                    if let Some(secs) = duration_secs {
                        rows.push(DetailRow::data("Duração", format_duration_hms(secs)));
                    }
                    break;
                }
                cur = cur.saturating_add(sub_size);
            }
            break;
        }
        offset = offset.saturating_add(atom_size);
    }

    Some(DetailSection {
        title: "Mídia MP4 / QuickTime".to_string(),
        rows,
    })
}

// --- Desktop entry & Binary (ELF / PE) inspection ---

fn inspect_desktop_details(path: &Path, file_len: u64) -> Option<DetailSection> {
    if file_len > 256 * 1024 {
        return None;
    }
    let text = fs::read_to_string(path).ok()?;
    let mut in_entry = false;
    let mut name = None;
    let mut comment = None;
    let mut exec = None;
    let mut categories = None;
    let mut terminal = None;

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_entry = trimmed == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            let v = v.trim();
            if v.is_empty() {
                continue;
            }
            match k.trim() {
                "Name" if name.is_none() => name = Some(v.to_string()),
                "Comment" if comment.is_none() => comment = Some(v.to_string()),
                "Exec" if exec.is_none() => exec = Some(v.to_string()),
                "Categories" if categories.is_none() => categories = Some(v.to_string()),
                "Terminal" if terminal.is_none() => terminal = Some(v.eq_ignore_ascii_case("true")),
                _ => {}
            }
        }
    }

    let mut rows = Vec::new();
    if let Some(n) = name {
        rows.push(DetailRow::text("Nome do aplicativo", n));
    }
    if let Some(c) = comment {
        rows.push(DetailRow::text("Descrição", c));
    }
    if let Some(e) = exec {
        rows.push(DetailRow::copyable_data("Comando", e));
    }
    if let Some(cat) = categories {
        rows.push(DetailRow::text("Categorias", cat));
    }
    if let Some(t) = terminal {
        rows.push(DetailRow::text(
            "Executa no terminal",
            if t { "Sim" } else { "Não" },
        ));
    }
    (!rows.is_empty()).then_some(DetailSection {
        title: "Atalho .desktop".to_string(),
        rows,
    })
}

fn inspect_binary_header_details(path: &Path) -> Option<DetailSection> {
    let mut file = File::open(path).ok()?;
    let mut buf = [0u8; 512];
    let n = file.read(&mut buf).ok()?;
    let header = &buf[..n];

    // ELF
    if header.len() >= 20 && &header[0..4] == b"\x7fELF" {
        let class = match header[4] {
            1 => "32 bits",
            2 => "64 bits",
            _ => "Desconhecido",
        };
        let endian_le = header[5] == 1;
        let endian = match header[5] {
            1 => "Little-endian",
            2 => "Big-endian",
            _ => "Desconhecido",
        };
        let read_u16 = |off: usize| -> u16 {
            let b = [header[off], header[off + 1]];
            if endian_le {
                u16::from_le_bytes(b)
            } else {
                u16::from_be_bytes(b)
            }
        };
        let e_type = match read_u16(16) {
            1 => "Objeto relocável",
            2 => "Executável",
            3 => "Biblioteca compartilhada / PIE",
            4 => "Core dump",
            _ => "Binário ELF",
        };
        let arch = match read_u16(18) {
            0x03 => "x86 (i386)",
            0x28 => "ARM (32 bits)",
            0x3E => "x86_64",
            0xB7 => "ARM64 (AArch64)",
            0xF3 => "RISC-V",
            other => {
                return Some(DetailSection {
                    title: "Binário ELF".to_string(),
                    rows: vec![
                        DetailRow::text("Tipo", e_type),
                        DetailRow::data("Arquitetura", format!("{class} (0x{other:x})")),
                        DetailRow::text("Ordem de bytes", endian),
                    ],
                });
            }
        };
        return Some(DetailSection {
            title: "Binário ELF".to_string(),
            rows: vec![
                DetailRow::text("Tipo", e_type),
                DetailRow::data("Arquitetura", format!("{arch} ({class})")),
                DetailRow::text("Ordem de bytes", endian),
            ],
        });
    }

    // Windows PE
    if header.len() >= 64 && &header[0..2] == b"MZ" {
        let pe_off = u32::from_le_bytes(header[60..64].try_into().ok()?) as usize;
        if pe_off + 24 <= header.len() && &header[pe_off..pe_off + 4] == b"PE\0\0" {
            let machine = u16::from_le_bytes(header[pe_off + 4..pe_off + 6].try_into().ok()?);
            let chars = u16::from_le_bytes(header[pe_off + 22..pe_off + 24].try_into().ok()?);
            let arch = match machine {
                0x014c => "x86 (32 bits)",
                0x8664 => "x64 (64 bits)",
                0xaa64 => "ARM64",
                _ => "Desconhecida",
            };
            let is_dll = (chars & 0x2000) != 0;
            return Some(DetailSection {
                title: "Binário Windows (PE)".to_string(),
                rows: vec![
                    DetailRow::text(
                        "Tipo",
                        if is_dll {
                            "Biblioteca DLL"
                        } else {
                            "Executável PE"
                        },
                    ),
                    DetailRow::data("Arquitetura", arch),
                ],
            });
        }
    }

    None
}

// --- Text analysis ---

fn inspect_text_details(path: &Path, file_len: u64) -> Option<DetailSection> {
    if file_len == 0 || file_len > MAX_TEXT_INSPECT_BYTES {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    let (encoding, text): (&str, String) = if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        (
            "UTF-8 (com BOM)",
            String::from_utf8(bytes[3..].to_vec()).ok()?,
        )
    } else if bytes.starts_with(&[0xFF, 0xFE]) && bytes.len() >= 4 {
        let u16s: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        ("UTF-16 LE", String::from_utf16(&u16s).ok()?)
    } else if bytes.starts_with(&[0xFE, 0xFF]) && bytes.len() >= 4 {
        let u16s: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_be_bytes(*c))
            .collect();
        ("UTF-16 BE", String::from_utf16(&u16s).ok()?)
    } else {
        if bytes.iter().take(8192).any(|&b| b == 0) {
            return None;
        }
        let s = String::from_utf8(bytes).ok()?;
        let enc = if s.is_ascii() {
            "ASCII / UTF-8"
        } else {
            "UTF-8"
        };
        (enc, s)
    };

    let mut crlf = 0u64;
    let mut lf = 0u64;
    let mut cr = 0u64;
    let raw = text.as_bytes();
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'\r' {
            if raw.get(i + 1) == Some(&b'\n') {
                crlf += 1;
                i += 2;
                continue;
            }
            cr += 1;
        } else if raw[i] == b'\n' {
            lf += 1;
        }
        i += 1;
    }

    let line_endings = match (lf > 0, crlf > 0, cr > 0) {
        (true, false, false) => "LF (Unix)",
        (false, true, false) => "CRLF (Windows)",
        (false, false, true) => "CR (Clássico)",
        (false, false, false) => "Linha única",
        _ => "Misto",
    };

    let line_count = text.lines().count() as u64;
    let word_count = text.split_whitespace().count() as u64;
    let char_count = text.chars().count() as u64;

    Some(DetailSection {
        title: "Texto".to_string(),
        rows: vec![
            DetailRow::text("Codificação", encoding),
            DetailRow::text("Quebra de linha", line_endings),
            DetailRow::data("Linhas", format_count_pt(line_count)),
            DetailRow::data("Palavras", format_count_pt(word_count)),
            DetailRow::data("Caracteres", format_count_pt(char_count)),
        ],
    })
}

// --- Platform-specific helpers ---

fn should_count_inode(meta: &fs::Metadata, seen: &mut HashSet<(u64, u64)>) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() > 1 {
            return seen.insert((meta.dev(), meta.ino()));
        }
        true
    }
    #[cfg(not(unix))]
    {
        let _ = (meta, seen);
        true
    }
}

fn is_unix_executable(meta: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.is_file() && (meta.mode() & 0o111) != 0
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        false
    }
}

fn size_on_disk(_path: &Path, meta: &fs::Metadata) -> Option<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(meta.blocks().saturating_mul(512))
    }
    #[cfg(not(unix))]
    {
        Some(meta.len())
    }
}

fn unix_ctime(meta: &fs::Metadata) -> Option<SystemTime> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let secs = meta.ctime();
        let nsec = meta.ctime_nsec().clamp(0, 999_999_999) as u32;
        if secs >= 0 {
            std::time::UNIX_EPOCH.checked_add(Duration::new(secs as u64, nsec))
        } else {
            std::time::UNIX_EPOCH.checked_sub(Duration::new(secs.unsigned_abs(), 0))
        }
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        None
    }
}

fn unix_permissions_info(meta: &fs::Metadata) -> Option<UnixPermissionsInfo> {
    #[cfg(unix)]
    {
        use std::ffi::CStr;
        use std::os::unix::fs::MetadataExt;

        let uid = meta.uid();
        let gid = meta.gid();
        let mode = meta.mode() & 0o7777;
        let euid = unsafe { libc::geteuid() };
        let can_modify = euid == 0 || euid == uid;

        let owner_name = unsafe {
            let pw = libc::getpwuid(uid);
            (!pw.is_null() && !(*pw).pw_name.is_null())
                .then(|| CStr::from_ptr((*pw).pw_name).to_string_lossy().into_owned())
        };
        let group_name = unsafe {
            let gr = libc::getgrgid(gid);
            (!gr.is_null() && !(*gr).gr_name.is_null())
                .then(|| CStr::from_ptr((*gr).gr_name).to_string_lossy().into_owned())
        };

        Some(UnixPermissionsInfo {
            mode,
            uid,
            gid,
            owner_name,
            group_name,
            can_modify,
        })
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        None
    }
}

fn windows_attributes_info(meta: &fs::Metadata) -> Option<WindowsAttributesInfo> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        let attrs = meta.file_attributes();
        Some(WindowsAttributesInfo {
            readonly: (attrs & 0x0000_0001) != 0,
            hidden: (attrs & 0x0000_0002) != 0,
            system: (attrs & 0x0000_0004) != 0,
            archive: (attrs & 0x0000_0020) != 0,
            compressed: (attrs & 0x0000_0800) != 0,
            encrypted: (attrs & 0x0000_4000) != 0,
        })
    }
    #[cfg(not(windows))]
    {
        let _ = meta;
        None
    }
}

fn unix_inode_info(meta: &fs::Metadata) -> Option<InodeInfo> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(InodeInfo {
            inode: meta.ino(),
            device_id: meta.dev(),
            hard_links: meta.nlink(),
            blocks: meta.blocks(),
            io_block_size: meta.blksize(),
        })
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        None
    }
}

fn read_xattrs(path: &Path) -> Vec<(String, String)> {
    #[cfg(unix)]
    {
        let Ok(list) = xattr::list(path) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for attr in list.take(MAX_XATTR_COUNT) {
            let key = attr.to_string_lossy().into_owned();
            let val = match xattr::get(path, &attr) {
                Ok(Some(bytes)) => format_xattr_value(&bytes),
                _ => "—".to_string(),
            };
            out.push((key, val));
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Vec::new()
    }
}

#[cfg(unix)]
fn format_xattr_value(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return "(vazio)".to_string();
    }
    let truncated = bytes.len() > MAX_XATTR_PREVIEW_BYTES;
    let slice = &bytes[..bytes.len().min(MAX_XATTR_PREVIEW_BYTES)];
    let trimmed = slice.strip_suffix(&[0]).unwrap_or(slice);
    if let Ok(s) = std::str::from_utf8(trimmed) {
        if s.chars().all(|c| !c.is_control() || c == '\t' || c == ' ') {
            return if truncated {
                format!("{s}… ({} bytes)", bytes.len())
            } else {
                s.to_string()
            };
        }
    }
    let hex_preview = hex_lower(&slice[..slice.len().min(24)]);
    if bytes.len() > 24 {
        format!("0x{hex_preview}… ({} bytes)", bytes.len())
    } else {
        format!("0x{hex_preview}")
    }
}

fn enrich_drive_hardware_from_sysinfo(mount_point: &Path, hw: &mut DriveHardwareInfo) {
    let Ok(disks) = sysinfo::Disks::new_with_refreshed_list() else {
        return;
    };
    let canon = fs::canonicalize(mount_point).unwrap_or_else(|_| mount_point.to_path_buf());
    let matched = disks
        .iter()
        .find(|d| d.mount_point() == mount_point || d.mount_point() == canon);
    if let Some(disk) = matched {
        hw.removable = hw.removable || disk.is_removable();
        hw.disk_kind = Some(match disk.kind() {
            sysinfo::DiskKind::SSD => "SSD".to_string(),
            sysinfo::DiskKind::HDD => "HDD".to_string(),
            sysinfo::DiskKind::Unknown(_) => "Desconhecido".to_string(),
        });
    }
}

#[cfg(target_os = "linux")]
struct LinuxMountEntry {
    mount_point: String,
    mount_options: String,
    fstype: String,
    source: String,
    super_options: String,
}

#[cfg(any(target_os = "linux", test))]
fn parse_linux_mount_for_path(
    mountinfo: &str,
    path: &Path,
) -> Option<(String, String, String, String)> {
    let mut best: Option<(String, String, String, String)> = None;
    for line in mountinfo.lines() {
        let mut fields = line.split(' ');
        let Some(mount_point_raw) = fields.nth(4) else {
            continue;
        };
        let Some(mount_opts) = fields.next() else {
            continue;
        };
        let mut after_sep = fields.skip_while(|f| *f != "-").skip(1);
        let Some(fstype) = after_sep.next() else {
            continue;
        };
        let Some(source_raw) = after_sep.next() else {
            continue;
        };
        let super_opts = after_sep.next().unwrap_or("");
        let mount_point = crate::volume::unescape_octal(mount_point_raw);
        let source = crate::volume::unescape_octal(source_raw);
        if path.starts_with(&mount_point)
            && best
                .as_ref()
                .is_none_or(|(bp, _, _, _)| mount_point.len() >= bp.len())
        {
            let combined_opts = if super_opts.is_empty() {
                mount_opts.to_string()
            } else {
                format!("{mount_opts}, {super_opts}")
            };
            best = Some((mount_point, fstype.to_string(), source, combined_opts));
        }
    }
    best
}

#[cfg(target_os = "linux")]
fn inspect_mount_linux(path: &Path) -> Option<MountProperties> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let resolved = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mountinfo = fs::read_to_string("/proc/self/mountinfo").ok()?;
    let (mount_point_str, fstype, source, options) =
        parse_linux_mount_for_path(&mountinfo, &resolved)?;
    let entry = LinuxMountEntry {
        mount_point: mount_point_str,
        mount_options: options,
        fstype,
        source,
        super_options: String::new(),
    };
    let _ = &entry.super_options;

    let c_path = CString::new(resolved.as_os_str().as_bytes()).ok()?;
    let mut vfs: libc::statvfs = unsafe { std::mem::zeroed() };
    let stat_ok = unsafe { libc::statvfs(c_path.as_ptr(), &mut vfs) } == 0;

    let (total_bytes, free_bytes, available_bytes, is_ro, block_size, total_inodes, free_inodes) =
        if stat_ok {
            let frsize = if vfs.f_frsize > 0 {
                vfs.f_frsize as u64
            } else {
                vfs.f_bsize as u64
            };
            let total = (vfs.f_blocks as u64).saturating_mul(frsize);
            let free = (vfs.f_bfree as u64).saturating_mul(frsize);
            let avail = (vfs.f_bavail as u64).saturating_mul(frsize);
            let ro = (vfs.f_flag & libc::ST_RDONLY) != 0;
            let inodes = (vfs.f_files > 0).then_some(vfs.f_files as u64);
            let finodes = (vfs.f_files > 0).then_some(vfs.f_ffree as u64);
            (total, free, avail, ro, Some(frsize), inodes, finodes)
        } else {
            let ro = entry
                .mount_options
                .split(|c: char| c == ',' || c.is_whitespace())
                .any(|tok| tok == "ro");
            (0, 0, 0, ro, None, None, None)
        };

    Some(MountProperties {
        filesystem_type: entry.fstype,
        mount_point: PathBuf::from(entry.mount_point),
        mounted_from: entry.source,
        mount_options: (!entry.mount_options.is_empty()).then_some(entry.mount_options),
        total_bytes,
        free_bytes,
        available_bytes,
        is_read_only: is_ro,
        block_size,
        total_inodes,
        free_inodes,
    })
}

#[cfg(target_os = "linux")]
fn enrich_linux_drive_hardware(
    mount_point: Option<&Path>,
    device: Option<&str>,
    hw: &mut DriveHardwareInfo,
) {
    // 1. Lookup symlinks in /dev/disk/by-uuid, by-partuuid, by-label if we have a device path.
    if let Some(dev_str) = device {
        let dev_canon = fs::canonicalize(dev_str).unwrap_or_else(|_| PathBuf::from(dev_str));
        if hw.uuid.is_none() {
            hw.uuid = find_disk_symlink_for_device("/dev/disk/by-uuid", &dev_canon);
        }
        if hw.part_uuid.is_none() {
            hw.part_uuid = find_disk_symlink_for_device("/dev/disk/by-partuuid", &dev_canon);
        }
        if hw.label.is_none() {
            hw.label = find_disk_symlink_for_device("/dev/disk/by-label", &dev_canon);
        }
    }

    // 2. Query UDisks2 over D-Bus (best-effort; silently ignored if unavailable).
    let _ = enrich_linux_udisks2(mount_point, device, hw);
}

#[cfg(target_os = "linux")]
fn find_disk_symlink_for_device(dir: &str, target_canon: &Path) -> Option<String> {
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        if let Ok(resolved) = entry.path().canonicalize() {
            if resolved == target_canon {
                return Some(entry.file_name().to_string_lossy().into_owned());
            }
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn enrich_linux_udisks2(
    mount_point: Option<&Path>,
    device: Option<&str>,
    hw: &mut DriveHardwareInfo,
) -> Option<()> {
    use std::collections::HashMap;
    use zbus::blocking::fdo::ObjectManagerProxy;
    use zbus::blocking::Connection;
    use zbus::zvariant::{OwnedObjectPath, OwnedValue};

    let conn = Connection::system().ok()?;
    let manager = ObjectManagerProxy::builder(&conn)
        .destination("org.freedesktop.UDisks2")
        .ok()?
        .path("/org/freedesktop/UDisks2")
        .ok()?
        .build()
        .ok()?;
    let objects = manager.get_managed_objects().ok()?;

    let prop_str = |props: &HashMap<String, OwnedValue>, key: &str| -> Option<String> {
        let s = props
            .get(key)
            .and_then(|v| <&str>::try_from(v).ok())?
            .trim();
        (!s.is_empty()).then(|| s.to_string())
    };
    let prop_bool = |props: &HashMap<String, OwnedValue>, key: &str| -> bool {
        props
            .get(key)
            .and_then(|v| bool::try_from(v).ok())
            .unwrap_or(false)
    };
    let prop_i32 = |props: &HashMap<String, OwnedValue>, key: &str| -> Option<i32> {
        props.get(key).and_then(|v| i32::try_from(v).ok())
    };
    let decode_cstr = |bytes: &[u8]| -> String {
        let trimmed = bytes.split(|&b| b == 0).next().unwrap_or(bytes);
        String::from_utf8_lossy(trimmed).into_owned()
    };

    let target_mp_canon =
        mount_point.map(|p| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()));
    let target_dev_canon = device.map(|d| fs::canonicalize(d).unwrap_or_else(|_| PathBuf::from(d)));

    let mut matched_block: Option<&HashMap<String, OwnedValue>> = None;
    let mut matched_part: Option<&HashMap<String, OwnedValue>> = None;

    for ifaces in objects.values() {
        let Some(block_props) = ifaces.get("org.freedesktop.UDisks2.Block") else {
            continue;
        };
        let block_dev = block_props
            .get("Device")
            .and_then(|v| Vec::<u8>::try_from(v.clone()).ok())
            .map(|b| decode_cstr(&b));

        let matches_dev = match (&target_dev_canon, &block_dev) {
            (Some(tc), Some(bd)) => {
                let bd_canon = fs::canonicalize(bd).unwrap_or_else(|_| PathBuf::from(bd));
                bd_canon == *tc
            }
            _ => false,
        };

        let matches_mp = if let (Some(mp_canon), Some(fs_props)) = (
            &target_mp_canon,
            ifaces.get("org.freedesktop.UDisks2.Filesystem"),
        ) {
            fs_props
                .get("MountPoints")
                .and_then(|v| Vec::<Vec<u8>>::try_from(v.clone()).ok())
                .is_some_and(|mps| {
                    mps.iter().any(|raw| {
                        let s = decode_cstr(raw);
                        let p = Path::new(&s);
                        p == mp_canon.as_path()
                            || fs::canonicalize(p).ok().as_deref() == Some(mp_canon.as_path())
                    })
                })
        } else {
            false
        };

        if matches_mp || matches_dev {
            matched_block = Some(block_props);
            matched_part = ifaces.get("org.freedesktop.UDisks2.Partition");
            if matches_mp {
                break;
            }
        }
    }

    let block_props = matched_block?;
    if hw.label.is_none() {
        hw.label = prop_str(block_props, "IdLabel");
    }
    if hw.uuid.is_none() {
        hw.uuid = prop_str(block_props, "IdUUID");
    }
    if let Some(part_props) = matched_part {
        if hw.part_uuid.is_none() {
            hw.part_uuid = prop_str(part_props, "UUID");
        }
        if hw.partition_type.is_none() {
            hw.partition_type = prop_str(part_props, "Type");
        }
        if let Some(table_path) = part_props
            .get("Table")
            .and_then(|v| OwnedObjectPath::try_from(v.clone()).ok())
        {
            if let Some(table_ifaces) = objects.get(&table_path) {
                if let Some(pt_props) = table_ifaces.get("org.freedesktop.UDisks2.PartitionTable") {
                    hw.partition_table = prop_str(pt_props, "Type").map(|s| s.to_uppercase());
                }
            }
        }
    }

    let resolved_drive_path = block_props
        .get("Drive")
        .and_then(|v| OwnedObjectPath::try_from(v.clone()).ok())
        .filter(|p| p.as_str() != "/")
        .or_else(|| {
            // Mapped volumes (LVM/LUKS/RAID) expose Drive = "/"; follow sysfs slaves to the
            // underlying physical partition/disk to populate hardware identity.
            let dev_str = block_props
                .get("Device")
                .and_then(|v| Vec::<u8>::try_from(v.clone()).ok())
                .map(|b| decode_cstr(&b))?;
            for backing in crate::drive_health::resolve_linux_backing_devices(&dev_str) {
                let backing_canon = fs::canonicalize(&backing).unwrap_or(backing);
                for ifaces in objects.values() {
                    let Some(bp) = ifaces.get("org.freedesktop.UDisks2.Block") else {
                        continue;
                    };
                    let Some(bd) = bp
                        .get("Device")
                        .and_then(|v| Vec::<u8>::try_from(v.clone()).ok())
                        .map(|b| decode_cstr(&b))
                    else {
                        continue;
                    };
                    let bd_canon = fs::canonicalize(&bd).unwrap_or_else(|_| PathBuf::from(bd));
                    if bd_canon == backing_canon {
                        if let Some(dp) = bp
                            .get("Drive")
                            .and_then(|v| OwnedObjectPath::try_from(v.clone()).ok())
                            .filter(|p| p.as_str() != "/")
                        {
                            return Some(dp);
                        }
                    }
                }
            }
            None
        });

    if let Some(drive_path) = resolved_drive_path {
        if let Some(drive_ifaces) = objects.get(&drive_path) {
            if let Some(drive_props) = drive_ifaces.get("org.freedesktop.UDisks2.Drive") {
                hw.vendor = prop_str(drive_props, "Vendor");
                hw.model = prop_str(drive_props, "Model");
                hw.serial = prop_str(drive_props, "Serial");
                hw.connection_bus =
                    prop_str(drive_props, "ConnectionBus").map(|b| b.to_uppercase());
                hw.removable = hw.removable
                    || prop_bool(drive_props, "Removable")
                    || prop_bool(drive_props, "MediaRemovable");
                hw.ejectable = prop_bool(drive_props, "Ejectable");
                if let Some(rpm) = prop_i32(drive_props, "RotationRate") {
                    if rpm == 0 {
                        hw.disk_kind = Some("SSD".to_string());
                    } else if rpm > 1 {
                        hw.rotation_rate = Some(rpm as u32);
                        hw.disk_kind = Some("HDD".to_string());
                    }
                }
            }
        }
    }

    Some(())
}

#[cfg(target_os = "macos")]
fn inspect_mount_macos(path: &Path) -> Option<MountProperties> {
    use std::ffi::{CStr, CString};
    use std::os::unix::ffi::OsStrExt;

    let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(c_path.as_ptr(), &mut stat) } != 0 {
        return None;
    }
    let fstype = unsafe { CStr::from_ptr(stat.f_fstypename.as_ptr()) }
        .to_string_lossy()
        .into_owned();
    let mount_point = unsafe { CStr::from_ptr(stat.f_mntonname.as_ptr()) }
        .to_string_lossy()
        .into_owned();
    let mounted_from = unsafe { CStr::from_ptr(stat.f_mntfromname.as_ptr()) }
        .to_string_lossy()
        .into_owned();
    let bsize = stat.f_bsize as u64;
    let total_bytes = (stat.f_blocks as u64).saturating_mul(bsize);
    let free_bytes = (stat.f_bfree as u64).saturating_mul(bsize);
    let available_bytes = (stat.f_bavail as u64).saturating_mul(bsize);
    let is_read_only = (stat.f_flags & (libc::MNT_RDONLY as u32)) != 0;

    Some(MountProperties {
        filesystem_type: fstype,
        mount_point: PathBuf::from(mount_point),
        mounted_from,
        mount_options: None,
        total_bytes,
        free_bytes,
        available_bytes,
        is_read_only,
        block_size: Some(bsize),
        total_inodes: Some(stat.f_files as u64),
        free_inodes: Some(stat.f_ffree as u64),
    })
}

#[cfg(windows)]
fn inspect_mount_windows(path: &Path) -> Option<MountProperties> {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let disks = sysinfo::Disks::new_with_refreshed_list().ok()?;
    let best = disks
        .iter()
        .filter(|d| absolute.starts_with(d.mount_point()))
        .max_by_key(|d| d.mount_point().as_os_str().len())?;
    let total = best.total_space();
    let avail = best.available_space();
    Some(MountProperties {
        filesystem_type: best.file_system().to_string_lossy().into_owned(),
        mount_point: best.mount_point().to_path_buf(),
        mounted_from: best.name().to_string_lossy().into_owned(),
        mount_options: None,
        total_bytes: total,
        free_bytes: avail,
        available_bytes: avail,
        is_read_only: best.is_read_only(),
        block_size: None,
        total_inodes: None,
        free_inodes: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // The swap a recursive chmod races against, made deterministic: the directory is replaced by
    // a symlink after it was opened.
    #[cfg(unix)]
    #[test]
    fn chmod_stays_in_the_opened_directory_when_its_path_is_swapped() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let base = std::env::temp_dir().join(format!("kwati_chmod_swap_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let (tree, outside) = (base.join("tree"), base.join("outside"));
        for dir in [&tree, &outside] {
            fs::create_dir_all(dir).unwrap();
            fs::write(dir.join("file"), "x").unwrap();
            fs::set_permissions(dir.join("file"), fs::Permissions::from_mode(0o600)).unwrap();
        }
        let mode_of = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;

        let opened = open_dir_nofollow(&tree).unwrap();
        fs::rename(&tree, base.join("moved")).unwrap();
        symlink(&outside, &tree).unwrap();
        let cancel = AtomicBool::new(false);
        chmod_dir_entries(&opened, &tree, 0o777, &cancel, &mut 0);

        assert_eq!(mode_of(&outside.join("file")), 0o600);
        assert_eq!(mode_of(&base.join("moved/file")), 0o777);
        let parent = open_dir_nofollow(&base).unwrap();
        assert!(open_subdir_nofollow(&parent, OsStr::new("tree")).is_err());
        assert!(open_dir_nofollow(&tree).is_err());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn formats_counts_and_exact_bytes_in_pt_br() {
        assert_eq!(format_count_pt(0), "0");
        assert_eq!(format_count_pt(999), "999");
        assert_eq!(format_count_pt(3_195), "3.195");
        assert_eq!(format_count_pt(85_484_953), "85.484.953");
        assert_eq!(format_bytes_exact(1), "1 byte");
        assert_eq!(format_bytes_exact(85_484_953), "85.484.953 bytes");
        assert_eq!(format_size_with_bytes(512), "512 bytes");
        assert_eq!(
            format_size_with_bytes(85_484_953),
            "82 MB (85.484.953 bytes)"
        );
    }

    #[test]
    fn unix_permissions_format_octal_and_symbolic() {
        let info = UnixPermissionsInfo {
            mode: 0o4755,
            uid: 1000,
            gid: 1000,
            owner_name: Some("luis".into()),
            group_name: Some("luis".into()),
            can_modify: true,
        };
        assert_eq!(info.octal_string(), "4755");
        assert_eq!(info.symbolic_string(), "rwsr-xr-x");

        let sticky = UnixPermissionsInfo {
            mode: 0o1777,
            uid: 0,
            gid: 0,
            owner_name: Some("root".into()),
            group_name: Some("root".into()),
            can_modify: false,
        };
        assert_eq!(sticky.octal_string(), "1777");
        assert_eq!(sticky.symbolic_string(), "rwxrwxrwt");
    }

    #[test]
    fn parse_linux_mountinfo_longest_prefix_and_source() {
        let sample = "\
24 1 8:2 / / rw,relatime shared:1 - btrfs /dev/mapper/ArchinstallVg-root rw,compress=zstd:3
25 24 8:2 /home /home rw,relatime shared:2 - btrfs /dev/mapper/ArchinstallVg-root rw,subvol=/@home
";
        let matched = parse_linux_mount_for_path(sample, Path::new("/home/luis/yay")).unwrap();
        assert_eq!(matched.0, "/home");
        assert_eq!(matched.1, "btrfs");
        assert_eq!(matched.2, "/dev/mapper/ArchinstallVg-root");
        assert!(matched.3.contains("subvol=/@home"));
    }

    #[test]
    fn hash_matcher_recognizes_algorithms_case_insensitively() {
        let hashes = FileHashes {
            crc32: "cbf43926".into(),
            md5: "900150983cd24fb0d6963f7d28e17f72".into(),
            sha1: "a9993e364706816aba3e25717850c26c9cd0d89d".into(),
            sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into(),
            sha512: "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f".into(),
            bytes_hashed: 3,
        };
        assert_eq!(
            match_expected_hash(
                &hashes,
                "  BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD  "
            ),
            Some("SHA-256")
        );
        assert_eq!(
            match_expected_hash(&hashes, "900150983cd24fb0d6963f7d28e17f72"),
            Some("MD5")
        );
        assert_eq!(match_expected_hash(&hashes, "CBF43926"), Some("CRC32"));
        assert_eq!(match_expected_hash(&hashes, "deadbeef"), None);
    }
}
