//! What the helper says to the client, from any thread and without waiting: one thread writes it.

use std::{
    sync::{Mutex, mpsc},
    thread::JoinHandle,
};

use pylon_web_ipc::{Sender, ToHost};

type Said = (ToHost, Vec<u8>);

struct Link {
    say: mpsc::Sender<Said>,
    writing: JoinHandle<()>,
}

static LINK: Mutex<Option<Link>> = Mutex::new(None);
/// What was said before the link was there.
static EARLY: Mutex<Vec<Said>> = Mutex::new(Vec::new());

pub fn start(mut to_host: Sender) {
    let (say, said) = mpsc::channel::<Said>();
    let writing = std::thread::spawn(move || {
        for (message, bytes) in said {
            // Only the end of the client ends the channel, and the thread that reads sees that too.
            if to_host.send(&message, &bytes, None).is_err() {
                return;
            }
        }
    });
    let mut link = LINK.lock().unwrap();
    for said in EARLY.lock().unwrap().drain(..) {
        let _ = say.send(said);
    }
    *link = Some(Link { say, writing });
}

pub fn say(message: ToHost) {
    say_with(message, Vec::new());
}

pub fn say_with(message: ToHost, bytes: Vec<u8>) {
    match &*LINK.lock().unwrap() {
        Some(link) => {
            let _ = link.say.send((message, bytes));
        }
        None => EARLY.lock().unwrap().push((message, bytes)),
    }
}

/// Waits until everything said has been written, and closes the client's receiving end.
pub fn finish() {
    let link = LINK.lock().unwrap().take();
    if let Some(Link { say, writing }) = link {
        drop(say);
        let _ = writing.join();
    }
}
