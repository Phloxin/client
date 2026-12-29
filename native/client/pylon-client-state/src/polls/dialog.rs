//! The dialog that makes a poll, and the poll that waits in a composer for its message.

use std::collections::BTreeSet;
use std::time::Instant;

use pylon_chat_api::ChannelId;

use super::draft::{
    DurationChoice, FormErrors, FormOption, PollField, PollForm, PollLimits, duration_choices,
    single_line,
};
use super::text::{POLL_BLOCKED, POLL_FORBIDDEN, waiting_poll_summary};
use super::time::{closes_around_text, duration_words};
use super::{EmojiFor, PollAccess};
use crate::action::OpenMenu;
use crate::chat::rows::HourFormat;
use crate::{Changed, ClientModel};

/// The dialog while it is open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PollDialog {
    pub channel: ChannelId,
    /// "Edit poll" and "Save", for the poll that waits; else "Create a poll" and "Add poll".
    pub editing: bool,
    pub form: PollForm,
    pub limits: PollLimits,
    /// Offered, the form's one among them.
    pub durations: Vec<DurationChoice>,
    /// The field that is to have the keyboard, and a number that moves with every wish for it.
    pub focus: (u64, PollField),
    /// The fields that were left: their mistakes show.
    left: BTreeSet<PollField>,
    /// A save was tried: every mistake shows.
    tried: bool,
    opened_at_ms: u64,
}

/// A change of the dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PollEdit {
    Question(String),
    Option {
        key: u64,
        text: String,
    },
    AddRow,
    RemoveRow(u64),
    Duration(u64),
    Multi(bool),
    /// Nothing while `anonymous` is on.
    Custom(bool),
    /// Nothing while `custom` is on.
    Anonymous(bool),
    /// A field lost the keyboard.
    Left(PollField),
    /// Enter in a field: on to the next, to a new row after the last filled one, else a save.
    Enter(PollField),
}

/// A poll that waits in a composer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitingPoll {
    pub form: PollForm,
    /// The number that stops it, while it is on its way.
    pub sending: Option<u64>,
    pub(super) id: u64,
}

impl WaitingPoll {
    pub fn is_sending(&self) -> bool {
        self.sending.is_some()
    }
}

impl PollDialog {
    fn errors(&self) -> FormErrors {
        self.form.errors(&self.limits)
    }

    /// The mistakes to show: of the fields that were left, or all once a save was tried. The
    /// list's own waits until enough rows were left to judge it.
    pub fn shown_errors(&self) -> FormErrors {
        let mut errors = self.errors();
        if self.tried {
            return errors;
        }
        if !self.left.contains(&PollField::Question) {
            errors.question = None;
        }
        let left = |key: &u64| self.left.contains(&PollField::Option(*key));
        errors.options.retain(|key, _| left(key));
        let rows = self.form.options.iter().filter(|o| left(&o.key)).count();
        if rows < self.limits.min_answers.max(2) {
            errors.list = None;
        }
        errors
    }

    fn focus(&mut self, field: PollField) {
        self.focus = (self.focus.0 + 1, field);
    }

    fn row(&self, key: u64) -> Option<usize> {
        self.form.options.iter().position(|o| o.key == key)
    }

    fn add_row(&mut self) {
        if self.form.can_add_row(&self.limits) {
            let key = self.form.push_row();
            self.focus(PollField::Option(key));
        }
    }

    /// `true`: Enter saves.
    fn edit(&mut self, edit: PollEdit) -> bool {
        let form = &mut self.form;
        match edit {
            PollEdit::Question(text) => form.question = single_line(&text),
            PollEdit::Option { key, text } => {
                if let Some(option) = form.options.iter_mut().find(|o| o.key == key) {
                    option.text = single_line(&text);
                }
            }
            PollEdit::AddRow => self.add_row(),
            PollEdit::RemoveRow(key) => {
                if let Some(at) = self.row(key).filter(|_| {
                    // The dialog offers no fewer rows than a poll needs.
                    self.form.can_remove_row(&self.limits)
                }) {
                    self.form.options.remove(at);
                    self.left.remove(&PollField::Option(key));
                    let options = &self.form.options;
                    if let Some(beside) = options.get(at).or(options.last()) {
                        self.focus(PollField::Option(beside.key));
                    }
                }
            }
            PollEdit::Duration(ms) => {
                if self.durations.iter().any(|choice| choice.ms == ms) {
                    form.duration_ms = ms;
                }
            }
            PollEdit::Multi(on) => form.multi = on,
            PollEdit::Custom(on) => form.custom = on && !form.anonymous,
            PollEdit::Anonymous(on) => form.anonymous = on && !form.custom,
            PollEdit::Left(field) => drop(self.left.insert(field)),
            PollEdit::Enter(PollField::Question) => {
                if let Some(first) = form.options.first().map(|o| o.key) {
                    self.focus(PollField::Option(first));
                }
            }
            PollEdit::Enter(PollField::Option(key)) => {
                let Some(at) = self.row(key) else {
                    return false;
                };
                let filled = |option: &FormOption| !option.text.trim().is_empty();
                if let Some(next) = self.form.options.get(at + 1).map(|o| o.key) {
                    self.focus(PollField::Option(next));
                } else if filled(&self.form.options[at]) && self.form.can_add_row(&self.limits) {
                    self.add_row();
                } else {
                    return true;
                }
            }
        }
        false
    }

    /// `false`: there are mistakes, which show now, and the first gets the keyboard.
    fn check(&mut self) -> bool {
        let errors = self.errors();
        if errors.is_empty() {
            return true;
        }
        self.tried = true;
        if errors.question.is_some() {
            self.focus(PollField::Question);
        } else {
            let options = &self.form.options;
            let wrong = options.iter().find(|o| errors.options.contains_key(&o.key));
            let empty = || options.iter().find(|o| o.text.trim().is_empty());
            if let Some(key) = wrong.or_else(empty).map(|o| o.key) {
                self.focus(PollField::Option(key));
            }
        }
        false
    }
}

impl ClientModel {
    /// Whether polls can be made in a chat.
    pub fn poll_access(&self, channel: &ChannelId) -> PollAccess {
        if self.poll_limits().is_none() || !self.can_write_in(channel) {
            PollAccess::Unsupported
        } else if !self.may_make_polls(channel) {
            PollAccess::Forbidden
        } else {
            PollAccess::Allowed
        }
    }

    /// Why the "+" menu's "Poll" does nothing now. "Edit poll" stays offered without the right.
    pub fn poll_blocked(&self, channel: &ChannelId) -> Option<&'static str> {
        if !self.chat.pending_files(channel).is_empty() {
            Some(POLL_BLOCKED)
        } else if self.poll_access(channel) == PollAccess::Forbidden
            && self.polls.waiting(channel).is_none()
        {
            Some(POLL_FORBIDDEN)
        } else {
            None
        }
    }

    /// "4 options · closes 24 h after you send it", or "Sending…".
    pub fn waiting_poll_line(&self, channel: &ChannelId) -> Option<String> {
        let waiting = self.polls.waiting(channel)?;
        if waiting.is_sending() {
            return Some("Sending…".to_owned());
        }
        let ms = waiting.form.duration_ms;
        let choices = self.poll_limits().map(|limits| duration_choices(&limits));
        let offered = choices.unwrap_or_default().into_iter();
        let label = offered.filter(|c| c.ms == ms).map(|c| c.label).next();
        let label = label.unwrap_or_else(|| duration_words(ms));
        Some(waiting_poll_summary(waiting.form.filled().count(), &label))
    }

    /// The dialog's "Voting closes 24 hours after you send it, around 9:41 AM tomorrow."
    pub fn poll_closes_text(&self) -> Option<String> {
        let dialog = self.polls.dialog.as_ref()?;
        let zone = &self.host.zone;
        let hours = if self.uses_12_hours() {
            HourFormat::H12
        } else {
            HourFormat::H24
        };
        let ms = dialog.form.duration_ms;
        Some(closes_around_text(ms, dialog.opened_at_ms, zone, hours))
    }

    pub(super) fn open_poll_dialog(&mut self, channel: ChannelId, now: Instant) {
        let waiting = self.polls.waiting(&channel);
        let sending = waiting.is_some_and(|poll| poll.is_sending());
        let limits = self.poll_limits().filter(|_| {
            self.poll_access(&channel) != PollAccess::Unsupported
                && self.poll_blocked(&channel).is_none()
                && !sending
        });
        let Some(limits) = limits else {
            return;
        };
        let editing = waiting.is_some();
        let mut form = waiting.map_or_else(|| PollForm::new(&limits), |poll| poll.form.clone());
        form.fit_duration(&limits);
        if self.ui.open_menu == Some(OpenMenu::Attach(channel.clone())) {
            self.ui.open_menu = None;
        }
        self.polls.dialog = Some(PollDialog {
            channel,
            editing,
            form,
            limits,
            durations: duration_choices(&limits),
            focus: (0, PollField::Question),
            left: BTreeSet::new(),
            tried: false,
            opened_at_ms: self.unix_now(now),
        });
        self.chat.mark(Changed::OVERLAY);
    }

    pub(super) fn edit_poll(&mut self, edit: PollEdit) {
        let Some(dialog) = &mut self.polls.dialog else {
            return;
        };
        let before = dialog.clone();
        let saves = dialog.edit(edit);
        if *dialog != before {
            self.chat.mark(Changed::OVERLAY);
        }
        if saves {
            self.save_poll();
        }
    }

    pub(super) fn save_poll(&mut self) {
        let Some(dialog) = &mut self.polls.dialog else {
            return;
        };
        if !dialog.check() {
            return self.chat.mark(Changed::OVERLAY);
        }
        let (channel, form) = (dialog.channel.clone(), dialog.form.clone());
        self.polls.last_waiting += 1;
        let waiting = WaitingPoll {
            form,
            sending: None,
            id: self.polls.last_waiting,
        };
        self.polls.waiting.insert(channel, waiting);
        self.chat.mark(Changed::COMPOSER);
        self.close_poll_dialog();
    }

    pub(crate) fn close_poll_dialog(&mut self) {
        if self.polls.dialog.take().is_none() {
            return;
        }
        if self.ui.open_menu == Some(OpenMenu::PlusPollEmoji) {
            self.ui.open_menu = None;
        }
        self.chat.mark(Changed::OVERLAY);
    }

    pub(super) fn choose_poll_emoji(&mut self, emoji: Option<String>) {
        let polls = &mut self.polls;
        match polls.picking.take() {
            Some(EmojiFor::Row(key)) => {
                let Some(dialog) = &mut polls.dialog else {
                    return;
                };
                if let Some(option) = dialog.form.options.iter_mut().find(|o| o.key == key) {
                    option.emoji = emoji;
                }
            }
            Some(EmojiFor::Added) => {
                if let Some(add) = polls.add_option.as_mut().filter(|add| !add.sending) {
                    add.emoji = emoji;
                    self.chat.mark(Changed::CHAT_FEED);
                }
            }
            None => return,
        }
        if self.ui.open_menu == Some(OpenMenu::PlusPollEmoji) {
            self.ui.open_menu = None;
        }
        self.chat.mark(Changed::OVERLAY);
    }
}
