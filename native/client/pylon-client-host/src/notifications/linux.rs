// The client of `org.freedesktop.Notifications`.

use std::{collections::HashMap, sync::Arc};

use futures_lite::{StreamExt, future};
use zbus::{
    Message, Variant,
    fdo::DBusProxy,
    message::Sequence,
    names::{BusName, OwnedUniqueName},
    proxy::SignalStream,
};

use super::{
    Closed, LIVE_MAX, NotShown, NotificationEvent, NotificationRequest, NotificationTarget,
    session_bus::{Bus, Commands, NameWatch, Service},
};
use crate::program::APP_ID;

const SERVICE: &str = "org.freedesktop.Notifications";
/// What the user invokes by clicking the notification itself.
const DEFAULT_ACTION: &str = "default";

type Tell = Arc<dyn Fn(NotificationEvent) + Send + Sync>;

#[zbus::proxy(
    interface = "org.freedesktop.Notifications",
    default_service = "org.freedesktop.Notifications",
    default_path = "/org/freedesktop/Notifications"
)]
trait Server {
    fn close_notification(&self, id: u32) -> zbus::Result<()>;

    fn get_capabilities(&self) -> zbus::Result<Vec<String>>;
}

enum Command {
    Show(NotificationRequest),
    Close(String),
    CloseAll,
}

pub(super) struct Notifications(Service<Command>);

impl Notifications {
    pub(super) fn start(tell: Tell) -> Self {
        Self::start_on(Bus::Session, tell)
    }

    fn start_on(bus: Bus, tell: Tell) -> Self {
        Self(Service::spawn("pylon-notify", move |commands| {
            run(bus, commands, tell)
        }))
    }

    pub(super) fn show(&self, request: NotificationRequest) {
        self.0.send(Command::Show(request));
    }

    pub(super) fn close(&self, key: &str) {
        self.0.send(Command::Close(key.into()));
    }

    pub(super) fn close_all(&self) {
        self.0.send(Command::CloseAll);
    }
}

struct Shown {
    key: String,
    id: u32,
    /// When the desktop gave it that id, among everything the bus brought us.
    since: Sequence,
    /// The connection of the service that shows it.
    by: Option<OwnedUniqueName>,
    target: Option<NotificationTarget>,
}

/// What is on the desktop now, oldest first, by the ids the desktop gave.
#[derive(Default)]
struct Live(Vec<Shown>);

impl Live {
    fn take_key(&mut self, key: &str) -> Option<Shown> {
        let at = self.0.iter().position(|shown| shown.key == key)?;
        Some(self.0.remove(at))
    }

    fn take_id(&mut self, id: u32) -> Option<Shown> {
        let at = self.0.iter().position(|shown| shown.id == id)?;
        Some(self.0.remove(at))
    }

    /// Adds the newest, and takes out the oldest when there are too many.
    fn add(&mut self, shown: Shown) -> Option<Shown> {
        self.0.push(shown);
        (self.0.len() > LIVE_MAX).then(|| self.0.remove(0))
    }
}

enum Next {
    Command(Option<Command>),
    Signal(Option<Message>),
    Owner(Option<bool>),
}

async fn run(bus: Bus, commands: Commands<Command>, tell: Tell) {
    let desktop = match bus.connect("notifications").await {
        Some(connection) => match open(&connection, &tell).await {
            Ok(desktop) => Some(desktop),
            Err(err) => {
                tracing::warn!(%err, "notifications are not available");
                None
            }
        },
        None => None,
    };
    let Some((mut popups, mut signals, mut owner)) = desktop else {
        tell(NotificationEvent::Available(false));
        while let Some(command) = commands.next().await {
            if let Command::Show(request) = command {
                tell(not_shown(request.key, NotShown::Unavailable));
            }
        }
        return;
    };

    popups.available = popups.reachable().await;
    (popups.tell)(NotificationEvent::Available(popups.available));
    loop {
        let next = future::or(
            async { Next::Command(commands.next().await) },
            future::or(async { Next::Signal(signals.next().await) }, async {
                Next::Owner(owner.next().await)
            }),
        )
        .await;
        match next {
            Next::Command(Some(Command::Show(request))) => popups.show(request).await,
            Next::Command(Some(Command::Close(key))) => {
                if let Some(shown) = popups.live.take_key(&key) {
                    popups.close(shown.id).await;
                }
            }
            Next::Command(Some(Command::CloseAll)) => popups.close_all().await,
            Next::Command(None) => {
                popups.close_all().await;
                return;
            }
            Next::Signal(Some(message)) => popups.signal(&message),
            Next::Owner(Some(_)) => popups.owner_changed().await,
            Next::Signal(None) | Next::Owner(None) => {
                // The bus itself is gone, and the desktop session with it.
                popups.set_available(false);
                while let Some(command) = commands.next().await {
                    if let Command::Show(request) = command {
                        (popups.tell)(not_shown(request.key, NotShown::Unavailable));
                    }
                }
                return;
            }
        }
    }
}

async fn open(
    connection: &zbus::Connection,
    tell: &Tell,
) -> zbus::Result<(Popups, SignalStream<'static>, NameWatch)> {
    let server = ServerProxy::builder(connection)
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await?;
    // One stream for all signals keeps a token before the click it belongs to.
    let signals = server.inner().receive_all_signals().await?;
    let (owner, _) = NameWatch::start(connection, SERVICE).await?;
    let popups = Popups {
        server,
        dbus: DBusProxy::new(connection).await?,
        tell: Arc::clone(tell),
        live: Live::default(),
        available: false,
        markup: None,
        token: None,
    };
    Ok((popups, signals, owner))
}

fn not_shown(key: String, why: NotShown) -> NotificationEvent {
    NotificationEvent::NotShown { key, why }
}

struct Popups {
    server: ServerProxy<'static>,
    dbus: DBusProxy<'static>,
    tell: Tell,
    live: Live,
    available: bool,
    /// Whether the service reads the body as markup, once it was asked.
    markup: Option<bool>,
    /// The activation token that came for a notification, just before its click.
    token: Option<(u32, String)>,
}

impl Popups {
    /// Whether a notification would be shown: the service runs, or D-Bus starts it for the first
    /// one, as several do that a desktop is put together from.
    async fn reachable(&self) -> bool {
        self.owner().await.is_some()
            || self
                .dbus
                .list_activatable_names()
                .await
                .is_ok_and(|names| names.iter().any(|name| name.as_str() == SERVICE))
    }

    /// The connection of the service that runs now.
    async fn owner(&self) -> Option<OwnedUniqueName> {
        let name = BusName::try_from(SERVICE).ok()?;
        self.dbus.get_name_owner(name).await.ok()
    }

    /// The service came, went or was replaced. It knows nothing of another one's popups.
    async fn owner_changed(&mut self) {
        self.markup = None;
        self.token = None;
        // The owner of this moment and not the one the change told of: a service that a
        // notification has started shows that notification before its start is told.
        let owner = self.owner().await;
        let (kept, gone) = std::mem::take(&mut self.live.0)
            .into_iter()
            .partition(|shown| owner.is_some() && shown.by == owner);
        self.live.0 = kept;
        for shown in gone {
            self.closed(shown.key, Closed::ByDesktop);
        }
        let available = self.reachable().await;
        self.set_available(available);
    }

    fn set_available(&mut self, available: bool) {
        if self.available != available {
            self.available = available;
            (self.tell)(NotificationEvent::Available(available));
        }
    }

    async fn reads_markup(&mut self) -> bool {
        if let Some(known) = self.markup {
            return known;
        }
        // Unknown counts as markup: an escaped sign is ugly, a link somebody else wrote into the
        // notification is worse.
        let answer = self.server.get_capabilities().await;
        let markup = answer.map_or(true, |all| all.iter().any(|one| one == "body-markup"));
        self.markup = Some(markup);
        markup
    }

    /// The new notification's id, when that came, and the service that gave it.
    async fn notify(
        &self,
        replaces: u32,
        title: &str,
        body: &str,
    ) -> zbus::Result<(u32, Sequence, Option<OwnedUniqueName>)> {
        let actions = [DEFAULT_ACTION, "Open"];
        let hints = HashMap::from([
            ("desktop-entry", Variant::from(APP_ID)),
            ("suppress-sound", Variant::from(true)),
        ]);
        let arguments = (
            "Pylon",
            replaces,
            APP_ID,
            title,
            body,
            &actions[..],
            hints,
            -1i32,
        );
        let answer = self
            .server
            .inner()
            .call_method("Notify", &arguments)
            .await?;
        let by = answer.header().sender().map(|name| name.to_owned().into());
        Ok((answer.body().deserialize()?, answer.recv_position(), by))
    }

    async fn show(&mut self, request: NotificationRequest) {
        let NotificationRequest {
            key,
            title,
            body,
            target,
            force: _,
        } = request;
        if !self.available {
            (self.tell)(not_shown(key, NotShown::Unavailable));
            return;
        }
        // No text on the bus may hold a NUL: it would close the connection, and with it every later
        // notification would be lost.
        let [title, body] = [title, body].map(|text| text.replace('\0', ""));
        let body = if self.reads_markup().await {
            escaped(&body)
        } else {
            body
        };
        let previous = self.live.take_key(&key);
        let replaces = previous.as_ref().map_or(0, |shown| shown.id);
        let answer = self.notify(replaces, &title, &body).await;
        match answer {
            Ok((id, since, by)) => {
                let evicted = self.live.add(Shown {
                    key: key.clone(),
                    id,
                    since,
                    by,
                    target,
                });
                (self.tell)(NotificationEvent::Shown { key });
                if let Some(oldest) = evicted {
                    self.close(oldest.id).await;
                    self.closed(oldest.key, Closed::Evicted);
                }
            }
            Err(err) => {
                // The old one is still on the desktop, and still closes by its key.
                if let Some(previous) = previous {
                    self.live.add(previous);
                }
                (self.tell)(not_shown(key, NotShown::Failed(err.to_string())));
            }
        }
    }

    async fn close(&self, id: u32) {
        // An error is a notification that has gone by itself meanwhile.
        if let Err(err) = self.server.close_notification(id).await {
            tracing::debug!(%err, "a notification was not closed");
        }
    }

    async fn close_all(&mut self) {
        for shown in std::mem::take(&mut self.live.0) {
            self.close(shown.id).await;
        }
    }

    fn closed(&self, key: String, why: Closed) {
        (self.tell)(NotificationEvent::Closed { key, why });
    }

    fn signal(&mut self, message: &Message) {
        let header = message.header();
        let body = message.body();
        match header.member().map(|member| member.as_str()) {
            Some("ActivationToken") => {
                self.token = body.deserialize::<(u32, String)>().ok();
            }
            Some("ActionInvoked") => {
                let Ok((id, action)) = body.deserialize::<(u32, String)>() else {
                    return;
                };
                if action != DEFAULT_ACTION {
                    return;
                }
                let Some(shown) = self.live.take_id(id) else {
                    return;
                };
                let token = self.token.take().filter(|(of, _)| *of == id);
                (self.tell)(NotificationEvent::Clicked {
                    key: shown.key,
                    target: shown.target,
                    activation_token: token.map(|(_, token)| token),
                });
            }
            Some("NotificationClosed") => {
                let Ok((id, reason)) = body.deserialize::<(u32, u32)>() else {
                    return;
                };
                // One that came before the id was given again is about the notification that had it
                // before, which this one took the place of.
                let came = message.recv_position();
                let shown = self.live.0.iter().find(|shown| shown.id == id);
                if shown.is_some_and(|shown| came < shown.since) {
                    return;
                }
                if let Some(shown) = self.live.take_id(id) {
                    let why = match reason {
                        1 => Closed::Expired,
                        2 => Closed::Dismissed,
                        _ => Closed::ByDesktop,
                    };
                    self.closed(shown.key, why);
                }
            }
            _ => {}
        }
    }
}

fn escaped(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, mpsc};

    use zbus::{Connection, OwnedVariant, interface, object_server::SignalEmitter};

    use super::{
        super::private_bus::{PrivateBus, expect},
        *,
    };

    const PATH: &str = "/org/freedesktop/Notifications";

    #[derive(Debug, PartialEq)]
    enum Call {
        Notify {
            replaces: u32,
            title: String,
            body: String,
            actions: Vec<String>,
            silent: bool,
            desktop_entry: String,
        },
        Close(u32),
    }

    struct FakeServer {
        calls: mpsc::Sender<Call>,
        next_id: u32,
        markup: bool,
    }

    #[interface(name = "org.freedesktop.Notifications")]
    impl FakeServer {
        #[allow(clippy::too_many_arguments)]
        async fn notify(
            &mut self,
            _app_name: String,
            replaces: u32,
            _icon: String,
            title: String,
            body: String,
            actions: Vec<String>,
            hints: HashMap<String, OwnedVariant>,
            _expires: i32,
            #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        ) -> zbus::fdo::Result<u32> {
            if title == "refuse" {
                return Err(zbus::fdo::Error::Failed("no room".into()));
            }
            if title == "too late" {
                // The user dismissed the old one just before this came: the desktop says so first,
                // then answers with the id it was asked to replace.
                let closed = (replaces, 2u32);
                emitter.emit(SERVICE, "NotificationClosed", &closed).await?;
            }
            let silent = hints
                .get("suppress-sound")
                .and_then(|hint| hint.downcast_ref::<bool>().ok());
            let entry = hints
                .get("desktop-entry")
                .and_then(|hint| hint.downcast_ref::<&str>().ok());
            let _ = self.calls.send(Call::Notify {
                replaces,
                title,
                body,
                actions,
                silent: silent == Some(true),
                desktop_entry: entry.unwrap_or_default().into(),
            });
            if replaces != 0 {
                return Ok(replaces);
            }
            self.next_id += 1;
            Ok(self.next_id)
        }

        fn close_notification(&self, id: u32) {
            let _ = self.calls.send(Call::Close(id));
        }

        fn get_capabilities(&self) -> Vec<String> {
            let mut all = vec!["body".to_owned(), "actions".to_owned()];
            if self.markup {
                all.push("body-markup".into());
            }
            all
        }
    }

    struct Desktop {
        notifications: Notifications,
        events: mpsc::Receiver<NotificationEvent>,
        calls: mpsc::Receiver<Call>,
        server: Connection,
        bus: PrivateBus,
    }

    fn start(bus: &PrivateBus) -> (Notifications, mpsc::Receiver<NotificationEvent>) {
        let (tx, events) = mpsc::channel();
        let tx = Mutex::new(tx);
        let tell: Tell = Arc::new(move |event| {
            let _ = tx.lock().unwrap().send(event);
        });
        (Notifications::start_on(bus.bus(), tell), events)
    }

    fn play_server(bus: &PrivateBus, markup: bool) -> (Connection, mpsc::Receiver<Call>) {
        let (calls_tx, calls) = mpsc::channel();
        let server = FakeServer {
            calls: calls_tx,
            next_id: 6,
            markup,
        };
        (bus.play(SERVICE, PATH, server), calls)
    }

    fn desktop(markup: bool) -> Desktop {
        let bus = PrivateBus::start();
        let (server, calls) = play_server(&bus, markup);
        let (notifications, events) = start(&bus);
        assert_eq!(expect(&events), NotificationEvent::Available(true));
        Desktop {
            notifications,
            events,
            calls,
            server,
            bus,
        }
    }

    impl Desktop {
        /// Shows it and gives the call the service got.
        fn show(&self, key: &str, title: &str) -> Call {
            self.notifications.show(request(key, title));
            assert_eq!(expect(&self.events), shown(key));
            expect(&self.calls)
        }

        fn signal<B: serde::Serialize + zbus::DynamicType>(&self, name: &'static str, body: &B) {
            zbus::block_on(
                self.server
                    .emit_signal(None::<&str>, PATH, SERVICE, name, body),
            )
            .unwrap();
        }
    }

    fn target() -> NotificationTarget {
        NotificationTarget {
            server: "chat.example.com".into(),
            channel_id: "42".into(),
            is_dm: true,
        }
    }

    fn request(key: &str, title: &str) -> NotificationRequest {
        NotificationRequest {
            key: key.into(),
            title: title.into(),
            body: "hello".into(),
            target: Some(target()),
            force: false,
        }
    }

    fn shown(key: &str) -> NotificationEvent {
        NotificationEvent::Shown { key: key.into() }
    }

    fn replaced_id(call: &Call) -> u32 {
        match call {
            Call::Notify { replaces, .. } => *replaces,
            Call::Close(id) => panic!("closed {id} instead of showing"),
        }
    }

    #[test]
    fn a_notification_is_silent_clickable_and_names_the_installed_program() {
        let desktop = desktop(false);
        assert_eq!(
            desktop.show("dm:1", "Ada"),
            Call::Notify {
                replaces: 0,
                title: "Ada".into(),
                body: "hello".into(),
                actions: vec!["default".into(), "Open".into()],
                silent: true,
                desktop_entry: APP_ID.into(),
            }
        );
    }

    #[test]
    fn the_same_key_replaces_under_one_id_and_another_key_does_not() {
        let desktop = desktop(false);
        assert_eq!(replaced_id(&desktop.show("dm:1", "one")), 0);
        assert_eq!(replaced_id(&desktop.show("dm:1", "two")), 7);
        assert_eq!(replaced_id(&desktop.show("dm:1", "three")), 7);
        assert_eq!(replaced_id(&desktop.show("dm:2", "other")), 0);
    }

    #[test]
    fn a_key_closes_its_own_notification_once() {
        let desktop = desktop(false);
        desktop.show("dm:1", "one");
        desktop.show("dm:2", "two");
        desktop.notifications.close("dm:2");
        assert_eq!(expect(&desktop.calls), Call::Close(8));
        desktop.notifications.close("dm:2");
        desktop.notifications.close("never shown");
        // The next call the service gets is this one: the two above asked it for nothing.
        assert_eq!(replaced_id(&desktop.show("dm:2", "again")), 0);
    }

    #[test]
    fn the_51st_closes_the_oldest() {
        let desktop = desktop(false);
        for n in 0..LIVE_MAX {
            desktop.show(&format!("dm:{n}"), "one of fifty");
        }
        assert_eq!(replaced_id(&desktop.show("dm:50", "one more")), 0);
        assert_eq!(expect(&desktop.calls), Call::Close(7));
        assert_eq!(
            expect(&desktop.events),
            NotificationEvent::Closed {
                key: "dm:0".into(),
                why: Closed::Evicted
            }
        );
        // The second oldest is still there under its id.
        assert_eq!(replaced_id(&desktop.show("dm:1", "still there")), 8);
    }

    #[test]
    fn a_click_comes_back_with_key_target_and_the_token_that_came_before_it() {
        let desktop = desktop(false);
        desktop.show("dm:1", "one");
        desktop.show("dm:2", "two");
        desktop.signal("ActivationToken", &(8u32, "token-8"));
        desktop.signal("ActionInvoked", &(8u32, "default"));
        desktop.signal("NotificationClosed", &(8u32, 2u32));
        desktop.signal("ActionInvoked", &(7u32, "default"));
        assert_eq!(
            expect(&desktop.events),
            NotificationEvent::Clicked {
                key: "dm:2".into(),
                target: Some(target()),
                activation_token: Some("token-8".into()),
            }
        );
        // The close that follows a click is not told of, so the second click is next.
        assert_eq!(
            expect(&desktop.events),
            NotificationEvent::Clicked {
                key: "dm:1".into(),
                target: Some(target()),
                activation_token: None,
            }
        );
    }

    #[test]
    fn a_close_by_the_user_or_by_time_comes_back_with_the_key() {
        let desktop = desktop(false);
        desktop.show("dm:1", "one");
        desktop.show("dm:2", "two");
        // An id of another program's notification is nobody's here.
        desktop.signal("NotificationClosed", &(99u32, 2u32));
        desktop.signal("NotificationClosed", &(7u32, 1u32));
        desktop.signal("NotificationClosed", &(8u32, 2u32));
        for (key, why) in [("dm:1", Closed::Expired), ("dm:2", Closed::Dismissed)] {
            assert_eq!(
                expect(&desktop.events),
                NotificationEvent::Closed {
                    key: key.into(),
                    why
                }
            );
        }
    }

    #[test]
    fn one_that_takes_the_place_of_another_outlives_the_close_of_that_one() {
        let desktop = desktop(false);
        desktop.show("dm:1", "one");
        assert_eq!(replaced_id(&desktop.show("dm:1", "too late")), 7);
        // The close came before the answer to this one, and so was seen before it.
        desktop.show("dm:2", "two");
        desktop.notifications.close("dm:1");
        assert_eq!(expect(&desktop.calls), Call::Close(7));
        // Its own close counts.
        desktop.signal("NotificationClosed", &(8u32, 2u32));
        assert_eq!(
            expect(&desktop.events),
            NotificationEvent::Closed {
                key: "dm:2".into(),
                why: Closed::Dismissed
            }
        );
    }

    #[test]
    fn a_nul_is_taken_out_of_a_text_and_the_next_one_is_still_shown() {
        let desktop = desktop(false);
        desktop.notifications.show(NotificationRequest {
            body: "a\0b".into(),
            ..request("dm:1", "o\0ne")
        });
        assert_eq!(expect(&desktop.events), shown("dm:1"));
        match expect(&desktop.calls) {
            Call::Notify { title, body, .. } => {
                assert_eq!((title.as_str(), body.as_str()), ("one", "ab"));
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(replaced_id(&desktop.show("dm:2", "next")), 0);
    }

    #[test]
    fn markup_in_a_body_is_escaped_only_for_a_service_that_reads_it() {
        for (markup, wanted) in [
            (true, "&lt;a href=\"x\"&gt;1 &amp; 2&lt;/a&gt;"),
            (false, "<a href=\"x\">1 & 2</a>"),
        ] {
            let desktop = desktop(markup);
            desktop.notifications.show(NotificationRequest {
                body: "<a href=\"x\">1 & 2</a>".into(),
                ..request("dm:1", "one")
            });
            match expect(&desktop.calls) {
                Call::Notify { body, .. } => assert_eq!(body, wanted),
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn without_a_service_nothing_is_shown_until_one_comes() {
        let bus = PrivateBus::start();
        let (notifications, events) = start(&bus);
        assert_eq!(expect(&events), NotificationEvent::Available(false));
        notifications.show(request("dm:1", "one"));
        assert_eq!(
            expect(&events),
            not_shown("dm:1".into(), NotShown::Unavailable)
        );
        let (_server, calls) = play_server(&bus, false);
        assert_eq!(expect(&events), NotificationEvent::Available(true));
        notifications.show(request("dm:1", "one"));
        assert_eq!(expect(&events), shown("dm:1"));
        assert_eq!(replaced_id(&expect(&calls)), 0);
    }

    const STARTED: &str = "PYLON_HOST_TEST_STARTED_SERVICE";

    /// A service that D-Bus starts.
    struct StartedServer(Vec<String>);

    #[interface(name = "org.freedesktop.Notifications")]
    impl StartedServer {
        #[allow(clippy::too_many_arguments)]
        fn notify(
            &mut self,
            _app_name: String,
            _replaces: u32,
            _icon: String,
            title: String,
            _body: String,
            _actions: Vec<String>,
            _hints: HashMap<String, OwnedVariant>,
            _expires: i32,
        ) -> u32 {
            self.0.push(title);
            41
        }

        fn get_capabilities(&self) -> Vec<String> {
            Vec::new()
        }

        /// For the test: what was shown.
        fn titles(&self) -> Vec<String> {
            self.0.clone()
        }

        /// For the test: the user clicks.
        async fn click(&self, #[zbus(signal_emitter)] emitter: SignalEmitter<'_>) {
            emitter
                .emit(SERVICE, "ActionInvoked", &(41u32, "default"))
                .await
                .unwrap();
        }

        /// For the test: the service ends.
        fn end(&self) {
            std::process::exit(0);
        }
    }

    // Does nothing in a run of the tests: the private bus starts it in a process of its own.
    #[test]
    fn the_service_that_the_private_bus_starts() {
        if std::env::var_os(STARTED).is_none() {
            return;
        }
        zbus::block_on(async {
            let connection = zbus::connection::Builder::session()
                .serve_at(PATH, StartedServer(Vec::new()))
                .name(SERVICE)
                .build()
                .await
                .unwrap();
            connection.closed().await;
        });
    }

    #[test]
    fn a_service_that_is_started_on_demand_is_available_and_gets_the_first_notification() {
        let bus = PrivateBus::start_with_service(
            SERVICE,
            STARTED,
            "notifications::linux::tests::the_service_that_the_private_bus_starts",
        );
        let looking = bus.connect();
        let runs = || {
            let dbus = zbus::block_on(DBusProxy::new(&looking)).unwrap();
            let name = BusName::try_from(SERVICE).unwrap();
            zbus::block_on(dbus.name_has_owner(name)).unwrap()
        };
        let ask = |method: &'static str| {
            zbus::block_on(looking.call_method(Some(SERVICE), PATH, Some(SERVICE), method, &()))
        };
        let (notifications, events) = start(&bus);
        assert_eq!(expect(&events), NotificationEvent::Available(true));
        // Asking whether there is one did not start it.
        assert!(!runs());

        for title in ["first", "after it ended"] {
            notifications.show(request("dm:1", title));
            assert_eq!(expect(&events), shown("dm:1"));
            let titles: Vec<String> = ask("Titles").unwrap().body().deserialize().unwrap();
            assert_eq!(titles, [title]);
            // Its start, told only now, has not taken the notification away again.
            ask("Click").unwrap();
            assert!(matches!(
                expect(&events),
                NotificationEvent::Clicked { key, .. } if key == "dm:1"
            ));
            notifications.show(request("dm:2", "still there at its end"));
            assert_eq!(expect(&events), shown("dm:2"));
            let _ = ask("End");
            assert_eq!(
                expect(&events),
                NotificationEvent::Closed {
                    key: "dm:2".into(),
                    why: Closed::ByDesktop
                }
            );
        }
        // It can be started again, so it was available all along.
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn a_service_that_ends_takes_its_notifications_with_it() {
        let desktop = desktop(false);
        desktop.show("dm:1", "one");
        zbus::block_on(desktop.server.clone().close()).unwrap();
        assert_eq!(
            expect(&desktop.events),
            NotificationEvent::Closed {
                key: "dm:1".into(),
                why: Closed::ByDesktop
            }
        );
        assert_eq!(expect(&desktop.events), NotificationEvent::Available(false));
        let (_server, calls) = play_server(&desktop.bus, false);
        assert_eq!(expect(&desktop.events), NotificationEvent::Available(true));
        desktop.notifications.show(request("dm:1", "one"));
        // The old id means nothing to the new service.
        assert_eq!(replaced_id(&expect(&calls)), 0);
    }

    #[test]
    fn a_refused_notification_is_told_of_and_leaves_the_one_it_was_to_replace() {
        let desktop = desktop(false);
        desktop.show("dm:1", "one");
        desktop.notifications.show(request("dm:1", "refuse"));
        match expect(&desktop.events) {
            NotificationEvent::NotShown {
                key,
                why: NotShown::Failed(why),
            } => {
                assert_eq!(key, "dm:1");
                assert!(why.contains("no room"), "{why}");
            }
            other => panic!("{other:?}"),
        }
        desktop.notifications.close("dm:1");
        assert_eq!(expect(&desktop.calls), Call::Close(7));
    }

    #[test]
    fn those_still_shown_are_closed_with_the_program() {
        let desktop = desktop(false);
        desktop.show("dm:1", "one");
        desktop.show("dm:2", "two");
        drop(desktop.notifications);
        assert_eq!(expect(&desktop.calls), Call::Close(7));
        assert_eq!(expect(&desktop.calls), Call::Close(8));
    }

    #[test]
    fn a_system_without_a_bus_answers_not_available() {
        let (tx, events) = mpsc::channel();
        let tx = Mutex::new(tx);
        let missing = std::env::temp_dir().join("pylon-no-such-bus");
        let notifications = Notifications::start_on(
            Bus::Address(format!("unix:path={}", missing.display())),
            Arc::new(move |event| {
                let _ = tx.lock().unwrap().send(event);
            }),
        );
        assert_eq!(expect(&events), NotificationEvent::Available(false));
        notifications.show(request("dm:1", "one"));
        assert_eq!(
            expect(&events),
            not_shown("dm:1".into(), NotShown::Unavailable)
        );
    }
}
