// The cover over the whole window while the server's connection is down and being tried again.

use std::time::Duration;

use gpui::{
    App, Context, FocusHandle, FontWeight, MouseButton, Task, Window, deferred, div, prelude::*, px,
};
use pylon_call_api::{AccountState, EventLink};
use pylon_client_state::{Action, Changed, ConfirmAction};
use pylon_ui::{
    motion::{COVER, Moves, appears},
    theme,
};

use crate::views::{bookmarks::drawing, connection::ViewApp, parts::focus_on_open};

const ART_WIDTH: usize = 31;
const ART_HEIGHT: usize = 11;
/// Steps a ring takes from the middle to the edge.
const RING_PERIOD: f32 = 9.0;
const STEP: Duration = Duration::from_millis(130);

/// Rings going out from a node, two at a time. A character is about twice as high as it is wide.
fn radar(step: u32) -> Vec<String> {
    let (cx, cy) = ((ART_WIDTH - 1) / 2, (ART_HEIGHT - 1) / 2);
    let first = step as f32 % RING_PERIOD;
    let second = (step as f32 + RING_PERIOD / 2.0) % RING_PERIOD;
    (0..ART_HEIGHT)
        .map(|y| {
            (0..ART_WIDTH)
                .map(|x| {
                    if (x, y) == (cx, cy) {
                        return '◉';
                    }
                    let dx = (x as f32 - cx as f32) / 2.0;
                    let away = dx.hypot(y as f32 - cy as f32);
                    let on_ring = (away - first).abs() < 0.42 || (away - second).abs() < 0.42;
                    if on_ring && away > 0.6 { '·' } else { ' ' }
                })
                .collect()
        })
        .collect()
}

/// Disconnects at once. In a call the model would ask first, and its question would be under the cover.
fn abort(app: &ViewApp, cx: &mut App) {
    app.act(Action::RequestSignOut, cx);
    let asked = app.read_model(cx, |m| {
        m.ui.confirm
            .as_ref()
            .is_some_and(|dialog| dialog.action == ConfirmAction::SignOut)
    });
    if asked {
        app.act(Action::ConfirmDialog, cx);
    }
}

pub struct ReconnectingView {
    app: ViewApp,
    focus: FocusHandle,
    was_open: bool,
    step: u32,
    /// Moves the rings while the cover shows.
    ticks: Option<Task<()>>,
}

impl ReconnectingView {
    pub(crate) fn new(app: ViewApp, cx: &mut Context<Self>) -> Self {
        app.subscribe(cx, |_, changed, cx| {
            if changed.intersects(Changed::BANNER | Changed::SIGN_IN | Changed::SIDEBAR) {
                cx.notify();
            }
        })
        .detach();
        Self {
            app,
            focus: cx.focus_handle(),
            was_open: false,
            step: 0,
            ticks: None,
        }
    }

    fn keep_ticking(&mut self, on: bool, cx: &mut Context<Self>) {
        if !on {
            self.ticks = None;
        } else if self.ticks.is_none() {
            self.ticks = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(STEP).await;
                    let moved = this.update(cx, |this, cx| {
                        this.step = this.step.wrapping_add(1);
                        cx.notify();
                    });
                    if moved.is_err() {
                        return;
                    }
                }
            }));
        }
    }
}

impl Render for ReconnectingView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let down = self.app.read_model(cx, |m| {
            matches!(
                &m.core.account,
                AccountState::Online { link, .. } if *link != EventLink::Connected
            )
        });
        self.keep_ticking(down, cx);
        focus_on_open(&mut self.was_open, down, &self.focus, window, cx);
        if !down {
            return div().into_any_element();
        }
        let app = self.app.clone();
        let abort = div()
            .id("reconnecting-abort")
            .debug_selector(|| "reconnecting-abort".to_string())
            .mt(px(theme::SPACE_2))
            .px(px(28.0))
            .py(px(9.0))
            .rounded(px(theme::RADIUS_LG))
            .border_1()
            .border_color(theme::border())
            .text_size(px(theme::TEXT_SM))
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme::text_2())
            .hover(|s| {
                s.bg(theme::danger_tint())
                    .border_color(theme::danger())
                    .text_color(theme::danger())
            })
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                cx.stop_propagation();
                abort(&app, cx);
            })
            .child("Abort");
        deferred(appears(
            div()
                .id("reconnecting")
                .debug_selector(|| "reconnecting".to_string())
                .track_focus(&self.focus)
                .absolute()
                .inset_0()
                .size_full()
                .occlude()
                .bg(theme::background())
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(theme::SPACE_4))
                .child(
                    div()
                        .text_size(px(24.0))
                        .font_weight(FontWeight::BOLD)
                        .text_color(theme::text())
                        .child("Connection Dropped"),
                )
                .child(
                    div()
                        .text_size(px(theme::TEXT_MD))
                        .text_color(theme::text_2())
                        .child("Attempting to reconnect…"),
                )
                .child(drawing(&radar(self.step), 14.0, 16.0, cx).my(px(theme::SPACE_2)))
                .child(abort),
            "cover-appears",
            COVER,
            Moves::Always,
        ))
        .with_priority(90)
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use pylon_call_api::ClientEvent;

    use super::*;
    use crate::views::{
        sidebar::moving::tests::motion,
        test_window::{ME, connected, open},
    };

    #[gpui::test]
    fn the_cover_fades_in_and_then_only_its_rings_draw(cx: &mut gpui::TestAppContext) {
        for on in [true, false] {
            motion(|switches| switches.enabled = on, cx);
            let mut w = open(connected(), cx);
            w.rest();
            let lost = AccountState::Online {
                me: ME.into(),
                server: "test.local".into(),
                link: EventLink::Reconnecting { attempt: 1 },
            };
            w.app.update(w.cx, |app, cx| {
                app.hear_core_for_test(ClientEvent::Account(lost), cx);
            });
            w.cx.run_until_parked();
            assert!(w.shows("reconnecting"));
            assert_eq!(w.frame(90), on);
            assert_eq!(w.frame(89), on);
            w.frame(1);
            assert!(!w.frame(16));
        }
    }
}
