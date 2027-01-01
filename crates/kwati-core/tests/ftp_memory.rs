//! Transfers within an FTP server kept in memory, through the real [`FtpBackend`]: what it can tell
//! about a folder depends on the replies of the server.

use kwati_core::{
    copy_between, move_between, AuthMethod, Backend, ConflictPolicy, ConnectionProfile,
    CopyOptions, FtpBackend, Location, Protocol, Secrets, SecretsError,
};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// `None` is a folder, `Some(bytes)` a file.
type Tree = BTreeMap<PathBuf, Option<Vec<u8>>>;

#[derive(Clone)]
struct Server {
    tree: Arc<Mutex<Tree>>,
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
            resolve,
            pwd,
        }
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
            let path = PathBuf::from((self.resolve)(argument));
            let node = self.tree.lock().unwrap().get(&path).cloned();
            let replied = match (command, node) {
                ("USER", _) => say("331 password"),
                ("PASS", _) => say("230 welcome"),
                ("TYPE", _) => say("200 ok"),
                ("FEAT", _) => say("211-Features:\r\n MLST size*;type*;\r\n211 End"),
                ("PASV", _) => {
                    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
                    let port = listener.local_addr().unwrap().port();
                    data = Some(listener);
                    say(&format!("227 (127,0,0,1,{},{})", port / 256, port % 256))
                }
                ("MLSD", Some(None)) => {
                    let _ = say("150 data");
                    let _ = accept(&mut data).write_all(self.mlsd(&path).as_bytes());
                    say("226 done")
                }
                ("RETR", Some(Some(content))) => {
                    let _ = say("150 data");
                    let _ = accept(&mut data).write_all(&content);
                    say("226 done")
                }
                ("STOR", None | Some(Some(_))) => {
                    let _ = say("150 data");
                    let mut content = Vec::new();
                    let _ = accept(&mut data).read_to_end(&mut content);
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
                    say("250 done")
                }
                ("RMD", Some(None)) if self.mlsd(&path).is_empty() => {
                    self.tree.lock().unwrap().remove(&path);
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
                ("AUTH", _) => say("502 no"),
                _ => say("550 no such entry"),
            };
            if replied.is_err() {
                return;
            }
        }
    }

    fn mlsd(&self, dir: &Path) -> String {
        let tree = self.tree.lock().unwrap();
        let entries = tree.iter().filter(|(path, _)| path.parent() == Some(dir));
        entries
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
