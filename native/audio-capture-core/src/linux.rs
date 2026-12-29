//! PipeWire backend: per-app / system audio capture for screenshare.
//!
//! Capture topology (venmic-style):
//!   [app playback nodes] --links--> [our null sink] --monitor--> [capture stream] --> JS
//!
//! A `support.null-audio-sink` node is created for the share, selected app
//! playback streams (`Stream/Output/Audio` nodes) are linked into it by port,
//! and a capture stream records the sink's monitor. PipeWire mixes multiple
//! links on a port natively, and the stream's adapter resamples to the wire
//! format (48kHz f32 interleaved stereo). Plain 'system' mode skips all of
//! that and captures the default sink's monitor directly.
//!
//! App targeting is by PID: every playback node whose application.process.id
//! matches a target is linked, including nodes that appear mid-share (apps
//! that open a second stream, restart playback, etc). 'system-exclude-self'
//! links every playback node whose PID is NOT in the excluded process tree.
//!
//! Each buffer is handed on as it comes, stamped with the graph's time less
//! the delay from the device.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use pipewire as pw;
use pw::{properties::properties, spa};
use spa::pod::Pod;

use crate::{
  stream_capture_time, AudioApp, Capabilities, CaptureMode, CapturedPcm, StreamTime, Waker, CHANNELS, SAMPLE_RATE,
};

const MEDIA_CLASS_PLAYBACK: &str = "Stream/Output/Audio";

/// The capture stream's quantum: 10ms, rather than the graph's default
/// 1024 samples (21.3ms) or more.
const NODE_LATENCY: &str = "480/48000";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mode {
  /// Capture only playback nodes owned by these PIDs.
  Include(HashSet<u32>),
  /// Capture every playback node except those of the process tree rooted at
  /// this PID, as the tree is when the node's PID becomes known, so processes
  /// the app starts mid-share stay out. Without a root this is whole-system
  /// capture - done by linking app nodes rather than tapping a device sink's
  /// monitor, because hardware monitors aren't reliable everywhere (e.g.
  /// S/PDIF sinks).
  Exclude(Option<u32>),
}

impl Mode {
  pub fn resolve(mode: &CaptureMode) -> Result<Mode, String> {
    match mode {
      CaptureMode::App(targets) => {
        let pids: HashSet<u32> = targets.iter().filter_map(|t| t.parse().ok()).collect();
        if pids.is_empty() {
          return Err("per-app capture needs at least one target pid".into());
        }
        Ok(Mode::Include(pids))
      }
      CaptureMode::ExcludeTree(Some(root)) => Ok(Mode::Exclude(Some(*root))),
      CaptureMode::ExcludeTree(None) => Ok(Mode::Exclude(Some(our_root()))),
      CaptureMode::System => Ok(Mode::Exclude(None)),
      CaptureMode::Stub => Err("the stub is not a PipeWire capture".into()),
    }
  }
}

// ─── Process tree ────────────────────────────────────────────────

fn ppid_of(pid: u32) -> Option<u32> {
  let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
  // Field 4 (ppid) sits after the parenthesized comm, which may itself
  // contain spaces/parens - split after the LAST ')'.
  let rest = &stat[stat.rfind(')')? + 1..];
  rest.split_whitespace().nth(1)?.parse().ok()
}

/// The root of the whole app's process tree: the Electron main process (our
/// parent - this code runs in a utilityProcess forked from main).
fn our_root() -> u32 {
  let self_pid = std::process::id();
  ppid_of(self_pid).unwrap_or(self_pid)
}

/// PIDs of the whole app: the Electron main process and all its descendants,
/// including renderers and Chromium's audio service.
pub fn our_process_tree() -> HashSet<u32> {
  process_tree(our_root())
}

/// The most parents walked up from a process looking for a tree's root.
const MAX_ANCESTRY: usize = 64;

/// Whether `pid` is `root` or descends from it, walking up through
/// `parent_of` at most `MAX_ANCESTRY` parents. A process whose parent cannot
/// be read (it has gone) is not in the tree.
fn in_tree(pid: u32, root: u32, parent_of: impl Fn(u32) -> Option<u32>) -> bool {
  let mut at = pid;
  for _ in 0..=MAX_ANCESTRY {
    if at == root {
      return true;
    }
    match parent_of(at) {
      Some(parent) if parent != 0 && parent != at => at = parent,
      _ => return false,
    }
  }
  false
}

/// `root` and all its descendants, as /proc has them now.
fn process_tree(root: u32) -> HashSet<u32> {
  let mut parents = Vec::new();
  if let Ok(entries) = std::fs::read_dir("/proc") {
    for entry in entries.flatten() {
      if let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) {
        if let Some(ppid) = ppid_of(pid) {
          parents.push((pid, ppid));
        }
      }
    }
  }
  descendants(root, parents)
}

/// `root` and all its descendants among `(pid, ppid)` pairs.
fn descendants(root: u32, parents: impl IntoIterator<Item = (u32, u32)>) -> HashSet<u32> {
  let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
  for (pid, ppid) in parents {
    children.entry(ppid).or_default().push(pid);
  }

  let mut tree = HashSet::from([root]);
  let mut queue = vec![root];
  while let Some(pid) = queue.pop() {
    for &child in children.get(&pid).into_iter().flatten() {
      if tree.insert(child) {
        queue.push(child);
      }
    }
  }
  tree
}

// ─── Capabilities / app enumeration ──────────────────────────────

pub(crate) fn connect() -> Result<
  (
    pw::main_loop::MainLoopRc,
    pw::context::ContextRc,
    pw::core::CoreRc,
  ),
  pw::Error,
> {
  pw::init();
  let mainloop = pw::main_loop::MainLoopRc::new(None)?;
  let context = pw::context::ContextRc::new(&mainloop, None)?;
  let core = context.connect_rc(None)?;
  Ok((mainloop, context, core))
}

/// Process pending server events until the sync round-trip completes.
pub(crate) fn roundtrip(mainloop: &pw::main_loop::MainLoopRc, core: &pw::core::CoreRc) {
  let done = Rc::new(std::cell::Cell::new(false));
  let done_clone = done.clone();
  let loop_clone = mainloop.clone();
  let pending = match core.sync(0) {
    Ok(p) => p,
    Err(_) => return,
  };
  let _listener = core
    .add_listener_local()
    .done(move |id, seq| {
      if id == pw::core::PW_ID_CORE && seq == pending {
        done_clone.set(true);
        loop_clone.quit();
      }
    })
    .register();
  while !done.get() {
    mainloop.run();
  }
}

pub fn capabilities() -> Capabilities {
  let reason = connect().err().map(|e| format!("PipeWire connect failed: {e}"));
  let available = reason.is_none();
  Capabilities {
    backend: if available { "pipewire".into() } else { "none".into() },
    per_app: available,
    exclude_self: available,
    system: available,
    reason,
  }
}

/// Registry *global* props are a subset of full object props. In particular,
/// playback nodes created through pipewire-pulse only expose their real
/// application PID after the Node is bound and emits its info event. Falling
/// back to the owning Client's secure PID is useful for native PipeWire nodes,
/// but is not sufficient on its own: every PulseAudio-compatible app would be
/// attributed to the shared pipewire-pulse daemon.
fn client_pid(props: &spa::utils::dict::DictRef) -> Option<u32> {
  props.get("pipewire.sec.pid").and_then(|p| p.parse().ok())
}

fn explicit_application_pid(props: &spa::utils::dict::DictRef) -> Option<u32> {
  props.get("application.process.id").and_then(|p| p.parse().ok())
}

fn node_application_pid(
  props: &spa::utils::dict::DictRef,
  fallback_client_id: Option<u32>,
  client_pids: &HashMap<u32, u32>,
) -> Option<u32> {
  explicit_application_pid(props).or_else(|| {
      props
        .get("client.id")
        .and_then(|c| c.parse::<u32>().ok())
        .or(fallback_client_id)
        .and_then(|client_id| client_pids.get(&client_id).copied())
    })
}

struct BoundNode {
  _proxy: pw::node::Node,
  _listener: pw::node::NodeListener,
}

pub fn list_apps() -> Result<Vec<AudioApp>, String> {
  let (mainloop, _context, core) = connect().map_err(|e| e.to_string())?;
  let registry = core.get_registry_rc().map_err(|e| e.to_string())?;

  struct Scan {
    clients: HashMap<u32, u32>,       // client global id -> secure pid fallback
    nodes: HashMap<u32, AudioApp>,    // playback node global id -> real app
  }
  let scan = Rc::new(RefCell::new(Scan {
    clients: HashMap::new(),
    nodes: HashMap::new(),
  }));
  let bound_nodes: Rc<RefCell<HashMap<u32, BoundNode>>> =
    Rc::new(RefCell::new(HashMap::new()));
  let registry_weak = registry.downgrade();
  let scan_add = scan.clone();
  let scan_remove = scan.clone();
  let bindings_add = bound_nodes.clone();
  let bindings_remove = bound_nodes.clone();
  let _listener = registry
    .add_listener_local()
    .global(move |global| {
      let Some(props) = global.props else { return };
      match global.type_ {
        pw::types::ObjectType::Client => {
          if let Some(pid) = client_pid(props) {
            scan_add.borrow_mut().clients.insert(global.id, pid);
          }
        }
        pw::types::ObjectType::Node => {
          if props.get("media.class") != Some(MEDIA_CLASS_PLAYBACK) {
            return;
          }
          let fallback_client_id = props.get("client.id").and_then(|c| c.parse().ok());
          let Some(registry) = registry_weak.upgrade() else { return };
          let node = match registry.bind::<pw::node::Node, _>(global) {
            Ok(node) => node,
            Err(err) => {
              eprintln!("[audio-capture] bind playback node {} failed: {err}", global.id);
              return;
            }
          };
          let node_id = global.id;
          let scan_info = scan_add.clone();
          let node_listener = node
            .add_listener_local()
            .info(move |info| {
              let Some(props) = info.props() else { return };
              let mut scan = scan_info.borrow_mut();
              // Node info change events can contain only the registry-level
              // property subset. Never replace a real app PID/name learned
              // from a full info event with the pipewire-pulse fallback.
              if explicit_application_pid(props).is_none() && scan.nodes.contains_key(&node_id) {
                return;
              }
              let Some(pid) = node_application_pid(props, fallback_client_id, &scan.clients)
              else {
                return;
              };
              let name = props
                .get("application.name")
                .or_else(|| props.get("node.name"))
                .unwrap_or("Unknown app")
                .to_string();
              let binary = props.get("application.process.binary").map(str::to_string);
              scan.nodes.insert(
                node_id,
                AudioApp {
                  id: pid.to_string(),
                  name,
                  pid: Some(pid),
                  binary,
                },
              );
            })
            .register();
          bindings_add.borrow_mut().insert(
            node_id,
            BoundNode {
              _proxy: node,
              _listener: node_listener,
            },
          );
        }
        _ => {}
      }
    })
    .global_remove(move |id| {
      bindings_remove.borrow_mut().remove(&id);
      let mut scan = scan_remove.borrow_mut();
      scan.clients.remove(&id);
      scan.nodes.remove(&id);
    })
    .register();

  // The first trip discovers globals and binds playback nodes; the second
  // waits for the bound nodes' full info events.
  roundtrip(&mainloop, &core);
  roundtrip(&mainloop, &core);

  let ours = our_process_tree();
  let scan = scan.borrow();
  // pid -> app, aggregating multi-stream apps into one row
  let mut apps: HashMap<u32, AudioApp> = HashMap::new();
  for app in scan.nodes.values() {
    let Some(pid) = app.pid else { continue };
    if ours.contains(&pid) {
      continue;
    }
    apps.entry(pid).or_insert_with(|| app.clone());
  }
  let mut result: Vec<AudioApp> = apps.into_values().collect();
  result.sort_by_key(|app| app.name.to_lowercase());
  Ok(result)
}

// ─── Capture session ─────────────────────────────────────────────

struct PortInfo {
  global_id: u32,
  channel: String,
}

#[derive(Default)]
struct LinkState {
  /// Client global id -> server-verified pid, used only when a bound node does
  /// not publish application.process.id itself.
  client_pids: HashMap<u32, u32>,
  /// Our null sink's node global id (identified by node.name).
  sink_node: Option<u32>,
  /// Our sink's input ports: channel name -> port global id.
  sink_ports: HashMap<String, u32>,
  /// All playback node globals, including nodes whose bound info has not
  /// arrived yet. Their port globals can precede the full node info event.
  playback_nodes: HashSet<u32>,
  /// Last known identity for every playback node. PipeWire may later emit a
  /// partial info event without application.process.id; retain the real PID
  /// instead of downgrading it to the shared pipewire-pulse daemon PID.
  node_pids: HashMap<u32, u32>,
  /// Selected app playback nodes: node global id -> real application pid.
  app_nodes: HashMap<u32, u32>,
  /// Playback nodes judged not to be captured: node global id -> the pid they
  /// were judged by. Judged again only when the pid changes.
  passed_over: HashMap<u32, u32>,
  /// Output ports of candidate nodes: node global id -> ports.
  app_ports: HashMap<u32, Vec<PortInfo>>,
  /// Live link proxies keyed by (output port, input port). Dropping a proxy
  /// releases our ref; the server prunes links itself when a port dies, and
  /// everything else dies with our connection at session end.
  links: HashMap<(u32, u32), pw::link::Link>,
}

fn wants_node(mode: &Mode, pid: u32) -> bool {
  match mode {
    Mode::Include(pids) => pids.contains(&pid),
    Mode::Exclude(None) => true,
    Mode::Exclude(Some(root)) => !in_tree(pid, *root, ppid_of),
  }
}

/// Map an app output port to our sink's input port(s). Stereo channels map
/// 1:1, mono feeds both sides, anything else falls back to FL/FR by AUX index.
fn matching_sink_channels(channel: &str) -> &'static [&'static str] {
  match channel {
    "FL" | "AUX0" => &["FL"],
    "FR" | "AUX1" => &["FR"],
    "MONO" => &["FL", "FR"],
    _ => &[],
  }
}

fn link_ports(core: &pw::core::CoreRc, state: &mut LinkState, node_id: u32) {
  let Some(&sink_node) = state.sink_node.as_ref() else { return };
  if state.sink_ports.is_empty() {
    return;
  }
  let Some(ports) = state.app_ports.get(&node_id) else { return };

  let mut new_links = Vec::new();
  for port in ports {
    for channel in matching_sink_channels(&port.channel) {
      let Some(&sink_port) = state.sink_ports.get(*channel) else { continue };
      let key = (port.global_id, sink_port);
      if state.links.contains_key(&key) {
        continue;
      }
      let link = core.create_object::<pw::link::Link>(
        "link-factory",
        &properties! {
          "link.output.node" => node_id.to_string(),
          "link.output.port" => port.global_id.to_string(),
          "link.input.node" => sink_node.to_string(),
          "link.input.port" => sink_port.to_string(),
        },
      );
      match link {
        Ok(link) => {
          new_links.push((key, link));
        }
        Err(err) => eprintln!("[audio-capture] link {key:?} failed: {err}"),
      }
    }
  }
  for (key, link) in new_links {
    state.links.insert(key, link);
  }
}

fn relink_all(core: &pw::core::CoreRc, state: &mut LinkState) {
  let nodes: Vec<u32> = state.app_nodes.keys().copied().collect();
  for node_id in nodes {
    link_ports(core, state, node_id);
  }
}

fn unlink_node(state: &mut LinkState, node_id: u32) {
  state.app_nodes.remove(&node_id);
  let output_ports: HashSet<u32> = state
    .app_ports
    .get(&node_id)
    .into_iter()
    .flatten()
    .map(|port| port.global_id)
    .collect();
  state
    .links
    .retain(|&(output_port, _), _| !output_ports.contains(&output_port));
}

fn update_node_target(
  core: &pw::core::CoreRc,
  state: &mut LinkState,
  mode: &Mode,
  node_id: u32,
  pid: u32,
) {
  if state.app_nodes.get(&node_id) == Some(&pid) || state.passed_over.get(&node_id) == Some(&pid) {
    return;
  }
  unlink_node(state, node_id);
  state.passed_over.remove(&node_id);
  if wants_node(mode, pid) {
    state.app_nodes.insert(node_id, pid);
    link_ports(core, state, node_id);
  } else {
    state.passed_over.insert(node_id, pid);
  }
}

pub fn spawn(
  mode: Mode,
  stop_flag: Arc<AtomicBool>,
  waker: Waker,
  emit: impl FnMut(CapturedPcm) + Send + 'static,
  emit_error: impl Fn(String) + Send + 'static,
) -> thread::JoinHandle<()> {
  thread::spawn(move || {
    let result = run_capture(mode, &stop_flag, &waker, emit, &emit_error);
    // The loop is gone: nothing is left to wake.
    waker.clear();
    if let Err(err) = result {
      emit_error(err);
    }
  })
}

/// Whether an error the core reports is the connection to the daemon gone, as libpipewire says
/// it (on the core itself, `EPIPE`; pw_stream takes the same to mean unconnected). Errors on other
/// objects, a link that could not be made for one, leave the capture running.
fn connection_lost(id: u32, res: i32) -> bool {
  id == pw::core::PW_ID_CORE && res == -libc::EPIPE
}

/// CLOCK_MONOTONIC now, in ns: the clock of the stream's time reports (what
/// `pw_stream_get_nsec` reads, which needs PipeWire 1.1).
pub(crate) fn monotonic_ns() -> i64 {
  let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
  // SAFETY: writes the timespec given.
  unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
  i64::from(ts.tv_sec) * 1_000_000_000 + i64::from(ts.tv_nsec)
}

/// The capture time of the buffer `stream` just handed over at `arrived`, `arrived` itself
/// when the stream reports no usable time.
fn buffer_capture_time(stream: &pw::stream::Stream, arrived: Instant) -> Instant {
  // SAFETY: a zeroed pw_time of the binding's full size for the stream to fill. The
  // deprecated call (PipeWire 0.3.0 on) fills only the fields of 0.3.44 and older, which is
  // all that is read; it is RT safe.
  let time = unsafe {
    let mut time: pw::sys::pw_time = std::mem::zeroed();
    (pw::sys::pw_stream_get_time(stream.as_raw_ptr(), &mut time) == 0).then_some(time)
  };
  let Some(time) = time else { return arrived };
  let report = StreamTime {
    now: time.now,
    delay: time.delay,
    rate_num: time.rate.num,
    rate_denom: time.rate.denom,
  };
  stream_capture_time(arrived, monotonic_ns(), report).unwrap_or(arrived)
}

/// The capture time of a buffer taken in the same cycle as a newer one captured at `newest`,
/// with `after` samples per channel in the buffers that follow it: that much earlier.
fn back_dated(newest: Instant, after: usize) -> Instant {
  let back = Duration::from_nanos(after as u64 * 1_000_000_000 / u64::from(SAMPLE_RATE));
  newest.checked_sub(back).unwrap_or(newest)
}

fn run_capture(
  mode: Mode,
  stop_flag: &AtomicBool,
  waker: &Waker,
  mut emit: impl FnMut(CapturedPcm) + Send + 'static,
  emit_error: &(impl Fn(String) + Send + 'static),
) -> Result<(), String> {
  let (mainloop, _context, core) = connect().map_err(|e| format!("pipewire connect: {e}"))?;

  let sink_name = format!("voip-screenshare-{}", std::process::id());

  // 1. Virtual sink for the share. Apps get linked into it, the capture
  //    stream records its monitor.
  let _sink_proxy = core
    .create_object::<pw::node::Node>(
      "adapter",
      &properties! {
        "factory.name" => "support.null-audio-sink",
        "node.name" => sink_name.as_str(),
        "node.description" => "Screenshare audio (do not select)",
        "media.class" => "Audio/Sink",
        "node.virtual" => "true",
        "audio.position" => "[ FL FR ]",
        "monitor.channel-volumes" => "true",
        // The sink's name carries the process id, so to WirePlumber every share is a device
        // it has never seen: it would save a volume and a mute for each one, for good, and
        // restore them to a later share that got the same process id.
        "state.restore-props" => "false",
        "state.restore-target" => "false"
      },
    )
    .map_err(|e| format!("null sink create: {e}"))?;

  // 2. Registry listener maintaining app-node -> sink links.
  let state = Rc::new(RefCell::new(LinkState::default()));
  let registry = core.get_registry_rc().map_err(|e| e.to_string())?;
  let registry_weak = registry.downgrade();
  let bound_nodes: Rc<RefCell<HashMap<u32, BoundNode>>> =
    Rc::new(RefCell::new(HashMap::new()));
  let _registry_listener = {
    let state_add = state.clone();
    let state_rm = state.clone();
    let core_add = core.clone();
    let mode_add = mode.clone();
    let sink_name_add = sink_name.clone();
    let bindings_add = bound_nodes.clone();
    let bindings_remove = bound_nodes.clone();
    registry
      .add_listener_local()
        .global(move |global| {
          let Some(props) = global.props else { return };
          let mut st = state_add.borrow_mut();
          match global.type_ {
            pw::types::ObjectType::Client => {
              if let Some(pid) = client_pid(props) {
                st.client_pids.insert(global.id, pid);
              }
            }
            pw::types::ObjectType::Node => {
              if props.get("node.name") == Some(sink_name_add.as_str()) {
                st.sink_node = Some(global.id);
              } else if props.get("media.class") == Some(MEDIA_CLASS_PLAYBACK) {
                let node_id = global.id;
                let fallback_client_id = props.get("client.id").and_then(|c| c.parse().ok());
                st.playback_nodes.insert(node_id);
                drop(st);

                let Some(registry) = registry_weak.upgrade() else { return };
                let node = match registry.bind::<pw::node::Node, _>(global) {
                  Ok(node) => node,
                  Err(err) => {
                    eprintln!("[audio-capture] bind playback node {node_id} failed: {err}");
                    return;
                  }
                };
                let state_info = state_add.clone();
                let core_info = core_add.clone();
                let mode_info = mode_add.clone();
                let node_listener = node
                  .add_listener_local()
                  .info(move |info| {
                    let Some(props) = info.props() else { return };
                    let mut st = state_info.borrow_mut();
                    let explicit_pid = explicit_application_pid(props);
                    let Some(pid) = explicit_pid
                      .or_else(|| st.node_pids.get(&node_id).copied())
                      .or_else(|| {
                        node_application_pid(props, fallback_client_id, &st.client_pids)
                      })
                    else {
                      return;
                    };
                    if explicit_pid.is_some() || !st.node_pids.contains_key(&node_id) {
                      st.node_pids.insert(node_id, pid);
                    }
                    update_node_target(&core_info, &mut st, &mode_info, node_id, pid);
                  })
                  .register();
                bindings_add.borrow_mut().insert(
                  node_id,
                  BoundNode {
                    _proxy: node,
                    _listener: node_listener,
                  },
                );
              }
            }
            pw::types::ObjectType::Port => {
              let Some(node_id) = props.get("node.id").and_then(|n| n.parse::<u32>().ok())
              else {
                return;
              };
              let direction = props.get("port.direction").unwrap_or("");
              let channel = props.get("audio.channel").unwrap_or("UNK").to_string();
              if Some(node_id) == st.sink_node && direction == "in" {
                st.sink_ports.insert(channel, global.id);
                relink_all(&core_add, &mut st);
              } else if st.playback_nodes.contains(&node_id) && direction == "out" {
                st.app_ports
                  .entry(node_id)
                  .or_default()
                  .push(PortInfo { global_id: global.id, channel });
                if st.app_nodes.contains_key(&node_id) {
                  link_ports(&core_add, &mut st, node_id);
                }
              }
            }
            _ => {}
          }
        })
        .global_remove(move |id| {
          bindings_remove.borrow_mut().remove(&id);
          let mut st = state_rm.borrow_mut();
          // The server already removed any links touching a dead port/node;
          // just drop our bookkeeping (and proxies) for them.
          if st.playback_nodes.remove(&id) {
            st.app_nodes.remove(&id);
            st.passed_over.remove(&id);
            st.node_pids.remove(&id);
            if let Some(ports) = st.app_ports.remove(&id) {
              for port in ports {
                st.links.retain(|&(out_port, _), _| out_port != port.global_id);
              }
            }
          } else {
            st.client_pids.remove(&id);
            st.links.retain(|&(out_port, in_port), _| out_port != id && in_port != id);
            st.sink_ports.retain(|_, &mut port_id| port_id != id);
          }
        })
        .register()
  };

  // 3. Capture stream on our virtual sink's monitor.
  let stream_props = properties! {
    *pw::keys::MEDIA_TYPE => "Audio",
    *pw::keys::MEDIA_CATEGORY => "Capture",
    *pw::keys::MEDIA_ROLE => "Screen",
    *pw::keys::STREAM_CAPTURE_SINK => "true",
    *pw::keys::NODE_NAME => "voip-screenshare-capture",
    *pw::keys::NODE_LATENCY => NODE_LATENCY,
    *pw::keys::TARGET_OBJECT => sink_name.as_str(),
    // Nothing saved or restored for the capture either: a restored volume or mute would
    // change the share's sound, and a restored target would point it away from our sink.
    "state.restore-props" => "false",
    "state.restore-target" => "false"
  };

  let stream = pw::stream::StreamBox::new(&core, "screenshare-audio", stream_props)
    .map_err(|e| format!("stream create: {e}"))?;

  // The first failure ends the loop; it is reported once the loop has ended.
  let failure: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
  let fail: Rc<dyn Fn(String)> = {
    let mainloop = mainloop.clone();
    let failure = failure.clone();
    Rc::new(move |m: String| {
      failure.borrow_mut().get_or_insert(m);
      mainloop.quit();
    })
  };

  // The daemon gone (stopped, crashed, restarted) is an error on the core: the stream only
  // falls back to unconnected and would otherwise stay silent for the rest of the share.
  let _core_listener = {
    let fail = fail.clone();
    core
      .add_listener_local()
      .error(move |id, _seq, res, message| {
        if connection_lost(id, res) {
          fail(format!("pipewire connection lost: {message}"));
        } else {
          eprintln!("[audio-capture] pipewire error on object {id}: {message} ({res})");
        }
      })
      .register()
  };

  let set_stream_error = fail.clone();
  // The buffers of one cycle, kept between cycles for their room.
  let mut taken: Vec<Vec<f32>> = Vec::new();
  let _stream_listener = stream
    .add_local_listener_with_user_data(())
    .state_changed(move |_stream, _data, _old, new| {
      if let pw::stream::StreamState::Error(e) = new {
        set_stream_error(format!("stream error: {e}"));
      }
    })
    .process(move |stream, _data| {
      let arrived = Instant::now();
      // Every buffer queued since the last cycle: more than one when the loop was held up.
      while let Some(mut buffer) = stream.dequeue_buffer() {
        let datas = buffer.datas_mut();
        let Some(d) = datas.first_mut() else { continue };
        let offset = d.chunk().offset() as usize;
        let size = d.chunk().size() as usize;
        let Some(bytes) = d.data() else { continue };
        let end = (offset + size).min(bytes.len());
        let valid = &bytes[offset.min(end)..end];

        // Interleaved f32le (negotiated below), handed on as the graph delivered it
        let samples: Vec<f32> = valid.as_chunks::<4>().0.iter().map(|s| f32::from_le_bytes(*s)).collect();
        if !samples.is_empty() {
          taken.push(samples);
        }
      }
      if taken.is_empty() {
        return;
      }
      // The newest was captured in this cycle; those before it, earlier by what followed them.
      let newest = buffer_capture_time(stream, arrived);
      let mut after: usize = taken.iter().map(|samples| samples.len() / CHANNELS).sum();
      for samples in taken.drain(..) {
        after -= samples.len() / CHANNELS;
        let capture_time = back_dated(newest, after);
        emit(CapturedPcm { samples, capture_time });
      }
    })
    .register()
    .map_err(|e| format!("stream listener: {e}"))?;

  // Fixed wire format: the stream's adapter resamples/remixes the graph to it
  let mut audio_info = spa::param::audio::AudioInfoRaw::new();
  audio_info.set_format(spa::param::audio::AudioFormat::F32LE);
  audio_info.set_rate(SAMPLE_RATE);
  audio_info.set_channels(CHANNELS as u32);
  let mut position = [0; spa::param::audio::MAX_CHANNELS];
  position[0] = libspa_sys::SPA_AUDIO_CHANNEL_FL;
  position[1] = libspa_sys::SPA_AUDIO_CHANNEL_FR;
  audio_info.set_position(position);
  let values: Vec<u8> = pw::spa::pod::serialize::PodSerializer::serialize(
    std::io::Cursor::new(Vec::new()),
    &pw::spa::pod::Value::Object(pw::spa::pod::Object {
      type_: pw::spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
      id: pw::spa::param::ParamType::EnumFormat.as_raw(),
      properties: audio_info.into(),
    }),
  )
  .map_err(|e| format!("format pod: {e:?}"))?
  .0
  .into_inner();
  let mut params = [Pod::from_bytes(&values).ok_or("format pod parse")?];

  stream
    .connect(
      spa::utils::Direction::Input,
      None,
      pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
      &mut params,
    )
    .map_err(|e| format!("stream connect: {e}"))?;

  // 4. A stop wakes the loop at once and quits it.
  let (to_loop, from_others) = pw::channel::channel::<()>();
  let _receiver = {
    let quit = mainloop.clone();
    from_others.attach(mainloop.loop_(), move |()| quit.quit())
  };
  waker.set(move || {
    let _ = to_loop.send(());
  });
  // A stop that came before the wake-up was set finds the flag set.
  if !stop_flag.load(Ordering::SeqCst) {
    mainloop.run();
  }
  waker.clear();

  // Surface an in-loop failure (if that's why we quit).
  if let Some(err) = failure.borrow_mut().take() {
    if !stop_flag.load(Ordering::SeqCst) {
      emit_error(err);
    }
  }

  let _ = stream.disconnect();
  state.borrow_mut().links.clear();
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;

  fn app(targets: &[&str]) -> CaptureMode {
    CaptureMode::App(targets.iter().map(|t| t.to_string()).collect())
  }

  #[test]
  fn per_app_takes_every_pid_given() {
    assert_eq!(Mode::resolve(&app(&["12", "x", "34", "12"])), Ok(Mode::Include(HashSet::from([12, 34]))));
    let none = Err("per-app capture needs at least one target pid".to_string());
    assert_eq!(Mode::resolve(&app(&[])), none);
    assert_eq!(Mode::resolve(&app(&["window:1:0"])), none);
    assert_eq!(Mode::resolve(&CaptureMode::System), Ok(Mode::Exclude(None)));
    assert!(Mode::resolve(&CaptureMode::Stub).is_err());
  }

  #[test]
  fn only_the_lost_connection_on_the_core_ends_the_capture() {
    assert!(connection_lost(pw::core::PW_ID_CORE, -libc::EPIPE));
    // A link or a node that could not be made, or another error on the core, is logged.
    assert!(!connection_lost(57, -libc::EPIPE));
    assert!(!connection_lost(57, -libc::ENOENT));
    assert!(!connection_lost(pw::core::PW_ID_CORE, -libc::ENOENT));
  }

  #[test]
  fn a_tree_is_its_root_and_every_descendant_and_nothing_else() {
    // 1 ─ 10 ─ 100 ─ 1000, 10 ─ 101; 2 ─ 20 is another tree; 50's parent is gone.
    let parents = [(10, 1), (100, 10), (1000, 100), (101, 10), (20, 2), (50, 999)];
    assert_eq!(descendants(10, parents), HashSet::from([10, 100, 1000, 101]));
    assert_eq!(descendants(1, parents), HashSet::from([1, 10, 100, 1000, 101]));
    assert_eq!(descendants(1000, parents), HashSet::from([1000]));
    // A root /proc does not list is still excluded.
    assert_eq!(descendants(7, parents), HashSet::from([7]));
  }

  #[test]
  fn a_process_is_in_the_tree_when_its_ancestry_reaches_the_root() {
    // 1 ─ 10 ─ 100 ─ 1000, 10 ─ 101; 2 ─ 20 is another tree; 50's parent is gone.
    let parents = HashMap::from([(10, 1), (100, 10), (1000, 100), (101, 10), (20, 2), (50, 999), (1, 0), (2, 0)]);
    let parent_of = |pid: u32| parents.get(&pid).copied();
    for pid in [10, 100, 1000, 101] {
      assert!(in_tree(pid, 10, parent_of), "{pid}");
    }
    assert!(in_tree(1000, 1, parent_of));
    for pid in [1, 2, 20, 50, 999, 7] {
      assert!(!in_tree(pid, 10, parent_of), "{pid}");
    }
    // The root itself, even one with no parent to read.
    assert!(in_tree(7, 7, parent_of));
    // A process that has gone (no parent to read) is not in the tree.
    assert!(!in_tree(4242, 10, parent_of));

    // A chain of 64 parents above the process reaches the root, one of 65 does not.
    let chain = |pid: u32| (pid > 1).then(|| pid - 1);
    assert!(in_tree(65, 1, chain));
    assert!(!in_tree(66, 1, chain));
    // A parent loop ends the walk.
    assert!(!in_tree(3, 1, |pid| Some(if pid == 3 { 4 } else { 3 })));
  }

  #[test]
  fn exclude_self_judges_a_process_started_after_the_capture_by_its_ancestry_then() {
    let me = std::process::id();
    let mode = Mode::resolve(&CaptureMode::ExcludeTree(Some(me))).unwrap();
    assert_eq!(mode, Mode::Exclude(Some(me)));
    // Started after the mode was resolved: still left out.
    let mut child = std::process::Command::new("sleep").arg("5").spawn().expect("sleep runs");
    let child_pid = child.id();
    assert!(!wants_node(&mode, me));
    assert!(!wants_node(&mode, child_pid));
    let parent = ppid_of(me).expect("the test runner has a parent");
    assert!(wants_node(&mode, parent));
    let _ = child.kill();
    let _ = child.wait();
    // Gone: no longer anyone's.
    assert!(wants_node(&mode, child_pid));

    // Without a root, the parent's tree, which holds this process too.
    assert_eq!(Mode::resolve(&CaptureMode::ExcludeTree(None)), Ok(Mode::Exclude(Some(parent))));
    // The whole system: every node.
    assert!(wants_node(&Mode::Exclude(None), me));
  }

  #[test]
  fn buffers_taken_in_one_cycle_are_back_dated_by_those_after_them() {
    let newest = Instant::now() + Duration::from_secs(10);
    // 256, 256 and 512 samples taken at once: the last at the cycle's time, the one before it
    // 512 samples (10.667 ms) earlier, the first 768 (16 ms) earlier.
    let after = [768usize, 512, 0];
    let times: Vec<Duration> = after.iter().map(|&a| newest - back_dated(newest, a)).collect();
    assert_eq!(times, vec![Duration::from_millis(16), Duration::from_nanos(10_666_666), Duration::ZERO]);
    // One buffer alone is the cycle's.
    assert_eq!(back_dated(newest, 0), newest);
  }
}
