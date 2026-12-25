// An activity: its controls, the activity itself, and what the room says over it while we are not in it.
//
// Mounted by `pane_layout.rs` as the body of `Content::Activity`, by `root.rs` when it fills the main
// window, and by `popout_window.rs` in a window of its own; never in two of them at once.
//
// The activity is a web page, which is not drawn yet: `ActivityView::slot` is the one place for it. It
// gets all the room under the bar, or under the floating controls where the activity is a player, and
// nothing of this view is drawn over it but those and the banner.
//
// Reads `room_banner`, `popped_out_room`, `can_end_room`, and of `activities` the room, our session in
// it and what is fullscreen.
//
// Sends `ActivityAction::{PopOut, FocusPopout, BringBack, ToggleFullscreen, AskEnd}`. Ending asks first,
// in the dialog of `confirm.rs`.

#[cfg(test)]
mod tests;

use gpui::{AnyElement, App, Context, FontWeight, Window, div, prelude::*, px};
use pylon_activities_api::RoomId;
use pylon_activities_bundles::{Bundle, Capability, bundle};
use pylon_client_state::{
    Action, ActivityAction, Changed, ClientModel,
    activities::{FullscreenTarget, HostWindow, PoppedOutRoom},
};
use pylon_ui::{
    Icon, emoji_text, icon,
    motion::{COVER, Moves, appears},
    theme,
    widgets::{Button, ButtonSize, ButtonVariant},
};

use crate::views::{
    activity_card::activity_icon,
    activity_renderer,
    chrome::{Chrome, HasChrome, glyph, pill, pointer_moved},
    connection::ViewApp,
    player::fullscreen_glyph,
};

/// What is said where this client has nothing to draw an activity with.
const NO_UI: &str = "This client has no UI for this activity";

/// What the tab shows of its room now.
struct Shown {
    activity: String,
    /// Whether any registered renderer supports this activity.
    supported: bool,
    /// Its web bundle metadata, when backed by one.
    bundle: Option<Bundle>,
    /// It is in a window of its own, and this is not that.
    popped_out: Option<PoppedOutRoom>,
    banner: Option<&'static str>,
    can_pop_out: bool,
    can_fill: bool,
    is_fullscreen: bool,
    can_end: bool,
}

impl Shown {
    fn of(m: &ClientModel, room: &RoomId, host: HostWindow, supported_by_registry: bool) -> Self {
        let activity = m.activities.room(room).map(|room| room.activity_id.clone());
        let activity = activity.unwrap_or_default();
        let session = m.activities.sessions().get(room);
        let live = session.is_some_and(|session| !session.is_over());
        let bundle = bundle(&activity);
        let supported = supported_by_registry || bundle.is_some();
        let target = FullscreenTarget::Activity(room.clone());
        Self {
            popped_out: m.popped_out_room(room).filter(|_| host == HostWindow::Main),
            banner: m.room_banner(room),
            can_pop_out: supported && live,
            can_fill: supported && live,
            is_fullscreen: m.activities.fullscreen(host) == Some(&target),
            can_end: m.can_end_room(room),
            activity,
            supported,
            bundle,
        }
    }

    /// Its controls float over it, so that a video has the whole height.
    fn floats(&self) -> bool {
        let bundle = self.bundle.as_ref();
        bundle.is_some_and(|bundle| bundle.capabilities.contains(&Capability::Player))
    }
}

pub struct ActivityView {
    app: ViewApp,
    room: RoomId,
    /// The window it is in.
    host: HostWindow,
    /// Its controls while they float.
    chrome: Chrome,
}

impl HasChrome for ActivityView {
    fn chrome(&mut self) -> &mut Chrome {
        &mut self.chrome
    }
}

impl ActivityView {
    pub(crate) fn new(
        app: ViewApp,
        room: RoomId,
        host: HostWindow,
        cx: &mut Context<Self>,
    ) -> Self {
        app.subscribe(cx, |_, changed, cx| {
            if changed.intersects(Changed::ACTIVITIES | Changed::TABS) {
                cx.notify();
            }
        })
        .detach();
        Self {
            app,
            room,
            host,
            chrome: Chrome::new(),
        }
    }

    fn sends(&self, action: ActivityAction) -> impl Fn(&mut Window, &mut App) + 'static + use<> {
        let app = self.app.clone();
        move |_, cx| app.act(Action::Activity(action.clone()), cx)
    }

    fn controls(&self, shown: &Shown) -> gpui::Div {
        let (fill, fills) = fullscreen_glyph(shown.is_fullscreen);
        let target = FullscreenTarget::Activity(self.room.clone());
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(4.0))
            .map(|el| match self.host {
                HostWindow::Main => el.child(glyph(
                    "activity-pop-out",
                    Icon::ExternalLink,
                    "Pop out",
                    !shown.can_pop_out,
                    self.sends(ActivityAction::PopOut(self.room.clone())),
                )),
                HostWindow::Popout(id) => el.child(glyph(
                    "activity-bring-back",
                    Icon::ArrowBackUp,
                    "Bring back",
                    false,
                    self.sends(ActivityAction::BringBack(id)),
                )),
            })
            .child(glyph(
                "activity-fullscreen",
                fill,
                fills,
                !shown.can_fill,
                self.sends(ActivityAction::ToggleFullscreen(target)),
            ))
            .when(shown.can_end, |el| {
                let (app, room, host) = (self.app.clone(), self.room.clone(), self.host);
                el.child(
                    div()
                        .flex_none()
                        .mx(px(2.0))
                        .w(px(1.0))
                        .h(px(16.0))
                        .bg(theme::hairline()),
                )
                .child(
                    div()
                        .flex_none()
                        .debug_selector(|| "activity-end".to_string())
                        .child(
                            Button::new("activity-end-button", "End activity")
                                .icon(Icon::PlayerStop)
                                .variant(ButtonVariant::GhostDanger)
                                .size(ButtonSize::Sm)
                                .on_click(move |_, cx| app.ask_end(room.clone(), host, cx)),
                        ),
                )
            })
    }

    /// Where the activity itself is mounted via `ActivityRendererRegistry`. It fills this, and has
    /// all input in it.
    fn slot(&self, activity_id: &str, window: &mut Window, cx: &mut App) -> AnyElement {
        if let Some(renderer) = activity_renderer::registry(cx).renderer_for(activity_id) {
            renderer.render(&self.app, &self.room, self.host, window, cx)
        } else {
            div()
                .debug_selector(|| "activity-slot".to_string())
                .size_full()
                .into_any_element()
        }
    }

    fn popped_out(&self, shown: &Shown, out: &PoppedOutRoom) -> impl IntoElement + use<> {
        div()
            .debug_selector(|| "activity-popped-out".to_string())
            .size_full()
            .px(px(24.0))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(theme::SPACE_3))
            .child(icon(
                activity_icon(&shown.activity),
                px(40.0),
                theme::text_3(),
            ))
            .child(
                div()
                    .max_w_full()
                    .text_center()
                    .text_size(px(theme::TEXT_MD))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::text_2())
                    .child(emoji_text(format!(
                        "{} is open in a separate window",
                        out.name
                    ))),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(theme::SPACE_2))
                    .child(
                        div()
                            .debug_selector(|| "activity-focus-window".to_string())
                            .child(
                                Button::new("activity-focus-window-button", "Focus window")
                                    .icon(Icon::ExternalLink)
                                    .variant(ButtonVariant::Secondary)
                                    .on_click(self.sends(ActivityAction::FocusPopout(out.popout))),
                            ),
                    )
                    .child(
                        div()
                            .debug_selector(|| "activity-bring-back".to_string())
                            .child(
                                Button::new("activity-bring-back-button", "Bring back")
                                    .icon(Icon::ArrowBackUp)
                                    .variant(ButtonVariant::Ghost)
                                    .on_click(self.sends(ActivityAction::BringBack(out.popout))),
                            ),
                    ),
            )
    }
}

/// What the room says, over the activity: its last state stays readable, and gets no input.
fn banner(says: &'static str) -> impl IntoElement {
    let ground = gpui::Hsla::from(theme::canvas()).opacity(0.45);
    let layer = div()
        .debug_selector(|| "activity-banner".to_string())
        .absolute()
        .inset_0()
        .p(px(theme::SPACE_3))
        .bg(ground)
        .occlude()
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .max_w_full()
                .px(px(16.0))
                .py(px(8.0))
                .rounded_full()
                .border_1()
                .border_color(theme::border_light())
                .bg(theme::surface())
                .shadow(theme::shadow_2())
                .text_center()
                .text_size(px(theme::TEXT_SM))
                .line_height(px(17.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text())
                .child(says),
        );
    appears(layer, "activity-banner-appears", COVER, Moves::Overlays)
}

impl Render for ActivityView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let activity_id = self.app.read_model(cx, |m| {
            m.activities
                .room(&self.room)
                .map(|room| room.activity_id.clone())
                .unwrap_or_default()
        });
        let supported = activity_renderer::registry(cx).supports(&activity_id);
        let shown = self
            .app
            .read_model(cx, |m| Shown::of(m, &self.room, self.host, supported));
        // Solid also where the rest of the window lets the desktop through: a page is not drawn for
        // what is behind it.
        let view = div()
            .debug_selector(|| "activity-view".to_string())
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(theme::canvas());
        if let Some(out) = &shown.popped_out {
            return view.child(self.popped_out(&shown, out));
        }
        let content = if shown.supported {
            self.slot(&shown.activity, window, cx)
        } else {
            div()
                .debug_selector(|| "activity-no-ui".to_string())
                .size_full()
                .p(px(theme::SPACE_4))
                .flex()
                .items_center()
                .justify_center()
                .text_center()
                .text_size(px(theme::TEXT_MD))
                .text_color(theme::text_3())
                .child(NO_UI)
                .into_any_element()
        };
        let floats = shown.floats();
        // What the room says lies over it and keeps the pointer: the controls stay beside it.
        let chrome = floats.then(|| self.chrome.draw(shown.banner.is_some(), window, cx));
        let body = div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(content)
            .children(shown.banner.map(banner))
            .children(chrome.flatten().map(|opacity| {
                pill()
                    .opacity(opacity)
                    .debug_selector(|| "activity-controls-over".to_string())
                    .child(self.controls(&shown))
            }))
            .when(floats, |body| {
                body.on_mouse_move(cx.listener(|view, _, _, cx| pointer_moved(view, cx)))
            });
        view.when(!floats, |view| {
            view.child(
                div()
                    .debug_selector(|| "activity-bar".to_string())
                    .flex_none()
                    .w_full()
                    .h(px(36.0))
                    .px(px(8.0))
                    .flex()
                    .items_center()
                    .justify_end()
                    .border_b_1()
                    .border_color(theme::hairline())
                    .child(self.controls(&shown)),
            )
        })
        .child(body)
    }
}
