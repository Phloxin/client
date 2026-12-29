//! A stand-in for the helper that needs no browser engine: it speaks the same way on the channel,
//! draws one plain picture for every size it is given, sends back what it is posted, and goes wrong
//! as `PYLON_FAKE` says.

use std::collections::BTreeMap;

use pylon_web_ipc::{
    ChildEnd, PROTOCOL, Packet, Refusal, SandboxReport, Sender, SurfaceId, ToHelper, ToHost, View,
    clock,
    pictures::{Drawn, PIXEL, PictureWriter},
};

fn paint(
    to_host: &mut Sender,
    surface: SurfaceId,
    pictures: &mut PictureWriter,
    view: View,
    generation: u32,
) {
    let (width, height) = view.picture();
    let pixels = vec![generation as u8; width as usize * height as usize * PIXEL];
    let drawn = Drawn {
        pixels: &pixels,
        width,
        height,
        over: None,
    };
    if let Some(mut picture) = pictures.write(drawn, generation) {
        picture.painted_us = clock::now_us();
        let painted = ToHost::Painted { surface, picture };
        to_host.send(&painted, &[], None).unwrap();
    }
}

fn main() {
    let wrong = std::env::var("PYLON_FAKE").unwrap_or_default();
    let wrong = wrong.as_str();
    let argument = std::env::args().find_map(|argument| {
        let channel = argument.strip_prefix("--pylon-channel=")?;
        Some(channel.to_owned())
    });
    // SAFETY: the handles this was started with, used here only.
    let channel = unsafe { ChildEnd::inherited(&argument.expect("a channel")) }.unwrap();
    let (mut to_host, mut from_host) = channel.connect();
    let hello = ToHost::Hello {
        protocol: if wrong == "version" {
            PROTOCOL + 1
        } else {
            PROTOCOL
        },
        engine: "none".to_owned(),
    };
    to_host.send(&hello, &[], None).unwrap();
    if wrong == "namespaces" {
        let why = Refusal::NoUserNamespaces;
        to_host
            .send(&ToHost::CannotStart { why }, &[], None)
            .unwrap();
        std::process::exit(3);
    }
    if wrong == "starting" {
        // Stays in `Starting` (never sends `Ready`) and exits promptly on Shutdown or channel EOF.
        while let Ok(Some(packet)) = from_host.receive::<ToHelper>() {
            if matches!(packet.message, ToHelper::Shutdown) {
                break;
            }
        }
        return;
    }
    to_host.send(&ToHost::Ready, &[], None).unwrap();

    let mut surfaces = BTreeMap::new();
    while let Ok(Some(packet)) = from_host.receive::<ToHelper>() {
        let Packet {
            message,
            bytes,
            memory,
        } = packet;
        match message {
            ToHelper::Open {
                surface,
                view,
                generation,
                ..
            } => {
                if wrong == "dies" {
                    std::process::exit(7);
                }
                let report = SandboxReport {
                    renderers_confined: wrong != "unconfined" && wrong != "empty-sandbox",
                    processes: if wrong == "empty-sandbox" {
                        Vec::new()
                    } else {
                        vec![("page".to_owned(), "fake".to_owned())]
                    },
                };
                let mut pictures = PictureWriter::new(memory.expect("memory for pictures"));
                if wrong != "unseen" {
                    to_host.send(&ToHost::Sandbox(report), &[], None).unwrap();
                }
                paint(&mut to_host, surface, &mut pictures, view, generation);
                if wrong == "page dies" {
                    let why = "it ended with code 1".to_owned();
                    let crashed = ToHost::Crashed { surface, why };
                    to_host.send(&crashed, &[], None).unwrap();
                }
                surfaces.insert(surface, pictures);
            }
            ToHelper::View {
                surface,
                view,
                generation,
            } => {
                if let Some(pictures) = surfaces.get_mut(&surface) {
                    if let Some(memory) = memory {
                        pictures.replace(memory);
                    }
                    paint(&mut to_host, surface, pictures, view, generation);
                }
            }
            ToHelper::Post { surface } => {
                to_host
                    .send(&ToHost::Posted { surface }, &bytes, None)
                    .unwrap();
            }
            ToHelper::Close { surface } => {
                surfaces.remove(&surface);
                to_host
                    .send(&ToHost::Closed { surface }, &[], None)
                    .unwrap();
            }
            ToHelper::Shutdown if wrong != "stays" => return,
            _ => {}
        }
    }
    if wrong == "stays" {
        loop {
            std::thread::park();
        }
    }
}
