//! A text file over the whole window: as it is written, coloured where its language is known, or drawn
//! by the owner where it is markdown.

use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyElement, App, Bounds, Context, FocusHandle, Focusable, FontWeight, Hsla, KeyDownEvent,
    MouseButton, MouseDownEvent, MouseUpEvent, Pixels, Role, ScrollHandle, SharedString,
    StyledText, Task, UniformListScrollHandle, Window, canvas, div, point, prelude::*, px,
    uniform_list,
};
use pylon_highlight::{Language, Token, highlight, language_for_extension};

use super::controls::{keep_tab_inside, tool_button};
use super::names::{extension, size_text};
use super::rows::{drawn_text, runs, wrap};
use crate::emoji_text::emoji_text;
use crate::fonts::code_font;
use crate::icons::Icon;
use crate::motion::{DIALOG, GROUND, Moves, appears};
use crate::widgets::scrollbar::Scrollbar;
use crate::widgets::toggle::{SegmentedChoice, SegmentedOption};
use crate::widgets::tooltip::PylonTooltipExt;
use crate::{code_colors, theme};

/// A longer text, in UTF-16 units, is shown without colours.
pub const HIGHLIGHT_MAX_UNITS: usize = 200 * 1024;

const MARGIN: f32 = 32.0;
const PANEL_MAX_WIDTH: f32 = 900.0;
const ROW_HEIGHT: f32 = 18.0;
const TEXT_SIZE: f32 = theme::TEXT_SM;
const TEXT_PAD_X: f32 = 16.0;
const TEXT_PAD_Y: f32 = 14.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FileKind {
    #[default]
    Text,
    Markdown,
}

/// What there is of the file.
#[derive(Clone, Debug, Default)]
pub enum FileContents {
    #[default]
    Loading,
    /// With the reason.
    Failed(SharedString),
    Ready {
        text: SharedString,
        /// The file goes on after `text`.
        truncated: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileViewerEvent {
    /// Put the whole text on the clipboard.
    CopyAll,
    Download,
    /// Take the viewer away. The keyboard focus is back where it was.
    Close,
}

type Handler = Rc<dyn Fn(&FileViewerEvent, &mut Window, &mut App)>;
type SourceHandler = Rc<dyn Fn(bool, &mut Window, &mut App)>;
type PreviewBuilder = Rc<dyn Fn(&mut Window, &mut App) -> AnyElement>;

/// The text wrapped to a width.
struct Laid {
    rows: Arc<Vec<Range<usize>>>,
    width: f32,
}

struct Stops {
    tabs: FocusHandle,
    copy: FocusHandle,
    download: FocusHandle,
    close: FocusHandle,
}

/// The body of an overlay that fills the window. The owner makes one to open it, draws it above
/// everything else, and drops it on [`FileViewerEvent::Close`].
pub struct FileViewer {
    name: SharedString,
    size: Option<u64>,
    kind: FileKind,
    contents: FileContents,
    preview: Option<PreviewBuilder>,
    on_event: Option<Handler>,
    on_show_source: Option<SourceHandler>,
    focus: FocusHandle,
    stops: Stops,
    return_focus: Option<FocusHandle>,
    /// Whether a markdown file is shown as it is written.
    source: bool,
    downloading: bool,
    pressed_backdrop: bool,
    body_hovered: bool,
    bounds: Option<Bounds<Pixels>>,

    /// The text as it is drawn. The steps to it, to its rows and to its colours each run off the main
    /// thread, and each is shown as soon as it is done.
    drawn: Option<Arc<str>>,
    laid: Option<Laid>,
    tokens: Option<Arc<Vec<Token>>>,
    drawing: Option<Task<()>>,
    laying: Option<Task<()>>,
    colouring: Option<Task<()>>,

    source_scroll: UniformListScrollHandle,
    preview_scroll: ScrollHandle,
}

impl FileViewer {
    /// Takes the keyboard focus, and gives it back when the viewer closes.
    pub fn new(
        name: impl Into<SharedString>,
        size: Option<u64>,
        kind: FileKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let return_focus = window.focused(cx);
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        Self {
            name: name.into(),
            size,
            kind,
            contents: FileContents::Loading,
            preview: None,
            on_event: None,
            on_show_source: None,
            focus,
            stops: Stops {
                tabs: cx.focus_handle(),
                copy: cx.focus_handle(),
                download: cx.focus_handle(),
                close: cx.focus_handle(),
            },
            return_focus,
            source: false,
            downloading: false,
            pressed_backdrop: false,
            body_hovered: false,
            bounds: None,
            drawn: None,
            laid: None,
            tokens: None,
            drawing: None,
            laying: None,
            colouring: None,
            source_scroll: UniformListScrollHandle::new(),
            preview_scroll: ScrollHandle::new(),
        }
    }

    pub fn on_event(
        mut self,
        handler: impl Fn(&FileViewerEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_event = Some(Rc::new(handler));
        self
    }

    /// Told when somebody chooses between the two tabs of a markdown file: whether its source is shown now.
    /// What [`set_source`](Self::set_source) changes is not told.
    pub fn on_show_source(
        mut self,
        handler: impl Fn(bool, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_show_source = Some(Rc::new(handler));
        self
    }

    /// What draws a markdown file's text, called in every render that shows it. With it a markdown file
    /// has two tabs and opens on `Preview`; without it there is only the source.
    pub fn preview(
        mut self,
        builder: impl Fn(&mut Window, &mut App) -> AnyElement + 'static,
    ) -> Self {
        self.preview = Some(Rc::new(builder));
        self
    }

    pub fn set_contents(&mut self, contents: FileContents, cx: &mut Context<Self>) {
        self.drawn = None;
        self.laid = None;
        self.tokens = None;
        self.laying = None;
        self.colouring = None;
        self.drawing = match &contents {
            FileContents::Ready { text, .. } if !text.is_empty() => {
                let text = text.clone();
                Some(cx.spawn(async move |viewer, cx| {
                    let drawn = cx
                        .background_executor()
                        .spawn(async move { Arc::<str>::from(drawn_text(&text)) })
                        .await;
                    // Gone if the viewer was closed meanwhile.
                    let _ = viewer.update(cx, |viewer, cx| {
                        viewer.drawn = Some(drawn);
                        viewer.colour(cx);
                        cx.notify();
                    });
                }))
            }
            _ => None,
        };
        self.contents = contents;
        cx.notify();
    }

    /// Whether the file is being downloaded, which disables the button.
    pub fn set_downloading(&mut self, downloading: bool, cx: &mut Context<Self>) {
        self.downloading = downloading;
        cx.notify();
    }

    /// Shows a markdown file as it is written, or its preview.
    pub fn set_source(&mut self, source: bool, cx: &mut Context<Self>) {
        if self.source != source {
            self.source = source;
            cx.notify();
        }
    }

    /// Gives the keyboard focus back and tells the owner to take the viewer away.
    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(focus) = self.return_focus.clone() {
            window.focus(&focus, cx);
        }
        self.emit(FileViewerEvent::Close, window, cx);
    }

    fn emit(&self, event: FileViewerEvent, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(handler) = self.on_event.clone() {
            window.defer(cx, move |window, cx| handler(&event, window, cx));
        }
    }

    fn language(&self) -> Option<Language> {
        match self.kind {
            FileKind::Markdown => Some(Language::Markdown),
            FileKind::Text => language_for_extension(&extension(&self.name)),
        }
    }

    pub(super) fn colour(&mut self, cx: &mut Context<Self>) {
        let (Some(text), Some(language)) = (self.drawn.clone(), self.language()) else {
            return;
        };
        self.colouring = Some(cx.spawn(async move |viewer, cx| {
            let tokens = cx
                .background_executor()
                .spawn(async move {
                    // No text has more units than bytes, so most are not counted.
                    let short = text.len() <= HIGHLIGHT_MAX_UNITS
                        || text.encode_utf16().count() <= HIGHLIGHT_MAX_UNITS;
                    short.then(|| Arc::new(highlight(language, &text)))
                })
                .await;
            let _ = viewer.update(cx, |viewer, cx| {
                viewer.tokens = tokens;
                viewer.colouring = None;
                cx.notify();
            });
        }));
    }

    /// Wraps the text to `width`, unless that is done or under way. Until then the rows of another width
    /// stay on screen.
    fn lay_out(&mut self, width: f32, cx: &mut Context<Self>) {
        let done = self.laid.as_ref().is_some_and(|laid| laid.width == width);
        let Some(text) = self
            .drawn
            .clone()
            .filter(|_| !done && self.laying.is_none())
        else {
            return;
        };
        let fonts = cx.text_system().clone();
        let font = fonts.resolve_font(&code_font(cx));
        self.laying = Some(cx.spawn(async move |viewer, cx| {
            let rows = cx
                .background_executor()
                .spawn(async move {
                    let measure = |c| f32::from(fonts.layout_width(font, px(TEXT_SIZE), c));
                    let mut known = HashMap::new();
                    wrap(&text, width, measure('0'), |c| {
                        *known.entry(c).or_insert_with(|| measure(c))
                    })
                })
                .await;
            let _ = viewer.update(cx, |viewer, cx| {
                viewer.laying = None;
                viewer.take_rows(rows, width);
                // The window may have another width by now: the next render sees to it.
                cx.notify();
            });
        }));
    }

    /// Changes to newly wrapped rows, with the text at the top of the view staying there.
    fn take_rows(&mut self, rows: Vec<Range<usize>>, width: f32) {
        if let Some(before) = &self.laid {
            let scroll = self.source_scroll.0.borrow().base_handle.clone();
            let offset = scroll.offset();
            let above = (-f32::from(offset.y) / ROW_HEIGHT).max(0.0);
            if let Some(top) = before.rows.get(above as usize) {
                let row = rows.partition_point(|row| row.start <= top.start);
                let above = row.saturating_sub(1) as f32 + above.fract();
                scroll.set_offset(point(offset.x, px(-above * ROW_HEIGHT)));
            }
        }
        self.laid = Some(Laid {
            rows: Arc::new(rows),
            width,
        });
    }

    fn has_text(&self) -> bool {
        matches!(&self.contents, FileContents::Ready { text, .. } if !text.is_empty())
    }

    fn has_tabs(&self) -> bool {
        self.kind == FileKind::Markdown && self.preview.is_some()
    }

    fn shows_preview(&self) -> bool {
        self.has_tabs() && !self.source
    }

    fn stops(&self) -> Vec<FocusHandle> {
        let stops = &self.stops;
        [
            (self.has_tabs(), &stops.tabs),
            (self.has_text(), &stops.copy),
            (!self.downloading, &stops.download),
            (true, &stops.close),
        ]
        .into_iter()
        .filter(|(open, _)| *open)
        .map(|(_, stop)| stop.clone())
        .collect()
    }

    fn on_key_first(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if keep_tab_inside(event, &self.stops(), window, cx) {
            cx.notify();
        } else if event.keystroke.key == "escape" && !event.keystroke.modifiers.modified() {
            cx.stop_propagation();
            self.close(window, cx);
        }
    }

    fn scroll(&self) -> ScrollHandle {
        if self.shows_preview() {
            self.preview_scroll.clone()
        } else {
            self.source_scroll.0.borrow().base_handle.clone()
        }
    }

    /// The keys that scroll, once no control has taken them.
    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        let scroll = self.scroll();
        let page = f32::from(scroll.bounds().size.height);
        let end = f32::from(scroll.max_offset().y);
        let at = -f32::from(scroll.offset().y);
        let to = match event.keystroke.key.as_str() {
            "up" => at - 2.0 * ROW_HEIGHT,
            "down" => at + 2.0 * ROW_HEIGHT,
            "pageup" => at - (page - ROW_HEIGHT),
            "pagedown" => at + (page - ROW_HEIGHT),
            "home" => 0.0,
            "end" => end,
            _ => return,
        };
        cx.stop_propagation();
        scroll.set_offset(point(px(0.0), px(-to.clamp(0.0, end.max(0.0)))));
        cx.notify();
    }

    fn overlay_size(&self, window: &Window) -> gpui::Size<Pixels> {
        self.bounds
            .map_or_else(|| window.viewport_size(), |bounds| bounds.size)
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tabs = self.has_tabs().then(|| {
            let viewer = cx.entity();
            SegmentedChoice::new(
                "file-viewer-tabs",
                vec![
                    SegmentedOption::new("preview", "Preview"),
                    SegmentedOption::new("source", "Source"),
                ],
                usize::from(self.source),
            )
            .focus_handle(self.stops.tabs.clone())
            .on_change(move |tab, _, window, cx| {
                viewer.update(cx, |viewer, cx| {
                    let source = tab == 1;
                    if viewer.source == source {
                        return;
                    }
                    viewer.set_source(source, cx);
                    if let Some(handler) = viewer.on_show_source.clone() {
                        window.defer(cx, move |window, cx| handler(source, window, cx));
                    }
                });
            })
        });
        let button = |id: &'static str, icon, label, focus: &FocusHandle, enabled| {
            tool_button(id, icon, label, 32.0, enabled)
                .debug_selector(|| format!("file-viewer-{id}"))
                .track_focus(focus)
        };
        let stops = &self.stops;
        let copy = button("copy", Icon::Copy, "Copy all", &stops.copy, self.has_text())
            .pylon_tooltip("Copy all")
            .when(self.has_text(), |el| {
                el.on_click(cx.listener(|viewer, _, window, cx| {
                    viewer.emit(FileViewerEvent::CopyAll, window, cx);
                }))
            });
        let idle = !self.downloading;
        let download = button(
            "download",
            Icon::Download,
            "Download",
            &stops.download,
            idle,
        )
        .when(idle, |el| {
            el.on_click(cx.listener(|viewer, _, window, cx| {
                viewer.emit(FileViewerEvent::Download, window, cx);
            }))
        });
        let close = button("close", Icon::X, "Close", &stops.close, true)
            .on_click(cx.listener(|viewer, _, window, cx| viewer.close(window, cx)));
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(theme::SPACE_2))
            .py(px(10.0))
            .pl(px(16.0))
            .pr(px(12.0))
            .border_b_1()
            .border_color(theme::hairline())
            .child(Icon::FileText.render(px(18.0), theme::text_3()).flex_none())
            .child(
                div()
                    .id("name")
                    .min_w_0()
                    .truncate()
                    .text_size(px(theme::TEXT_MD))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .pylon_tooltip(self.name.clone())
                    .child(emoji_text(self.name.clone())),
            )
            .children(self.size.map(|size| {
                div()
                    .flex_none()
                    .text_size(px(theme::TEXT_XS))
                    .text_color(theme::text_muted())
                    .child(size_text(size))
            }))
            .child(div().flex_1())
            .children(tabs)
            .child(copy)
            .child(download)
            .child(close)
    }

    fn render_source(&self, laid: &Laid, text: &Arc<str>, cx: &mut Context<Self>) -> AnyElement {
        let count = laid.rows.len();
        let (rows, text, tokens) = (laid.rows.clone(), text.clone(), self.tokens.clone());
        let font = code_font(cx);
        // The colour that plain text keeps once the others arrive.
        let plain: Hsla = if tokens.is_some() || self.colouring.is_some() {
            code_colors::plain()
        } else {
            theme::text_2().into()
        };
        let list = uniform_list("rows", count, move |shown, _, _| {
            let tokens = tokens.as_ref().map_or(&[][..], |tokens| &tokens[..]);
            shown
                .map(|ix| {
                    let row = &rows[ix];
                    div()
                        .debug_selector(|| format!("file-viewer-row-{ix}"))
                        .h(px(ROW_HEIGHT))
                        .px(px(TEXT_PAD_X))
                        .text_size(px(TEXT_SIZE))
                        .line_height(px(ROW_HEIGHT))
                        .whitespace_nowrap()
                        .child(
                            StyledText::new(SharedString::from(text[row.clone()].to_owned()))
                                .with_runs(runs(row, tokens, &font, plain)),
                        )
                })
                .collect()
        })
        .track_scroll(&self.source_scroll)
        .py(px(TEXT_PAD_Y))
        .size_full();
        div()
            // As high as the text, until the window is full.
            .h(px(count as f32 * ROW_HEIGHT + 2.0 * TEXT_PAD_Y))
            .min_h_0()
            .child(list)
            .into_any_element()
    }

    fn render_body(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let status = |words: SharedString| {
            div()
                .debug_selector(|| "file-viewer-status".into())
                .px(px(16.0))
                .py(px(32.0))
                .text_center()
                .text_size(px(theme::TEXT_SM))
                .text_color(theme::text_muted())
                .child(words)
                .into_any_element()
        };
        match &self.contents {
            FileContents::Loading => return status("Loading…".into()),
            FileContents::Failed(reason) => {
                return status(format!("Couldn't load this file: {reason}").into());
            }
            FileContents::Ready { text, .. } if text.is_empty() => {
                return status("This file is empty.".into());
            }
            FileContents::Ready { .. } => {}
        }
        if let Some(preview) = self.preview.clone().filter(|_| self.shows_preview()) {
            return div()
                .id("preview")
                .debug_selector(|| "file-viewer-preview".into())
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&self.preview_scroll)
                .px(px(18.0))
                .py(px(14.0))
                .child(preview(window, cx))
                .into_any_element();
        }
        match (&self.laid, &self.drawn) {
            (Some(laid), Some(text)) => self.render_source(laid, text, cx),
            // A few milliseconds, while the text is wrapped.
            _ => status("Loading…".into()),
        }
    }

    /// Learns how large the overlay is.
    fn render_measure(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let viewer = cx.entity();
        let known = self.bounds;
        canvas(
            move |bounds, window, cx| {
                if known != Some(bounds) {
                    window.defer(cx, move |_, cx| {
                        viewer.update(cx, |viewer, cx| {
                            viewer.bounds = Some(bounds);
                            cx.notify();
                        });
                    });
                }
            },
            |_, (), _, _| {},
        )
        .absolute()
        .inset_0()
        .size_full()
    }
}

impl Focusable for FileViewer {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for FileViewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let overlay = self.overlay_size(window);
        let width = (f32::from(overlay.width) - 2.0 * MARGIN).clamp(0.0, PANEL_MAX_WIDTH);
        // Inside the frame of one pixel and the padding.
        self.lay_out((width - 2.0 - 2.0 * TEXT_PAD_X).max(1.0), cx);

        let truncated = matches!(
            self.contents,
            FileContents::Ready {
                truncated: true,
                ..
            }
        );
        let body = div()
            .id("body")
            .relative()
            .min_h_0()
            .flex()
            .flex_col()
            .on_hover(cx.listener(|viewer, hovered: &bool, _, cx| {
                viewer.body_hovered = *hovered;
                cx.notify();
            }))
            .child(self.render_body(window, cx))
            .when(self.has_text(), |el| {
                let id = if self.shows_preview() {
                    "preview-scrollbar"
                } else {
                    "source-scrollbar"
                };
                el.child(Scrollbar::new(id, self.scroll()).parent_hovered(self.body_hovered))
            });
        let note = truncated.then(|| {
            div()
                .debug_selector(|| "file-viewer-note".into())
                .flex_none()
                .px(px(16.0))
                .py(px(8.0))
                .border_t_1()
                .border_color(theme::hairline())
                .text_size(px(theme::TEXT_XS))
                .text_color(theme::text_muted())
                .child("Showing the first 1 MB. Download the file to see all of it.")
        });
        let panel = div()
            .id("panel")
            .debug_selector(|| "file-viewer-panel".into())
            .occlude()
            .w(px(width))
            .max_h_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded(px(theme::RADIUS_XL))
            .bg(theme::gradient_surface())
            .border_1()
            .border_color(theme::border_light())
            .shadow(theme::floating_shadows())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|viewer, _: &MouseDownEvent, _, _| viewer.pressed_backdrop = false),
            )
            .child(self.render_header(cx))
            .child(body)
            .children(note);
        let panel = appears(panel, "panel-appears", DIALOG, Moves::Overlays);

        let viewer = div()
            .id("file-viewer")
            .role(Role::Dialog)
            .aria_label(self.name.clone())
            .track_focus(&self.focus)
            .absolute()
            .inset_0()
            .size_full()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .p(px(MARGIN))
            .bg(theme::scrim())
            .capture_key_down(cx.listener(Self::on_key_first))
            .on_key_down(cx.listener(Self::on_key))
            // A click that begins and ends beside the panel closes.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|viewer, _: &MouseDownEvent, _, _| viewer.pressed_backdrop = true),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|viewer, _: &MouseUpEvent, window, cx| {
                    if std::mem::take(&mut viewer.pressed_backdrop) {
                        viewer.close(window, cx);
                    }
                }),
            )
            .child(panel)
            .child(self.render_measure(cx));
        appears(viewer, "ground-appears", GROUND, Moves::Overlays)
    }
}

/// What the tests look at.
#[cfg(test)]
impl FileViewer {
    pub(super) fn row_count(&self) -> usize {
        self.laid.as_ref().map_or(0, |laid| laid.rows.len())
    }

    pub(super) fn is_coloured(&self) -> bool {
        self.tokens.is_some()
    }

    pub(super) fn forget_colours(&mut self, cx: &mut Context<Self>) {
        self.tokens = None;
        cx.notify();
    }

    pub(super) fn scrolled_by(&self) -> Pixels {
        -self.scroll().offset().y
    }

    /// Where in the text the topmost row begins, to the line of `words` words.
    pub(super) fn top_text(&self, words: usize) -> Option<usize> {
        let laid = self.laid.as_ref()?;
        let top = laid
            .rows
            .get((self.scrolled_by() / px(ROW_HEIGHT)) as usize)?;
        Some(top.start / (words * "word ".len() + 1))
    }
}
