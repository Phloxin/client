//! The passwords of the saved servers, in the desktop's keyring. One that the keyring does not take
//! is kept for as long as the program runs, and the user is asked for it at the next start.

use std::{
    collections::{HashMap, VecDeque},
    time::Instant,
};

use gpui::Context;
use pylon_call_api::Secret;
use pylon_client_host::keychain::{
    self, CredentialWrite, Kept, Password, PasswordSource, Passwords, credential_key,
};
use pylon_client_state::{Action, Outcome, ServerAction};

use super::ClientApp;

enum Errand {
    Read,
    Write(CredentialWrite),
    Delete,
}

#[derive(Default)]
pub(super) struct Keyring {
    passwords: Passwords,
    /// What waits for each bookmark. It has an entry while one errand of it is under way: a
    /// password is not deleted while it is still being written.
    errands: HashMap<String, VecDeque<Errand>>,
}

fn read(bookmark: String, password: Option<Password>) -> Action {
    Action::Servers(ServerAction::PasswordRead {
        bookmark,
        password: password.map(|password| Secret::new(password.expose().to_owned())),
    })
}

impl ClientApp {
    /// The outcome when the password is known here; else the answer comes as an action.
    pub(super) fn read_password(
        &mut self,
        bookmark: String,
        cx: &mut Context<Self>,
    ) -> Option<Outcome> {
        match self.desk.keyring.passwords.find(&bookmark) {
            PasswordSource::Known(password) => Some(
                self.model
                    .act(read(bookmark, Some(password)), Instant::now()),
            ),
            PasswordSource::AskKeyring(_) => {
                self.run_errand(bookmark, Errand::Read, cx);
                None
            }
        }
    }

    pub(super) fn save_password(
        &mut self,
        bookmark: &pylon_chat_api::Bookmark,
        password: &Secret,
        cx: &mut Context<Self>,
    ) {
        // User-initiated password save supersedes any pending migrated password for this bookmark.
        self.mark_migration_password_resolved(&bookmark.id, cx);
        let saved = keychain::Bookmark {
            id: bookmark.id.clone(),
            nickname: bookmark.nickname.clone(),
            host: bookmark.host.clone(),
            username: bookmark.username.clone(),
        };
        let password = Password::new(password.expose());
        if let Some(write) = self.desk.keyring.passwords.save(&saved, password) {
            self.run_errand(saved.id, Errand::Write(write), cx);
        }
    }

    /// Submits a migrated Electron server password through the standard `Passwords::save` keyring
    /// write path. If the keyring is locked or absent, the password stays usable in memory for
    /// this session (`Kept::ThisRun`) and remains pending in `migration.json` for the next launch.
    pub(super) fn save_migrated_password(
        &mut self,
        bookmark: &keychain::Bookmark,
        password: &str,
        cx: &mut Context<Self>,
    ) {
        let password = Password::new(password);
        if let Some(write) = self.desk.keyring.passwords.save(bookmark, password) {
            self.run_errand(bookmark.id.clone(), Errand::Write(write), cx);
        }
    }

    pub(super) fn forget_password(&mut self, bookmark: String, cx: &mut Context<Self>) {
        // Deleting a bookmark removes it from any pending Electron password migration.
        self.mark_migration_password_resolved(&bookmark, cx);
        self.desk.keyring.passwords.forget(&bookmark);
        self.run_errand(bookmark, Errand::Delete, cx);
    }

    fn run_errand(&mut self, bookmark: String, errand: Errand, cx: &mut Context<Self>) {
        match self.desk.keyring.errands.get_mut(&bookmark) {
            Some(waiting) => waiting.push_back(errand),
            None => {
                let waiting = VecDeque::from([errand]);
                self.desk.keyring.errands.insert(bookmark.clone(), waiting);
                self.next_errand(bookmark, cx);
            }
        }
    }

    fn next_errand(&mut self, bookmark: String, cx: &mut Context<Self>) {
        let errands = &mut self.desk.keyring.errands;
        let next = errands.get_mut(&bookmark).and_then(VecDeque::pop_front);
        let (Some(errand), Some(services)) = (next, self.desk.services.as_mut()) else {
            errands.remove(&bookmark);
            return;
        };
        let key = credential_key(&bookmark);
        match errand {
            Errand::Read => {
                let answer = services.read_password(&key, cx);
                cx.spawn(async move |this, cx| {
                    let answer = answer.await;
                    let _ = this.update(cx, |app, cx| {
                        let password = app.desk.keyring.passwords.read(answer);
                        app.act(read(bookmark.clone(), password), cx);
                        app.next_errand(bookmark, cx);
                    });
                })
                .detach();
            }
            Errand::Write(write) => {
                let written = services.write_password(&write, cx);
                cx.spawn(async move |this, cx| {
                    let written = written.await;
                    let _ = this.update(cx, |app, cx| {
                        let kept = app.desk.keyring.passwords.written(&write, written);
                        if kept == Kept::Keyring {
                            app.mark_migration_password_resolved(&bookmark, cx);
                        }
                        app.next_errand(bookmark, cx);
                    });
                })
                .detach();
            }
            Errand::Delete => {
                let deleted = services.delete_password(&key, cx);
                cx.spawn(async move |this, cx| {
                    // It fails where there is none, or no keyring.
                    let _ = deleted.await;
                    let _ = this.update(cx, |app, cx| app.next_errand(bookmark, cx));
                })
                .detach();
            }
        }
    }
}
