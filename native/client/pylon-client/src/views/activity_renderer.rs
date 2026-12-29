//! Decoupled renderer registry for activities mounted inside `ActivityView::slot()`.
//!
//! Native GPUI activity renderers can be registered ahead of the web-bundle fallback one activity
//! at a time without modifying tabs, pop-out windows, fullscreen, or `RoomController`.

use std::sync::Arc;

use gpui::{AnyElement, App, Global, Window, div, prelude::*};
use pylon_activities_api::RoomId;
use pylon_activities_bundles::bundle;
use pylon_client_state::activities::HostWindow;

use crate::views::connection::ViewApp;

/// Renders one activity inside `ActivityView::slot()`, independent of tabs, pop-out windows,
/// fullscreen chrome, and room transport.
pub(crate) trait ActivityRenderer: Send + Sync {
    /// Whether this renderer handles `activity_id`.
    fn supports(&self, activity_id: &str) -> bool;

    /// Renders the activity's body inside `ActivityView::slot()`.
    fn render(
        &self,
        app: &ViewApp,
        room: &RoomId,
        host: HostWindow,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement;

    /// Whether this renderer is the built-in web-bundle fallback rather than a native GPUI view.
    fn is_web_fallback(&self) -> bool {
        false
    }
}

/// Ordered registry of activity renderers. Native GPUI renderers registered first take precedence
/// over the web-bundle fallback registered last.
pub(crate) struct ActivityRendererRegistry {
    renderers: Vec<Arc<dyn ActivityRenderer>>,
}

impl Global for ActivityRendererRegistry {}

impl ActivityRendererRegistry {
    /// Creates an empty registry.
    pub(crate) fn empty() -> Self {
        Self {
            renderers: Vec::new(),
        }
    }

    /// Creates the default registry with the CEF web-bundle renderer registered as the fallback.
    pub(crate) fn with_web_fallback() -> Self {
        let mut registry = Self::empty();
        registry.register_fallback(Arc::new(WebBundleActivityRenderer));
        registry
    }

    /// Registers a native GPUI activity renderer ahead of all previously registered renderers
    /// (including the web-bundle fallback).
    #[allow(dead_code)] // Extension seam for native GPUI activity renderers.
    pub(crate) fn register_native(&mut self, renderer: Arc<dyn ActivityRenderer>) {
        self.renderers.insert(0, renderer);
    }

    /// Appends a fallback renderer checked after all previously registered renderers.
    pub(crate) fn register_fallback(&mut self, renderer: Arc<dyn ActivityRenderer>) {
        self.renderers.push(renderer);
    }

    /// Whether any registered renderer supports `activity_id`.
    pub(crate) fn supports(&self, activity_id: &str) -> bool {
        self.renderers.iter().any(|r| r.supports(activity_id))
    }

    /// Whether `activity_id` is handled by a native renderer rather than the web-bundle fallback.
    pub(crate) fn is_handled_natively(&self, activity_id: &str) -> bool {
        for renderer in &self.renderers {
            if renderer.supports(activity_id) {
                return !renderer.is_web_fallback();
            }
        }
        false
    }

    /// Returns the first matching renderer for `activity_id` so callers can drop the borrow on
    /// `App` before invoking `ActivityRenderer::render` with `&mut App`.
    pub(crate) fn renderer_for(&self, activity_id: &str) -> Option<Arc<dyn ActivityRenderer>> {
        self.renderers
            .iter()
            .find(|r| r.supports(activity_id))
            .cloned()
    }

    /// Renders `activity_id` through the first matching renderer in priority order.
    #[cfg(test)]
    pub(crate) fn render(
        &self,
        activity_id: &str,
        app: &ViewApp,
        room: &RoomId,
        host: HostWindow,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        let renderer = self.renderer_for(activity_id)?;
        Some(renderer.render(app, room, host, window, cx))
    }
}

/// Fallback renderer backed by `pylon-web-host` for all bundled HTML/JS/CSS activities.
pub(crate) struct WebBundleActivityRenderer;

impl ActivityRenderer for WebBundleActivityRenderer {
    fn supports(&self, activity_id: &str) -> bool {
        bundle(activity_id).is_some()
    }

    fn is_web_fallback(&self) -> bool {
        true
    }

    fn render(
        &self,
        app: &ViewApp,
        room: &RoomId,
        _host: HostWindow,
        _window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        if let Some(surface_view) = app.activity_surface_view(room, cx) {
            return div()
                .debug_selector(|| "activity-slot".to_string())
                .size_full()
                .child(surface_view)
                .into_any_element();
        }
        // Fixture and unit-test mode without a live web host keeps the bare slot selector intact.
        div()
            .debug_selector(|| "activity-slot".to_string())
            .size_full()
            .into_any_element()
    }
}

/// Returns the app-wide `ActivityRendererRegistry`, lazily installing the default web-fallback
/// registry when none was registered at startup.
pub(crate) fn registry(cx: &App) -> &ActivityRendererRegistry {
    static DEFAULT: std::sync::OnceLock<ActivityRendererRegistry> = std::sync::OnceLock::new();
    cx.try_global::<ActivityRendererRegistry>()
        .unwrap_or_else(|| DEFAULT.get_or_init(ActivityRendererRegistry::with_web_fallback))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    struct CountingRenderer {
        activity: &'static str,
        hits: Arc<AtomicUsize>,
    }

    impl ActivityRenderer for CountingRenderer {
        fn supports(&self, activity_id: &str) -> bool {
            activity_id == self.activity
        }

        fn render(
            &self,
            _app: &ViewApp,
            _room: &RoomId,
            _host: HostWindow,
            _window: &mut Window,
            _cx: &mut App,
        ) -> AnyElement {
            self.hits.fetch_add(1, Ordering::Relaxed);
            div().into_any_element()
        }
    }

    #[test]
    fn web_fallback_supports_bundled_activities_and_rejects_unknown_ones() {
        let reg = ActivityRendererRegistry::with_web_fallback();
        assert!(reg.supports("chess"));
        assert!(reg.supports("whiteboard"));
        assert!(reg.supports("watch_together"));
        assert!(!reg.supports("nonexistent_activity"));
    }

    #[gpui::test]
    fn native_renderer_takes_precedence_over_web_fallback(cx: &mut gpui::TestAppContext) {
        let native_hits = Arc::new(AtomicUsize::new(0));
        let fallback_hits = Arc::new(AtomicUsize::new(0));

        let mut reg = ActivityRendererRegistry::empty();
        reg.register_fallback(Arc::new(CountingRenderer {
            activity: "chess",
            hits: Arc::clone(&fallback_hits),
        }));
        reg.register_native(Arc::new(CountingRenderer {
            activity: "chess",
            hits: Arc::clone(&native_hits),
        }));
        assert!(reg.supports("chess"));
        assert!(!reg.supports("poker"));

        let store = cx.new(|_| crate::views::connection::test_store::TestAppStore::new());
        let view_app = ViewApp::Test(store);
        let room = RoomId::new("r1").unwrap();

        struct DummyView;
        impl gpui::Render for DummyView {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut gpui::Context<Self>,
            ) -> impl IntoElement {
                div()
            }
        }

        let _ = cx.add_window(|window, cx| {
            let rendered = reg.render("chess", &view_app, &room, HostWindow::Main, window, cx);
            assert!(rendered.is_some());
            assert!(
                reg.render("poker", &view_app, &room, HostWindow::Main, window, cx)
                    .is_none()
            );
            DummyView
        });
        assert_eq!(native_hits.load(Ordering::Relaxed), 1);
        assert_eq!(fallback_hits.load(Ordering::Relaxed), 0);
    }
}
