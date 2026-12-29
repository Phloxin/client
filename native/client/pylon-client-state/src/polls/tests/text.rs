use jiff::tz::TimeZone;
use pylon_chat_api::{Poll, PollAsk, PollOption, RequestError, Snowflake};

use super::super::text::*;
use super::{option, poll};
use crate::chat::rows::HourFormat;

/// 2026-12-12 18:00 at Greenwich.
const END: u64 = 1_797_098_400_000;
const HOUR: u64 = 3_600_000;

fn ends_at_six(voters: u32) -> Poll {
    Poll {
        voters,
        expires_at_ms: END,
        ..poll(1)
    }
}

fn footer(poll: &Poll, closed: bool) -> String {
    poll_footer(
        poll,
        closed,
        END + 2 * HOUR,
        &TimeZone::UTC,
        HourFormat::H24,
    )
}

fn hint(poll: &Poll, winners: &[PollOption]) -> String {
    poll_hint(poll, true, &winners.iter().collect::<Vec<_>>())
}

fn refused(code: &str, message: &str) -> RequestError {
    RequestError::Refused {
        status: 400,
        code: code.to_owned(),
        message: message.to_owned(),
    }
}

#[test]
fn an_open_poll_says_how_to_answer() {
    let mut poll = ends_at_six(18);
    assert_eq!(poll_hint(&poll, false, &[]), "Select one");
    poll.multi = true;
    assert_eq!(poll_hint(&poll, false, &[]), "Select one or more");
}

#[test]
fn a_closed_poll_names_its_winner_out_of_the_votes_cast() {
    assert_eq!(
        hint(&ends_at_six(18), &[option(1, "Tower Top", 9)]),
        "Tower Top won with 9 of 18 votes"
    );
    assert_eq!(
        hint(&ends_at_six(1), &[option(1, "Yes", 1)]),
        "Yes won with 1 of 1 vote"
    );
}

#[test]
fn where_several_may_be_picked_the_winner_is_counted_in_voters() {
    let several = Poll {
        multi: true,
        ..ends_at_six(11)
    };
    assert_eq!(
        hint(&several, &[option(1, "Friday", 8)]),
        "Friday won with 8 of 11 voters"
    );
}

#[test]
fn a_tie_lists_every_tied_option_and_without_votes_nobody_wins() {
    let poll = ends_at_six(18);
    assert_eq!(
        hint(&poll, &[option(1, "Pizza", 7), option(2, "Tacos", 7)]),
        "Tie: Pizza and Tacos, 7 votes each"
    );
    let three = [option(1, "A", 1), option(2, "B", 1), option(3, "C", 1)];
    assert_eq!(hint(&poll, &three), "Tie: A, B, and C, 1 vote each");
    assert_eq!(
        hint(&ends_at_six(0), &[]),
        "No votes were cast, so there is no winner"
    );
}

#[test]
fn the_last_line_of_an_open_poll_counts_the_voters() {
    assert_eq!(footer(&ends_at_six(18), false), "18 voters");
    assert_eq!(footer(&ends_at_six(1), false), "1 voter");
    assert_eq!(footer(&ends_at_six(0), false), "No votes yet");
    let anonymous = Poll {
        anonymous: true,
        ..ends_at_six(15)
    };
    assert_eq!(
        footer(&anonymous, false),
        "15 voters · Nobody can see who voted for what"
    );
}

#[test]
fn the_last_line_of_a_closed_poll_says_when_it_ended_and_an_early_end_names_nobody() {
    let closed = |voters, at| Poll {
        closed_at_ms: at,
        ..ends_at_six(voters)
    };
    let ended = "18 voters · Ended today at 18:00";
    assert_eq!(footer(&closed(18, Some(END)), true), ended);
    // Its time is over and the server's word is still to come.
    assert_eq!(footer(&closed(18, None), true), ended);
    // The day before at 14:41.
    let early = END - 24 * HOUR - 3 * HOUR - 19 * 60_000;
    assert_eq!(
        footer(&closed(18, Some(early)), true),
        "18 voters · Closed early yesterday at 14:41"
    );
    assert_eq!(
        footer(&closed(0, Some(END)), true),
        "No voters · Ended today at 18:00"
    );
}

#[test]
fn a_result_in_words_has_its_count_share_and_place() {
    assert_eq!(
        results_label(1, 7, false, false, true),
        "1 vote, 7 percent. Show who voted"
    );
    assert_eq!(
        results_label(9, 50, true, false, true),
        "9 votes, 50 percent, winner. Show who voted"
    );
    assert_eq!(
        results_label(7, 41, true, true, true),
        "7 votes, 41 percent, tied for first. Show who voted"
    );
    assert_eq!(
        results_label(0, 0, false, false, false),
        "0 votes, 0 percent"
    );
    assert_eq!(votes_text(1), "1 vote");
    assert_eq!(votes_text(8), "8 votes");
}

#[test]
fn the_question_before_an_option_goes_counts_the_votes_that_go_with_it() {
    assert_eq!(remove_option_prompt("Soup", 0), "Remove option “Soup”?");
    assert_eq!(
        remove_option_prompt("Soup", 1),
        "Remove option “Soup”? Its 1 vote is removed too."
    );
    assert_eq!(
        remove_option_prompt("Soup", 2),
        "Remove option “Soup”? Its 2 votes are removed too."
    );
}

#[test]
fn an_added_option_says_who_added_it_or_that_they_have_left() {
    assert_eq!(added_by_text(Some("Theo")), "added by Theo");
    assert_eq!(added_by_text(None), "added by a former member");
}

#[test]
fn a_poll_that_was_not_sent_says_why() {
    let said = |code, message| poll_send_error_text(&refused(code, message));
    assert_eq!(
        said("duplicate_poll_option", "Poll options must differ"),
        "Two of the poll’s options are the same. Change one and send it again."
    );
    assert_eq!(said("missing_permission", ""), "You can't send polls here.");
    assert_eq!(
        said("invalid_request", "A poll needs 2 to 20 options"),
        "Couldn't send the poll: A poll needs 2 to 20 options"
    );
}

#[test]
fn a_refused_change_of_a_poll_names_what_failed() {
    let answer = Snowflake::from(1);
    let said = |ask, code, message| poll_action_error_text(&ask, &refused(code, message));
    let vote = PollAsk::Vote(answer.clone());
    assert_eq!(said(vote, "", "Boom").unwrap(), "Couldn't vote: Boom");
    assert_eq!(
        said(PollAsk::Unvote(answer), "", "Boom").unwrap(),
        "Couldn't take back your vote: Boom"
    );
    assert_eq!(
        said(PollAsk::Close, "", "").unwrap(),
        "Couldn't close the poll: the server refused it"
    );
    let add = || PollAsk::Add {
        text: "a".to_owned(),
        emoji: None,
    };
    assert_eq!(said(add(), "", "x").unwrap(), "Couldn't add the option: x");
    // The field says these two itself.
    assert_eq!(said(add(), "duplicate_poll_option", "x"), None);
    assert_eq!(said(add(), "poll_option_limit", "x"), None);
}

#[test]
fn a_waiting_poll_says_how_many_options_it_has_and_when_it_closes() {
    assert_eq!(
        waiting_poll_summary(4, "24 h"),
        "4 options · closes 24 h after you send it"
    );
    assert_eq!(
        waiting_poll_summary(1, "1 h"),
        "1 option · closes 1 h after you send it"
    );
}
