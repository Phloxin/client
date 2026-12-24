use std::borrow::Cow;

use gpui::{App, Font, FontFallbacks, Global, Result, SharedString, font};

use crate::theme::{self, Typeface};

/// Embedded Inter Variable TrueType font (SIL Open Font License 1.1).
pub const INTER_VARIABLE_TTF: &[u8] = include_bytes!("../assets/fonts/InterVariable.ttf");

/// The same typeface's italics, a file of their own: GPUI does not slant upright letters, so
/// without it italic text would look like any other.
pub const INTER_VARIABLE_ITALIC_TTF: &[u8] =
    include_bytes!("../assets/fonts/InterVariable-Italic.ttf");

/// A font with no glyph but an `m`, which GPUI asks of a font it is to use. See [`emoji_font`].
pub const EMOJI_TTF: &[u8] = include_bytes!("../assets/fonts/PylonEmoji.ttf");
const EMOJI_FAMILY: &str = "Pylon Emoji";

/// The systems' colour emoji fonts; one that is not installed is skipped.
const COLOUR_EMOJI_FAMILIES: [&str; 2] = ["Noto Color Emoji", "Segoe UI Emoji"];

/// Font family name reported by `InterVariable.ttf` when loaded into GPUI's text system.
pub const FONT_FAMILY: &str = "Inter Variable";

fn colour_emoji() -> Option<FontFallbacks> {
    Some(FontFallbacks::from_fonts(
        COLOUR_EMOJI_FAMILIES.map(String::from).to_vec(),
    ))
}

/// GPUI's name for the font the system draws its own interface in.
const SYSTEM_FAMILY: &str = ".SystemUIFont";

/// The interface's font, for the root of a window: Inter or the system's, as the look says, then the
/// system's colour emoji font.
///
/// Naming the family alone leaves emoji to whatever font the system lists first that has them,
/// which on Linux is often a black and white one.
pub fn ui_font() -> Font {
    Font {
        fallbacks: colour_emoji(),
        ..font(match theme::look().typeface {
            Typeface::Inter => FONT_FAMILY,
            Typeface::System => SYSTEM_FAMILY,
        })
    }
}

/// The font for text that is nothing but emoji: the picker, a reaction, a message of emoji alone.
///
/// Inter has plain glyphs of its own for some emoji (the heart, the warning sign, a keycap's
/// digit), and a font's own glyphs come before its fallbacks'. This one has none of them, so all
/// emoji are drawn in colour. Its lines are as high as Inter's.
pub fn emoji_font() -> Font {
    Font {
        fallbacks: colour_emoji(),
        ..font(EMOJI_FAMILY)
    }
}

/// The families code may be drawn in, the first installed one wins: those the Electron client names, then
/// what other systems have.
const CODE_FAMILIES: [&str; 10] = [
    "Cascadia Code",
    "JetBrains Mono",
    "Consolas",
    "DejaVu Sans Mono",
    "Liberation Mono",
    "Noto Sans Mono",
    "Adwaita Mono",
    "Ubuntu Mono",
    "JetBrainsMono Nerd Font",
    "Courier New",
];

/// The family code is drawn in on this system. Kept, as listing the system's fonts is slow.
struct CodeFamily(SharedString);

impl Global for CodeFamily {}

fn code_family(installed: &[String]) -> &'static str {
    CODE_FAMILIES
        .into_iter()
        .find(|family| installed.iter().any(|name| name == family))
        .unwrap_or(FONT_FAMILY)
}

/// The font for code, in a message and in the editor: the first installed one of a list of monospace
/// families, or Inter when the system has none of them.
///
/// It asks `cx` what is installed because GPUI does not try a font's fallbacks when its own family is
/// missing: it goes to a list of its own, which has no monospace family.
pub fn code_font(cx: &App) -> Font {
    let family = match cx.try_global::<CodeFamily>() {
        Some(CodeFamily(family)) => family.clone(),
        None => code_family(&cx.text_system().all_font_names()).into(),
    };
    let fallbacks = [FONT_FAMILY].into_iter().chain(COLOUR_EMOJI_FAMILIES);
    Font {
        fallbacks: Some(FontFallbacks::from_fonts(
            fallbacks.map(String::from).collect(),
        )),
        ..font(family)
    }
}

/// Registers the embedded typefaces with GPUI's text system.
pub fn register_fonts(cx: &mut App) -> Result<()> {
    cx.text_system().add_fonts(vec![
        Cow::Borrowed(INTER_VARIABLE_TTF),
        Cow::Borrowed(INTER_VARIABLE_ITALIC_TTF),
        Cow::Borrowed(EMOJI_TTF),
    ])?;
    let family = code_family(&cx.text_system().all_font_names());
    cx.set_global(CodeFamily(family.into()));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_inter_font_is_non_empty_truetype() {
        for font in [INTER_VARIABLE_TTF, INTER_VARIABLE_ITALIC_TTF] {
            assert!(font.len() > 100_000);
            // TrueType SFNT header starts with 0x00010000.
            assert_eq!(&font[..4], &[0x00, 0x01, 0x00, 0x00]);
        }
    }

    #[gpui::test]
    fn register_fonts_succeeds_in_gpui(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            register_fonts(cx).expect("embedded InterVariable.ttf registers cleanly");
        });
    }

    #[test]
    fn code_is_drawn_in_the_first_family_of_the_list_that_is_installed() {
        let installed = |names: &[&str]| {
            names
                .iter()
                .map(|name| name.to_string())
                .collect::<Vec<_>>()
        };
        for (names, expected) in [
            (vec!["Arial", "Consolas", "Courier New"], "Consolas"),
            (
                vec!["Consolas", "JetBrains Mono", "Cascadia Code"],
                "Cascadia Code",
            ),
            (vec!["DejaVu Sans", "DejaVu Sans Mono"], "DejaVu Sans Mono"),
            (vec!["Arial"], FONT_FAMILY),
            (vec![], FONT_FAMILY),
        ] {
            assert_eq!(code_family(&installed(&names)), expected);
        }
    }

    #[gpui::test]
    fn the_code_font_is_the_same_before_and_after_the_fonts_are_registered(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            let before = code_font(cx);
            register_fonts(cx).expect("the embedded fonts register");
            assert_eq!(code_font(cx), before);
        });
    }
}
