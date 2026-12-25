//! The one document a bundle runs in, with every file it names inlined.

use std::{error::Error, fmt};

/// The bundle document's own policy: no network, inline code only, images from anywhere.
pub const BUNDLE_CSP: &str = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src http: https: data:";

/// Why a bundle does not build. The bundles this crate ships all do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SrcdocError {
    NoHead,
    /// The index.html names a file the bundle does not have.
    NotShipped(String),
    /// Inlined, the file would end its own `<style>` or `<script>`.
    ClosesItsTag {
        path: String,
        tag: &'static str,
    },
}

impl fmt::Display for SrcdocError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoHead => f.write_str("A bundle index.html needs a <head>"),
            Self::NotShipped(path) => write!(f, "The bundle does not ship {path}"),
            Self::ClosesItsTag { path, tag } => write!(f, "{path} contains </{tag}"),
        }
    }
}

impl Error for SrcdocError {}

/// The srcdoc for a bundle: its index.html with every stylesheet link and script it references
/// inlined from `files` (path as written in index.html, text), and the policy first in `<head>`.
pub fn build_srcdoc(html: &str, files: &[(&str, &str)]) -> Result<String, SrcdocError> {
    const HEAD: &str = "<head>";
    if find_ignoring_case(html, HEAD).is_none() {
        return Err(SrcdocError::NoHead);
    }
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(at) = rest.find('<') {
        let (before, tag) = rest.split_at(at);
        out.push_str(before);
        let Some(asset) = AssetTag::at_start(tag) else {
            out.push('<');
            rest = &tag[1..];
            continue;
        };
        let (_, text) = files
            .iter()
            .find(|(path, _)| *path == asset.path)
            .ok_or_else(|| SrcdocError::NotShipped(asset.path.to_owned()))?;
        if find_ignoring_case(text, &format!("</{}", asset.tag)).is_some() {
            return Err(SrcdocError::ClosesItsTag {
                path: asset.path.to_owned(),
                tag: asset.tag,
            });
        }
        out.push_str(&format!("<{0}>{text}</{0}>", asset.tag));
        rest = asset.rest;
    }
    out.push_str(rest);
    let head = find_ignoring_case(&out, HEAD).ok_or(SrcdocError::NoHead)?;
    out.replace_range(
        head..head + HEAD.len(),
        &format!("<head><meta http-equiv=\"Content-Security-Policy\" content=\"{BUNDLE_CSP}\">"),
    );
    Ok(out)
}

/// A stylesheet link or a script with a source, written as the bundles write them.
struct AssetTag<'a> {
    path: &'a str,
    /// What the file is inlined in.
    tag: &'static str,
    rest: &'a str,
}

impl<'a> AssetTag<'a> {
    fn at_start(text: &'a str) -> Option<Self> {
        Self::stylesheet(text).or_else(|| Self::script(text))
    }

    fn stylesheet(text: &'a str) -> Option<Self> {
        let rest = spaces(text.strip_prefix("<link")?)?.strip_prefix("rel=\"stylesheet\"")?;
        let (path, rest) = quoted(spaces(rest)?.strip_prefix("href=\"")?)?;
        let rest = rest.trim_start();
        let rest = rest.strip_prefix('/').unwrap_or(rest).strip_prefix('>')?;
        let tag = "style";
        Some(Self { path, tag, rest })
    }

    fn script(text: &'a str) -> Option<Self> {
        let (path, rest) = quoted(spaces(text.strip_prefix("<script")?)?.strip_prefix("src=\"")?)?;
        let rest = rest.trim_start().strip_prefix("></script>")?;
        let tag = "script";
        Some(Self { path, tag, rest })
    }
}

/// What follows one or more spaces.
fn spaces(text: &str) -> Option<&str> {
    let rest = text.trim_start();
    (rest.len() < text.len()).then_some(rest)
}

/// An attribute's value that is not empty, and what follows its closing quote.
fn quoted(text: &str) -> Option<(&str, &str)> {
    text.split_once('"').filter(|(value, _)| !value.is_empty())
}

pub(crate) fn find_ignoring_case(text: &str, ascii: &str) -> Option<usize> {
    text.as_bytes()
        .windows(ascii.len())
        .position(|window| window.eq_ignore_ascii_case(ascii.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const INDEX: &str = r#"<!doctype html>
<html>
  <head>
    <meta charset="utf-8" />
    <link rel="stylesheet" href="../shared/base.css" />
    <link rel="stylesheet" href="style.css">
  </head>
  <body>
    <main id="app"></main>
    <script src="../shared/bridge.js"></script>
    <script src="main.js"></script>
  </body>
</html>"#;

    const FILES: [(&str, &str); 4] = [
        ("../shared/base.css", "body { margin: 0 }"),
        ("style.css", "#app { color: red }"),
        ("../shared/bridge.js", "window.B = 1"),
        ("main.js", r#"const s = "$& $1 $$""#),
    ];

    /// `FILES` with one file's text replaced, or the file left out.
    fn files_with(path: &str, text: Option<&'static str>) -> Vec<(&'static str, &'static str)> {
        FILES
            .into_iter()
            .filter_map(|(p, t)| Some((p, if p == path { text? } else { t })))
            .collect()
    }

    #[test]
    fn the_srcdoc_carries_the_csp_meta_tag_as_the_first_thing_in_head() {
        let doc = build_srcdoc(INDEX, &FILES).unwrap();
        let (_, head) = doc.split_once("<head>").unwrap();
        assert!(head.starts_with(&format!(
            r#"<meta http-equiv="Content-Security-Policy" content="{BUNDLE_CSP}">"#
        )));
        assert_eq!(doc.matches("Content-Security-Policy").count(), 1);
        assert_eq!(
            BUNDLE_CSP,
            "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src http: https: data:"
        );
    }

    #[test]
    fn the_srcdoc_inlines_every_stylesheet_and_script_in_place_and_verbatim() {
        let doc = build_srcdoc(INDEX, &FILES).unwrap();
        assert!(!doc.contains("<link") && !doc.contains("src="), "{doc}");
        let at = FILES.map(|(_, text)| doc.find(text).unwrap());
        assert!(at.is_sorted(), "in the order index.html names them");
        assert!(doc.contains("<style>body { margin: 0 }</style>"));
        assert!(doc.contains(r#"<script>const s = "$& $1 $$"</script>"#));
        assert!(doc.find("<style>") < doc.find("</head>"));
        assert!(doc.find(r#"<main id="app">"#) < doc.find("<script>"));
    }

    #[test]
    fn everything_but_the_inlined_tags_and_the_policy_stays_as_it_was() {
        let html = "<HEAD><link rel=\"icon\" href=\"a.css\"><script>x</script>\
                    <script src=\"\"></script></HEAD>é < b";
        let doc = build_srcdoc(html, &[]).unwrap();
        let policy =
            format!(r#"<head><meta http-equiv="Content-Security-Policy" content="{BUNDLE_CSP}">"#);
        assert_eq!(doc, html.replacen("<HEAD>", &policy, 1));
    }

    #[test]
    fn a_reference_the_bundle_does_not_ship_a_file_that_closes_its_tag_or_no_head_fails() {
        let error = |files: &[(&str, &str)]| build_srcdoc(INDEX, files).unwrap_err().to_string();
        assert_eq!(
            error(&files_with("main.js", None)),
            "The bundle does not ship main.js"
        );
        assert_eq!(
            error(&files_with("main.js", Some(r#"x = "</script>""#))),
            "main.js contains </script"
        );
        assert_eq!(
            error(&files_with("style.css", Some("/* </STYLE> */"))),
            "style.css contains </style"
        );
        assert_eq!(
            build_srcdoc("<body></body>", &FILES),
            Err(SrcdocError::NoHead)
        );
    }
}
