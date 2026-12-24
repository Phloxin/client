// The server's summary: its name, its version, and how long it has been running when the page came to
// the front.
//
// Reads `m.admin.summary`. Asks for it again with `Ask(ServerFacts)` when it could not be had.

use gpui::{Context, Window, div, prelude::*};
use pylon_chat_api::AdminAsk;
use pylon_client_state::{Changed, admin::AdminAction};
use pylon_ui::{Icon, emoji_text};

use super::{
    Scrolled, act, button, head_card, head_name, head_sign, heading, page, placeholder, section,
    summary,
};
use crate::views::connection::ViewApp;

pub(crate) struct ServerSummaryView {
    app: ViewApp,
    scrolled: Scrolled,
}

impl ServerSummaryView {
    pub(crate) fn new(app: ViewApp, cx: &mut Context<Self>) -> Self {
        app.subscribe(cx, |_, changed, cx| {
            if changed.intersects(Changed::ADMIN) {
                cx.notify();
            }
        })
        .detach();
        Self {
            app,
            scrolled: Scrolled::default(),
        }
    }
}

impl Render for ServerSummaryView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let held = self.app.read_model(cx, |m| m.admin.summary.clone());
        let name = held.value.as_ref().map_or("Server", |it| it.name.as_str());
        let content = summary().child(head_card(
            head_sign(Icon::Server).into_any_element(),
            head_name(emoji_text(name.to_owned())).into_any_element(),
        ));
        let content = match (&held.error, &held.value) {
            (Some(error), _) => {
                let app = self.app.clone();
                let again = button(
                    "server-summary-retry".into(),
                    None,
                    "Retry",
                    !held.loading,
                    move |_, cx| act(&app, AdminAction::Ask(AdminAsk::ServerFacts), cx),
                );
                content.child(
                    section()
                        .debug_selector(|| "server-summary-error".to_owned())
                        .gap_3()
                        .child(placeholder(format!("Could not load server info: {error}")))
                        .child(div().flex().child(again)),
                )
            }
            (None, value) => {
                let (version, uptime) = value.as_ref().map_or(("…", "…"), |it| {
                    (it.version.as_str(), it.uptime.as_str())
                });
                let fact = |name: &'static str, title, value: &str| {
                    section()
                        .debug_selector(move || name.to_owned())
                        .child(heading(title))
                        .child(value.to_owned())
                };
                content
                    .child(fact("server-version", "Version", version))
                    .child(fact("server-uptime", "Uptime", uptime))
            }
        };
        let scrolled: fn(&mut Self) -> &mut Scrolled = |view| &mut view.scrolled;
        page("server-summary", &self.scrolled, scrolled, content, cx)
    }
}
