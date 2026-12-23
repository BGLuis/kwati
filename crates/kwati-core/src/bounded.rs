use std::collections::HashMap;
use std::io;
use std::mem::discriminant;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::volume::{call_key, mount_key, served_mount, VolumeKind};
use crate::{list_dir_with_options, ListOptions, Listing};

/// Timed-out listings that may still be running on one mount before new ones there are refused. As
/// many calls of [`call_bounded`] may be left behind there.
pub const DEFAULT_MAX_ABANDONED: usize = 4;

/// The same limits over every mount together. A path that reaches a dead mount through a link
/// counts on its own, because its name does not tell which mount that is. It is high because
/// reaching it refuses every listing, or every question, those of local folders too.
pub const MAX_ABANDONED_TOTAL: usize = 128;

/// Least time for a path that its name does not put on the network to say which volume it is
/// on: a local disk that is asleep takes several seconds to wake.
const DISK_WAKE_TIMEOUT: Duration = Duration::from_secs(30);

/// How long to wait for the volume of `path`, when a listing on the network may take `timeout`.
pub fn volume_timeout(path: &Path, timeout: Duration) -> Duration {
    if served_mount(path).is_some() {
        timeout
    } else {
        timeout.max(DISK_WAKE_TIMEOUT)
    }
}

const RUNNING: u8 = 0;
const DONE: u8 = 1;
const ABANDONED: u8 = 2;

/// Who an abandoned call counts against. Questions of the user interface are given up on at every
/// click, long before any timeout, so they must not use up the calls of listings, which a copy
/// needs to go on.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum CallKey {
    Listing(PathBuf),
    Question(PathBuf),
}

impl CallKey {
    fn mount(&self) -> &Path {
        match self {
            Self::Listing(mount) | Self::Question(mount) => mount,
        }
    }
}

static ABANDONED_CALLS: Mutex<Option<HashMap<CallKey, usize>>> = Mutex::new(None);

/// Abandoned calls still running for `key`, and for every key of its kind together.
fn abandoned(key: &CallKey) -> (usize, usize) {
    let guard = ABANDONED_CALLS.lock().unwrap_or_else(|e| e.into_inner());
    guard.as_ref().map_or((0, 0), |map| {
        (
            map.get(key).copied().unwrap_or(0),
            map.iter()
                .filter(|(other, _)| discriminant(*other) == discriminant(key))
                .map(|(_, count)| count)
                .sum(),
        )
    })
}

/// Moves a call from `RUNNING` to `outcome`, or ends an abandoned one, and counts it. Both happen
/// under the lock of the counts, so no reader ever sees a call that answered as abandoned.
fn end_call(state: &AtomicU8, key: &CallKey, outcome: u8) {
    let mut guard = ABANDONED_CALLS.lock().unwrap_or_else(|e| e.into_inner());
    let map = guard.get_or_insert_with(HashMap::new);
    let before = state.load(Ordering::Relaxed);
    if before == RUNNING {
        state.store(outcome, Ordering::Relaxed);
        if outcome == ABANDONED {
            *map.entry(key.clone()).or_insert(0) += 1;
        }
    } else if before == ABANDONED && outcome == DONE {
        state.store(DONE, Ordering::Relaxed);
        if let Some(count) = map.get_mut(key) {
            *count -= 1;
            if *count == 0 {
                map.remove(key);
            }
        }
    }
}

/// Work running on a thread of its own because it may never return. Dropping this before the
/// work ends abandons the thread: it cannot be stopped, and counts against its mount until the
/// filesystem answers.
#[must_use = "dropping the call abandons its thread"]
#[derive(Debug)]
pub struct BoundedCall {
    state: Arc<AtomicU8>,
    key: CallKey,
}

impl Drop for BoundedCall {
    fn drop(&mut self) {
        end_call(&self.state, &self.key, ABANDONED);
    }
}

/// The end of the work on its own thread, reached also when the work panics.
struct WorkerEnd {
    state: Arc<AtomicU8>,
    key: CallKey,
}

impl Drop for WorkerEnd {
    fn drop(&mut self) {
        end_call(&self.state, &self.key, DONE);
    }
}

/// Runs `work`, which reads something at `path`, on a thread of its own, and hands its result to
/// `reply` there. The call has ended by then, so dropping it once `reply` ran abandons nothing.
///
/// Fails at once with [`io::ErrorKind::ResourceBusy`] while too many abandoned calls are still
/// running, see [`DEFAULT_MAX_ABANDONED`] and [`MAX_ABANDONED_TOTAL`].
pub fn call_bounded<T>(
    path: &Path,
    work: impl FnOnce() -> T + Send + 'static,
    reply: impl FnOnce(T) + Send + 'static,
) -> io::Result<BoundedCall> {
    start_call(
        CallKey::Question(call_key(path)),
        DEFAULT_MAX_ABANDONED,
        work,
        reply,
    )
}

/// Whether [`call_bounded`] would refuse a call for `path` now.
pub fn is_call_refused(path: &Path) -> bool {
    check_abandoned(&CallKey::Question(call_key(path)), DEFAULT_MAX_ABANDONED).is_err()
}

fn check_abandoned(key: &CallKey, max_abandoned: usize) -> io::Result<()> {
    let (on_mount, total) = abandoned(key);
    if on_mount >= max_abandoned || total >= MAX_ABANDONED_TOTAL {
        return Err(io::Error::new(
            io::ErrorKind::ResourceBusy,
            format!("too many unresponsive reads on {}", key.mount().display()),
        ));
    }
    Ok(())
}

fn start_call<T>(
    key: CallKey,
    max_abandoned: usize,
    work: impl FnOnce() -> T + Send + 'static,
    reply: impl FnOnce(T) + Send + 'static,
) -> io::Result<BoundedCall> {
    check_abandoned(&key, max_abandoned)?;
    let state = Arc::new(AtomicU8::new(RUNNING));
    let end = WorkerEnd {
        state: Arc::clone(&state),
        key: key.clone(),
    };
    thread::Builder::new()
        .name("kwati-list".into())
        .spawn(move || {
            let end = end;
            let answer = work();
            drop(end);
            reply(answer);
        })?;
    Ok(BoundedCall { state, key })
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
    let call = start_call(
        CallKey::Listing(mount),
        max_abandoned,
        move || work(&worker_path),
        move |answer| {
            let _ = sender.send(answer);
        },
    )?;
    let answer = receiver.recv_timeout(timeout).ok();
    answer.or_else(|| give_up(call, &receiver)).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::TimedOut,
            format!("listing {} timed out after {timeout:?}", path.display()),
        )
    })
}

/// Abandons `call`, unless its work ended just in time and is handing over its result now.
fn give_up<T>(call: BoundedCall, answer: &mpsc::Receiver<T>) -> Option<T> {
    let state = Arc::clone(&call.state);
    drop(call);
    if state.load(Ordering::Relaxed) == DONE {
        answer.recv().ok()
    } else {
        None
    }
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
/// mount that stopped answering, not even that question returns. The listing then has all of
/// `timeout`: a disk that took long to wake is awake by now.
#[doc(hidden)]
pub fn list_dir_finding_volume(
    path: &Path,
    volume_timeout: Duration,
    timeout: Duration,
    options: ListOptions,
    kind: impl FnOnce(&Path) -> VolumeKind + Send + 'static,
) -> io::Result<Listing> {
    let kind = wait_bounded(
        path,
        call_key(path),
        volume_timeout,
        DEFAULT_MAX_ABANDONED,
        kind,
    )?;
    list_dir_on_volume(path, kind, timeout, options)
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
        call_key(path),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_on_its_way_at_the_limit_is_used() {
        let (sender, answer) = mpsc::channel();
        let (ended, has_ended) = mpsc::channel();
        let call = start_call(
            CallKey::Listing("mount_at_the_limit".into()),
            1,
            || "listed",
            move |result| {
                ended.send(()).unwrap();
                thread::sleep(Duration::from_millis(100));
                sender.send(result).unwrap();
            },
        )
        .unwrap();
        has_ended.recv().unwrap();

        assert_eq!(give_up(call, &answer), Some("listed"));
    }
}
