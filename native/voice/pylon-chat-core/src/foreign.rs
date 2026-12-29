//! Pictures of somebody else's server, such as those of link previews, and what YouTube says of a
//! video.
//!
//! Whoever writes a message chooses the address, so the request has a client of its own that holds
//! no token and no cookie, and it goes to the public internet only: an address of this machine or
//! of the network around it is refused, as written and as its name resolves, at the start and after
//! every redirect.

use std::{
    error::Error,
    fmt,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use pylon_activities_api::youtube::described_from;
use pylon_call_core::auth::default_tls_config;
use pylon_chat_api::{Described, RequestError};
use reqwest::{
    Response, Url,
    dns::{Addrs, Name, Resolve, Resolving},
    header::CONTENT_TYPE,
    redirect::Policy,
};

use crate::{fetch::whole, request::no_answer};

const REDIRECTS: usize = 5;

/// How long one picture may take, from asking for it to its last byte. A server that trickles must
/// not keep one of the few places for fetches.
const TIME: Duration = Duration::from_secs(30);

/// How long asking about a video may take altogether.
const LOOKUP_TIME: Duration = Duration::from_secs(5);

/// The longest answer about a video that is read. A real one has less than 1 KiB.
const MAX_LOOKUP: usize = 64 * 1024;

const CONNECT_TIME: Duration = Duration::from_secs(10);

/// Whether an address is another server's and not a path of ours.
pub(crate) fn is_elsewhere(url: &str) -> bool {
    let begins = |scheme: &str| {
        url.get(..scheme.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(scheme))
    };
    begins("http://") || begins("https://")
}

/// A client that carries nothing of ours: no token, no cookie, no page it came from.
pub(crate) fn builder() -> reqwest::ClientBuilder {
    let mut tls = default_tls_config();
    tls.alpn_protocols = vec![b"http/1.1".to_vec()];
    reqwest::Client::builder()
        .tls_backend_preconfigured(tls)
        .user_agent("Pylon")
        .referer(false)
        .connect_timeout(CONNECT_TIME)
}

#[derive(Clone)]
pub(crate) struct Foreign {
    client: Option<reqwest::Client>,
    /// Whether a request may go to an address.
    allowed: fn(IpAddr) -> bool,
}

/// The address is one a picture from elsewhere may not come from.
#[derive(Debug)]
struct NotPublic;

impl fmt::Display for NotPublic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the address is not one of the public internet")
    }
}

impl Error for NotPublic {}

/// Looks names up, and leaves out what may not be asked.
struct Names(fn(IpAddr) -> bool);

impl Resolve for Names {
    fn resolve(&self, name: Name) -> Resolving {
        let allowed = self.0;
        Box::pin(async move {
            let found = tokio::net::lookup_host((name.as_str(), 0)).await?;
            let kept: Vec<SocketAddr> = found.filter(|it| allowed(it.ip())).collect();
            if kept.is_empty() {
                return Err(NotPublic.into());
            }
            Ok(Box::new(kept.into_iter()) as Addrs)
        })
    }
}

/// A web address whose host, where it is written as a number, may be asked. A name is judged when it
/// is looked up.
fn may_ask(url: &Url, allowed: fn(IpAddr) -> bool) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    matches!(url.scheme(), "http" | "https") && host.parse().map_or(true, allowed)
}

impl Foreign {
    pub fn new() -> Self {
        Self::allowing(is_public)
    }

    fn allowing(allowed: fn(IpAddr) -> bool) -> Self {
        let redirects = Policy::custom(move |attempt| {
            if attempt.previous().len() > REDIRECTS {
                attempt.error("too many redirects")
            } else if !may_ask(attempt.url(), allowed) {
                attempt.error(NotPublic)
            } else {
                attempt.follow()
            }
        });
        let client = builder()
            // A proxy would look the names up itself, out of reach of the check.
            .no_proxy()
            .dns_resolver(Arc::new(Names(allowed)))
            .redirect(redirects)
            .timeout(TIME)
            .build()
            .ok();
        Self { client, allowed }
    }

    /// What the oEmbed answer at `url` says of a video. No answer in time is one that says nothing, and
    /// so is a refusal for having asked too often.
    pub async fn describe(&self, url: &str) -> Described {
        let ask = async {
            let response = self.ask(url).await.ok()?;
            let status = response.status().as_u16();
            let body = match status {
                200 => whole(response, MAX_LOOKUP).await.ok(),
                _ => None,
            };
            Some((status, body.and_then(|it| serde_json::from_slice(&it).ok())))
        };
        let (status, body) = match tokio::time::timeout(LOOKUP_TIME, ask).await {
            // We asked too often, which says nothing of the video.
            Ok(Some((429, _))) => (None, None),
            Ok(Some((status, body))) => (Some(status), body),
            Ok(None) | Err(_) => (None, None),
        };
        described_from(status, body.as_ref())
    }

    /// The answer to a `GET`, whatever its status.
    async fn ask(&self, url: &str) -> Result<Response, RequestError> {
        let not_public = || RequestError::Local(NotPublic.to_string());
        let url =
            Url::parse(url).map_err(|_| RequestError::Local("the address does not read".into()))?;
        if !may_ask(&url, self.allowed) {
            return Err(not_public());
        }
        let Some(client) = &self.client else {
            return Err(RequestError::Local("no request can be made".into()));
        };
        client.get(url).send().await.map_err(|error| {
            let mut source: Option<&dyn Error> = Some(&error);
            while let Some(cause) = source {
                if cause.is::<NotPublic>() {
                    return not_public();
                }
                source = cause.source();
            }
            no_answer()
        })
    }

    /// A whole picture of at most `max_bytes`.
    pub async fn fetch(&self, url: &str, max_bytes: usize) -> Result<Arc<[u8]>, RequestError> {
        let response = self.ask(url).await?;
        let status = response.status();
        if !status.is_success() {
            return Err(RequestError::Refused {
                status: status.as_u16(),
                code: String::new(),
                message: format!("the server refused it (HTTP {})", status.as_u16()),
            });
        }
        let is_picture = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|kind| kind.to_str().ok())
            .and_then(|kind| kind.get(..6))
            .is_some_and(|start| start.eq_ignore_ascii_case("image/"));
        if !is_picture {
            return Err(RequestError::Local("the file is not a picture".into()));
        }
        whole(response, max_bytes).await
    }
}

/// Whether an address is one of the public internet, not this machine's or a network's own.
fn is_public(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => is_public_v4(address),
        IpAddr::V6(address) => is_public_v6(address),
    }
}

fn is_public_v4(address: Ipv4Addr) -> bool {
    let [a, b, c, _] = address.octets();
    let of_somebody = a == 0
        || address.is_private()
        || address.is_loopback()
        || address.is_link_local()
        || address.is_documentation()
        || address.is_multicast()
        // Reserved, the broadcast address among them.
        || a >= 240
        // Shared between a provider and its customers.
        || (a == 100 && (64..128).contains(&b))
        || (a == 192 && b == 0 && c == 0)
        // For measuring networks.
        || (a == 198 && (b == 18 || b == 19));
    !of_somebody
}

fn is_public_v6(address: Ipv6Addr) -> bool {
    if let Some(address) = address.to_ipv4_mapped() {
        return is_public_v4(address);
    }
    let parts = address.segments();
    let inside = |high: u16, low: u16| {
        let ([a, b], [c, d]) = (high.to_be_bytes(), low.to_be_bytes());
        is_public_v4(Ipv4Addr::new(a, b, c, d))
    };
    // Those that only carry an IPv4 address are judged by it.
    if parts[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
        return inside(parts[6], parts[7]);
    }
    if parts[0] == 0x2002 {
        return inside(parts[1], parts[2]);
    }
    // Everything public is in 2000::/3, less the documentation range and Teredo's tunnels.
    parts[0] & 0xe000 == 0x2000 && !(parts[0] == 0x2001 && matches!(parts[1], 0x0db8 | 0))
}

#[cfg(test)]
#[path = "foreign/tests.rs"]
mod tests;
