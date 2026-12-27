// The video stage as the window mounts it: in a pane, in a call bar, or alone.
//
// A tile that was hidden is empty in the video layer. Placed again it gets the picture it had last
// back, but only a moment after the frame that placed it, and that frame has already painted the
// whole hole black, as it must where the layer has nothing. When no laid-out video tile has a
// picture in the layer yet (for example, switching back to the Streams tab), the stage lies under
// a cover in the canvas's colour until the layer has every picture, and then the window is drawn
// again without it. When another video tile is already showing a picture (for example, unhiding
// the thumbnail strip while the main stream plays), we keep polling so newly shown tiles redraw as
// soon as their pictures return without flashing a cover over the live stage.

use std::time::{Duration, Instant};

use gpui::{Context, Entity, Task, Window, div, prelude::*};
use pylon_call_api::TileKey;
use pylon_client_state::{ClientModel, TileVisualState};
use pylon_ui::theme;
use pylon_video_layer::TileId;

use crate::{app::ClientApp, views::stage::StageView};

/// How often the layer is asked while the cover lies there, and after that.
const SOON: Duration = Duration::from_millis(4);
const LATER: Duration = Duration::from_millis(50);
/// A picture that takes longer is not one that was kept: the stage shows what it has.
const COVER_LIMIT: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PicturesReady {
    /// Every laid-out video tile that had a picture before has one in the layer now.
    Ready,
    /// At least one laid-out video tile already has a picture, while another newly shown one is
    /// still waiting for the layer to restore its picture.
    Partial,
    /// None of the laid-out video tiles have a picture in the layer yet.
    NoneReady,
}

#[derive(Clone, Copy, Debug)]
struct Waiting {
    since: Instant,
    /// Whether the stage is covered while waiting (only when no video tile had a picture yet).
    cover: bool,
}

fn pictures_ready_with(
    model: &ClientModel,
    now: Instant,
    tile_id_for: impl Fn(&TileKey) -> Option<TileId>,
    content_size_of: impl Fn(TileId) -> Option<(u32, u32)>,
) -> PicturesReady {
    let laid_out = model.laid_out();
    let mut has_picture = false;
    let mut lacks_picture = false;
    for tile in model.stage_tiles(now) {
        if !laid_out.contains(&tile.key) {
            continue;
        }
        if !matches!(
            tile.visual,
            TileVisualState::Playing | TileVisualState::Paused
        ) {
            continue;
        }
        let Some(id) = tile_id_for(&tile.key) else {
            continue;
        };
        if content_size_of(id).is_some() {
            has_picture = true;
        } else if model.host.video.sizes.contains_key(&tile.key) {
            lacks_picture = true;
        }
    }
    if !lacks_picture {
        PicturesReady::Ready
    } else if has_picture {
        PicturesReady::Partial
    } else {
        PicturesReady::NoneReady
    }
}

#[cfg(test)]
type ContentSizeProbe = std::rc::Rc<dyn Fn(TileId) -> Option<(u32, u32)>>;

pub struct StageMount {
    app: Entity<ClientApp>,
    stage: Entity<StageView>,
    /// Since when a laid-out video tile that had a picture has none in the layer.
    waiting: Option<Waiting>,
    asking: Option<Task<()>>,
    #[cfg(test)]
    test_content_size: Option<ContentSizeProbe>,
}

impl StageMount {
    pub fn new(app: Entity<ClientApp>, stage: Entity<StageView>) -> Self {
        Self {
            app,
            stage,
            waiting: None,
            asking: None,
            #[cfg(test)]
            test_content_size: None,
        }
    }

    #[cfg(test)]
    fn with_content_size_probe(
        app: Entity<ClientApp>,
        stage: Entity<StageView>,
        probe: ContentSizeProbe,
    ) -> Self {
        Self {
            app,
            stage,
            waiting: None,
            asking: None,
            test_content_size: Some(probe),
        }
    }

    /// Whether laid-out video tiles that had pictures before have them in the layer now.
    fn pictures_ready(&self, cx: &gpui::App) -> PicturesReady {
        let app = self.app.read(cx);
        #[cfg(test)]
        if let Some(probe) = &self.test_content_size {
            return pictures_ready_with(
                app.model(),
                Instant::now(),
                |tile| app.tile_id_for(tile),
                |id| probe(id),
            );
        }
        let Some(layer) = app.layer() else {
            return PicturesReady::Ready;
        };
        pictures_ready_with(
            app.model(),
            Instant::now(),
            |tile| app.tile_id_for(tile),
            |id| layer.tile_content_size(id),
        )
    }

    /// Asks the layer until it has every picture, and has the stage drawn when that changes what
    /// is seen.
    fn ask(&mut self, since: Instant, mut cover: bool, cx: &mut Context<Self>) {
        self.asking = Some(cx.spawn(async move |this, cx| {
            let mut fast = true;
            loop {
                let pause = if fast { SOON } else { LATER };
                cx.background_executor().timer(pause).await;
                let done = this.update(cx, |this, cx| {
                    if this.pictures_ready(cx) == PicturesReady::Ready {
                        this.waiting = None;
                        this.asking = None;
                        cx.notify();
                        return true;
                    }
                    if fast && since.elapsed() >= COVER_LIMIT {
                        fast = false;
                        if cover {
                            cover = false;
                            cx.notify();
                        }
                    }
                    false
                });
                if done.unwrap_or(true) {
                    return;
                }
            }
        }));
    }
}

impl Render for StageMount {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.pictures_ready(cx) {
            PicturesReady::Ready => {
                self.waiting = None;
                self.asking = None;
            }
            readiness => {
                let needs_start = match self.waiting {
                    None => true,
                    Some(w) => !w.cover && readiness == PicturesReady::NoneReady,
                };
                if needs_start {
                    let now = Instant::now();
                    let cover = readiness == PicturesReady::NoneReady;
                    self.waiting = Some(Waiting { since: now, cover });
                    self.ask(now, cover, cx);
                }
            }
        }
        let covered = self
            .waiting
            .is_some_and(|w| w.cover && w.since.elapsed() < COVER_LIMIT);
        div()
            .relative()
            .size_full()
            .child(self.stage.clone())
            .when(covered, |el| {
                el.child(
                    div()
                        .debug_selector(|| "stage-cover".to_string())
                        .absolute()
                        .inset_0()
                        .bg(theme::canvas()),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, collections::BTreeSet, rc::Rc};

    use gpui::{TestAppContext, px, size};
    use pylon_call_api::{ClientEvent, RemoteVideo, ShareState, SinkId, VideoSource, WatchState};
    use pylon_client_state::{Action, HostChange, TabAction};
    use pylon_ui::motion::{MotionSwitches, set_motion};

    use super::*;
    use crate::views::test_window::{
        ANA, GENERAL, ME, MIA, TestWindow, chat, connected, id_of, join, open, screen_of, watch,
    };

    const fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    fn frame(later: u64, w: &mut TestWindow<'_>) -> bool {
        w.cx.executor().advance_clock(ms(later));
        let asked = w.cx.update(|window, cx| window.simulate_next_frame(cx));
        w.cx.run_until_parked();
        asked > 0
    }

    /// The chat of a call in front, with mia's screen on the stage behind it.
    fn beside_a_call(on: bool, cx: &mut TestAppContext) -> TestWindow<'_> {
        let switches = MotionSwitches {
            enabled: on,
            ..MotionSwitches::ALL_ON
        };
        cx.update(|cx| set_motion(switches, cx));
        let mut model = connected();
        join(&mut model, GENERAL);
        watch(&mut model, &[MIA]);
        let mut w = open(model, cx);
        w.tab(TabAction::OpenChat(id_of(GENERAL)));
        assert_eq!(w.fronts(), [chat(GENERAL)]);
        frame(1000, &mut w);
        frame(16, &mut w);
        w
    }

    #[gpui::test]
    fn switching_to_streams_tab_shows_stage_immediately_without_fade_veil(cx: &mut TestAppContext) {
        let tile = format!("stage-tile-{MIA}-screen");
        let mut still = beside_a_call(false, cx);
        still.act(Action::SelectStage);
        let place = still.bounds(&tile).expect("the tile");
        assert!(!still.shows("stage-cover"));
        drop(still);

        let mut w = beside_a_call(true, cx);
        assert!(!w.shows("stage-cover"));
        w.act(Action::SelectStage);
        assert!(
            !w.shows("stage-cover"),
            "switching to Streams tab must not hide live video behind a fade veil"
        );
        assert_eq!(w.bounds(&tile), Some(place));
        assert!(!frame(16, &mut w), "nobody asks for a fade animation frame");
    }

    #[test]
    fn unwatched_dock_tile_never_reports_lacking_a_picture() {
        let mut model = connected();
        join(&mut model, GENERAL);
        watch(&mut model, &[MIA, ANA]);
        let now = Instant::now();
        // Simulate stopping watching ANA (and even a stale picture size entry).
        let _ = model.event(
            ClientEvent::Video(vec![
                RemoteVideo {
                    tile: screen_of(MIA),
                    stream: None,
                    paused: false,
                    watch: WatchState::Yes,
                    sink: Some(SinkId(MIA)),
                    codec: Some("H264".into()),
                },
                RemoteVideo {
                    tile: screen_of(ANA),
                    stream: None,
                    paused: false,
                    watch: WatchState::No,
                    sink: None,
                    codec: None,
                },
            ]),
            now,
        );
        // Even if a stale size remained in host.video.sizes (for example, hiding self-preview),
        // an unwatched tile in the strip does not mount a video hole and must not trigger cover.
        let _ = model.host(HostChange::PictureSize(screen_of(ANA), (1920, 1080)), now);

        let id_of_tile = |tile: &TileKey| tile.client.as_str().parse().ok().map(TileId);
        let readiness = pictures_ready_with(&model, now, id_of_tile, |id| {
            (id == TileId(MIA)).then_some((1920, 1080))
        });
        assert_eq!(readiness, PicturesReady::Ready);
    }

    #[test]
    fn hidden_self_preview_in_dock_never_reports_lacking_a_picture() {
        let mut model = connected();
        join(&mut model, GENERAL);
        watch(&mut model, &[MIA]);
        let now = Instant::now();
        let _ = model.event(
            ClientEvent::Share(ShareState::Live {
                paused: false,
                options: None,
                preview: Some(SinkId(99)),
                codec: "H264".into(),
                hardware: true,
                width: 1920,
                height: 1080,
            }),
            now,
        );
        let own = TileKey {
            client: ME.into(),
            source: VideoSource::Screen,
        };
        let _ = model.host(HostChange::PictureSize(own.clone(), (1920, 1080)), now);
        let _ = model.act(
            Action::WatchTile {
                tile: own,
                on: false,
            },
            now,
        );

        let id_of_tile = |tile: &TileKey| tile.client.as_str().parse().ok().map(TileId);
        let readiness = pictures_ready_with(&model, now, id_of_tile, |id| {
            (id == TileId(MIA)).then_some((1920, 1080))
        });
        assert_eq!(readiness, PicturesReady::Ready);
    }

    #[gpui::test]
    fn stopping_watch_and_unhiding_dock_do_not_flash_stage_cover(cx: &mut TestAppContext) {
        cx.update(|cx| set_motion(MotionSwitches::ALL_ON, cx));
        let mut model = connected();
        join(&mut model, GENERAL);
        watch(&mut model, &[MIA, ANA]);
        let live_pictures: Rc<RefCell<BTreeSet<TileId>>> = Rc::new(RefCell::new(BTreeSet::new()));
        let probe_set = Rc::clone(&live_pictures);
        let probe: Rc<dyn Fn(TileId) -> Option<(u32, u32)>> =
            Rc::new(move |id| probe_set.borrow().contains(&id).then_some((1920, 1080)));

        let mut app_entity = None;
        let (mount, vcx) = cx.add_window_view(|_, cx| {
            let _ = pylon_ui::init(cx);
            let app = cx.new(|cx| ClientApp::new_for_test(model, cx));
            app_entity = Some(app.clone());
            let stage = cx.new(|cx| StageView::new(app.clone(), cx));
            StageMount::with_content_size_probe(app, stage, probe)
        });
        let app = app_entity.expect("app created");
        vcx.simulate_resize(size(px(1200.0), px(800.0)));
        app.update(vcx, |app, cx| app.act(Action::SelectStage, cx));

        let mia_id = app.read_with(vcx, |app, _| app.tile_id_for(&screen_of(MIA)).unwrap());
        let ana_id = app.read_with(vcx, |app, _| app.tile_id_for(&screen_of(ANA)).unwrap());
        live_pictures.borrow_mut().insert(mia_id);
        live_pictures.borrow_mut().insert(ana_id);
        mount.update(vcx, |_, cx| cx.notify());
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("stage-cover").is_none());

        // 1. Focus MIA, hide dock (ANA hidden in layer -> loses picture), then unhide dock.
        app.update(vcx, |app, cx| {
            app.act(Action::FocusTile(screen_of(MIA)), cx)
        });
        app.update(vcx, |app, cx| app.act(Action::ToggleStripCollapsed, cx));
        live_pictures.borrow_mut().remove(&ana_id);
        mount.update(vcx, |_, cx| cx.notify());
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("stage-cover").is_none());

        // Unhide dock while ANA has not yet restored its picture in the video layer:
        // MIA is already live, so stage-cover must NOT flash over the stage, while StageMount
        // still polls until ANA's picture returns.
        app.update(vcx, |app, cx| app.act(Action::ToggleStripCollapsed, cx));
        mount.update(vcx, |_, cx| cx.notify());
        vcx.run_until_parked();
        assert!(
            vcx.debug_bounds("stage-cover").is_none(),
            "unhiding dock while main stream plays must not flash stage-cover"
        );
        assert!(
            mount.read_with(vcx, |m, _| m.waiting.is_some()),
            "StageMount must still poll until the unhidden dock tile restores its picture"
        );

        // Once ANA's picture returns in the layer, polling completes.
        live_pictures.borrow_mut().insert(ana_id);
        vcx.executor().advance_clock(SOON);
        vcx.run_until_parked();
        assert!(mount.read_with(vcx, |m, _| m.waiting.is_none()));

        // 2. Return to grid (watching MIA + ANA), then stop watching ANA -> ANA moves to dock.
        app.update(vcx, |app, cx| app.act(Action::UnfocusTile, cx));
        live_pictures.borrow_mut().remove(&ana_id);
        app.update(vcx, |app, cx| {
            app.hear_core_for_test(
                ClientEvent::Video(vec![
                    RemoteVideo {
                        tile: screen_of(MIA),
                        stream: None,
                        paused: false,
                        watch: WatchState::Yes,
                        sink: Some(SinkId(MIA)),
                        codec: Some("H264".into()),
                    },
                    RemoteVideo {
                        tile: screen_of(ANA),
                        stream: None,
                        paused: false,
                        watch: WatchState::No,
                        sink: None,
                        codec: None,
                    },
                ]),
                cx,
            );
        });
        mount.update(vcx, |_, cx| cx.notify());
        vcx.run_until_parked();
        assert!(
            vcx.debug_bounds("stage-cover").is_none(),
            "stopping watch on a stream must not flash stage-cover"
        );
        assert!(mount.read_with(vcx, |m, _| m.waiting.is_none()));

        // 3. When NO laid-out video tile has a picture yet (e.g. returning to Streams tab),
        // stage-cover still protects against a full-stage black flash until pictures arrive.
        live_pictures.borrow_mut().remove(&mia_id);
        mount.update(vcx, |_, cx| cx.notify());
        vcx.run_until_parked();
        assert!(
            vcx.debug_bounds("stage-cover").is_some(),
            "stage-cover should still show when no laid-out video tile has a picture yet"
        );
        live_pictures.borrow_mut().insert(mia_id);
        vcx.executor().advance_clock(SOON);
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("stage-cover").is_none());
    }
}
