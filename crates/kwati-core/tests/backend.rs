use kwati_core::{
    copy_between, is_trash_browsing_supported, list_trash, move_between, purge_trash_items,
    AlreadyIn, Backend, BackendError, Confirmed, ConflictPolicy, CopyOptions, CopyOutcome, Entry,
    EntryKind, EntryMeta, EntryVersion, FolderId, Listing, LocalBackend, Location, Progress,
    ReconnectingBackend, RetryPolicy, TrashItem,
};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn normalize_test_dir(raw: PathBuf) -> PathBuf {
    let canon = raw.canonicalize().unwrap_or(raw);
    #[cfg(windows)]
    {
        let s = canon.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    canon
}

struct TestDir {
    path: PathBuf,
}

impl TestDir {
    fn new(name: &str) -> Self {
        use std::sync::atomic::AtomicUsize;
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let raw =
            std::env::temp_dir().join(format!("kwati_test_{}_{}_{}", name, std::process::id(), id));
        let _ = fs::remove_dir_all(&raw);
        fs::create_dir_all(&raw).expect("failed to create test dir");
        // trash::delete canonicalizes parent directories (and strips \\?\ on Windows), so match
        // the exact form stored in the system trash.
        let path = normalize_test_dir(raw);
        Self { path }
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        if is_trash_browsing_supported() {
            if let Ok(items) = list_trash() {
                let leftovers: Vec<TrashItem> = items
                    .into_iter()
                    .filter(|item| item.original_parent == self.path)
                    .collect();
                if !leftovers.is_empty() {
                    let _ = purge_trash_items(&leftovers, Confirmed::user_confirmed());
                }
            }
        }
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// `None` is a folder, `Some(bytes)` a file. Paths are absolute under `/`.
type Tree = Arc<Mutex<BTreeMap<PathBuf, Option<Vec<u8>>>>>;

/// A remote-like backend with no trash, kept in memory.
#[derive(Default)]
struct MemBackend {
    tree: Tree,
}

impl MemBackend {
    fn with(nodes: &[(&str, Option<&str>)]) -> Self {
        let backend = Self::default();
        {
            let mut tree = backend.tree.lock().unwrap();
            tree.insert(PathBuf::from("/"), None);
            for (path, content) in nodes {
                tree.insert(PathBuf::from(path), content.map(|c| c.as_bytes().to_vec()));
            }
        }
        backend
    }

    fn nodes(&self) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
        self.tree.lock().unwrap().clone()
    }

    fn get(&self, path: &str) -> Option<Option<Vec<u8>>> {
        self.tree.lock().unwrap().get(Path::new(path)).cloned()
    }
}

fn remote(path: &str) -> Location {
    Location::Remote {
        profile_id: "mem".into(),
        path: PathBuf::from(path),
    }
}

fn not_found() -> BackendError {
    io::Error::from(io::ErrorKind::NotFound).into()
}

struct MemWriter {
    tree: Tree,
    path: PathBuf,
}

impl Write for MemWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut tree = self.tree.lock().unwrap();
        if let Some(Some(content)) = tree.get_mut(&self.path) {
            content.extend_from_slice(buf);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Backend for MemBackend {
    fn list(&self, location: &Location) -> Result<Listing, BackendError> {
        let dir = location.path();
        let tree = self.tree.lock().unwrap();
        let entries = tree
            .iter()
            .filter(|(path, _)| path.parent() == Some(dir))
            .map(|(path, node)| {
                Entry::new(
                    path.file_name().unwrap().to_os_string(),
                    path.clone(),
                    node.is_none(),
                )
            })
            .collect::<Vec<_>>();
        Ok(Listing::new(entries))
    }

    fn stat(&self, location: &Location) -> Result<EntryMeta, BackendError> {
        match self.tree.lock().unwrap().get(location.path()) {
            Some(None) => Ok(EntryMeta {
                kind: EntryKind::Dir,
                len: 0,
            }),
            Some(Some(content)) => Ok(EntryMeta {
                kind: EntryKind::File,
                len: content.len() as u64,
            }),
            None => Err(not_found()),
        }
    }

    fn open_read(&self, location: &Location) -> Result<Box<dyn Read + Send>, BackendError> {
        match self.tree.lock().unwrap().get(location.path()) {
            Some(Some(content)) => Ok(Box::new(Cursor::new(content.clone()))),
            _ => Err(not_found()),
        }
    }

    fn open_write(&self, location: &Location) -> Result<Box<dyn Write + Send>, BackendError> {
        let path = location.path().to_path_buf();
        self.tree
            .lock()
            .unwrap()
            .insert(path.clone(), Some(Vec::new()));
        Ok(Box::new(MemWriter {
            tree: Arc::clone(&self.tree),
            path,
        }))
    }

    fn rename(&self, from: &Location, to: &Location) -> Result<(), BackendError> {
        let mut tree = self.tree.lock().unwrap();
        let node = tree.remove(from.path()).ok_or_else(not_found)?;
        tree.insert(to.path().to_path_buf(), node);
        Ok(())
    }

    fn create_dir(&self, location: &Location) -> Result<(), BackendError> {
        self.tree
            .lock()
            .unwrap()
            .insert(location.path().to_path_buf(), None);
        Ok(())
    }

    fn remove_dir(&self, location: &Location) -> Result<(), BackendError> {
        if !self.list(location)?.is_empty() {
            return Err(io::Error::from(io::ErrorKind::DirectoryNotEmpty).into());
        }
        self.delete_permanently(location, Confirmed::user_confirmed())
    }

    fn remove_links(&self, _: &Location, _: &[OsString]) -> Result<Vec<OsString>, BackendError> {
        Ok(Vec::new())
    }

    fn delete_permanently(
        &self,
        location: &Location,
        _confirmed: Confirmed,
    ) -> Result<(), BackendError> {
        let root = location.path();
        let mut tree = self.tree.lock().unwrap();
        if tree.remove(root).is_none() {
            return Err(not_found());
        }
        tree.retain(|path, _| !path.starts_with(root));
        Ok(())
    }
}

fn options(policy: ConflictPolicy) -> CopyOptions {
    let mut options = CopyOptions::new(policy, Arc::new(AtomicBool::new(false)));
    options.chunk_size = 4;
    options
}

#[test]
fn copy_between_backends() {
    let dir = TestDir::new("copy_between_backends");
    let src = MemBackend::with(&[
        ("/docs", None),
        ("/docs/a.txt", Some("hello world")),
        ("/docs/sub", None),
        ("/docs/sub/b.txt", Some("nested")),
    ]);
    let mut reports = Vec::new();

    let outcome = copy_between(
        &src,
        &remote("/docs"),
        &LocalBackend::new(),
        &Location::Local(dir.path.clone()),
        &options(ConflictPolicy::Skip),
        &mut |p: Progress| reports.push(p),
    )
    .unwrap();

    assert_eq!(outcome, CopyOutcome::Completed);
    assert_eq!(
        fs::read_to_string(dir.path.join("docs/a.txt")).unwrap(),
        "hello world"
    );
    assert_eq!(
        fs::read_to_string(dir.path.join("docs/sub/b.txt")).unwrap(),
        "nested"
    );
    let total = ("hello world".len() + "nested".len()) as u64;
    assert_eq!(reports.first().unwrap().bytes_done, 0);
    assert_eq!(
        *reports.last().unwrap(),
        Progress {
            bytes_done: total,
            bytes_total: total
        }
    );
    assert!(
        reports.len() > 3,
        "a 4-byte chunk size must report per chunk"
    );
    assert!(reports
        .windows(2)
        .all(|w| w[0].bytes_done <= w[1].bytes_done));
    assert!(src.get("/docs/a.txt").is_some(), "copy keeps the source");
}

#[test]
fn copy_between_backends_cancel_removes_partial_target() {
    let dir = TestDir::new("copy_between_cancel");
    let src = MemBackend::with(&[("/big.bin", Some("0123456789abcdef"))]);
    let options = options(ConflictPolicy::Skip);
    let cancel = Arc::clone(&options.cancel);

    let outcome = copy_between(
        &src,
        &remote("/big.bin"),
        &LocalBackend::new(),
        &Location::Local(dir.path.clone()),
        &options,
        &mut |p: Progress| {
            if p.bytes_done >= 8 {
                cancel.store(true, Ordering::Relaxed);
            }
        },
    )
    .unwrap();

    assert_eq!(outcome, CopyOutcome::Cancelled);
    assert_eq!(fs::read_dir(&dir.path).unwrap().count(), 0);
}

#[test]
fn move_between_backends_removes_source_after_copy() {
    let src = MemBackend::with(&[("/a.txt", Some("payload"))]);
    let dst = MemBackend::with(&[("/inbox", None)]);

    let outcome = move_between(
        &src,
        &remote("/a.txt"),
        &dst,
        &remote("/inbox"),
        &options(ConflictPolicy::Skip),
        &mut |_| {},
    )
    .unwrap();

    assert_eq!(outcome, CopyOutcome::Completed);
    assert_eq!(dst.get("/inbox/a.txt"), Some(Some(b"payload".to_vec())));
    assert_eq!(src.get("/a.txt"), None);
}

#[test]
fn move_between_backends_keeps_skipped_source() {
    let src = MemBackend::with(&[
        ("/docs", None),
        ("/docs/same.txt", Some("new")),
        ("/docs/other.txt", Some("moved")),
    ]);
    let dst = MemBackend::with(&[("/docs", None), ("/docs/same.txt", Some("old"))]);

    move_between(
        &src,
        &remote("/docs"),
        &dst,
        &Location::Remote {
            profile_id: "other".to_string(),
            path: PathBuf::from("/"),
        },
        &options(ConflictPolicy::Skip),
        &mut |_| {},
    )
    .unwrap();

    assert_eq!(dst.get("/docs/same.txt"), Some(Some(b"old".to_vec())));
    assert_eq!(dst.get("/docs/other.txt"), Some(Some(b"moved".to_vec())));
    assert_eq!(src.get("/docs/same.txt"), Some(Some(b"new".to_vec())));
    assert_eq!(src.get("/docs/other.txt"), None);
}

#[test]
fn trash_unsupported_backend() {
    let backend = MemBackend::with(&[("/a.txt", Some("x"))]);

    let err = backend.trash(&remote("/a.txt")).unwrap_err();

    assert!(err.is_trash_unavailable(), "got {err:?}");
    assert!(backend.get("/a.txt").is_some());
}

#[test]
fn local_backend_trashes_local_files() {
    let dir = TestDir::new("local_backend_trash");
    let file = dir.path.join("gone.txt");
    fs::write(&file, "x").unwrap();

    LocalBackend::new()
        .trash(&Location::Local(file.clone()))
        .unwrap();

    assert!(!file.exists());
}

#[test]
fn local_backend_lists_local_disk_without_the_bound() {
    let dir = TestDir::new("local_backend_unbounded");
    fs::write(dir.path.join("a.txt"), "x").unwrap();

    let listing = LocalBackend::with_list_timeout(Duration::ZERO)
        .list(&Location::Local(dir.path.clone()))
        .unwrap();

    assert_eq!(listing.len(), 1);
}

#[test]
fn local_backend_operations_round_trip() {
    let dir = TestDir::new("local_backend_ops");
    let backend = LocalBackend::new();
    let folder = Location::Local(dir.path.join("new"));
    let file = folder.join("f.txt".as_ref());

    backend.create_dir(&folder).unwrap();
    backend
        .open_write(&file)
        .unwrap()
        .write_all(b"data")
        .unwrap();
    let meta = backend.stat(&file).unwrap();
    let mut read = String::new();
    backend
        .open_read(&file)
        .unwrap()
        .read_to_string(&mut read)
        .unwrap();
    let renamed = folder.join("g.txt".as_ref());
    backend.rename(&file, &renamed).unwrap();
    backend
        .delete_permanently(&folder, Confirmed::user_confirmed())
        .unwrap();

    assert_eq!(
        meta,
        EntryMeta {
            kind: EntryKind::File,
            len: 4
        }
    );
    assert_eq!(read, "data");
    assert!(!dir.path.join("new").exists());
}

#[test]
fn a_remote_listing_honours_hidden_files_and_sort_order() {
    use kwati_core::{ListOptions, SortColumn, SortDirection};
    let backend = MemBackend::with(&[
        ("/b.txt", Some("")),
        ("/.secret", Some("")),
        ("/a.txt", Some("")),
        ("/dir", None),
    ]);
    let names = |options: ListOptions| -> Vec<String> {
        backend
            .list_with_options(&remote("/"), &options)
            .unwrap()
            .iter()
            .map(|e| e.display_name())
            .collect()
    };
    let descending = ListOptions {
        show_hidden: false,
        sort_column: SortColumn::Name,
        sort_direction: SortDirection::Descending,
        ..ListOptions::default()
    };
    assert_eq!(names(descending), ["dir", "b.txt", "a.txt"]);
    assert_eq!(
        names(ListOptions {
            show_hidden: true,
            ..descending
        }),
        ["dir", "b.txt", "a.txt", ".secret"]
    );
}

#[test]
fn a_remote_parent_stays_on_the_same_server() {
    assert_eq!(remote("/a/b").parent(), Some(remote("/a")));
    assert_eq!(remote("/").parent(), None);
    assert_eq!(
        Location::Local("/a/b".into()).parent(),
        Some(Location::Local("/a".into()))
    );
}

#[test]
fn a_folder_is_not_copied_into_itself() {
    let dir = TestDir::new("copy_into_itself");
    let folder = dir.path.join("folder");
    fs::create_dir_all(folder.join("sub")).unwrap();
    fs::write(folder.join("a.txt"), "a").unwrap();

    for dest in [folder.clone(), folder.join("sub")] {
        let result = copy_between(
            &LocalBackend::new(),
            &Location::Local(folder.clone()),
            &LocalBackend::new(),
            &Location::Local(dest),
            &options(ConflictPolicy::Skip),
            &mut |_| {},
        );
        assert!(result.is_err());
    }
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 2);
    assert_eq!(fs::read_dir(folder.join("sub")).unwrap().count(), 0);

    let server = MemBackend::with(&[("/docs", None), ("/docs/a.txt", Some("a"))]);
    let result = copy_between(
        &server,
        &remote("/docs"),
        &server,
        &remote("/docs"),
        &options(ConflictPolicy::Skip),
        &mut |_| {},
    );
    assert!(result.is_err());
    assert_eq!(server.get("/docs/docs"), None);
}

#[test]
fn copying_over_the_folder_that_holds_the_source_is_refused() {
    let dir = TestDir::new("copy_replaces_parent");
    let holder = dir.path.join("app");
    fs::create_dir(&holder).unwrap();
    fs::write(holder.join("app"), "binary").unwrap();

    let result = copy_between(
        &LocalBackend::new(),
        &Location::Local(holder.join("app")),
        &LocalBackend::new(),
        &Location::Local(dir.path.clone()),
        &options(ConflictPolicy::Replace),
        &mut |_| {},
    );

    assert!(result.is_err());
    assert_eq!(fs::read_to_string(holder.join("app")).unwrap(), "binary");
}

#[test]
fn moving_a_remote_entry_onto_itself_keeps_it() {
    let server = MemBackend::with(&[("/docs", None), ("/docs/a.txt", Some("a"))]);

    move_between(
        &server,
        &remote("/docs/a.txt"),
        &server,
        &remote("/docs"),
        &options(ConflictPolicy::Replace),
        &mut |_| {},
    )
    .unwrap();

    assert_eq!(server.get("/docs/a.txt"), Some(Some(b"a".to_vec())));
}

/// Moving or copying `a/x/x` into `a` merges it into `a/x`, where its own `x` lands on the source.
#[test]
fn a_merge_between_backends_that_reaches_its_own_source_is_refused() {
    let files = [
        ("a/x/x/f", "outer"),
        ("a/x/x/x/f", "inner"),
        ("a/x/x/x/g", "only"),
    ];
    for policy in [ConflictPolicy::Skip, ConflictPolicy::Replace] {
        for transfer in [move_between, copy_between] {
            let dir = TestDir::new("merge_reaches_source");
            fs::create_dir_all(dir.path.join("a/x/x/x")).unwrap();
            for (path, content) in files {
                fs::write(dir.path.join(path), content).unwrap();
            }
            let local = LocalBackend::new();

            let result = transfer(
                &local,
                &Location::Local(dir.path.join("a/x/x")),
                &local,
                &Location::Local(dir.path.join("a")),
                &options(policy),
                &mut |_| {},
            );

            assert!(result.is_err(), "{policy:?}");
            for (path, content) in files {
                let kept = fs::read_to_string(dir.path.join(path)).unwrap();
                assert_eq!(kept, content, "{path}");
            }
            assert!(!dir.path.join("a/x/x/g").exists());
            assert!(!dir.path.join("a/x/f").exists());

            let server = MemBackend::with(&[
                ("/a", None),
                ("/a/x", None),
                ("/a/x/x", None),
                ("/a/x/x/x", None),
                ("/a/x/x/f", Some("outer")),
                ("/a/x/x/x/f", Some("inner")),
                ("/a/x/x/x/g", Some("only")),
            ]);
            let before = server.tree.lock().unwrap().clone();

            let result = transfer(
                &server,
                &remote("/a/x/x"),
                &server,
                &remote("/a"),
                &options(policy),
                &mut |_| {},
            );

            assert!(result.is_err(), "{policy:?}");
            assert_eq!(*server.tree.lock().unwrap(), before);
        }
    }
}

#[test]
fn a_remote_folder_still_merges_into_the_one_that_holds_it() {
    let server = MemBackend::with(&[
        ("/a", None),
        ("/a/x", None),
        ("/a/x/x", None),
        ("/a/x/x/f", Some("f")),
    ]);

    move_between(
        &server,
        &remote("/a/x/x"),
        &server,
        &remote("/a"),
        &options(ConflictPolicy::Replace),
        &mut |_| {},
    )
    .unwrap();

    assert_eq!(server.get("/a/x/f"), Some(Some(b"f".to_vec())));
    assert_eq!(server.get("/a/x/x"), None);
}

/// Replacing the folder that holds the source with a file is refused before the other entries
/// replace anything. The names sort before `x`, so without that they would be replaced first.
#[test]
fn a_file_facing_the_folder_that_holds_the_source_is_refused_up_front_between_backends() {
    let nodes = [
        ("/a", None),
        ("/a/x", None),
        ("/a/x/d", None),
        ("/a/x/d/old", Some("old")),
        ("/a/x/k", Some("old")),
        ("/a/x/x", None),
        ("/a/x/x/d", Some("new")),
        ("/a/x/x/k", Some("new")),
        ("/a/x/x/x", Some("file")),
    ];
    for transfer in [move_between, copy_between] {
        let server = MemBackend::with(&nodes);
        let before = server.tree.lock().unwrap().clone();

        let result = transfer(
            &server,
            &remote("/a/x/x"),
            &server,
            &remote("/a"),
            &options(ConflictPolicy::Replace),
            &mut |_| {},
        );

        assert!(result.is_err());
        assert_eq!(*server.tree.lock().unwrap(), before);
    }
}

/// Symlinks are not copied between backends, so one never faces the folder in the target.
#[cfg(unix)]
#[test]
fn a_symlink_facing_the_source_does_not_stop_a_copy_between_backends() {
    let dir = TestDir::new("symlink_faces_source");
    let src = dir.path.join("x/x");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("f"), "f").unwrap();
    std::os::unix::fs::symlink("f", src.join("x")).unwrap();

    copy_between(
        &LocalBackend::new(),
        &Location::Local(src.clone()),
        &LocalBackend::new(),
        &Location::Local(dir.path.clone()),
        &options(ConflictPolicy::Replace),
        &mut |_| {},
    )
    .unwrap();

    assert_eq!(fs::read_to_string(dir.path.join("x/f")).unwrap(), "f");
    assert!(src.join("x").is_symlink());
}

/// A server that opens one entry by several paths: `resolve` gives the path the entry is kept at.
struct AliasingBackend {
    files: MemBackend,
    resolve: fn(&Path) -> PathBuf,
    tells: Tells,
    denies_id: fn(&Path) -> bool,
    /// As FTP does: `stat` looks for the exact name in the listing of the parent.
    stats_by_listing: bool,
    /// As Samba does for names that Windows cannot hold, which it gives another name.
    lists_twice: fn(&Path) -> bool,
    /// A file that the folder `docs` lists, under a name that is none.
    lists_in_docs: Option<&'static str>,
}

#[derive(Clone, Copy, PartialEq)]
enum Tells {
    Nothing,
    RealPath,
    FolderId,
}

const TELLING: [Tells; 2] = [Tells::RealPath, Tells::FolderId];

impl AliasingBackend {
    fn new(nodes: &[(&str, Option<&str>)], resolve: fn(&Path) -> PathBuf, tells: Tells) -> Self {
        Self {
            files: MemBackend::with(nodes),
            resolve,
            tells,
            denies_id: |_| false,
            stats_by_listing: false,
            lists_twice: |_| false,
            lists_in_docs: None,
        }
    }

    fn ignoring_case(nodes: &[(&str, Option<&str>)], stats_by_listing: bool) -> Self {
        let resolve = |path: &Path| path.to_string_lossy().to_lowercase().into();
        Self {
            stats_by_listing,
            ..Self::new(nodes, resolve, Tells::Nothing)
        }
    }

    /// `/link` is a symlink to `/a/x`.
    fn with_link(nodes: &[(&str, Option<&str>)], tells: Tells) -> Self {
        let resolve = |path: &Path| match path.strip_prefix("/link") {
            Ok(rest) => {
                let target = PathBuf::from("/a/x");
                rest.iter().fold(target, |dir, name| dir.join(name))
            }
            Err(_) => path.to_path_buf(),
        };
        Self::new(nodes, resolve, tells)
    }

    fn real(&self, location: &Location) -> Location {
        Location::Remote {
            profile_id: "mem".into(),
            path: (self.resolve)(location.path()),
        }
    }

    fn nodes(&self) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
        self.files.tree.lock().unwrap().clone()
    }
}

impl Backend for AliasingBackend {
    fn list(&self, location: &Location) -> Result<Listing, BackendError> {
        let mut entries = self.files.list(&self.real(location))?.into_entries();
        let twins = entries.iter().filter(|e| (self.lists_twice)(e.path()));
        let twins: Vec<_> = twins.cloned().collect();
        entries.extend(twins);
        if location.path().ends_with("docs") {
            let named = |name: &str| Entry::new(name.into(), location.path().join(name), false);
            entries.extend(self.lists_in_docs.map(named));
        }
        Ok(Listing::new(entries))
    }

    fn stat(&self, location: &Location) -> Result<EntryMeta, BackendError> {
        if let (true, Some(parent)) = (self.stats_by_listing, location.parent()) {
            let listing = self.list(&parent)?;
            if !listing
                .iter()
                .any(|e| Some(e.name()) == location.file_name())
            {
                return Err(not_found());
            }
        }
        self.files.stat(&self.real(location))
    }

    fn canonicalize(&self, location: &Location) -> Result<Location, BackendError> {
        if self.tells != Tells::RealPath {
            return Err(BackendError::Unsupported);
        }
        let real = self.real(location);
        self.files.stat(&real).map(|_| real)
    }

    fn folder_id(&self, location: &Location) -> Result<Option<FolderId>, BackendError> {
        let real = self.real(location);
        if self.tells != Tells::FolderId || self.files.stat(&real)?.kind != EntryKind::Dir {
            return Ok(None);
        }
        if (self.denies_id)(location.path()) {
            return Err(io::Error::from(io::ErrorKind::PermissionDenied).into());
        }
        let mut hasher = DefaultHasher::new();
        real.hash(&mut hasher);
        Ok(Some(FolderId {
            share: "mem".into(),
            index: hasher.finish(),
            created: None,
        }))
    }

    fn open_read(&self, location: &Location) -> Result<Box<dyn Read + Send>, BackendError> {
        self.files.open_read(&self.real(location))
    }

    fn open_write(&self, location: &Location) -> Result<Box<dyn Write + Send>, BackendError> {
        self.files.open_write(&self.real(location))
    }

    fn rename(&self, from: &Location, to: &Location) -> Result<(), BackendError> {
        self.files.rename(&self.real(from), &self.real(to))
    }

    fn create_dir(&self, location: &Location) -> Result<(), BackendError> {
        self.files.create_dir(&self.real(location))
    }

    fn remove_dir(&self, location: &Location) -> Result<(), BackendError> {
        self.files.remove_dir(&self.real(location))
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
            .delete_permanently(&self.real(location), confirmed)
    }
}

/// Runs each `(from, dest_dir)` as a move and as a copy, on a fresh server each time, and expects
/// it to be refused with nothing changed.
fn assert_refused(
    server: impl Fn() -> AliasingBackend,
    policies: &[ConflictPolicy],
    cases: &[(&str, &str)],
) {
    for (from, dest_dir) in cases {
        for policy in policies {
            for transfer in [move_between, copy_between] {
                let server = server();
                let before = server.nodes();

                let result = transfer(
                    &server,
                    &remote(from),
                    &server,
                    &remote(dest_dir),
                    &options(*policy),
                    &mut |_| {},
                );

                assert!(result.is_err(), "{from} to {dest_dir}, {policy:?}");
                assert_eq!(server.nodes(), before, "{from} to {dest_dir}, {policy:?}");
            }
        }
    }
}

const SKIP_AND_REPLACE: [ConflictPolicy; 2] = [ConflictPolicy::Skip, ConflictPolicy::Replace];

#[test]
fn a_folder_does_not_go_into_itself_on_a_server_that_ignores_case() {
    for stats_by_listing in [false, true] {
        let server = || {
            let nodes = [
                ("/docs", None),
                ("/docs/a.txt", Some("a")),
                ("/docs/sub", None),
            ];
            AliasingBackend::ignoring_case(&nodes, stats_by_listing)
        };
        assert_refused(
            server,
            &SKIP_AND_REPLACE,
            &[("/docs", "/Docs/sub"), ("/docs", "/Docs")],
        );
    }
}

/// Moving `a/App/app` into `a` lands on `a/App`, which holds it.
#[test]
fn the_folder_that_holds_the_source_is_kept_on_a_server_that_ignores_case() {
    let cases = [
        ("/a/App/app", "/a"),
        ("/a/app/app", "/A"),
        ("/A/APP/app", "/a"),
    ];
    for stats_by_listing in [false, true] {
        let folder = || {
            let nodes = [
                ("/a", None),
                ("/a/app", None),
                ("/a/app/app", None),
                ("/a/app/app/app", None),
                ("/a/app/app/app/g", Some("only")),
            ];
            AliasingBackend::ignoring_case(&nodes, stats_by_listing)
        };
        assert_refused(folder, &SKIP_AND_REPLACE, &cases);

        let holding_a_file = || {
            let nodes = [
                ("/a", None),
                ("/a/app", None),
                ("/a/app/app", None),
                ("/a/app/app/app", Some("binary")),
            ];
            AliasingBackend::ignoring_case(&nodes, stats_by_listing)
        };
        assert_refused(holding_a_file, &[ConflictPolicy::Replace], &cases);

        let file = || {
            let nodes = [
                ("/a", None),
                ("/a/app", None),
                ("/a/app/app", Some("binary")),
            ];
            AliasingBackend::ignoring_case(&nodes, stats_by_listing)
        };
        assert_refused(file, &[ConflictPolicy::Replace], &cases);
    }
}

#[test]
fn a_path_that_goes_up_is_refused_when_the_server_does_not_resolve_it() {
    let server = || {
        let resolve = |path: &Path| {
            let mut real = PathBuf::new();
            for name in path {
                if name == ".." {
                    real.pop();
                } else {
                    real.push(name);
                }
            }
            real
        };
        let nodes = [
            ("/app", None),
            ("/app/app", Some("binary")),
            ("/app/f", Some("f")),
        ];
        AliasingBackend::new(&nodes, resolve, Tells::Nothing)
    };
    assert_refused(
        server,
        &SKIP_AND_REPLACE,
        &[
            ("/app/app", "/app/.."),
            ("/app/f", "/app/../app"),
            ("/app/../app/f", "/app"),
        ],
    );
}

#[test]
fn a_folder_reached_through_a_symlink_on_the_server_is_recognised() {
    for tells in TELLING {
        let server = || {
            let nodes = [
                ("/a", None),
                ("/a/x", None),
                ("/a/x/x", None),
                ("/a/x/x/f", Some("f")),
                ("/a/x/x/x", None),
                ("/a/x/x/x/g", Some("only")),
            ];
            AliasingBackend::with_link(&nodes, tells)
        };
        assert_refused(
            server,
            &SKIP_AND_REPLACE,
            &[("/link/x", "/a"), ("/a/x", "/link/x"), ("/a", "/link")],
        );

        for (from, dest_dir) in [("/link/x", "/a/x"), ("/a/x/x", "/link")] {
            let server = server();
            let before = server.nodes();
            let tree = server.files.tree.clone();
            let session = Mutex::new(Some(server));
            let connection = ReconnectingBackend::new(
                move || Ok(Box::new(session.lock().unwrap().take().unwrap())),
                RetryPolicy::default(),
            )
            .unwrap();
            let dest = remote(dest_dir);
            assert!(AlreadyIn::new(&dest, &connection)
                .holds(&remote(from))
                .unwrap());
            move_between(
                &connection,
                &remote(from),
                &connection,
                &dest,
                &options(ConflictPolicy::Replace),
                &mut |_| {},
            )
            .unwrap();
            assert_eq!(*tree.lock().unwrap(), before, "{from} to {dest_dir}");
        }
    }
}

/// `/link/y/x` is `/a/x/y/x`, so none of the folders above it as typed is the target `/a/x`.
#[test]
fn a_symlink_below_the_target_does_not_hide_the_source() {
    for tells in TELLING {
        let folder = || {
            let nodes = [
                ("/a", None),
                ("/a/x", None),
                ("/a/x/y", None),
                ("/a/x/y/x", None),
                ("/a/x/y/x/y", None),
                ("/a/x/y/x/y/x", None),
                ("/a/x/y/x/y/x/g", Some("only")),
            ];
            AliasingBackend::with_link(&nodes, tells)
        };
        assert_refused(folder, &SKIP_AND_REPLACE, &[("/link/y/x", "/a")]);

        let file = || {
            let nodes = [
                ("/a", None),
                ("/a/x", None),
                ("/a/x/y", None),
                ("/a/x/y/x", Some("binary")),
            ];
            AliasingBackend::with_link(&nodes, tells)
        };
        assert_refused(file, &[ConflictPolicy::Replace], &[("/link/y/x", "/a")]);
    }
}

#[test]
fn nothing_is_replaced_when_the_id_of_a_folder_cannot_be_read() {
    let nodes = [
        ("/a", None),
        ("/a/x", None),
        ("/a/x/f", Some("f")),
        ("/a/x/x", Some("binary")),
    ];
    let denied: [fn(&Path) -> bool; 2] = [
        |path| path == Path::new("/link"),
        |path| path == Path::new("/a/x"),
    ];
    for denies_id in denied {
        for (from, dest_dir) in [("/link/f", "/a/x"), ("/link/x", "/a")] {
            let server = AliasingBackend {
                denies_id,
                ..AliasingBackend::with_link(&nodes, Tells::FolderId)
            };
            let before = server.nodes();

            let result = move_between(
                &server,
                &remote(from),
                &server,
                &remote(dest_dir),
                &options(ConflictPolicy::Replace),
                &mut |_| {},
            );

            assert!(result.is_err(), "{from} to {dest_dir}");
            assert_eq!(server.nodes(), before, "{from} to {dest_dir}");
        }
    }
}

#[test]
fn a_root_that_cannot_be_opened_does_not_stop_the_transfers_below_it() {
    for from in ["/a/x", "/a/f"] {
        for transfer in [move_between, copy_between] {
            let nodes = [
                ("/a", None),
                ("/a/x", None),
                ("/a/x/g", Some("g")),
                ("/a/f", Some("f")),
                ("/b", None),
                ("/b/x", None),
            ];
            let server = AliasingBackend {
                denies_id: |path| path == Path::new("/"),
                ..AliasingBackend::with_link(&nodes, Tells::FolderId)
            };

            transfer(
                &server,
                &remote(from),
                &server,
                &remote("/b"),
                &options(ConflictPolicy::Replace),
                &mut |_| {},
            )
            .unwrap();

            let arrived = if from == "/a/x" { "/b/x/g" } else { "/b/f" };
            assert!(server.files.get(arrived).is_some());
        }
    }
}

#[test]
fn folders_that_differ_only_in_case_are_told_apart() {
    let server = MemBackend::with(&[
        ("/docs", None),
        ("/docs/a.txt", Some("a")),
        ("/Docs", None),
        ("/Docs/sub", None),
    ]);
    copy_between(
        &server,
        &remote("/docs"),
        &server,
        &remote("/Docs/sub"),
        &options(ConflictPolicy::Replace),
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(
        server.get("/Docs/sub/docs/a.txt"),
        Some(Some(b"a".to_vec()))
    );

    // `/a/app` is a new folder beside `/a/App`.
    let server = MemBackend::with(&[
        ("/a", None),
        ("/a/App", None),
        ("/a/App/app", None),
        ("/a/App/app/app", None),
        ("/a/App/app/app/g", Some("only")),
    ]);
    move_between(
        &server,
        &remote("/a/App/app"),
        &server,
        &remote("/a"),
        &options(ConflictPolicy::Replace),
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(server.get("/a/app/app/g"), Some(Some(b"only".to_vec())));
    assert_eq!(server.get("/a/App"), Some(None));
    assert_eq!(server.get("/a/App/app"), None);
}

#[test]
fn hidden_entries_of_a_local_folder_go_with_the_rest() {
    let transfers = [copy_between, move_between];
    for (transfer, removes_source) in transfers.into_iter().zip([false, true]) {
        let dir = TestDir::new("transfer_hidden");
        let src = dir.path.join("docs");
        fs::create_dir_all(src.join(".git")).unwrap();
        fs::write(src.join("a.txt"), "a").unwrap();
        fs::write(src.join(".env"), "only copy").unwrap();
        fs::write(src.join(".git/config"), "config").unwrap();
        let server = MemBackend::with(&[("/dest", None)]);
        let mut total = 0;

        let outcome = transfer(
            &LocalBackend::new(),
            &Location::Local(src.clone()),
            &server,
            &remote("/dest"),
            &options(ConflictPolicy::Replace),
            &mut |progress| total = progress.bytes_total,
        )
        .unwrap();

        assert_eq!(outcome, CopyOutcome::Completed);
        for (path, content) in [
            ("/dest/docs/a.txt", "a"),
            ("/dest/docs/.env", "only copy"),
            ("/dest/docs/.git/config", "config"),
        ] {
            assert_eq!(server.get(path), Some(Some(content.into())), "{path}");
        }
        assert_eq!(total, "aonly copyconfig".len() as u64);
        assert_eq!(src.exists(), !removes_source);
    }
}

#[test]
fn a_move_keeps_the_hidden_files_that_it_did_not_copy() {
    let dir = TestDir::new("keep_hidden");
    let src = dir.path.join("docs");
    fs::create_dir(&src).unwrap();
    fs::write(src.join("a.txt"), "a").unwrap();
    fs::write(src.join(".env"), "new").unwrap();
    let server = MemBackend::with(&[
        ("/dest", None),
        ("/dest/docs", None),
        ("/dest/docs/.env", Some("old")),
    ]);

    let outcome = move_between(
        &LocalBackend::new(),
        &Location::Local(src.clone()),
        &server,
        &remote("/dest"),
        &options(ConflictPolicy::Skip),
        &mut |progress| {
            if progress.bytes_done == progress.bytes_total {
                fs::write(src.join(".late"), "late").unwrap();
            }
        },
    )
    .unwrap();

    assert_eq!(outcome, CopyOutcome::Completed);
    assert_eq!(server.get("/dest/docs/.env"), Some(Some("old".into())));
    assert_eq!(server.get("/dest/docs/a.txt"), Some(Some("a".into())));
    assert_eq!(fs::read_to_string(src.join(".env")).unwrap(), "new");
    assert_eq!(fs::read_to_string(src.join(".late")).unwrap(), "late");
    assert!(!src.join("a.txt").exists());
}

/// Explorer sets the attribute on every folder with an icon of its own.
#[cfg(windows)]
#[test]
fn a_read_only_local_folder_is_moved_to_a_server() {
    let dir = TestDir::new("move_read_only");
    let src = dir.path.join("docs");
    fs::create_dir(&src).unwrap();
    fs::write(src.join("a.txt"), "a").unwrap();
    fs::write(src.join("desktop.ini"), "icon").unwrap();
    let hidden = std::process::Command::new("attrib")
        .arg("+h")
        .arg(src.join("desktop.ini"))
        .status()
        .unwrap();
    assert!(hidden.success());
    kwati_core::apply_windows_readonly(&src, true).unwrap();
    let server = MemBackend::with(&[("/dest", None)]);

    move_between(
        &LocalBackend::new(),
        &Location::Local(src.clone()),
        &server,
        &remote("/dest"),
        &options(ConflictPolicy::Replace),
        &mut |_| {},
    )
    .unwrap();

    assert_eq!(server.get("/dest/docs/a.txt"), Some(Some(b"a".to_vec())));
    assert_eq!(
        server.get("/dest/docs/desktop.ini"),
        Some(Some(b"icon".to_vec()))
    );
    assert!(!src.exists());
}

#[cfg(windows)]
#[test]
fn a_read_only_folder_that_holds_something_stays_as_it_was() {
    let dir = TestDir::new("remove_read_only");
    let folder = dir.path.join("docs");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("a.txt"), "a").unwrap();
    kwati_core::apply_windows_readonly(&folder, true).unwrap();

    let removed = LocalBackend::new().remove_dir(&Location::Local(folder.clone()));

    assert!(removed.is_err());
    assert_eq!(fs::read_to_string(folder.join("a.txt")).unwrap(), "a");
    assert!(fs::metadata(&folder).unwrap().permissions().readonly());
}

#[cfg(windows)]
#[test]
fn a_local_folder_that_holds_links_to_folders_is_moved_to_a_server() {
    let dir = TestDir::new("move_dir_links");
    let target = dir.path.join("target");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("keep.txt"), "keep").unwrap();
    let src = dir.path.join("docs");
    fs::create_dir(&src).unwrap();
    fs::write(src.join("a.txt"), "a").unwrap();
    std::os::windows::fs::symlink_dir(&target, src.join("symlink")).unwrap();
    let junction = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(src.join("junction"))
        .arg(&target)
        .status()
        .unwrap();
    assert!(junction.success());
    let server = MemBackend::with(&[("/dest", None)]);

    move_between(
        &LocalBackend::new(),
        &Location::Local(src.clone()),
        &server,
        &remote("/dest"),
        &options(ConflictPolicy::Replace),
        &mut |_| {},
    )
    .unwrap();

    assert_eq!(server.get("/dest/docs/a.txt"), Some(Some(b"a".to_vec())));
    assert!(!src.exists());
    assert_eq!(fs::read_to_string(target.join("keep.txt")).unwrap(), "keep");
}

/// Both are kept, as the user only agreed to replace what was there.
#[test]
fn entries_whose_names_are_one_for_the_server_all_arrive() {
    let entries = [
        ("/docs", None),
        ("/docs/A.txt", Some("upper")),
        ("/docs/a.txt", Some("lower")),
        ("/docs/Sub", None),
        ("/docs/Sub/f", Some("in upper")),
        ("/docs/sub", None),
        ("/docs/sub/f", Some("in lower")),
    ];
    let new = ["upper", "lower", "in upper", "in lower"];
    for moves in [true, false] {
        for policy in SKIP_AND_REPLACE {
            for (old, replaced) in [(false, false), (true, policy == ConflictPolicy::Replace)] {
                let src = MemBackend::with(&entries);
                let mut nodes = vec![("/b", None)];
                if old {
                    nodes.extend([("/b/docs", None), ("/b/docs/a.txt", Some("old"))]);
                    nodes.extend([("/b/docs/sub", None), ("/b/docs/sub/f", Some("old"))]);
                }
                let dst = AliasingBackend::ignoring_case(&nodes, false);
                let transfer = if moves { move_between } else { copy_between };

                transfer(
                    &src,
                    &remote("/docs"),
                    &dst,
                    &remote("/b"),
                    &options(policy),
                    &mut |_| {},
                )
                .unwrap();

                let case = format!("{moves} {policy:?} {old}");
                let contents = |nodes: BTreeMap<PathBuf, Option<Vec<u8>>>| {
                    let files = nodes.into_values().flatten();
                    let mut files: Vec<_> = files
                        .map(|content| String::from_utf8(content).unwrap())
                        .collect();
                    files.sort();
                    files
                };
                let arrived = contents(dst.nodes());
                let left = contents(src.tree.lock().unwrap().clone());
                let mut expected = new.map(String::from).to_vec();
                expected.sort();
                if old && !replaced {
                    assert_eq!(arrived, ["old", "old"], "{case}");
                    assert_eq!(left, expected, "{case}");
                } else {
                    assert_eq!(arrived, expected, "{case}");
                    assert_eq!(left.is_empty(), moves, "{case}");
                }
            }
        }
    }
}

#[test]
fn a_folder_that_lists_two_entries_under_one_name_is_refused() {
    let dir = TestDir::new("listed_twice");
    for transfer in [move_between, copy_between] {
        let nodes = [
            ("/docs", None),
            ("/docs/sub", None),
            ("/docs/sub/N~1", Some("n")),
        ];
        let mut src = AliasingBackend::new(&nodes, Path::to_path_buf, Tells::Nothing);
        src.lists_twice = |path| path.ends_with("N~1");
        let before = src.nodes();

        let result = transfer(
            &src,
            &remote("/docs"),
            &LocalBackend::new(),
            &Location::Local(dir.path.clone()),
            &options(ConflictPolicy::Replace),
            &mut |_| {},
        );

        assert!(result.unwrap_err().to_string().contains("N~1"));
        assert_eq!(src.nodes(), before);
        assert_eq!(fs::read_dir(&dir.path).unwrap().count(), 0);
    }
}

/// Only what was there when the user chose to replace may go.
#[test]
fn what_others_put_in_the_target_meanwhile_is_kept() {
    for moves in [true, false] {
        for policy in [
            ConflictPolicy::Skip,
            ConflictPolicy::Replace,
            ConflictPolicy::KeepBoth,
        ] {
            let src = MemBackend::with(&[("/a.txt", Some("mine"))]);
            let partial = ("/b/.a.txt.kwati-partial", Some("other copy"));
            let dst = MemBackend::with(&[("/b", None), partial]);
            let transfer = if moves { move_between } else { copy_between };

            transfer(
                &src,
                &remote("/a.txt"),
                &dst,
                &remote("/b"),
                &options(policy),
                &mut |progress| {
                    if progress.bytes_done > 0 {
                        let mut tree = dst.tree.lock().unwrap();
                        tree.insert("/b/a.txt".into(), Some(b"theirs".to_vec()));
                    }
                },
            )
            .unwrap();

            let case = format!("{moves} {policy:?}");
            let content = |path: &str| dst.get(path).map(|node| node.unwrap());
            let skips = policy == ConflictPolicy::Skip;
            let arrived = (!skips).then(|| b"mine".to_vec());
            assert_eq!(content("/b/a.txt"), Some(b"theirs".into()), "{case}");
            assert_eq!(content(partial.0), Some(b"other copy".into()), "{case}");
            assert_eq!(content("/b/a (1).txt"), arrived, "{case}");
            assert_eq!(src.get("/a.txt").is_some(), !moves || skips, "{case}");
            assert_eq!(dst.nodes().len(), if skips { 4 } else { 5 }, "{case}");
        }
    }
}

#[test]
fn a_cancelled_transfer_keeps_what_others_put_in_its_folders() {
    let src = MemBackend::with(&[("/d", None), ("/d/f", Some("mine"))]);
    let dst = MemBackend::with(&[("/b", None)]);
    let options = options(ConflictPolicy::Skip);

    let outcome = copy_between(
        &src,
        &remote("/d"),
        &dst,
        &remote("/b"),
        &options,
        &mut |progress| {
            if progress.bytes_done > 0 {
                let mut tree = dst.tree.lock().unwrap();
                tree.insert("/b/d/theirs".into(), Some(b"theirs".to_vec()));
                options.cancel.store(true, Ordering::Relaxed);
            }
        },
    )
    .unwrap();

    assert_eq!(outcome, CopyOutcome::Cancelled);
    assert!(dst.get("/b/d/theirs").is_some());
    assert_eq!(dst.nodes().len(), 4);
}

/// The server may take two names for one that differ in more than letter case, as the two forms of
/// an accented letter.
#[test]
fn a_folder_of_the_job_is_known_under_another_form_of_its_name() {
    const COMPOSED: &str = "caf\u{e9}";
    const DECOMPOSED: &str = "cafe\u{301}";
    let composed = |path: &Path| {
        let path = path.to_string_lossy();
        path.replace(DECOMPOSED, COMPOSED).into()
    };
    for is_folder in [false, true] {
        for existed in [false, true] {
            for (first, second) in [(COMPOSED, DECOMPOSED), (DECOMPOSED, COMPOSED)] {
                let [first, second] = [first, second].map(|name| format!("/docs/{name}"));
                let [in_first, in_second] = [&first, &second].map(|dir| format!("{dir}/f"));
                let mut nodes = vec![("/docs", None), (&first, None), (&in_first, Some("first"))];
                if is_folder {
                    nodes.extend([(second.as_str(), None), (&in_second, Some("second"))]);
                } else {
                    nodes.push((&second, Some("second")));
                }
                let src = MemBackend::with(&nodes);
                let old = format!("/b/docs/{COMPOSED}");
                let mut nodes = vec![("/b", None)];
                if existed {
                    nodes.extend([("/b/docs", None), (&old, None)]);
                }
                let dst = AliasingBackend::new(&nodes, composed, Tells::Nothing);

                move_between(
                    &src,
                    &remote("/docs"),
                    &dst,
                    &remote("/b"),
                    &options(ConflictPolicy::Replace),
                    &mut |_| {},
                )
                .unwrap();

                let mut arrived: Vec<_> = dst.nodes().into_values().flatten().collect();
                arrived.sort();
                assert_eq!(
                    arrived,
                    [b"first".to_vec(), b"second".to_vec()],
                    "{first:?} {existed} {is_folder}"
                );
            }
        }
    }
}

/// Whatever a backend lets through.
#[test]
fn nothing_is_written_out_of_the_local_target() {
    let nodes = [
        ("/docs", None),
        ("/docs/../planted", Some("p")),
        ("/planted", Some("p")),
    ];
    let mut src = AliasingBackend::new(&nodes, Path::to_path_buf, Tells::Nothing);
    for name in ["../planted", "/planted"] {
        src.lists_in_docs = Some(name);
        let dir = TestDir::new("planted");

        let result = copy_between(
            &src,
            &remote("/docs"),
            &LocalBackend::new(),
            &Location::Local(dir.path.clone()),
            &options(ConflictPolicy::Replace),
            &mut |_| {},
        );

        assert!(result.unwrap_err().to_string().contains(name));
        assert_eq!(fs::read_dir(&dir.path).unwrap().count(), 0, "{name}");
    }
}

/// With the same size, only the time tells.
#[test]
fn a_move_keeps_a_file_that_changed_after_it_was_copied() {
    let dir = TestDir::new("changed");
    let docs = dir.path.join("docs");
    fs::create_dir(&docs).unwrap();
    fs::write(docs.join("a"), "old").unwrap();
    fs::write(docs.join("b"), "b").unwrap();
    let dst = MemBackend::with(&[("/b", None)]);
    let change = |progress: Progress| {
        if progress.bytes_done == progress.bytes_total {
            fs::write(docs.join("a"), "new").unwrap();
            let file = fs::File::options()
                .write(true)
                .open(docs.join("a"))
                .unwrap();
            file.set_modified(std::time::SystemTime::now() + Duration::from_secs(5))
                .unwrap();
        }
    };

    let result = move_between(
        &LocalBackend::new(),
        &Location::Local(docs.clone()),
        &dst,
        &remote("/b"),
        &options(ConflictPolicy::Skip),
        &mut { change },
    );

    let err = result.unwrap_err().to_string();
    assert!(err.contains("changed during the move"), "{err}");
    assert_eq!(fs::read(docs.join("a")).unwrap(), b"new");
    assert!(!docs.join("b").exists());
    assert_eq!(dst.get("/b/docs/a"), Some(Some(b"old".to_vec())));
}

/// Someone puts the folder `gone` in the place of the link `l` when it is about to be removed.
#[cfg(unix)]
struct SwappingBackend(LocalBackend);

#[cfg(unix)]
impl SwappingBackend {
    fn swap(&self, location: &Location) {
        if location.path().ends_with("l") {
            fs::remove_file(location.path()).unwrap();
            fs::create_dir(location.path()).unwrap();
            fs::write(location.path().join("new"), "new").unwrap();
        }
    }
}

#[cfg(unix)]
impl Backend for SwappingBackend {
    fn list(&self, location: &Location) -> Result<Listing, BackendError> {
        self.0.list(location)
    }

    fn stat(&self, location: &Location) -> Result<EntryMeta, BackendError> {
        self.0.stat(location)
    }

    fn open_read(&self, location: &Location) -> Result<Box<dyn Read + Send>, BackendError> {
        self.0.open_read(location)
    }

    fn remove_dir(&self, location: &Location) -> Result<(), BackendError> {
        self.0.remove_dir(location)
    }

    fn remove_links(&self, _: &Location, _: &[OsString]) -> Result<Vec<OsString>, BackendError> {
        Ok(Vec::new())
    }

    fn delete_unchanged(
        &self,
        location: &Location,
        version: &EntryVersion,
        confirmed: Confirmed,
    ) -> Result<bool, BackendError> {
        self.swap(location);
        self.0.delete_unchanged(location, version, confirmed)
    }

    fn delete_permanently(
        &self,
        location: &Location,
        confirmed: Confirmed,
    ) -> Result<(), BackendError> {
        self.swap(location);
        self.0.delete_permanently(location, confirmed)
    }
}

#[cfg(unix)]
#[test]
fn a_move_keeps_a_folder_put_in_the_place_of_a_link() {
    for from in ["t", "t/l"] {
        let dir = TestDir::new("swapped_link");
        let t = dir.path.join("t");
        fs::create_dir(&t).unwrap();
        fs::write(t.join("f"), "f").unwrap();
        std::os::unix::fs::symlink("f", t.join("l")).unwrap();
        let dst = MemBackend::with(&[("/b", None)]);

        let moved = move_between(
            &SwappingBackend(LocalBackend::new()),
            &Location::Local(dir.path.join(from)),
            &dst,
            &remote("/b"),
            &options(ConflictPolicy::Skip),
            &mut |_| {},
        );

        assert_eq!(fs::read(t.join("l/new")).unwrap(), b"new", "{from}");
        let err = moved.unwrap_err().to_string();
        assert!(err.contains("changed during the move"), "{err}");
    }
}

/// The server may run on Windows, which the client cannot tell.
#[cfg(unix)]
#[test]
fn a_name_that_windows_takes_for_a_way_out_is_not_written_to_a_server() {
    for (name, is_allowed) in [
        ("..\\..\\keep\\f", false),
        ("a\\..\\..\\f", false),
        ("..\\f", false),
        ("a\\..", false),
        ("\\f", false),
        (".\\f", false),
        (".\\sub\\f", false),
        ("a\\.\\f", false),
        ("\\\\host\\share\\f", false),
        ("C:\\f", false),
        ("a\\b", true),
        ("a..\\b", true),
        ("a:b", true),
        ("..f", true),
    ] {
        let file = format!("/t/{name}");
        let src = MemBackend::with(&[("/t", None), (&file, Some("f"))]);
        let dst = MemBackend::with(&[("/b", None)]);

        let moved = move_between(
            &src,
            &remote("/t"),
            &dst,
            &remote("/b"),
            &options(ConflictPolicy::Replace),
            &mut |_| {},
        );

        assert_eq!(moved.is_ok(), is_allowed, "{name}");
        assert_eq!(src.get(&file).is_some(), !is_allowed, "{name}");
        assert_eq!(dst.nodes().len(), if is_allowed { 4 } else { 2 }, "{name}");
    }
}
