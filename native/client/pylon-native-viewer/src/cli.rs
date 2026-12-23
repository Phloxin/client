use std::{path::PathBuf, time::Duration};

use pylon_video_layer::PresentTier;

pub const USAGE: &str = "\
usage:
  pylon-native-viewer join --user <name> --channel <id or name> [options]
  pylon-native-viewer test-source [options]

Supervisor flags (default: --supervisor for `join`, --no-supervisor for `test-source`):
  --supervisor            run lightweight supervisor parent around the viewer worker
  --no-supervisor         run directly in a single process (for debuggers / scorecards)
  --data-dir <path>       directory for logs/crash-last.log and active-call.json

Join options:
  --host <host:port>      backend host (default pylon.cnaplab.com:8443)
  --user <name>           account username (password read from PYLON_PASSWORD)
  --channel <id or name>  voice channel id or name
  --for <seconds>         leave and exit after N seconds
  --mic [<device>]        enable microphone (default device if omitted)
  --speaker [<device>]    enable speaker playback (default device if omitted)
  --watch <webcam|stream> watch specific video kind (defaults to both unless --no-video)
  --no-video              audio-only safe mode (used automatically after repeated video crash)
  --muted                 start muted
  --deafened              start deafened
  --voice-via <addr>      diagnostic voice socket relay address
  --media-via <ip:port>   diagnostic UDP media relay address

Test-source options:
  --tiles <1..=4>         number of synthetic video tiles (default 1)
  --fps <f64>             frames per second (default 60)
  --width <u32>           frame width (default 1280)
  --height <u32>          frame height (default 720)
  --text-pattern          draw high-contrast code/text legibility pattern
  --clip <ivf>            not implemented, ends with an error: nothing here reads IVF files or feeds
                          the decode stage, the test source makes finished pictures
  --for <seconds>         exit after N seconds

Shared viewer & test-hook options:
  --decode-adapter <arg>  Linux render node or Windows adapter index/vendor (intel|nvidia|amd)
  --acrylic               start with Windows 11 native Acrylic backdrop enabled
  --stats-file <path>     write JSON stats summary to <path>
  --window-size <WxH>     initial logical window size (default 1280x720)
  --test-fail-device-at <secs>       inject Windows DEVICE_REMOVED at <secs>
  --test-hold-lock-at <secs>:<ms>    inject M20 D3D11 lock hold at <secs> for <ms>
  --test-fail-dmabuf-at <secs>       inject Linux DMA-BUF refusal at <secs>
  --test-panic-at <secs>             trigger an uncaught main-thread panic at <secs>
  --test-remove-tile-at <secs>       end the last tile's stream at <secs>
  --test-force-tier <1|2|3>          force Windows Tier 1 (NV12), Tier 2 (VP), or Tier 3 (HLSL)
  --block-ui-at <secs>:<ms>          sleep on GPUI main thread at <secs> for <ms>
  --resize-wobble <start>:<stop>     programmatically resize window between start and stop secs
";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessRole {
    Supervisor,
    Worker,
    Direct,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TestHooks {
    pub fail_device_at: Option<Duration>,
    pub hold_lock_at: Option<(Duration, u64)>,
    pub fail_dmabuf_at: Option<Duration>,
    pub panic_at: Option<Duration>,
    pub remove_tile_at: Option<Duration>,
    pub force_tier: Option<PresentTier>,
    pub block_ui_at: Option<(Duration, u64)>,
    pub resize_wobble: Option<(f64, f64)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CommonOpts {
    pub role: ProcessRole,
    pub data_dir: Option<PathBuf>,
    pub heartbeat_file: Option<PathBuf>,
    pub state_file: Option<PathBuf>,
    pub banner: Option<String>,
    pub decode_adapter: Option<String>,
    pub acrylic: bool,
    pub no_video: bool,
    pub stats_file: Option<PathBuf>,
    pub window_size: (f32, f32),
    pub stay: Option<Duration>,
    pub hooks: TestHooks,
}

impl Default for CommonOpts {
    fn default() -> Self {
        Self {
            role: ProcessRole::Direct,
            data_dir: None,
            heartbeat_file: None,
            state_file: None,
            banner: None,
            decode_adapter: None,
            acrylic: false,
            no_video: false,
            stats_file: None,
            window_size: (1280.0, 720.0),
            stay: None,
            hooks: TestHooks::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct JoinOpts {
    pub host: String,
    pub user: String,
    pub channel: String,
    pub mic: Option<String>,
    pub speaker: Option<String>,
    pub watch_kinds: Vec<String>,
    pub no_video: bool,
    pub muted: bool,
    pub deafened: bool,
    pub voice_via: Option<String>,
    pub media_via: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TestSourceOpts {
    pub tiles: usize,
    pub fps: f64,
    pub width: u32,
    pub height: u32,
    pub text_pattern: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Mode {
    Join(JoinOpts),
    TestSource(TestSourceOpts),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Cli {
    pub mode: Mode,
    pub common: CommonOpts,
}

#[derive(Debug)]
pub enum ParseOutcome {
    Run(Box<Cli>),
    Help,
}

fn parse_secs(text: &str, flag: &str) -> Result<Duration, String> {
    let v: f64 = text
        .parse()
        .ok()
        .filter(|v: &f64| v.is_finite() && *v > 0.0)
        .ok_or_else(|| format!("{flag} takes positive seconds, got {text:?}"))?;
    Ok(Duration::from_secs_f64(v))
}

fn parse_secs_ms(text: &str, flag: &str) -> Result<(Duration, u64), String> {
    let (s, ms) = text
        .split_once(':')
        .ok_or_else(|| format!("{flag} takes <secs>:<ms>, got {text:?}"))?;
    let at = parse_secs(s, flag)?;
    let dur: u64 = ms
        .parse()
        .map_err(|_| format!("{flag} takes integer ms after ':', got {ms:?}"))?;
    Ok((at, dur))
}

fn parse_wxh(text: &str) -> Result<(f32, f32), String> {
    let (w, h) = text
        .split_once('x')
        .or_else(|| text.split_once('X'))
        .ok_or_else(|| format!("--window-size takes <W>x<H>, got {text:?}"))?;
    let w: f32 = w
        .parse()
        .ok()
        .filter(|v: &f32| v.is_finite() && *v >= 320.0)
        .ok_or_else(|| format!("invalid window width {w:?}"))?;
    let h: f32 = h
        .parse()
        .ok()
        .filter(|v: &f32| v.is_finite() && *v >= 240.0)
        .ok_or_else(|| format!("invalid window height {h:?}"))?;
    Ok((w, h))
}

pub fn parse(args: impl IntoIterator<Item = String>) -> Result<ParseOutcome, String> {
    let raw: Vec<String> = args.into_iter().collect();
    if raw.is_empty() {
        return Err("missing subcommand (`join` or `test-source`)".into());
    }
    if raw
        .iter()
        .any(|a| a == "-h" || a == "--help" || a == "help")
    {
        return Ok(ParseOutcome::Help);
    }

    let mut iter = raw.into_iter().peekable();
    let mut role_override: Option<ProcessRole> = None;
    let mut data_dir_pre: Option<PathBuf> = None;

    // Allow supervisor flags before the subcommand as well as after.
    while let Some(peek) = iter.peek() {
        match peek.as_str() {
            "--supervisor" => {
                role_override = Some(ProcessRole::Supervisor);
                iter.next();
            }
            "--worker" => {
                role_override = Some(ProcessRole::Worker);
                iter.next();
            }
            "--no-supervisor" => {
                role_override = Some(ProcessRole::Direct);
                iter.next();
            }
            "--data-dir" => {
                iter.next();
                let val = iter
                    .next()
                    .filter(|v| !v.is_empty())
                    .ok_or_else(|| "--data-dir needs a value".to_string())?;
                data_dir_pre = Some(PathBuf::from(val));
            }
            _ => break,
        }
    }

    let sub = iter
        .next()
        .ok_or_else(|| "missing subcommand (`join` or `test-source`)".to_string())?;
    let is_join = match sub.as_str() {
        "join" => true,
        "test-source" => false,
        other => return Err(format!("unknown subcommand {other:?}")),
    };

    let mut common = CommonOpts {
        role: role_override.unwrap_or(if is_join {
            ProcessRole::Supervisor
        } else {
            ProcessRole::Direct
        }),
        data_dir: data_dir_pre,
        ..CommonOpts::default()
    };

    // Join fields
    let mut host = pylon_call_core::args::DEFAULT_HOST.to_string();
    let mut user: Option<String> = None;
    let mut channel: Option<String> = None;
    let mut mic: Option<String> = None;
    let mut speaker: Option<String> = None;
    let mut watch_kinds: Vec<String> = Vec::new();
    let mut no_video = false;
    let mut muted = false;
    let mut deafened = false;
    let mut voice_via: Option<String> = None;
    let mut media_via: Option<String> = None;

    // Test-source fields
    let mut tiles: usize = 1;
    let mut fps: f64 = 60.0;
    let mut width: u32 = 1280;
    let mut height: u32 = 720;
    let mut text_pattern = false;

    while let Some(flag) = iter.next() {
        let mut next_val = || {
            iter.next()
                .filter(|v| !v.is_empty())
                .ok_or_else(|| format!("{flag} needs a value"))
        };
        match flag.as_str() {
            "--supervisor" => common.role = ProcessRole::Supervisor,
            "--worker" => common.role = ProcessRole::Worker,
            "--no-supervisor" => common.role = ProcessRole::Direct,
            "--data-dir" => common.data_dir = Some(PathBuf::from(next_val()?)),
            "--heartbeat-file" => common.heartbeat_file = Some(PathBuf::from(next_val()?)),
            "--state-file" => common.state_file = Some(PathBuf::from(next_val()?)),
            "--banner" => common.banner = Some(next_val()?),
            "--decode-adapter" => common.decode_adapter = Some(next_val()?),
            "--acrylic" => common.acrylic = true,
            "--stats-file" => common.stats_file = Some(PathBuf::from(next_val()?)),
            "--window-size" => common.window_size = parse_wxh(&next_val()?)?,
            "--for" => common.stay = Some(parse_secs(&next_val()?, "--for")?),
            "--test-fail-device-at" => {
                common.hooks.fail_device_at =
                    Some(parse_secs(&next_val()?, "--test-fail-device-at")?);
            }
            "--test-hold-lock-at" => {
                common.hooks.hold_lock_at =
                    Some(parse_secs_ms(&next_val()?, "--test-hold-lock-at")?);
            }
            "--test-fail-dmabuf-at" => {
                common.hooks.fail_dmabuf_at =
                    Some(parse_secs(&next_val()?, "--test-fail-dmabuf-at")?);
            }
            "--test-panic-at" => {
                common.hooks.panic_at = Some(parse_secs(&next_val()?, "--test-panic-at")?);
            }
            "--test-remove-tile-at" => {
                common.hooks.remove_tile_at =
                    Some(parse_secs(&next_val()?, "--test-remove-tile-at")?);
            }
            "--test-force-tier" => {
                let tier = match next_val()?.as_str() {
                    "1" => PresentTier::WindowsTier1Nv12,
                    "2" => PresentTier::WindowsTier2BgraVp,
                    "3" => PresentTier::WindowsTier3BgraHlsl,
                    other => return Err(format!("--test-force-tier is 1, 2 or 3, got {other:?}")),
                };
                common.hooks.force_tier = Some(tier);
            }
            "--block-ui-at" => {
                common.hooks.block_ui_at = Some(parse_secs_ms(&next_val()?, "--block-ui-at")?);
            }
            "--resize-wobble" => {
                let v = next_val()?;
                let (a, b) = v
                    .split_once(':')
                    .ok_or_else(|| format!("--resize-wobble takes <start>:<stop>, got {v:?}"))?;
                let start: f64 = a.parse().map_err(|_| format!("invalid start {a:?}"))?;
                let stop: f64 = b.parse().map_err(|_| format!("invalid stop {b:?}"))?;
                common.hooks.resize_wobble = Some((start, stop));
            }
            "--password" => {
                return Err(format!(
                    "password must be passed via {}, never a CLI flag",
                    pylon_call_core::args::PASSWORD_VAR
                ));
            }
            // Join-only flags
            "--host" if is_join => host = next_val()?,
            "--user" if is_join => user = Some(next_val()?),
            "--channel" if is_join => channel = Some(next_val()?),
            "--mic" if is_join => {
                mic = Some(
                    iter.next_if(|v| !v.starts_with("--"))
                        .unwrap_or_else(|| "default".into()),
                );
            }
            "--speaker" if is_join => {
                speaker = Some(
                    iter.next_if(|v| !v.starts_with("--"))
                        .unwrap_or_else(|| "default".into()),
                );
            }
            "--watch" if is_join => {
                let k = next_val()?;
                if k != "webcam" && k != "stream" {
                    return Err(format!("--watch takes webcam or stream, got {k:?}"));
                }
                if !watch_kinds.contains(&k) {
                    watch_kinds.push(k);
                }
            }
            "--no-video" => {
                no_video = true;
                common.no_video = true;
            }
            "--muted" if is_join => muted = true,
            "--deafened" if is_join => deafened = true,
            "--voice-via" if is_join => voice_via = Some(next_val()?),
            "--media-via" if is_join => media_via = Some(next_val()?),
            // Test-source-only flags
            "--tiles" if !is_join => {
                let n: usize = next_val()?
                    .parse()
                    .map_err(|_| "--tiles takes 1..=4".to_string())?;
                if !(1..=4).contains(&n) {
                    return Err("--tiles must be between 1 and 4".into());
                }
                tiles = n;
            }
            "--fps" if !is_join => {
                fps = next_val()?
                    .parse()
                    .ok()
                    .filter(|v: &f64| v.is_finite() && *v > 0.0 && *v <= 240.0)
                    .ok_or_else(|| "--fps must be in (0, 240]".to_string())?;
            }
            "--width" if !is_join => {
                width = next_val()?
                    .parse()
                    .ok()
                    .filter(|&v: &u32| (64..=4096).contains(&v) && v.is_multiple_of(2))
                    .ok_or_else(|| "--width must be even in [64, 4096]".to_string())?;
            }
            "--height" if !is_join => {
                height = next_val()?
                    .parse()
                    .ok()
                    .filter(|&v: &u32| (64..=4096).contains(&v) && v.is_multiple_of(2))
                    .ok_or_else(|| "--height must be even in [64, 4096]".to_string())?;
            }
            "--text-pattern" if !is_join => text_pattern = true,
            "--clip" if !is_join => {
                return Err(
                    "--clip is not implemented: nothing here reads IVF files or feeds the decode \
                     stage"
                        .into(),
                );
            }
            other => return Err(format!("unknown or invalid flag {other:?}")),
        }
    }

    let mode = if is_join {
        if !no_video && watch_kinds.is_empty() {
            watch_kinds = vec!["webcam".into(), "stream".into()];
        }
        if no_video {
            watch_kinds.clear();
        }
        Mode::Join(JoinOpts {
            host,
            user: user.ok_or("--user is required for `join`")?,
            channel: channel.ok_or("--channel is required for `join`")?,
            mic,
            speaker,
            watch_kinds,
            no_video,
            muted,
            deafened,
            voice_via,
            media_via,
        })
    } else {
        Mode::TestSource(TestSourceOpts {
            tiles,
            fps,
            width,
            height,
            text_pattern,
        })
    };

    Ok(ParseOutcome::Run(Box::new(Cli { mode, common })))
}

/// Converts `JoinOpts` into a validated `pylon_call_core::args::Join` using the shared parser.
pub fn to_call_core_join(
    opts: &JoinOpts,
    common: &CommonOpts,
) -> Result<pylon_call_core::args::Join, String> {
    let mut args = vec![
        "join".to_string(),
        "--host".into(),
        opts.host.clone(),
        "--user".into(),
        opts.user.clone(),
        "--channel".into(),
        opts.channel.clone(),
    ];
    if let Some(stay) = common.stay {
        args.push("--for".into());
        args.push(format!("{:.3}", stay.as_secs_f64()));
    }
    if let Some(mic) = &opts.mic {
        args.push("--mic".into());
        args.push(mic.clone());
    }
    if let Some(speaker) = &opts.speaker {
        args.push("--speaker".into());
        args.push(speaker.clone());
    }
    if !opts.no_video {
        for kind in &opts.watch_kinds {
            args.push("--watch".into());
            args.push(kind.clone());
        }
        if let Some(adapter) = &common.decode_adapter {
            args.push("--decode-adapter".into());
            args.push(adapter.clone());
        }
    }
    if let Some(via) = &opts.voice_via {
        args.push("--voice-via".into());
        args.push(via.clone());
    }
    if let Some(via) = &opts.media_via {
        args.push("--media-via".into());
        args.push(via.clone());
    }
    match pylon_call_core::args::parse(args)? {
        pylon_call_core::args::Command::Join(j) => Ok(j),
        _ => Err("failed to construct call join parameters".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn join_defaults_to_supervisor_and_watches_webcam_and_stream() {
        let Ok(ParseOutcome::Run(cli)) = parse(s("join --user alice --channel general")) else {
            panic!("expected Run");
        };
        assert_eq!(cli.common.role, ProcessRole::Supervisor);
        let Mode::Join(j) = cli.mode else {
            panic!("expected Join");
        };
        assert_eq!(j.watch_kinds, vec!["webcam", "stream"]);
        assert!(!j.no_video);
        let core = to_call_core_join(&j, &cli.common).unwrap();
        assert_eq!(core.user, "alice");
        assert_eq!(core.channel, "general");
        assert_eq!(core.watch.kinds.len(), 2);
    }

    #[test]
    fn test_source_defaults_to_direct_and_parses_hooks() {
        let Ok(ParseOutcome::Run(cli)) = parse(s(
            "test-source --tiles 4 --fps 60 --width 1920 --height 1080 --text-pattern --test-force-tier 2 --block-ui-at 5:2000",
        )) else {
            panic!("expected Run");
        };
        assert_eq!(cli.common.role, ProcessRole::Direct);
        assert_eq!(
            cli.common.hooks.force_tier,
            Some(PresentTier::WindowsTier2BgraVp)
        );
        assert_eq!(
            cli.common.hooks.block_ui_at,
            Some((Duration::from_secs(5), 2000))
        );
        let Mode::TestSource(ts) = cli.mode else {
            panic!("expected TestSource");
        };
        assert_eq!(
            (ts.tiles, ts.width, ts.height, ts.text_pattern),
            (4, 1920, 1080, true)
        );
    }

    #[test]
    fn password_flag_is_refused() {
        let err = parse(s("join --user alice --channel c --password secret")).unwrap_err();
        assert!(err.contains("PYLON_PASSWORD"));
        assert!(!err.contains("secret"));
    }

    #[test]
    fn a_clip_is_refused_with_what_is_missing_and_the_help_says_so_too() {
        let err = parse(s("test-source --clip some.ivf")).unwrap_err();
        let help = USAGE.split("--clip").nth(1).unwrap();
        for text in [err.as_str(), help] {
            assert!(text.contains("not implemented"), "{text}");
            assert!(text.contains("decode stage"), "{text}");
        }
    }

    #[test]
    fn supervisor_prefix_flags_and_no_video_work_on_test_source() {
        let Ok(ParseOutcome::Run(cli)) = parse(s(
            "--supervisor --data-dir /tmp/pylon-test test-source --no-video --tiles 1",
        )) else {
            panic!("expected Run");
        };
        assert_eq!(cli.common.role, ProcessRole::Supervisor);
        assert_eq!(
            cli.common.data_dir.as_deref(),
            Some(std::path::Path::new("/tmp/pylon-test"))
        );
        assert!(matches!(cli.mode, Mode::TestSource(_)));
        assert!(cli.common.no_video);
    }
}
