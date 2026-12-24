//! Studio theme, embedded Inter font, Tabler SVG icon catalog, picture decoding and caching,
//! avatars, and raw GPUI widgets.

pub mod assets;
pub mod avatar;
mod code_colors;
pub mod emoji_text;
pub mod fonts;
pub mod icons;
pub mod image_cache;
pub mod motion;
pub mod pictures;
pub mod theme;
pub mod widgets;

pub use assets::PylonAssets;
pub use avatar::{Avatar, AvatarSize, Presence, avatar_initial, decode_avatar_image};
pub use emoji_text::{emoji_ranges, emoji_text};
pub use fonts::{FONT_FAMILY, code_font, emoji_font, register_fonts, ui_font};
pub use icons::{Icon, icon};
pub use image_cache::{IMAGE_CACHE_BUDGET, ImageCache, ImageCacheStats};
pub use pictures::{
    Picture, PictureError, PictureHeader, PictureKind, PreparedAvatar, decode_for_box, decode_full,
    decode_to_crop, encode_png, picture_header, picture_kind, prepare_avatar, prepare_avatar_at,
    still_size_for_box,
};
/// Cuts a text short between the characters a person sees, so that no emoji is halved.
pub use pylon_markdown::clip_text;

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
