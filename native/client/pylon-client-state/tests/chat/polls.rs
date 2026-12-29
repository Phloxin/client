//! Polls: the card in a chat, and the poll that is made in a composer.

use std::sync::Arc;
use std::time::Duration;

use pylon_call_api::{AccountState, ClientEvent};
use pylon_chat_api::{
    ChatCommand, ChatEvent, ClientId, Message, MessageKind, Poll, PollAnswer, PollAsk, PollOption,
    RequestError, ServerLimits,
};
use pylon_client_state::chat::desk::NewFile;
use pylon_client_state::chat::rows::{AddedBy, MessageBody, MessageRow, PollRow, Row};
use pylon_client_state::polls::{EmojiFor, PollAccess, PollEdit, PollField};
use pylon_client_state::{
    Action, Changed, ChatAction, DesktopRequest, OpenMenu, Outcome, PollAction, SettingsTab,
    TabAction,
};

use crate::support::*;

const HOUR: u64 = 3_600_000;

pub fn poll_limits() -> ServerLimits {
    ServerLimits {
        poll_question_chars: Some(20),
        poll_answer_chars: Some(10),
        poll_min_answers: Some(2),
        poll_max_answers: Some(3),
        poll_min_duration_ms: Some(60_000),
        poll_max_duration_ms: Some(14 * 24 * HOUR),
        ..limits()
    }
}

pub fn option(n: u64, text: &str, count: u32) -> PollOption {
    PollOption {
        id: id(n),
        text: text.into(),
        emoji: None,
        by: Some(id(MIA)),
        custom: false,
        count,
        preview: Vec::new(),
    }
}

/// A poll of two options that goes on for two hours.
pub fn poll(generation: u64) -> Poll {
    Poll {
        generation,
        question: "Lunch?".into(),
        answers: vec![option(1, "Pizza", 0), option(2, "Soup", 0)],
        multi: false,
        custom: false,
        anonymous: false,
        voters: 0,
        expires_at_ms: START_MS + 2 * HOUR,
        closed_at_ms: None,
        mine: None,
    }
}

pub fn poll_message(channel: u64, n: u64, author: u64, poll: Poll) -> Message {
    Message {
        label: Some(poll.question.clone()),
        poll: Some(Arc::new(poll)),
        content: String::new(),
        ..of_kind(MessageKind::Interactable, channel, n, author)
    }
}

fn connected() -> Desk {
    let mut desk = Desk::connected();
    desk.chat(ChatEvent::ServerLimits(poll_limits()));
    desk
}

/// A chat with this poll as message 10, by Mia.
pub fn with_poll(poll: Poll) -> Desk {
    by(MIA, poll)
}

fn by(author: u64, poll: Poll) -> Desk {
    let mut desk = connected();
    desk.ready(&[(GENERAL, Some(11), Some(11))]);
    let polled = poll_message(GENERAL, 10, author, poll);
    desk.open_with(GENERAL, vec![polled, message(GENERAL, 11, MIA)]);
    desk.at_bottom(GENERAL);
    desk
}

fn act(desk: &mut Desk, action: PollAction) -> Outcome {
    desk.act(Action::Poll(action))
}

fn row(desk: &mut Desk, n: u64) -> MessageRow {
    let (pane, now) = (desk.pane(), desk.now);
    desk.model.update_rows(pane, &id(GENERAL), now);
    let rows = desk.model.rows(pane, &id(GENERAL)).iter();
    let mut rows = rows.filter_map(Row::message);
    rows.find(|row| row.id == id(n)).expect("the row").clone()
}

fn card(desk: &mut Desk) -> PollRow {
    row(desk, 10).poll.expect("a card")
}

/// Which options are marked as ours.
fn mine(desk: &mut Desk) -> Vec<u64> {
    let options = card(desk).options.into_iter().filter(|o| o.mine);
    options.filter_map(|o| o.id.as_u64()).collect()
}

fn changed(desk: &mut Desk, poll: Poll) -> Outcome {
    desk.chat(ChatEvent::PollChanged {
        channel: id(GENERAL),
        message: id(10),
        poll,
    })
}

fn vote(desk: &mut Desk, answer: u64) -> Outcome {
    act(
        desk,
        PollAction::Vote {
            channel: id(GENERAL),
            message: id(10),
            answer: id(answer),
        },
    )
}

fn unvote(desk: &mut Desk, answer: u64) -> Outcome {
    act(
        desk,
        PollAction::Unvote {
            channel: id(GENERAL),
            message: id(10),
            answer: id(answer),
        },
    )
}

/// The one thing asked of a poll.
fn poll_ask(desk: &Desk, out: &Outcome) -> (u64, PollAsk) {
    let mut asks = asked(desk, out).into_iter().filter_map(|c| match c {
        ChatCommand::Poll { req_id, ask, .. } => Some((req_id, ask)),
        _ => None,
    });
    let ask = asks.next().expect("something was asked of the poll");
    assert_eq!(asks.next(), None);
    ask
}

fn answered(desk: &mut Desk, req_id: u64, result: Result<PollAnswer, RequestError>) -> Outcome {
    desk.chat(ChatEvent::PollDone {
        req_id,
        channel: id(GENERAL),
        message: id(10),
        result,
    })
}

fn lost() -> RequestError {
    RequestError::NoAnswer("no answer".into())
}

fn voted(generation: u64, mine: &[u64], counts: [u32; 2]) -> Poll {
    let mut poll = poll(generation);
    poll.answers[0].count = counts[0];
    poll.answers[1].count = counts[1];
    poll.voters = counts[0] + counts[1];
    poll.mine = Some(mine.iter().copied().map(id).collect());
    poll
}

// ── The card ───────────────────────────────────────────────────────────────

#[test]
fn a_card_has_what_is_drawn_of_an_open_poll() {
    let mut full = voted(1, &[2], [1, 2]);
    full.multi = true;
    full.custom = true;
    full.answers[1].preview = [MIA, ANA, BEN, ME, 9, 8].map(id).to_vec();
    full.answers.push(PollOption {
        custom: true,
        by: None,
        emoji: Some("🍣".into()),
        ..option(3, "Sushi", 0)
    });
    let mut desk = with_poll(full);
    let row = row(&mut desk, 10);
    assert!(matches!(row.body, MessageBody::Poll { .. }));
    let card = row.poll.expect("a card");
    assert_eq!(
        (&*card.question, &*card.hint, &*card.footer),
        ("Lunch?", "Select one or more", "3 voters")
    );
    assert!(!card.closed && card.multi && card.custom && !card.anonymous && !card.tie);
    let [pizza, soup, sushi] = &card.options[..] else {
        panic!("{card:?}");
    };
    assert_eq!(
        (pizza.percent, pizza.mine, pizza.listable),
        (33, false, true)
    );
    assert_eq!((soup.percent, soup.mine, soup.winner), (67, true, false));
    assert_eq!(soup.pictures.len(), 5);
    assert_eq!(soup.label, "2 votes, 67 percent. Show who voted");
    assert_eq!(sushi.added, Some(AddedBy(None)));
    assert_eq!(
        (sushi.emoji.as_deref(), sushi.listable),
        (Some("🍣"), false)
    );
}

#[test]
fn an_anonymous_poll_shows_nobody_and_lists_nobody() {
    let mut anonymous = voted(1, &[], [2, 0]);
    anonymous.anonymous = true;
    let mut desk = with_poll(anonymous);
    let card = card(&mut desk);
    assert!(
        card.options
            .iter()
            .all(|o| !o.listable && o.pictures.is_empty())
    );
    let out = show_voters(&mut desk, 1);
    assert!(out.chat.is_empty() && desk.model.polls.voters.is_none());
}

#[test]
fn a_message_without_its_poll_has_no_card_until_news_of_the_poll_comes() {
    let mut desk = connected();
    let bare = of_kind(MessageKind::Interactable, GENERAL, 10, MIA);
    desk.open_with(GENERAL, vec![bare]);
    let row_before = row(&mut desk, 10);
    assert!(row_before.poll.is_none());
    assert!(matches!(row_before.body, MessageBody::Poll { .. }));
    changed(&mut desk, poll(3));
    assert_eq!(card(&mut desk).question, "Lunch?");
}

#[test]
fn an_interactable_that_is_no_poll_is_an_unknown_message_everywhere() {
    let mut desk = connected();
    let mut quiz = of_kind(MessageKind::Interactable, MIA_DM, 20, MIA);
    quiz.other_interactable = true;
    quiz.content = String::new();
    let out = desk.arrives(quiz.clone());
    // It is still a message of a DM for the inbox, and raises no notification.
    assert!(popups(&out).is_empty());
    let alerts = desk.model.chat.inbox.alerts();
    assert_eq!(alerts[0].text, "Mia sent you a direct message");

    quiz.channel_id = id(GENERAL);
    quiz.id = id(10);
    desk.open_with(GENERAL, vec![quiz]);
    assert_eq!(row(&mut desk, 10).body, MessageBody::Unsupported);
    assert!(row(&mut desk, 10).poll.is_none());
}

#[test]
fn a_page_read_before_a_change_does_not_undo_it() {
    let mut desk = with_poll(voted(5, &[1], [1, 0]));
    changed(&mut desk, voted(9, &[2], [4, 1]));
    let out = desk.chat(ChatEvent::ReadyChat {
        was_resync: true,
        read_states: Default::default(),
        channel_last_message: Default::default(),
        extras: Default::default(),
        rooms: Vec::new(),
        server_clock_offset_ms: None,
    });
    let stale = poll_message(GENERAL, 10, MIA, voted(7, &[], [2, 0]));
    desk.answer_latest(GENERAL, vec![stale, message(GENERAL, 12, MIA)], &out.chat);
    assert_eq!(card(&mut desk).footer, "5 voters");
    assert_eq!(mine(&mut desk), [2]);
}

#[test]
fn a_newer_page_wins_and_keeps_our_votes_when_it_does_not_name_them() {
    let mut desk = with_poll(voted(5, &[1], [1, 0]));
    let mut newer = voted(10, &[], [6, 0]);
    newer.mine = None;
    let out = desk.ready_with(&[(GENERAL, Some(11), Some(11))], true, None);
    desk.answer_latest(
        GENERAL,
        vec![poll_message(GENERAL, 10, MIA, newer)],
        &out.chat,
    );
    assert_eq!(card(&mut desk).footer, "6 voters");
    assert_eq!(mine(&mut desk), [1]);
}

#[test]
fn an_updated_message_without_its_poll_keeps_the_one_held() {
    let mut desk = with_poll(voted(5, &[1], [1, 0]));
    let mut bare = of_kind(MessageKind::Interactable, GENERAL, 10, MIA);
    bare.content = "x".into();
    desk.chat(ChatEvent::MessageUpdated {
        channel: id(GENERAL),
        message: bare,
    });
    assert_eq!(card(&mut desk).footer, "1 voter");
}

#[test]
fn news_of_a_poll_changes_its_row_alone_and_old_news_changes_nothing() {
    let mut desk = with_poll(poll(5));
    let other = row(&mut desk, 11);
    let out = changed(&mut desk, voted(6, &[], [1, 0]));
    assert_eq!(out.changed, Changed::CHAT_FEED);
    assert_eq!(card(&mut desk).footer, "1 voter");
    assert_eq!(row(&mut desk, 11), other);
    for old in [5, 6] {
        let out = changed(&mut desk, voted(old, &[2], [0, 9]));
        // Our own votes of generation 6 were said with it.
        assert_eq!(out.changed, Changed::EMPTY, "generation {old}");
    }
}

#[test]
fn votes_from_another_device_show_by_their_own_generation() {
    let mut desk = with_poll(voted(5, &[1], [1, 0]));
    let told = |desk: &mut Desk, generation, answer| {
        desk.chat(ChatEvent::PollMine {
            channel: id(GENERAL),
            message: id(10),
            generation,
            answers: vec![id(answer)],
        });
    };
    told(&mut desk, 5, 2);
    assert_eq!(mine(&mut desk), [1]);
    told(&mut desk, 6, 2);
    assert_eq!(mine(&mut desk), [2]);
}

#[test]
fn a_vote_shows_at_once_and_its_count_with_the_answer() {
    let mut desk = with_poll(voted(1, &[1], [1, 0]));
    let out = vote(&mut desk, 2);
    assert_eq!(out.changed, Changed::CHAT_FEED);
    let (req_id, ask) = poll_ask(&desk, &out);
    assert_eq!(ask, PollAsk::Vote(id(2)));
    // Where one option may be picked, the new vote takes the place of the old one.
    assert_eq!(mine(&mut desk), [2]);
    assert_eq!(card(&mut desk).options[1].count, 0);
    // One at a time.
    assert!(desk.model.polls.is_voting(&id(10)));
    assert!(vote(&mut desk, 1).chat.is_empty());

    answered(
        &mut desk,
        req_id,
        Ok(PollAnswer::Poll(voted(2, &[2], [0, 1]))),
    );
    assert_eq!(mine(&mut desk), [2]);
    assert_eq!(card(&mut desk).options[1].count, 1);
    assert!(!desk.model.polls.is_voting(&id(10)));
}

#[test]
fn a_refused_vote_goes_back_to_what_the_server_has() {
    let mut desk = with_poll(voted(1, &[1], [1, 0]));
    let out = vote(&mut desk, 2);
    let (req_id, _) = poll_ask(&desk, &out);
    answered(&mut desk, req_id, Err(refused(403, "")));
    assert_eq!(mine(&mut desk), [1]);
    assert_eq!(notices(&desk), ["Couldn't vote: refused with 403"]);
}

#[test]
fn an_answer_that_is_older_than_what_came_meanwhile_does_not_win() {
    let mut desk = with_poll(poll(1));
    let out = vote(&mut desk, 1);
    let (req_id, _) = poll_ask(&desk, &out);
    let mut newer = voted(4, &[], [5, 0]);
    newer.mine = None;
    changed(&mut desk, newer);
    answered(
        &mut desk,
        req_id,
        Ok(PollAnswer::Poll(voted(2, &[1], [1, 0]))),
    );
    assert_eq!(card(&mut desk).footer, "5 voters");
    assert_eq!(mine(&mut desk), [1]);
}

#[test]
fn several_votes_add_up_where_several_may_be_picked_and_are_taken_back_one_by_one() {
    let mut several = voted(1, &[1], [1, 0]);
    several.multi = true;
    let mut desk = with_poll(several.clone());
    let out = vote(&mut desk, 2);
    assert_eq!(mine(&mut desk), [1, 2]);
    let (req_id, _) = poll_ask(&desk, &out);
    several.generation = 2;
    several.mine = Some(vec![id(1), id(2)]);
    answered(&mut desk, req_id, Ok(PollAnswer::Poll(several)));
    let out = unvote(&mut desk, 1);
    assert_eq!(poll_ask(&desk, &out).1, PollAsk::Unvote(id(1)));
    assert_eq!(mine(&mut desk), [2]);
}

#[test]
fn what_changes_nothing_is_not_asked() {
    let mut desk = with_poll(voted(1, &[1], [1, 0]));
    assert!(vote(&mut desk, 1).chat.is_empty());
    assert!(unvote(&mut desk, 2).chat.is_empty());
    assert!(vote(&mut desk, 99).chat.is_empty());
    let mut closed = voted(2, &[1], [1, 0]);
    closed.closed_at_ms = Some(START_MS);
    changed(&mut desk, closed);
    assert!(vote(&mut desk, 2).chat.is_empty());
}

#[test]
fn a_vote_on_a_poll_that_has_closed_closes_the_card() {
    let mut desk = with_poll(voted(1, &[], [1, 0]));
    let out = vote(&mut desk, 2);
    let (req_id, _) = poll_ask(&desk, &out);
    answered(&mut desk, req_id, Err(refused(409, "poll_closed")));
    assert_eq!(notices(&desk), ["This poll has closed."]);
    let card = card(&mut desk);
    assert!(card.closed && card.options[0].winner);
    assert_eq!(card.hint, "Pizza won with 1 of 1 vote");
    assert_eq!(mine(&mut desk), [0u64; 0]);
}

#[test]
fn a_vote_on_an_option_that_is_gone_takes_the_option_away() {
    let mut desk = with_poll(poll(1));
    let out = vote(&mut desk, 2);
    let (req_id, _) = poll_ask(&desk, &out);
    answered(
        &mut desk,
        req_id,
        Err(refused(404, "poll_answer_not_found")),
    );
    assert_eq!(notices(&desk), ["That option was removed from the poll."]);
    assert_eq!(card(&mut desk).options.len(), 1);
}

// ── Time ───────────────────────────────────────────────────────────────────

fn time_left(desk: &Desk) -> Option<String> {
    let left = desk.model.poll_time_left(&id(GENERAL), &id(10), desk.now)?;
    Some(left.text)
}

fn reads_idle(out: &Outcome) -> bool {
    let mut asked = out.desktop.iter();
    asked.any(|request| matches!(request, DesktopRequest::ReadIdle))
}

/// How long until the model wants to be called.
fn wait_asked(desk: &Desk, out: &Outcome) -> u64 {
    let at = out.wake_at.expect("a time to be called");
    u64::try_from((at - desk.now).as_millis()).unwrap()
}

#[test]
fn the_model_is_woken_and_the_feed_drawn_only_when_the_words_of_the_countdown_change() {
    let mut desk = with_poll(Poll {
        expires_at_ms: START_MS + 7 * 60_000 + 30_000,
        ..poll(1)
    });
    let mut out = desk.wait(5_000);
    let mut said = time_left(&desk);
    let (mut woken, mut warned) = (0, 0);
    while said.is_some() {
        let wait = wait_asked(&desk, &out);
        let soon = |desk: &Desk| {
            let left = desk.model.poll_time_left(&id(GENERAL), &id(10), desk.now);
            left.is_some_and(|left| left.ends_soon)
        };
        let before = (said.clone(), soon(&desk));
        // A moment sooner nothing has changed.
        assert_eq!(desk.wait(wait - 1).changed, Changed::EMPTY, "{said:?}");
        assert_eq!((time_left(&desk), soon(&desk)), before);
        out = desk.wait(1);
        said = time_left(&desk);
        if (said.clone(), soon(&desk)) == before {
            // Called for something else: how long the system has been without input.
            assert!(reads_idle(&out) && out.changed == Changed::EMPTY);
            continue;
        }
        assert_eq!(out.changed, Changed::CHAT_FEED, "{said:?}");
        warned += usize::from(!before.1 && soon(&desk));
        woken += 1;
    }
    // 7 m, 6 m, 5 m, the warning, 4 m to 1 m, 59 s to 1 s, the end.
    assert_eq!((woken, warned), (2 + 1 + 4 + 59 + 1, 1));
}

#[test]
fn a_poll_closes_by_itself_at_its_end_and_nothing_is_waited_for_after() {
    let mut desk = with_poll(Poll {
        expires_at_ms: START_MS + 10_000,
        ..voted(1, &[1], [1, 0])
    });
    desk.wait(9_999);
    assert!(!card(&mut desk).closed);
    let out = desk.wait(1);
    assert_eq!(out.changed, Changed::CHAT_FEED);
    let closed = card(&mut desk);
    assert!(closed.closed);
    assert!(closed.footer.starts_with("1 voter · Ended today at "));
    assert_eq!(time_left(&desk), None);
    let wait = wait_asked(&desk, &out);
    let out = desk.wait(wait);
    assert!(reads_idle(&out) && out.changed == Changed::EMPTY);
    // The server's own closing comes later and says when.
    let mut official = voted(2, &[1], [1, 0]);
    official.expires_at_ms = START_MS + 10_000;
    official.closed_at_ms = Some(START_MS + 9_000);
    changed(&mut desk, official);
    assert!(card(&mut desk).footer.contains("Closed early"));
}

#[test]
fn the_end_goes_by_the_servers_clock() {
    let mut desk = connected();
    desk.ready_with(&[], false, Some(60_000));
    let ends = Poll {
        expires_at_ms: START_MS + 60_000 + 10_000,
        ..poll(1)
    };
    desk.open_with(GENERAL, vec![poll_message(GENERAL, 10, MIA, ends)]);
    assert_eq!(time_left(&desk).as_deref(), Some("Closes in 10 s"));
    desk.wait(10_000);
    assert!(card(&mut desk).closed);
}

#[test]
fn a_countdown_nobody_can_see_wakes_nobody() {
    let hidden: [fn(&mut Desk) -> Outcome; 3] = [
        |desk| desk.window(false, true, false),
        |desk| desk.act(Action::OpenSettings(SettingsTab::Audio)),
        |desk| desk.tab(TabAction::OpenChat(id(GAMES))),
    ];
    for (at, hide) in hidden.iter().enumerate() {
        let mut desk = with_poll(Poll {
            expires_at_ms: START_MS + 40_000,
            ..poll(1)
        });
        let out = desk.wait(5_000);
        assert_eq!(wait_asked(&desk, &out), 1_000);
        hide(&mut desk);
        let out = desk.wait(5_000);
        assert!(wait_asked(&desk, &out) > 1_000, "hidden in way {at}");
    }
}

// ── Adding, removing, closing ──────────────────────────────────────────────

fn custom(generation: u64) -> Poll {
    Poll {
        custom: true,
        ..poll(generation)
    }
}

fn open_add(desk: &mut Desk) -> Outcome {
    let pane = desk.pane();
    act(
        desk,
        PollAction::OpenAddOption {
            pane,
            channel: id(GENERAL),
            message: id(10),
        },
    )
}

fn add_error(desk: &Desk) -> Option<String> {
    desk.model.polls.add_option.as_ref()?.error.clone()
}

#[test]
fn an_option_is_added_from_the_card_and_its_mistakes_are_said_there() {
    let mut desk = with_poll(custom(1));
    assert_eq!(open_add(&mut desk).changed, Changed::CHAT_FEED);
    assert!(act(&mut desk, PollAction::AddOption).chat.is_empty());
    act(&mut desk, PollAction::EditAddOption(" pizza".into()));
    assert!(act(&mut desk, PollAction::AddOption).chat.is_empty());
    assert_eq!(
        add_error(&desk).unwrap(),
        "That option is already on the poll."
    );
    act(&mut desk, PollAction::EditAddOption("Sushi\nbar ".into()));
    assert_eq!(add_error(&desk), None);
    act(&mut desk, PollAction::PickEmoji(EmojiFor::Added));
    assert_eq!(desk.model.ui.open_menu, Some(OpenMenu::PlusPollEmoji));
    act(&mut desk, PollAction::ChooseEmoji(Some("🍣".into())));
    assert_eq!(desk.model.ui.open_menu, None);

    let out = act(&mut desk, PollAction::AddOption);
    let (req_id, ask) = poll_ask(&desk, &out);
    let add = PollAsk::Add {
        text: "Sushi bar".into(),
        emoji: Some("🍣".into()),
    };
    assert_eq!(ask, add);
    // While it is on its way the field stays as it is.
    act(&mut desk, PollAction::EditAddOption("x".into()));
    act(&mut desk, PollAction::CancelAddOption);
    assert!(act(&mut desk, PollAction::AddOption).chat.is_empty());
    assert_eq!(
        desk.model.polls.add_option.as_ref().unwrap().text,
        "Sushi bar "
    );

    answered(
        &mut desk,
        req_id,
        Err(refused(409, "duplicate_poll_option")),
    );
    assert_eq!(
        add_error(&desk).unwrap(),
        "That option is already on the poll."
    );
    assert!(notices(&desk).is_empty());

    let out = act(&mut desk, PollAction::AddOption);
    let (req_id, _) = poll_ask(&desk, &out);
    let mut added = custom(2);
    added.answers.push(option(3, "Sushi bar", 1));
    answered(&mut desk, req_id, Ok(PollAnswer::Poll(added)));
    assert_eq!(desk.model.polls.add_option, None);
    // Three are the most this server takes.
    assert!(!desk.model.can_add_poll_option(&id(GENERAL), &id(10)));
    assert_eq!(open_add(&mut desk).changed, Changed::EMPTY);
}

#[test]
fn an_option_refused_for_another_reason_is_told_in_a_toast_and_stays_in_its_field() {
    let mut desk = with_poll(custom(1));
    open_add(&mut desk);
    act(&mut desk, PollAction::EditAddOption("Sushi".into()));
    let out = act(&mut desk, PollAction::AddOption);
    let (req_id, _) = poll_ask(&desk, &out);
    answered(&mut desk, req_id, Err(lost()));
    assert_eq!(notices(&desk), ["Couldn't add the option: no answer"]);
    let add = desk.model.polls.add_option.as_ref().expect("the field");
    assert_eq!((&*add.text, add.sending), ("Sushi", false));
}

#[test]
fn the_field_for_an_option_goes_when_the_poll_closes_or_leaves_the_screen() {
    let mut desk = with_poll(custom(1));
    open_add(&mut desk);
    let mut closed = custom(2);
    closed.closed_at_ms = Some(START_MS);
    changed(&mut desk, closed);
    assert_eq!(desk.model.polls.add_option, None);

    let mut desk = with_poll(custom(1));
    open_add(&mut desk);
    desk.open(GAMES);
    assert_eq!(desk.model.polls.add_option, None);
}

fn ask_remove(desk: &mut Desk, answer: u64) -> Outcome {
    act(
        desk,
        PollAction::AskRemoveOption {
            channel: id(GENERAL),
            message: id(10),
            answer: id(answer),
        },
    )
}

fn ask_close(desk: &mut Desk) -> Outcome {
    act(
        desk,
        PollAction::AskClose {
            channel: id(GENERAL),
            message: id(10),
        },
    )
}

fn with_added_option(generation: u64) -> Poll {
    let mut poll = custom(generation);
    poll.answers.push(PollOption {
        custom: true,
        ..option(3, "Sushi", 2)
    });
    poll
}

#[test]
fn only_the_author_is_asked_about_an_added_option_and_it_goes_after_the_question() {
    let mut desk = with_poll(with_added_option(1));
    assert!(!desk.model.can_manage_poll(&id(GENERAL), &id(10)));
    ask_remove(&mut desk, 3);
    ask_close(&mut desk);
    assert_eq!(desk.model.ui.confirm, None);

    let mut desk = by(ME, with_added_option(1));
    assert!(desk.model.can_manage_poll(&id(GENERAL), &id(10)));
    // One the poll was made with stays.
    ask_remove(&mut desk, 1);
    assert_eq!(desk.model.ui.confirm, None);
    assert_eq!(ask_remove(&mut desk, 3).changed, Changed::OVERLAY);
    let question = desk.model.ui.confirm.clone().expect("a question");
    assert_eq!(
        (&*question.body, &*question.confirm_label),
        (
            "Remove option “Sushi”? Its 2 votes are removed too.",
            "Remove"
        )
    );
    let out = desk.act(Action::ConfirmDialog);
    let (req_id, ask) = poll_ask(&desk, &out);
    assert_eq!(ask, PollAsk::Remove(id(3)));
    // Somebody else was faster: that is no news.
    answered(
        &mut desk,
        req_id,
        Err(refused(404, "poll_answer_not_found")),
    );
    assert!(notices(&desk).is_empty());
    assert_eq!(card(&mut desk).options.len(), 2);
}

#[test]
fn our_poll_is_closed_early_after_the_question() {
    let mut desk = by(ME, poll(1));
    desk.act(Action::OpenMenu(OpenMenu::Message {
        channel: id(GENERAL),
        message: id(10),
    }));
    ask_close(&mut desk);
    assert_eq!(desk.model.ui.open_menu, None);
    let question = desk.model.ui.confirm.clone().expect("a question");
    assert_eq!(
        (&*question.title, &*question.body, &*question.confirm_label),
        (
            "Close poll",
            "Close this poll? Voting stops now and the results become final.",
            "Close Poll"
        )
    );
    let out = desk.act(Action::ConfirmDialog);
    let (req_id, ask) = poll_ask(&desk, &out);
    assert_eq!(ask, PollAsk::Close);
    let mut closed = poll(2);
    closed.closed_at_ms = Some(START_MS);
    answered(&mut desk, req_id, Ok(PollAnswer::Poll(closed)));
    let card = card(&mut desk);
    assert_eq!(card.hint, "No votes were cast, so there is no winner");
    assert!(card.footer.starts_with("No voters · Closed early today"));
    ask_close(&mut desk);
    assert_eq!(desk.model.ui.confirm, None);
}

#[test]
fn a_question_about_a_poll_goes_with_its_message() {
    let mut desk = by(ME, poll(1));
    ask_close(&mut desk);
    desk.chat(ChatEvent::MessageDeleted {
        channel: id(GENERAL),
        message_id: id(10),
        last_message_id: None,
    });
    assert_eq!(desk.model.ui.confirm, None);
}

// ── Who voted ──────────────────────────────────────────────────────────────

fn show_voters(desk: &mut Desk, answer: u64) -> Outcome {
    let pane = desk.pane();
    act(
        desk,
        PollAction::ShowVoters {
            pane,
            channel: id(GENERAL),
            message: id(10),
            answer: id(answer),
        },
    )
}

fn people(from: u64, to: u64) -> Vec<ClientId> {
    (from..to).map(id).collect()
}

#[test]
fn who_voted_comes_in_pages_of_50_and_a_failed_page_is_asked_for_again() {
    let mut desk = with_poll(voted(1, &[], [60, 0]));
    let out = show_voters(&mut desk, 1);
    let (first, ask) = poll_ask(&desk, &out);
    let page = |after: Option<u64>| PollAsk::Voters {
        answer: id(1),
        after: after.map(id),
    };
    assert_eq!(ask, page(None));
    let list = |desk: &Desk| desk.model.polls.voters.clone().expect("the list");
    assert!(list(&desk).loading);
    assert!(act(&mut desk, PollAction::MoreVoters).chat.is_empty());
    let voters = PollAnswer::Voters(people(100, 150));
    assert_eq!(
        answered(&mut desk, first, Ok(voters)).changed,
        Changed::CHAT_FEED
    );
    assert!(!list(&desk).loading && !list(&desk).done);

    let out = act(&mut desk, PollAction::MoreVoters);
    let (second, ask) = poll_ask(&desk, &out);
    assert_eq!(ask, page(Some(149)));
    answered(&mut desk, second, Err(lost()));
    assert!(list(&desk).failed && list(&desk).ids.len() == 50);
    // The list says so itself.
    assert!(notices(&desk).is_empty());

    let out = act(&mut desk, PollAction::MoreVoters);
    let (third, _) = poll_ask(&desk, &out);
    answered(&mut desk, third, Ok(PollAnswer::Voters(people(149, 160))));
    let all = list(&desk);
    assert!(all.done && !all.failed);
    assert_eq!(all.ids, people(100, 160));
    assert!(act(&mut desk, PollAction::MoreVoters).chat.is_empty());
}

#[test]
fn the_list_of_who_voted_closes_by_its_button_escape_and_with_its_option() {
    let open = || {
        let mut desk = with_poll(voted(1, &[], [1, 0]));
        show_voters(&mut desk, 1);
        assert!(desk.model.polls.voters.is_some());
        desk
    };
    let close: [fn(&mut Desk) -> Outcome; 5] = [
        |desk| show_voters(desk, 1),
        |desk| act(desk, PollAction::HideVoters),
        |desk| desk.act(Action::Escape),
        |desk| desk.open(GAMES),
        |desk| {
            let mut without = poll(2);
            without.answers.remove(0);
            changed(desk, without)
        },
    ];
    for (at, close) in close.iter().enumerate() {
        let mut desk = open();
        let out = close(&mut desk);
        assert_eq!(desk.model.polls.voters, None, "way {at}");
        assert!(out.changed.contains(Changed::CHAT_FEED));
    }
    // An answer for a list that is closed opens nothing.
    let mut desk = with_poll(voted(1, &[], [1, 0]));
    let out = show_voters(&mut desk, 1);
    let (req_id, _) = poll_ask(&desk, &out);
    act(&mut desk, PollAction::HideVoters);
    answered(&mut desk, req_id, Ok(PollAnswer::Voters(people(1, 2))));
    assert_eq!(desk.model.polls.voters, None);
}

// ── The dialog ─────────────────────────────────────────────────────────────

fn at_games() -> Desk {
    let mut desk = connected();
    desk.open_with(GAMES, vec![message(GAMES, 11, MIA)]);
    desk
}

fn edit(desk: &mut Desk, edit: PollEdit) -> Outcome {
    act(desk, PollAction::Edit(edit))
}

fn keys(desk: &Desk) -> Vec<u64> {
    let dialog = desk.model.polls.dialog.as_ref().expect("the dialog");
    dialog.form.options.iter().map(|o| o.key).collect()
}

fn focus(desk: &Desk) -> PollField {
    desk.model
        .polls
        .dialog
        .as_ref()
        .expect("the dialog")
        .focus
        .1
}

/// The dialog, open and filled in.
pub fn dialog(channel: u64) -> impl Fn(&mut Desk) {
    move |desk| {
        act(desk, PollAction::Open(id(channel)));
        edit(desk, PollEdit::Question("Lunch?".into()));
        for (key, text) in keys(desk).into_iter().zip(["Pizza", "Soup"]) {
            let text = text.into();
            edit(desk, PollEdit::Option { key, text });
        }
    }
}

/// A poll that waits in the chat in front.
fn waiting() -> Desk {
    let mut desk = at_games();
    dialog(GAMES)(&mut desk);
    let out = act(&mut desk, PollAction::Save);
    assert_eq!(out.changed, Changed::OVERLAY | Changed::COMPOSER);
    desk
}

#[test]
fn a_poll_made_in_the_dialog_waits_in_its_chats_composer_and_only_there() {
    let desk = waiting();
    assert_eq!(desk.model.polls.dialog, None);
    let poll = desk.model.polls.waiting(&id(GAMES)).expect("the poll");
    assert_eq!(poll.form.question, "Lunch?");
    assert!(desk.model.polls.waiting(&id(GENERAL)).is_none());
    assert_eq!(
        desk.model.waiting_poll_line(&id(GAMES)).unwrap(),
        "2 options · closes 24 h after you send it"
    );
}

#[test]
fn a_poll_that_waits_is_edited_in_a_copy_and_removed() {
    let mut desk = waiting();
    act(&mut desk, PollAction::Open(id(GAMES)));
    assert!(desk.model.polls.dialog.as_ref().unwrap().editing);
    edit(&mut desk, PollEdit::Question("Dinner?".into()));
    let question = |desk: &Desk| {
        let poll = desk.model.polls.waiting(&id(GAMES));
        poll.map(|poll| poll.form.question.clone())
    };
    act(&mut desk, PollAction::Cancel);
    assert_eq!(question(&desk).unwrap(), "Lunch?");
    act(&mut desk, PollAction::Open(id(GAMES)));
    edit(&mut desk, PollEdit::Question("Dinner?".into()));
    act(&mut desk, PollAction::Save);
    assert_eq!(question(&desk).unwrap(), "Dinner?");
    let out = act(&mut desk, PollAction::Remove(id(GAMES)));
    assert_eq!(out.changed, Changed::COMPOSER);
    assert_eq!(question(&desk), None);
    assert_eq!(
        act(&mut desk, PollAction::Remove(id(GAMES))).changed,
        Changed::EMPTY
    );
}

#[test]
fn mistakes_show_once_a_field_is_left_and_all_of_them_at_a_save() {
    let mut desk = at_games();
    act(&mut desk, PollAction::Open(id(GAMES)));
    let shown = |desk: &Desk| {
        let dialog = desk.model.polls.dialog.as_ref().expect("the dialog");
        dialog.shown_errors()
    };
    assert!(shown(&desk).is_empty());
    edit(&mut desk, PollEdit::Left(PollField::Question));
    assert!(shown(&desk).question.is_some());
    let [first, second] = keys(&desk)[..] else {
        panic!("two rows");
    };
    edit(&mut desk, PollEdit::Left(PollField::Option(first)));
    assert_eq!(shown(&desk).list, None);
    edit(&mut desk, PollEdit::Left(PollField::Option(second)));
    assert!(shown(&desk).list.is_some());

    let mut desk = at_games();
    act(&mut desk, PollAction::Open(id(GAMES)));
    let out = act(&mut desk, PollAction::Save);
    assert_eq!(out.changed, Changed::OVERLAY);
    assert!(shown(&desk).question.is_some() && shown(&desk).list.is_some());
    assert_eq!(focus(&desk), PollField::Question);
    edit(&mut desk, PollEdit::Question("a".into()));
    act(&mut desk, PollAction::Save);
    assert_eq!(focus(&desk), PollField::Option(keys(&desk)[0]));
}

#[test]
fn enter_goes_from_field_to_field_makes_a_row_after_the_last_and_saves_at_the_end() {
    let mut desk = at_games();
    dialog(GAMES)(&mut desk);
    let [first, second] = keys(&desk)[..] else {
        panic!("two rows");
    };
    edit(&mut desk, PollEdit::Enter(PollField::Question));
    assert_eq!(focus(&desk), PollField::Option(first));
    edit(&mut desk, PollEdit::Enter(PollField::Option(first)));
    assert_eq!(focus(&desk), PollField::Option(second));
    edit(&mut desk, PollEdit::Enter(PollField::Option(second)));
    let third = keys(&desk)[2];
    assert_eq!(focus(&desk), PollField::Option(third));
    // Three rows are the most this server takes.
    edit(&mut desk, PollEdit::AddRow);
    assert_eq!(keys(&desk).len(), 3);
    edit(&mut desk, PollEdit::Enter(PollField::Option(third)));
    assert_eq!(desk.model.polls.dialog, None);
    let poll = desk.model.polls.waiting(&id(GAMES)).expect("the poll");
    assert_eq!(poll.form.filled().count(), 2);
}

#[test]
fn a_removed_row_gives_the_keyboard_to_the_one_beside_it_and_two_rows_stay() {
    let mut desk = at_games();
    dialog(GAMES)(&mut desk);
    edit(&mut desk, PollEdit::AddRow);
    let [first, second, third] = keys(&desk)[..] else {
        panic!("three rows");
    };
    edit(&mut desk, PollEdit::RemoveRow(third));
    assert_eq!(focus(&desk), PollField::Option(second));
    edit(&mut desk, PollEdit::RemoveRow(first));
    assert_eq!(keys(&desk), [first, second]);
}

#[test]
fn added_options_and_anonymous_votes_lock_each_other() {
    let mut desk = at_games();
    dialog(GAMES)(&mut desk);
    let on = |desk: &Desk| {
        let form = &desk.model.polls.dialog.as_ref().unwrap().form;
        (form.custom, form.anonymous)
    };
    edit(&mut desk, PollEdit::Custom(true));
    edit(&mut desk, PollEdit::Anonymous(true));
    assert_eq!(on(&desk), (true, false));
    edit(&mut desk, PollEdit::Custom(false));
    edit(&mut desk, PollEdit::Anonymous(true));
    edit(&mut desk, PollEdit::Custom(true));
    assert_eq!(on(&desk), (false, true));
}

#[test]
fn the_dialog_takes_offered_durations_and_an_emoji_for_a_row() {
    let mut desk = at_games();
    dialog(GAMES)(&mut desk);
    edit(&mut desk, PollEdit::Duration(5));
    edit(&mut desk, PollEdit::Duration(HOUR));
    let text = desk.model.poll_closes_text().unwrap();
    assert!(text.starts_with("Voting closes 1 hour after you send it, around "));
    let key = keys(&desk)[1];
    act(&mut desk, PollAction::PickEmoji(EmojiFor::Row(key)));
    act(&mut desk, PollAction::ChooseEmoji(Some("🥣".into())));
    act(&mut desk, PollAction::Save);
    let draft = desk.model.polls.waiting(&id(GAMES)).unwrap().form.draft();
    assert_eq!(draft.duration_ms, HOUR);
    assert_eq!(draft.options[1].1.as_deref(), Some("🥣"));
}

#[test]
fn escape_closes_the_emoji_picker_and_then_the_dialog() {
    let mut desk = at_games();
    dialog(GAMES)(&mut desk);
    let key = keys(&desk)[0];
    act(&mut desk, PollAction::PickEmoji(EmojiFor::Row(key)));
    desk.act(Action::Escape);
    assert_eq!(desk.model.ui.open_menu, None);
    assert_eq!(desk.model.polls.picking, None);
    assert!(desk.model.polls.dialog.is_some());
    assert_eq!(desk.act(Action::Escape).changed, Changed::OVERLAY);
    assert_eq!(desk.model.polls.dialog, None);
}

#[test]
fn a_server_without_polls_offers_none() {
    let mut desk = Desk::connected();
    desk.open_with(GAMES, vec![]);
    assert_eq!(desk.model.poll_access(&id(GAMES)), PollAccess::Unsupported);
    act(&mut desk, PollAction::Open(id(GAMES)));
    assert_eq!(desk.model.polls.dialog, None);
    assert_eq!(
        at_games().model.poll_access(&id(GAMES)),
        PollAccess::Allowed
    );
}

fn attach(desk: &mut Desk) -> Outcome {
    desk.say(ChatAction::Attach {
        channel: id(GAMES),
        files: vec![NewFile {
            source: pylon_chat_api::UploadSource::Path("a".into()),
            name: "a".into(),
            content_type: "text/plain".into(),
            size: 1,
        }],
    })
}

#[test]
fn a_poll_and_files_keep_each_other_out() {
    let mut desk = waiting();
    attach(&mut desk);
    assert!(desk.model.chat.pending_files(&id(GAMES)).is_empty());
    assert_eq!(
        notices(&desk),
        ["A poll can't be sent with files. Remove the poll to attach."]
    );

    let mut desk = at_games();
    dialog(GAMES)(&mut desk);
    attach(&mut desk);
    assert_eq!(
        notices(&desk),
        ["Finish or cancel the poll before attaching files."]
    );

    let mut desk = at_games();
    attach(&mut desk);
    assert_eq!(
        desk.model.poll_blocked(&id(GAMES)),
        Some("A poll can't be sent with files. Remove the files to add one.")
    );
    act(&mut desk, PollAction::Open(id(GAMES)));
    assert_eq!(desk.model.polls.dialog, None);
}

// ── Sending ────────────────────────────────────────────────────────────────

fn send(desk: &mut Desk, text: &str) -> Outcome {
    desk.say(ChatAction::Typed {
        channel: id(GAMES),
        text: text.into(),
    });
    desk.say(ChatAction::Send {
        channel: id(GAMES),
        text: text.into(),
    })
}

fn sent(desk: &Desk, out: &Outcome) -> u64 {
    let mut commands = asked(desk, out).into_iter();
    let sent = commands.find_map(|command| match command {
        ChatCommand::SendPoll { req_id, .. } => Some(req_id),
        _ => None,
    });
    sent.expect("the poll was sent")
}

/// The poll is on its way with this text.
fn on_its_way(text: &str) -> (Desk, u64) {
    let mut desk = waiting();
    let out = send(&mut desk, text);
    let req_id = sent(&desk, &out);
    (desk, req_id)
}

fn done(desk: &mut Desk, req_id: u64, n: u64) -> Outcome {
    desk.chat(ChatEvent::SendDone {
        req_id,
        channel: id(GAMES),
        message_id: id(n),
    })
}

fn fails(desk: &mut Desk, req_id: u64, error: RequestError) -> Outcome {
    desk.chat(ChatEvent::SendFailed {
        req_id,
        channel: id(GAMES),
        error,
    })
}

/// Our poll as the server tells of it.
fn arrived(n: u64) -> Message {
    poll_message(GAMES, n, ME, poll(1))
}

fn text_of(desk: &Desk) -> &str {
    desk.model.chat.draft_text(&id(GAMES))
}

fn waits(desk: &Desk) -> bool {
    desk.model.polls.waiting(&id(GAMES)).is_some()
}

#[test]
fn a_poll_and_its_text_stay_in_the_composer_until_the_server_has_them() {
    let mut desk = waiting();
    desk.say(ChatAction::Reply {
        channel: id(GAMES),
        message: id(11),
    });
    let out = send(&mut desk, " hungry ");
    let commands = asked(&desk, &out);
    let Some(ChatCommand::SendPoll {
        req_id,
        content,
        reply_to,
        poll,
        ..
    }) = commands.last()
    else {
        panic!("{commands:?}");
    };
    assert_eq!((&**content, reply_to), ("hungry", &Some(id(11))));
    assert_eq!(poll.question, "Lunch?");
    assert!(waits(&desk) && text_of(&desk) == " hungry ");
    assert_eq!(
        desk.model.waiting_poll_line(&id(GAMES)).unwrap(),
        "Sending…"
    );
    // One at a time, and what is on its way does not change.
    assert!(send(&mut desk, " hungry ").chat.is_empty());
    act(&mut desk, PollAction::Remove(id(GAMES)));
    act(&mut desk, PollAction::Open(id(GAMES)));
    assert!(waits(&desk) && desk.model.polls.dialog.is_none());

    let box_before = desk.model.chat.composer_revision(&id(GAMES));
    let out = done(&mut desk, *req_id, 20);
    assert_eq!(cues(&out), [pylon_call_api::Cue::MessageSent]);
    assert!(!waits(&desk) && text_of(&desk).is_empty());
    assert_ne!(desk.model.chat.composer_revision(&id(GAMES)), box_before);
    assert!(desk.model.chat.composer.reply(&id(GAMES)).is_none());
}

#[test]
fn a_poll_is_sent_without_text() {
    let (mut desk, req_id) = on_its_way("");
    done(&mut desk, req_id, 20);
    assert!(!waits(&desk));
}

#[test]
fn what_was_typed_or_made_meanwhile_stays_when_the_poll_is_out() {
    let (mut desk, req_id) = on_its_way("hungry");
    desk.say(ChatAction::Typed {
        channel: id(GAMES),
        text: "and thirsty".into(),
    });
    done(&mut desk, req_id, 20);
    assert_eq!(text_of(&desk), "and thirsty");
    assert!(!waits(&desk));
}

#[test]
fn a_refused_poll_loses_nothing_and_can_be_sent_again() {
    let (mut desk, req_id) = on_its_way("hungry");
    fails(&mut desk, req_id, refused(403, "missing_permission"));
    assert_eq!(notices(&desk), ["You can't send polls here."]);
    assert!(waits(&desk) && text_of(&desk) == "hungry");
    // Refused, it is nowhere: one that reads the same is another's.
    desk.arrives(arrived(20));
    assert!(waits(&desk));
    let out = send(&mut desk, "hungry");
    let again = sent(&desk, &out);
    done(&mut desk, again, 21);
    assert!(!waits(&desk));
}

#[test]
fn a_text_too_long_for_a_message_keeps_the_poll_back() {
    let mut desk = waiting();
    let out = send(&mut desk, "a text that is far too long");
    assert!(asked(&desk, &out).is_empty());
    assert_eq!(notices(&desk).len(), 1);
    assert!(waits(&desk));
}

#[test]
fn a_poll_whose_answer_was_lost_leaves_the_composer_when_it_arrives_after_all() {
    let (mut desk, req_id) = on_its_way("hungry");
    fails(&mut desk, req_id, lost());
    assert_eq!(notices(&desk), ["Couldn't send the poll: no answer"]);
    assert!(waits(&desk) && text_of(&desk) == "hungry");
    // Another poll, somebody else's, and one from before are not it.
    let mut other = arrived(20);
    other.poll = Some(Arc::new(Poll {
        question: "Dinner?".into(),
        ..poll(1)
    }));
    desk.arrives(other);
    desk.arrives(poll_message(GAMES, 21, MIA, poll(1)));
    desk.arrives(arrived(5));
    assert!(waits(&desk));
    // Somebody may have added an option before it came.
    let mut ours = arrived(22);
    let mut with_more = poll(3);
    with_more.answers.push(PollOption {
        custom: true,
        ..option(3, "Sushi", 1)
    });
    ours.poll = Some(Arc::new(with_more));
    desk.arrives(ours);
    assert!(!waits(&desk) && text_of(&desk).is_empty());
    assert!(notices(&desk).is_empty());
}

#[test]
fn a_poll_whose_answer_was_lost_is_found_in_a_page_too() {
    let (mut desk, req_id) = on_its_way("hungry");
    fails(&mut desk, req_id, lost());
    let out = desk.ready_with(&[(GAMES, Some(23), Some(23))], true, None);
    let page = vec![arrived(22), message(GAMES, 23, MIA)];
    desk.answer_latest(GAMES, page, &out.chat);
    assert!(!waits(&desk) && text_of(&desk).is_empty());
}

#[test]
fn a_poll_that_arrived_before_its_answer_was_lost_is_out() {
    let (mut desk, req_id) = on_its_way("hungry");
    desk.arrives(arrived(20));
    assert!(waits(&desk));
    fails(&mut desk, req_id, lost());
    assert!(!waits(&desk) && notices(&desk).is_empty());
}

#[test]
fn a_stopped_poll_waits_as_before_and_goes_when_the_stop_came_too_late() {
    let stopped = || {
        let (mut desk, req_id) = on_its_way("hungry");
        let out = desk.say(ChatAction::CancelSend(req_id));
        assert!(matches!(
            asked(&desk, &out)[..],
            [ChatCommand::CancelSend { req_id: stopped }] if stopped == req_id
        ));
        let poll = desk.model.polls.waiting(&id(GAMES)).expect("the poll");
        assert!(!poll.is_sending() && text_of(&desk) == "hungry");
        (desk, req_id)
    };
    let (mut desk, req_id) = stopped();
    done(&mut desk, req_id, 20);
    assert!(!waits(&desk) && text_of(&desk).is_empty());

    let (mut desk, _) = stopped();
    desk.arrives(arrived(20));
    assert!(!waits(&desk) && text_of(&desk).is_empty());

    // A failure of what was stopped is no news.
    let (mut desk, req_id) = stopped();
    fails(&mut desk, req_id, refused(400, ""));
    assert!(waits(&desk) && notices(&desk).is_empty());
}

#[test]
fn a_late_answer_to_a_stopped_poll_leaves_the_one_made_since_alone() {
    let (mut desk, req_id) = on_its_way("hungry");
    desk.say(ChatAction::CancelSend(req_id));
    act(&mut desk, PollAction::Open(id(GAMES)));
    edit(&mut desk, PollEdit::Question("Dinner?".into()));
    act(&mut desk, PollAction::Save);
    done(&mut desk, req_id, 20);
    let poll = desk.model.polls.waiting(&id(GAMES)).expect("the new poll");
    assert_eq!(poll.form.question, "Dinner?");
}

#[test]
fn the_text_that_came_with_a_poll_is_not_taken_for_a_message_of_its_own() {
    // The same words were sent alone before, and nobody knows whether they went out.
    let mut desk = at_games();
    let out = send(&mut desk, "hungry");
    let alone = asked(&desk, &out).into_iter().find_map(|c| match c {
        ChatCommand::SendMessage { req_id, .. } => Some(req_id),
        _ => None,
    });
    fails(&mut desk, alone.unwrap(), lost());
    assert_eq!(text_of(&desk), "hungry");
    desk.arrives(arrived(20));
    let mut words = message(GAMES, 21, ME);
    words.content = "hungry".into();
    desk.arrives(words.clone());
    assert_eq!(text_of(&desk), "hungry");
    // Of another moment it is that message.
    words.id = id(22);
    words.timestamp_ms += 1;
    desk.arrives(words);
    assert_eq!(text_of(&desk), "");
}

/// Signs out and in again.
fn again(desk: &mut Desk) {
    desk.chat(ChatEvent::SessionClosed);
    desk.event(ClientEvent::Account(AccountState::SignedOut(None)));
    desk.connect();
}

#[test]
fn a_poll_goes_with_the_session_and_its_text_stays_in_the_draft() {
    let (mut desk, _) = on_its_way("hungry");
    again(&mut desk);
    assert!(!waits(&desk));
    assert_eq!(text_of(&desk), "hungry");

    // One that was in the chat already leaves nothing.
    let (mut desk, _) = on_its_way("hungry");
    desk.arrives(arrived(20));
    again(&mut desk);
    assert_eq!(text_of(&desk), "");
}

#[test]
fn a_deleted_channel_takes_its_waiting_poll_and_its_dialog() {
    let mut desk = waiting();
    act(&mut desk, PollAction::Open(id(GAMES)));
    desk.change_directory(|d| d.channels.retain(|c| c.id != id(GAMES)));
    assert!(!waits(&desk) && desk.model.polls.dialog.is_none());
}

#[test]
fn the_dialog_closes_with_its_chat() {
    let mut desk = at_games();
    dialog(GAMES)(&mut desk);
    desk.open(GENERAL);
    assert_eq!(desk.model.polls.dialog, None);
}

#[test]
fn a_poll_that_ended_while_the_machine_slept_is_closed_at_the_next_tick() {
    let mut desk = with_poll(poll(1));
    desk.now += Duration::from_secs(1);
    desk.wait(3 * HOUR);
    assert!(card(&mut desk).closed);
}

#[test]
fn a_poll_refused_because_what_it_answers_is_gone_waits_on_without_the_reply() {
    let mut desk = waiting();
    desk.say(ChatAction::Reply {
        channel: id(GAMES),
        message: id(11),
    });
    let out = send(&mut desk, "hungry");
    let req_id = sent(&desk, &out);
    let gone = RequestError::Refused {
        status: 400,
        code: "invalid_request".into(),
        message: "Referenced message not found".into(),
    };
    fails(&mut desk, req_id, gone);
    assert!(waits(&desk) && text_of(&desk) == "hungry");
    assert!(desk.model.chat.composer.reply(&id(GAMES)).is_none());
    assert_eq!(notices(&desk).len(), 1);
    assert!(notices(&desk)[0].contains("the message you replied to was deleted"));

    let out = send(&mut desk, "hungry");
    assert!(matches!(
        asked(&desk, &out).last(),
        Some(ChatCommand::SendPoll { reply_to: None, .. })
    ));
}
