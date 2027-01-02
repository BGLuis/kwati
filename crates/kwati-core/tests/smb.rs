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
use std::path::{Path, PathBuf};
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
        let mut script = String::from("mkdir -p t/real t/other keep/sub empty dest");
        for file in FILES {
            script += &format!(" && printf {file} > {file}");
        }
        for (link, target) in links {
            script += &format!(" && ln -s {target} {link}");
        }
        Self::with_script(&script)
    }

    fn with_script(script: &str) -> Option<Self> {
        if std::env::var("KWATI_SMB_TEST_SHELL").is_err() {
            eprintln!("KWATI_SMB_TEST_SHELL is not set; skipping");
            return None;
        }
        let linked = Self {
            server: Server::new(),
        };
        linked.shell(&format!("{script} && chown -hR $(stat -c %u:%g .) ."));
        Some(linked)
    }

    /// Whether the server removes a link to a folder that holds something, as Samba 4.22 does.
    fn removes_links(&self) -> bool {
        self.shell("mkdir full && touch full/f && ln -s full probe && chown -hR $(stat -c %u:%g .) full probe");
        self.delete("probe").is_ok()
    }

    /// Those that lead nowhere are not listed.
    fn must_remove(&self, link: (&str, &str)) -> bool {
        link.0 != "t/broken" && self.removes_links()
    }

    fn listed(&self, path: &str) -> Vec<String> {
        let listing = self.server.backend.list(&self.server.at(path)).unwrap();
        let names = listing.iter().map(|entry| entry.name().to_str().unwrap());
        names.map(str::to_owned).collect()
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
        let must_work = linked.must_remove(link);
        let deleted = linked.delete("t");

        linked.assert_targets_kept(link.0);
        let left = linked.entries("t*");
        match deleted {
            Ok(()) => assert_eq!(left, "", "{link:?}"),
            Err(err) => {
                let err = err.to_string();
                println!("{link:?}: {err}");
                assert!(!must_work, "{link:?}: {err}");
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
    if link.0 == "t/broken" {
        return; // It is not listed.
    }
    let must_work = linked.must_remove(link);
    let mut expected = linked.entries("t*");

    let result = run();

    linked.assert_targets_kept(link.0);
    match result {
        Ok(()) => expected = expected.replace(&format!("./{}\n", link.0), ""),
        Err(err) => {
            let err = err.to_string();
            println!("{link:?} chosen: {err}");
            assert!(!must_work, "{link:?}: {err}");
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

        let must_work = linked.must_remove(link);
        let moved = linked.move_to_dest("t");

        linked.assert_targets_kept(link.0);
        match moved {
            Ok(_) => assert_eq!(linked.entries("t*"), "", "{link:?}"),
            Err(err) => {
                let err = err.to_string();
                println!("{link:?} in a moved folder: {err}");
                assert!(!must_work, "{link:?}: {err}");
                assert!(err.contains(&format!("{}/t", linked.server.dir)), "{err}");
            }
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
}

/// What the link leads to holds links too, whose real paths end like its own.
#[test]
fn smb_a_link_to_a_folder_of_links_is_told_from_it() {
    let script = "mkdir -p shared/current/app/a d/v2 dest && printf a > shared/current/app/a/f && \
         for l in la lb lc; do ln -s ../../shared/current/app d/v2/$l; done && \
         printf data > d/v2/data.txt && ln -s v2 d/current && \
         ln -s d/current twice";
    let check = |run: &str| {
        let Some(linked) = Linked::with_script(script) else {
            return;
        };
        let must_work = linked.removes_links();
        let shared = linked.entries("shared*");
        let v2 = linked.entries("d/v2*");

        let (action, path) = run.split_once(' ').unwrap();
        let done = match action {
            "move" => linked.move_to_dest(path).map(drop),
            _ => linked.delete(path),
        };

        println!("{run}: {done:?}");
        assert_eq!(linked.entries("shared*"), shared, "{run}");
        if matches!(path, "d/current" | "twice") {
            assert_eq!(linked.entries("d/v2*"), v2, "{run}");
        }
        match done {
            Ok(()) => assert_eq!(linked.entries(path), "", "{run}"),
            Err(err) => {
                assert!(!must_work, "{run}: {err}");
                let path = linked.server.at(path).path().display().to_string();
                assert!(err.to_string().contains(&path), "{err}");
            }
        }
    };
    std::thread::scope(|scope| {
        for run in [
            "move d/current",
            "move twice",
            "delete d/current",
            "delete twice",
            "delete d/v2",
            "delete d",
        ] {
            scope.spawn(move || check(run));
        }
    });
}

/// Someone replaces `t/sub` once the first of the files next to it is gone.
#[test]
fn smb_a_folder_replaced_with_a_link_meanwhile_is_not_followed() {
    let script = "mkdir -p t/sub keep dest && touch t/1 t/2 t/3 t/4 t/5 && \
                  printf old > t/sub/f && printf k > keep/f";
    for moves in [false, true] {
        let Some(linked) = Linked::with_script(script) else {
            return;
        };

        let done = std::thread::scope(|scope| {
            scope.spawn(|| {
                linked.shell(
                    "while [ -e t/1 ] && [ -e t/2 ] && [ -e t/3 ] && [ -e t/4 ] && [ -e t/5 ]; \
                     do :; done; mv t/sub gone && ln -s ../keep t/sub",
                )
            });
            match moves {
                true => linked.move_to_dest("t").map(drop),
                false => linked.delete("t"),
            }
        });

        println!("{moves}: {done:?}");
        assert_eq!(linked.entries("keep*"), "./keep\n./keep/f\n", "{done:?}");
        assert_eq!(linked.entries("gone*"), "./gone\n./gone/f\n", "{done:?}");
        let err = done.unwrap_err().to_string();
        let path = format!("{}/t/sub", linked.server.dir);
        assert!(err.contains(&path), "{err}");
    }
}

/// Someone acts on `t/sub` once the first of the files next to it is gone.
#[test]
fn smb_what_others_delete_or_add_meanwhile_is_passed_over_or_kept() {
    let script = "mkdir -p t/sub/deep && touch t/1 t/2 t/3 t/4 t/5 t/sub/f t/sub/g";
    for act in [
        "rm t/sub/f",
        "rm -r t/sub/deep",
        "rm -r t/sub",
        "touch t/sub/new",
    ] {
        let Some(linked) = Linked::with_script(script) else {
            return;
        };

        let deleted = std::thread::scope(|scope| {
            scope.spawn(|| {
                linked.shell(&format!(
                    "while [ -e t/1 ] && [ -e t/2 ] && [ -e t/3 ] && [ -e t/4 ] && [ -e t/5 ]; \
                     do :; done; {act}"
                ))
            });
            linked.delete("t")
        });

        println!("{act}: {deleted:?}");
        if act == "touch t/sub/new" {
            assert_eq!(linked.entries("t*"), "./t\n./t/sub\n./t/sub/new\n");
            let err = deleted.unwrap_err().to_string();
            let path = format!("{}/t/sub was not deleted", linked.server.dir);
            assert!(err.contains(&path) && err.contains("a new entry"), "{err}");
        } else {
            deleted.unwrap();
            assert_eq!(linked.entries("t*"), "", "{act}");
        }
    }
}

/// With `hide unreadable`, the link is all there is to see.
#[test]
fn smb_a_link_to_what_is_not_listed_is_not_followed() {
    for target in ["report", "'a:b'", "dot."] {
        for link in ["l", "'c:d'"] {
            let script = format!(
                "mkdir -p t && printf 1 > t/{target} && ln -s {target} t/{link} && chmod 000 t/{target}"
            );
            let Some(linked) = Linked::with_script(&script) else {
                return;
            };
            let listed = linked.listed("t");
            let name = listed.iter().find(|name| name.starts_with(['l', 'C', 'c']));

            let deleted = linked.delete(&format!("t/{}", name.unwrap()));

            println!("{link} -> {target}: {deleted:?}");
            let left = linked.entries("t/*");
            let has = |name: &str| left.contains(&format!("./t/{}\n", name.trim_matches('\'')));
            assert!(has(target), "{link} -> {target}: {deleted:?}");
            assert_eq!(
                has(link),
                deleted.is_err(),
                "{link} -> {target}: {deleted:?}"
            );
        }
    }
}

/// Samba lists these under another name.
#[test]
fn smb_entries_with_names_that_windows_cannot_hold_are_deleted() {
    const NAMES: [&str; 9] = [
        "Notes: 2024",
        "what?",
        "dot.",
        "space ",
        "aux",
        "é: .txt",
        "Poșta S.R.L.",
        "Φάκελος Α.Ε.",
        "საბუთი ა.",
    ];
    let mut script = String::from("mkdir t dest");
    for name in NAMES {
        script += &format!(" && mkdir -p 't/{name}/{name}' && printf 1 | tee 't/{name}/plain.txt' > 't/{name}/{name}/{name}'");
    }
    let Some(linked) = Linked::with_script(&script) else {
        return;
    };
    for name in linked.listed("t") {
        linked.delete(&format!("t/{name}/plain.txt")).unwrap();
    }
    assert!(!linked.entries("t*").contains("plain.txt"));
    // Samba does not let a copy have this one.
    let listed = linked.listed("t");
    let what = listed
        .iter()
        .find(|name| name.starts_with(['W', 'w']))
        .unwrap();
    linked.delete(&format!("t/{what}")).unwrap();
    assert_eq!(linked.listed("t").len(), NAMES.len() - 1);

    linked.move_to_dest("t").unwrap();
    assert_eq!(linked.entries("t*"), "");
    linked.delete("dest").unwrap();
    assert_eq!(linked.entries("dest*"), "");
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("kwati_smb_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn location(&self) -> Location {
        Location::Local(self.0.clone())
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Only a local file system that tells the two names apart has both.
#[cfg(target_os = "linux")]
#[test]
fn smb_names_that_differ_only_in_case_all_arrive() {
    let s = Server::new();
    s.backend.create_dir(&s.at("docs")).unwrap();
    s.put("docs/a.txt", b"old");
    let local = TempDir::new("case");
    for folder in ["docs", "docs/Sub", "docs/sub"] {
        fs::create_dir(local.0.join(folder)).unwrap();
    }
    let files = ["docs/A.txt", "docs/Sub/f", "docs/a.txt", "docs/sub/f"];
    for file in files {
        fs::write(local.0.join(file), file).unwrap();
    }

    move_between(
        &LocalBackend::default(),
        &local.location().join("docs".as_ref()),
        &s.backend,
        &remote(&s.dir),
        &CopyOptions::new(ConflictPolicy::Replace, Default::default()),
        &mut |_| {},
    )
    .unwrap();

    let arrived = [
        "docs/a.txt",
        "docs/a (1).txt",
        "docs/sub/f",
        "docs/sub/f (1)",
    ];
    let mut contents = arrived.map(|name| String::from_utf8(s.get(name)).unwrap());
    contents.sort();
    assert_eq!(contents, files);
    assert!(!local.0.join("docs").exists());
}

/// The server lists the name of what is replaced, in either letter case.
#[cfg(target_os = "linux")]
#[test]
fn smb_what_took_the_place_of_another_kind_is_not_replaced_by_its_second_name() {
    let cases: [(&[&str], &[&str]); 3] = [
        (&["a/old"], &["A", "a"]),
        (&["A"], &["a/f", "a/g", "A"]),
        (&["a"], &["A/f", "a/f"]),
    ];
    for (old, new) in cases {
        let s = Server::new();
        let local = TempDir::new("kinds");
        s.backend.create_dir(&s.at("t")).unwrap();
        for file in old {
            if let Some((folder, _)) = file.split_once('/') {
                s.backend.create_dir(&s.at(&format!("t/{folder}"))).unwrap();
            }
            s.put(&format!("t/{file}"), b"old");
        }
        for file in new {
            let path = local.0.join("t").join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, file).unwrap();
        }

        move_between(
            &LocalBackend::default(),
            &local.location().join("t".as_ref()),
            &s.backend,
            &remote(&s.dir),
            &CopyOptions::new(ConflictPolicy::Replace, Default::default()),
            &mut |_| {},
        )
        .unwrap();

        // Where they are depends on the order in which the local folder is read.
        let back = TempDir::new("kinds_back");
        copy_between(
            &s.backend,
            &s.at("t"),
            &LocalBackend::default(),
            &back.location(),
            &CopyOptions::new(ConflictPolicy::Skip, Default::default()),
            &mut |_| {},
        )
        .unwrap();
        let mut arrived = contents_of(&back.0);
        arrived.sort();
        let mut expected: Vec<_> = new.iter().map(|name| name.to_string()).collect();
        expected.sort();
        assert_eq!(arrived, expected, "{old:?}");
    }
}

/// The contents of all files in `dir` and the folders in it.
#[cfg(target_os = "linux")]
fn contents_of(dir: &Path) -> Vec<String> {
    let entries = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path());
    let inside = entries.map(|path| match path.is_dir() {
        true => contents_of(&path),
        false => vec![fs::read_to_string(path).unwrap()],
    });
    inside.flatten().collect()
}

/// Samba lists both under one other name.
#[test]
fn smb_a_folder_with_two_names_that_windows_cannot_hold_is_kept() {
    let script =
        "mkdir -p t/sub dest && printf 1 > 't/sub/Notes: a' && printf 2 > 't/sub/notes: a'";
    let Some(linked) = Linked::with_script(script) else {
        return;
    };
    let before = linked.entries("t*");

    linked.move_to_dest("t").unwrap_err();

    assert_eq!(linked.entries("t*"), before);
    assert_eq!(linked.entries("dest*"), "./dest\n");
}

/// The server itself refuses it, or is asked first where the protocol has no such request.
#[test]
fn smb_a_name_in_use_is_neither_written_nor_renamed_onto() {
    let s = Server::new();
    s.put("a", b"mine");
    s.put("b", b"theirs");
    s.backend.create_dir(&s.at("d")).unwrap();
    let is_taken = |result| matches!(result, Err(BackendError::Io(err)) if err.kind() == std::io::ErrorKind::AlreadyExists);

    assert!(is_taken(s.backend.create_write(&s.at("b")).map(drop)));
    assert!(is_taken(s.backend.rename_new(&s.at("a"), &s.at("b"))));
    assert!(is_taken(s.backend.rename_new(&s.at("a"), &s.at("d"))));
    assert_eq!((s.get("a"), s.get("b")), (b"mine".into(), b"theirs".into()));

    s.backend.rename_new(&s.at("a"), &s.at("c")).unwrap();
    let mut file = s.backend.create_write(&s.at("a")).unwrap();
    file.write_all(b"new").unwrap();
    file.flush().unwrap();
    drop(file);
    assert_eq!((s.get("a"), s.get("c")), (b"new".into(), b"mine".into()));
}

#[test]
fn smb_a_file_that_changed_during_a_move_stays() {
    let s = Server::new();
    let local = TempDir::new("changed");
    s.backend.create_dir(&s.at("t")).unwrap();
    s.put("t/a", b"one");
    s.put("t/b", b"two");

    let moved = move_between(
        &s.backend,
        &s.at("t"),
        &LocalBackend::default(),
        &Location::Local(local.0.clone()),
        &CopyOptions::new(ConflictPolicy::Skip, Default::default()),
        &mut |progress| {
            if progress.bytes_done == 6 {
                let mut file = s.backend.open_write(&s.at("t/a")).unwrap();
                file.write_all(b"changed").unwrap();
                file.flush().unwrap();
            }
        },
    );

    let err = moved.unwrap_err().to_string();
    assert!(err.contains("t/a changed during the move"), "{err}");
    assert_eq!(s.get("t/a"), b"changed");
    assert!(s.backend.stat(&s.at("t/b")).is_err());
    for (name, content) in [("t/a", b"one"), ("t/b", b"two")] {
        assert_eq!(fs::read(local.0.join(name)).unwrap(), content);
    }
}

#[test]
fn smb_a_moved_link_to_a_file_that_moves_with_it_goes_too() {
    let script = "mkdir -p t/a t/b dest && printf f > t/a/f && ln -s ../a/f t/b/link";
    let Some(linked) = Linked::with_script(script) else {
        return;
    };
    if !linked.removes_links() {
        return;
    }

    linked.move_to_dest("t").unwrap();

    assert_eq!(linked.entries("t*"), "");
    assert_eq!(linked.server.get("dest/t/b/link"), b"f");
}

/// A backslash is a letter like any other in a name of this system, and parts a path of the server.
#[cfg(unix)]
#[test]
fn smb_a_name_with_backslashes_stays_in_the_chosen_folder() {
    let s = Server::new();
    for folder in ["keep", "dest"] {
        s.backend.create_dir(&s.at(folder)).unwrap();
    }
    s.put("keep/f", b"kept");
    let folder = ["..\\..\\keep", "..\\..\\keep/f"];
    for entries in [&folder[..], &["..\\..\\keep\\f"], &["a\\b"]] {
        for policy in [ConflictPolicy::Replace, ConflictPolicy::KeepBoth] {
            let local = TempDir::new("backslash");
            let t = local.0.join("t");
            fs::create_dir(&t).unwrap();
            let (file, folders) = entries.split_last().unwrap();
            for folder in folders {
                fs::create_dir(t.join(folder)).unwrap();
            }
            fs::write(t.join(file), "mine").unwrap();

            let moved = move_between(
                &LocalBackend::default(),
                &Location::Local(t.clone()),
                &s.backend,
                &s.at("dest"),
                &CopyOptions::new(policy, Default::default()),
                &mut |_| {},
            );

            assert_eq!(s.get("keep/f"), b"kept", "{entries:?}");
            assert_eq!(s.backend.list(&s.at("keep")).unwrap().len(), 1);
            let err = moved.unwrap_err().to_string();
            assert!(err.contains(&format!("{:?}", entries[0])), "{err}");
            assert_eq!(fs::read(t.join(file)).unwrap(), b"mine");
        }
    }
    let names = [
        s.at("dest").join("..\\keep\\f".as_ref()),
        s.at("dest/../keep/f"),
    ];
    for name in names {
        let confirmed = Confirmed::user_confirmed();
        s.backend.delete_permanently(&name, confirmed).unwrap_err();
        s.backend.rename(&s.at("keep/f"), &name).unwrap_err();
        s.backend.create_dir(&name).unwrap_err();
    }
    assert_eq!(s.get("keep/f"), b"kept");
}
