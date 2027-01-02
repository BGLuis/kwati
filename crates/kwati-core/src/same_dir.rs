//! Comparisons between folders that hold however their paths are spelled.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Component, Path, PathBuf};

use crate::folder_ids::FolderIds;
use crate::{Backend, BackendError, ConflictPolicy, Location};

/// Whether `a` and `b` are the same existing folder, even through symlinks or mounts.
#[cfg(unix)]
fn is_same_dir(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (a.metadata(), b.metadata()) {
        (Ok(a), Ok(b)) => a.is_dir() && (a.dev(), a.ino()) == (b.dev(), b.ino()),
        _ => false,
    }
}

#[cfg(not(unix))]
fn is_same_dir(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a.is_dir() && a == b,
        _ => false,
    }
}

fn parent_of(path: &Path) -> Option<&Path> {
    match path.parent() {
        Some(parent) if parent.as_os_str().is_empty() => Some(Path::new(".")),
        parent => parent,
    }
}

/// The path of `dir` below the folder `ancestor`, empty when they are the same folder.
pub(crate) fn path_below(dir: &Path, ancestor: &Path) -> Option<PathBuf> {
    let dir = dir.canonicalize().ok()?;
    let holder = dir.ancestors().find(|dir| is_same_dir(dir, ancestor))?;
    dir.strip_prefix(holder).ok().map(Path::to_path_buf)
}

/// Whether `dir` is the folder `ancestor` or somewhere below it.
fn is_within(dir: &Path, ancestor: &Path) -> bool {
    path_below(dir, ancestor).is_some()
}

/// `src` and `dest_dir` with paths that tell, compared as text, whether one holds the other. Only
/// two paths on one server change: `backend`, connected to it, resolves the symlinks when the
/// protocol can, and tells whether names that differ only in case are one entry. Fails when a path
/// still holds a `..`, because servers disagree on what that means after a symlink.
pub(crate) fn comparable(
    src: &Location,
    dest_dir: &Location,
    backend: &dyn Backend,
) -> Result<(Location, Location), BackendError> {
    let (Some(parent), Some(name)) = (src.parent(), src.file_name()) else {
        return Ok((src.clone(), dest_dir.clone()));
    };
    if !on_one_server(src, dest_dir) || parent == *dest_dir {
        return Ok((src.clone(), dest_dir.clone()));
    }
    let real = (real_path(&parent, backend)?, real_path(dest_dir, backend)?);
    let (parent, dest_dir) = match real {
        (Some(parent), Some(dest_dir)) => (parent, dest_dir),
        (None, None) => (parent, dest_dir.clone()),
        // A real path does not compare with a typed one.
        _ => return Err(invalid("the server tells only where one of the folders is").into()),
    };
    let goes_up = |dir: &Location| dir.path().components().any(|c| c == Component::ParentDir);
    if goes_up(&parent) || goes_up(&dest_dir) {
        return Err(invalid("a server path with \"..\" cannot be used here").into());
    }
    let src = parent.join(name);
    let dest_dir = spelled_like(&dest_dir, &src, backend)?;
    Ok((src, dest_dir))
}

pub(crate) fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

/// How many files are deleted, at most, before their folder is looked at again. They go by path, and
/// someone may put a link in the place of the folder.
pub(crate) const FILES_PER_CHECK: usize = 50;

/// For a link that could not be removed, which leaves what it leads to alone.
pub(crate) fn link_kept(path: &Path, reason: io::Error) -> io::Error {
    let path = path.display();
    let message = format!("{path} is a link that the server does not remove: {reason}");
    io::Error::new(reason.kind(), message)
}

pub(crate) fn link_unknown(path: &Path) -> io::Error {
    invalid(&format!(
        "the server does not tell whether {} is a folder or a link to one, so it was kept",
        path.display()
    ))
}

pub(crate) fn on_one_server(a: &Location, b: &Location) -> bool {
    matches!(
        (a, b),
        (Location::Remote { profile_id: a, .. }, Location::Remote { profile_id: b, .. }) if a == b
    )
}

fn real_path(location: &Location, backend: &dyn Backend) -> Result<Option<Location>, BackendError> {
    match backend.canonicalize(location) {
        Ok(real) => Ok(Some(real)),
        Err(err) if is_unsupported(&err) => Ok(None),
        Err(err) => Err(err),
    }
}

pub(crate) fn is_unsupported(err: &BackendError) -> bool {
    match err {
        BackendError::Unsupported => true,
        BackendError::Io(err) => err.kind() == io::ErrorKind::Unsupported,
    }
}

/// `location` with the names it shares with `model` spelled as they are there, when one of the two
/// holds the other. Names that differ only in case are the same unless their folder lists both.
fn spelled_like(
    location: &Location,
    model: &Location,
    backend: &dyn Backend,
) -> Result<Location, BackendError> {
    let Location::Remote { profile_id, path } = location else {
        return Ok(location.clone());
    };
    let pairs = || path.components().zip(model.path().components());
    let in_line =
        pairs().all(|(own, other)| same_ignoring_case(own.as_os_str(), other.as_os_str()));
    if !on_one_server(location, model) || !in_line {
        return Ok(location.clone());
    }
    let at = |path| Location::Remote {
        profile_id: profile_id.clone(),
        path,
    };
    let mut spelled = PathBuf::new();
    for (own, other) in pairs() {
        if own != other && lists_both(&at(spelled.clone()), own, other, backend)? {
            break;
        }
        spelled.push(other);
    }
    let shared = spelled.components().count();
    spelled.extend(path.components().skip(shared));
    Ok(at(spelled))
}

fn lists_both(
    dir: &Location,
    a: Component,
    b: Component,
    backend: &dyn Backend,
) -> Result<bool, BackendError> {
    let names = names_in(dir, backend)?;
    let lists = |name: Component| names.iter().any(|listed| listed == name.as_os_str());
    Ok(lists(a) && lists(b))
}

fn names_in(dir: &Location, backend: &dyn Backend) -> Result<Vec<OsString>, BackendError> {
    match backend.list(dir) {
        Ok(listing) => Ok(listing.into_iter().map(|entry| entry.name).collect()),
        // The root of an SMB server holds the shares, whose names ignore case.
        Err(err) if is_unsupported(&err) => Ok(Vec::new()),
        Err(err) => Err(err),
    }
}

fn same_ignoring_case(a: &OsStr, b: &OsStr) -> bool {
    a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}

/// The path of `src` below the folder `target`, empty when they are the same. Both have to be
/// [`comparable`]. The names are those that the server lists, because FTP finds an entry by its
/// exact name even where the server ignores case.
pub(crate) fn remote_path_below(
    src: &Location,
    target: &Location,
    backend: &dyn Backend,
) -> Result<Option<PathBuf>, BackendError> {
    if !on_one_server(src, target) {
        return Ok(None);
    }
    let mut dir = spelled_like(target, src, backend)?;
    let Ok(below) = src.path().strip_prefix(dir.path()) else {
        return Ok(None);
    };
    let mut listed = PathBuf::new();
    for name in below {
        let names = names_in(&dir, backend)?;
        let name = if names.iter().any(|listed| listed == name) {
            name
        } else {
            let same = names.iter().find(|listed| same_ignoring_case(listed, name));
            same.map_or(name, OsString::as_os_str)
        };
        dir = dir.join(name);
        listed.push(name);
    }
    Ok(Some(listed))
}

/// Tells which entries `dir` already holds under their names, so moving them there changes nothing.
///
/// A server is asked once per folder the entries come from, so keep one of these for a whole
/// selection and use it off the UI thread.
pub struct AlreadyIn<'a> {
    dir: &'a Location,
    backend: &'a dyn Backend,
    ids: FolderIds<'a>,
    remote_folders: HashMap<Location, bool>,
}

impl<'a> AlreadyIn<'a> {
    /// `backend` is the one that holds `dir`.
    pub fn new(dir: &'a Location, backend: &'a dyn Backend) -> Self {
        Self {
            dir,
            backend,
            ids: FolderIds::new(backend),
            remote_folders: HashMap::new(),
        }
    }

    pub fn holds(&mut self, entry: &Location) -> Result<bool, BackendError> {
        let folder = match entry.parent() {
            Some(folder) if on_one_server(entry, self.dir) => folder,
            _ => return Ok(is_already_in(entry, self.dir)),
        };
        if let Some(held) = self.remote_folders.get(&folder) {
            return Ok(*held);
        }
        let (real_entry, real_dir) = comparable(entry, self.dir, self.backend)?;
        let held =
            is_already_in(&real_entry, &real_dir) || self.ids.same_folder(&folder, self.dir)?;
        self.remote_folders.insert(folder, held);
        Ok(held)
    }
}

/// Whether `entry` is already what `dir` holds under its name, so moving it there changes nothing.
/// Remote paths have to be [`comparable`].
pub(crate) fn is_already_in(entry: &Location, dir: &Location) -> bool {
    match (entry, dir) {
        (Location::Local(entry), Location::Local(dir)) => is_local_already_in(entry, dir),
        _ => entry.parent().as_ref() == Some(dir),
    }
}

pub(crate) fn is_local_already_in(entry: &Path, dir: &Path) -> bool {
    if parent_of(entry).is_some_and(|parent| is_same_dir(parent, dir)) {
        return true;
    }
    // A folder can also be mounted at the target.
    entry.file_name().is_some_and(|name| {
        let target = dir.join(name);
        !entry.is_symlink() && !target.is_symlink() && is_same_dir(entry, &target)
    })
}

/// Fails when `src` is a folder and `dest_dir` is that folder or inside it.
pub(crate) fn refuse_into_itself(src: &Location, dest_dir: &Location) -> io::Result<()> {
    let into_itself = match (src, dest_dir) {
        (Location::Local(src), Location::Local(dest_dir)) => {
            src.symlink_metadata()?.is_dir() && is_within(dest_dir, src)
        }
        (
            Location::Remote { profile_id, path },
            Location::Remote {
                profile_id: dest_profile,
                path: dest_path,
            },
        ) => profile_id == dest_profile && dest_path.starts_with(path),
        _ => false,
    };
    if into_itself {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a folder cannot go into itself",
        ));
    }
    Ok(())
}

/// Fails when deleting the folder `target` to replace it would also delete `src`.
pub(crate) fn refuse_replacing_holder(src: &Location, target: &Location) -> io::Result<()> {
    let holds_src = match (src, target) {
        (Location::Local(src), Location::Local(target)) => {
            parent_of(src).is_some_and(|parent| is_within(parent, target))
        }
        (
            Location::Remote { profile_id, path },
            Location::Remote {
                profile_id: target_profile,
                path: target_path,
            },
        ) => profile_id == target_profile && path.starts_with(target_path),
        _ => false,
    };
    if holds_src {
        return Err(replaces_holder());
    }
    Ok(())
}

pub(crate) fn moved_onto_itself() -> io::Error {
    invalid("the item is already there under another path, so it was kept")
}

pub(crate) fn replaces_holder() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "the folder to replace contains the item itself",
    )
}

/// Fails when merging the folder `src` into the folder `target` would reach `src` itself: `target`
/// holds `src` at the path `below`, and `src` holds that same relative path again. A folder there
/// would be merged into `src`, and a file on the way would, under `Replace`, replace a folder that
/// holds `src`.
///
/// `is_dir` tells whether a location is a folder, without following symlinks, or `None` when the
/// transfer finds nothing to write there.
pub(crate) fn refuse_merging_into_source<E: From<io::Error>>(
    src: &Location,
    target: &Location,
    below: Option<PathBuf>,
    policy: ConflictPolicy,
    is_dir: impl Fn(&Location) -> Result<Option<bool>, E>,
) -> Result<(), E> {
    // Keep both renames the folder instead of merging it.
    if policy == ConflictPolicy::KeepBoth {
        return Ok(());
    }
    let Some(below) = below.filter(|below| !below.as_os_str().is_empty()) else {
        return Ok(());
    };
    if is_dir(src)? != Some(true) || is_dir(target)? != Some(true) {
        return Ok(());
    }
    let mut inner = src.clone();
    for name in &below {
        inner = inner.join(name);
        match is_dir(&inner)? {
            Some(true) => {}
            Some(false) if policy == ConflictPolicy::Replace => {
                return Err(replaces_holder().into());
            }
            _ => return Ok(()),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        "merging the folder would write into the folder itself",
    )
    .into())
}
