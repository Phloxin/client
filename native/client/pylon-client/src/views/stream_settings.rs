// Live stream retune settings dialog subscribed to `Changed::OVERLAY` (and `Changed::STAGE`
// while open).
//
// Opens when `OpenMenu::StreamSettings` is active and our screen share is live. Exposes frame
// rate (`30` | `60`), resolution (`720p` | `1080p` | `1440p`), optimise (`Detail` | `Motion`),
// and sound (`ShareSound`) controls alongside the restart notice `"Changes restart your stream."`.
// Applying persists changed `VideoSettings` defaults and emits `Action::RetuneShare(ShareOptions)`.

use std::{cell::RefCell, collections::BTreeSet, rc::Rc};

use gpui::{
    AnyElement, App, Context, CursorStyle, Entity, FocusHandle, FontWeight, MouseButton, Window,
    div, prelude::*, px,
};
use pylon_call_api::{
    Listing, Optimize, PreferredCodec, ShareOptions, ShareSound, ShareState, SoundApp,
    VideoSettings,
};
use pylon_client_state::{Action, Changed, ClientModel, OpenMenu};
use pylon_ui::{
    Icon, emoji_text, theme,
    widgets::{
        Button, ButtonSize, ButtonVariant, Modal, SegmentedChoice, SegmentedOption, Select,
        SelectModel, SelectOption,
    },
};

use crate::app::{ClientApp, ModelChanged};

/// Callback dispatching model actions from controller UI interactions.
pub(crate) type ActionSink = Rc<dyn Fn(Action, &mut Window, &mut App)>;

/// Target desktop environment controlling which `ShareSound` choices are offered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StreamPlatform {
    Windows,
    Wayland,
}

impl StreamPlatform {
    pub(crate) const fn current() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else {
            Self::Wayland
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SoundChoice {
    Off,
    SharedApp,
    SystemWithoutPylon,
    System,
    Apps,
}

impl SoundChoice {
    fn id(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::SharedApp => "shared-app",
            Self::SystemWithoutPylon => "system-without-pylon",
            Self::System => "system",
            Self::Apps => "apps",
        }
    }

    fn from_id(id: &str) -> Option<Self> {
        match id {
            "off" => Some(Self::Off),
            "shared-app" => Some(Self::SharedApp),
            "system-without-pylon" => Some(Self::SystemWithoutPylon),
            "system" => Some(Self::System),
            "apps" => Some(Self::Apps),
            _ => None,
        }
    }
}

fn sound_options_for(platform: StreamPlatform) -> Vec<SelectOption> {
    match platform {
        StreamPlatform::Windows => vec![
            SelectOption::new(SoundChoice::SharedApp.id(), "This app"),
            SelectOption::new(SoundChoice::SystemWithoutPylon.id(), "System without Pylon"),
            SelectOption::new(SoundChoice::Off.id(), "Off"),
        ],
        StreamPlatform::Wayland => vec![
            SelectOption::new(SoundChoice::SystemWithoutPylon.id(), "System without Pylon"),
            SelectOption::new(SoundChoice::System.id(), "System"),
            SelectOption::new(SoundChoice::Apps.id(), "Chosen apps"),
            SelectOption::new(SoundChoice::Off.id(), "Off"),
        ],
    }
}

fn snap_fps(fps: u32) -> u32 {
    if fps >= 45 { 60 } else { 30 }
}

fn snap_height(height: u32) -> u32 {
    if height <= 720 {
        720
    } else if height <= 1080 {
        1080
    } else {
        1440
    }
}

fn fps_index(fps: u32) -> usize {
    usize::from(fps >= 45)
}

fn height_index(height: u32) -> usize {
    if height <= 720 {
        0
    } else if height <= 1080 {
        1
    } else {
        2
    }
}

#[derive(Clone, Debug)]
struct StreamSettingsForm {
    fps: u32,
    height: u32,
    optimize: Optimize,
    codec: PreferredCodec,
    sound_choice: SoundChoice,
    selected_sound_apps: BTreeSet<String>,
}

impl Default for StreamSettingsForm {
    fn default() -> Self {
        Self {
            fps: 30,
            height: 1080,
            optimize: Optimize::Motion,
            codec: PreferredCodec::Automatic,
            sound_choice: SoundChoice::SystemWithoutPylon,
            selected_sound_apps: BTreeSet::new(),
        }
    }
}

impl StreamSettingsForm {
    fn init_from_model(&mut self, platform: StreamPlatform, model: &ClientModel) {
        let defaults = &model.core.settings.video;
        self.selected_sound_apps.clear();
        if let ShareState::Live {
            options: Some(opts),
            ..
        } = &model.core.share
        {
            self.fps = snap_fps(opts.fps);
            self.height = snap_height(opts.height);
            self.optimize = opts.optimize;
            self.codec = opts.codec;
            self.sound_choice = match &opts.sound {
                ShareSound::Off => SoundChoice::Off,
                ShareSound::SharedApp => {
                    if platform == StreamPlatform::Windows {
                        SoundChoice::SharedApp
                    } else {
                        SoundChoice::SystemWithoutPylon
                    }
                }
                ShareSound::SystemWithoutPylon => SoundChoice::SystemWithoutPylon,
                ShareSound::System => {
                    if platform == StreamPlatform::Wayland {
                        SoundChoice::System
                    } else {
                        SoundChoice::SystemWithoutPylon
                    }
                }
                ShareSound::Apps(ids) => {
                    self.selected_sound_apps = ids.iter().cloned().collect();
                    if platform == StreamPlatform::Wayland {
                        SoundChoice::Apps
                    } else {
                        SoundChoice::SystemWithoutPylon
                    }
                }
            };
        } else {
            self.fps = snap_fps(defaults.share_fps);
            self.height = snap_height(defaults.share_height);
            self.optimize = if defaults.share_prefer_motion {
                Optimize::Motion
            } else {
                Optimize::Detail
            };
            self.codec = defaults.share_codec;
            self.sound_choice = if defaults.share_sound {
                SoundChoice::SystemWithoutPylon
            } else {
                SoundChoice::Off
            };
        }
    }

    fn build_options(&self, platform: StreamPlatform) -> ShareOptions {
        let sound = match self.sound_choice {
            SoundChoice::Off => ShareSound::Off,
            SoundChoice::SharedApp => {
                if platform == StreamPlatform::Windows {
                    ShareSound::SharedApp
                } else {
                    ShareSound::SystemWithoutPylon
                }
            }
            SoundChoice::SystemWithoutPylon => ShareSound::SystemWithoutPylon,
            SoundChoice::System => {
                if platform == StreamPlatform::Wayland {
                    ShareSound::System
                } else {
                    ShareSound::SystemWithoutPylon
                }
            }
            SoundChoice::Apps => {
                if platform == StreamPlatform::Wayland {
                    ShareSound::Apps(self.selected_sound_apps.iter().cloned().collect())
                } else {
                    ShareSound::SystemWithoutPylon
                }
            }
        };
        ShareOptions {
            fps: self.fps,
            height: self.height,
            optimize: self.optimize,
            codec: self.codec,
            sound,
        }
    }

    fn updated_video_settings(
        base: &VideoSettings,
        options: &ShareOptions,
    ) -> Option<VideoSettings> {
        let mut next = base.clone();
        next.share_fps = options.fps;
        next.share_height = options.height;
        next.share_prefer_motion = options.optimize == Optimize::Motion;
        next.share_codec = options.codec;
        next.share_sound = options.sound != ShareSound::Off;
        (next != *base).then_some(next)
    }
}

#[derive(Clone)]
struct StreamSettingsSnapshot {
    video_settings: VideoSettings,
    sound_apps: Listing<SoundApp>,
}

/// Reusable live-stream settings dialog controller shared by `StreamSettingsView` and GPUI tests.
pub(crate) struct StreamSettingsController {
    platform: StreamPlatform,
    on_action: ActionSink,
    form: Rc<RefCell<StreamSettingsForm>>,
    snapshot: Rc<RefCell<Option<StreamSettingsSnapshot>>>,
    sound_select: Entity<Select>,
    modal: Option<Entity<Modal>>,
    was_open: bool,
    saved_focus: Option<FocusHandle>,
    cancel_focus: FocusHandle,
    apply_focus: FocusHandle,
}

impl StreamSettingsController {
    pub(crate) fn new(platform: StreamPlatform, on_action: ActionSink, cx: &mut App) -> Self {
        let form = Rc::new(RefCell::new(StreamSettingsForm::default()));
        let snapshot = Rc::new(RefCell::new(None));

        let form_for_select = Rc::clone(&form);
        let initial_options = sound_options_for(platform);
        let sound_select = cx.new(move |cx| {
            let model = SelectModel::new(
                initial_options,
                Some(SoundChoice::SystemWithoutPylon.id().to_string()),
            );
            Select::new(model, cx).on_change(move |id, _window, _cx| {
                if let Some(choice) = SoundChoice::from_id(id) {
                    form_for_select.borrow_mut().sound_choice = choice;
                }
            })
        });

        Self {
            platform,
            on_action,
            form,
            snapshot,
            sound_select,
            modal: None,
            was_open: false,
            saved_focus: None,
            cancel_focus: cx.focus_handle().tab_stop(true),
            apply_focus: cx.focus_handle().tab_stop(true),
        }
    }

    pub(crate) fn sync_and_render(
        &mut self,
        model: &ClientModel,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let should_open = matches!(model.ui.open_menu, Some(OpenMenu::StreamSettings))
            && matches!(model.core.share, ShareState::Live { .. });

        if !should_open {
            if self.was_open {
                self.was_open = false;
                *self.snapshot.borrow_mut() = None;
                self.sound_select.update(cx, |s, cx| {
                    s.close(cx);
                });
                let restore = self.saved_focus.take();
                if let Some(modal) = self.modal.take() {
                    let closed = modal.update(cx, |m, cx| m.close(true, window, cx));
                    if !closed && let Some(ref fh) = restore {
                        window.focus(fh, cx);
                    }
                }
            }
            return div().into_any_element();
        }

        let just_opened = !self.was_open;
        if just_opened {
            self.was_open = true;
            self.saved_focus = window.focused(cx);
            self.form.borrow_mut().init_from_model(self.platform, model);
        }

        let desired_sound_id = self.form.borrow().sound_choice.id().to_string();
        self.sound_select.update(cx, |sel, cx| {
            if sel.model.selected_id.as_deref() != Some(desired_sound_id.as_str()) {
                sel.set_selected(Some(desired_sound_id), cx);
            }
        });

        *self.snapshot.borrow_mut() = Some(StreamSettingsSnapshot {
            video_settings: model.core.settings.video.clone(),
            sound_apps: model.core.sound_apps.clone(),
        });

        if just_opened {
            let modal = self.build_modal(cx);
            let return_focus = self.saved_focus.clone();
            modal.update(cx, |m, cx| {
                // Focus the primary Apply button by default (sound select, cancel, apply).
                m.open(2, return_focus, window, cx);
            });
            self.modal = Some(modal);
        }

        match &self.modal {
            Some(modal) => modal.clone().into_any_element(),
            None => div().into_any_element(),
        }
    }

    fn build_modal(&self, cx: &mut App) -> Entity<Modal> {
        let platform = self.platform;
        let form = Rc::clone(&self.form);
        let snapshot = Rc::clone(&self.snapshot);
        let on_action = Rc::clone(&self.on_action);
        let on_cancel = Rc::clone(&self.on_action);
        let sound_select = self.sound_select.clone();
        let cancel_focus = self.cancel_focus.clone();
        let apply_focus = self.apply_focus.clone();
        let sound_focus = sound_select.read(cx).focus_handle.clone();

        cx.new(move |cx| {
            let modal_entity = cx.entity();
            Modal::new("Stream settings", cx)
                .width(px(440.0))
                .focus_ring(vec![sound_focus, cancel_focus.clone(), apply_focus.clone()])
                .body({
                    let snapshot = Rc::clone(&snapshot);
                    let form = Rc::clone(&form);
                    let sound_select = sound_select.clone();
                    let modal_entity = modal_entity.clone();
                    move |_window, _cx| {
                        let Some(snap) = snapshot.borrow().clone() else {
                            return div().into_any_element();
                        };
                        render_stream_settings_body(
                            platform,
                            &snap,
                            &form,
                            &sound_select,
                            &modal_entity,
                        )
                    }
                })
                .footer({
                    let on_cancel = Rc::clone(&on_action);
                    let on_apply = Rc::clone(&on_action);
                    let form_apply = Rc::clone(&form);
                    let snapshot = Rc::clone(&snapshot);
                    let cancel_focus = cancel_focus.clone();
                    let apply_focus = apply_focus.clone();
                    move |_window, _cx| {
                        let on_cancel = Rc::clone(&on_cancel);
                        let on_apply = Rc::clone(&on_apply);
                        let form_apply = Rc::clone(&form_apply);
                        let base_video =
                            snapshot.borrow().as_ref().map(|s| s.video_settings.clone());
                        div()
                            .flex()
                            .justify_end()
                            .gap(px(theme::SPACE_2))
                            .child(
                                div()
                                    .id("stream-settings-cancel-wrap")
                                    .debug_selector(|| "stream-settings-cancel".into())
                                    .child(
                                        Button::new("stream-settings-cancel", "Cancel")
                                            .variant(ButtonVariant::Secondary)
                                            .size(ButtonSize::Md)
                                            .focus_handle(cancel_focus.clone())
                                            .on_click(move |window, cx| {
                                                on_cancel(Action::CloseMenu, window, cx);
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .id("stream-settings-apply-wrap")
                                    .debug_selector(|| "stream-settings-apply".into())
                                    .child(
                                        Button::new("stream-settings-apply", "Apply")
                                            .variant(ButtonVariant::Primary)
                                            .size(ButtonSize::Md)
                                            .focus_handle(apply_focus.clone())
                                            .on_click(move |window, cx| {
                                                let options =
                                                    form_apply.borrow().build_options(platform);
                                                if let Some(ref base) = base_video
                                                    && let Some(next_video) =
                                                        StreamSettingsForm::updated_video_settings(
                                                            base, &options,
                                                        )
                                                {
                                                    on_apply(
                                                        Action::SetVideo(next_video),
                                                        window,
                                                        cx,
                                                    );
                                                }
                                                on_apply(Action::RetuneShare(options), window, cx);
                                                on_apply(Action::CloseMenu, window, cx);
                                            }),
                                    ),
                            )
                            .into_any_element()
                    }
                })
                .on_cancel(move |window, cx| {
                    on_cancel(Action::CloseMenu, window, cx);
                })
        })
    }

    #[cfg(test)]
    pub(crate) fn is_open(&self) -> bool {
        self.was_open
    }
}

#[allow(clippy::too_many_arguments)]
fn render_stream_settings_body(
    platform: StreamPlatform,
    snap: &StreamSettingsSnapshot,
    form: &Rc<RefCell<StreamSettingsForm>>,
    sound_select: &Entity<Select>,
    modal_entity: &Entity<Modal>,
) -> AnyElement {
    let state = form.borrow().clone();

    let form_fps = Rc::clone(form);
    let modal_fps = modal_entity.clone();
    let fps_control = SegmentedChoice::new(
        "stream-settings-fps",
        vec![
            SegmentedOption::new("30", "30"),
            SegmentedOption::new("60", "60"),
        ],
        fps_index(state.fps),
    )
    .on_change(move |_ix, id, _window, cx| {
        if let Ok(fps) = id.parse::<u32>() {
            form_fps.borrow_mut().fps = fps;
            modal_fps.update(cx, |_, cx| cx.notify());
        }
    });

    let form_height = Rc::clone(form);
    let modal_height = modal_entity.clone();
    let height_control = SegmentedChoice::new(
        "stream-settings-height",
        vec![
            SegmentedOption::new("720", "720p"),
            SegmentedOption::new("1080", "1080p"),
            SegmentedOption::new("1440", "1440p"),
        ],
        height_index(state.height),
    )
    .on_change(move |_ix, id, _window, cx| {
        if let Ok(height) = id.parse::<u32>() {
            form_height.borrow_mut().height = height;
            modal_height.update(cx, |_, cx| cx.notify());
        }
    });

    let form_opt = Rc::clone(form);
    let modal_opt = modal_entity.clone();
    let optimize_control = SegmentedChoice::new(
        "stream-settings-optimize",
        vec![
            SegmentedOption::new("detail", "Detail"),
            SegmentedOption::new("motion", "Motion"),
        ],
        usize::from(state.optimize == Optimize::Motion),
    )
    .on_change(move |_ix, id, _window, cx| {
        let next = if id == "detail" {
            Optimize::Detail
        } else {
            Optimize::Motion
        };
        form_opt.borrow_mut().optimize = next;
        modal_opt.update(cx, |_, cx| cx.notify());
    });

    let show_sound_apps =
        platform == StreamPlatform::Wayland && state.sound_choice == SoundChoice::Apps;
    let sound_apps_panel =
        show_sound_apps.then(|| render_sound_apps_panel(&snap.sound_apps, form, modal_entity));

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(theme::SPACE_3))
        .child(
            div()
                .w_full()
                .px(px(theme::SPACE_3))
                .py(px(theme::SPACE_2))
                .rounded(px(theme::RADIUS_MD))
                .bg(theme::well())
                .border_1()
                .border_color(theme::hairline())
                .flex()
                .items_center()
                .gap(px(theme::SPACE_2))
                .child(Icon::AlertTriangle.render(px(14.0), theme::warning()))
                .child(
                    div()
                        .text_size(px(theme::TEXT_SM))
                        .text_color(theme::text_2())
                        .child("Changes restart your stream."),
                ),
        )
        .child(setting_row(
            "Frame rate",
            div()
                .debug_selector(|| "stream-settings-fps".into())
                .child(fps_control)
                .into_any_element(),
        ))
        .child(setting_row(
            "Resolution",
            div()
                .debug_selector(|| "stream-settings-height".into())
                .child(height_control)
                .into_any_element(),
        ))
        .child(setting_row(
            "Optimise",
            div()
                .debug_selector(|| "stream-settings-optimize".into())
                .child(optimize_control)
                .into_any_element(),
        ))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(theme::SPACE_3))
                .child(field_label("AUDIO"))
                .child(
                    div()
                        .w(px(230.0))
                        .debug_selector(|| "stream-settings-sound".into())
                        .child(sound_select.clone()),
                ),
        )
        .children(sound_apps_panel)
        .into_any_element()
}

fn setting_row(label: &'static str, control: AnyElement) -> impl IntoElement {
    div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(theme::SPACE_3))
        .child(field_label(label))
        .child(control)
}

fn field_label(text: &'static str) -> impl IntoElement {
    div()
        .text_size(px(theme::TEXT_XS))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::text_muted())
        .child(text.to_ascii_uppercase())
}

fn render_sound_apps_panel(
    listing: &Listing<SoundApp>,
    form: &Rc<RefCell<StreamSettingsForm>>,
    modal_entity: &Entity<Modal>,
) -> AnyElement {
    let inner = match listing {
        Listing::Loading => div()
            .p(px(theme::SPACE_2))
            .text_size(px(theme::TEXT_SM))
            .text_color(theme::text_3())
            .child("Loading audio apps…")
            .into_any_element(),
        Listing::Failed(msg) => div()
            .p(px(theme::SPACE_2))
            .text_size(px(theme::TEXT_SM))
            .text_color(theme::danger())
            .child(msg.clone())
            .into_any_element(),
        Listing::Ready(apps) if apps.is_empty() => div()
            .p(px(theme::SPACE_2))
            .text_size(px(theme::TEXT_SM))
            .text_color(theme::text_3())
            .child("No audio apps found.")
            .into_any_element(),
        Listing::Ready(apps) => {
            let selected = form.borrow().selected_sound_apps.clone();
            let rows = apps.iter().enumerate().map(|(ix, app)| {
                let checked = selected.contains(&app.id);
                let app_id = app.id.clone();
                let form_click = Rc::clone(form);
                let modal_click = modal_entity.clone();
                div()
                    .id(("stream-settings-app", ix))
                    .w_full()
                    .px(px(theme::SPACE_2))
                    .py(px(5.0))
                    .rounded(px(theme::RADIUS_SM))
                    .bg(if checked {
                        theme::row_joined()
                    } else {
                        gpui::rgba(0x00000000)
                    })
                    .hover(|el| el.bg(theme::row_hover()))
                    .cursor(CursorStyle::PointingHand)
                    .flex()
                    .items_center()
                    .gap(px(theme::SPACE_2))
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        let mut f = form_click.borrow_mut();
                        if !f.selected_sound_apps.remove(&app_id) {
                            f.selected_sound_apps.insert(app_id.clone());
                        }
                        modal_click.update(cx, |_, cx| cx.notify());
                    })
                    .child(
                        div()
                            .size(px(16.0))
                            .flex_none()
                            .rounded(px(4.0))
                            .bg(if checked {
                                theme::primary()
                            } else {
                                theme::canvas()
                            })
                            .border_1()
                            .border_color(if checked {
                                theme::primary()
                            } else {
                                theme::border_light()
                            })
                            .flex()
                            .items_center()
                            .justify_center()
                            .children(
                                checked.then(|| Icon::Check.render(px(12.0), theme::on_primary())),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(theme::TEXT_SM))
                            .text_color(theme::text())
                            .child(emoji_text(app.name.clone())),
                    )
            });

            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .p(px(theme::SPACE_1))
                .children(rows)
                .into_any_element()
        }
    };

    div()
        .id("stream-settings-sound-apps")
        .w_full()
        .max_h(px(120.0))
        .overflow_y_scroll()
        .rounded(px(theme::RADIUS_MD))
        .bg(theme::well())
        .border_1()
        .border_color(theme::hairline())
        .child(inner)
        .into_any_element()
}

pub struct StreamSettingsView {
    app: Entity<ClientApp>,
    controller: StreamSettingsController,
}

impl StreamSettingsView {
    pub fn new(app: Entity<ClientApp>, cx: &mut Context<Self>) -> Self {
        cx.subscribe(&app, |_this, app, ev: &ModelChanged, cx| {
            let menu_open = matches!(
                app.read(cx).model().ui.open_menu,
                Some(OpenMenu::StreamSettings)
            );
            if ev.0.intersects(Changed::OVERLAY) || (menu_open && ev.0.intersects(Changed::STAGE)) {
                cx.notify();
            }
        })
        .detach();

        let app_act = app.clone();
        let on_action: ActionSink = Rc::new(move |action, _window, cx| {
            app_act.update(cx, |app, cx| app.act(action, cx));
        });
        let controller = StreamSettingsController::new(StreamPlatform::current(), on_action, cx);
        Self { app, controller }
    }
}

impl Render for StreamSettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let model = self.app.read(cx).model().clone();
        self.controller.sync_and_render(&model, window, cx)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use gpui::size;
    use pylon_call_api::{
        AccountState, CallPhase, CallState, ChannelId, ChannelInfo, ChannelKind, ClientCommand,
        ClientEvent, ClientId, Directory, EventLink, SinkId,
    };

    use super::*;

    fn seed_live_share_model() -> ClientModel {
        let now = std::time::Instant::now();
        let mut model = ClientModel::new_at(now, 1_700_000_000_000);
        let me = ClientId::from(1);
        let ch = ChannelId::from(100);
        let _ = model.event(
            ClientEvent::Account(AccountState::Online {
                me,
                server: "pylon.example:8443".into(),
                link: EventLink::Connected,
            }),
            now,
        );
        let _ = model.event(
            ClientEvent::Directory(Arc::new(Directory {
                server_name: "Pylon HQ".into(),
                channels: vec![ChannelInfo {
                    id: ch.clone(),
                    name: "General".into(),
                    kind: ChannelKind::Voice,
                    participants: Vec::new(),
                    icon: None,
                }],
                clients: BTreeMap::new(),
                voice: BTreeMap::new(),
                streams: Vec::new(),
            })),
            now,
        );
        let _ = model.event(
            ClientEvent::Call(CallState {
                phase: CallPhase::Connected { channel: ch },
                ..Default::default()
            }),
            now,
        );
        let _ = model.event(
            ClientEvent::Share(ShareState::Live {
                paused: false,
                options: Some(ShareOptions {
                    fps: 30,
                    height: 1080,
                    optimize: Optimize::Motion,
                    codec: PreferredCodec::H264,
                    sound: ShareSound::SystemWithoutPylon,
                }),
                preview: Some(SinkId(1 << 32)),
                codec: "H264".into(),
                hardware: true,
                width: 1920,
                height: 1080,
            }),
            now,
        );
        model
    }

    struct StreamSettingsHarness {
        model: Rc<RefCell<ClientModel>>,
        commands: Rc<RefCell<Vec<ClientCommand>>>,
        controller: StreamSettingsController,
    }

    impl StreamSettingsHarness {
        fn new(platform: StreamPlatform, model: ClientModel, cx: &mut Context<Self>) -> Self {
            let model_rc = Rc::new(RefCell::new(model));
            let commands = Rc::new(RefCell::new(Vec::new()));
            let entity = cx.entity();
            let model_act = Rc::clone(&model_rc);
            let commands_act = Rc::clone(&commands);
            let on_action: ActionSink = Rc::new(move |action, _window, cx| {
                let outcome = model_act
                    .borrow_mut()
                    .act(action, std::time::Instant::now());
                commands_act.borrow_mut().extend(outcome.commands);
                entity.update(cx, |_, cx| cx.notify());
            });
            let controller = StreamSettingsController::new(platform, on_action, cx);
            Self {
                model: model_rc,
                commands,
                controller,
            }
        }
    }

    impl Render for StreamSettingsHarness {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let snap = self.model.borrow().clone();
            div()
                .size_full()
                .child(self.controller.sync_and_render(&snap, window, cx))
        }
    }

    #[gpui::test]
    fn stream_settings_opens_retunes_and_updates_video_defaults(cx: &mut gpui::TestAppContext) {
        let now = std::time::Instant::now();
        let mut model = seed_live_share_model();
        let _ = model.act(Action::OpenMenu(OpenMenu::StreamSettings), now);

        let (view, cx) = cx.add_window_view(|window, cx| {
            window.resize(size(px(1280.0), px(800.0)));
            StreamSettingsHarness::new(StreamPlatform::Wayland, model, cx)
        });
        cx.run_until_parked();
        assert!(view.read_with(cx, |h, _| h.controller.is_open()));

        // Modify FPS, resolution, optimise, and sound, then click Apply.
        view.update(cx, |h, cx| {
            let mut f = h.controller.form.borrow_mut();
            f.fps = 60;
            f.height = 1440;
            f.optimize = Optimize::Detail;
            f.sound_choice = SoundChoice::Off;
            cx.notify();
        });
        cx.run_until_parked();

        let apply_bounds = cx
            .debug_bounds("stream-settings-apply")
            .expect("apply button bounds");
        cx.simulate_click(apply_bounds.center(), Default::default());
        cx.run_until_parked();

        assert!(!view.read_with(cx, |h, _| h.controller.is_open()));
        assert!(view.read_with(cx, |h, _| h.model.borrow().ui.open_menu.is_none()));
        assert!(view.read_with(cx, |h, _| {
            let cmds = h.commands.borrow();
            let saw_set_video = cmds.iter().any(|c| {
                matches!(
                    c,
                    ClientCommand::SetVideo(v)
                        if v.share_fps == 60
                            && v.share_height == 1440
                            && !v.share_prefer_motion
                            && v.share_codec == PreferredCodec::H264
                            && !v.share_sound
                )
            });
            let saw_retune = cmds.iter().any(|c| {
                matches!(
                    c,
                    ClientCommand::RetuneShare(opts)
                        if opts.fps == 60
                            && opts.height == 1440
                            && opts.optimize == Optimize::Detail
                            && opts.codec == PreferredCodec::H264
                            && opts.sound == ShareSound::Off
                )
            });
            saw_set_video && saw_retune
        }));
    }

    #[gpui::test]
    fn stream_settings_closes_on_escape_without_retuning(cx: &mut gpui::TestAppContext) {
        let now = std::time::Instant::now();
        let mut model = seed_live_share_model();
        let _ = model.act(Action::OpenMenu(OpenMenu::StreamSettings), now);

        let (view, cx) = cx.add_window_view(|window, cx| {
            window.resize(size(px(1280.0), px(800.0)));
            StreamSettingsHarness::new(StreamPlatform::Windows, model, cx)
        });
        cx.run_until_parked();
        assert!(view.read_with(cx, |h, _| h.controller.is_open()));

        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(!view.read_with(cx, |h, _| h.controller.is_open()));
        assert!(view.read_with(cx, |h, _| h.commands.borrow().is_empty()));
    }

    #[gpui::test]
    fn stream_settings_closes_when_live_share_stops(cx: &mut gpui::TestAppContext) {
        let now = std::time::Instant::now();
        let mut model = seed_live_share_model();
        let _ = model.act(Action::OpenMenu(OpenMenu::StreamSettings), now);

        let (view, cx) = cx.add_window_view(|window, cx| {
            window.resize(size(px(1280.0), px(800.0)));
            StreamSettingsHarness::new(StreamPlatform::Wayland, model, cx)
        });
        cx.run_until_parked();
        assert!(view.read_with(cx, |h, _| h.controller.is_open()));

        view.update(cx, |h, cx| {
            let _ = h.model.borrow_mut().event(
                ClientEvent::Share(ShareState::Off),
                std::time::Instant::now(),
            );
            cx.notify();
        });
        cx.run_until_parked();
        assert!(!view.read_with(cx, |h, _| h.controller.is_open()));
        assert!(view.read_with(cx, |h, _| h.model.borrow().ui.open_menu.is_none()));
    }
}
