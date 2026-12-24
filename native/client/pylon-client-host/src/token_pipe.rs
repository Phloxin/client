// The pipe on which a worker tells its supervisor which refresh token it has now.
//
// It is a pipe of its own, and not the worker's standard output. That goes on to every program the
// worker starts, a browser for a link or a player for a file, which may run for hours after it: such
// a program could write into the middle of a token's line, and would hold the pipe open. So the
// worker alone gets the writing end, named in its environment, and takes care that nothing it starts
// inherits that.

use std::{
    fs::File,
    io::{self, PipeReader, PipeWriter, Write},
    process::Command,
    sync::{Mutex, OnceLock, PoisonError},
};

/// The environment variable a supervisor names the writing end in: the number of a file descriptor on
/// Linux, of a handle on Windows.
const TOKEN_PIPE_VAR: &str = "PYLON_SUPERVISOR_TOKEN_PIPE";

/// Makes the pipe of one worker, whose writing end `command` hands to it. The writing end given back
/// is the supervisor's own, and has to live until the worker is started.
pub(crate) fn for_worker(command: &mut Command) -> io::Result<(PipeReader, PipeWriter)> {
    let (read, write) = io::pipe()?;
    let named = hand_over(command, &write)?;
    command.env(TOKEN_PIPE_VAR, named);
    Ok((read, write))
}

/// Neither end is inherited as it is made. In the new process, and only there, this one then is.
#[cfg(target_os = "linux")]
fn hand_over(command: &mut Command, write: &PipeWriter) -> io::Result<String> {
    use std::os::{fd::AsRawFd, unix::process::CommandExt};

    let fd = write.as_raw_fd();
    let inherit = move || {
        // SAFETY: changes a flag of a descriptor, and may be called between `fork` and `exec`.
        if unsafe { libc::fcntl(fd, libc::F_SETFD, 0) } == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    };
    // SAFETY: the closure allocates nothing and takes no lock.
    unsafe { command.pre_exec(inherit) };
    Ok(fd.to_string())
}

/// Neither end is inherited as it is made. This one is from here on; a supervisor starts nothing but
/// one worker after the other, each with a pipe of its own.
#[cfg(target_os = "windows")]
fn hand_over(_: &mut Command, write: &PipeWriter) -> io::Result<String> {
    use std::os::windows::io::AsRawHandle;

    use windows::Win32::Foundation::{HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation};

    let handle = write.as_raw_handle();
    // SAFETY: changes a flag of a handle that is open and ours.
    unsafe { SetHandleInformation(HANDLE(handle), HANDLE_FLAG_INHERIT.0, HANDLE_FLAG_INHERIT)? };
    Ok((handle as usize).to_string())
}

/// The worker's end, once `take` was called. `None`: no supervisor gave one.
static WRITING: OnceLock<Option<Mutex<File>>> = OnceLock::new();

/// Takes the pipe that the supervisor handed over, so that nothing this process starts inherits it.
/// To be called before it starts anything.
pub(crate) fn take() {
    WRITING.get_or_init(|| {
        let named = std::env::var(TOKEN_PIPE_VAR).ok()?;
        let taken = named.parse().ok().and_then(take_named);
        if taken.is_none() {
            tracing::warn!("a restart after a crash will not know who is signed in");
        }
        taken.map(Mutex::new)
    });
}

#[cfg(target_os = "linux")]
fn take_named(fd: i32) -> Option<File> {
    use std::os::{fd::FromRawFd, unix::fs::FileTypeExt};

    // SAFETY: changes a flag of the descriptor, or fails if it is not open.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
        return None;
    }
    // SAFETY: it is open, and the supervisor opened it for nobody but us.
    let file = std::mem::ManuallyDrop::new(unsafe { File::from_raw_fd(fd) });
    // The variable may have come down from another worker: what is no pipe is somebody else's.
    let is_pipe = file.metadata().is_ok_and(|of| of.file_type().is_fifo());
    is_pipe.then(|| std::mem::ManuallyDrop::into_inner(file))
}

#[cfg(target_os = "windows")]
fn take_named(handle: usize) -> Option<File> {
    use std::os::windows::io::FromRawHandle;

    use windows::Win32::{
        Foundation::{HANDLE, HANDLE_FLAG_INHERIT, HANDLE_FLAGS, SetHandleInformation},
        Storage::FileSystem::{FILE_TYPE_PIPE, GetFileType},
    };

    let raw = handle as *mut std::ffi::c_void;
    // SAFETY: both fail if the handle is not open. The second changes a flag of it.
    unsafe {
        // The variable may have come down from another worker: what is no pipe is somebody else's.
        if GetFileType(HANDLE(raw)) != FILE_TYPE_PIPE {
            return None;
        }
        SetHandleInformation(HANDLE(raw), HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0)).ok()?;
    }
    // SAFETY: it is open, and the supervisor opened it for nobody but us.
    Some(unsafe { File::from_raw_handle(raw) })
}

/// Writes one line to the supervisor, if there is one.
pub(crate) fn tell(line: &str) {
    let Some(Some(pipe)) = WRITING.get() else {
        return;
    };
    let mut pipe = pipe.lock().unwrap_or_else(PoisonError::into_inner);
    // A supervisor that is gone is noticed elsewhere.
    let _ = pipe.write_all(line.as_bytes());
}
