//! The shortcuts that act on tabs while a window of ours is focused, and what each one does.

use std::collections::BTreeMap;

use pylon_call_api::{AppShortcutSettings, KeyCombo, TAB_SHORTCUTS};

use super::content::Content;
use super::model::Layout;

/// An action a shortcut can be bound to. The order of the variants is the order of priority: a
/// combination bound to two actions belongs to the earlier one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AppShortcut {
    NextTab,
    PreviousTab,
    CloseTab,
    ReopenTab,
    /// Go to the active pane's tab at this index, from 0 to 7.
    Tab(usize),
    LastTab,
}

const TAB_LABELS: [&str; TAB_SHORTCUTS] = [
    "Go to Tab 1",
    "Go to Tab 2",
    "Go to Tab 3",
    "Go to Tab 4",
    "Go to Tab 5",
    "Go to Tab 6",
    "Go to Tab 7",
    "Go to Tab 8",
];

const TAB_DESCRIPTIONS: [&str; TAB_SHORTCUTS] = [
    "Switch to tab 1 in the active pane.",
    "Switch to tab 2 in the active pane.",
    "Switch to tab 3 in the active pane.",
    "Switch to tab 4 in the active pane.",
    "Switch to tab 5 in the active pane.",
    "Switch to tab 6 in the active pane.",
    "Switch to tab 7 in the active pane.",
    "Switch to tab 8 in the active pane.",
];

impl AppShortcut {
    /// Every action, in priority order, which is also the order they are listed in.
    pub const ALL: [Self; 5 + TAB_SHORTCUTS] = [
        Self::NextTab,
        Self::PreviousTab,
        Self::CloseTab,
        Self::ReopenTab,
        Self::Tab(0),
        Self::Tab(1),
        Self::Tab(2),
        Self::Tab(3),
        Self::Tab(4),
        Self::Tab(5),
        Self::Tab(6),
        Self::Tab(7),
        Self::LastTab,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::NextTab => "Next Tab",
            Self::PreviousTab => "Previous Tab",
            Self::CloseTab => "Close Tab",
            Self::ReopenTab => "Reopen Closed Tab",
            Self::Tab(index) => TAB_LABELS.get(index).copied().unwrap_or("Go to Tab"),
            Self::LastTab => "Go to Last Tab",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::NextTab => "Switch to the next tab in the active pane.",
            Self::PreviousTab => "Switch to the previous tab in the active pane.",
            Self::CloseTab => {
                "Close the active tab. Does nothing on the call or channel you are in."
            }
            Self::ReopenTab => "Reopen the most recently closed tab.",
            Self::Tab(index) => TAB_DESCRIPTIONS.get(index).copied().unwrap_or_default(),
            Self::LastTab => "Switch to the last tab in the active pane.",
        }
    }

    /// The combination the settings bind to this action.
    pub fn combo(self, settings: &AppShortcutSettings) -> Option<&KeyCombo> {
        match self {
            Self::NextTab => settings.next_tab.as_ref(),
            Self::PreviousTab => settings.previous_tab.as_ref(),
            Self::CloseTab => settings.close_tab.as_ref(),
            Self::ReopenTab => settings.reopen_tab.as_ref(),
            Self::Tab(index) => settings.tabs.get(index)?.as_ref(),
            Self::LastTab => settings.last_tab.as_ref(),
        }
    }

    pub fn works_while_typing(self) -> bool {
        matches!(
            self,
            Self::NextTab | Self::PreviousTab | Self::CloseTab | Self::ReopenTab
        )
    }
}

/// What has the keyboard focus, as far as the shortcuts care.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Focus {
    #[default]
    Nothing,
    /// A one-line text input: a search box, a name, a password.
    TextLine,
    /// A multi-line editor: the composer, or a message being edited.
    TextEditor,
    /// A button, a switch or a slider.
    Control,
}

impl Focus {
    pub fn is_typing(self) -> bool {
        matches!(self, Self::TextLine | Self::TextEditor)
    }
}

/// The action `combo` triggers, if any. A key press that triggers one is consumed whether or not
/// the action finds anything to do. The first action holding the combination owns it, even when it
/// is one that does nothing while typing.
pub fn resolve_shortcut(
    settings: &AppShortcutSettings,
    combo: Option<&KeyCombo>,
    focus: Focus,
) -> Option<AppShortcut> {
    let combo = combo?;
    AppShortcut::ALL
        .into_iter()
        .find(|action| action.combo(settings) == Some(combo))
        .filter(|action| !focus.is_typing() || action.works_while_typing())
}

/// Each action whose combination an earlier one already owns, with that earlier one.
pub fn shortcut_conflicts(settings: &AppShortcutSettings) -> BTreeMap<AppShortcut, AppShortcut> {
    let mut owners: Vec<(&KeyCombo, AppShortcut)> = Vec::new();
    let mut conflicts = BTreeMap::new();
    for action in AppShortcut::ALL {
        let Some(combo) = action.combo(settings) else {
            continue;
        };
        match owners.iter().find(|(owned, _)| *owned == combo) {
            Some(&(_, owner)) => {
                conflicts.insert(action, owner);
            }
            None => owners.push((combo, action)),
        }
    }
    conflicts
}

impl Layout {
    /// What a shortcut does to the tabs. Closing never touches a group tab, so no key hangs up.
    /// `exists` says which closed tabs can still come back.
    pub fn run_shortcut(&mut self, action: AppShortcut, exists: impl Fn(&Content) -> bool) -> bool {
        let target = match action {
            AppShortcut::NextTab => self.cycle_target(1),
            AppShortcut::PreviousTab => self.cycle_target(-1),
            AppShortcut::Tab(index) => self.tab_at(index),
            AppShortcut::LastTab => self.last_tab(),
            AppShortcut::CloseTab => {
                return match self.active_tab().map(|tab| tab.id) {
                    Some(tab) => self.close(tab),
                    None => false,
                };
            }
            AppShortcut::ReopenTab => return self.reopen(exists),
        };
        target.is_some_and(|tab| self.activate(tab))
    }
}
