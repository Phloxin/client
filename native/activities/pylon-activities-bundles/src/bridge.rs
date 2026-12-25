//! The client's side of the bridge to a bundle: the checks on what a bundle posts, and the values
//! the client sends it.

use std::fmt;

use pylon_activities_api::{
    ActivitySound, ClientId, ExportOp, ThemeVars,
    frames::{MAX_CONTROL_BODY, encode_action},
    youtube::is_video_id,
};
use serde::{Deserialize, Serialize};
use serde_json::{Number, Value};

use crate::bundle::Capability;

/// The client's CSS variables the bundles use, sent as `theme`.
pub const THEME_VARS: [&str; 16] = [
    "--color-background",
    "--color-background-soft",
    "--color-background-mute",
    "--color-surface",
    "--color-text",
    "--color-text-secondary",
    "--color-text-tertiary",
    "--color-primary",
    "--color-primary-hover",
    "--color-success",
    "--color-danger",
    "--color-border",
    "--color-border-light",
    "--font-family-primary",
    "--border-radius-sm",
    "--border-radius-md",
];

/// The theme for the bundles, from what each variable is in the client.
pub fn theme_vars(mut value: impl FnMut(&str) -> String) -> ThemeVars {
    ThemeVars(
        THEME_VARS
            .into_iter()
            .map(|name| (name.to_owned(), value(name).trim().to_owned()))
            .collect(),
    )
}

/// A sound a bundle may ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BundleSound {
    /// As the bundle names it.
    pub name: &'static str,
    pub sound: ActivitySound,
    /// The soundpack's file for it, without `.wav`.
    pub file: &'static str,
}

pub const BUNDLE_SOUNDS: [BundleSound; 4] = [
    BundleSound {
        name: "deal",
        sound: ActivitySound::Deal,
        file: "activity_card_deal",
    },
    BundleSound {
        name: "slide",
        sound: ActivitySound::Slide,
        file: "activity_card_slide",
    },
    BundleSound {
        name: "shuffle",
        sound: ActivitySound::Shuffle,
        file: "activity_card_shuffle",
    },
    BundleSound {
        name: "place",
        sound: ActivitySound::Place,
        file: "activity_card_place",
    },
];

pub const MAX_EXPORT_BYTES: usize = 8 * 1024 * 1024;

const MAX_POSITION_MS: u32 = 86_400_000;
const RATES: [u32; 8] = [25, 50, 75, 100, 125, 150, 175, 200];
const PNG_SIGNATURE: [u8; 8] = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];

/// A message as the page hands it over, in two parts so that bytes never go through JSON: what the
/// bundle posted as JSON, and beside it the bytes of its `data` when that was a `Uint8Array`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RawUiMessage {
    pub json: Value,
    pub bytes: Option<Vec<u8>>,
}

impl From<Value> for RawUiMessage {
    fn from(json: Value) -> Self {
        Self { json, bytes: None }
    }
}

/// What a bundle asks for, checked.
#[derive(Debug, Clone, PartialEq)]
pub enum UiMessage {
    /// The bundle listens now. A bundle that says so again has started over.
    Ready,
    /// `id` is the bundle's own.
    Action {
        id: u32,
        data: Value,
    },
    /// An action without data the room could be sent, but which can be answered: `rejected`, with
    /// the reason `ActionSendResult::Invalid` has.
    ActionRefused {
        id: u32,
        why: &'static str,
    },
    /// Lossy data for the room.
    Input(Vec<u8>),
    /// Whether leaving now would cost a round.
    Status {
        busy: bool,
    },
    /// Read for every bundle: only one with `Capability::Player` has a surface it can mean.
    Player(PlayerOp),
    /// Read for every bundle: only one with `Capability::Player` may have it done.
    Fullscreen {
        on: bool,
    },
    Export {
        op: ExportOp,
        id: u32,
        name: String,
        data: Vec<u8>,
    },
    /// An export that failed a check but can be answered, with `ExportError::Failed`.
    ExportRefused {
        id: u32,
        why: &'static str,
    },
    Sound(ActivitySound),
}

#[derive(Debug, Clone, PartialEq)]
pub enum PlayerOp {
    /// Where the video sits in the bundle's frame. None hides it.
    Place(Option<PlayerRect>),
    Load {
        video_id: String,
        start_ms: u32,
        play: bool,
    },
    Play,
    Pause,
    Unload,
    Seek {
        position_ms: u32,
    },
    /// 0 to 100.
    Volume {
        volume: f64,
        muted: bool,
    },
    /// In percent.
    Rate(u32),
    Captions {
        on: bool,
    },
    /// Asks for a video's title and whether it can be played here.
    Describe {
        id: u32,
        video_id: String,
    },
}

/// In CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlayerRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Why a message was dropped, for the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dropped(pub String);

impl fmt::Display for Dropped {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Dropped {}

/// A message a bundle with `capabilities` posted, checked. Nothing a bundle posts is acted on
/// before this.
pub fn read_ui_message(
    message: RawUiMessage,
    capabilities: &[Capability],
) -> Result<UiMessage, Dropped> {
    let RawUiMessage { json, bytes } = message;
    let Value::Object(mut fields) = json else {
        return Err(drop("not an object"));
    };
    let field = |name: &str| fields.get(name);
    let boolean = |name: &str| field(name).and_then(Value::as_bool);
    match field("type").and_then(Value::as_str) {
        Some("ready") => Ok(UiMessage::Ready),
        Some("action") => {
            let id = id(field("id"))
                .ok_or_else(|| drop("action id is not an integer from 0 to 2^32 - 1"))?;
            Ok(match fields.remove("data") {
                Some(data) => UiMessage::Action { id, data },
                None => UiMessage::ActionRefused {
                    id,
                    why: "action data is not a JSON value",
                },
            })
        }
        Some("input") => bytes
            .map(UiMessage::Input)
            .ok_or_else(|| drop("input data is not a Uint8Array")),
        Some("status") => boolean("busy")
            .map(|busy| UiMessage::Status { busy })
            .ok_or_else(|| drop("status busy is not a boolean")),
        Some("player") => read_player_op(field).map(UiMessage::Player),
        Some("fullscreen") => boolean("on")
            .map(|on| UiMessage::Fullscreen { on })
            .ok_or_else(|| drop("fullscreen on is not a boolean")),
        Some("export") => {
            if !capabilities.contains(&Capability::Export) {
                return Err(drop("export from a bundle without the capability"));
            }
            let id = id(field("id"))
                .ok_or_else(|| drop("export id is not an integer from 0 to 2^32 - 1"))?;
            Ok(read_export(id, field, bytes)
                .unwrap_or_else(|why| UiMessage::ExportRefused { id, why }))
        }
        Some("sound") => {
            if !capabilities.contains(&Capability::Sound) {
                return Err(drop("sound from a bundle without the capability"));
            }
            let name = field("name");
            BUNDLE_SOUNDS
                .iter()
                .find(|sound| name.and_then(Value::as_str) == Some(sound.name))
                .map(|sound| UiMessage::Sound(sound.sound))
                .ok_or_else(|| drop(format!("unknown sound {}", shown(name))))
        }
        _ => Err(drop(format!("unknown type {}", shown(field("type"))))),
    }
}

/// The id of a bundle's action in a page's message whose JSON does not parse into a `Value`: it
/// nests too deep, or has half a character in its text. The bundle waits for an answer to that id,
/// which is `rejected` with the reason `ActionSendResult::Invalid` has. None when the message is
/// anything else, or cannot be read even this far.
pub fn unreadable_action(json: &str) -> Option<u32> {
    // Every field not named here is skipped over, whatever is in it.
    #[derive(Deserialize)]
    struct Envelope {
        from: String,
        message: Message,
    }
    #[derive(Deserialize)]
    struct Message {
        #[serde(rename = "type")]
        kind: String,
        id: Value,
    }
    let Envelope { from, message } = serde_json::from_str(json).ok()?;
    if from != "bundle" || message.kind != "action" {
        return None;
    }
    id(Some(&message.id))
}

fn read_player_op<'a>(field: impl Fn(&str) -> Option<&'a Value>) -> Result<PlayerOp, Dropped> {
    let boolean = |name: &str| field(name).and_then(Value::as_bool);
    let position = |name: &str| integer(field(name), MAX_POSITION_MS);
    let video_id = |name: &str| {
        field(name)
            .and_then(Value::as_str)
            .filter(|id| is_video_id(id))
            .map(str::to_owned)
    };
    match field("op").and_then(Value::as_str) {
        Some("place") => read_rect(field("rect"))
            .map(PlayerOp::Place)
            .ok_or_else(|| {
                drop("player place rect is not null or four finite numbers that are not negative")
            }),
        Some("load") => Ok(PlayerOp::Load {
            video_id: video_id("videoId")
                .ok_or_else(|| drop("player load videoId is not a video id"))?,
            start_ms: position("startMs")
                .ok_or_else(|| drop("player load startMs is not a position"))?,
            play: boolean("play").ok_or_else(|| drop("player load play is not a boolean"))?,
        }),
        Some("play") => Ok(PlayerOp::Play),
        Some("pause") => Ok(PlayerOp::Pause),
        Some("unload") => Ok(PlayerOp::Unload),
        Some("seek") => position("positionMs")
            .map(|position_ms| PlayerOp::Seek { position_ms })
            .ok_or_else(|| drop("player seek positionMs is not a position")),
        Some("volume") => Ok(PlayerOp::Volume {
            volume: length(field("volume"))
                .filter(|volume| *volume <= 100.0)
                .ok_or_else(|| drop("player volume is not 0 to 100"))?,
            muted: boolean("muted").ok_or_else(|| drop("player volume muted is not a boolean"))?,
        }),
        Some("rate") => integer(field("rate"), u32::MAX)
            .filter(|rate| RATES.contains(rate))
            .map(PlayerOp::Rate)
            .ok_or_else(|| drop("player rate is not one of the eight")),
        Some("captions") => boolean("on")
            .map(|on| PlayerOp::Captions { on })
            .ok_or_else(|| drop("player captions on is not a boolean")),
        Some("describe") => Ok(PlayerOp::Describe {
            id: id(field("id"))
                .ok_or_else(|| drop("player describe id is not an integer from 0 to 2^32 - 1"))?,
            video_id: video_id("videoId")
                .ok_or_else(|| drop("player describe videoId is not a video id"))?,
        }),
        _ => Err(drop(format!("unknown player op {}", shown(field("op"))))),
    }
}

/// `Some(None)` is the null that hides the video.
fn read_rect(rect: Option<&Value>) -> Option<Option<PlayerRect>> {
    let rect = rect?;
    if rect.is_null() {
        return Some(None);
    }
    let side = |name: &str| length(rect.get(name));
    Some(Some(PlayerRect {
        x: side("x")?,
        y: side("y")?,
        width: side("width")?,
        height: side("height")?,
    }))
}

fn read_export<'a>(
    id: u32,
    field: impl Fn(&str) -> Option<&'a Value>,
    bytes: Option<Vec<u8>>,
) -> Result<UiMessage, &'static str> {
    let op = match field("op").and_then(Value::as_str) {
        Some("save") => ExportOp::Save,
        Some("share") => ExportOp::Share,
        _ => return Err("export op is not save or share"),
    };
    let name = field("name")
        .and_then(Value::as_str)
        .filter(|name| is_png_name(name))
        .ok_or("export name is not a plain .png name")?
        .to_owned();
    let data = bytes.ok_or("export data is not a Uint8Array")?;
    if data.len() > MAX_EXPORT_BYTES {
        return Err("export data is over 8 MiB");
    }
    if !data.starts_with(&PNG_SIGNATURE) {
        return Err("export data is not a PNG");
    }
    Ok(UiMessage::Export { op, id, name, data })
}

/// A file name with nothing in it a path, a shell or a file dialog would take otherwise: up to 96
/// of A-Z, a-z, 0-9, space, `.`, `_` and `-`, the first a letter or a digit, then `.png`.
fn is_png_name(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".png") else {
        return false;
    };
    stem.len() <= 96
        && stem.starts_with(|c: char| c.is_ascii_alphanumeric())
        && stem
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" ._-".contains(&b))
}

fn drop(why: impl Into<String>) -> Dropped {
    Dropped(why.into())
}

/// The start of a value, for the log.
fn shown(value: Option<&Value>) -> String {
    let text = match value {
        None => "undefined".to_owned(),
        Some(Value::String(text)) => text.clone(),
        Some(value) => value.to_string(),
    };
    text.chars().take(40).collect()
}

fn id(value: Option<&Value>) -> Option<u32> {
    integer(value, u32::MAX)
}

/// A whole number from 0 to `max`, `5.0` being one as it is in JavaScript.
fn integer(value: Option<&Value>, max: u32) -> Option<u32> {
    length(value)
        .filter(|number| number.fract() == 0.0 && *number <= f64::from(max))
        .map(|number| number as u32)
}

/// A finite number that is not negative.
fn length(value: Option<&Value>) -> Option<f64> {
    value
        .and_then(Value::as_number)
        .and_then(Number::as_f64)
        .filter(|number| number.is_finite() && *number >= 0.0)
}

/// Why an action has no frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionFrameError {
    /// Its body is over what the server takes.
    TooLarge,
    /// The data does not serialize.
    Invalid,
}

/// The control frame for an action, under the id the room session gives it.
pub fn action_frame<T: Serialize + ?Sized>(
    wire_id: u32,
    data: &T,
) -> Result<Vec<u8>, ActionFrameError> {
    let action = encode_action(wire_id, data).ok_or(ActionFrameError::Invalid)?;
    if action.body > MAX_CONTROL_BODY {
        return Err(ActionFrameError::TooLarge);
    }
    Ok(action.frame)
}

/// What the client knows of someone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RosterEntry<'a> {
    pub id: &'a ClientId,
    pub name: &'a str,
    /// A URL the bundle can load with no session of its own: a `data:` URL for an avatar the
    /// server gives only to those logged in.
    pub avatar: Option<&'a str>,
}

/// Someone in the room, as the bridge's `init` and `clients` list them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BridgeClient {
    pub id: ClientId,
    pub name: String,
    pub avatar: Option<String>,
}

/// A room's clients, in its order, named from the roster.
pub fn bridge_clients<'a>(
    ids: &[ClientId],
    roster: impl IntoIterator<Item = RosterEntry<'a>> + Clone,
) -> Vec<BridgeClient> {
    ids.iter()
        .map(|id| {
            let known = roster.clone().into_iter().find(|entry| entry.id == id);
            let name = known
                .map(|entry| entry.name)
                .filter(|name| !name.is_empty());
            let avatar = known.and_then(|entry| entry.avatar);
            BridgeClient {
                id: id.clone(),
                name: name.unwrap_or("Unknown").to_owned(),
                avatar: avatar.filter(|url| !url.is_empty()).map(str::to_owned),
            }
        })
        .collect()
}

#[cfg(test)]
#[path = "bridge_tests.rs"]
mod tests;
