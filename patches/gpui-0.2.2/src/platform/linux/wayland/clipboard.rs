use std::{
    fs::File,
    io::{ErrorKind, Write},
    os::fd::{AsRawFd, BorrowedFd, OwnedFd},
};

use calloop::{LoopHandle, PostAction};
use filedescriptor::{FileDescriptor, Pipe};
use strum::IntoEnumIterator;
use wayland_client::{
    Connection,
    protocol::{wl_data_offer::WlDataOffer, wl_data_source::WlDataSource},
};
use wayland_protocols::wp::primary_selection::zv1::client::zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1;

use crate::{
    ClipboardEntry, ClipboardItem, Image, ImageFormat, WaylandClientStatePtr, hash,
    platform::{
        file_clipboard::{
            GNOME_COPIED_FILES_MIME_TYPE, KDE_CUT_SELECTION_MIME_TYPE, URI_LIST_MIME_TYPE,
            decode_gnome_copied_files, decode_kde_cut_selection, decode_uri_list,
            encode_gnome_copied_files, encode_kde_cut_selection, encode_uri_list,
        },
        linux::platform::{PIPE_READ_TIMEOUT, read_fd_with_timeout},
    },
};

/// Text mime types that we'll offer to other programs.
pub(crate) const TEXT_MIME_TYPES: [&str; 3] =
    ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"];
/// Mime types that we'll offer to other programs next to the text ones when copying files.
pub(crate) const FILE_MIME_TYPES: [&str; 3] = [
    URI_LIST_MIME_TYPE,
    GNOME_COPIED_FILES_MIME_TYPE,
    KDE_CUT_SELECTION_MIME_TYPE,
];

/// Text mime types that we'll accept from other programs, in preference order.
pub(crate) const ALLOWED_TEXT_MIME_TYPES: [&str; 3] =
    ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"];

pub(crate) struct Clipboard {
    connection: Connection,
    loop_handle: LoopHandle<'static, WaylandClientStatePtr>,
    self_mime: String,

    // Internal clipboard
    contents: Option<ClipboardItem>,
    source: Option<WlDataSource>,
    primary_contents: Option<ClipboardItem>,

    // External clipboard
    cached_read: Option<ClipboardItem>,
    current_offer: Option<DataOffer<WlDataOffer>>,
    cached_primary_read: Option<ClipboardItem>,
    current_primary_offer: Option<DataOffer<ZwpPrimarySelectionOfferV1>>,
}

pub(crate) trait ReceiveData {
    fn receive_data(&self, mime_type: String, fd: BorrowedFd<'_>);
}

impl ReceiveData for WlDataOffer {
    fn receive_data(&self, mime_type: String, fd: BorrowedFd<'_>) {
        self.receive(mime_type, fd);
    }
}

impl ReceiveData for ZwpPrimarySelectionOfferV1 {
    fn receive_data(&self, mime_type: String, fd: BorrowedFd<'_>) {
        self.receive(mime_type, fd);
    }
}

#[derive(Clone, Debug)]
/// Wrapper for `WlDataOffer` and `ZwpPrimarySelectionOfferV1`, used to help track mime types.
pub(crate) struct DataOffer<T: ReceiveData> {
    pub inner: T,
    mime_types: Vec<String>,
}

impl<T: ReceiveData> DataOffer<T> {
    pub fn new(offer: T) -> Self {
        Self {
            inner: offer,
            mime_types: Vec::new(),
        }
    }

    pub fn add_mime_type(&mut self, mime_type: String) {
        self.mime_types.push(mime_type)
    }

    fn has_mime_type(&self, mime_type: &str) -> bool {
        self.mime_types.iter().any(|t| t == mime_type)
    }

    /// Fails when the owner does not answer. Callers should then give up rather than try another
    /// mime type, because each one blocks for [`PIPE_READ_TIMEOUT`].
    fn read_bytes(&self, connection: &Connection, mime_type: &str) -> anyhow::Result<Vec<u8>> {
        let pipe = Pipe::new().unwrap();
        self.inner.receive_data(mime_type.to_string(), unsafe {
            BorrowedFd::borrow_raw(pipe.write.as_raw_fd())
        });
        let fd = pipe.read;
        drop(pipe.write);

        connection.flush().unwrap();

        read_fd_with_timeout(fd, PIPE_READ_TIMEOUT)
    }

    fn has_files(&self) -> bool {
        self.has_mime_type(GNOME_COPIED_FILES_MIME_TYPE) || self.has_mime_type(URI_LIST_MIME_TYPE)
    }

    fn read_files(&self, connection: &Connection) -> anyhow::Result<Option<ClipboardItem>> {
        if self.has_mime_type(GNOME_COPIED_FILES_MIME_TYPE) {
            let bytes = self.read_bytes(connection, GNOME_COPIED_FILES_MIME_TYPE)?;
            if let Some((paths, is_cut)) = decode_gnome_copied_files(&bytes)
                && !paths.is_empty()
            {
                return Ok(Some(ClipboardItem::new_external_paths(paths, is_cut)));
            }
        }
        if !self.has_mime_type(URI_LIST_MIME_TYPE) {
            return Ok(None);
        }
        let paths = decode_uri_list(&self.read_bytes(connection, URI_LIST_MIME_TYPE)?);
        if paths.is_empty() {
            return Ok(None);
        }
        let is_cut = self.has_mime_type(KDE_CUT_SELECTION_MIME_TYPE)
            && decode_kde_cut_selection(&self.read_bytes(connection, KDE_CUT_SELECTION_MIME_TYPE)?);
        Ok(Some(ClipboardItem::new_external_paths(paths, is_cut)))
    }

    fn read_text(&self, connection: &Connection) -> anyhow::Result<Option<ClipboardItem>> {
        let Some(&mime_type) = ALLOWED_TEXT_MIME_TYPES
            .iter()
            .find(|&&allowed| self.has_mime_type(allowed))
        else {
            return Ok(None);
        };
        let bytes = self.read_bytes(connection, mime_type)?;
        let text_content = match String::from_utf8(bytes) {
            Ok(content) => content,
            Err(e) => {
                log::error!("Failed to convert clipboard content to UTF-8: {}", e);
                return Ok(None);
            }
        };

        // Normalize the text to unix line endings, otherwise
        // copying from eg: firefox inserts a lot of blank
        // lines, and that is super annoying.
        let result = text_content.replace("\r\n", "\n");
        Ok(Some(ClipboardItem::new_string(result)))
    }

    fn read_image(&self, connection: &Connection) -> anyhow::Result<Option<ClipboardItem>> {
        for format in ImageFormat::iter() {
            let mime_type = format.mime_type();
            if !self.has_mime_type(mime_type) {
                continue;
            }

            let bytes = self.read_bytes(connection, mime_type)?;
            let id = hash(&bytes);
            return Ok(Some(
                ClipboardEntry::Image(Image { format, bytes, id }).into(),
            ));
        }
        Ok(None)
    }

    fn read_text_or_image(&self, connection: &Connection) -> anyhow::Result<Option<ClipboardItem>> {
        match self.read_text(connection)? {
            Some(item) => Ok(Some(item)),
            None => self.read_image(connection),
        }
    }

    fn read_any(&self, connection: &Connection) -> anyhow::Result<Option<ClipboardItem>> {
        match self.read_files(connection)? {
            Some(item) => Ok(Some(item)),
            None => self.read_text_or_image(connection),
        }
    }
}

impl Clipboard {
    pub fn new(
        connection: Connection,
        loop_handle: LoopHandle<'static, WaylandClientStatePtr>,
    ) -> Self {
        Self {
            connection,
            loop_handle,
            self_mime: format!("pid/{}", std::process::id()),

            contents: None,
            source: None,
            primary_contents: None,

            cached_read: None,
            current_offer: None,
            cached_primary_read: None,
            current_primary_offer: None,
        }
    }

    pub fn set(&mut self, item: ClipboardItem, source: WlDataSource) {
        self.cached_read = None;
        self.contents = Some(item);
        self.source = Some(source);
    }

    /// Withdraws what this app offers. Unlike replacing the selection, this needs no focus.
    /// Returns false if the clipboard belongs to another application.
    pub fn withdraw(&mut self) -> bool {
        let Some(source) = self.source.take() else {
            return false;
        };
        source.destroy();
        self.contents = None;
        true
    }

    pub fn source_cancelled(&mut self, source: &WlDataSource) {
        if self.source.as_ref() == Some(source) {
            self.source = None;
            self.contents = None;
        }
    }

    pub fn set_primary(&mut self, item: ClipboardItem) {
        self.primary_contents = Some(item);
    }

    pub fn set_offer(&mut self, data_offer: Option<DataOffer<WlDataOffer>>) {
        self.cached_read = None;
        let old = std::mem::replace(&mut self.current_offer, data_offer);
        if let Some(old) = old {
            let same = self
                .current_offer
                .as_ref()
                .is_some_and(|cur| cur.inner == old.inner);
            if !same {
                old.inner.destroy();
            }
        }
    }

    pub fn set_primary_offer(&mut self, data_offer: Option<DataOffer<ZwpPrimarySelectionOfferV1>>) {
        self.cached_primary_read = None;
        self.current_primary_offer = data_offer;
    }

    pub fn self_mime(&self) -> String {
        self.self_mime.clone()
    }

    pub fn send(&self, source: &WlDataSource, mime_type: String, fd: OwnedFd) {
        if self.source.as_ref() != Some(source) {
            return;
        }
        let Some(contents) = self.contents.as_ref() else {
            return;
        };
        let paths = contents.external_paths().unwrap_or_default();
        let data = match mime_type.as_str() {
            URI_LIST_MIME_TYPE => Some(encode_uri_list(paths)),
            GNOME_COPIED_FILES_MIME_TYPE => {
                Some(encode_gnome_copied_files(paths, contents.is_cut()))
            }
            KDE_CUT_SELECTION_MIME_TYPE => {
                Some(encode_kde_cut_selection(contents.is_cut()).to_string())
            }
            _ => contents.text(),
        };
        if let Some(data) = data {
            self.send_internal(fd, data.into_bytes());
        }
    }

    pub fn flush(&self) {
        let _ = self.connection.flush();
    }

    pub fn send_paths(
        &self,
        mime_type: String,
        fd: OwnedFd,
        paths: &[std::path::PathBuf],
        is_cut: bool,
    ) {
        let data = match mime_type.as_str() {
            URI_LIST_MIME_TYPE => Some(encode_uri_list(paths)),
            GNOME_COPIED_FILES_MIME_TYPE => Some(encode_gnome_copied_files(paths, is_cut)),
            KDE_CUT_SELECTION_MIME_TYPE => Some(encode_kde_cut_selection(is_cut).to_string()),
            _ => None,
        };
        if let Some(data) = data {
            self.send_internal(fd, data.into_bytes());
        }
    }

    pub fn send_primary(&self, _mime_type: String, fd: OwnedFd) {
        if let Some(text) = self
            .primary_contents
            .as_ref()
            .and_then(|contents| contents.text())
        {
            self.send_internal(fd, text.as_bytes().to_owned());
        }
    }

    pub fn read(&mut self) -> Option<ClipboardItem> {
        // When this app still owns the selection (`source` has not been cancelled by another
        // client), return our in-memory item directly instead of racing on the compositor's
        // Selection echo or reading a stale cached external offer.
        if self.source.is_some() {
            return self.contents.clone();
        }
        let offer = self.current_offer.as_ref()?;
        if let Some(cached) = self.cached_read.clone() {
            return Some(cached);
        }

        if offer.has_mime_type(&self.self_mime) {
            return self.contents.clone();
        }

        let item = offer
            .read_any(&self.connection)
            .inspect_err(|err| log::error!("error reading clipboard: {err:?}"))
            .ok()??;

        self.cached_read = Some(item.clone());
        Some(item)
    }

    pub fn has_external_paths(&self) -> bool {
        if self.source.is_some() {
            return self
                .contents
                .as_ref()
                .is_some_and(|contents| contents.external_paths().is_some());
        }
        let Some(offer) = self.current_offer.as_ref() else {
            return false;
        };
        if offer.has_mime_type(&self.self_mime) {
            return self
                .contents
                .as_ref()
                .is_some_and(|contents| contents.external_paths().is_some());
        }
        offer.has_files()
    }

    pub fn read_primary(&mut self) -> Option<ClipboardItem> {
        let offer = self.current_primary_offer.as_ref()?;
        if let Some(cached) = self.cached_primary_read.clone() {
            return Some(cached);
        }

        if offer.has_mime_type(&self.self_mime) {
            return self.primary_contents.clone();
        }

        let item = offer
            .read_text_or_image(&self.connection)
            .inspect_err(|err| log::error!("error reading primary selection: {err:?}"))
            .ok()??;

        self.cached_primary_read = Some(item.clone());
        Some(item)
    }

    fn send_internal(&self, fd: OwnedFd, bytes: Vec<u8>) {
        // The application that asked for the data made this pipe, and may read it slowly or never.
        if let Err(err) = FileDescriptor::dup(&fd).and_then(|mut fd| fd.set_non_blocking(true)) {
            log::error!("error sending clipboard: {err:?}");
            return;
        }
        let mut written = 0;
        self.loop_handle
            .insert_source(
                calloop::generic::Generic::new(
                    File::from(fd),
                    calloop::Interest::WRITE,
                    calloop::Mode::Level,
                ),
                move |_, file, _| {
                    let mut file = unsafe { file.get_mut() };
                    loop {
                        match file.write(&bytes[written..]) {
                            Ok(n) if written + n == bytes.len() => {
                                written += n;
                                break Ok(PostAction::Remove);
                            }
                            Ok(n) => written += n,
                            Err(err) if err.kind() == ErrorKind::WouldBlock => {
                                break Ok(PostAction::Continue);
                            }
                            Err(_) => break Ok(PostAction::Remove),
                        }
                    }
                },
            )
            .unwrap();
    }
}
