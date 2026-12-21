// The Electron host's end of the media engine's frame channel (native/media-engine/PROTOCOL.md,
// "The frame channel"), loaded by the preload of the window that shows the pictures, so that the
// pictures are imported in the window's own renderer process and never pass through the main
// process. Linux only.
//
// The window listens on an abstract Unix socket of type SOCK_SEQPACKET under a random name; the
// main process tells the window's voice process that name (`frame_channel`) and the voice process
// connects. Only that process is taken: the peer's pid (SO_PEERCRED) must be the one the window
// was given, and any other peer is refused and the listening goes on. Once connected the listener
// is closed, so a channel has exactly one peer.
//
// Each picture (a JSON message with its planes' DMA-BUF descriptors beside it as SCM_RIGHTS) is
// read on a thread of the bridge's own and handed to JavaScript; releases go back on the same
// socket. The descriptors a picture brings are JavaScript's once it has the picture: it closes
// them with `closeFds` once the picture is imported (the import duplicates them). Until then they
// are the bridge's, which closes them itself when JavaScript cannot take the picture (its queue is
// full: the picture is then released at once) or will never get it (the channel or the context
// ended first).
//
// When the JavaScript context goes (the page reloads or the window closes), its cleanup ends the
// channel and waits for the thread, before Node tears down the functions the thread calls: a call
// into JavaScript, or the release of a thread-safe function, after that teardown has begun reaches
// freed memory and takes the renderer process down. Messages JavaScript never got are dropped there
// and their descriptors closed; the voice process takes back every picture of the channel when its
// end closes.

#[macro_use]
extern crate napi_derive;

use std::{
  collections::VecDeque,
  os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd},
  sync::{Arc, Mutex, MutexGuard, Weak},
  thread::JoinHandle,
};

use napi::bindgen_prelude::*;
use napi::threadsafe_function::{ThreadsafeFunction, ThreadsafeFunctionCallMode};
use napi::{sys, CleanupEnvHook};

/// Pictures waiting for JavaScript, at most; one more is released at once.
const QUEUE: usize = 64;
/// The largest message either way.
const MAX_MESSAGE: usize = 4096;
/// The abstract socket names, `pylon-frames-` and 32 hex digits.
const NAME_PREFIX: &str = "pylon-frames-";

/// One message of the sidecar as JavaScript gets it: its JSON text and the descriptors that came
/// with it, in order.
#[napi(object)]
pub struct Picture {
  pub message: String,
  pub fds: Vec<i32>,
}

/// A message read and not yet handed to JavaScript. Its descriptors close when it is dropped.
struct Incoming {
  message: String,
  fds: Vec<OwnedFd>,
}

/// One call of `onPicture`: it hands JavaScript the oldest message waiting in the channel, taken
/// out only when the call reaches JavaScript. A call that never does (Node drops the calls still
/// queued when the context goes, without freeing them) holds no descriptor: the message stays in
/// `Shared::waiting`, which the channel's end empties. JavaScript gets `null` for a call whose
/// message the end dropped.
pub struct Arrival(Arc<Shared>);

impl ToNapiValue for Arrival {
  unsafe fn to_napi_value(env: sys::napi_env, val: Self) -> Result<sys::napi_value> {
    let next = lock(&val.0.waiting).pop_front();
    match next {
      Some(incoming) => {
        let fds = incoming.fds.into_iter().map(IntoRawFd::into_raw_fd).collect();
        // SAFETY: called by napi on the JavaScript thread with its live env.
        unsafe { Picture::to_napi_value(env, Picture { message: incoming.message, fds }) }
      }
      // SAFETY: as above.
      None => unsafe { Null::to_napi_value(env, Null) },
    }
  }
}

type OnPicture = ThreadsafeFunction<Arrival, Unknown<'static>, Arrival, Status, false, false, QUEUE>;
/// The channel's state as it changes: "connected", "refused <pid>" (a peer that is not the voice
/// process; the listening goes on), "closed" (the end: the peer went, the listening failed, or
/// `close`).
type OnState = ThreadsafeFunction<String, Unknown<'static>, String, Status, false, false, 0>;

/// The sockets of one channel: the listener until the peer connected, then the connection.
#[derive(Default)]
struct Sockets {
  listener: Option<Arc<OwnedFd>>,
  connection: Option<Arc<OwnedFd>>,
}

/// What the channel's thread, its JavaScript object and the context's cleanup share.
#[derive(Default)]
struct Shared {
  sockets: Mutex<Sockets>,
  /// Messages read and not yet handed to JavaScript, oldest first: one per `onPicture` call queued.
  waiting: Mutex<VecDeque<Incoming>>,
  /// The reading thread, until its end is waited for.
  thread: Mutex<Option<JoinHandle<()>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
  mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
  /// Ends the channel: whatever waits on its sockets returns, and the peer sees the end.
  fn shut(&self) {
    let sockets = lock(&self.sockets);
    for socket in [&sockets.listener, &sockets.connection].into_iter().flatten() {
      // SAFETY: shutdown of a socket this channel holds open (an Arc keeps it so).
      unsafe { libc::shutdown(socket.as_raw_fd(), libc::SHUT_RDWR) };
    }
  }

  /// Ends the channel and waits for its thread, so that the thread's last calls into JavaScript
  /// and its release of the thread-safe functions are over when this returns; then closes the
  /// descriptors of the messages JavaScript has not taken, and the sockets.
  fn finish(&self) {
    self.shut();
    let thread = lock(&self.thread).take();
    if let Some(thread) = thread {
      if thread.thread().id() != std::thread::current().id() {
        let _ = thread.join();
      }
    }
    lock(&self.waiting).clear();
    let mut sockets = lock(&self.sockets);
    sockets.listener = None;
    sockets.connection = None;
  }
}

/// The host's end of one frame channel.
#[napi]
pub struct FrameChannel {
  name: String,
  shared: Arc<Shared>,
  cleanup: Option<CleanupEnvHook<Weak<Shared>>>,
}

#[napi]
impl FrameChannel {
  /// The abstract socket name the voice process is to connect to.
  #[napi(getter)]
  pub fn name(&self) -> String {
    self.name.clone()
  }

  /// Tells the sidecar these pictures are released. False while there is no connection, or once
  /// it is closed.
  #[napi]
  pub fn release(&self, frames: Vec<f64>) -> bool {
    if frames.is_empty() {
      return true;
    }
    let connection = lock(&self.shared.sockets).connection.clone();
    let Some(connection) = connection else { return false };
    send(connection.as_raw_fd(), release_message(frames.iter().map(|f| *f as u64)).as_bytes())
  }

  /// Closes descriptors a picture brought, once they are imported or not wanted.
  #[napi]
  pub fn close_fds(&self, fds: Vec<i32>) {
    for fd in fds {
      if fd > 2 {
        // SAFETY: the descriptors were received by this bridge and handed to JavaScript, which
        // gives each back once.
        drop(unsafe { OwnedFd::from_raw_fd(fd) });
      }
    }
  }

  /// Shuts the channel: the sidecar sees its end close, and no picture comes after `closed`.
  #[napi]
  pub fn close(&mut self, env: Env) -> Result<()> {
    self.shared.finish();
    if let Some(hook) = self.cleanup.take() {
      env.remove_env_cleanup_hook(hook)?;
    }
    Ok(())
  }
}

impl Drop for FrameChannel {
  fn drop(&mut self) {
    // The thread ends once its sockets are shut; it is not waited for here (a collected object's
    // finalizer must not block). The context's cleanup still waits for it if it comes first.
    self.shared.shut();
  }
}

/// Listens for the voice process `peer_pid`. `on_picture({ message, fds })` for every message of
/// it (`null` for one dropped at the channel's end before it reached JavaScript); `on_state(state)`
/// as the channel connects, refuses a stranger, and ends.
#[napi]
pub fn open_channel(env: Env, peer_pid: u32, on_picture: OnPicture, on_state: OnState) -> Result<FrameChannel> {
  let fail = |what: &str| Error::new(Status::GenericFailure, format!("{what}: {}", std::io::Error::last_os_error()));
  let name = random_name().ok_or_else(|| fail("getrandom"))?;
  let listener = listen(&name).map_err(|e| Error::new(Status::GenericFailure, format!("listen: {e}")))?;
  let shared = Arc::new(Shared::default());
  lock(&shared.sockets).listener = Some(Arc::new(listener));
  // The context going away ends the channel and waits for its thread, whatever JavaScript did
  // with it. Hooks run in the reverse order of their adding, so this one runs before Node's own
  // for the two thread-safe functions, made when the arguments were read.
  let cleanup = env.add_env_cleanup_hook(Arc::downgrade(&shared), |weak| {
    if let Some(shared) = weak.upgrade() {
      shared.finish();
    }
  })?;
  let thread_shared = shared.clone();
  let thread = std::thread::Builder::new()
    .name("frame-bridge".into())
    .spawn(move || {
      let state = |value: String, mode| on_state.call(value, mode);
      if let Some(connection) = accept_peer(&thread_shared.sockets, peer_pid, &state) {
        read_loop(&thread_shared, &connection, |shared| on_picture.call(Arrival(shared), ThreadsafeFunctionCallMode::NonBlocking));
      }
      thread_shared.shut();
      state("closed".into(), ThreadsafeFunctionCallMode::Blocking);
      // on_picture and on_state are released here, at the thread's end.
    })
    .map_err(|e| Error::new(Status::GenericFailure, format!("spawn: {e}")))?;
  *lock(&shared.thread) = Some(thread);
  Ok(FrameChannel { name, shared, cleanup: Some(cleanup) })
}

/// A listening SOCK_SEQPACKET socket at the abstract address `name` (no file, gone with the socket).
fn listen(name: &str) -> std::io::Result<OwnedFd> {
  // SAFETY: a new socket, owned from here on.
  let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0) };
  if fd < 0 {
    return Err(std::io::Error::last_os_error());
  }
  // SAFETY: as above.
  let socket = unsafe { OwnedFd::from_raw_fd(fd) };
  // SAFETY: an all-zero sockaddr_un is valid; the name, which fits, goes after the leading zero
  // byte that makes the address abstract.
  let bound = unsafe {
    let (address, length) = abstract_address(name);
    libc::bind(fd, (&address as *const libc::sockaddr_un).cast(), length) == 0 && libc::listen(fd, 4) == 0
  };
  if bound {
    Ok(socket)
  } else {
    Err(std::io::Error::last_os_error())
  }
}

/// The abstract socket address `name` and its length.
fn abstract_address(name: &str) -> (libc::sockaddr_un, libc::socklen_t) {
  // SAFETY: an all-zero sockaddr_un is a valid value.
  let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
  address.sun_family = libc::AF_UNIX as libc::sa_family_t;
  for (i, byte) in name.bytes().enumerate() {
    address.sun_path[1 + i] = byte as libc::c_char;
  }
  let length = (std::mem::size_of::<libc::sa_family_t>() + 1 + name.len()) as libc::socklen_t;
  (address, length)
}

/// Waits for `peer_pid` to connect, refusing any other peer; the connection, its listener closed.
/// `None` once the listener is shut.
fn accept_peer(
  sockets: &Mutex<Sockets>,
  peer_pid: u32,
  state: &impl Fn(String, ThreadsafeFunctionCallMode) -> Status,
) -> Option<Arc<OwnedFd>> {
  let listener = lock(sockets).listener.clone()?;
  loop {
    // SAFETY: accept on a listening socket this channel holds; the new descriptor is owned here.
    let fd = unsafe { libc::accept4(listener.as_raw_fd(), std::ptr::null_mut(), std::ptr::null_mut(), libc::SOCK_CLOEXEC) };
    if fd < 0 {
      if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
        continue;
      }
      return None;
    }
    // SAFETY: as above.
    let connection = unsafe { OwnedFd::from_raw_fd(fd) };
    match peer_of(&connection) {
      Some(pid) if pid == peer_pid => {
        let connection = Arc::new(connection);
        let mut held = lock(sockets);
        held.listener = None;
        held.connection = Some(connection.clone());
        drop(held);
        state("connected".into(), ThreadsafeFunctionCallMode::Blocking);
        return Some(connection);
      }
      other => {
        state(format!("refused {}", other.map_or(-1, i64::from)), ThreadsafeFunctionCallMode::NonBlocking);
      }
    }
  }
}

/// The pid of the process at the other end of `socket`, as the kernel recorded it at connect.
fn peer_of(socket: &OwnedFd) -> Option<u32> {
  let mut credentials = libc::ucred { pid: 0, uid: 0, gid: 0 };
  let mut length = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
  // SAFETY: SO_PEERCRED fills a ucred of the given length.
  let got = unsafe {
    libc::getsockopt(socket.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&mut credentials as *mut libc::ucred).cast(), &mut length)
  };
  (got == 0 && credentials.pid > 0).then_some(credentials.pid as u32)
}

/// `pylon-frames-` and 32 hex digits from the kernel's random source.
fn random_name() -> Option<String> {
  let mut bytes = [0u8; 16];
  // SAFETY: getrandom fills the buffer it is given.
  let got = unsafe { libc::getrandom(bytes.as_mut_ptr().cast(), bytes.len(), 0) };
  if got != bytes.len() as isize {
    return None;
  }
  Some(bytes.iter().fold(String::from(NAME_PREFIX), |mut name, byte| {
    name.push_str(&format!("{byte:02x}"));
    name
  }))
}

/// Reads the peer's messages until it goes, queueing each in `shared.waiting` and calling `hand`
/// once for it. A message `hand` cannot queue is dropped, its descriptors closed, and released at
/// once.
fn read_loop(shared: &Arc<Shared>, socket: &OwnedFd, hand: impl Fn(Arc<Shared>) -> Status) {
  loop {
    let Some((message, fds)) = recv(socket.as_raw_fd()) else { return };
    let message = String::from_utf8_lossy(&message).into_owned();
    let frame = frame_of(&message);
    lock(&shared.waiting).push_back(Incoming { message, fds });
    let status = hand(shared.clone());
    if status != Status::Ok {
      // The newest is the one not queued: JavaScript takes only the messages of calls it gets.
      drop(lock(&shared.waiting).pop_back());
      if let Some(frame) = frame {
        send(socket.as_raw_fd(), release_message([frame]).as_bytes());
      }
      if status == Status::Closing {
        return;
      }
    }
  }
}

fn release_message(frames: impl IntoIterator<Item = u64>) -> String {
  let list: Vec<String> = frames.into_iter().map(|f| f.to_string()).collect();
  if list.len() == 1 {
    format!("{{\"release\":{{\"frame\":{}}}}}", list[0])
  } else {
    format!("{{\"release\":{{\"frames\":[{}]}}}}", list.join(","))
  }
}

/// The `frame` of a picture message, without parsing the rest.
fn frame_of(text: &str) -> Option<u64> {
  let at = text.find("\"frame\":")? + "\"frame\":".len();
  let digits: String = text[at..].chars().skip_while(|c| c.is_whitespace()).take_while(char::is_ascii_digit).collect();
  digits.parse().ok()
}

fn send(socket: RawFd, message: &[u8]) -> bool {
  loop {
    // SAFETY: a plain send of a live buffer on a socket the caller holds open.
    let sent = unsafe { libc::send(socket, message.as_ptr().cast(), message.len(), libc::MSG_NOSIGNAL) };
    if sent >= 0 {
      return true;
    }
    if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
      return false;
    }
  }
}

/// One message and the descriptors beside it; `None` once the other end is gone.
fn recv(socket: RawFd) -> Option<(Vec<u8>, Vec<OwnedFd>)> {
  let mut buffer = vec![0u8; MAX_MESSAGE];
  let mut control = [0u64; 16];
  loop {
    let mut iov = libc::iovec { iov_base: buffer.as_mut_ptr().cast(), iov_len: buffer.len() };
    // SAFETY: the header points at live buffers; every descriptor received is taken over once.
    unsafe {
      let mut header: libc::msghdr = std::mem::zeroed();
      header.msg_iov = &mut iov;
      header.msg_iovlen = 1;
      header.msg_control = control.as_mut_ptr().cast();
      header.msg_controllen = std::mem::size_of_val(&control);
      let n = libc::recvmsg(socket, &mut header, libc::MSG_CMSG_CLOEXEC);
      if n < 0 {
        if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
          continue;
        }
        return None;
      }
      let mut fds = Vec::new();
      let mut cmsg = libc::CMSG_FIRSTHDR(&header);
      while !cmsg.is_null() {
        if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
          let count = ((*cmsg).cmsg_len as usize - libc::CMSG_LEN(0) as usize) / std::mem::size_of::<RawFd>();
          let data = libc::CMSG_DATA(cmsg).cast::<RawFd>();
          for i in 0..count {
            fds.push(OwnedFd::from_raw_fd(*data.add(i)));
          }
        }
        cmsg = libc::CMSG_NXTHDR(&header, cmsg);
      }
      if n == 0 && fds.is_empty() {
        return None;
      }
      return Some((buffer[..n as usize].to_vec(), fds));
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use std::time::{Duration, Instant};

  #[test]
  fn release_messages_name_one_frame_or_several() {
    assert_eq!(release_message([7]), r#"{"release":{"frame":7}}"#);
    assert_eq!(release_message([1, 2, 3]), r#"{"release":{"frames":[1,2,3]}}"#);
  }

  #[test]
  fn a_pictures_frame_is_read_without_parsing_the_rest() {
    assert_eq!(frame_of(r#"{"picture":{"sink":3,"frame": 41,"width":1}}"#), Some(41));
    assert_eq!(frame_of(r#"{"picture":{"sink":3}}"#), None);
  }

  #[test]
  fn names_are_the_prefix_and_32_hex_digits_and_differ() {
    let (a, b) = (random_name().unwrap(), random_name().unwrap());
    assert_ne!(a, b);
    let hex = a.strip_prefix(NAME_PREFIX).unwrap();
    assert_eq!(hex.len(), 32);
    assert!(hex.bytes().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
  }

  /// A connected SOCK_SEQPACKET client of the abstract socket `name`.
  fn connect(name: &str) -> OwnedFd {
    // SAFETY: a new socket, owned here; connect to a well-formed abstract address.
    unsafe {
      let fd = libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0);
      assert!(fd >= 0);
      let socket = OwnedFd::from_raw_fd(fd);
      let (address, length) = abstract_address(name);
      assert_eq!(libc::connect(fd, (&address as *const libc::sockaddr_un).cast(), length), 0);
      socket
    }
  }

  /// A pipe: (read end, write end).
  fn pipe() -> (OwnedFd, OwnedFd) {
    let mut fds = [0; 2];
    // SAFETY: pipe2 fills two descriptors, owned here.
    unsafe {
      assert_eq!(libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC), 0);
      (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1]))
    }
  }

  /// Whether every write end of the pipe whose read end this is has been closed (a read sees the
  /// end of the file at once).
  fn writers_closed(read: &OwnedFd) -> bool {
    let mut byte = 0u8;
    // SAFETY: a non-blocking read into a live byte.
    unsafe {
      let flags = libc::fcntl(read.as_raw_fd(), libc::F_GETFL);
      libc::fcntl(read.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);
      libc::read(read.as_raw_fd(), (&mut byte as *mut u8).cast(), 1) == 0
    }
  }

  /// Sends `message` with `fd` beside it as SCM_RIGHTS.
  fn send_with_fd(socket: &OwnedFd, message: &str, fd: RawFd) {
    let mut control = [0u64; 4];
    let mut iov = libc::iovec { iov_base: message.as_ptr() as *mut _, iov_len: message.len() };
    // SAFETY: the header points at live buffers sized for one descriptor.
    unsafe {
      let mut header: libc::msghdr = std::mem::zeroed();
      header.msg_iov = &mut iov;
      header.msg_iovlen = 1;
      header.msg_control = control.as_mut_ptr().cast();
      header.msg_controllen = libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as u32) as usize;
      let cmsg = libc::CMSG_FIRSTHDR(&header);
      (*cmsg).cmsg_level = libc::SOL_SOCKET;
      (*cmsg).cmsg_type = libc::SCM_RIGHTS;
      (*cmsg).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<RawFd>() as u32) as usize;
      *libc::CMSG_DATA(cmsg).cast::<RawFd>() = fd;
      assert_eq!(libc::sendmsg(socket.as_raw_fd(), &header, 0), message.len() as isize);
    }
  }

  fn shared_listening() -> (String, Arc<Shared>) {
    let name = random_name().unwrap();
    let shared = Arc::new(Shared::default());
    lock(&shared.sockets).listener = Some(Arc::new(listen(&name).unwrap()));
    (name, shared)
  }

  #[test]
  fn a_stranger_is_refused_and_the_listening_goes_on_until_the_peer_connects() {
    let (name, shared) = shared_listening();
    let me = std::process::id();
    let states = Arc::new(Mutex::new(Vec::new()));
    let (thread_shared, thread_states) = (shared.clone(), states.clone());
    // The expected peer is a pid that is not this process: this process's connection is refused.
    let thread = std::thread::spawn(move || {
      let state = |value: String, _| {
        lock(&thread_states).push(value);
        Status::Ok
      };
      accept_peer(&thread_shared.sockets, me + 1, &state).is_some()
    });
    let _stranger = connect(&name);
    let deadline = Instant::now() + Duration::from_secs(5);
    while lock(&states).is_empty() && Instant::now() < deadline {
      std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(*lock(&states), vec![format!("refused {me}")]);
    assert!(lock(&shared.sockets).listener.is_some());
    shared.finish();
    assert!(!thread.join().unwrap());
  }

  #[test]
  fn the_end_wakes_a_thread_waiting_for_its_peer_and_waits_for_it() {
    let (_name, shared) = shared_listening();
    let thread_shared = shared.clone();
    let ended = Arc::new(Mutex::new(false));
    let thread_ended = ended.clone();
    let thread = std::thread::spawn(move || {
      let state = |_: String, _| Status::Ok;
      accept_peer(&thread_shared.sockets, 1, &state);
      *lock(&thread_ended) = true;
    });
    *lock(&shared.thread) = Some(thread);
    let started = Instant::now();
    shared.finish();
    assert!(*lock(&ended), "finish returned before the thread ended");
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(lock(&shared.sockets).listener.is_none());
  }

  #[test]
  fn a_message_javascript_cannot_take_is_released_at_once_with_its_descriptors_closed() {
    let (name, shared) = shared_listening();
    let me = std::process::id();
    let peer = connect(&name);
    let state = |_: String, _| Status::Ok;
    let connection = accept_peer(&shared.sockets, me, &state).unwrap();
    let (read, write) = pipe();
    send_with_fd(&peer, r#"{"picture":{"sink":1,"frame":9}}"#, write.as_raw_fd());
    drop(write);
    // Shut after the one message, so the loop returns once it has handled it.
    // SAFETY: shutdown of the test's own socket.
    unsafe { libc::shutdown(peer.as_raw_fd(), libc::SHUT_WR) };
    read_loop(&shared, &connection, |_| Status::QueueFull);
    assert!(lock(&shared.waiting).is_empty());
    assert!(writers_closed(&read));
    let (reply, _) = recv(peer.as_raw_fd()).unwrap();
    assert_eq!(std::str::from_utf8(&reply).unwrap(), r#"{"release":{"frame":9}}"#);
  }

  #[test]
  fn messages_javascript_never_got_have_their_descriptors_closed_at_the_end() {
    let (name, shared) = shared_listening();
    let me = std::process::id();
    let peer = connect(&name);
    let state = |_: String, _| Status::Ok;
    let connection = accept_peer(&shared.sockets, me, &state).unwrap();
    let (read, write) = pipe();
    send_with_fd(&peer, r#"{"picture":{"sink":1,"frame":3}}"#, write.as_raw_fd());
    drop(write);
    // SAFETY: shutdown of the test's own socket.
    unsafe { libc::shutdown(peer.as_raw_fd(), libc::SHUT_WR) };
    // Queued for JavaScript, never taken.
    read_loop(&shared, &connection, |_| Status::Ok);
    drop(connection);
    assert_eq!(lock(&shared.waiting).len(), 1);
    assert!(!writers_closed(&read));
    shared.finish();
    assert!(lock(&shared.waiting).is_empty());
    assert!(writers_closed(&read));
    assert!(lock(&shared.sockets).connection.is_none());
  }
}
