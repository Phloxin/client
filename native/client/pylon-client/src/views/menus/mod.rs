// The right-click menus and small pop-up menus that follow the model's one open menu.
//
// Whoever opens a menu notes where with `open` and the model says which one is open. Each file
// here holds one menu: what it offers for what the model says now, and what each item sends.

pub mod attach;
pub mod avatar;
pub mod channel;
pub mod file;
pub mod message;
pub mod status;
pub mod tab;

use std::{cell::RefCell, rc::Rc};

use gpui::{AnyElement, App, Bounds, Entity, Pixels, Point, Window, div, point, prelude::*, px};
use pylon_client_state::{Action, OpenMenu};
use pylon_ui::{
    Icon,
    widgets::{ContextMenu, MenuAnchor, MenuEntry},
};

use crate::views::connection::ViewApp;

#[derive(Clone, Copy)]
enum MenuPosition {
    At(MenuAnchor),
    Above(Bounds<Pixels>),
}

impl gpui::Global for MenuPosition {}

/// Opens `menu` with its corner at `position` in the window.
pub(crate) fn open(app: &ViewApp, menu: OpenMenu, position: Point<Pixels>, cx: &mut App) {
    open_at(app, menu, MenuAnchor::Point(position), cx);
}

/// Opens `menu` at a point, or beside a row or button.
pub(crate) fn open_at(app: &ViewApp, menu: OpenMenu, anchor: MenuAnchor, cx: &mut App) {
    cx.set_global(MenuPosition::At(anchor));
    app.act(Action::OpenMenu(menu), cx);
}

/// Opens `menu` above a button that has no room under it.
pub(crate) fn open_above(app: &ViewApp, menu: OpenMenu, button: Bounds<Pixels>, cx: &mut App) {
    cx.set_global(MenuPosition::Above(button));
    app.act(Action::OpenMenu(menu), cx);
}

fn position(cx: &App) -> MenuPosition {
    cx.try_global::<MenuPosition>()
        .copied()
        .unwrap_or_else(|| MenuPosition::At(MenuAnchor::Point(point(px(16.0), px(48.0)))))
}

/// An item with an icon.
pub(crate) fn item(id: &str, label: impl Into<String>, icon: Icon) -> MenuEntry {
    MenuEntry::Item {
        id: id.to_owned(),
        label: label.into(),
        icon: Some(icon),
        checked: None,
        danger: false,
        disabled: false,
        shortcut: None,
    }
}

/// An item that takes something away, in red.
pub(crate) fn danger(id: &str, label: impl Into<String>, icon: Icon) -> MenuEntry {
    let mut entry = item(id, label, icon);
    if let MenuEntry::Item { danger, .. } = &mut entry {
        *danger = true;
    }
    entry
}

/// A `ContextMenu` that is open while the model says its menu is.
pub(crate) struct FollowedMenu {
    menu: Entity<ContextMenu>,
    /// Which one the widget shows, kept for the handlers too.
    shown: Rc<RefCell<Option<OpenMenu>>>,
}

impl FollowedMenu {
    /// `chosen` gets the item's id and the menu it was in, after the menu closed.
    pub(crate) fn new(
        app: &ViewApp,
        chosen: impl Fn(&str, &OpenMenu, &ViewApp, &mut Window, &mut App) + 'static,
        cx: &mut App,
    ) -> Self {
        let shown: Rc<RefCell<Option<OpenMenu>>> = Rc::default();
        let (app_chosen, app_closed) = (app.clone(), app.clone());
        let (shown_chosen, shown_closed) = (Rc::clone(&shown), Rc::clone(&shown));
        let menu = cx.new(|cx| {
            ContextMenu::new(cx)
                .on_action(move |id, window, cx| {
                    let of = shown_chosen.borrow_mut().take();
                    if let Some(of) = of {
                        app_chosen.act(Action::CloseMenu, cx);
                        chosen(id, &of, &app_chosen, window, cx);
                    }
                })
                .on_dismiss(move |_, cx| {
                    let of = shown_closed.borrow_mut().take();
                    // Another menu may have taken its place already.
                    if of.is_some() && app_closed.read_model(cx, |m| m.ui.open_menu == of) {
                        app_closed.act(Action::CloseMenu, cx);
                    }
                })
        });
        Self { menu, shown }
    }

    /// Opens, updates or closes the widget so that it shows `wanted`, and draws it.
    pub(crate) fn follow(
        &mut self,
        wanted: Option<(OpenMenu, Vec<MenuEntry>)>,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let wanted = wanted.filter(|(_, entries)| !entries.is_empty());
        let is_open = self.menu.read(cx).is_open();
        let Some((of, entries)) = wanted else {
            if is_open {
                self.menu.update(cx, |menu, cx| {
                    menu.dismiss(true, window, cx);
                });
            }
            self.shown.borrow_mut().take();
            return div().into_any_element();
        };
        let same = self.shown.borrow().as_ref() == Some(&of);
        if same && is_open {
            // Drawn right after this, so it needs no notification.
            self.menu.update(cx, |menu, _| menu.model.entries = entries);
        } else {
            *self.shown.borrow_mut() = Some(of);
            let (position, back_to) = (position(cx), window.focused(cx));
            self.menu.update(cx, |menu, cx| match position {
                MenuPosition::At(anchor) => {
                    menu.open_at(anchor, None, entries, back_to, window, cx);
                }
                MenuPosition::Above(button) => {
                    menu.open_above(button, None, entries, back_to, window, cx);
                }
            });
        }
        self.menu.clone().into_any_element()
    }
}

/// Declares the view of one menu: `$entries` says what it offers for the model's open menu, or
/// nothing when that is another one, and `$chosen` what an item sends.
macro_rules! menu_view {
    ($(#[$doc:meta])* $view:ident, $entries:path, $chosen:path) => {
        $(#[$doc])*
        pub struct $view {
            app: $crate::views::connection::ViewApp,
            menu: $crate::views::menus::FollowedMenu,
        }

        impl $view {
            pub(crate) fn new(
                app: $crate::views::connection::ViewApp,
                cx: &mut gpui::Context<Self>,
            ) -> Self {
                app.subscribe(cx, |_, changed, cx| {
                    // Rooms open and end while a menu that offers them is open.
                    let shown = pylon_client_state::Changed::OVERLAY
                        | pylon_client_state::Changed::ACTIVITIES;
                    if changed.intersects(shown) {
                        cx.notify();
                    }
                })
                .detach();
                let menu = $crate::views::menus::FollowedMenu::new(&app, $chosen, cx);
                Self { app, menu }
            }
        }

        impl gpui::Render for $view {
            fn render(
                &mut self,
                window: &mut gpui::Window,
                cx: &mut gpui::Context<Self>,
            ) -> impl gpui::IntoElement {
                let wanted = {
                    let cx: &gpui::App = cx;
                    self.app.read_model(cx, |m| {
                        let open = m.ui.open_menu.as_ref()?;
                        Some((open.clone(), $entries(m, open, cx)?))
                    })
                };
                self.menu.follow(wanted, window, cx)
            }
        }
    };
}
pub(crate) use menu_view;
