//! A stage whose arrangement changes by itself: all of the call's streams are watched, then only one
//! of them, which is then the focused one, and so on.

use std::{sync::Arc, time::Duration};

use pylon_call_api::{
    ClientEvent, EventSink, RemoteVideo, SinkId, TileKey, VideoSource, WatchState,
};
use pylon_client_state::{Action, ClientModel, HostChange};

use super::{CLIENT_ANA, CLIENT_BEN, CLIENT_MIA, chat::Seed, figures::Telling};

const STREAMS: [(u64, VideoSource); 3] = [
    (CLIENT_MIA, VideoSource::Screen),
    (CLIENT_ANA, VideoSource::Camera),
    (CLIENT_BEN, VideoSource::Screen),
];
const PERIOD: Duration = Duration::from_secs(2);

/// All of them for an even `turn`, else one after the other.
fn watched(turn: u64) -> Vec<RemoteVideo> {
    let alone = (turn % 2 == 1).then_some(turn / 2 % STREAMS.len() as u64);
    let video = |(n, (client, source)): (u64, (u64, _))| {
        let watched = alone.is_none_or(|alone| alone == n);
        RemoteVideo {
            tile: TileKey {
                client: client.into(),
                source,
            },
            stream: None,
            watch: if watched {
                WatchState::Yes
            } else {
                WatchState::No
            },
            sink: watched.then_some(SinkId(n + 1)),
            paused: false,
            codec: watched.then(|| "H264".into()),
        }
    };
    (0..).zip(STREAMS).map(video).collect()
}

/// Three people stream, and things move.
pub(super) fn seed(seed: &mut Seed<'_>) {
    seed.event(ClientEvent::Video(watched(0)));
    for (client, source) in STREAMS {
        let tile = TileKey {
            client: client.into(),
            source,
        };
        let size = HostChange::PictureSize(tile, (1920, 1080));
        let _ = seed.model.host(size, seed.now);
    }
    seed.act(Action::SelectStage);
}

/// Goes on with it for as long as what is given back is there, in a call with these streams in
/// which things move.
pub(super) fn watch_in_turn(model: &ClientModel, events: &EventSink) -> Option<Telling> {
    let theirs = model.core.settings.motion.enabled && model.core.video == watched(0);
    let next = |before| ClientEvent::Video(watched(before + 1));
    theirs.then(|| Telling::every(PERIOD, next, Arc::clone(events)))
}

#[cfg(test)]
mod tests {
    use std::{sync::mpsc, time::Instant};

    use super::*;
    use crate::fixture::apply_fixture;

    fn model(preset: &str) -> ClientModel {
        let now = Instant::now();
        let mut model = ClientModel::new_at(now, 1_700_000_000_000);
        apply_fixture(&mut model, preset, now, 1_700_000_000_000).unwrap();
        model
    }

    #[test]
    fn everybody_is_watched_and_then_one_alone_who_is_focused() {
        let mut model = model("tiles");
        let mut focused = Vec::new();
        for turn in 0..7 {
            let _ = model.event(ClientEvent::Video(watched(turn)), Instant::now());
            let focus = model.focus_resolution().focused;
            focused.push(focus.and_then(|tile| tile.client.as_u64()));
            let main = model.stream_partition().main.len();
            assert_eq!(main, if turn % 2 == 0 { 3 } else { 1 });
        }
        let [mia, ana, ben] = [CLIENT_MIA, CLIENT_ANA, CLIENT_BEN].map(Some);
        assert_eq!(focused, [None, mia, None, ana, None, ben, None]);
    }

    #[test]
    fn it_goes_on_by_itself_and_only_there() {
        let (told, heard) = mpsc::channel();
        let events: EventSink = Arc::new(move |event| {
            let _ = told.send(event);
        });
        assert!(watch_in_turn(&model("in-call"), &events).is_none());
        let telling = watch_in_turn(&model("tiles"), &events).unwrap();
        let first = heard.recv_timeout(PERIOD * 4).unwrap();
        assert!(matches!(first, ClientEvent::Video(videos) if videos == watched(1)));
        drop(telling);
    }
}
