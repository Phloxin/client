//! Studio theme, embedded Inter font, Tabler SVG icon catalog, avatar decoding, and raw GPUI widgets.

pub mod assets;
pub mod avatar;
pub mod fonts;
pub mod icons;
pub mod theme;
pub mod widgets;

pub use assets::PylonAssets;
pub use avatar::{Avatar, AvatarSize, Presence, avatar_initial, decode_avatar_image};
pub use fonts::{FONT_FAMILY, register_fonts};
pub use icons::{Icon, icon};

/// Creates a GPUI platform application pre-configured with `PylonAssets`.
pub fn application() -> gpui::Application {
    gpui_platform::application().with_assets(PylonAssets)
}

/// Registers Pylon's embedded fonts and widget key bindings on the GPUI application context.
pub fn init(cx: &mut gpui::App) -> gpui::Result<()> {
    fonts::register_fonts(cx)?;
    widgets::register_key_bindings(cx);
    Ok(())
}
