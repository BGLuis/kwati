use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use crate::arrivals::{Arrivals, Found, Identity, Target};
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

/// What a copy or a move of an entry did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transferred {
    pub outcome: CopyOutcome,
    /// Where the entry is now, unless it was skipped, merged into a folder that was there, or took
    /// the place of what had its name. Not always its name in the folder that it went to, which
    /// others may have taken.
    pub created: Option<PathBuf>,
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
    copy_entry_tracked(src, dest_dir, options, on_progress).map(|copied| copied.outcome)
}

/// [`copy_entry`] for a caller that needs to know where the copy is.
pub fn copy_entry_tracked(
    src: &Path,
    dest_dir: &Path,
    options: &CopyOptions,
    on_progress: &mut dyn FnMut(Progress),
) -> io::Result<Transferred> {
    copy_entry_with(src, dest_dir, options, on_progress, None)
}

pub(crate) type OnEntry<'a> = &'a mut dyn FnMut(&Path, &fs::Metadata);

/// The last steps of writing, where a full disk, a quota or a lost network mount may first show.
#[derive(Clone, Copy)]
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
        sync_file_system,
    };
}

/// Dropping the file would ignore the error.
#[cfg(unix)]
pub(crate) fn close(file: fs::File) -> io::Result<()> {
    use std::os::unix::io::IntoRawFd;

    match unsafe { libc::close(file.into_raw_fd()) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

#[cfg(not(unix))]
pub(crate) fn close(_file: fs::File) -> io::Result<()> {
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

    loop {
        if unsafe { libc::fsync(file.as_raw_fd()) } == 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

/// Some file systems cannot sync a file, and a move to them must still work.
fn unless_unsupported(synced: io::Result<()>) -> io::Result<()> {
    #[cfg(unix)]
    let codes = [libc::EINVAL, libc::ENOSYS, libc::ENOTSUP, libc::EOPNOTSUPP];
    // ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED, ERROR_INVALID_PARAMETER and
    // ERROR_CALL_NOT_IMPLEMENTED.
    #[cfg(not(unix))]
    let codes = [1, 50, 87, 120];
    match synced {
        Err(err) if err.raw_os_error().is_some_and(|code| codes.contains(&code)) => Ok(()),
        synced => synced,
    }
}

/// Fails too when something could not be written since `file` was opened. That may be any error, so
/// only a system without the call passes for one that cannot sync.
#[cfg(target_os = "linux")]
fn sync_file_system(file: &fs::File) -> io::Result<()> {
    use std::os::unix::io::AsRawFd;

    if unsafe { libc::syncfs(file.as_raw_fd()) } == 0 {
        return Ok(());
    }
    match io::Error::last_os_error() {
        err if err.raw_os_error() == Some(libc::ENOSYS) => Ok(()),
        err => Err(err),
    }
}

#[cfg(not(target_os = "linux"))]
fn sync_file_system(_file: &fs::File) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

/// Gets what one or more jobs write onto the disk before the sources are removed. Syncing a file
/// system once takes a fraction of the time that syncing each file does.
pub(crate) struct Syncs {
    disk: Disk,
    each_file: bool,
    /// Whether [`Syncs::finish`] waits for the last of several jobs.
    pub(crate) is_shared: bool,
    /// Each file system that is written to, by device, as a folder opened before.
    file_systems: Vec<(u64, fs::File)>,
    /// The folders that files which were synced one by one went to, for the names of those.
    folders: HashSet<PathBuf>,
}

impl Syncs {
    pub(crate) fn new(disk: Disk, is_shared: bool) -> Self {
        Self {
            disk,
            each_file: false,
            is_shared,
            file_systems: Vec::new(),
            folders: HashSet::new(),
        }
    }

    /// Begins a job that writes in `dir`, of one file or more. A file alone does not have to wait
    /// for what others write.
    pub(crate) fn start_job(&mut self, dir: &Path, is_file: bool) {
        if !self.is_shared {
            self.each_file = is_file;
        }
        self.will_write_in(dir);
    }

    pub(crate) fn finish_job(&self) -> io::Result<()> {
        if self.is_shared {
            return Ok(());
        }
        self.finish()
    }

    /// Prepares [`Syncs::finish`] for what goes into the folder `dir`.
    pub(crate) fn will_write_in(&mut self, dir: &Path) {
        #[cfg(target_os = "linux")]
        if !self.each_file {
            use std::os::unix::fs::MetadataExt;

            let opened = fs::File::open(dir).and_then(|dir| Ok((dir.metadata()?.dev(), dir)));
            if let Ok((device, dir)) = opened {
                if self.file_systems.iter().all(|(known, _)| *known != device) {
                    self.file_systems.push((device, dir));
                }
                return;
            }
        }
        self.each_file = true;
        self.folders.insert(dir.to_path_buf());
    }

    /// Syncs a finished file, if [`Syncs::finish`] would not.
    pub(crate) fn file(&self, file: &fs::File) -> io::Result<()> {
        if self.each_file {
            (self.disk.sync)(file)?;
        }
        Ok(())
    }

    /// [`Syncs::file`] for one that is closed already.
    pub(crate) fn closed_file(&self, path: &Path) -> io::Result<()> {
        if self.each_file {
            // Windows syncs only what was opened to write.
            self.file(&fs::File::options().write(true).open(path)?)?;
        }
        Ok(())
    }

    pub(crate) fn finish(&self) -> io::Result<()> {
        for (_, folder) in &self.file_systems {
            (self.disk.sync_file_system)(folder)?;
        }
        // Windows does not open folders this way, nor does a system open those it cannot read.
        let folders = self.folders.iter().map(fs::File::open);
        folders.flatten().try_for_each(|dir| (self.disk.sync)(&dir))
    }
}

/// [`copy_entry`] for a caller that removes the source afterwards when it gives `moving`. The first
/// gets each entry of the source that is copied, with the metadata from just before; those skipped
/// or not seen are left out. The copy is then on the disk once the second finishes, though on Windows
/// the new names may not be.
pub(crate) fn copy_entry_with(
    src: &Path,
    dest_dir: &Path,
    options: &CopyOptions,
    on_progress: &mut dyn FnMut(Progress),
    moving: Option<(OnEntry, &mut Syncs)>,
) -> io::Result<Transferred> {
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
    let (on_entry, mut syncs) = moving.unzip();
    if let Some(syncs) = &mut syncs {
        syncs.start_job(dest_dir, fs::symlink_metadata(src)?.is_file());
    }
    let existed = fs::symlink_metadata(&target).is_ok();
    let mut job = Job {
        options,
        on_progress,
        disk: syncs.as_ref().map_or(Disk::REAL, |syncs| syncs.disk),
        syncs,
        on_entry: on_entry.map(|on_entry| on_entry as _),
        done: 0,
        total: size_of(src)?,
        created: Vec::new(),
        arrivals: Arrivals::new(),
        buf: Vec::new(),
    };
    job.report();
    let copied = job
        .entry(src, &target, Arrivals::RECEIVER)
        .and_then(|completed| {
            if completed {
                job.syncs
                    .as_ref()
                    .map_or(Ok(()), |syncs| syncs.finish_job())?;
            }
            Ok(completed)
        });
    match copied {
        Ok(true) => {
            // Inside a folder that was merged into, the first may be any.
            let created =
                job.created.into_iter().next().filter(|path| {
                    path.parent() == Some(dest_dir) && !(existed && *path == target)
                });
            Ok(Transferred {
                outcome: CopyOutcome::Completed,
                created,
            })
        }
        Ok(false) => {
            job.rollback();
            Ok(Transferred {
                outcome: CopyOutcome::Cancelled,
                created: None,
            })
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

/// Names for the file that gets the name `file_name` once it is complete. The first may be left from
/// a copy that was interrupted, or belong to one that runs now.
pub(crate) fn partial_names(file_name: &OsStr) -> impl Iterator<Item = OsString> + '_ {
    static NEXT_ID: AtomicU64 = AtomicU64::new(1);

    (0..=64).map(move |attempt| {
        let mut name = OsString::from(".");
        name.push(file_name);
        if attempt > 0 {
            let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            name.push(format!(".{}-{id}", std::process::id()));
        }
        name.push(".kwati-partial");
        name
    })
}

fn create_partial_file(dst: &Path) -> io::Result<(PathBuf, fs::File)> {
    let mut taken = io::Error::from(io::ErrorKind::AlreadyExists);
    for name in partial_names(dst.file_name().unwrap_or_default()) {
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
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => taken = err,
            Err(err) => return Err(err),
        }
    }
    Err(taken)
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
    on_entry: Option<OnEntry<'a>>,
    disk: Disk,
    syncs: Option<&'a mut Syncs>,
    done: u64,
    total: u64,
    created: Vec<PathBuf>,
    /// Stays empty under `KeepBoth`, which never replaces anything.
    arrivals: Arrivals,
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

    fn will_write_in(&mut self, dir: &Path) {
        if let Some(syncs) = &mut self.syncs {
            syncs.will_write_in(dir);
        }
    }

    /// Gives the index in `arrivals` of the existing folder `path`, which the job is about to fill.
    fn enter_folder(&mut self, parent: usize, path: &Path, found: Found) -> usize {
        if self.options.policy == ConflictPolicy::KeepBoth {
            return Arrivals::RECEIVER;
        }
        let name = path.file_name().unwrap_or_default();
        let entry = Identity::of_entry(path);
        if let Some(known) = self.arrivals.known_folder(parent, name, entry) {
            return known;
        }
        let names = if found == Found::Folder {
            let entries = fs::read_dir(path).into_iter().flatten().flatten();
            entries.map(|entry| entry.file_name()).collect()
        } else {
            Vec::new()
        };
        self.arrivals.add_folder(parent, name, entry, found, names)
    }

    fn note_written(&mut self, parent: usize, path: &Path, existed: bool) {
        if self.options.policy == ConflictPolicy::KeepBoth {
            return;
        }
        let name = path.file_name().unwrap_or_default();
        self.arrivals
            .note_written(parent, name, Identity::of_entry(path), existed);
    }

    /// Copies `src` to `dst`, in the folder that `parent` is the index of. Returns `Ok(false)` when
    /// cancelled.
    fn entry(&mut self, src: &Path, dst: &Path, parent: usize) -> io::Result<bool> {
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
        let Some(target) = self.resolve_conflict(src, &meta, dst, parent)? else {
            self.done += size_of(src)?;
            self.report();
            return Ok(true);
        };
        if meta.is_file() {
            return self.file(src, &target, &meta, parent);
        }
        self.note_copied(src, &meta);

        let dst = target.path;
        if meta.is_dir() {
            if fs::symlink_metadata(&dst).is_err() {
                fs::create_dir(&dst)?;
                self.created.push(dst.clone());
            }
            self.will_write_in(&dst);
            let folder = self.enter_folder(parent, &dst, target.found);
            for child in fs::read_dir(src)? {
                let child = child?;
                if !self.entry(&child.path(), &dst.join(child.file_name()), folder)? {
                    return Ok(false);
                }
            }
            Ok(true)
        } else {
            #[cfg(unix)]
            self.symlink(src, &dst, parent, target.found.existed())?;
            Ok(true)
        }
    }

    /// `None` means skip. Folders merge into an existing folder unless the policy is KeepBoth.
    fn resolve_conflict(
        &mut self,
        src: &Path,
        src_meta: &fs::Metadata,
        dst: &Path,
        parent: usize,
    ) -> io::Result<Option<Target<PathBuf>>> {
        let existing = match fs::symlink_metadata(dst) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Ok(Some(Target::at(dst.to_path_buf())))
            }
            Err(err) => return Err(err),
        };
        let found = |found| {
            Some(Target {
                found,
                ..Target::at(dst.to_path_buf())
            })
        };
        let name = dst.file_name().unwrap_or_default();
        let mut policy = self.options.policy;
        if src_meta.is_dir() && existing.is_dir() && policy != ConflictPolicy::KeepBoth {
            return Ok(found(Found::Folder));
        }
        let entry = Identity::of(&existing);
        let is_written = if existing.is_dir() {
            self.arrivals.may_have_folder(parent, name, entry)
        } else {
            self.arrivals.has_written(parent, name, entry)
        };
        if is_written {
            policy = ConflictPolicy::KeepBoth;
        }
        match policy {
            ConflictPolicy::Skip => Ok(None),
            ConflictPolicy::Replace => {
                // A finished file is renamed over the old one, which keeps the original on cancel.
                if src_meta.is_file() && !existing.is_dir() {
                    return Ok(found(Found::File));
                }
                if existing.is_dir() {
                    refuse_replacing_holder(&src.into(), &dst.into())?;
                    fs::remove_dir_all(dst)?;
                } else {
                    remove_file_or_link(dst, existing.file_type())?;
                }
                Ok(found(Found::Removed))
            }
            ConflictPolicy::KeepBoth => Ok(Some(Target {
                path: unique_name(dst),
                ..Target::at(dst.to_path_buf())
            })),
        }
    }

    /// Returns `Ok(false)` when cancelled.
    fn file(
        &mut self,
        src: &Path,
        target: &Target<PathBuf>,
        meta: &fs::Metadata,
        parent: usize,
    ) -> io::Result<bool> {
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
        if let Some(syncs) = &self.syncs {
            syncs.file(&writer)?;
        }
        (self.disk.close)(writer)?;
        let Some(dst) = self.put_in_place(&partial, target)? else {
            fs::remove_file(&partial)?;
            self.created.pop();
            return Ok(true);
        };
        self.created.pop();
        if target.found != Found::File {
            self.created.push(dst.clone());
        }
        self.note_written(parent, &dst, target.found.existed());
        self.note_copied(src, meta);
        Ok(true)
    }

    /// Gives the finished `partial` its name and returns it, or `None` when it is skipped.
    fn put_in_place(
        &self,
        partial: &Path,
        target: &Target<PathBuf>,
    ) -> io::Result<Option<PathBuf>> {
        let mut dst = target.path.clone();
        if target.found == Found::File {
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
            if self.options.policy == ConflictPolicy::Skip && dst == target.wanted {
                return Ok(None);
            }
            let free = unique_name(&target.wanted);
            if free == dst {
                return Err(err);
            }
            dst = free;
        }
    }

    #[cfg(unix)]
    fn symlink(&mut self, src: &Path, dst: &Path, parent: usize, existed: bool) -> io::Result<()> {
        std::os::unix::fs::symlink(fs::read_link(src)?, dst)?;
        self.created.push(dst.to_path_buf());
        self.note_written(parent, dst, existed);
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn only_a_file_system_that_cannot_sync_is_excused() {
        let excused = |code| unless_unsupported(Err(io::Error::from_raw_os_error(code))).is_ok();

        for code in [libc::EINVAL, libc::ENOSYS, libc::ENOTSUP, libc::EOPNOTSUPP] {
            assert!(excused(code), "{code}");
        }
        for code in [
            libc::EIO,
            libc::ENOSPC,
            libc::EDQUOT,
            libc::EROFS,
            libc::ESTALE,
        ] {
            assert!(!excused(code), "{code}");
        }
    }
}
