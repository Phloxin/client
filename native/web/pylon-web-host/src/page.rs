//! What the client and a page say to each other, as types. The words themselves are in
//! `pylon-activities-bundles`, `shell/PROTOCOL.md`.
//!
//! A page is not trusted: what a bundle posts is acted on only after `read_ui_message` has checked
//! it, and what the page around it says only once it has the shape it must have.

use pylon_activities_api::{ClientId, StateFrame, StateKind, ThemeVars};
use pylon_activities_bundles::{
    BridgeClient, Capability, ExportError, PlayerOp, RawUiMessage, UiMessage, read_ui_message,
    unreadable_action,
};
use serde::Deserialize;
use serde_json::{Value, json};

/// A message for an activity's page. All but `Active` go on to its bundle.
#[derive(Debug, Clone, Copy)]
pub enum PageMessage<'a> {
    /// First after each `UiMessage::Ready`.
    Init {
        you: &'a ClientId,
        creator: Option<&'a ClientId>,
        clients: &'a [BridgeClient],
        clock_offset_ms: i64,
    },
    /// After `Init`: the bundle shows nothing before it.
    Theme(&'a ThemeVars),
    State(&'a StateFrame),
    Volatile(&'a [u8]),
    Clients(&'a [BridgeClient]),
    /// Whether the room is joined, or is being joined again.
    Connection {
        joined: bool,
    },
    Closed {
        reason: Option<&'a str>,
    },
    /// An action was applied.
    Ok {
        id: u32,
        generation: u32,
    },
    /// An action was not.
    Rejected {
        id: u32,
        reason: &'a str,
    },
    /// What became of an export.
    Export {
        id: u32,
        result: Result<(), ExportError>,
    },
    /// The answer to `PlayerOp::Describe`.
    Described {
        id: u32,
        title: Option<&'a str>,
        playable: bool,
    },
    Fullscreen {
        on: bool,
    },
    /// False once the room is over or cannot be joined: the page's own player stops.
    Active(bool),
}

impl PageMessage<'_> {
    /// The two parts it crosses in.
    pub(crate) fn encode(self) -> (String, Option<Vec<u8>>) {
        let mut bytes = None;
        let mut to = "bundle";
        let message = match self {
            Self::Init {
                you,
                creator,
                clients,
                clock_offset_ms,
            } => json!({
                "type": "init",
                "you": you,
                "creator": creator,
                "clients": clients,
                "clockOffsetMs": clock_offset_ms,
            }),
            Self::Theme(theme) => json!({ "type": "theme", "vars": theme.0 }),
            Self::State(frame) => {
                bytes = Some(frame.payload.to_vec());
                let kind = match frame.kind {
                    StateKind::Snapshot => "snapshot",
                    StateKind::Delta => "delta",
                };
                json!({ "type": "state", "kind": kind, "generation": frame.generation })
            }
            Self::Volatile(payload) => {
                bytes = Some(payload.to_vec());
                json!({ "type": "volatile" })
            }
            Self::Clients(clients) => json!({ "type": "clients", "clients": clients }),
            Self::Connection { joined } => {
                let state = if joined { "joined" } else { "reconnecting" };
                json!({ "type": "connection", "state": state })
            }
            Self::Closed { reason } => json!({ "type": "closed", "reason": reason }),
            Self::Ok { id, generation } => {
                json!({ "type": "ok", "id": id, "generation": generation })
            }
            Self::Rejected { id, reason } => {
                json!({ "type": "rejected", "id": id, "reason": reason })
            }
            Self::Export { id, result } => match result {
                Ok(()) => json!({ "type": "export", "id": id, "ok": true }),
                Err(error) => {
                    json!({ "type": "export", "id": id, "ok": false, "error": error.as_str() })
                }
            },
            Self::Described {
                id,
                title,
                playable,
            } => json!({
                "type": "player",
                "event": "described",
                "id": id,
                "title": title,
                "playable": playable,
            }),
            Self::Fullscreen { on } => json!({ "type": "fullscreen", "on": on }),
            Self::Active(active) => {
                to = "shell";
                json!({ "type": "active", "active": active })
            }
        };
        (json!({ "to": to, "message": message }).to_string(), bytes)
    }
}

/// What a page said.
#[derive(Debug, Clone, PartialEq)]
pub enum PageEvent {
    /// The bundle, checked. An action or an export the check refused has been answered already.
    Bundle(UiMessage),
    /// The page around it, or a video's page.
    Shell(ShellMessage),
    /// Something that is neither was dropped, and why: for the log.
    Dropped(String),
    /// A page of `Page::Document`, as it came.
    Document {
        json: String,
        bytes: Option<Vec<u8>>,
    },
}

/// The page's own words.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ShellMessage {
    /// The player started or stopped playing something that can be heard.
    Audible { on: bool },
    /// The viewer chose another volume, 0 to 100: to keep, and to start the next page with.
    Volume {
        #[serde(deserialize_with = "percent")]
        volume: u8,
        muted: bool,
    },
    /// The viewer turned subtitles on or off: to keep, the same way.
    Captions { on: bool },
    /// A video's page: what the video does now.
    State { state: VideoState },
    /// YouTube would not play it: 2, 5, 100, 101, 150 or 153. None when it gave no number.
    Error { code: Option<i64> },
}

/// The page has it as a slider does, with a fraction.
fn percent<'de, D: serde::Deserializer<'de>>(from: D) -> Result<u8, D::Error> {
    let value = f64::deserialize(from)?;
    if (0.0..=100.0).contains(&value) {
        return Ok(value.round() as u8);
    }
    Err(serde::de::Error::custom("not a percentage"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VideoState {
    Loading,
    Playing,
    Paused,
    Buffering,
    Cued,
    Ended,
}

/// An answer the page is owed whatever the client does.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Owed {
    Rejected { id: u32 },
    ExportFailed { id: u32 },
}

impl Owed {
    pub fn message(&self) -> PageMessage<'static> {
        match *self {
            Self::Rejected { id } => PageMessage::Rejected {
                id,
                reason: pylon_activities_api::ActionSendResult::Invalid.as_str(),
            },
            Self::ExportFailed { id } => PageMessage::Export {
                id,
                result: Err(ExportError::Failed),
            },
        }
    }
}

/// Reads what a page posted. `capabilities` are its bundle's.
pub(crate) fn read(
    json: &str,
    bytes: Option<Vec<u8>>,
    capabilities: &[Capability],
) -> (PageEvent, Option<Owed>) {
    #[derive(Deserialize)]
    struct Envelope {
        from: String,
        #[serde(default)]
        message: Value,
    }
    let dropped = |why: String| PageEvent::Dropped(why);
    let Envelope { from, message } = match serde_json::from_str(json) {
        Ok(envelope) => envelope,
        Err(error) => {
            let owed = unreadable_action(json).map(|id| Owed::Rejected { id });
            // What it was is not told: a part of it may be in the error.
            let why = format!("not readable as JSON ({:?})", error.classify());
            return (dropped(why), owed);
        }
    };
    match from.as_str() {
        "bundle" => match read_ui_message(
            RawUiMessage {
                json: message,
                bytes,
            },
            capabilities,
        ) {
            Ok(UiMessage::ActionRefused { id, why }) => {
                (dropped(why.to_owned()), Some(Owed::Rejected { id }))
            }
            Ok(UiMessage::ExportRefused { id, why }) => {
                (dropped(why.to_owned()), Some(Owed::ExportFailed { id }))
            }
            Ok(UiMessage::Fullscreen { .. }) if !capabilities.contains(&Capability::Player) => {
                let why = "fullscreen from a bundle without the player capability";
                (dropped(why.to_owned()), None)
            }
            Ok(UiMessage::Player(ref op))
                if !capabilities.contains(&Capability::Player)
                    || !matches!(op, PlayerOp::Describe { .. }) =>
            {
                let why = if !capabilities.contains(&Capability::Player) {
                    "player message from a bundle without the player capability"
                } else {
                    "player operation handled by the page, not the client"
                };
                (dropped(why.to_owned()), None)
            }
            Ok(message) => (PageEvent::Bundle(message), None),
            Err(why) => (dropped(why.to_string()), None),
        },
        "shell" => match serde_json::from_value(message) {
            Ok(message) => (PageEvent::Shell(message), None),
            Err(_) => (dropped("an unknown message of the page's".to_owned()), None),
        },
        _ => (dropped("neither the bundle nor the page".to_owned()), None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pylon_activities_api::ActivitySound;
    use std::sync::Arc;

    const ALL: &[Capability] = &[Capability::Player, Capability::Export, Capability::Sound];

    fn bundle(message: Value) -> String {
        json!({ "from": "bundle", "message": message }).to_string()
    }

    #[test]
    fn what_a_bundle_says_is_checked() {
        let (event, owed) = read(&bundle(json!({ "type": "ready" })), None, &[]);
        assert_eq!((event, owed), (PageEvent::Bundle(UiMessage::Ready), None));
        let sound = bundle(json!({ "type": "sound", "name": "deal" }));
        let (event, _) = read(&sound, None, ALL);
        let deal = UiMessage::Sound(ActivitySound::Deal);
        assert_eq!(event, PageEvent::Bundle(deal));
        for (json, capabilities) in [
            (sound, &[][..]),
            (bundle(json!({ "type": "input" })), ALL),
            (bundle(json!("x")), ALL),
            (json!({ "from": "bundle" }).to_string(), ALL),
            (
                json!({ "from": "else", "message": { "type": "ready" } }).to_string(),
                ALL,
            ),
            (json!({ "message": { "type": "ready" } }).to_string(), ALL),
            ("[".to_owned(), ALL),
        ] {
            let (event, owed) = read(&json, None, capabilities);
            assert!(matches!(event, PageEvent::Dropped(_)), "{json}");
            assert_eq!(owed, None);
        }
    }

    #[test]
    fn only_a_bundle_with_a_player_asks_for_fullscreen() {
        let json = bundle(json!({ "type": "fullscreen", "on": true }));
        let (event, _) = read(&json, None, &[Capability::Player]);
        assert_eq!(event, PageEvent::Bundle(UiMessage::Fullscreen { on: true }));
        let (event, owed) = read(&json, None, &[Capability::Export, Capability::Sound]);
        assert!(matches!(event, PageEvent::Dropped(_)));
        assert_eq!(owed, None);
    }

    #[test]
    fn only_a_bundle_with_a_player_can_request_describe() {
        let describe = bundle(json!({
            "type": "player",
            "op": "describe",
            "id": 4,
            "videoId": "dQw4w9WgXcQ",
        }));
        let (event, owed) = read(&describe, None, &[Capability::Player]);
        assert_eq!(
            event,
            PageEvent::Bundle(UiMessage::Player(PlayerOp::Describe {
                id: 4,
                video_id: "dQw4w9WgXcQ".to_owned(),
            }))
        );
        assert_eq!(owed, None);

        // Without the player capability, even Describe is dropped.
        let (event, owed) = read(&describe, None, &[Capability::Export, Capability::Sound]);
        assert!(matches!(event, PageEvent::Dropped(_)));
        assert_eq!(owed, None);

        // Other player operations are handled by the shell page and must not reach the host.
        for op in [
            json!({ "type": "player", "op": "play" }),
            json!({ "type": "player", "op": "pause" }),
            json!({ "type": "player", "op": "unload" }),
            json!({ "type": "player", "op": "place", "rect": null }),
            json!({ "type": "player", "op": "load", "videoId": "dQw4w9WgXcQ", "startMs": 0, "play": true }),
        ] {
            let msg = bundle(op);
            let (event, owed) = read(&msg, None, ALL);
            assert!(matches!(event, PageEvent::Dropped(_)), "{msg}");
            assert_eq!(owed, None);
            let (event, owed) = read(&msg, None, &[]);
            assert!(matches!(event, PageEvent::Dropped(_)), "{msg}");
            assert_eq!(owed, None);
        }
    }

    #[test]
    fn an_action_or_an_export_that_is_refused_is_answered() {
        let deep = "[".repeat(200) + &"]".repeat(200);
        for json in [
            bundle(json!({ "type": "action", "id": 7 })),
            format!(r#"{{"from":"bundle","message":{{"type":"action","id":7,"data":{deep}}}}}"#),
            r#"{"from":"bundle","message":{"type":"action","id":7,"data":"\ud800"}}"#.to_owned(),
        ] {
            let (event, owed) = read(&json, None, ALL);
            assert!(matches!(event, PageEvent::Dropped(_)), "{json}");
            assert_eq!(owed, Some(Owed::Rejected { id: 7 }), "{json}");
        }
        let export = json!({ "type": "export", "id": 9, "op": "save", "name": "a.png" });
        let (event, owed) = read(&bundle(export), Some(vec![1, 2]), ALL);
        assert!(matches!(event, PageEvent::Dropped(_)));
        assert_eq!(owed, Some(Owed::ExportFailed { id: 9 }));
        let (json, _) = Owed::Rejected { id: 7 }.message().encode();
        let answer: Value = serde_json::from_str(&json).unwrap();
        let expected = json!({ "type": "rejected", "id": 7, "reason": "invalid" });
        assert_eq!(answer, json!({ "to": "bundle", "message": expected }));
    }

    #[test]
    fn the_pages_own_words_are_read() {
        let shell = |message: Value| {
            let json = json!({ "from": "shell", "message": message }).to_string();
            read(&json, None, &[]).0
        };
        for (message, expected) in [
            (
                json!({ "type": "audible", "on": true }),
                ShellMessage::Audible { on: true },
            ),
            (
                json!({ "type": "volume", "volume": 40.4, "muted": false }),
                ShellMessage::Volume {
                    volume: 40,
                    muted: false,
                },
            ),
            (
                json!({ "type": "captions", "on": false }),
                ShellMessage::Captions { on: false },
            ),
            (
                json!({ "type": "state", "state": "buffering" }),
                ShellMessage::State {
                    state: VideoState::Buffering,
                },
            ),
            (
                json!({ "type": "error", "code": 150 }),
                ShellMessage::Error { code: Some(150) },
            ),
            (
                json!({ "type": "error", "code": null }),
                ShellMessage::Error { code: None },
            ),
        ] {
            assert_eq!(shell(message), PageEvent::Shell(expected));
        }
        for wrong in [
            json!({ "type": "volume", "volume": 300, "muted": false }),
            json!({ "type": "x" }),
        ] {
            assert!(matches!(shell(wrong), PageEvent::Dropped(_)));
        }
    }

    #[test]
    fn bytes_go_beside_the_words() {
        let frame = StateFrame {
            kind: StateKind::Delta,
            generation: 3,
            payload: Arc::from([1, 2, 3]),
        };
        let (json, bytes) = PageMessage::State(&frame).encode();
        let expected = json!({ "type": "state", "kind": "delta", "generation": 3 });
        let expected = json!({ "to": "bundle", "message": expected });
        assert_eq!(serde_json::from_str::<Value>(&json).unwrap(), expected);
        assert_eq!(bytes, Some(vec![1, 2, 3]));
        let (json, bytes) = PageMessage::Active(false).encode();
        let expected = json!({ "to": "shell", "message": { "type": "active", "active": false } });
        assert_eq!(serde_json::from_str::<Value>(&json).unwrap(), expected);
        assert_eq!(bytes, None);
    }
}
