// Silent launch update prompt modal backed by `pylon_ui::widgets::Modal`, subscribed to
// `Changed::OVERLAY`.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use gpui::{
    App, Context, CursorStyle, Entity, FocusHandle, KeyDownEvent, MouseButton, Role, Toggled,
    WeakEntity, Window, div, prelude::*, px,
};
use pylon_client_state::{
    Action, Changed, InstallCapability, UpdateStatus, UpdaterAction, UpdaterHost,
};
use pylon_ui::{
    Icon, theme,
    widgets::{Button, ButtonSize, ButtonVariant, Modal},
};

use crate::app::{ClientApp, ModelChanged};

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

type ActionFn = Rc<dyn Fn(Action, &mut Window, &mut App)>;

/// Comparable snapshot of what the launch update prompt should display.
#[derive(Clone, Debug, PartialEq, Eq)]
enum PromptKind {
    Available {
        version: String,
        size: Option<u64>,
        can_install: bool,
        read_only_reason: Option<String>,
        is_nix: bool,
    },
    Downloaded {
        version: String,
    },
    UnsupportedSchema,
}

impl PromptKind {
    fn from_host(updater: &UpdaterHost) -> Option<Self> {
        if !updater.launch_prompt_visible {
            return None;
        }
        match &updater.status {
            UpdateStatus::Available {
                version,
                size,
                can_install,
                read_only_reason,
                ..
            } => Some(Self::Available {
                version: version.clone(),
                size: *size,
                can_install: *can_install,
                read_only_reason: read_only_reason.clone(),
                is_nix: matches!(updater.install, InstallCapability::Nix),
            }),
            UpdateStatus::Downloaded { version, .. } => Some(Self::Downloaded {
                version: version.clone(),
            }),
            UpdateStatus::UnsupportedSchema { .. } => Some(Self::UnsupportedSchema),
            _ => None,
        }
    }

    fn title(&self) -> String {
        match self {
            Self::Available { version, .. } | Self::Downloaded { version } => {
                format!("Version {version} Available")
            }
            Self::UnsupportedSchema => "Update Available".to_owned(),
        }
    }

    fn message(&self) -> String {
        match self {
            Self::Available {
                version,
                size,
                can_install: true,
                ..
            } => match size {
                Some(bytes) => format!(
                    "Pylon v{version} is available ({}). Would you like to update now?",
                    format_bytes(*bytes)
                ),
                None => format!("Pylon v{version} is available. Would you like to update now?"),
            },
            Self::Available {
                version,
                can_install: false,
                read_only_reason: Some(reason),
                ..
            } => format!("Pylon v{version} is available. {reason}"),
            Self::Available {
                version,
                can_install: false,
                is_nix: true,
                ..
            } => format!(
                "Pylon v{version} is available. This build is managed by Nix — update through your flake."
            ),
            Self::Available {
                version,
                can_install: false,
                ..
            } => format!(
                "Pylon v{version} is available. Automatic installation is not available for this build."
            ),
            Self::Downloaded { version } => format!(
                "Pylon v{version} has downloaded and is ready to install. Restart now, or close Pylon to install it automatically."
            ),
            Self::UnsupportedSchema => {
                "A newer version of Pylon is available. Visit the releases page to download it."
                    .to_owned()
            }
        }
    }

    fn shows_release_notes_link(&self) -> bool {
        matches!(
            self,
            Self::Available {
                can_install: true,
                ..
            } | Self::Downloaded { .. }
        )
    }
}

pub struct UpdatePromptView {
    app: Entity<ClientApp>,
    modal: Option<Entity<Modal>>,
    shown_prompt: Option<PromptKind>,
    dont_show_again: Rc<Cell<bool>>,
    saved_focus: Option<FocusHandle>,
}

impl UpdatePromptView {
    pub fn new(app: Entity<ClientApp>, cx: &mut Context<Self>) -> Self {
        cx.subscribe(&app, |_this, _app, ev: &ModelChanged, cx| {
            if ev.0.intersects(Changed::OVERLAY) {
                cx.notify();
            }
        })
        .detach();

        Self {
            app,
            modal: None,
            shown_prompt: None,
            dont_show_again: Rc::new(Cell::new(false)),
            saved_focus: None,
        }
    }

    fn sync_modal(
        &mut self,
        prompt: Option<PromptKind>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.shown_prompt == prompt {
            return;
        }
        let was_open = self.shown_prompt.is_some();
        let prev_modal = self.modal.take();
        self.shown_prompt = prompt.clone();

        match prompt {
            Some(kind) => {
                let return_focus = if was_open {
                    self.saved_focus.clone()
                } else {
                    self.dont_show_again = Rc::new(Cell::new(false));
                    let focused = window.focused(cx);
                    self.saved_focus = focused.clone();
                    focused
                };
                if let Some(old) = prev_modal {
                    old.update(cx, |m, cx| {
                        m.close(false, window, cx);
                    });
                }
                let app = self.app.clone();
                let on_action: ActionFn = Rc::new(move |action, _window, cx| {
                    app.update(cx, |app, cx| app.act(action, cx));
                });
                let modal = open_update_prompt_modal(
                    kind,
                    self.dont_show_again.clone(),
                    return_focus,
                    on_action,
                    window,
                    cx,
                );
                self.modal = Some(modal);
            }
            None => {
                let restore = self.saved_focus.take();
                if let Some(old) = prev_modal {
                    let closed = old.update(cx, |m, cx| m.close(true, window, cx));
                    if !closed && let Some(ref fh) = restore {
                        window.focus(fh, cx);
                    }
                }
            }
        }
    }
}

fn open_update_prompt_modal<V: 'static>(
    kind: PromptKind,
    dont_show: Rc<Cell<bool>>,
    return_focus: Option<FocusHandle>,
    on_action: ActionFn,
    window: &mut Window,
    cx: &mut Context<V>,
) -> Entity<Modal> {
    let not_now_focus = cx.focus_handle();
    let primary_focus = cx.focus_handle();
    let checkbox_focus = cx.focus_handle().tab_stop(true);
    let modal_slot: Rc<RefCell<Option<WeakEntity<Modal>>>> = Rc::new(RefCell::new(None));

    let title = kind.title();
    let message = kind.message();
    let shows_link = kind.shows_release_notes_link();

    let dont_show_body = dont_show.clone();
    let dont_show_cancel = dont_show.clone();
    let dont_show_footer = dont_show;
    let checkbox_focus_body = checkbox_focus.clone();
    let not_now_focus_footer = not_now_focus.clone();
    let primary_focus_footer = primary_focus.clone();
    let on_link = on_action.clone();
    let on_footer = on_action.clone();
    let on_cancel = on_action;
    let modal_slot_body = modal_slot.clone();
    let kind_footer = kind;

    let modal = cx.new(|cx| {
        Modal::new(title, cx)
            .width(px(theme::DIALOG_WIDTH))
            .focus_ring(vec![not_now_focus, primary_focus, checkbox_focus])
            .body(move |_window, _cx| {
                let checked = dont_show_body.get();
                let on_link = on_link.clone();
                let toggle_click = {
                    let dont_show = dont_show_body.clone();
                    let slot = modal_slot_body.clone();
                    move |cx: &mut App| {
                        dont_show.set(!dont_show.get());
                        if let Some(weak) = slot.borrow().as_ref() {
                            let _ = weak.update(cx, |_, cx| cx.notify());
                        }
                    }
                };
                let toggle_key = toggle_click.clone();

                let mut body = div()
                    .debug_selector(|| "update-prompt-body".into())
                    .flex()
                    .flex_col()
                    .gap(px(theme::SPACE_3))
                    .child(
                        div()
                            .text_size(px(theme::TEXT_MD))
                            .line_height(theme::line_height_for(theme::TEXT_MD, 1.5))
                            .text_color(theme::text_2())
                            .child(message.clone()),
                    );

                if shows_link {
                    body = body.child(
                        div()
                            .id("update-prompt-release-notes")
                            .debug_selector(|| "update-prompt-release-notes".into())
                            .self_start()
                            .cursor(CursorStyle::PointingHand)
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .text_size(px(theme::TEXT_SM))
                            .text_color(theme::primary())
                            .hover(|s| s.opacity(0.85))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .on_click(move |_, window, cx| {
                                on_link(
                                    Action::Updater(UpdaterAction::OpenReleaseNotes),
                                    window,
                                    cx,
                                );
                            })
                            .child(Icon::ExternalLink.render(px(14.0), theme::primary()))
                            .child("View Release Notes"),
                    );
                }

                body.child(
                    div()
                        .id("update-prompt-dont-show")
                        .debug_selector(|| "update-prompt-dont-show".into())
                        .role(Role::CheckBox)
                        .aria_label("Don't show me again")
                        .aria_toggled(if checked {
                            Toggled::True
                        } else {
                            Toggled::False
                        })
                        .track_focus(&checkbox_focus_body)
                        .self_start()
                        .py(px(2.0))
                        .pr(px(4.0))
                        .rounded(px(theme::RADIUS_SM))
                        .border_1()
                        .border_color(gpui::transparent_black())
                        .focus_visible(|s| s.border_color(theme::focus_ring()))
                        .cursor(CursorStyle::PointingHand)
                        .flex()
                        .items_center()
                        .gap(px(theme::SPACE_2))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(move |_, _, cx| {
                            toggle_click(cx);
                        })
                        .on_key_down(move |ev: &KeyDownEvent, _, cx| {
                            if matches!(ev.keystroke.key.as_str(), "space" | " " | "enter") {
                                cx.stop_propagation();
                                toggle_key(cx);
                            }
                        })
                        .child(
                            div()
                                .debug_selector(move || {
                                    if checked {
                                        "update-prompt-dont-show-checked".into()
                                    } else {
                                        "update-prompt-dont-show-unchecked".into()
                                    }
                                })
                                .size(px(16.0))
                                .flex_none()
                                .rounded(px(theme::RADIUS_SM))
                                .border_1()
                                .border_color(if checked {
                                    theme::primary()
                                } else {
                                    theme::border_light()
                                })
                                .bg(if checked {
                                    theme::primary()
                                } else {
                                    theme::well()
                                })
                                .flex()
                                .items_center()
                                .justify_center()
                                .when(checked, |el| {
                                    el.child(Icon::Check.render(px(12.0), theme::on_primary()))
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(theme::TEXT_SM))
                                .text_color(theme::text_2())
                                .child("Don't show me again"),
                        ),
                )
                .into_any_element()
            })
            .footer(move |_window, _cx| {
                let on_not_now = on_footer.clone();
                let on_primary = on_footer.clone();
                let dont_show_not_now = dont_show_footer.clone();
                let dont_show_primary = dont_show_footer.clone();

                let primary_btn = match &kind_footer {
                    PromptKind::Available {
                        can_install: true, ..
                    } => div()
                        .id("update-prompt-update-wrap")
                        .debug_selector(|| "update-prompt-update".into())
                        .child(
                            Button::new("update-prompt-update", "Update")
                                .variant(ButtonVariant::Primary)
                                .icon(Icon::Download)
                                .size(ButtonSize::Md)
                                .focus_handle(primary_focus_footer.clone())
                                .on_click(move |window, cx| {
                                    on_primary(
                                        Action::Updater(UpdaterAction::DownloadUpdate),
                                        window,
                                        cx,
                                    );
                                }),
                        ),
                    PromptKind::Downloaded { .. } => div()
                        .id("update-prompt-install-wrap")
                        .debug_selector(|| "update-prompt-install".into())
                        .child(
                            Button::new("update-prompt-install", "Restart & Install")
                                .variant(ButtonVariant::Primary)
                                .icon(Icon::CircleCheck)
                                .size(ButtonSize::Md)
                                .focus_handle(primary_focus_footer.clone())
                                .on_click(move |window, cx| {
                                    on_primary(
                                        Action::Updater(UpdaterAction::RestartAndInstall),
                                        window,
                                        cx,
                                    );
                                }),
                        ),
                    PromptKind::Available {
                        can_install: false, ..
                    }
                    | PromptKind::UnsupportedSchema => div()
                        .id("update-prompt-view-release-wrap")
                        .debug_selector(|| "update-prompt-view-release".into())
                        .child(
                            Button::new("update-prompt-view-release", "View Release")
                                .variant(ButtonVariant::Primary)
                                .icon(Icon::ExternalLink)
                                .size(ButtonSize::Md)
                                .focus_handle(primary_focus_footer.clone())
                                .on_click(move |window, cx| {
                                    on_primary(
                                        Action::Updater(UpdaterAction::OpenReleaseNotes),
                                        window,
                                        cx,
                                    );
                                    on_primary(
                                        Action::Updater(UpdaterAction::DismissLaunchPrompt {
                                            dont_show_again: dont_show_primary.get(),
                                        }),
                                        window,
                                        cx,
                                    );
                                }),
                        ),
                };

                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(theme::SPACE_2))
                    .child(
                        div()
                            .id("update-prompt-not-now-wrap")
                            .debug_selector(|| "update-prompt-not-now".into())
                            .child(
                                Button::new("update-prompt-not-now", "Not now")
                                    .variant(ButtonVariant::Secondary)
                                    .size(ButtonSize::Md)
                                    .focus_handle(not_now_focus_footer.clone())
                                    .on_click(move |window, cx| {
                                        on_not_now(
                                            Action::Updater(UpdaterAction::DismissLaunchPrompt {
                                                dont_show_again: dont_show_not_now.get(),
                                            }),
                                            window,
                                            cx,
                                        );
                                    }),
                            ),
                    )
                    .child(primary_btn)
                    .into_any_element()
            })
            .on_cancel(move |window, cx| {
                on_cancel(
                    Action::Updater(UpdaterAction::DismissLaunchPrompt {
                        dont_show_again: dont_show_cancel.get(),
                    }),
                    window,
                    cx,
                );
            })
    });

    *modal_slot.borrow_mut() = Some(modal.downgrade());
    modal.update(cx, |m, cx| {
        m.open(0, return_focus, window, cx);
    });
    modal
}

impl Render for UpdatePromptView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let prompt = PromptKind::from_host(&self.app.read(cx).model().host.updater);
        self.sync_modal(prompt, window, cx);
        match &self.modal {
            Some(modal) => modal.clone().into_any_element(),
            None => div().into_any_element(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use pylon_client_state::{HostChange, InstallCapability, UpdateStatus};

    use super::*;
    use crate::views::test_window::{connected, open_sized};

    fn available_host(
        can_install: bool,
        read_only_reason: Option<&str>,
        is_nix: bool,
    ) -> UpdaterHost {
        UpdaterHost {
            current_version: "0.2.0".into(),
            install: if is_nix {
                InstallCapability::Nix
            } else if read_only_reason.is_some() {
                InstallCapability::ReadOnlyAppImage {
                    reason: read_only_reason.unwrap().into(),
                }
            } else if can_install {
                InstallCapability::AutoInstall
            } else {
                InstallCapability::NotifyOnly
            },
            status: UpdateStatus::Available {
                version: "0.2.1".into(),
                size: can_install.then_some(159_383_552),
                notes_url: "https://github.com/Phloxin/client/releases/tag/v0.2.1".into(),
                can_install,
                read_only_reason: read_only_reason.map(str::to_owned),
            },
            launch_prompt_visible: true,
            apply_error_banner: None,
        }
    }

    #[gpui::test]
    fn launch_prompt_not_now_respects_dont_show_again_checkbox(cx: &mut gpui::TestAppContext) {
        let mut model = connected();
        let _ = model.host(
            HostChange::Updater(available_host(true, None, false)),
            Instant::now(),
        );
        let mut w = open_sized(model, 1000.0, 700.0, cx);

        assert!(w.shows("update-prompt-body"));
        assert!(w.shows("update-prompt-update"));
        assert!(w.shows("update-prompt-release-notes"));
        assert!(w.shows("update-prompt-dont-show-unchecked"));
        assert!(w.model(|m| m.core.settings.general.check_updates_on_launch));

        // Dismiss with checkbox unchecked -> keeps check_updates_on_launch enabled.
        w.click("update-prompt-not-now");
        assert!(!w.shows("update-prompt-body"));
        assert!(w.model(|m| !m.host.updater.launch_prompt_visible));
        assert!(w.model(|m| m.core.settings.general.check_updates_on_launch));

        // Reopen prompt, check "Don't show me again", click Not now -> disables launch check.
        w.app.update(w.cx, |app, cx| {
            app.host(HostChange::Updater(available_host(true, None, false)), cx);
        });
        w.cx.run_until_parked();
        assert!(w.shows("update-prompt-dont-show-unchecked"));

        w.click("update-prompt-dont-show");
        assert!(w.shows("update-prompt-dont-show-checked"));
        w.click("update-prompt-not-now");
        assert!(!w.shows("update-prompt-body"));
        assert!(w.model(|m| !m.host.updater.launch_prompt_visible));
        assert!(w.model(|m| !m.core.settings.general.check_updates_on_launch));
    }

    #[gpui::test]
    fn launch_prompt_primary_actions_match_update_status(cx: &mut gpui::TestAppContext) {
        use std::cell::RefCell;

        struct PromptHarness {
            modal: Entity<Modal>,
        }

        impl Render for PromptHarness {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                div().size_full().child(self.modal.clone())
            }
        }

        let cases = [
            (
                PromptKind::Available {
                    version: "0.2.1".into(),
                    size: Some(159_383_552),
                    can_install: true,
                    read_only_reason: None,
                    is_nix: false,
                },
                "update-prompt-update",
                true,
                vec![UpdaterAction::DownloadUpdate],
            ),
            (
                PromptKind::Downloaded {
                    version: "0.2.1".into(),
                },
                "update-prompt-install",
                true,
                vec![UpdaterAction::RestartAndInstall],
            ),
            (
                PromptKind::Available {
                    version: "0.2.1".into(),
                    size: None,
                    can_install: false,
                    read_only_reason: None,
                    is_nix: true,
                },
                "update-prompt-view-release",
                false,
                vec![
                    UpdaterAction::OpenReleaseNotes,
                    UpdaterAction::DismissLaunchPrompt {
                        dont_show_again: false,
                    },
                ],
            ),
            (
                PromptKind::Available {
                    version: "0.2.1".into(),
                    size: Some(159_383_552),
                    can_install: false,
                    read_only_reason: Some("AppImage directory is not writable.".into()),
                    is_nix: false,
                },
                "update-prompt-view-release",
                false,
                vec![
                    UpdaterAction::OpenReleaseNotes,
                    UpdaterAction::DismissLaunchPrompt {
                        dont_show_again: false,
                    },
                ],
            ),
            (
                PromptKind::UnsupportedSchema,
                "update-prompt-view-release",
                false,
                vec![
                    UpdaterAction::OpenReleaseNotes,
                    UpdaterAction::DismissLaunchPrompt {
                        dont_show_again: false,
                    },
                ],
            ),
        ];

        for (kind, primary_selector, expects_link, expected_actions) in cases {
            let actions = Rc::new(RefCell::new(Vec::new()));
            let recorded = actions.clone();
            let dont_show = Rc::new(Cell::new(false));
            let (_, cx) = cx.add_window_view(move |window, cx| {
                window.resize(gpui::size(px(1000.0), px(700.0)));
                let on_action: ActionFn = Rc::new(move |act, _, _| {
                    recorded.borrow_mut().push(act);
                });
                let modal =
                    open_update_prompt_modal(kind.clone(), dont_show, None, on_action, window, cx);
                PromptHarness { modal }
            });
            cx.run_until_parked();

            assert_eq!(
                cx.debug_bounds("update-prompt-release-notes").is_some(),
                expects_link,
                "release notes link mismatch for {primary_selector}"
            );
            let primary = cx
                .debug_bounds(primary_selector)
                .expect("primary button bounds");
            cx.simulate_click(primary.center(), Default::default());
            cx.run_until_parked();
            let got: Vec<UpdaterAction> = actions
                .borrow()
                .iter()
                .map(|a| match a {
                    Action::Updater(u) => u.clone(),
                    other => panic!("unexpected action: {other:?}"),
                })
                .collect();
            assert_eq!(got, expected_actions);
        }

        // Also verify mounted UpdatePromptView dismisses on DownloadUpdate.
        let mut model = connected();
        let _ = model.host(
            HostChange::Updater(available_host(true, None, false)),
            Instant::now(),
        );
        let mut w = open_sized(model, 1000.0, 700.0, cx);
        assert!(w.shows("update-prompt-update"));
        w.click("update-prompt-update");
        assert!(!w.shows("update-prompt-body"));
        assert!(w.model(|m| !m.host.updater.launch_prompt_visible));
    }

    #[gpui::test]
    fn launch_prompt_escape_dismisses_modal_and_keeps_setting(cx: &mut gpui::TestAppContext) {
        let mut model = connected();
        let _ = model.host(
            HostChange::Updater(available_host(true, None, false)),
            Instant::now(),
        );
        let mut w = open_sized(model, 1000.0, 700.0, cx);
        assert!(w.shows("update-prompt-body"));
        w.cx.simulate_keystrokes("escape");
        w.cx.run_until_parked();
        assert!(!w.shows("update-prompt-body"));
        assert!(w.model(|m| !m.host.updater.launch_prompt_visible));
        assert!(w.model(|m| m.core.settings.general.check_updates_on_launch));
    }

    fn test_manifest(version: &str) -> pylon_client_host::updater::UpdateManifest {
        use pylon_client_host::updater::{ReleaseFile, ReleaseFiles, UpdateManifest, Version};

        let file = ReleaseFile {
            url: format!(
                "https://github.com/Phloxin/client/releases/download/v{version}/pylon_{version}_amd64.deb"
            ),
            sha256: "a".repeat(64),
            size: 12_345,
        };
        UpdateManifest {
            schema: 1,
            version: Version::parse(version).unwrap(),
            notes_url: format!("https://github.com/Phloxin/client/releases/tag/v{version}"),
            files: ReleaseFiles {
                windows: Some(file.clone()),
                appimage: Some(file.clone()),
                deb: Some(file),
            },
        }
    }

    fn temp_data_dir(label: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pylon-update-prompt-{}-{label}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[gpui::test]
    fn launch_prompt_update_download_reopens_for_restart_or_install_on_quit(
        cx: &mut gpui::TestAppContext,
    ) {
        use pylon_client_host::{
            exit::APPLY_UPDATE_EXIT_CODE,
            updater::{InstallKind, PendingInstallKind, consume_pending_update, updates_dir},
        };

        // 1. Launch Prompt -> Update -> Downloaded -> Restart & Install stages restart: true.
        let data_dir_restart = temp_data_dir("restart-flow");
        let up_restart = updates_dir(&data_dir_restart);
        std::fs::create_dir_all(&up_restart).unwrap();
        let installer_restart = up_restart.join("pylon_0.2.1_amd64.deb");
        std::fs::write(&installer_restart, b"deb-bytes").unwrap();

        let mut w = open_sized(connected(), 1000.0, 700.0, cx);
        w.app.update(w.cx, |app, cx| {
            app.set_data_dir_for_test(data_dir_restart.clone());
            app.set_available_update_for_test(InstallKind::Deb, test_manifest("0.2.1"), true, cx);
        });
        w.cx.run_until_parked();

        assert!(w.shows("update-prompt-body"));
        assert!(w.shows("update-prompt-update"));
        w.click("update-prompt-update");
        assert!(!w.shows("update-prompt-body"));
        assert!(w.model(|m| matches!(
            &m.host.updater.status,
            UpdateStatus::Downloading { version, .. } if version == "0.2.1"
        )));

        w.app.update(w.cx, |app, cx| {
            app.deliver_download_finished_for_test(Ok(installer_restart.clone()), cx);
        });
        w.cx.run_until_parked();

        assert!(w.shows("update-prompt-body"));
        assert!(w.shows("update-prompt-install"));
        assert!(w.shows("update-prompt-not-now"));
        assert!(w.model(|m| m.host.updater.launch_prompt_visible));

        w.click("update-prompt-install");
        assert!(!w.shows("update-prompt-body"));
        assert_eq!(
            w.app.read_with(w.cx, |a, _| a.exit_code_for_test()),
            APPLY_UPDATE_EXIT_CODE as u8
        );
        let pending = consume_pending_update(&data_dir_restart).unwrap().unwrap();
        assert!(pending.restart);
        assert_eq!(pending.install_kind, PendingInstallKind::Deb);
        let _ = std::fs::remove_dir_all(&data_dir_restart);

        // 2. Launch Prompt -> Update -> Downloaded -> Not now leaves update ready for install on quit.
        let data_dir_quit = temp_data_dir("quit-flow");
        let up_quit = updates_dir(&data_dir_quit);
        std::fs::create_dir_all(&up_quit).unwrap();
        let installer_quit = up_quit.join("pylon_0.2.1_amd64.deb");
        std::fs::write(&installer_quit, b"deb-bytes").unwrap();

        let mut w = open_sized(connected(), 1000.0, 700.0, cx);
        w.app.update(w.cx, |app, cx| {
            app.set_data_dir_for_test(data_dir_quit.clone());
            app.set_available_update_for_test(InstallKind::Deb, test_manifest("0.2.1"), true, cx);
        });
        w.cx.run_until_parked();

        w.click("update-prompt-update");
        w.app.update(w.cx, |app, cx| {
            app.deliver_download_finished_for_test(Ok(installer_quit.clone()), cx);
        });
        w.cx.run_until_parked();
        assert!(w.shows("update-prompt-install"));

        w.click("update-prompt-not-now");
        assert!(!w.shows("update-prompt-body"));
        assert!(w.model(|m| matches!(
            &m.host.updater.status,
            UpdateStatus::Downloaded { version, .. } if version == "0.2.1"
        )));

        w.app.update(w.cx, |app, cx| {
            let _ = app.begin_quit(cx);
        });
        assert_eq!(
            w.app.read_with(w.cx, |a, _| a.exit_code_for_test()),
            APPLY_UPDATE_EXIT_CODE as u8
        );
        let pending_quit = consume_pending_update(&data_dir_quit).unwrap().unwrap();
        assert!(!pending_quit.restart);
        let _ = std::fs::remove_dir_all(&data_dir_quit);
    }

    #[gpui::test]
    fn launch_prompt_download_failure_surfaces_error_banner_while_general_settings_stays_inline(
        cx: &mut gpui::TestAppContext,
    ) {
        use pylon_client_host::updater::{InstallKind, UpdateError};
        use pylon_client_state::SettingsTab;

        // 1. Download initiated from launch prompt failing shows the dismissible error banner.
        let mut w = open_sized(connected(), 1000.0, 700.0, cx);
        w.app.update(w.cx, |app, cx| {
            app.set_available_update_for_test(InstallKind::Deb, test_manifest("0.2.1"), true, cx);
        });
        w.cx.run_until_parked();

        w.click("update-prompt-update");
        w.app.update(w.cx, |app, cx| {
            app.deliver_download_finished_for_test(
                Err(UpdateError::Http("connection reset".into())),
                cx,
            );
        });
        w.cx.run_until_parked();

        assert!(!w.shows("update-prompt-body"));
        assert!(w.shows("updater-apply-error-banner"));
        assert!(w.model(|m| matches!(&m.host.updater.status, UpdateStatus::Error { .. })));
        w.click("updater-apply-error-dismiss");
        assert!(!w.shows("updater-apply-error-banner"));

        // 2. Download initiated from Settings -> General while staying on that tab does not pop the
        //    launch modal on completion or the global error banner on failure.
        let mut w = open_sized(connected(), 1000.0, 1600.0, cx);
        w.act(Action::OpenSettings(SettingsTab::General));
        w.app.update(w.cx, |app, cx| {
            app.set_available_update_for_test(InstallKind::Deb, test_manifest("0.2.1"), false, cx);
        });
        w.cx.run_until_parked();

        w.act(Action::Updater(UpdaterAction::DownloadUpdate));
        w.app.update(w.cx, |app, cx| {
            app.deliver_download_finished_for_test(
                Ok(std::path::PathBuf::from("/tmp/pylon_0.2.1_amd64.deb")),
                cx,
            );
        });
        w.cx.run_until_parked();
        assert!(!w.shows("update-prompt-body"));
        assert!(w.model(|m| !m.host.updater.launch_prompt_visible));

        w.app.update(w.cx, |app, cx| {
            app.set_available_update_for_test(InstallKind::Deb, test_manifest("0.2.1"), false, cx);
        });
        w.cx.run_until_parked();
        w.act(Action::Updater(UpdaterAction::DownloadUpdate));
        w.app.update(w.cx, |app, cx| {
            app.deliver_download_finished_for_test(Err(UpdateError::Http("timeout".into())), cx);
        });
        w.cx.run_until_parked();
        assert!(!w.shows("updater-apply-error-banner"));
        assert!(w.model(|m| m.host.updater.apply_error_banner.is_none()));
    }
}
