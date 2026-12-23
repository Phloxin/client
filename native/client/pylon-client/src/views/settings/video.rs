// Video tab: camera selection, share defaults, bitrate limit, and software decoding.

use gpui::{Context, Entity, SharedString, Window, div, prelude::*, px};
use pylon_call_api::{DeviceEntry, PreferredCodec};
use pylon_client_state::{Action, Changed};
use pylon_ui::{
    theme,
    widgets::{SegmentedChoice, SegmentedOption, Select, SelectModel, SelectOption, Toggle},
};

use super::{SettingsBackend, row_divider, section_card, setting_row, stacked_row};

const BITRATE_CHOICES_KBPS: &[(u32, &str)] = &[
    (4_000, "4 Mbps"),
    (6_000, "6 Mbps"),
    (8_000, "8 Mbps"),
    (10_000, "10 Mbps"),
    (15_000, "15 Mbps"),
    (20_000, "20 Mbps"),
];

fn camera_options(cameras: &[DeviceEntry]) -> Vec<SelectOption> {
    cameras
        .iter()
        .map(|cam| SelectOption::new(cam.id.clone(), cam.name.clone()))
        .collect()
}

fn bitrate_options() -> Vec<SelectOption> {
    BITRATE_CHOICES_KBPS
        .iter()
        .map(|(kbps, label)| SelectOption::new(kbps.to_string(), *label))
        .collect()
}

/// Video tab hosting camera, screen share defaults, bitrate limit, and software decoding controls.
pub(crate) struct VideoTabView {
    backend: SettingsBackend,
    camera_select: Entity<Select>,
    bitrate_select: Entity<Select>,
}

impl VideoTabView {
    pub(crate) fn new(backend: SettingsBackend, cx: &mut Context<Self>) -> Self {
        let (video, cameras) = {
            let model = backend.model(cx);
            (
                model.core.settings.video.clone(),
                model.core.devices.cameras.clone(),
            )
        };

        let initial_camera = video
            .camera_device
            .clone()
            .or_else(|| cameras.first().map(|c| c.id.clone()));

        let backend_cam = backend.clone();
        let camera_select = cx.new(|cx| {
            let model = SelectModel::new(camera_options(&cameras), initial_camera)
                .with_placeholder("No cameras found");
            Select::new(model, cx).on_change(move |id, _window, cx| {
                let mut video = backend_cam.model(cx).core.settings.video.clone();
                video.camera_device = Some(id.to_owned());
                backend_cam.act(Action::SetVideo(video), cx);
            })
        });

        let backend_bitrate = backend.clone();
        let bitrate_select = cx.new(|cx| {
            let model = SelectModel::new(
                bitrate_options(),
                Some(video.share_max_bitrate_kbps.to_string()),
            );
            Select::new(model, cx).on_change(move |id, _window, cx| {
                if let Ok(kbps) = id.parse::<u32>() {
                    let mut video = backend_bitrate.model(cx).core.settings.video.clone();
                    video.share_max_bitrate_kbps = kbps;
                    backend_bitrate.act(Action::SetVideo(video), cx);
                }
            })
        });

        backend.subscribe(cx, |this, changed, cx| {
            if changed.intersects(Changed::SETTINGS) {
                this.sync_from_model(cx);
                cx.notify();
            }
        });

        Self {
            backend,
            camera_select,
            bitrate_select,
        }
    }

    fn sync_from_model(&mut self, cx: &mut Context<Self>) {
        let (video, cameras) = {
            let model = self.backend.model(cx);
            (
                model.core.settings.video.clone(),
                model.core.devices.cameras.clone(),
            )
        };
        let selected_cam = video
            .camera_device
            .clone()
            .or_else(|| cameras.first().map(|c| c.id.clone()));

        self.camera_select.update(cx, |sel, cx| {
            sel.model.set_options(camera_options(&cameras));
            sel.model.selected_id = selected_cam;
            cx.notify();
        });
        self.bitrate_select.update(cx, |sel, cx| {
            sel.model.selected_id = Some(video.share_max_bitrate_kbps.to_string());
            cx.notify();
        });
    }

    #[cfg(test)]
    pub(crate) fn camera_select(&self) -> Entity<Select> {
        self.camera_select.clone()
    }
    #[cfg(test)]
    pub(crate) fn bitrate_select(&self) -> Entity<Select> {
        self.bitrate_select.clone()
    }
}

impl Render for VideoTabView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let video = self.backend.model(cx).core.settings.video.clone();

        let fps_index = usize::from(video.share_fps == 60);
        let res_index = match video.share_height {
            720 => 0,
            1440 => 2,
            _ => 1,
        };
        let optimize_index = usize::from(video.share_prefer_motion);
        let codec_index = match video.share_codec {
            PreferredCodec::Automatic => 0,
            PreferredCodec::H264 => 1,
            PreferredCodec::Av1 => 2,
        };

        let backend_fps = self.backend.clone();
        let backend_res = self.backend.clone();
        let backend_opt = self.backend.clone();
        let backend_codec = self.backend.clone();
        let backend_sound = self.backend.clone();
        let backend_sw = self.backend.clone();

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_4))
            .child(section_card(
                "Camera",
                [
                    stacked_row("Camera", None, false, self.camera_select.clone())
                        .into_any_element(),
                ],
            ))
            .child(section_card(
                "Share defaults",
                [
                    setting_row(
                        "Frame rate",
                        None,
                        false,
                        SegmentedChoice::new(
                            "settings-share-fps",
                            vec![
                                SegmentedOption::new("30", "30"),
                                SegmentedOption::new("60", "60"),
                            ],
                            fps_index,
                        )
                        .on_change(move |_, id, _, cx| {
                            if let Ok(fps) = id.parse::<u32>() {
                                let mut video = backend_fps.model(cx).core.settings.video.clone();
                                video.share_fps = fps;
                                backend_fps.act(Action::SetVideo(video), cx);
                            }
                        }),
                    )
                    .into_any_element(),
                    setting_row(
                        "Resolution",
                        None,
                        false,
                        SegmentedChoice::new(
                            "settings-share-resolution",
                            vec![
                                SegmentedOption::new("720", "720p"),
                                SegmentedOption::new("1080", "1080p"),
                                SegmentedOption::new("1440", "1440p"),
                            ],
                            res_index,
                        )
                        .on_change(move |_, id, _, cx| {
                            if let Ok(height) = id.parse::<u32>() {
                                let mut video = backend_res.model(cx).core.settings.video.clone();
                                video.share_height = height;
                                backend_res.act(Action::SetVideo(video), cx);
                            }
                        }),
                    )
                    .into_any_element(),
                    setting_row(
                        "Optimise",
                        None,
                        false,
                        SegmentedChoice::new(
                            "settings-share-optimise",
                            vec![
                                SegmentedOption::new("detail", "Detail"),
                                SegmentedOption::new("motion", "Motion"),
                            ],
                            optimize_index,
                        )
                        .on_change(move |_, id, _, cx| {
                            let mut video = backend_opt.model(cx).core.settings.video.clone();
                            video.share_prefer_motion = id == "motion";
                            backend_opt.act(Action::SetVideo(video), cx);
                        }),
                    )
                    .into_any_element(),
                    setting_row(
                        "Codec",
                        None,
                        false,
                        SegmentedChoice::new(
                            "settings-share-codec",
                            vec![
                                SegmentedOption::new("auto", "Automatic"),
                                SegmentedOption::new("h264", "H.264"),
                                SegmentedOption::new("av1", "AV1"),
                            ],
                            codec_index,
                        )
                        .on_change(move |_, id, _, cx| {
                            let mut video = backend_codec.model(cx).core.settings.video.clone();
                            video.share_codec = match id {
                                "h264" => PreferredCodec::H264,
                                "av1" => PreferredCodec::Av1,
                                _ => PreferredCodec::Automatic,
                            };
                            backend_codec.act(Action::SetVideo(video), cx);
                        }),
                    )
                    .into_any_element(),
                    row_divider().into_any_element(),
                    Toggle::new("settings-share-sound", video.share_sound)
                        .label("Share sound")
                        .description("Include audio by default when starting a screen share.")
                        .on_change(move |on, _, cx| {
                            let mut video = backend_sound.model(cx).core.settings.video.clone();
                            video.share_sound = on;
                            backend_sound.act(Action::SetVideo(video), cx);
                        })
                        .into_any_element(),
                ],
            ))
            .child(section_card(
                "Encoding & decoding",
                [
                    setting_row(
                        "Bitrate limit",
                        Some(SharedString::from(
                            "Upper limit for outgoing screen shares.",
                        )),
                        false,
                        div().w(px(160.0)).child(self.bitrate_select.clone()),
                    )
                    .into_any_element(),
                    row_divider().into_any_element(),
                    Toggle::new("settings-software-decoding", video.software_only)
                        .label("Use software decoding")
                        .description("Applies from the next call.")
                        .on_change(move |on, _, cx| {
                            let mut video = backend_sw.model(cx).core.settings.video.clone();
                            video.software_only = on;
                            backend_sw.act(Action::SetVideo(video), cx);
                        })
                        .into_any_element(),
                ],
            ))
    }
}
