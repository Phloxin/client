// The picture and file viewers, over the panes.
//
// Mounted by the window's root over the panes and under the dialogs; drawn while `m.chat.viewer`
// holds something. The video under it goes on.
//
// Reads `m.chat.viewer`, `m.chat.media.text(id, VIEWER_TEXT_BYTES)`, `m.chat.downloads`; pictures come
// from the program.
//
// Sends `FileAction::{StepViewer, CloseViewer}`. What to fetch follows from what is open, in the model.

use std::{cell::RefCell, rc::Rc, sync::Arc};

use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, Focusable, RenderImage, Task, Window, deferred,
    div, prelude::*, px,
};
use pylon_chat_api::{Attachment, AttachmentKind, ChannelId, FileId};
use pylon_client_state::{
    Action, Changed, ClientModel, FileAction,
    chat::desk::{PreviewKind, Step, should_preload},
    files::{Fetched, FileText, ImageView, VIEWER_IMAGE_MAX_BYTES, VIEWER_TEXT_BYTES, Viewer},
};
use pylon_ui::{
    theme,
    widgets::{
        markdown_view::{
            MarkdownEvent, MarkdownLook, MarkdownOptions, MarkdownSelection, MarkdownView,
            PreparedMarkdown,
        },
        viewers::{
            self, Download, FileContents, FileKind, FileViewer, FileViewerEvent, GalleryMove,
            ImageItem, ImageViewer, ImageViewerEvent,
        },
    },
};

use crate::{
    app::{PictureState, ShownPicture},
    views::{
        attachment_inline::attachments::{self, calls},
        connection::ViewApp,
        embed_card,
    },
};

pub struct ViewersView {
    app: ViewApp,
    shown: Option<Shown>,
    /// A picture viewer dissolving out after closing, while clicks pass through underneath it.
    leaving: Option<Entity<ImageViewer>>,
    /// What had the keyboard before the viewer opened.
    focus_before: Option<FocusHandle>,
    selection: Option<MarkdownSelection>,
}

enum Shown {
    Picture(PictureShown),
    File(FileShown),
}

struct PictureShown {
    viewer: Entity<ImageViewer>,
    downloading: bool,
}

struct FileShown {
    viewer: Entity<FileViewer>,
    file: FileId,
    contents: Told,
    downloading: bool,
    /// The markdown as it is drawn, once it is made.
    prepared: Rc<RefCell<Option<Arc<PreparedMarkdown>>>>,
    preparing: Option<Task<()>>,
    #[cfg(test)]
    times_prepared: usize,
}

/// What of the file its viewer was told last.
#[derive(PartialEq)]
enum Told {
    Loading,
    Failed(String),
    /// The text, by where it lies.
    Ready(*const u8),
}

/// The picture to show, as the model has it.
struct Picture {
    channel: ChannelId,
    url: String,
    item: ImageItem,
    bytes: Option<u64>,
    /// The addresses of the pictures a step away that are fetched ahead.
    beside: Vec<String>,
    downloading: bool,
}

struct TextFile {
    channel: ChannelId,
    file: Attachment,
    kind: PreviewKind,
    text: Option<Fetched<FileText>>,
    downloading: bool,
}

enum Wanted {
    Picture(Picture),
    File(TextFile),
}

fn picture_of(m: &ClientModel, view: &ImageView) -> Picture {
    let shown = &view.shown;
    let place = view.items.iter().position(|item| item.key == shown.key);
    let beside = place
        .into_iter()
        .flat_map(|at| [at.checked_sub(1), at.checked_add(1)])
        .flatten()
        .filter_map(|at| view.items.get(at))
        .filter(|item| should_preload(item.size))
        .map(|item| item.url.clone())
        .collect();
    Picture {
        channel: view.channel.clone(),
        url: shown.url.clone(),
        item: ImageItem {
            key: shown.key.clone().into(),
            name: shown.name.clone().into(),
            meta: Some(
                match (&shown.author, m.short_date_time(shown.ts)) {
                    (Some(author), sent) => format!("{author} · {sent}"),
                    (None, sent) => sent,
                }
                .into(),
            ),
            gallery: view.items.len() > 1,
            position: place.map(|at| (at + 1, view.items.len())),
            has_previous: view.can_step(Step::Older),
            has_next: view.can_step(Step::Newer),
            ..ImageItem::default()
        },
        bytes: shown.size,
        beside,
        downloading: is_downloading(m, &shown.url),
    }
}

fn is_downloading(m: &ClientModel, url: &str) -> bool {
    attachments::download_of(m, url) != Download::Idle
}

fn wanted(m: &ClientModel) -> Option<Wanted> {
    Some(match m.chat.viewer.as_ref()? {
        Viewer::Image(view) => Wanted::Picture(picture_of(m, view)),
        Viewer::File(view) => Wanted::File(TextFile {
            channel: view.channel.clone(),
            file: view.file.clone(),
            kind: view.kind,
            text: m.chat.media.text(&view.file.id, VIEWER_TEXT_BYTES).cloned(),
            downloading: is_downloading(m, &view.file.url),
        }),
    })
}

impl ViewersView {
    pub(crate) fn new(app: ViewApp, cx: &mut Context<Self>) -> Self {
        app.subscribe(cx, |view, changed, cx| {
            // A download tells of itself through the chat's feed or its list of files.
            let downloads = Changed::FILES | Changed::CHAT_FEED;
            if changed.intersects(Changed::VIEWER)
                || (view.shown.is_some() && changed.intersects(downloads))
            {
                cx.notify();
            }
        })
        .detach();
        Self {
            app,
            shown: None,
            leaving: None,
            focus_before: None,
            selection: None,
        }
    }

    fn restore_focus(&mut self, shown: &Shown, window: &mut Window, cx: &mut Context<Self>) {
        let focus = match shown {
            Shown::Picture(shown) => shown.viewer.focus_handle(cx),
            Shown::File(shown) => shown.viewer.focus_handle(cx),
        };
        if let Some(before) = self.focus_before.take()
            && focus.contains_focused(window, cx)
        {
            window.focus(&before, cx);
        }
    }

    /// Takes the viewer away at once, dropping any fade-out under way.
    fn drop_viewer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.leaving = None;
        if let Some(shown) = self.shown.take() {
            self.restore_focus(&shown, window, cx);
        }
    }

    /// Closes the open viewer, letting a picture viewer fade out when overlay motion is on.
    fn close_viewer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(shown) = self.shown.take() else {
            return;
        };
        self.restore_focus(&shown, window, cx);
        if let Shown::Picture(shown) = shown {
            let viewer = shown.viewer;
            let id = viewer.entity_id();
            let me = cx.weak_entity();
            let fading = viewer.update(cx, |viewer, cx| {
                viewer.fade_out(
                    move |cx| {
                        let _ = me.update(cx, |view, cx| {
                            if view.leaving.as_ref().is_some_and(|v| v.entity_id() == id) {
                                view.leaving = None;
                                cx.notify();
                            }
                        });
                    },
                    cx,
                )
            });
            if fading {
                self.leaving = Some(viewer);
            }
        }
    }

    // ── Pictures ───────────────────────────────────────────────────────────

    fn sync_picture(&mut self, wanted: Picture, window: &mut Window, cx: &mut Context<Self>) {
        let mut shown = match self.shown.take() {
            Some(Shown::Picture(shown)) => shown,
            other => {
                self.shown = other;
                self.drop_viewer(window, cx);
                self.focus_before = window.focused(cx);
                let app = self.app.clone();
                let item = wanted.item.clone();
                PictureShown {
                    viewer: cx.new(|cx| {
                        ImageViewer::new(item, window, cx)
                            .on_event(move |event, _, cx| picture_event(&app, event, cx))
                    }),
                    downloading: false,
                }
            }
        };
        let mut item = wanted.item.clone();
        self.fill_in(&wanted, &mut item, window, cx);
        // Decoded ahead as well, so that a step shows its picture at once.
        for url in &wanted.beside {
            let _ = calls::whole_picture(&self.app, cx.entity_id(), url, cx);
        }
        let differs = !same_item(shown.viewer.read(cx).item(), &item);
        let downloading = wanted.downloading;
        if differs || downloading != shown.downloading {
            shown.downloading = downloading;
            shown.viewer.update(cx, |viewer, cx| {
                if differs {
                    viewer.set_item(item, cx);
                }
                viewer.set_downloading(downloading, cx);
            });
        }
        self.shown = Some(Shown::Picture(shown));
    }

    /// The pixels there are: the picture itself, and a smaller copy that stands in until it is here
    /// and is drawn after that while it is fitted into the window.
    fn fill_in(
        &self,
        wanted: &Picture,
        item: &mut ImageItem,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let me = cx.entity_id();
        let too_large = wanted
            .bytes
            .is_some_and(|bytes| bytes > VIEWER_IMAGE_MAX_BYTES);
        let full = if too_large {
            // It is not fetched at all.
            PictureState::TooLarge
        } else {
            calls::whole_picture(&self.app, me, &wanted.url, cx)
        };
        let scale = window.scale_factor();
        match full {
            PictureState::Loading => {
                item.picture = viewers::PictureState::Loading;
                item.size = calls::picture_size(&self.app, &wanted.url, cx);
                item.preview = self.feeds_copy(wanted, scale, cx).map(|copy| {
                    item.size = Some((copy.width, copy.height));
                    copy.image
                });
            }
            PictureState::Ready(full) => {
                item.size = Some((full.width, full.height));
                item.picture = viewers::PictureState::Ready(Arc::clone(&full.image));
                let fitted = ImageViewer::fitted_size(item, window.viewport_size())
                    .map(|fitted| attachments::on_screen(fitted, scale));
                if let Some(fitted) = fitted
                    && full.image.frame_count() == 1
                    && full.image.size(0).width.0 > fitted.width.0 + 1
                {
                    let copy = calls::fitted_picture(&self.app, me, &wanted.url, fitted, cx);
                    item.preview = match copy {
                        PictureState::Ready(copy) => Some(copy.image),
                        // Soft for a moment rather than rough.
                        _ => self.feeds_copy(wanted, scale, cx).map(|copy| copy.image),
                    };
                }
            }
            PictureState::TooLarge | PictureState::Failed(_) => {
                item.picture = viewers::PictureState::Failed;
            }
        }
    }

    /// The feed's copy of the picture, at the feed's size.
    fn feeds_copy(
        &self,
        wanted: &Picture,
        scale: f32,
        cx: &mut Context<Self>,
    ) -> Option<ShownPicture> {
        let shown_in = attachments::feed_picture_room(scale);
        // The program goes by the address and the number of bytes.
        let file = Attachment {
            id: FileId::from(0),
            filename: String::new(),
            content_type: String::new(),
            size: wanted.bytes.unwrap_or(0),
            url: wanted.url.clone(),
            share_url: None,
            description: None,
            public: false,
            kind: AttachmentKind::Image,
        };
        let me = cx.entity_id();
        match calls::picture(&self.app, me, &wanted.channel, &file, shown_in, cx) {
            PictureState::Ready(copy) => Some(copy),
            _ => None,
        }
    }

    // ── Text files ─────────────────────────────────────────────────────────

    fn sync_file(&mut self, wanted: TextFile, window: &mut Window, cx: &mut Context<Self>) {
        let mut shown = match self.shown.take() {
            Some(Shown::File(shown)) if shown.file == wanted.file.id => shown,
            other => {
                self.shown = other;
                self.drop_viewer(window, cx);
                self.focus_before = window.focused(cx);
                self.open_file(&wanted, window, cx)
            }
        };
        let told = match &wanted.text {
            None | Some(Fetched::Waiting) => Told::Loading,
            Some(Fetched::Failed(reason)) => Told::Failed(reason.clone()),
            Some(Fetched::Ready(text)) => Told::Ready(text.text.as_ptr()),
        };
        if told != shown.contents {
            shown.contents = told;
            let contents = match wanted.text {
                None | Some(Fetched::Waiting) => FileContents::Loading,
                Some(Fetched::Failed(reason)) => FileContents::Failed(reason.into()),
                Some(Fetched::Ready(text)) => {
                    if wanted.kind == PreviewKind::Markdown {
                        shown.prepare(Arc::clone(&text.text), cx);
                    }
                    FileContents::Ready {
                        text: text.text.into(),
                        truncated: text.cut,
                    }
                }
            };
            shown
                .viewer
                .update(cx, |viewer, cx| viewer.set_contents(contents, cx));
        }
        if wanted.downloading != shown.downloading {
            shown.downloading = wanted.downloading;
            shown.viewer.update(cx, |viewer, cx| {
                viewer.set_downloading(wanted.downloading, cx);
            });
        }
        self.shown = Some(Shown::File(shown));
    }

    fn open_file(
        &mut self,
        wanted: &TextFile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> FileShown {
        let selection = self
            .selection
            .get_or_insert_with(|| MarkdownSelection::new(cx))
            .clone();
        let prepared: Rc<RefCell<Option<Arc<PreparedMarkdown>>>> = Rc::default();
        let (file, channel) = (wanted.file.clone(), wanted.channel.clone());
        let kind = match wanted.kind {
            PreviewKind::Markdown => FileKind::Markdown,
            PreviewKind::Text => FileKind::Text,
        };
        let viewer = cx.new(|cx| {
            let app = self.app.clone();
            let of = file.clone();
            let viewer = FileViewer::new(file.filename.clone(), Some(file.size), kind, window, cx)
                .on_event(move |event, _, cx| file_event(&app, &channel, &of, event, cx));
            // Preview or source, as somebody chose it.
            let chosen = self.app.clone();
            let viewer = viewer.on_show_source(move |on, _, cx| {
                chosen.act(Action::Files(FileAction::ShowSource(on)), cx);
            });
            if kind == FileKind::Text {
                return viewer;
            }
            let (app, slot) = (self.app.clone(), Rc::clone(&prepared));
            viewer.preview(move |_, cx| {
                let prepared = slot.borrow().clone();
                match prepared {
                    Some(prepared) => document(&app, prepared, &selection, cx),
                    // Some milliseconds for a long text.
                    None => div()
                        .py(px(18.0))
                        .text_center()
                        .text_size(px(theme::TEXT_SM))
                        .text_color(theme::text_muted())
                        .child("Loading…")
                        .into_any_element(),
                }
            })
        });
        FileShown {
            viewer,
            file: wanted.file.id.clone(),
            contents: Told::Loading,
            downloading: false,
            prepared,
            preparing: None,
            #[cfg(test)]
            times_prepared: 0,
        }
    }

    #[cfg(test)]
    pub(crate) fn times_prepared(&self) -> usize {
        match &self.shown {
            Some(Shown::File(shown)) => shown.times_prepared,
            _ => 0,
        }
    }
}

impl FileShown {
    /// Makes the text ready to be drawn, once, away from the interface's thread.
    fn prepare(&mut self, text: Arc<str>, cx: &mut Context<ViewersView>) {
        #[cfg(test)]
        {
            self.times_prepared += 1;
        }
        *self.prepared.borrow_mut() = None;
        let slot = Rc::clone(&self.prepared);
        self.preparing = Some(cx.spawn(async move |view, cx| {
            let made = cx
                .background_executor()
                .spawn(async move { PreparedMarkdown::new(&text, MarkdownOptions::default()) })
                .await;
            *slot.borrow_mut() = Some(Arc::new(made));
            let _ = view.update(cx, |_, cx| cx.notify());
        }));
    }
}

/// A markdown file as it reads.
fn document(
    app: &ViewApp,
    prepared: Arc<PreparedMarkdown>,
    selection: &MarkdownSelection,
    cx: &App,
) -> AnyElement {
    let directory = app.read_model(cx, |m| Arc::clone(&m.core.directory));
    let app = app.clone();
    MarkdownView::new("file-document", prepared, selection)
        .look(MarkdownLook::Document)
        .names(move |id| {
            let mut people = directory.clients.iter();
            let (_, person) = people.find(|(held, _)| held.as_str() == id)?;
            Some(person.name.clone())
        })
        .on_event(move |event, _, cx| {
            if let MarkdownEvent::Link { address } = event {
                calls::open_link(&app, address, cx);
            }
        })
        .into_any_element()
}

fn picture_event(app: &ViewApp, event: &ImageViewerEvent, cx: &mut App) {
    match event {
        ImageViewerEvent::Step(to) => {
            let step = match to {
                GalleryMove::Previous => Step::Older,
                GalleryMove::Next => Step::Newer,
                GalleryMove::First => Step::First,
                GalleryMove::Last => Step::Last,
            };
            app.act(Action::Files(FileAction::StepViewer(step)), cx);
        }
        ImageViewerEvent::Download => {
            let shown = app.read_model(cx, |m| match &m.chat.viewer {
                Some(Viewer::Image(view)) => Some((
                    view.channel.clone(),
                    view.shown.url.clone(),
                    view.shown.name.clone(),
                )),
                _ => None,
            });
            let elsewhere = |url: &str| embed_card::is_elsewhere(url);
            if let Some((_, url, _)) = shown.as_ref().filter(|(_, url, _)| elsewhere(url)) {
                // Only files of our own server can be saved from here. The browser saves the others.
                calls::open_link(app, url, cx);
            } else if let Some((channel, url, name)) = shown {
                calls::save_file(app, channel, url, name, cx);
            }
        }
        ImageViewerEvent::Close => app.act(Action::Files(FileAction::CloseViewer), cx),
    }
}

fn file_event(
    app: &ViewApp,
    channel: &ChannelId,
    file: &Attachment,
    event: &FileViewerEvent,
    cx: &mut App,
) {
    match event {
        FileViewerEvent::CopyAll => {
            let text = app.read_model(cx, |m| {
                match m.chat.media.text(&file.id, VIEWER_TEXT_BYTES) {
                    Some(Fetched::Ready(text)) => Some(text.text.to_string()),
                    _ => None,
                }
            });
            if let Some(text) = text {
                calls::copy_text(app, text, None, cx);
            }
        }
        FileViewerEvent::Download => {
            let (url, name) = (file.url.clone(), file.filename.clone());
            calls::save_file(app, channel.clone(), url, name, cx);
        }
        FileViewerEvent::Close => app.act(Action::Files(FileAction::CloseViewer), cx),
    }
}

fn same_pixels(a: Option<&Arc<RenderImage>>, b: Option<&Arc<RenderImage>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        (None, None) => true,
        _ => false,
    }
}

/// Whether the viewer shows this already.
fn same_item(a: &ImageItem, b: &ImageItem) -> bool {
    let same_state = match (&a.picture, &b.picture) {
        (viewers::PictureState::Ready(a), viewers::PictureState::Ready(b)) => Arc::ptr_eq(a, b),
        (viewers::PictureState::Loading, viewers::PictureState::Loading)
        | (viewers::PictureState::Failed, viewers::PictureState::Failed) => true,
        _ => false,
    };
    same_state
        && same_pixels(a.preview.as_ref(), b.preview.as_ref())
        && (&a.key, &a.name, &a.meta, a.size) == (&b.key, &b.name, &b.meta, b.size)
        && (a.gallery, a.position, a.has_previous, a.has_next)
            == (b.gallery, b.position, b.has_previous, b.has_next)
}

impl Render for ViewersView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.app.read_model(cx, wanted) {
            Some(Wanted::Picture(picture)) => self.sync_picture(picture, window, cx),
            Some(Wanted::File(file)) => self.sync_file(file, window, cx),
            None => self.close_viewer(window, cx),
        }
        let viewer = match (&self.shown, &self.leaving) {
            (Some(Shown::Picture(shown)), _) => shown.viewer.clone().into_any_element(),
            (Some(Shown::File(shown)), _) => shown.viewer.clone().into_any_element(),
            (None, Some(leaving)) => leaving.clone().into_any_element(),
            (None, None) => return div().into_any_element(),
        };
        deferred(
            div()
                .debug_selector(|| "viewer".to_string())
                .absolute()
                .inset_0()
                .size_full()
                .child(viewer),
        )
        .with_priority(35)
        .into_any_element()
    }
}
