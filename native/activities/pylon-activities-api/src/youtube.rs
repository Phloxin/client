//! The checks on a YouTube video and the lookup of its title.

use serde_json::Value;

/// Eleven characters of A-Z, a-z, 0-9, `_` and `-`.
pub fn is_video_id(id: &str) -> bool {
    id.len() == 11
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Where YouTube describes a video. `video_id` is one `is_video_id` takes, so it needs no escaping.
pub fn oembed_url(video_id: &str) -> String {
    format!(
        "https://www.youtube.com/oembed?url=https%3A%2F%2Fwww.youtube.com%2Fwatch%3Fv%3D{video_id}&format=json"
    )
}

/// What is known of a video before it plays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Described {
    pub title: Option<String>,
    pub playable: bool,
}

/// What an oEmbed answer means: `status` is the HTTP status, None when the request failed or timed
/// out, and `body` the JSON of a 200. Any 4xx is a video that cannot be played here; a 5xx or a
/// failure is taken as playable, with no title.
pub fn described_from(status: Option<u16>, body: Option<&Value>) -> Described {
    let title = (status == Some(200))
        .then(|| body?.get("title")?.as_str())
        .flatten()
        .filter(|title| !title.is_empty())
        .map(str::to_owned);
    Described {
        title,
        playable: !matches!(status, Some(400..=499)),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_video_id_is_11_characters_of_the_id_alphabet() {
        assert!(is_video_id("M7lc1UVf-VE"));
        assert!(is_video_id("a_b-c_d-e_f"));
        for bad in [
            "",
            "12345678901234",
            "M7lc1UVf-VEx",
            "M7lc1UVf-V",
            "M7lc1UVf+VE",
            "M7lc1UVf VE",
            "M7lc1UVf-VE\n",
            "M7lc1UVf-é",
        ] {
            assert!(!is_video_id(bad), "{bad:?}");
        }
    }

    #[test]
    fn the_oembed_url_asks_for_the_watch_url_as_json() {
        assert_eq!(
            oembed_url("M7lc1UVf-VE"),
            "https://www.youtube.com/oembed?url=https%3A%2F%2Fwww.youtube.com%2Fwatch%3Fv%3DM7lc1UVf-VE&format=json"
        );
    }

    #[test]
    fn what_an_oembed_answer_means() {
        let described = |title: Option<&str>, playable| Described {
            title: title.map(str::to_owned),
            playable,
        };
        let titled = json!({"title": "Dev Live"});
        assert_eq!(
            described_from(Some(200), Some(&titled)),
            described(Some("Dev Live"), true)
        );
        assert_eq!(
            described_from(Some(200), Some(&json!({}))),
            described(None, true)
        );
        for status in [400, 401, 403, 404, 410, 429, 499] {
            assert_eq!(
                described_from(Some(status), None),
                described(None, false),
                "{status}"
            );
        }
        for status in [500, 502, 503, 599] {
            assert_eq!(
                described_from(Some(status), None),
                described(None, true),
                "{status}"
            );
        }
        assert_eq!(described_from(None, None), described(None, true));
    }
}
