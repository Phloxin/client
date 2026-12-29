//! Real videos from YouTube. Only by hand, with `PYLON_WEB_YOUTUBE` set and one test at a time: they
//! need the network, and nothing here is ours. Each takes less than half a minute.

mod common;

use std::time::{Duration, Instant, SystemTime};

use common::{Engine, Opened, engine};
use pylon_activities_api::{StateFrame, StateKind};
use pylon_activities_bundles::{BridgeClient, PlayerChoice, UiMessage, theme_vars};
use pylon_voice_audio::program::program;
use pylon_web_host::{
    Page, PageEvent, PageMessage, ShellMessage, SurfaceEvent, SurfaceSpec, VideoState,
};
use serde_json::{Value, json};

/// Big Buck Bunny, which its makers let anyone show.
const VIDEO: &str = "aqz-KE-bpKQ";

fn wanted() -> Option<Engine> {
    if std::env::var_os("PYLON_WEB_YOUTUBE").is_none() {
        common::skipped("PYLON_WEB_YOUTUBE is not set, so no video was played from YouTube");
        return None;
    }
    engine()
}

/// Opens it with somewhere for its sound, and gives what tells how loud that is.
fn open(engine: &Engine, page: Page) -> (Opened, impl FnMut() -> f32) {
    let (feed, mut tap) = program();
    let mut spec = SurfaceSpec::new(page, 1280, 720, 1.0);
    spec.sound = Some(feed);
    let opened = engine.open(spec);
    // As an output device does: what is due by now.
    let mut pulled = Instant::now();
    let loudest = move || {
        let mut most = 0f32;
        while pulled < Instant::now() {
            pulled += Duration::from_millis(10);
            let mut out = [0f32; 960];
            tap.mix_into(&mut out);
            most = out.iter().fold(most, |most, sample| most.max(sample.abs()));
        }
        most
    };
    (opened, loudest)
}

struct Seen {
    pictures: u64,
    loudest: f32,
    events: Vec<(Duration, PageEvent)>,
}

fn watch(
    page: &mut Opened,
    loudest: &mut impl FnMut() -> f32,
    length: Duration,
    name: &str,
) -> Seen {
    let began = Instant::now();
    let mut seen = Seen {
        pictures: 0,
        loudest: 0.0,
        events: Vec::new(),
    };
    let mut last = None;
    while began.elapsed() < length {
        if let Some(frame) = page.surface.take_frame() {
            seen.pictures += 1;
            last = Some(frame);
        }
        seen.loudest = seen.loudest.max(loudest());
        for event in page.told() {
            if let SurfaceEvent::Page(event) = event {
                eprintln!("{:6.2} {event:?}", began.elapsed().as_secs_f32());
                seen.events.push((began.elapsed(), event));
            }
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    if let (Some(folder), Some(last)) = (std::env::var_os("PYLON_WEB_PICTURES"), last) {
        common::save(&last, &std::path::Path::new(&folder).join(name));
    }
    eprintln!(
        "{} pictures, loudest {:.2}, {:?}",
        seen.pictures,
        seen.loudest,
        page.surface.figures()
    );
    seen
}

#[test]
fn a_chats_video_plays_with_sound_and_no_click() {
    let Some(engine) = wanted() else { return };
    let video_id = VIDEO.to_owned();
    let (mut page, mut loudest) = open(&engine, Page::YouTube { video_id });
    let seen = watch(&mut page, &mut loudest, Duration::from_secs(20), "chat");
    let playing = PageEvent::Shell(ShellMessage::State {
        state: VideoState::Playing,
    });
    assert!(seen.events.iter().any(|(_, event)| *event == playing));
    assert!(seen.loudest > 0.01 && seen.pictures > 200);
}

#[test]
fn a_video_that_is_not_there_gives_its_number() {
    let Some(engine) = wanted() else { return };
    let video_id = "aaaaaaaaaaa".to_owned();
    let (mut page, mut loudest) = open(&engine, Page::YouTube { video_id });
    let seen = watch(&mut page, &mut loudest, Duration::from_secs(8), "none");
    let is_error = |event: &PageEvent| {
        matches!(
            event,
            PageEvent::Shell(ShellMessage::Error { code: Some(_) })
        )
    };
    assert!(seen.events.iter().any(|(_, event)| is_error(event)));
}

#[test]
fn a_room_that_watches_plays_with_sound() {
    let Some(engine) = wanted() else { return };
    let theme = theme_vars(|name| {
        if name.starts_with("--color") {
            "#234"
        } else {
            "sans-serif"
        }
        .to_owned()
    });
    let page = Page::Activity {
        activity_id: "watch_together".to_owned(),
        theme: theme.clone(),
        player: PlayerChoice::default(),
    };
    let (mut page, mut loudest) = open(&engine, page);
    page.wait("ready", common::SOON, |event| {
        (*event == SurfaceEvent::Page(PageEvent::Bundle(UiMessage::Ready))).then_some(())
    });
    let id = |id: &str| serde_json::from_value(json!(id)).unwrap();
    let client = |of: &str, name: &str| BridgeClient {
        id: id(of),
        name: name.to_owned(),
        avatar: None,
    };
    let clients = [client("1", "Ada"), client("2", "Grace")];
    let rooms: Value = serde_json::from_str(include_str!("rooms.json")).unwrap();
    let mut room = rooms["watch_together_playing"].clone();
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap();
    room["current"]["at_ms"] = json!(now.as_millis() as u64);
    room["current"]["position_ms"] = json!(30_000);
    room["current"]["entry"]["video_id"] = json!(VIDEO);
    page.surface.post(PageMessage::Init {
        you: &id("2"),
        creator: Some(&id("1")),
        clients: &clients,
        clock_offset_ms: 0,
    });
    page.surface.post(PageMessage::Theme(&theme));
    page.surface.post(PageMessage::State(&StateFrame {
        kind: StateKind::Snapshot,
        generation: 1,
        payload: serde_json::to_vec(&room).unwrap().into(),
    }));
    page.surface.post(PageMessage::Connection { joined: true });
    let seen = watch(&mut page, &mut loudest, Duration::from_secs(20), "room");
    let audible = PageEvent::Shell(ShellMessage::Audible { on: true });
    assert!(seen.events.iter().any(|(_, event)| *event == audible));
    assert!(seen.loudest > 0.01 && seen.pictures > 200);
}

/// A video's frame, and beside it a frame as a bundle's, which speaks to it for three seconds before
/// the page does. What the page has then heard of the video, what the bundle has, and what the video
/// does after the bundle has said pause once more.
fn bundle_first(engine: &Engine, more: &str) -> Value {
    // The bundle's frame does what it is told, from its own origin, which is none.
    let bundle = "<script>let heard = 0, state = null; onmessage = (e) => { if (e.source === parent) {\
          for (const m of e.data) parent.frames[0].postMessage(m, '*') } else {\
          heard++; state = JSON.parse(e.data).info?.playerState ?? state }\
          parent.postMessage({ heard, state }, '*') }</script>";
    let body = format!(
        r#"<iframe id=v allow="autoplay; encrypted-media" style="width:640px;height:360px"></iframe>
           <iframe id=b sandbox="allow-scripts" srcdoc="{bundle}"></iframe>"#
    );
    let script = "const O = 'https://www.youtube-nocookie.com';
        const command = (func, args = []) => JSON.stringify({ event: 'command', func, args, id: 1, channel: 'widget' });
        const listening = JSON.stringify({ event: 'listening', id: 1, channel: 'widget' });
        const load = command('loadVideoById', [{ videoId: '__VIDEO__', startSeconds: 30 }]);
        const page = (m) => v.contentWindow.postMessage(m, O), bundle = (...m) => b.contentWindow.postMessage(m, '*');
        const wait = (ms) => new Promise((done) => setTimeout(done, ms));
        let bundleHeard = 0, bundleState = null, state = null;
        addEventListener('message', (e) => { if (e.source === b.contentWindow) { bundleHeard = e.data.heard; bundleState = e.data.state; return }
          if (e.source === v.contentWindow) state = JSON.parse(e.data).info?.playerState ?? state });
        v.onload = async () => {
          for (let i = 0; i < 12; i++) { bundle(listening, load); await wait(250) }
          const bundleAlone = [bundleHeard, bundleState];
          for (let i = 0; i < 12; i++) { page(listening); await wait(250) }
          page(load); await wait(3000); const afterPage = state;
          bundle(command('pauseVideo')); await wait(1500);
          say({ result: { bundleAlone, afterPage, afterBundle: [state, bundleState] } });
        };
        v.src = O + '/embed/__VIDEO__?enablejsapi=1&controls=0&disablekb=1&fs=0&rel=0&iv_load_policy=3&playsinline=1__MORE__'";
    let script = script.replace("__VIDEO__", VIDEO).replace("__MORE__", more);
    let page = Page::Document(common::document(&body, &script));
    let (mut page, _) = open(engine, page);
    let result = page.wait("the result", Duration::from_secs(25), |event| {
        let SurfaceEvent::Page(PageEvent::Document { json, .. }) = event else {
            return None;
        };
        let said: Value = serde_json::from_str(json).unwrap();
        said.get("result").cloned()
    });
    eprintln!("with {more:?}: {result}");
    result
}

/// Why the address of an embed has to say whose it is.
#[test]
fn an_embed_belongs_to_whoever_speaks_to_it_first() {
    let Some(engine) = wanted() else { return };
    let result = bundle_first(&engine, "");
    // The page hears nothing of its own video, and the bundle plays and pauses it.
    // It plays, or is still loading: the bundle asked for it again and again.
    assert!(
        [json!(1), json!(3)].contains(&result["bundleAlone"][1]),
        "{result}"
    );
    assert_eq!(result["afterPage"], Value::Null);
    assert_eq!(result["afterBundle"], json!([null, 2]));
}

#[test]
fn an_embed_that_is_told_its_page_hears_no_one_else() {
    let Some(engine) = wanted() else { return };
    let result = bundle_first(&engine, "&origin=https%3A%2F%2Fshell.invalid");
    assert_eq!(
        result,
        json!({ "bundleAlone": [0, null], "afterPage": 1, "afterBundle": [1, null] })
    );
}
