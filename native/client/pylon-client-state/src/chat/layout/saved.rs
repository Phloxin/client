//! What is kept of a layout for each server: the pinned tabs of each pane, each pane's front tab
//! and the split.
//!
//! Reading is forgiving. An entry that cannot be used is dropped by itself, and a value of the
//! wrong shape gives its default; only text that is not JSON at all is an error, which the reader
//! answers with [`SavedLayout::default`].

use std::collections::BTreeMap;

use serde::de::{Deserializer, IgnoredAny};
use serde::{Deserialize, Serialize};

use super::arrange::clamp_ratio;
use super::content::{Content, PaneId, TabId};
use super::model::{Layout, MAX_PANES, Pane, SplitDirection};

/// The saved layouts, by server host.
pub type SavedLayouts = BTreeMap<String, SavedLayout>;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedLayout {
    pub panes: Vec<SavedPane>,
    pub split_direction: SplitDirection,
    pub split_ratio: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SavedPane {
    /// `None` stands for an entry nothing can be made of; it keeps its place so that `active`
    /// still counts right.
    pub tabs: Vec<Option<Content>>,
    /// The front tab's place in `tabs`; `None` when the front tab is not saved.
    pub active: Option<usize>,
}

impl Default for SavedLayout {
    fn default() -> Self {
        Self {
            panes: Vec::new(),
            split_direction: SplitDirection::Row,
            split_ratio: 0.5,
        }
    }
}

impl Serialize for SplitDirection {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(match self {
            Self::Row => "row",
            Self::Column => "column",
        })
    }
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

fn lenient<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    Ok(Lenient::deserialize(deserializer)?.read())
}

/// The two objects of the file. `others` takes the fields there is no use for, and makes only an
/// object read as one, never an array taken field by field.
#[derive(Deserialize)]
struct WrittenPane {
    tabs: Vec<Lenient<Content>>,
    #[serde(default, deserialize_with = "lenient")]
    active: Option<usize>,
    #[serde(flatten)]
    #[allow(dead_code)]
    others: BTreeMap<String, IgnoredAny>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct WrittenLayout {
    #[serde(deserialize_with = "lenient")]
    panes: Option<Vec<Lenient<WrittenPane>>>,
    #[serde(deserialize_with = "lenient")]
    split_direction: Option<String>,
    #[serde(deserialize_with = "lenient")]
    split_ratio: Option<f32>,
    #[serde(flatten)]
    #[allow(dead_code)]
    others: BTreeMap<String, IgnoredAny>,
}

impl<'de> Deserialize<'de> for SavedLayout {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let written: WrittenLayout = lenient(deserializer)?.unwrap_or_default();
        let default = Self::default();
        Ok(Self {
            panes: written
                .panes
                .unwrap_or_default()
                .into_iter()
                .filter_map(Lenient::read)
                .map(|pane| SavedPane {
                    tabs: pane.tabs.into_iter().map(Lenient::read).collect(),
                    active: pane.active,
                })
                .collect(),
            split_direction: match written.split_direction.as_deref() {
                Some("column") => SplitDirection::Column,
                _ => default.split_direction,
            },
            split_ratio: written.split_ratio.unwrap_or(default.split_ratio),
        })
    }
}

impl Layout {
    /// What to save. The group's tabs, activities and previews are left out, and a pane with
    /// nothing else. A
    /// chat that was pinned before it went into the group is saved: it is pinned again without it.
    pub fn to_saved(&self) -> SavedLayout {
        let pinned_in_group = self.connected.as_ref().filter(|group| group.restore_pinned);
        let stays = |tab: TabId| {
            !self.is_group_tab(tab) || pinned_in_group.is_some_and(|group| group.chat == tab)
        };
        let panes = self
            .panes
            .iter()
            .filter_map(|pane| {
                let kept: Vec<(TabId, &Content)> = pane
                    .tabs
                    .iter()
                    .filter(|&&tab| stays(tab))
                    .filter_map(|&tab| self.tab(tab))
                    .filter(|tab| tab.pinned && !matches!(tab.content, Content::Activity(_)))
                    .map(|tab| (tab.id, &tab.content))
                    .collect();
                (!kept.is_empty()).then(|| SavedPane {
                    active: kept.iter().position(|&(tab, _)| Some(tab) == pane.active),
                    tabs: kept
                        .into_iter()
                        .map(|(_, content)| Some(content.clone()))
                        .collect(),
                })
            })
            .collect();
        SavedLayout {
            panes,
            split_direction: self.split_direction,
            split_ratio: self.split_ratio,
        }
    }

    /// Replaces the layout with a saved one: its tabs come back pinned, each pane on its saved
    /// front tab (its first when that one is gone), a Streams or an activity's tab never. The closed tabs are
    /// forgotten, and a connected group there is now is installed on top.
    pub fn restore(&mut self, saved: &SavedLayout) -> bool {
        let joined = self.connected.as_ref().map(|group| group.channel.clone());
        let mut next = Self::new();
        next.keyboard_moves = self.keyboard_moves;
        next.load(saved);
        if let Some(channel) = &joined {
            next.set_connected_now(Some(channel), None);
            next.settle_home();
        }
        let before = std::mem::replace(self, next);
        *self != before
    }

    fn load(&mut self, saved: &SavedLayout) {
        // The fresh layout's home tab, which goes if anything can be restored.
        let home: Vec<TabId> = self.tabs.keys().copied().collect();
        let mut panes = Vec::new();
        for list in saved.panes.iter().take(MAX_PANES) {
            let mut strip: Vec<TabId> = Vec::new();
            let mut active = None;
            for (index, content) in list.tabs.iter().enumerate() {
                let Some(content) = content else {
                    continue;
                };
                if matches!(content, Content::Streams(_) | Content::Activity(_))
                    || strip
                        .iter()
                        .any(|&tab| self.tab(tab).is_some_and(|tab| &tab.content == content))
                {
                    continue;
                }
                let id = self.add_tab(content.clone(), true);
                strip.push(id);
                if list.active == Some(index) {
                    active = Some(id);
                }
            }
            if !strip.is_empty() {
                panes.push(Pane {
                    id: PaneId(self.take_id()),
                    active: active.or_else(|| strip.first().copied()),
                    tabs: strip,
                    preview: None,
                });
            }
        }
        if let Some(first) = panes.first() {
            self.active_pane = first.id;
            self.panes = panes;
            for tab in home {
                self.tabs.remove(&tab);
            }
        }
        self.split_direction = saved.split_direction;
        if saved.split_ratio.is_finite() {
            self.split_ratio = clamp_ratio(saved.split_ratio);
        }
    }
}
