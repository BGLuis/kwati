//! Background archive extraction and compression actions.
//!
//! Heavy archive work runs on a dedicated bounded OS thread pool (`kwati-archive-*`) so GPUI's
//! shared `background_executor` and `global_thumbnail_pool()` remain responsive for directory
//! listings, previews, and thumbnails.

use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;

use futures::channel::oneshot;
use kwati_core::{
    compress_entries, extract_archive, ArchiveError, ArchiveFormat, CompressOptions,
    ConflictPolicy, CopyOutcome, ExtractOptions, Location,
};

use crate::actions::operations::{next_job_id, register_job_cancel, unregister_job_cancel};
use crate::state::{AppState, ArchivePasswordPrompt, JobKind, JobStatus};

/// Maximum archive jobs running concurrently in the dedicated pool.
pub const MAX_ARCHIVE_JOBS: usize = 2;

type BoxedTask = Box<dyn FnOnce() + Send>;

struct ArchiveWorkerPool {
    state: Arc<(Mutex<VecDeque<BoxedTask>>, Condvar)>,
}

impl ArchiveWorkerPool {
    fn new(workers: usize) -> Self {
        let state = Arc::new((Mutex::new(VecDeque::<BoxedTask>::new()), Condvar::new()));
        for ix in 0..workers.max(1) {
            let shared = Arc::clone(&state);
            let _ = thread::Builder::new()
                .name(format!("kwati-archive-{ix}"))
                .spawn(move || loop {
                    let task = {
                        let (lock, cvar) = &*shared;
                        let mut queue = lock.lock().unwrap_or_else(|e| e.into_inner());
                        while queue.is_empty() {
                            queue = cvar.wait(queue).unwrap_or_else(|e| e.into_inner());
                        }
                        queue.pop_front()
                    };
                    if let Some(task) = task {
                        task();
                    }
                });
        }
        Self { state }
    }

    fn submit<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> oneshot::Receiver<Result<T, String>> {
        let (tx, rx) = oneshot::channel();
        let task: BoxedTask = Box::new(move || {
            let result = catch_unwind(AssertUnwindSafe(work))
                .map_err(|_| "erro interno inesperado ao processar o arquivo".to_string());
            let _ = tx.send(result);
        });
        let (lock, cvar) = &*self.state;
        let mut queue = lock.lock().unwrap_or_else(|e| e.into_inner());
        queue.push_back(task);
        cvar.notify_one();
        rx
    }
}

fn global_archive_pool() -> &'static ArchiveWorkerPool {
    static POOL: OnceLock<ArchiveWorkerPool> = OnceLock::new();
    POOL.get_or_init(|| ArchiveWorkerPool::new(MAX_ARCHIVE_JOBS))
}

fn file_display_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

fn format_extract_error(err: &ArchiveError) -> String {
    match err {
        ArchiveError::PasswordRequired => "Este arquivo é protegido por senha.".to_string(),
        ArchiveError::InvalidPassword => "Senha incorreta. Tente novamente.".to_string(),
        ArchiveError::ToolMissing { format, searched } => {
            if *format == ArchiveFormat::Rar {
                if searched.is_empty() {
                    "Para extrair arquivos .rar, instale unrar, 7z ou bsdtar.".to_string()
                } else {
                    format!(
                        "Para extrair arquivos .rar, instale unrar, 7z ou bsdtar (procurado: {}).",
                        searched.join(", ")
                    )
                }
            } else {
                format!(
                    "Ferramenta externa necessária para extrair {} não encontrada.",
                    format.label()
                )
            }
        }
        ArchiveError::UnsafePath { path, reason } => {
            format!("Extração bloqueada por caminho inseguro ({path}: {reason}).")
        }
        ArchiveError::LimitExceeded { kind, limit, .. } => {
            format!("Extração interrompida: limite de segurança excedido ({kind}, máx. {limit}).")
        }
        ArchiveError::UnsupportedFormat(_) => {
            "Formato de arquivo compactado não suportado.".to_string()
        }
        other => format!("Falha ao extrair: {other}"),
    }
}

fn format_compress_error(err: &ArchiveError) -> String {
    match err {
        ArchiveError::CannotCompressFormat(_) => {
            "Não é possível compactar neste formato.".to_string()
        }
        ArchiveError::InvalidInput(reason) => format!("Falha ao compactar: {reason}"),
        ArchiveError::UnsupportedFormat(_) => "Formato de compactação não suportado.".to_string(),
        other => format!("Falha ao compactar: {other}"),
    }
}

fn sync_job_progress(state: &mut AppState, job_id: u64, processed: &AtomicU64, total: &AtomicU64) {
    let bytes_processed = processed.load(Ordering::Relaxed);
    let bytes_total = total.load(Ordering::Relaxed);
    if let Some(job) = state.active_jobs.iter_mut().find(|j| j.id == job_id) {
        if bytes_total > 0 {
            job.bytes_total = bytes_total;
        }
        job.update_progress(bytes_processed);
    }
}

fn finish_extract(
    state: &mut AppState,
    job_id: u64,
    archive: PathBuf,
    dest_dir: PathBuf,
    policy: ConflictPolicy,
    select_target: Option<PathBuf>,
    result: Option<Result<Result<CopyOutcome, ArchiveError>, String>>,
) {
    unregister_job_cancel(job_id);
    let archive_name = file_display_name(&archive);

    let outcome = match result {
        None => {
            state.remove_job(job_id);
            state.set_status("Falha ao extrair: a tarefa foi interrompida inesperadamente.");
            return;
        }
        Some(Err(panic_msg)) => {
            state.remove_job(job_id);
            state.set_status(format!("Falha ao extrair: {panic_msg}"));
            return;
        }
        Some(Ok(Err(err))) if err.is_password_error() => {
            state.remove_job(job_id);
            state.archive_password_prompt = Some(ArchivePasswordPrompt {
                archive,
                dest_dir,
                policy,
                select_target,
                error: Some(format_extract_error(&err)),
            });
            return;
        }
        Some(Ok(Err(err))) => {
            state.remove_job(job_id);
            state.set_status(format_extract_error(&err));
            return;
        }
        Some(Ok(Ok(outcome))) => outcome,
    };

    if outcome == CopyOutcome::Cancelled {
        state.remove_job(job_id);
        state.set_status(format!("Extração de \"{archive_name}\" cancelada."));
        return;
    }

    state.complete_job(job_id);
    if let Some(target) = select_target.as_ref() {
        let target_loc = Location::Local(target.clone());
        state.mark_highlighted_insert(target_loc.clone());
        let viewing_parent = target
            .parent()
            .is_some_and(|parent| state.current_location == Location::Local(parent.to_path_buf()));
        state.reload_entries();
        if viewing_parent {
            state.select_location(target_loc);
        }
    } else {
        state.reload_entries();
    }
    state.set_completion_status(format!("Extraído \"{archive_name}\""));
}

fn finish_compress(
    state: &mut AppState,
    job_id: u64,
    output_path: PathBuf,
    result: Option<Result<Result<CopyOutcome, ArchiveError>, String>>,
) {
    unregister_job_cancel(job_id);
    let output_name = file_display_name(&output_path);

    let outcome = match result {
        None => {
            state.remove_job(job_id);
            state.set_status("Falha ao compactar: a tarefa foi interrompida inesperadamente.");
            return;
        }
        Some(Err(panic_msg)) => {
            state.remove_job(job_id);
            state.set_status(format!("Falha ao compactar: {panic_msg}"));
            return;
        }
        Some(Ok(Err(err))) => {
            state.remove_job(job_id);
            state.set_status(format_compress_error(&err));
            return;
        }
        Some(Ok(Ok(outcome))) => outcome,
    };

    if outcome == CopyOutcome::Cancelled {
        state.remove_job(job_id);
        state.set_status(format!("Compactação de \"{output_name}\" cancelada."));
        return;
    }

    state.complete_job(job_id);
    let target_loc = Location::Local(output_path.clone());
    let viewing_parent = output_path
        .parent()
        .is_some_and(|parent| state.current_location == Location::Local(parent.to_path_buf()));
    state.mark_highlighted_insert(target_loc.clone());
    state.reload_entries();
    if viewing_parent {
        state.select_location(target_loc);
    }
    state.set_completion_status(format!("Compactado em \"{output_name}\""));
}

/// Starts extracting `archive` into `dest_dir` on the dedicated archive worker pool (or inline
/// in headless tests without an attached GPUI foreground).
pub fn start_extract(
    state: &mut AppState,
    archive: PathBuf,
    dest_dir: PathBuf,
    policy: ConflictPolicy,
    password: Option<String>,
    select_target: Option<PathBuf>,
) -> u64 {
    let job_id = next_job_id();
    let cancel = Arc::new(AtomicBool::new(false));
    register_job_cancel(job_id, Arc::clone(&cancel));

    let title = format!("Extraindo \"{}\"", file_display_name(&archive));
    state.add_job(JobStatus::new(job_id, title, JobKind::Extract, 0));

    let bytes_processed = Arc::new(AtomicU64::new(0));
    let bytes_total = Arc::new(AtomicU64::new(0));
    let processed_worker = Arc::clone(&bytes_processed);
    let total_worker = Arc::clone(&bytes_total);

    let archive_worker = archive.clone();
    let dest_worker = dest_dir.clone();
    let mut options = ExtractOptions::new(policy, cancel);
    options.password = password;

    let run = move || {
        extract_archive(&archive_worker, &dest_worker, &options, &mut |progress| {
            processed_worker.store(progress.bytes_done, Ordering::Relaxed);
            total_worker.store(progress.bytes_total, Ordering::Relaxed);
        })
    };

    if !state.has_foreground() {
        let result = catch_unwind(AssertUnwindSafe(run))
            .map_err(|_| "erro interno inesperado ao processar o arquivo".to_string());
        finish_extract(
            state,
            job_id,
            archive,
            dest_dir,
            policy,
            select_target,
            Some(result),
        );
        return job_id;
    }

    let rx = global_archive_pool().submit(run);
    state.track_job(
        rx,
        move |state| sync_job_progress(state, job_id, &bytes_processed, &bytes_total),
        move |state, result| {
            finish_extract(
                state,
                job_id,
                archive,
                dest_dir,
                policy,
                select_target,
                result,
            );
        },
    );
    job_id
}

/// Starts compressing `sources` into `output_path` on the dedicated archive worker pool (or
/// inline in headless tests without an attached GPUI foreground).
pub fn start_compress(
    state: &mut AppState,
    sources: Vec<PathBuf>,
    output_path: PathBuf,
    format: ArchiveFormat,
    password: Option<String>,
) -> u64 {
    let job_id = next_job_id();
    let cancel = Arc::new(AtomicBool::new(false));
    register_job_cancel(job_id, Arc::clone(&cancel));

    let title = format!("Compactando \"{}\"", file_display_name(&output_path));
    state.add_job(JobStatus::new(job_id, title, JobKind::Compress, 0));

    let bytes_processed = Arc::new(AtomicU64::new(0));
    let bytes_total = Arc::new(AtomicU64::new(0));
    let processed_worker = Arc::clone(&bytes_processed);
    let total_worker = Arc::clone(&bytes_total);

    let output_worker = output_path.clone();
    let mut options = CompressOptions::new(format, cancel);
    options.password = password;

    let run = move || {
        compress_entries(&sources, &output_worker, &options, &mut |progress| {
            processed_worker.store(progress.bytes_done, Ordering::Relaxed);
            total_worker.store(progress.bytes_total, Ordering::Relaxed);
        })
    };

    if !state.has_foreground() {
        let result = catch_unwind(AssertUnwindSafe(run))
            .map_err(|_| "erro interno inesperado ao processar o arquivo".to_string());
        finish_compress(state, job_id, output_path, Some(result));
        return job_id;
    }

    let rx = global_archive_pool().submit(run);
    state.track_job(
        rx,
        move |state| sync_job_progress(state, job_id, &bytes_processed, &bytes_total),
        move |state, result| finish_compress(state, job_id, output_path, result),
    );
    job_id
}
