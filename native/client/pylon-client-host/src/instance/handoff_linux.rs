// The handoff over a Unix socket in the data folder that only its owner can connect to.

use std::{
    fs::{self, File, Permissions},
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            fs::PermissionsExt,
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    sync::Arc,
    thread,
    time::Instant,
};

use super::{
    FocusRequest, HandOffError, LINE_MAX, SecondStart, TIMEOUT, focus_line, hello_line, read_focus,
    read_hello,
};

const SOCKET: &str = "instance.sock";
/// Locked by the process that listens. The kernel lets go of it however that process ends, so
/// whoever gets it knows that a socket file it finds belongs to nobody.
const SOCKET_LOCK: &str = "instance.sock.lock";

pub(super) struct Listener {
    path: PathBuf,
    /// Its other end is readable once this is closed, which ends the thread.
    alive: Option<UnixStream>,
    thread: Option<thread::JoinHandle<()>>,
    _lock: File,
}

impl Listener {
    pub(super) fn start(
        data_dir: &Path,
        tell: Arc<dyn Fn(FocusRequest) + Send + Sync>,
    ) -> io::Result<Self> {
        fs::create_dir_all(data_dir)?;
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(data_dir.join(SOCKET_LOCK))?;
        lock.try_lock().map_err(|err| match err {
            fs::TryLockError::WouldBlock => io::Error::from(io::ErrorKind::AddrInUse),
            fs::TryLockError::Error(err) => err,
        })?;

        // Made beside its place and moved there once only its owner can use it, over what a
        // process that was killed left.
        let path = data_dir.join(SOCKET);
        let new = data_dir.join("instance.sock.new");
        remove_if_there(&new)?;
        let listener = UnixListener::bind(&new)?;
        fs::set_permissions(&new, Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        fs::rename(&new, &path)?;

        let (alive, stop) = UnixStream::pair()?;
        let thread = thread::Builder::new()
            .name("pylon-instance".into())
            .spawn(move || listen(&listener, &stop, &*tell))?;
        Ok(Self {
            path,
            alive: Some(alive),
            thread: Some(thread),
            _lock: lock,
        })
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = remove_if_there(&self.path);
        self.alive.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn remove_if_there(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

fn listen(listener: &UnixListener, stop: &UnixStream, tell: &dyn Fn(FocusRequest)) {
    loop {
        let mut fds = [stop.as_raw_fd(), listener.as_raw_fd()].map(|fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        });
        // SAFETY: `fds` is an array of two that outlives the call.
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
        if ready < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
            continue;
        }
        if ready < 0 || fds[0].revents != 0 {
            return;
        }
        match listener.accept() {
            Ok((stream, _)) => match serve(stream) {
                Ok(Some(request)) => tell(request),
                Ok(None) => tracing::warn!("a second start sent no request"),
                Err(err) => tracing::warn!(%err, "a second start was not heard"),
            },
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {}
            Err(err) => {
                // Out of file descriptors, most likely: not to be tried again at once.
                tracing::warn!(%err, "a second start was not let in");
                thread::sleep(TIMEOUT);
            }
        }
    }
}

fn serve(mut stream: UnixStream) -> io::Result<Option<FocusRequest>> {
    let deadline = Instant::now() + TIMEOUT;
    stream.set_nonblocking(false)?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    stream.write_all(&hello_line())?;
    Ok(read_focus(&read_line(&mut stream, deadline)?))
}

pub(super) fn hand_off(data_dir: &Path, start: &SecondStart) -> Result<u32, HandOffError> {
    let deadline = Instant::now() + TIMEOUT;
    let mut stream = UnixStream::connect(data_dir.join(SOCKET))?;
    let pid = read_hello(&read_line(&mut stream, deadline)?).ok_or(HandOffError::NotPylon)?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    stream.write_all(&focus_line(start))?;
    Ok(pid)
}

/// The bytes up to the first line end, which must come by the deadline.
fn read_line(stream: &mut UnixStream, deadline: Instant) -> io::Result<Vec<u8>> {
    let mut line = Vec::new();
    let mut chunk = [0; 1024];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        stream.set_read_timeout(Some(left))?;
        let read = match stream.read(&mut chunk) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(read) => read,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        if let Some(end) = chunk[..read].iter().position(|byte| *byte == b'\n') {
            line.extend_from_slice(&chunk[..end]);
            return Ok(line);
        }
        line.extend_from_slice(&chunk[..read]);
        if line.len() > LINE_MAX {
            return Err(io::ErrorKind::InvalidData.into());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{Barrier, Mutex, mpsc},
        time::Duration,
    };

    use super::{super::super::Invite, *};
    use crate::notifications::private_bus::{expect, until};

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let folder =
                std::env::temp_dir().join(format!("pylon-handoff-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&folder);
            fs::create_dir_all(&folder).unwrap();
            Self(folder)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn listen_on(folder: &Folder) -> io::Result<(Listener, mpsc::Receiver<FocusRequest>)> {
        let (tx, requests) = mpsc::channel();
        let tx = Mutex::new(tx);
        let tell = Arc::new(move |request| {
            let _ = tx.lock().unwrap().send(request);
        });
        Ok((Listener::start(&folder.0, tell)?, requests))
    }

    fn with_link(link: &str) -> SecondStart {
        SecondStart {
            deep_link: Some(link.into()),
            activation_token: Some("token".into()),
        }
    }

    const PLAIN: FocusRequest = FocusRequest {
        invite: None,
        activation_token: None,
    };

    #[test]
    fn a_second_start_gets_the_pid_and_its_request_arrives_parsed() {
        let folder = Folder::new("arrives");
        let (_listener, requests) = listen_on(&folder).unwrap();
        let start = with_link("pylon://join?host=chat.example.com%3A3000&code=abcde-fghjk");
        assert_eq!(hand_off(&folder.0, &start).unwrap(), std::process::id());
        assert_eq!(
            expect(&requests),
            FocusRequest {
                invite: Some(Invite {
                    host: Some("chat.example.com:3000".into()),
                    code: "ABCDEFGHJK".into()
                }),
                activation_token: Some("token".into()),
            }
        );
        hand_off(&folder.0, &SecondStart::default()).unwrap();
        assert_eq!(expect(&requests), PLAIN);
    }

    #[test]
    fn only_the_owner_can_connect() {
        let folder = Folder::new("mode");
        let (_listener, _requests) = listen_on(&folder).unwrap();
        let mode = fs::metadata(folder.0.join(SOCKET))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn what_is_no_request_is_dropped_and_the_next_start_is_heard() {
        let folder = Folder::new("malformed");
        let (_listener, requests) = listen_on(&folder).unwrap();
        let endless = vec![b'x'; LINE_MAX + 2000];
        for sent in [
            b"rubbish\n".as_slice(),
            b"{\"cmd\":\"quit\"}\n",
            b"",
            &endless,
        ] {
            let mut stream = UnixStream::connect(folder.0.join(SOCKET)).unwrap();
            // The listener may hang up on the endless one first.
            let _ = stream.write_all(sent);
        }
        hand_off(&folder.0, &with_link("pylon://join?host=a/b&code=ABC")).unwrap();
        // The first request that arrives is the last one sent, without its link.
        assert_eq!(
            expect(&requests),
            FocusRequest {
                activation_token: Some("token".into()),
                ..PLAIN
            }
        );
    }

    #[test]
    fn one_that_connects_and_says_nothing_holds_up_the_next_for_half_a_second_only() {
        let folder = Folder::new("silent");
        let (_listener, requests) = listen_on(&folder).unwrap();
        let silent = UnixStream::connect(folder.0.join(SOCKET)).unwrap();
        // The next one's wait may be over just before the listener turns to it.
        let done = (0..3).any(|_| hand_off(&folder.0, &SecondStart::default()).is_ok());
        assert!(done);
        assert_eq!(expect(&requests), PLAIN);
        drop(silent);
    }

    #[test]
    fn the_socket_of_a_process_that_was_killed_is_replaced() {
        let folder = Folder::new("stale");
        drop(UnixListener::bind(folder.0.join(SOCKET)).unwrap());
        // A process that another test starts at this moment holds a copy of it until it runs.
        until("nobody behind the socket", || {
            matches!(
                hand_off(&folder.0, &SecondStart::default()),
                Err(HandOffError::Io(err)) if err.kind() == io::ErrorKind::ConnectionRefused
            )
        });
        let (_listener, requests) = listen_on(&folder).unwrap();
        hand_off(&folder.0, &SecondStart::default()).unwrap();
        assert_eq!(expect(&requests), PLAIN);
    }

    #[test]
    fn of_listeners_on_one_folder_only_one_gets_it() {
        let folder = Folder::new("two");
        let together = Barrier::new(8);
        let results: Vec<_> = thread::scope(|scope| {
            let threads: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        together.wait();
                        listen_on(&folder)
                    })
                })
                .collect();
            threads.into_iter().map(|t| t.join().unwrap()).collect()
        });
        let (listening, refused): (Vec<_>, Vec<_>) = results.into_iter().partition(Result::is_ok);
        assert_eq!((listening.len(), refused.len()), (1, 7));
        for refused in refused {
            assert_eq!(refused.err().unwrap().kind(), io::ErrorKind::AddrInUse);
        }
        // The one that got it is the one that hears.
        hand_off(&folder.0, &SecondStart::default()).unwrap();
        for result in listening {
            assert_eq!(expect(&result.unwrap().1), PLAIN);
        }
        until("the folder is free again", || listen_on(&folder).is_ok());
    }

    #[test]
    fn with_nobody_listening_the_caller_is_told_at_once() {
        let folder = Folder::new("nobody");
        let (listener, _requests) = listen_on(&folder).unwrap();
        drop(listener);
        assert!(!folder.0.join(SOCKET).exists());
        assert!(matches!(
            hand_off(&folder.0, &SecondStart::default()),
            Err(HandOffError::Io(_))
        ));
    }

    #[test]
    fn a_listener_that_hangs_does_not_hang_the_second_start() {
        let folder = Folder::new("hangs");
        let _never_accepts = UnixListener::bind(folder.0.join(SOCKET)).unwrap();
        let begun = Instant::now();
        assert!(hand_off(&folder.0, &SecondStart::default()).is_err());
        assert!(begun.elapsed() < Duration::from_secs(3));
    }
}
