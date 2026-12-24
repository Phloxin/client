use pylon_call_api::{ChannelKind, Directory};
use pylon_chat_api::Message;

use super::super::*;
use super::support::{NOW, channel, directory, id, message};

const ME: u64 = 1;
const DM: u64 = 50;
const GENERAL: u64 = 70;

fn known() -> Directory {
    directory(
        vec![
            channel(DM, "", ChannelKind::Direct, &[ME, 2]),
            channel(9, "", ChannelKind::Direct, &[ME, 3]),
            channel(10, "", ChannelKind::Direct, &[ME, 4]),
            channel(GENERAL, "general", ChannelKind::Voice, &[]),
        ],
        &[(2, "Alice"), (3, "Bob")],
    )
}

fn mention(channel: u64, author: u64) -> Message {
    let mut held = message(900, channel, author);
    held.mentions = vec![id(ME)];
    held
}

fn told(bell: &mut Bell, held: &Message, dnd: bool) {
    bell.message(&Arrival::from(held), &id(ME), &known(), dnd, NOW);
}

fn texts(bell: &Bell) -> Vec<&str> {
    bell.entries().iter().map(|n| n.text.as_str()).collect()
}

#[test]
fn the_bell_lists_joins_and_mentions_newest_first() {
    let mut bell = Bell::default();
    bell.joined("Cara", false, NOW);
    told(&mut bell, &mention(GENERAL, 2), false);
    told(&mut bell, &mention(DM, 2), false);
    bell.joined("", false, NOW);
    assert_eq!(
        texts(&bell),
        [
            "Someone joined the server.",
            "You were mentioned in a channel",
            "You were mentioned in general",
            "Cara joined the server.",
        ]
    );
    assert_eq!(bell.entries()[2].channel, Some(id(GENERAL)));
    assert_eq!(bell.entries()[3].channel, None);
    assert_eq!(bell.unread(), 4);
}

#[test]
fn everyone_rings_the_bell_and_our_own_or_an_unnamed_message_does_not() {
    let mut bell = Bell::default();
    told(&mut bell, &message(900, GENERAL, 2), false);
    told(&mut bell, &mention(GENERAL, ME), false);
    assert!(bell.entries().is_empty());
    let mut everyone = message(900, GENERAL, 2);
    everyone.mention_everyone = true;
    told(&mut bell, &everyone, false);
    assert_eq!(bell.entries().len(), 1);
}

#[test]
fn the_bell_keeps_the_last_50() {
    let mut bell = Bell::default();
    for i in 0..=BELL_MAX {
        bell.joined(&format!("n{i}"), false, NOW);
    }
    assert_eq!(BELL_MAX, 50);
    assert_eq!(bell.entries().len(), 50);
    assert_eq!(bell.entries()[0].text, "n50 joined the server.");
    assert_eq!(bell.entries()[49].text, "n1 joined the server.");
}

#[test]
fn a_new_notice_toasts_for_4_s_and_dnd_silences_only_the_toast() {
    let mut bell = Bell::default();
    bell.joined("Cara", false, NOW);
    assert_eq!(TOAST_MS, 4_000);
    assert_eq!(bell.toast_ends_ms(), Some(NOW + 4_000));
    assert!(bell.toast(NOW + 3_999).is_some());
    assert!(bell.toast(NOW + 4_000).is_none());

    let mut quiet = Bell::default();
    quiet.joined("Cara", true, NOW);
    assert!(quiet.toast(NOW).is_none());
    assert_eq!((quiet.unread(), quiet.entries().len()), (1, 1));
}

#[test]
fn opening_the_panel_clears_the_count_and_clear_all_empties_it() {
    let mut bell = Bell::default();
    bell.joined("Cara", false, NOW);
    bell.set_open(true);
    assert!(bell.is_open());
    assert_eq!(bell.unread(), 0);
    assert!(bell.toast(NOW).is_none());
    bell.joined("Dan", false, NOW);
    assert_eq!(bell.unread(), 0);
    assert!(bell.toast(NOW).is_none());
    bell.clear();
    assert!(bell.entries().is_empty());
    bell.set_open(false);
    assert!(bell.toast(NOW).is_none());
}

fn inbox_at<'a>(me: &'a pylon_chat_api::ClientId, directory: &'a Directory) -> InboxMessage<'a> {
    InboxMessage {
        me,
        directory,
        reading: false,
        in_call: None,
        poll_comment: false,
        dnd: false,
        now_ms: NOW,
    }
}

fn arrive(inbox: &mut Inbox, held: &Message, change: impl FnOnce(&mut InboxMessage<'_>)) {
    let me = id(ME);
    let directory = known();
    let mut at = inbox_at(&me, &directory);
    change(&mut at);
    inbox.message(&Arrival::from(held), &at);
}

fn alerts(inbox: &Inbox) -> Vec<&str> {
    inbox.alerts().iter().map(|a| a.text.as_str()).collect()
}

#[test]
fn each_kind_of_news_in_a_dm_has_its_words() {
    use pylon_chat_api::MessageKind;
    let cases = [
        (MessageKind::Default, "Alice sent you a direct message"),
        (MessageKind::Poke, "Alice poked you"),
        (MessageKind::CallStarted, "Alice started a call"),
        (MessageKind::Interactable, "Alice sent a poll"),
        (MessageKind::Activity, "Alice started Uno"),
    ];
    for (kind, text) in cases {
        let mut inbox = Inbox::default();
        let mut held = message(900, DM, 2);
        held.kind = kind;
        held.label = Some("Uno".to_owned());
        arrive(&mut inbox, &held, |_| {});
        assert_eq!(alerts(&inbox), [text]);
        assert_eq!(inbox.alerts()[0].channel, id(DM));
        assert_eq!(inbox.alerts()[0].author, Some(id(2)));
    }
}

#[test]
fn nothing_is_listed_for_our_own_a_channel_a_chat_being_read_or_a_poll_comment() {
    use pylon_chat_api::MessageKind;
    let mut inbox = Inbox::default();
    arrive(&mut inbox, &message(900, DM, ME), |_| {});
    arrive(&mut inbox, &message(900, GENERAL, 2), |_| {});
    arrive(&mut inbox, &message(900, DM, 2), |at| at.reading = true);
    arrive(&mut inbox, &message(900, DM, 2), |at| {
        at.poll_comment = true
    });
    let mut ended = message(900, DM, 2);
    ended.kind = MessageKind::CallEnded;
    arrive(&mut inbox, &ended, |_| {});
    let mut started = message(900, DM, 2);
    started.kind = MessageKind::CallStarted;
    let in_it = id(DM);
    let me = id(ME);
    let directory = known();
    let at = InboxMessage {
        in_call: Some(&in_it),
        ..inbox_at(&me, &directory)
    };
    inbox.message(&Arrival::from(&started), &at);
    assert!(inbox.alerts().is_empty());
}

#[test]
fn a_dm_has_one_alert_and_the_newest_dm_is_on_top() {
    let mut inbox = Inbox::default();
    arrive(&mut inbox, &message(900, DM, 2), |_| {});
    arrive(&mut inbox, &message(901, 9, 3), |_| {});
    arrive(&mut inbox, &message(902, 10, 4), |_| {});
    assert_eq!(
        inbox
            .alerts()
            .iter()
            .map(|a| a.channel.clone())
            .collect::<Vec<_>>(),
        [id(10), id(9), id(DM)]
    );
    let mut poke = message(903, DM, 2);
    poke.kind = pylon_chat_api::MessageKind::Poke;
    arrive(&mut inbox, &poke, |_| {});
    assert_eq!(
        inbox
            .alerts()
            .iter()
            .map(|a| a.channel.clone())
            .collect::<Vec<_>>(),
        [id(DM), id(10), id(9)]
    );
    assert_eq!(alerts(&inbox)[0], "Alice poked you");
    assert_eq!(inbox.unread(), 4);
}

#[test]
fn dnd_keeps_the_alert_and_the_count_without_the_toast() {
    let mut inbox = Inbox::default();
    arrive(&mut inbox, &message(900, DM, 2), |at| at.dnd = true);
    assert!(inbox.toast(NOW).is_none());
    assert_eq!((inbox.alerts().len(), inbox.unread()), (1, 1));
    arrive(&mut inbox, &message(901, 9, 3), |_| {});
    assert_eq!(inbox.toast(NOW).unwrap().channel, id(9));
    assert_eq!(inbox.toast_ends_ms(), Some(NOW + TOAST_MS));
}

#[test]
fn a_missed_call_takes_the_place_of_the_dms_alert() {
    let mut inbox = Inbox::default();
    arrive(&mut inbox, &message(900, DM, 2), |_| {});
    inbox.missed_call(&id(DM), &id(2), &known(), false, NOW);
    assert_eq!(alerts(&inbox), ["Missed call from Alice"]);
    inbox.missed_call(&id(9), &id(99), &known(), false, NOW);
    assert_eq!(alerts(&inbox)[0], "Missed call from Someone");
}

#[test]
fn the_unread_dms_of_a_snapshot_go_on_top_and_replace_what_was_held() {
    let mut inbox = Inbox::default();
    arrive(&mut inbox, &message(900, DM, 2), |_| {});
    arrive(&mut inbox, &message(901, 10, 4), |_| {});
    inbox.set_open(true);
    inbox.set_open(false);
    let me = id(ME);
    let unread = |channel: &_| *channel == id(DM) || *channel == id(9) || *channel == id(GENERAL);
    inbox.seed_unread(&known(), &me, unread, false, NOW);
    assert_eq!(
        inbox
            .alerts()
            .iter()
            .map(|a| a.channel.clone())
            .collect::<Vec<_>>(),
        [id(DM), id(9), id(10)]
    );
    assert_eq!(
        alerts(&inbox)[..2],
        [
            "Alice sent you a direct message",
            "Bob sent you a direct message"
        ]
    );
    // One DM was not listed: that counts as news. The same snapshot again does not.
    assert_eq!(inbox.unread(), 1);
    inbox.seed_unread(&known(), &me, unread, false, NOW);
    assert_eq!(inbox.unread(), 1);
    assert_eq!(inbox.alerts().len(), 3);
}

#[test]
fn reading_a_dm_removes_its_alert_and_opening_one_clears_the_count() {
    let mut inbox = Inbox::default();
    arrive(&mut inbox, &message(900, DM, 2), |_| {});
    arrive(&mut inbox, &message(901, 9, 3), |_| {});
    let first = inbox.alerts()[0].id;
    inbox.set_open(true);
    assert_eq!(inbox.open_alert(first).unwrap().channel, id(9));
    assert!(!inbox.is_open());
    assert_eq!(inbox.unread(), 0);
    assert_eq!(inbox.open_alert(12345), None);
    inbox.read(|channel| *channel == id(9));
    assert_eq!(inbox.alerts().len(), 1);
    inbox.clear();
    assert!(inbox.alerts().is_empty());
}
