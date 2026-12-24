//! The ten themes: the colours each is written down in, and those that follow from them.

use gpui::{Rgba, rgb};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Theme {
    #[default]
    Studio,
    Daylight,
    Midnight,
    Aurora,
    Mocha,
    Terra,
    Frappe,
    Dracula,
    RosePine,
    Gruvbox,
}

impl Theme {
    /// In the order they are offered in.
    pub const ALL: [Self; 10] = [
        Self::Studio,
        Self::Daylight,
        Self::Midnight,
        Self::Aurora,
        Self::Mocha,
        Self::Terra,
        Self::Frappe,
        Self::Dracula,
        Self::RosePine,
        Self::Gruvbox,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Studio => "Studio",
            Self::Daylight => "Daylight",
            Self::Midnight => "Midnight",
            Self::Aurora => "Aurora",
            Self::Mocha => "Mocha",
            Self::Terra => "Terra",
            Self::Frappe => "Frappé",
            Self::Dracula => "Dracula",
            Self::RosePine => "Rosé Pine",
            Self::Gruvbox => "Gruvbox",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Studio => "Ink-blue console with an amber signal",
            Self::Daylight => "Cool paper light with deep amber",
            Self::Midnight => "OLED black with electric violet",
            Self::Aurora => "Arctic slate with glacial teal",
            Self::Mocha => "Warm cozy dark with soft mauve",
            Self::Terra => "Earthy analog warmth with burnt orange",
            Self::Frappe => "Catppuccin Frappé — muted dusk with mauve",
            Self::Dracula => "Classic Dracula dark with vivid purple",
            Self::RosePine => "Soho vibes — muted rose and iris",
            Self::Gruvbox => "Retro warm dark with golden yellow",
        }
    }

    /// Its window's ground, canvas and accent, for a small picture of it.
    pub fn swatch(self) -> [Rgba; 3] {
        let palette = self.palette();
        [palette.background, palette.canvas, palette.primary].map(rgb)
    }

    pub(super) const fn palette(self) -> &'static Palette {
        &PALETTES[self as usize]
    }
}

static PALETTES: [Palette; 10] = [
    Palette::of(&STUDIO),
    Palette::of(&DAYLIGHT),
    Palette::of(&MIDNIGHT),
    Palette::of(&AURORA),
    Palette::of(&MOCHA),
    Palette::of(&TERRA),
    Palette::of(&FRAPPE),
    Palette::of(&DRACULA),
    Palette::of(&ROSE_PINE),
    Palette::of(&GRUVBOX),
];

/// What a theme is written down in. Every colour is `0xrrggbb`.
struct Colours {
    background: u32,
    canvas: u32,
    well: u32,
    surface: u32,
    text: u32,
    text_2: u32,
    text_3: u32,
    /// How much of the text's colour muted text has.
    muted: f32,
    primary: u32,
    primary_hover: u32,
    on_primary: u32,
    success: u32,
    success_hover: u32,
    danger: u32,
    warning: u32,
    mention: u32,
    reaction: u32,
    border: u32,
    border_light: u32,
    shadow: u32,
}

/// Everything a theme draws with: `0xrrggbb`, and `0xrrggbbaa` where the comment says so.
#[derive(Debug, PartialEq)]
pub(super) struct Palette {
    pub background: u32,
    pub canvas: u32,
    pub well: u32,
    pub surface: u32,
    pub text: u32,
    pub text_2: u32,
    pub text_3: u32,
    /// With alpha.
    pub text_muted: u32,
    pub primary: u32,
    pub primary_hover: u32,
    pub on_primary: u32,
    pub success: u32,
    pub success_hover: u32,
    pub danger: u32,
    pub warning: u32,
    pub mention: u32,
    pub reaction: u32,
    pub border: u32,
    pub border_light: u32,
    pub shadow: u32,

    pub focus_ring: u32,
    pub avatar_stack: u32,
    pub tile_tint: u32,
    pub tile_avatar: u32,
    /// The top and the bottom of a raised surface.
    pub surface_top: u32,
    pub surface_bottom: u32,
    /// The lip at the bottom of a footer.
    pub footer_lip: u32,
    /// The top of a primary button under the pointer.
    pub primary_lit: u32,
}

impl Palette {
    const fn of(from: &Colours) -> Self {
        Self {
            background: from.background,
            canvas: from.canvas,
            well: from.well,
            surface: from.surface,
            text: from.text,
            text_2: from.text_2,
            text_3: from.text_3,
            text_muted: with_alpha(from.text, from.muted),
            primary: from.primary,
            primary_hover: from.primary_hover,
            on_primary: from.on_primary,
            success: from.success,
            success_hover: from.success_hover,
            danger: from.danger,
            warning: from.warning,
            mention: from.mention,
            reaction: from.reaction,
            border: from.border,
            border_light: from.border_light,
            shadow: from.shadow,

            focus_ring: mixed(from.primary, 0.75, from.text),
            avatar_stack: mixed(from.primary, 0.18, from.background),
            tile_tint: mixed(from.primary, 0.22, from.well),
            tile_avatar: mixed(from.primary, 0.30, 0x000000),
            surface_top: mixed(from.canvas, 0.88, from.surface),
            surface_bottom: mixed(from.canvas, 0.92, from.background),
            footer_lip: mixed(from.well, 0.90, from.surface),
            primary_lit: mixed(from.primary_hover, 0.88, 0xffffff),
        }
    }
}

const fn byte(value: f32) -> u32 {
    (value + 0.5) as u32
}

/// `share` of one colour and the rest of the other, as CSS's `color-mix(in srgb)` does it.
const fn mixed(color: u32, share: f32, with: u32) -> u32 {
    let mut out = 0;
    let mut shift = 0;
    while shift < 24 {
        let (a, b) = ((color >> shift) & 0xff, (with >> shift) & 0xff);
        out |= byte(a as f32 * share + b as f32 * (1.0 - share)) << shift;
        shift += 8;
    }
    out
}

/// `0xrrggbbaa` of a colour that lets the rest of what is under it through.
pub(super) const fn with_alpha(color: u32, share: f32) -> u32 {
    (color << 8) | byte(share * 255.0)
}

const STUDIO: Colours = Colours {
    background: 0x0f1317,
    canvas: 0x171d23,
    well: 0x0a0d10,
    surface: 0x242c35,
    text: 0xe9edf1,
    text_2: 0xa6b1bc,
    text_3: 0x78848f,
    muted: 0.42,
    primary: 0xf0a63c,
    primary_hover: 0xffbd62,
    on_primary: 0x1d1304,
    success: 0x5cc172,
    success_hover: 0x74d489,
    danger: 0xe5545a,
    warning: 0xe0803a,
    mention: 0x79aee6,
    reaction: 0x57b9a3,
    border: 0x262e37,
    border_light: 0x37414d,
    shadow: 0x04060a,
};

const DAYLIGHT: Colours = Colours {
    background: 0xe7eaee,
    canvas: 0xfbfcfd,
    well: 0xdde2e8,
    surface: 0xeef1f4,
    text: 0x1a232c,
    text_2: 0x46525e,
    text_3: 0x6a7684,
    muted: 0.45,
    primary: 0xb26e0e,
    primary_hover: 0x96590a,
    on_primary: 0xfffaf2,
    success: 0x2e8f4b,
    success_hover: 0x257a3f,
    danger: 0xcf3138,
    warning: 0xb45d18,
    mention: 0x2563a8,
    reaction: 0x0e8074,
    border: 0xcfd6dd,
    border_light: 0xb8c1ca,
    shadow: 0x2a3440,
};

const MIDNIGHT: Colours = Colours {
    background: 0x060609,
    canvas: 0x0e0f16,
    well: 0x030304,
    surface: 0x1c1e2b,
    text: 0xe3e5f2,
    text_2: 0x9fa3bd,
    text_3: 0x737791,
    muted: 0.4,
    primary: 0xa78bfa,
    primary_hover: 0xc1adff,
    on_primary: 0x140d29,
    success: 0x4ade80,
    success_hover: 0x6ded9e,
    danger: 0xf4565e,
    warning: 0xe8a33c,
    mention: 0x60a5fa,
    reaction: 0xf472b6,
    border: 0x1b1d29,
    border_light: 0x2d3040,
    shadow: 0x000000,
};

const AURORA: Colours = Colours {
    background: 0x20252e,
    canvas: 0x2a303c,
    well: 0x181c23,
    surface: 0x3a4250,
    text: 0xe9eef5,
    text_2: 0xaeb9c7,
    text_3: 0x8493a4,
    muted: 0.42,
    primary: 0x7dd3e0,
    primary_hover: 0x9fe4ee,
    on_primary: 0x0c1e22,
    success: 0xa3be8c,
    success_hover: 0xb8d0a3,
    danger: 0xd9646e,
    warning: 0xebcb8b,
    mention: 0x81a1c1,
    reaction: 0xb48ead,
    border: 0x333b47,
    border_light: 0x46505f,
    shadow: 0x080b10,
};

const MOCHA: Colours = Colours {
    background: 0x16161f,
    canvas: 0x1e1e2e,
    well: 0x101018,
    surface: 0x313244,
    text: 0xcdd6f4,
    text_2: 0xa6adc8,
    text_3: 0x7f849c,
    muted: 0.42,
    primary: 0xcba6f7,
    primary_hover: 0xdcc2fb,
    on_primary: 0x1e1030,
    success: 0xa6e3a1,
    success_hover: 0xbdedb9,
    danger: 0xf38ba8,
    warning: 0xfab387,
    mention: 0x89b4fa,
    reaction: 0x94e2d5,
    border: 0x292a3c,
    border_light: 0x3b3d54,
    shadow: 0x06060c,
};

const TERRA: Colours = Colours {
    background: 0x1c1916,
    canvas: 0x262220,
    well: 0x141210,
    surface: 0x383029,
    text: 0xecdfc9,
    text_2: 0xc0b198,
    text_3: 0x998b74,
    muted: 0.4,
    primary: 0xe8833a,
    primary_hover: 0xf89c58,
    on_primary: 0x241203,
    success: 0xa9b665,
    success_hover: 0xbfca80,
    danger: 0xea6962,
    warning: 0xd8a657,
    mention: 0xd3869b,
    reaction: 0x7daea3,
    border: 0x322c26,
    border_light: 0x463e35,
    shadow: 0x080603,
};

const FRAPPE: Colours = Colours {
    background: 0x292c3c,
    canvas: 0x303446,
    well: 0x232634,
    surface: 0x414559,
    text: 0xc6d0f5,
    text_2: 0xa5adce,
    text_3: 0x838ba7,
    muted: 0.42,
    primary: 0xca9ee6,
    primary_hover: 0xd7b4ee,
    on_primary: 0x1c1526,
    success: 0xa6d189,
    success_hover: 0xbade9f,
    danger: 0xe78284,
    warning: 0xef9f76,
    mention: 0x8caaee,
    reaction: 0x81c8be,
    border: 0x2b2e3e,
    border_light: 0x414559,
    shadow: 0x0a0b12,
};

const DRACULA: Colours = Colours {
    background: 0x21222c,
    canvas: 0x282a36,
    well: 0x191a21,
    surface: 0x44475a,
    text: 0xf8f8f2,
    text_2: 0xc8cae0,
    text_3: 0x6272a4,
    muted: 0.4,
    primary: 0xbd93f9,
    primary_hover: 0xcbabfb,
    on_primary: 0x1a1129,
    success: 0x50fa7b,
    success_hover: 0x6ffb92,
    danger: 0xff5555,
    warning: 0xffb86c,
    mention: 0xff79c6,
    reaction: 0x8be9fd,
    border: 0x2b2d3a,
    border_light: 0x44475a,
    shadow: 0x06060a,
};

const ROSE_PINE: Colours = Colours {
    background: 0x191724,
    canvas: 0x1f1d2e,
    well: 0x15131f,
    surface: 0x26233a,
    text: 0xe0def4,
    text_2: 0x908caa,
    text_3: 0x6e6a86,
    muted: 0.42,
    primary: 0xc4a7e7,
    primary_hover: 0xd3bcef,
    on_primary: 0x1a1226,
    success: 0x9ccfd8,
    success_hover: 0xb3dce3,
    danger: 0xeb6f92,
    warning: 0xf6c177,
    mention: 0xebbcba,
    reaction: 0x3e8fb0,
    border: 0x211f30,
    border_light: 0x33304a,
    shadow: 0x06050c,
};

const GRUVBOX: Colours = Colours {
    background: 0x201b1a,
    canvas: 0x2b2423,
    well: 0x191414,
    surface: 0x423432,
    text: 0xebdbb2,
    text_2: 0xd5c4a1,
    text_3: 0xa89984,
    muted: 0.42,
    primary: 0xfabd2f,
    primary_hover: 0xffd152,
    on_primary: 0x241c02,
    success: 0xb8bb26,
    success_hover: 0xcdd23a,
    danger: 0xfb4934,
    warning: 0xfe8019,
    mention: 0xfb4934,
    reaction: 0x8ec07c,
    border: 0x2d2321,
    border_light: 0x423432,
    shadow: 0x060302,
};

#[cfg(test)]
mod tests {
    use super::*;

    /// The themes as the Electron client had them, in its order: name, description, and as
    /// `0xrrggbbaa` the colours in the order of [`colours`]. Written out apart from the palettes, so
    /// that a wrong digit in one of the two shows.
    #[rustfmt::skip]
    const REFERENCE: [(Theme, &str, &str, [u32; 20]); 10] = [
        (
            Theme::Studio,
            "Studio",
            "Ink-blue console with an amber signal",
            [0x0f1317ff, 0x171d23ff, 0x0a0d10ff, 0x242c35ff, 0xe9edf1ff, 0xa6b1bcff, 0x78848fff, 0xe9edf16b, 0xf0a63cff, 0xffbd62ff, 0x1d1304ff, 0x5cc172ff, 0x74d489ff, 0xe5545aff, 0xe0803aff, 0x79aee6ff, 0x57b9a3ff, 0x262e37ff, 0x37414dff, 0x04060aff],
        ),
        (
            Theme::Daylight,
            "Daylight",
            "Cool paper light with deep amber",
            [0xe7eaeeff, 0xfbfcfdff, 0xdde2e8ff, 0xeef1f4ff, 0x1a232cff, 0x46525eff, 0x6a7684ff, 0x1a232c73, 0xb26e0eff, 0x96590aff, 0xfffaf2ff, 0x2e8f4bff, 0x257a3fff, 0xcf3138ff, 0xb45d18ff, 0x2563a8ff, 0x0e8074ff, 0xcfd6ddff, 0xb8c1caff, 0x2a3440ff],
        ),
        (
            Theme::Midnight,
            "Midnight",
            "OLED black with electric violet",
            [0x060609ff, 0x0e0f16ff, 0x030304ff, 0x1c1e2bff, 0xe3e5f2ff, 0x9fa3bdff, 0x737791ff, 0xe3e5f266, 0xa78bfaff, 0xc1adffff, 0x140d29ff, 0x4ade80ff, 0x6ded9eff, 0xf4565eff, 0xe8a33cff, 0x60a5faff, 0xf472b6ff, 0x1b1d29ff, 0x2d3040ff, 0x000000ff],
        ),
        (
            Theme::Aurora,
            "Aurora",
            "Arctic slate with glacial teal",
            [0x20252eff, 0x2a303cff, 0x181c23ff, 0x3a4250ff, 0xe9eef5ff, 0xaeb9c7ff, 0x8493a4ff, 0xe9eef56b, 0x7dd3e0ff, 0x9fe4eeff, 0x0c1e22ff, 0xa3be8cff, 0xb8d0a3ff, 0xd9646eff, 0xebcb8bff, 0x81a1c1ff, 0xb48eadff, 0x333b47ff, 0x46505fff, 0x080b10ff],
        ),
        (
            Theme::Mocha,
            "Mocha",
            "Warm cozy dark with soft mauve",
            [0x16161fff, 0x1e1e2eff, 0x101018ff, 0x313244ff, 0xcdd6f4ff, 0xa6adc8ff, 0x7f849cff, 0xcdd6f46b, 0xcba6f7ff, 0xdcc2fbff, 0x1e1030ff, 0xa6e3a1ff, 0xbdedb9ff, 0xf38ba8ff, 0xfab387ff, 0x89b4faff, 0x94e2d5ff, 0x292a3cff, 0x3b3d54ff, 0x06060cff],
        ),
        (
            Theme::Terra,
            "Terra",
            "Earthy analog warmth with burnt orange",
            [0x1c1916ff, 0x262220ff, 0x141210ff, 0x383029ff, 0xecdfc9ff, 0xc0b198ff, 0x998b74ff, 0xecdfc966, 0xe8833aff, 0xf89c58ff, 0x241203ff, 0xa9b665ff, 0xbfca80ff, 0xea6962ff, 0xd8a657ff, 0xd3869bff, 0x7daea3ff, 0x322c26ff, 0x463e35ff, 0x080603ff],
        ),
        (
            Theme::Frappe,
            "Frappé",
            "Catppuccin Frappé — muted dusk with mauve",
            [0x292c3cff, 0x303446ff, 0x232634ff, 0x414559ff, 0xc6d0f5ff, 0xa5adceff, 0x838ba7ff, 0xc6d0f56b, 0xca9ee6ff, 0xd7b4eeff, 0x1c1526ff, 0xa6d189ff, 0xbade9fff, 0xe78284ff, 0xef9f76ff, 0x8caaeeff, 0x81c8beff, 0x2b2e3eff, 0x414559ff, 0x0a0b12ff],
        ),
        (
            Theme::Dracula,
            "Dracula",
            "Classic Dracula dark with vivid purple",
            [0x21222cff, 0x282a36ff, 0x191a21ff, 0x44475aff, 0xf8f8f2ff, 0xc8cae0ff, 0x6272a4ff, 0xf8f8f266, 0xbd93f9ff, 0xcbabfbff, 0x1a1129ff, 0x50fa7bff, 0x6ffb92ff, 0xff5555ff, 0xffb86cff, 0xff79c6ff, 0x8be9fdff, 0x2b2d3aff, 0x44475aff, 0x06060aff],
        ),
        (
            Theme::RosePine,
            "Rosé Pine",
            "Soho vibes — muted rose and iris",
            [0x191724ff, 0x1f1d2eff, 0x15131fff, 0x26233aff, 0xe0def4ff, 0x908caaff, 0x6e6a86ff, 0xe0def46b, 0xc4a7e7ff, 0xd3bcefff, 0x1a1226ff, 0x9ccfd8ff, 0xb3dce3ff, 0xeb6f92ff, 0xf6c177ff, 0xebbcbaff, 0x3e8fb0ff, 0x211f30ff, 0x33304aff, 0x06050cff],
        ),
        (
            Theme::Gruvbox,
            "Gruvbox",
            "Retro warm dark with golden yellow",
            [0x201b1aff, 0x2b2423ff, 0x191414ff, 0x423432ff, 0xebdbb2ff, 0xd5c4a1ff, 0xa89984ff, 0xebdbb26b, 0xfabd2fff, 0xffd152ff, 0x241c02ff, 0xb8bb26ff, 0xcdd23aff, 0xfb4934ff, 0xfe8019ff, 0xfb4934ff, 0x8ec07cff, 0x2d2321ff, 0x423432ff, 0x060302ff],
        ),
    ];

    fn colours(theme: Theme) -> [(&'static str, u32); 20] {
        let p = theme.palette();
        let solid = |color: u32| (color << 8) | 0xff;
        [
            ("background", solid(p.background)),
            ("canvas", solid(p.canvas)),
            ("well", solid(p.well)),
            ("surface", solid(p.surface)),
            ("text", solid(p.text)),
            ("text_2", solid(p.text_2)),
            ("text_3", solid(p.text_3)),
            ("text_muted", p.text_muted),
            ("primary", solid(p.primary)),
            ("primary_hover", solid(p.primary_hover)),
            ("on_primary", solid(p.on_primary)),
            ("success", solid(p.success)),
            ("success_hover", solid(p.success_hover)),
            ("danger", solid(p.danger)),
            ("warning", solid(p.warning)),
            ("mention", solid(p.mention)),
            ("reaction", solid(p.reaction)),
            ("border", solid(p.border)),
            ("border_light", solid(p.border_light)),
            ("shadow", solid(p.shadow)),
        ]
    }

    #[test]
    fn every_colour_of_every_theme_is_the_one_of_the_electron_client() {
        for (theme, _, _, reference) in REFERENCE {
            for ((name, ours), expected) in colours(theme).into_iter().zip(reference) {
                assert_eq!(ours, expected, "{name} of {theme:?}: {ours:#010x}");
            }
        }
    }

    #[test]
    fn the_names_descriptions_and_order_are_those_of_the_electron_client() {
        assert_eq!(REFERENCE.map(|(theme, ..)| theme), Theme::ALL);
        for (theme, name, description, _) in REFERENCE {
            assert_eq!((theme.name(), theme.description()), (name, description));
        }
    }
}
