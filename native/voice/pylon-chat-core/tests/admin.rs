//! Each request of the server's administration: what is asked of the server, and what becomes of
//! each answer. The answers are written after what the server's own types serialize to; each names
//! the file of the server it follows.

mod common;

#[path = "common/asked.rs"]
mod asked;

use asked::Server;
use common::id;
use pylon_chat_api::{
    AdminAnswer, AdminAsk, Ban, ChannelEdit, ChatCommand, ChatEvent, Group, Invite, Overwrite,
    OverwriteKind, Permissions, RegistrationMode, RequestError, Role, Secret, ServerFacts,
};
use serde_json::{Value, json};

/// `ClientApiObject` of `src/api/response.rs`.
fn client(client: &str, name: &str, avatar: &str) -> Value {
    json!({
        "id": client, "name": name, "avatar": avatar, "about": null,
        "role_ids": [], "vanity": []
    })
}

/// `ChannelApiObject` of `src/api/response.rs`.
fn channel(channel: &str) -> Value {
    json!({
        "id": channel, "name": "general", "description": null, "channel_icon": "",
        "type": "voice", "user_limit": 0, "position": 1, "last_message_id": null,
        "participant_ids": null, "overwrites": [], "parent_id": null, "owner_id": null,
        "root_message_id": null, "archived": false
    })
}

/// `InviteApiObject` of `src/api/response.rs`.
fn invite(invite: &str, revoked_at: Value) -> Value {
    json!({
        "id": invite, "code": "ABCD1234", "label": null, "created_by": "7",
        "created_at": 100, "expires_at": 200, "max_uses": 5, "uses": 2,
        "revoked_at": revoked_at
    })
}

fn made_invite(invite: &str, revoked: bool) -> Invite {
    Invite {
        id: id(invite),
        code: "ABCD1234".into(),
        label: None,
        created_by: Some(id("7")),
        expires_at_ms: 200,
        max_uses: Some(5),
        uses: 2,
        revoked,
    }
}

/// How a request is to look, what the server says to it, and what that is to be told as.
struct Case {
    ask: AdminAsk,
    method: &'static str,
    path: &'static str,
    body: Value,
    status: u16,
    said: Value,
    told: AdminAnswer,
}

fn case(
    ask: AdminAsk,
    (method, path, body): (&'static str, &'static str, Value),
    (status, said): (u16, Value),
    told: AdminAnswer,
) -> Case {
    Case {
        ask,
        method,
        path,
        body,
        status,
        said,
        told,
    }
}

/// Runs the cases one after the other on one session.
async fn run(cases: Vec<Case>) {
    let (mut chat, mut server, _tap) = Server::signed_in().await;
    for (req_id, case) in (1..).zip(cases) {
        let ask = format!("{:?}", case.ask);
        chat.send(ChatCommand::Admin {
            req_id,
            ask: case.ask,
        });
        let (mut request, body) = server.expect(case.method, case.path).await;
        assert_eq!(body, case.body, "{ask}");
        assert_eq!(
            request.header("authorization"),
            Some("Bearer at-1"),
            "{ask}"
        );
        assert_eq!(request.header("pylon-api-version"), Some("1"), "{ask}");
        if case.status == 204 {
            request.head(204, "").unwrap();
        } else {
            request.answer_json(case.status, case.said);
        }
        let ChatEvent::AdminDone { req_id: of, result } = chat.next().await else {
            panic!("{ask} was not answered");
        };
        assert_eq!(of, req_id, "{ask}");
        let told = format!("{:?}", Ok::<_, RequestError>(case.told));
        assert_eq!(format!("{result:?}"), told, "{ask}");
    }
}

#[tokio::test]
async fn roles_come_with_their_rights_read_out_of_decimal_strings() {
    let role = |role: &str, name: &str, position: i64, permissions: u64| Role {
        id: id(role),
        name: name.into(),
        position,
        permissions: Permissions(permissions),
    };
    // `RoleApiObject` of `src/api/response.rs`; the administrator's is bit 62, which no JSON number
    // carries.
    let said = json!([
        { "id": "1", "name": "@everyone", "position": 0, "permissions": "3694727" },
        { "id": "3", "name": "Administrator", "position": 100, "permissions": "4611686018427387904" },
        { "id": "9", "name": "Odd", "position": -1, "permissions": "lots" }
    ]);
    run(vec![case(
        AdminAsk::Roles,
        ("GET", "/roles", Value::Null),
        (200, said),
        AdminAnswer::Roles(vec![
            role("1", "@everyone", 0, 3_694_727),
            role("3", "Administrator", 100, Permissions::ADMINISTRATOR.0),
            role("9", "Odd", -1, 0),
        ]),
    )])
    .await;
}

#[tokio::test]
async fn groups_are_listed_made_and_given_and_other_kinds_of_vanity_are_passed_over() {
    // `VanityItem` of `crates/vanity/src/item.rs`.
    let item = |item: &str, kind: &str, name: &str, avatar: &str| json!({ "id": item, "type": kind, "name": name, "avatar": avatar });
    let group = |group: &str, name: &str, icon: Option<&str>| Group {
        id: id(group),
        name: name.into(),
        icon: icon.map(str::to_owned),
    };
    let list = json!([
        item("42", "group", "Core Team", "/files/vanity/groups/42/a.png"),
        item("43", "banner", "A kind of later", ""),
        item("44", "group", "Plain", ""),
    ]);
    run(vec![
        case(
            AdminAsk::Groups,
            ("GET", "/vanity", Value::Null),
            (200, list),
            AdminAnswer::Groups(vec![
                group("42", "Core Team", Some("/files/vanity/groups/42/a.png")),
                group("44", "Plain", None),
            ]),
        ),
        case(
            AdminAsk::CreateGroup {
                name: "Plain".into(),
                icon: None,
            },
            (
                "POST",
                "/vanity",
                json!({ "type": "group", "name": "Plain" }),
            ),
            (200, item("44", "group", "Plain", "")),
            AdminAnswer::Group(group("44", "Plain", None)),
        ),
        case(
            AdminAsk::CreateGroup {
                name: "Art".into(),
                icon: Some("data:image/png;base64,AA==".into()),
            },
            (
                "POST",
                "/vanity",
                json!({ "type": "group", "name": "Art", "avatar": "data:image/png;base64,AA==" }),
            ),
            (
                200,
                item("45", "group", "Art", "/files/vanity/groups/45/a.png"),
            ),
            AdminAnswer::Group(group("45", "Art", Some("/files/vanity/groups/45/a.png"))),
        ),
        case(
            AdminAsk::GiveGroup {
                client: id("8"),
                group: id("42"),
                give: true,
            },
            ("PUT", "/clients/8/vanity/42", Value::Null),
            (200, client("8", "bo", "")),
            AdminAnswer::Done,
        ),
        case(
            AdminAsk::GiveGroup {
                client: id("8"),
                group: id("42"),
                give: false,
            },
            ("DELETE", "/clients/8/vanity/42", Value::Null),
            (200, client("8", "bo", "")),
            AdminAnswer::Done,
        ),
    ])
    .await;
}

#[tokio::test]
async fn people_are_given_roles_kicked_banned_moved_and_gagged() {
    // `VoiceStateApiObject` of `src/api/response.rs`.
    let voice = json!({
        "client_id": "8", "channel_id": "21", "self_mute": false, "self_deaf": false,
        "server_mute": true, "server_deaf": false, "connected": true
    });
    run(vec![
        case(
            AdminAsk::GiveRole {
                client: id("8"),
                role: id("3"),
                give: true,
            },
            ("PUT", "/clients/8/roles/3", Value::Null),
            (204, Value::Null),
            AdminAnswer::Done,
        ),
        case(
            AdminAsk::GiveRole {
                client: id("8"),
                role: id("3"),
                give: false,
            },
            ("DELETE", "/clients/8/roles/3", Value::Null),
            (204, Value::Null),
            AdminAnswer::Done,
        ),
        // The server reads a body for every kick, with or without a reason.
        case(
            AdminAsk::Kick {
                client: id("8"),
                reason: None,
            },
            ("POST", "/clients/8/kick", json!({})),
            (204, Value::Null),
            AdminAnswer::Done,
        ),
        case(
            AdminAsk::Kick {
                client: id("8"),
                reason: Some("spam".into()),
            },
            ("POST", "/clients/8/kick", json!({ "reason": "spam" })),
            (204, Value::Null),
            AdminAnswer::Done,
        ),
        case(
            AdminAsk::Ban {
                client: id("8"),
                duration_ms: 0,
                reason: None,
            },
            ("PUT", "/bans/8", json!({ "duration_ms": 0 })),
            (204, Value::Null),
            AdminAnswer::Done,
        ),
        case(
            AdminAsk::Ban {
                client: id("8"),
                duration_ms: 3_600_000,
                reason: Some("spam".into()),
            },
            (
                "PUT",
                "/bans/8",
                json!({ "duration_ms": 3_600_000, "reason": "spam" }),
            ),
            (204, Value::Null),
            AdminAnswer::Done,
        ),
        case(
            AdminAsk::Unban(id("8")),
            ("DELETE", "/bans/8", Value::Null),
            (204, Value::Null),
            AdminAnswer::Done,
        ),
        case(
            AdminAsk::Move {
                client: id("8"),
                channel: Some(id("21")),
            },
            ("PATCH", "/voice-states/8", json!({ "channel_id": "21" })),
            (200, voice.clone()),
            AdminAnswer::Done,
        ),
        // `null` takes somebody out of voice.
        case(
            AdminAsk::Move {
                client: id("8"),
                channel: None,
            },
            ("PATCH", "/voice-states/8", json!({ "channel_id": null })),
            (200, voice.clone()),
            AdminAnswer::Done,
        ),
        case(
            AdminAsk::Gag {
                client: id("8"),
                on: true,
            },
            ("PATCH", "/voice-states/8", json!({ "server_mute": true })),
            (200, voice),
            AdminAnswer::Done,
        ),
    ])
    .await;
}

#[tokio::test]
async fn bans_name_who_is_banned_and_a_reset_code_is_given_once() {
    // `BanApiObject` of `src/api/response.rs`.
    let said = json!([
        { "reason": "spam", "expires_at": 500, "user": client("8", "bo", "/files/avatars/8/a.png") },
        { "reason": null, "expires_at": null, "user": client("9", "cy", "") }
    ]);
    let ban = |of: &str, name: &str, avatar: Option<&str>, reason: Option<&str>, expires| Ban {
        client: id(of),
        name: name.into(),
        avatar: avatar.map(str::to_owned),
        reason: reason.map(str::to_owned),
        expires_at_ms: expires,
    };
    run(vec![case(
        AdminAsk::Bans,
        ("GET", "/bans", Value::Null),
        (200, said),
        AdminAnswer::Bans(vec![
            ban(
                "8",
                "bo",
                Some("/files/avatars/8/a.png"),
                Some("spam"),
                Some(500),
            ),
            ban("9", "cy", None, None, None),
        ]),
    )])
    .await;

    let (mut chat, mut server, _tap) = Server::signed_in().await;
    chat.send(ChatCommand::Admin {
        req_id: 4,
        ask: AdminAsk::ResetCode(id("8")),
    });
    let (mut request, body) = server.expect("POST", "/clients/8/reset-code").await;
    assert_eq!(body, Value::Null);
    // `ResetCodeApiObject` of `src/api/response.rs`.
    request.answer_json(200, json!({ "code": "AB12-CD34-EF56", "expires_at": 900 }));
    let event = chat.next().await;
    // The code sets a password by itself, so nothing that prints the event shows it.
    assert!(!format!("{event:?}").contains("AB12"), "{event:?}");
    let ChatEvent::AdminDone {
        req_id: 4,
        result: Ok(AdminAnswer::ResetCode {
            code,
            expires_at_ms,
        }),
    } = event
    else {
        panic!("{event:?}");
    };
    assert_eq!((code.expose(), expires_at_ms), ("AB12-CD34-EF56", 900));
    let _: Secret = code;
}

#[tokio::test]
async fn a_channel_is_made_changed_one_thing_at_a_time_and_deleted() {
    let edit = |edit| AdminAsk::EditChannel {
        channel: id("20"),
        edit,
    };
    let changed = |ask, body| {
        case(
            ask,
            ("PATCH", "/channels/20", body),
            (200, channel("20")),
            AdminAnswer::Done,
        )
    };
    run(vec![
        // Left out, `after` puts it at the end; `null` would put it first.
        case(
            AdminAsk::CreateChannel {
                name: "New Channel".into(),
                user_limit: 0,
                after: None,
            },
            (
                "POST",
                "/channels",
                json!({ "name": "New Channel", "user_limit": 0 }),
            ),
            (200, channel("23")),
            AdminAnswer::Channel(id("23")),
        ),
        case(
            AdminAsk::CreateChannel {
                name: "Under".into(),
                user_limit: 4,
                after: Some(id("20")),
            },
            (
                "POST",
                "/channels",
                json!({ "name": "Under", "user_limit": 4, "after": "20" }),
            ),
            (200, channel("24")),
            AdminAnswer::Channel(id("24")),
        ),
        changed(
            edit(ChannelEdit::Name("Lobby".into())),
            json!({ "name": "Lobby" }),
        ),
        // An empty description empties it: `null` would leave it as it is.
        changed(
            edit(ChannelEdit::Description(String::new())),
            json!({ "description": "" }),
        ),
        changed(
            edit(ChannelEdit::UserLimit(12)),
            json!({ "user_limit": 12 }),
        ),
        changed(
            edit(ChannelEdit::Icon(Some("data:image/png;base64,AA==".into()))),
            json!({ "channel_icon": "data:image/png;base64,AA==" }),
        ),
        changed(
            edit(ChannelEdit::Icon(None)),
            json!({ "channel_icon": null }),
        ),
        changed(
            edit(ChannelEdit::After(Some(id("21")))),
            json!({ "after": "21" }),
        ),
        // `null` here does move it first.
        changed(edit(ChannelEdit::After(None)), json!({ "after": null })),
        case(
            AdminAsk::DeleteChannel(id("20")),
            ("DELETE", "/channels/20", Value::Null),
            (200, channel("20")),
            AdminAnswer::Done,
        ),
    ])
    .await;
}

#[tokio::test]
async fn an_overwrite_is_set_with_decimal_strings_and_removed_by_its_kind() {
    let set = |kind, target: &str, allow, deny| AdminAsk::SetOverwrite {
        channel: id("20"),
        overwrite: Overwrite {
            kind,
            id: id(target),
            allow,
            deny,
        },
    };
    let done = |ask, method, path, body| {
        case(
            ask,
            (method, path, body),
            (200, channel("20")),
            AdminAnswer::Done,
        )
    };
    run(vec![
        done(
            set(
                OverwriteKind::Role,
                "1",
                Permissions::VIEW_CHANNEL | Permissions::CREATE_POLLS,
                Permissions::ADMINISTRATOR,
            ),
            "PUT",
            "/channels/20/permissions/1",
            json!({ "type": "role", "allow": "2097153", "deny": "4611686018427387904" }),
        ),
        done(
            set(
                OverwriteKind::User,
                "8",
                Permissions::default(),
                Permissions::SPEAK,
            ),
            "PUT",
            "/channels/20/permissions/8",
            json!({ "type": "user", "allow": "0", "deny": "8192" }),
        ),
        done(
            AdminAsk::RemoveOverwrite {
                channel: id("20"),
                kind: OverwriteKind::Role,
                id: id("1"),
            },
            "DELETE",
            "/channels/20/permissions/1?type=role",
            Value::Null,
        ),
        done(
            AdminAsk::RemoveOverwrite {
                channel: id("20"),
                kind: OverwriteKind::User,
                id: id("8"),
            },
            "DELETE",
            "/channels/20/permissions/8?type=user",
            Value::Null,
        ),
    ])
    .await;
}

#[tokio::test]
async fn the_server_says_what_it_is_who_may_register_and_which_invites_there_are() {
    // `ServerApiObject` of `src/api/response.rs`, without what nobody reads here.
    let facts = json!({
        "name": "Home", "version": "0.0.6", "started_at": 1_798_007_237_579u64,
        "limits": {}, "protocols": {}, "registration": "open"
    });
    run(vec![
        case(
            AdminAsk::ServerFacts,
            ("GET", "/server", Value::Null),
            (200, facts),
            AdminAnswer::ServerFacts(ServerFacts {
                name: "Home".into(),
                version: "0.0.6".into(),
                started_at_ms: 1_798_007_237_579,
            }),
        ),
        // `ServerSettingsApiObject` of `src/api/response.rs`.
        case(
            AdminAsk::Settings,
            ("GET", "/server/settings", Value::Null),
            (200, json!({ "registration": "invite" })),
            AdminAnswer::Registration(RegistrationMode::Invite),
        ),
        case(
            AdminAsk::SetRegistration(RegistrationMode::Open),
            (
                "PATCH",
                "/server/settings",
                json!({ "registration": "open" }),
            ),
            (200, json!({ "registration": "open" })),
            AdminAnswer::Registration(RegistrationMode::Open),
        ),
        case(
            AdminAsk::SetRegistration(RegistrationMode::Invite),
            (
                "PATCH",
                "/server/settings",
                json!({ "registration": "invite" }),
            ),
            (200, json!({ "registration": "invite" })),
            AdminAnswer::Registration(RegistrationMode::Invite),
        ),
        case(
            AdminAsk::Invites,
            ("GET", "/invites", Value::Null),
            (
                200,
                json!([invite("51", Value::Null), invite("50", json!(150))]),
            ),
            AdminAnswer::Invites(vec![made_invite("51", false), made_invite("50", true)]),
        ),
        case(
            AdminAsk::CreateInvite {
                label: None,
                expires_in_ms: 600_000,
                max_uses: Some(1),
            },
            (
                "POST",
                "/invites",
                json!({ "expires_in_ms": 600_000, "max_uses": 1 }),
            ),
            (201, invite("52", Value::Null)),
            AdminAnswer::Invite(made_invite("52", false)),
        ),
        case(
            AdminAsk::CreateInvite {
                label: Some("friends".into()),
                expires_in_ms: 1,
                max_uses: None,
            },
            (
                "POST",
                "/invites",
                json!({ "expires_in_ms": 1, "label": "friends" }),
            ),
            (201, invite("53", Value::Null)),
            AdminAnswer::Invite(made_invite("53", false)),
        ),
        case(
            AdminAsk::RevokeInvite(id("52")),
            ("DELETE", "/invites/52", Value::Null),
            (204, Value::Null),
            AdminAnswer::Done,
        ),
    ])
    .await;
}

#[tokio::test]
async fn a_refused_request_is_answered_with_why() {
    let (mut chat, mut server, _tap) = Server::signed_in().await;
    for (req_id, ask, path) in [
        (1, AdminAsk::Bans, "/bans"),
        (
            2,
            AdminAsk::CreateGroup {
                name: "g".into(),
                icon: Some("data:image/png;base64,AA==".into()),
            },
            "/vanity",
        ),
    ] {
        chat.send(ChatCommand::Admin { req_id, ask });
        let mut request = server.next().await;
        assert_eq!(request.path, path);
        // `RequestError` of `src/api/request.rs`.
        request.answer_json(
            403,
            json!({ "code": "missing_permission", "message": "Missing required permission" }),
        );
        let ChatEvent::AdminDone {
            req_id: of,
            result: Err(error),
        } = chat.next().await
        else {
            panic!("not refused");
        };
        assert_eq!(of, req_id);
        assert_eq!(
            error,
            RequestError::Refused {
                status: 403,
                code: "missing_permission".into(),
                message: "Missing required permission".into(),
            }
        );
    }
}
