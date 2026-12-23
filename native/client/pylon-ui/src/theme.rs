use gpui::{
    Background, BoxShadow, FontFeatureTag, FontFeatures, Hsla, Pixels, Rgba, linear_color_stop,
    linear_gradient, point, px, rgb, rgba,
};

/// Studio palette colours, flat surfaces, and semantic tints.
pub const BACKGROUND_HEX: u32 = 0x0f1317;
pub const CANVAS_HEX: u32 = 0x171d23;
pub const WELL_HEX: u32 = 0x0a0d10;
pub const SURFACE_HEX: u32 = 0x242c35;

pub const TEXT_HEX: u32 = 0xe9edf1;
pub const TEXT_2_HEX: u32 = 0xa6b1bc;
pub const TEXT_3_HEX: u32 = 0x78848f;
pub const TEXT_MUTED_RGBA: u32 = 0xe9edf16b;

pub const PRIMARY_HEX: u32 = 0xf0a63c;
pub const PRIMARY_HOVER_HEX: u32 = 0xffbd62;
pub const ON_PRIMARY_HEX: u32 = 0x1d1304;

pub const SUCCESS_HEX: u32 = 0x5cc172;
pub const SUCCESS_HOVER_HEX: u32 = 0x74d489;
pub const DANGER_HEX: u32 = 0xe5545a;
pub const WARNING_HEX: u32 = 0xe0803a;
pub const INFO_HEX: u32 = 0x79aee6;
pub const REACTION_HEX: u32 = 0x57b9a3;

pub const BORDER_HEX: u32 = 0x262e37;
pub const BORDER_LIGHT_HEX: u32 = 0x37414d;
pub const HAIRLINE_RGBA: u32 = 0x262e37b8;

pub const ROW_HOVER_RGBA: u32 = 0x242c35a6;
pub const ROW_JOINED_RGBA: u32 = 0x242c358c;

pub const DANGER_TINT_RGBA: u32 = 0xe5545a29;
pub const DANGER_TINT_HOVER_RGBA: u32 = 0xe5545a42;
pub const SUCCESS_TINT_RGBA: u32 = 0x5cc17229;
pub const SUCCESS_TINT_HOVER_RGBA: u32 = 0x5cc17242;

pub const SCRIM_RGBA: u32 = 0x04060a8c;
pub const FOCUS_RING_HEX: u32 = 0xeeb869;

pub const AVATAR_RGBA: u32 = 0xf0a63c2e;
pub const AVATAR_STACK_HEX: u32 = 0x382d1e;

pub const TILE_TINT_HEX: u32 = 0x3d2f1a;
pub const TILE_AVATAR_HEX: u32 = 0x483212;
pub const PLATE_RGBA: u32 = 0x000000bf;
pub const VIDEO_BUTTON_RGBA: u32 = 0x00000080;
pub const CALL_BAR_HEX: u32 = 0x0c0f13;

pub fn background() -> Rgba {
    rgb(BACKGROUND_HEX)
}

pub fn canvas() -> Rgba {
    rgb(CANVAS_HEX)
}

pub fn well() -> Rgba {
    rgb(WELL_HEX)
}

pub fn surface() -> Rgba {
    rgb(SURFACE_HEX)
}

pub fn text() -> Rgba {
    rgb(TEXT_HEX)
}

pub fn text_2() -> Rgba {
    rgb(TEXT_2_HEX)
}

pub fn text_3() -> Rgba {
    rgb(TEXT_3_HEX)
}

pub fn text_muted() -> Rgba {
    rgba(TEXT_MUTED_RGBA)
}

pub fn primary() -> Rgba {
    rgb(PRIMARY_HEX)
}

pub fn primary_hover() -> Rgba {
    rgb(PRIMARY_HOVER_HEX)
}

pub fn on_primary() -> Rgba {
    rgb(ON_PRIMARY_HEX)
}

pub fn success() -> Rgba {
    rgb(SUCCESS_HEX)
}

pub fn success_hover() -> Rgba {
    rgb(SUCCESS_HOVER_HEX)
}

pub fn danger() -> Rgba {
    rgb(DANGER_HEX)
}

pub fn warning() -> Rgba {
    rgb(WARNING_HEX)
}

pub fn info() -> Rgba {
    rgb(INFO_HEX)
}

pub fn reaction() -> Rgba {
    rgb(REACTION_HEX)
}

pub fn border() -> Rgba {
    rgb(BORDER_HEX)
}

pub fn border_light() -> Rgba {
    rgb(BORDER_LIGHT_HEX)
}

pub fn hairline() -> Rgba {
    rgba(HAIRLINE_RGBA)
}

pub fn row_hover() -> Rgba {
    rgba(ROW_HOVER_RGBA)
}

pub fn row_joined() -> Rgba {
    rgba(ROW_JOINED_RGBA)
}

pub fn danger_tint() -> Rgba {
    rgba(DANGER_TINT_RGBA)
}

pub fn danger_tint_hover() -> Rgba {
    rgba(DANGER_TINT_HOVER_RGBA)
}

pub fn success_tint() -> Rgba {
    rgba(SUCCESS_TINT_RGBA)
}

pub fn success_tint_hover() -> Rgba {
    rgba(SUCCESS_TINT_HOVER_RGBA)
}

pub fn scrim() -> Rgba {
    rgba(SCRIM_RGBA)
}

pub fn focus_ring() -> Rgba {
    rgb(FOCUS_RING_HEX)
}

pub fn avatar() -> Rgba {
    rgba(AVATAR_RGBA)
}

pub fn avatar_text() -> Rgba {
    primary()
}

pub fn avatar_stack() -> Rgba {
    rgb(AVATAR_STACK_HEX)
}

pub fn tile_tint() -> Rgba {
    rgb(TILE_TINT_HEX)
}

pub fn tile_avatar() -> Rgba {
    rgb(TILE_AVATAR_HEX)
}

pub fn plate() -> Rgba {
    rgba(PLATE_RGBA)
}

pub fn video_button() -> Rgba {
    rgba(VIDEO_BUTTON_RGBA)
}

pub fn call_bar() -> Rgba {
    rgb(CALL_BAR_HEX)
}

/// Text scale in logical pixels.
pub const TEXT_XS: f32 = 11.0;
pub const TEXT_SM: f32 = 12.0;
pub const TEXT_BASE: f32 = 13.0;
pub const TEXT_MD: f32 = 14.0;
pub const TEXT_LG: f32 = 15.0;
pub const TEXT_XL: f32 = 17.0;

pub const LINE_HEIGHT_TEXT: f32 = 1.55;
pub const LINE_HEIGHT_ROW: f32 = 1.4;

/// Spacing scale in logical pixels.
pub const SPACE_1: f32 = 4.0;
pub const SPACE_2: f32 = 8.0;
pub const SPACE_3: f32 = 12.0;
pub const SPACE_4: f32 = 16.0;
pub const SPACE_5: f32 = 20.0;

/// Corner radius scale in logical pixels.
///
/// Mirrors the CSS scale (`--radius-xs=6, --radius-sm=8, --radius-md=10, --radius-lg=14,
/// --radius-xl=18`) shifted up one tier name:
/// - `RADIUS_SM` (6): inputs, chips, menu items, compact badges
/// - `RADIUS_MD` (8): buttons, dock controls, channel rows
/// - `RADIUS_LG` (10): segmented controls, menus, joined channel cards
/// - `RADIUS_XL` (14): dock tray, dialogs, settings cards, server header card, call bar
/// - `RADIUS_2XL` (18): floating main canvas card, incoming call card
pub const RADIUS_SM: f32 = 6.0;
pub const RADIUS_MD: f32 = 8.0;
pub const RADIUS_LG: f32 = 10.0;
pub const RADIUS_XL: f32 = 14.0;
pub const RADIUS_2XL: f32 = 18.0;

/// Focus ring border thickness in logical pixels.
pub const FOCUS_RING_WIDTH: f32 = 2.0;

/// Sidebar dimensions in logical pixels.
pub const SIDEBAR_DEFAULT_WIDTH: f32 = 240.0;
pub const SIDEBAR_MIN_WIDTH: f32 = 180.0;
pub const SIDEBAR_MAX_WIDTH: f32 = 550.0;
pub const CHANNEL_ROW_PAD_Y: f32 = 7.0;
pub const CHANNEL_ROW_PAD_X: f32 = 8.0;
pub const CHANNEL_ICON_SIZE: f32 = 25.0;
pub const CHANNEL_RAIL_WIDTH: f32 = 3.0;
pub const CHANNEL_RAIL_INSET: f32 = 6.0;
pub const MEMBER_ROW_INDENT: f32 = 22.0;
pub const MEMBER_ROW_PAD_Y: f32 = 5.0;
pub const MEMBER_ROW_PAD_X: f32 = 8.0;
pub const MEMBER_STATUS_ICON_SIZE: f32 = 18.0;
pub const MEMBER_AVATAR_SIZE: f32 = 22.0;

/// Dock dimensions in logical pixels.
pub const DOCK_MARGIN_TOP: f32 = 4.0;
pub const DOCK_MARGIN_X: f32 = 10.0;
pub const DOCK_MARGIN_BOTTOM: f32 = 2.0;
pub const DOCK_PADDING: f32 = 8.0;
pub const DOCK_RADIUS: f32 = RADIUS_XL;
pub const DOCK_ICON_SIZE: f32 = 18.0;
pub const DOCK_BUTTON_SIZE: f32 = 30.0;

/// Stage and video tile dimensions in logical pixels.
pub const STAGE_PADDING: f32 = 16.0;
pub const STAGE_GRID_GAP: f32 = 12.0;
pub const STRIP_TILE_WIDTH: f32 = 200.0;
pub const STRIP_TILE_HEIGHT: f32 = 112.0;
pub const STRIP_GAP: f32 = 10.0;
pub const STRIP_BOTTOM_SPACE: f32 = 86.0;
pub const PLAY_BUTTON_SIZE: f32 = 84.0;
pub const PLAY_BUTTON_STRIP_SIZE: f32 = 46.0;
pub const STAGE_BUTTON_SIZE: f32 = 32.0;

/// Menu and dialog dimensions in logical pixels.
pub const MENU_WIDTH: f32 = 230.0;
pub const MENU_PADDING: f32 = 8.0;
pub const MENU_RADIUS: f32 = RADIUS_LG;
pub const MENU_TEXT_SIZE: f32 = TEXT_SM;
pub const MENU_ICON_SIZE: f32 = 16.0;

pub const DIALOG_WIDTH: f32 = 400.0;
pub const DIALOG_RADIUS: f32 = RADIUS_XL;
pub const INCOMING_CALL_RADIUS: f32 = RADIUS_2XL;
pub const INCOMING_CALL_AVATAR_SIZE: f32 = 44.0;
pub const INCOMING_CALL_BUTTON_HEIGHT: f32 = 38.0;

/// Control dimensions in logical pixels.
pub const SLIDER_TRACK_HEIGHT: f32 = 4.0;
pub const SLIDER_THUMB_SIZE: f32 = 14.0;
pub const SLIDER_VIDEO_THUMB_SIZE: f32 = 12.0;
pub const GATE_TRACK_HEIGHT: f32 = 10.0;
pub const GATE_MARKER_WIDTH: f32 = 8.0;
pub const GATE_MARKER_HEIGHT: f32 = 18.0;
pub const TOGGLE_WIDTH: f32 = 40.0;
pub const TOGGLE_HEIGHT: f32 = 22.0;
pub const SCROLLBAR_WIDTH: f32 = 6.0;

/// OpenType `tnum` feature for aligned numeric readouts (ping, timers, volumes).
pub fn tabular_nums() -> FontFeatures {
    FontFeatures::new([(FontFeatureTag::expect_valid(*b"tnum"), 1)])
}

/// Subtle single-layer elevation for active segmented pills and raised chips.
pub fn shadow_1() -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: Hsla::from(rgba(0x04060a40)),
        offset: point(px(0.0), px(1.0)),
        blur_radius: px(2.0),
        spread_radius: px(0.0),
        inset: false,
    }]
}

/// Medium two-layer elevation for docks, cards, and small popovers.
pub fn shadow_2() -> Vec<BoxShadow> {
    vec![
        BoxShadow {
            color: Hsla::from(rgba(0x04060a47)),
            offset: point(px(0.0), px(2.0)),
            blur_radius: px(8.0),
            spread_radius: px(0.0),
            inset: false,
        },
        BoxShadow {
            color: Hsla::from(rgba(0x04060a33)),
            offset: point(px(0.0), px(1.0)),
            blur_radius: px(2.0),
            spread_radius: px(0.0),
            inset: false,
        },
    ]
}

/// Floating elevation shadows shared by menus, popovers, tooltips, and dialogs.
pub fn floating_shadows() -> Vec<BoxShadow> {
    vec![
        BoxShadow {
            color: Hsla::from(rgba(0x04060a59)),
            offset: point(px(0.0), px(15.0)),
            blur_radius: px(36.0),
            spread_radius: px(-5.0),
            inset: false,
        },
        BoxShadow {
            color: Hsla::from(rgba(0x04060a38)),
            offset: point(px(0.0), px(4.0)),
            blur_radius: px(10.0),
            spread_radius: px(-2.0),
            inset: false,
        },
    ]
}

/// Vertical surface gradient lifted slightly toward `surface()` at the top and settled toward
/// `background()` at the bottom.
pub fn gradient_surface() -> Background {
    linear_gradient(
        180.0,
        linear_color_stop(rgb(0x191f25), 0.0),
        linear_color_stop(rgb(0x161c22), 1.0),
    )
}

/// Recessed footer gradient anchored on `well()` with a subtle highlight lip at the bottom.
pub fn gradient_footer() -> Background {
    linear_gradient(
        180.0,
        linear_color_stop(well(), 0.90),
        linear_color_stop(rgb(0x0d1014), 1.0),
    )
}

/// Vertical sheen for primary action buttons from `primary_hover()` down to `primary()`.
pub fn gradient_primary() -> Background {
    linear_gradient(
        180.0,
        linear_color_stop(primary_hover(), 0.0),
        linear_color_stop(primary(), 1.0),
    )
}

/// Brightened vertical sheen for hovered primary action buttons.
pub fn gradient_primary_hover() -> Background {
    linear_gradient(
        180.0,
        linear_color_stop(rgb(0xffc575), 0.0),
        linear_color_stop(primary_hover(), 1.0),
    )
}

/// Convenience helper returning `px(v)` for line heights relative to a text size.
pub fn line_height_for(text_px: f32, factor: f32) -> Pixels {
    px((text_px * factor).round())
}
