use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::copy::{Disk, Syncs};
use crate::transfer::refuse_changed;
use crate::{
    is_dropped_connection, move_entry, rename_noreplace, transfer, Backend, BackendError,
    CopyOptions, CopyOutcome, Location, Progress, Transferred,
};

/// Moves of several entries, which are put on the disk together before the first source is removed.
/// To sync each of many small files takes most of the time of moving them.
///
/// The sources stay until [`MoveBatch::finish`], which is also needed after an error or a cancel,
/// for the entries before. Without it they are left in both places.
pub struct MoveBatch<'a> {
    syncs: Syncs,
    copied: Vec<(Location, Copied<'a>)>,
    left: Vec<Location>,
    /// The entries in `copied`, and the folders that hold one.
    entries: HashSet<Location>,
    holders: HashSet<Location>,
}

enum Copied<'a> {
    Local(move_entry::Copied),
    Listed(transfer::Copied<'a>),
}

impl Copied<'_> {
    fn remove_source(&self, kept: &mut Vec<Location>) -> Result<(), BackendError> {
        match self {
            Copied::Local(source) => Ok(source.remove_source()?),
            Copied::Listed(source) => source.remove_source(kept),
        }
    }

    /// Whether `err`, from removing the source, means that the next one would wait in vain too.
    fn is_out_of_reach(&self, err: &BackendError) -> bool {
        let is_connected = match self {
            Copied::Local(_) => true,
            Copied::Listed(source) => source.is_connected(),
        };
        !is_connected || is_dropped_connection(err)
    }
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
            left: Vec::new(),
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
        if self.finish_related(&location, &options.cancel)? == CopyOutcome::Cancelled {
            return Ok(Transferred {
                outcome: CopyOutcome::Cancelled,
                created: None,
            });
        }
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
        if self.finish_related(from, &options.cancel)? == CopyOutcome::Cancelled {
            return Ok(CopyOutcome::Cancelled);
        }
        let syncs = &mut self.syncs;
        let (outcome, copied) =
            transfer::copy_to_move(src, from, dst, dest_dir, options, on_progress, syncs)?;
        if let Some(copied) = copied {
            self.add(from.clone(), Copied::Listed(copied));
        }
        Ok(outcome)
    }

    /// Syncs the copies and removes the sources, and tells `on_removed` how many of how many it is
    /// done with. When the disk reports an error, all of them stay, and so do the copies. A source
    /// that cannot be removed does not stop the others, but a lost connection does, and so does a
    /// cancel that comes meanwhile. What was copied before an earlier cancel counts as moved.
    pub fn finish(
        &mut self,
        cancel: &AtomicBool,
        on_removed: &mut dyn FnMut(usize, usize),
    ) -> Result<CopyOutcome, BackendError> {
        self.entries.clear();
        self.holders.clear();
        let copied = std::mem::take(&mut self.copied);
        if copied.is_empty() {
            return Ok(CopyOutcome::Completed);
        }
        let was_cancelled = cancel.load(Ordering::Relaxed);
        if self.syncs.is_shared {
            if let Err(err) = self.syncs.finish() {
                self.left.extend(copied.into_iter().map(|(from, _)| from));
                return Err(err.into());
            }
        }
        let total = copied.len();
        let mut copied = copied.into_iter().enumerate();
        let mut kept = Vec::new();
        let mut result = Ok(());
        let mut outcome = if was_cancelled {
            CopyOutcome::Cancelled
        } else {
            CopyOutcome::Completed
        };
        while let Some((index, (from, source))) = copied.next() {
            let mut stops = !was_cancelled && cancel.load(Ordering::Relaxed);
            if stops {
                outcome = CopyOutcome::Cancelled;
                self.left.push(from);
            } else if let Err(err) = source.remove_source(&mut kept) {
                stops = source.is_out_of_reach(&err);
                result = result.and(Err(err));
                self.left.push(from);
            }
            if stops {
                self.left.extend(copied.map(|(_, (from, _))| from));
                break;
            }
            on_removed(index + 1, total);
        }
        result.and(refuse_changed(&kept)).map(|()| outcome)
    }

    /// The sources that are complete in the other place and that [`MoveBatch::finish`] did not
    /// remove, except for those that changed. Of one that failed, part or all may be gone.
    pub fn left(&self) -> &[Location] {
        &self.left
    }

    fn add(&mut self, location: Location, copied: Copied<'a>) {
        let mut holder = location.parent();
        while let Some(dir) = holder {
            holder = dir.parent();
            if !self.holders.insert(dir) {
                break;
            }
        }
        self.entries.insert(location.clone());
        self.copied.push((location, copied));
    }

    /// A folder whose file is already on its way would otherwise be copied with that file.
    fn finish_related(
        &mut self,
        location: &Location,
        cancel: &AtomicBool,
    ) -> Result<CopyOutcome, BackendError> {
        let mut holders = std::iter::successors(Some(location.clone()), Location::parent);
        if self.holders.contains(location) || holders.any(|dir| self.entries.contains(&dir)) {
            return self.finish(cancel, &mut |_, _| {});
        }
        Ok(CopyOutcome::Completed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Confirmed, ConflictPolicy, EntryMeta, EntryVersion, Listing, LocalBackend};
    #[cfg(target_os = "linux")]
    use std::cell::Cell;
    use std::fs;
    use std::io;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicUsize;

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
            self.add_from(batch, Box::leak(Box::new(LocalBackend::new())), name);
        }

        fn add_from<'a>(&self, batch: &mut MoveBatch<'a>, src: &'a dyn Backend, name: &str) {
            let options = CopyOptions::new(ConflictPolicy::KeepBoth, Default::default());
            let (from, to) = (self.at(name), self.dest.clone().into());
            let here = LocalBackend::new();
            batch
                .move_between(src, &from, &here, &to, &options, &mut |_| {})
                .unwrap();
        }

        fn at(&self, name: &str) -> Location {
            self.root.join(name).into()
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

    fn finish(batch: &mut MoveBatch) -> Result<CopyOutcome, BackendError> {
        batch.finish(&AtomicBool::new(false), &mut |_, _| {})
    }

    /// Local folders whose files it does not delete.
    struct Undeleting {
        err: io::ErrorKind,
        is_connected: bool,
        deletes: AtomicUsize,
    }

    impl Undeleting {
        fn new(err: io::ErrorKind, is_connected: bool) -> Self {
            Self {
                err,
                is_connected,
                deletes: AtomicUsize::new(0),
            }
        }
    }

    impl Backend for Undeleting {
        fn list(&self, location: &Location) -> Result<Listing, BackendError> {
            LocalBackend::new().list(location)
        }

        fn stat(&self, location: &Location) -> Result<EntryMeta, BackendError> {
            LocalBackend::new().stat(location)
        }

        fn open_read(&self, at: &Location) -> Result<Box<dyn io::Read + Send>, BackendError> {
            LocalBackend::new().open_read(at)
        }

        fn delete_unchanged(
            &self,
            _: &Location,
            _: &EntryVersion,
            _: Confirmed,
        ) -> Result<bool, BackendError> {
            self.deletes.fetch_add(1, Ordering::Relaxed);
            Err(io::Error::from(self.err).into())
        }

        fn is_connected(&self) -> bool {
            self.is_connected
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
        finish(&mut batch).unwrap();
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

        let finished = finish(&mut batch);

        if cfg!(target_os = "linux") {
            assert!(finished.is_err());
            assert_eq!(batch.left(), [folders.at("a"), folders.at("b")]);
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
                .finish_related(&folders.at(order[1]), &AtomicBool::new(false))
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

        let err = finish(&mut batch).unwrap_err().to_string();

        assert!(err.contains("changed during the move"), "{err}");
        assert_eq!(folders.has(&["a", "b"]), [true, false]);
    }

    /// Each of the others would wait for a new connection.
    #[test]
    fn a_lost_connection_keeps_the_sources_that_follow() {
        use io::ErrorKind::{PermissionDenied, TimedOut};
        // A new connection that is refused is not told from a file that is, except by the state.
        for (err, is_connected, deletes) in [
            (TimedOut, true, 1),
            (PermissionDenied, false, 1),
            (PermissionDenied, true, 2),
        ] {
            let folders = Folders::new("batch_lost");
            let server = Undeleting::new(err, is_connected);
            let mut batch = MoveBatch::on(2, Disk::REAL);
            folders.add_from(&mut batch, &server, "a");
            folders.add_from(&mut batch, &server, "b");

            assert!(finish(&mut batch).is_err());

            assert_eq!(server.deletes.load(Ordering::Relaxed), deletes, "{err:?}");
            assert_eq!(batch.left(), [folders.at("a"), folders.at("b")]);
        }
    }

    #[test]
    fn a_cancel_keeps_the_sources_that_follow() {
        for (cancelled_after, left) in [(1, 2), (3, 0)] {
            let folders = Folders::new("batch_cancel");
            let mut batch = MoveBatch::on(3, Disk::REAL);
            for name in ["a", "b", "t"] {
                folders.add(&mut batch, name);
            }
            let cancel = AtomicBool::new(false);
            let mut on_removed = |done, of| {
                assert_eq!(of, 3);
                cancel.store(done == cancelled_after, Ordering::Relaxed);
            };

            let outcome = batch.finish(&cancel, &mut on_removed).unwrap();

            assert_eq!(outcome == CopyOutcome::Cancelled, left > 0);
            let names = ["a", "b", "t"];
            assert!(batch
                .left()
                .iter()
                .eq(&names.map(|name| folders.at(name))[3 - left..]));
            let stays = |at| at >= 3 - left;
            assert_eq!(folders.has(&names), [stays(0), stays(1), stays(2)]);
        }
    }

    /// Otherwise the next attempt would ask about each of them.
    #[test]
    fn what_was_copied_before_a_cancel_is_moved() {
        let folders = Folders::new("batch_cancelled");
        let mut batch = MoveBatch::on(2, Disk::REAL);
        folders.add(&mut batch, "a");
        folders.add(&mut batch, "b");

        let outcome = batch
            .finish(&AtomicBool::new(true), &mut |_, _| {})
            .unwrap();

        assert_eq!(outcome, CopyOutcome::Cancelled);
        assert_eq!(batch.left(), []);
        assert_eq!(folders.has(&["a", "b"]), [false; 2]);
        assert_eq!(folders.has(&["dest/a", "dest/b"]), [true; 2]);
    }
}
