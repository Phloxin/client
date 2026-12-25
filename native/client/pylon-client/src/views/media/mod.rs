//! Window-wide media playback state, `FilePlayer` integration, and shared card controls.
//!
//! One `MediaPlayer` entity lives as a GPUI global so only one audio or video file plays at a
//! time across the window. Decoded frames are converted directly to BGRA `RenderImage`s matching
//! `pylon-ui`'s pixel layout, and replaced or cleared frames are passed to `window.drop_image` in
//! the same frame so GPU textures do not accumulate.

pub(crate) mod film_card;
pub(crate) mod full_view;
pub(crate) mod sound_card;

#[cfg(test)]
mod tests;

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use gpui::{
    AnyElement, App, Bounds, Context, ElementId, Entity, Global, Hsla, ImageFrame, KeyDownEvent,
    MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, RenderImage, ScrollDelta, ScrollEvent,
    SharedString, Window, canvas, div, prelude::*, px,
};
use pylon_call_api::PlayerSettings;
use pylon_chat_api::ChannelId;
#[cfg(feature = "files")]
use pylon_chat_api::FileParts;
use pylon_client_state::Action;
use pylon_ui::{Icon, icon, theme, widgets::PylonTooltipExt};

use crate::views::connection::ViewApp;

#[cfg(feature = "files")]
use pylon_media::file::{Bytes, FileEvent, FilePlayer, SoundOut};

/// Fixed corner radius for inline sound and film cards.
pub(crate) const CARD_RADIUS: f32 = 10.0;
/// Seek distance for Left and Right arrow keys.
pub(crate) const SEEK_STEP_SECS: i64 = 5;
/// Volume adjustment step for each scroll wheel notch over the volume control.
const VOLUME_WHEEL_STEP: i32 = 5;
/// Maximum width and height constraints for inline film cards.
pub(crate) const FILM_MAX_WIDTH: f32 = 380.0;
pub(crate) const FILM_MAX_HEIGHT: f32 = 260.0;
/// Unopened film placeholder height (16:9 at `FILM_MAX_WIDTH`).
pub(crate) const FILM_PLACEHOLDER_HEIGHT: f32 = 214.0;

/// Whether the binary was compiled with software file playback support.
#[inline]
pub(crate) const fn file_player_available() -> bool {
    cfg!(feature = "files")
}

/// Identifies a playable media item within a channel.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct MediaKey {
    pub channel: ChannelId,
    pub url: String,
}

impl MediaKey {
    pub(crate) fn new(channel: ChannelId, url: String) -> Self {
        Self { channel, url }
    }
}

/// Whether the active item is an audio-only card or a video card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MediaKind {
    Sound,
    Film,
}

/// Playback lifecycle state of the active item.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(not(feature = "files"), allow(dead_code))]
pub(crate) enum PlayState {
    Idle,
    Loading,
    Playing,
    Paused,
    Ended,
    Failed(String),
}

impl PlayState {
    pub(crate) fn is_playing(&self) -> bool {
        matches!(self, Self::Playing)
    }

    pub(crate) fn is_failed(&self) -> bool {
        matches!(self, Self::Failed(_))
    }

    pub(crate) fn has_started(&self) -> bool {
        matches!(self, Self::Playing | Self::Paused | Self::Ended)
    }
}

/// Snapshot of state read by inline cards and the fullscreen overlay.
#[derive(Clone, Debug)]
pub(crate) struct MediaSnapshot {
    #[allow(dead_code)]
    pub key: MediaKey,
    #[allow(dead_code)]
    pub kind: MediaKind,
    pub name: String,
    #[allow(dead_code)]
    pub size: Option<u64>,
    pub state: PlayState,
    pub position: Duration,
    pub duration: Option<Duration>,
    pub buffered: Duration,
    pub waiting: bool,
    pub picture_size: Option<(u32, u32)>,
    pub current_frame: Option<Arc<RenderImage>>,
    pub fullscreen: bool,
}

/// Global wrapper holding the window's single `MediaPlayer` entity.
pub(crate) struct MediaGlobal(pub Entity<MediaPlayer>);

impl Global for MediaGlobal {}

/// Returns the global `MediaPlayer` entity, creating it lazily if not yet initialized.
pub(crate) fn player(cx: &mut App) -> Entity<MediaPlayer> {
    if let Some(existing) = cx.try_global::<MediaGlobal>() {
        return existing.0.clone();
    }
    let entity = cx.new(|_| MediaPlayer::new());
    cx.set_global(MediaGlobal(entity.clone()));
    entity
}

/// Returns the global `MediaPlayer` entity if already created.
pub(crate) fn try_player(cx: &App) -> Option<Entity<MediaPlayer>> {
    cx.try_global::<MediaGlobal>().map(|g| g.0.clone())
}

/// Releases any replaced or cleared video frame textures on `window`.
pub(crate) fn drain_dropped_images(window: &mut Window, cx: &mut App) {
    if let Some(entity) = try_player(cx) {
        entity.update(cx, |player, _| {
            player.drain_dropped_images(window);
        });
    }
}

/// Marks the end of a rendered frame so off-screen film cards stop video decoding while audio
/// continues.
pub(crate) fn end_frame(cx: &mut App) {
    if let Some(entity) = try_player(cx) {
        entity.update(cx, |player, _| {
            player.finish_frame();
        });
    }
}

/// Converts tightly packed BGRA pixels (the format `pylon-media` emits and GPUI's `RenderImage`
/// expects directly) into a `RenderImage` without swapping red and blue channels.
#[cfg_attr(not(feature = "files"), allow(dead_code))]
pub(crate) fn bgra_to_render_image(
    width: u32,
    height: u32,
    pixels: Vec<u8>,
) -> Option<Arc<RenderImage>> {
    if width == 0 || height == 0 {
        return None;
    }
    let expected = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    if pixels.len() != expected {
        return None;
    }
    let frame = ImageFrame::from_bgra(width, height, pixels, Duration::ZERO).ok()?;
    Some(Arc::new(RenderImage::from_frames([frame])))
}

/// Adapter exposing `ProgramFeed` in live sessions or a silent monotonic clock in fixture/test
/// runs so OS audio devices are never opened outside live calls.
#[cfg_attr(not(feature = "files"), allow(dead_code))]
pub(crate) enum SoundSink {
    Live(Arc<Mutex<pylon_call_core::ProgramFeed>>),
    Silent(SilentClock),
}

impl SoundSink {
    pub(crate) fn silent() -> Self {
        Self::Silent(SilentClock::new())
    }
}

#[cfg_attr(not(feature = "files"), allow(dead_code))]
pub(crate) struct SilentClock(Mutex<SilentClockState>);

#[cfg_attr(not(feature = "files"), allow(dead_code))]
struct SilentClockState {
    pushed_frames: u64,
    heard_anchor: u64,
    anchor: std::time::Instant,
    running: bool,
}

impl SilentClock {
    fn new() -> Self {
        Self(Mutex::new(SilentClockState {
            pushed_frames: 0,
            heard_anchor: 0,
            anchor: std::time::Instant::now(),
            running: false,
        }))
    }
}

#[cfg_attr(not(feature = "files"), allow(dead_code))]
impl SilentClockState {
    fn current_heard(&self) -> u64 {
        if !self.running {
            return self.heard_anchor.min(self.pushed_frames);
        }
        let elapsed = self.anchor.elapsed().as_nanos();
        let advanced = (elapsed * 48_000 / 1_000_000_000) as u64;
        self.heard_anchor
            .saturating_add(advanced)
            .min(self.pushed_frames)
    }
}

#[cfg(feature = "files")]
impl SoundOut for SoundSink {
    fn push(&mut self, stereo_48k: &[f32]) -> usize {
        match self {
            Self::Live(feed) => feed.lock().map(|mut f| f.push(stereo_48k)).unwrap_or(0),
            Self::Silent(clock) => {
                // Keep a bounded simulated buffer (~400 ms) so decoding paces smoothly like real
                // output instead of spinning through the whole file at once.
                const MAX_FRAMES: u64 = 19_200;
                let Ok(mut state) = clock.0.lock() else {
                    return 0;
                };
                let heard = state.current_heard();
                let buffered = state.pushed_frames.saturating_sub(heard);
                let room = MAX_FRAMES.saturating_sub(buffered) as usize;
                let frames = (stereo_48k.len() / 2).min(room);
                state.pushed_frames = state.pushed_frames.saturating_add(frames as u64);
                frames * 2
            }
        }
    }

    fn heard(&self) -> u64 {
        match self {
            Self::Live(feed) => feed.lock().map(|f| f.heard()).unwrap_or(0),
            Self::Silent(clock) => clock.0.lock().map(|s| s.current_heard()).unwrap_or(0),
        }
    }

    fn flush(&mut self) {
        match self {
            Self::Live(feed) => {
                if let Ok(mut f) = feed.lock() {
                    f.flush();
                }
            }
            Self::Silent(clock) => {
                if let Ok(mut state) = clock.0.lock() {
                    state.pushed_frames = 0;
                    state.heard_anchor = 0;
                    state.anchor = std::time::Instant::now();
                }
            }
        }
    }

    fn running(&self, on: bool) {
        match self {
            Self::Live(feed) => {
                if let Ok(f) = feed.lock() {
                    f.set_running(on);
                }
            }
            Self::Silent(clock) => {
                if let Ok(mut state) = clock.0.lock()
                    && on != state.running
                {
                    state.heard_anchor = state.current_heard();
                    state.anchor = std::time::Instant::now();
                    state.running = on;
                }
            }
        }
    }
}

#[cfg(feature = "files")]
struct FilePartsBytes(Arc<dyn FileParts>);

#[cfg(feature = "files")]
impl Bytes for FilePartsBytes {
    fn read_at(&mut self, at: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.read_at(at, buf)
    }

    fn len(&self) -> std::io::Result<u64> {
        self.0.len()
    }
}

#[cfg(feature = "files")]
impl Drop for FilePartsBytes {
    fn drop(&mut self) {
        self.0.close();
    }
}

struct ActiveSession {
    key: MediaKey,
    kind: MediaKind,
    name: String,
    size: Option<u64>,
    state: PlayState,
    position: Duration,
    duration: Option<Duration>,
    buffered: Duration,
    waiting: bool,
    picture_size: Option<(u32, u32)>,
    current_frame: Option<Arc<RenderImage>>,
    fullscreen: bool,
    want_play: bool,
    visible_this_frame: bool,
    last_show_at: Option<(u32, u32)>,
    #[cfg_attr(not(feature = "files"), allow(dead_code))]
    generation: u64,
    #[cfg(feature = "files")]
    backend: Option<FilePlayer>,
    #[cfg(feature = "files")]
    _events_task: Option<gpui::Task<()>>,
}

impl ActiveSession {
    fn snapshot(&self) -> MediaSnapshot {
        MediaSnapshot {
            key: self.key.clone(),
            kind: self.kind,
            name: self.name.clone(),
            size: self.size,
            state: self.state.clone(),
            position: self.position,
            duration: self.duration,
            buffered: self.buffered,
            waiting: self.waiting,
            picture_size: self.picture_size,
            current_frame: self.current_frame.clone(),
            fullscreen: self.fullscreen,
        }
    }
}

/// Window-wide controller for audio and video file playback.
pub struct MediaPlayer {
    active: Option<ActiveSession>,
    next_generation: u64,
    dropped_frames: Vec<Arc<RenderImage>>,
    /// Cached geometry for click/drag seeking across cards and the fullscreen bar.
    track_bounds: HashMap<SharedString, Bounds<Pixels>>,
    /// Cached geometry for expandable volume sliders.
    slider_bounds: HashMap<SharedString, Bounds<Pixels>>,
    /// Which volume control is currently expanded under hover or focus.
    hovered_volume: Option<SharedString>,
    /// Which film card currently shows its hover controls.
    hovered_film: Option<MediaKey>,
    /// Last non-zero volume used when unmuting from 0.
    last_nonzero_volume: u8,
}

impl MediaPlayer {
    pub(crate) fn new() -> Self {
        Self {
            active: None,
            next_generation: 1,
            dropped_frames: Vec::new(),
            track_bounds: HashMap::new(),
            slider_bounds: HashMap::new(),
            hovered_volume: None,
            hovered_film: None,
            last_nonzero_volume: 100,
        }
    }

    pub(crate) fn snapshot(&self) -> Option<MediaSnapshot> {
        self.active.as_ref().map(ActiveSession::snapshot)
    }

    pub(crate) fn snapshot_for(&self, key: &MediaKey) -> Option<MediaSnapshot> {
        self.active
            .as_ref()
            .filter(|a| &a.key == key)
            .map(ActiveSession::snapshot)
    }

    pub(crate) fn is_fullscreen(&self) -> bool {
        self.active.as_ref().is_some_and(|a| a.fullscreen)
    }

    pub(crate) fn active_key(&self) -> Option<&MediaKey> {
        self.active.as_ref().map(|a| &a.key)
    }

    /// Starts playing `key`, stopping and dropping any previously active player immediately.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn open_and_play(
        &mut self,
        app: &ViewApp,
        key: MediaKey,
        kind: MediaKind,
        name: String,
        size: Option<u64>,
        show_at: Option<(u32, u32)>,
        cx: &mut Context<Self>,
    ) {
        self.release_active_frame();
        self.active = None;

        let generation = self.next_generation;
        self.next_generation = self.next_generation.wrapping_add(1);

        let settings = read_player_settings(app, cx);
        let sound = make_sound_sink(app, settings, cx);
        let _ = sound;

        #[cfg(feature = "files")]
        let (backend, events_task, initial_state) =
            if let Some(parts) = open_file_parts(app, key.url.clone(), cx) {
                let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(u64, FileEvent)>();
                let player = FilePlayer::open(
                    Box::new(FilePartsBytes(parts)),
                    Box::new(sound),
                    move |event| {
                        let _ = tx.send((generation, event));
                    },
                );
                if let Some(sz) = show_at {
                    player.show_at(Some(sz));
                }
                player.play();
                let task = cx.spawn(async move |this, cx| {
                    while let Some((event_gen, event)) = rx.recv().await {
                        let ok = this
                            .update(cx, |player, cx| {
                                player.handle_file_event(event_gen, event, cx);
                            })
                            .is_ok();
                        if !ok {
                            break;
                        }
                    }
                });
                (Some(player), Some(task), PlayState::Loading)
            } else {
                (None, None, PlayState::Loading)
            };

        #[cfg(not(feature = "files"))]
        let initial_state = PlayState::Failed("Playback is unavailable in this build".into());

        self.active = Some(ActiveSession {
            key,
            kind,
            name,
            size,
            state: initial_state,
            position: Duration::ZERO,
            duration: None,
            buffered: Duration::ZERO,
            waiting: matches!(kind, MediaKind::Sound | MediaKind::Film),
            picture_size: None,
            current_frame: None,
            fullscreen: false,
            want_play: true,
            visible_this_frame: show_at.is_some(),
            last_show_at: show_at,
            generation,
            #[cfg(feature = "files")]
            backend,
            #[cfg(feature = "files")]
            _events_task: events_task,
        });

        cx.notify();
        cx.refresh_windows();
    }

    /// Toggles playback for `key`: resumes if paused, pauses if playing, restarts if ended, or
    /// opens `key` if another item or nothing is active.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn toggle_play(
        &mut self,
        app: &ViewApp,
        key: MediaKey,
        kind: MediaKind,
        name: String,
        size: Option<u64>,
        show_at: Option<(u32, u32)>,
        cx: &mut Context<Self>,
    ) {
        if let Some(active) = &self.active
            && active.key == key
        {
            match active.state {
                PlayState::Playing | PlayState::Loading => self.pause(cx),
                PlayState::Paused | PlayState::Idle => self.resume(cx),
                PlayState::Ended => {
                    self.seek_to(Duration::ZERO, cx);
                    self.resume(cx);
                }
                PlayState::Failed(_) => {}
            }
            return;
        }
        self.open_and_play(app, key, kind, name, size, show_at, cx);
    }

    /// Toggles play/pause on the currently active item, if any.
    pub(crate) fn toggle_active(&mut self, cx: &mut Context<Self>) {
        let Some(active) = &self.active else {
            return;
        };
        match active.state {
            PlayState::Playing | PlayState::Loading => self.pause(cx),
            PlayState::Paused | PlayState::Idle => self.resume(cx),
            PlayState::Ended => {
                self.seek_to(Duration::ZERO, cx);
                self.resume(cx);
            }
            PlayState::Failed(_) => {}
        }
    }

    pub(crate) fn resume(&mut self, cx: &mut Context<Self>) {
        let Some(active) = self.active.as_mut() else {
            return;
        };
        if active.state.is_failed() {
            return;
        }
        active.want_play = true;
        active.state = PlayState::Playing;
        #[cfg(feature = "files")]
        if let Some(backend) = &active.backend {
            backend.play();
        }
        cx.notify();
        cx.refresh_windows();
    }

    pub(crate) fn pause(&mut self, cx: &mut Context<Self>) {
        let Some(active) = self.active.as_mut() else {
            return;
        };
        if active.state.is_failed() {
            return;
        }
        active.want_play = false;
        active.waiting = false;
        active.state = PlayState::Paused;
        #[cfg(feature = "files")]
        if let Some(backend) = &active.backend {
            backend.pause();
        }
        cx.notify();
        cx.refresh_windows();
    }

    pub(crate) fn seek_to(&mut self, to: Duration, cx: &mut Context<Self>) {
        let Some(active) = self.active.as_mut() else {
            return;
        };
        if active.state.is_failed() {
            return;
        }
        let clamped = match active.duration {
            Some(total) => to.min(total),
            None => to,
        };
        active.position = clamped;
        if active.state == PlayState::Idle || active.state == PlayState::Ended {
            active.state = PlayState::Paused;
            active.want_play = false;
        }
        #[cfg(feature = "files")]
        if let Some(backend) = &active.backend {
            backend.seek(clamped);
        }
        cx.notify();
        cx.refresh_windows();
    }

    pub(crate) fn seek_by(&mut self, delta_secs: i64, cx: &mut Context<Self>) {
        let Some(active) = self.active.as_ref() else {
            return;
        };
        let target = if delta_secs >= 0 {
            active
                .position
                .saturating_add(Duration::from_secs(delta_secs as u64))
        } else {
            active
                .position
                .saturating_sub(Duration::from_secs(delta_secs.unsigned_abs()))
        };
        self.seek_to(target, cx);
    }

    pub(crate) fn set_fullscreen(&mut self, on: bool, cx: &mut Context<Self>) {
        let Some(active) = self.active.as_mut() else {
            return;
        };
        if active.kind != MediaKind::Film && on {
            return;
        }
        if active.fullscreen != on {
            active.fullscreen = on;
            cx.notify();
            cx.refresh_windows();
        }
    }

    /// Marks the active film card as visible during the current frame at `phys_size`.
    pub(crate) fn mark_film_visible(&mut self, phys_size: (u32, u32), cx: &mut Context<Self>) {
        let Some(active) = self.active.as_mut() else {
            return;
        };
        if active.kind != MediaKind::Film {
            return;
        }
        active.visible_this_frame = true;
        let normalized = (phys_size.0.max(1), phys_size.1.max(1));
        if active.last_show_at != Some(normalized) {
            active.last_show_at = Some(normalized);
            #[cfg(feature = "files")]
            if let Some(backend) = &active.backend {
                backend.show_at(Some(normalized));
            }
            let _ = cx;
        }
    }

    fn finish_frame(&mut self) {
        let Some(active) = self.active.as_mut() else {
            return;
        };
        if active.kind == MediaKind::Film {
            if !active.fullscreen && !active.visible_this_frame && active.last_show_at.is_some() {
                active.last_show_at = None;
                #[cfg(feature = "files")]
                if let Some(backend) = &active.backend {
                    backend.show_at(None);
                }
            }
            active.visible_this_frame = false;
        }
    }

    pub(crate) fn stop(&mut self, cx: &mut Context<Self>) {
        self.release_active_frame();
        if self.active.take().is_some() {
            cx.notify();
            cx.refresh_windows();
        }
    }

    fn release_active_frame(&mut self) {
        if let Some(active) = self.active.as_mut()
            && let Some(prev) = active.current_frame.take()
        {
            self.dropped_frames.push(prev);
        }
    }

    pub(crate) fn drain_dropped_images(&mut self, window: &mut Window) {
        for image in self.dropped_frames.drain(..) {
            let _ = window.drop_image(image);
        }
    }

    #[cfg(feature = "files")]
    fn handle_file_event(&mut self, generation: u64, event: FileEvent, cx: &mut Context<Self>) {
        let Some(active) = self.active.as_mut() else {
            return;
        };
        if active.generation != generation {
            return;
        }
        match event {
            FileEvent::Opened {
                length, picture, ..
            } => {
                active.duration = length;
                active.picture_size = picture;
                if active.want_play && !active.state.is_failed() {
                    active.state = PlayState::Playing;
                }
            }
            FileEvent::First(frame) | FileEvent::Picture(frame) => {
                active.picture_size = Some((frame.width, frame.height));
                if let Some(image) = bgra_to_render_image(frame.width, frame.height, frame.pixels)
                    && let Some(prev) = active.current_frame.replace(image)
                {
                    self.dropped_frames.push(prev);
                }
            }
            FileEvent::At(pos) => {
                active.position = match active.duration {
                    Some(total) => pos.min(total),
                    None => pos,
                };
                if active.want_play && active.state == PlayState::Loading {
                    active.state = PlayState::Playing;
                }
            }
            FileEvent::Buffered(pos) => {
                active.buffered = match active.duration {
                    Some(total) => pos.min(total),
                    None => pos,
                };
            }
            FileEvent::Waiting(waiting) => {
                active.waiting = waiting;
            }
            FileEvent::Ended => {
                active.waiting = false;
                active.want_play = false;
                active.state = PlayState::Ended;
                if let Some(total) = active.duration {
                    active.position = total;
                }
            }
            FileEvent::Failed(reason) => {
                active.waiting = false;
                active.want_play = false;
                active.state = PlayState::Failed(reason);
                if let Some(prev) = active.current_frame.take() {
                    self.dropped_frames.push(prev);
                }
            }
        }
        cx.notify();
        cx.refresh_windows();
    }

    pub(crate) fn set_volume(
        &mut self,
        app: &ViewApp,
        volume: u8,
        muted: bool,
        cx: &mut Context<Self>,
    ) {
        let clamped = volume.min(100);
        if clamped > 0 {
            self.last_nonzero_volume = clamped;
        }
        let next = PlayerSettings {
            volume: clamped,
            muted,
        };
        apply_player_settings(app, next, cx);
        cx.notify();
        cx.refresh_windows();
    }

    pub(crate) fn toggle_mute(&mut self, app: &ViewApp, cx: &mut Context<Self>) {
        let current = read_player_settings(app, cx);
        let currently_muted = current.muted || current.volume == 0;
        let next_volume = if currently_muted && current.volume == 0 {
            self.last_nonzero_volume.max(10)
        } else {
            current.volume
        };
        self.set_volume(app, next_volume, !currently_muted, cx);
    }

    pub(crate) fn adjust_volume_by(&mut self, app: &ViewApp, delta: i32, cx: &mut Context<Self>) {
        let current = read_player_settings(app, cx);
        let base = if current.muted {
            0
        } else {
            current.volume as i32
        };
        let next = (base + delta).clamp(0, 100) as u8;
        self.set_volume(app, next, next == 0, cx);
    }

    pub(crate) fn set_track_bounds(&mut self, id: SharedString, bounds: Bounds<Pixels>) {
        self.track_bounds.insert(id, bounds);
    }

    pub(crate) fn track_bounds(&self, id: &SharedString) -> Option<Bounds<Pixels>> {
        self.track_bounds.get(id).copied()
    }

    pub(crate) fn set_slider_bounds(&mut self, id: SharedString, bounds: Bounds<Pixels>) {
        self.slider_bounds.insert(id, bounds);
    }

    pub(crate) fn slider_bounds(&self, id: &SharedString) -> Option<Bounds<Pixels>> {
        self.slider_bounds.get(id).copied()
    }

    pub(crate) fn set_hovered_volume(&mut self, id: Option<SharedString>, cx: &mut Context<Self>) {
        if self.hovered_volume != id {
            self.hovered_volume = id;
            cx.notify();
            cx.refresh_windows();
        }
    }

    pub(crate) fn is_volume_hovered(&self, id: &SharedString) -> bool {
        self.hovered_volume.as_ref() == Some(id)
    }

    pub(crate) fn set_hovered_film(&mut self, key: Option<MediaKey>, cx: &mut Context<Self>) {
        if self.hovered_film != key {
            self.hovered_film = key;
            cx.notify();
            cx.refresh_windows();
        }
    }

    pub(crate) fn is_film_hovered(&self, key: &MediaKey) -> bool {
        self.hovered_film.as_ref() == Some(key)
    }

    /// Handles playback keyboard shortcuts (`Space`, `Left`/`Right`, `M`, `Escape`). Returns
    /// `true` when the keystroke was consumed.
    pub(crate) fn handle_key_down(
        &mut self,
        app: &ViewApp,
        event: &KeyDownEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        let mods = event.keystroke.modifiers;
        if mods.control || mods.alt || mods.platform || mods.shift {
            return false;
        }
        match event.keystroke.key.as_str() {
            "space" => {
                self.toggle_active(cx);
                true
            }
            "left" => {
                self.seek_by(-SEEK_STEP_SECS, cx);
                true
            }
            "right" => {
                self.seek_by(SEEK_STEP_SECS, cx);
                true
            }
            "m" => {
                self.toggle_mute(app, cx);
                true
            }
            "escape" if self.is_fullscreen() => {
                self.set_fullscreen(false, cx);
                true
            }
            _ => false,
        }
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn seed_for_test(
        &mut self,
        key: MediaKey,
        kind: MediaKind,
        name: &str,
        size: Option<u64>,
        state: PlayState,
        position: Duration,
        duration: Option<Duration>,
        cx: &mut Context<Self>,
    ) {
        self.release_active_frame();
        let generation = self.next_generation;
        self.next_generation = self.next_generation.wrapping_add(1);
        self.active = Some(ActiveSession {
            key,
            kind,
            name: name.to_owned(),
            size,
            state,
            position,
            duration,
            buffered: duration.unwrap_or(Duration::ZERO),
            waiting: false,
            picture_size: None,
            current_frame: None,
            fullscreen: false,
            want_play: false,
            visible_this_frame: true,
            last_show_at: None,
            generation,
            #[cfg(feature = "files")]
            backend: None,
            #[cfg(feature = "files")]
            _events_task: None,
        });
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn set_frame_for_test(
        &mut self,
        width: u32,
        height: u32,
        bgra: Vec<u8>,
        cx: &mut Context<Self>,
    ) {
        if let Some(active) = self.active.as_mut()
            && let Some(image) = bgra_to_render_image(width, height, bgra)
        {
            active.picture_size = Some((width, height));
            if let Some(prev) = active.current_frame.replace(image) {
                self.dropped_frames.push(prev);
            }
            cx.notify();
        }
    }

    #[cfg(test)]
    pub(crate) fn dropped_frames_len(&self) -> usize {
        self.dropped_frames.len()
    }

    #[cfg(test)]
    pub(crate) fn last_show_at(&self) -> Option<(u32, u32)> {
        self.active.as_ref().and_then(|a| a.last_show_at)
    }

    #[cfg(test)]
    pub(crate) fn end_frame_for_test(&mut self) {
        self.finish_frame();
    }
}

pub(crate) fn read_player_settings(app: &ViewApp, cx: &App) -> PlayerSettings {
    app.read_model(cx, |m| m.core.settings.player)
}

fn apply_player_settings(app: &ViewApp, settings: PlayerSettings, cx: &mut App) {
    if let ViewApp::Live(client) = app
        && let Some(feed) = client.read(cx).program_feed()
    {
        let gain = if settings.muted {
            0.0
        } else {
            (settings.volume.min(100) as f32) / 100.0
        };
        if let Ok(feed) = feed.lock() {
            feed.set_gain(gain);
        }
    }
    app.act(Action::SetPlayer(settings), cx);
}

#[cfg(feature = "files")]
fn open_file_parts(app: &ViewApp, url: String, cx: &App) -> Option<Arc<dyn FileParts>> {
    match app {
        ViewApp::Live(client) => Some(client.read(cx).open_file_parts(url)),
        #[cfg(test)]
        ViewApp::Test(_) => None,
    }
}

fn make_sound_sink(app: &ViewApp, settings: PlayerSettings, cx: &App) -> SoundSink {
    match app {
        ViewApp::Live(client) => match client.read(cx).program_feed() {
            Some(feed) => {
                let gain = if settings.muted {
                    0.0
                } else {
                    (settings.volume.min(100) as f32) / 100.0
                };
                if let Ok(f) = feed.lock() {
                    f.set_gain(gain);
                }
                SoundSink::Live(feed)
            }
            None => SoundSink::silent(),
        },
        #[cfg(test)]
        ViewApp::Test(_) => SoundSink::silent(),
    }
}

/// Formats a duration as `m:ss` (or `h:mm:ss` when an hour or longer).
pub(crate) fn format_duration(duration: Duration) -> String {
    let total = duration.as_secs();
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    let seconds = total % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// Shared seek track: 4 px bar with played fill, buffered bar (`text` 28%), and a 12 px knob.
pub(crate) fn render_seek_bar(
    id: SharedString,
    position: Duration,
    duration: Option<Duration>,
    buffered: Duration,
    enabled: bool,
    on_dark: bool,
    cx: &mut App,
) -> AnyElement {
    let entity = player(cx);
    let total_secs = duration.map(|d| d.as_secs_f32()).unwrap_or(0.0);
    let has_duration = total_secs > 0.0;
    let played_frac = if has_duration {
        (position.as_secs_f32() / total_secs).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let buffered_frac = if has_duration {
        (buffered.as_secs_f32() / total_secs).clamp(played_frac, 1.0)
    } else {
        0.0
    };
    let (track_bg, buffered_bg) = if on_dark {
        (gpui::white().opacity(0.22), gpui::white().opacity(0.42))
    } else {
        (
            Hsla::from(theme::text()).opacity(0.14),
            Hsla::from(theme::text()).opacity(0.28),
        )
    };
    let seek_id = id.clone();
    let entity_bounds = entity.clone();
    let group_id = format!("seek-{id}");

    let seek_at = {
        let entity = entity.clone();
        let id = id.clone();
        move |event_x: Pixels, cx: &mut App| {
            let Some(dur) = duration.filter(|d| !d.is_zero()) else {
                return;
            };
            let bounds = entity.read(cx).track_bounds(&id);
            if let Some(bounds) = bounds {
                let width = f32::from(bounds.size.width).max(1.0);
                let frac =
                    ((f32::from(event_x) - f32::from(bounds.origin.x)) / width).clamp(0.0, 1.0);
                let target = Duration::from_secs_f32(dur.as_secs_f32() * frac);
                entity.update(cx, |p, cx| p.seek_to(target, cx));
            }
        }
    };
    let seek_down = seek_at.clone();
    let seek_move = seek_at;

    div()
        .id(ElementId::Name(seek_id.clone()))
        .debug_selector(move || seek_id.to_string())
        .group(group_id.clone())
        .relative()
        .w_full()
        .h(px(16.0))
        .flex()
        .items_center()
        .when(enabled && has_duration, |el| {
            el.cursor_pointer()
                .on_mouse_down(MouseButton::Left, move |ev: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    seek_down(ev.position.x, cx);
                })
                .on_mouse_move(move |ev: &MouseMoveEvent, _, cx| {
                    if ev.pressed_button == Some(MouseButton::Left) {
                        seek_move(ev.position.x, cx);
                    }
                })
        })
        .child(
            canvas(
                move |bounds, _, cx| {
                    entity_bounds.update(cx, |p, _| p.set_track_bounds(id.clone(), bounds));
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0(),
        )
        .child(
            div()
                .relative()
                .w_full()
                .h(px(4.0))
                .rounded_full()
                .bg(track_bg)
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .top_0()
                        .h_full()
                        .w(gpui::relative(buffered_frac))
                        .rounded_full()
                        .bg(buffered_bg),
                )
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .top_0()
                        .h_full()
                        .w(gpui::relative(played_frac))
                        .rounded_full()
                        .bg(theme::primary()),
                )
                .when(enabled && has_duration, |el| {
                    el.child(
                        div()
                            .absolute()
                            .top(px(-4.0))
                            .left(gpui::relative(played_frac))
                            .ml(px(-6.0))
                            .size(px(12.0))
                            .rounded_full()
                            .bg(theme::primary())
                            .opacity(0.0)
                            .group_hover(group_id, |s| s.opacity(1.0)),
                    )
                }),
        )
        .into_any_element()
}

/// Speaker button (30 px) with an expandable 72 px volume slider and scroll-wheel volume control.
pub(crate) fn render_volume_control(
    id: SharedString,
    app: &ViewApp,
    on_dark: bool,
    cx: &mut App,
) -> AnyElement {
    let entity = player(cx);
    let settings = read_player_settings(app, cx);
    let muted = settings.muted || settings.volume == 0;
    let level = if muted {
        0.0
    } else {
        (settings.volume.min(100) as f32) / 100.0
    };
    let expanded = entity.read(cx).is_volume_hovered(&id);

    let (fg, fg_hover, hover_bg, track_bg) = if on_dark {
        (
            gpui::white().opacity(0.85),
            gpui::white(),
            gpui::white().opacity(0.14),
            gpui::white().opacity(0.28),
        )
    } else {
        (
            theme::text_2().into(),
            theme::text().into(),
            theme::surface().into(),
            Hsla::from(theme::text()).opacity(0.14),
        )
    };

    let speaker_id = SharedString::from(format!("{id}-mute"));
    let slider_id = SharedString::from(format!("{id}-slider"));
    let hover_id = id.clone();
    let entity_hover = entity.clone();
    let entity_mute = entity.clone();
    let app_mute = app.clone();
    let entity_wheel = entity.clone();
    let app_wheel = app.clone();
    let entity_bounds = entity.clone();
    let slider_bounds_id = slider_id.clone();

    let set_vol_at = {
        let entity = entity.clone();
        let app = app.clone();
        let sid = slider_id.clone();
        move |event_x: Pixels, cx: &mut App| {
            if let Some(bounds) = entity.read(cx).slider_bounds(&sid) {
                let width = f32::from(bounds.size.width).max(1.0);
                let frac =
                    ((f32::from(event_x) - f32::from(bounds.origin.x)) / width).clamp(0.0, 1.0);
                let volume = (frac * 100.0).round() as u8;
                entity.update(cx, |p, cx| p.set_volume(&app, volume, volume == 0, cx));
            }
        }
    };
    let set_vol_down = set_vol_at.clone();
    let set_vol_move = set_vol_at;

    let slider = div()
        .id(ElementId::Name(slider_id.clone()))
        .debug_selector(move || slider_id.to_string())
        .relative()
        .h(px(16.0))
        .flex()
        .items_center()
        .overflow_hidden()
        .map(|el| {
            if expanded {
                el.w(px(72.0)).mr(px(4.0)).opacity(1.0).cursor_pointer()
            } else {
                el.w_0().opacity(0.0)
            }
        })
        .on_mouse_down(MouseButton::Left, move |ev: &MouseDownEvent, _, cx| {
            cx.stop_propagation();
            set_vol_down(ev.position.x, cx);
        })
        .on_mouse_move(move |ev: &MouseMoveEvent, _, cx| {
            if ev.pressed_button == Some(MouseButton::Left) {
                set_vol_move(ev.position.x, cx);
            }
        })
        .child(
            canvas(
                move |bounds, _, cx| {
                    entity_bounds.update(cx, |p, _| {
                        p.set_slider_bounds(slider_bounds_id.clone(), bounds);
                    });
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0(),
        )
        .child(
            div()
                .relative()
                .w(px(72.0))
                .h(px(4.0))
                .rounded_full()
                .bg(track_bg)
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .top_0()
                        .h_full()
                        .w(gpui::relative(level))
                        .rounded_full()
                        .bg(theme::primary()),
                )
                .child(
                    div()
                        .absolute()
                        .top(px(-3.0))
                        .left(gpui::relative(level))
                        .ml(px(-5.0))
                        .size(px(10.0))
                        .rounded_full()
                        .bg(theme::primary()),
                ),
        );

    let speaker = div()
        .id(ElementId::Name(speaker_id.clone()))
        .debug_selector(move || speaker_id.to_string())
        .role(gpui::Role::Button)
        .aria_label(if muted { "Unmute" } else { "Mute" })
        .pylon_tooltip(if muted { "Unmute" } else { "Mute" })
        .size(px(30.0))
        .flex_none()
        .rounded(px(theme::RADIUS_SM))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg).text_color(fg_hover))
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            entity_mute.update(cx, |p, cx| p.toggle_mute(&app_mute, cx));
        })
        .child(icon(
            if muted { Icon::VolumeOff } else { Icon::Volume },
            px(18.0),
            fg,
        ));

    div()
        .id(ElementId::Name(id.clone()))
        .flex_none()
        .flex()
        .items_center()
        .on_hover(move |hovered: &bool, _, cx| {
            let next = if *hovered {
                Some(hover_id.clone())
            } else {
                None
            };
            entity_hover.update(cx, |p, cx| p.set_hovered_volume(next, cx));
        })
        .on_scroll(move |ev: &ScrollEvent, _, cx| {
            let dy = match ev.delta {
                ScrollDelta::Lines(pt) => pt.y,
                ScrollDelta::Pixels(pt) => f32::from(pt.y) / 24.0,
            };
            if dy.abs() > f32::EPSILON {
                cx.stop_propagation();
                let step = if dy > 0.0 {
                    VOLUME_WHEEL_STEP
                } else {
                    -VOLUME_WHEEL_STEP
                };
                entity_wheel.update(cx, |p, cx| p.adjust_volume_by(&app_wheel, step, cx));
            }
        })
        .child(slider)
        .child(speaker)
        .into_any_element()
}
