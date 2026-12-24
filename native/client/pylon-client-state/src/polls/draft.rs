//! A poll before it is sent: the server's limits, the fields of its dialog and what is wrong with
//! them. The server checks all of it again; checked here, a mistake keeps the dialog open.

use std::collections::BTreeMap;

use pylon_chat_api::{PollDraft, PollOption, ServerLimits};

const HOUR: u64 = 60 * 60 * 1000;
const DAY: u64 = 24 * HOUR;

pub const DEFAULT_DURATION_MS: u64 = 24 * HOUR;

pub const DUPLICATE_OPTION_TEXT: &str = "That option is already on the poll.";
pub const OPTION_LIMIT_TEXT: &str = "This poll has the most options it can take.";

/// What the server takes. A server with polls names every one of these.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PollLimits {
    pub question_chars: usize,
    pub answer_chars: usize,
    pub min_answers: usize,
    pub max_answers: usize,
    pub min_duration_ms: u64,
    pub max_duration_ms: u64,
}

impl PollLimits {
    /// `None`: the server has no polls. One limit missing or 0 counts as that too.
    pub fn of(limits: &ServerLimits) -> Option<Self> {
        let size = |limit: Option<usize>| limit.filter(|&n| n > 0);
        let time = |limit: Option<u64>| limit.filter(|&n| n > 0);
        Some(Self {
            question_chars: size(limits.poll_question_chars)?,
            answer_chars: size(limits.poll_answer_chars)?,
            min_answers: size(limits.poll_min_answers)?,
            max_answers: size(limits.poll_max_answers)?,
            min_duration_ms: time(limits.poll_min_duration_ms)?,
            max_duration_ms: time(limits.poll_max_duration_ms)?,
        })
    }

    /// The fewest rows and different options: a poll with one looks like none.
    fn fewest(&self) -> usize {
        self.min_answers.max(2)
    }
}

/// A duration the dialog offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DurationChoice {
    /// `24 h`
    pub label: String,
    /// `24 hours`, to be read out.
    pub full: String,
    pub ms: u64,
}

pub const DURATION_PRESETS: [(&str, &str, u64); 7] = [
    ("1 h", "1 hour", HOUR),
    ("4 h", "4 hours", 4 * HOUR),
    ("8 h", "8 hours", 8 * HOUR),
    ("24 h", "24 hours", 24 * HOUR),
    ("3 d", "3 days", 3 * DAY),
    ("7 d", "1 week", 7 * DAY),
    ("14 d", "2 weeks", 14 * DAY),
];

/// The presets the server takes, or its longest duration alone when it takes none of them.
pub fn duration_choices(limits: &PollLimits) -> Vec<DurationChoice> {
    let fits: Vec<_> = DURATION_PRESETS
        .iter()
        .filter(|(.., ms)| (limits.min_duration_ms..=limits.max_duration_ms).contains(ms))
        .map(|&(label, full, ms)| DurationChoice {
            label: label.to_owned(),
            full: full.to_owned(),
            ms,
        })
        .collect();
    if !fits.is_empty() {
        return fits;
    }
    let ms = limits.max_duration_ms;
    let label = if ms.is_multiple_of(HOUR) {
        format!("{} h", ms / HOUR)
    } else {
        format!("{} min", (ms + 30_000) / 60_000)
    };
    vec![DurationChoice {
        full: label.clone(),
        label,
        ms,
    }]
}

/// The offered duration nearest to this one.
fn nearest(choices: &[DurationChoice], ms: u64) -> u64 {
    let nearest = choices.iter().min_by_key(|choice| choice.ms.abs_diff(ms));
    nearest.map_or(ms, |choice| choice.ms)
}

/// A row of the options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormOption {
    /// Names the row however the ones above it come and go.
    pub key: u64,
    pub text: String,
    pub emoji: Option<String>,
}

/// A field of the dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PollField {
    Question,
    /// By the row's key.
    Option(u64),
}

/// What the dialog's fields hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PollForm {
    pub question: String,
    /// Empty rows too, which are not sent.
    pub options: Vec<FormOption>,
    pub duration_ms: u64,
    pub multi: bool,
    pub custom: bool,
    pub anonymous: bool,
    next_key: u64,
}

/// What is wrong with a form.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FormErrors {
    pub question: Option<String>,
    /// By the row's key.
    pub options: BTreeMap<u64, String>,
    /// Of the options together: too few different ones, or too many.
    pub list: Option<String>,
}

impl FormErrors {
    pub fn is_empty(&self) -> bool {
        self.question.is_none() && self.options.is_empty() && self.list.is_none()
    }
}

fn same_text(text: &str) -> String {
    text.trim().to_lowercase()
}

fn too_long(limits: &PollLimits) -> String {
    format!("Options can be at most {} characters.", limits.answer_chars)
}

impl PollForm {
    pub fn new(limits: &PollLimits) -> Self {
        let mut form = Self {
            question: String::new(),
            options: Vec::new(),
            duration_ms: nearest(&duration_choices(limits), DEFAULT_DURATION_MS),
            multi: false,
            custom: false,
            anonymous: false,
            next_key: 0,
        };
        for _ in 0..limits.min_answers.min(limits.max_answers).max(2) {
            form.push_row();
        }
        form
    }

    /// Adds an empty row and names it.
    pub(crate) fn push_row(&mut self) -> u64 {
        self.next_key += 1;
        self.options.push(FormOption {
            key: self.next_key,
            text: String::new(),
            emoji: None,
        });
        self.next_key
    }

    /// Makes the duration one of those offered: the server's limits may be others by now.
    pub(crate) fn fit_duration(&mut self, limits: &PollLimits) {
        self.duration_ms = nearest(&duration_choices(limits), self.duration_ms);
    }

    pub fn can_add_row(&self, limits: &PollLimits) -> bool {
        self.options.len() < limits.max_answers
    }

    pub fn can_remove_row(&self, limits: &PollLimits) -> bool {
        self.options.len() > limits.fewest()
    }

    /// The rows that are sent.
    pub fn filled(&self) -> impl Iterator<Item = &FormOption> {
        self.options.iter().filter(|o| !o.text.trim().is_empty())
    }

    /// Everything that is wrong. Lengths are code points without the white space around.
    pub fn errors(&self, limits: &PollLimits) -> FormErrors {
        let mut errors = FormErrors::default();
        let question = self.question.trim();
        if question.is_empty() {
            errors.question = Some("The poll needs a question.".to_owned());
        } else if question.chars().count() > limits.question_chars {
            errors.question = Some(format!(
                "The question can be at most {} characters.",
                limits.question_chars
            ));
        }

        let mut first = BTreeMap::new();
        for (index, option) in self.options.iter().enumerate() {
            let text = option.text.trim();
            if text.is_empty() {
                continue;
            }
            if text.chars().count() > limits.answer_chars {
                errors.options.insert(option.key, too_long(limits));
                continue;
            }
            let row = *first.entry(same_text(text)).or_insert(index);
            if row != index {
                let error = format!("Same as option {}.", row + 1);
                errors.options.insert(option.key, error);
            }
        }

        let min = limits.fewest();
        if first.len() < min {
            errors.list = Some(format!("The poll needs at least {min} different options."));
        } else if self.filled().count() > limits.max_answers {
            errors.list = Some(format!(
                "A poll can have at most {} options.",
                limits.max_answers
            ));
        }
        errors
    }

    /// What is sent: trimmed, without the empty rows.
    pub fn draft(&self) -> PollDraft {
        PollDraft {
            question: self.question.trim().to_owned(),
            options: self
                .filled()
                .map(|o| (o.text.trim().to_owned(), o.emoji.clone()))
                .collect(),
            duration_ms: self.duration_ms,
            multi: self.multi,
            // The server refuses the two together.
            custom: self.custom && !self.anonymous,
            anonymous: self.anonymous,
        }
    }
}

/// A question or an option as typed or pasted into a field of one line: line breaks are spaces.
pub fn single_line(text: &str) -> String {
    text.replace("\r\n", " ").replace('\n', " ")
}

/// What is wrong with adding `text` to these options. Blank text is no mistake: there is just
/// nothing to add.
pub fn new_option_error(text: &str, answers: &[PollOption], limits: &PollLimits) -> Option<String> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    if text.chars().count() > limits.answer_chars {
        return Some(too_long(limits));
    }
    let same = same_text(text);
    let held = answers.iter().any(|answer| same_text(&answer.text) == same);
    held.then(|| DUPLICATE_OPTION_TEXT.to_owned())
}

/// What the field says of an option the server refused with this code. `None`: a toast says it.
pub fn add_option_error_text(code: &str) -> Option<&'static str> {
    match code {
        "duplicate_poll_option" => Some(DUPLICATE_OPTION_TEXT),
        "poll_option_limit" => Some(OPTION_LIMIT_TEXT),
        _ => None,
    }
}
