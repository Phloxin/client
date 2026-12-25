//! The messages the server writes into a channel for an activity room (docs/API.md "Activities").
//! An `activity` message is one card per room that changes in place when the room ends.

use std::collections::HashMap;

use crate::types::{ActivityCard, ActivityResult, ActivityRoom, ClientId, RoomId};

/// The picture an activity has on its card and its tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActivityIcon {
    TicTacToe,
    Circles,
    Cards,
    Chess,
    Tv,
    Spade,
    PokerChip,
    Chalkboard,
    Clover,
    Spy,
    /// An activity this client has no picture for.
    Gamepad,
}

/// How an activity looks. The name shown is always the server's, never one from here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActivityType {
    pub icon: ActivityIcon,
    /// What its participants did, once it is over: "4 played".
    pub ended_verb: &'static str,
}

pub const FALLBACK_ACTIVITY_TYPE: ActivityType = ActivityType {
    icon: ActivityIcon::Gamepad,
    ended_verb: "took part",
};

/// The look of the activity with the server's id `activity_id`.
pub fn activity_type(activity_id: &str) -> ActivityType {
    let (icon, ended_verb) = match activity_id {
        "tic_tac_toe" => (ActivityIcon::TicTacToe, "played"),
        "connect4" => (ActivityIcon::Circles, "played"),
        "uno" => (ActivityIcon::Cards, "played"),
        "chess" => (ActivityIcon::Chess, "played"),
        "watch_together" => (ActivityIcon::Tv, "watched"),
        "blackjack" => (ActivityIcon::Spade, "played"),
        "poker" => (ActivityIcon::PokerChip, "played"),
        "whiteboard" => (ActivityIcon::Chalkboard, "joined"),
        "lucky_seven" => (ActivityIcon::Clover, "played"),
        "codewords" => (ActivityIcon::Spy, "played"),
        _ => return FALLBACK_ACTIVITY_TYPE,
    };
    ActivityType { icon, ended_verb }
}

/// Whether a message of this `kind` is an activity card.
pub fn is_activity_message(kind: &str) -> bool {
    kind == "activity"
}

/// The line a card reads as in a reply preview. `author_name` is the room creator's.
pub fn activity_message_label(card: &ActivityCard, author_name: &str, is_own: bool) -> String {
    let who = if is_own { "You" } else { author_name };
    format!("{who} started {}", card.name)
}

/// The DM inbox alert for a started card.
pub fn activity_alert_text(card: &ActivityCard, author_name: &str) -> String {
    activity_message_label(card, author_name, false)
}

/// Highest score first, ties in the server's order. None when there is nothing to rank.
pub fn sort_results(results: Option<&[ActivityResult]>) -> Option<Vec<ActivityResult>> {
    let mut sorted = results.filter(|results| !results.is_empty())?.to_vec();
    sorted.sort_by_key(|result| std::cmp::Reverse(result.score));
    Some(sorted)
}

/// A score as the scoreboard prints it, with thousands separators (1,005). A negative one gets a
/// real minus sign (U+2212) rather than a hyphen. `signed` is set on a card where some score is
/// negative: positive scores then get a `+`.
pub fn format_score(score: i64, signed: bool) -> String {
    let digits = score.unsigned_abs().to_string();
    let mut text = String::new();
    if score < 0 {
        text.push('\u{2212}');
    } else if signed && score > 0 {
        text.push('+');
    }
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    text
}

/// A card with some score below 0 prints its scores signed.
pub fn has_signed_scores(sorted: &[ActivityResult]) -> bool {
    sorted.iter().any(|result| result.score < 0)
}

/// The top row earns the trophy only when nobody shares its score.
pub fn has_trophy(sorted: &[ActivityResult]) -> bool {
    match sorted {
        [] => false,
        [_] => true,
        [first, second, ..] => first.score != second.score,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CardStatus {
    Live,
    Ended,
}

/// What the lower part of a card shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CardFooter {
    /// Who is in the open room.
    Room,
    /// The ranked results.
    Scoreboard,
    /// Who was there, where nothing was scored.
    Participants,
}

/// What an `activity` card draws.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityCardModel {
    pub status: CardStatus,
    pub name: String,
    pub activity_id: String,
    pub room_id: RoomId,
    /// Milliseconds since the Unix epoch, as `ended_at`.
    pub started_at: u64,
    pub ended_at: Option<u64>,
    pub duration_ms: Option<u64>,
    pub detail: Option<String>,
    pub participants: Vec<ClientId>,
    /// Ranked; see `sort_results`.
    pub results: Option<Vec<ActivityResult>>,
    pub signed: bool,
    pub trophy: bool,
    pub summary: Option<String>,
    pub footer: Option<CardFooter>,
}

/// What the card of a message sent at `started_at` draws. `room` is its open room, None when the
/// channel's room list has none. An `ended` on the card wins over a room that is still listed; with
/// neither, the card is over and nothing more is known.
pub fn activity_card_model(
    card: &ActivityCard,
    started_at: u64,
    room: Option<&ActivityRoom>,
) -> ActivityCardModel {
    let text = |value: &Option<String>| value.clone().filter(|text| !text.is_empty());
    let ended = card.ended.as_ref();
    let live = room.filter(|_| ended.is_none());
    let results = ended.and_then(|ended| sort_results(ended.results.as_deref()));
    let ranked = results.as_deref().unwrap_or_default();
    ActivityCardModel {
        status: if live.is_some() {
            CardStatus::Live
        } else {
            CardStatus::Ended
        },
        name: card.name.clone(),
        activity_id: card.activity_id.clone(),
        room_id: card.room_id.clone(),
        started_at,
        ended_at: ended.map(|ended| started_at.saturating_add(ended.duration_ms)),
        duration_ms: ended.map(|ended| ended.duration_ms),
        detail: live.and_then(|room| text(&room.detail)),
        participants: match (live, ended) {
            (Some(room), _) => room.clients.clone(),
            (None, Some(ended)) => ended.participants.clone(),
            (None, None) => Vec::new(),
        },
        signed: has_signed_scores(ranked),
        trophy: has_trophy(ranked),
        summary: ended.and_then(|ended| text(&ended.summary)),
        footer: if live.is_some() {
            Some(CardFooter::Room)
        } else if results.is_some() {
            Some(CardFooter::Scoreboard)
        } else {
            ended.map(|_| CardFooter::Participants)
        },
        results,
    }
}

/// m:ss, or h:mm:ss from an hour up.
fn format_duration(ms: u64) -> String {
    let total = ms / 1000;
    let (hours, minutes, seconds) = (total / 3600, total % 3600 / 60, total % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// The line under the card's name. `format_time` is the chat's message time format.
pub fn activity_card_meta(
    model: &ActivityCardModel,
    creator_name: &str,
    is_own: bool,
    format_time: impl Fn(u64) -> String,
) -> String {
    let started = format_time(model.started_at);
    if let (CardStatus::Ended, Some(ended_at), Some(duration_ms)) =
        (model.status, model.ended_at, model.duration_ms)
    {
        let ended = format_time(ended_at);
        return format!("{started} to {ended} · {}", format_duration(duration_ms));
    }
    let who = if is_own { "you" } else { creator_name };
    format!("Started by {who} at {started}")
}

/// The label beside the footer's avatar stack. `verb` is the activity's ended verb.
pub fn activity_footer_label(model: &ActivityCardModel, verb: &str) -> String {
    let n = model.participants.len();
    match (model.footer, n, &model.summary) {
        (Some(CardFooter::Room), 0, _) => "No one here yet".to_owned(),
        (Some(CardFooter::Room), _, _) => format!("{n} in room"),
        (_, 0, _) => "No one joined".to_owned(),
        (_, _, Some(summary)) => format!("{n} {verb} · {summary}"),
        (_, _, None) => format!("{n} {verb}"),
    }
}

/// A member as a card shows them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardClient {
    pub name: String,
    pub avatar: Option<String>,
    /// Stands in for the avatar.
    pub initial: String,
}

/// The roster by client id.
#[derive(Debug, Clone, Default)]
pub struct ClientLookup(HashMap<ClientId, CardClient>);

impl ClientLookup {
    /// From the roster's ids, names and avatars.
    pub fn new(roster: impl IntoIterator<Item = (ClientId, String, Option<String>)>) -> Self {
        let clients = roster.into_iter().map(|(id, name, avatar)| {
            let name = if name.is_empty() {
                "Unknown".to_owned()
            } else {
                name
            };
            let initial = name.chars().take(1).flat_map(char::to_uppercase).collect();
            let avatar = avatar.filter(|avatar| !avatar.is_empty());
            let client = CardClient {
                name,
                avatar,
                initial,
            };
            (id, client)
        });
        Self(clients.collect())
    }

    /// A client not in the roster is "Unknown".
    pub fn get(&self, id: &ClientId) -> CardClient {
        self.0.get(id).cloned().unwrap_or_else(|| CardClient {
            name: "Unknown".to_owned(),
            avatar: None,
            initial: "?".to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    const STARTED: u64 = 1_000_000;

    fn id(n: u64) -> ClientId {
        ClientId::from(n)
    }

    fn ids(list: &[u64]) -> Vec<ClientId> {
        list.iter().copied().map(id).collect()
    }

    fn card_with(extra: Value) -> ActivityCard {
        let mut card = json!({"room_id": "r1", "activity_id": "chess", "name": "Chess"});
        let extra = extra.as_object().unwrap().clone();
        card.as_object_mut().unwrap().extend(extra);
        serde_json::from_value(card).unwrap()
    }

    fn card() -> ActivityCard {
        card_with(json!({}))
    }

    fn ended_card(extra: Value) -> ActivityCard {
        let mut ended = json!({"duration_ms": 252_000, "participants": []});
        let extra = extra.as_object().unwrap().clone();
        ended.as_object_mut().unwrap().extend(extra);
        card_with(json!({"ended": ended}))
    }

    fn open_room(extra: Value) -> ActivityRoom {
        let mut room = json!({
            "id": "r1", "channel_id": "1", "activity_id": "chess", "creator": "1",
            "clients": ["1", "2"], "opened_at": STARTED
        });
        let extra = extra.as_object().unwrap().clone();
        room.as_object_mut().unwrap().extend(extra);
        serde_json::from_value(room).unwrap()
    }

    fn live(room: Value) -> ActivityCardModel {
        activity_card_model(&card(), STARTED, Some(&open_room(room)))
    }

    fn ended(extra: Value) -> ActivityCardModel {
        activity_card_model(&ended_card(extra), STARTED, None)
    }

    fn result(client: u64, score: i64) -> ActivityResult {
        ActivityResult {
            client_id: id(client),
            score,
        }
    }

    /// Results as the server writes them, from (client, score).
    fn wire_results(results: &[(u64, i64)]) -> Value {
        results
            .iter()
            .map(|(client, score)| json!({"client_id": client.to_string(), "score": score}))
            .collect()
    }

    fn scores(model: &ActivityCardModel) -> Vec<i64> {
        let results = model.results.as_ref().unwrap();
        results.iter().map(|result| result.score).collect()
    }

    fn printed(model: &ActivityCardModel) -> Vec<String> {
        scores(model)
            .into_iter()
            .map(|score| format_score(score, model.signed))
            .collect()
    }

    #[test]
    fn only_the_activity_kind_is_an_activity_message() {
        assert!(is_activity_message("activity"));
        assert!(!is_activity_message("call_started"));
        assert!(!is_activity_message("default"));
        assert!(!is_activity_message(""));
    }

    #[test]
    fn a_card_with_an_open_room_is_live_and_shows_the_room() {
        let model = live(json!({}));
        assert_eq!(model.status, CardStatus::Live);
        assert_eq!(model.name, "Chess");
        assert_eq!(model.activity_id, "chess");
        assert_eq!(model.room_id.as_str(), "r1");
        assert_eq!(model.started_at, STARTED);
        assert_eq!(model.ended_at, None);
        assert_eq!(model.duration_ms, None);
        assert_eq!(model.participants, ids(&[1, 2]));
        assert_eq!(model.results, None);
        assert_eq!(model.footer, Some(CardFooter::Room));
        assert_eq!(model.detail, None);
    }

    #[test]
    fn a_live_card_carries_the_room_detail() {
        let model = live(json!({"detail": "Now playing: Watches"}));
        assert_eq!(model.detail.as_deref(), Some("Now playing: Watches"));
        assert_eq!(live(json!({"detail": ""})).detail, None);
    }

    #[test]
    fn an_ended_card_has_its_times_its_duration_and_the_participants() {
        let model = ended(json!({"participants": ["2", "1"]}));
        assert_eq!(model.status, CardStatus::Ended);
        assert_eq!(model.ended_at, Some(1_252_000));
        assert_eq!(model.duration_ms, Some(252_000));
        assert_eq!(model.participants, ids(&[2, 1]));
        assert_eq!(model.detail, None);
    }

    #[test]
    fn ended_wins_over_a_room_still_in_the_list() {
        let model = activity_card_model(
            &ended_card(json!({"participants": ["1"]})),
            STARTED,
            Some(&open_room(json!({"detail": "x"}))),
        );
        assert_eq!(model.status, CardStatus::Ended);
        assert_eq!(model.participants, ids(&[1]));
        assert_eq!(model.detail, None);
        assert_eq!(model.footer, Some(CardFooter::Participants));
    }

    #[test]
    fn no_ended_and_no_room_is_ended_with_nothing_known() {
        let model = activity_card_model(&card(), STARTED, None);
        assert_eq!(model.status, CardStatus::Ended);
        assert_eq!(model.ended_at, None);
        assert_eq!(model.duration_ms, None);
        assert!(model.participants.is_empty());
        assert_eq!(model.results, None);
        assert_eq!(model.summary, None);
        assert_eq!(model.footer, None);
    }

    #[test]
    fn one_clear_top_score_gets_the_scoreboard_and_the_trophy() {
        let model = ended(json!({
            "participants": ["1", "2"],
            "results": wire_results(&[(2, 1), (1, 3)])
        }));
        assert_eq!(model.footer, Some(CardFooter::Scoreboard));
        assert_eq!(model.results, Some(vec![result(1, 3), result(2, 1)]));
        assert!(model.trophy);
    }

    #[test]
    fn a_tie_for_first_gets_no_trophy() {
        let model = ended(json!({"results": wire_results(&[(1, 2), (2, 2), (3, 1)])}));
        assert!(!model.trophy);
        assert_eq!(
            model.results,
            Some(vec![result(1, 2), result(2, 2), result(3, 1)])
        );
    }

    #[test]
    fn more_than_four_results_are_all_kept_sorted() {
        let results = wire_results(&[(1, 1), (2, 5), (3, 0), (4, 3), (5, 4), (6, 2)]);
        let model = ended(json!({ "results": results }));
        assert_eq!(scores(&model), [5, 4, 3, 2, 1, 0]);
    }

    #[test]
    fn the_sort_puts_zero_scores_last_and_keeps_ties_in_server_order() {
        let sorted = sort_results(Some(&[
            result(10, 0),
            result(1, 2),
            result(11, 0),
            result(2, 2),
            result(7, 1),
        ]));
        assert_eq!(
            sorted,
            Some(vec![
                result(1, 2),
                result(2, 2),
                result(7, 1),
                result(10, 0),
                result(11, 0)
            ])
        );
        assert_eq!(sort_results(None), None);
        assert_eq!(sort_results(Some(&[])), None);
    }

    #[test]
    fn negative_scores_rank_below_zero_the_most_behind_last() {
        let sorted = sort_results(Some(&[
            result(1, -2000),
            result(2, 0),
            result(3, 1005),
            result(4, -5),
        ]))
        .unwrap();
        assert_eq!(
            sorted,
            [
                result(3, 1005),
                result(2, 0),
                result(4, -5),
                result(1, -2000)
            ]
        );
        assert!(has_trophy(&sorted));
        // Everyone behind but one tie at the top still has no trophy.
        let tied = sort_results(Some(&[result(1, -5), result(2, -5), result(3, -10)])).unwrap();
        assert!(!has_trophy(&tied));
    }

    #[test]
    fn a_score_prints_with_thousands_separators_and_a_real_minus_sign() {
        for (score, text) in [
            (-2000, "−2,000"),
            (-5, "−5"),
            (0, "0"),
            (3, "3"),
            (999, "999"),
            (1005, "1,005"),
            (1_234_567, "1,234,567"),
            (-40, "−40"),
            (i64::MIN, "−9,223,372,036,854,775,808"),
        ] {
            assert_eq!(format_score(score, false), text);
        }
    }

    #[test]
    fn a_signed_score_puts_a_plus_on_the_positive_ones_only() {
        assert_eq!(format_score(1005, true), "+1,005");
        assert_eq!(format_score(3, true), "+3");
        assert_eq!(format_score(0, true), "0");
        assert_eq!(format_score(-1005, true), "−1,005");
        assert_eq!(format_score(1005, false), "1,005");
    }

    #[test]
    fn a_card_is_signed_when_any_score_on_it_is_negative() {
        let net = ended(json!({"results": wire_results(&[(1, -1005), (2, 1005), (3, 0)])}));
        assert!(net.signed);
        assert_eq!(printed(&net), ["+1,005", "0", "−1,005"]);
        let wins = ended(json!({"results": wire_results(&[(1, 3), (2, 0)])}));
        assert!(!wins.signed);
        assert_eq!(printed(&wins), ["3", "0"]);
        assert!(!ended(json!({})).signed);
    }

    #[test]
    fn the_trophy_needs_a_single_holder_of_the_top_score() {
        assert!(has_trophy(&[result(1, 1)]));
        assert!(has_trophy(&[result(1, 3), result(2, 0)]));
        assert!(!has_trophy(&[result(1, 0), result(2, 0)]));
        assert!(!has_trophy(&[]));
    }

    #[test]
    fn empty_results_means_no_scoreboard() {
        let model = ended(json!({"participants": ["1"], "results": []}));
        assert_eq!(model.results, None);
        assert_eq!(model.footer, Some(CardFooter::Participants));
    }

    #[test]
    fn ended_without_results_labels_the_participants_with_the_verb_and_the_summary() {
        let four = json!(["1", "2", "3", "4"]);
        let plain = ended(json!({"participants": four}));
        assert_eq!(activity_footer_label(&plain, "watched"), "4 watched");
        let summed = ended(json!({"participants": four, "summary": "3 videos"}));
        assert_eq!(summed.summary.as_deref(), Some("3 videos"));
        assert_eq!(
            activity_footer_label(&summed, "watched"),
            "4 watched · 3 videos"
        );
    }

    #[test]
    fn participant_counts_of_one_none_and_many() {
        let one = ended(json!({"participants": ["1"]}));
        assert_eq!(activity_footer_label(&one, "played"), "1 played");
        let none = ended(json!({"participants": [], "summary": "2 videos"}));
        assert_eq!(activity_footer_label(&none, "played"), "No one joined");
        let many = ended(json!({"participants": ["1", "2", "3", "4", "5"]}));
        assert_eq!(many.participants.len(), 5);
        assert_eq!(activity_footer_label(&many, "played"), "5 played");
    }

    #[test]
    fn the_live_footer_counts_who_is_in_the_room() {
        let label = |room| activity_footer_label(&live(room), "played");
        assert_eq!(label(json!({})), "2 in room");
        assert_eq!(label(json!({"clients": []})), "No one here yet");
        assert_eq!(label(json!({"clients": ["1", "2", "3", "4"]})), "4 in room");
    }

    #[test]
    fn an_unknown_activity_id_keeps_the_server_name_and_falls_back_on_the_look() {
        let darts = card_with(json!({"activity_id": "darts", "name": "Darts"}));
        let model = activity_card_model(&darts, STARTED, Some(&open_room(json!({}))));
        assert_eq!(model.name, "Darts");
        assert_eq!(model.activity_id, "darts");
        assert_eq!(activity_type("darts"), FALLBACK_ACTIVITY_TYPE);
        assert_eq!(activity_type("toString"), FALLBACK_ACTIVITY_TYPE);
        assert_eq!(activity_type("darts").ended_verb, "took part");
        assert_eq!(activity_type("watch_together").ended_verb, "watched");
        assert_eq!(activity_type("whiteboard").ended_verb, "joined");
        assert_eq!(activity_type("chess").ended_verb, "played");
        assert_ne!(activity_type("chess").icon, FALLBACK_ACTIVITY_TYPE.icon);
    }

    #[test]
    fn the_meta_line_reads_from_the_viewer_side() {
        let meta = |model: &ActivityCardModel, is_own| {
            activity_card_meta(model, "Alice", is_own, |ts| format!("t{ts}"))
        };
        let open = live(json!({}));
        assert_eq!(meta(&open, false), "Started by Alice at t1000000");
        assert_eq!(meta(&open, true), "Started by you at t1000000");
        assert_eq!(
            meta(&ended(json!({})), false),
            "t1000000 to t1252000 · 4:12"
        );
        let unknown = activity_card_model(&card(), STARTED, None);
        assert_eq!(meta(&unknown, false), "Started by Alice at t1000000");
    }

    #[test]
    fn a_duration_shows_hours_only_from_an_hour_up() {
        assert_eq!(format_duration(999), "0:00");
        assert_eq!(format_duration(65_000), "1:05");
        assert_eq!(format_duration(3_599_999), "59:59");
        assert_eq!(format_duration(3_725_000), "1:02:05");
    }

    #[test]
    fn a_card_reads_as_a_started_line_in_a_reply_and_an_alert_ended_or_not() {
        let over = ended_card(json!({}));
        assert_eq!(
            activity_message_label(&card(), "Alice", false),
            "Alice started Chess"
        );
        assert_eq!(
            activity_message_label(&card(), "Alice", true),
            "You started Chess"
        );
        assert_eq!(
            activity_message_label(&over, "Alice", false),
            "Alice started Chess"
        );
        assert_eq!(activity_alert_text(&card(), "Alice"), "Alice started Chess");
        assert_eq!(activity_alert_text(&over, "Alice"), "Alice started Chess");
    }

    #[test]
    fn the_roster_lookup_knows_its_clients_and_no_one_else() {
        let client = |name: &str, avatar: Option<&str>, initial: &str| CardClient {
            name: name.to_owned(),
            avatar: avatar.map(str::to_owned),
            initial: initial.to_owned(),
        };
        // The server may write an id as a number or as a string; both name the same client.
        let five: ClientId = serde_json::from_value(json!(5)).unwrap();
        let lookup = ClientLookup::new([
            (five, "alice".to_owned(), Some("a.png".to_owned())),
            (id(6), "Bob".to_owned(), None),
            (id(7), String::new(), Some(String::new())),
        ]);
        let text_five: ClientId = serde_json::from_value(json!("5")).unwrap();
        assert_eq!(lookup.get(&text_five), client("alice", Some("a.png"), "A"));
        assert_eq!(lookup.get(&id(6)), client("Bob", None, "B"));
        assert_eq!(lookup.get(&id(7)), client("Unknown", None, "U"));
        assert_eq!(lookup.get(&id(9)), client("Unknown", None, "?"));
        assert_eq!(
            ClientLookup::default().get(&id(1)),
            client("Unknown", None, "?")
        );
    }
}
