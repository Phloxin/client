use super::super::*;

fn invite(host: Option<&str>, code: &str) -> Option<Invite> {
    Some(Invite {
        host: host.map(str::to_owned),
        code: code.to_owned(),
    })
}

#[test]
fn a_code_is_raised_and_loses_dashes_spaces_and_tabs() {
    assert_eq!(normalize_code("abcde-fghjk").as_deref(), Some("ABCDEFGHJK"));
    assert_eq!(normalize_code(" ab cd\tef ").as_deref(), Some("ABCDEF"));
}

#[test]
fn symbols_outside_the_alphabet_and_empty_input_are_rejected() {
    for text in [
        "ABC0", "ABCO", "ABC1", "ABCI", "ABCL", "abc!", "straße", "", " - ",
    ] {
        assert_eq!(normalize_code(text), None, "{text}");
    }
}

#[test]
fn a_bare_code_is_accepted() {
    assert_eq!(parse_invite("  abcde-fghjk "), invite(None, "ABCDEFGHJK"));
    assert_eq!(parse_invite("not a code"), None);
}

#[test]
fn host_and_code_are_read_from_a_join_link() {
    assert_eq!(
        parse_invite("pylon://join?host=1.2.3.4%3A3000&code=abcdefghjk"),
        invite(Some("1.2.3.4:3000"), "ABCDEFGHJK")
    );
    assert_eq!(
        parse_invite("pylon://join?code=ABCDEFGHJK"),
        invite(None, "ABCDEFGHJK")
    );
}

#[test]
fn other_links_and_links_without_a_valid_code_are_rejected() {
    for text in [
        "pylon://other?host=h&code=ABCDEFGHJK",
        "pylon://join?host=h",
        "pylon://join?host=h&code=0000",
        "https://join?host=h&code=ABCDEFGHJK",
        "pylon://",
    ] {
        assert_eq!(parse_invite(text), None, "{text}");
    }
}

#[test]
fn an_invite_link_reads_back_as_it_was_made() {
    let link = invite_link("chat.example.com:3000", "ABCDEFGHJK");
    assert!(link.starts_with("pylon://join?"));
    assert_eq!(
        parse_invite(&link),
        invite(Some("chat.example.com:3000"), "ABCDEFGHJK")
    );
}

#[test]
fn a_reset_code_is_grouped_by_four() {
    assert_eq!(format_reset_code("abcdefgh2345"), "ABCD-EFGH-2345");
    assert_eq!(format_reset_code("ABCD-EFGH-2345"), "ABCD-EFGH-2345");
}

#[test]
fn a_pasted_link_fills_the_code_and_the_host_and_anything_else_is_kept_as_typed() {
    assert_eq!(
        invite_field("  PYLON://join?host=a.example&code=abcd"),
        ("ABCD".to_owned(), Some("a.example".to_owned()))
    );
    assert_eq!(
        invite_field("pylon://join?code=abcd"),
        ("ABCD".to_owned(), None)
    );
    for typed in ["ab-cd", " abcd ", "pylon://join?code=0", "héllo", ""] {
        assert_eq!(invite_field(typed), (typed.to_owned(), None), "{typed}");
    }
}

#[test]
fn a_link_with_anything_broken_in_it_is_read_or_refused_without_a_panic() {
    for text in [
        "pylon:",
        "pylon:join",
        "pylon://join",
        "pylon://join?",
        "pylon://join?code",
        "pylon://join?code=%",
        "pylon://join?code=%é",
        "pylon:é",
        "pylon",
        "pylonéé",
    ] {
        assert_eq!(parse_invite(text), None, "{text}");
    }
}
