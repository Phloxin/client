// TLS, REST and the two websockets. One rustls configuration (aws-lc-rs, the webpki roots) serves
// all three, so the binary has one TLS stack and no OpenSSL.

use std::{sync::Arc, time::Duration};

use futures_util::{SinkExt, StreamExt};
use pylon_voice_signal::events::{self, API_VERSION, API_VERSION_HEADER, Login, LoginRequest};
use tokio::{net::TcpStream, time::Instant};
use tokio_tungstenite::{
    Connector, MaybeTlsStream, WebSocketStream,
    tungstenite::{Message, protocol::CloseFrame},
};

pub type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// What the client calls itself: the login's device name, the event socket's version label and
/// the HTTP user agent.
pub const CLIENT_NAME: &str = concat!("pylon-voice-cli/", env!("CARGO_PKG_VERSION"));

/// The longest a websocket connect (TCP, TLS and the upgrade) or a REST request may take: a server
/// that stops answering ends the program instead of holding it.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// The longest sending a frame may take, a close frame included: a peer that stopped reading
/// would hold it forever.
pub const SEND_TIMEOUT: Duration = Duration::from_secs(5);

/// aws-lc-rs, which the workspace builds already for str0m, and which has post-quantum key
/// exchange.
pub fn tls_config() -> rustls::ClientConfig {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .expect("aws-lc-rs supports the default TLS versions")
    .with_root_certificates(roots)
    .with_no_client_auth()
}

/// The REST client. It follows no redirect: the login carries the password, which goes to the
/// host asked for and nowhere else, and a redirect from the API is no answer this client knows.
fn http_client(tls: &rustls::ClientConfig) -> Result<reqwest::Client, String> {
    let mut tls = tls.clone();
    tls.alpn_protocols = vec![b"http/1.1".to_vec()];
    reqwest::Client::builder()
        .tls_backend_preconfigured(tls)
        .user_agent(CLIENT_NAME)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(CONNECT_TIMEOUT)
        .build()
        .map_err(|error| format!("HTTP client: {error}"))
}

/// A redirect is an error naming its status, and where it pointed.
fn refuse_redirect(what: &str, response: &reqwest::Response) -> Result<(), String> {
    let status = response.status();
    if !status.is_redirection() {
        return Ok(());
    }
    let location = response
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|location| location.to_str().ok())
        .map(|location| format!(" to {location:?}"))
        .unwrap_or_default();
    Err(format!(
        "{what} answered with a redirect, HTTP {status}{location}, which is not followed"
    ))
}

/// Logs in over REST.
pub async fn login(
    tls: &rustls::ClientConfig,
    host: &str,
    user: &str,
    password: &str,
) -> Result<Login, String> {
    let client = http_client(tls)?;
    let response = client
        .post(format!("{}/auth/login", events::api_base(host)))
        .header(API_VERSION_HEADER, API_VERSION.to_string())
        .json(&LoginRequest {
            username: user,
            password,
            device_name: CLIENT_NAME,
        })
        .send()
        .await
        .map_err(|error| format!("login request: {error}"))?;
    refuse_redirect("login", &response)?;
    let status = response.status();
    if !status.is_success() {
        // The server's errors are `{ code, message }`; neither carries the password.
        let body: serde_json::Value = response.json().await.unwrap_or_default();
        let code = body["code"].as_str().unwrap_or("?");
        let message = body["message"].as_str().unwrap_or("");
        return Err(format!("login refused: HTTP {status} {code}: {message}"));
    }
    response
        .json::<Login>()
        .await
        .map_err(|error| format!("login answer: {error}"))
}

/// Opens a websocket over the shared TLS configuration, within `CONNECT_TIMEOUT`.
pub async fn connect(tls: &rustls::ClientConfig, url: &str) -> Result<Ws, String> {
    let connector = Connector::Rustls(Arc::new(tls.clone()));
    let connecting =
        tokio_tungstenite::connect_async_tls_with_config(url, None, false, Some(connector));
    let (socket, _) = tokio::time::timeout(CONNECT_TIMEOUT, connecting)
        .await
        .map_err(|_| {
            format!(
                "connecting to {url}: no answer within {} s",
                CONNECT_TIMEOUT.as_secs()
            )
        })?
        .map_err(|error| format!("connecting to {url}: {error}"))?;
    Ok(socket)
}

/// Sends a text frame within `SEND_TIMEOUT`.
pub async fn send_text(socket: &mut Ws, text: String) -> Result<(), String> {
    match tokio::time::timeout(SEND_TIMEOUT, socket.send(Message::text(text))).await {
        Ok(sent) => sent.map_err(|error| format!("socket write: {error}")),
        Err(_) => Err(format!(
            "socket write: not taken within {} s",
            SEND_TIMEOUT.as_secs()
        )),
    }
}

/// What came in on a socket.
pub enum Incoming {
    Text(String),
    /// The socket closed: the close frame's code and reason, if it had them.
    Closed(Option<(u16, String)>),
}

/// What a reader saw of the other side besides the frames it hands on: when anything last came
/// in, and how many pings.
#[derive(Debug, Clone, Copy)]
pub struct Heard {
    pub at: Instant,
    pub pings: u64,
}

impl Heard {
    pub fn now() -> Self {
        Self {
            at: Instant::now(),
            pings: 0,
        }
    }
}

/// The next text frame or the close. Pings are answered by the socket as it reads.
pub async fn receive(socket: &mut Ws) -> Result<Incoming, String> {
    receive_noting(socket, None).await
}

/// `receive`, noting in `heard` every frame that comes in, pings included. A frame is noted as
/// it is read, so one read by a call that is then dropped still counts.
pub async fn receive_heard(socket: &mut Ws, heard: &mut Heard) -> Result<Incoming, String> {
    receive_noting(socket, Some(heard)).await
}

async fn receive_noting(
    socket: &mut Ws,
    mut heard: Option<&mut Heard>,
) -> Result<Incoming, String> {
    loop {
        let message = socket.next().await;
        if let (Some(heard), Some(Ok(_))) = (heard.as_deref_mut(), &message) {
            heard.at = Instant::now();
        }
        match message {
            None => return Ok(Incoming::Closed(None)),
            Some(Err(error)) => return Err(format!("socket read: {error}")),
            Some(Ok(Message::Text(text))) => return Ok(Incoming::Text(text.to_string())),
            Some(Ok(Message::Close(frame))) => {
                return Ok(Incoming::Closed(frame.map(close_parts)));
            }
            Some(Ok(Message::Binary(_))) => return Err("socket sent a binary frame".into()),
            Some(Ok(Message::Ping(_))) => {
                if let Some(heard) = heard.as_deref_mut() {
                    heard.pings += 1;
                    tracing::debug!(pings = heard.pings, "ping");
                }
            }
            Some(Ok(Message::Pong(_) | Message::Frame(_))) => {}
        }
    }
}

fn close_parts(frame: CloseFrame) -> (u16, String) {
    (u16::from(frame.code), frame.reason.to_string())
}

/// Closes a socket with a plain close frame (no code, as a browser's `close()` sends), within
/// `SEND_TIMEOUT`, and waits up to `wait` for the other side's.
pub async fn close(socket: &mut Ws, wait: Duration) {
    if tokio::time::timeout(SEND_TIMEOUT, socket.close(None))
        .await
        .is_err()
    {
        tracing::warn!(
            "the close frame did not go out within {} s",
            SEND_TIMEOUT.as_secs()
        );
        return;
    }
    let _ = tokio::time::timeout(wait, async {
        while let Some(Ok(message)) = socket.next().await {
            if matches!(message, Message::Close(_)) {
                break;
            }
        }
    })
    .await;
}
