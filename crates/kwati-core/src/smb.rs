use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use smb::{
    Client, ClientConfig, ConnectionConfig, CreateOptions, Dialect, DirAccessMask, Directory,
    FileAccessMask, FileAllInformation, FileAttributes, FileBasicInformation, FileCreateArgs,
    FileDispositionInformation, FileFsAttributeInformation, FileIdBothDirectoryInformation,
    FileInternalInformation, FileRenameInformation, FileStandardInformation, GetLen, Resource,
    ResourceHandle, Status, UncPath,
};

use crate::chunking::split_range;
use crate::same_dir::{is_unsupported, link_kept, link_unknown, FILES_PER_CHECK};
use crate::{
    check_written, is_changed, is_plain_name, is_single_name, not_plain, AuthenticationFailed,
    Backend, BackendError, Confirmed, ConnectionProfile, Entry, EntryKind, EntryMeta, EntryVersion,
    FolderId, Listing, Location, Protocol, RangeSource, ReadSeek, Secrets,
};

const TIMEOUT: Duration = Duration::from_secs(15);
/// The server does not know the kind of information asked for. Missing from the `smb` crate.
const STATUS_INVALID_INFO_CLASS: u32 = 0xC000_0003;
const SMB_CONCURRENT_CHUNK_SIZE: u32 = 1024 * 1024;
const SMB_MAX_CONCURRENT_CHUNKS: usize = 4;
const SMB_CHUNK_RETRY_ATTEMPTS: u32 = 2;

/// A Windows or Samba server, browsed and changed through the [`Backend`] trait, with the pure
/// Rust `smb` client in its blocking mode (no runtime of its own).
///
/// The first component of a remote path names the share (`/photos/2026/a.jpg` is `a.jpg` in
/// folder `2026` of share `photos`); listing `/` is unsupported, because enumerating shares
/// needs RPC over `IPC$`, which not every server allows. SMB 2.0.2 is the lowest dialect offered:
/// a server that only speaks SMB1 is refused.
///
/// Calls block the calling thread; call them from a worker thread. There is no trash on a share
/// reached this way: [`Backend::trash`] keeps its unavailable default.
pub struct SmbBackend {
    profile_id: String,
    server: String,
    user: String,
    password: String,
    client: Client,
    connected: Mutex<HashSet<String>>,
    shows_links: Mutex<HashMap<String, bool>>,
}

impl SmbBackend {
    /// Connects to the share named by the profile's start path and authenticates with the
    /// password stored in `secrets` under the profile id.
    ///
    /// A refused password fails with [`BackendError::authentication_failed`] and is not retried.
    /// A server that negotiates nothing newer than SMB1 fails with
    /// [`io::ErrorKind::Unsupported`].
    pub fn connect(
        profile: &ConnectionProfile,
        secrets: &dyn Secrets,
    ) -> Result<Self, BackendError> {
        if profile.protocol != Protocol::Smb {
            return Err(invalid("the profile is not an SMB profile").into());
        }
        let share = share_of(Path::new(&profile.start_path))
            .ok_or_else(|| invalid("the start path must begin with a share name"))?
            .to_owned();
        let password = secrets
            .get(&profile.id)
            .map_err(io::Error::from)?
            .ok_or_else(|| invalid("no password is saved for the profile"))?;
        let client = Client::new(ClientConfig {
            connection: ConnectionConfig {
                port: Some(profile.port),
                timeout: Some(TIMEOUT),
                min_dialect: Some(Dialect::Smb0202),
                ..Default::default()
            },
            ..Default::default()
        });
        let backend = Self {
            profile_id: profile.id.clone(),
            server: profile.host.clone(),
            user: profile.user.clone(),
            password,
            client,
            connected: Mutex::default(),
            shows_links: Mutex::default(),
        };
        backend
            .ensure_share(&share)
            .map_err(|err| connect_error(profile, err))?;
        Ok(backend)
    }

    /// Opens a session on `share` the first time it is used.
    fn ensure_share(&self, share: &str) -> Result<(), smb::Error> {
        let mut connected = self.connected.lock().unwrap_or_else(|p| p.into_inner());
        if connected.contains(share) {
            return Ok(());
        }
        let root = UncPath::new(&self.server)?.with_share(share)?;
        self.client
            .share_connect(&root, &self.user, self.password.clone())?;
        connected.insert(share.to_owned());
        Ok(())
    }

    /// The UNC path of `location`, after connecting to its share. `None` for the root, which
    /// names no share.
    fn unc(&self, location: &Location) -> Result<(UncPath, String), BackendError> {
        let path = match location {
            Location::Remote { profile_id, path } if *profile_id == self.profile_id => path,
            _ => return Err(BackendError::Unsupported),
        };
        let mut parts = components(path)?;
        if parts.is_empty() {
            return Err(BackendError::Unsupported);
        }
        let share = parts.remove(0);
        self.ensure_share(&share).map_err(smb_error)?;
        let unc = UncPath::new(&self.server)
            .and_then(|unc| unc.with_share(&share))
            .map_err(smb_error)?;
        let inner = parts.join("\\");
        Ok(if inner.is_empty() {
            (unc, inner)
        } else {
            (unc.with_path(&inner), inner)
        })
    }

    fn open(&self, location: &Location, args: &FileCreateArgs) -> Result<Handle, BackendError> {
        let (unc, _) = self.unc(location)?;
        let resource = self.client.create_file(&unc, args).map_err(smb_error)?;
        Ok(Handle(Some(resource)))
    }

    /// What the folder holds, `.` and `..` included, and what `also` reads from it.
    fn query_dir<T>(
        &self,
        location: &Location,
        access: DirAccessMask,
        also: impl FnOnce(&Directory) -> smb::Result<T>,
    ) -> Result<(Vec<FileIdBothDirectoryInformation>, T), BackendError> {
        let access = access.with_list_directory(true).with_synchronize(true);
        let handle = self.open(location, &FileCreateArgs::make_open_existing(access.into()))?;
        let dir = Arc::new(handle.into_dir()?);
        let result = (|| {
            let items = Directory::query::<FileIdBothDirectoryInformation>(&dir, "*")?
                .collect::<smb::Result<Vec<_>>>()?;
            Ok((items, also(&dir)?))
        })()
        .map_err(smb_error);
        let closed = dir.close().map_err(smb_error);
        let value = result?;
        closed?;
        Ok(value)
    }

    fn list_dir(&self, location: &Location) -> Result<Listing, BackendError> {
        let mut entries = Vec::new();
        let mut left_out = None;
        for item in self
            .query_dir(location, DirAccessMask::new(), |_| Ok(()))?
            .0
        {
            let name = item.file_name.to_string();
            if name == "." || name == ".." {
                continue;
            }
            if !is_entry_name(&name) {
                left_out = Some(name);
                continue;
            }
            let attributes = item.file_attributes;
            let mut entry = Entry::new(
                name.clone().into(),
                location.path().join(&name),
                attributes.directory(),
            );
            if !attributes.directory() {
                entry = entry.with_size(item.end_of_file);
            }
            if !item.last_write_time.is_zero() {
                entry = entry.with_modified(SystemTime::from(item.last_write_time));
            }
            if attributes.hidden() {
                entry = entry.with_hidden(true);
            }
            entries.push(entry);
        }
        Ok(Listing {
            left_out,
            ..Listing::new(entries)
        })
    }

    /// `None` when `location` is not a folder.
    fn index_and_creation(
        &self,
        location: &Location,
    ) -> Result<Option<(u64, Option<SystemTime>)>, BackendError> {
        let access = FileAccessMask::new().with_file_read_attributes(true);
        let handle = self.open(location, &FileCreateArgs::make_open_existing(access))?;
        if !matches!(handle.0, Some(Resource::Directory(_))) {
            return Ok(None);
        }
        handle.with(|resource| {
            let handle = handle_of(resource);
            let index = handle.query_info::<FileInternalInformation>()?.index_number;
            let created = handle.query_info::<FileBasicInformation>()?.creation_time;
            let created = (!created.is_zero()).then(|| SystemTime::from(created));
            Ok(Some((index, created)))
        })
    }

    fn folder(&self, location: &Location) -> Result<Folder, BackendError> {
        let access = DirAccessMask::new().with_read_attributes(true);
        let (items, opened) = self.query_dir(location, access, |dir| opened(dir))?;
        let mut folder = Folder {
            name: (!self.shows_links(location)?).then_some(opened.name),
            items: Vec::new(),
            opened_id: opened.id,
            id: None,
            holder: None,
        };
        for item in items {
            let id = known_id(item.file_id);
            match item.file_name.to_string() {
                name if name == "." => folder.id = id,
                name if name == ".." => folder.holder = id,
                name if !is_entry_name(&name) => return Err(not_plain(&name).into()),
                name => folder.items.push(Item {
                    name,
                    is_dir: item.file_attributes.directory(),
                    is_link: item
                        .reparse_tag
                        .is_some_and(|tag| tag as u32 & NAME_SURROGATE != 0),
                    id,
                }),
            }
        }
        Ok(folder)
    }

    /// Whether the server marks the links it lists in the share of `folder` and, when asked to,
    /// opens the link itself. Windows does. Samba does not say so, and follows symlinks without a
    /// word.
    fn shows_links(&self, folder: &Location) -> Result<bool, BackendError> {
        let share = share_of(folder.path()).unwrap_or_default();
        let known = || self.shows_links.lock().unwrap_or_else(|p| p.into_inner());
        let shows = known().get(share).copied();
        if let Some(shows) = shows {
            return Ok(shows);
        }
        let access = FileAccessMask::new().with_file_read_attributes(true);
        let shows = self
            .open(folder, &FileCreateArgs::make_open_existing(access))?
            .with(|folder| handle_of(folder).query_fs_info::<FileFsAttributeInformation>())
            .map(|info| {
                let has_no_links = ["FAT", "FAT32", "exFAT"];
                info.attributes.supports_reparse_points()
                    || has_no_links.contains(&info.file_system_name.to_string().as_str())
            });
        let shows = match shows {
            Err(err) if is_unsupported(&err) => false,
            shows => shows?,
        };
        known().insert(share.to_owned(), shows);
        Ok(shows)
    }

    /// The folder listed as `item` of `parent`. `None` when it is a link to one, and an error when
    /// the server does not tell. A `chosen` item may be in a parent that is itself a link.
    fn real_folder(
        &self,
        location: &Location,
        item: &Item,
        parent: &Folder,
        chosen: bool,
    ) -> Result<Option<Folder>, BackendError> {
        let folder = self.folder(location)?;
        let holder = match (parent.id, folder.holder) {
            (Some(id), Some(_)) if folder.id == Some(id) => return Ok(None),
            (Some(id), Some(holder)) if holder != id => return Ok(None),
            // Only the root of a share has none on a server that gives the others one.
            (Some(_), None) if parent.holder.is_some() => return Ok(None),
            (_, holder) => holder,
        };
        let (Some(name), Some(parent_name)) = (&folder.name, &parent.name) else {
            return Ok(Some(folder));
        };
        if parent.id.is_none() || holder.is_none() {
            return Err(link_unknown(location.path()).into());
        }
        let is_own = |last| is_name_of(&item.name, last);
        let in_parent = name_in(parent_name, name).is_some_and(is_own);
        if !in_parent && !(chosen && is_own(split_name(name).1)) {
            return Ok(None);
        }
        let dir = location.parent().ok_or(BackendError::Unsupported)?;
        let mut twins = Vec::new();
        for twin in &parent.items {
            if twin.id != item.id || twin.name == item.name {
                continue;
            }
            let twin = dir.join(twin.name.as_ref());
            match self.opened_at(&twin) {
                // Since Samba 4.20 a symlink has the name of what it leads to, and this is the one.
                Ok(opened) if opened.name == *name => return Ok(Some(folder)),
                Ok(_) => twins.push(twin),
                Err(err) if is_unopenable(&err) => {}
                Err(err) => return Err(err),
            }
        }
        // Before, only the names of what is in a folder tell where it really is.
        let Some(inner) = folder.items.first().filter(|_| !twins.is_empty()) else {
            return Ok(Some(folder));
        };
        let holds = |dir: &Location| match self.opened_at(&dir.join(inner.name.as_ref())) {
            Ok(opened) => Ok(name_in(name, &opened.name).is_some()),
            Err(err) if is_unopenable(&err) => Ok(false),
            Err(err) => Err(err),
        };
        if !holds(location)? {
            return Ok(None);
        }
        for twin in &twins {
            // It goes by the name of this one.
            if holds(twin)? {
                return Ok(Some(folder));
            }
        }
        Err(link_unknown(location.path()).into())
    }

    /// What is in `folder`, without what is only reached through a link.
    fn survey(&self, location: &Location, folder: Folder) -> Result<Tree, BackendError> {
        let mut nodes = Vec::with_capacity(folder.items.len());
        for item in &folder.items {
            let location = location.join(item.name.as_ref());
            let node = self.node(&location, item, &folder, false)?;
            nodes.push((item.name.clone(), node));
        }
        Ok(Tree {
            name: folder.name,
            id: folder.opened_id,
            nodes,
        })
    }

    fn node(
        &self,
        location: &Location,
        item: &Item,
        parent: &Folder,
        chosen: bool,
    ) -> Result<Node, BackendError> {
        if item.is_link {
            return Ok(Node::Link);
        }
        if !item.is_dir {
            return Ok(Node::Entry);
        }
        match self.real_folder(location, item, parent, chosen) {
            Ok(Some(folder)) => Ok(Node::Folder(self.survey(location, folder)?)),
            Ok(None) => Ok(Node::Link),
            // A link that leads nowhere, or to a name that Windows cannot hold.
            Err(err) if is_unopenable(&err) => Ok(Node::Entry),
            Err(err) => Err(stopped(location, err)),
        }
    }

    /// Before anything that they lead to is deleted, which would hide them.
    fn delete_links(&self, location: &Location, tree: &Tree) -> Result<(), BackendError> {
        if tree
            .nodes
            .iter()
            .any(|(_, node)| matches!(node, Node::Link))
        {
            self.refuse_replaced(location, tree)?;
        }
        for (name, node) in &tree.nodes {
            let location = location.join(name.as_ref());
            match node {
                Node::Link => or_gone(self.delete_listed(&location, name, tree, true))?,
                Node::Folder(inner) => or_gone(self.delete_links(&location, inner))?,
                Node::Entry => {}
            }
        }
        Ok(())
    }

    fn delete_rest(&self, location: &Location, tree: &Tree) -> Result<(), BackendError> {
        if !tree.nodes.is_empty() {
            self.refuse_replaced(location, tree)?;
        }
        let is_entry = |(_, node): &&(String, Node)| matches!(node, Node::Entry);
        let files = tree.nodes.iter().filter(is_entry);
        for (n, (name, _)) in (1..).zip(files) {
            or_gone(self.delete_listed(&location.join(name.as_ref()), name, tree, false))?;
            if n % FILES_PER_CHECK == 0 {
                self.refuse_replaced(location, tree)?;
            }
        }
        for (name, node) in &tree.nodes {
            if let Node::Folder(inner) = node {
                let location = location.join(name.as_ref());
                let emptied = self.delete_rest(&location, inner);
                or_gone(emptied.and_then(|()| self.delete_listed(&location, name, tree, false)))?;
            }
        }
        Ok(())
    }

    /// Fails when `location` is no longer the folder that was surveyed. Someone may have put a link
    /// in its place, and not every server tells where an entry behind one really is. It may also be
    /// the next of two that Samba lists under one name.
    fn refuse_replaced(&self, location: &Location, tree: &Tree) -> Result<(), BackendError> {
        let now = self
            .open_itself(location)
            .and_then(|handle| handle.with(|resource| opened(handle_of(resource))))
            .map_err(|err| stopped(location, err))?;
        let is_same = match (tree.id, now.id) {
            (Some(surveyed), Some(now)) => surveyed == now,
            _ => !now.is_link,
        };
        if is_same {
            return Ok(());
        }
        let replaced = io::Error::other("something else has this name now");
        Err(stopped(location, replaced.into()))
    }

    fn delete_listed(
        &self,
        location: &Location,
        name: &str,
        parent: &Tree,
        is_link: bool,
    ) -> Result<(), BackendError> {
        self.delete_checked(location, CreateOptions::new(), is_link, |opened| {
            let own = parent
                .name
                .as_deref()
                .and_then(|dir| name_in(dir, &opened.name));
            Ok(own.is_some_and(|own| is_name_of(name, own)))
        })
    }

    /// Deletes what the user or a transfer chose, whose parent was not looked at.
    fn delete_chosen(
        &self,
        location: &Location,
        options: CreateOptions,
        is_link: bool,
    ) -> Result<(), BackendError> {
        self.delete_checked(location, options, is_link, |opened| {
            self.is_entry(opened, location)
        })
    }

    /// Opens the link itself where the server can, and deletes what `is_entry` finds to be the
    /// entry at `location`. Samba 4.20 and 4.21 always open what a symlink leads to, and would
    /// delete that.
    fn delete_checked(
        &self,
        location: &Location,
        options: CreateOptions,
        is_link: bool,
        is_entry: impl FnOnce(&Opened) -> Result<bool, BackendError>,
    ) -> Result<(), BackendError> {
        self.delete_if(location, options, is_link, is_entry, |_| Ok(true))
            .map(drop)
    }

    /// Returns whether `is_due` let it be deleted.
    fn delete_if(
        &self,
        location: &Location,
        options: CreateOptions,
        is_link: bool,
        is_entry: impl FnOnce(&Opened) -> Result<bool, BackendError>,
        is_due: impl FnOnce(&Handle) -> Result<bool, BackendError>,
    ) -> Result<bool, BackendError> {
        let dir = location.parent().ok_or(BackendError::Unsupported)?;
        let deleted = (|| {
            let access = FileAccessMask::new()
                .with_delete(true)
                .with_file_read_attributes(true);
            let args = FileCreateArgs {
                options: options.with_open_reparse_point(true),
                ..FileCreateArgs::make_open_existing(access)
            };
            let handle = self.open(location, &args)?;
            if !is_due(&handle)? {
                return Ok(Ok(false));
            }
            if !self.shows_links(&dir)? {
                let opened = opened(handle_of(handle.resource())).map_err(smb_error)?;
                if !is_entry(&opened)? {
                    let reason = "it would delete what the link leads to";
                    let reason = io::Error::new(io::ErrorKind::Unsupported, reason);
                    return Ok(Err(link_kept(location.path(), reason).into()));
                }
            }
            handle.with(|resource| {
                handle_of(resource).set_info(FileDispositionInformation::default())
            })?;
            Ok(Ok(true))
        })();
        match deleted {
            Ok(done) => done,
            Err(BackendError::Io(err)) if is_link => Err(link_kept(location.path(), err).into()),
            Err(err) => Err(stopped(location, err)),
        }
    }

    /// Whether what was opened at `location` is the entry itself, and not what it leads to.
    fn is_entry(&self, opened: &Opened, location: &Location) -> Result<bool, BackendError> {
        let (_, typed) = self.unc(location)?;
        if opened.name == typed {
            return Ok(true);
        }
        let typed_dir = location.parent().ok_or(BackendError::Unsupported)?;
        let parent = self.opened_at(&typed_dir)?;
        let last = match name_in(&parent.name, &opened.name) {
            Some(last) => last,
            // Until Samba 4.19 the name of a parent that is a symlink is the one that was typed.
            None => {
                let (dir, last) = split_name(&opened.name);
                if !self.is_at(&parent, &typed_dir, dir)? {
                    return Ok(false);
                }
                last
            }
        };
        let own = split_name(&typed).1;
        if is_name_of(own, last) {
            return Ok(true);
        }
        // Typed in another letter case, unless both are there.
        Ok(own.to_lowercase() == last.to_lowercase()
            && !self
                .folder(&typed_dir)?
                .items
                .iter()
                .any(|item| item.name == own))
    }

    /// Whether `opened` is the folder that the server calls `name`.
    fn is_at(
        &self,
        opened: &Opened,
        location: &Location,
        name: &str,
    ) -> Result<bool, BackendError> {
        let share = share_of(location.path()).unwrap_or_default();
        let named = Location::Remote {
            profile_id: self.profile_id.clone(),
            path: Path::new("/").join(share).join(name.replace('\\', "/")),
        };
        match self.opened_at(&named) {
            Ok(named) => Ok(opened.id.is_some() && opened.id == named.id),
            Err(err) if is_unopenable(&err) => Ok(false),
            Err(err) => Err(err),
        }
    }

    /// Whether `location` is a folder, or a link to one on a server that does not open the link.
    fn is_folder(&self, location: &Location) -> Result<bool, BackendError> {
        let handle = self.open_itself(location)?;
        Ok(matches!(handle.resource(), Resource::Directory(_)))
    }

    /// Opens a link and not what it leads to, where the server can.
    fn open_itself(&self, location: &Location) -> Result<Handle, BackendError> {
        let access = FileAccessMask::new().with_file_read_attributes(true);
        let args = FileCreateArgs {
            options: CreateOptions::new().with_open_reparse_point(true),
            ..FileCreateArgs::make_open_existing(access)
        };
        self.open(location, &args)
    }

    /// The server tells whether `to` exists as part of the rename.
    fn rename_over(
        &self,
        from: &Location,
        to: &Location,
        replaces: bool,
    ) -> Result<(), BackendError> {
        let (from_unc, _) = self.unc(from)?;
        let (to_unc, to_inner) = self.unc(to)?;
        if from_unc.share() != to_unc.share() || to_inner.is_empty() {
            return Err(BackendError::Unsupported);
        }
        let access = FileAccessMask::new()
            .with_delete(true)
            .with_file_read_attributes(true)
            .with_synchronize(true);
        let handle = self.open(from, &FileCreateArgs::make_open_existing(access))?;
        handle.with(|resource| {
            handle_of(resource).set_info(FileRenameInformation {
                replace_if_exists: replaces.into(),
                root_directory: 0,
                file_name: to_inner.as_str().into(),
            })
        })
    }

    fn opened_at(&self, location: &Location) -> Result<Opened, BackendError> {
        let access = FileAccessMask::new().with_file_read_attributes(true);
        self.open(location, &FileCreateArgs::make_open_existing(access))?
            .with(|resource| opened(handle_of(resource)))
    }
}

/// Set in the tags of the reparse points that stand for another file or folder.
const NAME_SURROGATE: u32 = 0x2000_0000;

/// A folder as its listing shows it.
struct Folder {
    /// The path in the share that the server gives it, which since Samba 4.20 is where a symlink
    /// leads. `None` when the server shows its links.
    name: Option<String>,
    items: Vec<Item>,
    /// The id that its handle has. Only the others are compared to those in a listing.
    opened_id: Option<u64>,
    id: Option<u64>,
    /// The id of the folder that really holds it.
    holder: Option<u64>,
}

impl Folder {
    /// The entry that the server opens for `name`.
    fn item(&self, name: &str) -> Option<&Item> {
        let same = self.items.iter().find(|item| item.name == name);
        same.or_else(|| {
            let lowercase = name.to_lowercase();
            let mut items = self.items.iter();
            items.find(|item| item.name.to_lowercase() == lowercase)
        })
    }
}

struct Item {
    name: String,
    is_dir: bool,
    is_link: bool,
    id: Option<u64>,
}

/// What a recursive delete found before it deletes anything.
struct Tree {
    /// As in [`Folder`].
    name: Option<String>,
    /// [`Folder::opened_id`].
    id: Option<u64>,
    nodes: Vec<(String, Node)>,
}

enum Node {
    /// A link to a folder.
    Link,
    Folder(Tree),
    /// A file, a link to one, or what does not open.
    Entry,
}

/// `None` for what a file system without such numbers reports.
fn known_id(id: u64) -> Option<u64> {
    (id != 0 && id != u64::MAX).then_some(id)
}

/// Passes over what someone else has deleted. A link that leads nowhere is not found either, and
/// then its folder is not deleted, as it is not empty.
fn or_gone(deleted: Result<(), BackendError>) -> Result<(), BackendError> {
    match deleted {
        Err(BackendError::Io(err)) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        deleted => deleted,
    }
}

/// Names what was not deleted. Samba leaves the symlinks that lead nowhere, and since 4.22 those
/// that lead to another one, out of a listing, or lists them and then does not find them.
fn stopped(location: &Location, err: BackendError) -> BackendError {
    use io::ErrorKind::{DirectoryNotEmpty, NotFound};
    let BackendError::Io(err) = err else {
        return err;
    };
    let why = match err.kind() {
        DirectoryNotEmpty => {
            ", maybe because of a new entry, or of a link that is broken or not listed"
        }
        NotFound => ", maybe because of a link that is broken",
        _ => "",
    };
    let path = location.path().display();
    let message = format!("{path} was not deleted{why}: {err}");
    io::Error::new(err.kind(), message).into()
}

/// What a server answers for a listed symlink that leads nowhere, or to a name that Windows cannot
/// hold.
fn is_unopenable(err: &BackendError) -> bool {
    use io::ErrorKind::{InvalidFilename, NotFound};
    matches!(err, BackendError::Io(err) if matches!(err.kind(), InvalidFilename | NotFound))
}

/// The folder and the last part of a path in a share.
fn split_name(name: &str) -> (&str, &str) {
    name.rsplit_once('\\').unwrap_or(("", name))
}

/// The rest of the path `name`, when it is in the folder `dir`.
fn name_in<'a>(dir: &str, name: &'a str) -> Option<&'a str> {
    if dir.is_empty() {
        return Some(name);
    }
    name.strip_prefix(dir)?.strip_prefix('\\')
}

/// Whether the entry that is called `real` on the server is listed as `listed`.
fn is_name_of(listed: &str, real: &str) -> bool {
    // Samba does not open a symlink to one of these, so it is not where one leads.
    let is_never_opened = real.contains(['"', '*', ':', '<', '>', '?']) && !real.contains('\\');
    listed == real
        || listed.contains('~')
            && (is_never_opened || (1..6).any(|prefix| mangled(real, prefix) == listed))
}

/// The name that Samba lists for one that Windows cannot hold: the first letters, a hash, and the
/// extension (`hash2_name_to_8_3` in its `mangle_hash2.c`).
fn mangled(name: &str, prefix: usize) -> String {
    const DIGITS: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let is_plain = |c: char| c.is_ascii_alphanumeric() || "_-$~".contains(c);
    let (stem, extension) = match name.rsplit_once('.') {
        Some((stem, end)) if (1..=3).contains(&end.len()) && end.chars().all(is_plain) => {
            (stem, format!(".{end}"))
        }
        _ => (name, String::new()),
    };
    let stem: String = stem.chars().map(samba_uppercase).collect();
    let hash = stem.bytes().fold(0xa6b9_3095_u32, |hash, byte| {
        hash.wrapping_mul(0x0100_0193) ^ byte as i8 as u32
    });
    let mut hash = hash & 0x7fff_ffff;
    let mut digit = || {
        let digit = DIGITS[hash as usize % 36] as char;
        hash /= 36;
        digit
    };
    let last = digit();
    let digits: String = (prefix..6).map(|_| digit()).collect();
    let bytes = name.bytes().map(char::from);
    let first = bytes.chain(std::iter::repeat('_')).take(prefix);
    let first = first.map(|c| if is_plain(c) { c } else { '_' });
    let name: String = first
        .chain(digits.chars().rev())
        .chain(['~', last])
        .collect();
    (name + &extension).to_ascii_uppercase()
}

/// By the table of Samba, which leaves the letters that got an uppercase in a later Unicode. The
/// server cannot be asked instead: a search for the real name does not find a mangled one.
fn samba_uppercase(c: char) -> char {
    let is_known = matches!(u32::from(c),
        0..=0x17e | 0x183..=0x192 | 0x199 | 0x1a1..=0x1bd | 0x1c6..=0x1f5 | 0x1fb..=0x217
        | 0x253..=0x25b | 0x260 | 0x263 | 0x268..=0x269 | 0x26f | 0x272..=0x275 | 0x283 | 0x288
        | 0x28a..=0x28b | 0x292 | 0x3ac..=0x3ce | 0x3e3..=0x3ef | 0x430..=0x44f | 0x451..=0x45c
        | 0x45e..=0x481 | 0x491..=0x4c4 | 0x4c8 | 0x4cc | 0x4d1..=0x4eb | 0x4ef..=0x4f5 | 0x4f9
        | 0x561..=0x586 | 0x1e01..=0x1ef9 | 0x1f00..=0x1fe5 | 0x2170..=0x217f | 0x24d0..=0x24e9
        | 0xff41..=0xff5a);
    let upper = c.to_uppercase().next().unwrap_or(c);
    // Of the others, such as a letter with two lowercase forms, only this one is in the table.
    if c == 'ς' || is_known && upper.to_lowercase().eq([c]) {
        upper
    } else {
        c
    }
}

/// What the server tells about an open file or folder.
struct Opened {
    /// Its path in the share.
    name: String,
    id: Option<u64>,
    /// Only where [`SmbBackend::open_itself`] opens one.
    is_link: bool,
}

fn opened(handle: &ResourceHandle) -> smb::Result<Opened> {
    let info = handle.query_info::<FileAllInformation>()?;
    Ok(Opened {
        name: info.name.to_string().trim_start_matches('\\').to_owned(),
        id: known_id(info.internal.index_number),
        is_link: info.basic.file_attributes.reparse_point(),
    })
}

/// From what the server told when it opened `resource`, without another request.
fn version_of(resource: &Resource) -> smb::Result<EntryVersion> {
    let (kind, len) = match resource {
        Resource::File(file) => (EntryKind::File, file.get_len()?),
        _ => (EntryKind::Dir, 0),
    };
    let modified = handle_of(resource).modified();
    // A server without the time sends zero, which is in this year.
    Ok(EntryVersion {
        meta: EntryMeta { kind, len },
        modified: (modified.year() > 1601).then(|| modified.assume_utc().into()),
    })
}

/// An open file or folder that is closed when dropped: the `smb` client only closes handles on
/// request in its blocking mode, and a handle left open keeps the file locked on the server.
struct Handle(Option<Resource>);

impl Handle {
    fn resource(&self) -> &Resource {
        self.0.as_ref().expect("open until consumed")
    }

    fn with<T>(mut self, op: impl FnOnce(&Resource) -> smb::Result<T>) -> Result<T, BackendError> {
        let resource = self.0.take().expect("open until consumed");
        let result = op(&resource).map_err(smb_error);
        let closed = handle_of(&resource).close().map_err(smb_error);
        let value = result?;
        closed?;
        Ok(value)
    }

    fn into_dir(mut self) -> Result<Directory, BackendError> {
        match self.0.take().expect("open until consumed") {
            Resource::Directory(dir) => Ok(dir),
            other => {
                let _ = handle_of(&other).close();
                Err(io::Error::new(io::ErrorKind::NotADirectory, "not a folder").into())
            }
        }
    }

    fn into_file(mut self) -> Result<smb::File, BackendError> {
        match self.0.take().expect("open until consumed") {
            Resource::File(file) => Ok(file),
            other => {
                let _ = handle_of(&other).close();
                Err(io::Error::new(io::ErrorKind::IsADirectory, "not a file").into())
            }
        }
    }
}

fn handle_of(resource: &Resource) -> &ResourceHandle {
    match resource {
        Resource::File(file) => file,
        Resource::Directory(dir) => dir,
        Resource::Pipe(pipe) => pipe,
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        if let Some(resource) = self.0.take() {
            let _ = handle_of(&resource).close();
        }
    }
}

/// An open remote file as a blocking `Read` or `Write`, closed by a flush or when dropped.
struct SmbFile {
    file: Option<smb::File>,
    written: u64,
}

impl SmbFile {
    fn new(file: smb::File) -> Self {
        Self {
            file: Some(file),
            written: 0,
        }
    }

    fn file(&mut self) -> io::Result<&mut smb::File> {
        Ok(self.file.as_mut().ok_or(io::ErrorKind::BrokenPipe)?)
    }
}

impl Read for SmbFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.file()?.read(buf)
    }
}

impl Write for SmbFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let written = self.file()?.write(buf)?;
        self.written += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        let Some(file) = self.file.take() else {
            return Ok(());
        };
        let flushed = file.flush();
        let info = file.query_info::<FileStandardInformation>();
        let closed = file.close().map_err(smb_io_error);
        flushed.and(closed)?;
        check_written(self.written, info.ok().map(|info| info.end_of_file))
    }
}

impl Drop for SmbFile {
    fn drop(&mut self) {
        if let Some(file) = self.file.take() {
            let _ = file.close();
        }
    }
}

/// Random-access reader over an SMB file (`smb::File::seek` in 0.12.1 does not update its
/// internal cursor, so this wrapper tracks `pos` explicitly and calls `read_block`).
struct SmbSeekFile {
    file: Option<smb::File>,
    pos: u64,
    len: u64,
}

impl Read for SmbSeekFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let file = self.file.as_ref().expect("open until dropped");
        let n = file.read_block(buf, self.pos, None, false)?;
        self.pos = self.pos.saturating_add(n as u64);
        Ok(n)
    }
}

impl Seek for SmbSeekFile {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let target: i128 = match pos {
            SeekFrom::Start(offset) => i128::from(offset),
            SeekFrom::End(offset) => i128::from(self.len) + i128::from(offset),
            SeekFrom::Current(offset) => i128::from(self.pos) + i128::from(offset),
        };
        let next = u64::try_from(target)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid seek position"))?;
        self.pos = next;
        Ok(self.pos)
    }
}

impl Drop for SmbSeekFile {
    fn drop(&mut self) {
        if let Some(file) = self.file.take() {
            let _ = file.close();
        }
    }
}

/// Concurrent positional reader over an SMB file (`smb::File::read_block` takes `&self` and
/// multiplexes requests by `MessageId` over the single connection).
struct SmbRangeSource {
    file: Option<Arc<smb::File>>,
    len: u64,
}

impl SmbRangeSource {
    fn read_chunk_filling(file: &smb::File, offset: u64, dst: &mut [u8]) -> io::Result<usize> {
        let mut filled = 0usize;
        while filled < dst.len() {
            let n = file.read_block(
                &mut dst[filled..],
                offset.saturating_add(filled as u64),
                None,
                false,
            )?;
            if n == 0 {
                break;
            }
            filled += n;
        }
        Ok(filled)
    }

    fn read_chunk_with_retry(file: &smb::File, offset: u64, dst: &mut [u8]) -> io::Result<usize> {
        let mut last_err = match Self::read_chunk_filling(file, offset, dst) {
            Ok(n) => return Ok(n),
            Err(err) => err,
        };
        for attempt in 1..=SMB_CHUNK_RETRY_ATTEMPTS {
            std::thread::sleep(Duration::from_millis(100 * u64::from(attempt)));
            match Self::read_chunk_filling(file, offset, dst) {
                Ok(n) => return Ok(n),
                Err(err) => last_err = err,
            }
        }
        Err(last_err)
    }
}

impl RangeSource for SmbRangeSource {
    fn read_range(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let Some(file) = self.file.as_ref() else {
            return Err(io::Error::other("SmbRangeSource already closed"));
        };
        let want = if offset >= self.len {
            0
        } else {
            (buf.len() as u64).min(self.len - offset) as u32
        };
        if want == 0 {
            return Ok(0);
        }

        let chunks = split_range(offset, want, SMB_CONCURRENT_CHUNK_SIZE);
        let mut total = 0usize;

        for batch in chunks.chunks(SMB_MAX_CONCURRENT_CHUNKS) {
            if batch.len() == 1 {
                let (chunk_offset, chunk_len) = batch[0];
                let start_in_buf = (chunk_offset - offset) as usize;
                let end_in_buf = start_in_buf + chunk_len as usize;
                let n = Self::read_chunk_with_retry(
                    file,
                    chunk_offset,
                    &mut buf[start_in_buf..end_in_buf],
                )?;
                total += n;
                if n < chunk_len as usize {
                    break;
                }
                continue;
            }

            let mut slot_bufs: Vec<Vec<u8>> = batch
                .iter()
                .map(|&(_, len)| vec![0u8; len as usize])
                .collect();
            let results: Vec<io::Result<usize>> = std::thread::scope(|scope| {
                let handles: Vec<_> = batch
                    .iter()
                    .zip(slot_bufs.iter_mut())
                    .map(|(&(chunk_offset, _), slot)| {
                        scope.spawn(move || Self::read_chunk_with_retry(file, chunk_offset, slot))
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|h| {
                        h.join().unwrap_or_else(|_| {
                            Err(io::Error::other("SMB concurrent read worker panicked"))
                        })
                    })
                    .collect()
            });

            for ((chunk_offset, chunk_len), (slot, res)) in
                batch.iter().zip(slot_bufs.into_iter().zip(results))
            {
                let n = res?;
                let start_in_buf = (chunk_offset - offset) as usize;
                buf[start_in_buf..start_in_buf + n].copy_from_slice(&slot[..n]);
                total += n;
                if n < *chunk_len as usize {
                    return Ok(total);
                }
            }
        }

        Ok(total)
    }

    fn len(&self) -> Option<u64> {
        Some(self.len)
    }
}

impl Drop for SmbRangeSource {
    fn drop(&mut self) {
        if let Some(arc) = self.file.take() {
            if let Ok(file) = Arc::try_unwrap(arc) {
                let _ = file.close();
            }
        }
    }
}

impl Backend for SmbBackend {
    fn list(&self, location: &Location) -> Result<Listing, BackendError> {
        self.list_dir(location)
    }

    fn stat(&self, location: &Location) -> Result<EntryMeta, BackendError> {
        self.version(location).map(|version| version.meta)
    }

    fn version(&self, location: &Location) -> Result<EntryVersion, BackendError> {
        let access = FileAccessMask::new().with_file_read_attributes(true);
        self.open(location, &FileCreateArgs::make_open_existing(access))?
            .with(version_of)
    }

    fn open_read(&self, location: &Location) -> Result<Box<dyn Read + Send>, BackendError> {
        let access = FileAccessMask::new().with_generic_read(true);
        let file = self
            .open(location, &FileCreateArgs::make_open_existing(access))?
            .into_file()?;
        Ok(Box::new(SmbFile::new(file)))
    }

    fn open_read_seek(&self, location: &Location) -> Result<Box<dyn ReadSeek>, BackendError> {
        let access = FileAccessMask::new().with_generic_read(true);
        let file = self
            .open(location, &FileCreateArgs::make_open_existing(access))?
            .into_file()?;
        let len = file.get_len().map_err(smb_error)?;
        Ok(Box::new(SmbSeekFile {
            file: Some(file),
            pos: 0,
            len,
        }))
    }

    fn open_range_source(&self, location: &Location) -> Result<Box<dyn RangeSource>, BackendError> {
        let access = FileAccessMask::new().with_generic_read(true);
        let file = self
            .open(location, &FileCreateArgs::make_open_existing(access))?
            .into_file()?;
        let len = file.get_len().map_err(smb_error)?;
        Ok(Box::new(SmbRangeSource {
            file: Some(Arc::new(file)),
            len,
        }))
    }

    fn stat_modified(&self, location: &Location) -> Result<Option<SystemTime>, BackendError> {
        self.version(location).map(|version| version.modified)
    }

    /// The server resolves the symlinks on the way, so the id is that of the folder they lead to.
    fn folder_id(&self, location: &Location) -> Result<Option<FolderId>, BackendError> {
        let Some(share) = share_of(location.path()) else {
            return Ok(None);
        };
        let (index, created) = match self.index_and_creation(location) {
            Ok(Some(info)) => info,
            Ok(None) => return Ok(None),
            Err(BackendError::Io(err)) if err.kind() == io::ErrorKind::Unsupported => {
                return Ok(None);
            }
            Err(err) => return Err(err),
        };
        Ok(known_id(index).map(|index| FolderId {
            share: share.to_lowercase(),
            index,
            created,
        }))
    }

    fn open_write(&self, location: &Location) -> Result<Box<dyn Write + Send>, BackendError> {
        let args = FileCreateArgs::make_overwrite(
            FileAttributes::new(),
            CreateOptions::new().with_non_directory_file(true),
        );
        let file = self.open(location, &args)?.into_file()?;
        Ok(Box::new(SmbFile::new(file)))
    }

    fn create_write(&self, location: &Location) -> Result<Box<dyn Write + Send>, BackendError> {
        let args = FileCreateArgs::make_create_new(
            FileAttributes::new(),
            CreateOptions::new().with_non_directory_file(true),
        );
        let file = self.open(location, &args)?.into_file()?;
        Ok(Box::new(SmbFile::new(file)))
    }

    /// Renames within one share, replacing `to` when it is an existing file.
    fn rename(&self, from: &Location, to: &Location) -> Result<(), BackendError> {
        self.rename_over(from, to, true)
    }

    fn rename_new(&self, from: &Location, to: &Location) -> Result<(), BackendError> {
        self.rename_over(from, to, false)
    }

    fn create_dir(&self, location: &Location) -> Result<(), BackendError> {
        let args = FileCreateArgs::make_create_new(
            FileAttributes::new().with_directory(true),
            CreateOptions::new().with_directory_file(true),
        );
        self.open(location, &args)?.with(|_| Ok(()))
    }

    fn remove_dir(&self, location: &Location) -> Result<(), BackendError> {
        let options = CreateOptions::new().with_directory_file(true);
        self.delete_chosen(location, options, false)
    }

    fn remove_links(
        &self,
        folder: &Location,
        names: &[OsString],
    ) -> Result<Vec<OsString>, BackendError> {
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let parent = self.folder(folder).map_err(|err| stopped(folder, err))?;
        let mut removed = Vec::new();
        for name in names {
            let location = folder.join(name);
            let item = parent.item(&name.to_string_lossy());
            let is_link = match item {
                Some(item) if item.is_link => Ok(true),
                Some(item) if !item.is_dir => Ok(false),
                Some(item) => self
                    .real_folder(&folder.join(item.name.as_ref()), item, &parent, true)
                    .map(|real| real.is_none()),
                // A link to another link, which Samba leaves out of the listing but opens.
                None => match self.is_folder(&location) {
                    Ok(true) => Err(link_unknown(location.path()).into()),
                    is_folder => is_folder.map(|is_folder| !is_folder),
                },
            };
            if is_link.map_err(|err| stopped(&location, err))? {
                self.delete_chosen(&location, CreateOptions::new(), true)?;
                removed.push(name.clone());
            }
        }
        Ok(removed)
    }

    fn delete_permanently(
        &self,
        location: &Location,
        _confirmed: Confirmed,
    ) -> Result<(), BackendError> {
        match self.is_folder(location) {
            Ok(true) => {}
            Err(err) if !is_unopenable(&err) => return Err(stopped(location, err)),
            _ => return self.delete_chosen(location, CreateOptions::new(), false),
        }
        let (Some(dir), Some(name)) = (location.parent(), location.file_name()) else {
            return Err(BackendError::Unsupported);
        };
        let parent = self.folder(&dir).map_err(|err| stopped(location, err))?;
        let item = parent
            .item(&name.to_string_lossy())
            .ok_or_else(|| link_unknown(location.path()))?;
        let location = dir.join(item.name.as_ref());
        let node = self.node(&location, item, &parent, true)?;
        if let Node::Folder(tree) = &node {
            self.delete_links(&location, tree)?;
            self.delete_rest(&location, tree)?;
        }
        let is_link = matches!(node, Node::Link);
        self.delete_chosen(&location, CreateOptions::new(), is_link)
    }

    fn delete_unchanged(
        &self,
        location: &Location,
        version: &EntryVersion,
        _confirmed: Confirmed,
    ) -> Result<bool, BackendError> {
        self.delete_if(
            location,
            CreateOptions::new(),
            false,
            |opened| self.is_entry(opened, location),
            |handle| {
                let now = version_of(handle.resource()).map_err(smb_error)?;
                // A link that is opened itself has another size and time than what was copied.
                Ok(now == *version || !is_changed(self.version(location), version)?)
            },
        )
    }
}

/// Every server of the protocol parts a path at the backslash.
fn is_entry_name(name: &str) -> bool {
    is_single_name(name) && is_plain_name(name) && !name.contains('\\')
}

fn share_of(path: &Path) -> Option<&str> {
    path.components().find_map(|part| match part {
        Component::Normal(name) => name.to_str(),
        _ => None,
    })
}

/// The names in a remote path, as UTF-8 (SMB names are UTF-16 on the wire). Fails at one that the
/// server would take for more than a name, as a Unix system or server may give.
fn components(path: &Path) -> io::Result<Vec<String>> {
    path.components()
        .filter(|part| !matches!(part, Component::Prefix(_) | Component::RootDir))
        .map(|part| {
            let name = part.as_os_str().to_str();
            let name = name.ok_or_else(|| invalid("remote paths must be valid UTF-8"))?;
            // What follows a colon names a stream in the file, which no listing shows.
            if !is_entry_name(name) || name.contains(':') {
                let message = format!("{name:?} cannot be a name on an SMB server");
                return Err(invalid(&message));
            }
            Ok(name.to_owned())
        })
        .collect()
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.to_owned())
}

/// Errors while connecting: a refused logon becomes [`AuthenticationFailed`], and a reply the
/// client cannot parse at negotiation is an SMB1-only server (it answers with the `\xFFSMB`
/// header this client never asks for).
fn connect_error(profile: &ConnectionProfile, err: smb::Error) -> BackendError {
    if status_of(&err) == Some(Status::U32_LOGON_FAILURE) {
        return AuthenticationFailed::error(profile).into();
    }
    if matches!(
        err,
        smb::Error::BinRWError(_) | smb::Error::NegotiationError(_)
    ) {
        return io::Error::new(
            io::ErrorKind::Unsupported,
            format!(
                "{}:{} did not negotiate SMB 2 or newer; SMB1 is not supported",
                profile.host, profile.port
            ),
        )
        .into();
    }
    smb_error(err)
}

fn status_of(err: &smb::Error) -> Option<u32> {
    match err {
        smb::Error::UnexpectedMessageStatus(code) | smb::Error::ReceivedErrorMessage(code, _) => {
            Some(*code)
        }
        _ => None,
    }
}

/// Maps `smb` failures to the [`io::ErrorKind`]s the rest of the crate reasons about, so a lost
/// connection is seen by [`is_dropped_connection`](crate::is_dropped_connection).
fn smb_error(err: smb::Error) -> BackendError {
    smb_io_error(err).into()
}

fn smb_io_error(err: smb::Error) -> io::Error {
    use io::ErrorKind::*;
    let kind = match &err {
        smb::Error::IoError(io) => io.kind(),
        smb::Error::ConnectionStopped => NotConnected,
        smb::Error::TransportError(smb::transport::TransportError::Timeout(_)) => TimedOut,
        smb::Error::TransportError(smb::transport::TransportError::NotConnected) => NotConnected,
        smb::Error::TransportError(smb::transport::TransportError::IoError(io)) => io.kind(),
        smb::Error::MissingPermissions(_) => PermissionDenied,
        smb::Error::UnsupportedOperation(_) => Unsupported,
        _ => match status_of(&err) {
            Some(Status::U32_OBJECT_NAME_NOT_FOUND)
            | Some(Status::U32_OBJECT_PATH_NOT_FOUND)
            | Some(Status::U32_BAD_NETWORK_NAME)
            | Some(Status::U32_NO_SUCH_DEVICE) => NotFound,
            Some(Status::U32_ACCESS_DENIED)
            | Some(Status::U32_LOGON_FAILURE)
            | Some(Status::U32_USER_ACCOUNT_LOCKED_OUT) => PermissionDenied,
            Some(Status::U32_OBJECT_NAME_COLLISION) => AlreadyExists,
            Some(Status::U32_OBJECT_NAME_INVALID) => InvalidFilename,
            Some(Status::U32_DIRECTORY_NOT_EMPTY) => DirectoryNotEmpty,
            Some(Status::U32_FILE_IS_A_DIRECTORY) => IsADirectory,
            Some(Status::U32_SHARING_VIOLATION) => ResourceBusy,
            Some(Status::U32_IO_TIMEOUT) => TimedOut,
            Some(Status::U32_NETWORK_NAME_DELETED)
            | Some(Status::U32_USER_SESSION_DELETED)
            | Some(Status::U32_NETWORK_SESSION_EXPIRED) => ConnectionAborted,
            Some(Status::U32_NOT_SUPPORTED)
            | Some(Status::U32_NOT_IMPLEMENTED)
            | Some(STATUS_INVALID_INFO_CLASS) => Unsupported,
            _ => Other,
        },
    };
    io::Error::new(kind, err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_holds_only_names_that_stay_in_their_folder() {
        assert_eq!(
            components(Path::new("/s/a b/f")).unwrap(),
            ["s", "a b", "f"]
        );
        assert!(components(Path::new("/")).unwrap().is_empty());
        for path in ["/s/../keep", "/s/t/..", "/s/a:b"] {
            let err = components(Path::new(path)).unwrap_err().to_string();
            assert!(err.contains("cannot be a name on an SMB server"), "{err}");
        }
        #[cfg(unix)]
        for name in ["..\\..\\keep\\f", "a\\b", "\\f"] {
            let err = components(&Path::new("/s").join(name)).unwrap_err();
            assert!(err.to_string().contains(&format!("{name:?}")), "{err}");
        }
    }

    #[test]
    fn a_listed_name_with_a_separator_is_no_entry() {
        for name in ["..\\..\\f", "\\f", "a\\f", "../f", "/f", "a/", "..", ""] {
            assert!(!is_entry_name(name), "{name}");
        }
        for name in ["f", "...", ".f", "a b.txt", "N0TES~1"] {
            assert!(is_entry_name(name), "{name}");
        }
    }

    #[test]
    fn a_listed_name_is_told_from_the_name_of_something_else() {
        // As listed by Samba.
        for (real, listed) in [
            ("aux", "AHY9U3~9"),
            ("dot.", "DUZIB7~O"),
            ("sp ", "SD9T5K~C"),
            ("con.txt", "CSHOFG~F.TXT"),
            ("tab\tx", "TWG0TE~T"),
            ("a:b", "A4WTMA~A"),
            ("Notes: 2024.txt", "N0O8UQ~6.TXT"),
            ("é:x.TXTT", "_UYZVH~R"),
            ("Poșta S.R.L.", "P4VPQ0~F"),
            ("Φάκελος Α.Ε.", "_L23UC~V"),
            ("საბუთი ა.", "_O4XDT~V"),
        ] {
            assert_eq!(mangled(real, 1), listed);
            assert!(is_name_of(listed, real) && is_name_of(real, real));
        }
        for (real, listed) in [
            ("report", "l"),
            ("k.txt", "K.txt"),
            ("dot.", "ld"),
            ("dot.", "C74J14~U"),
            ("a:b", "l"),
            ("sub\\a:b", "A4WTMA~A"),
        ] {
            assert!(!is_name_of(listed, real), "{listed} {real}");
        }
    }

    #[test]
    fn the_share_is_the_first_component_of_the_path() {
        assert_eq!(share_of(Path::new("/photos/2026")), Some("photos"));
        assert_eq!(share_of(Path::new("photos")), Some("photos"));
        assert_eq!(share_of(Path::new("/")), None);
    }

    #[test]
    fn statuses_map_to_the_error_kinds_the_crate_reasons_about() {
        let kind = |code| match smb_error(smb::Error::UnexpectedMessageStatus(code)) {
            BackendError::Io(err) => err.kind(),
            BackendError::Unsupported => unreachable!(),
        };
        assert_eq!(
            kind(Status::U32_OBJECT_NAME_NOT_FOUND),
            io::ErrorKind::NotFound
        );
        assert_eq!(
            kind(Status::U32_OBJECT_NAME_COLLISION),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(
            kind(Status::U32_ACCESS_DENIED),
            io::ErrorKind::PermissionDenied
        );
        assert!(crate::is_dropped_connection(&BackendError::from(
            io::Error::from(kind(Status::U32_NETWORK_NAME_DELETED))
        )));
    }

    #[test]
    fn a_refused_logon_is_an_authentication_failure() {
        let profile = ConnectionProfile {
            id: "p".into(),
            name: "n".into(),
            protocol: Protocol::Smb,
            host: "h".into(),
            port: 445,
            user: "u".into(),
            start_path: "/share".into(),
            auth: crate::AuthMethod::Password,
            private_key_path: None,
            allow_insecure: false,
        };
        let err = connect_error(
            &profile,
            smb::Error::UnexpectedMessageStatus(Status::U32_LOGON_FAILURE),
        );
        assert!(err.authentication_failed().is_some());
    }
}
