//! Windows install detection, `pylon://` protocol registration, and per-user
//! launch-on-startup registry management.
//!
//! Path normalization, install-location matching, command formatting, and
//! `StartupApproved` decoding are platform-neutral so they are compiled and
//! unit-tested on both Linux and Windows. Registry I/O runs only on Windows.

use std::io;
use std::path::Path;

/// Deterministic NSIS application GUID derived from `app.pylon.client`.
pub const NSIS_APP_GUID: &str = "b6837a8c-0951-5f12-9247-f0dd3bb1af66";

/// Registry subkey under `HKCU` (per-user) or `HKLM` (per-machine) holding
/// `InstallLocation` written by the NSIS installer.
pub const INSTALL_REGISTRY_KEY: &str = r"Software\b6837a8c-0951-5f12-9247-f0dd3bb1af66";

/// Registry subkey under `HKCU` where per-user login items are registered.
pub const RUN_REGISTRY_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// Registry subkey under `HKCU` where Windows Explorer and Task Manager store
/// per-item enable/disable state for `Run` entries.
pub const STARTUP_APPROVED_RUN_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";

/// Value name under `RUN_REGISTRY_KEY` and `STARTUP_APPROVED_RUN_KEY`.
/// Matches Electron's `app.setLoginItemSettings` default value name (the app's
/// `AppUserModelId`, `app.pylon.client`).
pub const STARTUP_VALUE_NAME: &str = crate::program::APP_ID;

/// Registry subkey under `HKCU` for the `pylon://` URL protocol handler.
pub const PROTOCOL_REGISTRY_KEY: &str = r"Software\Classes\pylon";

#[cfg(windows)]
const PROTOCOL_DEFAULT_ICON_KEY: &str = r"Software\Classes\pylon\DefaultIcon";
#[cfg(windows)]
const PROTOCOL_COMMAND_KEY: &str = r"Software\Classes\pylon\shell\open\command";

/// Whether the running Windows binary belongs to a per-user or per-machine
/// NSIS installation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowsInstallScope {
    PerUser,
    PerMachine,
}

/// Strip extended-length `\\?\` and `\\?\UNC\` prefixes while preserving the
/// remaining path's casing.
fn strip_extended_path_prefix(path: &str) -> String {
    if path
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(r"\\?\UNC\"))
    {
        format!(r"\\{}", &path[8..])
    } else if let Some(rest) = path.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else {
        path.to_owned()
    }
}

/// Normalize a Windows directory path for case-insensitive comparison against
/// the NSIS `InstallLocation` registry value.
///
/// Converts `/` to `\`, strips `\\?\` (converting `\\?\UNC\` to `\\`), trims
/// trailing backslashes, and lowercases Unicode characters.
pub fn normalize_windows_dir(path: &str) -> String {
    let slashes = path.replace('/', r"\");
    let stripped = strip_extended_path_prefix(&slashes);
    stripped.trim_end_matches('\\').to_lowercase()
}

/// Match an executable's parent directory against `HKCU` and `HKLM`
/// `InstallLocation` values.
///
/// Checks `HKCU` (`PerUser`) before `HKLM` (`PerMachine`). Empty paths never
/// match.
pub fn match_install_location(
    exe_dir: &str,
    hkcu_location: Option<&str>,
    hklm_location: Option<&str>,
) -> Option<WindowsInstallScope> {
    let normalized_exe = normalize_windows_dir(exe_dir);
    if normalized_exe.is_empty() {
        return None;
    }
    if let Some(hkcu) = hkcu_location {
        let normalized = normalize_windows_dir(hkcu);
        if !normalized.is_empty() && normalized == normalized_exe {
            return Some(WindowsInstallScope::PerUser);
        }
    }
    if let Some(hklm) = hklm_location {
        let normalized = normalize_windows_dir(hklm);
        if !normalized.is_empty() && normalized == normalized_exe {
            return Some(WindowsInstallScope::PerMachine);
        }
    }
    None
}

/// Format the `HKCU\Software\Classes\pylon\shell\open\command` `(Default)`
/// value for an executable path.
pub fn format_protocol_command(exe_path: &str) -> String {
    let cleaned = strip_extended_path_prefix(exe_path);
    format!("\"{cleaned}\" \"%1\"")
}

/// Format the `HKCU\Software\Classes\pylon\DefaultIcon` `(Default)` value for
/// an executable path.
pub fn format_protocol_default_icon(exe_path: &str) -> String {
    let cleaned = strip_extended_path_prefix(exe_path);
    format!("{cleaned},0")
}

/// Format the `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` command
/// value for an executable path.
pub fn format_startup_command(exe_path: &str) -> String {
    let cleaned = strip_extended_path_prefix(exe_path);
    format!("\"{cleaned}\"")
}

/// Interpret the `REG_BINARY` data stored under `StartupApproved\Run`.
///
/// Windows stores a 12-byte blob whose first byte encodes status flags: even
/// values (such as `0x02` or `0x06`) mean enabled, while values with bit 0 set
/// (such as `0x03`, `0x01`, or `0x07`) mean disabled. An empty or absent entry
/// is treated as enabled.
pub fn startup_approved_is_enabled(bytes: &[u8]) -> bool {
    bytes.first().is_none_or(|first| (first & 0x01) == 0)
}

/// Combine a `Run` command value and an optional `StartupApproved\Run` binary
/// blob into a single launch-on-startup state.
pub fn is_startup_entry_enabled(
    run_command: Option<&str>,
    startup_approved: Option<&[u8]>,
) -> bool {
    if run_command.is_none_or(|cmd| cmd.trim().is_empty()) {
        return false;
    }
    startup_approved.is_none_or(startup_approved_is_enabled)
}

#[cfg(any(windows, test))]
const fn win32_code_from_hresult(code: i32) -> Option<u32> {
    let raw = code as u32;
    if raw & 0xFFFF_0000 == 0x8007_0000 {
        Some(raw & 0x0000_FFFF)
    } else {
        None
    }
}

#[cfg(any(windows, test))]
const fn is_registry_not_found_hresult(code: i32) -> bool {
    const ERROR_FILE_NOT_FOUND: u32 = 2;
    const ERROR_PATH_NOT_FOUND: u32 = 3;
    matches!(
        win32_code_from_hresult(code),
        Some(ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND)
    )
}

/// Detect whether `exe_path` lies in a Windows NSIS installation directory by
/// comparing its parent directory against `HKCU` and `HKLM` `InstallLocation`.
///
/// Always returns `None` on non-Windows platforms.
pub fn detect_windows_install_for_exe(exe_path: &Path) -> Option<WindowsInstallScope> {
    #[cfg(windows)]
    {
        let exe_dir = exe_path.parent()?.to_string_lossy();
        let hkcu = read_install_location(windows_registry::CURRENT_USER);
        let hklm = read_install_location(windows_registry::LOCAL_MACHINE);
        match_install_location(&exe_dir, hkcu.as_deref(), hklm.as_deref())
    }
    #[cfg(not(windows))]
    {
        let _ = exe_path;
        None
    }
}

/// Detect whether the currently running executable belongs to a Windows NSIS
/// installation (`PerUser` or `PerMachine`).
///
/// Always returns `None` on non-Windows platforms.
pub fn detect_windows_install() -> Option<WindowsInstallScope> {
    #[cfg(windows)]
    {
        let exe = std::env::current_exe().ok()?;
        detect_windows_install_for_exe(&exe)
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Register the `pylon://` URL protocol handler under `HKCU\Software\Classes`
/// when running from an installed Windows build.
///
/// Does nothing and returns `Ok(false)` when `is_dev_or_test` is true, when
/// `exe_path` is not in a registered NSIS installation directory, or on
/// non-Windows platforms.
pub fn register_url_protocol_if_installed(
    exe_path: &Path,
    is_dev_or_test: bool,
) -> io::Result<bool> {
    if is_dev_or_test {
        return Ok(false);
    }
    #[cfg(windows)]
    {
        if detect_windows_install_for_exe(exe_path).is_none() {
            return Ok(false);
        }
        register_url_protocol(exe_path)?;
        Ok(true)
    }
    #[cfg(not(windows))]
    {
        let _ = exe_path;
        Ok(false)
    }
}

/// Return whether Pylon is currently enabled to launch on Windows sign-in.
///
/// Checks both `HKCU\...\Run\app.pylon.client` and
/// `HKCU\...\Explorer\StartupApproved\Run\app.pylon.client` so the result
/// agrees with Windows Task Manager / Startup Apps. Always returns `false` on
/// non-Windows platforms.
pub fn launch_on_startup_enabled() -> bool {
    #[cfg(windows)]
    {
        let run_command = windows_registry::CURRENT_USER
            .open(RUN_REGISTRY_KEY)
            .ok()
            .and_then(|key| key.get_string(STARTUP_VALUE_NAME).ok());
        let Some(cmd) = run_command else {
            return false;
        };
        let approved = read_startup_approved();
        is_startup_entry_enabled(Some(cmd.as_str()), approved.as_deref())
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Enable or disable launching Pylon on Windows sign-in.
///
/// When enabling, writes the quoted current executable path to
/// `HKCU\...\Run\app.pylon.client` and clears any stale disabled entry in
/// `StartupApproved\Run\app.pylon.client`. When disabling, removes both values
/// if present. No-op returning `Ok(())` on non-Windows platforms.
pub fn set_launch_on_startup(enabled: bool) -> io::Result<()> {
    #[cfg(windows)]
    {
        if enabled {
            let exe = std::env::current_exe()?;
            let exe_str = exe.to_str().ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "executable path is not valid UTF-8",
                )
            })?;
            let command = format_startup_command(exe_str);
            let run_key = map_reg_result(windows_registry::CURRENT_USER.create(RUN_REGISTRY_KEY))?;
            map_reg_result(run_key.set_string(STARTUP_VALUE_NAME, &command))?;
            remove_hkcu_value_if_present(STARTUP_APPROVED_RUN_KEY, STARTUP_VALUE_NAME)?;
        } else {
            remove_hkcu_value_if_present(RUN_REGISTRY_KEY, STARTUP_VALUE_NAME)?;
            remove_hkcu_value_if_present(STARTUP_APPROVED_RUN_KEY, STARTUP_VALUE_NAME)?;
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = enabled;
        Ok(())
    }
}

#[cfg(windows)]
fn map_reg_result<T>(res: windows_registry::Result<T>) -> io::Result<T> {
    res.map_err(|err| {
        if let Some(win32) = win32_code_from_hresult(err.code().0) {
            io::Error::from_raw_os_error(win32 as i32)
        } else {
            io::Error::other(err.to_string())
        }
    })
}

#[cfg(windows)]
fn read_install_location(root: &windows_registry::Key) -> Option<String> {
    let key = root.open(INSTALL_REGISTRY_KEY).ok()?;
    key.get_string("InstallLocation").ok()
}

#[cfg(windows)]
fn read_startup_approved() -> Option<Vec<u8>> {
    let key = windows_registry::CURRENT_USER
        .open(STARTUP_APPROVED_RUN_KEY)
        .ok()?;
    let value = key.get_value(STARTUP_VALUE_NAME).ok()?;
    if value.ty() == windows_registry::Type::Bytes {
        Some(value.as_ref().to_vec())
    } else {
        None
    }
}

#[cfg(windows)]
fn remove_hkcu_value_if_present(subkey: &str, value_name: &str) -> io::Result<()> {
    let key = match windows_registry::CURRENT_USER
        .options()
        .write()
        .open(subkey)
    {
        Ok(key) => key,
        Err(err) if is_registry_not_found_hresult(err.code().0) => return Ok(()),
        Err(err) => return map_reg_result(Err(err)),
    };
    match key.remove_value(value_name) {
        Ok(()) => Ok(()),
        Err(err) if is_registry_not_found_hresult(err.code().0) => Ok(()),
        Err(err) => map_reg_result(Err(err)),
    }
}

#[cfg(windows)]
fn register_url_protocol(exe_path: &Path) -> io::Result<()> {
    let exe_str = exe_path.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "executable path is not valid UTF-8",
        )
    })?;
    let root = map_reg_result(windows_registry::CURRENT_USER.create(PROTOCOL_REGISTRY_KEY))?;
    map_reg_result(root.set_string("", "URL:Pylon Protocol"))?;
    map_reg_result(root.set_string("URL Protocol", ""))?;

    let icon = map_reg_result(windows_registry::CURRENT_USER.create(PROTOCOL_DEFAULT_ICON_KEY))?;
    map_reg_result(icon.set_string("", format_protocol_default_icon(exe_str)))?;

    let command = map_reg_result(windows_registry::CURRENT_USER.create(PROTOCOL_COMMAND_KEY))?;
    map_reg_result(command.set_string("", format_protocol_command(exe_str)))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constants_match_nsis_guid_and_electron_aumid() {
        assert_eq!(NSIS_APP_GUID, "b6837a8c-0951-5f12-9247-f0dd3bb1af66");
        assert_eq!(
            INSTALL_REGISTRY_KEY,
            r"Software\b6837a8c-0951-5f12-9247-f0dd3bb1af66"
        );
        assert_eq!(
            RUN_REGISTRY_KEY,
            r"Software\Microsoft\Windows\CurrentVersion\Run"
        );
        assert_eq!(
            STARTUP_APPROVED_RUN_KEY,
            r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run"
        );
        assert_eq!(STARTUP_VALUE_NAME, "app.pylon.client");
    }

    #[test]
    fn normalize_windows_dir_strips_extended_prefix_slashes_and_case() {
        assert_eq!(
            normalize_windows_dir(r"\\?\C:\Users\Chris\AppData\Local\Programs\Pylon\"),
            r"c:\users\chris\appdata\local\programs\pylon"
        );
        assert_eq!(
            normalize_windows_dir(r"C:\Users\chris\AppData\Local\Programs\pylon"),
            r"c:\users\chris\appdata\local\programs\pylon"
        );
        assert_eq!(
            normalize_windows_dir("C:/Program Files/Pylon///"),
            r"c:\program files\pylon"
        );
        assert_eq!(
            normalize_windows_dir(r"C:\Users\Chris\custom folder\Pylon\"),
            r"c:\users\chris\custom folder\pylon"
        );
    }

    #[test]
    fn normalize_windows_dir_handles_unc_and_empty_inputs() {
        assert_eq!(
            normalize_windows_dir(r"\\?\UNC\FileServer\Apps\Pylon\"),
            r"\\fileserver\apps\pylon"
        );
        assert_eq!(
            normalize_windows_dir(r"\\?\unc\FileServer\Apps\Pylon/"),
            r"\\fileserver\apps\pylon"
        );
        assert_eq!(
            normalize_windows_dir(r"\\fileserver\apps\pylon"),
            r"\\fileserver\apps\pylon"
        );
        assert_eq!(normalize_windows_dir(""), "");
        assert_eq!(normalize_windows_dir(r"\\?\"), "");
        assert_eq!(normalize_windows_dir(r"\\?\UNC\"), "");
        assert_eq!(normalize_windows_dir(r"\\\"), "");
        assert_eq!(
            normalize_windows_dir("日本語テスト/Pylon/"),
            r"日本語テスト\pylon"
        );
    }

    #[test]
    fn normalize_windows_dir_folds_unicode_case() {
        assert_eq!(
            normalize_windows_dir(r"C:\Users\JÜRGEN\AppData\Local\Programs\Pylon\"),
            normalize_windows_dir(r"c:\users\jürgen\appdata\local\programs\pylon")
        );
        assert_eq!(
            normalize_windows_dir(r"C:\Users\ΑΛΕΞ\Pylon"),
            r"c:\users\αλεξ\pylon"
        );
        assert_eq!(
            match_install_location(
                r"\\?\C:\Users\JÜRGEN\AppData\Local\Programs\Pylon\",
                Some(r"C:\Users\jürgen\AppData\Local\Programs\pylon"),
                None,
            ),
            Some(WindowsInstallScope::PerUser)
        );
    }

    #[test]
    fn match_install_location_distinguishes_per_user_per_machine_and_unmatched() {
        let exe = r"\\?\C:\Users\Chris\AppData\Local\Programs\Pylon\";
        let hkcu = Some(r"C:\Users\chris\AppData\Local\Programs\pylon");
        let hklm = Some(r"C:\Program Files\Pylon");

        assert_eq!(
            match_install_location(exe, hkcu, hklm),
            Some(WindowsInstallScope::PerUser)
        );
        assert_eq!(
            match_install_location(r"C:/Program Files/Pylon/", hkcu, hklm),
            Some(WindowsInstallScope::PerMachine)
        );
        assert_eq!(
            match_install_location(r"C:\Users\Chris\target\debug", hkcu, hklm),
            None
        );
        assert_eq!(
            match_install_location(r"C:\Program Files\Pylon\sub", hkcu, hklm),
            None
        );
    }

    #[test]
    fn match_install_location_prefers_hkcu_over_hklm_and_rejects_empty() {
        let same = r"C:\Pylon";
        assert_eq!(
            match_install_location(same, Some(same), Some(same)),
            Some(WindowsInstallScope::PerUser)
        );
        assert_eq!(match_install_location("", Some(""), Some("")), None);
        assert_eq!(match_install_location(r"\\?\", Some(r"\\?\"), None), None);
    }

    #[test]
    fn protocol_and_startup_formatters_quote_and_strip_extended_prefixes() {
        let exe = r"C:\Program Files\Pylon\pylon.exe";
        assert_eq!(
            format_protocol_command(exe),
            r#""C:\Program Files\Pylon\pylon.exe" "%1""#
        );
        assert_eq!(
            format_protocol_default_icon(exe),
            r"C:\Program Files\Pylon\pylon.exe,0"
        );
        assert_eq!(
            format_startup_command(exe),
            r#""C:\Program Files\Pylon\pylon.exe""#
        );

        let extended = r"\\?\C:\Users\Chris\AppData\Local\Programs\Pylon\pylon.exe";
        assert_eq!(
            format_protocol_command(extended),
            r#""C:\Users\Chris\AppData\Local\Programs\Pylon\pylon.exe" "%1""#
        );
        assert_eq!(
            format_protocol_default_icon(extended),
            r"C:\Users\Chris\AppData\Local\Programs\Pylon\pylon.exe,0"
        );
        assert_eq!(
            format_startup_command(extended),
            r#""C:\Users\Chris\AppData\Local\Programs\Pylon\pylon.exe""#
        );

        let unc = r"\\?\UNC\Server\Share\Pylon\pylon.exe";
        assert_eq!(
            format_protocol_command(unc),
            r#""\\Server\Share\Pylon\pylon.exe" "%1""#
        );
    }

    #[test]
    fn startup_approved_decodes_windows_binary_status_flags() {
        assert!(startup_approved_is_enabled(&[]));
        assert!(startup_approved_is_enabled(&[
            0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0
        ]));
        assert!(startup_approved_is_enabled(&[
            0x06, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0
        ]));
        assert!(!startup_approved_is_enabled(&[
            0x03, 0, 0, 0, 0x10, 0x20, 0x30, 0x40, 0x50, 0x60, 0x70, 0x80
        ]));
        assert!(!startup_approved_is_enabled(&[
            0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0
        ]));
        assert!(!startup_approved_is_enabled(&[
            0x07, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0
        ]));
        assert!(startup_approved_is_enabled(&[0x02]));
        assert!(!startup_approved_is_enabled(&[0x03]));
    }

    #[test]
    fn is_startup_entry_enabled_requires_non_empty_command_and_approval() {
        let enabled_blob = [0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        let disabled_blob = [0x03, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8];
        let cmd = Some(r#""C:\Users\Chris\AppData\Local\Programs\Pylon\pylon.exe""#);

        assert!(!is_startup_entry_enabled(None, None));
        assert!(!is_startup_entry_enabled(Some(""), Some(&enabled_blob)));
        assert!(!is_startup_entry_enabled(Some("   "), None));
        assert!(is_startup_entry_enabled(cmd, None));
        assert!(is_startup_entry_enabled(cmd, Some(&enabled_blob)));
        assert!(!is_startup_entry_enabled(cmd, Some(&disabled_blob)));
    }

    #[test]
    fn hresult_not_found_classification_matches_win32_codes() {
        let file_not_found = 0x8007_0002u32 as i32;
        let path_not_found = 0x8007_0003u32 as i32;
        let access_denied = 0x8007_0005u32 as i32;
        let e_fail = 0x8000_4005u32 as i32;

        assert_eq!(win32_code_from_hresult(file_not_found), Some(2));
        assert_eq!(win32_code_from_hresult(path_not_found), Some(3));
        assert_eq!(win32_code_from_hresult(access_denied), Some(5));
        assert_eq!(win32_code_from_hresult(e_fail), None);

        assert!(is_registry_not_found_hresult(file_not_found));
        assert!(is_registry_not_found_hresult(path_not_found));
        assert!(!is_registry_not_found_hresult(access_denied));
        assert!(!is_registry_not_found_hresult(e_fail));
    }

    #[test]
    fn register_url_protocol_skips_when_dev_or_test_flag_is_set() {
        let exe = Path::new(r"C:\Program Files\Pylon\pylon.exe");
        assert!(!register_url_protocol_if_installed(exe, true).unwrap());
    }

    #[cfg(not(windows))]
    #[test]
    fn non_windows_entry_points_are_safe_noops() {
        let exe = Path::new("/opt/Pylon/pylon");
        assert_eq!(detect_windows_install(), None);
        assert_eq!(detect_windows_install_for_exe(exe), None);
        assert!(!register_url_protocol_if_installed(exe, false).unwrap());
        assert!(!launch_on_startup_enabled());
        set_launch_on_startup(true).unwrap();
        set_launch_on_startup(false).unwrap();
    }
}
