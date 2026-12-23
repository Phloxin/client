use std::borrow::Cow;

use gpui::{App, Result};

/// Embedded Inter Variable TrueType font (SIL Open Font License 1.1).
pub const INTER_VARIABLE_TTF: &[u8] = include_bytes!("../assets/fonts/InterVariable.ttf");

/// Font family name reported by `InterVariable.ttf` when loaded into GPUI's text system.
pub const FONT_FAMILY: &str = "Inter Variable";

/// Registers the embedded Inter Variable typeface with GPUI's text system.
pub fn register_fonts(cx: &mut App) -> Result<()> {
    cx.text_system()
        .add_fonts(vec![Cow::Borrowed(INTER_VARIABLE_TTF)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_inter_font_is_non_empty_truetype() {
        assert!(INTER_VARIABLE_TTF.len() > 100_000);
        // TrueType SFNT header starts with 0x00010000.
        assert_eq!(&INTER_VARIABLE_TTF[..4], &[0x00, 0x01, 0x00, 0x00]);
    }

    #[gpui::test]
    fn register_fonts_succeeds_in_gpui(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            register_fonts(cx).expect("embedded InterVariable.ttf registers cleanly");
        });
    }
}
