// The media side's view of the current channel, rebuilt from every Channel snapshot and patched
// by the deltas (clients, sources, codecs, speakers). Clients and sources never include this
// client. Every mutator returns what actually changed, so the caller can act on the diff and stay
// idempotent across a resync snapshot that repeats what it already handled. Lists keep the order
// the server sent.

use crate::{
    ids::{NodeId, Snowflake, StreamKey},
    message::{ChannelCodecs, ChannelSnapshot, ChannelSource, GroupParams, SourceType, VideoCodec},
};

/// Another client's source, flattened. `codec` (a Webcam's or Stream's) and `stream_key` (a
/// Stream's or StreamAudio's) are fixed for the source's life: a codec change replaces the
/// source. `paused` is its owner's pause.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    pub node: NodeId,
    pub owner: Snowflake,
    pub kind: SourceType,
    pub codec: Option<VideoCodec>,
    pub stream_key: Option<StreamKey>,
    pub paused: bool,
}

impl From<&ChannelSource> for Source {
    fn from(source: &ChannelSource) -> Self {
        Self {
            node: source.node.clone(),
            owner: source.owner.clone(),
            kind: source.kind.source_type(),
            codec: source.kind.codec(),
            stream_key: source.kind.stream_key().cloned(),
            paused: source.paused,
        }
    }
}

/// Who started and who stopped speaking.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SpeakerDiff {
    pub started: Vec<Snowflake>,
    pub stopped: Vec<Snowflake>,
}

/// What a snapshot changed against the state before it. `updated`: sources kept whose state
/// changed, such as a pause the deltas missed before a resync.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SnapshotDiff {
    pub added: Vec<Source>,
    pub removed: Vec<Source>,
    pub updated: Vec<Source>,
    pub speakers: SpeakerDiff,
}

/// What a SourceReplaced changed: the source that went (`None` if we never had it) and the one
/// that came (`None` if we already had it).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Replacement {
    pub removed: Option<Source>,
    pub added: Option<Source>,
}

#[derive(Debug, Clone, Default)]
pub struct VoiceChannelState {
    pub channel_id: Option<Snowflake>,
    pub codecs: Option<ChannelCodecs>,
    pub clients: Vec<Snowflake>,
    pub sources: Vec<Source>,
    /// Everyone speaking, this client included.
    pub speakers: Vec<Snowflake>,
    /// The node's E2EE settings from the last snapshot.
    pub group: Option<GroupParams>,
    pub has_snapshot: bool,
}

impl VoiceChannelState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Replaces everything, and reports the diff against what was there.
    pub fn apply_snapshot(&mut self, snapshot: &ChannelSnapshot) -> SnapshotDiff {
        let mut next: Vec<Source> = Vec::with_capacity(snapshot.sources.len());
        for source in &snapshot.sources {
            if !next.iter().any(|kept| kept.node == source.node) {
                next.push(Source::from(source));
            }
        }
        let previous = std::mem::take(&mut self.sources);
        let find = |list: &[Source], node: &NodeId| list.iter().position(|s| &s.node == node);

        let added = next
            .iter()
            .filter(|source| find(&previous, &source.node).is_none())
            .cloned()
            .collect();
        let removed = previous
            .iter()
            .filter(|source| find(&next, &source.node).is_none())
            .cloned()
            .collect();
        let updated = next
            .iter()
            .filter(|source| {
                find(&previous, &source.node).is_some_and(|index| previous[index] != **source)
            })
            .cloned()
            .collect();

        self.channel_id = Some(snapshot.channel_id.clone());
        self.codecs = snapshot.codecs.clone();
        self.clients = Vec::new();
        self.add_clients(&snapshot.clients);
        self.sources = next;
        self.group = snapshot.group.clone();
        self.has_snapshot = true;
        SnapshotDiff {
            added,
            removed,
            updated,
            speakers: self.set_speakers(&snapshot.speakers),
        }
    }

    /// ClientsJoined. Returns the clients that were new.
    pub fn add_clients(&mut self, clients: &[Snowflake]) -> Vec<Snowflake> {
        let mut added = Vec::new();
        for client in clients {
            if self.clients.contains(client) {
                continue;
            }
            self.clients.push(client.clone());
            added.push(client.clone());
        }
        added
    }

    /// ClientsLeft. Returns the clients that were there.
    pub fn remove_clients(&mut self, clients: &[Snowflake]) -> Vec<Snowflake> {
        let mut removed = Vec::new();
        for client in clients {
            if let Some(index) = self.clients.iter().position(|c| c == client) {
                removed.push(self.clients.remove(index));
            }
        }
        removed
    }

    /// SourcesAdded. Returns the sources that were new.
    pub fn add_sources(&mut self, sources: &[ChannelSource]) -> Vec<Source> {
        let mut added = Vec::new();
        for raw in sources {
            if self.source(&raw.node).is_some() {
                continue;
            }
            let source = Source::from(raw);
            self.sources.push(source.clone());
            added.push(source);
        }
        added
    }

    /// SourcesRemoved. Returns the sources that were there.
    pub fn remove_sources(&mut self, nodes: &[NodeId]) -> Vec<Source> {
        let mut removed = Vec::new();
        for node in nodes {
            if let Some(index) = self.sources.iter().position(|s| &s.node == node) {
                removed.push(self.sources.remove(index));
            }
        }
        removed
    }

    /// SourceReplaced: a member swapped one source for another of the same kind.
    pub fn replace_source(&mut self, old: &NodeId, source: Option<&ChannelSource>) -> Replacement {
        let removed = self.remove_sources(std::slice::from_ref(old)).pop();
        let added = source.and_then(|source| self.add_sources(std::slice::from_ref(source)).pop());
        Replacement { removed, added }
    }

    /// SourceUpdated: a source we know changed (today, its owner paused or resumed it). Returns
    /// the updated source, or `None` when it's unknown to us or nothing changed.
    pub fn update_source(&mut self, raw: &ChannelSource) -> Option<Source> {
        let index = self.sources.iter().position(|s| s.node == raw.node)?;
        let source = Source::from(raw);
        if self.sources[index] == source {
            return None;
        }
        self.sources[index] = source.clone();
        Some(source)
    }

    /// The sources of one stream.
    pub fn stream_sources(&self, stream_key: &StreamKey) -> Vec<&Source> {
        self.sources
            .iter()
            .filter(|source| source.stream_key.as_ref() == Some(stream_key))
            .collect()
    }

    /// Codecs.
    pub fn set_codecs(&mut self, codecs: Option<ChannelCodecs>) {
        self.codecs = codecs;
    }

    /// Would the server take video in this codec right now? Nothing is checked before the first
    /// snapshot. H264High needs its own name in the list: H264 alone is not High.
    pub fn allows_video_codec(&self, codec: VideoCodec) -> bool {
        self.codecs
            .as_ref()
            .is_none_or(|codecs| codecs.allowed.contains(&codec))
    }

    /// Speakers is always the full set. Replaces it, and reports who started and who stopped.
    pub fn set_speakers(&mut self, speakers: &[Snowflake]) -> SpeakerDiff {
        let mut next: Vec<Snowflake> = Vec::with_capacity(speakers.len());
        for speaker in speakers {
            if !next.contains(speaker) {
                next.push(speaker.clone());
            }
        }
        let started = next
            .iter()
            .filter(|id| !self.speakers.contains(id))
            .cloned()
            .collect();
        let stopped = self
            .speakers
            .iter()
            .filter(|id| !next.contains(id))
            .cloned()
            .collect();
        self.speakers = next;
        SpeakerDiff { started, stopped }
    }

    pub fn source(&self, node: &NodeId) -> Option<&Source> {
        self.sources.iter().find(|source| &source.node == node)
    }
}
