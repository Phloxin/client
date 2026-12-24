//! Requests on the account's session, and why they fail in the interface's words.

use std::{fmt::Write as _, sync::Arc, time::Duration};

use bytes::Bytes;
use futures_util::stream;
use pylon_call_core::{AccountSession, AuthError, BodyFactory, auth::MAX_BODY_CHUNK, next_chunk};
use pylon_chat_api::RequestError;
use reqwest::{Method, Response};
use serde::de::DeserializeOwned;
use serde_json::Value;
use tracing::debug;

/// How long a JSON answer may take from its first byte to its last. The requests that carry files
/// have no limit in time of their own.
const ANSWER_TIME: Duration = Duration::from_secs(15);

/// The longest JSON answer that is read. A page of 50 long messages is well under it.
const MAX_ANSWER: usize = 16 * 1024 * 1024;

/// A request with a JSON body or none, and its JSON answer. An empty answer reads as `null`.
pub(crate) async fn json<T: DeserializeOwned>(
    account: &AccountSession,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> Result<T, RequestError> {
    let response = account
        .request_json(method, path, body, |_| {})
        .await
        .map_err(failed)?;
    read_json(accepted(response).await?).await
}

/// A request whose JSON body is large, with the limits in time of an upload: it may take as long as
/// it keeps moving, where a small request is over after a few seconds.
pub(crate) async fn upload_json<T: DeserializeOwned>(
    account: &AccountSession,
    method: Method,
    path: &str,
    body: Value,
) -> Result<T, RequestError> {
    let body = Bytes::from(body.to_string());
    let length = body.len() as u64;
    let factory: BodyFactory = Arc::new(move || {
        let body = body.clone();
        let chunks = (0..body.len()).step_by(MAX_BODY_CHUNK).map(move |from| {
            let to = body.len().min(from + MAX_BODY_CHUNK);
            Ok(body.slice(from..to))
        });
        Box::pin(stream::iter(chunks))
    });
    let response = account
        .request_streamed(method, path, "application/json", length, factory)
        .await
        .map_err(failed)?;
    read_json(accepted(response).await?).await
}

/// What somebody wrote, as it goes into a path or a query: every byte that could mean something
/// there is escaped.
pub(crate) fn encoded(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// The answer, unless the server refused.
pub(crate) async fn accepted(response: Response) -> Result<Response, RequestError> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let said: Value = match read_all(response).await {
        Ok(body) => serde_json::from_slice(&body).unwrap_or_default(),
        Err(_) => Value::Null,
    };
    let text = |key: &str| said[key].as_str().unwrap_or_default().to_owned();
    Err(refused(status.as_u16(), text("code"), text("message")))
}

pub(crate) async fn read_json<T: DeserializeOwned>(response: Response) -> Result<T, RequestError> {
    let body = read_all(response).await?;
    let body = if body.is_empty() { b"null" } else { &body[..] };
    serde_json::from_slice(body).map_err(|error| {
        // Not the error's own text, which can quote the answer.
        debug!(kind = ?error.classify(), "an answer does not read");
        not_understood()
    })
}

pub(crate) fn not_understood() -> RequestError {
    RequestError::NoAnswer("the server's answer could not be understood".into())
}

async fn read_all(mut response: Response) -> Result<Vec<u8>, RequestError> {
    let read = async {
        let mut body = Vec::new();
        while let Some(chunk) = next_chunk(&mut response).await.map_err(failed)? {
            if body.len() + chunk.len() > MAX_ANSWER {
                return Err(RequestError::NoAnswer(
                    "the server's answer is too long".into(),
                ));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    };
    tokio::time::timeout(ANSWER_TIME, read)
        .await
        .unwrap_or_else(|_| Err(no_answer()))
}

/// A refusal, with a sentence where the server gave none. A gateway that did not reach the server or
/// gave up waiting for it refuses nothing: the server may have done what was asked.
fn refused(status: u16, code: String, message: String) -> RequestError {
    if matches!(status, 502..=504) {
        return RequestError::NoAnswer(if message.is_empty() {
            format!("the server did not answer (HTTP {status})")
        } else {
            message
        });
    }
    RequestError::Refused {
        status,
        // How the call core writes a code that was not there.
        code: if code == "?" { String::new() } else { code },
        message: if message.is_empty() {
            format!("the server refused it (HTTP {status})")
        } else {
            message
        },
    }
}

pub(crate) fn no_answer() -> RequestError {
    RequestError::NoAnswer("the server did not answer, or closed the connection".into())
}

/// Why a request of the call core's came to nothing.
pub(crate) fn failed(error: AuthError) -> RequestError {
    debug!(%error, "a chat request failed");
    match error {
        AuthError::Refused {
            status,
            code,
            message,
        } => refused(status, code, message),
        AuthError::SessionExpired(_) => refused(401, String::new(), "the session has ended".into()),
        AuthError::UpdateRequired(message) => refused(426, "update_required".into(), message),
        // Without an account a server's own failure (5xx) comes as this too, its status in words.
        AuthError::Transient(text) => match text.split_once("server error: ") {
            Some((_, what)) => RequestError::NoAnswer(format!("the server failed: {what}")),
            None => no_answer(),
        },
        AuthError::Redirect(text) => RequestError::NoAnswer(text),
        AuthError::Protocol(text) => match text.contains(" answer: ") {
            true => RequestError::NoAnswer("the server's answer could not be understood".into()),
            false => RequestError::Local(text),
        },
    }
}
