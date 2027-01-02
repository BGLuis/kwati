use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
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
        sync_file_system,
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

/// [`copy_entry`] for a caller that removes the source afterwards when it gives `on_entry`. That
/// gets each entry of the source that is copied, with the metadata from just before; those skipped
/// or not seen are left out. The copy is then on the disk when this returns, though on Windows the
/// new names may not be.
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
        folders_to_sync: Vec::new(),
        done: 0,
        total: size_of(src)?,
        created: Vec::new(),
        folders: vec![Folder::default()],
        #[cfg(unix)]
        folder_inodes: HashMap::new(),
        buf: Vec::new(),
    };
    job.report();
    job.will_write_in(dest_dir);
    let copied = job.entry(src, &target, 0).and_then(|completed| {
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

/// What tells that an entry is one that the job wrote, whatever name leads to it. Any is enough: some
/// file systems (FAT, FUSE) give an entry another inode later or under another spelling, some
/// servers change the modification time afterwards, and names have more forms than letter case.
#[derive(PartialEq, Eq, Hash)]
enum Trace {
    Name(String),
    #[cfg(unix)]
    Inode(u64, u64),
    Version(u64, SystemTime),
}

fn traces(name: &OsStr, meta: Option<&fs::Metadata>) -> impl Iterator<Item = Trace> {
    let version = meta.and_then(|meta| Some(Trace::Version(meta.len(), meta.modified().ok()?)));
    #[cfg(unix)]
    let inode = meta.map(|meta| {
        let (device, inode) = inode_of(meta);
        Trace::Inode(device, inode)
    });
    #[cfg(not(unix))]
    let inode = None;
    let name = Trace::Name(without_case(name));
    [Some(name), inode, version].into_iter().flatten()
}

fn without_case(name: &OsStr) -> String {
    name.to_string_lossy().to_lowercase()
}

#[cfg(unix)]
fn inode_of(meta: &fs::Metadata) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;

    (meta.dev(), meta.ino())
}

/// A folder in the target, to tell what the job wrote there from what others did.
#[derive(Default)]
struct Folder {
    /// The names it listed before the job wrote there, by the name in lower case, less those whose
    /// entry the job took the place of. Two names that it listed are never one entry.
    listed: HashMap<String, Vec<OsString>>,
    /// The files and links that the job put there.
    written: HashSet<Trace>,
    /// Those of `written` that took the place of an entry that is still in `listed`, under a name
    /// that differs in more than letter case.
    written_to_listed: HashSet<Trace>,
    /// The folders in it that the job created or merged into, as indexes of [`Job::folders`].
    folders: HashMap<String, usize>,
    /// Those of `folders` that are still in `listed` in the same way.
    listed_folders: HashMap<String, usize>,
}

impl Folder {
    fn of(path: &Path) -> Self {
        let mut folder = Self::default();
        for entry in fs::read_dir(path).into_iter().flatten().flatten() {
            let name = entry.file_name();
            let alike = folder.listed.entry(without_case(&name)).or_default();
            alike.push(name);
        }
        folder
    }

    fn lists(&self, name: &OsStr) -> bool {
        let alike = self.listed.get(&without_case(name));
        alike.is_some_and(|alike| alike.iter().any(|listed| listed == name))
    }

    /// Notes that the job takes the place of what `name` led to, if that `existed`. Returns whether
    /// it is still listed, under a name that differs in more than letter case.
    fn take(&mut self, name: &OsStr, existed: bool) -> bool {
        match self.listed.get_mut(&without_case(name)) {
            Some(alike) if alike.iter().any(|listed| listed == name) => {
                alike.retain(|listed| listed != name);
                false
            }
            _ if !existed => false,
            Some(alike) if !alike.is_empty() => {
                alike.clear();
                false
            }
            _ => true,
        }
    }

    fn has_written(&self, name: &OsStr, meta: &fs::Metadata) -> bool {
        let mut traces = traces(name, Some(meta));
        if self.lists(name) {
            // Someone else may have deleted the listed entry since, and only the inode tells that.
            return traces.any(|trace| {
                let is_inode = !matches!(trace, Trace::Name(_) | Trace::Version(..));
                self.written_to_listed.contains(&trace) || is_inode && self.written.contains(&trace)
            });
        }
        // Times may be coarse or missing, so they do not count when the name leads to an old entry.
        let alike = self.listed.get(&without_case(name));
        let is_old = alike.is_some_and(|alike| !alike.is_empty());
        traces.any(|trace| {
            let counts = !is_old || !matches!(trace, Trace::Version(..));
            self.written_to_listed.contains(&trace) || counts && self.written.contains(&trace)
        })
    }

    fn note_written(&mut self, name: &OsStr, meta: Option<&fs::Metadata>, existed: bool) {
        self.written.extend(traces(name, meta));
        if self.take(name, existed) {
            self.written_to_listed.extend(traces(name, meta));
        }
    }

    fn folder(&self, name: &OsStr) -> Option<usize> {
        let candidates = if self.lists(name) {
            &self.listed_folders
        } else {
            &self.folders
        };
        candidates.get(&without_case(name)).copied()
    }

    fn note_folder(&mut self, name: &OsStr, index: usize, existed: bool) {
        self.folders.insert(without_case(name), index);
        if self.take(name, existed) {
            self.listed_folders.insert(without_case(name), index);
        }
    }
}

struct Target {
    path: PathBuf,
    /// The path that `path` is a free name for, or `path` itself.
    wanted: PathBuf,
    /// Whether something was there, which the job merges into or takes the place of.
    existed: bool,
    /// Whether the policy decided to replace the file that is there.
    replaces: bool,
}

impl Target {
    fn at(wanted: &Path) -> Self {
        Self {
            path: wanted.to_path_buf(),
            wanted: wanted.to_path_buf(),
            existed: false,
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
    /// The folders that files which were synced one by one went to, for the names of those.
    folders_to_sync: Vec<PathBuf>,
    done: u64,
    total: u64,
    created: Vec<PathBuf>,
    /// The folder that receives the entry, then those that the job created or merged into. Empty
    /// but for the first under `KeepBoth`, which never replaces anything.
    folders: Vec<Folder>,
    /// `folders` by device and inode.
    #[cfg(unix)]
    folder_inodes: HashMap<(u64, u64), usize>,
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

    /// Prepares [`Job::sync`] for what goes into the folder `dir`. Syncing a file system once takes
    /// a fraction of the time that syncing each file does.
    fn will_write_in(&mut self, dir: &Path) {
        if self.on_entry.is_none() {
            return;
        }
        #[cfg(target_os = "linux")]
        if !self.syncs_each_file {
            use std::os::unix::fs::MetadataExt;

            let opened = fs::File::open(dir).and_then(|dir| Ok((dir.metadata()?.dev(), dir)));
            if let Ok((device, dir)) = opened {
                if self.file_systems.iter().all(|(known, _)| *known != device) {
                    self.file_systems.push((device, dir));
                }
                return;
            }
        }
        self.syncs_each_file = true;
        self.folders_to_sync.push(dir.to_path_buf());
    }

    fn sync(&self) -> io::Result<()> {
        for (_, folder) in &self.file_systems {
            (self.disk.sync_file_system)(folder)?;
        }
        // Windows does not open folders this way, nor does a system open those it cannot read.
        let folders = self.folders_to_sync.iter().map(fs::File::open);
        folders.flatten().try_for_each(|dir| (self.disk.sync)(&dir))
    }

    /// The folder `name` in `parent`, if the job created it or merged into it, under any spelling.
    fn known_folder(&self, parent: usize, name: &OsStr, meta: &fs::Metadata) -> Option<usize> {
        #[cfg(unix)]
        if let Some(known) = self.folder_inodes.get(&inode_of(meta)) {
            return Some(*known);
        }
        #[cfg(not(unix))]
        let _ = meta;
        self.folders[parent].folder(name)
    }

    /// Gives the index in `folders` of the existing folder `path`, which the job is about to fill.
    fn enter_folder(&mut self, parent: usize, path: &Path, existed: bool) -> usize {
        if self.options.policy == ConflictPolicy::KeepBoth {
            return 0;
        }
        let index = self.folders.len();
        let name = path.file_name().unwrap_or_default();
        let Ok(meta) = fs::symlink_metadata(path) else {
            self.folders.push(Folder::default());
            return index;
        };
        if let Some(known) = self.known_folder(parent, name, &meta) {
            return known;
        }
        self.folders.push(if existed {
            Folder::of(path)
        } else {
            Folder::default()
        });
        #[cfg(unix)]
        self.folder_inodes.insert(inode_of(&meta), index);
        self.folders[parent].note_folder(name, index, existed);
        index
    }

    fn note_written(&mut self, parent: usize, path: &Path, existed: bool) {
        if self.options.policy == ConflictPolicy::KeepBoth {
            return;
        }
        // Others may have taken it away already, which is no reason to undo the job.
        let meta = fs::symlink_metadata(path).ok();
        let name = path.file_name().unwrap_or_default();
        self.folders[parent].note_written(name, meta.as_ref(), existed);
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
            let folder = self.enter_folder(parent, &dst, target.existed);
            for child in fs::read_dir(src)? {
                let child = child?;
                if !self.entry(&child.path(), &dst.join(child.file_name()), folder)? {
                    return Ok(false);
                }
            }
            Ok(true)
        } else {
            #[cfg(unix)]
            self.symlink(src, &dst, parent, target.existed)?;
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
    ) -> io::Result<Option<Target>> {
        let existing = match fs::symlink_metadata(dst) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Some(Target::at(dst))),
            Err(err) => return Err(err),
        };
        let existed = Target {
            existed: true,
            ..Target::at(dst)
        };
        let name = dst.file_name().unwrap_or_default();
        let mut policy = self.options.policy;
        if src_meta.is_dir() && existing.is_dir() && policy != ConflictPolicy::KeepBoth {
            return Ok(Some(existed));
        }
        let is_written = if existing.is_dir() {
            self.known_folder(parent, name, &existing).is_some()
        } else {
            self.folders[parent].has_written(name, &existing)
        };
        if is_written {
            policy = ConflictPolicy::KeepBoth;
        }
        match policy {
            ConflictPolicy::Skip => Ok(None),
            ConflictPolicy::Replace => {
                // A finished file is renamed over the old one, which keeps the original on cancel.
                if src_meta.is_file() && !existing.is_dir() {
                    return Ok(Some(Target {
                        replaces: true,
                        ..existed
                    }));
                }
                if existing.is_dir() {
                    refuse_replacing_holder(&src.into(), &dst.into())?;
                    fs::remove_dir_all(dst)?;
                } else {
                    remove_file_or_link(dst, existing.file_type())?;
                }
                Ok(Some(existed))
            }
            ConflictPolicy::KeepBoth => Ok(Some(Target {
                path: unique_name(dst),
                ..Target::at(dst)
            })),
        }
    }

    /// Returns `Ok(false)` when cancelled.
    fn file(
        &mut self,
        src: &Path,
        target: &Target,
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
        self.note_written(parent, &dst, target.existed);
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

#[cfg(test)]
mod tests {
    use super::*;

    fn test_dir(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("kwati_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir(&path).unwrap();
        path
    }

    fn create(path: &Path, content: &str, modified: SystemTime) -> fs::Metadata {
        fs::write(path, content).unwrap();
        let file = fs::File::options().write(true).open(path).unwrap();
        file.set_modified(modified).unwrap();
        fs::symlink_metadata(path).unwrap()
    }

    #[cfg(unix)]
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

    /// Each file shares one thing with the one that was written, which is all that some file
    /// systems leave to go by.
    #[test]
    fn a_written_file_is_known_by_name_inode_or_version() {
        let dir = test_dir("known_by");
        let time = |seconds| SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(seconds);
        let written = create(&dir.join("written"), "content", time(1_000));
        let other = create(&dir.join("other"), "other content", time(2_000));
        let same_version = create(&dir.join("version"), "CONTENT", time(1_000));
        #[cfg(unix)]
        let same_inode = create(&dir.join("written"), "longer content", time(3_000));
        fs::remove_dir_all(&dir).unwrap();
        let mut folder = Folder::default();
        folder.note_written("Name".as_ref(), Some(&written), false);

        assert!(folder.has_written("nAME".as_ref(), &other));
        assert!(folder.has_written("free".as_ref(), &same_version));
        #[cfg(unix)]
        assert!(folder.has_written("free".as_ref(), &same_inode));
        assert!(!folder.has_written("free".as_ref(), &other));
    }

    #[test]
    fn a_listed_name_is_written_only_by_itself_or_under_an_unlisted_one() {
        let dir = test_dir("listed_names");
        // They all have one length and time, as on a file system without times.
        let create = |name| create(&dir.join(name), "", SystemTime::UNIX_EPOCH);
        let [old, ..] = ["a", "b", "c"].map(create);
        let mut folder = Folder::of(&dir);
        let new = create("new");
        fs::remove_dir_all(&dir).unwrap();

        folder.note_written("new".as_ref(), Some(&new), false);
        folder.note_written("a".as_ref(), Some(&new), true);
        assert!(folder.has_written("a".as_ref(), &old));
        assert!(!folder.has_written("b".as_ref(), &old));
        assert!(!folder.has_written("B".as_ref(), &old));

        folder.note_written("C".as_ref(), Some(&new), true);
        assert!(folder.has_written("c".as_ref(), &old));
        assert!(!folder.has_written("b".as_ref(), &old));

        folder.note_written("another form of b".as_ref(), Some(&new), true);
        assert!(folder.has_written("b".as_ref(), &old));
        assert!(folder.has_written("B".as_ref(), &old));
    }

    #[cfg(unix)]
    #[test]
    fn a_listed_name_whose_entry_was_deleted_may_lead_to_a_written_file() {
        let dir = test_dir("deleted_entry");
        let old = create(&dir.join("a"), "", SystemTime::UNIX_EPOCH);
        let mut folder = Folder::of(&dir);
        let new = create(&dir.join("new"), "", SystemTime::UNIX_EPOCH);
        fs::remove_dir_all(&dir).unwrap();

        folder.note_written("A".as_ref(), Some(&new), false);
        assert!(folder.has_written("a".as_ref(), &new));
        assert!(!folder.has_written("a".as_ref(), &old));
    }

    #[test]
    fn a_folder_is_known_by_a_name_that_differs_in_case_unless_both_are_listed() {
        let dir = test_dir("listed_folders");
        fs::create_dir(dir.join("a")).unwrap();
        let mut folder = Folder::of(&dir);
        fs::remove_dir_all(&dir).unwrap();

        folder.note_folder("A".as_ref(), 1, false);
        assert_eq!(folder.folder("a".as_ref()), None);

        folder.note_folder("A".as_ref(), 1, true);
        assert_eq!(folder.folder("a".as_ref()), Some(1));
    }
}
