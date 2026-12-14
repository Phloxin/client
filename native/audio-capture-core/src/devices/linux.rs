//! PipeWire's audio devices: the sink and source nodes in the registry, bound for their full
//! properties, and the session manager's "default" metadata for which of them is the default.
//! A node's name is its id: it is what `target.object` takes and it survives a restart.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use pipewire as pw;

use super::{metadata_name, DeviceInfo, DeviceList, Direction};
use crate::linux::connect;
use crate::Waker;

const DEFAULT_SINK_KEY: &str = "default.audio.sink";
const DEFAULT_SOURCE_KEY: &str = "default.audio.source";

/// How long a device list waits for PipeWire.
const LIST_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a watch's setup waits for PipeWire: within `watch_devices`' 5 s, so its caller gets
/// this error rather than its own timeout.
const WATCH_SETUP_TIMEOUT: Duration = Duration::from_secs(4);
/// The longest the loop runs between looks at the stop flag and the clock during setup.
const SETUP_SLICE: Duration = Duration::from_millis(50);

/// Runs the loop until the server has answered a round trip on `core`, by `deadline` and only
/// while `stop` is not set. A daemon that has stopped answering (hung, or stopped by a signal)
/// would hold a plain round trip for good; this one gives up, and so does a stop. The loop runs
/// in slices of at most `SETUP_SLICE`, so neither waits for a wake-up that may not come.
pub(crate) fn sync_by(mainloop: &pw::main_loop::MainLoopRc, core: &pw::core::CoreRc, deadline: Instant, stop: &AtomicBool) -> Result<(), String> {
  let done = Rc::new(Cell::new(false));
  let pending = core.sync(0).map_err(|e| format!("pipewire sync: {e}"))?;
  let _listener = {
    let done = done.clone();
    core
      .add_listener_local()
      .done(move |id, seq| {
        if id == pw::core::PW_ID_CORE && seq == pending {
          done.set(true);
        }
      })
      .register()
  };
  loop {
    if done.get() {
      return Ok(());
    }
    if stop.load(Ordering::SeqCst) {
      return Err("stopped while waiting for PipeWire".into());
    }
    let now = Instant::now();
    if now >= deadline {
      return Err("PipeWire did not answer in time".into());
    }
    mainloop.loop_().iterate(pw::loop_::Timeout::Finite((deadline - now).min(SETUP_SLICE)));
  }
}

/// What a device node does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Class {
  Sink,
  Source,
  /// One node both ways (a pro-audio profile).
  Duplex,
}

impl Class {
  fn of(media_class: &str) -> Option<Class> {
    match media_class {
      "Audio/Sink" => Some(Class::Sink),
      "Audio/Source" | "Audio/Source/Virtual" => Some(Class::Source),
      "Audio/Duplex" => Some(Class::Duplex),
      _ => None,
    }
  }

  pub(crate) fn plays(self) -> bool {
    matches!(self, Class::Sink | Class::Duplex)
  }

  pub(crate) fn records(self) -> bool {
    matches!(self, Class::Source | Class::Duplex)
  }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Node {
  pub name: String,
  pub description: String,
  pub class: Class,
  pub channels: Option<u16>,
  pub rate: Option<u32>,
}

impl Node {
  fn from_props(props: &pw::spa::utils::dict::DictRef) -> Option<Node> {
    let class = Class::of(props.get("media.class")?)?;
    let name = props.get("node.name")?.to_string();
    let description = props.get("node.description").or_else(|| props.get("node.nick")).unwrap_or(&name).to_string();
    Some(Node {
      description,
      class,
      channels: props.get("audio.channels").and_then(|c| c.parse().ok()).filter(|c| *c > 0),
      rate: props.get("audio.rate").and_then(|r| r.parse().ok()).filter(|r| *r > 0),
      name,
    })
  }
}

/// The device nodes and defaults as the registry has them now.
#[derive(Default)]
pub(crate) struct Graph {
  pub nodes: HashMap<u32, Node>,
  pub default_sink: Option<String>,
  pub default_source: Option<String>,
}

impl Graph {
  pub(crate) fn by_name(&self, name: &str) -> Option<(u32, &Node)> {
    self.nodes.iter().find(|(_, node)| node.name == name).map(|(id, node)| (*id, node))
  }

  pub(crate) fn list(&self) -> DeviceList {
    let mut list = DeviceList::default();
    for node in self.nodes.values() {
      let mut push = |direction: Direction, default: &Option<String>| {
        let is_default = default.as_deref() == Some(node.name.as_str());
        let info = DeviceInfo {
          id: node.name.clone(),
          name: node.description.clone(),
          direction,
          is_default,
          is_default_communications: is_default,
          sample_rate: node.rate,
          channels: node.channels,
          engine_periods: None,
        };
        match direction {
          Direction::Input => list.inputs.push(info),
          Direction::Output => list.outputs.push(info),
        }
      };
      if node.class.records() {
        push(Direction::Input, &self.default_source);
      }
      if node.class.plays() {
        push(Direction::Output, &self.default_sink);
      }
    }
    list.sorted()
  }
}

/// Told of each change in the graph, with the graph as it is after it.
pub(crate) type OnChange = Rc<dyn Fn(Change, &Graph)>;

/// A change in the graph, told after it is applied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Change {
  Added(u32),
  Updated(u32),
  Removed(u32),
  Default,
}

struct Bound<P, L> {
  _proxy: P,
  _listener: L,
}

/// Keeps a `Graph` current while the loop runs. Dropping it stops that.
pub(crate) struct GraphWatch {
  pub graph: Rc<RefCell<Graph>>,
  _listener: pw::registry::Listener,
  _nodes: Rc<RefCell<HashMap<u32, Bound<pw::node::Node, pw::node::NodeListener>>>>,
  _metadata: Rc<RefCell<HashMap<u32, Bound<pw::metadata::Metadata, pw::metadata::MetadataListener>>>>,
  _registry: pw::registry::RegistryRc,
}

/// Follows the device nodes and the defaults on `core`. Everything known arrives over the next
/// two round trips: the globals on the first, the bound nodes' full properties on the second.
pub(crate) fn watch_graph(core: &pw::core::CoreRc, on_change: OnChange) -> Result<GraphWatch, String> {
  let registry = core.get_registry_rc().map_err(|e| format!("pipewire registry: {e}"))?;
  let graph = Rc::new(RefCell::new(Graph::default()));
  let nodes = Rc::new(RefCell::new(HashMap::new()));
  let metadata = Rc::new(RefCell::new(HashMap::new()));
  let registry_weak = registry.downgrade();
  let listener = {
    let (graph_add, graph_remove) = (graph.clone(), graph.clone());
    let (nodes_add, nodes_remove) = (nodes.clone(), nodes.clone());
    let (metadata_add, metadata_remove) = (metadata.clone(), metadata.clone());
    let (change_add, change_remove) = (on_change.clone(), on_change);
    registry
      .add_listener_local()
      .global(move |global| {
        let Some(props) = global.props else { return };
        let Some(registry) = registry_weak.upgrade() else { return };
        match global.type_ {
          pw::types::ObjectType::Node => {
            let Some(node) = Node::from_props(props) else { return };
            let id = global.id;
            graph_add.borrow_mut().nodes.insert(id, node);
            // The global's properties are a subset; the bound node's info has the rest (its
            // channels, for one).
            if let Ok(proxy) = registry.bind::<pw::node::Node, _>(global) {
              let graph = graph_add.clone();
              let change = change_add.clone();
              let listener = proxy
                .add_listener_local()
                .info(move |info| {
                  let Some(props) = info.props() else { return };
                  let Some(full) = Node::from_props(props) else { return };
                  let changed = {
                    let mut graph = graph.borrow_mut();
                    match graph.nodes.get_mut(&id) {
                      Some(node) if *node != full => {
                        *node = full;
                        true
                      }
                      _ => false,
                    }
                  };
                  if changed {
                    change(Change::Updated(id), &graph.borrow());
                  }
                })
                .register();
              nodes_add.borrow_mut().insert(id, Bound { _proxy: proxy, _listener: listener });
            }
            change_add(Change::Added(id), &graph_add.borrow());
          }
          pw::types::ObjectType::Metadata if props.get("metadata.name") == Some("default") => {
            let Ok(proxy) = registry.bind::<pw::metadata::Metadata, _>(global) else { return };
            let graph = graph_add.clone();
            let change = change_add.clone();
            let listener = proxy
              .add_listener_local()
              .property(move |subject, key, _type, value| {
                if subject != pw::core::PW_ID_CORE {
                  return 0;
                }
                let name = value.and_then(metadata_name);
                let changed = {
                  let mut graph = graph.borrow_mut();
                  let set = |slot: &mut Option<String>| std::mem::replace(slot, name.clone()) != name;
                  match key {
                    Some(DEFAULT_SINK_KEY) => set(&mut graph.default_sink),
                    Some(DEFAULT_SOURCE_KEY) => set(&mut graph.default_source),
                    Some(_) => false,
                    // Every key cleared.
                    None => {
                      let cleared = graph.default_sink.is_some() || graph.default_source.is_some();
                      graph.default_sink = None;
                      graph.default_source = None;
                      cleared
                    }
                  }
                };
                if changed {
                  change(Change::Default, &graph.borrow());
                }
                0
              })
              .register();
            metadata_add.borrow_mut().insert(global.id, Bound { _proxy: proxy, _listener: listener });
          }
          _ => {}
        }
      })
      .global_remove(move |id| {
        nodes_remove.borrow_mut().remove(&id);
        if metadata_remove.borrow_mut().remove(&id).is_some() {
          let mut graph = graph_remove.borrow_mut();
          graph.default_sink = None;
          graph.default_source = None;
          drop(graph);
          change_remove(Change::Default, &graph_remove.borrow());
        }
        let removed = graph_remove.borrow_mut().nodes.remove(&id).is_some();
        if removed {
          change_remove(Change::Removed(id), &graph_remove.borrow());
        }
      })
      .register()
  };
  Ok(GraphWatch { graph, _listener: listener, _nodes: nodes, _metadata: metadata, _registry: registry })
}

pub fn list() -> Result<DeviceList, String> {
  let (mainloop, _context, core) = connect().map_err(|e| format!("pipewire connect: {e}"))?;
  let watch = watch_graph(&core, Rc::new(|_, _| {}))?;
  let deadline = Instant::now() + LIST_TIMEOUT;
  let never = AtomicBool::new(false);
  for _ in 0..2 {
    sync_by(&mainloop, &core, deadline, &never).map_err(|e| format!("device list: {e} ({} s)", LIST_TIMEOUT.as_secs()))?;
  }
  let list = watch.graph.borrow().list();
  Ok(list)
}

pub fn spawn_watch(
  stop_flag: Arc<AtomicBool>,
  waker: Waker,
  ready: Sender<Result<(), String>>,
  on_change: impl FnMut(DeviceList) + Send + 'static,
) -> thread::JoinHandle<()> {
  thread::spawn(move || {
    if let Err(e) = run_watch(&stop_flag, &waker, &ready, on_change) {
      let _ = ready.send(Err(e));
    }
    waker.clear();
  })
}

fn run_watch(
  stop_flag: &AtomicBool,
  waker: &Waker,
  ready: &Sender<Result<(), String>>,
  on_change: impl FnMut(DeviceList) + 'static,
) -> Result<(), String> {
  let (mainloop, _context, core) = connect().map_err(|e| format!("pipewire connect: {e}"))?;

  // A burst of changes (a device brings a node each way and the defaults move with them) is told
  // once: a change asks the server for a round trip, and the list goes out when it comes back.
  let started = Rc::new(Cell::new(false));
  let dirty = Rc::new(Cell::new(false));
  let pending: Rc<Cell<Option<pw::spa::utils::result::AsyncSeq>>> = Rc::new(Cell::new(None));
  let request: OnChange = {
    let (started, dirty, pending) = (started.clone(), dirty.clone(), pending.clone());
    let core = core.downgrade();
    Rc::new(move |_, _| {
      dirty.set(true);
      if !started.get() || pending.get().is_some() {
        return;
      }
      if let Some(seq) = core.upgrade().and_then(|core| core.sync(0).ok()) {
        pending.set(Some(seq));
      }
    })
  };
  let watch = watch_graph(&core, request)?;

  let on_change = Rc::new(RefCell::new(on_change));
  let last = Rc::new(RefCell::new(DeviceList::default()));
  let _done_listener = {
    let (dirty, pending, graph, on_change, last) = (dirty.clone(), pending.clone(), watch.graph.clone(), on_change.clone(), last.clone());
    core
      .add_listener_local()
      .done(move |id, seq| {
        if id != pw::core::PW_ID_CORE || pending.get() != Some(seq) {
          return;
        }
        pending.set(None);
        if !dirty.replace(false) {
          return;
        }
        let list = graph.borrow().list();
        if *last.borrow() != list {
          *last.borrow_mut() = list.clone();
          (on_change.borrow_mut())(list);
        }
      })
      .register()
  };
  // The daemon gone ends the watch.
  let _error_listener = {
    let mainloop = mainloop.clone();
    core
      .add_listener_local()
      .error(move |id, _seq, res, _message| {
        if id == pw::core::PW_ID_CORE && res == -libc::EPIPE {
          mainloop.quit();
        }
      })
      .register()
  };

  // A stop wakes the loop at once and quits it; during setup the round trips see the flag.
  let (to_loop, from_others) = pw::channel::channel::<()>();
  let _receiver = {
    let quit = mainloop.clone();
    from_others.attach(mainloop.loop_(), move |()| quit.quit())
  };
  waker.set(move || {
    let _ = to_loop.send(());
  });

  let deadline = Instant::now() + WATCH_SETUP_TIMEOUT;
  for _ in 0..2 {
    sync_by(&mainloop, &core, deadline, stop_flag).map_err(|e| format!("device watch: {e} ({} s)", WATCH_SETUP_TIMEOUT.as_secs()))?;
  }
  let list = watch.graph.borrow().list();
  *last.borrow_mut() = list.clone();
  dirty.set(false);
  started.set(true);
  (on_change.borrow_mut())(list);
  let _ = ready.send(Ok(()));

  if !stop_flag.load(Ordering::SeqCst) {
    mainloop.run();
  }
  waker.clear();
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;

  fn node(name: &str, class: Class) -> Node {
    Node { name: name.into(), description: name.to_uppercase(), class, channels: Some(2), rate: None }
  }

  #[test]
  fn sinks_are_outputs_sources_inputs_and_a_duplex_node_both() {
    let graph = Graph {
      nodes: HashMap::from([(1, node("sink", Class::Sink)), (2, node("mic", Class::Source)), (3, node("pro", Class::Duplex))]),
      default_sink: Some("pro".into()),
      default_source: Some("mic".into()),
    };
    let list = graph.list();
    let ids = |devices: &[DeviceInfo]| devices.iter().map(|d| (d.id.clone(), d.is_default)).collect::<Vec<_>>();
    assert_eq!(ids(&list.inputs), [("mic".to_string(), true), ("pro".to_string(), false)]);
    assert_eq!(ids(&list.outputs), [("pro".to_string(), true), ("sink".to_string(), false)]);
    assert!(list.inputs.iter().all(|d| d.direction == Direction::Input && d.is_default == d.is_default_communications));
    assert_eq!(list.find("sink").map(|d| d.name.as_str()), Some("SINK"));
    assert_eq!(graph.by_name("mic").map(|(id, _)| id), Some(2));
    assert_eq!(graph.by_name("nothing").map(|(id, _)| id), None);
  }

  #[test]
  fn only_audio_device_classes_are_devices() {
    assert_eq!(Class::of("Audio/Sink"), Some(Class::Sink));
    assert_eq!(Class::of("Audio/Source/Virtual"), Some(Class::Source));
    assert_eq!(Class::of("Audio/Duplex"), Some(Class::Duplex));
    for other in ["Stream/Output/Audio", "Stream/Input/Audio", "Video/Source", "Audio/Sink/Internal", ""] {
      assert_eq!(Class::of(other), None, "{other}");
    }
    assert!(Class::Duplex.plays() && Class::Duplex.records());
    assert!(Class::Sink.plays() && !Class::Sink.records());
    assert!(!Class::Source.plays() && Class::Source.records());
  }
}
