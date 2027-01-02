use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::sync::atomic::Ordering;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::arrivals::{Arrivals, Found, Identity, Target};
use crate::copy::{partial_names, Disk, Syncs};
use crate::folder_ids::FolderIds;
use crate::same_dir::{
    comparable, is_already_in, moved_onto_itself, path_below, refuse_into_itself,
    refuse_merging_into_source, refuse_replacing_holder, remote_path_below, replaces_holder,
    FILES_PER_CHECK,
};
use crate::{
    is_dropped_connection, is_plain_name, not_plain, Backend, BackendError, Confirmed,
    ConflictPolicy, CopyOptions, CopyOutcome, EntryKind, EntryMeta, EntryVersion, ListOptions,
    Listing, Location, Progress,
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
    let known = &mut Known::new(src, from, dest_dir, None)?;
    run(src, from, dst, dest_dir, known, options, on_progress).map(|(outcome, _)| outcome)
}

/// [`copy_between`], then removes the source once the copy completed. Entries skipped by
/// [`ConflictPolicy::Skip`] stay on `src`, as does what appeared there during the move, and so do
/// the folders that still hold them. A failed or cancelled copy leaves the source intact, and an
/// entry already in `dest_dir` is left alone. Fails, keeping the source, when what is in the target
/// turns out to be the source itself. Also fails, after removing the rest, when a source file changed
/// since it was copied: it stays, with the folders that hold it.
pub fn move_between(
    src: &dyn Backend,
    from: &Location,
    dst: &dyn Backend,
    dest_dir: &Location,
    options: &CopyOptions,
    on_progress: &mut dyn FnMut(Progress),
) -> Result<CopyOutcome, BackendError> {
    move_between_on(src, from, dst, dest_dir, options, on_progress, &Disk::REAL)
}

fn move_between_on(
    src: &dyn Backend,
    from: &Location,
    dst: &dyn Backend,
    dest_dir: &Location,
    options: &CopyOptions,
    on_progress: &mut dyn FnMut(Progress),
    disk: &Disk,
) -> Result<CopyOutcome, BackendError> {
    let syncs = &mut Syncs::new(*disk, false);
    let (outcome, copied) = copy_to_move(src, from, dst, dest_dir, options, on_progress, syncs)?;
    if let Some(copied) = copied {
        let mut kept = Vec::new();
        copied.remove_source(&mut kept)?;
        refuse_changed(&kept)?;
    }
    Ok(outcome)
}

/// All of a move but the removal of the source, which is left to do when this returns what was
/// copied. `syncs` has to finish before.
pub(crate) fn copy_to_move<'a>(
    src: &'a dyn Backend,
    from: &Location,
    dst: &dyn Backend,
    dest_dir: &Location,
    options: &CopyOptions,
    on_progress: &mut dyn FnMut(Progress),
    syncs: &mut Syncs,
) -> Result<(CopyOutcome, Option<Copied<'a>>), BackendError> {
    // Replacing the target with `from` and then removing `from` would delete the only copy.
    let mut known = Known::new(src, from, dest_dir, Some(syncs))?;
    let is_in_dest = match from.parent() {
        _ if is_already_in(&known.real_from, &known.real_dest) => true,
        Some(parent) => known.ids.same_folder(&parent, dest_dir)?,
        None => false,
    };
    if is_in_dest {
        return Ok((CopyOutcome::Completed, None));
    }
    let (outcome, done) = run(src, from, dst, dest_dir, &mut known, options, on_progress)?;
    if outcome != CopyOutcome::Completed || !done.moved.contains_key(from) {
        return Ok((outcome, None));
    }
    refuse_removing_written(src, from, dst, dest_dir, &done)?;
    let copied = Copied {
        src,
        from: from.clone(),
        done,
        ids: known.ids,
    };
    Ok((outcome, Some(copied)))
}

/// The source of a move whose copy is complete.
pub(crate) struct Copied<'a> {
    src: &'a dyn Backend,
    from: Location,
    done: Done,
    ids: FolderIds<'a>,
}

impl Copied<'_> {
    pub(crate) fn is_connected(&self) -> bool {
        self.src.is_connected()
    }

    /// What changed since it was copied stays and goes to `kept`.
    pub(crate) fn remove_source(&self, kept: &mut Vec<Location>) -> Result<(), BackendError> {
        if let (Some(dir), Some(name)) = (self.from.parent(), self.from.file_name()) {
            if !self.done.folders.is_empty()
                && !self.src.remove_links(&dir, &[name.to_owned()])?.is_empty()
            {
                return Ok(());
            }
        }
        remove_moved(self.src, &self.from, &self.done.moved, &self.ids, kept)
    }
}

/// Fails when a move left something in `kept`.
pub(crate) fn refuse_changed(kept: &[Location]) -> Result<(), BackendError> {
    let Some(first) = kept.first() else {
        return Ok(());
    };
    let message = format!(
        "{} changed during the move, so it was kept there too ({} in all)",
        first.path().display(),
        kept.len()
    );
    Err(io::Error::other(message).into())
}

/// How many names are tried, at most, for a file whose name others took meanwhile.
const MAX_LATE_NAMES: usize = 100;

/// What tells where a transfer leads, however its paths are spelled.
struct Known<'a, 's> {
    /// The source and the destination as [`comparable`] gives them.
    real_from: Location,
    real_dest: Location,
    ids: FolderIds<'a>,
    /// Where the source is to be removed, what gets the copy onto the disk before.
    syncs: Option<&'s mut Syncs>,
}

impl<'a, 's> Known<'a, 's> {
    fn new(
        src: &'a dyn Backend,
        from: &Location,
        dest_dir: &Location,
        syncs: Option<&'s mut Syncs>,
    ) -> Result<Self, BackendError> {
        let (real_from, real_dest) = comparable(from, dest_dir, src)?;
        Ok(Self {
            real_from,
            real_dest,
            ids: FolderIds::new(src),
            syncs,
        })
    }
}

fn run(
    src: &dyn Backend,
    from: &Location,
    dst: &dyn Backend,
    dest_dir: &Location,
    known: &mut Known,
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
    let target = in_target(dest_dir, name)?;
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
        known.syncs.is_some(),
    )?;
    let removes_source = known.syncs.is_some();
    let mut syncs = known.syncs.as_deref_mut();
    if let (Some(syncs), Location::Local(dir)) = (&mut syncs, dest_dir) {
        syncs.start_job(dir, folders.is_empty());
    }
    let mut job = Job {
        src,
        dst,
        options,
        on_progress,
        done: 0,
        total,
        ids: &known.ids,
        removes_source,
        syncs,
        root: from,
        scanned: folders.iter().cloned().collect(),
        folders,
        created: Vec::new(),
        merged: HashMap::new(),
        moved: HashMap::new(),
        arrivals: Arrivals::new(),
        buf: Vec::new(),
    };
    job.report();
    let copied = job
        .entry(from, &target, Arrivals::RECEIVER)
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
    /// Every entry of the source but those that were skipped or not seen, as it was before it was
    /// read.
    moved: HashMap<Location, EntryVersion>,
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
/// has just arrived, and others may add to the source. What they changed since goes to `kept`.
/// `location` is no link to a folder unless the server tells so.
fn remove_moved(
    src: &dyn Backend,
    location: &Location,
    moved: &HashMap<Location, EntryVersion>,
    ids: &FolderIds,
    kept: &mut Vec<Location>,
) -> Result<(), BackendError> {
    let version = &moved[location];
    if version.meta.kind != EntryKind::Dir {
        return remove_entry(src, location, version, kept).map(drop);
    }
    let folder = MovedFolder::survey(src, location, moved, ids, kept)?;
    folder.remove(src, ids, kept).map(drop)
}

/// Returns whether the file or link was removed.
fn remove_entry(
    src: &dyn Backend,
    location: &Location,
    version: &EntryVersion,
    kept: &mut Vec<Location>,
) -> Result<bool, BackendError> {
    let removed = src.delete_unchanged(location, version, Confirmed::user_confirmed())?;
    if !removed {
        kept.push(location.clone());
    }
    Ok(removed)
}

/// A folder of the source, with what the move takes from it.
struct MovedFolder {
    location: Location,
    files: Vec<(Location, EntryVersion)>,
    folders: Vec<MovedFolder>,
    goes: bool,
}

impl MovedFolder {
    /// Removes the links to folders on the way, before what they lead to is gone: a server may not
    /// list them after that.
    fn survey(
        src: &dyn Backend,
        location: &Location,
        moved: &HashMap<Location, EntryVersion>,
        ids: &FolderIds,
        kept: &mut Vec<Location>,
    ) -> Result<Self, BackendError> {
        let entries = list_source(src, location)?;
        let folders: Vec<_> = entries
            .iter()
            .filter(|entry| entry.is_dir() && moved.contains_key(&location.join(entry.name())))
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
            let Some(version) = moved.get(&child) else {
                folder.goes = false;
                continue;
            };
            // A listing shows a symlink to a folder as a folder.
            let is_dir = entry.is_dir() && src.stat(&child)?.kind == EntryKind::Dir;
            match (version.meta.kind, is_dir) {
                (EntryKind::Dir, true) => {
                    let inner = Self::survey(src, &child, moved, ids, kept)?;
                    folder.folders.push(inner);
                }
                (EntryKind::File | EntryKind::Symlink, false) => {
                    folder.files.push((child, *version));
                }
                _ => {
                    folder.goes = false;
                    kept.push(child);
                }
            }
        }
        Ok(folder)
    }

    /// Returns whether the folder itself was removed too.
    fn remove(
        &self,
        src: &dyn Backend,
        ids: &FolderIds,
        kept: &mut Vec<Location>,
    ) -> Result<bool, BackendError> {
        if !self.files.is_empty() || !self.folders.is_empty() {
            refuse_replaced(src, &self.location, ids)?;
        }
        let mut emptied = self.goes;
        for (n, (file, version)) in (1..).zip(&self.files) {
            emptied &= remove_entry(src, file, version, kept)?;
            if n % FILES_PER_CHECK == 0 {
                refuse_replaced(src, &self.location, ids)?;
            }
        }
        for folder in &self.folders {
            emptied &= folder.remove(src, ids, kept)?;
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

fn is_taken(err: &BackendError) -> bool {
    matches!(err, BackendError::Io(e) if e.kind() == io::ErrorKind::AlreadyExists)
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

/// [`list_all`] for a folder of the source, which fails where an entry cannot be read.
fn list_source(backend: &dyn Backend, location: &Location) -> Result<Listing, BackendError> {
    let listing = list_all(backend, location)?;
    match &listing.left_out {
        Some(name) => Err(not_plain(name).into()),
        None => Ok(listing),
    }
}

/// The entry `name` of `folder` in the target. A backend gives only names that lead into the folder,
/// but what one tells is not trusted with the rest of the disk, or of another server.
fn in_target(folder: &Location, name: &OsStr) -> Result<Location, BackendError> {
    let is_sound = match folder {
        // After a colon Windows takes the name of a stream in the file, which no folder shows.
        Location::Local(_) => {
            is_plain_name(name) && !(cfg!(windows) && name.as_encoded_bytes().contains(&b':'))
        }
        Location::Remote { .. } => !may_leave_on_windows(&name.to_string_lossy()),
    };
    if !is_sound {
        let message = format!("{name:?} cannot be the name of a file there");
        return Err(io::Error::new(io::ErrorKind::InvalidInput, message).into());
    }
    Ok(folder.join(name))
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
            let listing = list_source(backend, location)?;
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

/// Whether a server on Windows may take `name`, which a Unix system can hold, for a path that leads
/// out of its folder. One that leads further into it, as `a\b`, is an ordinary name elsewhere. The
/// dot that [`partial_names`] puts first makes `..` of a `.` there.
fn may_leave_on_windows(name: &str) -> bool {
    let has_drive =
        matches!(name.as_bytes(), [letter, b':', b'\\', ..] if letter.is_ascii_alphabetic());
    has_drive || name.starts_with('\\') || name.split('\\').any(|part| matches!(part, "." | ".."))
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

/// As [`ConflictPolicy::KeepBoth`] names them.
fn free_locations<'a>(
    backend: &'a dyn Backend,
    dst: &'a Location,
) -> impl Iterator<Item = Result<Location, BackendError>> + 'a {
    let path = dst.path();
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let ext = path.extension().map(|e| e.to_string_lossy());
    (1..).filter_map(move |n| {
        let name = match &ext {
            Some(ext) => format!("{stem} ({n}).{ext}"),
            None => format!("{stem} ({n})"),
        };
        let candidate = with_file_name(dst, name.into());
        match stat_if_exists(backend, &candidate) {
            Ok(None) => Some(Ok(candidate)),
            Ok(Some(_)) => None,
            Err(err) => Some(Err(err)),
        }
    })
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
    syncs: Option<&'a mut Syncs>,
    root: &'a Location,
    /// The folder `root` and those in it. Empty when it is a file.
    folders: Vec<Location>,
    /// `folders`, to look one up.
    scanned: HashSet<Location>,
    created: Vec<(Location, EntryKind)>,
    merged: HashMap<Location, bool>,
    moved: HashMap<Location, EntryVersion>,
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
        for (location, kind) in self.created.iter().rev() {
            let remove = || match kind {
                // Others may have put something in it since.
                EntryKind::Dir => self.dst.remove_dir(location),
                _ => {
                    let confirmed = Confirmed::user_confirmed();
                    self.dst.delete_permanently(location, confirmed)
                }
            };
            let mut removed = remove();
            // The first request after a lost connection fails, and the next opens another one.
            if removed.as_ref().is_err_and(is_dropped_connection) {
                removed = remove();
            }
            // Each of the others would wait for the server too.
            if removed.is_err_and(|err| is_dropped_connection(&err) || !self.dst.is_connected()) {
                return;
            }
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
        found: Found,
    ) -> Result<usize, BackendError> {
        if self.options.policy == ConflictPolicy::KeepBoth {
            return Ok(Arrivals::RECEIVER);
        }
        let name = path.file_name().unwrap_or_default();
        let entry = identity_of(path, None);
        if let Some(known) = self.arrivals.known_folder(parent, name, entry) {
            return Ok(known);
        }
        let names = if found == Found::Folder {
            let listing = list_all(self.dst, path)?.into_iter();
            listing.map(|entry| entry.name).collect()
        } else {
            Vec::new()
        };
        Ok(self.arrivals.add_folder(parent, name, entry, found, names))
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
        let version = self.src.version(from)?;
        let meta = version.meta;
        if meta.kind == EntryKind::Symlink {
            self.moved.insert(from.clone(), version);
            return Ok(true);
        }
        // One that was not there at the start may be the copy itself, which would nest without end.
        if meta.kind == EntryKind::Dir && !self.scanned.contains(from) {
            return Ok(true);
        }
        let Some(target) = self.resolve_conflict(from, &meta, to, parent)? else {
            self.done += size_of(self.src, from, &mut Vec::new())?;
            self.report();
            return Ok(true);
        };
        if meta.kind != EntryKind::Dir {
            return self.file(from, version, &target, parent);
        }
        self.moved.insert(from.clone(), version);

        let to = target.path;
        if target.found == Found::Folder {
            self.merged.insert(to.clone(), false);
        } else {
            self.dst.create_dir(&to)?;
            self.put(&to);
            self.created.push((to.clone(), EntryKind::Dir));
        }
        if let (Some(syncs), Location::Local(to)) = (&mut self.syncs, &to) {
            syncs.will_write_in(to);
        }
        // Tells later whether the folder is still the one that was copied.
        if self.removes_source {
            self.ids.get(from)?;
        }
        let folder = self.enter_folder(parent, &to, target.found)?;
        for entry in list_source(self.src, from)?.iter() {
            let name = entry.name();
            if !self.entry(&from.join(name), &in_target(&to, name)?, folder)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// `None` means skip. Folders merge into an existing folder unless the policy is KeepBoth.
    fn resolve_conflict(
        &self,
        from: &Location,
        src: &EntryMeta,
        to: &Location,
        parent: usize,
    ) -> Result<Option<Target<Location>>, BackendError> {
        let Some(existing) = stat_if_exists(self.dst, to)? else {
            return Ok(Some(Target::at(to.clone())));
        };
        let found = |found| {
            Some(Target {
                found,
                ..Target::at(to.clone())
            })
        };
        let src_is_dir = src.kind == EntryKind::Dir;
        let existing_is_dir = existing.kind == EntryKind::Dir;
        let mut policy = self.options.policy;
        if src_is_dir && existing_is_dir && policy != ConflictPolicy::KeepBoth {
            return Ok(found(Found::Folder));
        }
        let name = to.file_name().unwrap_or_default();
        let is_written = if existing_is_dir {
            let entry = identity_of(to, None);
            self.arrivals.may_have_folder(parent, name, entry)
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
                    return Ok(found(Found::File));
                }
                if existing_is_dir {
                    refuse_replacing_holder(from, to)?;
                    self.ids.refuse_deleting(to, self.root, &self.folders)?;
                }
                self.dst
                    .delete_permanently(to, Confirmed::user_confirmed())?;
                Ok(found(Found::Removed))
            }
            ConflictPolicy::KeepBoth => {
                let mut free = free_locations(self.dst, to);
                Ok(Some(Target {
                    path: free.next().expect("unbounded range")?,
                    ..Target::at(to.clone())
                }))
            }
        }
    }

    fn create_partial(
        &self,
        to: &Location,
    ) -> Result<(Location, Box<dyn Write + Send>), BackendError> {
        let mut taken = BackendError::from(io::Error::from(io::ErrorKind::AlreadyExists));
        for name in partial_names(to.file_name().unwrap_or_default()) {
            let partial = with_file_name(to, name);
            match self.dst.create_write(&partial) {
                Ok(writer) => return Ok((partial, writer)),
                Err(err) if is_taken(&err) => taken = err,
                Err(err) => return Err(err),
            }
        }
        Err(taken)
    }

    /// Returns `Ok(false)` when cancelled.
    fn file(
        &mut self,
        from: &Location,
        version: EntryVersion,
        target: &Target<Location>,
        parent: usize,
    ) -> Result<bool, BackendError> {
        let mut reader = self.src.open_read(from)?;
        let (partial, mut writer) = self.create_partial(&target.path)?;
        self.created.push((partial.clone(), EntryKind::File));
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
        if let (Some(syncs), Location::Local(partial)) = (&self.syncs, &partial) {
            syncs.closed_file(partial)?;
        }
        // A server may end the data early without an error.
        if matches!(from, Location::Remote { .. })
            && len < version.meta.len
            && self.src.version(from)? == version
        {
            let message = format!("only {len} of {} bytes could be read", version.meta.len);
            return Err(io::Error::other(message).into());
        }
        let Some(to) = self.put_in_place(&partial, target, parent)? else {
            let confirmed = Confirmed::user_confirmed();
            self.dst.delete_permanently(&partial, confirmed)?;
            self.created.pop();
            return Ok(true);
        };
        self.created.pop();
        self.put(&to);
        self.note_written(parent, &to, len, target.found.existed());
        if target.found != Found::File {
            self.created.push((to, EntryKind::File));
        }
        self.moved.insert(from.clone(), version);
        Ok(true)
    }

    /// Gives the finished `partial` its name and returns it, or `None` when it is skipped.
    fn put_in_place(
        &self,
        partial: &Location,
        target: &Target<Location>,
        parent: usize,
    ) -> Result<Option<Location>, BackendError> {
        let mut to = target.path.clone();
        if target.found == Found::File {
            self.dst.rename(partial, &to)?;
            return Ok(Some(to));
        }
        let mut free = free_locations(self.dst, &target.wanted).take(MAX_LATE_NAMES);
        loop {
            let taken = match self.dst.rename_new(partial, &to) {
                Ok(()) => return Ok(Some(to)),
                Err(err) if is_taken(&err) => err,
                Err(err) => return Err(err),
            };
            // A server may list a file in one letter case and find it in any.
            let name = to.file_name().unwrap_or_default();
            let is_own = || {
                let unknown = Identity::default();
                self.arrivals.has_written(parent, name, unknown)
            };
            if self.options.policy == ConflictPolicy::Skip && !is_own() {
                return Ok(None);
            }
            to = free.next().ok_or(taken)??;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::LocalBackend;
    use std::fs;

    /// The disk of a download may first be found full when it is synced.
    #[test]
    fn a_disk_found_full_when_a_download_is_synced_keeps_the_source() {
        let root = std::env::temp_dir().join(format!("kwati_sync_moved_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (src, dest) = (root.join("src"), root.join("dest"));
        fs::create_dir_all(&src).unwrap();
        fs::create_dir(&dest).unwrap();
        fs::write(src.join("f"), "content").unwrap();
        let mut disk = Disk::REAL;
        disk.sync = |_| Err(io::ErrorKind::StorageFull.into());
        disk.sync_file_system = disk.sync;
        let options = CopyOptions::new(ConflictPolicy::Skip, Default::default());

        let results = [&src, &src.join("f")].map(|moved| {
            let backend = LocalBackend::new();
            let (from, to) = (Location::Local(moved.clone()), dest.clone().into());
            move_between_on(&backend, &from, &backend, &to, &options, &mut |_| {}, &disk)
        });

        let arrived = fs::read_dir(&dest).unwrap().count();
        let is_kept = src.join("f").exists();
        fs::remove_dir_all(&root).unwrap();
        for result in results {
            assert!(matches!(
                result,
                Err(BackendError::Io(err)) if err.kind() == io::ErrorKind::StorageFull
            ));
        }
        assert!(is_kept);
        assert_eq!(arrived, 0);
    }
}
