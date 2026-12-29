//! Files as the window shows them: the lists of the Files tabs, the picture and file viewers, the
//! bytes and text fetched for them, and what is on its way to the disk.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use pylon_chat_api::{
    Attachment, AttachmentKind, ChannelFileEntry, ChannelId, ChatCommand, FileFilter, FileId,
    MessageId, RequestError,
};

use crate::call::{ConfirmAction, ConfirmDialog};
use crate::chat::desk::{
    GalleryCursor, GalleryItem, PreviewKind, Step, TEXT_PREVIEW_BYTES, feed_gallery, preview_kind,
    should_preload,
};
use crate::chat::layout::Content;
use crate::chat_events::status_of;
use crate::{Changed, ClientModel};

/// The search box is sent once it has been still for this long.
pub const FILE_SEARCH_DELAY: Duration = Duration::from_millis(250);
/// The longest file name search the server takes, in characters.
pub const FILE_SEARCH_MAX: usize = 256;
/// A picture larger than this is not fetched for the feed; it is offered as a file.
pub const INLINE_IMAGE_MAX_BYTES: u64 = 16 * 1024 * 1024;
/// A picture larger than this is not fetched for the viewer either.
pub const VIEWER_IMAGE_MAX_BYTES: u64 = 64 * 1024 * 1024;
/// How much of a file the file viewer reads.
pub const VIEWER_TEXT_BYTES: usize = 1024 * 1024;
/// How many text previews are kept.
pub const TEXTS_KEPT: usize = 100;
/// How many bytes of pictures are kept for the views to decode.
pub const IMAGE_BYTES_KEPT: usize = 64 * 1024 * 1024;

/// How many lines a text file's card shows.
pub const PREVIEW_LINES: usize = 6;

/// The first `max` lines of a text, and whether there are more. A line break at the very end starts
/// no other line.
pub fn preview_lines(text: &str, max: usize) -> (String, bool) {
    let mut lines = text.lines();
    let head: Vec<&str> = lines.by_ref().take(max).collect();
    (head.join("\n"), lines.next().is_some())
}

/// What became of something fetched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fetched<T> {
    Waiting,
    Ready(T),
    Failed(String),
}

/// The start of a file as text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileText {
    pub text: Arc<str>,
    /// The file goes on after it.
    pub cut: bool,
}

/// Pictures' bytes and files' text, the last asked for kept the longest. What the feed has decoded
/// is the view's to keep: it asks again when it needs the bytes anew.
#[derive(Debug, Clone, Default)]
pub struct FileStore {
    images: BTreeMap<String, Fetched<Arc<[u8]>>>,
    image_order: VecDeque<String>,
    texts: BTreeMap<(FileId, usize), Fetched<FileText>>,
    text_order: VecDeque<(FileId, usize)>,
    /// The chat whose feed shows a file, to draw it anew when the file is here.
    wanted_in: BTreeMap<String, ChannelId>,
}

fn touch<K: PartialEq + Clone>(order: &mut VecDeque<K>, key: &K) {
    order.retain(|held| held != key);
    order.push_back(key.clone());
}

impl FileStore {
    pub fn image(&self, url: &str) -> Option<&Fetched<Arc<[u8]>>> {
        self.images.get(url)
    }

    /// The first [`TEXT_PREVIEW_BYTES`] of a file.
    pub fn preview(&self, file: &FileId) -> Option<&Fetched<FileText>> {
        self.text(file, TEXT_PREVIEW_BYTES as usize)
    }

    pub fn text(&self, file: &FileId, max_bytes: usize) -> Option<&Fetched<FileText>> {
        self.texts.get(&(file.clone(), max_bytes))
    }

    /// Whether the picture has to be asked for: it is not here and not on its way.
    fn wants_image(&mut self, url: &str) -> bool {
        touch(&mut self.image_order, &url.to_owned());
        if matches!(
            self.images.get(url),
            Some(Fetched::Waiting | Fetched::Ready(_))
        ) {
            return false;
        }
        self.images.insert(url.to_owned(), Fetched::Waiting);
        true
    }

    fn wants_text(&mut self, file: &FileId, max_bytes: usize) -> bool {
        let key = (file.clone(), max_bytes);
        touch(&mut self.text_order, &key);
        if matches!(
            self.texts.get(&key),
            Some(Fetched::Waiting | Fetched::Ready(_))
        ) {
            return false;
        }
        self.texts.insert(key, Fetched::Waiting);
        while self.texts.len() > TEXTS_KEPT {
            let Some(oldest) = self.text_order.pop_front() else {
                break;
            };
            self.texts.remove(&oldest);
        }
        true
    }

    /// Takes an answer for something still wanted.
    fn image_came(&mut self, url: &str, bytes: Fetched<Arc<[u8]>>) -> bool {
        if self.images.get(url) != Some(&Fetched::Waiting) {
            return false;
        }
        self.images.insert(url.to_owned(), bytes);
        let size = |held: Option<&Fetched<Arc<[u8]>>>| match held {
            Some(Fetched::Ready(bytes)) => bytes.len(),
            _ => 0,
        };
        let mut held: usize = self.images.values().map(|image| size(Some(image))).sum();
        // The newest stays whatever its size: somebody is waiting for it.
        let mut at = 0;
        while held > IMAGE_BYTES_KEPT && at + 1 < self.image_order.len() {
            let freed = size(self.images.get(&self.image_order[at]));
            if freed == 0 {
                at += 1;
                continue;
            }
            held -= freed;
            if let Some(oldest) = self.image_order.remove(at) {
                self.images.remove(&oldest);
                self.wanted_in.remove(&oldest);
            }
        }
        true
    }

    /// Forgets a picture. `true`: it was still to come.
    fn forget_image(&mut self, url: &str) -> bool {
        self.image_order.retain(|held| held != url);
        self.wanted_in.remove(url);
        self.images.remove(url) == Some(Fetched::Waiting)
    }
}

/// Where something was opened from: it closes when that is no longer on screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OpenedFrom {
    Feed,
    FilesTab,
}

/// What lies over the panes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Viewer {
    Image(ImageView),
    File(FileView),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageView {
    pub channel: ChannelId,
    pub from: OpenedFrom,
    /// The picture on show. It stays when its message goes.
    pub shown: GalleryItem,
    /// The pictures a step goes through, oldest first: every one the chat holds, or the one alone
    /// from a Files tab.
    pub items: Vec<GalleryItem>,
    pub(crate) cursor: GalleryCursor,
}

impl ImageView {
    /// Whether there is a picture in that direction.
    pub fn can_step(&self, step: Step) -> bool {
        crate::chat::desk::gallery_step(&self.items, &self.cursor.key, self.cursor.index, step)
            .is_some()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileView {
    pub channel: ChannelId,
    pub from: OpenedFrom,
    pub file: Attachment,
    pub kind: PreviewKind,
    /// A markdown file is shown as its source and not as it reads.
    pub as_source: bool,
}

impl Viewer {
    pub fn channel(&self) -> &ChannelId {
        match self {
            Self::Image(view) => &view.channel,
            Self::File(view) => &view.channel,
        }
    }

    pub fn opened_from(&self) -> OpenedFrom {
        match self {
            Self::Image(view) => view.from,
            Self::File(view) => view.from,
        }
    }
}

/// A file on its way to the disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transfer {
    /// The channel whose feed or Files tab it was asked from.
    pub channel: ChannelId,
    pub url: String,
    pub filename: String,
    pub received: u64,
    pub total: Option<u64>,
}

/// What was asked for a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileOp {
    MakePublic,
    MakePrivate,
    Delete,
}

/// The dialog of a file waiting in a composer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEdit {
    pub channel: ChannelId,
    pub file: u64,
    /// Why the last save was refused.
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilesLoad {
    First,
    More,
}

/// The list of one Files tab, the newest file first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileList {
    /// The search box as typed.
    pub query: String,
    pub filter: FileFilter,
    pub rows: Vec<ChannelFileEntry>,
    /// There may be older files.
    pub more: bool,
    /// The rows of the request before stay up meanwhile.
    pub loading: Option<FilesLoad>,
    pub error: Option<String>,
    asked: String,
    request: u64,
    search_at: Option<Instant>,
    /// The rows are not what the server has now, or none were asked for yet.
    stale: bool,
}

impl FileList {
    /// Whether the rows are narrowed by a search or a type.
    pub fn is_filtered(&self) -> bool {
        !self.asked.is_empty() || self.filter != FileFilter::All
    }

    /// Whether a list near its end should ask for older files.
    pub fn wants_more(&self) -> bool {
        self.more && self.loading.is_none() && self.error.is_none()
    }
}

/// What a view does with files.
#[derive(Debug, Clone)]
pub enum FileAction {
    /// The search box of a Files tab changed.
    Search {
        channel: ChannelId,
        query: String,
    },
    Filter {
        channel: ChannelId,
        filter: FileFilter,
    },
    /// The list is near its end.
    LoadMore(ChannelId),
    /// Ask again after an error.
    Reload(ChannelId),
    SetPublic {
        channel: ChannelId,
        file: FileId,
        public: bool,
    },
    /// Ask whether to delete a file. A Files tab that asks inline sends `Delete` instead.
    AskDelete {
        channel: ChannelId,
        file: FileId,
        name: String,
    },
    Delete {
        channel: ChannelId,
        file: FileId,
    },
    /// A picture of a message was clicked.
    OpenImage {
        channel: ChannelId,
        message: MessageId,
        file: FileId,
    },
    /// The picture of a link preview was clicked, by the preview's place in its message.
    OpenEmbed {
        channel: ChannelId,
        message: MessageId,
        embed: usize,
    },
    /// A file was opened: a picture of a Files tab, or a text file. Nothing for one the viewers
    /// cannot show.
    Open {
        channel: ChannelId,
        file: Attachment,
        from: OpenedFrom,
    },
    StepViewer(Step),
    /// A markdown file's Preview and Source tabs.
    ShowSource(bool),
    CloseViewer,
    /// A picture of the feed is about to be drawn and its bytes are needed.
    FetchImage {
        channel: ChannelId,
        file: Attachment,
    },
    /// A text file's card is about to be drawn.
    FetchPreview {
        channel: ChannelId,
        file: Attachment,
    },
    /// The view has decoded a picture, or it has left the screen: its bytes are not needed.
    ForgetImage {
        url: String,
    },
    /// Save a file where the user chose.
    Download {
        channel: ChannelId,
        url: String,
        filename: String,
        dest: PathBuf,
    },
}

impl ClientModel {
    pub(crate) fn act_on_files(&mut self, action: FileAction, now: Instant) {
        match action {
            FileAction::Search { channel, query } => {
                if let Some(list) = self.chat.file_lists.get_mut(&channel)
                    && list.query != query
                {
                    list.query = query;
                    list.search_at = Some(now + FILE_SEARCH_DELAY);
                    self.chat.mark(Changed::FILES);
                }
            }
            FileAction::Filter { channel, filter } => {
                if let Some(list) = self.chat.file_lists.get_mut(&channel)
                    && list.filter != filter
                {
                    list.filter = filter;
                    self.load_files(&channel);
                }
            }
            FileAction::LoadMore(channel) => self.load_more_files(&channel),
            FileAction::Reload(channel) => {
                if self.chat.file_lists.contains_key(&channel) {
                    self.load_files(&channel);
                }
            }
            FileAction::SetPublic {
                channel,
                file,
                public,
            } => {
                let op = if public {
                    FileOp::MakePublic
                } else {
                    FileOp::MakePrivate
                };
                if self.start_file_op(&channel, &file, op) {
                    self.chat.send(ChatCommand::SetFilePublic {
                        channel,
                        file_id: file,
                        public,
                    });
                }
            }
            FileAction::AskDelete {
                channel,
                file,
                name,
            } => {
                self.ui.open_menu = None;
                self.ui.confirm = Some(ConfirmDialog {
                    title: "Delete file".to_owned(),
                    body: format!("Are you sure you want to delete {name}? This cannot be undone."),
                    confirm_label: "Delete".to_owned(),
                    cancel_label: "Cancel".to_owned(),
                    action: ConfirmAction::DeleteFile { channel, file },
                });
                self.chat.mark(Changed::OVERLAY);
            }
            FileAction::Delete { channel, file } => self.delete_file(channel, file),
            FileAction::OpenImage {
                channel,
                message,
                file,
            } => self.open_feed_image(channel, &format!("{message}:{file}")),
            FileAction::OpenEmbed {
                channel,
                message,
                embed,
            } => self.open_feed_image(channel, &format!("{message}:e{embed}")),
            FileAction::Open {
                channel,
                file,
                from,
            } => self.open_file(channel, file, from),
            FileAction::StepViewer(step) => {
                if let Some(Viewer::Image(view)) = &mut self.chat.viewer
                    && view.cursor.step(&view.items, step)
                {
                    if let Some(item) = view.items.get(view.cursor.index) {
                        view.shown = item.clone();
                    }
                    self.chat.mark(Changed::VIEWER);
                    self.fetch_for_viewer();
                }
            }
            FileAction::ShowSource(on) => {
                if let Some(Viewer::File(view)) = &mut self.chat.viewer
                    && view.kind == PreviewKind::Markdown
                    && view.as_source != on
                {
                    view.as_source = on;
                    self.chat.mark(Changed::VIEWER);
                }
            }
            FileAction::CloseViewer => self.close_viewer(),
            FileAction::FetchImage { channel, file } => {
                if file.size <= INLINE_IMAGE_MAX_BYTES && self.chat.messages.epoch().is_some() {
                    self.chat.media.wanted_in.insert(file.url.clone(), channel);
                    self.fetch_image(file.url, INLINE_IMAGE_MAX_BYTES);
                }
            }
            FileAction::FetchPreview { channel, file } => {
                if preview_kind(&file.filename, &file.content_type).is_some()
                    && self.chat.messages.epoch().is_some()
                {
                    self.chat
                        .media
                        .wanted_in
                        .insert(file.id.to_string(), channel);
                    self.fetch_text(file, TEXT_PREVIEW_BYTES as usize);
                }
            }
            FileAction::ForgetImage { url } => {
                let viewed = matches!(&self.chat.viewer,
                    Some(Viewer::Image(view)) if view.shown.url == url);
                if !viewed && self.chat.media.forget_image(&url) {
                    self.chat.send(ChatCommand::CancelFetch { url });
                }
            }
            FileAction::Download {
                channel,
                url,
                filename,
                dest,
            } => {
                let req_id = self.chat.request();
                let sent = self.chat.send(ChatCommand::DownloadFile {
                    req_id,
                    url: url.clone(),
                    filename: filename.clone(),
                    dest,
                });
                if sent {
                    self.chat.downloads.insert(
                        req_id,
                        Transfer {
                            channel: channel.clone(),
                            url,
                            filename,
                            received: 0,
                            total: None,
                        },
                    );
                    self.mark_media(&channel);
                }
            }
        }
    }

    // ── Lists ──────────────────────────────────────────────────────────────

    /// Makes and drops lists after the Files tabs there are, and loads those in front.
    pub(crate) fn follow_files_tabs(&mut self, now: Instant) {
        let mut open = BTreeSet::new();
        let mut front = BTreeSet::new();
        let layout = &self.chat.layout;
        for pane in layout.panes() {
            for &tab in &pane.tabs {
                if let Some(Content::Files(channel)) = layout.tab(tab).map(|tab| &tab.content) {
                    open.insert(channel.clone());
                    if pane.active == Some(tab) {
                        front.insert(channel.clone());
                    }
                }
            }
        }
        self.chat
            .file_lists
            .retain(|channel, _| open.contains(channel));
        for channel in open {
            self.chat
                .file_lists
                .entry(channel)
                .or_insert_with(|| FileList {
                    stale: true,
                    ..FileList::default()
                });
        }
        for list in self.chat.file_lists.values_mut() {
            if list.search_at.is_some_and(|at| at <= now) {
                list.search_at = None;
                let query: String = list.query.trim().chars().take(FILE_SEARCH_MAX).collect();
                list.stale |= query != list.asked;
            }
        }
        for channel in front {
            if self.chat.file_lists[&channel].stale {
                self.load_files(&channel);
            }
        }
    }

    /// When a search box has been still for long enough.
    pub(crate) fn next_file_search(&self) -> Option<Instant> {
        self.chat
            .file_lists
            .values()
            .filter_map(|list| list.search_at)
            .min()
    }

    /// A channel's files may have changed, or with `None` any channel's. A list in front is asked
    /// for anew at once, another when it comes to the front.
    pub(crate) fn refresh_file_lists(&mut self, channel: Option<&ChannelId>) {
        for (listed, list) in &mut self.chat.file_lists {
            list.stale |= channel.is_none_or(|channel| channel == listed);
        }
    }

    fn load_files(&mut self, channel: &ChannelId) {
        if self.chat.messages.epoch().is_none() {
            return;
        }
        let req_id = self.chat.request();
        let Some(list) = self.chat.file_lists.get_mut(channel) else {
            return;
        };
        list.stale = false;
        list.search_at = None;
        list.asked = list.query.trim().chars().take(FILE_SEARCH_MAX).collect();
        list.request = req_id;
        list.loading = Some(FilesLoad::First);
        let (query, filter) = (list.asked.clone(), list.filter);
        self.chat.send(ChatCommand::ListChannelFiles {
            req_id,
            channel: channel.clone(),
            before: None,
            query,
            filter,
        });
        self.chat.mark(Changed::FILES);
    }

    fn load_more_files(&mut self, channel: &ChannelId) {
        let req_id = self.chat.request();
        let Some(list) = self.chat.file_lists.get_mut(channel) else {
            return;
        };
        let Some(last) = list.rows.last().map(|row| row.file.id.clone()) else {
            return;
        };
        if list.loading.is_some() || !list.more {
            return;
        }
        list.request = req_id;
        list.loading = Some(FilesLoad::More);
        list.error = None;
        let (query, filter) = (list.asked.clone(), list.filter);
        self.chat.send(ChatCommand::ListChannelFiles {
            req_id,
            channel: channel.clone(),
            before: Some(last),
            query,
            filter,
        });
        self.chat.mark(Changed::FILES);
    }

    pub(crate) fn on_files_page(
        &mut self,
        req_id: u64,
        channel: &ChannelId,
        result: Result<(Vec<ChannelFileEntry>, bool), RequestError>,
    ) {
        let Some(list) = self.chat.file_lists.get_mut(channel) else {
            return;
        };
        // An answer to a request that another has taken the place of.
        if list.request != req_id {
            return;
        }
        let first = list.loading.take() != Some(FilesLoad::More);
        match result {
            Ok((rows, more)) => {
                if first {
                    list.rows = rows;
                } else {
                    let held: BTreeSet<FileId> =
                        list.rows.iter().map(|row| row.file.id.clone()).collect();
                    list.rows
                        .extend(rows.into_iter().filter(|row| !held.contains(&row.file.id)));
                }
                list.more = more;
                list.error = None;
            }
            Err(error) if first => {
                list.rows.clear();
                list.more = false;
                list.error = Some(format!("Couldn't load files: {error}"));
            }
            Err(error) => list.error = Some(format!("Couldn't load more files: {error}")),
        }
        self.chat.mark(Changed::FILES);
    }

    // ── Changing a file ────────────────────────────────────────────────────

    /// Notes a request for a file. `false` when one is on its way already, or there is no session.
    fn start_file_op(&mut self, channel: &ChannelId, file: &FileId, op: FileOp) -> bool {
        let key = (channel.clone(), file.clone());
        if self.chat.messages.epoch().is_none() || self.chat.file_ops.contains_key(&key) {
            return false;
        }
        self.chat.file_ops.insert(key, op);
        self.mark_media(channel);
        true
    }

    pub(crate) fn delete_file(&mut self, channel: ChannelId, file: FileId) {
        if self.start_file_op(&channel, &file, FileOp::Delete) {
            self.chat.send(ChatCommand::DeleteFile {
                channel,
                file_id: file,
            });
        }
    }

    pub(crate) fn on_file_op(
        &mut self,
        channel: ChannelId,
        file: FileId,
        result: Result<(), RequestError>,
        now: Instant,
    ) {
        let op = self.chat.file_ops.remove(&(channel.clone(), file));
        self.mark_media(&channel);
        if let Err(error) = result {
            let what = match op {
                Some(FileOp::MakePublic) => "make file public",
                Some(FileOp::MakePrivate) => "make file private",
                Some(FileOp::Delete) => "delete file",
                None => "change file",
            };
            self.say_error(format!("Failed to {what}: {error}"), status_of(&error), now);
        }
    }

    /// Something about a file of a chat is to be drawn anew: in its feed and in its Files tab.
    fn mark_media(&mut self, channel: &ChannelId) {
        *self.chat.media_seen.entry(channel.clone()).or_default() += 1;
        self.chat.messages_changed = true;
        if self.chat.file_lists.contains_key(channel) {
            self.chat.mark(Changed::FILES);
        }
    }

    // ── Bytes and text ─────────────────────────────────────────────────────

    fn fetch_image(&mut self, url: String, max_bytes: u64) {
        if self.chat.messages.epoch().is_some() && self.chat.media.wants_image(&url) {
            self.chat.send(ChatCommand::FetchAttachmentBytes {
                url,
                max_bytes: usize::try_from(max_bytes).unwrap_or(usize::MAX),
            });
        }
    }

    fn fetch_text(&mut self, file: Attachment, max_bytes: usize) {
        if self.chat.messages.epoch().is_some() && self.chat.media.wants_text(&file.id, max_bytes) {
            self.chat.send(ChatCommand::FetchTextPreview {
                file_id: file.id,
                url: file.url,
                max_bytes,
            });
        }
    }

    pub(crate) fn on_file_bytes(&mut self, url: &str, result: Result<Arc<[u8]>, RequestError>) {
        let bytes = match result {
            Ok(bytes) => Fetched::Ready(bytes),
            Err(error) => Fetched::Failed(error.to_string()),
        };
        if !self.chat.media.image_came(url, bytes) {
            return;
        }
        if matches!(&self.chat.viewer, Some(Viewer::Image(view)) if view.shown.url == url) {
            self.chat.mark(Changed::VIEWER);
        }
        if let Some(channel) = self.chat.media.wanted_in.get(url).cloned() {
            self.mark_media(&channel);
        }
    }

    pub(crate) fn on_file_text(
        &mut self,
        file: FileId,
        max_bytes: usize,
        result: Result<(String, bool), RequestError>,
    ) {
        let key = (file, max_bytes);
        let Some(held) = self.chat.media.texts.get_mut(&key) else {
            return;
        };
        *held = match result {
            Ok((text, cut)) => Fetched::Ready(FileText {
                text: text.into(),
                cut,
            }),
            Err(error) => Fetched::Failed(error.to_string()),
        };
        if max_bytes == VIEWER_TEXT_BYTES {
            if matches!(&self.chat.viewer, Some(Viewer::File(view)) if view.file.id == key.0) {
                self.chat.mark(Changed::VIEWER);
            }
        } else if let Some(channel) = self.chat.media.wanted_in.get(key.0.as_str()).cloned() {
            self.mark_media(&channel);
        }
    }

    pub(crate) fn on_download_progress(&mut self, req_id: u64, received: u64, total: Option<u64>) {
        if let Some(transfer) = self.chat.downloads.get_mut(&req_id) {
            transfer.received = received;
            transfer.total = total;
            let channel = transfer.channel.clone();
            self.mark_media(&channel);
        }
    }

    pub(crate) fn on_download_finished(
        &mut self,
        req_id: u64,
        filename: &str,
        result: Result<PathBuf, RequestError>,
        now: Instant,
    ) {
        if let Some(transfer) = self.chat.downloads.remove(&req_id) {
            self.mark_media(&transfer.channel);
        }
        if let Err(error) = result {
            self.say_error(
                format!("Failed to download {filename}: {error}"),
                status_of(&error),
                now,
            );
        }
    }

    // ── The viewers ────────────────────────────────────────────────────────

    fn feed_images(&self, channel: &ChannelId) -> Vec<GalleryItem> {
        let rows = self.chat.messages.window(channel).rows();
        let mut items = feed_gallery(rows);
        for item in &mut items {
            item.author = Some(self.name_of(&item.author_id).to_owned());
        }
        items
    }

    fn open_feed_image(&mut self, channel: ChannelId, key: &str) {
        let items = self.feed_images(&channel);
        let cursor = GalleryCursor::open(&items, key);
        let Some(shown) = items.get(cursor.index).filter(|i| i.key == cursor.key) else {
            return;
        };
        self.open_viewer(Viewer::Image(ImageView {
            shown: shown.clone(),
            channel,
            from: OpenedFrom::Feed,
            items,
            cursor,
        }));
    }

    fn open_file(&mut self, channel: ChannelId, file: Attachment, from: OpenedFrom) {
        if file.kind == AttachmentKind::Image {
            let row = self
                .chat
                .file_lists
                .get(&channel)
                .and_then(|list| list.rows.iter().find(|row| row.file.id == file.id).cloned());
            let Some(row) = row else { return };
            let shown = GalleryItem {
                key: format!("{}:{}", row.message_id, file.id),
                author: Some(self.name_of(&row.uploader_id).to_owned()),
                message_id: row.message_id,
                author_id: row.uploader_id,
                ts: row.uploaded_at_ms,
                url: file.url,
                name: file.filename,
                size: Some(file.size),
            };
            let items = vec![shown.clone()];
            self.open_viewer(Viewer::Image(ImageView {
                cursor: GalleryCursor::open(&items, &shown.key),
                shown,
                channel,
                from,
                items,
            }));
        } else if let Some(kind) = preview_kind(&file.filename, &file.content_type) {
            self.open_viewer(Viewer::File(FileView {
                channel,
                from,
                file,
                kind,
                as_source: false,
            }));
        }
    }

    fn open_viewer(&mut self, viewer: Viewer) {
        if self.chat.messages.epoch().is_none() {
            return;
        }
        if self.ui.open_menu.take().is_some() {
            self.chat.mark(Changed::OVERLAY);
        }
        self.chat.viewer = Some(viewer);
        self.chat.mark(Changed::VIEWER);
        self.fetch_for_viewer();
    }

    pub(crate) fn close_viewer(&mut self) {
        match self.chat.viewer.take() {
            Some(Viewer::File(view)) => {
                // A megabyte of text is not kept for the next time.
                let key = (view.file.id, VIEWER_TEXT_BYTES);
                self.chat.media.texts.remove(&key);
                self.chat.media.text_order.retain(|held| held != &key);
            }
            Some(Viewer::Image(_)) => {}
            None => return,
        }
        self.chat.mark(Changed::VIEWER);
    }

    /// Asks for what the viewer shows, and for the pictures a step away.
    fn fetch_for_viewer(&mut self) {
        match self.chat.viewer.clone() {
            Some(Viewer::Image(view)) => {
                if view
                    .shown
                    .size
                    .is_none_or(|size| size <= VIEWER_IMAGE_MAX_BYTES)
                {
                    self.fetch_image(view.shown.url.clone(), VIEWER_IMAGE_MAX_BYTES);
                }
                let at = view.cursor.index;
                for beside in [at.checked_sub(1), at.checked_add(1)].into_iter().flatten() {
                    if let Some(item) = view.items.get(beside).filter(|i| should_preload(i.size)) {
                        self.fetch_image(item.url.clone(), VIEWER_IMAGE_MAX_BYTES);
                    }
                }
                // Kept the longest: a neighbour must not push out what is on show.
                touch(&mut self.chat.media.image_order, &view.shown.url);
            }
            Some(Viewer::File(view)) => self.fetch_text(view.file, VIEWER_TEXT_BYTES),
            None => {}
        }
    }

    /// Closes the viewer when what it was opened from has left the screen, and keeps its set of
    /// pictures the chat's.
    pub(crate) fn follow_viewer(&mut self) {
        let Some(viewer) = &self.chat.viewer else {
            return;
        };
        let channel = viewer.channel().clone();
        let shown = match viewer.opened_from() {
            OpenedFrom::Feed => self.chat.on_screen.contains(&channel),
            OpenedFrom::FilesTab => {
                let layout = &self.chat.layout;
                layout.panes().iter().any(|pane| {
                    layout
                        .front_tab(pane)
                        .is_some_and(|tab| tab.content == Content::Files(channel.clone()))
                })
            }
        };
        if !shown {
            self.close_viewer();
            return;
        }
        if !self.chat.messages_changed || viewer.opened_from() == OpenedFrom::FilesTab {
            return;
        }
        let items = self.feed_images(&channel);
        if let Some(Viewer::Image(view)) = &mut self.chat.viewer
            && view.items != items
        {
            view.cursor.seen(&items);
            if let Some(item) = items.iter().find(|item| item.key == view.shown.key) {
                view.shown = item.clone();
            }
            view.items = items;
            self.chat.mark(Changed::VIEWER);
        }
    }
}
