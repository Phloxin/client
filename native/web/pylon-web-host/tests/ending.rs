//! What is left of the helper and what is told, however it ends.

mod common;

use std::{
    io::{BufRead, BufReader},
    path::PathBuf,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use common::{
    SOON, document_spec, engine, engine_with,
    system::{family, kill, lives},
};
use pylon_web_host::{CannotStart, HelperState, HostConfig, Stopped, SurfaceEvent, WebHost};

/// Every profile folder of a client process that is still there.
fn profiles(of: u32) -> Vec<PathBuf> {
    let name = format!("pylon-web-{of}-");
    let folder = std::fs::read_dir(std::env::temp_dir()).unwrap().flatten();
    let ours = folder.filter(|entry| entry.file_name().to_string_lossy().starts_with(&name));
    ours.map(|entry| entry.path()).collect()
}

fn files(folder: &std::path::Path, to: &mut Vec<(PathBuf, u64)>) {
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let data = entry.metadata().unwrap();
        if data.is_dir() {
            files(&entry.path(), to);
        } else {
            to.push((entry.path(), data.len()));
        }
    }
}

/// How long the system may take to clear away processes that were ended all at once. They run nothing
/// any more soon after, but Windows needs over a second on a slow machine for the memory of seven.
const CLEARED: Duration = Duration::from_secs(if cfg!(windows) { 4 } else { 1 });

fn wait_until(what: &str, most: Duration, mut there: impl FnMut() -> bool) -> Duration {
    let began = Instant::now();
    while !there() {
        assert!(began.elapsed() < most, "{what} took over {most:?}");
        std::thread::sleep(Duration::from_millis(5));
    }
    began.elapsed()
}

#[test]
fn it_ends_when_no_page_is_open_and_nothing_of_it_is_left() {
    let idle = Duration::from_secs(1);
    let Some(engine) = engine_with(|config| config.idle = idle) else {
        return;
    };
    assert_eq!(engine.host.state(), HelperState::NotStarted);
    // The page writes to every kind of storage there is.
    let script = "document.cookie = 'marker-in-a-cookie=1; max-age=99999';
        try { localStorage.x = 'marker-in-storage' } catch {}
        (async () => {
          try { const c = await caches.open('c'); await c.put('/x', new Response('marker-in-a-cache')) } catch {}
          await new Promise((done) => { const r = indexedDB.open('d', 1);
            r.onupgradeneeded = () => r.result.createObjectStore('s'); r.onerror = done;
            r.onsuccess = () => { const t = r.result.transaction('s', 'readwrite');
              t.objectStore('s').put('marker-in-a-database', 1); t.oncomplete = done } });
          say({ stored: [localStorage.x, document.cookie] }) })()";
    let mut page = engine.document("", script);
    let stored = page.said("stored");
    eprintln!("the page has stored {stored}");
    std::thread::sleep(Duration::from_secs(2));
    let folders = profiles(std::process::id());
    assert_eq!(folders.len(), 1, "{folders:?}");
    let (mut left, mut kept) = (Vec::new(), Vec::new());
    files(&folders[0], &mut left);
    if let Some(copy) = std::env::var_os("PYLON_WEB_COPY") {
        let _ = Command::new("cp")
            .arg("-r")
            .arg(&folders[0])
            .arg(copy)
            .status();
    }
    for (path, size) in &left {
        eprintln!(
            "{size:>8}  {}",
            path.strip_prefix(&folders[0]).unwrap().display()
        );
        let content = std::fs::read(path).unwrap_or_default();
        for marker in ["marker-in", "shell.invalid"] {
            let found = content
                .windows(marker.len())
                .any(|part| part == marker.as_bytes());
            if found {
                kept.push(format!("{} has {marker}", path.display()));
            }
        }
    }
    assert_eq!(kept, Vec::<String>::new());
    // A name in there ends in `_0` for each thing fetched.
    let fetched = left.iter().filter(|(path, _)| {
        path.parent()
            .is_some_and(|folder| folder.ends_with("Cache_Data"))
            && path.to_string_lossy().ends_with("_0")
    });
    assert_eq!(
        fetched.count(),
        0,
        "the engine has fetched something for itself"
    );
    let root = engine.host.helper_pid().unwrap();
    let all = family(root);
    assert!(all.len() > 3, "{all:?}");
    drop(page);
    let took = wait_until("the end", idle + SOON, || {
        !all.iter().any(|pid| lives(*pid))
    });
    eprintln!(
        "{} processes gone {took:?} after the last page closed",
        all.len()
    );
    assert!(took >= idle);
    wait_until("the state", SOON, || {
        engine.host.state() == HelperState::NotStarted
    });
    wait_until("the folder's end", SOON, || {
        profiles(std::process::id()).is_empty()
    });
    // And from nothing again.
    let mut page = engine.document("", "say({ ready: 1 })");
    page.said("ready");
    page.first_picture();
}

#[test]
fn killed_it_is_told_and_starts_again() {
    let Some(engine) = engine() else { return };
    let mut first = engine.document("", "say({ ready: 1 })");
    let mut second = engine.document("", "say({ ready: 1 })");
    first.said("ready");
    second.said("ready");
    let root = engine.host.helper_pid().unwrap();
    let all = family(root);
    kill(root);
    let killed = Instant::now();
    for page in [&mut first, &mut second] {
        let why = page.wait("end", SOON, |event| match event {
            SurfaceEvent::Stopped(why) => Some(why.clone()),
            _ => None,
        });
        // On Windows whoever ends a process gives it a code.
        let code = cfg!(windows).then_some(9);
        assert_eq!(why, Stopped::Exited { code });
    }
    eprintln!("told {:?} after", killed.elapsed());
    let took = wait_until("the others' end", CLEARED, || {
        !all.iter().any(|pid| lives(*pid))
    });
    eprintln!("{} processes gone {took:?} after that", all.len());
    // Nothing done to a page that is gone does harm.
    first.surface.post_document("1", None);
    assert!(first.surface.take_frame().is_none() || first.surface.take_frame().is_none());
    let mut again = engine.document("", "say({ ready: 1 })");
    again.said("ready");
    again.first_picture();
    assert_ne!(engine.host.helper_pid(), Some(root));
}

/// Is run in a process of its own by the test below, and never ends by itself.
#[test]
fn a_client_to_be_killed() {
    if std::env::var_os("PYLON_WEB_TO_BE_KILLED").is_none() {
        return;
    }
    let host = WebHost::new(HostConfig::new(common::helper().unwrap()), |_| {});
    let (tell, told) = std::sync::mpsc::channel();
    let _surface = host
        .open(document_spec("", "say({ ready: 1 })"), move |event| {
            let _ = tell.send(event);
        })
        .unwrap();
    while !matches!(told.recv().unwrap(), SurfaceEvent::Page(_)) {}
    let all = family(host.helper_pid().unwrap());
    let all: Vec<String> = all.iter().map(u32::to_string).collect();
    // On a line of its own, whatever the test runner has written before.
    println!("\nprocesses {}", all.join(" "));
    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
}

#[test]
fn it_ends_with_a_client_that_is_killed() {
    if common::helper().is_none() {
        return;
    }
    let mut client = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "a_client_to_be_killed", "--nocapture"])
        .env("PYLON_WEB_TO_BE_KILLED", "1")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(client.stdout.take().unwrap()).lines();
    let all: Vec<u32> = loop {
        let line = lines.next().unwrap().unwrap();
        if let Some(pids) = line.strip_prefix("processes ") {
            break pids.split(' ').map(|pid| pid.parse().unwrap()).collect();
        }
    };
    assert!(
        all.len() > 3 && all.iter().all(|pid| lives(*pid)),
        "{all:?}"
    );
    let client_pid = client.id();
    client.kill().unwrap();
    client.wait().unwrap();
    let took = wait_until("their end", CLEARED, || !all.iter().any(|pid| lives(*pid)));
    eprintln!("{} processes gone {took:?} after the client", all.len());
    // Its folder is swept by the next client.
    assert_eq!(profiles(client_pid).len(), 1);
    let Some(engine) = engine() else { return };
    engine.document("", "say({ ready: 1 })").said("ready");
    assert_eq!(profiles(client_pid).len(), 0);
}

#[cfg(target_os = "linux")]
#[test]
fn where_no_sandbox_can_be_made_it_does_not_start_and_says_why() {
    use std::os::unix::fs::PermissionsExt;
    let Some(helper) = common::helper() else {
        return;
    };
    let path = std::env::var_os("PATH").unwrap_or_default();
    let found = std::env::split_paths(&path).any(|folder| folder.join("bwrap").exists());
    if !found {
        return common::skipped("no bwrap, so a system without user namespaces was not played");
    }
    let script = std::env::temp_dir().join(format!("pylon-no-namespaces-{}", std::process::id()));
    let inside = "exec bwrap --unshare-user --disable-userns --dev-bind / /";
    let text = format!("#!/bin/sh\n{inside} '{}' \"$@\"\n", helper.display());
    std::fs::write(&script, text).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
    let Some(engine) = engine_with(|config| config.helper = script.clone()) else {
        return;
    };
    let mut page = engine.document("", "say({ ready: 1 })");
    let why = page.wait("end", SOON, |event| match event {
        SurfaceEvent::Stopped(why) => Some(why.clone()),
        _ => None,
    });
    std::fs::remove_file(&script).unwrap();
    assert_eq!(why, Stopped::CannotStart(CannotStart::NoUserNamespaces));
    let state = engine.host.state();
    assert_eq!(
        state,
        HelperState::CannotStart(CannotStart::NoUserNamespaces)
    );
    eprintln!("{}", CannotStart::NoUserNamespaces);
}

/// The helper's code in a program of its own, where the engine has nothing to confine pages with.
#[cfg(windows)]
#[test]
fn started_by_anything_but_the_engines_own_program_it_does_not_run() {
    let Some(helper) = common::helper() else {
        return;
    };
    let plain = helper.with_file_name("pylon-web-helper.exe");
    if !plain.exists() {
        return common::skipped("no pylon-web-helper.exe beside the helper, so it was not tried");
    }
    let Some(engine) = engine_with(|config| config.helper = plain.clone()) else {
        return;
    };
    let mut page = engine.document("", "say({ ready: 1 })");
    let why = page.wait("end", SOON, |event| match event {
        SurfaceEvent::Stopped(why) => Some(why.clone()),
        _ => None,
    });
    assert_eq!(why, Stopped::CannotStart(CannotStart::SandboxOff));
}
