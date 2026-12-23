// Authenticated REST helpers for DM calls and voice-state moderation on `AccountSession`.
//
// Uses `AccountSession::request_json` so every endpoint inherits `Pylon-Api-Version: 1`,
// redirect refusal, `426 UpdateRequired` notification, and single-flight `401 token_expired`
// retry-once refresh.

use pylon_voice_signal::{
    Snowflake,
    events::{
        Channel, CreateDmRequest, RingCallRequest, RingCallResponse, VoiceState, VoiceStatePatch,
    },
};
use reqwest::Method;

use crate::auth::{AccountSession, AuthError};

impl AccountSession {
    /// Creates or reuses a DM channel for `recipient_ids` (`POST /channels/dm`).
    pub async fn create_dm(&self, recipient_ids: &[Snowflake]) -> Result<Channel, AuthError> {
        let body = serde_json::to_value(CreateDmRequest { recipient_ids })
            .map_err(|err| AuthError::Protocol(format!("create_dm body: {err}")))?;
        let response = self
            .request_json(Method::POST, "/channels/dm", Some(body), |_| {})
            .await?;
        parse_json_response("POST /channels/dm", response).await
    }

    /// Rings participants of a DM call (`POST /channels/{id}/call/ring`).
    ///
    /// Pass `None` for `recipient_ids` to ring every participant outside the call.
    pub async fn ring_call(
        &self,
        channel_id: &Snowflake,
        recipient_ids: Option<&[Snowflake]>,
    ) -> Result<Vec<Snowflake>, AuthError> {
        let path = format!("/channels/{channel_id}/call/ring");
        let body = serde_json::to_value(RingCallRequest { recipient_ids })
            .map_err(|err| AuthError::Protocol(format!("ring_call body: {err}")))?;
        let response = self
            .request_json(Method::POST, &path, Some(body), |_| {})
            .await?;
        let parsed: RingCallResponse = parse_json_response(&path, response).await?;
        Ok(parsed.rung)
    }

    /// Declines an incoming DM call ring (`POST /channels/{id}/call/decline`).
    pub async fn decline_call(&self, channel_id: &Snowflake) -> Result<(), AuthError> {
        let path = format!("/channels/{channel_id}/call/decline");
        let response = self.request_json(Method::POST, &path, None, |_| {}).await?;
        check_empty_response(&path, response).await
    }

    /// Moderates a client's voice state (`PATCH /voice-states/{client_id}`): move, disconnect,
    /// server mute, or server deafen.
    pub async fn moderate_voice_state(
        &self,
        client_id: &Snowflake,
        patch: &VoiceStatePatch,
    ) -> Result<VoiceState, AuthError> {
        if patch.is_empty() {
            return Err(AuthError::Protocol(
                "PATCH /voice-states requires at least one field".into(),
            ));
        }
        let path = format!("/voice-states/{client_id}");
        let body = serde_json::to_value(patch)
            .map_err(|err| AuthError::Protocol(format!("moderate_voice_state body: {err}")))?;
        let response = self
            .request_json(Method::PATCH, &path, Some(body), |_| {})
            .await?;
        parse_json_response(&path, response).await
    }
}

async fn parse_json_response<T: serde::de::DeserializeOwned>(
    label: &str,
    response: reqwest::Response,
) -> Result<T, AuthError> {
    let status = response.status();
    if !status.is_success() {
        return Err(map_http_error(label, status, response).await);
    }
    response
        .json::<T>()
        .await
        .map_err(|err| AuthError::Protocol(format!("{label} answer: {err}")))
}

async fn check_empty_response(label: &str, response: reqwest::Response) -> Result<(), AuthError> {
    let status = response.status();
    if !status.is_success() {
        return Err(map_http_error(label, status, response).await);
    }
    Ok(())
}

async fn map_http_error(
    label: &str,
    status: reqwest::StatusCode,
    response: reqwest::Response,
) -> AuthError {
    let bytes = response.bytes().await.unwrap_or_default();
    let parsed: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
    let code = parsed["code"]
        .as_str()
        .unwrap_or(status.canonical_reason().unwrap_or("error"))
        .to_string();
    let message = parsed["message"]
        .as_str()
        .unwrap_or_else(|| std::str::from_utf8(&bytes).unwrap_or(""))
        .to_string();
    if status.is_server_error() {
        AuthError::Transient(format!("{label}: HTTP {status} {code}: {message}"))
    } else {
        AuthError::Refused {
            status: status.as_u16(),
            code,
            message,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use pylon_voice_signal::events::ChannelType;
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;
    use crate::{auth::AuthTiming, net};

    async fn spawn_api_mock() -> (String, Arc<AtomicUsize>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_c = Arc::clone(&hits);
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let hits_c = Arc::clone(&hits_c);
                tokio::spawn(async move {
                    let mut buf = [0u8; 8192];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let first_line = req.lines().next().unwrap_or("");
                    let body_start = req.find("\r\n\r\n").map_or(req.len(), |i| i + 4);
                    let body = &req[body_start..];
                    hits_c.fetch_add(1, Ordering::SeqCst);

                    let (status, resp_body) = if first_line.starts_with("POST /channels/dm ") {
                        let parsed: serde_json::Value = serde_json::from_str(body).unwrap();
                        assert_eq!(parsed["recipient_ids"], json!(["20"]));
                        (
                            "200 OK",
                            json!({ "id": "500", "name": "bob", "type": "dm" }).to_string(),
                        )
                    } else if first_line.starts_with("POST /channels/500/call/ring ") {
                        let parsed: serde_json::Value = serde_json::from_str(body).unwrap();
                        let rung = parsed
                            .get("recipient_ids")
                            .cloned()
                            .unwrap_or_else(|| json!(["20", "21"]));
                        ("200 OK", json!({ "rung": rung }).to_string())
                    } else if first_line.starts_with("POST /channels/500/call/decline ") {
                        ("204 No Content", String::new())
                    } else if first_line.starts_with("PATCH /voice-states/20 ") {
                        let parsed: serde_json::Value = serde_json::from_str(body).unwrap();
                        assert_eq!(parsed["server_mute"], json!(true));
                        (
                            "200 OK",
                            json!({
                                "client_id": "20",
                                "channel_id": "10",
                                "self_mute": false,
                                "self_deaf": false,
                                "server_mute": true,
                                "server_deaf": false,
                                "connected": true
                            })
                            .to_string(),
                        )
                    } else {
                        (
                            "404 Not Found",
                            json!({ "code": "not_found", "message": "missing" }).to_string(),
                        )
                    };

                    let resp = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        resp_body.len(),
                        resp_body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                });
            }
        });
        (format!("http://{addr}"), hits)
    }

    #[tokio::test]
    async fn dm_and_voice_moderation_rest_helpers_round_trip() {
        let (base, hits) = spawn_api_mock().await;
        let tls = net::tls_config();
        let session = AccountSession::seeded_for_test(
            &tls,
            base,
            "at-1".into(),
            None,
            None,
            None,
            AuthTiming::default(),
        );

        let dm = session
            .create_dm(&[Snowflake::parse("20").unwrap()])
            .await
            .unwrap();
        assert_eq!(dm.id.as_str(), "500");
        assert_eq!(dm.channel_type, ChannelType::Dm);

        let rung_all = session.ring_call(&dm.id, None).await.unwrap();
        assert_eq!(rung_all.len(), 2);

        let rung_one = session
            .ring_call(&dm.id, Some(&[Snowflake::parse("20").unwrap()]))
            .await
            .unwrap();
        assert_eq!(rung_one, vec![Snowflake::parse("20").unwrap()]);

        session.decline_call(&dm.id).await.unwrap();

        let patched = session
            .moderate_voice_state(
                &Snowflake::parse("20").unwrap(),
                &VoiceStatePatch {
                    server_mute: Some(true),
                    ..VoiceStatePatch::default()
                },
            )
            .await
            .unwrap();
        assert!(patched.server_mute);
        assert_eq!(hits.load(Ordering::SeqCst), 5);
    }
}
