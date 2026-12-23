//! The watcher of the open folder, on a thread of its own: on a network mount, starting one looks
//! at every file in the folder, and stopping one waits for the look in progress to end.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, SystemTime};

use futures::channel::mpsc::{unbounded, UnboundedReceiver, UnboundedSender};
use gpui::BackgroundExecutor;
use kwati_core::{
    call_key, volume_kind, DirWatcher, VolumeKind, DEFAULT_MAX_ABANDONED, MAX_ABANDONED_TOTAL,
};

const CHANGE_WINDOW: Duration = Duration::from_millis(50);
const POLL_INTERVAL: Duration = Duration::from_secs(5);
const REFUSAL_RETRY: Duration = Duration::from_millis(500);
const RELEASE_TIMEOUT: Duration = Duration::from_secs(5);

/// Starts watching a folder, until the value it returns is dropped. Both may block.
pub type WatcherFactory =
    Arc<dyn Fn(&Path, VolumeKind, Box<dyn FnMut() + Send>) -> Option<Box<dyn Send>> + Send + Sync>;

pub(crate) enum WatchEvent {
    /// Every change from here on is reported. Carries the folder's own modification time, read
    /// after the watcher started, which tells whether something changed before. `None` if the
    /// watcher had to wait for a thread: the folder went unwatched for too long to rely on it.
    Ready(Option<SystemTime>),
    Changed,
}

/// The threads that watch folders, each until it is told to stop and then for as long as its
/// folder takes to let go.
///
/// They have the limits of [`kwati_core::call_bounded`] but count apart from its calls, as the
/// listings do: a few folders of a slow share just left must not keep the next one from opening.
#[derive(Clone)]
pub(crate) struct FolderWatchers {
    create: WatcherFactory,
    held: Arc<HeldFolders>,
    pub(crate) release_timeout: Duration,
}

#[derive(Default)]
struct HeldFolders {
    folders: Mutex<Vec<HeldFolder>>,
    released: Condvar,
}

#[derive(Clone, PartialEq)]
struct HeldFolder {
    mount: PathBuf,
    path: PathBuf,
}

/// Keeps a folder among the held ones until dropped.
struct Hold {
    held: Arc<HeldFolders>,
    folder: HeldFolder,
}

struct Watch {
    folder: PathBuf,
    kind: VolumeKind,
    stopped: mpsc::Receiver<()>,
    events: UnboundedSender<WatchEvent>,
    waited: bool,
}

impl Default for FolderWatchers {
    fn default() -> Self {
        Self::with_factory(Arc::new(|folder, kind, on_change| {
            Some(Box::new(start_watcher(folder, kind, on_change)?))
        }))
    }
}

/// Watches `folder`, which was on a volume of `kind` before it was listed.
fn start_watcher(
    folder: &Path,
    kind: VolumeKind,
    on_change: Box<dyn FnMut() + Send>,
) -> Option<DirWatcher> {
    let kind = kind_once_listed(folder, kind);
    DirWatcher::new_with_volume_kind(folder, kind, CHANGE_WINDOW, POLL_INTERVAL, on_change).ok()
}

/// The volume of `folder`, which was of `kind` before it was listed. A share that is mounted on
/// demand counts as local until the listing mounts it, and native events never tell what other
/// machines change there.
fn kind_once_listed(folder: &Path, kind: VolumeKind) -> VolumeKind {
    match kind {
        VolumeKind::Local => volume_kind(folder),
        VolumeKind::Network | VolumeKind::Unknown => kind,
    }
}

impl FolderWatchers {
    pub(crate) fn with_factory(create: WatcherFactory) -> Self {
        Self {
            create,
            held: Arc::default(),
            release_timeout: RELEASE_TIMEOUT,
        }
    }

    /// Watches `folder` until the sender of `stopped` is dropped. Waits first while too many
    /// watchers of its mount have not let go yet. The events end if the watcher cannot start.
    pub(crate) async fn watch(
        &self,
        background: &BackgroundExecutor,
        folder: PathBuf,
        kind: VolumeKind,
        stopped: mpsc::Receiver<()>,
    ) -> UnboundedReceiver<WatchEvent> {
        let (events, received) = unbounded();
        let mut watch = Watch {
            folder,
            kind,
            stopped,
            events,
            waited: false,
        };
        loop {
            let watchers = self.clone();
            match background.spawn(async move { watchers.start(watch) }).await {
                Ok(()) => return received,
                Err(refused) => {
                    watch = Watch {
                        waited: true,
                        ..refused
                    }
                }
            }
            background.timer(REFUSAL_RETRY).await;
        }
    }

    fn start(&self, watch: Watch) -> Result<(), Watch> {
        let folder = HeldFolder {
            mount: call_key(&watch.folder),
            path: watch.folder.clone(),
        };
        let Some(hold) = HeldFolders::hold(&self.held, folder) else {
            return Err(watch);
        };
        let create = Arc::clone(&self.create);
        // A thread that cannot be spawned drops `watch`, which ends its events.
        let _ = thread::Builder::new()
            .name("kwati-watch".into())
            .spawn(move || {
                watch.run(&create);
                drop(hold);
            });
        Ok(())
    }

    /// Blocks until every watcher told to stop has let go of the folders under `root`, or for as
    /// long as an eject may wait before it tries anyway.
    pub(crate) fn wait_released(&self, root: &Path) {
        let _ = self.held.released.wait_timeout_while(
            self.held.lock(),
            self.release_timeout,
            |folders| folders.iter().any(|folder| folder.path.starts_with(root)),
        );
    }
}

impl HeldFolders {
    fn lock(&self) -> MutexGuard<'_, Vec<HeldFolder>> {
        self.folders.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn hold(held: &Arc<Self>, folder: HeldFolder) -> Option<Hold> {
        let mut folders = held.lock();
        let on_mount = folders.iter().filter(|f| f.mount == folder.mount).count();
        if on_mount >= DEFAULT_MAX_ABANDONED || folders.len() >= MAX_ABANDONED_TOTAL {
            return None;
        }
        folders.push(folder.clone());
        Some(Hold {
            held: Arc::clone(held),
            folder,
        })
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        let mut folders = self.held.lock();
        if let Some(ix) = folders.iter().position(|folder| *folder == self.folder) {
            folders.swap_remove(ix);
        }
        self.held.released.notify_all();
    }
}

impl Watch {
    fn run(self, create: &WatcherFactory) {
        if self.stopped.try_recv() == Err(mpsc::TryRecvError::Disconnected) {
            return;
        }
        let changes = self.events.clone();
        let on_change = Box::new(move || {
            let _ = changes.unbounded_send(WatchEvent::Changed);
        });
        let Some(_watcher) = create(&self.folder, self.kind, on_change) else {
            return;
        };
        let modified = (!self.waited)
            .then(|| fs::metadata(&self.folder).and_then(|folder| folder.modified()))
            .and_then(Result::ok);
        let _ = self.events.unbounded_send(WatchEvent::Ready(modified));
        let _ = self.stopped.recv();
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn a_folder_found_local_is_checked_again_before_it_is_watched() {
        let local = std::env::temp_dir();
        // Nothing tells the volume of a folder that is not there.
        let changed = local.join("kwati_no_such_folder");
        for (folder, before, polls) in [
            (&local, VolumeKind::Local, false),
            (&changed, VolumeKind::Local, true),
            (&local, VolumeKind::Network, true),
        ] {
            let watcher = start_watcher(folder, before, Box::new(|| {}));
            assert_eq!(watcher.map(|watcher| watcher.is_polling()), Some(polls));
        }
    }
}
