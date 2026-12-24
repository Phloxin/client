//! A file on a message: a picture, or a card with its name, and the first lines of a text under it.

use std::f32::consts::TAU;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt, AnyElement, App, Div, ElementId, Hsla, ListHorizontalSizingBehavior,
    MouseButton, MouseDownEvent, PathBuilder, Pixels, Point, RenderImage, SharedString, Stateful,
    TextAlign, UnderlineStyle, Window, canvas, div, img, point, prelude::*, px, rgba, uniform_list,
};

use super::controls::{one_line, tool_button};
use super::geometry::{INLINE_MAX_WIDTH, inline_box};
use super::names::{middle_ellipsis, size_text};
use crate::emoji_text::with_emoji_runs;
use crate::fonts::code_font;
use crate::icons::Icon;
use crate::theme;
use crate::widgets::tooltip::PylonTooltipExt;

/// Lines of a text shown under its card before it is asked to show more.
pub const PREVIEW_LINES: usize = 6;
/// The most a text shown whole takes up; the rest scrolls.
const EXPANDED_MAX_HEIGHT: f32 = 360.0;
/// Letters drawn of one line. A file can be a single line, and all of it is laid out to draw any.
const LINE_MAX_CHARS: usize = 1000;
const TAB_WIDTH: usize = 4;

const OPEN_WITH: &str = "Open with system";

const CODE_LINE_HEIGHT: f32 = 18.0;
const CODE_PAD_X: f32 = 12.0;
const CODE_PAD_Y: f32 = 8.0;

/// What there is of a picture.
#[derive(Clone, Default)]
pub enum PictureState {
    #[default]
    Loading,
    Ready(Arc<RenderImage>),
    Failed,
}

/// The glyph on a file's card.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FileGlyph {
    Picture,
    Video,
    Audio,
    Text,
    #[default]
    Other,
}

impl FileGlyph {
    fn icon(self) -> Icon {
        match self {
            Self::Picture => Icon::Photo,
            Self::Video => Icon::Movie,
            Self::Audio => Icon::Music,
            Self::Text => Icon::FileText,
            Self::Other => Icon::File,
        }
    }

    /// Whether its files are played by another program.
    fn opens_outside(self) -> bool {
        matches!(self, Self::Video | Self::Audio)
    }
}

/// A download that the owner runs.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Download {
    #[default]
    Idle,
    /// How much of it is there, from 0 to 1, or `None` when the whole is not known.
    Running(Option<f32>),
}

/// The start of a text file, split into the lines that are drawn. Made once, off the main thread if the
/// text is long, and kept by the owner.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PreviewText {
    lines: Vec<SharedString>,
    longest: usize,
    truncated: bool,
}

impl PreviewText {
    /// `truncated`: the file goes on after `text`.
    pub fn new(text: &str, truncated: bool) -> Self {
        let mut lines: Vec<&str> = text
            .split('\n')
            .map(|line| line.strip_suffix('\r').unwrap_or(line))
            .collect();
        // A final line break does not start another line.
        if lines.last() == Some(&"") {
            lines.pop();
        }
        let lines: Vec<SharedString> = lines.into_iter().map(shown_line).collect();
        let longest = (0..lines.len())
            .max_by_key(|line| lines[*line].len())
            .unwrap_or(0);
        Self {
            lines,
            longest,
            truncated,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// Whether there are lines that are not shown at first.
    pub fn has_more(&self) -> bool {
        self.lines.len() > PREVIEW_LINES
    }
}

/// A line with its tabs as spaces, cut to what is drawn of it.
fn shown_line(line: &str) -> SharedString {
    let mut shown = String::with_capacity(line.len().min(LINE_MAX_CHARS));
    let mut column = 0;
    for c in line.chars() {
        if column >= LINE_MAX_CHARS {
            shown.push('…');
            break;
        }
        if c == '\t' {
            let spaces = TAB_WIDTH - column % TAB_WIDTH;
            shown.extend(std::iter::repeat_n(' ', spaces));
            column += spaces;
        } else {
            shown.push(c);
            column += 1;
        }
    }
    shown.into()
}

/// The first lines of a text file under its card.
#[derive(Clone, Debug, Default)]
pub enum TextPreview {
    /// The file has none.
    #[default]
    None,
    /// The text could not be fetched, which the card says.
    Failed,
    /// Holds the room of all its lines, so that nothing moves when they arrive.
    Loading,
    Ready {
        text: Arc<PreviewText>,
        /// Whether all lines are shown. The owner keeps this, since it changes the row's height.
        expanded: bool,
    },
}

#[derive(Clone)]
pub enum AttachmentBody {
    Picture {
        /// The original's size in pixels, once known.
        size: Option<(u32, u32)>,
        picture: PictureState,
    },
    File {
        glyph: FileGlyph,
        /// Whether the file viewer can show it.
        previews: bool,
        download: Download,
        text: TextPreview,
    },
}

#[derive(Clone)]
pub struct AttachmentItem {
    pub name: SharedString,
    pub description: Option<SharedString>,
    pub size: Option<u64>,
    pub body: AttachmentBody,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AttachmentEvent {
    /// Show it in the viewer for its kind.
    Open,
    Download,
    /// Have the system open it in a program of its own. Only video and audio offer it.
    OpenWith,
    /// A right click, at this place in the window.
    ContextMenu {
        position: Point<Pixels>,
    },
    /// Show all lines of the text, or the first ones again.
    ExpandText(bool),
}

type Handler = Rc<dyn Fn(&AttachmentEvent, &mut Window, &mut App)>;

/// One file on a message. It keeps no state: the owner builds it anew in every render.
#[derive(IntoElement)]
pub struct AttachmentView {
    id: ElementId,
    item: AttachmentItem,
    on_event: Handler,
}

impl AttachmentView {
    pub fn new(id: impl Into<ElementId>, item: AttachmentItem) -> Self {
        Self {
            id: id.into(),
            item,
            on_event: Rc::new(|_, _, _| {}),
        }
    }

    pub fn on_event(
        mut self,
        handler: impl Fn(&AttachmentEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_event = Rc::new(handler);
        self
    }
}

/// What a click does: tells `event`.
fn tell<E>(
    on_event: &Handler,
    event: AttachmentEvent,
) -> impl Fn(&E, &mut Window, &mut App) + 'static {
    let on_event = on_event.clone();
    move |_, window, cx| on_event(&event, window, cx)
}

impl RenderOnce for AttachmentView {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self { id, item, on_event } = self;
        let menu = on_event.clone();
        let frame = div()
            .id(id)
            .debug_selector(|| "attachment".into())
            .max_w_full()
            .on_mouse_down(
                MouseButton::Right,
                move |event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    let position = event.position;
                    menu(&AttachmentEvent::ContextMenu { position }, window, cx);
                },
            );
        match item.body.clone() {
            AttachmentBody::Picture { size, picture } => {
                frame.child(picture_box(&item, size, picture, &on_event))
            }
            AttachmentBody::File {
                glyph,
                previews,
                download,
                text,
            } => frame
                .w(px(INLINE_MAX_WIDTH))
                .child(file_card(
                    &item,
                    glyph,
                    previews,
                    download,
                    matches!(text, TextPreview::Failed),
                    &on_event,
                    window,
                ))
                .children(text_preview(&text, &on_event, cx)),
        }
    }
}

fn picture_box(
    item: &AttachmentItem,
    size: Option<(u32, u32)>,
    picture: PictureState,
    on_event: &Handler,
) -> Stateful<Div> {
    const HOVERED: &str = "pylon-inline-picture";
    let pixels = size.or(match &picture {
        PictureState::Ready(image) => {
            let size = image.size(0);
            Some((size.width.0 as u32, size.height.0 as u32))
        }
        _ => None,
    });
    let room = inline_box(pixels);
    let status = |icon: Icon, words: Option<&'static str>| {
        div()
            .size_full()
            .overflow_hidden()
            .rounded(px(theme::RADIUS_LG - 1.0))
            .bg(theme::well())
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(theme::SPACE_2))
            .child(icon.render(px(24.0), theme::text_3()).flex_none())
            .children(words.map(|words| {
                div()
                    .text_size(px(theme::TEXT_SM))
                    .text_color(theme::text_muted())
                    .child(words)
            }))
            .into_any_element()
    };
    let content: AnyElement = match picture {
        PictureState::Loading => status(Icon::Photo, None),
        PictureState::Failed => div()
            .debug_selector(|| "attachment-picture-failed".into())
            .size_full()
            .child(status(Icon::PhotoOff, Some("Couldn't load this image")))
            .into_any_element(),
        PictureState::Ready(image) => div()
            .size_full()
            .relative()
            .child(
                // Only an element with an id plays an animation.
                img(image)
                    .id("picture")
                    .size_full()
                    .rounded(px(theme::RADIUS_LG - 1.0)),
            )
            .child(
                // The picture a little brighter under the pointer.
                div()
                    .absolute()
                    .inset_0()
                    .rounded(px(theme::RADIUS_LG - 1.0))
                    .group_hover(HOVERED, |style| style.bg(rgba(0xffffff0f))),
            )
            .into_any_element(),
    };
    div()
        .id("picture-box")
        .debug_selector(|| "attachment-picture".into())
        .group(HOVERED)
        .w(room.width)
        .max_w_full()
        // Narrower than the box, the height follows the width.
        .aspect_ratio(room.width / room.height)
        .rounded(px(theme::RADIUS_LG))
        .border_1()
        .border_color(theme::hairline())
        .cursor_pointer()
        .aria_label(item.description.clone().unwrap_or(item.name.clone()))
        .when_some(item.description.clone(), |el, text| el.pylon_tooltip(text))
        .on_click(tell(on_event, AttachmentEvent::Open))
        .child(content)
}

/// What a card says in place of a preview that could not be had.
fn preview_failed() -> Div {
    div()
        .debug_selector(|| "attachment-text-failed".into())
        .flex()
        .items_center()
        .gap(px(4.0))
        .text_size(px(theme::TEXT_XS))
        .line_height(px(17.0))
        .text_color(theme::text_muted())
        .child(
            Icon::AlertTriangle
                .render(px(12.0), theme::text_3())
                .flex_none(),
        )
        .child("Couldn't load this preview")
}

fn file_card(
    item: &AttachmentItem,
    glyph: FileGlyph,
    previews: bool,
    download: Download,
    unread: bool,
    on_event: &Handler,
    window: &mut Window,
) -> Stateful<Div> {
    let info = div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .items_start()
        .child(file_name(&item.name, previews, on_event, window))
        .children(item.size.map(|size| {
            div()
                .text_size(px(theme::TEXT_XS))
                .line_height(px(17.0))
                .text_color(theme::text_muted())
                .child(size_text(size))
        }))
        .children(unread.then(preview_failed));
    div()
        .id("card")
        .debug_selector(|| "attachment-card".into())
        .w_full()
        .flex()
        .items_center()
        .gap(px(theme::SPACE_2))
        .py(px(10.0))
        .pl(px(12.0))
        .pr(px(8.0))
        .rounded(px(theme::RADIUS_LG))
        .bg(theme::well())
        .border_1()
        .border_color(theme::hairline())
        .when_some(item.description.clone(), |el, text| el.pylon_tooltip(text))
        .child(glyph.icon().render(px(24.0), theme::text_3()).flex_none())
        .child(info)
        .when(previews, |el| {
            el.child(
                tool_button("preview", Icon::Eye, "Preview", 30.0, true)
                    .debug_selector(|| "attachment-preview".into())
                    .on_click(tell(on_event, AttachmentEvent::Open)),
            )
        })
        .when(glyph.opens_outside(), |el| {
            // It fetches the file too, so it waits for a download that is under way.
            let idle = download == Download::Idle;
            el.child(
                tool_button("open-with", Icon::ExternalLink, OPEN_WITH, 30.0, idle)
                    .debug_selector(|| "attachment-open-with".into())
                    .pylon_tooltip(OPEN_WITH)
                    .when(idle, |el| {
                        el.on_click(tell(on_event, AttachmentEvent::OpenWith))
                    }),
            )
        })
        .child(download_button(download, on_event))
}

fn download_button(download: Download, on_event: &Handler) -> AnyElement {
    let button = |enabled| {
        tool_button("download", Icon::Download, "Download", 30.0, enabled)
            .debug_selector(|| "attachment-download".into())
    };
    match download {
        Download::Idle => button(true)
            .on_click(tell(on_event, AttachmentEvent::Download))
            .into_any_element(),
        Download::Running(share) => div()
            .flex_none()
            .relative()
            .child(button(false))
            .child(match share {
                Some(share) => ring(0.0, share.clamp(0.0, 1.0)).into_any_element(),
                None => div()
                    .absolute()
                    .inset_0()
                    .with_animation(
                        "downloading",
                        Animation::new(Duration::from_secs(1)).repeat(),
                        |el, turn| el.child(ring(turn, 0.25)),
                    )
                    .into_any_element(),
            })
            .into_any_element(),
    }
}

/// A ring round the download button, of which `share` is lit from `start` on, both in turns clockwise
/// from the top.
fn ring(start: f32, share: f32) -> impl IntoElement {
    const WIDTH: f32 = 2.0;
    canvas(
        |_, _, _| {},
        move |bounds, (), window, _| {
            let radius = f32::from(bounds.size.width) / 2.0 - WIDTH;
            let middle = bounds.center();
            let on_ring = |turn: f32| {
                let angle = turn * TAU;
                point(
                    middle.x + px(radius * angle.sin()),
                    middle.y - px(radius * angle.cos()),
                )
            };
            let mut arc = |from: f32, share: f32, color: Hsla| {
                let mut path = PathBuilder::stroke(px(WIDTH));
                path.move_to(on_ring(from));
                // In halves: an arc from a point to itself is no arc.
                for half in [0.5, 1.0] {
                    path.arc_to(
                        point(px(radius), px(radius)),
                        px(0.0),
                        false,
                        true,
                        on_ring(from + share * half),
                    );
                }
                if let Ok(path) = path.build() {
                    window.paint_path(path, color);
                }
            };
            arc(0.0, 1.0, theme::border_light().into());
            if share > 0.0 {
                arc(start, share, theme::primary().into());
            }
        },
    )
    .absolute()
    .inset_0()
    .size_full()
}

/// The name on a card, cut in the middle to the room there is. It is a link when the file can be shown.
fn file_name(
    name: &SharedString,
    link: bool,
    on_event: &Handler,
    window: &mut Window,
) -> Stateful<Div> {
    const HOVERED: &str = "pylon-file-name";
    let text_size = px(theme::TEXT_SM);
    let line_height = px(19.0);
    let shown = one_line(name);
    let mut run = window.text_style().to_run(shown.len());
    run.color = if link {
        theme::primary().into()
    } else {
        theme::text().into()
    };
    let shape = move |text: &str, underlined: bool, window: &Window| {
        let mut run = run.clone();
        run.len = text.len();
        run.underline = underlined.then(|| UnderlineStyle {
            thickness: px(1.0),
            color: Some(run.color),
            wavy: false,
        });
        window.text_system().shape_line(
            text.to_owned().into(),
            text_size,
            &with_emoji_runs(text, vec![run]),
            None,
        )
    };
    // A pixel to spare: laid out between two of the screen's pixels, a box comes out narrower than asked.
    let whole = shape(&shown, false, window).width().ceil() + px(1.0);
    let draw = canvas(
        |_, _, _| {},
        move |bounds, (), window, cx| {
            let room = bounds.size.width;
            let fitted = middle_ellipsis(&shown, |text| shape(text, false, window).width() <= room);
            let underlined = link && bounds.contains(&window.mouse_position());
            // A line that cannot be drawn is left out; nothing else depends on it.
            let _ = shape(&fitted, underlined, window).paint(
                bounds.origin,
                line_height,
                TextAlign::Left,
                None,
                window,
                cx,
            );
        },
    )
    .size_full();
    div()
        .id("name")
        .debug_selector(|| "attachment-name".into())
        .w(whole)
        .max_w_full()
        .h(line_height)
        .map(|el| {
            if link {
                el.cursor_pointer()
                    .group(HOVERED)
                    // Redraws the name, and with it the line under it, as the pointer comes and goes.
                    .hover(|style| style.opacity(1.0))
                    .pylon_tooltip(format!("Preview {name}"))
                    .on_click(tell(on_event, AttachmentEvent::Open))
            } else {
                el.pylon_tooltip(name.clone())
            }
        })
        .child(draw)
}

fn code_panel(id: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(|| "attachment-text".into())
        .w_full()
        .mt(px(4.0))
        .flex()
        .flex_col()
        .rounded(px(theme::RADIUS_LG))
        .bg(theme::well())
        .border_1()
        .border_color(theme::hairline())
}

fn text_preview(text: &TextPreview, on_event: &Handler, cx: &mut App) -> Option<Stateful<Div>> {
    let (text, expanded) = match text {
        TextPreview::None | TextPreview::Failed => return None,
        TextPreview::Loading => {
            let height = PREVIEW_LINES as f32 * CODE_LINE_HEIGHT + 2.0 * CODE_PAD_Y;
            return Some(code_panel("text-loading").child(div().h(px(height))));
        }
        TextPreview::Ready { text, .. } if text.is_empty() => return None,
        TextPreview::Ready { text, expanded } => (text.clone(), *expanded && text.has_more()),
    };
    let has_more = text.has_more();
    let truncated = text.truncated;
    let line = |text: &PreviewText, ix: usize| {
        div()
            .h(px(CODE_LINE_HEIGHT))
            .px(px(CODE_PAD_X))
            .whitespace_nowrap()
            .child(text.lines[ix].clone())
    };
    let code = div()
        .w_full()
        .overflow_hidden()
        .font(code_font(cx))
        .text_size(px(theme::TEXT_SM))
        .line_height(px(CODE_LINE_HEIGHT))
        .text_color(theme::text_2());
    let code = if expanded {
        let count = text.lines.len();
        let height = (count as f32 * CODE_LINE_HEIGHT + 2.0 * CODE_PAD_Y).min(EXPANDED_MAX_HEIGHT);
        let longest = text.longest;
        code.h(px(height)).child(
            uniform_list("lines", count, move |range, _, _| {
                range.map(|ix| line(&text, ix)).collect()
            })
            .with_width_from_item(Some(longest))
            .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
            .py(px(CODE_PAD_Y))
            .size_full(),
        )
    } else {
        code.child(
            div()
                .id("lines")
                .py(px(CODE_PAD_Y))
                .overflow_x_scroll()
                // An upright turn of the wheel is the chat's.
                .restrict_scroll_to_axis()
                .children((0..text.lines.len().min(PREVIEW_LINES)).map(|ix| line(&text, ix))),
        )
    };
    let note = (truncated && (expanded || !has_more)).then(|| {
        div()
            .flex()
            .gap(px(3.0))
            .px(px(12.0))
            .py(px(6.0))
            .border_t_1()
            .border_color(theme::hairline())
            .text_size(px(theme::TEXT_XS))
            .text_color(theme::text_muted())
            .child("Showing the first 64 KB.")
            .child(
                div()
                    .id("more-in-viewer")
                    .debug_selector(|| "attachment-text-open".into())
                    .text_color(theme::primary())
                    .cursor_pointer()
                    .hover(|style| style.underline())
                    .on_click(tell(on_event, AttachmentEvent::Open))
                    .child("Preview"),
            )
            .child("shows more.")
    });
    let toggle = has_more.then(|| {
        div()
            .id("toggle")
            .debug_selector(|| "attachment-text-toggle".into())
            .px(px(12.0))
            .pt(px(4.0))
            .pb(px(6.0))
            .border_t_1()
            .border_color(theme::hairline())
            .text_size(px(theme::TEXT_XS))
            .text_color(theme::text_3())
            .cursor_pointer()
            .hover(|style| style.text_color(theme::text()))
            .on_click(tell(on_event, AttachmentEvent::ExpandText(!expanded)))
            .child(if expanded { "Show less" } else { "Show more" })
    });
    Some(
        code_panel("text")
            .child(code)
            .children(note)
            .children(toggle),
    )
}
