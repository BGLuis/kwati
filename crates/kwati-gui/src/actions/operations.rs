//! File operations and undo actions (#17, #19, #21, #23, #35, #48, #65).

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use gpui::{actions, file_clipboard::paths_as_text, App, ClipboardItem};
use kwati_core::{
    copy_between, copy_entry_tracked, find_trashed, purge_trash_items_report, restore_conflict,
    restore_trash_items, AlreadyIn, Backend, BackendError, Confirmed, ConflictPolicy, CopyOptions,
    CopyOutcome, EntryKind, ListOptions, LocalBackend, Location, MoveBatch, PathSnapshot, Progress,
    PurgeTrashFailure, PurgeTrashReport, Transferred, TrashItem, TrashedTarget, UndoAction,
    UndoStack,
};

use super::replaceable::Replaceable;
use crate::state::{AppState, JobKind, JobStatus};

actions!(
    operations,
    [Copy, Cut, Paste, Delete, Trash, Rename, NewFolder, Undo,]
);

static NEXT_JOB_ID: AtomicU64 = AtomicU64::new(1);
static ACTIVE_JOB_CANCELS: Mutex<Option<HashMap<u64, Arc<AtomicBool>>>> = Mutex::new(None);
static CLIPBOARD: Mutex<Option<StoredClipboard>> = Mutex::new(None);

#[derive(Clone)]
struct StoredClipboard {
    clipboard: LocationClipboard,
    cut_set: Arc<HashSet<Location>>,
}

/// Location-aware clipboard contents for Copy and Cut/Paste across local and remote backends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocationClipboard {
    pub sources: Vec<Location>,
    pub is_cut: bool,
}

/// Legacy local-only clipboard view kept for callers that have not yet migrated to [`LocationClipboard`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Clipboard {
    pub sources: Vec<PathBuf>,
    pub is_cut: bool,
}

pub fn copy_locations_to_clipboard(sources: Vec<Location>) {
    let mut cb = CLIPBOARD.lock().unwrap();
    *cb = Some(StoredClipboard {
        clipboard: LocationClipboard {
            sources,
            is_cut: false,
        },
        cut_set: Arc::new(HashSet::new()),
    });
}

pub fn cut_locations_to_clipboard(sources: Vec<Location>) {
    let cut_set = Arc::new(sources.iter().cloned().collect());
    let mut cb = CLIPBOARD.lock().unwrap();
    *cb = Some(StoredClipboard {
        clipboard: LocationClipboard {
            sources,
            is_cut: true,
        },
        cut_set,
    });
}

pub fn get_location_clipboard() -> Option<LocationClipboard> {
    CLIPBOARD
        .lock()
        .unwrap()
        .as_ref()
        .map(|stored| stored.clipboard.clone())
}

/// Copies or cuts `sources` and replaces the OS clipboard, so the latest copy made in any
/// application is the one Paste uses.
pub fn write_clipboard(sources: Vec<Location>, is_cut: bool, cx: &App) {
    cx.write_to_clipboard(os_clipboard_item(&sources, is_cut));
    if is_cut {
        cut_locations_to_clipboard(sources);
    } else {
        copy_locations_to_clipboard(sources);
    }
}

/// Returns what Paste should transfer: files from the OS clipboard, whoever wrote them, or the
/// remote entries copied here if nothing replaced them since.
pub fn read_clipboard(cx: &App) -> Option<LocationClipboard> {
    let item = cx.read_from_clipboard()?;
    if let Some(stored) = get_location_clipboard() {
        if item == os_clipboard_item(&stored.sources, stored.is_cut) {
            return Some(stored);
        }
        clear_clipboard();
    }
    let paths = item.external_paths()?;
    Some(LocationClipboard {
        sources: paths.iter().cloned().map(Location::Local).collect(),
        is_cut: item.is_cut(),
    })
}

/// Returns whether Paste may have something to transfer, without reading the OS clipboard.
/// Remote entries count even if another application has replaced them since.
pub fn can_paste(cx: &App) -> bool {
    let holds_remote = CLIPBOARD.lock().unwrap().as_ref().is_some_and(|stored| {
        let mut sources = stored.clipboard.sources.iter();
        sources.any(|source| matches!(source, Location::Remote { .. }))
    });
    holds_remote || cx.clipboard_has_external_paths()
}

fn os_clipboard_item(sources: &[Location], is_cut: bool) -> ClipboardItem {
    if let Some(paths) = local_paths(sources) {
        return ClipboardItem::new_external_paths(paths, is_cut);
    }
    // Other applications cannot open remote entries: a file:// URI would name a local file that
    // does not exist, or the wrong one.
    ClipboardItem::new_string(paths_as_text(sources.iter().map(Location::path)))
}

fn local_paths(sources: &[Location]) -> Option<Vec<PathBuf>> {
    sources
        .iter()
        .map(|source| match source {
            Location::Local(path) => Some(path.clone()),
            Location::Remote { .. } => None,
        })
        .collect()
}

fn forget_moved_cut(moved: &[Location]) {
    let mut cb = CLIPBOARD.lock().unwrap();
    if cb.as_ref().is_some_and(|stored| {
        stored.clipboard.is_cut && moved.iter().any(|source| stored.cut_set.contains(source))
    }) {
        *cb = None;
    }
}

/// Clears the OS clipboard if it still holds a cut of any of the `moved` entries, so no
/// application offers to move files that are gone.
pub(crate) fn clear_moved_cut_from_os_clipboard(moved: &[Location], cx: &App) {
    let moved: HashSet<&Path> = moved
        .iter()
        .filter_map(|source| match source {
            Location::Local(path) => Some(path.as_path()),
            Location::Remote { .. } => None,
        })
        .collect();
    if moved.is_empty() || !cx.clipboard_has_external_paths() {
        return;
    }
    let Some(item) = cx.read_from_clipboard().filter(ClipboardItem::is_cut) else {
        return;
    };
    let mut paths = item.external_paths().unwrap_or_default().iter();
    if paths.any(|path| moved.contains(path.as_path())) {
        cx.write_to_clipboard(ClipboardItem::empty());
    }
}

/// Returns the cached `HashSet` of cut locations in O(1) via `Arc::clone` when a Cut is active.
pub fn cut_location_set() -> Option<Arc<HashSet<Location>>> {
    let guard = CLIPBOARD.lock().unwrap();
    let stored = guard.as_ref()?;
    stored.clipboard.is_cut.then(|| Arc::clone(&stored.cut_set))
}

pub fn copy_to_clipboard(sources: Vec<PathBuf>) {
    copy_locations_to_clipboard(sources.into_iter().map(Location::Local).collect());
}

pub fn cut_to_clipboard(sources: Vec<PathBuf>) {
    cut_locations_to_clipboard(sources.into_iter().map(Location::Local).collect());
}

pub fn get_clipboard() -> Option<Clipboard> {
    let cb = get_location_clipboard()?;
    local_paths(&cb.sources).map(|sources| Clipboard {
        sources,
        is_cut: cb.is_cut,
    })
}

pub fn clear_clipboard() {
    let mut cb = CLIPBOARD.lock().unwrap();
    *cb = None;
}

pub(crate) fn next_job_id() -> u64 {
    NEXT_JOB_ID.fetch_add(1, Ordering::SeqCst)
}

pub fn register_job_cancel(job_id: u64, cancel: Arc<AtomicBool>) {
    let mut map = ACTIVE_JOB_CANCELS.lock().unwrap();
    let map = map.get_or_insert_with(HashMap::new);
    map.insert(job_id, cancel);
}

pub fn unregister_job_cancel(job_id: u64) {
    let mut map = ACTIVE_JOB_CANCELS.lock().unwrap();
    if let Some(m) = map.as_mut() {
        m.remove(&job_id);
    }
}

pub fn cancel_active_job(job_id: u64) {
    let map = ACTIVE_JOB_CANCELS.lock().unwrap();
    if let Some(m) = map.as_ref() {
        if let Some(flag) = m.get(&job_id) {
            flag.store(true, Ordering::Relaxed);
        }
    }
}

/// Formats a [`BackendError`] cleanly for status bar and dialog error messages.
pub fn describe_backend_error(err: &BackendError) -> String {
    match err {
        BackendError::Io(io_err) => io_err.to_string(),
        BackendError::Unsupported => "operation unsupported".to_string(),
    }
}

/// Returns a human-readable entry name for a [`Location`].
pub fn location_display_name(location: &Location) -> String {
    location
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| location.path().to_string_lossy().into_owned())
}

fn is_not_found(err: &BackendError) -> bool {
    matches!(err, BackendError::Io(e) if e.kind() == io::ErrorKind::NotFound)
}

pub(super) fn backend_exists(
    backend: &dyn Backend,
    location: &Location,
) -> Result<bool, BackendError> {
    match backend.stat(location) {
        Ok(_) => Ok(true),
        Err(err) if is_not_found(&err) => Ok(false),
        Err(BackendError::Unsupported) => Ok(false),
        Err(err) => Err(err),
    }
}

/// Checks if pasting `sources` into `dest_dir` on `dest_backend` would conflict with existing entries.
/// Returns the name of the first conflicting entry, if any.
pub fn check_paste_conflict_at(
    sources: &[Location],
    dest_dir: &Location,
    dest_backend: &dyn Backend,
) -> Result<Option<String>, String> {
    for src in sources {
        if let Some(name) = src.file_name() {
            let target = dest_dir.join(name);
            match dest_backend.stat(&target) {
                Ok(_) => return Ok(Some(name.to_string_lossy().into_owned())),
                Err(err) if is_not_found(&err) => {}
                Err(BackendError::Unsupported) => {}
                Err(err) => return Err(describe_backend_error(&err)),
            }
        }
    }
    Ok(None)
}

/// Convenience wrapper around [`check_paste_conflict_at`] resolving the destination backend from `state`.
pub fn check_paste_conflict_in_state(
    state: &AppState,
    sources: &[Location],
    dest_dir: &Location,
) -> Result<Option<String>, String> {
    let backend = state
        .backend_for(dest_dir)
        .ok_or_else(|| "Destination server is not connected".to_string())?;
    check_paste_conflict_at(sources, dest_dir, &*backend)
}

/// Checks if pasting the given local sources into `dest_dir` would conflict with existing entries.
pub fn check_paste_conflict(sources: &[PathBuf], dest_dir: &Path) -> Option<String> {
    let locs: Vec<Location> = sources.iter().cloned().map(Location::Local).collect();
    let dest = Location::Local(dest_dir.to_path_buf());
    check_paste_conflict_at(&locs, &dest, &LocalBackend::new())
        .ok()
        .flatten()
}

fn backend_key(loc: &Location) -> Option<String> {
    match loc {
        Location::Local(_) => None,
        Location::Remote { profile_id, .. } => Some(profile_id.clone()),
    }
}

/// A copy or a move of `sources` into `dest_dir`, across any combination of local and remote locations.
#[derive(Clone)]
pub struct Transfer {
    pub kind: JobKind,
    pub sources: Vec<Location>,
    pub dest_dir: Location,
    pub policy: ConflictPolicy,
    pub cancel: Arc<AtomicBool>,
    src_backends: HashMap<Option<String>, Arc<dyn Backend>>,
    dst_backend: Option<Arc<dyn Backend>>,
    simulate_cross_device: bool,
}

impl fmt::Debug for Transfer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Transfer")
            .field("kind", &self.kind)
            .field("sources", &self.sources)
            .field("dest_dir", &self.dest_dir)
            .field("policy", &self.policy)
            .field("cancel", &self.cancel)
            .field("simulate_cross_device", &self.simulate_cross_device)
            .finish()
    }
}

impl Transfer {
    pub fn copy(
        sources: impl IntoIterator<Item = impl Into<Location>>,
        dest_dir: impl Into<Location>,
        policy: ConflictPolicy,
    ) -> Self {
        Self {
            kind: JobKind::Copy,
            sources: sources.into_iter().map(Into::into).collect(),
            dest_dir: dest_dir.into(),
            policy,
            cancel: Arc::new(AtomicBool::new(false)),
            src_backends: HashMap::new(),
            dst_backend: None,
            simulate_cross_device: false,
        }
    }

    pub fn moving(
        sources: impl IntoIterator<Item = impl Into<Location>>,
        dest_dir: impl Into<Location>,
        policy: ConflictPolicy,
    ) -> Self {
        Self {
            kind: JobKind::Move,
            ..Self::copy(sources, dest_dir, policy)
        }
    }

    pub fn with_cancel(mut self, cancel: Arc<AtomicBool>) -> Self {
        self.cancel = cancel;
        self
    }

    pub fn with_dest_backend(mut self, backend: Arc<dyn Backend>) -> Self {
        self.dst_backend = Some(backend);
        self
    }

    pub fn with_source_backend(
        mut self,
        profile_id: Option<String>,
        backend: Arc<dyn Backend>,
    ) -> Self {
        self.src_backends.insert(profile_id, backend);
        self
    }

    fn is_move(&self) -> bool {
        self.kind == JobKind::Move
    }

    fn resolve_backends(&mut self, state: &AppState) -> Result<(), String> {
        if self.dst_backend.is_none() {
            let backend = state
                .backend_for(&self.dest_dir)
                .ok_or_else(|| "Destination server is not connected".to_string())?;
            self.dst_backend = Some(backend);
        }
        for src in &self.sources {
            let key = backend_key(src);
            if let std::collections::hash_map::Entry::Vacant(e) = self.src_backends.entry(key) {
                let backend = state
                    .backend_for(src)
                    .ok_or_else(|| "Source server is not connected".to_string())?;
                e.insert(backend);
            }
        }
        Ok(())
    }
}

/// What a transfer did, gathered without touching [`AppState`] so it can be produced off the main thread.
struct TransferReport {
    outcome: CopyOutcome,
    transferred: usize,
    // Only local entries whose target did not exist before: undoing anything else would delete or
    // move a file the user already had under that name, and remote operations are not undoable.
    // Each is fingerprinted as soon as it arrives, so that undo refuses it if it changes later.
    // `None` once that failed for one of them: a batch has all of these entries recorded or none.
    undo: Option<Vec<(PathBuf, PathBuf, PathSnapshot)>>,
    error: Option<String>,
    /// What [`MoveBatch::left`] gives.
    left: Vec<Location>,
}

fn size_of_location(
    backend: &dyn Backend,
    location: &Location,
    cancel: &AtomicBool,
) -> Option<u64> {
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    let meta = backend.stat(location).ok()?;
    match meta.kind {
        EntryKind::File => Some(meta.len),
        EntryKind::Symlink => Some(0),
        EntryKind::Dir => {
            let options = ListOptions::default().show_hidden(true);
            let listing = backend.list_with_options(location, &options).ok()?;
            let mut sum = 0u64;
            for entry in listing.iter() {
                sum = sum.saturating_add(size_of_location(
                    backend,
                    &location.join(entry.name()),
                    cancel,
                )?);
            }
            Some(sum)
        }
    }
}

fn compute_total_size(transfer: &Transfer) -> u64 {
    let mut sum = 0u64;
    for src in &transfer.sources {
        let Some(src_backend) = transfer.src_backends.get(&backend_key(src)) else {
            continue;
        };
        if let Some(bytes) = size_of_location(&**src_backend, src, &transfer.cancel) {
            sum = sum.saturating_add(bytes);
        }
    }
    sum
}

fn begin_transfer(state: &mut AppState, transfer: &Transfer) -> u64 {
    let job_id = next_job_id();
    register_job_cancel(job_id, transfer.cancel.clone());

    let verb = if transfer.is_move() {
        "Moving"
    } else {
        "Copying"
    };
    let title = match transfer.sources.as_slice() {
        [single] => format!("{verb} '{}'", location_display_name(single)),
        sources => format!("{verb} {} items", sources.len()),
    };

    state.add_job(JobStatus::new(job_id, title, transfer.kind.clone(), 0));
    job_id
}

fn run_transfer(
    transfer: &Transfer,
    bytes_done: &AtomicU64,
    bytes_total: &AtomicU64,
) -> TransferReport {
    let mut report = TransferReport {
        outcome: CopyOutcome::Completed,
        transferred: 0,
        undo: Some(Vec::new()),
        error: None,
        left: Vec::new(),
    };

    if transfer.cancel.load(Ordering::Relaxed) {
        report.outcome = CopyOutcome::Cancelled;
        return report;
    }

    let Some(dst_backend) = transfer.dst_backend.as_deref() else {
        report.error = Some("Destination server is not connected".to_string());
        return report;
    };

    let grand_total = compute_total_size(transfer);
    // What the progress bar keeps for the end of a move, where the sources are removed.
    let removal_bytes = match &transfer.dest_dir {
        Location::Local(_) if transfer.is_move() => grand_total / 10,
        _ => 0,
    };
    if grand_total > 0 {
        bytes_total.store(grand_total + removal_bytes, Ordering::Relaxed);
    }

    let mut finished_bytes = 0u64;
    let mut replaceable = Replaceable::new(
        &transfer.sources,
        &transfer.dest_dir,
        dst_backend,
        &transfer.cancel,
    );

    let mut already_in = AlreadyIn::new(&transfer.dest_dir, dst_backend);
    let mut batch = MoveBatch::new(transfer.sources.len());

    for (index, src) in transfer.sources.iter().enumerate() {
        if transfer.cancel.load(Ordering::Relaxed) {
            report.outcome = CopyOutcome::Cancelled;
            break;
        }
        if transfer.is_move() {
            match already_in.holds(src) {
                Ok(true) => continue,
                Ok(false) => {}
                Err(err) => {
                    report.error = Some(describe_backend_error(&err));
                    break;
                }
            }
        }

        let Some(src_backend) = transfer.src_backends.get(&backend_key(src)).map(|b| &**b) else {
            report.error = Some("Source server is not connected".to_string());
            break;
        };

        let target = src.file_name().map(|name| transfer.dest_dir.join(name));
        let both_local = matches!(
            (src, &transfer.dest_dir),
            (Location::Local(_), Location::Local(_))
        );
        let target_existed = if both_local {
            target
                .as_ref()
                .is_some_and(|t| backend_exists(dst_backend, t).unwrap_or(true))
        } else {
            true
        };

        let policy = match &target {
            Some(target) => replaceable.policy_for(index, target, transfer.policy),
            None => transfer.policy,
        };
        let options = CopyOptions::new(policy, transfer.cancel.clone());
        let mut last_src_done = 0u64;
        let mut on_progress = |p: Progress| {
            last_src_done = p.bytes_done;
            bytes_done.store(finished_bytes + p.bytes_done, Ordering::Relaxed);
            if grand_total == 0 && p.bytes_total > 0 {
                bytes_total.store(finished_bytes + p.bytes_total, Ordering::Relaxed);
            }
        };

        let mut created = None;
        let mut tracked = |transferred: Transferred| {
            created = transferred.created;
            transferred.outcome
        };
        let result = if !transfer.is_move() {
            if let (Location::Local(src_path), Location::Local(dst_path)) =
                (src, &transfer.dest_dir)
            {
                copy_entry_tracked(src_path, dst_path, &options, &mut on_progress)
                    .map(&mut tracked)
                    .map_err(BackendError::from)
            } else {
                copy_between(
                    src_backend,
                    src,
                    dst_backend,
                    &transfer.dest_dir,
                    &options,
                    &mut on_progress,
                )
            }
        } else if let (Location::Local(src_path), Location::Local(dst_path), false) =
            (src, &transfer.dest_dir, transfer.simulate_cross_device)
        {
            batch
                .move_entry(src_path, dst_path, &options, &mut on_progress)
                .map(&mut tracked)
        } else {
            batch.move_between(
                src_backend,
                src,
                dst_backend,
                &transfer.dest_dir,
                &options,
                &mut on_progress,
            )
        };

        match result {
            Ok(CopyOutcome::Completed) => {
                finished_bytes = finished_bytes.saturating_add(last_src_done);
                bytes_done.store(finished_bytes, Ordering::Relaxed);
                if let Some(target) = target {
                    report.transferred += 1;
                    if policy == ConflictPolicy::Replace {
                        replaceable.mark_replaced(&target);
                    }
                    if !target_existed {
                        if let (Location::Local(from), Some(to)) = (src, created) {
                            if let Some(undo) = &mut report.undo {
                                match PathSnapshot::capture(&to) {
                                    Ok(snapshot) => undo.push((from.clone(), to, snapshot)),
                                    Err(_) => report.undo = None,
                                }
                            }
                        }
                    }
                }
            }
            Ok(CopyOutcome::Cancelled) => {
                report.outcome = CopyOutcome::Cancelled;
                break;
            }
            Err(err) => {
                report.error = Some(describe_backend_error(&err));
                break;
            }
        }
    }
    // Those before an error or a cancel are moved all the same.
    let finished = batch.finish(&transfer.cancel, &mut |removed, of| {
        let share = removal_bytes as f64 * removed as f64 / of as f64;
        bytes_done.store(finished_bytes + share as u64, Ordering::Relaxed);
    });
    match finished {
        Ok(CopyOutcome::Cancelled) => report.outcome = CopyOutcome::Cancelled,
        Ok(CopyOutcome::Completed) => {}
        Err(err) => {
            let err = describe_backend_error(&err);
            report.error = Some(match report.error.take() {
                Some(first) if first != err => format!("{first}; {err}"),
                _ => err,
            });
        }
    }
    report.left = batch.left().to_vec();
    report
}

/// The end of the message of a move that did not remove all it copied.
fn describe_left(left: &[Location]) -> String {
    let Some(first) = left.first() else {
        return String::new();
    };
    let name = location_display_name(first);
    match left.len() - 1 {
        0 => format!("; '{name}' may still be where it was too"),
        others => format!("; '{name}' and {others} more may still be where they were too"),
    }
}

fn finish_transfer(
    state: &mut AppState,
    job_id: u64,
    transfer: &Transfer,
    report: TransferReport,
) -> Result<CopyOutcome, String> {
    unregister_job_cancel(job_id);

    let (noun, past) = if transfer.is_move() {
        ("Move", "Moved")
    } else {
        ("Copy", "Copied")
    };

    if let Some(err) = report.error {
        state.remove_job(job_id);
        let msg = format!("{noun} failed: {err}{}", describe_left(&report.left));
        state.set_error(msg.clone());
        return Err(msg);
    }
    if report.outcome == CopyOutcome::Cancelled {
        state.remove_job(job_id);
        let left = describe_left(&report.left);
        state.set_status(format!("{noun} operation cancelled{left}"));
        if let Some(mut moved) = report.undo.filter(|_| transfer.is_move()) {
            let left: HashSet<_> = report.left.iter().map(Location::path).collect();
            moved.retain(|(from, _, _)| !left.contains(from.as_path()));
            state.undo_stack.record_move(moved);
        }
        return Ok(report.outcome);
    }

    state.complete_job(job_id);

    if report.transferred > 0 {
        let first_target = transfer
            .sources
            .first()
            .and_then(|src| src.file_name())
            .map(|name| transfer.dest_dir.join(name));
        let viewing_destination = state.current_location == transfer.dest_dir;

        for src in &transfer.sources {
            if let Some(name) = src.file_name() {
                state.mark_highlighted_insert(transfer.dest_dir.join(name));
            }
        }
        if transfer.is_move() {
            state.mark_recent_deletions(transfer.sources.iter().cloned());
        }

        if let Some(undo) = report.undo {
            if transfer.is_move() {
                state.undo_stack.record_move(undo);
            } else {
                state.undo_stack.record_copy(undo);
            }
        }

        state.reload_entries();
        if let Some(first) = first_target {
            if viewing_destination || transfer.is_move() {
                state.select_location(first);
            }
        }
        if transfer.is_move() {
            forget_moved_cut(&transfer.sources);
            state.moved_sources.extend(transfer.sources.iter().cloned());
        }
    }
    state.set_completion_status(format!("{past} {} item(s)", report.transferred));
    Ok(report.outcome)
}

/// Starts `transfer` as a job in the jobs panel. With an attached [`AppState`] the transfer runs
/// on the background executor via `copy_between` / `move_between` with live progress updates.
pub fn start_transfer(state: &mut AppState, mut transfer: Transfer) {
    if transfer.sources.is_empty() {
        return;
    }
    if let Err(err) = transfer.resolve_backends(state) {
        state.set_error(err);
        return;
    }
    let job_id = begin_transfer(state, &transfer);
    let bytes_done = Arc::new(AtomicU64::new(0));
    let bytes_total = Arc::new(AtomicU64::new(0));

    let work = {
        let transfer = transfer.clone();
        let bytes_done = bytes_done.clone();
        let bytes_total = bytes_total.clone();
        move || run_transfer(&transfer, &bytes_done, &bytes_total)
    };
    let tick = {
        let bytes_done = bytes_done.clone();
        let bytes_total = bytes_total.clone();
        move |jobs: &mut [JobStatus]| {
            if let Some(job) = jobs.iter_mut().find(|j| j.id == job_id) {
                let total = bytes_total.load(Ordering::Relaxed);
                if total > 0 {
                    job.bytes_total = total;
                }
                job.update_progress(bytes_done.load(Ordering::Relaxed));
            }
        }
    };
    let done = move |state: &mut AppState, report| {
        let _ = finish_transfer(state, job_id, &transfer, report);
    };
    state.spawn_job(work, tick, done);
}

/// Runs `transfer` synchronously on the calling thread and updates `state`.
pub fn execute_transfer(state: &mut AppState, transfer: Transfer) -> Result<CopyOutcome, String> {
    if transfer.sources.is_empty() {
        return Ok(CopyOutcome::Completed);
    }
    let finish = execute_transfer_unfinished(state, transfer)?;
    finish(state)
}

/// The part of [`execute_transfer`] that [`start_transfer`] runs in the background. Returns the
/// part that it runs on the main thread.
#[doc(hidden)]
pub fn execute_transfer_unfinished(
    state: &mut AppState,
    mut transfer: Transfer,
) -> Result<impl FnOnce(&mut AppState) -> Result<CopyOutcome, String>, String> {
    if let Err(err) = transfer.resolve_backends(state) {
        state.set_error(err.clone());
        return Err(err);
    }
    let job_id = begin_transfer(state, &transfer);
    let report = run_transfer(&transfer, &AtomicU64::new(0), &AtomicU64::new(0));
    Ok(move |state: &mut AppState| finish_transfer(state, job_id, &transfer, report))
}

/// Copies locations into `dest_dir` on the calling thread and waits for the result.
pub fn execute_copy_locations(
    state: &mut AppState,
    sources: &[Location],
    dest_dir: &Location,
    policy: ConflictPolicy,
    cancel_flag: Arc<AtomicBool>,
) -> Result<CopyOutcome, String> {
    let transfer =
        Transfer::copy(sources.iter().cloned(), dest_dir.clone(), policy).with_cancel(cancel_flag);
    execute_transfer(state, transfer)
}

/// Moves locations into `dest_dir` on the calling thread and waits for the result.
pub fn execute_move_locations(
    state: &mut AppState,
    sources: &[Location],
    dest_dir: &Location,
    policy: ConflictPolicy,
    cancel_flag: Arc<AtomicBool>,
) -> Result<CopyOutcome, String> {
    let transfer = Transfer::moving(sources.iter().cloned(), dest_dir.clone(), policy)
        .with_cancel(cancel_flag);
    execute_transfer(state, transfer)
}

/// Copies local files or folders into `dest_dir` on the calling thread and waits for the result.
/// The interface uses [`start_transfer`] instead, which does not block.
pub fn execute_copy(
    state: &mut AppState,
    sources: &[PathBuf],
    dest_dir: &Path,
    policy: ConflictPolicy,
    cancel_flag: Arc<AtomicBool>,
) -> Result<CopyOutcome, String> {
    let transfer = Transfer::copy(sources.iter().cloned(), dest_dir.to_path_buf(), policy)
        .with_cancel(cancel_flag);
    execute_transfer(state, transfer)
}

/// Moves local files or folders into `dest_dir` on the calling thread and waits for the result.
/// The interface uses [`start_transfer`] instead, which does not block.
pub fn execute_move(
    state: &mut AppState,
    sources: &[PathBuf],
    dest_dir: &Path,
    policy: ConflictPolicy,
    cancel_flag: Arc<AtomicBool>,
    simulate_cross_device: bool,
) -> Result<CopyOutcome, String> {
    let mut transfer = Transfer::moving(sources.iter().cloned(), dest_dir.to_path_buf(), policy)
        .with_cancel(cancel_flag);
    transfer.simulate_cross_device = simulate_cross_device;
    execute_transfer(state, transfer)
}

/// Validates that a filename/foldername is non-empty, does not contain path separators,
/// and is not "." or "..".
pub fn validate_entry_name(name: &str) -> Result<&str, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("Name cannot be empty".to_string());
    }
    if trimmed == "." || trimmed == ".." {
        return Err("Invalid entry name".to_string());
    }
    if trimmed.contains('/') || trimmed.contains('\\') {
        return Err("Name cannot contain path separators".to_string());
    }
    Ok(trimmed)
}

/// Renames `source` to `new_name` via `backend`, refusing to overwrite an existing target.
pub fn rename_location_on_backend(
    backend: &dyn Backend,
    source: &Location,
    new_name: &str,
) -> Result<Location, String> {
    let valid_name = validate_entry_name(new_name)?;
    let parent = source
        .parent()
        .ok_or_else(|| "Cannot rename root directory".to_string())?;
    let target = parent.join(OsStr::new(valid_name));

    if &target == source {
        return Ok(source.clone());
    }

    if backend_exists(backend, &target)
        .map_err(|err| format!("Failed to rename: {}", describe_backend_error(&err)))?
    {
        return Err(format!("Target already exists: {}", valid_name));
    }

    backend
        .rename(source, &target)
        .map_err(|err| format!("Failed to rename: {}", describe_backend_error(&err)))?;
    Ok(target)
}

/// Applies the result of a completed rename to `state` (undo stack if local, reload, selection, status).
pub fn apply_rename_result(state: &mut AppState, source: &Location, target: &Location) {
    if let (Location::Local(from), Location::Local(to)) = (source, target) {
        if from != to {
            let _ = state.undo_stack.record_rename(from, to);
        }
    }

    if source.parent().as_ref() == Some(&state.current_location) {
        state.mark_highlighted_insert(target.clone());
        state.reload_entries();
    }

    state.select_location(target.clone());

    let old_name = location_display_name(source);
    let new_name = location_display_name(target);
    state.set_completion_status(format!("Renamed '{}' to '{}'", old_name, new_name));
}

/// Renames a local or remote entry via its [`Backend`], updating `state`.
pub fn execute_rename_location(
    state: &mut AppState,
    source: &Location,
    new_name: &str,
) -> Result<Location, String> {
    let backend = state
        .backend_for(source)
        .ok_or_else(|| "Server is not connected".to_string())?;
    let target = rename_location_on_backend(&*backend, source, new_name)?;
    apply_rename_result(state, source, &target);
    Ok(target)
}

/// Renames a local directory entry, updates the active app state, selection, and undo stack.
pub fn execute_rename(
    state: &mut AppState,
    source: &Path,
    new_name: &str,
) -> Result<PathBuf, String> {
    let target = execute_rename_location(state, &Location::Local(source.to_path_buf()), new_name)?;
    Ok(target.path().to_path_buf())
}

/// Creates a new folder named `name` inside `parent` via `backend`, refusing existing targets.
pub fn create_folder_on_backend(
    backend: &dyn Backend,
    parent: &Location,
    name: &str,
) -> Result<Location, String> {
    let valid_name = validate_entry_name(name)?;
    let target = parent.join(OsStr::new(valid_name));

    if backend_exists(backend, &target)
        .map_err(|err| format!("Failed to create folder: {}", describe_backend_error(&err)))?
    {
        return Err(format!("Target already exists: {}", valid_name));
    }

    backend
        .create_dir(&target)
        .map_err(|err| format!("Failed to create folder: {}", describe_backend_error(&err)))?;
    Ok(target)
}

/// Applies the result of a completed folder creation to `state`.
pub fn apply_create_folder_result(state: &mut AppState, parent: &Location, target: &Location) {
    if let Location::Local(path) = target {
        state.undo_stack.record_create_dir(path);
    }

    if parent == &state.current_location {
        state.mark_highlighted_insert(target.clone());
        state.reload_entries();
    }

    state.select_location(target.clone());
    state.set_completion_status(format!(
        "Created folder '{}'",
        location_display_name(target)
    ));
}

/// Creates a new local or remote directory via its [`Backend`], updating `state`.
pub fn execute_create_folder_location(
    state: &mut AppState,
    parent: &Location,
    name: &str,
) -> Result<Location, String> {
    let backend = state
        .backend_for(parent)
        .ok_or_else(|| "Server is not connected".to_string())?;
    let target = create_folder_on_backend(&*backend, parent, name)?;
    apply_create_folder_result(state, parent, &target);
    Ok(target)
}

/// Creates a new local directory, updates the active app state, selection, and undo stack.
pub fn execute_create_folder(
    state: &mut AppState,
    parent: &Path,
    name: &str,
) -> Result<PathBuf, String> {
    let target =
        execute_create_folder_location(state, &Location::Local(parent.to_path_buf()), name)?;
    Ok(target.path().to_path_buf())
}

/// Creates a new empty file named `name` inside `parent` via `backend`, refusing existing targets.
pub fn create_file_on_backend(
    backend: &dyn Backend,
    parent: &Location,
    name: &str,
) -> Result<Location, String> {
    let valid_name = validate_entry_name(name)?;
    let target = parent.join(OsStr::new(valid_name));

    if backend_exists(backend, &target)
        .map_err(|err| format!("Failed to create file: {}", describe_backend_error(&err)))?
    {
        return Err(format!("Target already exists: {}", valid_name));
    }

    backend
        .create_file(&target)
        .map_err(|err| format!("Failed to create file: {}", describe_backend_error(&err)))?;
    Ok(target)
}

/// Applies the result of a completed file creation to `state`.
pub fn apply_create_file_result(state: &mut AppState, parent: &Location, target: &Location) {
    if let Location::Local(path) = target {
        state.undo_stack.record_create_file(path);
    }

    if parent == &state.current_location {
        state.mark_highlighted_insert(target.clone());
        state.reload_entries();
    }

    state.select_location(target.clone());
    state.set_completion_status(format!("Created file '{}'", location_display_name(target)));
}

/// Result of attempting to trash locations off the UI thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrashReport {
    pub trashed: Vec<Location>,
    /// The local ones of `trashed`, ready for the undo stack.
    pub undo_targets: Vec<TrashedTarget>,
    pub unavailable: Vec<Location>,
    pub error: Option<String>,
}

/// Outcome returned after applying a [`TrashReport`] to [`AppState`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrashOutcome {
    Trashed(usize),
    /// One or more locations do not have a trash (`TrashUnavailable`); caller may prompt for
    /// permanent deletion.
    Unavailable(Vec<Location>),
    /// A generic trash error occurred; permanent deletion must NOT be offered.
    Failed(String),
}

/// Moves locations to the system trash via their [`Backend`]s without touching [`AppState`], and
/// finds there what undo needs, which reads the whole trash.
pub fn trash_locations_on_backends(items: &[(Location, Arc<dyn Backend>)]) -> TrashReport {
    let mut report = TrashReport {
        trashed: Vec::new(),
        undo_targets: Vec::new(),
        unavailable: Vec::new(),
        error: None,
    };

    for (loc, backend) in items {
        match backend.trash(loc) {
            Ok(()) => report.trashed.push(loc.clone()),
            Err(err) if err.is_trash_unavailable() => report.unavailable.push(loc.clone()),
            Err(err) => {
                report.error = Some(describe_backend_error(&err));
                break;
            }
        }
    }

    let local_paths: Vec<PathBuf> = report
        .trashed
        .iter()
        .filter_map(|loc| match loc {
            Location::Local(p) => Some(p.clone()),
            Location::Remote { .. } => None,
        })
        .collect();
    report.undo_targets = find_trashed(&local_paths);
    report
}

/// Applies a [`TrashReport`] to `state`, updating selection, listing, undo stack, and status.
pub fn apply_trash_report(state: &mut AppState, report: TrashReport) -> TrashOutcome {
    if !report.trashed.is_empty() {
        state.undo_stack.record_trashed(report.undo_targets);
        state.mark_recent_deletions(report.trashed.iter().cloned());
        for loc in &report.trashed {
            state.selection.deselect(loc);
        }
        state.reload_entries();
    }

    if let Some(err) = report.error {
        let msg = format!("Failed to move to trash: {}", err);
        state.set_error(msg.clone());
        return TrashOutcome::Failed(msg);
    }

    if !report.unavailable.is_empty() {
        return TrashOutcome::Unavailable(report.unavailable);
    }

    state.set_completion_status(format!("Moved {} item(s) to trash", report.trashed.len()));
    TrashOutcome::Trashed(report.trashed.len())
}

/// Moves `locations` to the system trash via `state.backend_for`, reporting unavailable vs generic
/// errors cleanly. Never offers permanent deletion on generic errors.
pub fn execute_trash_locations(state: &mut AppState, locations: &[Location]) -> TrashOutcome {
    if locations.is_empty() {
        return TrashOutcome::Trashed(0);
    }
    let mut items = Vec::with_capacity(locations.len());
    for loc in locations {
        let Some(backend) = state.backend_for(loc) else {
            let msg = "Failed to move to trash: server is not connected".to_string();
            state.set_error(msg.clone());
            return TrashOutcome::Failed(msg);
        };
        items.push((loc.clone(), backend));
    }
    let report = trash_locations_on_backends(&items);
    apply_trash_report(state, report)
}

/// Moves local entries to the system trash, updates state listing, and records into undo stack.
/// Refuses to offer permanent delete on failure.
pub fn execute_trash(state: &mut AppState, paths: &[PathBuf]) -> Result<usize, String> {
    let locs: Vec<Location> = paths.iter().cloned().map(Location::Local).collect();
    match execute_trash_locations(state, &locs) {
        TrashOutcome::Trashed(n) => Ok(n),
        TrashOutcome::Unavailable(unavailable) => {
            let msg = format!(
                "Failed to move to trash: no trash available for {}",
                unavailable
                    .first()
                    .map(location_display_name)
                    .unwrap_or_default()
            );
            state.set_error(msg.clone());
            Err(msg)
        }
        TrashOutcome::Failed(msg) => Err(msg),
    }
}

/// Result of permanently deleting locations off the UI thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteReport {
    pub deleted: Vec<Location>,
    pub error: Option<String>,
}

/// Permanently deletes each `(location, backend)` pair using explicit [`Confirmed`] proof.
pub fn delete_locations_permanently_with_backends(
    items: &[(Location, Arc<dyn Backend>)],
    confirmed: Confirmed,
) -> DeleteReport {
    let mut report = DeleteReport {
        deleted: Vec::new(),
        error: None,
    };

    for (loc, backend) in items {
        match backend.delete_permanently(loc, confirmed) {
            Ok(()) => report.deleted.push(loc.clone()),
            Err(err) => {
                report.error = Some(describe_backend_error(&err));
                break;
            }
        }
    }

    report
}

/// Applies a [`DeleteReport`] to `state`, updating selection, listing, and status.
pub fn apply_delete_report(state: &mut AppState, report: DeleteReport) -> Result<usize, String> {
    if !report.deleted.is_empty() {
        state.undo_stack.record_permanent_delete();
        state.mark_recent_deletions(report.deleted.iter().cloned());
        for loc in &report.deleted {
            state.selection.deselect(loc);
        }
        state.reload_entries();
    }

    if let Some(err) = report.error {
        let msg = format!("Failed to delete permanently: {}", err);
        state.set_error(msg.clone());
        Err(msg)
    } else {
        state.set_completion_status(format!(
            "Permanently deleted {} item(s)",
            report.deleted.len()
        ));
        Ok(report.deleted.len())
    }
}

/// Permanently deletes local or remote locations using explicit [`Confirmed`] proof from the UI.
pub fn execute_permanent_delete_locations(
    state: &mut AppState,
    locations: &[Location],
    confirmed: Confirmed,
) -> Result<usize, String> {
    if locations.is_empty() {
        return Ok(0);
    }
    let mut items = Vec::with_capacity(locations.len());
    for loc in locations {
        let Some(backend) = state.backend_for(loc) else {
            let msg = "Failed to delete permanently: server is not connected".to_string();
            state.set_error(msg.clone());
            return Err(msg);
        };
        items.push((loc.clone(), backend));
    }
    let report = delete_locations_permanently_with_backends(&items, confirmed);
    apply_delete_report(state, report)
}

/// Legacy test-compatibility shim for deleting local paths permanently.
/// Interactive callers must go through [`crate::views::DialogsView`] so [`Confirmed::user_confirmed`]
/// is only constructed by the confirmation button.
pub fn execute_permanent_delete(state: &mut AppState, paths: &[PathBuf]) -> Result<usize, String> {
    let locs: Vec<Location> = paths.iter().cloned().map(Location::Local).collect();
    execute_permanent_delete_locations(state, &locs, Confirmed::user_confirmed())
}

/// Outcome of attempting to restore selected trash items.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestoreTrashOutcome {
    Restored(usize),
    Conflict {
        item_name: String,
        destination: PathBuf,
    },
    Failed(String),
}

/// Formats a restore-conflict error showing both the trashed item name and destination path.
pub fn format_restore_conflict_message(item_name: &str, destination: &Path) -> String {
    format!(
        "Cannot restore '{}': '{}' already exists",
        item_name,
        destination.display()
    )
}

/// Restores `items` from the system trash without modifying [`AppState`].
pub fn restore_trash_items_op(items: &[TrashItem]) -> RestoreTrashOutcome {
    if items.is_empty() {
        return RestoreTrashOutcome::Restored(0);
    }
    match restore_trash_items(items) {
        Ok(()) => RestoreTrashOutcome::Restored(items.len()),
        Err(err) => {
            if let Some(conflict) = restore_conflict(&err) {
                RestoreTrashOutcome::Conflict {
                    item_name: conflict.item_name.to_string_lossy().into_owned(),
                    destination: conflict.destination.clone(),
                }
            } else {
                RestoreTrashOutcome::Failed(err.to_string())
            }
        }
    }
}

/// Applies a [`RestoreTrashOutcome`] to `state`, updating trash listing, selection, and status.
pub fn apply_restore_trash_outcome(
    state: &mut AppState,
    attempted_items: &[TrashItem],
    outcome: &RestoreTrashOutcome,
) {
    match outcome {
        RestoreTrashOutcome::Restored(count) => {
            let restored_ids: HashSet<OsString> =
                attempted_items.iter().map(|i| i.id.clone()).collect();
            let remaining: Vec<TrashItem> = state
                .trash_items
                .iter()
                .filter(|item| !restored_ids.contains(&item.id))
                .cloned()
                .collect();
            state.set_trash_items(remaining);
            state.set_completion_status(format!("Restored {count} item(s)"));
            if state.trash_active {
                state.reload_trash();
            }
        }
        RestoreTrashOutcome::Conflict {
            item_name,
            destination,
        } => {
            state.set_status(format_restore_conflict_message(item_name, destination));
        }
        RestoreTrashOutcome::Failed(err) => {
            state.set_error(format!("Failed to restore: {err}"));
        }
    }
}

/// Permanently deletes `items` from the system trash using explicit [`Confirmed`] proof,
/// continuing past individual failures so removable items are still purged.
pub fn purge_trash_items_op(items: &[TrashItem], confirmed: Confirmed) -> PurgeTrashReport {
    purge_trash_items_report(items, confirmed)
}

fn summarize_failed_trash_items(failed: &[PurgeTrashFailure]) -> String {
    const MAX_SHOWN: usize = 2;
    let shown: Vec<String> = failed
        .iter()
        .take(MAX_SHOWN)
        .map(|entry| entry.item.display_name())
        .collect();
    if failed.len() > MAX_SHOWN {
        format!("{}, +{} more", shown.join(", "), failed.len() - MAX_SHOWN)
    } else {
        shown.join(", ")
    }
}

/// Applies the result of emptying/purging trash items to `state`.
pub fn apply_empty_trash_result(
    state: &mut AppState,
    report: PurgeTrashReport,
) -> Result<usize, String> {
    let purged_count = report.purged_ids.len();
    if purged_count > 0 {
        let purged_set: HashSet<&OsString> = report.purged_ids.iter().collect();
        let remaining: Vec<TrashItem> = state
            .trash_items
            .iter()
            .filter(|item| !purged_set.contains(&item.id))
            .cloned()
            .collect();
        state.set_trash_items(remaining);
    }

    if state.trash_active {
        state.reload_trash();
    }

    if report.failed.is_empty() {
        state.set_completion_status(format!(
            "Permanently deleted {purged_count} item(s) from trash"
        ));
        Ok(purged_count)
    } else {
        let names = summarize_failed_trash_items(&report.failed);
        let reason = &report.failed[0].message;
        let msg = if purged_count > 0 {
            format!(
                "Deleted {purged_count} item(s) from trash; could not delete {} ({names}): {reason}",
                report.failed.len()
            )
        } else {
            format!("Failed to empty trash ({names}): {reason}")
        };
        state.set_error(msg.clone());
        Err(msg)
    }
}

/// Executes the top operation of `stack` off the UI thread, returning the updated stack and outcome.
pub fn run_undo_step(mut stack: UndoStack) -> (UndoStack, io::Result<UndoAction>) {
    let outcome = stack.undo();
    (stack, outcome)
}

fn format_undo_error(err: &io::Error) -> String {
    let raw = err.to_string();
    if raw == "nothing to undo" {
        "Nothing to undo".to_string()
    } else {
        raw
    }
}

fn apply_undone_action(state: &mut AppState, action: &UndoAction) -> String {
    match action {
        UndoAction::Rename { from, to, .. } => {
            let from_loc = Location::Local(from.clone());
            let to_loc = Location::Local(to.clone());
            state.selection.deselect(&to_loc);
            if from
                .parent()
                .is_some_and(|p| state.current_location == Location::Local(p.to_path_buf()))
            {
                state.mark_highlighted_insert(from_loc.clone());
            }
            state.reload_entries();
            state.select_location(from_loc);

            let from_name = from
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let msg = format!("Undid rename of '{from_name}'");
            state.set_completion_status(&msg);
            msg
        }
        UndoAction::CreateDir { path } => {
            let loc = Location::Local(path.clone());
            state.selection.deselect(&loc);
            state.reload_entries();

            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let msg = format!("Undid create folder '{name}'");
            state.set_completion_status(&msg);
            msg
        }
        UndoAction::CreateFile { path } => {
            let loc = Location::Local(path.clone());
            state.selection.deselect(&loc);
            state.reload_entries();

            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let msg = format!("Undid create file '{name}'");
            state.set_completion_status(&msg);
            msg
        }
        UndoAction::Copy { entries } => {
            for entry in entries {
                state
                    .selection
                    .deselect(&Location::Local(entry.destination_path.clone()));
            }
            state.reload_entries();

            let msg = "Undid copy operation".to_string();
            state.set_completion_status(&msg);
            msg
        }
        UndoAction::Move { entries } => {
            for entry in entries {
                state
                    .selection
                    .deselect(&Location::Local(entry.current_path.clone()));
            }
            state.reload_entries();
            if let Some(first) = entries.first() {
                let loc = Location::Local(first.original_path.clone());
                if first
                    .original_path
                    .parent()
                    .is_some_and(|p| state.current_location == Location::Local(p.to_path_buf()))
                {
                    state.mark_highlighted_insert(loc.clone());
                }
                state.select_location(loc);
            }

            let msg = "Undid move operation".to_string();
            state.set_completion_status(&msg);
            msg
        }
        UndoAction::Trash { targets } => {
            state.reload_entries();
            if let Some(first) = targets.first() {
                let loc = Location::Local(first.original_path.clone());
                if first
                    .original_path
                    .parent()
                    .is_some_and(|p| state.current_location == Location::Local(p.to_path_buf()))
                {
                    state.mark_highlighted_insert(loc.clone());
                }
                state.select_location(loc);
            }

            let msg = if targets.len() == 1 {
                let name = targets[0]
                    .original_path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                format!("Undid trash of '{name}'")
            } else {
                format!("Undid trash of {} item(s)", targets.len())
            };
            state.set_completion_status(&msg);
            msg
        }
    }
}

/// Applies the result of an undo operation to `state`, updating the stack, listing, selection,
/// and status bar message.
pub fn apply_undo_result(
    state: &mut AppState,
    updated_stack: Option<UndoStack>,
    res: io::Result<UndoAction>,
) -> Result<String, String> {
    match res {
        Ok(action) => {
            if let Some(stack) = updated_stack {
                state.undo_stack = stack;
            }
            Ok(apply_undone_action(state, &action))
        }
        Err(err) => {
            let reason = format_undo_error(&err);
            state.set_error(&reason);
            Err(reason)
        }
    }
}

/// Undoes the last reversible local file operation from the undo stack synchronously.
/// Supports Rename, CreateDir, Copy, Move, and Trash, and reports refusals in `state.status_message`.
pub fn execute_undo(state: &mut AppState) -> Result<String, String> {
    if state.undo_stack.is_empty() {
        let msg = "Nothing to undo".to_string();
        state.set_status(&msg);
        return Err(msg);
    }

    let res = state.undo_stack.undo();
    apply_undo_result(state, None, res)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kwati_core::{EntryMeta, Listing};

    #[test]
    fn the_progress_of_a_transfer_counts_hidden_files() {
        let dir = std::env::temp_dir().join(format!("kwati_hidden_total_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src/docs")).unwrap();
        std::fs::create_dir(dir.join("dest")).unwrap();
        std::fs::write(dir.join("src/docs/a.txt"), "a").unwrap();
        std::fs::write(dir.join("src/docs/.env"), "hidden").unwrap();
        let mut transfer = Transfer::copy(
            [dir.join("src/docs")],
            dir.join("dest"),
            ConflictPolicy::Replace,
        );
        let state = AppState::new(Location::Local(dir.clone()));
        transfer.resolve_backends(&state).unwrap();
        let (done, total) = (AtomicU64::new(0), AtomicU64::new(0));

        let report = run_transfer(&transfer, &done, &total);

        let _ = std::fs::remove_dir_all(&dir);
        assert!(report.error.is_none());
        assert_eq!(done.into_inner(), 7);
        assert_eq!(total.into_inner(), 7);
    }

    /// Local files, with the progress that the job has when each is deleted.
    struct Watched {
        bytes: Arc<[AtomicU64; 2]>,
        seen: Mutex<Vec<[u64; 2]>>,
    }

    impl Backend for Watched {
        fn list(&self, location: &Location) -> Result<Listing, BackendError> {
            LocalBackend::new().list(location)
        }

        fn stat(&self, location: &Location) -> Result<EntryMeta, BackendError> {
            LocalBackend::new().stat(location)
        }

        fn open_read(&self, at: &Location) -> Result<Box<dyn io::Read + Send>, BackendError> {
            LocalBackend::new().open_read(at)
        }

        fn delete_permanently(&self, at: &Location, sure: Confirmed) -> Result<(), BackendError> {
            let bytes = [0, 1].map(|n| self.bytes[n].load(Ordering::Relaxed));
            self.seen.lock().unwrap().push(bytes);
            LocalBackend::new().delete_permanently(at, sure)
        }
    }

    /// The bar would otherwise be full, and the job would look stuck, while a server removes them.
    #[test]
    fn the_progress_of_a_move_goes_on_while_its_sources_are_removed() {
        let dir = std::env::temp_dir().join(format!("kwati_removal_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("dest")).unwrap();
        let sources = ["a", "b"].map(|name| dir.join(name));
        for source in &sources {
            std::fs::write(source, [0; 50]).unwrap();
        }
        let bytes = Arc::new([AtomicU64::new(0), AtomicU64::new(0)]);
        let watched = Arc::new(Watched {
            bytes: bytes.clone(),
            seen: Default::default(),
        });
        let mut transfer = Transfer::moving(sources, dir.join("dest"), ConflictPolicy::Replace)
            .with_source_backend(None, watched.clone())
            .with_dest_backend(Arc::new(LocalBackend::new()));
        transfer.simulate_cross_device = true;

        let report = run_transfer(&transfer, &bytes[0], &bytes[1]);

        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(report.error, None);
        assert_eq!(*watched.seen.lock().unwrap(), [[100, 110], [105, 110]]);
        assert_eq!(bytes[0].load(Ordering::Relaxed), 110);
    }

    #[test]
    fn a_cancelled_move_can_be_undone_for_what_it_moved() {
        let dir = std::env::temp_dir().join(format!("kwati_part_undo_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("dest")).unwrap();
        let sources = ["a", "b", "c"].map(|name| dir.join(name));
        for name in ["b", "c", "dest/a", "dest/b"] {
            std::fs::write(dir.join(name), name).unwrap();
        }
        let arrived = ["a", "b"].map(|name| {
            let to = dir.join("dest").join(name);
            let snapshot = PathSnapshot::capture(&to).unwrap();
            (dir.join(name), to, snapshot)
        });
        let transfer = Transfer::moving(sources, dir.join("dest"), ConflictPolicy::Replace);
        let report = TransferReport {
            outcome: CopyOutcome::Cancelled,
            transferred: 2,
            undo: Some(arrived.into()),
            error: None,
            left: vec![dir.join("b").into()],
        };
        let mut state = AppState::new(Location::Local(dir.clone()));

        finish_transfer(&mut state, 0, &transfer, report).unwrap();
        let undone = execute_undo(&mut state);

        let there = ["a", "b", "c", "dest/a", "dest/b"].map(|name| dir.join(name).exists());
        let _ = std::fs::remove_dir_all(&dir);
        assert!(undone.is_ok(), "{undone:?}");
        assert_eq!(there, [true, true, true, false, true]);
    }
}
