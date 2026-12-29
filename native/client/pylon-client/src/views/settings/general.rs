// Settings, General: going away by itself, where the window opens, the system's sleep, and the logs.
//
// Mounted by the settings page (`settings/mod.rs`) while its tab is the chosen one; made once and
// kept as long as the window. Every change sends `Action::SetGeneral`, whole.

use gpui::{
    AnyElement, App, Context, Entity, Focusable, FontWeight, Subscription, Window, div, prelude::*,
    px,
};
use pylon_call_api::GeneralSettings;
use pylon_client_state::{
    Action, Changed, InstallCapability, UpdateStatus, UpdaterAction,
    chat::desk::{MAX_IDLE_MINUTES, MIN_IDLE_MINUTES, valid_idle_minutes},
};
use pylon_ui::{
    Icon, theme,
    widgets::{Button, ButtonSize, ButtonVariant, TextInput, Toggle},
};

use super::{SettingsBackend, row_divider, section_card, setting_row, stacked_row, warning_note};
use crate::views::profile::named;

/// Formats a byte count into a compact human-readable size label.
fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.1} GB", b / GB)
    } else if b >= 10.0 * MB {
        format!("{:.0} MB", b / MB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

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
    confirming_delete_old_data: bool,
    deleting_old_data: bool,
    delete_old_data_error: Option<String>,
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
                if !this
                    .backend
                    .model(cx)
                    .host
                    .migration
                    .can_delete_old_electron_data
                {
                    this.confirming_delete_old_data = false;
                }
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
            confirming_delete_old_data: false,
            deleting_old_data: false,
            delete_old_data_error: None,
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

    fn render_updates(&self, general: &GeneralSettings, cx: &App) -> AnyElement {
        let updater = &self.backend.model(cx).host.updater;
        let current_version = if updater.current_version.is_empty() {
            env!("CARGO_PKG_VERSION")
        } else {
            updater.current_version.as_str()
        };
        let backend = self.backend.clone();

        let (description, controls, extra_row): (String, AnyElement, Option<AnyElement>) =
            match &updater.status {
                UpdateStatus::Idle => {
                    let desc = match &updater.install {
                        InstallCapability::Nix => {
                            "Managed by Nix. Update through your flake.".to_owned()
                        }
                        InstallCapability::ReadOnlyAppImage { reason } => reason.clone(),
                        InstallCapability::AutoInstall | InstallCapability::NotifyOnly => {
                            "Check whether a newer version is available.".to_owned()
                        }
                    };
                    let check_backend = backend.clone();
                    let btn = named(
                        "settings-updater-check",
                        Button::new("settings-updater-check", "Check for Updates")
                            .variant(ButtonVariant::Secondary)
                            .icon(Icon::Refresh)
                            .size(ButtonSize::Sm)
                            .on_click(move |_, cx| {
                                check_backend
                                    .act(Action::Updater(UpdaterAction::CheckForUpdates), cx);
                            }),
                    );
                    (desc, btn.into_any_element(), None)
                }
                UpdateStatus::UpToDate => {
                    let check_backend = backend.clone();
                    let btn = named(
                        "settings-updater-check",
                        Button::new("settings-updater-check", "Check for Updates")
                            .variant(ButtonVariant::Secondary)
                            .icon(Icon::Refresh)
                            .size(ButtonSize::Sm)
                            .on_click(move |_, cx| {
                                check_backend
                                    .act(Action::Updater(UpdaterAction::CheckForUpdates), cx);
                            }),
                    );
                    ("Up to date.".to_owned(), btn.into_any_element(), None)
                }
                UpdateStatus::Checking => {
                    let btn = named(
                        "settings-updater-check",
                        Button::new("settings-updater-check", "Checking…")
                            .variant(ButtonVariant::Secondary)
                            .icon(Icon::Refresh)
                            .size(ButtonSize::Sm)
                            .disabled(true),
                    );
                    (
                        "Checking for updates…".to_owned(),
                        btn.into_any_element(),
                        None,
                    )
                }
                UpdateStatus::Available {
                    version,
                    size,
                    can_install,
                    read_only_reason,
                    ..
                } => {
                    let notes_backend = backend.clone();
                    let view_release = named(
                        "settings-updater-release-notes",
                        Button::new("settings-updater-release-notes", "View Release")
                            .variant(ButtonVariant::Secondary)
                            .icon(Icon::ExternalLink)
                            .size(ButtonSize::Sm)
                            .on_click(move |_, cx| {
                                notes_backend
                                    .act(Action::Updater(UpdaterAction::OpenReleaseNotes), cx);
                            }),
                    );
                    if *can_install {
                        let dl_backend = backend.clone();
                        let label = match size {
                            Some(bytes) => format!("Update ({})", format_bytes(*bytes)),
                            None => "Update".to_owned(),
                        };
                        let update_btn = named(
                            "settings-updater-download",
                            Button::new("settings-updater-download", label)
                                .variant(ButtonVariant::Primary)
                                .icon(Icon::Download)
                                .size(ButtonSize::Sm)
                                .on_click(move |_, cx| {
                                    dl_backend
                                        .act(Action::Updater(UpdaterAction::DownloadUpdate), cx);
                                }),
                        );
                        let buttons = div()
                            .flex()
                            .items_center()
                            .gap(px(theme::SPACE_2))
                            .child(view_release)
                            .child(update_btn);
                        (
                            format!("Version {version} is available."),
                            buttons.into_any_element(),
                            None,
                        )
                    } else {
                        let desc = if let Some(reason) = read_only_reason {
                            format!("Version {version} is available. {reason}")
                        } else if matches!(updater.install, InstallCapability::Nix) {
                            format!(
                                "Version {version} is available. Update through your Nix flake."
                            )
                        } else {
                            format!(
                                "Version {version} is available. Automatic updates are unavailable for this build."
                            )
                        };
                        (desc, view_release.into_any_element(), None)
                    }
                }
                UpdateStatus::UnsupportedSchema { .. } => {
                    let notes_backend = backend.clone();
                    let view_release = named(
                        "settings-updater-release-notes",
                        Button::new("settings-updater-release-notes", "View Release")
                            .variant(ButtonVariant::Secondary)
                            .icon(Icon::ExternalLink)
                            .size(ButtonSize::Sm)
                            .on_click(move |_, cx| {
                                notes_backend
                                    .act(Action::Updater(UpdaterAction::OpenReleaseNotes), cx);
                            }),
                    );
                    (
                        "A newer version of Pylon is available.".to_owned(),
                        view_release.into_any_element(),
                        None,
                    )
                }
                UpdateStatus::Downloading {
                    version,
                    downloaded,
                    total,
                } => {
                    let (frac, readout) = if *total > 0 {
                        let clamped = (*downloaded as f64 / *total as f64).clamp(0.0, 1.0);
                        let pct = (clamped * 100.0).round() as u32;
                        (
                            clamped as f32,
                            format!(
                                "{} / {} ({pct}%)",
                                format_bytes(*downloaded),
                                format_bytes(*total)
                            ),
                        )
                    } else {
                        (0.0, format_bytes(*downloaded))
                    };
                    let readout_el = div()
                        .debug_selector(|| "settings-updater-progress-readout".to_owned())
                        .text_size(px(theme::TEXT_SM))
                        .font_weight(FontWeight::MEDIUM)
                        .font_features(theme::tabular_nums())
                        .text_color(theme::text_2())
                        .child(readout);
                    let bar = div()
                        .debug_selector(|| "settings-updater-progress".to_owned())
                        .w_full()
                        .h(px(6.0))
                        .rounded_full()
                        .bg(theme::well())
                        .overflow_hidden()
                        .child(
                            div()
                                .debug_selector(|| "settings-updater-progress-bar".to_owned())
                                .h_full()
                                .w(gpui::relative(frac))
                                .rounded_full()
                                .bg(theme::primary()),
                        );
                    (
                        format!("Downloading v{version}…"),
                        readout_el.into_any_element(),
                        Some(bar.into_any_element()),
                    )
                }
                UpdateStatus::Downloaded { version, .. } => {
                    let notes_backend = backend.clone();
                    let install_backend = backend.clone();
                    let view_release = named(
                        "settings-updater-release-notes",
                        Button::new("settings-updater-release-notes", "View Release")
                            .variant(ButtonVariant::Secondary)
                            .icon(Icon::ExternalLink)
                            .size(ButtonSize::Sm)
                            .on_click(move |_, cx| {
                                notes_backend
                                    .act(Action::Updater(UpdaterAction::OpenReleaseNotes), cx);
                            }),
                    );
                    let install_btn = named(
                        "settings-updater-install",
                        Button::new("settings-updater-install", "Restart & Install")
                            .variant(ButtonVariant::Primary)
                            .icon(Icon::CircleCheck)
                            .size(ButtonSize::Sm)
                            .on_click(move |_, cx| {
                                install_backend
                                    .act(Action::Updater(UpdaterAction::RestartAndInstall), cx);
                            }),
                    );
                    let buttons = div()
                        .flex()
                        .items_center()
                        .gap(px(theme::SPACE_2))
                        .child(view_release)
                        .child(install_btn);
                    (
                        format!(
                            "Version {version} is ready to install. Restart now, or close Pylon to install it automatically."
                        ),
                        buttons.into_any_element(),
                        None,
                    )
                }
                UpdateStatus::Error { message } => {
                    let check_backend = backend.clone();
                    let retry = named(
                        "settings-updater-check",
                        Button::new("settings-updater-check", "Check Again")
                            .variant(ButtonVariant::Secondary)
                            .icon(Icon::Refresh)
                            .size(ButtonSize::Sm)
                            .on_click(move |_, cx| {
                                check_backend
                                    .act(Action::Updater(UpdaterAction::CheckForUpdates), cx);
                            }),
                    );
                    let err_box = div()
                        .debug_selector(|| "settings-updater-error".to_owned())
                        .w_full()
                        .px(px(theme::SPACE_3))
                        .py(px(theme::SPACE_2))
                        .rounded(px(theme::RADIUS_SM))
                        .bg(theme::danger_tint())
                        .border_1()
                        .border_color(gpui::Hsla::from(theme::danger()).opacity(0.35))
                        .flex()
                        .items_start()
                        .gap(px(theme::SPACE_2))
                        .child(
                            div()
                                .flex_none()
                                .pt(px(1.0))
                                .child(Icon::AlertTriangle.render(px(14.0), theme::danger())),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(theme::TEXT_SM))
                                .text_color(theme::danger())
                                .child(message.clone()),
                        );
                    (
                        "Could not complete the update.".to_owned(),
                        retry.into_any_element(),
                        Some(err_box.into_any_element()),
                    )
                }
            };

        let mut header_group = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_2))
            .child(
                div()
                    .debug_selector(|| "settings-updater-status".to_owned())
                    .w_full()
                    .child(setting_row(
                        format!("Pylon v{current_version}"),
                        Some(description.into()),
                        false,
                        controls,
                    )),
            );
        if let Some(extra) = extra_row {
            header_group = header_group.child(extra);
        }

        let items = [
            header_group.into_any_element(),
            row_divider().into_any_element(),
            self.switch(
                "settings-check-updates-on-launch",
                "Check for updates on launch",
                "Silently check for new Pylon releases when the app starts. Errors during launch checks are not shown.",
                general.check_updates_on_launch,
                |general, on| general.check_updates_on_launch = on,
            ),
        ];

        div()
            .debug_selector(|| "settings-updater-card".to_owned())
            .w_full()
            .child(section_card("Version & Updates", items))
            .into_any_element()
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

    fn delete_old_electron_data(&mut self, cx: &mut Context<Self>) {
        if self.deleting_old_data {
            return;
        }
        match &self.backend {
            SettingsBackend::Live(app) => {
                self.deleting_old_data = true;
                self.delete_old_data_error = None;
                cx.notify();
                let done = app.update(cx, |app, cx| app.delete_old_electron_data(cx));
                cx.spawn(async move |this, cx| {
                    let result = done.await;
                    let _ = this.update(cx, |this, cx| {
                        this.deleting_old_data = false;
                        match result {
                            Ok(()) => {
                                this.confirming_delete_old_data = false;
                                this.delete_old_data_error = None;
                            }
                            Err(err) => {
                                this.delete_old_data_error = Some(err);
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
            }
            #[cfg(test)]
            SettingsBackend::Test(_) => {
                self.confirming_delete_old_data = false;
                self.delete_old_data_error = None;
                self.backend.act(
                    Action::Migration(pylon_client_state::MigrationAction::DeleteOldElectronData),
                    cx,
                );
                cx.notify();
            }
        }
    }

    #[cfg(any(target_os = "windows", test))]
    fn render_launch_on_startup(&self, cx: &App) -> AnyElement {
        let on = self
            .backend
            .model(cx)
            .host
            .launch_on_startup
            .unwrap_or(false);
        let backend = self.backend.clone();
        let toggle = Toggle::new("settings-launch-on-startup", on)
            .label("Launch on Startup")
            .description("Start Pylon automatically when you sign in to Windows.")
            .on_change(move |on, _, cx| {
                backend.act(Action::SetLaunchOnStartup(on), cx);
            });
        named("settings-launch-on-startup", toggle).into_any_element()
    }

    fn render_old_electron_data(&self, cx: &mut Context<Self>) -> AnyElement {
        let old_path = self
            .backend
            .model(cx)
            .host
            .migration
            .old_electron_data_path
            .as_ref()
            .map(|p| p.display().to_string());
        let description = match old_path {
            Some(path) => format!(
                "Removes the old Pylon 0.1 Electron profile ({path}), including any plaintext \
                 servers.json. Switching back to an older Pylon 0.1.x would then start empty."
            ),
            None => "Removes the old Pylon 0.1 Electron profile, including any plaintext \
                     servers.json. Switching back to an older Pylon 0.1.x would then start empty."
                .to_owned(),
        };

        let mut content = div().w_full().flex().flex_col().gap(px(theme::SPACE_3));

        if self.confirming_delete_old_data {
            let deleting = self.deleting_old_data;
            let cancel_this = cx.weak_entity();
            let confirm_this = cx.weak_entity();
            content = content.child(
                div()
                    .debug_selector(|| "settings-delete-old-data-confirm-box".to_owned())
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(theme::SPACE_3))
                    .child(warning_note(
                        "This permanently deletes the old Pylon 0.1 data folder (including \
                             any plaintext servers.json). If you switch back to an older Pylon \
                             0.1.x release, it will start empty.",
                    ))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap(px(theme::SPACE_2))
                            .child(named(
                                "settings-delete-old-data-cancel",
                                Button::new("settings-delete-old-data-cancel", "Cancel")
                                    .variant(ButtonVariant::Secondary)
                                    .size(ButtonSize::Sm)
                                    .disabled(deleting)
                                    .on_click(move |_, cx| {
                                        let _ = cancel_this.update(cx, |this, cx| {
                                            if !this.deleting_old_data {
                                                this.confirming_delete_old_data = false;
                                                this.delete_old_data_error = None;
                                                cx.notify();
                                            }
                                        });
                                    }),
                            ))
                            .child(named(
                                "settings-delete-old-data-confirm",
                                Button::new(
                                    "settings-delete-old-data-confirm",
                                    if deleting {
                                        "Deleting…"
                                    } else {
                                        "Delete permanently"
                                    },
                                )
                                .variant(ButtonVariant::Danger)
                                .size(ButtonSize::Sm)
                                .disabled(deleting)
                                .on_click(move |_, cx| {
                                    let _ = confirm_this.update(cx, |this, cx| {
                                        this.delete_old_electron_data(cx);
                                    });
                                }),
                            )),
                    ),
            );
        } else {
            let ask_this = cx.weak_entity();
            let button = Button::new("settings-delete-old-data", "Delete old data")
                .variant(ButtonVariant::Danger)
                .on_click(move |_, cx| {
                    let _ = ask_this.update(cx, |this, cx| {
                        this.confirming_delete_old_data = true;
                        this.delete_old_data_error = None;
                        cx.notify();
                    });
                });
            content = content.child(setting_row(
                "Delete old Pylon 0.1 data",
                Some(description.into()),
                false,
                named("settings-delete-old-data", button),
            ));
        }

        if let Some(err) = &self.delete_old_data_error {
            content = content.child(
                div()
                    .debug_selector(|| "settings-delete-old-data-error".to_owned())
                    .text_size(px(theme::TEXT_SM))
                    .text_color(theme::danger())
                    .child(err.clone()),
            );
        }

        div()
            .debug_selector(|| "settings-old-electron-data-card".to_owned())
            .w_full()
            .child(section_card(
                "Previous Pylon 0.1 data",
                [content.into_any_element()],
            ))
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
        #[cfg_attr(not(target_os = "windows"), allow(unused_mut))]
        let mut system = vec![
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
        #[cfg(target_os = "windows")]
        {
            system.push(row_divider().into_any_element());
            system.push(self.render_launch_on_startup(cx));
        }
        let show_old_data = self
            .backend
            .model(cx)
            .host
            .migration
            .can_delete_old_electron_data;
        div()
            .debug_selector(|| "settings-page-general".to_string())
            .w_full()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_4))
            .child(self.render_updates(&general, cx))
            .child(section_card("Status", status))
            .child(section_card("Window and system", system))
            .child(section_card("Diagnostics", [self.render_export(cx)]))
            .when(show_old_data, |el| {
                el.child(self.render_old_electron_data(cx))
            })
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
        w.cx.simulate_resize(gpui::size(px(1000.0), px(1600.0)));
        w.cx.run_until_parked();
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

    #[gpui::test]
    fn old_electron_data_card_visibility_confirm_flow_and_error(cx: &mut gpui::TestAppContext) {
        use pylon_client_host::migration::MigrationState;

        let root = std::env::temp_dir().join(format!(
            "pylon-general-old-data-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let data_dir = root.join("native");
        let electron_dir = root.join("electron");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&electron_dir).unwrap();
        std::fs::write(electron_dir.join("servers.json"), "{}").unwrap();
        MigrationState::files_done(electron_dir.clone(), Vec::new(), false, false)
            .save(&data_dir)
            .unwrap();

        // Hidden when `can_delete_old_electron_data` is false.
        let mut w = open(connected(), cx);
        w.act(Action::OpenSettings(SettingsTab::General));
        assert!(!w.shows("settings-old-electron-data-card"));
        assert!(!w.shows("settings-delete-old-data"));

        // Resize tall enough that the entire General tab renders without scrolling.
        w.cx.simulate_resize(gpui::size(px(1000.0), px(1600.0)));
        w.cx.run_until_parked();

        // Visible when `can_delete_old_electron_data` is true (loaded from migration.json).
        w.app.update(w.cx, |app, cx| {
            app.set_data_dir_for_test(data_dir.clone());
            app.init_migration_handoff_with(
                None,
                |_| Err(pylon_client_host::migration::ServersError::NotFound),
                cx,
            );
        });
        w.cx.run_until_parked();
        assert!(w.shows("settings-old-electron-data-card"));
        assert!(w.shows("settings-delete-old-data"));
        assert!(!w.shows("settings-delete-old-data-confirm-box"));

        // First click opens inline confirmation; cancel closes it without deleting.
        w.click("settings-delete-old-data");
        assert!(w.shows("settings-delete-old-data-confirm-box"));
        let card = w.bounds("settings-old-electron-data-card").unwrap();
        let confirm_box = w.bounds("settings-delete-old-data-confirm-box").unwrap();
        assert!(
            confirm_box.right() <= card.right(),
            "confirm box overflowed card: {confirm_box:?} vs {card:?}"
        );
        assert!(electron_dir.exists());
        w.click("settings-delete-old-data-cancel");
        assert!(!w.shows("settings-delete-old-data-confirm-box"));
        assert!(w.shows("settings-delete-old-data"));
        assert!(electron_dir.exists());

        // Confirm deletes the directory and hides the card.
        w.click("settings-delete-old-data");
        w.click("settings-delete-old-data-confirm");
        assert!(!electron_dir.exists());
        assert!(!w.shows("settings-old-electron-data-card"));
        assert!(w.model(|m| !m.host.migration.can_delete_old_electron_data));

        // When deletion fails (recorded path points at native data dir), error is shown inline.
        let mut bad_state = MigrationState::files_done(data_dir.clone(), Vec::new(), false, false);
        bad_state.source_dir = Some(data_dir.clone());
        bad_state.save(&data_dir).unwrap();
        w.app.update(w.cx, |app, cx| {
            app.init_migration_handoff_with(
                None,
                |_| Err(pylon_client_host::migration::ServersError::NotFound),
                cx,
            );
        });
        w.cx.run_until_parked();
        w.click("settings-delete-old-data");
        w.click("settings-delete-old-data-confirm");
        assert!(w.shows("settings-delete-old-data-error"));
        assert!(data_dir.exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[gpui::test]
    fn launch_on_startup_toggle_dispatches_action_with_toggled_value(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::views::settings::SettingsBackend;
        use pylon_client_state::HostChange;

        let host = cx.new(|_| crate::views::settings::tests::TestSettingsHost::for_general_test());
        let host_for_view = host.clone();
        let (view, cx) = cx.add_window_view(move |_window, cx| {
            let tab = cx.new(|cx| GeneralTabView::new(SettingsBackend::Test(host_for_view), cx));
            LaunchStartupHarness { tab }
        });
        cx.run_until_parked();
        host.update(cx, |h, cx| {
            h.push_host(HostChange::LaunchOnStartup(Some(true)), cx);
        });
        cx.run_until_parked();
        let bounds = cx
            .debug_bounds("settings-launch-on-startup")
            .expect("launch on startup toggle");
        cx.simulate_click(bounds.center(), Default::default());
        cx.run_until_parked();
        let actions = host.read_with(cx, |h, _| h.actions.clone());
        assert!(
            actions
                .iter()
                .any(|a| matches!(a, Action::SetLaunchOnStartup(false))),
            "expected SetLaunchOnStartup(false), got {actions:?}"
        );
        let _ = view;
    }

    #[test]
    fn format_bytes_formats_expected_units() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2 KB");
        assert_eq!(format_bytes(4 * 1024 * 1024 + 200_000), "4.2 MB");
        assert_eq!(format_bytes(152 * 1024 * 1024), "152 MB");
        assert_eq!(format_bytes(1_610_612_736), "1.5 GB");
    }

    #[gpui::test]
    fn updater_card_renders_all_states_and_dispatches_actions(cx: &mut gpui::TestAppContext) {
        use crate::views::settings::SettingsBackend;
        use pylon_client_state::{HostChange, UpdaterHost};

        let host = cx.new(|_| crate::views::settings::tests::TestSettingsHost::for_general_test());
        let host_for_view = host.clone();
        let (view, cx) = cx.add_window_view(move |window, cx| {
            window.resize(gpui::size(px(900.0), px(900.0)));
            let tab = cx.new(|cx| GeneralTabView::new(SettingsBackend::Test(host_for_view), cx));
            UpdatesCardHarness { tab }
        });
        cx.run_until_parked();

        let push = |updater: UpdaterHost, cx: &mut gpui::VisualTestContext| {
            host.update(cx, |h, cx| {
                h.push_host(HostChange::Updater(updater), cx);
            });
            cx.run_until_parked();
        };

        // Idle -> Check for Updates dispatches CheckForUpdates.
        push(
            UpdaterHost {
                current_version: "0.2.0".into(),
                install: InstallCapability::AutoInstall,
                status: UpdateStatus::Idle,
                launch_prompt_visible: false,
                apply_error_banner: None,
            },
            cx,
        );
        assert!(cx.debug_bounds("settings-updater-card").is_some());
        let check = cx
            .debug_bounds("settings-updater-check")
            .expect("check btn");
        cx.simulate_click(check.center(), Default::default());
        cx.run_until_parked();
        assert!(host.read_with(cx, |h, _| {
            h.actions
                .iter()
                .any(|a| matches!(a, Action::Updater(UpdaterAction::CheckForUpdates)))
        }));

        // UpToDate shows check button.
        push(
            UpdaterHost {
                current_version: "0.2.0".into(),
                install: InstallCapability::AutoInstall,
                status: UpdateStatus::UpToDate,
                ..Default::default()
            },
            cx,
        );
        assert!(cx.debug_bounds("settings-updater-check").is_some());

        // Checking disables check button.
        host.update(cx, |h, _| h.actions.clear());
        push(
            UpdaterHost {
                current_version: "0.2.0".into(),
                install: InstallCapability::AutoInstall,
                status: UpdateStatus::Checking,
                ..Default::default()
            },
            cx,
        );
        let checking = cx
            .debug_bounds("settings-updater-check")
            .expect("checking btn");
        cx.simulate_click(checking.center(), Default::default());
        cx.run_until_parked();
        assert!(host.read_with(cx, |h, _| h.actions.is_empty()));

        // Available (auto-installable) -> Update + View Release.
        push(
            UpdaterHost {
                current_version: "0.2.0".into(),
                install: InstallCapability::AutoInstall,
                status: UpdateStatus::Available {
                    version: "0.2.1".into(),
                    size: Some(152 * 1024 * 1024),
                    notes_url: "https://github.com/Phloxin/client/releases/tag/v0.2.1".into(),
                    can_install: true,
                    read_only_reason: None,
                },
                ..Default::default()
            },
            cx,
        );
        let dl = cx
            .debug_bounds("settings-updater-download")
            .expect("download btn");
        let notes = cx
            .debug_bounds("settings-updater-release-notes")
            .expect("release notes btn");
        cx.simulate_click(dl.center(), Default::default());
        cx.simulate_click(notes.center(), Default::default());
        cx.run_until_parked();
        assert!(host.read_with(cx, |h, _| {
            h.actions
                .iter()
                .any(|a| matches!(a, Action::Updater(UpdaterAction::DownloadUpdate)))
                && h.actions
                    .iter()
                    .any(|a| matches!(a, Action::Updater(UpdaterAction::OpenReleaseNotes)))
        }));

        // Available (Nix / notify-only) -> View Release only, NO auto-install button.
        push(
            UpdaterHost {
                current_version: "0.2.0".into(),
                install: InstallCapability::Nix,
                status: UpdateStatus::Available {
                    version: "0.2.1".into(),
                    size: None,
                    notes_url: "https://github.com/Phloxin/client/releases/tag/v0.2.1".into(),
                    can_install: false,
                    read_only_reason: None,
                },
                ..Default::default()
            },
            cx,
        );
        assert!(cx.debug_bounds("settings-updater-download").is_none());
        assert!(cx.debug_bounds("settings-updater-release-notes").is_some());

        // Available (read-only AppImage) -> View Release only, NO auto-install button.
        push(
            UpdaterHost {
                current_version: "0.2.0".into(),
                install: InstallCapability::ReadOnlyAppImage {
                    reason: "Folder is read-only.".into(),
                },
                status: UpdateStatus::Available {
                    version: "0.2.1".into(),
                    size: Some(152 * 1024 * 1024),
                    notes_url: "https://github.com/Phloxin/client/releases/tag/v0.2.1".into(),
                    can_install: false,
                    read_only_reason: Some("Folder is read-only.".into()),
                },
                ..Default::default()
            },
            cx,
        );
        assert!(cx.debug_bounds("settings-updater-download").is_none());
        assert!(cx.debug_bounds("settings-updater-release-notes").is_some());

        // UnsupportedSchema -> View Release only.
        push(
            UpdaterHost {
                current_version: "0.2.0".into(),
                install: InstallCapability::AutoInstall,
                status: UpdateStatus::UnsupportedSchema {
                    releases_url: "https://github.com/Phloxin/client/releases".into(),
                },
                ..Default::default()
            },
            cx,
        );
        assert!(cx.debug_bounds("settings-updater-download").is_none());
        assert!(cx.debug_bounds("settings-updater-release-notes").is_some());

        // Downloading -> progress bar proportional to downloaded/total.
        push(
            UpdaterHost {
                current_version: "0.2.0".into(),
                install: InstallCapability::AutoInstall,
                status: UpdateStatus::Downloading {
                    version: "0.2.1".into(),
                    downloaded: 50,
                    total: 100,
                },
                ..Default::default()
            },
            cx,
        );
        let track = cx.debug_bounds("settings-updater-progress").expect("track");
        let bar = cx
            .debug_bounds("settings-updater-progress-bar")
            .expect("bar");
        assert!(
            (bar.size.width / track.size.width - 0.5).abs() < 0.05,
            "bar width {bar:?} vs track {track:?}"
        );
        assert!(
            cx.debug_bounds("settings-updater-progress-readout")
                .is_some()
        );

        // Downloaded -> Restart & Install dispatches RestartAndInstall.
        push(
            UpdaterHost {
                current_version: "0.2.0".into(),
                install: InstallCapability::AutoInstall,
                status: UpdateStatus::Downloaded {
                    version: "0.2.1".into(),
                    notes_url: "https://github.com/Phloxin/client/releases/tag/v0.2.1".into(),
                },
                ..Default::default()
            },
            cx,
        );
        let install = cx
            .debug_bounds("settings-updater-install")
            .expect("install btn");
        cx.simulate_click(install.center(), Default::default());
        cx.run_until_parked();
        assert!(host.read_with(cx, |h, _| {
            h.actions
                .iter()
                .any(|a| matches!(a, Action::Updater(UpdaterAction::RestartAndInstall)))
        }));

        // Error -> inline error box + Check Again dispatches CheckForUpdates.
        host.update(cx, |h, _| h.actions.clear());
        push(
            UpdaterHost {
                current_version: "0.2.0".into(),
                install: InstallCapability::AutoInstall,
                status: UpdateStatus::Error {
                    message: "update server returned HTTP 503".into(),
                },
                ..Default::default()
            },
            cx,
        );
        assert!(cx.debug_bounds("settings-updater-error").is_some());
        let retry = cx
            .debug_bounds("settings-updater-check")
            .expect("retry btn");
        cx.simulate_click(retry.center(), Default::default());
        cx.run_until_parked();
        assert!(host.read_with(cx, |h, _| {
            h.actions
                .iter()
                .any(|a| matches!(a, Action::Updater(UpdaterAction::CheckForUpdates)))
        }));

        // Check for updates on launch toggle updates general.check_updates_on_launch.
        assert!(host.read_with(cx, |h, _| {
            h.model.core.settings.general.check_updates_on_launch
        }));
        let toggle = cx
            .debug_bounds("settings-check-updates-on-launch")
            .expect("launch check toggle");
        cx.simulate_click(toggle.center(), Default::default());
        cx.run_until_parked();
        assert!(host.read_with(cx, |h, _| {
            !h.model.core.settings.general.check_updates_on_launch
        }));

        let _ = view;
    }

    struct UpdatesCardHarness {
        tab: Entity<GeneralTabView>,
    }

    impl Render for UpdatesCardHarness {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let general = self.tab.read(cx).general(cx);
            let el = self.tab.read(cx).render_updates(&general, cx);
            div().w(px(720.0)).p(px(16.0)).child(el)
        }
    }

    struct LaunchStartupHarness {
        tab: Entity<GeneralTabView>,
    }

    impl Render for LaunchStartupHarness {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let el = self.tab.read(cx).render_launch_on_startup(cx);
            div().w(px(600.0)).p(px(16.0)).child(el)
        }
    }
}
