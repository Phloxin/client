//! What is done with other people, and to our own account.

use pylon_chat_api::{ChatEvent, ClientId, RequestError, Secret};
use reqwest::Method;
use serde::de::IgnoredAny;
use serde_json::{Map, Value, json};

use crate::{
    request,
    session::Session,
    wire::{WireChannelRef, WirePosted},
};

impl Session {
    pub fn open_dm(&mut self, recipient: ClientId) {
        self.ask(
            Method::POST,
            "/channels/dm".into(),
            Some(json!({ "recipient_ids": [recipient] })),
            move |result: Result<WireChannelRef, _>| {
                [ChatEvent::DmOpened {
                    recipient,
                    result: result.map(|channel| channel.id),
                }]
            },
        );
    }

    pub fn poke(&mut self, client: ClientId, content: String) {
        let note = Some(content.trim()).filter(|note| !note.is_empty());
        self.ask(
            Method::POST,
            format!("/clients/{client}/poke"),
            Some(json!({ "content": note })),
            move |result: Result<WirePosted, _>| {
                [ChatEvent::PokeResult {
                    client,
                    result: result.map(|poke| poke.channel_id),
                }]
            },
        );
    }

    /// The server takes all of the fields or none, so a refusal is told for each. With a picture
    /// the request is as large as an upload, and has an upload's time.
    pub fn patch_self(
        &mut self,
        nickname: Option<String>,
        about: Option<Option<String>>,
        avatar: Option<Option<String>>,
    ) {
        let with_picture = matches!(avatar, Some(Some(_)));
        let fields = [
            ("nickname", nickname.map(Value::from)),
            ("about", about.map(|about| json!(about))),
            ("avatar", avatar.map(|avatar| json!(avatar))),
        ];
        let body: Map<String, Value> = fields
            .into_iter()
            .filter_map(|(field, value)| Some((field.to_owned(), value?)))
            .collect();
        if body.is_empty() {
            return;
        }
        let asked: Vec<&'static str> = ["nickname", "about", "avatar"]
            .into_iter()
            .filter(|field| body.contains_key(*field))
            .collect();
        let told = move |result: Result<(), RequestError>| {
            let refused = result.err().into_iter();
            refused
                .flat_map(|error| {
                    asked.iter().map(move |field| ChatEvent::SelfPatchFailed {
                        field,
                        error: error.clone(),
                    })
                })
                .collect::<Vec<_>>()
        };
        let (path, body) = ("/clients/self", Value::Object(body));
        if with_picture {
            let (account, post) = (self.account.clone(), self.post.clone());
            self.spawn(async move {
                let result = request::upload_json(&account, Method::PATCH, path, body).await;
                for event in told(result.map(|_: IgnoredAny| ())) {
                    post.event(event);
                }
            });
        } else {
            self.ask(
                Method::PATCH,
                path.into(),
                Some(body),
                move |result: Result<IgnoredAny, _>| told(result.map(drop)),
            );
        }
    }

    pub fn change_password(&mut self, req_id: u64, current: Secret, new: Secret) {
        self.ask(
            Method::POST,
            "/auth/password".into(),
            Some(json!({
                "current_password": current.expose(),
                "new_password": new.expose(),
            })),
            move |result: Result<IgnoredAny, _>| {
                [ChatEvent::PasswordChanged {
                    req_id,
                    result: result.map(|_| ()),
                }]
            },
        );
    }
}
