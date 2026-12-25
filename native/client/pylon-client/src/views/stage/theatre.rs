// Theatre mode's own part of the stage: the people of the call at the left edge, and the microphone
// and the sound under them, since the sidebar that has both is not there. A view of its own, so that
// somebody speaking does not draw the stage anew.

use gpui::{
    Context, FocusHandle, IntoElement, MouseButton, Render, SharedString, Window, div, prelude::*,
    px, rgb, rgba,
};
use pylon_client_state::{Action, CallBarEntry, Changed, call::people_on_stage};
use pylon_ui::{
    Avatar, AvatarSize, Icon, emoji_text, icon, theme,
    widgets::{ButtonVariant, IconButton, PylonTooltipExt},
};

use crate::views::connection::ViewApp;

const AVATAR: f32 = 34.0;
const BUTTON: f32 = 40.0;

pub(super) struct TheatreView {
    app: ViewApp,
    mic: FocusHandle,
    sound: FocusHandle,
    /// How much at the lower edge of the stage the buttons stay above.
    above: f32,
}

/// One of the two buttons.
struct Toggle {
    id: &'static str,
    icon: Icon,
    off: bool,
    says: &'static str,
    action: Action,
}

impl TheatreView {
    pub(super) fn new(app: ViewApp, cx: &mut Context<Self>) -> Self {
        app.subscribe(cx, |this, changed, cx| {
            let ours = Changed::STAGE | Changed::SIDEBAR | Changed::CALL_BAR | Changed::DOCK;
            if changed.intersects(ours) && this.app.read_model(cx, |m| m.ui.theatre) {
                cx.notify();
            }
        })
        .detach();
        Self {
            app,
            mic: cx.focus_handle(),
            sound: cx.focus_handle(),
            above: 0.0,
        }
    }

    pub(super) fn stay_above(&mut self, above: f32, cx: &mut Context<Self>) {
        if self.above != above {
            self.above = above;
            cx.notify();
        }
    }

    fn person(&self, person: CallBarEntry, cx: &Context<Self>) -> impl IntoElement + use<> {
        let badge = if person.deafened {
            Some(("deafened", Icon::HeadphonesOff))
        } else if person.muted {
            Some(("muted", Icon::MicrophoneOff))
        } else {
            None
        };
        let name = format!("theatre-person-{}", person.id.as_str());
        let selector = name.clone();
        let badge = badge.map(|(what, badge)| {
            let selector = format!("{name}-{what}");
            div()
                .debug_selector(move || selector.clone())
                .absolute()
                .right(px(-4.0))
                .bottom(px(-4.0))
                .size(px(21.0))
                .rounded_full()
                .bg(rgb(0x0c0c10))
                .border_2()
                .border_color(rgba(0x0000008c))
                .flex()
                .items_center()
                .justify_center()
                .child(icon(badge, px(11.0), theme::danger()))
        });
        let streams = person.streaming.then(|| {
            let selector = format!("{name}-streams");
            div()
                .debug_selector(move || selector.clone())
                .flex_none()
                .child(icon(Icon::VideoFilled, px(14.0), theme::primary()))
        });
        // White on a dark ground in every theme: it lies over a picture.
        div()
            .id(SharedString::from(name))
            .debug_selector(move || selector.clone())
            .flex_none()
            .max_w(px(240.0))
            .pl(px(5.0))
            .pr(px(12.0))
            .py(px(5.0))
            .rounded_full()
            .bg(rgba(0x00000073))
            .text_color(rgb(0xffffff))
            .flex()
            .items_center()
            .gap(px(8.0))
            // Not the stream under it; what is between the people is the stream's.
            .occlude()
            .child(
                div()
                    .relative()
                    .flex_none()
                    .child(
                        Avatar::new(person.name.clone())
                            .id(gpui::SharedString::from(format!(
                                "theatre-avatar-{}",
                                person.id.as_str()
                            )))
                            .image(self.app.avatar_for_client(&person.id, cx))
                            .size(AvatarSize::Custom(AVATAR))
                            // The stream would show through it.
                            .opaque_stack(true)
                            .speaking(person.speaking),
                    )
                    .children(badge),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(theme::TEXT_SM))
                    .child(emoji_text(person.name)),
            )
            .children(streams)
    }

    fn toggle(&self, toggle: Toggle, focus: &FocusHandle) -> impl IntoElement + use<> {
        let Toggle {
            id,
            icon,
            off,
            says,
            action,
        } = toggle;
        let app = self.app.clone();
        div()
            .id((id, 0_usize))
            .debug_selector(move || id.to_owned())
            .rounded(px(theme::RADIUS_MD))
            .bg(theme::plate())
            .border_1()
            .border_color(theme::hairline())
            .occlude()
            .pylon_tooltip(says)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                IconButton::new(id, icon)
                    .variant(if off {
                        ButtonVariant::Danger
                    } else {
                        ButtonVariant::Ghost
                    })
                    .size(px(BUTTON))
                    .icon_size(px(18.0))
                    .focus_handle(focus.clone())
                    .on_click(move |_, cx| app.act(action.clone(), cx)),
            )
    }
}

impl Render for TheatreView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (people, muted, deafened) = self.app.read_model(cx, |m| {
            let call = &m.core.call;
            (
                people_on_stage(m),
                call.muted || call.gagged,
                call.deafened || call.server_deafened,
            )
        });
        let mic = Toggle {
            id: "theatre-mic",
            icon: if muted {
                Icon::MicrophoneOff
            } else {
                Icon::Microphone
            },
            off: muted,
            says: if muted {
                "Unmute microphone"
            } else {
                "Mute microphone"
            },
            action: Action::ToggleMute,
        };
        let sound = Toggle {
            id: "theatre-sound",
            icon: if deafened {
                Icon::HeadphonesOff
            } else {
                Icon::Headphones
            },
            off: deafened,
            says: if deafened { "Undeafen" } else { "Deafen" },
            action: Action::ToggleDeafen,
        };
        let mut list = div().my_auto().flex().flex_col().items_start().gap(px(6.0));
        for person in people {
            list = list.child(self.person(person, cx));
        }
        div()
            .absolute()
            .inset_0()
            .child(
                div()
                    .id("theatre-people")
                    .debug_selector(|| "theatre-people".to_owned())
                    .absolute()
                    .left_0()
                    .top_0()
                    .bottom_0()
                    .px(px(12.0))
                    .py(px(16.0))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .child(list),
            )
            .child(
                div()
                    .absolute()
                    .left(px(16.0))
                    .bottom(px(16.0 + self.above))
                    .flex()
                    .gap(px(8.0))
                    .child(self.toggle(mic, &self.mic))
                    .child(self.toggle(sound, &self.sound)),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, time::Instant};

    use gpui::TestAppContext;
    use pylon_call_api::{CallState, ClientEvent};
    use pylon_client_state::{ClientModel, TabAction, chat::layout::Content};

    use super::*;
    use crate::views::test_window::{
        ANA, GAMES, GENERAL, ME, MIA, TestWindow, connected, join, open, screen_of, watch,
    };

    /// In the call with mia, who is muted, and ana, who is deafened, both sharing; ben is in another
    /// channel. The streams are in front.
    fn in_call(cx: &mut TestAppContext) -> TestWindow<'_> {
        let mut model: ClientModel = connected();
        join(&mut model, GENERAL);
        let mut directory = (*model.core.directory).clone();
        let ours = directory.voice[&ME.into()].clone();
        for (client, channel, muted, deafened) in [
            (MIA, GENERAL, true, false),
            (ANA, GENERAL, false, true),
            (4, GAMES, false, false),
        ] {
            let mut voice = ours.clone();
            voice.channel = channel.into();
            (voice.muted, voice.deafened) = (muted, deafened);
            directory.voice.insert(client.into(), voice);
        }
        let _ = model.event(ClientEvent::Directory(Arc::new(directory)), Instant::now());
        watch(&mut model, &[MIA, ANA]);
        let mut w = open(model, cx);
        let tab = w.tab_of(&Content::Streams(GENERAL.into()));
        w.tab(TabAction::Activate(tab));
        w
    }

    fn press_the_button(w: &mut TestWindow) {
        w.act(Action::StagePointerMoved);
        w.click("stage-theatre-btn");
    }

    #[gpui::test]
    fn the_button_puts_the_stage_alone_in_the_window_under_its_title_and_back(
        cx: &mut TestAppContext,
    ) {
        let mut w = in_call(cx);
        assert!(w.shows("rail") && !w.shows("theatre-people"));
        press_the_button(&mut w);
        assert!(w.shows("stage-alone") && !w.shows("rail"));
        assert!(!w.model(|m| m.wants_fullscreen()));
        let title = w.bounds("window-header").unwrap();
        let stage = w.bounds("stage-alone-body").unwrap();
        assert_eq!(stage.origin.y, title.bottom());
        assert_eq!((stage.size.width, stage.bottom()), (px(1280.0), px(800.0)));
        press_the_button(&mut w);
        assert!(w.shows("rail") && !w.shows("theatre-people"));
    }

    #[gpui::test]
    fn the_people_of_the_call_are_at_the_left_with_what_is_off_and_who_streams(
        cx: &mut TestAppContext,
    ) {
        let mut w = in_call(cx);
        press_the_button(&mut w);
        let mut tops = Vec::new();
        for client in [ANA, ME, MIA] {
            let at = w.bounds(&format!("theatre-person-{client}")).unwrap();
            assert_eq!(at.left(), px(12.0));
            tops.push(at.top());
        }
        assert!(tops.is_sorted(), "ana, chris, mia: {tops:?}");
        for (shown, name) in [
            (true, "2-muted"),
            (true, "3-deafened"),
            (true, "2-streams"),
            (false, "1-muted"),
            (false, "1-streams"),
            (false, "3-muted"),
            (false, "4"),
        ] {
            assert_eq!(w.shows(&format!("theatre-person-{name}")), shown, "{name}");
        }
    }

    #[gpui::test]
    fn the_two_buttons_mute_and_deafen_us_and_are_no_click_on_the_stream(cx: &mut TestAppContext) {
        let mut w = in_call(cx);
        w.act(Action::FocusTile(screen_of(MIA)));
        press_the_button(&mut w);
        w.click("theatre-mic");
        assert!(w.model(|m| m.core.call.muted));
        w.click("theatre-sound");
        assert!(w.model(|m| m.core.call.deafened));
        w.click("theatre-person-3");
        let focused = w.model(|m| m.ui.selected_tile.clone());
        assert_eq!(focused, Some(screen_of(MIA)));
        // They stay above the row of small streams.
        let strip = w.bounds("stage-thumbnail-strip").unwrap();
        let row = strip.bottom() - px(theme::STRIP_TILE_HEIGHT);
        assert!(w.bounds("theatre-mic").unwrap().bottom() <= row);
    }

    #[gpui::test]
    fn escape_leaves_theatre_mode_after_fullscreen(cx: &mut TestAppContext) {
        let mut w = in_call(cx);
        press_the_button(&mut w);
        w.act(Action::ToggleFullscreen);
        assert!(!w.shows("window-header"));
        w.unfocus();
        w.keys("escape");
        assert!(w.model(|m| m.ui.theatre && !m.ui.stage_only));
        assert!(w.shows("theatre-people") && w.shows("window-header"));
        w.keys("escape");
        assert!(!w.model(|m| m.ui.theatre));
        assert!(w.shows("rail"));
    }

    #[gpui::test]
    fn theatre_mode_ends_with_the_call(cx: &mut TestAppContext) {
        let mut w = in_call(cx);
        press_the_button(&mut w);
        w.app.update(w.cx, |app, cx| {
            app.hear_core_for_test(ClientEvent::Call(CallState::default()), cx);
        });
        w.cx.run_until_parked();
        assert!(!w.model(|m| m.ui.theatre));
        assert!(w.shows("rail") && !w.shows("theatre-people"));
    }
}
