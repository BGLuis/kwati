//! Comparisons between folders that hold however their paths are spelled.

use std::io;
use std::path::{Path, PathBuf};

use crate::{ConflictPolicy, Location};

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
fn path_below(dir: &Path, ancestor: &Path) -> Option<PathBuf> {
    let dir = dir.canonicalize().ok()?;
    let holder = dir.ancestors().find(|dir| is_same_dir(dir, ancestor))?;
    dir.strip_prefix(holder).ok().map(Path::to_path_buf)
}

/// Whether `dir` is the folder `ancestor` or somewhere below it.
fn is_within(dir: &Path, ancestor: &Path) -> bool {
    path_below(dir, ancestor).is_some()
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

/// Fails when merging the folder `src` into the folder `target` would reach `src` itself: `target`
/// holds `src`, and `src` holds that same relative path again. A folder there would be merged into
/// `src`, and a file on the way would, under `Replace`, replace a folder that holds `src`.
///
/// `is_dir` tells whether a location is a folder, without following symlinks, or `None` when the
/// transfer finds nothing to write there.
pub(crate) fn refuse_merging_into_source<E: From<io::Error>>(
    src: &Location,
    target: &Location,
    policy: ConflictPolicy,
    is_dir: impl Fn(&Location) -> Result<Option<bool>, E>,
) -> Result<(), E> {
    // Keep both renames the folder instead of merging it.
    if policy == ConflictPolicy::KeepBoth {
        return Ok(());
    }
    let below = match (src, target) {
        (Location::Local(src), Location::Local(target)) => path_below(src, target),
        (
            Location::Remote { profile_id, path },
            Location::Remote {
                profile_id: target_profile,
                path: target_path,
            },
        ) if profile_id == target_profile => {
            path.strip_prefix(target_path).ok().map(Path::to_path_buf)
        }
        _ => None,
    };
    let Some(below) = below.filter(|below| !below.as_os_str().is_empty()) else {
        return Ok(());
    };
    if is_dir(src)? != Some(true) || is_dir(target)? != Some(true) {
        return Ok(());
    }
    let mut inner = src.clone();
    let mut facing = target.clone();
    for name in &below {
        inner = inner.join(name);
        facing = facing.join(name);
        match is_dir(&inner)? {
            Some(true) => {}
            Some(false) if policy == ConflictPolicy::Replace => {
                return refuse_replacing_holder(&inner, &facing).map_err(E::from);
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
