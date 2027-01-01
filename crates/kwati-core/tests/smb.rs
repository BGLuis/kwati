#![cfg(feature = "remote-tests")]
//! SMB backend against a real Samba or Windows server. Compiled only with the `remote-tests`
//! feature:
//!
//! ```text
//! KWATI_SMB_TEST_HOST=127.0.0.1 KWATI_SMB_TEST_PORT=1445 KWATI_SMB_TEST_USER=kwati \
//! KWATI_SMB_TEST_PASSWORD=secret KWATI_SMB_TEST_SHARE=share \
//! cargo test -p kwati-core --features remote-tests smb_
//! ```
//!
//! The user must be able to write to the share. The tests create and delete their own folder in
//! it. Set `KWATI_SMB_TEST_SMB1_PORT` to the port of a server limited to SMB1
//! (`server max protocol = NT1`) to also run `smb_refuses_smb1`. Set `KWATI_SMB_TEST_LINK` to the
//! name of a symlink in the root of the share that leads to `kwati-linked/` and that same name,
//! which need not exist, to also run `smb_transfers_recognise_a_folder_behind_a_symlink`. Set
//! `KWATI_SMB_TEST_SHELL` to a command that runs its last argument in a shell on the server, such
//! as `docker exec samba sh -c`, to also run the tests with other symlinks. The share is expected
//! at `/share` there.

use kwati_core::{
    copy_between, move_between, AuthMethod, Backend, BackendError, Confirmed, ConflictPolicy,
    ConnectionProfile, CopyOptions, CopyOutcome, EntryKind, LocalBackend, Location, Protocol,
    Secrets, SecretsError, SmbBackend,
};
use std::collections::HashMap;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

const PROFILE_ID: &str = "test-smb";

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("set {name} to run the remote tests"))
}

#[derive(Default)]
struct MapSecrets(Mutex<HashMap<String, String>>);

impl MapSecrets {
    fn with(password: &str) -> Self {
        let secrets = Self::default();
        secrets.set(PROFILE_ID, password).unwrap();
        secrets
    }
}

impl Secrets for MapSecrets {
    fn get(&self, id: &str) -> Result<Option<String>, SecretsError> {
        Ok(self.0.lock().unwrap().get(id).cloned())
    }
    fn set(&self, id: &str, secret: &str) -> Result<(), SecretsError> {
        self.0.lock().unwrap().insert(id.into(), secret.into());
        Ok(())
    }
    fn delete(&self, id: &str) -> Result<(), SecretsError> {
        self.0.lock().unwrap().remove(id);
        Ok(())
    }
}

/// Counts reads of the password, to show a refused one is not retried.
struct CountingSecrets {
    inner: MapSecrets,
    reads: AtomicUsize,
}

impl Secrets for CountingSecrets {
    fn get(&self, id: &str) -> Result<Option<String>, SecretsError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.inner.get(id)
    }
    fn set(&self, id: &str, secret: &str) -> Result<(), SecretsError> {
        self.inner.set(id, secret)
    }
    fn delete(&self, id: &str) -> Result<(), SecretsError> {
        self.inner.delete(id)
    }
}

fn profile(port: u16) -> ConnectionProfile {
    ConnectionProfile {
        id: PROFILE_ID.into(),
        name: "test".into(),
        protocol: Protocol::Smb,
        host: env("KWATI_SMB_TEST_HOST"),
        port,
        user: env("KWATI_SMB_TEST_USER"),
        start_path: format!("/{}", env("KWATI_SMB_TEST_SHARE")),
        auth: AuthMethod::Password,
        private_key_path: None,
        allow_insecure: false,
    }
}

fn port() -> u16 {
    env("KWATI_SMB_TEST_PORT").parse().unwrap()
}

fn remote(path: &str) -> Location {
    Location::Remote {
        profile_id: PROFILE_ID.into(),
        path: path.into(),
    }
}

/// Connects and returns a fresh folder in the test share, deleted on drop.
struct Server {
    backend: SmbBackend,
    dir: String,
}

impl Server {
    fn new() -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        Self::in_folder(format!(
            "/{}/kwati-smb-{}-{}",
            env("KWATI_SMB_TEST_SHARE"),
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ))
    }

    fn in_folder(dir: String) -> Self {
        let profile = profile(port());
        let backend =
            SmbBackend::connect(&profile, &MapSecrets::with(&env("KWATI_SMB_TEST_PASSWORD")))
                .unwrap();
        backend.create_dir(&remote(&dir)).unwrap();
        Self { backend, dir }
    }

    fn at(&self, name: &str) -> Location {
        remote(&format!("{}/{name}", self.dir))
    }

    fn put(&self, name: &str, content: &[u8]) {
        let mut w = self.backend.open_write(&self.at(name)).unwrap();
        w.write_all(content).unwrap();
        w.flush().unwrap();
    }

    fn get(&self, name: &str) -> Vec<u8> {
        let mut out = Vec::new();
        self.backend
            .open_read(&self.at(name))
            .unwrap()
            .read_to_end(&mut out)
            .unwrap();
        out
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self
            .backend
            .delete_permanently(&remote(&self.dir), Confirmed::user_confirmed());
    }
}

fn kind(err: BackendError) -> ErrorKind {
    match err {
        BackendError::Io(err) => err.kind(),
        BackendError::Unsupported => ErrorKind::Unsupported,
    }
}

#[test]
fn smb_list_and_stat() {
    let s = Server::new();
    s.put("a.txt", b"hello");
    s.backend.create_dir(&s.at("sub")).unwrap();

    let listing = s.backend.list(&remote(&s.dir)).unwrap();
    let names: Vec<_> = listing.iter().map(|e| e.display_name()).collect();
    assert_eq!(names, ["sub", "a.txt"], "folders first, no . or ..");
    assert!(listing[0].is_dir() && !listing[1].is_dir());
    assert_eq!(listing[1].size, Some(5));

    let meta = s.backend.stat(&s.at("a.txt")).unwrap();
    assert_eq!((meta.kind, meta.len), (EntryKind::File, 5));
    assert_eq!(s.backend.stat(&s.at("sub")).unwrap().kind, EntryKind::Dir);
    assert_eq!(
        kind(s.backend.stat(&s.at("missing")).unwrap_err()),
        ErrorKind::NotFound
    );
}

#[test]
fn smb_read_write_truncates() {
    let s = Server::new();
    s.put("f", b"a long first content");
    s.put("f", b"short");
    assert_eq!(s.get("f"), b"short");

    let big: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    s.put("big", &big);
    assert_eq!(
        s.get("big"),
        big,
        "content larger than one SMB read or write"
    );
}

#[test]
fn smb_rename_replaces_a_file() {
    let s = Server::new();
    s.put("from", b"new");
    s.put("to", b"old");
    s.backend.rename(&s.at("from"), &s.at("to")).unwrap();
    assert_eq!(s.get("to"), b"new");
    assert_eq!(
        kind(s.backend.stat(&s.at("from")).unwrap_err()),
        ErrorKind::NotFound
    );
}

#[test]
fn smb_create_dir_refuses_an_existing_name() {
    let s = Server::new();
    s.backend.create_dir(&s.at("d")).unwrap();
    assert_eq!(
        kind(s.backend.create_dir(&s.at("d")).unwrap_err()),
        ErrorKind::AlreadyExists
    );
}

#[test]
fn smb_delete_removes_a_folder_with_its_contents() {
    let s = Server::new();
    s.backend.create_dir(&s.at("d")).unwrap();
    s.backend.create_dir(&s.at("d/inner")).unwrap();
    s.put("d/inner/f", b"x");
    s.put("loose", b"y");

    s.backend
        .delete_permanently(&s.at("d"), Confirmed::user_confirmed())
        .unwrap();
    s.backend
        .delete_permanently(&s.at("loose"), Confirmed::user_confirmed())
        .unwrap();
    assert!(s.backend.list(&remote(&s.dir)).unwrap().is_empty());
    assert!(s
        .backend
        .trash(&s.at("x"))
        .unwrap_err()
        .is_trash_unavailable());
}

#[test]
fn smb_copy_from_local_and_back() {
    let s = Server::new();
    let local = std::env::temp_dir().join(format!("kwati_smb_copy_{}", std::process::id()));
    let _ = fs::remove_dir_all(&local);
    fs::create_dir_all(local.join("tree/nested")).unwrap();
    fs::write(local.join("tree/nested/f.txt"), b"payload").unwrap();
    let options = CopyOptions::new(ConflictPolicy::Skip, Default::default());

    let up = copy_between(
        &LocalBackend::default(),
        &Location::Local(local.join("tree")),
        &s.backend,
        &remote(&s.dir),
        &options,
        &mut |_| {},
    )
    .unwrap();
    assert!(matches!(up, CopyOutcome::Completed));
    assert_eq!(s.get("tree/nested/f.txt"), b"payload");

    let back: PathBuf = local.join("back");
    fs::create_dir_all(&back).unwrap();
    copy_between(
        &s.backend,
        &s.at("tree"),
        &LocalBackend::default(),
        &Location::Local(back.clone()),
        &options,
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(
        fs::read(back.join("tree/nested/f.txt")).unwrap(),
        b"payload"
    );
    let _ = fs::remove_dir_all(&local);
}

#[test]
fn smb_move_recognises_a_folder_spelled_in_another_case() {
    let s = Server::new();
    s.backend.create_dir(&s.at("docs")).unwrap();
    s.backend.create_dir(&s.at("docs/sub")).unwrap();
    s.put("docs/a.txt", b"only");
    let move_to = |from: &str, dest_dir: &str| {
        move_between(
            &s.backend,
            &s.at(from),
            &s.backend,
            &s.at(dest_dir),
            &CopyOptions::new(ConflictPolicy::Replace, Default::default()),
            &mut |_| {},
        )
    };

    move_to("docs/a.txt", "Docs").unwrap();
    assert!(move_to("docs", "Docs/sub").is_err());

    assert_eq!(s.get("docs/a.txt"), b"only");
}

#[test]
fn smb_transfers_recognise_a_folder_behind_a_symlink() {
    let Ok(x) = std::env::var("KWATI_SMB_TEST_LINK") else {
        eprintln!("KWATI_SMB_TEST_LINK is not set; skipping");
        return;
    };
    let share = format!("/{}", env("KWATI_SMB_TEST_SHARE"));
    let link = format!("{share}/{x}");
    let s = Server::in_folder(format!("{share}/kwati-linked"));
    let folders = ["", "/y", "/y/X", "/y/X/y", "/y/X/y/X", "/d"];
    for folder in folders {
        let folder = format!("X{folder}").replace('X', &x);
        s.backend.create_dir(&s.at(&folder)).unwrap();
    }
    s.backend.create_dir(&s.at("other")).unwrap();
    let files = ["X/X", "X/d/X", "X/y/X/y/X/g"].map(|file| file.replace('X', &x));
    for file in &files {
        s.put(file, file.as_bytes());
    }
    let transfer = |moves: bool, from: &str, dest_dir: &str, policy| {
        let run = if moves { move_between } else { copy_between };
        run(
            &s.backend,
            &remote(from),
            &s.backend,
            &remote(dest_dir),
            &CopyOptions::new(policy, Default::default()),
            &mut |_| {},
        )
    };
    let assert_unchanged = |step: &str| {
        for file in &files {
            assert_eq!(s.get(file), file.as_bytes(), "{step}");
        }
        let nested = s.at(&format!("{x}/kwati-linked"));
        assert!(s.backend.stat(&nested).is_err(), "{step}");
        let names = s.backend.list(&remote(&link)).unwrap();
        assert_eq!(names.len(), 3, "{step}");
    };

    let (skip, replace) = (ConflictPolicy::Skip, ConflictPolicy::Replace);
    for (from, dest_dir, policies) in [
        (format!("{link}/y/{x}"), &s.dir, &[skip, replace][..]),
        (s.dir.clone(), &link, &[skip, replace]),
        (format!("{link}/{x}"), &s.dir, &[replace]),
        (format!("{link}/d/{x}"), &s.dir, &[replace]),
    ] {
        for policy in policies {
            for moves in [true, false] {
                let result = transfer(moves, &from, dest_dir, *policy);
                assert!(result.is_err(), "{from} to {dest_dir}");
                assert_unchanged(&from);
            }
        }
    }

    // In the root of the share the folder faces the symlink to itself.
    let folder = format!("{}/{x}", s.dir);
    for policy in [skip, replace] {
        assert!(transfer(true, &folder, &share, policy).is_err());
        assert_unchanged("onto a symlink to itself");
    }
    let file = format!("{link}/{x}");
    transfer(true, &file, &folder, replace).unwrap();
    assert_unchanged("into its own folder");

    transfer(true, &file, &format!("{}/other", s.dir), replace).unwrap();
    assert_eq!(s.get(&format!("other/{x}")), files[0].as_bytes());
    assert!(s.backend.stat(&s.at(&files[0])).is_err());
    let other = s.backend.list(&s.at("other")).unwrap();
    assert_eq!(other.len(), 1, "the mark of the move is gone");
}

#[test]
fn smb_bad_credentials() {
    let secrets = CountingSecrets {
        inner: MapSecrets::with("certainly-not-the-password"),
        reads: AtomicUsize::new(0),
    };
    let err = SmbBackend::connect(&profile(port()), &secrets)
        .err()
        .expect("a wrong password must not connect");
    let failure = err
        .authentication_failed()
        .expect("reported as AuthenticationFailed");
    assert_eq!(failure.user, env("KWATI_SMB_TEST_USER"));
    assert_eq!(
        secrets.reads.load(Ordering::SeqCst),
        1,
        "the password is read once and never retried"
    );
}

#[test]
fn smb_refuses_smb1() {
    let Ok(port) = std::env::var("KWATI_SMB_TEST_SMB1_PORT") else {
        eprintln!("KWATI_SMB_TEST_SMB1_PORT is not set; skipping");
        return;
    };
    let err = SmbBackend::connect(
        &profile(port.parse().unwrap()),
        &MapSecrets::with(&env("KWATI_SMB_TEST_PASSWORD")),
    )
    .err()
    .expect("an SMB1-only server must be refused");
    assert_eq!(kind(err), ErrorKind::Unsupported);
}

#[test]
fn smb_remove_dir_refuses_a_folder_that_holds_something() {
    let s = Server::new();
    s.backend.create_dir(&s.at("d")).unwrap();
    s.put("d/f", b"kept");

    assert!(s.backend.remove_dir(&s.at("d")).is_err());
    assert!(s.backend.remove_dir(&s.at("d/f")).is_err());
    assert_eq!(s.get("d/f"), b"kept");

    let file = s.at("d/f");
    s.backend
        .delete_permanently(&file, Confirmed::user_confirmed())
        .unwrap();
    s.backend.remove_dir(&s.at("d")).unwrap();
    assert!(s.backend.stat(&s.at("d")).is_err());
}

/// A folder with what links lead to beside `t`, which is to be deleted or moved.
struct Linked {
    server: Server,
}

const LINKS: [(&str, &str); 10] = [
    ("t/out", "../keep"),
    ("t/real/out", "../../keep"),
    ("t/empty", "../empty"),
    ("t/file", "../keep/k.txt"),
    ("t/k.txt", "../keep/k.txt"),
    ("t/up", ".."),
    ("t/self", "."),
    ("t/sibling", "real"),
    ("t/broken", "nowhere"),
    ("t/real/cousin", "../other"),
];

const FILES: [&str; 5] = [
    "t/f.txt",
    "t/real/r.txt",
    "t/other/o.txt",
    "keep/k.txt",
    "keep/sub/s.txt",
];

/// Runs `test` with each link in a tree of its own.
fn for_each_link(test: impl Fn(Linked, (&str, &str)) + Sync) {
    std::thread::scope(|scope| {
        for link in LINKS {
            let test = &test;
            scope.spawn(move || {
                if let Some(linked) = Linked::new(&[link]) {
                    test(linked, link);
                }
            });
        }
    });
}

/// A copy follows these as far as the server does.
fn is_endless(link: (&str, &str)) -> bool {
    [".", ".."].contains(&link.1)
}

impl Linked {
    fn new(links: &[(&str, &str)]) -> Option<Self> {
        if std::env::var("KWATI_SMB_TEST_SHELL").is_err() {
            eprintln!("KWATI_SMB_TEST_SHELL is not set; skipping");
            return None;
        }
        let linked = Self {
            server: Server::new(),
        };
        let mut script = String::from("mkdir -p t/real t/other keep/sub empty dest");
        for file in FILES {
            script += &format!(" && printf {file} > {file}");
        }
        for (link, target) in links {
            script += &format!(" && ln -s {target} {link}");
        }
        linked.shell(&format!("{script} && chown -hR $(stat -c %u:%g .) ."));
        Some(linked)
    }

    fn shell(&self, script: &str) -> String {
        let shell = env("KWATI_SMB_TEST_SHELL");
        let mut shell = shell.split_whitespace();
        let dir =
            self.server
                .dir
                .replacen(&format!("/{}", env("KWATI_SMB_TEST_SHARE")), "/share", 1);
        let output = std::process::Command::new(shell.next().unwrap())
            .args(shell)
            .arg(format!("cd {dir} && {script}"))
            .output()
            .unwrap();
        assert!(output.status.success(), "{script}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    /// The entries whose path matches, as they are on the disk of the server.
    fn entries(&self, pattern: &str) -> String {
        self.shell(&format!("find . -path './{pattern}' | sort"))
    }

    fn delete(&self, path: &str) -> Result<(), BackendError> {
        let path = self.server.at(path);
        self.server
            .backend
            .delete_permanently(&path, Confirmed::user_confirmed())
    }

    fn move_to_dest(&self, path: &str) -> Result<CopyOutcome, BackendError> {
        move_between(
            &self.server.backend,
            &self.server.at(path),
            &self.server.backend,
            &self.server.at("dest"),
            &CopyOptions::new(ConflictPolicy::Skip, Default::default()),
            &mut |_| {},
        )
    }

    fn assert_targets_kept(&self, step: &str) {
        let keep = "./keep\n./keep/k.txt\n./keep/sub\n./keep/sub/s.txt\n";
        assert_eq!(self.entries("keep*"), keep, "{step}");
        assert_eq!(self.entries("empty*"), "./empty\n", "{step}");
        assert_eq!(self.server.get("keep/k.txt"), b"keep/k.txt", "{step}");
    }
}

impl Drop for Linked {
    fn drop(&mut self) {
        // What the server does not let be deleted would stay in the share.
        self.shell("rm -rf t dest");
    }
}

#[test]
fn smb_deleting_a_folder_keeps_what_its_links_lead_to() {
    for_each_link(|linked, link| {
        let deleted = linked.delete("t");

        linked.assert_targets_kept(link.0);
        let left = linked.entries("t*");
        match deleted {
            Ok(()) => assert_eq!(left, "", "{link:?}"),
            Err(err) => {
                let err = err.to_string();
                println!("{link:?}: {err}");
                assert!(err.contains(&format!("{}/t", linked.server.dir)), "{err}");
                assert!(left.contains(link.0), "{link:?}: {err}");
            }
        }
    });
}

#[test]
fn smb_deleting_a_link_keeps_what_it_leads_to() {
    for_each_link(|linked, link| check_chosen(&linked, link, || linked.delete(link.0)));
}

#[test]
fn smb_moving_a_link_keeps_what_it_leads_to() {
    for_each_link(|linked, link| {
        if !is_endless(link) {
            check_chosen(&linked, link, || linked.move_to_dest(link.0).map(drop));
        }
    });
}

fn check_chosen(linked: &Linked, link: (&str, &str), run: impl Fn() -> Result<(), BackendError>) {
    let mut expected = linked.entries("t*");

    let result = run();

    linked.assert_targets_kept(link.0);
    match result {
        Ok(()) => expected = expected.replace(&format!("./{}\n", link.0), ""),
        // It is not even listed.
        Err(_) if link.0 == "t/broken" => {}
        Err(err) => {
            let err = err.to_string();
            println!("{link:?} chosen: {err}");
            let path = format!("{}/{}", linked.server.dir, link.0);
            assert!(err.contains(&path), "{err}");
        }
    }
    assert_eq!(linked.entries("t*"), expected, "{link:?}");
}

#[test]
fn smb_moving_a_folder_keeps_what_its_links_lead_to() {
    for_each_link(|linked, link| {
        if is_endless(link) {
            return;
        }

        let moved = linked.move_to_dest("t");

        linked.assert_targets_kept(link.0);
        println!("{link:?} in a moved folder: {moved:?}");
        if moved.is_ok() {
            assert_eq!(linked.entries("t*"), "", "{link:?}");
        }
        for file in ["f.txt", "real/r.txt", "other/o.txt"] {
            let is_kept = ["t", "dest/t"]
                .iter()
                .any(|dir| !linked.entries(&format!("{dir}/{file}")).is_empty());
            assert!(is_kept, "{link:?} {file}");
        }
    });
}

#[test]
fn smb_deletes_what_was_chosen_behind_a_link() {
    let Some(linked) = Linked::new(&[("t/out", "../keep"), ("t/twin", "real")]) else {
        return;
    };

    linked.delete("t/out/k.txt").unwrap();
    linked.delete("t/out/sub").unwrap();
    assert_eq!(linked.entries("keep*"), "./keep\n");

    // Listed under another name, as Windows cannot hold this one.
    linked.shell("printf odd > t/real/o:d && ln -s o:d t/real/link && ln -s 'real/o:d' t/odd");
    let list = || {
        let listing = linked.server.backend.list(&linked.server.at("t/real"));
        let names = listing.unwrap();
        names.iter().map(|e| e.display_name()).collect::<Vec<_>>()
    };
    for link in ["t/odd", "t/real/link"] {
        let deleted = linked.delete(link);
        let left = linked.entries("t/*");
        assert!(left.contains("./t/real/o:d\n"), "{deleted:?}");
        assert_eq!(left.contains(link), deleted.is_err(), "{deleted:?}");
    }
    linked.shell("rm -f t/real/link");
    for name in list() {
        linked.delete(&format!("t/real/{name}")).unwrap();
    }
    assert_eq!(linked.entries("t/real*"), "./t/real\n");
}
