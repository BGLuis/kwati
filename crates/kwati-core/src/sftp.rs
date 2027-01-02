use std::collections::HashMap;
use std::ffi::OsString;
use std::fmt;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use russh::client::{self, Handle};
use russh::keys::{self, HashAlg, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate};
use russh_sftp::client::error::Error as SftpError;
use russh_sftp::client::fs::{File, ReadDir};
use russh_sftp::client::{RawSftpSession, SftpSession};
use russh_sftp::extensions::HardlinkExtension;
use russh_sftp::protocol::{FileAttributes, FileType, OpenFlags, Packet, StatusCode, Version};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::runtime::{Builder, Runtime};
use tokio::task::JoinSet;

use crate::chunking::split_range;
use crate::same_dir::{link_kept, link_unknown, FILES_PER_CHECK};
use crate::{
    already_exists, check_written, is_changed, is_plain_name, is_single_name, not_plain,
    AuthMethod, AuthenticationFailed, Backend, BackendError, Confirmed, ConnectionProfile, Entry,
    EntryKind, EntryMeta, EntryVersion, Listing, Location, Protocol, RangeSource, ReadSeek,
    Secrets,
};

const SFTP_MAX_READ_CHUNK: u32 = 256 * 1024 - 4096;
const SFTP_WINDOW_CHUNKS: usize = 16;
const SFTP_CHUNK_RETRY_ATTEMPTS: usize = 2;
const SFTP_STALL_TIMEOUT: Duration = Duration::from_millis(3500);

/// The server presented a host key that is not in [`KnownHosts`]; nothing was sent to it.
///
/// Carried inside an [`io::Error`] of kind [`io::ErrorKind::PermissionDenied`]; detect it with
/// [`BackendError::host_key_unknown`]. The interface shows `fingerprint` to the user and, only if
/// they agree, passes this value to [`KnownHosts::trust`], which stores the very key that was
/// presented, so the decision cannot be applied to a different key.
#[derive(Debug, Clone)]
pub struct HostKeyUnknown {
    pub host: String,
    pub port: u16,
    /// `SHA256:` followed by the base64 digest, as OpenSSH prints it.
    pub fingerprint: String,
    key: PublicKey,
}

impl fmt::Display for HostKeyUnknown {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "unknown host key for {}:{} ({})",
            self.host, self.port, self.fingerprint
        )
    }
}

impl std::error::Error for HostKeyUnknown {}

/// The server presented a host key that differs from the stored one; nothing was sent to it.
///
/// Carried like [`HostKeyUnknown`]; detect it with [`BackendError::host_key_changed`]. There is
/// no way to accept it from here: the user must remove the old key from the known-hosts file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostKeyChanged {
    pub host: String,
    pub port: u16,
    /// The fingerprint of the key the server presented now.
    pub fingerprint: String,
    /// The fingerprints recorded for this host and port, so the user can compare them.
    pub stored: Vec<String>,
}

impl fmt::Display for HostKeyChanged {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "host key of {}:{} changed (now {}); the connection was refused",
            self.host, self.port, self.fingerprint
        )
    }
}

impl std::error::Error for HostKeyChanged {}

impl BackendError {
    /// The unknown host key behind this error, if that is why the connection was refused.
    pub fn host_key_unknown(&self) -> Option<&HostKeyUnknown> {
        self.inner_error()
    }

    /// The changed host key behind this error, if that is why the connection was refused.
    pub fn host_key_changed(&self) -> Option<&HostKeyChanged> {
        self.inner_error()
    }

    fn inner_error<E: std::error::Error + 'static>(&self) -> Option<&E> {
        match self {
            BackendError::Io(err) => err.get_ref()?.downcast_ref(),
            BackendError::Unsupported => None,
        }
    }
}

/// `<config dir>/kwati/known_hosts`, beside the settings file, or `None` when the platform has no
/// config dir.
pub fn known_hosts_path() -> Option<PathBuf> {
    dirs::config_dir().map(|dir| dir.join("kwati").join("known_hosts"))
}

/// The host keys the user trusts, kept in an OpenSSH-format `known_hosts` file of its own (never
/// `~/.ssh/known_hosts`).
#[derive(Debug, Clone)]
pub struct KnownHosts {
    path: PathBuf,
}

enum Verdict {
    Trusted,
    Unknown,
    Changed,
}

impl KnownHosts {
    /// Uses the file at `path`, typically [`known_hosts_path`]. A missing file trusts nothing.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Stores the key of `unknown` for its host and port. Call it only after the user, shown
    /// [`HostKeyUnknown::fingerprint`], agreed.
    pub fn trust(&self, unknown: &HostKeyUnknown) -> io::Result<()> {
        keys::known_hosts::learn_known_hosts_path(
            &unknown.host,
            unknown.port,
            &unknown.key,
            &self.path,
        )
        .map_err(keys_error)
    }

    /// The `SHA256:` fingerprints of the keys recorded for `host` and `port`.
    pub fn stored_fingerprints(&self, host: &str, port: u16) -> io::Result<Vec<String>> {
        let keys =
            keys::known_hosts::known_host_keys_path(host, port, &self.path).map_err(keys_error)?;
        Ok(keys
            .into_iter()
            .map(|(_, key)| key.fingerprint(HashAlg::Sha256).to_string())
            .collect())
    }

    fn check(&self, host: &str, port: u16, key: &PublicKey) -> io::Result<Verdict> {
        match keys::check_known_hosts_path(host, port, key, &self.path) {
            Ok(true) => Ok(Verdict::Trusted),
            Ok(false) => Ok(Verdict::Unknown),
            Err(keys::Error::KeyChanged { .. }) => Ok(Verdict::Changed),
            Err(err) => Err(keys_error(err)),
        }
    }
}

fn keys_error(err: keys::Error) -> io::Error {
    match err {
        keys::Error::IO(err) => err,
        err => io::Error::new(io::ErrorKind::InvalidData, err),
    }
}

/// Decides on the server key during the handshake, before anything is authenticated. The reason
/// for a refusal is left in `refusal`, because russh reports a rejected key only as a generic
/// error.
struct HostKeyHandler {
    host: String,
    port: u16,
    known_hosts: KnownHosts,
    refusal: Arc<Mutex<Option<io::Error>>>,
}

impl client::Handler for HostKeyHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        match self.verdict(key) {
            Ok(()) => Ok(true),
            Err(refusal) => {
                *self.refusal.lock().unwrap() = Some(refusal);
                Ok(false)
            }
        }
    }
}

impl HostKeyHandler {
    fn verdict(&self, key: &PublicKeyOrCertificate) -> io::Result<()> {
        let PublicKeyOrCertificate::PublicKey { key, .. } = key else {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "host certificates are not supported",
            ));
        };
        let fingerprint = key.fingerprint(HashAlg::Sha256).to_string();
        let (host, port) = (self.host.clone(), self.port);
        match self.known_hosts.check(&host, port, key)? {
            Verdict::Trusted => Ok(()),
            Verdict::Unknown => Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                HostKeyUnknown {
                    host,
                    port,
                    fingerprint,
                    key: key.clone(),
                },
            )),
            Verdict::Changed => Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                HostKeyChanged {
                    stored: self.known_hosts.stored_fingerprints(&host, port)?,
                    host,
                    port,
                    fingerprint,
                },
            )),
        }
    }
}

/// Maps SFTP failures to the [`io::ErrorKind`]s the rest of the crate reasons about, so a lost
/// connection is seen by [`is_dropped_connection`](crate::is_dropped_connection).
fn sftp_error(err: SftpError) -> io::Error {
    use io::ErrorKind::*;
    match err {
        SftpError::Status(status) => {
            let kind = match status.status_code {
                StatusCode::NoSuchFile => NotFound,
                StatusCode::PermissionDenied => PermissionDenied,
                StatusCode::NoConnection | StatusCode::ConnectionLost => ConnectionAborted,
                StatusCode::OpUnsupported => Unsupported,
                _ => Other,
            };
            io::Error::new(
                kind,
                format!("{}: {}", status.status_code, status.error_message),
            )
        }
        SftpError::Timeout => io::Error::new(TimedOut, "the server did not answer in time"),
        SftpError::IO(message) => io::Error::new(BrokenPipe, message),
        err => io::Error::other(err),
    }
}

fn ssh_error(err: russh::Error) -> io::Error {
    use io::ErrorKind::*;
    match err {
        russh::Error::IO(err) => err,
        russh::Error::Disconnect => io::Error::new(ConnectionAborted, err),
        russh::Error::HUP | russh::Error::SendError => io::Error::new(ConnectionReset, err),
        russh::Error::ConnectionTimeout
        | russh::Error::KeepaliveTimeout
        | russh::Error::InactivityTimeout
        | russh::Error::Elapsed(_) => io::Error::new(TimedOut, err),
        err => io::Error::other(err),
    }
}

fn remote_path<'a>(profile_id: &str, location: &'a Location) -> Result<&'a Path, BackendError> {
    match location {
        Location::Remote {
            profile_id: id,
            path,
        } if id == profile_id => Ok(path),
        _ => Err(BackendError::Unsupported),
    }
}

/// The path as it goes on the wire: SFTP paths are UTF-8 with `/` separators.
fn wire_path(path: &Path) -> io::Result<String> {
    let text = path.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "remote paths must be valid UTF-8",
        )
    })?;
    Ok(if cfg!(windows) {
        text.replace('\\', "/")
    } else {
        text.to_owned()
    })
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.to_owned())
}

/// What `connect` needs from the profile, checked before any network traffic.
fn check_profile(profile: &ConnectionProfile) -> io::Result<()> {
    if profile.protocol != Protocol::Sftp {
        return Err(invalid("the profile is not an SFTP profile"));
    }
    if profile.auth == AuthMethod::PrivateKey && profile.private_key_path.is_none() {
        return Err(invalid(
            "the profile uses a private key but names no key file",
        ));
    }
    Ok(())
}

/// An SFTP server, browsed and changed through the [`Backend`] trait.
///
/// The SSH library is asynchronous, but `Backend` is synchronous and must never run on the
/// interface's executor. So the connection lives on a private single-thread Tokio runtime owned
/// by this backend, and every call blocks the calling thread until that runtime answers. Call it
/// from a worker thread, never from inside an async task.
///
/// There is no trash on an SFTP server: [`Backend::trash`] keeps its unavailable default.
pub struct SftpBackend {
    profile_id: String,
    sftp: SftpSession,
    raw: OnceLock<Option<(RawSftpSession, Version)>>,
    _session: Handle<HostKeyHandler>,
    rt: Arc<Runtime>,
}

impl SftpBackend {
    /// Connects and authenticates as `profile` says.
    ///
    /// Password auth reads the password from `secrets` under the profile id, and a missing one is
    /// an error. Key auth loads the file named by the profile and, when `secrets` holds a value
    /// for the profile id, uses it as the key's passphrase.
    ///
    /// The server's host key is checked against `known_hosts` before authenticating, so no
    /// credential is sent to an unverified server. A key that is not stored fails with
    /// [`BackendError::host_key_unknown`], one that differs from the stored key with
    /// [`BackendError::host_key_changed`].
    pub fn connect(
        profile: &ConnectionProfile,
        secrets: &dyn Secrets,
        known_hosts: &KnownHosts,
    ) -> Result<Self, BackendError> {
        check_profile(profile)?;
        let credential = Credential::load(profile, secrets)?;
        let rt = Arc::new(
            Builder::new_multi_thread()
                .worker_threads(1)
                .thread_name("kwati-sftp")
                .enable_all()
                .build()?,
        );
        let refusal = Arc::new(Mutex::new(None));
        let handler = HostKeyHandler {
            host: profile.host.clone(),
            port: profile.port,
            known_hosts: known_hosts.clone(),
            refusal: refusal.clone(),
        };
        let opened = rt.block_on(open(profile, credential, handler));
        let (session, sftp) = match opened {
            Ok(opened) => opened,
            Err(err) => {
                let refused = refusal.lock().unwrap().take();
                return Err(refused.unwrap_or(err).into());
            }
        };
        Ok(Self {
            profile_id: profile.id.clone(),
            sftp,
            raw: OnceLock::new(),
            _session: session,
            rt,
        })
    }

    fn path(&self, location: &Location) -> Result<String, BackendError> {
        Ok(wire_path(remote_path(&self.profile_id, location)?)?)
    }

    fn block<T>(
        &self,
        op: impl std::future::Future<Output = Result<T, SftpError>>,
    ) -> Result<T, BackendError> {
        Ok(self.rt.block_on(op).map_err(sftp_error)?)
    }

    /// Deletes a folder found in another one. `parent` is the real path of that one, when the server
    /// told it. Someone may put a link in the place of any folder on the way, and everything goes by
    /// path.
    fn delete_tree(&self, path: &str, parent: Option<&str>) -> Result<(), BackendError> {
        let entries = self.block(self.sftp.read_dir(path))?;
        let real = self.real_folder(path)?;
        if let Some(parent) = parent {
            // The server may write the last name in another way than it lists it.
            let holder = real.as_deref().and_then(|real| real.rsplit_once('/'));
            let (holder, _) = holder.ok_or_else(|| link_unknown(Path::new(path)))?;
            if holder != parent.trim_end_matches('/') {
                return Err(replaced(path));
            }
        }
        self.delete_listed(path, entries, real)
    }

    /// Deletes `entries`, and then the folder `path` that held them while its real path was `real`.
    fn delete_listed(
        &self,
        path: &str,
        entries: ReadDir,
        real: Option<String>,
    ) -> Result<(), BackendError> {
        let entries: Vec<_> = entries.collect();
        let names = entries.iter().map(|entry| entry.file_name());
        if let Some(name) = names.into_iter().find(|name| !is_single_name(name)) {
            return Err(not_plain(&name).into());
        }
        for (n, entry) in entries.iter().enumerate() {
            let is_dir = entry.file_type() == FileType::Dir;
            // Without resolved real paths, a folder of this name would pass where a link leads.
            let is_due = n > 0 && n % FILES_PER_CHECK == 0 || is_dir;
            if is_due && self.real_folder(path)? != real {
                return Err(replaced(path));
            }
            let name = entry.file_name();
            let child = format!("{}/{name}", path.trim_end_matches('/'));
            if is_dir {
                self.delete_tree(&child, real.as_deref())?;
            } else {
                self.block(self.sftp.remove_file(child))?;
            }
        }
        self.block(self.sftp.remove_dir(path))
    }

    /// The real path of the folder `path`, if the server tells it. Fails when there is a link now,
    /// which the path alone would not show on a server that does not follow it.
    fn real_folder(&self, path: &str) -> Result<Option<String>, BackendError> {
        if self.exists(path)? != Some(FileType::Dir) {
            return Err(replaced(path));
        }
        self.real_path(path)
    }

    fn real_path(&self, path: &str) -> Result<Option<String>, BackendError> {
        match self.block(self.sftp.canonicalize(path)) {
            Ok(real) => Ok(Some(real).filter(|real| real.starts_with('/'))),
            // The server does not tell it.
            Err(BackendError::Io(err))
                if matches!(
                    err.kind(),
                    io::ErrorKind::Unsupported | io::ErrorKind::PermissionDenied
                ) =>
            {
                Ok(None)
            }
            Err(err) => Err(err),
        }
    }

    /// Whether a request by path answers for a link itself. ProFTPD follows it, and only its listings
    /// are right. `lsetstat@openssh.com` has no use but to tell the two apart, so a server that
    /// offers it does so.
    fn lstat_tells_links(&self) -> bool {
        self.with_extension("lsetstat@openssh.com").is_some()
    }

    /// A session for what the methods of [`SftpSession`] do not reach, when the server offers the
    /// extension `name`.
    fn with_extension(&self, name: &str) -> Option<&RawSftpSession> {
        let opened = self
            .raw
            .get_or_init(|| self.rt.block_on(self.raw_session()).ok());
        let (raw, version) = opened.as_ref()?;
        version.extensions.contains_key(name).then_some(raw)
    }

    /// Renames onto what has the name `to` in one step. `None` when the server cannot.
    fn rename_over(&self, from: &str, to: &str) -> Option<Result<(), BackendError>> {
        const POSIX_RENAME: &str = "posix-rename@openssh.com";
        let raw = self.with_extension(POSIX_RENAME)?;
        // It takes two paths as well.
        let paths = HardlinkExtension {
            oldpath: from.to_owned(),
            newpath: to.to_owned(),
        };
        Some(self.block(async {
            match raw.extended(POSIX_RENAME, paths.try_into()?).await? {
                Packet::Status(status) if status.status_code == StatusCode::Ok => Ok(()),
                Packet::Status(status) => Err(SftpError::Status(status)),
                _ => Err(SftpError::UnexpectedPacket),
            }
        }))
    }

    /// Version 3 of the protocol has no status for a name that is taken.
    fn or_taken<T>(&self, done: Result<T, BackendError>, path: &str) -> Result<T, BackendError> {
        match done {
            Err(BackendError::Io(err))
                if err.kind() == io::ErrorKind::Other && self.exists(path)?.is_some() =>
            {
                Err(already_exists().into())
            }
            done => done,
        }
    }

    async fn raw_session(&self) -> io::Result<(RawSftpSession, Version)> {
        let channel = self
            ._session
            .channel_open_session()
            .await
            .map_err(ssh_error)?;
        channel
            .request_subsystem(true, "sftp")
            .await
            .map_err(ssh_error)?;
        let raw = RawSftpSession::new(channel.into_stream());
        let version = raw.init().await.map_err(sftp_error)?;
        Ok((raw, version))
    }

    fn exists(&self, path: &str) -> Result<Option<FileType>, BackendError> {
        match self.block(self.sftp.symlink_metadata(path)) {
            Ok(meta) => Ok(Some(meta.file_type())),
            Err(BackendError::Io(err)) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }
}

fn replaced(path: &str) -> BackendError {
    let message = format!("{path} was replaced meanwhile, so what is there was kept");
    io::Error::other(message).into()
}

enum Credential {
    Password(String),
    Key(Arc<keys::PrivateKey>),
}

impl Credential {
    fn load(profile: &ConnectionProfile, secrets: &dyn Secrets) -> io::Result<Self> {
        let secret = secrets.get(&profile.id)?;
        match (profile.auth, &profile.private_key_path) {
            (AuthMethod::Password, _) => secret
                .map(Self::Password)
                .ok_or_else(|| invalid("no password is saved for the profile")),
            (AuthMethod::PrivateKey, Some(path)) => keys::load_secret_key(path, secret.as_deref())
                .map(|key| Self::Key(Arc::new(key)))
                .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err)),
            (AuthMethod::PrivateKey, None) => unreachable!("check_profile rejects it"),
        }
    }
}

async fn open(
    profile: &ConnectionProfile,
    credential: Credential,
    handler: HostKeyHandler,
) -> io::Result<(Handle<HostKeyHandler>, SftpSession)> {
    let config = Arc::new(client::Config {
        nodelay: true,
        keepalive_interval: Some(Duration::from_secs(15)),
        keepalive_max: 3,
        ..Default::default()
    });
    let mut session = client::connect(config, (profile.host.as_str(), profile.port), handler)
        .await
        .map_err(ssh_error)?;
    let auth = match credential {
        Credential::Password(password) => session
            .authenticate_password(&profile.user, password)
            .await
            .map_err(ssh_error)?,
        Credential::Key(key) => {
            let hash = session
                .best_supported_rsa_hash()
                .await
                .map_err(ssh_error)?
                .flatten();
            session
                .authenticate_publickey(&profile.user, PrivateKeyWithHashAlg::new(key, hash))
                .await
                .map_err(ssh_error)?
        }
    };
    if !auth.success() {
        return Err(AuthenticationFailed::error(profile));
    }
    let channel = session.channel_open_session().await.map_err(ssh_error)?;
    channel
        .request_subsystem(true, "sftp")
        .await
        .map_err(ssh_error)?;
    let sftp = SftpSession::new(channel.into_stream())
        .await
        .map_err(sftp_error)?;
    Ok((session, sftp))
}

impl Backend for SftpBackend {
    fn list(&self, location: &Location) -> Result<Listing, BackendError> {
        let dir = self.path(location)?;
        let mut entries = Vec::new();
        let mut left_out = None;
        for item in self.block(self.sftp.read_dir(dir.as_str()))? {
            let name = item.file_name();
            if !is_single_name(&name) || !is_plain_name(&name) {
                left_out = Some(name);
                continue;
            }
            let path = location.path().join(&name);
            let is_dir = match item.file_type() {
                FileType::Dir => true,
                FileType::Symlink => self
                    .rt
                    .block_on(self.sftp.metadata(item.path()))
                    .is_ok_and(|meta| meta.file_type() == FileType::Dir),
                _ => false,
            };
            entries.push(Entry::new(name.into(), path, is_dir));
        }
        Ok(Listing {
            left_out,
            ..Listing::new(entries)
        })
    }

    fn stat(&self, location: &Location) -> Result<EntryMeta, BackendError> {
        self.version(location).map(|version| version.meta)
    }

    fn version(&self, location: &Location) -> Result<EntryVersion, BackendError> {
        let meta = self.block(self.sftp.symlink_metadata(self.path(location)?))?;
        let kind = match meta.file_type() {
            FileType::Dir => EntryKind::Dir,
            FileType::File => EntryKind::File,
            _ => EntryKind::Symlink,
        };
        let len = if kind == EntryKind::File {
            meta.len()
        } else {
            0
        };
        Ok(EntryVersion {
            meta: EntryMeta { kind, len },
            modified: meta.modified().ok(),
        })
    }

    fn open_read(&self, location: &Location) -> Result<Box<dyn Read + Send>, BackendError> {
        let file = self.block(self.sftp.open(self.path(location)?))?;
        Ok(Box::new(BlockingFile::new(&self.rt, file)))
    }

    fn open_read_seek(&self, location: &Location) -> Result<Box<dyn ReadSeek>, BackendError> {
        let file = self.block(self.sftp.open(self.path(location)?))?;
        Ok(Box::new(BlockingFile::new(&self.rt, file)))
    }

    fn open_range_source(&self, location: &Location) -> Result<Box<dyn RangeSource>, BackendError> {
        let path = self.path(location)?;
        let (raw, handle, len) = self.rt.block_on(async {
            let (raw, _) = self.raw_session().await?;
            let handle = raw
                .open(path, OpenFlags::READ, FileAttributes::empty())
                .await
                .map_err(sftp_error)?
                .handle;
            let attrs = raw.fstat(handle.as_str()).await.map_err(sftp_error)?.attrs;
            Ok::<_, io::Error>((raw, handle, attrs.len()))
        })?;
        Ok(Box::new(SftpRangeSource {
            rt: Arc::clone(&self.rt),
            raw: Some(Arc::new(raw)),
            handle: Some(handle),
            len,
        }))
    }

    fn stat_modified(
        &self,
        location: &Location,
    ) -> Result<Option<std::time::SystemTime>, BackendError> {
        self.version(location).map(|version| version.modified)
    }

    fn canonicalize(&self, location: &Location) -> Result<Location, BackendError> {
        let path = self.block(self.sftp.canonicalize(self.path(location)?))?;
        if !path.starts_with('/') {
            return Err(BackendError::Unsupported);
        }
        Ok(Location::Remote {
            profile_id: self.profile_id.clone(),
            path: path.into(),
        })
    }

    fn open_write(&self, location: &Location) -> Result<Box<dyn Write + Send>, BackendError> {
        let file = self.block(self.sftp.create(self.path(location)?))?;
        Ok(Box::new(BlockingFile::new(&self.rt, file)))
    }

    fn create_write(&self, location: &Location) -> Result<Box<dyn Write + Send>, BackendError> {
        let path = self.path(location)?;
        let flags = OpenFlags::CREATE | OpenFlags::EXCLUDE | OpenFlags::WRITE;
        let created = self.block(self.sftp.open_with_flags(path.as_str(), flags));
        let file = self.or_taken(created, &path)?;
        Ok(Box::new(BlockingFile::new(&self.rt, file)))
    }

    /// SFTP version 3 refuses to rename onto an existing name. Where the server has no extension
    /// for it, an existing file or symlink at `to` is removed first. That is not atomic: if the
    /// rename then fails, `to` is already gone.
    fn rename(&self, from: &Location, to: &Location) -> Result<(), BackendError> {
        let (from, to) = (self.path(from)?, self.path(to)?);
        if let Some(renamed) = self.rename_over(&from, &to) {
            return renamed;
        }
        if matches!(self.exists(&to)?, Some(kind) if kind != FileType::Dir) {
            self.block(self.sftp.remove_file(to.as_str()))?;
        }
        self.block(self.sftp.rename(from, to))
    }

    /// Some servers replace `to` in spite of the protocol, so it is looked for first.
    fn rename_new(&self, from: &Location, to: &Location) -> Result<(), BackendError> {
        let (from, to) = (self.path(from)?, self.path(to)?);
        if self.exists(&to)?.is_some() {
            return Err(already_exists().into());
        }
        let renamed = self.block(self.sftp.rename(from, to.as_str()));
        self.or_taken(renamed, &to)
    }

    fn create_dir(&self, location: &Location) -> Result<(), BackendError> {
        let path = self.path(location)?;
        if self.exists(&path)?.is_some() {
            return Err(already_exists().into());
        }
        self.block(self.sftp.create_dir(path))
    }

    fn remove_dir(&self, location: &Location) -> Result<(), BackendError> {
        self.block(self.sftp.remove_dir(self.path(location)?))
    }

    fn remove_links(
        &self,
        folder: &Location,
        names: &[OsString],
    ) -> Result<Vec<OsString>, BackendError> {
        let Some(first) = names.first().filter(|_| !self.lstat_tells_links()) else {
            return Ok(Vec::new());
        };
        let entries = match self.block(self.sftp.read_dir(self.path(folder)?)) {
            Err(BackendError::Io(err)) if err.kind() == io::ErrorKind::PermissionDenied => {
                return Err(link_unknown(folder.join(first).path()).into());
            }
            entries => entries?,
        };
        let kinds: HashMap<_, _> = entries
            .map(|entry| (OsString::from(entry.file_name()), entry.file_type()))
            .collect();
        let mut removed = Vec::new();
        for name in names {
            let link = folder.join(name);
            match kinds.get(name) {
                Some(FileType::Dir | FileType::File) => {}
                Some(FileType::Symlink) => {
                    self.block(self.sftp.remove_file(self.path(&link)?))
                        .map_err(|err| match err {
                            BackendError::Io(err) => link_kept(link.path(), err).into(),
                            err => err,
                        })?;
                    removed.push(name.clone());
                }
                _ => return Err(link_unknown(link.path()).into()),
            }
        }
        Ok(removed)
    }

    fn delete_permanently(
        &self,
        location: &Location,
        _confirmed: Confirmed,
    ) -> Result<(), BackendError> {
        let path = self.path(location)?;
        if self.exists(&path)? != Some(FileType::Dir) {
            return self.block(self.sftp.remove_file(path));
        }
        // Taken before the listing, so that a link put there after it shows as another path.
        let real = self.real_path(&path)?;
        if let (Some(dir), Some(name)) = (location.parent(), location.file_name()) {
            if !self.remove_links(&dir, &[name.to_owned()])?.is_empty() {
                return Ok(());
            }
        }
        let entries = self.block(self.sftp.read_dir(path.as_str()))?;
        if self.real_folder(&path)? != real {
            return Err(replaced(&path));
        }
        self.delete_listed(&path, entries, real)
    }

    fn delete_unchanged(
        &self,
        location: &Location,
        version: &EntryVersion,
        _confirmed: Confirmed,
    ) -> Result<bool, BackendError> {
        if is_changed(self.version(location), version)? {
            return Ok(false);
        }
        self.block(self.sftp.remove_file(self.path(location)?))?;
        Ok(true)
    }
}

/// An open remote file as a blocking `Read` or `Write`.
struct BlockingFile {
    rt: Arc<Runtime>,
    file: Option<File>,
    written: u64,
}

impl BlockingFile {
    fn new(rt: &Arc<Runtime>, file: File) -> Self {
        Self {
            rt: rt.clone(),
            file: Some(file),
            written: 0,
        }
    }

    fn file(&mut self) -> io::Result<&mut File> {
        Ok(self.file.as_mut().ok_or(io::ErrorKind::BrokenPipe)?)
    }
}

impl Read for BlockingFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let rt = self.rt.clone();
        rt.block_on(self.file()?.read(buf))
    }
}

impl Seek for BlockingFile {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let rt = self.rt.clone();
        rt.block_on(self.file()?.seek(pos))
    }
}

impl Write for BlockingFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let rt = self.rt.clone();
        let written = rt.block_on(self.file()?.write(buf))?;
        self.written += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        let Some(mut file) = self.file.take() else {
            return Ok(());
        };
        self.rt.block_on(async {
            file.flush().await?;
            let held = file.metadata().await.ok().and_then(|meta| meta.size);
            file.shutdown().await?;
            check_written(self.written, held)
        })
    }
}

impl Drop for BlockingFile {
    fn drop(&mut self) {
        if let Some(mut file) = self.file.take() {
            let _ = self.rt.block_on(file.shutdown());
        }
    }
}

/// Sliding-window positional SFTP reader using [`RawSftpSession::read`] with `TCP_NODELAY`,
/// short-read filling, per-chunk retry, and stall detection.
struct SftpRangeSource {
    rt: Arc<Runtime>,
    raw: Option<Arc<RawSftpSession>>,
    handle: Option<String>,
    len: u64,
}

async fn read_sftp_chunk_filling(
    raw: &RawSftpSession,
    handle: &str,
    offset: u64,
    len: u32,
) -> io::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(len as usize);
    let mut remaining = len;
    let mut cursor = offset;
    while remaining > 0 {
        let reply = raw
            .read(handle, cursor, remaining)
            .await
            .map_err(sftp_error)?;
        if reply.data.is_empty() {
            break;
        }
        let n = reply.data.len().min(remaining as usize);
        out.extend_from_slice(&reply.data[..n]);
        cursor = cursor.saturating_add(n as u64);
        remaining -= n as u32;
    }
    Ok(out)
}

async fn read_sftp_chunk_with_retry(
    raw: &RawSftpSession,
    handle: &str,
    offset: u64,
    len: u32,
) -> io::Result<Vec<u8>> {
    let mut last_err = match read_sftp_chunk_filling(raw, handle, offset, len).await {
        Ok(data) => return Ok(data),
        Err(err) => err,
    };
    for attempt in 1..=SFTP_CHUNK_RETRY_ATTEMPTS {
        tokio::time::sleep(Duration::from_millis(100 * attempt as u64)).await;
        match read_sftp_chunk_filling(raw, handle, offset, len).await {
            Ok(data) => return Ok(data),
            Err(err) => last_err = err,
        }
    }
    Err(last_err)
}

impl RangeSource for SftpRangeSource {
    fn read_range(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let (Some(raw), Some(handle)) = (self.raw.as_ref(), self.handle.as_ref()) else {
            return Err(io::Error::other("SftpRangeSource already closed"));
        };
        let want = if offset >= self.len {
            0
        } else {
            (buf.len() as u64).min(self.len - offset) as u32
        };
        if want == 0 {
            return Ok(0);
        }

        let chunks = split_range(offset, want, SFTP_MAX_READ_CHUNK);
        let raw = Arc::clone(raw);
        let handle = handle.clone();

        self.rt.block_on(async move {
            let mut next_idx = 0usize;
            let mut in_flight: JoinSet<(u64, u32, io::Result<Vec<u8>>)> = JoinSet::new();

            while next_idx < chunks.len() && in_flight.len() < SFTP_WINDOW_CHUNKS {
                let (chunk_off, chunk_len) = chunks[next_idx];
                next_idx += 1;
                let raw_c = Arc::clone(&raw);
                let handle_c = handle.clone();
                in_flight.spawn(async move {
                    let res =
                        read_sftp_chunk_with_retry(&raw_c, &handle_c, chunk_off, chunk_len).await;
                    (chunk_off, chunk_len, res)
                });
            }

            let mut total = 0usize;
            while !in_flight.is_empty() {
                let joined = tokio::time::timeout(SFTP_STALL_TIMEOUT, in_flight.join_next())
                    .await
                    .map_err(|_| {
                        io::Error::new(
                            io::ErrorKind::TimedOut,
                            "SFTP: stalled waiting for read chunk",
                        )
                    })?;
                let Some(task_res) = joined else {
                    break;
                };
                let (chunk_off, chunk_len, data_res) = task_res
                    .map_err(|e| io::Error::other(format!("SFTP read task failed: {e}")))?;
                let data = data_res?;
                let n = data.len().min(chunk_len as usize);
                let start_in_buf = (chunk_off - offset) as usize;
                buf[start_in_buf..start_in_buf + n].copy_from_slice(&data[..n]);
                total += n;

                if next_idx < chunks.len() {
                    let (next_off, next_len) = chunks[next_idx];
                    next_idx += 1;
                    let raw_c = Arc::clone(&raw);
                    let handle_c = handle.clone();
                    in_flight.spawn(async move {
                        let res =
                            read_sftp_chunk_with_retry(&raw_c, &handle_c, next_off, next_len).await;
                        (next_off, next_len, res)
                    });
                }
            }
            Ok(total)
        })
    }

    fn len(&self) -> Option<u64> {
        Some(self.len)
    }
}

impl Drop for SftpRangeSource {
    fn drop(&mut self) {
        if let (Some(raw), Some(handle)) = (self.raw.take(), self.handle.take()) {
            self.rt.block_on(async move {
                let _ = raw.close(handle).await;
                let _ = raw.close_session();
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::is_dropped_connection;
    use russh_sftp::protocol::Status;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const KEY_A: &str = "AAAAC3NzaC1lZDI1NTE5AAAAIJdD7y3aLq454yWBdwLWbieU1ebz9/cu7/QEXn9OIeZJ";
    const KEY_B: &str = "AAAAC3NzaC1lZDI1NTE5AAAAILIG2T/B0l0gaqj3puu510tu9N1OkQ4znY3LYuEm5zCF";

    struct TempFile(PathBuf);

    impl TempFile {
        fn new() -> Self {
            static N: AtomicUsize = AtomicUsize::new(0);
            Self(std::env::temp_dir().join(format!(
                "kwati_known_hosts_{}_{}/known_hosts",
                std::process::id(),
                N.fetch_add(1, Ordering::SeqCst)
            )))
        }
    }

    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(self.0.parent().unwrap());
        }
    }

    fn key(b64: &str) -> PublicKey {
        keys::parse_public_key_base64(b64).unwrap()
    }

    fn unknown(host: &str, port: u16, key: PublicKey) -> HostKeyUnknown {
        HostKeyUnknown {
            host: host.into(),
            port,
            fingerprint: key.fingerprint(HashAlg::Sha256).to_string(),
            key,
        }
    }

    fn status(code: StatusCode) -> SftpError {
        SftpError::Status(Status {
            id: 0,
            status_code: code,
            error_message: "msg".into(),
            language_tag: String::new(),
        })
    }

    fn profile() -> ConnectionProfile {
        ConnectionProfile {
            id: "p".into(),
            name: "n".into(),
            protocol: Protocol::Sftp,
            host: "h".into(),
            port: 22,
            user: "u".into(),
            start_path: "/".into(),
            auth: AuthMethod::Password,
            private_key_path: None,
            allow_insecure: false,
        }
    }

    #[test]
    fn known_hosts_default_path_is_beside_settings() {
        assert_eq!(
            known_hosts_path().map(|p| p.parent().map(Path::to_path_buf)),
            crate::settings_path().map(|p| p.parent().map(Path::to_path_buf))
        );
        assert_eq!(
            known_hosts_path().unwrap().file_name().unwrap(),
            "known_hosts"
        );
    }

    #[test]
    fn known_hosts_unknown_until_trusted_then_trusted_for_that_port_only() {
        let file = TempFile::new();
        let hosts = KnownHosts::new(&file.0);
        let k = key(KEY_A);
        assert!(matches!(
            hosts.check("h", 2222, &k).unwrap(),
            Verdict::Unknown
        ));

        hosts.trust(&unknown("h", 2222, k.clone())).unwrap();
        assert!(matches!(
            hosts.check("h", 2222, &k).unwrap(),
            Verdict::Trusted
        ));
        assert!(matches!(
            hosts.check("h", 22, &k).unwrap(),
            Verdict::Unknown
        ));
        assert!(matches!(
            hosts.check("other", 2222, &k).unwrap(),
            Verdict::Unknown
        ));
    }

    #[test]
    fn known_hosts_different_key_for_a_trusted_host_is_changed() {
        let file = TempFile::new();
        let hosts = KnownHosts::new(&file.0);
        hosts.trust(&unknown("h", 22, key(KEY_A))).unwrap();
        assert!(matches!(
            hosts.check("h", 22, &key(KEY_B)).unwrap(),
            Verdict::Changed
        ));
    }

    #[test]
    fn trusting_stores_the_presented_key_not_a_caller_chosen_one() {
        let file = TempFile::new();
        let hosts = KnownHosts::new(&file.0);
        let presented = unknown("h", 22, key(KEY_A));
        hosts.trust(&presented).unwrap();
        let stored = fs::read_to_string(&file.0).unwrap();
        assert!(stored.contains(KEY_A) && !stored.contains(KEY_B));
    }

    #[test]
    fn known_hosts_unreadable_file_is_an_error_not_trust() {
        let file = TempFile::new();
        fs::create_dir_all(file.0.parent().unwrap()).unwrap();
        fs::write(&file.0, "h ssh-ed25519 not-base64!!\n").unwrap();
        assert!(KnownHosts::new(&file.0)
            .check("h", 22, &key(KEY_A))
            .is_err());
    }

    #[test]
    fn stored_fingerprints_list_the_keys_recorded_for_the_host() {
        let file = TempFile::new();
        let known = KnownHosts::new(&file.0);
        assert!(known.stored_fingerprints("h", 22).unwrap().is_empty());
        known.trust(&unknown("h", 22, key(KEY_A))).unwrap();
        known.trust(&unknown("other", 22, key(KEY_B))).unwrap();
        assert_eq!(
            known.stored_fingerprints("h", 22).unwrap(),
            [key(KEY_A).fingerprint(HashAlg::Sha256).to_string()]
        );
    }

    #[test]
    fn host_key_errors_are_found_through_backend_error() {
        let k = key(KEY_A);
        let unknown_err: BackendError =
            io::Error::new(io::ErrorKind::PermissionDenied, unknown("h", 22, k.clone())).into();
        assert_eq!(
            unknown_err.host_key_unknown().unwrap().fingerprint,
            k.fingerprint(HashAlg::Sha256).to_string()
        );
        assert!(unknown_err.host_key_changed().is_none());

        let changed = HostKeyChanged {
            host: "h".into(),
            port: 22,
            fingerprint: "SHA256:x".into(),
            stored: vec!["SHA256:y".into()],
        };
        let changed_err: BackendError =
            io::Error::new(io::ErrorKind::PermissionDenied, changed.clone()).into();
        assert_eq!(changed_err.host_key_changed(), Some(&changed));
        assert!(changed_err.host_key_unknown().is_none());
        assert!(
            !is_dropped_connection(&changed_err),
            "a refused key must not be retried"
        );
        assert!(BackendError::Unsupported.host_key_unknown().is_none());
        assert!(BackendError::from(io::Error::other("x"))
            .host_key_changed()
            .is_none());
    }

    #[test]
    fn sftp_error_kinds_feed_the_reconnect_logic() {
        let kind = |e| BackendError::from(sftp_error(e));
        assert_eq!(
            sftp_error(status(StatusCode::NoSuchFile)).kind(),
            io::ErrorKind::NotFound
        );
        assert_eq!(
            sftp_error(status(StatusCode::PermissionDenied)).kind(),
            io::ErrorKind::PermissionDenied
        );
        assert!(!is_dropped_connection(&kind(status(
            StatusCode::NoSuchFile
        ))));
        assert!(!is_dropped_connection(&kind(status(StatusCode::Failure))));
        assert!(is_dropped_connection(&kind(status(
            StatusCode::ConnectionLost
        ))));
        assert!(is_dropped_connection(&kind(status(
            StatusCode::NoConnection
        ))));
        assert!(is_dropped_connection(&kind(SftpError::Timeout)));
        assert!(is_dropped_connection(&kind(SftpError::IO("closed".into()))));
    }

    #[test]
    fn ssh_error_kinds_feed_the_reconnect_logic() {
        let kind = |e| BackendError::from(ssh_error(e));
        assert!(is_dropped_connection(&kind(russh::Error::Disconnect)));
        assert!(is_dropped_connection(&kind(russh::Error::HUP)));
        assert!(is_dropped_connection(&kind(
            russh::Error::InactivityTimeout
        )));
        assert!(!is_dropped_connection(&kind(
            russh::Error::NotAuthenticated
        )));
        assert_eq!(
            ssh_error(russh::Error::IO(io::ErrorKind::ConnectionRefused.into())).kind(),
            io::ErrorKind::ConnectionRefused
        );
    }

    #[test]
    fn only_remote_locations_of_the_same_profile_are_accepted() {
        let remote = |id: &str| Location::Remote {
            profile_id: id.into(),
            path: "/a".into(),
        };
        assert_eq!(remote_path("p", &remote("p")).unwrap(), Path::new("/a"));
        assert!(remote_path("p", &remote("q")).unwrap_err().is_unsupported());
        assert!(remote_path("p", &Location::Local("/a".into()))
            .unwrap_err()
            .is_unsupported());
    }

    #[test]
    fn profile_must_be_sftp_and_key_auth_needs_a_key_file() {
        assert!(check_profile(&profile()).is_ok());

        let ftp = ConnectionProfile {
            protocol: Protocol::Ftp,
            ..profile()
        };
        assert!(check_profile(&ftp).is_err());

        let keyless = ConnectionProfile {
            auth: AuthMethod::PrivateKey,
            ..profile()
        };
        assert!(check_profile(&keyless).is_err());
    }

    #[test]
    fn password_auth_without_a_saved_password_fails_before_connecting() {
        struct NoSecrets;
        impl Secrets for NoSecrets {
            fn get(&self, _: &str) -> Result<Option<String>, crate::SecretsError> {
                Ok(None)
            }
            fn set(&self, _: &str, _: &str) -> Result<(), crate::SecretsError> {
                Ok(())
            }
            fn delete(&self, _: &str) -> Result<(), crate::SecretsError> {
                Ok(())
            }
        }
        let err = SftpBackend::connect(&profile(), &NoSecrets, &KnownHosts::new("unused"))
            .err()
            .unwrap();
        assert_eq!(err, BackendError::Io(io::ErrorKind::InvalidInput.into()));
        assert!(err.to_string().contains("no password"));
    }

    #[test]
    fn wire_paths_are_utf8_with_forward_slashes() {
        assert_eq!(wire_path(Path::new("/a/b c")).unwrap(), "/a/b c");
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let bad = Path::new(std::ffi::OsStr::from_bytes(b"/\xff"));
            assert!(wire_path(bad).is_err());
        }
    }
}
