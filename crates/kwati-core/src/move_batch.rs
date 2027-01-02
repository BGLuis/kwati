use std::collections::HashSet;
use std::io;
use std::path::Path;

use crate::copy::{Disk, Syncs};
use crate::transfer::refuse_changed;
use crate::{
    move_entry, rename_noreplace, transfer, Backend, BackendError, CopyOptions, CopyOutcome,
    Location, Progress, Transferred,
};

/// Moves of several entries, which are put on the disk together before the first source is removed.
/// To sync each of many small files takes most of the time of moving them.
///
/// The sources stay until [`MoveBatch::finish`], which is also needed after an error or a cancel,
/// for the entries before. Without it they are left in both places.
pub struct MoveBatch<'a> {
    syncs: Syncs,
    copied: Vec<Copied<'a>>,
    /// The entries in `copied`, and the folders that hold one.
    entries: HashSet<Location>,
    holders: HashSet<Location>,
}

enum Copied<'a> {
    Local(move_entry::Copied),
    Listed(transfer::Copied<'a>),
}

impl<'a> MoveBatch<'a> {
    /// A batch for the number of `entries` given.
    pub fn new(entries: usize) -> Self {
        Self::on(entries, Disk::REAL)
    }

    fn on(entries: usize, disk: Disk) -> Self {
        Self {
            syncs: Syncs::new(disk, entries > 1),
            copied: Vec::new(),
            entries: HashSet::new(),
            holders: HashSet::new(),
        }
    }

    /// As [`crate::move_entry`], except that `src` may stay until the end of the batch.
    pub fn move_entry(
        &mut self,
        src: &Path,
        dest_dir: &Path,
        options: &CopyOptions,
        on_progress: &mut dyn FnMut(Progress),
    ) -> Result<Transferred, BackendError> {
        let location = Location::from(src);
        self.finish_related(&location)?;
        let rename = &rename_noreplace;
        let syncs = &mut self.syncs;
        let (moved, copied) =
            move_entry::copy_to_move(src, dest_dir, options, on_progress, rename, syncs)?;
        if let Some(copied) = copied {
            self.add(location, Copied::Local(copied));
        }
        Ok(moved)
    }

    /// As [`crate::move_between`], except that `from` may stay until the end of the batch.
    pub fn move_between(
        &mut self,
        src: &'a dyn Backend,
        from: &Location,
        dst: &dyn Backend,
        dest_dir: &Location,
        options: &CopyOptions,
        on_progress: &mut dyn FnMut(Progress),
    ) -> Result<CopyOutcome, BackendError> {
        // A server is not told to sync, so there is nothing to wait for.
        if matches!(dest_dir, Location::Remote { .. }) {
            return crate::move_between(src, from, dst, dest_dir, options, on_progress);
        }
        self.finish_related(from)?;
        let syncs = &mut self.syncs;
        let (outcome, copied) =
            transfer::copy_to_move(src, from, dst, dest_dir, options, on_progress, syncs)?;
        if let Some(copied) = copied {
            self.add(from.clone(), Copied::Listed(copied));
        }
        Ok(outcome)
    }

    /// Syncs the copies and removes the sources. When the disk reports an error, all of them stay,
    /// and so do the copies. A source that cannot be removed does not stop the others.
    pub fn finish(&mut self) -> Result<(), BackendError> {
        self.entries.clear();
        self.holders.clear();
        let copied = std::mem::take(&mut self.copied);
        if copied.is_empty() {
            return Ok(());
        }
        if self.syncs.is_shared {
            self.syncs.finish().map_err(|err| {
                let message = format!("{err}; the items were kept where they were too");
                io::Error::new(err.kind(), message)
            })?;
        }
        let mut kept = Vec::new();
        let mut result = Ok(());
        for source in copied {
            let removed = match source {
                Copied::Local(source) => source.remove_source().map_err(BackendError::from),
                Copied::Listed(source) => source.remove_source(&mut kept),
            };
            result = result.and(removed);
        }
        result.and(refuse_changed(&kept))
    }

    fn add(&mut self, location: Location, copied: Copied<'a>) {
        let mut holder = location.parent();
        while let Some(dir) = holder {
            holder = dir.parent();
            if !self.holders.insert(dir) {
                break;
            }
        }
        self.entries.insert(location);
        self.copied.push(copied);
    }

    /// A folder whose file is already on its way would otherwise be copied with that file.
    fn finish_related(&mut self, location: &Location) -> Result<(), BackendError> {
        let mut holders = std::iter::successors(Some(location.clone()), Location::parent);
        if self.holders.contains(location) || holders.any(|dir| self.entries.contains(&dir)) {
            self.finish()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ConflictPolicy, LocalBackend};
    #[cfg(target_os = "linux")]
    use std::cell::Cell;
    use std::fs;
    use std::path::PathBuf;

    #[cfg(target_os = "linux")]
    thread_local! {
        static SYNCS: Cell<usize> = const { Cell::new(0) };
    }

    struct Folders {
        root: PathBuf,
        dest: PathBuf,
    }

    impl Folders {
        /// Holds `a`, `b` and `t/f`, besides the folder to move to.
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!("kwati_{name}_{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            let dest = root.join("dest");
            for folder in [&dest, &root.join("t")] {
                fs::create_dir_all(folder).unwrap();
            }
            for file in ["a", "b", "t/f"] {
                fs::write(root.join(file), file).unwrap();
            }
            Self { root, dest }
        }

        /// As from a server, which always copies.
        fn add(&self, batch: &mut MoveBatch<'static>, name: &str) {
            let options = CopyOptions::new(ConflictPolicy::KeepBoth, Default::default());
            let (from, to) = (self.root.join(name).into(), self.dest.clone().into());
            let here: &'static LocalBackend = Box::leak(Box::new(LocalBackend::new()));
            batch
                .move_between(here, &from, here, &to, &options, &mut |_| {})
                .unwrap();
        }

        fn has(&self, names: &[&str]) -> Vec<bool> {
            let names = names.iter();
            names.map(|name| self.root.join(name).exists()).collect()
        }
    }

    impl Drop for Folders {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[cfg(target_os = "linux")]
    fn counting() -> Disk {
        let count = |_: &fs::File| {
            SYNCS.set(SYNCS.get() + 1);
            Ok(())
        };
        Disk {
            sync: count,
            sync_file_system: count,
            ..Disk::REAL
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_batch_is_synced_once_before_any_source_goes() {
        let folders = Folders::new("batch_once");
        let mut batch = MoveBatch::on(3, counting());

        for name in ["a", "b", "t"] {
            folders.add(&mut batch, name);
        }

        assert_eq!(SYNCS.get(), 0);
        assert_eq!(folders.has(&["a", "b", "t/f"]), [true; 3]);
        batch.finish().unwrap();
        assert_eq!(SYNCS.get(), 1);
        assert_eq!(folders.has(&["a", "b", "t"]), [false; 3]);
        assert_eq!(folders.has(&["dest/a", "dest/b", "dest/t/f"]), [true; 3]);
    }

    #[test]
    fn a_batch_that_the_disk_did_not_take_keeps_every_source() {
        let folders = Folders::new("batch_full");
        let full = |_: &fs::File| Err(io::ErrorKind::StorageFull.into());
        let disk = Disk {
            sync_file_system: full,
            ..Disk::REAL
        };
        let mut batch = MoveBatch::on(2, disk);
        folders.add(&mut batch, "a");
        folders.add(&mut batch, "b");

        let finished = batch.finish();

        if cfg!(target_os = "linux") {
            let err = finished.unwrap_err().to_string();
            assert!(err.contains("kept where they were"), "{err}");
            assert_eq!(folders.has(&["a", "b"]), [true; 2]);
        }
    }

    #[test]
    fn a_folder_goes_without_what_was_moved_out_of_it_before() {
        for order in [["t/f", "t"], ["a", "a"]] {
            let folders = Folders::new("batch_related");
            let mut batch = MoveBatch::on(2, Disk::REAL);
            folders.add(&mut batch, order[0]);
            batch
                .finish_related(&folders.root.join(order[1]).into())
                .unwrap();
            assert_eq!(folders.has(&order[..1]), [false]);
        }
    }

    #[test]
    fn a_source_that_changes_before_the_batch_ends_is_kept_alone() {
        let folders = Folders::new("batch_changed");
        let mut batch = MoveBatch::on(2, Disk::REAL);
        folders.add(&mut batch, "a");
        folders.add(&mut batch, "b");
        fs::write(folders.root.join("a"), "a longer one").unwrap();

        let err = batch.finish().unwrap_err().to_string();

        assert!(err.contains("changed during the move"), "{err}");
        assert_eq!(folders.has(&["a", "b"]), [true, false]);
    }
}
