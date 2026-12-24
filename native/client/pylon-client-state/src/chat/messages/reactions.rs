//! A message's reaction chips: one person's toggle, and who is behind each count.

use std::collections::{BTreeSet, VecDeque};

use pylon_chat_api::{ClientId, Reaction};

/// The core asks for the names of nine who reacted: fewer are everybody.
const NAMES_ASKED: usize = 9;

/// Our own toggles of one reaction that are not answered yet.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Toggles {
    /// Whether the server has our reaction, as last heard.
    confirmed: bool,
    /// What was asked for, the oldest first; `true` adds it. The core sends them one at a time.
    out: VecDeque<bool>,
}

impl Toggles {
    pub fn new(confirmed: bool) -> Self {
        Self {
            confirmed,
            out: VecDeque::new(),
        }
    }

    pub fn asked(&mut self, add: bool) {
        self.out.push_back(add);
    }

    /// The server told that our reaction was added or removed. Gives what is to be shown, unless
    /// another toggle is still out, which shows already.
    pub fn told(&mut self, added: bool) -> Option<bool> {
        self.confirmed = added;
        self.answered(added);
        self.settled()
    }

    /// A toggle came to nothing. Those before it were answered first, so they went through.
    pub fn failed(&mut self, added: bool) -> Option<bool> {
        let before = self.answered(added);
        self.confirmed = before.unwrap_or(self.confirmed);
        self.settled()
    }

    /// Takes the oldest toggle of this kind off with those before it. Gives the one just before.
    fn answered(&mut self, added: bool) -> Option<bool> {
        let at = self.out.iter().position(|add| *add == added)?;
        self.out.drain(..=at).nth_back(1)
    }

    fn settled(&self) -> Option<bool> {
        self.out.is_empty().then_some(self.confirmed)
    }
}

/// How many names a chip's hover text gives.
pub const MAX_REACTION_NAMES: usize = 8;

/// Applies one person's reaction. Our own go by the chip's `me`, so the event echoing a toggle
/// already shown changes nothing. `true`: something changed.
pub fn apply_reaction(
    reactions: &mut Vec<Reaction>,
    emoji: &str,
    client: &ClientId,
    added: bool,
    me: Option<&ClientId>,
) -> bool {
    let own = me == Some(client);
    let Some(at) = reactions.iter().position(|r| r.emoji == emoji) else {
        if !added {
            return false;
        }
        // A new chip's one reactor is the whole list, so it never needs fetching.
        reactions.push(Reaction {
            emoji: emoji.to_owned(),
            count: 1,
            me: own,
            reactors: vec![client.clone()],
            reactors_loaded: true,
        });
        return true;
    };
    let chip = &mut reactions[at];
    let already = if own {
        chip.me == added
    } else {
        added && chip.reactors.contains(client)
    };
    if already {
        return false;
    }
    chip.reactors.retain(|r| r != client);
    if added {
        chip.reactors.push(client.clone());
        chip.count = chip.count.saturating_add(1);
        chip.me |= own;
    } else {
        chip.count = chip.count.saturating_sub(1);
        chip.me &= !own;
    }
    if chip.count == 0 {
        reactions.remove(at);
    }
    true
}

/// Whether hovering a chip has to ask who reacted: not once asked, and not while those known by
/// name, ourselves counted through `me`, already make up the count.
pub fn needs_reactors(chip: &Reaction, me: Option<&ClientId>) -> bool {
    if chip.reactors_loaded {
        return false;
    }
    let others = chip.reactors.iter().filter(|r| me != Some(*r)).count();
    others + usize::from(chip.me) < chip.count as usize
}

/// Adds the reactors the server named to those already known.
pub(super) fn merge_reactors(chip: &mut Reaction, fetched: &[ClientId]) {
    let known: BTreeSet<ClientId> = chip.reactors.iter().cloned().collect();
    chip.reactors
        .extend(fetched.iter().filter(|r| !known.contains(r)).cloned());
    chip.reactors_loaded = true;
}

/// Puts a chip right after the names of those behind it, as far as they are everybody. `expected`
/// is what it counted when they were asked for: where it counts otherwise by now nothing is done.
/// `true`: something changed.
pub(super) fn recount(
    reactions: &mut Vec<Reaction>,
    emoji: &str,
    expected: u32,
    fetched: &[ClientId],
    me: Option<&ClientId>,
) -> bool {
    let at = reactions.iter().position(|r| r.emoji == emoji);
    let counted = at.map_or(0, |at| reactions[at].count);
    if counted != expected || fetched.len() >= NAMES_ASKED {
        return false;
    }
    let is = Reaction {
        emoji: emoji.to_owned(),
        count: fetched.len() as u32,
        me: me.is_some_and(|me| fetched.contains(me)),
        reactors: fetched.to_vec(),
        reactors_loaded: true,
    };
    match at {
        Some(at) if fetched.is_empty() => drop(reactions.remove(at)),
        Some(at) => reactions[at] = is,
        None if fetched.is_empty() => return false,
        None => reactions.push(is),
    }
    true
}

/// Carries the known reactors onto the chips of a newer copy of the message. A chip whose count
/// differs has changed unseen, so what was known of it is dropped and the next hover asks again.
pub(super) fn keep_reactors(held: &[Reaction], new: &mut [Reaction]) {
    for chip in new {
        let Some(old) = held.iter().find(|r| r.emoji == chip.emoji) else {
            continue;
        };
        if old.count == chip.count {
            chip.reactors.clone_from(&old.reactors);
            chip.reactors_loaded = old.reactors_loaded;
        }
    }
}

/// A chip's hover text: who reacted, with anyone who cannot be named folded into "others".
pub fn reaction_title(
    chip: &Reaction,
    me: Option<&ClientId>,
    name_of: impl Fn(&ClientId) -> Option<String>,
) -> String {
    let mut names: Vec<String> = chip
        .reactors
        .iter()
        .filter(|r| me != Some(*r))
        .filter_map(name_of)
        .collect();
    if chip.me {
        names.insert(0, "You".to_owned());
    }
    names.truncate(MAX_REACTION_NAMES);
    let count = chip.count as usize;
    let plural = |n: usize| if n == 1 { "" } else { "s" };
    if names.is_empty() {
        return format!("{count} reaction{}", plural(count));
    }
    if count > names.len() {
        let others = count - names.len();
        names.push(format!("{others} other{}", plural(others)));
    }
    let list = match names.as_slice() {
        [one] => one.clone(),
        [one, two] => format!("{one} and {two}"),
        [first @ .., last] => format!("{}, and {last}", first.join(", ")),
        [] => String::new(),
    };
    format!("{list} reacted with {}", chip.emoji)
}
