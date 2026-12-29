use std::{
    backtrace::Backtrace,
    fs,
    ops::Range,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use crate::program::Program;

/// Returns the platform data directory for the crash log and the state file of `program`.
pub fn resolve_data_dir(program: Program, override_dir: Option<&Path>) -> PathBuf {
    if let Some(dir) = override_dir {
        return dir.to_path_buf();
    }
    #[cfg(target_os = "windows")]
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        return PathBuf::from(local).join(program.data_dir.local_app_data);
    }
    #[cfg(target_os = "linux")]
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
        return PathBuf::from(xdg).join(program.data_dir.name);
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home)
            .join(".local")
            .join("share")
            .join(program.data_dir.name);
    }
    std::env::temp_dir().join(program.data_dir.name)
}

/// Suspend-aware monotonic clock in milliseconds: does NOT advance while the OS is suspended.
/// - Linux: `CLOCK_MONOTONIC` (does not advance during system suspend).
/// - Windows: `QueryUnbiasedInterruptTime` (explicitly excludes sleep/hibernate).
pub fn unbiased_now_ms() -> u64 {
    #[cfg(target_os = "linux")]
    {
        let mut ts = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: writes to local timespec.
        if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &raw mut ts) } == 0 {
            return (ts.tv_sec as u64)
                .saturating_mul(1_000)
                .saturating_add((ts.tv_nsec as u64) / 1_000_000);
        }
        0
    }
    #[cfg(target_os = "windows")]
    {
        let mut ticks = 0u64;
        // SAFETY: QueryUnbiasedInterruptTime writes 100 ns ticks into our local u64.
        if unsafe {
            windows::Win32::System::WindowsProgramming::QueryUnbiasedInterruptTime(&raw mut ticks)
        }
        .as_bool()
        {
            return ticks / 10_000;
        }
        0
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        wall_now_ms()
    }
}

pub fn wall_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Strips passwords, bearer tokens, and secret key-value patterns before persisting crash logs.
pub(crate) fn sanitize_crash_text(raw: &str, password_env: Option<&str>) -> String {
    let mut out = raw.to_string();
    if let Some(pw) = password_env
        && !pw.is_empty()
    {
        out = out.replace(pw, "[REDACTED]");
    }
    out.lines().map(redact_line).collect::<Vec<_>>().join("\n")
}

/// The words a secret's name ends in. They, and `BEARER`, are found in any letter case.
const SECRET_NAMES: [&str; 3] = ["password", "token", "secret"];

/// Text that a secret directly follows, as in an `Authorization` header.
const BEARER: &str = "bearer ";

/// The most backslashes before an opening quote that are read as levels of escaping. A value
/// behind more is redacted to the end of its line, which keeps the number of searches for a
/// closing quote that can cross the same text fixed.
const MAX_ESCAPES: usize = 15;

/// Where a secret value lies on its line.
enum Value {
    /// Between quotes.
    Quoted(Range<usize>),
    /// From here to the next separator.
    Bare(usize),
}

/// Replaces every secret value on one line. All values are found on the line as it came in, so
/// that replacing one cannot remove the marker of another (`token=Bearer abc`), and the time
/// grows with the line's length.
fn redact_line(line: &str) -> String {
    // The values found, in the order they start in.
    let mut found: Vec<Range<usize>> = Vec::new();
    // Where the last unquoted value ends. One that starts inside it ends there too, so it is
    // not searched again.
    let mut bare_end = 0;
    for pos in 0..line.len() {
        let rest = &line.as_bytes()[pos..];
        let value = if starts_with_ignoring_case(rest, BEARER) {
            Some(assigned_value(line, pos + BEARER.len()))
        } else {
            SECRET_NAMES
                .iter()
                .find(|name| starts_with_ignoring_case(rest, name))
                .and_then(|name| value_of_name(line, pos + name.len()))
        };
        match value {
            Some(Value::Quoted(range)) => found.push(range),
            Some(Value::Bare(start)) => {
                if start > bare_end {
                    bare_end = line[start..]
                        .find(|c: char| c.is_whitespace() || matches!(c, ',' | '"' | '\'' | ';'))
                        .map_or(line.len(), |len| start + len);
                }
                found.push(start..bare_end);
            }
            None => {}
        }
    }

    let mut out = String::with_capacity(line.len());
    let mut done = 0;
    for value in found {
        // A value that overlaps the one just replaced goes with it.
        if value.start < done {
            done = done.max(value.end);
            continue;
        }
        out.push_str(&line[done..value.start]);
        out.push_str("[REDACTED]");
        done = value.end;
    }
    out.push_str(&line[done..]);
    out
}

fn starts_with_ignoring_case(text: &[u8], word: &str) -> bool {
    text.get(..word.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(word.as_bytes()))
}

/// The value given to a secret's name that ends at `after`, if any: `name=value`, or a quoted
/// string after a `:` (a JSON field, or a field in Rust's Debug output). Unquoted text after a
/// `:` is left, being ordinary text as in `password: wrong`.
fn value_of_name(line: &str, after: usize) -> Option<Value> {
    let rest = &line[after..];
    if rest.starts_with('=') {
        return Some(assigned_value(line, after + 1));
    }
    // Where the name is a JSON key, its closing quote comes first, escaped or not.
    let rest = rest
        .trim_start_matches('\\')
        .strip_prefix('"')
        .unwrap_or(rest);
    let value = rest.trim_start().strip_prefix(':')?.trim_start();
    quoted_value(line, value, b"\"")
}

/// The value that starts at `start`, after `=` or `BEARER`.
fn assigned_value(line: &str, start: usize) -> Value {
    quoted_value(line, &line[start..], b"\"'").unwrap_or(Value::Bare(start))
}

/// The value at the start of `text`, a tail of `line`, if it opens with one of `quotes`, with
/// or without `Some(` around it.
fn quoted_value(line: &str, text: &str, quotes: &[u8]) -> Option<Value> {
    let text = text.strip_prefix("Some(").unwrap_or(text);
    let escapes = text.bytes().take_while(|&b| b == b'\\').count();
    let quote = *text.as_bytes().get(escapes)?;
    if !quotes.contains(&quote) {
        return None;
    }
    let content = &text[escapes + 1..];
    let start = line.len() - content.len();
    let len = if escapes > MAX_ESCAPES {
        content.len()
    } else {
        quoted_len(content, quote, escapes)
    };
    Some(Value::Quoted(start..start + len))
}

/// The length of a quoted value's content: up to the quote that closes it, or all of it where
/// the line was cut off. `escapes` backslashes stand before the opening quote: none in JSON and
/// in Debug output, one where such text was Debug-printed once more. The closing quote has as
/// many, and `2 * (escapes + 1)` more for every backslash the value ends in.
fn quoted_len(content: &str, quote: u8, escapes: usize) -> usize {
    let mut backslashes = 0;
    for (i, byte) in content.bytes().enumerate() {
        if byte == b'\\' {
            backslashes += 1;
            continue;
        }
        if byte == quote && backslashes % (2 * (escapes + 1)) == escapes {
            return i - escapes;
        }
        backslashes = 0;
    }
    content.len()
}

/// Installs the panic hook that records a sanitized crash summary in the crash log of `program`
/// under `data_dir`. Call it on the main thread, the one that runs the
/// interface: when the thread that installed the hook panics, the process ends with status 101
/// as soon as the log is written. Unwinding through the toolkit's event loop instead frees the
/// Vulkan swapchain after the Wayland connection and ends in a segmentation fault, so the
/// supervisor would see a signal where it should see a panic's status. A panic of any other
/// thread unwinds as usual, to be caught where that thread catches it.
pub fn install_panic_hook(program: Program, data_dir: PathBuf) {
    let interface_thread = std::thread::current().id();
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread_name = std::thread::current()
            .name()
            .unwrap_or("unnamed")
            .to_string();
        let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "<non-string panic payload>".to_string()
        };
        let location = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "<unknown>".into());
        let bt = Backtrace::force_capture();
        let raw = format!(
            "timestamp_ms: {}\nthread: {}\nlocation: {}\npayload: {}\nbacktrace:\n{}\n",
            wall_now_ms(),
            thread_name,
            location,
            payload,
            bt
        );
        let pw = std::env::var(pylon_call_core::args::PASSWORD_VAR).ok();
        let clean = sanitize_crash_text(&raw, pw.as_deref());
        let log = data_dir.join(program.crash_log);
        if log
            .parent()
            .is_some_and(|dir| fs::create_dir_all(dir).is_ok())
        {
            let _ = fs::write(log, &clean);
        }
        default_hook(info);
        if std::thread::current().id() == interface_thread {
            std::process::exit(101);
        }
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_crash_text_redacts_password_and_tokens() {
        let raw =
            "panic at foo: PYLON_PASSWORD=hunter2 token=abc123.xyz Bearer tok999 secret=shh mypw";
        let clean = sanitize_crash_text(raw, Some("mypw"));
        assert!(!clean.contains("hunter2"), "{clean}");
        assert!(!clean.contains("abc123.xyz"), "{clean}");
        assert!(!clean.contains("tok999"), "{clean}");
        assert!(!clean.contains("shh"), "{clean}");
        assert!(!clean.contains("mypw"), "{clean}");
        assert!(clean.contains("[REDACTED]"), "{clean}");
    }

    #[test]
    fn sanitize_crash_text_redacts_every_secret_on_a_line_and_leaves_other_text() {
        let secrets = r#"token=first refresh_token=second Bearer aaa Bearer bbb {"token":"json"}"#;
        let panic_line = "thread 'pylon-supervisor' panicked at src/supervisor.rs:41:9: \
                          index out of bounds: the len is 3 but the index is 7";
        let clean = sanitize_crash_text(&format!("{secrets}\n{panic_line}"), None);
        for secret in ["first", "second", "aaa", "bbb", "json"] {
            assert!(!clean.contains(secret), "{secret} came through: {clean}");
        }
        let redacted = r#"token=[REDACTED] refresh_token=[REDACTED] Bearer [REDACTED] Bearer [REDACTED] {"token":"[REDACTED]"}"#;
        assert_eq!(clean, format!("{redacted}\n{panic_line}"));

        // One marker inside another's value, and a quote inside a JSON string.
        assert_eq!(
            sanitize_crash_text("token=Bearer ccc", None),
            "token=[REDACTED] [REDACTED]"
        );
        assert_eq!(
            sanitize_crash_text(r#"{"password":"d\"eee","user":"ann"}"#, None),
            r#"{"password":"[REDACTED]","user":"ann"}"#
        );
    }

    #[test]
    fn sanitize_crash_text_redacts_quoted_debug_and_escaped_json_secrets_in_any_letter_case() {
        let inputs = [
            r#"token="abc""#,
            "password='pw1'",
            r#"token: "dbg1""#,
            r#"refresh_token: Some("dbg2")"#,
            r#"{\"token\":\"esc1\"}"#,
            r#"{"accessToken":"camel1"}"#,
            "Authorization: bearer low1",
            "TOKEN=up1",
        ];
        let redacted = [
            r#"token="[REDACTED]""#,
            "password='[REDACTED]'",
            r#"token: "[REDACTED]""#,
            r#"refresh_token: Some("[REDACTED]")"#,
            r#"{\"token\":\"[REDACTED]\"}"#,
            r#"{"accessToken":"[REDACTED]"}"#,
            "Authorization: bearer [REDACTED]",
            "TOKEN=[REDACTED]",
        ];
        let clean: Vec<String> = inputs
            .iter()
            .map(|input| sanitize_crash_text(input, None))
            .collect();
        assert_eq!(clean, redacted);
    }

    #[test]
    fn sanitize_crash_text_finds_where_a_quoted_secret_ends() {
        // A quote and a backslash inside the value, in JSON as written and Debug-printed once.
        let json = r#"{"password":"a\"b\\","user":"ann"}"#;
        assert_eq!(
            sanitize_crash_text(json, None),
            r#"{"password":"[REDACTED]","user":"ann"}"#
        );
        assert_eq!(
            sanitize_crash_text(&format!("{json:?}"), None),
            r#""{\"password\":\"[REDACTED]\",\"user\":\"ann\"}""#
        );
        // A quoted value holds spaces and commas, and a line may be cut off inside one.
        assert_eq!(
            sanitize_crash_text(r#"password="a b, c" token: "d e"#, None),
            r#"password="[REDACTED]" token: "[REDACTED]"#
        );
    }

    #[test]
    fn sanitize_crash_text_leaves_text_that_only_mentions_a_secret() {
        for text in [
            "the token expired",
            "tokens: 3",
            "password: wrong",
            r#"assertion failed: token == "x""#,
            "at pylon_call_core::token::refresh::<Token>",
            "thread 'main' panicked at src/viewer.rs:41:9: index out of bounds",
        ] {
            assert_eq!(sanitize_crash_text(text, None), text);
        }
    }

    const PANIC_ON: &str = "PYLON_TEST_PANIC_ON";
    const PANIC_DIR: &str = "PYLON_TEST_PANIC_DIR";
    /// The status of a stand-in process that was still running after its panic.
    const CARRIED_ON: i32 = 3;

    /// Not a test of its own: the process the tests below start. It passes at once in an
    /// ordinary run. The thread that installs the hook stands for the main thread.
    #[test]
    fn stand_in_panicking_process() {
        let (Ok(on), Ok(dir)) = (std::env::var(PANIC_ON), std::env::var(PANIC_DIR)) else {
            return;
        };
        install_panic_hook(Program::VIEWER, dir.into());
        if on == "installer" {
            // Caught, so that a hook that returns leaves the process running.
            let _ = std::panic::catch_unwind(|| panic!("stand-in panic"));
        } else {
            let _ = std::thread::spawn(|| panic!("stand-in panic")).join();
        }
        std::process::exit(CARRIED_ON);
    }

    /// Starts a stand-in process that panics on `on`: its exit status and its crash log.
    fn panic_in_a_process(on: &str) -> (Option<i32>, String) {
        let dir = std::env::temp_dir().join(format!("pylon-panic-{on}-{}", std::process::id()));
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "crash::tests::stand_in_panicking_process"])
            .env(PANIC_ON, on)
            .env(PANIC_DIR, &dir)
            .output()
            .unwrap();
        let log = fs::read_to_string(dir.join("logs").join("crash-last.log")).unwrap_or_default();
        let _ = fs::remove_dir_all(&dir);
        (output.status.code(), log)
    }

    #[test]
    fn a_panic_of_the_thread_that_installed_the_hook_ends_the_process_with_101() {
        let (status, log) = panic_in_a_process("installer");
        assert_eq!(status, Some(101), "{log}");
        assert!(log.contains("payload: stand-in panic"), "{log}");
    }

    #[test]
    fn a_panic_of_another_thread_is_logged_and_the_process_carries_on() {
        let (status, log) = panic_in_a_process("another");
        assert_eq!(status, Some(CARRIED_ON), "{log}");
        assert!(log.contains("payload: stand-in panic"), "{log}");
    }

    #[test]
    fn unbiased_clock_advances_across_a_sleep() {
        let a = unbiased_now_ms();
        // Longer than Windows' 15.6 ms timer tick, which is how often its clock moves.
        std::thread::sleep(std::time::Duration::from_millis(50));
        let b = unbiased_now_ms();
        assert!(b > a, "{a} then {b}");
    }
}
