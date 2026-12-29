//! The calls to views in progress, in every room, so that whoever detaches a view can wait for the
//! one it is in.

use std::{
    sync::{Condvar, Mutex, MutexGuard, PoisonError},
    thread::{self, ThreadId},
};

use pylon_activities_api::ViewId;

/// A room, by an address nothing else has while the room is in use.
pub(crate) type RoomKey = usize;

/// A view of a room, or with None any view of it.
#[derive(Clone, Copy)]
struct Whom(RoomKey, Option<ViewId>);

struct Calls {
    /// Each with the thread it is on. A room has one at a time.
    running: Vec<(RoomKey, ViewId, ThreadId)>,
    /// The threads that wait for a call to end, and whose.
    waiting: Vec<(ThreadId, Whom)>,
}

static CALLS: Mutex<Calls> = Mutex::new(Calls {
    running: Vec::new(),
    waiting: Vec::new(),
});
static ENDED: Condvar = Condvar::new();

fn lock() -> MutexGuard<'static, Calls> {
    CALLS.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Calls {
    /// The thread of the call to `whom`, if there is one.
    fn thread_calling(&self, whom: Whom) -> Option<ThreadId> {
        let Whom(room, view) = whom;
        let mut running = self.running.iter();
        running
            .find(|(in_room, called, _)| *in_room == room && view.is_none_or(|v| v == *called))
            .map(|(_, _, thread)| *thread)
    }

    /// Whether `me` can wait for the call to `whom`: there is one, and it does not itself need
    /// `me` to go on, by being on this thread or by waiting for a call that is.
    fn can_wait(&self, me: ThreadId, whom: Whom) -> bool {
        let mut next = self.thread_calling(whom);
        if next.is_none() {
            return false;
        }
        while let Some(thread) = next {
            if thread == me {
                return false;
            }
            let waits = self.waiting.iter().find(|(waiting, _)| *waiting == thread);
            next = waits.and_then(|(_, whom)| self.thread_calling(*whom));
        }
        true
    }
}

/// A call to a view, from before it is made until this is dropped.
pub(crate) struct ViewCall(RoomKey);

impl ViewCall {
    pub(crate) fn begin(room: RoomKey, view: ViewId) -> Self {
        lock().running.push((room, view, thread::current().id()));
        Self(room)
    }
}

impl Drop for ViewCall {
    fn drop(&mut self) {
        let mut calls = lock();
        calls.running.retain(|(room, ..)| *room != self.0);
        if !calls.waiting.is_empty() {
            ENDED.notify_all();
        }
    }
}

/// Waits until `view`, or with None every view of the room, is in no call. Returns at once when
/// that call cannot end before this does: one this thread is in, or one that waits, in here, for a
/// call this thread is in.
pub(crate) fn wait_for_call(room: RoomKey, view: Option<ViewId>) {
    let me = thread::current().id();
    let whom = Whom(room, view);
    let mut calls = lock();
    if !calls.can_wait(me, whom) {
        return;
    }
    calls.waiting.push((me, whom));
    while calls.can_wait(me, whom) {
        calls = ENDED.wait(calls).unwrap_or_else(PoisonError::into_inner);
    }
    calls.waiting.retain(|(thread, _)| *thread != me);
}
