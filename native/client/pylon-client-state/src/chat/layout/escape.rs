//! What one press of Escape closes: the topmost layer that is open, and only that one.

use super::content::TabId;

/// What is open. The widget with the keyboard focus sees Escape first and may keep it; this is for
/// the press nothing kept.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OpenLayers {
    /// A key combination is being recorded.
    pub key_capture: bool,
    /// A tab is being dragged.
    pub tab_drag: bool,
    /// A menu, a popover, the emoji picker or the mention popup.
    pub popup: bool,
    /// A modal dialog, a confirmation, or an image or file viewer.
    pub dialog: bool,
    /// The incoming-call overlay is showing.
    pub incoming_call: bool,
    /// An activity or a video of the chat fills the fullscreen window. The stage then does not.
    pub activity_fullscreen: bool,
    /// The stage's own fullscreen: the window fullscreen and the stage alone in it.
    pub stage_only: bool,
    /// The stage alone in the window without fullscreen.
    pub theatre: bool,
    /// The settings are open.
    pub settings: bool,
    /// The active pane's chat search bar.
    pub chat_search: bool,
    /// The active pane's composer is replying to a message.
    pub reply: bool,
    /// The active pane's front tab where it is a preview that can close: see
    /// [`super::Layout::closable_preview`].
    pub preview_tab: Option<TabId>,
    /// The active pane shows the stage with a stream focused that can be unfocused.
    pub focused_stream: bool,
}

/// What to close.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EscapeStep {
    /// Stop recording.
    KeyCapture,
    /// Put the dragged tab back.
    TabDrag,
    Popup,
    Dialog,
    /// Hide the overlay; nothing is declined.
    IncomingCall,
    ActivityFullscreen,
    StageOnly,
    Theatre,
    Settings,
    ChatSearch,
    Reply,
    /// Close this tab. A pinned tab never closes on Escape.
    PreviewTab(TabId),
    /// Back to the grid of streams.
    FocusedStream,
}

/// The one thing this press closes, or `None` when it is not ours.
pub fn escape_step(open: &OpenLayers) -> Option<EscapeStep> {
    [
        (open.key_capture, EscapeStep::KeyCapture),
        (open.tab_drag, EscapeStep::TabDrag),
        (open.popup, EscapeStep::Popup),
        (open.dialog, EscapeStep::Dialog),
        (open.incoming_call, EscapeStep::IncomingCall),
        (open.activity_fullscreen, EscapeStep::ActivityFullscreen),
        (open.stage_only, EscapeStep::StageOnly),
        (open.theatre, EscapeStep::Theatre),
        (open.settings, EscapeStep::Settings),
        (open.chat_search, EscapeStep::ChatSearch),
        (open.reply, EscapeStep::Reply),
    ]
    .into_iter()
    .find_map(|(is_open, step)| is_open.then_some(step))
    .or_else(|| open.preview_tab.map(EscapeStep::PreviewTab))
    .or_else(|| open.focused_stream.then_some(EscapeStep::FocusedStream))
}
