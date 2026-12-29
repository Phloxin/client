// The tray item over D-Bus: `org.kde.StatusNotifierItem` for the icon and `com.canonical.dbusmenu`
// for its menu, both served here and made known to `org.kde.StatusNotifierWatcher`. The watcher
// may come, go and come back (a restarted panel): the item is registered with each.

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    },
};

use futures_lite::future;
use zbus::{ObjectPath, OwnedVariant, Type, Variant, fdo, interface, object_server::SignalEmitter};

use super::{ICON_SIZE, MENU, MenuEntry, TrayEvent, TrayState};
use crate::{
    notifications::session_bus::{Bus, Commands, NameWatch, Service},
    program::APP_ID,
};

const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const ITEM_PATH: &str = "/StatusNotifierItem";
const MENU_PATH: &str = "/MenuBar";
/// The menu never changes, so neither does its revision.
const MENU_REVISION: u32 = 1;

type Tell = Arc<dyn Fn(TrayEvent) + Send + Sync>;

pub(super) struct Tray(Service<TrayState>);

impl Tray {
    pub(super) fn start(tell: Tell) -> Self {
        Self::start_on(Bus::Session, tell)
    }

    fn start_on(bus: Bus, tell: Tell) -> Self {
        Self(Service::spawn("pylon-tray", move |commands| async move {
            if let Err(err) = run(bus, commands, tell).await {
                tracing::info!(%err, "no tray item");
            }
        }))
    }

    pub(super) fn set(&self, state: TrayState) {
        self.0.send(state);
    }
}

#[zbus::proxy(
    interface = "org.kde.StatusNotifierWatcher",
    default_service = "org.kde.StatusNotifierWatcher",
    default_path = "/StatusNotifierWatcher"
)]
trait Watcher {
    fn register_status_notifier_item(&self, service: &str) -> zbus::Result<()>;
}

enum Next {
    State(Option<TrayState>),
    Watcher(Option<bool>),
}

async fn run(bus: Bus, states: Commands<TrayState>, tell: Tell) -> zbus::Result<()> {
    static ITEMS: AtomicU32 = AtomicU32::new(1);
    let name = format!(
        "org.kde.StatusNotifierItem-{}-{}",
        std::process::id(),
        ITEMS.fetch_add(1, Ordering::Relaxed)
    );
    let state = Arc::new(Mutex::new(TrayState::default()));
    let clicks = Clicks {
        tell,
        token: Arc::default(),
    };
    let connection = bus
        .builder()
        .serve_at(
            ITEM_PATH,
            Item {
                state: Arc::clone(&state),
                clicks: clicks.clone(),
            },
        )
        .serve_at(MENU_PATH, Menu { clicks })
        .name(name.as_str())
        .build()
        .await?;
    let watcher = WatcherProxy::builder(&connection)
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await?;
    let item = SignalEmitter::new(&connection, ITEM_PATH)?;
    let (mut watch, present) = NameWatch::start(&connection, WATCHER).await?;
    if present {
        register(&watcher, &name).await;
    }
    loop {
        let next = future::or(async { Next::State(states.next().await) }, async {
            Next::Watcher(watch.next().await)
        })
        .await;
        match next {
            Next::State(Some(new)) => {
                let old = std::mem::replace(&mut *state.lock().unwrap(), new);
                if old.icon_rgba() != new.icon_rgba() {
                    Item::new_icon(&item).await?;
                }
                if old.tooltip() != new.tooltip() {
                    Item::new_tool_tip(&item).await?;
                }
            }
            Next::Watcher(Some(true)) => register(&watcher, &name).await,
            Next::Watcher(Some(false)) => {}
            Next::State(None) | Next::Watcher(None) => return Ok(()),
        }
    }
}

async fn register(watcher: &WatcherProxy<'_>, name: &str) {
    if let Err(err) = watcher.register_status_notifier_item(name).await {
        tracing::info!(%err, "the tray did not take the item");
    }
}

/// What the user does with the item, from the icon and from the menu.
#[derive(Clone)]
struct Clicks {
    tell: Tell,
    /// The activation token that came for the click that follows it.
    token: Arc<Mutex<Option<String>>>,
}

impl Clicks {
    fn tell(&self, event: TrayEvent) {
        let token = self.token.lock().unwrap().take();
        (self.tell)(match event {
            TrayEvent::Open { .. } => TrayEvent::Open {
                activation_token: token,
            },
            other => other,
        });
    }
}

/// Width, height and the pixels as alpha, red, green, blue.
type Pixmap = (i32, i32, Vec<u8>);

fn pixmap(state: &TrayState) -> Vec<Pixmap> {
    let argb = state
        .icon_rgba()
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|pixel| [pixel[3], pixel[0], pixel[1], pixel[2]])
        .collect();
    vec![(ICON_SIZE as i32, ICON_SIZE as i32, argb)]
}

struct Item {
    state: Arc<Mutex<TrayState>>,
    clicks: Clicks,
}

// One call at a time and in order, so that a token is here before the click it belongs to.
#[interface(name = "org.kde.StatusNotifierItem", spawn = false)]
impl Item {
    fn activate(&self, _x: i32, _y: i32) {
        self.clicks.tell(TrayEvent::Open {
            activation_token: None,
        });
    }

    fn secondary_activate(&self, _x: i32, _y: i32) {}

    fn context_menu(&self, _x: i32, _y: i32) {}

    fn scroll(&self, _delta: i32, _orientation: String) {}

    fn provide_xdg_activation_token(&self, token: String) {
        *self.clicks.token.lock().unwrap() = Some(token);
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn category(&self) -> &str {
        "Communications"
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn id(&self) -> &str {
        APP_ID
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn title(&self) -> &str {
        "Pylon"
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn status(&self) -> &str {
        "Active"
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn window_id(&self) -> i32 {
        0
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn icon_name(&self) -> &str {
        ""
    }

    #[zbus(property(emits_changed_signal = "false"))]
    fn icon_pixmap(&self) -> Vec<Pixmap> {
        pixmap(&self.state.lock().unwrap())
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn overlay_icon_name(&self) -> &str {
        ""
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn overlay_icon_pixmap(&self) -> Vec<Pixmap> {
        Vec::new()
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn attention_icon_name(&self) -> &str {
        ""
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn attention_icon_pixmap(&self) -> Vec<Pixmap> {
        Vec::new()
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn attention_movie_name(&self) -> &str {
        ""
    }

    /// Icon name, icon, title, text.
    #[zbus(property(emits_changed_signal = "false"))]
    fn tool_tip(&self) -> (String, Vec<Pixmap>, String, String) {
        let title = self.state.lock().unwrap().tooltip();
        (String::new(), Vec::new(), title, String::new())
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn item_is_menu(&self) -> bool {
        false
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn menu(&self) -> ObjectPath<'static> {
        ObjectPath::from_static_str_unchecked(MENU_PATH)
    }

    #[zbus(signal)]
    async fn new_icon(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn new_tool_tip(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

type Properties = HashMap<String, OwnedVariant>;

/// An entry of the menu with those below it, each of which is one of these in a variant.
#[derive(serde::Serialize, serde::Deserialize, Type)]
struct Layout {
    id: i32,
    properties: Properties,
    children: Vec<OwnedVariant>,
}

struct Menu {
    clicks: Clicks,
}

/// The entry with this id. The root is 0, and the entries count from 1.
fn entry(id: i32) -> Option<&'static MenuEntry> {
    static ENTRIES: [MenuEntry; 6] = MENU;
    ENTRIES.get(usize::try_from(id).ok()?.checked_sub(1)?)
}

fn properties(id: i32) -> Option<Properties> {
    let (name, value) = match entry(id) {
        None if id == 0 => ("children-display", "submenu"),
        None => return None,
        Some(MenuEntry::Item(label, _)) => ("label", *label),
        Some(MenuEntry::Separator) => ("type", "separator"),
    };
    Some(HashMap::from([(name.to_owned(), text(value))]))
}

fn text(value: &str) -> OwnedVariant {
    zbus::Str::from(value.to_owned()).into()
}

fn no_entry(id: i32) -> fdo::Error {
    fdo::Error::InvalidArgs(format!("the menu has no entry {id}"))
}

impl Menu {
    fn chosen(&self, id: i32, what: &str) -> bool {
        let Some(entry) = entry(id) else {
            // Panels also tell that the root was opened and closed.
            return id == 0;
        };
        if let (MenuEntry::Item(_, event), "clicked") = (entry, what) {
            self.clicks.tell(event.clone());
        }
        true
    }
}

#[interface(name = "com.canonical.dbusmenu", spawn = false)]
impl Menu {
    fn get_layout(
        &self,
        parent: i32,
        depth: i32,
        _names: Vec<String>,
    ) -> fdo::Result<(u32, Layout)> {
        let mut children = Vec::new();
        if parent == 0 && depth != 0 {
            for id in 1..=MENU.len() as i32 {
                let below: Vec<Variant<'_>> = Vec::new();
                let child = (id, properties(id).unwrap_or_default(), below);
                children.push(
                    OwnedVariant::try_from(Variant::from(child))
                        .map_err(|err| fdo::Error::Failed(err.to_string()))?,
                );
            }
        }
        let layout = Layout {
            id: parent,
            properties: properties(parent).ok_or_else(|| no_entry(parent))?,
            children,
        };
        Ok((MENU_REVISION, layout))
    }

    fn get_group_properties(&self, ids: Vec<i32>, _names: Vec<String>) -> Vec<(i32, Properties)> {
        let ids = if ids.is_empty() {
            (0..=MENU.len() as i32).collect()
        } else {
            ids
        };
        ids.into_iter()
            .filter_map(|id| Some((id, properties(id)?)))
            .collect()
    }

    fn get_property(&self, id: i32, name: String) -> fdo::Result<OwnedVariant> {
        properties(id)
            .ok_or_else(|| no_entry(id))?
            .remove(&name)
            .ok_or_else(|| fdo::Error::InvalidArgs(format!("entry {id} has no {name}")))
    }

    fn event(
        &self,
        id: i32,
        what: String,
        _data: OwnedVariant,
        _timestamp: u32,
    ) -> fdo::Result<()> {
        if self.chosen(id, &what) {
            Ok(())
        } else {
            Err(no_entry(id))
        }
    }

    /// Answers the ids it has no entry for.
    fn event_group(&self, events: Vec<(i32, String, OwnedVariant, u32)>) -> Vec<i32> {
        events
            .into_iter()
            .filter(|(id, what, _, _)| !self.chosen(*id, what))
            .map(|(id, ..)| id)
            .collect()
    }

    /// Whether the entry has changed since its layout was asked for: never.
    fn about_to_show(&self, _id: i32) -> bool {
        false
    }

    /// The ids that changed, and those it has no entry for.
    fn about_to_show_group(&self, ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
        let unknown = ids
            .into_iter()
            .filter(|id| properties(*id).is_none())
            .collect();
        (Vec::new(), unknown)
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn version(&self) -> u32 {
        3
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn status(&self) -> &str {
        "normal"
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn text_direction(&self) -> &str {
        "ltr"
    }

    #[zbus(property(emits_changed_signal = "const"))]
    fn icon_theme_path(&self) -> Vec<String> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use futures_lite::StreamExt;
    use zbus::{Connection, Proxy, block_on, proxy::CacheProperties};

    use super::{super::VoiceState, *};
    use crate::notifications::private_bus::{PrivateBus, expect, until};

    struct FakeWatcher(mpsc::Sender<String>);

    #[interface(name = "org.kde.StatusNotifierWatcher")]
    impl FakeWatcher {
        fn register_status_notifier_item(&self, service: String) {
            let _ = self.0.send(service);
        }
    }

    fn play_watcher(bus: &PrivateBus) -> (Connection, mpsc::Receiver<String>) {
        let (tx, registered) = mpsc::channel();
        let watcher = bus.play(WATCHER, "/StatusNotifierWatcher", FakeWatcher(tx));
        (watcher, registered)
    }

    fn start(bus: &PrivateBus) -> (Tray, mpsc::Receiver<TrayEvent>) {
        let (tx, events) = mpsc::channel();
        let tx = Mutex::new(tx);
        let tell: Tell = Arc::new(move |event| {
            let _ = tx.lock().unwrap().send(event);
        });
        (Tray::start_on(bus.bus(), tell), events)
    }

    /// A tray as a panel sees it.
    struct Panel {
        item: Proxy<'static>,
        menu: Proxy<'static>,
        events: mpsc::Receiver<TrayEvent>,
        tray: Tray,
        _watcher: Connection,
        _bus: PrivateBus,
    }

    fn panel() -> Panel {
        let bus = PrivateBus::start();
        let (watcher, registered) = play_watcher(&bus);
        let (tray, events) = start(&bus);
        let name = expect(&registered);
        let proxy = |path: &'static str, interface: &'static str| {
            block_on(
                zbus::proxy::Builder::new(&watcher)
                    .destination(name.clone())
                    .path(path)
                    .interface(interface)
                    .cache_properties(CacheProperties::No)
                    .build(),
            )
            .unwrap()
        };
        Panel {
            item: proxy(ITEM_PATH, "org.kde.StatusNotifierItem"),
            menu: proxy(MENU_PATH, "com.canonical.dbusmenu"),
            events,
            tray,
            _watcher: watcher,
            _bus: bus,
        }
    }

    fn open(token: Option<&str>) -> TrayEvent {
        TrayEvent::Open {
            activation_token: token.map(Into::into),
        }
    }

    #[test]
    fn the_item_registers_and_says_what_it_is() {
        let panel = panel();
        let property =
            |name: &str| -> String { block_on(panel.item.get_property::<String>(name)).unwrap() };
        assert_eq!(property("Id"), APP_ID);
        assert_eq!(property("Title"), "Pylon");
        assert_eq!(property("Status"), "Active");
        assert_eq!(property("Category"), "Communications");
        let menu: zbus::OwnedObjectPath = block_on(panel.item.get_property("Menu")).unwrap();
        assert_eq!(menu.as_str(), MENU_PATH);
    }

    #[test]
    fn each_state_arrives_as_icon_and_tooltip_after_its_signal() {
        let panel = panel();
        let mut icons = block_on(panel.item.receive_signal("NewIcon")).unwrap();
        let mut tips = block_on(panel.item.receive_signal("NewToolTip")).unwrap();
        let voices = [
            VoiceState::Talking,
            VoiceState::Muted,
            VoiceState::Deafened,
            VoiceState::Idle,
        ];
        for unread in [2, 0] {
            for voice in voices {
                let state = TrayState { voice, unread };
                panel.tray.set(state);
                block_on(icons.next()).unwrap();
                block_on(tips.next()).unwrap();
                let shown: Vec<Pixmap> = block_on(panel.item.get_property("IconPixmap")).unwrap();
                let [(32, 32, argb)] = shown.as_slice() else {
                    panic!("not one 32 x 32 icon");
                };
                let rgba: Vec<u8> = argb
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .flat_map(|p| [p[1], p[2], p[3], p[0]])
                    .collect();
                assert!(rgba == state.icon_rgba(), "another icon for {state:?}");
                let tip: (String, Vec<Pixmap>, String, String) =
                    block_on(panel.item.get_property("ToolTip")).unwrap();
                assert_eq!(tip.2, state.tooltip());
            }
        }
    }

    #[test]
    fn a_click_on_the_icon_asks_for_the_window_with_the_token_given_for_it() {
        let panel = panel();
        block_on(panel.item.call_method("Activate", &(0i32, 0i32))).unwrap();
        assert_eq!(expect(&panel.events), open(None));
        block_on(
            panel
                .item
                .call_method("ProvideXdgActivationToken", &("token",)),
        )
        .unwrap();
        block_on(panel.item.call_method("Activate", &(0i32, 0i32))).unwrap();
        assert_eq!(expect(&panel.events), open(Some("token")));
        block_on(panel.item.call_method("Activate", &(0i32, 0i32))).unwrap();
        assert_eq!(expect(&panel.events), open(None));
    }

    #[test]
    fn the_menu_has_its_entries_and_each_comes_back_as_an_event() {
        let panel = panel();
        let (_, root): (u32, Layout) =
            block_on(panel.menu.call("GetLayout", &(0i32, -1i32, vec![""; 0]))).unwrap();
        let entries: Vec<(i32, String)> = root
            .children
            .into_iter()
            .map(|child| {
                type Node = (i32, HashMap<String, OwnedVariant>, Vec<OwnedVariant>);
                let (id, properties, below) = Node::try_from(child).unwrap();
                assert!(below.is_empty());
                let shown = properties.get("label").or(properties.get("type")).unwrap();
                (id, shown.downcast_ref::<&str>().unwrap().to_owned())
            })
            .collect();
        let shown: Vec<&str> = entries.iter().map(|(_, text)| text.as_str()).collect();
        assert_eq!(
            shown,
            [
                "Open Pylon",
                "separator",
                "Toggle Mute",
                "Toggle Deafen",
                "separator",
                "Quit Pylon"
            ]
        );
        let choose = |id: i32, what: &str| {
            block_on(
                panel
                    .menu
                    .call_method("Event", &(id, what, Variant::from(0i32), 0u32)),
            )
        };
        for (id, _) in &entries {
            choose(*id, "hovered").unwrap();
            choose(*id, "clicked").unwrap();
        }
        // Hovering and the separators brought none.
        for wanted in [
            open(None),
            TrayEvent::ToggleMute,
            TrayEvent::ToggleDeafen,
            TrayEvent::Quit,
        ] {
            assert_eq!(expect(&panel.events), wanted);
        }
        assert!(choose(7, "clicked").is_err());
        assert!(panel.events.try_recv().is_err());
    }

    #[test]
    fn a_watcher_that_comes_late_or_again_gets_the_item() {
        let bus = PrivateBus::start();
        let (_tray, _events) = start(&bus);
        let (watcher, registered) = play_watcher(&bus);
        let name = expect(&registered);
        block_on(watcher.close()).unwrap();
        let (_watcher, registered) = play_watcher(&bus);
        assert_eq!(expect(&registered), name);
    }

    #[test]
    fn without_a_watcher_states_are_taken_and_nothing_comes_back() {
        let bus = PrivateBus::start();
        let (tray, events) = start(&bus);
        tray.set(TrayState {
            voice: VoiceState::Muted,
            unread: 1,
        });
        drop(tray);
        // The sending end went with the tray, and nothing was sent before that.
        assert_eq!(
            events.recv_timeout(std::time::Duration::from_secs(5)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
    }

    #[test]
    fn the_item_leaves_the_bus_with_the_program() {
        let panel = panel();
        let name = panel.item.destination().to_string();
        let connection = panel.item.connection().clone();
        drop(panel.tray);
        let dbus = block_on(fdo::DBusProxy::new(&connection)).unwrap();
        until("the item's name is free", || {
            !block_on(dbus.name_has_owner(name.as_str().try_into().unwrap())).unwrap()
        });
    }
}
