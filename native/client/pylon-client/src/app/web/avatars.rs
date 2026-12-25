//! Builds roster lists with inline `data:` avatar URLs so browser renderers never receive server
//! avatar endpoints or session bearer tokens.

use pylon_activities_api::ClientId;
use pylon_activities_bundles::{BridgeClient, RosterEntry, bridge_clients};
use pylon_client_state::ClientModel;
use pylon_ui::picture_kind;

use crate::app::exchange::base64;

/// Encodes raw avatar image bytes as a `data:<mime>;base64,...` URL after verifying the image
/// header. Returns `None` for unrecognized or empty payloads.
pub(crate) fn avatar_data_url(bytes: &[u8]) -> Option<String> {
    let kind = picture_kind(bytes)?;
    let encoded = base64(bytes);
    Some(format!("data:{};base64,{encoded}", kind.mime()))
}

/// Builds the roster payload for `PageMessage::Init` and `PageMessage::Clients` from the client
/// model's directory names and locally cached avatar bytes.
pub(crate) fn build_bridge_clients(ids: &[ClientId], model: &ClientModel) -> Vec<BridgeClient> {
    let owned: Vec<(ClientId, String, Option<String>)> = ids
        .iter()
        .map(|id| {
            let name = model.name_of(id).to_owned();
            let avatar = model
                .core
                .avatars
                .bytes_for_client(id)
                .and_then(|bytes| avatar_data_url(bytes));
            (id.clone(), name, avatar)
        })
        .collect();
    let entries: Vec<RosterEntry<'_>> = owned
        .iter()
        .map(|(id, name, avatar)| RosterEntry {
            id,
            name: name.as_str(),
            avatar: avatar.as_deref(),
        })
        .collect();
    bridge_clients(ids, entries)
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, sync::Arc, time::Instant};

    use pylon_call_api::{ClientEvent, ClientInfo, Directory, Presence};

    use super::*;

    const PNG: &[u8] = &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0];
    const JPEG: &[u8] = &[0xff, 0xd8, 0xff, 0xe0, 0, 0x10];
    const WEBP: &[u8] = b"RIFF\x12\x00\x00\x00WEBP";
    const GIF: &[u8] = b"GIF89a\x01\x00";

    #[test]
    fn avatar_data_url_detects_all_supported_image_formats_and_rejects_unknown_bytes() {
        for (bytes, mime) in [
            (PNG, "image/png"),
            (JPEG, "image/jpeg"),
            (WEBP, "image/webp"),
            (GIF, "image/gif"),
        ] {
            let url = avatar_data_url(bytes).expect("recognized format");
            assert!(url.starts_with(&format!("data:{mime};base64,")), "{url}");
        }
        assert_eq!(avatar_data_url(b""), None);
        assert_eq!(avatar_data_url(b"not an image"), None);
        assert_eq!(avatar_data_url(b"https://example.com/avatar.png"), None);
    }

    #[test]
    fn build_bridge_clients_emits_only_data_urls_and_never_server_paths() {
        let now = Instant::now();
        let mut model = ClientModel::new_at(now, 1_700_000_000_000);
        let alice = ClientId::from(1u64);
        let bob = ClientId::from(2u64);
        let mut clients = BTreeMap::new();
        clients.insert(
            alice.clone(),
            ClientInfo {
                name: "Alice".into(),
                presence: Presence::Online,
                avatar: Some("/files/avatars/1?token=secret".into()),
            },
        );
        clients.insert(
            bob.clone(),
            ClientInfo {
                name: "Bob".into(),
                presence: Presence::Online,
                avatar: Some("/files/avatars/2?token=secret".into()),
            },
        );
        let _ = model.event(
            ClientEvent::Directory(Arc::new(Directory {
                server_name: "Test".into(),
                channels: Vec::new(),
                clients,
                voice: BTreeMap::new(),
                streams: Vec::new(),
            })),
            now,
        );
        // Only Alice has downloaded avatar bytes cached locally.
        let _ = model.event(
            ClientEvent::Avatar {
                client: alice.clone(),
                source: "/files/avatars/1?token=secret".into(),
                bytes: Some(Arc::from(PNG)),
            },
            now,
        );

        let list = build_bridge_clients(&[alice.clone(), bob.clone()], &model);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id, alice);
        assert_eq!(list[0].name, "Alice");
        assert!(
            list[0]
                .avatar
                .as_deref()
                .is_some_and(|u| u.starts_with("data:image/png;base64,"))
        );
        assert_eq!(list[1].id, bob);
        assert_eq!(list[1].name, "Bob");
        assert_eq!(
            list[1].avatar, None,
            "uncached server avatar URL must never be passed to the browser"
        );
    }
}
