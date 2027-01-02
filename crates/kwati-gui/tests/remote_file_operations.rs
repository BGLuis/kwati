use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::io::{self, Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext};
use kwati_core::{
    Backend, BackendError, Confirmed, ConflictPolicy, CopyOutcome, Entry, EntryKind, EntryMeta,
    Listing, Location, ReconnectingBackend, RetryPolicy, TrashUnavailable,
};
use kwati_gui::actions::operations::{
    cancel_active_job, check_paste_conflict_at, clear_clipboard, copy_locations_to_clipboard,
    cut_locations_to_clipboard, execute_transfer, get_location_clipboard, start_transfer,
    trash_locations_on_backends, Transfer,
};
use kwati_gui::actions::register_keybindings;
use kwati_gui::components::register_text_input_keybindings;
use kwati_gui::state::AppState;
use kwati_gui::views::dialogs::{confirm_delete_message, DialogKind, DialogsView};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrashMode {
    Unavailable,
    GenericError,
    Success,
}

#[derive(Clone)]
struct MemBackend {
    state: Arc<Mutex<MemState>>,
}

type ReadHook = Arc<Mutex<Option<Box<dyn FnOnce() + Send>>>>;

struct MemState {
    dirs: BTreeSet<PathBuf>,
    files: BTreeMap<PathBuf, Vec<u8>>,
    trash_mode: TrashMode,
    delete_calls: usize,
    on_second_read: Option<ReadHook>,
    on_delete: Option<Box<dyn FnMut() -> io::Result<()> + Send>>,
}

impl MemBackend {
    fn new(trash_mode: TrashMode) -> Self {
        let mut dirs = BTreeSet::new();
        dirs.insert(PathBuf::from("/"));
        Self {
            state: Arc::new(Mutex::new(MemState {
                dirs,
                files: BTreeMap::new(),
                trash_mode,
                delete_calls: 0,
                on_second_read: None,
                on_delete: None,
            })),
        }
    }

    fn insert_dir(&self, path: impl AsRef<Path>) {
        let mut st = self.state.lock().unwrap();
        let p = path.as_ref().to_path_buf();
        let mut cur = Some(p.as_path());
        while let Some(d) = cur {
            st.dirs.insert(d.to_path_buf());
            cur = d.parent();
        }
    }

    fn insert_file(&self, path: impl AsRef<Path>, data: Vec<u8>) {
        let p = path.as_ref().to_path_buf();
        if let Some(parent) = p.parent() {
            self.insert_dir(parent);
        }
        self.state.lock().unwrap().files.insert(p, data);
    }

    fn has_file(&self, path: impl AsRef<Path>) -> bool {
        self.state.lock().unwrap().files.contains_key(path.as_ref())
    }

    fn has_dir(&self, path: impl AsRef<Path>) -> bool {
        self.state.lock().unwrap().dirs.contains(path.as_ref())
    }

    fn read_file(&self, path: impl AsRef<Path>) -> Option<Vec<u8>> {
        self.state.lock().unwrap().files.get(path.as_ref()).cloned()
    }

    fn delete_calls(&self) -> usize {
        self.state.lock().unwrap().delete_calls
    }
}

struct MemWriter {
    path: PathBuf,
    buf: Vec<u8>,
    state: Arc<Mutex<MemState>>,
}

impl Write for MemWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.state
            .lock()
            .unwrap()
            .files
            .insert(self.path.clone(), self.buf.clone());
        Ok(())
    }
}

impl Drop for MemWriter {
    fn drop(&mut self) {
        let _ = self.flush();
    }
}

struct PausedReader {
    inner: Cursor<Vec<u8>>,
    first_chunk_sent: bool,
    on_second_read: Option<Box<dyn FnOnce() + Send>>,
}

impl Read for PausedReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if !self.first_chunk_sent {
            self.first_chunk_sent = true;
            let cap = buf.len().min(4096);
            return self.inner.read(&mut buf[..cap]);
        }
        if let Some(cb) = self.on_second_read.take() {
            cb();
        }
        self.inner.read(buf)
    }
}

impl Backend for MemBackend {
    fn list(&self, location: &Location) -> Result<Listing, BackendError> {
        let dir = location.path();
        let st = self.state.lock().unwrap();
        if !st.dirs.contains(dir) {
            return Err(io::Error::new(io::ErrorKind::NotFound, "dir not found").into());
        }
        let mut entries = Vec::new();
        for d in &st.dirs {
            if d != dir && d.parent() == Some(dir) {
                if let Some(name) = d.file_name() {
                    entries.push(Entry::new(OsString::from(name), d.clone(), true));
                }
            }
        }
        for (f, data) in &st.files {
            if f.parent() == Some(dir) {
                if let Some(name) = f.file_name() {
                    entries.push(
                        Entry::new(OsString::from(name), f.clone(), false)
                            .with_size(data.len() as u64),
                    );
                }
            }
        }
        Ok(Listing::new(entries))
    }

    fn stat(&self, location: &Location) -> Result<EntryMeta, BackendError> {
        let path = location.path();
        let st = self.state.lock().unwrap();
        if st.dirs.contains(path) {
            Ok(EntryMeta {
                kind: EntryKind::Dir,
                len: 0,
            })
        } else if let Some(data) = st.files.get(path) {
            Ok(EntryMeta {
                kind: EntryKind::File,
                len: data.len() as u64,
            })
        } else {
            Err(io::Error::new(io::ErrorKind::NotFound, "not found").into())
        }
    }

    fn open_read(&self, location: &Location) -> Result<Box<dyn Read + Send>, BackendError> {
        let st = self.state.lock().unwrap();
        let data = st
            .files
            .get(location.path())
            .cloned()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "file not found"))?;
        let on_second_read = st
            .on_second_read
            .as_ref()
            .and_then(|slot| slot.lock().unwrap().take());
        Ok(Box::new(PausedReader {
            inner: Cursor::new(data),
            first_chunk_sent: false,
            on_second_read,
        }))
    }

    fn open_write(&self, location: &Location) -> Result<Box<dyn Write + Send>, BackendError> {
        let path = location.path().to_path_buf();
        self.state
            .lock()
            .unwrap()
            .files
            .insert(path.clone(), Vec::new());
        Ok(Box::new(MemWriter {
            path,
            buf: Vec::new(),
            state: self.state.clone(),
        }))
    }

    fn rename(&self, from: &Location, to: &Location) -> Result<(), BackendError> {
        let mut st = self.state.lock().unwrap();
        let from_p = from.path();
        let to_p = to.path();
        if let Some(data) = st.files.remove(from_p) {
            st.files.insert(to_p.to_path_buf(), data);
            return Ok(());
        }
        if st.dirs.contains(from_p) {
            let moved_dirs: Vec<PathBuf> = st
                .dirs
                .iter()
                .filter(|d| *d == from_p || d.starts_with(from_p))
                .cloned()
                .collect();
            for d in &moved_dirs {
                st.dirs.remove(d);
            }
            for d in moved_dirs {
                let rel = d.strip_prefix(from_p).unwrap();
                st.dirs.insert(to_p.join(rel));
            }
            let moved_files: Vec<(PathBuf, Vec<u8>)> = st
                .files
                .iter()
                .filter(|(f, _)| f.starts_with(from_p))
                .map(|(f, data)| (f.clone(), data.clone()))
                .collect();
            for (f, _) in &moved_files {
                st.files.remove(f);
            }
            for (f, data) in moved_files {
                let rel = f.strip_prefix(from_p).unwrap();
                st.files.insert(to_p.join(rel), data);
            }
            return Ok(());
        }
        Err(io::Error::new(io::ErrorKind::NotFound, "source not found").into())
    }

    fn create_dir(&self, location: &Location) -> Result<(), BackendError> {
        let mut st = self.state.lock().unwrap();
        let p = location.path().to_path_buf();
        if st.dirs.contains(&p) || st.files.contains_key(&p) {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, "already exists").into());
        }
        st.dirs.insert(p);
        Ok(())
    }

    fn remove_dir(&self, location: &Location) -> Result<(), BackendError> {
        if !self.list(location)?.is_empty() {
            return Err(io::Error::from(io::ErrorKind::DirectoryNotEmpty).into());
        }
        let mut st = self.state.lock().unwrap();
        st.dirs.remove(location.path());
        Ok(())
    }

    fn remove_links(&self, _: &Location, _: &[OsString]) -> Result<Vec<OsString>, BackendError> {
        Ok(Vec::new())
    }

    fn delete_permanently(
        &self,
        location: &Location,
        _confirmed: Confirmed,
    ) -> Result<(), BackendError> {
        let mut st = self.state.lock().unwrap();
        st.delete_calls += 1;
        if let Some(on_delete) = &mut st.on_delete {
            on_delete()?;
        }
        let p = location.path();
        if st.files.remove(p).is_some() {
            return Ok(());
        }
        if st.dirs.contains(p) {
            st.dirs.retain(|d| d != p && !d.starts_with(p));
            st.files.retain(|f, _| !f.starts_with(p));
            return Ok(());
        }
        Err(io::Error::new(io::ErrorKind::NotFound, "not found").into())
    }

    fn trash(&self, location: &Location) -> Result<(), BackendError> {
        let mut st = self.state.lock().unwrap();
        match st.trash_mode {
            TrashMode::Unavailable => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                TrashUnavailable {
                    path: location.path().to_path_buf(),
                },
            )
            .into()),
            TrashMode::GenericError => Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "trash permission denied",
            )
            .into()),
            TrashMode::Success => {
                if st.files.remove(location.path()).is_some() {
                    Ok(())
                } else {
                    Err(io::Error::new(io::ErrorKind::NotFound, "not found").into())
                }
            }
        }
    }
}

/// A server that ignores case, which it does by storing every name in lower case.
struct CaseInsensitive {
    files: MemBackend,
    stats: AtomicUsize,
    cancel_on_stat: Option<Arc<AtomicBool>>,
}

impl CaseInsensitive {
    fn new(files: MemBackend) -> Self {
        Self {
            files,
            stats: AtomicUsize::new(0),
            cancel_on_stat: None,
        }
    }
}

fn lower_case(location: &Location) -> Location {
    Location::Remote {
        profile_id: "srv".into(),
        path: location.path().to_string_lossy().to_lowercase().into(),
    }
}

impl Backend for CaseInsensitive {
    fn list(&self, location: &Location) -> Result<Listing, BackendError> {
        self.files.list(&lower_case(location))
    }

    fn stat(&self, location: &Location) -> Result<EntryMeta, BackendError> {
        self.stats.fetch_add(1, Ordering::Relaxed);
        if let Some(cancel) = &self.cancel_on_stat {
            cancel.store(true, Ordering::Relaxed);
        }
        self.files.stat(&lower_case(location))
    }

    fn open_read(&self, location: &Location) -> Result<Box<dyn Read + Send>, BackendError> {
        self.files.open_read(&lower_case(location))
    }

    fn open_write(&self, location: &Location) -> Result<Box<dyn Write + Send>, BackendError> {
        self.files.open_write(&lower_case(location))
    }

    fn rename(&self, from: &Location, to: &Location) -> Result<(), BackendError> {
        self.files.rename(&lower_case(from), &lower_case(to))
    }

    fn create_dir(&self, location: &Location) -> Result<(), BackendError> {
        self.files.create_dir(&lower_case(location))
    }

    fn remove_dir(&self, location: &Location) -> Result<(), BackendError> {
        self.files.remove_dir(&lower_case(location))
    }

    fn remove_links(&self, _: &Location, _: &[OsString]) -> Result<Vec<OsString>, BackendError> {
        Ok(Vec::new())
    }

    fn delete_permanently(
        &self,
        location: &Location,
        confirmed: Confirmed,
    ) -> Result<(), BackendError> {
        self.files
            .delete_permanently(&lower_case(location), confirmed)
    }

    fn trash(&self, location: &Location) -> Result<(), BackendError> {
        self.files.trash(&lower_case(location))
    }
}

fn attach_remote(state: &mut AppState, profile_id: &str, backend: MemBackend) {
    let reconnecting = ReconnectingBackend::new(
        move || Ok(Box::new(backend.clone()) as Box<dyn Backend>),
        RetryPolicy::new(std::time::Duration::from_millis(1), 1),
    )
    .unwrap();
    state.remote.add_connection(profile_id, reconnecting);
}

fn open_dialogs_harness<'a>(
    cx: &'a mut TestAppContext,
    initial: Location,
    remotes: Vec<(&str, MemBackend)>,
) -> (
    Entity<AppState>,
    Entity<DialogsView>,
    &'a mut VisualTestContext,
) {
    cx.update(|cx| {
        register_keybindings(cx);
        register_text_input_keybindings(cx);
    });
    let mut state_ref = None;
    let (dialogs, vcx) = cx.add_window_view(|window, cx| {
        let state = cx.new(|cx| {
            let mut st = AppState::new(initial);
            for (id, backend) in remotes {
                attach_remote(&mut st, id, backend);
            }
            st.attach(cx);
            st.reload_entries();
            st
        });
        state_ref = Some(state.clone());
        let dialogs = DialogsView::new(state, cx);
        let _ = window;
        dialogs
    });
    vcx.run_until_parked();
    (state_ref.unwrap(), dialogs, vcx)
}

fn temp_dir(name: &str) -> PathBuf {
    static COUNTER: AtomicUsize = AtomicUsize::new(1);
    let id = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "kwati_test_remote_ops_{name}_{}_{id}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[gpui::test]
fn remote_create_folder_and_rename_via_dialogs(cx: &mut TestAppContext) {
    let remote = MemBackend::new(TrashMode::Unavailable);
    remote.insert_dir("/workspace");
    remote.insert_file("/workspace/report.txt", b"hello".to_vec());
    remote.insert_file("/workspace/existing.txt", b"old".to_vec());

    let root = Location::Remote {
        profile_id: "srv".into(),
        path: PathBuf::from("/workspace"),
    };
    let (state, dialogs, vcx) =
        open_dialogs_harness(cx, root.clone(), vec![("srv", remote.clone())]);

    // 1. Create remote folder
    dialogs.update_in(vcx, |dialogs, window, cx| {
        dialogs.open_new_folder(root.clone(), cx);
        dialogs.focus(window, cx);
    });
    vcx.simulate_keystrokes("ctrl-a");
    vcx.simulate_input("docs");
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();

    assert_eq!(
        dialogs.read_with(vcx, |d, _| d.current_dialog.clone()),
        DialogKind::None
    );
    assert!(remote.has_dir("/workspace/docs"));
    state.read_with(vcx, |st, _| {
        assert!(st.entries.iter().any(|e| e.name == "docs" && e.is_dir));
        assert!(st.undo_stack.is_empty());
    });

    // 2. Rename remote file
    let src = Location::Remote {
        profile_id: "srv".into(),
        path: PathBuf::from("/workspace/report.txt"),
    };
    dialogs.update_in(vcx, |dialogs, window, cx| {
        dialogs.open_rename(src.clone(), cx);
        dialogs.focus(window, cx);
    });
    vcx.simulate_keystrokes("ctrl-a");
    vcx.simulate_input("final.txt");
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();

    assert_eq!(
        dialogs.read_with(vcx, |d, _| d.current_dialog.clone()),
        DialogKind::None
    );
    assert!(!remote.has_file("/workspace/report.txt"));
    assert!(remote.has_file("/workspace/final.txt"));
    state.read_with(vcx, |st, _| {
        assert!(st.entries.iter().any(|e| e.name == "final.txt"));
        assert!(st.undo_stack.is_empty());
    });

    // 3. Refuses renaming onto an existing remote file
    let final_loc = Location::Remote {
        profile_id: "srv".into(),
        path: PathBuf::from("/workspace/final.txt"),
    };
    dialogs.update_in(vcx, |dialogs, window, cx| {
        dialogs.open_rename(final_loc, cx);
        dialogs.focus(window, cx);
    });
    vcx.simulate_keystrokes("ctrl-a");
    vcx.simulate_input("existing.txt");
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();

    let DialogKind::Rename { error, .. } = dialogs.read_with(vcx, |d, _| d.current_dialog.clone())
    else {
        panic!("expected rename dialog to stay open with error");
    };
    assert!(error.is_some());
    assert!(remote.has_file("/workspace/final.txt"));
    assert_eq!(remote.read_file("/workspace/existing.txt").unwrap(), b"old");
}

#[gpui::test]
fn remote_create_file_and_conflict(cx: &mut TestAppContext) {
    let remote = MemBackend::new(TrashMode::Unavailable);
    remote.insert_dir("/workspace");
    remote.insert_file("/workspace/existing.txt", b"old".to_vec());

    let root = Location::Remote {
        profile_id: "srv".into(),
        path: PathBuf::from("/workspace"),
    };
    let (state, dialogs, vcx) =
        open_dialogs_harness(cx, root.clone(), vec![("srv", remote.clone())]);

    // Refuses overwriting existing remote file
    dialogs.update_in(vcx, |dialogs, window, cx| {
        dialogs.open_new_file(root.clone(), cx);
        dialogs.focus(window, cx);
    });
    vcx.simulate_input("existing.txt");
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();

    assert!(matches!(
        dialogs.read_with(vcx, |d, _| d.current_dialog.clone()),
        DialogKind::NewFile { error: Some(_), .. }
    ));
    assert_eq!(remote.read_file("/workspace/existing.txt").unwrap(), b"old");

    // Creates empty remote file without recording local undo
    vcx.simulate_keystrokes("ctrl-a");
    vcx.simulate_input("notes.txt");
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();

    assert_eq!(
        dialogs.read_with(vcx, |d, _| d.current_dialog.clone()),
        DialogKind::None
    );
    assert_eq!(remote.read_file("/workspace/notes.txt").unwrap(), b"");
    state.read_with(vcx, |st, _| {
        assert!(st
            .entries
            .iter()
            .any(|e| e.name == "notes.txt" && !e.is_dir));
        assert!(st.undo_stack.is_empty());
    });
}

#[gpui::test]
fn trash_unavailable_falls_back_to_confirm_delete_and_only_button_confirms(
    cx: &mut TestAppContext,
) {
    let remote = MemBackend::new(TrashMode::Unavailable);
    remote.insert_dir("/share");
    remote.insert_file("/share/alpha.txt", b"a".to_vec());
    remote.insert_file("/share/beta.txt", b"b".to_vec());

    let root = Location::Remote {
        profile_id: "srv".into(),
        path: PathBuf::from("/share"),
    };
    let alpha = root.join(std::ffi::OsStr::new("alpha.txt"));
    let beta = root.join(std::ffi::OsStr::new("beta.txt"));
    let (state, dialogs, vcx) = open_dialogs_harness(cx, root, vec![("srv", remote.clone())]);

    // Step 1: When Trash is attempted on a location whose backend returns TrashUnavailable,
    // confirming Trash opens the second ConfirmDelete dialog naming the items.
    dialogs.update_in(vcx, |dialogs, window, cx| {
        dialogs.open_confirm_trash(vec![alpha.clone(), beta.clone()], cx);
        dialogs.focus(window, cx);
    });
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();

    let current = dialogs.read_with(vcx, |d, _| d.current_dialog.clone());
    let DialogKind::ConfirmDelete { locations } = current else {
        panic!("expected fallback to ConfirmDelete, got {current:?}");
    };
    assert_eq!(locations, vec![alpha.clone(), beta.clone()]);
    let msg = confirm_delete_message(&locations);
    assert!(msg.contains("alpha.txt") && msg.contains("beta.txt"));
    assert!(msg.contains("não pode ser desfeita"));
    assert_eq!(remote.delete_calls(), 0);

    // Step 2: Pressing Enter must NEVER confirm permanent deletion.
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    assert!(matches!(
        dialogs.read_with(vcx, |d, _| d.current_dialog.clone()),
        DialogKind::ConfirmDelete { .. }
    ));
    assert_eq!(remote.delete_calls(), 0);
    assert!(remote.has_file("/share/alpha.txt"));

    // Step 3: Escape cancels without deleting.
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert_eq!(
        dialogs.read_with(vcx, |d, _| d.current_dialog.clone()),
        DialogKind::None
    );
    assert!(remote.has_file("/share/alpha.txt"));
    assert!(remote.has_file("/share/beta.txt"));

    // Step 4: Remote removal helper opens ConfirmDelete directly; clicking confirmation button
    // constructs Confirmed::user_confirmed() and deletes on background executor.
    dialogs.update_in(vcx, |dialogs, window, cx| {
        dialogs.open_remove_confirmation(vec![alpha.clone(), beta.clone()], cx);
        dialogs.focus(window, cx);
    });
    assert!(matches!(
        dialogs.read_with(vcx, |d, _| d.current_dialog.clone()),
        DialogKind::ConfirmDelete { .. }
    ));

    dialogs.update(vcx, |dialogs, cx| {
        dialogs.confirm_permanent_delete(cx);
    });
    vcx.run_until_parked();

    assert_eq!(
        dialogs.read_with(vcx, |d, _| d.current_dialog.clone()),
        DialogKind::None
    );
    assert_eq!(remote.delete_calls(), 2);
    assert!(!remote.has_file("/share/alpha.txt"));
    assert!(!remote.has_file("/share/beta.txt"));
    state.read_with(vcx, |st, _| {
        assert!(st.entries.is_empty());
        assert!(st.undo_stack.is_empty());
    });
}

#[gpui::test]
fn generic_trash_error_never_offers_permanent_deletion(cx: &mut TestAppContext) {
    let backend = MemBackend::new(TrashMode::GenericError);
    backend.insert_dir("/dir");
    backend.insert_file("/dir/secret.txt", b"keep".to_vec());

    let root = Location::Remote {
        profile_id: "srv".into(),
        path: PathBuf::from("/dir"),
    };
    let secret = root.join(std::ffi::OsStr::new("secret.txt"));
    let (state, dialogs, vcx) = open_dialogs_harness(cx, root, vec![("srv", backend.clone())]);

    // Also test backend helper directly with a local location on a mock backend
    let local_res = trash_locations_on_backends(&[(
        Location::Local(PathBuf::from("/fake/local.txt")),
        Arc::new(backend.clone()),
    )]);
    assert!(local_res.error.is_some());
    assert!(local_res.unavailable.is_empty());

    // Through DialogsView: ConfirmTrash -> generic error -> closes dialog, reports status,
    // never opens ConfirmDelete, never calls delete_permanently.
    dialogs.update_in(vcx, |dialogs, window, cx| {
        dialogs.open_confirm_trash(vec![secret], cx);
        dialogs.focus(window, cx);
    });
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();

    assert_eq!(
        dialogs.read_with(vcx, |d, _| d.current_dialog.clone()),
        DialogKind::None
    );
    assert_eq!(backend.delete_calls(), 0);
    assert!(backend.has_file("/dir/secret.txt"));
    state.read_with(vcx, |st, _| {
        let msg = st.status_message.as_deref().unwrap_or("");
        assert!(msg.contains("Failed to move to trash"));
    });
}

#[gpui::test]
fn trash_success_via_dialogs_reloads_and_closes(cx: &mut TestAppContext) {
    let backend = MemBackend::new(TrashMode::Success);
    backend.insert_dir("/dir");
    backend.insert_file("/dir/disposable.txt", b"bye".to_vec());

    let root = Location::Remote {
        profile_id: "srv".into(),
        path: PathBuf::from("/dir"),
    };
    let disposable = root.join(std::ffi::OsStr::new("disposable.txt"));
    let (state, dialogs, vcx) = open_dialogs_harness(cx, root, vec![("srv", backend.clone())]);

    dialogs.update_in(vcx, |dialogs, window, cx| {
        dialogs.open_confirm_trash(vec![disposable], cx);
        dialogs.focus(window, cx);
    });
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();

    assert_eq!(
        dialogs.read_with(vcx, |d, _| d.current_dialog.clone()),
        DialogKind::None
    );
    assert_eq!(backend.delete_calls(), 0);
    assert!(!backend.has_file("/dir/disposable.txt"));
    state.read_with(vcx, |st, _| {
        assert!(st.entries.is_empty());
        assert!(st
            .status_message
            .as_deref()
            .unwrap_or("")
            .contains("Moved 1 item(s) to trash"));
    });
}

#[gpui::test]
fn cross_location_copy_and_move_local_and_remote(cx: &mut TestAppContext) {
    clear_clipboard();
    let local_dir = temp_dir("cross_copy");
    let src_folder = local_dir.join("bundle");
    fs::create_dir_all(&src_folder).unwrap();
    fs::write(src_folder.join("readme.txt"), "local-to-remote").unwrap();

    let remote_a = MemBackend::new(TrashMode::Unavailable);
    remote_a.insert_dir("/a");
    let remote_b = MemBackend::new(TrashMode::Unavailable);
    remote_b.insert_dir("/b");

    let remote_a_dir = Location::Remote {
        profile_id: "a".into(),
        path: PathBuf::from("/a"),
    };
    let remote_b_dir = Location::Remote {
        profile_id: "b".into(),
        path: PathBuf::from("/b"),
    };

    let (state, dialogs, vcx) = open_dialogs_harness(
        cx,
        remote_a_dir.clone(),
        vec![("a", remote_a.clone()), ("b", remote_b.clone())],
    );

    // 1. Local -> Remote folder copy
    copy_locations_to_clipboard(vec![Location::Local(src_folder.clone())]);
    let cb = get_location_clipboard().unwrap();
    assert!(!cb.is_cut);

    state.update(vcx, |st, _| {
        let transfer = Transfer::copy(
            cb.sources.clone(),
            remote_a_dir.clone(),
            ConflictPolicy::Replace,
        );
        start_transfer(st, transfer);
    });
    vcx.run_until_parked();

    assert!(remote_a.has_dir("/a/bundle"));
    assert_eq!(
        remote_a.read_file("/a/bundle/readme.txt").unwrap(),
        b"local-to-remote"
    );
    assert!(src_folder.join("readme.txt").exists());
    state.read_with(vcx, |st, _| {
        assert!(st.active_jobs.is_empty());
        assert!(st.entries.iter().any(|e| e.name == "bundle" && e.is_dir));
    });

    // 2. Conflict check + resolution on Remote -> Remote move (profile a -> profile b)
    remote_b.insert_file("/b/readme.txt", b"existing-on-b".to_vec());
    let src_on_a = Location::Remote {
        profile_id: "a".into(),
        path: PathBuf::from("/a/bundle/readme.txt"),
    };
    let conflict =
        check_paste_conflict_at(std::slice::from_ref(&src_on_a), &remote_b_dir, &remote_b).unwrap();
    assert_eq!(conflict.as_deref(), Some("readme.txt"));

    cut_locations_to_clipboard(vec![src_on_a.clone()]);
    dialogs.update(vcx, |dialogs, cx| {
        dialogs.begin_paste(vec![src_on_a], remote_b_dir.clone(), true, cx);
    });
    vcx.run_until_parked();

    assert!(matches!(
        dialogs.read_with(vcx, |d, _| d.current_dialog.clone()),
        DialogKind::ConflictResolution { .. }
    ));

    dialogs.update(vcx, |dialogs, cx| {
        dialogs.resolve_conflict(ConflictPolicy::KeepBoth, cx);
    });
    vcx.run_until_parked();

    assert!(!remote_a.has_file("/a/bundle/readme.txt"));
    assert_eq!(
        remote_b.read_file("/b/readme.txt").unwrap(),
        b"existing-on-b"
    );
    assert_eq!(
        remote_b.read_file("/b/readme (1).txt").unwrap(),
        b"local-to-remote"
    );
    assert!(get_location_clipboard().is_none());

    let _ = fs::remove_dir_all(&local_dir);
}

#[gpui::test]
fn cancelling_remote_to_local_copy_leaves_no_partial_file(cx: &mut TestAppContext) {
    let local_dest = temp_dir("cancel_r2l");
    let remote = MemBackend::new(TrashMode::Unavailable);
    remote.insert_dir("/srv");
    // Larger than one 4KB first read so transfer enters a second read mid-stream
    remote.insert_file("/srv/big.bin", vec![0xAB; 256 * 1024]);

    let saw_partial = Arc::new(AtomicBool::new(false));
    let job_slot = Arc::new(Mutex::new(None::<u64>));
    {
        let saw_partial = saw_partial.clone();
        let job_slot = job_slot.clone();
        let local_dest_check = local_dest.clone();
        let mut st = remote.state.lock().unwrap();
        st.on_second_read = Some(Arc::new(Mutex::new(Some(Box::new(move || {
            let has_partial = fs::read_dir(&local_dest_check)
                .ok()
                .into_iter()
                .flatten()
                .filter_map(Result::ok)
                .any(|e| e.file_name().to_string_lossy().contains(".kwati-partial"));
            saw_partial.store(has_partial, Ordering::Relaxed);
            if let Some(job_id) = *job_slot.lock().unwrap() {
                cancel_active_job(job_id);
            }
        })))));
    }

    let src = Location::Remote {
        profile_id: "srv".into(),
        path: PathBuf::from("/srv/big.bin"),
    };
    let dst = Location::Local(local_dest.clone());
    let (state, _dialogs, vcx) = open_dialogs_harness(cx, dst.clone(), vec![("srv", remote)]);

    let job_id = state.update(vcx, |st, _| {
        let transfer = Transfer::copy(vec![src], dst.clone(), ConflictPolicy::Replace);
        start_transfer(st, transfer);
        assert_eq!(st.active_jobs.len(), 1);
        st.active_jobs[0].id
    });
    *job_slot.lock().unwrap() = Some(job_id);

    vcx.run_until_parked();

    assert!(
        saw_partial.load(Ordering::Relaxed),
        "transfer should have created a .kwati-partial file before cancellation"
    );

    // Neither the final file nor any .kwati-partial file may remain
    let entries: Vec<String> = fs::read_dir(&local_dest)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        entries.is_empty(),
        "expected no leftover or .kwati-partial files, found: {entries:?}"
    );
    state.read_with(vcx, |st, _| {
        assert!(st.active_jobs.is_empty());
        assert!(st
            .status_message
            .as_deref()
            .unwrap_or("")
            .contains("cancelled"));
    });

    let _ = fs::remove_dir_all(&local_dest);
}

#[gpui::test]
fn confirm_delete_blocks_plain_enter_but_allows_tab_to_button_and_enter(cx: &mut TestAppContext) {
    let remote = MemBackend::new(TrashMode::Unavailable);
    remote.insert_dir("/share");
    remote.insert_file("/share/alpha.txt", b"a".to_vec());

    let root = Location::Remote {
        profile_id: "srv".into(),
        path: PathBuf::from("/share"),
    };
    let alpha = root.join(std::ffi::OsStr::new("alpha.txt"));
    let (_state, dialogs, vcx) = open_dialogs_harness(cx, root, vec![("srv", remote.clone())]);

    dialogs.update_in(vcx, |dialogs, window, cx| {
        dialogs.open_confirm_delete(vec![alpha], cx);
        dialogs.focus(window, cx);
    });
    vcx.run_until_parked();

    // Plain Enter on dialog root must NOT confirm destructive deletion.
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    assert!(matches!(
        dialogs.read_with(vcx, |d, _| d.current_dialog.clone()),
        DialogKind::ConfirmDelete { .. }
    ));
    assert_eq!(remote.delete_calls(), 0);

    // Tab cycles: Cancel button -> Delete confirm button; Enter on the focused confirm button deletes.
    vcx.simulate_keystrokes("tab tab enter");
    vcx.run_until_parked();
    assert_eq!(
        dialogs.read_with(vcx, |d, _| d.current_dialog.clone()),
        DialogKind::None
    );
    assert_eq!(remote.delete_calls(), 1);
    assert!(!remote.has_file("/share/alpha.txt"));
}

#[test]
fn a_server_that_ignores_case_keeps_every_source() {
    let at = |path: &str| Location::Remote {
        profile_id: "srv".into(),
        path: path.into(),
    };
    let cases = [
        (["/a/IMG.JPG", "/b/img.jpg"], "/dest/img.jpg"),
        (["/a/App", "/dest/app/notes.txt"], "/dest/app/other.txt"),
    ];
    for (sources, existing) in cases {
        let files = MemBackend::new(TrashMode::Unavailable);
        files.insert_file(existing, b"old".to_vec());
        for source in sources {
            files.insert_file(source.to_lowercase(), source.into());
        }
        let backend: Arc<dyn Backend> = Arc::new(CaseInsensitive::new(files.clone()));
        let transfer = Transfer::moving(sources.map(at), at("/dest"), ConflictPolicy::Replace)
            .with_source_backend(Some("srv".into()), backend.clone())
            .with_dest_backend(backend);
        let mut state = AppState::new(Location::Local(std::env::temp_dir()));
        execute_transfer(&mut state, transfer).unwrap();

        let held = files.state.lock().unwrap().files.clone();
        for source in sources {
            assert!(
                held.values().any(|content| content == source.as_bytes()),
                "{source} was lost: {held:?}"
            );
        }
    }
}

#[test]
fn cancelling_stops_the_checks_made_before_a_transfer() {
    let cancel = Arc::new(AtomicBool::new(false));
    let backend = Arc::new(CaseInsensitive {
        cancel_on_stat: Some(cancel.clone()),
        ..CaseInsensitive::new(MemBackend::new(TrashMode::Unavailable))
    });
    let sources = (0..50).map(|n| PathBuf::from(format!("/nowhere/{n}")));
    let dest = Location::Remote {
        profile_id: "srv".into(),
        path: "/".into(),
    };
    let mut transfer =
        Transfer::copy(sources, dest, ConflictPolicy::Replace).with_dest_backend(backend.clone());
    transfer.cancel = cancel;
    let mut state = AppState::new(Location::Local(std::env::temp_dir()));

    let _ = execute_transfer(&mut state, transfer);

    assert_eq!(backend.stats.load(Ordering::Relaxed), 1);
}

fn move_a_txt_from_docs(files: &MemBackend, backend: Arc<dyn Backend>) -> String {
    let at = |path: &str| Location::Remote {
        profile_id: "srv".into(),
        path: path.into(),
    };
    files.insert_file("/docs/a.txt", b"content".to_vec());
    let transfer = Transfer::moving([at("/docs/a.txt")], at("/Docs"), ConflictPolicy::Replace)
        .with_source_backend(Some("srv".into()), backend.clone())
        .with_dest_backend(backend);
    let mut state = AppState::new(Location::Local(std::env::temp_dir()));
    execute_transfer(&mut state, transfer).unwrap();
    state.status_message.unwrap()
}

#[test]
fn moving_a_file_onto_itself_on_a_server_that_ignores_case_keeps_it() {
    let files = MemBackend::new(TrashMode::Unavailable);

    let status = move_a_txt_from_docs(&files, Arc::new(CaseInsensitive::new(files.clone())));

    assert_eq!(files.read_file("/docs/a.txt").unwrap(), b"content");
    assert_eq!(status, "Moved 0 item(s)");
}

#[test]
fn a_server_that_tells_case_apart_moves_between_folders_that_differ_only_in_case() {
    let files = MemBackend::new(TrashMode::Unavailable);
    files.insert_file("/Docs/a.txt", b"old".to_vec());

    let status = move_a_txt_from_docs(&files, Arc::new(files.clone()));

    assert_eq!(files.read_file("/Docs/a.txt").unwrap(), b"content");
    assert!(!files.has_file("/docs/a.txt"));
    assert_eq!(status, "Moved 1 item(s)");
}

#[gpui::test]
fn pasting_cut_files_where_they_already_are_says_so_however_the_folder_is_spelled(
    cx: &mut TestAppContext,
) {
    let files = MemBackend::new(TrashMode::Unavailable);
    files.insert_file("/docs/a.txt", b"content".to_vec());
    let (state, dialogs, vcx) =
        open_dialogs_harness(cx, Location::Local(std::env::temp_dir()), vec![]);
    let server = files.clone();
    let connection = ReconnectingBackend::new(
        move || Ok(Box::new(CaseInsensitive::new(server.clone())) as Box<dyn Backend>),
        RetryPolicy::new(std::time::Duration::from_millis(1), 1),
    )
    .unwrap();
    state.update(vcx, |state, _| {
        state.remote.add_connection("srv", connection)
    });
    let at = |path: &str| Location::Remote {
        profile_id: "srv".into(),
        path: path.into(),
    };

    dialogs.update(vcx, |dialogs, cx| {
        dialogs.begin_paste([at("/docs/a.txt")], at("/Docs"), true, cx);
    });
    vcx.run_until_parked();

    assert!(matches!(
        dialogs.read_with(vcx, |d, _| d.current_dialog.clone()),
        DialogKind::None
    ));
    assert_eq!(
        state.read_with(vcx, |st, _| st.status_message.clone()),
        Some("Os itens já estão nesta pasta".into())
    );
    assert!(files.has_file("/docs/a.txt"));
}

/// The files `a`, `b` and `c` of a server, a move of them to `dest`, and where they are after it.
fn three_to_move(dest: &Path) -> (MemBackend, Transfer) {
    let files = MemBackend::new(TrashMode::Unavailable);
    let at = |name| Location::Remote {
        profile_id: "srv".into(),
        path: Path::new("/").join(name),
    };
    for name in ["a", "b", "c"] {
        files.insert_file(at(name).path(), vec![0; 10_000]);
    }
    let transfer = Transfer::moving(
        ["a", "b", "c"].map(at),
        Location::Local(dest.to_owned()),
        ConflictPolicy::Replace,
    );
    (files, transfer)
}

/// A server whose connection cannot be opened again, and how often that was tried or done.
fn connects_once(files: &MemBackend) -> (Arc<ReconnectingBackend>, Arc<AtomicUsize>) {
    let connects = Arc::new(AtomicUsize::new(0));
    let (files, tried) = (files.clone(), connects.clone());
    let connect = move || -> Result<Box<dyn Backend>, BackendError> {
        match tried.fetch_add(1, Ordering::Relaxed) {
            0 => Ok(Box::new(files.clone())),
            _ => Err(io::Error::other("the name of the server is not known").into()),
        }
    };
    let backend = ReconnectingBackend::new(connect, RetryPolicy::new(Duration::ZERO, 1)).unwrap();
    (Arc::new(backend), connects)
}

/// Each of them would wait for the server to answer.
#[test]
fn a_connection_lost_at_the_end_of_a_move_is_not_opened_again_for_each_source() {
    let dest = temp_dir("lost_at_the_end");
    let (files, transfer) = three_to_move(&dest);
    files.state.lock().unwrap().on_delete = Some(Box::new(|| Err(io::ErrorKind::TimedOut.into())));
    let (backend, connects) = connects_once(&files);
    let transfer = transfer.with_source_backend(Some("srv".into()), backend);
    let mut state = AppState::new(Location::Local(dest.clone()));

    let err = execute_transfer(&mut state, transfer).unwrap_err();

    assert_eq!(connects.load(Ordering::Relaxed), 1);
    assert!(err.contains("'a' and 2 more may still be"), "{err}");
    for name in ["a", "b", "c"] {
        assert!(files.has_file(Path::new("/").join(name)));
        assert!(dest.join(name).exists());
    }
    let _ = fs::remove_dir_all(dest);
}

#[test]
fn a_move_tells_the_error_of_an_item_and_that_of_removing_the_others() {
    for (second, told) in [
        ("locked", "not found; locked; 'a' and"),
        ("not found", "failed: not found; 'a' and"),
    ] {
        let dest = temp_dir("two_errors");
        let (files, mut transfer) = three_to_move(&dest);
        transfer.sources.push(Location::Remote {
            profile_id: "srv".into(),
            path: "/missing".into(),
        });
        files.state.lock().unwrap().on_delete =
            Some(Box::new(move || Err(io::Error::other(second))));
        let transfer = transfer.with_source_backend(Some("srv".into()), Arc::new(files));
        let mut state = AppState::new(Location::Local(dest.clone()));

        let err = execute_transfer(&mut state, transfer).unwrap_err();

        assert!(err.contains(told), "{err}");
        let _ = fs::remove_dir_all(dest);
    }
}

#[test]
fn a_cancel_at_the_end_of_a_move_tells_what_was_not_removed() {
    let dest = temp_dir("cancel_at_the_end");
    let (files, transfer) = three_to_move(&dest);
    let cancel = transfer.cancel.clone();
    files.state.lock().unwrap().on_delete = Some(Box::new(move || {
        cancel.store(true, Ordering::Relaxed);
        Ok(())
    }));
    let transfer = transfer.with_source_backend(Some("srv".into()), Arc::new(files.clone()));
    let mut state = AppState::new(Location::Local(dest.clone()));

    let outcome = execute_transfer(&mut state, transfer).unwrap();

    assert_eq!(outcome, CopyOutcome::Cancelled);
    let held = ["a", "b", "c"].map(|name| files.has_file(Path::new("/").join(name)));
    assert_eq!(held, [false, true, true]);
    let status = state.status_message.unwrap();
    assert!(status.contains("cancelled; 'b' and 1 more"), "{status}");
    let _ = fs::remove_dir_all(dest);
}

/// Calls `hook` in the middle of the file that is the `nth` to be read.
fn during_file(files: &MemBackend, nth: usize, hook: impl FnOnce() + Send + 'static) {
    let mut hook: Box<dyn FnOnce() + Send> = Box::new(hook);
    for _ in 1..nth {
        let (files, next) = (files.clone(), hook);
        hook = Box::new(move || {
            let slot = Arc::new(Mutex::new(Some(next)));
            files.state.lock().unwrap().on_second_read = Some(slot);
        });
    }
    files.state.lock().unwrap().on_second_read = Some(Arc::new(Mutex::new(Some(hook))));
}

#[test]
fn a_cancel_during_an_item_moves_those_before_it() {
    let dest = temp_dir("cancel_in_the_middle");
    let (files, transfer) = three_to_move(&dest);
    let cancel = transfer.cancel.clone();
    during_file(&files, 2, move || cancel.store(true, Ordering::Relaxed));
    let transfer = transfer.with_source_backend(Some("srv".into()), Arc::new(files.clone()));
    let mut state = AppState::new(Location::Local(dest.clone()));

    let outcome = execute_transfer(&mut state, transfer).unwrap();

    assert_eq!(outcome, CopyOutcome::Cancelled);
    let held = ["a", "b", "c"].map(|name| files.has_file(Path::new("/").join(name)));
    assert_eq!(held, [false, true, true]);
    let arrived = ["a", "b", "c"].map(|name| dest.join(name).exists());
    assert_eq!(arrived, [true, false, false]);
    let status = state.status_message.as_deref();
    assert_eq!(status, Some("Move operation cancelled"));
    let _ = fs::remove_dir_all(dest);
}

#[test]
fn a_cancel_with_a_lost_connection_opens_one_more_at_most() {
    let dest = temp_dir("cancel_and_lost");
    let (files, transfer) = three_to_move(&dest);
    let (backend, connects) = connects_once(&files);
    files.state.lock().unwrap().on_delete = Some(Box::new(|| Err(io::ErrorKind::TimedOut.into())));
    let (cancel, server) = (transfer.cancel.clone(), backend.clone());
    let last = transfer.sources[2].clone();
    during_file(&files, 3, move || {
        cancel.store(true, Ordering::Relaxed);
        let _ = server.delete_permanently(&last, Confirmed::user_confirmed());
    });
    let transfer = transfer.with_source_backend(Some("srv".into()), backend);
    let mut state = AppState::new(Location::Local(dest.clone()));

    let err = execute_transfer(&mut state, transfer).unwrap_err();

    assert_eq!(connects.load(Ordering::Relaxed), 2);
    assert!(err.contains("'a' and 1 more may still be"), "{err}");
    let _ = fs::remove_dir_all(dest);
}
