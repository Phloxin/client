use std::sync::Arc;

use gpui::{
    Context, Entity, IntoElement, Modifiers, Render, TestAppContext, Window, div, prelude::*,
};

use super::super::*;
use super::*;

struct Host {
    item: AttachmentItem,
    width: f32,
    heard: Heard<AttachmentEvent>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let heard = self.heard.clone();
        div().w(px(self.width)).child(
            AttachmentView::new("file", self.item.clone())
                .on_event(move |event, _, _| heard.borrow_mut().push(*event)),
        )
    }
}

fn open(
    cx: &mut TestAppContext,
    body: AttachmentBody,
) -> (Entity<Host>, Heard<AttachmentEvent>, &mut VisualTestContext) {
    let heard = Heard::default();
    let host = Host {
        item: AttachmentItem {
            name: "readme.md".into(),
            description: Some("What to read first".into()),
            size: Some(2048),
            body,
        },
        width: 600.0,
        heard: heard.clone(),
    };
    let (host, cx) = cx.add_window_view(|_, _| host);
    cx.run_until_parked();
    (host, heard, cx)
}

fn change(host: &Entity<Host>, cx: &mut VisualTestContext, to: impl FnOnce(&mut Host)) {
    host.update(cx, |host, cx| {
        to(host);
        cx.notify();
    });
    cx.run_until_parked();
}

fn file(previews: bool, download: Download, text: TextPreview) -> AttachmentBody {
    AttachmentBody::File {
        glyph: FileGlyph::Text,
        previews,
        download,
        text,
    }
}

fn ready(text: &str, truncated: bool, expanded: bool) -> TextPreview {
    TextPreview::Ready {
        text: Arc::new(PreviewText::new(text, truncated)),
        expanded,
    }
}

#[gpui::test]
fn a_picture_has_its_room_before_it_is_there_and_opens_in_every_state(cx: &mut TestAppContext) {
    let picture_body = |size, picture| AttachmentBody::Picture { size, picture };
    let (host, heard, cx) = open(cx, picture_body(None, PictureState::Loading));
    let room = |cx: &mut VisualTestContext| bounds(cx, "attachment-picture").size;
    assert_eq!(room(cx), inline_box(None));

    // The size alone is enough for the final box.
    let known = Some((200, 100));
    for (size, state, expected) in [
        (known, PictureState::Loading, known),
        (known, PictureState::Ready(picture(50, 25, 1)), known),
        (
            None,
            PictureState::Ready(picture(64, 32, 3)),
            Some((64, 32)),
        ),
        (None, PictureState::Failed, None),
    ] {
        change(&host, cx, |host| host.item.body = picture_body(size, state));
        assert_eq!(room(cx), inline_box(expected));
        click(cx, "attachment-picture");
        assert_eq!(heard.take(), [AttachmentEvent::Open]);
    }

    // A narrow pane makes it smaller, in proportion.
    change(&host, cx, |host| host.width = 190.0);
    let narrow = room(cx);
    assert!(near(narrow.width.into(), 190.0) && near(narrow.height.into(), 130.0));
}

#[gpui::test]
fn a_card_tells_of_the_name_the_eye_and_the_download(cx: &mut TestAppContext) {
    let (host, heard, cx) = open(cx, file(true, Download::Idle, TextPreview::None));
    assert_eq!(bounds(cx, "attachment-card").size.width, px(380.0));
    for (part, event) in [
        ("attachment-name", AttachmentEvent::Open),
        ("attachment-preview", AttachmentEvent::Open),
        ("attachment-download", AttachmentEvent::Download),
    ] {
        click(cx, part);
        assert_eq!(heard.take(), [event], "{part}");
    }

    // A file that no viewer shows has only the download.
    change(&host, cx, |host| {
        host.item.body = file(false, Download::Idle, TextPreview::None)
    });
    assert!(cx.debug_bounds("attachment-preview").is_none());
    click(cx, "attachment-name");
    assert_eq!(heard.take(), []);
    click(cx, "attachment-download");
    assert_eq!(heard.take(), [AttachmentEvent::Download]);

    // One that is on its way cannot be asked for again.
    for share in [Some(0.0), Some(0.4), Some(1.0), None] {
        let body = file(true, Download::Running(share), TextPreview::None);
        change(&host, cx, |host| host.item.body = body);
        click(cx, "attachment-download");
        assert_eq!(heard.take(), []);
    }
}

#[gpui::test]
fn a_long_name_leaves_the_buttons_in_the_card(cx: &mut TestAppContext) {
    let (host, _, cx) = open(cx, file(true, Download::Idle, TextPreview::None));
    // As wide as its letters, so that beside a short name nothing is a link.
    assert!(near(
        bounds(cx, "attachment-name").size.width.into(),
        9.0 * 7.2 + 1.2
    ));
    change(&host, cx, |host| host.item.name = "long".repeat(50).into());
    let [card, name, eye, download] = [
        "attachment-card",
        "attachment-name",
        "attachment-preview",
        "attachment-download",
    ]
    .map(|part| bounds(cx, part));
    assert_eq!(card.size.width, px(380.0));
    assert!(name.right() <= eye.left() && eye.right() <= download.left());
    assert!(download.right() <= card.right());
}

#[gpui::test]
fn a_right_click_asks_for_the_menu_where_it_was(cx: &mut TestAppContext) {
    let (host, heard, cx) = open(cx, file(true, Download::Idle, TextPreview::None));
    let position = at(30.0, 20.0);
    for body in [
        host.read_with(cx, |host, _| host.item.body.clone()),
        AttachmentBody::Picture {
            size: None,
            picture: PictureState::Loading,
        },
    ] {
        change(&host, cx, |host| host.item.body = body);
        cx.simulate_mouse_down(position, MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(position, MouseButton::Right, Modifiers::none());
        assert_eq!(heard.take(), [AttachmentEvent::ContextMenu { position }]);
    }
}

#[gpui::test]
fn a_text_shows_six_lines_until_it_is_asked_for_all(cx: &mut TestAppContext) {
    let lines: String = (0..100).map(|line| format!("line {line}\r\n")).collect();
    let (host, heard, cx) = open(cx, file(true, Download::Idle, TextPreview::Loading));
    let loading = bounds(cx, "attachment-text").size.height;
    // Six rows, the padding and the frame.
    assert_eq!(loading, px(6.0 * 18.0 + 16.0 + 2.0));

    let six = "a\nb\nc\nd\ne\nf\n";
    change(&host, cx, |host| {
        host.item.body = file(true, Download::Idle, ready(six, false, false))
    });
    assert_eq!(bounds(cx, "attachment-text").size.height, loading);
    assert!(cx.debug_bounds("attachment-text-toggle").is_none());

    change(&host, cx, |host| {
        host.item.body = file(true, Download::Idle, ready(&lines, true, false))
    });
    // The note about the rest of the file waits until all that is here is shown.
    assert!(cx.debug_bounds("attachment-text-open").is_none());
    click(cx, "attachment-text-toggle");
    assert_eq!(heard.take(), [AttachmentEvent::ExpandText(true)]);

    change(&host, cx, |host| {
        host.item.body = file(true, Download::Idle, ready(&lines, true, true))
    });
    let whole = bounds(cx, "attachment-text").size.height;
    assert!(whole > px(360.0) && whole < px(430.0), "{whole:?}");
    click(cx, "attachment-text-open");
    click(cx, "attachment-text-toggle");
    assert_eq!(
        heard.take(),
        [AttachmentEvent::Open, AttachmentEvent::ExpandText(false)]
    );
}

#[gpui::test]
fn an_empty_text_shows_nothing_under_its_card(cx: &mut TestAppContext) {
    let (host, _, cx) = open(cx, file(true, Download::Idle, ready("", false, false)));
    assert!(cx.debug_bounds("attachment-text").is_none());
    change(&host, cx, |host| {
        host.item.body = file(true, Download::Idle, TextPreview::None)
    });
    assert!(cx.debug_bounds("attachment-text").is_none());
}

#[test]
fn a_text_of_exactly_six_lines_has_no_more() {
    assert!(!PreviewText::new("1\n2\n3\n4\n5\n6\n", false).has_more());
    assert!(PreviewText::new("1\n2\n3\n4\n5\n6\n7", false).has_more());
    assert!(PreviewText::new("", true).is_empty());
    assert!(!PreviewText::new("\n", false).is_empty());
}

#[gpui::test]
fn only_video_and_audio_can_be_opened_by_the_system(cx: &mut TestAppContext) {
    let (host, heard, cx) = open(cx, file(false, Download::Idle, TextPreview::None));
    let card = |glyph, download| AttachmentBody::File {
        glyph,
        previews: false,
        download,
        text: TextPreview::None,
    };
    for (glyph, offered) in [
        (FileGlyph::Video, true),
        (FileGlyph::Picture, false),
        (FileGlyph::Audio, true),
        (FileGlyph::Text, false),
        (FileGlyph::Other, false),
    ] {
        change(&host, cx, |host| {
            host.item.body = card(glyph, Download::Idle)
        });
        assert_eq!(
            cx.debug_bounds("attachment-open-with").is_some(),
            offered,
            "{glyph:?}"
        );
        if offered {
            click(cx, "attachment-open-with");
            assert_eq!(heard.take(), [AttachmentEvent::OpenWith]);
            // Not while the file is already being fetched.
            let running = card(glyph, Download::Running(Some(0.5)));
            change(&host, cx, |host| host.item.body = running);
            click(cx, "attachment-open-with");
            assert_eq!(heard.take(), []);
        }
    }
}
