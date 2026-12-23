// Polls the OS local route address toward the server every 2 seconds using a non-sending UDP
// `connect` probe. Transitions between reachable, unreachable, and changed local IP addresses
// drive `NetworkOffline` / `NetworkOnline` recovery without sending any packet on the wire.

use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs, UdpSocket},
    sync::mpsc::{self, RecvTimeoutError},
    time::Duration,
};

use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use tracing::debug;

/// Default interval between OS local-route probes.
pub(crate) const POLL_INTERVAL: Duration = Duration::from_secs(2);

/// Network reachability transitions reported by `NetWatch`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NetChange {
    /// No local route can reach the server.
    Offline,
    /// A route to the server is available again, or the local interface IP changed.
    Online,
}

/// Pure transition tracker over sampled local route addresses.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RouteState {
    #[default]
    Unknown,
    Online(IpAddr),
    Offline,
}

impl RouteState {
    /// Applies one probe sample and returns any state transition that requires action.
    ///
    /// The initial `Ok(ip)` seeds the baseline without emitting a spurious `Online` event; an
    /// initial `Err(())` reports `Offline` immediately. A local IP change while online emits
    /// `Online` so existing sockets can restart ICE and reconnect on the new interface.
    pub(crate) fn update(&mut self, sample: Result<IpAddr, ()>) -> Option<NetChange> {
        match (*self, sample) {
            (RouteState::Unknown, Ok(ip)) => {
                *self = RouteState::Online(ip);
                None
            }
            (RouteState::Unknown, Err(())) => {
                *self = RouteState::Offline;
                Some(NetChange::Offline)
            }
            (RouteState::Online(prev), Ok(ip)) => {
                if ip == prev {
                    None
                } else {
                    *self = RouteState::Online(ip);
                    Some(NetChange::Online)
                }
            }
            (RouteState::Online(_), Err(())) => {
                *self = RouteState::Offline;
                Some(NetChange::Offline)
            }
            (RouteState::Offline, Ok(ip)) => {
                *self = RouteState::Online(ip);
                Some(NetChange::Online)
            }
            (RouteState::Offline, Err(())) => None,
        }
    }
}

/// Returns the local IP address the OS routing table selects to reach `remote`.
///
/// Connecting an unbound UDP socket asks the kernel routing table without transmitting a packet.
pub(crate) fn local_address_for(remote: SocketAddr) -> std::io::Result<IpAddr> {
    let unspecified: IpAddr = match remote {
        SocketAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
        SocketAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
    };
    let probe = UdpSocket::bind(SocketAddr::new(unspecified, 0))?;
    probe.connect(remote)?;
    Ok(probe.local_addr()?.ip())
}

/// Extracts `(host, port)` to probe from explicit test overrides (`ws_url`, `api_base`) or the
/// user-supplied server address.
pub(crate) fn target_host_port(
    server: &str,
    ws_url: Option<&str>,
    api_base: Option<&str>,
) -> Option<(String, u16)> {
    for candidate in [ws_url, api_base, Some(server)].into_iter().flatten() {
        if let Some(parsed) = parse_host_port(candidate) {
            return Some(parsed);
        }
    }
    None
}

fn parse_host_port(raw: &str) -> Option<(String, u16)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (default_port, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        (443u16, r)
    } else if let Some(r) = trimmed.strip_prefix("wss://") {
        (443u16, r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        (80u16, r)
    } else if let Some(r) = trimmed.strip_prefix("ws://") {
        (80u16, r)
    } else {
        (443u16, trimmed)
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("").trim();
    if authority.is_empty() {
        return None;
    }
    if let Some(bracketed) = authority.strip_prefix('[') {
        let end = bracketed.find(']')?;
        let host = bracketed[..end].trim();
        if host.is_empty() {
            return None;
        }
        let after = &bracketed[end + 1..];
        let port = if let Some(port_str) = after.strip_prefix(':') {
            port_str.parse::<u16>().ok()?
        } else {
            default_port
        };
        return Some((host.to_string(), port));
    }
    if let Some((host, port_str)) = authority.rsplit_once(':')
        && !host.contains(':')
        && let Ok(port) = port_str.parse::<u16>()
    {
        let host = host.trim();
        if host.is_empty() {
            return None;
        }
        return Some((host.to_string(), port));
    }
    Some((authority.to_string(), default_port))
}

/// Resolves and probes the OS route to `(host, port)`, caching the last resolved `SocketAddr` so
/// offline transitions fail immediately in the kernel without stalling on DNS timeouts.
pub(crate) fn probe_target(
    host: &str,
    port: u16,
    cached: &mut Option<SocketAddr>,
) -> Result<IpAddr, ()> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return local_address_for(SocketAddr::new(ip, port)).map_err(|_| ());
    }
    if let Some(addr) = *cached {
        if let Ok(ip) = local_address_for(addr) {
            return Ok(ip);
        }
        // Cached address failed: try re-resolving in case DNS or IPv4/IPv6 family changed.
        if let Ok(mut addrs) = (host, port).to_socket_addrs() {
            for next in addrs.by_ref() {
                if let Ok(ip) = local_address_for(next) {
                    *cached = Some(next);
                    return Ok(ip);
                }
            }
        }
        return Err(());
    }
    let Ok(addrs) = (host, port).to_socket_addrs() else {
        return Err(());
    };
    let mut first = None;
    for addr in addrs {
        if first.is_none() {
            first = Some(addr);
        }
        if let Ok(ip) = local_address_for(addr) {
            *cached = Some(addr);
            return Ok(ip);
        }
    }
    if let Some(addr) = first {
        *cached = Some(addr);
    }
    Err(())
}

/// Background route watcher running on a dedicated thread. Dropping it stops polling promptly.
pub(crate) struct NetWatch {
    stop: mpsc::Sender<()>,
}

impl NetWatch {
    /// Starts polling the OS route toward `(host, port)` every `POLL_INTERVAL`.
    pub(crate) fn start(
        host: String,
        port: u16,
    ) -> Result<(Self, UnboundedReceiver<NetChange>), String> {
        let mut cached = None;
        Self::start_with_probe(
            POLL_INTERVAL,
            Box::new(move || probe_target(&host, port, &mut cached)),
        )
    }

    /// Starts polling with a caller-supplied probe closure and interval.
    pub(crate) fn start_with_probe(
        interval: Duration,
        mut probe: Box<dyn FnMut() -> Result<IpAddr, ()> + Send>,
    ) -> Result<(Self, UnboundedReceiver<NetChange>), String> {
        let (stop_tx, stop_rx) = mpsc::channel();
        let (tx, rx) = unbounded_channel();
        std::thread::Builder::new()
            .name("pylon net watch".into())
            .spawn(move || {
                let mut state = RouteState::Unknown;
                loop {
                    let sample = probe();
                    if let Some(change) = state.update(sample) {
                        debug!(?change, ?state, "network route changed");
                        if tx.send(change).is_err() {
                            return;
                        }
                    }
                    match stop_rx.recv_timeout(interval) {
                        Ok(()) | Err(RecvTimeoutError::Disconnected) => return,
                        Err(RecvTimeoutError::Timeout) => {}
                    }
                }
            })
            .map_err(|err| format!("no thread for network route watch: {err}"))?;
        Ok((Self { stop: stop_tx }, rx))
    }
}

impl Drop for NetWatch {
    fn drop(&mut self) {
        let _ = self.stop.send(());
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use super::*;

    #[test]
    fn route_state_tracks_offline_online_and_local_address_changes() {
        let ip_a: IpAddr = Ipv4Addr::new(192, 168, 1, 10).into();
        let ip_b: IpAddr = Ipv4Addr::new(10, 0, 0, 5).into();
        let mut state = RouteState::Unknown;

        // First healthy sample seeds baseline without emitting a duplicate Online transition.
        assert_eq!(state.update(Ok(ip_a)), None);
        assert_eq!(state.update(Ok(ip_a)), None);

        // Route disappears -> Offline once.
        assert_eq!(state.update(Err(())), Some(NetChange::Offline));
        assert_eq!(state.update(Err(())), None);

        // Route returns -> Online once.
        assert_eq!(state.update(Ok(ip_a)), Some(NetChange::Online));
        assert_eq!(state.update(Ok(ip_a)), None);

        // Local interface switches directly without an intermediate offline poll -> Online.
        assert_eq!(state.update(Ok(ip_b)), Some(NetChange::Online));
        assert_eq!(state.update(Ok(ip_b)), None);

        // Starting offline emits Offline immediately.
        let mut offline_start = RouteState::Unknown;
        assert_eq!(offline_start.update(Err(())), Some(NetChange::Offline));
    }

    #[test]
    fn target_host_port_prefers_explicit_overrides_and_handles_ipv6_and_ports() {
        assert_eq!(
            target_host_port(
                "loopback.test",
                Some("ws://127.0.0.1:41234/ws?v=1"),
                Some("http://127.0.0.1:41235"),
            ),
            Some(("127.0.0.1".into(), 41234))
        );
        assert_eq!(
            target_host_port("pylon.example.com:8443", None, None),
            Some(("pylon.example.com".into(), 8443))
        );
        assert_eq!(
            target_host_port("https://pylon.example.com/path", None, None),
            Some(("pylon.example.com".into(), 443))
        );
        assert_eq!(
            target_host_port("[::1]:9000", None, None),
            Some(("::1".into(), 9000))
        );
        assert_eq!(target_host_port("", None, None), None);
    }

    #[test]
    fn local_address_for_loopback_returns_loopback_without_sending() {
        let addr: SocketAddr = "127.0.0.1:443".parse().unwrap();
        let local = local_address_for(addr).unwrap();
        assert_eq!(local, IpAddr::V4(Ipv4Addr::LOCALHOST));
    }

    #[tokio::test]
    async fn net_watch_emits_offline_online_and_stops_cleanly_on_drop() {
        let ip_a: IpAddr = Ipv4Addr::new(192, 168, 1, 10).into();
        let ip_b: IpAddr = Ipv4Addr::new(10, 0, 0, 2).into();
        let step = Arc::new(AtomicUsize::new(0));
        let step_c = Arc::clone(&step);
        let (watch, mut rx) = NetWatch::start_with_probe(
            Duration::from_millis(20),
            Box::new(move || match step_c.fetch_add(1, Ordering::SeqCst) {
                0 => Ok(ip_a),
                1 => Err(()),
                2 => Err(()),
                3 => Ok(ip_a),
                _ => Ok(ip_b),
            }),
        )
        .unwrap();

        let first = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first, NetChange::Offline);

        let second = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(second, NetChange::Online);

        let third = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(third, NetChange::Online);

        drop(watch);
        let closed = tokio::time::timeout(Duration::from_secs(2), async {
            while rx.recv().await.is_some() {}
        })
        .await;
        assert!(
            closed.is_ok(),
            "net watch thread must exit promptly on drop"
        );
    }
}
