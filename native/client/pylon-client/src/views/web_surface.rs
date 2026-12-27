//! GPUI view mounting one offscreen CEF `Surface` inside `ActivityView::slot()` or `player::slot()`.
//!
//! Owned by `WebRuntime` on `ClientApp` (keyed by `RoomId` or `PlayerId`) so moving an activity or
//! video between tab, fullscreen, and pop-out window reuses the same live surface and focus handle
//! with zero reload.

use std::{ops::Range, sync::Arc};

use gpui::{
    AnyWindowHandle, App, Bounds, ClipboardItem, Context, Corners, CursorStyle,
    ElementInputHandler, Entity, EntityInputHandler, FocusHandle, Focusable, FontWeight,
    KeyDownEvent, KeyUpEvent, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point,
    RenderImage, ScrollEvent, Size, UTF16Selection, WeakEntity, Window, canvas, div, point,
    prelude::*, px, size,
};
use pylon_ui::{
    Icon, icon, theme,
    widgets::{Button, ButtonSize, ButtonVariant},
};
use pylon_web_host::{
    Button as WebButton, Buttons, CannotStart, ClipboardRequest, Composition, Cursor, Pointer,
    PointerAction, PointerKind, Rect, Stopped, Surface, Wheel,
};

use crate::app::{
    ClientApp,
    web::{
        SurfaceKey,
        input::{
            button_from_gpui, button_is_down, buttons_with, cursor_to_gpui, key_from_gpui,
            modifiers_from_gpui, scroll_delta_from_gpui,
        },
        visibility::TrackedFrame,
    },
};

/// Current lifecycle status displayed by `WebSurfaceView`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SurfaceStatus {
    Running,
    Stopped(Stopped),
    CannotStart(CannotStart),
    OpenFailed(String),
    VideoError(Option<i64>),
}

impl SurfaceStatus {
    pub(crate) fn is_running(&self) -> bool {
        matches!(self, Self::Running)
    }
}

/// GPUI view presenting one live `Surface`, forwarding pointer/wheel/key/IME/clipboard input, and
/// showing crash or startup recovery overlays when the surface cannot run.
pub(crate) struct WebSurfaceView {
    app: WeakEntity<ClientApp>,
    key: SurfaceKey,
    /// Present while the surface is live; `None` while stopped or failed.
    surface: Option<Arc<Surface>>,
    status: SurfaceStatus,
    /// Latest BGRA frame along with every window whose GPU atlas painted it.
    frame: Option<TrackedFrame<AnyWindowHandle, Arc<RenderImage>>>,
    cursor: CursorStyle,
    tooltip: Option<String>,
    text_field_focused: bool,
    composing_rects: Vec<Rect>,
    marked_text: Option<String>,
    /// Last CSS bounds painted, in window coordinates.
    bounds: Option<Bounds<Pixels>>,
    /// Pointer position relative to `bounds.origin` in CSS pixels, for tooltip placement.
    pointer_pos: Option<Point<Pixels>>,
    buttons: Buttons,
    last_focused: Option<bool>,
    focus_handle: FocusHandle,
    /// Optional YouTube video id so error states can offer "Open in browser".
    youtube_video_id: Option<String>,
}

impl WebSurfaceView {
    pub(crate) fn new(
        app: WeakEntity<ClientApp>,
        key: SurfaceKey,
        surface: Option<Arc<Surface>>,
        status: SurfaceStatus,
        youtube_video_id: Option<String>,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        Self {
            app,
            key,
            surface,
            status,
            frame: None,
            cursor: CursorStyle::Arrow,
            tooltip: None,
            text_field_focused: false,
            composing_rects: Vec::new(),
            marked_text: None,
            bounds: None,
            pointer_pos: None,
            buttons: Buttons::default(),
            last_focused: None,
            focus_handle,
            youtube_video_id,
        }
    }

    pub(crate) fn set_surface(
        &mut self,
        surface: Option<Arc<Surface>>,
        status: SurfaceStatus,
        cx: &mut Context<Self>,
    ) -> Option<TrackedFrame<AnyWindowHandle, Arc<RenderImage>>> {
        self.surface = surface;
        self.status = status;
        self.cursor = CursorStyle::Arrow;
        self.tooltip = None;
        self.text_field_focused = false;
        self.composing_rects.clear();
        self.marked_text = None;
        self.buttons = Buttons::default();
        self.last_focused = None;
        let old = self.frame.take();
        cx.notify();
        old
    }

    /// Synchronously releases this view's `Arc<Surface>` reference and returns any held frame so
    /// the underlying surface and its audio slot are freed immediately on removal or reload.
    pub(crate) fn detach_surface(
        &mut self,
    ) -> Option<TrackedFrame<AnyWindowHandle, Arc<RenderImage>>> {
        self.surface = None;
        self.last_focused = None;
        self.buttons = Buttons::default();
        self.frame.take()
    }

    pub(crate) fn set_status(&mut self, status: SurfaceStatus, cx: &mut Context<Self>) {
        if !status.is_running() && !matches!(status, SurfaceStatus::VideoError(_)) {
            self.surface = None;
            self.last_focused = None;
        }
        self.status = status;
        cx.notify();
    }

    /// Replaces the displayed frame and returns the previous frame so `WebRuntime` can drop its
    /// GPU texture on every window that painted it.
    pub(crate) fn replace_frame(
        &mut self,
        image: Arc<RenderImage>,
        cx: &mut Context<Self>,
    ) -> Option<TrackedFrame<AnyWindowHandle, Arc<RenderImage>>> {
        let old = self.frame.replace(TrackedFrame::new(image));
        cx.notify();
        old
    }

    pub(crate) fn set_cursor(&mut self, cursor: Cursor, cx: &mut Context<Self>) {
        let next = cursor_to_gpui(cursor);
        if self.cursor != next {
            self.cursor = next;
            cx.notify();
        }
    }

    pub(crate) fn set_tooltip(&mut self, tooltip: Option<String>, cx: &mut Context<Self>) {
        let next = tooltip.filter(|t| !t.trim().is_empty());
        if self.tooltip != next {
            self.tooltip = next;
            cx.notify();
        }
    }

    pub(crate) fn set_text_field(&mut self, focused: bool, cx: &mut Context<Self>) {
        if self.text_field_focused != focused {
            self.text_field_focused = focused;
            if !focused {
                self.marked_text = None;
                self.composing_rects.clear();
            }
            cx.notify();
        }
    }

    pub(crate) fn set_composing(&mut self, rects: Vec<Rect>) {
        self.composing_rects = rects;
    }

    fn sync_focused(&mut self, focused: bool) {
        if self.last_focused != Some(focused)
            && let Some(surface) = self.surface.as_ref()
        {
            surface.set_focused(focused);
            self.last_focused = Some(focused);
        }
    }

    fn local_coords(&self, position: Point<Pixels>) -> (f32, f32) {
        let origin = self.bounds.map(|b| b.origin).unwrap_or_default();
        (
            f32::from(position.x - origin.x),
            f32::from(position.y - origin.y),
        )
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);
        if self.surface.is_none() {
            return;
        }
        let Some(button) = button_from_gpui(event.button) else {
            return;
        };
        self.buttons = buttons_with(self.buttons, button, true);
        let (x, y) = self.local_coords(event.position);
        let clicks = event.click_count.clamp(1, u8::MAX as usize) as u8;
        self.sync_focused(true);
        if let Some(surface) = self.surface.as_ref() {
            surface.pointer(Pointer {
                kind: PointerKind::Mouse,
                action: PointerAction::Down { button, clicks },
                x,
                y,
                buttons: self.buttons,
                modifiers: modifiers_from_gpui(event.modifiers),
                pressure: None,
            });
        }
        cx.stop_propagation();
    }

    fn on_mouse_up(&mut self, event: &MouseUpEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(button) = button_from_gpui(event.button) else {
            return;
        };
        self.buttons = buttons_with(self.buttons, button, false);
        let Some(surface) = self.surface.as_ref() else {
            return;
        };
        let (x, y) = self.local_coords(event.position);
        let clicks = event.click_count.clamp(1, u8::MAX as usize) as u8;
        surface.pointer(Pointer {
            kind: PointerKind::Mouse,
            action: PointerAction::Up { button, clicks },
            x,
            y,
            buttons: self.buttons,
            modifiers: modifiers_from_gpui(event.modifiers),
            pressure: None,
        });
        cx.stop_propagation();
    }

    /// Releases a button that started dragging inside this surface when the mouse-up lands outside
    /// its bounds, without consuming clicks that belong to other UI controls.
    fn on_mouse_up_out(
        &mut self,
        event: &MouseUpEvent,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        let Some(button) = button_from_gpui(event.button) else {
            return;
        };
        if !button_is_down(self.buttons, button) {
            return;
        }
        self.buttons = buttons_with(self.buttons, button, false);
        if let Some(surface) = self.surface.as_ref() {
            let (x, y) = self.local_coords(event.position);
            let clicks = event.click_count.clamp(1, u8::MAX as usize) as u8;
            surface.pointer(Pointer {
                kind: PointerKind::Mouse,
                action: PointerAction::Up { button, clicks },
                x,
                y,
                buttons: self.buttons,
                modifiers: modifiers_from_gpui(event.modifiers),
                pressure: None,
            });
        }
    }

    /// Forwards pointer motion WITHOUT calling `cx.stop_propagation()` so `ActivityView` and
    /// `PlayerView` floating controls continue detecting movement around the slot.
    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (x, y) = self.local_coords(event.position);
        self.pointer_pos = Some(point(px(x), px(y)));
        let modifiers = modifiers_from_gpui(event.modifiers);
        // If a button was released outside the OS window entirely, GPUI never fires mouse-up and
        // reports `pressed_button: None` on the next move. Release any stuck buttons first.
        if event.pressed_button.is_none() {
            for button in [
                WebButton::Left,
                WebButton::Middle,
                WebButton::Right,
                WebButton::Back,
                WebButton::Forward,
            ] {
                if button_is_down(self.buttons, button) {
                    self.buttons = buttons_with(self.buttons, button, false);
                    if let Some(surface) = self.surface.as_ref() {
                        surface.pointer(Pointer {
                            kind: PointerKind::Mouse,
                            action: PointerAction::Up { button, clicks: 1 },
                            x,
                            y,
                            buttons: self.buttons,
                            modifiers,
                            pressure: None,
                        });
                    }
                }
            }
        }
        if let Some(surface) = self.surface.as_ref() {
            surface.pointer(Pointer {
                kind: PointerKind::Mouse,
                action: PointerAction::Move,
                x,
                y,
                buttons: self.buttons,
                modifiers,
                pressure: None,
            });
        }
        if self.tooltip.is_some() {
            cx.notify();
        }
    }

    fn on_hover(&mut self, hovered: &bool, _window: &mut Window, _cx: &mut Context<Self>) {
        if !*hovered {
            self.pointer_pos = None;
            if let Some(surface) = self.surface.as_ref() {
                surface.pointer(Pointer {
                    kind: PointerKind::Mouse,
                    action: PointerAction::Leave,
                    x: 0.0,
                    y: 0.0,
                    buttons: self.buttons,
                    modifiers: Default::default(),
                    pressure: None,
                });
            }
        }
    }

    fn on_scroll(&mut self, event: &ScrollEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(surface) = self.surface.as_ref() else {
            return;
        };
        let (x, y) = self.local_coords(event.position);
        surface.wheel(Wheel {
            x,
            y,
            delta: scroll_delta_from_gpui(event.delta),
            buttons: self.buttons,
            modifiers: modifiers_from_gpui(event.modifiers),
        });
        cx.stop_propagation();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // Let Escape bubble to RootView only when this surface is mounted in the main window and
        // an activity or video covers it; a non-fullscreen pop-out forwards Escape to the page.
        if event.keystroke.key == "escape" && !event.keystroke.modifiers.modified() {
            let win_handle = window.window_handle();
            let covers_main = self
                .app
                .read_with(cx, |app, _| {
                    app.is_main_window(win_handle) && app.model().activity_covers_window()
                })
                .unwrap_or(false);
            if covers_main {
                return;
            }
        }

        let Some(surface) = self.surface.as_ref() else {
            return;
        };
        // Suppress key_down text only while an active IME composition owns the marked range;
        // calling `stop_propagation()` below prevents Windows `TranslateMessage` / `WM_CHAR` from
        // duplicating normal keystrokes.
        let suppress_text = self.marked_text.is_some();
        let Some(key) = key_from_gpui(
            &event.keystroke,
            true,
            event.is_held,
            suppress_text,
            event.prefer_character_input,
        ) else {
            return;
        };
        if let Some(request) = surface.key(key) {
            match request {
                ClipboardRequest::Write(text) => {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
                ClipboardRequest::Read => {
                    if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                        surface.paste(&text);
                    }
                }
            }
        }
        cx.stop_propagation();
    }

    fn on_key_up(&mut self, event: &KeyUpEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(surface) = self.surface.as_ref() else {
            return;
        };
        let Some(key) = key_from_gpui(&event.keystroke, false, false, false, false) else {
            return;
        };
        let _ = surface.key(key);
        cx.stop_propagation();
    }

    fn render_error_overlay(&self, _cx: &mut Context<Self>) -> gpui::Div {
        let (title, detail, can_reload) =
            status_message(&self.status, self.youtube_video_id.is_some());
        let app_reload = self.app.clone();
        let key_reload = self.key.clone();
        let video_url = self
            .youtube_video_id
            .as_ref()
            .map(|id| format!("https://www.youtube.com/watch?v={id}"));
        let app_browser = self.app.clone();
        let app_close = self.app.clone();
        let key_close = self.key.clone();

        div()
            .debug_selector(|| "web-surface-error".to_string())
            .size_full()
            .p(px(theme::SPACE_4))
            .bg(theme::canvas())
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(theme::SPACE_2))
            .child(icon(Icon::AlertTriangle, px(28.0), theme::warning()))
            .child(
                div()
                    .debug_selector(|| "web-surface-error-title".to_string())
                    .text_center()
                    .text_size(px(theme::TEXT_MD))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child(title),
            )
            .when_some(detail, |el, detail| {
                el.child(
                    div()
                        .max_w(px(420.0))
                        .text_center()
                        .text_size(px(theme::TEXT_SM))
                        .line_height(px(18.0))
                        .text_color(theme::text_2())
                        .child(detail),
                )
            })
            .child(
                div()
                    .mt(px(theme::SPACE_2))
                    .flex()
                    .items_center()
                    .gap(px(theme::SPACE_2))
                    .when(can_reload, |el| {
                        el.child(
                            div()
                                .debug_selector(|| "web-surface-reload".to_string())
                                .child(
                                    Button::new("web-surface-reload-btn", "Reload")
                                        .variant(ButtonVariant::Primary)
                                        .size(ButtonSize::Sm)
                                        .on_click(move |_, cx| {
                                            let key = key_reload.clone();
                                            let _ = app_reload.update(cx, |app, cx| {
                                                app.reload_web_surface(&key, cx);
                                            });
                                        }),
                                ),
                        )
                    })
                    .when_some(video_url, |el, url| {
                        el.child(
                            div()
                                .debug_selector(|| "web-surface-open-browser".to_string())
                                .child(
                                    Button::new("web-surface-browser-btn", "Open in browser")
                                        .icon(Icon::ExternalLink)
                                        .variant(ButtonVariant::Secondary)
                                        .size(ButtonSize::Sm)
                                        .on_click(move |_, cx| {
                                            let _ = app_browser.update(cx, |app, cx| {
                                                app.open_link(&url, cx);
                                            });
                                        }),
                                ),
                        )
                    })
                    .when(matches!(self.key, SurfaceKey::YouTube(_)), |el| {
                        el.child(
                            div()
                                .debug_selector(|| "web-surface-close".to_string())
                                .child(
                                    Button::new("web-surface-close-btn", "Close")
                                        .variant(ButtonVariant::Ghost)
                                        .size(ButtonSize::Sm)
                                        .on_click(move |_, cx| {
                                            let key = key_close.clone();
                                            let _ = app_close.update(cx, |app, cx| {
                                                app.close_youtube_surface(&key, cx);
                                            });
                                        }),
                                ),
                        )
                    }),
            )
    }
}

/// Human-readable title, optional actionable detail, and whether a Reload button is offered.
pub(crate) fn status_message(
    status: &SurfaceStatus,
    is_youtube: bool,
) -> (&'static str, Option<String>, bool) {
    match status {
        SurfaceStatus::Running => ("", None, false),
        SurfaceStatus::Stopped(Stopped::CannotStart(why)) => cannot_start_message(why),
        SurfaceStatus::CannotStart(why) => cannot_start_message(why),
        SurfaceStatus::Stopped(
            Stopped::Exited { .. } | Stopped::NotResponding | Stopped::PageCrashed(_),
        ) => (
            if is_youtube {
                "Video renderer stopped"
            } else {
                "Activity renderer stopped"
            },
            Some("The browser helper stopped unexpectedly. Reload to continue.".to_owned()),
            true,
        ),
        SurfaceStatus::Stopped(Stopped::HostEnded) => ("Renderer closed", None, true),
        SurfaceStatus::OpenFailed(reason) => (
            if is_youtube {
                "Couldn't open video player"
            } else {
                "Couldn't open activity"
            },
            Some(reason.clone()),
            true,
        ),
        SurfaceStatus::VideoError(code) => (
            "This video can't be played here",
            Some(match code {
                Some(code) => format!(
                    "YouTube returned error {code}. You can still watch it in your browser."
                ),
                None => "YouTube declined playback in the embedded player.".to_owned(),
            }),
            false,
        ),
    }
}

fn cannot_start_message(why: &CannotStart) -> (&'static str, Option<String>, bool) {
    match why {
        CannotStart::NoUserNamespaces => (
            "Browser sandbox unavailable",
            Some(
                "User namespaces are required to run the browser sandbox on this system. \
                 Enable unprivileged user namespaces and try again."
                    .to_owned(),
            ),
            true,
        ),
        CannotStart::NoWayland => (
            "Browser helper could not connect to Wayland",
            Some("A Wayland display is required to render web surfaces.".to_owned()),
            true,
        ),
        CannotStart::SandboxOff => (
            "Browser sandbox could not be enabled",
            Some("Web surfaces are disabled when process sandboxing is unavailable.".to_owned()),
            false,
        ),
        CannotStart::NoProgram(err) => (
            "Web helper not found",
            Some(format!("The web helper binary could not be started: {err}")),
            true,
        ),
        CannotStart::WrongVersion => (
            "Web helper version mismatch",
            Some("Reinstall or rebuild the web helper to match this client.".to_owned()),
            false,
        ),
        CannotStart::Engine { code } => (
            "Browser engine failed to start",
            Some(format!(
                "The browser engine exited during startup (code {code})."
            )),
            true,
        ),
    }
}

impl Focusable for WebSurfaceView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EntityInputHandler for WebSurfaceView {
    fn text_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let text = self.marked_text.clone().unwrap_or_default();
        let len = text.encode_utf16().count();
        actual_range.replace(0..len);
        Some(text)
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let len = self
            .marked_text
            .as_deref()
            .map_or(0, |s| s.encode_utf16().count());
        Some(UTF16Selection {
            range: len..len,
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        let text = self.marked_text.as_deref()?;
        Some(0..text.encode_utf16().count())
    }

    fn unmark_text(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
        if self.marked_text.take().is_some()
            && let Some(surface) = self.surface.as_ref()
        {
            surface.compose(Composition::Finish);
        }
    }

    fn replace_text_in_range(
        &mut self,
        _range_utf16: Option<Range<usize>>,
        new_text: &str,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        self.marked_text = None;
        if let Some(surface) = self.surface.as_ref()
            && !new_text.is_empty()
        {
            surface.commit_text(new_text);
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        let Some(surface) = self.surface.as_ref() else {
            return;
        };
        if new_text.is_empty() {
            self.marked_text = None;
            surface.compose(Composition::Cancel);
            return;
        }
        let len = new_text.encode_utf16().count() as u32;
        let selected = new_selected_range_utf16
            .map(|r| ((r.start as u32).min(len), (r.end as u32).min(len)))
            .unwrap_or((len, len));
        self.marked_text = Some(new_text.to_owned());
        surface.compose(Composition::Set {
            text: new_text.to_owned(),
            selected,
        });
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let rect = self
            .composing_rects
            .get(range_utf16.start)
            .or_else(|| self.composing_rects.first());
        if let Some(rect) = rect {
            Some(Bounds::new(
                point(
                    bounds.origin.x + px(rect.x as f32),
                    bounds.origin.y + px(rect.y as f32),
                ),
                size(px(rect.width.max(1) as f32), px(rect.height.max(1) as f32)),
            ))
        } else {
            Some(Bounds::new(bounds.origin, size(px(2.0), px(18.0))))
        }
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(0)
    }

    fn accepts_text_input(&self, _window: &mut Window, _cx: &mut Context<Self>) -> bool {
        self.text_field_focused && self.surface.is_some()
    }
}

impl Render for WebSurfaceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.status.is_running() {
            return self.render_error_overlay(cx).into_any_element();
        }

        let focused = self.focus_handle.is_focused(window);
        self.sync_focused(focused);

        let entity: Entity<Self> = cx.entity();
        let focus_handle = self.focus_handle.clone();
        let text_field = self.text_field_focused;
        let app_weak = self.app.clone();
        let key = self.key.clone();
        let surface_canvas = canvas(
            {
                let entity = entity.clone();
                move |bounds, window, cx| {
                    let scale = window.scale_factor().max(1.0);
                    let width = f32::from(bounds.size.width).round().max(0.0) as u32;
                    let height = f32::from(bounds.size.height).round().max(0.0) as u32;
                    entity.update(cx, |this, _| {
                        this.bounds = Some(bounds);
                        if width > 0
                            && height > 0
                            && let Some(surface) = this.surface.as_ref()
                        {
                            surface.resize(width, height, scale);
                        }
                    });
                    bounds
                }
            },
            move |bounds, _, window, cx| {
                let win_handle = window.window_handle();
                let visible = bounds.intersect(&window.content_mask().bounds);
                if visible.size.width > px(0.0) && visible.size.height > px(0.0) {
                    let _ = app_weak.update(cx, |app, _| {
                        app.mark_web_surface_painted(win_handle, &key);
                    });
                }
                if text_field {
                    window.handle_input(
                        &focus_handle,
                        ElementInputHandler::new(bounds, entity.clone()),
                        cx,
                    );
                }
                let image = entity.update(cx, |this, _| {
                    let frame = this.frame.as_mut()?;
                    frame.mark_painted_on(win_handle);
                    Some(Arc::clone(&frame.image))
                });
                if let Some(image) = image {
                    let scale = window.scale_factor().max(1.0);
                    let img_px = image.size(0);
                    let img_w = i32::from(img_px.width) as f32 / scale;
                    let img_h = i32::from(img_px.height) as f32 / scale;
                    // Snap to exact physical texels when the frame matches the current view size
                    // so GPUI does not bilinearly blur text across a subpixel fractional edge.
                    let paint_bounds = if (img_w - f32::from(bounds.size.width)).abs() <= 1.0
                        && (img_h - f32::from(bounds.size.height)).abs() <= 1.0
                    {
                        Bounds::new(
                            gpui::point(
                                px((f32::from(bounds.origin.x) * scale).round() / scale),
                                px((f32::from(bounds.origin.y) * scale).round() / scale),
                            ),
                            gpui::size(px(img_w), px(img_h)),
                        )
                    } else {
                        bounds
                    };
                    let _ = window.paint_image(
                        paint_bounds,
                        paint_bounds,
                        Corners::default(),
                        image,
                        0,
                        false,
                    );
                }
            },
        )
        .size_full();

        let tooltip = self.tooltip.clone().zip(self.pointer_pos);
        let bounds_size = self.bounds.map(|b| b.size);
        div()
            .id(("web-surface", self.key.stable_id()))
            .debug_selector(|| "web-surface".to_string())
            .relative()
            .size_full()
            .overflow_hidden()
            .cursor(self.cursor)
            .track_focus(&self.focus_handle)
            .on_any_mouse_down(cx.listener(Self::on_mouse_down))
            .on_mouse_up(gpui::MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up(gpui::MouseButton::Middle, cx.listener(Self::on_mouse_up))
            .on_mouse_up(gpui::MouseButton::Right, cx.listener(Self::on_mouse_up))
            .on_mouse_up(
                gpui::MouseButton::Navigate(gpui::NavigationDirection::Back),
                cx.listener(Self::on_mouse_up),
            )
            .on_mouse_up(
                gpui::MouseButton::Navigate(gpui::NavigationDirection::Forward),
                cx.listener(Self::on_mouse_up),
            )
            .on_mouse_up_out(gpui::MouseButton::Left, cx.listener(Self::on_mouse_up_out))
            .on_mouse_up_out(
                gpui::MouseButton::Middle,
                cx.listener(Self::on_mouse_up_out),
            )
            .on_mouse_up_out(gpui::MouseButton::Right, cx.listener(Self::on_mouse_up_out))
            .on_mouse_up_out(
                gpui::MouseButton::Navigate(gpui::NavigationDirection::Back),
                cx.listener(Self::on_mouse_up_out),
            )
            .on_mouse_up_out(
                gpui::MouseButton::Navigate(gpui::NavigationDirection::Forward),
                cx.listener(Self::on_mouse_up_out),
            )
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_hover(cx.listener(Self::on_hover))
            .on_scroll(cx.listener(Self::on_scroll))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_key_up(cx.listener(Self::on_key_up))
            .child(surface_canvas)
            .when_some(tooltip, |el, (text, pos)| {
                let placement = tooltip_placement(pos, bounds_size, &text);
                let mut tip = div()
                    .debug_selector(|| "web-surface-tooltip".to_string())
                    .absolute()
                    .max_w(placement.max_width)
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(theme::RADIUS_SM))
                    .border_1()
                    .border_color(theme::border_light())
                    .bg(theme::canvas())
                    .shadow(theme::shadow_2())
                    .text_size(px(theme::TEXT_XS))
                    .text_color(theme::text());
                tip = match placement.horizontal {
                    TooltipEdge::Start(left) => tip.left(left),
                    TooltipEdge::End(right) => tip.right(right),
                };
                tip = match placement.vertical {
                    TooltipEdge::Start(top) => tip.top(top),
                    TooltipEdge::End(bottom) => tip.bottom(bottom),
                };
                el.child(tip.child(text))
            })
            .into_any_element()
    }
}

/// Edge anchoring for a web surface tooltip so tooltips near the right or bottom edge flip inside
/// the viewport instead of clipping against `overflow_hidden`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum TooltipEdge {
    Start(Pixels),
    End(Pixels),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct TooltipPlacement {
    pub(crate) horizontal: TooltipEdge,
    pub(crate) vertical: TooltipEdge,
    pub(crate) max_width: Pixels,
}

/// Computes tooltip edge offsets clamped or flipped within `bounds_size`.
pub(crate) fn tooltip_placement(
    pos: Point<Pixels>,
    bounds_size: Option<Size<Pixels>>,
    text: &str,
) -> TooltipPlacement {
    const MARGIN: f32 = 4.0;
    const OFFSET_X: f32 = 12.0;
    const OFFSET_Y: f32 = 16.0;
    const FLIP_OFFSET_Y: f32 = 8.0;
    const MAX_WIDTH: f32 = 300.0;

    let x = f32::from(pos.x);
    let y = f32::from(pos.y);

    let Some(bounds) = bounds_size else {
        return TooltipPlacement {
            horizontal: TooltipEdge::Start(px((x + OFFSET_X).max(MARGIN))),
            vertical: TooltipEdge::Start(px((y + OFFSET_Y).max(MARGIN))),
            max_width: px(MAX_WIDTH),
        };
    };

    let w = f32::from(bounds.width);
    let h = f32::from(bounds.height);
    let max_w = (w - 2.0 * MARGIN).clamp(0.0, MAX_WIDTH);
    let est_w = ((text.chars().count() as f32) * 7.0 + 18.0).min(max_w);
    let wrap_w = (max_w - 16.0).max(40.0);
    let wrapped_lines = ((text.chars().count() as f32) * 7.0 / wrap_w)
        .ceil()
        .max(1.0);
    let lines = (text.lines().count().max(1) as f32).max(wrapped_lines);
    let est_h = (lines * 16.0 + 10.0).min(200.0);

    let horizontal = if x + OFFSET_X + est_w <= w - MARGIN {
        let left = (x + OFFSET_X).clamp(MARGIN, (w - est_w - MARGIN).max(MARGIN));
        TooltipEdge::Start(px(left))
    } else {
        let right = (w - x + OFFSET_X).max(MARGIN);
        if w - right - est_w >= MARGIN {
            TooltipEdge::End(px(right))
        } else {
            TooltipEdge::End(px(MARGIN))
        }
    };

    let vertical = if y + OFFSET_Y + est_h <= h - MARGIN {
        let top = (y + OFFSET_Y).clamp(MARGIN, (h - est_h - MARGIN).max(MARGIN));
        TooltipEdge::Start(px(top))
    } else {
        let bottom = (h - y + FLIP_OFFSET_Y).max(MARGIN);
        if h - bottom - est_h >= MARGIN {
            TooltipEdge::End(px(bottom))
        } else {
            TooltipEdge::End(px(MARGIN))
        }
    };

    TooltipPlacement {
        horizontal,
        vertical,
        max_width: px(max_w),
    }
}
