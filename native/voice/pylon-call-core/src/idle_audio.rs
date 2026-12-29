// The audio outside a call: an output for cues, a microphone for the level meter and the
// microphone test, and the device lists.
//
// One `VoiceAudio` without a microphone is there all the time. It follows the device lists and
// opens the output only for a cue, and closes it `LINGER` after the last one has played, so that a
// client nobody is calling holds no device. The same goes for the sources that are not a call's: it
// is open while one runs, and for what one that has stopped left to be played. The meter and the test open a second one with the
// microphone, for as long as either is on; the test plays the processed microphone through it.
//
// All of it is on a thread of its own, so nothing here keeps its caller waiting while a device
// opens or stops. A call opens the same devices: this is stopped, and waited for, before one
// does, and started again after it.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, RecvTimeoutError, Sender, channel},
    },
    time::{Duration, Instant},
};

use pylon_call_api::Cue;
use pylon_voice_audio::{
    AudioConfig, AudioEvent, DeviceLists, Devices, Feeder, MicConfig, MicLevel, ProgramSignal,
    ProgramTap, VoiceAudio,
};
use tokio::sync::{
    mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel},
    oneshot,
};
use tracing::warn;

use crate::{
    audio::DeviceNotice,
    cues::CueClips,
    settings::{AudioSettings, CaptureSettings, capture_echo_reference},
};

/// How long the output stays open after the last cue has played: the next often follows soon, and
/// an output that is open plays it at once.
const LINGER: Duration = Duration::from_secs(5);
/// How often the microphone test's playback is looked after.
const TEST_TICK: Duration = Duration::from_millis(500);

/// What the audio outside a call tells.
#[derive(Debug, Clone)]
pub enum IdleEvent {
    /// The device lists, once at the start and on each change.
    Devices(DeviceLists),
    /// Every 40 ms while the level meter is on.
    Level(MicLevel),
    /// A device it uses opened, was lost or is on its way back, as a call tells it.
    Notice(DeviceNotice),
}

enum Command {
    Audio(Box<AudioSettings>),
    Meter(bool),
    Test(bool),
    Cue(Cue, f32),
    ProgramWake,
    Stop,
}

/// The audio outside a call. Dropping it stops it without waiting; `stop` waits.
pub struct IdleAudio {
    commands: Sender<Command>,
    /// Closed once every device has been let go of, returning any installed `ProgramTap`.
    done: oneshot::Receiver<Option<ProgramTap>>,
}

impl IdleAudio {
    /// Starts following the device lists. No device is opened.
    pub fn start(
        audio: &AudioSettings,
        clips: CueClips,
    ) -> Result<(IdleAudio, UnboundedReceiver<IdleEvent>), String> {
        Self::start_on(Devices::Os, audio, clips)
    }

    /// `start` on the OS's devices or on the made-up ones, for tests.
    pub fn start_on(
        devices: Devices,
        audio: &AudioSettings,
        clips: CueClips,
    ) -> Result<(IdleAudio, UnboundedReceiver<IdleEvent>), String> {
        let mut program = None;
        Self::start_on_with_program(devices, audio, clips, &mut program)
    }

    /// `start_on`, taking ownership of `program` only once the idle audio thread starts cleanly so
    /// the caller keeps the tap on failure.
    pub fn start_on_with_program(
        devices: Devices,
        audio: &AudioSettings,
        clips: CueClips,
        program: &mut Option<ProgramTap>,
    ) -> Result<(IdleAudio, UnboundedReceiver<IdleEvent>), String> {
        let (events, told) = unbounded_channel();
        let (commands, asked) = channel();
        let (ended, done) = oneshot::channel();
        // The thread first, and then what it runs: one that cannot be had would keep the tap.
        let (hand, handed) = channel::<Idle>();
        std::thread::Builder::new()
            .name("pylon idle audio".into())
            .spawn(move || {
                let Ok(mut idle) = handed.recv() else { return };
                run(&mut idle, &asked);
                let tap = idle.stop_and_take_program();
                let _ = ended.send(tap);
            })
            .map_err(|error| format!("no thread for the audio outside a call: {error}"))?;
        let idle = Idle::new(devices, audio.clone(), clips, events, program, &commands)?;
        let _ = hand.send(idle);
        Ok((IdleAudio { commands, done }, told))
    }

    fn send(&self, command: Command) {
        let _ = self.commands.send(command);
    }

    /// The audio section of the settings: what differs is applied, to what is open too.
    pub fn set_audio(&self, audio: &AudioSettings) {
        self.send(Command::Audio(Box::new(audio.clone())));
    }

    /// `IdleEvent::Level` while on, from a microphone opened for it.
    pub fn set_level_meter(&self, on: bool) {
        self.send(Command::Meter(on));
    }

    /// The processed microphone played back to its user while on, under the output volume.
    pub fn set_mic_test(&self, on: bool) {
        self.send(Command::Test(on));
    }

    /// Plays the cue at `gain` (0 to 1, the volume of the call sounds) on the chosen output, which is
    /// opened for it. An output that takes longer than 2 s to open plays it no more.
    pub fn play_cue(&self, cue: Cue, gain: f32) {
        self.send(Command::Cue(cue, gain));
    }

    /// Stops everything, what plays fading out first, returns once every device open has been
    /// let go of, and hands back any installed `ProgramTap`. A device the OS is still opening then
    /// is let go of on a thread of its own as soon as the OS answers.
    pub async fn stop(self) -> Option<ProgramTap> {
        self.send(Command::Stop);
        self.done.await.ok().flatten()
    }
}

/// Acts on each command as it comes and on each instant as it falls due, until told to stop or
/// nobody can tell any more. The devices are stopped here, as `idle` goes.
fn run(idle: &mut Idle, commands: &Receiver<Command>) {
    loop {
        let command = match idle.due(Instant::now()) {
            Some(at) => commands.recv_timeout(at.saturating_duration_since(Instant::now())),
            None => commands.recv().map_err(RecvTimeoutError::from),
        };
        match command {
            Ok(Command::Stop) | Err(RecvTimeoutError::Disconnected) => return,
            Ok(command) => idle.on(command, Instant::now()),
            Err(RecvTimeoutError::Timeout) => {}
        }
        idle.tick(Instant::now());
    }
}

/// Devices, and the playback's network end, which nothing is fed into.
struct Opened {
    audio: VoiceAudio,
    feeder: Feeder,
}

struct Idle {
    devices: Devices,
    settings: AudioSettings,
    clips: CueClips,
    events: UnboundedSender<IdleEvent>,
    /// The device lists and the cues' output.
    base: Opened,
    /// The microphone, and the output its test plays on, while the meter or the test is on.
    mic: Option<Opened>,
    /// Read by the thread that passes the levels on.
    meter: Arc<AtomicBool>,
    test: bool,
    /// When the cues' or program's output is closed.
    close_at: Option<Instant>,
    /// Signal handle for observing whether any program source wants the output open.
    program: Option<ProgramSignal>,
    program_running: bool,
}

impl Idle {
    fn new(
        devices: Devices,
        settings: AudioSettings,
        clips: CueClips,
        events: UnboundedSender<IdleEvent>,
        program: &mut Option<ProgramTap>,
        wake_tx: &Sender<Command>,
    ) -> Result<Idle, String> {
        let meter = Arc::new(AtomicBool::new(false));
        let config = AudioConfig {
            output: settings.output_device_parsed(),
            volume: settings.master_volume,
            ..AudioConfig::default()
        };
        let base = open(devices, config, true, &events, &meter)?;
        base.audio.follow_devices();
        let signal = program.take().map(|tap| {
            let signal = tap.signal();
            let wake_tx = wake_tx.clone();
            signal.set_wake(Some(Arc::new(move || {
                let _ = wake_tx.send(Command::ProgramWake);
            })));
            base.audio.set_program(tap);
            signal
        });
        let mut idle = Idle {
            devices,
            settings,
            clips,
            events,
            base,
            mic: None,
            meter,
            test: false,
            close_at: None,
            program: signal,
            program_running: false,
        };
        idle.follow_program(Instant::now());
        Ok(idle)
    }

    fn follow_program(&mut self, now: Instant) {
        let Some(program) = &self.program else { return };
        let running = program.is_running();
        // Started and stopped again before this was looked at: played like a cue, now or not at all.
        let unfinished = !running && program.is_unfinished();
        if running == self.program_running && !unfinished {
            return;
        }
        self.program_running = running;
        if running || unfinished {
            self.base.audio.open_output();
        }
        if running {
            self.close_at = None;
        } else {
            self.close_at = self.close_at.max(Some(now + LINGER));
        }
    }

    fn stop_and_take_program(&mut self) -> Option<ProgramTap> {
        if let Some(signal) = &self.program {
            signal.clear_wake();
        }
        self.mic = None;
        self.base.audio.stop();
        self.base.audio.take_program()
    }

    fn on(&mut self, command: Command, now: Instant) {
        match command {
            Command::Audio(settings) => self.set_audio(*settings),
            Command::Meter(on) => {
                self.meter.store(on, Ordering::Release);
                self.follow_mic();
            }
            Command::Test(on) => {
                self.test = on;
                self.follow_mic();
            }
            Command::Cue(cue, gain) => {
                let clip = self.clips.get(cue);
                let length = Duration::from_secs_f64(clip.len() as f64 / 48_000.0);
                self.base.audio.play_cue(clip, gain);
                self.base.audio.open_output();
                self.close_at = self.close_at.max(Some(now + length + LINGER));
            }
            Command::ProgramWake => self.follow_program(now),
            Command::Stop => {}
        }
    }

    /// The next instant `tick` has something to do.
    fn due(&self, now: Instant) -> Option<Instant> {
        let test = self.test.then(|| now + TEST_TICK);
        let close = (!self.program_running).then_some(self.close_at).flatten();
        [close, test].into_iter().flatten().min()
    }

    fn tick(&mut self, now: Instant) {
        if !self.program_running && self.close_at.is_some_and(|at| at <= now) {
            self.close_at = None;
            self.base.audio.close_output();
        }
        if let Some(mic) = &mut self.mic {
            // Its output takes a volume set while it was opening only once it is asked again.
            mic.feeder.collect();
        }
    }

    /// Opens the microphone, or lets it go, as the meter and the test want it.
    fn follow_mic(&mut self) {
        if !self.test && !self.meter.load(Ordering::Acquire) {
            // Stopped as it is dropped.
            self.mic = None;
            return;
        }
        if self.mic.is_none() {
            let config = AudioConfig {
                input: Some(MicConfig {
                    device: self.settings.input_device_parsed(),
                    settings: self.settings.to_capture_settings(),
                    reference: capture_echo_reference(self.settings.echo_reference),
                    muted: false,
                }),
                output: self.settings.output_device_parsed(),
                volume: self.settings.master_volume,
                ..AudioConfig::default()
            };
            match open(self.devices, config, false, &self.events, &self.meter) {
                Ok(opened) => self.mic = Some(opened),
                Err(error) => warn!("the microphone outside a call: {error}"),
            }
        }
        if let Some(mic) = &self.mic {
            mic.audio.set_monitor(self.test);
            if !self.test {
                mic.audio.close_output();
            }
        }
    }

    fn set_audio(&mut self, settings: AudioSettings) {
        let before = std::mem::replace(&mut self.settings, settings);
        let now = &self.settings;
        if now.output_device != before.output_device {
            for opened in [Some(&self.base), self.mic.as_ref()].into_iter().flatten() {
                opened.audio.set_output_device(now.output_device_parsed());
            }
        }
        let Some(mic) = &mut self.mic else { return };
        if now.input_device != before.input_device {
            mic.audio.set_input_device(now.input_device_parsed());
        }
        let capture = now.to_capture_settings();
        if capture != before.to_capture_settings() {
            mic.audio.set_settings(capture);
        }
        if now.echo_reference != before.echo_reference {
            mic.audio
                .set_echo_reference(capture_echo_reference(now.echo_reference));
        }
        if now.master_volume != before.master_volume {
            mic.feeder.set_master(now.master_volume);
        }
    }
}

/// Opens in the background, and passes on what the devices tell on a thread that ends with them:
/// the device lists with `lists`, the levels while `meter` is on.
fn open(
    devices: Devices,
    config: AudioConfig,
    lists: bool,
    events: &UnboundedSender<IdleEvent>,
    meter: &Arc<AtomicBool>,
) -> Result<Opened, String> {
    let (audio, feeder, told) = VoiceAudio::open_in_background(config, devices)?;
    let (events, meter) = (events.clone(), meter.clone());
    std::thread::Builder::new()
        .name("pylon idle audio events".into())
        .spawn(move || {
            while let Ok(event) = told.recv() {
                let event = match event {
                    AudioEvent::MicLevel(level) if meter.load(Ordering::Acquire) => {
                        IdleEvent::Level(level)
                    }
                    AudioEvent::DeviceList(list) if lists => {
                        IdleEvent::Devices(DeviceLists::from(&list))
                    }
                    other => match notice(other) {
                        Some(notice) => IdleEvent::Notice(notice),
                        None => continue,
                    },
                };
                if events.send(event).is_err() {
                    return;
                }
            }
        })
        .map_err(|error| format!("no thread for what the devices tell: {error}"))?;
    Ok(Opened { audio, feeder })
}

fn notice(event: AudioEvent) -> Option<DeviceNotice> {
    Some(match event {
        AudioEvent::Device {
            way,
            state,
            id,
            name,
            ..
        } => DeviceNotice::DeviceState {
            way,
            state,
            id,
            name,
        },
        AudioEvent::Reopen(note) => DeviceNotice::Reopen(note),
        AudioEvent::Stream { way, event, name } => DeviceNotice::Stream { way, event, name },
        AudioEvent::EchoReference(note) => DeviceNotice::EchoReference(note),
        AudioEvent::MicLevel(_)
        | AudioEvent::MicSpeaking { .. }
        | AudioEvent::Chain(_)
        | AudioEvent::DeviceList(_)
        | AudioEvent::Figures(_) => return None,
    })
}

#[cfg(test)]
mod tests {
    use pylon_voice_audio::{
        DeviceState, TEST_OUTPUT, TEST_SILENCE, TEST_SLOW_OUTPUT, TEST_TONE, Way,
    };

    use super::*;

    const MS: Duration = Duration::from_millis(1);

    fn idle() -> (Idle, UnboundedReceiver<IdleEvent>) {
        let (events, told) = unbounded_channel();
        let (commands, _asked) = channel();
        let clips = CueClips::load().unwrap();
        let mut program = None;
        let idle = Idle::new(
            Devices::Test,
            AudioSettings::default(),
            clips,
            events,
            &mut program,
            &commands,
        )
        .unwrap();
        (idle, told)
    }

    /// Waits for a made-up device to open or to tell of it, which it does at once on a thread of
    /// its own: up to 3 s.
    fn soon(mut done: impl FnMut() -> bool) -> bool {
        let until = Instant::now() + Duration::from_secs(3);
        while !done() {
            if Instant::now() > until {
                return false;
            }
            std::thread::sleep(2 * MS);
        }
        true
    }

    fn length(idle: &Idle, cue: Cue) -> Duration {
        Duration::from_secs_f64(idle.clips.get(cue).len() as f64 / 48_000.0)
    }

    #[test]
    fn the_output_opens_for_a_cue_and_closes_5_s_after_the_last_one_has_played() {
        let (mut idle, _told) = idle();
        let start = Instant::now();
        idle.tick(start);
        assert!(!idle.base.audio.output_open() && !idle.base.audio.opening());
        assert_eq!(idle.due(start), None);

        idle.on(Command::Cue(Cue::Connected, 0.5), start);
        assert!(soon(|| idle.base.audio.output_open()));
        let first = start + length(&idle, Cue::Connected) + LINGER;
        assert_eq!(idle.due(start), Some(first));
        idle.tick(first - MS);
        assert!(idle.base.audio.output_open());

        // A second one within that time: it stays open for 5 s after this one, not the first.
        let asked = first - MS;
        idle.on(Command::Cue(Cue::MicMuted, 0.5), asked);
        let second = asked + length(&idle, Cue::MicMuted) + LINGER;
        idle.tick(first);
        assert!(idle.base.audio.output_open());
        assert_eq!(idle.due(first), Some(second));
        idle.tick(second - MS);
        assert!(idle.base.audio.output_open());
        idle.tick(second);
        assert!(!idle.base.audio.output_open());
        assert_eq!(idle.due(second), None);

        // And it opens again for the next.
        idle.on(Command::Cue(Cue::MicMuted, 0.5), second + 60_000 * MS);
        assert!(soon(|| idle.base.audio.output_open()));
        // None of this had a use for the microphone.
        assert!(idle.mic.is_none());
    }

    #[test]
    fn the_card_sounds_of_an_activity_are_taken_by_the_output_and_played_out() {
        let (mut idle, _told) = idle();
        let clips = [
            Cue::ActivityCardDeal,
            Cue::ActivityCardSlide,
            Cue::ActivityCardShuffle,
            Cue::ActivityCardPlace,
        ]
        .map(|cue| {
            idle.on(Command::Cue(cue, 0.5), Instant::now());
            idle.clips.get(cue)
        });
        // This one, the set's, and the output's until it has been played.
        assert!(clips.iter().all(|clip| Arc::strong_count(clip) == 3));
        assert!(soon(|| idle.base.audio.output_open()));
        assert!(soon(|| clips
            .iter()
            .all(|clip| Arc::strong_count(clip) == 2)));
    }

    #[test]
    fn a_short_cue_asked_for_after_a_longer_one_does_not_close_the_output_sooner() {
        let (mut idle, _told) = idle();
        let start = Instant::now();
        idle.on(Command::Cue(Cue::ConnectionLost, 0.5), start);
        idle.on(Command::Cue(Cue::TalkingWhileMuted, 0.5), start);
        let end = start + length(&idle, Cue::ConnectionLost) + LINGER;
        assert_eq!(idle.due(start), Some(end));
    }

    #[test]
    fn the_microphone_is_open_only_while_the_meter_or_the_test_is_on() {
        let (mut idle, _told) = idle();
        let now = Instant::now();
        let input = |idle: &Idle| Some(idle.mic.as_ref()?.audio.input_device()?.id);
        idle.on(Command::Meter(true), now);
        assert!(soon(|| input(&idle) == Some(TEST_TONE.into())));
        // The meter alone opens no output, the test does.
        assert!(!idle.mic.as_ref().unwrap().audio.output_open());
        idle.on(Command::Test(true), now);
        assert!(soon(|| idle.mic.as_ref().unwrap().audio.output_open()));
        // Either one alone keeps the microphone, and without the test its output goes.
        idle.on(Command::Meter(false), now);
        assert!(idle.mic.as_ref().unwrap().audio.output_open());
        idle.on(Command::Meter(true), now);
        idle.on(Command::Test(false), now);
        assert!(!idle.mic.as_ref().unwrap().audio.output_open());
        assert_eq!(input(&idle), Some(TEST_TONE.into()));
        idle.on(Command::Meter(false), now);
        assert!(idle.mic.is_none());
        // The cues' output was never opened for any of it.
        assert!(!idle.base.audio.output_open());
    }

    #[test]
    fn what_changes_in_the_settings_reaches_the_devices_that_are_open_and_those_opened_later() {
        let (mut idle, _told) = idle();
        let now = Instant::now();
        let input = |idle: &Idle| idle.mic.as_ref()?.audio.input_device().map(|d| d.id);
        idle.on(Command::Meter(true), now);
        assert!(soon(|| input(&idle) == Some(TEST_TONE.into())));
        let changed = AudioSettings {
            input_device: TEST_SILENCE.into(),
            output_device: TEST_OUTPUT.into(),
            gate: true,
            master_volume: 0.25,
            ..AudioSettings::default()
        };
        idle.on(Command::Audio(Box::new(changed.clone())), now);
        assert!(soon(|| input(&idle) == Some(TEST_SILENCE.into())));
        assert_eq!(
            idle.mic.as_ref().unwrap().audio.settings(),
            changed.to_capture_settings()
        );
        idle.on(Command::Meter(false), now);
        idle.on(Command::Meter(true), now);
        assert!(soon(|| input(&idle) == Some(TEST_SILENCE.into())));
        assert_eq!(
            idle.mic.as_ref().unwrap().audio.settings(),
            changed.to_capture_settings()
        );
    }

    /// The next event `wanted` takes, those before it passed over.
    async fn next<T>(
        told: &mut UnboundedReceiver<IdleEvent>,
        mut wanted: impl FnMut(IdleEvent) -> Option<T>,
    ) -> T {
        let found = async {
            loop {
                let event = told.recv().await.expect("it is not stopped");
                if let Some(found) = wanted(event) {
                    return found;
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(3), found)
            .await
            .expect("told within 3 s")
    }

    fn opened(event: IdleEvent) -> Option<(Way, String)> {
        match event {
            IdleEvent::Notice(DeviceNotice::DeviceState {
                way,
                state: DeviceState::Open,
                id: Some(id),
                ..
            }) => Some((way, id)),
            _ => None,
        }
    }

    #[tokio::test]
    async fn it_tells_the_lists_at_once_levels_while_asked_and_has_let_go_of_everything_once_stopped()
     {
        let clips = CueClips::load().unwrap();
        let (idle, mut told) =
            IdleAudio::start_on(Devices::Test, &AudioSettings::default(), clips.clone()).unwrap();
        let first = told.recv().await.unwrap();
        assert!(
            matches!(&first, IdleEvent::Devices(lists) if *lists == pylon_voice_audio::test_device_lists()),
            "{first:?}"
        );
        idle.play_cue(Cue::MicMuted, 0.5);
        assert_eq!(
            next(&mut told, opened).await,
            (Way::Output, TEST_OUTPUT.into())
        );
        // The test alone opens the microphone and tells no level, the meter does.
        idle.set_mic_test(true);
        let level = |event: &IdleEvent| matches!(event, IdleEvent::Level(_));
        let mic = next(&mut told, |event| {
            assert!(!level(&event), "a level nobody asked for");
            opened(event).filter(|(way, _)| *way == Way::Input)
        })
        .await;
        assert_eq!(mic.1, TEST_TONE);
        idle.set_level_meter(true);
        let heard = next(&mut told, |event| match event {
            IdleEvent::Level(level) if level.input_level > 0.0 => Some(level),
            _ => None,
        })
        .await;
        assert!(heard.input_level > 0.0);

        // Stopped with the output, the microphone and the test all running. Each `VoiceAudio` has
        // an end of this channel until it is gone, and it goes with its devices stopped.
        tokio::time::timeout(Duration::from_secs(3), idle.stop())
            .await
            .expect("stopped within 3 s");
        let left = async { while told.recv().await.is_some() {} };
        tokio::time::timeout(Duration::from_secs(1), left)
            .await
            .expect("nothing is left to tell anything");
        // The audio threads let go of the clip they were playing.
        let clip = clips.get(Cue::MicMuted);
        assert_eq!(Arc::strong_count(&clip), 2, "this one and the set's");
    }

    #[tokio::test]
    async fn dropped_without_a_stop_it_lets_go_of_its_devices_all_the_same() {
        let clips = CueClips::load().unwrap();
        let (idle, mut told) =
            IdleAudio::start_on(Devices::Test, &AudioSettings::default(), clips).unwrap();
        idle.set_level_meter(true);
        next(&mut told, opened).await;
        drop(idle);
        let left = async { while told.recv().await.is_some() {} };
        tokio::time::timeout(Duration::from_secs(3), left)
            .await
            .expect("nothing is left to tell anything");
    }

    #[tokio::test]
    async fn idle_audio_opens_for_running_program_lingers_after_stop_and_hands_tap_back() {
        let (mut feed, tap) = pylon_voice_audio::program();
        let chunk = vec![0.25_f32; 480 * 2 * 20];
        assert_eq!(feed.push(&chunk), chunk.len());

        let clips = CueClips::load().unwrap();
        let mut program = Some(tap);
        let (idle, mut told) = IdleAudio::start_on_with_program(
            Devices::Test,
            &AudioSettings::default(),
            clips,
            &mut program,
        )
        .unwrap();
        assert!(program.is_none());

        // Starting the program wakes IdleAudio and opens the output immediately.
        feed.set_running(true);
        assert_eq!(
            next(&mut told, opened).await,
            (Way::Output, TEST_OUTPUT.into())
        );
        assert!(soon(|| feed.heard() > 0));

        // Stopping IdleAudio returns the exact tap so heard stands still until handed elsewhere.
        let tap = idle.stop().await.expect("program tap returned");
        let after_stop = feed.heard();
        assert!(after_stop > 0);
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert_eq!(feed.heard(), after_stop);

        // Restarting IdleAudio while still marked running opens output and continues heard.
        let clips = CueClips::load().unwrap();
        let mut program = Some(tap);
        let (idle, mut told) = IdleAudio::start_on_with_program(
            Devices::Test,
            &AudioSettings::default(),
            clips,
            &mut program,
        )
        .unwrap();
        assert_eq!(
            next(&mut told, opened).await,
            (Way::Output, TEST_OUTPUT.into())
        );
        assert!(soon(|| feed.heard() > after_stop));
        assert!(idle.stop().await.is_some());
    }

    #[test]
    fn program_holds_output_open_while_running_and_lingers_5_s_after_stopping() {
        let (feed, tap) = pylon_voice_audio::program();
        let (events, _told) = unbounded_channel();
        let (commands, _asked) = channel();
        let clips = CueClips::load().unwrap();
        let mut program = Some(tap);
        let mut idle = Idle::new(
            Devices::Test,
            AudioSettings::default(),
            clips,
            events,
            &mut program,
            &commands,
        )
        .unwrap();
        let start = Instant::now();
        idle.on(Command::Cue(Cue::Connected, 0.5), start);
        feed.set_running(true);
        idle.on(Command::ProgramWake, start);
        assert!(soon(|| idle.base.audio.output_open()));
        assert_eq!(idle.due(start), None);

        // Even far past the cue's linger, the output remains open while the program runs.
        idle.tick(start + Duration::from_secs(60));
        assert!(idle.base.audio.output_open());

        // Stopping the program starts a fresh 5 s linger.
        let stopped_at = start + Duration::from_secs(60);
        feed.set_running(false);
        idle.on(Command::ProgramWake, stopped_at);
        let close_at = stopped_at + LINGER;
        assert_eq!(idle.due(stopped_at), Some(close_at));
        idle.tick(close_at - MS);
        assert!(idle.base.audio.output_open());
        idle.tick(close_at);
        assert!(!idle.base.audio.output_open());
        assert!(idle.stop_and_take_program().is_some());
    }

    #[test]
    fn the_output_is_held_while_any_source_runs_and_let_go_of_5_s_after_the_last_one_stops() {
        let (first, tap) = pylon_voice_audio::program();
        let sources = tap.sources();
        let (events, _told) = unbounded_channel();
        let (commands, asked) = channel();
        let mut program = Some(tap);
        let mut idle = Idle::new(
            Devices::Test,
            AudioSettings::default(),
            CueClips::load().unwrap(),
            events,
            &mut program,
            &commands,
        )
        .unwrap();
        // What the sources' starts and stops ask for, at `now`.
        let follow = |idle: &mut Idle, now: Instant| {
            let mut told = 0;
            while let Ok(command) = asked.try_recv() {
                idle.on(command, now);
                told += 1;
            }
            idle.tick(now);
            told
        };
        let start = Instant::now();
        assert!(!idle.base.audio.output_open());

        // One added after the audio started opens it as the first would.
        let second = sources.add().unwrap();
        second.set_running(true);
        assert_eq!(follow(&mut idle, start), 1);
        assert!(soon(|| idle.base.audio.output_open()));
        first.set_running(true);
        follow(&mut idle, start);

        // The one that opened it goes, running as it is; the other holds it for as long as it runs.
        drop(second);
        assert_eq!(follow(&mut idle, start), 1);
        assert_eq!(idle.due(start), None);
        idle.tick(start + Duration::from_secs(600));
        assert!(idle.base.audio.output_open());

        let last = start + Duration::from_secs(600);
        first.set_running(false);
        follow(&mut idle, last);
        assert_eq!(idle.due(last), Some(last + LINGER));
        // One that starts within that time keeps it open.
        let third = sources.add().unwrap();
        third.set_running(true);
        follow(&mut idle, last + LINGER - MS);
        idle.tick(last + 2 * LINGER);
        assert!(idle.base.audio.output_open());
        let last = last + 2 * LINGER;
        drop(third);
        follow(&mut idle, last);
        idle.tick(last + LINGER - MS);
        assert!(idle.base.audio.output_open());
        idle.tick(last + LINGER);
        assert!(!idle.base.audio.output_open());
        assert!(idle.stop_and_take_program().is_some());
    }

    /// Idle audio nobody runs, with `tap`, on the output `device`.
    fn idle_with(tap: ProgramTap, device: &str) -> (Idle, Receiver<Command>) {
        let (events, _told) = unbounded_channel();
        let (commands, asked) = channel();
        let settings = AudioSettings {
            output_device: device.into(),
            ..AudioSettings::default()
        };
        let clips = CueClips::load().unwrap();
        let mut program = Some(tap);
        let idle = Idle::new(
            Devices::Test,
            settings,
            clips,
            events,
            &mut program,
            &commands,
        )
        .unwrap();
        (idle, asked)
    }

    #[tokio::test]
    async fn stopped_while_the_os_still_opens_its_output_it_hands_the_tap_back() {
        let (feed, tap) = pylon_voice_audio::program();
        feed.set_running(true);
        let settings = AudioSettings {
            output_device: TEST_SLOW_OUTPUT.into(),
            ..AudioSettings::default()
        };
        let clips = CueClips::load().unwrap();
        let mut program = Some(tap);
        let (idle, _told) =
            IdleAudio::start_on_with_program(Devices::Test, &settings, clips, &mut program)
                .unwrap();
        tokio::time::sleep(100 * MS).await;
        let tap = idle.stop().await;
        assert!(tap.is_some_and(|tap| tap.is_running()));
        assert_eq!(feed.heard(), 0, "the output had opened");
    }

    #[test]
    fn a_sound_that_started_and_stopped_before_anybody_looked_is_played_then() {
        for device in [TEST_OUTPUT, TEST_SLOW_OUTPUT] {
            let (mut feed, tap) = pylon_voice_audio::program();
            let (mut idle, asked) = idle_with(tap, device);
            feed.set_running(true);
            feed.push(&[0.25; 2 * 960]);
            feed.set_running(false);
            let start = Instant::now();
            while let Ok(command) = asked.try_recv() {
                idle.on(command, start);
            }
            // As after a cue: the output opens for it, and closes 5 s later.
            assert_eq!(idle.due(start), Some(start + LINGER));
            assert!(soon(|| feed.heard() == 960), "{device}");
            idle.tick(start + LINGER);
            assert!(!idle.base.audio.output_open());
        }
    }

    #[test]
    fn a_sound_that_stopped_as_the_tap_was_on_its_way_here_is_played_out() {
        let (mut feed, tap) = pylon_voice_audio::program();
        feed.set_running(true);
        feed.push(&[0.25; 2 * 960]);
        feed.set_running(false);
        let (idle, _asked) = idle_with(tap, TEST_OUTPUT);
        assert!(idle.close_at.is_some());
        assert!(soon(|| feed.heard() == 960));
        // One that never ran asks for nothing: its feeder has yet to say when it is heard.
        let (mut feed, tap) = pylon_voice_audio::program();
        feed.push(&[0.25; 2 * 960]);
        let (idle, _asked) = idle_with(tap, TEST_OUTPUT);
        assert!(idle.close_at.is_none() && !idle.base.audio.opening());
    }
}
