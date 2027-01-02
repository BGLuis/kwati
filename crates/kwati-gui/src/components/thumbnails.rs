//! Bookkeeping for grid thumbnails: which pictures are ready, which are queued, and which are
//! being built in a dedicated low-concurrency worker pool outside GPUI's shared executor.

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::SystemTime;

use futures::channel::{mpsc, oneshot};
use gpui::{
    div, img, px, svg, AnyElement, IntoElement, ParentElement, Pixels, RenderImage, Styled,
};
use image::{Frame, RgbaImage};
use kwati_core::{Entry, FolderPreviewSummary, Location, Settings};

use crate::components::icon::IconName;
use crate::theme::Theme;

/// Ready pictures kept in memory; older ones are evicted first, except those on screen.
pub const MAX_READY_THUMBNAILS: usize = 512;
/// Failed keys kept in memory so broken files are not retried every frame; older ones are evicted
/// first, except those on screen.
pub const MAX_FAILED_THUMBNAILS: usize = 512;
/// Requests waiting for a worker. Past it, the request that would start last is dropped, so work
/// goes to what is on screen now.
pub const MAX_QUEUED_THUMBNAILS: usize = 128;
/// Thumbnails built at the same time in the dedicated worker pool.
pub const MAX_THUMBNAIL_JOBS: usize = 2;

/// Ready folder previews kept in memory; older ones are evicted first, except those on screen.
pub const MAX_READY_FOLDER_PREVIEWS: usize = 512;
/// Failed folder preview keys kept in memory so unreadable folders are not retried every frame;
/// older ones are evicted first, except those on screen.
pub const MAX_FAILED_FOLDER_PREVIEWS: usize = 256;
/// Folder preview requests waiting for a worker; older requests drop first while scrolling.
pub const MAX_QUEUED_FOLDER_PREVIEWS: usize = 64;

struct PoolTask {
    generation: Option<(Arc<AtomicU64>, u64)>,
    run: Box<dyn FnOnce(bool) + Send>,
}

/// Dedicated bounded OS thread pool for CPU-heavy image/SVG/PDF decoding so GPUI's shared
/// `background_executor` stays free for directory listings, file operations, and text previews.
pub struct ThumbnailWorkerPool {
    state: Arc<(Mutex<Vec<PoolTask>>, Condvar)>,
}

impl ThumbnailWorkerPool {
    fn new(workers: usize) -> Self {
        let state = Arc::new((Mutex::new(Vec::<PoolTask>::new()), Condvar::new()));
        for ix in 0..workers.max(1) {
            let shared = Arc::clone(&state);
            let _ = thread::Builder::new()
                .name(format!("kwati-thumbnail-{ix}"))
                .spawn(move || loop {
                    let task = {
                        let (lock, cvar) = &*shared;
                        let mut queue = lock.lock().unwrap_or_else(|e| e.into_inner());
                        while queue.is_empty() {
                            queue = cvar.wait(queue).unwrap_or_else(|e| e.into_inner());
                        }
                        // LIFO: newest visible tiles and active previews run before older ones.
                        queue.pop()
                    };
                    let Some(task) = task else {
                        continue;
                    };
                    let stale = task
                        .generation
                        .as_ref()
                        .is_some_and(|(gen, expected)| gen.load(Ordering::Relaxed) != *expected);
                    (task.run)(stale);
                });
        }
        Self { state }
    }

    fn enqueue(&self, task: PoolTask) {
        let (lock, cvar) = &*self.state;
        let mut queue = lock.lock().unwrap_or_else(|e| e.into_inner());
        if queue.len() >= MAX_QUEUED_THUMBNAILS {
            let dropped = queue.remove(0);
            (dropped.run)(true);
        }
        queue.push(task);
        cvar.notify_one();
    }

    /// Submits a decode job to the dedicated pool. If `generation` mismatches when picked up, the
    /// work closure is skipped and `None` is returned immediately.
    pub fn submit(
        &self,
        generation: Option<(Arc<AtomicU64>, u64)>,
        work: impl FnOnce() -> Option<Arc<RenderImage>> + Send + 'static,
    ) -> oneshot::Receiver<Option<Arc<RenderImage>>> {
        let (tx, rx) = oneshot::channel();
        self.enqueue(PoolTask {
            generation,
            run: Box::new(move |stale| {
                let result = if stale { None } else { work() };
                let _ = tx.send(result);
            }),
        });
        rx
    }

    /// Submits a typed job to the dedicated pool, returning `None` if skipped as stale or
    /// evicted before execution.
    pub fn submit_value<T: Send + 'static>(
        &self,
        generation: Option<(Arc<AtomicU64>, u64)>,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> oneshot::Receiver<Option<T>> {
        let (tx, rx) = oneshot::channel();
        self.enqueue(PoolTask {
            generation,
            run: Box::new(move |stale| {
                let result = if stale { None } else { Some(work()) };
                let _ = tx.send(result);
            }),
        });
        rx
    }
}

/// Shared bounded worker pool for thumbnails and preview image decoding.
pub fn global_thumbnail_pool() -> &'static ThumbnailWorkerPool {
    static POOL: OnceLock<ThumbnailWorkerPool> = OnceLock::new();
    POOL.get_or_init(|| ThumbnailWorkerPool::new(MAX_THUMBNAIL_JOBS))
}

/// Identifies one version of one file: a new modification time or size is a different picture.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ThumbnailKey {
    pub location: Location,
    pub modified: Option<SystemTime>,
    pub size: Option<u64>,
}

impl ThumbnailKey {
    pub fn for_entry(location: Location, entry: &Entry) -> Self {
        Self {
            location,
            modified: entry.modified,
            size: entry.size,
        }
    }
}

/// The settings a cached picture depends on. Any change restarts the builds; any change except the
/// size also drops the pictures.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct ThumbnailPrefs {
    enabled: bool,
    extensions: Vec<String>,
    max_file_size_mb: u32,
    remote_enabled: bool,
    max_px: u32,
}

impl ThumbnailPrefs {
    fn matches(&self, settings: &Settings, max_px: u32) -> bool {
        self.enabled == settings.thumbnails_enabled
            && self.extensions == settings.thumbnail_extensions
            && self.max_file_size_mb == settings.thumbnail_max_file_size_mb
            && self.remote_enabled == settings.thumbnail_remote_enabled
            && self.max_px == max_px
    }

    fn from_settings(settings: &Settings, max_px: u32) -> Self {
        Self {
            enabled: settings.thumbnails_enabled,
            extensions: settings.thumbnail_extensions.clone(),
            max_file_size_mb: settings.thumbnail_max_file_size_mb,
            remote_enabled: settings.thumbnail_remote_enabled,
            max_px,
        }
    }
}

/// A picture to build for the file at `key.location`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThumbnailJob {
    pub key: ThumbnailKey,
    pub generation: u64,
}

/// Place in the queue, first to start first: the newest frame, then request order inside it.
type QueueRank = (Reverse<u64>, u64);

enum Slot {
    Queued(QueueRank),
    Running,
    Failed {
        /// Frame of the last request, or of the failure when it was not requested since.
        last_frame: u64,
    },
}

struct Picture {
    image: Arc<RenderImage>,
    max_px: u32,
    /// Frame of the last request, or of the build when it was not requested since.
    last_frame: u64,
}

/// Thumbnails keyed by file version, with a bounded queue and bounded ready/failure caches.
///
/// `pictures` holds what can be drawn and `slots` the state of the builds. A picture made for a
/// previous size is in both: it stays on screen until its replacement is ready.
#[derive(Default)]
pub struct ThumbnailCache {
    pictures: HashMap<ThumbnailKey, Picture>,
    slots: HashMap<ThumbnailKey, Slot>,
    queue: BTreeMap<QueueRank, ThumbnailKey>,
    ready_order: VecDeque<ThumbnailKey>,
    failed_order: VecDeque<ThumbnailKey>,
    running: usize,
    generation: u64,
    prefs: ThumbnailPrefs,
    evicted: Vec<Arc<RenderImage>>,
    frame: u64,
    requests: u64,
}

impl ThumbnailCache {
    /// Starts a new frame. Its requests start before those of older frames, and
    /// [`finish`](Self::finish) never evicts what it requested: those tiles are on screen, so
    /// they would be requested again on the next frame and rebuilt forever.
    pub fn begin_frame(&mut self) {
        self.frame = self.frame.wrapping_add(1);
    }

    /// Adopts the thumbnail settings, dropping every queued request made under different ones
    /// without losing track of still-running jobs. When only the size changes, pictures of the
    /// previous size stay until each one is replaced; any other change drops them too.
    pub fn sync_settings(&mut self, settings: &Settings, max_px: u32) {
        if self.prefs.matches(settings, max_px) {
            return;
        }
        let only_size_changed = self.prefs.matches(settings, self.prefs.max_px);
        self.prefs = ThumbnailPrefs::from_settings(settings, max_px);
        self.generation = self.generation.wrapping_add(1);
        self.queue.clear();
        self.failed_order.clear();
        self.slots.clear();
        if !only_size_changed {
            self.ready_order.clear();
            self.evicted
                .extend(self.pictures.drain().map(|(_, picture)| picture.image));
        }
    }

    /// Cancels pending queued requests and marks active jobs as stale (e.g. on navigation or
    /// leaving Grid mode) while keeping already-decoded thumbnails and failure entries cached.
    pub fn cancel_pending(&mut self) {
        if self.queue.is_empty() && self.running == 0 {
            return;
        }
        self.generation = self.generation.wrapping_add(1);
        self.queue.clear();
        self.slots
            .retain(|_, slot| matches!(slot, Slot::Failed { .. }));
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn in_flight_count(&self) -> usize {
        self.running
    }

    pub fn max_px(&self) -> u32 {
        self.prefs.max_px
    }

    /// Returns the picture to draw for `key`, of any size, without queuing a new decode job.
    pub fn get_cached(&self, key: &ThumbnailKey) -> Option<Arc<RenderImage>> {
        self.pictures.get(key).map(|picture| picture.image.clone())
    }

    /// The picture to draw for `key`, if there is one. Queues a build when it is missing or was
    /// made for a previous size.
    pub fn get_or_request(&mut self, key: &ThumbnailKey) -> Option<Arc<RenderImage>> {
        let mut shown = None;
        if let Some(picture) = self.pictures.get_mut(key) {
            picture.last_frame = self.frame;
            shown = Some(picture.image.clone());
            if picture.max_px == self.prefs.max_px {
                return shown;
            }
        }
        self.requests = self.requests.wrapping_add(1);
        let rank = (Reverse(self.frame), self.requests);
        match self.slots.get_mut(key) {
            Some(Slot::Queued(old)) => {
                self.queue.remove(old);
                *old = rank;
            }
            Some(Slot::Failed { last_frame }) => {
                *last_frame = self.frame;
                return shown;
            }
            Some(Slot::Running) => return shown,
            None => {
                self.slots.insert(key.clone(), Slot::Queued(rank));
            }
        }
        self.queue.insert(rank, key.clone());
        if self.queue.len() > MAX_QUEUED_THUMBNAILS {
            if let Some((_, dropped)) = self.queue.pop_last() {
                self.slots.remove(&dropped);
            }
        }
        shown
    }

    /// Hands out queued jobs while fewer than [`MAX_THUMBNAIL_JOBS`] run: the newest frame first,
    /// and in request order inside it.
    pub fn start_jobs(&mut self) -> Vec<ThumbnailJob> {
        let mut started = Vec::new();
        while self.running < MAX_THUMBNAIL_JOBS {
            let Some((_, key)) = self.queue.pop_first() else {
                break;
            };
            self.slots.insert(key.clone(), Slot::Running);
            self.running += 1;
            started.push(ThumbnailJob {
                key,
                generation: self.generation,
            });
        }
        started
    }

    /// Records a job's outcome. Always releases the worker slot; returns `true` when the result
    /// belongs to the current generation and updated the cache.
    pub fn finish(&mut self, job: &ThumbnailJob, image: Option<Arc<RenderImage>>) -> bool {
        self.running = self.running.saturating_sub(1);
        if job.generation != self.generation {
            return false;
        }
        let Some(image) = image else {
            self.slots.insert(
                job.key.clone(),
                Slot::Failed {
                    last_frame: self.frame,
                },
            );
            self.failed_order.push_back(job.key.clone());
            self.evict_failures();
            return true;
        };
        self.slots.remove(&job.key);
        let picture = Picture {
            image,
            max_px: self.prefs.max_px,
            last_frame: self.frame,
        };
        if let Some(replaced) = self.pictures.insert(job.key.clone(), picture) {
            self.evicted.push(replaced.image);
            self.ready_order.retain(|key| key != &job.key);
        }
        self.ready_order.push_back(job.key.clone());
        self.evict_pictures();
        true
    }

    fn evict_pictures(&mut self) {
        let Self {
            pictures, frame, ..
        } = self;
        for key in take_oldest_off_screen(&mut self.ready_order, MAX_READY_THUMBNAILS, |key| {
            pictures.get(key).is_some_and(|p| p.last_frame == *frame)
        }) {
            if let Some(picture) = self.pictures.remove(&key) {
                self.evicted.push(picture.image);
            }
        }
    }

    fn evict_failures(&mut self) {
        let Self { slots, frame, .. } = self;
        for key in take_oldest_off_screen(
            &mut self.failed_order,
            MAX_FAILED_THUMBNAILS,
            |key| matches!(slots.get(key), Some(Slot::Failed { last_frame }) if last_frame == frame),
        ) {
            self.slots.remove(&key);
        }
    }

    /// Pictures no longer cached, for the caller to release from the GPU atlas.
    pub fn take_evicted(&mut self) -> Vec<Arc<RenderImage>> {
        std::mem::take(&mut self.evicted)
    }

    /// Pictures held in memory, including those of a previous size not replaced yet.
    pub fn ready_count(&self) -> usize {
        self.pictures.len()
    }

    pub fn queued_count(&self) -> usize {
        self.queue.len()
    }
}

/// Takes out of `order` the oldest keys past `cap`, sparing those on screen.
fn take_oldest_off_screen<K: Clone>(
    order: &mut VecDeque<K>,
    cap: usize,
    on_screen: impl Fn(&K) -> bool,
) -> Vec<K> {
    let mut excess = order.len().saturating_sub(cap);
    let mut taken = Vec::new();
    if excess == 0 {
        return taken;
    }
    order.retain(|key| {
        if excess == 0 || on_screen(key) {
            return true;
        }
        excess -= 1;
        taken.push(key.clone());
        false
    });
    taken
}

/// Identifies one shallow view of a folder: changing modification time, hidden visibility, or
/// light/dark theme produces a new preview key.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FolderPreviewKey {
    pub location: Location,
    pub modified: Option<SystemTime>,
    pub show_hidden: bool,
    pub is_dark: bool,
}

impl FolderPreviewKey {
    pub fn for_entry(location: Location, entry: &Entry, show_hidden: bool, is_dark: bool) -> Self {
        Self {
            location,
            modified: entry.modified,
            show_hidden,
            is_dark,
        }
    }
}

/// A folder preview to inspect and rasterize for `key.location`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderPreviewJob {
    pub key: FolderPreviewKey,
    pub generation: u64,
}

/// Shallow summary, messy-pile image, and per-item thumbnails produced off-thread for a grid
/// folder card.
#[derive(Clone)]
pub struct FolderPreviewData {
    pub summary: FolderPreviewSummary,
    pub pile_image: Option<Arc<RenderImage>>,
    pub item_images: HashMap<PathBuf, Arc<RenderImage>>,
}

fn push_evicted_from(data: FolderPreviewData, evicted: &mut Vec<Arc<RenderImage>>) {
    if let Some(image) = data.pile_image {
        evicted.push(image);
    }
    evicted.extend(data.item_images.into_values());
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct FolderPreviewPrefs {
    enabled: bool,
    remote_enabled: bool,
    width_px: u32,
    height_px: u32,
}

impl FolderPreviewPrefs {
    fn matches(&self, settings: &Settings, width_px: u32, height_px: u32) -> bool {
        self.enabled == settings.thumbnails_enabled
            && self.remote_enabled == settings.thumbnail_remote_enabled
            && self.width_px == width_px
            && self.height_px == height_px
    }

    fn from_settings(settings: &Settings, width_px: u32, height_px: u32) -> Self {
        Self {
            enabled: settings.thumbnails_enabled,
            remote_enabled: settings.thumbnail_remote_enabled,
            width_px,
            height_px,
        }
    }
}

enum FolderSlot {
    Queued,
    Running,
    Failed {
        /// Frame of the last request, or of the failure when it was not requested since.
        last_frame: u64,
    },
}

struct FolderPreview {
    data: FolderPreviewData,
    size_px: (u32, u32),
    /// Frame of the last request, or of the build when it was not requested since.
    last_frame: u64,
}

/// Folder preview states keyed by folder version, hidden flag, and theme, with bounded queue,
/// ready, and failure caches.
///
/// `previews` holds what can be drawn and `slots` the state of the builds, as in
/// [`ThumbnailCache`].
#[derive(Default)]
pub struct FolderPreviewCache {
    previews: HashMap<FolderPreviewKey, FolderPreview>,
    slots: HashMap<FolderPreviewKey, FolderSlot>,
    queue: VecDeque<FolderPreviewJob>,
    ready_order: VecDeque<FolderPreviewKey>,
    failed_order: VecDeque<FolderPreviewKey>,
    running: usize,
    generation: u64,
    prefs: FolderPreviewPrefs,
    evicted: Vec<Arc<RenderImage>>,
    frame: u64,
}

impl FolderPreviewCache {
    /// Starts a new frame. Previews requested from here on are on screen, and
    /// [`finish`](Self::finish) never evicts them: they would be requested again on the next
    /// frame and rebuilt forever.
    pub fn begin_frame(&mut self) {
        self.frame = self.frame.wrapping_add(1);
    }

    /// Adopts thumbnail settings and target canvas dimensions, dropping every queued request made
    /// under different ones without losing track of still-running worker slots. When only the
    /// dimensions change, previews of the previous ones stay until each one is replaced; any other
    /// change drops them too.
    pub fn sync_settings(&mut self, settings: &Settings, width_px: u32, height_px: u32) {
        if self.prefs.matches(settings, width_px, height_px) {
            return;
        }
        let only_size_changed =
            self.prefs
                .matches(settings, self.prefs.width_px, self.prefs.height_px);
        self.prefs = FolderPreviewPrefs::from_settings(settings, width_px, height_px);
        self.generation = self.generation.wrapping_add(1);
        self.queue.clear();
        self.failed_order.clear();
        self.slots.clear();
        if !only_size_changed {
            self.ready_order.clear();
            for (_, preview) in self.previews.drain() {
                push_evicted_from(preview.data, &mut self.evicted);
            }
        }
    }

    /// Cancels pending queued requests and marks in-flight jobs as stale while preserving ready
    /// previews, failure entries, and the real in-flight worker count.
    pub fn cancel_pending(&mut self) {
        if self.queue.is_empty() && self.running == 0 {
            return;
        }
        self.generation = self.generation.wrapping_add(1);
        self.queue.clear();
        self.slots
            .retain(|_, slot| matches!(slot, FolderSlot::Failed { .. }));
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn in_flight_count(&self) -> usize {
        self.running
    }

    pub fn width_px(&self) -> u32 {
        self.prefs.width_px
    }

    pub fn height_px(&self) -> u32 {
        self.prefs.height_px
    }

    /// Returns cached folder preview data, of any size, without queuing a new load.
    pub fn get_cached(&self, key: &FolderPreviewKey) -> Option<FolderPreviewData> {
        self.previews.get(key).map(|preview| preview.data.clone())
    }

    /// The preview to draw for `key`, if there is one. Queues a build once when it is missing or
    /// was made for previous dimensions.
    pub fn get_or_request(&mut self, key: &FolderPreviewKey) -> Option<FolderPreviewData> {
        let mut shown = None;
        if let Some(preview) = self.previews.get_mut(key) {
            preview.last_frame = self.frame;
            shown = Some(preview.data.clone());
            if preview.size_px == (self.prefs.width_px, self.prefs.height_px) {
                return shown;
            }
        }
        match self.slots.get_mut(key) {
            Some(FolderSlot::Failed { last_frame }) => {
                *last_frame = self.frame;
                return shown;
            }
            Some(_) => return shown,
            None => {}
        }
        if self.queue.len() >= MAX_QUEUED_FOLDER_PREVIEWS {
            if let Some(stale) = self.queue.pop_front() {
                self.slots.remove(&stale.key);
            }
        }
        self.slots.insert(key.clone(), FolderSlot::Queued);
        self.queue.push_back(FolderPreviewJob {
            key: key.clone(),
            generation: self.generation,
        });
        shown
    }

    /// Hands out queued folder preview jobs, newest first, while fewer than
    /// [`MAX_THUMBNAIL_JOBS`] run.
    pub fn start_jobs(&mut self) -> Vec<FolderPreviewJob> {
        let mut started = Vec::new();
        while self.running < MAX_THUMBNAIL_JOBS {
            let Some(job) = self.queue.pop_back() else {
                break;
            };
            self.slots.insert(job.key.clone(), FolderSlot::Running);
            self.running += 1;
            started.push(job);
        }
        started
    }

    /// Records a folder preview job's outcome. Always releases the worker slot; returns `true`
    /// when the result belongs to the current generation and updated the cache.
    pub fn finish(&mut self, job: &FolderPreviewJob, data: Option<FolderPreviewData>) -> bool {
        self.running = self.running.saturating_sub(1);
        if job.generation != self.generation {
            return false;
        }
        let Some(data) = data else {
            self.slots.insert(
                job.key.clone(),
                FolderSlot::Failed {
                    last_frame: self.frame,
                },
            );
            self.failed_order.push_back(job.key.clone());
            self.evict_failures();
            return true;
        };
        self.slots.remove(&job.key);
        let preview = FolderPreview {
            data,
            size_px: (self.prefs.width_px, self.prefs.height_px),
            last_frame: self.frame,
        };
        if let Some(replaced) = self.previews.insert(job.key.clone(), preview) {
            push_evicted_from(replaced.data, &mut self.evicted);
            self.ready_order.retain(|key| key != &job.key);
        }
        self.ready_order.push_back(job.key.clone());
        self.evict_previews();
        true
    }

    fn evict_previews(&mut self) {
        let Self {
            previews, frame, ..
        } = self;
        for key in take_oldest_off_screen(&mut self.ready_order, MAX_READY_FOLDER_PREVIEWS, |key| {
            previews.get(key).is_some_and(|p| p.last_frame == *frame)
        }) {
            if let Some(preview) = self.previews.remove(&key) {
                push_evicted_from(preview.data, &mut self.evicted);
            }
        }
    }

    fn evict_failures(&mut self) {
        let Self { slots, frame, .. } = self;
        for key in take_oldest_off_screen(
            &mut self.failed_order,
            MAX_FAILED_FOLDER_PREVIEWS,
            |key| matches!(slots.get(key), Some(FolderSlot::Failed { last_frame }) if last_frame == frame),
        ) {
            self.slots.remove(&key);
        }
    }

    /// Pile images no longer cached, for the caller to release from the GPU atlas.
    pub fn take_evicted(&mut self) -> Vec<Arc<RenderImage>> {
        std::mem::take(&mut self.evicted)
    }

    /// Number of individual item thumbnails cached for a ready folder preview of `location`.
    pub fn ready_item_image_count(&self, location: &Location) -> Option<usize> {
        self.previews
            .iter()
            .find(|(key, _)| &key.location == location)
            .map(|(_, preview)| preview.data.item_images.len())
    }

    pub fn ready_count(&self) -> usize {
        self.ready_order.len()
    }

    pub fn queued_count(&self) -> usize {
        self.queue.len()
    }

    pub fn failed_count(&self) -> usize {
        self.failed_order.len()
    }
}

/// Wraps an RGBA picture for gpui, which draws raster images from BGRA pixels.
pub fn render_image_from_rgba(mut rgba: RgbaImage) -> Arc<RenderImage> {
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Arc::new(RenderImage::new([Frame::new(rgba)]))
}

/// Target decode resolution for application icons shown in "Open With" and Settings lists.
pub const APP_ICON_PX: u32 = 32;
/// Maximum decoded application icons retained per cache to bound memory and `BladeAtlas` pages.
pub const MAX_APP_ICON_CACHE: usize = 256;
const APP_ICON_BATCH_SIZE: usize = 8;

/// Bounded cache of decoded application icons (`Icon=` values from `.desktop` files).
///
/// Entries are not evicted on modal close so reopening a picker reuses the existing GPU atlas
/// pages without churning `BladeAtlas`.
pub struct AppIconCache {
    entries: HashMap<String, Option<Arc<RenderImage>>>,
    order: VecDeque<String>,
    loading: HashSet<String>,
    generation: Arc<AtomicU64>,
}

impl Default for AppIconCache {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            loading: HashSet::new(),
            generation: Arc::new(AtomicU64::new(0)),
        }
    }
}

impl AppIconCache {
    pub fn get(&self, icon_ref: Option<&str>) -> Option<&Arc<RenderImage>> {
        let key = icon_ref?.trim();
        if key.is_empty() {
            return None;
        }
        self.entries.get(key).and_then(Option::as_ref)
    }

    /// Deduplicates `refs`, drops any already cached or in flight, marks the rest as loading, and
    /// returns them in priority order.
    pub fn take_missing(&mut self, refs: impl IntoIterator<Item = Option<String>>) -> Vec<String> {
        let mut out = Vec::new();
        let mut batch_seen = HashSet::new();
        for icon_ref in refs.into_iter().flatten() {
            let key = icon_ref.trim().to_string();
            if key.is_empty()
                || self.entries.contains_key(&key)
                || self.loading.contains(&key)
                || !batch_seen.insert(key.clone())
            {
                continue;
            }
            self.loading.insert(key.clone());
            out.push(key);
        }
        out
    }

    /// Inserts a decoded batch and drops any oldest entries beyond [`MAX_APP_ICON_CACHE`].
    pub fn insert_batch(
        &mut self,
        batch: Vec<(String, Option<Arc<RenderImage>>)>,
        cx: &mut gpui::App,
    ) {
        for (key, image) in batch {
            self.loading.remove(&key);
            if !self.entries.contains_key(&key) {
                self.order.push_back(key.clone());
            }
            self.entries.insert(key, image);
        }
        while self.order.len() > MAX_APP_ICON_CACHE {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(Some(image)) = self.entries.remove(&oldest) {
                cx.drop_image(image, None);
            }
        }
    }

    /// Releases in-flight markers for icons whose loader was cancelled or stopped early.
    pub fn release_loading(&mut self, refs: &[String]) {
        for key in refs {
            self.loading.remove(key);
        }
    }

    /// Advances and returns a cancellation token for a single batch loader.
    pub fn next_generation(&self) -> (Arc<AtomicU64>, u64) {
        let next = self
            .generation
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        (Arc::clone(&self.generation), next)
    }

    /// Decodes `icon_refs` sequentially on a single slot of [`global_thumbnail_pool`] (so large
    /// app lists never evict list/preview thumbnails from the bounded queue) and streams ready
    /// batches of [`APP_ICON_BATCH_SIZE`] icons over the returned channel.
    pub fn decode_batched(
        icon_refs: Vec<String>,
        gen: (Arc<AtomicU64>, u64),
    ) -> mpsc::UnboundedReceiver<Vec<(String, Option<Arc<RenderImage>>)>> {
        let (tx, rx) = mpsc::unbounded();
        let (gen_arc, expected) = gen;
        drop(global_thumbnail_pool().submit_value(
            Some((Arc::clone(&gen_arc), expected)),
            move || {
                let mut batch = Vec::with_capacity(APP_ICON_BATCH_SIZE);
                for icon_ref in icon_refs {
                    if gen_arc.load(Ordering::Relaxed) != expected || tx.is_closed() {
                        break;
                    }
                    let decoded = kwati_core::thumbnail::generate_app_icon(&icon_ref, APP_ICON_PX)
                        .ok()
                        .map(render_image_from_rgba);
                    batch.push((icon_ref, decoded));
                    if batch.len() >= APP_ICON_BATCH_SIZE
                        && tx.unbounded_send(std::mem::take(&mut batch)).is_err()
                    {
                        break;
                    }
                }
                if !batch.is_empty() && !tx.is_closed() {
                    let _ = tx.unbounded_send(batch);
                }
            },
        ));
        rx
    }
}

/// Renders a fixed-size slot for an application icon, falling back to a muted symbolic icon
/// while loading or when the icon is unavailable.
pub fn render_app_icon_slot(
    image: Option<&Arc<RenderImage>>,
    size_px: Pixels,
    theme: &Theme,
) -> AnyElement {
    let base = div()
        .size(size_px)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .overflow_hidden()
        .rounded(px(3.));
    if let Some(image) = image {
        base.child(img(Arc::clone(image)).size(size_px))
            .into_any_element()
    } else {
        base.child(
            svg()
                .path(IconName::OpenWith.path())
                .size(px(14.))
                .text_color(theme.text_muted),
        )
        .into_any_element()
    }
}
