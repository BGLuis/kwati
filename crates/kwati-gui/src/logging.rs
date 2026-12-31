use std::backtrace::Backtrace;
use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use std::{env, mem, panic, process, thread};

use env_filter::Filter;
use kwati_core::Local;
use log::{Level, Log, Metadata, Record};

const DEFAULT_FILTERS: &str = "warn,kwati=info";
const MAX_LOG_BYTES: u64 = 1024 * 1024;
const MAX_QUEUED_LINES: usize = 1024;
const FLUSH_TIMEOUT: Duration = Duration::from_millis(500);

/// `<state dir>/kwati/kwati.log`, or the local data dir on platforms without a state dir.
pub fn default_path() -> Option<PathBuf> {
    dirs::state_dir()
        .or_else(dirs::data_local_dir)
        .map(|dir| dir.join("kwati").join("kwati.log"))
}

/// Sends the `log` records selected by `RUST_LOG`, and every panic, to [`default_path`].
pub fn init() {
    let Some(path) = default_path() else {
        return;
    };
    let filters = env::var("RUST_LOG").unwrap_or_else(|_| DEFAULT_FILTERS.into());
    if let Err(err) = init_at(path, &filters) {
        eprintln!("Cannot start the log: {err}");
    }
}

pub fn init_at(path: PathBuf, filters: &str) -> io::Result<()> {
    let queue = Arc::new(Queue::default());
    let writer_queue = Arc::clone(&queue);
    thread::Builder::new()
        .name("kwati-log".into())
        .spawn(move || writer_queue.write_to(&path))?;

    let filter = env_filter::Builder::new().parse(filters).build();
    let max_level = filter.filter();
    log::set_boxed_logger(Box::new(FileLogger {
        filter,
        queue: Arc::clone(&queue),
    }))
    .map_err(io::Error::other)?;
    log::set_max_level(max_level);

    let previous_hook = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        previous_hook(info);
        let backtrace = Backtrace::force_capture();
        let current = thread::current();
        let name = current.name().unwrap_or("<unnamed>");
        queue.push(format_line(
            Level::Error,
            "panic",
            &format_args!("thread '{name}' {info}\n{backtrace}"),
        ));
        // The process may end as soon as the hook returns.
        queue.flush();
    }));
    Ok(())
}

struct FileLogger {
    filter: Filter,
    queue: Arc<Queue>,
}

impl Log for FileLogger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        self.filter.enabled(metadata)
    }

    fn log(&self, record: &Record) {
        if self.filter.matches(record) {
            self.queue
                .push_bounded(format_line(record.level(), record.target(), record.args()));
        }
    }

    fn flush(&self) {
        self.queue.flush();
    }
}

fn format_line(level: Level, target: &str, message: &dyn std::fmt::Display) -> String {
    let time = Local::now().format("%Y-%m-%dT%H:%M:%S%.3f%:z");
    let pid = process::id();
    format!("{time} [{pid}] {level:<5} {target}: {message}\n")
}

/// Hands lines to the writer thread, so that a slow disk never holds the thread that logs.
#[derive(Default)]
struct Queue {
    state: Mutex<QueueState>,
    changed: Condvar,
}

#[derive(Default)]
struct QueueState {
    lines: VecDeque<String>,
    dropped: usize,
    writing: bool,
}

impl Queue {
    fn lock(&self) -> MutexGuard<'_, QueueState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn push(&self, line: String) {
        self.lock().lines.push_back(line);
        self.changed.notify_all();
    }

    fn push_bounded(&self, line: String) {
        let mut state = self.lock();
        if state.lines.len() >= MAX_QUEUED_LINES {
            state.dropped += 1;
            return;
        }
        state.lines.push_back(line);
        drop(state);
        self.changed.notify_all();
    }

    /// Waits for the queued lines to reach the file, for at most [`FLUSH_TIMEOUT`].
    fn flush(&self) {
        let _ = self
            .changed
            .wait_timeout_while(self.lock(), FLUSH_TIMEOUT, |state| {
                state.writing || !state.lines.is_empty()
            });
    }

    fn take_batch(&self) -> String {
        let mut state = self
            .changed
            .wait_while(self.lock(), |state| state.lines.is_empty())
            .unwrap_or_else(PoisonError::into_inner);
        state.writing = true;
        let lines = mem::take(&mut state.lines);
        let dropped = mem::take(&mut state.dropped);
        drop(state);

        let mut batch = String::from_iter(lines);
        if dropped > 0 {
            batch.push_str(&format_line(
                Level::Warn,
                module_path!(),
                &format_args!("{dropped} lines dropped, the log could not keep up"),
            ));
        }
        batch
    }

    fn write_to(&self, path: &Path) {
        if let Some(dir) = path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        loop {
            let batch = self.take_batch();
            let _ = append(path, &batch);
            self.lock().writing = false;
            self.changed.notify_all();
        }
    }
}

// Opens the file for every batch because another Kwatí window may have rotated it.
fn append(path: &Path, text: &str) -> io::Result<()> {
    if fs::metadata(path).is_ok_and(|meta| meta.len() >= MAX_LOG_BYTES) {
        fs::rename(path, rotated_path(path))?;
    }
    private_file_options()
        .append(true)
        .open(path)?
        .write_all(text.as_bytes())
}

pub(crate) fn rotated_path(path: &Path) -> PathBuf {
    path.with_extension("log.old")
}

/// Creates files that other users cannot read: messages can name files and servers.
pub(crate) fn private_file_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_queue_drops_lines_and_says_how_many() {
        let queue = Queue::default();
        for _ in 0..MAX_QUEUED_LINES + 3 {
            queue.push_bounded("line\n".into());
        }

        let batch = queue.take_batch();

        assert_eq!(batch.matches("line\n").count(), MAX_QUEUED_LINES);
        assert!(batch.contains("3 lines dropped"), "{batch}");
    }

    #[test]
    fn log_on_disk_stays_bounded_and_keeps_the_newest_lines() {
        let dir = env::temp_dir().join(format!("kwati_test_log_rotation_{}", process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("kwati.log");
        let chunk = "x".repeat(MAX_LOG_BYTES as usize / 4);

        for _ in 0..20 {
            append(&path, &chunk).unwrap();
        }
        append(&path, "newest").unwrap();

        let total: u64 = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().metadata().unwrap().len())
            .sum();
        assert!(total <= 2 * MAX_LOG_BYTES + chunk.len() as u64, "{total}");
        assert!(fs::read_to_string(&path).unwrap().ends_with("newest"));
        fs::remove_dir_all(&dir).unwrap();
    }
}
