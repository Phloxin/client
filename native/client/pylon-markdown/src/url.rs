//! Which link targets may be opened.

/// The address if it is safe to open, `None` if it names a script or inline data once its percent escapes
/// and punctuation are taken away, or if an escape is broken.
pub fn sanitize_url(url: &str) -> Option<&str> {
    let scheme: String = percent_decode(url)?
        .chars()
        .filter(|&c| c.is_ascii_alphanumeric() || c == '/' || c == ':')
        .map(|c| c.to_ascii_lowercase())
        .collect();
    let refused = ["javascript:", "vbscript:", "data:"];
    (!refused.iter().any(|prefix| scheme.starts_with(prefix))).then_some(url)
}

/// Every `%XX` decoded, the bytes forming valid UTF-8; `None` otherwise.
fn percent_decode(url: &str) -> Option<String> {
    let mut out = String::with_capacity(url.len());
    let mut rest = url;
    while let Some(at) = rest.find('%') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let first = escaped_byte(&mut rest)?;
        let length = match first {
            0x00..=0x7f => 1,
            0xc2..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf4 => 4,
            _ => return None,
        };
        let mut bytes = [first, 0, 0, 0];
        for byte in bytes.iter_mut().take(length).skip(1) {
            *byte = escaped_byte(&mut rest)?;
        }
        out.push_str(std::str::from_utf8(&bytes[..length]).ok()?);
    }
    out.push_str(rest);
    Some(out)
}

fn escaped_byte(rest: &mut &str) -> Option<u8> {
    let bytes = rest.as_bytes();
    if bytes.first() != Some(&b'%') {
        return None;
    }
    let high = char::from(*bytes.get(1)?).to_digit(16)?;
    let low = char::from(*bytes.get(2)?).to_digit(16)?;
    *rest = &rest[3..];
    u8::try_from(high * 16 + low).ok()
}
