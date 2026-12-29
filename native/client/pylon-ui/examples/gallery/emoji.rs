use std::time::Duration;

use gpui::{
    Anchor, Bounds, Context, Entity, ScrollDelta, ScrollEvent, Window, div, point, prelude::*, px,
    size,
};
use pylon_ui::theme;
use pylon_ui::widgets::{EMOJI_PICKER_WIDTH, EmojiPicker, EmojiPickerEvent, Popover};

use super::{argument, flag};

/// The picker in the popover it is used in, open from the start.
pub struct EmojiPage {
    popover: Entity<Popover>,
    picked: String,
}

impl EmojiPage {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let page = cx.weak_entity();
        let without_flag_glyphs = cfg!(windows) || flag("--without-flags");
        let picker = cx.new(|cx| {
            EmojiPicker::new(without_flag_glyphs, cx).on_event(move |event, window, cx| {
                let _ = page.update(cx, |page, cx| {
                    match event {
                        EmojiPickerEvent::Picked(emoji) => page.picked.push_str(emoji.emoji),
                        EmojiPickerEvent::Dismissed => {
                            page.popover.update(cx, |popover, cx| {
                                popover.dismiss(true, window, cx);
                            });
                        }
                    }
                    cx.notify();
                });
            })
        });
        let popover = cx.new(|cx| {
            let body = picker.clone();
            Popover::new(cx)
                .width(px(EMOJI_PICKER_WIDTH + 2.0))
                .flush()
                .placement(Anchor::TopLeft, Anchor::TopLeft)
                .content(move |_, _| body.clone().into_any_element())
        });

        window.defer(cx, {
            let popover = popover.clone();
            move |window, cx| {
                popover.update(cx, |popover, cx| {
                    let target = Bounds::new(point(px(40.0), px(60.0)), size(px(1.0), px(1.0)));
                    popover.open_for(target, None, window, cx);
                });
                picker.update(cx, |picker, cx| picker.open(window, cx));
                let category = argument("--category").and_then(|ix| ix.parse().ok());
                if let Some(ix) = category {
                    picker.update(cx, |picker, cx| picker.select_category(ix, cx));
                }
                if let Some(query) = argument("--query") {
                    // Typed, as the search only follows the user's typing.
                    window
                        .spawn(cx, async move |cx| {
                            cx.background_executor()
                                .timer(Duration::from_millis(300))
                                .await;
                            for typed in query.chars() {
                                let stroke = gpui::Keystroke {
                                    key: if typed == ' ' {
                                        "space".into()
                                    } else {
                                        typed.to_string()
                                    },
                                    key_char: Some(typed.to_string()),
                                    ..Default::default()
                                };
                                let _ = cx.update(|window, cx| {
                                    window.dispatch_keystroke(stroke, cx);
                                });
                            }
                        })
                        .detach();
                }
                if flag("--measure") {
                    scroll_for_ever(window, cx);
                }
            }
        });
        Self {
            popover,
            picked: String::new(),
        }
    }
}

/// Turns the wheel over the grid a little every frame, down to the end and up again.
fn scroll_for_ever(window: &mut Window, cx: &mut gpui::App) {
    fn step(frame: u32, window: &mut Window, cx: &mut gpui::App) {
        let down = (frame / 90).is_multiple_of(2);
        let event = ScrollEvent {
            position: point(px(200.0), px(330.0)),
            delta: ScrollDelta::Pixels(point(px(0.0), px(if down { -24.0 } else { 24.0 }))),
            ..Default::default()
        };
        window.dispatch_event(gpui::PlatformInput::Scroll(event), cx);
        window.refresh();
        window.on_next_frame(move |window, cx| step(frame + 1, window, cx));
    }
    let _ = cx;
    window.on_next_frame(|window, cx| step(0, window, cx));
}

impl Render for EmojiPage {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .bg(theme::canvas())
            .child(
                div()
                    .p(px(16.0))
                    .text_color(theme::text_2())
                    .child(format!("Picked: {}", self.picked)),
            )
            .child(self.popover.clone())
    }
}
