//! Texts are written as they are on the wire, with the selection marked in them: `‸` the caret, `«` the
//! end that stays and `»` the end that moves, so `»x«` is a selection made backwards.

mod characters;
mod composition;
mod editing;
mod moving;
mod pills;
mod query;
mod states;
mod styling;
mod undo;
mod walk;
mod window;
mod wire;

use std::cell::Cell;
use std::ops::Range;
use std::time::Duration;

use super::model::{MultiLineInputModel, Selection};
use super::text::{Mention, RichText, WireMap};
use super::wrap::{Affinity, Wrap};

/// A few characters no font, offset or caret may cut: two UTF-16 units, joined pictures, flags, marks.
const CLUSTERS: &[&str] = &[
    "😀",
    "👨‍👩‍👧‍👦",
    "🏳️‍🌈",
    "🇯🇵",
    "👍🏽",
    "🧑🏿‍🚀",
    "1️⃣",
    "❤️",
    "🫱🏼‍🫲🏿",
    "e\u{301}",
    "o\u{308}\u{323}",
    "中",
    "각",
    "\u{1100}\u{1161}\u{11a8}",
    "नि",
    "क्षि",
    "𝒜",
];

thread_local! {
    static CLOCK: Cell<Duration> = const { Cell::new(Duration::from_secs(1000)) };
}

/// Every edit made here comes 10 ms after the last, well inside the pause that ends a step of typing.
fn tick(model: &mut MultiLineInputModel) {
    wait(model, 10);
}

fn wait(model: &mut MultiLineInputModel, ms: u64) {
    let now = CLOCK.get() + Duration::from_millis(ms);
    CLOCK.set(now);
    model.set_now(now);
}

fn model(marked: &str) -> MultiLineInputModel {
    let mut wire = String::new();
    let (mut anchor, mut head) = (None, None);
    for c in marked.chars() {
        match c {
            '‸' => (anchor, head) = (Some(wire.len()), Some(wire.len())),
            '«' => anchor = Some(wire.len()),
            '»' => head = Some(wire.len()),
            c => wire.push(c),
        }
    }
    let mut model = MultiLineInputModel::from_wire(&wire);
    if let (Some(anchor), Some(head)) = (anchor, head) {
        let map = WireMap::new(model.rich_text());
        model.select(map.to_text(anchor, true), map.to_text(head, true));
    }
    tick(&mut model);
    model
}

fn show(model: &MultiLineInputModel) -> String {
    show_as(model, model.selection())
}

fn show_as(model: &MultiLineInputModel, selection: Selection) -> String {
    let mut out = model.wire();
    let map = WireMap::new(model.rich_text());
    let (anchor, head) = (map.to_wire(selection.anchor), map.to_wire(selection.head));
    if anchor == head {
        out.insert(head, '‸');
        return out;
    }
    let mut marks = [(anchor, '«'), (head, '»')];
    marks.sort_unstable();
    for (at, mark) in marks.into_iter().rev() {
        out.insert(at, mark);
    }
    out
}

/// Keystrokes: one insertion per character.
fn type_in(model: &mut MultiLineInputModel, text: &str) {
    for c in text.chars() {
        tick(model);
        model.type_text(c.encode_utf8(&mut [0; 4]));
    }
}

/// Starts from `marked`, runs `edit`, which must change something, and shows the result.
fn after(marked: &str, edit: impl FnOnce(&mut MultiLineInputModel) -> bool) -> String {
    let mut model = model(marked);
    assert!(edit(&mut model), "nothing changed in {marked:?}");
    check(&model);
    show(&model)
}

fn user(id: &str) -> Mention {
    let mention = Mention::from_id(id).expect("an id of digits");
    assert!(matches!(mention, Mention::User(_)));
    mention
}

fn mentioned(model: &MultiLineInputModel) -> Vec<String> {
    let ids = model
        .mentions()
        .map(|(_, mention)| mention.id().to_string());
    ids.collect()
}

fn undone(model: &mut MultiLineInputModel) -> String {
    assert!(model.undo(), "nothing to undo");
    check(model);
    show(model)
}

fn redone(model: &mut MultiLineInputModel) -> String {
    assert!(model.redo(), "nothing to redo");
    check(model);
    show(model)
}

/// What holds of every text at every moment.
fn check(model: &MultiLineInputModel) {
    let text = model.rich_text();
    let mut last = None;
    for pill in text.pills() {
        assert!(last < Some(pill.at), "pills out of order");
        assert!(
            text.as_str()[pill.at..].starts_with('\u{fffc}'),
            "a pill beside its place"
        );
        last = Some(pill.at);
    }
    let selection = model.selection();
    assert!(!text.as_str().contains('\r'));
    if model.is_composing() {
        let marked = model.marked().expect("an open composition shows text");
        assert!(text.as_str().is_char_boundary(marked.start));
        assert!(text.as_str().is_char_boundary(marked.end));
        assert!(text.as_str().is_char_boundary(selection.head));
        return;
    }
    assert_eq!(model.marked(), None);
    for at in [selection.anchor, selection.head] {
        assert!(
            model.is_stop(at),
            "no caret may stand at {at} of {:?}",
            model.text()
        );
        assert_eq!(model.offset_from_utf16(model.offset_to_utf16(at)), at);
    }
    assert_eq!(
        text,
        &RichText::from_wire(&text.wire()),
        "the text is not what its wire text reads back as"
    );
}

/// Rows of a fixed number of characters, each one wide, as a terminal wraps.
struct Grid {
    rows: Vec<Row>,
}

struct Row {
    range: Range<usize>,
    /// The caret stops in the row, its end included.
    stops: Vec<usize>,
}

impl Grid {
    fn new(model: &MultiLineInputModel, columns: usize) -> Self {
        let mut rows = Vec::new();
        let mut line_start = 0;
        for line in model.text().split('\n') {
            let end = line_start + line.len();
            let mut stops = vec![line_start];
            while *stops.last().expect("never empty") < end {
                let next = model
                    .rich_text()
                    .next_stop(*stops.last().expect("never empty"));
                stops.push(next);
            }
            let mut from = 0;
            loop {
                let to = (from + columns).min(stops.len() - 1);
                rows.push(Row {
                    range: stops[from]..stops[to],
                    stops: stops[from..=to].to_vec(),
                });
                from = to;
                if from + 1 >= stops.len() {
                    break;
                }
            }
            line_start = end + 1;
        }
        Self { rows }
    }
}

impl Wrap for Grid {
    fn row_count(&self) -> usize {
        self.rows.len()
    }

    fn row_range(&self, row: usize) -> Range<usize> {
        self.rows[row].range.clone()
    }

    fn row_at(&self, offset: usize, affinity: Affinity) -> usize {
        let holds = |row: &Row| row.range.start <= offset && offset <= row.range.end;
        match affinity {
            Affinity::Upstream => self.rows.iter().position(holds),
            Affinity::Downstream => self.rows.iter().rposition(holds),
        }
        .expect("every offset is in a row")
    }

    fn x_at(&self, offset: usize, affinity: Affinity) -> f32 {
        let row = &self.rows[self.row_at(offset, affinity)];
        row.stops.partition_point(|&stop| stop < offset) as f32
    }

    fn offset_at(&self, row: usize, x: f32) -> (usize, Affinity) {
        let stops = &self.rows[row].stops;
        let column = (x.max(0.0).round() as usize).min(stops.len() - 1);
        let wraps = self
            .rows
            .get(row + 1)
            .is_some_and(|next| next.range.start == stops[column]);
        let affinity = if wraps {
            Affinity::Upstream
        } else {
            Affinity::Downstream
        };
        (stops[column], affinity)
    }
}

/// A seeded random number generator (mulberry32), so generated cases are the same on every run.
struct Random(u32);

impl Random {
    fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_add(0x6d2b_79f5);
        let mut t = (self.0 ^ (self.0 >> 15)).wrapping_mul(1 | self.0);
        t = t.wrapping_add((t ^ (t >> 7)).wrapping_mul(61 | t)) ^ t;
        t ^ (t >> 14)
    }

    fn below(&mut self, limit: usize) -> usize {
        self.next() as usize % limit
    }

    fn pick<'a, T: ?Sized>(&mut self, list: &[&'a T]) -> &'a T {
        list[self.below(list.len())]
    }
}
