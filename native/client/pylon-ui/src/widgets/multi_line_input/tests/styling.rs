use pylon_markdown::{RangeKind, markdown_ranges};

use super::super::style::{Next, PASS_BUDGET, Styler, Styles, TYPING_REST};
use super::*;

/// A styler with a clock on which every pass takes `cost`.
struct Styling {
    styler: Styler,
    model: MultiLineInputModel,
    cost: Duration,
}

impl Styling {
    fn new(marked: &str, cost_ms: u64) -> Self {
        let mut model = model(marked);
        let state = model.take_state();
        model.replace_state(state);
        let mut this = Self {
            styler: Styler::default(),
            model,
            cost: Duration::from_millis(cost_ms),
        };
        this.follow();
        this
    }

    fn follow(&mut self) -> Next {
        let events = self.model.take_events();
        let mut now = Duration::ZERO;
        let cost = self.cost;
        let mut clock = || {
            now += cost;
            now
        };
        let composing = self.model.is_composing();
        self.styler
            .follow(self.model.rich_text(), events, composing, &mut clock)
    }

    fn type_in(&mut self, text: &str) -> Next {
        let mut next = Next::Keep;
        for c in text.chars() {
            type_in(&mut self.model, c.encode_utf8(&mut [0; 4]));
            next = self.follow();
        }
        next
    }

    /// The pass that waited, run elsewhere.
    fn run_waiting(&mut self) {
        let ranges = markdown_ranges(&self.model.wire());
        self.styler.take(self.model.rich_text(), ranges, self.cost);
    }

    /// Every styled stretch, as its kind and the text it covers, in the order of the text.
    fn shown(&self) -> Vec<(RangeKind, String)> {
        shown(self.styler.styles(), &self.model)
    }

    fn is_that_of_the_text(&self) -> bool {
        let fresh = Self::new(&self.model.wire(), 0);
        self.styler.styles() == fresh.styler.styles()
    }
}

fn shown(styles: &Styles, model: &MultiLineInputModel) -> Vec<(RangeKind, String)> {
    let mut all: Vec<_> = styles.spans.iter().chain(&styles.blocks).collect();
    all.sort_by_key(|(range, kind)| (range.start, std::cmp::Reverse(range.end), *kind));
    all.into_iter()
        .map(|(range, kind)| (*kind, model.rich_text().slice(range.clone()).wire()))
        .collect()
}

fn pairs(list: &[(RangeKind, &str)]) -> Vec<(RangeKind, String)> {
    list.iter()
        .map(|&(kind, text)| (kind, text.into()))
        .collect()
}

use RangeKind::*;

#[test]
fn styles_are_found_through_the_tokens_of_pills() {
    for (wire, expected) in [
        (
            "<@1> **b**",
            vec![(Strong, "**b**"), (Marker, "**"), (Marker, "**")],
        ),
        (
            "**a <@123456> b** @everyone",
            vec![
                (Strong, "**a <@123456> b**"),
                (Marker, "**"),
                (Marker, "**"),
            ],
        ),
        (
            "<@1><@22> `é😀` <@3>",
            vec![(InlineCode, "`é😀`"), (Marker, "`"), (Marker, "`")],
        ),
    ] {
        assert_eq!(Styling::new(wire, 0).shown(), pairs(&expected), "{wire}");
    }
}

#[test]
fn blocks_style_every_line_they_reach_and_no_other() {
    let styling = Styling::new("before\n```\na\n\nb\n```\nafter\n> q\n\n# h", 0);
    let text = styling.model.text();
    let mut start = 0;
    let kinds: Vec<Vec<RangeKind>> = text
        .split('\n')
        .map(|line| {
            let range = start..start + line.len();
            start = range.end + 1;
            styling.styler.styles().blocks_of(&range).collect()
        })
        .collect();
    let code = vec![CodeBlock];
    assert_eq!(kinds[0], []);
    for (i, kinds) in kinds[1..6].iter().enumerate() {
        assert_eq!(*kinds, code, "line {}", i + 1);
    }
    assert_eq!(kinds[6], []);
    assert_eq!(kinds[7], [BlockQuote]);
    assert_eq!(*kinds.last().expect("lines"), [Heading]);
}

#[test]
fn a_quick_text_is_styled_on_every_key_and_nothing_waits() {
    let mut styling = Styling::new("‸", 1);
    for c in "**a** `b` <@1> *c".chars() {
        assert_eq!(styling.type_in(&c.to_string()), Next::Cancel);
        assert!(styling.is_that_of_the_text());
    }
    // The last marker closes an italic, and its removal opens it again.
    let count = styling.shown().len();
    styling.type_in("*");
    assert_eq!(styling.shown().len(), count + 3);
    styling.model.backspace();
    styling.follow();
    assert_eq!(styling.shown().len(), count);
}

#[test]
fn after_a_slow_pass_the_styles_only_move_and_the_next_waits_for_a_rest() {
    assert_eq!(PASS_BUDGET, Duration::from_millis(8));
    assert_eq!(TYPING_REST, Duration::from_millis(120));
    let bold = pairs(&[(Strong, "**a**"), (Marker, "**"), (Marker, "**")]);
    let mut styling = Styling::new("‸**a** b", 9);
    assert_eq!(styling.shown(), bold);
    // Before the bold text, inside it, and right behind it.
    assert_eq!(styling.type_in("é **x** "), Next::After(TYPING_REST));
    assert_eq!(styling.shown(), bold);
    for _ in 0..3 {
        styling.model.move_right(false);
    }
    assert_eq!(
        styling.follow(),
        Next::Keep,
        "a move does not start the rest again"
    );
    styling.type_in("cd");
    assert_eq!(styling.shown()[0], (Strong, "**acd**".into()));
    styling.model.move_right(false);
    styling.model.move_right(false);
    styling.type_in("!");
    assert_eq!(styling.shown()[0], (Strong, "**acd**".into()));

    styling.run_waiting();
    assert!(styling.is_that_of_the_text());
    // Still slow, so the next key waits again; once a pass is quick, keys are styled at once.
    assert_eq!(styling.type_in("y"), Next::After(TYPING_REST));
    styling.cost = Duration::from_millis(1);
    styling.run_waiting();
    assert_eq!(styling.type_in("z"), Next::Cancel);
    assert!(styling.is_that_of_the_text());
}

#[test]
fn exactly_the_budget_is_not_slow() {
    let mut styling = Styling::new("a‸", 8);
    assert_eq!(styling.type_in("b"), Next::Cancel);
}

#[test]
fn a_very_long_text_is_not_even_tried_between_two_keys() {
    let mut styling = Styling::new(&format!("**a** {}‸", "x ".repeat(20_000)), 0);
    assert_eq!(styling.shown(), [], "its first pass waits too");
    styling.run_waiting();
    assert_eq!(styling.shown().len(), 3);
    assert_eq!(styling.type_in("y"), Next::After(TYPING_REST));
    assert_eq!(styling.styler.figures().0, Duration::ZERO);
}

#[test]
fn nothing_is_styled_anew_while_an_input_method_composes() {
    for (cost, afterwards) in [(0, Next::Cancel), (20, Next::After(TYPING_REST))] {
        let mut styling = Styling::new("**a** ‸", cost);
        let before = styling.shown();
        styling.model.compose(None, "`x`", None);
        assert_eq!(styling.follow(), Next::Cancel);
        assert_eq!(styling.shown(), before);
        // Its end is enough, even when the text stays as it was.
        styling.model.commit_composition();
        assert_eq!(styling.follow(), afterwards);
        if cost == 0 {
            assert!(styling.is_that_of_the_text());
        }
    }
}

#[test]
fn styling_leaves_text_selection_and_undo_alone() {
    let mut styling = Styling::new("‸", 0);
    let mut plain = model("‸");
    for c in "**a** `x` <@1>".chars() {
        styling.type_in(&c.to_string());
        type_in(&mut plain, &c.to_string());
    }
    assert_eq!(show(&styling.model), show(&plain));
    assert_eq!(styling.model.undo_depth(), plain.undo_depth());
}
