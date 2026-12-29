//! A long random walk: a stand-in server answers page requests later, in any order and sometimes
//! with a failure, while messages come, change and go, the chat is left and opened again, and the
//! day, the zone and the settings change. The seed is fixed, so a failure repeats.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use jiff::tz::TimeZone;
use pylon_chat_api::{ChatCommand, ChatEvent, Message, MessageId, MessageKind};

use super::support::*;
use crate::chat::messages::{ChatMessages, ChatOutput, JumpMode, PAGE_SIZE};
use crate::chat::rows::{
    ChannelHead, ChatRows, EdgeState, HourFormat, Row, RowContent, RowContext, RowId, RowsChange,
    build_rows,
};

const STEPS: usize = 10_000;
const DAY: u64 = 86_400_000;

/// xorshift64.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }

    fn one_in(&mut self, n: u64) -> bool {
        self.below(n) == 0
    }
}

#[derive(Default, Debug)]
struct Seen {
    resets: usize,
    empty: usize,
    splices: usize,
    changed: usize,
    trims: usize,
    failed_edges: usize,
    new_came: usize,
    new_moved: usize,
    new_went: usize,
    reworded: usize,
}

/// One view of the chat: the list it has, kept only by applying what it is told.
struct Panel {
    id: u64,
    list: Vec<Row>,
    swaps: Option<u64>,
}

struct Walk {
    rng: Rng,
    chat: ChatMessages,
    rows: ChatRows,
    history: BTreeMap<u64, Message>,
    next_id: u64,
    clock_ms: u64,
    out: Vec<ChatEvent>,
    zone: TimeZone,
    hours: HourFormat,
    compact: bool,
    name: &'static str,
    panels: [Panel; 2],
    seen: Seen,
}

impl Walk {
    fn new(seed: u64) -> Self {
        let mut walk = Self {
            rng: Rng(seed),
            chat: ChatMessages::new(),
            rows: ChatRows::new(),
            history: BTreeMap::new(),
            // Low enough that ids pass from two digits to three and four.
            next_id: 90,
            clock_ms: ms("2026-10-20T00:00:00Z"),
            out: Vec::new(),
            zone: TimeZone::UTC,
            hours: HourFormat::H12,
            compact: false,
            name: "general",
            panels: [1, 2].map(|id| Panel {
                id,
                list: Vec::new(),
                swaps: None,
            }),
            seen: Seen::default(),
        };
        for _ in 0..700 {
            walk.write();
        }
        walk.send(ChatEvent::SessionOpened { me: client(ME) });
        let out = walk.chat.set_known_channels(BTreeSet::from([chan()]));
        walk.take(out);
        walk.ready(false);
        walk
    }

    fn ready(&mut self, was_resync: bool) {
        let read = match was_resync {
            true => self.chat.cursors().read_state(&chan()).cloned(),
            false => Some(id(self.next_id - 20)),
        };
        self.send(ChatEvent::ReadyChat {
            was_resync,
            read_states: BTreeMap::from([(chan(), read)]),
            channel_last_message: BTreeMap::from([(chan(), self.newest())]),
            extras: BTreeMap::new(),
            rooms: Vec::new(),
            server_clock_offset_ms: None,
        });
    }

    fn newest(&self) -> Option<MessageId> {
        self.history.keys().next_back().map(|n| id(*n))
    }

    /// The server takes a message of any kind.
    fn write(&mut self) -> Message {
        self.next_id += 1;
        self.clock_ms += match self.rng.below(20) {
            0 => self.rng.below(DAY / 3),
            1..=4 => self.rng.below(900_000),
            _ => self.rng.below(20_000),
        };
        let mut message = msg(self.next_id, self.clock_ms);
        message.author_id = client(1 + self.rng.below(3));
        message.kind = match self.rng.below(20) {
            0 => MessageKind::CallStarted,
            1 => MessageKind::CallEnded,
            2 => MessageKind::Poke,
            3 => MessageKind::Interactable,
            4 => MessageKind::Activity,
            5 => MessageKind::Unknown,
            _ => MessageKind::Default,
        };
        if message.kind == MessageKind::Interactable {
            message.label = Some(format!("question {}", self.next_id));
        }
        message.mention_everyone = self.rng.one_in(30);
        if self.rng.one_in(8)
            && let Some(answered) = self.recent()
        {
            let original = &self.history[&answered];
            message.reply = Some(pylon_chat_api::ReplyPreview {
                kind: original.kind,
                ..quote(answered, &original.content)
            });
        }
        self.history.insert(self.next_id, message.clone());
        message
    }

    /// One of the newest messages, which are the ones likely to be held.
    fn recent(&mut self) -> Option<u64> {
        let back = self.rng.below(self.history.len().clamp(1, 60) as u64);
        self.history.keys().nth_back(back as usize).copied()
    }

    fn page(&self, ids: Vec<u64>) -> (Vec<Message>, bool) {
        let end = ids.len() < PAGE_SIZE;
        (ids.iter().map(|n| self.history[n].clone()).collect(), end)
    }

    fn before(&self, n: u64, most: usize) -> Vec<u64> {
        let older = self.history.range(..n).rev().take(most);
        older.map(|(n, _)| *n).collect()
    }

    fn after(&self, n: u64, most: usize) -> Vec<u64> {
        let newer = self.history.range(n + 1..).take(most);
        newer.map(|(n, _)| *n).collect()
    }

    /// The server reads its answers to the page requests now.
    fn take(&mut self, out: ChatOutput) {
        for command in out.commands {
            let fails = self.rng.one_in(6);
            let result = |page| if fails { Err(no_answer()) } else { Ok(page) };
            let event = match command {
                ChatCommand::LoadLatest { req_id, channel } => ChatEvent::LatestPage {
                    req_id,
                    channel,
                    result: result(self.page(self.before(u64::MAX, PAGE_SIZE))),
                },
                ChatCommand::LoadOlder {
                    req_id,
                    channel,
                    before,
                } => ChatEvent::OlderPage {
                    req_id,
                    channel,
                    result: result(self.page(self.before(number(&before), PAGE_SIZE))),
                    before,
                },
                ChatCommand::LoadNewer {
                    req_id,
                    channel,
                    after,
                } => ChatEvent::NewerPage {
                    req_id,
                    channel,
                    result: result(self.page(self.after(number(&after), PAGE_SIZE))),
                    after,
                },
                ChatCommand::LoadAround {
                    req_id,
                    channel,
                    around,
                } => {
                    let n = number(&around);
                    let mut ids = self.before(n + 1, PAGE_SIZE / 2);
                    let newer = self.after(n, PAGE_SIZE / 2);
                    let ends = (ids.len() < PAGE_SIZE / 2, newer.len() < PAGE_SIZE / 2);
                    ids.extend(newer);
                    ChatEvent::AroundPage {
                        req_id,
                        channel,
                        around,
                        result: result(self.page(ids)).map(|(page, _)| (page, ends.0, ends.1)),
                    }
                }
                _ => continue,
            };
            self.out.push(event);
        }
    }

    fn send(&mut self, event: ChatEvent) {
        let out = self.chat.handle(EPOCH, event);
        self.take(out);
    }

    fn step(&mut self) {
        let channel = chan();
        let out = match self.rng.below(100) {
            0..=27 => {
                let before = self.chat.window(&channel).oldest_id().cloned();
                let message = self.write();
                self.send(ChatEvent::MessageCreated(message));
                if self.chat.window(&channel).oldest_id() != before.as_ref() && before.is_some() {
                    self.seen.trims += 1;
                }
                return;
            }
            28..=31 => {
                let Some(n) = self.recent() else { return };
                self.history.remove(&n);
                let last_message_id = self.newest();
                return self.send(ChatEvent::MessageDeleted {
                    channel,
                    message_id: id(n),
                    last_message_id,
                });
            }
            32..=37 => {
                let Some(n) = self.recent() else { return };
                let words = ["", "👍", "other words", "<@1> look"];
                let content = words[self.rng.below(4) as usize].to_owned();
                let message = self.history.get_mut(&n).expect("a message");
                message.content = content;
                message.edited_timestamp_ms = Some(self.clock_ms);
                let message = message.clone();
                return self.send(ChatEvent::MessageUpdated { channel, message });
            }
            38..=41 => {
                let Some(n) = self.recent() else { return };
                self.chat.toggle_reaction(&channel, &id(n), "👍")
            }
            42..=62 => {
                if self.out.is_empty() {
                    return;
                }
                let at = self.rng.below(self.out.len() as u64) as usize;
                let event = self.out.swap_remove(at);
                return self.send(event);
            }
            63..=72 => self.chat.load_older(&channel),
            73..=76 => self.chat.load_newer(&channel),
            77 => {
                if !self.rng.one_in(3) {
                    return;
                }
                let target = 90 + self.rng.below(self.next_id - 89);
                self.chat.jump_to(&channel, &id(target), JumpMode::Unread)
            }
            78 => self.chat.jump_to_present(&channel),
            79 | 80 => match self.chat.window(&channel).error() {
                Some(edge) => self.chat.retry(&channel, edge),
                None => return,
            },
            81 => {
                let shown = !self.rng.one_in(3);
                let chats = shown.then(chan).into_iter().collect();
                self.chat.set_chats(chats, Some(&channel))
            }
            82..=84 => {
                let focused = self.rng.one_in(2);
                self.chat.set_focused(focused)
            }
            85..=87 => {
                let at_bottom = !self.rng.one_in(3);
                self.chat.set_at_bottom(1, &channel, at_bottom)
            }
            88 | 89 => match self.chat.marker(&channel).map(|m| m.after.clone()) {
                Some(after) => self.chat.marker_seen(&channel, &after),
                None => return,
            },
            90 => self.chat.mark_read(&channel),
            91 => {
                self.chat.next_retry(self.clock_ms);
                self.clock_ms += 20_000;
                self.chat.run_due_retries(self.clock_ms)
            }
            92 => {
                self.clock_ms += self.rng.below(DAY);
                return;
            }
            93 => {
                self.zone = match self.rng.below(4) {
                    0 => TimeZone::UTC,
                    1 => new_york(),
                    2 => tokyo(),
                    // Goes back over midnight.
                    _ => zone("NST3:30NDT,M3.2.0/0:01,M11.1.0/0:01"),
                };
                return;
            }
            94 => {
                match self.rng.below(3) {
                    0 => self.compact = !self.compact,
                    1 => {
                        self.hours = [HourFormat::H12, HourFormat::H24][self.rng.below(2) as usize]
                    }
                    _ => self.name = ["general", "lobby"][self.rng.below(2) as usize],
                }
                return;
            }
            95 if self.rng.one_in(10) => {
                for _ in 0..self.rng.below(8) {
                    self.write();
                }
                return self.ready(true);
            }
            96 => {
                self.chat.mark_missed_call(&channel);
                return;
            }
            _ => return,
        };
        self.take(out);
    }

    /// Brings one panel up to date the way a view does, and compares.
    fn show(&mut self, panel: usize) {
        let context = RowContext {
            channel: ChannelHead {
                name: self.name,
                ..head()
            },
            now_ms: self.clock_ms,
            zone: &self.zone,
            hours: self.hours,
            compact: self.compact,
        };
        let channel = chan();
        let fresh = build_rows(&self.chat, &channel, &context);
        let ids: HashSet<&RowId> = fresh.iter().map(|r| &r.id).collect();
        assert_eq!(ids.len(), fresh.len(), "no id twice");

        let panel = &mut self.panels[panel];
        let seen = &mut self.seen;
        let swaps = self.chat.window(&channel).swaps();
        let change = self.rows.update(&self.chat, panel.id, &channel, &context);
        let new = self.rows.rows(panel.id, &channel);
        assert_eq!(new, fresh, "the list kept is the list built afresh");
        let swapped = panel.swaps.replace(swaps) != Some(swaps);
        assert_eq!(change == RowsChange::Reset, swapped);
        let edit = match change {
            RowsChange::Reset => {
                seen.resets += 1;
                panel.list = fresh;
                return;
            }
            RowsChange::Edit(edit) => edit,
        };

        let new_at = |list: &[Row]| {
            let at = list.iter().position(|r| r.id == RowId::New)?;
            Some(list[at + 1].id.clone())
        };
        match (new_at(&panel.list), new_at(&fresh)) {
            (None, Some(_)) => seen.new_came += 1,
            (Some(_), None) => seen.new_went += 1,
            (Some(a), Some(b)) if a != b => seen.new_moved += 1,
            _ => {}
        }
        seen.empty += usize::from(edit.is_empty());
        seen.splices += edit.splices.len();
        seen.changed += edit.changed.len();

        for splice in &edit.splices {
            let put_in = &new[splice.start..splice.start + splice.inserted];
            let taken: Vec<Row> = panel
                .list
                .splice(
                    splice.start..splice.start + splice.removed,
                    put_in.iter().cloned(),
                )
                .collect();
            for row in taken {
                let stays = row.message().is_some() && ids.contains(&row.id);
                assert!(!stays, "{} was taken out and is still there", row.id);
            }
        }
        for changed in &edit.changed {
            let was = std::mem::replace(&mut panel.list[changed.index], new[changed.index].clone());
            assert_eq!(
                (&was.id, &new[changed.index].id),
                (&changed.id, &changed.id)
            );
            assert_ne!(was, new[changed.index], "a row named as changed is another");
            seen.reworded += usize::from(matches!(was.content, RowContent::Day(_)));
        }
        // Whatever was neither put in nor named is the old row still.
        assert_eq!(panel.list, fresh);
        seen.failed_edges += usize::from(
            fresh
                .iter()
                .any(|r| r.content == RowContent::Edge(EdgeState::Failed)),
        );
    }
}

fn number(id: &MessageId) -> u64 {
    id.as_u64().expect("a number")
}

#[test]
fn what_is_told_over_ten_thousand_random_steps_makes_each_list_out_of_the_one_before() {
    let mut walk = Walk::new(20_261_223);
    for _ in 0..STEPS {
        walk.step();
        walk.show(0);
        // The other one looks only now and then, and is told several changes at once.
        if walk.rng.one_in(7) {
            walk.show(1);
        }
    }
    let seen = &walk.seen;
    println!("{seen:?}");
    // The walk reached what it is there to shake.
    assert!(seen.resets > 10 && seen.empty > 100 && seen.splices > 1000);
    assert!(seen.changed > 1000 && seen.trims > 0 && seen.failed_edges > 0);
    assert!(seen.new_came > 0 && seen.new_moved > 0 && seen.new_went > 0);
    assert!(seen.reworded > 0);
}
