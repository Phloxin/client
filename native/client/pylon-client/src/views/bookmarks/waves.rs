// The radio waves around the tower: rings of characters that go out from its tip in bursts of three.
//
// Drawn as pictures, not as text. The moving ones are painted once; the window then moves them in the
// scene it has, so nothing is laid out or drawn anew while they run, and they are gone with the page
// they are on.

use std::time::Duration;

use gpui::{Styled, Svg, TimedTransformation, Transformation, px, relative, size, svg};

use super::TOWER;

const RINGS_PER_BURST: usize = 3;
/// Between the rings of a burst.
const RING_GAP_MS: f32 = 420.0;
/// Between the first rings of two bursts.
const BURST_EVERY: Duration = Duration::from_millis(3200);
/// How far a ring gets in a millisecond.
const SPEED: f32 = 0.2;
/// One step every 70 ms.
const STEPS_PER_SECOND: f32 = 1000.0 / 70.0;
/// How long the tip is lit after a burst has left it.
const FLASH: Duration = Duration::from_millis(180);
/// The time after a burst's start that stands still where nothing is to move: all three are out
/// around the tower while stopping clear of the wordmark and heading below it.
const STILL_AT_MS: f32 = RING_GAP_MS * RINGS_PER_BURST as f32;

/// How far a ring gets before the next burst starts.
const STRIDE: f32 = 640.0;
/// How far apart the rings of a burst are.
const RING_GAP: f32 = RING_GAP_MS * SPEED;
/// Enough bursts under way for a window of any size.
const BURSTS_MAX: usize = 4;

/// The column of the tower's tip.
const TIP: i32 = 10;

/// A character's place: how wide and how high.
type Cell = (f32, f32);
/// Of the tower's own size on the start page.
const PAGE_CELL: Cell = (7.8, 15.0);

/// The banner's tower is smaller; its rings keep their proportions to it, in lines of text.
pub(crate) const BANNER_LINE: f32 = 7.5;
const BANNER_CELL: Cell = (4.5, BANNER_LINE);
const BANNER_FIRST_RING: f32 = 4.2;
const BANNER_RING_GAP: f32 = 5.6;
const BANNER_BURST_EVERY: f32 = 30.0;
const BANNER_REACH: f32 = 84.0;
const BANNER_ROWS_OVER_TIP: i32 = 2;

/// How bright a ring is on its way: all of `most` at the tip, nothing at `reach`.
fn brightness(radius: f32, reach: f32, most: f32) -> f32 {
    (1.0 - radius / reach).clamp(0.0, 1.0).powf(1.3) * most
}

/// Whether the tower stands here, counted from its tip. What is seen through its lattice counts.
fn in_tower(column: i32, row: i32) -> bool {
    let Some(line) = usize::try_from(row).ok().and_then(|row| TOWER.get(row)) else {
        return false;
    };
    let from = line.len() - line.trim_start().len();
    let to = line.trim_end().len();
    usize::try_from(column + TIP).is_ok_and(|column| (from..to).contains(&column))
}

/// The stroke of `)`, `/`, `-`, `\` or `(`, whichever lies along the ring here.
fn stroke(dx: f32, dy: f32, (width, height): Cell) -> String {
    let at = |x: f32, y: f32| {
        format!(
            "{:.1} {:.1}",
            dx + (x - 0.5) * width,
            dy + (y - 0.5) * height
        )
    };
    let eighth = (dy.atan2(dx) / std::f32::consts::FRAC_PI_4).round() as i32;
    match eighth.rem_euclid(8) {
        0 => format!("M{}Q{} {}", at(0.35, 0.12), at(0.95, 0.5), at(0.35, 0.88)),
        4 => format!("M{}Q{} {}", at(0.65, 0.12), at(0.05, 0.5), at(0.65, 0.88)),
        1 | 5 => format!("M{}L{}", at(0.12, 0.88), at(0.88, 0.12)),
        3 | 7 => format!("M{}L{}", at(0.12, 0.12), at(0.88, 0.88)),
        _ => format!("M{}L{}", at(0.12, 0.55), at(0.88, 0.55)),
    }
}

/// Rings of these radii, each with its brightness, on a grid whose middle is the tower's tip.
fn rings(
    radii: &[(f32, f32)],
    rows: std::ops::RangeInclusive<i32>,
    cell: Cell,
    free: impl Fn(i32, i32) -> bool,
) -> String {
    let widest = radii.iter().map(|ring| ring.0).fold(0.0, f32::max);
    let columns = (widest / cell.0).ceil() as i32;
    let mut paths = String::new();
    for row in rows {
        for column in -columns..=columns {
            let (dx, dy) = (column as f32 * cell.0, row as f32 * cell.1);
            let away = dx.hypot(dy);
            if away == 0.0 || !free(column, row) {
                continue;
            }
            // Half the place's size along the radius, so that a ring is one character thick whether
            // it crosses columns or rows.
            let half = 0.5 * (dx.abs() * cell.0 + dy.abs() * cell.1) / away;
            let ring = radii.iter().find(|ring| (away - ring.0).abs() <= half);
            if let Some(&(_, bright)) = ring.filter(|ring| ring.1 >= 0.04) {
                let stroke = stroke(dx, dy, cell);
                paths.push_str(&format!(
                    r#"<path d="{stroke}" stroke-opacity="{bright:.2}"/>"#
                ));
            }
        }
    }
    paths
}

/// `left, top, width, height` of what is seen, in pixels from the tip.
fn document(view: [f32; 4], line: f32, content: &str) -> Vec<u8> {
    let [left, top, width, height] = view;
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="{left} {top} {width} {height}"><g fill="none" stroke="#000" stroke-width="{line}" stroke-linecap="round">{content}</g></svg>"##
    )
    .into_bytes()
}

/// A square around the tip, large enough for a ring of this radius.
fn square(radius: f32) -> f32 {
    2.0 * (radius + PAGE_CELL.1)
}

fn page_rings(radii: &[(f32, f32)], free: impl Fn(i32, i32) -> bool) -> Vec<u8> {
    let widest = radii.iter().map(|ring| ring.0).fold(0.0, f32::max);
    let side = square(widest);
    let rows = (widest / PAGE_CELL.1).ceil() as i32;
    let paths = rings(radii, -rows..=rows, PAGE_CELL, free);
    document([-side / 2.0, -side / 2.0, side, side], 1.1, &paths)
}

/// Puts a picture's middle on the tip of the tower it is laid in, which is `line` high per line.
fn on_tip(picture: Svg, side: f32, line: f32) -> Svg {
    picture
        .absolute()
        .left(relative(0.5))
        .ml(px(-side / 2.0))
        .top(px((line - side) / 2.0))
        .size(px(side))
}

/// One ring while one burst follows another. Its picture is that of one place on the way, made
/// smaller and larger.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Leg {
    /// From here to here, in pixels from the tip. Before it has left the tip, less than nothing.
    way: (f32, f32),
    /// Its brightness at both ends; less than nothing is unseen.
    alpha: (f32, f32),
    /// Comes out of the dark quickly, and then keeps its brightness.
    rises: bool,
}

/// All rings that are ever under way at once. After one period each has come to where the leg
/// after it began.
fn legs(reach: f32) -> Vec<Leg> {
    // The later rings of a burst are at different places when a period is over, and all have this
    // brightness then.
    let later = brightness(STRIDE, reach, 0.9).max(0.35);
    let mut legs = Vec::new();
    for burst in 0..BURSTS_MAX {
        for ring in 0..RINGS_PER_BURST {
            let from = STRIDE * burst as f32 - RING_GAP * ring as f32;
            if from >= reach {
                continue;
            }
            let way = (from, from + STRIDE);
            let leg = if burst > 0 {
                // In one line from there to nothing at the reach, and on below it.
                let begun = STRIDE - RING_GAP * ring as f32;
                let at = |radius: f32| later * (reach - radius) / (reach - begun);
                Leg {
                    way,
                    alpha: (at(way.0), at(way.1)),
                    rises: false,
                }
            } else if ring == 0 {
                Leg {
                    way,
                    alpha: (0.9, later),
                    rises: false,
                }
            } else {
                // Unseen until it leaves the tip: the easing has come so far by then.
                let gone = 1.0 - (1.0 + from / STRIDE).powi(5);
                Leg {
                    way,
                    alpha: (-later * gone / (1.0 - gone), later),
                    rises: true,
                }
            };
            legs.push(leg);
        }
    }
    legs
}

/// The rings that go out over the page, for the tower's own element, under its text. `reach` is
/// the way from the tip to the farthest corner.
pub(super) fn moving(reach: f32) -> Vec<Svg> {
    // Where a ring's characters are as large as the tower's: nearer to the tip they are smaller,
    // farther out larger. The wider picture is laid out in half its size, to be half as heavy.
    let near = 224.0;
    let far = 720.0;
    let near_picture = page_rings(&[(near, 1.0)], |_, _| true);
    let mut far_picture = None;
    let mut pictures: Vec<Svg> = legs(reach)
        .into_iter()
        .map(|leg| {
            let (data, radius, side) = if leg.way.0 <= 0.0 {
                (&near_picture, near, square(near))
            } else {
                let data =
                    far_picture.get_or_insert_with(|| page_rings(&[(far, 1.0)], |_, _| true));
                (&*data, far / 2.0, square(far) / 2.0)
            };
            // A picture without a size would not be painted at all.
            let scale = |at: f32| {
                let scale = if at == 0.0 { 0.01 } else { at / radius };
                Transformation::scale(size(scale, scale))
            };
            let mut movement = TimedTransformation::new(BURST_EVERY)
                .from(scale(leg.way.0).with_alpha(leg.alpha.0))
                .to(scale(leg.way.1).with_alpha(leg.alpha.1))
                .with_max_fps(STEPS_PER_SECOND);
            if leg.rises {
                movement = movement.with_alpha_easing(gpui::Easing::EaseOutQuint);
            }
            on_tip(svg().data(data), side, PAGE_CELL.1).with_timed_transformation(movement)
        })
        .collect();
    pictures.push(flash());
    pictures
}

/// Lights up the tip as a burst leaves it.
fn flash() -> Svg {
    let side = PAGE_CELL.1;
    let half = side / 2.0;
    let star = r##"<circle r="3" fill="#000" stroke="none"/><path d="M0 -5L0 5M-4.4 -2.5L4.4 2.5M-4.4 2.5L4.4 -2.5"/>"##;
    let data = document([-half, -half, side, side], 1.2, star);
    let after = 1.0 - BURST_EVERY.as_secs_f32() / FLASH.as_secs_f32();
    let movement = TimedTransformation::new(BURST_EVERY)
        .from(Transformation::alpha(1.0))
        .to(Transformation::alpha(after))
        .with_max_fps(STEPS_PER_SECOND);
    on_tip(svg().data(&data), side, PAGE_CELL.1).with_timed_transformation(movement)
}

fn still_radii(reach: f32) -> Vec<(f32, f32)> {
    (0..RINGS_PER_BURST)
        .map(|ring| (STILL_AT_MS - RING_GAP_MS * ring as f32) * SPEED)
        .map(|radius| (radius, brightness(radius, reach, 0.9)))
        .collect()
}

/// The same rings at one moment, for whoever wants nothing to move.
pub(super) fn still(reach: f32) -> Svg {
    let radii = still_radii(reach);
    let data = page_rings(&radii, |column, row| !in_tower(column, row));
    on_tip(svg().data(&data), square(radii[0].0), PAGE_CELL.1)
}

/// The rings behind the smaller tower of a profile's banner, with a glow around its tip, for an
/// element that is as high as that tower. `glow` is the glow's strength at the tip.
pub(crate) fn banner_rings(glow: f32) -> Svg {
    let reach = BANNER_REACH * BANNER_LINE;
    let mut radii = Vec::new();
    let mut first = BANNER_FIRST_RING;
    while first < BANNER_REACH {
        for ring in 0..RINGS_PER_BURST {
            let radius = (first + ring as f32 * BANNER_RING_GAP) * BANNER_LINE;
            radii.push((radius, brightness(radius, reach, 0.75)));
        }
        first += BANNER_BURST_EVERY;
    }
    let rows = -BANNER_ROWS_OVER_TIP..=TOWER.len() as i32 - 1;
    let paths = rings(&radii, rows, BANNER_CELL, |column, row| {
        !in_tower(column, row)
    });
    let top = -(BANNER_ROWS_OVER_TIP as f32 + 0.5) * BANNER_LINE;
    let height = (TOWER.len() as f32 + BANNER_ROWS_OVER_TIP as f32) * BANNER_LINE;
    let (inner, outer) = (glow, glow * 0.4);
    let glow = format!(
        r##"<defs><radialGradient id="glow" gradientUnits="userSpaceOnUse" cx="0" cy="0" r="220"><stop offset="0" stop-color="#000" stop-opacity="{inner}"/><stop offset=".364" stop-color="#000" stop-opacity="{outer}"/><stop offset="1" stop-color="#000" stop-opacity="0"/></radialGradient></defs><circle r="220" fill="url(#glow)" stroke="none"/>"##
    );
    let data = document(
        [-reach, top, 2.0 * reach, height],
        0.7,
        &format!("{glow}{paths}"),
    );
    svg()
        .data(&data)
        .absolute()
        .left(relative(0.5))
        .ml(px(-reach))
        .bottom_0()
        .w(px(2.0 * reach))
        .h(px(height))
}

/// The tower as it stands on a banner, its tip lit.
pub(crate) fn banner_tower() -> Vec<String> {
    TOWER.iter().map(|line| line.replace('o', "*")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As the window works it out: `EaseOutQuint`, and no alpha below nothing or over one.
    fn alpha(leg: Leg, gone: f32) -> f32 {
        let gone = if leg.rises {
            1.0 - (1.0 - gone).powi(5)
        } else {
            gone
        };
        (leg.alpha.0 + (leg.alpha.1 - leg.alpha.0) * gone).clamp(0.0, 1.0)
    }

    #[test]
    fn a_ring_goes_on_where_it_was_when_the_period_begins_again() {
        for reach in [500.0, 742.0, 1400.0, 2200.0] {
            let legs = legs(reach);
            for leg in &legs {
                let (end, bright) = (leg.way.1, alpha(*leg, 1.0));
                match legs.iter().find(|next| next.way.0 == end) {
                    Some(next) => {
                        assert!(
                            (alpha(*next, 0.0) - bright).abs() < 0.001,
                            "{leg:?} {next:?}"
                        );
                    }
                    None => assert!(end >= reach || bright == 0.0, "{leg:?}"),
                }
            }
        }
    }

    #[test]
    fn a_ring_is_unseen_until_it_leaves_the_tip_and_three_leave_420_ms_apart() {
        let legs = legs(742.0);
        for (ring, leg) in legs.iter().take(RINGS_PER_BURST).enumerate() {
            let leaves = ring as f32 * 420.0 / 3200.0;
            for step in 0..100 {
                let gone = step as f32 / 100.0;
                let at = leg.way.0 + (leg.way.1 - leg.way.0) * gone;
                assert!((at - (gone - leaves) * 640.0).abs() < 0.01);
                if gone < leaves - 0.001 {
                    assert_eq!(alpha(*leg, gone), 0.0, "{ring} at {gone}");
                } else if gone > leaves + 0.01 {
                    assert!(alpha(*leg, gone) > 0.0, "{ring} at {gone}");
                }
            }
        }
    }

    #[test]
    fn no_ring_is_drawn_through_the_tower() {
        assert!(in_tower(0, 0) && !in_tower(1, 0) && !in_tower(0, -1));
        // Between the feet, and beside them.
        assert!(in_tower(-3, 14) && !in_tower(-9, 14) && !in_tower(0, 17));
        let everywhere = rings(&[(45.0, 1.0)], -4..=4, PAGE_CELL, |_, _| true);
        let around = rings(&[(45.0, 1.0)], -4..=4, PAGE_CELL, |column, row| {
            !in_tower(column, row)
        });
        assert!(around.len() < everywhere.len() && !around.is_empty());
    }

    #[test]
    fn still_rings_stop_before_the_wordmark_and_heading() {
        let radii = still_radii(742.0);
        assert_eq!(radii.len(), RINGS_PER_BURST);
        assert!(radii.iter().all(|&(r, _)| r > 0.0));
        // The wordmark begins ~271 px below the tower's tip and the heading at ~348 px.
        let outermost = radii.iter().map(|&(r, _)| r).fold(0.0_f32, f32::max);
        assert!(
            outermost < 270.0,
            "outermost still ring {outermost} crosses the wordmark"
        );
    }
}
