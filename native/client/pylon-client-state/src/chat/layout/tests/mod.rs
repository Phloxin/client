//! Helpers shared by the layout's tests. Channels and clients are written by short names; their
//! ids are the names' bytes in decimal.

mod arranging;
mod closing;
mod escape;
mod group;
mod opening;
mod saved;
mod shortcuts;
mod stage;
mod walk;

use pylon_call_api::Snowflake;
use serde_json::{Value, json};

use super::*;

pub(super) fn id(name: &str) -> Snowflake {
    let digits: String = name.bytes().map(|byte| format!("{byte:03}")).collect();
    Snowflake::parse(&digits).expect("a name of at most six bytes")
}

fn name_of(id: &Snowflake) -> String {
    let bytes = id
        .as_str()
        .as_bytes()
        .chunks(3)
        .map(|three| {
            std::str::from_utf8(three)
                .expect("digits")
                .parse()
                .expect("a byte")
        })
        .collect();
    String::from_utf8(bytes).expect("a name")
}

pub(super) fn chat(name: &str) -> Content {
    Content::Chat(id(name))
}

pub(super) fn streams(name: &str) -> Content {
    Content::Streams(id(name))
}

pub(super) fn profile(name: &str) -> Content {
    Content::Profile(id(name))
}

pub(super) fn files(name: &str) -> Content {
    Content::Files(id(name))
}

pub(super) const TRAFFIC: Content = Content::ServerTraffic;

/// "kind:name".
pub(super) fn key(content: &Content) -> String {
    let subject = content.subject().map(name_of).unwrap_or_default();
    format!("{}:{subject}", content.kind().name())
}

pub(super) fn keys(layout: &Layout, tabs: &[TabId]) -> Vec<String> {
    tabs.iter()
        .map(|&tab| key(&layout.tab(tab).expect("a tab").content))
        .collect()
}

/// Each pane as strings: content key, then ^ pinned, ~ preview, * in front.
pub(super) fn view(layout: &Layout) -> Vec<Vec<String>> {
    layout
        .panes()
        .iter()
        .map(|pane| {
            pane.tabs
                .iter()
                .map(|&tab| {
                    let found = layout.tab(tab).expect("a tab");
                    let mut text = key(&found.content);
                    if found.pinned {
                        text.push('^');
                    }
                    if pane.preview == Some(tab) {
                        text.push('~');
                    }
                    if pane.active == Some(tab) {
                        text.push('*');
                    }
                    text
                })
                .collect()
        })
        .collect()
}

#[track_caller]
pub(super) fn assert_view(layout: &Layout, expected: &[&[&str]]) {
    assert_eq!(view(layout), expected);
}

/// The first tab showing `content`, looking through the panes in order.
#[track_caller]
pub(super) fn id_of(layout: &Layout, content: &Content) -> TabId {
    layout
        .panes()
        .iter()
        .flat_map(|pane| pane.tabs.iter().copied())
        .find(|&tab| &layout.tab(tab).expect("a tab").content == content)
        .expect("a tab showing the content")
}

#[track_caller]
pub(super) fn id_in(layout: &Layout, content: &Content, pane: usize) -> TabId {
    layout.panes()[pane]
        .tabs
        .iter()
        .copied()
        .find(|&tab| &layout.tab(tab).expect("a tab").content == content)
        .expect("a tab showing the content")
}

/// Opens in the active pane, unpinned.
pub(super) fn open(layout: &mut Layout, content: Content) -> bool {
    layout.open(content, None, false)
}

/// Opens and pins one chat tab per name, leaving the last one in front.
pub(super) fn pinned(mut layout: Layout, names: &[&str]) -> Layout {
    for name in names {
        open(&mut layout, chat(name));
        let tab = id_of(&layout, &chat(name));
        layout.pin(tab);
    }
    layout
}

pub(super) fn with_pinned(names: &[&str]) -> Layout {
    pinned(Layout::new(), names)
}

pub(super) fn joined(mut layout: Layout, name: &str, focus: Option<GroupTab>) -> Layout {
    layout.set_connected(Some(&id(name)), focus);
    layout
}

pub(super) fn active(layout: &Layout) -> Content {
    layout.active_tab().expect("an active tab").content.clone()
}

pub(super) fn pane_ids(layout: &Layout) -> Vec<PaneId> {
    layout.panes().iter().map(|pane| pane.id).collect()
}

/// The closed tabs as content key @ saved index.
pub(super) fn closed_of(layout: &Layout) -> Vec<String> {
    layout
        .closed()
        .iter()
        .map(|closed| format!("{}@{}", key(&closed.content), closed.index))
        .collect()
}

/// A change that must leave the layout as it was, and say so.
#[track_caller]
pub(super) fn assert_unchanged(layout: &Layout, change: impl FnOnce(&mut Layout) -> bool) {
    let mut after = layout.clone();
    assert!(!change(&mut after), "reported a change");
    assert_eq!(&after, layout);
}

/// A tab as a saved layout writes it.
pub(super) fn written(kind: &str, name: &str) -> Value {
    json!({ "kind": kind, "ref": id(name).as_str() })
}

pub(super) fn read(value: Value) -> SavedLayout {
    serde_json::from_value(value).expect("any value reads")
}
