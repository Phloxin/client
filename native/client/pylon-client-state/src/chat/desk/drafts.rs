//! Unsent composer text per account and channel, kept across restarts. A scope is one account on
//! one server, so two accounts on a host never see each other's text. Files are never kept.
//!
//! The store says when the next save is due and hands out what to write; the program writes it.
//! Reading is forgiving: what cannot be used is dropped by itself, and only bytes that cannot be
//! read at all are an error, which the reader answers with an empty [`DraftFile`].

use std::collections::BTreeMap;

use pylon_chat_api::{ClientId, MessageId};
use serde::de::{Deserializer, IgnoredAny};
use serde::{Deserialize, Serialize};

/// The most text one draft keeps, in UTF-16 units.
pub const MAX_DRAFT_CHARS: usize = 20_000;
/// The most drafts one account keeps.
pub const MAX_DRAFTS: usize = 50;
/// The most text all drafts of one account keep together, in UTF-16 units.
pub const MAX_SCOPE_CHARS: usize = 200_000;
/// The most accounts whose drafts are kept.
pub const MAX_SCOPES: usize = 8;
/// A draft older than this is dropped.
pub const DRAFT_MAX_AGE_MS: u64 = 30 * 24 * 60 * 60 * 1000;
/// Typing is written once it pauses this long, not on every keystroke.
pub const DRAFT_WRITE_DELAY_MS: u64 = 500;

/// One channel's unsent text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Draft {
    pub text: String,
    /// The message the text answers.
    #[serde(rename = "replyToId")]
    pub reply_to: Option<MessageId>,
    /// When it was last changed.
    #[serde(rename = "ts")]
    pub saved_at_ms: u64,
}

/// One account's drafts, by channel id.
pub type Drafts = BTreeMap<String, Draft>;

/// The drafts file: every account's drafts, by scope.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct DraftFile(pub BTreeMap<String, Drafts>);

/// The scope of one account on one server.
pub fn draft_scope(host: &str, client: &ClientId) -> String {
    format!("{client}@{host}")
}

/// A value, or whatever else was written in its place.
#[derive(Deserialize)]
#[serde(untagged)]
enum Lenient<T> {
    Read(T),
    Other(IgnoredAny),
}

impl<T> Lenient<T> {
    fn read(self) -> Option<T> {
        match self {
            Self::Read(value) => Some(value),
            Self::Other(_) => None,
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawReply {
    Id(MessageId),
    /// Text that names no message: there is nothing it could be an answer to.
    Unusable(#[allow(dead_code)] String),
}

#[derive(Deserialize)]
struct RawDraft {
    text: String,
    #[serde(default, rename = "replyToId")]
    reply_to: Option<RawReply>,
    ts: f64,
    /// Makes only an object read as a draft, never an array taken field by field.
    #[serde(flatten)]
    _others: BTreeMap<String, IgnoredAny>,
}

type RawScopes = BTreeMap<String, Lenient<BTreeMap<String, Lenient<RawDraft>>>>;

impl<'de> Deserialize<'de> for DraftFile {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let scopes = Lenient::<RawScopes>::deserialize(deserializer)?
            .read()
            .unwrap_or_default();
        Ok(Self(
            scopes
                .into_iter()
                .filter_map(|(scope, drafts)| {
                    let drafts: Drafts = drafts
                        .read()?
                        .into_iter()
                        .filter_map(|(channel, raw)| {
                            let raw = raw.read()?;
                            let draft = Draft {
                                text: raw.text,
                                reply_to: match raw.reply_to {
                                    Some(RawReply::Id(id)) => Some(id),
                                    _ => None,
                                },
                                // Saturates: a time before 1970 is 0 and ages out.
                                saved_at_ms: raw.ts as u64,
                            };
                            Some((channel, draft))
                        })
                        .collect();
                    (!drafts.is_empty()).then_some((scope, drafts))
                })
                .collect(),
        ))
    }
}

fn utf16_len(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

const EVERYONE: &str = "@everyone";

fn after_space_or_start(text: &str, at: usize) -> bool {
    text[..at]
        .chars()
        .next_back()
        .is_none_or(char::is_whitespace)
}

fn before_space_or_end(text: &str, at: usize) -> bool {
    text[at..].chars().next().is_none_or(char::is_whitespace)
}

/// The end of the composer's wire token starting at `at`: `<@digits>`, or `@everyone` standing
/// alone.
fn token_end(text: &str, at: usize) -> Option<usize> {
    let rest = &text[at..];
    if let Some(digits) = rest.strip_prefix("<@") {
        let count = digits.bytes().take_while(u8::is_ascii_digit).count();
        return (count > 0 && digits[count..].starts_with('>')).then_some(at + 2 + count + 1);
    }
    let end = at + EVERYONE.len();
    (rest.starts_with(EVERYONE) && after_space_or_start(text, at) && before_space_or_end(text, end))
        .then_some(end)
}

/// Text held to the length limit. The cut moves back so the kept text never ends in half a
/// character or part of a mention token, and never ends in an `@everyone` that only stands alone
/// because the text after it was cut: a restored draft shows no broken character or token and
/// pings no one new.
fn cut_text(text: &str) -> &str {
    let mut units = 0;
    let Some(mut end) = text.char_indices().find_map(|(at, c)| {
        units += c.len_utf16();
        (units > MAX_DRAFT_CHARS).then_some(at)
    }) else {
        return text;
    };
    let straddling = text[..end]
        .char_indices()
        .filter(|&(_, c)| c == '<' || c == '@')
        .find(|&(at, _)| token_end(text, at).is_some_and(|token| token > end));
    if let Some((at, _)) = straddling {
        end = at;
    }
    let kept = &text[..end];
    if kept.ends_with(EVERYONE)
        && after_space_or_start(text, end - EVERYONE.len())
        && !before_space_or_end(text, end)
    {
        end -= EVERYONE.len();
    }
    &text[..end]
}

/// One account's drafts within the count and total length limits: the newest are kept, so the
/// oldest go first.
pub fn bound_drafts(drafts: &Drafts) -> Drafts {
    let mut newest_first: Vec<_> = drafts.iter().collect();
    newest_first.sort_by_key(|(_, draft)| std::cmp::Reverse(draft.saved_at_ms));
    let mut chars = 0;
    newest_first
        .into_iter()
        .take(MAX_DRAFTS)
        .take_while(|(_, draft)| {
            chars += utf16_len(&draft.text);
            chars <= MAX_SCOPE_CHARS
        })
        .map(|(channel, draft)| (channel.clone(), draft.clone()))
        .collect()
}

/// The drafts with one channel's text and reply target set. A draft with nothing in it is removed
/// rather than kept empty.
pub fn put_draft(
    drafts: &Drafts,
    channel: &str,
    text: &str,
    reply_to: Option<MessageId>,
    now_ms: u64,
) -> Drafts {
    let mut next = drafts.clone();
    let text = cut_text(text);
    if text.trim().is_empty() && reply_to.is_none() {
        next.remove(channel);
    } else {
        next.insert(
            channel.to_owned(),
            Draft {
                text: text.to_owned(),
                reply_to,
                saved_at_ms: now_ms,
            },
        );
    }
    bound_drafts(&next)
}

/// The drafts without one channel's.
pub fn remove_draft(drafts: &Drafts, channel: &str) -> Drafts {
    let mut next = drafts.clone();
    next.remove(channel);
    next
}

/// All accounts within the account limit: the one whose newest draft is oldest goes.
pub fn bound_scopes(all: &BTreeMap<String, Drafts>) -> BTreeMap<String, Drafts> {
    let mut scopes: Vec<_> = all
        .iter()
        .filter_map(|(scope, drafts)| {
            let newest = drafts.values().map(|draft| draft.saved_at_ms).max()?;
            Some((newest, scope, drafts))
        })
        .collect();
    scopes.sort_by_key(|(newest, ..)| std::cmp::Reverse(*newest));
    scopes
        .into_iter()
        .take(MAX_SCOPES)
        .map(|(_, scope, drafts)| (scope.clone(), drafts.clone()))
        .collect()
}

/// Brings stored drafts up to date: a time ahead of the clock (a clock set back, or an edited
/// file) counts as now, so the draft still ages out and does not sort as newest for ever; what is
/// too old goes; text past the limit is cut.
fn refresh(drafts: &mut Drafts, now_ms: u64) {
    drafts.retain(|_, draft| {
        draft.saved_at_ms = draft.saved_at_ms.min(now_ms);
        now_ms - draft.saved_at_ms <= DRAFT_MAX_AGE_MS
    });
    for draft in drafts.values_mut() {
        let kept = cut_text(&draft.text).len();
        draft.text.truncate(kept);
    }
}

/// The file as it is taken in: what is too old is gone, a time ahead of the clock counts as now,
/// text past the limit is cut, and an account with nothing left is left out.
pub fn load_drafts(file: DraftFile, now_ms: u64) -> DraftFile {
    let mut all = file.0;
    for drafts in all.values_mut() {
        refresh(drafts, now_ms);
    }
    all.retain(|_, drafts| !drafts.is_empty());
    DraftFile(all)
}

/// The drafts of the current account in memory, to be written after a pause in typing, at once
/// when a draft is cleared, and on [`Self::flush`]. With no scope they live in memory only and
/// start empty.
#[derive(Debug, Clone, Default)]
pub struct DraftStore {
    all: BTreeMap<String, Drafts>,
    scope: Option<String>,
    unscoped: Drafts,
    save_at_ms: Option<u64>,
}

impl DraftStore {
    /// A store over what the file held, with no scope yet.
    pub fn load(file: DraftFile, now_ms: u64) -> Self {
        Self {
            all: load_drafts(file, now_ms).0,
            ..Self::default()
        }
    }

    pub fn scope(&self) -> Option<&str> {
        self.scope.as_deref()
    }

    /// Goes to another account, or to none. Returns what is to be written at once: a save that
    /// was still waiting goes out when its account is left.
    pub fn set_scope(&mut self, scope: Option<String>, now_ms: u64) -> Option<DraftFile> {
        if scope == self.scope {
            return None;
        }
        let pending = self.flush(now_ms);
        self.scope = scope;
        self.unscoped.clear();
        if let Some(drafts) = self.scope.as_ref().and_then(|s| self.all.get_mut(s)) {
            refresh(drafts, now_ms);
        }
        pending
    }

    fn current(&self) -> Option<&Drafts> {
        match &self.scope {
            Some(scope) => self.all.get(scope),
            None => Some(&self.unscoped),
        }
    }

    pub fn get(&self, channel: &str) -> Option<&Draft> {
        self.current()?.get(channel)
    }

    fn change(&mut self, now_ms: u64, delay_ms: u64, change: impl FnOnce(&Drafts) -> Drafts) {
        match &self.scope {
            Some(scope) => {
                let drafts = self.all.entry(scope.clone()).or_default();
                *drafts = change(drafts);
                // A save that is due already is not put off by what is typed after it.
                if self.save_at_ms.is_none_or(|at| at > now_ms) {
                    self.save_at_ms = Some(now_ms.saturating_add(delay_ms));
                }
            }
            None => self.unscoped = change(&self.unscoped),
        }
    }

    pub fn set_text(&mut self, channel: &str, text: &str, now_ms: u64) {
        let reply_to = self.get(channel).and_then(|d| d.reply_to.clone());
        self.change(now_ms, DRAFT_WRITE_DELAY_MS, |drafts| {
            put_draft(drafts, channel, text, reply_to, now_ms)
        });
    }

    pub fn set_reply(&mut self, channel: &str, reply_to: Option<MessageId>, now_ms: u64) {
        let text = self
            .get(channel)
            .map(|d| d.text.clone())
            .unwrap_or_default();
        self.change(now_ms, DRAFT_WRITE_DELAY_MS, |drafts| {
            put_draft(drafts, channel, &text, reply_to, now_ms)
        });
    }

    /// Forgets a channel's draft, to be written at once.
    pub fn clear(&mut self, channel: &str, now_ms: u64) {
        self.change(now_ms, 0, |drafts| remove_draft(drafts, channel));
    }

    /// When [`Self::take_due`] next has something to write.
    pub fn next_save_ms(&self) -> Option<u64> {
        self.save_at_ms
    }

    /// What is to be written, when its time has come.
    pub fn take_due(&mut self, now_ms: u64) -> Option<DraftFile> {
        if self.save_at_ms.is_some_and(|at| at <= now_ms) {
            self.flush(now_ms)
        } else {
            None
        }
    }

    /// What is to be written now, if anything waits: for a window being hidden or closed. When
    /// the write fails there is nothing to do: the drafts stay in memory.
    pub fn flush(&mut self, now_ms: u64) -> Option<DraftFile> {
        self.save_at_ms.take()?;
        let mut all = self.all.clone();
        for (scope, drafts) in &mut all {
            if Some(scope) != self.scope.as_ref() {
                refresh(drafts, now_ms);
            }
        }
        all.retain(|_, drafts| !drafts.is_empty());
        let file = bound_scopes(&all);
        // An account the limit pushed out is gone from memory too, except the one being typed in.
        self.all
            .retain(|scope, _| file.contains_key(scope) || Some(scope) == self.scope.as_ref());
        Some(DraftFile(file))
    }
}
