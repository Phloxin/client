//! Converts the active GPUI theme tokens into CSS custom properties sent to activity bundles.

use gpui::Rgba;
use pylon_activities_api::ThemeVars;
use pylon_activities_bundles::theme_vars;
use pylon_ui::theme::{self, Typeface};

/// Formats a GPUI `Rgba` colour as `#rrggbb` when opaque or `rgba(r, g, b, a)` when translucent.
pub(crate) fn format_rgba_css(color: Rgba) -> String {
    let channel = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    let r = channel(color.r);
    let g = channel(color.g);
    let b = channel(color.b);
    let a = color.a.clamp(0.0, 1.0);
    if (a * 255.0).round() as u8 == 255 {
        format!("#{r:02x}{g:02x}{b:02x}")
    } else {
        format!("rgba({r}, {g}, {b}, {a:.3})")
    }
}

/// Builds the full CSS variable map for activity bundles from the active thread-local GPUI look.
pub(crate) fn current_theme_vars() -> ThemeVars {
    let font = match theme::look().typeface {
        Typeface::Inter => "'Inter Variable', Inter, system-ui, sans-serif",
        Typeface::System => {
            "system-ui, -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, sans-serif"
        }
    };
    theme_vars(|name| match name {
        "--color-background" => format_rgba_css(theme::background()),
        "--color-background-soft" => format_rgba_css(theme::canvas()),
        "--color-background-mute" => format_rgba_css(theme::well()),
        "--color-surface" => format_rgba_css(theme::surface()),
        "--color-text" => format_rgba_css(theme::text()),
        "--color-text-secondary" => format_rgba_css(theme::text_2()),
        "--color-text-tertiary" => format_rgba_css(theme::text_3()),
        "--color-primary" => format_rgba_css(theme::primary()),
        "--color-primary-hover" => format_rgba_css(theme::primary_hover()),
        "--color-success" => format_rgba_css(theme::success()),
        "--color-danger" => format_rgba_css(theme::danger()),
        "--color-border" => format_rgba_css(theme::border()),
        "--color-border-light" => format_rgba_css(theme::border_light()),
        "--font-family-primary" => font.to_owned(),
        "--border-radius-sm" => format!("{}px", theme::RADIUS_SM as u32),
        "--border-radius-md" => format!("{}px", theme::RADIUS_LG as u32),
        _ => String::new(),
    })
}

#[cfg(test)]
mod tests {
    use gpui::rgb;
    use pylon_activities_bundles::THEME_VARS;
    use pylon_ui::theme::{Look, Theme};

    use super::*;

    #[test]
    fn rgba_formats_opaque_as_hex_and_translucent_as_rgba() {
        assert_eq!(format_rgba_css(rgb(0x0f1317)), "#0f1317");
        assert_eq!(format_rgba_css(rgb(0xffffff)), "#ffffff");
        let half = Rgba {
            r: 1.0,
            g: 0.0,
            b: 0.5,
            a: 0.5,
        };
        assert_eq!(format_rgba_css(half), "rgba(255, 0, 128, 0.500)");
    }

    #[test]
    fn every_theme_and_typeface_populates_all_sixteen_css_variables() {
        let saved = theme::look();
        for kind in Theme::ALL {
            for typeface in [Typeface::Inter, Typeface::System] {
                theme::set_look(Look {
                    theme: kind,
                    typeface,
                    ..Look::DEFAULT
                });
                let vars = current_theme_vars();
                assert_eq!(vars.0.len(), THEME_VARS.len(), "{kind:?} {typeface:?}");
                for name in THEME_VARS {
                    let value = vars.0.get(name).expect("missing variable");
                    assert!(!value.is_empty(), "empty {name} for {kind:?} {typeface:?}");
                }
                let font = vars.0.get("--font-family-primary").unwrap();
                if typeface == Typeface::Inter {
                    assert!(font.contains("Inter"));
                } else {
                    assert!(!font.contains("Inter"));
                }
            }
        }
        theme::set_look(saved);
    }
}
