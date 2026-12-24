// The video stage as the window mounts it: in a pane, in a call bar, or alone.
//
// A tile that was hidden is empty in the video layer. Placed again it gets the picture it had last
// back, but only a moment after the frame that placed it, and that frame has already painted the
// whole hole black, as it must where the layer has nothing. So for that moment the stage lies under
// a cover in the canvas's colour, and as soon as the layer has every picture the window is drawn
// again without it. Without this the hole stayed black until something else happened to redraw it.
//
// The same cover, growing thinner, is how the stage fades in when its tab comes to the front. The
// stage itself is never half transparent: its holes show the layer behind the window, and an edge
// that lets something through would be a wrong picture.

use std::time::{Duration, Instant};

use gpui::{Context, Entity, Task, Window, div, prelude::*};
use pylon_ui::{
    motion::{EASE, Moves, moves},
    theme,
};

use crate::{app::ClientApp, views::stage::StageView};

/// How often the layer is asked while the cover lies there, and after that.
const SOON: Duration = Duration::from_millis(4);
const LATER: Duration = Duration::from_millis(50);
/// A picture that takes longer is not one that was kept: the stage shows what it has.
const COVER_LIMIT: Duration = Duration::from_millis(250);
/// How long the stage takes to fade in.
const FADE: Duration = Duration::from_millis(200);

/// How opaque the cover over the stage is, and whether that is about to change by itself. While it
/// waits for pictures it is whole, and the fade begins after that.
fn cover(fade: &mut Option<Fade>, waits: bool, now: Instant) -> (f32, bool) {
    if waits {
        *fade = fade.map(|_| Fade::Due);
        return (1.0, false);
    }
    let since = match *fade {
        None => return (0.0, false),
        Some(Fade::Since(since)) => since,
        Some(Fade::Due) => now,
    };
    let gone = now.saturating_duration_since(since);
    if gone >= FADE {
        *fade = None;
        return (0.0, false);
    }
    *fade = Some(Fade::Since(since));
    (1.0 - EASE.at(gone.as_secs_f32() / FADE.as_secs_f32()), true)
}

pub struct StageMount {
    app: Entity<ClientApp>,
    stage: Entity<StageView>,
    /// Since when a tile that had a picture has none in the layer.
    waiting: Option<Instant>,
    asking: Option<Task<()>>,
    fade: Option<Fade>,
}

/// The stage's way from under the cover.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Fade {
    /// Asked for, and the layer does not have every picture yet.
    Due,
    Since(Instant),
}

impl StageMount {
    pub fn new(app: Entity<ClientApp>, stage: Entity<StageView>) -> Self {
        Self {
            app,
            stage,
            waiting: None,
            asking: None,
            fade: None,
        }
    }

    /// Has the stage fade in, from `now` on or as soon as the layer has every picture.
    pub(crate) fn fade_in(&mut self, now: Instant, cx: &mut Context<Self>) {
        self.fade = Some(if self.lacks_a_picture(cx) {
            Fade::Due
        } else {
            Fade::Since(now)
        });
        cx.notify();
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
        let now = cx.background_executor().now();
        if !moves(Moves::SwitchViews, cx) {
            self.fade = None;
        }
        let (cover, fades) = cover(&mut self.fade, covered, now);
        if fades {
            window.request_animation_frame();
        }
        div()
            .relative()
            .size_full()
            .child(self.stage.clone())
            .when(cover > 0.0, |el| {
                let color = gpui::Hsla::from(theme::canvas()).opacity(cover);
                el.child(
                    div()
                        .debug_selector(|| "stage-cover".to_string())
                        .absolute()
                        .inset_0()
                        .bg(color),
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

    #[test]
    fn the_cover_is_whole_while_pictures_are_waited_for_and_grows_thinner_after() {
        let start = Instant::now();
        // Nobody asked for a fade: there, then gone at once.
        let mut none = None;
        assert_eq!(cover(&mut none, true, start), (1.0, false));
        assert_eq!(cover(&mut none, false, start), (0.0, false));

        let mut fade = Some(Fade::Since(start));
        assert_eq!(cover(&mut fade, true, start + ms(5)), (1.0, false));
        assert_eq!(cover(&mut fade, true, start + ms(240)), (1.0, false));
        let come = start + ms(250);
        assert_eq!(cover(&mut fade, false, come), (1.0, true));
        let (half, moving) = cover(&mut fade, false, come + ms(100));
        assert!(moving && (half - 0.1976).abs() < 0.001, "{half}");
        assert_eq!(cover(&mut fade, false, come + ms(200)), (0.0, false));
        assert_eq!(fade, None);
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
    fn the_stage_stands_whole_in_its_place_under_the_cover_from_the_first_frame(
        cx: &mut TestAppContext,
    ) {
        let tile = format!("stage-tile-{MIA}-screen");
        let mut still = beside_a_call(false, cx);
        still.act(Action::SelectStage);
        let place = still.bounds(&tile).expect("the tile");
        assert!(!still.shows("stage-cover"));
        drop(still);

        let mut w = beside_a_call(true, cx);
        assert!(!w.shows("stage-cover"));
        w.act(Action::SelectStage);
        for _ in 0..4 {
            assert!(w.shows("stage-cover"));
            assert_eq!(w.bounds(&tile), Some(place));
            assert_eq!(w.bounds("stage-cover"), w.bounds("stage-in-pane"));
            assert!(frame(50, &mut w));
        }
        assert!(!w.shows("stage-cover"));
        assert_eq!(w.bounds(&tile), Some(place));
        assert!(!frame(16, &mut w), "uncovered, nobody asks for a frame");
    }
}
