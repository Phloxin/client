//! The call core's place in a fixture: what the window changes in the settings comes back as the
//! core gives it, and people have their pictures. It makes no call and touches no device, file or
//! network; every other command goes nowhere.

use std::sync::{Arc, Mutex, PoisonError};

use pylon_call_api::{
    CallState, ClientCommand, ClientCore, ClientEvent, ClientInfo, Directory, EventSink,
    NativeSettings,
};
use pylon_client_state::ClientModel;

use super::{CLIENT_ME, figures, streams, world};

struct Held {
    settings: NativeSettings,
    call: CallState,
    directory: Directory,
}

pub struct FixtureCore {
    /// Whose volumes are changed.
    server: String,
    held: Mutex<Held>,
    /// While somebody looks at the figures of the call's streams.
    telling: Mutex<Option<figures::Telling>>,
    /// While other streams are watched by themselves.
    _watching: Option<figures::Telling>,
    events: EventSink,
}

impl FixtureCore {
    /// Goes on from what the fixture put into the model. Says again whose picture is which: a
    /// picture the model was given before the window was there has not been decoded.
    pub fn new(model: &ClientModel, events: EventSink) -> Self {
        for (client, info) in &model.core.directory.clients {
            if let Some(source) = &info.avatar {
                events(avatar(client.clone(), source.clone()));
            }
        }
        for channel in &model.core.directory.channels {
            if let Some(source) = &channel.icon {
                events(avatar(channel.id.clone(), source.clone()));
            }
        }
        Self {
            server: model.server_host().unwrap_or_default().to_owned(),
            held: Mutex::new(Held {
                settings: (*model.core.settings).clone(),
                call: model.core.call.clone(),
                directory: (*model.core.directory).clone(),
            }),
            telling: Mutex::default(),
            _watching: streams::watch_in_turn(model, &events),
            events,
        }
    }

    /// Changes what everybody sees of us in the lists: our name, our status.
    pub(super) fn change_us(&self, change: impl FnOnce(&mut ClientInfo)) {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(us) = held.directory.clients.get_mut(&CLIENT_ME.into()) else {
            return;
        };
        change(us);
        let directory = Arc::new(held.directory.clone());
        drop(held);
        (self.events)(ClientEvent::Directory(directory));
    }

    /// Changes the list of channels and people. Gives back what `change` does.
    pub(super) fn change_directory<R>(&self, change: impl FnOnce(&mut Directory) -> R) -> R {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        let result = change(&mut held.directory);
        let directory = Arc::new(held.directory.clone());
        drop(held);
        (self.events)(ClientEvent::Directory(directory));
        result
    }

    fn answer(&self, command: ClientCommand) -> Option<ClientEvent> {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        let Held { settings, call, .. } = &mut *held;
        match command {
            ClientCommand::SetAudio(audio) => settings.audio = audio,
            ClientCommand::SetVideo(video) => settings.video = video,
            ClientCommand::SetKeys(keys) => settings.keys = keys,
            ClientCommand::SetSounds(sounds) => settings.sounds = sounds,
            ClientCommand::SetInterface(interface) => settings.interface = interface,
            ClientCommand::SetChat(chat) => settings.chat = chat,
            ClientCommand::SetMotion(motion) => settings.motion = motion,
            ClientCommand::SetAppearance(appearance) => settings.appearance = appearance,
            ClientCommand::SetPlayer(player) => settings.player = player,
            ClientCommand::SetGeneral(general) => settings.general = general,
            ClientCommand::SetNotifications(rows) => settings.notifications = rows,
            ClientCommand::SetShortcuts(shortcuts) => settings.shortcuts = *shortcuts,
            ClientCommand::SetWindowBounds(bounds) => settings.window_bounds = bounds,
            ClientCommand::SetPeerAudio { client, level } => {
                settings.set_peer_audio(&self.server, client.as_str(), level.gain, level.muted);
            }
            ClientCommand::SetStreamAudio { client, level } => {
                settings.set_stream_audio(&self.server, client.as_str(), level.gain, level.muted);
            }
            ClientCommand::SetMuted(on) => {
                call.muted = on;
                return Some(ClientEvent::Call(call.clone()));
            }
            ClientCommand::SetDeafened(on) => {
                call.deafened = on;
                return Some(ClientEvent::Call(call.clone()));
            }
            ClientCommand::FetchAvatar { client, source } => return Some(avatar(client, source)),
            _ => return None,
        }
        settings.clamp();
        Some(ClientEvent::Settings(Arc::new(settings.clone())))
    }
}

impl ClientCore for FixtureCore {
    fn send(&self, command: ClientCommand) {
        if let ClientCommand::SetDebugStats(on) = command {
            let telling = on.then(|| figures::Telling::to(Arc::clone(&self.events)));
            *self.telling.lock().unwrap_or_else(PoisonError::into_inner) = telling;
            return;
        }
        if let Some(event) = self.answer(command) {
            (self.events)(event);
        }
    }
}

pub(super) fn avatar(client: pylon_call_api::ClientId, source: String) -> ClientEvent {
    let bytes = world::avatar(&source).map(Into::into);
    ClientEvent::Avatar {
        client,
        source,
        bytes,
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use pylon_call_api::{AudioLevel, MessageDisplay, SidebarSide};
    use pylon_client_state::Action;

    use super::*;
    use crate::fixture::{CLIENT_MIA, apply_fixture};

    /// A fixture's model and the core beside it, joined as the program joins them.
    struct Joined {
        model: ClientModel,
        core: FixtureCore,
        said: Arc<Mutex<Vec<ClientEvent>>>,
    }

    impl Joined {
        fn on(preset: &str) -> Self {
            let (now, unix_ms) = (Instant::now(), 1_700_000_000_000);
            let mut model = ClientModel::new_at(now, unix_ms);
            apply_fixture(&mut model, preset, now, unix_ms).unwrap();
            let said = Arc::new(Mutex::new(Vec::new()));
            let sink = Arc::clone(&said);
            let core = FixtureCore::new(
                &model,
                Arc::new(move |event| sink.lock().unwrap().push(event)),
            );
            Self { model, core, said }
        }

        /// What the core says, in the order it was said. How many there were is given back.
        fn hear(&mut self) -> usize {
            let said = std::mem::take(&mut *self.said.lock().unwrap());
            let count = said.len();
            for event in said {
                let _ = self.model.event(event, Instant::now());
            }
            count
        }

        fn act(&mut self, action: Action) -> usize {
            for command in self.model.act(action, Instant::now()).commands {
                self.core.send(command);
            }
            self.hear()
        }
    }

    #[test]
    fn a_changed_setting_comes_back_and_leaves_the_others() {
        let mut joined = Joined::on("settings-appearance");
        let mut chat = joined.model.core.settings.chat.clone();
        chat.sidebar_side = SidebarSide::Right;
        chat.message_display = MessageDisplay::Compact;
        assert_eq!(joined.act(Action::SetChat(chat.clone())), 1);
        let mut sounds = joined.model.core.settings.sounds.clone();
        sounds.volume = 0.25;
        joined.act(Action::SetSounds(sounds));
        let settings = &joined.model.core.settings;
        assert_eq!(settings.chat, chat);
        assert_eq!(settings.sounds.volume, 0.25);
        assert_eq!(settings.interface.server, "pylon.example:8443");
    }

    #[test]
    fn a_value_out_of_range_comes_back_in_range() {
        let mut joined = Joined::on("settings-notifications");
        let mut sounds = joined.model.core.settings.sounds.clone();
        sounds.volume = 40.0;
        joined.core.send(ClientCommand::SetSounds(sounds.clone()));
        joined.hear();
        sounds.clamp();
        assert_eq!(joined.model.core.settings.sounds, sounds);
        assert!(sounds.volume < 40.0);
    }

    #[test]
    fn volumes_and_mute_come_back() {
        let mut joined = Joined::on("in-call");
        let level = AudioLevel {
            gain: 0.5,
            muted: true,
        };
        joined.act(Action::SetPeerAudio {
            client: CLIENT_MIA.into(),
            level,
        });
        let settings = &joined.model.core.settings;
        let heard = settings.peer_audio("pylon.example:8443", "2");
        assert_eq!((heard.gain, heard.muted), (0.5, true));
        joined.act(Action::SetMuted(true));
        assert!(joined.model.core.call.muted);
    }

    #[test]
    fn it_says_the_pictures_of_the_people_a_preset_brings() {
        let mut joined = Joined::on("profile");
        assert_eq!(joined.hear(), 2);
        let bytes = joined
            .model
            .core
            .avatars
            .bytes_for_client(&CLIENT_MIA.into());
        assert!(pylon_ui::avatar::decode_avatar_image(bytes.unwrap()).is_some());
        assert_eq!(Joined::on("channels").hear(), 0);
    }
}
