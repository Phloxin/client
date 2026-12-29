use pylon_chat_api::ServerLimits;

use super::super::draft::*;
use super::option;

const HOUR: u64 = 3_600_000;
const DAY: u64 = 24 * HOUR;

fn server() -> ServerLimits {
    ServerLimits {
        message_content_chars: Some(4000),
        poll_question_chars: Some(300),
        poll_answer_chars: Some(100),
        poll_min_answers: Some(2),
        poll_max_answers: Some(20),
        poll_min_duration_ms: Some(60_000),
        poll_max_duration_ms: Some(30 * DAY),
        ..ServerLimits::default()
    }
}

fn limits() -> PollLimits {
    PollLimits::of(&server()).expect("a server with polls")
}

fn form(texts: &[&str]) -> PollForm {
    let mut form = PollForm::new(&limits());
    form.question = "Lunch?".to_owned();
    while form.options.len() < texts.len() {
        form.push_row();
    }
    form.options.truncate(texts.len());
    for (option, text) in form.options.iter_mut().zip(texts) {
        option.text = (*text).to_owned();
    }
    form
}

fn labels(limits: &PollLimits) -> Vec<String> {
    let choices = duration_choices(limits).into_iter();
    choices.map(|choice| choice.label).collect()
}

#[test]
fn a_server_without_limits_for_polls_has_none() {
    assert_eq!(
        limits(),
        PollLimits {
            question_chars: 300,
            answer_chars: 100,
            min_answers: 2,
            max_answers: 20,
            min_duration_ms: 60_000,
            max_duration_ms: 30 * DAY,
        }
    );
    let without = ServerLimits {
        message_content_chars: Some(4000),
        ..ServerLimits::default()
    };
    assert_eq!(PollLimits::of(&without), None);
}

#[test]
fn a_server_that_leaves_out_one_limit_or_names_0_has_no_polls() {
    let spoil: [fn(&mut ServerLimits, Option<u64>); 6] = [
        |l, n| l.poll_question_chars = n.map(|n| n as usize),
        |l, n| l.poll_answer_chars = n.map(|n| n as usize),
        |l, n| l.poll_min_answers = n.map(|n| n as usize),
        |l, n| l.poll_max_answers = n.map(|n| n as usize),
        |l, n| l.poll_min_duration_ms = n,
        |l, n| l.poll_max_duration_ms = n,
    ];
    for (at, spoil) in spoil.iter().enumerate() {
        for bad in [None, Some(0)] {
            let mut limits = server();
            spoil(&mut limits, bad);
            assert_eq!(PollLimits::of(&limits), None, "limit {at} as {bad:?}");
        }
    }
}

#[test]
fn durations_are_the_presets_the_server_takes_and_24_hours_unless_it_does_not() {
    let all = ["1 h", "4 h", "8 h", "24 h", "3 d", "7 d", "14 d"];
    assert_eq!(labels(&limits()), all);
    let short = PollLimits {
        max_duration_ms: 8 * HOUR,
        ..limits()
    };
    assert_eq!(labels(&short), ["1 h", "4 h", "8 h"]);
    assert_eq!(PollForm::new(&limits()).duration_ms, DEFAULT_DURATION_MS);
    assert_eq!(PollForm::new(&short).duration_ms, 8 * HOUR);
    let long = PollLimits {
        min_duration_ms: 2 * DAY,
        ..limits()
    };
    assert_eq!(PollForm::new(&long).duration_ms, 3 * DAY);
}

#[test]
fn a_server_that_takes_none_of_the_presets_offers_its_longest_duration() {
    let tiny = PollLimits {
        max_duration_ms: 30 * 60_000,
        ..limits()
    };
    let choices = duration_choices(&tiny);
    assert_eq!(choices.len(), 1);
    assert_eq!((choices[0].ms, &*choices[0].label), (30 * 60_000, "30 min"));
    assert_eq!(DURATION_PRESETS.len(), 7);
}

#[test]
fn a_new_poll_starts_with_two_empty_options_and_every_setting_off() {
    let new = PollForm::new(&limits());
    assert_eq!(new.question, "");
    assert_eq!(new.options.len(), 2);
    assert_ne!(new.options[0].key, new.options[1].key);
    assert!(!new.multi && !new.custom && !new.anonymous);
    let three = PollLimits {
        min_answers: 3,
        ..limits()
    };
    assert_eq!(PollForm::new(&three).options.len(), 3);
}

#[test]
fn a_complete_poll_has_no_mistakes() {
    assert!(form(&["Pizza", "Soup", ""]).errors(&limits()).is_empty());
}

#[test]
fn a_question_is_needed_and_counted_in_code_points_without_the_space_around() {
    let error = |question: &str| {
        let mut form = form(&["a", "b"]);
        form.question = question.to_owned();
        form.errors(&limits()).question
    };
    assert_eq!(error("   ").unwrap(), "The poll needs a question.");
    let emoji = "😀".repeat(300);
    assert_eq!(error(&format!(" {emoji} ")), None);
    assert_eq!(
        error(&format!("{emoji}x")).unwrap(),
        "The question can be at most 300 characters."
    );
}

#[test]
fn too_few_different_options_is_the_lists_mistake() {
    let errors = form(&["Pizza", "", "  "]).errors(&limits());
    assert_eq!(
        errors.list.unwrap(),
        "The poll needs at least 2 different options."
    );
}

#[test]
fn of_two_options_that_differ_in_case_and_space_alone_the_later_is_marked() {
    let form = form(&["Pizza", " pizza ", ""]);
    let errors = form.errors(&limits());
    assert_eq!(errors.options.len(), 1);
    assert_eq!(errors.options[&form.options[1].key], "Same as option 1.");
    assert_eq!(
        errors.list.unwrap(),
        "The poll needs at least 2 different options."
    );
}

#[test]
fn a_repeated_option_names_the_row_it_repeats_empty_rows_counted() {
    let form = form(&["", "Soup", "Tea", "SOUP"]);
    let errors = form.errors(&limits());
    assert_eq!(errors.options[&form.options[3].key], "Same as option 2.");
}

#[test]
fn an_option_that_is_too_long_is_marked_on_its_row() {
    let long = form(&[&"x".repeat(101), "Soup", "Tea"]);
    let errors = long.errors(&limits());
    assert_eq!(
        errors.options[&long.options[0].key],
        "Options can be at most 100 characters."
    );
    assert!(
        form(&[&"🍕".repeat(100), "Soup"])
            .errors(&limits())
            .is_empty()
    );
}

#[test]
fn more_options_than_the_server_takes_is_a_mistake() {
    let texts: Vec<String> = (0..21).map(|n| format!("Option {n}")).collect();
    let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
    assert_eq!(
        form(&texts).errors(&limits()).list.unwrap(),
        "A poll can have at most 20 options."
    );
}

#[test]
fn what_is_sent_is_trimmed_and_without_the_empty_rows() {
    let mut form = form(&[" Pizza ", "", "Soup"]);
    form.question = "  Lunch? ".to_owned();
    form.duration_ms = 4 * HOUR;
    form.multi = true;
    form.options[0].emoji = Some("🍕".to_owned());
    let draft = form.draft();
    assert_eq!(draft.question, "Lunch?");
    assert_eq!(
        draft.options,
        [
            ("Pizza".to_owned(), Some("🍕".to_owned())),
            ("Soup".to_owned(), None)
        ]
    );
    assert_eq!(draft.duration_ms, 4 * HOUR);
    assert!(draft.multi && !draft.custom && !draft.anonymous);
    assert_eq!(form.filled().count(), 2);
}

#[test]
fn anonymous_wins_over_added_options_which_the_server_refuses_together() {
    let mut form = form(&["a", "b"]);
    form.anonymous = true;
    form.custom = true;
    let draft = form.draft();
    assert!(draft.anonymous && !draft.custom);
}

#[test]
fn line_breaks_in_a_pasted_question_become_spaces() {
    assert_eq!(single_line("Where\nshould\r\nwe go"), "Where should we go");
}

#[test]
fn an_option_added_from_the_card_is_checked_against_the_poll_it_joins() {
    let answers = [option(1, "Friday", 0), option(2, "Sunday afternoon", 0)];
    let error = |text: &str| new_option_error(text, &answers, &limits());
    assert_eq!(error("  "), None);
    assert_eq!(error("Saturday"), None);
    assert_eq!(
        error(" friday ").unwrap(),
        "That option is already on the poll."
    );
    assert_eq!(
        error(&"x".repeat(101)).unwrap(),
        "Options can be at most 100 characters."
    );
}

#[test]
fn a_refused_option_is_explained_in_its_place_for_the_two_reasons_that_need_it() {
    assert_eq!(
        add_option_error_text("duplicate_poll_option"),
        Some("That option is already on the poll.")
    );
    assert_eq!(
        add_option_error_text("poll_option_limit"),
        Some("This poll has the most options it can take.")
    );
    assert_eq!(add_option_error_text("poll_closed"), None);
    assert_eq!(add_option_error_text(""), None);
}
