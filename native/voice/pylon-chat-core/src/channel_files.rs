//! A channel's list of files, and what is done to one of them.

use pylon_chat_api::{ChannelId, ChatEvent, FileFilter, FileId};
use reqwest::Method;
use serde::de::IgnoredAny;
use serde_json::{Value, json};

use crate::{request::encoded, session::Session, wire::WireFile};

/// The most that is asked for at once. A page with fewer is the last one.
const PAGE: usize = 50;

impl Session {
    pub fn list_files(
        &mut self,
        req_id: u64,
        channel: ChannelId,
        before: Option<FileId>,
        query: &str,
        filter: FileFilter,
    ) {
        let mut path = format!("/channels/{channel}/files?limit={PAGE}");
        if let Some(before) = &before {
            path += &format!("&before={before}");
        }
        let query = query.trim();
        if !query.is_empty() {
            path += &format!("&q={}", encoded(query));
        }
        // All of them has no word on the wire, and does not serialize.
        if let Ok(Value::String(kind)) = serde_json::to_value(filter) {
            path += &format!("&type={kind}");
        }
        let base = self.account.api_base().to_owned();
        self.ask(
            Method::GET,
            path,
            None,
            move |result: Result<Vec<WireFile>, _>| {
                let result = result.map(|files| {
                    let more = files.len() >= PAGE;
                    let entries = files.into_iter().map(|file| file.into_entry(&base));
                    (entries.collect(), more)
                });
                [ChatEvent::ChannelFilesPage {
                    req_id,
                    channel,
                    before,
                    result,
                }]
            },
        );
    }

    pub fn set_file_public(&mut self, channel: ChannelId, file_id: FileId, public: bool) {
        self.file_op(
            Method::PATCH,
            Some(json!({ "public": public })),
            channel,
            file_id,
        );
    }

    pub fn delete_file(&mut self, channel: ChannelId, file_id: FileId) {
        self.file_op(Method::DELETE, None, channel, file_id);
    }

    fn file_op(
        &mut self,
        method: Method,
        body: Option<Value>,
        channel: ChannelId,
        file_id: FileId,
    ) {
        self.ask(
            method,
            format!("/channels/{channel}/files/{file_id}"),
            body,
            move |result: Result<IgnoredAny, _>| {
                [ChatEvent::FileOpResult {
                    channel,
                    file_id,
                    result: result.map(|_| ()),
                }]
            },
        );
    }
}
