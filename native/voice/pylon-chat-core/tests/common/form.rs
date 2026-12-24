//! Reads a `multipart/form-data` body apart, knowing nothing of how it was written.

#[derive(Debug, PartialEq, Eq)]
pub struct Part {
    pub name: String,
    pub filename: Option<String>,
    pub content_type: Option<String>,
    pub bytes: Vec<u8>,
}

fn find(bytes: &[u8], what: &[u8]) -> Option<usize> {
    bytes.windows(what.len()).position(|window| window == what)
}

pub fn parse(content_type: &str, body: &[u8]) -> Vec<Part> {
    let boundary = content_type
        .strip_prefix("multipart/form-data; boundary=")
        .unwrap();
    let delimiter = format!("\r\n--{boundary}");
    // The first delimiter has no line before it.
    let body = [b"\r\n", body].concat();
    let mut rest = &body[find(&body, delimiter.as_bytes()).unwrap() + delimiter.len()..];
    let mut parts = Vec::new();
    while let Some(part) = rest.strip_prefix(b"\r\n") {
        let head_ends = find(part, b"\r\n\r\n").unwrap();
        let head = std::str::from_utf8(&part[..head_ends]).unwrap();
        let content = &part[head_ends + 4..];
        let ends = find(content, delimiter.as_bytes()).unwrap();
        let mut read = Part {
            name: String::new(),
            filename: None,
            content_type: None,
            bytes: content[..ends].to_vec(),
        };
        for line in head.split("\r\n") {
            let (name, value) = line.split_once(": ").unwrap();
            match name {
                "Content-Type" => read.content_type = Some(value.to_owned()),
                "Content-Disposition" => {
                    let mut fields = value.split("; ");
                    assert_eq!(fields.next(), Some("form-data"));
                    for field in fields {
                        let (key, value) = field.split_once('=').unwrap();
                        let value = value.strip_prefix('"').unwrap().strip_suffix('"').unwrap();
                        assert!(!value.contains('"'));
                        let value = value.replace("%22", "\"");
                        match key {
                            "name" => read.name = value,
                            "filename" => read.filename = Some(value),
                            _ => panic!("{key}"),
                        }
                    }
                }
                _ => panic!("{name}"),
            }
        }
        parts.push(read);
        rest = &content[ends + delimiter.len()..];
    }
    assert_eq!(rest, b"--\r\n", "the body does not end as it should");
    parts
}
