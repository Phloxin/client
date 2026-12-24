// The keys that act on the tabs while the window is focused, each with the button that records new
// ones. The window hands the keys pressed while one is recorded to the model.

use std::collections::BTreeMap;

use gpui::{AnyElement, App, FontWeight, SharedString, div, prelude::*, px};
use pylon_client_state::{
    Action,
    chat::layout::{AppShortcut, shortcut_conflicts},
};
use pylon_ui::{Icon, theme, widgets::PylonTooltipExt};

use super::{SettingsBackend, row_divider, section_card};

fn id_of(shortcut: AppShortcut) -> SharedString {
    match shortcut {
        AppShortcut::NextTab => "next".into(),
        AppShortcut::PreviousTab => "previous".into(),
        AppShortcut::CloseTab => "close".into(),
        AppShortcut::ReopenTab => "reopen".into(),
        AppShortcut::Tab(index) => format!("tab-{}", index + 1).into(),
        AppShortcut::LastTab => "last".into(),
    }
}

fn row(
    backend: &SettingsBackend,
    shortcut: AppShortcut,
    combo: Option<String>,
    recording: bool,
    conflict: Option<AppShortcut>,
) -> AnyElement {
    let id = id_of(shortcut);
    let named = |what: &str| format!("shortcut-{what}-{id}");
    let (record, clear, taken) = (named("record"), named("clear"), named("conflict"));
    let (record_selector, clear_selector) = (record.clone(), clear.clone());
    let words = div()
        .flex_1()
        .min_w(px(160.0))
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(
            div()
                .text_size(px(theme::TEXT_BASE))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text())
                .child(shortcut.label()),
        )
        .child(
            div()
                .text_size(px(theme::TEXT_SM))
                .text_color(theme::text_3())
                .child(shortcut.description()),
        )
        .children(conflict.map(|owner| {
            div()
                .debug_selector(move || taken)
                .text_size(px(theme::TEXT_SM))
                .text_color(theme::danger())
                .child(format!("Conflicts with {}", owner.label()))
        }));
    let assigned = combo.is_some();
    let on_record = backend.clone();
    let field = div()
        .id(SharedString::from(record))
        .debug_selector(move || record_selector)
        .h(px(34.0))
        .min_w(px(190.0))
        .px(px(10.0))
        .rounded(px(theme::RADIUS_SM))
        .bg(theme::well())
        .border_1()
        .border_color(if recording {
            theme::primary()
        } else {
            theme::border()
        })
        .when(!recording, |el| {
            el.hover(|s| s.border_color(theme::border_light()))
        })
        .flex()
        .items_center()
        .text_size(px(theme::TEXT_SM))
        .font_weight(if assigned || recording {
            FontWeight::MEDIUM
        } else {
            FontWeight::NORMAL
        })
        .text_color(if recording {
            theme::primary()
        } else if assigned {
            theme::text()
        } else {
            theme::text_3()
        })
        .cursor_pointer()
        .on_click(move |_, _, cx| on_record.act(Action::StartShortcutCapture(shortcut), cx))
        .child(match combo {
            _ if recording => "Press keys… (Esc to cancel)".to_owned(),
            Some(combo) => combo,
            None => "Unassigned".to_owned(),
        });
    let on_clear = backend.clone();
    let group = SharedString::from(clear.clone());
    // Its place is kept while there is nothing to clear, so that the fields stand in one line.
    let clear = div().size(px(28.0)).flex_none().when(assigned, |el| {
        el.child(
            div()
                .id(SharedString::from(clear))
                .debug_selector(move || clear_selector)
                .group(group.clone())
                .size_full()
                .rounded(px(theme::RADIUS_SM))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(|s| s.bg(theme::danger_tint()))
                .pylon_tooltip("Clear shortcut")
                .on_click(move |_, _, cx| on_clear.act(Action::ClearShortcut(shortcut), cx))
                .child(
                    Icon::X
                        .render(px(16.0), theme::text_3())
                        .group_hover(group, |s| s.text_color(theme::danger())),
                ),
        )
    });
    div()
        .w_full()
        .flex()
        .items_center()
        .flex_wrap()
        .gap(px(theme::SPACE_4))
        .child(words)
        .child(
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(theme::SPACE_1))
                .child(field)
                .child(clear),
        )
        .into_any_element()
}

pub(super) fn render(backend: &SettingsBackend, cx: &App) -> impl IntoElement + use<> {
    let m = backend.model(cx);
    let settings = &m.core.settings.shortcuts;
    let recording = m.ui.capturing_shortcut;
    let conflicts: BTreeMap<AppShortcut, AppShortcut> = shortcut_conflicts(settings);
    let rows = AppShortcut::ALL.into_iter().enumerate();
    let rows = rows.flat_map(|(at, shortcut)| {
        let row = row(
            backend,
            shortcut,
            shortcut.combo(settings).map(ToString::to_string),
            recording == Some(shortcut),
            conflicts.get(&shortcut).copied(),
        );
        let divider = (at > 0).then(|| row_divider().into_any_element());
        divider.into_iter().chain([row])
    });
    let note = div()
        .text_size(px(theme::TEXT_SM))
        .text_color(theme::text_3())
        .child("Work while Pylon is focused.")
        .into_any_element();
    let items: Vec<AnyElement> = [note, row_divider().into_any_element()]
        .into_iter()
        .chain(rows)
        .collect();
    section_card("In-app shortcuts", items).debug_selector(|| "settings-shortcuts".to_owned())
}
