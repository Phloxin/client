//! Roles, groups and channel settings out of the server's JSON. Each list is read entry by entry:
//! one of a kind this client does not know costs only itself.

use pylon_chat_api::{ChannelAdmin, Group, Overwrite, OverwriteKind, Permissions, Snowflake, Tags};
use pylon_voice_signal::events::ChannelChat;
use serde::Deserialize;
use serde_json::Value;

/// The rights the server writes as a decimal string. Anything else is none.
pub(crate) fn permissions(text: &str) -> Permissions {
    Permissions(text.parse().unwrap_or(0))
}

/// The server writes "" where there is no picture.
pub(crate) fn picture(path: Option<String>) -> Option<String> {
    path.filter(|path| !path.is_empty())
}

/// Something carried for show: a group, or a kind nobody knows yet.
#[derive(Deserialize)]
pub(crate) struct WireVanity {
    id: Snowflake,
    #[serde(rename = "type")]
    kind: String,
    name: String,
    #[serde(default)]
    avatar: Option<String>,
}

impl WireVanity {
    pub fn into_group(self) -> Option<Group> {
        (self.kind == "group").then(|| Group {
            id: self.id,
            name: self.name,
            icon: picture(self.avatar),
        })
    }
}

/// A vanity item, when it is a group.
pub(crate) fn group(item: &Value) -> Option<Group> {
    WireVanity::deserialize(item).ok()?.into_group()
}

/// A client's `role_ids` and `vanity`.
pub(crate) fn tags(role_ids: &[Value], vanity: &[Value]) -> Tags {
    Tags {
        roles: role_ids
            .iter()
            .filter_map(|id| Snowflake::deserialize(id).ok())
            .collect(),
        groups: vanity.iter().filter_map(group).collect(),
    }
}

fn overwrite(value: &Value) -> Option<Overwrite> {
    #[derive(Deserialize)]
    struct Wire {
        #[serde(rename = "type")]
        kind: String,
        id: Snowflake,
        allow: String,
        deny: String,
    }
    let value = Wire::deserialize(value).ok()?;
    let kind = match value.kind.as_str() {
        "role" => OverwriteKind::Role,
        "user" => OverwriteKind::User,
        _ => return None,
    };
    Some(Overwrite {
        kind,
        id: value.id,
        allow: permissions(&value.allow),
        deny: permissions(&value.deny),
    })
}

pub(crate) fn channel_admin(channel: &ChannelChat) -> ChannelAdmin {
    ChannelAdmin {
        description: channel.description.clone(),
        user_limit: channel.user_limit.unwrap_or(0),
        overwrites: channel.overwrites.iter().filter_map(overwrite).collect(),
    }
}
