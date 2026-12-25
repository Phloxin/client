// Authenticated REST helpers for DM calls and voice-state moderation on `AccountSession`.
//
// Uses `AccountSession::request_json` so every endpoint inherits `Pylon-Api-Version: 1`,
// redirect refusal, `426 UpdateRequired` notification, and single-flight `401 token_expired`
// retry-once refresh.

use pylon_voice_signal::{
    Snowflake,
    events::{
        Channel, CreateDmRequest, PresenceUpdate, RingCallRequest, RingCallResponse, ServerInfo,
        VoiceState, VoiceStatePatch,
    },
};
use reqwest::Method;

use crate::auth::{AccountSession, AuthError};

/// Maximum size accepted for a fetched or inline avatar payload (5 MiB, matching the server's
/// `MAX_IMAGE_BYTES`).
pub const MAX_AVATAR_BYTES: usize = 5 * 1024 * 1024;

impl AccountSession {
    /// Fetches server metadata (`GET /server`), including the server display name.
    pub async fn server_info(&self) -> Result<ServerInfo, AuthError> {
        let response = self
            .request_json(Method::GET, "/server", None, |_| {})
            .await?;
        parse_json_response("GET /server", response).await
    }

    /// The presence of every member of the server (`GET /presences`).
    pub async fn presences(&self) -> Result<Vec<PresenceUpdate>, AuthError> {
        let response = self
            .request_json(Method::GET, "/presences", None, |_| {})
            .await?;
        parse_json_response("GET /presences", response).await
    }

    /// Fetches an avatar payload from a server-relative `/files/...` path (using Bearer
    /// authentication against this session's host) or decodes an inline `data:` URL.
    /// Enforces `MAX_AVATAR_BYTES` (5 MiB).
    pub async fn fetch_avatar(&self, source: &str) -> Result<Vec<u8>, AuthError> {
        let trimmed = source.trim();
        if trimmed.is_empty() {
            return Err(AuthError::Protocol("avatar source is empty".into()));
        }
        if let Some(rest) = trimmed.strip_prefix("data:") {
            return decode_data_url(rest, MAX_AVATAR_BYTES);
        }
        if !trimmed.starts_with("/files/")
            || trimmed.starts_with("//")
            || trimmed.contains(['\r', '\n'])
        {
            return Err(AuthError::Protocol(
                "avatar source must be a /files/ path or data: URL".into(),
            ));
        }
        let mut response = self
            .request_json(Method::GET, trimmed, None, |_| {})
            .await?;
        let status = response.status();
        if !status.is_success() {
            return Err(map_http_error(trimmed, status, response).await);
        }
        if response
            .content_length()
            .is_some_and(|len| len > MAX_AVATAR_BYTES as u64)
        {
            return Err(AuthError::Protocol(format!(
                "avatar exceeds {MAX_AVATAR_BYTES} bytes"
            )));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|err| AuthError::Transient(format!("GET {trimmed}: {err}")))?
        {
            if bytes.len().saturating_add(chunk.len()) > MAX_AVATAR_BYTES {
                return Err(AuthError::Protocol(format!(
                    "avatar exceeds {MAX_AVATAR_BYTES} bytes"
                )));
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }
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

fn decode_data_url(rest: &str, max_bytes: usize) -> Result<Vec<u8>, AuthError> {
    let Some((meta, payload)) = rest.split_once(',') else {
        return Err(AuthError::Protocol("malformed data: URL".into()));
    };
    let is_base64 = meta
        .split(';')
        .skip(1)
        .any(|param| param.trim().eq_ignore_ascii_case("base64"));
    let decoded = if is_base64 {
        decode_base64(payload, max_bytes)?
    } else {
        decode_percent(payload, max_bytes)?
    };
    if decoded.is_empty() {
        return Err(AuthError::Protocol("empty avatar data: URL".into()));
    }
    Ok(decoded)
}

fn decode_base64(input: &str, max_bytes: usize) -> Result<Vec<u8>, AuthError> {
    let mut out = Vec::new();
    let mut buf = [0u8; 4];
    let mut count = 0usize;
    let mut saw_pad = false;
    for b in input.bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        if b == b'=' {
            saw_pad = true;
            buf[count] = 0xFF;
            count += 1;
        } else {
            if saw_pad {
                return Err(AuthError::Protocol("invalid base64 padding".into()));
            }
            let val = match b {
                b'A'..=b'Z' => b - b'A',
                b'a'..=b'z' => b - b'a' + 26,
                b'0'..=b'9' => b - b'0' + 52,
                b'+' | b'-' => 62,
                b'/' | b'_' => 63,
                _ => return Err(AuthError::Protocol("invalid base64 character".into())),
            };
            buf[count] = val;
            count += 1;
        }
        if count == 4 {
            emit_base64_quad(&buf, &mut out, max_bytes)?;
            count = 0;
        }
    }
    if count == 1 {
        return Err(AuthError::Protocol("truncated base64 payload".into()));
    }
    if count > 0 {
        while count < 4 {
            buf[count] = 0xFF;
            count += 1;
        }
        emit_base64_quad(&buf, &mut out, max_bytes)?;
    }
    Ok(out)
}

fn emit_base64_quad(buf: &[u8; 4], out: &mut Vec<u8>, max_bytes: usize) -> Result<(), AuthError> {
    if buf[0] == 0xFF || buf[1] == 0xFF {
        return Err(AuthError::Protocol("invalid base64 padding".into()));
    }
    let produced = if buf[2] == 0xFF {
        if buf[3] != 0xFF {
            return Err(AuthError::Protocol("invalid base64 padding".into()));
        }
        1
    } else if buf[3] == 0xFF {
        2
    } else {
        3
    };
    if out.len().saturating_add(produced) > max_bytes {
        return Err(AuthError::Protocol(format!(
            "avatar exceeds {max_bytes} bytes"
        )));
    }
    out.push((buf[0] << 2) | (buf[1] >> 4));
    if produced >= 2 {
        out.push((buf[1] << 4) | (buf[2] >> 2));
    }
    if produced == 3 {
        out.push((buf[2] << 6) | buf[3]);
    }
    Ok(())
}

fn decode_percent(input: &str, max_bytes: usize) -> Result<Vec<u8>, AuthError> {
    let bytes = input.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let next = if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(AuthError::Protocol("truncated percent-encoding".into()));
            }
            let hi = hex_nibble(bytes[i + 1])?;
            let lo = hex_nibble(bytes[i + 2])?;
            i += 3;
            (hi << 4) | lo
        } else {
            let b = bytes[i];
            i += 1;
            b
        };
        if out.len() >= max_bytes {
            return Err(AuthError::Protocol(format!(
                "avatar exceeds {max_bytes} bytes"
            )));
        }
        out.push(next);
    }
    Ok(out)
}

fn hex_nibble(b: u8) -> Result<u8, AuthError> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(AuthError::Protocol("invalid percent-encoding".into())),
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
                    } else if first_line.starts_with("GET /server ") {
                        (
                            "200 OK",
                            json!({ "name": "Test Guild", "version": "1.0.0" }).to_string(),
                        )
                    } else if first_line.starts_with("GET /files/avatars/1/ok.png ") {
                        assert!(
                            req.contains("authorization: Bearer at-1")
                                || req.contains("Authorization: Bearer at-1"),
                            "expected Bearer auth header on avatar fetch: {req}"
                        );
                        ("200 OK", "PNGDATA".to_string())
                    } else if first_line.starts_with("GET /files/avatars/1/huge.png ") {
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            MAX_AVATAR_BYTES + 1
                        );
                        let _ = stream.write_all(resp.as_bytes()).await;
                        return;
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

    #[tokio::test]
    async fn server_info_and_avatar_fetch_handle_files_data_urls_and_limits() {
        let (base, _hits) = spawn_api_mock().await;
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

        let info = session.server_info().await.unwrap();
        assert_eq!(info.name, "Test Guild");
        assert_eq!(info.version, "1.0.0");

        let fetched = session
            .fetch_avatar("/files/avatars/1/ok.png")
            .await
            .unwrap();
        assert_eq!(fetched, b"PNGDATA");

        let too_large = session.fetch_avatar("/files/avatars/1/huge.png").await;
        assert!(matches!(too_large, Err(AuthError::Protocol(_))));

        // Inline base64 data URL ("hello" -> "aGVsbG8=").
        let inline = session
            .fetch_avatar("data:image/png;base64,aGVsbG8=")
            .await
            .unwrap();
        assert_eq!(inline, b"hello");

        // Inline percent-encoded data URL.
        let pct = session
            .fetch_avatar("data:image/svg+xml,%3Csvg%2F%3E")
            .await
            .unwrap();
        assert_eq!(pct, b"<svg/>");

        // Reject external URLs and non-/files/ paths so Bearer tokens cannot leak.
        assert!(matches!(
            session.fetch_avatar("https://example.com/a.png").await,
            Err(AuthError::Protocol(_))
        ));
        assert!(matches!(
            session.fetch_avatar("/auth/login").await,
            Err(AuthError::Protocol(_))
        ));
        assert!(matches!(
            session.fetch_avatar("").await,
            Err(AuthError::Protocol(_))
        ));

        // Oversized inline base64 data URL rejected without accepting > 5 MiB.
        let oversized_b64 = "A".repeat(((MAX_AVATAR_BYTES + 3) / 3) * 4 + 4);
        assert!(matches!(
            session
                .fetch_avatar(&format!("data:image/png;base64,{oversized_b64}"))
                .await,
            Err(AuthError::Protocol(_))
        ));
    }
}
