use std::ffi::OsString;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use crate::delete::remove_file_or_link;
use crate::same_dir::{
    path_below, refuse_into_itself, refuse_merging_into_source, refuse_replacing_holder,
};

pub const DEFAULT_CHUNK_SIZE: usize = 1024 * 1024;

/// What to do when a target already exists. Applied per entry, so inside a merged folder each
/// file is decided on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictPolicy {
    /// Leave the existing target untouched; its bytes still count as done.
    Skip,
    /// Replace the target file once its new copy is complete, so cancelling keeps the original.
    /// Files already replaced before a cancel stay replaced. Replacing a folder with a file (or
    /// the reverse) deletes the old target up front.
    Replace,
    /// Copy to `name (N).ext` (`name (N)` without an extension), with the smallest free N >= 1.
    KeepBoth,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub bytes_done: u64,
    pub bytes_total: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyOutcome {
    Completed,
    /// The cancel flag was set; everything this job newly created has been removed.
    Cancelled,
}

#[derive(Debug, Clone)]
pub struct CopyOptions {
    pub policy: ConflictPolicy,
    pub chunk_size: usize,
    pub cancel: Arc<AtomicBool>,
}

impl CopyOptions {
    pub fn new(policy: ConflictPolicy, cancel: Arc<AtomicBool>) -> Self {
        Self {
            policy,
            chunk_size: DEFAULT_CHUNK_SIZE,
            cancel,
        }
    }
}

/// Copies `src` (file, folder or symlink) into `dest_dir` under its own name.
///
/// Files are written to a hidden `.name.kwati-partial` sibling and renamed into place when
/// complete. Folders are walked without following symlinks. On Unix a symlink is recreated as a
/// symlink; on other platforms symlinks are skipped. `on_progress` is called once with 0 bytes
/// done, then after every chunk and every skipped entry, ending at exactly `bytes_total`.
/// Permissions of regular files are preserved.
pub fn copy_entry(
    src: &Path,
    dest_dir: &Path,
    options: &CopyOptions,
    on_progress: &mut dyn FnMut(Progress),
) -> io::Result<CopyOutcome> {
    copy_entry_with(src, dest_dir, options, on_progress, &mut |_, _| {})
}

/// [`copy_entry`], giving `on_entry` each entry of the source that it copies, just before it does,
/// with the metadata of that moment. Those that it skips or does not see are left out.
pub(crate) fn copy_entry_with(
    src: &Path,
    dest_dir: &Path,
    options: &CopyOptions,
    on_progress: &mut dyn FnMut(Progress),
    on_entry: &mut dyn FnMut(&Path, &fs::Metadata),
) -> io::Result<CopyOutcome> {
    let name = src
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "source has no file name"))?;
    refuse_into_itself(&src.into(), &dest_dir.into())?;
    let target = dest_dir.join(name);
    refuse_merging_into_source(
        &src.into(),
        &target.as_path().into(),
        path_below(src, &target),
        options.policy,
        |location| match fs::symlink_metadata(location.path()) {
            Ok(meta) => Ok(Some(meta.is_dir())),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err),
        },
    )?;
    let mut job = Job {
        options,
        on_progress,
        on_entry,
        done: 0,
        total: size_of(src)?,
        created: Vec::new(),
        buf: Vec::new(),
    };
    job.report();
    match job.entry(src, &target) {
        Ok(true) => Ok(CopyOutcome::Completed),
        Ok(false) => {
            job.rollback();
            Ok(CopyOutcome::Cancelled)
        }
        Err(err) => {
            job.rollback();
            Err(err)
        }
    }
}

fn size_of(path: &Path) -> io::Result<u64> {
    let meta = fs::symlink_metadata(path)?;
    if meta.is_dir() {
        let mut sum = 0;
        for child in fs::read_dir(path)? {
            sum += size_of(&child?.path())?;
        }
        Ok(sum)
    } else if meta.is_file() {
        Ok(meta.len())
    } else {
        Ok(0)
    }
}

fn unique_name(path: &Path) -> PathBuf {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let ext = path.extension().map(|e| e.to_string_lossy());
    (1..)
        .map(|n| match &ext {
            Some(ext) => path.with_file_name(format!("{stem} ({n}).{ext}")),
            None => path.with_file_name(format!("{stem} ({n})")),
        })
        .find(|candidate| fs::symlink_metadata(candidate).is_err())
        .expect("unbounded range")
}

fn create_partial_file(dst: &Path) -> io::Result<(PathBuf, fs::File)> {
    static NEXT_ID: AtomicU64 = AtomicU64::new(1);

    let file_name = dst.file_name().unwrap_or_default();
    let mut attempt = 0u32;
    loop {
        let mut name = OsString::from(".");
        name.push(file_name);
        if attempt > 0 {
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            name.push(format!(".{}-{id}", std::process::id()));
        }
        name.push(".kwati-partial");
        let path = dst.with_file_name(name);

        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }

        match opts.open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists && attempt < 64 => {
                attempt += 1;
            }
            Err(err) => return Err(err),
        }
    }
}

#[cfg(target_os = "linux")]
fn copy_range_step(
    reader: &fs::File,
    writer: &fs::File,
    max_len: usize,
) -> io::Result<Option<usize>> {
    use std::os::unix::io::AsRawFd;

    let rc = unsafe {
        libc::copy_file_range(
            reader.as_raw_fd(),
            std::ptr::null_mut(),
            writer.as_raw_fd(),
            std::ptr::null_mut(),
            max_len,
            0,
        )
    };
    if rc >= 0 {
        return Ok(Some(rc as usize));
    }
    let err = io::Error::last_os_error();
    if matches!(
        err.raw_os_error(),
        Some(libc::EXDEV | libc::ENOSYS | libc::EINVAL | libc::EOPNOTSUPP | libc::EPERM)
    ) {
        return Ok(None);
    }
    Err(err)
}

struct Job<'a> {
    options: &'a CopyOptions,
    on_progress: &'a mut dyn FnMut(Progress),
    on_entry: &'a mut dyn FnMut(&Path, &fs::Metadata),
    done: u64,
    total: u64,
    created: Vec<PathBuf>,
    buf: Vec<u8>,
}

impl Job<'_> {
    fn report(&mut self) {
        (self.on_progress)(Progress {
            bytes_done: self.done,
            bytes_total: self.total,
        });
    }

    fn cancelled(&self) -> bool {
        self.options.cancel.load(Ordering::Relaxed)
    }

    fn rollback(&self) {
        for path in self.created.iter().rev() {
            let _ = match fs::symlink_metadata(path) {
                Ok(meta) if meta.is_dir() => fs::remove_dir(path),
                _ => fs::remove_file(path),
            };
        }
    }

    /// Returns `Ok(false)` when cancelled.
    fn entry(&mut self, src: &Path, dst: &Path) -> io::Result<bool> {
        if self.cancelled() {
            return Ok(false);
        }
        let meta = fs::symlink_metadata(src)?;
        // Not verified: symlink creation on Windows may need elevated rights, so they are skipped.
        // This comes first because `Replace` would remove a target that nothing takes the place of.
        #[cfg(not(unix))]
        if meta.is_symlink() {
            return Ok(true);
        }
        let Some(dst) = self.resolve_conflict(src, &meta, dst)? else {
            self.done += size_of(src)?;
            self.report();
            return Ok(true);
        };
        (self.on_entry)(src, &meta);

        if meta.is_dir() {
            if fs::symlink_metadata(&dst).is_err() {
                fs::create_dir(&dst)?;
                self.created.push(dst.clone());
            }
            for child in fs::read_dir(src)? {
                let child = child?;
                if !self.entry(&child.path(), &dst.join(child.file_name()))? {
                    return Ok(false);
                }
            }
            Ok(true)
        } else if meta.is_file() {
            self.file(src, &dst, &meta)
        } else {
            #[cfg(unix)]
            self.symlink(src, &dst)?;
            Ok(true)
        }
    }

    /// `None` means skip. Folders merge into an existing folder unless the policy is KeepBoth.
    fn resolve_conflict(
        &self,
        src: &Path,
        src_meta: &fs::Metadata,
        dst: &Path,
    ) -> io::Result<Option<PathBuf>> {
        let existing = match fs::symlink_metadata(dst) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Ok(Some(dst.to_path_buf()))
            }
            Err(err) => return Err(err),
        };
        let policy = self.options.policy;
        if src_meta.is_dir() && existing.is_dir() && policy != ConflictPolicy::KeepBoth {
            return Ok(Some(dst.to_path_buf()));
        }
        match policy {
            ConflictPolicy::Skip => Ok(None),
            ConflictPolicy::Replace => {
                // A finished file is renamed over the old one, which keeps the original on cancel.
                if src_meta.is_file() && !existing.is_dir() {
                    return Ok(Some(dst.to_path_buf()));
                }
                if existing.is_dir() {
                    refuse_replacing_holder(&src.into(), &dst.into())?;
                    fs::remove_dir_all(dst)?;
                } else {
                    remove_file_or_link(dst, existing.file_type())?;
                }
                Ok(Some(dst.to_path_buf()))
            }
            ConflictPolicy::KeepBoth => Ok(Some(unique_name(dst))),
        }
    }

    fn file(&mut self, src: &Path, dst: &Path, meta: &fs::Metadata) -> io::Result<bool> {
        let existed = fs::symlink_metadata(dst).is_ok();
        let mut reader = fs::File::open(src)?;
        let (partial, mut writer) = create_partial_file(dst)?;
        self.created.push(partial.clone());
        let chunk_size = self.options.chunk_size.max(1);
        #[cfg(target_os = "linux")]
        let mut use_copy_range = true;
        loop {
            if self.cancelled() {
                return Ok(false);
            }
            #[cfg(target_os = "linux")]
            if use_copy_range {
                match copy_range_step(&reader, &writer, chunk_size)? {
                    Some(0) => break,
                    Some(n) => {
                        self.done += n as u64;
                        self.report();
                        continue;
                    }
                    None => {
                        use_copy_range = false;
                    }
                }
            }
            if self.buf.len() < chunk_size {
                self.buf.resize(chunk_size, 0);
            }
            let n = reader.read(&mut self.buf)?;
            if n == 0 {
                break;
            }
            writer.write_all(&self.buf[..n])?;
            self.done += n as u64;
            self.report();
        }
        writer.set_permissions(meta.permissions())?;
        drop(writer);
        fs::rename(&partial, dst)?;
        self.created.pop();
        if !existed {
            self.created.push(dst.to_path_buf());
        }
        Ok(true)
    }

    #[cfg(unix)]
    fn symlink(&mut self, src: &Path, dst: &Path) -> io::Result<()> {
        std::os::unix::fs::symlink(fs::read_link(src)?, dst)?;
        self.created.push(dst.to_path_buf());
        Ok(())
    }
}
