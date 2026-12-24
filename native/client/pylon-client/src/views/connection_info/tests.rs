use std::{sync::Arc, time::Instant};

use gpui::{Entity, TestAppContext, VisualTestContext, size};
use pylon_call_api::{ClientCommand, ClientEvent, DebugStats, StreamOf, StreamStats};
use pylon_client_state::{ClientModel, debug::Party};

use super::*;
use crate::{fixture::apply_fixture, views::connection::test_store::TestAppStore};

/// The tab over what a preset has.
fn show<'a>(
    preset: &str,
    cx: &'a mut TestAppContext,
) -> (Entity<TestAppStore>, &'a mut VisualTestContext) {
    let store = cx.new(|_| {
        let mut store = TestAppStore::new();
        let (now, unix_ms) = (Instant::now(), 1_700_000_000_000);
        store.model = ClientModel::new_at(now, unix_ms);
        apply_fixture(&mut store.model, preset, now, unix_ms).unwrap();
        store
    });
    let app = ViewApp::Test(store.clone());
    let (_, cx) = cx.add_window_view(|_, cx| {
        let _ = pylon_ui::init(cx);
        ConnectionInfoView::new(app, cx)
    });
    cx.simulate_resize(size(px(700.0), px(600.0)));
    cx.run_until_parked();
    (store, cx)
}

#[gpui::test]
fn a_chip_picks_whose_streams_are_listed(cx: &mut TestAppContext) {
    let (store, cx) = show("connection-info", cx);
    assert!(cx.debug_bounds("connection-info-server").is_some());
    assert!(cx.debug_bounds("connection-info-code").is_some());
    let info = |cx: &VisualTestContext| store.read_with(cx, |s, _| s.model.connection_info());
    // All, You, mia, ana.
    assert_eq!(info(cx).chips.len(), 4);
    let ana = cx.debug_bounds("connection-info-chip-3").unwrap();
    cx.simulate_click(ana.center(), Default::default());
    cx.run_until_parked();
    assert!(matches!(&info(cx).chips[3].party, Party::Person(_)));
    assert!(info(cx).chips[3].chosen);
    assert_eq!((info(cx).sent.len(), info(cx).received.len()), (0, 1));
    cx.simulate_click(ana.center(), Default::default());
    cx.run_until_parked();
    assert_eq!((info(cx).sent.len(), info(cx).received.len()), (3, 4));
}

#[gpui::test]
fn without_streams_the_tab_says_so_until_the_first_figures(cx: &mut TestAppContext) {
    let (store, cx) = show("in-call", cx);
    assert!(cx.debug_bounds("connection-info-empty").is_some());
    assert!(cx.debug_bounds("connection-info-chip-0").is_none());
    let told = store.update(cx, |s, cx| {
        let open = Action::Debug(DebugAction::OpenConnectionInfo);
        s.act(open, cx);
        s.event(
            ClientEvent::DebugStats(Arc::new(DebugStats {
                streams: vec![StreamStats {
                    of: StreamOf::OurMic,
                    codec: "Opus".into(),
                    coder: None,
                    hardware: None,
                    figures: Default::default(),
                }],
                ..DebugStats::default()
            })),
            cx,
        );
        s.commands.clone()
    });
    cx.run_until_parked();
    let asked = |command: &ClientCommand| matches!(command, ClientCommand::SetDebugStats(true));
    assert_eq!(told.iter().filter(|command| asked(command)).count(), 1);
    assert!(cx.debug_bounds("connection-info-empty").is_none());
}

#[test]
fn the_whole_minutes_of_a_chart_are_those_inside_of_it() {
    let of = |times: &[u64]| whole_minutes(times).collect::<Vec<_>>();
    assert_eq!(of(&[30_000, 90_000, 185_000]), [60_000, 120_000, 180_000]);
    assert_eq!(of(&[60_000]), [60_000]);
    assert!(of(&[61_000, 119_000]).is_empty());
    assert!(of(&[]).is_empty());
}
