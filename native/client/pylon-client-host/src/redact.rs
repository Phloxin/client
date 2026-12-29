// Takes secrets out of text on its way into the log, a line at a time.
//
// What is replaced, whoever wrote the line:
//   - what follows a name that ends in `password`, `token` or `secret`, and what follows `Bearer`
//     (the crash log's rules, `sanitize_crash_text`);
//   - what follows a name that ends in `authorization`, `cookie`, `ticket`, `invite`,
//     `invite_code`, `invite code`, `reset_code` or `reset code`;
//   - `code=` in the query of a link;
//   - the password of `://user:password@host`;
//   - what looks like one of the server's codes, or like a signed token, whatever stands before it.
// A password that nothing marks as one cannot be told from any other word.

use std::{borrow::Cow, ops::Range};

use crate::crash::sanitize_crash_text;

const REDACTED: &str = "[REDACTED]";

/// Names with a value that is one word or stands in quotes.
const NAMES: [&str; 7] = [
    "ticket",
    "invite",
    "invite_code",
    "invite code",
    "inviteCode",
    "reset_code",
    "reset code",
];

/// Headers: the value may be several words, so without quotes it goes to the end of the line.
const HEADERS: [&str; 2] = ["authorization", "cookie"];

/// The symbols of the server's invite and reset codes: no 0, O, 1, I or L.
const CODE_SYMBOLS: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";
/// An invite code's length, and a reset code's.
const CODE_LENGTHS: [usize; 2] = [10, 12];

/// Shorter parts between dots are a version, a file or a host name.
const TOKEN_PART_MIN: usize = 16;
/// An unquoted value after `token: ` is ordinary text ("token: missing") when it is shorter.
const LOOSE_TOKEN_MIN: usize = 16;

/// The same text with every secret replaced; line ends stay as they are.
pub(crate) fn redact(text: &str) -> Cow<'_, str> {
    let mut out = String::with_capacity(text.len());
    for whole in text.split_inclusive('\n') {
        let line = whole.strip_suffix('\n').unwrap_or(whole);
        let known = sanitize_crash_text(line, None);
        out.push_str(&replace(&known, find(&known)));
        out.push_str(&whole[line.len()..]);
    }
    if out == text {
        Cow::Borrowed(text)
    } else {
        Cow::Owned(out)
    }
}

fn replace(line: &str, mut found: Vec<Range<usize>>) -> String {
    found.sort_by_key(|range| range.start);
    let mut out = String::with_capacity(line.len());
    let mut done = 0;
    for range in found {
        // One that begins inside another goes with it.
        if range.start < done {
            if range.end > done {
                done = range.end;
            }
            continue;
        }
        out.push_str(&line[done..range.start]);
        out.push_str(REDACTED);
        done = range.end;
    }
    out.push_str(&line[done..]);
    out
}

fn find(line: &str) -> Vec<Range<usize>> {
    let bytes = line.as_bytes();
    let mut found = Vec::new();
    // To the end of the line once is enough.
    let mut header_seen = false;
    for at in 0..bytes.len() {
        if !bytes[at].is_ascii_alphabetic() && bytes[at] != b':' {
            continue;
        }
        for name in NAMES {
            if starts_with(bytes, at, name) {
                found.extend(value_after(line, at + name.len()));
            }
        }
        if !header_seen {
            for name in HEADERS {
                if starts_with(bytes, at, name)
                    && let Some((range, quoted)) = header_value(line, at + name.len())
                {
                    header_seen = !quoted;
                    found.push(range);
                }
            }
        }
        if starts_with(bytes, at, "code=") && at > 0 && matches!(bytes[at - 1], b'?' | b'&') {
            found.push(bare(line, at + "code=".len()));
        }
        if starts_with(bytes, at, "token: ") {
            let value = bare(line, at + "token: ".len());
            if value.len() >= LOOSE_TOKEN_MIN {
                found.push(value);
            }
        }
        if starts_with(bytes, at, "://") {
            found.extend(password_of_address(line, at + "://".len()));
        }
    }
    words(line, |range, word| {
        if is_code(word) || is_signed_token(word) {
            found.push(range);
        }
    });
    // What was replaced before is no secret, and its bracket would end a value too early.
    found.retain(|range| !range.is_empty() && !line[range.start..].starts_with(REDACTED));
    found
}

fn starts_with(bytes: &[u8], at: usize, name: &str) -> bool {
    bytes
        .get(at..at + name.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(name.as_bytes()))
}

/// Everything up to what separates one value from the next.
fn bare(line: &str, start: usize) -> Range<usize> {
    let len = line[start..].find(|c: char| {
        c.is_whitespace() || matches!(c, ',' | ';' | '&' | '"' | '\'' | ')' | '}' | ']' | '\\')
    });
    start..len.map_or(line.len(), |len| start + len)
}

/// Where the value begins after a name's `=`, `:` or, in a list of pairs, `,`. The name's own
/// closing quote may stand before it, escaped or not.
fn after_separator(line: &str, after_name: usize) -> Option<(usize, u8)> {
    let bytes = line.as_bytes();
    let mut at = after_name;
    while bytes.get(at) == Some(&b'\\') {
        at += 1;
    }
    let mut closed = false;
    if matches!(bytes.get(at), Some(b'"' | b'\'')) {
        closed = true;
        at += 1;
    }
    while bytes.get(at) == Some(&b' ') {
        at += 1;
    }
    let separator = *bytes.get(at)?;
    if !matches!(separator, b'=' | b':') && !(closed && separator == b',') {
        return None;
    }
    at += 1;
    while bytes.get(at) == Some(&b' ') {
        at += 1;
    }
    Some((at, separator))
}

/// The text between quotes that begins at `at`, with or without `Some(` before it. Where the
/// closing quote is missing it is the rest of the line.
fn quoted(line: &str, mut at: usize) -> Option<Range<usize>> {
    let bytes = line.as_bytes();
    if line[at..].starts_with("Some(") {
        at += "Some(".len();
    }
    let opening = at;
    while bytes.get(at) == Some(&b'\\') {
        at += 1;
    }
    let escapes = at - opening;
    let quote = *bytes.get(at)?;
    if !matches!(quote, b'"' | b'\'') {
        return None;
    }
    let start = at + 1;
    let mut slashes = 0;
    for (n, &byte) in bytes[start..].iter().enumerate() {
        if byte == b'\\' {
            slashes += 1;
        } else if byte == quote && slashes <= escapes {
            return Some(start..start + n - slashes);
        } else {
            slashes = 0;
        }
    }
    Some(start..line.len())
}

fn value_after(line: &str, after_name: usize) -> Option<Range<usize>> {
    let (at, separator) = after_separator(line, after_name)?;
    if let Some(range) = quoted(line, at) {
        return Some(range);
    }
    // "invite: refused" is ordinary text; a code there is found by its looks.
    (separator == b'=').then(|| bare(line, at))
}

/// The value of a header, and whether it stood in quotes.
fn header_value(line: &str, after_name: usize) -> Option<(Range<usize>, bool)> {
    let (at, _) = after_separator(line, after_name)?;
    Some(match quoted(line, at) {
        Some(range) => (range, true),
        None => (at..line.len(), false),
    })
}

/// `password` of `user:password@host`, which begins at `start`.
fn password_of_address(line: &str, start: usize) -> Option<Range<usize>> {
    let rest = &line[start..];
    let end = rest
        .find(|c: char| c.is_whitespace() || matches!(c, '/' | '?' | '#' | '"'))
        .unwrap_or(rest.len());
    let at = rest[..end].rfind('@')?;
    let colon = rest[..at].find(':')?;
    Some(start + colon + 1..start + at)
}

/// Every run of the signs that codes and tokens are made of.
fn words(line: &str, mut tell: impl FnMut(Range<usize>, &str)) {
    let inside = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.');
    let bytes = line.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        let start = at;
        while at < bytes.len() && inside(bytes[at]) {
            at += 1;
        }
        if start < at {
            // A full stop after it is the sentence's.
            let word = line[start..at].trim_end_matches('.');
            tell(start..start + word.len(), word);
        }
        at += 1;
    }
}

/// `ABCDEFGHJK`, or in groups: `ABCD-EFGH-JKMN`. A word in capitals of the same length goes too:
/// one code in twenty has no digit to know it by.
fn is_code(word: &str) -> bool {
    let symbols = word.bytes().filter(|&b| b != b'-');
    CODE_LENGTHS.contains(&symbols.clone().count())
        && symbols.clone().all(|b| CODE_SYMBOLS.contains(&b))
        // A number, such as a time, is none.
        && symbols.clone().any(|b| b.is_ascii_uppercase())
}

/// Three long parts with dots between them, as a JSON Web Token has.
fn is_signed_token(word: &str) -> bool {
    let mut parts = 0;
    word.split('.').all(|part| {
        parts += 1;
        part.len() >= TOKEN_PART_MIN
    }) && parts == 3
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_goes_and_what_stands_around_it_stays() {
        for (line, clean) in [
            (
                "Authorization: Basic dXNlcjpwYXNz",
                "Authorization: [REDACTED]",
            ),
            (
                r#"{"authorization":"Basic dXNl","host":"a"}"#,
                r#"{"authorization":"[REDACTED]","host":"a"}"#,
            ),
            (
                r#"[("authorization", "Digest a=1, b=2"), ("host", "a")]"#,
                r#"[("authorization", "[REDACTED]"), ("host", "a")]"#,
            ),
            ("cookie=a=1; b=2", "cookie=[REDACTED]"),
            (
                "pylon://join?host=a.example&code=ABCDEFGHJK&x=1",
                "pylon://join?host=a.example&code=[REDACTED]&x=1",
            ),
            (
                "wss://a/voice?ticket=t1&v=2",
                "wss://a/voice?ticket=[REDACTED]&v=2",
            ),
            (
                r#"Register { name: "ann", invite: Some("abc-1") }"#,
                r#"Register { name: "ann", invite: Some("[REDACTED]") }"#,
            ),
            (
                r#"{\"ticket\":\"t1\",\"v\":2}"#,
                r#"{\"ticket\":\"[REDACTED]\",\"v\":2}"#,
            ),
            (
                "https://ann:p:w@a.example/x",
                "https://ann:[REDACTED]@a.example/x",
            ),
            ("reset code ABCD-EFGH-JKMN.", "reset code [REDACTED]."),
            ("refused: 23456789AB", "refused: [REDACTED]"),
            ("token: 0123456789abcdef0123", "token: [REDACTED]"),
            (
                "got eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTYifQ.c2lnbmF0dXJlLXBhcnQ",
                "got [REDACTED]",
            ),
        ] {
            assert_eq!(redact(line), clean);
            assert_eq!(redact(clean), clean, "a second time changes nothing");
        }
    }

    #[test]
    fn ordinary_lines_stay_as_they_are() {
        for line in [
            "2026-12-24T05:00:00.123456Z  INFO pylon_client::app: started version=0.1.9",
            "the event socket refused op=2 code=4002",
            r#"watch refused code="unauthorized""#,
            "token: missing\r\nthe invite was refused: expired\n",
            "https://a.example:8443/files/10?x=user@b",
            "sink 1234567890 at 123456789012 ms",
            "é ünï 🎉 invite",
            "",
        ] {
            assert_eq!(redact(line), line);
        }
    }

    #[test]
    fn every_line_of_a_text_is_looked_at_and_its_line_ends_stay() {
        assert_eq!(
            redact("a\npassword=\"x y\"\r\n\nticket=t\n"),
            "a\npassword=\"[REDACTED]\"\r\n\nticket=[REDACTED]\n"
        );
    }
}
