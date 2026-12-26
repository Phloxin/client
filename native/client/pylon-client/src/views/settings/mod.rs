// Settings page, a tab for each part. Every control acts and saves immediately.

mod account;
mod appearance;
mod audio;
mod general;
mod keys;
mod notification_rows;
mod notifications;
mod shortcuts;
mod video;

#[cfg(test)]
mod tests;

use gpui::{
    App, Context, Entity, FontWeight, IntoElement, ScrollHandle, SharedString, Window, div,
    prelude::*, px,
};
use pylon_client_state::{Action, Changed, ClientModel, SettingsTab};
use pylon_ui::{
    Icon, theme,
    widgets::{Button, ButtonSize, ButtonVariant, Scrollbar},
};

use self::{
    account::AccountTabView, appearance::AppearanceTabView, audio::AudioTabView,
    general::GeneralTabView, keys::KeysTabView, notifications::NotificationsTabView,
    video::VideoTabView,
};
use crate::app::{ClientApp, ModelChanged};

/// Shared handle giving the settings page and its child tabs access to the model and actions.
#[derive(Clone)]
pub(crate) enum SettingsBackend {
    Live(Entity<ClientApp>),
    #[cfg(test)]
    Test(Entity<tests::TestSettingsHost>),
}

impl SettingsBackend {
    pub(crate) fn model<'a>(&self, cx: &'a App) -> &'a ClientModel {
        match self {
            Self::Live(app) => app.read(cx).model(),
            #[cfg(test)]
            Self::Test(host) => &host.read(cx).model,
        }
    }

    pub(crate) fn act(&self, action: Action, cx: &mut App) {
        match self {
            Self::Live(app) => app.update(cx, |app, cx| app.act(action, cx)),
            #[cfg(test)]
            Self::Test(host) => host.update(cx, |h, cx| h.act(action, cx)),
        }
    }

    pub(crate) fn subscribe<V: 'static>(
        &self,
        cx: &mut Context<V>,
        mut handler: impl FnMut(&mut V, Changed, &mut Context<V>) + 'static,
    ) {
        match self {
            Self::Live(app) => {
                cx.subscribe(app, move |this, _, ev: &ModelChanged, cx| {
                    handler(this, ev.0, cx);
                })
                .detach();
            }
            #[cfg(test)]
            Self::Test(host) => {
                cx.subscribe(host, move |this, _, ev: &ModelChanged, cx| {
                    handler(this, ev.0, cx);
                })
                .detach();
            }
        }
    }
}

/// The settings page and its tabs. Subscribes only to `Changed::SETTINGS` so 25 Hz `MicLevel` updates
/// repaint only the nested `MicMeterView` entity.
pub struct SettingsView {
    backend: SettingsBackend,
    general_tab: Entity<GeneralTabView>,
    account_tab: Entity<AccountTabView>,
    appearance_tab: Entity<AppearanceTabView>,
    notifications_tab: Entity<NotificationsTabView>,
    audio_tab: Entity<AudioTabView>,
    video_tab: Entity<VideoTabView>,
    keys_tab: Entity<KeysTabView>,
    scroll_handle: ScrollHandle,
    scroll_hovered: bool,
    /// The tab the page was last drawn with: another one begins at its top.
    drawn_tab: Option<SettingsTab>,
    #[cfg(test)]
    notify_count: std::rc::Rc<std::cell::Cell<usize>>,
}

impl SettingsView {
    pub fn new(app: Entity<ClientApp>, cx: &mut Context<Self>) -> Self {
        Self::from_backend(SettingsBackend::Live(app), is_wayland_session(), cx)
    }

    pub(crate) fn from_backend(
        backend: SettingsBackend,
        is_wayland: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let general_tab = cx.new(|cx| GeneralTabView::new(backend.clone(), cx));
        let account_tab = cx.new(|cx| AccountTabView::new(backend.clone(), cx));
        let appearance_tab = cx.new(|cx| AppearanceTabView::new(backend.clone(), cx));
        let notifications_tab = cx.new(|cx| NotificationsTabView::new(backend.clone(), cx));
        let audio_tab = cx.new(|cx| AudioTabView::new(backend.clone(), cx));
        let video_tab = cx.new(|cx| VideoTabView::new(backend.clone(), cx));
        let keys_tab = cx.new(|cx| KeysTabView::new(backend.clone(), is_wayland, cx));

        #[cfg(test)]
        let notify_count = std::rc::Rc::new(std::cell::Cell::new(0));
        #[cfg(test)]
        let notify_clone = notify_count.clone();

        backend.subscribe(cx, move |_this, changed, cx| {
            if changed.intersects(Changed::SETTINGS) {
                #[cfg(test)]
                notify_clone.set(notify_clone.get() + 1);
                cx.notify();
            }
        });

        Self {
            backend,
            general_tab,
            account_tab,
            appearance_tab,
            notifications_tab,
            audio_tab,
            video_tab,
            keys_tab,
            scroll_handle: ScrollHandle::new(),
            scroll_hovered: false,
            drawn_tab: None,
            #[cfg(test)]
            notify_count,
        }
    }
}

impl Render for SettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let model = self.backend.model(cx);
        let active_tab = model.ui.settings_tab;
        let connected = model.server_host().is_some();
        if self.drawn_tab.replace(active_tab) != Some(active_tab) {
            self.scroll_handle.set_offset(gpui::Point::default());
        }
        let backend_close = self.backend.clone();

        let tab_button = |id: &'static str, label: &'static str, ic: Icon, tab: SettingsTab| {
            let backend = self.backend.clone();
            let active = active_tab == tab;
            div()
                .id(id)
                .h(px(32.0))
                .px(px(12.0))
                .rounded(px(theme::RADIUS_MD))
                .bg(if active {
                    theme::faded(theme::primary(), 0.12)
                } else {
                    gpui::rgba(0x00000000)
                })
                .border_1()
                .border_color(if active {
                    theme::faded(theme::primary(), 0.20)
                } else {
                    gpui::rgba(0x00000000)
                })
                .hover(|s| if !active { s.bg(theme::row_hover()) } else { s })
                .cursor(gpui::CursorStyle::PointingHand)
                .flex()
                .items_center()
                .gap(px(6.0))
                .on_mouse_down(gpui::MouseButton::Left, move |_, _, cx| {
                    backend.act(Action::SelectSettingsTab(tab), cx);
                })
                .child(ic.render(
                    px(16.0),
                    if active {
                        theme::primary()
                    } else {
                        theme::text_2()
                    },
                ))
                .child(
                    div()
                        .text_size(px(theme::TEXT_SM))
                        .font_weight(if active {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(if active {
                            theme::text()
                        } else {
                            theme::text_2()
                        })
                        .child(label),
                )
        };

        let content = match active_tab {
            SettingsTab::General => self.general_tab.clone().into_any_element(),
            // There is no account to show the settings of.
            SettingsTab::Account if !connected => self.general_tab.clone().into_any_element(),
            SettingsTab::Account => self.account_tab.clone().into_any_element(),
            SettingsTab::Appearance => self.appearance_tab.clone().into_any_element(),
            SettingsTab::Notifications => self.notifications_tab.clone().into_any_element(),
            SettingsTab::Audio => self.audio_tab.clone().into_any_element(),
            SettingsTab::Video => self.video_tab.clone().into_any_element(),
            SettingsTab::Keys => self.keys_tab.clone().into_any_element(),
        };

        div()
            .id("settings-page")
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(
                div()
                    .w_full()
                    .flex_none()
                    .px(px(theme::SPACE_5))
                    .pt(px(theme::SPACE_5))
                    .pb(px(theme::SPACE_3))
                    .border_b_1()
                    .border_color(theme::border())
                    .flex()
                    .flex_col()
                    .gap(px(theme::SPACE_3))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(theme::SPACE_3))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .text_size(px(theme::TEXT_XL))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme::text())
                                            .child("Settings"),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(theme::TEXT_SM))
                                            .text_color(theme::text_3())
                                            .child("Changes apply and save immediately."),
                                    ),
                            )
                            .child(
                                Button::new("settings-close", "Close")
                                    .variant(ButtonVariant::Secondary)
                                    .size(ButtonSize::Sm)
                                    .on_click(move |_, cx| {
                                        backend_close.act(Action::CloseSettings, cx);
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(theme::SPACE_2))
                            .flex_wrap()
                            .child(tab_button(
                                "settings-tab-general",
                                "General",
                                Icon::Settings,
                                SettingsTab::General,
                            ))
                            .when(connected, |el| {
                                el.child(tab_button(
                                    "settings-tab-account",
                                    "Account",
                                    Icon::User,
                                    SettingsTab::Account,
                                ))
                            })
                            .child(tab_button(
                                "settings-tab-appearance",
                                "Appearance",
                                Icon::Palette,
                                SettingsTab::Appearance,
                            ))
                            .child(tab_button(
                                "settings-tab-audio",
                                "Audio",
                                Icon::Headphones,
                                SettingsTab::Audio,
                            ))
                            .child(tab_button(
                                "settings-tab-video",
                                "Video",
                                Icon::Video,
                                SettingsTab::Video,
                            ))
                            .child(tab_button(
                                "settings-tab-keys",
                                "Keys",
                                Icon::AdjustmentsHorizontal,
                                SettingsTab::Keys,
                            ))
                            .child(tab_button(
                                "settings-tab-notifications",
                                "Notifications",
                                Icon::BellRinging,
                                SettingsTab::Notifications,
                            )),
                    ),
            )
            .child(
                div()
                    .id("settings-scroll-container")
                    .relative()
                    .flex_1()
                    .overflow_hidden()
                    .on_hover(cx.listener(|this, hovered, _, cx| {
                        if this.scroll_hovered != *hovered {
                            this.scroll_hovered = *hovered;
                            cx.notify();
                        }
                    }))
                    .child(
                        div()
                            .id("settings-scroll-body")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll_handle)
                            .px(px(theme::SPACE_5))
                            .py(px(theme::SPACE_4))
                            .child(
                                div()
                                    .w_full()
                                    .max_w(px(760.0))
                                    .pb(px(theme::SPACE_5))
                                    .child(content),
                            ),
                    )
                    .child(
                        Scrollbar::new("settings-scrollbar", self.scroll_handle.clone())
                            .parent_hovered(self.scroll_hovered),
                    ),
            )
    }
}

/// Returns whether the current desktop session runs under Wayland.
fn is_wayland_session() -> bool {
    if cfg!(target_os = "linux") {
        std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
            || std::env::var("XDG_SESSION_TYPE").is_ok_and(|v| v.eq_ignore_ascii_case("wayland"))
    } else {
        false
    }
}

/// Section container card with a sentence-case heading placed above the card.
pub(crate) fn section_card(
    title: impl Into<SharedString>,
    children: impl IntoIterator<Item = gpui::AnyElement>,
) -> gpui::Div {
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(theme::SPACE_2))
        .child(
            div()
                .px(px(2.0))
                .text_size(px(theme::TEXT_MD))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text())
                .child(title.into()),
        )
        .child(card(children))
}

/// The frame of a section, without a heading.
pub(crate) fn card(children: impl IntoIterator<Item = gpui::AnyElement>) -> gpui::Div {
    div()
        .w_full()
        .p(px(theme::SPACE_4))
        .rounded(px(theme::RADIUS_XL))
        .bg(theme::faded(theme::well(), 0.30))
        .border_1()
        .border_color(theme::hairline())
        .flex()
        .flex_col()
        .gap(px(theme::SPACE_3))
        .children(children)
}

/// Horizontal hairline divider between rows inside a section card.
pub(crate) fn row_divider() -> gpui::Div {
    div().w_full().h(px(1.0)).bg(theme::hairline())
}

/// Two-column setting row with label/description on the left and a control on the right, or under
/// them where the page is too narrow for both.
pub(crate) fn setting_row(
    label: impl Into<SharedString>,
    description: Option<SharedString>,
    disabled: bool,
    control: impl IntoElement,
) -> gpui::Div {
    let mut left = div()
        .flex_1()
        .min_w(px(160.0))
        .flex()
        .flex_col()
        .gap(px(2.0));
    left = left.child(
        div()
            .text_size(px(theme::TEXT_BASE))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(if disabled {
                theme::text_muted()
            } else {
                theme::text()
            })
            .child(label.into()),
    );
    if let Some(desc) = description {
        left = left.child(
            div()
                .text_size(px(theme::TEXT_SM))
                .text_color(if disabled {
                    theme::text_muted()
                } else {
                    theme::text_3()
                })
                .child(desc),
        );
    }

    div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .flex_wrap()
        .gap(px(theme::SPACE_4))
        .child(left)
        .child(div().flex_none().child(control))
}

/// Stacked setting row for full-width controls such as device selects.
pub(crate) fn stacked_row(
    label: impl Into<SharedString>,
    description: Option<SharedString>,
    disabled: bool,
    control: impl IntoElement,
) -> gpui::Div {
    let mut el = div().w_full().flex().flex_col().gap(px(6.0)).child(
        div()
            .text_size(px(theme::TEXT_BASE))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(if disabled {
                theme::text_muted()
            } else {
                theme::text()
            })
            .child(label.into()),
    );
    if let Some(desc) = description {
        el = el.child(
            div()
                .text_size(px(theme::TEXT_SM))
                .text_color(if disabled {
                    theme::text_muted()
                } else {
                    theme::text_3()
                })
                .child(desc),
        );
    }
    el.child(control)
}

/// Compact inline amber notice callout used for device trouble, Wayland hints, and key warnings.
pub(crate) fn warning_note(text: impl Into<SharedString>) -> gpui::Div {
    div()
        .w_full()
        .px(px(theme::SPACE_3))
        .py(px(theme::SPACE_2))
        .rounded(px(theme::RADIUS_SM))
        .bg(theme::well())
        .border_1()
        .border_color(theme::warning())
        .flex()
        .items_start()
        .gap(px(theme::SPACE_2))
        .child(
            div()
                .flex_none()
                .pt(px(1.0))
                .child(Icon::AlertTriangle.render(px(14.0), theme::warning())),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(theme::TEXT_SM))
                .text_color(theme::warning())
                .child(text.into()),
        )
}

/// Slider row wrapper displaying a fixed-width right-aligned tabular readout.
pub(crate) fn slider_with_readout(
    slider: impl IntoElement,
    readout: impl Into<SharedString>,
    disabled: bool,
) -> gpui::Div {
    div()
        .w(px(260.0))
        .flex()
        .items_center()
        .gap(px(theme::SPACE_3))
        .child(div().flex_1().child(slider))
        .child(
            div()
                .w(px(46.0))
                .flex_none()
                .flex()
                .justify_end()
                .text_size(px(theme::TEXT_SM))
                .font_weight(FontWeight::MEDIUM)
                .font_features(theme::tabular_nums())
                .text_color(if disabled {
                    theme::text_muted()
                } else {
                    theme::text_2()
                })
                .child(readout.into()),
        )
}
