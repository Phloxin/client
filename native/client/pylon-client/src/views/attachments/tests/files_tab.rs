use pylon_call_api::ClientEvent;
use pylon_chat_api::FileFilter;
use pylon_client_state::{
    ClientModel,
    chat::layout::Side,
    files::{FILE_SEARCH_DELAY, Viewer},
};

use super::*;
use crate::views::{
    files_tab::FilesTabView,
    test_window::{self, GAMES, ME, MIA},
};

/// What the list was asked for: the number, the search, the type, and the file it goes on after.
type Asked = (u64, String, FileFilter, Option<u64>);

fn lists(desk: &Desk, cx: &mut TestAppContext) -> Vec<Asked> {
    let commands = desk.commands(cx).into_iter();
    commands
        .filter_map(|command| match command {
            ChatCommand::ListChannelFiles {
                req_id,
                query,
                filter,
                before,
                ..
            } => Some((req_id, query, filter, before.as_ref().map(number))),
            _ => None,
        })
        .collect()
}

fn answer(
    desk: &Desk,
    req_id: u64,
    result: Result<(Vec<ChannelFileEntry>, bool), RequestError>,
    cx: &mut TestAppContext,
) {
    let page = ChatEvent::ChannelFilesPage {
        req_id,
        channel: id_of(GENERAL),
        before: None,
        result,
    };
    desk.hear(page, cx);
}

/// General's Files tab in a window, with its first request not answered yet.
fn asked_tab(cx: &mut TestAppContext) -> (Desk, u64, &mut VisualTestContext) {
    let desk = Desk::new(cx);
    desk.act(Action::Tabs(TabAction::OpenFiles(id_of(GENERAL))), cx);
    let asked = lists(&desk, cx);
    let [(req_id, ..)] = asked[..] else {
        panic!("one page is asked for: {asked:?}");
    };
    let app = desk.app();
    let pane = desk.read(cx, |m| m.chat.layout.active_pane_id());
    let (_, cx) = window(cx, |window, cx| {
        FilesTabView::new(app, pane, id_of(GENERAL), window, cx)
    });
    desk.sent(cx);
    (desk, req_id, cx)
}

fn tab(
    rows: Vec<ChannelFileEntry>,
    more: bool,
    cx: &mut TestAppContext,
) -> (Desk, &mut VisualTestContext) {
    let (desk, req_id, cx) = asked_tab(cx);
    answer(&desk, req_id, Ok((rows, more)), cx);
    (desk, cx)
}

fn documents(ids: std::ops::Range<u64>) -> Vec<ChannelFileEntry> {
    ids.rev()
        .map(|n| entry(file(n, &format!("{n}.pdf"), "application/pdf"), MIA))
        .collect()
}

#[gpui::test]
fn a_search_goes_out_as_typed_once_it_rests(cx: &mut TestAppContext) {
    let (desk, cx) = tab(documents(1..4), false, cx);
    // The tab has the keyboard in its search.
    cx.simulate_input("ring");
    cx.run_until_parked();
    let typed = desk.read(cx, |m| m.chat.file_lists[&id_of(GENERAL)].query.clone());
    assert_eq!(typed, "ring");
    assert!(lists(&desk, cx).is_empty());
    desk.wait(FILE_SEARCH_DELAY * 2, cx);
    let asked = lists(&desk, cx);
    let [(req_id, query, FileFilter::All, None)] = &asked[..] else {
        panic!("{asked:?}");
    };
    assert_eq!(query, "ring");
    assert!(shows(cx, "file-3"), "the rows stay until the answer");
    answer(&desk, *req_id, Ok((Vec::new(), false)), cx);
    assert!(shows(cx, "files-empty"));
    assert!(!shows(cx, "file-3"));
}

#[gpui::test]
fn a_type_narrows_the_list(cx: &mut TestAppContext) {
    let (desk, cx) = tab(documents(1..4), false, cx);
    click(cx, "files-type-images");
    let asked = lists(&desk, cx);
    assert!(matches!(&asked[..], [(_, _, FileFilter::Images, None)]));
    click(cx, "files-type-images");
    assert!(lists(&desk, cx).is_empty(), "it is chosen already");
    click(cx, "files-type-all");
    assert!(matches!(
        &lists(&desk, cx)[..],
        [(_, _, FileFilter::All, None)]
    ));
}

#[gpui::test]
fn the_end_of_the_list_asks_for_older_files(cx: &mut TestAppContext) {
    let (desk, cx) = tab(documents(100..150), true, cx);
    assert!(shows(cx, "file-149"));
    assert!(!shows(cx, "file-100"));
    assert!(lists(&desk, cx).is_empty(), "the end is far");

    let at = place(cx, "file-149").unwrap().center();
    let scroll = |lines: f32, cx: &mut VisualTestContext| {
        cx.simulate_event(gpui::ScrollEvent {
            position: at,
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.0), px(lines * -62.0))),
            ..Default::default()
        });
        cx.run_until_parked();
    };
    scroll(35.0, cx);
    let asked = lists(&desk, cx);
    let [(req_id, _, _, Some(100))] = asked[..] else {
        panic!("{asked:?}");
    };
    scroll(35.0, cx);
    assert!(lists(&desk, cx).is_empty(), "one page at a time");
    assert!(shows(cx, "files-loading-more"));

    answer(&desk, req_id, Err(refused()), cx);
    assert!(lists(&desk, cx).is_empty(), "not again by itself");
    assert!(shows(cx, "files-error"));
    click(cx, "files-more");
    let asked = lists(&desk, cx);
    let [(req_id, _, _, Some(100))] = asked[..] else {
        panic!("{asked:?}");
    };
    answer(&desk, req_id, Ok((documents(98..100), false)), cx);
    scroll(35.0, cx);
    assert!(shows(cx, "file-98"));
    assert!(!shows(cx, "files-loading-more"));
    assert!(lists(&desk, cx).is_empty(), "there are no more");
}

#[gpui::test]
fn the_question_before_a_file_is_deleted_stands_in_its_row(cx: &mut TestAppContext) {
    let ours = |n| entry(file(n, "a.pdf", "application/pdf"), ME);
    let (desk, cx) = tab(vec![ours(7), ours(8)], false, cx);
    let deletes = |desk: &Desk, cx: &mut VisualTestContext| {
        let commands = desk.commands(cx).into_iter();
        let deleted = commands.filter_map(|command| match command {
            ChatCommand::DeleteFile { file_id, .. } => Some(number(&file_id)),
            _ => None,
        });
        deleted.collect::<Vec<_>>()
    };
    click(cx, "file-delete-7");
    assert!(shows(cx, "file-yes-7"));
    assert!(!shows(cx, "file-delete-7"));
    assert!(shows(cx, "file-delete-8"), "the other row is as it was");
    assert!(desk.read(cx, |m| m.ui.confirm.is_none()));
    click(cx, "file-no-7");
    assert!(shows(cx, "file-delete-7"));
    assert!(deletes(&desk, cx).is_empty());

    click(cx, "file-delete-7");
    click(cx, "file-yes-7");
    assert_eq!(deletes(&desk, cx), [7]);
    assert!(shows(cx, "file-delete-7"));
    // Its buttons wait for the answer.
    click(cx, "file-delete-7");
    assert!(!shows(cx, "file-yes-7"));
    click(cx, "file-visibility-7");
    assert!(desk.commands(cx).is_empty());
}

#[gpui::test]
fn a_question_goes_with_its_row(cx: &mut TestAppContext) {
    let ours = |n| entry(file(n, "a.pdf", "application/pdf"), ME);
    let (desk, cx) = tab(vec![ours(7), ours(8)], false, cx);
    click(cx, "file-delete-7");
    let reload = |rows, cx: &mut VisualTestContext| {
        desk.files(FileAction::Reload(id_of(GENERAL)), cx);
        let (req_id, ..) = lists(&desk, cx)[0];
        answer(&desk, req_id, Ok((rows, false)), cx);
    };
    reload(vec![ours(8)], cx);
    reload(vec![ours(7), ours(8)], cx);
    assert!(shows(cx, "file-delete-7"));
}

#[gpui::test]
fn only_our_own_files_can_be_changed_and_only_public_ones_have_a_link(cx: &mut TestAppContext) {
    let pdf = |n| file(n, "a.pdf", "application/pdf");
    let rows = vec![
        entry(pdf(1), ME),
        entry(public(pdf(2)), ME),
        entry(pdf(3), MIA),
        entry(public(pdf(4)), MIA),
    ];
    let (desk, cx) = tab(rows, false, cx);
    for (n, ours, open) in [
        (1, true, false),
        (2, true, true),
        (3, false, false),
        (4, false, true),
    ] {
        assert_eq!(shows(cx, &format!("file-visibility-{n}")), ours, "{n}");
        assert_eq!(shows(cx, &format!("file-delete-{n}")), ours, "{n}");
        assert_eq!(shows(cx, &format!("file-link-{n}")), open, "{n}");
        assert_eq!(shows(cx, &format!("file-public-{n}")), open, "{n}");
    }
    click(cx, "file-link-4");
    let copied = r#"copy_text "https://pylon.example/files/4" Some("Link copied")"#;
    assert_eq!(calls(cx), [copied]);
    click(cx, "file-download-3");
    assert_eq!(calls(cx), ["save_file 100 /files/3 a.pdf"]);
    desk.commands(cx);
    for (n, public) in [(1, true), (2, false)] {
        click(cx, &format!("file-visibility-{n}"));
        let commands = desk.commands(cx);
        assert!(
            matches!(&commands[..], [ChatCommand::SetFilePublic { public: to, .. }] if *to == public),
            "{commands:?}"
        );
    }
}

#[gpui::test]
fn a_picture_and_a_text_open_in_their_viewers_and_a_film_does_not(cx: &mut TestAppContext) {
    let rows = vec![
        entry(picture_file(1), MIA),
        entry(file(2, "ring.rs", "text/plain"), MIA),
        entry(file(3, "film.ts", "video/mp2t"), MIA),
    ];
    let (desk, cx) = tab(rows, false, cx);
    let viewed = |cx: &mut VisualTestContext| {
        desk.read(cx, |m| match &m.chat.viewer {
            Some(Viewer::Image(view)) => view.shown.name.clone(),
            Some(Viewer::File(view)) => view.file.filename.clone(),
            None => String::new(),
        })
    };
    click(cx, "file-open-1");
    assert_eq!(viewed(cx), "1.png");
    desk.files(FileAction::CloseViewer, cx);
    click(cx, "file-open-2");
    assert_eq!(viewed(cx), "ring.rs");
    if crate::views::media::file_player_available() {
        assert!(shows(cx, "file-open-3"));
    } else {
        assert!(!shows(cx, "file-open-3"));
    }
}

#[gpui::test]
fn a_row_draws_its_picture_from_the_program(cx: &mut TestAppContext) {
    let rows = vec![
        entry(picture_file(1), MIA),
        entry(file(2, "ring.rs", "text/plain"), MIA),
    ];
    let (_, cx) = tab(rows, false, cx);
    let asked = cx.update(|_, cx| cx.global::<Recorder>().asked.clone());
    assert!(!asked.is_empty());
    assert!(asked.iter().all(|(key, ..)| *key == thumbnail(1)));
}

#[gpui::test]
fn a_list_that_failed_says_why_and_is_asked_for_again(cx: &mut TestAppContext) {
    let (desk, req_id, cx) = asked_tab(cx);
    assert!(shows(cx, "files-empty"), "it says that it is loading");
    answer(&desk, req_id, Err(refused()), cx);
    assert!(shows(cx, "files-error"));
    click(cx, "files-retry");
    let asked = lists(&desk, cx);
    let [(req_id, ..)] = asked[..] else {
        panic!("{asked:?}");
    };
    answer(&desk, req_id, Ok((documents(1..3), false)), cx);
    assert!(!shows(cx, "files-error"));
    assert!(shows(cx, "file-2"));
}

/// The whole window with a Files tab, whose search has the keyboard, made narrower step by step.
fn narrowed(model: ClientModel, from: u32, to: u32, cx: &mut TestAppContext) {
    let mut w = test_window::open_sized(model, from as f32, 800.0, cx);
    w.tab(TabAction::OpenFiles(id_of(GENERAL)));
    assert!(w.shows("files-search"));
    for width in (to..=from).rev().step_by(4) {
        w.cx.simulate_resize(size(px(width as f32), px(800.0)));
        w.cx.run_until_parked();
    }
}

/// Both are within what the program lets its user do: the widest sidebar, and a window down to its
/// least width.
#[gpui::test]
fn two_panes_beside_the_widest_sidebar_are_drawn_down_to_the_least_window(cx: &mut TestAppContext) {
    let mut model = connected();
    let now = Instant::now();
    let mut settings = (*model.core.settings).clone();
    settings.interface.sidebar_width = pylon_ui::theme::SIDEBAR_MAX_WIDTH;
    let _ = model.event(ClientEvent::Settings(Arc::new(settings)), now);
    for channel in [GENERAL, GAMES] {
        let _ = model.act(Action::Tabs(TabAction::OpenChat(id_of(channel))), now);
        let tab = model.chat.layout.active_tab().expect("its tab").id;
        let _ = model.act(Action::Tabs(TabAction::Pin(tab)), now);
        if channel == GAMES {
            let side = Side::Right;
            let _ = model.act(Action::Tabs(TabAction::Split { tab, side }), now);
        }
    }
    assert_eq!(model.chat.layout.panes().len(), 2);
    narrowed(model, 1280, 720, cx);
}

/// A tiling compositor does not ask a window for its least size.
#[gpui::test]
fn a_tile_too_narrow_for_the_search_that_has_the_keyboard_is_drawn(cx: &mut TestAppContext) {
    narrowed(connected(), 720, 200, cx);
}
