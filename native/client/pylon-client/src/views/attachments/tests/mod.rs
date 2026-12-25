// The views of files over a model fed by made-up answers, with a recorder in the program's place.

use std::{sync::Arc, time::Duration, time::Instant};

use gpui::{
    AppContext as _, Bounds, Entity, ImageFrame, Modifiers, MouseButton, MouseDownEvent,
    MouseUpEvent, Pixels, Render, RenderImage, TestAppContext, VisualTestContext, Window, px, size,
};
use pylon_chat_api::{
    Attachment, AttachmentKind, ChannelFileEntry, ChatCommand, ChatEvent, FileId, Message,
    MessageKind, RequestError,
};
use pylon_client_state::{Action, FileAction, TabAction};

use super::calls::recorder::Recorder;
use crate::{
    app::{ModelChanged, PictureKey, PictureState, ShownPicture},
    views::{
        connection::{ViewApp, test_store::TestAppStore},
        test_window::{GENERAL, connected, id_of},
    },
};

mod files_tab;
mod inline;
mod landing;
mod viewers;

pub(crate) fn picture_file(n: u64) -> Attachment {
    Attachment {
        size: 1000,
        ..file(n, &format!("{n}.png"), "image/png")
    }
}

pub(crate) fn file(n: u64, name: &str, content_type: &str) -> Attachment {
    Attachment {
        id: n.into(),
        filename: name.into(),
        content_type: content_type.into(),
        size: 2048,
        url: format!("/files/{n}"),
        share_url: None,
        description: None,
        public: false,
        kind: match content_type.split('/').next() {
            Some("image") => AttachmentKind::Image,
            Some("video") => AttachmentKind::Video,
            Some("audio") => AttachmentKind::Audio,
            _ => AttachmentKind::File,
        },
    }
}

/// Open to anybody with its link.
pub(crate) fn public(file: Attachment) -> Attachment {
    Attachment {
        public: true,
        share_url: Some(format!("https://pylon.example{}", file.url)),
        ..file
    }
}

pub(crate) fn message(id: u64, author: u64, attachments: Vec<Attachment>) -> Message {
    Message {
        id: id.into(),
        channel_id: id_of(GENERAL),
        author_id: author.into(),
        kind: MessageKind::Default,
        content: String::new(),
        timestamp_ms: 1_700_000_000_000 + id,
        edited_timestamp_ms: None,
        mentions: Vec::new(),
        mention_everyone: false,
        attachments,
        embeds: Vec::new(),
        poll: None,
        other_interactable: false,
        reactions: Vec::new(),
        reply: None,
        call_duration_ms: None,
        activity: None,
        label: None,
        missed_call: false,
    }
}

pub(crate) fn refused() -> RequestError {
    RequestError::Refused {
        status: 404,
        code: String::new(),
        message: "it is gone".into(),
    }
}

pub(crate) fn shown(width: u32, height: u32) -> PictureState {
    let pixels = vec![200; width as usize * height as usize * 4];
    let frame = ImageFrame::from_bgra(width, height, pixels, Duration::ZERO).unwrap();
    PictureState::Ready(ShownPicture {
        image: Arc::new(RenderImage::from_frames([frame])),
        width,
        height,
    })
}

/// A model behind the views, whose requests to the server are answered by the test.
#[derive(Clone)]
pub(crate) struct Desk {
    pub(crate) store: Entity<TestAppStore>,
}

impl Desk {
    pub(crate) fn new(cx: &mut TestAppContext) -> Self {
        let store = cx.new(|_| {
            let mut store = TestAppStore::new();
            store.model = connected();
            store
        });
        cx.update(|cx| {
            let _ = pylon_ui::init(cx);
            cx.set_global(Recorder::default());
        });
        Self { store }
    }

    /// With General's chat open and these messages in it, the oldest first.
    pub(crate) fn with_messages(messages: Vec<Message>, cx: &mut TestAppContext) -> Self {
        let desk = Self::new(cx);
        desk.act(Action::Tabs(TabAction::OpenChat(id_of(GENERAL))), cx);
        let req_id = desk
            .commands(cx)
            .into_iter()
            .find_map(|command| match command {
                ChatCommand::LoadLatest { req_id, .. } => Some(req_id),
                _ => None,
            })
            .expect("the newest page is asked for");
        let page = messages.into_iter().rev().collect();
        let latest = ChatEvent::LatestPage {
            req_id,
            channel: id_of(GENERAL),
            result: Ok((page, true)),
        };
        desk.hear(latest, cx);
        desk
    }

    pub(crate) fn app(&self) -> ViewApp {
        ViewApp::Test(self.store.clone())
    }

    pub(crate) fn act(&self, action: Action, cx: &mut TestAppContext) {
        self.store.update(cx, |store, cx| store.act(action, cx));
        cx.run_until_parked();
    }

    pub(crate) fn files(&self, action: FileAction, cx: &mut TestAppContext) {
        self.act(Action::Files(action), cx);
    }

    fn take(&self, outcome: pylon_client_state::Outcome, cx: &mut TestAppContext) {
        self.store.update(cx, |store, cx| {
            cx.emit(ModelChanged(outcome.changed));
            store.outcomes.push(outcome);
        });
        cx.run_until_parked();
    }

    pub(crate) fn hear(&self, event: ChatEvent, cx: &mut TestAppContext) {
        let outcome = self.store.update(cx, |store, _| {
            store.model.chat_event(1, event, Instant::now())
        });
        self.take(outcome, cx);
    }

    /// Lets the model's clock reach a moment this far ahead.
    pub(crate) fn wait(&self, time: Duration, cx: &mut TestAppContext) {
        let outcome = self.store.update(cx, |store, _| {
            store.model.tick(Instant::now() + time, 1_700_000_000_000)
        });
        self.take(outcome, cx);
    }

    /// What was asked of the server since the last look.
    pub(crate) fn commands(&self, cx: &mut TestAppContext) -> Vec<ChatCommand> {
        self.store.update(cx, |store, _| {
            std::mem::take(&mut store.outcomes)
                .into_iter()
                .flat_map(|outcome| outcome.chat)
                .map(|(_, command)| command)
                .collect()
        })
    }

    /// What the views sent since the last look, in Rust's words.
    pub(crate) fn sent(&self, cx: &mut TestAppContext) -> Vec<String> {
        self.store.update(cx, |store, _| {
            std::mem::take(&mut store.actions)
                .iter()
                .map(|action| format!("{action:?}"))
                .collect()
        })
    }

    pub(crate) fn read<R>(
        &self,
        cx: &TestAppContext,
        read: impl FnOnce(&pylon_client_state::ClientModel) -> R,
    ) -> R {
        self.store.read_with(cx, |store, _| read(&store.model))
    }

    pub(crate) fn text_comes(
        &self,
        file: u64,
        max_bytes: usize,
        text: &str,
        cx: &mut TestAppContext,
    ) {
        let came = ChatEvent::TextPreviewLoaded {
            file_id: file.into(),
            max_bytes,
            result: Ok((text.to_owned(), false)),
        };
        self.hear(came, cx);
    }
}

/// What the program was asked for since the last look.
pub(crate) fn calls(cx: &mut TestAppContext) -> Vec<String> {
    cx.update(|cx| std::mem::take(&mut cx.global_mut::<Recorder>().calls))
}

/// The program has this of a picture from now on. Whoever draws it is told by the caller.
pub(crate) fn have(key: PictureKey, state: PictureState, cx: &mut TestAppContext) {
    cx.update(|cx| cx.global_mut::<Recorder>().pictures.insert(key, state));
}

pub(crate) fn boxed(n: u64) -> PictureKey {
    PictureKey::Boxed(format!("/files/{n}"))
}

pub(crate) fn thumbnail(n: u64) -> PictureKey {
    PictureKey::Thumbnail(format!("/files/{n}"))
}

pub(crate) fn whole(n: u64) -> PictureKey {
    PictureKey::Whole(format!("/files/{n}"))
}

pub(crate) fn fitted(n: u64) -> PictureKey {
    PictureKey::Fitted(format!("/files/{n}"))
}

/// A window of 1000 by 800 with one view in it.
pub(crate) fn window<V: Render>(
    cx: &mut TestAppContext,
    build: impl FnOnce(&mut Window, &mut gpui::Context<V>) -> V,
) -> (Entity<V>, &mut VisualTestContext) {
    let (view, cx) = cx.add_window_view(build);
    cx.simulate_resize(size(px(1000.0), px(800.0)));
    cx.run_until_parked();
    (view, cx)
}

pub(crate) fn redraw<V: 'static>(view: &Entity<V>, cx: &mut VisualTestContext) {
    view.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
}

pub(crate) fn place(cx: &mut VisualTestContext, selector: &str) -> Option<Bounds<Pixels>> {
    // The names are given with `debug_selector`, which wants them for good.
    cx.debug_bounds(selector.to_owned().leak())
}

pub(crate) fn shows(cx: &mut VisualTestContext, selector: &str) -> bool {
    place(cx, selector).is_some()
}

pub(crate) fn press(cx: &mut VisualTestContext, selector: &str, button: MouseButton) {
    let position = place(cx, selector)
        .unwrap_or_else(|| panic!("{selector} is not drawn"))
        .center();
    let modifiers = Modifiers::default();
    cx.simulate_mouse_move(position, None, modifiers);
    cx.simulate_event(MouseDownEvent {
        position,
        button,
        modifiers,
        click_count: 1,
        first_mouse: false,
    });
    cx.simulate_event(MouseUpEvent {
        position,
        button,
        modifiers,
        click_count: 1,
    });
    cx.run_until_parked();
}

pub(crate) fn click(cx: &mut VisualTestContext, selector: &str) {
    press(cx, selector, MouseButton::Left);
}

pub(crate) fn entry(file: Attachment, uploader: u64) -> ChannelFileEntry {
    ChannelFileEntry {
        message_id: 5.into(),
        uploader_id: uploader.into(),
        uploaded_at_ms: 1_700_000_000_000,
        file,
    }
}

pub(crate) fn number(id: &FileId) -> u64 {
    id.as_u64().unwrap_or_default()
}
