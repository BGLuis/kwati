use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::sync::atomic::Ordering;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::arrivals::{Arrivals, Identity};
use crate::folder_ids::FolderIds;
use crate::same_dir::{
    comparable, is_already_in, moved_onto_itself, path_below, refuse_into_itself,
    refuse_merging_into_source, refuse_replacing_holder, remote_path_below, replaces_holder,
    FILES_PER_CHECK,
};
use crate::{
    Backend, BackendError, Confirmed, ConflictPolicy, CopyOptions, CopyOutcome, EntryKind,
    EntryMeta, ListOptions, Listing, Location, Progress,
};

/// Copies `from` (file or folder) on `src` into `dest_dir` on `dst` under its own name,
/// streaming through [`Backend::open_read`] and [`Backend::open_write`].
///
/// `options` and `on_progress` behave as in [`crate::copy_entry`]: files go to a hidden
/// `.name.kwati-partial` sibling renamed into place when complete, and a cancel or error removes
/// what the job created. A folder that appears in the source meanwhile is not copied. Symlinks are
/// not copied between backends; they count as 0 bytes.
pub fn copy_between(
    src: &dyn Backend,
    from: &Location,
    dst: &dyn Backend,
    dest_dir: &Location,
    options: &CopyOptions,
    on_progress: &mut dyn FnMut(Progress),
) -> Result<CopyOutcome, BackendError> {
    let known = Known::new(src, from, dest_dir, false)?;
    run(src, from, dst, dest_dir, &known, options, on_progress).map(|(outcome, _)| outcome)
}

/// [`copy_between`], then removes the source once the copy completed. Entries skipped by
/// [`ConflictPolicy::Skip`] stay on `src`, as does what appeared there during the move, and so do
/// the folders that still hold them. A failed or cancelled copy leaves the source intact, and an
/// entry already in `dest_dir` is left alone. Fails, keeping the source, when what is in the target
/// turns out to be the source itself.
pub fn move_between(
    src: &dyn Backend,
    from: &Location,
    dst: &dyn Backend,
    dest_dir: &Location,
    options: &CopyOptions,
    on_progress: &mut dyn FnMut(Progress),
) -> Result<CopyOutcome, BackendError> {
    // Replacing the target with `from` and then removing `from` would delete the only copy.
    let known = Known::new(src, from, dest_dir, true)?;
    let is_in_dest = match from.parent() {
        _ if is_already_in(&known.real_from, &known.real_dest) => true,
        Some(parent) => known.ids.same_folder(&parent, dest_dir)?,
        None => false,
    };
    if is_in_dest {
        return Ok(CopyOutcome::Completed);
    }
    let (outcome, done) = run(src, from, dst, dest_dir, &known, options, on_progress)?;
    if outcome == CopyOutcome::Completed && done.moved.contains(from) {
        refuse_removing_written(src, from, dst, dest_dir, &done)?;
        let is_link = match (from.parent(), from.file_name()) {
            (Some(dir), Some(name)) if !done.folders.is_empty() => {
                !src.remove_links(&dir, &[name.to_owned()])?.is_empty()
            }
            _ => false,
        };
        if !is_link {
            remove_moved(src, from, &done.moved, &known.ids)?;
        }
    }
    Ok(outcome)
}

/// What tells where a transfer leads, however its paths are spelled.
struct Known<'a> {
    /// The source and the destination as [`comparable`] gives them.
    real_from: Location,
    real_dest: Location,
    ids: FolderIds<'a>,
    removes_source: bool,
}

impl<'a> Known<'a> {
    fn new(
        src: &'a dyn Backend,
        from: &Location,
        dest_dir: &Location,
        removes_source: bool,
    ) -> Result<Self, BackendError> {
        let (real_from, real_dest) = comparable(from, dest_dir, src)?;
        Ok(Self {
            real_from,
            real_dest,
            ids: FolderIds::new(src),
            removes_source,
        })
    }
}

fn run(
    src: &dyn Backend,
    from: &Location,
    dst: &dyn Backend,
    dest_dir: &Location,
    known: &Known,
    options: &CopyOptions,
    on_progress: &mut dyn FnMut(Progress),
) -> Result<(CopyOutcome, Done), BackendError> {
    let name = from.file_name().ok_or_else(|| {
        BackendError::from(io::Error::new(
            io::ErrorKind::InvalidInput,
            "source has no file name",
        ))
    })?;
    refuse_into_itself(&known.real_from, &known.real_dest)?;
    let target = dest_dir.join(name);
    let below = match (from, &target) {
        (Location::Local(from), Location::Local(target)) => path_below(from, target),
        _ => remote_path_below(&known.real_from, &known.real_dest.join(name), src)?,
    };
    let is_dir = |location: &Location| {
        // Symlinks are not copied between backends, so they replace nothing.
        Ok::<_, BackendError>(
            stat_if_exists(src, location)?
                .filter(|meta| meta.kind != EntryKind::Symlink)
                .map(|meta| meta.kind == EntryKind::Dir),
        )
    };
    // Between local folders `Job::resolve_conflict` refuses this, which needs no spelling.
    if options.policy == ConflictPolicy::Replace
        && matches!(from, Location::Remote { .. })
        && below
            .as_ref()
            .is_some_and(|below| !below.as_os_str().is_empty())
        && is_dir(from)? == Some(false)
        && is_dir(&target)? == Some(true)
    {
        return Err(replaces_holder().into());
    }
    refuse_merging_into_source(from, &target, below, options.policy, is_dir)?;
    let mut folders = Vec::new();
    let total = size_of(src, from, &mut folders)?;
    known.ids.refuse_writing_into_source(
        &folders,
        dest_dir,
        &target,
        options.policy,
        known.removes_source,
    )?;
    let mut job = Job {
        src,
        dst,
        options,
        on_progress,
        done: 0,
        total,
        ids: &known.ids,
        removes_source: known.removes_source,
        root: from,
        scanned: folders.iter().cloned().collect(),
        folders,
        created: Vec::new(),
        merged: HashMap::new(),
        moved: HashSet::new(),
        arrivals: Arrivals::new(),
        buf: Vec::new(),
    };
    job.report();
    match job.entry(from, &target, Arrivals::RECEIVER) {
        Ok(true) => {
            let done = Done {
                folders: job.folders,
                merged: job.merged,
                moved: job.moved,
            };
            Ok((CopyOutcome::Completed, done))
        }
        Ok(false) => {
            job.rollback();
            Ok((CopyOutcome::Cancelled, Done::default()))
        }
        Err(err) => {
            job.rollback();
            Err(err)
        }
    }
}

/// What [`run`] did with the source.
#[derive(Default)]
struct Done {
    /// The folder that was copied and those in it. Empty when it is a file.
    folders: Vec<Location>,
    /// The folders in the target that were there before, and whether something was put directly in
    /// them.
    merged: HashMap<Location, bool>,
    /// Every entry of the source but those that were skipped or not seen.
    moved: HashSet<Location>,
}

/// The last check before the source is removed, which trusts neither the paths nor the ids: an
/// empty file left in the folders that the move merged into must not show up in those that it is
/// about to remove from.
fn refuse_removing_written(
    src: &dyn Backend,
    from: &Location,
    dst: &dyn Backend,
    dest_dir: &Location,
    done: &Done,
) -> Result<(), BackendError> {
    if !matches!(
        (from, dest_dir),
        (Location::Remote { .. }, Location::Remote { .. })
    ) {
        return Ok(());
    }
    let mut merged: Vec<_> = done.merged.iter().map(|(dir, used)| (dir, *used)).collect();
    if merged.is_empty() {
        merged.push((dest_dir, true));
    }
    let parent = from.parent();
    let mut removed: Vec<_> = done.folders.iter().collect();
    if removed.is_empty() {
        removed.extend(&parent);
    }
    let since_epoch = SystemTime::now().duration_since(UNIX_EPOCH);
    let nanos = since_epoch.unwrap_or_default().as_nanos();
    // Some FTP servers leave the names that start with a dot out of their listings.
    let name = OsString::from(format!("kwati-move-{}-{nanos}.tmp", std::process::id()));
    let mut marks = Vec::new();
    let mut hidden = false;
    let check = || {
        for (folder, used) in merged {
            let mark = folder.join(&name);
            match dst.open_write(&mark).and_then(|mut file| Ok(file.flush()?)) {
                // Nothing was put here, so no moved file has its only copy here.
                Err(err) if !used && is_denied(&err) => {}
                made => {
                    marks.push(mark);
                    made?;
                }
            }
        }
        for mark in &marks {
            if stat_if_exists(dst, mark)?.is_none() {
                hidden = true;
                let message = "cannot tell whether the item was moved onto itself, so it was kept";
                return Err(io::Error::other(message).into());
            }
        }
        for folder in removed {
            if stat_if_exists(src, &folder.join(&name))?.is_some() {
                return Err(moved_onto_itself().into());
            }
        }
        Ok(())
    };
    let checked = check();
    marks.retain(|mark| {
        match dst.delete_permanently(mark, Confirmed::user_confirmed()) {
            Ok(()) => false,
            // Two of the folders may be the same one.
            Err(err) => hidden || !is_not_found(&err),
        }
    });
    let Some(mark) = marks.first() else {
        return checked;
    };
    let left = format!(
        "an empty file may be left at {} ({} in all)",
        mark.path().display(),
        marks.len()
    );
    match checked {
        Ok(()) => {
            log::warn!("{left}");
            Ok(())
        }
        Err(BackendError::Io(err)) => {
            Err(io::Error::new(err.kind(), format!("{err}; {left}")).into())
        }
        Err(err) => Err(err),
    }
}

/// Removes only what is in `moved`: a symlink that led nowhere before the move may now show what
/// has just arrived, and others may add to the source. `location` is no link to a folder unless the
/// server tells so.
fn remove_moved(
    src: &dyn Backend,
    location: &Location,
    moved: &HashSet<Location>,
    ids: &FolderIds,
) -> Result<(), BackendError> {
    if src.stat(location)?.kind != EntryKind::Dir {
        return src.delete_permanently(location, Confirmed::user_confirmed());
    }
    let folder = MovedFolder::survey(src, location, moved, ids)?;
    folder.remove(src, ids).map(drop)
}

/// A folder of the source, with what the move takes from it.
struct MovedFolder {
    location: Location,
    files: Vec<Location>,
    folders: Vec<MovedFolder>,
    goes: bool,
}

impl MovedFolder {
    /// Removes the links to folders on the way, before what they lead to is gone: a server may not
    /// list them after that.
    fn survey(
        src: &dyn Backend,
        location: &Location,
        moved: &HashSet<Location>,
        ids: &FolderIds,
    ) -> Result<Self, BackendError> {
        let entries = list_all(src, location)?;
        let folders: Vec<_> = entries
            .iter()
            .filter(|entry| entry.is_dir() && moved.contains(&location.join(entry.name())))
            .map(|entry| entry.name.clone())
            .collect();
        let links = match folders.as_slice() {
            [] => Vec::new(),
            folders => {
                refuse_replaced(src, location, ids)?;
                src.remove_links(location, folders)?
            }
        };
        let mut folder = Self {
            location: location.clone(),
            files: Vec::new(),
            folders: Vec::new(),
            goes: true,
        };
        for entry in entries.iter().filter(|entry| !links.contains(&entry.name)) {
            let child = location.join(entry.name());
            if !moved.contains(&child) {
                folder.goes = false;
            // A listing shows a symlink to a folder as a folder.
            } else if entry.is_dir() && src.stat(&child)?.kind == EntryKind::Dir {
                folder.folders.push(Self::survey(src, &child, moved, ids)?);
            } else {
                folder.files.push(child);
            }
        }
        Ok(folder)
    }

    /// Returns whether the folder itself was removed too.
    fn remove(&self, src: &dyn Backend, ids: &FolderIds) -> Result<bool, BackendError> {
        if !self.files.is_empty() || !self.folders.is_empty() {
            refuse_replaced(src, &self.location, ids)?;
        }
        for (n, file) in (1..).zip(&self.files) {
            src.delete_permanently(file, Confirmed::user_confirmed())?;
            if n % FILES_PER_CHECK == 0 {
                refuse_replaced(src, &self.location, ids)?;
            }
        }
        let mut emptied = self.goes;
        for folder in &self.folders {
            emptied &= folder.remove(src, ids)?;
        }
        if !emptied {
            return Ok(false);
        }
        match src.remove_dir(&self.location) {
            Ok(()) => Ok(true),
            // Not every server says why it refuses.
            Err(_) if list_all(src, &self.location).is_ok_and(|left| !left.is_empty()) => Ok(false),
            Err(err) => Err(err),
        }
    }
}

/// Fails when `folder`, which was copied, is another one now: someone may have put a link in its
/// place. Where the server gives no ids, a link further up is not noticed.
fn refuse_replaced(
    src: &dyn Backend,
    folder: &Location,
    ids: &FolderIds,
) -> Result<(), BackendError> {
    let is_same = match ids.is_unchanged(folder)? {
        Some(is_same) => is_same,
        None if src.stat(folder)?.kind != EntryKind::Dir => false,
        None => match (folder.parent(), folder.file_name()) {
            (Some(dir), Some(name)) => src.remove_links(&dir, &[name.to_owned()])?.is_empty(),
            _ => true,
        },
    };
    if is_same {
        return Ok(());
    }
    let path = folder.path().display();
    let message = format!("{path} was replaced during the move, so what is there was kept");
    Err(io::Error::other(message).into())
}

fn is_denied(err: &BackendError) -> bool {
    matches!(err, BackendError::Io(e) if e.kind() == io::ErrorKind::PermissionDenied)
}

fn is_not_found(err: &BackendError) -> bool {
    matches!(err, BackendError::Io(e) if e.kind() == io::ErrorKind::NotFound)
}

fn stat_if_exists(
    backend: &dyn Backend,
    location: &Location,
) -> Result<Option<EntryMeta>, BackendError> {
    match backend.stat(location) {
        Ok(meta) => Ok(Some(meta)),
        Err(err) if is_not_found(&err) => Ok(None),
        Err(err) => Err(err),
    }
}

/// What [`Backend::list`] gives may leave out the hidden entries, as the view does. A transfer that
/// does not see them loses them.
fn list_all(backend: &dyn Backend, location: &Location) -> Result<Listing, BackendError> {
    backend.list_with_options(location, &ListOptions::default().show_hidden(true))
}

/// Adds to `folders` those found on the way, each after the one that holds it. Fails where two
/// entries have one name, as Samba may give to names that Windows cannot hold: only one of them can
/// be read, and the other would be lost with its folder.
fn size_of(
    backend: &dyn Backend,
    location: &Location,
    folders: &mut Vec<Location>,
) -> Result<u64, BackendError> {
    let meta = backend.stat(location)?;
    match meta.kind {
        EntryKind::Dir => {
            folders.push(location.clone());
            let mut sum = 0;
            let mut names = HashSet::new();
            let listing = list_all(backend, location)?;
            for entry in listing.iter() {
                if !names.insert(entry.name()) {
                    return Err(listed_twice(&location.join(entry.name())));
                }
                sum += size_of(backend, &location.join(entry.name()), folders)?;
            }
            Ok(sum)
        }
        EntryKind::File => Ok(meta.len),
        EntryKind::Symlink => Ok(0),
    }
}

fn listed_twice(location: &Location) -> BackendError {
    let path = location.path().display();
    let message = format!("the server lists two entries as {path} and opens only one of them");
    io::Error::new(io::ErrorKind::InvalidData, message).into()
}

fn with_file_name(location: &Location, name: OsString) -> Location {
    match location {
        Location::Local(path) => Location::Local(path.with_file_name(name)),
        Location::Remote { profile_id, path } => Location::Remote {
            profile_id: profile_id.clone(),
            path: path.with_file_name(name),
        },
    }
}

fn partial_location(dst: &Location) -> Location {
    let mut name = OsString::from(".");
    name.push(dst.file_name().unwrap_or_default());
    name.push(".kwati-partial");
    with_file_name(dst, name)
}

fn unique_location(backend: &dyn Backend, dst: &Location) -> Result<Location, BackendError> {
    let path = dst.path();
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let ext = path.extension().map(|e| e.to_string_lossy());
    for n in 1.. {
        let name = match &ext {
            Some(ext) => format!("{stem} ({n}).{ext}"),
            None => format!("{stem} ({n})"),
        };
        let candidate = with_file_name(dst, name.into());
        if stat_if_exists(backend, &candidate)?.is_none() {
            return Ok(candidate);
        }
    }
    unreachable!("unbounded range")
}

/// `len` is that of a file on a server.
fn identity_of(location: &Location, len: Option<u64>) -> Identity {
    match location {
        Location::Local(path) => Identity::of_entry(path),
        Location::Remote { .. } => len.map(Identity::of_length).unwrap_or_default(),
    }
}

struct Job<'a> {
    src: &'a dyn Backend,
    dst: &'a dyn Backend,
    options: &'a CopyOptions,
    on_progress: &'a mut dyn FnMut(Progress),
    done: u64,
    total: u64,
    ids: &'a FolderIds<'a>,
    removes_source: bool,
    root: &'a Location,
    /// The folder `root` and those in it. Empty when it is a file.
    folders: Vec<Location>,
    /// `folders`, to look one up.
    scanned: HashSet<Location>,
    created: Vec<Location>,
    merged: HashMap<Location, bool>,
    moved: HashSet<Location>,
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
        // Everything listed was created by this job, so no user confirmation is involved.
        for location in self.created.iter().rev() {
            let _ = self
                .dst
                .delete_permanently(location, Confirmed::user_confirmed());
        }
    }

    fn put(&mut self, to: &Location) {
        if let Some(used) = to.parent().and_then(|dir| self.merged.get_mut(&dir)) {
            *used = true;
        }
    }

    /// Gives the index in `arrivals` of the folder `path`, which the job is about to fill.
    fn enter_folder(
        &mut self,
        parent: usize,
        path: &Location,
        existed: bool,
    ) -> Result<usize, BackendError> {
        if self.options.policy == ConflictPolicy::KeepBoth {
            return Ok(Arrivals::RECEIVER);
        }
        let name = path.file_name().unwrap_or_default();
        let entry = identity_of(path, None);
        if let Some(known) = self.arrivals.known_folder(parent, name, entry) {
            return Ok(known);
        }
        let names = if existed {
            let listing = list_all(self.dst, path)?.into_iter();
            Some(listing.map(|entry| entry.name).collect())
        } else {
            None
        };
        Ok(self.arrivals.add_folder(parent, name, entry, names))
    }

    fn note_written(&mut self, parent: usize, path: &Location, len: u64, existed: bool) {
        if self.options.policy == ConflictPolicy::KeepBoth {
            return;
        }
        let name = path.file_name().unwrap_or_default();
        let entry = identity_of(path, Some(len));
        self.arrivals.note_written(parent, name, entry, existed);
    }

    /// Copies `from` to `to`, in the folder that `parent` is the index of. Returns `Ok(false)` when
    /// cancelled.
    fn entry(
        &mut self,
        from: &Location,
        to: &Location,
        parent: usize,
    ) -> Result<bool, BackendError> {
        if self.cancelled() {
            return Ok(false);
        }
        let meta = self.src.stat(from)?;
        if meta.kind == EntryKind::Symlink {
            self.moved.insert(from.clone());
            return Ok(true);
        }
        // One that was not there at the start may be the copy itself, which would nest without end.
        if meta.kind == EntryKind::Dir && !self.scanned.contains(from) {
            return Ok(true);
        }
        let Some(to) = self.resolve_conflict(from, &meta, to, parent)? else {
            self.done += size_of(self.src, from, &mut Vec::new())?;
            self.report();
            return Ok(true);
        };
        self.moved.insert(from.clone());

        if meta.kind == EntryKind::Dir {
            let existed = stat_if_exists(self.dst, &to)?.is_some();
            if existed {
                self.merged.insert(to.clone(), false);
            } else {
                self.dst.create_dir(&to)?;
                self.put(&to);
                self.created.push(to.clone());
            }
            // Tells later whether the folder is still the one that was copied.
            if self.removes_source {
                self.ids.get(from)?;
            }
            let folder = self.enter_folder(parent, &to, existed)?;
            for entry in list_all(self.src, from)?.iter() {
                let name = entry.name();
                if !self.entry(&from.join(name), &to.join(name), folder)? {
                    return Ok(false);
                }
            }
            Ok(true)
        } else {
            self.file(from, &to, parent)
        }
    }

    /// `None` means skip. Folders merge into an existing folder unless the policy is KeepBoth.
    fn resolve_conflict(
        &self,
        from: &Location,
        src: &EntryMeta,
        to: &Location,
        parent: usize,
    ) -> Result<Option<Location>, BackendError> {
        let Some(existing) = stat_if_exists(self.dst, to)? else {
            return Ok(Some(to.clone()));
        };
        let src_is_dir = src.kind == EntryKind::Dir;
        let existing_is_dir = existing.kind == EntryKind::Dir;
        let mut policy = self.options.policy;
        if src_is_dir && existing_is_dir && policy != ConflictPolicy::KeepBoth {
            return Ok(Some(to.clone()));
        }
        let name = to.file_name().unwrap_or_default();
        let is_written = if existing_is_dir {
            let entry = identity_of(to, None);
            self.arrivals.known_folder(parent, name, entry).is_some()
        } else {
            let entry = identity_of(to, Some(existing.len));
            self.arrivals.has_written(parent, name, entry)
        };
        if is_written {
            policy = ConflictPolicy::KeepBoth;
        }
        match policy {
            ConflictPolicy::Skip => Ok(None),
            ConflictPolicy::Replace => {
                // A finished file is renamed over the old one, which keeps the original on cancel.
                if !src_is_dir && !existing_is_dir {
                    return Ok(Some(to.clone()));
                }
                if existing_is_dir {
                    refuse_replacing_holder(from, to)?;
                    self.ids.refuse_deleting(to, self.root, &self.folders)?;
                }
                self.dst
                    .delete_permanently(to, Confirmed::user_confirmed())?;
                Ok(Some(to.clone()))
            }
            ConflictPolicy::KeepBoth => unique_location(self.dst, to).map(Some),
        }
    }

    fn file(
        &mut self,
        from: &Location,
        to: &Location,
        parent: usize,
    ) -> Result<bool, BackendError> {
        let existed = stat_if_exists(self.dst, to)?.is_some();
        let partial = partial_location(to);
        let mut reader = self.src.open_read(from)?;
        let mut writer = self.dst.open_write(&partial)?;
        self.created.push(partial.clone());
        let chunk_size = self.options.chunk_size.max(1);
        if self.buf.len() < chunk_size {
            self.buf.resize(chunk_size, 0);
        }
        let mut len = 0;
        loop {
            if self.cancelled() {
                return Ok(false);
            }
            let n = reader.read(&mut self.buf)?;
            if n == 0 {
                break;
            }
            writer.write_all(&self.buf[..n])?;
            len += n as u64;
            self.done += n as u64;
            self.report();
        }
        writer.flush()?;
        drop(writer);
        self.dst.rename(&partial, to)?;
        self.created.pop();
        self.put(to);
        self.note_written(parent, to, len, existed);
        if !existed {
            self.created.push(to.clone());
        }
        Ok(true)
    }
}
