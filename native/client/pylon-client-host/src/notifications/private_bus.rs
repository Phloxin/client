// A dbus-daemon of the tests' own, so that nothing they do reaches the user's desktop, and that ends
// with the test program however that ends.

use std::{
    io::{BufRead, BufReader},
    os::unix::process::CommandExt,
    path::PathBuf,
    process::{Child, ChildStdout, Command, Stdio},
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use zbus::Connection;

use super::session_bus::Bus;

const WAIT: Duration = Duration::from_secs(5);

pub(crate) struct PrivateBus {
    child: Child,
    /// Kept open: a process the daemon starts writes there too.
    _stdout: BufReader<ChildStdout>,
    address: String,
    services: Option<PathBuf>,
}

/// Has the kernel end the process that `command` starts when this thread ends, so also when this
/// program is killed. The thread has to outlive the use of the process, as a test's own does.
pub(crate) fn end_with_this_thread(command: &mut Command) -> &mut Command {
    let parent = std::process::id();
    // SAFETY: between fork and exec it makes two system calls and allocates nothing.
    unsafe {
        command.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            // Killed before the call above: nobody is left to tell.
            if libc::getppid() as u32 != parent {
                return Err(std::io::ErrorKind::NotFound.into());
            }
            Ok(())
        })
    }
}

/// A name no other bus of the tests has.
fn name() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    format!(
        "pylon-host-dbus-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

impl PrivateBus {
    pub(crate) fn start() -> Self {
        Self::start_as(&name(), None, None)
    }

    /// One that starts a process for the first call to `service`: this test program, for the one
    /// test `plays`, with the variable `marker` set.
    pub(crate) fn start_with_service(service: &str, marker: &str, plays: &str) -> Self {
        let name = name();
        let services = std::env::temp_dir().join(&name);
        std::fs::create_dir_all(&services).unwrap();
        let program = std::env::current_exe().unwrap();
        std::fs::write(
            services.join("played.service"),
            format!(
                "[D-BUS Service]\nName={service}\nExec={} --exact {plays}\n",
                program.display()
            ),
        )
        .unwrap();
        Self::start_as(&name, Some(services), Some(marker))
    }

    fn start_as(name: &str, services: Option<PathBuf>, marker: Option<&str>) -> Self {
        let config = std::env::temp_dir().join(format!("{name}.conf"));
        // No service folder but the test's own: nothing of the desktop's can be started by a call
        // to its name.
        let folder = services.as_ref().map_or(String::new(), |folder| {
            format!("<servicedir>{}</servicedir>", folder.display())
        });
        // An abstract socket is no file, so none can be left behind.
        std::fs::write(
            &config,
            format!(
                r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:abstract={name}</listen>
  {folder}
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
"#
            ),
        )
        .unwrap();
        let mut command = Command::new("dbus-daemon");
        command
            .arg(format!("--config-file={}", config.display()))
            .args(["--nofork", "--nopidfile", "--print-address=1"])
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .envs(marker.map(|marker| (marker, "1")))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = end_with_this_thread(&mut command)
            .spawn()
            .expect("dbus-daemon starts");
        let mut address = String::new();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        stdout.read_line(&mut address).unwrap();
        let address = address.trim().to_owned();
        assert!(!address.is_empty(), "dbus-daemon gave no address");
        // It has read it.
        let _ = std::fs::remove_file(&config);
        Self {
            child,
            _stdout: stdout,
            address,
            services,
        }
    }

    pub(crate) fn address(&self) -> &str {
        &self.address
    }

    pub(crate) fn bus(&self) -> Bus {
        Bus::Address(self.address.clone())
    }

    /// A connection that plays a service of the desktop under `name`.
    pub(crate) fn play<I: zbus::object_server::Interface>(
        &self,
        name: &'static str,
        path: &'static str,
        service: I,
    ) -> Connection {
        zbus::block_on(
            zbus::connection::Builder::address(self.address.as_str())
                .serve_at(path, service)
                .name(name)
                .build(),
        )
        .unwrap()
    }

    pub(crate) fn connect(&self) -> Connection {
        zbus::block_on(zbus::connection::Builder::address(self.address.as_str()).build()).unwrap()
    }
}

impl Drop for PrivateBus {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(services) = &self.services {
            let _ = std::fs::remove_dir_all(services);
        }
    }
}

/// The next message, which must come within 5 s.
pub(crate) fn expect<T>(receiver: &mpsc::Receiver<T>) -> T {
    receiver
        .recv_timeout(WAIT)
        .expect("nothing came within 5 s")
}

/// Waits until `done`, 5 s at most.
pub(crate) fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < deadline, "not within 5 s: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEFT_ALONE: &str = "PYLON_HOST_TEST_LEFT_ALONE";

    // Does nothing in a run of the tests: the test below starts it in a process of its own.
    #[test]
    fn a_process_that_is_killed_with_its_bus_running() {
        let Some(tell) = std::env::var_os(LEFT_ALONE) else {
            return;
        };
        let bus = PrivateBus::start();
        let new = PathBuf::from(&tell).with_extension("new");
        std::fs::write(&new, bus.child.id().to_string()).unwrap();
        std::fs::rename(new, tell).unwrap();
        std::thread::sleep(Duration::from_secs(60));
    }

    #[test]
    fn the_bus_is_gone_within_a_second_of_its_test_program_being_killed() {
        let tell = std::env::temp_dir().join(format!("{}.pid", name()));
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "notifications::private_bus::tests::a_process_that_is_killed_with_its_bus_running",
            ])
            .env(LEFT_ALONE, &tell)
            .stdout(Stdio::null());
        let mut program = end_with_this_thread(&mut command).spawn().unwrap();
        until("the bus runs", || tell.exists());
        let bus = std::fs::read_to_string(&tell).unwrap();
        std::fs::remove_file(&tell).unwrap();
        let process = PathBuf::from("/proc").join(bus);
        let name = std::fs::read_to_string(process.join("comm")).unwrap();
        assert_eq!(name.trim(), "dbus-daemon");

        program.kill().unwrap();
        let killed = Instant::now();
        while process.exists() {
            assert!(killed.elapsed() < Duration::from_secs(1), "it runs on");
            std::thread::sleep(Duration::from_millis(5));
        }
        program.wait().unwrap();
    }
}
