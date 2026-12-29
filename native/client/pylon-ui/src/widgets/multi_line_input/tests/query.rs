use super::*;

fn query(marked: &str) -> Option<String> {
    model(marked).typed_mention().map(|typed| typed.query)
}

#[test]
fn a_query_is_what_follows_an_at_sign_that_starts_a_word_up_to_the_caret() {
    for (label, marked, expected) in [
        ("@ at the start", "@‸", Some("")),
        ("query at the start", "@bo‸", Some("bo")),
        ("after a space", "hi @bo‸", Some("bo")),
        ("after a line break", "hi\n@bo‸", Some("bo")),
        ("after a tab", "a\t@bo‸", Some("bo")),
        ("after a no-break space", "a\u{a0}@bo‸", Some("bo")),
        ("digits and _", "@b_1‸", Some("b_1")),
        ("not inside a word", "a@b‸", None),
        ("not after another @", "@@bo‸", None),
        ("ends at a space", "@bo ‸", None),
        ("a dot is part of it", "@bob.‸", Some("bob.")),
        ("a hyphen is part of it", "@e2e-2‸", Some("e2e-2")),
        ("other letters", "@Zoë‸", Some("Zoë")),
        (
            "text after the caret is not part of it",
            "@bo‸ more",
            Some("bo"),
        ),
        (
            "inside a word: the part before the caret",
            "@bo‸b",
            Some("bo"),
        ),
        ("caret in later text", "@bob hello‸", None),
        ("caret before the @", "‸@bob", None),
        ("caret on the next line", "@bo\n‸", None),
        ("directly after a pill", "<@1>@bo‸", None),
        ("a pill inside", "@bo<@1>‸", None),
        ("after a pill and a space", "<@1> @bo‸", Some("bo")),
        ("after an emoji", "😀@bo‸", None),
        ("another script", "hi @中文‸", Some("中文")),
        ("Greek, and digits of other scripts", "@Ωμ٣‸", Some("Ωμ٣")),
        ("letters of two UTF-16 units", "@𝒜b‸", Some("𝒜b")),
        ("an emoji is part of it", "@bo😀‸", Some("bo😀")),
        (
            "a letter with a loose accent",
            "@Zoe\u{308}y‸",
            Some("Zoe\u{308}y"),
        ),
        ("marks of other scripts", "@हिन्दी‸", Some("हिन्दी")),
        ("a second @ ends it", "@bo@‸", None),
        ("a selection has none", "@«bo»", None),
    ] {
        assert_eq!(query(marked).as_deref(), expected, "{label}");
    }
}

#[test]
fn the_query_says_where_its_at_sign_stands() {
    let typed = model("<@1> hi @bo‸b").typed_mention().expect("a query");
    assert_eq!((typed.at, typed.query.as_str()), (7, "bo"));
}

#[test]
fn a_query_follows_the_typing_and_ends_when_everyone_becomes_a_pill() {
    let mut model = model("hi ‸");
    let mut seen = Vec::new();
    for c in "@everyone".chars() {
        type_in(&mut model, c.encode_utf8(&mut [0; 4]));
        seen.push(model.typed_mention().map(|typed| typed.query));
    }
    let (last, open) = seen.split_last().expect("nine keys");
    let open: Vec<&str> = open.iter().map(|q| q.as_deref().expect("open")).collect();
    assert_eq!(
        open,
        ["", "e", "ev", "eve", "ever", "every", "everyo", "everyon"]
    );
    assert_eq!(*last, None);
}

#[test]
fn a_name_can_be_composed() {
    let mut model = model("@‸");
    model.compose(None, "たな", Some(0..2));
    assert_eq!(
        model.typed_mention().map(|t| t.query).as_deref(),
        Some("たな")
    );
    assert!(model.pick_mention(user("4")));
    assert_eq!(show(&model), "<@4> ‸");
}
