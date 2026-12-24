//! What the call's streams are doing, for whoever looks: the box on each tile of the stage and the
//! Connection Info tab. The call core gathers the figures only while one of the two is on screen.

pub mod box_lines;
pub mod card;
pub mod history;

#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::time::Instant;

use pylon_call_api::{CallPhase, ClientCommand, ClientId, DebugStats, StreamOf, VideoSource};

use crate::call::{E2eeListener, e2ee_summary};
use crate::chat::layout::Content;
use crate::{Changed, ClientModel, StageTile, TabAction, stream_view};

use box_lines::{Line, Subject, lines};
use card::{Badge, Card, Tone, card, warnings};
use history::History;

/// What the views ask of the figures.
#[derive(Debug, Clone, PartialEq)]
pub enum DebugAction {
    /// The tile menu's "Debug Information": the box on every tile in the stage's main area.
    ShowOnTiles(bool),
    /// "Connection Info": its tab, wherever it is open already.
    OpenConnectionInfo,
    /// A chip of the tab. The one that is chosen gives everybody back.
    Filter(Party),
}

/// Whose streams the tab lists.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Party {
    #[default]
    All,
    You,
    Person(ClientId),
}

/// The figures of the last two minutes, for as long as somebody looks.
#[derive(Debug, Clone, Default)]
pub struct DebugFigures {
    /// The call core was told to gather them.
    asked: bool,
    server: String,
    rtt_ms: Option<f32>,
    streams: Vec<History>,
    filter: Party,
}

/// The Connection Info tab, ready to be drawn.
#[derive(Debug, Clone, PartialEq)]
pub struct ConnectionInfo {
    /// None while there is nobody to choose between.
    pub chips: Vec<Chip>,
    pub server: Option<VoiceServer>,
    /// `None` outside a call.
    pub encryption: Option<EncryptionCard>,
    pub sent: Vec<Card>,
    pub received: Vec<Card>,
    /// There are no streams at all, whoever is chosen.
    pub empty: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chip {
    pub party: Party,
    pub label: String,
    pub chosen: bool,
    /// One of their streams is past a limit now.
    pub warns: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceServer {
    pub address: String,
    pub ping: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncryptionCard {
    pub badges: Vec<Badge>,
    /// The same for everybody in the call: comparing it out of band rules out a server in the
    /// middle.
    pub code: Option<String>,
    pub can_decrypt: Vec<E2eeListener>,
    /// It failed, or somebody unknown can decrypt.
    pub warns: bool,
}

impl ClientModel {
    pub(crate) fn act_on_debug(&mut self, action: DebugAction, now: Instant) {
        match action {
            DebugAction::ShowOnTiles(on) => {
                let mut video = self.core.settings.video.clone();
                if video.debug_info != on {
                    video.debug_info = on;
                    let command = ClientCommand::SetVideo(video);
                    self.chat.gathered.commands.push(command);
                }
            }
            DebugAction::OpenConnectionInfo => {
                let layout = &self.chat.layout;
                let held = layout.active_pane().into_iter().chain(layout.panes());
                let open = held
                    .flat_map(|pane| &pane.tabs)
                    .copied()
                    .find(|id| layout.tab(*id).is_some_and(|tab| is_info(&tab.content)));
                let action = match open {
                    Some(tab) => {
                        self.uncover_panes();
                        TabAction::Activate(tab)
                    }
                    None => TabAction::Open(Content::ConnectionInfo),
                };
                self.act_on_tabs(action, now);
            }
            DebugAction::Filter(party) => {
                let next = if self.debug.filter == party {
                    Party::All
                } else {
                    party
                };
                if self.debug.filter != next {
                    self.debug.filter = next;
                    self.chat.mark(Changed::DEBUG);
                }
            }
        }
    }

    pub(crate) fn on_debug_stats(&mut self, stats: &Arc<DebugStats>, now: Instant) {
        // One that was on its way when the last view closed.
        if !self.debug.asked {
            return;
        }
        let at_ms = self.unix_now(now);
        self.debug.take(stats, at_ms);
        self.chat.mark(Changed::DEBUG);
    }

    /// Has the call core gather the figures while a view of them is on screen, and only then.
    pub(crate) fn follow_debug(&mut self, commands: &mut Vec<ClientCommand>) {
        let looked_at = self.connection_info_shown() || self.debug_boxes_shown();
        if looked_at == self.debug.asked {
            return;
        }
        self.debug = DebugFigures {
            asked: looked_at,
            ..DebugFigures::default()
        };
        commands.push(ClientCommand::SetDebugStats(looked_at));
    }

    /// Whether a pane has the Connection Info tab in front, and nothing hides it.
    fn connection_info_shown(&self) -> bool {
        if self.host.window.minimised || self.server_host().is_none() || self.panes_covered() {
            return false;
        }
        let layout = &self.chat.layout;
        let mut fronts = layout
            .panes()
            .iter()
            .filter_map(|pane| layout.front_tab(pane));
        fronts.any(|tab| is_info(&tab.content))
    }

    /// Whether some tile has the box on it now.
    fn debug_boxes_shown(&self) -> bool {
        if !self.core.settings.video.debug_info || !self.is_stage_video_visible() {
            return false;
        }
        let (tiles, watched) = (self.all_tiles(), self.watched_tiles());
        let selected = self.ui.selected_tile.as_ref();
        let focus = stream_view::resolve_stream_focus(&tiles, selected, &watched);
        let main =
            stream_view::partition_stream_view(&tiles, &watched, focus.focused.as_ref()).main;
        main.iter().any(|tile| watched.contains(tile))
    }

    /// The lines of the box on a tile of the stage's main area. `None`: it has none.
    pub fn debug_box(&self, tile: &StageTile) -> Option<Vec<Line>> {
        if !self.core.settings.video.debug_info || !tile.watched {
            return None;
        }
        let of = if tile.is_self {
            match tile.key.source {
                VideoSource::Screen => StreamOf::OurShare,
                VideoSource::Camera => StreamOf::OurCamera,
            }
        } else {
            StreamOf::Video(tile.key.clone())
        };
        let subject = Subject::new(self, tile);
        let newest = self.debug.streams.iter().find(|stream| stream.of == of);
        Some(lines(&subject, newest.map(|stream| &stream.newest)))
    }

    /// The Connection Info tab.
    pub fn connection_info(&self) -> ConnectionInfo {
        let debug = &self.debug;
        let live = matches!(self.core.call.phase, CallPhase::Connected { .. });
        let server = (!debug.server.is_empty()).then(|| VoiceServer {
            address: debug.server.clone(),
            ping: debug
                .rtt_ms
                .filter(|ms| live && ms.is_finite())
                .map(|ms| format!("{} ms", ms.round())),
        });
        let listed = |stream: &&History| match &debug.filter {
            Party::All => true,
            party => party_of(&stream.of) == *party,
        };
        let cards = |ours: bool| {
            let streams = debug.streams.iter().filter(listed);
            streams
                .filter(|stream| (party_of(&stream.of) == Party::You) == ours)
                .map(|stream| card(self, stream))
                .collect()
        };
        ConnectionInfo {
            chips: self.debug_chips(),
            server,
            encryption: self.encryption_card(),
            sent: cards(true),
            received: cards(false),
            empty: debug.streams.is_empty(),
        }
    }

    /// Everybody we send to or get from, in the order they came: us first.
    fn debug_chips(&self) -> Vec<Chip> {
        let filter = &self.debug.filter;
        let mut chips: Vec<Chip> = Vec::new();
        let ours = |stream: &&History| party_of(&stream.of) == Party::You;
        let (us, them): (Vec<_>, Vec<_>) = self.debug.streams.iter().partition(ours);
        for stream in us.into_iter().chain(them) {
            let party = party_of(&stream.of);
            let warns = !warnings(stream).is_empty();
            if let Some(chip) = chips.iter_mut().find(|chip| chip.party == party) {
                chip.warns |= warns;
                continue;
            }
            chips.push(Chip {
                label: match &party {
                    Party::All => "All".to_owned(),
                    Party::You => "You".to_owned(),
                    Party::Person(client) => self.debug_name(client),
                },
                chosen: party == *filter,
                party,
                warns,
            });
        }
        if chips.len() < 2 {
            return Vec::new();
        }
        let all = Chip {
            party: Party::All,
            label: "All".to_owned(),
            chosen: *filter == Party::All,
            warns: false,
        };
        chips.insert(0, all);
        chips
    }

    /// Somebody's name, or their id when we do not know them.
    pub(crate) fn debug_name(&self, client: &ClientId) -> String {
        let known = self.core.directory.clients.get(client);
        known.map_or_else(|| client.as_str().to_owned(), |known| known.name.clone())
    }

    fn encryption_card(&self) -> Option<EncryptionCard> {
        if self.core.call.phase == CallPhase::None {
            return None;
        }
        let live = matches!(self.core.call.phase, CallPhase::Connected { .. });
        let summary = e2ee_summary(self, !live);
        let failed = self.core.encryption.failed;
        let code = summary.call_code.filter(|_| !failed);
        let mut badges = vec![if failed {
            Badge::new("Failed", Tone::Danger)
        } else if code.is_some() {
            Badge::new("Encrypted", Tone::Good)
        } else {
            Badge::new("Setting up", Tone::Warn)
        }];
        let unknown = summary.unknown_count;
        if unknown > 0 {
            let many = if unknown > 1 { "s" } else { "" };
            let text = format!("{unknown} unknown listener{many}");
            badges.push(Badge::new(text, Tone::Danger));
        }
        Some(EncryptionCard {
            badges,
            code,
            can_decrypt: summary.listeners,
            warns: failed || unknown > 0,
        })
    }
}

impl DebugFigures {
    /// A second's figures.
    fn take(&mut self, stats: &DebugStats, at_ms: u64) {
        self.server.clone_from(&stats.server);
        self.rtt_ms = stats.rtt_ms;
        history::take(&mut self.streams, &stats.streams, at_ms);
        // Somebody who is gone cannot stay chosen.
        let here = |party: &Party| self.streams.iter().any(|s| party_of(&s.of) == *party);
        if self.filter != Party::All && !here(&self.filter) {
            self.filter = Party::All;
        }
    }
}

fn is_info(content: &Content) -> bool {
    *content == Content::ConnectionInfo
}

/// Whose stream it is.
fn party_of(of: &StreamOf) -> Party {
    match of {
        StreamOf::OurMic | StreamOf::OurShare | StreamOf::OurShareSound | StreamOf::OurCamera => {
            Party::You
        }
        StreamOf::Voice(client) | StreamOf::ShareSound(client) => Party::Person(client.clone()),
        StreamOf::Video(tile) => Party::Person(tile.client.clone()),
    }
}
