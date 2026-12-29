// Pictures that land in the window itself, with the program behind it and the feed drawing them.

use std::time::Instant;

use super::*;
use crate::views::{
    attachment_inline::height_stamp,
    test_window::{MIA, TestWindow, open},
};

/// The window with General's chat in front, and in it one message with this picture.
fn feed_with<'a>(file: &Attachment, cx: &'a mut TestAppContext) -> TestWindow<'a> {
    let mut model = connected();
    let now = Instant::now();
    let opened = model.act(Action::Tabs(TabAction::OpenChat(id_of(GENERAL))), now);
    let req_id = opened
        .chat
        .into_iter()
        .find_map(|(_, command)| match command {
            ChatCommand::LoadLatest { req_id, .. } => Some(req_id),
            _ => None,
        })
        .expect("the newest page is asked for");
    let latest = ChatEvent::LatestPage {
        req_id,
        channel: id_of(GENERAL),
        result: Ok((vec![message(5, MIA, vec![file.clone()])], true)),
    };
    let _ = model.chat_event(1, latest, now);
    let w = open(model, cx);
    let handle = w.cx.update(|window, _| window.window_handle());
    w.app.update(w.cx, |app, cx| {
        app.give_window(handle);
        cx.notify();
    });
    w.cx.run_until_parked();
    w
}

fn stamp(w: &mut TestWindow<'_>, file: &Attachment) -> u64 {
    let app = ViewApp::live(w.app.clone());
    w.cx.update(|_, cx| height_stamp(&app, &id_of(GENERAL), file, cx))
}

fn comes(w: &mut TestWindow<'_>, file: &Attachment, result: Result<Vec<u8>, RequestError>) {
    let came = ChatEvent::AttachmentBytes {
        url: file.url.clone(),
        result: result.map(Into::into),
    };
    w.app.update(w.cx, |app, cx| app.hear_for_test(came, cx));
    w.cx.run_until_parked();
}

fn png(width: u32, height: u32) -> Vec<u8> {
    let PictureState::Ready(picture) = shown(width, height) else {
        unreachable!()
    };
    pylon_ui::encode_png(&picture.image).unwrap()
}

#[gpui::test]
fn a_picture_fetched_for_the_feed_is_drawn_by_it_at_its_own_size(cx: &mut TestAppContext) {
    let file = picture_file(7);
    let mut w = feed_with(&file, cx);
    let waiting = w.bounds("attachment-picture").unwrap().size;
    assert_eq!(waiting, size(px(380.0), px(260.0)), "its size is not known");
    comes(&mut w, &file, Ok(png(100, 50)));
    let drawn = w.bounds("attachment-picture").unwrap().size;
    assert_eq!(
        drawn,
        size(px(102.0), px(52.0)),
        "with a frame of one pixel"
    );
}

#[gpui::test]
fn a_pictures_size_becoming_known_moves_its_height_stamp_once(cx: &mut TestAppContext) {
    let file = picture_file(7);
    let mut w = feed_with(&file, cx);
    let unknown = stamp(&mut w, &file);
    assert_eq!(stamp(&mut w, &file), unknown);
    comes(&mut w, &file, Ok(png(100, 50)));
    let known = stamp(&mut w, &file);
    assert_ne!(known, unknown);
    w.cx.update(|window, _| window.refresh());
    w.cx.run_until_parked();
    assert_eq!(stamp(&mut w, &file), known);
}

#[gpui::test]
fn a_picture_that_is_refused_or_is_none_says_so_in_its_box(cx: &mut TestAppContext) {
    let file = picture_file(7);
    let mut stamps = Vec::new();
    for result in [Err(refused()), Ok(b"no picture".to_vec())] {
        let mut w = feed_with(&file, cx);
        let unknown = stamp(&mut w, &file);
        comes(&mut w, &file, result);
        assert!(w.shows("attachment-picture-failed") && !w.shows("attachment-card"));
        assert_ne!(stamp(&mut w, &file), unknown);
        stamps.push(stamp(&mut w, &file));
    }
    assert_eq!(stamps[0], stamps[1]);
}
