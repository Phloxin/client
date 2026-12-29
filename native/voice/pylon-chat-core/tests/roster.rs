//! Roles, groups and channel settings as the event socket tells them, in the shapes the server's
//! own types serialize to (`src/events/types.rs` and `src/api/response.rs` of the server).

mod common;

use std::collections::BTreeMap;

use common::{Chat, dispatch, id, ready, serve};
use pylon_call_core::BusEvent;
use pylon_chat_api::{ChannelAdmin, ChatEvent, Group, Overwrite, OverwriteKind, Permissions, Tags};
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedSender;

/// `VanityItem` of `crates/vanity/src/item.rs`.
fn vanity(item: &str, kind: &str, name: &str, avatar: &str) -> Value {
    json!({ "id": item, "type": kind, "name": name, "avatar": avatar })
}

/// `ClientApiObject`.
fn client(client: &str, roles: Value, vanity: Value) -> Value {
    json!({
        "id": client, "name": format!("n{client}"), "avatar": "", "about": null,
        "role_ids": roles, "vanity": vanity
    })
}

/// `PermissionOverwriteApiObject`.
fn overwrite(kind: &str, target: &str, allow: &str, deny: &str) -> Value {
    json!({ "type": kind, "id": target, "allow": allow, "deny": deny })
}

/// `ChannelApiObject`.
fn channel(channel: &str, description: Value, user_limit: Value, overwrites: Value) -> Value {
    json!({
        "id": channel, "name": "general", "description": description, "channel_icon": "",
        "type": "voice", "user_limit": user_limit, "position": 0, "last_message_id": null,
        "participant_ids": null, "overwrites": overwrites, "parent_id": null, "owner_id": null,
        "root_message_id": null, "archived": false
    })
}

fn snapshot(clients: Value, channels: Value) -> Value {
    json!({
        "clients": clients, "channels": channels, "voice_states": [], "read_states": [],
        "presences": [], "streams": [], "rings": [], "rooms": []
    })
}

fn full_snapshot() -> Value {
    snapshot(
        json!([
            client(
                "7",
                json!(["3", "5"]),
                json!([
                    vanity("42", "group", "Core", "/files/vanity/groups/42/a.png"),
                    vanity("43", "halo", "Of a later server", ""),
                    vanity("44", "group", "Plain", ""),
                ])
            ),
            client("8", json!([]), json!([])),
        ]),
        json!([
            channel(
                "20",
                json!("Where we talk"),
                json!(5),
                json!([
                    overwrite("role", "1", "0", "1"),
                    overwrite("user", "8", "1", "4611686018427387904"),
                    overwrite("circle", "9", "1", "0"),
                ])
            ),
            channel("21", Value::Null, Value::Null, json!([])),
        ]),
    )
}

fn group(group: &str, name: &str, icon: Option<&str>) -> Group {
    Group {
        id: id(group),
        name: name.into(),
        icon: icon.map(str::to_owned),
    }
}

fn my_tags() -> Tags {
    Tags {
        roles: vec![id("3"), id("5")],
        groups: vec![
            group("42", "Core", Some("/files/vanity/groups/42/a.png")),
            group("44", "Plain", None),
        ],
    }
}

fn main_channel() -> ChannelAdmin {
    ChannelAdmin {
        description: Some("Where we talk".into()),
        user_limit: 5,
        overwrites: vec![
            Overwrite {
                kind: OverwriteKind::Role,
                id: id("1"),
                allow: Permissions::default(),
                deny: Permissions::VIEW_CHANNEL,
            },
            Overwrite {
                kind: OverwriteKind::User,
                id: id("8"),
                allow: Permissions::VIEW_CHANNEL,
                deny: Permissions::ADMINISTRATOR,
            },
        ],
    }
}

async fn start() -> (Chat, UnboundedSender<BusEvent>) {
    let base = serve(|_| {});
    let mut chat = Chat::start();
    let tap = chat.signed_in(&base).await;
    (chat, tap)
}

async fn roster_after_ready(
    chat: &mut Chat,
    tap: &UnboundedSender<BusEvent>,
    data: Value,
    resync: bool,
) -> (
    BTreeMap<pylon_chat_api::ClientId, Tags>,
    BTreeMap<pylon_chat_api::ChannelId, ChannelAdmin>,
) {
    tap.send(ready(data, resync)).unwrap();
    assert!(matches!(chat.next().await, ChatEvent::ReadyChat { .. }));
    let ChatEvent::RosterReady { tags, channels } = chat.next().await else {
        panic!("no roster");
    };
    (tags, channels)
}

#[tokio::test]
async fn ready_tells_everybodys_roles_and_groups_and_every_channels_settings_after_the_chats_part()
{
    let (mut chat, tap) = start().await;
    let (tags, channels) = roster_after_ready(&mut chat, &tap, full_snapshot(), false).await;
    assert_eq!(
        tags,
        BTreeMap::from([(id("7"), my_tags()), (id("8"), Tags::default())])
    );
    assert_eq!(
        channels,
        BTreeMap::from([
            (id("20"), main_channel()),
            (id("21"), ChannelAdmin::default())
        ])
    );
}

#[tokio::test]
async fn a_resync_replaces_what_was_told_and_a_roster_that_emptied_is_still_told_once() {
    let (mut chat, tap) = start().await;
    roster_after_ready(&mut chat, &tap, full_snapshot(), false).await;
    let (tags, _) = roster_after_ready(&mut chat, &tap, full_snapshot(), true).await;
    assert_eq!(tags[&id("7")], my_tags());

    let empty = || snapshot(json!([client("7", json!([]), json!([]))]), json!([]));
    let (tags, channels) = roster_after_ready(&mut chat, &tap, empty(), true).await;
    assert_eq!(tags, BTreeMap::from([(id("7"), Tags::default())]));
    assert!(channels.is_empty());

    // Nothing in it and nothing to take back: only the chat's part is told.
    tap.send(ready(empty(), true)).unwrap();
    assert!(matches!(chat.next().await, ChatEvent::ReadyChat { .. }));
    chat.nothing_for(std::time::Duration::from_millis(100))
        .await;
}

#[tokio::test]
async fn a_change_of_somebody_tells_all_of_their_roles_and_groups_only_when_they_differ() {
    let (mut chat, tap) = start().await;
    roster_after_ready(&mut chat, &tap, full_snapshot(), false).await;

    // The same again, and then one role fewer.
    tap.send(dispatch(
        "ClientModified",
        client(
            "7",
            json!(["3", "5"]),
            json!([
                vanity("42", "group", "Core", "/files/vanity/groups/42/a.png"),
                vanity("44", "group", "Plain", ""),
            ]),
        ),
    ))
    .unwrap();
    tap.send(dispatch(
        "ClientModified",
        client("7", json!(["3"]), json!([])),
    ))
    .unwrap();
    let ChatEvent::TagsChanged { client: of, tags } = chat.next().await else {
        panic!("no tags");
    };
    assert_eq!(of, id("7"));
    assert_eq!(
        tags,
        Tags {
            roles: vec![id("3")],
            groups: Vec::new()
        }
    );
    tap.send(dispatch(
        "ClientModified",
        client("7", json!([]), json!([])),
    ))
    .unwrap();
    assert!(matches!(
        chat.next().await,
        ChatEvent::TagsChanged { tags, .. } if tags == Tags::default()
    ));

    tap.send(dispatch("NewUser", client("9", json!(["5"]), json!([]))))
        .unwrap();
    assert!(matches!(chat.next().await, ChatEvent::NewUserJoined { .. }));
    assert!(matches!(chat.next().await, ChatEvent::ExtraChanged { .. }));
    assert!(matches!(
        chat.next().await,
        ChatEvent::TagsChanged { client, tags } if client == id("9") && tags.roles == [id("5")]
    ));
}

#[tokio::test]
async fn a_channels_settings_follow_the_channel_and_are_told_only_when_they_differ() {
    let (mut chat, tap) = start().await;
    roster_after_ready(&mut chat, &tap, full_snapshot(), false).await;
    let renamed = || {
        channel(
            "21",
            json!(""),
            json!(0),
            json!([overwrite("role", "1", "1", "0")]),
        )
    };
    tap.send(dispatch("ChannelUpdated", renamed())).unwrap();
    assert!(matches!(
        chat.next().await,
        ChatEvent::ChannelUpdated { .. }
    ));
    let ChatEvent::ChannelAdminChanged { channel: of, admin } = chat.next().await else {
        panic!("no settings");
    };
    assert_eq!(of, id("21"));
    // An emptied description is kept apart from none.
    assert_eq!(admin.description.as_deref(), Some(""));
    assert_eq!(admin.overwrites.len(), 1);

    // The same again tells only that the channel changed.
    tap.send(dispatch("ChannelUpdated", renamed())).unwrap();
    assert!(matches!(
        chat.next().await,
        ChatEvent::ChannelUpdated { .. }
    ));
    tap.send(dispatch(
        "ChannelCreated",
        channel("22", Value::Null, json!(0), json!([])),
    ))
    .unwrap();
    assert!(matches!(
        chat.next().await,
        ChatEvent::ChannelUpdated { created: true, .. }
    ));

    // A channel that is gone leaves nothing behind to be taken back at the next snapshot.
    for gone in ["20", "21"] {
        tap.send(dispatch("ChannelDeleted", json!({ "id": gone })))
            .unwrap();
    }
    tap.send(dispatch(
        "ClientModified",
        client("7", json!([]), json!([])),
    ))
    .unwrap();
    assert!(matches!(chat.next().await, ChatEvent::TagsChanged { .. }));
    tap.send(ready(snapshot(json!([]), json!([])), true))
        .unwrap();
    assert!(matches!(chat.next().await, ChatEvent::ReadyChat { .. }));
    chat.nothing_for(std::time::Duration::from_millis(100))
        .await;
}

#[tokio::test]
async fn groups_that_come_and_go_and_lifted_bans_are_told_and_unknown_kinds_are_not() {
    let (mut chat, tap) = start().await;
    let item = || vanity("42", "group", "Core", "");
    tap.send(dispatch("VanityCreated", vanity("43", "halo", "h", "")))
        .unwrap();
    tap.send(dispatch("VanityCreated", item())).unwrap();
    tap.send(dispatch("VanityDeleted", item())).unwrap();
    // `ClientBanRemoved` of `src/events/types.rs`.
    tap.send(dispatch(
        "ClientBanRemoved",
        json!({ "client": client("8", json!([]), json!([])) }),
    ))
    .unwrap();
    for gone in [false, true] {
        assert!(matches!(
            chat.next().await,
            ChatEvent::GroupChanged { group: told, gone: is } if told == group("42", "Core", None) && is == gone
        ));
    }
    assert!(matches!(chat.next().await, ChatEvent::BanLifted(client) if client == id("8")));
}
