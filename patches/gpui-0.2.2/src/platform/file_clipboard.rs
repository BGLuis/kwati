//! Encodings of file lists on the OS clipboard.
//!
//! Nothing here calls the platform, so every encoding can be tested without a clipboard.

use std::path::{Path, PathBuf};

use http_client::Url;

/// RFC 2483 list of URIs, understood by every file manager. It cannot tell a cut from a copy.
pub const URI_LIST_MIME_TYPE: &str = "text/uri-list";
/// `copy` or `cut` followed by one URI per line. Nautilus does not document it, but other GTK
/// applications use it to exchange files with Nautilus.
pub const GNOME_COPIED_FILES_MIME_TYPE: &str = "x-special/gnome-copied-files";
/// `1` for a cut, `0` for a copy. Dolphin reads the files from the URI list next to it.
pub const KDE_CUT_SELECTION_MIME_TYPE: &str = "application/x-kde-cutselection";

fn file_uris(paths: &[PathBuf]) -> impl Iterator<Item = String> {
    paths
        .iter()
        .filter_map(|path| Url::from_file_path(path).ok())
        .map(String::from)
}

fn local_path(uri: &str) -> Option<PathBuf> {
    let url = Url::parse(uri).ok()?;
    if url.scheme() != "file" {
        return None;
    }
    url.to_file_path().ok()
}

/// Lists one path per line, as plain text. Control characters become `\u{FFFD}`: a name with a line
/// break or an escape sequence could run commands when pasted in a terminal.
pub fn paths_as_text<'a>(paths: impl IntoIterator<Item = &'a Path>) -> String {
    let lines: Vec<_> = paths
        .into_iter()
        .map(|path| path.to_string_lossy().replace(char::is_control, "\u{FFFD}"))
        .collect();
    lines.join("\n")
}

/// Encodes absolute paths as `text/uri-list`; relative paths have no URI and are left out.
pub fn encode_uri_list(paths: &[PathBuf]) -> String {
    file_uris(paths).map(|uri| uri + "\r\n").collect()
}

/// Returns the local files of a `text/uri-list`, ignoring comments and remote URIs.
pub fn decode_uri_list(bytes: &[u8]) -> Vec<PathBuf> {
    String::from_utf8_lossy(bytes)
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with('#'))
        .filter_map(local_path)
        .collect()
}

/// Encodes `x-special/gnome-copied-files`. Nautilus rejects the whole list when it has an empty
/// line, so there is no trailing line break.
pub fn encode_gnome_copied_files(paths: &[PathBuf], is_cut: bool) -> String {
    let operation = if is_cut { "cut" } else { "copy" };
    std::iter::once(operation.to_string())
        .chain(file_uris(paths))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Returns the local files of `x-special/gnome-copied-files` and whether they were cut.
pub fn decode_gnome_copied_files(bytes: &[u8]) -> Option<(Vec<PathBuf>, bool)> {
    let text = String::from_utf8_lossy(bytes);
    let (operation, uris) = text.split_once('\n')?;
    let is_cut = match operation.trim() {
        "cut" => true,
        "copy" => false,
        _ => return None,
    };
    Some((decode_uri_list(uris.as_bytes()), is_cut))
}

/// Encodes `application/x-kde-cutselection`.
pub fn encode_kde_cut_selection(is_cut: bool) -> &'static str {
    if is_cut { "1" } else { "0" }
}

/// Returns whether `application/x-kde-cutselection` marks a cut.
pub fn decode_kde_cut_selection(bytes: &[u8]) -> bool {
    bytes.first() == Some(&b'1')
}

/// Encodes the `DROPFILES` structure and the UTF-16 file names that make up `CF_HDROP`.
///
/// <https://learn.microsoft.com/en-us/windows/win32/shell/clipboard#cf_hdrop>
pub fn encode_drop_files(paths: impl IntoIterator<Item = Vec<u16>>) -> Vec<u8> {
    const HEADER_LEN: u32 = 20;
    const WIDE_NAMES: u32 = 1;

    let mut bytes = Vec::new();
    // pFiles, pt.x, pt.y, fNC, fWide
    for field in [HEADER_LEN, 0, 0, 0, WIDE_NAMES] {
        bytes.extend_from_slice(&field.to_le_bytes());
    }
    for unit in paths
        .into_iter()
        .flat_map(|path| path.into_iter().chain([0]))
        .chain([0])
    {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes
}

const DROP_EFFECT_COPY: u32 = 1;
const DROP_EFFECT_MOVE: u32 = 2;

/// Encodes the `Preferred DropEffect` format that tells a cut from a copy.
pub fn encode_drop_effect(is_cut: bool) -> [u8; 4] {
    let effect = if is_cut {
        DROP_EFFECT_MOVE
    } else {
        DROP_EFFECT_COPY
    };
    effect.to_le_bytes()
}

/// Returns whether `Preferred DropEffect` asks for a move. Explorer offers copy and link together
/// for a copy, so a value that also allows copying is not a cut.
pub fn decode_drop_effect(bytes: &[u8]) -> bool {
    let Some(effect) = bytes.first_chunk::<4>() else {
        return false;
    };
    u32::from_le_bytes(*effect) & (DROP_EFFECT_COPY | DROP_EFFECT_MOVE) == DROP_EFFECT_MOVE
}
