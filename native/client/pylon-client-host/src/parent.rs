// Tells a worker that its supervisor is gone. A supervisor that is killed cannot say so, and its
// worker would go on in the call with nobody to restart or stop it.
//
// Two signs, each on a thread of its own, and either is enough. The supervisor keeps the worker's
// standard input open for as long as it lives, so the end of that input is one. The other comes
// from the system: on Linux the signal it sends when a parent dies, on Windows the end of the
// supervisor's process.

use std::{
    io::{ErrorKind, Read},
    sync::Arc,
};

/// The environment variable a supervisor gives its worker its process id in.
#[cfg(target_os = "windows")]
pub(crate) const SUPERVISOR_PID_VAR: &str = "PYLON_VIEWER_SUPERVISOR_PID";

/// Calls `tell` once the supervisor is gone, from another thread and perhaps twice. Whatever has
/// to be read from standard input is read before this.
pub fn when_supervisor_goes(tell: impl Fn() + Send + Sync + 'static) {
    let tell = Arc::new(tell);
    let by_input = Arc::clone(&tell);
    watch("pylon-supervisor-input", move || {
        wait_for_end_of_input(std::io::stdin());
        by_input();
    });
    match end_of_parent() {
        Ok(wait) => watch("pylon-supervisor-end", move || {
            wait();
            tell();
        }),
        Err(err) => {
            tracing::warn!(%err, "the supervisor's end is noticed by the end of the input only");
        }
    }
}

fn watch(name: &str, work: impl FnOnce() + Send + 'static) {
    let started = std::thread::Builder::new().name(name.into()).spawn(work);
    if let Err(err) = started {
        tracing::warn!(name, %err, "no thread to watch the supervisor on");
    }
}

/// Returns once `input` has ended or cannot be read any more.
pub(crate) fn wait_for_end_of_input(mut input: impl Read) {
    let mut unused = [0; 256];
    loop {
        match input.read(&mut unused) {
            Ok(0) => return,
            Ok(_) => {}
            Err(err) if err.kind() == ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

/// A wait that returns once the thread that started this process has ended, or why that cannot be
/// told. An end between this call and the wait is not missed. A terminal that closes ends the
/// wait too: it takes the supervisor with it.
#[cfg(target_os = "linux")]
pub(crate) fn end_of_parent() -> Result<impl FnOnce() + Send, String> {
    use std::{
        fs::File,
        io::Error,
        os::fd::{FromRawFd, IntoRawFd, OwnedFd},
        sync::atomic::{AtomicI32, Ordering},
    };

    /// The end of a pipe that the handler writes to. It stays open: a signal may still come.
    static TELL: AtomicI32 = AtomicI32::new(-1);

    extern "C" fn on_signal(_: libc::c_int) {
        // SAFETY: `write` may be called in a signal handler, and the interrupted code's `errno`
        // is put back.
        unsafe {
            let errno = *libc::__errno_location();
            libc::write(TELL.load(Ordering::Acquire), b"x".as_ptr().cast(), 1);
            *libc::__errno_location() = errno;
        }
    }

    let failed = |what: &str| format!("{what}: {}", Error::last_os_error());
    let mut ends = [0; 2];
    // SAFETY: `ends` has room for the two descriptors.
    if unsafe { libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(failed("pipe2"));
    }
    // SAFETY: both are open and nobody else's.
    let (told, tell) = unsafe { (File::from_raw_fd(ends[0]), OwnedFd::from_raw_fd(ends[1])) };
    TELL.store(tell.into_raw_fd(), Ordering::Release);
    // A handler, not a mask: other threads run already and would take the signal unmasked.
    // SAFETY: an all-zero `sigaction` is a valid one, and the handler only does what a handler
    // may.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = on_signal as *const () as libc::sighandler_t;
        action.sa_flags = libc::SA_RESTART;
        libc::sigemptyset(&raw mut action.sa_mask);
        if libc::sigaction(libc::SIGHUP, &raw const action, std::ptr::null_mut()) != 0 {
            return Err(failed("sigaction"));
        }
        if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGHUP) != 0 {
            return Err(failed("prctl"));
        }
    }
    Ok(move || {
        let _ = (&told).read_exact(&mut [0]);
    })
}

/// A wait that returns once the supervisor's process has ended, or why that cannot be told. An
/// end between this call and the wait is not missed.
#[cfg(target_os = "windows")]
pub(crate) fn end_of_parent() -> Result<impl FnOnce() + Send, String> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

    use windows::Win32::{
        Foundation::HANDLE,
        System::Threading::{INFINITE, OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
    };

    let pid = std::env::var(SUPERVISOR_PID_VAR)
        .ok()
        .and_then(|pid| pid.parse::<u32>().ok())
        .ok_or("no process id was given")?;
    // SAFETY: opens another process for waiting only; the handle is ours from here on.
    let supervisor = unsafe {
        let opened = OpenProcess(PROCESS_SYNCHRONIZE, false, pid).map_err(|err| err.to_string())?;
        OwnedHandle::from_raw_handle(opened.0)
    };
    Ok(move || {
        // SAFETY: the handle stays open until the wait is over. A wait for ever on a handle that
        // may be waited on ends only with the process.
        unsafe {
            WaitForSingleObject(HANDLE(supervisor.as_raw_handle()), INFINITE);
        }
    })
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
pub(crate) fn end_of_parent() -> Result<fn(), String> {
    Err("not known how on this system".into())
}
