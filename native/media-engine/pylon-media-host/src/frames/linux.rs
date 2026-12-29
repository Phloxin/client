// The frame channel's transport on Linux: one Unix socket of type SOCK_SEQPACKET. The window that
// shows the pictures listens on an abstract socket name of its own; `frame_channel` tells this
// process the name and it connects. The window accepts no other process, so it is this side that
// dials: the window checks who is at the other end against the pid it was told. One message is
// one picture, a JSON object with the planes' descriptors beside it as SCM_RIGHTS, in plane order;
// the window receives duplicates and ours close once sent, so nothing is kept per picture here.

use std::{
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    time::{Duration, Instant},
};

use pylon_media::video::decode::SurfaceHandle;

use super::{Handle, MAX_MESSAGE, PictureMessage, Plane, modifier_text};

/// The most descriptors one picture carries (two planes of NV12; room for a third).
const MAX_FDS: usize = 4;
/// The longest abstract socket name (`sun_path` less its leading zero byte).
const MAX_NAME: usize = 107;
/// How long `connect()` waits on a listener whose accept backlog is full before giving up.
const CONNECT_DEADLINE: Duration = Duration::from_millis(500);

/// One connection to the window's socket.
pub struct Transport {
    socket: OwnedFd,
}

impl Transport {
    /// Connects to the window's abstract socket `name`. A secret is Windows's: here there is none
    /// (the window checks the socket's credentials).
    pub fn connect(name: &str, secret: Option<&str>) -> io::Result<Transport> {
        if secret.is_some() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "a frame channel here has no secret"));
        }
        Ok(Transport { socket: connect_abstract(name)? })
    }

    /// Sends `picture` with the descriptors of `handle` beside it, without waiting: `WouldBlock`
    /// when the window has not taken the pictures before it.
    pub fn send(&self, picture: &PictureMessage, handle: SurfaceHandle) -> io::Result<()> {
        let SurfaceHandle::DmaBuf { modifier, planes, .. } = handle;
        if planes.len() > MAX_FDS {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "more planes than a picture carries"));
        }
        let described = Handle::Planes {
            modifier: modifier_text(modifier),
            planes: planes.iter().map(|p| Plane { offset: p.offset, stride: p.stride, size: p.size }).collect(),
        };
        let message = picture.to_bytes(&described);
        if message.len() > MAX_MESSAGE {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "a picture's message longer than the channel takes"));
        }
        let fds: Vec<RawFd> = planes.iter().map(|p| p.fd.as_raw_fd()).collect();
        // The window receives duplicates; ours close with `planes` after the send.
        send_with_fds(self.socket.as_raw_fd(), &message, &fds)
    }

    /// The next message from the window into `buffer`; `None` once the connection is over.
    /// Descriptors sent along with it (none are expected) are closed by the kernel, as no control
    /// data is asked for.
    pub fn recv(&self, buffer: &mut [u8]) -> Option<usize> {
        loop {
            // SAFETY: the buffer is writable for its length; MSG_TRUNC reports full datagram size
            // when a message exceeds `buffer.len()` so callers can detect and drop truncation.
            let n = unsafe { libc::recv(self.socket.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len(), libc::MSG_TRUNC) };
            if n > 0 {
                let n = n as usize;
                if n > buffer.len() {
                    tracing::warn!(received = n, capacity = buffer.len(), "frame channel: incoming message truncated");
                }
                return Some(n);
            }
            if n == 0 || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                return None;
            }
        }
    }

    /// Nothing is kept per picture here: the window owns the duplicates it received.
    pub fn forget(&self, _frame: u64) {}

    /// Ends the connection both ways: the reader's `recv` returns `None`.
    pub fn shutdown(&self) {
        // SAFETY: shutdown of a socket this transport holds open.
        unsafe { libc::shutdown(self.socket.as_raw_fd(), libc::SHUT_RDWR) };
    }
}

/// Sets `SO_SNDTIMEO` on `fd`; `Duration::ZERO` restores the default unbounded timeout.
fn set_send_timeout(fd: RawFd, timeout: Duration) -> io::Result<()> {
    let tv = libc::timeval {
        tv_sec: timeout.as_secs() as libc::time_t,
        tv_usec: timeout.subsec_micros() as libc::suseconds_t,
    };
    // SAFETY: `tv` is a valid timeval for `SO_SNDTIMEO` on an open socket descriptor.
    let rc = unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_SNDTIMEO,
            (&tv as *const libc::timeval).cast(),
            std::mem::size_of::<libc::timeval>() as libc::socklen_t,
        )
    };
    if rc == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// A SOCK_SEQPACKET socket connected to the abstract Unix socket `name`, bounded by
/// `CONNECT_DEADLINE` so a stalled listener with a full accept backlog cannot block the caller.
fn connect_abstract(name: &str) -> io::Result<OwnedFd> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_NAME || !bytes.iter().all(u8::is_ascii_graphic) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a frame channel name"));
    }
    // SAFETY: a new socket, owned from here on.
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: as above.
    let socket = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: an all-zero sockaddr_un is valid; the name goes after the leading zero byte that
    // makes it abstract, and fits (checked above).
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    for (i, byte) in bytes.iter().enumerate() {
        address.sun_path[1 + i] = *byte as libc::c_char;
    }
    let length = (std::mem::size_of::<libc::sa_family_t>() + 1 + bytes.len()) as libc::socklen_t;
    let deadline = Instant::now() + CONNECT_DEADLINE;
    loop {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) else {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "frame channel connect timed out"));
        };
        // Linux AF_UNIX `connect()` honors `SO_SNDTIMEO` when waiting for a full accept backlog
        // without busy-looping; clamp up to 1 us so a tiny remainder never sets {0, 0} (infinite).
        set_send_timeout(fd, remaining.max(Duration::from_micros(1)))?;
        // SAFETY: the address is a valid sockaddr_un of `length` bytes.
        if unsafe { libc::connect(fd, (&address as *const libc::sockaddr_un).cast(), length) } == 0 {
            set_send_timeout(fd, Duration::ZERO)?;
            return Ok(socket);
        }
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        if error.kind() == io::ErrorKind::WouldBlock {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "frame channel connect timed out"));
        }
        return Err(error);
    }
}

/// `sendmsg` of one SEQPACKET message with SCM_RIGHTS, non-blocking.
fn send_with_fds(socket: RawFd, message: &[u8], fds: &[RawFd]) -> io::Result<()> {
    let mut iov = libc::iovec { iov_base: message.as_ptr() as *mut libc::c_void, iov_len: message.len() };
    // Room for the largest control message, aligned for cmsghdr.
    let mut control = [0u64; 8];
    // SAFETY: the header points at the iovec and the control buffer, which outlive the call; the
    // control message is written inside the buffer's size, which CMSG_SPACE says fits.
    unsafe {
        let mut header: libc::msghdr = std::mem::zeroed();
        header.msg_iov = &mut iov;
        header.msg_iovlen = 1;
        if !fds.is_empty() {
            let payload = std::mem::size_of_val(fds) as u32;
            header.msg_control = control.as_mut_ptr().cast();
            header.msg_controllen = libc::CMSG_SPACE(payload) as usize;
            let cmsg = libc::CMSG_FIRSTHDR(&header);
            (*cmsg).cmsg_level = libc::SOL_SOCKET;
            (*cmsg).cmsg_type = libc::SCM_RIGHTS;
            (*cmsg).cmsg_len = libc::CMSG_LEN(payload) as usize;
            std::ptr::copy_nonoverlapping(fds.as_ptr(), libc::CMSG_DATA(cmsg).cast::<RawFd>(), fds.len());
        }
        loop {
            let sent = libc::sendmsg(socket, &header, libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL);
            if sent >= 0 {
                return Ok(());
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }
}

/// The window's end for tests: a listening abstract socket, its connections, and what comes on
/// them. Also used by the host's own tests of what goes out on the channel.
#[cfg(test)]
pub mod window {
    use std::{
        os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        sync::atomic::{AtomicU64, Ordering},
    };

    use super::MAX_MESSAGE;

    /// A listening abstract socket of a name no other test uses.
    pub struct Listener {
        socket: OwnedFd,
        pub name: String,
    }

    impl Listener {
        pub fn new() -> Listener {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let name = format!("pylon-frames-test-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
            // SAFETY: a new socket, bound to an abstract name and listened on.
            unsafe {
                let fd = libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0);
                assert!(fd >= 0);
                let socket = OwnedFd::from_raw_fd(fd);
                let mut address: libc::sockaddr_un = std::mem::zeroed();
                address.sun_family = libc::AF_UNIX as libc::sa_family_t;
                for (i, byte) in name.bytes().enumerate() {
                    address.sun_path[1 + i] = byte as libc::c_char;
                }
                let length = (size_of::<libc::sa_family_t>() + 1 + name.len()) as libc::socklen_t;
                assert_eq!(libc::bind(fd, (&address as *const libc::sockaddr_un).cast(), length), 0);
                assert_eq!(libc::listen(fd, 4), 0);
                Listener { socket, name }
            }
        }

        pub fn accept(&self) -> OwnedFd {
            // SAFETY: accept on a listening socket; the new descriptor is owned from here on.
            unsafe {
                let fd = libc::accept4(self.socket.as_raw_fd(), std::ptr::null_mut(), std::ptr::null_mut(), libc::SOCK_CLOEXEC);
                assert!(fd >= 0);
                OwnedFd::from_raw_fd(fd)
            }
        }
    }

    /// Receives one message and the descriptors beside it on the window's end.
    pub fn recv(host: &OwnedFd) -> (Vec<u8>, Vec<OwnedFd>) {
        let mut buffer = vec![0u8; MAX_MESSAGE];
        let mut control = [0u64; 8];
        let mut iov = libc::iovec { iov_base: buffer.as_mut_ptr().cast(), iov_len: buffer.len() };
        // SAFETY: the header points at live buffers; received descriptors are taken over once.
        unsafe {
            let mut header: libc::msghdr = std::mem::zeroed();
            header.msg_iov = &mut iov;
            header.msg_iovlen = 1;
            header.msg_control = control.as_mut_ptr().cast();
            header.msg_controllen = size_of_val(&control);
            let n = libc::recvmsg(host.as_raw_fd(), &mut header, libc::MSG_CMSG_CLOEXEC);
            assert!(n > 0);
            buffer.truncate(n as usize);
            let mut fds = Vec::new();
            let mut cmsg = libc::CMSG_FIRSTHDR(&header);
            while !cmsg.is_null() {
                if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                    let count = ((*cmsg).cmsg_len - libc::CMSG_LEN(0) as usize) / size_of::<RawFd>();
                    let data = libc::CMSG_DATA(cmsg).cast::<RawFd>();
                    for i in 0..count {
                        fds.push(OwnedFd::from_raw_fd(*data.add(i)));
                    }
                }
                cmsg = libc::CMSG_NXTHDR(&header, cmsg);
            }
            (buffer, fds)
        }
    }

    pub fn send(host: &OwnedFd, message: &[u8]) {
        // SAFETY: a plain send on a live socket.
        assert_eq!(unsafe { libc::send(host.as_raw_fd(), message.as_ptr().cast(), message.len(), 0) }, message.len() as isize);
    }
}

#[cfg(test)]
mod tests {
    use std::{
        os::fd::{AsRawFd, OwnedFd},
        sync::mpsc,
        time::Duration,
    };

    use pylon_media::video::decode::DmaBufPlaneHandle;
    use serde_json::Value;

    use super::{
        super::*,
        MAX_NAME,
        window::{self, Listener},
    };

    /// A channel connected to a fresh window end.
    fn connected() -> (FrameChannel, OwnedFd) {
        let listener = Listener::new();
        let channel = FrameChannel::new();
        channel.connect(&Target { name: listener.name.clone(), secret: None }).unwrap();
        (channel, listener.accept())
    }

    /// A lease that says how it came back.
    struct Told {
        sink: SinkId,
        frame: u64,
        tell: mpsc::Sender<(u64, Returned)>,
    }

    impl Lease for Told {
        fn sink(&self) -> SinkId {
            self.sink
        }
        fn returned(self: Box<Self>, how: Returned) {
            let _ = self.tell.send((self.frame, how));
        }
    }

    fn told(sink: u64, frame: u64, tell: &mpsc::Sender<(u64, Returned)>) -> Box<dyn Lease> {
        Box::new(Told { sink: SinkId(sink), frame, tell: tell.clone() })
    }

    fn next(returns: &mpsc::Receiver<(u64, Returned)>) -> (u64, Returned) {
        returns.recv_timeout(Duration::from_secs(5)).expect("a lease came back")
    }

    fn picture(sink: u64, frame: u64) -> PictureMessage {
        PictureMessage {
            sink,
            frame,
            width: 320,
            height: 192,
            visible: Rect { x: 0, y: 0, width: 320, height: 180 },
            format: "nv12",
            color_space: ColorSpace { primaries: 1, transfer: 1, matrix: 1, full_range: false },
            timestamp_us: frame * 1000,
            test: None,
        }
    }

    /// A handle whose planes are descriptors of the given files.
    fn handle_of(files: &[&str]) -> SurfaceHandle {
        let planes = files
            .iter()
            .enumerate()
            .map(|(i, path)| DmaBufPlaneHandle { fd: OwnedFd::from(std::fs::File::open(path).unwrap()), offset: i as u32 * 100, stride: 320, size: 100 })
            .collect();
        SurfaceHandle::DmaBuf { fourcc: 0x3231_564e, modifier: 0, planes }
    }

    fn no_planes() -> SurfaceHandle {
        SurfaceHandle::DmaBuf { fourcc: 0x3231_564e, modifier: 0, planes: Vec::new() }
    }

    #[test]
    fn a_picture_arrives_with_its_descriptors_in_plane_order_and_its_handle_describes_them() {
        let (channel, host) = connected();
        let (tell, _returns) = mpsc::channel();
        channel.send(&picture(1, 7), handle_of(&["/dev/null", "/proc/self/stat"]), told(1, 7, &tell)).unwrap();
        let (got, fds) = window::recv(&host);
        let message: Value = serde_json::from_slice(&got).unwrap();
        assert_eq!(message["picture"]["frame"], 7);
        assert_eq!(message["picture"]["handle"]["modifier"], "0x0000000000000000");
        assert_eq!(message["picture"]["handle"]["planes"][1]["offset"], 100);
        assert_eq!(fds.len(), 2);
        let target = |fd: &OwnedFd| std::fs::read_link(format!("/proc/self/fd/{}", fd.as_raw_fd())).unwrap();
        assert_eq!(target(&fds[0]), std::path::PathBuf::from("/dev/null"));
        assert!(target(&fds[1]).to_string_lossy().ends_with("/stat"));
        assert_eq!(channel.held(), 1);
    }

    #[test]
    fn with_no_connection_a_picture_is_refused_and_its_lease_comes_back() {
        let channel = FrameChannel::new();
        let (tell, returns) = mpsc::channel();
        assert!(!channel.is_open());
        assert_eq!(channel.send(&picture(1, 1), no_planes(), told(1, 1, &tell)), Err(SendError::Closed));
        assert_eq!(next(&returns), (1, Returned::NotSent));
        assert_eq!(channel.held(), 0);
    }

    #[test]
    fn a_name_nobody_listens_on_or_that_is_not_a_name_is_refused() {
        let channel = FrameChannel::new();
        let at = |name: &str| Target { name: name.into(), secret: None };
        assert!(channel.connect(&at("pylon-frames-nobody-listens-here")).is_err());
        assert_eq!(channel.connect(&at("")).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert_eq!(channel.connect(&at("with space")).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert_eq!(channel.connect(&at(&"x".repeat(MAX_NAME + 1))).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert_eq!(channel.connect(&at("")).unwrap_err().to_string(), "not a frame channel name");
        assert!(!channel.is_open());
    }

    #[test]
    fn a_full_channel_refuses_without_waiting_and_gives_the_lease_back() {
        let (channel, _host) = connected();
        let (tell, returns) = mpsc::channel();
        let mut behind = None;
        for frame in 0..100_000 {
            let mut message = picture(1, frame);
            // Some 1 KiB a message.
            message.test = Some(Value::String("x".repeat(900)));
            match channel.send(&message, no_planes(), told(1, frame, &tell)) {
                Ok(()) => {}
                Err(SendError::Behind) => {
                    behind = Some(frame);
                    break;
                }
                Err(SendError::Closed) => panic!("closed"),
            }
        }
        let behind = behind.expect("the channel filled up");
        assert_eq!(next(&returns), (behind, Returned::NotSent));
        assert_eq!(channel.held(), behind as usize);
    }

    #[test]
    fn a_release_returns_the_lease_once() {
        let (channel, host) = connected();
        let (tell, returns) = mpsc::channel();
        for frame in [3, 4, 5] {
            channel.send(&picture(1, frame), no_planes(), told(1, frame, &tell)).unwrap();
        }
        window::send(&host, br#"{"release":{"frames":[3,4]}}"#);
        window::send(&host, br#"{"release":{"frame":3}}"#);
        window::send(&host, br#"{"release":{"frame":99}}"#);
        window::send(&host, br#"{"release":{"frame":5}}"#);
        let mut got = vec![next(&returns), next(&returns), next(&returns)];
        got.sort_by_key(|(frame, _)| *frame);
        assert_eq!(got, vec![(3, Returned::Released), (4, Returned::Released), (5, Returned::Released)]);
        assert!(returns.recv_timeout(Duration::from_millis(200)).is_err());
        assert_eq!(channel.held(), 0);
    }

    #[test]
    fn when_the_window_end_closes_every_picture_it_holds_is_let_go_and_the_channel_is_closed() {
        let (channel, host) = connected();
        let (tell, returns) = mpsc::channel();
        channel.send(&picture(1, 1), no_planes(), told(1, 1, &tell)).unwrap();
        channel.send(&picture(2, 2), no_planes(), told(2, 2, &tell)).unwrap();
        drop(host);
        let mut got = vec![next(&returns), next(&returns)];
        got.sort_by_key(|(frame, _)| *frame);
        assert_eq!(got, vec![(1, Returned::ConnectionClosed), (2, Returned::ConnectionClosed)]);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while channel.is_open() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!channel.is_open());
        assert_eq!(channel.send(&picture(1, 3), no_planes(), told(1, 3, &tell)), Err(SendError::Closed));
        assert_eq!(next(&returns), (3, Returned::NotSent));
    }

    #[test]
    fn closing_the_channel_lets_go_of_its_pictures() {
        let (channel, _host) = connected();
        let (tell, returns) = mpsc::channel();
        channel.send(&picture(1, 1), no_planes(), told(1, 1, &tell)).unwrap();
        channel.close();
        assert!(!channel.is_open());
        assert_eq!(next(&returns), (1, Returned::ConnectionClosed));
    }

    #[test]
    fn a_new_connection_replaces_the_old_and_only_the_old_ones_pictures_are_let_go() {
        let (channel, old_host) = connected();
        let (tell, returns) = mpsc::channel();
        channel.send(&picture(1, 1), no_planes(), told(1, 1, &tell)).unwrap();
        let listener = Listener::new();
        channel.connect(&Target { name: listener.name.clone(), secret: None }).unwrap();
        let host = listener.accept();
        channel.send(&picture(1, 2), no_planes(), told(1, 2, &tell)).unwrap();
        assert_eq!(next(&returns), (1, Returned::ConnectionClosed));
        let _ = window::recv(&host);
        drop(old_host);
        window::send(&host, br#"{"release":{"frame":2}}"#);
        assert_eq!(next(&returns), (2, Returned::Released));
        assert!(channel.is_open());
    }

    #[test]
    fn a_sinks_pictures_are_let_go_when_it_is_removed_and_the_others_kept() {
        let (channel, host) = connected();
        let (tell, returns) = mpsc::channel();
        channel.send(&picture(7, 1), no_planes(), told(7, 1, &tell)).unwrap();
        channel.send(&picture(8, 2), no_planes(), told(8, 2, &tell)).unwrap();
        assert_eq!(channel.held_of(SinkId(7)), 1);
        assert_eq!(channel.sink_removed(SinkId(7)), 1);
        assert_eq!(next(&returns), (1, Returned::SinkRemoved));
        assert_eq!((channel.held_of(SinkId(7)), channel.held_of(SinkId(8))), (0, 1));
        // A release of a picture let go already is ignored.
        window::send(&host, br#"{"release":{"frames":[1,2]}}"#);
        assert_eq!(next(&returns), (2, Returned::Released));
        assert!(returns.recv_timeout(Duration::from_millis(200)).is_err());
    }

    #[test]
    fn a_secret_is_not_taken_here() {
        let listener = Listener::new();
        let error = FrameChannel::new().connect(&Target { name: listener.name.clone(), secret: Some("0".repeat(32)) }).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn removing_old_sink_id_does_not_release_new_sink_with_same_external_number() {
        let (channel, _host) = connected();
        let (tell, returns) = mpsc::channel();
        // Both frames share external wire sink number 1, but belong to distinct internal SinkIds.
        channel.send(&picture(1, 10), no_planes(), told(100, 10, &tell)).unwrap();
        channel.send(&picture(1, 11), no_planes(), told(101, 11, &tell)).unwrap();
        assert_eq!(channel.sink_removed(SinkId(100)), 1);
        assert_eq!(next(&returns), (10, Returned::SinkRemoved));
        assert_eq!(channel.held_of(SinkId(100)), 0);
        assert_eq!(channel.held_of(SinkId(101)), 1);
    }

    #[test]
    fn large_batched_release_over_4096_bytes_releases_all_leases() {
        let (channel, host) = connected();
        let (tell, returns) = mpsc::channel();
        let count = 1500u64;
        for frame in 1..=count {
            channel.send(&picture(1, frame), no_planes(), told(1, frame, &tell)).unwrap();
            let _ = window::recv(&host);
        }
        let frames: Vec<u64> = (1..=count).collect();
        let payload = serde_json::to_vec(&serde_json::json!({ "release": { "frames": frames } })).unwrap();
        assert!(payload.len() > 4096, "payload must exceed legacy 4096-byte buffer (got {})", payload.len());
        window::send(&host, &payload);
        let mut released = 0u64;
        while released < count {
            match returns.recv_timeout(Duration::from_secs(2)) {
                Ok((_, Returned::Released)) => released += 1,
                Ok((frame, how)) => panic!("unexpected return for frame {frame}: {how:?}"),
                Err(_) => panic!("timed out after releasing {released}/{count} leases (held={})", channel.held()),
            }
        }
        assert_eq!(channel.held(), 0);
    }

    #[test]
    fn connect_to_a_stalled_listener_with_a_full_backlog_fails_within_its_deadline() {
        use std::{
            os::fd::FromRawFd,
            sync::atomic::{AtomicU64, Ordering},
            time::Instant,
        };

        static NEXT: AtomicU64 = AtomicU64::new(0);
        let name = format!("pylon-frames-stalled-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));

        let build_addr = |name: &str| {
            // SAFETY: zeroed sockaddr_un with abstract name after leading NUL byte.
            let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
            address.sun_family = libc::AF_UNIX as libc::sa_family_t;
            for (i, byte) in name.bytes().enumerate() {
                address.sun_path[1 + i] = byte as libc::c_char;
            }
            let length = (size_of::<libc::sa_family_t>() + 1 + name.len()) as libc::socklen_t;
            (address, length)
        };

        let (address, length) = build_addr(&name);
        // SAFETY: bind and listen with backlog 1, never calling accept.
        let listener = unsafe {
            let fd = libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0);
            assert!(fd >= 0);
            let sock = OwnedFd::from_raw_fd(fd);
            assert_eq!(libc::bind(fd, (&address as *const libc::sockaddr_un).cast(), length), 0);
            assert_eq!(libc::listen(fd, 1), 0);
            sock
        };

        // Fill the listener's accept backlog using non-blocking connects until the kernel reports
        // EAGAIN/EWOULDBLOCK, keeping the queued client sockets alive so the backlog stays full.
        let mut fillers = Vec::new();
        let mut backlog_full = false;
        for _ in 0..32 {
            // SAFETY: non-blocking AF_UNIX SOCK_SEQPACKET connect to the bound abstract socket.
            let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC, 0) };
            assert!(fd >= 0);
            let client = unsafe { OwnedFd::from_raw_fd(fd) };
            let rc = unsafe { libc::connect(client.as_raw_fd(), (&address as *const libc::sockaddr_un).cast(), length) };
            if rc == 0 {
                fillers.push(client);
            } else {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::WouldBlock {
                    backlog_full = true;
                    break;
                }
                panic!("unexpected error while filling backlog: {err}");
            }
        }
        assert!(backlog_full, "listener backlog never filled after {} connects", fillers.len());

        let channel = FrameChannel::new();
        let target = Target { name, secret: None };
        let (done_tx, done_rx) = mpsc::channel();
        let began = Instant::now();
        let channel_bg = channel.clone();
        let join = std::thread::spawn(move || {
            let result = channel_bg.connect(&target);
            let _ = done_tx.send((result, began.elapsed()));
        });

        let max_wait = super::CONNECT_DEADLINE * 6;
        let outcome = done_rx.recv_timeout(max_wait);
        // Close the stalled listener before asserting so a blocked connect unblocks and exits.
        drop(listener);
        drop(fillers);
        let _ = join.join();

        let (result, elapsed) = outcome.unwrap_or_else(|_| {
            panic!("FrameChannel::connect blocked past {max_wait:?} on a stalled listener with a full backlog")
        });
        let err = result.expect_err("connect to stalled listener unexpectedly succeeded");
        assert_eq!(err.kind(), io::ErrorKind::TimedOut, "unexpected connect error: {err}");
        assert!(!channel.is_open(), "channel must remain closed after a timed-out connect");
        let min_wait = super::CONNECT_DEADLINE * 4 / 5;
        assert!(
            elapsed >= min_wait && elapsed < max_wait,
            "connect returned in {elapsed:?}, expected within [{min_wait:?}, {max_wait:?}) around the {:?} deadline",
            super::CONNECT_DEADLINE,
        );
    }
}
