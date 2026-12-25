// The files of one channel, a tab of its own: a search, the types, and a row for each file, the newest
// first.
//
// Mounted by `pane_layout.rs` as the body of a pane whose front tab is a Files tab: made when the
// tab comes to the front, dropped when another takes its place.
//
// Reads `m.chat.file_lists[channel]` (`query`, `filter`, `rows`, `more`, `loading`, `error`,
// `wants_more()`, `is_filtered()`), `m.chat.file_ops`, `m.chat.downloads`; pictures come from the
// program.
//
// Sends `FileAction::{Search, Filter, LoadMore, Reload, SetPublic, Delete, Open}`. Copying a link and
// saving a file are the program's.

use std::ops::Range;

use gpui::{
    AnyElement, App, Context, Div, Entity, FontWeight, Hsla, MouseButton, ObjectFit, Stateful,
    UniformListScrollHandle, Window, div, img, prelude::*, px, size, uniform_list,
};
use pylon_call_api::ChannelId;
use pylon_chat_api::{Attachment, AttachmentKind, ChannelFileEntry, FileFilter, FileId};
use pylon_client_state::{
    Action, Changed, ClientModel, FileAction,
    chat::layout::PaneId,
    files::{FileList, FilesLoad, OpenedFrom},
};
use pylon_ui::{
    Icon, emoji_text, theme,
    widgets::{
        PylonTooltipExt, Scrollbar, TextInput, TextInputModel,
        viewers::{Download, FileGlyph, size_text},
    },
};

use crate::{
    app::PictureState,
    views::{
        attachment_inline::attachments::{self, calls},
        chat_feed::KeyboardCall,
        connection::ViewApp,
        media,
    },
};

/// How many rows before the end older files are asked for.
const ROWS_AHEAD: usize = 12;
const THUMB: f32 = 44.0;
const ROW_HEIGHT: f32 = THUMB + 18.0;
/// The size of a row's button.
const ACTION: f32 = 26.0;

const TYPES: [(&str, &str, FileFilter); 6] = [
    ("files-type-all", "All", FileFilter::All),
    ("files-type-images", "Images", FileFilter::Images),
    ("files-type-videos", "Videos", FileFilter::Videos),
    ("files-type-audio", "Audio", FileFilter::Audio),
    ("files-type-text", "Text", FileFilter::Text),
    ("files-type-other", "Other", FileFilter::Other),
];

pub struct FilesTabView {
    app: ViewApp,
    channel: ChannelId,
    search: Entity<TextInput>,
    scroll: UniformListScrollHandle,
    /// The file whose row asks whether to delete it.
    asking: Option<FileId>,
    hovered: bool,
    /// Hears when asking for this tab has brought the keyboard here.
    call: KeyboardCall,
}

/// One row, as the model has it now.
struct FileRow {
    entry: ChannelFileEntry,
    uploader: String,
    /// When it was sent.
    sent: String,
    /// We sent it, so we may change it.
    ours: bool,
    /// A request for it is on its way.
    busy: bool,
    downloading: bool,
}

/// What stands where the rows would be, or after the last of them.
#[derive(Clone, PartialEq)]
enum End {
    /// The rows are all there is.
    None,
    Loading,
    Failed(String),
}

impl FilesTabView {
    pub(crate) fn new(
        app: ViewApp,
        pane: PaneId,
        channel: ChannelId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let call = KeyboardCall::new(&app, pane, cx);
        app.subscribe(cx, |tab: &mut Self, changed, cx| {
            let called = changed.intersects(Changed::TABS) && tab.call.heard(&tab.app, cx);
            if called || changed.intersects(Changed::FILES) {
                cx.notify();
            }
        })
        .detach();
        // The list outlives this view while its tab is behind another.
        let typed = app.read_model(cx, |m| {
            let list = m.chat.file_lists.get(&channel);
            list.map_or_else(String::new, |list| list.query.clone())
        });
        let (searching, searched) = (app.clone(), channel.clone());
        let search = cx.new(|cx| {
            TextInput::new(cx)
                .with_model(TextInputModel::new().with_text(typed))
                .placeholder("Search by filename")
                .embedded(true)
                .on_change(move |text, _, cx| {
                    let search = FileAction::Search {
                        channel: searched.clone(),
                        query: text.to_owned(),
                    };
                    searching.act(Action::Files(search), cx);
                })
        });
        let focus = search.read(cx).focus_handle.clone();
        window.focus(&focus, cx);
        Self {
            app,
            channel,
            search,
            scroll: UniformListScrollHandle::new(),
            asking: None,
            hovered: false,
            call,
        }
    }

    fn read_list<R>(&self, cx: &App, read: impl FnOnce(&FileList) -> R) -> Option<R> {
        self.app
            .read_model(cx, |m| m.chat.file_lists.get(&self.channel).map(read))
    }

    fn act(&self, action: FileAction, cx: &mut App) {
        self.app.act(Action::Files(action), cx);
    }

    // ── Above the list ─────────────────────────────────────────────────────

    fn render_search(&self, window: &Window, cx: &App) -> impl IntoElement + use<> {
        let focus = self.search.read(cx).focus_handle.clone();
        let focused = focus.is_focused(window);
        div()
            .id("files-search")
            .debug_selector(|| "files-search".into())
            .flex_none()
            .mx(px(18.0))
            .mt(px(14.0))
            .px(px(10.0))
            .h(px(37.0))
            .flex()
            .items_center()
            .gap(px(theme::SPACE_2))
            .rounded(px(theme::RADIUS_SM))
            .bg(theme::well())
            .border_1()
            .border_color(if focused {
                theme::primary()
            } else {
                theme::hairline()
            })
            .text_size(px(theme::TEXT_MD))
            .text_color(theme::text())
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                window.focus(&focus, cx);
            })
            .child(Icon::Search.render(px(16.0), theme::text_2()).flex_none())
            .child(div().flex_1().min_w_0().child(self.search.clone()))
    }

    fn render_types(&self, chosen: FileFilter, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        div()
            .flex_none()
            .mx(px(18.0))
            .mt(px(12.0))
            .flex()
            .flex_wrap()
            .gap(px(theme::SPACE_2))
            .children(TYPES.map(|(id, label, filter)| {
                let active = filter == chosen;
                div()
                    .id(id)
                    .debug_selector(move || id.into())
                    .px(px(12.0))
                    .py(px(5.0))
                    .rounded_full()
                    .border_1()
                    .text_size(px(theme::TEXT_BASE))
                    .line_height(px(17.0))
                    .cursor_pointer()
                    .map(|chip| {
                        if active {
                            chip.bg(theme::primary())
                                .border_color(theme::primary())
                                .text_color(theme::on_primary())
                        } else {
                            chip.border_color(theme::hairline())
                                .text_color(theme::text_2())
                                .hover(|style| {
                                    style
                                        .text_color(theme::text())
                                        .border_color(theme::border_light())
                                })
                        }
                    })
                    .on_click(cx.listener(move |view, _, _, cx| {
                        let channel = view.channel.clone();
                        view.act(FileAction::Filter { channel, filter }, cx);
                    }))
                    .child(label)
            }))
    }

    // ── The list ───────────────────────────────────────────────────────────

    fn render_list(&self, rows: usize, end: End, cx: &mut Context<Self>) -> AnyElement {
        let items = rows + usize::from(end != End::None);
        let list = uniform_list(
            "files",
            items,
            cx.processor(move |view, shown: Range<usize>, window, cx| {
                view.look_ahead(shown.end, rows, cx);
                let held = view.rows(shown.start..shown.end.min(rows), cx);
                let mut drawn: Vec<AnyElement> = held
                    .into_iter()
                    .map(|row| view.render_row(row, window, cx).into_any_element())
                    .collect();
                if shown.end > rows {
                    drawn.push(view.render_end(&end, cx));
                }
                drawn
            }),
        )
        .track_scroll(&self.scroll)
        .px(px(14.0))
        .pt(px(12.0))
        .pb(px(16.0))
        .size_full();
        let scroll = self.scroll.0.borrow().base_handle.clone();
        div()
            .id("files-list")
            .relative()
            .flex_1()
            .min_h_0()
            .on_hover(cx.listener(|view, hovered: &bool, _, cx| {
                view.hovered = *hovered;
                cx.notify();
            }))
            .child(list)
            .child(Scrollbar::new("files-scrollbar", scroll).parent_hovered(self.hovered))
            .into_any_element()
    }

    /// Asks for older files when the end of the list is near.
    fn look_ahead(&self, shown_to: usize, rows: usize, cx: &mut Context<Self>) {
        if shown_to + ROWS_AHEAD < rows || self.read_list(cx, FileList::wants_more) != Some(true) {
            return;
        }
        // The model is not changed in the middle of a render.
        let more = Action::Files(FileAction::LoadMore(self.channel.clone()));
        let app = self.app.clone();
        cx.defer(move |cx| app.act(more, cx));
    }

    fn rows(&self, which: Range<usize>, cx: &App) -> Vec<FileRow> {
        self.app.read_model(cx, |m| {
            let list = m.chat.file_lists.get(&self.channel);
            let held = list.and_then(|list| list.rows.get(which));
            let held = held.unwrap_or_default().iter();
            held.map(|entry| self.row(m, entry)).collect()
        })
    }

    fn row(&self, m: &ClientModel, entry: &ChannelFileEntry) -> FileRow {
        let key = (self.channel.clone(), entry.file.id.clone());
        FileRow {
            uploader: m.name_of(&entry.uploader_id).to_owned(),
            sent: m.short_date_time(entry.uploaded_at_ms),
            ours: m.can_change_file(&self.channel, &entry.uploader_id),
            busy: m.chat.file_ops.contains_key(&key),
            downloading: attachments::download_of(m, &entry.file.url) != Download::Idle,
            entry: entry.clone(),
        }
    }

    fn render_row(
        &self,
        row: FileRow,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let file = &row.entry.file;
        let id = file.id.as_str().to_owned();
        let asks = self.asking.as_ref() == Some(&file.id);
        let info = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .text_size(px(theme::TEXT_MD))
                    .line_height(px(22.0))
                    .text_color(theme::text())
                    .child(
                        div()
                            .id("name")
                            .min_w_0()
                            .truncate()
                            .pylon_tooltip(file.filename.clone())
                            .child(emoji_text(file.filename.clone())),
                    )
                    .when(file.public, |el| el.child(public_badge(&id))),
            )
            .child(
                div()
                    .truncate()
                    .text_size(px(theme::TEXT_BASE))
                    .line_height(px(20.0))
                    .text_color(theme::text_2())
                    .child(emoji_text(format!(
                        "{} · {} · {}",
                        size_text(file.size),
                        row.uploader,
                        row.sent
                    ))),
            );
        let selector = format!("file-{id}");
        div()
            .id(gpui::ElementId::Name(selector.clone().into()))
            .debug_selector(move || selector)
            .w_full()
            .h(px(ROW_HEIGHT))
            .flex()
            .items_center()
            .gap(px(theme::SPACE_2))
            .px(px(theme::SPACE_2))
            .rounded(px(theme::RADIUS_SM))
            .hover(|style| style.bg(theme::well()))
            .child(self.render_thumb(file, window, cx))
            .child(info)
            .child(if asks {
                self.render_question(&row, cx).into_any_element()
            } else {
                self.render_actions(&row, cx).into_any_element()
            })
    }

    fn render_thumb(
        &self,
        file: &Attachment,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let picture = (file.kind == AttachmentKind::Image)
            .then(|| {
                // The square it is drawn in: the program decodes the picture to fill it.
                let square = size(px(THUMB), px(THUMB));
                let square = attachments::on_screen(square, window.scale_factor());
                let me = cx.entity_id();
                match calls::thumbnail(&self.app, me, &self.channel, file, square, cx) {
                    PictureState::Ready(shown) => Some(shown.image),
                    _ => None,
                }
            })
            .flatten();
        div()
            .size(px(THUMB))
            .flex_none()
            .overflow_hidden()
            .rounded(px(theme::RADIUS_SM))
            .bg(theme::well())
            .flex()
            .items_center()
            .justify_center()
            .map(|thumb| match picture {
                // Without an id an animation stands still, which is right for a list.
                Some(image) => thumb.child(
                    img(image)
                        .size_full()
                        .object_fit(ObjectFit::Cover)
                        .rounded(px(theme::RADIUS_SM)),
                ),
                None => thumb.child(
                    glyph_icon(attachments::glyph_of(file)).render(px(20.0), theme::text_2()),
                ),
            })
    }

    fn render_actions(&self, row: &FileRow, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let file = &row.entry.file;
        let id = file.id.as_str();
        let of = |what: &str| format!("file-{what}-{id}");
        let open = if media::file_player_available()
            && matches!(file.kind, AttachmentKind::Audio | AttachmentKind::Video)
        {
            let file = file.clone();
            let app = self.app.clone();
            let channel = self.channel.clone();
            let kind = if file.kind == AttachmentKind::Video {
                media::MediaKind::Film
            } else {
                media::MediaKind::Sound
            };
            action(of("open"), Icon::PlayerPlayFilled, "Play", false, false)
                .on_click(move |_, _, cx| {
                    let key = media::MediaKey::new(channel.clone(), file.url.clone());
                    let entity = media::player(cx);
                    entity.update(cx, |p, cx| {
                        p.open_and_play(
                            &app,
                            key,
                            kind,
                            file.filename.clone(),
                            Some(file.size),
                            None,
                            cx,
                        );
                        if kind == media::MediaKind::Film {
                            p.set_fullscreen(true, cx);
                        }
                    });
                })
                .into_any_element()
        } else if attachments::has_viewer(file) {
            let file = file.clone();
            action(of("open"), Icon::Eye, "Open", false, false)
                .on_click(cx.listener(move |view, _, _, cx| {
                    let open = FileAction::Open {
                        channel: view.channel.clone(),
                        file: file.clone(),
                        from: OpenedFrom::FilesTab,
                    };
                    view.act(open, cx);
                }))
                .into_any_element()
        } else {
            // The buttons after it stay in line with those of the other rows.
            div().size(px(ACTION)).flex_none().into_any_element()
        };
        let (url, name) = (file.url.clone(), file.filename.clone());
        let download = action(
            of("download"),
            Icon::Download,
            "Download",
            row.downloading,
            false,
        )
        .when(!row.downloading, |el| {
            el.on_click(cx.listener(move |view, _, _, cx| {
                let channel = view.channel.clone();
                calls::save_file(&view.app, channel, url.clone(), name.clone(), cx);
            }))
        });
        let copy = file.share_url.clone().map(|address| {
            action(of("link"), Icon::Link, "Copy Link", false, false).on_click(cx.listener(
                move |view, _, _, cx| {
                    calls::copy_text(&view.app, address.clone(), Some("Link copied"), cx);
                },
            ))
        });
        let ours = row.ours.then(|| {
            let (icon, label) = if file.public {
                (Icon::Lock, "Make Private")
            } else {
                (Icon::World, "Make Public")
            };
            let (id, public) = (file.id.clone(), !file.public);
            let visibility =
                action(of("visibility"), icon, label, row.busy, false).when(!row.busy, |el| {
                    el.on_click(cx.listener(move |view, _, _, cx| {
                        let change = FileAction::SetPublic {
                            channel: view.channel.clone(),
                            file: id.clone(),
                            public,
                        };
                        view.act(change, cx);
                    }))
                });
            let id = file.id.clone();
            let delete =
                action(of("delete"), Icon::Trash, "Delete", row.busy, true).when(!row.busy, |el| {
                    el.on_click(cx.listener(move |view, _, _, cx| {
                        view.asking = Some(id.clone());
                        cx.notify();
                    }))
                });
            [visibility, delete]
        });
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(2.0))
            .child(open)
            .child(download)
            .children(copy)
            .children(ours.into_iter().flatten())
    }

    /// "Delete?" in the place of the row's buttons.
    fn render_question(&self, row: &FileRow, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let file = row.entry.file.id.clone();
        let id = file.as_str().to_owned();
        let yes =
            text_button(format!("file-yes-{id}"), "Yes", true, row.busy).when(!row.busy, |el| {
                el.on_click(cx.listener(move |view, _, _, cx| {
                    view.asking = None;
                    let delete = FileAction::Delete {
                        channel: view.channel.clone(),
                        file: file.clone(),
                    };
                    view.act(delete, cx);
                    cx.notify();
                }))
            });
        let no = text_button(format!("file-no-{id}"), "No", false, false).on_click(cx.listener(
            |view, _, _, cx| {
                view.asking = None;
                cx.notify();
            },
        ));
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(6.0))
            .text_size(px(theme::TEXT_BASE))
            .text_color(theme::text_2())
            .child("Delete?")
            .child(yes)
            .child(no)
    }

    /// The line after the last row.
    fn render_end(&self, end: &End, cx: &mut Context<Self>) -> AnyElement {
        let line = div()
            .w_full()
            .h(px(ROW_HEIGHT))
            .flex()
            .items_center()
            .justify_center()
            .gap(px(theme::SPACE_3))
            .text_size(px(theme::TEXT_BASE));
        match end {
            End::Failed(reason) => line
                .child(failure(reason.clone()))
                .child(
                    text_button("files-more".into(), "Load more", false, false).on_click(
                        cx.listener(|view, _, _, cx| {
                            view.act(FileAction::LoadMore(view.channel.clone()), cx);
                        }),
                    ),
                )
                .into_any_element(),
            End::Loading | End::None => line
                .debug_selector(|| "files-loading-more".into())
                .text_color(theme::text_2())
                .child("Loading…")
                .into_any_element(),
        }
    }

    /// What is said when there is no row to show.
    fn render_empty(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let said = div()
            .debug_selector(|| "files-empty".into())
            .w_full()
            .pt(px(36.0))
            .px(px(20.0))
            .flex()
            .flex_col()
            .items_center()
            .gap(px(theme::SPACE_2))
            .text_size(px(theme::TEXT_BASE))
            .text_color(theme::text_2());
        if let Some(reason) = &look.error {
            return said
                .child(failure(reason.clone()))
                .child(
                    text_button("files-retry".into(), "Retry", false, look.loading.is_some())
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.act(FileAction::Reload(view.channel.clone()), cx);
                        })),
                )
                .into_any_element();
        }
        if look.loading.is_some() {
            said.child("Loading files…").into_any_element()
        } else if look.filtered {
            said.child("No matches").into_any_element()
        } else {
            said.child(Icon::Files.render(px(22.0), theme::text_2()))
                .child("No files")
                .into_any_element()
        }
    }
}

/// The list as a whole, without its rows.
#[derive(Default)]
struct Look {
    filter: FileFilter,
    rows: usize,
    loading: Option<FilesLoad>,
    error: Option<String>,
    filtered: bool,
}

fn glyph_icon(glyph: FileGlyph) -> Icon {
    match glyph {
        FileGlyph::Picture => Icon::Photo,
        FileGlyph::Video => Icon::Movie,
        FileGlyph::Audio => Icon::Music,
        FileGlyph::Text => Icon::FileText,
        FileGlyph::Other => Icon::File,
    }
}

fn failure(reason: String) -> impl IntoElement {
    div()
        .debug_selector(|| "files-error".into())
        .text_size(px(theme::TEXT_SM))
        .text_color(theme::danger())
        .child(reason)
}

/// Anybody with the link can open the file.
fn public_badge(id: &str) -> impl IntoElement + use<> {
    let selector = format!("file-public-{id}");
    div()
        .debug_selector(move || selector)
        .flex_none()
        .px(px(6.0))
        .rounded_full()
        .bg(Hsla::from(theme::primary()).opacity(0.18))
        .text_size(px(theme::TEXT_XS))
        .line_height(px(17.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme::primary())
        .child("public")
}

/// A small button of a row. The caller leaves out what a click does while it is `disabled`.
fn action(
    id: String,
    icon: Icon,
    label: &'static str,
    disabled: bool,
    danger: bool,
) -> Stateful<Div> {
    let (selector, group) = (id.clone(), id.clone());
    let (lit, ground) = if danger {
        (theme::danger(), theme::danger_tint())
    } else {
        (theme::text(), theme::canvas())
    };
    div()
        .id(gpui::ElementId::Name(id.into()))
        .debug_selector(move || selector)
        .role(gpui::Role::Button)
        .aria_label(label)
        .group(group.clone())
        .size(px(ACTION))
        .flex_none()
        .rounded(px(theme::RADIUS_SM))
        .flex()
        .items_center()
        .justify_center()
        .pylon_tooltip(label)
        .map(|button| {
            if disabled {
                button.opacity(0.5)
            } else {
                button.cursor_pointer().hover(move |style| style.bg(ground))
            }
        })
        .child(
            icon.render(px(16.0), theme::text_2())
                .when(!disabled, |icon| {
                    icon.group_hover(group, move |style| style.text_color(lit))
                }),
        )
}

fn text_button(id: String, label: &'static str, danger: bool, disabled: bool) -> Stateful<Div> {
    let selector = id.clone();
    let (text, frame) = if danger {
        (theme::danger(), theme::danger())
    } else {
        (theme::text_2(), theme::hairline())
    };
    div()
        .id(gpui::ElementId::Name(id.into()))
        .debug_selector(move || selector)
        .role(gpui::Role::Button)
        .flex_none()
        .px(px(11.0))
        .py(px(4.0))
        .rounded(px(theme::RADIUS_SM))
        .border_1()
        .border_color(frame)
        .bg(theme::well())
        .text_size(px(theme::TEXT_BASE))
        .line_height(px(17.0))
        .text_color(text)
        .map(|button| {
            if disabled {
                button.opacity(0.5)
            } else {
                button.cursor_pointer().hover(move |style| {
                    if danger {
                        style.bg(theme::danger_tint())
                    } else {
                        style
                            .text_color(theme::text())
                            .border_color(theme::border_light())
                    }
                })
            }
        })
        .child(label)
}

impl Render for FilesTabView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.call.answer(&self.app, window, cx) {
            let focus = self.search.read(cx).focus_handle.clone();
            // Once this frame is drawn: a focus set while drawing shows only with the next.
            window.defer(cx, move |window, cx| window.focus(&focus, cx));
        }
        let asking = self.asking.clone();
        let (look, still_asks) = self
            .read_list(cx, |list| {
                let look = Look {
                    filter: list.filter,
                    rows: list.rows.len(),
                    loading: list.loading,
                    error: list.error.clone(),
                    filtered: list.is_filtered(),
                };
                let held = |file: &FileId| list.rows.iter().any(|row| &row.file.id == file);
                (look, asking.as_ref().is_some_and(held))
            })
            .unwrap_or_default();
        if !still_asks {
            // Its row is gone.
            self.asking = None;
        }
        let body = if look.rows == 0 {
            self.render_empty(&look, cx)
        } else {
            let end = match (&look.error, look.loading) {
                (Some(reason), _) => End::Failed(reason.clone()),
                (None, Some(FilesLoad::More)) => End::Loading,
                _ => End::None,
            };
            self.render_list(look.rows, end, cx)
        };
        let selector = format!("files-tab-{}", self.channel.as_str());
        div()
            .debug_selector(move || selector)
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .bg(theme::ground(theme::Ground::Sheet))
            .flex()
            .flex_col()
            .child(self.render_search(window, cx))
            .child(self.render_types(look.filter, cx))
            .child(body)
    }
}
