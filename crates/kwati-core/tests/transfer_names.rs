//! Transfers to a server that opens one entry by several names, and lists the one that it got.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{self, Cursor, Read, Write};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kwati_core::{
    copy_between, move_between, Backend, BackendError, Confirmed, ConflictPolicy, CopyOptions,
    CopyOutcome, Entry, EntryKind, EntryMeta, Listing, Location, ReconnectingBackend, RetryPolicy,
};

const COMPOSED: &str = "\u{e9}";
const DECOMPOSED: &str = "e\u{301}";
/// The connection is lost when this is written.
const LOST: &[u8] = b"lost";

/// The name in the listing and the content, which a folder has not.
type Node = (String, Option<Vec<u8>>);

#[derive(Clone)]
struct Server {
    nodes: Arc<Mutex<BTreeMap<String, Node>>>,
    /// Gives one path for all those that lead to an entry.
    fold: fn(&str) -> String,
    /// As FTP does: `stat` looks for the exact name in the listing of the parent.
    stats_by_listing: bool,
    is_lost: Arc<AtomicBool>,
}

fn exact(path: &str) -> String {
    path.to_owned()
}

fn without_case_and_form(path: &str) -> String {
    path.to_lowercase().replace(DECOMPOSED, COMPOSED)
}

fn error(kind: io::ErrorKind) -> BackendError {
    io::Error::from(kind).into()
}

fn parent(path: &str) -> &str {
    path.rsplit_once('/').unwrap().0
}

/// Windows joins the names with a backslash.
fn path_of(location: &Location) -> String {
    let path = location.path().to_str().unwrap();
    path.replace(std::path::MAIN_SEPARATOR, "/")
}

fn at(server: &str, path: &str) -> Location {
    Location::Remote {
        profile_id: server.into(),
        path: path.into(),
    }
}

impl Server {
    fn new(fold: fn(&str) -> String, nodes: &[(&str, Option<&str>)]) -> Self {
        let server = Self {
            nodes: Arc::new(Mutex::new([(String::new(), (String::new(), None))].into())),
            fold,
            stats_by_listing: false,
            is_lost: Arc::default(),
        };
        for (path, content) in nodes {
            server.add(path, content.map(Into::into)).unwrap();
        }
        server
    }

    fn key(&self, location: &Location) -> String {
        (self.fold)(path_of(location).trim_end_matches('/'))
    }

    /// Fails as a request on a lost connection does.
    fn node(&self, key: &str) -> Result<Node, BackendError> {
        if self.is_lost.load(Ordering::Relaxed) {
            return Err(error(io::ErrorKind::BrokenPipe));
        }
        let node = self.nodes.lock().unwrap().get(key).cloned();
        node.ok_or_else(|| error(io::ErrorKind::NotFound))
    }

    fn add(&self, path: &str, content: Option<Vec<u8>>) -> Result<String, BackendError> {
        let key = (self.fold)(path);
        self.node(parent(&key))?;
        if self.node(&key).is_ok() {
            return Err(error(io::ErrorKind::AlreadyExists));
        }
        let name = path.rsplit_once('/').unwrap().1.to_owned();
        let mut nodes = self.nodes.lock().unwrap();
        nodes.insert(key.clone(), (name, content));
        Ok(key)
    }

    /// The contents of the files, in order.
    fn contents(&self) -> Vec<String> {
        let nodes = self.nodes.lock().unwrap();
        let files = nodes.values().filter_map(|(_, content)| content.as_ref());
        let mut contents: Vec<_> = files.map(|f| String::from_utf8_lossy(f).into()).collect();
        contents.sort();
        contents
    }

    fn paths(&self) -> Vec<String> {
        self.nodes.lock().unwrap().keys().cloned().collect()
    }
}

struct Writer(Server, String);

impl Write for Writer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes == LOST {
            self.0.is_lost.store(true, Ordering::Relaxed);
            return Err(io::ErrorKind::ConnectionReset.into());
        }
        let mut nodes = self.0.nodes.lock().unwrap();
        let content = nodes.get_mut(&self.1).and_then(|node| node.1.as_mut());
        content.unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Backend for Server {
    fn list(&self, location: &Location) -> Result<Listing, BackendError> {
        let dir = self.key(location);
        self.node(&dir)?;
        let nodes = self.nodes.lock().unwrap();
        let inside = nodes
            .iter()
            .filter(|(key, _)| !key.is_empty() && parent(key) == dir);
        let entries = inside.map(|(_, (name, content))| {
            Entry::new(name.into(), location.path().join(name), content.is_none())
        });
        Ok(Listing::new(entries.collect()))
    }

    fn stat(&self, location: &Location) -> Result<EntryMeta, BackendError> {
        if let (true, Some(dir)) = (self.stats_by_listing, location.parent()) {
            let listing = self.list(&dir)?;
            if !listing
                .iter()
                .any(|entry| Some(entry.name()) == location.file_name())
            {
                return Err(error(io::ErrorKind::NotFound));
            }
        }
        let (_, content) = self.node(&self.key(location))?;
        Ok(EntryMeta {
            kind: if content.is_some() {
                EntryKind::File
            } else {
                EntryKind::Dir
            },
            len: content.map_or(0, |content| content.len() as u64),
        })
    }

    fn open_read(&self, location: &Location) -> Result<Box<dyn Read + Send>, BackendError> {
        let (_, content) = self.node(&self.key(location))?;
        Ok(Box::new(Cursor::new(content.unwrap())))
    }

    fn create_write(&self, location: &Location) -> Result<Box<dyn Write + Send>, BackendError> {
        let key = self.add(&path_of(location), Some(Vec::new()))?;
        Ok(Box::new(Writer(self.clone(), key)))
    }

    /// For the files that a transfer makes to tell whether two folders are one.
    fn open_write(&self, location: &Location) -> Result<Box<dyn Write + Send>, BackendError> {
        self.create_write(location)
    }

    fn rename(&self, from: &Location, to: &Location) -> Result<(), BackendError> {
        if self
            .node(&self.key(to))
            .is_ok_and(|(_, content)| content.is_none())
        {
            return Err(error(io::ErrorKind::IsADirectory));
        }
        self.nodes.lock().unwrap().remove(&self.key(to));
        self.rename_new(from, to)
    }

    fn rename_new(&self, from: &Location, to: &Location) -> Result<(), BackendError> {
        let (_, content) = self.node(&self.key(from))?;
        self.add(&path_of(to), content)?;
        self.nodes.lock().unwrap().remove(&self.key(from));
        Ok(())
    }

    fn create_dir(&self, location: &Location) -> Result<(), BackendError> {
        self.add(&path_of(location), None).map(drop)
    }

    fn remove_dir(&self, location: &Location) -> Result<(), BackendError> {
        if !self.list(location)?.is_empty() {
            return Err(error(io::ErrorKind::DirectoryNotEmpty));
        }
        self.delete_permanently(location, Confirmed::user_confirmed())
    }

    fn remove_links(&self, _: &Location, _: &[OsString]) -> Result<Vec<OsString>, BackendError> {
        Ok(Vec::new())
    }

    fn delete_permanently(&self, location: &Location, _: Confirmed) -> Result<(), BackendError> {
        let key = self.key(location);
        self.node(&key)?;
        let inside = format!("{key}/");
        let stays = |path: &String, _: &mut Node| *path != key && !path.starts_with(&inside);
        self.nodes.lock().unwrap().retain(stays);
        Ok(())
    }
}

fn transfer(
    moves: bool,
    src: &Server,
    dst: &dyn Backend,
    policy: ConflictPolicy,
) -> Result<CopyOutcome, BackendError> {
    let run = if moves { move_between } else { copy_between };
    let options = CopyOptions::new(policy, Default::default());
    let (from, dest_dir) = (at("src", "/t"), at("dst", "/"));
    run(src, &from, dst, &dest_dir, &options, &mut |_| {})
}

/// The user agreed to replace what was there, not what arrives.
#[test]
fn what_took_the_place_of_another_kind_is_not_replaced_by_its_second_name() {
    type Nodes<'a> = &'a [(&'a str, Option<&'a str>)];
    // `1` and `2` are for the two names. The target has the one or the other.
    let cases: [(Nodes, Nodes); 3] = [
        (
            &[("/t/#", None), ("/t/#/old", Some("old"))],
            &[("/t/1", Some("one")), ("/t/2", Some("two"))],
        ),
        (
            &[("/t/#", Some("old"))],
            &[
                ("/t/1", None),
                ("/t/1/f", Some("one")),
                ("/t/2", Some("two")),
            ],
        ),
        (
            &[("/t/#", Some("old"))],
            &[
                ("/t/1", None),
                ("/t/1/f", Some("one")),
                ("/t/2", None),
                ("/t/2/f", Some("two")),
            ],
        ),
    ];
    for (target, source) in cases {
        for (one, two) in [
            ("A", "a"),
            ("a", "A"),
            (COMPOSED, DECOMPOSED),
            (DECOMPOSED, COMPOSED),
        ] {
            for (listed, moves) in [(one, true), (two, true), (one, false), (two, false)] {
                let filled = |nodes: Nodes| -> Vec<(String, Option<String>)> {
                    let name = |path: &str| {
                        path.replace('1', one)
                            .replace('2', two)
                            .replace('#', listed)
                    };
                    let nodes = nodes
                        .iter()
                        .map(|(at, text)| (name(at), text.map(String::from)));
                    [("/t".into(), None)].into_iter().chain(nodes).collect()
                };
                let server = |fold, nodes: Vec<(String, Option<String>)>| {
                    let nodes: Vec<_> = nodes.iter().map(|(at, c)| (&**at, c.as_deref())).collect();
                    Server::new(fold, &nodes)
                };
                let src = server(exact, filled(source));
                let dst = server(without_case_and_form, filled(target));

                transfer(moves, &src, &dst, ConflictPolicy::Replace).unwrap();

                let case = format!("{one:?} {two:?} on {listed:?} in {target:?}, {moves}");
                assert_eq!(dst.contents(), ["one", "two"], "{case}");
                assert_eq!(src.contents().is_empty(), moves, "{case}");
            }
        }
    }
}

/// The server refuses the second name, which its listing does not show.
#[test]
fn an_entry_whose_name_the_job_has_taken_is_not_skipped_in_silence() {
    for (one, two) in [("A", "a"), (COMPOSED, DECOMPOSED), (DECOMPOSED, COMPOSED)] {
        for is_folder in [true, false] {
            let [first, inside, second] = [
                format!("/t/{one}"),
                format!("/t/{one}/f"),
                format!("/t/{two}"),
            ];
            let mut nodes = vec![("/t", None)];
            if is_folder {
                nodes.extend([(&*first, None), (&*inside, Some("one"))]);
            } else {
                nodes.push((&first, Some("one")));
            }
            nodes.push((&second, Some("two")));
            let src = Server::new(exact, &nodes);
            // Nor does it show the first number that is tried.
            let numbered = format!("/t/{one} (1)");
            let old = [("/t", None), (&*numbered, Some("old"))];
            let mut dst = Server::new(without_case_and_form, &old);
            dst.stats_by_listing = true;

            transfer(false, &src, &dst, ConflictPolicy::Skip).unwrap();

            let case = format!("{one:?} {is_folder}");
            assert_eq!(dst.contents(), ["old", "one", "two"], "{case}");
        }
    }
}

#[test]
fn what_was_there_before_is_still_skipped() {
    let src = Server::new(
        exact,
        &[("/t", None), ("/t/0", Some("new")), ("/t/A", Some("new"))],
    );
    let old = [("/t", None), ("/t/a", Some("old"))];
    let mut dst = Server::new(without_case_and_form, &old);
    dst.stats_by_listing = true;

    transfer(false, &src, &dst, ConflictPolicy::Skip).unwrap();

    assert_eq!(dst.contents(), ["new", "old"]);
}

/// Opens a new connection each time, as often as `allowed`.
fn reconnecting(server: &Server, allowed: usize) -> (ReconnectingBackend, Arc<AtomicUsize>) {
    let (server, opened) = (server.clone(), Arc::new(AtomicUsize::new(0)));
    let count = opened.clone();
    let connect = move || -> Result<Box<dyn Backend>, BackendError> {
        if count.fetch_add(1, Ordering::Relaxed) >= allowed {
            return Err(error(io::ErrorKind::ConnectionRefused));
        }
        Ok(Box::new(Server {
            is_lost: Arc::default(),
            ..server.clone()
        }))
    };
    let policy = RetryPolicy::new(Duration::ZERO, 2);
    (ReconnectingBackend::new(connect, policy).unwrap(), opened)
}

#[test]
fn a_lost_connection_leaves_no_part_of_a_transfer_behind() {
    let lost = std::str::from_utf8(LOST).unwrap();
    let nodes = [
        ("/t", None),
        ("/t/a", Some("a")),
        ("/t/b", Some("b")),
        ("/t/c", Some(lost)),
    ];
    let src = Server::new(exact, &nodes);
    let dst = Server::new(exact, &[]);

    let (backend, _) = reconnecting(&dst, usize::MAX);
    transfer(true, &src, &backend, ConflictPolicy::Skip).unwrap_err();
    assert_eq!(dst.paths(), [""]);

    // Each of the others would wait for the server too.
    let (backend, opened) = reconnecting(&dst, 1);
    transfer(true, &src, &backend, ConflictPolicy::Skip).unwrap_err();
    assert_eq!(opened.load(Ordering::Relaxed), 2);
    assert_eq!(src.contents(), ["a", "b", lost]);
}

struct Random(u64);

impl Random {
    fn below(&mut self, end: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % end
    }

    /// Fills `dir` with files that each have a content of their own.
    fn fill(&mut self, server: &Server, dir: &str, depth: u64, label: &str) {
        for n in 0..self.below(5) {
            let names = ["a", "A", "b", COMPOSED, DECOMPOSED, "a (1)"];
            let path = format!("{dir}/{}", names[self.below(6) as usize]);
            if depth > 0 && self.below(3) == 0 {
                if server.add(&path, None).is_ok() {
                    self.fill(server, &path, depth - 1, &format!("{label}{n}"));
                }
            } else {
                let _ = server.add(&path, Some(format!("{label}{n}").into()));
            }
        }
    }
}

#[test]
fn no_transfer_of_random_folders_loses_a_file() {
    for seed in 1..=RUNS {
        let mut random = Random(seed * 0x9E37_79B9);
        let src = Server::new(exact, &[("/t", None)]);
        let mut dst = Server::new(without_case_and_form, &[("/T", None)]);
        dst.stats_by_listing = random.below(2) == 0;
        random.fill(&src, "/t", 2, "new ");
        random.fill(&dst, "/t", 2, "old ");
        let policy = [ConflictPolicy::Skip, ConflictPolicy::Replace][random.below(2) as usize];
        let moves = random.below(2) == 0;
        let (new, old) = (src.contents(), dst.contents());

        let result = transfer(moves, &src, &dst, policy);

        let (left, arrived) = (src.contents(), dst.contents());
        let case = format!("seed {seed}, {policy:?}, {moves}: {result:?}");
        for file in &new {
            let has_arrived = arrived.contains(file);
            assert!(has_arrived || left.contains(file), "{case}: {file} is lost");
            let all_arrive = policy == ConflictPolicy::Replace && result.is_ok();
            assert!(has_arrived || !all_arrive, "{case}: {file} did not arrive");
        }
        let is_kept = |file| policy == ConflictPolicy::Replace || arrived.contains(file);
        assert!(old.iter().all(is_kept), "{case}: an old file is lost");
        assert!(
            !dst.paths().iter().any(|path| path.contains("partial")),
            "{case}"
        );
    }
}

const RUNS: u64 = 500;
