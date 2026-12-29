//! The activity UIs this client ships as web bundles, by the server's activity id. Each is plain
//! HTML, JS and CSS with no build step, embedded as text and inlined into one document.

use std::sync::OnceLock;

use crate::srcdoc::build_srcdoc;

/// What a bundle may ask of the client beyond the bridge every bundle has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Capability {
    /// Drives the video surface under its frame, and may ask for fullscreen.
    Player,
    /// Saves a PNG it made, or shares it to the room's channel.
    Export,
    /// Plays the client's card sounds.
    Sound,
}

/// An activity's web bundle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bundle {
    pub activity_id: &'static str,
    /// The document it runs in, for a frame with `sandbox="allow-scripts"`.
    pub srcdoc: &'static str,
    pub capabilities: &'static [Capability],
}

/// The bundle of an activity, or None when this client has no UI for it.
pub fn bundle(activity_id: &str) -> Option<Bundle> {
    let source = SOURCES.iter().find(|s| s.activity_id == activity_id)?;
    Some(Bundle {
        activity_id: source.activity_id,
        srcdoc: source.srcdoc(),
        capabilities: source.capabilities,
    })
}

type File = (&'static str, &'static str);

struct Source {
    activity_id: &'static str,
    html: &'static str,
    /// The bundle's own files, by the path its index.html names them with.
    files: &'static [File],
    capabilities: &'static [Capability],
    built: OnceLock<String>,
}

impl Source {
    fn srcdoc(&self) -> &str {
        self.built.get_or_init(|| {
            build_srcdoc(self.html, &[&SHARED, self.files].concat())
                .unwrap_or_else(|error| panic!("the {} bundle: {error}", self.activity_id))
        })
    }
}

/// The files any bundle may load; each index.html names the ones it uses.
static SHARED: [File; 8] = [
    ("../shared/base.css", include_str!("../ui/shared/base.css")),
    (
        "../shared/bridge.js",
        include_str!("../ui/shared/bridge.js"),
    ),
    ("../shared/room.js", include_str!("../ui/shared/room.js")),
    ("../shared/seats.js", include_str!("../ui/shared/seats.js")),
    ("../shared/duel.js", include_str!("../ui/shared/duel.js")),
    (
        "../shared/player.js",
        include_str!("../ui/shared/player.js"),
    ),
    (
        "../shared/casino.css",
        include_str!("../ui/shared/casino.css"),
    ),
    ("../shared/cards.js", include_str!("../ui/shared/cards.js")),
];

macro_rules! source {
    ($id:literal, [$($name:literal),*], $capabilities:expr) => {
        Source {
            activity_id: $id,
            html: include_str!(concat!("../ui/", $id, "/index.html")),
            files: &[$(($name, include_str!(concat!("../ui/", $id, "/", $name)))),*],
            capabilities: $capabilities,
            built: OnceLock::new(),
        }
    };
}

static SOURCES: [Source; 10] = [
    source!("tic_tac_toe", ["style.css", "main.js"], &[]),
    source!("connect4", ["style.css", "main.js"], &[]),
    source!(
        "uno",
        ["style.css", "faces.js", "steps.js", "main.js"],
        &[Capability::Sound]
    ),
    source!("chess", ["style.css", "pieces.js", "main.js"], &[]),
    source!(
        "watch_together",
        ["style.css", "sync.js", "icons.js", "scene.js", "main.js"],
        &[Capability::Player]
    ),
    source!("blackjack", ["style.css", "main.js"], &[]),
    source!("poker", ["style.css", "main.js"], &[]),
    source!(
        "whiteboard",
        [
            "style.css",
            "net.js",
            "icons.js",
            "stamps.js",
            "engine.js",
            "board.js",
            "widgets.js",
            "main.js"
        ],
        &[Capability::Export]
    ),
    source!(
        "lucky_seven",
        ["style.css", "faces.js", "steps.js", "main.js"],
        &[Capability::Sound]
    ),
    source!(
        "codewords",
        ["style.css", "ui.js", "steps.js", "main.js"],
        &[Capability::Sound]
    ),
];

#[cfg(test)]
#[path = "bundle_tests.rs"]
mod tests;
