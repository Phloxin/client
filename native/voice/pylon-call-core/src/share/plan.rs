// What a share is made with, from its settings and the channel's codecs: no I/O.
//
// The codec order, the bitrates and the sizes are the Electron client's for its native share
// (soup/nativeCodec.js, nativeShareBitrate.js, screenVideoProfile.js, captureOptions.js), with its
// test tables.

use audio_capture_core::CaptureMode;
use pylon_call_api::{Optimize, PreferredCodec, ShareSound, ShareTarget};
use pylon_media::{Degrade, VideoCodec};
use pylon_voice_signal::{ChannelCodecs, VideoCodec as ChannelCodec};

/// The codecs of a share nobody asked another codec for, best first. AV1 is had by asking for it.
const ORDER: [VideoCodec; 2] = [VideoCodec::H264High, VideoCodec::H264];

/// The limit of a share's bitrate when the settings hold none.
const DEFAULT_LIMIT_KBPS: u32 = 10_000;
/// No share starts higher than this. With the engine aiming at 0.9 times its estimate, 1080p60
/// starts at 5 Mbps.
const MAX_START_BPS: u64 = 5_000_000;

/// The node's name for a codec.
pub fn channel_codec(codec: VideoCodec) -> ChannelCodec {
    match codec {
        VideoCodec::H264 => ChannelCodec::H264,
        VideoCodec::H264High => ChannelCodec::H264High,
        VideoCodec::Av1 => ChannelCodec::Av1,
    }
}

/// Whether the channel takes video in `codec`. Everything while its codecs are not known.
pub fn allowed(codecs: Option<&ChannelCodecs>, codec: VideoCodec) -> bool {
    codecs.is_none_or(|codecs| codecs.allowed.contains(&channel_codec(codec)))
}

/// The codecs a share tries, best first: what the person asked for, then the rest, each only
/// where the channel takes it and the encoder makes it. Empty when none is left.
pub fn codec_order(
    preferred: PreferredCodec,
    codecs: Option<&ChannelCodecs>,
    encoder: &[VideoCodec],
) -> Vec<VideoCodec> {
    let first = (preferred == PreferredCodec::Av1).then_some(VideoCodec::Av1);
    first
        .into_iter()
        .chain(ORDER)
        .filter(|codec| allowed(codecs, *codec) && encoder.contains(codec))
        .collect()
}

/// The largest picture of a share whose person chose `height` lines: 16 to 9, as the picker's
/// sizes are.
pub fn max_size(height: u32) -> (u32, u32) {
    let height = height.clamp(2, 4320);
    ((height * 16).div_ceil(9).next_multiple_of(2), height)
}

/// The size a capture of `width` by `height` is encoded at under a maximum: scaled down to fit,
/// never up, even sides.
pub fn fitted_size((width, height): (u32, u32), (max_width, max_height): (u32, u32)) -> (u32, u32) {
    let even = |side: u32| (side & !1).max(2);
    if width <= max_width && height <= max_height {
        return (even(width), even(height));
    }
    let scale =
        (f64::from(max_width) / f64::from(width)).min(f64::from(max_height) / f64::from(height));
    let scaled = |side: u32| even((f64::from(side) * scale).round() as u32);
    (scaled(width), scaled(height))
}

/// The most a share of this size, rate and codec is worth: it grows with pixels and frames, so
/// 60 frames a second have as many bits each as 30, and H264 gets more than AV1 for the same
/// motion. A ceiling for the congestion control, not a target.
pub fn ceiling_bps(
    (width, height): (u32, u32),
    fps: u32,
    codec: VideoCodec,
    optimize: Optimize,
) -> u64 {
    const STEP: f64 = 250_000.0;
    let pixels = (f64::from(width) * f64::from(height)).max(1.0);
    let fps = if fps == 0 { 30.0 } else { f64::from(fps) };
    let base = (8_000_000.0 * pixels / (1920.0 * 1080.0)).clamp(5_000_000.0, 12_000_000.0);
    let motion = match optimize {
        Optimize::Motion => 1.05,
        Optimize::Detail => 1.0,
    };
    let efficiency = match codec {
        VideoCodec::H264 | VideoCodec::H264High => 1.2,
        VideoCodec::Av1 => 1.0,
    };
    let uncapped = base * (fps / 30.0).max(1.0) * motion * efficiency;
    // The node caps a sending transport at 25 Mbps: this leaves 5 for sound and resends.
    ((uncapped / STEP).round() * STEP).min(20_000_000.0) as u64
}

/// Where a share with this ceiling starts at most: half of it, between 2.5 and 8 Mbps.
fn start_for_ceiling(ceiling: u64) -> u64 {
    let half_kbps = (ceiling as f64 / 2_000.0).round() as u64;
    half_kbps.clamp(2_500, 8_000) * 1_000
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bitrates {
    pub max: u64,
    pub start: u64,
}

/// A share's maximum is the lower of its ceiling and the person's limit; it starts at the lowest
/// of where its ceiling starts, 5 Mbps and the maximum.
pub fn bitrates(ceiling: u64, limit_kbps: u32) -> Bitrates {
    let limit = match limit_kbps {
        0 => DEFAULT_LIMIT_KBPS,
        limit => limit,
    };
    let max = ceiling.min(u64::from(limit) * 1_000);
    Bitrates {
        max,
        start: start_for_ceiling(ceiling).min(MAX_START_BPS).min(max),
    }
}

/// What gives way first on a tight link.
pub fn degrade(optimize: Optimize) -> Degrade {
    match optimize {
        Optimize::Motion => Degrade::Size,
        Optimize::Detail => Degrade::Rate,
    }
}

/// The system a share is made on, as far as what can be asked for goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Linux,
    Windows,
}

impl Platform {
    pub const HERE: Platform = if cfg!(windows) {
        Platform::Windows
    } else {
        Platform::Linux
    };
}

/// What is captured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureTarget {
    /// The desktop's own dialog asks the person.
    Desktop,
    /// The screen that holds this point.
    Screen { x: i32, y: i32 },
    /// A window by its handle, and its id as the lists have it.
    Window { handle: u64, id: String },
    /// The test pattern.
    Pattern {
        width: u32,
        height: u32,
        fps: u32,
        stress: bool,
    },
}

/// What a request's target means on `platform`. Test targets only with `tests`.
pub fn capture_target(
    target: &ShareTarget,
    platform: Platform,
    tests: bool,
) -> Result<CaptureTarget, String> {
    let id = match (target, platform) {
        (ShareTarget::AskTheDesktop, Platform::Linux) => return Ok(CaptureTarget::Desktop),
        (ShareTarget::AskTheDesktop, Platform::Windows) => {
            return Err("this system has no dialog to choose with".into());
        }
        (ShareTarget::Source(id), _) => id,
    };
    if let Some(pattern) = id.strip_prefix("test:pattern:") {
        return if tests {
            parse_pattern(pattern).ok_or_else(|| format!("{id} is not a test pattern"))
        } else {
            Err("test sources are not allowed here".into())
        };
    }
    if platform == Platform::Linux {
        return Err("only the desktop's own dialog can choose what is shared here".into());
    }
    parse_source(id).ok_or_else(|| format!("{id} is neither a screen nor a window"))
}

/// `<width>x<height>@<fps>`, with `:stress` or without.
fn parse_pattern(text: &str) -> Option<CaptureTarget> {
    let (shape, stress) = match text.strip_suffix(":stress") {
        Some(shape) => (shape, true),
        None => (text, false),
    };
    let (size, fps) = shape.split_once('@')?;
    let (width, height) = size.split_once('x')?;
    let number = |text: &str| text.parse::<u32>().ok().filter(|number| *number > 0);
    Some(CaptureTarget::Pattern {
        width: number(width)?,
        height: number(height)?,
        fps: number(fps)?,
        stress,
    })
}

/// `screen:<x>,<y>` or `window:<handle>:0`.
fn parse_source(id: &str) -> Option<CaptureTarget> {
    if let Some(point) = id.strip_prefix("screen:") {
        let (x, y) = point.split_once(',')?;
        return Some(CaptureTarget::Screen {
            x: x.parse().ok()?,
            y: y.parse().ok()?,
        });
    }
    let (handle, _) = id.strip_prefix("window:")?.split_once(':')?;
    Some(CaptureTarget::Window {
        handle: handle.parse().ok()?,
        id: id.to_owned(),
    })
}

/// The sound a share carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SoundMode {
    /// The test pattern's own tone.
    Tone,
    Captured(CaptureMode),
}

/// The sound of a share of `target`: `None` for none, an error with the reason when what was asked
/// for cannot be had. `own_pid` is this process, whose sound (the call) is what the system's sound
/// without us leaves out: a capture told no process would leave out our parent's instead.
pub fn sound_mode(
    sound: &ShareSound,
    target: &CaptureTarget,
    platform: Platform,
    own_pid: u32,
) -> Result<Option<SoundMode>, String> {
    if *sound == ShareSound::Off {
        return Ok(None);
    }
    if matches!(target, CaptureTarget::Pattern { .. }) {
        return Ok(Some(SoundMode::Tone));
    }
    let mode = match (sound, target) {
        (ShareSound::Off, _) => return Ok(None),
        (ShareSound::System, _) => CaptureMode::System,
        (ShareSound::SystemWithoutPylon, _) => CaptureMode::ExcludeTree(Some(own_pid)),
        (ShareSound::Apps(apps), _) if apps.is_empty() => {
            return Err("no program was chosen for the share's sound".into());
        }
        (ShareSound::Apps(apps), _) => CaptureMode::App(apps.clone()),
        (ShareSound::SharedApp, CaptureTarget::Window { id, .. })
            if platform == Platform::Windows =>
        {
            CaptureMode::App(vec![id.clone()])
        }
        (ShareSound::SharedApp, _) => {
            return Err("the sound of the shared program can only be had for a window".into());
        }
    };
    Ok(Some(SoundMode::Captured(mode)))
}

#[cfg(test)]
mod tests {
    use super::*;

    use pylon_media::VideoCodec::{Av1, H264, H264High};

    const MBPS: u64 = 1_000_000;
    const HD: (u32, u32) = (1920, 1080);

    fn channel(codecs: &[ChannelCodec]) -> ChannelCodecs {
        ChannelCodecs {
            allowed: codecs.to_vec(),
            preferred: codecs.first().copied().unwrap_or(ChannelCodec::Vp8),
        }
    }

    /// The rows of the Electron client's table of the native path that do not name its environment
    /// variable, or a sidecar that has not said yet what it encodes.
    #[test]
    fn the_codec_order_is_the_electron_clients() {
        use ChannelCodec as C;
        let every = channel(&[C::Av1, C::Vp9, C::H264High, C::H264, C::Vp8]);
        let no_high = channel(&[C::Av1, C::Vp9, C::H264, C::Vp8]);
        let no_av1 = channel(&[C::Vp9, C::H264High, C::H264, C::Vp8]);
        let no_h264 = channel(&[C::Av1, C::Vp9, C::Vp8]);
        let high_av1: &[VideoCodec] = &[H264, H264High, Av1];
        let high: &[VideoCodec] = &[H264, H264High];
        let old: &[VideoCodec] = &[H264];
        let old_av1: &[VideoCodec] = &[H264, Av1];
        type Row<'a> = (
            PreferredCodec,
            &'a [VideoCodec],
            &'a ChannelCodecs,
            &'a [VideoCodec],
        );
        let rows: &[Row<'_>] = &[
            // No preference: High, then Baseline; never AV1.
            (
                PreferredCodec::Automatic,
                high_av1,
                &every,
                &[H264High, H264],
            ),
            (PreferredCodec::Automatic, high, &every, &[H264High, H264]),
            (PreferredCodec::Automatic, old, &every, &[H264]),
            (PreferredCodec::Automatic, old_av1, &every, &[H264]),
            (PreferredCodec::Automatic, high_av1, &no_high, &[H264]),
            (PreferredCodec::Automatic, high_av1, &no_h264, &[]),
            // H264: the same.
            (PreferredCodec::H264, high_av1, &every, &[H264High, H264]),
            (PreferredCodec::H264, old, &every, &[H264]),
            (PreferredCodec::H264, high, &no_high, &[H264]),
            (PreferredCodec::H264, high_av1, &no_h264, &[]),
            // AV1 first where there is an encoder for it, else H264.
            (
                PreferredCodec::Av1,
                high_av1,
                &every,
                &[Av1, H264High, H264],
            ),
            (PreferredCodec::Av1, old_av1, &every, &[Av1, H264]),
            (PreferredCodec::Av1, high, &every, &[H264High, H264]),
            (PreferredCodec::Av1, old, &every, &[H264]),
            (PreferredCodec::Av1, high_av1, &no_av1, &[H264High, H264]),
            (PreferredCodec::Av1, high_av1, &no_high, &[Av1, H264]),
            (PreferredCodec::Av1, high_av1, &no_h264, &[Av1]),
            (PreferredCodec::Av1, high, &no_h264, &[]),
        ];
        for (index, (preferred, encoder, codecs, want)) in rows.iter().enumerate() {
            assert_eq!(
                codec_order(*preferred, Some(codecs), encoder),
                *want,
                "row {index}"
            );
        }
    }

    #[test]
    fn every_codec_is_allowed_while_the_channels_are_not_known() {
        assert_eq!(
            codec_order(PreferredCodec::Av1, None, &[H264, H264High, Av1]),
            [Av1, H264High, H264]
        );
        assert_eq!(codec_order(PreferredCodec::Av1, None, &[]), []);
    }

    #[test]
    fn the_ceilings_and_starts_are_the_electron_clients() {
        use Optimize::{Detail, Motion};
        // Size, frames, codec, what for; the ceiling and where it starts at most.
        let rows = [
            (HD, 60, Av1, Motion, 16_750_000, 8 * MBPS),
            (HD, 60, H264, Motion, 20 * MBPS, 8 * MBPS),
            (HD, 60, H264High, Motion, 20 * MBPS, 8 * MBPS),
            (HD, 30, Av1, Detail, 8 * MBPS, 4 * MBPS),
            (HD, 60, Av1, Detail, 16 * MBPS, 8 * MBPS),
            (HD, 30, H264, Detail, 9_500_000, 4_750_000),
            ((1280, 720), 30, Av1, Detail, 5 * MBPS, 2_500_000),
        ];
        for (size, fps, codec, optimize, ceiling, start) in rows {
            let got = ceiling_bps(size, fps, codec, optimize);
            assert_eq!(got, ceiling, "{size:?} {fps} {codec:?} {optimize:?}");
            assert_eq!(start_for_ceiling(got), start, "{size:?} {fps} {codec:?}");
        }
        assert_eq!(start_for_ceiling(0), 2_500_000, "the floor, never 0");
        assert_eq!(
            ceiling_bps(HD, 0, Av1, Detail),
            8 * MBPS,
            "no rate is 30 frames"
        );
    }

    #[test]
    fn the_bitrates_are_the_electron_clients() {
        let ceiling = ceiling_bps(HD, 60, H264, Optimize::Motion);
        let of = |limit| bitrates(ceiling, limit);
        // The default limit, said or not.
        for limit in [0, 10_000] {
            assert_eq!(
                of(limit),
                Bitrates {
                    max: 10 * MBPS,
                    start: 5 * MBPS
                }
            );
        }
        // A limit under the start cap starts at the limit; the highest keeps the whole ceiling.
        assert_eq!(
            of(4_000),
            Bitrates {
                max: 4 * MBPS,
                start: 4 * MBPS
            }
        );
        assert_eq!(
            of(20_000),
            Bitrates {
                max: 20 * MBPS,
                start: 5 * MBPS
            }
        );
        // A small share keeps its ceiling under the limit, and its lower start.
        let small = ceiling_bps((1280, 720), 30, Av1, Optimize::Detail);
        assert_eq!(
            bitrates(small, 10_000),
            Bitrates {
                max: 5 * MBPS,
                start: 2_500_000
            }
        );
    }

    #[test]
    fn no_share_starts_over_its_maximum_or_where_its_ceiling_starts() {
        for (size, fps, codec, optimize) in [
            (HD, 60, H264, Optimize::Motion),
            (HD, 60, Av1, Optimize::Motion),
            (HD, 30, H264, Optimize::Detail),
            ((1280, 720), 30, Av1, Optimize::Detail),
            ((2560, 1440), 60, Av1, Optimize::Detail),
        ] {
            let ceiling = ceiling_bps(size, fps, codec, optimize);
            for limit in [4_000, 6_000, 8_000, 10_000, 15_000, 20_000] {
                let Bitrates { max, start } = bitrates(ceiling, limit);
                assert!(start <= start_for_ceiling(ceiling));
                assert!(start <= max && max <= ceiling);
                assert!(max <= u64::from(limit) * 1_000);
            }
        }
    }

    #[test]
    fn the_pickers_heights_have_their_widths_and_a_capture_is_fitted_into_them() {
        assert_eq!(max_size(720), (1280, 720));
        assert_eq!(max_size(1080), (1920, 1080));
        assert_eq!(max_size(1440), (2560, 1440));
        assert_eq!(fitted_size((2560, 1440), HD), HD);
        assert_eq!(fitted_size((3440, 1440), HD), (1920, 804));
        assert_eq!(fitted_size((801, 601), HD), (800, 600), "never up, even");
        assert_eq!(fitted_size((1, 1), HD), (2, 2));
    }

    #[test]
    fn a_target_is_read_as_its_system_has_it() {
        use Platform::{Linux, Windows};
        let source = |id: &str| ShareTarget::Source(id.into());
        let desktop = ShareTarget::AskTheDesktop;
        assert_eq!(
            capture_target(&desktop, Linux, false),
            Ok(CaptureTarget::Desktop)
        );
        assert!(capture_target(&desktop, Windows, false).is_err());
        assert_eq!(
            capture_target(&source("screen:-1920,540"), Windows, false),
            Ok(CaptureTarget::Screen { x: -1920, y: 540 })
        );
        assert_eq!(
            capture_target(&source("window:132456:0"), Windows, false),
            Ok(CaptureTarget::Window {
                handle: 132_456,
                id: "window:132456:0".into()
            })
        );
        assert!(capture_target(&source("window:132456:0"), Linux, false).is_err());
        for bad in ["", "screen:1", "window:x:0", "window:1", "camera:0"] {
            assert!(
                capture_target(&source(bad), Windows, false).is_err(),
                "{bad}"
            );
        }
        let pattern = source("test:pattern:1920x1080@60:stress");
        for platform in [Linux, Windows] {
            assert_eq!(
                capture_target(&pattern, platform, true),
                Ok(CaptureTarget::Pattern {
                    width: 1920,
                    height: 1080,
                    fps: 60,
                    stress: true
                })
            );
            assert!(capture_target(&pattern, platform, false).is_err());
            assert!(capture_target(&source("test:pattern:0x1@60"), platform, true).is_err());
        }
    }

    #[test]
    fn the_sound_leaves_out_this_process_and_a_programs_sound_needs_its_window() {
        use Platform::{Linux, Windows};
        let window = CaptureTarget::Window {
            handle: 7,
            id: "window:7:0".into(),
        };
        let screen = CaptureTarget::Screen { x: 0, y: 0 };
        let captured = |mode| Ok(Some(SoundMode::Captured(mode)));
        let of = |sound: &ShareSound, target, platform| sound_mode(sound, target, platform, 42);
        assert_eq!(of(&ShareSound::Off, &screen, Windows), Ok(None));
        assert_eq!(
            of(&ShareSound::SystemWithoutPylon, &screen, Windows),
            captured(CaptureMode::ExcludeTree(Some(42)))
        );
        assert_eq!(
            of(&ShareSound::System, &CaptureTarget::Desktop, Linux),
            captured(CaptureMode::System)
        );
        assert_eq!(
            of(&ShareSound::SharedApp, &window, Windows),
            captured(CaptureMode::App(vec!["window:7:0".into()]))
        );
        assert!(of(&ShareSound::SharedApp, &screen, Windows).is_err());
        assert!(of(&ShareSound::SharedApp, &CaptureTarget::Desktop, Linux).is_err());
        assert_eq!(
            of(
                &ShareSound::Apps(vec!["31".into(), "32".into()]),
                &screen,
                Linux
            ),
            captured(CaptureMode::App(vec!["31".into(), "32".into()]))
        );
        assert!(of(&ShareSound::Apps(Vec::new()), &screen, Linux).is_err());
        let pattern = CaptureTarget::Pattern {
            width: 64,
            height: 64,
            fps: 30,
            stress: false,
        };
        assert_eq!(
            of(&ShareSound::SharedApp, &pattern, Linux),
            Ok(Some(SoundMode::Tone))
        );
        assert_eq!(of(&ShareSound::Off, &pattern, Linux), Ok(None));
    }
}
