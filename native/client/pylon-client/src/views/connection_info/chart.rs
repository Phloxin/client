// A chart of the last two minutes: its title with the newest values, a grid with its scale, the
// time under it, a line for each of its curves and a dashed one for its limit.

use gpui::{
    AnyElement, App, Bounds, FontWeight, PathBuilder, Pixels, Rgba, TextAlign, TextRun, Window,
    canvas, div, fill, point, prelude::*, px, size,
};
use pylon_client_state::debug::card::{Chart, Colour};
use pylon_ui::theme;

/// The chart without its title.
const HEIGHT: f32 = 70.0;
const TIMES_HEIGHT: f32 = 16.0;
const SCALE_WIDTH: f32 = 32.0;
const LABEL_SIZE: f32 = 10.0;
/// The least room between two lines of the grid, and between two times.
const GRID_SPACE: f64 = 30.0;
const TIMES_SPACE: f64 = 55.0;
/// Seconds between two times.
const TIME_STEPS: [u64; 6] = [1, 5, 10, 15, 30, 60];

pub(super) fn colour(colour: Colour) -> Rgba {
    match colour {
        Colour::Accent => theme::primary(),
        Colour::Blue => theme::info(),
        Colour::Green => theme::success(),
        Colour::Amber => theme::warning(),
        Colour::Red => theme::danger(),
    }
}

/// From where to where a chart's scale goes: its values with a tenth of room around them, and from
/// zero when they come near it.
fn scale(values: impl IntoIterator<Item = f64>) -> (f64, f64) {
    let ends = values.into_iter().fold(None, |ends, value| match ends {
        None => Some((value, value)),
        Some((low, high)) => Some((value.min(low), value.max(high))),
    });
    let Some((low, high)) = ends else {
        return (0.0, 1.0);
    };
    let spread = high - low;
    let room = match (spread > 0.0, high.abs()) {
        (true, _) => spread * 0.1,
        (false, 0.0) => return (0.0, 1.0),
        (false, all) => all,
    };
    let (under, over) = (low - room, high + room);
    let bottom = if low >= 0.0 { under.max(0.0) } else { under };
    let top = if high <= 0.0 { over.min(0.0) } else { over };
    (bottom, top)
}

/// The values the grid has lines at: whole steps of 1, 2, 2.5 or 5 and as many tens, with at least
/// `GRID_SPACE` between them over `length` pixels.
fn grid(low: f64, high: f64, length: f64) -> Vec<f64> {
    let least = (high - low) * GRID_SPACE / length;
    if least <= 0.0 || !least.is_finite() {
        return Vec::new();
    }
    let tens = 10f64.powf(least.log10().floor());
    let steps = [1.0, 2.0, 2.5, 5.0, 10.0].map(|step| step * tens);
    let step = steps.into_iter().find(|step| *step >= least);
    let step = step.unwrap_or(steps[4]);
    let (first, last) = ((low / step).ceil() as i64, (high / step).floor() as i64);
    (first..=last).map(|n| n as f64 * step).collect()
}

/// "2,500", "0.5": what a line of the grid stands for.
fn grid_label(value: f64) -> String {
    let rounded = (value * 1000.0).round() / 1000.0;
    let text = rounded.abs().to_string();
    let (whole, part) = text.split_once('.').unwrap_or((&text, ""));
    let mut grouped = String::new();
    for (at, digit) in whole.chars().enumerate() {
        if at > 0 && (whole.len() - at).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    let sign = if rounded < 0.0 { "-" } else { "" };
    match part {
        "" => format!("{sign}{grouped}"),
        part => format!("{sign}{grouped}.{part}"),
    }
}

/// The moments under a chart, in milliseconds, with at least `TIMES_SPACE` between them.
fn moments(first: u64, last: u64, length: f64) -> Vec<u64> {
    let span = last.saturating_sub(first) as f64;
    if span <= 0.0 || length <= 0.0 {
        return Vec::new();
    }
    let least = span * TIMES_SPACE / length;
    let step = TIME_STEPS.map(|seconds| seconds * 1000);
    let step = step.into_iter().find(|step| *step as f64 >= least);
    let step = step.unwrap_or(120_000);
    (first.div_ceil(step)..=last / step)
        .map(|n| n * step)
        .collect()
}

/// The runs of a curve without a gap in them, as (time, value).
fn runs(times: &[u64], points: &[Option<f64>]) -> Vec<Vec<(u64, f64)>> {
    let mut runs = vec![Vec::new()];
    for (time, point) in times.iter().zip(points) {
        match point {
            Some(value) => runs.last_mut().unwrap().push((*time, *value)),
            None => runs.push(Vec::new()),
        }
    }
    runs.retain(|run| !run.is_empty());
    runs
}

/// `clock` writes the time of a whole minute.
pub(super) fn render(chart: Chart, clock: impl Fn(u64) -> String + 'static) -> AnyElement {
    let legend = chart.curves.iter().map(|curve| {
        let own = colour(curve.colour);
        div()
            .flex()
            .items_center()
            .gap(px(3.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(if curve.over { theme::danger() } else { own })
            .child(div().size(px(7.0)).rounded(px(2.0)).bg(own))
            .child(curve.latest.clone())
    });
    let head = div()
        .flex()
        .items_center()
        .gap(px(theme::SPACE_2))
        .mb(px(1.0))
        .child(
            div()
                .text_size(px(theme::TEXT_XS))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme::text_2())
                .child(chart.title),
        )
        .child(
            div()
                .ml_auto()
                .flex()
                .items_center()
                .gap(px(theme::SPACE_2))
                .text_size(px(LABEL_SIZE))
                .font_features(theme::tabular_nums())
                .children(legend)
                .when(!chart.unit.is_empty(), |el| {
                    el.child(div().text_color(theme::text_3()).child(chart.unit))
                }),
        );
    let drawing = canvas(
        |_, _, _| {},
        move |bounds, (), window, cx| paint(&chart, &clock, bounds, window, cx),
    )
    .w_full()
    .h(px(HEIGHT));
    div()
        .w_full()
        .mt(px(6.0))
        .child(head)
        .child(drawing)
        .into_any_element()
}

fn paint(
    chart: &Chart,
    clock: &impl Fn(u64) -> String,
    bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    if !bounds.intersects(&window.content_mask().bounds) {
        return;
    }
    let plot = Bounds::new(
        point(bounds.left() + px(SCALE_WIDTH), bounds.top()),
        size(
            bounds.size.width - px(SCALE_WIDTH),
            bounds.size.height - px(TIMES_HEIGHT),
        ),
    );
    let (width, height) = (f32::from(plot.size.width), f32::from(plot.size.height));
    let (Some(&first), Some(&last)) = (chart.times.first(), chart.times.last()) else {
        return;
    };
    if width <= 0.0 {
        return;
    }
    let points = chart.curves.iter().flat_map(|curve| &curve.points);
    let (low, high) = scale(points.copied().flatten().chain(chart.limit));
    let across = |time: u64| {
        let span = last.saturating_sub(first).max(1) as f64;
        plot.left() + px((time.saturating_sub(first) as f64 / span) as f32 * width)
    };
    let down = |value: f64| plot.bottom() - px(((value - low) / (high - low)) as f32 * height);

    let mut label = |text: String, right: Option<Pixels>, middle: Option<Pixels>, top: Pixels| {
        let style = window.text_style();
        let run = TextRun {
            color: theme::text_3().into(),
            ..style.to_run(text.len())
        };
        let line = window
            .text_system()
            .shape_line(text.into(), px(LABEL_SIZE), &[run], None);
        let left = match (right, middle) {
            (Some(right), _) => right - line.width(),
            (None, Some(middle)) => {
                let widest = bounds.right() - line.width();
                (middle - line.width() / 2.0).min(widest)
            }
            (None, None) => bounds.left(),
        };
        // A label that cannot be drawn is left out; nothing else depends on it.
        let _ = line.paint(
            point(left, top),
            px(LABEL_SIZE * 1.2),
            TextAlign::Left,
            None,
            window,
            cx,
        );
    };
    let lines = grid(low, high, f64::from(height));
    for &value in &lines {
        // Beside its line, but inside of the chart.
        let top = (down(value) - px(LABEL_SIZE * 0.6))
            .max(bounds.top())
            .min(plot.bottom() - px(LABEL_SIZE));
        label(grid_label(value), Some(plot.left() - px(5.0)), None, top);
    }
    for moment in moments(first, last, f64::from(width)) {
        let seconds = moment / 1000 % 60;
        let text = match seconds {
            0 => clock(moment),
            seconds => format!(":{seconds:02}"),
        };
        label(text, None, Some(across(moment)), plot.bottom() + px(3.0));
    }

    for value in lines {
        let at = point(plot.left(), down(value));
        let line = Bounds::new(at, size(plot.size.width, px(1.0)));
        window.paint_quad(fill(line, theme::border()));
    }
    let mut stroke = |mut path: PathBuilder, at: &[(u64, f64)], color: Rgba| {
        path.move_to(point(across(at[0].0), down(at[0].1)));
        for (time, value) in &at[1..] {
            path.line_to(point(across(*time), down(*value)));
        }
        if let Ok(path) = path.build() {
            window.paint_path(path, color);
        }
    };
    if first == last {
        return;
    }
    for curve in &chart.curves {
        for run in runs(&chart.times, &curve.points) {
            if run.len() > 1 {
                let path = PathBuilder::stroke(px(1.4));
                stroke(path, &run, colour(curve.colour));
            }
        }
    }
    if let Some(limit) = chart.limit {
        // Of quads, which stand on whole pixels: a thin path between two of them would be pale.
        for dash in 0..(width / 8.0).ceil() as usize {
            let left = plot.left() + px(dash as f32 * 8.0);
            let long = px(4.0).min(plot.right() - left);
            let dash = Bounds::new(point(left, down(limit)), size(long, px(1.0)));
            window.paint_quad(fill(dash, theme::danger()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scale_starts_at_zero_when_its_values_come_near_it() {
        assert_eq!(scale([10.0, 110.0]), (0.0, 120.0));
        assert_eq!(scale([1000.0, 1100.0]), (990.0, 1110.0));
        // One value stands in the middle, and nothing but zeros at the bottom.
        assert_eq!(scale([60.0, 60.0]), (0.0, 120.0));
        assert_eq!(scale([0.0]), (0.0, 1.0));
        assert_eq!(scale([]), (0.0, 1.0));
        // Below zero there is room too.
        assert_eq!(scale([-10.0, 10.0]), (-12.0, 12.0));
        assert_eq!(scale([-10.0, 0.0]), (-11.0, 0.0));
    }

    #[test]
    fn a_grid_has_round_values_with_room_between_them() {
        assert_eq!(grid(0.0, 120.0, 54.0), [0.0, 100.0]);
        assert_eq!(grid(0.0, 7000.0, 54.0), [0.0, 5000.0]);
        assert_eq!(grid(-12.0, 12.0, 54.0), [0.0]);
        assert_eq!(grid(0.0, 1.0, 54.0), [0.0, 1.0]);
        assert!(grid(5.0, 5.0, 54.0).is_empty());
    }

    #[test]
    fn a_grids_values_are_grouped_by_the_thousand() {
        assert_eq!(grid_label(0.0), "0");
        assert_eq!(grid_label(5000.0), "5,000");
        assert_eq!(grid_label(1_250_000.0), "1,250,000");
        assert_eq!(grid_label(-20.0), "-20");
        assert_eq!(grid_label(0.1 + 0.2), "0.3");
    }

    #[test]
    fn the_times_are_at_whole_steps_of_the_clock() {
        assert_eq!(moments(1_500, 11_500, 500.0), [5_000, 10_000]);
        assert_eq!(
            moments(1_000, 120_000, 300.0),
            [30_000, 60_000, 90_000, 120_000]
        );
        assert_eq!(moments(0, 119_000, 60.0), [0]);
        assert!(moments(5, 5, 300.0).is_empty());
    }

    #[test]
    fn a_curve_breaks_where_a_value_is_missing() {
        let points = [None, Some(1.0), Some(2.0), None, None, Some(3.0)];
        assert_eq!(
            runs(&[0, 1, 2, 3, 4, 5], &points),
            [vec![(1, 1.0), (2, 2.0)], vec![(5, 3.0)]]
        );
    }
}
