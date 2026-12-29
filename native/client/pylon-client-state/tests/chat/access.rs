//! Our rights, held against the cases the server tests its own rules with, and what is shown and
//! offered by them.

use std::collections::BTreeMap;

use pylon_call_api::Presence;
use pylon_chat_api::{
    AdminAnswer, AdminAsk, ChannelAdmin, ChatCommand, ChatEvent, EVERYONE, MessageKind, Overwrite,
    OverwriteKind, Permissions as P, Role, Tags,
};
use pylon_client_state::access::{
    Gag, OVERWRITABLE, PersonRights, allows, permissions_in, permissions_of, rank_of,
};
use pylon_client_state::chat::layout::Content;
use pylon_client_state::{Changed, ChatAction, Outcome, PollAccess, PollAction, TabAction};

use crate::polls::{poll, poll_limits, poll_message};
use crate::support::*;

pub const NONE: P = P(0);
/// What the server gives everybody, as far as this client knows the rights.
/// `everyone_default_permissions` in `crates/permission/src/permissions.rs`.
pub const EVERYBODYS: P = P(P::VIEW_CHANNEL.0
    | P::SEND_MESSAGES.0
    | P::EMBED_LINKS.0
    | P::CONNECT.0
    | P::SPEAK.0
    | P::STREAM.0
    | P::CREATE_ACTIVITY.0
    | P::CREATE_POLLS.0);
/// `moderator_default_permissions` there.
pub const MODERATORS: P =
    P(P::MANAGE_MESSAGES.0 | P::MANAGE_CHANNELS.0 | P::MOVE_MEMBERS.0 | P::MUTE_MEMBERS.0);

pub const ALL: u64 = 1;
pub const MOD: u64 = 2;
pub const ADMIN: u64 = 3;
pub const OWNER: u64 = 4;

pub fn role(n: u64, permissions: P, position: i64) -> Role {
    Role {
        id: id(n),
        name: format!("role-{n}"),
        position,
        permissions,
    }
}

/// The roles a server starts with: `builtin_roles` in `crates/permission/src/role.rs`.
pub fn builtin() -> Vec<Role> {
    let named = |n, name: &str, permissions, position| Role {
        name: name.into(),
        ..role(n, permissions, position)
    };
    vec![
        named(ALL, "@everyone", EVERYBODYS, 0),
        named(MOD, "Moderator", MODERATORS, 50),
        named(ADMIN, "Administrator", P::ADMINISTRATOR, 100),
        named(OWNER, "Owner", P::ADMINISTRATOR, 150),
    ]
}

pub fn for_role(role: u64, allow: P, deny: P) -> Overwrite {
    Overwrite {
        kind: OverwriteKind::Role,
        id: id(role),
        allow,
        deny,
    }
}

pub fn for_user(client: u64, allow: P, deny: P) -> Overwrite {
    Overwrite {
        kind: OverwriteKind::User,
        ..for_role(client, allow, deny)
    }
}

pub fn tags(roles: &[u64]) -> Tags {
    Tags {
        roles: roles.iter().copied().map(id).collect(),
        groups: Vec::new(),
    }
}

/// Answers the last request among `out` that `like` picks.
pub fn answer(
    desk: &mut Desk,
    out: &Outcome,
    like: impl Fn(&AdminAsk) -> bool,
    answer: AdminAnswer,
) -> Outcome {
    let req_id = asks(out)
        .into_iter()
        .rev()
        .find_map(|(req_id, ask)| like(&ask).then_some(req_id));
    desk.chat(ChatEvent::AdminDone {
        req_id: req_id.expect("it was asked for"),
        result: Ok(answer),
    })
}

pub fn asks(out: &Outcome) -> Vec<(u64, AdminAsk)> {
    let commands = out.chat.iter();
    commands
        .filter_map(|(_, command)| match command {
            ChatCommand::Admin { req_id, ask } => Some((*req_id, ask.clone())),
            _ => None,
        })
        .collect()
}

pub fn asked_for(out: &Outcome) -> Vec<AdminAsk> {
    asks(out).into_iter().map(|(_, ask)| ask).collect()
}

/// Begins a session in which the server says who has which roles, what channels have set, and at
/// last what the roles are.
pub fn roster(
    desk: &mut Desk,
    roles: Vec<Role>,
    people: &[(u64, &[u64])],
    channels: Vec<(u64, Vec<Overwrite>)>,
) -> Outcome {
    let mut out = desk.open_session();
    desk.chat(ChatEvent::RosterReady {
        tags: people
            .iter()
            .map(|(who, roles)| (id(*who), tags(roles)))
            .collect(),
        channels: channels
            .into_iter()
            .map(|(channel, overwrites)| {
                let admin = ChannelAdmin {
                    overwrites,
                    ..ChannelAdmin::default()
                };
                (id(channel), admin)
            })
            .collect::<BTreeMap<_, _>>(),
    });
    let is_roles = |ask: &AdminAsk| *ask == AdminAsk::Roles;
    let answered = answer(desk, &out, is_roles, AdminAnswer::Roles(roles));
    out.then(answered);
    out
}

/// Connected, with the server's own roles and ourselves holding some of them.
pub fn holding(ours: &[u64]) -> Desk {
    let mut desk = Desk::connected();
    roster(&mut desk, builtin(), &[(ME, ours)], vec![]);
    desk
}

// ── The server's cases: src/authz.rs ───────────────────────────────────────

fn held(roles: &[u64]) -> Vec<pylon_chat_api::RoleId> {
    roles.iter().copied().map(id).collect()
}

/// Our rights where these are everybody's and a role's rights and the channel's overwrites, with
/// ourselves being client 7 and holding role 2.
fn resolved(everyone: P, second: P, overwrites: &[Overwrite]) -> P {
    let roles = [role(1, everyone, 0), role(2, second, 5)];
    let mine = held(&[2]);
    permissions_in(permissions_of(&roles, &mine), overwrites, &mine, &id(7))
}

#[test]
fn everybodys_role_counts_for_somebody_who_was_given_none() {
    let roles = [role(1, EVERYBODYS, 0)];
    assert!(allows(permissions_of(&roles, &[]), P::VIEW_CHANNEL));
    assert_eq!(rank_of(&roles, &[]), 0);
}

#[test]
fn the_rights_of_all_roles_add_up_and_the_highest_position_is_the_rank() {
    let roles = [
        role(1, NONE, 0),
        role(2, P::KICK_MEMBERS, 5),
        role(3, P::BAN_MEMBERS, 9),
    ];
    let mine = held(&[2, 3]);
    let rights = permissions_of(&roles, &mine);
    assert!(allows(rights, P::KICK_MEMBERS) && allows(rights, P::BAN_MEMBERS));
    assert!(!allows(rights, P::MANAGE_ROLES));
    assert_eq!(rank_of(&roles, &mine), 9);
}

#[test]
fn an_administrator_may_do_everything() {
    let roles = [role(1, NONE, 0), role(2, P::ADMINISTRATOR, 3)];
    let rights = permissions_of(&roles, &held(&[2]));
    for what in [
        P::VIEW_CHANNEL,
        P::BAN_MEMBERS,
        P::MANAGE_ROLES,
        P::CREATE_POLLS,
    ] {
        assert!(allows(rights, what), "{what:?}");
    }
}

#[test]
fn a_right_nobody_gave_is_missing() {
    let roles = [role(1, NONE, 0)];
    assert!(!allows(permissions_of(&roles, &[]), P::BAN_MEMBERS));
}

#[test]
fn a_channel_takes_a_right_from_everybody_and_leaves_the_others() {
    let rights = resolved(EVERYBODYS, NONE, &[for_role(1, NONE, P::SPEAK)]);
    assert!(!allows(rights, P::SPEAK));
    assert!(allows(rights, P::VIEW_CHANNEL));
}

#[test]
fn what_a_channel_gives_a_role_outweighs_what_it_takes_from_everybody() {
    // In either order: which overwrite comes first says nothing.
    let deny = for_role(1, NONE, P::SPEAK);
    let allow = for_role(2, P::SPEAK, NONE);
    for overwrites in [[deny.clone(), allow.clone()], [allow, deny]] {
        assert!(allows(resolved(EVERYBODYS, NONE, &overwrites), P::SPEAK));
    }
}

#[test]
fn what_a_channel_says_of_somebody_themselves_has_the_last_word() {
    let overwrites = [for_role(2, P::SPEAK, NONE), for_user(7, NONE, P::SPEAK)];
    assert!(!allows(resolved(EVERYBODYS, NONE, &overwrites), P::SPEAK));
    let overwrites = [for_role(2, NONE, P::SPEAK), for_user(7, P::SPEAK, NONE)];
    assert!(allows(resolved(EVERYBODYS, NONE, &overwrites), P::SPEAK));
}

#[test]
fn a_channel_takes_nothing_from_an_administrator() {
    let overwrites = [for_role(1, NONE, P::VIEW_CHANNEL | P::SPEAK)];
    let rights = resolved(NONE, P::ADMINISTRATOR, &overwrites);
    assert!(allows(rights, P::SPEAK) && allows(rights, P::VIEW_CHANNEL));
}

// ── The server's cases: crates/permission ──────────────────────────────────

#[test]
fn an_overwrite_can_hold_the_rights_of_a_channel_and_no_others() {
    for what in [
        P::SPEAK,
        P::CREATE_ACTIVITY,
        P::CREATE_POLLS,
        P::MANAGE_MESSAGES,
    ] {
        assert!(OVERWRITABLE.contains(what), "{what:?}");
    }
    for what in [
        P::BAN_MEMBERS,
        P::MANAGE_CHANNELS,
        P::MANAGE_ROLES,
        P::ADMINISTRATOR,
    ] {
        assert!(!OVERWRITABLE.contains(what), "{what:?}");
    }
}

// ── The cases of permissions.check.mjs ─────────────────────────────────────

/// Whether we see General, ourselves being `ME` and holding `ours`.
fn sees_general(ours: &[u64], overwrites: Vec<Overwrite>) -> bool {
    let roles = vec![role(1, EVERYBODYS, 0), role(42, NONE, 1), role(43, NONE, 2)];
    let mut desk = Desk::connected();
    roster(&mut desk, roles, &[(ME, ours)], vec![(GENERAL, overwrites)]);
    desk.model.sees(&id(GENERAL))
}

#[test]
fn a_channel_is_seen_unless_an_overwrite_that_counts_hides_it() {
    let view = P::VIEW_CHANNEL;
    let hidden = || for_role(1, NONE, view);
    assert!(sees_general(&[42], vec![]));
    assert!(sees_general(&[], vec![for_role(1, NONE, P::CONNECT)]));

    // For one role only.
    assert!(sees_general(
        &[42],
        vec![hidden(), for_role(42, view, NONE)]
    ));
    assert!(!sees_general(&[], vec![hidden(), for_role(42, view, NONE)]));

    let of_two = vec![for_role(43, NONE, view), for_role(42, view, NONE)];
    assert!(sees_general(&[42, 43], of_two));

    assert!(sees_general(&[], vec![hidden(), for_user(ME, view, NONE)]));
    let but_not_us = vec![for_role(42, view, NONE), for_user(ME, NONE, view)];
    assert!(!sees_general(&[42], but_not_us));
    assert!(!sees_general(
        &[],
        vec![hidden(), for_user(999, view, NONE)]
    ));
    // A person whose number is a role's is not that role.
    assert!(sees_general(&[42], vec![for_user(42, NONE, view)]));
}

// ── The server's cases: src/server/channels.rs, authorize_overwrite_edit ───

/// Whether we, holding role 2 with these rights at this position, may set `right` of General for a
/// target.
fn may_overwrite(
    everyone: P,
    second: P,
    position: i64,
    target: (OverwriteKind, u64),
    right: P,
) -> bool {
    let roles = vec![
        role(1, everyone, 0),
        role(2, second, position),
        role(3, NONE, 5),
    ];
    let mut desk = Desk::connected();
    roster(&mut desk, roles, &[(ME, &[2])], vec![]);
    let (kind, target) = target;
    desk.model
        .can_edit_overwrite(&id(GENERAL), kind, &id(target))
        && desk.model.can_overwrite(&id(GENERAL), right)
}

const MIAS: (OverwriteKind, u64) = (OverwriteKind::User, MIA);
const THIRD: (OverwriteKind, u64) = (OverwriteKind::Role, 3);

#[test]
fn an_overwrite_needs_the_right_to_manage_roles() {
    assert!(!may_overwrite(EVERYBODYS, NONE, 5, MIAS, P::SPEAK));
    assert!(!may_overwrite(
        EVERYBODYS,
        P::MANAGE_CHANNELS,
        5,
        MIAS,
        P::SPEAK
    ));
    assert!(may_overwrite(
        EVERYBODYS,
        P::MANAGE_ROLES | P::SPEAK,
        5,
        MIAS,
        P::SPEAK
    ));
}

#[test]
fn nobody_gives_or_takes_a_right_they_lack() {
    assert!(!may_overwrite(
        NONE | P::VIEW_CHANNEL,
        P::MANAGE_ROLES,
        5,
        MIAS,
        P::SPEAK
    ));
}

#[test]
fn the_overwrite_of_a_role_needs_a_higher_rank_than_the_role() {
    assert!(!may_overwrite(EVERYBODYS, P::MANAGE_ROLES, 5, THIRD, NONE));
    assert!(may_overwrite(EVERYBODYS, P::MANAGE_ROLES, 10, THIRD, NONE));
}

#[test]
fn an_administrator_sets_any_right_of_any_role() {
    assert!(may_overwrite(NONE, P::ADMINISTRATOR, 3, THIRD, P::SPEAK));
}

#[test]
fn a_direct_chat_has_no_overwrites_to_set_and_a_target_must_exist() {
    let mut desk = holding(&[OWNER]);
    let model = &desk.model;
    assert!(!model.can_edit_overwrite(&id(MIA_DM), OverwriteKind::User, &id(MIA)));
    assert!(!model.can_edit_overwrite(&id(GENERAL), OverwriteKind::User, &id(999)));
    assert!(!model.can_edit_overwrite(&id(GENERAL), OverwriteKind::Role, &id(888)));
    assert!(model.can_edit_overwrite(&id(GENERAL), OverwriteKind::User, &id(MIA)));
    desk.change_directory(|d| d.channels.retain(|c| c.id != id(GENERAL)));
    let general = id(GENERAL);
    assert!(
        !desk
            .model
            .can_edit_overwrite(&general, OverwriteKind::User, &id(MIA))
    );
}

#[test]
fn a_channel_we_do_not_see_is_not_ours_to_change() {
    let roles = || {
        let manages = P::MANAGE_ROLES | P::SPEAK | P::MANAGE_CHANNELS;
        vec![
            role(1, EVERYBODYS, 0),
            role(2, manages, 5),
            role(3, P::ADMINISTRATOR, 6),
        ]
    };
    for (ours, may) in [(2, false), (3, true)] {
        let mut desk = Desk::connected();
        let hidden = vec![(GENERAL, vec![for_role(1, NONE, P::VIEW_CHANNEL)])];
        roster(&mut desk, roles(), &[(ME, &[ours])], hidden);
        let general = id(GENERAL);
        let model = &desk.model;
        assert_eq!(
            model.can_edit_overwrite(&general, OverwriteKind::User, &id(MIA)),
            may
        );
        assert_eq!(model.can_edit_channel(&general), may);
        assert!(model.can_edit_channel(&id(GAMES)));
    }
}

// ── Who may be given which role: clientProfile.test.mjs ────────────────────

/// What we may give, holding `ours`, to somebody holding `theirs`: Mia, or with `None` ourselves.
fn to_give(ours: &[u64], theirs: Option<&[u64]>, manages: bool) -> Vec<u64> {
    let mut roles = builtin();
    roles.push(role(900, NONE, 10));
    if !manages {
        // The same ranks, with nobody an administrator.
        for role in &mut roles {
            role.permissions = NONE;
        }
    } else {
        roles[1].permissions = P::MANAGE_ROLES;
    }
    let mut desk = Desk::connected();
    roster(
        &mut desk,
        roles,
        &[(ME, ours), (MIA, theirs.unwrap_or(&[]))],
        vec![],
    );
    let who = if theirs.is_some() { MIA } else { ME };
    let given = desk.model.roles_to_give(&id(who));
    given.iter().filter_map(|role| role.as_u64()).collect()
}

#[test]
fn roles_under_our_own_rank_go_to_whom_we_outrank_and_to_ourselves() {
    assert!(to_give(&[ADMIN], Some(&[]), false).is_empty());
    assert_eq!(to_give(&[ADMIN], Some(&[MOD]), true), [MOD, 900]);
    assert_eq!(
        to_give(&[OWNER, ADMIN], Some(&[ADMIN]), true),
        [MOD, ADMIN, 900]
    );
    assert!(!to_give(&[OWNER], Some(&[]), true).contains(&OWNER));
    assert!(to_give(&[ADMIN], Some(&[ADMIN]), true).is_empty());
    assert!(to_give(&[MOD], Some(&[OWNER]), true).is_empty());
    assert_eq!(to_give(&[ADMIN, MOD], None, true), [MOD, 900]);
}

// ── What the menu of a person offers ───────────────────────────────────────

fn everything() -> PersonRights {
    PersonRights {
        banned: false,
        roles: true,
        groups: true,
        kick_from_channel: true,
        kick: true,
        gag: Some(Gag::Gag),
        ban: true,
        unban: false,
        reset_code: true,
    }
}

/// Mia in General's call, and we hold a role of rank 60 with these rights.
fn over_mia(rights: P, hers: &[u64]) -> PersonRights {
    let mut roles = builtin();
    roles.push(role(60, rights, 60));
    let mut desk = Desk::connected();
    desk.change_directory(|d| {
        d.voice.insert(id(MIA), voice_info(id(GENERAL)));
    });
    roster(&mut desk, roles, &[(ME, &[60]), (MIA, hers)], vec![]);
    desk.model.person_rights(&id(MIA))
}

#[test]
fn each_entry_of_a_persons_menu_goes_by_its_right() {
    let nothing = PersonRights::default;
    assert_eq!(over_mia(NONE, &[]), nothing());
    let cases: [(P, PersonRights); 6] = [
        (
            P::KICK_MEMBERS,
            PersonRights {
                kick: true,
                ..nothing()
            },
        ),
        (
            P::BAN_MEMBERS,
            PersonRights {
                ban: true,
                ..nothing()
            },
        ),
        (
            P::MUTE_MEMBERS,
            PersonRights {
                gag: Some(Gag::Gag),
                ..nothing()
            },
        ),
        (
            P::MOVE_MEMBERS,
            PersonRights {
                kick_from_channel: true,
                ..nothing()
            },
        ),
        (
            P::MANAGE_ROLES,
            PersonRights {
                roles: true,
                groups: true,
                ..nothing()
            },
        ),
        (P::ADMINISTRATOR, everything()),
    ];
    for (right, offered) in cases {
        assert_eq!(over_mia(right, &[]), offered, "{right:?}");
        assert_eq!(over_mia(right, &[]).any(), offered.any());
    }
    // Nobody of the same rank or above is acted upon; groups say nothing of rank.
    let groups = PersonRights {
        groups: true,
        ..nothing()
    };
    assert_eq!(over_mia(P::ADMINISTRATOR, &[ADMIN]), groups);
    assert_eq!(over_mia(P::ADMINISTRATOR, &[MOD]), everything());
}

#[test]
fn on_ourselves_only_the_groups_are_offered() {
    let desk = holding(&[OWNER]);
    let groups = PersonRights {
        groups: true,
        ..PersonRights::default()
    };
    assert_eq!(desk.model.person_rights(&id(ME)), groups);
    assert!(!desk.model.can_drag_person(&id(ME)));
}

#[test]
fn whoever_is_away_cannot_be_kicked_and_whoever_is_gagged_is_ungagged() {
    let mut desk = holding(&[OWNER]);
    desk.change_directory(|d| {
        d.voice.clear();
        d.clients.get_mut(&id(MIA)).unwrap().presence = Presence::Offline;
    });
    let away = desk.model.person_rights(&id(MIA));
    assert!(!away.kick && !away.kick_from_channel && away.ban);
    desk.change_directory(|d| {
        let mut voice = voice_info(id(GENERAL));
        voice.gagged = true;
        d.voice.insert(id(MIA), voice);
    });
    let invisible = desk.model.person_rights(&id(MIA));
    assert!(invisible.kick, "somebody in a call is there");
    assert_eq!(invisible.gag, Some(Gag::Ungag));
}

#[test]
fn a_person_is_moved_between_server_channels_only() {
    let mut desk = holding(&[OWNER]);
    let mia = id(MIA);
    desk.change_directory(|d| d.voice.clear());
    assert!(!desk.model.can_move_to(&mia, &id(GAMES)), "not in voice");
    desk.change_directory(|d| {
        d.voice.insert(id(MIA), voice_info(id(GENERAL)));
    });
    assert!(desk.model.can_move_to(&mia, &id(GAMES)));
    assert!(!desk.model.can_move_to(&mia, &id(GENERAL)), "there already");
    assert!(!desk.model.can_move_to(&mia, &id(MIA_DM)));
    desk.change_directory(|d| {
        d.voice.insert(id(MIA), voice_info(id(MIA_DM)));
    });
    assert!(
        !desk.model.can_drag_person(&mia),
        "nobody moderates a direct call"
    );
    assert!(!desk.model.person_rights(&mia).kick_from_channel);
}

#[test]
fn until_the_roles_are_here_nothing_is_offered_and_everything_is_shown() {
    let mut desk = Desk::connected();
    desk.chat(ChatEvent::ServerLimits(poll_limits()));
    desk.chat(ChatEvent::RosterReady {
        tags: [(id(ME), tags(&[OWNER]))].into(),
        channels: [(
            id(GENERAL),
            ChannelAdmin {
                overwrites: vec![for_role(1, NONE, EVERYBODYS)],
                ..ChannelAdmin::default()
            },
        )]
        .into(),
    });
    let model = &desk.model;
    assert!(!model.knows_rights());
    assert!(model.sees(&id(GENERAL)) && model.can_write_in(&id(GENERAL)));
    assert_eq!(model.poll_access(&id(GENERAL)), PollAccess::Allowed);
    assert_eq!(model.person_rights(&id(MIA)), PersonRights::default());
    assert!(!model.can_manage_channels() && !model.can_manage_server() && !model.can_see_bans());
    assert!(!model.moderates(&id(GENERAL)));
}

// ── Messages, files and polls: src/server.rs, can_moderate_messages ────────

/// General in front with a message of Mia's and one the server wrote for her, and the same in her
/// DM.
fn with_messages(ours: &[u64], overwrites: Vec<Overwrite>) -> Desk {
    let mut desk = Desk::connected();
    roster(
        &mut desk,
        builtin(),
        &[(ME, ours)],
        vec![(GENERAL, overwrites)],
    );
    desk.chat(ChatEvent::ServerLimits(poll_limits()));
    desk.open_with(
        GENERAL,
        vec![
            message(GENERAL, 10, MIA),
            of_kind(MessageKind::CallStarted, GENERAL, 11, MIA),
            poll_message(GENERAL, 12, MIA, poll(1)),
        ],
    );
    desk
}

fn may_delete(desk: &mut Desk, channel: u64, n: u64) -> bool {
    desk.model.ui.confirm = None;
    desk.say(ChatAction::AskDelete {
        channel: id(channel),
        message: id(n),
    });
    desk.model.ui.confirm.is_some()
}

#[test]
fn a_moderator_deletes_messages_and_files_and_closes_polls_of_others() {
    for (ours, may) in [(&[][..], false), (&[MOD][..], true), (&[ADMIN][..], true)] {
        let mut desk = with_messages(ours, vec![]);
        assert_eq!(may_delete(&mut desk, GENERAL, 10), may);
        assert!(
            !may_delete(&mut desk, GENERAL, 11),
            "what the server did stays"
        );
        assert_eq!(desk.model.can_change_file(&id(GENERAL), &id(MIA)), may);
        assert!(desk.model.can_change_file(&id(GENERAL), &id(ME)));
        assert_eq!(desk.model.can_manage_poll(&id(GENERAL), &id(12)), may);
        desk.model.ui.confirm = None;
        desk.act(pylon_client_state::Action::Poll(PollAction::AskClose {
            channel: id(GENERAL),
            message: id(12),
        }));
        assert_eq!(desk.model.ui.confirm.is_some(), may);
    }
}

#[test]
fn a_channel_makes_and_unmakes_its_moderators() {
    let gives = vec![for_user(ME, P::MANAGE_MESSAGES, NONE)];
    let mut desk = with_messages(&[], gives);
    assert!(may_delete(&mut desk, GENERAL, 10));
    assert!(!desk.model.moderates(&id(GAMES)), "only there");
    let takes = vec![for_role(MOD, NONE, P::MANAGE_MESSAGES)];
    let mut desk = with_messages(&[MOD], takes);
    assert!(!may_delete(&mut desk, GENERAL, 10));
}

#[test]
fn nobody_moderates_a_direct_chat() {
    let mut desk = holding(&[OWNER]);
    desk.open_with(
        MIA_DM,
        vec![message(MIA_DM, 10, MIA), message(MIA_DM, 11, ME)],
    );
    assert!(!may_delete(&mut desk, MIA_DM, 10));
    assert!(may_delete(&mut desk, MIA_DM, 11));
    assert!(!desk.model.can_change_file(&id(MIA_DM), &id(MIA)));
}

/// `authorize_poll` in the server's `src/server/messages.rs`, and its tests in
/// `src/services/tests/polls.rs`.
#[test]
fn a_poll_needs_its_right_except_in_a_direct_chat() {
    let access = |desk: &Desk, channel| desk.model.poll_access(&id(channel));
    let desk = with_messages(&[], vec![for_role(1, NONE, P::CREATE_POLLS)]);
    assert_eq!(access(&desk, GENERAL), PollAccess::Forbidden);
    assert_eq!(
        desk.model.poll_blocked(&id(GENERAL)),
        Some("You can't make polls here")
    );
    assert_eq!(access(&desk, GAMES), PollAccess::Allowed);

    let mut roles = builtin();
    roles[0].permissions = P(EVERYBODYS.0 & !P::CREATE_POLLS.0);
    let mut desk = Desk::connected();
    roster(&mut desk, roles, &[], vec![]);
    desk.chat(ChatEvent::ServerLimits(poll_limits()));
    assert_eq!(access(&desk, GAMES), PollAccess::Forbidden);
    assert_eq!(access(&desk, MIA_DM), PollAccess::Allowed);
}

#[test]
fn losing_the_right_of_a_moderator_has_the_feed_drawn_anew() {
    let mut desk = with_messages(&[MOD], vec![]);
    let of_mia = ChatEvent::TagsChanged {
        client: id(MIA),
        tags: tags(&[MOD]),
    };
    assert!(!desk.chat(of_mia).changed.contains(Changed::CHAT_FEED));
    let out = desk.chat(ChatEvent::TagsChanged {
        client: id(ME),
        tags: tags(&[]),
    });
    assert!(
        out.changed
            .contains(Changed::CHAT_FEED | Changed::FILES | Changed::ROSTER)
    );
}

// ── A channel that is hidden ───────────────────────────────────────────────

pub fn hide(desk: &mut Desk, channel: u64) -> Outcome {
    set(desk, channel, vec![for_role(1, NONE, P::VIEW_CHANNEL)])
}

pub fn set(desk: &mut Desk, channel: u64, overwrites: Vec<Overwrite>) -> Outcome {
    desk.chat(ChatEvent::ChannelAdminChanged {
        channel: id(channel),
        admin: ChannelAdmin {
            overwrites,
            ..ChannelAdmin::default()
        },
    })
}

fn rows(desk: &Desk) -> Vec<u64> {
    let rows = desk.model.channel_rows(desk.now);
    rows.iter().filter_map(|row| row.id.as_u64()).collect()
}

#[test]
fn a_hidden_channel_leaves_the_sidebar_and_its_tabs_close() {
    let mut desk = holding(&[]);
    desk.open(GENERAL);
    let general = desk.tab_of(&chat_of(GENERAL));
    desk.tab(TabAction::Pin(general));
    desk.tab(TabAction::OpenFiles(id(GENERAL)));
    let files = desk.tab_of(&Content::Files(id(GENERAL)));
    desk.tab(TabAction::Pin(files));
    desk.open(GAMES);
    assert_eq!(rows(&desk), [GENERAL, GAMES]);

    let out = hide(&mut desk, GENERAL);
    assert_eq!(rows(&desk), [GAMES]);
    assert_eq!(desk.contents(), [chat_of(GAMES)]);
    assert!(out.changed.contains(Changed::SIDEBAR | Changed::TABS));
    assert!(!desk.model.can_write_in(&id(GENERAL)));
    desk.tab(TabAction::Reopen);
    assert_eq!(desk.contents(), [chat_of(GAMES)], "it does not come back");

    set(&mut desk, GENERAL, vec![]);
    assert_eq!(rows(&desk), [GENERAL, GAMES]);
    assert!(desk.model.can_write_in(&id(GENERAL)));
}

#[test]
fn the_unread_mark_of_a_hidden_channel_goes_and_comes_back_with_it() {
    let mut desk = holding(&[]);
    desk.arrives(message(GENERAL, 10, MIA));
    assert!(desk.model.is_unread(&id(GENERAL)));
    hide(&mut desk, GENERAL);
    assert!(!desk.model.is_unread(&id(GENERAL)));
    desk.change_directory(|_| {});
    assert!(
        !desk.model.is_unread(&id(GENERAL)),
        "a new directory shows it no more"
    );
    set(&mut desk, GENERAL, vec![]);
    assert!(desk.model.is_unread(&id(GENERAL)));
}

#[test]
fn nothing_is_told_of_a_message_in_a_hidden_channel() {
    let mut desk = holding(&[]);
    desk.window(false, false, false);
    let told = desk.arrives(mentioning_us(GAMES, 9, MIA));
    assert_eq!(popups(&told).len(), 1);
    assert_eq!(desk.model.chat.bell.entries().len(), 1);

    hide(&mut desk, GENERAL);
    let mut out = desk.arrives(mentioning_us(GENERAL, 10, MIA));
    out.then(desk.wait(10_000));
    assert!(popups(&out).is_empty() && cues(&out).is_empty());
    assert_eq!(desk.model.chat.bell.entries().len(), 1);
}

#[test]
fn the_notification_of_a_channel_goes_when_the_channel_is_hidden() {
    let mut desk = holding(&[]);
    desk.window(false, false, false);
    let raised = desk.arrives(mentioning_us(GENERAL, 9, MIA));
    let out = hide(&mut desk, GENERAL);
    let closed = closed_popups(&out);
    assert!(popup_keys(&raised).iter().all(|key| closed.contains(key)));
    assert_eq!(popup_keys(&raised).len(), 1);
}

#[test]
fn losing_a_role_hides_the_channel_it_opened() {
    let only_mods = vec![
        for_role(1, NONE, P::VIEW_CHANNEL),
        for_role(MOD, P::VIEW_CHANNEL, NONE),
    ];
    let mut desk = Desk::connected();
    roster(
        &mut desk,
        builtin(),
        &[(ME, &[MOD])],
        vec![(GAMES, only_mods)],
    );
    desk.open(GAMES);
    assert_eq!(rows(&desk), [GENERAL, GAMES]);
    desk.chat(ChatEvent::TagsChanged {
        client: id(ME),
        tags: tags(&[]),
    });
    assert_eq!(rows(&desk), [GENERAL]);
    assert_eq!(desk.contents(), [Content::ServerTraffic], "the home tab");
}

#[test]
fn a_profile_does_not_name_a_hidden_channel() {
    let mut desk = holding(&[]);
    desk.change_directory(|d| {
        d.voice.insert(id(MIA), voice_info(id(GENERAL)));
    });
    let voice = |desk: &Desk| desk.model.profile_view(&id(MIA), desk.now).unwrap().voice;
    assert!(voice(&desk).is_some());
    hide(&mut desk, GENERAL);
    assert!(voice(&desk).is_none());
}

#[test]
fn the_role_everybody_has_is_the_servers_first() {
    assert_eq!(id(ALL).as_str(), EVERYONE);
    assert_eq!(id(OWNER).as_str(), pylon_chat_api::OWNER);
}
