// Somebody's profile, or our own, a tab of its own: the hero (a banner in the picture's colour, the
// picture, the name, the status, what can be done with them, the status message), then what they are
// doing right now and their About me beside when they joined, their roles and groups, and what they run.
//
// Mounted by `pane_layout.rs` as the body of a pane whose front tab is a profile: made when the tab
// comes to the front, dropped when another takes its place.
//
// What the page says is `m.profile_view(&client, now)`, the picture `app.avatar_for_client(client)`.
// On our own profile the name, the status, the message, the About me and the picture are changed in
// place (`MeAction`); on another's there are the buttons to join, write, call and poke, and how loud
// we hear them. The menus of our status and picture are `menus/status.rs` and `menus/avatar.rs`.

mod editors;
mod hero;
mod now;
mod tags;
#[cfg(test)]
mod tests;

use std::{collections::HashMap, rc::Rc, sync::Arc, time::Instant};

use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, FontWeight, Global, ImageId, Rgba, ScrollHandle,
    SharedString, WeakEntity, Window, anchored, deferred, div, point, prelude::*, px,
};
use pylon_call_api::{AudioLevel, ClientId, Presence};
use pylon_client_state::{Action, Changed, TabAction, chat::layout::PaneId, profile::ProfileView};
use pylon_ui::{
    theme,
    widgets::{
        Scrollbar, Slider, SliderModel,
        markdown_view::{
            MarkdownEvent, MarkdownLook, MarkdownOptions, MarkdownSelection, MarkdownView,
            PreparedMarkdown,
        },
        viewers::{ImageItem, ImageViewer, ImageViewerEvent, PictureState},
    },
};

use self::editors::{AboutEditor, NameEditor, StatusEditor};
use self::tags::Tags;
use crate::views::{connection::ViewApp, parts::BoundsSlot};

/// The widest the page's one column gets.
const COLUMN_WIDTH: f32 = 960.0;
/// The room of the About me and the rows beside the details: with less the two are stacked.
const MAIN_WIDTH: f32 = 420.0;
const SIDE_WIDTH: f32 = 280.0;
/// The least a section of the details takes of a line it shares.
const DETAIL_WIDTH: f32 = 240.0;
/// The lines of an About me that show before "Show more".
const ABOUT_LINES: usize = 6;

/// The profile whose picture's menu is open, for the menu's "View avatar".
struct AvatarMenuOwner(WeakEntity<ProfileTabView>);

impl Global for AvatarMenuOwner {}

/// Shows our picture alone over the window, from its menu.
pub(crate) fn view_avatar(window: &mut Window, cx: &mut App) {
    let owner = cx.try_global::<AvatarMenuOwner>().map(|of| of.0.clone());
    if let Some(profile) = owner {
        let _ = profile.update(cx, |profile, cx| profile.open_picture(window, cx));
    }
}

/// A person's status as a disc: red with a dash through it for Do Not Disturb, a hollow ring for
/// offline. `ground` is the colour behind it.
pub(crate) fn status_disc(presence: Presence, size: f32, ground: Rgba) -> gpui::Div {
    let disc = div().size(px(size)).flex_none().rounded_full();
    match presence {
        Presence::Online => disc.bg(theme::success()),
        Presence::Away => disc.bg(theme::warning()),
        Presence::DoNotDisturb => disc
            .bg(theme::danger())
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .w(px((size * 0.58).round()))
                    .h(px((size * 0.2).round().max(2.0)))
                    .rounded_full()
                    .bg(ground),
            ),
        Presence::Offline => disc
            .bg(ground)
            .border(px(if size > 16.0 { 3.0 } else { 2.0 }))
            .border_color(theme::text_muted()),
    }
}

/// An element that tests and a harness find by name.
pub(crate) fn named(name: &'static str, element: impl IntoElement) -> gpui::Div {
    div().debug_selector(move || name.to_owned()).child(element)
}

/// Markdown and what it was made from: made anew only when that is another text.
type Prepared = Option<(String, Arc<PreparedMarkdown>)>;

fn prepare(
    kept: &mut Prepared,
    text: &str,
    of: fn(&str, MarkdownOptions) -> PreparedMarkdown,
) -> Arc<PreparedMarkdown> {
    match kept {
        Some((of, prepared)) if of == text => prepared.clone(),
        _ => {
            let prepared = Arc::new(of(text, MarkdownOptions::default()));
            *kept = Some((text.to_owned(), prepared.clone()));
            prepared
        }
    }
}

pub struct ProfileTabView {
    app: ViewApp,
    client: ClientId,
    focus: FocusHandle,
    /// Everybody's name by id, for the mentions in an About me.
    names: Rc<HashMap<String, String>>,
    selection: MarkdownSelection,
    about: Prepared,
    message: Prepared,
    /// "Show more" was pressed.
    about_open: bool,
    /// The About me is longer than what shows of it.
    about_cut: bool,
    name_editor: Option<NameEditor>,
    status_editor: Option<StatusEditor>,
    about_editor: Option<AboutEditor>,
    poke: Option<Entity<pylon_ui::widgets::TextInput>>,
    /// A link was clicked, so the same click does not open the editor around it.
    link_clicked: bool,
    volume: Entity<Slider>,
    /// The volume an unmute goes back to.
    heard: f32,
    /// The volume last sent, until the settings have it: what they say before that is older.
    sent: Option<AudioLevel>,
    /// The picture's average colour, with the picture it is of.
    tint: Option<(ImageId, Option<Rgba>)>,
    viewer: Option<Entity<ImageViewer>>,
    #[cfg(test)]
    saves_asked: usize,
    scroll: ScrollHandle,
    hovered: bool,
    /// Where the buttons that open the two menus are.
    picture_at: BoundsSlot,
    status_at: BoundsSlot,
    /// The list of roles or groups that is open, and where the pills are that open them.
    picker: Option<Tags>,
    picker_at: [BoundsSlot; 2],
    picker_focus: FocusHandle,
}

impl ProfileTabView {
    pub(crate) fn new(
        app: ViewApp,
        pane: PaneId,
        client: ClientId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        app.subscribe(cx, |this, changed, cx| {
            let shown = Changed::PROFILE | Changed::SIDEBAR | Changed::OVERLAY;
            // What is being given or taken, and the pictures of the groups.
            if changed.intersects(shown | Changed::ADMIN | Changed::FILES) {
                this.follow_model(changed, cx);
                cx.notify();
            }
        })
        .detach();
        let volume = Self::volume_slider(cx);
        let mut this = Self {
            app,
            client,
            focus: cx.focus_handle(),
            names: Rc::default(),
            selection: MarkdownSelection::new(cx),
            about: None,
            message: None,
            about_open: false,
            about_cut: false,
            name_editor: None,
            status_editor: None,
            about_editor: None,
            poke: None,
            link_clicked: false,
            volume,
            heard: 1.0,
            sent: None,
            tint: None,
            viewer: None,
            #[cfg(test)]
            saves_asked: 0,
            scroll: ScrollHandle::new(),
            hovered: false,
            picture_at: BoundsSlot::default(),
            status_at: BoundsSlot::default(),
            picker: None,
            picker_at: Default::default(),
            picker_focus: cx.focus_handle(),
        };
        this.follow_model(Changed::ALL, cx);
        this.reopen_editors(pane, window, cx);
        this
    }

    fn view(&self, cx: &App) -> Option<ProfileView> {
        self.app
            .read_model(cx, |m| m.profile_view(&self.client, Instant::now()))
    }

    /// Takes over what the parts with a state of their own show.
    fn follow_model(&mut self, changed: Changed, cx: &mut Context<Self>) {
        if changed.intersects(Changed::PROFILE | Changed::SIDEBAR) {
            // Asked on every change of the sidebar, whoever speaks included: compared before copied.
            let names = self.app.read_model(cx, |m| {
                let clients = &m.core.directory.clients;
                let same = clients.len() == self.names.len()
                    && clients
                        .iter()
                        .all(|(id, info)| self.names.get(id.as_str()) == Some(&info.name));
                (!same).then(|| {
                    clients
                        .iter()
                        .map(|(id, info)| (id.as_str().to_owned(), info.name.clone()))
                        .collect::<HashMap<_, _>>()
                })
            });
            if let Some(names) = names {
                self.names = Rc::new(names);
                if let Some(editor) = &self.about_editor {
                    editor.set_names(self.names.clone(), cx);
                }
            }
        }
        let Some(level) = self.view(cx).and_then(|view| view.volume) else {
            return;
        };
        match self.sent {
            Some(sent) if sent != level => return,
            _ => self.sent = None,
        }
        if !level.muted && level.gain > 0.0 {
            self.heard = level.gain;
        }
        let shown = shown_volume(level);
        self.volume.update(cx, |slider, cx| {
            if (slider.value() - shown).abs() > 0.5 {
                slider.set_value(shown, cx);
            }
        });
    }

    fn volume_slider(cx: &mut Context<Self>) -> Entity<Slider> {
        let [change, commit] = [(); 2].map(|()| {
            let this = cx.weak_entity();
            move |value: f32, _: &mut Window, cx: &mut App| {
                let _ = this.update(cx, |this, cx| this.set_volume(value, cx));
            }
        });
        cx.new(|cx| {
            let model = SliderModel::new(0.0, 200.0, 1.0, 100.0, 100.0)
                .with_wheel_step(5.0)
                .with_tick(100.0);
            Slider::new(model, cx).on_change(change).on_commit(commit)
        })
    }

    fn set_volume(&mut self, percent: f32, cx: &mut Context<Self>) {
        let gain = (percent / 100.0).clamp(0.0, 2.0);
        let muted = percent <= 0.001;
        if !muted {
            self.heard = gain;
        }
        self.send_volume(AudioLevel { gain, muted }, cx);
    }

    fn send_volume(&mut self, level: AudioLevel, cx: &mut Context<Self>) {
        self.sent = Some(level);
        let client = self.client.clone();
        self.app.act(Action::SetPeerAudio { client, level }, cx);
        cx.notify();
    }

    /// Moves the slider too, which tells of moves by hand only.
    fn move_volume(&mut self, percent: f32, cx: &mut Context<Self>) {
        self.volume
            .update(cx, |slider, cx| slider.set_value(percent, cx));
        self.set_volume(percent, cx);
    }

    fn open_profile(&self, client: ClientId, cx: &mut App) {
        self.app
            .act(Action::Tabs(TabAction::OpenProfile(client)), cx);
    }

    /// The picture alone over the window. Its full size is what was fetched for the page.
    fn open_picture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(image) = self.app.avatar_for_client(&self.client, cx) else {
            return;
        };
        let name = self
            .app
            .read_model(cx, |m| m.name_of(&self.client).to_owned());
        let size = image.size(0);
        let item = ImageItem {
            key: SharedString::from(self.client.as_str().to_owned()),
            name: format!("{name} avatar").into(),
            size: Some((size.width.0.unsigned_abs(), size.height.0.unsigned_abs())),
            picture: PictureState::Ready(image),
            ..ImageItem::default()
        };
        let this = cx.weak_entity();
        self.viewer = Some(cx.new(|cx| {
            ImageViewer::new(item, window, cx).on_event(move |event, _, cx| {
                let _ = this.update(cx, |this, cx| match event {
                    ImageViewerEvent::Download => this.save_picture(cx),
                    ImageViewerEvent::Close => this.close_viewer(cx),
                    ImageViewerEvent::Step(_) => {}
                });
            })
        }));
        cx.notify();
    }

    fn close_viewer(&mut self, cx: &mut Context<Self>) {
        let Some(viewer) = self.viewer.clone() else {
            return;
        };
        let id = viewer.entity_id();
        let this = cx.weak_entity();
        let fading = viewer.update(cx, |viewer, cx| {
            viewer.fade_out(
                move |cx| {
                    let _ = this.update(cx, |this, cx| {
                        if this.viewer.as_ref().is_some_and(|v| v.entity_id() == id) {
                            this.viewer = None;
                            cx.notify();
                        }
                    });
                },
                cx,
            )
        });
        if !fading {
            self.viewer = None;
            cx.notify();
        }
    }

    /// Asks where to save the picture, and saves it there.
    fn save_picture(&mut self, cx: &mut Context<Self>) {
        match &self.app {
            ViewApp::Live(app) => {
                app.update(cx, |app, cx| app.save_avatar(&self.client, cx));
            }
            #[cfg(test)]
            ViewApp::Test(_) => self.saves_asked += 1,
        }
    }

    /// Markdown somebody wrote about themselves, in the profile's look.
    fn markdown(
        &self,
        id: &'static str,
        text: Arc<PreparedMarkdown>,
        cx: &mut Context<Self>,
    ) -> MarkdownView {
        let names = self.names.clone();
        let this = cx.weak_entity();
        MarkdownView::new(id, text, &self.selection)
            .look(MarkdownLook::Profile)
            .names(move |id| names.get(id).cloned())
            .on_event(move |event, _, cx| {
                let _ = this.update(cx, |this, cx| this.on_markdown(event, cx));
            })
    }

    fn on_markdown(&mut self, event: &MarkdownEvent, cx: &mut Context<Self>) {
        match event {
            MarkdownEvent::Link { address } => {
                self.link_clicked = true;
                match &self.app {
                    ViewApp::Live(app) => {
                        app.update(cx, |app, cx| app.open_link(address, cx));
                    }
                    #[cfg(test)]
                    ViewApp::Test(_) => {}
                }
            }
            MarkdownEvent::Mention { id, .. } => {
                self.link_clicked = true;
                if let Some(client) = ClientId::parse(id) {
                    self.open_profile(client, cx);
                }
            }
            // Opened up, nothing is left out, but the button to close it stays.
            MarkdownEvent::Cut(cut) => {
                if !self.about_open && self.about_cut != *cut {
                    self.about_cut = *cut;
                    cx.notify();
                }
            }
        }
    }

    /// Runs `open` for a click on a text that is edited by pressing it: not for one that ended a
    /// selection, or that was on a link or a name in it.
    fn click_on_text(
        &mut self,
        open: fn(&mut Self, &mut Window, &mut Context<Self>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selection.selected_text(cx).is_some() {
            return;
        }
        // The text tells of a clicked link only once the click is done with.
        self.link_clicked = false;
        cx.defer_in(window, move |this, window, cx| {
            if !std::mem::take(&mut this.link_clicked) {
                open(this, window, cx);
            }
        });
    }

    fn render_about(&mut self, view: &ProfileView, cx: &mut Context<Self>) -> Option<AnyElement> {
        if view.about.is_none() && !view.is_self {
            return None;
        }
        let head = div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(section_title("About"))
            .when(
                view.is_self && view.about.is_some() && self.about_editor.is_none(),
                |el| {
                    el.child(self.small_button(
                        "profile-about-pencil",
                        "Edit about",
                        24.0,
                        15.0,
                        Self::open_about_editor,
                        cx,
                    ))
                },
            );
        let body = if self.about_editor.is_some() {
            self.render_about_editor(cx)
        } else if let Some(about) = &view.about {
            self.render_about_text(about, view.is_self, cx)
        } else {
            self.dashed_button(
                "profile-about-set",
                "Add about",
                Self::open_about_editor,
                cx,
            )
        };
        Some(section().child(head).child(body).into_any_element())
    }

    fn render_about_text(&mut self, about: &str, own: bool, cx: &mut Context<Self>) -> AnyElement {
        let text = prepare(&mut self.about, about, PreparedMarkdown::new);
        let mut markdown = self.markdown("profile-about-text", text, cx);
        if !self.about_open {
            markdown = markdown.max_lines(ABOUT_LINES);
        }
        let body = div()
            .id("profile-about-body")
            .debug_selector(|| "profile-about-body".to_owned())
            .w_full()
            .min_w_0()
            .text_color(theme::text())
            .when(own, |el| {
                // A little wider than the text, so that the wash has a margin round it.
                el.mx(px(-8.0))
                    .my(px(-6.0))
                    .px(px(8.0))
                    .py(px(6.0))
                    .w_auto()
                    .rounded(px(theme::RADIUS_SM))
                    .hover(|s| s.bg(gpui::Hsla::from(theme::text()).opacity(0.06)))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.click_on_text(Self::open_about_editor, window, cx);
                    }))
            })
            .child(markdown);
        let toggle = (self.about_cut || self.about_open).then(|| {
            div()
                .id("profile-about-toggle")
                .debug_selector(|| "profile-about-toggle".to_owned())
                .self_start()
                .text_size(px(theme::TEXT_SM))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::primary())
                .cursor_pointer()
                .hover(|s| s.underline())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.about_open = !this.about_open;
                    cx.notify();
                }))
                .child(if self.about_open {
                    "Show less"
                } else {
                    "Show more"
                })
        });
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(body)
            .children(toggle)
            .into_any_element()
    }

    /// When they joined, their roles and groups, and what they run.
    fn render_details(
        &mut self,
        view: &ProfileView,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let joined = view.joined.clone().map(|joined| {
            let line = div()
                .flex()
                .items_baseline()
                .flex_wrap()
                .gap(px(8.0))
                .text_size(px(theme::TEXT_MD))
                .font_weight(FontWeight::MEDIUM)
                .child(joined)
                .children(view.member_for.clone().map(|age| {
                    div()
                        .text_size(px(theme::TEXT_SM))
                        .font_weight(FontWeight::NORMAL)
                        .text_color(theme::text_2())
                        .child(age)
                }));
            section().child(section_title("Client Joined")).child(line)
        });
        let roles = self.render_tags(Tags::Roles, window, cx);
        let groups = self.render_tags(Tags::Groups, window, cx);
        let version = view.version.clone().map(|version| {
            let line = div()
                .text_size(px(theme::TEXT_MD))
                .font_weight(FontWeight::MEDIUM)
                .child(version);
            section().child(section_title("Pylon Version")).child(line)
        });
        let sections: Vec<_> = [joined, roles, groups, version]
            .into_iter()
            .flatten()
            .collect();
        if sections.is_empty() {
            return None;
        }
        // One below the other beside the rows; with the width to itself, side by side.
        let details = div()
            .debug_selector(|| "profile-details".to_owned())
            .flex_grow(1.0)
            .flex_shrink(1.0)
            .flex_basis(px(SIDE_WIDTH))
            .min_w_0()
            .flex()
            .flex_wrap()
            .items_start()
            .gap(px(24.0))
            .children(sections.into_iter().map(|section| {
                section
                    .flex_grow(1.0)
                    .flex_shrink(1.0)
                    .flex_basis(px(DETAIL_WIDTH))
            }));
        Some(details.into_any_element())
    }
}

/// A volume in percent as the slider shows it: nothing while muted.
fn shown_volume(level: AudioLevel) -> f32 {
    if level.muted {
        0.0
    } else {
        (level.gain * 100.0).round().clamp(0.0, 200.0)
    }
}

fn section() -> gpui::Div {
    div().min_w_0().flex().flex_col().gap(px(8.0))
}

fn section_title(title: &'static str) -> gpui::Div {
    div()
        .text_size(px(theme::TEXT_MD))
        .font_weight(FontWeight::BOLD)
        .text_color(theme::text_2())
        .child(title)
}

impl Render for ProfileTabView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = self.view(cx);
        let hero = self.render_hero(view.as_ref(), cx);
        let (mut main, mut details) = (Vec::new(), None);
        if let Some(view) = &view {
            main.extend(self.render_now(view, cx));
            main.extend(self.render_about(view, cx));
            details = self.render_details(view, window, cx);
        }
        let body = (!main.is_empty() || details.is_some()).then(|| {
            div()
                .w_full()
                .flex()
                .flex_wrap()
                .items_start()
                .gap_x(px(32.0))
                .gap_y(px(28.0))
                .when(!main.is_empty(), |el| {
                    // Nearly all the width the details leave, and the whole line once the two no
                    // longer fit beside each other.
                    el.child(
                        div()
                            .debug_selector(|| "profile-main".to_owned())
                            .flex_grow(999.0)
                            .flex_shrink(1.0)
                            .flex_basis(px(MAIN_WIDTH))
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(24.0))
                            .children(main),
                    )
                })
                .children(details)
        });
        let viewer = self.viewer.clone().map(|viewer| {
            let size = window.viewport_size();
            deferred(
                anchored()
                    .position(point(px(0.0), px(0.0)))
                    .child(div().w(size.width).h(size.height).child(viewer)),
            )
            .with_priority(35)
        });
        let selector = format!("profile-{}", self.client.as_str());
        div()
            .id("profile")
            .debug_selector(move || selector)
            .track_focus(&self.focus)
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
                    .id("profile-scroll")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .px(px(24.0))
                    .py(px(32.0))
                    .flex()
                    .flex_col()
                    .items_center()
                    .text_size(px(theme::TEXT_BASE))
                    .text_color(theme::text())
                    .child(
                        div()
                            .w_full()
                            .max_w(px(COLUMN_WIDTH))
                            .flex_none()
                            .flex()
                            .flex_col()
                            .gap(px(24.0))
                            .child(hero)
                            .children(body),
                    ),
            )
            .child(
                Scrollbar::new("profile-scrollbar", self.scroll.clone())
                    .parent_hovered(self.hovered),
            )
            .children(viewer)
    }
}
