//! The settings of the window's looks, of the player and of the figures on a picture, as the file
//! holds them.

use pylon_call_api::{AppearanceSettings, NativeSettings, PlayerSettings, ThemeId, UiFont};
use serde_json::{Value, json};

fn read(text: Value) -> NativeSettings {
    serde_json::from_value(text).unwrap()
}

#[test]
fn a_new_file_looks_and_plays_as_the_window_always_did() {
    let settings = read(json!({}));
    let looks = AppearanceSettings {
        theme: ThemeId::Studio,
        transparent: false,
        opacity: 85,
        gradients: true,
        shadows: true,
        group_tags: true,
        group_icons: true,
        font: UiFont::Inter,
    };
    assert_eq!(settings.appearance, looks);
    assert_eq!(
        settings.player,
        PlayerSettings {
            volume: 100,
            muted: false
        }
    );
    assert!(!settings.video.debug_info);
    assert_eq!(settings, NativeSettings::default());
}

#[test]
fn every_section_reads_back_as_written_and_themes_have_their_own_names() {
    let text = json!({
        "appearance": {
            "theme": "rose_pine", "transparent": true, "opacity": 40, "gradients": false,
            "shadows": false, "group_tags": false, "group_icons": false, "font": "system"
        },
        "player": { "volume": 20, "muted": true },
        "video": { "debug_info": true }
    });
    let settings = read(text.clone());
    assert_eq!(settings.appearance.theme, ThemeId::RosePine);
    assert_eq!(settings.appearance.font, UiFont::System);
    assert!(settings.video.debug_info);
    let written = serde_json::to_value(&settings).unwrap();
    assert_eq!(written["appearance"], text["appearance"]);
    assert_eq!(written["player"], text["player"]);
    assert_eq!(written["video"]["debug_info"], true);
    assert_eq!(read(written), settings);
}

#[test]
fn a_theme_or_font_nobody_here_has_reads_as_the_first_and_costs_nothing_else() {
    let settings = read(json!({
        "appearance": { "theme": "of_a_later_version", "font": "comic", "opacity": 50 }
    }));
    assert_eq!(settings.appearance.theme, ThemeId::Studio);
    assert_eq!(settings.appearance.font, UiFont::Inter);
    assert_eq!(settings.appearance.opacity, 50);
}

#[test]
fn an_opacity_or_a_volume_out_of_range_is_brought_into_it() {
    let mut settings = read(json!({
        "appearance": { "opacity": 3 }, "player": { "volume": 250 }
    }));
    settings.clamp();
    assert_eq!(
        (settings.appearance.opacity, settings.player.volume),
        (10, 100)
    );
    settings.appearance.opacity = 200;
    settings.clamp();
    assert_eq!(settings.appearance.opacity, 100);
}
