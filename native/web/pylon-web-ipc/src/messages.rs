//! What goes over the control channel. Both ends are built and shipped together, so there is one
//! version and no way to speak another.

use serde::{Deserialize, Serialize};

use crate::input::{Composition, Key, Pointer, Wheel};

/// Raised with every change to what is said or to the memory's layout.
pub const PROTOCOL: u32 = 1;

/// The most one message takes, its JSON and the bytes beside it together: above the 8 MiB of the
/// largest picture an activity may export.
pub const MAX_MESSAGE: usize = 9 * 1024 * 1024;

/// The address every page of ours has. It is made up: `.invalid` can never be registered, no
/// socket listens for it, and the helper answers for it itself.
pub const SHELL_ORIGIN: &str = "https://shell.invalid";

/// The most pixels a picture has: those of 3840 by 2160, whatever its shape. A larger view is drawn
/// at a smaller scale.
pub const MAX_PIXELS: u64 = 3840 * 2160;

/// The most a side of a view may be, in CSS pixels.
pub const MAX_SIDE: u32 = 16384;

/// One page. Never used again once it is closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct SurfaceId(pub u64);

/// How large a page is.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct View {
    /// In CSS pixels.
    pub width: u32,
    pub height: u32,
    /// Pixels of the picture for one CSS pixel.
    pub scale: f32,
}

impl View {
    /// What is drawn for a view of this size on a screen of this scale: the same page, at a scale
    /// that keeps the picture within `MAX_PIXELS`. None for a size that cannot be drawn.
    pub fn drawn(width: u32, height: u32, scale: f32) -> Option<Self> {
        if !(1..=MAX_SIDE).contains(&width)
            || !(1..=MAX_SIDE).contains(&height)
            || !scale.is_finite()
            || !(0.1..=10.0).contains(&scale)
        {
            return None;
        }
        let mut view = Self {
            width,
            height,
            scale,
        };
        if view.pixels() > MAX_PIXELS {
            let area = f64::from(width) * f64::from(height);
            view.scale = (MAX_PIXELS as f64 / area).sqrt() as f32;
            // Each side is rounded up, which can take the picture just over.
            while view.pixels() > MAX_PIXELS {
                view.scale *= 0.9995;
            }
        }
        Some(view)
    }

    /// The picture's width and height, rounded as the browser engine rounds them.
    pub fn picture(&self) -> (u32, u32) {
        let side = |css: u32| ((css as f32 * self.scale).ceil() as u32).max(1);
        (side(self.width), side(self.height))
    }

    pub fn pixels(&self) -> u64 {
        let (width, height) = self.picture();
        u64::from(width) * u64::from(height)
    }
}

/// In pixels of the picture, or in CSS pixels where it says so.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// From the client to the helper.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ToHelper {
    /// Opens a page. Beside it the document, and the memory for its pictures.
    Open {
        surface: SurfaceId,
        view: View,
        generation: u32,
        frame_rate: u32,
        /// Every picture is to come with a sum of all its bytes. For tests.
        checksums: bool,
    },
    /// Beside it the memory for the page's sound.
    Sound {
        surface: SurfaceId,
    },
    /// Another size, and beside it other memory when the picture no longer fits.
    View {
        surface: SurfaceId,
        view: View,
        generation: u32,
    },
    /// Hidden, a page draws next to nothing; its sound goes on.
    Hidden {
        surface: SurfaceId,
        hidden: bool,
    },
    Focus {
        surface: SurfaceId,
        focused: bool,
    },
    Pointer {
        surface: SurfaceId,
        pointer: Pointer,
    },
    Wheel {
        surface: SurfaceId,
        wheel: Wheel,
    },
    Key {
        surface: SurfaceId,
        key: Key,
    },
    /// Text put in at the caret, over what is selected: typed, committed or pasted.
    Text {
        surface: SurfaceId,
        text: String,
    },
    Compose {
        surface: SurfaceId,
        composition: Composition,
    },
    Edit {
        surface: SurfaceId,
        edit: Edit,
    },
    /// Beside it a message for the page's script, packed (`pack`).
    Post {
        surface: SurfaceId,
    },
    Close {
        surface: SurfaceId,
    },
    /// Closes every page and ends.
    Shutdown,
}

/// What the clipboard's keys and menu entries do in the page. Copying is not among them: what is
/// selected is told as it changes (`ToHost::Selected`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Edit {
    /// Removes what is selected.
    Delete,
    SelectAll,
    Undo,
    Redo,
}

/// From the helper to the client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ToHost {
    /// The first thing said, before the browser engine starts.
    Hello {
        protocol: u32,
        engine: String,
    },
    /// Pages can be opened.
    Ready,
    /// It ends without having started.
    CannotStart {
        why: Refusal,
    },
    /// What confines the processes that run pages, as the system itself shows it. Said once a page's
    /// process is there and before anything of that page is.
    Sandbox(SandboxReport),
    /// A picture is in the memory.
    Painted {
        surface: SurfaceId,
        picture: Painted,
    },
    /// The page started or stopped making sound.
    Sounding {
        surface: SurfaceId,
        on: bool,
    },
    /// Beside it a message from the page's script, packed (`pack`).
    Posted {
        surface: SurfaceId,
    },
    Cursor {
        surface: SurfaceId,
        cursor: Cursor,
    },
    /// None once there is none to show.
    Tooltip {
        surface: SurfaceId,
        text: Option<String>,
    },
    /// Whether a text field has the caret.
    TextField {
        surface: SurfaceId,
        focused: bool,
    },
    /// Where the characters being composed are, in CSS pixels.
    Composing {
        surface: SurfaceId,
        characters: Vec<Rect>,
    },
    /// The text selected in the page, empty for none.
    Selected {
        surface: SurfaceId,
        text: String,
    },
    /// The page, or something in it, asked for another page to be opened. It was not.
    OpenExternal {
        surface: SurfaceId,
        url: String,
        /// Whether it followed something the user did.
        by_user: bool,
    },
    /// The page's process has gone. Nothing of the page is left but its last picture.
    Crashed {
        surface: SurfaceId,
        why: String,
    },
    /// A page that was asked to close has.
    Closed {
        surface: SurfaceId,
    },
}

/// Why a helper cannot start here, and will not until something about the system changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Refusal {
    /// The system does not let a program make user namespaces, which the browser engine's sandbox
    /// is made of. (Linux.)
    NoUserNamespaces,
    /// There is no Wayland display to draw with. (Linux.)
    NoWayland,
    /// It was started in a way that leaves the sandbox off.
    SandboxOff,
    /// The browser engine did not start.
    Engine { code: i32 },
}

/// A picture that is ready to be taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Painted {
    /// The view it is a picture of: the number that came with it.
    pub generation: u32,
    pub slot: u32,
    /// Rises with every picture of a surface.
    pub serial: u64,
    pub width: u32,
    pub height: u32,
    /// When the engine handed it over, on `clock`.
    pub painted_us: u64,
    /// How long putting it into the memory took.
    pub copy_us: u32,
    /// How many pictures so far were written over before they were taken.
    pub overwritten: u64,
    pub checksum: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxReport {
    /// Whether every process that runs pages is confined.
    pub renderers_confined: bool,
    /// Each of the helper's processes: its kind, and what the system says of it.
    pub processes: Vec<(String, String)>,
}

/// The pointer's look, by its CSS name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Cursor {
    Default,
    /// `cursor: none`.
    None,
    Pointer,
    Text,
    VerticalText,
    Crosshair,
    Move,
    Grab,
    Grabbing,
    NotAllowed,
    Wait,
    Progress,
    Help,
    ContextMenu,
    Cell,
    Copy,
    Alias,
    NoDrop,
    AllScroll,
    ColResize,
    RowResize,
    EwResize,
    NsResize,
    NeswResize,
    NwseResize,
    ZoomIn,
    ZoomOut,
}

/// A message between a page's script and the client, its two parts as one: the JSON, and beside it
/// bytes, or none.
pub fn pack(json: &str, bytes: Option<&[u8]>) -> Vec<u8> {
    let mut packed = Vec::with_capacity(5 + json.len() + bytes.map_or(0, <[u8]>::len));
    packed.extend_from_slice(&(json.len() as u32).to_le_bytes());
    packed.push(bytes.is_some().into());
    packed.extend_from_slice(json.as_bytes());
    packed.extend_from_slice(bytes.unwrap_or_default());
    packed
}

/// The two parts again. None for what `pack` cannot have made.
pub fn unpack(packed: &[u8]) -> Option<(&str, Option<&[u8]>)> {
    let (len, rest) = packed.split_first_chunk::<4>()?;
    let (has_bytes, rest) = rest.split_first()?;
    let (json, bytes) = rest.split_at_checked(u32::from_le_bytes(*len) as usize)?;
    let json = str::from_utf8(json).ok()?;
    match has_bytes {
        0 if bytes.is_empty() => Some((json, None)),
        1 => Some((json, Some(bytes))),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_packed_message_comes_apart_as_it_went_in() {
        for (json, bytes) in [
            ("{}", None),
            ("{\"a\":\"\u{1f600}\"}", Some(&[1u8, 0, 255][..])),
            ("", Some(&[][..])),
        ] {
            assert_eq!(unpack(&pack(json, bytes)), Some((json, bytes)));
        }
    }

    #[test]
    fn what_was_not_packed_is_refused() {
        let good = pack("{}", None);
        let mut long = good.clone();
        long[0] = 200;
        let mut huge = good.clone();
        huge[..4].copy_from_slice(&u32::MAX.to_le_bytes());
        let mut flag = good.clone();
        flag[4] = 2;
        let mut trailing = good.clone();
        trailing.push(1);
        let mut text = good.clone();
        text[5] = 0xff;
        for bad in [vec![], vec![0; 4], long, huge, flag, trailing, text] {
            assert_eq!(unpack(&bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_view_is_drawn_as_asked_up_to_the_most_pixels_and_smaller_above() {
        let view = View::drawn(2560, 1440, 1.0).unwrap();
        assert_eq!((view.scale, view.picture()), (1.0, (2560, 1440)));
        let view = View::drawn(1920, 1080, 2.0).unwrap();
        assert_eq!((view.scale, view.picture()), (2.0, (3840, 2160)));
        let view = View::drawn(5120, 2880, 1.0).unwrap();
        assert_eq!((view.width, view.height), (5120, 2880));
        assert!(view.pixels() <= MAX_PIXELS && view.pixels() > MAX_PIXELS * 99 / 100);
        let mut drawn = 0;
        for width in (1..5000).step_by(97) {
            for height in (1..5000).step_by(89) {
                for scale in [0.5, 1.0, 1.1, 1.25, 1.6666666, 2.0, 3.0] {
                    let view = View::drawn(width, height, scale).unwrap();
                    assert!(view.pixels() <= MAX_PIXELS, "{view:?}");
                    drawn += 1;
                }
            }
        }
        assert!(drawn > 10_000);
    }

    #[test]
    fn a_size_that_cannot_be_drawn_is_refused() {
        for (width, height, scale) in [
            (0, 10, 1.0),
            (10, 0, 1.0),
            (MAX_SIDE + 1, 10, 1.0),
            (10, 10, 0.0),
            (10, 10, -1.0),
            (10, 10, f32::NAN),
            (10, 10, f32::INFINITY),
        ] {
            assert_eq!(View::drawn(width, height, scale), None);
        }
    }
}
