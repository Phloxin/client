// Command-line parsing for `pylon-client`.
//
// Keeps user/test options separate from internal supervisor flags.

use std::{fmt, net::SocketAddr, path::PathBuf, time::Duration};

use pylon_client_host::instance::Invite;

use crate::fixture::{PRESETS, is_fixture};

/// Prints the options and the fixtures.
pub struct Usage;

pub const USAGE: Usage = Usage;

impl fmt::Display for Usage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(OPTIONS)?;
        writeln!(f, "\nFixtures (--fixture help prints this too):")?;
        for preset in PRESETS {
            writeln!(f, "  {:<24} {}", preset.name, preset.shows)?;
        }
        Ok(())
    }
}

const OPTIONS: &str = "\
pylon-client [options] [pylon://join?host=<host>&code=<code>]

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
  --api-via <url>        Override the server's HTTP address (with --test-hooks)
  --events-via <url>     Override the event WebSocket URL (with --test-hooks)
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
    /// Test-only Electron `userData` directory override for one-time migration.
    pub import_electron_from: Option<PathBuf>,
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
    pub api_via: Option<String>,
    pub events_via: Option<String>,
    /// From an invite link among the arguments. A link that is none is passed over.
    pub invite: Option<Invite>,
    /// Unrecognized arguments collected so the caller can warn once logging is ready.
    pub ignored_args: Vec<String>,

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
            import_electron_from: None,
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
            api_via: None,
            events_via: None,
            invite: None,
            ignored_args: Vec::new(),
            no_video: false,
            after_crashes: None,
            already_running: false,
            heartbeat_file: None,
            state_file: None,
            banner: None,
        }
    }
}

impl Cli {
    /// Whether this invocation is eligible to run or resume one-time Electron-to-native migration.
    ///
    /// Skipped for fixtures, `--test-hooks`, `--already-running`, `--no-supervisor` (direct mode),
    /// and isolated `--data-dir` runs unless `--import-electron-from` is explicitly provided.
    pub fn migration_eligible(&self) -> bool {
        if self.fixture.is_some()
            || self.test_hooks
            || self.already_running
            || self.role == ProcessRole::Direct
        {
            return false;
        }
        self.data_dir.is_none() || self.import_electron_from.is_some()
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
            "--import-electron-from" => {
                cli.import_electron_from = Some(PathBuf::from(need("--import-electron-from")?))
            }
            "--fixture" => {
                let name = need("--fixture")?;
                if name == "help" {
                    return Ok(ParseOutcome::Help);
                }
                if !is_fixture(&name) {
                    return Err(format!("unknown fixture: {name}"));
                }
                cli.fixture = Some(name);
            }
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
            "--api-via" => cli.api_via = Some(need("--api-via")?),
            "--events-via" => cli.events_via = Some(need("--events-via")?),
            "--no-video" => cli.no_video = true,
            "--after-crashes" => cli.after_crashes = Some(need("--after-crashes")?),
            "--already-running" => cli.already_running = true,
            "--heartbeat-file" => {
                cli.heartbeat_file = Some(PathBuf::from(need("--heartbeat-file")?))
            }
            "--state-file" => cli.state_file = Some(PathBuf::from(need("--state-file")?)),
            "--banner" => cli.banner = Some(need("--banner")?),
            // Installer relaunch and AppImage sandbox flags are accepted and never forwarded to
            // the web helper.
            "--updated" | "--no-sandbox" => {}
            link if link
                .get(..6)
                .is_some_and(|start| start.eq_ignore_ascii_case("pylon:")) =>
            {
                cli.invite = cli.invite.or_else(|| Invite::from_link(link));
            }
            other => cli.ignored_args.push(other.to_owned()),
        }
    }
    // A password would go there.
    if !cli.test_hooks && (cli.api_via.is_some() || cli.events_via.is_some()) {
        return Err("--api-via and --events-via need --test-hooks".into());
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

    #[test]
    fn a_fixture_nobody_knows_is_refused_and_the_help_names_every_one() {
        assert!(run_parse("--fixture no-such-state").is_err());
        assert_eq!(run_parse("--fixture help"), Ok(ParseOutcome::Help));
        let help = USAGE.to_string();
        for preset in PRESETS {
            assert!(run_parse(&format!("--fixture {}", preset.name)).is_ok());
            assert!(
                help.contains(&format!("  {} ", preset.name)),
                "{}",
                preset.name
            );
            assert!(help.contains(preset.shows), "{}", preset.name);
        }
    }

    #[test]
    fn an_invite_link_is_read_and_one_that_is_none_is_passed_over() {
        let invite = |line: &str| match run_parse(line) {
            Ok(ParseOutcome::Run(cli)) => cli.invite,
            other => panic!("expected Run, got {other:?}"),
        };
        let found = invite("Pylon://join?host=chat.example:8443&code=ABCD-EFGH --data-dir /tmp/d");
        assert_eq!(
            found,
            Some(Invite {
                host: Some("chat.example:8443".into()),
                code: "ABCDEFGH".into(),
            })
        );
        assert_eq!(invite("pylon://elsewhere?code=ABCD"), None);
    }

    #[test]
    fn a_password_goes_to_another_address_only_under_test_hooks() {
        for flag in [
            "--api-via http://127.0.0.1:1",
            "--events-via ws://127.0.0.1:1",
        ] {
            assert!(run_parse(flag).is_err());
            assert!(run_parse(&format!("{flag} --test-hooks")).is_ok());
        }
    }

    #[test]
    fn installer_and_sandbox_flags_are_accepted_silently() {
        let Ok(ParseOutcome::Run(cli)) =
            run_parse("--updated --no-sandbox --data-dir /tmp/d pylon://join?host=h&code=ABCD")
        else {
            panic!("expected Run");
        };
        assert!(cli.ignored_args.is_empty());
        assert_eq!(cli.data_dir, Some(PathBuf::from("/tmp/d")));
        assert!(cli.invite.is_some());
        assert_eq!(cli.role, ProcessRole::Supervisor);
    }

    #[test]
    fn unknown_flags_and_positional_args_are_recorded_and_ignored() {
        let Ok(ParseOutcome::Run(cli)) =
            run_parse("--force-run stray-arg --some-flag=1 --updated --no-sandbox --user alice")
        else {
            panic!("expected Run");
        };
        assert_eq!(
            cli.ignored_args,
            vec!["--force-run", "stray-arg", "--some-flag=1"]
        );
        assert_eq!(cli.user.as_deref(), Some("alice"));
    }

    #[test]
    fn migration_eligibility_respects_data_dir_override_and_isolation_flags() {
        let parsed = |line: &str| match run_parse(line) {
            Ok(ParseOutcome::Run(cli)) => *cli,
            other => panic!("expected Run for `{line}`, got {other:?}"),
        };

        assert!(parsed("").migration_eligible());
        assert!(parsed("--worker").migration_eligible());
        assert!(
            parsed("--data-dir /tmp/native --import-electron-from /tmp/elec").migration_eligible()
        );
        assert!(
            parsed("--worker --data-dir /tmp/native --import-electron-from /tmp/elec")
                .migration_eligible()
        );

        assert!(!parsed("--data-dir /tmp/native").migration_eligible());
        assert!(!parsed("--worker --data-dir /tmp/native").migration_eligible());
        assert!(!parsed("--no-supervisor").migration_eligible());
        assert!(
            !parsed("--no-supervisor --data-dir /tmp/native --import-electron-from /tmp/elec")
                .migration_eligible()
        );
        assert!(!parsed("--fixture in-call").migration_eligible());
        assert!(!parsed("--test-hooks").migration_eligible());
        assert!(
            !parsed("--test-hooks --data-dir /tmp/native --import-electron-from /tmp/elec")
                .migration_eligible()
        );
        assert!(!parsed("--already-running").migration_eligible());
    }
}
