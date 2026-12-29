// What can be shared: the screens and the windows, with a small picture of each.
//
// Listing asks nothing of the programs that own the windows: it reads what the system holds about
// them. A window's picture does: `PrintWindow` has the window draw itself on its owner's thread and
// waits until it has. So the pictures are made on a thread of their own, for a limited time, and a
// source whose picture is not there by then is listed without one.

use std::{
    sync::{Mutex, PoisonError, mpsc},
    thread,
    time::{Duration, Instant},
};

use ::windows::{
    Win32::{
        Foundation::{HWND, LPARAM, RECT},
        Graphics::{
            Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DWMWINDOWATTRIBUTE, DwmGetWindowAttribute},
            Gdi::{
                BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
                DeleteDC, DeleteObject, EnumDisplayMonitors, GdiFlush, GetDC, GetMonitorInfoW, HBITMAP, HDC, HGDIOBJ,
                HMONITOR, MONITORINFO, ReleaseDC, SRCCOPY, SelectObject,
            },
        },
        Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow},
        UI::WindowsAndMessaging::{
            EnumWindows, GWL_EXSTYLE, GetWindowLongPtrW, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId,
            IsHungAppWindow, IsIconic, IsWindowVisible, MONITORINFOF_PRIMARY, PW_RENDERFULLCONTENT, WS_EX_TOOLWINDOW,
        },
    },
    core::BOOL,
};

/// The size of a picture. A source of another shape has transparent bars beside or above it.
const THUMBNAIL_WIDTH: usize = 320;
const THUMBNAIL_HEIGHT: usize = 180;

/// How long the pictures of one list are waited for. Under the 5 s after which a list counts as not
/// coming, so that a list with a window that does not answer still arrives in time.
const PICTURES_LIMIT: Duration = Duration::from_secs(4);

/// A screen or a window that can be shared.
#[derive(Clone, Debug)]
pub struct Source {
    /// `screen:<x>,<y>` (a point on the screen) or `window:<handle>:0`.
    pub id: String,
    pub title: String,
    pub is_screen: bool,
    pub thumbnail: Option<Thumbnail>,
}

/// A small picture of a source: `width * height` pixels, BGRA.
#[derive(Clone, Debug)]
pub struct Thumbnail {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// What a source's picture is made from.
#[derive(Clone, Copy)]
enum Target {
    /// A monitor's place on the virtual screen.
    Screen(RECT),
    Window(isize),
}

/// The screens, the primary one first, and then the windows, the topmost first, each with a picture
/// when `thumbnails` and it gives one. With `thumbnails` this can take `PICTURES_LIMIT`.
///
/// Left out of the windows: the invisible, cloaked and minimised ones, tool windows, those without a
/// title and this process's own.
///
/// Places and sizes are physical pixels in a process that is per monitor DPI aware
/// (`make_dpi_aware`), as one that captures has to be.
pub fn list_sources(thumbnails: bool) -> Vec<Source> {
    let mut found = screens();
    found.extend(windows());
    let (mut sources, targets): (Vec<_>, Vec<_>) = found.into_iter().unzip();
    if thumbnails {
        add_pictures(&mut sources, targets);
    }
    sources
}

fn screens() -> Vec<(Source, Target)> {
    unsafe extern "system" fn monitor(monitor: HMONITOR, _: HDC, _: *mut RECT, found: LPARAM) -> BOOL {
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        // SAFETY: `info` says its size; `found` is the vector `screens` waits with.
        unsafe {
            if GetMonitorInfoW(monitor, &mut info).as_bool() {
                (*(found.0 as *mut Vec<MONITORINFO>)).push(info);
            }
        }
        true.into()
    }
    let mut monitors: Vec<MONITORINFO> = Vec::new();
    // SAFETY: the callback runs during the call alone, on this thread, and the vector outlives it.
    let listed = unsafe { EnumDisplayMonitors(None, None, Some(monitor), LPARAM(&raw mut monitors as isize)) };
    if !listed.as_bool() {
        tracing::warn!("the screens cannot be listed");
    }
    monitors.sort_by_key(|info| (info.dwFlags & MONITORINFOF_PRIMARY == 0, info.rcMonitor.left, info.rcMonitor.top));
    let alone = monitors.len() == 1;
    monitors
        .iter()
        .enumerate()
        .map(|(number, info)| {
            let place = info.rcMonitor;
            let (x, y) = (place.left + (place.right - place.left) / 2, place.top + (place.bottom - place.top) / 2);
            let title = if alone { "Entire screen".to_owned() } else { format!("Screen {}", number + 1) };
            let source = Source { id: format!("screen:{x},{y}"), title, is_screen: true, thumbnail: None };
            (source, Target::Screen(place))
        })
        .collect()
}

fn windows() -> Vec<(Source, Target)> {
    unsafe extern "system" fn window(window: HWND, found: LPARAM) -> BOOL {
        // SAFETY: `found` is the vector `windows` waits with.
        unsafe { (*(found.0 as *mut Vec<isize>)).push(window.0 as isize) };
        true.into()
    }
    let mut handles: Vec<isize> = Vec::new();
    // SAFETY: the callback runs during the call alone, on this thread, and the vector outlives it.
    if let Err(error) = unsafe { EnumWindows(Some(window), LPARAM(&raw mut handles as isize)) } {
        tracing::warn!(%error, "the windows cannot be listed");
    }
    handles
        .into_iter()
        .filter_map(|handle| {
            let title = offered(HWND(handle as *mut _))?;
            let source = Source { id: format!("window:{handle}:0"), title, is_screen: false, thumbnail: None };
            Some((source, Target::Window(handle)))
        })
        .collect()
}

/// The title of `window`, when it is one a person can choose.
fn offered(window: HWND) -> Option<String> {
    // SAFETY: plain calls; a window that has gone in the meantime makes them answer nothing.
    unsafe {
        if !IsWindowVisible(window).as_bool() || IsIconic(window).as_bool() {
            return None;
        }
        if GetWindowLongPtrW(window, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0 {
            return None;
        }
        // Visible to Windows and shown nowhere: on another virtual desktop, or a suspended app's.
        if attribute::<u32>(window, DWMWA_CLOAKED).is_some_and(|cloaked| cloaked != 0) {
            return None;
        }
        let mut owner = 0;
        GetWindowThreadProcessId(window, Some(&mut owner));
        // Our own go before their title is read: reading it asks the window's thread, which may be
        // the one that waits for this list.
        if owner == 0 || owner == std::process::id() {
            return None;
        }
        let mut text = [0u16; 512];
        let length = GetWindowTextW(window, &mut text).max(0) as usize;
        let title = String::from_utf16_lossy(&text[..length]);
        Some(title.trim().to_owned()).filter(|title| !title.is_empty())
    }
}

/// What the desktop's compositor says of `window`. `T` is the plain type `which` is documented with.
fn attribute<T: Default>(window: HWND, which: DWMWINDOWATTRIBUTE) -> Option<T> {
    let mut value = T::default();
    // SAFETY: the call writes at most the size given.
    let asked = unsafe { DwmGetWindowAttribute(window, which, (&raw mut value).cast(), size_of::<T>() as u32) };
    asked.ok().map(|()| value)
}

/// Makes the pictures on a thread of their own and takes those that are there within the limit.
fn add_pictures(sources: &mut [Source], targets: Vec<Target>) {
    let (made, pictures) = mpsc::channel();
    let spawned = thread::Builder::new().name("pylon-media thumbnails".into()).spawn(move || {
        for (index, target) in targets.into_iter().enumerate() {
            // Once nobody waits, the rest is not made.
            if let Some(picture) = picture(target)
                && made.send((index, picture)).is_err()
            {
                return;
            }
        }
    });
    if let Err(error) = spawned {
        tracing::warn!(%error, "no thread for the pictures of what can be shared");
        return;
    }
    let until = Instant::now() + PICTURES_LIMIT;
    loop {
        match pictures.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok((index, picture)) => sources[index].thumbnail = Some(picture),
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                tracing::warn!("a window takes too long with its picture, the list goes without what is missing");
                break;
            }
        }
    }
}

fn picture(target: Target) -> Option<Thumbnail> {
    match target {
        Target::Screen(place) => screen_picture(place),
        Target::Window(handle) => window_picture(handle),
    }
}

fn screen_picture(place: RECT) -> Option<Thumbnail> {
    let canvas = Canvas::new(place.right - place.left, place.bottom - place.top)?;
    // SAFETY: the whole screen's DC, given back below; the canvas has the size that is copied.
    let copied = unsafe {
        let screen = GetDC(None);
        if screen.is_invalid() {
            return None;
        }
        let copied = BitBlt(canvas.dc, 0, 0, canvas.width, canvas.height, Some(screen), place.left, place.top, SRCCOPY);
        ReleaseDC(None, screen);
        copied
    };
    // A locked or disconnected desktop refuses.
    copied.ok()?;
    let all = Part { x: 0, y: 0, width: canvas.width as usize, height: canvas.height as usize };
    Some(fit(canvas.pixels(), canvas.width as usize, all))
}

/// The windows being asked for their picture now. One that does not answer stays in here and is not
/// asked again: each further list would leave one more thread waiting for it.
static ASKED: Mutex<Vec<isize>> = Mutex::new(Vec::new());

/// A window's place in `ASKED`, for as long as it is being asked.
struct Asking(isize);

impl Asking {
    /// `None` while the window is being asked already.
    fn begin(window: isize) -> Option<Asking> {
        let mut asked = ASKED.lock().unwrap_or_else(PoisonError::into_inner);
        if asked.contains(&window) {
            return None;
        }
        asked.push(window);
        Some(Asking(window))
    }
}

impl Drop for Asking {
    fn drop(&mut self) {
        ASKED.lock().unwrap_or_else(PoisonError::into_inner).retain(|&window| window != self.0);
    }
}

fn window_picture(handle: isize) -> Option<Thumbnail> {
    let window = HWND(handle as *mut _);
    // SAFETY: a plain call.
    if unsafe { IsHungAppWindow(window) }.as_bool() {
        return None;
    }
    let _asking = Asking::begin(handle)?;
    let mut whole = RECT::default();
    // SAFETY: the call writes one rectangle.
    unsafe { GetWindowRect(window, &mut whole) }.ok()?;
    let canvas = Canvas::new(whole.right - whole.left, whole.bottom - whole.top)?;
    // SAFETY: the canvas has the window's size. The full content is what the compositor shows, which
    // programs that draw with the GPU give no other way.
    if !unsafe { PrintWindow(window, canvas.dc, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT)) }.as_bool() {
        return None;
    }
    // The window's rectangle takes in the border it is resized by, where nothing is drawn.
    let shown = attribute::<Frame>(window, DWMWA_EXTENDED_FRAME_BOUNDS).map_or(whole, |frame| frame.0);
    let (width, height) = (canvas.width as usize, canvas.height as usize);
    let part = Part::within(shown, whole, width, height);
    Some(fit(canvas.pixels(), width, part))
}

/// A rectangle as `attribute` takes it.
#[derive(Default)]
#[repr(transparent)]
struct Frame(RECT);

/// A picture in memory that GDI can draw into: 32 bits a pixel, the top row first.
struct Canvas {
    dc: HDC,
    bitmap: HBITMAP,
    before: HGDIOBJ,
    bits: *const u8,
    width: i32,
    height: i32,
}

impl Canvas {
    fn new(width: i32, height: i32) -> Option<Canvas> {
        if width <= 0 || height <= 0 {
            return None;
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                // Negative: the top row first.
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: `info` and `bits` live through the calls; what is made is freed on every way out.
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return None;
            }
            let mut bits = std::ptr::null_mut();
            let Ok(bitmap) = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
                let _ = DeleteDC(dc);
                return None;
            };
            let before = SelectObject(dc, bitmap.into());
            Some(Canvas { dc, bitmap, before, bits: bits.cast_const().cast(), width, height })
        }
    }

    /// The pixels, BGRA.
    fn pixels(&self) -> &[u8] {
        // SAFETY: GDI holds no drawing back after the flush, and the bitmap, of four bytes a pixel
        // with no padding between rows, lives as long as `self`.
        unsafe {
            let _ = GdiFlush();
            std::slice::from_raw_parts(self.bits, self.width as usize * self.height as usize * 4)
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: what `new` made, each freed once; the bitmap is taken out of the DC first.
        unsafe {
            SelectObject(self.dc, self.before);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

/// A rectangle of pixels of a picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Part {
    x: usize,
    y: usize,
    width: usize,
    height: usize,
}

impl Part {
    /// The part of a `width` by `height` picture of `whole` that `shown` covers. All of it when
    /// they do not overlap.
    fn within(shown: RECT, whole: RECT, width: usize, height: usize) -> Part {
        let across = |at: i32| (at - whole.left).clamp(0, width as i32) as usize;
        let down = |at: i32| (at - whole.top).clamp(0, height as i32) as usize;
        let (left, right) = (across(shown.left), across(shown.right));
        let (top, bottom) = (down(shown.top), down(shown.bottom));
        if right <= left || bottom <= top {
            return Part { x: 0, y: 0, width, height };
        }
        Part { x: left, y: top, width: right - left, height: bottom - top }
    }
}

/// `part` of a BGRA picture `stride` pixels wide as a thumbnail: its shape kept, never enlarged,
/// centred, opaque, with transparent bars around it. Each pixel is the mean of those it stands for.
/// `part` has at least one pixel.
fn fit(pixels: &[u8], stride: usize, part: Part) -> Thumbnail {
    let (width, height) = if part.width * THUMBNAIL_HEIGHT > part.height * THUMBNAIL_WIDTH {
        let width = part.width.min(THUMBNAIL_WIDTH);
        (width, ((part.height * width + part.width / 2) / part.width).max(1))
    } else {
        let height = part.height.min(THUMBNAIL_HEIGHT);
        (((part.width * height + part.height / 2) / part.height).max(1), height)
    };
    let (left, top) = ((THUMBNAIL_WIDTH - width) / 2, (THUMBNAIL_HEIGHT - height) / 2);
    let mut out = vec![0; THUMBNAIL_WIDTH * THUMBNAIL_HEIGHT * 4];
    for row in 0..height {
        let from_y = row * part.height / height;
        let to_y = ((row + 1) * part.height / height).max(from_y + 1);
        for column in 0..width {
            let from_x = column * part.width / width;
            let to_x = ((column + 1) * part.width / width).max(from_x + 1);
            let mut sum = [0u32; 3];
            for y in from_y..to_y {
                let start = ((part.y + y) * stride + part.x + from_x) * 4;
                for pixel in pixels[start..start + (to_x - from_x) * 4].as_chunks::<4>().0 {
                    for (sum, &value) in sum.iter_mut().zip(pixel) {
                        *sum += u32::from(value);
                    }
                }
            }
            let count = ((to_x - from_x) * (to_y - from_y)) as u32;
            let at = ((top + row) * THUMBNAIL_WIDTH + left + column) * 4;
            for (out, sum) in out[at..at + 3].iter_mut().zip(sum) {
                *out = ((sum + count / 2) / count) as u8;
            }
            out[at + 3] = 255;
        }
    }
    Thumbnail { width: THUMBNAIL_WIDTH as u32, height: THUMBNAIL_HEIGHT as u32, pixels: out }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: [u8; 4] = [0, 0, 255, 0];
    const BLUE: [u8; 4] = [255, 0, 0, 0];
    const WHITE: [u8; 4] = [255, 255, 255, 0];

    fn painted(width: usize, height: usize, colour: impl Fn(usize, usize) -> [u8; 4]) -> Vec<u8> {
        (0..height).flat_map(|y| (0..width).map(move |x| (x, y))).flat_map(|(x, y)| colour(x, y)).collect()
    }

    fn all(width: usize, height: usize) -> Part {
        Part { x: 0, y: 0, width, height }
    }

    /// The first and last column and row with an opaque pixel.
    fn opaque(picture: &Thumbnail) -> (usize, usize, usize, usize) {
        let at: Vec<_> = (0..picture.pixels.len() / 4)
            .filter(|i| picture.pixels[i * 4 + 3] == 255)
            .map(|i| (i % THUMBNAIL_WIDTH, i / THUMBNAIL_WIDTH))
            .collect();
        let columns = at.iter().map(|&(x, _)| x);
        let rows = at.iter().map(|&(_, y)| y);
        (columns.clone().min().unwrap(), columns.max().unwrap(), rows.clone().min().unwrap(), rows.max().unwrap())
    }

    fn pixel(picture: &Thumbnail, x: usize, y: usize) -> [u8; 4] {
        let at = (y * THUMBNAIL_WIDTH + x) * 4;
        picture.pixels[at..at + 4].try_into().unwrap()
    }

    #[test]
    fn a_square_source_keeps_its_shape_between_transparent_bars() {
        let source = painted(640, 640, |x, _| if x < 320 { RED } else { BLUE });
        let picture = fit(&source, 640, all(640, 640));
        assert_eq!((picture.width, picture.height), (320, 180));
        assert_eq!(picture.pixels.len(), 320 * 180 * 4);
        assert_eq!(opaque(&picture), (70, 249, 0, 179));
        assert_eq!(pixel(&picture, 70, 90), [0, 0, 255, 255]);
        assert_eq!(pixel(&picture, 249, 90), [255, 0, 0, 255]);
        assert_eq!(pixel(&picture, 69, 90), [0, 0, 0, 0]);
    }

    #[test]
    fn a_wide_source_has_its_bars_above_and_below() {
        let picture = fit(&painted(1920, 540, |_, _| WHITE), 1920, all(1920, 540));
        assert_eq!(opaque(&picture), (0, 319, 45, 134));
    }

    #[test]
    fn a_small_source_is_not_enlarged() {
        let picture = fit(&painted(100, 50, |_, _| WHITE), 100, all(100, 50));
        assert_eq!(opaque(&picture), (110, 209, 65, 114));
    }

    #[test]
    fn a_pixel_is_the_mean_of_those_it_stands_for() {
        let source = painted(640, 360, |x, y| if (x + y) % 2 == 0 { WHITE } else { [0, 0, 0, 0] });
        let picture = fit(&source, 640, all(640, 360));
        assert_eq!(pixel(&picture, 0, 0), [128, 128, 128, 255]);
        assert_eq!(pixel(&picture, 319, 179), [128, 128, 128, 255]);
    }

    #[test]
    fn only_what_the_window_shows_is_in_its_picture() {
        // A window's rectangle with the frame shown 8 pixels inside it at the sides and below.
        let whole = RECT { left: 100, top: 50, right: 756, bottom: 418 };
        let shown = RECT { left: 108, top: 50, right: 748, bottom: 410 };
        let part = Part::within(shown, whole, 656, 368);
        assert_eq!(part, Part { x: 8, y: 0, width: 640, height: 360 });
        let inside = |x: usize, y: usize| (8..648).contains(&x) && y < 360;
        let source = painted(656, 368, |x, y| if inside(x, y) { RED } else { WHITE });
        let picture = fit(&source, 656, part);
        assert!(picture.pixels.as_chunks::<4>().0.iter().all(|&p| p == [0, 0, 255, 255]));
    }

    #[test]
    fn a_frame_that_is_nowhere_in_the_window_leaves_the_whole_picture() {
        let whole = RECT { left: 0, top: 0, right: 64, bottom: 32 };
        let elsewhere = RECT { left: 200, top: 200, right: 300, bottom: 300 };
        assert_eq!(Part::within(elsewhere, whole, 64, 32), all(64, 32));
    }

    #[test]
    fn a_window_being_asked_for_its_picture_is_not_asked_again() {
        let first = Asking::begin(-1).expect("nobody asks yet");
        assert!(Asking::begin(-1).is_none());
        drop(first);
        assert!(Asking::begin(-1).is_some());
    }
}
