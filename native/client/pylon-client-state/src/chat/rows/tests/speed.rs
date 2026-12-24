use std::time::{Duration, Instant};

use pylon_chat_api::{ChatEvent, Message};

use super::support::*;
use crate::chat::rows::{ChatRows, RowsChange};

/// The bound only catches a cost that grows with the square of the rows: this also runs in
/// unoptimised builds on busy machines. The figure is printed.
#[test]
fn five_hundred_rows_with_fifty_changes_are_made_and_compared_quickly() {
    let at = ms("2026-12-20T00:00:00Z");
    let message = |n: u64| -> Message {
        let mut message = msg(1000 + n, at + n * 150_000);
        message.author_id = client(2 + n / 4 % 3);
        message.content = format!("Message {n}, about as long as people write them in a chat.");
        if n.is_multiple_of(5) {
            message.reactions = vec![chip("👍", 2)];
        }
        if n.is_multiple_of(10) {
            message.reply = Some(quote(1000 + n / 2, "an earlier message, <@2>"));
        }
        message
    };
    let mut chat = chat((0..500).map(message).collect());
    let zone = new_york();
    let context = context(&zone);
    let mut rows = ChatRows::new();
    rows.update(&chat, 1, &chan(), &context);
    assert!(rows.rows(1, &chan()).len() > 500);

    let mut best = Duration::MAX;
    let mut idle = Duration::MAX;
    for round in 0..20 {
        for n in 0..50 {
            let mut message = message(n * 10);
            message.content.push_str(&round.to_string());
            let channel = chan();
            chat.handle(EPOCH, ChatEvent::MessageUpdated { channel, message });
        }
        let start = Instant::now();
        let change = rows.update(&chat, 1, &chan(), &context);
        best = best.min(start.elapsed());
        let RowsChange::Edit(edit) = change else {
            panic!("the list is the same one");
        };
        assert_eq!((edit.splices.len(), edit.changed.len()), (0, 50));
        let start = Instant::now();
        let change = rows.update(&chat, 1, &chan(), &context);
        idle = idle.min(start.elapsed());
        assert_eq!(change, RowsChange::Edit(Default::default()));
    }
    println!("500 rows, 50 changed: {best:?}; nothing changed: {idle:?}");
    assert!(best < Duration::from_millis(250), "{best:?}");
}
