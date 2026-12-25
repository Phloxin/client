//! What goes between the window and the rest of the desktop on the user's word: file dialogs, the
//! clipboard, dropped and pasted files, links. Files are read off the interface's thread, and what
//! comes of it goes to the model as an action.

use std::{
    fs,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use gpui::{
    App, ClipboardItem, Context, Global, ImageFormat, PathPromptOptions, RenderImage, Task,
};
use pylon_chat_api::{ChannelId, ClientId, UploadSource};
use pylon_client_host::{
    crash::wall_now_ms,
    log_file::{export_logs, export_name},
};
use pylon_client_state::{
    Action, ChatAction, DeskAction, FileAction, MeAction,
    chat::desk::{LONG_TEXT_NAME, NewFile, file_extension, pasted_image_name, preview_kind},
    files::Fetched,
};
use pylon_ui::{
    Picture, PictureKind, PreparedAvatar, decode_avatar_image, decode_full, decode_to_crop,
    encode_png, picture_kind, prepare_avatar,
};

use super::{ClientApp, open_with::as_file_name, system};

/// A larger picture is not read for an avatar, whatever the server would take.
const AVATAR_FILE_MAX: u64 = 64 * 1024 * 1024;

/// Gets a picture as the server takes it, a `data:` URL.
pub(crate) type WithPicture = Box<dyn FnOnce(String, &mut App)>;

/// A picked picture whose square is still to be chosen.
pub(crate) struct Uncut {
    pub(crate) bytes: Arc<[u8]>,
    pub(crate) picture: Picture,
    pub(crate) then: WithPicture,
}

/// Lets the user choose that square. While there is nobody who does, it is the picture's middle.
#[derive(Clone)]
pub(crate) struct Cutter(pub(crate) LetChoose);

type LetChoose = Rc<dyn Fn(Uncut, &mut App)>;

impl Global for Cutter {}

/// No file dialog may come up for a picture: one of the program's own is taken, wide and tall in
/// turns. Holds how many were.
#[derive(Default)]
pub(super) struct PicturesOfOurOwn(u32);

impl Global for PicturesOfOurOwn {}

fn say(text: String) -> Action {
    Action::Desk(DeskAction::Say(text))
}

impl ClientApp {
    /// Asks which files to attach to the message being written in a chat.
    pub fn pick_files(&mut self, channel: ChannelId, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            let paths = answered(picked.await);
            let _ = this.update(cx, |app, cx| match paths {
                Ok(paths) => app.attach_paths(channel, paths.unwrap_or_default(), cx),
                Err(notice) => app.act(say(notice), cx),
            });
        })
        .detach();
    }

    /// Attaches files that were dropped on a chat, pasted into it or picked.
    pub fn attach_paths(
        &mut self,
        channel: ChannelId,
        paths: Vec<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        let looked_at = cx
            .background_executor()
            .spawn(async move { paths.iter().map(|path| new_file(path)).collect::<Vec<_>>() });
        cx.spawn(async move |this, cx| {
            let (files, refused): (Vec<_>, Vec<_>) =
                looked_at.await.into_iter().partition(Result::is_ok);
            let files: Vec<NewFile> = files.into_iter().flatten().collect();
            let _ = this.update(cx, |app, cx| {
                if !files.is_empty() {
                    app.act(Action::Chat(ChatAction::Attach { channel, files }), cx);
                }
                if let Some(Err(reason)) = refused.into_iter().next() {
                    app.act(say(format!("Couldn't attach file: {reason}")), cx);
                }
            });
        })
        .detach();
    }

    /// Attaches pictures that were pasted as such.
    pub fn attach_images(
        &mut self,
        channel: ChannelId,
        images: Vec<gpui::Image>,
        cx: &mut Context<Self>,
    ) {
        let files: Vec<NewFile> = images
            .into_iter()
            .map(|image| {
                let content_type = image.format.mime_type().to_owned();
                NewFile {
                    name: pasted_image_name(wall_now_ms(), &content_type),
                    size: image.bytes.len() as u64,
                    source: UploadSource::Bytes(image.bytes.into()),
                    content_type,
                }
            })
            .collect();
        if !files.is_empty() {
            self.act(Action::Chat(ChatAction::Attach { channel, files }), cx);
        }
    }

    /// Attaches a pasted text that is too long for a message, as a file.
    pub fn attach_text(&mut self, channel: ChannelId, text: String, cx: &mut Context<Self>) {
        let bytes: Arc<[u8]> = text.into_bytes().into();
        let files = vec![NewFile {
            name: LONG_TEXT_NAME.to_owned(),
            content_type: "text/plain".to_owned(),
            size: bytes.len() as u64,
            source: UploadSource::Bytes(bytes),
        }];
        self.act(Action::Chat(ChatAction::Attach { channel, files }), cx);
    }

    /// Asks for a picture and makes it our profile picture.
    pub fn pick_avatar(&mut self, cx: &mut Context<Self>) {
        let app = cx.weak_entity();
        self.pick_picture(
            move |url, cx| {
                let action = Action::Me(MeAction::SetAvatar(Some(url)));
                let _ = app.update(cx, |app, cx| app.act(action, cx));
            },
            cx,
        );
    }

    /// Asks for a picture and which square of it to take, and hands that over as a `data:` URL. A
    /// moving picture is handed over whole. `then` is dropped when the user turns back, or when the
    /// picture cannot be used, which is said.
    pub fn pick_picture(
        &mut self,
        then: impl FnOnce(String, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) {
        let our_own = cx.has_global::<PicturesOfOurOwn>().then(|| {
            let taken = cx.global_mut::<PicturesOfOurOwn>();
            taken.0 += 1;
            taken.0 - 1
        });
        let picked = our_own.is_none().then(|| {
            cx.prompt_for_paths(PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: None,
            })
        });
        let cutter = cx.try_global::<Cutter>().cloned();
        cx.spawn(async move |this, cx| {
            let path = match picked {
                Some(picked) => match answered(picked.await) {
                    Ok(paths) => paths.and_then(|paths| paths.into_iter().next()),
                    Err(notice) => {
                        let _ = this.update(cx, |app, cx| app.act(say(notice), cx));
                        return;
                    }
                },
                None => None,
            };
            let asks = cutter.is_some();
            let read = cx.background_executor().spawn(async move {
                let bytes = match (path, our_own) {
                    (Some(path), _) => picture_file(&path)?,
                    (None, Some(n)) => crate::fixture::picture_to_pick(n),
                    (None, None) => return Ok(None),
                };
                Picked::from_bytes(bytes, asks).map(Some)
            });
            match (read.await, cutter) {
                (Ok(None), _) => {}
                (Ok(Some(Picked::Ready(url))), _) => cx.update(|cx| then(url, cx)),
                (Ok(Some(Picked::Uncut(bytes, picture))), Some(cutter)) => {
                    let then = Box::new(then);
                    let uncut = Uncut {
                        bytes,
                        picture,
                        then,
                    };
                    cx.update(|cx| cutter.0(uncut, cx));
                }
                (Ok(Some(Picked::Uncut(..))), None) => {}
                (Err(reason), _) => {
                    let reason = format!("Couldn't use that picture: {reason}");
                    let _ = this.update(cx, |app, cx| app.act(say(reason), cx));
                }
            }
        })
        .detach();
    }

    /// Asks where to save a file of the server, and saves it there.
    pub fn save_file(
        &mut self,
        channel: ChannelId,
        url: String,
        filename: String,
        cx: &mut Context<Self>,
    ) {
        let chosen = cx.prompt_for_new_path(&system::downloads_folder(), Some(&filename));
        cx.spawn(async move |this, cx| {
            let action = match answered(chosen.await) {
                Ok(Some(dest)) => Action::Files(FileAction::Download {
                    channel,
                    url,
                    filename,
                    dest,
                }),
                Ok(None) => return,
                Err(notice) => say(notice),
            };
            let _ = this.update(cx, |app, cx| app.act(action, cx));
        })
        .detach();
    }

    /// Asks where to save somebody's profile picture, and saves it there as the server gave it.
    pub fn save_avatar(&mut self, client: &ClientId, cx: &mut Context<Self>) {
        let Some(bytes) = self.model.core.avatars.bytes_for_client(client) else {
            self.act(
                say("Couldn't save the picture: it is not loaded".into()),
                cx,
            );
            return;
        };
        let bytes = Arc::clone(bytes);
        let extension = picture_kind(&bytes).map_or("", |kind| match kind {
            PictureKind::Png => ".png",
            PictureKind::Jpeg => ".jpg",
            PictureKind::WebP => ".webp",
            PictureKind::Gif => ".gif",
        });
        let name = as_file_name(&format!("{} avatar", self.model.name_of(client)));
        let name = format!("{name}{extension}");
        let chosen = cx.prompt_for_new_path(&system::downloads_folder(), Some(&name));
        cx.spawn(async move |this, cx| {
            let failed = match answered(chosen.await) {
                Ok(Some(dest)) => {
                    let written = cx
                        .background_executor()
                        .spawn(async move { fs::write(dest, &bytes) });
                    let Err(err) = written.await else { return };
                    format!("Couldn't save the picture: {err}")
                }
                Ok(None) => return,
                Err(notice) => notice,
            };
            let _ = this.update(cx, |app, cx| app.act(say(failed), cx));
        })
        .detach();
    }

    /// Asks where to save the logs, and saves them there as one file. `false`: the user chose no
    /// place. The error is what to tell. A harness and a fixture get no dialog: the file goes into
    /// the data folder.
    pub fn export_logs(&mut self, cx: &mut Context<Self>) -> Task<Result<bool, String>> {
        let now = wall_now_ms();
        let name = export_name(now);
        let data_dir = self.data_dir.clone();
        let apart = self.desk.log.is_some();
        let chosen =
            (!apart).then(|| cx.prompt_for_new_path(&system::downloads_folder(), Some(&name)));
        cx.spawn(async move |_, cx| {
            let dest = match chosen {
                Some(chosen) => answered(chosen.await)?,
                None => Some(data_dir.join(name)),
            };
            let Some(dest) = dest else { return Ok(false) };
            let version = env!("CARGO_PKG_VERSION");
            let written = cx
                .background_executor()
                .spawn(async move { export_logs(&data_dir, &dest, version, now) })
                .await;
            if let Err(reason) = &written {
                tracing::error!(reason, "the logs were not exported");
            }
            written.map(|()| true)
        })
    }

    /// Puts a text on the clipboard, and says so in these words if any are given ("Link copied").
    pub fn copy_text(&mut self, text: String, said: Option<&str>, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        if let Some(said) = said {
            self.act(say(said.to_owned()), cx);
        }
    }

    /// Puts a picture that is on screen on the clipboard, as a PNG in its own size.
    pub fn copy_picture(&mut self, url: &str, cx: &mut Context<Self>) {
        let Some(Fetched::Ready(bytes)) = self.model.chat.media.image(url) else {
            self.act(say("Couldn't copy the image: it is not loaded".into()), cx);
            return;
        };
        let bytes = Arc::clone(bytes);
        let png = cx.background_executor().spawn(async move {
            if picture_kind(&bytes) == Some(PictureKind::Png) {
                return Ok(bytes.to_vec());
            }
            decode_full(&bytes).and_then(|picture| encode_png(&picture.image))
        });
        cx.spawn(async move |this, cx| {
            let png = png.await;
            let _ = this.update(cx, |app, cx| match png {
                Ok(png) => cx.write_to_clipboard(ClipboardItem::new_image(
                    &gpui::Image::from_bytes(ImageFormat::PNG, png),
                )),
                Err(err) => app.act(say(format!("Couldn't copy the image: {err}")), cx),
            });
        })
        .detach();
    }

    /// Opens a link in the user's browser. Only addresses of the web and of mail: a message can
    /// hold any other.
    pub fn open_link(&self, url: &str, cx: &mut Context<Self>) {
        let scheme = url.split_once(':').map(|(scheme, _)| scheme);
        let known = ["http", "https", "mailto"];
        if scheme.is_some_and(|scheme| known.iter().any(|k| scheme.eq_ignore_ascii_case(k))) {
            cx.open_url(url);
        } else {
            tracing::info!("a link that is no web or mail address was not opened");
        }
    }
}

/// What the user chose in a dialog. An error is what to tell when it could not be shown.
fn answered<T, E, C>(answer: Result<Result<Option<T>, E>, C>) -> Result<Option<T>, String>
where
    E: std::fmt::Display,
{
    match answer {
        Ok(Ok(chosen)) => Ok(chosen),
        Ok(Err(err)) => Err(format!("Couldn't open the file dialog: {err}")),
        // It went away with the window.
        Err(_) => Ok(None),
    }
}

fn new_file(path: &Path) -> Result<NewFile, String> {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or_else(|| "it has no name".to_owned())?;
    let about = fs::metadata(path).map_err(|err| format!("{name}: {err}"))?;
    if !about.is_file() {
        return Err(format!("{name} is not a file"));
    }
    Ok(NewFile {
        source: UploadSource::Path(path.to_owned()),
        content_type: content_type(&name).to_owned(),
        size: about.len(),
        name,
    })
}

/// What a file is taken for by its name. The server looks at the bytes and believes this only for
/// text; until then it decides what the composer shows for the file.
fn content_type(name: &str) -> &'static str {
    match file_extension(name).as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" | "jfif" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "avif" => "image/avif",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "mov" => "video/quicktime",
        "mp3" => "audio/mpeg",
        "ogg" | "opus" => "audio/ogg",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "m4a" => "audio/mp4",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "json" => "application/json",
        "md" | "markdown" => "text/markdown",
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "csv" => "text/csv",
        _ if preview_kind(name, "").is_some() => "text/plain",
        _ => "application/octet-stream",
    }
}

fn picture_file(path: &Path) -> Result<Vec<u8>, String> {
    let size = fs::metadata(path).map_err(|err| err.to_string())?.len();
    if size > AVATAR_FILE_MAX {
        return Err("it is too large".into());
    }
    fs::read(path).map_err(|err| err.to_string())
}

enum Picked {
    Ready(String),
    Uncut(Arc<[u8]>, Picture),
}

impl Picked {
    /// `asks`: the user is to choose the square.
    fn from_bytes(bytes: Vec<u8>, asks: bool) -> Result<Self, String> {
        if asks && picture_kind(&bytes) != Some(PictureKind::Gif) {
            let picture = decode_to_crop(&bytes).map_err(|err| err.to_string())?;
            return Ok(Self::Uncut(bytes.into(), picture));
        }
        let avatar = prepare_avatar(&bytes).map_err(|err| err.to_string())?;
        Ok(Self::Ready(data_url(&avatar)))
    }
}

/// A picture the way the server takes one.
pub(crate) fn data_url(picture: &PreparedAvatar) -> String {
    let data = base64(&picture.bytes);
    format!("data:{};base64,{data}", picture.kind.mime())
}

/// The picture that such an address holds.
pub(crate) fn picture_of_data_url(url: &str) -> Option<Arc<RenderImage>> {
    let (_, data) = url.split_once(";base64,")?;
    decode_avatar_image(&from_base64(data)?)
}

fn from_base64(text: &str) -> Option<Vec<u8>> {
    let text = text.trim_end_matches('=').as_bytes();
    let mut bytes = Vec::with_capacity(text.len() * 3 / 4);
    for four in text.chunks(4) {
        let mut bits = 0_u32;
        for (place, sign) in four.iter().enumerate() {
            let value = SIGNS.iter().position(|known| known == sign)?;
            bits |= (value as u32) << (18 - 6 * place);
        }
        let [_, held @ ..] = bits.to_be_bytes();
        bytes.extend(&held[..four.len() - 1]);
    }
    Some(bytes)
}

const SIGNS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub(crate) fn base64(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for three in bytes.chunks(3) {
        let at = |n: usize| u32::from(three.get(n).copied().unwrap_or(0));
        let bits = at(0) << 16 | at(1) << 8 | at(2);
        for place in 0..4 {
            text.push(if place <= three.len() {
                char::from(SIGNS[(bits >> (18 - 6 * place)) as usize & 63])
            } else {
                '='
            });
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_pads_what_is_left_over() {
        for (bytes, text) in [
            (&b""[..], ""),
            (b"f", "Zg=="),
            (b"fo", "Zm8="),
            (b"foo", "Zm9v"),
            (b"foobar", "Zm9vYmFy"),
            (&[0xff, 0xfe, 0xfd], "//79"),
        ] {
            assert_eq!(base64(bytes), text);
            assert_eq!(from_base64(text).as_deref(), Some(bytes));
        }
        assert_eq!(from_base64("Zm9v YmFy"), None);
    }

    #[test]
    fn a_files_type_is_told_by_its_extension() {
        assert_eq!(content_type("Photo.JPG"), "image/jpeg");
        assert_eq!(content_type("notes.txt"), "text/plain");
        assert_eq!(content_type("main.rs"), "text/plain");
        assert_eq!(content_type("README.md"), "text/markdown");
        assert_eq!(content_type("disk.img"), "application/octet-stream");
        assert_eq!(content_type("no-extension"), "application/octet-stream");
    }
}
