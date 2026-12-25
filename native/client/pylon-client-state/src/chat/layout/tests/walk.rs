//! A long walk of random operations, checking the layout's invariants after every one.

use std::collections::BTreeSet;

use serde_json::json;

use super::*;

const STEPS: usize = 10_000;

/// SplitMix64: the same walk every run.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % n as u64).unwrap()
    }

    fn chance(&mut self, in_ten: usize) -> bool {
        self.below(10) < in_ten
    }
}

const CHANNELS: [&str; 4] = ["a", "b", "c", "v"];

fn content(random: &mut Random) -> Content {
    let channel = CHANNELS[random.below(CHANNELS.len())];
    match random.below(10) {
        0..=4 => chat(channel),
        5 => streams(channel),
        6 => files(channel),
        7 | 8 => profile(channel),
        _ => TRAFFIC,
    }
}

/// Mostly a tab there is, now and then one there is not.
fn some_tab(random: &mut Random, layout: &Layout) -> TabId {
    let tabs: Vec<TabId> = layout.tabs.keys().copied().collect();
    if random.chance(1) {
        TabId(999_999)
    } else {
        tabs[random.below(tabs.len())]
    }
}

fn some_pane(random: &mut Random, layout: &Layout) -> PaneId {
    if random.chance(1) {
        PaneId(999_999)
    } else {
        layout.panes()[random.below(layout.panes().len())].id
    }
}

fn step(random: &mut Random, layout: &mut Layout, kept: &mut SavedLayout) -> (bool, &'static str) {
    let tab = some_tab(random, layout);
    let pane = some_pane(random, layout);
    let side = [Side::Left, Side::Right, Side::Top, Side::Bottom][random.below(4)];
    let group = [None, Some(GroupTab::Chat), Some(GroupTab::Streams)][random.below(3)];
    let refused = content(random);
    let exists = |found: &Content| *found != refused;
    match random.below(23) {
        0..=3 => {
            let target = random.chance(3).then_some(pane);
            let pinned = random.chance(4);
            (layout.open(content(random), target, pinned), "open")
        }
        4 => (layout.pin(tab), "pin"),
        5 => (layout.unpin(tab), "unpin"),
        6 => (layout.activate(tab), "activate"),
        7 => (layout.focus_pane(pane), "focus_pane"),
        8 => (layout.close(tab), "close"),
        9 => (layout.close_others(tab), "close_others"),
        10 => (layout.close_to_right(tab), "close_to_right"),
        11 => (layout.reopen(exists), "reopen"),
        12 | 13 => (layout.move_tab(tab, pane, random.below(8)), "move_tab"),
        14 | 15 => (layout.split_with(tab, side), "split_with"),
        16 => {
            let ratio = [0.0, 0.3, 0.5, 0.9, -1.0, f32::NAN][random.below(6)];
            (layout.set_split_ratio(ratio), "set_split_ratio")
        }
        17 => (layout.close_pane(pane), "close_pane"),
        18 => {
            let land = random.chance(5);
            let gone = |found: &Content| *found == refused;
            (layout.prune(gone, land), "prune")
        }
        19 => {
            let channel = id(CHANNELS[random.below(CHANNELS.len())]);
            let channel = random.chance(7).then_some(&channel);
            (layout.set_connected(channel, group), "set_connected")
        }
        20 => {
            let actions = AppShortcut::ALL;
            let action = actions[random.below(actions.len())];
            (layout.run_shortcut(action, exists), "run_shortcut")
        }
        21 => {
            if random.chance(5) {
                *kept = layout.to_saved();
            }
            if random.chance(2) {
                (layout.restore(kept), "restore")
            } else if random.chance(1) {
                let odd = read(json!({ "panes": [{ "tabs": [null] }, { "tabs": [] }] }));
                (layout.restore(&odd), "restore")
            } else {
                (false, "save")
            }
        }
        _ => {
            if random.chance(1) {
                (layout.reset(), "reset")
            } else {
                (layout.activate(tab), "activate")
            }
        }
    }
}

fn check(layout: &Layout) {
    let panes = layout.panes();
    assert!((1..=MAX_PANES).contains(&panes.len()));
    let pane_set: BTreeSet<PaneId> = panes.iter().map(|pane| pane.id).collect();
    assert_eq!(pane_set.len(), panes.len());
    assert!(layout.active_pane().is_some());

    let mut held = BTreeSet::new();
    for pane in panes {
        let front = pane.active.expect("a front tab");
        assert!(pane.tabs.contains(&front));
        assert!(pane.preview.is_none_or(|tab| pane.tabs.contains(&tab)));
        let mut shown = BTreeSet::new();
        for &tab in &pane.tabs {
            assert!(held.insert(tab), "a tab in two places");
            let found = layout.tab(tab).expect("a record");
            assert_eq!(found.id, tab);
            assert_eq!(!found.pinned, pane.preview == Some(tab), "preview");
            assert!(shown.insert(found.content.clone()), "content twice");
            assert!(tab.0 < layout.next_id);
            if found.content == TRAFFIC && !found.pinned {
                assert_eq!(pane.tabs.len(), 1, "a home tab beside others");
            }
        }
    }
    assert!(held.iter().eq(layout.tabs.keys()), "a record in no pane");

    let stages: Vec<TabId> = layout
        .tabs
        .values()
        .filter(|tab| tab.content.kind() == TabKind::Streams)
        .map(|tab| tab.id)
        .collect();
    match layout.connected() {
        Some(group) => {
            assert_eq!(stages, [group.streams]);
            let chat_tab = layout.tab(group.chat).expect("the group's chat");
            assert_eq!(chat_tab.content, Content::Chat(group.channel.clone()));
            assert_eq!(
                layout.tab(group.streams).unwrap().content,
                Content::Streams(group.channel.clone())
            );
            for pane in panes {
                let lead: Vec<TabId> = [group.chat, group.streams]
                    .into_iter()
                    .filter(|tab| pane.tabs.contains(tab))
                    .collect();
                assert!(pane.tabs.starts_with(&lead), "the group does not lead");
            }
            for tab in [group.chat, group.streams] {
                assert!(layout.tab(tab).unwrap().pinned);
                assert!(!layout.can_close(tab));
                assert!(!layout.clone().close(tab));
            }
        }
        None => assert!(stages.is_empty()),
    }

    assert!((MIN_SPLIT_RATIO..=MAX_SPLIT_RATIO).contains(&layout.split_ratio()));
    assert!(layout.closed().len() <= MAX_CLOSED);
    assert!(
        layout
            .closed()
            .iter()
            .all(|closed| closed.content.kind() != TabKind::Streams)
    );
}

/// The stage has at most one home, and it is one that can hold it.
fn check_stage(layout: &Layout) {
    let channel = layout
        .connected()
        .map_or_else(|| id("v"), |group| group.channel.clone());
    for direct in [false, true] {
        for expanded in [false, true] {
            let owner = layout.stage_owner(StageInput {
                call: Some(StageCall {
                    channel: &channel,
                    direct,
                }),
                call_bar_expanded: expanded,
                stage_only: false,
                popped_out: false,
            });
            let front = |id: PaneId| {
                let pane = layout.pane(id).expect("the owner is a pane");
                layout.front_tab(pane).unwrap().content.clone()
            };
            let watching = layout
                .panes()
                .iter()
                .filter(|pane| front(pane.id).kind() == TabKind::Streams)
                .count();
            assert!(watching <= 1);
            match owner {
                Some(StageOwner::StageOnly) => panic!("fullscreen is off"),
                Some(StageOwner::Streams(pane)) => {
                    assert_eq!(front(pane).kind(), TabKind::Streams);
                }
                Some(StageOwner::CallBar(pane)) => {
                    assert!(direct && expanded && watching == 0);
                    assert_eq!(front(pane), Content::Chat(channel.clone()));
                }
                None => assert_eq!(watching, 0),
                Some(StageOwner::PoppedOut) => panic!("not popped out"),
            }
        }
    }
}

/// Takes the walk, handing `after` the layout before and after each step with what the step
/// reported.
fn walk(mut after: impl FnMut(&mut Random, &Layout, &mut Layout, bool, &'static str)) {
    let mut random = Random(0x0050_796c_6f6e);
    let mut layout = Layout::new();
    let mut kept = SavedLayout::default();
    for _ in 0..STEPS {
        let before = layout.clone();
        let (changed, operation) = step(&mut random, &mut layout, &mut kept);
        after(&mut random, &before, &mut layout, changed, operation);
    }
}

#[test]
fn a_long_random_walk_keeps_the_invariants() {
    // What changed something, so that the walk is known to have reached every operation.
    let mut changed_by = BTreeSet::new();
    let (mut split, mut connected) = (0, 0);
    walk(|random, before, layout, changed, operation| {
        assert_eq!(changed, layout != before, "{operation}");
        if changed {
            changed_by.insert(operation);
        }
        check(layout);
        split += usize::from(layout.panes().len() == 2);
        connected += usize::from(layout.connected().is_some());

        let saved = layout.to_saved();
        let text = serde_json::to_string(&saved).unwrap();
        assert_eq!(serde_json::from_str::<SavedLayout>(&text).unwrap(), saved);

        let tab = some_tab(random, layout);
        let pane = some_pane(random, layout);
        layout.move_order(tab, pane, random.below(8));
        layout.tab_menu(tab, 1000.0, 800.0, |_| true);
    });
    // Every operation that can change a layout did.
    assert_eq!(changed_by.len(), 18, "{changed_by:?}");
    assert!(split > STEPS / 20, "{split}");
    assert!(connected > STEPS / 20, "{connected}");
}

#[test]
fn no_state_of_a_long_walk_names_two_owners_of_the_stage_or_one_that_cannot_hold_it() {
    walk(|_, _, layout, _, _| check_stage(layout));
}
