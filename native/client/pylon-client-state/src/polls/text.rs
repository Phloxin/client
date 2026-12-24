//! The words of polls: the card's lines, its questions and what is said when something fails.

use jiff::tz::TimeZone;
use pylon_chat_api::{Poll, PollAsk, PollOption, RequestError};

use super::draft::add_option_error_text;
use super::time::{day_and_time, plural};
use crate::chat::rows::HourFormat;
use crate::chat_events::code_of;

/// Instead of the countdown, once a poll is closed.
pub const FINAL_RESULTS: &str = "Final results";
/// In the list of who voted, before its first page is here.
pub const VOTERS_LOADING: &str = "Loading…";
/// In that list, when a page did not come. `PollAction::MoreVoters` asks again.
pub const VOTERS_FAILED: &str = "Couldn't load who voted.";
/// In that list, when it is here and empty.
pub const VOTERS_NONE: &str = "Nobody has voted for this yet.";
/// Under the field that adds an option, while nothing is wrong with it.
pub const ADD_OPTION_HELP: &str = "Enter adds it and votes for it. Esc cancels.";
/// Why no file can be attached while a poll waits.
pub const ATTACH_BLOCKED: &str = "A poll can't be sent with files. Remove the poll to attach.";
/// Why no file can be attached while the dialog is open.
pub const ATTACH_BLOCKED_BY_DIALOG: &str = "Finish or cancel the poll before attaching files.";
/// Why no poll can be made while files wait.
pub const POLL_BLOCKED: &str = "A poll can't be sent with files. Remove the files to add one.";
pub const POLL_FORBIDDEN: &str = "You can't make polls here";
/// Over the chat while files are dragged there and a poll waits.
pub const DROP_BLOCKED: &str = "A poll can't be sent with files";
/// A text pasted beside a waiting poll that is too long for one message.
pub const PASTE_BLOCKED: &str =
    "That text is too long for one message, and a poll can't carry it as a file.";
/// Why "Let people add options" is locked.
pub const CUSTOM_LOCKED: &str = "Turn off “Anonymous votes” to let people add options.";
/// Why "Anonymous votes" is locked.
pub const ANONYMOUS_LOCKED: &str = "Turn off “Let people add options” to hide who voted.";

pub(crate) const CLOSED_MEANWHILE: &str = "This poll has closed.";
pub(crate) const OPTION_GONE: &str = "That option was removed from the poll.";
pub(crate) const CLOSE_POLL_PROMPT: &str =
    "Close this poll? Voting stops now and the results become final.";

/// `A`, `A and B`, `A, B, and C`
fn and_list(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [a, b] => format!("{a} and {b}"),
        [rest @ .., last] => format!("{}, and {last}", rest.join(", ")),
    }
}

/// The line under the question. Open: how to answer. Closed: who won. Where several options may be
/// picked it counts people, as one person's votes can be on more than one of them.
pub fn poll_hint(poll: &Poll, closed: bool, winners: &[&PollOption]) -> String {
    if !closed {
        let how = if poll.multi {
            "Select one or more"
        } else {
            "Select one"
        };
        return how.to_owned();
    }
    match winners {
        [] => "No votes were cast, so there is no winner".to_owned(),
        [won] => {
            let of = if poll.multi {
                plural(poll.voters.into(), "voter", "voters")
            } else {
                plural(poll.voters.into(), "vote", "votes")
            };
            format!("{} won with {} of {of}", won.text, won.count)
        }
        [first, ..] => {
            let names: Vec<&str> = winners.iter().map(|w| w.text.as_str()).collect();
            let each = votes_text(first.count);
            format!("Tie: {}, {each} each", and_list(&names))
        }
    }
}

/// The card's last line: how many voted and, once closed, when it ended. The server does not say
/// who closed a poll early, so nobody is named.
pub fn poll_footer(
    poll: &Poll,
    closed: bool,
    now_ms: u64,
    zone: &TimeZone,
    hours: HourFormat,
) -> String {
    let voters = match poll.voters {
        0 if closed => "No voters".to_owned(),
        0 => "No votes yet".to_owned(),
        n => plural(n.into(), "voter", "voters"),
    };
    if !closed {
        return if poll.anonymous {
            format!("{voters} · Nobody can see who voted for what")
        } else {
            voters
        };
    }
    let early = poll.closed_at_ms.filter(|&at| at < poll.expires_at_ms);
    let what = if early.is_some() {
        "Closed early"
    } else {
        "Ended"
    };
    match day_and_time(early.unwrap_or(poll.expires_at_ms), now_ms, zone, hours) {
        Some((day, time)) => format!("{voters} · {what} {day} at {time}"),
        None => format!("{voters} · {what}"),
    }
}

/// An option's result in words, for whom the numbers are not drawn.
pub fn results_label(count: u32, percent: u8, winner: bool, tie: bool, can_list: bool) -> String {
    let place = match (winner, tie) {
        (true, true) => ", tied for first",
        (true, false) => ", winner",
        _ => "",
    };
    let list = if can_list { ". Show who voted" } else { "" };
    format!("{}, {percent} percent{place}{list}", votes_text(count))
}

/// `8 votes`
pub fn votes_text(count: u32) -> String {
    plural(count.into(), "vote", "votes")
}

/// Who added an option. `None`: their account is gone.
pub fn added_by_text(name: Option<&str>) -> String {
    match name.filter(|name| !name.is_empty()) {
        Some(name) => format!("added by {name}"),
        None => "added by a former member".to_owned(),
    }
}

/// The question before an option is removed.
pub(crate) fn remove_option_prompt(option: &str, count: u32) -> String {
    let votes = match count {
        0 => String::new(),
        1 => " Its 1 vote is removed too.".to_owned(),
        n => format!(" Its {n} votes are removed too."),
    };
    format!("Remove option “{option}”?{votes}")
}

fn reason(error: &RequestError) -> String {
    let message = error.to_string();
    if message.is_empty() {
        "the server refused it".to_owned()
    } else {
        message
    }
}

/// What is said of a poll that was not sent.
pub(crate) fn poll_send_error_text(error: &RequestError) -> String {
    match code_of(error) {
        "duplicate_poll_option" => {
            "Two of the poll’s options are the same. Change one and send it again.".to_owned()
        }
        "missing_permission" => "You can't send polls here.".to_owned(),
        _ => format!("Couldn't send the poll: {}", reason(error)),
    }
}

/// What is said when a change of a poll was refused. `None` where the field that adds an option
/// says it itself.
pub(crate) fn poll_action_error_text(ask: &PollAsk, error: &RequestError) -> Option<String> {
    let what = match ask {
        PollAsk::Vote(_) => "vote",
        PollAsk::Unvote(_) => "take back your vote",
        PollAsk::Add { .. } if add_option_error_text(code_of(error)).is_some() => return None,
        PollAsk::Add { .. } => "add the option",
        PollAsk::Remove(_) => "remove the option",
        PollAsk::Close => "close the poll",
        PollAsk::Voters { .. } => return None,
    };
    Some(format!("Couldn't {what}: {}", reason(error)))
}

/// The waiting poll's line under its question.
pub fn waiting_poll_summary(options: usize, duration: &str) -> String {
    let options = plural(options as u64, "option", "options");
    format!("{options} · closes {duration} after you send it")
}
