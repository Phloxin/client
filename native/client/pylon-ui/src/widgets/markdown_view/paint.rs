//! Draws a laid out message.

use std::ops::Range;
use std::rc::Rc;

use gpui::{
    App, Bounds, ContentMask, Corners, Edges, Hsla, Pixels, Point, TextAlign, UnderlineStyle,
    Window, fill, point, px, size, underline_y_offset,
};

use super::colors;
use super::inline::{Fragment, PieceKind};
use super::layout::{Drawn, LINE, Layout, Rect, Section};
use crate::theme;

/// Which of the scrollbars the pointer is on or holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Bar {
    pub area: usize,
    pub held: bool,
}

/// All a frame shows of a message.
pub(super) struct Picture {
    pub layout: Rc<Layout>,
    /// The top left corner of the view, on a whole pixel.
    pub origin: Point<Pixels>,
    pub scroll: Vec<f32>,
    pub selected: Range<usize>,
    pub found: Rc<[Range<usize>]>,
    pub current: Option<usize>,
    pub hovered_link: Option<u32>,
    pub bar: Option<Bar>,
}

impl Picture {
    fn bounds(&self, rect: Rect) -> Bounds<Pixels> {
        Bounds::new(
            self.origin + point(px(rect.x), px(rect.y)),
            size(px(rect.width), px(rect.height)),
        )
    }

    /// Draws what of it is within `clip`.
    pub fn draw(&self, clip: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
            let seen = window.content_mask().bounds;
            let top = f32::from(seen.top() - self.origin.y);
            let bottom = f32::from(seen.bottom() - self.origin.y);
            for section in self.layout.sections_in(top..bottom) {
                match section.area {
                    None => self.section(section, 0.0, top..bottom, window, cx),
                    Some(area) => {
                        let bounds = self.bounds(self.layout.areas[area].clip);
                        let scroll = self.scroll.get(area).copied().unwrap_or(0.0);
                        window.with_content_mask(Some(ContentMask { bounds }), |window| {
                            self.section(section, scroll, top..bottom, window, cx);
                        });
                        self.scrollbar(area, scroll, window);
                    }
                }
            }
        });
    }

    fn section(
        &self,
        section: &Section,
        scroll: f32,
        seen: Range<f32>,
        window: &mut Window,
        cx: &mut App,
    ) {
        for shape in self.layout.shapes_in(section, seen.clone()) {
            let mut rect = shape.rect;
            rect.x -= scroll;
            let mut bounds = self.bounds(rect);
            // Lines are equally thick wherever they fall between the pixels.
            let thin = px(window.scale_factor().floor().max(1.0) / window.scale_factor());
            if rect.width == LINE {
                bounds.origin.x = window.pixel_snap(bounds.origin.x);
                bounds.size.width = thin;
            } else if rect.height == LINE {
                bounds.origin.y = window.pixel_snap(bounds.origin.y);
                bounds.size.height = thin;
            }
            let mut quad = fill(bounds, shape.color).corner_radii(px(shape.radius));
            if let Some(color) = shape.border {
                quad = quad.border_widths(px(1.0)).border_color(color);
            }
            window.paint_quad(quad);
        }
        let (left, right) = {
            let mask = window.content_mask().bounds;
            let from = self.origin.x - px(scroll);
            (
                f32::from(mask.left() - from),
                f32::from(mask.right() - from),
            )
        };
        // Letters that lean reach past their place.
        const LEAN: f32 = 20.0;
        let rows: Vec<Drawn> = self
            .layout
            .rows_in(section.rows.clone(), seen.start - 4.0..seen.end + 4.0)
            .map(|i| {
                let from = self.layout.rows[i].left;
                let across = left - from - LEAN..right - from + LEAN;
                self.layout.letters(i, across)
            })
            .collect();
        for row in &rows {
            self.boxes(row, scroll, window);
        }
        for row in &rows {
            self.marks(row, scroll, window);
            self.letters(row, scroll, window, cx);
        }
    }

    /// Behind inline code and mentions.
    fn boxes(&self, drawn: &Drawn, scroll: f32, window: &mut Window) {
        let row = drawn.row;
        let metrics = self.layout.metrics(row);
        for part in drawn.fragments() {
            let ((top, height), color, border, radius): (_, Hsla, _, _) = match part.kind {
                PieceKind::Text => continue,
                PieceKind::Code => (metrics.code, theme::well().into(), 1.0, colors::CODE_RADIUS),
                PieceKind::Pill => (
                    metrics.pill,
                    theme::mention_tint().into(),
                    0.0,
                    theme::RADIUS_MD,
                ),
            };
            let rect = Rect {
                x: row.left + part.x - scroll,
                y: row.top + top,
                width: part.width,
                height,
            };
            // Where the row ends within the box, the box is open.
            let radius = px(radius.min(height / 2.0));
            let (left, right) = (
                if part.first { radius } else { px(0.0) },
                if part.last { radius } else { px(0.0) },
            );
            let line = |drawn: bool| px(if drawn { border } else { 0.0 });
            window.paint_quad(
                fill(self.bounds(rect), color)
                    .corner_radii(Corners {
                        top_left: left,
                        bottom_left: left,
                        top_right: right,
                        bottom_right: right,
                    })
                    .border_widths(Edges {
                        top: line(true),
                        bottom: line(true),
                        left: line(part.first),
                        right: line(part.last),
                    })
                    .border_color(theme::hairline()),
            );
        }
    }

    /// The matches of a search and the selection.
    fn marks(&self, drawn: &Drawn, scroll: f32, window: &mut Window) {
        let row = drawn.row;
        let rect = |span: Range<f32>, inset: f32| Rect {
            x: row.left + span.start - scroll,
            y: row.top + inset,
            width: span.end - span.start,
            height: row.height - 2.0 * inset,
        };
        let first = self.found.partition_point(|m| m.end <= row.text.start);
        for (i, found) in self.found.iter().enumerate().skip(first) {
            if found.start >= row.text.end {
                break;
            }
            let is_current = self.current == Some(i);
            for span in drawn.spans(found) {
                let color = if is_current {
                    colors::found_current()
                } else {
                    colors::found()
                };
                let mut quad = fill(self.bounds(rect(span, 1.0)), color).corner_radii(px(3.0));
                if is_current {
                    quad = quad.border_widths(px(1.0)).border_color(theme::primary());
                }
                window.paint_quad(quad);
            }
        }
        let selected = &self.selected;
        if selected.is_empty() || selected.start > row.text.end || selected.end < row.text.start {
            return;
        }
        let mut spans = drawn.spans(selected);
        if row.breaks && selected.start <= row.text.end && row.text.end < selected.end {
            match spans.last_mut() {
                Some(last) if (last.end - drawn.width).abs() < 0.01 => {
                    last.end += colors::BREAK_WIDTH;
                }
                _ => spans.push(drawn.width..drawn.width + colors::BREAK_WIDTH),
            }
        }
        for span in spans {
            window.paint_quad(fill(self.bounds(rect(span, 0.0)), colors::selection()));
        }
    }

    fn letters(&self, drawn: &Drawn, scroll: f32, window: &mut Window, cx: &mut App) {
        let row = drawn.row;
        let line_height = px(row.height);
        // Text of any size stands on the row's own baseline, and that on a whole pixel.
        let baseline = self.layout.metrics(row).baseline.round();
        let baseline = window.pixel_snap(self.origin.y + px(row.top) + px(baseline));
        let line_top = |part: &Fragment| {
            let (ascent, descent) = (part.shaped.ascent, part.shaped.descent);
            baseline - (line_height - ascent - descent) / 2.0 - ascent
        };
        let left = self.origin.x + px(row.left - scroll);
        for part in drawn.fragments() {
            let at = point(left + px(part.x + part.inset), line_top(part));
            part.shaped
                .paint(at, line_height, TextAlign::Left, None, window, cx)
                .ok();
        }
        let Some((_, link)) = self
            .hovered_link
            .and_then(|link| self.layout.prepared.links.get(link as usize))
        else {
            return;
        };
        for part in drawn.fragments() {
            let range = link.start.max(part.text.start)..link.end.min(part.text.end);
            if part.kind != PieceKind::Text || range.is_empty() {
                continue;
            }
            let (ascent, descent) = (part.shaped.ascent, part.shaped.descent);
            let top = line_top(part) + underline_y_offset(line_height, ascent, descent);
            for span in drawn.spans(&range) {
                window.paint_underline(
                    point(left + px(span.start), top),
                    px(span.end - span.start),
                    &UnderlineStyle {
                        thickness: px(1.0),
                        color: Some(theme::primary().into()),
                        wavy: false,
                    },
                );
            }
        }
    }

    fn scrollbar(&self, area: usize, scroll: f32, window: &mut Window) {
        let thumb = self.layout.areas[area].thumb(scroll);
        let color = match self.bar {
            Some(bar) if bar.area == area && bar.held => theme::primary(),
            Some(bar) if bar.area == area => theme::text_3(),
            _ => theme::border_light(),
        };
        window.paint_quad(fill(self.bounds(thumb), color).corner_radii(px(thumb.height / 2.0)));
    }
}
