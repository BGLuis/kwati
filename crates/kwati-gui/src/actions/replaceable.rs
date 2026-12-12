//! Which targets a transfer may replace (#132).
//!
//! The policy the user chose is about what was in the destination before the job. Sources selected
//! across folders can also clash with each other, and no source may be lost to another one.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

use kwati_core::{Backend, ConflictPolicy, Location};

use super::operations::backend_exists;

pub(super) struct Replaceable {
    sources: Vec<Source>,
    /// How many sources each entry is or holds.
    sources_in: HashMap<EntryId, usize>,
    replaced: HashSet<EntryId>,
}

struct Source {
    /// Whether the target was there before the job.
    target_existed: bool,
    ids: Vec<EntryId>,
    folders: Rc<HashSet<EntryId>>,
}

impl Source {
    fn is_in(&self, id: &EntryId) -> bool {
        self.ids.contains(id) || self.folders.contains(id)
    }
}

impl Replaceable {
    /// Once `cancel` is set the checks stop, and the result must not be used.
    pub(super) fn new(
        sources: &[Location],
        dest_dir: &Location,
        dst_backend: &dyn Backend,
        cancel: &AtomicBool,
    ) -> Self {
        let mut folders_of_parent = HashMap::new();
        let mut sources_in: HashMap<EntryId, usize> = HashMap::new();
        let sources = sources
            .iter()
            .take_while(|_| !cancel.load(Ordering::Relaxed))
            .map(|src| {
                let target = src.file_name().map(|name| dest_dir.join(name));
                let parent = src.parent();
                let folders: &Rc<HashSet<EntryId>> = folders_of_parent
                    .entry(parent.clone())
                    .or_insert_with(|| Rc::new(parent.map(folder_ids).unwrap_or_default()));
                let source = Source {
                    target_existed: target
                        .is_some_and(|target| backend_exists(dst_backend, &target).unwrap_or(true)),
                    ids: entry_ids(src),
                    folders: folders.clone(),
                };
                for id in source.ids.iter().chain(source.folders.iter()) {
                    *sources_in.entry(id.clone()).or_default() += 1;
                }
                source
            })
            .collect();
        Self {
            sources,
            sources_in,
            replaced: HashSet::new(),
        }
    }

    /// The policy for the source at `index`. `KeepBoth` is a plain copy when the name is free.
    pub(super) fn policy_for(
        &self,
        index: usize,
        target: &Location,
        chosen: ConflictPolicy,
    ) -> ConflictPolicy {
        let source = &self.sources[index];
        if !source.target_existed {
            return ConflictPolicy::KeepBoth;
        }
        let must_stay = |id: &EntryId| {
            let sources = self.sources_in.get(id).copied().unwrap_or(0);
            self.replaced.contains(id) || sources > usize::from(source.is_in(id))
        };
        if chosen == ConflictPolicy::Replace && entry_ids(target).iter().any(must_stay) {
            return ConflictPolicy::KeepBoth;
        }
        chosen
    }

    pub(super) fn mark_replaced(&mut self, target: &Location) {
        self.replaced.extend(entry_ids(target));
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum EntryId {
    Path(Location),
    #[cfg(unix)]
    Inode(u64, u64),
}

/// Identifies `entry` under any of its names: file systems that ignore case or Unicode
/// normalization open one entry by several. Servers are assumed to ignore case.
fn entry_ids(entry: &Location) -> Vec<EntryId> {
    match entry {
        Location::Local(path) => {
            let mut ids = vec![EntryId::Path(entry.clone())];
            ids.extend(local_entry_id(path));
            ids
        }
        Location::Remote { profile_id, path } => vec![EntryId::Path(Location::Remote {
            profile_id: profile_id.clone(),
            path: path.to_string_lossy().to_lowercase().into(),
        })],
    }
}

/// Identifies `folder` and every folder above it.
fn folder_ids(folder: Location) -> HashSet<EntryId> {
    // A symlink on the way would hide the folders that really hold it.
    let folder = match folder {
        Location::Local(path) => Location::Local(path.canonicalize().unwrap_or(path)),
        remote => remote,
    };
    std::iter::successors(Some(folder), Location::parent)
        .flat_map(|folder| entry_ids(&folder))
        .collect()
}

#[cfg(unix)]
fn local_entry_id(path: &Path) -> Option<EntryId> {
    use std::os::unix::fs::MetadataExt as _;
    let meta = path.symlink_metadata().ok()?;
    Some(EntryId::Inode(meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn local_entry_id(path: &Path) -> Option<EntryId> {
    if path.is_symlink() {
        return None;
    }
    let path = path.canonicalize().ok()?;
    Some(EntryId::Path(Location::Local(path)))
}
