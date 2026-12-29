// Windows notifications are GPUI's own calls on the application (`set_app_identity`,
// `show_system_notification` with the key as the tag, `dismiss_system_notification`,
// `on_system_notification_response`), made on the main thread by whoever holds the application.
// Its toasts are silent already. So nothing is shown from here, and `Available(false)` says so.

use std::sync::Arc;

use super::{NotShown, NotificationEvent, NotificationRequest};

pub(super) struct Notifications {
    tell: Arc<dyn Fn(NotificationEvent) + Send + Sync>,
}

impl Notifications {
    pub(super) fn start(tell: Arc<dyn Fn(NotificationEvent) + Send + Sync>) -> Self {
        tell(NotificationEvent::Available(false));
        Self { tell }
    }

    pub(super) fn show(&self, request: NotificationRequest) {
        (self.tell)(NotificationEvent::NotShown {
            key: request.key,
            why: NotShown::Unavailable,
        });
    }

    pub(super) fn close(&self, _key: &str) {}

    pub(super) fn close_all(&self) {}
}
