//! The look of everything: the colours of the chosen theme, its surfaces and shadows, and the sizes
//! all themes share.
//!
//! The functions ask no context: they read the look of the thread they are called on, which
//! [`set_look`] chooses for the window's. On any other thread they give the first theme's.

use std::cell::Cell;

use gpui::{
    Background, BoxShadow, FontFeatureTag, FontFeatures, Hsla, Pixels, Rgba, linear_color_stop,
    linear_gradient, point, px, rgb, rgba,
};

mod palettes;

use palettes::Palette;
pub use palettes::Theme;

// ── The look ───────────────────────────────────────────────────────────────

/// The typeface of the interface.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Typeface {
    #[default]
    Inter,
    System,
}

/// What the Appearance settings say about how everything is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look {
    pub theme: Theme,
    pub gradients: bool,
    pub shadows: bool,
    /// How solid the window's grounds are, in percent, while what is behind the window shows
    /// through them. `None` while nothing does.
    pub opacity: Option<u8>,
    pub typeface: Typeface,
}

impl Look {
    pub const DEFAULT: Self = Self {
        theme: Theme::Studio,
        gradients: true,
        shadows: true,
        opacity: None,
        typeface: Typeface::Inter,
    };
}

impl Default for Look {
    fn default() -> Self {
        Self::DEFAULT
    }
}

thread_local! {
    static LOOK: Cell<Look> = const { Cell::new(Look::DEFAULT) };
    static VERSION: Cell<u32> = const { Cell::new(0) };
}

/// Chooses the look of this thread, and says whether it is another one than before. What is on
/// screen changes with the next frame: `cx.refresh_windows()` asks for it.
pub fn set_look(look: Look) -> bool {
    if LOOK.replace(look) == look {
        return false;
    }
    VERSION.set(VERSION.get().wrapping_add(1));
    true
}

pub fn look() -> Look {
    LOOK.get()
}

/// Another number after every change of the look. What keeps colours or shaped letters from frame to
/// frame keeps this beside them and makes them anew when it is another one.
pub fn version() -> u32 {
    VERSION.get()
}

/// Whether what is behind the window shows through its grounds.
pub fn see_through() -> bool {
    look().opacity.is_some()
}

/// Relative luminance of an sRGB colour per WCAG 2.1.
fn relative_luminance(color: Rgba) -> f32 {
    let channel = |c: f32| {
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(color.r) + 0.7152 * channel(color.g) + 0.0722 * channel(color.b)
}

/// Whether the current theme draws on a light canvas.
pub fn is_light() -> bool {
    relative_luminance(canvas()) > 0.5
}

fn now() -> &'static Palette {
    look().theme.palette()
}

/// A colour that lets the rest of what is under it through.
pub fn faded(color: Rgba, share: f32) -> Rgba {
    Rgba {
        a: (share * 255.0 + 0.5).floor() / 255.0,
        ..color
    }
}

// ── Grounds ────────────────────────────────────────────────────────────────

/// The grounds that let what is behind the window through when the settings ask for it. All others,
/// those of menus, dialogs and viewers among them, are solid in every look.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ground {
    /// The window itself: the header, the rail, the edges around the canvas.
    Window,
    /// The canvas, as one ground for all that stands on it: what stands on it is a [`Self::Page`] or
    /// a [`Self::Sheet`] and adds nothing.
    Canvas,
    /// Of a view on the canvas.
    Page,
    /// Of a view on the canvas that is shaded from its top to its bottom.
    Sheet,
    /// The bar the tabs stand in, over the canvas.
    TabBar,
    /// The tab in front, over the bar.
    Tab,
    /// The buttons under the sidebar.
    Dock,
    /// Something sunk into the canvas: the line over the composer, the picture a chat begins with, a
    /// sound.
    Well,
    /// The bar of a choice between a few.
    Choice,
    /// What messages are written in.
    Composer,
    CallBar,
    /// The server's name over the sidebar, and the same under the pointer.
    Server,
    ServerLit,
    /// A button on the canvas, and the same under the pointer.
    Raised,
    RaisedLit,
    /// A card in the chat.
    Card,
}

/// [`Ground::Window`] as a colour, for a frame around something.
pub fn window_ground() -> Hsla {
    let share = look()
        .opacity
        .map_or(1.0, |opacity| f32::from(opacity) / 100.0);
    Hsla::from(background()).opacity(share)
}

/// The shadow of a [`Ground`]. One that lets something through casts none: GPUI draws a shadow under
/// its box as well as around it, and there it would darken what is to be seen.
pub fn ground_shadow() -> Vec<BoxShadow> {
    if see_through() {
        Vec::new()
    } else {
        shadow_2()
    }
}

/// What a ground is painted with.
pub fn ground(ground: Ground) -> Background {
    let p = now();
    // Without an opacity these are what each ground is by itself.
    let Some(opacity) = look().opacity else {
        return match ground {
            Ground::Window => background().into(),
            Ground::Canvas | Ground::Sheet => gradient_surface(),
            Ground::Page | Ground::Tab => canvas().into(),
            Ground::TabBar => Hsla::from(well()).opacity(0.70).into(),
            Ground::Dock => gradient_footer(),
            Ground::Well => well().into(),
            Ground::Choice => faded(well(), 0.80).into(),
            Ground::Composer => solid_mix(well(), 0.85, canvas()).into(),
            Ground::CallBar => faded(well(), 0.85).into(),
            Ground::Server => faded(surface(), 0.45).into(),
            Ground::ServerLit => faded(surface(), 0.75).into(),
            Ground::Raised => surface().into(),
            Ground::RaisedLit => border_light().into(),
            Ground::Card => card().into(),
        };
    };
    let share = f32::from(opacity.min(100)) / 100.0;
    let (color, share) = match ground {
        Ground::Window => (rgb(p.background), share),
        // The canvas over the window's ground, both letting as much through, in one coat.
        Ground::Canvas => {
            let both = 1.0 - (1.0 - share) * (1.0 - share);
            (solid_mix(canvas(), share / both, background()), both)
        }
        Ground::Page | Ground::Sheet => return gpui::transparent_black().into(),
        Ground::Tab => (canvas(), share),
        Ground::TabBar => (well(), 0.70 * share),
        Ground::Dock | Ground::Well => (well(), share),
        Ground::Choice => (well(), 0.80 * share),
        Ground::Composer | Ground::CallBar => (well(), 0.85 * share),
        Ground::Server => (surface(), 0.45 * share),
        Ground::ServerLit => (surface(), 0.75 * share),
        Ground::Raised => (surface(), share),
        Ground::RaisedLit => (border_light(), share),
        Ground::Card => (card(), share),
    };
    Rgba { a: share, ..color }.into()
}

/// The colour of a card in the chat.
fn card() -> Rgba {
    solid_mix(surface(), 0.5, canvas())
}

/// `share` of one colour laid over another.
fn solid_mix(color: Rgba, share: f32, with: Rgba) -> Rgba {
    let mix = |top: f32, under: f32| top * share + under * (1.0 - share);
    Rgba {
        r: mix(color.r, with.r),
        g: mix(color.g, with.g),
        b: mix(color.b, with.b),
        a: 1.0,
    }
}

// ── Colours ────────────────────────────────────────────────────────────────

pub fn background() -> Rgba {
    rgb(now().background)
}

pub fn canvas() -> Rgba {
    rgb(now().canvas)
}

pub fn well() -> Rgba {
    rgb(now().well)
}

pub fn surface() -> Rgba {
    rgb(now().surface)
}

pub fn text() -> Rgba {
    rgb(now().text)
}

pub fn text_2() -> Rgba {
    rgb(now().text_2)
}

pub fn text_3() -> Rgba {
    rgb(now().text_3)
}

pub fn text_muted() -> Rgba {
    rgba(now().text_muted)
}

pub fn primary() -> Rgba {
    rgb(now().primary)
}

pub fn primary_hover() -> Rgba {
    rgb(now().primary_hover)
}

pub fn on_primary() -> Rgba {
    rgb(now().on_primary)
}

pub fn success() -> Rgba {
    rgb(now().success)
}

pub fn success_hover() -> Rgba {
    rgb(now().success_hover)
}

pub fn danger() -> Rgba {
    rgb(now().danger)
}

pub fn warning() -> Rgba {
    rgb(now().warning)
}

/// The name of somebody who is mentioned, in a message and where one is written.
pub fn mention() -> Rgba {
    info()
}

/// Behind it: its colour at 16 %.
pub fn mention_tint() -> Rgba {
    faded(info(), 0.16)
}

pub fn info() -> Rgba {
    rgb(now().mention)
}

pub fn reaction() -> Rgba {
    rgb(now().reaction)
}

pub fn border() -> Rgba {
    rgb(now().border)
}

pub fn border_light() -> Rgba {
    rgb(now().border_light)
}

pub fn hairline() -> Rgba {
    faded(border(), 0.72)
}

pub fn row_hover() -> Rgba {
    faded(surface(), 0.65)
}

pub fn row_joined() -> Rgba {
    faded(surface(), 0.55)
}

pub fn danger_tint() -> Rgba {
    faded(danger(), 0.16)
}

pub fn danger_tint_hover() -> Rgba {
    faded(danger(), 0.26)
}

pub fn success_tint() -> Rgba {
    faded(success(), 0.16)
}

pub fn success_tint_hover() -> Rgba {
    faded(success(), 0.26)
}

pub fn scrim() -> Rgba {
    faded(rgb(now().shadow), 0.55)
}

pub fn focus_ring() -> Rgba {
    rgb(now().focus_ring)
}

pub fn avatar() -> Rgba {
    faded(primary(), 0.18)
}

pub fn avatar_text() -> Rgba {
    primary()
}

pub fn avatar_stack() -> Rgba {
    rgb(now().avatar_stack)
}

pub fn tile_tint() -> Rgba {
    rgb(now().tile_tint)
}

pub fn tile_avatar() -> Rgba {
    rgb(now().tile_avatar)
}

/// Under words over a video, the same in every theme.
pub fn plate() -> Rgba {
    rgba(0x000000bf)
}

pub fn video_button() -> Rgba {
    rgba(0x00000080)
}

/// Behind selected text.
pub fn selection() -> Rgba {
    faded(primary(), 0.30)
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
// The narrowest sidebar still holds the dock's five buttons side by side: five of 32 px with four
// gaps of 4 px (176) inside the dock's padding, border and margin (26).
pub const SIDEBAR_MIN_WIDTH: f32 = 204.0;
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

/// A shadow's colour.
fn shadow_of(share: f32) -> Hsla {
    faded(rgb(now().shadow), share).into()
}

/// Subtle single-layer elevation for active segmented pills and raised chips.
pub fn shadow_1() -> Vec<BoxShadow> {
    if !look().shadows {
        return Vec::new();
    }
    vec![BoxShadow {
        color: shadow_of(0.25),
        offset: point(px(0.0), px(1.0)),
        blur_radius: px(2.0),
        spread_radius: px(0.0),
        inset: false,
    }]
}

/// Medium two-layer elevation for docks, cards, and small popovers.
pub fn shadow_2() -> Vec<BoxShadow> {
    if !look().shadows {
        return Vec::new();
    }
    vec![
        BoxShadow {
            color: shadow_of(0.28),
            offset: point(px(0.0), px(2.0)),
            blur_radius: px(8.0),
            spread_radius: px(0.0),
            inset: false,
        },
        BoxShadow {
            color: shadow_of(0.20),
            offset: point(px(0.0), px(1.0)),
            blur_radius: px(2.0),
            spread_radius: px(0.0),
            inset: false,
        },
    ]
}

/// Floating elevation shadows shared by menus, popovers, tooltips, and dialogs.
pub fn floating_shadows() -> Vec<BoxShadow> {
    if !look().shadows {
        return Vec::new();
    }
    vec![
        BoxShadow {
            color: shadow_of(0.35),
            offset: point(px(0.0), px(15.0)),
            blur_radius: px(36.0),
            spread_radius: px(-5.0),
            inset: false,
        },
        BoxShadow {
            color: shadow_of(0.22),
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
    if !look().gradients {
        return canvas().into();
    }
    linear_gradient(
        180.0,
        linear_color_stop(rgb(now().surface_top), 0.0),
        linear_color_stop(rgb(now().surface_bottom), 1.0),
    )
}

/// Recessed footer gradient anchored on `well()` with a subtle highlight lip at the bottom.
pub fn gradient_footer() -> Background {
    if !look().gradients {
        return well().into();
    }
    linear_gradient(
        180.0,
        linear_color_stop(well(), 0.90),
        linear_color_stop(rgb(now().footer_lip), 1.0),
    )
}

/// Vertical sheen for primary action buttons from `primary_hover()` down to `primary()`.
pub fn gradient_primary() -> Background {
    if !look().gradients {
        return primary().into();
    }
    linear_gradient(
        180.0,
        linear_color_stop(primary_hover(), 0.0),
        linear_color_stop(primary(), 1.0),
    )
}

/// Brightened vertical sheen for hovered primary action buttons.
pub fn gradient_primary_hover() -> Background {
    if !look().gradients {
        return primary_hover().into();
    }
    linear_gradient(
        180.0,
        linear_color_stop(rgb(now().primary_lit), 0.0),
        linear_color_stop(primary_hover(), 1.0),
    )
}

/// Convenience helper returning `px(v)` for line heights relative to a text size.
pub fn line_height_for(text_px: f32, factor: f32) -> Pixels {
    px((text_px * factor).round())
}

#[cfg(test)]
mod tests;
