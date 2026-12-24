//! Invite codes and links, and reset codes. Codes use the server's alphabet and are normalised
//! the way the server does before it compares them.

/// No 0, O, 1, I or L.
const CODE_ALPHABET: &str = "ABCDEFGHJKMNPQRSTUVWXYZ23456789";

/// Upper case, without dashes, spaces and tabs. `None` when what is left is empty or holds a
/// symbol outside the alphabet. Only ASCII is raised, as on the server, so `ß` never becomes `SS`.
pub fn normalize_code(text: &str) -> Option<String> {
    let code: String = text
        .chars()
        .filter(|c| !matches!(c, '-' | ' ' | '\t'))
        .map(|c| c.to_ascii_uppercase())
        .collect();
    (!code.is_empty() && code.chars().all(|c| CODE_ALPHABET.contains(c))).then_some(code)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invite {
    pub host: Option<String>,
    pub code: String,
}

fn is_link(text: &str) -> bool {
    text.get(..6)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("pylon:"))
}

/// A form encoded value back as text.
fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let hex = |i: usize| bytes.get(i).and_then(|&b| char::from(b).to_digit(16));
        match (bytes[at], hex(at + 1), hex(at + 2)) {
            (b'%', Some(high), Some(low)) => {
                out.push((high * 16 + low) as u8);
                at += 3;
                continue;
            }
            (b'+', ..) => out.push(b' '),
            (byte, ..) => out.push(byte),
        }
        at += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The host and code of a `pylon://join` link.
fn parse_link(link: &str) -> Option<Invite> {
    let link: String = link
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect();
    let rest = link.get(6..)?.strip_prefix("//")?;
    let rest = rest.split('#').next().unwrap_or_default();
    let (address, query) = rest.split_once('?').unwrap_or((rest, ""));
    if address.split('/').next() != Some("join") {
        return None;
    }
    let value = |name: &str| {
        query.split('&').find_map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (decode(key) == name).then(|| decode(value))
        })
    };
    Some(Invite {
        code: normalize_code(&value("code")?)?,
        host: value("host")
            .map(|host| host.trim().to_owned())
            .filter(|host| !host.is_empty()),
    })
}

/// A bare code or a `pylon://join` link, as typed or pasted. `None` when it is neither.
pub fn parse_invite(text: &str) -> Option<Invite> {
    let text = text.trim();
    if is_link(text) {
        parse_link(text)
    } else {
        normalize_code(text).map(|code| Invite { host: None, code })
    }
}

/// What the invite field holds after it changed to `value`: a pasted link gives its code, and its
/// host for the address field when it has one. Anything else is kept as typed.
pub fn invite_field(value: &str) -> (String, Option<String>) {
    match is_link(value.trim_start())
        .then(|| parse_invite(value))
        .flatten()
    {
        Some(invite) => (invite.code, invite.host),
        None => (value.to_owned(), None),
    }
}

fn encode(text: &str, out: &mut String) {
    for byte in text.bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => {
                out.push(char::from(byte));
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
}

/// The link that carries an invite. `host` is the address as it is typed to add a server.
pub fn invite_link(host: &str, code: &str) -> String {
    let mut link = "pylon://join?host=".to_owned();
    encode(host, &mut link);
    link.push_str("&code=");
    encode(code, &mut link);
    link
}

/// Dashed groups of four, the way the server shows a reset code.
pub fn format_reset_code(code: &str) -> String {
    let code = normalize_code(code).unwrap_or_else(|| code.to_owned());
    let chars: Vec<char> = code.chars().collect();
    chars
        .chunks(4)
        .map(|group| group.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join("-")
}
