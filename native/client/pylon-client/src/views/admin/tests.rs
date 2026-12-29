//! The pages through their real elements: what each control asks of the server, and what is drawn of the
//! answer.

use std::{sync::Arc, time::Instant};

use gpui::{TestAppContext, px};
use pylon_call_api::{ClientCommand, ClientEvent, VoiceInfo};
use pylon_chat_api::{
    AdminAnswer, AdminAsk, ChannelAdmin, ChannelEdit, ChatEvent, Invite, Overwrite, OverwriteKind,
    Permissions, RegistrationMode, RequestError, ServerFacts,
};
use pylon_client_state::{ClientModel, OpenMenu, TabAction, chat::layout::Content};

use super::*;
use crate::{
    fixture::apply_fixture,
    views::{
        crop_dialog::tests::pick,
        pane_layout::channel_picture,
        roles_popup::tests::{Asked, window},
        test_window::{GENERAL, ME, MIA, TestWindow, client_of, id_of, open_sized},
    },
};

const START_MS: u64 = 1_700_000_000_000;
/// The first ban of the fixtures' server, and its newest invite.
const HARSH: u64 = 41;
const INVITE: u64 = 403;
const GAMES: u64 = 101;
const CREW: u64 = 5;

/// A preset with the server behind it that answers.
fn served<'a>(preset: &str, width: f32, cx: &'a mut TestAppContext) -> TestWindow<'a> {
    let now = Instant::now();
    let mut model = ClientModel::new_at(now, START_MS);
    apply_fixture(&mut model, preset, now, START_MS).unwrap();
    let w = open_sized(model, width, 1000.0, cx);
    w.app
        .update(w.cx, |app, cx| app.serve_for_test(START_MS, cx));
    w.cx.run_until_parked();
    w
}

fn details(rights: Permissions, cx: &mut TestAppContext) -> (TestWindow<'_>, Asked) {
    on_page(Content::ChannelDetails(id_of(GENERAL)), rights, cx)
}

/// The page with nobody behind it: what is asked stays unanswered.
fn on_page(page: Content, rights: Permissions, cx: &mut TestAppContext) -> (TestWindow<'_>, Asked) {
    let (mut w, asked) = window(rights, 0, cx);
    asked.take();
    w.tab(TabAction::Open(page));
    (w, asked)
}

fn hear(w: &mut TestWindow<'_>, event: ChatEvent) {
    w.app.update(w.cx, |app, cx| app.hear_for_test(event, cx));
    w.cx.run_until_parked();
}

fn hear_core(w: &mut TestWindow<'_>, event: ClientEvent) {
    w.app
        .update(w.cx, |app, cx| app.hear_core_for_test(event, cx));
    w.cx.run_until_parked();
}

fn set(w: &mut TestWindow<'_>, admin: ChannelAdmin) {
    let channel = id_of(GENERAL);
    hear(w, ChatEvent::ChannelAdminChanged { channel, admin });
}

fn edit(edit: ChannelEdit) -> AdminAsk {
    AdminAsk::EditChannel {
        channel: id_of(GENERAL),
        edit,
    }
}

fn overwrite(kind: OverwriteKind, id: u64) -> Overwrite {
    Overwrite {
        kind,
        id: id.into(),
        allow: Permissions::default(),
        deny: Permissions::default(),
    }
}

// ── The details of a channel ───────────────────────────────────────────────

#[gpui::test]
fn a_channel_is_renamed_and_the_editor_closes_when_the_server_took_it(cx: &mut TestAppContext) {
    let mut w = served("channel-details", 1280.0, cx);
    w.click("edit-channel-name");
    // All of the name is selected: what is typed takes its place.
    w.type_text("Board games");
    w.keys("enter");
    assert!(!w.shows("channel-name-editor") && w.shows("channel-name"));
    let name = w.model(|m| m.channel_details(&id_of(GAMES)).unwrap().name);
    assert_eq!(name, "Board games");
}

#[gpui::test]
fn a_name_that_cannot_be_says_why_and_escape_leaves_it_as_it_was(cx: &mut TestAppContext) {
    let (mut w, asked) = details(Permissions::MANAGE_CHANNELS, cx);
    w.click("edit-channel-name");
    assert!(!w.shows("channel-name-count"));
    w.type_text(&"n".repeat(101));
    assert!(w.shows("channel-name-count"));
    w.click("channel-name-save");
    assert!(w.shows("channel-name-error"));
    // The keyboard is still in the field, and typing takes the error away.
    w.keys("backspace");
    assert!(!w.shows("channel-name-error"));
    w.keys("escape");
    assert!(w.shows("channel-name"));
    assert_eq!(asked.take(), []);
}

#[gpui::test]
fn while_a_name_is_being_saved_nothing_is_typed_or_closed(cx: &mut TestAppContext) {
    let (mut w, asked) = details(Permissions::MANAGE_CHANNELS, cx);
    w.click("edit-channel-name");
    w.type_text("Lobby");
    w.keys("enter");
    w.type_text("x");
    w.keys("escape enter");
    assert!(w.shows("channel-name-editor") && !w.shows("channel-name-save"));

    // Refused: it is open as it was, with the keyboard in it.
    let req_id = asked.last_request();
    assert_eq!(asked.take(), [edit(ChannelEdit::Name("Lobby".into()))]);
    let result = Err(refusal());
    hear(&mut w, ChatEvent::AdminDone { req_id, result });
    w.keys("end");
    w.type_text("!");
    w.keys("enter");
    assert_eq!(asked.take(), [edit(ChannelEdit::Name("Lobby!".into()))]);
}

#[gpui::test]
fn a_description_has_lines_and_is_kept_while_another_tab_is_in_front(cx: &mut TestAppContext) {
    let (mut w, asked) = details(Permissions::MANAGE_CHANNELS, cx);
    w.click("edit-description");
    w.type_text("one");
    w.keys("shift-enter");
    w.type_text("two");
    w.tab(TabAction::OpenTraffic);
    assert!(!w.shows("description-editor"));
    w.tab(TabAction::Open(Content::ChannelDetails(id_of(GENERAL))));
    assert!(w.shows("description-editor"));
    w.keys("enter");
    let text = "one\ntwo".to_owned();
    assert_eq!(asked.take(), [edit(ChannelEdit::Description(text))]);
}

#[gpui::test]
fn a_limit_is_a_number_and_says_when_more_are_there_already(cx: &mut TestAppContext) {
    let (mut w, asked) = details(Permissions::MANAGE_CHANNELS, cx);
    let two = VoiceInfo {
        channel: id_of(GENERAL),
        connected: true,
        muted: false,
        deafened: false,
        gagged: false,
        server_deafened: false,
    };
    let mut people = w.model(|m| (*m.core.directory).clone());
    people.voice.insert(client_of(ME), two);
    hear_core(&mut w, ClientEvent::Directory(Arc::new(people)));
    w.click("edit-user-limit");
    assert!(!w.shows("user-limit-note"));
    w.type_text("1");
    assert!(w.shows("user-limit-note"));
    w.type_text("x");
    w.click("user-limit-save");
    assert!(w.shows("user-limit-error"));
    w.keys("backspace backspace");
    w.type_text("12");
    w.keys("enter");
    assert_eq!(asked.take(), [edit(ChannelEdit::UserLimit(12))]);
}

#[gpui::test]
fn without_the_right_a_channel_is_only_looked_at(cx: &mut TestAppContext) {
    let (mut w, asked) = details(Permissions::default(), cx);
    let mut row = overwrite(OverwriteKind::Role, 6);
    row.deny = Permissions::CONNECT;
    let admin = ChannelAdmin {
        overwrites: vec![row],
        ..ChannelAdmin::default()
    };
    set(&mut w, admin);
    assert!(w.shows("channel-name") && w.shows("user-limit") && w.shows("overwrite-role-6"));
    for control in [
        "edit-channel-name",
        "edit-description",
        "edit-user-limit",
        "edit-overwrite-role-6",
        "remove-overwrite-role-6",
        "add-override",
    ] {
        assert!(!w.shows(control), "{control}");
    }
    w.click("channel-picture");
    assert!(!w.shows("crop-dialog"));
    assert_eq!(asked.take(), []);
}

#[gpui::test]
fn a_right_that_goes_closes_the_editors(cx: &mut TestAppContext) {
    let (mut w, _) = details(Permissions::ADMINISTRATOR, cx);
    w.click("edit-channel-name");
    w.click("edit-description");
    assert!(w.shows("channel-name-editor") && w.shows("description-editor"));
    let (client, tags) = (client_of(ME), pylon_chat_api::Tags::default());
    hear(&mut w, ChatEvent::TagsChanged { client, tags });
    assert!(!w.shows("channel-name-editor") && !w.shows("description-editor"));
}

#[gpui::test]
fn a_channel_gets_an_icon_and_loses_it_again(cx: &mut TestAppContext) {
    let mut w = served("admin", 1280.0, cx);
    w.tab(TabAction::Open(Content::ChannelDetails(id_of(GENERAL))));
    let icon = |w: &TestWindow<'_>| {
        let details = w.model(|m| m.channel_details(&id_of(GENERAL)));
        let drawn = w
            .app
            .read_with(&*w.cx, |app, _| channel_picture(app, &id_of(GENERAL)))
            .is_some();
        (details.unwrap().icon.is_some(), drawn)
    };
    assert_eq!(icon(&w), (false, false));
    // Nothing to replace or remove.
    w.right_click("channel-picture");
    assert!(!w.shows("replace"));
    w.click("channel-picture");
    pick(&mut w);
    w.click("crop-apply");
    assert_eq!(icon(&w), (true, true));

    w.click("channel-picture");
    assert!(w.shows("image-viewer"));
    w.keys("escape");
    w.right_click("channel-picture");
    w.keys("down enter");
    assert_eq!(icon(&w), (false, false));
}

#[test]
fn the_colours_of_a_picture_are_its_most_vivid_one_and_the_mean() {
    // Left half grey, right half red, and a clear row that counts for nothing.
    let mut pixels = Vec::new();
    for y in 0..32 {
        for x in 0..32 {
            pixels.extend(match (x, y) {
                (_, 0..2) => [255, 0, 0, 0],
                (0..16, _) => [100, 100, 100, 255],
                _ => [0, 0, 200, 255],
            });
        }
    }
    let frame = gpui::ImageFrame::from_bgra(32, 32, pixels, std::time::Duration::ZERO).unwrap();
    let image = gpui::RenderImage::from_frames([frame]);
    let colors = channel_details::colors_of(&image).unwrap();
    let parts = |c: gpui::Rgba| [c.r, c.g, c.b].map(|part| (part * 255.0).round() as u8);
    assert_eq!(parts(colors.vivid), [200, 0, 0]);
    assert_eq!(parts(colors.average), [150, 50, 50]);
}

// ── The rights in a channel ────────────────────────────────────────────────

#[gpui::test]
fn rights_that_are_saved_are_drawn_when_the_server_has_them(cx: &mut TestAppContext) {
    let mut w = served("channel-details", 1280.0, cx);
    let held = |w: &TestWindow<'_>| {
        w.model(|m| m.admin.channels[&id_of(GAMES)].overwrites.clone())
            .into_iter()
            .find(|o| o.id == CREW.into())
            .unwrap()
    };
    let before = held(&w);
    w.click("edit-overwrite-role-5");
    // Speak is the ninth, and Stream after it was allowed.
    w.click("right-8-deny");
    w.click("right-9-inherit");
    assert_eq!(held(&w), before, "nothing before it is saved");
    w.click("overwrite-save");
    assert!(!w.shows("overwrite-editor"));
    let after = held(&w);
    assert_eq!(after.deny.0, before.deny.0 | Permissions::SPEAK.0);
    assert_eq!(after.allow.0, before.allow.0 & !Permissions::STREAM.0);

    // Opened again it says the same.
    w.click("edit-overwrite-role-5");
    let speak = |m: &ClientModel| m.right_rows()[8].state;
    assert_eq!(w.model(speak), pylon_client_state::admin::RightState::Deny);
    w.click("overwrite-cancel");
    w.click("remove-overwrite-role-5");
    assert!(!w.shows("overwrite-role-5") && w.shows("overwrite-role-1"));
}

#[gpui::test]
fn an_override_is_added_for_a_role_or_a_person_from_the_list(cx: &mut TestAppContext) {
    let (mut w, asked) = details(Permissions::ADMINISTRATOR, cx);
    assert!(w.shows("no-overwrites"));
    w.click("add-override");
    let (first, person) = (
        w.at("override-role-1"),
        w.at(&format!("override-user-{MIA}")),
    );
    assert!(first.y < person.y, "everybody's role is on top");
    w.keys("escape");
    assert!(!w.shows("override-list"));

    // With the keyboard: the first line.
    w.click("add-override");
    w.keys("down enter");
    assert!(w.shows("overwrite-editor") && !w.shows("override-list"));
    w.click("right-0-deny");
    w.click("overwrite-save");
    let mut everybody = overwrite(OverwriteKind::Role, 1);
    everybody.deny = Permissions::VIEW_CHANNEL;
    let sets = |overwrite| AdminAsk::SetOverwrite {
        channel: id_of(GENERAL),
        overwrite,
    };
    assert_eq!(asked.take(), [sets(everybody.clone())]);

    w.click("add-override");
    w.click(&format!("override-user-{MIA}"));
    w.click("right-1-allow");
    w.click("overwrite-save");
    let mut mia = overwrite(OverwriteKind::User, MIA);
    mia.allow = Permissions::SEND_MESSAGES;
    assert_eq!(asked.take(), [sets(mia)]);
}

#[gpui::test]
fn a_right_we_lack_is_pale_and_takes_no_press(cx: &mut TestAppContext) {
    let (mut w, _) = details(Permissions::MANAGE_ROLES, cx);
    w.click("add-override");
    w.click("override-role-1");
    let rows = w.model(ClientModel::right_rows);
    let lacks = rows.iter().position(|row| !row.can_change).unwrap();
    let has = rows.iter().position(|row| row.can_change).unwrap();
    w.click(&format!("right-{lacks}-deny"));
    assert_eq!(w.model(ClientModel::right_rows), rows);
    w.click(&format!("right-{has}-deny"));
    assert_ne!(w.model(ClientModel::right_rows), rows);
}

// ── The bans ───────────────────────────────────────────────────────────────

#[gpui::test]
fn the_bans_are_searched_and_lifted(cx: &mut TestAppContext) {
    let mut w = served("bans", 1280.0, cx);
    let row = |id: u64| format!("ban-{id}");
    assert!(w.shows(&row(HARSH)) && w.shows(&row(42)));
    // The search has the keyboard; it finds the reason too.
    w.type_text("spam");
    assert!(w.shows(&row(HARSH)) && !w.shows(&row(42)));
    w.type_text("?");
    assert!(w.shows("bans-no-match"));
    w.keys("backspace");
    w.click(&format!("unban-{HARSH}"));
    assert!(!w.shows(&row(HARSH)));
    w.click("bans-search");
    w.keys("ctrl-a backspace");
    w.click("unban-42");
    assert!(w.shows("bans-none") && !w.shows("bans-search"));
}

#[gpui::test]
fn a_ban_is_lifted_once_however_often_it_is_pressed(cx: &mut TestAppContext) {
    let (mut w, asked) = on_page(Content::Bans, Permissions::BAN_MEMBERS, cx);
    w.click(&format!("unban-{HARSH}"));
    w.click(&format!("unban-{HARSH}"));
    assert_eq!(asked.take(), [AdminAsk::Unban(HARSH.into())]);
}

fn refusal() -> RequestError {
    RequestError::Refused {
        status: 500,
        code: String::new(),
        message: "the server is asleep".into(),
    }
}

/// Refuses whatever was asked last.
fn refuse(w: &mut TestWindow<'_>, asked: &Asked) -> Vec<AdminAsk> {
    let req_id = asked.last_request();
    let result = Err(refusal());
    let refused = asked.take();
    hear(w, ChatEvent::AdminDone { req_id, result });
    refused
}

#[gpui::test]
fn what_could_not_be_loaded_says_so_and_is_asked_for_again(cx: &mut TestAppContext) {
    let (mut w, asked) = on_page(Content::ServerSummary, Permissions::default(), cx);
    refuse(&mut w, &asked);
    assert!(w.shows("server-summary-error") && !w.shows("server-version"));
    w.click("server-summary-retry");
    let req_id = asked.last_request();
    assert_eq!(asked.take(), [AdminAsk::ServerFacts]);
    let facts = ServerFacts {
        name: "HQ".into(),
        version: "1".into(),
        started_at_ms: 0,
    };
    let result = Ok(AdminAnswer::ServerFacts(facts));
    hear(&mut w, ChatEvent::AdminDone { req_id, result });
    assert!(!w.shows("server-summary-error") && w.shows("server-version"));

    let (mut w, asked) = on_page(Content::ServerSettings, Permissions::CREATE_INVITES, cx);
    assert!(w.shows("invites-loading"));
    refuse(&mut w, &asked);
    w.click("invites-error-retry");
    assert_eq!(asked.take(), [AdminAsk::Invites]);
}

// ── The server's settings ──────────────────────────────────────────────────

#[gpui::test]
fn who_may_register_is_chosen_and_what_is_chosen_is_not_asked_again(cx: &mut TestAppContext) {
    let mut w = served("server-settings", 1280.0, cx);
    assert!(w.shows("registration-invite-chosen"));
    w.click("registration-invite");
    assert!(w.model(|m| m.ui.notices.is_empty()));
    w.click("registration-open");
    assert!(w.shows("registration-open-chosen") && !w.shows("registration-invite-chosen"));
    let held = w.model(|m| m.admin.registration.value);
    assert_eq!(held, Some(RegistrationMode::Open));
}

#[gpui::test]
fn an_invite_is_made_from_a_preset_or_as_typed(cx: &mut TestAppContext) {
    let (mut w, asked) = on_page(Content::ServerSettings, Permissions::CREATE_INVITES, cx);
    let made = |label: Option<&str>, expires_in_ms, max_uses| AdminAsk::CreateInvite {
        label: label.map(Into::into),
        expires_in_ms,
        max_uses,
    };
    assert!(!w.shows("registration-open"), "that is an administrator's");
    asked.take();
    w.click("invite-preset-1");
    // The buttons wait for the answer.
    w.click("invite-preset-0");
    w.click("invite-create");
    let waited_for = refuse(&mut w, &asked);
    assert_eq!(waited_for, [made(None, 600_000, Some(1))]);

    w.click("invite-label");
    w.type_text("friends");
    w.click("invite-length");
    w.keys("home enter");
    w.click("invite-uses");
    w.type_text("0");
    w.click("invite-create");
    assert_eq!(asked.take(), [], "at least once");
    w.keys("backspace");
    w.click("invite-uses");
    w.keys("ctrl-a");
    w.type_text("5");
    w.keys("enter");
    assert_eq!(asked.take(), [made(Some("friends"), 600_000, Some(5))]);
}

#[gpui::test]
fn an_invite_is_copied_as_a_code_or_a_link_and_revoked_once(cx: &mut TestAppContext) {
    let mut w = served("server-settings", 1280.0, cx);
    let copied = |w: &mut TestWindow<'_>| {
        let item = w.cx.read_from_clipboard();
        item.and_then(|item| item.text()).unwrap_or_default()
    };
    w.click(&format!("copy-code-{INVITE}"));
    assert_eq!(copied(&mut w), "K7QD-2M9X");
    w.click(&format!("copy-link-{INVITE}"));
    let link = w.model(|m| m.link_of_invite("K7QD-2M9X"));
    assert_eq!(Some(copied(&mut w)), link);
    w.click(&format!("revoke-{INVITE}"));
    let held = |m: &ClientModel| -> Vec<Invite> { m.admin.invites.value.clone().unwrap() };
    assert!(w.model(held)[0].revoked);
}

// ── The ways in ────────────────────────────────────────────────────────────

#[gpui::test]
fn the_servers_menu_offers_each_page_with_its_right(cx: &mut TestAppContext) {
    let rows = [
        (Permissions::default(), false, false),
        (Permissions::BAN_MEMBERS, true, false),
        (Permissions::CREATE_INVITES, false, true),
        (Permissions::ADMINISTRATOR, true, true),
    ];
    for (rights, bans, settings) in rows {
        let (mut w, _) = window(rights, 0, cx);
        w.click("sidebar-server-menu");
        assert!(w.shows("server-summary"));
        assert_eq!(
            (w.shows("bans"), w.shows("server-settings")),
            (bans, settings)
        );
    }
    for (entry, page) in [
        ("server-summary", Content::ServerSummary),
        ("bans", Content::Bans),
        ("server-settings", Content::ServerSettings),
    ] {
        let (mut w, _) = window(Permissions::ADMINISTRATOR, 0, cx);
        w.click("sidebar-server-menu");
        w.click(entry);
        assert_eq!(w.fronts(), [page]);
        assert!(w.shows(entry), "the page is drawn");
    }
}

#[gpui::test]
fn the_menu_of_a_channels_tab_opens_its_details(cx: &mut TestAppContext) {
    let (mut w, _) = window(Permissions::default(), 0, cx);
    w.tab(TabAction::OpenFiles(id_of(GENERAL)));
    let name = w.tab_name(&Content::Files(id_of(GENERAL)));
    w.right_click(&name);
    w.click("channel-details");
    let page = Content::ChannelDetails(id_of(GENERAL));
    assert_eq!(w.fronts(), std::slice::from_ref(&page));
    // Not on that tab itself.
    let name = w.tab_name(&page);
    w.right_click(&name);
    let open = w.model(|m| m.ui.open_menu.clone());
    assert!(matches!(open, Some(OpenMenu::Tab(_))));
    assert!(w.shows("pin") || w.shows("close"));
}

#[gpui::test]
fn a_channels_icon_is_asked_for_and_there_for_its_row_and_its_tab(cx: &mut TestAppContext) {
    let (mut w, _) = window(Permissions::default(), 0, cx);
    let there = |w: &TestWindow<'_>| {
        // Its row in the sidebar and its tab draw what this gives.
        w.app
            .read_with(&*w.cx, |app, _| channel_picture(app, &id_of(GENERAL)))
            .is_some()
    };
    let mut channels = w.model(|m| (*m.core.directory).clone());
    let source = "/files/channels/9.png".to_owned();
    channels.channels[0].icon = Some(source.clone());
    let fetched = w.model(|m| m.core.avatars.clone().sync_directory(&channels));
    let general = client_of(GENERAL);
    assert!(fetched.iter().any(|command| matches!(
        command,
        ClientCommand::FetchAvatar { client, source: of } if *client == general && *of == source
    )));
    hear_core(&mut w, ClientEvent::Directory(Arc::new(channels)));
    assert!(!there(&w));
    let bytes = Some(crate::fixture::picture_to_pick(0).into());
    let picture = ClientEvent::Avatar {
        client: general,
        source,
        bytes,
    };
    hear_core(&mut w, picture);
    assert!(there(&w));
}

/// Each page at the narrowest a pane gets.
#[gpui::test]
fn nothing_is_wider_than_a_narrow_pane(cx: &mut TestAppContext) {
    for (preset, controls) in [
        (
            "channel-details",
            &["channel-head", "overwrite-role-5", "add-override"][..],
        ),
        (
            "channel-editing",
            &["channel-name-editor", "description-editor"],
        ),
        ("channel-permissions", &["right-0-allow", "overwrite-save"]),
        ("bans", &["bans-search", "unban-41"]),
        (
            "server-settings",
            &[
                "registration-open",
                "invite-preset-1",
                "invite-create",
                "revoke-403",
            ],
        ),
        ("server-summary", &["server-uptime"]),
    ] {
        let mut w = served(preset, 580.0, cx);
        let page = w.fronts().remove(0);
        let name = match page {
            Content::ChannelDetails(_) => "channel-details",
            _ => preset,
        };
        let page = w.bounds(name).unwrap();
        assert!(page.size.width <= px(340.0), "{:?}", page.size);
        for control in controls {
            let at = w.bounds(control).unwrap_or_else(|| panic!("{control}"));
            assert!(
                at.left() >= page.left() && at.right() <= page.right(),
                "{preset} {control}: {at:?} in {page:?}"
            );
        }
    }
}

#[gpui::test]
fn the_menu_of_a_person_and_the_lists_of_their_roles_come_in_from_beside_their_place(
    cx: &mut TestAppContext,
) {
    use crate::views::sidebar::moving::tests::motion;
    for on in [true, false] {
        motion(|switches| switches.overlays = on, cx);
        let (mut w, _) = window(Permissions::ADMINISTRATOR, 0, cx);
        w.rest();
        // Where it is drawn at first, and when it has come to rest.
        let comes = |w: &mut TestWindow<'_>, press: &str, right: bool, panel: &str| {
            if right {
                w.right_click(press);
            } else {
                w.click(press);
            }
            let first = w.bounds(panel).unwrap_or_else(|| panic!("{panel}")).origin;
            w.rest();
            let moved = w.bounds(panel).unwrap().origin - first;
            (f32::from(moved.x), f32::from(moved.y))
        };
        let row = format!("member-{MIA}");
        let menu = comes(&mut w, &row, true, "member-menu");
        let list = comes(&mut w, "member-menu-roles", false, "member-menu-picker");
        w.keys("escape");
        w.keys("escape");
        w.tab(TabAction::OpenProfile(client_of(MIA)));
        w.rest();
        let tags = comes(&mut w, "profile-role-add", false, "profile-picker");
        if on {
            assert_eq!((menu, list, tags), ((0.0, 4.0), (8.0, 0.0), (0.0, 4.0)));
        } else {
            assert_eq!([menu, list, tags], [(0.0, 0.0); 3]);
        }
    }
}
