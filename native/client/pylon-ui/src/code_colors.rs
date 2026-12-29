//! Syntax colours for code in messages, the file viewer, and anywhere else code is drawn.
//! Dark themes keep GitHub's dark palette; light themes use a high-contrast GitHub-light-inspired
//! palette tuned against Daylight's sunken well ground.

use gpui::{Hsla, rgb};
use pylon_highlight::Class;

use crate::theme;

const DARK_PLAIN: u32 = 0xc9d1d9;
const LIGHT_PLAIN: u32 = 0x1f2328;

/// Code that no class colours.
pub(crate) fn plain() -> Hsla {
    let hex = if theme::is_light() {
        LIGHT_PLAIN
    } else {
        DARK_PLAIN
    };
    rgb(hex).into()
}

pub(crate) fn of_class(class: Class) -> Hsla {
    let hex = if theme::is_light() {
        light_hex(class)
    } else {
        dark_hex(class)
    };
    rgb(hex).into()
}

fn dark_hex(class: Class) -> u32 {
    match class {
        Class::Keyword | Class::Type => 0xff7b72,
        Class::Title => 0xd2a8ff,
        Class::Literal
        | Class::Number
        | Class::Meta
        | Class::Variable
        | Class::Attribute
        | Class::Operator
        | Class::SelectorClass
        | Class::SelectorId
        | Class::SelectorAttr => 0x79c0ff,
        Class::String | Class::Regexp => 0xa5d6ff,
        Class::Builtin | Class::Symbol => 0xffa657,
        Class::Comment | Class::Code => 0x8b949e,
        Class::Name | Class::Quote | Class::SelectorTag | Class::SelectorPseudo => 0x7ee787,
        Class::Section => 0x1f6feb,
        Class::Bullet => 0xf2cc60,
        Class::Strong | Class::Emphasis => DARK_PLAIN,
    }
}

fn light_hex(class: Class) -> u32 {
    match class {
        Class::Keyword | Class::Type => 0xb62324,
        Class::Title => 0x6639ba,
        Class::Literal
        | Class::Number
        | Class::Meta
        | Class::Variable
        | Class::Attribute
        | Class::Operator
        | Class::SelectorClass
        | Class::SelectorId
        | Class::SelectorAttr => 0x0550ae,
        Class::String | Class::Regexp => 0x0a3069,
        Class::Builtin | Class::Symbol => 0x953800,
        Class::Comment | Class::Code => 0x57606a,
        Class::Name | Class::Quote | Class::SelectorTag | Class::SelectorPseudo => 0x116329,
        Class::Section => 0x0550ae,
        Class::Bullet => 0x7d4e00,
        Class::Strong | Class::Emphasis => LIGHT_PLAIN,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{Look, Theme};
    use gpui::Rgba;

    struct RestoreLook(Look);

    impl Drop for RestoreLook {
        fn drop(&mut self) {
            theme::set_look(self.0);
        }
    }

    fn with_theme(selected: Theme) -> RestoreLook {
        let prev = RestoreLook(theme::look());
        theme::set_look(Look {
            theme: selected,
            ..Look::DEFAULT
        });
        prev
    }

    fn relative_luminance(c: Rgba) -> f32 {
        let ch = |v: f32| {
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * ch(c.r) + 0.7152 * ch(c.g) + 0.0722 * ch(c.b)
    }

    fn contrast_ratio(fg: Hsla, bg: Rgba) -> f32 {
        let l1 = relative_luminance(fg.into());
        let l2 = relative_luminance(bg);
        let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
        (hi + 0.05) / (lo + 0.05)
    }

    const ALL_CLASSES: [Class; 25] = [
        Class::Keyword,
        Class::Type,
        Class::Title,
        Class::Literal,
        Class::Number,
        Class::Meta,
        Class::Variable,
        Class::Attribute,
        Class::Operator,
        Class::SelectorClass,
        Class::SelectorId,
        Class::SelectorAttr,
        Class::String,
        Class::Regexp,
        Class::Builtin,
        Class::Symbol,
        Class::Comment,
        Class::Code,
        Class::Name,
        Class::Quote,
        Class::SelectorTag,
        Class::SelectorPseudo,
        Class::Section,
        Class::Bullet,
        Class::Strong,
    ];

    #[test]
    fn daylight_code_colors_meet_wcag_aa_on_well_and_canvas() {
        let _restore = with_theme(Theme::Daylight);
        assert!(theme::is_light());

        let well = theme::well();
        let canvas = theme::canvas();

        let plain_well = contrast_ratio(plain(), well);
        let plain_canvas = contrast_ratio(plain(), canvas);
        assert!(plain_well >= 4.5, "plain on well: {plain_well:.2}:1");
        assert!(plain_canvas >= 4.5, "plain on canvas: {plain_canvas:.2}:1");

        for class in ALL_CLASSES.into_iter().chain([Class::Emphasis]) {
            let fg = of_class(class);
            let on_well = contrast_ratio(fg, well);
            let on_canvas = contrast_ratio(fg, canvas);
            assert!(on_well >= 4.5, "{class:?} on Daylight well: {on_well:.2}:1");
            assert!(
                on_canvas >= 4.5,
                "{class:?} on Daylight canvas: {on_canvas:.2}:1"
            );
        }
    }

    #[test]
    fn dark_themes_keep_original_dark_syntax_palette() {
        for selected in Theme::ALL.into_iter().filter(|t| *t != Theme::Daylight) {
            let _restore = with_theme(selected);
            assert!(!theme::is_light(), "{selected:?} should be dark");
            assert_eq!(plain(), Hsla::from(rgb(DARK_PLAIN)), "{selected:?} plain");
            for class in ALL_CLASSES.into_iter().chain([Class::Emphasis]) {
                assert_eq!(
                    of_class(class),
                    Hsla::from(rgb(dark_hex(class))),
                    "{selected:?} {class:?}"
                );
            }
        }
    }
}
