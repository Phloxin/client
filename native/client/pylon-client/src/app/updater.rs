//! Worker-side auto-updater controller: startup cache pruning, silent launch check, manual check,
//! streaming download with progress updates, "Restart & Install", and "Install on quit".

use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use gpui::Context;
use pylon_client_host::{
    exit::APPLY_UPDATE_EXIT_CODE,
    updater::{
        InstallKind, PendingInstallKind, PendingUpdate, UPDATE_URL_ENV_VAR, UpdateCheckResult,
        UpdateError, UpdateManifest, UpdaterConfig, Version, check_for_update, detect_install_kind,
        download_release_file, prune_updates_dir, write_pending_update,
    },
};
use pylon_client_state::{
    HostChange, InstallCapability, Page, SettingsTab, UpdateStatus, UpdaterHost,
};
use tokio::sync::mpsc::UnboundedSender;

use super::{ClientApp, Wake};

/// Minimum interval between progress updates forwarded to the UI thread during downloads.
const PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(100);

/// Messages delivered from background updater threads onto the GPUI interface thread.
pub(super) enum UpdaterWake {
    CheckFinished {
        result: Result<UpdateCheckResult, UpdateError>,
    },
    DownloadProgress {
        version: String,
        downloaded: u64,
        total: u64,
    },
    DownloadFinished {
        result: Result<DownloadedUpdate, UpdateError>,
    },
}

#[derive(Clone, Debug)]
pub(super) struct DownloadedUpdate {
    pub version: String,
    pub notes_url: String,
    pub installer_path: PathBuf,
    pub expected_sha256: String,
    pub expected_size: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CheckMode {
    Silent,
    Manual,
}

pub(super) struct UpdaterController {
    config: UpdaterConfig,
    current_version: Version,
    install_kind: InstallKind,
    wake_tx: Option<UnboundedSender<Wake>>,
    check_in_flight: Option<CheckMode>,
    available_manifest: Option<UpdateManifest>,
    downloaded: Option<DownloadedUpdate>,
    download_cancel: Option<Arc<AtomicBool>>,
    pub(super) download_from_launch_prompt: bool,
    pending_written: bool,
    #[cfg(test)]
    skip_download_thread_for_test: bool,
}

impl UpdaterController {
    pub(super) fn new(
        is_fixture: bool,
        allow_test_hooks: bool,
        wake_tx: Option<UnboundedSender<Wake>>,
    ) -> Self {
        let current_version =
            Version::parse(env!("CARGO_PKG_VERSION")).unwrap_or_else(|_| Version::new(0, 0, 0));
        let install_kind = if is_fixture {
            InstallKind::Unsupported
        } else {
            detect_install_kind()
        };
        let config = UpdaterConfig::from_env(allow_test_hooks);
        Self {
            config,
            current_version,
            install_kind,
            wake_tx,
            check_in_flight: None,
            available_manifest: None,
            downloaded: None,
            download_cancel: None,
            download_from_launch_prompt: false,
            pending_written: false,
            #[cfg(test)]
            skip_download_thread_for_test: false,
        }
    }

    pub(super) fn is_download_in_flight(&self) -> bool {
        self.download_cancel.is_some()
    }

    #[cfg(test)]
    pub(super) fn disabled() -> Self {
        Self::new(true, false, None)
    }

    pub(super) fn initial_host(&self, apply_error_banner: Option<String>) -> UpdaterHost {
        UpdaterHost {
            current_version: self.current_version.to_string(),
            install: install_capability(&self.install_kind),
            status: UpdateStatus::Idle,
            launch_prompt_visible: false,
            apply_error_banner,
        }
    }

    pub(super) fn cancel_download(&mut self) {
        if let Some(cancel) = self.download_cancel.take() {
            cancel.store(true, Ordering::Release);
        }
    }

    pub(super) fn build_pending_update(&self, restart: bool) -> Option<PendingUpdate> {
        let downloaded = self.downloaded.as_ref()?;
        let install_kind = pending_install_kind(&self.install_kind)?;
        Some(PendingUpdate {
            version: downloaded.version.clone(),
            installer_path: downloaded.installer_path.clone(),
            expected_sha256: downloaded.expected_sha256.clone(),
            expected_size: downloaded.expected_size,
            install_kind,
            restart,
        })
    }
}

fn install_capability(kind: &InstallKind) -> InstallCapability {
    match kind {
        InstallKind::Nix => InstallCapability::Nix,
        InstallKind::AppImage {
            writable: false, ..
        } => InstallCapability::ReadOnlyAppImage {
            reason: kind
                .read_only_reason()
                .unwrap_or_else(|| "AppImage directory is not writable.".into()),
        },
        InstallKind::AppImage { writable: true, .. }
        | InstallKind::Deb
        | InstallKind::WindowsPerUser
        | InstallKind::WindowsPerMachine => InstallCapability::AutoInstall,
        InstallKind::Unsupported => InstallCapability::NotifyOnly,
    }
}

fn pending_install_kind(kind: &InstallKind) -> Option<PendingInstallKind> {
    match kind {
        InstallKind::WindowsPerUser => Some(PendingInstallKind::WindowsPerUser),
        InstallKind::WindowsPerMachine => Some(PendingInstallKind::WindowsPerMachine),
        InstallKind::AppImage {
            appimage_path,
            writable: true,
        } => Some(PendingInstallKind::AppImage {
            target_path: appimage_path.clone(),
        }),
        InstallKind::Deb => Some(PendingInstallKind::Deb),
        InstallKind::Nix
        | InstallKind::AppImage {
            writable: false, ..
        }
        | InstallKind::Unsupported => None,
    }
}

impl ClientApp {
    /// Schedules startup cache pruning and (when enabled) the silent launch update check.
    pub(super) fn init_updater(
        &mut self,
        is_fixture: bool,
        already_running: bool,
        test_hooks: bool,
        check_on_launch: bool,
        cx: &mut Context<Self>,
    ) {
        if is_fixture || already_running {
            return;
        }
        let data_dir = self.data_dir.clone();
        let current_version = self.updater.current_version.clone();
        cx.background_executor()
            .spawn(async move {
                if let Err(err) = prune_updates_dir(&data_dir, &current_version) {
                    tracing::warn!(%err, "failed to prune updates cache directory");
                }
            })
            .detach();

        let has_explicit_test_url = std::env::var(UPDATE_URL_ENV_VAR)
            .ok()
            .is_some_and(|v| !v.trim().is_empty());
        let has_apply_error_banner = self.model.host.updater.apply_error_banner.is_some();
        let should_check =
            check_on_launch && !has_apply_error_banner && (!test_hooks || has_explicit_test_url);
        if should_check {
            self.start_update_check(CheckMode::Silent, cx);
        }
    }

    fn is_viewing_general_settings(&self) -> bool {
        self.model.ui.page == Page::Settings && self.model.ui.settings_tab == SettingsTab::General
    }

    /// Starts a manual update check from Settings.
    pub(super) fn request_manual_update_check(&mut self, cx: &mut Context<Self>) {
        self.start_update_check(CheckMode::Manual, cx);
    }

    fn start_update_check(&mut self, mode: CheckMode, cx: &mut Context<Self>) {
        if self.updater.download_cancel.is_some() {
            return;
        }
        if let Some(existing) = self.updater.check_in_flight {
            // Upgrade an already running silent check to manual so the user sees Checking/errors.
            if existing == CheckMode::Silent && mode == CheckMode::Manual {
                self.updater.check_in_flight = Some(CheckMode::Manual);
                let mut host = self.model.host.updater.clone();
                host.status = UpdateStatus::Checking;
                self.host(HostChange::Updater(host), cx);
            }
            return;
        }
        let Some(wake_tx) = self.updater.wake_tx.clone() else {
            return;
        };

        self.updater.check_in_flight = Some(mode);
        if mode == CheckMode::Manual {
            let mut host = self.model.host.updater.clone();
            host.status = UpdateStatus::Checking;
            self.host(HostChange::Updater(host), cx);
        }

        let config = self.updater.config.clone();
        let current_version = self.updater.current_version.clone();
        let spawned = std::thread::Builder::new()
            .name("pylon-update-check".into())
            .spawn(move || {
                let result = run_on_tokio(check_for_update(&config, &current_version));
                let _ = wake_tx.send(Wake::Updater(UpdaterWake::CheckFinished { result }));
            });
        if let Err(err) = spawned {
            self.updater.check_in_flight = None;
            tracing::warn!(%err, "failed to spawn update check thread");
            if mode == CheckMode::Manual {
                let mut host = self.model.host.updater.clone();
                host.status = UpdateStatus::Error {
                    message: format!("Could not start update check: {err}"),
                };
                self.host(HostChange::Updater(host), cx);
            }
        }
    }

    /// Starts downloading the currently available update package.
    pub(super) fn request_update_download(&mut self, cx: &mut Context<Self>) {
        if self.updater.download_cancel.is_some() {
            return;
        }
        let Some(manifest) = self.updater.available_manifest.clone() else {
            self.updater.download_from_launch_prompt = false;
            return;
        };
        let Some(file) = manifest.file_for(&self.updater.install_kind).cloned() else {
            self.updater.download_from_launch_prompt = false;
            return;
        };
        if !self.updater.install_kind.can_auto_install() {
            self.updater.download_from_launch_prompt = false;
            return;
        }
        #[cfg(test)]
        let skip_thread = self.updater.skip_download_thread_for_test;
        #[cfg(not(test))]
        let skip_thread = false;
        let wake_tx = if skip_thread {
            None
        } else {
            let Some(tx) = self.updater.wake_tx.clone() else {
                self.updater.download_from_launch_prompt = false;
                return;
            };
            Some(tx)
        };

        let cancel = Arc::new(AtomicBool::new(false));
        self.updater.download_cancel = Some(Arc::clone(&cancel));
        let version_str = manifest.version.to_string();
        let mut host = self.model.host.updater.clone();
        host.launch_prompt_visible = false;
        host.status = UpdateStatus::Downloading {
            version: version_str.clone(),
            downloaded: 0,
            total: file.size,
        };
        self.host(HostChange::Updater(host), cx);

        let Some(wake_tx) = wake_tx else {
            return;
        };

        let config = self.updater.config.clone();
        let data_dir = self.data_dir.clone();
        let notes_url = manifest.notes_url.clone();
        let version = manifest.version.clone();
        let expected_sha256 = file.sha256.clone();
        let expected_size = file.size;

        let spawned = std::thread::Builder::new()
            .name("pylon-update-download".into())
            .spawn(move || {
                let mut last_emit = Instant::now() - PROGRESS_EMIT_INTERVAL;
                let progress_tx = wake_tx.clone();
                let progress_ver = version_str.clone();
                let dl = run_on_tokio(download_release_file(
                    &config,
                    &data_dir,
                    &version,
                    &file,
                    Some(cancel.as_ref()),
                    move |p| {
                        let now = Instant::now();
                        if p.downloaded >= p.total
                            || now.saturating_duration_since(last_emit) >= PROGRESS_EMIT_INTERVAL
                        {
                            last_emit = now;
                            let _ =
                                progress_tx.send(Wake::Updater(UpdaterWake::DownloadProgress {
                                    version: progress_ver.clone(),
                                    downloaded: p.downloaded,
                                    total: p.total,
                                }));
                        }
                    },
                ));
                let result = dl.map(|installer_path| DownloadedUpdate {
                    version: version_str,
                    notes_url,
                    installer_path,
                    expected_sha256,
                    expected_size,
                });
                let _ = wake_tx.send(Wake::Updater(UpdaterWake::DownloadFinished { result }));
            });

        if let Err(err) = spawned {
            self.updater.download_cancel = None;
            let from_launch_prompt = std::mem::take(&mut self.updater.download_from_launch_prompt);
            let surface_outside_settings =
                from_launch_prompt || !self.is_viewing_general_settings();
            tracing::warn!(%err, "failed to spawn update download thread");
            let message = format!("Could not start update download: {err}");
            let mut host = self.model.host.updater.clone();
            if surface_outside_settings {
                host.apply_error_banner = Some(message.clone());
            }
            host.status = UpdateStatus::Error { message };
            self.host(HostChange::Updater(host), cx);
        }
    }

    /// Writes `pending-update.json` (`restart: true`) and begins clean worker exit with code 76.
    pub(super) fn request_restart_and_install_update(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.updater.build_pending_update(true) else {
            return;
        };
        if let Err(err) = write_pending_update(&self.data_dir, &pending) {
            tracing::error!(%err, "failed to write pending-update.json for Restart & Install");
            let mut host = self.model.host.updater.clone();
            host.status = UpdateStatus::Error {
                message: format!("Could not stage update for installation: {err}"),
            };
            self.host(HostChange::Updater(host), cx);
            return;
        }
        self.updater.pending_written = true;
        self.exit_code
            .store(APPLY_UPDATE_EXIT_CODE as u8, Ordering::Release);
        tracing::info!(
            version = %pending.version,
            "staged pending update for Restart & Install; quitting with exit code {}",
            APPLY_UPDATE_EXIT_CODE
        );
        if self.begin_quit_internal(cx, false) {
            cx.quit();
        }
    }

    /// Stages `<data_dir>/pending-update.json` (`restart: false`) and sets exit code 76 during a
    /// normal user-initiated quit when a verified update has already finished downloading.
    ///
    /// Never called during Windows `WM_ENDSESSION` (`on_app_quit`), Linux `SIGTERM`, or supervisor
    /// loss (`Wake::SupervisorGone`).
    pub(super) fn maybe_stage_install_on_quit(&mut self) {
        self.updater.cancel_download();
        if self.updater.pending_written {
            return;
        }
        let Some(pending) = self.updater.build_pending_update(false) else {
            return;
        };
        match write_pending_update(&self.data_dir, &pending) {
            Ok(()) => {
                self.updater.pending_written = true;
                self.exit_code
                    .store(APPLY_UPDATE_EXIT_CODE as u8, Ordering::Release);
                tracing::info!(
                    version = %pending.version,
                    "staged downloaded update for install on quit (exit code {})",
                    APPLY_UPDATE_EXIT_CODE
                );
            }
            Err(err) => {
                tracing::warn!(%err, "failed to write pending-update.json for install on quit");
            }
        }
    }

    /// Processes an updater wake message on the UI thread.
    pub(super) fn handle_updater_wake(&mut self, wake: UpdaterWake, cx: &mut Context<Self>) {
        match wake {
            UpdaterWake::CheckFinished { result } => {
                let mode = self
                    .updater
                    .check_in_flight
                    .take()
                    .unwrap_or(CheckMode::Manual);
                let mut host = self.model.host.updater.clone();
                match result {
                    Ok(UpdateCheckResult::UpToDate) => {
                        self.updater.available_manifest = None;
                        if mode == CheckMode::Manual {
                            host.status = UpdateStatus::UpToDate;
                        }
                    }
                    Ok(UpdateCheckResult::UnsupportedSchema { releases_url }) => {
                        self.updater.available_manifest = None;
                        host.status = UpdateStatus::UnsupportedSchema { releases_url };
                        if mode == CheckMode::Silent {
                            host.launch_prompt_visible = true;
                        }
                    }
                    Ok(UpdateCheckResult::Available(manifest)) => {
                        let file = manifest.file_for(&self.updater.install_kind);
                        let can_install =
                            self.updater.install_kind.can_auto_install() && file.is_some();
                        let size = file.map(|f| f.size);
                        let read_only_reason = self.updater.install_kind.read_only_reason();
                        let version = manifest.version.to_string();
                        let notes_url = manifest.notes_url.clone();
                        self.updater.available_manifest = Some(*manifest);
                        // Keep `Downloaded` status if the exact same version is already ready.
                        let already_downloaded = self
                            .updater
                            .downloaded
                            .as_ref()
                            .is_some_and(|d| d.version == version);
                        if !already_downloaded {
                            self.updater.downloaded = None;
                            host.status = UpdateStatus::Available {
                                version,
                                size,
                                notes_url,
                                can_install,
                                read_only_reason,
                            };
                        }
                        if mode == CheckMode::Silent {
                            host.launch_prompt_visible = true;
                        }
                    }
                    Err(err) => {
                        if mode == CheckMode::Silent {
                            tracing::warn!(%err, "silent update check failed");
                            return;
                        }
                        tracing::warn!(%err, "update check failed");
                        host.status = UpdateStatus::Error {
                            message: err.to_string(),
                        };
                    }
                }
                self.host(HostChange::Updater(host), cx);
            }
            UpdaterWake::DownloadProgress {
                version,
                downloaded,
                total,
            } => {
                if self.updater.download_cancel.is_none() {
                    return;
                }
                let mut host = self.model.host.updater.clone();
                host.status = UpdateStatus::Downloading {
                    version,
                    downloaded,
                    total,
                };
                self.host(HostChange::Updater(host), cx);
            }
            UpdaterWake::DownloadFinished { result } => {
                self.updater.download_cancel = None;
                let from_launch_prompt =
                    std::mem::take(&mut self.updater.download_from_launch_prompt);
                let surface_outside_settings =
                    from_launch_prompt || !self.is_viewing_general_settings();
                let mut host = self.model.host.updater.clone();
                match result {
                    Ok(info) => {
                        host.status = UpdateStatus::Downloaded {
                            version: info.version.clone(),
                            notes_url: info.notes_url.clone(),
                        };
                        if surface_outside_settings {
                            host.launch_prompt_visible = true;
                        }
                        self.updater.downloaded = Some(info);
                    }
                    Err(UpdateError::Cancelled) => {
                        if let Some(manifest) = &self.updater.available_manifest {
                            let file = manifest.file_for(&self.updater.install_kind);
                            host.status = UpdateStatus::Available {
                                version: manifest.version.to_string(),
                                size: file.map(|f| f.size),
                                notes_url: manifest.notes_url.clone(),
                                can_install: self.updater.install_kind.can_auto_install()
                                    && file.is_some(),
                                read_only_reason: self.updater.install_kind.read_only_reason(),
                            };
                        } else {
                            host.status = UpdateStatus::Idle;
                        }
                    }
                    Err(err) => {
                        tracing::warn!(%err, "update download failed");
                        let detail = err.to_string();
                        if surface_outside_settings {
                            host.apply_error_banner =
                                Some(format!("Update download failed: {detail}"));
                        }
                        host.status = UpdateStatus::Error { message: detail };
                    }
                }
                self.host(HostChange::Updater(host), cx);
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn set_downloaded_update_for_test(
        &mut self,
        install_kind: InstallKind,
        installer_path: PathBuf,
        expected_sha256: String,
        expected_size: u64,
        version: &str,
        cx: &mut Context<Self>,
    ) {
        self.updater.install_kind = install_kind;
        self.updater.downloaded = Some(DownloadedUpdate {
            version: version.to_owned(),
            notes_url: format!("https://github.com/Phloxin/client/releases/tag/v{version}"),
            installer_path,
            expected_sha256,
            expected_size,
        });
        let mut host = self.model.host.updater.clone();
        host.install = install_capability(&self.updater.install_kind);
        host.status = UpdateStatus::Downloaded {
            version: version.to_owned(),
            notes_url: format!("https://github.com/Phloxin/client/releases/tag/v{version}"),
        };
        self.host(HostChange::Updater(host), cx);
    }

    #[cfg(test)]
    pub(crate) fn set_available_update_for_test(
        &mut self,
        install_kind: InstallKind,
        manifest: UpdateManifest,
        launch_prompt_visible: bool,
        cx: &mut Context<Self>,
    ) {
        let file = manifest.file_for(&install_kind);
        let can_install = install_kind.can_auto_install() && file.is_some();
        let size = file.map(|f| f.size);
        let read_only_reason = install_kind.read_only_reason();
        let version = manifest.version.to_string();
        let notes_url = manifest.notes_url.clone();

        self.updater.install_kind = install_kind;
        self.updater.available_manifest = Some(manifest);
        self.updater.downloaded = None;
        self.updater.download_cancel = None;
        self.updater.download_from_launch_prompt = false;
        self.updater.skip_download_thread_for_test = true;

        let mut host = self.model.host.updater.clone();
        host.install = install_capability(&self.updater.install_kind);
        host.status = UpdateStatus::Available {
            version,
            size,
            notes_url,
            can_install,
            read_only_reason,
        };
        host.launch_prompt_visible = launch_prompt_visible;
        self.host(HostChange::Updater(host), cx);
    }

    #[cfg(test)]
    pub(crate) fn exit_code_for_test(&self) -> u8 {
        self.exit_code.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn deliver_download_finished_for_test(
        &mut self,
        result: Result<PathBuf, UpdateError>,
        cx: &mut Context<Self>,
    ) {
        let converted = result.map(|installer_path| {
            let manifest = self
                .updater
                .available_manifest
                .as_ref()
                .expect("available_manifest must be set before download finishes");
            let file = manifest
                .file_for(&self.updater.install_kind)
                .expect("matching release file");
            DownloadedUpdate {
                version: manifest.version.to_string(),
                notes_url: manifest.notes_url.clone(),
                installer_path,
                expected_sha256: file.sha256.clone(),
                expected_size: file.size,
            }
        });
        self.handle_updater_wake(UpdaterWake::DownloadFinished { result: converted }, cx);
    }
}

fn run_on_tokio<F, T>(fut: F) -> Result<T, UpdateError>
where
    F: std::future::Future<Output = Result<T, UpdateError>>,
{
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|err| UpdateError::Http(format!("tokio runtime: {err}")))?;
    rt.block_on(fut)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use gpui::AppContext;
    use pylon_client_host::updater::{
        PENDING_UPDATE_FILE, PendingInstallKind, consume_pending_update, updates_dir,
    };
    use pylon_client_state::{Action, ClientModel, UpdaterAction};

    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pylon-app-updater-{}-{label}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[gpui::test]
    fn normal_quit_stages_install_on_quit_while_app_quit_skips_it(cx: &mut gpui::TestAppContext) {
        let data_dir = temp_dir("install-on-quit");
        let up = updates_dir(&data_dir);
        fs::create_dir_all(&up).unwrap();
        let installer = up.join("pylon-0.2.1.AppImage");
        fs::write(&installer, b"payload").unwrap();
        let target = data_dir.join("Pylon.AppImage");

        // 1. on_app_quit (Windows WM_ENDSESSION) must NOT stage pending-update.json or set exit 76.
        let app_wm = cx.new(|cx| ClientApp::new_for_test(ClientModel::new(), cx));
        app_wm.update(cx, |app, cx| {
            app.set_data_dir_for_test(data_dir.clone());
            app.set_downloaded_update_for_test(
                InstallKind::AppImage {
                    appimage_path: target.clone(),
                    writable: true,
                },
                installer.clone(),
                "a".repeat(64),
                7,
                "0.2.1",
                cx,
            );
            app.on_app_quit();
        });
        assert!(!data_dir.join(PENDING_UPDATE_FILE).exists());
        assert_eq!(
            app_wm.read_with(cx, |a, _| a.exit_code.load(Ordering::Acquire)),
            0
        );

        // 2. Normal user close (`begin_quit`) stages `restart: false` and sets exit code 76.
        let app_close = cx.new(|cx| ClientApp::new_for_test(ClientModel::new(), cx));
        app_close.update(cx, |app, cx| {
            app.set_data_dir_for_test(data_dir.clone());
            app.set_downloaded_update_for_test(
                InstallKind::AppImage {
                    appimage_path: target.clone(),
                    writable: true,
                },
                installer.clone(),
                "a".repeat(64),
                7,
                "0.2.1",
                cx,
            );
            let _ = app.begin_quit(cx);
        });
        assert_eq!(
            app_close.read_with(cx, |a, _| a.exit_code.load(Ordering::Acquire)),
            APPLY_UPDATE_EXIT_CODE as u8
        );
        let pending = consume_pending_update(&data_dir).unwrap().unwrap();
        assert!(!pending.restart);
        assert_eq!(
            pending.install_kind,
            PendingInstallKind::AppImage {
                target_path: target.clone()
            }
        );

        // 3. RestartAndInstall action stages `restart: true` and sets exit code 76.
        let app_restart = cx.new(|cx| ClientApp::new_for_test(ClientModel::new(), cx));
        app_restart.update(cx, |app, cx| {
            app.set_data_dir_for_test(data_dir.clone());
            app.set_downloaded_update_for_test(
                InstallKind::Deb,
                installer.clone(),
                "b".repeat(64),
                7,
                "0.2.1",
                cx,
            );
            app.act(Action::Updater(UpdaterAction::RestartAndInstall), cx);
        });
        assert_eq!(
            app_restart.read_with(cx, |a, _| a.exit_code.load(Ordering::Acquire)),
            APPLY_UPDATE_EXIT_CODE as u8
        );
        let pending_restart = consume_pending_update(&data_dir).unwrap().unwrap();
        assert!(pending_restart.restart);
        assert_eq!(pending_restart.install_kind, PendingInstallKind::Deb);

        let _ = fs::remove_dir_all(&data_dir);
    }

    #[gpui::test]
    fn silent_launch_check_is_suppressed_when_apply_error_banner_is_present(
        cx: &mut gpui::TestAppContext,
    ) {
        let data_dir = temp_dir("suppress-launch-check");
        let (wake_tx, mut wake_rx) = tokio::sync::mpsc::unbounded_channel();

        // With an apply_error_banner present, init_updater must NOT start a silent launch check.
        let app_with_banner = cx.new(|cx| ClientApp::new_for_test(ClientModel::new(), cx));
        app_with_banner.update(cx, |app, cx| {
            app.set_data_dir_for_test(data_dir.clone());
            app.updater.wake_tx = Some(wake_tx.clone());
            app.updater.config = UpdaterConfig {
                base_url: "http://127.0.0.1:1/".into(),
                verifying_key: [1u8; 32],
                allow_insecure_test_feed: true,
                request_timeout: Duration::from_millis(200),
            };
            let mut host = app.model.host.updater.clone();
            host.apply_error_banner =
                Some("The update was cancelled or could not be installed.".into());
            app.host(HostChange::Updater(host), cx);

            app.init_updater(false, false, false, true, cx);
            assert_eq!(app.updater.check_in_flight, None);
        });
        assert!(wake_rx.try_recv().is_err());

        // Without an apply_error_banner, init_updater starts the silent launch check.
        let app_without_banner = cx.new(|cx| ClientApp::new_for_test(ClientModel::new(), cx));
        app_without_banner.update(cx, |app, cx| {
            app.set_data_dir_for_test(data_dir.clone());
            app.updater.wake_tx = Some(wake_tx);
            app.updater.config = UpdaterConfig {
                base_url: "http://127.0.0.1:1/".into(),
                verifying_key: [1u8; 32],
                allow_insecure_test_feed: true,
                request_timeout: Duration::from_millis(200),
            };

            app.init_updater(false, false, false, true, cx);
            assert_eq!(app.updater.check_in_flight, Some(CheckMode::Silent));
        });

        let _ = fs::remove_dir_all(&data_dir);
    }
}
