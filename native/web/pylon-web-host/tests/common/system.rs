//! What the system itself says of processes: for the tests, which are not to take the helper's word,
//! and for the measurements.
#![allow(dead_code)]

use std::time::Duration;

/// A process and all it started.
pub fn family(root: u32) -> Vec<u32> {
    let parents = parents();
    let mut family = vec![root];
    let mut at = 0;
    while at < family.len() {
        let children = parents
            .iter()
            .filter(|(pid, parent)| *parent == family[at] && *pid != 0);
        let new: Vec<u32> = children
            .map(|c| c.0)
            .filter(|pid| !family.contains(pid))
            .collect();
        family.extend(new);
        at += 1;
    }
    family
}

pub use this_system::*;

#[cfg(target_os = "linux")]
mod this_system {
    use super::*;

    /// The fields after the name: its state is the first.
    fn stat(pid: u32) -> Option<Vec<String>> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let (_, after) = stat.rsplit_once(')')?;
        Some(after.split_whitespace().map(str::to_owned).collect())
    }

    pub fn parents() -> Vec<(u32, u32)> {
        let all = std::fs::read_dir("/proc").unwrap().flatten();
        let pids = all.filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok());
        pids.filter_map(|pid| Some((pid, stat(pid)?[1].parse().ok()?)))
            .collect()
    }

    /// Whether it runs: one that has ended and waits to be asked about does not.
    pub fn lives(pid: u32) -> bool {
        stat(pid).is_some_and(|stat| !["Z", "X"].contains(&stat[0].as_str()))
    }

    pub fn kill(pid: u32) {
        // SAFETY: a plain call, on a process of a test's own helper.
        unsafe { libc::kill(pid as i32, libc::SIGKILL) };
    }

    /// The processor time it has used.
    pub fn used(pid: u32) -> Duration {
        let ticks = stat(pid).map_or(0, |stat| {
            stat[11].parse::<u64>().unwrap() + stat[12].parse::<u64>().unwrap()
        });
        // SAFETY: a plain call.
        let rate = unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64;
        Duration::from_secs_f64(ticks as f64 / rate)
    }

    /// Bytes nobody else has.
    pub fn private(pid: u32) -> u64 {
        let memory = std::fs::read_to_string(format!("/proc/{pid}/smaps_rollup"));
        let memory = memory.unwrap_or_default();
        let lines = memory.lines().filter(|line| line.starts_with("Private_"));
        let of = |line: &str| line.split_whitespace().nth(1)?.parse::<u64>().ok();
        lines.filter_map(of).sum::<u64>() * 1024
    }

    /// Whether this is a process that runs pages, and if so whether it is confined.
    pub fn page(pid: u32) -> Option<bool> {
        let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
        let field = |name: &str| {
            let line = status.lines().find_map(|line| line.strip_prefix(name));
            line.unwrap_or_default().trim().to_owned()
        };
        if field("Name:") != "pylon-web-page" {
            return None;
        }
        let namespace = |pid: &str| std::fs::read_link(format!("/proc/{pid}/ns/user")).ok();
        let apart = namespace(&pid.to_string()).is_some_and(|it| Some(it) != namespace("self"));
        Some(
            field("Seccomp:") == "2"
                && field("NoNewPrivs:") == "1"
                && field("CapEff:") == "0000000000000000"
                && field("NSpid:").split_whitespace().count() > 1
                && apart,
        )
    }
}

#[cfg(windows)]
mod this_system {
    use super::*;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::{
        Foundation::{FILETIME, INVALID_HANDLE_VALUE, WAIT_TIMEOUT},
        Security::*,
        System::{Diagnostics::ToolHelp::*, ProcessStatus::*, Threading::*},
    };

    /// Each process with the one that started it. The system gives numbers out again and does not
    /// take back what it noted as a parent, so a process older than its parent is somebody else's.
    pub fn parents() -> Vec<(u32, u32)> {
        let mut parents = noted_parents();
        parents.retain(|(pid, parent)| {
            let times = began(*pid).zip(began(*parent));
            times.is_some_and(|(child, parent)| child >= parent)
        });
        parents
    }

    /// When a process began, in the system's own units.
    fn began(pid: u32) -> Option<u64> {
        let process = open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
        let [created, ..] = times(&process);
        Some(created)
    }

    /// Created, ended, time in the system and time in the program: 100 ns each.
    fn times(process: &OwnedHandle) -> [u64; 4] {
        // SAFETY: four valid places.
        let times = unsafe {
            let mut times: [FILETIME; 4] = std::mem::zeroed();
            let [a, b, c, d] = &mut times;
            GetProcessTimes(process.as_raw_handle(), a, b, c, d);
            times
        };
        times.map(|time| (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime))
    }

    fn noted_parents() -> Vec<(u32, u32)> {
        let mut parents = Vec::new();
        // SAFETY: the snapshot is ours to close, and the entry says its own size.
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            assert_ne!(snapshot, INVALID_HANDLE_VALUE);
            let snapshot = OwnedHandle::from_raw_handle(snapshot);
            let mut entry: PROCESSENTRY32W = std::mem::zeroed();
            entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
            let mut more = Process32FirstW(snapshot.as_raw_handle(), &mut entry);
            while more != 0 {
                parents.push((entry.th32ProcessID, entry.th32ParentProcessID));
                more = Process32NextW(snapshot.as_raw_handle(), &mut entry);
            }
        }
        parents
    }

    fn open(pid: u32, rights: u32) -> Option<OwnedHandle> {
        // SAFETY: a plain call; what it gives is closed by its owner.
        unsafe {
            let process = OpenProcess(rights, 0, pid);
            (!process.is_null()).then(|| OwnedHandle::from_raw_handle(process))
        }
    }

    pub fn lives(pid: u32) -> bool {
        // SAFETY: the handle is open.
        open(pid, PROCESS_SYNCHRONIZE)
            .is_some_and(|it| unsafe { WaitForSingleObject(it.as_raw_handle(), 0) } == WAIT_TIMEOUT)
    }

    pub fn kill(pid: u32) {
        if let Some(process) = open(pid, PROCESS_TERMINATE) {
            // SAFETY: a process of a test's own helper.
            unsafe { TerminateProcess(process.as_raw_handle(), 9) };
        }
    }

    pub fn used(pid: u32) -> Duration {
        let Some(process) = open(pid, PROCESS_QUERY_LIMITED_INFORMATION) else {
            return Duration::ZERO;
        };
        let [_, _, system, program] = times(&process);
        Duration::from_nanos((system + program) * 100)
    }

    pub fn private(pid: u32) -> u64 {
        let Some(process) = open(pid, PROCESS_QUERY_LIMITED_INFORMATION) else {
            return 0;
        };
        // SAFETY: a structure of the size given, which starts as the smaller one the call names.
        unsafe {
            let mut memory: PROCESS_MEMORY_COUNTERS_EX = std::mem::zeroed();
            let size = size_of_val(&memory) as u32;
            let place = std::ptr::from_mut(&mut memory).cast();
            K32GetProcessMemoryInfo(process.as_raw_handle(), place, size);
            memory.PrivateUsage as u64
        }
    }

    /// Whether this is one of the processes that have the fewest rights, as those that run pages
    /// must be, and if so whether its token is a restricted one.
    pub fn page(pid: u32) -> Option<bool> {
        const LOW: u32 = 0x1000;
        // SAFETY: the buffer is large enough for a label with its SID and aligned for it, and is
        // read only after the call has filled it.
        unsafe {
            let process = open(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
            let mut token = std::ptr::null_mut();
            if OpenProcessToken(process.as_raw_handle(), TOKEN_QUERY, &mut token) == 0 {
                return None;
            }
            let token = OwnedHandle::from_raw_handle(token);
            let mut buffer = [0u64; 32];
            let (mut used, size) = (0, size_of_val(&buffer) as u32);
            let place = buffer.as_mut_ptr().cast();
            let handle = token.as_raw_handle();
            if GetTokenInformation(handle, TokenIntegrityLevel, place, size, &mut used) == 0 {
                return None;
            }
            let label = &*buffer.as_ptr().cast::<TOKEN_MANDATORY_LABEL>();
            let last = u32::from(*GetSidSubAuthorityCount(label.Label.Sid)) - 1;
            let level = *GetSidSubAuthority(label.Label.Sid, last);
            (level < LOW).then(|| IsTokenRestricted(handle) != 0)
        }
    }
}
