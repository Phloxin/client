// The program's part of showing files: pictures, the clipboard, the save dialog, other programs,
// links. Beside `ViewApp` rather than on it, and in the tests a recorder that holds the pictures a
// test gave it.

use gpui::{App, DevicePixels, EntityId, Size};
use pylon_chat_api::{Attachment, ChannelId};

use crate::{
    app::{PictureKey, PictureState},
    views::connection::ViewApp,
};

/// A picture for a box of at most this size. Asked for in every render that draws it.
pub(crate) fn picture(
    app: &ViewApp,
    view: EntityId,
    channel: &ChannelId,
    file: &Attachment,
    shown_in: Size<DevicePixels>,
    cx: &mut App,
) -> PictureState {
    match app {
        ViewApp::Live(app) => {
            app.update(cx, |app, cx| app.picture(view, channel, file, shown_in, cx))
        }
        #[cfg(test)]
        ViewApp::Test(_) => recorder::asked(
            PictureKey::Boxed(file.url.clone()),
            view,
            Some(shown_in),
            cx,
        ),
    }
}

/// A picture for a list's thumbnail, which fills a square of this many device pixels a side. Asked
/// for in every render that draws it.
pub(crate) fn thumbnail(
    app: &ViewApp,
    view: EntityId,
    channel: &ChannelId,
    file: &Attachment,
    square: Size<DevicePixels>,
    cx: &mut App,
) -> PictureState {
    match app {
        ViewApp::Live(app) => {
            app.update(cx, |app, cx| app.thumbnail(view, channel, file, square, cx))
        }
        #[cfg(test)]
        ViewApp::Test(_) => recorder::asked(
            PictureKey::Thumbnail(file.url.clone()),
            view,
            Some(square),
            cx,
        ),
    }
}

/// A picture in its own size, for the viewer.
pub(crate) fn whole_picture(
    app: &ViewApp,
    view: EntityId,
    url: &str,
    cx: &mut App,
) -> PictureState {
    match app {
        ViewApp::Live(app) => app.update(cx, |app, cx| app.whole_picture(view, url, cx)),
        #[cfg(test)]
        ViewApp::Test(_) => recorder::asked(PictureKey::Whole(url.to_owned()), view, None, cx),
    }
}

/// A picture at the size the viewer shows it in the window, of the one it has open.
pub(crate) fn fitted_picture(
    app: &ViewApp,
    view: EntityId,
    url: &str,
    shown_in: Size<DevicePixels>,
    cx: &mut App,
) -> PictureState {
    match app {
        ViewApp::Live(app) => app.update(cx, |app, cx| app.fitted_picture(view, url, shown_in, cx)),
        #[cfg(test)]
        ViewApp::Test(_) => {
            recorder::asked(PictureKey::Fitted(url.to_owned()), view, Some(shown_in), cx)
        }
    }
}

/// Whether the feed's picture could not be had: a card stands for it.
pub(crate) fn picture_failed(app: &ViewApp, url: &str, cx: &App) -> bool {
    let key = PictureKey::Boxed(url.to_owned());
    match app {
        ViewApp::Live(app) => app.read(cx).picture_failed(&key),
        #[cfg(test)]
        ViewApp::Test(_) => recorder::has_failed(&key, cx),
    }
}

/// The size of a picture's original, once anything of it was decoded.
pub(crate) fn picture_size(app: &ViewApp, url: &str, cx: &App) -> Option<(u32, u32)> {
    let keys = [
        PictureKey::Boxed(url.to_owned()),
        PictureKey::Whole(url.to_owned()),
        PictureKey::Thumbnail(url.to_owned()),
    ];
    match app {
        ViewApp::Live(app) => {
            let app = app.read(cx);
            keys.iter().find_map(|key| app.picture_size(key))
        }
        #[cfg(test)]
        ViewApp::Test(_) => keys.iter().find_map(|key| recorder::size_of(key, cx)),
    }
}

/// Asks again for a picture that could not be had.
pub(crate) fn retry_picture(app: &ViewApp, channel: &ChannelId, file: &Attachment, cx: &mut App) {
    match app {
        ViewApp::Live(app) => app.update(cx, |app, cx| app.retry_picture(channel, file, cx)),
        #[cfg(test)]
        ViewApp::Test(_) => recorder::note(format!("retry_picture {}", file.url), cx),
    }
}

/// Asks where to save a file, and saves it there.
pub(crate) fn save_file(
    app: &ViewApp,
    channel: ChannelId,
    url: String,
    filename: String,
    cx: &mut App,
) {
    match app {
        ViewApp::Live(app) => {
            app.update(cx, |app, cx| app.save_file(channel, url, filename, cx));
        }
        #[cfg(test)]
        ViewApp::Test(_) => recorder::note(format!("save_file {channel} {url} {filename}"), cx),
    }
}

pub(crate) fn copy_text(app: &ViewApp, text: String, said: Option<&str>, cx: &mut App) {
    match app {
        ViewApp::Live(app) => app.update(cx, |app, cx| app.copy_text(text, said, cx)),
        #[cfg(test)]
        ViewApp::Test(_) => recorder::note(format!("copy_text {text:?} {said:?}"), cx),
    }
}

pub(crate) fn copy_picture(app: &ViewApp, url: &str, cx: &mut App) {
    match app {
        ViewApp::Live(app) => app.update(cx, |app, cx| app.copy_picture(url, cx)),
        #[cfg(test)]
        ViewApp::Test(_) => recorder::note(format!("copy_picture {url}"), cx),
    }
}

pub(crate) fn open_link(app: &ViewApp, address: &str, cx: &mut App) {
    match app {
        ViewApp::Live(app) => app.update(cx, |app, cx| app.open_link(address, cx)),
        #[cfg(test)]
        ViewApp::Test(_) => recorder::note(format!("open_link {address}"), cx),
    }
}

/// Fetches a file and has the system open it in the program it has for it.
pub(crate) fn open_with_system(app: &ViewApp, channel: ChannelId, file: &Attachment, cx: &mut App) {
    match app {
        ViewApp::Live(app) => app.update(cx, |app, cx| app.open_with_system(channel, file, cx)),
        #[cfg(test)]
        ViewApp::Test(_) => {
            recorder::note(format!("open_with_system {channel} {}", file.url), cx);
        }
    }
}

#[cfg(test)]
pub(crate) mod recorder {
    use std::collections::HashMap;

    use gpui::Global;

    use super::*;

    /// What was asked of the program, and the pictures it is said to have.
    #[derive(Default)]
    pub(crate) struct Recorder {
        pub(crate) calls: Vec<String>,
        pub(crate) pictures: HashMap<PictureKey, PictureState>,
        pub(crate) asked: Vec<(PictureKey, EntityId, Option<Size<DevicePixels>>)>,
    }

    impl Global for Recorder {}

    pub(super) fn note(call: String, cx: &mut App) {
        cx.default_global::<Recorder>().calls.push(call);
    }

    pub(super) fn asked(
        key: PictureKey,
        view: EntityId,
        shown_in: Option<Size<DevicePixels>>,
        cx: &mut App,
    ) -> PictureState {
        let recorder = cx.default_global::<Recorder>();
        let held = recorder.pictures.get(&key).cloned();
        recorder.asked.push((key, view, shown_in));
        held.unwrap_or(PictureState::Loading)
    }

    pub(super) fn has_failed(key: &PictureKey, cx: &App) -> bool {
        cx.try_global::<Recorder>().is_some_and(|recorder| {
            let held = recorder.pictures.get(key);
            matches!(held, Some(PictureState::Failed(_)))
        })
    }

    pub(super) fn size_of(key: &PictureKey, cx: &App) -> Option<(u32, u32)> {
        match cx.try_global::<Recorder>()?.pictures.get(key)? {
            PictureState::Ready(shown) => Some((shown.width, shown.height)),
            _ => None,
        }
    }
}
