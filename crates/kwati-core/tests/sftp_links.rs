//! The SFTP backend against a server of this process, which answers about links as some servers do:
//! ProFTPD follows them in every answer but a listing, and SFTPGo resolves no real path.
#![cfg(unix)]

use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::unix::fs::{symlink, FileExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::{fs, process};

use kwati_core::{
    copy_between, move_between, AuthMethod, Backend, BackendError, Confirmed, ConflictPolicy,
    ConnectionProfile, CopyOptions, KnownHosts, LocalBackend, Location, Protocol, Secrets,
    SecretsError, SftpBackend,
};
use russh::keys::ssh_key::private::{Ed25519Keypair, KeypairData};
use russh::keys::PrivateKey;
use russh::server::{Auth, ChannelOpenHandle, Msg, Server as _, Session};
use russh::{Channel, ChannelId};
use russh_sftp::protocol::{
    Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, Status, StatusCode, Version,
};
use tokio::runtime::Runtime;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Swap {
    AfterTopListing,
    AfterFirstRemoval,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Loses {
    /// Tells it when the file is closed, as with a quota on a network mount.
    AllOnClose,
    /// Tells only the size that is left.
    Half,
}

#[derive(Debug, Clone, Copy, Default)]
struct Answers {
    lstat_follows: bool,
    listing_follows: bool,
    listing_has_no_kinds: bool,
    real_path_resolves: bool,
    has_lsetstat: bool,
    /// The top folder can be used, but not listed.
    top_is_unlisted: bool,
    /// When someone puts the link `lk` in the place of the folder `t`.
    swap: Option<Swap>,
    /// A file in the listing of the folder `t` under a name that no folder can hold.
    lists_in_t: Option<&'static str>,
    /// What becomes of a file that is written.
    loses: Option<Loses>,
}

const PROFTPD: Answers = Answers {
    lstat_follows: true,
    listing_follows: false,
    listing_has_no_kinds: false,
    real_path_resolves: true,
    has_lsetstat: false,
    top_is_unlisted: false,
    swap: None,
    lists_in_t: None,
    loses: None,
};

#[derive(Clone)]
struct Ssh {
    root: PathBuf,
    answers: Answers,
}

impl russh::server::Server for Ssh {
    type Handler = Connection;

    fn new_client(&mut self, _: Option<std::net::SocketAddr>) -> Connection {
        Connection {
            ssh: self.clone(),
            channels: HashMap::new(),
        }
    }
}

struct Connection {
    ssh: Ssh,
    channels: HashMap<ChannelId, Channel<Msg>>,
}

impl russh::server::Handler for Connection {
    type Error = russh::Error;

    async fn auth_password(&mut self, _: &str, _: &str) -> Result<Auth, Self::Error> {
        Ok(Auth::Accept)
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _: &mut Session,
    ) -> Result<(), Self::Error> {
        self.channels.insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }

    async fn subsystem_request(
        &mut self,
        id: ChannelId,
        _: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let channel = self.channels.remove(&id).expect("the channel is open");
        session.channel_success(id)?;
        let disk = Disk {
            ssh: self.ssh.clone(),
            listings: HashMap::new(),
            written: HashSet::new(),
        };
        russh_sftp::server::run(channel.into_stream(), disk).await;
        Ok(())
    }
}

struct Disk {
    ssh: Ssh,
    /// What is left to send of each open folder.
    listings: HashMap<String, Vec<File>>,
    /// The open files that were written to.
    written: HashSet<String>,
}

impl Disk {
    fn real(&self, path: &str) -> PathBuf {
        self.ssh.root.join(path.trim_start_matches('/'))
    }

    fn swap_at(&mut self, now: Swap) -> io::Result<()> {
        if self.ssh.answers.swap != Some(now) {
            return Ok(());
        }
        self.ssh.answers.swap = None;
        fs::rename(self.real("t"), self.real("gone"))?;
        fs::rename(self.real("lk"), self.real("t"))
    }
}

fn status(err: io::Error) -> StatusCode {
    match err.kind() {
        io::ErrorKind::NotFound => StatusCode::NoSuchFile,
        io::ErrorKind::PermissionDenied => StatusCode::PermissionDenied,
        _ => StatusCode::Failure,
    }
}

fn done(id: u32, result: io::Result<()>) -> Result<Status, StatusCode> {
    result.map_err(status)?;
    Ok(Status {
        id,
        status_code: StatusCode::Ok,
        error_message: String::new(),
        language_tag: String::new(),
    })
}

fn attributes(meta: &fs::Metadata) -> FileAttributes {
    FileAttributes {
        size: Some(meta.len()),
        permissions: Some(meta.permissions().mode()),
        ..FileAttributes::empty()
    }
}

impl russh_sftp::server::Handler for Disk {
    type Error = StatusCode;

    fn unimplemented(&self) -> StatusCode {
        StatusCode::OpUnsupported
    }

    async fn init(&mut self, _: u32, _: HashMap<String, String>) -> Result<Version, StatusCode> {
        let mut version = Version::new();
        if self.ssh.answers.has_lsetstat {
            let name = "lsetstat@openssh.com".to_owned();
            version.extensions.insert(name, "1".to_owned());
        }
        Ok(version)
    }

    async fn opendir(&mut self, id: u32, path: String) -> Result<Handle, StatusCode> {
        if self.ssh.answers.top_is_unlisted && path == "/" {
            return Err(StatusCode::PermissionDenied);
        }
        let mut files = Vec::new();
        for entry in fs::read_dir(self.real(&path)).map_err(status)? {
            let entry = entry.map_err(status)?;
            let meta = if self.ssh.answers.listing_follows {
                fs::metadata(entry.path())
            } else {
                entry.metadata()
            }
            .map_err(status)?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let attrs = if self.ssh.answers.listing_has_no_kinds {
                FileAttributes::empty()
            } else {
                attributes(&meta)
            };
            files.push(File::new(name, attrs));
        }
        if let Some(name) = self.ssh.answers.lists_in_t.filter(|_| path == "/t") {
            let attrs = attributes(&fs::metadata(self.real("t/f")).map_err(status)?);
            files.push(File::new(name, attrs));
        }
        if path == "/" {
            self.swap_at(Swap::AfterTopListing).map_err(status)?;
        }
        self.listings.insert(path.clone(), files);
        Ok(Handle { id, handle: path })
    }

    async fn readdir(&mut self, id: u32, handle: String) -> Result<Name, StatusCode> {
        let files = self.listings.insert(handle, Vec::new()).unwrap_or_default();
        if files.is_empty() {
            return Err(StatusCode::Eof);
        }
        Ok(Name { id, files })
    }

    async fn close(&mut self, id: u32, handle: String) -> Result<Status, StatusCode> {
        self.listings.remove(&handle);
        if self.written.remove(&handle) && self.ssh.answers.loses == Some(Loses::AllOnClose) {
            return Err(StatusCode::Failure);
        }
        done(id, Ok(()))
    }

    async fn fstat(&mut self, id: u32, handle: String) -> Result<Attrs, StatusCode> {
        self.stat(id, handle).await
    }

    async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, StatusCode> {
        let attrs = attributes(&fs::metadata(self.real(&path)).map_err(status)?);
        Ok(Attrs { id, attrs })
    }

    async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, StatusCode> {
        if self.ssh.answers.lstat_follows {
            return self.stat(id, path).await;
        }
        let attrs = attributes(&fs::symlink_metadata(self.real(&path)).map_err(status)?);
        Ok(Attrs { id, attrs })
    }

    async fn realpath(&mut self, id: u32, path: String) -> Result<Name, StatusCode> {
        let real = if self.ssh.answers.real_path_resolves {
            let real = self.real(&path).canonicalize().map_err(status)?;
            let below = real.strip_prefix(&self.ssh.root).expect("is in the root");
            Path::new("/").join(below).display().to_string()
        } else {
            path
        };
        let files = vec![File::dummy(real)];
        Ok(Name { id, files })
    }

    async fn open(
        &mut self,
        id: u32,
        path: String,
        flags: OpenFlags,
        _: FileAttributes,
    ) -> Result<Handle, StatusCode> {
        if flags.contains(OpenFlags::CREATE) {
            fs::File::create(self.real(&path)).map_err(status)?;
        }
        Ok(Handle { id, handle: path })
    }

    async fn read(
        &mut self,
        id: u32,
        handle: String,
        offset: u64,
        len: u32,
    ) -> Result<Data, StatusCode> {
        let mut data = Vec::new();
        let mut file = fs::File::open(self.real(&handle)).map_err(status)?;
        file.seek(SeekFrom::Start(offset)).map_err(status)?;
        file.take(len.into())
            .read_to_end(&mut data)
            .map_err(status)?;
        if data.is_empty() {
            return Err(StatusCode::Eof);
        }
        Ok(Data { id, data })
    }

    async fn write(
        &mut self,
        id: u32,
        handle: String,
        offset: u64,
        mut data: Vec<u8>,
    ) -> Result<Status, StatusCode> {
        if self.ssh.answers.loses == Some(Loses::Half) {
            data.truncate(data.len() / 2);
        }
        let file = fs::File::options().write(true).open(self.real(&handle));
        let written = file.and_then(|file| file.write_all_at(&data, offset));
        self.written.insert(handle);
        done(id, written)
    }

    async fn rename(&mut self, id: u32, from: String, to: String) -> Result<Status, StatusCode> {
        done(id, fs::rename(self.real(&from), self.real(&to)))
    }

    async fn remove(&mut self, id: u32, path: String) -> Result<Status, StatusCode> {
        done(id, fs::remove_file(self.real(&path)))
    }

    async fn rmdir(&mut self, id: u32, path: String) -> Result<Status, StatusCode> {
        let removed = fs::remove_dir(self.real(&path));
        self.swap_at(Swap::AfterFirstRemoval).map_err(status)?;
        done(id, removed)
    }
}

struct Password;

impl Secrets for Password {
    fn get(&self, _: &str) -> Result<Option<String>, SecretsError> {
        Ok(Some("password".into()))
    }
    fn set(&self, _: &str, _: &str) -> Result<(), SecretsError> {
        Ok(())
    }
    fn delete(&self, _: &str) -> Result<(), SecretsError> {
        Ok(())
    }
}

struct Server {
    backend: SftpBackend,
    root: PathBuf,
    _rt: Runtime,
}

impl Server {
    /// Holds `keep`, which the links `t/l` and `lk` lead to, and the folder `t/s`.
    fn new(answers: Answers) -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let n = N.fetch_add(1, Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!("kwati_sftp_links_{}_{n}", process::id()));
        for folder in ["server/t/s", "server/keep/s", "dest"] {
            fs::create_dir_all(root.join(folder)).unwrap();
        }
        let root = root.canonicalize().unwrap();
        for file in ["t/f", "t/s/f", "keep/f", "keep/s/f"] {
            fs::write(root.join("server").join(file), file).unwrap();
        }
        symlink("../keep", root.join("server/t/l")).unwrap();
        symlink("keep", root.join("server/lk")).unwrap();

        let rt = Runtime::new().unwrap();
        let listener = rt
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let key = KeypairData::from(Ed25519Keypair::from_seed(&[7; 32]));
        let config = Arc::new(russh::server::Config {
            keys: vec![PrivateKey::new(key, "").unwrap()],
            ..Default::default()
        });
        let mut ssh = Ssh {
            root: root.join("server"),
            answers,
        };
        rt.spawn(async move { ssh.run_on_socket(config, &listener).await });

        let profile = ConnectionProfile {
            id: "server".into(),
            name: "test".into(),
            protocol: Protocol::Sftp,
            host: "127.0.0.1".into(),
            port,
            user: "user".into(),
            start_path: "/".into(),
            auth: AuthMethod::Password,
            private_key_path: None,
            allow_insecure: false,
        };
        let known_hosts = KnownHosts::new(root.join("known_hosts"));
        let Err(err) = SftpBackend::connect(&profile, &Password, &known_hosts) else {
            panic!("an empty known_hosts must not connect");
        };
        known_hosts.trust(err.host_key_unknown().unwrap()).unwrap();
        Self {
            backend: SftpBackend::connect(&profile, &Password, &known_hosts).unwrap(),
            root,
            _rt: rt,
        }
    }

    fn delete(&self, path: &str) -> Result<(), BackendError> {
        self.backend
            .delete_permanently(&at(path), Confirmed::user_confirmed())
    }

    fn move_away(&self, path: &str) -> Result<(), BackendError> {
        let dest = Location::Local(self.root.join("dest"));
        let options = CopyOptions::new(ConflictPolicy::Skip, Arc::default());
        move_between(
            &self.backend,
            &at(path),
            &LocalBackend::new(),
            &dest,
            &options,
            &mut |_| {},
        )
        .map(drop)
    }

    fn copy_away(&self, path: &str, policy: ConflictPolicy) -> Result<(), BackendError> {
        copy_between(
            &self.backend,
            &at(path),
            &LocalBackend::new(),
            &Location::Local(self.root.join("dest")),
            &CopyOptions::new(policy, Arc::default()),
            &mut |_| {},
        )
        .map(drop)
    }

    fn has(&self, path: &str) -> bool {
        self.root
            .join("server")
            .join(path)
            .symlink_metadata()
            .is_ok()
    }

    fn assert_keep_is_whole(&self) {
        for file in ["keep/f", "keep/s/f"] {
            assert!(self.has(file), "{file} was lost");
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn at(path: &str) -> Location {
    Location::Remote {
        profile_id: "server".into(),
        path: Path::new("/").join(path),
    }
}

#[test]
fn a_link_that_the_server_calls_a_folder_is_deleted_alone() {
    let s = Server::new(PROFTPD);
    let deleted = s.delete("t/l");
    s.assert_keep_is_whole();
    deleted.unwrap();
    assert!(!s.has("t/l"));
    s.delete("t").unwrap();
    assert!(!s.has("t"));
}

#[test]
fn a_move_keeps_what_a_link_that_the_server_calls_a_folder_leads_to() {
    for path in ["t/l", "t"] {
        let s = Server::new(PROFTPD);
        let moved = s.move_away(path);
        s.assert_keep_is_whole();
        moved.unwrap();
        assert!(!s.has(path), "{path} was not moved");
        assert!(s
            .root
            .join("dest")
            .join(path.trim_start_matches("t/"))
            .exists());
    }
}

#[test]
fn nothing_is_lost_behind_a_link_that_only_the_listing_calls_a_folder() {
    let answers = Answers {
        listing_follows: true,
        ..Answers::default()
    };
    let s = Server::new(answers);
    let stopped = s.delete("t");
    s.assert_keep_is_whole();
    stopped.unwrap_err();
    s.delete("t/l").unwrap();
    s.assert_keep_is_whole();

    let s = Server::new(answers);
    let moved = s.move_away("t");
    s.assert_keep_is_whole();
    moved.unwrap();
    assert!(!s.has("t") && s.root.join("dest/t/s/f").exists());
}

#[test]
fn nothing_is_deleted_where_no_answer_tells_a_link_from_a_folder() {
    let s = Server::new(Answers {
        listing_has_no_kinds: true,
        ..PROFTPD
    });
    for path in ["lk", "t"] {
        let refused = s.delete(path);
        s.assert_keep_is_whole();
        let err = refused.unwrap_err().to_string();
        assert!(err.contains("does not tell whether"), "{err}");
    }
    assert!(s.has("lk") && s.has("t/s/f"));
}

#[test]
fn a_folder_is_deleted_without_a_listing_of_its_parent_only_if_lstat_is_right() {
    let mut answers = Answers {
        top_is_unlisted: true,
        ..PROFTPD
    };
    let s = Server::new(answers);
    for path in ["lk", "t"] {
        let refused = s.delete(path);
        s.assert_keep_is_whole();
        let err = refused.unwrap_err().to_string();
        assert!(err.contains("does not tell whether"), "{err}");
    }
    assert!(s.has("t/s/f"));

    answers.lstat_follows = false;
    answers.has_lsetstat = true;
    let s = Server::new(answers);
    s.delete("lk").unwrap();
    s.delete("t").unwrap();
    s.assert_keep_is_whole();
    assert!(!s.has("lk") && !s.has("t"));
}

#[test]
fn a_delete_notices_a_link_in_the_place_of_a_folder_where_real_paths_are_not_resolved() {
    let s = Server::new(Answers {
        swap: Some(Swap::AfterFirstRemoval),
        ..Answers::default()
    });
    for n in 0..9 {
        for folder in ["t", "keep"] {
            let folder = s.root.join(format!("server/{folder}/{n}"));
            fs::create_dir(&folder).unwrap();
            fs::write(folder.join("f"), "f").unwrap();
        }
    }
    let stopped = s.delete("t");
    s.assert_keep_is_whole();
    for n in 0..9 {
        assert!(s.has(&format!("keep/{n}/f")), "keep/{n}/f was lost");
    }
    let err = stopped.unwrap_err().to_string();
    assert!(err.contains("was replaced meanwhile"), "{err}");
}

#[test]
fn a_delete_notices_a_link_in_the_place_of_the_chosen_folder_after_it_was_listed() {
    let s = Server::new(Answers {
        swap: Some(Swap::AfterTopListing),
        ..PROFTPD
    });
    // The check before each folder would notice it too.
    for folder in ["t/s", "keep/s"] {
        fs::remove_dir_all(s.root.join("server").join(folder)).unwrap();
    }
    let stopped = s.delete("t");
    assert!(s.has("keep/f"), "keep/f was lost");
    let err = stopped.unwrap_err().to_string();
    assert!(err.contains("was replaced meanwhile"), "{err}");
}

/// These lead to a file that is there, but for the last, which the library leaves out by itself.
const ESCAPING: [&str; 6] = [
    "../keep/f",
    "../../server/keep/f",
    "/keep/f",
    "s/../../keep/f",
    "",
    "..",
];

fn listing_in_t(name: &'static str) -> Server {
    Server::new(Answers {
        lists_in_t: Some(name),
        ..Answers::default()
    })
}

fn assert_refused(name: &str, result: Result<(), BackendError>) {
    if name != ".." {
        let err = result.unwrap_err().to_string();
        assert!(err.contains("is not the name of an entry"), "{name}: {err}");
    }
}

#[test]
fn a_listed_name_that_leads_out_of_its_folder_is_left_out() {
    for name in ESCAPING {
        let listing = listing_in_t(name).backend.list(&at("t")).unwrap();
        let names: Vec<_> = listing.iter().map(|entry| entry.display_name()).collect();
        assert_eq!(names, ["l", "s", "f"], "{name}");
        assert_eq!(listing.left_out.is_some(), name != "..", "{name}");
    }
}

#[test]
fn a_download_writes_only_in_its_folder() {
    for name in ESCAPING {
        for policy in [ConflictPolicy::Replace, ConflictPolicy::KeepBoth] {
            let s = listing_in_t(name);
            let here = s.root.join("dest/keep");
            fs::create_dir(&here).unwrap();
            fs::write(here.join("f"), "here").unwrap();

            let copied = s.copy_away("t", policy);

            assert_eq!(fs::read(here.join("f")).unwrap(), b"here", "{name}");
            assert_eq!(fs::read_dir(&here).unwrap().count(), 1, "{name}");
            assert_refused(name, copied);
        }
    }
}

#[test]
fn a_delete_stays_in_its_folder() {
    for name in ESCAPING {
        let s = listing_in_t(name);
        let deleted = s.delete("t");
        s.assert_keep_is_whole();
        assert_refused(name, deleted);
    }
}

#[test]
fn a_move_stays_in_its_folder() {
    for name in ESCAPING {
        let s = listing_in_t(name);
        let moved = s.move_away("t");
        s.assert_keep_is_whole();
        assert_refused(name, moved);
        assert!(name == ".." || s.has("t/f") && s.has("t/s/f"), "{name}");
    }
}

/// Of these, a server on Windows could hold none.
#[test]
fn a_folder_with_names_that_only_windows_refuses_is_browsed_and_copied() {
    let s = Server::new(Answers::default());
    let names = ["C:", "a:b", "a\\b", "..\\keep"];
    for name in names {
        fs::write(s.root.join("server/t/s").join(name), name).unwrap();
    }

    let listing = s.backend.list(&at("t/s")).unwrap();
    assert_eq!(listing.len(), names.len() + 1);
    s.copy_away("t/s", ConflictPolicy::Skip).unwrap();
    for name in names {
        assert!(s.root.join("dest/s").join(name).exists(), "{name}");
    }
    s.delete("t/s").unwrap();
    assert!(!s.has("t/s"));
}

#[test]
fn a_file_that_the_server_did_not_keep_whole_stays_at_the_source() {
    for loses in [None, Some(Loses::AllOnClose), Some(Loses::Half)] {
        let server = Server::new(Answers {
            loses,
            ..Answers::default()
        });
        let file = server.root.join("new");
        fs::write(&file, "a whole file").unwrap();

        let moved = move_between(
            &LocalBackend::new(),
            &Location::Local(file.clone()),
            &server.backend,
            &at("keep"),
            &CopyOptions::new(ConflictPolicy::Skip, Arc::default()),
            &mut |_| {},
        );

        assert_eq!(moved.is_err(), loses.is_some(), "{loses:?}");
        assert_eq!(file.exists(), loses.is_some(), "{loses:?}");
        assert_eq!(server.has("keep/new"), loses.is_none(), "{loses:?}");
        assert!(!server.has("keep/.new.kwati-partial"), "{loses:?}");
    }
}
