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
    fmt, io,
    pin::{Pin, pin},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    task::{Context, Poll, ready},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use bytes::Bytes;
use futures_util::Stream;
use http_body::{Body as HttpBody, Frame, SizeHint};
use pylon_voice_signal::events::{
    self, API_VERSION, API_VERSION_HEADER, Client, Login, LoginRequest, RecoveryRequest,
    RefreshRequest, RefreshResponse, RegisterRequest, ServerInfo,
};
use tokio::{
    sync::{broadcast, watch},
    time::Instant,
};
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

/// How long an upload or a download may stand still: no more of the body asked for, no more of it
/// come, no answer. It may take as long as it needs otherwise, which `AUTH_REQUEST_TIMEOUT` would
/// not let a large file.
pub const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(60);

/// How long the answer to an upload may take once all of its body was handed on: the end of it may
/// still be on its way through a slow line, and the server stores it before it answers.
pub const UPLOAD_ANSWER_TIMEOUT: Duration = Duration::from_secs(300);

/// How long asking whether a token is still taken may last, when an upload was cut off.
const TOKEN_CHECK_TIMEOUT: Duration = Duration::from_secs(5);

/// The most of an upload's body handed on at a time.
pub const MAX_BODY_CHUNK: usize = 64 * 1024;

/// The bytes of an upload, read as they are sent. An error in it fails the request.
pub type BodyStream = Pin<Box<dyn Stream<Item = io::Result<Bytes>> + Send>>;

/// Begins an upload's body from its start. Asked once more when the request is sent a second time,
/// so that nothing sent has to be kept.
pub type BodyFactory = Arc<dyn Fn() -> BodyStream + Send + Sync>;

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

/// Callback invoked whenever a refresh token is obtained or rotated (e.g. supervisor pipe). It must
/// neither clear nor refresh the session: a rotation holds both off until it returns.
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

/// The refresh under way. Dropping it makes room for the next one and tells whoever waits how it
/// went, both at once, so that nobody begins to wait for an answer already given.
struct RunningRefresh {
    slot: InFlightRefresh,
    waiting: broadcast::Sender<Result<String, AuthError>>,
    /// `None` when it was cut off.
    outcome: Option<Result<String, AuthError>>,
}

impl Drop for RunningRefresh {
    fn drop(&mut self) {
        let mut slot = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        *slot = None;
        if let Some(outcome) = self.outcome.take() {
            let _ = self.waiting.send(outcome);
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
    /// No refresh begins any more. Set with `in_flight` held.
    ending: AtomicBool,
    refresh_sink: Mutex<Option<RefreshTokenSink>>,
    notice_sink: Mutex<Option<SessionNoticeSink>>,
    /// The server's clock minus ours, as its last answer that told the time had it.
    clock_offset_ms: Mutex<Option<i64>>,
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

fn clock_offset(server_time_ms: Option<u64>, local_now_ms: u64) -> Option<i64> {
    let ahead = i128::from(server_time_ms?) - i128::from(local_now_ms);
    i64::try_from(ahead).ok()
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
                ending: AtomicBool::new(false),
                refresh_sink: Mutex::new(None),
                notice_sink: Mutex::new(None),
                clock_offset_ms: Mutex::new(clock_offset(login.server_time, now)),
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
        Self::resume_at_base(tls, api_base, refresh_token, timing, None).await
    }

    /// `from_refresh_token_at_base` with the sink set from the start: the token that takes
    /// `refresh_token`'s place reaches it also when the caller is gone before the server has
    /// answered, and has no session to set a sink on.
    pub(crate) async fn resume_at_base(
        tls: &rustls::ClientConfig,
        api_base: String,
        refresh_token: String,
        timing: AuthTiming,
        sink: Option<RefreshTokenSink>,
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
                ending: AtomicBool::new(false),
                refresh_sink: Mutex::new(sink),
                notice_sink: Mutex::new(None),
                clock_offset_ms: Mutex::new(None),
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
                ending: AtomicBool::new(false),
                refresh_sink: Mutex::new(None),
                notice_sink: Mutex::new(None),
                clock_offset_ms: Mutex::new(clock_offset(server_time_ms, now)),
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

    /// The server's time minus this machine's, in milliseconds: positive when the server is ahead.
    /// Taken when an answer to a login or a refresh comes, so it is behind by as long as that was on
    /// its way. `None` until the server has told its time.
    pub fn server_clock_offset_ms(&self) -> Option<i64> {
        *self
            .inner
            .clock_offset_ms
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Clears the in-memory tokens (e.g. on logout or revocation). A refresh still out then changes
    /// nothing any more when it is answered, and its token goes to no sink.
    pub fn clear(&self) {
        // A refresh keeps its new tokens with this held: wholly before, or not at all.
        let _refresh = self
            .inner
            .in_flight
            .lock()
            .unwrap_or_else(|e| e.into_inner());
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
    ///
    /// The request belongs to no caller: once it is sent the server may have rotated the token, so
    /// it runs to its end and keeps the new one also when everybody who waited is gone.
    pub async fn refresh(&self) -> Result<String, AuthError> {
        let mut answer = {
            let mut slot = self
                .inner
                .in_flight
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            match slot.as_ref() {
                Some(running) => running.subscribe(),
                None if self.inner.ending.load(Ordering::Acquire) => {
                    return Err(AuthError::Transient("the session is ending".into()));
                }
                None => {
                    let (waiting, answer) = broadcast::channel(1);
                    *slot = Some(waiting.clone());
                    let session = self.clone();
                    let mut running = RunningRefresh {
                        slot: Arc::clone(&self.inner.in_flight),
                        waiting,
                        outcome: None,
                    };
                    tokio::spawn(async move {
                        running.outcome = Some(session.do_refresh().await);
                        drop(running);
                    });
                    answer
                }
            }
        };
        match answer.recv().await {
            Ok(result) => result,
            Err(_) => self
                .current_access_token()
                .ok_or_else(|| AuthError::SessionExpired("Refresh cancelled".into())),
        }
    }

    /// For the end of the program, which takes a refresh still out along with it: waits until that
    /// is answered and the sink has the new token, `within` at most, and not at all when none is
    /// out. None begins after this call, since nobody would wait for that one.
    pub(crate) async fn finish_refresh(&self, within: Duration) {
        let running = {
            let slot = self
                .inner
                .in_flight
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            self.inner.ending.store(true, Ordering::Release);
            slot.as_ref().map(broadcast::Sender::subscribe)
        };
        if let Some(mut answer) = running
            && tokio::time::timeout(within, answer.recv()).await.is_err()
        {
            warn!(?within, "a token refresh is given up: it was not answered");
        }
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
            if self.inner.generation.load(Ordering::Acquire) == generation {
                self.notify(SessionNotice::UpdateRequired(msg.clone()));
            }
            return Err(AuthError::UpdateRequired(msg));
        }
        if status.as_u16() == 401 || status.as_u16() == 403 {
            let (code, msg) = read_error_code_and_message(response).await;
            let detail = if msg.is_empty() {
                format!("Refresh failed (HTTP {status} {code})")
            } else {
                format!("{code}: {msg}")
            };
            if self.inner.generation.load(Ordering::Acquire) == generation {
                self.clear();
                self.notify(SessionNotice::SessionExpired(detail.clone()));
            }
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
        // Held until the sink has the token, so that a sign-out comes before all of this or after.
        let _refresh = self
            .inner
            .in_flight
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if self.inner.generation.load(Ordering::Acquire) != generation {
            return self
                .current_access_token()
                .ok_or_else(|| AuthError::SessionExpired("Not authenticated".into()));
        }
        {
            let mut guard = self.inner.tokens.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(pair);
            self.inner.generation.fetch_add(1, Ordering::AcqRel);
        }
        if let Some(offset) = clock_offset(refreshed.server_time, now) {
            *self
                .inner
                .clock_offset_ms
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(offset);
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
            on_response(response.status());
            if let Some(response) = self.settle(path, response, attempt == 0, None).await? {
                return Ok(response);
            }
        }
        unreachable!("loop executes at most twice")
    }

    /// What every authenticated request does with its answer. `None`: the token had expired and is
    /// renewed, so the request is to be sent again, which `may_retry` allows. `upload` is the token
    /// an upload was sent with: of its answer only the status may have come through.
    async fn settle(
        &self,
        path: &str,
        response: reqwest::Response,
        may_retry: bool,
        upload: Option<&str>,
    ) -> Result<Option<reqwest::Response>, AuthError> {
        let status = response.status();
        // A streamed request has no limit in time of its own, and what a refusal says needs one.
        let limit = self.inner.timing.request_timeout;
        if status.as_u16() == 426 {
            let default = "Update required";
            let msg = tokio::time::timeout(limit, read_error_message(response, default))
                .await
                .unwrap_or_else(|_| default.into());
            self.notify(SessionNotice::UpdateRequired(msg.clone()));
            return Err(AuthError::UpdateRequired(msg));
        }
        if status.as_u16() == 401 && may_retry {
            let read = match tokio::time::timeout(limit, response.bytes()).await {
                Ok(read) => read.ok(),
                Err(_) => None,
            };
            let parsed: serde_json::Value = read
                .as_ref()
                .and_then(|bytes| serde_json::from_slice(bytes).ok())
                .unwrap_or_default();
            let code = parsed["code"].as_str().unwrap_or("");
            let unread_refusal = match upload {
                Some(token) if read.is_none() => self.is_refused(token).await,
                _ => false,
            };
            if code == "token_expired" || unread_refusal {
                debug!(path, "REST 401 token_expired; refreshing and retrying once");
                self.refresh().await?;
                return Ok(None);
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
        Ok(Some(response))
    }

    /// `request_json` for a body that is read as it is sent, of `content_length` bytes: a file is
    /// never in memory whole. `body` is called for each time the request is sent, so once more
    /// after a `401 token_expired`. The request fails when a body ends before `content_length`
    /// bytes or a chunk runs past them, when it stands still for `STREAM_IDLE_TIMEOUT`, and when
    /// its answer takes longer than `UPLOAD_ANSWER_TIMEOUT`; it has no other limit in time.
    ///
    /// A server that refuses a token does so by the head alone and closes, and the reset that this
    /// makes of a connection still being written to can take the refusal with it. So a token known
    /// to have run out is renewed before anything is sent; and when the connection ends without an
    /// answer before the whole body was handed on, the server is asked about the token, and if it
    /// refuses it the request is sent again as after a `401`. A body handed on whole may have
    /// arrived, and what it asks for be done: that is never sent again without an answer.
    pub async fn request_streamed(
        &self,
        method: reqwest::Method,
        path: &str,
        content_type: &str,
        content_length: u64,
        body: BodyFactory,
    ) -> Result<reqwest::Response, AuthError> {
        self.request_streamed_within(
            (STREAM_IDLE_TIMEOUT, UPLOAD_ANSWER_TIMEOUT),
            method,
            path,
            content_type,
            content_length,
            body,
        )
        .await
    }

    async fn request_streamed_within(
        &self,
        (idle, answer): (Duration, Duration),
        method: reqwest::Method,
        path: &str,
        content_type: &str,
        content_length: u64,
        body: BodyFactory,
    ) -> Result<reqwest::Response, AuthError> {
        if self.has_run_out() {
            self.refresh().await?;
        }
        for attempt in 0..2 {
            let token = self.token()?;
            let progress = Arc::new(Progress::new());
            let sending = self
                .untimed(&method, path, &token)
                .header(reqwest::header::CONTENT_TYPE, content_type)
                .body(reqwest::Body::wrap(StreamedBody {
                    stream: Mutex::new(body()),
                    chunk: Bytes::new(),
                    left: content_length,
                    progress: Arc::clone(&progress),
                }))
                .send();
            let mut sending = pin!(sending);
            let sent = loop {
                let still = if progress.whole() { answer } else { idle };
                let until = progress.last() + still;
                tokio::select! {
                    sent = &mut sending => break sent,
                    () = tokio::time::sleep_until(until) => {
                        if until <= Instant::now() && progress.last() + still == until {
                            return Err(AuthError::Transient(format!(
                                "{method} {path}: stood still for {still:?}"
                            )));
                        }
                    }
                }
            };
            let response = match sent {
                Ok(response) => response,
                Err(error) => {
                    if let Some(why) = progress.failed() {
                        let why = format!("{method} {path}: the body: {why}");
                        return Err(AuthError::Protocol(why));
                    }
                    let cut_off = !error.is_connect() && !progress.whole();
                    if attempt == 0 && cut_off && self.is_refused(&token).await {
                        debug!(
                            path,
                            "an upload was cut off for its token; sending it again"
                        );
                        // Somebody else may have renewed it since.
                        if self.token()? == token {
                            self.refresh().await?;
                        }
                        continue;
                    }
                    return Err(AuthError::Transient(format!("{method} {path}: {error}")));
                }
            };
            net::refuse_redirect(path, &response).map_err(AuthError::Redirect)?;
            if let Some(response) = self
                .settle(path, response, attempt == 0, Some(&token))
                .await?
            {
                return Ok(response);
            }
        }
        unreachable!("loop executes at most twice")
    }

    /// `request_json` without a body, for an answer to read as it comes, with `next_chunk`. The
    /// answer has to begin within the time every other request has; reading it has no limit but
    /// `next_chunk`'s.
    pub async fn request_stream(
        &self,
        method: reqwest::Method,
        path: &str,
    ) -> Result<reqwest::Response, AuthError> {
        let begin = self.inner.timing.request_timeout;
        for attempt in 0..2 {
            let response =
                tokio::time::timeout(begin, self.untimed(&method, path, &self.token()?).send())
                    .await
                    .map_err(|_| {
                        AuthError::Transient(format!("{method} {path}: no answer within {begin:?}"))
                    })?
                    .map_err(|error| AuthError::Transient(format!("{method} {path}: {error}")))?;
            net::refuse_redirect(path, &response).map_err(AuthError::Redirect)?;
            if let Some(response) = self.settle(path, response, attempt == 0, None).await? {
                return Ok(response);
            }
        }
        unreachable!("loop executes at most twice")
    }

    /// An authenticated request without the limit in time the others have.
    fn untimed(
        &self,
        method: &reqwest::Method,
        path: &str,
        token: &str,
    ) -> reqwest::RequestBuilder {
        self.inner
            .http
            .request(method.clone(), format!("{}{path}", self.inner.api_base))
            .timeout(Duration::MAX)
            .header(API_VERSION_HEADER, API_VERSION.to_string())
            .header(reqwest::header::AUTHORIZATION, format!("Bearer {token}"))
    }

    fn token(&self) -> Result<String, AuthError> {
        self.current_access_token()
            .ok_or_else(|| AuthError::SessionExpired("Not authenticated".into()))
    }

    /// Whether the access token is past its deadline and can be renewed.
    fn has_run_out(&self) -> bool {
        let guard = self.inner.tokens.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().is_some_and(|pair| {
            pair.refresh_token.is_some()
                && pair
                    .access_expires_at_ms
                    .is_some_and(|expires_at| expires_at <= unix_now_ms())
        })
    }

    /// Whether the server refuses `token` as expired, by its answer to a small request that every
    /// account may make. Without an answer it does not count as refused.
    async fn is_refused(&self, token: &str) -> bool {
        let ask = async {
            let response = self
                .untimed(&reqwest::Method::GET, "/auth/sessions", token)
                .send()
                .await
                .ok()?;
            (response.status().as_u16() == 401).then_some(())?;
            Some(read_error_code_and_message(response).await.0)
        };
        let code = tokio::time::timeout(TOKEN_CHECK_TIMEOUT, ask).await;
        matches!(code, Ok(Some(code)) if code == "token_expired")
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

/// The next bytes of an answer that is read as it comes, `None` at its end. An error when none come
/// for `STREAM_IDLE_TIMEOUT`.
pub async fn next_chunk(response: &mut reqwest::Response) -> Result<Option<Bytes>, AuthError> {
    next_chunk_within(response, STREAM_IDLE_TIMEOUT).await
}

async fn next_chunk_within(
    response: &mut reqwest::Response,
    idle: Duration,
) -> Result<Option<Bytes>, AuthError> {
    tokio::time::timeout(idle, response.chunk())
        .await
        .map_err(|_| AuthError::Transient(format!("nothing more came for {} s", idle.as_secs())))?
        .map_err(|error| AuthError::Transient(format!("reading an answer: {error}")))
}

/// How far an upload has come.
struct Progress {
    /// When more of the body was last asked for or handed on.
    last: Mutex<Instant>,
    /// Whether all of the body was handed on.
    whole: AtomicBool,
    /// Why the body could not be read.
    failed: Mutex<Option<String>>,
}

impl Progress {
    fn new() -> Self {
        Self {
            last: Mutex::new(Instant::now()),
            whole: AtomicBool::new(false),
            failed: Mutex::new(None),
        }
    }

    fn moved(&self) {
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
    }

    fn last(&self) -> Instant {
        *self.last.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn whole(&self) -> bool {
        self.whole.load(Ordering::Acquire)
    }

    fn failed(&self) -> Option<String> {
        self.failed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

/// A `BodyStream` as the request's body: `left` bytes, in chunks of at most `MAX_BODY_CHUNK`. The
/// next is asked for only once the connection takes more.
struct StreamedBody {
    /// Never locked: it makes the body `Sync`, which `reqwest` asks for.
    stream: Mutex<BodyStream>,
    /// What is left of a chunk that was longer than what is handed on at a time.
    chunk: Bytes,
    left: u64,
    progress: Arc<Progress>,
}

impl StreamedBody {
    fn fail(&self, why: io::Error) -> io::Error {
        *self
            .progress
            .failed
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(why.to_string());
        why
    }
}

impl HttpBody for StreamedBody {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
        let this = self.get_mut();
        this.progress.moved();
        while this.chunk.is_empty() {
            let stream = this.stream.get_mut().unwrap_or_else(|e| e.into_inner());
            match ready!(stream.as_mut().poll_next(cx)) {
                Some(Ok(chunk)) if chunk.len() as u64 > this.left => {
                    let why = io::Error::other("it is longer than it was said to be");
                    return Poll::Ready(Some(Err(this.fail(why))));
                }
                Some(Ok(chunk)) => this.chunk = chunk,
                Some(Err(why)) => return Poll::Ready(Some(Err(this.fail(why)))),
                None if this.left > 0 => {
                    let why = io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "it is shorter than it was said to be",
                    );
                    return Poll::Ready(Some(Err(this.fail(why))));
                }
                None => return Poll::Ready(None),
            }
        }
        let next = this.chunk.split_to(this.chunk.len().min(MAX_BODY_CHUNK));
        this.left -= next.len() as u64;
        this.progress.whole.store(this.left == 0, Ordering::Release);
        Poll::Ready(Some(Ok(Frame::data(next))))
    }

    fn is_end_stream(&self) -> bool {
        self.left == 0
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.left)
    }
}

/// `GET /server` without an account, answered within `timeout`: whether there is a server at
/// `host`, its name, and what it asks of who registers. `api_base` takes the place of the host's
/// own, for tests.
pub async fn probe_server(
    tls: &rustls::ClientConfig,
    host: &str,
    api_base: Option<&str>,
    timeout: Duration,
) -> Result<ServerInfo, AuthError> {
    let http = net::http_client(tls, timeout).map_err(AuthError::Protocol)?;
    let base = api_base.map_or_else(|| events::api_base(host), str::to_string);
    let request = http.get(format!("{}/server", base.trim_end_matches('/')));
    without_account("server", request).await
}

/// Makes an account (`POST /auth/register`) and signs it in. The answer's refresh token starts a
/// session with `AccountSession::from_refresh_token`.
pub async fn register_at(
    tls: &rustls::ClientConfig,
    base: &str,
    request: &RegisterRequest<'_>,
) -> Result<Login, AuthError> {
    let http = net::http_client(tls, AUTH_REQUEST_TIMEOUT).map_err(AuthError::Protocol)?;
    let url = format!("{}/auth/register", base.trim_end_matches('/'));
    without_account("register", http.post(url).json(request)).await
}

/// Sets a new password with a reset code (`POST /auth/recovery`) and signs in, as `register_at`
/// does.
pub async fn recover_at(
    tls: &rustls::ClientConfig,
    base: &str,
    request: &RecoveryRequest<'_>,
) -> Result<Login, AuthError> {
    let http = net::http_client(tls, AUTH_REQUEST_TIMEOUT).map_err(AuthError::Protocol)?;
    let url = format!("{}/auth/recovery", base.trim_end_matches('/'));
    without_account("recovery", http.post(url).json(request)).await
}

/// Sends a request that carries no token, and reads its answer with the errors a login has.
async fn without_account<T: serde::de::DeserializeOwned>(
    what: &str,
    request: reqwest::RequestBuilder,
) -> Result<T, AuthError> {
    let response = request
        .header(API_VERSION_HEADER, API_VERSION.to_string())
        .send()
        .await
        .map_err(|error| AuthError::Transient(format!("{what} request: {error}")))?;
    net::refuse_redirect(what, &response).map_err(AuthError::Redirect)?;
    let status = response.status();
    if status.as_u16() == 426 {
        let msg = read_error_message(response, "Update required").await;
        return Err(AuthError::UpdateRequired(msg));
    }
    if !status.is_success() {
        let (code, message) = read_error_code_and_message(response).await;
        if status.is_server_error() {
            return Err(AuthError::Transient(format!(
                "{what} server error: HTTP {status} {code}: {message}"
            )));
        }
        return Err(AuthError::Refused {
            status: status.as_u16(),
            code,
            message,
        });
    }
    response
        .json::<T>()
        .await
        .map_err(|error| AuthError::Protocol(format!("{what} answer: {error}")))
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

    fn refreshed() -> serde_json::Value {
        let now = unix_now_ms();
        json!({
            "access_token": "at-2",
            "access_expires_at": now + 900_000,
            "refresh_token": "rt-2",
            "refresh_expires_at": now + 86_400_000,
            "server_time": now
        })
    }

    /// Requests whose body, or whose answer, is not in memory whole.
    mod streams {
        use futures_util::stream;

        use super::*;

        fn session(base: String) -> AccountSession {
            AccountSession::seeded_for_test(
                &net::tls_config(),
                base,
                "at-1".into(),
                Some(unix_now_ms() + 900_000),
                Some("rt-1".into()),
                Some(unix_now_ms()),
                AuthTiming::default(),
            )
        }

        fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
            headers
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
        }

        fn chunks(chunks: &'static [&'static str]) -> BodyFactory {
            Arc::new(move || {
                Box::pin(stream::iter(
                    chunks
                        .iter()
                        .map(|chunk| Ok(Bytes::from_static(chunk.as_bytes()))),
                ))
            })
        }

        /// A chunk that counts itself out when nobody holds it any more.
        struct Counted {
            bytes: Vec<u8>,
            live: Arc<AtomicUsize>,
        }

        impl AsRef<[u8]> for Counted {
            fn as_ref(&self) -> &[u8] {
                &self.bytes
            }
        }

        impl Drop for Counted {
            fn drop(&mut self) {
                self.live.fetch_sub(self.bytes.len(), Ordering::SeqCst);
            }
        }

        #[tokio::test]
        async fn an_upload_refused_for_an_expired_token_is_sent_again_whole_from_a_new_body() {
            let seen = Arc::new(Mutex::new(Vec::new()));
            let seen_by = Arc::clone(&seen);
            let base = spawn_http_mock(move |method, path, headers, body| {
                if path == "/auth/refresh" {
                    return (200, refreshed());
                }
                let token = header(&headers, "authorization").unwrap().to_string();
                let answer = match token.as_str() {
                    "Bearer at-1" => (401, json!({ "code": "token_expired" })),
                    _ => (200, json!({ "id": "7" })),
                };
                seen_by
                    .lock()
                    .unwrap()
                    .push((method, path, headers, token, body));
                answer
            })
            .await;
            let begun = Arc::new(AtomicUsize::new(0));
            let begun_by = Arc::clone(&begun);
            let parts = chunks(&["--b\r\n", "", "one", "two", "\r\n--b--"]);
            let response = session(base)
                .request_streamed(
                    reqwest::Method::POST,
                    "/channels/1/messages",
                    "multipart/form-data; boundary=b",
                    18,
                    Arc::new(move || {
                        begun_by.fetch_add(1, Ordering::SeqCst);
                        parts()
                    }),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), 200);
            assert_eq!(begun.load(Ordering::SeqCst), 2);
            let seen = seen.lock().unwrap();
            assert_eq!(seen.len(), 2);
            for (method, path, headers, _, body) in seen.iter() {
                assert_eq!(
                    (method.as_str(), path.as_str()),
                    ("POST", "/channels/1/messages")
                );
                assert_eq!(
                    header(headers, "content-type"),
                    Some("multipart/form-data; boundary=b")
                );
                assert_eq!(header(headers, "content-length"), Some("18"));
                assert_eq!(header(headers, "transfer-encoding"), None);
                assert_eq!(header(headers, API_VERSION_HEADER), Some("1"));
                assert_eq!(body, "--b\r\nonetwo\r\n--b--");
            }
            assert_eq!((&*seen[0].3, &*seen[1].3), ("Bearer at-1", "Bearer at-2"));
        }

        #[tokio::test]
        async fn a_second_refusal_of_an_upload_is_the_callers_to_read() {
            let base = spawn_http_mock(|_, path, _, _| match path.as_str() {
                "/auth/refresh" => (200, refreshed()),
                _ => (401, json!({ "code": "token_expired" })),
            })
            .await;
            let response = session(base)
                .request_streamed(
                    reqwest::Method::POST,
                    "/x",
                    "text/plain",
                    3,
                    chunks(&["abc"]),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), 401);
        }

        #[tokio::test]
        async fn an_upload_of_20_mib_never_has_1_mib_of_its_body_in_memory() {
            const WHOLE: usize = 20 * 1024 * 1024;
            // More than is handed on at a time, so that it is cut.
            const READ: usize = 100_000;
            let got = Arc::new(AtomicUsize::new(0));
            let got_by = Arc::clone(&got);
            let base = spawn_http_mock(move |_, _, _, body| {
                assert!(
                    body.bytes()
                        .enumerate()
                        .all(|(at, b)| b == b'a' + (at / READ % 26) as u8)
                );
                got_by.store(body.len(), Ordering::SeqCst);
                (200, json!({}))
            })
            .await;
            let live = Arc::new(AtomicUsize::new(0));
            let most = Arc::new(AtomicUsize::new(0));
            let (live_by, most_by) = (Arc::clone(&live), Arc::clone(&most));
            let body: BodyFactory = Arc::new(move || {
                let (live, most) = (Arc::clone(&live_by), Arc::clone(&most_by));
                Box::pin(stream::iter((0..WHOLE).step_by(READ).map(move |from| {
                    let bytes = vec![b'a' + (from / READ % 26) as u8; READ.min(WHOLE - from)];
                    let now = live.fetch_add(bytes.len(), Ordering::SeqCst) + bytes.len();
                    most.fetch_max(now, Ordering::SeqCst);
                    Ok(Bytes::from_owner(Counted {
                        bytes,
                        live: Arc::clone(&live),
                    }))
                })))
            });
            let response = session(base)
                .request_streamed(
                    reqwest::Method::POST,
                    "/x",
                    "application/octet-stream",
                    WHOLE as u64,
                    body,
                )
                .await
                .unwrap();
            assert_eq!(response.status(), 200);
            assert_eq!(got.load(Ordering::SeqCst), WHOLE);
            let most = most.load(Ordering::SeqCst);
            println!("at most {most} bytes of the body at a time");
            assert!(most < 1024 * 1024, "{most}");
            assert_eq!(live.load(Ordering::SeqCst), 0);
        }

        #[tokio::test]
        async fn the_body_is_handed_on_in_chunks_of_at_most_64_kib() {
            let bytes = Bytes::from(vec![7u8; 3 * MAX_BODY_CHUNK + 5]);
            let whole = bytes.clone();
            let mut body = Box::pin(StreamedBody {
                stream: Mutex::new(Box::pin(stream::iter([Ok(bytes)]))),
                chunk: Bytes::new(),
                left: whole.len() as u64,
                progress: Arc::new(Progress::new()),
            });
            let mut sizes = Vec::new();
            while let Some(frame) = std::future::poll_fn(|cx| body.as_mut().poll_frame(cx)).await {
                sizes.push(frame.unwrap().into_data().unwrap().len());
            }
            assert_eq!(sizes, [MAX_BODY_CHUNK, MAX_BODY_CHUNK, MAX_BODY_CHUNK, 5]);
            assert!(body.is_end_stream() && body.progress.whole());
        }

        #[tokio::test]
        async fn an_upload_whose_body_fails_or_has_another_length_says_so_and_is_not_repeated() {
            let base = spawn_http_mock(|_, _, _, _| (200, json!({}))).await;
            let session = session(base);
            let send = |length: u64, body: BodyFactory| {
                session.request_streamed(reqwest::Method::POST, "/x", "text/plain", length, body)
            };
            assert_eq!(
                send(9, chunks(&["abc"])).await.unwrap_err(),
                AuthError::Protocol(
                    "POST /x: the body: it is shorter than it was said to be".into()
                )
            );
            assert_eq!(
                send(4, chunks(&["abc", "def"])).await.unwrap_err(),
                AuthError::Protocol(
                    "POST /x: the body: it is longer than it was said to be".into()
                )
            );
            let begun = Arc::new(AtomicUsize::new(0));
            let begun_by = Arc::clone(&begun);
            let unreadable: BodyFactory = Arc::new(move || {
                begun_by.fetch_add(1, Ordering::SeqCst);
                Box::pin(stream::iter([Err(io::Error::other("no such file"))]))
            });
            assert_eq!(
                send(4, unreadable).await.unwrap_err(),
                AuthError::Protocol("POST /x: the body: no such file".into())
            );
            assert_eq!(begun.load(Ordering::SeqCst), 1);
        }

        #[tokio::test]
        async fn an_upload_that_stands_still_is_given_up_and_one_that_moves_is_not() {
            let base = spawn_http_mock(|_, _, _, _| (200, json!({}))).await;
            let session = session(base);
            let idle = Duration::from_millis(400);
            let send = |body: BodyFactory| {
                session.request_streamed_within(
                    (idle, idle),
                    reqwest::Method::POST,
                    "/x",
                    "text/plain",
                    6,
                    body,
                )
            };
            // Longer in all than it may stand still.
            let slow: BodyFactory = Arc::new(|| {
                Box::pin(stream::unfold(0, |sent| async move {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    (sent < 6).then(|| (Ok(Bytes::from_static(b"x")), sent + 1))
                }))
            });
            assert_eq!(send(slow).await.unwrap().status(), 200);
            let stuck: BodyFactory = Arc::new(|| Box::pin(stream::pending()));
            assert_eq!(
                send(stuck).await.unwrap_err(),
                AuthError::Transient("POST /x: stood still for 400ms".into())
            );
        }

        #[tokio::test]
        async fn an_upload_is_not_led_to_another_address_and_426_is_told_to_the_session() {
            let base = spawn_http_mock(|_, path, _, _| match path.as_str() {
                "/moved" => (302, json!({})),
                _ => (426, json!({ "message": "too old" })),
            })
            .await;
            let session = session(base);
            let notices = Arc::new(Mutex::new(Vec::new()));
            let notices_by = Arc::clone(&notices);
            session.set_notice_sink(Arc::new(move |n| notices_by.lock().unwrap().push(n)));
            let send = |path: &'static str| {
                session.request_streamed(
                    reqwest::Method::POST,
                    path,
                    "text/plain",
                    3,
                    chunks(&["abc"]),
                )
            };
            assert!(matches!(send("/moved").await, Err(AuthError::Redirect(_))));
            assert!(matches!(
                session.request_stream(reqwest::Method::GET, "/moved").await,
                Err(AuthError::Redirect(_))
            ));
            let old = AuthError::UpdateRequired("too old".into());
            assert_eq!(send("/old").await.unwrap_err(), old);
            assert_eq!(
                session
                    .request_stream(reqwest::Method::GET, "/old")
                    .await
                    .unwrap_err(),
                old
            );
            assert_eq!(
                *notices.lock().unwrap(),
                [
                    SessionNotice::UpdateRequired("too old".into()),
                    SessionNotice::UpdateRequired("too old".into())
                ]
            );
        }

        /// Answers with `parts`, `apart` from each other, and leaves the connection open.
        async fn spawn_slow_file(
            parts: usize,
            apart: Duration,
        ) -> (String, Arc<Mutex<Vec<String>>>) {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let asked = Arc::new(Mutex::new(Vec::new()));
            let asked_by = Arc::clone(&asked);
            tokio::spawn(async move {
                let mut held = Vec::new();
                loop {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    let mut head = Vec::new();
                    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                        head.push(stream.read_u8().await.unwrap());
                    }
                    let head = String::from_utf8(head).unwrap().to_ascii_lowercase();
                    asked_by.lock().unwrap().push(head.clone());
                    let json = |status: &str, body: String| {
                        let length = body.len();
                        format!(
                            "HTTP/1.1 {status}\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n{body}"
                        )
                    };
                    let whole = if head.starts_with("post /auth/refresh") {
                        json("200 OK", refreshed().to_string())
                    } else if head.contains("bearer at-1") {
                        json("401 Unauthorized", r#"{"code":"token_expired"}"#.into())
                    } else {
                        "HTTP/1.1 200 OK\r\ncontent-length: 40\r\n\r\n".into()
                    };
                    stream.write_all(whole.as_bytes()).await.unwrap();
                    if whole.contains("content-length: 40") {
                        for _ in 0..parts {
                            tokio::time::sleep(apart).await;
                            stream.write_all(b"0123456789").await.unwrap();
                        }
                    }
                    held.push(stream);
                }
            });
            (base, asked)
        }

        #[tokio::test]
        async fn a_download_is_asked_for_again_after_an_expired_token_and_read_as_it_comes() {
            let (base, asked) = spawn_slow_file(4, Duration::from_millis(150)).await;
            let session = AccountSession::seeded_for_test(
                &net::tls_config(),
                base,
                "at-1".into(),
                Some(unix_now_ms() + 900_000),
                Some("rt-1".into()),
                Some(unix_now_ms()),
                // Less than the whole answer takes: only its beginning has to come within it.
                AuthTiming {
                    request_timeout: Duration::from_millis(400),
                    ..AuthTiming::default()
                },
            );
            let mut response = session
                .request_stream(reqwest::Method::GET, "/files/a.bin")
                .await
                .unwrap();
            assert_eq!(response.content_length(), Some(40));
            let mut chunks = Vec::new();
            while let Some(chunk) = next_chunk(&mut response).await.unwrap() {
                chunks.push(chunk);
            }
            assert!(chunks.len() > 1, "{chunks:?}");
            assert_eq!(chunks.concat(), b"0123456789".repeat(4));
            let asked = asked.lock().unwrap();
            assert_eq!(asked.len(), 3);
            assert!(asked[0].contains("authorization: bearer at-1"));
            assert!(asked[1].starts_with("post /auth/refresh"));
            assert!(asked[2].contains("authorization: bearer at-2"));
            assert!(asked[2].contains("pylon-api-version: 1"));
        }

        #[tokio::test]
        async fn a_download_that_stops_coming_is_an_error_and_not_the_files_end() {
            let (base, _asked) = spawn_slow_file(1, Duration::ZERO).await;
            let session = session(base);
            let mut response = session
                .request_stream(reqwest::Method::GET, "/files/a.bin")
                .await
                .unwrap();
            let idle = Duration::from_millis(300);
            let first = next_chunk_within(&mut response, idle).await.unwrap();
            assert_eq!(first.as_deref(), Some(&b"0123456789"[..]));
            assert!(matches!(
                next_chunk_within(&mut response, idle).await,
                Err(AuthError::Transient(_))
            ));
        }

        /// A server that refuses an upload by its head alone does not read the rest of it.
        #[tokio::test]
        async fn an_upload_refused_before_its_body_was_read_is_sent_again_too() {
            const LENGTH: usize = 8 * 1024 * 1024;
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            tokio::spawn(async move {
                loop {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    tokio::spawn(async move {
                        let mut head = Vec::new();
                        while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                            head.push(stream.read_u8().await.unwrap());
                        }
                        let head = String::from_utf8(head).unwrap().to_ascii_lowercase();
                        let (status, body) = if head.starts_with("post /auth/refresh") {
                            // Closed over unread bytes a connection is reset, and the answer can be
                            // lost with it. Only the upload below is to meet that.
                            let length = head
                                .lines()
                                .find_map(|line| line.strip_prefix("content-length: "))
                                .unwrap()
                                .parse()
                                .unwrap();
                            stream.read_exact(&mut vec![0; length]).await.unwrap();
                            ("200 OK", refreshed().to_string())
                        } else if head.contains("bearer at-1") {
                            (
                                "401 Unauthorized",
                                json!({ "code": "token_expired" }).to_string(),
                            )
                        } else {
                            let mut body = vec![0; LENGTH];
                            stream.read_exact(&mut body).await.unwrap();
                            assert!(body.iter().all(|b| *b == 3));
                            ("200 OK", "{}".to_string())
                        };
                        let answer = format!(
                            "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        stream.write_all(answer.as_bytes()).await.unwrap();
                    });
                }
            });
            let body: BodyFactory = Arc::new(|| {
                Box::pin(stream::iter(
                    (0..LENGTH / 65_536).map(|_| Ok(Bytes::from_static(&[3; 65_536]))),
                ))
            });
            let response = session(base)
                .request_streamed(
                    reqwest::Method::POST,
                    "/x",
                    "application/octet-stream",
                    LENGTH as u64,
                    body,
                )
                .await
                .unwrap();
            assert_eq!(response.status(), 200);
        }
    }

    /// Requests that carry no account.
    mod without_account {
        use super::*;

        #[tokio::test]
        async fn a_probe_tells_what_the_server_says_of_itself_and_sends_no_token() {
            let base = spawn_http_mock(|method, path, headers, _| {
                assert_eq!((method.as_str(), path.as_str()), ("GET", "/server"));
                assert!(!headers.iter().any(|(name, _)| name == "authorization"));
                assert!(headers.contains(&(API_VERSION_HEADER.into(), "1".into())));
                (
                    200,
                    json!({
                        "name": "Home",
                        "version": "0.1.9",
                        "registration": "invite",
                        "limits": { "about_chars": 500 }
                    }),
                )
            })
            .await;
            let info = probe_server(
                &net::tls_config(),
                "unused.test",
                Some(&base),
                Duration::from_secs(4),
            )
            .await
            .unwrap();
            assert_eq!(info.name, "Home");
            assert_eq!(info.registration.as_deref(), Some("invite"));
            assert_eq!(info.limits.unwrap()["about_chars"], 500);
        }

        #[tokio::test]
        async fn a_probe_of_a_server_that_does_not_answer_ends_in_the_time_it_was_given() {
            let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", silent.local_addr().unwrap());
            let started = Instant::now();
            let answer = probe_server(
                &net::tls_config(),
                "unused.test",
                Some(&base),
                Duration::from_millis(200),
            )
            .await;
            assert!(matches!(answer, Err(AuthError::Transient(_))), "{answer:?}");
            assert!(started.elapsed() < Duration::from_secs(2));
        }

        #[tokio::test]
        async fn registering_and_recovering_answer_with_the_new_accounts_tokens_or_the_refusal() {
            let base = spawn_http_mock(|method, path, headers, body| {
                assert_eq!(method, "POST");
                assert!(!headers.iter().any(|(name, _)| name == "authorization"));
                let body: serde_json::Value = serde_json::from_str(&body).unwrap();
                let taken = json!({ "code": "username_taken", "message": "Taken" });
                match path.as_str() {
                    "/auth/register" if body["username"] == "taken" => (409, taken),
                    "/auth/register" => {
                        assert_eq!(
                            body,
                            json!({
                                "username": "ana",
                                "password": "pw",
                                "device_name": "desk",
                                "invite": "ABC"
                            })
                        );
                        let mut answer = refreshed();
                        answer["client"] = json!({ "id": "5", "name": "ana" });
                        (200, answer)
                    }
                    "/auth/recovery" => {
                        assert_eq!(
                            body,
                            json!({
                                "username": "ana",
                                "code": "AAAA-BBBB-CCCC",
                                "new_password": "pw2",
                                "device_name": "desk"
                            })
                        );
                        let mut answer = refreshed();
                        answer["client"] = json!({ "id": "5", "name": "ana" });
                        (200, answer)
                    }
                    other => panic!("{other}"),
                }
            })
            .await;
            let tls = net::tls_config();
            let mut request = RegisterRequest {
                username: "ana",
                password: "pw",
                device_name: "desk",
                invite: Some("ABC"),
            };
            let login = register_at(&tls, &base, &request).await.unwrap();
            assert_eq!(login.refresh_token.as_deref(), Some("rt-2"));
            assert_eq!(login.client.id.as_str(), "5");
            request.username = "taken";
            let refused = register_at(&tls, &base, &request).await.err().unwrap();
            assert_eq!(
                refused,
                AuthError::Refused {
                    status: 409,
                    code: "username_taken".into(),
                    message: "Taken".into(),
                }
            );
            let login = recover_at(
                &tls,
                &base,
                &RecoveryRequest {
                    username: "ana",
                    code: "AAAA-BBBB-CCCC",
                    new_password: "pw2",
                    device_name: "desk",
                },
            )
            .await
            .unwrap();
            assert_eq!(login.refresh_token.as_deref(), Some("rt-2"));
        }
    }

    /// Refreshes whose caller, or whose session, is gone before the server has answered.
    mod refreshes {
        use futures_util::FutureExt;
        use pylon_call_api::{AccountState, ClientCommand, ClientEvent, Secret};
        use tokio::sync::{
            mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel},
            oneshot,
        };

        use super::*;
        use crate::{
            AudioBackend, ClientConfig, SessionLifecycle, TestRoutes, run_client_with_lifecycle,
        };

        /// Rotates its refresh token at once and answers a while later. The one given out last is
        /// the only one it takes.
        struct Rotating {
            /// The first answer, and the later ones.
            answer_after: (Duration, Duration),
            /// No answer is sent while this is so.
            held: watch::Sender<bool>,
            given: Mutex<usize>,
            asked: AtomicUsize,
            reused: AtomicUsize,
        }

        async fn rotating(answer_after: Duration) -> (String, Arc<Rotating>) {
            rotating_then(answer_after, answer_after).await
        }

        async fn rotating_then(first: Duration, later: Duration) -> (String, Arc<Rotating>) {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let server = Arc::new(Rotating {
                answer_after: (first, later),
                held: watch::Sender::new(false),
                given: Mutex::new(1),
                asked: AtomicUsize::new(0),
                reused: AtomicUsize::new(0),
            });
            let server_by = Arc::clone(&server);
            tokio::spawn(async move {
                loop {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    let server = Arc::clone(&server_by);
                    tokio::spawn(async move {
                        let mut head = Vec::new();
                        while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                            let Ok(byte) = stream.read_u8().await else {
                                return;
                            };
                            head.push(byte);
                        }
                        let head = String::from_utf8(head).unwrap().to_ascii_lowercase();
                        let (status, body) = if head.starts_with("post /auth/refresh") {
                            let length = head
                                .lines()
                                .find_map(|line| line.strip_prefix("content-length: "))
                                .unwrap()
                                .parse()
                                .unwrap();
                            let mut body = vec![0; length];
                            stream.read_exact(&mut body).await.unwrap();
                            let answer = server.rotate(&serde_json::from_slice(&body).unwrap());
                            let (first, later) = server.answer_after;
                            let is_first = server.asked.load(Ordering::SeqCst) == 1;
                            tokio::time::sleep(if is_first { first } else { later }).await;
                            let _ = server.held.subscribe().wait_for(|held| !held).await;
                            answer
                        } else if head.starts_with("post /auth/logout") {
                            (204, json!({}))
                        } else {
                            let good = format!("bearer at-{}", server.given.lock().unwrap());
                            if head.contains(&good) && good != "bearer at-1" {
                                (200, json!({}))
                            } else {
                                (401, json!({ "code": "token_expired" }))
                            }
                        };
                        let body = body.to_string();
                        let answer = format!(
                            "HTTP/1.1 {status} Status\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(answer.as_bytes()).await;
                    });
                }
            });
            (base, server)
        }

        impl Rotating {
            fn rotate(&self, request: &serde_json::Value) -> (u16, serde_json::Value) {
                let mut given = self.given.lock().unwrap();
                self.asked.fetch_add(1, Ordering::SeqCst);
                if request["refresh_token"] != format!("rt-{given}") {
                    self.reused.fetch_add(1, Ordering::SeqCst);
                    let refusal = json!({ "code": "refresh_reused", "message": "Session revoked" });
                    return (401, refusal);
                }
                *given += 1;
                let now = unix_now_ms();
                (
                    200,
                    json!({
                        "access_token": format!("at-{given}"),
                        "access_expires_at": now + 900_000,
                        "refresh_token": format!("rt-{given}"),
                        "refresh_expires_at": now + 86_400_000,
                        "server_time": now,
                        "client": { "id": "1", "name": "test" }
                    }),
                )
            }

            /// Waits until the token was rotated `times` times in all, the answers still out.
            async fn rotated(&self, times: usize) {
                tokio::time::timeout(Duration::from_secs(5), async {
                    while self.asked.load(Ordering::SeqCst) < times {
                        tokio::time::sleep(Duration::from_millis(2)).await;
                    }
                })
                .await
                .expect("no refresh was asked for");
            }
        }

        /// A session on that server, and the refresh tokens its sink was given after the first.
        fn session(base: String) -> (AccountSession, Arc<Mutex<Vec<String>>>) {
            let session = AccountSession::seeded_for_test(
                &net::tls_config(),
                base,
                "at-1".into(),
                Some(unix_now_ms() + 900_000),
                Some("rt-1".into()),
                Some(unix_now_ms()),
                AuthTiming::default(),
            );
            let handed = Arc::new(Mutex::new(Vec::new()));
            let handed_by = Arc::clone(&handed);
            session.set_refresh_token_sink(Arc::new(move |token| {
                handed_by.lock().unwrap().push(token);
            }));
            handed.lock().unwrap().clear();
            (session, handed)
        }

        async fn get(session: AccountSession) -> Result<reqwest::StatusCode, AuthError> {
            session
                .request_json(reqwest::Method::GET, "/x", None, |_| {})
                .await
                .map(|response| response.status())
        }

        #[tokio::test]
        async fn a_request_dropped_during_its_refresh_does_not_lose_the_new_tokens() {
            let (base, server) = rotating(Duration::from_millis(200)).await;
            let (session, handed) = session(base);
            let request = tokio::spawn(get(session.clone()));
            server.rotated(1).await;
            request.abort();
            assert!(request.await.unwrap_err().is_cancelled());

            assert_eq!(get(session.clone()).await, Ok(reqwest::StatusCode::OK));
            assert_eq!(server.reused.load(Ordering::SeqCst), 0);
            assert_eq!(server.asked.load(Ordering::SeqCst), 1);
            assert_eq!(*handed.lock().unwrap(), ["rt-2"]);
        }

        #[tokio::test]
        async fn the_new_token_reaches_the_sink_when_nobody_waits_for_the_refresh_any_more() {
            let (base, server) = rotating(Duration::from_millis(100)).await;
            let (session, handed) = session(base);
            let request = tokio::spawn(get(session.clone()));
            server.rotated(1).await;
            request.abort();
            tokio::time::timeout(Duration::from_secs(5), async {
                while handed.lock().unwrap().is_empty() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .expect("the sink got no token");
            assert_eq!(*handed.lock().unwrap(), ["rt-2"]);
            assert_eq!(session.current_refresh_token().as_deref(), Some("rt-2"));
            assert_eq!(session.current_access_token().as_deref(), Some("at-2"));
        }

        #[tokio::test]
        async fn callers_share_one_refresh_also_when_the_one_that_began_it_is_dropped() {
            let (base, server) = rotating(Duration::from_millis(200)).await;
            let (session, handed) = session(base);
            let first = tokio::spawn(get(session.clone()));
            server.rotated(1).await;
            let others = [
                tokio::spawn(get(session.clone())),
                tokio::spawn(get(session.clone())),
            ];
            // Time for both to be refused and to wait for the refresh.
            tokio::time::sleep(Duration::from_millis(50)).await;
            first.abort();
            for other in others {
                assert_eq!(other.await.unwrap(), Ok(reqwest::StatusCode::OK));
            }
            assert_eq!(server.asked.load(Ordering::SeqCst), 1);
            assert_eq!(*handed.lock().unwrap(), ["rt-2"]);

            // The next one is a refresh of its own, with the new token.
            assert_eq!(session.refresh().await.as_deref(), Ok("at-3"));
            assert_eq!(server.asked.load(Ordering::SeqCst), 2);
            assert_eq!(server.reused.load(Ordering::SeqCst), 0);
        }

        #[tokio::test]
        async fn a_refresh_still_out_at_sign_out_changes_nothing_when_it_is_answered() {
            for by_logout in [true, false] {
                let (base, server) = rotating(Duration::from_millis(200)).await;
                let (session, handed) = session(base);
                let notices = Arc::new(Mutex::new(Vec::new()));
                let notices_by = Arc::clone(&notices);
                session.set_notice_sink(Arc::new(move |n| notices_by.lock().unwrap().push(n)));
                let waiting = tokio::spawn({
                    let session = session.clone();
                    async move { session.refresh().await }
                });
                server.rotated(1).await;
                if by_logout {
                    session.logout().await;
                } else {
                    session.clear();
                }
                assert!(!session.is_authenticated());

                let answer = waiting.await.unwrap();
                assert!(
                    matches!(answer, Err(AuthError::SessionExpired(_))),
                    "{answer:?}"
                );
                assert!(!session.is_authenticated());
                assert_eq!(session.current_refresh_token(), None);
                assert!(handed.lock().unwrap().is_empty(), "{:?}", handed.lock());
                assert!(notices.lock().unwrap().is_empty());
            }
        }

        #[tokio::test]
        async fn finishing_waits_until_the_refresh_that_is_out_has_reached_the_sink() {
            let (base, server) = rotating(Duration::from_millis(200)).await;
            let (session, handed) = session(base);
            let request = tokio::spawn(get(session.clone()));
            server.rotated(1).await;
            request.abort();
            session.finish_refresh(Duration::from_secs(5)).await;
            assert_eq!(*handed.lock().unwrap(), ["rt-2"]);
        }

        #[tokio::test]
        async fn finishing_without_a_refresh_out_waits_for_nothing() {
            let (base, _server) = rotating(Duration::ZERO).await;
            let (session, _) = session(base);
            let bound = Duration::from_secs(5);
            assert_eq!(session.finish_refresh(bound).now_or_never(), Some(()));
            // Nor after one that is over.
            let (base, _server) = rotating(Duration::ZERO).await;
            let (session, _) = self::session(base);
            session.refresh().await.unwrap();
            assert_eq!(session.finish_refresh(bound).now_or_never(), Some(()));
        }

        #[tokio::test]
        async fn finishing_gives_up_a_refresh_that_is_never_answered_when_its_time_is_over() {
            let (base, server) = rotating(Duration::from_secs(3600)).await;
            let (session, handed) = session(base);
            let request = tokio::spawn(get(session.clone()));
            server.rotated(1).await;
            // Time passes at once from here, to the next moment that something waits for.
            tokio::time::pause();
            let bound = Duration::from_secs(2);
            let started = Instant::now();
            session.finish_refresh(bound).await;
            let took = started.elapsed();
            assert!(
                (bound..bound + Duration::from_millis(5)).contains(&took),
                "{took:?}"
            );
            assert!(!request.is_finished());
            assert!(handed.lock().unwrap().is_empty());
        }

        #[tokio::test]
        async fn no_refresh_begins_once_the_session_is_being_finished() {
            let (base, server) = rotating(Duration::ZERO).await;
            let (session, handed) = session(base);
            session.finish_refresh(Duration::from_secs(5)).await;
            let answer = session.refresh().await;
            assert!(matches!(answer, Err(AuthError::Transient(_))), "{answer:?}");
            assert_eq!(server.asked.load(Ordering::SeqCst), 0);
            assert!(handed.lock().unwrap().is_empty());
            assert_eq!(session.current_refresh_token().as_deref(), Some("rt-1"));
        }

        #[tokio::test]
        async fn a_refresh_out_at_sign_out_changes_nothing_also_when_the_session_is_finished() {
            let (base, server) = rotating(Duration::ZERO).await;
            server.held.send_replace(true);
            let (session, handed) = session(base);
            let waiting = tokio::spawn({
                let session = session.clone();
                async move { session.refresh().await }
            });
            server.rotated(1).await;
            session.clear();
            server.held.send_replace(false);
            session.finish_refresh(Duration::from_secs(5)).await;
            // Answered, and not only given up.
            let answer = waiting.await.unwrap();
            assert!(
                matches!(answer, Err(AuthError::SessionExpired(_))),
                "{answer:?}"
            );
            assert!(!session.is_authenticated());
            assert!(handed.lock().unwrap().is_empty());
        }

        #[tokio::test]
        async fn a_session_dropped_during_its_first_refresh_still_hands_its_new_token_to_the_sink()
        {
            let (base, server) = rotating(Duration::ZERO).await;
            server.held.send_replace(true);
            let (sink, mut handed) = unbounded_channel();
            let resume = tokio::spawn(async move {
                AccountSession::resume_at_base(
                    &net::tls_config(),
                    base,
                    "rt-1".into(),
                    AuthTiming::default(),
                    Some(Arc::new(move |token| {
                        let _ = sink.send(token);
                    })),
                )
                .await
            });
            server.rotated(1).await;
            resume.abort();
            assert!(resume.await.unwrap_err().is_cancelled());
            server.held.send_replace(false);
            let token = tokio::time::timeout(Duration::from_secs(5), handed.recv()).await;
            assert_eq!(
                token.expect("the sink got no token").as_deref(),
                Some("rt-2")
            );
        }

        /// The client as a program runs it: on a thread and a runtime of its own, which end with
        /// it and take along every task still there.
        struct Program {
            commands: UnboundedSender<ClientCommand>,
            events: UnboundedReceiver<ClientEvent>,
            sink: RefreshTokenSink,
            accounts: UnboundedReceiver<AccountSession>,
            handed: Arc<Mutex<Vec<String>>>,
            over: oneshot::Receiver<()>,
            settings: std::path::PathBuf,
        }

        impl Program {
            /// Started with "rt-1".
            fn start(api_base: String) -> Self {
                static STARTED: AtomicUsize = AtomicUsize::new(0);
                let settings = std::env::temp_dir().join(format!(
                    "pylon-refresh-at-quit-{}-{}.json",
                    std::process::id(),
                    STARTED.fetch_add(1, Ordering::SeqCst)
                ));
                let (commands, commands_rx) = unbounded_channel();
                let (events_tx, events) = unbounded_channel();
                let (accounts_tx, accounts) = unbounded_channel();
                let (over_tx, over) = oneshot::channel();
                let handed = Arc::new(Mutex::new(Vec::new()));
                let handed_by = Arc::clone(&handed);
                let sink: RefreshTokenSink = Arc::new(move |token| {
                    handed_by.lock().unwrap().push(token);
                });
                let config = ClientConfig {
                    settings_path: settings.clone(),
                    device_name: "test".into(),
                    video_output: None,
                    on_refresh_token: Some(Arc::clone(&sink)),
                    audio_backend: AudioBackend::Test,
                    via: TestRoutes {
                        api_base: Some(api_base),
                        // Nobody listens there, and the client keeps trying.
                        ws_url: Some("ws://127.0.0.1:1".into()),
                        ..TestRoutes::default()
                    },
                };
                std::thread::Builder::new()
                    .stack_size(crate::CALL_STACK)
                    .spawn(move || {
                        let runtime = tokio::runtime::Builder::new_current_thread()
                            .enable_all()
                            .build()
                            .unwrap();
                        runtime.block_on(run_client_with_lifecycle(
                            config,
                            "test".into(),
                            Arc::new(move |event| {
                                if let SessionLifecycle::Online { account, .. } = event {
                                    let _ = accounts_tx.send(account);
                                }
                            }),
                            commands_rx,
                            Arc::new(move |event| {
                                let _ = events_tx.send(event);
                            }),
                        ));
                        drop(runtime);
                        let _ = over_tx.send(());
                    })
                    .unwrap();
                let program = Self {
                    commands,
                    events,
                    sink,
                    accounts,
                    handed,
                    over,
                    settings,
                };
                program.send(ClientCommand::ResumeSession {
                    server: "loopback.test".into(),
                    refresh_token: Secret::new("rt-1".into()),
                    call: None,
                });
                program
            }

            fn send(&self, command: ClientCommand) {
                self.commands.send(command).unwrap();
            }

            /// The session, once signed in.
            async fn account(&mut self) -> AccountSession {
                tokio::time::timeout(Duration::from_secs(5), self.accounts.recv())
                    .await
                    .expect("not signed in")
                    .unwrap()
            }

            /// Waits until the resume was begun and then given up for what came after it.
            async fn signed_out(&mut self) {
                tokio::time::timeout(Duration::from_secs(5), async {
                    let mut resuming = false;
                    loop {
                        match self.events.recv().await.expect("the client ended") {
                            ClientEvent::Account(AccountState::SigningIn) => resuming = true,
                            ClientEvent::Account(AccountState::SignedOut(_)) if resuming => return,
                            _ => {}
                        }
                    }
                })
                .await
                .expect("not signed out");
            }

            /// Waits until nothing but the client itself holds the sink: the session that was being
            /// resumed did, for as long as its refresh was out.
            async fn resume_is_gone(&self) {
                tokio::time::timeout(Duration::from_secs(5), async {
                    // Ours and the client's.
                    while Arc::strong_count(&self.sink) > 2 {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                })
                .await
                .expect("the refresh did not end");
            }

            /// Shuts the client down and waits until its runtime is gone: how long that took, and
            /// the refresh tokens the sink was given in all.
            async fn quit(mut self) -> (Duration, Vec<String>) {
                let started = std::time::Instant::now();
                self.send(ClientCommand::Shutdown);
                tokio::time::timeout(Duration::from_secs(20), &mut self.over)
                    .await
                    .expect("the client did not end")
                    .unwrap();
                let took = started.elapsed();
                let mut ended = false;
                while let Ok(event) = self.events.try_recv() {
                    ended |= matches!(event, ClientEvent::Ended);
                }
                assert!(ended);
                let _ = std::fs::remove_file(&self.settings);
                (took, self.handed.lock().unwrap().clone())
            }
        }

        #[tokio::test]
        async fn a_shutdown_does_not_wait_past_its_time_for_a_refresh_that_is_never_answered() {
            // The first is the resume's, and answered at once.
            let (base, server) = rotating_then(Duration::ZERO, Duration::from_secs(3600)).await;
            let mut program = Program::start(base);
            let account = program.account().await;
            tokio::spawn(async move { account.refresh().await });
            server.rotated(2).await;
            let (took, handed) = program.quit().await;
            println!("the shutdown took {took:?}");
            // A program gives the client up after 9 s.
            assert!(took < Duration::from_secs(8), "{took:?}");
            assert_eq!(handed, ["rt-2"]);
        }

        #[tokio::test]
        async fn a_token_renewed_for_a_resume_that_a_sign_in_replaces_still_reaches_the_sink() {
            let (base, server) = rotating(Duration::ZERO).await;
            server.held.send_replace(true);
            let mut program = Program::start(base);
            server.rotated(1).await;
            program.send(ClientCommand::SignIn {
                server: "loopback.test".into(),
                user: "ana".into(),
                password: Secret::new("wrong".into()),
            });
            program.signed_out().await;
            assert!(program.handed.lock().unwrap().is_empty());
            server.held.send_replace(false);
            program.resume_is_gone().await;
            assert_eq!(*program.handed.lock().unwrap(), ["rt-2"]);
            assert_eq!(program.quit().await.1, ["rt-2"]);
        }

        #[tokio::test]
        async fn a_token_renewed_for_a_resume_that_the_shutdown_cuts_off_still_reaches_the_sink() {
            let (base, server) = rotating(Duration::from_millis(300)).await;
            let program = Program::start(base);
            server.rotated(1).await;
            assert_eq!(program.quit().await.1, ["rt-2"]);
        }

        #[tokio::test]
        async fn a_token_renewed_for_a_resume_that_a_sign_out_replaces_reaches_no_sink() {
            let (base, server) = rotating(Duration::ZERO).await;
            server.held.send_replace(true);
            let mut program = Program::start(base);
            server.rotated(1).await;
            program.send(ClientCommand::SignOut);
            program.signed_out().await;
            assert_eq!(Arc::strong_count(&program.sink), 3, "the refresh is out");
            server.held.send_replace(false);
            program.resume_is_gone().await;
            assert!(program.accounts.try_recv().is_err());
            assert!(program.quit().await.1.is_empty());
        }

        #[tokio::test]
        async fn a_token_renewed_while_the_client_shuts_down_is_the_one_the_next_start_gets() {
            let (base, server) = rotating(Duration::from_millis(300)).await;
            let mut program = Program::start(base.clone());
            let account = program.account().await;
            tokio::spawn(async move { account.refresh().await });
            server.rotated(2).await;
            let (_, handed) = program.quit().await;
            assert_eq!(handed, ["rt-2", "rt-3"]);

            let next = AccountSession::from_refresh_token_at_base(
                &net::tls_config(),
                base,
                handed.last().unwrap().clone(),
                AuthTiming::default(),
            )
            .await;
            assert!(next.is_ok());
            assert_eq!(server.reused.load(Ordering::SeqCst), 0);
        }
    }

    #[tokio::test]
    async fn the_servers_clock_is_known_from_the_login_and_again_from_each_refresh() {
        const HOUR: i64 = 3_600_000;
        let ahead = Arc::new(Mutex::new(HOUR));
        let ahead_by = Arc::clone(&ahead);
        let base = spawn_http_mock(move |_, path, _, _| {
            let server_now = unix_now_ms().saturating_add_signed(*ahead_by.lock().unwrap());
            let mut answer = json!({
                "access_token": "at-1",
                "access_expires_at": server_now + 900_000,
                "refresh_token": "rt-1",
                "refresh_expires_at": server_now + 86_400_000,
                "server_time": server_now
            });
            if path == "/auth/login" {
                answer["client"] = json!({ "id": "1", "name": "ana" });
            }
            (200, answer)
        })
        .await;
        // Behind by as long as the answer was on its way, which here is next to nothing.
        let about = |session: &AccountSession, wanted: i64| {
            let offset = session.server_clock_offset_ms().unwrap();
            assert!((wanted - 2_000..=wanted).contains(&offset), "{offset}");
        };
        let tls = net::tls_config();
        let timing = AuthTiming::default();
        let session = AccountSession::login_at_base(&tls, base.clone(), "a", "b", "c", timing)
            .await
            .unwrap();
        about(&session, HOUR);
        *ahead.lock().unwrap() = -2 * HOUR;
        session.refresh().await.unwrap();
        about(&session, -2 * HOUR);

        let resumed = AccountSession::from_refresh_token_at_base(&tls, base, "rt-0".into(), timing)
            .await
            .unwrap();
        about(&resumed, -2 * HOUR);
    }

    #[tokio::test]
    async fn the_servers_clock_is_not_known_from_a_login_that_does_not_tell_the_time() {
        let base = spawn_http_mock(|_, _, _, _| {
            let client = json!({ "id": "1", "name": "ana" });
            (200, json!({ "access_token": "at-1", "client": client }))
        })
        .await;
        let timing = AuthTiming::default();
        let session =
            AccountSession::login_at_base(&net::tls_config(), base, "a", "b", "c", timing)
                .await
                .unwrap();
        assert_eq!(session.server_clock_offset_ms(), None);
    }

    /// Uploads whose connection the server resets, as a system does of its own accord when a server
    /// closes while some of what it was sent is unread. What the server had answered by then may be
    /// lost with it: on Windows always, elsewhere when the upload was writing at that moment.
    mod cut_off {
        use futures_util::stream;

        use super::*;

        /// More than the systems' buffers take from a client whose server does not read.
        const LONG: usize = 32 * 1024 * 1024;

        #[derive(Clone, Copy, PartialEq)]
        enum Upload {
            /// Reads its head and resets.
            Cut,
            /// Reads its head, answers that the token has expired, and resets.
            RefuseAndCut,
            /// The same, with the answer's body left out: only its status arrives.
            RefuseShortAndCut,
            /// Reads all of it and resets.
            ReadAndCut,
            /// Reads all of it and takes it.
            Take,
        }

        #[derive(Default)]
        struct Asked {
            uploads: AtomicUsize,
            probes: AtomicUsize,
            refreshes: AtomicUsize,
        }

        /// Does with each upload what `uploads` says in turn. Anything else but a refresh is
        /// answered by whether its token is "at-1" and `refuses_first`.
        async fn server(uploads: &'static [Upload], refuses_first: bool) -> (String, Arc<Asked>) {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let asked = Arc::new(Asked::default());
            let asked_by = Arc::clone(&asked);
            tokio::spawn(async move {
                loop {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    let asked = Arc::clone(&asked_by);
                    tokio::spawn(async move {
                        let mut head = Vec::new();
                        while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                            head.push(stream.read_u8().await.unwrap());
                        }
                        let head = String::from_utf8(head).unwrap().to_ascii_lowercase();
                        let length = head
                            .lines()
                            .find_map(|line| line.strip_prefix("content-length: "))
                            .map_or(0, |length| length.parse().unwrap());
                        let upload = head
                            .starts_with("post /x")
                            .then(|| uploads[asked.uploads.fetch_add(1, Ordering::SeqCst)]);
                        if !matches!(
                            upload,
                            Some(Upload::Cut | Upload::RefuseAndCut | Upload::RefuseShortAndCut)
                        ) {
                            let mut body = vec![0; length];
                            stream.read_exact(&mut body).await.unwrap();
                        }
                        let expired = (401, json!({ "code": "token_expired" }));
                        let (status, body) = if head.starts_with("post /auth/refresh") {
                            asked.refreshes.fetch_add(1, Ordering::SeqCst);
                            (200, refreshed())
                        } else if matches!(
                            upload,
                            Some(Upload::RefuseAndCut | Upload::RefuseShortAndCut)
                        ) {
                            expired
                        } else if upload.is_some() {
                            (200, json!({}))
                        } else {
                            asked.probes.fetch_add(1, Ordering::SeqCst);
                            match refuses_first && head.contains("bearer at-1") {
                                true => expired,
                                false => (200, json!([])),
                            }
                        };
                        let body = body.to_string();
                        let mut answer = format!(
                            "HTTP/1.1 {status} Status\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        if upload == Some(Upload::RefuseShortAndCut) {
                            answer.truncate(answer.len() - body.len());
                        }
                        if !matches!(upload, Some(Upload::Cut | Upload::ReadAndCut)) {
                            stream.write_all(answer.as_bytes()).await.unwrap();
                        }
                        if !matches!(upload, None | Some(Upload::Take)) {
                            // Closed with this, a connection is reset.
                            stream.set_zero_linger().unwrap();
                        }
                    });
                }
            });
            (base, asked)
        }

        fn session(base: String, expires_at_ms: u64) -> AccountSession {
            AccountSession::seeded_for_test(
                &net::tls_config(),
                base,
                "at-1".into(),
                Some(expires_at_ms),
                Some("rt-1".into()),
                Some(unix_now_ms()),
                AuthTiming::default(),
            )
        }

        async fn upload(session: &AccountSession, length: usize) -> Result<u16, AuthError> {
            let chunk = Bytes::from(vec![3; MAX_BODY_CHUNK]);
            let body: BodyFactory = Arc::new(move || {
                let chunk = chunk.clone();
                Box::pin(stream::iter((0..length).step_by(MAX_BODY_CHUNK).map(
                    move |from| Ok(chunk.slice(..MAX_BODY_CHUNK.min(length - from))),
                )))
            });
            session
                .request_streamed(
                    reqwest::Method::POST,
                    "/x",
                    "application/octet-stream",
                    length as u64,
                    body,
                )
                .await
                .map(|response| response.status().as_u16())
        }

        fn counts(asked: &Asked) -> (usize, usize, usize) {
            let count = |of: &AtomicUsize| of.load(Ordering::SeqCst);
            (
                count(&asked.uploads),
                count(&asked.probes),
                count(&asked.refreshes),
            )
        }

        #[tokio::test]
        async fn an_upload_whose_refusal_is_lost_with_its_connection_is_sent_again() {
            let (base, asked) = server(&[Upload::Cut, Upload::Take], true).await;
            let session = session(base, unix_now_ms() + 900_000);
            assert_eq!(upload(&session, LONG).await, Ok(200));
            assert_eq!(counts(&asked), (2, 1, 1));
        }

        /// The refusal may be read, or only its status, or be lost: the upload ends the same.
        #[tokio::test]
        async fn an_upload_refused_and_reset_at_once_is_sent_again_whichever_the_client_sees() {
            for uploads in [
                &[Upload::RefuseAndCut, Upload::Take],
                &[Upload::RefuseShortAndCut, Upload::Take],
            ] {
                let (base, asked) = server(uploads, true).await;
                let session = session(base, unix_now_ms() + 900_000);
                assert_eq!(upload(&session, LONG).await, Ok(200));
                let (uploads, _, refreshes) = counts(&asked);
                assert_eq!((uploads, refreshes), (2, 1));
            }
        }

        #[tokio::test]
        async fn an_upload_cut_off_though_its_token_is_good_is_not_sent_again() {
            let (base, asked) = server(&[Upload::Cut], false).await;
            let session = session(base, unix_now_ms() + 900_000);
            let answer = upload(&session, LONG).await;
            assert!(matches!(answer, Err(AuthError::Transient(_))), "{answer:?}");
            assert_eq!(counts(&asked), (1, 1, 0));
        }

        #[tokio::test]
        async fn an_upload_cut_off_twice_is_not_sent_a_third_time() {
            let (base, asked) = server(&[Upload::Cut, Upload::Cut], true).await;
            let session = session(base, unix_now_ms() + 900_000);
            let answer = upload(&session, LONG).await;
            assert!(matches!(answer, Err(AuthError::Transient(_))), "{answer:?}");
            assert_eq!(counts(&asked), (2, 1, 1));
        }

        /// The server may have done what it was asked and only its answer be lost: sent again, a
        /// message would be there twice.
        #[tokio::test]
        async fn an_upload_that_may_have_arrived_whole_is_not_sent_again() {
            let (base, asked) = server(&[Upload::ReadAndCut], true).await;
            let session = session(base, unix_now_ms() + 900_000);
            let answer = upload(&session, 3).await;
            assert!(matches!(answer, Err(AuthError::Transient(_))), "{answer:?}");
            assert_eq!(counts(&asked), (1, 0, 0));
        }

        #[tokio::test]
        async fn a_token_that_has_run_out_is_renewed_before_an_upload_and_not_after() {
            let (base, asked) = server(&[Upload::Take], true).await;
            let session = session(base, unix_now_ms() - 1_000);
            assert_eq!(upload(&session, 3).await, Ok(200));
            assert_eq!(counts(&asked), (1, 0, 1));
        }

        #[tokio::test]
        async fn an_upload_to_a_server_that_is_not_there_fails_at_once() {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            drop(listener);
            let session = session(base, unix_now_ms() + 900_000);
            let answer = upload(&session, LONG).await;
            assert!(matches!(answer, Err(AuthError::Transient(_))), "{answer:?}");
        }
    }
}
