// `pylon://join?host=<server>&code=<invite code>`, the link an administrator shares. Any web page or
// program can hand one to this one, so only what is exactly such a link comes through.

/// The letters and digits of the server's codes: no 0, O, 1, I or L.
const CODE_ALPHABET: &str = "ABCDEFGHJKMNPQRSTUVWXYZ23456789";
const LINK_MAX: usize = 2048;
/// A host name's 253 characters and a port.
const HOST_MAX: usize = 260;
const CODE_MAX: usize = 64;

/// What an invite link asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invite {
    /// The server, as it is typed when one is added.
    pub host: Option<String>,
    /// In the server's own spelling: upper case, without dashes. Empty when the link's is one no
    /// server gives, for whoever opened it to be told so.
    pub code: String,
}

impl Invite {
    /// None for anything but an invite link with a code, which may be an impossible one.
    pub fn from_link(link: &str) -> Option<Self> {
        let link = link.trim();
        if link.len() > LINK_MAX {
            return None;
        }
        let (scheme, rest) = link.split_once(':')?;
        if !scheme.eq_ignore_ascii_case("pylon") {
            return None;
        }
        let (target, query) = rest.split_once('?')?;
        if !matches!(target, "//join" | "//join/") || query.contains('#') {
            return None;
        }
        let mut host = None;
        let mut code = None;
        for pair in query.split('&') {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            let field = match decoded(name)?.as_str() {
                "host" => &mut host,
                "code" => &mut code,
                _ => continue,
            };
            // The first of two counts.
            if field.is_none() {
                *field = Some(decoded(value)?);
            }
        }
        let code = normal_code(&code?).unwrap_or_default();
        let host = match host.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(host) if is_host(host) => Some(host.to_owned()),
            Some(_) => return None,
        };
        Some(Self { host, code })
    }
}

/// A code as the server compares it, or None when it has a sign no code has.
fn normal_code(text: &str) -> Option<String> {
    let code: String = text
        .chars()
        .filter(|c| !matches!(c, '-' | ' ' | '\t'))
        .map(|c| c.to_ascii_uppercase())
        .collect();
    let valid = !code.is_empty()
        && code.len() <= CODE_MAX
        && code.chars().all(|c| CODE_ALPHABET.contains(c));
    valid.then_some(code)
}

/// Whether the text can stand for a server and nothing more: it goes between `https://` and a path.
fn is_host(text: &str) -> bool {
    text.len() <= HOST_MAX
        && text
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | '_' | ':' | '[' | ']'))
}

/// A name or value of a query: `+` is a space, `%xx` a byte of UTF-8.
fn decoded(text: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.bytes();
    while let Some(byte) = rest.next() {
        bytes.push(match byte {
            b'+' => b' ',
            b'%' => {
                let mut digit = || char::from(rest.next()?).to_digit(16);
                (digit()? * 16 + digit()?) as u8
            }
            other => other,
        });
    }
    String::from_utf8(bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(link: &str) -> Option<(Option<String>, String)> {
        Invite::from_link(link).map(|invite| (invite.host, invite.code))
    }

    #[test]
    fn a_link_gives_host_and_code() {
        let code = "ABCDEFGHJK".to_owned();
        for (link, host) in [
            (
                "pylon://join?host=1.2.3.4%3A3000&code=abcdefghjk",
                Some("1.2.3.4:3000"),
            ),
            (
                "PYLON://join/?code=abcde-fghjk&host=chat.example.com",
                Some("chat.example.com"),
            ),
            (
                "  pylon://join?host=%5B2001%3Adb8%3A%3A1%5D%3A3000&code=ABCDEFGHJK ",
                Some("[2001:db8::1]:3000"),
            ),
            ("pylon://join?code=ABC+DEF%20GHJK", None),
            ("pylon://join?host=&code=ABCDEFGHJK&theme=dark", None),
            (
                "pylon://join?host=a&host=b&code=ABCDEFGHJK&code=ZZZ",
                Some("a"),
            ),
        ] {
            assert_eq!(
                read(link),
                Some((host.map(Into::into), code.clone())),
                "{link}"
            );
        }
    }

    #[test]
    fn a_code_no_server_gives_comes_as_an_empty_one() {
        let long_code = format!("pylon://join?host=h&code={}", "A".repeat(65));
        for link in [
            "pylon://join?host=h&code=0000",
            "pylon://join?host=h&code=ABCL",
            "pylon://join?host=h&code=stra%C3%9Fe",
            "pylon://join?host=h&code=",
            &long_code,
        ] {
            assert_eq!(
                read(link),
                Some((Some("h".into()), String::new())),
                "{link}"
            );
        }
    }

    #[test]
    fn anything_else_gives_nothing() {
        let long_host = format!("pylon://join?host={}&code=ABC", "a".repeat(261));
        let long_link = format!("pylon://join?code=ABC&x={}", "a".repeat(LINK_MAX));
        for link in [
            "",
            "pylon://",
            "pylon://join",
            "pylon://join?host=h",
            "pylon://join?code=%FF",
            "pylon://join?code=A%4",
            "pylon://join?code=A%+4",
            "pylon://other?host=h&code=ABCDEFGHJK",
            "pylon://JOIN?code=ABCDEFGHJK",
            "pylon://user@join?code=ABCDEFGHJK",
            "pylon://join:80?code=ABCDEFGHJK",
            "pylon://join/more?code=ABCDEFGHJK",
            "pylon://join?code=ABCDEFGHJK#x",
            "pylon:join?code=ABCDEFGHJK",
            "https://join?host=h&code=ABCDEFGHJK",
            "ABCDEFGHJK",
            "pylon://join?code=ABC&host=h/path",
            "pylon://join?code=ABC&host=real.example%40evil.example",
            "pylon://join?code=ABC&host=h%0d%0aX-Header:%201",
            "pylon://join?code=ABC&host=h%3Fx",
            "pylon://join?code=ABC&host=a%20b",
            "pylon://join?code=ABC&host=h%00",
            &long_host,
            &long_link,
        ] {
            assert_eq!(read(link), None, "{link}");
        }
    }
}
