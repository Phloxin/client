//! What is offered of the administration, and what each control sends, in the whole window.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Instant,
};

use gpui::{TestAppContext, point};
use pylon_chat_api::{
    Ban, ChannelEdit, ChatCommand, ChatCore, ChatEvent, ClientId, Epoch, Permissions, Role, Secret,
    Tags,
};
use pylon_client_state::{ClientModel, OpenMenu, SidebarTab, TabAction, chat::layout::Content};

use super::*;
use crate::views::test_window::{
    ANA, GAMES, GENERAL, ME, MIA, TestWindow, client_of, connected, directory, id_of, open_sized,
};

const HELPER: u64 = 6;
const BOSS: u64 = 5;
const BANNED: u64 = 41;

/// What the window asked of the server.
#[derive(Clone, Default)]
pub(crate) struct Asked(Arc<Mutex<Vec<ChatCommand>>>);

impl ChatCore for Asked {
    fn send(&self, _: Epoch, command: ChatCommand) {
        self.0.lock().unwrap().push(command);
    }
}

impl Asked {
    /// What was asked of the administration since the last time.
    pub(crate) fn take(&self) -> Vec<AdminAsk> {
        let asked = std::mem::take(&mut *self.0.lock().unwrap());
        asked
            .into_iter()
            .filter_map(|command| match command {
                ChatCommand::Admin { ask, .. } => Some(ask),
                _ => None,
            })
            // The list of bans is asked for whenever it may be seen.
            .filter(|ask| !matches!(ask, AdminAsk::Bans))
            .collect()
    }

    pub(crate) fn last_request(&self) -> u64 {
        let asked = self.0.lock().unwrap();
        let last = asked.iter().rev().find_map(|command| match command {
            ChatCommand::Admin { req_id, .. } => Some(*req_id),
            _ => None,
        });
        last.expect("a request")
    }
}

pub(crate) fn group(n: u64) -> Group {
    Group {
        id: (300 + n).into(),
        name: format!("Group {n}"),
        icon: None,
    }
}

/// A server where we have the role "Boss" with these rights. Mia, who is in General's voice, has the
/// lower role "Helper" and the first `groups` of twelve groups. Somebody who is away is banned.
pub(crate) fn office(rights: Permissions, groups: u64) -> ClientModel {
    let now = Instant::now();
    let mut model = connected();
    let mut people = directory();
    let mut voice = pylon_call_api::VoiceInfo {
        channel: GENERAL.into(),
        connected: true,
        muted: false,
        deafened: false,
        gagged: false,
        server_deafened: false,
    };
    people.voice.insert(MIA.into(), voice.clone());
    voice.channel = GAMES.into();
    people.voice.insert(ANA.into(), voice);
    let directory = pylon_call_api::ClientEvent::Directory(Arc::new(people));
    let _ = model.event(directory, now);
    let role = |id: u64, name: &str, position, permissions| Role {
        id: id.into(),
        name: name.into(),
        position,
        permissions,
    };
    let everybody = Permissions::VIEW_CHANNEL | Permissions::SEND_MESSAGES;
    model.admin.roles = vec![
        role(BOSS, "Boss", 2, rights),
        role(HELPER, "Helper", 1, Permissions::default()),
        role(1, "@everyone", 0, everybody),
    ];
    model.admin.groups = (1..=12).map(group).collect();
    model.admin.bans.value = Some(vec![Ban {
        client: BANNED.into(),
        name: "harsh".into(),
        avatar: None,
        reason: None,
        expires_at_ms: None,
    }]);
    let tags = BTreeMap::from([
        (
            ME.into(),
            Tags {
                roles: vec![BOSS.into()],
                groups: Vec::new(),
            },
        ),
        (
            MIA.into(),
            Tags {
                roles: vec![HELPER.into()],
                groups: (1..=groups).map(group).collect(),
            },
        ),
    ]);
    let channels = BTreeMap::new();
    let _ = model.chat_event(1, ChatEvent::RosterReady { tags, channels }, now);
    model
}

pub(crate) fn window(
    rights: Permissions,
    groups: u64,
    cx: &mut TestAppContext,
) -> (TestWindow<'_>, Asked) {
    let w = open_sized(office(rights, groups), 1280.0, 900.0, cx);
    let asked = Asked::default();
    let core = Arc::new(asked.clone());
    w.app.update(w.cx, |app, _| app.chat_for_test(core));
    (w, asked)
}

fn administrator(cx: &mut TestAppContext) -> (TestWindow<'_>, Asked) {
    window(Permissions::ADMINISTRATOR, 0, cx)
}

fn mia() -> ClientId {
    client_of(MIA)
}

fn open_menu(w: &mut TestWindow<'_>) {
    w.right_click(&format!("member-{MIA}"));
    assert!(w.shows("member-menu"));
}

fn answer(w: &mut TestWindow<'_>, event: ChatEvent) {
    w.app.update(w.cx, |app, cx| app.hear_for_test(event, cx));
    w.cx.run_until_parked();
}

#[gpui::test]
fn each_entry_of_a_menu_comes_with_its_right_and_only_then(cx: &mut TestAppContext) {
    const PERSON: [&str; 8] = [
        "member-menu-roles",
        "member-menu-groups",
        "member-menu-kick-from-channel",
        "member-menu-kick",
        "member-menu-gag",
        "member-menu-ban",
        "member-menu-reset-code",
        "member-menu-roles-and-groups",
    ];
    const CHANNEL: [&str; 4] = ["details", "files", "add-channel", "delete-channel"];
    let anybody = &CHANNEL[..2];
    let rows: [(Permissions, &[&str], &[&str], bool); 8] = [
        (Permissions::default(), &[], anybody, false),
        (
            Permissions::MANAGE_ROLES,
            &[
                "member-menu-roles",
                "member-menu-groups",
                "member-menu-roles-and-groups",
            ],
            anybody,
            false,
        ),
        (
            Permissions::MOVE_MEMBERS,
            &["member-menu-kick-from-channel"],
            anybody,
            false,
        ),
        (
            Permissions::KICK_MEMBERS,
            &["member-menu-kick"],
            anybody,
            false,
        ),
        (
            Permissions::MUTE_MEMBERS,
            &["member-menu-gag"],
            anybody,
            false,
        ),
        (
            Permissions::BAN_MEMBERS,
            &["member-menu-ban"],
            anybody,
            true,
        ),
        (Permissions::MANAGE_CHANNELS, &[], &CHANNEL, false),
        (Permissions::ADMINISTRATOR, &PERSON, &CHANNEL, true),
    ];
    for (rights, person, channel, unban) in rows {
        let (mut w, _) = window(rights, 0, cx);
        open_menu(&mut w);
        assert!(w.shows("member-menu-dm") && w.shows("member-menu-profile"));
        for entry in PERSON {
            assert_eq!(
                w.shows(entry),
                person.contains(&entry),
                "{entry}, {rights:?}"
            );
        }
        w.keys("escape");
        w.right_click(&format!("channel-{GENERAL}"));
        for entry in CHANNEL {
            assert_eq!(
                w.shows(entry),
                channel.contains(&entry),
                "{entry}, {rights:?}"
            );
        }
        w.keys("escape");
        // Our own: groups are for ourselves too, and nothing else is.
        w.act(Action::OpenMenu(OpenMenu::MemberMenu {
            client: client_of(ME),
            channel: None,
        }));
        for entry in PERSON {
            let groups = entry == "member-menu-groups" && person.contains(&entry);
            assert_eq!(w.shows(entry), groups, "our own {entry}, {rights:?}");
        }
        w.keys("escape");
        // Somebody who is banned and away.
        w.act(Action::OpenMenu(OpenMenu::MemberMenu {
            client: client_of(BANNED),
            channel: None,
        }));
        assert_eq!(w.shows("member-menu-unban"), unban, "{rights:?}");
        if unban {
            assert!(!w.shows("member-menu-dm") && !w.shows("member-menu-ban"));
        }
    }
}

#[gpui::test]
fn without_roles_the_menus_are_what_they_were(cx: &mut TestAppContext) {
    let mut w = open_sized(connected(), 1280.0, 900.0, cx);
    w.act(Action::OpenMenu(OpenMenu::MemberMenu {
        client: mia(),
        channel: None,
    }));
    assert!(w.shows("member-menu-dm") && !w.shows("member-menu-roles"));
    w.keys("escape");
    w.right_click(&format!("channel-{GENERAL}"));
    assert!(w.shows("files") && !w.shows("details") && !w.shows("add-channel"));
}

#[gpui::test]
fn roles_and_groups_are_ticked_one_after_the_other_in_a_list_that_stays(cx: &mut TestAppContext) {
    let (mut w, asked) = window(Permissions::ADMINISTRATOR, 2, cx);
    open_menu(&mut w);
    w.click("member-menu-roles");
    let helper = format!("pick-role-{HELPER}");
    assert!(w.shows(&format!("{helper}-ticked")));
    // Our own role is not ours to give.
    assert!(!w.shows(&format!("pick-role-{BOSS}")));
    w.click(&helper);
    let gives = |role: u64, give| AdminAsk::GiveRole {
        client: mia(),
        role: role.into(),
        give,
    };
    assert_eq!(asked.take(), [gives(HELPER, false)]);
    assert!(w.shows("member-menu-picker"));

    w.click("member-menu-groups");
    assert!(!w.shows(&helper), "one list at a time");
    assert!(w.shows("pick-group-301-ticked") && !w.shows("pick-group-303-ticked"));
    w.click("pick-group-303");
    w.click("pick-group-301");
    let into = |group: u64, give| AdminAsk::GiveGroup {
        client: mia(),
        group: group.into(),
        give,
    };
    assert_eq!(asked.take(), [into(303, true), into(301, false)]);

    // The server's news moves the ticks while the list is open.
    let tags = Tags {
        roles: vec![HELPER.into()],
        groups: vec![group(2), group(3)],
    };
    let client = mia();
    answer(&mut w, ChatEvent::TagsChanged { client, tags });
    assert!(!w.shows("pick-group-301-ticked") && w.shows("pick-group-303-ticked"));

    w.click("pick-create-group");
    assert!(w.shows("roles-popup") && !w.shows("member-menu"));
}

#[gpui::test]
fn the_lists_beside_the_menu_are_used_with_the_keyboard_alone(cx: &mut TestAppContext) {
    let (mut w, asked) = window(Permissions::MANAGE_ROLES, 0, cx);
    open_menu(&mut w);
    // Direct Message, Call, Poke, Profile, Assign Role, Assign Server Groups.
    w.keys("down down down down down down right down enter");
    assert_eq!(
        asked.take(),
        [AdminAsk::GiveGroup {
            client: mia(),
            group: 301.into(),
            give: true
        }]
    );
    w.keys("escape");
    assert!(!w.shows("member-menu-picker") && w.shows("member-menu"));
    w.keys("escape");
    assert!(!w.shows("member-menu"));
}

#[gpui::test]
fn a_kick_goes_with_its_reason_and_escape_takes_it_back(cx: &mut TestAppContext) {
    let (mut w, asked) = administrator(cx);
    open_menu(&mut w);
    w.click("member-menu-kick");
    assert!(w.shows("member-menu-reason") && !w.shows("member-menu-ban"));
    assert!(!w.shows("member-menu-ban-length"));
    w.keys("escape");
    assert!(w.shows("member-menu-ban") && !w.shows("member-menu-reason"));

    w.click("member-menu-kick");
    w.type_text("too loud");
    w.click("member-menu-confirm");
    let kick = |reason: Option<&str>| AdminAsk::Kick {
        client: mia(),
        reason: reason.map(Into::into),
    };
    assert_eq!(asked.take(), [kick(Some("too loud"))]);
    assert!(!w.shows("member-menu"));
}

#[gpui::test]
fn a_kick_without_a_reason_is_confirmed_with_enter(cx: &mut TestAppContext) {
    let (mut w, asked) = administrator(cx);
    open_menu(&mut w);
    w.click("member-menu-kick");
    w.keys("enter");
    let kick = AdminAsk::Kick {
        client: mia(),
        reason: None,
    };
    assert_eq!(asked.take(), [kick]);
}

#[gpui::test]
fn a_ban_lasts_as_long_as_was_chosen_or_typed(cx: &mut TestAppContext) {
    let (mut w, asked) = administrator(cx);
    let ban = |duration_ms, reason: Option<&str>| AdminAsk::Ban {
        client: mia(),
        duration_ms,
        reason: reason.map(Into::into),
    };
    open_menu(&mut w);
    w.click("member-menu-ban");
    w.type_text("spam");
    w.click("member-menu-confirm");
    assert_eq!(asked.take(), [ban(0, Some("spam"))]);

    // The second of the lengths.
    open_menu(&mut w);
    w.click("member-menu-ban");
    w.click("member-menu-ban-length");
    w.keys("down enter");
    w.click("member-menu-confirm");
    assert_eq!(asked.take(), [ban(3_600_000, None)]);

    // The last one asks for seconds, and says when they cannot be.
    open_menu(&mut w);
    w.click("member-menu-ban");
    assert!(!w.shows("member-menu-ban-seconds"));
    w.click("member-menu-ban-length");
    w.keys("end enter");
    assert!(w.shows("member-menu-ban-seconds"));
    w.click("member-menu-confirm");
    assert!(w.shows("member-menu-ban-error"));
    assert_eq!(asked.take(), []);
    w.type_text("90");
    w.keys("enter");
    assert_eq!(asked.take(), [ban(90_000, None)]);
    assert!(!w.shows("member-menu"));
}

#[gpui::test]
fn what_needs_no_question_is_sent_by_the_click(cx: &mut TestAppContext) {
    let (mut w, asked) = administrator(cx);
    let out = AdminAsk::Move {
        client: mia(),
        channel: None,
    };
    let gag = AdminAsk::Gag {
        client: mia(),
        on: true,
    };
    for (entry, ask) in [
        ("member-menu-kick-from-channel", out),
        ("member-menu-gag", gag),
        ("member-menu-reset-code", AdminAsk::ResetCode(mia())),
    ] {
        open_menu(&mut w);
        w.click(entry);
        assert_eq!(asked.take(), [ask]);
        assert!(!w.shows("member-menu"));
    }
    w.act(Action::OpenMenu(OpenMenu::MemberMenu {
        client: client_of(BANNED),
        channel: None,
    }));
    w.click("member-menu-unban");
    assert_eq!(asked.take(), [AdminAsk::Unban(client_of(BANNED))]);
}

#[gpui::test]
fn a_right_that_goes_takes_the_open_reason_with_it(cx: &mut TestAppContext) {
    let (mut w, asked) = administrator(cx);
    open_menu(&mut w);
    w.click("member-menu-ban");
    w.type_text("spam");
    let client = client_of(ME);
    let tags = Tags::default();
    answer(&mut w, ChatEvent::TagsChanged { client, tags });
    assert!(w.shows("member-menu") && !w.shows("member-menu-reason"));
    w.keys("escape");
    assert_eq!(asked.take(), []);
}

#[gpui::test]
fn the_popup_lists_roles_and_groups_and_makes_a_group(cx: &mut TestAppContext) {
    let (mut w, asked) = administrator(cx);
    open_menu(&mut w);
    w.click("member-menu-roles-and-groups");
    assert!(w.shows("group-line-301") && !w.shows("role-line-6"));
    // It is there to be typed in at once.
    w.type_text("  ");
    w.click("group-create");
    assert_eq!(asked.take(), []);
    w.type_text("Quiet room");
    w.click("group-create");
    w.type_text("Loud room");
    w.keys("enter");
    let make = |name: &str| AdminAsk::CreateGroup {
        name: name.into(),
        icon: None,
    };
    assert_eq!(asked.take(), [make("Quiet room"), make("Loud room")]);

    w.click("roles-tab-roles");
    assert!(w.shows("role-line-6") && !w.shows("group-line-301"));
    assert!(!w.shows("role-line-1"), "nobody is given everybody's role");
    assert!(!w.shows("group-name"));
    w.keys("escape");
    assert!(!w.shows("roles-popup"));
    assert!(w.model(|m| m.admin.roles_popup.is_none()));
}

#[gpui::test]
fn a_channel_is_made_from_the_menu_of_another(cx: &mut TestAppContext) {
    let (mut w, asked) = administrator(cx);
    w.right_click(&format!("channel-{GENERAL}"));
    w.click("add-channel");
    // The menu's entry had the same name.
    assert!(w.shows("add-channel-name"));
    w.keys("enter");
    assert!(w.shows("add-channel-error"));
    assert_eq!(asked.take(), []);
    w.type_text("Attic");
    w.click("add-channel-limit");
    w.keys("backspace backspace");
    w.type_text("12");
    w.click("channel-dialog-confirm");
    let made = AdminAsk::CreateChannel {
        name: "Attic".into(),
        user_limit: 12,
        after: Some(id_of(GENERAL)),
    };
    assert_eq!(asked.take(), [made]);
    assert!(!w.shows("add-channel-name"));
}

#[gpui::test]
fn a_channel_is_deleted_only_after_the_question(cx: &mut TestAppContext) {
    let (mut w, asked) = administrator(cx);
    for refuse in ["escape", "enter"] {
        w.right_click(&format!("channel-{GENERAL}"));
        w.click("delete-channel");
        assert!(w.shows("delete-channel-presence"), "mia is in it");
        // Enter is on "Cancel".
        w.keys(refuse);
        assert!(!w.shows("delete-channel-presence"), "{refuse}");
    }
    assert_eq!(asked.take(), []);
    w.right_click(&format!("channel-{GENERAL}"));
    w.click("delete-channel");
    w.click("channel-dialog-confirm");
    assert_eq!(asked.take(), [AdminAsk::DeleteChannel(id_of(GENERAL))]);
}

#[gpui::test]
fn the_details_of_a_channel_open_as_a_tab(cx: &mut TestAppContext) {
    let (mut w, _) = window(Permissions::default(), 0, cx);
    w.right_click(&format!("channel-{GENERAL}"));
    w.click("details");
    assert_eq!(w.fronts(), [Content::ChannelDetails(id_of(GENERAL))]);
}

#[gpui::test]
fn a_reset_code_is_copied_and_gone_once_the_dialog_is_closed(cx: &mut TestAppContext) {
    let (mut w, asked) = administrator(cx);
    open_menu(&mut w);
    w.click("member-menu-reset-code");
    let req_id = asked.last_request();
    let result = Ok(pylon_chat_api::AdminAnswer::ResetCode {
        code: Secret::new("ABCDEFGH".to_owned()),
        expires_at_ms: 1_700_000_600_000,
    });
    answer(&mut w, ChatEvent::AdminDone { req_id, result });
    assert!(w.shows("reset-code"));
    w.click("reset-code-copy");
    let copied = w.cx.read_from_clipboard().and_then(|item| item.text());
    let shown = w.model(|m| {
        let code = m.admin.reset_code.as_ref().expect("the code");
        code.code.expose().to_owned()
    });
    // Not `assert_eq`, which would print it.
    assert!(copied == Some(shown), "the clipboard has another text");
    w.click("dialog-close");
    assert!(!w.shows("reset-code"));
    assert!(w.model(|m| m.admin.reset_code.is_none()));
}

#[gpui::test]
fn no_shortcut_reaches_the_tabs_under_a_dialog_of_the_administration(cx: &mut TestAppContext) {
    let (mut w, _) = administrator(cx);
    w.tab(TabAction::OpenChat(id_of(GENERAL)));
    let delete = AdminAction::AskDeleteChannel(id_of(GAMES));
    let add = AdminAction::OpenAddChannel { after: None };
    for (open, dialog) in [
        (AdminAction::OpenRoles, "roles-popup"),
        (add, "add-channel-name"),
        (delete, "delete-channel"),
    ] {
        w.act(Action::Admin(open));
        assert!(w.shows(dialog));
        w.keys("ctrl-w");
        assert!(w.shows(dialog));
        assert_eq!(w.fronts(), [Content::Chat(id_of(GENERAL))], "{dialog}");
        w.keys("escape");
        assert!(!w.shows(dialog), "{dialog}");
    }
}

#[gpui::test]
fn a_profile_shows_roles_and_groups_and_changes_them_with_the_right(cx: &mut TestAppContext) {
    let (mut w, asked) = window(Permissions::ADMINISTRATOR, 2, cx);
    w.tab(TabAction::OpenProfile(mia()));
    w.click("profile-role-6-remove");
    w.click("profile-group-301-remove");
    let role = |give| AdminAsk::GiveRole {
        client: mia(),
        role: HELPER.into(),
        give,
    };
    let group = |group: u64, give| AdminAsk::GiveGroup {
        client: mia(),
        group: group.into(),
        give,
    };
    assert_eq!(asked.take(), [role(false), group(301, false)]);

    w.click("profile-group-add");
    w.click("give-group-303");
    w.click("give-group-304");
    assert_eq!(asked.take(), [group(303, true), group(304, true)]);
    w.keys("escape");
    assert!(!w.shows("profile-picker"));
    w.click("profile-role-add");
    assert!(w.shows("give-role-6-ticked"));
    w.click_at(point(px(5.0), px(5.0)), MouseButton::Left, 1);
    assert!(!w.shows("profile-picker"));
}

#[gpui::test]
fn without_the_right_a_profile_only_shows_them(cx: &mut TestAppContext) {
    let (mut w, _) = window(Permissions::default(), 2, cx);
    w.tab(TabAction::OpenProfile(mia()));
    assert!(w.shows("profile-role-6") && w.shows("profile-group-302"));
    for control in [
        "profile-role-6-remove",
        "profile-group-301-remove",
        "profile-role-add",
        "profile-group-add",
    ] {
        assert!(!w.shows(control), "{control}");
    }
    // Nobody gave ana anything.
    w.tab(TabAction::OpenProfile(client_of(ANA)));
    assert!(!w.shows("profile-roles") && !w.shows("profile-groups"));
}

#[test]
fn a_role_has_a_picture_only_by_a_word_in_its_name() {
    let icon = |name| role_icon(name, 16.0, theme::text()).is_some();
    assert!(icon("Owner") && icon("Administrator") && icon("Moderators"));
    assert!(!icon("Sound crew"));
}

/// Kept for the tests of the list of channels and people.
pub(crate) fn moved_under(channel: u64, after: Option<u64>) -> AdminAsk {
    AdminAsk::EditChannel {
        channel: channel.into(),
        edit: ChannelEdit::After(after.map(Into::into)),
    }
}

/// The people's tab of a server like [`office`]'s.
pub(crate) fn people(
    rights: Permissions,
    groups: u64,
    cx: &mut TestAppContext,
) -> (TestWindow<'_>, Asked) {
    let (mut w, asked) = window(rights, groups, cx);
    w.act(Action::SelectSidebarTab(SidebarTab::People));
    (w, asked)
}
