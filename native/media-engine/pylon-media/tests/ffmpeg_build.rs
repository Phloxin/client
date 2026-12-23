// What the FFmpeg this crate is linked against must contain. There are three builds of it (the dev
// shell's, the lean Linux one and the lean Windows one), each configured in a place of its own, and
// a component one of them lacks shows only when a machine needs it: a card no test machine has, or
// a machine without one. So the linked library is asked for each by name. Only its own lists are
// read: no encoder, decoder or device is opened, and nothing here says that a card or a driver
// works.

#![cfg(all(feature = "ffmpeg", any(target_os = "linux", target_os = "windows")))]

use std::{
    ffi::{CStr, c_void},
    ptr,
};

use ffmpeg_sys_next as ff;

/// The encoders: on Linux VA-API's two, on Windows Quick Sync's and AMD's; on both NVIDIA's, the one
/// in software for a machine whose card does not encode, and the preview's JPEG.
#[cfg(target_os = "linux")]
const ENCODERS: &[&CStr] = &[c"h264_vaapi", c"av1_vaapi", c"h264_nvenc", c"libopenh264", c"mjpeg"];
#[cfg(target_os = "windows")]
const ENCODERS: &[&CStr] = &[c"h264_qsv", c"h264_nvenc", c"h264_amf", c"av1_amf", c"libopenh264", c"mjpeg"];

/// The decoders: those in software, the one AV1's hardware decoding attaches to, and on Linux the
/// one for webcams that send JPEG pictures.
#[cfg(target_os = "linux")]
const DECODERS: &[&CStr] = &[c"h264", c"vp9", c"av1", c"libdav1d", c"mjpeg"];
#[cfg(target_os = "windows")]
const DECODERS: &[&CStr] = &[c"h264", c"vp9", c"av1", c"libdav1d"];

/// The decoders that decode on a card, each with the kinds of device it takes. FFmpeg calls NVDEC's
/// device "cuda".
#[cfg(target_os = "linux")]
const HARDWARE: &[(&CStr, &[&str])] = &[(c"h264", &["vaapi", "cuda"]), (c"vp9", &["vaapi", "cuda"]), (c"av1", &["vaapi"])];
#[cfg(target_os = "windows")]
const HARDWARE: &[(&CStr, &[&str])] = &[(c"h264", &["d3d11va"]), (c"vp9", &["d3d11va"]), (c"av1", &["d3d11va"])];

/// Options only our patches give an encoder: with one of them there, its patch is in the build.
/// (The change to AMD's encoders adds no option, so it is not seen here.)
#[cfg(target_os = "linux")]
const PATCHED: &[(&CStr, &CStr)] = &[(c"h264_vaapi", c"filler"), (c"h264_nvenc", c"reconfig_idr"), (c"libopenh264", c"scene_change_detect")];
#[cfg(target_os = "windows")]
const PATCHED: &[(&CStr, &CStr)] = &[(c"h264_nvenc", c"reconfig_idr"), (c"libopenh264", c"scene_change_detect")];

fn text(name: &CStr) -> String {
    name.to_string_lossy().into_owned()
}

/// The kinds of device FFmpeg's decoder `name` takes, by FFmpeg's names for them.
fn hardware_of(name: &CStr) -> Vec<String> {
    let mut kinds = Vec::new();
    // SAFETY: a lookup by a terminated name, then reads of the decoder's static list of hardware
    // configurations, which ends with a null. Every device type has a terminated static name.
    unsafe {
        let decoder = ff::avcodec_find_decoder_by_name(name.as_ptr());
        if decoder.is_null() {
            return kinds;
        }
        for i in 0.. {
            let config = ff::avcodec_get_hw_config(decoder, i);
            if config.is_null() {
                break;
            }
            let kind = ff::av_hwdevice_get_type_name((*config).device_type);
            if !kind.is_null() {
                kinds.push(text(CStr::from_ptr(kind)));
            }
        }
    }
    kinds
}

/// Whether FFmpeg's encoder `name` has an option `option` of its own.
fn has_option(name: &CStr, option: &CStr) -> bool {
    // SAFETY: a lookup by a terminated name; av_opt_find reads the encoder's static option table
    // through its class, as AV_OPT_SEARCH_FAKE_OBJ asks, and takes no object.
    unsafe {
        let encoder = ff::avcodec_find_encoder_by_name(name.as_ptr());
        if encoder.is_null() || (*encoder).priv_class.is_null() {
            return false;
        }
        let mut class = (*encoder).priv_class;
        let object: *mut c_void = (&raw mut class).cast();
        !ff::av_opt_find(object, option.as_ptr(), ptr::null(), 0, ff::AV_OPT_SEARCH_FAKE_OBJ as _).is_null()
    }
}

#[test]
fn the_linked_ffmpeg_has_every_encoder_by_name() {
    // SAFETY: a lookup by a terminated name.
    let missing: Vec<_> = ENCODERS.iter().filter(|name| unsafe { ff::avcodec_find_encoder_by_name(name.as_ptr()) }.is_null()).map(|name| text(name)).collect();
    assert_eq!(missing, Vec::<String>::new(), "encoders missing from the linked FFmpeg");
}

#[test]
fn the_linked_ffmpeg_has_every_decoder_by_name() {
    // SAFETY: a lookup by a terminated name.
    let missing: Vec<_> = DECODERS.iter().filter(|name| unsafe { ff::avcodec_find_decoder_by_name(name.as_ptr()) }.is_null()).map(|name| text(name)).collect();
    assert_eq!(missing, Vec::<String>::new(), "decoders missing from the linked FFmpeg");
}

#[test]
fn the_linked_ffmpegs_decoders_take_every_kind_of_hardware_device() {
    let mut missing = Vec::new();
    for (name, wanted) in HARDWARE {
        let kinds = hardware_of(name);
        missing.extend(wanted.iter().filter(|want| !kinds.iter().any(|kind| kind == *want)).map(|want| format!("{} on {want}", text(name))));
    }
    assert_eq!(missing, Vec::<String>::new(), "hardware decoding missing from the linked FFmpeg");
}

#[test]
fn the_linked_ffmpegs_encoders_have_the_options_our_patches_add() {
    let missing: Vec<_> = PATCHED.iter().filter(|(name, option)| !has_option(name, option)).map(|(name, option)| format!("{} of {}", text(option), text(name))).collect();
    assert_eq!(missing, Vec::<String>::new(), "options missing from the linked FFmpeg's encoders");
}
