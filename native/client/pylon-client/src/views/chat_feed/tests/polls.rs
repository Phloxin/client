//! Polls and link previews in the feed: what each control of a card sends, that a card fits its pane,
//! and that what is read stays in its place when a card changes its height.

use pylon_chat_api::{Embed, EmbedMedia, Poll, PollAnswer, PollAsk, PollOption, ServerLimits};
use pylon_client_state::{
    ConfirmAction, FileAction,
    polls::{EmojiFor, PollAction},
};

use super::*;
use crate::{
    app::{PictureKey, PictureState},
    views::attachment_inline::attachments::{
        calls::recorder::Recorder,
        tests::{calls, have, refused, shown},
    },
};

const HOUR: u64 = 60 * MINUTE;
const OPTIONS: [&str; 3] = ["Friday", "Saturday", "Sunday"];

/// An open poll of three options. mia, ana and ben voted for the first, we for none.
fn poll() -> Poll {
    let option = |(n, text): (u64, &str)| PollOption {
        id: (n + 1).into(),
        text: text.into(),
        emoji: None,
        by: Some(ME.into()),
        custom: false,
        count: if n == 0 { 3 } else { 0 },
        preview: if n == 0 {
            vec![MIA.into(), ANA.into(), 4.into()]
        } else {
            Vec::new()
        },
    };
    Poll {
        generation: 1,
        question: "Which evening?".into(),
        answers: (0..).zip(OPTIONS).map(option).collect(),
        multi: false,
        custom: false,
        anonymous: false,
        voters: 3,
        expires_at_ms: NOW + 2 * HOUR,
        closed_at_ms: None,
        mine: Some(Vec::new()),
    }
}

fn asks(id: u64, author: u64, poll: Poll) -> Message {
    Message {
        kind: MessageKind::Interactable,
        label: Some(poll.question.clone()),
        poll: Some(Arc::new(poll)),
        ..message(id, author, "")
    }
}

/// A chat with this poll as its newest message, on a server that has polls.
fn with_poll(author: u64, poll: Poll, cx: &mut TestAppContext) -> Feed<'_> {
    cx.update(|cx| cx.set_global(Recorder::default()));
    let mut history = messages(1000, 1019);
    history.push(asks(1020, author, poll));
    let mut feed = Feed::filled(history, None, cx);
    feed.hear(ChatEvent::ServerLimits(ServerLimits {
        poll_question_chars: Some(300),
        poll_answer_chars: Some(20),
        poll_min_answers: Some(2),
        poll_max_answers: Some(5),
        poll_min_duration_ms: Some(MINUTE),
        poll_max_duration_ms: Some(30 * 24 * HOUR),
        ..ServerLimits::default()
    }));
    // The limits are there before any message is, elsewhere than here.
    feed.feed.update(feed.cx, |_, cx| cx.notify());
    feed.cx.run_until_parked();
    feed.requests();
    feed.asked.clear();
    feed
}

impl Feed<'_> {
    fn press(&mut self, selector: &str) {
        self.click(selector, MouseButton::Left);
    }

    fn poll_keys(&mut self, keys: &str) {
        self.cx.simulate_keystrokes(keys);
        self.cx.run_until_parked();
    }

    fn types(&mut self, text: &str) {
        self.cx.simulate_input(text);
        self.cx.run_until_parked();
    }

    /// What was asked about polls since the last look.
    fn poll_asks(&mut self) -> Vec<(u64, PollAsk)> {
        self.requests();
        let asked = std::mem::take(&mut self.asked).into_iter();
        asked
            .filter_map(|command| match command {
                ChatCommand::Poll { req_id, ask, .. } => Some((req_id, ask)),
                _ => None,
            })
            .collect()
    }

    #[track_caller]
    fn one_ask(&mut self) -> (u64, PollAsk) {
        let mut asks = self.poll_asks();
        assert_eq!(asks.len(), 1, "{asks:?}");
        asks.remove(0)
    }

    fn poll_answers(&mut self, req_id: u64, result: Result<PollAnswer, RequestError>) {
        self.hear(ChatEvent::PollDone {
            req_id,
            channel: GENERAL.into(),
            message: 1020.into(),
            result,
        });
    }

    fn poll_actions(&mut self) -> Vec<PollAction> {
        self.store.update(self.cx, |store, _| {
            let actions = std::mem::take(&mut store.actions).into_iter();
            actions
                .filter_map(|action| match action {
                    Action::Poll(action) => Some(action),
                    _ => None,
                })
                .collect()
        })
    }

    fn row_height(&mut self, id: u64) -> f32 {
        f32::from(self.bounds(&format!("message-{id}")).unwrap().size.height)
    }
}

// ── Voting ─────────────────────────────────────────────────────────────────

#[gpui::test]
fn a_pressed_option_is_ours_at_once_and_counts_when_the_answer_is_here(cx: &mut TestAppContext) {
    let mut feed = with_poll(MIA, poll(), cx);
    assert!(feed.shows("poll-option-2") && feed.shows("poll-fill-2-0"));
    feed.press("poll-vote-2");
    assert!(feed.shows("poll-option-2-ours"), "before the server knows");
    assert!(feed.shows("poll-fill-2-0"), "the counts wait");
    let (req_id, ask) = feed.one_ask();
    assert_eq!(ask, PollAsk::Vote(2.into()));

    // Until the answer no other vote is sent.
    feed.press("poll-vote-3");
    assert!(feed.poll_asks().is_empty());

    let mut now = poll();
    now.generation = 2;
    now.voters = 4;
    now.answers[1].count = 1;
    now.answers[1].preview = vec![ME.into()];
    now.mine = Some(vec![2.into()]);
    feed.poll_answers(req_id, Ok(PollAnswer::Poll(now)));
    assert!(feed.shows("poll-option-2-ours") && feed.shows("poll-fill-2-25"));
    assert!(feed.shows("poll-fill-1-75"));

    // Pressed again it is taken back.
    feed.press("poll-vote-2");
    assert!(feed.shows("poll-option-2"));
    assert_eq!(feed.one_ask().1, PollAsk::Unvote(2.into()));
}

#[gpui::test]
fn a_refused_vote_goes_back_to_what_it_was(cx: &mut TestAppContext) {
    let mut feed = with_poll(MIA, poll(), cx);
    feed.press("poll-vote-3");
    let (req_id, _) = feed.one_ask();
    feed.poll_answers(req_id, Err(refused()));
    assert!(feed.shows("poll-option-3") && !feed.shows("poll-option-3-ours"));
}

#[gpui::test]
fn a_closed_poll_shows_who_won_and_takes_no_vote(cx: &mut TestAppContext) {
    let mut over = poll();
    over.closed_at_ms = Some(NOW - MINUTE);
    over.mine = Some(vec![1.into()]);
    over.custom = true;
    let mut feed = with_poll(ME, over, cx);
    assert!(feed.shows("poll-option-1-ours-won"));
    assert!(feed.shows("poll-option-2"));
    assert!(!feed.shows("poll-add-open"));
    feed.press("poll-vote-2");
    assert!(feed.poll_actions().is_empty());
}

#[gpui::test]
fn the_countdown_warns_in_the_last_minutes(cx: &mut TestAppContext) {
    let feed = &mut with_poll(MIA, poll(), cx);
    assert!(feed.shows("poll-status"));
    let mut soon = poll();
    soon.generation = 2;
    soon.expires_at_ms = NOW + 3 * MINUTE;
    let before = feed.bounds("poll-status").unwrap().size.width;
    feed.hear(ChatEvent::PollChanged {
        channel: GENERAL.into(),
        message: 1020.into(),
        poll: soon,
    });
    // "Closes in 3 m" is shorter than "Closes in 2 h".
    assert!(feed.bounds("poll-status").unwrap().size.width <= before);
    let left = feed.model(|m| {
        m.poll_time_left(&GENERAL.into(), &1020.into(), Instant::now())
            .unwrap()
    });
    assert!(left.ends_soon);
}

#[gpui::test]
fn a_poll_without_its_data_is_a_quiet_line(cx: &mut TestAppContext) {
    let mut gone = asks(1020, MIA, poll());
    gone.poll = None;
    let mut history = messages(1000, 1019);
    history.push(gone);
    let mut feed = Feed::filled(history, None, cx);
    assert!(feed.shows("message-1020-poll") && !feed.shows("poll-footer"));
}

// ── Options that people add ────────────────────────────────────────────────

fn open_to_all() -> Poll {
    Poll {
        custom: true,
        ..poll()
    }
}

#[gpui::test]
fn an_option_is_added_with_enter_and_the_field_folds_back(cx: &mut TestAppContext) {
    let mut feed = with_poll(MIA, open_to_all(), cx);
    let before = feed.row_height(1020);
    feed.press("poll-add-open");
    assert!(feed.shows("poll-add-help"));
    let open = feed.row_height(1020);
    assert!(open > before, "{open} {before}");
    assert_eq!(feed.below(), 0.0, "at the foot it stays there");
    // It has the keyboard. Nothing is sent while it is empty.
    feed.poll_keys("enter");
    assert!(feed.poll_asks().is_empty());
    feed.types("friday");
    feed.poll_keys("enter");
    assert!(feed.shows("poll-add-error") && feed.poll_asks().is_empty());
    feed.types(" night");
    assert!(
        feed.shows("poll-add-help"),
        "a change takes the mistake away"
    );
    feed.poll_keys("enter");
    let (req_id, ask) = feed.one_ask();
    let added = PollAsk::Add {
        text: "friday night".into(),
        emoji: None,
    };
    assert_eq!(ask, added);
    // On its way it takes nothing more.
    feed.types("x");
    let text = feed.model(|m| m.polls.add_option.as_ref().unwrap().text.clone());
    assert_eq!(text, "friday night");

    let mut now = open_to_all();
    now.generation = 2;
    now.answers.push(PollOption {
        id: 9.into(),
        text: "friday night".into(),
        emoji: None,
        by: Some(ME.into()),
        custom: true,
        count: 1,
        preview: vec![ME.into()],
    });
    now.voters = 4;
    now.mine = Some(vec![9.into()]);
    feed.poll_answers(req_id, Ok(PollAnswer::Poll(now)));
    assert!(feed.shows("poll-option-9-ours") && feed.shows("poll-add-open"));
    // Ready for another: its button has the keyboard.
    let again = feed.see(|f| f.held_for_card(&1020.into(), 98.0).again);
    let again = again.expect("the button was given it");
    assert!(feed.cx.update(|window, _| again.is_focused(window)));
}

#[gpui::test]
fn escape_and_leaving_it_empty_close_the_field_and_a_text_keeps_it(cx: &mut TestAppContext) {
    let mut feed = with_poll(MIA, open_to_all(), cx);
    // Only an active window tells who loses the keyboard.
    feed.cx.update(|window, _| window.activate_window());
    let before = feed.row_height(1020);
    feed.press("poll-add-open");
    feed.types("half");
    feed.poll_keys("escape");
    assert!(feed.shows("poll-add-open"));
    assert_eq!(feed.row_height(1020), before);

    feed.press("poll-add-open");
    feed.cx.update(|window, cx| window.blur(cx));
    feed.cx.run_until_parked();
    assert!(!feed.shows("poll-add-row"));

    feed.press("poll-add-open");
    feed.types("half");
    feed.cx.update(|window, cx| window.blur(cx));
    feed.cx.run_until_parked();
    assert!(feed.shows("poll-add-row"));
}

#[gpui::test]
fn what_is_read_stays_when_the_field_opens_and_closes_above_it(cx: &mut TestAppContext) {
    let mut history = messages(1000, 1019);
    history.push(asks(1020, MIA, open_to_all()));
    history.extend(messages(1021, 1060));
    let mut feed = Feed::filled(history, None, cx);
    feed.hear(ChatEvent::ServerLimits(ServerLimits {
        poll_question_chars: Some(300),
        poll_answer_chars: Some(20),
        poll_min_answers: Some(2),
        poll_max_answers: Some(5),
        poll_min_duration_ms: Some(MINUTE),
        poll_max_duration_ms: Some(30 * 24 * HOUR),
        ..ServerLimits::default()
    }));
    // Up to where the card is just out of sight.
    while feed.top_of(1021).is_none_or(|top| top < -30.0) {
        feed.scroll(20.0);
    }
    assert!(feed.top_of(1021).unwrap() < 0.0);
    let eye = feed.eye();
    let above = feed.see(|f| f32::from(f.place.above()));
    let pane = feed.model(|m| m.chat.layout.active_pane_id());
    feed.act(Action::Poll(PollAction::OpenAddOption {
        pane,
        channel: GENERAL.into(),
        message: 1020.into(),
    }));
    feed.assert_still(eye);
    let grown = feed.see(|f| f32::from(f.place.above())) - above;
    assert!(grown > 10.0, "{grown}");
    feed.act(Action::Poll(PollAction::CancelAddOption));
    feed.assert_still(eye);
    let left = feed.see(|f| f32::from(f.place.above())) - above;
    assert!(left.abs() < 1.0, "{left}");
}

#[gpui::test]
fn the_emoji_button_of_the_field_asks_for_the_picker(cx: &mut TestAppContext) {
    let mut feed = with_poll(MIA, open_to_all(), cx);
    feed.press("poll-add-open");
    feed.press("poll-add-emoji");
    assert_eq!(feed.model(|m| m.polls.picking), Some(EmojiFor::Added));
    assert!(feed.shows("poll-add-row"), "it stays open, empty as it is");
}

#[gpui::test]
fn only_an_added_option_of_our_poll_can_be_taken_out(cx: &mut TestAppContext) {
    let mut added = open_to_all();
    added.answers[2].custom = true;
    added.answers[2].by = Some(ANA.into());
    let mut feed = with_poll(ME, added.clone(), cx);
    assert!(!feed.shows("poll-remove-1") && !feed.shows("poll-remove-2"));
    // The bin comes up under the pointer.
    let bin = feed.bounds("poll-remove-3").unwrap().center();
    feed.cx.simulate_mouse_move(bin, None, Modifiers::default());
    feed.cx.run_until_parked();
    feed.press("poll-remove-3");
    let asked = feed.model(|m| m.ui.confirm.clone()).expect("a question");
    assert!(matches!(
        asked.action,
        ConfirmAction::RemovePollOption { answer, .. } if answer == 3.into()
    ));
}

#[gpui::test]
fn an_added_option_of_somebody_elses_poll_has_no_bin(cx: &mut TestAppContext) {
    let mut added = open_to_all();
    added.answers[2].custom = true;
    let mut feed = with_poll(MIA, added, cx);
    assert!(feed.shows("poll-option-3") && !feed.shows("poll-remove-3"));
}

// ── Who voted ──────────────────────────────────────────────────────────────

fn voters(ids: std::ops::Range<u64>) -> Result<PollAnswer, RequestError> {
    Ok(PollAnswer::Voters(ids.map(Into::into).collect()))
}

#[gpui::test]
fn the_count_lists_who_voted_and_a_second_press_escape_or_the_wheel_closes_it(
    cx: &mut TestAppContext,
) {
    let mut feed = with_poll(MIA, poll(), cx);
    feed.press("poll-result-1");
    let (req_id, ask) = feed.one_ask();
    let first = PollAsk::Voters {
        answer: 1.into(),
        after: None,
    };
    assert_eq!(ask, first);
    let list = feed.bounds("poll-voters").expect("the list");
    let button = feed.bounds("poll-result-1").unwrap();
    assert_eq!(list.size.width, px(240.0));
    assert!((list.right() - button.right()).abs() < px(1.0));
    assert!(list.top() >= button.bottom() || list.bottom() <= button.top());
    feed.poll_answers(req_id, voters(1..4));
    assert!(feed.shows("poll-voter-chris (you)") && feed.shows("poll-voter-mia"));

    feed.poll_keys("escape");
    assert!(!feed.shows("poll-voters"));
    feed.press("poll-result-1");
    assert!(feed.shows("poll-voters"));
    // What is behind the list hears nothing: a press beside it only closes it.
    feed.poll_actions();
    feed.press("poll-result-1");
    assert!(!feed.shows("poll-voters"));
    assert!(matches!(&feed.poll_actions()[..], [PollAction::HideVoters]));

    feed.press("poll-result-1");
    feed.scroll(40.0);
    assert!(!feed.shows("poll-voters"));
}

#[gpui::test]
fn the_list_of_voters_goes_when_the_messages_move_under_it(cx: &mut TestAppContext) {
    let mut feed = with_poll(MIA, poll(), cx);
    feed.press("poll-result-1");
    assert!(feed.shows("poll-voters"));
    feed.arrives(message(1021, MIA, "and another"));
    assert!(!feed.shows("poll-voters"));
}

#[gpui::test]
fn a_failed_page_of_voters_is_asked_for_again_and_the_next_one_near_the_end(
    cx: &mut TestAppContext,
) {
    let mut many = poll();
    many.answers[0].count = 120;
    many.voters = 120;
    let mut feed = with_poll(MIA, many, cx);
    feed.press("poll-result-1");
    let (req_id, _) = feed.one_ask();
    feed.poll_answers(req_id, Err(refused()));
    feed.press("poll-voters-retry");
    let (req_id, _) = feed.one_ask();
    feed.poll_answers(req_id, voters(100..150));
    let list = feed.bounds("poll-voters-list").unwrap();
    assert_eq!(list.size.height, px(176.0));
    assert!(feed.poll_asks().is_empty(), "its end is far");
    for _ in 0..2 {
        feed.cx.simulate_event(ScrollEvent {
            position: list.center(),
            delta: ScrollDelta::Pixels(point(px(0.0), px(-5000.0))),
            ..ScrollEvent::default()
        });
        feed.cx.run_until_parked();
    }
    assert!(feed.shows("poll-voters"), "its own wheel does not close it");
    let next = PollAsk::Voters {
        answer: 1.into(),
        after: Some(149.into()),
    };
    assert_eq!(feed.one_ask().1, next);
}

#[gpui::test]
fn an_anonymous_poll_lists_nobody(cx: &mut TestAppContext) {
    let mut secret = poll();
    secret.anonymous = true;
    secret.answers[0].preview.clear();
    let mut feed = with_poll(MIA, secret, cx);
    feed.press("poll-result-1");
    assert!(feed.poll_actions().is_empty() && !feed.shows("poll-voters"));
}

// ── In a narrow pane ───────────────────────────────────────────────────────

#[gpui::test]
fn a_card_fits_a_pane_of_480_400_and_320(cx: &mut TestAppContext) {
    let mut wide = open_to_all();
    wide.answers[1].text = "Saturday, but only when it does not rain, since the shed leaks".into();
    wide.answers[1].custom = true;
    wide.question = "Whichofthesewordsistoolongforasinglelineofanarrowpaneinachat?".into();
    let mut feed = with_poll(ME, wide, cx);
    for width in [800.0, 480.0, 400.0, 320.0] {
        feed.resize(width, 700.0);
        let card = feed.bounds("message-1020-poll").unwrap();
        let expected = (width - 98.0).min(480.0);
        assert_eq!(f32::from(card.size.width), expected);
        for part in [
            "poll-status",
            "poll-option-1",
            "poll-option-2",
            "poll-result-1",
            "poll-result-2",
            "poll-remove-2",
            "poll-add-open",
            "poll-footer",
        ] {
            let at = feed.bounds(part).unwrap();
            let inside = at.left() >= card.left() && at.right() <= card.right();
            assert!(inside && at.bottom() <= card.bottom(), "{part} at {width}");
        }
        let vote = feed.bounds("poll-vote-2").unwrap();
        let result = feed.bounds("poll-result-2").unwrap();
        if width > 320.0 {
            assert!(vote.right() <= result.left());
        } else {
            // Beside each other the words would have no room.
            assert!(vote.bottom() <= result.top());
        }
        // Never a column of single letters.
        assert!(vote.size.width > px(140.0), "{vote:?} at {width}");
    }
}

// ── Link previews ──────────────────────────────────────────────────────────

const PICTURE: &str = "https://example.org/a.png";

fn media(url: &str, size: Option<(u32, u32)>) -> Option<EmbedMedia> {
    Some(EmbedMedia {
        url: url.into(),
        width: size.map(|size| size.0),
        height: size.map(|size| size.1),
    })
}

fn preview(url: &str) -> Embed {
    Embed {
        title: Some("A page".into()),
        description: Some("About it.".into()),
        url: Some(url.into()),
        image: None,
        thumbnail: None,
        video: None,
    }
}

impl Feed<'_> {
    /// The server has looked at the links of a message.
    fn previews(&mut self, id: u64, embeds: Vec<Embed>) {
        let at = self.history.iter().position(|m| m.id == id.into()).unwrap();
        self.history[at].embeds = embeds;
        let message = self.history[at].clone();
        self.hear(ChatEvent::MessageUpdated {
            channel: GENERAL.into(),
            message,
        });
    }

    /// The program has a picture, or says that there is none, and draws the feed anew.
    fn picture_comes(&mut self, state: PictureState) {
        have(PictureKey::Boxed(PICTURE.into()), state, self.cx);
        self.feed.update(self.cx, |_, cx| cx.notify());
        self.cx.run_until_parked();
    }
}

fn with_links(cx: &mut TestAppContext) -> Feed<'_> {
    cx.update(|cx| cx.set_global(Recorder::default()));
    Feed::filled(messages(1000, 1060), None, cx)
}

#[gpui::test]
fn what_is_read_stays_when_a_preview_and_its_picture_arrive_above(cx: &mut TestAppContext) {
    let mut feed = with_links(cx);
    feed.scroll(700.0);
    let eye = feed.eye();
    // Just out of sight, where the list has measured the row already.
    let id = eye.0 - 4;
    assert!(feed.top_of(id).is_none_or(|top| top < -40.0));
    let above = |feed: &Feed| feed.see(|f| f32::from(f.place.above()));
    let at_first = above(&feed);
    feed.previews(
        id,
        vec![Embed {
            image: media(PICTURE, None),
            ..preview("https://example.org/")
        }],
    );
    feed.assert_still(eye);
    let with_card = above(&feed);
    assert!(with_card > at_first + 100.0, "{at_first} {with_card}");
    // Smaller than the room that was kept for it.
    feed.picture_comes(shown(100, 50));
    feed.assert_still(eye);
    let with_picture = above(&feed);
    assert!(
        with_picture < with_card - 100.0,
        "{with_card} {with_picture}"
    );
}

#[gpui::test]
fn a_picture_with_a_told_size_takes_no_other_room_when_it_comes(cx: &mut TestAppContext) {
    let mut feed = with_links(cx);
    feed.previews(
        1060,
        vec![Embed {
            image: media(PICTURE, Some((1000, 500))),
            ..preview("https://example.org/")
        }],
    );
    let room = feed.bounds("embed-media").unwrap();
    assert_eq!(room.size, size(px(428.0), px(214.0)));
    feed.picture_comes(shown(1000, 500));
    assert!(feed.shows("embed-picture-here"));
    assert_eq!(feed.bounds("embed-media").unwrap(), room);
}

#[gpui::test]
fn a_title_leads_to_its_page_and_a_picture_to_the_viewer(cx: &mut TestAppContext) {
    let mut feed = with_links(cx);
    feed.previews(
        1060,
        vec![
            preview("https://example.org/one"),
            Embed {
                thumbnail: media(PICTURE, Some((100, 100))),
                title: None,
                ..preview("https://example.org/two")
            },
        ],
    );
    assert!(feed.shows("embed-1060-0") && feed.shows("embed-1060-1"));
    feed.press("embed-title");
    assert_eq!(calls(feed.cx), ["open_link https://example.org/one"]);
    feed.press("embed-media");
    let opened = feed.store.read_with(feed.cx, |store, _| {
        let mut actions = store.actions.iter();
        actions.any(|action| {
            matches!(
                action,
                Action::Files(FileAction::OpenEmbed { embed: 1, .. })
            )
        })
    });
    assert!(opened && feed.model(|m| m.chat.viewer.is_some()));
}

#[gpui::test]
fn a_video_and_a_film_elsewhere_open_in_the_browser_and_ours_in_a_program(cx: &mut TestAppContext) {
    let mut feed = with_links(cx);
    let watch = "https://youtu.be/aB3_xY-9kLm";
    let film = |url: &str| Embed {
        video: media(url, Some((1280, 720))),
        ..preview("https://example.org/film")
    };
    for (embed, expected) in [
        (preview(watch), Some(format!("open_link {watch}"))),
        (
            film("https://example.org/a.mp4"),
            Some("open_link https://example.org/a.mp4".to_owned()),
        ),
        (
            film("/files/9/a.mp4"),
            (!crate::views::media::file_player_available())
                .then(|| format!("open_with_system {GENERAL} /files/9/a.mp4")),
        ),
    ] {
        feed.previews(1060, vec![embed]);
        if let Some(expected) = expected {
            assert!(feed.shows("embed-play"));
            feed.press("embed-media");
            assert_eq!(calls(feed.cx), [expected]);
            assert!(feed.model(|m| m.chat.viewer.is_none()));
        } else {
            assert!(feed.shows("embed-film-1060-0"));
        }
    }
}

#[gpui::test]
fn a_file_that_its_preview_shows_is_not_drawn_twice(cx: &mut TestAppContext) {
    let mut feed = with_links(cx);
    let at = feed.history.len() - 1;
    feed.history[at].attachments = vec![file(7), file(8)];
    feed.previews(1060, Vec::new());
    assert!(feed.shows("attachment"));
    feed.history[at].attachments = vec![file(7)];
    let film = Embed {
        video: media("/files/7", None),
        ..preview("https://example.org/")
    };
    feed.previews(1060, vec![film]);
    assert!(feed.shows("embed-1060-0") && !feed.shows("attachment"));
}

#[gpui::test]
fn a_preview_of_nothing_is_an_empty_box(cx: &mut TestAppContext) {
    let mut feed = with_links(cx);
    let nothing = Embed {
        title: None,
        description: None,
        url: None,
        ..preview("")
    };
    feed.previews(1060, vec![nothing]);
    let empty = feed.bounds("embed-1060-0").unwrap();
    assert_eq!(empty.size, size(px(460.0), px(22.0)));
    assert!(!feed.shows("embed-media"));
}
