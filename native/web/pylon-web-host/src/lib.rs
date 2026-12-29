//! Web pages for the client, drawn off screen by a process of their own: an activity's bundle, or a
//! chat's YouTube video.
//!
//! - `WebHost` starts the helper when a page is first wanted, ends it when none has been open for a
//!   while, and says how it is (`HelperState`).
//! - `Surface` is one page. Its pictures come as pixels at the moment they are to be shown, its sound
//!   goes to the `ProgramFeed` it was given, and everything else it says is a `SurfaceEvent`.
//! - `PageMessage` and `PageEvent` are what is said to a page and what it says, checked.
//!
//! No call waits for the helper, and none panics when it has gone. Events come on threads of this
//! library, one at a time for each surface but for `FrameReady`, and must be taken at once.

mod frames;
mod host;
mod os;
mod page;
mod pump;
mod surface;

pub use frames::Frame;
pub use host::{CannotStart, HelperState, HostConfig, Stopped, WebHost};
pub use page::{PageEvent, PageMessage, ShellMessage, VideoState};
pub use surface::{
    ClipboardRequest, OpenError, Page, Surface, SurfaceEvent, SurfaceFigures, SurfaceSpec,
};

pub use pylon_web_ipc::{
    Button, Buttons, Composition, Cursor, Edit, Key, KeyName, Modifiers, Pointer, PointerAction,
    PointerKind, Rect, SandboxReport, ScrollDelta, Wheel,
};
