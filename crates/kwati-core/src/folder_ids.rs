//! Recognises the folders of a transfer on a server that follows symlinks without telling their
//! real path, by the ids it gives to folders (see [`Backend::folder_id`]).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::PathBuf;
use std::time::SystemTime;

use crate::same_dir::{invalid, moved_onto_itself, on_one_server, replaces_holder};
use crate::{Backend, BackendError, ConflictPolicy, Location};

/// Two paths with the same id are one folder.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FolderId {
    /// The share, or whatever else `index` belongs to.
    pub share: String,
    pub index: u64,
    /// Tells apart the folders of two volumes within one share, such as the roots of two ZFS
    /// datasets, which have the same index.
    pub created: Option<SystemTime>,
}

/// The ids of one server, each read once. Where it gives none, every check passes and only the
/// comparison of the paths is left. An id that cannot be read is an error.
pub(crate) struct FolderIds<'a> {
    backend: &'a dyn Backend,
    known: RefCell<HashMap<Location, Option<FolderId>>>,
}

impl<'a> FolderIds<'a> {
    pub(crate) fn new(backend: &'a dyn Backend) -> Self {
        Self {
            backend,
            known: RefCell::default(),
        }
    }

    pub(crate) fn get(&self, folder: &Location) -> Result<Option<FolderId>, BackendError> {
        if let Some(known) = self.known.borrow().get(folder) {
            return Ok(known.clone());
        }
        let id = self.backend.folder_id(folder)?;
        self.known.borrow_mut().insert(folder.clone(), id.clone());
        Ok(id)
    }

    /// Whether `folder` leads to the same folder as when its id was first read. `None` when it had
    /// none.
    pub(crate) fn is_unchanged(&self, folder: &Location) -> Result<Option<bool>, BackendError> {
        let Some(known) = self.get(folder)? else {
            return Ok(None);
        };
        // Some servers make up the time of creation from others, which change as entries go.
        let now = self.backend.folder_id(folder)?;
        let is_same = |now: FolderId| now.share == known.share && now.index == known.index;
        Ok(Some(now.is_some_and(is_same)))
    }

    /// Whether `folder` is one of `ids`, which were all read in this transfer. The server denies
    /// access to a folder, not to a path, so one that it denies is none of them.
    fn is_one_of(
        &self,
        ids: &HashSet<FolderId>,
        folder: &Location,
    ) -> Result<Option<bool>, BackendError> {
        match self.get(folder) {
            Ok(id) => Ok(id.map(|id| ids.contains(&id))),
            Err(BackendError::Io(err))
                if matches!(
                    err.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
                ) =>
            {
                Ok(None)
            }
            Err(err) => Err(err),
        }
    }

    pub(crate) fn same_folder(&self, a: &Location, b: &Location) -> Result<bool, BackendError> {
        if !on_one_server(a, b) {
            return Ok(false);
        }
        let (a, b) = (self.get(a)?, self.get(b)?);
        Ok(a.is_some() && a == b)
    }

    fn of_source(&self, folders: &[Location]) -> Result<HashSet<FolderId>, BackendError> {
        let ids = folders
            .iter()
            .filter_map(|folder| self.get(folder).transpose());
        ids.collect()
    }

    /// Fails when copying a folder to `target`, in `dest_dir`, would write into that folder.
    /// `source` is the folder and those in it, each after the one that holds it.
    pub(crate) fn refuse_writing_into_source(
        &self,
        source: &[Location],
        dest_dir: &Location,
        target: &Location,
        policy: ConflictPolicy,
        removes_source: bool,
    ) -> Result<(), BackendError> {
        let Some(from) = source.first().filter(|from| on_one_server(from, target)) else {
            return Ok(());
        };
        let ids = self.of_source(source)?;
        if ids.is_empty() {
            return Ok(());
        }
        let mut above = Some(dest_dir.clone());
        while let Some(dir) = above {
            if self.is_one_of(&ids, &dir)? == Some(true) {
                return Err(invalid("a folder cannot go into itself").into());
            }
            above = dir.parent();
        }
        // Keep both renames the folder instead of merging it.
        if policy == ConflictPolicy::KeepBoth {
            return Ok(());
        }
        let mut merged = HashSet::new();
        for folder in source {
            let below = folder.path().strip_prefix(from.path());
            let below = below.expect("the folders are in the source").to_path_buf();
            if below.parent().is_some_and(|above| !merged.contains(above)) {
                continue;
            }
            let facing = below
                .iter()
                .fold(target.clone(), |dir, name| dir.join(name));
            match self.is_one_of(&ids, &facing)? {
                Some(true) if below == PathBuf::new() && self.same_folder(from, target)? => {
                    // A copy onto itself adds nothing.
                    return if removes_source {
                        Err(moved_onto_itself().into())
                    } else {
                        Ok(())
                    };
                }
                Some(true) => {
                    let message = "merging the folder would write into the folder itself";
                    return Err(invalid(message).into());
                }
                Some(false) => {
                    merged.insert(below);
                }
                None => {}
            }
        }
        Ok(())
    }

    /// Fails when deleting the folder `target` to replace it would also delete `from`, or when that
    /// cannot be told. `source` is as in [`Self::refuse_writing_into_source`], empty for a file.
    pub(crate) fn refuse_deleting(
        &self,
        target: &Location,
        from: &Location,
        source: &[Location],
    ) -> Result<(), BackendError> {
        if !on_one_server(from, target) {
            return Ok(());
        }
        let mut ids = self.of_source(source)?;
        if let Some(parent) = from.parent() {
            ids.extend(self.get(&parent)?);
        }
        if ids.is_empty() {
            return Ok(());
        }
        let mut seen = HashSet::new();
        let mut pending = vec![target.clone()];
        while let Some(dir) = pending.pop() {
            let id = self.get(&dir)?.ok_or_else(|| {
                invalid("the server does not tell whether the folder to replace contains the item")
            })?;
            if ids.contains(&id) {
                return Err(replaces_holder().into());
            }
            if seen.insert(id) {
                let listing = self.backend.list(&dir)?;
                let folders = listing.iter().filter(|entry| entry.is_dir());
                pending.extend(folders.map(|entry| dir.join(entry.name())));
            }
        }
        Ok(())
    }
}
