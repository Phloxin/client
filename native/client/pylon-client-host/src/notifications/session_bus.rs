// What the desktop services that talk D-Bus have in common: which bus they connect to, and a
// thread of their own that takes commands and never makes the caller wait.

use std::{
    collections::VecDeque,
    future::{Future, poll_fn},
    sync::{Arc, Mutex, mpsc},
    task::{Poll, Waker},
    thread,
    time::Duration,
};

use futures_lite::{Stream, StreamExt};
use zbus::{
    Connection,
    fdo::{DBusProxy, NameOwnerChanged},
    names::BusName,
};

/// How long a service may take to answer before the call counts as failed.
const METHOD_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a dropped service may take to clear up (its popups, its count) while the program ends.
const GOODBYE: Duration = Duration::from_millis(500);

/// The bus a service talks on.
#[derive(Clone, Debug)]
pub(crate) enum Bus {
    Session,
    #[cfg(test)]
    Address(String),
}

impl Bus {
    pub(crate) fn builder(&self) -> zbus::connection::Builder<'static> {
        match self {
            Self::Session => zbus::connection::Builder::session(),
            #[cfg(test)]
            Self::Address(address) => zbus::connection::Builder::address(address.as_str()),
        }
        .method_timeout(METHOD_TIMEOUT)
    }

    /// The connection, or None (logged) on a system without a session bus.
    pub(crate) async fn connect(&self, who: &str) -> Option<Connection> {
        match self.builder().build().await {
            Ok(connection) => Some(connection),
            Err(err) => {
                tracing::info!(%err, who, "no session bus");
                None
            }
        }
    }
}

struct Queue<C> {
    waiting: VecDeque<C>,
    closed: bool,
    waker: Option<Waker>,
}

/// The receiving end of a service's commands, for its thread.
pub(crate) struct Commands<C>(Arc<Mutex<Queue<C>>>);

impl<C> Commands<C> {
    /// The next command, or None once the service's handle is gone and all commands are taken.
    /// Nothing is lost when the future is dropped before it is ready.
    pub(crate) async fn next(&self) -> Option<C> {
        poll_fn(|cx| {
            let mut queue = self.0.lock().unwrap();
            if let Some(command) = queue.waiting.pop_front() {
                return Poll::Ready(Some(command));
            }
            if queue.closed {
                return Poll::Ready(None);
            }
            queue.waker = Some(cx.waker().clone());
            Poll::Pending
        })
        .await
    }
}

/// A desktop service on a thread of its own. Dropping it lets the thread take the commands that
/// wait and end, for which the caller waits half a second at most.
pub(crate) struct Service<C> {
    queue: Arc<Mutex<Queue<C>>>,
    ended: mpsc::Receiver<()>,
}

impl<C: Send + 'static> Service<C> {
    pub(crate) fn spawn<F, Run>(name: &str, run: F) -> Self
    where
        F: FnOnce(Commands<C>) -> Run + Send + 'static,
        Run: Future<Output = ()>,
    {
        let queue = Arc::new(Mutex::new(Queue {
            waiting: VecDeque::new(),
            closed: false,
            waker: None,
        }));
        let commands = Commands(Arc::clone(&queue));
        let (alive, ended) = mpsc::channel::<()>();
        let spawned = thread::Builder::new().name(name.into()).spawn(move || {
            let _alive = alive;
            zbus::block_on(run(commands));
        });
        if let Err(err) = spawned {
            tracing::warn!(%err, name, "no thread for a desktop service");
        }
        Self { queue, ended }
    }

    pub(crate) fn send(&self, command: C) {
        let mut queue = self.queue.lock().unwrap();
        queue.waiting.push_back(command);
        if let Some(waker) = queue.waker.take() {
            drop(queue);
            waker.wake();
        }
    }
}

impl<C> Drop for Service<C> {
    fn drop(&mut self) {
        let waker = {
            let mut queue = self.queue.lock().unwrap();
            queue.closed = true;
            queue.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
        let _ = self.ended.recv_timeout(GOODBYE);
    }
}

/// The comings and goings of one name on the bus, asked for before its present owner so that no
/// change falls between the two.
pub(crate) struct NameWatch {
    changes: std::pin::Pin<Box<dyn Stream<Item = NameOwnerChanged>>>,
}

impl NameWatch {
    /// The watch, and whether the name has an owner now.
    pub(crate) async fn start(
        connection: &Connection,
        name: &'static str,
    ) -> zbus::Result<(Self, bool)> {
        let dbus = DBusProxy::new(connection).await?;
        let changes = Box::pin(
            dbus.receive_name_owner_changed_with_args(&[(0, name)])
                .await?,
        );
        let owned = has_owner(&dbus, name).await?;
        Ok((Self { changes }, owned))
    }

    /// Whether the name has an owner after its next change. None when the bus is gone.
    pub(crate) async fn next(&mut self) -> Option<bool> {
        let change = self.changes.next().await?;
        Some(change.args().is_ok_and(|args| args.new_owner().is_some()))
    }
}

pub(crate) async fn has_owner(dbus: &DBusProxy<'_>, name: &'static str) -> zbus::Result<bool> {
    let name = BusName::try_from(name)?;
    Ok(dbus.name_has_owner(name).await?)
}
