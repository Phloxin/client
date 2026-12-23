// Command-line parsing for `pylon-client`.
//
// Keeps user/test options separate from internal supervisor flags.

use std::{net::SocketAddr, path::PathBuf, time::Duration};

pub const USAGE: &str = "\
pylon-client [options]

Options:
  --data-dir <path>      Override the data directory (also isolates the instance lock)
  --fixture <name>       Load a built-in fixture or JSON fixture file into the UI (no core)
  --stats-file <path>    Write JSON frame count, render timings, and call state stats
  --for <secs>           Quit cleanly after <secs> seconds (integer or float)
  --test-hooks           Enable JSON-line control commands, test capture sources, and test audio
  --control-fd <fd>      Read --test-hooks JSON-line commands from OS file descriptor <fd> (Unix)
  --control-pipe <path>  Read --test-hooks JSON-line commands from FIFO or file <path>
  --os-audio             Use the OS audio backend with --test-hooks (private PipeWire rigs only)
  --join <channel>       Auto-join <channel> (id or name) once online (uses PYLON_PASSWORD)
  --server <host>        Pre-fill or override the server host
  --user <username>      Pre-fill or override the user name
  --voice-via <url>      Override the voice WebSocket URL (for tests)
  --media-via <addr>     Override the media relay UDP address (for tests)
  --no-supervisor        Run directly without the crash supervisor
  -h, --help             Show this help message
";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessRole {
    Supervisor,
    Worker,
    Direct,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Cli {
    pub role: ProcessRole,
    pub data_dir: Option<PathBuf>,
    pub fixture: Option<String>,
    pub stats_file: Option<PathBuf>,
    pub stay: Option<Duration>,
    pub test_hooks: bool,
    pub control_fd: Option<i32>,
    pub control_pipe: Option<PathBuf>,
    pub os_audio: bool,
    pub join_channel: Option<String>,
    pub server: Option<String>,
    pub user: Option<String>,
    pub voice_via: Option<String>,
    pub media_via: Option<SocketAddr>,

    // Internal supervisor -> worker arguments.
    pub no_video: bool,
    pub after_crashes: Option<String>,
    pub already_running: bool,
    pub heartbeat_file: Option<PathBuf>,
    pub state_file: Option<PathBuf>,
    pub banner: Option<String>,
}

impl Default for Cli {
    fn default() -> Self {
        Self {
            role: ProcessRole::Supervisor,
            data_dir: None,
            fixture: None,
            stats_file: None,
            stay: None,
            test_hooks: false,
            control_fd: None,
            control_pipe: None,
            os_audio: false,
            join_channel: None,
            server: None,
            user: None,
            voice_via: None,
            media_via: None,
            no_video: false,
            after_crashes: None,
            already_running: false,
            heartbeat_file: None,
            state_file: None,
            banner: None,
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum ParseOutcome {
    Help,
    Run(Box<Cli>),
}

pub fn parse(args: impl IntoIterator<Item = String>) -> Result<ParseOutcome, String> {
    let mut cli = Cli::default();
    let mut explicit_role = None;
    let mut iter = args.into_iter();

    while let Some(arg) = iter.next() {
        let mut need = |flag: &str| -> Result<String, String> {
            iter.next()
                .ok_or_else(|| format!("{flag} requires a value"))
        };
        match arg.as_str() {
            "-h" | "--help" => return Ok(ParseOutcome::Help),
            "--worker" => explicit_role = Some(ProcessRole::Worker),
            "--no-supervisor" => explicit_role = Some(ProcessRole::Direct),
            "--supervisor" => explicit_role = Some(ProcessRole::Supervisor),
            "--data-dir" => cli.data_dir = Some(PathBuf::from(need("--data-dir")?)),
            "--fixture" => cli.fixture = Some(need("--fixture")?),
            "--stats-file" => cli.stats_file = Some(PathBuf::from(need("--stats-file")?)),
            "--for" => {
                let raw = need("--for")?;
                let secs: f64 = raw
                    .parse()
                    .map_err(|_| format!("invalid --for duration: {raw}"))?;
                if !secs.is_finite() || secs < 0.0 {
                    return Err(format!("invalid --for duration: {raw}"));
                }
                cli.stay = Some(Duration::from_secs_f64(secs));
            }
            "--test-hooks" => cli.test_hooks = true,
            "--control-fd" => {
                let raw = need("--control-fd")?;
                let fd: i32 = raw
                    .parse()
                    .map_err(|_| format!("invalid --control-fd value: {raw}"))?;
                if fd < 0 {
                    return Err(format!("invalid --control-fd value: {raw}"));
                }
                cli.control_fd = Some(fd);
            }
            "--control-pipe" => cli.control_pipe = Some(PathBuf::from(need("--control-pipe")?)),
            "--os-audio" => cli.os_audio = true,
            "--join" => cli.join_channel = Some(need("--join")?),
            "--server" => cli.server = Some(need("--server")?),
            "--user" => cli.user = Some(need("--user")?),
            "--voice-via" => cli.voice_via = Some(need("--voice-via")?),
            "--media-via" => {
                let raw = need("--media-via")?;
                let addr: SocketAddr = raw
                    .parse()
                    .map_err(|_| format!("invalid --media-via address: {raw}"))?;
                cli.media_via = Some(addr);
            }
            "--no-video" => cli.no_video = true,
            "--after-crashes" => cli.after_crashes = Some(need("--after-crashes")?),
            "--already-running" => cli.already_running = true,
            "--heartbeat-file" => {
                cli.heartbeat_file = Some(PathBuf::from(need("--heartbeat-file")?))
            }
            "--state-file" => cli.state_file = Some(PathBuf::from(need("--state-file")?)),
            "--banner" => cli.banner = Some(need("--banner")?),
            other => return Err(format!("unknown argument: {other}")),
        }
    }

    cli.role = match explicit_role {
        Some(role) => role,
        None if cli.fixture.is_some() || cli.already_running => ProcessRole::Direct,
        None => ProcessRole::Supervisor,
    };

    Ok(ParseOutcome::Run(Box::new(cli)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run_parse(line: &str) -> Result<ParseOutcome, String> {
        parse(line.split_whitespace().map(String::from))
    }

    #[test]
    fn parses_live_test_and_supervisor_flags() {
        let Ok(ParseOutcome::Run(cli)) = run_parse(
            "--worker --data-dir /tmp/d --stats-file /tmp/s.json --for 2.5 --test-hooks \
             --join general --server host:8443 --user chris --voice-via ws://127.0.0.1:3100 \
             --media-via 127.0.0.1:40000 --no-video --banner crashed",
        ) else {
            panic!("expected Run");
        };
        assert_eq!(cli.role, ProcessRole::Worker);
        assert_eq!(cli.data_dir, Some(PathBuf::from("/tmp/d")));
        assert_eq!(cli.stats_file, Some(PathBuf::from("/tmp/s.json")));
        assert_eq!(cli.stay, Some(Duration::from_millis(2500)));
        assert!(cli.test_hooks);
        assert_eq!(cli.join_channel.as_deref(), Some("general"));
        assert_eq!(cli.server.as_deref(), Some("host:8443"));
        assert_eq!(cli.user.as_deref(), Some("chris"));
        assert_eq!(cli.voice_via.as_deref(), Some("ws://127.0.0.1:3100"));
        assert_eq!(
            cli.media_via,
            Some("127.0.0.1:40000".parse::<SocketAddr>().unwrap())
        );
        assert!(cli.no_video);
        assert_eq!(cli.banner.as_deref(), Some("crashed"));
    }

    #[test]
    fn fixture_and_already_running_bypass_supervisor_by_default() {
        let Ok(ParseOutcome::Run(fx)) = run_parse("--fixture in-call") else {
            panic!("expected Run");
        };
        assert_eq!(fx.role, ProcessRole::Direct);
        assert_eq!(fx.fixture.as_deref(), Some("in-call"));

        let Ok(ParseOutcome::Run(ar)) = run_parse("--already-running") else {
            panic!("expected Run");
        };
        assert_eq!(ar.role, ProcessRole::Direct);
        assert!(ar.already_running);
    }

    #[test]
    fn default_role_is_supervisor_and_help_returns_help() {
        let Ok(ParseOutcome::Run(def)) = parse(Vec::<String>::new()) else {
            panic!("expected Run");
        };
        assert_eq!(def.role, ProcessRole::Supervisor);
        assert_eq!(run_parse("--help"), Ok(ParseOutcome::Help));
    }

    #[test]
    fn parses_test_hooks_control_channel_and_os_audio_flags() {
        let Ok(ParseOutcome::Run(cli)) = run_parse(
            "--test-hooks --control-fd 3 --control-pipe /tmp/ctl.fifo --os-audio --no-supervisor",
        ) else {
            panic!("expected Run");
        };
        assert!(cli.test_hooks);
        assert_eq!(cli.control_fd, Some(3));
        assert_eq!(cli.control_pipe, Some(PathBuf::from("/tmp/ctl.fifo")));
        assert!(cli.os_audio);
        assert_eq!(cli.role, ProcessRole::Direct);

        assert!(run_parse("--control-fd -1").is_err());
        assert!(run_parse("--control-fd nope").is_err());
    }
}
