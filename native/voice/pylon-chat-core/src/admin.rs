//! The server's administration: each `AdminAsk` as its request, and what the answer says.

use pylon_chat_api::{
    AdminAnswer, AdminAsk, Ban, ChannelEdit, ChannelId, ChatEvent, Invite, OverwriteKind,
    RequestError, Role, Secret, ServerFacts, Snowflake,
};
use reqwest::Method;
use serde::{Deserialize, de::DeserializeOwned, de::IgnoredAny};
use serde_json::{Map, Value, json};

use crate::{
    request::{self, not_understood},
    roster::{WireVanity, group, permissions, picture},
    session::Session,
    wire::{self, WireChannelRef, null_as_default},
};

#[derive(Deserialize)]
struct WireRole {
    id: Snowflake,
    name: String,
    #[serde(default)]
    position: i64,
    #[serde(default, deserialize_with = "null_as_default")]
    permissions: String,
}

#[derive(Deserialize)]
struct WireBan {
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    expires_at: Option<u64>,
    user: WireBanned,
}

#[derive(Deserialize)]
struct WireBanned {
    id: Snowflake,
    name: String,
    #[serde(default)]
    avatar: Option<String>,
}

#[derive(Deserialize)]
struct WireInvite {
    id: Snowflake,
    code: String,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    created_by: Option<Snowflake>,
    expires_at: u64,
    #[serde(default)]
    max_uses: Option<u32>,
    #[serde(default)]
    uses: u32,
    #[serde(default)]
    revoked_at: Option<u64>,
}

#[derive(Deserialize)]
struct WireResetCode {
    code: String,
    expires_at: u64,
}

#[derive(Deserialize)]
struct WireFacts {
    name: String,
    #[serde(default, deserialize_with = "null_as_default")]
    version: String,
    #[serde(default)]
    started_at: u64,
}

#[derive(Deserialize)]
struct WireSettings {
    #[serde(default)]
    registration: Option<String>,
}

impl WireInvite {
    fn into_invite(self) -> Invite {
        Invite {
            id: self.id,
            code: self.code,
            label: self.label,
            created_by: self.created_by,
            expires_at_ms: self.expires_at,
            max_uses: self.max_uses,
            uses: self.uses,
            revoked: self.revoked_at.is_some(),
        }
    }
}

fn roles(roles: Vec<WireRole>) -> AdminAnswer {
    let role = |role: WireRole| Role {
        id: role.id,
        name: role.name,
        position: role.position,
        permissions: permissions(&role.permissions),
    };
    AdminAnswer::Roles(roles.into_iter().map(role).collect())
}

fn bans(bans: Vec<WireBan>) -> AdminAnswer {
    let ban = |ban: WireBan| Ban {
        client: ban.user.id,
        name: ban.user.name,
        avatar: picture(ban.user.avatar),
        reason: ban.reason,
        expires_at_ms: ban.expires_at,
    };
    AdminAnswer::Bans(bans.into_iter().map(ban).collect())
}

/// The registration mode a settings answer holds.
fn registration(settings: WireSettings) -> AdminAnswer {
    AdminAnswer::Registration(wire::registration(settings.registration))
}

fn done(_: IgnoredAny) -> AdminAnswer {
    AdminAnswer::Done
}

/// An object of one field.
fn only(field: &str, value: Value) -> Value {
    Value::Object(Map::from_iter([(field.to_owned(), value)]))
}

impl Session {
    pub fn admin(&mut self, req_id: u64, ask: AdminAsk) {
        match ask {
            AdminAsk::Roles => self.administer(req_id, Method::GET, "/roles".into(), None, roles),
            AdminAsk::Groups => self.administer(
                req_id,
                Method::GET,
                "/vanity".into(),
                None,
                |items: Vec<Value>| AdminAnswer::Groups(items.iter().filter_map(group).collect()),
            ),
            AdminAsk::GiveRole { client, role, give } => {
                let method = if give { Method::PUT } else { Method::DELETE };
                let path = format!("/clients/{client}/roles/{role}");
                self.administer(req_id, method, path, None, done);
            }
            AdminAsk::GiveGroup {
                client,
                group,
                give,
            } => {
                let method = if give { Method::PUT } else { Method::DELETE };
                let path = format!("/clients/{client}/vanity/{group}");
                self.administer(req_id, method, path, None, done);
            }
            AdminAsk::CreateGroup { name, icon } => {
                let mut body = json!({ "type": "group", "name": name });
                // What was asked for is a group, so anything else is an answer that does not read.
                let made = |item: WireVanity| match item.into_group() {
                    Some(group) => Ok(AdminAnswer::Group(group)),
                    None => Err(not_understood()),
                };
                match icon {
                    Some(icon) => {
                        body["avatar"] = icon.into();
                        self.upload(req_id, Method::POST, "/vanity".into(), body, made);
                    }
                    None => self.ask(
                        Method::POST,
                        "/vanity".into(),
                        Some(body),
                        move |result: Result<WireVanity, _>| {
                            [admin_done(req_id, result.and_then(made))]
                        },
                    ),
                }
            }
            AdminAsk::Kick { client, reason } => {
                let path = format!("/clients/{client}/kick");
                let body = reason.map_or_else(|| json!({}), |reason| json!({ "reason": reason }));
                self.administer(req_id, Method::POST, path, Some(body), done);
            }
            AdminAsk::Bans => self.administer(req_id, Method::GET, "/bans".into(), None, bans),
            AdminAsk::Ban {
                client,
                duration_ms,
                reason,
            } => {
                let mut body = json!({ "duration_ms": duration_ms });
                if let Some(reason) = reason {
                    body["reason"] = reason.into();
                }
                let path = format!("/bans/{client}");
                self.administer(req_id, Method::PUT, path, Some(body), done);
            }
            AdminAsk::Unban(client) => {
                let path = format!("/bans/{client}");
                self.administer(req_id, Method::DELETE, path, None, done);
            }
            AdminAsk::ResetCode(client) => {
                let path = format!("/clients/{client}/reset-code");
                self.administer(req_id, Method::POST, path, None, |it: WireResetCode| {
                    AdminAnswer::ResetCode {
                        code: Secret::new(it.code),
                        expires_at_ms: it.expires_at,
                    }
                });
            }
            AdminAsk::Move { client, channel } => {
                let body = json!({ "channel_id": channel });
                let path = format!("/voice-states/{client}");
                self.administer(req_id, Method::PATCH, path, Some(body), done);
            }
            AdminAsk::Gag { client, on } => {
                let body = json!({ "server_mute": on });
                let path = format!("/voice-states/{client}");
                self.administer(req_id, Method::PATCH, path, Some(body), done);
            }
            AdminAsk::CreateChannel {
                name,
                user_limit,
                after,
            } => {
                let mut body = json!({ "name": name, "user_limit": user_limit });
                // `null` would put it first: it is left out for the end of the list.
                if let Some(after) = after {
                    body["after"] = json!(after);
                }
                let made = |channel: WireChannelRef| AdminAnswer::Channel(channel.id);
                self.administer(req_id, Method::POST, "/channels".into(), Some(body), made);
            }
            AdminAsk::EditChannel { channel, edit } => self.edit_channel(req_id, channel, edit),
            AdminAsk::DeleteChannel(channel) => {
                let path = format!("/channels/{channel}");
                self.administer(req_id, Method::DELETE, path, None, done);
            }
            AdminAsk::SetOverwrite { channel, overwrite } => {
                let body = json!({
                    "type": kind_name(overwrite.kind),
                    "allow": overwrite.allow.0.to_string(),
                    "deny": overwrite.deny.0.to_string(),
                });
                let path = format!("/channels/{channel}/permissions/{}", overwrite.id);
                self.administer(req_id, Method::PUT, path, Some(body), done);
            }
            AdminAsk::RemoveOverwrite { channel, kind, id } => {
                let kind = kind_name(kind);
                let path = format!("/channels/{channel}/permissions/{id}?type={kind}");
                self.administer(req_id, Method::DELETE, path, None, done);
            }
            AdminAsk::ServerFacts => {
                self.administer(
                    req_id,
                    Method::GET,
                    "/server".into(),
                    None,
                    |it: WireFacts| {
                        AdminAnswer::ServerFacts(ServerFacts {
                            name: it.name,
                            version: it.version,
                            started_at_ms: it.started_at,
                        })
                    },
                );
            }
            AdminAsk::Settings => {
                let path = "/server/settings".into();
                self.administer(req_id, Method::GET, path, None, registration);
            }
            AdminAsk::SetRegistration(mode) => {
                let path = "/server/settings".into();
                let body = json!({ "registration": mode });
                self.administer(req_id, Method::PATCH, path, Some(body), registration);
            }
            AdminAsk::Invites => self.administer(
                req_id,
                Method::GET,
                "/invites".into(),
                None,
                |invites: Vec<WireInvite>| {
                    let invites = invites.into_iter().map(WireInvite::into_invite);
                    AdminAnswer::Invites(invites.collect())
                },
            ),
            AdminAsk::CreateInvite {
                label,
                expires_in_ms,
                max_uses,
            } => {
                let mut body = json!({ "expires_in_ms": expires_in_ms });
                if let Some(label) = label {
                    body["label"] = label.into();
                }
                if let Some(max_uses) = max_uses {
                    body["max_uses"] = max_uses.into();
                }
                let made = |invite: WireInvite| AdminAnswer::Invite(invite.into_invite());
                self.administer(req_id, Method::POST, "/invites".into(), Some(body), made);
            }
            AdminAsk::RevokeInvite(invite) => {
                let path = format!("/invites/{invite}");
                self.administer(req_id, Method::DELETE, path, None, done);
            }
        }
    }

    fn edit_channel(&mut self, req_id: u64, channel: ChannelId, edit: ChannelEdit) {
        let path = format!("/channels/{channel}");
        let body = match edit {
            // A picture makes the request as large as an upload.
            ChannelEdit::Icon(Some(icon)) => {
                let body = only("channel_icon", icon.into());
                let changed = |_: IgnoredAny| Ok(AdminAnswer::Done);
                return self.upload(req_id, Method::PATCH, path, body, changed);
            }
            ChannelEdit::Icon(None) => only("channel_icon", Value::Null),
            ChannelEdit::Name(name) => only("name", name.into()),
            ChannelEdit::Description(description) => only("description", description.into()),
            ChannelEdit::UserLimit(limit) => only("user_limit", limit.into()),
            ChannelEdit::After(after) => only("after", json!(after)),
        };
        self.administer(req_id, Method::PATCH, path, Some(body), done);
    }

    /// Asks, and answers `req_id` with what `answer` makes of what the server said.
    fn administer<T: DeserializeOwned + Send + 'static>(
        &mut self,
        req_id: u64,
        method: Method,
        path: String,
        body: Option<Value>,
        answer: impl FnOnce(T) -> AdminAnswer + Send + 'static,
    ) {
        self.ask(method, path, body, move |result: Result<T, _>| {
            [admin_done(req_id, result.map(answer))]
        });
    }

    /// `administer` for a request with a picture in it, which has an upload's time.
    fn upload<T: DeserializeOwned + Send + 'static>(
        &mut self,
        req_id: u64,
        method: Method,
        path: String,
        body: Value,
        answer: impl FnOnce(T) -> Result<AdminAnswer, RequestError> + Send + 'static,
    ) {
        let (account, post) = (self.account.clone(), self.post.clone());
        self.spawn(async move {
            let result = request::upload_json(&account, method, &path, body).await;
            post.event(admin_done(req_id, result.and_then(answer)));
        });
    }
}

fn kind_name(kind: OverwriteKind) -> &'static str {
    match kind {
        OverwriteKind::Role => "role",
        OverwriteKind::User => "user",
    }
}

fn admin_done(req_id: u64, result: Result<AdminAnswer, RequestError>) -> ChatEvent {
    ChatEvent::AdminDone { req_id, result }
}
