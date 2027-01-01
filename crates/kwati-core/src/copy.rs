use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::SystemTime;

use crate::delete::remove_file_or_link;
use crate::rename_noreplace;
use crate::same_dir::{
    path_below, refuse_into_itself, refuse_merging_into_source, refuse_replacing_holder,
};

pub const DEFAULT_CHUNK_SIZE: usize = 1024 * 1024;

/// What to do when a target already exists. Applied per entry, so inside a merged folder each
/// file is decided on its own. It is about what others put there: two entries of the source that
/// have the same name for the target, as `A` and `a` may, are both kept under any policy.
///
/// It is decided when the copy of an entry starts. A file that takes the name after that is never
/// replaced: under `Skip` the entry is skipped after all, otherwise it gets a name as `KeepBoth`
/// gives.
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
    copy_entry_with(src, dest_dir, options, on_progress, None, &Disk::REAL)
}

pub(crate) type OnEntry<'a> = &'a mut dyn FnMut(&Path, &fs::Metadata);

/// The last steps of writing, where a full disk, a quota or a lost network mount may first show.
pub(crate) struct Disk {
    pub(crate) close: fn(fs::File) -> io::Result<()>,
    pub(crate) sync: fn(&fs::File) -> io::Result<()>,
    /// Writes all that waits for the file system that holds the file.
    pub(crate) sync_file_system: fn(&fs::File) -> io::Result<()>,
}

impl Disk {
    pub(crate) const REAL: Self = Self {
        close,
        sync: |file| unless_unsupported(sync(file)),
        sync_file_system: |file| unless_unsupported(sync_file_system(file)),
    };
}

/// Dropping the file would ignore the error.
#[cfg(unix)]
fn close(file: fs::File) -> io::Result<()> {
    use std::os::unix::io::IntoRawFd;

    match unsafe { libc::close(file.into_raw_fd()) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

#[cfg(not(unix))]
fn close(_file: fs::File) -> io::Result<()> {
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn sync(file: &fs::File) -> io::Result<()> {
    file.sync_all()
}

/// `File::sync_all` also empties the cache of the drive, which takes far longer and which network
/// mounts refuse.
#[cfg(target_os = "macos")]
fn sync(file: &fs::File) -> io::Result<()> {
    use std::os::unix::io::AsRawFd;

    match unsafe { libc::fsync(file.as_raw_fd()) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// Some file systems cannot sync, and a move to them must still work.
fn unless_unsupported(synced: io::Result<()>) -> io::Result<()> {
    // ERROR_INVALID_FUNCTION and ERROR_NOT_SUPPORTED.
    let is_windows_code =
        |err: &io::Error| cfg!(windows) && matches!(err.raw_os_error(), Some(1 | 50));
    match synced {
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::Unsupported | io::ErrorKind::InvalidInput
            ) || is_windows_code(&err) =>
        {
            Ok(())
        }
        synced => synced,
    }
}

/// Fails too when something could not be written since `file` was opened.
#[cfg(target_os = "linux")]
fn sync_file_system(file: &fs::File) -> io::Result<()> {
    use std::os::unix::io::AsRawFd;

    match unsafe { libc::syncfs(file.as_raw_fd()) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

#[cfg(not(target_os = "linux"))]
fn sync_file_system(_file: &fs::File) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

/// [`copy_entry`] for a caller that removes the source afterwards when it gives `on_entry`. That
/// gets each entry of the source that is copied, with the metadata from just before; those skipped
/// or not seen are left out. The copy is then on the disk when this returns.
pub(crate) fn copy_entry_with(
    src: &Path,
    dest_dir: &Path,
    options: &CopyOptions,
    on_progress: &mut dyn FnMut(Progress),
    on_entry: Option<OnEntry>,
    disk: &Disk,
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
        disk,
        // A file alone does not have to wait for what others write.
        syncs_each_file: on_entry.is_some() && fs::symlink_metadata(src)?.is_file(),
        on_entry: on_entry.map(|on_entry| on_entry as _),
        file_systems: Vec::new(),
        done: 0,
        total: size_of(src)?,
        created: Vec::new(),
        written: HashSet::new(),
        folders: Vec::new(),
        buf: Vec::new(),
    };
    job.report();
    job.will_write_in(dest_dir);
    let copied = job.entry(src, &target).and_then(|completed| {
        if completed {
            job.sync()?;
        }
        Ok(completed)
    });
    match copied {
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

/// What tells that an entry is one seen before, whatever name leads to it. Either is enough: some
/// file systems (FAT, FUSE) give an entry another inode later or under another spelling, and some
/// servers change the modification time afterwards.
#[derive(PartialEq, Eq, Hash)]
enum Trace {
    #[cfg(unix)]
    Inode(u64, u64),
    Version(u64, SystemTime),
}

fn traces(meta: &fs::Metadata) -> impl Iterator<Item = Trace> {
    let version = meta.modified().ok();
    let version = version.map(|modified| Trace::Version(meta.len(), modified));
    #[cfg(unix)]
    let inode = {
        use std::os::unix::fs::MetadataExt;
        Some(Trace::Inode(meta.dev(), meta.ino()))
    };
    #[cfg(not(unix))]
    let inode = None;
    version.into_iter().chain(inode)
}

struct Target {
    path: PathBuf,
    /// Whether the policy decided to replace the file that is there.
    replaces: bool,
}

impl Target {
    fn free(path: PathBuf) -> Self {
        Self {
            path,
            replaces: false,
        }
    }
}

struct Job<'a> {
    options: &'a CopyOptions,
    on_progress: &'a mut dyn FnMut(Progress),
    on_entry: Option<OnEntry<'a>>,
    disk: &'a Disk,
    syncs_each_file: bool,
    /// Each file system that is written to, by device, as a folder opened before.
    file_systems: Vec<(u64, fs::File)>,
    done: u64,
    total: u64,
    created: Vec<PathBuf>,
    /// The files and links that this job put in the target.
    written: HashSet<Trace>,
    /// The folders in the target that this job created or merged into.
    folders: Vec<PathBuf>,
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

    fn note_copied(&mut self, src: &Path, meta: &fs::Metadata) {
        if let Some(on_entry) = &mut self.on_entry {
            on_entry(src, meta);
        }
    }

    /// Prepares [`Job::sync`] for what goes into the existing folder `dir`. Syncing a file system
    /// once takes a fraction of the time that syncing each file does.
    fn will_write_in(&mut self, dir: &Path) {
        if self.on_entry.is_none() || self.syncs_each_file {
            return;
        }
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::MetadataExt;

            let opened = fs::File::open(dir).and_then(|dir| Ok((dir.metadata()?.dev(), dir)));
            if let Ok((device, dir)) = opened {
                if self.file_systems.iter().all(|(known, _)| *known != device) {
                    self.file_systems.push((device, dir));
                }
                return;
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = dir;
        self.syncs_each_file = true;
    }

    fn sync(&self) -> io::Result<()> {
        let mut folders = self.file_systems.iter();
        folders.try_for_each(|(_, folder)| (self.disk.sync_file_system)(folder))
    }

    fn is_written(&self, path: &Path, meta: &fs::Metadata) -> bool {
        if meta.is_dir() {
            let mut folders = self.folders.iter();
            return folders.any(|folder| path_below(folder, path).is_some());
        }
        traces(meta).any(|trace| self.written.contains(&trace))
    }

    fn note_written(&mut self, path: &Path) {
        // It never replaces anything, so it does not have to know.
        if self.options.policy == ConflictPolicy::KeepBoth {
            return;
        }
        // Others may have taken it away already, which is no reason to undo the job.
        if let Ok(meta) = fs::symlink_metadata(path) {
            self.written.extend(traces(&meta));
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
        let Some(target) = self.resolve_conflict(src, &meta, dst)? else {
            self.done += size_of(src)?;
            self.report();
            return Ok(true);
        };
        if meta.is_file() {
            return self.file(src, &target, &meta);
        }
        self.note_copied(src, &meta);

        let dst = target.path;
        if meta.is_dir() {
            if fs::symlink_metadata(&dst).is_err() {
                fs::create_dir(&dst)?;
                self.created.push(dst.clone());
            } else {
                self.will_write_in(&dst);
            }
            self.folders.push(dst.clone());
            for child in fs::read_dir(src)? {
                let child = child?;
                if !self.entry(&child.path(), &dst.join(child.file_name()))? {
                    return Ok(false);
                }
            }
            Ok(true)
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
    ) -> io::Result<Option<Target>> {
        let existing = match fs::symlink_metadata(dst) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Ok(Some(Target::free(dst.to_path_buf())))
            }
            Err(err) => return Err(err),
        };
        let mut policy = self.options.policy;
        if src_meta.is_dir() && existing.is_dir() && policy != ConflictPolicy::KeepBoth {
            return Ok(Some(Target::free(dst.to_path_buf())));
        }
        if policy != ConflictPolicy::KeepBoth && self.is_written(dst, &existing) {
            policy = ConflictPolicy::KeepBoth;
        }
        match policy {
            ConflictPolicy::Skip => Ok(None),
            ConflictPolicy::Replace => {
                // A finished file is renamed over the old one, which keeps the original on cancel.
                if src_meta.is_file() && !existing.is_dir() {
                    return Ok(Some(Target {
                        path: dst.to_path_buf(),
                        replaces: true,
                    }));
                }
                if existing.is_dir() {
                    refuse_replacing_holder(&src.into(), &dst.into())?;
                    fs::remove_dir_all(dst)?;
                } else {
                    remove_file_or_link(dst, existing.file_type())?;
                }
                Ok(Some(Target::free(dst.to_path_buf())))
            }
            ConflictPolicy::KeepBoth => Ok(Some(Target::free(unique_name(dst)))),
        }
    }

    /// Returns `Ok(false)` when cancelled.
    fn file(&mut self, src: &Path, target: &Target, meta: &fs::Metadata) -> io::Result<bool> {
        let mut reader = fs::File::open(src)?;
        let (partial, mut writer) = create_partial_file(&target.path)?;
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
        if self.syncs_each_file {
            (self.disk.sync)(&writer)?;
        }
        (self.disk.close)(writer)?;
        let Some(dst) = self.put_in_place(&partial, target)? else {
            fs::remove_file(&partial)?;
            self.created.pop();
            return Ok(true);
        };
        self.created.pop();
        if !target.replaces {
            self.created.push(dst.clone());
        }
        self.note_written(&dst);
        self.note_copied(src, meta);
        Ok(true)
    }

    /// Gives the finished `partial` its name and returns it, or `None` when it is skipped.
    fn put_in_place(&self, partial: &Path, target: &Target) -> io::Result<Option<PathBuf>> {
        let mut dst = target.path.clone();
        if target.replaces {
            fs::rename(partial, &dst)?;
            return Ok(Some(dst));
        }
        loop {
            let err = match rename_noreplace(partial, &dst) {
                Ok(()) => return Ok(Some(dst)),
                Err(err) => err,
            };
            if err.kind() != io::ErrorKind::AlreadyExists {
                return Err(err);
            }
            if self.options.policy == ConflictPolicy::Skip {
                return Ok(None);
            }
            let free = unique_name(&target.path);
            if free == dst {
                return Err(err);
            }
            dst = free;
        }
    }

    #[cfg(unix)]
    fn symlink(&mut self, src: &Path, dst: &Path) -> io::Result<()> {
        std::os::unix::fs::symlink(fs::read_link(src)?, dst)?;
        self.created.push(dst.to_path_buf());
        self.note_written(dst);
        Ok(())
    }
}
