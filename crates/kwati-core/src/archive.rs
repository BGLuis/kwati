//! Safe, cross-platform archive detection, listing, extraction, and compression.

use std::cell::Cell;
use std::collections::{HashSet, VecDeque};
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use bzip2::read::MultiBzDecoder;
use bzip2::write::BzEncoder;
use flate2::read::MultiGzDecoder;
use flate2::write::GzEncoder;
use lzma_rust2::{LzmaOptions, LzmaReader, LzmaWriter, XzOptions, XzReader, XzWriter};
use sevenz_rust2::{
    encoder_options::{AesEncoderOptions, Lzma2Options},
    ArchiveEntry as SevenZEntry, ArchiveReader as SevenZReader, ArchiveWriter as SevenZWriter,
    EncoderConfiguration, Error as SevenZError, Password as SevenZPassword,
};
use zip::result::ZipError;
use zip::write::SimpleFileOptions;
use zip::{AesMode, CompressionMethod, ZipArchive, ZipWriter};

use crate::copy::{ConflictPolicy, CopyOutcome, Progress, DEFAULT_CHUNK_SIZE};
use crate::open_with::resolve_executable;

mod preview;
mod rar;

pub use preview::{
    preview_archive, ArchiveListing, ArchiveListingRow, ArchivePreview, ArchivePreviewLimits,
};

pub const DEFAULT_MAX_FILE_BYTES: u64 = 4 * 1024 * 1024 * 1024;
pub const DEFAULT_MAX_TOTAL_BYTES: u64 = 16 * 1024 * 1024 * 1024;
pub const DEFAULT_MAX_ENTRIES: usize = 100_000;
pub const DEFAULT_MAX_MEMORY_KB: usize = 256 * 1024;
const MAX_SYMLINK_TARGET_BYTES: u64 = 4096;
const MAX_SYMLINK_HOPS: usize = 40;
const MAGIC_READ_BYTES: usize = 512;
const COPY_BUF_SIZE: usize = DEFAULT_CHUNK_SIZE;
const IO_BUF_SIZE: usize = 256 * 1024;
const RAR_TOOL_CANDIDATES: &[&str] = &["unrar", "7z", "7za"];

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Supported archive and compressed stream formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ArchiveFormat {
    Zip,
    Tar,
    TarGz,
    TarXz,
    TarLzma,
    TarZst,
    TarBz2,
    Gz,
    Xz,
    Zst,
    Bz2,
    SevenZ,
    Rar,
}

impl ArchiveFormat {
    /// Formats exposed by default for creating new multi-entry archives.
    pub const COMPRESS_FORMATS: &'static [ArchiveFormat] = &[
        ArchiveFormat::Zip,
        ArchiveFormat::TarGz,
        ArchiveFormat::SevenZ,
        ArchiveFormat::TarXz,
        ArchiveFormat::TarZst,
        ArchiveFormat::TarBz2,
        ArchiveFormat::Tar,
    ];

    /// Primary file extension without leading dot.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Zip => "zip",
            Self::Tar => "tar",
            Self::TarGz => "tar.gz",
            Self::TarXz => "tar.xz",
            Self::TarLzma => "tar.lzma",
            Self::TarZst => "tar.zst",
            Self::TarBz2 => "tar.bz2",
            Self::Gz => "gz",
            Self::Xz => "xz",
            Self::Zst => "zst",
            Self::Bz2 => "bz2",
            Self::SevenZ => "7z",
            Self::Rar => "rar",
        }
    }

    /// Short display label suitable for menus and dialogs.
    pub fn label(self) -> &'static str {
        match self {
            Self::Zip => "ZIP",
            Self::Tar => "TAR",
            Self::TarGz => "TAR.GZ",
            Self::TarXz => "TAR.XZ",
            Self::TarLzma => "TAR.LZMA",
            Self::TarZst => "TAR.ZST",
            Self::TarBz2 => "TAR.BZ2",
            Self::Gz => "GZ",
            Self::Xz => "XZ",
            Self::Zst => "ZST",
            Self::Bz2 => "BZ2",
            Self::SevenZ => "7Z",
            Self::Rar => "RAR",
        }
    }

    /// Whether Kwatí supports creating archives in this format.
    ///
    /// Always `false` for [`ArchiveFormat::Rar`].
    pub fn can_compress(self) -> bool {
        !matches!(self, Self::Rar)
    }

    /// Whether this format wraps a single compressed file stream rather than a container.
    pub fn is_single_file_stream(self) -> bool {
        matches!(self, Self::Gz | Self::Xz | Self::Zst | Self::Bz2)
    }

    /// Whether this format is a tar archive (compressed or uncompressed).
    pub fn is_tar_based(self) -> bool {
        matches!(
            self,
            Self::Tar | Self::TarGz | Self::TarXz | Self::TarLzma | Self::TarZst | Self::TarBz2
        )
    }

    /// Whether this format supports password-protected archives.
    pub fn supports_password(self) -> bool {
        matches!(self, Self::Zip | Self::SevenZ | Self::Rar)
    }
}

/// Errors returned by archive detection, listing, extraction, and compression.
#[derive(Debug)]
pub enum ArchiveError {
    Io(io::Error),
    UnsupportedFormat(String),
    InvalidArchive(String),
    PasswordRequired,
    InvalidPassword,
    UnsafePath {
        path: String,
        reason: String,
    },
    LimitExceeded {
        kind: &'static str,
        limit: u64,
        actual: u64,
    },
    ToolMissing {
        format: ArchiveFormat,
        searched: Vec<&'static str>,
    },
    ExternalToolFailed {
        tool: String,
        status: Option<i32>,
        stderr: String,
    },
    CannotCompressFormat(ArchiveFormat),
    InvalidInput(String),
    /// The caller set the cancel flag before the listing was complete.
    Cancelled,
}

impl ArchiveError {
    pub fn is_password_error(&self) -> bool {
        matches!(self, Self::PasswordRequired | Self::InvalidPassword)
    }

    pub fn is_limit_exceeded(&self) -> bool {
        matches!(self, Self::LimitExceeded { .. })
    }

    pub fn is_unsafe_path(&self) -> bool {
        matches!(self, Self::UnsafePath { .. })
    }
}

impl fmt::Display for ArchiveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "{err}"),
            Self::UnsupportedFormat(fmt_name) => {
                write!(f, "unsupported archive format: {fmt_name}")
            }
            Self::InvalidArchive(msg) => write!(f, "invalid archive: {msg}"),
            Self::PasswordRequired => write!(f, "password required to open encrypted archive"),
            Self::InvalidPassword => write!(f, "invalid password for encrypted archive"),
            Self::UnsafePath { path, reason } => {
                write!(f, "refusing unsafe archive path '{path}': {reason}")
            }
            Self::LimitExceeded {
                kind,
                limit,
                actual,
            } => write!(
                f,
                "archive extraction limit exceeded ({kind}: {actual} > {limit})"
            ),
            Self::ToolMissing { format, searched } => write!(
                f,
                "no extractor installed for {} archives (searched: {})",
                format.label(),
                searched.join(", ")
            ),
            Self::ExternalToolFailed {
                tool,
                status,
                stderr,
            } => {
                if stderr.is_empty() {
                    write!(f, "{tool} failed (exit code: {status:?})")
                } else {
                    write!(f, "{tool} failed (exit code: {status:?}): {stderr}")
                }
            }
            Self::CannotCompressFormat(fmt_kind) => {
                write!(f, "creating {} archives is not supported", fmt_kind.label())
            }
            Self::InvalidInput(msg) => write!(f, "{msg}"),
            Self::Cancelled => write!(f, "archive operation cancelled"),
        }
    }
}

impl std::error::Error for ArchiveError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<io::Error> for ArchiveError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

/// Configurable decompression safety caps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArchiveLimits {
    pub max_file_bytes: u64,
    pub max_total_bytes: u64,
    pub max_entries: usize,
    pub max_memory_kb: usize,
}

impl Default for ArchiveLimits {
    fn default() -> Self {
        Self {
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            max_total_bytes: DEFAULT_MAX_TOTAL_BYTES,
            max_entries: DEFAULT_MAX_ENTRIES,
            max_memory_kb: DEFAULT_MAX_MEMORY_KB,
        }
    }
}

/// Options controlling archive extraction and listing.
#[derive(Clone)]
pub struct ExtractOptions {
    pub policy: ConflictPolicy,
    pub password: Option<String>,
    pub limits: ArchiveLimits,
    pub cancel: Arc<AtomicBool>,
    pub format: Option<ArchiveFormat>,
}

impl fmt::Debug for ExtractOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExtractOptions")
            .field("policy", &self.policy)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("limits", &self.limits)
            .field("cancel", &self.cancel.load(Ordering::Relaxed))
            .field("format", &self.format)
            .finish()
    }
}

impl ExtractOptions {
    pub fn new(policy: ConflictPolicy, cancel: Arc<AtomicBool>) -> Self {
        Self {
            policy,
            password: None,
            limits: ArchiveLimits::default(),
            cancel,
            format: None,
        }
    }

    pub fn with_password(mut self, password: impl Into<String>) -> Self {
        self.password = Some(password.into());
        self
    }

    pub fn with_limits(mut self, limits: ArchiveLimits) -> Self {
        self.limits = limits;
        self
    }

    pub fn with_format(mut self, format: ArchiveFormat) -> Self {
        self.format = Some(format);
        self
    }
}

/// Options controlling archive creation.
#[derive(Clone)]
pub struct CompressOptions {
    pub format: ArchiveFormat,
    pub level: Option<u32>,
    pub password: Option<String>,
    pub cancel: Arc<AtomicBool>,
}

impl fmt::Debug for CompressOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CompressOptions")
            .field("format", &self.format)
            .field("level", &self.level)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("cancel", &self.cancel.load(Ordering::Relaxed))
            .finish()
    }
}

impl CompressOptions {
    pub fn new(format: ArchiveFormat, cancel: Arc<AtomicBool>) -> Self {
        Self {
            format,
            level: None,
            password: None,
            cancel,
        }
    }

    pub fn with_level(mut self, level: u32) -> Self {
        self.level = Some(level);
        self
    }

    pub fn with_password(mut self, password: impl Into<String>) -> Self {
        self.password = Some(password.into());
        self
    }
}

/// Lightweight entry metadata returned by [`list_archive_entries`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveEntryInfo {
    pub path: PathBuf,
    pub is_dir: bool,
    pub size: u64,
    pub encrypted: bool,
}

/// Known compound/simple archive extensions checked in priority order.
const COMPOSITE_EXTENSIONS: &[(&str, ArchiveFormat)] = &[
    (".tar.gz", ArchiveFormat::TarGz),
    (".tar.xz", ArchiveFormat::TarXz),
    (".tar.lzma", ArchiveFormat::TarLzma),
    (".tar.zst", ArchiveFormat::TarZst),
    (".tar.bz2", ArchiveFormat::TarBz2),
    (".tgz", ArchiveFormat::TarGz),
    (".txz", ArchiveFormat::TarXz),
    (".tlz", ArchiveFormat::TarLzma),
    (".tzst", ArchiveFormat::TarZst),
    (".tbz2", ArchiveFormat::TarBz2),
    (".tbz", ArchiveFormat::TarBz2),
];

const SIMPLE_EXTENSIONS: &[(&str, ArchiveFormat)] = &[
    (".zip", ArchiveFormat::Zip),
    (".tar", ArchiveFormat::Tar),
    (".gz", ArchiveFormat::Gz),
    (".xz", ArchiveFormat::Xz),
    (".zst", ArchiveFormat::Zst),
    (".bz2", ArchiveFormat::Bz2),
    (".7z", ArchiveFormat::SevenZ),
    (".rar", ArchiveFormat::Rar),
];

/// Extensions that use ZIP internally but should not be auto-detected as archives by magic bytes.
const NON_ARCHIVE_CONTAINER_EXTS: &[&str] = &[
    "docx", "xlsx", "pptx", "docm", "xlsm", "pptm", "odt", "ods", "odp", "odg", "epub", "jar",
    "war", "ear", "apk", "aab", "ipa", "xpi", "crx", "whl", "vsix", "nupkg", "cbz", "cbr",
];

fn match_extension_suffix(path: &Path) -> Option<(ArchiveFormat, &'static str)> {
    let name = path.file_name()?.to_string_lossy();
    let lower = name.to_ascii_lowercase();
    for &(suffix, fmt) in COMPOSITE_EXTENSIONS {
        if lower.ends_with(suffix) && lower.len() > suffix.len() {
            return Some((fmt, suffix));
        }
    }
    for &(suffix, fmt) in SIMPLE_EXTENSIONS {
        if lower.ends_with(suffix) && lower.len() > suffix.len() {
            return Some((fmt, suffix));
        }
    }
    None
}

/// Pure in-memory format detection from filename extension (zero disk I/O).
pub fn detect_archive_format_by_extension(path: &Path) -> Option<ArchiveFormat> {
    match_extension_suffix(path).map(|(fmt, _)| fmt)
}

/// Pure in-memory check suitable for UI/context-menu paths (zero disk I/O).
pub fn is_archive_path(path: &Path) -> bool {
    detect_archive_format_by_extension(path).is_some()
}

/// Detects archive format from composite/simple extensions, falling back to magic bytes
/// (bounded to 512 bytes) when the extension is missing or unrecognized.
pub fn detect_archive_format(path: &Path) -> Option<ArchiveFormat> {
    if let Some(fmt) = detect_archive_format_by_extension(path) {
        return Some(fmt);
    }
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        let lower = ext.to_ascii_lowercase();
        if NON_ARCHIVE_CONTAINER_EXTS.contains(&lower.as_str()) {
            return None;
        }
    }
    detect_archive_format_by_magic(path)
}

/// Detects archive format purely from leading magic bytes (reads at most 512 bytes).
pub fn detect_archive_format_by_magic(path: &Path) -> Option<ArchiveFormat> {
    let file = File::open(path).ok()?;
    let mut buf = [0u8; MAGIC_READ_BYTES];
    let mut read = 0;
    let mut limited = file.take(MAGIC_READ_BYTES as u64);
    while read < buf.len() {
        match limited.read(&mut buf[read..]) {
            Ok(0) => break,
            Ok(n) => read += n,
            Err(_) => return None,
        }
    }
    detect_format_from_magic(&buf[..read])
}

fn detect_format_from_magic(buf: &[u8]) -> Option<ArchiveFormat> {
    if buf.len() >= 4
        && (buf.starts_with(b"PK\x03\x04")
            || buf.starts_with(b"PK\x05\x06")
            || buf.starts_with(b"PK\x07\x08"))
    {
        return Some(ArchiveFormat::Zip);
    }
    if buf.len() >= 6 && buf.starts_with(b"7z\xBC\xAF\x27\x1C") {
        return Some(ArchiveFormat::SevenZ);
    }
    if buf.len() >= 7
        && (buf.starts_with(b"Rar!\x1A\x07\x00") || buf.starts_with(b"Rar!\x1A\x07\x01"))
    {
        return Some(ArchiveFormat::Rar);
    }
    if buf.len() >= 2 && buf[0] == 0x1F && buf[1] == 0x8B {
        return Some(ArchiveFormat::Gz);
    }
    if buf.len() >= 6 && buf.starts_with(b"\xFD7zXZ\x00") {
        return Some(ArchiveFormat::Xz);
    }
    if buf.len() >= 4 && buf.starts_with(b"\x28\xB5\x2F\xFD") {
        return Some(ArchiveFormat::Zst);
    }
    if buf.len() >= 3 && buf.starts_with(b"BZh") {
        return Some(ArchiveFormat::Bz2);
    }
    if buf.len() >= 262 && &buf[257..262] == b"ustar" {
        return Some(ArchiveFormat::Tar);
    }
    None
}

/// Returns the suggested destination directory path when extracting `archive_path`
/// into a dedicated folder next to the archive.
pub fn suggested_extract_dir(archive_path: &Path) -> PathBuf {
    let parent = archive_path.parent().unwrap_or_else(|| Path::new(""));
    let name = archive_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let folder_name = if let Some((_, suffix)) = match_extension_suffix(archive_path) {
        let stripped = &name[..name.len() - suffix.len()];
        if stripped.is_empty() || stripped == "." || stripped == ".." {
            format!("{name}-extracted")
        } else {
            stripped.to_string()
        }
    } else if name.is_empty() {
        "extracted".to_string()
    } else {
        format!("{name}-extracted")
    };
    parent.join(folder_name)
}

/// Returns a sensible default output filename (without parent directory) for compressing `sources`.
pub fn suggested_archive_name(sources: &[PathBuf], format: ArchiveFormat) -> String {
    let base = if sources.len() == 1 {
        let src = &sources[0];
        let name = src
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "archive".to_string());
        if format.is_single_file_stream() || src.is_dir() {
            name
        } else {
            src.file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or(name)
        }
    } else {
        sources
            .first()
            .and_then(|p| p.parent())
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "archive".to_string())
    };
    format!("{base}.{}", format.extension())
}

fn single_file_output_name(archive_path: &Path) -> OsString {
    let name = archive_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if let Some((_, suffix)) = match_extension_suffix(archive_path) {
        let stripped = &name[..name.len() - suffix.len()];
        if !stripped.is_empty() && stripped != "." && stripped != ".." {
            return OsString::from(stripped);
        }
    }
    if name.is_empty() {
        OsString::from("output")
    } else {
        OsString::from(format!("{name}.out"))
    }
}

fn resolve_format(
    path: &Path,
    override_fmt: Option<ArchiveFormat>,
) -> Result<ArchiveFormat, ArchiveError> {
    if let Some(fmt) = override_fmt {
        return Ok(fmt);
    }
    detect_archive_format(path)
        .ok_or_else(|| ArchiveError::UnsupportedFormat(path.display().to_string()))
}

/// Validates an archive entry path, rejecting NULL bytes, absolute paths, Windows prefixes,
/// and any `..` traversal component. Returns `Ok(None)` for empty or `.` entries.
pub(crate) fn validate_relative_path(raw: &str) -> Result<Option<PathBuf>, ArchiveError> {
    if raw.contains('\0') {
        return Err(ArchiveError::UnsafePath {
            path: raw.to_string(),
            reason: "contains NUL byte".to_string(),
        });
    }
    if raw.is_empty() {
        return Ok(None);
    }
    if raw.starts_with('/') || raw.starts_with('\\') {
        return Err(ArchiveError::UnsafePath {
            path: raw.to_string(),
            reason: "absolute path".to_string(),
        });
    }

    let mut clean = PathBuf::new();
    for (idx, part) in raw.split(['/', '\\']).enumerate() {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            return Err(ArchiveError::UnsafePath {
                path: raw.to_string(),
                reason: "parent directory traversal ('..')".to_string(),
            });
        }
        if idx == 0 && is_windows_drive_prefix(part) {
            return Err(ArchiveError::UnsafePath {
                path: raw.to_string(),
                reason: "Windows drive prefix".to_string(),
            });
        }
        for comp in Path::new(part).components() {
            match comp {
                Component::Normal(seg) => clean.push(seg),
                Component::CurDir => {}
                Component::ParentDir => {
                    return Err(ArchiveError::UnsafePath {
                        path: raw.to_string(),
                        reason: "parent directory traversal ('..')".to_string(),
                    });
                }
                Component::RootDir | Component::Prefix(_) => {
                    return Err(ArchiveError::UnsafePath {
                        path: raw.to_string(),
                        reason: "absolute or prefixed path".to_string(),
                    });
                }
            }
        }
    }

    if clean.as_os_str().is_empty() {
        Ok(None)
    } else {
        Ok(Some(clean))
    }
}

fn is_windows_drive_prefix(segment: &str) -> bool {
    let bytes = segment.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn split_target_components(target: &str) -> Result<Vec<OsString>, ArchiveError> {
    if target.contains('\0') {
        return Err(ArchiveError::UnsafePath {
            path: target.to_string(),
            reason: "symlink target contains NUL byte".to_string(),
        });
    }
    if target.starts_with('/') || target.starts_with('\\') {
        return Err(ArchiveError::UnsafePath {
            path: target.to_string(),
            reason: "absolute symlink target escapes extraction root".to_string(),
        });
    }
    let mut parts = Vec::new();
    for (idx, part) in target.split(['/', '\\']).enumerate() {
        if part.is_empty() || part == "." {
            continue;
        }
        if idx == 0 && is_windows_drive_prefix(part) {
            return Err(ArchiveError::UnsafePath {
                path: target.to_string(),
                reason: "symlink target uses Windows drive prefix".to_string(),
            });
        }
        parts.push(OsString::from(part));
    }
    Ok(parts)
}

/// Validates a single symlink target lexically against its parent depth inside `root`.
fn validate_symlink_target(link_rel_path: &Path, target: &str) -> Result<(), ArchiveError> {
    let parts = split_target_components(target)?;
    let mut depth = link_rel_path
        .parent()
        .map(|p| p.components().count() as isize)
        .unwrap_or(0);
    for part in parts {
        if part == ".." {
            depth -= 1;
            if depth < 0 {
                return Err(ArchiveError::UnsafePath {
                    path: target.to_string(),
                    reason: "symlink target escapes extraction root".to_string(),
                });
            }
        } else {
            depth += 1;
        }
    }
    Ok(())
}

/// Resolves a symlink target component-by-component inside `root`, expanding intermediate
/// symlinks (including dangling targets) to catch chained symlink escapes and symlink loops.
fn validate_symlink_chain(
    root: &Path,
    link_rel_path: &Path,
    target: &str,
) -> Result<(), ArchiveError> {
    let mut cur: Vec<OsString> = link_rel_path
        .parent()
        .into_iter()
        .flat_map(|p| p.components())
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_os_string()),
            _ => None,
        })
        .collect();
    let mut pending: VecDeque<OsString> = split_target_components(target)?.into_iter().collect();
    let mut hops = 0usize;

    while let Some(part) = pending.pop_front() {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            if cur.pop().is_none() {
                return Err(ArchiveError::UnsafePath {
                    path: link_rel_path.display().to_string(),
                    reason: "symlink target escapes extraction root".to_string(),
                });
            }
            continue;
        }

        cur.push(part);
        let mut probe = root.to_path_buf();
        for seg in &cur {
            probe.push(seg);
        }
        if let Ok(meta) = fs::symlink_metadata(&probe) {
            if meta.file_type().is_symlink() {
                hops += 1;
                if hops > MAX_SYMLINK_HOPS {
                    return Err(ArchiveError::UnsafePath {
                        path: link_rel_path.display().to_string(),
                        reason: "too many levels of symbolic links".to_string(),
                    });
                }
                let next_target = fs::read_link(&probe)?;
                let next_str = next_target.to_string_lossy();
                let next_parts = split_target_components(&next_str)?;
                cur.pop();
                for seg in next_parts.into_iter().rev() {
                    pending.push_front(seg);
                }
            }
        }
    }
    Ok(())
}

/// Walks `root` without following symlinks and validates every symlink chain inside `root`.
fn validate_symlinks_in_staging(root: &Path, dir: &Path) -> Result<(), ArchiveError> {
    for child in fs::read_dir(dir)? {
        let child = child?;
        let path = child.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            let link_target = fs::read_link(&path)?;
            let target_str = link_target.to_string_lossy();
            let rel = path.strip_prefix(root).unwrap_or(&path);
            validate_symlink_chain(root, rel, &target_str)?;
        } else if meta.is_dir() {
            validate_symlinks_in_staging(root, &path)?;
        }
    }
    Ok(())
}

/// Creating a file or changing a mode follows a link, so a name an archive repeats could reach
/// outside the staging directory through the link an earlier entry left there.
fn remove_existing_symlink(path: &Path) -> io::Result<()> {
    if fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink()) {
        fs::remove_file(path)?;
    }
    Ok(())
}

/// Verifies that no existing ancestor component of `rel` inside `root` is a symlink.
fn ensure_no_symlink_parents(root: &Path, rel: &Path) -> Result<(), ArchiveError> {
    let mut cur = root.to_path_buf();
    let components: Vec<_> = rel.components().collect();
    for (i, comp) in components.iter().enumerate() {
        cur.push(comp);
        if i + 1 >= components.len() {
            break;
        }
        match fs::symlink_metadata(&cur) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(ArchiveError::UnsafePath {
                    path: rel.display().to_string(),
                    reason: "parent path traverses a symlink".to_string(),
                });
            }
            Ok(meta) if !meta.is_dir() => {
                return Err(ArchiveError::InvalidArchive(format!(
                    "parent path '{}' is not a directory",
                    cur.display()
                )));
            }
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(&cur)?;
            }
            Err(err) => return Err(err.into()),
        }
    }
    Ok(())
}

fn sanitize_unix_mode(raw_mode: u32, is_dir: bool) -> u32 {
    // Strip SUID (0o4000), SGID (0o2000), sticky (0o1000) and group/other write bits.
    let masked = raw_mode & 0o755;
    if is_dir {
        masked | 0o700
    } else {
        masked | 0o600
    }
}

#[cfg(unix)]
fn apply_sanitized_permissions(path: &Path, raw_mode: Option<u32>, is_dir: bool) {
    use std::os::unix::fs::PermissionsExt;
    let mode = match raw_mode {
        Some(m) => sanitize_unix_mode(m, is_dir),
        None => {
            if is_dir {
                0o755
            } else {
                0o644
            }
        }
    };
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
}

#[cfg(not(unix))]
fn apply_sanitized_permissions(_path: &Path, _raw_mode: Option<u32>, _is_dir: bool) {}

fn unique_nonce() -> u64 {
    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id() as u64;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0);
    (pid << 32) ^ (nanos << 12) ^ seq
}

struct StagingDir {
    path: PathBuf,
    armed: bool,
}

impl StagingDir {
    fn create_for_dest(dest_dir: &Path) -> io::Result<(Self, Option<PathBuf>)> {
        let base_name = dest_dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "archive".to_string());
        let dir_name = format!(".{base_name}.kwati-extract-tmp-{:x}", unique_nonce());

        // Prefer a hidden sibling next to dest_dir so renames stay on the same filesystem.
        if let Some(parent) = dest_dir.parent().filter(|p| !p.as_os_str().is_empty()) {
            if parent.is_dir() {
                let candidate = parent.join(&dir_name);
                if fs::create_dir(&candidate).is_ok() {
                    return Ok((
                        Self {
                            path: candidate,
                            armed: true,
                        },
                        None,
                    ));
                }
            }
        }

        // Fall back to inside dest_dir (e.g., extracting into a mount root whose parent is read-only).
        let created_dest = if !dest_dir.exists() {
            fs::create_dir_all(dest_dir)?;
            Some(dest_dir.to_path_buf())
        } else {
            None
        };
        let candidate = dest_dir.join(&dir_name);
        fs::create_dir(&candidate)?;
        Ok((
            Self {
                path: candidate,
                armed: true,
            },
            created_dest,
        ))
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for StagingDir {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

struct TempOutputFile {
    path: PathBuf,
    armed: bool,
}

impl TempOutputFile {
    fn create_for_output(output_path: &Path) -> io::Result<(Self, File)> {
        let parent = output_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let base_name = output_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "archive".to_string());
        let tmp_name = format!(".{base_name}.kwati-compress-tmp-{:x}", unique_nonce());
        let tmp_path = parent.join(tmp_name);
        let file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        Ok((
            Self {
                path: tmp_path,
                armed: true,
            },
            file,
        ))
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn commit(mut self, dest: &Path) -> io::Result<()> {
        #[cfg(windows)]
        if dest.exists() {
            let _ = fs::remove_file(dest);
        }
        fs::rename(&self.path, dest)?;
        self.armed = false;
        Ok(())
    }
}

impl Drop for TempOutputFile {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

struct ExtractState<'a> {
    limits: ArchiveLimits,
    cancel: &'a AtomicBool,
    on_progress: &'a mut dyn FnMut(Progress),
    bytes_done: u64,
    bytes_total: u64,
    entries_seen: usize,
    buf: Vec<u8>,
}

impl ExtractState<'_> {
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    fn bump_entry(&mut self) -> Result<(), ArchiveError> {
        self.entries_seen = self.entries_seen.saturating_add(1);
        if self.entries_seen > self.limits.max_entries {
            return Err(ArchiveError::LimitExceeded {
                kind: "entries",
                limit: self.limits.max_entries as u64,
                actual: self.entries_seen as u64,
            });
        }
        Ok(())
    }

    fn report(&mut self) {
        (self.on_progress)(Progress {
            bytes_done: self.bytes_done,
            bytes_total: self.bytes_total.max(self.bytes_done),
        });
    }

    /// Counts `len` more decompressed bytes against the per-file and total limits.
    fn charge(&mut self, file_bytes: &mut u64, len: u64) -> Result<(), ArchiveError> {
        *file_bytes = file_bytes.saturating_add(len);
        if *file_bytes > self.limits.max_file_bytes {
            return Err(ArchiveError::LimitExceeded {
                kind: "file_size",
                limit: self.limits.max_file_bytes,
                actual: *file_bytes,
            });
        }
        let next_total = self.bytes_done.saturating_add(len);
        if next_total > self.limits.max_total_bytes {
            return Err(ArchiveError::LimitExceeded {
                kind: "total_size",
                limit: self.limits.max_total_bytes,
                actual: next_total,
            });
        }
        self.bytes_done = next_total;
        Ok(())
    }

    /// Streams `reader` into `writer` enforcing per-file and total decompression limits.
    /// Returns `Ok(false)` when cancelled.
    fn copy_bounded(
        &mut self,
        reader: &mut dyn Read,
        writer: &mut dyn Write,
    ) -> Result<bool, ArchiveError> {
        if self.buf.len() < COPY_BUF_SIZE {
            self.buf.resize(COPY_BUF_SIZE, 0);
        }
        let mut file_bytes: u64 = 0;
        let mut buffered: usize = 0;
        loop {
            if self.cancelled() {
                return Ok(false);
            }
            let remaining_file = self.limits.max_file_bytes.saturating_sub(file_bytes);
            let remaining_total = self.limits.max_total_bytes.saturating_sub(self.bytes_done);
            let allowed = remaining_file.min(remaining_total);
            let space = self.buf.len() - buffered;
            let to_read = space.min(allowed.saturating_add(1) as usize);
            let n = reader.read(&mut self.buf[buffered..buffered + to_read])?;
            if n == 0 {
                if buffered > 0 {
                    writer.write_all(&self.buf[..buffered])?;
                }
                break;
            }
            self.charge(&mut file_bytes, n as u64)?;
            buffered += n;
            if buffered >= IO_BUF_SIZE {
                writer.write_all(&self.buf[..buffered])?;
                buffered = 0;
            }
            self.report();
        }
        Ok(true)
    }
}

/// Lists entries in `archive_path` without extracting file data.
pub fn list_archive_entries(
    archive_path: &Path,
    options: &ExtractOptions,
) -> Result<Vec<ArchiveEntryInfo>, ArchiveError> {
    let format = resolve_format(archive_path, options.format)?;
    match format {
        ArchiveFormat::Zip => list_zip(archive_path, options),
        ArchiveFormat::Tar => list_tar(BufReader::new(File::open(archive_path)?), options),
        ArchiveFormat::TarGz => list_tar(
            MultiGzDecoder::new(BufReader::new(File::open(archive_path)?)),
            options,
        ),
        ArchiveFormat::TarXz => list_tar(
            XzReader::new_mem_limit(
                BufReader::new(File::open(archive_path)?),
                true,
                mem_limit_u32(options.limits.max_memory_kb),
            ),
            options,
        ),
        ArchiveFormat::TarLzma => {
            let reader = LzmaReader::new_mem_limit(
                BufReader::new(File::open(archive_path)?),
                mem_limit_u32(options.limits.max_memory_kb),
                None,
            )
            .map_err(|e| ArchiveError::InvalidArchive(e.to_string()))?;
            list_tar(reader, options)
        }
        ArchiveFormat::TarZst => {
            let decoder =
                zstd::stream::read::Decoder::new(BufReader::new(File::open(archive_path)?))
                    .map_err(|e| ArchiveError::InvalidArchive(e.to_string()))?;
            list_tar(decoder, options)
        }
        ArchiveFormat::TarBz2 => list_tar(
            MultiBzDecoder::new(BufReader::new(File::open(archive_path)?)),
            options,
        ),
        ArchiveFormat::Gz | ArchiveFormat::Xz | ArchiveFormat::Zst | ArchiveFormat::Bz2 => {
            Ok(vec![ArchiveEntryInfo {
                path: PathBuf::from(single_file_output_name(archive_path)),
                is_dir: false,
                size: 0,
                encrypted: false,
            }])
        }
        ArchiveFormat::SevenZ => list_7z(archive_path, options),
        ArchiveFormat::Rar => rar::list(archive_path, options),
    }
}

/// Returns `Ok(Some(root_name))` when every entry in the archive lives under a single
/// top-level directory component, or `Ok(None)` otherwise.
pub fn has_single_root_dir(
    archive_path: &Path,
    options: &ExtractOptions,
) -> Result<Option<OsString>, ArchiveError> {
    let entries = list_archive_entries(archive_path, options)?;
    let mut root: Option<OsString> = None;
    let mut has_any = false;
    for entry in entries {
        let mut comps = entry.path.components();
        let Some(first) = comps.next() else {
            continue;
        };
        let Component::Normal(name) = first else {
            return Ok(None);
        };
        // A top-level regular file cannot be a shared root directory.
        if comps.next().is_none() && !entry.is_dir {
            return Ok(None);
        }
        has_any = true;
        match &root {
            None => root = Some(name.to_os_string()),
            Some(existing) if existing != name => return Ok(None),
            Some(_) => {}
        }
    }
    Ok(if has_any { root } else { None })
}

/// Safely extracts `archive_path` into `dest_dir` using a hidden staging directory,
/// applying [`ConflictPolicy`] when merging results into `dest_dir`.
pub fn extract_archive(
    archive_path: &Path,
    dest_dir: &Path,
    options: &ExtractOptions,
    on_progress: &mut dyn FnMut(Progress),
) -> Result<CopyOutcome, ArchiveError> {
    let format = resolve_format(archive_path, options.format)?;
    if options.cancel.load(Ordering::Relaxed) {
        return Ok(CopyOutcome::Cancelled);
    }

    let (mut staging, created_dest) = StagingDir::create_for_dest(dest_dir)?;
    let mut state = ExtractState {
        limits: options.limits,
        cancel: &options.cancel,
        on_progress,
        bytes_done: 0,
        bytes_total: 0,
        entries_seen: 0,
        buf: Vec::new(),
    };
    state.report();

    let extract_res = match format {
        ArchiveFormat::Zip => extract_zip(archive_path, staging.path(), options, &mut state),
        ArchiveFormat::Tar => extract_tar(
            BufReader::with_capacity(IO_BUF_SIZE, File::open(archive_path)?),
            staging.path(),
            &mut state,
        ),
        ArchiveFormat::TarGz => extract_tar(
            MultiGzDecoder::new(BufReader::with_capacity(
                IO_BUF_SIZE,
                File::open(archive_path)?,
            )),
            staging.path(),
            &mut state,
        ),
        ArchiveFormat::TarXz => extract_tar(
            XzReader::new_mem_limit(
                BufReader::with_capacity(IO_BUF_SIZE, File::open(archive_path)?),
                true,
                mem_limit_u32(options.limits.max_memory_kb),
            ),
            staging.path(),
            &mut state,
        ),
        ArchiveFormat::TarLzma => {
            let reader = LzmaReader::new_mem_limit(
                BufReader::with_capacity(IO_BUF_SIZE, File::open(archive_path)?),
                mem_limit_u32(options.limits.max_memory_kb),
                None,
            )
            .map_err(|e| ArchiveError::InvalidArchive(e.to_string()))?;
            extract_tar(reader, staging.path(), &mut state)
        }
        ArchiveFormat::TarZst => {
            let decoder = zstd::stream::read::Decoder::new(BufReader::with_capacity(
                IO_BUF_SIZE,
                File::open(archive_path)?,
            ))
            .map_err(|e| ArchiveError::InvalidArchive(e.to_string()))?;
            extract_tar(decoder, staging.path(), &mut state)
        }
        ArchiveFormat::TarBz2 => extract_tar(
            MultiBzDecoder::new(BufReader::with_capacity(
                IO_BUF_SIZE,
                File::open(archive_path)?,
            )),
            staging.path(),
            &mut state,
        ),
        ArchiveFormat::Gz => extract_single_file(
            MultiGzDecoder::new(BufReader::with_capacity(
                IO_BUF_SIZE,
                File::open(archive_path)?,
            )),
            archive_path,
            staging.path(),
            &mut state,
        ),
        ArchiveFormat::Xz => extract_single_file(
            XzReader::new_mem_limit(
                BufReader::with_capacity(IO_BUF_SIZE, File::open(archive_path)?),
                true,
                mem_limit_u32(options.limits.max_memory_kb),
            ),
            archive_path,
            staging.path(),
            &mut state,
        ),
        ArchiveFormat::Zst => {
            let decoder = zstd::stream::read::Decoder::new(BufReader::with_capacity(
                IO_BUF_SIZE,
                File::open(archive_path)?,
            ))
            .map_err(|e| ArchiveError::InvalidArchive(e.to_string()))?;
            extract_single_file(decoder, archive_path, staging.path(), &mut state)
        }
        ArchiveFormat::Bz2 => extract_single_file(
            MultiBzDecoder::new(BufReader::with_capacity(
                IO_BUF_SIZE,
                File::open(archive_path)?,
            )),
            archive_path,
            staging.path(),
            &mut state,
        ),
        ArchiveFormat::SevenZ => extract_7z(archive_path, staging.path(), options, &mut state),
        ArchiveFormat::Rar => rar::extract(archive_path, staging.path(), options, &mut state),
    };

    let completed = match extract_res {
        Ok(true) => true,
        Ok(false) => {
            cleanup_created_dest(created_dest.as_deref());
            return Ok(CopyOutcome::Cancelled);
        }
        Err(err) => {
            cleanup_created_dest(created_dest.as_deref());
            return Err(err);
        }
    };

    if !completed || options.cancel.load(Ordering::Relaxed) {
        cleanup_created_dest(created_dest.as_deref());
        return Ok(CopyOutcome::Cancelled);
    }

    // Re-validate symlink chains across the full extracted tree before moving anything out of
    // staging, catching multi-hop escapes and loops across zip/tar/rar archives.
    if let Err(err) = validate_symlinks_in_staging(staging.path(), staging.path()) {
        cleanup_created_dest(created_dest.as_deref());
        return Err(err);
    }

    // Fast path: if dest_dir does not exist yet and staging is a sibling, rename atomically.
    if !dest_dir.exists() && staging.path().parent() == dest_dir.parent() {
        match fs::rename(staging.path(), dest_dir) {
            Ok(()) => {
                staging.disarm();
                state.report();
                return Ok(CopyOutcome::Completed);
            }
            Err(_) => {
                // Fall back to create + merge below (e.g., cross-device edge cases).
            }
        }
    }

    let created_dest_now = if !dest_dir.exists() {
        fs::create_dir_all(dest_dir)?;
        Some(dest_dir.to_path_buf())
    } else {
        created_dest
    };

    let mut created_paths = Vec::new();
    match merge_staging_into_dest(
        staging.path(),
        dest_dir,
        options.policy,
        &options.cancel,
        &mut created_paths,
    ) {
        Ok(true) => {
            state.report();
            Ok(CopyOutcome::Completed)
        }
        Ok(false) => {
            rollback_paths(&created_paths);
            cleanup_created_dest(created_dest_now.as_deref());
            Ok(CopyOutcome::Cancelled)
        }
        Err(err) => {
            rollback_paths(&created_paths);
            cleanup_created_dest(created_dest_now.as_deref());
            Err(err.into())
        }
    }
}

fn cleanup_created_dest(created_dest: Option<&Path>) {
    if let Some(dir) = created_dest {
        let _ = fs::remove_dir(dir);
    }
}

fn rollback_paths(created: &[PathBuf]) {
    for path in created.iter().rev() {
        let _ = match fs::symlink_metadata(path) {
            Ok(meta) if meta.is_dir() => fs::remove_dir(path),
            _ => fs::remove_file(path),
        };
    }
}

fn unique_name(path: &Path, is_dir: bool) -> PathBuf {
    let (stem, ext) = if is_dir {
        (path.file_name().unwrap_or_default().to_string_lossy(), None)
    } else {
        (
            path.file_stem().unwrap_or_default().to_string_lossy(),
            path.extension().map(|e| e.to_string_lossy()),
        )
    };
    (1..)
        .map(|n| match &ext {
            Some(ext) => path.with_file_name(format!("{stem} ({n}).{ext}")),
            None => path.with_file_name(format!("{stem} ({n})")),
        })
        .find(|candidate| fs::symlink_metadata(candidate).is_err())
        .expect("unbounded range")
}

fn merge_staging_into_dest(
    src_dir: &Path,
    dest_dir: &Path,
    policy: ConflictPolicy,
    cancel: &AtomicBool,
    created: &mut Vec<PathBuf>,
) -> io::Result<bool> {
    for child in fs::read_dir(src_dir)? {
        if cancel.load(Ordering::Relaxed) {
            return Ok(false);
        }
        let child = child?;
        let src_path = child.path();
        let dst_path = dest_dir.join(child.file_name());
        if !move_entry_with_policy(&src_path, &dst_path, policy, cancel, created)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn move_entry_with_policy(
    src: &Path,
    dst: &Path,
    policy: ConflictPolicy,
    cancel: &AtomicBool,
    created: &mut Vec<PathBuf>,
) -> io::Result<bool> {
    if cancel.load(Ordering::Relaxed) {
        return Ok(false);
    }
    let src_meta = fs::symlink_metadata(src)?;
    let existing = match fs::symlink_metadata(dst) {
        Ok(meta) => Some(meta),
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(err) => return Err(err),
    };

    let target = match existing {
        None => dst.to_path_buf(),
        Some(existing_meta) => {
            if src_meta.is_dir() && existing_meta.is_dir() && policy != ConflictPolicy::KeepBoth {
                return merge_staging_into_dest(src, dst, policy, cancel, created);
            }
            match policy {
                ConflictPolicy::Skip => return Ok(true),
                ConflictPolicy::KeepBoth => unique_name(dst, src_meta.is_dir()),
                ConflictPolicy::Replace => {
                    if existing_meta.is_dir() {
                        fs::remove_dir_all(dst)?;
                    } else if cfg!(windows) || src_meta.is_dir() {
                        fs::remove_file(dst)?;
                    }
                    dst.to_path_buf()
                }
            }
        }
    };

    let target_existed = fs::symlink_metadata(&target).is_ok();
    fs::rename(src, &target)?;
    if !target_existed {
        created.push(target);
    }
    Ok(true)
}

fn mem_limit_u32(kb: usize) -> u32 {
    kb.min(u32::MAX as usize) as u32
}

// ---------------------------------------------------------------------------
// ZIP
// ---------------------------------------------------------------------------

fn map_zip_error(err: ZipError, had_password: bool) -> ArchiveError {
    match err {
        ZipError::UnsupportedArchive(msg) if msg == ZipError::PASSWORD_REQUIRED => {
            ArchiveError::PasswordRequired
        }
        ZipError::InvalidPassword => {
            if had_password {
                ArchiveError::InvalidPassword
            } else {
                ArchiveError::PasswordRequired
            }
        }
        ZipError::Io(io_err) => {
            if had_password {
                let msg = io_err.to_string().to_ascii_lowercase();
                if msg.contains("password") || msg.contains("auth") {
                    return ArchiveError::InvalidPassword;
                }
            }
            ArchiveError::Io(io_err)
        }
        other => ArchiveError::InvalidArchive(other.to_string()),
    }
}

fn list_zip(
    archive_path: &Path,
    options: &ExtractOptions,
) -> Result<Vec<ArchiveEntryInfo>, ArchiveError> {
    let file = File::open(archive_path)?;
    let archive = ZipArchive::new(BufReader::new(file))
        .map_err(|e| map_zip_error(e, options.password.is_some()))?;
    if archive.len() > options.limits.max_entries {
        return Err(ArchiveError::LimitExceeded {
            kind: "entries",
            limit: options.limits.max_entries as u64,
            actual: archive.len() as u64,
        });
    }
    let mut entries = Vec::with_capacity(archive.len());
    for i in 0..archive.len() {
        if options.cancel.load(Ordering::Relaxed) {
            return Err(ArchiveError::Cancelled);
        }
        let meta = archive
            .by_index_data(i)
            .map_err(|e| map_zip_error(e, options.password.is_some()))?;
        let raw_name = meta
            .name()
            .map_err(|e| ArchiveError::InvalidArchive(e.to_string()))?;
        let Some(rel) = validate_relative_path(&raw_name)? else {
            continue;
        };
        entries.push(ArchiveEntryInfo {
            path: rel,
            is_dir: meta.is_dir(),
            size: meta.size(),
            encrypted: meta.encrypted(),
        });
    }
    Ok(entries)
}

fn extract_zip(
    archive_path: &Path,
    staging: &Path,
    options: &ExtractOptions,
    state: &mut ExtractState<'_>,
) -> Result<bool, ArchiveError> {
    let file = File::open(archive_path)?;
    let had_password = options.password.is_some();
    let mut archive = ZipArchive::new(BufReader::with_capacity(IO_BUF_SIZE, file))
        .map_err(|e| map_zip_error(e, had_password))?;

    if archive.len() > state.limits.max_entries {
        return Err(ArchiveError::LimitExceeded {
            kind: "entries",
            limit: state.limits.max_entries as u64,
            actual: archive.len() as u64,
        });
    }

    if let Some(total) = archive.decompressed_size() {
        state.bytes_total = total.min(u64::MAX as u128) as u64;
    }

    let mut deferred_dir_modes: Vec<(PathBuf, Option<u32>)> = Vec::new();
    for i in 0..archive.len() {
        if state.cancelled() {
            return Ok(false);
        }
        state.bump_entry()?;

        let entry_meta = archive
            .by_index_data(i)
            .map_err(|e| map_zip_error(e, had_password))?;
        if entry_meta.encrypted() && options.password.is_none() {
            return Err(ArchiveError::PasswordRequired);
        }

        let mut zfile = match options.password.as_deref() {
            Some(pw) if entry_meta.encrypted() => archive
                .by_index_decrypt(i, pw.as_bytes())
                .map_err(|e| map_zip_error(e, true))?,
            _ => archive
                .by_index(i)
                .map_err(|e| map_zip_error(e, had_password))?,
        };

        let raw_name = zfile
            .name()
            .map_err(|e| ArchiveError::InvalidArchive(e.to_string()))?
            .into_owned();
        let Some(rel) = validate_relative_path(&raw_name)? else {
            continue;
        };

        ensure_no_symlink_parents(staging, &rel)?;
        let out_path = staging.join(&rel);
        remove_existing_symlink(&out_path)?;
        let unix_mode = zfile.unix_mode();

        if zfile.is_dir() {
            fs::create_dir_all(&out_path)?;
            deferred_dir_modes.push((out_path, unix_mode));
        } else if zfile.is_symlink() {
            let mut target_buf = Vec::new();
            zfile
                .by_ref()
                .take(MAX_SYMLINK_TARGET_BYTES + 1)
                .read_to_end(&mut target_buf)
                .map_err(|e| {
                    if had_password {
                        ArchiveError::InvalidPassword
                    } else {
                        ArchiveError::Io(e)
                    }
                })?;
            if target_buf.len() as u64 > MAX_SYMLINK_TARGET_BYTES {
                return Err(ArchiveError::UnsafePath {
                    path: rel.display().to_string(),
                    reason: "symlink target exceeds maximum length".to_string(),
                });
            }
            let target_str =
                String::from_utf8(target_buf).map_err(|_| ArchiveError::UnsafePath {
                    path: rel.display().to_string(),
                    reason: "symlink target is not valid UTF-8".to_string(),
                })?;
            validate_symlink_target(&rel, &target_str)?;
            #[cfg(unix)]
            {
                if let Some(parent) = out_path.parent() {
                    fs::create_dir_all(parent)?;
                }
                if fs::symlink_metadata(&out_path).is_ok() {
                    fs::remove_file(&out_path)?;
                }
                std::os::unix::fs::symlink(target_str, &out_path)?;
            }
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut out_file = File::create(&out_path)?;
            let copy_res = state.copy_bounded(&mut zfile, &mut out_file);
            match copy_res {
                Ok(true) => {}
                Ok(false) => return Ok(false),
                Err(ArchiveError::Io(io_err)) if had_password => {
                    let msg = io_err.to_string().to_ascii_lowercase();
                    if msg.contains("password")
                        || msg.contains("auth")
                        || msg.contains("crc")
                        || io_err.kind() == io::ErrorKind::InvalidData
                    {
                        return Err(ArchiveError::InvalidPassword);
                    }
                    return Err(ArchiveError::Io(io_err));
                }
                Err(err) => return Err(err),
            }
            drop(out_file);
            apply_sanitized_permissions(&out_path, unix_mode, false);
        }
    }

    for (dir_path, mode) in deferred_dir_modes.into_iter().rev() {
        apply_sanitized_permissions(&dir_path, mode, true);
    }

    Ok(true)
}

// ---------------------------------------------------------------------------
// TAR
// ---------------------------------------------------------------------------

fn tar_entry_raw_path(entry: &tar::Entry<'_, impl Read>) -> Result<String, ArchiveError> {
    let path = entry
        .path()
        .map_err(|e| ArchiveError::InvalidArchive(e.to_string()))?;
    Ok(path.to_string_lossy().into_owned())
}

struct BoundedTarReader<'a, R> {
    inner: R,
    cancel: &'a AtomicBool,
    read: u64,
    limit: u64,
    exceeded: Rc<Cell<bool>>,
}

impl<R: Read> Read for BoundedTarReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancel.load(Ordering::Relaxed) {
            // Not `ErrorKind::Interrupted`: `read_to_end`, which `tar` uses for extension
            // headers, retries that kind forever.
            return Err(io::Error::other("cancelled"));
        }
        let remaining = self.limit.saturating_sub(self.read);
        let max_read = buf.len().min(remaining.saturating_add(1) as usize);
        let n = self.inner.read(&mut buf[..max_read])?;
        self.read = self.read.saturating_add(n as u64);
        if self.read > self.limit {
            self.exceeded.set(true);
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "tar stream exceeded listing byte limit",
            ));
        }
        Ok(n)
    }
}

fn list_tar<R: Read>(
    reader: R,
    options: &ExtractOptions,
) -> Result<Vec<ArchiveEntryInfo>, ArchiveError> {
    let exceeded = Rc::new(Cell::new(false));
    let stream_limit = options
        .limits
        .max_total_bytes
        .saturating_add((options.limits.max_entries as u64).saturating_mul(1024))
        .saturating_add(2048);
    let bounded = BoundedTarReader {
        inner: reader,
        cancel: &options.cancel,
        read: 0,
        limit: stream_limit,
        exceeded: Rc::clone(&exceeded),
    };
    let mut archive = tar::Archive::new(bounded);
    let mut entries = Vec::new();
    let mut declared_total = 0u64;
    let iter = archive
        .entries()
        .map_err(|e| ArchiveError::InvalidArchive(e.to_string()))?;
    for entry_res in iter {
        if options.cancel.load(Ordering::Relaxed) {
            return Err(ArchiveError::Cancelled);
        }
        let entry = match entry_res {
            Ok(e) => e,
            Err(_) if exceeded.get() => {
                return Err(ArchiveError::LimitExceeded {
                    kind: "total_size",
                    limit: options.limits.max_total_bytes,
                    actual: stream_limit.saturating_add(1),
                });
            }
            Err(e) => return Err(ArchiveError::InvalidArchive(e.to_string())),
        };
        let raw = tar_entry_raw_path(&entry)?;
        let Some(rel) = validate_relative_path(&raw)? else {
            continue;
        };
        if entries.len() >= options.limits.max_entries {
            return Err(ArchiveError::LimitExceeded {
                kind: "entries",
                limit: options.limits.max_entries as u64,
                actual: (entries.len() + 1) as u64,
            });
        }
        let size = entry.header().size().unwrap_or(0);
        declared_total = declared_total.saturating_add(size);
        if declared_total > options.limits.max_total_bytes {
            return Err(ArchiveError::LimitExceeded {
                kind: "total_size",
                limit: options.limits.max_total_bytes,
                actual: declared_total,
            });
        }
        let entry_type = entry.header().entry_type();
        entries.push(ArchiveEntryInfo {
            path: rel,
            is_dir: entry_type.is_dir(),
            size,
            encrypted: false,
        });
    }
    Ok(entries)
}

fn extract_tar<R: Read>(
    reader: R,
    staging: &Path,
    state: &mut ExtractState<'_>,
) -> Result<bool, ArchiveError> {
    let mut archive = tar::Archive::new(reader);
    let iter = archive
        .entries()
        .map_err(|e| ArchiveError::InvalidArchive(e.to_string()))?;
    let mut deferred_dir_modes: Vec<(PathBuf, Option<u32>)> = Vec::new();

    for entry_res in iter {
        if state.cancelled() {
            return Ok(false);
        }
        let mut entry = entry_res.map_err(|e| ArchiveError::InvalidArchive(e.to_string()))?;
        let entry_type = entry.header().entry_type();
        if entry_type.is_pax_global_extensions()
            || entry_type.is_pax_local_extensions()
            || entry_type.is_gnu_longname()
            || entry_type.is_gnu_longlink()
        {
            continue;
        }

        let raw_path = tar_entry_raw_path(&entry)?;
        let Some(rel) = validate_relative_path(&raw_path)? else {
            continue;
        };
        state.bump_entry()?;
        ensure_no_symlink_parents(staging, &rel)?;

        let out_path = staging.join(&rel);
        remove_existing_symlink(&out_path)?;
        let raw_mode = entry.header().mode().ok();

        if entry_type.is_dir() {
            fs::create_dir_all(&out_path)?;
            deferred_dir_modes.push((out_path, raw_mode));
        } else if entry_type.is_file() {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut out_file = File::create(&out_path)?;
            if !state.copy_bounded(&mut entry, &mut out_file)? {
                return Ok(false);
            }
            drop(out_file);
            apply_sanitized_permissions(&out_path, raw_mode, false);
        } else if entry_type.is_symlink() {
            let link_target = entry
                .link_name()
                .map_err(|e| ArchiveError::InvalidArchive(e.to_string()))?
                .ok_or_else(|| {
                    ArchiveError::InvalidArchive("symlink entry missing target".to_string())
                })?;
            let target_str = link_target.to_string_lossy().into_owned();
            validate_symlink_target(&rel, &target_str)?;
            #[cfg(unix)]
            {
                if let Some(parent) = out_path.parent() {
                    fs::create_dir_all(parent)?;
                }
                if fs::symlink_metadata(&out_path).is_ok() {
                    fs::remove_file(&out_path)?;
                }
                std::os::unix::fs::symlink(target_str, &out_path)?;
            }
        } else if entry_type.is_hard_link() {
            let link_target = entry
                .link_name()
                .map_err(|e| ArchiveError::InvalidArchive(e.to_string()))?
                .ok_or_else(|| {
                    ArchiveError::InvalidArchive("hardlink entry missing target".to_string())
                })?;
            let target_str = link_target.to_string_lossy().into_owned();
            let Some(target_rel) = validate_relative_path(&target_str)? else {
                return Err(ArchiveError::UnsafePath {
                    path: target_str,
                    reason: "hardlink target is empty or root".to_string(),
                });
            };
            ensure_no_symlink_parents(staging, &target_rel)?;
            let target_abs = staging.join(&target_rel);
            let target_meta =
                fs::symlink_metadata(&target_abs).map_err(|_| ArchiveError::UnsafePath {
                    path: target_str.clone(),
                    reason: "hardlink target does not exist inside archive".to_string(),
                })?;
            if target_meta.file_type().is_symlink() {
                return Err(ArchiveError::UnsafePath {
                    path: target_str,
                    reason: "hardlink target cannot be a symlink".to_string(),
                });
            }
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)?;
            }
            if fs::symlink_metadata(&out_path).is_ok() {
                fs::remove_file(&out_path)?;
            }
            fs::hard_link(&target_abs, &out_path)?;
        }
        // Special device files / FIFOs are ignored for safety.
    }

    for (dir_path, mode) in deferred_dir_modes.into_iter().rev() {
        apply_sanitized_permissions(&dir_path, mode, true);
    }

    Ok(true)
}

// ---------------------------------------------------------------------------
// Single-file streams (.gz / .xz / .zst / .bz2)
// ---------------------------------------------------------------------------

fn extract_single_file<R: Read>(
    mut reader: R,
    archive_path: &Path,
    staging: &Path,
    state: &mut ExtractState<'_>,
) -> Result<bool, ArchiveError> {
    state.bump_entry()?;
    let out_name = single_file_output_name(archive_path);
    let out_path = staging.join(out_name);
    let mut out_file = File::create(&out_path)?;
    if !state.copy_bounded(&mut reader, &mut out_file)? {
        return Ok(false);
    }
    drop(out_file);
    apply_sanitized_permissions(&out_path, None, false);
    Ok(true)
}

// ---------------------------------------------------------------------------
// 7Z
// ---------------------------------------------------------------------------

fn map_7z_error(err: SevenZError, had_password: bool) -> ArchiveError {
    match err {
        SevenZError::PasswordRequired => ArchiveError::PasswordRequired,
        SevenZError::MaybeBadPassword(_) => {
            if had_password {
                ArchiveError::InvalidPassword
            } else {
                ArchiveError::PasswordRequired
            }
        }
        SevenZError::ChecksumVerificationFailed if had_password => ArchiveError::InvalidPassword,
        SevenZError::MaxMemLimited { max_kb, actaul_kb } => ArchiveError::LimitExceeded {
            kind: "memory_kb",
            limit: max_kb as u64,
            actual: actaul_kb as u64,
        },
        SevenZError::EntryLimitExceeded { max, actual } => ArchiveError::LimitExceeded {
            kind: "entries",
            limit: max as u64,
            actual: actual as u64,
        },
        SevenZError::TotalSizeLimitExceeded { max, actual } => ArchiveError::LimitExceeded {
            kind: "total_size",
            limit: max,
            actual,
        },
        SevenZError::Io(io_err, _) => ArchiveError::Io(io_err),
        other => ArchiveError::InvalidArchive(other.to_string()),
    }
}

fn sevenz_password(options: &ExtractOptions) -> SevenZPassword {
    match options.password.as_deref() {
        Some(pw) => SevenZPassword::from(pw),
        None => SevenZPassword::empty(),
    }
}

fn open_7z_reader(
    archive_path: &Path,
    options: &ExtractOptions,
) -> Result<SevenZReader<BufReader<File>>, ArchiveError> {
    let file = BufReader::with_capacity(IO_BUF_SIZE, File::open(archive_path)?);
    let had_password = options.password.is_some();
    let pw = sevenz_password(options);
    // ArchiveReader::new_with_limits is pub(crate); open with memory limit and check
    // entry count and declared total size explicitly right after reading the header.
    let reader = SevenZReader::new_with_memory_limit(file, pw, options.limits.max_memory_kb)
        .map_err(|e| map_7z_error(e, had_password))?;
    let archive = reader.archive();
    if archive.files.len() > options.limits.max_entries {
        return Err(ArchiveError::LimitExceeded {
            kind: "entries",
            limit: options.limits.max_entries as u64,
            actual: archive.files.len() as u64,
        });
    }
    let total = archive
        .files
        .iter()
        .try_fold(0u64, |acc, f| acc.checked_add(f.size()));
    match total {
        Some(sum) if sum <= options.limits.max_total_bytes => {}
        other => {
            return Err(ArchiveError::LimitExceeded {
                kind: "total_size",
                limit: options.limits.max_total_bytes,
                actual: other.unwrap_or(u64::MAX),
            });
        }
    }
    Ok(reader)
}

fn list_7z(
    archive_path: &Path,
    options: &ExtractOptions,
) -> Result<Vec<ArchiveEntryInfo>, ArchiveError> {
    let reader = open_7z_reader(archive_path, options)?;
    let archive = reader.archive();
    let mut entries = Vec::with_capacity(archive.files.len());
    for entry in &archive.files {
        let Some(rel) = validate_relative_path(entry.name())? else {
            continue;
        };
        entries.push(ArchiveEntryInfo {
            path: rel,
            is_dir: entry.is_directory(),
            size: entry.size(),
            encrypted: false,
        });
    }
    Ok(entries)
}

fn extract_7z(
    archive_path: &Path,
    staging: &Path,
    options: &ExtractOptions,
    state: &mut ExtractState<'_>,
) -> Result<bool, ArchiveError> {
    let had_password = options.password.is_some();
    let mut reader = open_7z_reader(archive_path, options)?;
    let total: u64 = reader
        .archive()
        .files
        .iter()
        .fold(0u64, |acc, f| acc.saturating_add(f.size()));
    state.bytes_total = total;

    let mut cancelled = false;
    let mut extract_err: Option<ArchiveError> = None;

    let res = reader.for_each_entries(|entry, entry_reader| {
        if state.cancelled() {
            cancelled = true;
            return Ok(false);
        }
        let rel = match validate_relative_path(entry.name()) {
            Ok(Some(p)) => p,
            Ok(None) => return Ok(true),
            Err(e) => {
                extract_err = Some(e);
                return Ok(false);
            }
        };
        if let Err(e) = state.bump_entry() {
            extract_err = Some(e);
            return Ok(false);
        }
        if let Err(e) = ensure_no_symlink_parents(staging, &rel) {
            extract_err = Some(e);
            return Ok(false);
        }
        let out_path = staging.join(&rel);
        if entry.is_directory() {
            if let Err(e) = fs::create_dir_all(&out_path) {
                extract_err = Some(e.into());
                return Ok(false);
            }
            apply_sanitized_permissions(&out_path, None, true);
        } else {
            if let Some(parent) = out_path.parent() {
                if let Err(e) = fs::create_dir_all(parent) {
                    extract_err = Some(e.into());
                    return Ok(false);
                }
            }
            let mut out_file = match File::create(&out_path) {
                Ok(f) => f,
                Err(e) => {
                    extract_err = Some(e.into());
                    return Ok(false);
                }
            };
            match state.copy_bounded(entry_reader, &mut out_file) {
                Ok(true) => {}
                Ok(false) => {
                    cancelled = true;
                    return Ok(false);
                }
                Err(e) => {
                    extract_err = Some(e);
                    return Ok(false);
                }
            }
            drop(out_file);
            apply_sanitized_permissions(&out_path, None, false);
        }
        Ok(true)
    });

    if let Some(err) = extract_err {
        return Err(err);
    }
    if cancelled {
        return Ok(false);
    }
    res.map_err(|e| map_7z_error(e, had_password))?;
    Ok(true)
}

// ---------------------------------------------------------------------------
// RAR (external CLI fallback, for what `rar` cannot read)
// ---------------------------------------------------------------------------

fn find_rar_tool() -> Result<(&'static str, PathBuf), ArchiveError> {
    for &tool in RAR_TOOL_CANDIDATES {
        if let Some(path) = resolve_executable(tool) {
            return Ok((tool, path));
        }
    }
    Err(ArchiveError::ToolMissing {
        format: ArchiveFormat::Rar,
        searched: RAR_TOOL_CANDIDATES.to_vec(),
    })
}

/// Prevents relative archive paths beginning with `-` from being parsed as CLI flags.
fn safe_cli_archive_arg(path: &Path) -> OsString {
    let s = path.as_os_str().to_string_lossy();
    if s.starts_with('-') && path.is_relative() {
        let mut prefixed = OsString::from("./");
        prefixed.push(path.as_os_str());
        prefixed
    } else {
        path.as_os_str().to_os_string()
    }
}

fn classify_rar_cli_error(
    tool: &str,
    status: Option<i32>,
    stderr: &str,
    had_password: bool,
) -> ArchiveError {
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("password") || lower.contains("encrypted") || lower.contains("wrong password")
    {
        if had_password {
            return ArchiveError::InvalidPassword;
        }
        return ArchiveError::PasswordRequired;
    }
    ArchiveError::ExternalToolFailed {
        tool: tool.to_string(),
        status,
        stderr: stderr.trim().to_string(),
    }
}

fn list_rar_cli(
    archive_path: &Path,
    options: &ExtractOptions,
) -> Result<Vec<ArchiveEntryInfo>, ArchiveError> {
    let (tool, exe) = find_rar_tool()?;
    let mut cmd = Command::new(exe);
    cmd.stdin(Stdio::null());
    let archive_arg = safe_cli_archive_arg(archive_path);
    match tool {
        "unrar" => {
            cmd.args(["lb"]);
            if let Some(pw) = options.password.as_deref() {
                cmd.arg(format!("-p{pw}"));
            } else {
                cmd.arg("-p-");
            }
            cmd.arg("--").arg(&archive_arg);
        }
        "7z" | "7za" => {
            cmd.args(["l", "-ba", "-slt"]);
            if let Some(pw) = options.password.as_deref() {
                cmd.arg(format!("-p{pw}"));
            } else {
                cmd.arg("-p-");
            }
            cmd.arg("--").arg(&archive_arg);
        }
        _ => unreachable!(),
    }

    let output = cmd.output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(classify_rar_cli_error(
            tool,
            output.status.code(),
            &stderr,
            options.password.is_some(),
        ));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut entries = Vec::new();
    match tool {
        "7z" | "7za" => {
            let mut cur_path: Option<String> = None;
            let mut cur_is_dir = false;
            let mut cur_size = 0u64;
            for line in stdout.lines().chain(std::iter::once("")) {
                if line.is_empty() {
                    if let Some(raw) = cur_path.take() {
                        if let Some(rel) = validate_relative_path(&raw)? {
                            entries.push(ArchiveEntryInfo {
                                path: rel,
                                is_dir: cur_is_dir,
                                size: cur_size,
                                encrypted: false,
                            });
                        }
                    }
                    cur_is_dir = false;
                    cur_size = 0;
                } else if let Some(val) = line.strip_prefix("Path = ") {
                    cur_path = Some(val.to_string());
                } else if let Some(val) = line.strip_prefix("Folder = ") {
                    cur_is_dir = val == "+";
                } else if let Some(val) = line.strip_prefix("Size = ") {
                    cur_size = val.parse().unwrap_or(0);
                }
            }
        }
        _ => {
            for line in stdout.lines() {
                let trimmed = line.trim_end_matches('\r');
                if trimmed.is_empty() {
                    continue;
                }
                let is_dir = trimmed.ends_with('/') || trimmed.ends_with('\\');
                if let Some(rel) = validate_relative_path(trimmed)? {
                    entries.push(ArchiveEntryInfo {
                        path: rel,
                        is_dir,
                        size: 0,
                        encrypted: false,
                    });
                }
            }
        }
    }
    Ok(entries)
}

fn extract_rar_cli(
    archive_path: &Path,
    staging: &Path,
    options: &ExtractOptions,
    state: &mut ExtractState<'_>,
) -> Result<bool, ArchiveError> {
    let (tool, exe) = find_rar_tool()?;
    let mut cmd = Command::new(exe);
    cmd.stdin(Stdio::null());
    let archive_arg = safe_cli_archive_arg(archive_path);
    match tool {
        "unrar" => {
            cmd.args(["x", "-o+", "-y", "-idq"]);
            if let Some(pw) = options.password.as_deref() {
                cmd.arg(format!("-p{pw}"));
            } else {
                cmd.arg("-p-");
            }
            let mut dest_arg = staging.as_os_str().to_os_string();
            dest_arg.push(std::path::MAIN_SEPARATOR_STR);
            cmd.arg("--").arg(&archive_arg).arg(dest_arg);
        }
        "7z" | "7za" => {
            cmd.args(["x", "-y", "-aoa", "-bd"]);
            if let Some(pw) = options.password.as_deref() {
                cmd.arg(format!("-p{pw}"));
            } else {
                cmd.arg("-p-");
            }
            let mut out_flag = OsString::from("-o");
            out_flag.push(staging.as_os_str());
            cmd.arg(out_flag).arg("--").arg(&archive_arg);
        }
        _ => unreachable!(),
    }

    let output = cmd.output()?;
    if state.cancelled() {
        return Ok(false);
    }
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(classify_rar_cli_error(
            tool,
            output.status.code(),
            &stderr,
            options.password.is_some(),
        ));
    }

    // Validate every extracted entry inside staging (symlinks, permissions, size/entry limits).
    let canonical_staging = fs::canonicalize(staging)?;
    validate_extracted_staging(&canonical_staging, &canonical_staging, state)?;
    Ok(true)
}

fn validate_extracted_staging(
    root: &Path,
    dir: &Path,
    state: &mut ExtractState<'_>,
) -> Result<(), ArchiveError> {
    for child in fs::read_dir(dir)? {
        if state.cancelled() {
            return Ok(());
        }
        let child = child?;
        let path = child.path();
        let meta = fs::symlink_metadata(&path)?;
        state.bump_entry()?;

        if meta.file_type().is_symlink() {
            let link_target = fs::read_link(&path)?;
            let target_str = link_target.to_string_lossy();
            let rel = path.strip_prefix(root).unwrap_or(&path);
            validate_symlink_chain(root, rel, &target_str)?;
            if let Ok(resolved) = fs::canonicalize(&path) {
                if !resolved.starts_with(root) {
                    return Err(ArchiveError::UnsafePath {
                        path: rel.display().to_string(),
                        reason: "symlink target escapes extraction root".to_string(),
                    });
                }
            }
        } else if meta.is_dir() {
            apply_sanitized_permissions(&path, raw_unix_mode(&meta), true);
            validate_extracted_staging(root, &path, state)?;
        } else if meta.is_file() {
            let len = meta.len();
            if len > state.limits.max_file_bytes {
                return Err(ArchiveError::LimitExceeded {
                    kind: "file_size",
                    limit: state.limits.max_file_bytes,
                    actual: len,
                });
            }
            let next_total = state.bytes_done.saturating_add(len);
            if next_total > state.limits.max_total_bytes {
                return Err(ArchiveError::LimitExceeded {
                    kind: "total_size",
                    limit: state.limits.max_total_bytes,
                    actual: next_total,
                });
            }
            state.bytes_done = next_total;
            apply_sanitized_permissions(&path, raw_unix_mode(&meta), false);
            state.report();
        } else {
            let rel = path.strip_prefix(root).unwrap_or(&path);
            return Err(ArchiveError::UnsafePath {
                path: rel.display().to_string(),
                reason: "special file type is not allowed in archive".to_string(),
            });
        }
    }
    Ok(())
}

#[cfg(unix)]
fn raw_unix_mode(meta: &fs::Metadata) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    Some(meta.permissions().mode())
}

#[cfg(not(unix))]
fn raw_unix_mode(_meta: &fs::Metadata) -> Option<u32> {
    None
}

// ---------------------------------------------------------------------------
// Compression
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct OutputIdentity {
    canonical: Option<PathBuf>,
    #[cfg(unix)]
    dev_ino: Option<(u64, u64)>,
}

impl OutputIdentity {
    fn from_path(path: &Path) -> Self {
        let canonical = path.canonicalize().ok().or_else(|| {
            let parent = path.parent().filter(|p| !p.as_os_str().is_empty())?;
            let name = path.file_name()?;
            Some(parent.canonicalize().ok()?.join(name))
        });
        #[cfg(unix)]
        let dev_ino = {
            use std::os::unix::fs::MetadataExt;
            fs::symlink_metadata(path).ok().map(|m| (m.dev(), m.ino()))
        };
        Self {
            canonical,
            #[cfg(unix)]
            dev_ino,
        }
    }

    fn matches(&self, candidate: &Path) -> bool {
        #[cfg(unix)]
        if let Some(target_id) = self.dev_ino {
            use std::os::unix::fs::MetadataExt;
            if let Ok(m) = fs::symlink_metadata(candidate) {
                if (m.dev(), m.ino()) == target_id {
                    return true;
                }
            }
        }
        if let Some(ref target_canon) = self.canonical {
            if let Ok(cand_canon) = candidate.canonicalize() {
                if &cand_canon == target_canon {
                    return true;
                }
            }
        }
        false
    }
}

struct CollectedEntry {
    src: PathBuf,
    archive_name: String,
    is_dir: bool,
    size: u64,
}

fn format_archive_path(rel: &Path) -> String {
    let mut parts = Vec::new();
    for comp in rel.components() {
        if let Component::Normal(seg) = comp {
            parts.push(seg.to_string_lossy().into_owned());
        }
    }
    parts.join("/")
}

fn collect_entries(
    sources: &[PathBuf],
    excluded: &[OutputIdentity],
    cancel: &AtomicBool,
) -> Result<(Vec<CollectedEntry>, u64), ArchiveError> {
    let mut entries = Vec::new();
    let mut total_bytes = 0u64;
    let mut seen_names = HashSet::new();

    for src in sources {
        if cancel.load(Ordering::Relaxed) {
            return Ok((entries, total_bytes));
        }
        let name = src.file_name().ok_or_else(|| {
            ArchiveError::InvalidInput(format!("source has no file name: {}", src.display()))
        })?;
        let rel_root = PathBuf::from(name);
        collect_recursive(
            src,
            &rel_root,
            excluded,
            cancel,
            &mut entries,
            &mut total_bytes,
            &mut seen_names,
        )?;
    }

    Ok((entries, total_bytes))
}

fn collect_recursive(
    src: &Path,
    rel: &Path,
    excluded: &[OutputIdentity],
    cancel: &AtomicBool,
    out: &mut Vec<CollectedEntry>,
    total_bytes: &mut u64,
    seen_names: &mut HashSet<String>,
) -> Result<(), ArchiveError> {
    if cancel.load(Ordering::Relaxed) {
        return Ok(());
    }
    if excluded.iter().any(|id| id.matches(src)) {
        return Ok(());
    }
    let meta = fs::symlink_metadata(src)?;
    if meta.file_type().is_symlink() {
        // Never follow symlinks when compressing.
        return Ok(());
    }

    let archive_name = format_archive_path(rel);
    if archive_name.is_empty() {
        return Ok(());
    }

    if meta.is_dir() {
        if seen_names.insert(archive_name.clone()) {
            out.push(CollectedEntry {
                src: src.to_path_buf(),
                archive_name,
                is_dir: true,
                size: 0,
            });
        }
        let mut children: Vec<_> = fs::read_dir(src)?.filter_map(|r| r.ok()).collect();
        children.sort_by_key(|e| e.file_name());
        for child in children {
            let child_path = child.path();
            let child_rel = rel.join(child.file_name());
            collect_recursive(
                &child_path,
                &child_rel,
                excluded,
                cancel,
                out,
                total_bytes,
                seen_names,
            )?;
        }
    } else if meta.is_file() {
        let len = meta.len();
        if seen_names.insert(archive_name.clone()) {
            *total_bytes = total_bytes.saturating_add(len);
            out.push(CollectedEntry {
                src: src.to_path_buf(),
                archive_name,
                is_dir: false,
                size: len,
            });
        }
    }
    Ok(())
}

struct ProgressReader<'a, R> {
    inner: R,
    cancel: &'a AtomicBool,
    bytes_done: &'a mut u64,
    bytes_total: u64,
    on_progress: &'a mut dyn FnMut(Progress),
    cancelled: &'a mut bool,
    unreported: u64,
}

impl<R: Read> Read for ProgressReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancel.load(Ordering::Relaxed) {
            *self.cancelled = true;
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let n = self.inner.read(buf)?;
        if n > 0 {
            let n64 = n as u64;
            *self.bytes_done = self.bytes_done.saturating_add(n64);
            self.unreported = self.unreported.saturating_add(n64);
            if self.unreported >= IO_BUF_SIZE as u64 {
                self.unreported = 0;
                (self.on_progress)(Progress {
                    bytes_done: *self.bytes_done,
                    bytes_total: self.bytes_total.max(*self.bytes_done),
                });
            }
        } else if self.unreported > 0 {
            self.unreported = 0;
            (self.on_progress)(Progress {
                bytes_done: *self.bytes_done,
                bytes_total: self.bytes_total.max(*self.bytes_done),
            });
        }
        Ok(n)
    }
}

/// Compresses `sources` into `output_path` using a hidden sibling temporary file that is
/// atomically renamed into place upon completion.
///
/// Refuses [`ArchiveFormat::Rar`], skips symlinks (`follow_symlinks(false)`), and skips
/// `output_path` (and its temp sibling) to prevent self-inclusion.
pub fn compress_entries(
    sources: &[PathBuf],
    output_path: &Path,
    options: &CompressOptions,
    on_progress: &mut dyn FnMut(Progress),
) -> Result<CopyOutcome, ArchiveError> {
    if sources.is_empty() {
        return Err(ArchiveError::InvalidInput(
            "no source files specified".to_string(),
        ));
    }
    if !options.format.can_compress() {
        return Err(ArchiveError::CannotCompressFormat(options.format));
    }
    if options.password.as_deref().is_some_and(|p| !p.is_empty())
        && !options.format.supports_password()
    {
        return Err(ArchiveError::InvalidInput(format!(
            "{} format does not support password encryption",
            options.format.label()
        )));
    }
    if options.format.is_single_file_stream() {
        if sources.len() != 1 {
            return Err(ArchiveError::InvalidInput(format!(
                "{} format only supports compressing a single file",
                options.format.label()
            )));
        }
        let meta = fs::symlink_metadata(&sources[0])?;
        if !meta.is_file() {
            return Err(ArchiveError::InvalidInput(format!(
                "{} format requires a regular file source",
                options.format.label()
            )));
        }
    }
    if options.cancel.load(Ordering::Relaxed) {
        return Ok(CopyOutcome::Cancelled);
    }

    if let Some(parent) = output_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }

    let (tmp, tmp_file) = TempOutputFile::create_for_output(output_path)?;
    let excluded = vec![
        OutputIdentity::from_path(output_path),
        OutputIdentity::from_path(tmp.path()),
    ];

    let (entries, total_bytes) = collect_entries(sources, &excluded, &options.cancel)?;
    if options.cancel.load(Ordering::Relaxed) {
        return Ok(CopyOutcome::Cancelled);
    }
    if entries.is_empty() {
        return Err(ArchiveError::InvalidInput(
            "no compressible entries found".to_string(),
        ));
    }

    let mut bytes_done = 0u64;
    on_progress(Progress {
        bytes_done: 0,
        bytes_total: total_bytes,
    });

    let completed = match options.format {
        ArchiveFormat::Zip => compress_zip(
            tmp_file,
            &entries,
            options,
            &mut bytes_done,
            total_bytes,
            on_progress,
        )?,
        ArchiveFormat::Tar => compress_tar(
            BufWriter::with_capacity(IO_BUF_SIZE, tmp_file),
            &entries,
            &options.cancel,
            &mut bytes_done,
            total_bytes,
            on_progress,
        )?,
        ArchiveFormat::TarGz => {
            let level = flate2::Compression::new(options.level.unwrap_or(6).min(9));
            let mut enc = GzEncoder::new(BufWriter::with_capacity(IO_BUF_SIZE, tmp_file), level);
            let ok = compress_tar(
                &mut enc,
                &entries,
                &options.cancel,
                &mut bytes_done,
                total_bytes,
                on_progress,
            )?;
            if ok {
                enc.finish()?.flush()?;
            }
            ok
        }
        ArchiveFormat::TarXz => {
            let opts = XzOptions::with_preset(options.level.unwrap_or(6).min(9));
            let mut enc = XzWriter::new(BufWriter::with_capacity(IO_BUF_SIZE, tmp_file), opts)
                .map_err(|e| ArchiveError::InvalidArchive(e.to_string()))?;
            let ok = compress_tar(
                &mut enc,
                &entries,
                &options.cancel,
                &mut bytes_done,
                total_bytes,
                on_progress,
            )?;
            if ok {
                enc.finish()?.flush()?;
            }
            ok
        }
        ArchiveFormat::TarLzma => {
            let opts = LzmaOptions::with_preset(options.level.unwrap_or(6).min(9));
            let mut enc = LzmaWriter::new_use_header(
                BufWriter::with_capacity(IO_BUF_SIZE, tmp_file),
                &opts,
                None,
            )
            .map_err(|e| ArchiveError::InvalidArchive(e.to_string()))?;
            let ok = compress_tar(
                &mut enc,
                &entries,
                &options.cancel,
                &mut bytes_done,
                total_bytes,
                on_progress,
            )?;
            if ok {
                enc.finish()?.flush()?;
            }
            ok
        }
        ArchiveFormat::TarZst => {
            let level = options.level.unwrap_or(3).min(22) as i32;
            let mut enc = zstd::stream::write::Encoder::new(
                BufWriter::with_capacity(IO_BUF_SIZE, tmp_file),
                level,
            )
            .map_err(|e| ArchiveError::InvalidArchive(e.to_string()))?;
            let ok = compress_tar(
                &mut enc,
                &entries,
                &options.cancel,
                &mut bytes_done,
                total_bytes,
                on_progress,
            )?;
            if ok {
                enc.finish()?.flush()?;
            }
            ok
        }
        ArchiveFormat::TarBz2 => {
            let level = bzip2::Compression::new(options.level.unwrap_or(6).clamp(1, 9));
            let mut enc = BzEncoder::new(BufWriter::with_capacity(IO_BUF_SIZE, tmp_file), level);
            let ok = compress_tar(
                &mut enc,
                &entries,
                &options.cancel,
                &mut bytes_done,
                total_bytes,
                on_progress,
            )?;
            if ok {
                enc.finish()?.flush()?;
            }
            ok
        }
        ArchiveFormat::Gz => {
            let level = flate2::Compression::new(options.level.unwrap_or(6).min(9));
            let mut enc = GzEncoder::new(BufWriter::with_capacity(IO_BUF_SIZE, tmp_file), level);
            let ok = compress_single_file(
                &entries[0].src,
                &mut enc,
                &options.cancel,
                &mut bytes_done,
                total_bytes,
                on_progress,
            )?;
            if ok {
                enc.finish()?.flush()?;
            }
            ok
        }
        ArchiveFormat::Xz => {
            let opts = XzOptions::with_preset(options.level.unwrap_or(6).min(9));
            let mut enc = XzWriter::new(BufWriter::with_capacity(IO_BUF_SIZE, tmp_file), opts)
                .map_err(|e| ArchiveError::InvalidArchive(e.to_string()))?;
            let ok = compress_single_file(
                &entries[0].src,
                &mut enc,
                &options.cancel,
                &mut bytes_done,
                total_bytes,
                on_progress,
            )?;
            if ok {
                enc.finish()?.flush()?;
            }
            ok
        }
        ArchiveFormat::Zst => {
            let level = options.level.unwrap_or(3).min(22) as i32;
            let mut enc = zstd::stream::write::Encoder::new(
                BufWriter::with_capacity(IO_BUF_SIZE, tmp_file),
                level,
            )
            .map_err(|e| ArchiveError::InvalidArchive(e.to_string()))?;
            let ok = compress_single_file(
                &entries[0].src,
                &mut enc,
                &options.cancel,
                &mut bytes_done,
                total_bytes,
                on_progress,
            )?;
            if ok {
                enc.finish()?.flush()?;
            }
            ok
        }
        ArchiveFormat::Bz2 => {
            let level = bzip2::Compression::new(options.level.unwrap_or(6).clamp(1, 9));
            let mut enc = BzEncoder::new(BufWriter::with_capacity(IO_BUF_SIZE, tmp_file), level);
            let ok = compress_single_file(
                &entries[0].src,
                &mut enc,
                &options.cancel,
                &mut bytes_done,
                total_bytes,
                on_progress,
            )?;
            if ok {
                enc.finish()?.flush()?;
            }
            ok
        }
        ArchiveFormat::SevenZ => compress_7z(
            tmp_file,
            &entries,
            options,
            &mut bytes_done,
            total_bytes,
            on_progress,
        )?,
        ArchiveFormat::Rar => return Err(ArchiveError::CannotCompressFormat(ArchiveFormat::Rar)),
    };

    if !completed || options.cancel.load(Ordering::Relaxed) {
        return Ok(CopyOutcome::Cancelled);
    }

    tmp.commit(output_path)?;
    Ok(CopyOutcome::Completed)
}

fn copy_stream_with_progress(
    src: &Path,
    dst: &mut dyn Write,
    buf: &mut Vec<u8>,
    cancel: &AtomicBool,
    bytes_done: &mut u64,
    bytes_total: u64,
    on_progress: &mut dyn FnMut(Progress),
) -> Result<bool, ArchiveError> {
    if buf.len() < COPY_BUF_SIZE {
        buf.resize(COPY_BUF_SIZE, 0);
    }
    let mut reader = File::open(src)?;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Ok(false);
        }
        let n = reader.read(buf)?;
        if n == 0 {
            break;
        }
        dst.write_all(&buf[..n])?;
        *bytes_done = bytes_done.saturating_add(n as u64);
        on_progress(Progress {
            bytes_done: *bytes_done,
            bytes_total: bytes_total.max(*bytes_done),
        });
    }
    Ok(true)
}

fn compress_single_file(
    src: &Path,
    dst: &mut dyn Write,
    cancel: &AtomicBool,
    bytes_done: &mut u64,
    bytes_total: u64,
    on_progress: &mut dyn FnMut(Progress),
) -> Result<bool, ArchiveError> {
    let mut buf = Vec::new();
    copy_stream_with_progress(
        src,
        dst,
        &mut buf,
        cancel,
        bytes_done,
        bytes_total,
        on_progress,
    )
}

fn compress_zip(
    file: File,
    entries: &[CollectedEntry],
    options: &CompressOptions,
    bytes_done: &mut u64,
    bytes_total: u64,
    on_progress: &mut dyn FnMut(Progress),
) -> Result<bool, ArchiveError> {
    let mut writer = ZipWriter::new(BufWriter::with_capacity(IO_BUF_SIZE, file));
    let mut buf = Vec::new();
    let level = options.level.map(|l| l.min(9) as i64);
    let password = options.password.as_deref().filter(|p| !p.is_empty());

    for entry in entries {
        if options.cancel.load(Ordering::Relaxed) {
            return Ok(false);
        }
        let mut opts = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .compression_level(level)
            .large_file(entry.size > 0xFFFF_FFFF);

        if let Some(mode) = fs::symlink_metadata(&entry.src)
            .ok()
            .and_then(|m| raw_unix_mode(&m))
        {
            opts = opts.unix_permissions(mode & 0o777);
        }
        if entry.is_dir {
            let dir_name = if entry.archive_name.ends_with('/') {
                entry.archive_name.clone()
            } else {
                format!("{}/", entry.archive_name)
            };
            writer
                .add_directory(dir_name, opts)
                .map_err(|e| ArchiveError::InvalidArchive(e.to_string()))?;
        } else {
            if let Some(pw) = password {
                opts = opts.with_aes_encryption(AesMode::Aes256, pw);
            }
            writer
                .start_file(&entry.archive_name, opts)
                .map_err(|e| ArchiveError::InvalidArchive(e.to_string()))?;
            if !copy_stream_with_progress(
                &entry.src,
                &mut writer,
                &mut buf,
                &options.cancel,
                bytes_done,
                bytes_total,
                on_progress,
            )? {
                return Ok(false);
            }
        }
    }

    let mut inner = writer
        .finish()
        .map_err(|e| ArchiveError::InvalidArchive(e.to_string()))?;
    inner.flush()?;
    Ok(true)
}

fn compress_tar<W: Write>(
    writer: W,
    entries: &[CollectedEntry],
    cancel: &AtomicBool,
    bytes_done: &mut u64,
    bytes_total: u64,
    on_progress: &mut dyn FnMut(Progress),
) -> Result<bool, ArchiveError> {
    let mut builder = tar::Builder::new(writer);
    builder.follow_symlinks(false);

    for entry in entries {
        if cancel.load(Ordering::Relaxed) {
            return Ok(false);
        }
        if entry.is_dir {
            builder
                .append_dir(&entry.archive_name, &entry.src)
                .map_err(ArchiveError::Io)?;
        } else {
            let meta = fs::symlink_metadata(&entry.src)?;
            let mut header = tar::Header::new_gnu();
            header.set_metadata_in_mode(&meta, tar::HeaderMode::Deterministic);
            header.set_size(meta.len());
            header.set_cksum();

            let mut cancelled = false;
            let file = File::open(&entry.src)?;
            let buf_cap = entry.size.clamp(8 * 1024, IO_BUF_SIZE as u64) as usize;
            let reader = ProgressReader {
                inner: BufReader::with_capacity(buf_cap, file),
                cancel,
                bytes_done,
                bytes_total,
                on_progress,
                cancelled: &mut cancelled,
                unreported: 0,
            };
            match builder.append_data(&mut header, &entry.archive_name, reader) {
                Ok(()) => {}
                Err(_) if cancelled => return Ok(false),
                Err(e) => return Err(ArchiveError::Io(e)),
            }
        }
    }

    builder.finish()?;
    Ok(true)
}

fn compress_7z(
    file: File,
    entries: &[CollectedEntry],
    options: &CompressOptions,
    bytes_done: &mut u64,
    bytes_total: u64,
    on_progress: &mut dyn FnMut(Progress),
) -> Result<bool, ArchiveError> {
    let mut writer = SevenZWriter::new(BufWriter::with_capacity(IO_BUF_SIZE, file))
        .map_err(|e| map_7z_error(e, options.password.is_some()))?;

    let mut lzma2 = Lzma2Options::from_level(options.level.unwrap_or(5).min(9));
    lzma2.set_cancellation(Arc::clone(&options.cancel));

    let password = options.password.as_deref().filter(|p| !p.is_empty());
    let mut methods: Vec<EncoderConfiguration> = Vec::with_capacity(2);
    if let Some(pw) = password {
        methods.push(AesEncoderOptions::new(SevenZPassword::from(pw)).into());
        writer.set_encrypt_header(true);
    }
    methods.push(lzma2.into());
    writer.set_content_methods(methods);

    for entry in entries {
        if options.cancel.load(Ordering::Relaxed) {
            return Ok(false);
        }
        let sz_entry = SevenZEntry::from_path(&entry.src, entry.archive_name.clone());
        if entry.is_dir {
            writer
                .push_archive_entry::<File>(sz_entry, None)
                .map_err(|e| map_7z_error(e, password.is_some()))?;
        } else {
            let mut cancelled = false;
            let file = File::open(&entry.src)?;
            let buf_cap = entry.size.clamp(8 * 1024, IO_BUF_SIZE as u64) as usize;
            let reader = ProgressReader {
                inner: BufReader::with_capacity(buf_cap, file),
                cancel: &options.cancel,
                bytes_done,
                bytes_total,
                on_progress,
                cancelled: &mut cancelled,
                unreported: 0,
            };
            match writer.push_archive_entry(sz_entry, Some(reader)) {
                Ok(_) => {}
                Err(_) if cancelled || options.cancel.load(Ordering::Relaxed) => return Ok(false),
                Err(e) => return Err(map_7z_error(e, password.is_some())),
            }
        }
    }

    let mut inner = writer.finish()?;
    inner.flush()?;
    Ok(true)
}

#[allow(dead_code)]
fn _assert_send_sync<T: Send + Sync>() {}

#[allow(dead_code)]
fn _assert_archive_types_send_sync() {
    _assert_send_sync::<ArchiveFormat>();
    _assert_send_sync::<ArchiveLimits>();
    _assert_send_sync::<ExtractOptions>();
    _assert_send_sync::<CompressOptions>();
    _assert_send_sync::<ArchiveEntryInfo>();
}
