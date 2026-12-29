// The player of a video of the chat: in its card, filling the main window, and in a window of its own.
//
// `slot` is the one place for the page with the player, which is not drawn yet: something stands in for
// it. It goes by the `PlayerId`, which stays the same when a video goes from its card to a window or
// fills one, so the page goes along and is not loaded anew.
//
// Sends `ActivityAction::{PopOutInline, ToggleFullscreen, StopInline, ClosePopout}`.

use gpui::{
    AnyElement, App, Context, Pixels, SharedString, Size, Window, div, prelude::*, px, rgb,
};
use pylon_client_state::{
    Action, ActivityAction, Changed, ClientModel,
    activities::{FullscreenTarget, HostWindow, PlayerId, PopoutTarget},
};
use pylon_ui::{Icon, icon, theme};

use super::{
    chrome::{Chrome, HasChrome, glyph, pill_bottom_right, pointer_moved},
    connection::ViewApp,
};

/// Where the player is mounted. It fills this, and has all input in it but that of the controls over
/// it. `room` is how large a non-16:9 host window is; `None` fills an already 16:9 container.
pub(super) fn slot(
    app: &ViewApp,
    player: PlayerId,
    room: Option<Size<Pixels>>,
    cx: &App,
) -> AnyElement {
    let picture = if let Some(surface_view) = app.youtube_surface_view(player, cx) {
        div()
            .debug_selector(|| "player-picture".to_string())
            .overflow_hidden()
            .bg(rgb(0x000000))
            .child(surface_view)
    } else {
        div()
            .debug_selector(|| "player-picture".to_string())
            .bg(theme::well())
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(12.0))
            .text_size(px(theme::TEXT_SM))
            .line_height(px(17.0))
            .text_color(theme::text_3())
            .child(icon(Icon::DeviceTv, px(32.0), theme::text_3()))
            .child("The video player goes here")
    };
    // The player puts black around a picture of another shape than its room.
    let picture = match room {
        Some(room) => {
            let width = room.width.min(room.height * (16.0 / 9.0));
            picture.flex_none().w(width).h(width * (9.0 / 16.0))
        }
        None => picture.size_full(),
    };
    div()
        .id(("player-slot", player.0))
        .debug_selector(|| "player-slot".to_string())
        .size_full()
        .overflow_hidden()
        .bg(rgb(0x000000))
        .flex()
        .items_center()
        .justify_center()
        .child(picture)
        .into_any_element()
}

/// Where a player is.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Place {
    Card,
    /// Filling the main window, or in one of its own.
    Window(HostWindow),
}

/// What can be done with a player, for the box its controls are in.
pub(super) fn controls(
    app: &ViewApp,
    place: Place,
    video: &str,
    is_fullscreen: bool,
) -> Vec<AnyElement> {
    let sends = |action: ActivityAction| {
        let app = app.clone();
        move |_: &mut Window, cx: &mut App| app.act(Action::Activity(action.clone()), cx)
    };
    let (target, ends) = match place {
        Place::Card | Place::Window(HostWindow::Main) => {
            (FullscreenTarget::InlineYouTube, ActivityAction::StopInline)
        }
        Place::Window(HostWindow::Popout(id)) => (
            FullscreenTarget::PopoutYouTube(id),
            ActivityAction::ClosePopout(id),
        ),
    };
    let own_window = matches!(place, Place::Window(HostWindow::Popout(_)));
    let (fill, fills) = fullscreen_glyph(is_fullscreen);
    let page = SharedString::from(format!("https://www.youtube.com/watch?v={video}"));
    let browser = app.clone();
    let mut controls = Vec::with_capacity(4);
    if !own_window {
        let pop_out = sends(ActivityAction::PopOutInline);
        controls.push(glyph(
            "player-pop-out",
            Icon::ExternalLink,
            "Pop out",
            false,
            pop_out,
        ));
    }
    let toggle = sends(ActivityAction::ToggleFullscreen(target));
    controls.push(glyph("player-fullscreen", fill, fills, false, toggle));
    controls.push(glyph(
        "player-browser",
        Icon::World,
        "Open in browser",
        false,
        move |_, cx| browser.open_link(&page, cx),
    ));
    let close = if own_window { "Close" } else { "Close player" };
    controls.push(glyph("player-close", Icon::X, close, false, sends(ends)));
    controls
        .into_iter()
        .map(IntoElement::into_any_element)
        .collect()
}

pub(super) fn fullscreen_glyph(is_on: bool) -> (Icon, &'static str) {
    if is_on {
        (Icon::Minimize, "Exit fullscreen")
    } else {
        (Icon::Maximize, "Fullscreen")
    }
}

/// A player that has a window to itself.
pub(crate) struct PlayerView {
    app: ViewApp,
    host: HostWindow,
    chrome: Chrome,
}

impl HasChrome for PlayerView {
    fn chrome(&mut self) -> &mut Chrome {
        &mut self.chrome
    }
}

impl PlayerView {
    pub(crate) fn new(app: ViewApp, host: HostWindow, cx: &mut Context<Self>) -> Self {
        app.subscribe(cx, |_, changed, cx| {
            if changed.intersects(Changed::ACTIVITIES) {
                cx.notify();
            }
        })
        .detach();
        Self {
            app,
            host,
            chrome: Chrome::new(),
        }
    }

    /// The player and its video.
    fn shown(&self, m: &ClientModel) -> Option<(PlayerId, String)> {
        match self.host {
            HostWindow::Main => {
                let inline = m.activities.inline()?;
                Some((inline.player, inline.video_id.clone()))
            }
            HostWindow::Popout(id) => {
                let popout = m.activities.popouts().get(&id)?;
                let PopoutTarget::YouTube { video_id, .. } = &popout.target else {
                    return None;
                };
                Some((popout.player?, video_id.clone()))
            }
        }
    }
}

impl Render for PlayerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (shown, is_fullscreen) = self.app.read_model(cx, |m| {
            let fills = m.activities.fullscreen(self.host).is_some();
            (self.shown(m), fills)
        });
        let view = div().size_full().relative().bg(rgb(0x000000));
        let Some((player, video)) = shown else {
            return view;
        };
        let chrome = self.chrome.draw(false, window, cx);
        view.on_mouse_move(cx.listener(|view, _, _, cx| pointer_moved(view, cx)))
            .child(slot(&self.app, player, Some(window.viewport_size()), cx))
            .children(chrome.map(|opacity| {
                let place = Place::Window(self.host);
                pill_bottom_right()
                    .opacity(opacity)
                    .debug_selector(|| "player-controls".to_string())
                    .children(controls(&self.app, place, &video, is_fullscreen))
            }))
    }
}
