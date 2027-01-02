//! Transfers within a server whose tree has symlinks that lead into the source.
#![cfg(unix)]

use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::{fs, process};

use kwati_core::{
    copy_between, move_between, Backend, BackendError, Confirmed, ConflictPolicy, CopyOptions,
    CopyOutcome, Entry, EntryKind, EntryMeta, FolderId, Listing, Location, Progress,
};

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    /// Lists a symlink as one, and tells the real path of a folder.
    Sftp,
    /// Shows what a symlink leads to, and tells the id of a folder.
    Smb,
    /// As [`Kind::Smb`], but tells nothing about a folder. Some FTP servers do this.
    Silent,
}

const KINDS: [Kind; 3] = [Kind::Sftp, Kind::Smb, Kind::Silent];

/// What the server does with the empty files that a move leaves to recognise its own source.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Marks {
    Normal,
    Hidden,
    /// It does not let the user delete them.
    Stuck,
}

type Late = Box<dyn FnOnce() + Send>;

/// A server that keeps its tree in a temporary folder.
struct Server {
    root: PathBuf,
    kind: Kind,
    marks: Marks,
    /// What someone else does when the first entry is deleted.
    late: Mutex<Option<Late>>,
    /// What someone else does when the links among the folders of `/a/x` were removed.
    after_links: Mutex<Option<Late>>,
}

impl Server {
    /// `nodes` are folders (`None`), files, and symlinks (`-> target`).
    fn new(kind: Kind, nodes: &[(&str, Option<&str>)]) -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let n = N.fetch_add(1, Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!("kwati-symlinks-{}-{n}", process::id()));
        fs::create_dir(&root).unwrap();
        let root = root.canonicalize().unwrap();
        for (path, content) in nodes {
            let path = root.join(path);
            match content {
                None => fs::create_dir(path).unwrap(),
                Some(content) => match content.strip_prefix("-> ") {
                    Some(target) => symlink(root.join(target), path).unwrap(),
                    None => fs::write(path, content).unwrap(),
                },
            }
        }
        Self {
            root,
            kind,
            marks: Marks::Normal,
            late: Mutex::new(None),
            after_links: Mutex::new(None),
        }
    }

    fn path(&self, location: &Location) -> PathBuf {
        self.root.join(location.path().strip_prefix("/").unwrap())
    }

    fn meta(&self, path: &Path) -> io::Result<fs::Metadata> {
        match self.kind {
            Kind::Sftp => path.symlink_metadata(),
            Kind::Smb | Kind::Silent => path.metadata(),
        }
    }

    fn marks_as(&self, marks: Marks, path: &Path) -> bool {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        self.marks == marks && name.starts_with("kwati-move-")
    }

    fn lists(&self, path: &Path) -> bool {
        // Samba leaves out the symlinks that lead nowhere.
        self.meta(path).is_ok() && !self.marks_as(Marks::Hidden, path)
    }

    /// Every entry with its content, symlinks as they are.
    fn tree(&self) -> Vec<(PathBuf, String)> {
        let mut tree = Vec::new();
        let mut pending = vec![self.root.clone()];
        while let Some(dir) = pending.pop() {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                let content = match path.read_link() {
                    Ok(target) => format!("-> {}", target.display()),
                    Err(_) if path.is_dir() => {
                        pending.push(path.clone());
                        "folder".into()
                    }
                    Err(_) => fs::read_to_string(&path).unwrap(),
                };
                tree.push((path.strip_prefix(&self.root).unwrap().into(), content));
            }
        }
        tree.sort();
        tree
    }

    fn delete(&self, path: &Path) -> io::Result<()> {
        if !self.meta(path)?.is_dir() {
            return fs::remove_file(path);
        }
        for entry in fs::read_dir(path)? {
            self.delete(&entry?.path())?;
        }
        fs::remove_dir(path).or_else(|_| fs::remove_file(path))
    }

    fn transfer(
        &self,
        moves: bool,
        from: &str,
        dest_dir: &str,
        policy: ConflictPolicy,
    ) -> Result<CopyOutcome, BackendError> {
        let run = if moves { move_between } else { copy_between };
        run(
            self,
            &remote(from),
            self,
            &remote(dest_dir),
            &CopyOptions::new(policy, Default::default()),
            &mut |_| {},
        )
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Backend for Server {
    fn list(&self, location: &Location) -> Result<Listing, BackendError> {
        let mut entries = Vec::new();
        for entry in fs::read_dir(self.path(location))? {
            let entry = entry?;
            if self.lists(&entry.path()) {
                let path = location.path().join(entry.file_name());
                entries.push(Entry::new(entry.file_name(), path, entry.path().is_dir()));
            }
        }
        Ok(Listing::new(entries))
    }

    fn stat(&self, location: &Location) -> Result<EntryMeta, BackendError> {
        let path = self.path(location);
        let meta = self.meta(&path)?;
        if !self.lists(&path) {
            return Err(io::Error::from(io::ErrorKind::NotFound).into());
        }
        let kind = match meta.file_type() {
            kind if kind.is_dir() => EntryKind::Dir,
            kind if kind.is_symlink() => EntryKind::Symlink,
            _ => EntryKind::File,
        };
        Ok(EntryMeta {
            kind,
            len: meta.len(),
        })
    }

    fn canonicalize(&self, location: &Location) -> Result<Location, BackendError> {
        if self.kind != Kind::Sftp {
            return Err(BackendError::Unsupported);
        }
        let real = self.path(location).canonicalize()?;
        let real = real.strip_prefix(&self.root).unwrap();
        Ok(remote(&format!("/{}", real.display())))
    }

    fn folder_id(&self, location: &Location) -> Result<Option<FolderId>, BackendError> {
        if self.kind != Kind::Smb {
            return Ok(None);
        }
        let meta = self.path(location).metadata()?;
        Ok(meta.is_dir().then(|| FolderId {
            share: String::new(),
            index: meta.ino(),
            created: None,
        }))
    }

    fn open_read(&self, location: &Location) -> Result<Box<dyn Read + Send>, BackendError> {
        Ok(Box::new(fs::File::open(self.path(location))?))
    }

    fn open_write(&self, location: &Location) -> Result<Box<dyn Write + Send>, BackendError> {
        Ok(Box::new(fs::File::create(self.path(location))?))
    }

    fn rename(&self, from: &Location, to: &Location) -> Result<(), BackendError> {
        Ok(fs::rename(self.path(from), self.path(to))?)
    }

    fn create_dir(&self, location: &Location) -> Result<(), BackendError> {
        Ok(fs::create_dir(self.path(location))?)
    }

    fn remove_links(
        &self,
        folder: &Location,
        names: &[OsString],
    ) -> Result<Vec<OsString>, BackendError> {
        let mut removed = Vec::new();
        for name in names {
            let path = self.path(folder).join(name);
            if path.is_symlink() {
                fs::remove_file(path)?;
                removed.push(name.clone());
            }
        }
        if folder.path() == Path::new("/a/x") {
            if let Some(late) = self.after_links.lock().unwrap().take() {
                late();
            }
        }
        Ok(removed)
    }

    fn delete_permanently(&self, location: &Location, _: Confirmed) -> Result<(), BackendError> {
        let path = self.path(location);
        if self.marks_as(Marks::Stuck, &path) {
            return Err(io::Error::from(io::ErrorKind::PermissionDenied).into());
        }
        self.stat(location)?;
        if !self.marks_as(Marks::Normal, &path) {
            if let Some(late) = self.late.lock().unwrap().take() {
                late();
            }
        }
        Ok(self.delete(&path)?)
    }

    fn remove_dir(&self, location: &Location) -> Result<(), BackendError> {
        let path = self.path(location);
        if fs::read_dir(&path)?.next().is_some() {
            return Err(io::Error::from(io::ErrorKind::DirectoryNotEmpty).into());
        }
        Ok(self.delete(&path)?)
    }
}

fn remote(path: &str) -> Location {
    Location::Remote {
        profile_id: "p".into(),
        path: path.into(),
    }
}

const POLICIES: [ConflictPolicy; 2] = [ConflictPolicy::Skip, ConflictPolicy::Replace];

/// `b/x` is `a/x`, so what the move writes is what it would delete next.
#[test]
fn a_folder_moved_onto_a_symlink_to_itself_is_kept() {
    let nodes = [
        ("a", None),
        ("a/x", None),
        ("a/x/f", Some("f")),
        ("a/x/empty", None),
        ("b", None),
        ("b/x", Some("-> a/x")),
    ];
    for kind in [Kind::Smb, Kind::Silent] {
        for policy in POLICIES {
            for moves in [true, false] {
                let server = Server::new(kind, &nodes);
                let before = server.tree();

                let result = server.transfer(moves, "/a/x", "/b", policy);

                // The copy is already there. The move cannot be done, and must not look done.
                assert_eq!(result.is_err(), moves, "{kind:?} {policy:?}");
                assert_eq!(server.tree(), before, "{kind:?} {policy:?} {moves}");
            }
        }
    }
}

#[test]
fn a_folder_that_merges_into_its_own_subfolder_is_kept() {
    for link in ["-> a/x/sub", "-> a/x/other"] {
        let nodes = [
            ("a", None),
            ("a/x", None),
            ("a/x/other", None),
            ("a/x/other/g", Some("g")),
            ("a/x/sub", None),
            ("a/x/sub/f", Some("f")),
            ("b", None),
            ("b/x", None),
            ("b/x/sub", Some(link)),
        ];
        for kind in [Kind::Smb, Kind::Silent] {
            for policy in POLICIES {
                let server = Server::new(kind, &nodes);
                let before = server.tree();

                assert!(server.transfer(true, "/a/x", "/b", policy).is_err());

                let after = server.tree();
                for entry in &before {
                    assert!(after.contains(entry), "{link} {kind:?} {policy:?}");
                }
                if kind == Kind::Smb {
                    assert_eq!(after, before, "{link} {policy:?}");
                }
            }
        }
    }
}

/// Each folder is listed after the copy wrote into it, so without an end it would find its own copy.
#[test]
fn a_folder_that_goes_into_itself_through_a_symlink_is_copied_once() {
    let nodes = [
        ("a", None),
        ("a/f", Some("f")),
        ("a/x", None),
        ("link", Some("-> a/x")),
    ];
    for moves in [true, false] {
        let server = Server::new(Kind::Silent, &nodes);
        let before = server.tree();

        let result = server.transfer(moves, "/a", "/link", ConflictPolicy::Skip);

        assert_eq!(result.is_err(), moves);
        let after = server.tree();
        assert!(before.iter().all(|entry| after.contains(entry)));
        assert!(!server.root.join("a/x/a/x/a").exists());
    }
}

/// The symlink itself is replaced, not what it leads to.
#[test]
fn a_file_moved_onto_a_symlink_to_itself_arrives() {
    let nodes = [
        ("a", None),
        ("a/f", Some("only")),
        ("b", None),
        ("b/f", Some("-> a/f")),
    ];
    for kind in KINDS {
        for moves in [true, false] {
            let server = Server::new(kind, &nodes);

            let replace = ConflictPolicy::Replace;
            server.transfer(moves, "/a/f", "/b", replace).unwrap();

            let b = server.root.join("b/f");
            assert!(!b.is_symlink());
            assert_eq!(fs::read_to_string(b).unwrap(), "only");
            assert_eq!(server.root.join("a/f").exists(), !moves, "{kind:?}");
        }
    }
}

/// The server does not tell that `link` is `a`.
#[test]
fn a_file_moved_into_its_own_folder_through_a_symlink_is_kept() {
    let nodes = [("a", None), ("a/f", Some("only")), ("link", Some("-> a"))];
    for policy in POLICIES {
        let server = Server::new(Kind::Silent, &nodes);
        let before = server.tree();

        let _ = server.transfer(true, "/a/f", "/link", policy);

        assert_eq!(server.tree(), before, "{policy:?}");
    }
}

#[test]
fn a_symlink_to_the_source_is_replaced_when_the_server_lists_it_as_one() {
    let nodes = [
        ("a", None),
        ("a/x", None),
        ("a/x/f", Some("f")),
        ("b", None),
        ("b/x", Some("-> a/x")),
    ];
    let server = Server::new(Kind::Sftp, &nodes);

    let replace = ConflictPolicy::Replace;
    server.transfer(true, "/a/x", "/b", replace).unwrap();

    let expected = [
        ("a", "folder"),
        ("b", "folder"),
        ("b/x", "folder"),
        ("b/x/f", "f"),
    ];
    let expected = expected.map(|(path, content)| (PathBuf::from(path), content.to_owned()));
    assert_eq!(server.tree(), expected);
}

/// Before the move the symlink leads nowhere, and after it to the files that have just arrived.
#[test]
fn a_symlink_in_the_source_to_where_it_arrives_does_not_delete_what_arrived() {
    for link in ["a/x/latest", "a/x/rel/latest"] {
        let nodes = [
            ("a", None),
            ("a/x", None),
            ("a/x/rel", None),
            ("a/x/rel/3", None),
            ("a/x/rel/3/f", Some("only")),
            (link, Some("-> b/x/rel/3")),
            ("b", None),
        ];
        for kind in [Kind::Smb, Kind::Silent] {
            for policy in POLICIES {
                let server = Server::new(kind, &nodes);

                server.transfer(true, "/a/x", "/b", policy).unwrap();

                let arrived = fs::read_to_string(server.root.join("b/x/rel/3/f"));
                assert_eq!(arrived.unwrap(), "only", "{link} {kind:?} {policy:?}");
                assert!(!server.root.join("a/x/rel/3").exists());
                // It was not copied, so it stays.
                assert!(server.root.join(link).is_symlink());
            }
        }
    }
}

#[test]
fn a_move_keeps_what_appears_in_the_source_meanwhile() {
    let nodes = [
        ("a", None),
        ("a/x", None),
        ("a/x/f", Some("f")),
        ("a/x/sub", None),
        ("a/x/sub/g", Some("g")),
        ("b", None),
    ];
    for kind in KINDS {
        let server = Server::new(kind, &nodes);
        let mut all_sent = |progress: Progress| {
            if progress.bytes_done == progress.bytes_total {
                fs::write(server.root.join("a/x/late"), "late").unwrap();
                fs::create_dir_all(server.root.join("a/x/new/folder")).unwrap();
            }
        };

        move_between(
            &server,
            &remote("/a/x"),
            &server,
            &remote("/b"),
            &CopyOptions::new(ConflictPolicy::Skip, Default::default()),
            &mut all_sent,
        )
        .unwrap();

        let expected = [
            ("a", "folder"),
            ("a/x", "folder"),
            ("a/x/late", "late"),
            ("a/x/new", "folder"),
            ("a/x/new/folder", "folder"),
            ("b", "folder"),
            ("b/x", "folder"),
            ("b/x/f", "f"),
            ("b/x/sub", "folder"),
            ("b/x/sub/g", "g"),
        ];
        let expected = expected.map(|(path, content)| (PathBuf::from(path), content.to_owned()));
        assert_eq!(server.tree(), expected, "{kind:?}");
    }
}

#[test]
fn a_move_keeps_what_the_symlinks_in_the_source_lead_to() {
    let nodes = [
        ("keep", None),
        ("keep/f", Some("f")),
        ("keep/sub", None),
        ("keep/sub/g", Some("g")),
        ("a", None),
        ("a/x", None),
        ("a/x/h", Some("h")),
        ("a/x/sub", None),
        ("a/x/link", Some("-> keep")),
        ("a/x/sub/link", Some("-> keep/sub")),
        ("b", None),
    ];
    for kind in KINDS {
        for from in ["a/x", "a/x/link"] {
            let server = Server::new(kind, &nodes);
            let is_kept = |(path, _): &(PathBuf, String)| path.starts_with("keep");
            let mut before = server.tree();
            before.retain(is_kept);

            let skip = ConflictPolicy::Skip;
            let moved = server.transfer(true, &format!("/{from}"), "/b", skip);

            let mut after = server.tree();
            after.retain(is_kept);
            assert_eq!(after, before, "{kind:?} {from} {moved:?}");
            if kind != Kind::Sftp {
                moved.unwrap();
                assert!(!server.root.join(from).is_symlink());
                assert!(!server.root.join(from).exists());
            }
        }
    }
}

/// Removing a large folder takes a while, and its contents are known from before.
#[test]
fn a_move_keeps_what_appears_while_it_removes_the_source() {
    let nodes = [
        ("a", None),
        ("a/x", None),
        ("a/x/f", Some("f")),
        ("a/x/sub", None),
        ("a/x/sub/g", Some("g")),
        ("b", None),
    ];
    for kind in KINDS {
        for late in ["a/x/late", "a/x/sub/late"] {
            let server = Server::new(kind, &nodes);
            let path = server.root.join(late);
            let write = move || fs::write(path, "late").unwrap();
            *server.late.lock().unwrap() = Some(Box::new(write));

            let skip = ConflictPolicy::Skip;
            server.transfer(true, "/a/x", "/b", skip).unwrap();

            let kept = fs::read_to_string(server.root.join(late));
            assert_eq!(kept.ok().as_deref(), Some("late"), "{kind:?} {late}");
            for (file, content) in [("x/f", "f"), ("x/sub/g", "g")] {
                assert!(!server.root.join("a").join(file).exists());
                let arrived = fs::read_to_string(server.root.join("b").join(file));
                assert_eq!(arrived.unwrap(), content);
            }
        }
    }
}

#[test]
fn a_move_keeps_what_a_folder_was_replaced_with_while_it_removes_the_source() {
    let nodes = [
        ("a", None),
        ("a/x", None),
        ("a/x/f", Some("f")),
        ("a/x/sub", None),
        ("a/x/sub/deep", None),
        ("a/x/sub/deep/g", Some("g")),
        ("b", None),
        ("keep", None),
        ("keep/deep", None),
        ("keep/deep/g", Some("other")),
    ];
    for kind in KINDS {
        let server = Server::new(kind, &nodes);
        let root = server.root.clone();
        let swap = move || {
            fs::rename(root.join("a/x/sub"), root.join("gone")).unwrap();
            symlink(root.join("keep"), root.join("a/x/sub")).unwrap();
        };
        *server.late.lock().unwrap() = Some(Box::new(swap));

        let moved = server.transfer(true, "/a/x", "/b", ConflictPolicy::Skip);

        for (file, content) in [
            ("keep/deep/g", "other"),
            ("gone/deep/g", "g"),
            ("b/x/sub/deep/g", "g"),
        ] {
            let kept = fs::read_to_string(server.root.join(file));
            let kept = kept.unwrap_or_default();
            assert_eq!(kept, content, "{kind:?} {file} {moved:?}");
        }
        let err = moved.unwrap_err().to_string();
        assert!(err.contains("/a/x/sub was replaced"), "{kind:?} {err}");
    }
}

/// It takes long to delete many files, and nothing looks at their folder for each.
#[test]
fn a_move_notices_soon_that_a_folder_of_many_files_was_replaced() {
    let files: Vec<_> = (0..100).map(|n| format!("{n}")).collect();
    for kind in KINDS {
        let server = Server::new(
            kind,
            &[("a", None), ("a/x", None), ("b", None), ("keep", None)],
        );
        for file in &files {
            fs::write(server.root.join("a/x").join(file), "moved").unwrap();
            fs::write(server.root.join("keep").join(file), "other").unwrap();
        }
        let root = server.root.clone();
        let swap = move || {
            fs::rename(root.join("a/x"), root.join("gone")).unwrap();
            symlink(root.join("keep"), root.join("a/x")).unwrap();
        };
        *server.late.lock().unwrap() = Some(Box::new(swap));

        let moved = server.transfer(true, "/a/x", "/b", ConflictPolicy::Skip);

        let kept = fs::read_dir(server.root.join("keep")).unwrap().count();
        assert!(kept >= 50, "{kind:?} {kept} {moved:?}");
        let err = moved.unwrap_err().to_string();
        assert!(err.contains("/a/x was replaced"), "{kind:?} {err}");
    }
}

/// What the folder is known by is from before it was copied.
#[test]
fn a_move_to_another_server_keeps_what_a_copied_folder_was_replaced_with() {
    let nodes = [
        ("a", None),
        ("a/x", None),
        ("a/x/sub", None),
        ("a/x/sub/g", Some("g")),
        ("keep", None),
        ("keep/g", Some("other")),
    ];
    for kind in [Kind::Smb, Kind::Silent] {
        let server = Server::new(kind, &nodes);
        let other = Server::new(kind, &[("b", None)]);
        let root = server.root.clone();
        let swap = move || {
            fs::rename(root.join("a/x/sub"), root.join("gone")).unwrap();
            symlink(root.join("keep"), root.join("a/x/sub")).unwrap();
        };
        *server.after_links.lock().unwrap() = Some(Box::new(swap));
        let dest = Location::Remote {
            profile_id: "other".into(),
            path: "/b".into(),
        };

        let moved = move_between(
            &server,
            &remote("/a/x"),
            &other,
            &dest,
            &CopyOptions::new(ConflictPolicy::Skip, Default::default()),
            &mut |_| {},
        );

        let kept = fs::read_to_string(server.root.join("keep/g")).unwrap_or_default();
        assert_eq!(kept, "other", "{kind:?} {moved:?}");
        let err = moved.unwrap_err().to_string();
        assert!(err.contains("/a/x/sub was replaced"), "{kind:?} {err}");
    }
}

/// The user may not write in `b/x`, and the move does not.
#[test]
fn a_folder_merges_through_one_that_is_read_only() {
    let nodes = [
        ("a", None),
        ("a/x", None),
        ("a/x/sub", None),
        ("a/x/sub/f", Some("f")),
        ("b", None),
        ("b/x", None),
        ("b/x/sub", None),
    ];
    for policy in POLICIES {
        let server = Server::new(Kind::Silent, &nodes);
        let merged = server.root.join("b/x");
        fs::set_permissions(&merged, fs::Permissions::from_mode(0o555)).unwrap();

        let result = server.transfer(true, "/a/x", "/b", policy);

        fs::set_permissions(&merged, fs::Permissions::from_mode(0o755)).unwrap();
        result.unwrap();
        assert_eq!(fs::read_to_string(merged.join("sub/f")).unwrap(), "f");
        assert!(!server.root.join("a/x").exists());
    }
}

#[test]
fn a_mark_that_cannot_be_deleted_does_not_stop_the_move() {
    let mut server = Server::new(
        Kind::Silent,
        &[("a", None), ("a/f", Some("f")), ("b", None)],
    );
    server.marks = Marks::Stuck;

    let replace = ConflictPolicy::Replace;
    server.transfer(true, "/a/f", "/b", replace).unwrap();

    assert!(server.root.join("b/f").exists());
    assert!(!server.root.join("a/f").exists());
}

#[test]
fn a_move_that_stops_names_the_mark_that_is_left() {
    for (marks, dest_dir) in [(Marks::Stuck, "/link"), (Marks::Hidden, "/b")] {
        let mut server = Server::new(
            Kind::Silent,
            &[
                ("a", None),
                ("a/f", Some("f")),
                ("link", Some("-> a")),
                ("b", None),
            ],
        );
        server.marks = marks;

        let replace = ConflictPolicy::Replace;
        let result = server.transfer(true, "/a/f", dest_dir, replace);

        let err = result.unwrap_err().to_string();
        assert!(server.root.join("a/f").exists(), "{marks:?}");
        let tree = server.tree();
        let is_mark = |path: &&PathBuf| path.to_string_lossy().contains("kwati-move-");
        let mark = tree.iter().map(|(path, _)| path).find(is_mark).unwrap();
        let mark = format!("{dest_dir}/{}", mark.file_name().unwrap().to_string_lossy());
        assert!(err.contains(&mark), "{err}");
    }
}
