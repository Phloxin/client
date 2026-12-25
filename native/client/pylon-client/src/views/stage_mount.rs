// The video stage as the window mounts it: in a pane, in a call bar, or alone.
//
// A tile that was hidden is empty in the video layer. Placed again it gets the picture it had last
// back, but only a moment after the frame that placed it, and that frame has already painted the
// whole hole black, as it must where the layer has nothing. So for that moment the stage lies under
// a cover in the canvas's colour, and as soon as the layer has every picture the window is drawn
// again without it. Without this the hole stayed black until something else happened to redraw it.

use std::time::{Duration, Instant};

use gpui::{Context, Entity, Task, Window, div, prelude::*};
use pylon_ui::theme;

use crate::{app::ClientApp, views::stage::StageView};

/// How often the layer is asked while the cover lies there, and after that.
const SOON: Duration = Duration::from_millis(4);
const LATER: Duration = Duration::from_millis(50);
/// A picture that takes longer is not one that was kept: the stage shows what it has.
const COVER_LIMIT: Duration = Duration::from_millis(250);

pub struct StageMount {
    app: Entity<ClientApp>,
    stage: Entity<StageView>,
    /// Since when a tile that had a picture has none in the layer.
    waiting: Option<Instant>,
    asking: Option<Task<()>>,
}

impl StageMount {
    pub fn new(app: Entity<ClientApp>, stage: Entity<StageView>) -> Self {
        Self {
            app,
            stage,
            waiting: None,
            asking: None,
        }
    }

    /// Whether a tile on the stage had a picture before and the layer shows none in it now.
    fn lacks_a_picture(&self, cx: &gpui::App) -> bool {
        let app = self.app.read(cx);
        let Some(layer) = app.layer() else {
            return false;
        };
        let m = app.model();
        m.laid_out().iter().any(|tile| {
            m.host.video.sizes.contains_key(tile)
                && app
                    .tile_id_for(tile)
                    .is_some_and(|id| layer.tile_content_size(id).is_none())
        })
    }

    /// Asks the layer until it has every picture, and has the stage drawn when that changes what
    /// is seen.
    fn ask(&mut self, since: Instant, cx: &mut Context<Self>) {
        self.asking = Some(cx.spawn(async move |this, cx| {
            let mut covered = true;
            loop {
                let pause = if covered { SOON } else { LATER };
                cx.background_executor().timer(pause).await;
                let done = this.update(cx, |this, cx| {
                    if !this.lacks_a_picture(cx) {
                        this.waiting = None;
                        this.asking = None;
                        cx.notify();
                        return true;
                    }
                    if covered && since.elapsed() >= COVER_LIMIT {
                        covered = false;
                        cx.notify();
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
        if !self.lacks_a_picture(cx) {
            self.waiting = None;
            self.asking = None;
        } else if self.waiting.is_none() {
            let now = Instant::now();
            self.waiting = Some(now);
            self.ask(now, cx);
        }
        let covered = self
            .waiting
            .is_some_and(|since| since.elapsed() < COVER_LIMIT);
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
    use gpui::TestAppContext;
    use pylon_client_state::{Action, TabAction};
    use pylon_ui::motion::{MotionSwitches, set_motion};

    use super::*;
    use crate::views::test_window::{
        GENERAL, MIA, TestWindow, chat, connected, id_of, join, open, watch,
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
}
