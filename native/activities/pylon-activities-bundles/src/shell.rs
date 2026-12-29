//! The pages the client loads: the one an activity's bundle runs in, and the one a chat's YouTube
//! video plays in. `shell/PROTOCOL.md` has what they and the native side say to each other.

use pylon_activities_api::{ThemeVars, youtube::is_video_id};
use serde::Serialize;

use crate::bundle::{Capability, bundle};

/// The viewer's own choice for every activity player.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PlayerChoice {
    /// 0 to 100.
    pub volume: u8,
    pub muted: bool,
    /// Whether subtitles are on.
    pub captions: bool,
}

impl Default for PlayerChoice {
    fn default() -> Self {
        Self {
            volume: 100,
            muted: false,
            captions: false,
        }
    }
}

type Script = (&'static str, &'static str);

macro_rules! scripts {
    ($($name:literal),*) => {
        [$(($name, include_str!(concat!("../shell/", $name)))),*]
    };
}

/// A page's scripts, each after the ones it imports.
static ACTIVITY_SCRIPTS: [Script; 8] = scripts![
    "host.js",
    "envelope.js",
    "youtube.js",
    "embed.js",
    "playerOps.js",
    "surface.js",
    "router.js",
    "activity.js"
];
static VIDEO_SCRIPTS: [Script; 5] = scripts![
    "host.js",
    "envelope.js",
    "youtube.js",
    "embed.js",
    "video.js"
];

/// The page an activity runs in, complete in itself, or None when this client has no UI for it.
/// `player` is for a bundle that has one; what the page reports of it later is what to give the
/// next page.
pub fn activity_shell(
    activity_id: &str,
    theme: &ThemeVars,
    player: PlayerChoice,
) -> Option<String> {
    #[derive(Serialize)]
    struct Start<'a> {
        srcdoc: &'a str,
        player: Option<PlayerChoice>,
        theme: &'a std::collections::BTreeMap<String, String>,
    }
    let bundle = bundle(activity_id)?;
    let has_player = bundle.capabilities.contains(&Capability::Player);
    let start = Start {
        srcdoc: bundle.srcdoc,
        player: has_player.then_some(PlayerChoice {
            volume: player.volume.min(100),
            ..player
        }),
        theme: &theme.0,
    };
    let page = include_str!("../shell/activity.html");
    Some(document(page, &ACTIVITY_SCRIPTS, &start))
}

/// The page a chat's YouTube video plays in, at once, complete in itself. None when `video_id` is
/// not a video's id.
pub fn youtube_shell(video_id: &str) -> Option<String> {
    #[derive(Serialize)]
    struct Start<'a> {
        #[serde(rename = "videoId")]
        video_id: &'a str,
    }
    is_video_id(video_id).then(|| {
        let page = include_str!("../shell/video.html");
        document(page, &VIDEO_SCRIPTS, &Start { video_id })
    })
}

fn document(page: &str, scripts: &[Script], start: &impl Serialize) -> String {
    // `<` is only ever inside a JSON string, and the element's text ends at a `</script`.
    let start = serde_json::to_string(start)
        .expect("strings, numbers and booleans serialize")
        .replace('<', "\\u003c");
    let (before, rest) = page.split_once("{{start}}").expect("the page has a start");
    let (between, after) = rest
        .split_once("{{script}}")
        .expect("the page has a script");
    [before, &start, between, &joined(scripts), after].concat()
}

/// The scripts as one module: without their imports, whose names the scripts before have defined,
/// and without the `export` before what they define.
fn joined(scripts: &[Script]) -> String {
    let mut out = String::new();
    for (_, text) in scripts {
        let mut importing = false;
        for line in text.lines() {
            importing |= line.starts_with("import ");
            if importing {
                importing = !line.contains(" from '");
                continue;
            }
            out.push_str(line.strip_prefix("export ").unwrap_or(line));
            out.push('\n');
        }
    }
    out
}

#[cfg(test)]
#[path = "shell_tests.rs"]
mod tests;
