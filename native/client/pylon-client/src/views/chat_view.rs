// A chat in a pane: a direct call's bar, the stage under it where that bar holds it, why voice
// failed, the messages, and the box to write in.

use std::time::{Duration, Instant};

use gpui::{
    App, Context, Entity, ExternalPaths, FontWeight, Window, div, prelude::*, px, relative,
};
use pylon_call_api::ChannelId;
use pylon_client_state::{Changed, chat::layout::PaneId, polls::text::DROP_BLOCKED};
use pylon_ui::theme::{self, Ground};

use crate::{
    app::ClientApp,
    views::{
        call_page::{CallBarView, error_line},
        chat_feed::{ChatFeedView, ComposerWanted},
        composer::ComposerView,
        connection::ViewApp,
        stage_mount::StageMount,
    },
};

/// The share of the pane the stage takes under an expanded call bar, and what it takes with nothing
/// to show.
const STAGE_SHARE: f32 = 0.55;
const EMPTY_STAGE_HEIGHT: f32 = 200.0;

/// What files are held over: the messages and the box to write in.
const DROP_GROUP: &str = "chat-drop";

pub struct ChatView {
    app: ViewApp,
    stage: Entity<StageMount>,
    pane: PaneId,
    channel: ChannelId,
    call_bar: Entity<CallBarView>,
    feed: Entity<ChatFeedView>,
    composer: Entity<ComposerView>,
}

impl ChatView {
    pub(crate) fn new(
        app: Entity<ClientApp>,
        stage: Entity<StageMount>,
        pane: PaneId,
        channel: ChannelId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let app = ViewApp::live(app);
        app.subscribe(cx, |_, changed, cx| {
            let watched = Changed::CALL_BAR | Changed::STAGE | Changed::TABS | Changed::COMPOSER;
            if changed.intersects(watched) {
                cx.notify();
            }
        })
        .detach();
        let call_bar = cx.new(|cx| CallBarView::new(app.clone(), Some(pane), channel.clone(), cx));
        let feed = cx.new(|cx| ChatFeedView::new(app.clone(), pane, channel.clone(), window, cx));
        let composer =
            cx.new(|cx| ComposerView::new(app.clone(), pane, channel.clone(), window, cx));
        // After a jump or "Mark as read" in the feed the next key belongs in the box.
        cx.subscribe_in(&feed, window, |this, _, _: &ComposerWanted, window, cx| {
            this.composer
                .update(cx, |composer, cx| composer.focus_editor(window, cx));
        })
        .detach();
        Self {
            app,
            stage,
            pane,
            channel,
            call_bar,
            feed,
            composer,
        }
    }

    /// Has the messages fade in. The box to write in stands from the start.
    pub(crate) fn fade_in(&self, lasts: Duration, now: gpui::Instant, cx: &mut App) {
        self.feed.update(cx, |feed, _| feed.fade_in(lasts, now));
    }

    /// The messages and the box to write in. Files dropped anywhere on them are attached to the
    /// message being written.
    fn render_chat(&self, cx: &App) -> impl IntoElement + use<> {
        let (takes_files, has_poll) = self.app.read_model(cx, |m| {
            let waits = m.polls.waiting(&self.channel).is_some();
            (m.can_write_in(&self.channel), waits)
        });
        let (app, channel) = (self.app.clone(), self.channel.clone());
        div()
            .group(DROP_GROUP)
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .bg(theme::ground(Ground::Page))
                    .child(self.feed.clone()),
            )
            .child(self.composer.clone())
            .when(takes_files, |el| {
                el.on_drop(move |files: &ExternalPaths, _, cx| {
                    let (channel, paths) = (channel.clone(), files.paths().to_vec());
                    match &app {
                        ViewApp::Live(app) => {
                            app.update(cx, |app, cx| app.attach_paths(channel, paths, cx));
                        }
                        #[cfg(test)]
                        ViewApp::Test(_) => {}
                    }
                })
                .child(drop_overlay(if has_poll {
                    DROP_BLOCKED
                } else {
                    "Drop files to attach"
                }))
            })
    }
}

/// Covers the chat while files are held over it.
fn drop_overlay(says: &'static str) -> impl IntoElement {
    let ground =
        gpui::Hsla::from(theme::canvas()).blend(gpui::Hsla::from(theme::primary()).opacity(0.18));
    div()
        .absolute()
        .inset(px(theme::SPACE_2))
        .invisible()
        // An element only follows drags over its group once it follows those over itself.
        .drag_over::<ExternalPaths>(|style, _, _, _| style)
        .group_drag_over::<ExternalPaths>(DROP_GROUP, |style| style.visible())
        .rounded(px(theme::RADIUS_XL))
        .border_2()
        .border_dashed()
        .border_color(theme::primary())
        .bg(ground)
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .debug_selector(|| "drop-overlay".to_string())
                .text_size(px(theme::TEXT_LG))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text())
                .child(says),
        )
}

impl Render for ChatView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (call, holds_stage, tiles, error) = self.app.read_model(cx, |m| {
            let call = m.dm_call(&self.channel).is_some();
            (
                call,
                m.call_bar_holds_stage(self.pane),
                !m.all_tiles().is_empty(),
                // The bar says it itself while there is one.
                (!call)
                    .then(|| m.channel_error(&self.channel, Instant::now()))
                    .flatten()
                    .filter(|_| m.is_dm_channel(&self.channel))
                    .map(str::to_owned),
            )
        });
        let bar = call || self.call_bar.read(cx).is_there(cx);
        let stage = holds_stage.then(|| {
            div()
                .debug_selector(|| "stage-in-call-bar".to_string())
                .relative()
                .flex_none()
                .w_full()
                .map(|el| {
                    if tiles {
                        el.h(relative(STAGE_SHARE))
                    } else {
                        el.h(px(EMPTY_STAGE_HEIGHT))
                    }
                })
                .child(self.stage.clone())
        });
        // The desktop must not show beside the stage: what stands over and under it is solid, however
        // see-through the window is. The stage has its own ground, with holes for the video.
        let solid = holds_stage && theme::see_through();
        let ground = || div().w_full().when(solid, |el| el.bg(theme::canvas()));
        div()
            .size_full()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .when(bar, |el| {
                el.child(ground().flex_none().child(self.call_bar.clone()))
            })
            .children(stage)
            .children(error.map(|error| ground().flex_none().child(error_line(error))))
            .child(
                ground()
                    .debug_selector(|| "chat-ground".to_string())
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .child(self.render_chat(cx)),
            )
    }
}
