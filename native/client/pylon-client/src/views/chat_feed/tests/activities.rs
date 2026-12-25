//! The cards of activities in the feed: which button they have, their scoreboards, what they do when
//! the room changes, and when their clocks go on. And "Watch together" under a video.

use pylon_activities_api::{
    ActivityCard, ActivityCardEnded, ActivityCatalogItem, ActivityProtocolSupport, ActivityResult,
    ActivityRoom, ActivityRoomUpdate, RoomId,
};
use pylon_chat_api::Embed;
use pylon_client_state::{
    ActivityAction, ActivityEffect, ActivityEvent,
    activities::{EmbedKey, FullscreenTarget, UNSUPPORTED, WATCH_TOGETHER},
};
use pylon_ui::motion::{MotionSwitches, set_motion};

use super::*;

const CARD: u64 = 1010;
const SELECTOR: &str = "message-1010-activity";

fn room_id() -> RoomId {
    RoomId::new("r1").unwrap()
}

fn card(ended: Option<ActivityCardEnded>) -> Message {
    Message {
        kind: MessageKind::Activity,
        label: Some("Chess".into()),
        activity: Some(ActivityCard {
            room_id: room_id(),
            activity_id: "chess".into(),
            name: "Chess".into(),
            ended,
        }),
        ..message(CARD, MIA, "")
    }
}

fn over(participants: &[u64], scores: &[(u64, i64)]) -> ActivityCardEnded {
    let results = scores.iter().map(|&(client, score)| ActivityResult {
        client_id: client.into(),
        score,
    });
    ActivityCardEnded {
        duration_ms: 65_000,
        participants: participants.iter().map(|&id| id.into()).collect(),
        results: (!scores.is_empty()).then(|| results.collect()),
        summary: None,
    }
}

fn room(clients: &[u64]) -> ActivityRoom {
    ActivityRoom {
        id: room_id(),
        channel_id: GENERAL.into(),
        activity_id: "chess".into(),
        creator: MIA.into(),
        clients: clients.iter().map(|&id| id.into()).collect(),
        opened_at: NOW,
        detail: None,
    }
}

impl Feed<'_> {
    fn activities(&mut self, supported: bool) {
        self.hear(ChatEvent::ActivitySupport(ActivityProtocolSupport {
            activities: supported.then(|| vec![1]),
        }));
    }

    fn room_opens(&mut self, clients: &[u64]) {
        self.hear(ChatEvent::ActivityRoomOpened(room(clients)));
    }

    fn room_is(&mut self, clients: &[u64], detail: Option<&str>) {
        self.hear(ChatEvent::ActivityRoomUpdated(ActivityRoomUpdate {
            room_id: room_id(),
            channel_id: GENERAL.into(),
            clients: clients.iter().map(|&id| id.into()).collect(),
            detail: detail.map(str::to_owned),
        }));
    }

    fn card_ends(&mut self, ended: ActivityCardEnded) {
        self.hear(ChatEvent::MessageUpdated {
            channel: GENERAL.into(),
            message: card(Some(ended)),
        });
    }

    /// What was sent about activities, taken, as it is written: an action cannot be compared.
    fn about_activities(&mut self) -> Vec<String> {
        self.store.update(self.cx, |store, _| {
            let actions = std::mem::take(&mut store.actions).into_iter();
            actions
                .filter_map(|action| match action {
                    Action::Activity(action) => Some(format!("{action:?}")),
                    _ => None,
                })
                .collect()
        })
    }

    fn seconds(&self) -> u64 {
        self.see(|feed| feed.activities.seconds)
    }

    fn passes(&mut self, time: Duration) {
        self.cx.executor().advance_clock(time);
        self.cx.run_until_parked();
    }

    #[track_caller]
    fn height(&mut self, selector: &str) -> f32 {
        let bounds = self.bounds(selector);
        bounds.expect("it is drawn").size.height.into()
    }

    /// The list has measured the row of the card as high as it is drawn.
    #[track_caller]
    fn assert_measured(&mut self) {
        let drawn = self.bounds("message-1010").unwrap().size.height;
        let measured = self.see(|feed| feed.place.height_of(&RowId::Message(CARD.into())));
        assert_eq!(measured, Some(drawn));
    }
}

/// The card of an open room under some messages.
fn live<'a>(clients: &[u64], cx: &'a mut TestAppContext) -> Feed<'a> {
    let mut history = messages(1000, 1004);
    history.push(card(None));
    let mut feed = Feed::filled(history, Some(CARD), cx);
    feed.activities(true);
    feed.room_opens(clients);
    feed
}

fn ended<'a>(ended: ActivityCardEnded, cx: &'a mut TestAppContext) -> Feed<'a> {
    Feed::filled(vec![card(Some(ended))], Some(CARD), cx)
}

#[gpui::test]
fn an_open_room_has_a_way_in(cx: &mut TestAppContext) {
    let mut feed = live(&[MIA], cx);
    assert!(feed.shows(SELECTOR) && feed.shows("activity-live"));
    assert!(!feed.shows("activity-ended") && !feed.shows("activity-detail"));
    assert!(feed.shows("activity-person-2") && !feed.shows("activity-more"));
    feed.about_activities();
    feed.click("activity-room", MouseButton::Left);
    let join = format!("{:?}", ActivityAction::Join(room_id()));
    assert_eq!(feed.about_activities(), [join]);
}

#[gpui::test]
fn a_room_of_a_server_without_activities_cannot_be_entered(cx: &mut TestAppContext) {
    let mut feed = live(&[MIA], cx);
    feed.activities(false);
    let button = feed.model(|m| m.room_button(&room_id()));
    assert_eq!(button.disabled, Some(UNSUPPORTED));
    feed.about_activities();
    feed.click("activity-room", MouseButton::Left);
    assert!(feed.about_activities().is_empty());
}

#[gpui::test]
fn a_card_whose_room_is_not_known_has_nothing_under_its_head(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(vec![card(None)], Some(CARD), cx);
    // It is over, and nobody knows more.
    assert!(feed.shows("activity-ended"));
    assert!(!feed.shows("activity-label") && !feed.shows("activity-room"));
    feed.activities(true);
    feed.room_opens(&[]);
    assert!(feed.shows("activity-live"));
    assert!(feed.shows("activity-label") && feed.shows("activity-room"));
    feed.assert_measured();
}

#[gpui::test]
fn three_people_are_drawn_and_the_others_counted(cx: &mut TestAppContext) {
    let mut feed = live(&[], cx);
    assert!(!feed.shows("activity-person-2") && !feed.shows("activity-more"));
    feed.room_is(&[MIA, ANA, ME], None);
    for person in [
        "activity-person-2",
        "activity-person-3",
        "activity-person-1",
    ] {
        assert!(feed.shows(person), "{person}");
    }
    assert!(!feed.shows("activity-more"));
    feed.room_is(&[MIA, ANA, ME, 4, 5], None);
    assert!(feed.shows("activity-more") && !feed.shows("activity-person-4"));
}

#[gpui::test]
fn a_card_grows_with_what_its_room_is_doing_and_its_row_with_it(cx: &mut TestAppContext) {
    let mut feed = live(&[MIA], cx);
    let before = feed.height(SELECTOR);
    let far = "How a mast is put up, ".repeat(12);
    feed.room_is(&[MIA], Some(&far));
    assert!(feed.shows("activity-detail"));
    assert_eq!(feed.height(SELECTOR), before + 18.0 + 10.0);
    feed.assert_measured();
    feed.room_is(&[MIA], None);
    assert_eq!(feed.height(SELECTOR), before);
    feed.assert_measured();
}

#[gpui::test]
fn the_time_goes_under_the_name_where_both_do_not_fit(cx: &mut TestAppContext) {
    let mut feed = live(&[MIA], cx);
    let tops = |feed: &mut Feed| {
        let (name, pill) = (feed.bounds("activity-name"), feed.bounds("activity-live"));
        (name.unwrap(), pill.unwrap())
    };
    let (name, pill) = tops(&mut feed);
    assert!(pill.left() >= name.right() && pill.top() < name.bottom());
    feed.resize(290.0, 600.0);
    let (name, pill) = tops(&mut feed);
    assert!(pill.top() > name.bottom() && name.size.width >= px(100.0));
    feed.assert_measured();
}

#[gpui::test]
fn a_scoreboard_has_four_rows_until_it_is_opened(cx: &mut TestAppContext) {
    let scores = [(1, -5), (2, 10), (3, 7), (4, 0), (5, 3), (6, -20)];
    let mut feed = ended(over(&[1, 2, 3, 4, 5, 6], &scores), cx);
    assert!(feed.shows("activity-ended") && feed.shows("activity-trophy"));
    assert!(!feed.shows("activity-room") && !feed.shows("activity-label"));
    let shown = |feed: &mut Feed| {
        let mut rows: Vec<(f32, u64)> = (1..=6)
            .filter_map(|id| {
                let row = feed.bounds(&format!("activity-score-{id}"))?;
                Some((row.top().into(), id))
            })
            .collect();
        rows.sort_by(|a, b| a.0.total_cmp(&b.0));
        rows.into_iter().map(|(_, id)| id).collect::<Vec<_>>()
    };
    assert_eq!(shown(&mut feed), [2, 3, 5, 4]);
    let closed = feed.height(SELECTOR);
    feed.click("activity-scores", MouseButton::Left);
    assert_eq!(shown(&mut feed), [2, 3, 5, 4, 1, 6]);
    assert_eq!(feed.height(SELECTOR), closed + 2.0 * (24.0 + 6.0));
    feed.assert_measured();
    feed.click("activity-scores", MouseButton::Left);
    assert_eq!(shown(&mut feed), [2, 3, 5, 4]);
    assert_eq!(feed.height(SELECTOR), closed);
    feed.assert_measured();
}

#[gpui::test]
fn a_short_scoreboard_cannot_be_opened_and_a_tie_has_no_winner(cx: &mut TestAppContext) {
    let mut feed = ended(over(&[1, 2], &[(1, 4), (2, 4)]), cx);
    assert!(feed.shows("activity-score-1") && feed.shows("activity-score-2"));
    assert!(!feed.shows("activity-scores") && !feed.shows("activity-trophy"));
}

#[gpui::test]
fn a_room_without_scores_ends_with_its_people(cx: &mut TestAppContext) {
    let mut feed = live(&[MIA, ANA], cx);
    feed.card_ends(over(&[MIA, ANA, ME, 4], &[]));
    assert!(feed.shows("activity-ended") && !feed.shows("activity-live"));
    assert!(feed.shows("activity-label") && feed.shows("activity-more"));
    assert!(!feed.shows("activity-room"));
    feed.assert_measured();
}

#[gpui::test]
fn the_clock_goes_on_only_for_an_open_card_that_is_seen(cx: &mut TestAppContext) {
    let minute = Duration::from_secs(60);
    let mut history = vec![card(None)];
    history[0].id = 900.into();
    history.extend(messages(1000, 1040));
    let mut feed = Feed::filled(history, Some(1040), cx);
    feed.activities(true);
    feed.room_opens(&[MIA]);
    // At the foot of the chat the card is far above.
    feed.passes(minute);
    assert_eq!(feed.seconds(), 0);
    feed.scroll_far(20_000.0, true);
    assert!(feed.shows("activity-live"));
    let before = feed.seconds();
    for _ in 0..5 {
        feed.passes(Duration::from_secs(1));
    }
    assert_eq!(feed.seconds() - before, 5);

    feed.scroll_far(-20_000.0, true);
    // The second that was under way.
    feed.passes(minute);
    let before = feed.seconds();
    feed.passes(minute);
    assert_eq!(feed.seconds(), before);
}

#[gpui::test]
fn the_clock_stands_once_the_room_is_over(cx: &mut TestAppContext) {
    let minute = Duration::from_secs(60);
    let mut feed = live(&[MIA], cx);
    feed.passes(minute);
    assert!(feed.seconds() > 0);
    feed.card_ends(over(&[MIA], &[]));
    feed.passes(minute);
    let before = feed.seconds();
    feed.passes(minute);
    assert_eq!(feed.seconds(), before);
}

#[gpui::test]
fn what_changes_on_a_card_moves_and_what_was_there_stands(cx: &mut TestAppContext) {
    let mut feed = live(&[MIA], cx);
    feed.cx
        .update(|_, cx| set_motion(MotionSwitches::ALL_ON, cx));
    feed.passes(Duration::from_secs(2));
    let moving = |feed: &Feed| feed.see(|feed| feed.activities.moving(&CARD.into()));
    let stands = (false, false, Vec::new());
    assert_eq!(moving(&feed), stands);

    feed.room_is(&[MIA, ANA], None);
    assert_eq!(moving(&feed), (false, false, vec![ANA.into()]));

    feed.card_ends(over(&[MIA, ANA], &[]));
    assert_eq!(moving(&feed), (true, true, Vec::new()));
    // Each frame asks for the next one until all of it stands.
    for _ in 0..30 {
        feed.passes(Duration::from_millis(16));
        feed.feed.update(feed.cx, |_, cx| cx.notify());
    }
    feed.cx.run_until_parked();
    assert_eq!(moving(&feed), stands);
}

#[test]
fn the_time_a_room_is_open_reads_like_that_of_a_call() {
    use crate::views::activity_card::elapsed_text;
    let after = |seconds: u64| elapsed_text(NOW, NOW + seconds * 1000);
    assert_eq!(after(0), "0:00");
    assert_eq!(after(59), "0:59");
    assert_eq!(after(252), "4:12");
    assert_eq!(after(3_872), "1:04:32");
    // The server's clock is ahead of ours.
    assert_eq!(elapsed_text(NOW + 3_000, NOW), "0:00");

    use super::super::activities::to_next_second;
    let left = |now| to_next_second(NOW, now).as_millis();
    assert_eq!([left(NOW), left(NOW + 1), left(NOW + 1999)], [1000, 999, 1]);
    assert_eq!(left(NOW - 500), 1000);
}

// ── A video ────────────────────────────────────────────────────────────────

fn video(id: u64) -> Message {
    let embed = Embed {
        title: Some("How a mast is put up".into()),
        description: None,
        url: Some("https://youtu.be/aB3_xY-9kLm".into()),
        image: None,
        thumbnail: None,
        video: None,
    };
    Message {
        embeds: vec![embed],
        ..message(id, MIA, "look")
    }
}

fn key(id: u64) -> EmbedKey {
    EmbedKey {
        channel: GENERAL.into(),
        message: id.into(),
        index: 0,
    }
}

impl Feed<'_> {
    /// The server has Watch Together, which it says in answer to the model.
    fn has_watch_together(&mut self) {
        self.activities(true);
        self.store.update(self.cx, |store, cx| {
            let asked = store.outcomes.iter().flat_map(|out| &out.activities);
            let mut asked = asked.filter_map(|(_, effect)| match effect {
                ActivityEffect::LoadCatalogue { req_id } => Some(*req_id),
                _ => None,
            });
            let event = ActivityEvent::Catalogue {
                req_id: asked.next_back().expect("it asks what there is"),
                result: Ok(vec![ActivityCatalogItem {
                    id: WATCH_TOGETHER.into(),
                    name: "Watch Together".into(),
                    min_clients: 1,
                    max_clients: 0,
                }]),
            };
            let outcome = store.model.activity_event(1, event, Instant::now());
            cx.emit(ModelChanged(outcome.changed));
            store.outcomes.push(outcome);
        });
        self.cx.run_until_parked();
    }
}

#[gpui::test]
fn a_video_can_be_watched_together_where_the_server_has_that(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(vec![video(CARD)], Some(CARD), cx);
    assert!(feed.shows("embed-play") && !feed.shows("embed-watch"));
    let before = feed.height("embed-1010-0");
    feed.has_watch_together();
    assert_eq!(feed.height("embed-1010-0"), before + 8.0 + 25.0);
    feed.assert_measured();
    feed.about_activities();
    feed.click("embed-watch", MouseButton::Left);
    let watch = format!("{:?}", ActivityAction::WatchTogether(key(CARD)));
    assert_eq!(feed.about_activities(), [watch]);
    // It is on its way: a second press asks for nothing.
    feed.click("embed-watch", MouseButton::Left);
    assert!(feed.about_activities().is_empty());
}

#[gpui::test]
fn a_video_plays_in_its_card_and_only_there(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(vec![video(1009), video(CARD)], Some(CARD), cx);
    feed.about_activities();
    feed.act(Action::Activity(ActivityAction::PlayInline {
        pane: feed.see(|feed| feed.pane),
        embed: key(CARD),
    }));
    let player = feed.bounds("embed-player").expect("the player's frame");
    let card = feed.bounds("embed-1010-0").unwrap();
    assert!(player.is_contained_within(&card));
    let ratio = f32::from(player.size.width) / f32::from(player.size.height);
    assert!((ratio - 16.0 / 9.0).abs() < 0.02, "{ratio}");
    assert!(feed.shows("embed-play"), "the other video has its picture");
    assert!(
        !feed.shows("embed-player-controls"),
        "controls are not mounted until the player is hovered"
    );
    feed.assert_measured();
    feed.cx
        .simulate_mouse_move(player.center(), None, gpui::Modifiers::default());
    feed.cx.run_until_parked();
    assert!(feed.shows("embed-player-controls"));
    feed.click("player-close", MouseButton::Left);
    assert!(!feed.shows("embed-player"));
    assert!(feed.model(|m| m.activities.inline().is_none()));
    feed.assert_measured();
}

#[gpui::test]
fn a_video_that_plays_can_fill_the_window_or_have_one_of_its_own(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(vec![video(CARD)], Some(CARD), cx);
    let height = feed.height("embed-1010-0");
    feed.act(Action::Activity(ActivityAction::PlayInline {
        pane: feed.see(|feed| feed.pane),
        embed: key(CARD),
    }));
    feed.about_activities();
    let player = feed.bounds("embed-player").expect("the player's frame");
    feed.cx
        .simulate_mouse_move(player.center(), None, gpui::Modifiers::default());
    feed.cx.run_until_parked();
    feed.click("player-fullscreen", MouseButton::Left);
    assert!(feed.model(|m| m.activity_covers_window()));
    let filled = format!(
        "{:?}",
        ActivityAction::ToggleFullscreen(FullscreenTarget::InlineYouTube)
    );
    assert_eq!(feed.about_activities(), [filled]);
    feed.click("player-pop-out", MouseButton::Left);
    assert!(feed.model(|m| m.activities.inline().is_none() && m.activities.popouts().len() == 1));
    assert!(feed.shows("embed-play"), "the card has its picture again");
    assert_eq!(feed.height("embed-1010-0"), height);
}

#[gpui::test]
fn inline_player_scales_within_narrow_pane_without_overflow(cx: &mut TestAppContext) {
    let mut feed = Feed::filled(vec![video(CARD)], Some(CARD), cx);
    feed.room.update(feed.cx, |room, cx| {
        room.size = gpui::size(gpui::px(280.0), gpui::px(600.0));
        cx.notify();
    });
    feed.cx.run_until_parked();
    feed.act(Action::Activity(ActivityAction::PlayInline {
        pane: feed.see(|feed| feed.pane),
        embed: key(CARD),
    }));
    let player = feed.bounds("embed-player").expect("the player's frame");
    let picture = feed.bounds("player-picture").expect("the player's picture");
    assert!(
        player.size.width < gpui::px(280.0),
        "narrow pane shrinks player: {player:?}"
    );
    assert_eq!(
        picture, player,
        "picture {picture:?} must scale proportionally to fit player {player:?}"
    );
}

#[gpui::test]
fn only_a_room_that_is_over_has_a_line_under_its_name(cx: &mut TestAppContext) {
    // Who started an open room and when is in the message's own header, so the card does not say it
    // again; once the room is over the line says when it ran and for how long.
    let mut feed = live(&[MIA], cx);
    assert!(feed.shows("activity-name"));
    assert!(!feed.shows("activity-meta"));

    let mut feed = ended(over(&[MIA], &[]), cx);
    assert!(feed.shows("activity-meta"));
}
