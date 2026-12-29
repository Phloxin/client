// The DMA-BUF modifiers the GPU can import for a format, asked of EGL on the encoder's render
// node, as the references do (OBS, libwebrtc). Mesa answers EGL and VA-API imports from the same
// driver, so what EGL lists is what the video processor takes.
//
// libEGL is loaded when it is first asked and not when the program starts: a machine without it
// still runs the program, and captures through memory buffers.

use std::{
    ffi::{CStr, c_char, c_void},
    ptr,
    sync::{Mutex, OnceLock},
};

use crate::video::linux::va::RENDER_NODE;

type Display = *mut c_void;
type Device = *mut c_void;

const EGL_FALSE: u32 = 0;
const EGL_TRUE: u32 = 1;
const EGL_NONE: i32 = 0x3038;
const EGL_TRACK_REFERENCES_KHR: i32 = 0x3352;
const EGL_EXTENSIONS: i32 = 0x3055;
const EGL_NO_DISPLAY: Display = ptr::null_mut();

fn platform_display_attribs(client_extensions: &str) -> (&'static [i32], bool) {
    if client_extensions.split_whitespace().any(|e| e == "EGL_KHR_display_reference") {
        (&[EGL_TRACK_REFERENCES_KHR, EGL_TRUE as i32, EGL_NONE], true)
    } else {
        (&[EGL_NONE], false)
    }
}

fn query_one_format_modifiers(mut call: impl FnMut(i32, *mut u64, *mut u32, *mut i32) -> u32) -> Option<Vec<u64>> {
    let mut count = 0i32;
    if call(0, ptr::null_mut(), ptr::null_mut(), &mut count) == EGL_FALSE || count < 0 {
        return None;
    }
    let mut found = vec![0u64; count as usize];
    let mut external = vec![0u32; found.len()];
    if !found.is_empty() {
        if call(count, found.as_mut_ptr(), external.as_mut_ptr(), &mut count) == EGL_FALSE || count < 0 {
            return None;
        }
        found.truncate((count as usize).min(found.len()));
    }
    found.retain(|&m| m != DRM_FORMAT_MOD_INVALID);
    found.push(DRM_FORMAT_MOD_INVALID);
    Some(found)
}
const EGL_PLATFORM_DEVICE_EXT: u32 = 0x313F;
const EGL_DRM_RENDER_NODE_FILE_EXT: i32 = 0x3377;
/// The implicit modifier: the buffer's layout is known to the driver alone.
pub(super) const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

const LIBRARY: &CStr = c"libEGL.so.1";

// Nothing is taken from here, so the linker, which leaves out libraries nothing is taken from, does
// not make the program depend on it. It is named for the systems that keep each library in a folder
// of its own (Nix): the linker there writes the folders of the libraries it is given into the
// program's run path, and that is where `dlopen` then finds this one.
#[link(name = "EGL")]
unsafe extern "C" {}

type GetProcAddress = unsafe extern "C" fn(name: *const c_char) -> *mut c_void;
type Initialize = unsafe extern "C" fn(display: Display, major: *mut i32, minor: *mut i32) -> u32;
type Terminate = unsafe extern "C" fn(display: Display) -> u32;
type QueryString = unsafe extern "C" fn(display: Display, name: i32) -> *const c_char;
type QueryDevices = unsafe extern "C" fn(max: i32, devices: *mut Device, count: *mut i32) -> u32;
type QueryDeviceString = unsafe extern "C" fn(device: Device, name: i32) -> *const c_char;
type GetPlatformDisplay = unsafe extern "C" fn(platform: u32, native: *mut c_void, attributes: *const i32) -> Display;
type QueryModifiers =
    unsafe extern "C" fn(display: Display, format: i32, max: i32, modifiers: *mut u64, external: *mut u32, count: *mut i32) -> u32;

/// What is called of the loaded library. It is never unloaded: the driver behind it may have
/// threads.
struct Egl {
    get_proc_address: GetProcAddress,
    initialize: Initialize,
    terminate: Terminate,
    query_string: QueryString,
}

impl Egl {
    /// Loads `library`, an error where there is none.
    fn load(library: &CStr) -> Result<Egl, String> {
        // SAFETY: a terminated name; the library's start-up code runs as it does for any program linked to it.
        let handle = unsafe { libc::dlopen(library.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if handle.is_null() {
            // SAFETY: the text of this thread's last error, or null; copied before the next call.
            let reason = unsafe {
                let text = libc::dlerror();
                if text.is_null() { "no reason given".into() } else { CStr::from_ptr(text).to_string_lossy().into_owned() }
            };
            return Err(format!("EGL could not be loaded: {reason}"));
        }
        // SAFETY: a loaded library, and each type is the function pointer type of the entry point named.
        unsafe {
            Ok(Egl {
                get_proc_address: symbol(handle, c"eglGetProcAddress")?,
                initialize: symbol(handle, c"eglInitialize")?,
                terminate: symbol(handle, c"eglTerminate")?,
                query_string: symbol(handle, c"eglQueryString")?,
            })
        }
    }

    /// An extension's entry point by name.
    ///
    /// # Safety
    /// `T` is the function pointer type of that entry point.
    unsafe fn proc<T>(&self, name: &CStr) -> Result<T, String> {
        // SAFETY: a lookup by a terminated name, the rest is the caller's promise.
        unsafe { function((self.get_proc_address)(name.as_ptr()), name) }
    }
}

/// An entry point that `library` exports.
///
/// # Safety
/// `library` is a loaded library and `T` the function pointer type of that entry point.
unsafe fn symbol<T>(library: *mut c_void, name: &CStr) -> Result<T, String> {
    // SAFETY: a lookup by a terminated name, the rest is the caller's promise.
    unsafe { function(libc::dlsym(library, name.as_ptr()), name) }
}

/// What was found for `name` as a function, an error when that is nothing.
///
/// # Safety
/// `T` is the function pointer type of what is at `found`.
unsafe fn function<T>(found: *mut c_void, name: &CStr) -> Result<T, String> {
    if found.is_null() {
        return Err(format!("EGL has no {}", name.to_string_lossy()));
    }
    // SAFETY: not null, and as the caller promises.
    Ok(unsafe { std::mem::transmute_copy(&found) })
}

/// For each of `fourccs`, the modifiers the render node imports, the implicit one last. An error
/// where EGL is not there or does not say.
pub(super) fn modifiers(fourccs: &[u32]) -> Result<Vec<(u32, Vec<u64>)>, String> {
    static EGL: OnceLock<Result<Egl, String>> = OnceLock::new();
    modifiers_from(EGL.get_or_init(|| Egl::load(LIBRARY)).as_ref().map_err(Clone::clone)?, fourccs)
}

fn modifiers_from(egl: &Egl, fourccs: &[u32]) -> Result<Vec<(u32, Vec<u64>)>, String> {
    // Every capture asks on the same display, and the first that is done closes it.
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let _turn = ONE_AT_A_TIME.lock();
    // SAFETY: the types are those the extensions define.
    let (query_devices, device_string, platform_display, query_modifiers) = unsafe {
        (
            egl.proc::<QueryDevices>(c"eglQueryDevicesEXT")?,
            egl.proc::<QueryDeviceString>(c"eglQueryDeviceStringEXT")?,
            egl.proc::<GetPlatformDisplay>(c"eglGetPlatformDisplayEXT")?,
            egl.proc::<QueryModifiers>(c"eglQueryDmaBufModifiersEXT")?,
        )
    };

    let mut devices = [ptr::null_mut(); 16];
    let mut count = 0;
    // SAFETY: the array holds 16 entries, count is written.
    if unsafe { query_devices(devices.len() as i32, devices.as_mut_ptr(), &mut count) } == 0 {
        return Err("eglQueryDevicesEXT failed".into());
    }
    let device = devices[..count.max(0) as usize]
        .iter()
        .copied()
        .find(|&device| {
            // SAFETY: a valid device, the string is owned by EGL.
            let node = unsafe { device_string(device, EGL_DRM_RENDER_NODE_FILE_EXT) };
            !node.is_null() && unsafe { CStr::from_ptr(node) } == RENDER_NODE
        })
        .ok_or_else(|| format!("no EGL device on {}", RENDER_NODE.to_string_lossy()))?;

    // SAFETY: client extension query uses EGL_NO_DISPLAY.
    let client_exts = unsafe {
        let raw = (egl.query_string)(EGL_NO_DISPLAY, EGL_EXTENSIONS);
        if raw.is_null() { String::new() } else { CStr::from_ptr(raw).to_string_lossy().into_owned() }
    };
    let (attributes, should_terminate) = platform_display_attribs(&client_exts);
    // SAFETY: a device from the list and a terminated attribute list.
    let display = unsafe { platform_display(EGL_PLATFORM_DEVICE_EXT, device, attributes.as_ptr()) };
    if display.is_null() {
        return Err("eglGetPlatformDisplayEXT failed".into());
    }
    // SAFETY: a display from EGL, the version is not needed.
    if unsafe { (egl.initialize)(display, ptr::null_mut(), ptr::null_mut()) } == 0 {
        return Err("eglInitialize failed".into());
    }
    let result = (|| {
        // SAFETY: an initialized display, the string is owned by EGL.
        let extensions = unsafe { (egl.query_string)(display, EGL_EXTENSIONS) };
        let extensions = if extensions.is_null() { String::new() } else { unsafe { CStr::from_ptr(extensions) }.to_string_lossy().into_owned() };
        if !extensions.split(' ').any(|e| e == "EGL_EXT_image_dma_buf_import_modifiers") {
            return Err("EGL lacks EGL_EXT_image_dma_buf_import_modifiers".to_string());
        }
        let mut lists = Vec::new();
        for &fourcc in fourccs {
            let found = query_one_format_modifiers(|max, mods, ext, count| {
                // SAFETY: caller sizes both arrays to `max` when `max > 0`.
                unsafe { query_modifiers(display, fourcc as i32, max, mods, ext, count) }
            });
            match found {
                Some(mods) => lists.push((fourcc, mods)),
                None => tracing::warn!(format = %super::fourcc_text(fourcc), "eglQueryDmaBufModifiersEXT returned EGL_FALSE; skipping format"),
            }
        }
        Ok(lists)
    })();
    if should_terminate {
        // SAFETY: EGL_KHR_display_reference is enabled with EGL_TRACK_REFERENCES_KHR=EGL_TRUE, so
        // terminating decrements our own reference instead of tearing down a shared display.
        unsafe { (egl.terminate)(display) };
    }
    result
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// What a capture is told on a machine that has no libEGL.
    pub(crate) fn modifiers_without_the_library(fourccs: &[u32]) -> Result<Vec<(u32, Vec<u64>)>, String> {
        modifiers_from(&Egl::load(c"libEGL-of-no-machine.so.1")?, fourccs)
    }

    #[test]
    fn the_library_is_found_and_has_what_is_called_of_it() {
        // Loading it opens no GPU.
        assert_eq!(Egl::load(LIBRARY).err(), None);
    }

    #[test]
    fn a_library_that_is_not_there_is_an_error_that_names_it() {
        let error = modifiers_without_the_library(&[]).unwrap_err();
        assert!(error.contains("libEGL-of-no-machine.so.1"), "{error}");
    }

    #[test]
    fn query_one_format_modifiers_rejects_egl_false_on_count_and_fill() {
        // EGL_FALSE on first (count) call must return None rather than [DRM_FORMAT_MOD_INVALID].
        assert_eq!(query_one_format_modifiers(|_, _, _, _| 0), None);
        // EGL_FALSE on second (fill) call must also return None.
        let mut call = 0;
        let got = query_one_format_modifiers(|max, _mods, _ext, count| {
            call += 1;
            unsafe {
                if max == 0 {
                    *count = 1;
                    1
                } else {
                    0
                }
            }
        });
        assert_eq!(got, None);
        assert_eq!(call, 2);
        // Success appends DRM_FORMAT_MOD_INVALID once after concrete modifiers.
        let got = query_one_format_modifiers(|max, mods, _ext, count| unsafe {
            if max == 0 {
                *count = 2;
            } else {
                *mods.add(0) = 7;
                *mods.add(1) = DRM_FORMAT_MOD_INVALID;
                *count = 2;
            }
            1
        });
        assert_eq!(got, Some(vec![7, DRM_FORMAT_MOD_INVALID]));
    }

    #[test]
    fn platform_display_attribs_only_terminate_when_ref_tracking_supported() {
        let (attribs, should_terminate) = platform_display_attribs("EGL_EXT_platform_base EGL_EXT_device_query");
        assert_eq!(attribs, &[EGL_NONE]);
        assert!(!should_terminate);

        let (attribs, should_terminate) = platform_display_attribs("EGL_EXT_platform_base EGL_KHR_display_reference");
        assert_eq!(attribs, &[EGL_TRACK_REFERENCES_KHR, EGL_TRUE as i32, EGL_NONE]);
        assert!(should_terminate);
    }
}
