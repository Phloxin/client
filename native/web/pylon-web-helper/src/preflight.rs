//! Whether the engine could run here with its sandbox on, before it is started: it ends the process
//! without a word otherwise, or worse, runs without one.

use pylon_web_ipc::Refusal;

#[cfg(windows)]
pub fn check(sandbox_info: *mut u8) -> Result<(), Refusal> {
    // Only `bootstrap.exe` has it to give; without it the engine runs, with nothing confined.
    if sandbox_info.is_null() {
        return Err(Refusal::SandboxOff);
    }
    Ok(())
}

#[cfg(target_os = "linux")]
pub fn check(_sandbox_info: *mut u8) -> Result<(), Refusal> {
    // The other way for the engine to confine its processes, a helper owned by root, is not shipped.
    if !user_namespaces() {
        return Err(Refusal::NoUserNamespaces);
    }
    if !wayland() {
        return Err(Refusal::NoWayland);
    }
    Ok(())
}

/// Whether there is a Wayland display that answers, found as Wayland's own library finds it.
#[cfg(target_os = "linux")]
fn wayland() -> bool {
    use std::{os::unix::net::UnixStream, path::PathBuf};
    if std::env::var_os("WAYLAND_SOCKET").is_some() {
        return true;
    }
    let name = std::env::var_os("WAYLAND_DISPLAY").unwrap_or_else(|| "wayland-0".into());
    let folder = std::env::var_os("XDG_RUNTIME_DIR").unwrap_or_default();
    // An absolute name stands for itself.
    UnixStream::connect(PathBuf::from(folder).join(name)).is_ok()
}

/// Whether a process may make a user namespace and, with what it may do inside, the others the
/// sandbox needs. Some systems allow the first and refuse the rest, so it is tried, in a process of
/// its own.
#[cfg(target_os = "linux")]
fn user_namespaces() -> bool {
    /// Writes a small file with nothing but system calls.
    fn write(path: &std::ffi::CStr, text: &[u8]) -> bool {
        // SAFETY: the path is a C string and the text is valid for its length.
        unsafe {
            let fd = libc::open(path.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC);
            let wrote = fd >= 0 && libc::write(fd, text.as_ptr().cast(), text.len()) > 0;
            libc::close(fd);
            wrote
        }
    }
    // SAFETY: plain calls.
    let (user, group) = unsafe { (libc::geteuid(), libc::getegid()) };
    let users = format!("0 {user} 1");
    let groups = format!("0 {group} 1");
    // SAFETY: this process has one thread still, so its child may do anything it could. The child
    // only makes system calls on what is ready above, and ends without running anything of ours.
    unsafe {
        let child = libc::fork();
        if child == 0 {
            let good = libc::unshare(libc::CLONE_NEWUSER) == 0
                && write(c"/proc/self/setgroups", b"deny")
                && write(c"/proc/self/uid_map", users.as_bytes())
                && write(c"/proc/self/gid_map", groups.as_bytes())
                && libc::unshare(libc::CLONE_NEWPID | libc::CLONE_NEWNET) == 0;
            libc::_exit(i32::from(!good));
        }
        if child < 0 {
            return false;
        }
        let mut status = 0;
        while libc::waitpid(child, &mut status, 0) < 0 {
            if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                return false;
            }
        }
        libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0
    }
}
