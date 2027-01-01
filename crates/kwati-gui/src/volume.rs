//! Questions to the filesystem that may never be answered, asked so that a mount that stopped
//! answering holds neither the UI thread nor a thread of GPUI's shared executor.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::channel::oneshot;
use gpui::BackgroundExecutor;
use kwati_core::{all_local_volumes, call_bounded, is_named_on_network, volume_kind, VolumeKind};

/// How long a question waits while too many others, given up on, are still unanswered. A volume
/// that is only slow answers them in the meantime.
const REFUSAL_PATIENCE: Duration = Duration::from_secs(3);
const REFUSAL_RETRY: Duration = Duration::from_millis(100);

pub type VolumeKindQuery = Arc<dyn Fn(&Path) -> VolumeKind + Send + Sync>;

/// How the volume of a path is found. By default the questions run on the background executor,
/// as a headless test needs; the app asks each one on a thread of its own.
#[derive(Clone, Default)]
pub struct VolumeQueries {
    own_threads: bool,
    kind_override: Option<VolumeKindQuery>,
    network_mount_override: Option<PathBuf>,
}

impl VolumeQueries {
    pub(crate) fn on_own_threads() -> Self {
        Self {
            own_threads: true,
            ..Self::default()
        }
    }

    pub(crate) fn with_kind(query: VolumeKindQuery) -> Self {
        Self {
            own_threads: true,
            kind_override: Some(query),
            ..Self::default()
        }
    }

    pub(crate) fn name_network_mount(&mut self, mount: PathBuf) {
        self.network_mount_override = Some(mount);
    }

    /// Whether the name of `path` alone puts it on the network. Never waits for the volume.
    pub(crate) fn is_named_on_network(&self, path: &Path) -> bool {
        match &self.network_mount_override {
            Some(mount) => path.starts_with(mount),
            None => is_named_on_network(path),
        }
    }

    /// Blocks until the volume of `path` answers.
    pub(crate) fn kind(&self, path: &Path) -> VolumeKind {
        match &self.kind_override {
            Some(query) => query(path),
            None => volume_kind(path),
        }
    }

    /// Whether every path is on a local disk. Blocks until their volumes answer.
    pub(crate) fn all_local(&self, paths: &[&Path]) -> bool {
        match &self.kind_override {
            Some(query) => paths.iter().all(|path| query(path) == VolumeKind::Local),
            None => all_local_volumes(paths),
        }
    }

    /// What `check` finds at `path`. Blocks until its volume answers, also when a test stands for it.
    pub(crate) fn check<T>(&self, path: &Path, check: impl FnOnce(&Path) -> T) -> T {
        if let Some(query) = &self.kind_override {
            query(path);
        }
        check(path)
    }

    /// Runs `question`, which reads something at `path`, and waits for its answer without
    /// holding a thread. Dropping the future gives up on the answer. Fails when too many questions
    /// given up on stay unanswered.
    pub(crate) async fn ask<T: Send + 'static>(
        &self,
        background: &BackgroundExecutor,
        path: PathBuf,
        question: impl FnOnce() -> T + Send + 'static,
    ) -> io::Result<T> {
        self.ask_within(REFUSAL_PATIENCE, background, path, question)
            .await
    }

    /// [`Self::ask`] that waits up to `patience` for the questions given up on to be answered. With
    /// no end to it, dropping the future is what ends the wait.
    pub(crate) async fn ask_within<T: Send + 'static>(
        &self,
        patience: Duration,
        background: &BackgroundExecutor,
        path: PathBuf,
        question: impl FnOnce() -> T + Send + 'static,
    ) -> io::Result<T> {
        let (sender, answer) = oneshot::channel();
        // A refused call never runs its work, which leaves the question for the next try.
        let unasked = Arc::new(Mutex::new(Some((question, sender))));
        let ask = move || {
            let taken = unasked.lock().unwrap_or_else(|e| e.into_inner()).take();
            taken.map(|(question, sender)| (question(), sender))
        };
        let reply = |answered: Option<(T, oneshot::Sender<T>)>| {
            if let Some((found, sender)) = answered {
                let _ = sender.send(found);
            }
        };
        let own_threads = self.own_threads;
        let started = background.now();
        // The call is kept until the answer arrives: dropping it gives up.
        let _call = loop {
            let (path, ask) = (path.clone(), ask.clone());
            let call = background
                .spawn(async move {
                    if own_threads {
                        return call_bounded(&path, ask, reply).map(Some);
                    }
                    reply(ask());
                    Ok(None)
                })
                .await;
            match call {
                Err(err)
                    if err.kind() == io::ErrorKind::ResourceBusy
                        && background.now() - started < patience =>
                {
                    background.timer(REFUSAL_RETRY).await
                }
                call => break call?,
            }
        };
        answer.await.map_err(io::Error::other)
    }
}
