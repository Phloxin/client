// The handoff over a named pipe that only this user can open. Its name comes from the data folder's.

use std::{
    ffi::c_void,
    fs, io,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use windows::{
    Win32::{
        Foundation::{
            ERROR_ACCESS_DENIED, ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_NO_DATA,
            ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE, HANDLE, HLOCAL,
            WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT, WIN32_ERROR,
        },
        Security::{
            Authorization::{
                ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
                SDDL_REVISION_1,
            },
            GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY,
            TOKEN_USER, TokenUser,
        },
        Storage::FileSystem::{
            CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_SHARE_NONE,
            OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, SECURITY_IDENTIFICATION,
            SECURITY_SQOS_PRESENT, WriteFile,
        },
        System::{
            IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
            Pipes::{
                ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
                PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT, WaitNamedPipeW,
            },
            Threading::{
                CreateEventW, GetCurrentProcess, INFINITE, OpenProcessToken, SetEvent,
                WaitForMultipleObjects, WaitForSingleObject,
            },
        },
        UI::WindowsAndMessaging::AllowSetForegroundWindow,
    },
    core::{HSTRING, Owned, PWSTR},
};

use super::{
    FocusRequest, HandOffError, LINE_MAX, SecondStart, TIMEOUT, focus_line, hello_line, read_focus,
    read_hello,
};

pub(super) struct Listener {
    /// Set when the thread is to end.
    stop: Arc<OwnedHandle>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Listener {
    pub(super) fn start(
        data_dir: &Path,
        tell: Arc<dyn Fn(FocusRequest) + Send + Sync>,
    ) -> io::Result<Self> {
        fs::create_dir_all(data_dir)?;
        let pipe = create_pipe(&pipe_name(data_dir)?)?;
        let stop = Arc::new(event()?);
        let stopped = Arc::clone(&stop);
        let thread = thread::Builder::new()
            .name("pylon-instance".into())
            .spawn(move || listen(&pipe, &stopped, &*tell))?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        // SAFETY: the event is ours.
        if let Err(err) = unsafe { SetEvent(handle(&self.stop)) } {
            tracing::warn!(%err, "the listener for a second start stays");
            return;
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The same however the folder is written. It must exist.
fn pipe_name(data_dir: &Path) -> io::Result<HSTRING> {
    // FNV-1a, 128 bits wide. That nobody else gets in is up to the pipe's access list.
    let folder = fs::canonicalize(data_dir)?;
    let hash = folder
        .as_os_str()
        .encode_wide()
        .flat_map(u16::to_le_bytes)
        .fold(
            0x6c62_272e_07bb_0142_62b8_2175_6295_c58d_u128,
            |sum, byte| {
                (sum ^ u128::from(byte)).wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b)
            },
        );
    Ok(format!(r"\\.\pipe\pylon-client-{hash:032x}").into())
}

/// `ErrorKind::AddrInUse` when there is one of that name. The system lets go of the name however
/// the process that has it ends.
fn create_pipe(name: &HSTRING) -> io::Result<OwnedHandle> {
    let access = AccessList::this_user_alone()?;
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: access.0.0,
        bInheritHandle: false.into(),
    };
    // SAFETY: the name and the access list outlive the call.
    let pipe = unsafe {
        CreateNamedPipeW(
            name,
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            LINE_MAX as u32,
            LINE_MAX as u32,
            0,
            Some(&attributes),
        )
    };
    if pipe.is_invalid() {
        let err = io::Error::last_os_error();
        // What the system says to one that wants to be the first and is not.
        let taken = is(&err, ERROR_ACCESS_DENIED) || is(&err, ERROR_PIPE_BUSY);
        return Err(if taken {
            io::ErrorKind::AddrInUse.into()
        } else {
            err
        });
    }
    // SAFETY: a new handle that is nobody else's.
    Ok(unsafe { OwnedHandle::from_raw_handle(pipe.0) })
}

struct AccessList(PSECURITY_DESCRIPTOR);

impl AccessList {
    fn this_user_alone() -> io::Result<Self> {
        let list = HSTRING::from(format!("D:P(A;;GA;;;{})", this_user()?));
        let mut access = PSECURITY_DESCRIPTOR::default();
        // SAFETY: `list` outlives the call. What it makes is freed by the drop below.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                &list,
                SDDL_REVISION_1,
                &mut access,
                None,
            )
        }
        .map_err(os)?;
        Ok(Self(access))
    }
}

impl Drop for AccessList {
    fn drop(&mut self) {
        // SAFETY: from the call above, which says to free it like this.
        drop(unsafe { Owned::new(HLOCAL(self.0.0)) });
    }
}

/// The user this process runs as, as Windows writes a user's id.
fn this_user() -> io::Result<String> {
    // SAFETY: each call gets room that outlives it and says how much. The user's id lies in
    // `user`, behind the structure that points to it.
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).map_err(os)?;
        let token = Owned::new(token);
        // More than the longest id takes, and aligned for the structure.
        let mut user = [0_u64; 32];
        let mut length = 0;
        GetTokenInformation(
            *token,
            TokenUser,
            Some(user.as_mut_ptr().cast()),
            size_of_val(&user) as u32,
            &mut length,
        )
        .map_err(os)?;
        let id = (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        let mut text = PWSTR::null();
        ConvertSidToStringSidW(id, &mut text).map_err(os)?;
        let text = Owned::new(HLOCAL(text.0.cast()));
        PWSTR(text.0.cast())
            .to_string()
            .map_err(|_| io::ErrorKind::InvalidData.into())
    }
}

fn listen(pipe: &OwnedHandle, stop: &OwnedHandle, tell: &dyn Fn(FocusRequest)) {
    loop {
        let accepted = accept(pipe, stop);
        if is_set(stop) {
            return;
        }
        match accepted {
            Ok(()) => match serve(pipe, stop) {
                Ok(Some(request)) => tell(request),
                Ok(None) => tracing::warn!("a second start sent no request"),
                Err(err) => tracing::warn!(%err, "a second start was not heard"),
            },
            Err(err) => {
                // Not to be tried again at once.
                tracing::warn!(%err, "a second start was not let in");
                // SAFETY: the event is alive.
                unsafe { WaitForSingleObject(handle(stop), TIMEOUT.as_millis() as u32) };
            }
        }
        // Also what lets the next one in.
        // SAFETY: the pipe is ours, and nothing is under way on it.
        if let Err(err) = unsafe { DisconnectNamedPipe(handle(pipe)) } {
            tracing::debug!(%err, "nobody to hang up on");
        }
    }
}

fn accept(pipe: &OwnedHandle, stop: &OwnedHandle) -> io::Result<()> {
    // SAFETY: `finish` keeps the state where it is until the call is over.
    let accepted = finish(pipe, Some(stop), None, |state| unsafe {
        ConnectNamedPipe(handle(pipe), Some(state))
    });
    match accepted {
        // One that came before it was waited for, and may have gone again too.
        Err(err) if is(&err, ERROR_PIPE_CONNECTED) || is(&err, ERROR_NO_DATA) => Ok(()),
        other => other.map(drop),
    }
}

fn serve(pipe: &OwnedHandle, stop: &OwnedHandle) -> io::Result<Option<FocusRequest>> {
    let deadline = Instant::now() + TIMEOUT;
    write_all(pipe, Some(stop), deadline, &hello_line())?;
    Ok(read_focus(&read_line(pipe, Some(stop), deadline)?))
}

pub(super) fn hand_off(data_dir: &Path, start: &SecondStart) -> Result<u32, HandOffError> {
    let deadline = Instant::now() + TIMEOUT;
    let pipe = connect(&pipe_name(data_dir)?, deadline)?;
    let pid = read_hello(&read_line(&pipe, None, deadline)?).ok_or(HandOffError::NotPylon)?;
    // This process has the right to the foreground from the user who started it. Before the line is
    // sent, since the other one may act on it at once.
    // SAFETY: it takes a number.
    if let Err(err) = unsafe { AllowSetForegroundWindow(pid) } {
        tracing::info!(%err, "the running program may not come to the front");
    }
    write_all(&pipe, None, deadline, &focus_line(start))?;
    Ok(pid)
}

fn connect(name: &HSTRING, deadline: Instant) -> io::Result<OwnedHandle> {
    loop {
        // SAFETY: the name outlives the call. Whoever listens learns who we are and can do nothing
        // in our name.
        let opened = unsafe {
            CreateFileW(
                name,
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                None,
            )
        };
        match opened.map_err(os) {
            // SAFETY: a new handle that is nobody else's.
            Ok(pipe) => return Ok(unsafe { OwnedHandle::from_raw_handle(pipe.0) }),
            Err(err) if is(&err, ERROR_PIPE_BUSY) => {}
            Err(err) => return Err(err),
        }
        // Another second start is being heard.
        let left = left(deadline).ok_or(io::ErrorKind::TimedOut)?;
        // SAFETY: as above. When it says no, the next round finds out why.
        let _ = unsafe { WaitNamedPipeW(name, left) };
    }
}

fn write_all(
    pipe: &OwnedHandle,
    stop: Option<&OwnedHandle>,
    deadline: Instant,
    mut bytes: &[u8],
) -> io::Result<()> {
    while !bytes.is_empty() {
        // SAFETY: `finish` returns only when the call is over, and `bytes` is there until then.
        let written = finish(pipe, stop, Some(deadline), |state| unsafe {
            WriteFile(handle(pipe), Some(bytes), None, Some(state))
        })?;
        bytes = &bytes[written..];
    }
    Ok(())
}

/// The bytes up to the first line end, which must come by the deadline.
fn read_line(
    pipe: &OwnedHandle,
    stop: Option<&OwnedHandle>,
    deadline: Instant,
) -> io::Result<Vec<u8>> {
    let mut line = Vec::new();
    let mut chunk = [0; 1024];
    loop {
        // SAFETY: as in `write_all`.
        let read = finish(pipe, stop, Some(deadline), |state| unsafe {
            ReadFile(handle(pipe), Some(&mut chunk), None, Some(state))
        });
        let read = match read {
            Err(err) if is(&err, ERROR_BROKEN_PIPE) => {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            read => read?,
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

/// Starts a call on the pipe and waits for its end, for how many bytes it moved. At `deadline` or
/// when `stop` is set it is called off. Either way it is over when this returns, and the system
/// uses neither its state nor its buffer any more.
fn finish(
    pipe: &OwnedHandle,
    stop: Option<&OwnedHandle>,
    deadline: Option<Instant>,
    start: impl FnOnce(*mut OVERLAPPED) -> windows::core::Result<()>,
) -> io::Result<usize> {
    let done = event()?;
    let mut state = OVERLAPPED {
        hEvent: handle(&done),
        ..Default::default()
    };
    let state = &raw mut state;
    let mut called_off = None;
    match start(state).map_err(os) {
        Ok(()) => {}
        Err(err) if is(&err, ERROR_IO_PENDING) => {
            let events = [Some(&done), stop].map(|event| event.map(handle).unwrap_or_default());
            let events = &events[..1 + usize::from(stop.is_some())];
            let wait = deadline.map_or(INFINITE, |deadline| left(deadline).unwrap_or(0));
            // SAFETY: the events are alive.
            let ended = unsafe { WaitForMultipleObjects(events, false, wait) };
            if ended != WAIT_OBJECT_0 {
                called_off = Some(match ended {
                    WAIT_TIMEOUT => io::ErrorKind::TimedOut.into(),
                    WAIT_FAILED => io::Error::last_os_error(),
                    _ => io::ErrorKind::ConnectionAborted.into(),
                });
                // It fails when the call has just ended by itself.
                // SAFETY: `state` is that of the call under way.
                let _ = unsafe { CancelIoEx(handle(pipe), Some(state)) };
            }
        }
        Err(err) => return Err(err),
    }
    let mut moved = 0;
    // SAFETY: as above. It waits until the system is done with `state`.
    let ended = unsafe { GetOverlappedResult(handle(pipe), state, &mut moved, true) };
    match (ended, called_off) {
        (Ok(()), _) => Ok(moved as usize),
        (Err(_), Some(why)) => Err(why),
        (Err(err), None) => Err(os(err)),
    }
}

fn event() -> io::Result<OwnedHandle> {
    // SAFETY: a new handle that is nobody else's.
    unsafe {
        let event = CreateEventW(None, true, false, None).map_err(os)?;
        Ok(OwnedHandle::from_raw_handle(event.0))
    }
}

fn is_set(event: &OwnedHandle) -> bool {
    // SAFETY: the event is alive.
    unsafe { WaitForSingleObject(handle(event), 0) == WAIT_OBJECT_0 }
}

fn handle(owned: &OwnedHandle) -> HANDLE {
    HANDLE(owned.as_raw_handle().cast::<c_void>())
}

/// Whole milliseconds until `deadline`, 1 at least. None when it is over.
fn left(deadline: Instant) -> Option<u32> {
    let left = deadline.saturating_duration_since(Instant::now());
    (left > Duration::ZERO).then(|| (left.as_millis() as u32).max(1))
}

/// With the system's own number, from which `io::Error` knows its kind.
fn os(err: windows::core::Error) -> io::Error {
    match WIN32_ERROR::from_error(&err) {
        Some(code) => io::Error::from_raw_os_error(code.0 as i32),
        None => io::Error::other(err),
    }
}

fn is(err: &io::Error, code: WIN32_ERROR) -> bool {
    err.raw_os_error() == Some(code.0 as i32)
}

#[cfg(test)]
mod tests {
    use std::{
        env,
        os::windows::process::CommandExt,
        path::PathBuf,
        process::{Child, Command, Stdio},
        sync::{Barrier, Mutex, mpsc},
    };

    use windows::{
        Win32::{
            Foundation::HWND,
            Security::{
                Authorization::{
                    ConvertSecurityDescriptorToStringSecurityDescriptorW, GetSecurityInfo,
                    SE_KERNEL_OBJECT,
                },
                DACL_SECURITY_INFORMATION,
            },
            System::Threading::CREATE_NO_WINDOW,
            UI::WindowsAndMessaging::{
                GetForegroundWindow, IsIconic, SW_MINIMIZE, SW_SHOWNORMAL, SetForegroundWindow,
                ShowWindow,
            },
        },
        core::PWSTR,
    };

    use super::{super::super::Invite, *};
    use crate::{
        activation::activate_with_token,
        attention::windows::desktop::{self, TestWindow, expect, until},
    };

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let folder =
                env::temp_dir().join(format!("pylon-handoff-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&folder);
            fs::create_dir_all(&folder).unwrap();
            Self(folder)
        }

        fn pipe(&self) -> OwnedHandle {
            connect(&pipe_name(&self.0).unwrap(), soon()).unwrap()
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn soon() -> Instant {
        Instant::now() + Duration::from_secs(5)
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
    fn a_folder_has_one_pipe_however_it_is_written_and_no_other_folder_has_it() {
        let folder = Folder::new("name");
        let other = Folder::new("name2");
        let name = pipe_name(&folder.0).unwrap();
        let written = folder.0.to_str().unwrap();
        for same in [
            written.to_uppercase(),
            written.replace('\\', "/"),
            format!("{written}\\"),
            format!("{written}\\..\\{}", folder.0.file_name().unwrap().display()),
        ] {
            assert_eq!(pipe_name(Path::new(&same)).unwrap(), name, "{same}");
        }
        assert_ne!(pipe_name(&other.0).unwrap(), name);
        let name = name.to_string();
        let hash = name.strip_prefix(r"\\.\pipe\pylon-client-").unwrap();
        assert!(hash.len() == 32 && hash.bytes().all(|b| b.is_ascii_hexdigit()));
    }

    #[test]
    fn only_this_user_can_open_the_pipe() {
        let folder = Folder::new("access");
        let (_listener, _requests) = listen_on(&folder).unwrap();
        let pipe = folder.pipe();
        let written = unsafe {
            let mut access = PSECURITY_DESCRIPTOR::default();
            GetSecurityInfo(
                handle(&pipe),
                SE_KERNEL_OBJECT,
                DACL_SECURITY_INFORMATION,
                None,
                None,
                None,
                None,
                Some(&mut access),
            )
            .ok()
            .unwrap();
            let access = AccessList(access);
            let mut text = PWSTR::null();
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                access.0,
                SDDL_REVISION_1,
                DACL_SECURITY_INFORMATION,
                &mut text,
                None,
            )
            .unwrap();
            let _text = Owned::new(HLOCAL(text.0.cast()));
            text.to_string().unwrap()
        };
        // One entry: everything a file allows, for this user.
        assert_eq!(written, format!("D:P(A;;FA;;;{})", this_user().unwrap()));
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
            let pipe = folder.pipe();
            // The listener may hang up on the endless one first.
            let _ = write_all(&pipe, None, soon(), sent);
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
        let silent = folder.pipe();
        // The next one's wait may be over just before the listener turns to it.
        let done = (0..3).any(|_| hand_off(&folder.0, &SecondStart::default()).is_ok());
        assert!(done);
        assert_eq!(expect(&requests), PLAIN);
        drop(silent);
    }

    #[test]
    fn dropping_the_listener_does_not_wait_for_one_that_says_nothing() {
        let folder = Folder::new("dropped");
        let (listener, requests) = listen_on(&folder).unwrap();
        let silent = folder.pipe();
        read_line(&silent, None, soon()).unwrap();
        let begun = Instant::now();
        drop(listener);
        assert!(begun.elapsed() < TIMEOUT / 2);
        assert_eq!(requests.recv(), Err(mpsc::RecvError));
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
        assert!(listen_on(&folder).is_ok());
    }

    #[test]
    fn with_nobody_listening_the_caller_is_told_at_once() {
        let folder = Folder::new("nobody");
        drop(listen_on(&folder).unwrap());
        for data_dir in [folder.0.clone(), folder.0.join("missing")] {
            let begun = Instant::now();
            assert!(matches!(
                hand_off(&data_dir, &SecondStart::default()),
                Err(HandOffError::Io(err)) if err.kind() == io::ErrorKind::NotFound
            ));
            assert!(begun.elapsed() < TIMEOUT);
        }
    }

    #[test]
    fn a_listener_that_hangs_does_not_hang_the_second_start() {
        let folder = Folder::new("hangs");
        let _never_accepts = create_pipe(&pipe_name(&folder.0).unwrap()).unwrap();
        // The first is let in and hears nothing, the second waits for its turn.
        let first = thread::spawn({
            let folder = folder.0.clone();
            move || hand_off(&folder, &SecondStart::default()).is_err()
        });
        let begun = Instant::now();
        assert!(hand_off(&folder.0, &SecondStart::default()).is_err());
        assert!(begun.elapsed() < Duration::from_secs(3));
        assert!(first.join().unwrap());
    }

    const PART: &str = "PYLON_TEST_PART";
    const FOLDER: &str = "PYLON_TEST_FOLDER";

    /// This program again, as another process with a part to play.
    fn play(part: &str, folder: &Path) -> Child {
        let test = concat!(module_path!(), "::a_part_in_another_test");
        Command::new(env::current_exe().unwrap())
            .args([test.split_once("::").unwrap().1, "--exact"])
            .env(PART, part)
            .env(FOLDER, folder)
            .stdout(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW.0)
            .spawn()
            .unwrap()
    }

    /// Asserts nothing in a normal run: it is the process that `play` starts.
    #[test]
    fn a_part_in_another_test() {
        let (Ok(part), Ok(folder)) = (env::var(PART), env::var(FOLDER)) else {
            return;
        };
        let folder = PathBuf::from(folder);
        match part.as_str() {
            "first start" => be_the_first_start(&folder),
            "second start" => {
                let pid = hand_off(&folder, &SecondStart::default()).unwrap();
                fs::write(folder.join("pid"), pid.to_string()).unwrap();
            }
            "in front" => {
                let window = TestWindow::new("Pylon test: in front");
                let _ = unsafe { ShowWindow(window.0, SW_SHOWNORMAL) };
                let _ = unsafe { SetForegroundWindow(window.0) };
                until("this window is in front", || unsafe {
                    GetForegroundWindow() == window.0
                });
                // After an input to the program in front Windows guards the foreground again.
                desktop::make_an_input_up();
                let window = window.0.0 as isize;
                fs::write(folder.join("window.new"), window.to_string()).unwrap();
                fs::rename(folder.join("window.new"), folder.join("window")).unwrap();
                until("the word to go on", || folder.join("go").exists());
                // As when the user starts the program again from what is in front.
                play("second start", &folder).wait().unwrap();
                until("the end", || folder.join("end").exists());
            }
            other => panic!("no such part: {other}"),
        }
    }

    #[test]
    fn a_second_start_brings_the_minimised_window_to_the_front_which_it_could_not_do_itself() {
        let test =
            "a_second_start_brings_the_minimised_window_to_the_front_which_it_could_not_do_itself";
        let Some(_turn) = desktop::turn(test) else {
            return;
        };
        // In a process of its own: one that made input up, as another test here does, keeps the
        // right to the foreground.
        let folder = Folder::new("front");
        assert!(play("first start", &folder.0).wait().unwrap().success());
    }

    fn be_the_first_start(folder: &Path) {
        let front = || unsafe { GetForegroundWindow() };
        let ours = TestWindow::new("Pylon test: minimised");
        let _ = unsafe { ShowWindow(ours.0, SW_SHOWNORMAL) };
        let _ = unsafe { ShowWindow(ours.0, SW_MINIMIZE) };
        let handle = ours.handle();
        let _listener = Listener::start(
            folder,
            Arc::new(move |request| {
                assert_eq!(request, PLAIN);
                assert!(activate_with_token(&handle, None));
            }),
        )
        .unwrap();

        let mut other = play("in front", folder);
        let theirs = folder.join("window");
        until("the other window is in front", || theirs.exists());
        let theirs: isize = fs::read_to_string(theirs).unwrap().parse().unwrap();
        let theirs = HWND(theirs as *mut c_void);
        assert_eq!(front(), theirs);
        assert!(unsafe { IsIconic(ours.0) }.as_bool());

        // Nobody has passed the right on yet.
        assert!(!unsafe { SetForegroundWindow(ours.0) }.as_bool());
        let later = Instant::now() + Duration::from_millis(500);
        until("half a second", || Instant::now() > later);
        assert_eq!(front(), theirs);

        fs::write(folder.join("go"), "").unwrap();
        until("our window is in front", || front() == ours.0);
        until("our window is restored", || {
            !unsafe { IsIconic(ours.0) }.as_bool()
        });
        let pid = folder.join("pid");
        until("the second start has the pid", || pid.exists());
        assert_eq!(
            fs::read_to_string(pid).unwrap(),
            std::process::id().to_string()
        );
        fs::write(folder.join("end"), "").unwrap();
        assert!(other.wait().unwrap().success());
    }
}
