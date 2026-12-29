use std::collections::BTreeMap;

use pylon_call_api::{ChannelInfo, ChannelKind, ClientInfo, Directory, Presence};
use pylon_chat_api::{Attachment, AttachmentKind, ClientId, Message, MessageKind, Snowflake};

pub const NOW: u64 = 1_800_000_000_000;

pub fn id(n: u64) -> Snowflake {
    Snowflake::from(n)
}

pub fn client(name: &str) -> ClientInfo {
    ClientInfo {
        name: name.to_owned(),
        presence: Presence::Online,
        avatar: None,
    }
}

pub fn channel(n: u64, name: &str, kind: ChannelKind, participants: &[u64]) -> ChannelInfo {
    ChannelInfo {
        id: id(n),
        name: name.to_owned(),
        kind,
        participants: participants.iter().map(|&p| id(p)).collect(),
        icon: None,
    }
}

pub fn directory(channels: Vec<ChannelInfo>, clients: &[(u64, &str)]) -> Directory {
    Directory {
        channels,
        clients: clients
            .iter()
            .map(|&(n, name)| (ClientId::from(n), client(name)))
            .collect::<BTreeMap<_, _>>(),
        ..Directory::default()
    }
}

pub fn message(n: u64, channel: u64, author: u64) -> Message {
    Message {
        id: id(n),
        channel_id: id(channel),
        author_id: id(author),
        kind: MessageKind::Default,
        content: "hello".to_owned(),
        timestamp_ms: NOW,
        edited_timestamp_ms: None,
        mentions: Vec::new(),
        mention_everyone: false,
        attachments: Vec::new(),
        embeds: Vec::new(),
        poll: None,
        other_interactable: false,
        reactions: Vec::new(),
        reply: None,
        call_duration_ms: None,
        activity: None,
        label: None,
        missed_call: false,
    }
}

pub fn image(n: u64) -> Attachment {
    Attachment {
        id: id(n),
        filename: format!("{n}.png"),
        content_type: "image/png".to_owned(),
        size: 1000,
        url: format!("/files/{n}.png"),
        share_url: None,
        description: None,
        public: false,
        kind: AttachmentKind::Image,
    }
}
