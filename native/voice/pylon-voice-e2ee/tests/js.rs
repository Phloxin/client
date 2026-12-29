// The Electron client's own E2EE worker (worker.js around the WASM build of pylon-e2ee, run in
// Node by tests/js/members.mjs) and Rust members in one group, through the real delivery
// service: each side founds, commits for and welcomes the other, and frames the worker's sending
// key seals open with the keys the Rust members hand out for it.
//
// Needs `node` on PATH and the built WASM package:
//   PYLON_E2EE_JS_PKG=<client>/src/renderer/src/lib/e2ee/pkg \
//     cargo test -p pylon-voice-e2ee --test js -- --ignored
// The worker defaults to this checkout's; PYLON_E2EE_WORKER names another worker.js.

#[allow(dead_code)]
mod support;

use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    rc::Rc,
    time::Instant,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use pylon_voice_e2ee::{Fatal, FatalReason, Now, Output, SendingKey, Status, StatusKind};
use pylon_voice_signal::{ErrorCode, GroupEvent, GroupParams, GroupRequest};
use serde_json::{Value, json};
use support::call::{Call, Peer};

/// The Node process and what its workers posted that nobody has read yet.
struct Members {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    pending: HashMap<usize, VecDeque<Value>>,
    next_ping: u64,
}

impl Members {
    fn start() -> Rc<RefCell<Members>> {
        let pkg = std::env::var("PYLON_E2EE_JS_PKG")
            .expect("PYLON_E2EE_JS_PKG must name the built WASM package (lib/e2ee/pkg)");
        let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let worker = std::env::var("PYLON_E2EE_WORKER").map_or_else(
            |_| manifest.join("../../../src/renderer/src/lib/e2ee/worker.js"),
            PathBuf::from,
        );
        let scratch = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("pylon-voice-e2ee-js");
        std::fs::create_dir_all(&scratch).unwrap();
        let mut child = Command::new("node")
            // The WASM package and engineKids.js are ES modules without a package.json saying so.
            .arg("--no-warnings")
            .arg(manifest.join("tests/js/members.mjs"))
            .arg(&pkg)
            .arg(worker.canonicalize().expect("worker.js"))
            .arg(&scratch)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("node on PATH");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Rc::new(RefCell::new(Members {
            child,
            stdin,
            stdout,
            pending: HashMap::new(),
            next_ping: 0,
        }))
    }

    fn send(&mut self, command: Value) {
        writeln!(self.stdin, "{command}").unwrap();
        self.stdin.flush().unwrap();
    }

    /// Sends `message` to worker `at` and returns everything it posted up to having handled it.
    fn exchange(&mut self, at: usize, message: Option<Value>) -> Vec<Value> {
        if let Some(message) = message {
            self.send(json!({ "to": at, "message": message }));
        }
        self.next_ping += 1;
        let id = self.next_ping;
        self.send(json!({ "ping": at, "id": id }));
        loop {
            let mut line = String::new();
            assert!(
                self.stdout.read_line(&mut line).unwrap() > 0,
                "the Node members exited"
            );
            let line: Value = serde_json::from_str(&line).unwrap();
            if line["pong"].as_u64() == Some(at as u64) && line["id"].as_u64() == Some(id) {
                break;
            }
            let from = line["from"].as_u64().expect("a worker message") as usize;
            self.pending
                .entry(from)
                .or_default()
                .push_back(line["message"].clone());
        }
        self.pending.remove(&at).map(Vec::from).unwrap_or_default()
    }
}

impl Drop for Members {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// One worker.js member.
struct JsPeer {
    members: Rc<RefCell<Members>>,
    at: usize,
    client_id: u64,
    status: Value,
    media_ready: bool,
}

impl JsPeer {
    fn spawn(members: &Rc<RefCell<Members>>, at: usize, client_id: u64) -> Self {
        members
            .borrow_mut()
            .send(json!({ "spawn": at, "selfId": client_id.to_string() }));
        let mut peer = Self {
            members: members.clone(),
            at,
            client_id,
            status: Value::Null,
            media_ready: false,
        };
        assert!(peer.exchange(None).is_empty());
        peer
    }

    fn exchange(&mut self, message: Option<Value>) -> Vec<Output> {
        let posted = self.members.borrow_mut().exchange(self.at, message);
        let mut outputs = Vec::new();
        for message in posted {
            match message["type"].as_str() {
                Some("request") => outputs.push(Output::Request(
                    serde_json::from_value::<GroupRequest>(message["request"].clone()).unwrap(),
                )),
                Some("fatal") => {
                    let reason = match message["reason"].as_str() {
                        Some("update-required") => FatalReason::UpdateRequired,
                        _ => FatalReason::E2eeFailed,
                    };
                    outputs.push(Output::Fatal(Fatal {
                        reason,
                        detail: String::new(),
                    }));
                }
                Some("status") => {
                    let ready = message["mediaReady"].as_bool() == Some(true);
                    if ready != self.media_ready {
                        self.media_ready = ready;
                        outputs.push(Output::MediaReady(ready));
                    }
                    self.status = message;
                }
                _ => {}
            }
        }
        outputs
    }

    fn group(&mut self, event: &GroupEvent) -> Vec<Output> {
        let event = serde_json::to_value(event).unwrap();
        self.exchange(Some(json!({ "type": "group", "event": event })))
    }
}

impl Peer for JsPeer {
    fn client_id(&self) -> u64 {
        self.client_id
    }
    fn join(&mut self, params: &GroupParams, moved: bool, _: Now) -> Vec<Output> {
        let params = serde_json::to_value(params).unwrap();
        self.exchange(Some(
            json!({ "type": "join", "params": params, "move": moved }),
        ))
    }
    fn leave(&mut self) -> Vec<Output> {
        self.exchange(Some(json!({ "type": "leave" })))
    }
    fn session_ended(&mut self) -> Vec<Output> {
        self.exchange(Some(json!({ "type": "suspend" })))
    }
    fn detach(&mut self) -> Vec<Output> {
        self.exchange(Some(json!({ "type": "session-detached" })))
    }
    fn resume(&mut self, _: Now) -> Vec<Output> {
        self.exchange(Some(json!({ "type": "resume" })))
    }
    fn event(&mut self, event: &GroupEvent, _: Now) -> Vec<Output> {
        self.group(event)
    }
    fn request_failed(
        &mut self,
        request: &GroupRequest,
        code: ErrorCode,
        message: &str,
        _: Now,
    ) -> Vec<Output> {
        let request = match request {
            GroupRequest::KeyPackage { .. } => "KeyPackage",
            GroupRequest::GroupCreated { .. } => "GroupCreated",
            GroupRequest::Commit { .. } => "Commit",
            GroupRequest::Ready { .. } => "Ready",
        };
        self.exchange(Some(json!({
            "type": "request-failed",
            "request": request,
            "code": code.to_string(),
            "message": message,
        })))
    }
    // The worker runs its own timers, in real time.
    fn poll(&mut self, _: Now) -> Vec<Output> {
        Vec::new()
    }
    fn deadline(&self) -> Option<Instant> {
        None
    }
    fn status(&mut self) -> Status {
        self.exchange(None);
        let status = &self.status;
        let kind = match status["status"].as_str() {
            Some("ready") => StatusKind::Ready,
            Some("keyed") => StatusKind::Keyed,
            Some("joining") => StatusKind::Joining,
            Some("failed") => StatusKind::Failed,
            _ => StatusKind::Idle,
        };
        Status {
            kind,
            fatal: None,
            epoch: status["epoch"].as_u64(),
            call_code: status["callCode"].as_str().map(str::to_owned),
            roster: status["roster"]
                .as_array()
                .map(|ids| {
                    ids.iter()
                        .map(|id| id.as_str().unwrap().parse().unwrap())
                        .collect()
                })
                .unwrap_or_default(),
            media_ready: status["mediaReady"].as_bool() == Some(true),
        }
    }
    fn engine_key(&mut self) -> Option<(SendingKey, u8)> {
        let reply = self
            .members
            .borrow_mut()
            .exchange(self.at, Some(json!({ "type": "engine-key", "request": 1 })));
        let reply = reply
            .into_iter()
            .find(|m| m["type"] == "engine-key")
            .expect("the worker answers engine-key");
        if reply["ok"] != true {
            return None;
        }
        self.members.borrow_mut().exchange(
            self.at,
            Some(json!({ "type": "engine-release", "engine": reply["engine"] })),
        );
        let key = STANDARD.decode(reply["key"].as_str().unwrap()).unwrap();
        Some((
            SendingKey {
                format: reply["format"].as_u64().unwrap() as u8,
                epoch: reply["epoch"].as_u64().unwrap() as u8,
                key: key.try_into().unwrap(),
            },
            reply["kid"].as_u64().unwrap() as u8,
        ))
    }
    fn reports_receive_keys(&self) -> bool {
        false
    }
}

const A: u64 = 101;
const B: u64 = 102;
const C: u64 = 103;
const D: u64 = 104;

#[test]
#[ignore = "needs node and the built WASM package (PYLON_E2EE_JS_PKG)"]
fn worker_js_and_rust_members_share_one_group() {
    let members = Members::start();
    let mut call = Call::new();

    // The worker founds, and commits the Rust member's join.
    let b = call.add_peer(Box::new(JsPeer::spawn(&members, 0, B)));
    call.settle();
    call.assert_agree(&[b]);
    let a = call.add(A);
    call.settle();
    assert!(
        call.clients[b]
            .sent
            .iter()
            .any(|r| matches!(r, GroupRequest::Commit { .. }))
    );
    call.assert_agree(&[b, a]);
    call.assert_everyone_hears_everyone(&[b, a]);

    // Another worker and another Rust member join.
    let d = call.add_peer(Box::new(JsPeer::spawn(&members, 1, D)));
    call.settle();
    let c = call.add(C);
    call.settle();
    call.assert_agree(&[b, a, d, c]);
    call.assert_everyone_hears_everyone(&[b, a, d, c]);

    // The founding worker leaves: the Rust member is the longest standing and commits it.
    let epoch = call.node.epoch().unwrap();
    call.leave(b);
    call.settle();
    assert_eq!(call.node.epoch(), Some(epoch + 1));
    assert!(
        call.clients[a]
            .sent
            .iter()
            .any(|r| matches!(r, GroupRequest::Commit { epoch: e, .. } if *e == epoch))
    );
    call.assert_agree(&[a, d, c]);
    call.assert_everyone_hears_everyone(&[a, d, c]);

    // The remaining worker's session is replaced, and it rejoins the same group.
    let group = call.node.group_id();
    call.new_session(d);
    call.settle();
    assert_eq!(call.node.group_id(), group);
    call.assert_agree(&[a, d, c]);
    call.assert_everyone_hears_everyone(&[a, d, c]);

    // A Rust member leaves: the other Rust member commits, and the worker follows it to the next
    // epoch.
    call.leave(c);
    call.settle();
    call.assert_agree(&[a, d]);
    call.assert_everyone_hears_everyone(&[a, d]);

    // The worker's socket goes down while it waits for keys, its key package lost: the resume
    // sends a fresh one at once, not a join timeout later.
    call.clients[d].lose_key_packages = 1;
    call.inject(d, GroupEvent::Rejoin);
    let packages = call.clients[d].key_packages_sent();
    call.pause(d);
    assert_eq!(call.status(d).kind, StatusKind::Joining);
    call.resume(d);
    assert_eq!(call.clients[d].key_packages_sent(), packages + 1);
    call.settle();
    call.assert_agree(&[a, d]);
    call.assert_everyone_hears_everyone(&[a, d]);

    // A keyed worker's resume sends nothing.
    call.pause(d);
    call.resume(d);
    call.settle();
    assert_eq!(call.clients[d].key_packages_sent(), packages + 1);

    // A Commit or Welcome it cannot process, whatever its epoch, is a failed join, and it
    // rejoins: the node never sends one twice.
    let last = |call: &Call, pick: fn(&GroupEvent) -> bool| {
        call.clients[d]
            .seen
            .iter()
            .rev()
            .find(|event| pick(event))
            .cloned()
            .expect("no such event")
    };
    let epoch = call.node.epoch().unwrap();
    let events = [
        last(&call, |e| matches!(e, GroupEvent::Commit { .. })),
        last(&call, |e| matches!(e, GroupEvent::Welcome { .. })),
        GroupEvent::Commit {
            epoch,
            commit: STANDARD.encode(b"junk"),
        },
    ];
    for (n, event) in events.into_iter().enumerate() {
        call.inject(d, event);
        assert_eq!(call.clients[d].key_packages_sent(), packages + 2 + n);
        // Rejoins this close together can find the node's key package budget spent, and wait
        // for its refill.
        call.run_for(std::time::Duration::from_secs(10));
        call.settle();
        call.assert_agree(&[a, d]);
        call.assert_everyone_hears_everyone(&[a, d]);
    }

    for client in &call.clients {
        assert!(client.fatal.is_none(), "client {} failed", client.id());
    }
}

#[test]
#[ignore = "needs node and the built WASM package (PYLON_E2EE_JS_PKG)"]
fn a_worker_keyed_with_a_second_key_package_outstanding_follows_a_refounding() {
    const M: u64 = 105;
    let members = Members::start();
    let mut call = Call::new();
    call.add(A);
    call.settle();
    call.add(B);
    call.settle();
    // A loses the commit adding the worker M, so that change stalls at the node.
    call.clients[0].lose_commits = 1;
    let m = call.add_peer(Box::new(JsPeer::spawn(&members, 0, M)));
    call.pause(m);
    call.run_for(std::time::Duration::from_millis(60));
    // C asks to join while that change is stalled.
    let c = call.add(C);
    // M's socket comes back while its first key package is still in the stalled round: it sends
    // a second one, which stays outstanding at the node.
    call.resume(m);
    assert_eq!(call.clients[m].key_packages_sent(), 2);
    // M is keyed by the first key package's Welcome.
    for _ in 0..400 {
        call.run_for(std::time::Duration::from_millis(10));
        if call.status(m).kind != StatusKind::Joining {
            break;
        }
    }
    assert_ne!(call.status(m).kind, StatusKind::Joining);
    // Then nobody commits the next round, and the node founds the group again: the worker must
    // take the new group's Welcome and Commits, whatever their epochs.
    call.clients[0].lose_commits = 1;
    call.clients[1].lose_commits = 1;
    let group = call.node.group_id();
    call.settle();
    call.run_for(std::time::Duration::from_secs(20));
    call.settle();
    assert_ne!(call.node.group_id(), group);
    call.assert_agree(&[0, 1, m, c]);
    call.assert_everyone_hears_everyone(&[0, 1, m, c]);
}
