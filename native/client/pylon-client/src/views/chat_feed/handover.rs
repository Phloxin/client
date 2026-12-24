// Opening something the other pane already has takes the keyboard there, and where it was in front
// its view is not made anew: this is how the view that is there hears of it, and whether it is then
// to take the typing into its box.

use gpui::{App, Window};
use pylon_client_state::{Page, chat::layout::PaneId};

use crate::views::connection::ViewApp;

pub(crate) struct KeyboardCall {
    pane: PaneId,
    /// How often the keyboard had moved over when this view last looked.
    moves: u64,
    /// It has moved to this view, and the next frame answers.
    called: bool,
}

impl KeyboardCall {
    pub fn new(app: &ViewApp, pane: PaneId, cx: &App) -> Self {
        Self {
            pane,
            moves: app.read_model(cx, |m| m.chat.layout.keyboard_moves()),
            called: false,
        }
    }

    /// Looks after the tabs have changed. Says whether the keyboard has just come to this view's
    /// pane, so that the view draws a frame to answer in.
    pub fn heard(&mut self, app: &ViewApp, cx: &App) -> bool {
        let (moves, here) = app.read_model(cx, |m| {
            let layout = &m.chat.layout;
            (
                layout.keyboard_moves(),
                layout.active_pane_id() == self.pane,
            )
        });
        let came = std::mem::replace(&mut self.moves, moves) < moves && here;
        self.called |= came;
        came
    }

    /// Asked in every frame: whether the box is to take the typing now. Not from somebody who
    /// writes in a field of one line or goes through things with keys, and not past what lies over
    /// the panes.
    pub fn answer(&mut self, app: &ViewApp, window: &Window, cx: &App) -> bool {
        if !std::mem::take(&mut self.called) {
            return false;
        }
        let contexts = window.context_stack();
        let within = |name: &str| contexts.iter().any(|context| context.contains(name));
        let free =
            within("MultiLineInput") || !within("TextInput") && !window.last_input_was_keyboard();
        free && app.read_model(cx, |m| {
            m.ui.page == Page::Stage
                && m.ui.open_menu.is_none()
                && m.ui.confirm.is_none()
                && m.ui.share_picker.is_none()
                && m.chat.server_dialog.is_none()
                && m.chat.ask_password.is_none()
                && m.chat.file_edit.is_none()
                && m.chat.viewer.is_none()
        })
    }
}
