//! A selection that goes from one text on into others. The owner of the texts is played here: a
//! column of texts, of which some are not drawn, that follows the pointer from text to text.

use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    Context, Entity, IntoElement, Modifiers, MouseButton, ParentElement as _, Pixels, Point,
    Render, Styled as _, TestAppContext, VisualTestContext, Window, div, point, px,
};

use super::super::{
    MarkdownSelection, MarkdownView, PreparedMarkdown, Reach, SelectedEnd, WholeText,
};
use super::{name, prepare};

const LETTER: f32 = 8.4;
const APART: f32 = 100.0;
/// What the texts' places in the order begin with.
const FIRST: u64 = 10;

struct Column {
    texts: Vec<Arc<PreparedMarkdown>>,
    drawn: Vec<bool>,
    ordered: bool,
    selection: MarkdownSelection,
}

impl Render for Column {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.selection.forget_places(cx.entity_id(), cx);
        let texts = self.texts.iter().enumerate();
        div()
            .size_full()
            .relative()
            .children(texts.filter(|(i, _)| self.drawn[*i]).map(|(i, text)| {
                let mut view =
                    MarkdownView::new(("text", i), text.clone(), &self.selection).names(name);
                if self.ordered {
                    view = view.in_order(FIRST + i as u64);
                }
                let place = div().absolute().left(px(0.0)).top(px(APART * i as f32));
                place.w(px(400.0)).child(view)
            }))
    }
}

struct Opened<'a> {
    column: Entity<Column>,
    selection: MarkdownSelection,
    whole: WholeText,
    cx: &'a mut VisualTestContext,
}

fn open<'a>(sources: &[&str], ordered: bool, cx: &'a mut TestAppContext) -> Opened<'a> {
    let (column, cx) = cx.add_window_view(|_, cx| Column {
        texts: sources.iter().map(|text| Arc::new(prepare(text))).collect(),
        drawn: vec![true; sources.len()],
        ordered,
        selection: MarkdownSelection::new(cx),
    });
    cx.run_until_parked();
    let selection = column.read_with(cx, |column, _| column.selection.clone());
    // Which texts and ends it is asked about, and what is selected of them.
    let whole: WholeText = Rc::new(|span, [first, last], _| {
        let ((from, begins), (to, ends)) = (span.first, span.last);
        format!("{from} {begins:?} {first:?} to {to} {ends:?} {last:?}")
    });
    Opened {
        column,
        selection,
        whole,
        cx,
    }
}

fn at(text: usize, letter: usize) -> Point<Pixels> {
    let y = APART * text as f32 + 10.0;
    point(px(letter as f32 * LETTER + 1.0), px(y))
}

impl Opened<'_> {
    fn press(&mut self, at: Point<Pixels>) {
        self.cx.simulate_mouse_move(at, None, Modifiers::default());
        let (left, none) = (MouseButton::Left, Modifiers::default());
        self.cx.simulate_mouse_down(at, left, none);
    }

    fn release(&mut self, at: Point<Pixels>) {
        let (left, none) = (MouseButton::Left, Modifiers::default());
        self.cx.simulate_mouse_up(at, left, none);
    }

    fn drag_to(&mut self, text: usize, reach: Reach) {
        let (selection, whole) = (self.selection.clone(), self.whole.clone());
        self.cx.update(|window, cx| {
            selection.drag_to(FIRST + text as u64, reach, &whole, cx);
            selection.take_keyboard(window, cx);
        });
        self.cx.run_until_parked();
    }

    fn change(&mut self, change: impl FnOnce(&mut Column)) {
        self.column.update(self.cx, |column, cx| {
            change(column);
            cx.notify();
        });
        self.cx.run_until_parked();
    }

    fn selected(&mut self) -> Option<String> {
        let selection = self.selection.clone();
        self.cx.update(|_, cx| selection.selected_text(cx))
    }

    /// What each text would draw as selected.
    fn drawn(&mut self) -> Vec<String> {
        let (column, selection) = (self.column.clone(), self.selection.clone());
        self.cx.update(|_, cx| {
            let texts = column.read(cx).texts.clone();
            let orders = FIRST..;
            let parts = texts.iter().zip(orders).map(|(text, order)| {
                let range = selection.range_at(order, text, cx).unwrap_or_default();
                text.text[range].to_owned()
            });
            parts.collect()
        })
    }
}

const FOUR: [&str; 4] = ["one two", "three four", "five six", "seven eight"];

#[gpui::test]
fn a_drag_goes_on_into_the_texts_below_and_above(cx: &mut TestAppContext) {
    let mut column = open(&FOUR, true, cx);
    column.press(at(1, 6));
    column.drag_to(3, Reach::At(at(3, 5)));
    assert_eq!(column.drawn(), ["", "four", "five six", "seven"]);
    let down = r#"11 Within "four" to 13 Within "seven""#;
    assert_eq!(column.selected().as_deref(), Some(down));
    // Past the text it began in, the other way.
    column.drag_to(0, Reach::At(at(0, 4)));
    assert_eq!(column.drawn(), ["two", "three ", "", ""]);
    let up = r#"10 Within "two" to 11 Within "three ""#;
    assert_eq!(column.selected().as_deref(), Some(up));
    // It stays when the button is up.
    column.release(at(0, 4));
    assert_eq!(column.selected().as_deref(), Some(up));
    column.drag_to(3, Reach::After);
    assert_eq!(column.selected().as_deref(), Some(up));
}

#[gpui::test]
fn an_end_can_be_before_or_after_all_of_a_text(cx: &mut TestAppContext) {
    let mut column = open(&FOUR, true, cx);
    column.press(at(1, 6));
    for (text, reach, drawn) in [
        (3, Reach::Before, ["", "four", "five six", ""]),
        (3, Reach::After, ["", "four", "five six", "seven eight"]),
        (0, Reach::After, ["", "three ", "", ""]),
        (0, Reach::Before, ["one two", "three ", "", ""]),
    ] {
        column.drag_to(text, reach);
        assert_eq!(column.drawn(), drawn, "{text} {reach:?}");
        let span = column.cx.update(|_, cx| {
            let painter = column.column.entity_id();
            column.selection.span_in(painter, cx)
        });
        let far = if reach == Reach::Before {
            SelectedEnd::Before
        } else {
            SelectedEnd::After
        };
        let (own, far) = ((11, SelectedEnd::Within), (FIRST + text as u64, far));
        let span = span.expect("a span");
        let wanted = if text > 1 { (own, far) } else { (far, own) };
        assert_eq!((span.first, span.last), wanted);
    }
}

#[gpui::test]
fn back_in_its_own_text_the_drag_is_that_texts_again(cx: &mut TestAppContext) {
    let mut column = open(&FOUR, true, cx);
    column.press(at(1, 6));
    column.drag_to(2, Reach::After);
    // Under a pointer that stands still, and then with the pointer.
    let selection = column.selection.clone();
    column.cx.update(|_, cx| selection.drag_back(at(1, 9), cx));
    assert_eq!(column.selected().as_deref(), Some("fou"));
    let (left, none) = (MouseButton::Left, Modifiers::default());
    column.cx.simulate_mouse_move(at(1, 8), left, none);
    assert_eq!(column.selected().as_deref(), Some("fo"));
}

#[gpui::test]
fn after_a_double_click_whole_words_are_selected_in_every_text(cx: &mut TestAppContext) {
    let mut column = open(&FOUR, true, cx);
    let position = at(1, 7);
    for click_count in [1, 2] {
        if click_count == 2 {
            column.release(position);
        }
        column.cx.simulate_event(gpui::MouseDownEvent {
            position,
            button: MouseButton::Left,
            click_count,
            ..Default::default()
        });
    }
    column.drag_to(3, Reach::At(at(3, 8)));
    assert_eq!(column.drawn(), ["", "four", "five six", "seven eight"]);
    column.drag_to(0, Reach::At(at(0, 5)));
    assert_eq!(column.drawn(), ["two", "three four", "", ""]);
}

#[gpui::test]
fn ctrl_c_copies_also_when_nothing_of_the_text_it_began_in_is_selected(cx: &mut TestAppContext) {
    let mut column = open(&FOUR, true, cx);
    // Behind its last letter.
    column.press(at(1, 30));
    column.drag_to(2, Reach::At(at(2, 4)));
    column.release(at(2, 4));
    column.cx.simulate_keystrokes("ctrl-c");
    let copied = column.cx.read_from_clipboard().and_then(|it| it.text());
    let wanted = r#"11 Within "" to 12 Within "five""#;
    assert_eq!(copied.as_deref(), Some(wanted));
}

#[gpui::test]
fn the_far_end_may_leave_the_window_but_not_change_its_text(cx: &mut TestAppContext) {
    let mut column = open(&FOUR, true, cx);
    column.press(at(1, 6));
    column.drag_to(3, Reach::At(at(3, 5)));
    column.release(at(3, 5));
    let before = column.selected();
    assert!(before.is_some());
    column.change(|column| column.drawn[2..].fill(false));
    assert_eq!(column.selected(), before);
    // The same words prepared anew, and one between that changes.
    column.change(|column| {
        column.drawn.fill(true);
        column.texts[3] = Arc::new(prepare(FOUR[3]));
        column.texts[2] = Arc::new(prepare("other words"));
    });
    assert_eq!(column.selected(), before);
    column.change(|column| column.texts[3] = Arc::new(prepare("other words")));
    assert_eq!(column.selected(), None);
}

#[gpui::test]
fn a_changed_text_out_of_sight_ends_the_selection_when_it_is_told_of(cx: &mut TestAppContext) {
    let mut column = open(&FOUR, true, cx);
    column.press(at(1, 6));
    column.drag_to(3, Reach::At(at(3, 5)));
    column.release(at(3, 5));
    column.change(|column| column.drawn[3] = false);
    let selection = column.selection.clone();
    let mut tell = |order: u64, text: &str| {
        let text = Arc::new(prepare(text));
        column.cx.update(|_, cx| {
            selection.text_is(order, &text, cx);
            selection.selected_text(cx).is_some()
        })
    };
    assert!(tell(FIRST + 3, FOUR[3]), "the same words");
    assert!(tell(FIRST + 2, "another"), "a text between");
    assert!(!tell(FIRST + 3, "another"));
}

#[gpui::test]
fn texts_without_an_order_are_selected_one_by_one(cx: &mut TestAppContext) {
    let mut column = open(&FOUR, false, cx);
    column.press(at(1, 6));
    column.drag_to(3, Reach::After);
    assert_eq!(column.selected(), None);
    let (left, none) = (MouseButton::Left, Modifiers::default());
    column.cx.simulate_mouse_move(at(3, 2), left, none);
    assert_eq!(column.selected().as_deref(), Some("four"));
}

#[gpui::test]
fn a_press_with_shift_takes_the_end_to_another_text(cx: &mut TestAppContext) {
    let mut column = open(&FOUR, true, cx);
    column.press(at(1, 6));
    column.release(at(1, 6));
    // As an owner does it that hears of the press first.
    let (selection, whole) = (column.selection.clone(), column.whole.clone());
    column.cx.update(|window, cx| {
        selection.extend_to(FIRST + 2, Reach::At(at(2, 4)), &whole, cx);
        let press = gpui::MouseDownEvent {
            position: at(2, 4),
            button: MouseButton::Left,
            modifiers: Modifiers::shift(),
            click_count: 1,
            first_mouse: false,
        };
        window.dispatch_event(gpui::PlatformInput::MouseDown(press), cx);
    });
    column.release(at(2, 4));
    assert_eq!(column.drawn(), ["", "four", "five", ""]);
    // Without Shift another begins.
    column.press(at(3, 0));
    column.release(at(3, 0));
    assert_eq!(column.selected(), None);
}
