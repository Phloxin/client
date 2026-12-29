// A second start of the program on the same data folder hands over to the one that runs and ends.
// The process with the window listens. It answers each connection with its pid in a line, and takes
// one line of JSON for it: what the second start was asked for.

use std::{fmt, io, path::Path, sync::Arc, time::Duration};

use serde::{Deserialize, Serialize};

use super::invite::Invite;

#[cfg(target_os = "linux")]
#[path = "handoff_linux.rs"]
mod platform;
#[cfg(windows)]
#[path = "handoff_windows.rs"]
mod platform;

/// How long the whole exchange may take, on either side.
const TIMEOUT: Duration = Duration::from_millis(500);
/// The longest line either side takes.
const LINE_MAX: usize = 8192;
const TOKEN_MAX: usize = 1024;

/// What a second start was asked for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SecondStart {
    /// The first argument that is a `pylon:` link, unread: the process that gets it judges it.
    pub deep_link: Option<String>,
    /// Lets the window of the other process take the focus on Wayland.
    pub activation_token: Option<String>,
}

impl SecondStart {
    /// `args` are the program's arguments. Reads the activation token from the environment, so it
    /// goes before GPUI's application is made, which removes it.
    pub fn new(args: impl IntoIterator<Item = String>) -> Self {
        Self::with_token(args, std::env::var("XDG_ACTIVATION_TOKEN").ok())
    }

    fn with_token(args: impl IntoIterator<Item = String>, token: Option<String>) -> Self {
        Self {
            deep_link: args.into_iter().find(|arg| {
                arg.get(..6)
                    .is_some_and(|start| start.eq_ignore_ascii_case("pylon:"))
            }),
            activation_token: token.filter(|token| !token.is_empty()),
        }
    }
}

/// A second start asks for the window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FocusRequest {
    /// From its link. A link that is no valid invite is left out, and the window still comes
    /// forward.
    pub invite: Option<Invite>,
    pub activation_token: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Hello {
    pid: u32,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
enum Line {
    Focus {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        deep_link: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        activation_token: Option<String>,
    },
}

/// Why nothing was handed over. The caller then says that the program runs already.
#[derive(Debug)]
pub enum HandOffError {
    /// Nobody listens, or not in time.
    Io(io::Error),
    /// Something else answered.
    NotPylon,
}

impl fmt::Display for HandOffError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "the running program was not reached: {err}"),
            Self::NotPylon => f.write_str("the running program gave no such answer"),
        }
    }
}

impl std::error::Error for HandOffError {}

impl From<io::Error> for HandOffError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

/// Hands over to the process that listens on `data_dir` and gives its pid. Blocks for half a second
/// at most.
pub fn hand_off(data_dir: &Path, start: &SecondStart) -> Result<u32, HandOffError> {
    platform::hand_off(data_dir, start)
}

/// Takes the second starts on one data folder, until it is dropped.
pub struct InstanceListener {
    _platform: platform::Listener,
}

impl InstanceListener {
    /// For the process with the window, which runs under the supervisor that holds the
    /// `InstanceLock`. An error (`ErrorKind::AddrInUse` when another process listens on this folder)
    /// leaves the program as it is, only that a second start cannot reach it. `tell` is called on
    /// another thread and must not block.
    pub fn start(
        data_dir: &Path,
        tell: Arc<dyn Fn(FocusRequest) + Send + Sync>,
    ) -> io::Result<Self> {
        Ok(Self {
            _platform: platform::Listener::start(data_dir, tell)?,
        })
    }
}

fn hello_line() -> Vec<u8> {
    line(&Hello {
        pid: std::process::id(),
    })
}

fn read_hello(line: &[u8]) -> Option<u32> {
    Some(serde_json::from_slice::<Hello>(line).ok()?.pid)
}

fn focus_line(start: &SecondStart) -> Vec<u8> {
    line(&Line::Focus {
        deep_link: start.deep_link.clone(),
        activation_token: start.activation_token.clone(),
    })
}

/// None for a line that is no request.
fn read_focus(line: &[u8]) -> Option<FocusRequest> {
    let Line::Focus {
        deep_link,
        activation_token,
    } = serde_json::from_slice(line).ok()?;
    Some(FocusRequest {
        invite: deep_link.and_then(|link| Invite::from_link(&link)),
        activation_token: activation_token.filter(|token| {
            (1..=TOKEN_MAX).contains(&token.len()) && token.bytes().all(|b| b.is_ascii_graphic())
        }),
    })
}

fn line(message: &impl Serialize) -> Vec<u8> {
    let mut line = serde_json::to_vec(message).expect("strings and numbers are always JSON");
    line.push(b'\n');
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_pylon_link_among_the_arguments_is_taken() {
        let start = |args: &[&str], token: Option<&str>| {
            SecondStart::with_token(
                args.iter().map(|arg| (*arg).to_owned()),
                token.map(Into::into),
            )
        };
        assert_eq!(
            start(
                &["--data-dir", "/x", "Pylon://join?code=A", "pylon://other"],
                Some("token")
            ),
            SecondStart {
                deep_link: Some("Pylon://join?code=A".into()),
                activation_token: Some("token".into()),
            }
        );
        assert_eq!(start(&["pylon", "ééé"], Some("")), SecondStart::default());
    }

    #[test]
    fn a_request_is_one_line_and_comes_back_parsed() {
        let line = focus_line(&SecondStart {
            deep_link: Some("pylon://join?host=h&code=abc".into()),
            activation_token: Some("token".into()),
        });
        assert_eq!(line.iter().filter(|byte| **byte == b'\n').count(), 1);
        assert_eq!(
            read_focus(&line),
            Some(FocusRequest {
                invite: Some(Invite {
                    host: Some("h".into()),
                    code: "ABC".into()
                }),
                activation_token: Some("token".into()),
            })
        );
        assert_eq!(
            focus_line(&SecondStart::default()),
            b"{\"cmd\":\"focus\"}\n"
        );
    }

    #[test]
    fn a_line_that_is_no_request_is_dropped() {
        for line in [
            "",
            "focus",
            "{}",
            "{\"cmd\":\"quit\"}",
            "{\"cmd\":\"focus\"",
            "{\"cmd\":\"focus\",\"deep_link\":7}",
            "[\"quit\"]",
        ] {
            assert_eq!(read_focus(line.as_bytes()), None, "{line}");
        }
    }

    #[test]
    fn a_hostile_link_or_token_is_left_out_of_the_request() {
        for (link, token) in [
            ("pylon://join?code=ABC&host=evil/%0a", "with space"),
            ("file:///etc/passwd", "new\\nline"),
            ("pylon://quit?code=ABC", ""),
        ] {
            let line = format!(
                "{{\"cmd\":\"focus\",\"deep_link\":\"{link}\",\"activation_token\":\"{token}\"}}"
            );
            assert_eq!(
                read_focus(line.as_bytes()),
                Some(FocusRequest {
                    invite: None,
                    activation_token: None
                }),
                "{line}"
            );
        }
    }
}
