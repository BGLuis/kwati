//! Bounded look inside an archive, for the preview pane.
//!
//! Unlike [`super::list_archive_entries`], which is all or nothing, it keeps what was read when a
//! limit is reached, because selecting a file must never cost more than a moment.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::{Component, Path};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use bzip2::read::MultiBzDecoder;
use flate2::read::MultiGzDecoder;
use lzma_rust2::{LzmaReader, XzReader};
use sevenz_rust2::{ArchiveReader as SevenZReader, Password as SevenZPassword};
use zip::ZipArchive;

use super::{
    detect_archive_format_by_extension, map_7z_error, map_zip_error, mem_limit_u32, rar,
    tar_entry_raw_path, validate_relative_path, ArchiveError, ArchiveFormat, IO_BUF_SIZE,
};
use crate::preview::{preview_from_reader_bounded, Preview};

/// Enough for every `xz` preset; the ones that need more are not worth it for a preview.
const MAX_MEMORY_KB: usize = 128 * 1024;
/// `tar` reads the headers that carry long names and PAX records whole into memory.
const MAX_TAR_EXTENSION_BYTES: u64 = 1024 * 1024;
const MAX_NAME_BYTES: usize = 8 * 1024 * 1024;

/// How far [`preview_archive`] goes into an archive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArchivePreviewLimits {
    pub time: Duration,
    /// Files and folders counted before the listing stops.
    pub max_items: usize,
    /// Files and folders returned in [`ArchiveListing::rows`].
    pub max_rows: usize,
    /// Bytes decompressed from a format that holds a single file.
    pub max_file_bytes: usize,
}

impl Default for ArchivePreviewLimits {
    fn default() -> Self {
        Self {
            time: Duration::from_secs(2),
            max_items: 50_000,
            max_rows: 1_000,
            max_file_bytes: crate::preview::PREVIEW_BYTE_LIMIT,
        }
    }
}

/// What [`preview_archive`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArchivePreview {
    Listing(ArchiveListing),
    /// The beginning of the only file in a `.gz`, `.xz`, `.zst`, or `.bz2`.
    File(Preview),
}

/// The files and folders of an archive, in the order of an expanded tree.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ArchiveListing {
    pub rows: Vec<ArchiveListingRow>,
    pub file_count: usize,
    /// Includes the folders that only exist in the path of a file.
    pub dir_count: usize,
    pub total_size: u64,
    pub encrypted: bool,
    /// The archive has more than what was counted, or entries that could not be read.
    pub incomplete: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveListingRow {
    pub name: String,
    pub depth: usize,
    pub is_dir: bool,
    pub size: u64,
}

/// Lists an archive, or reads the beginning of the file in it, within `limits`.
///
/// Running out of time is not an error: the listing is returned as [`ArchiveListing::incomplete`].
pub fn preview_archive(
    path: &Path,
    limits: &ArchivePreviewLimits,
    cancel: &AtomicBool,
) -> Result<ArchivePreview, ArchiveError> {
    let guard = Guard {
        cancel,
        deadline: Instant::now() + limits.time,
    };
    let result = read_archive(path, limits, &guard);
    if guard.cancelled() {
        return Err(ArchiveError::Cancelled);
    }
    if result.is_err() && guard.expired() {
        return Ok(ArchivePreview::Listing(ArchiveListing {
            incomplete: true,
            ..ArchiveListing::default()
        }));
    }
    result
}

fn read_archive(
    path: &Path,
    limits: &ArchivePreviewLimits,
    guard: &Guard<'_>,
) -> Result<ArchivePreview, ArchiveError> {
    let unsupported = || ArchiveError::UnsupportedFormat(path.display().to_string());
    let format = detect_archive_format_by_extension(path).ok_or_else(unsupported)?;
    let mut tree = Tree::new(limits.max_items);
    if format == ArchiveFormat::Rar {
        read_rar(path, guard, &mut tree)?;
        return Ok(ArchivePreview::Listing(tree.into_listing(limits.max_rows)));
    }
    let file = BufReader::with_capacity(
        IO_BUF_SIZE,
        Guarded {
            inner: File::open(path)?,
            guard,
        },
    );
    match format {
        ArchiveFormat::Zip => read_zip(file, &mut tree)?,
        ArchiveFormat::SevenZ => read_7z(file, &mut tree)?,
        ArchiveFormat::Tar => {
            let budget = Cell::new(MAX_TAR_EXTENSION_BYTES);
            let mut archive = tar::Archive::new(Budgeted {
                inner: file,
                budget: &budget,
            });
            read_tar(archive.entries_with_seek(), &budget, true, guard, &mut tree)?;
        }
        _ => {
            let decoder = Guarded {
                inner: open_decoder(format, file)?,
                guard,
            };
            if format.is_single_file_stream() {
                let preview = preview_from_reader_bounded(decoder, limits.max_file_bytes)
                    .map_err(|e| ArchiveError::InvalidArchive(e.to_string()))?;
                return Ok(ArchivePreview::File(preview));
            }
            let budget = Cell::new(MAX_TAR_EXTENSION_BYTES);
            let mut archive = tar::Archive::new(Budgeted {
                inner: decoder,
                budget: &budget,
            });
            read_tar(archive.entries(), &budget, false, guard, &mut tree)?;
        }
    }
    Ok(ArchivePreview::Listing(tree.into_listing(limits.max_rows)))
}

fn open_decoder<'a>(
    format: ArchiveFormat,
    file: impl io::BufRead + 'a,
) -> Result<Box<dyn Read + 'a>, ArchiveError> {
    let invalid = |e: io::Error| ArchiveError::InvalidArchive(e.to_string());
    let memory = mem_limit_u32(MAX_MEMORY_KB);
    Ok(match format {
        ArchiveFormat::TarGz | ArchiveFormat::Gz => Box::new(MultiGzDecoder::new(file)),
        ArchiveFormat::TarBz2 | ArchiveFormat::Bz2 => Box::new(MultiBzDecoder::new(file)),
        ArchiveFormat::TarXz | ArchiveFormat::Xz => {
            Box::new(XzReader::new_mem_limit(file, true, memory))
        }
        ArchiveFormat::TarZst | ArchiveFormat::Zst => {
            Box::new(zstd::stream::read::Decoder::with_buffer(file).map_err(invalid)?)
        }
        ArchiveFormat::TarLzma => {
            Box::new(LzmaReader::new_mem_limit(file, memory, None).map_err(invalid)?)
        }
        ArchiveFormat::Zip | ArchiveFormat::Tar | ArchiveFormat::SevenZ | ArchiveFormat::Rar => {
            return Err(ArchiveError::UnsupportedFormat(format.label().to_string()))
        }
    })
}

fn read_zip(file: impl Read + Seek, tree: &mut Tree) -> Result<(), ArchiveError> {
    let archive = ZipArchive::new(file).map_err(|e| map_zip_error(e, false))?;
    for ix in 0..archive.len() {
        let entry = archive
            .by_index_data(ix)
            .map_err(|e| map_zip_error(e, false))?;
        tree.encrypted |= entry.encrypted();
        let added = match entry.name() {
            Ok(name) => tree.add(&name, entry.is_dir(), entry.size()),
            Err(_) => tree.skip_unreadable(),
        };
        if !added {
            break;
        }
    }
    Ok(())
}

fn read_7z(file: impl Read + Seek, tree: &mut Tree) -> Result<(), ArchiveError> {
    let reader = SevenZReader::new_with_memory_limit(file, SevenZPassword::empty(), MAX_MEMORY_KB)
        .map_err(|e| map_7z_error(e, false))?;
    for entry in &reader.archive().files {
        if !tree.add(entry.name(), entry.is_directory(), entry.size()) {
            break;
        }
    }
    Ok(())
}

fn read_rar(path: &Path, guard: &Guard<'_>, tree: &mut Tree) -> Result<(), ArchiveError> {
    let archive = rar::open(path, rar_reader::Limits::default(), |volume| {
        Ok(BufReader::new(Guarded {
            inner: File::open(volume)?,
            guard,
        }))
    })
    .map_err(rar::map_error)?;
    for entry in archive.entries() {
        tree.encrypted |= entry.encrypted;
        if !tree.add(&entry.name, entry.is_dir(), entry.size) {
            break;
        }
    }
    Ok(())
}

fn read_tar<R: Read>(
    entries: io::Result<tar::Entries<'_, R>>,
    budget: &Cell<u64>,
    seeks: bool,
    guard: &Guard<'_>,
    tree: &mut Tree,
) -> Result<(), ArchiveError> {
    let invalid = |e: io::Error| ArchiveError::InvalidArchive(e.to_string());
    for entry in entries.map_err(invalid)? {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) if tree.is_empty() && !guard.expired() => return Err(invalid(e)),
            Err(_) => {
                tree.incomplete = true;
                break;
            }
        };
        let kind = entry.header().entry_type();
        // The iterator reads past the data of this entry on its way to the next header.
        let stored = match (seeks, kind.is_gnu_sparse()) {
            (true, _) => 0,
            (false, true) => entry.header().entry_size().unwrap_or(0),
            (false, false) => entry.size(),
        };
        budget.set(stored.saturating_add(MAX_TAR_EXTENSION_BYTES));

        if kind.is_pax_global_extensions() {
            continue;
        }
        let added = match tar_entry_raw_path(&entry) {
            Ok(name) => tree.add(&name, kind.is_dir(), entry.size()),
            Err(_) => tree.skip_unreadable(),
        };
        if !added {
            break;
        }
    }
    Ok(())
}

struct Guard<'a> {
    cancel: &'a AtomicBool,
    deadline: Instant,
}

impl Guard<'_> {
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    fn expired(&self) -> bool {
        Instant::now() >= self.deadline
    }
}

/// Fails once the preview is cancelled or out of time. It goes on both sides of a decoder: a few
/// bytes can expand to gigabytes, and gigabytes of empty blocks can expand to nothing.
struct Guarded<'a, R> {
    inner: R,
    guard: &'a Guard<'a>,
}

impl<R: Read> Read for Guarded<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.guard.cancelled() || self.guard.expired() {
            // Not `ErrorKind::Interrupted`, which `read_to_end` retries forever.
            return Err(io::Error::other("archive preview stopped"));
        }
        self.inner.read(buf)
    }
}

impl<R: Seek> Seek for Guarded<'_, R> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}

/// Fails once more than `budget` bytes are read.
struct Budgeted<'a, R> {
    inner: R,
    budget: &'a Cell<u64>,
}

impl<R: Read> Read for Budgeted<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        let left = self
            .budget
            .get()
            .checked_sub(n as u64)
            .ok_or_else(|| io::Error::other("tar extension header is too large"))?;
        self.budget.set(left);
        Ok(n)
    }
}

impl<R: Seek> Seek for Budgeted<'_, R> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        if let SeekFrom::Current(offset) = pos {
            // `BufReader::seek` drops its buffer, which costs a full read for every small file.
            self.inner.seek_relative(offset)?;
            return self.inner.stream_position();
        }
        self.inner.seek(pos)
    }
}

#[derive(Default)]
struct Node {
    is_dir: bool,
    size: u64,
    children: BTreeMap<String, usize>,
}

struct Tree {
    /// The first one is the root of the archive.
    nodes: Vec<Node>,
    max_items: usize,
    name_bytes: usize,
    encrypted: bool,
    incomplete: bool,
}

impl Tree {
    fn new(max_items: usize) -> Self {
        Self {
            nodes: vec![Node::default()],
            max_items,
            name_bytes: 0,
            encrypted: false,
            incomplete: false,
        }
    }

    fn is_empty(&self) -> bool {
        self.nodes.len() == 1
    }

    fn skip_unreadable(&mut self) -> bool {
        self.incomplete = true;
        true
    }

    /// Adds an entry and the folders above it. Returns `false` when there is no room for more.
    fn add(&mut self, raw_path: &str, is_dir: bool, size: u64) -> bool {
        let path = match validate_relative_path(raw_path) {
            Ok(Some(path)) => path,
            Ok(None) => return true,
            Err(_) => return self.skip_unreadable(),
        };
        let mut current = 0;
        for component in path.components() {
            let Component::Normal(name) = component else {
                continue;
            };
            self.nodes[current].is_dir = true;
            let name = name.to_string_lossy();
            current = match self.nodes[current].children.get(name.as_ref()) {
                Some(&existing) => existing,
                None => {
                    self.name_bytes += name.len();
                    if self.nodes.len() > self.max_items || self.name_bytes > MAX_NAME_BYTES {
                        self.incomplete = true;
                        return false;
                    }
                    let added = self.nodes.len();
                    self.nodes.push(Node::default());
                    self.nodes[current]
                        .children
                        .insert(name.into_owned(), added);
                    added
                }
            };
        }
        let node = &mut self.nodes[current];
        node.is_dir |= is_dir;
        node.size = size;
        true
    }

    fn into_listing(mut self, max_rows: usize) -> ArchiveListing {
        let mut listing = ArchiveListing {
            encrypted: self.encrypted,
            incomplete: self.incomplete,
            ..ArchiveListing::default()
        };
        for node in &self.nodes[1..] {
            if node.is_dir {
                listing.dir_count += 1;
            } else {
                listing.file_count += 1;
                listing.total_size = listing.total_size.saturating_add(node.size);
            }
        }

        // Not recursive: an archive can nest folders deeper than the stack.
        let mut pending = self.take_children(0, 0);
        while listing.rows.len() < max_rows {
            let Some((name, ix, depth)) = pending.pop() else {
                break;
            };
            let node = &self.nodes[ix];
            listing.rows.push(ArchiveListingRow {
                name,
                depth,
                is_dir: node.is_dir,
                size: if node.is_dir { 0 } else { node.size },
            });
            pending.extend(self.take_children(ix, depth + 1));
        }
        listing
    }

    /// The children of a node, last one first: folders before files, each by name.
    fn take_children(&mut self, ix: usize, depth: usize) -> Vec<(String, usize, usize)> {
        let mut children: Vec<_> = std::mem::take(&mut self.nodes[ix].children)
            .into_iter()
            .map(|(name, child)| (name, child, depth))
            .collect();
        children.sort_by_cached_key(|(name, child, _)| {
            (!self.nodes[*child].is_dir, name.to_lowercase())
        });
        children.reverse();
        children
    }
}
