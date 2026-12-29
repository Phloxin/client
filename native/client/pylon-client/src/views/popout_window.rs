// The window of an activity, or of a video of the chat, that was popped out of the main one.
//
// Opened and closed by `app/popouts.rs`, as the model says. It shows what the tab or the card did, in the
// same place for it, and the program's notices. The question whether to end the activity is asked here
// when it was pressed here.
//
// Sends `ActivityAction::{ToggleFullscreen, LeaveFullscreen}`.

use std::time::Instant;

use gpui::{
    AnyView, App, Context, Entity, FocusHandle, Focusable, KeyDownEvent, Window, canvas, deferred,
    div, prelude::*, px,
};
use pylon_client_state::{
    Action, ActivityAction, Changed, ClientModel,
    activities::{FullscreenTarget, HostWindow, PopoutId, PopoutTarget},
};
use pylon_ui::{theme, ui_font};

use super::{
    activity_view::ActivityView, confirm::ConfirmDialogView, connection::ViewApp,
    notices::NoticesView, player::PlayerView,
};
use crate::{
    app::{ClientApp, ModelChanged},
    window_shell::{Follow, FollowsFullscreen},
};

/// What a window is called: by its activity or its video.
pub(crate) fn title_of(m: &ClientModel, id: PopoutId) -> Option<String> {
    let title = match &m.activities.popouts().get(&id)?.target {
        PopoutTarget::Activity(room) => m.activity_name(room),
        PopoutTarget::YouTube { title, .. } => title.clone().unwrap_or_default(),
    };
    Some(if title.trim().is_empty() {
        match &m.activities.popouts().get(&id)?.target {
            PopoutTarget::Activity(_) => "Activity".to_owned(),
            PopoutTarget::YouTube { .. } => "YouTube".to_owned(),
        }
    } else {
        title
    })
}

pub(crate) struct PopoutView {
    app: Entity<ClientApp>,
    id: PopoutId,
    /// What can fill it.
    target: FullscreenTarget,
    body: AnyView,
    notices: Entity<NoticesView>,
    question: Entity<ConfirmDialogView>,
    focus_handle: FocusHandle,
    fullscreen: FollowsFullscreen,
    title: String,
}

impl PopoutView {
    pub(crate) fn new(
        app: Entity<ClientApp>,
        id: PopoutId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.subscribe(&app, |_, _, changed: &ModelChanged, cx| {
            if changed.0.intersects(Changed::ACTIVITIES) {
                cx.notify();
            }
        })
        .detach();
        // It may be made fullscreen by the desktop, or be taken out of it.
        cx.observe_window_bounds(window, |_, _, cx| cx.notify())
            .detach();
        let app_vis = app.clone();
        let weak_vis = cx.weak_entity();
        window
            .observe_window_visibility(move |visibility, window, cx| {
                if !visibility.is_visible() {
                    app_vis.update(cx, |app, _| app.web_window_hidden(window.window_handle()));
                } else {
                    let _ = weak_vis.update(cx, |_, cx| cx.notify());
                }
            })
            .detach();

        let host = HostWindow::Popout(id);
        let view = ViewApp::live(app.clone());
        let popout = app.read(cx).model().activities.popouts().get(&id);
        let (target, body) = match popout.map(|popout| popout.target.clone()) {
            Some(PopoutTarget::Activity(room)) => (
                FullscreenTarget::Activity(room.clone()),
                cx.new(|cx| ActivityView::new(view, room, host, cx)).into(),
            ),
            _ => (
                FullscreenTarget::PopoutYouTube(id),
                cx.new(|cx| PlayerView::new(view, host, cx)).into(),
            ),
        };
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);
        Self {
            notices: cx.new(|cx| NoticesView::new(app.clone(), cx)),
            question: cx.new(|cx| ConfirmDialogView::in_window(app.clone(), host, cx)),
            app,
            id,
            target,
            body,
            focus_handle,
            fullscreen: FollowsFullscreen::default(),
            title: String::new(),
        }
    }

    fn act(&self, action: ActivityAction, cx: &mut App) {
        self.app
            .update(cx, |app, cx| app.act(Action::Activity(action), cx));
    }

    fn is_fullscreen(&self, cx: &App) -> bool {
        let activities = &self.app.read(cx).model().activities;
        activities.fullscreen(HostWindow::Popout(self.id)).is_some()
    }

    /// Before whatever has the keyboard: these are the window's also while something is played in it.
    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.app.update(cx, |app, _| app.input_seen());
        if event.keystroke.modifiers.modified() {
            return;
        }
        let asks = self.app.read(cx).question_host() == HostWindow::Popout(self.id);
        match event.keystroke.key.as_str() {
            "f11" => {
                cx.stop_propagation();
                if !event.is_held {
                    self.act(ActivityAction::ToggleFullscreen(self.target.clone()), cx);
                }
            }
            // The question takes it first.
            "escape" if !asks && self.is_fullscreen(cx) => {
                cx.stop_propagation();
                let host = HostWindow::Popout(self.id);
                self.act(ActivityAction::LeaveFullscreen(host), cx);
            }
            _ => {}
        }
    }

    /// Makes the window what the model wants, or tells it what became of the window.
    fn follow_fullscreen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let wanted = self.is_fullscreen(cx);
        let is = window.is_fullscreen();
        match self.fullscreen.step(wanted, is, Instant::now()) {
            Follow::Nothing => {}
            Follow::Toggle => window.toggle_fullscreen(),
            Follow::Tell(on) => {
                let action = if on {
                    ActivityAction::ToggleFullscreen(self.target.clone())
                } else {
                    ActivityAction::LeaveFullscreen(HostWindow::Popout(self.id))
                };
                let app = self.app.clone();
                cx.defer(move |cx| {
                    app.update(cx, |app, cx| app.act(Action::Activity(action), cx));
                });
            }
        }
    }
}

#[cfg(test)]
mod tests;

impl Focusable for PopoutView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for PopoutView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = title_of(self.app.read(cx).model(), self.id);
        // What it showed is in the main window again, or over, while this one is still closing: it is
        // not drawn in both.
        let is_there = title.is_some();
        self.app.update(cx, |app, _| {
            app.drain_web_dropped_images(window);
            if is_there {
                app.begin_web_window_frame(window.window_handle());
            }
        });
        if let Some(title) = title.filter(|title| *title != self.title) {
            window.set_window_title(&title);
            self.title = title;
        }
        if is_there {
            self.follow_fullscreen(window, cx);
        }
        div()
            .id("popout-root")
            .debug_selector(|| "popout-window".to_string())
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(theme::canvas())
            .font(ui_font())
            .text_color(theme::text())
            .text_size(px(theme::TEXT_BASE))
            .track_focus(&self.focus_handle)
            .capture_key_down(cx.listener(Self::on_key))
            .on_mouse_move(cx.listener(|view, _, _, cx| {
                view.app.update(cx, |app, _| app.input_seen());
            }))
            .when(is_there, |root| {
                let app_end = self.app.clone();
                let frame_end = canvas(
                    |_, _, _| {},
                    move |_, _, window, cx| {
                        app_end.update(cx, |app, _| {
                            app.end_web_window_frame(window.window_handle());
                        });
                    },
                )
                .absolute()
                .size_0();
                root.child(self.body.clone())
                    .child(self.notices.clone())
                    .child(self.question.clone())
                    .child(deferred(frame_end).with_priority(1000))
            })
    }
}
