//! Transfers and deletions within an FTP server kept in memory, through the real [`FtpBackend`]:
//! what it can tell about a folder depends on the replies of the server.

use kwati_core::{
    copy_between, move_between, AuthMethod, Backend, BackendError, Confirmed, ConflictPolicy,
    ConnectionProfile, CopyOptions, FtpBackend, Location, Protocol, Secrets, SecretsError,
};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// `None` is a folder, `Some(bytes)` a file.
type Tree = BTreeMap<PathBuf, Option<Vec<u8>>>;

/// What the server does with its symlinks. It always shows them as folders in MLSD.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Links {
    /// LIST tells them, and they can be deleted.
    Told,
    /// LIST tells them, and they cannot be deleted.
    Stuck,
    /// LIST is refused, and they cannot be deleted.
    Untold,
    /// As [`Links::Told`], without MLSD.
    ListOnly,
}

/// How the server loses the second half of what it is sent or sends.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Loses {
    Stored,
    Sent,
    /// Without an error but in the last reply.
    SentAndTold,
}

struct Swap {
    after: &'static str,
    folder: &'static str,
    target: &'static str,
}

#[derive(Clone)]
struct Server {
    tree: Arc<Mutex<Tree>>,
    /// Where each symlink leads to.
    links: Arc<Mutex<BTreeMap<PathBuf, PathBuf>>>,
    kind: Links,
    /// The folder that someone replaces with a link to another once an entry is removed.
    swap: Arc<Mutex<Option<Swap>>>,
    tells_sizes: bool,
    loses: Option<Loses>,
    /// A file in the listing of `/t` with MLSD, and a link in that with LIST.
    lists_in_t: Option<&'static str>,
    /// MLSD also gives the folder itself and the one that holds it, by their full paths.
    lists_itself: bool,
    links_in_t: Option<&'static str>,
    /// The path that the entry is kept at.
    resolve: fn(&str) -> String,
    /// The text of the reply to PWD in the folder given as it was typed.
    pwd: fn(&str) -> String,
}

impl Server {
    fn new(
        nodes: &[(&str, Option<&str>)],
        resolve: fn(&str) -> String,
        pwd: fn(&str) -> String,
    ) -> Self {
        let node = |(path, content): &(&str, Option<&str>)| {
            (PathBuf::from(path), content.map(|c| c.as_bytes().to_vec()))
        };
        let tree = std::iter::once(("/".into(), None)).chain(nodes.iter().map(node));
        Self {
            tree: Arc::new(Mutex::new(tree.collect())),
            links: Arc::default(),
            kind: Links::Told,
            swap: Arc::default(),
            tells_sizes: true,
            loses: None,
            lists_in_t: None,
            lists_itself: false,
            links_in_t: None,
            resolve,
            pwd,
        }
    }

    fn with_links(kind: Links, nodes: &[(&str, Option<&str>)], links: &[(&str, &str)]) -> Self {
        let mut server = Self::new(nodes, str::to_owned, |folder| format!("\"{folder}\""));
        let links = links.iter().map(|(at, to)| (at.into(), to.into()));
        server.links = Arc::new(Mutex::new(links.collect()));
        server.kind = kind;
        server
    }

    /// The path without the symlinks in it.
    fn followed(&self, path: &Path) -> PathBuf {
        let links = self.links.lock().unwrap();
        path.iter().fold(PathBuf::new(), |dir, name| {
            let path = dir.join(name);
            links.get(&path).cloned().unwrap_or(path)
        })
    }

    fn swap_after(&self, removed: &Path) {
        let mut swap = self.swap.lock().unwrap();
        if let Some(swap) = swap.take_if(|swap| removed == Path::new(swap.after)) {
            let is_outside = |path: &PathBuf, _: &mut _| !path.starts_with(swap.folder);
            self.tree.lock().unwrap().retain(is_outside);
            let (folder, target) = (swap.folder.into(), swap.target.into());
            self.links.lock().unwrap().insert(folder, target);
        }
    }

    fn links(&self) -> Vec<String> {
        let links = self.links.lock().unwrap();
        links.keys().map(|at| at.display().to_string()).collect()
    }

    fn nodes(&self) -> Tree {
        self.tree.lock().unwrap().clone()
    }

    fn connect(&self) -> FtpBackend {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = self.clone();
        std::thread::spawn(move || {
            for socket in listener.incoming() {
                let server = server.clone();
                std::thread::spawn(move || server.serve(socket.unwrap()));
            }
        });
        let profile = ConnectionProfile {
            id: "ftp".into(),
            name: "test".into(),
            protocol: Protocol::Ftp,
            host: "127.0.0.1".into(),
            port,
            user: "u".into(),
            start_path: "/".into(),
            auth: AuthMethod::Password,
            private_key_path: None,
            allow_insecure: true,
        };
        FtpBackend::connect(&profile, &Password).unwrap()
    }

    fn serve(&self, mut control: TcpStream) {
        let mut lines = BufReader::new(control.try_clone().unwrap()).lines();
        let mut say = move |reply: &str| control.write_all(format!("{reply}\r\n").as_bytes());
        let (mut data, mut renamed, mut folder) = (None, PathBuf::new(), "/".to_owned());
        let _ = say("220 ready");
        while let Some(Ok(line)) = lines.next() {
            let (command, argument) = line.split_once(' ').unwrap_or((&line, ""));
            let typed = PathBuf::from((self.resolve)(argument));
            let path = self.followed(&typed);
            let node = self.tree.lock().unwrap().get(&path).cloned();
            let replied = match (command, node) {
                ("USER", _) => say("331 password"),
                ("PASS", _) => say("230 welcome"),
                ("TYPE", _) => say("200 ok"),
                ("DELE" | "RMD", _) if self.links().iter().any(|at| Path::new(at) == typed) => {
                    if command == "DELE" && matches!(self.kind, Links::Told | Links::ListOnly) {
                        self.links.lock().unwrap().remove(&typed);
                        say("250 done")
                    } else {
                        say("550 no")
                    }
                }
                ("LIST", _) if self.kind != Links::Untold => {
                    let all = argument.starts_with("-a");
                    let dir = argument.trim_start_matches("-a").trim();
                    let listed = match dir {
                        "" => self.list(Path::new(&folder), all),
                        // Taken for a pattern, which nothing matches.
                        _ if dir.contains('[') => String::new(),
                        // As Pure-FTPd does.
                        _ if dir.contains("/ ") => {
                            let (before, _) = dir.split_once("/ ").unwrap();
                            self.list(Path::new(before), all)
                        }
                        _ => self.list(Path::new(dir), all),
                    };
                    let mut listed = listed;
                    if let Some(name) = self
                        .links_in_t
                        .filter(|_| Path::new(dir) == Path::new("/t"))
                    {
                        listed += &format!("lrwxrwxrwx 1 u g 1 Jan 01 10:00 {name} -> x\r\n");
                    }
                    let _ = say("150 data");
                    let _ = accept(&mut data).write_all(listed.as_bytes());
                    say("226 done")
                }
                ("FEAT", _) if self.kind == Links::ListOnly => say("211-Features:\r\n211 End"),
                ("FEAT", _) => say("211-Features:\r\n MLST size*;type*;\r\n211 End"),
                ("PASV", _) => {
                    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
                    let port = listener.local_addr().unwrap().port();
                    data = Some(listener);
                    say(&format!("227 (127,0,0,1,{},{})", port / 256, port % 256))
                }
                ("MLSD", Some(None)) => {
                    let mut listed = self.mlsd(&path);
                    if self.lists_itself {
                        let parent = path.parent().unwrap_or(&path).display();
                        listed += &format!("type=cdir; {}\r\n", path.display());
                        listed += &format!("Type=PDir; {parent}\r\n");
                    }
                    if let Some(name) = self.lists_in_t.filter(|_| typed == Path::new("/t")) {
                        listed += &format!("type=file;size=1; {name}\r\n");
                    }
                    let _ = say("150 data");
                    let _ = accept(&mut data).write_all(listed.as_bytes());
                    say("226 done")
                }
                ("RETR", Some(Some(content))) => {
                    let _ = say("150 data");
                    let len = match self.loses {
                        Some(Loses::Sent | Loses::SentAndTold) => content.len() / 2,
                        _ => content.len(),
                    };
                    let _ = accept(&mut data).write_all(&content[..len]);
                    match self.loses {
                        Some(Loses::SentAndTold) => say("426 broken"),
                        _ => say("226 done"),
                    }
                }
                ("STOR", None | Some(Some(_))) => {
                    let _ = say("150 data");
                    let mut content = Vec::new();
                    let _ = accept(&mut data).read_to_end(&mut content);
                    if self.loses == Some(Loses::Stored) {
                        content.truncate(content.len() / 2);
                    }
                    self.tree.lock().unwrap().insert(path, Some(content));
                    say("226 done")
                }
                ("RNFR", Some(_)) => {
                    renamed = path;
                    say("350 to")
                }
                ("RNTO", None | Some(Some(_))) => {
                    let mut tree = self.tree.lock().unwrap();
                    let node = tree.remove(&renamed).unwrap();
                    tree.insert(path, node);
                    say("250 done")
                }
                ("DELE", Some(Some(_))) => {
                    self.tree.lock().unwrap().remove(&path);
                    self.swap_after(&path);
                    say("250 done")
                }
                ("RMD", Some(None)) if self.list(&path, true).is_empty() => {
                    self.tree.lock().unwrap().remove(&path);
                    self.swap_after(&path);
                    say("250 done")
                }
                ("MKD", None) => {
                    self.tree.lock().unwrap().insert(path, None);
                    say("257 done")
                }
                ("CWD", Some(None)) => {
                    folder = argument.to_owned();
                    say("250 done")
                }
                ("PWD", _) => say(&format!("257 {}", (self.pwd)(&folder))),
                ("SIZE", _) if !self.tells_sizes => say("502 no"),
                ("SIZE", Some(Some(content))) => say(&format!("213 {}", content.len())),
                ("AUTH", _) => say("502 no"),
                _ => say("550 no such entry"),
            };
            if replied.is_err() {
                return;
            }
        }
    }

    /// Leaves out the names that start with a dot unless asked for `all`.
    fn list(&self, dir: &Path, all: bool) -> String {
        let dir = self.followed(dir);
        let tree = self.nodes();
        // Normal where the users come from a Windows domain. Without MLSD, nothing can read it.
        let group = match self.kind {
            Links::ListOnly => "users",
            _ => "domain users",
        };
        let links = self.links.lock().unwrap();
        let nodes = tree.iter().map(|(path, node)| match node {
            None => (path, "drwxr-xr-x", String::new()),
            Some(_) => (path, "-rw-r--r--", String::new()),
        });
        let links = links
            .iter()
            .map(|(at, to)| (at, "lrwxrwxrwx", format!(" -> {}", to.display())));
        let entries = nodes.chain(links).filter_map(|(path, mode, target)| {
            let name = path.file_name()?.to_str()?;
            let is_shown = path.parent() == Some(&dir) && (all || !name.starts_with('.'));
            is_shown.then(|| format!("{mode} 1 u {group} 1 Jan 01 10:00 {name}{target}\r\n"))
        });
        entries.collect()
    }

    fn mlsd(&self, dir: &Path) -> String {
        let tree = self.tree.lock().unwrap();
        let links = self.links.lock().unwrap();
        // Those that lead nowhere are left out.
        let links = links
            .iter()
            .filter_map(|(at, to)| Some((at, tree.get(to)?)));
        let entries = tree.iter().chain(links);
        entries
            .filter(|(path, _)| path.parent() == Some(dir))
            .map(|(path, node)| {
                let kind = if node.is_some() { "file" } else { "dir" };
                let size = node.as_ref().map_or(0, Vec::len);
                let name = path.file_name().unwrap().to_str().unwrap();
                format!("type={kind};size={size}; {name}\r\n")
            })
            .collect()
    }
}

fn accept(data: &mut Option<TcpListener>) -> TcpStream {
    data.take().unwrap().accept().unwrap().0
}

struct Password;

impl Secrets for Password {
    fn get(&self, _: &str) -> Result<Option<String>, SecretsError> {
        Ok(Some("p".into()))
    }
    fn set(&self, _: &str, _: &str) -> Result<(), SecretsError> {
        Ok(())
    }
    fn delete(&self, _: &str) -> Result<(), SecretsError> {
        Ok(())
    }
}

fn remote(path: &str) -> Location {
    Location::Remote {
        profile_id: "ftp".into(),
        path: path.into(),
    }
}

/// Moves or copies with Replace, and tells whether that succeeded.
fn transfer(server: &Server, moves: bool, from: &str, dest_dir: &str) -> bool {
    // A connection serves one transfer at a time.
    let (src, dst) = (server.connect(), server.connect());
    let run = if moves { move_between } else { copy_between };
    run(
        &src,
        &remote(from),
        &dst,
        &remote(dest_dir),
        &CopyOptions::new(ConflictPolicy::Replace, Default::default()),
        &mut |_| {},
    )
    .is_ok()
}

/// `/link` is a symlink to the folder `/d"q`.
fn real(path: &str) -> String {
    match path.strip_prefix("/link") {
        Some(rest) => format!("/d\"q{rest}"),
        None => path.to_owned(),
    }
}

#[test]
fn the_folder_that_holds_the_source_is_kept_on_a_server_that_ignores_case() {
    for moves in [true, false] {
        let nodes = [
            ("/app", None),
            ("/app/app", Some("binary")),
            ("/app/f", Some("f")),
        ];
        let server = Server::new(&nodes, str::to_lowercase, |folder| format!("\"{folder}\""));
        let before = server.nodes();

        assert!(!transfer(&server, moves, "/APP/app", "/"));

        assert_eq!(server.nodes(), before);
    }
}

#[test]
fn a_symlink_is_followed_to_a_folder_with_a_quote_in_its_name() {
    let replies: [fn(&str) -> String; 4] = [
        |folder| format!("\"{}\" is the folder", real(folder).replace('"', "\"\"")),
        |folder| format!("\"{}\" is the folder", real(folder)),
        |folder| {
            let doubled = real(folder).replace('"', "\"\"");
            format!("\"{doubled}\" is the \"current\" folder")
        },
        // Nobody can tell where the path ends.
        |folder| format!("\"{}\" is the \"current\" folder", real(folder)),
    ];
    let nodes = [("/d\"q", None), ("/d\"q/d\"q", Some("only"))];
    for (reply, pwd) in replies.into_iter().enumerate() {
        for moves in [true, false] {
            let server = Server::new(&nodes, real, pwd);
            let before = server.nodes();

            assert!(!transfer(&server, moves, "/link/d\"q", "/"), "{reply}");
            assert_eq!(server.nodes(), before, "{reply}");

            transfer(&server, moves, "/link/d\"q", "/d\"q");
            assert_eq!(server.nodes(), before, "{reply}");

            let told = server.connect().canonicalize(&remote("/link")).ok();
            assert_eq!(told, (reply < 3).then(|| remote("/d\"q")), "{reply}");
        }
    }
}

/// The real path of one folder does not compare with the typed path of the other.
#[test]
fn nothing_is_replaced_when_the_server_tells_only_one_real_path() {
    let nodes = [("/d\"q", None), ("/d\"q/d\"q", Some("only"))];
    for moves in [true, false] {
        let server = Server::new(&nodes, real, |folder| match folder {
            "/" => "the root".into(),
            _ => format!("\"{}\"", real(folder)),
        });
        let before = server.nodes();

        assert!(!transfer(&server, moves, "/link/d\"q", "/"));

        assert_eq!(server.nodes(), before);
    }
}

const LINKED: [(&str, Option<&str>); 8] = [
    ("/keep", None),
    ("/keep/k", Some("k")),
    ("/keep/sub", None),
    ("/dest", None),
    ("/t", None),
    ("/t/f", Some("f")),
    ("/t/a [1]", None),
    ("/t/a [1]/.g", None),
];

/// Without what LIST does not show by itself when there is nothing else to ask.
fn nodes(kind: Links) -> &'static [(&'static str, Option<&'static str>)] {
    match kind {
        Links::ListOnly => &LINKED[..6],
        _ => &LINKED,
    }
}

fn delete(server: &Server, path: &str) -> Result<(), BackendError> {
    let backend = server.connect();
    backend.delete_permanently(&remote(path), Confirmed::user_confirmed())
}

/// What of `/keep` is still there.
fn kept(server: &Server) -> usize {
    let nodes = server.nodes();
    nodes
        .keys()
        .filter(|path| path.starts_with("/keep"))
        .count()
}

#[test]
fn a_link_in_a_deleted_folder_is_removed_and_not_followed() {
    for kind in [Links::Told, Links::ListOnly] {
        for (link, target) in [
            ("/t/link", "/keep"),
            ("/t/a [1]/link", "/keep"),
            ("/t/loop", "/t"),
            ("/t/file", "/keep/k"),
        ] {
            if kind == Links::ListOnly && link.contains('[') {
                continue; // LIST alone never shows what is in there.
            }
            let server = Server::with_links(kind, nodes(kind), &[(link, target)]);

            delete(&server, "/t").unwrap();

            assert_eq!(kept(&server), 3, "{kind:?} {link}");
            assert!(!server.nodes().contains_key(Path::new("/t")));
            assert!(server.links().is_empty(), "{kind:?} {link}");
        }
    }
}

#[test]
fn a_link_that_mlsd_leaves_out_goes_with_its_folder() {
    let links = [("/t/a [1]/.broken", "/nowhere"), ("/t/broken", "/nowhere")];
    let server = Server::with_links(Links::Told, &LINKED, &links);

    delete(&server, "/t").unwrap();

    assert!(server.links().is_empty());
}

#[test]
fn a_delete_stops_at_a_link_that_it_cannot_remove_or_tell() {
    for (kind, said) in [
        (Links::Stuck, "/t/link is a link"),
        (Links::Untold, "does not tell whether /t/"),
    ] {
        for path in ["/t", "/t/link"] {
            let server = Server::with_links(kind, &LINKED, &[("/t/link", "/keep")]);

            let err = delete(&server, path).unwrap_err().to_string();

            assert!(err.contains(said) || path == "/t", "{kind:?}: {err}");
            assert!(err.contains("/t"), "{err}");
            assert_eq!(kept(&server), 3, "{kind:?} {path}");
            assert_eq!(server.links(), ["/t/link"]);
        }
    }
}

#[test]
fn a_folder_is_told_by_its_exact_name() {
    const NAMES: [&str; 5] = ["b", " b", "a b", "a  b", "x Jan 01 10:00 b"];
    for link in [None, Some("b"), Some("a b")] {
        let paths = NAMES.map(|name| format!("/t/{name}"));
        let mut nodes = vec![("/keep", None), ("/keep/k", Some("k")), ("/t", None)];
        let folders = NAMES.iter().zip(&paths);
        let folders = folders.filter(|(name, _)| Some(**name) != link);
        nodes.extend(folders.map(|(_, path)| (path.as_str(), None)));
        let link = link.map(|name| (format!("/t/{name}"), "/keep"));
        let links: Vec<_> = link.iter().map(|(at, to)| (at.as_str(), *to)).collect();
        let server = Server::with_links(Links::Stuck, &nodes, &links);

        let deleted = delete(&server, "/t").map_err(|err| err.to_string());

        assert_eq!(kept(&server), 2);
        match links.first() {
            None => assert_eq!(deleted, Ok(())),
            Some((link, _)) => {
                let said = format!("{link} is a link");
                assert!(deleted.unwrap_err().contains(&said));
            }
        }
    }
}

#[test]
fn a_link_is_not_taken_for_a_folder_of_its_name_elsewhere() {
    let nodes = [
        ("/keep", None),
        ("/keep/k", Some("k")),
        ("/t", None),
        ("/t/ a", None),
        ("/t/link", None),
    ];
    let server = Server::with_links(Links::Stuck, &nodes, &[("/t/ a/link", "/keep")]);

    let err = delete(&server, "/t").unwrap_err().to_string();

    assert!(err.contains("/t/ a/link is a link"), "{err}");
    assert_eq!(kept(&server), 2);
}

#[test]
fn a_folder_replaced_with_a_link_while_others_are_emptied_is_not_entered() {
    let nodes = [
        ("/keep", None),
        ("/keep/f", Some("k")),
        ("/t", None),
        ("/t/a", None),
        ("/t/b", None),
        ("/t/b/f", Some("f")),
    ];
    for kind in [Links::ListOnly, Links::Told] {
        let server = Server::with_links(kind, &nodes, &[]);
        *server.swap.lock().unwrap() = Some(Swap {
            after: "/t/a",
            folder: "/t/b",
            target: "/keep",
        });

        let deleted = delete(&server, "/t");

        assert_eq!(kept(&server), 2, "{kind:?}");
        deleted.unwrap();
        assert!(server.links().is_empty());
    }
}

/// What the link leads to has real folders of the same names.
#[test]
fn a_folder_replaced_with_a_link_while_its_folders_are_emptied_is_left() {
    let nodes = [
        ("/keep", None),
        ("/keep/b", None),
        ("/keep/b/f", Some("k")),
        ("/t", None),
        ("/t/a", None),
        ("/t/b", None),
        ("/t/b/f", Some("f")),
    ];
    let server = Server::with_links(Links::Told, &nodes, &[]);
    *server.swap.lock().unwrap() = Some(Swap {
        after: "/t/a",
        folder: "/t",
        target: "/keep",
    });

    let deleted = delete(&server, "/t");

    assert_eq!(kept(&server), 3);
    deleted.unwrap();
    assert!(server.links().is_empty());
}

/// By then the server has listed `/t` itself, without more spaces than one before it.
#[test]
fn a_name_that_starts_with_a_space_is_known_without_others_beside_it() {
    let nodes = [
        ("/dest", None),
        ("/t", None),
        ("/t/sub", None),
        ("/t/sub/ f", Some("f")),
    ];
    for moves in [false, true] {
        let server = Server::with_links(Links::ListOnly, &nodes, &[]);

        if moves {
            assert!(transfer(&server, true, "/t", "/dest"));
            assert!(server.nodes().contains_key(Path::new("/dest/t/sub/ f")));
        } else {
            delete(&server, "/t").unwrap();
        }
        assert!(!server.nodes().contains_key(Path::new("/t")), "{moves}");
    }
}

#[test]
fn a_delete_notices_soon_that_a_folder_of_many_files_was_replaced() {
    let files = (0..100).flat_map(|n| [format!("/keep/{n:02}"), format!("/t/{n:02}")]);
    let files: Vec<_> = files.collect();
    let mut nodes = vec![("/keep", None), ("/t", None)];
    nodes.extend(files.iter().map(|file| (file.as_str(), Some("f"))));
    let server = Server::with_links(Links::Told, &nodes, &[]);
    *server.swap.lock().unwrap() = Some(Swap {
        after: "/t/00",
        folder: "/t",
        target: "/keep",
    });

    let deleted = delete(&server, "/t");

    assert!(kept(&server) >= 50, "{}", kept(&server));
    deleted.unwrap();
    assert!(server.links().is_empty());
}

#[test]
fn what_was_chosen_behind_a_link_is_deleted() {
    let server = Server::with_links(Links::Told, &LINKED, &[("/t/link", "/keep")]);

    delete(&server, "/t/link/k").unwrap();
    delete(&server, "/t/link/sub").unwrap();

    assert_eq!(kept(&server), 1);
    assert_eq!(server.links(), ["/t/link"]);
}

/// MLSD no longer shows a link once what it leads to is gone.
#[test]
fn a_moved_link_to_what_moves_with_it_goes_too() {
    let nodes = [
        ("/dest", None),
        ("/t", None),
        ("/t/a", None),
        ("/t/a/f", Some("f")),
        ("/t/b", None),
    ];
    let links = [("/t/b/link", "/t/a"), ("/t/b/file", "/t/a/f")];
    let server = Server::with_links(Links::Told, &nodes, &links);

    assert!(transfer(&server, true, "/t", "/dest"));

    assert!(server.links().is_empty());
    assert!(!server.nodes().contains_key(Path::new("/t")));
    for file in ["/dest/t/b/link/f", "/dest/t/b/file"] {
        assert!(server.nodes().contains_key(Path::new(file)), "{file}");
    }
}

#[test]
fn a_moved_folder_or_link_does_not_empty_what_a_link_leads_to() {
    for kind in [Links::Told, Links::Stuck, Links::Untold, Links::ListOnly] {
        for from in ["/t", "/t/link"] {
            let server = Server::with_links(kind, nodes(kind), &[("/t/link", "/keep")]);

            let moved = transfer(&server, true, from, "/dest");

            let removes = matches!(kind, Links::Told | Links::ListOnly);
            assert_eq!(moved, removes, "{kind:?} {from}");
            assert_eq!(kept(&server), 3, "{kind:?} {from}");
            assert_eq!(server.links().is_empty(), removes, "{kind:?} {from}");
        }
    }
}

/// The protocol has no command that refuses a name in use, so the backend looks for it first.
#[test]
fn a_name_in_use_is_neither_written_nor_renamed_onto() {
    for tells_sizes in [true, false] {
        let nodes = [("/a", Some("mine")), ("/b", Some("theirs")), ("/d", None)];
        let mut server = Server::with_links(Links::Told, &nodes, &[]);
        server.tells_sizes = tells_sizes;
        let backend = server.connect();
        let before = server.nodes();

        let written = backend.create_write(&remote("/b")).map(drop);
        assert!(is_taken(written), "{tells_sizes}");
        for taken in ["/b", "/d"] {
            let renamed = backend.rename_new(&remote("/a"), &remote(taken));
            assert!(is_taken(renamed), "{taken}, {tells_sizes}");
        }
        assert_eq!(server.nodes(), before);

        backend.rename_new(&remote("/a"), &remote("/c")).unwrap();
        let mut file = backend.create_write(&remote("/a")).unwrap();
        file.write_all(b"new").unwrap();
        file.flush().unwrap();
        let content = |path: &str| server.nodes()[Path::new(path)].clone().unwrap();
        assert_eq!(
            (content("/a"), content("/c")),
            (b"new".into(), b"mine".into())
        );
    }
}

fn is_taken(result: Result<(), BackendError>) -> bool {
    matches!(result, Err(BackendError::Io(err)) if err.kind() == std::io::ErrorKind::AlreadyExists)
}

#[test]
fn a_listed_name_that_leads_out_of_its_folder_is_not_followed() {
    let nodes = [
        ("/t", None),
        ("/t/f", Some("f")),
        ("/keep", None),
        ("/keep/f", Some("kept")),
        ("/dest", None),
    ];
    let mut server = Server::with_links(Links::Told, &nodes, &[]);
    server.lists_in_t = Some("../keep/f");
    let backend = server.connect();
    let before = server.nodes();

    let listing = backend.list(&remote("/t")).unwrap();
    assert_eq!(listing.len(), 1);
    let deleted = backend.delete_permanently(&remote("/t"), Confirmed::user_confirmed());
    let err = deleted.unwrap_err().to_string();
    assert!(err.contains("is not the name of an entry"), "{err}");
    for moves in [true, false] {
        assert!(!transfer(&server, moves, "/t", "/dest"));
    }
    assert_eq!(server.nodes(), before);
}

#[test]
fn a_listing_may_name_the_folder_itself_by_its_full_path() {
    let nodes = [
        ("/t", None),
        ("/t/sub", None),
        ("/t/sub/f", Some("f")),
        ("/copied", None),
        ("/moved", None),
    ];
    let mut server = Server::with_links(Links::Told, &nodes, &[]);
    server.lists_itself = true;

    let listing = server.connect().list(&remote("/t")).unwrap();
    assert_eq!(listing.len(), 1);
    assert_eq!(listing.left_out, None);

    assert!(transfer(&server, false, "/t", "/copied"));
    assert!(transfer(&server, true, "/t", "/moved"));
    delete(&server, "/copied").unwrap();
    let left = ["/", "/moved", "/moved/t", "/moved/t/sub", "/moved/t/sub/f"];
    assert!(server.nodes().keys().eq(left.map(Path::new)));
}

/// MLSD leaves out what is then looked for with LIST.
#[test]
fn a_link_that_list_shows_out_of_its_folder_is_not_removed() {
    for name in ["../keep/f", "/keep/f", "..", "a\rb"] {
        let nodes = [("/t", None), ("/keep", None), ("/keep/f", Some("kept"))];
        let mut server = Server::with_links(Links::Told, &nodes, &[("/t/broken", "/gone")]);
        server.links_in_t = Some(name);

        let deleted = delete(&server, "/t");

        assert!(
            server.nodes().contains_key(Path::new("/keep/f")),
            "{name:?}"
        );
        if name != ".." {
            let err = deleted.unwrap_err().to_string();
            assert!(err.contains("is not the name of an entry"), "{err}");
            assert_eq!(server.links(), ["/t/broken"]);
        }
    }
}

#[test]
fn a_file_that_arrives_in_part_fails_the_transfer_and_stays() {
    for loses in [Loses::Stored, Loses::Sent, Loses::SentAndTold] {
        for moves in [true, false] {
            let nodes = [
                ("/t", None),
                ("/t/f", Some("a whole file")),
                ("/dest", None),
                ("/dest/t", None),
                ("/dest/t/f", Some("old")),
            ];
            let mut server = Server::with_links(Links::Told, &nodes, &[]);
            server.loses = Some(loses);
            let before = server.nodes();

            assert!(!transfer(&server, moves, "/t", "/dest"), "{loses:?}");
            assert_eq!(server.nodes(), before, "{loses:?}");
        }
    }
}
