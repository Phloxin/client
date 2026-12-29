use gpui::{Context, IntoElement, MouseButton, ParentElement, Styled, div};
use pylon_client_state::{
    OpenMenu,
    chat::desk::TEXT_PREVIEW_BYTES,
    files::{INLINE_IMAGE_MAX_BYTES, VIEWER_IMAGE_MAX_BYTES, Viewer},
};

use super::*;
use crate::views::{
    attachment_inline::{height_stamp, render},
    test_window::MIA,
};

const TEXT_BYTES: usize = TEXT_PREVIEW_BYTES as usize;

/// In a feed's place: draws one file of a message, or nothing while it is scrolled away.
struct Page {
    app: ViewApp,
    file: Attachment,
    away: bool,
    stamp: u64,
    renders: usize,
}

impl Render for Page {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.renders += 1;
        let (view, channel) = (cx.entity_id(), id_of(GENERAL));
        self.stamp = height_stamp(&self.app, &channel, &self.file, cx);
        let row = (!self.away)
            .then(|| render(&self.app, view, &channel, &5.into(), &self.file, window, cx));
        div()
            .size_full()
            .flex()
            .flex_col()
            .items_start()
            .children(row)
    }
}

fn page(file: Attachment, cx: &mut TestAppContext) -> (Desk, Entity<Page>, &mut VisualTestContext) {
    let desk = Desk::with_messages(vec![message(5, MIA, vec![file.clone()])], cx);
    let app = desk.app();
    let feed = app.clone();
    let (page, cx) = window(cx, move |_, cx| {
        // As the feed does: redrawn when something of its chat changed.
        feed.subscribe(cx, |_, _, cx| cx.notify()).detach();
        Page {
            app,
            file,
            away: false,
            stamp: 0,
            renders: 0,
        }
    });
    desk.sent(cx);
    (desk, page, cx)
}

fn stamp(page: &Entity<Page>, cx: &VisualTestContext) -> u64 {
    page.read_with(cx, |page, _| page.stamp)
}

fn asked_for(key: &PictureKey, cx: &mut VisualTestContext) -> usize {
    cx.update(|_, cx| {
        let asked = &cx.global::<Recorder>().asked;
        asked.iter().filter(|(asked, ..)| asked == key).count()
    })
}

#[gpui::test]
fn a_picture_is_asked_for_in_every_render_and_drawn_when_it_lands(cx: &mut TestAppContext) {
    let (_, page, cx) = page(picture_file(7), cx);
    let renders = page.read_with(cx, |page, _| page.renders);
    assert_eq!(asked_for(&boxed(7), cx), renders);
    let (_, by, _) = cx.update(|_, cx| cx.global::<Recorder>().asked[0].clone());
    assert_eq!(by, page.entity_id(), "the feed is the one to be told");
    redraw(&page, cx);
    assert_eq!(asked_for(&boxed(7), cx), renders + 1);

    // Not known yet, the picture has the largest box, so that it can only take room away.
    let before = stamp(&page, cx);
    let room = place(cx, "attachment-picture").unwrap().size;
    assert_eq!(room, size(px(380.0), px(260.0)));

    have(boxed(7), shown(100, 50), cx);
    redraw(&page, cx);
    let room = place(cx, "attachment-picture").unwrap().size;
    assert_eq!(room, size(px(102.0), px(52.0)), "with a frame of one pixel");
    assert_ne!(stamp(&page, cx), before);
    let known = stamp(&page, cx);
    redraw(&page, cx);
    assert_eq!(stamp(&page, cx), known);
}

#[gpui::test]
fn a_picture_that_failed_says_so_and_a_click_asks_for_it_again(cx: &mut TestAppContext) {
    let (desk, page, cx) = page(picture_file(7), cx);
    let before = stamp(&page, cx);
    have(
        boxed(7),
        PictureState::Failed("it is no picture".into()),
        cx,
    );
    redraw(&page, cx);
    assert!(shows(cx, "attachment-picture-failed"));
    assert!(!shows(cx, "attachment-card"));
    assert_ne!(stamp(&page, cx), before, "the feed has looked again since");

    click(cx, "attachment-picture");
    assert_eq!(calls(cx), ["retry_picture /files/7"]);
    assert!(matches!(&desk.sent(cx)[..], [open] if open.contains("OpenImage")));

    // It works this time.
    let card = stamp(&page, cx);
    have(boxed(7), shown(100, 50), cx);
    redraw(&page, cx);
    assert!(shows(cx, "attachment-picture"));
    assert_ne!(stamp(&page, cx), card);
    click(cx, "attachment-picture");
    assert!(calls(cx).is_empty(), "one that is there is only opened");
}

#[gpui::test]
fn a_picture_too_large_for_the_feed_is_a_card(cx: &mut TestAppContext) {
    let file = Attachment {
        size: INLINE_IMAGE_MAX_BYTES + 1,
        ..picture_file(7)
    };
    let (_, page, cx) = page(file, cx);
    let small = cx.update(|_, cx| {
        let app = page.read(cx).app.clone();
        height_stamp(&app, &id_of(GENERAL), &picture_file(7), cx)
    });
    have(boxed(7), PictureState::TooLarge, cx);
    redraw(&page, cx);
    assert!(shows(cx, "attachment-card"));
    assert_ne!(stamp(&page, cx), small);
    assert!(shows(cx, "attachment-preview"), "the viewer takes it");

    page.update(cx, |page, cx| {
        page.file.size = VIEWER_IMAGE_MAX_BYTES + 1;
        cx.notify();
    });
    cx.run_until_parked();
    assert!(!shows(cx, "attachment-preview"));
}

fn fetches(desk: &Desk, cx: &mut TestAppContext) -> usize {
    let sent = desk.sent(cx);
    let fetch = |sent: &&String| sent.contains("FetchPreview");
    sent.iter().filter(fetch).count()
}

#[gpui::test]
fn a_text_is_fetched_once_shows_six_lines_and_stays_open_out_of_sight(cx: &mut TestAppContext) {
    let (desk, page, cx) = page(file(7, "notes.txt", "text/plain"), cx);
    // The first render came before the page's own look at what was sent.
    let asked = desk.commands(cx);
    let asks = |command: &&ChatCommand| matches!(command, ChatCommand::FetchTextPreview { max_bytes, .. } if *max_bytes == TEXT_BYTES);
    assert_eq!(asked.iter().filter(asks).count(), 1);
    redraw(&page, cx);
    assert_eq!(fetches(&desk, cx), 0);
    let height = |cx: &mut VisualTestContext| place(cx, "attachment-text").unwrap().size.height;
    let six_lines = px(6.0 * 18.0 + 16.0 + 2.0);
    assert_eq!(height(cx), six_lines, "the room is held");
    let waiting = stamp(&page, cx);

    let text: String = (1..=10).map(|n| format!("line {n}\n")).collect();
    desk.text_comes(7, TEXT_BYTES, &text, cx);
    let closed = (stamp(&page, cx), height(cx));
    assert_ne!(closed.0, waiting);
    assert!(closed.1 > six_lines, "six lines and the way to the others");
    assert!(closed.1 < six_lines + px(40.0));

    click(cx, "attachment-text-toggle");
    let opened = (stamp(&page, cx), height(cx));
    assert_ne!(opened.0, closed.0);
    assert_eq!(opened.1, closed.1 + px(4.0 * 18.0));

    // Scrolled away and back.
    for away in [true, false] {
        page.update(cx, |page, cx| {
            page.away = away;
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(shows(cx, "attachment-text"), !away);
        assert_eq!(stamp(&page, cx), opened.0);
    }
    assert_eq!(height(cx), opened.1);
    assert_eq!(fetches(&desk, cx), 0);

    click(cx, "attachment-text-toggle");
    assert_eq!((stamp(&page, cx), height(cx)), closed);
}

#[gpui::test]
fn a_text_that_cannot_be_read_says_so_on_its_card(cx: &mut TestAppContext) {
    let (desk, page, cx) = page(file(7, "notes.txt", "text/plain"), cx);
    assert!(shows(cx, "attachment-text"));
    let waiting = stamp(&page, cx);
    let failed = ChatEvent::TextPreviewLoaded {
        file_id: 7.into(),
        max_bytes: TEXT_BYTES,
        result: Err(refused()),
    };
    desk.hear(failed, cx);
    assert!(!shows(cx, "attachment-text"));
    assert!(shows(cx, "attachment-card"));
    assert!(shows(cx, "attachment-text-failed"));
    assert_ne!(stamp(&page, cx), waiting);
    desk.sent(cx);
    redraw(&page, cx);
    assert_eq!(fetches(&desk, cx), 0, "it is not asked for again by itself");
}

#[gpui::test]
fn a_click_on_a_picture_opens_the_viewer_on_it(cx: &mut TestAppContext) {
    let (desk, page, cx) = page(picture_file(7), cx);
    have(boxed(7), shown(100, 50), cx);
    redraw(&page, cx);
    click(cx, "attachment-picture");
    let viewed = desk.read(cx, |m| match &m.chat.viewer {
        Some(Viewer::Image(view)) => Some(view.shown.url.clone()),
        _ => None,
    });
    assert_eq!(viewed.as_deref(), Some("/files/7"));
}

#[gpui::test]
fn a_text_files_events_reach_the_model_and_the_program(cx: &mut TestAppContext) {
    let (desk, _, cx) = page(file(7, "ring.rs", "text/plain"), cx);
    click(cx, "attachment-name");
    let viewed = desk.read(cx, |m| match &m.chat.viewer {
        Some(Viewer::File(view)) => Some(view.file.filename.clone()),
        _ => None,
    });
    assert_eq!(viewed.as_deref(), Some("ring.rs"));

    click(cx, "attachment-download");
    assert_eq!(calls(cx), ["save_file 100 /files/7 ring.rs"]);

    press(cx, "attachment-card", MouseButton::Right);
    let menu = desk.read(cx, |m| m.ui.open_menu.clone());
    let expected = OpenMenu::File {
        channel: id_of(GENERAL),
        message: 5.into(),
        file: 7.into(),
    };
    assert_eq!(menu, Some(expected));
}

#[gpui::test]
fn a_film_is_opened_by_the_program(cx: &mut TestAppContext) {
    let (_, _, cx) = page(file(7, "demo.mp4", "video/mp4"), cx);
    if crate::views::media::file_player_available() {
        assert!(shows(cx, "film-card-7"));
        assert!(cx.update(|_, cx| {
            crate::views::media::try_player(cx).is_none_or(|p| p.read(cx).active_key().is_none())
        }));
    } else {
        click(cx, "attachment-open-with");
        assert_eq!(calls(cx), ["open_with_system 100 /files/7"]);
    }
}

#[gpui::test]
fn a_file_no_viewer_takes_offers_only_its_download(cx: &mut TestAppContext) {
    let (desk, _, cx) = page(file(7, "all.zip", "application/zip"), cx);
    assert!(!shows(cx, "attachment-preview"));
    assert!(!shows(cx, "attachment-text"));
    assert!(!shows(cx, "attachment-open-with"));
    click(cx, "attachment-name");
    assert!(desk.sent(cx).is_empty());
}

#[gpui::test]
fn a_download_under_way_waits_with_its_button(cx: &mut TestAppContext) {
    let (desk, _, cx) = page(file(7, "all.zip", "application/zip"), cx);
    let download = FileAction::Download {
        channel: id_of(GENERAL),
        url: "/files/7".into(),
        filename: "all.zip".into(),
        dest: "/tmp/all.zip".into(),
    };
    desk.files(download, cx);
    click(cx, "attachment-download");
    assert!(calls(cx).is_empty());
    let done = desk.read(cx, |m| *m.chat.downloads.keys().next().unwrap());
    let finished = ChatEvent::DownloadFinished {
        req_id: done,
        filename: "all.zip".into(),
        result: Ok("/tmp/all.zip".into()),
    };
    desk.hear(finished, cx);
    click(cx, "attachment-download");
    assert_eq!(calls(cx).len(), 1);
}

#[test]
fn the_room_of_a_feeds_picture_is_counted_in_the_pixels_the_window_draws_it_in() {
    for (scale, width, height) in [
        (1.0, 378, 258),
        // The frame is one device pixel here, not one and a half.
        (1.5, 568, 388),
        // And two here, not one and three quarters.
        (1.75, 661, 451),
        (2.0, 756, 516),
    ] {
        let room = crate::views::attachment_inline::attachments::feed_picture_room(scale);
        assert_eq!((room.width.0, room.height.0), (width, height), "at {scale}");
    }
}
