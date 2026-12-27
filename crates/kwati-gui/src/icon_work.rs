//! Decoding the user's icons on [`global_thumbnail_pool`], which thumbnails and previews share.
//!
//! An icon job reads one file, and only one is in the pool at a time, so icons never hold more
//! than one of its two workers. A full queue drops its oldest job: an icon job is then submitted
//! again, so that nothing the user asked for is lost.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};

use futures::lock::Mutex;
use kwati_core::{
    check_icon_image, icon_set_ids, library_candidates, limit_icon_sets, read_icon_set,
    IconSetEntry, IconSetList, ICON_LIBRARY_DIR, MAX_LIBRARY_IMAGES,
};

use crate::components::thumbnails::global_thumbnail_pool;

/// The turn to use the pool.
#[derive(Clone, Default)]
pub(crate) struct IconLane(Arc<Mutex<()>>);

/// Ready on its second poll, so that whoever waits for the lane gets it before it is taken again.
#[derive(Default)]
struct YieldNow(bool);

impl Future for YieldNow {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.0 {
            return Poll::Ready(());
        }
        self.0 = true;
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}

impl IconLane {
    /// Runs `work` on the pool. `None` only if the pool is gone or `work` panicked.
    pub(crate) async fn run<T: Send + 'static>(
        &self,
        work: impl Fn() -> T + Clone + Send + 'static,
    ) -> Option<T> {
        let result = {
            let _turn = self.0.lock().await;
            loop {
                match global_thumbnail_pool()
                    .submit_value(None, work.clone())
                    .await
                {
                    Ok(Some(result)) => break Some(result),
                    // Dropped by the full queue before it ran.
                    Ok(None) => {}
                    Err(_) => break None,
                }
            }
        };
        YieldNow::default().await;
        result
    }

    /// Why the image at `path` cannot be drawn, if it cannot.
    async fn refusal(&self, path: PathBuf) -> Option<String> {
        self.run(move || check_icon_image(&path))
            .await
            .unwrap_or_else(|| Err("não foi possível verificar".into()))
            .err()
    }

    /// `kwati_core::load_icon_set`, one job for each image.
    pub(crate) async fn load_set(&self, dir: &Path, id: &str) -> IconSetEntry {
        let mut entry = read_icon_set(dir, id);
        if let Ok(set) = &mut entry.file {
            let mut failed = BTreeMap::new();
            for path in set.unchecked_images() {
                if let Some(why) = self.refusal(path.clone()).await {
                    failed.insert(path.clone(), why);
                }
            }
            set.refuse_images(&failed);
        }
        entry
    }

    /// The sets and the library of the `icons` folder `dir`. To be run off the UI thread.
    pub(crate) async fn list(&self, dir: PathBuf) -> (IconSetList, Vec<PathBuf>) {
        let mut sets = Vec::new();
        for id in icon_set_ids(&dir) {
            sets.push(self.load_set(&dir, &id).await);
        }
        let mut library = Vec::new();
        for path in library_candidates(&dir.join(ICON_LIBRARY_DIR)) {
            if library.len() >= MAX_LIBRARY_IMAGES {
                break;
            }
            if self.refusal(path.clone()).await.is_none() {
                library.push(path);
            }
        }
        (limit_icon_sets(sets), library)
    }
}

/// Counts an icon task from its start until it ends or is replaced.
pub(crate) struct PendingIcons(Arc<AtomicUsize>);

impl PendingIcons {
    pub(crate) fn new(count: &Arc<AtomicUsize>) -> Self {
        count.fetch_add(1, Ordering::SeqCst);
        Self(Arc::clone(count))
    }
}

impl Drop for PendingIcons {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}
