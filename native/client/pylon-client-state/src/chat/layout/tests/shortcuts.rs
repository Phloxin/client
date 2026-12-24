//! The shortcuts: defaults, resolving, typing, conflicts and what each does.

use std::collections::BTreeMap;

use pylon_call_api::{AppShortcutSettings, KeyCombo, TAB_SHORTCUTS};

use super::*;

fn combo(text: &str) -> Option<KeyCombo> {
    let combo = KeyCombo::parse(text);
    assert!(combo.is_some(), "{text}");
    combo
}

fn cleared() -> AppShortcutSettings {
    AppShortcutSettings {
        next_tab: None,
        previous_tab: None,
        close_tab: None,
        reopen_tab: None,
        tabs: Default::default(),
        last_tab: None,
    }
}

fn resolve(settings: &AppShortcutSettings, text: &str, focus: Focus) -> Option<AppShortcut> {
    resolve_shortcut(settings, combo(text).as_ref(), focus)
}

#[test]
fn defaults_cover_every_action_ctrl_1_to_8_for_the_numbered_tabs_and_ctrl_9_for_the_last() {
    let defaults = AppShortcutSettings::default();
    let bound: Vec<(AppShortcut, String)> = AppShortcut::ALL
        .into_iter()
        .map(|action| (action, action.combo(&defaults).unwrap().to_string()))
        .collect();
    let mut expected = vec![
        (AppShortcut::NextTab, "Ctrl+Tab".to_string()),
        (AppShortcut::PreviousTab, "Ctrl+Shift+Tab".to_string()),
        (AppShortcut::CloseTab, "Ctrl+W".to_string()),
        (AppShortcut::ReopenTab, "Ctrl+Shift+T".to_string()),
    ];
    expected.extend((0..TAB_SHORTCUTS).map(|i| (AppShortcut::Tab(i), format!("Ctrl+{}", i + 1))));
    expected.push((AppShortcut::LastTab, "Ctrl+9".to_string()));
    assert_eq!(bound, expected);
    assert!(AppShortcut::ALL.is_sorted());
    assert_eq!(AppShortcut::Tab(7).label(), "Go to Tab 8");
}

#[test]
fn a_combination_resolves_to_the_action_holding_it() {
    let defaults = AppShortcutSettings::default();
    let at = |text| resolve(&defaults, text, Focus::Nothing);
    assert_eq!(at("Ctrl+Tab"), Some(AppShortcut::NextTab));
    assert_eq!(at("Ctrl+3"), Some(AppShortcut::Tab(2)));
    assert_eq!(at("Ctrl+9"), Some(AppShortcut::LastTab));
    assert_eq!(at("Ctrl+Q"), None);
    assert_eq!(resolve_shortcut(&defaults, None, Focus::Nothing), None);
    assert_eq!(resolve(&cleared(), "Ctrl+Tab", Focus::Nothing), None);
}

#[test]
fn a_cleared_shortcut_does_nothing() {
    let settings = AppShortcutSettings {
        close_tab: None,
        ..AppShortcutSettings::default()
    };
    assert_eq!(resolve(&settings, "Ctrl+W", Focus::Nothing), None);
}

#[test]
fn while_typing_only_next_previous_close_and_reopen_tab_fire() {
    let defaults = AppShortcutSettings::default();
    for focus in [Focus::TextLine, Focus::TextEditor] {
        let at = |text| resolve(&defaults, text, focus);
        assert_eq!(at("Ctrl+Tab"), Some(AppShortcut::NextTab));
        assert_eq!(at("Ctrl+Shift+Tab"), Some(AppShortcut::PreviousTab));
        assert_eq!(at("Ctrl+W"), Some(AppShortcut::CloseTab));
        assert_eq!(at("Ctrl+Shift+T"), Some(AppShortcut::ReopenTab));
        assert_eq!(at("Ctrl+1"), None);
        assert_eq!(at("Ctrl+9"), None);
    }
}

#[test]
fn a_shared_combination_belongs_to_the_earlier_action_even_where_that_one_is_ignored() {
    let mut settings = AppShortcutSettings::default();
    settings.tabs[1] = combo("Ctrl+W");
    settings.close_tab = combo("Ctrl+1");
    assert_eq!(
        resolve(&settings, "Ctrl+1", Focus::Nothing),
        Some(AppShortcut::CloseTab)
    );
    let mut typing = AppShortcutSettings::default();
    typing.tabs[0] = combo("Alt+X");
    typing.last_tab = combo("Alt+X");
    assert_eq!(
        resolve(&typing, "Alt+X", Focus::Nothing),
        Some(AppShortcut::Tab(0))
    );
    assert_eq!(resolve(&typing, "Alt+X", Focus::TextEditor), None);
}

#[test]
fn conflicts_name_the_earlier_owner_on_the_later_action_only() {
    assert!(shortcut_conflicts(&AppShortcutSettings::default()).is_empty());
    let mut settings = AppShortcutSettings::default();
    settings.tabs[3] = combo("Ctrl+Tab");
    settings.last_tab = combo("Ctrl+Tab");
    settings.tabs[7] = None;
    assert_eq!(
        shortcut_conflicts(&settings),
        BTreeMap::from([
            (AppShortcut::Tab(3), AppShortcut::NextTab),
            (AppShortcut::LastTab, AppShortcut::NextTab),
        ])
    );
    assert_eq!(AppShortcut::NextTab.label(), "Next Tab");
    assert!(shortcut_conflicts(&cleared()).is_empty());
}

#[test]
fn typing_is_a_one_line_input_or_an_editor_holding_the_focus() {
    assert!(!Focus::default().is_typing());
    assert!(Focus::TextLine.is_typing());
    assert!(Focus::TextEditor.is_typing());
    assert!(!Focus::Control.is_typing());
}

#[test]
fn each_shortcut_does_its_thing_in_the_active_pane() {
    let mut layout = with_pinned(&["a", "b", "c"]);
    let all = |_: &Content| true;
    assert!(layout.run_shortcut(AppShortcut::NextTab, all));
    assert_eq!(active(&layout), chat("a"));
    layout.run_shortcut(AppShortcut::PreviousTab, all);
    assert_eq!(active(&layout), chat("c"));
    layout.run_shortcut(AppShortcut::Tab(1), all);
    assert_eq!(active(&layout), chat("b"));
    assert!(!layout.run_shortcut(AppShortcut::Tab(7), all));
    layout.run_shortcut(AppShortcut::LastTab, all);
    assert_eq!(active(&layout), chat("c"));
    layout.run_shortcut(AppShortcut::CloseTab, all);
    assert_view(&layout, &[&["chat:a^", "chat:b^*"]]);
    layout.run_shortcut(AppShortcut::ReopenTab, all);
    assert_view(&layout, &[&["chat:a^", "chat:b^", "chat:c^*"]]);
}

#[test]
fn closing_by_shortcut_never_closes_a_group_tab() {
    for focus in [GroupTab::Chat, GroupTab::Streams] {
        let layout = joined(Layout::new(), "v", Some(focus));
        assert_unchanged(&layout, |l| l.run_shortcut(AppShortcut::CloseTab, |_| true));
    }
}
