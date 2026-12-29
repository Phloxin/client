use std::io::Cursor;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    Anchor, App, Bounds, Context, Entity, FocusHandle, FontWeight, RenderImage, ScrollHandle,
    Window, WindowBounds, WindowDecorations, WindowOptions, div, point, prelude::*, px, size,
};
use gpui_platform::application;
use image::{ImageFormat, Rgba, RgbaImage};
use pylon_ui::widgets::{
    Button, ButtonSize, ButtonVariant, ContextMenu, IconButton, KeyCapture, MenuAnchor, MenuEntry,
    Modal, Popover, PylonTooltipExt, Scrollbar, SegmentedChoice, SegmentedOption, Select,
    SelectModel, SelectOption, Slider, SliderModel, SliderStyle, TextInput, TextInputModel, Toggle,
};
use pylon_ui::{
    Avatar, AvatarSize, FONT_FAMILY, Icon, Presence, PylonAssets, decode_avatar_image, theme,
};

#[path = "gallery/pages.rs"]
mod pages;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InitialOverlay {
    None,
    Menu,
    Modal,
    Popover,
}

struct CliOpts {
    overlay: InitialOverlay,
    for_ms: Option<u64>,
    width: f32,
    height: f32,
    scale_label: Option<String>,
}

fn parse_cli() -> CliOpts {
    let mut opts = CliOpts {
        overlay: InitialOverlay::None,
        for_ms: None,
        width: 1280.0,
        height: 800.0,
        scale_label: None,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--tab" => {
                if let Some(val) = args.next() {
                    opts.overlay = match val.as_str() {
                        "menu" => InitialOverlay::Menu,
                        "modal" => InitialOverlay::Modal,
                        "popover" => InitialOverlay::Popover,
                        _ => InitialOverlay::None,
                    };
                }
            }
            "--for" => {
                if let Some(val) = args.next() {
                    opts.for_ms = val.parse().ok();
                }
            }
            "--size" => {
                if let Some(val) = args.next()
                    && let Some((w, h)) = val.split_once('x')
                    && let (Ok(w), Ok(h)) = (w.parse::<f32>(), h.parse::<f32>())
                {
                    opts.width = w;
                    opts.height = h;
                }
            }
            "--scale-label" => {
                opts.scale_label = args.next();
            }
            _ => {}
        }
    }
    opts
}

/// Generates a crisp 64x64 geometric avatar PNG in memory and decodes it via `decode_avatar_image`.
fn build_demo_avatar() -> Option<Arc<RenderImage>> {
    let mut img = RgbaImage::new(64, 64);
    for (x, y, px_out) in img.enumerate_pixels_mut() {
        let dx = x as f32 - 31.5;
        let dy = y as f32 - 31.5;
        let dist = (dx * dx + dy * dy).sqrt();
        // Warm studio amber-to-slate radial emblem with a stylized pylon chevron.
        let t = (dist / 32.0).clamp(0.0, 1.0);
        let r = (240.0 * (1.0 - t) + 36.0 * t) as u8;
        let g = (166.0 * (1.0 - t) + 44.0 * t) as u8;
        let b = (60.0 * (1.0 - t) + 53.0 * t) as u8;
        let in_beacon = dist < 8.0 && dy < 2.0;
        let in_leg = y > 32 && ((dx.abs() - (y as f32 - 30.0) * 0.45).abs() < 2.6);
        if in_beacon || in_leg {
            *px_out = Rgba([0x1d, 0x13, 0x04, 0xff]);
        } else {
            *px_out = Rgba([r, g, b, 0xff]);
        }
    }
    let mut bytes = Cursor::new(Vec::new());
    img.write_to(&mut bytes, ImageFormat::Png).ok()?;
    decode_avatar_image(&bytes.into_inner())
}

struct GalleryView {
    avatar_image: Option<Arc<RenderImage>>,
    scale_label: Option<String>,
    root_focus: FocusHandle,
    // Interactive widget state
    toggle_on: bool,
    toggle_off: bool,
    segmented_ix: usize,
    mic_muted: bool,
    deafened: bool,
    sharing: bool,
    show_password: bool,
    status_line: String,
    // Stateful widget entities
    server_input: Entity<TextInput>,
    placeholder_input: Entity<TextInput>,
    disabled_input: Entity<TextInput>,
    password_input: Entity<TextInput>,
    output_slider: Entity<Slider>,
    peer_slider: Entity<Slider>,
    video_slider: Entity<Slider>,
    gate_slider: Entity<Slider>,
    noise_select: Entity<Select>,
    unavail_select: Entity<Select>,
    key_assigned: Entity<KeyCapture>,
    key_empty: Entity<KeyCapture>,
    context_menu: Entity<ContextMenu>,
    modal: Entity<Modal>,
    popover: Entity<Popover>,
    scroll_handle: ScrollHandle,
    list_hovered: bool,
    initial_overlay_applied: bool,
    initial_overlay: InitialOverlay,
}

impl GalleryView {
    fn new(opts: &CliOpts, cx: &mut Context<Self>) -> Self {
        let root_focus = cx.focus_handle();
        let avatar_image = build_demo_avatar();

        let server_input = cx.new(|cx| {
            TextInput::new(cx)
                .with_model(TextInputModel::new().with_text("pylon.example.com:8443"))
                .placeholder("Server address")
        });
        let placeholder_input =
            cx.new(|cx| TextInput::new(cx).placeholder("Filter people or channels…"));
        let disabled_input = cx.new(|cx| {
            TextInput::new(cx).with_model(
                TextInputModel::new()
                    .with_text("Read-only field")
                    .with_disabled(true),
            )
        });
        let password_input = cx.new(|cx| {
            TextInput::new(cx)
                .with_model(
                    TextInputModel::new()
                        .with_text("hunter2-studio")
                        .with_masked(true),
                )
                .placeholder("Password")
        });

        let output_slider = cx.new(|cx| {
            Slider::new(
                SliderModel::new(0.0, 100.0, 1.0, 78.0, 100.0).with_wheel_step(5.0),
                cx,
            )
        });
        let peer_slider = cx.new(|cx| {
            Slider::new(
                SliderModel::new(0.0, 200.0, 1.0, 120.0, 100.0)
                    .with_wheel_step(5.0)
                    .with_tick(100.0),
                cx,
            )
        });
        let video_slider = cx.new(|cx| {
            Slider::new(
                SliderModel::new(0.0, 200.0, 1.0, 100.0, 100.0)
                    .with_wheel_step(5.0)
                    .with_tick(100.0),
                cx,
            )
            .style(SliderStyle::Video)
        });
        let gate_slider = cx.new(|cx| {
            Slider::new(SliderModel::new(-60.0, -5.0, 1.0, -42.0, -52.0), cx)
                .style(SliderStyle::Gate)
                .live_level(Some(0.64))
        });

        let noise_select = cx.new(|cx| {
            Select::new(
                SelectModel::new(
                    vec![
                        SelectOption::new("ai", "AI (Recommended)"),
                        SelectOption::new("standard", "Standard"),
                        SelectOption::new("off", "Off"),
                    ],
                    Some("ai".to_string()),
                ),
                cx,
            )
        });
        let unavail_select = cx.new(|cx| {
            Select::new(
                SelectModel::new(
                    vec![
                        SelectOption::new("default", "System Default"),
                        SelectOption::new("hdmi", "HDMI Display Audio"),
                    ],
                    Some("usb-mic".to_string()),
                )
                .with_unavailable_label("USB Studio Mic"),
                cx,
            )
        });

        let key_assigned = cx.new(|cx| KeyCapture::new(Some("Ctrl+Shift+M".to_string()), cx));
        let key_empty = cx.new(|cx| KeyCapture::new(None, cx));

        let view_weak = cx.weak_entity();
        let context_menu = cx.new(|cx| {
            let vw = view_weak.clone();
            ContextMenu::new(cx).on_action(move |id, _, cx| {
                let _ = vw.update(cx, |this, cx| {
                    this.status_line = format!("Menu action: {id}");
                    cx.notify();
                });
            })
        });

        let modal_cancel_fh = cx.focus_handle();
        let modal_confirm_fh = cx.focus_handle();
        let view_weak_modal = cx.weak_entity();
        let modal = cx.new(|cx| {
            let cancel_fh = modal_cancel_fh.clone();
            let confirm_fh = modal_confirm_fh.clone();
            let vw_c = view_weak_modal.clone();
            let vw_ok = view_weak_modal.clone();
            Modal::new("Leave voice channel?", cx)
                .focus_ring(vec![cancel_fh.clone(), confirm_fh.clone()])
                .body(move |_, _| {
                    let vw_c = vw_c.clone();
                    let vw_ok = vw_ok.clone();
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(16.0))
                        .child(
                            div()
                                .text_size(px(theme::TEXT_BASE))
                                .text_color(theme::text_2())
                                .child("Answering Mia's call will disconnect you from General."),
                        )
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .gap(px(8.0))
                                .child(
                                    Button::new("modal-cancel", "Cancel")
                                        .variant(ButtonVariant::Secondary)
                                        .focus_handle(cancel_fh.clone())
                                        .on_click(move |window, cx| {
                                            let _ = vw_c.update(cx, |this, cx| {
                                                this.modal.update(cx, |m, cx| {
                                                    m.close(true, window, cx);
                                                });
                                            });
                                        }),
                                )
                                .child(
                                    Button::new("modal-leave", "Switch call")
                                        .variant(ButtonVariant::Primary)
                                        .focus_handle(confirm_fh.clone())
                                        .on_click(move |window, cx| {
                                            let _ = vw_ok.update(cx, |this, cx| {
                                                this.status_line = "Confirmed modal".to_string();
                                                this.modal.update(cx, |m, cx| {
                                                    m.close(true, window, cx);
                                                });
                                                cx.notify();
                                            });
                                        }),
                                ),
                        )
                        .into_any_element()
                })
        });

        let popover = cx.new(|cx| {
            Popover::new(cx)
                .width(px(260.0))
                .placement(Anchor::BottomLeft, Anchor::TopLeft)
                .content(|_, _| {
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_size(px(theme::TEXT_MD))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme::success())
                                        .child("Voice Connected"),
                                )
                                .child(Icon::Signal3.render(px(18.0), theme::success())),
                        )
                        .child(
                            div()
                                .flex()
                                .justify_between()
                                .text_size(px(theme::TEXT_SM))
                                .text_color(theme::text_2())
                                .child("Ping / Loss")
                                .child(
                                    div()
                                        .font_features(theme::tabular_nums())
                                        .text_color(theme::text())
                                        .child("24 ms · 0.0%"),
                                ),
                        )
                        .child(
                            div()
                                .p(px(8.0))
                                .rounded(px(theme::RADIUS_SM))
                                .bg(theme::well())
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(Icon::LockFilled.render(px(14.0), theme::success()))
                                .child(
                                    div()
                                        .text_size(px(theme::TEXT_LG))
                                        .font_weight(FontWeight::BOLD)
                                        .font_features(theme::tabular_nums())
                                        .text_color(theme::text())
                                        .child("4829 · 7104"),
                                ),
                        )
                        .into_any_element()
                })
        });

        Self {
            avatar_image,
            scale_label: opts.scale_label.clone(),
            root_focus,
            toggle_on: true,
            toggle_off: false,
            segmented_ix: 0,
            mic_muted: false,
            deafened: false,
            sharing: true,
            show_password: false,
            status_line: "Ready".to_string(),
            server_input,
            placeholder_input,
            disabled_input,
            password_input,
            output_slider,
            peer_slider,
            video_slider,
            gate_slider,
            noise_select,
            unavail_select,
            key_assigned,
            key_empty,
            context_menu,
            modal,
            popover,
            scroll_handle: ScrollHandle::new(),
            list_hovered: false,
            initial_overlay_applied: false,
            initial_overlay: opts.overlay,
        }
    }

    fn open_demo_menu(
        &mut self,
        at: gpui::Point<gpui::Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let entries = vec![
            MenuEntry::Slider {
                id: "peer-vol".to_string(),
                label: "Mia's volume".to_string(),
                model: SliderModel::new(0.0, 200.0, 1.0, 115.0, 100.0)
                    .with_wheel_step(5.0)
                    .with_tick(100.0),
                unit: "%".to_string(),
            },
            MenuEntry::Separator,
            MenuEntry::Item {
                id: "focus".to_string(),
                label: "Focus stream".to_string(),
                icon: Some(Icon::Focus2),
                checked: Some(true),
                danger: false,
                disabled: false,
                shortcut: Some("F".to_string()),
            },
            MenuEntry::Item {
                id: "call".to_string(),
                label: "Call Mia".to_string(),
                icon: Some(Icon::Phone),
                checked: None,
                danger: false,
                disabled: false,
                shortcut: None,
            },
            MenuEntry::Submenu {
                id: "stream-opts".to_string(),
                label: "Stream settings".to_string(),
                icon: Some(Icon::AdjustmentsHorizontal),
                disabled: false,
                items: vec![
                    MenuEntry::Item {
                        id: "30fps".to_string(),
                        label: "30 fps".to_string(),
                        icon: None,
                        checked: Some(true),
                        danger: false,
                        disabled: false,
                        shortcut: None,
                    },
                    MenuEntry::Item {
                        id: "60fps".to_string(),
                        label: "60 fps".to_string(),
                        icon: None,
                        checked: None,
                        danger: false,
                        disabled: false,
                        shortcut: None,
                    },
                ],
            },
            MenuEntry::Separator,
            MenuEntry::Item {
                id: "stop".to_string(),
                label: "Stop watching".to_string(),
                icon: Some(Icon::ScreenShareOff),
                checked: None,
                danger: true,
                disabled: false,
                shortcut: None,
            },
        ];
        let ret = self.root_focus.clone();
        self.context_menu.update(cx, |menu, cx| {
            menu.open_at(
                MenuAnchor::Point(at),
                Some("mia".to_string()),
                entries,
                Some(ret),
                window,
                cx,
            );
        });
    }

    fn section_card(title: &'static str) -> gpui::Div {
        div()
            .p(px(12.0))
            .rounded(px(theme::RADIUS_LG))
            .bg(theme::canvas())
            .border_1()
            .border_color(theme::border())
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .text_size(px(theme::TEXT_SM))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text_2())
                    .child(title),
            )
    }
}

impl Render for GalleryView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.initial_overlay_applied {
            self.initial_overlay_applied = true;
            match self.initial_overlay {
                InitialOverlay::None => {}
                InitialOverlay::Menu => {
                    self.open_demo_menu(point(px(460.0), px(150.0)), window, cx);
                }
                InitialOverlay::Modal => {
                    let ret = self.root_focus.clone();
                    self.modal
                        .update(cx, |m, cx| m.open(0, Some(ret), window, cx));
                }
                InitialOverlay::Popover => {
                    let ret = self.root_focus.clone();
                    self.popover.update(cx, |p, cx| {
                        p.open_for(
                            Bounds::new(point(px(460.0), px(120.0)), size(px(180.0), px(34.0))),
                            Some(ret),
                            window,
                            cx,
                        );
                    });
                }
            }
        }

        let entity = cx.entity();

        let header = div()
            .w_full()
            .h(px(48.0))
            .px(px(16.0))
            .bg(theme::ground(theme::Ground::Composer))
            .border_b_1()
            .border_color(theme::border())
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.0))
                    .child(Icon::Signal3.render(px(20.0), theme::primary()))
                    .child(
                        div()
                            .text_size(px(theme::TEXT_LG))
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme::text())
                            .child("Pylon Studio UI Kit"),
                    )
                    .children(self.scale_label.clone().map(|s| {
                        div()
                            .px(px(8.0))
                            .py(px(2.0))
                            .rounded(px(theme::RADIUS_SM))
                            .bg(theme::surface())
                            .text_size(px(theme::TEXT_XS))
                            .font_features(theme::tabular_nums())
                            .text_color(theme::text_2())
                            .child(format!("scale {s}"))
                    }))
                    .child(
                        div()
                            .text_size(px(theme::TEXT_XS))
                            .font_features(theme::tabular_nums())
                            .text_color(theme::text_3())
                            .child(format!(
                                "Inter Variable · 24 ms · 03:12 · {}",
                                self.status_line
                            )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        Button::new("open-menu-btn", "Context Menu")
                            .variant(ButtonVariant::Secondary)
                            .size(ButtonSize::Sm)
                            .on_click({
                                let e = entity.clone();
                                move |window, cx| {
                                    e.update(cx, |this, cx| {
                                        this.open_demo_menu(point(px(520.0), px(64.0)), window, cx);
                                    });
                                }
                            }),
                    )
                    .child(
                        Button::new("open-popover-btn", "Popover")
                            .variant(ButtonVariant::Secondary)
                            .size(ButtonSize::Sm)
                            .on_click({
                                let e = entity.clone();
                                move |window, cx| {
                                    e.update(cx, |this, cx| {
                                        let ret = this.root_focus.clone();
                                        this.popover.update(cx, |p, cx| {
                                            p.open_for(
                                                Bounds::new(
                                                    point(px(900.0), px(48.0)),
                                                    size(px(120.0), px(28.0)),
                                                ),
                                                Some(ret),
                                                window,
                                                cx,
                                            );
                                        });
                                    });
                                }
                            }),
                    )
                    .child(
                        Button::new("open-modal-btn", "Modal Dialog")
                            .variant(ButtonVariant::Primary)
                            .size(ButtonSize::Sm)
                            .on_click({
                                let e = entity.clone();
                                move |window, cx| {
                                    e.update(cx, |this, cx| {
                                        let ret = this.root_focus.clone();
                                        this.modal.update(cx, |m, cx| {
                                            m.open(0, Some(ret), window, cx);
                                        });
                                    });
                                }
                            }),
                    ),
            );

        // Column 1: Typography, Palette, Avatars, Icons
        let swatches = [
            ("BG", theme::background()),
            ("Canvas", theme::canvas()),
            ("Well", theme::well()),
            ("Surface", theme::surface()),
            ("Primary", theme::primary()),
            ("Success", theme::success()),
            ("Danger", theme::danger()),
            ("Warning", theme::warning()),
            ("Info", theme::info()),
        ];
        let typography_card = Self::section_card("TYPOGRAPHY & PALETTE")
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(10.0))
                    .items_baseline()
                    .child(
                        div()
                            .text_size(px(theme::TEXT_XL))
                            .font_weight(FontWeight::BOLD)
                            .child("Bold 700"),
                    )
                    .child(
                        div()
                            .text_size(px(theme::TEXT_LG))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("SemiBold 600"),
                    )
                    .child(
                        div()
                            .text_size(px(theme::TEXT_MD))
                            .font_weight(FontWeight::MEDIUM)
                            .child("Medium 500"),
                    )
                    .child(
                        div()
                            .text_size(px(theme::TEXT_BASE))
                            .font_weight(FontWeight::NORMAL)
                            .text_color(theme::text_2())
                            .child("Regular 400"),
                    )
                    .child(
                        div()
                            .text_size(px(theme::TEXT_XS))
                            .font_features(theme::tabular_nums())
                            .text_color(theme::text_3())
                            .child("11px · 0123456789"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(6.0))
                    .children(swatches.into_iter().map(|(name, col)| {
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .px(px(6.0))
                            .py(px(3.0))
                            .rounded(px(theme::RADIUS_SM))
                            .bg(theme::well())
                            .border_1()
                            .border_color(theme::border())
                            .child(div().size(px(12.0)).rounded(px(3.0)).bg(col))
                            .child(
                                div()
                                    .text_size(px(theme::TEXT_XS))
                                    .text_color(theme::text_2())
                                    .child(name),
                            )
                    })),
            );

        let avatars_card =
            Self::section_card("AVATARS (PNG DECODED & INITIAL FALLBACK)").child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(14.0))
                    .child(
                        Avatar::new("Chris")
                            .image(self.avatar_image.clone())
                            .size(AvatarSize::Lg)
                            .speaking(true)
                            .presence(Some(Presence::Online)),
                    )
                    .child(
                        Avatar::new("Mia")
                            .size(AvatarSize::Lg)
                            .presence(Some(Presence::Idle)),
                    )
                    .child(
                        Avatar::new("Ana")
                            .image(self.avatar_image.clone())
                            .size(AvatarSize::Md)
                            .presence(Some(Presence::Dnd)),
                    )
                    .child(
                        Avatar::new("Dan")
                            .size(AvatarSize::Sm)
                            .speaking(true)
                            .presence(Some(Presence::Offline)),
                    )
                    .child(Avatar::new("Eve").size(AvatarSize::Xs))
                    .child(
                        // Overlapping avatar stack using opaque AVATAR_STACK fill.
                        div()
                            .flex()
                            .items_center()
                            .ml(px(6.0))
                            .child(Avatar::new("Alex").size(AvatarSize::Xs).opaque_stack(true))
                            .child(
                                div().ml(px(-6.0)).child(
                                    Avatar::new("Ben").size(AvatarSize::Xs).opaque_stack(true),
                                ),
                            )
                            .child(div().ml(px(-6.0)).child(
                                Avatar::new("Cara").size(AvatarSize::Xs).opaque_stack(true),
                            )),
                    ),
            );

        let icons_card = Self::section_card("EMBEDDED ICONS (32 OUTLINE · 6 FILLED · 4 SIGNAL)")
            .child(div().flex().flex_wrap().gap(px(8.0)).children(
                Icon::all().iter().enumerate().map(|(ix, &ic)| {
                    let color = match ic {
                        Icon::Signal3 => theme::success(),
                        Icon::Signal2 => theme::primary(),
                        Icon::Signal1 => theme::warning(),
                        Icon::Signal0 => theme::danger(),
                        Icon::MicrophoneOff | Icon::HeadphonesOff => theme::danger(),
                        Icon::LockFilled => theme::success(),
                        _ => theme::text(),
                    };
                    div()
                        .id(("icon-cell", ix))
                        .size(px(30.0))
                        .rounded(px(theme::RADIUS_SM))
                        .bg(theme::well())
                        .border_1()
                        .border_color(theme::hairline())
                        .flex()
                        .items_center()
                        .justify_center()
                        .pylon_tooltip(ic.path())
                        .child(ic.render(px(18.0), color))
                }),
            ));

        // Column 2: Buttons, Dock Icons, Toggles, Segmented Choice, Text Inputs
        let buttons_card = Self::section_card("BUTTONS & DOCK CONTROLS")
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(8.0))
                    .child(
                        Button::new("b-pri", "Primary")
                            .variant(ButtonVariant::Primary)
                            .icon(Icon::PhoneFilled),
                    )
                    .child(Button::new("b-sec", "Secondary").variant(ButtonVariant::Secondary))
                    .child(Button::new("b-gho", "Ghost").variant(ButtonVariant::Ghost))
                    .child(Button::new("b-dan", "Danger").variant(ButtonVariant::Danger))
                    .child(Button::new("b-suc", "Success").variant(ButtonVariant::Success))
                    .child(
                        Button::new("b-dis", "Disabled")
                            .variant(ButtonVariant::Secondary)
                            .disabled(true),
                    ),
            )
            .child(
                div()
                    .p(px(theme::DOCK_PADDING))
                    .rounded(px(theme::DOCK_RADIUS))
                    .bg(theme::well())
                    .border_1()
                    .border_color(theme::border())
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        IconButton::new(
                            "dock-mic",
                            if self.mic_muted {
                                Icon::MicrophoneOff
                            } else {
                                Icon::Microphone
                            },
                        )
                        .variant(if self.mic_muted {
                            ButtonVariant::Danger
                        } else {
                            ButtonVariant::Ghost
                        })
                        .on_click({
                            let e = entity.clone();
                            move |_, cx| {
                                e.update(cx, |this, cx| {
                                    this.mic_muted = !this.mic_muted;
                                    cx.notify();
                                });
                            }
                        }),
                    )
                    .child(
                        IconButton::new(
                            "dock-deaf",
                            if self.deafened {
                                Icon::HeadphonesOff
                            } else {
                                Icon::Headphones
                            },
                        )
                        .variant(if self.deafened {
                            ButtonVariant::Danger
                        } else {
                            ButtonVariant::Ghost
                        })
                        .on_click({
                            let e = entity.clone();
                            move |_, cx| {
                                e.update(cx, |this, cx| {
                                    this.deafened = !this.deafened;
                                    cx.notify();
                                });
                            }
                        }),
                    )
                    .child(
                        IconButton::new("dock-share", Icon::ScreenShare)
                            .variant(if self.sharing {
                                ButtonVariant::Success
                            } else {
                                ButtonVariant::Ghost
                            })
                            .on_click({
                                let e = entity.clone();
                                move |_, cx| {
                                    e.update(cx, |this, cx| {
                                        this.sharing = !this.sharing;
                                        cx.notify();
                                    });
                                }
                            }),
                    )
                    .child(IconButton::new("dock-cam", Icon::Video).variant(ButtonVariant::Ghost))
                    .child(
                        IconButton::new("dock-set", Icon::Settings).variant(ButtonVariant::Ghost),
                    )
                    .child(
                        IconButton::new("dock-leave", Icon::DoorExit)
                            .variant(ButtonVariant::Danger),
                    ),
            );

        let toggles_card = Self::section_card("TOGGLES & SEGMENTED CHOICE")
            .child(
                Toggle::new("tg-on", self.toggle_on)
                    .label("Voice gate")
                    .description("Attenuate mic input below threshold")
                    .on_change({
                        let e = entity.clone();
                        move |v, _, cx| {
                            e.update(cx, |this, cx| {
                                this.toggle_on = v;
                                cx.notify();
                            });
                        }
                    }),
            )
            .child(
                Toggle::new("tg-off", self.toggle_off)
                    .label("Hi-Fi voice")
                    .on_change({
                        let e = entity.clone();
                        move |v, _, cx| {
                            e.update(cx, |this, cx| {
                                this.toggle_off = v;
                                cx.notify();
                            });
                        }
                    }),
            )
            .child(
                Toggle::new("tg-dis", true)
                    .label("Disabled switch")
                    .disabled(true),
            )
            .child(
                SegmentedChoice::new(
                    "input-mode-seg",
                    vec![
                        SegmentedOption::new("vad", "Voice Activity"),
                        SegmentedOption::new("ptt", "Push to Talk"),
                        SegmentedOption::new("ttt", "Toggle to Talk"),
                    ],
                    self.segmented_ix,
                )
                .on_change({
                    let e = entity.clone();
                    move |ix, _, _, cx| {
                        e.update(cx, |this, cx| {
                            this.segmented_ix = ix;
                            cx.notify();
                        });
                    }
                }),
            );

        let text_card = Self::section_card("TEXT FIELDS")
            .child(self.server_input.clone())
            .child(self.placeholder_input.clone())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(div().flex_1().child(self.password_input.clone()))
                    .child(
                        IconButton::new(
                            "pw-eye",
                            if self.show_password {
                                Icon::EyeOff
                            } else {
                                Icon::Eye
                            },
                        )
                        .variant(ButtonVariant::Secondary)
                        .size(px(34.0))
                        .on_click({
                            let e = entity.clone();
                            move |_, cx| {
                                e.update(cx, |this, cx| {
                                    this.show_password = !this.show_password;
                                    let masked = !this.show_password;
                                    this.password_input
                                        .update(cx, |ti, cx| ti.set_masked(masked, cx));
                                    cx.notify();
                                });
                            }
                        }),
                    ),
            )
            .child(self.disabled_input.clone());

        // Column 3: Sliders, Selects, Key Capture, Scroll List
        let out_val = self.output_slider.read(cx).value().round() as i32;
        let peer_val = self.peer_slider.read(cx).value().round() as i32;
        let gate_val = self.gate_slider.read(cx).value().round() as i32;

        let sliders_card = Self::section_card("SLIDERS (STANDARD · TICK · VIDEO · GATE)")
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .text_size(px(theme::TEXT_XS))
                            .text_color(theme::text_2())
                            .child("Output volume")
                            .child(
                                div()
                                    .font_features(theme::tabular_nums())
                                    .text_color(theme::text())
                                    .child(format!("{out_val}%")),
                            ),
                    )
                    .child(self.output_slider.clone()),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .text_size(px(theme::TEXT_XS))
                            .text_color(theme::text_2())
                            .child("Peer volume (tick 100%, dbl-click reset)")
                            .child(
                                div()
                                    .font_features(theme::tabular_nums())
                                    .text_color(theme::text())
                                    .child(format!("{peer_val}%")),
                            ),
                    )
                    .child(self.peer_slider.clone()),
            )
            .child(self.video_slider.clone())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .text_size(px(theme::TEXT_XS))
                            .text_color(theme::text_2())
                            .child("Voice gate threshold")
                            .child(
                                div()
                                    .font_features(theme::tabular_nums())
                                    .text_color(theme::success())
                                    .child(format!("{gate_val} dBFS")),
                            ),
                    )
                    .child(self.gate_slider.clone()),
            );

        let select_key_card = Self::section_card("SELECT & KEY CAPTURE")
            .child(self.noise_select.clone())
            .child(self.unavail_select.clone())
            .child(
                div()
                    .flex()
                    .gap(px(8.0))
                    .child(div().flex_1().child(self.key_assigned.clone()))
                    .child(div().flex_1().child(self.key_empty.clone())),
            );

        let list_rows = [
            "General", "Games", "Studio A", "Studio B", "AFK", "Chris", "Mia", "Ana", "Dan", "Eve",
            "Finn", "Grace", "Hana", "Ivan",
        ];
        let scroll_card = Self::section_card("SCROLL LIST WITH 6 PX SCROLLBAR").child(
            div()
                .id("gallery-scroll-wrapper")
                .relative()
                .w_full()
                .h(px(138.0))
                .rounded(px(theme::RADIUS_SM))
                .bg(theme::well())
                .border_1()
                .border_color(theme::border())
                .on_hover(cx.listener(|this, hovered, _, cx| {
                    this.list_hovered = *hovered;
                    cx.notify();
                }))
                .child(
                    div()
                        .id("gallery-scroll-list")
                        .size_full()
                        .overflow_y_scroll()
                        .track_scroll(&self.scroll_handle)
                        .p(px(6.0))
                        .pr(px(14.0))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .children(list_rows.into_iter().enumerate().map(|(ix, name)| {
                            div()
                                .px(px(8.0))
                                .py(px(4.0))
                                .rounded(px(theme::RADIUS_SM))
                                .bg(if ix == 0 {
                                    theme::row_joined()
                                } else {
                                    gpui::rgba(0x00000000)
                                })
                                .flex()
                                .items_center()
                                .justify_between()
                                .text_size(px(theme::TEXT_SM))
                                .text_color(theme::text())
                                .child(name)
                                .child(
                                    div()
                                        .text_size(px(theme::TEXT_XS))
                                        .text_color(theme::text_3())
                                        .child(if ix < 5 { "channel" } else { "online" }),
                                )
                        })),
                )
                .child(
                    Scrollbar::new("gallery-scrollbar", self.scroll_handle.clone())
                        .parent_hovered(self.list_hovered)
                        .always_visible(true),
                ),
        );

        let columns = div()
            .flex_1()
            .w_full()
            .p(px(14.0))
            .flex()
            .gap(px(14.0))
            .overflow_hidden()
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .child(typography_card)
                    .child(avatars_card)
                    .child(icons_card),
            )
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .child(buttons_card)
                    .child(toggles_card)
                    .child(text_card),
            )
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .child(sliders_card)
                    .child(select_key_card)
                    .child(scroll_card),
            );

        div()
            .id("gallery-root")
            .track_focus(&self.root_focus)
            .size_full()
            .bg(theme::background())
            .text_color(theme::text())
            .font_family(FONT_FAMILY)
            .flex()
            .flex_col()
            .child(header)
            .child(columns)
            .child(self.context_menu.clone())
            .child(self.popover.clone())
            .child(self.modal.clone())
    }
}

fn main() {
    if pages::open_requested() {
        return;
    }
    let opts = parse_cli();
    application()
        .with_assets(PylonAssets)
        .run(move |cx: &mut App| {
            if let Err(err) = pylon_ui::init(cx) {
                eprintln!("failed to initialize pylon-ui: {err}");
            }

            let for_ms = opts.for_ms;
            let bounds = Bounds::centered(None, size(px(opts.width), px(opts.height)), cx);
            let open_task = cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    window_decorations: Some(WindowDecorations::Server),
                    ..Default::default()
                },
                move |_window, cx| cx.new(|cx| GalleryView::new(&opts, cx)),
            );
            cx.spawn(async move |cx| {
                if let Err(err) = open_task.await {
                    eprintln!("gallery open_window failed: {err:#}");
                    cx.update(|cx| cx.quit());
                }
            })
            .detach();

            if let Some(ms) = for_ms {
                cx.spawn(async move |cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(ms))
                        .await;
                    cx.update(|cx| cx.quit());
                })
                .detach();
            }
        });
}
