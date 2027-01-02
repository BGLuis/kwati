//! RAR archives, read without an external tool.
//!
//! `rar-reader` does not decrypt, and refuses a few rare kinds of archive. Only those are left to
//! `unrar` or `7z`, when one is installed.

use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use chrono::{Local, TimeZone};
use rar_reader::{
    volume_path, Archive, DateTime, EntryKind, Error, Format, HostOs, LimitKind, Limits, Method,
    Unsupported,
};

use super::{
    apply_sanitized_permissions, ensure_no_symlink_parents, extract_rar_cli, find_rar_tool,
    list_rar_cli, validate_relative_path, validate_symlink_target, ArchiveEntryInfo, ArchiveError,
    ArchiveFormat, ArchiveLimits, ExtractOptions, ExtractState,
};

/// What the decoder needs besides the dictionary.
const DECODER_OVERHEAD_BYTES: u64 = 64 * 1024 * 1024;

/// Reads the headers of an archive and of the volumes that continue it. `open_volume` opens each.
pub(super) fn open<R: Read + Seek>(
    path: &Path,
    limits: Limits,
    mut open_volume: impl FnMut(&Path) -> io::Result<R>,
) -> Result<Archive<R>, Error> {
    let first = open_volume(path).map_err(Error::Io)?;
    Archive::with_volumes(
        first,
        |index| {
            let Some(volume) = volume_path(path, index) else {
                return Ok(None);
            };
            match open_volume(&volume) {
                Ok(volume) => Ok(Some(volume)),
                Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(err) => Err(err),
            }
        },
        limits,
    )
}

pub(super) fn map_error(err: Error) -> ArchiveError {
    match err {
        Error::Io(err) | Error::Output(err) => ArchiveError::Io(err),
        err if is_encrypted(&err) => ArchiveError::PasswordRequired,
        Error::Unsupported(_) => {
            ArchiveError::UnsupportedFormat(ArchiveFormat::Rar.label().to_string())
        }
        err => ArchiveError::InvalidArchive(err.to_string()),
    }
}

fn is_encrypted(err: &Error) -> bool {
    matches!(
        err,
        Error::Unsupported(Unsupported::EncryptedData | Unsupported::EncryptedHeaders)
    )
}

/// Whether the archive may be fine, and another program able to read it.
fn needs_external_tool(err: &Error) -> bool {
    matches!(err, Error::Unsupported(_) | Error::Limit(LimitKind::Memory))
}

struct Cancellable<'a> {
    inner: File,
    cancel: &'a AtomicBool,
}

impl Read for Cancellable<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancel.load(Ordering::Relaxed) {
            // Not `ErrorKind::Interrupted`, which `read_exact` retries forever.
            return Err(io::Error::other("cancelled"));
        }
        self.inner.read(buf)
    }
}

impl Seek for Cancellable<'_> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}

fn open_cancellable<'a>(
    path: &Path,
    limits: &ArchiveLimits,
    cancel: &'a AtomicBool,
) -> Result<Archive<BufReader<Cancellable<'a>>>, Error> {
    let mut rar_limits = Limits::default();
    rar_limits.max_memory = (limits.max_memory_kb as u64)
        .saturating_mul(1024)
        .saturating_add(DECODER_OVERHEAD_BYTES);
    // `ExtractState` limits what is written, as it does for the other formats.
    rar_limits.max_entry_size = u64::MAX;
    rar_limits.max_total_size = u64::MAX;
    rar_limits.max_ratio = u64::MAX;
    open(path, rar_limits, |volume| {
        Ok(BufReader::new(Cancellable {
            inner: File::open(volume)?,
            cancel,
        }))
    })
}

pub(super) fn list(
    archive_path: &Path,
    options: &ExtractOptions,
) -> Result<Vec<ArchiveEntryInfo>, ArchiveError> {
    let archive = match open_cancellable(archive_path, &options.limits, &options.cancel) {
        Ok(archive) => archive,
        Err(_) if options.cancel.load(Ordering::Relaxed) => return Err(ArchiveError::Cancelled),
        Err(err) if needs_external_tool(&err) => {
            if is_encrypted(&err) && options.password.is_none() {
                return Err(ArchiveError::PasswordRequired);
            }
            return list_rar_cli(archive_path, options);
        }
        Err(err) => return Err(map_error(err)),
    };
    if archive.entries().len() > options.limits.max_entries {
        return Err(ArchiveError::LimitExceeded {
            kind: "entries",
            limit: options.limits.max_entries as u64,
            actual: archive.entries().len() as u64,
        });
    }
    let mut entries = Vec::with_capacity(archive.entries().len());
    for entry in archive.entries() {
        let Some(path) = validate_relative_path(&entry.name)? else {
            continue;
        };
        entries.push(ArchiveEntryInfo {
            path,
            is_dir: entry.is_dir(),
            size: entry.size,
            encrypted: entry.encrypted,
        });
    }
    Ok(entries)
}

enum Failure {
    Rar(Error),
    Archive(ArchiveError),
}

impl From<Error> for Failure {
    fn from(err: Error) -> Self {
        Self::Rar(err)
    }
}

impl From<ArchiveError> for Failure {
    fn from(err: ArchiveError) -> Self {
        Self::Archive(err)
    }
}

impl From<io::Error> for Failure {
    fn from(err: io::Error) -> Self {
        Self::Archive(err.into())
    }
}

pub(super) fn extract(
    archive_path: &Path,
    staging: &Path,
    options: &ExtractOptions,
    state: &mut ExtractState<'_>,
) -> Result<bool, ArchiveError> {
    let result = extract_entries(archive_path, staging, options, state);
    if state.cancelled() {
        return Ok(false);
    }
    match result {
        Ok(()) => Ok(true),
        Err(Failure::Archive(err)) => Err(err),
        Err(Failure::Rar(err)) if needs_external_tool(&err) => {
            // Before asking for a password that nothing here could use.
            find_rar_tool()?;
            if is_encrypted(&err) && options.password.is_none() {
                return Err(ArchiveError::PasswordRequired);
            }
            clear_dir(staging)?;
            state.bytes_done = 0;
            state.entries_seen = 0;
            extract_rar_cli(archive_path, staging, options, state)
        }
        Err(Failure::Rar(err)) => Err(map_error(err)),
    }
}

fn clear_dir(dir: &Path) -> io::Result<()> {
    for child in fs::read_dir(dir)? {
        let child = child?;
        if child.file_type()?.is_dir() {
            fs::remove_dir_all(child.path())?;
        } else {
            fs::remove_file(child.path())?;
        }
    }
    Ok(())
}

fn extract_entries(
    archive_path: &Path,
    staging: &Path,
    options: &ExtractOptions,
    state: &mut ExtractState<'_>,
) -> Result<(), Failure> {
    let mut archive = open_cancellable(archive_path, &options.limits, &options.cancel)?;
    // Known from the headers: refusing now saves extracting everything before the first of them.
    for entry in archive.entries().iter().filter(|entry| entry.is_file()) {
        if entry.encrypted {
            return Err(Error::Unsupported(Unsupported::EncryptedData).into());
        }
        let stored = entry.method == Method::Store;
        if entry.solid && !stored && archive.format() == Format::Rar4 {
            return Err(Error::Unsupported(Unsupported::Rar4Solid).into());
        }
    }
    state.bytes_total = archive
        .entries()
        .iter()
        .fold(0, |total, entry| total.saturating_add(entry.size));

    let mut deferred_dir_modes: Vec<(PathBuf, Option<u32>)> = Vec::new();
    for index in 0..archive.entries().len() {
        if state.cancelled() {
            return Ok(());
        }
        let entry = archive.entries()[index].clone();
        let Some(rel) = validate_relative_path(&entry.name)? else {
            continue;
        };
        state.bump_entry()?;
        ensure_no_symlink_parents(staging, &rel)?;
        let out_path = staging.join(&rel);
        let unix_mode = (entry.host_os == HostOs::Unix).then_some(entry.attributes);

        // Before anything is created: a repeated name must not write through an earlier link.
        if fs::symlink_metadata(&out_path).is_ok_and(|meta| !meta.is_dir()) {
            fs::remove_file(&out_path)?;
        }

        if entry.is_dir() {
            fs::create_dir_all(&out_path)?;
            deferred_dir_modes.push((out_path, unix_mode));
            continue;
        }
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)?;
        }
        match &entry.kind {
            EntryKind::Symlink { target, .. } | EntryKind::Junction { target } => {
                let target = target_text(target)?;
                validate_symlink_target(&rel, target)?;
                #[cfg(unix)]
                std::os::unix::fs::symlink(target, &out_path)?;
            }
            EntryKind::Hardlink { target } => {
                fs::hard_link(extracted_file(staging, target)?, &out_path)?;
            }
            EntryKind::FileCopy { target } => {
                let mut source = File::open(extracted_file(staging, target)?)?;
                let mut out = File::create(&out_path)?;
                if !state.copy_bounded(&mut source, &mut out)? {
                    return Ok(());
                }
                finish_file(out, &out_path, unix_mode, entry.modified);
            }
            _ => {
                let mut out = BufWriter::new(BoundedWriter {
                    file: File::create(&out_path)?,
                    file_bytes: 0,
                    state,
                    refused: None,
                });
                let result = archive.extract(index, &mut out);
                let flushed = out.flush();
                let (writer, _) = out.into_parts();
                if let Some(err) = writer.refused {
                    return Err(err.into());
                }
                result?;
                flushed?;
                finish_file(writer.file, &out_path, unix_mode, entry.modified);
            }
        }
    }

    for (dir_path, mode) in deferred_dir_modes.into_iter().rev() {
        apply_sanitized_permissions(&dir_path, mode, true);
    }
    Ok(())
}

fn target_text(target: &[u8]) -> Result<&str, ArchiveError> {
    std::str::from_utf8(target).map_err(|_| ArchiveError::UnsafePath {
        path: String::from_utf8_lossy(target).into_owned(),
        reason: "link target is not valid UTF-8".to_string(),
    })
}

/// The file a hard link or a copy refers to, which must have been extracted already.
fn extracted_file(staging: &Path, target: &[u8]) -> Result<PathBuf, ArchiveError> {
    let target = target_text(target)?;
    let refuse = |reason: &str| ArchiveError::UnsafePath {
        path: target.to_string(),
        reason: reason.to_string(),
    };
    let rel = validate_relative_path(target)?.ok_or_else(|| refuse("link target is empty"))?;
    ensure_no_symlink_parents(staging, &rel)?;
    let path = staging.join(rel);
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.is_file() => Ok(path),
        _ => Err(refuse("link target is not a file of the archive")),
    }
}

fn finish_file(file: File, path: &Path, unix_mode: Option<u32>, modified: Option<DateTime>) {
    if let Some(modified) = modified.and_then(system_time) {
        let _ = file.set_modified(modified);
    }
    drop(file);
    apply_sanitized_permissions(path, unix_mode, false);
}

fn system_time(time: DateTime) -> Option<SystemTime> {
    let read = chrono::DateTime::from_timestamp(time.unix_seconds(), time.nanosecond)?;
    if time.utc {
        return Some(read.into());
    }
    // RAR 4 keeps the clock of the computer that made it, without the time zone.
    let local = Local.from_local_datetime(&read.naive_utc()).earliest()?;
    Some(local.into())
}

/// Applies the limits and the cancel flag to what the decoder writes.
struct BoundedWriter<'s, 'a> {
    file: File,
    file_bytes: u64,
    state: &'s mut ExtractState<'a>,
    refused: Option<ArchiveError>,
}

impl Write for BoundedWriter<'_, '_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.state.cancelled() {
            return Err(io::Error::other("cancelled"));
        }
        if let Err(err) = self.state.charge(&mut self.file_bytes, buf.len() as u64) {
            self.refused = Some(err);
            return Err(io::Error::other("limit exceeded"));
        }
        self.file.write_all(buf)?;
        self.state.report();
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}
