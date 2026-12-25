use super::*;

/// Puts back the look the test found: tests may share a thread.
struct Before(Look);

impl Drop for Before {
    fn drop(&mut self) {
        set_look(self.0);
    }
}

fn with(look: Look) -> Before {
    let before = Before(super::look());
    set_look(look);
    before
}

const STUDIO: Look = Look::DEFAULT;

/// Every function that gives a colour, by its name.
fn colours() -> Vec<(&'static str, Rgba)> {
    vec![
        ("background", background()),
        ("canvas", canvas()),
        ("well", well()),
        ("surface", surface()),
        ("text", text()),
        ("text_2", text_2()),
        ("text_3", text_3()),
        ("text_muted", text_muted()),
        ("primary", primary()),
        ("primary_hover", primary_hover()),
        ("on_primary", on_primary()),
        ("success", success()),
        ("success_hover", success_hover()),
        ("danger", danger()),
        ("warning", warning()),
        ("mention", mention()),
        ("mention_tint", mention_tint()),
        ("info", info()),
        ("reaction", reaction()),
        ("border", border()),
        ("border_light", border_light()),
        ("hairline", hairline()),
        ("row_hover", row_hover()),
        ("row_joined", row_joined()),
        ("danger_tint", danger_tint()),
        ("danger_tint_hover", danger_tint_hover()),
        ("success_tint", success_tint()),
        ("success_tint_hover", success_tint_hover()),
        ("scrim", scrim()),
        ("focus_ring", focus_ring()),
        ("avatar", avatar()),
        ("avatar_text", avatar_text()),
        ("avatar_stack", avatar_stack()),
        ("tile_tint", tile_tint()),
        ("tile_avatar", tile_avatar()),
        ("selection", selection()),
    ]
}

#[test]
fn studio_has_these_colours_and_no_others() {
    let _before = with(STUDIO);
    let expected = [
        ("background", 0x0f1317ff),
        ("canvas", 0x171d23ff),
        ("well", 0x0a0d10ff),
        ("surface", 0x242c35ff),
        ("text", 0xe9edf1ff),
        ("text_2", 0xa6b1bcff),
        ("text_3", 0x78848fff),
        ("text_muted", 0xe9edf16b),
        ("primary", 0xf0a63cff),
        ("primary_hover", 0xffbd62ff),
        ("on_primary", 0x1d1304ff),
        ("success", 0x5cc172ff),
        ("success_hover", 0x74d489ff),
        ("danger", 0xe5545aff),
        ("warning", 0xe0803aff),
        ("mention", 0x79aee6ff),
        ("mention_tint", 0x79aee629),
        ("info", 0x79aee6ff),
        ("reaction", 0x57b9a3ff),
        ("border", 0x262e37ff),
        ("border_light", 0x37414dff),
        ("hairline", 0x262e37b8),
        ("row_hover", 0x242c35a6),
        ("row_joined", 0x242c358c),
        ("danger_tint", 0xe5545a29),
        ("danger_tint_hover", 0xe5545a42),
        ("success_tint", 0x5cc17229),
        ("success_tint_hover", 0x5cc17242),
        ("scrim", 0x04060a8c),
        ("focus_ring", 0xeeb869ff),
        ("avatar", 0xf0a63c2e),
        ("avatar_text", 0xf0a63cff),
        ("avatar_stack", 0x382d1eff),
        ("tile_tint", 0x3d2f1aff),
        ("tile_avatar", 0x483212ff),
        ("selection", 0xf0a63c4d),
    ];
    let expected: Vec<_> = expected.map(|(name, hex)| (name, rgba(hex))).into();
    assert_eq!(colours(), expected);
}

#[test]
fn studio_has_these_gradients_and_shadows() {
    let _before = with(STUDIO);
    let gradient = |top: (u32, f32), bottom: (u32, f32)| {
        linear_gradient(
            180.0,
            linear_color_stop(rgb(top.0), top.1),
            linear_color_stop(rgb(bottom.0), bottom.1),
        )
    };
    let surface = gradient((0x191f25, 0.0), (0x161c22, 1.0));
    assert_eq!(gradient_surface(), surface);
    assert_eq!(
        gradient_footer(),
        gradient((0x0a0d10, 0.9), (0x0d1014, 1.0))
    );
    assert_eq!(
        gradient_primary(),
        gradient((0xffbd62, 0.0), (0xf0a63c, 1.0))
    );
    assert_eq!(
        gradient_primary_hover(),
        gradient((0xffc575, 0.0), (0xffbd62, 1.0))
    );
    let colours = |shadows: Vec<BoxShadow>| shadows.iter().map(|s| s.color).collect::<Vec<_>>();
    let expected = |hex: &[u32]| {
        hex.iter()
            .map(|&hex| Hsla::from(rgba(hex)))
            .collect::<Vec<_>>()
    };
    assert_eq!(colours(shadow_1()), expected(&[0x04060a40]));
    assert_eq!(colours(shadow_2()), expected(&[0x04060a47, 0x04060a33]));
    assert_eq!(
        colours(floating_shadows()),
        expected(&[0x04060a59, 0x04060a38])
    );
}

#[test]
fn studio_has_these_grounds_while_nothing_shows_through() {
    let _before = with(STUDIO);
    for (of, expected) in [
        (Ground::Window, Background::from(rgb(0x0f1317))),
        (Ground::Canvas, gradient_surface()),
        (Ground::Sheet, gradient_surface()),
        (Ground::Page, rgb(0x171d23).into()),
        (Ground::Tab, rgb(0x171d23).into()),
        (Ground::Dock, gradient_footer()),
        (Ground::Well, rgb(0x0a0d10).into()),
        (Ground::Choice, rgba(0x0a0d10cc).into()),
        (Ground::CallBar, rgba(0x0a0d10d9).into()),
        (Ground::Server, rgba(0x242c3573).into()),
        (Ground::ServerLit, rgba(0x242c35bf).into()),
        (Ground::Raised, rgb(0x242c35).into()),
        (Ground::RaisedLit, rgb(0x37414d).into()),
    ] {
        assert_eq!(ground(of), expected, "{of:?}");
    }
}

/// The sidebar's rows light up with it, the chosen settings tab, search hits, a stream's button.
#[test]
fn a_faded_colour_is_the_one_its_hex_with_alpha_was() {
    let _before = with(STUDIO);
    for (color, share, hex) in [
        (primary(), 0.12, 0xf0a63c1f),
        (primary(), 0.14, 0xf0a63c24),
        (primary(), 0.20, 0xf0a63c33),
        (primary(), 0.45, 0xf0a63c73),
        (surface(), 0.25, 0x242c3540),
        (well(), 0.30, 0x0a0d104d),
        (well(), 0.40, 0x0a0d1066),
    ] {
        assert_eq!(faded(color, share), rgba(hex));
    }
}

#[test]
fn every_theme_changes_every_colour_but_the_few_two_themes_share() {
    let _before = with(STUDIO);
    for theme in Theme::ALL {
        set_look(Look { theme, ..STUDIO });
        let [ground, middle, accent] = theme.swatch();
        assert_eq!(
            (background(), canvas(), primary()),
            (ground, middle, accent)
        );
        let here = colours();
        for other in Theme::ALL.into_iter().filter(|other| *other != theme) {
            set_look(Look {
                theme: other,
                ..STUDIO
            });
            let same: Vec<_> = here
                .iter()
                .zip(colours())
                .filter(|(a, b)| a.1 == b.1)
                .map(|(a, _)| a.0)
                .collect();
            assert!(same.is_empty(), "{theme:?} and {other:?}: {same:?}");
        }
    }
}

#[test]
fn without_gradients_a_surface_has_one_colour_and_without_shadows_nothing_casts_one() {
    let _before = with(Look {
        gradients: false,
        shadows: false,
        ..STUDIO
    });
    assert_eq!(gradient_surface(), canvas().into());
    assert_eq!(gradient_footer(), well().into());
    assert_eq!(gradient_primary(), primary().into());
    assert_eq!(gradient_primary_hover(), primary_hover().into());
    assert_eq!(ground(Ground::Dock), well().into());
    assert_eq!(ground(Ground::Canvas), canvas().into());
    assert!(shadow_1().is_empty() && shadow_2().is_empty() && floating_shadows().is_empty());
}

#[test]
fn a_ground_lets_as_much_through_as_the_settings_say() {
    let _before = with(Look {
        opacity: Some(50),
        ..STUDIO
    });
    let alpha = |of| ground(of).as_solid().unwrap().a;
    for (of, expected) in [
        (Ground::Window, 0.5),
        (Ground::Canvas, 0.75),
        (Ground::Page, 0.0),
        (Ground::Sheet, 0.0),
        (Ground::TabBar, 0.35),
        (Ground::Tab, 0.5),
        (Ground::Dock, 0.5),
        (Ground::Well, 0.5),
        (Ground::Choice, 0.4),
        (Ground::Composer, 0.425),
        (Ground::CallBar, 0.425),
        (Ground::Server, 0.225),
        (Ground::ServerLit, 0.375),
        (Ground::Raised, 0.5),
        (Ground::Card, 0.5),
    ] {
        assert!(
            (alpha(of) - expected).abs() < 0.001,
            "{of:?}: {}",
            alpha(of)
        );
    }
    assert_eq!(window_ground(), ground(Ground::Window).as_solid().unwrap());
    assert!(ground_shadow().is_empty() && !shadow_2().is_empty());
    // What a menu, a dialog and the stage are painted with stays whole.
    for solid in [canvas(), background(), well(), surface()] {
        assert_eq!(solid.a, 1.0);
    }
    assert!(gradient_surface() != ground(Ground::Canvas));
    set_look(Look {
        opacity: Some(100),
        ..STUDIO
    });
    assert_eq!(alpha(Ground::Window), 1.0);
    assert_eq!(alpha(Ground::Canvas), 1.0);
}

#[test]
fn the_version_is_another_one_after_a_change_and_only_then() {
    let _before = with(STUDIO);
    let first = version();
    assert!(!set_look(STUDIO));
    assert_eq!(version(), first);
    assert!(set_look(Look {
        typeface: Typeface::System,
        ..STUDIO
    }));
    assert_ne!(version(), first);
    assert_eq!(&*crate::ui_font().family, ".SystemUIFont");
    set_look(STUDIO);
    assert_eq!(&*crate::ui_font().family, crate::FONT_FAMILY);
}

#[test]
fn another_thread_has_the_first_theme_whatever_the_window_has() {
    let _before = with(Look {
        theme: Theme::Dracula,
        ..STUDIO
    });
    let there = std::thread::spawn(look).join().unwrap();
    assert_eq!(there, STUDIO);
    assert_eq!(look().theme, Theme::Dracula);
}

#[test]
fn only_light_themes_report_is_light() {
    let _before = with(STUDIO);
    for theme in Theme::ALL {
        set_look(Look { theme, ..STUDIO });
        assert_eq!(is_light(), theme == Theme::Daylight, "{theme:?}");
    }
}
