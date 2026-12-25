//! The windows of activities and videos. The model says which there are: after every change of it the
//! windows are brought in step, so that none outlives what it shows and none is missing.

use std::collections::BTreeMap;

use gpui::{Context, Window, WindowBackgroundAppearance};
use pylon_activities_api::RoomId;
use pylon_client_state::{
    Action, ActivityAction, ConfirmAction,
    activities::{HostWindow, PopoutId},
};

use super::ClientApp;
use crate::{
    views::popout_window::{PopoutView, title_of},
    window_shell::{self, Held},
};

/// The windows there are, and those on their way. `W` is a window.
pub(crate) struct PopoutWindows<W> {
    /// `None` while the window is still being opened.
    windows: BTreeMap<PopoutId, Option<W>>,
    /// Which place on the screen each has, open or not yet: no two the same.
    places: BTreeMap<PopoutId, usize>,
    to_focus: Vec<PopoutId>,
    ended: bool,
}

impl<W> Default for PopoutWindows<W> {
    fn default() -> Self {
        Self {
            windows: BTreeMap::new(),
            places: BTreeMap::new(),
            to_focus: Vec::new(),
            ended: false,
        }
    }
}

/// What is to be done with a window.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Step<W> {
    Open(PopoutId),
    Close(W),
    Focus(W),
}

impl<W: Copy> PopoutWindows<W> {
    /// The window is to come to the front with the next step.
    pub(crate) fn ask_focus(&mut self, id: PopoutId) {
        self.to_focus.push(id);
    }

    /// What brings the windows in step with those there should be.
    pub(crate) fn follow(&mut self, wanted: &[PopoutId]) -> Vec<Step<W>> {
        let wanted = if self.ended { &[] } else { wanted };
        let mut steps = Vec::new();
        // One that is not open yet is closed when it is (`opened`).
        let gone = self.windows.extract_if(.., |id, _| !wanted.contains(id));
        steps.extend(gone.filter_map(|(_, window)| window).map(Step::Close));
        self.places.retain(|id, _| wanted.contains(id));
        for id in wanted {
            self.windows.entry(*id).or_insert_with(|| {
                steps.push(Step::Open(*id));
                None
            });
            if !self.places.contains_key(id) {
                let free = (0..).find(|place| !self.places.values().any(|taken| taken == place));
                self.places.insert(*id, free.unwrap_or_default());
            }
        }
        // One on its way is in front once it is there.
        let focused = self.to_focus.drain(..);
        let focused = focused.filter_map(|id| *self.windows.get(&id)?);
        steps.extend(focused.map(Step::Focus));
        steps
    }

    /// A window is there. It is given back where it is not wanted any more, to be closed.
    pub(crate) fn opened(&mut self, id: PopoutId, window: W) -> Option<W> {
        match self.windows.get_mut(&id) {
            Some(place) => {
                *place = Some(window);
                None
            }
            None => Some(window),
        }
    }

    pub(crate) fn window_mut(&mut self, id: PopoutId) -> Option<&mut W> {
        self.windows.get_mut(&id)?.as_mut()
    }

    /// The first place that was free when the window was asked for.
    fn place(&self, id: PopoutId) -> usize {
        self.places.get(&id).copied().unwrap_or_default()
    }

    /// How many are open.
    pub(crate) fn open(&self) -> usize {
        self.windows.values().flatten().count()
    }

    /// No window is opened from now on, and all there are go with the next step.
    pub(crate) fn end(&mut self) {
        self.ended = true;
    }
}

impl ClientApp {
    pub(super) fn sync_popout_windows(&mut self, cx: &mut Context<Self>) {
        let wanted: Vec<PopoutId> = self.model.activities.popouts().keys().copied().collect();
        for step in self.popouts.follow(&wanted) {
            match step {
                Step::Open(id) => self.open_popout_window(id, cx),
                Step::Close(window) => {
                    self.web_window_closed(window.handle());
                    window.close(cx);
                }
                Step::Focus(window) => window.bring_to_front(cx),
            }
        }
    }

    fn open_popout_window(&mut self, id: PopoutId, cx: &mut Context<Self>) {
        let title = title_of(&self.model, id).unwrap_or_default();
        let solid = WindowBackgroundAppearance::Opaque;
        let options = window_shell::options(title.into(), solid, self.popouts.place(id), cx);
        let this = cx.weak_entity();
        let closing = this.clone();
        let closes = move |cx: &mut gpui::App| {
            let _ = closing.update(cx, |app, cx| {
                if let Some(window) = app.popouts.window_mut(id) {
                    window.is_closing();
                    let handle = window.handle();
                    app.web_window_closed(handle);
                }
                app.close_popout(id, cx);
            });
        };
        let app = cx.entity();
        // On a turn of its own: the program may be in the middle of being made.
        cx.spawn(async move |_, cx| {
            let opening = cx.update(|cx| {
                let build = move |window: &mut Window, cx: &mut Context<PopoutView>| {
                    PopoutView::new(app, id, window, cx)
                };
                window_shell::open(options, closes, build, cx)
            });
            let opened = opening.await;
            let _ = this.update(cx, |app, cx| match opened {
                Ok(window) => {
                    if let Some(unwanted) = app.popouts.opened(id, Held::new(window)) {
                        unwanted.close(cx);
                    }
                }
                Err(error) => {
                    tracing::error!(%error, "the window of an activity or a video did not open");
                    app.close_popout(id, cx);
                }
            });
        })
        .detach();
    }

    fn close_popout(&mut self, id: PopoutId, cx: &mut Context<Self>) {
        self.act(Action::Activity(ActivityAction::ClosePopout(id)), cx);
    }

    pub(super) fn close_popouts_for_quit(&mut self, cx: &mut Context<Self>) {
        self.popouts.end();
        self.sync_popout_windows(cx);
    }

    /// Asks whether to end a room, in the window that was pressed in.
    pub(crate) fn ask_end(&mut self, room: RoomId, host: HostWindow, cx: &mut Context<Self>) {
        self.act(Action::Activity(ActivityAction::AskEnd(room)), cx);
        self.end_asked_in = match host {
            HostWindow::Main => None,
            HostWindow::Popout(id) => Some(id),
        };
    }

    /// The window that shows the question there is now: the one it was asked in, while that has the
    /// activity it is about. Every other question is the main window's.
    pub(crate) fn question_host(&self) -> HostWindow {
        let asks = self.model.ui.confirm.as_ref().map(|asks| &asks.action);
        match (asks, self.end_asked_in) {
            (Some(ConfirmAction::EndActivity(room)), Some(id))
                if self.model.activities.popout_of(room) == Some(id) =>
            {
                HostWindow::Popout(id)
            }
            _ => HostWindow::Main,
        }
    }
}

#[cfg(test)]
pub(super) mod tests;
