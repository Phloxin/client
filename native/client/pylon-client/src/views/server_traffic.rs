// Who came and went on the server, who was removed, which channels were made and deleted: a tab of
// its own and the home tab of an empty pane. The oldest is at the top, and the list stays at its
// end while entries arrive, unless it was scrolled up.
//
// Mounted by `pane_layout.rs` as the body of a pane whose front tab is the traffic: made when the
// tab comes to the front, dropped when another takes its place.
//
// Reads `m.chat.traffic.entries()`; pictures are `app.avatar_for_client(client)`. Sends nothing.

use std::ops::Range;

use gpui::{
    AnyElement, App, Context, FontWeight, UniformListScrollHandle, Window, div, point, prelude::*,
    px, uniform_list,
};
use pylon_call_api::Presence;
use pylon_client_state::{
    Changed,
    chat::{desk::TrafficEntry, desk::TrafficSubject, layout::PaneId},
};
use pylon_ui::{Avatar, AvatarSize, Icon, emoji_text, theme, widgets::Scrollbar};

use crate::views::{connection::ViewApp, profile::status_disc};

/// The height of an entry with the gap under it. Every one has the same.
const ROW_HEIGHT: f32 = 50.0;
const PICTURE_SIZE: f32 = 32.0;
/// This close to its end the list counts as being there.
const AT_END: f32 = 40.0;

pub struct ServerTrafficView {
    app: ViewApp,
    scroll: UniformListScrollHandle,
    hovered: bool,
    /// The ids of the first and the last entry when the list was last drawn.
    drawn: Option<(u64, u64)>,
}

impl ServerTrafficView {
    pub(crate) fn new(
        app: ViewApp,
        _pane: PaneId,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        app.subscribe(cx, |_, changed, cx| {
            // The people's pictures come with the sidebar's changes, the clock with the settings'.
            let shown = Changed::TRAFFIC | Changed::SIDEBAR | Changed::SETTINGS;
            if changed.intersects(shown) {
                cx.notify();
            }
        })
        .detach();
        Self {
            app,
            scroll: UniformListScrollHandle::new(),
            hovered: false,
            drawn: None,
        }
    }

    /// Keeps the list at its end if it was there, else keeps what is read where it is, also when
    /// the oldest entries were dropped above it.
    fn follow(&mut self, entries: Option<(u64, u64)>) {
        if self.drawn == entries {
            return;
        }
        let (Some((first, _)), Some((first_drawn, _))) = (entries, self.drawn) else {
            self.drawn = entries;
            self.scroll.scroll_to_bottom();
            return;
        };
        self.drawn = entries;
        let list = self.scroll.0.borrow().base_handle.clone();
        let (offset, end) = (list.offset(), list.max_offset());
        if end.y + offset.y < px(AT_END) {
            self.scroll.scroll_to_bottom();
        } else if first > first_drawn {
            let dropped = (first - first_drawn) as f32 * ROW_HEIGHT;
            list.set_offset(point(offset.x, (offset.y + px(dropped)).min(px(0.0))));
        }
    }

    fn render_row(&self, entry: &TrafficEntry, time: String, cx: &App) -> AnyElement {
        let (picture, before) = match &entry.subject {
            TrafficSubject::Member { client, online } => {
                let presence = if *online {
                    Presence::Online
                } else {
                    Presence::Offline
                };
                let picture = div()
                    .relative()
                    .flex_none()
                    .child(
                        Avatar::new(entry.name.clone())
                            .id(gpui::SharedString::from(format!(
                                "traffic-avatar-{}",
                                entry.id
                            )))
                            .image(self.app.avatar_for_client(client, cx))
                            .size(AvatarSize::Custom(PICTURE_SIZE)),
                    )
                    .child(
                        div()
                            .absolute()
                            .right(px(-3.0))
                            .bottom(px(-3.0))
                            .p(px(2.0))
                            .rounded_full()
                            .bg(theme::canvas())
                            .child(status_disc(presence, 9.0, theme::canvas())),
                    );
                (picture, None)
            }
            TrafficSubject::Channel => {
                let picture = div()
                    .size(px(PICTURE_SIZE))
                    .flex_none()
                    .rounded_full()
                    .bg(theme::avatar())
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(Icon::Server.render(px(16.0), theme::text_2()));
                (picture, Some("Channel"))
            }
        };
        let quiet = |text: &'static str| {
            div()
                .flex_none()
                .text_size(px(theme::TEXT_SM))
                .text_color(theme::text_3())
                .child(text)
        };
        let id = entry.id;
        let row = div()
            .id(("traffic-row", id))
            .debug_selector(move || format!("traffic-row-{id}"))
            .size_full()
            .px(px(8.0))
            .rounded(px(theme::RADIUS_MD))
            .hover(|s| s.bg(gpui::Hsla::from(theme::text()).opacity(0.05)))
            .flex()
            .items_center()
            .gap(px(10.0))
            .child(picture)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_baseline()
                    .gap(px(6.0))
                    .children(before.map(quiet))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(theme::TEXT_BASE))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .child(emoji_text(entry.name.clone())),
                    )
                    .child(quiet(entry.action.text())),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(px(theme::TEXT_XS))
                    .font_features(theme::tabular_nums())
                    .text_color(theme::text_muted())
                    .child(time),
            );
        // The list measures an entry without its margin: the gap is inside of it.
        div()
            .w_full()
            .h(px(ROW_HEIGHT))
            .pb(px(2.0))
            .child(row)
            .into_any_element()
    }

    fn render_rows(
        &mut self,
        range: Range<usize>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let rows: Vec<(TrafficEntry, String)> = self.app.read_model(cx, |m| {
            let entries = m.chat.traffic.entries().skip(range.start);
            entries
                .take(range.len())
                .map(|entry| (entry.clone(), m.clock_text(entry.at_ms)))
                .collect()
        });
        rows.into_iter()
            .map(|(entry, time)| self.render_row(&entry, time, cx))
            .collect()
    }

    fn render_empty() -> AnyElement {
        div()
            .debug_selector(|| "traffic-empty".to_owned())
            .size_full()
            .p(px(theme::SPACE_4))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(4.0))
            .text_center()
            .child(Icon::Activity.render(px(28.0), theme::text_3()))
            .child(
                div()
                    .mt(px(6.0))
                    .text_size(px(theme::TEXT_BASE))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text_2())
                    .child("No recent activity"),
            )
            .child(
                div()
                    .max_w(px(320.0))
                    .text_size(px(theme::TEXT_SM))
                    .text_color(theme::text_muted())
                    .child("Member activity and channel changes will show up here."),
            )
            .into_any_element()
    }
}

impl Render for ServerTrafficView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (count, ends) = self.app.read_model(cx, |m| {
            let mut entries = m.chat.traffic.entries();
            let count = entries.len();
            let first = entries.next().map(|entry| entry.id);
            let last = entries.next_back().map(|entry| entry.id).or(first);
            (count, first.zip(last))
        });
        self.follow(ends);
        let content = if count == 0 {
            Self::render_empty()
        } else {
            uniform_list(
                "traffic-list",
                count,
                cx.processor(|this, range: Range<usize>, window, cx| {
                    this.render_rows(range, window, cx)
                }),
            )
            .track_scroll(&self.scroll)
            .size_full()
            .into_any_element()
        };
        let bar = self.scroll.0.borrow().base_handle.clone();
        div()
            .id("server-traffic")
            .debug_selector(|| "server-traffic".to_owned())
            .relative()
            .size_full()
            .min_w_0()
            .min_h_0()
            .bg(theme::ground(theme::Ground::Sheet))
            .overflow_hidden()
            .on_hover(cx.listener(|this, hovered, _, cx| {
                this.hovered = *hovered;
                cx.notify();
            }))
            .child(
                div()
                    .size_full()
                    .px(px(theme::SPACE_3))
                    .py(px(theme::SPACE_2))
                    .child(content),
            )
            .child(Scrollbar::new("traffic-scrollbar", bar).parent_hovered(self.hovered))
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Entity, Pixels, ScrollDelta, ScrollEvent, TestAppContext, VisualTestContext, size};
    use pylon_client_state::chat::desk::TRAFFIC_MAX;

    use super::*;
    use crate::{
        app::ModelChanged,
        views::{
            connection::test_store::TestAppStore,
            test_window::{ME, connected},
        },
    };

    struct Shown<'a> {
        store: Entity<TestAppStore>,
        cx: &'a mut VisualTestContext,
        /// The id of the entry written last.
        last: u64,
    }

    fn show(cx: &mut TestAppContext) -> Shown<'_> {
        let store = cx.new(|_| {
            let mut store = TestAppStore::new();
            store.model = connected();
            store
        });
        let app = ViewApp::Test(store.clone());
        let (_, cx) = cx.add_window_view(|window, cx| {
            let _ = pylon_ui::init(cx);
            ServerTrafficView::new(app, PaneId(1), window, cx)
        });
        cx.simulate_resize(size(px(600.0), px(400.0)));
        cx.run_until_parked();
        Shown { store, cx, last: 0 }
    }

    impl Shown<'_> {
        /// Somebody comes and goes this many times in all.
        fn arrive(&mut self, count: usize) {
            self.store.update(self.cx, |store, cx| {
                let log = &mut store.model.chat.traffic;
                for _ in 0..count {
                    let (was, now) = if self.last.is_multiple_of(2) {
                        (Presence::Offline, Presence::Online)
                    } else {
                        (Presence::Online, Presence::Offline)
                    };
                    log.presence(&7.into(), "rook", was, now, &ME.into(), 1_700_000_000_000);
                    self.last += 1;
                }
                cx.emit(ModelChanged(Changed::TRAFFIC));
            });
            self.cx.run_until_parked();
        }

        /// How far down the window an entry is, if it is drawn.
        fn top_of(&mut self, id: u64) -> Option<Pixels> {
            let name = format!("traffic-row-{id}");
            Some(self.cx.debug_bounds(name.leak())?.top())
        }

        fn wheel(&mut self, up: f32) {
            self.cx.simulate_event(ScrollEvent {
                position: point(px(300.0), px(200.0)),
                delta: ScrollDelta::Pixels(point(px(0.0), px(up))),
                ..Default::default()
            });
            self.cx.run_until_parked();
        }
    }

    #[gpui::test]
    fn without_entries_the_page_says_so(cx: &mut TestAppContext) {
        let mut s = show(cx);
        assert!(s.cx.debug_bounds("traffic-empty").is_some());
        s.arrive(1);
        assert!(s.cx.debug_bounds("traffic-empty").is_none());
        // One entry stands at the top.
        assert_eq!(s.top_of(1), Some(px(theme::SPACE_2)));
    }

    #[gpui::test]
    fn the_list_stays_at_its_end_while_entries_arrive(cx: &mut TestAppContext) {
        let mut s = show(cx);
        s.arrive(30);
        let at_end = s.top_of(30).expect("the newest is in view");
        assert!(at_end > s.top_of(29).unwrap(), "the oldest is on top");
        s.arrive(1);
        assert_eq!(s.top_of(31), Some(at_end));
        // A little above the end still counts as there.
        s.wheel(20.0);
        s.arrive(1);
        assert_eq!(s.top_of(32), Some(at_end));
    }

    #[gpui::test]
    fn scrolled_up_the_list_stays_where_it_is_read(cx: &mut TestAppContext) {
        let mut s = show(cx);
        s.arrive(40);
        s.wheel(700.0);
        let read = s.top_of(25).expect("an older entry is in view");
        s.arrive(3);
        assert_eq!(s.top_of(25), Some(read));
        assert_eq!(s.top_of(43), None);
        // Back at the end it follows again.
        s.wheel(-5000.0);
        let at_end = s.top_of(43).unwrap();
        s.arrive(1);
        assert_eq!(s.top_of(44), Some(at_end));
    }

    #[gpui::test]
    fn entries_dropped_at_the_top_do_not_move_what_is_read(cx: &mut TestAppContext) {
        let mut s = show(cx);
        s.arrive(TRAFFIC_MAX);
        s.wheel(5000.0);
        let first = s.last - 105;
        let read = s.top_of(first).expect("an older entry is in view");
        s.arrive(4);
        assert_eq!(s.top_of(first), Some(read));
    }
}
