//! Tells what a copy put in the folders of the target from what others did, whatever the file system
//! or the server there makes of the names.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::Path;
use std::time::SystemTime;

/// Where an entry goes.
pub(crate) struct Target<P> {
    pub(crate) path: P,
    /// The path that `path` is a free name for, or `path` itself.
    pub(crate) wanted: P,
    pub(crate) found: Found,
}

/// What was at the path that an entry goes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Found {
    Nothing,
    /// A folder that the job merges into.
    Folder,
    /// A file or link that the finished file is to replace.
    File,
    /// Something that was deleted to make room for what the job makes there.
    Removed,
}

impl Found {
    pub(crate) fn existed(self) -> bool {
        self != Found::Nothing
    }
}

impl<P: Clone> Target<P> {
    pub(crate) fn at(wanted: P) -> Self {
        Self {
            path: wanted.clone(),
            wanted,
            found: Found::Nothing,
        }
    }
}

/// What is known of an entry besides its name.
#[derive(Clone, Copy, Default)]
pub(crate) struct Identity {
    /// Device and inode.
    inode: Option<(u64, u64)>,
    version: Option<(u64, Option<SystemTime>)>,
}

impl Identity {
    pub(crate) fn of(meta: &fs::Metadata) -> Self {
        #[cfg(unix)]
        let inode = {
            use std::os::unix::fs::MetadataExt;

            Some((meta.dev(), meta.ino()))
        };
        #[cfg(not(unix))]
        let inode = None;
        let modified = meta.modified().ok();
        Self {
            inode,
            version: modified.map(|modified| (meta.len(), Some(modified))),
        }
    }

    /// Others may have taken the entry away already, which is no reason to undo the job.
    pub(crate) fn of_entry(path: &Path) -> Self {
        let meta = fs::symlink_metadata(path);
        meta.as_ref().map(Self::of).unwrap_or_default()
    }

    /// For a file on a server, which does not tell more without another request.
    pub(crate) fn of_length(len: u64) -> Self {
        Self {
            inode: None,
            version: Some((len, None)),
        }
    }
}

/// What tells that an entry is one that the job wrote, whatever name leads to it. Any is enough: some
/// file systems (FAT, FUSE) give an entry another inode later or under another spelling, some
/// servers change the modification time afterwards, and names have more forms than letter case.
#[derive(PartialEq, Eq, Hash)]
enum Trace {
    Name(String),
    Inode(u64, u64),
    Version(u64, Option<SystemTime>),
}

fn traces(name: &OsStr, entry: Identity) -> impl Iterator<Item = Trace> {
    let inode = entry.inode.map(|(dev, ino)| Trace::Inode(dev, ino));
    let version = entry.version.map(|(len, time)| Trace::Version(len, time));
    let name = Trace::Name(without_case(name));
    [Some(name), inode, version].into_iter().flatten()
}

fn without_case(name: &OsStr) -> String {
    name.to_string_lossy().to_lowercase()
}

/// The folders in the target, by index. The first is the one that receives the entry, then come
/// those that the job created or merged into.
pub(crate) struct Arrivals {
    folders: Vec<Folder>,
    by_inode: HashMap<(u64, u64), usize>,
}

impl Arrivals {
    pub(crate) const RECEIVER: usize = 0;

    pub(crate) fn new() -> Self {
        Self {
            folders: vec![Folder::default()],
            by_inode: HashMap::new(),
        }
    }

    /// Whether the job put there the file or link that `name` leads to in the folder `parent`.
    pub(crate) fn has_written(&self, parent: usize, name: &OsStr, entry: Identity) -> bool {
        self.folders[parent].has_written(name, entry)
    }

    /// `existed` tells whether the job took the place of something.
    pub(crate) fn note_written(
        &mut self,
        parent: usize,
        name: &OsStr,
        entry: Identity,
        existed: bool,
    ) {
        self.folders[parent].note_written(name, entry, existed);
    }

    /// The folder `name` in `parent`, if the job created it or merged into it, under any spelling.
    pub(crate) fn known_folder(
        &self,
        parent: usize,
        name: &OsStr,
        entry: Identity,
    ) -> Option<usize> {
        let by_inode = entry.inode.and_then(|inode| self.by_inode.get(&inode));
        by_inode.copied().or_else(|| {
            let parent = &self.folders[parent];
            parent.folder(name)
        })
    }

    /// Whether the job may have created the folder that exists as `name` in `parent`, or merged into
    /// it. Unlike [`Arrivals::known_folder`], doubt counts.
    pub(crate) fn may_have_folder(&self, parent: usize, name: &OsStr, entry: Identity) -> bool {
        let holder = &self.folders[parent];
        self.known_folder(parent, name, entry).is_some()
            || entry.inode.is_none() && (holder.is_unsure || holder.may_have_made(name))
    }

    /// Whether the job may have put there what has `name` according to the server, which lists it
    /// under another: some tell one letter case or form from another only in their listings.
    pub(crate) fn may_have_taken(&self, parent: usize, name: &OsStr) -> bool {
        let unknown = Identity::default();
        let is_old = self.folders[parent].lists_alike(name);
        self.has_written(parent, name, unknown)
            || self.may_have_folder(parent, name, unknown)
            || !is_old && !self.folders[parent].written.is_empty()
    }

    /// Adds a folder that is not known yet and gives its index. `listed` holds the names in it
    /// before, if the job merges into it.
    pub(crate) fn add_folder(
        &mut self,
        parent: usize,
        name: &OsStr,
        entry: Identity,
        found: Found,
        listed: Vec<OsString>,
    ) -> usize {
        let index = self.folders.len();
        let holder = &mut self.folders[parent];
        let is_unsure = found == Found::Folder
            && (holder.is_unsure || entry.inode.is_none() && holder.may_have_made(name));
        holder.note_folder(name, index, found.existed());
        let mut folder = Folder::of(listed);
        folder.is_unsure = is_unsure;
        self.folders.push(folder);
        if let Some(inode) = entry.inode {
            self.by_inode.insert(inode, index);
        }
        index
    }
}

/// A folder in the target, to tell what the job wrote there from what others did.
#[derive(Default)]
struct Folder {
    /// The names it listed before the job wrote there, by the name in lower case, less those whose
    /// entry the job took the place of. Two names that it listed are never one entry.
    listed: HashMap<String, Vec<OsString>>,
    /// The files and links that the job put there.
    written: HashSet<Trace>,
    /// Those of `written` that took the place of an entry that is still in `listed`, under a name
    /// that differs in more than letter case.
    written_to_listed: HashSet<Trace>,
    /// The folders in it that the job created or merged into, as indexes of [`Arrivals::folders`].
    folders: HashMap<String, usize>,
    /// Those of `folders` that are still in `listed` in the same way.
    listed_folders: HashMap<String, usize>,
    /// Whether it may be another of the folders under a name that differs in more than letter case,
    /// so that anything in it may be from the job.
    is_unsure: bool,
}

impl Folder {
    fn of(names: Vec<OsString>) -> Self {
        let mut folder = Self::default();
        for name in names {
            let alike = folder.listed.entry(without_case(&name)).or_default();
            alike.push(name);
        }
        folder
    }

    fn lists(&self, name: &OsStr) -> bool {
        let alike = self.listed.get(&without_case(name));
        alike.is_some_and(|alike| alike.iter().any(|listed| listed == name))
    }

    fn lists_alike(&self, name: &OsStr) -> bool {
        let alike = self.listed.get(&without_case(name));
        alike.is_some_and(|alike| !alike.is_empty())
    }

    /// Whether the folder that exists as `name` may be one of those in `folders`. One that was
    /// listed can only be if the job merged into a folder that it did not find in the listing.
    fn may_have_made(&self, name: &OsStr) -> bool {
        if self.lists_alike(name) {
            !self.listed_folders.is_empty()
        } else {
            !self.folders.is_empty()
        }
    }

    /// Notes that the job takes the place of what `name` led to, if that `existed`. Returns whether
    /// it is still listed, under a name that differs in more than letter case.
    fn take(&mut self, name: &OsStr, existed: bool) -> bool {
        match self.listed.get_mut(&without_case(name)) {
            Some(alike) if alike.iter().any(|listed| listed == name) => {
                alike.retain(|listed| listed != name);
                false
            }
            _ if !existed => false,
            Some(alike) if !alike.is_empty() => {
                alike.clear();
                false
            }
            _ => true,
        }
    }

    fn has_written(&self, name: &OsStr, entry: Identity) -> bool {
        if self.is_unsure {
            return true;
        }
        let mut traces = traces(name, entry);
        if self.lists(name) {
            // Someone else may have deleted the listed entry since, and only the inode tells that.
            return traces.any(|trace| {
                let is_inode = matches!(trace, Trace::Inode(..));
                self.written_to_listed.contains(&trace) || is_inode && self.written.contains(&trace)
            });
        }
        // Times may be coarse or missing, so they do not count when the name leads to an old entry.
        let is_old = self.lists_alike(name);
        traces.any(|trace| {
            let counts = !is_old || !matches!(trace, Trace::Version(..));
            self.written_to_listed.contains(&trace) || counts && self.written.contains(&trace)
        })
    }

    fn note_written(&mut self, name: &OsStr, entry: Identity, existed: bool) {
        self.written.extend(traces(name, entry));
        if self.take(name, existed) {
            self.written_to_listed.extend(traces(name, entry));
        }
    }

    fn folder(&self, name: &OsStr) -> Option<usize> {
        let candidates = if self.lists(name) {
            &self.listed_folders
        } else {
            &self.folders
        };
        candidates.get(&without_case(name)).copied()
    }

    fn note_folder(&mut self, name: &OsStr, index: usize, existed: bool) {
        self.folders.insert(without_case(name), index);
        if self.take(name, existed) {
            self.listed_folders.insert(without_case(name), index);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn test_dir(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("kwati_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir(&path).unwrap();
        path
    }

    fn create(path: &Path, content: &str, modified: SystemTime) -> fs::Metadata {
        fs::write(path, content).unwrap();
        let file = fs::File::options().write(true).open(path).unwrap();
        file.set_modified(modified).unwrap();
        fs::symlink_metadata(path).unwrap()
    }

    fn folder_of(names: &[&str]) -> Folder {
        Folder::of(names.iter().map(OsString::from).collect())
    }

    /// Each file shares one thing with the one that was written, which is all that some file
    /// systems leave to go by.
    #[test]
    fn a_written_file_is_known_by_name_inode_or_version() {
        let dir = test_dir("known_by");
        let time = |seconds| SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(seconds);
        let written = create(&dir.join("written"), "content", time(1_000));
        let other = create(&dir.join("other"), "other content", time(2_000));
        let same_version = create(&dir.join("version"), "CONTENT", time(1_000));
        #[cfg(unix)]
        let same_inode = create(&dir.join("written"), "longer content", time(3_000));
        fs::remove_dir_all(&dir).unwrap();
        let mut folder = Folder::default();
        folder.note_written("Name".as_ref(), Identity::of(&written), false);

        assert!(folder.has_written("nAME".as_ref(), Identity::of(&other)));
        assert!(folder.has_written("free".as_ref(), Identity::of(&same_version)));
        #[cfg(unix)]
        assert!(folder.has_written("free".as_ref(), Identity::of(&same_inode)));
        assert!(!folder.has_written("free".as_ref(), Identity::of(&other)));
    }

    #[test]
    fn a_listed_name_is_written_only_by_itself_or_under_an_unlisted_one() {
        let dir = test_dir("listed_names");
        // They all have one length and time, as on a file system without times.
        let create = |name| create(&dir.join(name), "", SystemTime::UNIX_EPOCH);
        let [old, ..] = ["a", "b", "c"].map(create);
        let mut folder = folder_of(&["a", "b", "c"]);
        let new = create("new");
        fs::remove_dir_all(&dir).unwrap();

        folder.note_written("new".as_ref(), Identity::of(&new), false);
        folder.note_written("a".as_ref(), Identity::of(&new), true);
        assert!(folder.has_written("a".as_ref(), Identity::of(&old)));
        assert!(!folder.has_written("b".as_ref(), Identity::of(&old)));
        assert!(!folder.has_written("B".as_ref(), Identity::of(&old)));

        folder.note_written("C".as_ref(), Identity::of(&new), true);
        assert!(folder.has_written("c".as_ref(), Identity::of(&old)));
        assert!(!folder.has_written("b".as_ref(), Identity::of(&old)));

        folder.note_written("another form of b".as_ref(), Identity::of(&new), true);
        assert!(folder.has_written("b".as_ref(), Identity::of(&old)));
        assert!(folder.has_written("B".as_ref(), Identity::of(&old)));
    }

    #[cfg(unix)]
    #[test]
    fn a_listed_name_whose_entry_was_deleted_may_lead_to_a_written_file() {
        let dir = test_dir("deleted_entry");
        let old = create(&dir.join("a"), "", SystemTime::UNIX_EPOCH);
        let mut folder = folder_of(&["a"]);
        let new = create(&dir.join("new"), "", SystemTime::UNIX_EPOCH);
        fs::remove_dir_all(&dir).unwrap();

        folder.note_written("A".as_ref(), Identity::of(&new), false);
        assert!(folder.has_written("a".as_ref(), Identity::of(&new)));
        assert!(!folder.has_written("a".as_ref(), Identity::of(&old)));
    }

    #[test]
    fn a_folder_is_known_by_a_name_that_differs_in_case_unless_both_are_listed() {
        let mut folder = folder_of(&["a"]);

        folder.note_folder("A".as_ref(), 1, false);
        assert_eq!(folder.folder("a".as_ref()), None);

        folder.note_folder("A".as_ref(), 1, true);
        assert_eq!(folder.folder("a".as_ref()), Some(1));
    }

    #[test]
    fn a_listed_folder_is_in_doubt_only_after_a_merge_into_one_that_is_not_listed() {
        let mut folder = folder_of(&["a", "b", "c"]);

        folder.note_folder("a".as_ref(), 1, true);
        folder.note_folder("B".as_ref(), 2, true);
        folder.note_folder("new".as_ref(), 3, false);
        assert!(!folder.may_have_made("c".as_ref()));

        folder.note_folder("another form of c".as_ref(), 4, true);
        assert!(folder.may_have_made("c".as_ref()));
    }

    #[test]
    fn an_unknown_folder_without_an_inode_may_be_one_that_was_filled() {
        let mut arrivals = Arrivals::new();
        let none = Identity::default();
        let add = |arrivals: &mut Arrivals, parent, name: &str, listed: &[&str]| {
            let found = match listed {
                [] => Found::Nothing,
                _ => Found::Folder,
            };
            let listed = listed.iter().map(OsString::from).collect();
            arrivals.add_folder(parent, name.as_ref(), none, found, listed)
        };
        let file = Identity::of_length(1);
        let root = add(&mut arrivals, 0, "root", &["old"]);
        let first = add(&mut arrivals, root, "other", &[]);
        let listed = add(&mut arrivals, root, "OLD", &["f", "sub"]);
        let unlisted = add(&mut arrivals, root, "one form", &["f", "sub"]);
        let inner = add(&mut arrivals, unlisted, "sub", &["f"]);

        for (folder, expected) in [
            (first, false),
            (listed, false),
            (unlisted, true),
            (inner, true),
        ] {
            assert_eq!(arrivals.has_written(folder, "f".as_ref(), file), expected);
        }
    }
}
