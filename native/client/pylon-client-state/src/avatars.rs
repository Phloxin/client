use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use pylon_call_api::{ChannelId, ClientCommand, ClientId, Directory};

/// Cached avatar image bytes, deduplicated by source string, with request tracking so each
/// `(client, source)` pair is fetched at most once while active.
#[derive(Debug, Clone, Default)]
pub struct AvatarStore {
    bytes_by_source: BTreeMap<String, Arc<[u8]>>,
    client_source: BTreeMap<ClientId, String>,
    /// The channels' own icons, which are fetched and held like people's pictures.
    channel_source: BTreeSet<(ChannelId, String)>,
    requested: BTreeSet<(ClientId, String)>,
}

impl AvatarStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Reconciles the store with a new directory snapshot.
    ///
    /// Evicts sources that no remaining client or channel references and returns `FetchAvatar`
    /// commands for each `(client, source)` pair not yet requested or loaded. For the icon of a
    /// channel the channel's id stands in the client's place.
    pub fn sync_directory(&mut self, directory: &Directory) -> Vec<ClientCommand> {
        let mut next_client_source: BTreeMap<ClientId, String> = BTreeMap::new();
        let mut active_sources: BTreeSet<String> = BTreeSet::new();

        for (client, info) in &directory.clients {
            if let Some(source) = info.avatar.as_deref()
                && !source.is_empty()
            {
                let owned = source.to_owned();
                active_sources.insert(owned.clone());
                next_client_source.insert(client.clone(), owned);
            }
        }

        let mut next_channel_source = BTreeSet::new();
        for channel in &directory.channels {
            if let Some(source) = channel.icon.as_deref()
                && !source.is_empty()
            {
                active_sources.insert(source.to_owned());
                next_channel_source.insert((channel.id.clone(), source.to_owned()));
            }
        }

        // Drop request records for clients whose avatar changed, cleared, or left the directory.
        self.requested.retain(|asked| {
            next_client_source.get(&asked.0) == Some(&asked.1)
                || next_channel_source.contains(asked)
        });

        // Drop cached bytes for sources no client references any longer.
        self.bytes_by_source
            .retain(|source, _| active_sources.contains(source));

        let mut commands = Vec::new();
        let of_channels = next_channel_source.iter().map(|(id, source)| (id, source));
        for (client, source) in next_client_source.iter().chain(of_channels) {
            let key = (client.clone(), source.clone());
            if self.bytes_by_source.contains_key(source) {
                self.requested.insert(key);
                continue;
            }
            if self.requested.insert(key) {
                commands.push(ClientCommand::FetchAvatar {
                    client: client.clone(),
                    source: source.clone(),
                });
            }
        }

        self.client_source = next_client_source;
        self.channel_source = next_channel_source;
        commands
    }

    /// Stores fetched avatar bytes if any current client or channel still references `source`.
    /// Returns `true` if the cache was updated or the response matches a tracked source.
    pub fn apply_avatar(
        &mut self,
        client: ClientId,
        source: String,
        bytes: Option<Arc<[u8]>>,
    ) -> bool {
        let mut active = (self.client_source.values())
            .chain(self.channel_source.iter().map(|(_, source)| source));
        let still_referenced = active.any(|active| active == &source);
        if !still_referenced {
            return false;
        }
        self.requested.insert((client, source.clone()));
        if let Some(data) = bytes {
            self.bytes_by_source.insert(source, data);
        }
        true
    }

    /// Clears all cached bytes and request state (e.g. on sign-out).
    pub fn clear(&mut self) {
        self.bytes_by_source.clear();
        self.client_source.clear();
        self.channel_source.clear();
        self.requested.clear();
    }

    /// Loaded image bytes for a source string, if available.
    pub fn bytes_for_source(&self, source: &str) -> Option<&Arc<[u8]>> {
        self.bytes_by_source.get(source)
    }

    /// Loaded image bytes for a client's current avatar source, if available.
    pub fn bytes_for_client(&self, client: &ClientId) -> Option<&Arc<[u8]>> {
        let source = self.client_source.get(client)?;
        self.bytes_by_source.get(source)
    }

    /// Current avatar source string tracked for a client, if any.
    pub fn source_for_client(&self, client: &ClientId) -> Option<&str> {
        self.client_source.get(client).map(String::as_str)
    }

    /// Number of deduplicated avatar payloads currently cached.
    pub fn len(&self) -> usize {
        self.bytes_by_source.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bytes_by_source.is_empty()
    }
}
