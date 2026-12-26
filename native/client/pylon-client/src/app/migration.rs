//! Worker-side Electron-to-native migration handoff: retrying pending keyring writes through
//! `Passwords::save`, persisting notice dismissals, and deleting old Electron data on request.

use std::path::Path;

use gpui::{Context, Task};
use pylon_client_host::migration::{
    LoadOutcome, LoadedServers, MigratedPassword, MigrationState, ServersError,
    delete_old_electron_data as host_delete_old_electron_data, read_servers,
};
use pylon_client_state::{Action, DeskAction, HostChange, MigrationAction, MigrationHost, Outcome};

use super::ClientApp;

impl ClientApp {
    /// Loads `<data_dir>/migration.json`, publishes notices and cleanup availability to the model,
    /// and submits any pending Electron server passwords through `Passwords::save`.
    pub(super) fn init_migration_handoff(
        &mut self,
        override_electron_dir: Option<&Path>,
        cx: &mut Context<Self>,
    ) {
        self.init_migration_handoff_with(override_electron_dir, read_servers, cx);
    }

    /// Injectable version of [`Self::init_migration_handoff`] for tests.
    pub(crate) fn init_migration_handoff_with<F>(
        &mut self,
        override_electron_dir: Option<&Path>,
        read_servers_fn: F,
        cx: &mut Context<Self>,
    ) where
        F: FnOnce(&Path) -> Result<LoadedServers, ServersError>,
    {
        let state = match MigrationState::load(&self.data_dir) {
            Ok(LoadOutcome::Loaded(state)) => state,
            Ok(LoadOutcome::Missing | LoadOutcome::Corrupt) => return,
            Err(err) => {
                tracing::warn!(%err, "failed to load migration.json on worker startup");
                return;
            }
        };

        self.migration = Some(state);
        self.sync_migration_host(cx);

        let pending_ids = self
            .migration
            .as_ref()
            .map(|s| s.pending_ids().to_vec())
            .unwrap_or_default();
        if pending_ids.is_empty() {
            return;
        }

        let source_dir = override_electron_dir
            .map(Path::to_path_buf)
            .or_else(|| self.migration.as_ref().and_then(|s| s.source_dir.clone()));
        let Some(source_dir) = source_dir else {
            tracing::warn!("migration.json has pending passwords but no recorded source directory");
            return;
        };

        let loaded = match read_servers_fn(&source_dir) {
            Ok(loaded) => loaded,
            Err(err) => {
                tracing::warn!(
                    %err,
                    "failed to re-read Electron servers.json for pending passwords; will retry on next launch"
                );
                return;
            }
        };

        let mut stale_ids = Vec::new();
        for id in pending_ids {
            // If the bookmark was already removed from `bookmarks.json`, drop it from pending_ids.
            if self.model.chat.bookmarks.get(&id).is_none() {
                stale_ids.push(id);
                continue;
            }
            let matched = loaded.servers.iter().find(|s| s.bookmark.id == id);
            match matched {
                Some(server) => match &server.password {
                    MigratedPassword::Storable(pw) => {
                        self.save_migrated_password(&server.bookmark, pw.as_str(), cx);
                    }
                    MigratedPassword::Empty | MigratedPassword::TooLong(_) => {
                        stale_ids.push(id);
                    }
                },
                None => stale_ids.push(id),
            }
        }

        for id in stale_ids {
            self.mark_migration_password_resolved(&id, cx);
        }
    }

    /// Removes `bookmark_id` from `migration.json` when its password is persisted to the keyring,
    /// manually overwritten by the user, or when the bookmark is deleted.
    pub(super) fn mark_migration_password_resolved(
        &mut self,
        bookmark_id: &str,
        cx: &mut Context<Self>,
    ) {
        let changed = self
            .migration
            .as_mut()
            .is_some_and(|state| state.remove_pending_id(bookmark_id));
        if !changed {
            return;
        }
        if let Some(state) = &self.migration
            && let Err(err) = state.save(&self.data_dir)
        {
            tracing::warn!(%err, "failed to save migration.json after resolving pending password");
        }
        self.sync_migration_host(cx);
    }

    /// Persists dismissal of `device_reset_notice` to `migration.json`.
    pub(super) fn persist_dismiss_device_reset_notice(&mut self) {
        if let Some(state) = &mut self.migration
            && state.dismiss_device_reset_notice()
            && let Err(err) = state.save(&self.data_dir)
        {
            tracing::warn!(%err, "failed to persist device_reset_notice dismissal");
        }
    }

    /// Persists dismissal of `servers_decrypt_failed_notice` to `migration.json`.
    pub(super) fn persist_dismiss_servers_decrypt_failed_notice(&mut self) {
        if let Some(state) = &mut self.migration
            && state.dismiss_servers_decrypt_failed_notice()
            && let Err(err) = state.save(&self.data_dir)
        {
            tracing::warn!(%err, "failed to persist servers_decrypt_failed_notice dismissal");
        }
    }

    /// Dismisses the one-time migrated audio-device reset notice and persists to `migration.json`.
    #[allow(dead_code)] // Exposed for notice/banner views.
    pub fn dismiss_device_reset_notice(&mut self, cx: &mut Context<Self>) {
        self.act(
            Action::Migration(MigrationAction::DismissDeviceResetNotice),
            cx,
        );
    }

    /// Dismisses the one-time `servers.json` decrypt failure notice and persists to `migration.json`.
    #[allow(dead_code)] // Exposed for notice/banner views.
    pub fn dismiss_servers_decrypt_failed_notice(&mut self, cx: &mut Context<Self>) {
        self.act(
            Action::Migration(MigrationAction::DismissServersDecryptFailedNotice),
            cx,
        );
    }

    /// Deletes the recorded Electron data folder on a background executor if migration is `Done`,
    /// refreshing `MigrationHost` on the UI thread when complete.
    pub fn delete_old_electron_data(&mut self, cx: &mut Context<Self>) -> Task<Result<(), String>> {
        let data_dir = self.data_dir.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { host_delete_old_electron_data(&data_dir) })
                .await;
            let _ = this.update(cx, |app, cx| app.sync_migration_host(cx));
            result
        })
    }

    /// Handles `DesktopRequest::DeleteOldElectronData` dispatched from `ClientModel`.
    pub(super) fn handle_delete_old_electron_data_request(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<Outcome> {
        let done = self.delete_old_electron_data(cx);
        cx.spawn(async move |this, cx| {
            if let Err(err) = done.await {
                tracing::warn!(%err, "failed to delete old Electron data");
                let _ = this.update(cx, |app, cx| {
                    app.act(Action::Desk(DeskAction::Say(err)), cx);
                });
            }
        })
        .detach();
        None
    }

    fn migration_host(&self) -> MigrationHost {
        match &self.migration {
            Some(state) => {
                let can_delete = state.can_offer_cleanup();
                MigrationHost {
                    device_reset_notice: state.device_reset_notice,
                    servers_decrypt_failed_notice: state.servers_decrypt_failed_notice,
                    can_delete_old_electron_data: can_delete,
                    old_electron_data_path: can_delete.then(|| state.source_dir.clone()).flatten(),
                }
            }
            None => MigrationHost::default(),
        }
    }

    fn sync_migration_host(&mut self, cx: &mut Context<Self>) {
        let host = self.migration_host();
        self.host(HostChange::Migration(host), cx);
    }

    #[cfg(test)]
    pub(crate) fn set_data_dir_for_test(&mut self, data_dir: std::path::PathBuf) {
        self.data_dir = data_dir;
    }
}
