// The frame channel's sidecar end (PROTOCOL.md, "The frame channel"): pictures out to the window
// that shows them, releases back from it. This file is what every system shares: the picture's
// message, the pictures held with their leases until the window releases them, the releases, and
// `FrameChannelOutput`, the presenter's output onto the channel. How a picture's handles reach the
// window and how the channel is connected is the system's own `Transport`: on Linux an abstract
// Unix socket of type SOCK_SEQPACKET with the planes' descriptors beside each message
// (`frames/linux.rs`).
//
// A picture is sent without waiting: a window that is behind or gone loses the picture, which is
// counted, and the voice never waits on it. Until its release the picture's lease stays here, so
// nothing writes into its surface. One connection at a time; a new `frame_channel` replaces it.
// When a connection ends, every picture it carried is let go: nobody is left to release them, and
// whatever the window still shows keeps its memory through its own imports.
//
// Plaintext pictures never pass through here: only their handles and description.
//
// Linux has the only transport yet: elsewhere what only a transport or the synthetic source uses
// is not used until a transport is in.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::{
    collections::HashMap,
    io,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use pylon_media::{
    SinkId,
    video::{
        decode::{DecodedFrame, SurfaceHandle},
        present::{FrameOutput, PresentedFrame},
    },
};
use serde::Serialize;
use serde_json::Value;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as transport;

/// The largest message either way.
pub const MAX_MESSAGE: usize = 65_536;

/// Whether this sidecar hands pictures out on this system: whether `hello` says `video`, and
/// `frame_channel` connects. The one place that decides it; nothing else asks the system. Off
/// until a system's transport is built and has been shown to work there.
pub const PICTURES_HANDED_OUT: bool = cfg!(target_os = "linux");

/// The refusal of a `frame_channel` whose body is not the system's.
#[cfg(not(target_os = "windows"))]
pub const BODY_REFUSAL: &str = "frame_channel: the body is {\"name\": <the host's socket name>}";
#[cfg(target_os = "windows")]
pub const BODY_REFUSAL: &str = "frame_channel: the body is {\"name\": <the window's pipe name>, \"secret\": <32 lowercase hex digits>}";

/// The refusal of every `frame_channel` where no picture is handed out.
pub const NOT_HERE: &str = "frame_channel: pictures are not handed out on this system";

/// Where a channel connects to, as `frame_channel` names it.
#[derive(Clone, PartialEq, Eq)]
pub struct Target {
    pub name: String,
    /// Windows only: what the voice process writes first, which the window checks.
    pub secret: Option<String>,
}

impl std::fmt::Debug for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Target").field("name", &self.name).finish_non_exhaustive()
    }
}

/// `frame_channel`'s body as this system takes it: `{"name"}`, and on Windows `{"name", "secret"}`
/// with 32 lowercase hex digits; anything else is refused with `BODY_REFUSAL`.
pub fn target(body: &Value) -> Option<Target> {
    let object = body.as_object()?;
    let name = object.get("name")?.as_str()?.to_owned();
    if cfg!(target_os = "windows") {
        let secret = object.get("secret")?.as_str()?;
        let hex = secret.len() == 32 && secret.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        (object.len() == 2 && hex).then(|| Target { name, secret: Some(secret.to_owned()) })
    } else {
        (object.len() == 1).then_some(Target { name, secret: None })
    }
}

/// Why a picture was not sent.
#[derive(Debug, PartialEq, Eq)]
pub enum SendError {
    /// The window has not taken the pictures before it yet (the channel's buffer is full).
    Behind,
    /// There is no connection, or it closed.
    Closed,
}

/// How a picture's lease came back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Returned {
    /// The window released it.
    Released,
    /// Its connection ended before the window released it.
    ConnectionClosed,
    /// Its sink went before the window released it.
    SinkRemoved,
    /// It was never sent (`send` failed).
    NotSent,
}

/// What keeps a picture's surface while the window holds it, and is told when it comes back.
pub trait Lease: Send + 'static {
    /// The internal monotonic sink identifier the picture belongs to.
    fn sink(&self) -> SinkId;
    /// The picture is no longer the window's; dropping the lease gives the surface back.
    fn returned(self: Box<Self>, how: Returned);
}

#[derive(Clone)]
struct Connection {
    id: u64,
    transport: Arc<transport::Transport>,
}

struct HeldPicture {
    connection: u64,
    lease: Box<dyn Lease>,
}

#[derive(Default)]
struct Shared {
    current: Mutex<Option<Connection>>,
    held: Mutex<HashMap<u64, HeldPicture>>,
    connections: AtomicU64,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// The sidecar's end of the channel. Clone shares it. Until `connect` succeeds every picture is
/// refused as `Closed`.
#[derive(Clone, Default)]
pub struct FrameChannel {
    shared: Arc<Shared>,
}

impl FrameChannel {
    pub fn new() -> FrameChannel {
        FrameChannel::default()
    }

    /// Connects to the window's channel at `target` and makes it the channel, in place of any
    /// before it (whose pictures are let go once its reader sees it end).
    pub fn connect(&self, target: &Target) -> io::Result<()> {
        let transport = Arc::new(transport::Transport::connect(&target.name, target.secret.as_deref())?);
        let connection = Connection { id: self.shared.connections.fetch_add(1, Ordering::Relaxed) + 1, transport };
        let shared = self.shared.clone();
        let reader = connection.clone();
        std::thread::Builder::new().name("pylon-media frame releases".into()).spawn(move || read_releases(&shared, &reader))?;
        let before = lock(&self.shared.current).replace(connection);
        if let Some(before) = before {
            before.transport.shutdown();
        }
        Ok(())
    }

    pub fn is_open(&self) -> bool {
        lock(&self.shared.current).is_some()
    }

    /// Sends `picture` with its surface's `handle`, without waiting, and holds `lease` until the
    /// window releases it. When it cannot be sent the lease comes back at once
    /// (`Returned::NotSent`).
    pub fn send(&self, picture: &PictureMessage, handle: SurfaceHandle, lease: Box<dyn Lease>) -> Result<(), SendError> {
        let connection = lock(&self.shared.current).clone();
        let Some(connection) = connection else {
            lease.returned(Returned::NotSent);
            return Err(SendError::Closed);
        };
        let frame = picture.frame;
        // Held before it is sent, so its release can never come first. Should the connection
        // have ended meanwhile, the send below fails and takes it back.
        lock(&self.shared.held).insert(frame, HeldPicture { connection: connection.id, lease });
        let error = match connection.transport.send(picture, handle) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => SendError::Behind,
            Err(e) => {
                tracing::debug!(error = %e, "frame channel: a picture could not be sent");
                // Its reader then sees the end and lets go of what the connection carried.
                connection.transport.shutdown();
                SendError::Closed
            }
        };
        let taken = lock(&self.shared.held).remove(&frame);
        if let Some(held) = taken {
            held.lease.returned(Returned::NotSent);
        }
        Err(error)
    }

    /// Lets go of every picture of `sink` the window holds (the sidecar waits for no release of a
    /// sink removed).
    pub fn sink_removed(&self, sink: SinkId) -> usize {
        let gone: Vec<HeldPicture> = {
            let mut held = lock(&self.shared.held);
            let frames: Vec<u64> = held.iter().filter(|(_, h)| h.lease.sink() == sink).map(|(frame, _)| *frame).collect();
            frames.into_iter().filter_map(|frame| held.remove(&frame)).collect()
        };
        let count = gone.len();
        for held in gone {
            held.lease.returned(Returned::SinkRemoved);
        }
        count
    }

    /// How many pictures of `sink` the window holds.
    pub fn held_of(&self, sink: SinkId) -> usize {
        lock(&self.shared.held).values().filter(|h| h.lease.sink() == sink).count()
    }

    /// How many pictures the window holds in all.
    pub fn held(&self) -> usize {
        lock(&self.shared.held).len()
    }

    /// Ends the channel there is, if any: its pictures are let go as at any end.
    pub fn close(&self) {
        let current = lock(&self.shared.current).take();
        if let Some(connection) = current {
            connection.transport.shutdown();
        }
    }
}

impl Shared {
    fn release(&self, frame: u64, connection: u64) {
        let taken = {
            let mut held = lock(&self.held);
            if held.get(&frame).is_some_and(|h| h.connection == connection) { held.remove(&frame) } else { None }
        };
        if let Some(held) = taken {
            held.lease.returned(Returned::Released);
        }
    }
}

/// A connection's reader: its releases, then, once it ends, every picture it still carried let
/// go.
fn read_releases(shared: &Shared, connection: &Connection) {
    let mut buffer = vec![0u8; MAX_MESSAGE];
    while let Some(n) = connection.transport.recv(&mut buffer) {
        if n > buffer.len() {
            tracing::warn!(received = n, capacity = buffer.len(), "frame channel: dropped truncated release message");
            continue;
        }
        match parse_release(&buffer[..n]) {
            Some(frames) => {
                for frame in frames {
                    // What the transport keeps for a picture goes at its release, whether or not
                    // the picture is still held here (its sink may have gone).
                    connection.transport.forget(frame);
                    shared.release(frame, connection.id);
                }
            }
            None => tracing::warn!("frame channel: a message that is not a release"),
        }
    }
    {
        let mut current = lock(&shared.current);
        if current.as_ref().is_some_and(|c| c.id == connection.id) {
            *current = None;
        }
    }
    connection.transport.shutdown();
    let gone: Vec<HeldPicture> = {
        let mut held = lock(&shared.held);
        let frames: Vec<u64> = held.iter().filter(|(_, h)| h.connection == connection.id).map(|(frame, _)| *frame).collect();
        frames.into_iter().filter_map(|frame| held.remove(&frame)).collect()
    };
    tracing::info!(dropped = gone.len(), "frame channel closed");
    for held in gone {
        held.lease.returned(Returned::ConnectionClosed);
    }
}

/// A picture's description, as it goes on the channel (PROTOCOL.md's fields), but for its
/// `handle`, which the transport writes.
#[derive(Debug, Serialize)]
pub struct PictureMessage {
    pub sink: u64,
    pub frame: u64,
    pub width: u32,
    pub height: u32,
    pub visible: Rect,
    pub format: &'static str,
    pub color_space: ColorSpace,
    pub timestamp_us: u64,
    /// What the synthetic picture source adds; absent otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub test: Option<Value>,
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// ITU-T H.273 code points.
#[derive(Clone, Copy, Debug, Serialize)]
pub struct ColorSpace {
    pub primaries: u8,
    pub transfer: u8,
    pub matrix: u8,
    pub full_range: bool,
}

/// A picture's `handle` on the channel.
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum Handle {
    /// DMA-BUF planes, one per descriptor sent beside the message, in the same order.
    Planes { modifier: String, planes: Vec<Plane> },
    /// The value of an NT handle duplicated into the window's process: what the Windows transport
    /// writes.
    #[cfg_attr(not(windows), allow(dead_code))]
    NtHandle { nt_handle: u64 },
}

#[derive(Debug, Serialize)]
pub struct Plane {
    pub offset: u32,
    pub stride: u32,
    pub size: u32,
}

impl PictureMessage {
    /// The message with `handle`, as one JSON object.
    pub fn to_bytes(&self, handle: &Handle) -> Vec<u8> {
        #[derive(Serialize)]
        struct Described<'a> {
            #[serde(flatten)]
            picture: &'a PictureMessage,
            handle: &'a Handle,
        }
        #[derive(Serialize)]
        struct Wrapped<'a> {
            picture: Described<'a>,
        }
        serde_json::to_vec(&Wrapped { picture: Described { picture: self, handle } }).unwrap_or_default()
    }
}

pub fn modifier_text(modifier: u64) -> String {
    format!("0x{modifier:016x}")
}

/// The frames a release message names; `None` for anything else.
pub fn parse_release(message: &[u8]) -> Option<Vec<u64>> {
    let value: Value = serde_json::from_slice(message).ok()?;
    let release = value.as_object().filter(|o| o.len() == 1)?.get("release")?;
    if let Some(frame) = release.get("frame").and_then(Value::as_u64) {
        return Some(vec![frame]);
    }
    release.get("frames")?.as_array()?.iter().map(Value::as_u64).collect()
}

/// No transport on this system yet: every connect is refused.
#[cfg(not(target_os = "linux"))]
mod transport {
    use std::io;

    use pylon_media::video::decode::SurfaceHandle;

    use super::PictureMessage;

    pub struct Transport;

    impl Transport {
        pub fn connect(_name: &str, _secret: Option<&str>) -> io::Result<Transport> {
            Err(io::Error::new(io::ErrorKind::Unsupported, "pictures are not handed out on this system"))
        }

        pub fn send(&self, _picture: &PictureMessage, _handle: SurfaceHandle) -> io::Result<()> {
            Err(io::Error::from(io::ErrorKind::NotConnected))
        }

        pub fn recv(&self, _buffer: &mut [u8]) -> Option<usize> {
            None
        }

        pub fn forget(&self, _frame: u64) {}

        pub fn shutdown(&self) {}
    }
}

// ─── The presenter's output ──────────────────────────────────────

/// Counters of one sink's pictures on the channel, totals but for the times, which are those
/// since they were last taken.
#[derive(Default)]
pub struct ChannelCounters {
    pub handed_out: u64,
    pub dropped_behind: u64,
    pub dropped_closed: u64,
    pub released: u64,
    pub release_ms: Vec<f32>,
    pub export_ms: Vec<f32>,
    pub send_ms: Vec<f32>,
}

/// What the output knows of a sink the presenter hands it pictures of.
#[derive(Clone)]
pub struct Named {
    /// The sink's number on the channel: `add_video_sink`'s, or a synthetic source's.
    pub sink: u64,
    /// A synthetic source's pictures rate: its pictures carry `test`.
    pub test_fps: Option<u32>,
    pub counters: Arc<Mutex<ChannelCounters>>,
}

impl Named {
    pub fn new(sink: u64, test_fps: Option<u32>) -> Named {
        Named { sink, test_fps, counters: Arc::default() }
    }

    pub fn counters(&self) -> MutexGuard<'_, ChannelCounters> {
        lock(&self.counters)
    }
}

/// The sinks an output hands out pictures of, by the presenter's id. The host names a sink here
/// before the presenter has it; the output forgets it when the presenter removes it.
#[derive(Clone, Default)]
pub struct SinkNames(Arc<Mutex<HashMap<SinkId, Named>>>);

impl SinkNames {
    pub fn insert(&self, id: SinkId, named: Named) {
        lock(&self.0).insert(id, named);
    }

    pub fn get(&self, id: SinkId) -> Option<Named> {
        lock(&self.0).get(&id).cloned()
    }

    pub(crate) fn remove(&self, id: SinkId) -> Option<Named> {
        lock(&self.0).remove(&id)
    }
}

/// The presenter's output onto the frame channel: each picture due is exported and sent with its
/// sink's number, and its lease kept until the window's release.
pub struct FrameChannelOutput {
    channel: FrameChannel,
    names: SinkNames,
}

impl FrameChannelOutput {
    pub fn new(channel: FrameChannel, names: SinkNames) -> FrameChannelOutput {
        FrameChannelOutput { channel, names }
    }
}

/// A picture the window holds.
struct PictureLease {
    sink: SinkId,
    /// Keeps the surface while the window holds the picture.
    _picture: DecodedFrame,
    sent: Instant,
    counters: Arc<Mutex<ChannelCounters>>,
}

impl Lease for PictureLease {
    fn sink(&self) -> SinkId {
        self.sink
    }

    fn returned(self: Box<Self>, how: Returned) {
        if how == Returned::Released {
            let ms = self.sent.elapsed().as_secs_f32() * 1000.0;
            let mut counters = lock(&self.counters);
            counters.released += 1;
            push_kept(&mut counters.release_ms, ms);
        }
    }
}

/// Times kept between two looks, at most: the newest, so that one never asked does not grow.
const TIMES_KEPT: usize = 1024;

fn push_kept(times: &mut Vec<f32>, ms: f32) {
    if times.len() >= TIMES_KEPT {
        times.remove(0);
    }
    times.push(ms);
}

fn millis(from: Instant, to: Instant) -> f32 {
    to.saturating_duration_since(from).as_secs_f32() * 1000.0
}

impl FrameOutput<DecodedFrame> for FrameChannelOutput {
    fn present(&mut self, frame: PresentedFrame) {
        // A sink the host has not named (or no longer names) has nowhere to go: dropping the
        // picture gives its surface back.
        let Some(named) = self.names.get(frame.picture.sink) else {
            return;
        };
        let began = Instant::now();
        let handle = match frame.picture.surface.export() {
            Ok(handle) => handle,
            Err(error) => {
                tracing::warn!(sink = named.sink, %error, "a picture's surface could not be exported");
                lock(&named.counters).dropped_closed += 1;
                return;
            }
        };
        let exported = Instant::now();
        let picture = &frame.picture;
        let test = named.test_fps.map(|fps| {
            let unix_us = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_micros() as u64).unwrap_or(0);
            serde_json::json!({"pattern_frame": picture.rtp_time, "fps": fps, "handed_out_unix_us": unix_us,
                "surface": picture.surface.id(), "held": self.channel.held_of(picture.sink)})
        });
        let message = PictureMessage {
            sink: named.sink,
            frame: frame.frame,
            width: picture.width,
            height: picture.height,
            visible: Rect { x: picture.visible.x, y: picture.visible.y, width: picture.visible.width, height: picture.visible.height },
            format: "nv12",
            color_space: ColorSpace {
                primaries: picture.color.primaries,
                transfer: picture.color.transfer,
                matrix: picture.color.matrix,
                full_range: picture.color.full_range,
            },
            timestamp_us: frame.timestamp_us,
            test,
        };
        let lease = Box::new(PictureLease { sink: frame.picture.sink, _picture: frame.picture, sent: Instant::now(), counters: named.counters.clone() });
        let sent = self.channel.send(&message, handle, lease);
        let done = Instant::now();
        let mut counters = lock(&named.counters);
        push_kept(&mut counters.export_ms, millis(began, exported));
        push_kept(&mut counters.send_ms, millis(exported, done));
        match sent {
            Ok(()) => counters.handed_out += 1,
            Err(SendError::Behind) => counters.dropped_behind += 1,
            Err(SendError::Closed) => counters.dropped_closed += 1,
        }
    }

    fn sink_removed(&mut self, sink: SinkId) {
        if self.names.remove(sink).is_some() {
            self.channel.sink_removed(sink);
        }
    }
}

/// How long a waiting for the GPU may take before it is given up: a call that hangs in a driver
/// must not hold the line loop (and with it the voice) for longer.
pub const GPU_DEADLINE: Duration = Duration::from_secs(2);

/// Runs `work` on a thread of its own and waits for it at most `within`; `None` when it has not
/// come back by then, the thread left behind.
pub fn within<T: Send + 'static>(within: Duration, name: &str, work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    let (done, answer) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new().name(name.into()).spawn(move || {
        let _ = done.send(work());
    });
    if let Err(error) = spawned {
        tracing::error!(%error, name, "no thread for a question with a deadline");
        return None;
    }
    answer.recv_timeout(within).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_messages_name_one_frame_or_several_and_nothing_else_is_one() {
        assert_eq!(parse_release(br#"{"release":{"frame":12}}"#), Some(vec![12]));
        assert_eq!(parse_release(br#"{"release":{"frames":[1,2,3]}}"#), Some(vec![1, 2, 3]));
        assert_eq!(parse_release(br#"{"release":{"frames":[1,"x"]}}"#), None);
        assert_eq!(parse_release(br#"{"picture":{"frame":1}}"#), None);
        assert_eq!(parse_release(b"not json"), None);
    }

    #[test]
    fn a_picture_is_described_with_the_protocols_fields_and_its_handle() {
        let message = PictureMessage {
            sink: 3,
            frame: 41,
            width: 1920,
            height: 1088,
            visible: Rect { x: 0, y: 0, width: 1920, height: 1080 },
            format: "nv12",
            color_space: ColorSpace { primaries: 1, transfer: 1, matrix: 1, full_range: false },
            timestamp_us: 1_500_000,
            test: None,
        };
        let planes = Handle::Planes { modifier: modifier_text(0x0200_0000_0000_0001), planes: vec![Plane { offset: 0, stride: 2048, size: 10 }] };
        let value: Value = serde_json::from_slice(&message.to_bytes(&planes)).unwrap();
        let picture = &value["picture"];
        assert_eq!(picture["frame"], 41);
        assert_eq!(picture["visible"]["height"], 1080);
        assert_eq!(picture["handle"]["modifier"], "0x0200000000000001");
        assert_eq!(picture["handle"]["planes"][0]["stride"], 2048);
        assert_eq!(picture["color_space"]["full_range"], false);
        assert!(picture.get("test").is_none());
        let keys: std::collections::BTreeSet<&str> = picture.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(keys, ["sink", "frame", "width", "height", "visible", "format", "color_space", "timestamp_us", "handle"].into());
        let nt = serde_json::from_slice::<Value>(&message.to_bytes(&Handle::NtHandle { nt_handle: 2732 })).unwrap();
        assert_eq!(nt["picture"]["handle"], serde_json::json!({"nt_handle": 2732}));
    }

    #[test]
    fn a_frame_channels_body_is_one_name_and_on_windows_a_secret_beside_it() {
        let secret = "0123456789abcdef0123456789abcdef";
        let name = serde_json::json!({"name": "pylon-frames-x"});
        let both = serde_json::json!({"name": "pylon-frames-x", "secret": secret});
        if cfg!(target_os = "windows") {
            assert_eq!(target(&both), Some(Target { name: "pylon-frames-x".into(), secret: Some(secret.into()) }));
            assert_eq!(target(&name), None);
            assert_eq!(target(&serde_json::json!({"name": "x", "secret": "0123456789ABCDEF0123456789ABCDEF"})), None);
        } else {
            assert_eq!(target(&name), Some(Target { name: "pylon-frames-x".into(), secret: None }));
            // A secret is Windows's: here a body other than one name.
            assert_eq!(target(&both), None);
        }
        for body in [serde_json::json!({}), serde_json::json!({"name": 3}), serde_json::json!({"name": "a", "other": 1}), serde_json::json!("a")] {
            assert_eq!(target(&body), None, "{body}");
        }
        assert!(!format!("{:?}", target(&both).or(target(&name)).unwrap()).contains(secret));
    }

    #[test]
    fn a_question_that_does_not_come_back_in_time_is_none_and_its_thread_is_left() {
        assert_eq!(within(Duration::from_secs(5), "test quick", || 7), Some(7));
        let began = Instant::now();
        assert_eq!(within(Duration::from_millis(50), "test slow", || std::thread::sleep(Duration::from_secs(2))), None);
        assert!(began.elapsed() < Duration::from_secs(1));
    }
}
