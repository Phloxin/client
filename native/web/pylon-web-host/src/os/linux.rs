use std::{
    fs::File,
    io,
    os::unix::{
        fs::DirBuilderExt,
        process::{CommandExt, ExitStatusExt},
    },
    path::Path,
    process::{Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

use pylon_web_ipc::{Receiver, Sender, pair};

use crate::host::HostConfig;

pub struct Process(std::process::Child);

/// Starts the helper. The system ends it with the thread that calls this.
pub fn start(config: &HostConfig, arguments: &[String]) -> io::Result<(Process, Sender, Receiver)> {
    let (ours, theirs) = pair()?;
    let channel = theirs.descriptor();
    let us = std::process::id();
    let output = || match &config.log {
        Some(path) => {
            Ok::<_, io::Error>(File::options().create(true).append(true).open(path)?.into())
        }
        None => Ok(Stdio::null()),
    };
    let mut command = Command::new(&config.helper);
    command
        .arg(format!("--pylon-channel={}", theirs.argument()))
        .args(arguments)
        .envs(config.env.iter().map(|(name, value)| (name, value)))
        .stdin(Stdio::null())
        .stdout(output()?)
        .stderr(output()?)
        // A group of its own, so that all it started can be ended with it.
        .process_group(0);
    // SAFETY: between fork and exec only system calls are made, on numbers copied in.
    unsafe {
        command.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                return Err(io::Error::last_os_error());
            }
            // The client may have ended before that was in place.
            if libc::getppid() as u32 != us {
                libc::_exit(1);
            }
            // Every other descriptor of the client's closes with the exec.
            if libc::fcntl(channel, libc::F_SETFD, 0) != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = command.spawn()?;
    drop(theirs);
    let (sender, receiver) = ours.connect();
    Ok((Process(child), sender, receiver))
}

impl Process {
    pub fn id(&self) -> u32 {
        self.0.id()
    }

    pub fn wait(&mut self, most: Duration) -> Option<i32> {
        let until = Instant::now() + most;
        loop {
            // Looked at without taking it: until `kill` has, its number is nobody else's.
            // SAFETY: a plain call with a valid place for the result.
            let (looked, info) = unsafe {
                let mut info: libc::siginfo_t = std::mem::zeroed();
                let flags = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
                let looked = libc::waitid(libc::P_PID, self.0.id(), &mut info, flags);
                (looked, info)
            };
            // SAFETY: filled in by a call for a child, or still zero.
            let ended = looked == 0 && unsafe { info.si_pid() } != 0;
            if ended {
                // SAFETY: as above.
                let status = unsafe { info.si_status() };
                return (info.si_code == libc::CLD_EXITED).then_some(status);
            }
            if looked != 0 || Instant::now() >= until {
                return None;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Ends what is left of it and of all it started.
    pub fn kill(&mut self) {
        // SAFETY: a plain call. The group has the child's number, which stays the child's until it
        // is waited for below.
        unsafe { libc::kill(-(self.0.id() as i32), libc::SIGKILL) };
        let status: io::Result<ExitStatus> = self.0.wait();
        if let Ok(status) = status {
            tracing::debug!(
                code = status.code(),
                signal = status.signal(),
                "the web helper"
            );
        }
    }
}

impl Process {
    /// `kill` has waited for it, and the system clears the rest away at once.
    pub fn cleared(&self, _most: Duration) -> bool {
        true
    }
}

pub fn make_private_folder(path: &Path) -> io::Result<()> {
    std::fs::DirBuilder::new().mode(0o700).create(path)
}

pub fn is_running(pid: u32) -> bool {
    Path::new("/proc").join(pid.to_string()).exists()
}
