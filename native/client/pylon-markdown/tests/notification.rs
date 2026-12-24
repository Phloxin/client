use pylon_markdown::{
    CONNECTION_LOST_TITLE, PREVIEW_MAX, TITLE_MAX, call_body, call_title, channel_join_title,
    clip_text, connection_lost_body, dm_title, mention_title, message_preview, poke_title,
    removed_title, role_title, stream_started_title,
};

fn names(id: &str) -> Option<String> {
    match id {
        "1" => Some("Alice".to_owned()),
        "22" => Some("Bob".to_owned()),
        _ => None,
    }
}

fn no_names(_: &str) -> Option<String> {
    None
}

fn preview(source: &str) -> String {
    message_preview(source, 0, PREVIEW_MAX, no_names)
}

#[test]
fn mentions_read_as_names_and_an_unknown_id_as_unknown() {
    let named = |source| message_preview(source, 0, PREVIEW_MAX, names);
    assert_eq!(named("hey <@1> and <@22>"), "hey @Alice and @Bob");
    assert_eq!(named("ping <@999>"), "ping @unknown");
    assert_eq!(preview("ping <@1>"), "ping @unknown");
    assert_eq!(named("@everyone look"), "@everyone look");
}

#[test]
fn a_name_is_not_read_as_markdown() {
    let odd = |id: &str| (id == "5").then(|| "__init__".to_owned());
    assert_eq!(
        message_preview("hi <@5>", 0, PREVIEW_MAX, odd),
        "hi @__init__"
    );
}

#[test]
fn the_inline_markdown_the_chat_draws_is_removed() {
    assert_eq!(
        preview("**bold** *em* _em_ __under__ ~~gone~~"),
        "bold em em under gone"
    );
    assert_eq!(preview("run `npm test` now"), "run npm test now");
    assert_eq!(
        preview("see [the docs](https://example.com/docs)"),
        "see the docs"
    );
    assert_eq!(preview("<https://example.com>"), "https://example.com");
    assert_eq!(preview("a \\*literal\\* star"), "a *literal* star");
    assert_eq!(preview("***both***"), "both");
}

#[test]
fn markers_the_chat_shows_as_written_stay() {
    assert_eq!(preview("snake_case_name"), "snake_case_name");
    assert_eq!(preview("a ~ b"), "a ~ b");
    assert_eq!(preview("# Heading"), "# Heading");
    assert_eq!(preview("> quoted"), "> quoted");
}

#[test]
fn code_blocks_and_diagrams_read_as_one_word() {
    assert_eq!(
        preview("look:\n```js\nconst a = 1\n```\nok"),
        "look: [code] ok"
    );
    assert_eq!(preview("```\nplain\n```"), "[code]");
    assert_eq!(preview("~~~py\nx = 1\n~~~"), "[code]");
    assert_eq!(preview("```mermaid\ngraph TD\nA-->B\n```"), "[diagram]");
    assert_eq!(preview("```Mermaid\ngraph TD\n```"), "[diagram]");
    assert_eq!(
        preview("one\n```\na\n```\ntwo\n```mermaid\nb\n```"),
        "one [code] two [diagram]"
    );
}

#[test]
fn whitespace_collapses() {
    assert_eq!(
        preview("  line one\n\n  line two\tend  "),
        "line one line two end"
    );
    assert_eq!(preview("soft  \nbreak"), "soft break");
}

#[test]
fn long_text_is_cut_at_a_character_boundary_with_an_ellipsis() {
    let cut = preview(&"word ".repeat(60));
    assert!(cut.ends_with('…'));
    assert!(cut.chars().count() <= 120);
    assert_eq!(preview(&"x".repeat(120)), "x".repeat(120));
    assert_eq!(preview(&"x".repeat(121)), format!("{}…", "x".repeat(119)));
    // Emoji with a skin tone, one character as a person sees it, are never split.
    let thumbs = "👍🏽".repeat(10);
    assert_eq!(
        message_preview(&thumbs, 0, 5, no_names),
        format!("{}…", "👍🏽".repeat(4))
    );
    assert_eq!(clip_text("abc", 3), "abc");
    assert_eq!(clip_text("abcd", 3), "ab…");
}

#[test]
fn a_message_with_only_files_says_how_many() {
    let files = |source, count| message_preview(source, count, PREVIEW_MAX, no_names);
    assert_eq!(files("", 1), "Sent a file");
    assert_eq!(files("   ", 3), "Sent 3 files");
    assert_eq!(files("", 2), "Sent 2 files");
    // Text wins over the files.
    assert_eq!(files("look", 1), "look");
}

#[test]
fn an_empty_message_has_an_empty_preview() {
    assert_eq!(preview(""), "");
    assert_eq!(message_preview("", 0, PREVIEW_MAX, no_names), "");
    assert_eq!(poke_title("Alice"), "Alice poked you");
}

#[test]
fn titles_for_each_event() {
    assert_eq!(dm_title("Alice", ""), "Alice");
    assert_eq!(dm_title("Alice", "Game night"), "Alice in Game night");
    assert_eq!(
        mention_title("Alice", "general", false),
        "Alice mentioned you in #general"
    );
    assert_eq!(
        mention_title("Alice", "general", true),
        "Alice mentioned @everyone in #general"
    );
    assert_eq!(call_title("Bob"), "Bob is calling you");
    assert_eq!(call_body("Game night"), "Game night");
    assert_eq!(call_body(""), "Direct call");
    assert_eq!(
        removed_title("Pylon HQ", false),
        "You were kicked from Pylon HQ"
    );
    assert_eq!(
        removed_title("Pylon HQ", true),
        "You were banned from Pylon HQ"
    );
    assert_eq!(CONNECTION_LOST_TITLE, "Connection lost");
    assert_eq!(
        connection_lost_body("Pylon HQ"),
        "Reconnecting to Pylon HQ…"
    );
    assert_eq!(channel_join_title("Bob", "Lobby"), "Bob joined Lobby");
    assert_eq!(stream_started_title("Bob"), "Bob started streaming");
    assert_eq!(role_title("Moderator", true), "You were given Moderator");
    assert_eq!(
        role_title("Moderator", false),
        "Moderator was removed from you"
    );
}

#[test]
fn titles_stand_in_for_missing_names_and_stay_within_the_limit() {
    assert_eq!(dm_title("", ""), "Someone");
    assert_eq!(poke_title(""), "Someone poked you");
    assert_eq!(
        mention_title("Alice", "", false),
        "Alice mentioned you in a channel"
    );
    let long = mention_title(&"A".repeat(200), "general", false);
    assert_eq!(long.chars().count(), TITLE_MAX);
    assert!(long.ends_with('…'));
}

#[test]
fn a_cut_keeps_flags_joined_emoji_and_combining_marks_whole() {
    let family = "👨\u{200d}👩\u{200d}👧";
    assert_eq!(clip_text(&family.repeat(3), 2), format!("{family}…"));
    assert_eq!(clip_text("🇸🇪🇳🇴🇩🇰", 3), "🇸🇪🇳🇴🇩🇰");
    assert_eq!(clip_text("🇸🇪🇳🇴🇩🇰", 2), "🇸🇪…");
    assert_eq!(clip_text("e\u{301}e\u{301}e\u{301}", 2), "e\u{301}…");
    assert_eq!(clip_text("abc", 1), "…");
    assert_eq!(clip_text("abc", 0), "…");
    assert_eq!(clip_text("", 0), "");
}
