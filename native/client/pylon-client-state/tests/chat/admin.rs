//! What is asked of the administration, what the answers do, and what is said.

use pylon_call_api::{Cue, NotificationRow};
use pylon_chat_api::{
    AdminAnswer, AdminAsk, Ban, ChannelAdmin, ChannelEdit, ChatEvent, Group, Invite, OverwriteKind,
    Permissions as P, RegistrationMode, Secret, ServerFacts, ServerLimits, Tags,
};
use pylon_client_state::admin::channel::{
    checked_limit, checked_name, delete_text, limit_note, name_counter,
};
use pylon_client_state::admin::words::{BAN_LENGTHS, BAN_MAX_MS, custom_ban_ms, uptime_text};
use pylon_client_state::admin::{
    ChannelDialog, ChannelField, InviteStatus, RightState, RoleMark, RolesTab, Tag, role_mark,
};
use pylon_client_state::chat::layout::Content;
use pylon_client_state::{Action, AdminAction, Changed, FileWrite, OpenMenu, Outcome, StoredFiles};

use crate::access::*;
use crate::support::*;

const HOUR: u64 = 3_600_000;

pub fn admin(desk: &mut Desk, action: AdminAction) -> Outcome {
    desk.act(Action::Admin(action))
}

fn ask(desk: &mut Desk, ask: AdminAsk) -> Outcome {
    admin(desk, AdminAction::Ask(ask))
}

/// Asks, and has the server take it or refuse it. Gives what came of the answer.
fn done(desk: &mut Desk, what: AdminAsk, answer: Result<AdminAnswer, u16>) -> Outcome {
    let out = ask(desk, what);
    settle(desk, &out, answer)
}

/// Answers the last request that was sent.
fn settle(desk: &mut Desk, out: &Outcome, answer: Result<AdminAnswer, u16>) -> Outcome {
    let (req_id, _) = asks(out).pop().expect("something was asked");
    desk.chat(ChatEvent::AdminDone {
        req_id,
        result: answer.map_err(|status| refused(status, "")),
    })
}

fn group(n: u64, name: &str) -> Group {
    Group {
        id: id(n),
        name: name.into(),
        icon: None,
    }
}

fn mias_ban() -> Ban {
    Ban {
        client: id(9),
        name: "Zoe".into(),
        avatar: None,
        reason: Some("spam".into()),
        expires_at_ms: None,
    }
}

fn invite(n: u64) -> Invite {
    Invite {
        id: id(n),
        code: format!("CODE{n}"),
        label: None,
        created_by: Some(id(MIA)),
        expires_at_ms: START_MS + HOUR,
        max_uses: None,
        uses: 0,
        revoked: false,
    }
}

fn owner() -> Desk {
    let mut desk = holding(&[OWNER]);
    desk.window(true, false, false);
    desk
}

// ── The roster ─────────────────────────────────────────────────────────────

#[test]
fn roles_and_groups_are_asked_for_with_every_snapshot() {
    let mut desk = Desk::signed_out();
    let first = desk.connect();
    assert_eq!(asked_for(&first), [AdminAsk::Roles, AdminAsk::Groups]);
    // Those on their way are not asked for twice.
    assert!(asked_for(&desk.ready(&[])).is_empty());
    for (req_id, _) in asks(&first) {
        desk.chat(ChatEvent::AdminDone {
            req_id,
            result: Err(refused(500, "")),
        });
    }
    assert!(notices(&desk).is_empty(), "nobody asked for them by hand");
    let again = desk.ready_with(&[], true, None);
    assert_eq!(asked_for(&again), [AdminAsk::Roles, AdminAsk::Groups]);
}

#[test]
fn the_roster_goes_with_its_session() {
    let mut desk = owner();
    assert!(desk.model.knows_rights());
    desk.chat(ChatEvent::SessionClosed);
    assert!(!desk.model.knows_rights() && desk.model.admin.tags.is_empty());
}

#[test]
fn an_answer_of_the_session_before_is_not_taken() {
    let mut desk = Desk::connected();
    let old = desk.epoch;
    desk.open_session();
    for req_id in (1_u64 << 32)..(1 << 32) + 20 {
        let result = Ok(AdminAnswer::Roles(builtin()));
        let event = ChatEvent::AdminDone { req_id, result };
        desk.model.chat_event(old, event, desk.now);
    }
    assert!(!desk.model.knows_rights());
}

#[test]
fn a_group_that_is_gone_leaves_everybody_and_the_filter() {
    let mut desk = owner();
    let tagged = Tags {
        roles: vec![],
        groups: vec![group(40, "Crew"), group(41, "Night")],
    };
    desk.chat(ChatEvent::GroupChanged {
        group: group(40, "Crew"),
        gone: false,
    });
    desk.chat(ChatEvent::TagsChanged {
        client: id(MIA),
        tags: tagged,
    });
    admin(&mut desk, AdminAction::ToggleFilter(Tag::Group(id(40))));
    assert_eq!(desk.model.people_rows().len(), 1);

    let out = desk.chat(ChatEvent::GroupChanged {
        group: group(40, "Crew"),
        gone: true,
    });
    assert!(out.changed.contains(Changed::ROSTER | Changed::SIDEBAR));
    assert!(desk.model.admin.groups.is_empty());
    assert_eq!(desk.model.groups_held(&id(MIA)), [group(41, "Night")]);
    assert!(desk.model.admin.people_filter.is_empty());
    assert!(desk.model.people_rows().len() > 1);
}

#[test]
fn what_others_do_to_our_roles_and_groups_is_said() {
    let mut desk = holding(&[]);
    let mut change = |roles: &[u64], groups: Vec<Group>| {
        desk.chat(ChatEvent::TagsChanged {
            client: id(ME),
            tags: Tags {
                groups,
                ..tags(roles)
            },
        });
        notices(&desk).pop()
    };
    let said = |text: &str| Some(text.to_owned());
    let given = change(&[MOD], vec![]);
    assert_eq!(given, said("You were given the \"Moderator\" role"));
    let taken = change(&[], vec![]);
    assert_eq!(taken, said("Your \"Moderator\" role was revoked"));
    let added = change(&[], vec![group(40, "Crew")]);
    assert_eq!(added, said("You were added to the \"Crew\" group"));
    let removed = change(&[], vec![]);
    assert_eq!(removed, said("You were removed from the \"Crew\" group"));
}

#[test]
fn what_we_do_to_our_own_roles_is_said_once_whichever_news_comes_first() {
    for event_first in [true, false] {
        let mut desk = owner();
        let give = AdminAsk::GiveRole {
            client: id(ME),
            role: id(MOD),
            give: true,
        };
        let changed = ChatEvent::TagsChanged {
            client: id(ME),
            tags: tags(&[OWNER, MOD]),
        };
        let out = ask(&mut desk, give);
        if event_first {
            desk.chat(changed);
            settle(&mut desk, &out, Ok(AdminAnswer::Done));
        } else {
            settle(&mut desk, &out, Ok(AdminAnswer::Done));
            desk.chat(changed);
        }
        assert_eq!(notices(&desk), ["Assigned \"Moderator\" to Chris"]);

        // The next change is somebody else's.
        desk.chat(ChatEvent::TagsChanged {
            client: id(ME),
            tags: tags(&[OWNER]),
        });
        desk.chat(ChatEvent::TagsChanged {
            client: id(ME),
            tags: tags(&[OWNER, MOD]),
        });
        assert_eq!(notices(&desk).len(), 3, "event first: {event_first}");
    }
}

#[test]
fn the_filter_takes_whoever_has_any_pick_and_goes_with_the_search() {
    let mut desk = owner();
    for (who, roles) in [(MIA, MOD), (ANA, ADMIN)] {
        desk.chat(ChatEvent::TagsChanged {
            client: id(who),
            tags: tags(&[roles]),
        });
    }
    let names = |desk: &Desk| -> Vec<String> {
        let rows = desk.model.people_rows();
        rows.into_iter().map(|row| row.name).collect()
    };
    let everybody = names(&desk);
    assert!(
        everybody.len() > 3,
        "the group chat is among them: {everybody:?}"
    );
    let picks = |desk: &mut Desk, role| admin(desk, AdminAction::ToggleFilter(Tag::Role(id(role))));
    let out = picks(&mut desk, MOD);
    assert!(out.changed.contains(Changed::SIDEBAR));
    assert_eq!(names(&desk), ["Mia"]);
    picks(&mut desk, ADMIN);
    assert_eq!(names(&desk).len(), 2);
    desk.act(Action::SetPeopleSearch("an".into()));
    assert_eq!(names(&desk), ["Ana"]);
    desk.act(Action::SetPeopleSearch(String::new()));
    picks(&mut desk, MOD);
    assert_eq!(names(&desk), ["Ana"]);
    admin(&mut desk, AdminAction::ClearFilter);
    assert_eq!(names(&desk), everybody);
}

#[test]
fn the_pickers_list_what_can_be_given_with_what_is_held() {
    let mut desk = owner();
    desk.chat(ChatEvent::GroupChanged {
        group: group(40, "Crew"),
        gone: false,
    });
    desk.chat(ChatEvent::TagsChanged {
        client: id(MIA),
        tags: tags(&[MOD]),
    });
    let give = AdminAsk::GiveRole {
        client: id(MIA),
        role: id(ADMIN),
        give: true,
    };
    ask(&mut desk, give.clone());
    let choices = desk.model.role_choices(&id(MIA));
    let shown: Vec<_> = choices
        .iter()
        .map(|c| (c.name.as_str(), c.held, c.asking))
        .collect();
    assert_eq!(
        shown,
        [("Moderator", true, false), ("Administrator", false, true)]
    );
    let groups = desk.model.group_choices(&id(MIA));
    assert_eq!(groups.len(), 1);
    assert!(!groups[0].held);
    let held = desk.model.roles_held(&id(MIA));
    assert_eq!(
        held.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
        ["Moderator"]
    );
    // Once more while it is on its way sends nothing.
    assert!(asks(&ask(&mut desk, give)).is_empty());
}

#[test]
fn a_role_gets_its_picture_by_its_name() {
    assert_eq!(role_mark("Server OWNER"), Some(RoleMark::Owner));
    assert_eq!(role_mark("Administrator"), Some(RoleMark::Admin));
    assert_eq!(role_mark("Moderator"), Some(RoleMark::Mod));
    assert_eq!(role_mark("Friend"), None);
}

// ── Each request and its words ─────────────────────────────────────────────

fn edit(edit: ChannelEdit) -> AdminAsk {
    AdminAsk::EditChannel {
        channel: id(GENERAL),
        edit,
    }
}

/// Every request a click sends, what is said when the server took it, its sound, and what is said
/// when it did not.
fn clicks() -> Vec<(AdminAsk, Option<&'static str>, Option<Cue>, &'static str)> {
    let (mia, moderator) = (id(MIA), id(MOD));
    let role = |give| AdminAsk::GiveRole {
        client: mia.clone(),
        role: moderator.clone(),
        give,
    };
    let crew = |give| AdminAsk::GiveGroup {
        client: mia.clone(),
        group: id(40),
        give,
    };
    let edited = Some(Cue::ChannelEdited);
    vec![
        (
            role(true),
            Some("Assigned \"Moderator\" to Mia"),
            None,
            "assign role",
        ),
        (
            role(false),
            Some("Revoked \"Moderator\" from Mia"),
            None,
            "remove role",
        ),
        (
            crew(true),
            Some("Assigned \"Crew\" to Mia"),
            None,
            "update group",
        ),
        (
            crew(false),
            Some("Removed \"Crew\" from Mia"),
            None,
            "update group",
        ),
        (
            AdminAsk::CreateGroup {
                name: "New".into(),
                icon: None,
            },
            Some("Created group \"New\""),
            None,
            "create group",
        ),
        (
            AdminAsk::Kick {
                client: mia.clone(),
                reason: None,
            },
            None,
            None,
            "kick user",
        ),
        (
            AdminAsk::Ban {
                client: mia.clone(),
                duration_ms: 0,
                reason: Some("spam".into()),
            },
            None,
            None,
            "ban user",
        ),
        (AdminAsk::Unban(mia.clone()), None, None, "unban user"),
        (
            AdminAsk::ResetCode(mia.clone()),
            None,
            None,
            "issue a reset code",
        ),
        (
            AdminAsk::Move {
                client: mia.clone(),
                channel: Some(id(GAMES)),
            },
            None,
            None,
            "move user",
        ),
        (
            AdminAsk::Gag {
                client: mia.clone(),
                on: true,
            },
            None,
            None,
            "gag user",
        ),
        (
            AdminAsk::Gag {
                client: mia.clone(),
                on: false,
            },
            None,
            None,
            "ungag user",
        ),
        (
            AdminAsk::CreateChannel {
                name: "New".into(),
                user_limit: 0,
                after: None,
            },
            None,
            Some(Cue::ChannelCreated),
            "create channel",
        ),
        (
            AdminAsk::DeleteChannel(id(GENERAL)),
            None,
            Some(Cue::ChannelDeleted),
            "delete channel",
        ),
        (
            edit(ChannelEdit::Name("New".into())),
            Some("Channel renamed"),
            edited,
            "rename channel",
        ),
        (
            edit(ChannelEdit::Description("New".into())),
            Some("Channel description updated"),
            edited,
            "update channel description",
        ),
        (
            edit(ChannelEdit::UserLimit(3)),
            Some("User limit updated"),
            edited,
            "update user limit",
        ),
        (
            edit(ChannelEdit::Icon(Some("data:image/png;base64,AAAA".into()))),
            Some("Channel icon updated"),
            edited,
            "set channel icon",
        ),
        (
            edit(ChannelEdit::Icon(None)),
            Some("Channel icon removed"),
            edited,
            "set channel icon",
        ),
        (
            edit(ChannelEdit::After(Some(id(GAMES)))),
            Some("Channel moved"),
            Some(Cue::ChannelMoved),
            "reorder channel",
        ),
        (
            AdminAsk::SetOverwrite {
                channel: id(GENERAL),
                overwrite: for_role(MOD, P::SPEAK, NONE),
            },
            Some("Channel permissions updated"),
            edited,
            "update channel permissions",
        ),
        (
            AdminAsk::RemoveOverwrite {
                channel: id(GENERAL),
                kind: OverwriteKind::Role,
                id: moderator.clone(),
            },
            Some("Channel permission removed"),
            edited,
            "remove channel permission",
        ),
        (
            AdminAsk::SetRegistration(RegistrationMode::Invite),
            Some("Registration is now invite only"),
            None,
            "change registration",
        ),
        (
            AdminAsk::SetRegistration(RegistrationMode::Open),
            Some("Registration is open"),
            None,
            "change registration",
        ),
        (
            AdminAsk::CreateInvite {
                label: None,
                expires_in_ms: HOUR,
                max_uses: Some(1),
            },
            None,
            None,
            "create invite",
        ),
        (AdminAsk::RevokeInvite(id(70)), None, None, "revoke invite"),
        (AdminAsk::Invites, None, None, "load invites"),
        (AdminAsk::Settings, None, None, "load server settings"),
    ]
}

fn with_a_group() -> Desk {
    let mut desk = owner();
    desk.chat(ChatEvent::GroupChanged {
        group: group(40, "Crew"),
        gone: false,
    });
    desk.change_directory(|d| {
        d.voice.insert(id(MIA), voice_info(id(GENERAL)));
    });
    desk
}

#[test]
fn every_click_sends_its_request_and_says_what_came_of_it() {
    for (what, success, cue, failure) in clicks() {
        let mut desk = with_a_group();
        let out = ask(&mut desk, what.clone());
        assert_eq!(asked_for(&out), std::slice::from_ref(&what));
        let out = settle(&mut desk, &out, Ok(AdminAnswer::Done));
        assert_eq!(
            notices(&desk),
            success.into_iter().collect::<Vec<_>>(),
            "{what:?}"
        );
        assert_eq!(cues(&out), cue.into_iter().collect::<Vec<_>>(), "{what:?}");

        let mut desk = with_a_group();
        let out = done(&mut desk, what.clone(), Err(403));
        let said = format!("Failed to {failure}: refused with 403");
        assert_eq!(notices(&desk), [said]);
        assert_eq!(cues(&out), [Cue::InsufficientPermissions], "{what:?}");
    }
}

#[test]
fn a_changed_channels_banner_goes_by_its_switch() {
    let mut desk = owner();
    desk.settings(|s| {
        let row = NotificationRow::Sound(Cue::ChannelEdited);
        s.notifications.banners.insert(row, false);
    });
    let out = done(
        &mut desk,
        edit(ChannelEdit::Name("New".into())),
        Ok(AdminAnswer::Done),
    );
    assert!(notices(&desk).is_empty());
    assert_eq!(cues(&out), [Cue::ChannelEdited]);
}

#[test]
fn what_the_server_would_refuse_is_not_sent() {
    let long = |n: usize| Some("x".repeat(n));
    let kick = |reason| AdminAsk::Kick {
        client: id(MIA),
        reason,
    };
    let ban = |duration_ms| AdminAsk::Ban {
        client: id(MIA),
        duration_ms,
        reason: None,
    };
    let invite = |label, expires_in_ms, max_uses| AdminAsk::CreateInvite {
        label,
        expires_in_ms,
        max_uses,
    };
    let group = |n: usize, icon| AdminAsk::CreateGroup {
        name: "x".repeat(n),
        icon,
    };
    let fine = [
        kick(long(512)),
        ban(BAN_MAX_MS),
        invite(long(64), 60_000, Some(1000)),
        group(64, None),
        edit(ChannelEdit::Name("x".repeat(100))),
        edit(ChannelEdit::Description("x".repeat(1024))),
        edit(ChannelEdit::UserLimit(999)),
    ];
    for what in fine {
        let mut desk = owner();
        assert_eq!(asked_for(&ask(&mut desk, what.clone())), [what]);
    }
    let picture = format!("data:image/png;base64,{}", "A".repeat(2_000));
    let refused = [
        (
            kick(long(513)),
            "kick user: Reason is too long (max 512 characters).",
        ),
        (
            ban(BAN_MAX_MS + 1),
            "ban user: A ban lasts at most 4 weeks.",
        ),
        (
            invite(long(65), HOUR, None),
            "create invite: Label is too long (max 64 characters).",
        ),
        (
            invite(None, HOUR, Some(1001)),
            "create invite: Max uses must be a whole number from 1 to 1000.",
        ),
        (
            invite(None, 59_999, None),
            "create invite: An invite lasts from 1 minute to 30 days.",
        ),
        (
            group(65, None),
            "create group: Group name is too long (max 64 characters).",
        ),
        (group(0, None), "create group: Group name is required."),
        (
            edit(ChannelEdit::Name("x".repeat(101))),
            "rename channel: Channel name is too long (max 100 characters).",
        ),
        (
            edit(ChannelEdit::UserLimit(1000)),
            "update user limit: The user limit can be at most 999.",
        ),
    ];
    for (what, said) in refused {
        let mut desk = owner();
        assert!(asks(&ask(&mut desk, what)).is_empty(), "{said}");
        assert_eq!(notices(&desk), [format!("Failed to {said}")]);
    }
    // The support's server takes pictures of 1000 bytes.
    let mut desk = owner();
    assert!(asks(&ask(&mut desk, group(3, Some(picture)))).is_empty());
    assert!(notices(&desk)[0].starts_with("Failed to create group: The picture is larger than"));
}

#[test]
fn a_reason_is_trimmed_and_a_blank_one_is_none() {
    let mut desk = owner();
    let kick = |reason: &str| AdminAsk::Kick {
        client: id(MIA),
        reason: Some(reason.into()),
    };
    let sent = asked_for(&ask(&mut desk, kick("  ")));
    let none = AdminAsk::Kick {
        client: id(MIA),
        reason: None,
    };
    assert_eq!(sent, [none]);
    assert_eq!(asked_for(&ask(&mut desk, kick(" spam "))), [kick("spam")]);
}

#[test]
fn what_changes_nothing_is_not_asked() {
    let mut desk = with_a_group();
    let to_general = AdminAsk::Move {
        client: id(MIA),
        channel: Some(id(GENERAL)),
    };
    let kick_us = AdminAsk::Kick {
        client: id(ME),
        reason: None,
    };
    for what in [to_general, kick_us] {
        assert!(asks(&ask(&mut desk, what)).is_empty());
    }
    assert!(notices(&desk).is_empty());
}

#[test]
fn taking_somebody_out_of_our_own_channel_waits_for_voice_transition_cue() {
    let out_of_voice = AdminAsk::Move {
        client: id(MIA),
        channel: None,
    };
    for ours in [GENERAL, GAMES] {
        let mut desk = with_a_group();
        desk.join(ours);
        // The REST response itself does not chime; VoiceStateUpdate(kicked_channel) cues everyone
        // in the channel (including the kicker) without double-chiming.
        let out = done(&mut desk, out_of_voice.clone(), Ok(AdminAnswer::Done));
        assert!(cues(&out).is_empty());
    }
}

#[test]
fn our_own_change_of_our_channel_does_not_sound_as_somebody_elses() {
    let mut desk = owner();
    desk.join(GENERAL);
    let updated = || ChatEvent::ChannelUpdated {
        channel: id(GENERAL),
        created: false,
        last_message_id: None,
    };
    ask(&mut desk, edit(ChannelEdit::Name("New".into())));
    assert!(cues(&desk.chat(updated())).is_empty());
    desk.wait(2_001);
    assert_eq!(cues(&desk.chat(updated())), [Cue::YourChannelEdited]);
}

// ── The dialogs ────────────────────────────────────────────────────────────

#[test]
fn a_channel_is_made_under_the_one_it_was_asked_from() {
    let mut desk = owner();
    desk.act(Action::OpenMenu(OpenMenu::Channel(id(GENERAL))));
    let after = Some(id(GENERAL));
    admin(
        &mut desk,
        AdminAction::OpenAddChannel {
            after: after.clone(),
        },
    );
    assert!(desk.model.ui.open_menu.is_none());
    let create = |name: &str, user_limit: &str| AdminAction::CreateChannel {
        name: name.into(),
        user_limit: user_limit.into(),
    };
    let error = |desk: &Desk| match &desk.model.admin.channel_dialog {
        Some(ChannelDialog::Add { error, .. }) => error.clone(),
        other => panic!("{other:?}"),
    };
    assert_eq!(error(&desk), None);
    admin(&mut desk, create("  ", "0"));
    assert_eq!(error(&desk).as_deref(), Some("Channel name is required."));
    admin(&mut desk, create("Den", "x"));
    assert!(error(&desk).unwrap().contains("whole number"));

    let out = admin(&mut desk, create(" Den ", ""));
    let made = AdminAsk::CreateChannel {
        name: "Den".into(),
        user_limit: 0,
        after,
    };
    assert_eq!(asked_for(&out), [made]);
    assert!(desk.model.admin.channel_dialog.is_none());
}

#[test]
fn a_channel_goes_to_the_end_when_the_one_it_was_to_go_under_is_gone() {
    let mut desk = owner();
    let after = Some(id(GAMES));
    admin(&mut desk, AdminAction::OpenAddChannel { after });
    desk.change_directory(|d| d.channels.retain(|c| c.id != id(GAMES)));
    let out = admin(
        &mut desk,
        AdminAction::CreateChannel {
            name: "Den".into(),
            user_limit: "5".into(),
        },
    );
    let made = AdminAsk::CreateChannel {
        name: "Den".into(),
        user_limit: 5,
        after: None,
    };
    assert_eq!(asked_for(&out), [made]);
}

#[test]
fn a_channel_is_deleted_after_the_question_whose_words_follow_the_channel() {
    let mut desk = with_a_group();
    admin(&mut desk, AdminAction::AskDeleteChannel(id(GENERAL)));
    let words = |desk: &Desk| desk.model.delete_channel_text().unwrap();
    assert_eq!(words(&desk), delete_text("General", false, 1));
    desk.change_directory(|d| {
        d.channels[0].name = "Lobby".into();
        d.voice.insert(id(ME), voice_info(id(GENERAL)));
    });
    assert_eq!(words(&desk), delete_text("Lobby", true, 1));
    let out = admin(&mut desk, AdminAction::DeleteChannel);
    assert_eq!(asked_for(&out), [AdminAsk::DeleteChannel(id(GENERAL))]);
    assert!(desk.model.admin.channel_dialog.is_none());

    admin(&mut desk, AdminAction::AskDeleteChannel(id(GAMES)));
    desk.change_directory(|d| d.channels.retain(|c| c.id != id(GAMES)));
    assert!(
        desk.model.admin.channel_dialog.is_none(),
        "it went with its channel"
    );
}

#[test]
fn escape_closes_the_dialogs_of_the_administration_one_at_a_time() {
    let mut desk = owner();
    admin(&mut desk, AdminAction::OpenRoles);
    assert_eq!(desk.model.admin.roles_popup, Some(RolesTab::Groups));
    admin(&mut desk, AdminAction::ShowRoles(RolesTab::Roles));
    admin(&mut desk, AdminAction::OpenAddChannel { after: None });
    let code = AdminAnswer::ResetCode {
        code: Secret::new("abcdefgh2345".into()),
        expires_at_ms: START_MS + HOUR,
    };
    done(&mut desk, AdminAsk::ResetCode(id(MIA)), Ok(code));
    let shown = desk.model.admin.reset_code.clone().unwrap();
    assert_eq!(shown.code.expose(), "ABCD-EFGH-2345");
    assert_eq!(
        desk.model.reset_code_line().unwrap(),
        "Give this code to Mia. It works once, until 23:13, and is not shown again."
    );
    assert!(desk.model.covers_panes());

    let open = |desk: &Desk| {
        let admin = &desk.model.admin;
        (
            admin.reset_code.is_some(),
            admin.channel_dialog.is_some(),
            admin.roles_popup.is_some(),
        )
    };
    let mut seen = vec![open(&desk)];
    for _ in 0..3 {
        desk.act(Action::Escape);
        seen.push(open(&desk));
    }
    let (yes, no) = (true, false);
    assert_eq!(
        seen,
        [(yes, yes, yes), (no, yes, yes), (no, no, yes), (no, no, no)]
    );
    assert!(!desk.model.covers_panes());
}

#[test]
fn a_dialog_goes_with_the_right_to_it() {
    let mut desk = holding(&[MOD]);
    admin(&mut desk, AdminAction::OpenAddChannel { after: None });
    assert!(desk.model.admin.channel_dialog.is_some());
    desk.chat(ChatEvent::TagsChanged {
        client: id(ME),
        tags: tags(&[]),
    });
    assert!(desk.model.admin.channel_dialog.is_none());
    admin(&mut desk, AdminAction::OpenAddChannel { after: None });
    assert!(
        desk.model.admin.channel_dialog.is_none(),
        "nor does it open"
    );
}

// ── Channel Details: channelEdit.test.mjs ──────────────────────────────────

#[test]
fn the_question_before_a_channel_is_deleted_says_who_is_in_it() {
    let presence = |us, others| delete_text("General", us, others).presence;
    let text = |who: &str| {
        Some(format!(
            "{who} in this channel and will be disconnected from voice."
        ))
    };
    assert_eq!(delete_text("General", false, 0).title, "Delete “General”?");
    assert_eq!(presence(false, 0), None);
    assert_eq!(presence(true, 0), text("You are"));
    assert_eq!(presence(true, 1), text("You and 1 other person are"));
    assert_eq!(presence(true, 3), text("You and 3 others are"));
    assert_eq!(presence(false, 1), text("1 person is"));
    assert_eq!(presence(false, 4), text("4 people are"));
    let odd = "  \"Quoted\" “curly” 🎮🍅 ";
    assert_eq!(delete_text(odd, false, 0).title, format!("Delete “{odd}”?"));
}

#[test]
fn a_channels_name_is_trimmed_required_and_counted_in_code_points() {
    for blank in ["", "   "] {
        assert_eq!(
            checked_name(blank, 100).unwrap_err(),
            "Channel name is required."
        );
    }
    assert_eq!(checked_name("  Lobby \t", 100).unwrap(), "Lobby");
    assert!(checked_name(&"x".repeat(40), 40).is_ok());
    assert_eq!(
        checked_name(&"x".repeat(41), 40).unwrap_err(),
        "Channel name is too long (max 40 characters)."
    );
    assert!(checked_name(&"🎮".repeat(100), 100).is_ok());
    assert!(checked_name(&"🎮".repeat(101), 100).is_err());
}

#[test]
fn the_count_of_a_name_shows_from_twenty_before_the_limit() {
    let counter = |n: usize| name_counter(&"x".repeat(n), 100);
    assert_eq!(counter(79), None);
    assert_eq!(counter(80), Some(("80 / 100".into(), false)));
    assert_eq!(counter(100), Some(("100 / 100".into(), false)));
    assert_eq!(counter(101), Some(("101 / 100".into(), true)));
    let emoji = format!("  {}  ", "🎮".repeat(85));
    assert_eq!(name_counter(&emoji, 100), Some(("85 / 100".into(), false)));
}

#[test]
fn a_user_limit_is_a_whole_number_up_to_999() {
    for empty in ["", "  "] {
        assert_eq!(
            checked_limit(empty).unwrap_err(),
            "Enter a number. 0 means unlimited."
        );
    }
    for text in ["abc", "-1", "1.5", "1e3", " 5 5 ", "+3", "１２"] {
        let whole = "The user limit must be a whole number, 0 or more.";
        assert_eq!(checked_limit(text).unwrap_err(), whole, "{text}");
    }
    for (text, limit) in [("0", 0), ("007", 7), (" 12 ", 12), ("999", 999)] {
        assert_eq!(checked_limit(text), Ok(limit));
    }
    for text in ["1000", "99999999999999999999"] {
        assert_eq!(
            checked_limit(text).unwrap_err(),
            "The user limit can be at most 999."
        );
    }
}

#[test]
fn a_limit_below_the_people_in_the_channel_has_a_note() {
    for text in ["0", "3", "5", "", "abc", "1.5", "-1", "1000"] {
        assert_eq!(limit_note(text, 3), None, "{text}");
    }
    let note = limit_note(" 1 ", 3).unwrap();
    assert_eq!(
        note,
        "3 people are in the channel now. Nobody is removed; no one else can join until it is \
         below the limit."
    );
}

#[test]
fn an_editor_closes_once_the_server_took_the_change_and_stays_open_when_not() {
    let (channel, field) = (id(GENERAL), ChannelField::Name);
    let open = || AdminAction::OpenEditor {
        channel: channel.clone(),
        field,
    };
    let typed = |text: &str| AdminAction::TypeEditor {
        channel: channel.clone(),
        field,
        text: text.into(),
    };
    let save = || AdminAction::SaveEditor {
        channel: channel.clone(),
        field,
    };
    let editor = |desk: &Desk| desk.model.channel_editor(&channel, field).cloned();
    let mut desk = owner();
    admin(&mut desk, open());
    assert_eq!(editor(&desk).unwrap().text, "General");
    admin(&mut desk, typed(" "));
    admin(&mut desk, save());
    assert_eq!(
        editor(&desk).unwrap().error.as_deref(),
        Some("Channel name is required.")
    );
    admin(&mut desk, typed("Lobby"));
    assert_eq!(editor(&desk).unwrap().error, None);
    admin(&mut desk, open());
    assert_eq!(editor(&desk).unwrap().text, "Lobby", "what was typed stays");

    let out = admin(&mut desk, save());
    assert_eq!(asked_for(&out), [edit(ChannelEdit::Name("Lobby".into()))]);
    assert!(editor(&desk).unwrap().saving);
    admin(&mut desk, typed("no"));
    let close = AdminAction::CloseEditor {
        channel: channel.clone(),
        field,
    };
    admin(&mut desk, close.clone());
    assert_eq!(editor(&desk).unwrap().text, "Lobby");
    settle(&mut desk, &out, Err(500));
    let kept = editor(&desk).unwrap();
    assert!(!kept.saving && kept.text == "Lobby");

    let out = admin(&mut desk, save());
    settle(&mut desk, &out, Ok(AdminAnswer::Done));
    assert_eq!(editor(&desk), None);

    // One that changes nothing closes without asking.
    admin(&mut desk, open());
    admin(&mut desk, typed(" General "));
    assert!(asks(&admin(&mut desk, save())).is_empty());
    assert_eq!(editor(&desk), None);
    admin(&mut desk, open());
    admin(&mut desk, close);
    assert_eq!(editor(&desk), None);
}

#[test]
fn channel_details_show_what_is_set_and_offer_what_may_be_changed() {
    let mut desk = with_a_group();
    let settings = |description: &str| ChatEvent::ChannelAdminChanged {
        channel: id(GENERAL),
        admin: ChannelAdmin {
            description: Some(description.into()),
            user_limit: 5,
            overwrites: vec![for_role(MOD, P::SPEAK, NONE), for_user(MIA, NONE, P::SPEAK)],
        },
    };
    desk.chat(settings("Talk"));
    let details = |desk: &Desk| desk.model.channel_details(&id(GENERAL)).unwrap();
    let shown = details(&desk);
    assert_eq!(shown.name, "General");
    assert_eq!(shown.description.as_deref(), Some("Talk"));
    assert_eq!((shown.members, shown.user_limit), (1, 5));
    assert!(shown.can_edit && shown.can_manage_overwrites);
    desk.chat(settings(""));
    assert_eq!(details(&desk).description, None, "an emptied one is none");

    let rows = desk.model.overwrite_rows(&id(GENERAL));
    let names: Vec<&str> = rows.iter().map(|row| row.name.as_str()).collect();
    assert_eq!(names, ["Moderator", "Mia"]);
    let targets = desk.model.overwrite_targets(&id(GENERAL));
    let names: Vec<&str> = targets.iter().map(|row| row.name.as_str()).collect();
    assert_eq!(
        names,
        ["@everyone", "Administrator", "Owner", "Ana", "Ben", "Chris"]
    );

    // A moderator changes the channel, but nobody's rights in it.
    desk.chat(ChatEvent::TagsChanged {
        client: id(ME),
        tags: tags(&[MOD]),
    });
    let shown = details(&desk);
    assert!(shown.can_edit && !shown.can_manage_overwrites);
    assert!(
        desk.model
            .overwrite_rows(&id(GENERAL))
            .iter()
            .all(|row| !row.can_edit)
    );
    assert!(desk.model.overwrite_targets(&id(GENERAL)).is_empty());
}

#[test]
fn an_overwrite_is_edited_right_by_right_and_keeps_those_that_are_not_listed() {
    let mut desk = owner();
    let held = for_role(MOD, P::SPEAK | P::MANAGE_MESSAGES, P::STREAM);
    desk.chat(ChatEvent::ChannelAdminChanged {
        channel: id(GENERAL),
        admin: ChannelAdmin {
            overwrites: vec![held],
            ..ChannelAdmin::default()
        },
    });
    let open = || AdminAction::EditOverwrite {
        channel: id(GENERAL),
        kind: OverwriteKind::Role,
        id: id(MOD),
    };
    admin(&mut desk, open());
    let state = |desk: &Desk, label: &str| {
        let rows = desk.model.right_rows();
        assert_eq!(rows.len(), 13);
        rows.iter().find(|row| row.label == label).unwrap().state
    };
    assert_eq!(state(&desk, "Speak"), RightState::Allow);
    assert_eq!(state(&desk, "Stream"), RightState::Deny);
    assert_eq!(state(&desk, "Connect"), RightState::Inherit);
    for (right, state) in [
        (P::SPEAK, RightState::Deny),
        (P::STREAM, RightState::Inherit),
        (P::CONNECT, RightState::Allow),
    ] {
        admin(&mut desk, AdminAction::SetRight { right, state });
    }
    let out = admin(&mut desk, AdminAction::SaveOverwrite);
    let saved = AdminAsk::SetOverwrite {
        channel: id(GENERAL),
        overwrite: for_role(MOD, P::CONNECT | P::MANAGE_MESSAGES, P::SPEAK),
    };
    assert_eq!(asked_for(&out), [saved]);
    assert!(desk.model.admin.overwrite_editor.is_none());

    admin(&mut desk, open());
    let out = admin(&mut desk, AdminAction::SaveOverwrite);
    assert!(asks(&out).is_empty(), "nothing was changed");
}

#[test]
fn a_right_we_lack_cannot_be_given_in_the_editor() {
    let mut roles = builtin();
    roles[0].permissions = P(EVERYBODYS.0 & !P::STREAM.0);
    roles.push(role(60, P::MANAGE_ROLES, 60));
    let mut desk = Desk::connected();
    roster(&mut desk, roles, &[(ME, &[60])], vec![]);
    admin(
        &mut desk,
        AdminAction::EditOverwrite {
            channel: id(GENERAL),
            kind: OverwriteKind::User,
            id: id(MIA),
        },
    );
    let rows = desk.model.right_rows();
    let fixed: Vec<&str> = rows
        .iter()
        .filter(|r| !r.can_change)
        .map(|r| r.label)
        .collect();
    let lacking = ["Move Members", "Mute Members", "Stream", "Deafen Members"];
    assert_eq!(fixed, lacking);
}

#[test]
fn a_dragged_channel_goes_under_the_one_above_the_gap_and_nowhere_beside_itself() {
    let mut desk = owner();
    desk.change_directory(|d| {
        d.channels
            .insert(2, crate::common::voice_channel(102, "Den"));
    });
    // General, Games, Den
    let drop = |dragged: u64, beside: u64, below| {
        let ask = desk.model.channel_drop(&id(dragged), &id(beside), below)?;
        match ask {
            AdminAsk::EditChannel {
                edit: ChannelEdit::After(after),
                ..
            } => Some(after),
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(drop(102, GENERAL, false), Some(None));
    assert_eq!(drop(102, GENERAL, true), Some(Some(id(GENERAL))));
    assert_eq!(drop(102, GAMES, false), Some(Some(id(GENERAL))));
    assert_eq!(drop(GENERAL, 102, true), Some(Some(id(102))));
    assert_eq!(drop(GENERAL, GAMES, true), Some(Some(id(GAMES))));
    for (beside, below) in [(GAMES, false), (GAMES, true), (GENERAL, true), (102, false)] {
        assert_eq!(drop(GAMES, beside, below), None, "{beside} {below}");
    }
    let member = holding(&[]);
    assert_eq!(
        member.model.channel_drop(&id(GAMES), &id(GENERAL), false),
        None
    );
}

// ── Bans ───────────────────────────────────────────────────────────────────

/// The owner, with the bans answered.
fn with_bans(bans: Vec<Ban>) -> Desk {
    let mut desk = Desk::connected();
    let out = roster(&mut desk, builtin(), &[(ME, &[OWNER])], vec![]);
    let is_bans = |ask: &AdminAsk| *ask == AdminAsk::Bans;
    answer(&mut desk, &out, is_bans, AdminAnswer::Bans(bans));
    desk
}

#[test]
fn the_banned_are_among_the_people_for_whoever_may_lift_bans() {
    let mut desk = with_bans(vec![mias_ban()]);
    let banned = desk.model.banned_people();
    assert_eq!(banned.len(), 1);
    let rights = desk.model.person_rights(&id(9));
    assert!(rights.banned && rights.unban && !rights.ban && !rights.groups);
    desk.act(Action::SetPeopleSearch("mi".into()));
    assert!(desk.model.banned_people().is_empty());
    desk.act(Action::SetPeopleSearch(String::new()));

    desk.chat(ChatEvent::TagsChanged {
        client: id(ME),
        tags: tags(&[]),
    });
    assert!(desk.model.banned_people().is_empty());
    assert_eq!(desk.model.admin.bans.value, None);
    let member = roster(&mut Desk::connected(), builtin(), &[], vec![]);
    assert!(!asked_for(&member).contains(&AdminAsk::Bans));
}

#[test]
fn the_menu_of_somebody_banned_stays_open_until_the_ban_is_lifted() {
    let mut desk = with_bans(vec![mias_ban()]);
    let menu = OpenMenu::MemberMenu {
        client: id(9),
        channel: None,
    };
    desk.act(Action::OpenMenu(menu.clone()));
    desk.change_directory(|_| {});
    assert_eq!(desk.model.ui.open_menu, Some(menu));
    desk.chat(ChatEvent::BanLifted(id(9)));
    desk.change_directory(|_| {});
    assert_eq!(desk.model.ui.open_menu, None);
}

#[test]
fn a_restored_page_we_have_no_right_to_closes_once_our_rights_are_known() {
    let mut desk = with_bans(vec![]);
    open(&mut desk, Content::Bans);
    let tab = desk.tab_of(&Content::Bans);
    desk.tab(pylon_client_state::TabAction::Pin(tab));
    let saved = desk.wait(1_000).files;
    let layouts = saved.into_iter().find_map(|file| match file {
        FileWrite::TabLayouts(layouts) => Some(layouts),
        _ => None,
    });
    for (ours, stays) in [(&[OWNER][..], true), (&[][..], false)] {
        let mut desk = Desk::with_files(StoredFiles {
            layouts: layouts.clone().expect("the tabs were written"),
            ..StoredFiles::default()
        });
        desk.connect();
        assert!(
            desk.contents().contains(&Content::Bans),
            "nothing is known yet"
        );
        roster(&mut desk, builtin(), &[(ME, ours)], vec![]);
        assert_eq!(desk.contents().contains(&Content::Bans), stays);
    }
}

#[test]
fn the_list_of_bans_follows_the_news() {
    let mut desk = with_bans(vec![mias_ban()]);
    let banned = || ChatEvent::MemberBanned {
        client: id(BEN),
        name: "Ben".into(),
        reason: None,
        at_unix_ms: START_MS,
    };
    let out = desk.chat(banned());
    assert_eq!(asked_for(&out), [AdminAsk::Bans]);
    // More news while the list is on its way: it may have been written before.
    assert!(asks(&desk.chat(banned())).is_empty());
    let again = settle(&mut desk, &out, Ok(AdminAnswer::Bans(vec![mias_ban()])));
    assert_eq!(asked_for(&again), [AdminAsk::Bans]);
    let last = settle(&mut desk, &again, Ok(AdminAnswer::Bans(vec![mias_ban()])));
    assert!(asks(&last).is_empty());

    ask(&mut desk, AdminAsk::Unban(id(9)));
    assert!(desk.model.ban_rows("")[0].lifting);
    let out = desk.chat(ChatEvent::BanLifted(id(9)));
    assert!(out.changed.contains(Changed::ADMIN));
    assert!(desk.model.ban_rows("").is_empty());
}

#[test]
fn a_ban_reads_until_when_and_why_and_is_found_by_either() {
    let until = Ban {
        client: id(8),
        name: "Yan".into(),
        reason: None,
        expires_at_ms: Some(START_MS),
        ..mias_ban()
    };
    let desk = with_bans(vec![mias_ban(), until]);
    let lines = |query: &str| -> Vec<String> {
        let rows = desk.model.ban_rows(query);
        rows.into_iter().map(|row| row.line).collect()
    };
    assert_eq!(lines(""), ["Permanent · spam", "Until Nov 14, 2023, 22:13"]);
    assert_eq!(lines(" SPAM "), ["Permanent · spam"]);
    assert_eq!(lines("ya"), ["Until Nov 14, 2023, 22:13"]);
    assert!(lines("nobody").is_empty());
}

#[test]
fn a_bans_length_is_chosen_or_typed_in_seconds() {
    let labels: Vec<&str> = BAN_LENGTHS.iter().map(|(label, _)| *label).collect();
    assert_eq!(
        labels,
        ["Permanent", "1 hour", "1 day", "1 week", "4 weeks"]
    );
    assert!(BAN_LENGTHS.iter().all(|(_, ms)| *ms <= BAN_MAX_MS));
    assert_eq!(custom_ban_ms(" 90 "), Ok(90_000));
    assert_eq!(custom_ban_ms("2419200"), Ok(BAN_MAX_MS));
    for text in [
        "2419201",
        "99999999999999999999",
        "18446744073709551615",
        "",
        "0",
        "x",
    ] {
        assert!(custom_ban_ms(text).is_err(), "{text}");
    }
}

// ── The pages ──────────────────────────────────────────────────────────────

fn open(desk: &mut Desk, content: Content) -> Outcome {
    desk.tab(pylon_client_state::TabAction::Open(content))
}

#[test]
fn a_page_loads_each_time_it_comes_to_the_front() {
    let mut desk = with_bans(vec![]);
    let out = open(&mut desk, Content::Bans);
    assert_eq!(asked_for(&out), [AdminAsk::Bans]);
    assert!(desk.model.admin.bans.loading);
    settle(&mut desk, &out, Err(500));
    let bans = &desk.model.admin.bans;
    assert!(!bans.loading && bans.value.is_some());
    assert_eq!(bans.error.as_deref(), Some("refused with 500"));
    assert!(notices(&desk).is_empty(), "the page says it");

    let out = open(&mut desk, Content::ServerSettings);
    assert_eq!(asked_for(&out), [AdminAsk::Settings, AdminAsk::Invites]);
    let out = open(&mut desk, Content::ServerSummary);
    assert_eq!(asked_for(&out), [AdminAsk::ServerFacts]);
    let facts = ServerFacts {
        name: "HQ".into(),
        version: "0.1".into(),
        started_at_ms: START_MS - 51 * HOUR - 14 * 60_000,
    };
    settle(&mut desk, &out, Ok(AdminAnswer::ServerFacts(facts)));
    let summary = desk.model.admin.summary.value.clone().unwrap();
    assert_eq!(summary.uptime, "2d 3h 14m");
    let out = open(&mut desk, Content::Bans);
    assert_eq!(asked_for(&out), [AdminAsk::Bans]);
    assert!(asks(&desk.wait(1_000)).is_empty(), "once each time");
}

#[test]
fn the_uptime_drops_leading_zeros_and_keeps_the_minutes() {
    let minute = 60_000;
    assert_eq!(uptime_text(0), "0m");
    assert_eq!(uptime_text(HOUR + minute), "1h 1m");
    assert_eq!(uptime_text(24 * HOUR), "1d 0m");
}

#[test]
fn a_page_closes_with_the_right_to_it() {
    let mut desk = with_bans(vec![]);
    for page in [
        Content::Bans,
        Content::ServerSettings,
        Content::ServerSummary,
    ] {
        open(&mut desk, page.clone());
        let tab = desk.tab_of(&page);
        desk.tab(pylon_client_state::TabAction::Pin(tab));
    }
    let change = |desk: &mut Desk, ours: &[u64]| {
        desk.chat(ChatEvent::TagsChanged {
            client: id(ME),
            tags: tags(ours),
        });
        desk.contents()
    };
    assert_eq!(change(&mut desk, &[ADMIN]).len(), 3);
    assert_eq!(change(&mut desk, &[]), [Content::ServerSummary]);
}

#[test]
fn the_settings_of_the_server_are_an_administrators_and_its_invites_need_their_right() {
    let mut roles = builtin();
    roles.push(role(60, P::CREATE_INVITES, 60));
    let mut desk = Desk::connected();
    roster(&mut desk, roles, &[(ME, &[60])], vec![]);
    assert!(desk.model.can_manage_server() && !desk.model.can_set_registration());
    let out = open(&mut desk, Content::ServerSettings);
    assert_eq!(asked_for(&out), [AdminAsk::Invites]);
}

#[test]
fn registration_is_changed_once_at_a_time() {
    let mut desk = owner();
    let to = AdminAsk::SetRegistration;
    let out = ask(&mut desk, to(RegistrationMode::Invite));
    assert!(desk.model.server_settings_busy());
    assert!(asks(&ask(&mut desk, to(RegistrationMode::Open))).is_empty());
    let answer = AdminAnswer::Registration(RegistrationMode::Invite);
    settle(&mut desk, &out, Ok(answer));
    let held = desk.model.admin.registration.value;
    assert_eq!(held, Some(RegistrationMode::Invite));
    assert!(
        asks(&ask(&mut desk, to(RegistrationMode::Invite))).is_empty(),
        "it is so"
    );
}

#[test]
fn invites_are_made_listed_and_revoked() {
    let mut desk = owner();
    let make = |label: &str, max_uses: &str| AdminAction::CreateInvite {
        label: label.into(),
        expires_in_ms: HOUR,
        max_uses: max_uses.into(),
    };
    assert!(asks(&admin(&mut desk, make("", "many"))).is_empty());
    assert_eq!(notices(&desk).len(), 1);
    let out = admin(&mut desk, make(" Ana ", " 3 "));
    let made = AdminAsk::CreateInvite {
        label: Some("Ana".into()),
        expires_in_ms: HOUR,
        max_uses: Some(3),
    };
    assert_eq!(asked_for(&out), [made]);
    settle(&mut desk, &out, Ok(AdminAnswer::Invite(invite(1))));
    let out = admin(&mut desk, make("", ""));
    settle(&mut desk, &out, Ok(AdminAnswer::Invite(invite(2))));
    let codes: Vec<_> = desk
        .model
        .invite_rows()
        .into_iter()
        .map(|r| r.code)
        .collect();
    assert_eq!(codes, ["CODE2", "CODE1"], "the newest first");

    let out = ask(&mut desk, AdminAsk::RevokeInvite(id(1)));
    assert!(desk.model.invite_rows()[1].revoking);
    let again = settle(&mut desk, &out, Ok(AdminAnswer::Done));
    assert_eq!(asked_for(&again), [AdminAsk::Invites]);
    let revoked = Invite {
        revoked: true,
        max_uses: Some(1),
        created_by: None,
        ..invite(1)
    };
    settle(
        &mut desk,
        &again,
        Ok(AdminAnswer::Invites(vec![invite(2), revoked])),
    );
    let lines: Vec<_> = desk
        .model
        .invite_rows()
        .into_iter()
        .map(|r| r.line)
        .collect();
    assert_eq!(
        lines,
        [
            "Active · 0/∞ uses · expires Nov 14, 23:13 · by Mia",
            "Revoked · 0/1 uses · expires Nov 14, 23:13 · by Unknown",
        ]
    );
    let link = desk.model.link_of_invite("CODE2").unwrap();
    assert_eq!(link, "pylon://join?host=pylon.example&code=CODE2");
}

#[test]
fn an_invite_is_revoked_before_it_is_expired_before_it_is_used_up() {
    let used = Invite {
        max_uses: Some(1),
        uses: 1,
        ..invite(1)
    };
    let revoked = Invite {
        revoked: true,
        ..used.clone()
    };
    let (early, late) = (START_MS, START_MS + HOUR);
    assert_eq!(InviteStatus::of(&invite(1), early), InviteStatus::Active);
    assert_eq!(InviteStatus::of(&used, early), InviteStatus::UsedUp);
    assert_eq!(InviteStatus::of(&used, late), InviteStatus::Expired);
    assert_eq!(InviteStatus::of(&revoked, late), InviteStatus::Revoked);
}

#[test]
fn the_servers_limits_go_before_our_own() {
    let mut desk = owner();
    desk.chat(ChatEvent::ServerLimits(ServerLimits {
        channel_name_chars: Some(5),
        channel_description_chars: Some(6),
        ..limits()
    }));
    let name = edit(ChannelEdit::Name("Lounge".into()));
    let description = edit(ChannelEdit::Description("A room".into()));
    assert!(asks(&ask(&mut desk, name)).is_empty());
    assert_eq!(asks(&ask(&mut desk, description)).len(), 1);
    assert_eq!(
        desk.model.channel_name_counter("ab"),
        Some(("2 / 5".into(), false))
    );
}
