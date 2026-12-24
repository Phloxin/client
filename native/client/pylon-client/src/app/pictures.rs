//! Pictures for the views. The model says what to fetch and holds the bytes; here they are decoded
//! off the interface's thread into the window's one cache. A view asks for a picture in every
//! render that draws it, and is drawn anew when one it asked for is there.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    sync::Arc,
};

use gpui::{App, Context, DevicePixels, EntityId, RenderImage, Size, Window, size};
use pylon_chat_api::{Attachment, AttachmentKind, ChannelId, ChatEvent, Message, UploadSource};
use pylon_client_state::{
    Action, FileAction,
    files::{Fetched, INLINE_IMAGE_MAX_BYTES, Viewer},
};
use pylon_ui::{
    ImageCache, Picture, PictureError, decode_for_box, decode_full, picture_header,
    pictures::or_damaged, still_size_for_box,
};

use super::ClientApp;

/// How many pictures are decoded at a time: one of a large photograph can take 50 MiB meanwhile.
const DECODES_AT_ONCE: usize = 4;

/// Which picture, and in which form it is kept.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum PictureKey {
    /// A file of the server, by its address, at the size of its box.
    Boxed(String),
    /// The same in its own size, for the viewer.
    Whole(String),
    /// The same at the size the viewer has room for. Apart from the feed's, whose box is smaller:
    /// a copy made for the one looks rough in the other.
    Fitted(String),
    /// The same as a thumbnail in a list: a square that the picture fills. Apart from the feed's,
    /// so that neither is decoded anew for the other.
    Thumbnail(String),
    /// A file that waits in a composer, by its number there.
    Waiting(ChannelId, u64),
}

/// A picture as a view draws it.
#[derive(Clone, Debug)]
pub struct ShownPicture {
    /// GPUI plays an animation only in an `img` that has an id.
    pub image: Arc<RenderImage>,
    /// The size of the original, whatever size `image` has.
    pub width: u32,
    pub height: u32,
}

/// What there is of a picture that a view asked for.
#[derive(Clone, Debug)]
pub enum PictureState {
    Ready(ShownPicture),
    /// On its way. The view that asked is drawn anew when it is here.
    Loading,
    /// Not fetched: larger than the feed takes. A file card stands for it.
    TooLarge,
    /// It could not be fetched or is no picture, and why.
    Failed(String),
}

/// What is known of a picture beside its pixels, also after the cache let go of them.
#[derive(Clone, Copy, Debug)]
struct Known {
    width: u32,
    height: u32,
    /// The size it was decoded at.
    decoded: (u32, u32),
    /// An animation, which is decoded again only for a box it is too small for.
    moving: bool,
    /// The box of the latest decode, whether or not it gave a copy.
    tried: Option<Size<DevicePixels>>,
    /// The box that showed it largest of those it was asked in since the window's scale changed:
    /// the copy is made for that one, so that a smaller view or window decodes nothing.
    largest: Option<Size<DevicePixels>>,
}

impl Known {
    /// How large the picture is shown in a box, against its own size.
    fn scale_in(&self, shown_in: Size<DevicePixels>) -> f32 {
        let (width, height) = (self.width.max(1) as f32, self.height.max(1) as f32);
        (shown_in.width.0 as f32 / width)
            .min(shown_in.height.0 as f32 / height)
            .min(1.0)
    }

    /// Of a box asked in before and another, the one that shows the picture larger.
    fn larger(
        &self,
        before: Option<Size<DevicePixels>>,
        other: Size<DevicePixels>,
    ) -> Size<DevicePixels> {
        match before {
            Some(before) if self.scale_in(before) >= self.scale_in(other) => before,
            _ => other,
        }
    }

    /// Whether the copy held is to be decoded again for this box.
    fn wants_another(&self, shown_in: Size<DevicePixels>, thumbnail: bool) -> bool {
        // Never twice for one box: what cannot be read again would be tried without end.
        if self.tried == Some(shown_in) {
            return false;
        }
        let room = if thumbnail {
            filling(self.width, self.height, shown_in)
        } else {
            shown_in
        };
        if self.moving {
            (self.decoded.0 as f32) + 1.0 < self.width as f32 * self.scale_in(room)
        } else {
            // At any other size than the one made for the box, fine lines come and go in a
            // pattern, or are blurred.
            self.decoded != still_size_for_box(self.width, self.height, room)
        }
    }
}

/// The box a picture of `width` x `height` is decoded for to fill `square` with its shorter side, as
/// a thumbnail draws it. A picture smaller than the square keeps its own size.
fn filling(width: u32, height: u32, square: Size<DevicePixels>) -> Size<DevicePixels> {
    let side = u64::try_from(square.width.0.max(square.height.0))
        .unwrap_or(0)
        .max(1);
    let shorter = u64::from(width.min(height)).max(1);
    // Whole numbers, and the longer side rounded up: the shorter one is then what limits the copy,
    // and comes out at the square's side exactly.
    let along = |length: u32| {
        let shown = if shorter > side {
            (u64::from(length) * side).div_ceil(shorter)
        } else {
            u64::from(length)
        };
        DevicePixels(i32::try_from(shown).unwrap_or(i32::MAX))
    };
    size(along(width), along(height))
}

enum Source {
    Bytes(Arc<[u8]>),
    File(PathBuf),
}

struct Job {
    key: PictureKey,
    source: Source,
    /// `None`: at its own size.
    shown_in: Option<Size<DevicePixels>>,
    /// The window's scale when it was asked for.
    scale: f32,
}

#[derive(Default)]
pub(super) struct Pictures {
    pub(super) cache: ImageCache<PictureKey>,
    known: HashMap<PictureKey, Known>,
    failed: HashMap<PictureKey, String>,
    /// Who is to be drawn anew for which picture, and the box each picture was last asked for in.
    asked: HashMap<PictureKey, Asked>,
    /// The held pictures asked for since it was last settled which of them to decode again: who
    /// asked, and the box of those that shows the picture largest.
    wanted: HashMap<PictureKey, Asked>,
    /// Waiting to be decoded or being decoded.
    under_way: HashSet<PictureKey>,
    queue: VecDeque<Job>,
    running: usize,
    /// The scale of the window that the boxes are counted at.
    scale: f32,
    /// Moves when all pictures go: what was being decoded then is not taken in.
    turn: u64,
    /// How many decodes were asked for, for tests to see that there are no more than there should.
    #[cfg(test)]
    pub(super) decodes: usize,
}

#[derive(Default)]
struct Asked {
    views: HashSet<EntityId>,
    shown_in: Option<Size<DevicePixels>>,
}

/// What a file of the server can be held as.
fn every_form(url: &str) -> [PictureKey; 4] {
    [
        PictureKey::Boxed,
        PictureKey::Whole,
        PictureKey::Fitted,
        PictureKey::Thumbnail,
    ]
    .map(|form| form(url.to_owned()))
}

/// Where the pictures of a message lie: those of its files and of its link previews.
fn addresses_in(message: &Message) -> Vec<&str> {
    let files = message.attachments.iter().map(|file| file.url.as_str());
    let embeds = message.embeds.iter();
    let embeds = embeds.flat_map(|embed| [&embed.image, &embed.thumbnail]);
    files
        .chain(embeds.flatten().map(|media| media.url.as_str()))
        .collect()
}

/// The bytes at which a test has the decoder panic.
#[cfg(test)]
pub(super) const PANICS: &[u8] = b"panic";

fn decode(job: Job) -> Result<Picture, String> {
    let bytes: Arc<[u8]> = match job.source {
        Source::Bytes(bytes) => bytes,
        Source::File(path) => std::fs::read(path).map_err(|err| err.to_string())?.into(),
    };
    or_damaged(|| {
        #[cfg(test)]
        assert!(*bytes != *PANICS, "a decoder that panics");
        match job.shown_in {
            // A thumbnail's box depends on the picture's proportions, which are read first.
            Some(square) if matches!(job.key, PictureKey::Thumbnail(_)) => {
                let header = picture_header(&bytes)?;
                decode_for_box(&bytes, filling(header.width, header.height, square))
            }
            Some(shown_in) => decode_for_box(&bytes, shown_in),
            None => decode_full(&bytes),
        }
    })
    .map_err(|err: PictureError| err.to_string())
}

impl ClientApp {
    /// For the window's root view, at the start of each of its renders: what the frame before
    /// showed and this one does not may then leave the cache.
    pub fn begin_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pictures.cache.begin_frame(window, cx);
        self.follow_scale(window.scale_factor());
    }

    /// A change of the window's scale makes every box another one, so which box showed a picture
    /// largest is counted anew from here.
    fn follow_scale(&mut self, scale: f32) {
        if self.pictures.scale != scale {
            self.pictures.scale = scale;
            for known in self.pictures.known.values_mut() {
                known.largest = None;
            }
        }
    }

    /// A picture of a message, for a box of this many device pixels at most. `view` is who asks,
    /// to be drawn anew when it is there.
    pub fn picture(
        &mut self,
        view: EntityId,
        channel: &ChannelId,
        file: &Attachment,
        shown_in: Size<DevicePixels>,
        cx: &mut Context<Self>,
    ) -> PictureState {
        let key = PictureKey::Boxed(file.url.clone());
        self.file_picture(key, view, channel, file, shown_in, cx)
    }

    /// A picture of a message for a list's thumbnail, which it fills: a square of this many device
    /// pixels a side.
    pub fn thumbnail(
        &mut self,
        view: EntityId,
        channel: &ChannelId,
        file: &Attachment,
        square: Size<DevicePixels>,
        cx: &mut Context<Self>,
    ) -> PictureState {
        let key = PictureKey::Thumbnail(file.url.clone());
        self.file_picture(key, view, channel, file, square, cx)
    }

    /// A file of the server as `key` holds it, fetched when nothing of it is here.
    fn file_picture(
        &mut self,
        key: PictureKey,
        view: EntityId,
        channel: &ChannelId,
        file: &Attachment,
        shown_in: Size<DevicePixels>,
        cx: &mut Context<Self>,
    ) -> PictureState {
        if file.size > INLINE_IMAGE_MAX_BYTES {
            return PictureState::TooLarge;
        }
        let state = self.picture_state(view, &key, Some(shown_in), cx);
        if matches!(state, PictureState::Loading) && !self.pictures.under_way.contains(&key) {
            match self.model.chat.media.image(&file.url) {
                Some(Fetched::Ready(bytes)) => {
                    let source = Source::Bytes(Arc::clone(bytes));
                    self.decode_picture(key, source, Some(shown_in), cx);
                }
                Some(Fetched::Failed(reason)) => return PictureState::Failed(reason.clone()),
                Some(Fetched::Waiting) => {}
                None => {
                    // The model is not changed in the middle of a render.
                    let fetch = Action::Files(FileAction::FetchImage {
                        channel: channel.clone(),
                        file: file.clone(),
                    });
                    self.act_later(fetch, cx);
                }
            }
        }
        state
    }

    /// A channel's own icon. `None` when it has none.
    pub fn channel_icon(
        &mut self,
        view: EntityId,
        channel: &ChannelId,
        shown_in: Size<DevicePixels>,
        cx: &mut Context<Self>,
    ) -> Option<PictureState> {
        let channels = &self.model.core.directory.channels;
        let icon = channels
            .iter()
            .find(|held| &held.id == channel)?
            .icon
            .clone()?;
        // A file of the server like any other, only that no message has it.
        let file = Attachment {
            id: channel.clone(),
            filename: String::new(),
            content_type: String::new(),
            size: 0,
            url: icon,
            share_url: None,
            description: None,
            public: false,
            kind: AttachmentKind::Image,
        };
        Some(self.picture(view, channel, &file, shown_in, cx))
    }

    /// The picture the viewer has open, or one beside it, in its own size. The model fetches it by
    /// itself.
    pub fn whole_picture(
        &mut self,
        view: EntityId,
        url: &str,
        cx: &mut Context<Self>,
    ) -> PictureState {
        let key = PictureKey::Whole(url.to_owned());
        self.viewed_picture(view, key, url, None, cx)
    }

    /// The same picture as [`Self::whole_picture`] gives, for a box of this many device pixels at
    /// most: scaled down that far on screen, a large one looks rough.
    pub fn fitted_picture(
        &mut self,
        view: EntityId,
        url: &str,
        shown_in: Size<DevicePixels>,
        cx: &mut Context<Self>,
    ) -> PictureState {
        let key = PictureKey::Fitted(url.to_owned());
        self.viewed_picture(view, key, url, Some(shown_in), cx)
    }

    /// Decoded from the bytes the model has for the viewer; nothing is fetched for it here.
    fn viewed_picture(
        &mut self,
        view: EntityId,
        key: PictureKey,
        url: &str,
        shown_in: Option<Size<DevicePixels>>,
        cx: &mut Context<Self>,
    ) -> PictureState {
        let state = self.picture_state(view, &key, shown_in, cx);
        if matches!(state, PictureState::Loading) && !self.pictures.under_way.contains(&key) {
            match self.model.chat.media.image(url) {
                Some(Fetched::Ready(bytes)) => {
                    let source = Source::Bytes(Arc::clone(bytes));
                    self.decode_picture(key, source, shown_in, cx);
                }
                Some(Fetched::Failed(reason)) => return PictureState::Failed(reason.clone()),
                Some(Fetched::Waiting) | None => {}
            }
        }
        state
    }

    /// A picture that waits in a chat's composer, by its number there.
    pub fn waiting_picture(
        &mut self,
        view: EntityId,
        channel: &ChannelId,
        file: u64,
        shown_in: Size<DevicePixels>,
        cx: &mut Context<Self>,
    ) -> PictureState {
        let Some(source) = self.waiting_source(channel, file) else {
            return PictureState::Failed("the file is gone".into());
        };
        let key = PictureKey::Waiting(channel.clone(), file);
        let state = self.picture_state(view, &key, Some(shown_in), cx);
        if matches!(state, PictureState::Loading) && !self.pictures.under_way.contains(&key) {
            self.decode_picture(key, source, Some(shown_in), cx);
        }
        state
    }

    /// The size of a picture's original, once it was decoded: for laying out its box before the
    /// pixels are here again.
    pub fn picture_size(&self, key: &PictureKey) -> Option<(u32, u32)> {
        self.pictures
            .known
            .get(key)
            .map(|known| (known.width, known.height))
    }

    /// Whether a picture could not be fetched or read. It stays so until it is asked for again.
    pub fn picture_failed(&self, key: &PictureKey) -> bool {
        let refused = |url: &str| {
            let fetched = self.model.chat.media.image(url);
            matches!(fetched, Some(Fetched::Failed(_)))
        };
        self.pictures.failed.contains_key(key)
            || match key {
                PictureKey::Boxed(url)
                | PictureKey::Whole(url)
                | PictureKey::Fitted(url)
                | PictureKey::Thumbnail(url) => refused(url),
                PictureKey::Waiting(..) => false,
            }
    }

    /// Asks for a picture again that could not be fetched or read.
    pub fn retry_picture(
        &mut self,
        channel: &ChannelId,
        file: &Attachment,
        cx: &mut Context<Self>,
    ) {
        for key in every_form(&file.url) {
            self.pictures.failed.remove(&key);
        }
        self.act(
            Action::Files(FileAction::ForgetImage {
                url: file.url.clone(),
            }),
            cx,
        );
        self.act(
            Action::Files(FileAction::FetchImage {
                channel: channel.clone(),
                file: file.clone(),
            }),
            cx,
        );
    }

    /// Takes a picture out of the cache: nobody will ask for it again.
    pub fn forget_picture(&mut self, key: &PictureKey, cx: &mut Context<Self>) {
        let pictures = &mut self.pictures;
        pictures.known.remove(key);
        pictures.failed.remove(key);
        pictures.asked.remove(key);
        pictures.wanted.remove(key);
        pictures.queue.retain(|job| &job.key != key);
        if !pictures.under_way.contains(key) && !pictures.cache.contains(key) {
            return;
        }
        pictures.under_way.remove(key);
        let (app, key) = (cx.entity(), key.clone());
        self.in_window(cx, move |window, cx| {
            app.update(cx, |app, cx| app.pictures.cache.remove(&key, window, cx));
        });
    }

    /// Every picture goes with the session it came from.
    pub(super) fn forget_all_pictures(&mut self, cx: &mut Context<Self>) {
        let pictures = &mut self.pictures;
        pictures.turn += 1;
        pictures.known.clear();
        pictures.failed.clear();
        pictures.asked.clear();
        pictures.wanted.clear();
        pictures.under_way.clear();
        pictures.queue.clear();
        if pictures.cache.stats().pictures == 0 {
            return;
        }
        let app = cx.entity();
        self.in_window(cx, move |window, cx| {
            app.update(cx, |app, cx| app.pictures.cache.clear(window, cx));
        });
    }

    /// The pictures that an event of the chat takes away: a deleted message's, a deleted file's.
    /// Looked up before the model hears of it.
    pub(super) fn pictures_lost_by(&self, event: &ChatEvent) -> Vec<PictureKey> {
        let (channel, message, kept) = match event {
            ChatEvent::MessageDeleted {
                channel,
                message_id,
                ..
            } => (channel, message_id, Vec::new()),
            ChatEvent::MessageUpdated { channel, message } => {
                (channel, &message.id, addresses_in(message))
            }
            _ => return Vec::new(),
        };
        let chat = &self.model.chat;
        // The picture on show stays when its message goes.
        let viewed = match &chat.viewer {
            Some(Viewer::Image(view)) => Some(view.shown.url.as_str()),
            _ => None,
        };
        let Some(before) = chat.messages.window(channel).message(message) else {
            return Vec::new();
        };
        addresses_in(before)
            .into_iter()
            .filter(|url| !kept.contains(url))
            .flat_map(|url| {
                let viewed = viewed == Some(url);
                every_form(url).into_iter().filter(move |key| {
                    !viewed || matches!(key, PictureKey::Boxed(_) | PictureKey::Thumbnail(_))
                })
            })
            .collect()
    }

    /// Drops the pictures of files that no longer wait in a composer.
    pub(super) fn follow_waiting_pictures(&mut self, cx: &mut Context<Self>) {
        let pictures = &self.pictures;
        let gone: Vec<PictureKey> = pictures
            .known
            .keys()
            .chain(pictures.failed.keys())
            .chain(&pictures.under_way)
            .filter(|key| match key {
                PictureKey::Waiting(channel, file) => {
                    let waiting = self.model.chat.pending_files(channel);
                    waiting.iter().all(|held| held.id != *file)
                }
                _ => false,
            })
            .cloned()
            .collect();
        for key in gone {
            self.forget_picture(&key, cx);
        }
    }

    /// A file's bytes came, or were refused. If a view asked for the picture it is decoded at once,
    /// without waiting for the view to ask again.
    pub(super) fn picture_bytes_came(&mut self, url: &str, cx: &mut Context<Self>) {
        for key in every_form(url) {
            let Some(asked) = self.pictures.asked.get(&key) else {
                continue;
            };
            let shown_in = asked.shown_in;
            match self.model.chat.media.image(url) {
                Some(Fetched::Ready(bytes)) if !self.pictures.under_way.contains(&key) => {
                    let source = Source::Bytes(Arc::clone(bytes));
                    self.decode_picture(key, source, shown_in, cx);
                }
                Some(Fetched::Failed(_)) => self.tell_askers(&key, cx),
                _ => {}
            }
        }
    }

    /// What is here of a picture, noting who asks when that is not all.
    fn picture_state(
        &mut self,
        view: EntityId,
        key: &PictureKey,
        shown_in: Option<Size<DevicePixels>>,
        cx: &mut Context<Self>,
    ) -> PictureState {
        let pictures = &mut self.pictures;
        if let Some(reason) = pictures.failed.get(key) {
            return PictureState::Failed(reason.clone());
        }
        let known = pictures.known.get(key).copied();
        let Some((image, known)) = pictures.cache.show(key).zip(known) else {
            // Nothing of it is held: what it was asked in before says nothing about the copy to
            // make now.
            if let Some(known) = pictures.known.get_mut(key) {
                known.largest = None;
            }
            let asked = pictures.asked.entry(key.clone()).or_default();
            asked.views.insert(view);
            asked.shown_in = shown_in;
            return PictureState::Loading;
        };
        if let Some(shown_in) = shown_in {
            self.want(view, key, known, shown_in, cx);
        }
        PictureState::Ready(ShownPicture {
            image,
            width: known.width,
            height: known.height,
        })
    }

    /// Notes the box a held picture is asked for in. Whether it is decoded again is settled once
    /// the whole drawing has asked, by the box that shows it largest: two views of one picture at
    /// different sizes would otherwise have it decoded for each in turns.
    fn want(
        &mut self,
        view: EntityId,
        key: &PictureKey,
        known: Known,
        shown_in: Size<DevicePixels>,
        cx: &mut Context<Self>,
    ) {
        if self.pictures.wanted.is_empty() {
            let app = cx.entity();
            cx.defer(move |cx| app.update(cx, Self::settle_held_pictures));
        }
        let wanted = self.pictures.wanted.entry(key.clone()).or_default();
        wanted.views.insert(view);
        wanted.shown_in = Some(known.larger(wanted.shown_in, shown_in));
    }

    /// Decodes again what is held at another size than it is to have: after the window moved to a
    /// screen of another scale, or when a picture is shown larger than it was so far.
    fn settle_held_pictures(&mut self, cx: &mut Context<Self>) {
        for (key, wanted) in std::mem::take(&mut self.pictures.wanted) {
            let (Some(shown_in), Some(known)) =
                (wanted.shown_in, self.pictures.known.get_mut(&key))
            else {
                continue;
            };
            let largest = known.larger(known.largest, shown_in);
            known.largest = Some(largest);
            if !known.wants_another(largest, matches!(key, PictureKey::Thumbnail(_))) {
                continue;
            }
            let asked = self.pictures.asked.entry(key.clone()).or_default();
            asked.views.extend(wanted.views);
            asked.shown_in = Some(largest);
            self.decode_again(key, largest, cx);
        }
    }

    /// Decodes a held picture for another box, if what it was made from is still here. The copy
    /// held is drawn until the new one is there.
    fn decode_again(
        &mut self,
        key: PictureKey,
        shown_in: Size<DevicePixels>,
        cx: &mut Context<Self>,
    ) {
        if self.pictures.under_way.contains(&key) {
            return;
        }
        let source = match &key {
            PictureKey::Boxed(url) | PictureKey::Fitted(url) | PictureKey::Thumbnail(url) => {
                match self.model.chat.media.image(url) {
                    Some(Fetched::Ready(bytes)) => Some(Source::Bytes(Arc::clone(bytes))),
                    _ => None,
                }
            }
            PictureKey::Waiting(channel, file) => self.waiting_source(channel, *file),
            PictureKey::Whole(_) => None,
        };
        if let Some(source) = source {
            self.decode_picture(key, source, Some(shown_in), cx);
        }
    }

    fn waiting_source(&self, channel: &ChannelId, file: u64) -> Option<Source> {
        let waiting = self.model.chat.pending_files(channel);
        let file = waiting.iter().find(|held| held.id == file)?;
        Some(match &file.source {
            UploadSource::Path(path) => Source::File(path.clone()),
            UploadSource::Bytes(bytes) => Source::Bytes(Arc::clone(bytes)),
        })
    }

    fn decode_picture(
        &mut self,
        key: PictureKey,
        source: Source,
        shown_in: Option<Size<DevicePixels>>,
        cx: &mut Context<Self>,
    ) {
        #[cfg(test)]
        {
            self.pictures.decodes += 1;
        }
        self.pictures.under_way.insert(key.clone());
        self.pictures.queue.push_back(Job {
            key,
            source,
            shown_in,
            scale: self.pictures.scale,
        });
        self.decode_next(cx);
    }

    fn decode_next(&mut self, cx: &mut Context<Self>) {
        while self.pictures.running < DECODES_AT_ONCE {
            let Some(job) = self.pictures.queue.pop_front() else {
                return;
            };
            self.pictures.running += 1;
            let (key, turn) = (job.key.clone(), self.pictures.turn);
            let (shown_in, scale) = (job.shown_in, job.scale);
            // One that ends without an answer is a picture that failed: waited for in the other
            // way, it would end the program.
            let decoded = cx.background_executor().spawn(async move { decode(job) });
            let decoded = decoded.fallible();
            cx.spawn(async move |this, cx| {
                let decoded = decoded.await;
                let decoded = decoded.unwrap_or_else(|| Err("it was not decoded".into()));
                let _ = this.update(cx, |app, cx| {
                    app.pictures.running -= 1;
                    if app.pictures.turn == turn && app.pictures.under_way.remove(&key) {
                        app.take_in_picture(key, (shown_in, scale), decoded, cx);
                    }
                    app.decode_next(cx);
                });
            })
            .detach();
        }
    }

    fn take_in_picture(
        &mut self,
        key: PictureKey,
        (shown_in, scale): (Option<Size<DevicePixels>>, f32),
        decoded: Result<Picture, String>,
        cx: &mut Context<Self>,
    ) {
        if let Some(known) = self.pictures.known.get_mut(&key) {
            known.tried = shown_in;
        }
        let picture = match decoded {
            Ok(picture) => picture,
            Err(reason) => {
                // One that is held already stays as it is.
                if !self.pictures.cache.contains(&key) {
                    self.pictures.failed.insert(key.clone(), reason);
                }
                self.tell_askers(&key, cx);
                return;
            }
        };
        let size = picture.image.size(0);
        let side = |pixels: DevicePixels| u32::try_from(pixels.0).unwrap_or(0);
        let mut known = Known {
            width: picture.width,
            height: picture.height,
            decoded: (side(size.width), side(size.height)),
            moving: picture.is_animated(),
            tried: shown_in,
            largest: self.pictures.known.get(&key).and_then(|held| held.largest),
        };
        // The box it was decoded for counts as asked in, unless the scale changed meanwhile.
        if let Some(asked) = shown_in.filter(|_| scale == self.pictures.scale) {
            known.largest = Some(known.larger(known.largest, asked));
        }
        self.pictures.known.insert(key.clone(), known);
        let (app, turn) = (cx.entity(), self.pictures.turn);
        self.in_window(cx, move |window, cx| {
            app.update(cx, |app, cx| {
                // Forgotten since.
                if app.pictures.turn != turn || !app.pictures.known.contains_key(&key) {
                    return;
                }
                app.pictures
                    .cache
                    .insert(key.clone(), picture.image, window, cx);
                app.tell_askers(&key, cx);
            });
        });
    }

    /// Draws the views anew that asked for a picture, once.
    fn tell_askers(&mut self, key: &PictureKey, cx: &mut App) {
        let asked = self.pictures.asked.remove(key);
        for view in asked.into_iter().flat_map(|asked| asked.views) {
            cx.notify(view);
        }
    }

    /// Does an action when what is going on now is over.
    pub(super) fn act_later(&self, action: Action, cx: &mut Context<Self>) {
        let app = cx.entity();
        cx.defer(move |cx| app.update(cx, |app, cx| app.act(action, cx)));
    }

    #[cfg(test)]
    pub(super) fn pictures_held(&self) -> usize {
        self.pictures.cache.stats().pictures
    }
}
