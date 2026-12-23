// In-memory account session with serialized single-use refresh token rotation.
//
// Access tokens expire on the order of minutes; a background task refreshes them proactively
// before expiry, and authenticated REST calls retry once on `401 token_expired`. Refresh tokens
// are single-use and rotate on every `POST /auth/refresh`, so all concurrent refresh callers
// coalesce behind one in-flight request — sending the same refresh token twice triggers
// `401 refresh_reused` and revokes the whole device session.
//
// Server expiries arrive as Unix milliseconds on the server's clock and are converted once to
// local-clock deadlines using `skew = local_now - server_time`. Tokens stay strictly in memory
// and are never logged or written to disk.

use std::{
    fmt,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use pylon_voice_signal::events::{
    self, API_VERSION, API_VERSION_HEADER, Client, Login, LoginRequest, RefreshRequest,
    RefreshResponse,
};
use tokio::sync::{broadcast, watch};
use tracing::{debug, info, warn};

use crate::net::{self, CLIENT_NAME};

/// Proactive refresh lead time before local access-token expiry.
pub const REFRESH_EARLY: Duration = Duration::from_secs(90);

/// Floor between consecutive automatic refreshes to prevent spin on skewed clocks or near-expiry.
pub const MIN_REFRESH_INTERVAL: Duration = Duration::from_secs(30);

/// Retry delay after a transient (network / 5xx) refresh failure.
pub const REFRESH_RETRY_DELAY: Duration = Duration::from_secs(30);

/// Per-request HTTP timeout for login, refresh, and authenticated REST calls.
pub const AUTH_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// Upper bound for `POST /auth/logout` before tokens are cleared locally regardless.
pub const LOGOUT_TIMEOUT: Duration = Duration::from_secs(2);

/// Timing parameters for `AccountSession`, overridable in tests.
#[derive(Debug, Clone, Copy)]
pub struct AuthTiming {
    pub refresh_early: Duration,
    pub min_refresh_interval: Duration,
    pub retry_delay: Duration,
    pub request_timeout: Duration,
}

impl Default for AuthTiming {
    fn default() -> Self {
        Self {
            refresh_early: REFRESH_EARLY,
            min_refresh_interval: MIN_REFRESH_INTERVAL,
            retry_delay: REFRESH_RETRY_DELAY,
            request_timeout: AUTH_REQUEST_TIMEOUT,
        }
    }
}

/// Errors produced by login, token refresh, or authenticated REST requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthError {
    /// Server rejected credentials or a non-session request (`4xx`).
    Refused {
        status: u16,
        code: String,
        message: String,
    },
    /// Refresh token rejected (`401`/`403`) or no active session remains.
    SessionExpired(String),
    /// Server answered `426 Upgrade Required`: client API version is no longer accepted.
    UpdateRequired(String),
    /// Network, timeout, or `5xx` error — session remains intact and refresh may retry.
    Transient(String),
    /// HTTP redirect refused.
    Redirect(String),
    /// Malformed payload or local HTTP client construction failure.
    Protocol(String),
}

impl AuthError {
    pub fn is_transient(&self) -> bool {
        matches!(self, AuthError::Transient(_))
    }

    pub fn is_session_expired(&self) -> bool {
        matches!(self, AuthError::SessionExpired(_))
    }

    pub fn is_update_required(&self) -> bool {
        matches!(self, AuthError::UpdateRequired(_))
    }
}

impl fmt::Display for AuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AuthError::Refused {
                status,
                code,
                message,
            } => write!(f, "HTTP {status} {code}: {message}"),
            AuthError::SessionExpired(msg) => write!(f, "session expired: {msg}"),
            AuthError::UpdateRequired(msg) => write!(f, "update required: {msg}"),
            AuthError::Transient(msg) => write!(f, "transient auth error: {msg}"),
            AuthError::Redirect(msg) => write!(f, "{msg}"),
            AuthError::Protocol(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for AuthError {}

/// Callback invoked whenever a refresh token is obtained or rotated (e.g. supervisor pipe).
pub type RefreshTokenSink = Arc<dyn Fn(String) + Send + Sync>;

/// Lifecycle notifications emitted by `AccountSession`.
#[derive(Clone, PartialEq, Eq)]
pub enum SessionNotice {
    SessionExpired(String),
    UpdateRequired(String),
}

impl fmt::Debug for SessionNotice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SessionNotice::SessionExpired(m) => f.debug_tuple("SessionExpired").field(m).finish(),
            SessionNotice::UpdateRequired(m) => f.debug_tuple("UpdateRequired").field(m).finish(),
        }
    }
}

/// Callback invoked when the session expires or the server requires a client update.
pub type SessionNoticeSink = Arc<dyn Fn(SessionNotice) + Send + Sync>;

#[derive(Clone)]
struct TokenPair {
    access_token: String,
    access_expires_at_ms: Option<u64>,
    refresh_token: Option<String>,
    refresh_expires_at_ms: Option<u64>,
    received_at_ms: u64,
}

type InFlightRefresh = Arc<Mutex<Option<broadcast::Sender<Result<String, AuthError>>>>>;

struct InFlightGuard {
    slot: InFlightRefresh,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.slot.lock() {
            *guard = None;
        }
    }
}

struct Inner {
    http: reqwest::Client,
    api_base: String,
    timing: AuthTiming,
    tokens: Mutex<Option<TokenPair>>,
    client: Mutex<Option<Client>>,
    generation: AtomicU64,
    in_flight: InFlightRefresh,
    refresh_sink: Mutex<Option<RefreshTokenSink>>,
    notice_sink: Mutex<Option<SessionNoticeSink>>,
}

/// Shared, thread-safe, in-memory account session.
#[derive(Clone)]
pub struct AccountSession {
    inner: Arc<Inner>,
}

impl fmt::Debug for AccountSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AccountSession")
            .field("api_base", &self.inner.api_base)
            .field("authenticated", &self.is_authenticated())
            .finish()
    }
}

/// Handle controlling the proactive background refresh task. Dropping it stops the task.
pub struct ProactiveRefreshGuard {
    stop_tx: watch::Sender<bool>,
    wake_tx: watch::Sender<u64>,
    task: tokio::task::JoinHandle<()>,
}

impl ProactiveRefreshGuard {
    /// Wakes the proactive refresh loop (for example after system resume from sleep).
    pub fn wake(&self) {
        self.wake_tx.send_modify(|n| *n = n.wrapping_add(1));
    }

    /// Stops the background refresh task.
    pub fn stop(self) {
        let _ = self.stop_tx.send(true);
        self.task.abort();
    }
}

impl Drop for ProactiveRefreshGuard {
    fn drop(&mut self) {
        let _ = self.stop_tx.send(true);
        self.task.abort();
    }
}

fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Adjusts a server-clock Unix ms deadline into the local wall clock using `local_now - server_time`.
pub(crate) fn adjust_server_deadline(
    expires_at_ms: u64,
    server_time_ms: Option<u64>,
    local_now_ms: u64,
) -> u64 {
    match server_time_ms {
        Some(server_ms) => {
            let skew = (local_now_ms as i128) - (server_ms as i128);
            let adjusted = (expires_at_ms as i128) + skew;
            adjusted.max(0).min(u64::MAX as i128) as u64
        }
        None => expires_at_ms,
    }
}

impl AccountSession {
    /// Logs in with username and password against `https://<host>`.
    pub async fn login(
        tls: &rustls::ClientConfig,
        host: &str,
        username: &str,
        password: &str,
        device_name: &str,
    ) -> Result<Self, AuthError> {
        Self::login_at_base(
            tls,
            events::api_base(host),
            username,
            password,
            device_name,
            AuthTiming::default(),
        )
        .await
    }

    /// Logs in against an explicit API base URL (used by tests and custom origins).
    pub async fn login_at_base(
        tls: &rustls::ClientConfig,
        api_base: String,
        username: &str,
        password: &str,
        device_name: &str,
        timing: AuthTiming,
    ) -> Result<Self, AuthError> {
        let http = net::http_client(tls, timing.request_timeout).map_err(AuthError::Protocol)?;
        let api_base = api_base.trim_end_matches('/').to_string();
        let response = http
            .post(format!("{api_base}/auth/login"))
            .header(API_VERSION_HEADER, API_VERSION.to_string())
            .json(&LoginRequest {
                username,
                password,
                device_name,
            })
            .send()
            .await
            .map_err(|error| AuthError::Transient(format!("login request: {error}")))?;
        net::refuse_redirect("login", &response).map_err(AuthError::Redirect)?;
        let status = response.status();
        if status.as_u16() == 426 {
            let msg = read_error_message(response, "Update required").await;
            return Err(AuthError::UpdateRequired(msg));
        }
        if !status.is_success() {
            let (code, message) = read_error_code_and_message(response).await;
            if status.is_server_error() {
                return Err(AuthError::Transient(format!(
                    "login server error: HTTP {status} {code}: {message}"
                )));
            }
            return Err(AuthError::Refused {
                status: status.as_u16(),
                code,
                message,
            });
        }
        let login = response
            .json::<Login>()
            .await
            .map_err(|error| AuthError::Protocol(format!("login answer: {error}")))?;

        let now = unix_now_ms();
        let pair = TokenPair {
            access_token: login.access_token,
            access_expires_at_ms: login
                .access_expires_at
                .map(|exp| adjust_server_deadline(exp, login.server_time, now)),
            refresh_token: login.refresh_token,
            refresh_expires_at_ms: login
                .refresh_expires_at
                .map(|exp| adjust_server_deadline(exp, login.server_time, now)),
            received_at_ms: now,
        };
        Ok(Self {
            inner: Arc::new(Inner {
                http,
                api_base,
                timing,
                tokens: Mutex::new(Some(pair)),
                client: Mutex::new(Some(login.client)),
                generation: AtomicU64::new(1),
                in_flight: Arc::new(Mutex::new(None)),
                refresh_sink: Mutex::new(None),
                notice_sink: Mutex::new(None),
            }),
        })
    }

    /// Starts a session from an existing in-memory `refresh_token` by rotating it via
    /// `POST /auth/refresh` immediately (used by crash-restarted workers).
    pub async fn from_refresh_token(
        tls: &rustls::ClientConfig,
        host: &str,
        refresh_token: String,
    ) -> Result<Self, AuthError> {
        Self::from_refresh_token_at_base(
            tls,
            events::api_base(host),
            refresh_token,
            AuthTiming::default(),
        )
        .await
    }

    /// Starts a session from `refresh_token` against an explicit API base URL.
    pub async fn from_refresh_token_at_base(
        tls: &rustls::ClientConfig,
        api_base: String,
        refresh_token: String,
        timing: AuthTiming,
    ) -> Result<Self, AuthError> {
        let http = net::http_client(tls, timing.request_timeout).map_err(AuthError::Protocol)?;
        let api_base = api_base.trim_end_matches('/').to_string();
        let seed = TokenPair {
            access_token: String::new(),
            access_expires_at_ms: Some(0),
            refresh_token: Some(refresh_token),
            refresh_expires_at_ms: None,
            received_at_ms: 0,
        };
        let session = Self {
            inner: Arc::new(Inner {
                http,
                api_base,
                timing,
                tokens: Mutex::new(Some(seed)),
                client: Mutex::new(None),
                generation: AtomicU64::new(1),
                in_flight: Arc::new(Mutex::new(None)),
                refresh_sink: Mutex::new(None),
                notice_sink: Mutex::new(None),
            }),
        };
        session.refresh().await?;
        Ok(session)
    }

    /// Creates a session pre-seeded with tokens (for unit tests without an HTTP login round-trip).
    #[cfg(test)]
    pub(crate) fn seeded_for_test(
        tls: &rustls::ClientConfig,
        api_base: String,
        access_token: String,
        access_expires_at_ms: Option<u64>,
        refresh_token: Option<String>,
        server_time_ms: Option<u64>,
        timing: AuthTiming,
    ) -> Self {
        let http = net::http_client(tls, timing.request_timeout).unwrap();
        let now = unix_now_ms();
        let pair = TokenPair {
            access_token,
            access_expires_at_ms: access_expires_at_ms
                .map(|exp| adjust_server_deadline(exp, server_time_ms, now)),
            refresh_token,
            refresh_expires_at_ms: None,
            received_at_ms: now,
        };
        Self {
            inner: Arc::new(Inner {
                http,
                api_base: api_base.trim_end_matches('/').to_string(),
                timing,
                tokens: Mutex::new(Some(pair)),
                client: Mutex::new(Some(Client {
                    id: pylon_voice_signal::Snowflake::from(1u64),
                    name: "test".into(),
                    avatar: None,
                })),
                generation: AtomicU64::new(1),
                in_flight: Arc::new(Mutex::new(None)),
                refresh_sink: Mutex::new(None),
                notice_sink: Mutex::new(None),
            }),
        }
    }

    /// Registers a callback invoked on every refresh token rotation. If the session already holds
    /// a refresh token, the callback is invoked immediately so the supervisor receives the initial
    /// token as well as every rotated replacement.
    pub fn set_refresh_token_sink(&self, sink: RefreshTokenSink) {
        let current = {
            let mut slot = self
                .inner
                .refresh_sink
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            *slot = Some(sink.clone());
            self.current_refresh_token()
        };
        if let Some(tok) = current {
            sink(tok);
        }
    }

    /// Registers a callback invoked on `SessionExpired` or `UpdateRequired`.
    pub fn set_notice_sink(&self, sink: SessionNoticeSink) {
        let mut slot = self
            .inner
            .notice_sink
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *slot = Some(sink);
    }

    pub fn api_base(&self) -> &str {
        &self.inner.api_base
    }

    pub fn client(&self) -> Option<Client> {
        self.inner
            .client
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn is_authenticated(&self) -> bool {
        self.inner
            .tokens
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }

    pub fn current_access_token(&self) -> Option<String> {
        self.inner
            .tokens
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|t| t.access_token.clone())
    }

    pub fn current_refresh_token(&self) -> Option<String> {
        self.inner
            .tokens
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(|t| t.refresh_token.clone())
    }

    pub fn refresh_expires_at_ms(&self) -> Option<u64> {
        self.inner
            .tokens
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(|t| t.refresh_expires_at_ms)
    }

    /// Clears the in-memory tokens (e.g. on logout or revocation).
    pub fn clear(&self) {
        self.inner.generation.fetch_add(1, Ordering::AcqRel);
        let mut guard = self.inner.tokens.lock().unwrap_or_else(|e| e.into_inner());
        *guard = None;
    }

    /// Revokes the active server session via `POST /auth/logout` within `LOGOUT_TIMEOUT` (2 s),
    /// then unconditionally clears in-memory tokens.
    pub async fn logout(&self) {
        self.logout_with_timeout(LOGOUT_TIMEOUT).await;
    }

    pub(crate) async fn logout_with_timeout(&self, timeout: Duration) {
        if let Some(token) = self.current_access_token() {
            let url = format!("{}/auth/logout", self.inner.api_base);
            let request = self
                .inner
                .http
                .post(&url)
                .header(API_VERSION_HEADER, API_VERSION.to_string())
                .header(reqwest::header::AUTHORIZATION, format!("Bearer {token}"))
                .timeout(timeout)
                .send();
            match tokio::time::timeout(timeout, request).await {
                Ok(Ok(response)) => {
                    if !response.status().is_success() {
                        warn!(
                            status = %response.status(),
                            "POST /auth/logout returned non-success"
                        );
                    }
                }
                Ok(Err(err)) => {
                    warn!(%err, "POST /auth/logout request failed");
                }
                Err(_) => {
                    warn!(?timeout, "POST /auth/logout timed out");
                }
            }
        }
        self.clear();
    }

    /// Computes how long until the proactive refresh should run, or `None` if no refresh token /
    /// expiry is present.
    pub fn time_until_proactive_refresh(&self) -> Option<Duration> {
        let guard = self.inner.tokens.lock().unwrap_or_else(|e| e.into_inner());
        let pair = guard.as_ref()?;
        pair.refresh_token.as_ref()?;
        let expires_at = pair.access_expires_at_ms?;
        let now = unix_now_ms();
        let early_ms = self.inner.timing.refresh_early.as_millis() as u64;
        let target_ms = expires_at.saturating_sub(early_ms);
        let until_ms = target_ms.saturating_sub(now);
        let floor_ms = self.inner.timing.min_refresh_interval.as_millis() as u64;
        Some(Duration::from_millis(until_ms.max(floor_ms)))
    }

    /// Returns a fresh access token, rotating first if `force == true` or if the current access
    /// token is within `refresh_early` of expiry and older than `min_refresh_interval`.
    pub async fn get_fresh_token(&self, force: bool) -> Result<String, AuthError> {
        let should_refresh = {
            let guard = self.inner.tokens.lock().unwrap_or_else(|e| e.into_inner());
            let Some(pair) = guard.as_ref() else {
                return Err(AuthError::SessionExpired("Not authenticated".into()));
            };
            if pair.refresh_token.is_none() {
                if force {
                    return Err(AuthError::SessionExpired(
                        "No refresh token available to re-authenticate".into(),
                    ));
                }
                return Ok(pair.access_token.clone());
            }
            if force {
                true
            } else if let Some(expires_at) = pair.access_expires_at_ms {
                let now = unix_now_ms();
                let early_ms = self.inner.timing.refresh_early.as_millis() as u64;
                let near_expiry = now.saturating_add(early_ms) >= expires_at;
                let age_ms = now.saturating_sub(pair.received_at_ms);
                let min_ms = self.inner.timing.min_refresh_interval.as_millis() as u64;
                near_expiry && age_ms >= min_ms
            } else {
                false
            }
        };

        if should_refresh {
            return self.refresh().await;
        }
        self.current_access_token()
            .ok_or_else(|| AuthError::SessionExpired("Not authenticated".into()))
    }

    /// Serialized single-flight refresh (`POST /auth/refresh`, never sending `Authorization`).
    /// Concurrent callers share one in-flight HTTP request so the single-use refresh token is
    /// never sent twice.
    pub async fn refresh(&self) -> Result<String, AuthError> {
        let mut rx_opt = None;
        let tx = {
            let mut slot = self
                .inner
                .in_flight
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = slot.as_ref() {
                rx_opt = Some(existing.subscribe());
                None
            } else {
                let (tx, _) = broadcast::channel(1);
                *slot = Some(tx.clone());
                Some(tx)
            }
        };

        if let Some(mut rx) = rx_opt {
            return match rx.recv().await {
                Ok(result) => result,
                Err(_) => self
                    .current_access_token()
                    .ok_or_else(|| AuthError::SessionExpired("Refresh cancelled".into())),
            };
        }

        let tx = tx.expect("leader branch creates sender");
        let _guard = InFlightGuard {
            slot: Arc::clone(&self.inner.in_flight),
        };
        let outcome = self.do_refresh().await;
        let _ = tx.send(outcome.clone());
        outcome
    }

    async fn do_refresh(&self) -> Result<String, AuthError> {
        let (generation, refresh_token) = {
            let guard = self.inner.tokens.lock().unwrap_or_else(|e| e.into_inner());
            let Some(pair) = guard.as_ref() else {
                return Err(AuthError::SessionExpired("Not authenticated".into()));
            };
            let Some(rt) = pair.refresh_token.clone() else {
                return Err(AuthError::SessionExpired(
                    "Session has no refresh token".into(),
                ));
            };
            (self.inner.generation.load(Ordering::Acquire), rt)
        };

        // Intentionally NO `Authorization` header on `/auth/refresh`.
        let response = match self
            .inner
            .http
            .post(format!("{}/auth/refresh", self.inner.api_base))
            .header(API_VERSION_HEADER, API_VERSION.to_string())
            .json(&RefreshRequest {
                refresh_token: &refresh_token,
            })
            .send()
            .await
        {
            Ok(resp) => resp,
            Err(error) => {
                if self.inner.generation.load(Ordering::Acquire) != generation {
                    return self
                        .current_access_token()
                        .ok_or_else(|| AuthError::SessionExpired("Not authenticated".into()));
                }
                return Err(AuthError::Transient(format!(
                    "Could not reach server to refresh session: {error}"
                )));
            }
        };

        if self.inner.generation.load(Ordering::Acquire) != generation {
            return self
                .current_access_token()
                .ok_or_else(|| AuthError::SessionExpired("Not authenticated".into()));
        }

        if let Err(redirect) = net::refuse_redirect("refresh", &response) {
            return Err(AuthError::Redirect(redirect));
        }

        let status = response.status();
        if status.as_u16() == 426 {
            let msg = read_error_message(response, "Update required").await;
            self.notify(SessionNotice::UpdateRequired(msg.clone()));
            return Err(AuthError::UpdateRequired(msg));
        }
        if status.as_u16() == 401 || status.as_u16() == 403 {
            let (code, msg) = read_error_code_and_message(response).await;
            let detail = if msg.is_empty() {
                format!("Refresh failed (HTTP {status} {code})")
            } else {
                format!("{code}: {msg}")
            };
            self.clear();
            self.notify(SessionNotice::SessionExpired(detail.clone()));
            return Err(AuthError::SessionExpired(detail));
        }
        if !status.is_success() {
            let (code, msg) = read_error_code_and_message(response).await;
            return Err(AuthError::Transient(format!(
                "Refresh failed: HTTP {status} {code}: {msg}"
            )));
        }

        let refreshed: RefreshResponse = response
            .json()
            .await
            .map_err(|error| AuthError::Transient(format!("Malformed refresh answer: {error}")))?;

        if self.inner.generation.load(Ordering::Acquire) != generation {
            return self
                .current_access_token()
                .ok_or_else(|| AuthError::SessionExpired("Not authenticated".into()));
        }

        let now = unix_now_ms();
        let new_access = refreshed.access_token.clone();
        let new_refresh = refreshed.refresh_token.clone();
        let pair = TokenPair {
            access_token: refreshed.access_token,
            access_expires_at_ms: Some(adjust_server_deadline(
                refreshed.access_expires_at,
                refreshed.server_time,
                now,
            )),
            refresh_token: Some(refreshed.refresh_token),
            refresh_expires_at_ms: Some(adjust_server_deadline(
                refreshed.refresh_expires_at,
                refreshed.server_time,
                now,
            )),
            received_at_ms: now,
        };
        {
            let mut guard = self.inner.tokens.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(pair);
            self.inner.generation.fetch_add(1, Ordering::AcqRel);
        }
        if let Some(client) = refreshed.client {
            let mut guard = self.inner.client.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(client);
        }
        if let Some(sink) = self
            .inner
            .refresh_sink
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            sink(new_refresh);
        }
        debug!("access and refresh tokens rotated");
        Ok(new_access)
    }

    fn notify(&self, notice: SessionNotice) {
        if let Some(sink) = self
            .inner
            .notice_sink
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            sink(notice);
        }
    }

    /// Executes an authenticated REST request against `api_base + path`, attaching
    /// `Authorization: Bearer <token>` and `Pylon-Api-Version: 1`.
    /// On `401 { "code": "token_expired" }`, refreshes once (single-flight) and retries once.
    /// On `426`, notifies `UpdateRequired` and returns `AuthError::UpdateRequired`.
    pub async fn request_json<F>(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<serde_json::Value>,
        mut on_response: F,
    ) -> Result<reqwest::Response, AuthError>
    where
        F: FnMut(reqwest::StatusCode),
    {
        for attempt in 0..2 {
            let token = self
                .current_access_token()
                .ok_or_else(|| AuthError::SessionExpired("Not authenticated".into()))?;
            let url = format!("{}{}", self.inner.api_base, path);
            let mut builder = self
                .inner
                .http
                .request(method.clone(), &url)
                .header(API_VERSION_HEADER, API_VERSION.to_string())
                .header(reqwest::header::AUTHORIZATION, format!("Bearer {token}"));
            if let Some(json_body) = &body {
                builder = builder.json(json_body);
            }
            let response = builder
                .send()
                .await
                .map_err(|error| AuthError::Transient(format!("{method} {path}: {error}")))?;
            net::refuse_redirect(path, &response).map_err(AuthError::Redirect)?;
            let status = response.status();
            on_response(status);
            if status.as_u16() == 426 {
                let msg = read_error_message(response, "Update required").await;
                self.notify(SessionNotice::UpdateRequired(msg.clone()));
                return Err(AuthError::UpdateRequired(msg));
            }
            if status.as_u16() == 401 && attempt == 0 {
                let bytes = response.bytes().await.unwrap_or_default();
                let parsed: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
                let code = parsed["code"].as_str().unwrap_or("");
                if code == "token_expired" {
                    debug!(path, "REST 401 token_expired; refreshing and retrying once");
                    self.refresh().await?;
                    continue;
                }
                let message = parsed["message"].as_str().unwrap_or("").to_string();
                return Err(AuthError::Refused {
                    status: 401,
                    code: if code.is_empty() {
                        "unauthorized".into()
                    } else {
                        code.into()
                    },
                    message,
                });
            }
            return Ok(response);
        }
        unreachable!("loop executes at most twice")
    }

    /// Spawns the proactive background refresh loop on the current Tokio runtime.
    pub fn start_proactive_refresh(&self) -> ProactiveRefreshGuard {
        let session = self.clone();
        let (stop_tx, mut stop_rx) = watch::channel(false);
        let (wake_tx, mut wake_rx) = watch::channel(0u64);
        let task = tokio::spawn(async move {
            let mut override_delay: Option<Duration> = None;
            loop {
                if *stop_rx.borrow() || !session.is_authenticated() {
                    return;
                }
                let Some(wait) = override_delay
                    .take()
                    .or_else(|| session.time_until_proactive_refresh())
                else {
                    // No refresh token or expiry tracked; wait until woken or stopped.
                    tokio::select! {
                        _ = stop_rx.changed() => return,
                        _ = wake_rx.changed() => continue,
                    }
                };
                tokio::select! {
                    _ = stop_rx.changed() => return,
                    _ = wake_rx.changed() => {
                        // System woke from sleep or caller asked to re-evaluate immediately.
                        if let Err(err) = session.get_fresh_token(false).await {
                            if err.is_transient() {
                                warn!(%err, "post-wake token refresh failed transiently; retrying");
                                override_delay = Some(session.inner.timing.retry_delay);
                            } else {
                                warn!(%err, "post-wake token refresh stopped proactive task");
                                return;
                            }
                        }
                        continue;
                    }
                    () = tokio::time::sleep(wait) => {}
                }
                if *stop_rx.borrow() {
                    return;
                }
                match session.refresh().await {
                    Ok(_) => {
                        info!("proactive mid-call token refresh succeeded");
                    }
                    Err(err) if err.is_transient() => {
                        warn!(%err, "proactive token refresh failed transiently; scheduling retry");
                        override_delay = Some(session.inner.timing.retry_delay);
                    }
                    Err(err) => {
                        warn!(%err, "proactive token refresh stopped");
                        return;
                    }
                }
            }
        });
        ProactiveRefreshGuard {
            stop_tx,
            wake_tx,
            task,
        }
    }

    /// Helper returning the default client device name.
    pub fn default_device_name() -> &'static str {
        CLIENT_NAME
    }
}

/// Returns the shared `rustls::ClientConfig` (`aws-lc-rs`, webpki roots) used by `AccountSession`.
pub fn default_tls_config() -> rustls::ClientConfig {
    net::tls_config()
}

async fn read_error_code_and_message(response: reqwest::Response) -> (String, String) {
    let body: serde_json::Value = response.json().await.unwrap_or_default();
    let code = body["code"].as_str().unwrap_or("?").to_string();
    let message = body["message"].as_str().unwrap_or("").to_string();
    (code, message)
}

async fn read_error_message(response: reqwest::Response, default: &str) -> String {
    let body: serde_json::Value = response.json().await.unwrap_or_default();
    body["message"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(default)
        .to_string()
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    /// Tiny HTTP/1.1 test server that accepts requests sequentially or concurrently and delegates
    /// `(method, path, headers, body)` to `handler`, returning `(status, json_body)`.
    async fn spawn_http_mock<F>(handler: F) -> String
    where
        F: Fn(String, String, Vec<(String, String)>, String) -> (u16, serde_json::Value)
            + Send
            + Sync
            + 'static,
    {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handler = Arc::new(handler);
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let handler = Arc::clone(&handler);
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let header_end;
                    loop {
                        let Ok(n) = stream.read(&mut tmp).await else {
                            return;
                        };
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = pos + 4;
                            break;
                        }
                    }
                    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
                    let mut lines = head.lines();
                    let first = lines.next().unwrap_or("");
                    let mut parts = first.split_whitespace();
                    let method = parts.next().unwrap_or("").to_string();
                    let path = parts.next().unwrap_or("").to_string();
                    let mut headers = Vec::new();
                    let mut content_length = 0usize;
                    for line in lines {
                        if let Some((k, v)) = line.split_once(':') {
                            let kl = k.trim().to_ascii_lowercase();
                            let vl = v.trim().to_string();
                            if kl == "content-length" {
                                content_length = vl.parse().unwrap_or(0);
                            }
                            headers.push((kl, vl));
                        }
                    }
                    while buf.len() < header_end + content_length {
                        let Ok(n) = stream.read(&mut tmp).await else {
                            return;
                        };
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let body = String::from_utf8_lossy(
                        &buf[header_end..buf.len().min(header_end + content_length)],
                    )
                    .to_string();
                    let (status, resp_json) = handler(method, path, headers, body);
                    let resp_body = resp_json.to_string();
                    let status_text = match status {
                        200 => "OK",
                        401 => "Unauthorized",
                        403 => "Forbidden",
                        426 => "Upgrade Required",
                        503 => "Service Unavailable",
                        _ => "Status",
                    };
                    let raw = format!(
                        "HTTP/1.1 {status} {status_text}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        resp_body.len(),
                        resp_body
                    );
                    let _ = stream.write_all(raw.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        format!("http://{addr}")
    }

    #[test]
    fn clock_skew_adjusts_server_deadlines_in_both_directions() {
        let local_now = 1_700_000_000_000u64;
        // Server clock is 1 hour behind local clock -> local deadline shifts +1 hour.
        let server_behind = local_now - 3_600_000;
        let exp = server_behind + 900_000; // 15 min on server clock
        assert_eq!(
            adjust_server_deadline(exp, Some(server_behind), local_now),
            local_now + 900_000
        );
        // Server clock is 1 hour ahead of local clock -> local deadline shifts -1 hour.
        let server_ahead = local_now + 3_600_000;
        let exp_ahead = server_ahead + 900_000;
        assert_eq!(
            adjust_server_deadline(exp_ahead, Some(server_ahead), local_now),
            local_now + 900_000
        );
    }

    #[tokio::test]
    async fn concurrent_refreshes_coalesce_into_single_request_without_authorization_header() {
        let refresh_calls = Arc::new(AtomicUsize::new(0));
        let auth_header_seen = Arc::new(AtomicUsize::new(0));
        let api_version_seen = Arc::new(AtomicUsize::new(0));
        let calls_c = Arc::clone(&refresh_calls);
        let auth_c = Arc::clone(&auth_header_seen);
        let ver_c = Arc::clone(&api_version_seen);

        let base = spawn_http_mock(move |method, path, headers, body| {
            assert_eq!(method, "POST");
            assert_eq!(path, "/auth/refresh");
            if headers.iter().any(|(k, _)| k == "authorization") {
                auth_c.fetch_add(1, Ordering::SeqCst);
            }
            if headers
                .iter()
                .any(|(k, v)| k == API_VERSION_HEADER && v == "1")
            {
                ver_c.fetch_add(1, Ordering::SeqCst);
            }
            // Delay slightly so all 10 concurrent tasks hit the in-flight coalescer.
            std::thread::sleep(Duration::from_millis(60));
            let n = calls_c.fetch_add(1, Ordering::SeqCst);
            let req: serde_json::Value = serde_json::from_str(&body).unwrap();
            if n > 0 || req["refresh_token"] != "rt-1" {
                return (
                    401,
                    json!({ "code": "refresh_reused", "message": "Refresh token reused" }),
                );
            }
            let now = unix_now_ms();
            (
                200,
                json!({
                    "access_token": "at-2",
                    "access_expires_at": now + 900_000,
                    "refresh_token": "rt-2",
                    "refresh_expires_at": now + 86_400_000,
                    "server_time": now
                }),
            )
        })
        .await;

        let tls = net::tls_config();
        let session = AccountSession::seeded_for_test(
            &tls,
            base,
            "at-1".into(),
            Some(unix_now_ms() + 10_000),
            Some("rt-1".into()),
            Some(unix_now_ms()),
            AuthTiming::default(),
        );
        let rotated = Arc::new(Mutex::new(Vec::<String>::new()));
        let rot_c = Arc::clone(&rotated);
        session.set_refresh_token_sink(Arc::new(move |tok| {
            rot_c.lock().unwrap().push(tok);
        }));

        let mut handles = Vec::new();
        for _ in 0..10 {
            let s = session.clone();
            handles.push(tokio::spawn(async move { s.refresh().await }));
        }
        for h in handles {
            assert_eq!(h.await.unwrap().unwrap(), "at-2");
        }
        assert_eq!(refresh_calls.load(Ordering::SeqCst), 1);
        assert_eq!(auth_header_seen.load(Ordering::SeqCst), 0);
        assert_eq!(api_version_seen.load(Ordering::SeqCst), 1);
        assert_eq!(session.current_refresh_token().as_deref(), Some("rt-2"));
        assert_eq!(*rotated.lock().unwrap(), vec!["rt-1", "rt-2"]);
    }

    #[tokio::test]
    async fn proactive_refresh_rotates_tokens_and_retries_after_transient_503() {
        let step = Arc::new(AtomicUsize::new(0));
        let step_c = Arc::clone(&step);
        let base = spawn_http_mock(move |_method, path, _headers, body| {
            assert_eq!(path, "/auth/refresh");
            let req: serde_json::Value = serde_json::from_str(&body).unwrap();
            let n = step_c.fetch_add(1, Ordering::SeqCst);
            let now = unix_now_ms();
            match n {
                0 => {
                    assert_eq!(req["refresh_token"], "rt-1");
                    (
                        503,
                        json!({ "code": "auth_unavailable", "message": "busy" }),
                    )
                }
                1 => {
                    assert_eq!(req["refresh_token"], "rt-1");
                    (
                        200,
                        json!({
                            "access_token": "at-2",
                            "access_expires_at": now + 120,
                            "refresh_token": "rt-2",
                            "refresh_expires_at": now + 60_000,
                            "server_time": now
                        }),
                    )
                }
                _ => {
                    assert_eq!(req["refresh_token"], "rt-2");
                    (
                        200,
                        json!({
                            "access_token": "at-3",
                            "access_expires_at": now + 60_000,
                            "refresh_token": "rt-3",
                            "refresh_expires_at": now + 120_000,
                            "server_time": now
                        }),
                    )
                }
            }
        })
        .await;

        let timing = AuthTiming {
            refresh_early: Duration::from_millis(60),
            min_refresh_interval: Duration::from_millis(40),
            retry_delay: Duration::from_millis(50),
            request_timeout: Duration::from_secs(5),
        };
        let tls = net::tls_config();
        let session = AccountSession::seeded_for_test(
            &tls,
            base,
            "at-1".into(),
            Some(unix_now_ms() + 100),
            Some("rt-1".into()),
            Some(unix_now_ms()),
            timing,
        );
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_c = Arc::clone(&seen);
        session.set_refresh_token_sink(Arc::new(move |t| seen_c.lock().unwrap().push(t)));

        let _guard = session.start_proactive_refresh();
        // Wait for 503 retry -> rt-2 -> rt-3.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while session.current_access_token().as_deref() != Some("at-3")
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(session.current_access_token().as_deref(), Some("at-3"));
        assert_eq!(session.current_refresh_token().as_deref(), Some("rt-3"));
        assert_eq!(*seen.lock().unwrap(), vec!["rt-1", "rt-2", "rt-3"]);
    }

    #[tokio::test]
    async fn rest_retries_once_on_token_expired_and_surfaces_426_and_401_expiry() {
        let base = spawn_http_mock(move |_method, path, headers, body| {
            let now = unix_now_ms();
            let auth = headers
                .iter()
                .find(|(k, _)| k == "authorization")
                .map(|(_, v)| v.as_str())
                .unwrap_or("");
            match path.as_str() {
                "/protected" => {
                    if auth == "Bearer at-expired" {
                        (
                            401,
                            json!({ "code": "token_expired", "message": "expired" }),
                        )
                    } else if auth == "Bearer at-fresh" {
                        (200, json!({ "ok": true }))
                    } else {
                        (401, json!({ "code": "invalid_token", "message": "bad" }))
                    }
                }
                "/old-api" => (
                    426,
                    json!({ "code": "update_required", "message": "upgrade" }),
                ),
                "/auth/refresh" => {
                    let req: serde_json::Value = serde_json::from_str(&body).unwrap();
                    if req["refresh_token"] == "rt-ok" {
                        (
                            200,
                            json!({
                                "access_token": "at-fresh",
                                "access_expires_at": now + 900_000,
                                "refresh_token": "rt-revoked",
                                "refresh_expires_at": now + 86_400_000,
                                "server_time": now
                            }),
                        )
                    } else {
                        (
                            401,
                            json!({ "code": "session_revoked", "message": "revoked" }),
                        )
                    }
                }
                _ => (404, json!({})),
            }
        })
        .await;

        let tls = net::tls_config();
        let session = AccountSession::seeded_for_test(
            &tls,
            base,
            "at-expired".into(),
            Some(unix_now_ms() + 900_000),
            Some("rt-ok".into()),
            Some(unix_now_ms()),
            AuthTiming::default(),
        );
        let notices = Arc::new(Mutex::new(Vec::<SessionNotice>::new()));
        let notices_c = Arc::clone(&notices);
        session.set_notice_sink(Arc::new(move |n| notices_c.lock().unwrap().push(n)));

        // 401 token_expired triggers refresh + single retry -> 200 OK.
        let resp = session
            .request_json(reqwest::Method::GET, "/protected", None, |_| {})
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 200);

        // 426 surfaces UpdateRequired and fires notice.
        let err = session
            .request_json(reqwest::Method::GET, "/old-api", None, |_| {})
            .await
            .unwrap_err();
        assert!(err.is_update_required(), "{err}");

        // Refresh returning 401 clears session and fires SessionExpired.
        let err = session.refresh().await.unwrap_err();
        assert!(err.is_session_expired(), "{err}");
        assert!(!session.is_authenticated());
        let recorded = notices.lock().unwrap().clone();
        assert_eq!(recorded.len(), 2);
        assert!(matches!(recorded[0], SessionNotice::UpdateRequired(_)));
        assert!(matches!(recorded[1], SessionNotice::SessionExpired(_)));
    }

    #[tokio::test]
    async fn logout_posts_auth_logout_with_bearer_token_and_clears_tokens() {
        let saw_auth = Arc::new(Mutex::new(None::<String>));
        let saw_auth_c = Arc::clone(&saw_auth);
        let base = spawn_http_mock(move |method, path, headers, _body| {
            if method == "POST" && path == "/auth/logout" {
                let auth_header = headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
                    .map(|(_, v)| v.clone());
                *saw_auth_c.lock().unwrap() = auth_header;
                (204, json!(null))
            } else {
                (404, json!({}))
            }
        })
        .await;

        let tls = net::tls_config();
        let session = AccountSession::seeded_for_test(
            &tls,
            base,
            "at-logout-1".into(),
            Some(unix_now_ms() + 900_000),
            Some("rt-logout-1".into()),
            Some(unix_now_ms()),
            AuthTiming::default(),
        );
        assert!(session.is_authenticated());
        session.logout().await;
        assert!(!session.is_authenticated());
        assert!(session.current_access_token().is_none());
        assert!(session.current_refresh_token().is_none());
        assert_eq!(
            saw_auth.lock().unwrap().as_deref(),
            Some("Bearer at-logout-1")
        );
    }

    #[tokio::test]
    async fn logout_times_out_within_budget_and_still_clears_tokens() {
        // Accepts TCP connections and never replies.
        let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = silent.local_addr().unwrap();
        let _accept = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = silent.accept().await {
                held.push(stream);
            }
        });

        let tls = net::tls_config();
        let session = AccountSession::seeded_for_test(
            &tls,
            format!("http://{addr}"),
            "at-hung".into(),
            Some(unix_now_ms() + 900_000),
            Some("rt-hung".into()),
            Some(unix_now_ms()),
            AuthTiming::default(),
        );
        let started = std::time::Instant::now();
        session
            .logout_with_timeout(Duration::from_millis(200))
            .await;
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "logout exceeded timeout budget: {:?}",
            started.elapsed()
        );
        assert!(!session.is_authenticated());
        assert!(session.current_access_token().is_none());
        assert!(session.current_refresh_token().is_none());
    }
}
