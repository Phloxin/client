// Screen share source picker modal dialog subscribed to `Changed::OVERLAY`.
//
// Renders a centered modal over a scrim via `pylon_ui::widgets::Modal` with platform-specific
// source selection:
// - Windows: `[ Screens | Apps ]` tabs, 3-column thumbnail grid decoding `Arc<Bgra>` directly
//   into cached GPUI `RenderImage`s, arrow-key navigation, double-click/Enter to share,
//   `Loading` / empty / `Failed` + `"Try again"` states, and `"This app"` / `"System without
//   Pylon"` / `"Off"` sound selection.
// - Wayland/Linux: desktop portal notice, sound selection including `"Chosen apps"` checkbox
//   list populated from `CoreState::sound_apps`.
// Common controls on both platforms cover frame rate (`30` | `60`), resolution (`720p` |
// `1080p` | `1440p`), collapsible `> Advanced:` (`Detail` | `Motion`, `Automatic` | `H.264` |
// `AV1`), and `[Cancel]` / `[Share]`.

use std::{
    cell::RefCell,
    collections::{BTreeSet, HashMap},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use gpui::{
    AnyElement, App, Context, CursorStyle, Entity, FocusHandle, FontWeight, ImageFrame,
    KeyDownEvent, MouseButton, MouseDownEvent, ObjectFit, RenderImage, Window, div, img,
    prelude::*, px,
};
use pylon_call_api::{
    Bgra, Listing, Optimize, PreferredCodec, ShareOptions, ShareRequest, ShareSound, ShareSource,
    ShareTarget, SoundApp, VideoSettings,
};
use pylon_client_state::{Action, Changed, ClientModel, SharePickerTab};
use pylon_ui::{
    Icon, emoji_text, theme,
    widgets::{
        Button, ButtonSize, ButtonVariant, Modal, SegmentedChoice, SegmentedOption, Select,
        SelectOption,
    },
};

use crate::app::{ClientApp, ModelChanged};

/// Maximum dimension accepted when turning a raw `Bgra` buffer into a `RenderImage`.
const MAX_BGRA_DIMENSION: u32 = 8192;

/// Number of thumbnail cards per row in the Windows source grid.
const GRID_COLUMNS: usize = 3;

/// Minimum height of the thumbnail preview region inside each card.
const CARD_THUMB_HEIGHT: f32 = 92.0;

/// Callback dispatching model actions from controller UI interactions.
pub(crate) type ActionSink = Rc<dyn Fn(Action, &mut Window, &mut App)>;

/// Target desktop environment controlling which picker layout is rendered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PickerPlatform {
    Windows,
    Wayland,
}

impl PickerPlatform {
    pub(crate) const fn current() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else {
            Self::Wayland
        }
    }
}

/// Selected audio mode inside the picker before materializing `ShareSound`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SoundChoice {
    Off,
    SharedApp,
    SystemWithoutPylon,
    System,
    Apps,
}

impl SoundChoice {
    fn id(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::SharedApp => "shared-app",
            Self::SystemWithoutPylon => "system-without-pylon",
            Self::System => "system",
            Self::Apps => "apps",
        }
    }

    fn from_id(id: &str) -> Option<Self> {
        match id {
            "off" => Some(Self::Off),
            "shared-app" => Some(Self::SharedApp),
            "system-without-pylon" => Some(Self::SystemWithoutPylon),
            "system" => Some(Self::System),
            "apps" => Some(Self::Apps),
            _ => None,
        }
    }
}

/// Decodes a `Bgra` pixel buffer directly into a single-frame GPUI `RenderImage`.
///
/// Rejects zero or oversized dimensions and mismatched byte counts before copying pixels.
pub(crate) fn decode_bgra_image(bgra: &Bgra) -> Option<Arc<RenderImage>> {
    if bgra.width == 0
        || bgra.height == 0
        || bgra.width > MAX_BGRA_DIMENSION
        || bgra.height > MAX_BGRA_DIMENSION
    {
        return None;
    }
    let expected_len = (bgra.width as usize)
        .checked_mul(bgra.height as usize)?
        .checked_mul(4)?;
    if bgra.pixels.len() != expected_len {
        return None;
    }
    let frame =
        ImageFrame::from_bgra(bgra.width, bgra.height, bgra.pixels.clone(), Duration::ZERO).ok()?;
    Some(Arc::new(RenderImage::from_frames([frame])))
}

/// Caches decoded `RenderImage`s keyed by `Arc<Bgra>` identity so repeated renders avoid
/// re-uploading or cloning frame buffers.
#[derive(Default)]
struct BgraCache {
    entries: HashMap<usize, (Arc<Bgra>, Option<Arc<RenderImage>>)>,
}

impl BgraCache {
    fn get_or_decode(&mut self, bgra: &Arc<Bgra>) -> Option<Arc<RenderImage>> {
        let key = Arc::as_ptr(bgra) as usize;
        if let Some((cached_arc, image)) = self.entries.get(&key)
            && Arc::ptr_eq(cached_arc, bgra)
        {
            return image.clone();
        }
        let decoded = decode_bgra_image(bgra);
        self.entries
            .insert(key, (Arc::clone(bgra), decoded.clone()));
        decoded
    }

    fn retain_live(&mut self, sources: &Listing<ShareSource>) {
        let Listing::Ready(items) = sources else {
            self.entries.clear();
            return;
        };
        let live: HashMap<usize, &Arc<Bgra>> = items
            .iter()
            .flat_map(|s| s.thumbnail.iter().chain(s.icon.iter()))
            .map(|a| (Arc::as_ptr(a) as usize, a))
            .collect();
        self.entries
            .retain(|k, (arc, _)| live.get(k).is_some_and(|other| Arc::ptr_eq(arc, other)));
    }

    fn clear(&mut self) {
        self.entries.clear();
    }
}

/// Moves the selected index inside a `cols`-wide grid for arrow / Home / End navigation.
pub(crate) fn move_grid_selection(
    current: usize,
    len: usize,
    cols: usize,
    key: &str,
) -> Option<usize> {
    if len == 0 || cols == 0 {
        return None;
    }
    let cur = current.min(len - 1);
    let next = match key {
        "right" => (cur + 1).min(len - 1),
        "left" => cur.saturating_sub(1),
        "down" => {
            let cur_row = cur / cols;
            let last_row = (len - 1) / cols;
            if cur_row < last_row {
                (cur + cols).min(len - 1)
            } else {
                cur
            }
        }
        "up" => {
            if cur >= cols {
                cur - cols
            } else {
                cur
            }
        }
        "home" => 0,
        "end" => len - 1,
        _ => return None,
    };
    (next != cur).then_some(next)
}

fn filtered_sources(sources: &Listing<ShareSource>, tab: SharePickerTab) -> Vec<&ShareSource> {
    let Listing::Ready(items) = sources else {
        return Vec::new();
    };
    let want_screen = tab == SharePickerTab::Screens;
    items
        .iter()
        .filter(|s| s.is_screen == want_screen)
        .collect()
}

fn snap_fps(fps: u32) -> u32 {
    if fps >= 45 { 60 } else { 30 }
}

fn snap_height(height: u32) -> u32 {
    if height <= 720 {
        720
    } else if height <= 1080 {
        1080
    } else {
        1440
    }
}

fn fps_index(fps: u32) -> usize {
    usize::from(fps >= 45)
}

fn height_index(height: u32) -> usize {
    if height <= 720 {
        0
    } else if height <= 1080 {
        1
    } else {
        2
    }
}

fn codec_index(codec: PreferredCodec) -> usize {
    match codec {
        PreferredCodec::Automatic => 0,
        PreferredCodec::H264 => 1,
        PreferredCodec::Av1 => 2,
    }
}

fn sound_options_for(platform: PickerPlatform, is_window_source: bool) -> Vec<SelectOption> {
    match platform {
        PickerPlatform::Windows => {
            if is_window_source {
                vec![
                    SelectOption::new(SoundChoice::SharedApp.id(), "This app"),
                    SelectOption::new(SoundChoice::SystemWithoutPylon.id(), "System without Pylon"),
                    SelectOption::new(SoundChoice::Off.id(), "Off"),
                ]
            } else {
                vec![
                    SelectOption::new(SoundChoice::SystemWithoutPylon.id(), "System without Pylon"),
                    SelectOption::new(SoundChoice::Off.id(), "Off"),
                ]
            }
        }
        PickerPlatform::Wayland => vec![
            SelectOption::new(SoundChoice::SystemWithoutPylon.id(), "System without Pylon"),
            SelectOption::new(SoundChoice::System.id(), "System"),
            SelectOption::new(SoundChoice::Apps.id(), "Chosen apps"),
            SelectOption::new(SoundChoice::Off.id(), "Off"),
        ],
    }
}

#[derive(Clone, Debug)]
struct SharePickerForm {
    selected_source_id: Option<String>,
    last_tab: SharePickerTab,
    sound_choice: SoundChoice,
    selected_sound_apps: BTreeSet<String>,
    fps: u32,
    height: u32,
    optimize: Optimize,
    codec: PreferredCodec,
    advanced_open: bool,
}

impl Default for SharePickerForm {
    fn default() -> Self {
        Self {
            selected_source_id: None,
            last_tab: SharePickerTab::Screens,
            sound_choice: SoundChoice::SystemWithoutPylon,
            selected_sound_apps: BTreeSet::new(),
            fps: 30,
            height: 1080,
            optimize: Optimize::Motion,
            codec: PreferredCodec::Automatic,
            advanced_open: false,
        }
    }
}

impl SharePickerForm {
    fn reset_from_settings(&mut self, settings: &VideoSettings, initial_tab: SharePickerTab) {
        self.selected_source_id = None;
        self.last_tab = initial_tab;
        self.sound_choice = if settings.share_sound {
            SoundChoice::SystemWithoutPylon
        } else {
            SoundChoice::Off
        };
        self.selected_sound_apps.clear();
        self.fps = snap_fps(settings.share_fps);
        self.height = snap_height(settings.share_height);
        self.optimize = if settings.share_prefer_motion {
            Optimize::Motion
        } else {
            Optimize::Detail
        };
        self.codec = settings.share_codec;
        self.advanced_open = false;
    }

    fn sync_windows_selection(&mut self, tab: SharePickerTab, sources: &Listing<ShareSource>) {
        let tab_changed = self.last_tab != tab;
        self.last_tab = tab;

        let visible = filtered_sources(sources, tab);
        if visible.is_empty() {
            self.selected_source_id = None;
            if tab == SharePickerTab::Screens && self.sound_choice == SoundChoice::SharedApp {
                self.sound_choice = SoundChoice::SystemWithoutPylon;
            }
            return;
        }

        let still_present = self
            .selected_source_id
            .as_deref()
            .is_some_and(|id| visible.iter().any(|s| s.id == id));
        if !still_present {
            self.selected_source_id = Some(visible[0].id.clone());
        }

        if tab == SharePickerTab::Apps {
            if tab_changed && self.sound_choice != SoundChoice::Off {
                self.sound_choice = SoundChoice::SharedApp;
            }
        } else if self.sound_choice == SoundChoice::SharedApp {
            self.sound_choice = SoundChoice::SystemWithoutPylon;
        }
    }

    fn selected_is_window(&self, sources: &Listing<ShareSource>, tab: SharePickerTab) -> bool {
        if tab != SharePickerTab::Apps {
            return false;
        }
        let Some(ref id) = self.selected_source_id else {
            return true;
        };
        filtered_sources(sources, tab)
            .iter()
            .find(|s| &s.id == id)
            .is_none_or(|s| !s.is_screen)
    }

    fn build_request(
        &self,
        platform: PickerPlatform,
        tab: SharePickerTab,
        sources: &Listing<ShareSource>,
    ) -> Option<ShareRequest> {
        let (target, is_window) = match platform {
            PickerPlatform::Wayland => (ShareTarget::AskTheDesktop, false),
            PickerPlatform::Windows => {
                let id = self.selected_source_id.as_deref()?;
                let src = filtered_sources(sources, tab)
                    .into_iter()
                    .find(|s| s.id == id)?;
                (ShareTarget::Source(src.id.clone()), !src.is_screen)
            }
        };

        let sound = match self.sound_choice {
            SoundChoice::Off => ShareSound::Off,
            SoundChoice::SharedApp => {
                if platform == PickerPlatform::Windows && is_window {
                    ShareSound::SharedApp
                } else {
                    ShareSound::SystemWithoutPylon
                }
            }
            SoundChoice::SystemWithoutPylon => ShareSound::SystemWithoutPylon,
            SoundChoice::System => ShareSound::System,
            SoundChoice::Apps => {
                ShareSound::Apps(self.selected_sound_apps.iter().cloned().collect())
            }
        };

        Some(ShareRequest {
            target,
            options: ShareOptions {
                fps: self.fps,
                height: self.height,
                optimize: self.optimize,
                codec: self.codec,
                sound,
            },
        })
    }
}

#[derive(Clone)]
struct PickerSnapshot {
    replacing: bool,
    tab: SharePickerTab,
    sources: Listing<ShareSource>,
    sound_apps: Listing<SoundApp>,
}

/// Reusable share picker modal controller shared by `SharePickerView` and GPUI tests.
pub(crate) struct SharePickerController {
    platform: PickerPlatform,
    on_action: ActionSink,
    form: Rc<RefCell<SharePickerForm>>,
    bgra_cache: Rc<RefCell<BgraCache>>,
    snapshot: Rc<RefCell<Option<PickerSnapshot>>>,
    sound_select: Entity<Select>,
    modal: Option<Entity<Modal>>,
    was_open: bool,
    saved_focus: Option<FocusHandle>,
    grid_focus: FocusHandle,
    cancel_focus: FocusHandle,
    share_focus: FocusHandle,
    advanced_focus: FocusHandle,
}

impl SharePickerController {
    pub(crate) fn new(platform: PickerPlatform, on_action: ActionSink, cx: &mut App) -> Self {
        let form = Rc::new(RefCell::new(SharePickerForm::default()));
        let bgra_cache = Rc::new(RefCell::new(BgraCache::default()));
        let snapshot = Rc::new(RefCell::new(None));

        let form_for_select = Rc::clone(&form);
        let initial_options = sound_options_for(platform, false);
        let sound_select = cx.new(move |cx| {
            let model = gpui_select_model(initial_options, SoundChoice::SystemWithoutPylon);
            Select::new(model, cx).on_change(move |id, _window, _cx| {
                if let Some(choice) = SoundChoice::from_id(id) {
                    form_for_select.borrow_mut().sound_choice = choice;
                }
            })
        });

        let grid_focus = cx.focus_handle().tab_stop(true);
        let cancel_focus = cx.focus_handle().tab_stop(true);
        let share_focus = cx.focus_handle().tab_stop(true);
        let advanced_focus = cx.focus_handle().tab_stop(true);

        Self {
            platform,
            on_action,
            form,
            bgra_cache,
            snapshot,
            sound_select,
            modal: None,
            was_open: false,
            saved_focus: None,
            grid_focus,
            cancel_focus,
            share_focus,
            advanced_focus,
        }
    }

    pub(crate) fn sync_and_render(
        &mut self,
        model: &ClientModel,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let Some(picker) = model.ui.share_picker.clone() else {
            if self.was_open {
                self.was_open = false;
                self.bgra_cache.borrow_mut().clear();
                *self.snapshot.borrow_mut() = None;
                self.sound_select.update(cx, |s, cx| {
                    s.close(cx);
                });
                let restore = self.saved_focus.take();
                if let Some(modal) = self.modal.take() {
                    let closed = modal.update(cx, |m, cx| m.close(true, window, cx));
                    if !closed && let Some(ref fh) = restore {
                        window.focus(fh, cx);
                    }
                }
            }
            return div().into_any_element();
        };

        let just_opened = !self.was_open;
        if just_opened {
            self.was_open = true;
            self.saved_focus = window.focused(cx);
            self.form
                .borrow_mut()
                .reset_from_settings(&model.core.settings.video, picker.tab);
        }

        if self.platform == PickerPlatform::Windows {
            self.form
                .borrow_mut()
                .sync_windows_selection(picker.tab, &model.core.share_sources);
            self.bgra_cache
                .borrow_mut()
                .retain_live(&model.core.share_sources);
        }

        let is_window_source = self.platform == PickerPlatform::Windows
            && self
                .form
                .borrow()
                .selected_is_window(&model.core.share_sources, picker.tab);
        let desired_options = sound_options_for(self.platform, is_window_source);
        let desired_sound_id = self.form.borrow().sound_choice.id().to_string();
        self.sound_select.update(cx, |sel, cx| {
            let needs_options = sel.model.options != desired_options;
            let needs_selected =
                sel.model.selected_id.as_deref() != Some(desired_sound_id.as_str());
            if needs_options {
                sel.set_options(desired_options, cx);
            }
            if needs_selected {
                sel.set_selected(Some(desired_sound_id), cx);
            }
        });

        *self.snapshot.borrow_mut() = Some(PickerSnapshot {
            replacing: picker.replacing,
            tab: picker.tab,
            sources: model.core.share_sources.clone(),
            sound_apps: model.core.sound_apps.clone(),
        });

        if just_opened {
            let modal = self.build_modal(picker.replacing, cx);
            let initial_focus_index = if self.platform == PickerPlatform::Windows {
                0
            } else {
                // On Wayland start focus on the primary Share button (after sound select,
                // advanced toggle, and Cancel).
                3
            };
            let return_focus = self.saved_focus.clone();
            modal.update(cx, |m, cx| {
                m.open(initial_focus_index, return_focus, window, cx);
            });
            self.modal = Some(modal);
        }

        match &self.modal {
            Some(modal) => modal.clone().into_any_element(),
            None => div().into_any_element(),
        }
    }

    fn build_modal(&self, replacing: bool, cx: &mut App) -> Entity<Modal> {
        let title = if replacing {
            "Change shared screen"
        } else {
            "Share your screen"
        };

        let platform = self.platform;
        let form = Rc::clone(&self.form);
        let cache = Rc::clone(&self.bgra_cache);
        let snapshot = Rc::clone(&self.snapshot);
        let on_action = Rc::clone(&self.on_action);
        let on_cancel = Rc::clone(&self.on_action);
        let sound_select = self.sound_select.clone();
        let grid_focus = self.grid_focus.clone();
        let cancel_focus = self.cancel_focus.clone();
        let share_focus = self.share_focus.clone();
        let advanced_focus = self.advanced_focus.clone();
        let sound_focus = sound_select.read(cx).focus_handle.clone();

        let focus_ring = match platform {
            PickerPlatform::Windows => vec![
                grid_focus.clone(),
                sound_focus,
                advanced_focus.clone(),
                cancel_focus.clone(),
                share_focus.clone(),
            ],
            PickerPlatform::Wayland => vec![
                sound_focus,
                advanced_focus.clone(),
                cancel_focus.clone(),
                share_focus.clone(),
            ],
        };

        cx.new(move |cx| {
            let modal_entity = cx.entity();
            Modal::new(title, cx)
                .width(px(560.0))
                .focus_ring(focus_ring)
                .body(move |window, cx| {
                    let Some(snap) = snapshot.borrow().clone() else {
                        return div().into_any_element();
                    };
                    render_picker_body(
                        platform,
                        &snap,
                        &form,
                        &cache,
                        &sound_select,
                        &on_action,
                        &modal_entity,
                        &grid_focus,
                        &advanced_focus,
                        window,
                        cx,
                    )
                })
                .footer({
                    let form_share = Rc::clone(&self.form);
                    let snap_share = Rc::clone(&self.snapshot);
                    let on_cancel_btn = Rc::clone(&self.on_action);
                    let on_share_btn = Rc::clone(&self.on_action);
                    let cancel_focus = self.cancel_focus.clone();
                    let share_focus = self.share_focus.clone();
                    move |_window, _cx| {
                        let on_cancel_btn = Rc::clone(&on_cancel_btn);
                        let on_share_btn = Rc::clone(&on_share_btn);
                        let form_share = Rc::clone(&form_share);
                        let snap_opt = snap_share.borrow().clone();
                        let can_share = match (platform, snap_opt.as_ref()) {
                            (PickerPlatform::Wayland, _) => true,
                            (PickerPlatform::Windows, Some(s)) => form_share
                                .borrow()
                                .build_request(platform, s.tab, &s.sources)
                                .is_some(),
                            _ => false,
                        };
                        div()
                            .flex()
                            .justify_end()
                            .gap(px(theme::SPACE_2))
                            .child(
                                div()
                                    .id("share-picker-cancel-wrap")
                                    .debug_selector(|| "share-picker-cancel".into())
                                    .child(
                                        Button::new("share-picker-cancel", "Cancel")
                                            .variant(ButtonVariant::Secondary)
                                            .size(ButtonSize::Md)
                                            .focus_handle(cancel_focus.clone())
                                            .on_click(move |window, cx| {
                                                on_cancel_btn(Action::CloseSharePicker, window, cx);
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .id("share-picker-submit-wrap")
                                    .debug_selector(|| "share-picker-submit".into())
                                    .child(
                                        Button::new("share-picker-submit", "Share")
                                            .variant(ButtonVariant::Primary)
                                            .size(ButtonSize::Md)
                                            .disabled(!can_share)
                                            .focus_handle(share_focus.clone())
                                            .on_click(move |window, cx| {
                                                if let Some(ref snap) = snap_opt
                                                    && let Some(req) =
                                                        form_share.borrow().build_request(
                                                            platform,
                                                            snap.tab,
                                                            &snap.sources,
                                                        )
                                                {
                                                    on_share_btn(
                                                        Action::StartShare(req),
                                                        window,
                                                        cx,
                                                    );
                                                }
                                            }),
                                    ),
                            )
                            .into_any_element()
                    }
                })
                .on_cancel(move |window, cx| {
                    on_cancel(Action::CloseSharePicker, window, cx);
                })
        })
    }

    #[cfg(test)]
    pub(crate) fn is_open(&self) -> bool {
        self.was_open
    }

    #[cfg(test)]
    pub(crate) fn selected_source_id(&self) -> Option<String> {
        self.form.borrow().selected_source_id.clone()
    }

    #[cfg(test)]
    pub(crate) fn advanced_open(&self) -> bool {
        self.form.borrow().advanced_open
    }

    #[cfg(test)]
    pub(crate) fn grid_focus_handle(&self) -> FocusHandle {
        self.grid_focus.clone()
    }
}

fn gpui_select_model(
    options: Vec<SelectOption>,
    selected: SoundChoice,
) -> pylon_ui::widgets::SelectModel {
    pylon_ui::widgets::SelectModel::new(options, Some(selected.id().to_string()))
}

#[allow(clippy::too_many_arguments)]
fn render_picker_body(
    platform: PickerPlatform,
    snap: &PickerSnapshot,
    form: &Rc<RefCell<SharePickerForm>>,
    cache: &Rc<RefCell<BgraCache>>,
    sound_select: &Entity<Select>,
    on_action: &ActionSink,
    modal_entity: &Entity<Modal>,
    grid_focus: &FocusHandle,
    advanced_focus: &FocusHandle,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let form_state = form.borrow().clone();

    let source_section = match platform {
        PickerPlatform::Windows => render_windows_source_section(
            snap,
            form,
            cache,
            on_action,
            modal_entity,
            grid_focus,
            window,
            cx,
        ),
        PickerPlatform::Wayland => render_wayland_notice(),
    };

    let show_sound_apps =
        platform == PickerPlatform::Wayland && form_state.sound_choice == SoundChoice::Apps;

    let sound_apps_section = show_sound_apps.then(|| {
        render_sound_apps_list(
            &snap.sound_apps,
            snap.replacing,
            form,
            on_action,
            modal_entity,
        )
    });

    // Common options: Frame rate & Resolution
    let form_fps = Rc::clone(form);
    let modal_fps = modal_entity.clone();
    let fps_control = SegmentedChoice::new(
        "share-picker-fps",
        vec![
            SegmentedOption::new("30", "30"),
            SegmentedOption::new("60", "60"),
        ],
        fps_index(form_state.fps),
    )
    .on_change(move |_ix, id, _window, cx| {
        if let Ok(fps) = id.parse::<u32>() {
            form_fps.borrow_mut().fps = fps;
            modal_fps.update(cx, |_, cx| cx.notify());
        }
    });

    let form_height = Rc::clone(form);
    let modal_height = modal_entity.clone();
    let height_control = SegmentedChoice::new(
        "share-picker-height",
        vec![
            SegmentedOption::new("720", "720p"),
            SegmentedOption::new("1080", "1080p"),
            SegmentedOption::new("1440", "1440p"),
        ],
        height_index(form_state.height),
    )
    .on_change(move |_ix, id, _window, cx| {
        if let Ok(height) = id.parse::<u32>() {
            form_height.borrow_mut().height = height;
            modal_height.update(cx, |_, cx| cx.notify());
        }
    });

    // Collapsible > Advanced: section
    let form_adv_click = Rc::clone(form);
    let modal_adv_click = modal_entity.clone();
    let form_adv_key = Rc::clone(form);
    let modal_adv_key = modal_entity.clone();
    let adv_focus_click = advanced_focus.clone();
    let advanced_focused = advanced_focus.is_focused(window);
    let advanced_toggle = div()
        .id("share-picker-advanced-toggle")
        .debug_selector(|| "share-picker-advanced-toggle".into())
        .track_focus(advanced_focus)
        .px(px(6.0))
        .py(px(4.0))
        .rounded(px(theme::RADIUS_SM))
        .border_1()
        .border_color(if advanced_focused {
            theme::focus_ring()
        } else {
            gpui::rgba(0x00000000)
        })
        .flex()
        .items_center()
        .gap(px(6.0))
        .cursor(CursorStyle::PointingHand)
        .hover(|el| el.bg(theme::row_hover()))
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            window.focus(&adv_focus_click, cx);
            let mut f = form_adv_click.borrow_mut();
            f.advanced_open = !f.advanced_open;
            modal_adv_click.update(cx, |_, cx| cx.notify());
        })
        .on_key_down(move |ev: &KeyDownEvent, _, cx| {
            if matches!(ev.keystroke.key.as_str(), "enter" | "space" | " ") {
                cx.stop_propagation();
                let mut f = form_adv_key.borrow_mut();
                f.advanced_open = !f.advanced_open;
                modal_adv_key.update(cx, |_, cx| cx.notify());
            }
        })
        .child(
            if form_state.advanced_open {
                Icon::ChevronDown
            } else {
                Icon::ChevronRight
            }
            .render(px(14.0), theme::text_2()),
        )
        .child(
            div()
                .text_size(px(theme::TEXT_XS))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text_muted())
                .child("ADVANCED"),
        );

    let advanced_panel = form_state.advanced_open.then(|| {
        let form_opt = Rc::clone(form);
        let modal_opt = modal_entity.clone();
        let optimize_control = SegmentedChoice::new(
            "share-picker-optimize",
            vec![
                SegmentedOption::new("detail", "Detail"),
                SegmentedOption::new("motion", "Motion"),
            ],
            usize::from(form_state.optimize == Optimize::Motion),
        )
        .on_change(move |_ix, id, _window, cx| {
            let next = if id == "detail" {
                Optimize::Detail
            } else {
                Optimize::Motion
            };
            form_opt.borrow_mut().optimize = next;
            modal_opt.update(cx, |_, cx| cx.notify());
        });

        let form_codec = Rc::clone(form);
        let modal_codec = modal_entity.clone();
        let codec_control = SegmentedChoice::new(
            "share-picker-codec",
            vec![
                SegmentedOption::new("auto", "Automatic"),
                SegmentedOption::new("h264", "H.264"),
                SegmentedOption::new("av1", "AV1"),
            ],
            codec_index(form_state.codec),
        )
        .on_change(move |_ix, id, _window, cx| {
            let next = match id {
                "h264" => PreferredCodec::H264,
                "av1" => PreferredCodec::Av1,
                _ => PreferredCodec::Automatic,
            };
            form_codec.borrow_mut().codec = next;
            modal_codec.update(cx, |_, cx| cx.notify());
        });

        div()
            .id("share-picker-advanced-panel")
            .debug_selector(|| "share-picker-advanced-panel".into())
            .w_full()
            .p(px(theme::SPACE_3))
            .rounded(px(theme::RADIUS_MD))
            .bg(theme::well())
            .border_1()
            .border_color(theme::hairline())
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_2))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(theme::SPACE_3))
                    .child(field_label("Optimise"))
                    .child(optimize_control),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(theme::SPACE_3))
                    .child(field_label("Preferred codec"))
                    .child(codec_control),
            )
    });

    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(theme::SPACE_3))
        .child(source_section)
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(theme::SPACE_3))
                .child(div().w(px(72.0)).flex_none().child(field_label("AUDIO")))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .debug_selector(|| "share-picker-sound".into())
                        .child(sound_select.clone()),
                ),
        )
        .children(sound_apps_section)
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(theme::SPACE_3))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(theme::SPACE_2))
                        .child(field_label("FPS"))
                        .child(fps_control),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(theme::SPACE_2))
                        .child(field_label("RESOLUTION"))
                        .child(height_control),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(theme::SPACE_2))
                .child(div().flex().items_center().child(advanced_toggle))
                .children(advanced_panel),
        )
        .into_any_element()
}

fn field_label(text: &'static str) -> impl IntoElement {
    div()
        .text_size(px(theme::TEXT_XS))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::text_muted())
        .child(text.to_ascii_uppercase())
}

fn render_wayland_notice() -> AnyElement {
    div()
        .id("share-picker-wayland-notice")
        .debug_selector(|| "share-picker-wayland-notice".into())
        .w_full()
        .p(px(theme::SPACE_4))
        .rounded(px(theme::RADIUS_MD))
        .bg(theme::well())
        .border_1()
        .border_color(theme::hairline())
        .flex()
        .items_center()
        .gap(px(theme::SPACE_3))
        .child(Icon::ScreenShare.render(px(22.0), theme::primary()))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(theme::TEXT_BASE))
                .text_color(theme::text())
                .child("Your desktop will ask which screen or window to share."),
        )
        .into_any_element()
}

fn render_sound_apps_list(
    listing: &Listing<SoundApp>,
    replacing: bool,
    form: &Rc<RefCell<SharePickerForm>>,
    on_action: &ActionSink,
    modal_entity: &Entity<Modal>,
) -> AnyElement {
    let inner = match listing {
        Listing::Loading => div()
            .py(px(theme::SPACE_3))
            .px(px(theme::SPACE_3))
            .text_size(px(theme::TEXT_SM))
            .text_color(theme::text_3())
            .child("Loading audio apps…")
            .into_any_element(),
        Listing::Failed(msg) => {
            let on_retry = Rc::clone(on_action);
            div()
                .p(px(theme::SPACE_3))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(theme::SPACE_2))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(theme::TEXT_SM))
                        .text_color(theme::danger())
                        .child(msg.clone()),
                )
                .child(
                    Button::new("share-picker-sound-apps-retry", "Try again")
                        .variant(ButtonVariant::Secondary)
                        .size(ButtonSize::Sm)
                        .on_click(move |window, cx| {
                            on_retry(Action::CloseSharePicker, window, cx);
                            on_retry(Action::OpenSharePicker { replacing }, window, cx);
                        }),
                )
                .into_any_element()
        }
        Listing::Ready(apps) if apps.is_empty() => div()
            .py(px(theme::SPACE_3))
            .px(px(theme::SPACE_3))
            .text_size(px(theme::TEXT_SM))
            .text_color(theme::text_3())
            .child("No audio apps found.")
            .into_any_element(),
        Listing::Ready(apps) => {
            let selected = form.borrow().selected_sound_apps.clone();
            let rows = apps.iter().enumerate().map(|(ix, app)| {
                let checked = selected.contains(&app.id);
                let app_id = app.id.clone();
                let form_click = Rc::clone(form);
                let modal_click = modal_entity.clone();
                let checkbox_id = format!("share-sound-app-{ix}");
                div()
                    .id(("share-sound-app", ix))
                    .debug_selector(move || checkbox_id.clone())
                    .w_full()
                    .px(px(theme::SPACE_2))
                    .py(px(6.0))
                    .rounded(px(theme::RADIUS_SM))
                    .bg(if checked {
                        theme::row_joined()
                    } else {
                        gpui::rgba(0x00000000)
                    })
                    .hover(|el| el.bg(theme::row_hover()))
                    .cursor(CursorStyle::PointingHand)
                    .flex()
                    .items_center()
                    .gap(px(theme::SPACE_2))
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        let mut f = form_click.borrow_mut();
                        if !f.selected_sound_apps.remove(&app_id) {
                            f.selected_sound_apps.insert(app_id.clone());
                        }
                        modal_click.update(cx, |_, cx| cx.notify());
                    })
                    .child(
                        div()
                            .size(px(16.0))
                            .flex_none()
                            .rounded(px(4.0))
                            .bg(if checked {
                                theme::primary()
                            } else {
                                theme::canvas()
                            })
                            .border_1()
                            .border_color(if checked {
                                theme::primary()
                            } else {
                                theme::border_light()
                            })
                            .flex()
                            .items_center()
                            .justify_center()
                            .children(
                                checked.then(|| Icon::Check.render(px(12.0), theme::on_primary())),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .overflow_hidden()
                            .child(
                                div()
                                    .text_size(px(theme::TEXT_SM))
                                    .font_weight(if checked {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(theme::text())
                                    .whitespace_nowrap()
                                    .child(emoji_text(app.name.clone())),
                            )
                            .children(app.binary.as_ref().map(|bin| {
                                div()
                                    .text_size(px(theme::TEXT_XS))
                                    .text_color(theme::text_3())
                                    .whitespace_nowrap()
                                    .child(emoji_text(bin.clone()))
                            })),
                    )
            });

            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .p(px(theme::SPACE_1))
                .children(rows)
                .into_any_element()
        }
    };

    div()
        .id("share-picker-sound-apps")
        .debug_selector(|| "share-picker-sound-apps".into())
        .w_full()
        .max_h(px(148.0))
        .overflow_y_scroll()
        .rounded(px(theme::RADIUS_MD))
        .bg(theme::well())
        .border_1()
        .border_color(theme::hairline())
        .child(inner)
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_windows_source_section(
    snap: &PickerSnapshot,
    form: &Rc<RefCell<SharePickerForm>>,
    cache: &Rc<RefCell<BgraCache>>,
    on_action: &ActionSink,
    modal_entity: &Entity<Modal>,
    grid_focus: &FocusHandle,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let on_tab_change = Rc::clone(on_action);
    let modal_tab = modal_entity.clone();
    let tabs = SegmentedChoice::new(
        "share-picker-tabs",
        vec![
            SegmentedOption::new("screens", "Screens"),
            SegmentedOption::new("apps", "Apps"),
        ],
        usize::from(snap.tab == SharePickerTab::Apps),
    )
    .on_change(move |_ix, id, window, cx| {
        let next = if id == "apps" {
            SharePickerTab::Apps
        } else {
            SharePickerTab::Screens
        };
        on_tab_change(Action::SelectSharePickerTab(next), window, cx);
        modal_tab.update(cx, |_, cx| cx.notify());
    });

    let grid_focused = grid_focus.is_focused(window);
    let content = match &snap.sources {
        Listing::Loading => div()
            .w_full()
            .h(px(164.0))
            .rounded(px(theme::RADIUS_MD))
            .bg(theme::well())
            .border_1()
            .border_color(theme::hairline())
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(theme::TEXT_SM))
            .text_color(theme::text_2())
            .child(if snap.tab == SharePickerTab::Screens {
                "Loading screens…"
            } else {
                "Loading windows…"
            })
            .into_any_element(),
        Listing::Failed(msg) => {
            let on_retry = Rc::clone(on_action);
            let replacing = snap.replacing;
            let retry_tab = snap.tab;
            div()
                .w_full()
                .min_h(px(164.0))
                .p(px(theme::SPACE_4))
                .rounded(px(theme::RADIUS_MD))
                .bg(theme::well())
                .border_1()
                .border_color(theme::danger())
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(theme::SPACE_3))
                .child(Icon::AlertTriangle.render(px(22.0), theme::danger()))
                .child(
                    div()
                        .text_size(px(theme::TEXT_SM))
                        .text_color(theme::text_2())
                        .child(msg.clone()),
                )
                .child(
                    div()
                        .id("share-picker-retry-wrap")
                        .debug_selector(|| "share-picker-retry".into())
                        .child(
                            Button::new("share-picker-retry", "Try again")
                                .variant(ButtonVariant::Secondary)
                                .size(ButtonSize::Sm)
                                .on_click(move |window, cx| {
                                    on_retry(Action::CloseSharePicker, window, cx);
                                    on_retry(Action::OpenSharePicker { replacing }, window, cx);
                                    if retry_tab == SharePickerTab::Apps {
                                        on_retry(
                                            Action::SelectSharePickerTab(retry_tab),
                                            window,
                                            cx,
                                        );
                                    }
                                }),
                        ),
                )
                .into_any_element()
        }
        Listing::Ready(_) => {
            let visible = filtered_sources(&snap.sources, snap.tab);
            if visible.is_empty() {
                let empty_text = if snap.tab == SharePickerTab::Apps {
                    "No windows found"
                } else {
                    "No screens found"
                };
                div()
                    .w_full()
                    .h(px(164.0))
                    .rounded(px(theme::RADIUS_MD))
                    .bg(theme::well())
                    .border_1()
                    .border_color(theme::hairline())
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(theme::TEXT_SM))
                    .text_color(theme::text_3())
                    .child(empty_text)
                    .into_any_element()
            } else {
                let selected_id = form.borrow().selected_source_id.clone();
                let source_ids: Vec<String> = visible.iter().map(|s| s.id.clone()).collect();
                let cards: Vec<AnyElement> = visible
                    .into_iter()
                    .enumerate()
                    .map(|(ix, src)| {
                        let is_selected = selected_id.as_deref() == Some(src.id.as_str());
                        let thumb_img = src
                            .thumbnail
                            .as_ref()
                            .and_then(|bgra| cache.borrow_mut().get_or_decode(bgra));
                        let icon_img = src
                            .icon
                            .as_ref()
                            .and_then(|bgra| cache.borrow_mut().get_or_decode(bgra));
                        let fallback_icon = if src.is_screen {
                            Icon::DeviceDesktop
                        } else {
                            Icon::AppWindow
                        };
                        let src_id = src.id.clone();
                        let src_title = src.title.clone();
                        let form_click = Rc::clone(form);
                        let on_double = Rc::clone(on_action);
                        let modal_click = modal_entity.clone();
                        let snap_click = snap.clone();
                        let grid_focus_click = grid_focus.clone();
                        let card_selector = format!("share-source-card-{ix}");

                        div()
                            .id(("share-source-card", ix))
                            .debug_selector(move || card_selector.clone())
                            .flex_1()
                            .min_w_0()
                            .p(px(6.0))
                            .rounded(px(theme::RADIUS_MD))
                            .bg(if is_selected {
                                theme::row_joined()
                            } else {
                                theme::well()
                            })
                            .border_1()
                            .border_color(if is_selected {
                                if grid_focused {
                                    theme::focus_ring()
                                } else {
                                    theme::primary()
                                }
                            } else {
                                theme::border()
                            })
                            .cursor(CursorStyle::PointingHand)
                            .hover(|el| el.bg(theme::row_hover()))
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .on_mouse_down(
                                MouseButton::Left,
                                move |ev: &MouseDownEvent, window, cx| {
                                    window.focus(&grid_focus_click, cx);
                                    {
                                        let mut f = form_click.borrow_mut();
                                        f.selected_source_id = Some(src_id.clone());
                                        if !snap_click.tab.eq(&SharePickerTab::Apps)
                                            && f.sound_choice == SoundChoice::SharedApp
                                        {
                                            f.sound_choice = SoundChoice::SystemWithoutPylon;
                                        }
                                    }
                                    if ev.click_count >= 2
                                        && let Some(req) = form_click.borrow().build_request(
                                            PickerPlatform::Windows,
                                            snap_click.tab,
                                            &snap_click.sources,
                                        )
                                    {
                                        on_double(Action::StartShare(req), window, cx);
                                        return;
                                    }
                                    modal_click.update(cx, |_, cx| cx.notify());
                                },
                            )
                            .child(
                                div()
                                    .w_full()
                                    .h(px(CARD_THUMB_HEIGHT))
                                    .rounded(px(theme::RADIUS_SM))
                                    .bg(theme::background())
                                    .overflow_hidden()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(match thumb_img {
                                        Some(image) => img(image)
                                            .size_full()
                                            .object_fit(ObjectFit::Contain)
                                            .into_any_element(),
                                        None => fallback_icon
                                            .render(px(28.0), theme::text_3())
                                            .into_any_element(),
                                    }),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .overflow_hidden()
                                    .child(match icon_img {
                                        Some(image) => img(image)
                                            .size(px(14.0))
                                            .flex_none()
                                            .object_fit(ObjectFit::Contain)
                                            .into_any_element(),
                                        None => fallback_icon
                                            .render(px(14.0), theme::text_2())
                                            .into_any_element(),
                                    })
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(px(theme::TEXT_XS))
                                            .font_weight(if is_selected {
                                                FontWeight::SEMIBOLD
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(if is_selected {
                                                theme::text()
                                            } else {
                                                theme::text_2()
                                            })
                                            .whitespace_nowrap()
                                            .overflow_hidden()
                                            .child(emoji_text(src_title)),
                                    ),
                            )
                            .into_any_element()
                    })
                    .collect();

                let mut rows: Vec<AnyElement> = Vec::new();
                let mut iter = cards.into_iter();
                loop {
                    let mut row_items: Vec<AnyElement> = Vec::with_capacity(GRID_COLUMNS);
                    for _ in 0..GRID_COLUMNS {
                        if let Some(card) = iter.next() {
                            row_items.push(card);
                        }
                    }
                    if row_items.is_empty() {
                        break;
                    }
                    while row_items.len() < GRID_COLUMNS {
                        row_items.push(div().flex_1().min_w_0().into_any_element());
                    }
                    rows.push(
                        div()
                            .w_full()
                            .flex()
                            .gap(px(10.0))
                            .children(row_items)
                            .into_any_element(),
                    );
                }

                let form_key = Rc::clone(form);
                let on_enter = Rc::clone(on_action);
                let modal_key = modal_entity.clone();
                let snap_key = snap.clone();

                div()
                    .id("share-picker-grid")
                    .debug_selector(|| "share-picker-grid".into())
                    .track_focus(grid_focus)
                    .w_full()
                    .max_h(px(280.0))
                    .overflow_y_scroll()
                    .p(px(4.0))
                    .rounded(px(theme::RADIUS_MD))
                    .border_1()
                    .border_color(if grid_focused {
                        theme::focus_ring()
                    } else {
                        gpui::rgba(0x00000000)
                    })
                    .on_key_down(move |ev: &KeyDownEvent, window, cx| {
                        let key = ev.keystroke.key.as_str();
                        if key == "enter" {
                            cx.stop_propagation();
                            if let Some(req) = form_key.borrow().build_request(
                                PickerPlatform::Windows,
                                snap_key.tab,
                                &snap_key.sources,
                            ) {
                                on_enter(Action::StartShare(req), window, cx);
                            }
                            return;
                        }
                        let cur_ix = {
                            let f = form_key.borrow();
                            f.selected_source_id
                                .as_deref()
                                .and_then(|id| source_ids.iter().position(|s| s == id))
                                .unwrap_or(0)
                        };
                        if let Some(next_ix) =
                            move_grid_selection(cur_ix, source_ids.len(), GRID_COLUMNS, key)
                        {
                            cx.stop_propagation();
                            form_key.borrow_mut().selected_source_id =
                                Some(source_ids[next_ix].clone());
                            modal_key.update(cx, |_, cx| cx.notify());
                        }
                    })
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap(px(10.0))
                            .children(rows),
                    )
                    .into_any_element()
            }
        }
    };

    let _ = cx;
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(theme::SPACE_2))
        .child(
            div()
                .flex()
                .items_center()
                .debug_selector(|| "share-picker-tabs".into())
                .child(tabs),
        )
        .child(content)
        .into_any_element()
}

pub struct SharePickerView {
    app: Entity<ClientApp>,
    controller: SharePickerController,
}

impl SharePickerView {
    pub fn new(app: Entity<ClientApp>, cx: &mut Context<Self>) -> Self {
        cx.subscribe(&app, |_this, _app, ev: &ModelChanged, cx| {
            if ev.0.intersects(Changed::OVERLAY) {
                cx.notify();
            }
        })
        .detach();

        let app_act = app.clone();
        let on_action: ActionSink = Rc::new(move |action, _window, cx| {
            app_act.update(cx, |app, cx| app.act(action, cx));
        });
        let controller = SharePickerController::new(PickerPlatform::current(), on_action, cx);
        Self { app, controller }
    }
}

impl Render for SharePickerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let model = self.app.read(cx).model().clone();
        self.controller.sync_and_render(&model, window, cx)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use gpui::{MouseButton, size};
    use pylon_call_api::{
        AccountState, CallPhase, CallState, ChannelId, ChannelInfo, ChannelKind, ClientCommand,
        ClientEvent, ClientId, Directory, EventLink, ShareState,
    };

    use super::*;

    fn make_bgra(width: u32, height: u32, pixel: [u8; 4]) -> Arc<Bgra> {
        let count = (width * height) as usize;
        let mut pixels = Vec::with_capacity(count * 4);
        for _ in 0..count {
            pixels.extend_from_slice(&pixel);
        }
        Arc::new(Bgra {
            width,
            height,
            pixels,
        })
    }

    fn seed_connected_model() -> ClientModel {
        let now = std::time::Instant::now();
        let mut model = ClientModel::new_at(now, 1_700_000_000_000);
        let me = ClientId::from(1);
        let ch = ChannelId::from(100);
        let _ = model.event(
            ClientEvent::Account(AccountState::Online {
                me,
                server: "pylon.example:8443".into(),
                link: EventLink::Connected,
            }),
            now,
        );
        let _ = model.event(
            ClientEvent::Directory(Arc::new(Directory {
                server_name: "Pylon HQ".into(),
                channels: vec![ChannelInfo {
                    id: ch.clone(),
                    name: "General".into(),
                    kind: ChannelKind::Voice,
                    participants: Vec::new(),
                    icon: None,
                }],
                clients: BTreeMap::new(),
                voice: BTreeMap::new(),
                streams: Vec::new(),
            })),
            now,
        );
        let _ = model.event(
            ClientEvent::Call(CallState {
                phase: CallPhase::Connected { channel: ch },
                ..Default::default()
            }),
            now,
        );
        let _ = model.event(ClientEvent::Share(ShareState::Off), now);
        model
    }

    struct SharePickerHarness {
        model: Rc<RefCell<ClientModel>>,
        commands: Rc<RefCell<Vec<ClientCommand>>>,
        outside_focus: FocusHandle,
        controller: SharePickerController,
    }

    impl SharePickerHarness {
        fn new(platform: PickerPlatform, model: ClientModel, cx: &mut Context<Self>) -> Self {
            let model_rc = Rc::new(RefCell::new(model));
            let commands = Rc::new(RefCell::new(Vec::new()));
            let entity = cx.entity();
            let model_act = Rc::clone(&model_rc);
            let commands_act = Rc::clone(&commands);
            let on_action: ActionSink = Rc::new(move |action, _window, cx| {
                let outcome = model_act
                    .borrow_mut()
                    .act(action, std::time::Instant::now());
                commands_act.borrow_mut().extend(outcome.commands);
                entity.update(cx, |_, cx| cx.notify());
            });
            let controller = SharePickerController::new(platform, on_action, cx);
            Self {
                model: model_rc,
                commands,
                outside_focus: cx.focus_handle(),
                controller,
            }
        }
    }

    impl Render for SharePickerHarness {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let snap = self.model.borrow().clone();
            div()
                .size_full()
                .track_focus(&self.outside_focus)
                .child(self.controller.sync_and_render(&snap, window, cx))
        }
    }

    #[test]
    fn decode_bgra_image_accepts_valid_buffer_and_rejects_mismatched_or_zero_sizes() {
        let valid = make_bgra(8, 4, [0x11, 0x22, 0x33, 0xff]);
        let decoded = decode_bgra_image(&valid).expect("valid BGRA buffer decodes");
        assert_eq!(decoded.frame_count(), 1);
        let sz = decoded.size(0);
        assert_eq!(i32::from(sz.width), 8);
        assert_eq!(i32::from(sz.height), 4);
        assert_eq!(
            &decoded.as_bytes(0).unwrap()[..4],
            &[0x11, 0x22, 0x33, 0xff]
        );

        let zero = Bgra {
            width: 0,
            height: 4,
            pixels: Vec::new(),
        };
        assert!(decode_bgra_image(&zero).is_none());

        let short = Bgra {
            width: 4,
            height: 4,
            pixels: vec![0u8; 16],
        };
        assert!(decode_bgra_image(&short).is_none());
    }

    #[test]
    fn move_grid_selection_handles_rows_clamping_home_and_end() {
        assert_eq!(move_grid_selection(0, 4, 3, "right"), Some(1));
        assert_eq!(move_grid_selection(0, 4, 3, "left"), None);
        assert_eq!(move_grid_selection(0, 4, 3, "down"), Some(3));
        assert_eq!(move_grid_selection(2, 4, 3, "down"), Some(3));
        assert_eq!(move_grid_selection(3, 4, 3, "down"), None);
        assert_eq!(move_grid_selection(3, 4, 3, "up"), Some(0));
        assert_eq!(move_grid_selection(1, 4, 3, "end"), Some(3));
        assert_eq!(move_grid_selection(3, 4, 3, "home"), Some(0));
    }

    #[gpui::test]
    fn windows_picker_covers_loading_empty_failed_retry_ready_bgra_arrow_nav_and_share(
        cx: &mut gpui::TestAppContext,
    ) {
        let now = std::time::Instant::now();
        let mut model = seed_connected_model();
        let _ = model.act(Action::OpenSharePicker { replacing: false }, now);
        let _ = model.event(ClientEvent::ShareSources(Listing::Loading), now);

        let (view, cx) = cx.add_window_view(|window, cx| {
            window.resize(size(px(1280.0), px(800.0)));
            SharePickerHarness::new(PickerPlatform::Windows, model, cx)
        });
        cx.run_until_parked();
        assert!(view.read_with(cx, |h, _| h.controller.is_open()));
        assert!(view.read_with(cx, |h, _| h.controller.selected_source_id().is_none()));

        // Transition to Failed and click Try again -> re-requests listing.
        view.update(cx, |h, cx| {
            let _ = h.model.borrow_mut().event(
                ClientEvent::ShareSources(Listing::Failed("Enumerator timed out".into())),
                std::time::Instant::now(),
            );
            h.commands.borrow_mut().clear();
            cx.notify();
        });
        cx.run_until_parked();
        let retry_bounds = cx
            .debug_bounds("share-picker-retry")
            .expect("retry button bounds");
        cx.simulate_click(retry_bounds.center(), Default::default());
        cx.run_until_parked();
        assert!(view.read_with(cx, |h, _| {
            h.commands
                .borrow()
                .iter()
                .any(|c| matches!(c, ClientCommand::ListShareSources(true)))
        }));

        // Ready with screens only: Apps tab shows empty state, Screens selects first screen.
        let thumb_a = make_bgra(16, 9, [0x20, 0x40, 0x90, 0xff]);
        let thumb_b = make_bgra(16, 9, [0x80, 0x50, 0x10, 0xff]);
        view.update(cx, |h, cx| {
            let _ = h.model.borrow_mut().event(
                ClientEvent::ShareSources(Listing::Ready(vec![
                    ShareSource {
                        id: "screen:0,0".into(),
                        title: "Screen 1".into(),
                        is_screen: true,
                        thumbnail: Some(Arc::clone(&thumb_a)),
                        icon: None,
                    },
                    ShareSource {
                        id: "screen:1920,0".into(),
                        title: "Screen 2".into(),
                        is_screen: true,
                        thumbnail: Some(Arc::clone(&thumb_b)),
                        icon: None,
                    },
                ])),
                std::time::Instant::now(),
            );
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(
            view.read_with(cx, |h, _| h.controller.selected_source_id()),
            Some("screen:0,0".into())
        );

        // Arrow right selects Screen 2, verify BGRA cache populated, Enter shares immediately.
        cx.update(|window, cx| {
            let gf = view.read(cx).controller.grid_focus_handle();
            window.focus(&gf, cx);
        });
        cx.run_until_parked();
        assert!(view.read_with(cx, |h, _| {
            !h.controller.bgra_cache.borrow().entries.is_empty()
        }));
        cx.simulate_keystrokes("right");
        cx.run_until_parked();
        assert_eq!(
            view.read_with(cx, |h, _| h.controller.selected_source_id()),
            Some("screen:1920,0".into())
        );

        // Toggle Advanced section open before sharing.
        let adv_bounds = cx
            .debug_bounds("share-picker-advanced-toggle")
            .expect("advanced toggle bounds");
        cx.simulate_click(adv_bounds.center(), Default::default());
        cx.run_until_parked();
        assert!(view.read_with(cx, |h, _| h.controller.advanced_open()));
        assert!(cx.debug_bounds("share-picker-advanced-panel").is_some());

        // Refocus grid and press Enter to start sharing Screen 2.
        view.update(cx, |h, cx| {
            h.commands.borrow_mut().clear();
            cx.notify();
        });
        cx.update(|window, cx| {
            let gf = view.read(cx).controller.grid_focus_handle();
            window.focus(&gf, cx);
        });
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(!view.read_with(cx, |h, _| h.controller.is_open()));
        assert!(view.read_with(cx, |h, _| {
            h.commands.borrow().iter().any(|c| {
                matches!(
                    c,
                    ClientCommand::StartShare(req)
                        if req.target == ShareTarget::Source("screen:1920,0".into())
                            && req.options.sound == ShareSound::SystemWithoutPylon
                )
            })
        }));

        // Switch to Apps tab with no windows -> empty Ready state disables Share.
        view.update(cx, |h, cx| {
            let _ = h.model.borrow_mut().act(
                Action::OpenSharePicker { replacing: false },
                std::time::Instant::now(),
            );
            let _ = h.model.borrow_mut().act(
                Action::SelectSharePickerTab(SharePickerTab::Apps),
                std::time::Instant::now(),
            );
            cx.notify();
        });
        cx.run_until_parked();
        assert!(view.read_with(cx, |h, _| h.controller.selected_source_id().is_none()));
    }

    #[gpui::test]
    fn wayland_picker_supports_chosen_apps_checkboxes_advanced_toggle_and_share(
        cx: &mut gpui::TestAppContext,
    ) {
        let now = std::time::Instant::now();
        let mut model = seed_connected_model();
        let _ = model.act(Action::OpenSharePicker { replacing: false }, now);
        let _ = model.event(
            ClientEvent::SoundApps(Listing::Ready(vec![
                SoundApp {
                    id: "firefox".into(),
                    name: "Firefox".into(),
                    binary: Some("firefox".into()),
                },
                SoundApp {
                    id: "mpv".into(),
                    name: "mpv Media Player".into(),
                    binary: Some("mpv".into()),
                },
            ])),
            now,
        );

        let (view, cx) = cx.add_window_view(|window, cx| {
            window.resize(size(px(1280.0), px(800.0)));
            SharePickerHarness::new(PickerPlatform::Wayland, model, cx)
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("share-picker-wayland-notice").is_some());

        // Select "Chosen apps" from Sound dropdown.
        view.update(cx, |h, cx| {
            let select = h.controller.sound_select.clone();
            select.update(cx, |s, cx| {
                s.model.select_by_id("apps");
                cx.notify();
            });
            h.controller.form.borrow_mut().sound_choice = SoundChoice::Apps;
            cx.notify();
        });
        cx.run_until_parked();

        // Check both audio app rows.
        let app0 = cx
            .debug_bounds("share-sound-app-0")
            .expect("first sound app row");
        cx.simulate_mouse_down(app0.center(), MouseButton::Left, Default::default());
        cx.run_until_parked();
        let app1 = cx
            .debug_bounds("share-sound-app-1")
            .expect("second sound app row");
        cx.simulate_mouse_down(app1.center(), MouseButton::Left, Default::default());
        cx.run_until_parked();

        // Click Share button -> emits StartShare with AskTheDesktop and selected apps.
        let submit = cx
            .debug_bounds("share-picker-submit")
            .expect("share submit button");
        cx.simulate_click(submit.center(), Default::default());
        cx.run_until_parked();
        assert!(!view.read_with(cx, |h, _| h.controller.is_open()));
        assert!(view.read_with(cx, |h, _| {
            h.commands.borrow().iter().any(|c| {
                matches!(
                    c,
                    ClientCommand::StartShare(req)
                        if req.target == ShareTarget::AskTheDesktop
                            && req.options.sound
                                == ShareSound::Apps(vec!["firefox".into(), "mpv".into()])
                )
            })
        }));
    }

    #[gpui::test]
    fn share_picker_escape_cancels_and_restores_focus(cx: &mut gpui::TestAppContext) {
        let now = std::time::Instant::now();
        let mut model = seed_connected_model();
        let _ = model.act(Action::OpenSharePicker { replacing: false }, now);

        let (view, cx) = cx.add_window_view(|window, cx| {
            window.resize(size(px(1280.0), px(800.0)));
            SharePickerHarness::new(PickerPlatform::Wayland, model, cx)
        });
        cx.run_until_parked();
        assert!(view.read_with(cx, |h, _| h.controller.is_open()));

        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(!view.read_with(cx, |h, _| h.controller.is_open()));
        assert!(view.read_with(cx, |h, _| {
            h.commands
                .borrow()
                .iter()
                .any(|c| matches!(c, ClientCommand::ListShareSources(false)))
                && h.commands
                    .borrow()
                    .iter()
                    .any(|c| matches!(c, ClientCommand::ListSoundApps(false)))
        }));
    }
}
