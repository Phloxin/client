// Settings, Appearance: the theme, how the window and its surfaces are drawn, how a chat lays its
// messages out, how times of day are written, the side of the client panel, and what moves.
//
// Mounted by the settings page (`settings/mod.rs`) while its tab is the chosen one; made once and
// kept as long as the window. Every change sends its section whole, `Action::SetAppearance`,
// `Action::SetChat` or `Action::SetMotion`; the window follows the settings by itself.

use std::time::Duration;

use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, FontWeight, Role, Toggled, Transformation,
    Window, div, prelude::*, px, radians,
};
use pylon_call_api::{
    AppearanceSettings, ClockFormat, MessageDisplay, MotionSettings, SidebarSide, ThemeId, UiFont,
};
use pylon_client_state::{Action, Changed};
use pylon_ui::{
    Icon,
    motion::{EASE, Moves, Pace, swung},
    theme::{self, Theme},
    widgets::{
        Button, ButtonSize, ButtonVariant, PylonTooltipExt, SegmentedChoice, SegmentedOption,
        Slider, SliderModel, Toggle,
    },
};

use super::{
    SettingsBackend, audio::Sent, card, row_divider, section_card, setting_row,
    slider_with_readout, stacked_row,
};
use crate::app::{needs_restart, theme_of};
use crate::views::profile::named;

const CLOCKS: [(ClockFormat, &str, &str); 3] = [
    (ClockFormat::Auto, "auto", "Auto"),
    (ClockFormat::H12, "12", "12-hour"),
    (ClockFormat::H24, "24", "24-hour"),
];

const THEMES: [(ThemeId, &str); 10] = [
    (ThemeId::Studio, "settings-theme-studio"),
    (ThemeId::Daylight, "settings-theme-daylight"),
    (ThemeId::Midnight, "settings-theme-midnight"),
    (ThemeId::Aurora, "settings-theme-aurora"),
    (ThemeId::Mocha, "settings-theme-mocha"),
    (ThemeId::Terra, "settings-theme-terra"),
    (ThemeId::Frappe, "settings-theme-frappe"),
    (ThemeId::Dracula, "settings-theme-dracula"),
    (ThemeId::RosePine, "settings-theme-rose-pine"),
    (ThemeId::Gruvbox, "settings-theme-gruvbox"),
];
/// The narrowest a theme's card is.
const THEME_CARD: f32 = 132.0;

const FONTS: [(UiFont, &str, &str); 2] = [
    (UiFont::Inter, "inter", "Inter"),
    (UiFont::System, "system", "System Default"),
];

const SEE_THROUGH: &str = if cfg!(windows) {
    "Show a blurred, semi-transparent window background. Uses Acrylic on Windows 11."
} else {
    "Let the desktop show through a semi-transparent window background. Needs a compositing window \
     manager. Any blur comes from the compositor: Hyprland blurs by default, KDE and GNOME need a \
     blur effect or extension."
};

/// One of the switches of how things are drawn.
type LookSwitch = fn(&mut AppearanceSettings) -> &mut bool;

/// One of the settings of what moves.
type MotionSwitch = fn(&mut MotionSettings) -> &mut bool;

/// The switches under "Animations", there while it is on.
const MOVES: [(&str, &str, MotionSwitch); 8] = [
    ("settings-motion-views", "Switch Views", |m| {
        &mut m.switch_views
    }),
    ("settings-motion-join", "User Join", |m| &mut m.user_join),
    ("settings-motion-channels", "Channel List", |m| {
        &mut m.channel_list
    }),
    ("settings-motion-messages", "New Messages", |m| {
        &mut m.new_messages
    }),
    ("settings-motion-overlays", "Menus & Dialogs", |m| {
        &mut m.overlays
    }),
    ("settings-motion-stream", "Stream Focus", |m| {
        &mut m.stream_focus
    }),
    ("settings-motion-tabs", "Tab Dragging", |m| &mut m.tabs),
    ("settings-motion-call-bar", "Call Bar", |m| &mut m.call_bar),
];

pub struct AppearanceTabView {
    backend: SettingsBackend,
    /// Whether the themes are unfolded.
    themes_open: bool,
    themes_focus: FocusHandle,
    theme_focus: [FocusHandle; THEMES.len()],
    opacity: Entity<Slider>,
    sent_opacity: Sent,
}

impl AppearanceTabView {
    pub(crate) fn new(backend: SettingsBackend, cx: &mut Context<Self>) -> Self {
        backend.subscribe(cx, |this, changed, cx| {
            if changed.intersects(Changed::SETTINGS) {
                this.sync_opacity(cx);
                cx.notify();
            }
        });
        let stored = f32::from(backend.model(cx).core.settings.appearance.opacity);
        let (slider_backend, this) = (backend.clone(), cx.weak_entity());
        let opacity = cx.new(|cx| {
            let model = SliderModel::new(10.0, 100.0, 1.0, stored, 85.0).with_wheel_step(5.0);
            Slider::new(model, cx).on_change(move |value, _, cx| {
                let mut look = slider_backend.model(cx).core.settings.appearance;
                let stored = std::mem::replace(&mut look.opacity, value.round() as u8);
                let _ = this.update(cx, |this, _| {
                    this.sent_opacity
                        .send(f32::from(look.opacity), f32::from(stored));
                });
                slider_backend.act(Action::SetAppearance(look), cx);
            })
        });
        Self {
            backend,
            themes_open: false,
            themes_focus: cx.focus_handle().tab_stop(true),
            theme_focus: std::array::from_fn(|_| cx.focus_handle().tab_stop(true)),
            opacity,
            sent_opacity: Sent::default(),
        }
    }

    fn sync_opacity(&mut self, cx: &mut Context<Self>) {
        let stored = f32::from(self.backend.model(cx).core.settings.appearance.opacity);
        let dragged = self.sent_opacity.is_ahead_of(stored);
        self.opacity.update(cx, |slider, cx| {
            if !dragged && slider.model.set_value(stored) {
                cx.notify();
            }
        });
    }

    fn look_switch(
        &self,
        name: &'static str,
        label: &'static str,
        description: &'static str,
        of: LookSwitch,
        cx: &App,
    ) -> AnyElement {
        let mut look = self.backend.model(cx).core.settings.appearance;
        let backend = self.backend.clone();
        let toggle = Toggle::new(name, *of(&mut look))
            .label(label)
            .description(description)
            .on_change(move |on, _, cx| {
                let mut look = backend.model(cx).core.settings.appearance;
                *of(&mut look) = on;
                backend.act(Action::SetAppearance(look), cx);
            });
        named(name, toggle).into_any_element()
    }

    /// The window cannot become see-through while it is there: the next one is.
    fn restart_notice(&self) -> AnyElement {
        let backend = self.backend.clone();
        let restart = Button::new("settings-restart", "Restart now")
            .variant(ButtonVariant::Primary)
            .size(ButtonSize::Sm)
            .on_click(move |_, cx| match &backend {
                SettingsBackend::Live(app) => app.update(cx, |app, cx| app.trigger_restart(cx)),
                #[cfg(test)]
                SettingsBackend::Test(_) => {}
            });
        let warning = gpui::Hsla::from(theme::warning());
        div()
            .debug_selector(|| "settings-restart-notice".to_string())
            .w_full()
            .px(px(theme::SPACE_3))
            .py(px(theme::SPACE_2))
            .rounded(px(theme::RADIUS_SM))
            .border_1()
            .border_color(warning.opacity(0.30))
            .bg(warning.opacity(0.12))
            .flex()
            .items_center()
            .gap(px(theme::SPACE_2))
            .text_size(px(theme::TEXT_SM))
            .text_color(theme::text_2())
            .child(Icon::AlertTriangle.render(px(18.0), theme::text_2()))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child("Restart required to apply the background-transparency change."),
            )
            .child(named("settings-restart", restart))
            .into_any_element()
    }

    fn open_themes(&mut self, cx: &mut Context<Self>) {
        self.themes_open = !self.themes_open;
        cx.notify();
    }

    /// The name of the theme, and under it all of them while they are unfolded.
    fn render_themes(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let chosen = self.backend.model(cx).core.settings.appearance.theme;
        let open = self.themes_open;
        let turn = swung(
            "settings-themes-arrow",
            if open { 180.0 } else { 0.0 },
            Pace::Curve(Duration::from_millis(150), EASE),
            Moves::Always,
            window,
            cx,
        );
        let arrow = Icon::ChevronDown
            .render(px(16.0), theme::text_3())
            .with_transformation(Transformation::rotate(radians(turn.to_radians())));
        let head = div()
            .id("settings-themes")
            .debug_selector(|| "settings-themes".to_string())
            .role(Role::Button)
            .aria_label("Theme")
            .aria_expanded(open)
            .track_focus(&self.themes_focus)
            // The ring around it stands clear of the words, which are in line with the card's.
            .mx(px(-8.0))
            .my(px(-6.0))
            .px(px(7.0))
            .py(px(5.0))
            .rounded(px(theme::RADIUS_MD))
            .border_1()
            .border_color(gpui::transparent_black())
            .focus_visible(|s| s.border_color(theme::focus_ring()))
            .cursor_pointer()
            .flex()
            .items_center()
            .gap(px(theme::SPACE_2))
            .on_click(cx.listener(|this, _, _, cx| this.open_themes(cx)))
            .child(
                div()
                    .flex_1()
                    .text_size(px(theme::TEXT_BASE))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child("Theme"),
            )
            .child(
                div()
                    .text_size(px(theme::TEXT_SM))
                    .text_color(theme::text_3())
                    .child(theme_of(chosen).name()),
            )
            .child(arrow);
        let grid = open.then(|| {
            let cards = THEMES.iter().zip(&self.theme_focus);
            let cards = cards.map(|(&(id, name), focus)| {
                self.theme_card(id, name, focus, id == chosen)
                    .into_any_element()
            });
            // A last row that is not full leaves room instead of widening its cards.
            let room = (0..5).map(|_| {
                div()
                    .flex_1()
                    .flex_basis(px(THEME_CARD))
                    .min_w(px(THEME_CARD))
                    .h(px(0.0))
                    .into_any_element()
            });
            div()
                .id("settings-theme-grid")
                .debug_selector(|| "settings-theme-grid".to_string())
                .role(Role::RadioGroup)
                .aria_label("App theme")
                .w_full()
                // The room's own row is nothing but the space above it.
                .mb(px(-theme::SPACE_3))
                .flex()
                .flex_wrap()
                .gap(px(theme::SPACE_3))
                .children(cards.chain(room))
                .into_any_element()
        });
        card(std::iter::once(head.into_any_element()).chain(grid))
    }

    /// A theme as a small window of it, with its name.
    fn theme_card(
        &self,
        id: ThemeId,
        name: &'static str,
        focus: &FocusHandle,
        chosen: bool,
    ) -> impl IntoElement + use<> {
        let of: Theme = theme_of(id);
        let [chrome, canvas, accent] = of.swatch();
        let line = |width: f32, strength: f32| {
            div()
                .h(px(4.0))
                .w(gpui::relative(width))
                .rounded(px(2.0))
                .mb(px(4.0))
                .bg(gpui::Hsla::from(accent).opacity(strength))
        };
        let picture = div()
            .w_full()
            .h(px(72.0))
            .pt(px(8.0))
            .pl(px(10.0))
            .rounded(px(theme::RADIUS_MD))
            .border_1()
            .border_color(gpui::rgba(0x8080_8040))
            .overflow_hidden()
            .bg(chrome)
            .child(
                div()
                    .size_full()
                    .p(px(8.0))
                    .rounded_tl(px(6.0))
                    // The picture's corner is round, and cuts nothing off.
                    .rounded_br(px(theme::RADIUS_MD - 1.0))
                    .bg(canvas)
                    .child(div().size(px(14.0)).mb(px(6.0)).rounded_full().bg(accent))
                    .child(line(0.70, 0.35))
                    .child(line(0.45, 0.20)),
            );
        let backend = self.backend.clone();
        div()
            .id(name)
            .debug_selector(move || name.to_owned())
            .role(Role::RadioButton)
            .aria_label(of.name())
            .aria_toggled(if chosen {
                Toggled::True
            } else {
                Toggled::False
            })
            .track_focus(focus)
            .flex_1()
            .flex_basis(px(THEME_CARD))
            .min_w(px(THEME_CARD))
            .p(px(6.0))
            .rounded(px(theme::RADIUS_LG))
            .border_1()
            .map(|el| {
                if chosen {
                    el.border_color(theme::primary())
                        .bg(gpui::Hsla::from(theme::primary()).opacity(0.08))
                } else {
                    el.border_color(gpui::transparent_black())
                        .hover(|s| s.bg(theme::surface()))
                }
            })
            .focus_visible(|s| s.border_color(theme::focus_ring()))
            .cursor_pointer()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .pylon_tooltip(of.description())
            .on_click(move |_, _, cx| {
                let mut look = backend.model(cx).core.settings.appearance;
                look.theme = id;
                backend.act(Action::SetAppearance(look), cx);
            })
            .child(picture)
            .child(card_title(of.name(), name, chosen))
    }

    fn motion_switch(
        &self,
        name: &'static str,
        label: &'static str,
        description: Option<&'static str>,
        of: MotionSwitch,
        cx: &App,
    ) -> AnyElement {
        let mut motion = self.backend.model(cx).core.settings.motion;
        let backend = self.backend.clone();
        let toggle =
            Toggle::new(name, *of(&mut motion))
                .label(label)
                .on_change(move |on, _, cx| {
                    let mut motion = backend.model(cx).core.settings.motion;
                    *of(&mut motion) = on;
                    backend.act(Action::SetMotion(motion), cx);
                });
        let toggle = match description {
            Some(description) => toggle.description(description),
            None => toggle,
        };
        named(name, toggle).into_any_element()
    }

    /// What moves: the switch for all of it, and while that is on one for each kind.
    fn render_motion(&self, cx: &App) -> impl IntoElement + use<> {
        let all = self.motion_switch(
            "settings-motion",
            "Animations",
            Some("Subtle motion for loading/joining channels and switching between channel views."),
            |motion| &mut motion.enabled,
            cx,
        );
        let on = self.backend.model(cx).core.settings.motion.enabled;
        let kinds = MOVES.iter().filter(|_| on).flat_map(|&(name, label, of)| {
            let switch = self.motion_switch(name, label, None, of, cx);
            [row_divider().into_any_element(), switch]
        });
        section_card("Motion", std::iter::once(all).chain(kinds))
    }

    /// One of the two ways, with a small picture of it.
    fn display_card(
        &self,
        display: MessageDisplay,
        label: &'static str,
        name: &'static str,
        chosen: bool,
    ) -> AnyElement {
        let compact = display == MessageDisplay::Compact;
        let backend = self.backend.clone();
        let picture = div()
            .w_full()
            .h(px(72.0))
            .px(px(12.0))
            .py(px(10.0))
            .rounded(px(theme::RADIUS_SM))
            .bg(theme::canvas())
            .border_1()
            .border_color(gpui::rgba(0x8080_8040))
            .overflow_hidden()
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(if compact { 12.0 } else { 10.0 }))
            .children([0, 1].map(|_| sample_message(compact)));
        let title = card_title(label, name, chosen);
        div()
            .id(name)
            .debug_selector(move || name.to_owned())
            .flex_1()
            .min_w(px(150.0))
            .max_w(px(220.0))
            .p(px(6.0))
            .rounded(px(theme::RADIUS_MD))
            .border_1()
            .map(|el| {
                if chosen {
                    el.border_color(theme::primary())
                        .bg(gpui::Hsla::from(theme::primary()).opacity(0.08))
                } else {
                    el.border_color(gpui::transparent_black())
                        .hover(|s| s.bg(theme::surface()))
                }
            })
            .cursor_pointer()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .on_click(move |_, _, cx| {
                let mut chat = backend.model(cx).core.settings.chat.clone();
                chat.message_display = display;
                backend.act(Action::SetChat(chat), cx);
            })
            .child(picture)
            .child(title)
            .into_any_element()
    }
}

/// The line under a card's picture: its name, and a check on the chosen one.
fn card_title(label: &'static str, name: &'static str, chosen: bool) -> impl IntoElement {
    div()
        .w_full()
        .h(px(18.0))
        .px(px(2.0))
        .flex()
        .items_center()
        .justify_between()
        .text_size(px(theme::TEXT_SM))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::text())
        .child(label)
        .when(chosen, |el| {
            el.child(
                div()
                    .debug_selector(move || format!("{name}-chosen"))
                    .size(px(16.0))
                    .rounded_full()
                    .bg(theme::primary())
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(Icon::Check.render(px(13.0), theme::on_primary())),
            )
        })
}

/// A message as bars: a picture beside two lines, or a name, a time and the text on one.
fn sample_message(compact: bool) -> AnyElement {
    let bar = |height: f32, color: gpui::Hsla| div().h(px(height)).rounded(px(2.0)).bg(color);
    let name = || {
        let color = gpui::Hsla::from(theme::primary()).opacity(0.75);
        bar(5.0, color).w(px(28.0)).flex_none()
    };
    let time = || {
        let color = gpui::Hsla::from(theme::text_muted()).opacity(0.5);
        bar(4.0, color).w(px(16.0)).flex_none()
    };
    let text = || bar(5.0, gpui::Hsla::from(theme::text_3()).opacity(0.55));
    if compact {
        return div()
            .w_full()
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(name())
            .child(time())
            .child(text().flex_1())
            .into_any_element();
    }
    let lines = div()
        .flex_1()
        .flex()
        .flex_col()
        .gap(px(5.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(name())
                .child(time()),
        )
        .child(text().w(gpui::relative(0.7)));
    div()
        .w_full()
        .flex()
        .items_center()
        .gap(px(9.0))
        .child(
            div()
                .size(px(18.0))
                .flex_none()
                .rounded_full()
                .bg(gpui::Hsla::from(theme::primary()).opacity(0.35)),
        )
        .child(lines)
        .into_any_element()
}

impl Render for AppearanceTabView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let chat = &self.backend.model(cx).core.settings.chat;
        let (display, clock, side) = (chat.message_display, chat.clock, chat.sidebar_side);
        let card =
            |of: MessageDisplay, label, name| self.display_card(of, label, name, of == display);
        let cards = div()
            .w_full()
            .pt(px(4.0))
            .flex()
            .flex_wrap()
            .gap(px(theme::SPACE_3))
            .child(card(MessageDisplay::Cozy, "Cozy", "settings-messages-cozy"))
            .child(card(
                MessageDisplay::Compact,
                "Compact",
                "settings-messages-compact",
            ));
        let backend = self.backend.clone();
        let clocks = SegmentedChoice::new(
            "settings-clock",
            CLOCKS
                .iter()
                .map(|&(_, id, label)| SegmentedOption::new(id, label))
                .collect(),
            CLOCKS
                .iter()
                .position(|&(of, ..)| of == clock)
                .unwrap_or_default(),
        )
        .on_change(move |at, _, _, cx| {
            let mut chat = backend.model(cx).core.settings.chat.clone();
            chat.clock = CLOCKS[at].0;
            backend.act(Action::SetChat(chat), cx);
        });
        let backend = self.backend.clone();
        let sides = SegmentedChoice::new(
            "settings-panel-side",
            vec![
                SegmentedOption::new("left", "Left"),
                SegmentedOption::new("right", "Right"),
            ],
            usize::from(side == SidebarSide::Right),
        )
        .on_change(move |_, id, _, cx| {
            let mut chat = backend.model(cx).core.settings.chat.clone();
            chat.sidebar_side = if id == "right" {
                SidebarSide::Right
            } else {
                SidebarSide::Left
            };
            backend.act(Action::SetChat(chat), cx);
        });
        let look = self.backend.model(cx).core.settings.appearance;
        let backend = self.backend.clone();
        let fonts = SegmentedChoice::new(
            "settings-font",
            FONTS
                .iter()
                .map(|&(_, id, label)| SegmentedOption::new(id, label))
                .collect(),
            FONTS
                .iter()
                .position(|&(of, ..)| of == look.font)
                .unwrap_or_default(),
        )
        .on_change(move |at, _, _, cx| {
            let mut look = backend.model(cx).core.settings.appearance;
            look.font = FONTS[at].0;
            backend.act(Action::SetAppearance(look), cx);
        });
        let mut items = vec![
            setting_row(
                "Client Panel Position",
                Some(
                    "Place the channels, clients, and voice controls on the left or right side of \
                     the interface."
                        .into(),
                ),
                false,
                named("settings-panel-side", sides),
            )
            .into_any_element(),
            row_divider().into_any_element(),
            self.look_switch(
                "settings-see-through",
                "Background Transparency",
                SEE_THROUGH,
                |look| &mut look.transparent,
                cx,
            ),
        ];
        if needs_restart(&look) {
            items.push(self.restart_notice());
        }
        if look.transparent {
            let slider =
                slider_with_readout(self.opacity.clone(), format!("{}%", look.opacity), false);
            items.push(row_divider().into_any_element());
            items.push(
                setting_row(
                    "Background Opacity",
                    None,
                    false,
                    named("settings-opacity", slider),
                )
                .into_any_element(),
            );
        }
        items.extend([
            row_divider().into_any_element(),
            self.look_switch(
                "settings-gradients",
                "Surface Gradients",
                "Add soft gradient shading to backgrounds, panels, and buttons for extra depth. Turn \
                 off for flat, solid surfaces.",
                |look| &mut look.gradients,
                cx,
            ),
            row_divider().into_any_element(),
            self.look_switch(
                "settings-shadows",
                "Shadows",
                "Add soft drop shadows to raised surfaces like panels, popovers, and dialogs for a \
                 sense of depth. Turn off for a flatter look.",
                |look| &mut look.shadows,
                cx,
            ),
            row_divider().into_any_element(),
            self.look_switch(
                "settings-group-tags",
                "Server Group Tags",
                "Show each user's server group names as small pills next to their name in channel \
                 and user lists.",
                |look| &mut look.group_tags,
                cx,
            ),
            row_divider().into_any_element(),
            self.look_switch(
                "settings-group-icons",
                "Server Group Icons",
                "Show server group icon badges on the right side of client rows.",
                |look| &mut look.group_icons,
                cx,
            ),
            row_divider().into_any_element(),
            setting_row(
                "Interface Font",
                Some("The typeface used across the app.".into()),
                false,
                named("settings-font", fonts),
            )
            .into_any_element(),
            row_divider().into_any_element(),
            stacked_row(
                "Message Display",
                Some(
                    "Cozy shows an avatar beside each message. Compact drops the avatar for a \
                     tighter list of name, time, and message."
                        .into(),
                ),
                false,
                cards,
            )
            .into_any_element(),
            row_divider().into_any_element(),
            setting_row(
                "Time Format",
                Some("How times are shown. Auto follows your system.".into()),
                false,
                named("settings-clock", clocks),
            )
            .into_any_element(),
        ]);
        div()
            .debug_selector(|| "settings-page-appearance".to_string())
            .w_full()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_4))
            .child(self.render_themes(window, cx))
            .child(section_card("Interface", items))
            .child(self.render_motion(cx))
    }
}
