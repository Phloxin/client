//! Whether the processes that run pages are confined, read from the system and not from what the
//! engine was asked for.

use pylon_web_ipc::SandboxReport;

/// In a process that runs pages, once: marks it so that `report` in the helper itself knows it. The
/// engine's processes cannot be told apart by their command lines on Linux, where they are copies
/// of one.
#[cfg(target_os = "linux")]
pub fn mark_page_process() {
    // SAFETY: a plain call with a C string. The sandbox allows it.
    unsafe { libc::prctl(libc::PR_SET_NAME, PAGE_PROCESS.as_ptr()) };
}

#[cfg(windows)]
pub fn mark_page_process() {}

#[cfg(target_os = "linux")]
const PAGE_PROCESS: &std::ffi::CStr = c"pylon-web-page";

/// All of the helper's processes, and whether those that run pages are confined: each has a system
/// call filter, cannot gain rights, and is in namespaces of its own. False when none is found.
///
/// `_pid` is the page process that reported itself; here the process name mark is used.
#[cfg(target_os = "linux")]
pub fn report(_pid: u32) -> SandboxReport {
    use std::{collections::BTreeMap, fs, io::ErrorKind};

    let field = |status: &str, name: &str| {
        let value = status.lines().find_map(|l| l.strip_prefix(name));
        value
            .and_then(|l| l.strip_prefix(':'))
            .unwrap_or("")
            .trim()
            .to_owned()
    };
    let mut parents = BTreeMap::new();
    for entry in fs::read_dir("/proc").into_iter().flatten().flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(|name| name.parse::<u32>().ok()) else {
            continue;
        };
        let Ok(status) = fs::read_to_string(format!("/proc/{pid}/status")) else {
            continue;
        };
        let parent: u32 = field(&status, "PPid").parse().unwrap_or(0);
        parents.insert(pid, (parent, status));
    }
    let us = std::process::id();
    let ours = |mut pid: u32| {
        // No chain of parents is longer than there are processes.
        for _ in 0..parents.len() {
            if pid == us {
                return true;
            }
            match parents.get(&pid) {
                Some((parent, _)) => pid = *parent,
                None => return false,
            }
        }
        false
    };
    let own = fs::read_link("/proc/self/ns/user").ok();

    let mut processes = Vec::new();
    let mut pages = Vec::new();
    for (pid, (_, status)) in parents.iter().filter(|(pid, _)| ours(**pid)) {
        let line = fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
        let line = String::from_utf8_lossy(&line).into_owned();
        let kind = line.split('\0').find_map(|a| a.strip_prefix("--type="));
        let is_page = field(status, "Name").as_bytes() == PAGE_PROCESS.to_bytes();
        let kind = if is_page {
            "page"
        } else {
            kind.unwrap_or("helper")
        };
        let filter = field(status, "Seccomp") == "2";
        let no_new_rights = field(status, "NoNewPrivs") == "1";
        let theirs = match fs::read_link(format!("/proc/{pid}/ns/user")) {
            Ok(link) => Some(link),
            // A process that exited during the scan no longer runs any page.
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(_) => None,
        };
        let apart = theirs.is_some() && theirs != own;
        if is_page {
            pages.push(filter && no_new_rights && apart);
        }
        let says = format!("filter={filter} no_new_rights={no_new_rights} own_namespace={apart}");
        processes.push((kind.to_owned(), says));
    }
    SandboxReport {
        renderers_confined: !pages.is_empty() && pages.iter().all(|confined| *confined),
        processes,
    }
}

/// Records `pid` if it is currently live in `live` and evicts any previously tracked page process
/// that has exited or whose process identifier has been reused for a newer process.
#[cfg(any(windows, test))]
fn update_pages(
    pages: &mut std::collections::BTreeMap<u32, u64>,
    pid: u32,
    live: &std::collections::BTreeMap<u32, u64>,
) -> std::collections::BTreeSet<u32> {
    if let Some(&created) = live.get(&pid) {
        pages.insert(pid, created);
    }
    pages.retain(|p, created| live.get(p) == Some(created));
    pages.keys().copied().collect()
}

/// All of the helper's processes, and whether those that run pages are confined: each has a
/// restricted token at the lowest level of trust. False when none is found.
///
/// `pid` is the page process that reported itself when it began.
#[cfg(windows)]
pub fn report(pid: u32) -> SandboxReport {
    use std::{collections::BTreeMap, sync::Mutex};

    static PAGES: Mutex<BTreeMap<u32, u64>> = Mutex::new(BTreeMap::new());

    let family = family();
    let live_pages = {
        let mut pages = PAGES.lock().unwrap();
        update_pages(&mut pages, pid, &family)
    };
    let mut processes = Vec::new();
    let mut confined = Vec::new();
    for &p in family.keys() {
        let is_page = live_pages.contains(&p);
        let Some(token) = token::of(p) else {
            // One that has ended since runs no page any more.
            continue;
        };
        if is_page {
            confined.push(token.restricted && token.level < token::LOW);
        }
        let kind = match p {
            p if p == std::process::id() => "helper",
            _ if is_page => "page",
            _ => "other",
        };
        let says = format!("restricted={} level={:#x}", token.restricted, token.level);
        processes.push((kind.to_owned(), says));
    }
    SandboxReport {
        renderers_confined: !confined.is_empty() && confined.iter().all(|confined| *confined),
        processes,
    }
}

/// When a process began, in the system's own units.
#[cfg(windows)]
fn began(pid: u32) -> Option<u64> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::{Foundation::FILETIME, System::Threading::*};
    // SAFETY: the handle is closed by its owner, and the four places are valid.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let process = OwnedHandle::from_raw_handle(process);
        let mut times: [FILETIME; 4] = std::mem::zeroed();
        let [created, a, b, c] = &mut times;
        if GetProcessTimes(process.as_raw_handle(), created, a, b, c) == 0 {
            return None;
        }
        Some((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
    }
}

/// This process and all it started, with each process's creation time. The system gives numbers out
/// again and does not take back what it noted as a parent, so a process older than its parent is
/// somebody else's.
#[cfg(windows)]
fn family() -> std::collections::BTreeMap<u32, u64> {
    use std::{
        collections::BTreeMap,
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    };
    use windows_sys::Win32::{Foundation::INVALID_HANDLE_VALUE, System::Diagnostics::ToolHelp::*};

    let mut parents = Vec::new();
    // SAFETY: the snapshot is ours to close, and the entry says its own size as the call needs.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return BTreeMap::new();
        }
        let snapshot = OwnedHandle::from_raw_handle(snapshot);
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(snapshot.as_raw_handle(), &mut entry);
        while more != 0 {
            parents.push((entry.th32ProcessID, entry.th32ParentProcessID));
            more = Process32NextW(snapshot.as_raw_handle(), &mut entry);
        }
    }
    let us = std::process::id();
    let Some(us_began) = began(us) else {
        return BTreeMap::new();
    };
    let mut found = BTreeMap::from([(us, us_began)]);
    let mut queue = vec![(us, us_began)];
    let mut at = 0;
    while at < queue.len() {
        let (parent, parent_began) = queue[at];
        for &(child, p) in &parents {
            if p != parent || child == parent || found.contains_key(&child) {
                continue;
            }
            if let Some(child_began) = began(child)
                && child_began >= parent_began
            {
                found.insert(child, child_began);
                queue.push((child, child_began));
            }
        }
        at += 1;
    }
    found
}

#[cfg(windows)]
mod token {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::{Security::*, System::Threading::*};

    /// The integrity level of what runs with few rights. Pages run below it.
    pub const LOW: u32 = 0x1000;

    pub struct Token {
        pub restricted: bool,
        pub level: u32,
    }

    /// None when the process has gone or does not let itself be asked.
    pub fn of(pid: u32) -> Option<Token> {
        // SAFETY: each handle is closed by its owner, the buffer is large enough for a label with
        // its SID and aligned for it, and the label is read only after the call filled it.
        unsafe {
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if process.is_null() {
                return None;
            }
            let process = OwnedHandle::from_raw_handle(process);
            let mut token = std::ptr::null_mut();
            if OpenProcessToken(process.as_raw_handle(), TOKEN_QUERY, &mut token) == 0 {
                return None;
            }
            let token = OwnedHandle::from_raw_handle(token);
            let mut buffer = [0u64; 32];
            let mut used = 0;
            let size = size_of_val(&buffer) as u32;
            let token = token.as_raw_handle();
            let place = buffer.as_mut_ptr().cast();
            if GetTokenInformation(token, TokenIntegrityLevel, place, size, &mut used) == 0 {
                return None;
            }
            let label = &*buffer.as_ptr().cast::<TOKEN_MANDATORY_LABEL>();
            let count = *GetSidSubAuthorityCount(label.Label.Sid);
            let last = u32::from(count).checked_sub(1)?;
            Some(Token {
                restricted: IsTokenRestricted(token) != 0,
                level: *GetSidSubAuthority(label.Label.Sid, last),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::update_pages;
    use std::collections::{BTreeMap, BTreeSet};

    #[test]
    fn dead_and_reused_page_pids_are_evicted() {
        let mut pages = BTreeMap::new();
        let live = BTreeMap::from([(10, 100), (20, 200)]);
        assert_eq!(update_pages(&mut pages, 20, &live), BTreeSet::from([20]));

        // Process 20 exited and its PID was reused by a newer non-page child; process 30 is the new
        // page process.
        let live = BTreeMap::from([(10, 100), (20, 500), (30, 600)]);
        assert_eq!(update_pages(&mut pages, 30, &live), BTreeSet::from([30]));
        assert_eq!(pages, BTreeMap::from([(30, 600)]));

        // Process 30 exited before the next scan, and process 40 also exited before the scan.
        let live = BTreeMap::from([(10, 100)]);
        assert_eq!(update_pages(&mut pages, 40, &live), BTreeSet::new());
        assert!(pages.is_empty());
    }
}
