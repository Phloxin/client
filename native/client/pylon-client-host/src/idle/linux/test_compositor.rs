// As much of a Wayland compositor as this crate's clients talk to, in the bytes of the protocol: it
// has the globals a test gives it, answers `sync`, and tells the test what else it was asked. It is
// on a socket of its own and has no screen.

use std::{
    io::{Read, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::PathBuf,
    sync::{
        atomic::{AtomicU32, Ordering},
        mpsc,
    },
    thread,
};

#[derive(Debug, PartialEq)]
pub(crate) enum Asked {
    Bound {
        interface: String,
        id: u32,
    },
    /// Any other request: its number in the interface, and its arguments as they were sent.
    Request {
        object: u32,
        request: u32,
        body: Vec<u8>,
    },
}

/// For one client.
pub(crate) struct Compositor {
    pub(crate) socket: PathBuf,
    pub(crate) asked: mpsc::Receiver<Asked>,
    /// The connection, for the events a test sends.
    pub(crate) stream: mpsc::Receiver<UnixStream>,
}

pub(crate) fn message(object: u32, event: u32, arguments: &[u8]) -> Vec<u8> {
    let size = (arguments.len() as u32 + 8) << 16 | event;
    [&object.to_ne_bytes(), &size.to_ne_bytes(), arguments].concat()
}

/// The `n`th 32 bits of a message's arguments.
pub(crate) fn word(body: &[u8], n: usize) -> u32 {
    u32::from_ne_bytes(body[4 * n..][..4].try_into().unwrap())
}

fn global(name: u32, interface: &str, version: u32) -> Vec<u8> {
    let mut text = interface.as_bytes().to_vec();
    text.push(0);
    let length = text.len() as u32;
    text.resize(text.len().next_multiple_of(4), 0);
    [
        &name.to_ne_bytes()[..],
        &length.to_ne_bytes(),
        &text,
        &version.to_ne_bytes(),
    ]
    .concat()
}

impl Compositor {
    /// `globals`: number, interface and version of each.
    pub(crate) fn start(globals: &'static [(u32, &'static str, u32)]) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(1);
        let socket = std::env::temp_dir().join(format!(
            "pylon-host-wayland-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_file(&socket);
        let listener = UnixListener::bind(&socket).unwrap();
        let file = socket.clone();
        let (asked_tx, asked) = mpsc::channel();
        let (stream_tx, stream) = mpsc::channel();
        thread::spawn(move || {
            let (client, _) = listener.accept().unwrap();
            // Its one client is here, so nobody needs the file any more.
            let _ = std::fs::remove_file(file);
            let _ = stream_tx.send(client.try_clone().unwrap());
            serve(client, globals, &asked_tx);
        });
        Self {
            socket,
            asked,
            stream,
        }
    }
}

fn serve(mut client: UnixStream, globals: &[(u32, &str, u32)], asked: &mpsc::Sender<Asked>) {
    let mut registries = Vec::new();
    let mut head = [0; 8];
    while client.read_exact(&mut head).is_ok() {
        let (object, size) = (word(&head, 0), word(&head, 1));
        let mut body = vec![0; (size >> 16) as usize - 8];
        client.read_exact(&mut body).unwrap();
        match (object, size & 0xffff) {
            (1, 0) => {
                // wl_display.sync: its callback is done, and its id free again.
                let done = message(word(&body, 0), 0, &0u32.to_ne_bytes());
                let freed = message(1, 1, &word(&body, 0).to_ne_bytes());
                client.write_all(&[done, freed].concat()).unwrap();
            }
            (1, 1) => {
                registries.push(word(&body, 0));
                for (name, interface, version) in globals {
                    let global = global(*name, interface, *version);
                    let event = message(word(&body, 0), 0, &global);
                    client.write_all(&event).unwrap();
                }
            }
            (object, 0) if registries.contains(&object) => {
                // wl_registry.bind: number, interface, version, new id.
                let length = word(&body, 1) as usize - 1;
                let _ = asked.send(Asked::Bound {
                    interface: String::from_utf8(body[8..8 + length].to_vec()).unwrap(),
                    id: word(&body, body.len() / 4 - 1),
                });
            }
            (object, request) => {
                let _ = asked.send(Asked::Request {
                    object,
                    request,
                    body,
                });
            }
        }
    }
}

impl Drop for Compositor {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.socket);
    }
}
