// Settings, General: going away by itself, where the window opens, the system's sleep, and the logs.
//
// Mounted by the settings page (`settings/mod.rs`) while its tab is the chosen one; made once and
// kept as long as the window. Every change sends `Action::SetGeneral`, whole.

use gpui::{
    AnyElement, App, Context, Entity, Focusable, Subscription, Window, div, prelude::*, px,
};
use pylon_call_api::GeneralSettings;
use pylon_client_state::{
    Action, Changed,
    chat::desk::{MAX_IDLE_MINUTES, MIN_IDLE_MINUTES, valid_idle_minutes},
};
use pylon_ui::{
    Icon, theme,
    widgets::{Button, TextInput, Toggle},
};

use super::{SettingsBackend, row_divider, section_card, setting_row, stacked_row};
use crate::views::profile::named;

/// How the last export of the logs went.
#[derive(Clone, Debug, Default, PartialEq)]
enum Export {
    #[default]
    None,
    /// Until the user has chosen a place and the file is written.
    Running,
    Done,
    Failed(String),
}

pub struct GeneralTabView {
    export: Export,
    backend: SettingsBackend,
    minutes: Entity<TextInput>,
    /// What is written cannot be taken, and stands there until it is changed.
    refused: bool,
    /// Leaving the field saves it, as Enter does.
    left: Option<Subscription>,
}

impl GeneralTabView {
    pub(crate) fn new(backend: SettingsBackend, cx: &mut Context<Self>) -> Self {
        backend.subscribe(cx, |this, changed, cx| {
            if changed.intersects(Changed::SETTINGS) {
                this.follow_model(cx);
                cx.notify();
            }
        });
        let changed = cx.weak_entity();
        let submitted = cx.weak_entity();
        let minutes = cx.new(|cx| {
            TextInput::new(cx)
                .on_change(move |_, _, cx| {
                    let _ = changed.update(cx, |this, cx| {
                        this.refused = false;
                        cx.notify();
                    });
                })
                // The input is still at work when it tells of Enter.
                .on_submit(move |_, window, cx| {
                    let submitted = submitted.clone();
                    window.defer(cx, move |_, cx| {
                        let _ = submitted.update(cx, |this, cx| this.save_minutes(cx));
                    });
                })
        });
        let mut this = Self {
            export: Export::None,
            backend,
            minutes,
            refused: false,
            left: None,
        };
        this.follow_model(cx);
        this
    }

    fn general(&self, cx: &App) -> GeneralSettings {
        self.backend.model(cx).core.settings.general.clone()
    }

    /// Shows the minutes as they are saved, unless something else is being written.
    fn follow_model(&mut self, cx: &mut Context<Self>) {
        let general = self.general(cx);
        let keep = self.refused;
        self.minutes.update(cx, |input, cx| {
            let saved = general.auto_idle_minutes.to_string();
            if input.model.disabled == general.auto_idle_enabled {
                input.set_disabled(!general.auto_idle_enabled, cx);
            }
            if !keep && input.text() != saved {
                input.set_text(saved, cx);
            }
        });
    }

    fn save_minutes(&mut self, cx: &mut Context<Self>) {
        let minutes = self.minutes.read(cx).text().trim().parse::<f64>().ok();
        let minutes = minutes.filter(|&minutes| valid_idle_minutes(minutes));
        self.refused = minutes.is_none();
        cx.notify();
        let Some(minutes) = minutes else {
            return;
        };
        let mut general = self.general(cx);
        if general.auto_idle_minutes != minutes as u32 {
            general.auto_idle_minutes = minutes as u32;
            self.backend.act(Action::SetGeneral(general), cx);
        } else {
            // "015" and " 15" are written as they are saved.
            self.follow_model(cx);
        }
    }

    fn switch(
        &self,
        name: &'static str,
        label: &'static str,
        description: &'static str,
        on: bool,
        set: fn(&mut GeneralSettings, bool),
    ) -> AnyElement {
        let backend = self.backend.clone();
        let toggle = Toggle::new(name, on)
            .label(label)
            .description(description)
            .on_change(move |on, _, cx| {
                let mut general = backend.model(cx).core.settings.general.clone();
                set(&mut general, on);
                backend.act(Action::SetGeneral(general), cx);
            });
        named(name, toggle).into_any_element()
    }

    fn export_logs(&mut self, cx: &mut Context<Self>) {
        if self.export == Export::Running {
            return;
        }
        self.export = Export::Running;
        cx.notify();
        let done = match &self.backend {
            SettingsBackend::Live(app) => app.update(cx, |app, cx| app.export_logs(cx)),
            #[cfg(test)]
            SettingsBackend::Test(_) => gpui::Task::ready(Ok(false)),
        };
        cx.spawn(async move |this, cx| {
            let export = match done.await {
                Ok(true) => Export::Done,
                Ok(false) => Export::None,
                Err(reason) => Export::Failed(reason),
            };
            let _ = this.update(cx, |this, cx| {
                this.export = export;
                cx.notify();
            });
        })
        .detach();
    }

    fn render_export(&self, cx: &mut Context<Self>) -> AnyElement {
        let running = self.export == Export::Running;
        let (label, icon) = match self.export {
            Export::Running => ("Exporting…", Icon::Download),
            Export::Done => ("Export Logs", Icon::CircleCheck),
            _ => ("Export Logs", Icon::Download),
        };
        let this = cx.weak_entity();
        let button = Button::new("settings-export-logs", label)
            .icon(icon)
            .disabled(running)
            .on_click(move |_, cx| {
                let _ = this.update(cx, |this, cx| this.export_logs(cx));
            });
        let said = match &self.export {
            Export::Done => Some((
                "settings-logs-exported",
                theme::success(),
                "Debug logs exported.".to_owned(),
            )),
            Export::Failed(reason) => {
                Some(("settings-logs-failed", theme::danger(), reason.clone()))
            }
            _ => None,
        };
        let row = setting_row(
            "Debug Logs",
            Some(
                "Export recent production warnings, errors, and crash details for \
                 troubleshooting."
                    .into(),
            ),
            false,
            named("settings-export-logs", button),
        );
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(row)
            .children(said.map(|(name, color, text)| {
                div()
                    .debug_selector(move || name.to_owned())
                    .text_size(px(theme::TEXT_SM))
                    .text_color(color)
                    .child(text)
            }))
            .into_any_element()
    }

    fn render_minutes(&self, enabled: bool) -> AnyElement {
        let field = named("settings-idle-minutes", self.minutes.clone()).w(px(80.0));
        let refusal = self.refused.then(|| {
            div()
                .debug_selector(|| "settings-idle-refused".to_owned())
                .text_size(px(theme::TEXT_SM))
                .text_color(theme::danger())
                .child(format!(
                    "Enter a whole number from {MIN_IDLE_MINUTES} to {MAX_IDLE_MINUTES}."
                ))
        });
        stacked_row(
            "Idle after (minutes)",
            Some(
                "Time without keyboard or mouse input, or talking unmuted in voice, before \
                 switching from Online to Away. Default: 15 minutes."
                    .into(),
            ),
            !enabled,
            field,
        )
        .children(refusal)
        .into_any_element()
    }
}

impl Render for GeneralTabView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.left.is_none() {
            let focus = self.minutes.focus_handle(cx);
            self.left = Some(cx.on_blur(&focus, window, |this, _, cx| this.save_minutes(cx)));
        }
        let general = self.general(cx);
        let status = [
            self.switch(
                "settings-auto-idle",
                "Auto Idle Status",
                "Set your status to Away when you aren't using your computer. Return to Online \
                 when you become active again. Manually selected statuses are preserved.",
                general.auto_idle_enabled,
                |general, on| general.auto_idle_enabled = on,
            ),
            row_divider().into_any_element(),
            self.render_minutes(general.auto_idle_enabled),
        ];
        let system = [
            self.switch(
                "settings-retain-bounds",
                "Retain Window Size and Position",
                "Reopen the window at the size and place on your desktop where you last closed \
                 it. Turn off to always start at the default size, centered.",
                general.retain_window_bounds,
                |general, on| general.retain_window_bounds = on,
            ),
            row_divider().into_any_element(),
            self.switch(
                "settings-system-awake",
                "Keep System Awake",
                "Stop your computer from going to sleep while Pylon is running, so long calls \
                 and screen shares aren't cut off by the idle timer. Your display can still turn \
                 off on its own schedule. Applies immediately.",
                general.keep_system_awake,
                |general, on| general.keep_system_awake = on,
            ),
        ];
        div()
            .debug_selector(|| "settings-page-general".to_string())
            .w_full()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_4))
            .child(section_card("Status", status))
            .child(section_card("Window and system", system))
            .child(section_card("Diagnostics", [self.render_export(cx)]))
    }
}

#[cfg(test)]
mod tests {
    use pylon_client_state::SettingsTab;

    use super::*;
    use crate::views::test_window::{connected, open};

    #[gpui::test]
    fn the_logs_button_says_how_the_export_went(cx: &mut gpui::TestAppContext) {
        let folder =
            std::env::temp_dir().join(format!("pylon-export-button-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let mut w = open(connected(), cx);
        w.act(Action::OpenSettings(SettingsTab::General));
        let file = folder.join("saved.log");
        for (chosen, said) in [
            (None, None),
            (Some(file.clone()), Some("settings-logs-exported")),
            (
                Some(folder.join("none").join("a.log")),
                Some("settings-logs-failed"),
            ),
        ] {
            w.click("settings-export-logs");
            assert!(w.cx.did_prompt_for_new_path());
            // While it runs neither answer stands there, and another press asks nothing.
            for name in ["settings-logs-exported", "settings-logs-failed"] {
                assert!(!w.shows(name));
            }
            w.click("settings-export-logs");
            w.cx.simulate_new_path_selection(move |_| chosen);
            w.cx.run_until_parked();
            assert!(!w.cx.did_prompt_for_new_path());
            for name in ["settings-logs-exported", "settings-logs-failed"] {
                assert_eq!(w.shows(name), said == Some(name), "{said:?}");
            }
        }
        assert!(file.exists());
        std::fs::remove_file(&file).unwrap();
        std::fs::remove_dir(&folder).unwrap();
    }
}
