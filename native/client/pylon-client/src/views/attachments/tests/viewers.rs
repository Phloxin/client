use gpui::{FocusHandle, InteractiveElement, IntoElement, ParentElement, Styled, div, point};
use pylon_client_state::files::{OpenedFrom, VIEWER_IMAGE_MAX_BYTES, VIEWER_TEXT_BYTES, Viewer};

use super::*;
use crate::views::{test_window::MIA, viewers::ViewersView};

/// The window's root: something that has the keyboard, and the viewers over it.
struct Room {
    focus: FocusHandle,
    viewers: Entity<ViewersView>,
}

impl Render for Room {
    fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .track_focus(&self.focus)
            .child(self.viewers.clone())
    }
}

fn room<'a>(desk: &Desk, cx: &'a mut TestAppContext) -> (Entity<Room>, &'a mut VisualTestContext) {
    let app = desk.app();
    window(cx, move |window, cx| {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        Room {
            focus,
            viewers: cx.new(|cx| ViewersView::new(app, cx)),
        }
    })
}

fn has_keyboard(room: &Entity<Room>, cx: &mut VisualTestContext) -> bool {
    cx.update(|window, cx| room.read(cx).focus.is_focused(window))
}

/// Three messages with a picture each, 1 to 3 from the oldest to the newest, the middle one open.
fn gallery(cx: &mut TestAppContext) -> (Desk, Entity<Room>, &mut VisualTestContext) {
    let messages = (1..=3).map(|n| message(10 + n, MIA, vec![picture_file(n)]));
    let desk = Desk::with_messages(messages.collect(), cx);
    let (room, cx) = room(&desk, cx);
    assert!(!shows(cx, "viewer"));
    let open = FileAction::OpenImage {
        channel: id_of(GENERAL),
        message: 12.into(),
        file: 2.into(),
    };
    desk.files(open, cx);
    (desk, room, cx)
}

fn viewed(desk: &Desk, cx: &TestAppContext) -> Option<String> {
    desk.read(cx, |m| match m.chat.viewer.as_ref()? {
        Viewer::Image(view) => Some(view.shown.name.clone()),
        Viewer::File(view) => Some(view.file.filename.clone()),
    })
}

#[gpui::test]
fn the_picture_viewer_opens_steps_and_closes(cx: &mut TestAppContext) {
    let (desk, room, cx) = gallery(cx);
    assert!(shows(cx, "image-viewer"));
    assert!(shows(cx, "image-viewer-counter"));
    assert!(!has_keyboard(&room, cx));
    let named = |cx: &TestAppContext| viewed(&desk, cx).unwrap_or_default();
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
    assert_eq!(named(cx), "3.png");
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
    assert_eq!(named(cx), "3.png", "there is no newer one");
    cx.simulate_keystrokes("home");
    cx.run_until_parked();
    assert_eq!(named(cx), "1.png");
    click(cx, "image-viewer-next");
    assert_eq!(named(cx), "2.png");
    click(cx, "image-viewer-download");
    assert_eq!(calls(cx), ["save_file 100 /files/2 2.png"]);

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(viewed(&desk, cx), None);
    assert!(!shows(cx, "viewer"));
    assert!(has_keyboard(&room, cx));
}

#[gpui::test]
fn a_press_beside_the_picture_closes_and_one_on_it_does_not(cx: &mut TestAppContext) {
    let (desk, _, cx) = gallery(cx);
    have(whole(2), shown(200, 100), cx);
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let picture = place(cx, "image-viewer-picture").unwrap();
    assert_eq!(picture.size, size(px(200.0), px(100.0)));
    cx.simulate_click(picture.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(viewed(&desk, cx).is_some());
    cx.simulate_click(point(px(300.0), px(200.0)), Modifiers::default());
    cx.run_until_parked();
    assert_eq!(viewed(&desk, cx), None);
}

#[gpui::test]
fn a_deleted_picture_stays_open_and_the_next_step_counts_from_its_place(cx: &mut TestAppContext) {
    let (desk, _, cx) = gallery(cx);
    let deleted = ChatEvent::MessageDeleted {
        channel: id_of(GENERAL),
        message_id: 12.into(),
        last_message_id: Some(13.into()),
    };
    desk.hear(deleted, cx);
    assert_eq!(viewed(&desk, cx).as_deref(), Some("2.png"));
    assert!(shows(cx, "image-viewer"));
    assert!(!shows(cx, "image-viewer-counter"), "it has no place now");
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
    assert_eq!(viewed(&desk, cx).as_deref(), Some("3.png"));
    assert!(shows(cx, "image-viewer-counter"));
}

#[gpui::test]
fn the_feeds_copy_stands_in_until_the_whole_picture_is_there(cx: &mut TestAppContext) {
    let (_, _, cx) = gallery(cx);
    let redraw = |cx: &mut VisualTestContext| {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    };
    assert!(!shows(cx, "image-viewer-picture"));
    have(boxed(2), shown(400, 200), cx);
    redraw(cx);
    assert!(shows(cx, "image-viewer-picture"));
    let largest_asked = |of: PictureKey, cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            let asked = &cx.global::<Recorder>().asked;
            let boxes = asked.iter().filter(|(key, ..)| *key == of);
            boxes
                .filter_map(|(.., room)| room.map(|room| room.width.0))
                .max()
        })
    };
    let feed = largest_asked(boxed(2), cx).unwrap();
    assert_eq!(largest_asked(fitted(2), cx), None);

    // Larger than the window: a copy of the size it is shown at, since scaling it on screen is rough.
    have(whole(2), shown(4000, 2000), cx);
    redraw(cx);
    let drawn = place(cx, "image-viewer-picture").unwrap().size.width;
    let asked = largest_asked(fitted(2), cx).unwrap();
    assert!(asked > feed);
    let scale = cx.update(|window, _| window.scale_factor());
    assert!((asked as f32 - f32::from(drawn) * scale).abs() <= 1.0);

    // The feed's own copy stays what it was.
    assert_eq!(largest_asked(boxed(2), cx), Some(feed));
    cx.simulate_keystrokes("right");
    cx.run_until_parked();
    assert_eq!(largest_asked(boxed(2), cx), Some(feed));
    assert!(calls(cx).is_empty());
}

#[gpui::test]
fn the_pictures_a_step_away_are_decoded_ahead(cx: &mut TestAppContext) {
    let (_, _, cx) = gallery(cx);
    let asked = cx.update(|_, cx| cx.global::<Recorder>().asked.clone());
    for n in 1..=3 {
        assert!(asked.iter().any(|(key, ..)| *key == whole(n)), "{n}");
    }
}

#[gpui::test]
fn a_picture_the_viewer_does_not_take_says_so_at_once(cx: &mut TestAppContext) {
    let huge = Attachment {
        size: VIEWER_IMAGE_MAX_BYTES + 1,
        ..picture_file(1)
    };
    let desk = Desk::with_messages(vec![message(11, MIA, vec![huge])], cx);
    let (_, cx) = room(&desk, cx);
    let open = FileAction::OpenImage {
        channel: id_of(GENERAL),
        message: 11.into(),
        file: 1.into(),
    };
    desk.files(open, cx);
    assert!(shows(cx, "image-viewer-failed"));
    assert!(!shows(cx, "image-viewer-counter"), "it is the only one");
}

fn open_text<'a>(
    name: &str,
    cx: &'a mut TestAppContext,
) -> (Desk, Entity<Room>, &'a mut VisualTestContext) {
    let desk = Desk::with_messages(Vec::new(), cx);
    let (room, cx) = room(&desk, cx);
    let open = FileAction::Open {
        channel: id_of(GENERAL),
        file: file(7, name, "text/plain"),
        from: OpenedFrom::Feed,
    };
    desk.files(open, cx);
    (desk, room, cx)
}

#[gpui::test]
fn a_file_cut_at_a_megabyte_says_so_and_its_text_is_copied(cx: &mut TestAppContext) {
    let (desk, room, cx) = open_text("ring.rs", cx);
    assert!(shows(cx, "file-viewer-status"), "it is loading");
    let came = ChatEvent::TextPreviewLoaded {
        file_id: 7.into(),
        max_bytes: VIEWER_TEXT_BYTES,
        result: Ok(("fn main() {}\n".into(), true)),
    };
    desk.hear(came, cx);
    assert!(shows(cx, "file-viewer-row-0"));
    assert!(shows(cx, "file-viewer-note"));
    assert!(!shows(cx, "file-viewer-preview"));
    click(cx, "file-viewer-copy");
    click(cx, "file-viewer-download");
    assert_eq!(
        calls(cx),
        [
            r#"copy_text "fn main() {}\n" None"#,
            "save_file 100 /files/7 ring.rs"
        ]
    );
    click(cx, "file-viewer-close");
    assert_eq!(viewed(&desk, cx), None);
    assert!(has_keyboard(&room, cx));
}

#[gpui::test]
fn a_whole_file_has_no_notice_and_one_that_failed_says_why(cx: &mut TestAppContext) {
    let (desk, _, cx) = open_text("ring.rs", cx);
    desk.text_comes(7, VIEWER_TEXT_BYTES, "fn main() {}\n", cx);
    assert!(shows(cx, "file-viewer-row-0"));
    assert!(!shows(cx, "file-viewer-note"));
    desk.files(FileAction::CloseViewer, cx);
    assert!(!shows(cx, "viewer"));

    let open = FileAction::Open {
        channel: id_of(GENERAL),
        file: file(8, "other.rs", "text/plain"),
        from: OpenedFrom::Feed,
    };
    desk.files(open, cx);
    let failed = ChatEvent::TextPreviewLoaded {
        file_id: 8.into(),
        max_bytes: VIEWER_TEXT_BYTES,
        result: Err(refused()),
    };
    desk.hear(failed, cx);
    assert!(shows(cx, "file-viewer-status"));
    assert!(!shows(cx, "file-viewer-row-0"));
}

#[gpui::test]
fn a_markdown_file_is_prepared_once_for_its_two_tabs(cx: &mut TestAppContext) {
    let (desk, room, cx) = open_text("notes.md", cx);
    desk.text_comes(7, VIEWER_TEXT_BYTES, "# Notes\n\n- one\n", cx);
    let prepared = |cx: &mut VisualTestContext| {
        room.read_with(cx, |room, cx| room.viewers.read(cx).times_prepared())
    };
    assert!(shows(cx, "file-viewer-preview"));
    assert!(!shows(cx, "file-viewer-row-0"));
    assert_eq!(prepared(cx), 1);
    // The tabs are the first thing the Tab key reaches.
    cx.simulate_keystrokes("tab right");
    cx.run_until_parked();
    assert!(shows(cx, "file-viewer-row-0"));
    assert!(!shows(cx, "file-viewer-preview"));
    cx.simulate_keystrokes("left");
    cx.run_until_parked();
    assert!(shows(cx, "file-viewer-preview"));
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert_eq!(prepared(cx), 1);
}

#[gpui::test]
fn a_viewer_the_model_closes_gives_the_keyboard_back(cx: &mut TestAppContext) {
    let (desk, room, cx) = open_text("ring.rs", cx);
    assert!(!has_keyboard(&room, cx));
    // The chat it was opened from is no longer on screen.
    desk.act(Action::Tabs(TabAction::OpenFiles(id_of(GENERAL))), cx);
    assert_eq!(viewed(&desk, cx), None);
    assert!(!shows(cx, "viewer"));
    assert!(has_keyboard(&room, cx));
}

#[gpui::test]
fn a_click_on_the_ground_closes_a_file_and_one_on_its_panel_does_not(cx: &mut TestAppContext) {
    let (desk, _, cx) = open_text("ring.rs", cx);
    click(cx, "file-viewer-panel");
    assert!(viewed(&desk, cx).is_some());
    cx.simulate_click(point(px(10.0), px(10.0)), Modifiers::default());
    cx.run_until_parked();
    assert_eq!(viewed(&desk, cx), None);
}

#[gpui::test]
fn which_tab_of_a_markdown_file_is_shown_is_told_to_the_model(cx: &mut TestAppContext) {
    let (desk, _, cx) = open_text("notes.md", cx);
    desk.text_comes(7, VIEWER_TEXT_BYTES, "# Notes\n", cx);
    let as_source = |cx: &mut VisualTestContext| {
        desk.read(cx, |m| match &m.chat.viewer {
            Some(Viewer::File(view)) => view.as_source,
            _ => panic!("a file is viewed"),
        })
    };
    assert!(!as_source(cx));
    cx.simulate_keystrokes("tab right");
    cx.run_until_parked();
    assert!(as_source(cx));
    cx.simulate_keystrokes("left");
    cx.run_until_parked();
    assert!(!as_source(cx));
}

#[gpui::test]
fn a_previews_picture_from_elsewhere_is_saved_by_the_browser(cx: &mut TestAppContext) {
    let url = "https://example.org/a.png";
    let mut linked = message(11, MIA, vec![picture_file(1)]);
    linked.embeds = vec![pylon_chat_api::Embed {
        title: Some("A page".into()),
        description: None,
        url: None,
        image: Some(pylon_chat_api::EmbedMedia {
            url: url.into(),
            width: None,
            height: None,
        }),
        thumbnail: None,
        video: None,
    }];
    let desk = Desk::with_messages(vec![linked], cx);
    let (_, cx) = room(&desk, cx);
    let open = FileAction::OpenEmbed {
        channel: id_of(GENERAL),
        message: 11.into(),
        embed: 0,
    };
    desk.files(open, cx);
    assert!(
        shows(cx, "image-viewer-counter"),
        "it is among the chat's pictures"
    );
    click(cx, "image-viewer-download");
    assert_eq!(calls(cx), [format!("open_link {url}")]);
    cx.simulate_keystrokes("left");
    cx.run_until_parked();
    click(cx, "image-viewer-download");
    assert_eq!(calls(cx), ["save_file 100 /files/1 1.png"]);
}

#[gpui::test]
fn closing_a_chat_picture_fades_it_out_while_returning_focus_at_once(cx: &mut TestAppContext) {
    use pylon_ui::motion::{MotionSwitches, set_motion};
    cx.update(|cx| set_motion(MotionSwitches::ALL_ON, cx));
    let (desk, room, cx) = gallery(cx);
    have(whole(2), shown(400, 200), cx);
    let frame = |later, cx: &mut VisualTestContext| {
        cx.executor().advance_clock(Duration::from_millis(later));
        let asked = cx.update(|window, cx| window.simulate_next_frame(cx));
        cx.run_until_parked();
        asked > 0
    };
    frame(1000, cx);
    frame(16, cx);
    assert!(!frame(16, cx));
    let full = place(cx, "image-viewer-picture").unwrap().size.width;

    // Closing clears the model and returns focus immediately while the fade-out runs.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(viewed(&desk, cx), None);
    assert!(has_keyboard(&room, cx));
    assert!(shows(cx, "viewer"));
    assert!(shows(cx, "image-viewer"));

    // Mid-way through the picture's fade-out it shrinks, then vanishes before the scrim finishes.
    assert!(frame(90, cx));
    assert!(place(cx, "image-viewer-picture").unwrap().size.width < full);
    assert!(frame(90, cx));
    assert!(!shows(cx, "image-viewer-picture"));
    assert!(shows(cx, "image-viewer"));

    // Once the scrim finishes at 220 ms, the viewer is dropped and asks for no more frames.
    assert!(frame(40, cx));
    assert!(!shows(cx, "viewer"));
    assert!(!frame(16, cx));
}

#[gpui::test]
fn opening_another_picture_during_fade_out_replaces_the_leaving_viewer(cx: &mut TestAppContext) {
    use pylon_ui::motion::{MotionSwitches, set_motion};
    cx.update(|cx| set_motion(MotionSwitches::ALL_ON, cx));
    let (desk, _, cx) = gallery(cx);
    let frame = |later, cx: &mut VisualTestContext| {
        cx.executor().advance_clock(Duration::from_millis(later));
        let asked = cx.update(|window, cx| window.simulate_next_frame(cx));
        cx.run_until_parked();
        asked > 0
    };
    frame(1000, cx);
    frame(16, cx);

    // Dismiss image 2, advance part-way through its fade-out, then open image 3.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(frame(100, cx));
    assert!(shows(cx, "viewer"));

    desk.files(
        FileAction::OpenImage {
            channel: id_of(GENERAL),
            message: 13.into(),
            file: 3.into(),
        },
        cx,
    );
    assert_eq!(viewed(&desk, cx).as_deref(), Some("3.png"));
    assert!(shows(cx, "image-viewer"));

    // Past the old viewer's 220 ms mark, the new viewer must still be open.
    frame(300, cx);
    frame(16, cx);
    assert_eq!(viewed(&desk, cx).as_deref(), Some("3.png"));
    assert!(shows(cx, "image-viewer"));
}
