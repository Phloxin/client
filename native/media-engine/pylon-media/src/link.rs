// What every session shares toward one of the node's transports: the socket, ICE and DTLS (the
// node is ICE-lite and the DTLS server), and the I/O loop's reading and waiting.

use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket},
    time::{Duration, Instant},
};

use serde::Serialize;
use serde_json::Value;
use str0m::{
    Candidate, IceConnectionState, Input, Rtc,
    change::DirectApi,
    config::Fingerprint,
    ice::IceCreds,
    net::{Protocol, Receive},
};

use crate::{
    Error, IceState,
    wait::{RecvWait, Wake},
    wire::{self, RemoteTransport},
};

/// The longest the I/O loop sleeps.
pub(crate) const MAX_SLEEP: Duration = Duration::from_micros(200);

/// The local address that reaches `remote`.
fn local_address_for(remote: SocketAddr) -> Result<IpAddr, Error> {
    // Connecting a throwaway UDP socket picks the route and sends nothing.
    let unspecified: IpAddr = match remote {
        SocketAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
        SocketAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
    };
    let probe = UdpSocket::bind(SocketAddr::new(unspecified, 0)).map_err(|e| Error::io("bind", e))?;
    probe.connect(remote).map_err(|e| Error::io(&format!("route to {remote}"), e))?;
    Ok(probe.local_addr().map_err(|e| Error::io("local address", e))?.ip())
}

/// The OS refused to send toward the node because the route there is gone: the network went down,
/// or the address the session's socket is bound to was taken away. Told at once, without waiting
/// for ICE to find the path dead.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RouteLost {
    /// The OS's error.
    pub error: String,
    /// The OS now reaches the node from another local address: this socket never will again, and
    /// no ICE restart on it can help.
    pub address_gone: bool,
}

/// Whether the route toward the node is known to be gone, so that a loss is told once.
#[derive(Debug, Default)]
pub(crate) struct RouteWatch {
    lost: bool,
}

/// Whether a send that failed with `kind` failed because there is no route to the node: no
/// network, no route to it, or a local address that is no longer ours. Linux and Windows report
/// these alike through the standard library's kinds.
pub(crate) fn route_gone(kind: std::io::ErrorKind) -> bool {
    use std::io::ErrorKind;
    matches!(kind, ErrorKind::NetworkUnreachable | ErrorKind::HostUnreachable | ErrorKind::NetworkDown | ErrorKind::AddrNotAvailable)
}

/// A session's socket toward the node's transport, and the two host candidates of the pair.
pub(crate) struct Link {
    socket: UdpSocket,
    pub local: SocketAddr,
    local_candidate: Candidate,
    remote_candidate: Candidate,
}

impl Link {
    /// Binds a non-blocking socket on the local address that reaches the node's candidate `remote`.
    pub fn open(remote: SocketAddr) -> Result<Link, Error> {
        let local_ip = local_address_for(remote)?;
        let socket = UdpSocket::bind(SocketAddr::new(local_ip, 0)).map_err(|e| Error::io("bind", e))?;
        socket.set_nonblocking(true).map_err(|e| Error::io("non-blocking socket", e))?;
        let local = socket.local_addr().map_err(|e| Error::io("local address", e))?;
        let local_candidate = Candidate::host(local, "udp").map_err(|e| Error::invalid(format!("local candidate {local}: {e}")))?;
        let remote_candidate = Candidate::host(remote, "udp").map_err(|e| Error::invalid(format!("remote candidate {remote}: {e}")))?;
        Ok(Link { socket, local, local_candidate, remote_candidate })
    }

    /// Gives `rtc` the pair's two candidates.
    pub fn add_candidates(&self, rtc: &mut Rtc) {
        rtc.add_local_candidate(self.local_candidate.clone());
        rtc.add_remote_candidate(self.remote_candidate.clone());
    }

    /// Restarts ICE on the pair with the node's new credentials `remote`. A pair whose checks
    /// failed is gone from str0m by the time ICE reads disconnected, and one that still lives
    /// carries the old checks' history: the local candidate is dropped and given again, which
    /// pairs it afresh and checks it at once. (str0m takes a dropped local candidate back in its
    /// place; a dropped remote one would come back as a second copy, which the next restart
    /// could not drop.) DTLS and SRTP are untouched, and media keeps going to the same address
    /// in between.
    pub fn restart_ice(&self, rtc: &mut Rtc, remote: IceCreds) {
        rtc.direct_api().set_remote_ice_credentials(remote);
        self.recheck(rtc);
    }

    /// Pairs the candidates afresh and checks the pair at once, with the credentials ICE has: for
    /// a pair ICE gave up while its caller still waits for it (connecting, or restarting).
    pub fn recheck(&self, rtc: &mut Rtc) {
        rtc.direct_api().invalidate_candidate(&self.local_candidate);
        rtc.add_local_candidate(self.local_candidate.clone());
    }

    /// Sends one datagram. A failed send is left to ICE and the retransmissions.
    pub fn send(&self, data: &[u8], destination: SocketAddr) {
        let _ = self.socket.send_to(data, destination);
    }

    /// Sends one datagram as `send` does, and tells a send the OS refused because the route to
    /// the node is gone: once, until a send gets through again.
    pub fn send_watching(&self, data: &[u8], destination: SocketAddr, route: &mut RouteWatch) -> Option<RouteLost> {
        match self.socket.send_to(data, destination) {
            Ok(_) => {
                route.lost = false;
                None
            }
            Err(e) if route_gone(e.kind()) && !route.lost => {
                route.lost = true;
                // The OS picks the local address for the node again: one that is no longer ours,
                // or another one, means this socket can never reach it.
                let address_gone = local_address_for(destination).is_ok_and(|ip| ip != self.local.ip());
                Some(RouteLost { error: e.to_string(), address_gone })
            }
            Err(_) => None,
        }
    }

    /// Hands the packet waiting on the socket to `rtc`, or with none waiting waits until `timeout`,
    /// at most `MAX_SLEEP`.
    pub fn receive(&self, rtc: &mut Rtc, buffer: &mut [u8], timeout: Instant, now: Instant) -> Result<(), String> {
        // The socket is non-blocking and the wait is a sleep, because a socket read timeout
        // is rounded up to a kernel tick. With a tick of 1 ms the pacer fell behind and a
        // queue of over a second built up inside str0m.
        if !self.read(rtc, buffer)? {
            let wait = timeout.saturating_duration_since(now);
            crate::wait::until(&self.socket, now + wait.min(MAX_SLEEP));
        }
        Ok(())
    }

    /// Hands the packet waiting on the socket to `rtc`, or with none waiting blocks in `wait` until
    /// one comes, `wait` is woken, or `deadline`. For a loop without pacing, which `receive`'s
    /// short sleeps would only wake for nothing.
    pub fn receive_or_wait(&self, rtc: &mut Rtc, buffer: &mut [u8], wait: &RecvWait, deadline: Instant) -> Result<(), String> {
        if !self.read(rtc, buffer)? {
            wait.wait(&self.socket, deadline);
        }
        Ok(())
    }

    /// Blocks in `wait` until a datagram is waiting, `wait` is woken, or `deadline`.
    pub fn wait(&self, wait: &RecvWait, deadline: Instant) {
        wait.wait(&self.socket, deadline);
    }

    /// Asks the OS for a receive buffer of `bytes` on the socket, so that a burst of a picture's
    /// packets waits there while the loop is busy instead of being dropped. The OS may give less
    /// (Linux caps it at `net.core.rmem_max`). The size it has after, as the OS reports it.
    pub fn enlarge_receive_buffer(&self, bytes: usize) -> std::io::Result<usize> {
        socket_buffer::set_receive(&self.socket, bytes)?;
        socket_buffer::receive(&self.socket)
    }

    /// Hands the packet waiting on the socket to `rtc`. `false` when none is waiting.
    pub fn read(&self, rtc: &mut Rtc, buffer: &mut [u8]) -> Result<bool, String> {
        match self.socket.recv_from(buffer) {
            Ok((len, source)) => {
                // Something that is not STUN, DTLS, RTP or RTCP is not worth stopping for.
                if let Ok(receive) = Receive::new(Protocol::Udp, source, self.local, &buffer[..len]) {
                    rtc.handle_input(Input::Receive(Instant::now(), receive)).map_err(|e| format!("handle_input receive: {e}"))?;
                }
                Ok(true)
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(false),
            // An ICMP error from an earlier send. The node may come back, ICE decides. Windows
            // reports a port unreachable as `ConnectionReset` (WSAECONNRESET).
            Err(e) if matches!(e.kind(), std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::ConnectionReset) => Ok(true),
            Err(e) => Err(format!("socket: {e}")),
        }
    }

    /// The receiving loop's wait on this socket, and what wakes it.
    pub fn recv_wait(&self) -> Result<(RecvWait, Wake), Error> {
        RecvWait::new(&self.socket).map_err(|e| Error::io("the receive loop's wait", e))
    }
}

/// Starts ICE and DTLS toward the node's transport `remote`: the node is ICE-lite, so the session
/// controls, and the session is the DTLS client. Returns the session's DTLS parameters for
/// `ConnectTransport`.
pub(crate) fn connect(api: &mut DirectApi<'_>, remote: &RemoteTransport) -> Result<Value, Error> {
    api.set_ice_controlling(true);
    api.set_remote_ice_credentials(IceCreds {
        ufrag: remote.ufrag.clone(),
        pass: remote.pass.clone(),
    });
    api.set_remote_fingerprint(Fingerprint {
        hash_func: "sha-256".into(),
        bytes: remote.fingerprint.clone(),
    });
    api.start_dtls(true).map_err(|e| Error::invalid(format!("start DTLS: {e}")))?;
    let fingerprint = api.local_dtls_fingerprint();
    Ok(wire::dtls_parameters(&fingerprint.hash_func, &fingerprint.bytes))
}

/// The socket's receive buffer (`SO_RCVBUF`), which the standard library does not reach.
#[cfg(unix)]
mod socket_buffer {
    use std::{io, net::UdpSocket, os::fd::AsRawFd};

    pub fn set_receive(socket: &UdpSocket, bytes: usize) -> io::Result<()> {
        let value = libc::c_int::try_from(bytes).unwrap_or(libc::c_int::MAX);
        // SAFETY: an int option of the socket's own descriptor, from a value that outlives the call.
        let result = unsafe {
            libc::setsockopt(
                socket.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_RCVBUF,
                (&value as *const libc::c_int).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
        if result == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
    }

    pub fn receive(socket: &UdpSocket) -> io::Result<usize> {
        let mut value: libc::c_int = 0;
        let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        // SAFETY: an int option of the socket's own descriptor, into a value and length it owns.
        let result = unsafe { libc::getsockopt(socket.as_raw_fd(), libc::SOL_SOCKET, libc::SO_RCVBUF, (&mut value as *mut libc::c_int).cast(), &mut len) };
        if result == 0 { Ok(value.max(0) as usize) } else { Err(io::Error::last_os_error()) }
    }
}

#[cfg(windows)]
mod socket_buffer {
    use std::{io, net::UdpSocket, os::windows::io::AsRawSocket};

    use windows_sys::Win32::Networking::WinSock::{SO_RCVBUF, SOCKET, SOL_SOCKET, getsockopt, setsockopt};

    pub fn set_receive(socket: &UdpSocket, bytes: usize) -> io::Result<()> {
        let value = i32::try_from(bytes).unwrap_or(i32::MAX);
        // SAFETY: an int option of the socket's own handle, from a value that outlives the call.
        let result = unsafe { setsockopt(socket.as_raw_socket() as SOCKET, SOL_SOCKET, SO_RCVBUF, (&value as *const i32).cast(), std::mem::size_of::<i32>() as i32) };
        if result == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
    }

    pub fn receive(socket: &UdpSocket) -> io::Result<usize> {
        let mut value: i32 = 0;
        let mut len = std::mem::size_of::<i32>() as i32;
        // SAFETY: an int option of the socket's own handle, into a value and length it owns.
        let result = unsafe { getsockopt(socket.as_raw_socket() as SOCKET, SOL_SOCKET, SO_RCVBUF, (&mut value as *mut i32).cast(), &mut len) };
        if result == 0 { Ok(value.max(0) as usize) } else { Err(io::Error::last_os_error()) }
    }
}

pub(crate) fn ice_state(state: IceConnectionState) -> IceState {
    match state {
        IceConnectionState::New => IceState::New,
        IceConnectionState::Checking => IceState::Checking,
        IceConnectionState::Connected => IceState::Connected,
        IceConnectionState::Completed => IceState::Completed,
        IceConnectionState::Disconnected => IceState::Disconnected,
    }
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;

    use super::*;

    #[test]
    fn only_a_send_without_a_route_is_a_lost_route() {
        for kind in [ErrorKind::NetworkUnreachable, ErrorKind::HostUnreachable, ErrorKind::NetworkDown, ErrorKind::AddrNotAvailable] {
            assert!(route_gone(kind), "{kind:?}");
        }
        // A full buffer, the node's port closed (an ICMP error from an earlier send) or a
        // datagram too big say nothing of the route.
        for kind in [ErrorKind::WouldBlock, ErrorKind::ConnectionRefused, ErrorKind::ConnectionReset, ErrorKind::InvalidInput, ErrorKind::Interrupted, ErrorKind::Other] {
            assert!(!route_gone(kind), "{kind:?}");
        }
    }

    #[test]
    fn a_route_lost_is_told_once_until_a_send_gets_through() {
        let node = UdpSocket::bind("127.0.0.1:0").unwrap();
        let link = Link::open(node.local_addr().unwrap()).unwrap();
        let mut route = RouteWatch { lost: true };
        assert_eq!(link.send_watching(b"x", node.local_addr().unwrap(), &mut route), None);
        assert!(!route.lost, "a send that got through clears it");
    }
}
