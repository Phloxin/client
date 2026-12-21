use std::{
    backtrace::Backtrace,
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

/// Returns the platform data directory for `logs/crash-last.log` and `active-call.json`.
pub fn resolve_data_dir(override_dir: Option<&Path>) -> PathBuf {
    if let Some(dir) = override_dir {
        return dir.to_path_buf();
    }
    #[cfg(target_os = "windows")]
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        return PathBuf::from(local).join("PylonNative");
    }
    #[cfg(target_os = "linux")]
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
        return PathBuf::from(xdg).join("pylon-native");
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("pylon-native");
    }
    std::env::temp_dir().join("pylon-native")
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
pub fn sanitize_crash_text(raw: &str, password_env: Option<&str>) -> String {
    let mut out = raw.to_string();
    if let Some(pw) = password_env
        && !pw.is_empty()
    {
        out = out.replace(pw, "[REDACTED]");
    }
    let mut sanitized_lines = Vec::new();
    for line in out.lines() {
        let mut s = line.to_string();
        for needle in [
            "PYLON_PASSWORD=",
            "password=",
            "token=",
            "secret=",
            "Bearer ",
        ] {
            if let Some(pos) = s.find(needle) {
                let prefix_end = pos + needle.len();
                let rest = &s[prefix_end..];
                let token_len = rest
                    .find(|c: char| {
                        c.is_whitespace() || c == ',' || c == '"' || c == '\'' || c == ';'
                    })
                    .unwrap_or(rest.len());
                s.replace_range(prefix_end..prefix_end + token_len, "[REDACTED]");
            }
        }
        sanitized_lines.push(s);
    }
    sanitized_lines.join("\n")
}

/// Installs the global panic hook that records a sanitized crash summary to
/// `<data_dir>/logs/crash-last.log` without catching GPUI main-thread panics (Ruling 85).
pub fn install_panic_hook(data_dir: PathBuf) {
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
        let log_dir = data_dir.join("logs");
        if fs::create_dir_all(&log_dir).is_ok() {
            let _ = fs::write(log_dir.join("crash-last.log"), &clean);
        }
        default_hook(info);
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
    fn unbiased_clock_is_monotonic() {
        let a = unbiased_now_ms();
        std::thread::sleep(std::time::Duration::from_millis(5));
        let b = unbiased_now_ms();
        assert!(b >= a);
    }
}
