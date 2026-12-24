use std::sync::Arc;

use gpui::{Context, Entity, RenderImage, Window, div, prelude::*, px};
use pylon_ui::widgets::{TabCall, TabIcon, TabItem, TabStrip, TabStripEvent};
use pylon_ui::{Icon, theme};

use super::pictures::portrait;
use super::section;

/// Strips in every state. They act on what they are told: tabs can be activated, pinned, closed
/// and dragged about within their strip.
pub struct Tabs {
    strips: Vec<(&'static str, Entity<TabStrip>)>,
    last_event: String,
}

fn tab(id: u64, title: &'static str, icon: Icon) -> TabItem {
    TabItem::new(id, title, TabIcon::Glyph(icon))
}

fn connected(id: u64) -> Vec<TabItem> {
    vec![
        TabItem {
            group: true,
            closable: false,
            pinnable: false,
            ..tab(id, "General", Icon::Message)
        },
        TabItem {
            group: true,
            narrow: true,
            closable: false,
            pinnable: false,
            ..tab(id + 1, "Streams", Icon::Video)
        },
    ]
}

fn strips(face: Arc<RenderImage>) -> Vec<(&'static str, Vec<TabItem>)> {
    let active = |tab: TabItem| TabItem {
        active: true,
        ..tab
    };
    let person = |id, name: &'static str| TabItem::new(id, name, TabIcon::Picture(face.clone()));

    let mut group = connected(1);
    group.extend([
        active(TabItem {
            pinned: true,
            ..tab(3, "announcements", Icon::Message)
        }),
        TabItem {
            unread: true,
            pinned: true,
            ..tab(4, "patch-notes", Icon::Message)
        },
        TabItem {
            preview: true,
            ..tab(5, "Previewed channel", Icon::Message)
        },
    ]);
    let mut group_active = connected(11);
    group_active[0].active = true;
    group_active.push(tab(13, "Pylon HQ", Icon::UsersGroup));

    let calls = vec![
        active(TabItem {
            call: Some(TabCall::Joined),
            ..person(21, "mia")
        }),
        TabItem {
            call: Some(TabCall::Live),
            unread: true,
            ..person(22, "A long name that is cut off")
        },
        person(23, "jonas"),
        tab(24, "General", Icon::Files),
        TabItem {
            leave_icon: Some(Icon::DoorExit),
            pinnable: false,
            ..tab(25, "Watch Together", Icon::DeviceGamepad2)
        },
    ];
    let dimmed = vec![
        active(tab(31, "General", Icon::Message)),
        TabItem {
            preview: true,
            ..tab(32, "Previewed", Icon::Message)
        },
    ];
    let home = vec![active(TabItem {
        closable: false,
        ..tab(41, "Pylon HQ", Icon::UsersGroup)
    })];
    let mut many = connected(51);
    many.extend((53..73).map(|id| TabItem {
        active: id == 71,
        unread: id % 5 == 0,
        ..TabItem::new(
            id,
            format!("channel-{}", id - 52),
            TabIcon::Glyph(Icon::Message),
        )
    }));
    vec![
        ("Connected group, pinned, unread, preview", group),
        ("The group's channel active", group_active),
        ("Calls, pictures, a tab whose closing leaves", calls),
        ("The pane that is not active", dimmed),
        ("Home, alone", home),
        ("More tabs than fit, the active one near the end", many),
    ]
}

impl Tabs {
    pub fn new(_: &mut Window, cx: &mut Context<Self>) -> Self {
        let strips = strips(portrait())
            .into_iter()
            .map(|(title, tabs)| {
                let page = cx.weak_entity();
                let strip = cx.new(|cx| {
                    let strip = cx.weak_entity();
                    let mut this = TabStrip::new(cx).on_event(move |event, _, cx| {
                        let _ = strip.update(cx, |strip, cx| act(strip, event, cx));
                        let _ = page.update(cx, |page, cx| {
                            page.last_event = format!("{event:?}");
                            cx.notify();
                        });
                    });
                    this.set_dimmed(title.contains("not active"), cx);
                    this.set_tabs(tabs, cx);
                    this
                });
                (title, strip)
            })
            .collect();
        Self {
            strips,
            last_event: "No event yet".into(),
        }
    }
}

/// What a pane layout does with a strip's events, as far as one strip can show it.
fn act(strip: &mut TabStrip, event: &TabStripEvent, cx: &mut Context<TabStrip>) {
    let mut tabs = strip.tabs().to_vec();
    match *event {
        TabStripEvent::Activate { id } => {
            for tab in &mut tabs {
                tab.active = tab.id == id;
            }
        }
        TabStripEvent::Close { id } => tabs.retain(|tab| tab.id != id),
        TabStripEvent::Pin { id } | TabStripEvent::Unpin { id } => {
            if let Some(tab) = tabs.iter_mut().find(|tab| tab.id == id) {
                tab.pinned = matches!(event, TabStripEvent::Pin { .. });
                tab.preview = false;
            }
        }
        TabStripEvent::Dropped {
            id,
            index: Some(index),
            ..
        } => {
            if let Some(from) = tabs.iter().position(|tab| tab.id == id) {
                let tab = tabs.remove(from);
                tabs.insert(index.min(tabs.len()), tab);
            }
        }
        _ => {}
    }
    strip.set_tabs(tabs, cx);
}

impl Render for Tabs {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap(px(22.0))
            .py(px(16.0))
            .children(
                self.strips
                    .iter()
                    .map(|(title, strip)| section(title).child(strip.clone())),
            )
            .child(
                div()
                    .px(px(16.0))
                    .text_color(theme::text_2())
                    .child(self.last_event.clone()),
            )
    }
}
