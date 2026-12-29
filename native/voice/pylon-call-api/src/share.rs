// Screen share and camera: what is asked for and what is shared.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::SinkId;

/// A list that takes time and can fail. An empty `Ready` means there is nothing to list.
#[derive(Debug, Clone)]
pub enum Listing<T> {
    Loading,
    Ready(Vec<T>),
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareRequest {
    pub target: ShareTarget,
    pub options: ShareOptions,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShareTarget {
    AskTheDesktop,
    /// An id from `ShareSource::id`: `screen:<x>,<y>` or `window:<handle>:0`. Refused on Wayland.
    Source(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareOptions {
    pub fps: u32,
    pub height: u32,
    pub optimize: Optimize,
    pub codec: PreferredCodec,
    pub sound: ShareSound,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Optimize {
    Detail,
    Motion,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PreferredCodec {
    Automatic,
    H264,
    Av1,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ShareSound {
    Off,
    /// Windows only, and only for a window. Elsewhere the sound is refused with `ShareSoundLost`.
    SharedApp,
    SystemWithoutPylon,
    System,
    Apps(Vec<String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SoundApp {
    pub id: String,
    pub name: String,
    pub binary: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ShareSource {
    pub id: String,
    pub title: String,
    pub is_screen: bool,
    pub thumbnail: Option<Arc<Bgra>>,
    pub icon: Option<Arc<Bgra>>,
}

#[derive(Debug)]
pub struct Bgra {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub enum ShareState {
    #[default]
    Off,
    /// The desktop is asking, or the encoder opens, until the first picture is encoded: codec,
    /// size and hardware are known only then.
    Starting,
    Live {
        paused: bool,
        /// `None` for a camera.
        options: Option<ShareOptions>,
        /// Given to the layer like a received picture. Ids from 1 << 32 up, never a receive id.
        preview: Option<SinkId>,
        codec: String,
        hardware: bool,
        width: u32,
        height: u32,
    },
}
