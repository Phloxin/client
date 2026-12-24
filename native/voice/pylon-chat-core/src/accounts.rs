//! What needs no session: asking a server about itself, registering, and setting a new password
//! with a reset code.

use std::time::Duration;

use pylon_call_core::{
    AuthError,
    auth::{default_tls_config, probe_server, recover_at, register_at},
};
use pylon_chat_api::{AuthReadyKind, ChatCommand, ChatEvent, RequestError, Secret, ServerProbe};
use pylon_voice_signal::events::{Login, RecoveryRequest, RegisterRequest, api_base};
use tokio::task::JoinSet;

use crate::{ChatConfig, request::failed, session::Post, wire};

const PROBE_TIME: Duration = Duration::from_secs(4);

pub(crate) struct Accounts {
    config: ChatConfig,
    post: Post,
    tasks: JoinSet<()>,
}

impl Accounts {
    pub fn new(config: ChatConfig, post: Post) -> Self {
        Self {
            config,
            post,
            tasks: JoinSet::new(),
        }
    }

    /// Carries the command out if it needs no session, and else gives it back.
    pub fn take(&mut self, command: ChatCommand) -> Option<ChatCommand> {
        let base = |host: &str| {
            self.config
                .api_base
                .clone()
                .unwrap_or_else(|| api_base(host))
        };
        let device_name = self.config.device_name.clone();
        let post = self.post.clone();
        while self.tasks.try_join_next().is_some() {}
        match command {
            ChatCommand::ProbeServer { req_id, host } => {
                let base = base(&host);
                self.tasks.spawn(async move {
                    let result = probe(host, &base).await;
                    post.event(ChatEvent::ServerProbed { req_id, result });
                });
            }
            ChatCommand::Register {
                req_id,
                host,
                username,
                password,
                invite,
            } => {
                let base = base(&host);
                self.tasks.spawn(async move {
                    let request = RegisterRequest {
                        username: &username,
                        password: password.expose(),
                        device_name: &device_name,
                        invite: invite.as_deref(),
                    };
                    let login = register_at(&default_tls_config(), &base, &request).await;
                    let kind = AuthReadyKind::Registered;
                    post.event(signed_in(login, req_id, host, username, kind));
                });
            }
            ChatCommand::RecoverPassword {
                req_id,
                host,
                username,
                code,
                new_password,
            } => {
                let base = base(&host);
                self.tasks.spawn(async move {
                    let request = RecoveryRequest {
                        username: &username,
                        code: code.expose(),
                        new_password: new_password.expose(),
                        device_name: &device_name,
                    };
                    let login = recover_at(&default_tls_config(), &base, &request).await;
                    let kind = AuthReadyKind::Recovered;
                    post.event(signed_in(login, req_id, host, username, kind));
                });
            }
            other => return Some(other),
        }
        None
    }
}

async fn probe(host: String, base: &str) -> Result<ServerProbe, RequestError> {
    let info = probe_server(&default_tls_config(), &host, Some(base), PROBE_TIME)
        .await
        .map_err(failed)?;
    Ok(ServerProbe {
        host,
        name: Some(info.name).filter(|name| !name.trim().is_empty()),
        registration: wire::registration(info.registration),
        limits: wire::server_limits(info.limits.as_ref()),
    })
}

fn signed_in(
    login: Result<Login, AuthError>,
    req_id: u64,
    host: String,
    username: String,
    kind: AuthReadyKind,
) -> ChatEvent {
    let token = login.map_err(failed).and_then(|login| {
        login.refresh_token.ok_or_else(|| {
            RequestError::NoAnswer("the server's answer holds no refresh token".into())
        })
    });
    match token {
        Ok(token) => ChatEvent::AccountAuthReady {
            req_id,
            host,
            username,
            refresh_token: Secret::new(token),
            kind,
        },
        Err(error) => ChatEvent::AccountAuthFailed { req_id, error },
    }
}
