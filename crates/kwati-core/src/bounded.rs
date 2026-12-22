use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::volume::{mount_from_table, mount_key, VolumeKind};
use crate::{list_dir_with_options, ListOptions, Listing};

/// Timed-out listings that may still be running on one mount before new reads there are refused.
pub const DEFAULT_MAX_ABANDONED: usize = 4;

/// The same limit over every mount together. A path that reaches a dead mount through a link
/// counts on its own, because its name does not tell which mount that is. It is high because
/// reaching it refuses every read, those of local folders too.
pub const MAX_ABANDONED_TOTAL: usize = 128;

/// Least time for a path that its name does not put on the network to say which volume it is
/// on: a local disk that is asleep takes several seconds to wake.
const DISK_WAKE_TIMEOUT: Duration = Duration::from_secs(30);

/// How long to wait for the volume of `path`, when a listing on the network may take `timeout`.
pub fn volume_timeout(path: &Path, timeout: Duration) -> Duration {
    if mount_from_table(path) == path {
        timeout.max(DISK_WAKE_TIMEOUT)
    } else {
        timeout
    }
}

const RUNNING: u8 = 0;
const DONE: u8 = 1;
const ABANDONED: u8 = 2;

static ABANDONED_BY_MOUNT: Mutex<Option<HashMap<PathBuf, usize>>> = Mutex::new(None);

fn adjust_abandoned(mount: &Path, up: bool) -> usize {
    let mut guard = ABANDONED_BY_MOUNT.lock().unwrap_or_else(|e| e.into_inner());
    let map = guard.get_or_insert_with(HashMap::new);
    let count = map.entry(mount.to_path_buf()).or_insert(0);
    if up {
        *count += 1;
    } else {
        *count = count.saturating_sub(1);
    }
    let value = *count;
    if value == 0 {
        map.remove(mount);
    }
    value
}

/// Abandoned calls still running on `mount`, and on every mount together.
fn abandoned(mount: &Path) -> (usize, usize) {
    let guard = ABANDONED_BY_MOUNT.lock().unwrap_or_else(|e| e.into_inner());
    guard.as_ref().map_or((0, 0), |map| {
        (
            map.get(mount).copied().unwrap_or(0),
            map.values().copied().sum(),
        )
    })
}

/// Work running on a thread of its own because it may never return. Dropping this before the
/// work ends abandons the thread: it cannot be stopped, and counts against its mount until the
/// filesystem answers.
#[must_use = "dropping the call abandons its thread"]
#[derive(Debug)]
pub struct BoundedCall {
    state: Arc<AtomicU8>,
    mount: PathBuf,
}

impl Drop for BoundedCall {
    fn drop(&mut self) {
        // Count before publishing ABANDONED so the worker never decrements first.
        adjust_abandoned(&self.mount, true);
        let outcome =
            self.state
                .compare_exchange(RUNNING, ABANDONED, Ordering::AcqRel, Ordering::Acquire);
        if outcome.is_err() {
            adjust_abandoned(&self.mount, false);
        }
    }
}

/// Runs `work`, which reads something at `path`, on a thread of its own. `work` hands over its
/// own result, so the caller chooses how to wait for it.
///
/// Fails at once with [`io::ErrorKind::ResourceBusy`] while too many abandoned calls are still
/// running, see [`DEFAULT_MAX_ABANDONED`] and [`MAX_ABANDONED_TOTAL`].
pub fn call_bounded(path: &Path, work: impl FnOnce() + Send + 'static) -> io::Result<BoundedCall> {
    start_call(mount_from_table(path), DEFAULT_MAX_ABANDONED, work)
}

/// Whether [`call_bounded`] would refuse a call for `path` now.
pub fn is_call_refused(path: &Path) -> bool {
    check_abandoned(&mount_from_table(path), DEFAULT_MAX_ABANDONED).is_err()
}

fn check_abandoned(mount: &Path, max_abandoned: usize) -> io::Result<()> {
    let (on_mount, total) = abandoned(mount);
    if on_mount >= max_abandoned || total >= MAX_ABANDONED_TOTAL {
        return Err(io::Error::new(
            io::ErrorKind::ResourceBusy,
            format!("too many unresponsive reads on {}", mount.display()),
        ));
    }
    Ok(())
}

fn start_call(
    mount: PathBuf,
    max_abandoned: usize,
    work: impl FnOnce() + Send + 'static,
) -> io::Result<BoundedCall> {
    check_abandoned(&mount, max_abandoned)?;
    let state = Arc::new(AtomicU8::new(RUNNING));
    let worker_state = Arc::clone(&state);
    let worker_mount = mount.clone();
    thread::Builder::new()
        .name("kwati-list".into())
        .spawn(move || {
            work();
            let outcome =
                worker_state.compare_exchange(RUNNING, DONE, Ordering::AcqRel, Ordering::Acquire);
            if outcome.is_err() {
                adjust_abandoned(&worker_mount, false);
            }
        })?;
    Ok(BoundedCall { state, mount })
}

fn wait_bounded<T: Send + 'static>(
    path: &Path,
    mount: PathBuf,
    timeout: Duration,
    max_abandoned: usize,
    work: impl FnOnce(&Path) -> T + Send + 'static,
) -> io::Result<T> {
    let (sender, receiver) = mpsc::channel();
    let worker_path = path.to_path_buf();
    let call = start_call(mount, max_abandoned, move || {
        let _ = sender.send(work(&worker_path));
    })?;
    let answer = receiver.recv_timeout(timeout);
    drop(call);
    // The work may have finished between the timeout and the drop; its result is waiting.
    answer.or_else(|_| receiver.try_recv()).map_err(|_| {
        io::Error::new(
            io::ErrorKind::TimedOut,
            format!("listing {} timed out after {timeout:?}", path.display()),
        )
    })
}

/// Lists `path`, whose volume is of `kind`: a local disk may take as long as it needs, any
/// other volume fails after `timeout` as in [`list_dir_bounded`].
pub fn list_dir_on_volume(
    path: &Path,
    kind: VolumeKind,
    timeout: Duration,
    options: ListOptions,
) -> io::Result<Listing> {
    match kind {
        VolumeKind::Local => list_dir_with_options(path, &options),
        VolumeKind::Network | VolumeKind::Unknown => {
            list_dir_bounded_with_options(path, timeout, options)
        }
    }
}

/// [`list_dir_on_volume`] that first finds the volume with `kind`, within `volume_timeout`: on a
/// mount that stopped answering, not even that question returns. It counts towards `timeout`.
#[doc(hidden)]
pub fn list_dir_finding_volume(
    path: &Path,
    volume_timeout: Duration,
    timeout: Duration,
    options: ListOptions,
    kind: impl FnOnce(&Path) -> VolumeKind + Send + 'static,
) -> io::Result<Listing> {
    let started = Instant::now();
    let kind = wait_bounded(
        path,
        mount_from_table(path),
        volume_timeout,
        DEFAULT_MAX_ABANDONED,
        kind,
    )?;
    list_dir_on_volume(
        path,
        kind,
        timeout.saturating_sub(started.elapsed()),
        options,
    )
}

/// [`list_dir`] that gives up after `timeout`, so a share that stops answering cannot hang
/// the caller.
///
/// The listing runs on a dedicated thread that cannot be interrupted; when the deadline
/// passes the thread is abandoned and keeps running until the filesystem answers. The call
/// fails with [`io::ErrorKind::TimedOut`] when the deadline passes, and with
/// [`io::ErrorKind::ResourceBusy`] at once while [`DEFAULT_MAX_ABANDONED`] abandoned listings
/// are still running on the same mount.
pub fn list_dir_bounded(path: &Path, timeout: Duration) -> io::Result<Listing> {
    list_dir_bounded_with_options(path, timeout, ListOptions::default())
}

/// [`list_dir_bounded`] with the hidden-file and sort choices of `options`.
pub fn list_dir_bounded_with_options(
    path: &Path,
    timeout: Duration,
    options: ListOptions,
) -> io::Result<Listing> {
    let started = Instant::now();
    let mount = wait_bounded(
        path,
        mount_from_table(path),
        timeout,
        DEFAULT_MAX_ABANDONED,
        mount_key,
    )?;
    list_dir_bounded_with(
        path,
        mount,
        timeout.saturating_sub(started.elapsed()),
        DEFAULT_MAX_ABANDONED,
        move |path| list_dir_with_options(path, &options),
    )
}

/// [`list_dir_bounded`] with the mount key, the abandoned-thread cap and the listing function
/// supplied, so tests can block the listing without a real hung mount.
#[doc(hidden)]
pub fn list_dir_bounded_with(
    path: &Path,
    mount: PathBuf,
    timeout: Duration,
    max_abandoned: usize,
    list: impl Fn(&Path) -> io::Result<Listing> + Send + 'static,
) -> io::Result<Listing> {
    wait_bounded(path, mount, timeout, max_abandoned, list)?
}
