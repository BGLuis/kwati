//! Comparisons between folders that hold however their paths are spelled.

use std::io;
use std::path::Path;

use crate::Location;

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

/// Whether `dir` is the folder `ancestor` or somewhere below it.
fn is_within(dir: &Path, ancestor: &Path) -> bool {
    dir.canonicalize()
        .is_ok_and(|dir| dir.ancestors().any(|dir| is_same_dir(dir, ancestor)))
}

/// Whether `entry` is already what `dir` holds under its name, so moving it there changes nothing.
pub fn is_already_in(entry: &Location, dir: &Location) -> bool {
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
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the folder to replace contains the item itself",
        ));
    }
    Ok(())
}
