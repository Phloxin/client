// The sending side, with `--tone` or `--mic`: a test tone, or a device captured (`audio`), as this
// client's microphone, on a send transport of its own, sealed for the call. Made as the Electron
// client makes its microphone (soup/index.js): CreateTransport in the sending direction, then
// ConnectTransport with the DTLS parameters of our end, waited for (TransportConnected), as
// mediasoup-client's `connect` waits before its first `produce`; then CreateSource for a
// Microphone with the session's RTP parameters (`createSource`), and the media once the node has
// the source. While it sends (its transport connected, not paused) it reports speaking as the
// Electron client's `syncSpeaking` does: SetSpeaking on each change, following the tone's beeps,
// or for a captured microphone the microphone chain's decision that it sends sound (the ring
// the Electron client shows; pylon-voice-capture); when it stops sending, not speaking, once.
//
// Nothing goes out before the call's encryption says it may: the transport is asked for once this
// client sends under a key and its media is ready (the worker's barrier: frames go under an epoch
// only after the node's Execute). Every later change of the sending key goes to the session; with
// no key the session is paused, as the worker drops the microphone's frames then. Nothing is ever
// sent unsealed. A pause is a command the session's thread takes between packets: at most one
// packet is sealed after `set_paused(true)` returns, under the key in force until then, and at
// most two leave after it (that one, and one sealed just before that the session had not yet put
// on the socket). Every packet still queued from the source is dropped unsealed.
//
// The session runs its own threads and hands out a std channel of events, forwarded into a tokio
// channel for the session's loop as the receiving session's are.

use std::{
    net::SocketAddr,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant as StdInstant},
};

use pylon_media::{
    E2eeParams, ICE_RESTART_LIMIT, MicEvent, MicOpus, MicParams, MicSession, SourceBinding,
    audio::{AudioControl, AudioFrameSink, AudioSource, PcmAudioSource, ToneAudioSource},
};
use pylon_voice_e2ee::{EngineId, EngineKey, EngineKeyError, SendingKey};
use pylon_voice_signal::{
    Create, Direction, LocalId, Outcome, RemoteTransportParameters, Request, RequestMatcher,
    ServerMessage, Settled, SourceType, SpeakingFlags, Ticket,
};
use serde_json::{Value, json};
use tokio::{sync::mpsc::UnboundedReceiver, time::Instant};
use tracing::{debug, info, warn};

use pylon_voice_audio::{Profile, Speaking};

use crate::{
    args::{Tone, TonePattern},
    dial,
    e2ee::Call,
    emit,
    media::{forward, path_line},
    path::{Flow, PathLoss, PathWatch, restart_settled},
    transports::{TransportBudget, TransportSlot},
};

/// The microphone's binding in the frame AAD.
const MICROPHONE_TAG: u8 = 1;

/// How long each beep of the `beeps` pattern sounds, at the start of every second.
pub const BEEP: Duration = Duration::from_millis(300);
const PERIOD: Duration = Duration::from_secs(1);

/// A captured device's source, run by one microphone session after another: a new voice session
/// makes a new microphone session, and the device stays open between them. One session runs it
/// at a time: its source thread holds it until that session closes, which waits for the thread.
#[derive(Clone)]
pub struct SharedSource(Arc<Mutex<PcmAudioSource>>);

impl SharedSource {
    pub fn new(source: PcmAudioSource) -> Self {
        Self(Arc::new(Mutex::new(source)))
    }
}

impl AudioSource for SharedSource {
    fn run(&mut self, sink: AudioFrameSink, control: &AudioControl) {
        let mut source = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        source.run(sink, control);
    }
}

/// What the microphone sends.
#[derive(Clone)]
pub enum MicInput {
    Tone(Tone),
    /// A device's capture, processed by the microphone chain inside the source and encoded by the
    /// session once the node has the source; speaking as the chain decides.
    Captured {
        source: SharedSource,
        speaking: Speaking,
    },
}

/// Whether the tone sounds at `at`, for a tone that started at `epoch`, and when that next
/// changes (`None` for a steady tone, which never stops).
pub fn sounding(pattern: TonePattern, epoch: Instant, at: Instant) -> (bool, Option<Instant>) {
    match pattern {
        TonePattern::Steady => (true, None),
        TonePattern::Beeps => {
            let since = at.saturating_duration_since(epoch);
            let into = Duration::from_nanos((since.as_nanos() % PERIOD.as_nanos()) as u64);
            let second = at - into;
            if into < BEEP {
                (true, Some(second + BEEP))
            } else {
                (false, Some(second + PERIOD))
            }
        }
    }
}

/// Where the send transport and the source stand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// Waiting for a sending key and media to be ready.
    Waiting,
    /// CreateTransport sent.
    Creating(Ticket),
    /// ConnectTransport sent for the transport `id`.
    Connecting { transport: LocalId, ticket: Ticket },
    /// CreateSource sent. `replaces`: the previous source node if swapping Speech ↔ Hi-Fi.
    Sourcing {
        transport: LocalId,
        ticket: Ticket,
        replaces: Option<LocalId>,
    },
    /// The node has the source: media flows.
    Live { transport: LocalId, source: LocalId },
    /// Leaving.
    Closing,
}

pub struct Mic {
    input: MicInput,
    profile: Profile,
    /// The profile the session is currently encoding in; reconciled with `profile` once live.
    encodes: Profile,
    /// Profile active before an in-flight `CreateSource { replaces }` swap, for rollback on error.
    previous_profile: Option<Profile>,
    /// Failure reason recorded when a profile swap fails without tearing down the session.
    profile_error: Option<String>,
    step: Step,
    /// The sending key as last given, and whether media may flow.
    key: Option<SendingKey>,
    media_ready: bool,
    router_capabilities: Option<Value>,
    /// The kid, first counter and key the call gave the microphone when it asked for its
    /// transport, until the session opens with them.
    registered: Option<EngineKey>,
    engine: Option<EngineId>,
    session: Option<MicSession>,
    /// The session's events, until the session's loop takes them.
    events: Option<UnboundedReceiver<MicEvent>>,
    /// When the source started; a tone's beeps count from it.
    epoch: Option<Instant>,
    /// When the tone next starts or stops sounding, kept from the start and moved on when the
    /// flags are looked at past it: a deadline taken from the clock afresh each time would never
    /// be due.
    next_change: Option<Instant>,
    /// Nothing of it may be heard: we are muted, or deafened.
    muted: bool,
    /// The session was last told to pause: for want of a key, or muted.
    paused: bool,
    /// Leaving: the session is paused for good, and nothing is reported as spoken.
    leaving: bool,
    /// Whether the send transport's path is alive.
    path: PathWatch,
    /// The speaking flags sent last.
    sent_flags: Option<SpeakingFlags>,
    /// The session's RTP parameters for CreateSource.
    rtp_parameters: Option<Value>,
    /// Diagnostic: the address the transport's media goes to instead of the node's (a relay).
    media_via: Option<SocketAddr>,
}

impl Mic {
    #[cfg(test)]
    pub fn new(input: MicInput) -> Self {
        Self::with_profile(input, Profile::Speech)
    }

    pub fn with_profile(input: MicInput, profile: Profile) -> Self {
        Self {
            input,
            profile,
            encodes: profile,
            previous_profile: None,
            profile_error: None,
            step: Step::Waiting,
            key: None,
            media_ready: false,
            router_capabilities: None,
            registered: None,
            engine: None,
            session: None,
            events: None,
            epoch: None,
            next_change: None,
            muted: false,
            paused: false,
            leaving: false,
            path: PathWatch::default(),
            sent_flags: None,
            rtp_parameters: None,
            media_via: None,
        }
    }

    /// Diagnostic: the transport's media goes to `via` instead of the node's address.
    pub fn with_media_via(mut self, via: Option<SocketAddr>) -> Self {
        self.media_via = via;
        self
    }

    pub fn set_router_capabilities(&mut self, capabilities: Value) {
        self.router_capabilities = Some(capabilities);
    }

    pub fn profile(&self) -> Profile {
        self.profile
    }

    /// Takes a non-fatal microphone profile swap error recorded during `switch_profile` or its
    /// `CreateSource { replaces }` answer, if any.
    pub fn take_profile_error(&mut self) -> Option<String> {
        self.profile_error.take()
    }

    fn opus_for(profile: Profile) -> MicOpus {
        match profile {
            Profile::Speech => MicOpus::SPEECH,
            Profile::HiFi => MicOpus::HIFI,
        }
    }

    /// Switches between Speech (mono 96k DTX) and Hi-Fi (stereo 128k no-DTX) on the existing
    /// send transport using `CreateSource { replaces }` without tearing down the transport.
    pub fn switch_profile(
        &mut self,
        profile: Profile,
        new_source: Option<SharedSource>,
        matcher: &mut RequestMatcher,
    ) -> Result<(), String> {
        self.profile = profile;
        if let (Some(source), MicInput::Captured { source: slot, .. }) =
            (new_source, &mut self.input)
        {
            *slot = source;
        }
        self.follow_profile(matcher)
    }

    /// Reconciles the encoded microphone profile with the desired `self.profile` once the source
    /// is live. If a source creation is already in flight, `source_made` invokes this again.
    fn follow_profile(&mut self, matcher: &mut RequestMatcher) -> Result<(), String> {
        let Step::Live { transport, source } = self.step else {
            return Ok(());
        };
        if self.encodes == self.profile {
            return Ok(());
        }
        let Some(session) = self.session.as_mut() else {
            return Ok(());
        };
        let previous = self.encodes;
        let rtp_parameters = match session.prepare_opus(Self::opus_for(self.profile)) {
            Ok(params) => params,
            Err(error) => {
                self.profile = previous;
                let msg = format!("microphone profile switch failed: {error}");
                self.profile_error = Some(msg.clone());
                return Err(msg);
            }
        };
        self.previous_profile = Some(previous);
        self.encodes = self.profile;
        self.rtp_parameters = Some(rtp_parameters);
        if let Err(err) = self.create_source_with_replaces(transport, Some(source), matcher) {
            self.encodes = previous;
            self.profile = previous;
            self.previous_profile = None;
            self.profile_error = Some(err.clone());
            return Err(err);
        }
        Ok(())
    }

    /// The session's events, once, after it opened.
    pub fn take_events(&mut self) -> Option<UnboundedReceiver<MicEvent>> {
        self.events.take()
    }

    /// This client's sending key changed: the session seals with it from the next packet on.
    /// Without one the session pauses until one comes.
    pub fn sending_key(&mut self, key: Option<SendingKey>) {
        self.key = key.clone();
        let Some(session) = &self.session else {
            return;
        };
        match key {
            Some(key) => {
                if let Err(error) = session.set_key(key.format, key.epoch, key.key) {
                    warn!("the microphone's key not applied: {error}");
                }
                info!(epoch = key.epoch, "microphone key set");
            }
            None => info!("no sending key"),
        }
        self.settle_pause();
    }

    /// Muted, the session sends nothing, whatever its input makes; one not open yet opens so.
    pub fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
        self.settle_pause();
    }

    /// Pauses the session or lets it send, as the key and the mute say.
    fn settle_pause(&mut self) {
        let pause = self.key.is_none() || self.muted;
        let Some(session) = &self.session else {
            return;
        };
        if pause == self.paused || self.leaving {
            return;
        }
        self.paused = pause;
        let _ = session.set_paused(pause);
        info!(
            paused = pause,
            muted = self.muted,
            keyed = self.key.is_some(),
            "microphone"
        );
    }

    pub fn media_ready(&mut self, ready: bool) {
        self.media_ready = ready;
    }

    /// Asks for the send transport once the session is ready, this client sends under a key and
    /// its media may flow. The microphone's kid and first counter are taken from the call now,
    /// under that key (`register`), so the session can open with them even if the key is
    /// withdrawn before the transport comes.
    pub fn begin(
        &mut self,
        matcher: &mut RequestMatcher,
        budget: &mut TransportBudget,
        register: impl FnOnce() -> Result<EngineKey, EngineKeyError>,
    ) -> Result<(), String> {
        if self.step != Step::Waiting
            || !matcher.is_ready()
            || self.key.is_none()
            || !self.media_ready
        {
            return Ok(());
        }
        if self.registered.is_none() {
            let registered =
                register().map_err(|error| format!("no key for the microphone: {error}"))?;
            self.engine = Some(registered.engine);
            self.registered = Some(registered);
        }
        let (ticket, _) = matcher
            .create(Create::Transport {
                direction: Direction::Send,
            })
            .map_err(|error| format!("CreateTransport: {error}"))?;
        budget
            .begin_create(TransportSlot::Mic, ticket)
            .map_err(|error| error.to_string())?;
        info!("keyed and media ready: asking for the send transport");
        self.step = Step::Creating(ticket);
        Ok(())
    }

    /// A settled request, if it is one of ours: `Ok(false)` when it isn't. An error ends the
    /// session: the microphone asked for cannot be sent.
    pub fn settled(
        &mut self,
        settled: &Settled,
        matcher: &mut RequestMatcher,
        budget: &mut TransportBudget,
    ) -> Result<bool, String> {
        let ticket = settled.ticket;
        if self.path.is_restart(ticket) {
            let session = self.session.as_ref();
            restart_settled(&mut self.path, &settled.outcome, |ice| {
                session
                    .ok_or_else(|| "no microphone session".to_string())?
                    .restart_ice(ice, ICE_RESTART_LIMIT)
                    .map_err(|error| error.to_string())
            });
            return Ok(true);
        }
        match self.step {
            Step::Creating(t) if t == ticket => {
                if let Err(err) = self.transport_made(&settled.outcome, matcher, budget) {
                    budget.create_failed(TransportSlot::Mic);
                    return Err(err);
                }
            }
            Step::Connecting {
                transport,
                ticket: t,
            } if t == ticket => {
                let Outcome::Answered(ServerMessage::TransportConnected { .. }) = &settled.outcome
                else {
                    return Err(format!(
                        "ConnectTransport of the send transport failed: {:?}",
                        settled.outcome
                    ));
                };
                info!(%transport, "send transport connected; creating the microphone");
                emit(json!({ "event": "send_transport_connected", "transport": transport }));
                self.create_source(transport, matcher)?;
            }
            Step::Sourcing {
                transport,
                ticket: t,
                replaces,
            } if t == ticket => {
                let Outcome::Answered(ServerMessage::Source { node, .. }) = &settled.outcome else {
                    if let Some(old_source) = replaces {
                        // A profile swap refusal keeps the previous live microphone source intact
                        // and reports the failure via a notice instead of tearing down the call.
                        let previous = self.previous_profile.take().unwrap_or(Profile::Speech);
                        self.encodes = previous;
                        self.profile = previous;
                        self.step = Step::Live {
                            transport,
                            source: old_source,
                        };
                        let reason = match &settled.outcome {
                            Outcome::Failed(err) => err.to_string(),
                            other => format!("CreateSource failed: {other:?}"),
                        };
                        warn!(%reason, "microphone profile swap refused; keeping current source");
                        self.profile_error = Some(reason);
                        return Ok(true);
                    }
                    return Err(format!("CreateSource failed: {:?}", settled.outcome));
                };
                self.previous_profile = None;
                if let Err(err) = self.source_made(transport, *node, replaces.is_some(), matcher) {
                    if replaces.is_some() {
                        warn!(%err, "replacement microphone source did not start");
                        self.profile_error = Some(err);
                        return Ok(true);
                    }
                    return Err(err);
                }
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// The Transport answer: the session opens on it with a kid of its own, and the transport
    /// connects.
    fn transport_made(
        &mut self,
        outcome: &Outcome,
        matcher: &mut RequestMatcher,
        budget: &mut TransportBudget,
    ) -> Result<(), String> {
        let Outcome::Answered(ServerMessage::Transport {
            transport,
            parameters,
        }) = outcome
        else {
            return Err(format!("CreateTransport (send) failed: {outcome:?}"));
        };
        budget.mark_created(TransportSlot::Mic, *transport);
        let router_rtp_capabilities = self
            .router_capabilities
            .clone()
            .ok_or("no RoutingParams before the send transport")?;
        let registered = self
            .registered
            .take()
            .ok_or("no key for the microphone: none was registered")?;
        self.encodes = self.profile;
        // The key now, which a key change since may have replaced (the call carries the kid onto
        // it). If it was withdrawn meanwhile, or we are muted, the session opens paused, as an open
        // one pauses then: it is paused before its source can start, so nothing is sealed under
        // the key it opened with before a key is there and we are heard.
        let pause = self.key.is_none() || self.muted;
        let key = self.key.clone().unwrap_or(registered.key);
        let e2ee = E2eeParams {
            format: key.format,
            epoch: key.epoch,
            key: key.key,
            kid: registered.kid,
            counter: registered.counter,
            source: SourceBinding {
                tag: MICROPHONE_TAG,
                stream_key: None,
            },
        };
        let (session, opened, events) = MicSession::open(MicParams {
            router_rtp_capabilities,
            transport: dial::media_via(parameters, self.media_via),
            e2ee: Some(e2ee),
            opus: Self::opus_for(self.profile),
        })
        .map_err(|error| format!("the microphone session did not open: {error}"))?;
        if pause {
            session
                .set_paused(true)
                .map_err(|error| format!("the microphone session did not pause: {error}"))?;
            self.paused = true;
            info!(
                muted = self.muted,
                keyed = self.key.is_some(),
                "microphone session opened paused"
            );
        }
        self.events = Some(forward(events)?);
        self.session = Some(session);
        self.rtp_parameters = Some(opened.rtp_parameters);
        info!(transport = %transport, kid = registered.kid, epoch = key.epoch, "microphone session open; connecting the send transport");
        emit(json!({ "event": "transport", "transport": transport, "direction": "Send" }));
        let ticket = matcher
            .request(Request::ConnectTransport {
                transport: *transport,
                transport_parameters: RemoteTransportParameters {
                    dtls_parameters: opened.dtls_parameters,
                },
            })
            .map_err(|error| format!("ConnectTransport: {error}"))?;
        self.path.connecting(StdInstant::now());
        self.step = Step::Connecting {
            transport: *transport,
            ticket,
        };
        Ok(())
    }

    fn create_source(
        &mut self,
        transport: LocalId,
        matcher: &mut RequestMatcher,
    ) -> Result<(), String> {
        self.create_source_with_replaces(transport, None, matcher)
    }

    fn create_source_with_replaces(
        &mut self,
        transport: LocalId,
        replaces: Option<LocalId>,
        matcher: &mut RequestMatcher,
    ) -> Result<(), String> {
        let rtp_parameters = self
            .rtp_parameters
            .clone()
            .ok_or("no RTP parameters for the microphone")?;
        let (ticket, _) = matcher
            .create(Create::Source {
                transport,
                kind: SourceType::Microphone,
                rtp_parameters,
                replaces,
                stream_key: None,
            })
            .map_err(|error| format!("CreateSource: {error}"))?;
        self.step = Step::Sourcing {
            transport,
            ticket,
            replaces,
        };
        Ok(())
    }

    /// The node has the source: the tone or the captured microphone starts, and the speaking
    /// flags go out.
    fn source_made(
        &mut self,
        transport: LocalId,
        source: LocalId,
        replaced: bool,
        matcher: &mut RequestMatcher,
    ) -> Result<(), String> {
        let epoch = Instant::now();
        let started: Box<dyn AudioSource> = match &mut self.input {
            MicInput::Tone(tone) => {
                let source = ToneAudioSource::new(epoch.into_std());
                Box::new(match tone.pattern {
                    TonePattern::Beeps => source.beeps(tone.hz, BEEP),
                    TonePattern::Steady => source.steady(tone.hz),
                })
            }
            MicInput::Captured { source, .. } => Box::new(source.clone()),
        };
        let session = self.session.as_mut().ok_or("no microphone session")?;
        if replaced {
            session.replace_source(started).map_err(|error| {
                format!("the replacement microphone source did not start: {error}")
            })?;
        } else {
            session
                .start(started)
                .map_err(|error| format!("the microphone's source did not start: {error}"))?;
        }
        self.start_clock(epoch);
        self.step = Step::Live { transport, source };
        let ssrc = self
            .rtp_parameters
            .as_ref()
            .and_then(|rtp| rtp["encodings"][0]["ssrc"].as_u64());
        let mut line = json!({
            "event": "source_created",
            "node": source,
            "kind": "Microphone",
            "ssrc": ssrc,
        });
        match &self.input {
            MicInput::Tone(tone) => {
                info!(%source, ?ssrc, hz = tone.hz, pattern = ?tone.pattern, "microphone source created; the tone starts");
                line["input"] = json!("tone");
                line["hz"] = json!(tone.hz);
                line["pattern"] = json!(format!("{:?}", tone.pattern));
            }
            MicInput::Captured { .. } => {
                info!(%source, ?ssrc, "microphone source created; the captured microphone starts");
                line["input"] = json!("device");
            }
        }
        emit(line);
        // As `syncSpeaking(true)` after a publish: the state goes out at once, whatever it is.
        self.speak(matcher, epoch, true);
        self.follow_profile(matcher)
    }

    /// Whether nothing of it is sent for being muted: its session was told so, or will open so.
    #[cfg(test)]
    pub fn held(&self) -> bool {
        self.muted && (self.paused || self.session.is_none())
    }

    /// Whether the node has its source, and the source is started.
    #[cfg(test)]
    pub fn is_live(&self) -> bool {
        matches!(self.step, Step::Live { .. })
    }

    /// Whether the microphone is sent now: live, its transport's path up, not paused for want of
    /// a key, not muted, not leaving.
    fn sending(&self) -> bool {
        matches!(self.step, Step::Live { .. })
            && self.path.is_up()
            && !self.paused
            && !self.muted
            && !self.leaving
    }

    /// The flags to report now: the microphone while it is sent and the tone sounds, or while the
    /// session sends voice (held a little past it).
    fn flags(&self, now: Instant) -> SpeakingFlags {
        if !self.sending() {
            return SpeakingFlags::default();
        }
        let speaking = match (&self.input, self.epoch) {
            (MicInput::Tone(tone), Some(epoch)) => sounding(tone.pattern, epoch, now).0,
            (MicInput::Tone(_), None) => false,
            (MicInput::Captured { speaking, .. }, _) => speaking.get(),
        };
        if speaking {
            SpeakingFlags::MICROPHONE
        } else {
            SpeakingFlags::default()
        }
    }

    /// The source started at `epoch`: a tone's beeps count from it.
    fn start_clock(&mut self, epoch: Instant) {
        self.epoch = Some(epoch);
        self.next_change = self.change_after(epoch);
    }

    /// When the tone next starts or stops sounding after `at`; a captured microphone's changes
    /// come as `Input::Speaking`, and a steady tone never changes.
    fn change_after(&self, at: Instant) -> Option<Instant> {
        match (&self.input, self.epoch) {
            (MicInput::Tone(tone), Some(epoch)) => sounding(tone.pattern, epoch, at).1,
            _ => None,
        }
    }

    /// When the speaking flags next change on their own: the same instant until `speak` has acted
    /// on it.
    pub fn deadline(&self) -> Option<Instant> {
        if !self.sending() {
            return None;
        }
        self.next_change
    }

    /// When the send transport's path is next taken for lost if nothing changes.
    pub fn path_deadline(&self) -> Option<StdInstant> {
        self.path.deadline()
    }

    /// The send transport, once there is one.
    fn transport(&self) -> Option<LocalId> {
        match self.step {
            Step::Connecting { transport, .. }
            | Step::Sourcing { transport, .. }
            | Step::Live { transport, .. } => Some(transport),
            Step::Waiting | Step::Creating(_) | Step::Closing => None,
        }
    }

    /// The send transport and why its path is lost at `now`, if it is.
    pub fn path_lost(&self, now: StdInstant) -> Option<(Option<LocalId>, PathLoss)> {
        self.path.lost(now).map(|loss| (self.transport(), loss))
    }

    /// The send transport's path, to restart.
    pub fn path(&mut self) -> (Option<LocalId>, &mut PathWatch) {
        (self.transport(), &mut self.path)
    }

    /// How the sent media stands. A microphone that has not asked for its transport (it waits
    /// for a key) holds nothing up.
    pub fn flow(&self) -> Flow {
        match self.step {
            Step::Waiting | Step::Closing => Flow::Flowing,
            Step::Creating(_) => Flow::Waiting,
            Step::Connecting { .. } | Step::Sourcing { .. } | Step::Live { .. } => self.path.flow(),
        }
    }

    /// The leave begins: the session pauses before anything is closed, so nothing more is sent
    /// while the transports close, and a microphone reported as speaking is reported as not.
    pub fn silence(&mut self, matcher: &mut RequestMatcher) {
        self.leaving = true;
        if let Some(session) = &self.session
            && let Err(error) = session.set_paused(true)
        {
            debug!("the microphone session did not pause: {error}");
        }
        self.speak(matcher, Instant::now(), false);
    }

    /// Sends SetSpeaking when the flags changed since the last sent, or with `force` whatever
    /// they are.
    pub fn speak(&mut self, matcher: &mut RequestMatcher, now: Instant, force: bool) {
        if self.next_change.is_some_and(|at| now >= at) {
            self.next_change = self.change_after(now);
        }
        let flags = self.flags(now);
        if !force && self.sent_flags == Some(flags) {
            return;
        }
        if self.sent_flags.is_none() && flags == SpeakingFlags::default() && !force {
            return;
        }
        match matcher.notify(Request::SetSpeaking { flags }) {
            Ok(()) => {
                self.sent_flags = Some(flags);
                debug!(flags = flags.0, "SetSpeaking");
                emit(json!({ "event": "set_speaking", "flags": flags.0 }));
            }
            Err(error) => debug!("SetSpeaking not sent: {error}"),
        }
    }

    /// Closed: our nodes the node closed. The microphone's source closed under us ends the
    /// session: only its producer dying on the node does that.
    pub fn closed(&mut self, nodes: &[LocalId]) -> Result<(), String> {
        if let Step::Live { source, .. } = self.step
            && nodes.contains(&source)
        {
            emit(json!({ "event": "source_closed", "node": source }));
            return Err(format!("the node closed our microphone source {source}"));
        }
        Ok(())
    }

    /// One of the session's events. `Err` with the reason when it ended before we began to leave.
    /// It ends only when closed or when DTLS closes; a path whose ICE dies is the path watch's,
    /// which restarts it or gives it up (`path_lost`).
    pub fn event(&mut self, event: MicEvent) -> Result<(), String> {
        let now = StdInstant::now();
        let change = match event {
            MicEvent::Stats(stats) => {
                let mut line = serde_json::to_value(&stats).unwrap_or_default();
                line["event"] = json!("mic_stats");
                emit(line);
                None
            }
            MicEvent::IceState(state) => {
                emit(json!({ "event": "mic_ice", "state": format!("{state:?}") }));
                self.path.ice(state, now)
            }
            MicEvent::Connected => {
                self.path.connected();
                emit(json!({ "event": "mic_connected" }));
                None
            }
            MicEvent::IceRestart(outcome) => {
                info!(?outcome, "microphone ICE restart ended");
                let mut line = serde_json::to_value(&outcome).unwrap_or_default();
                line["event"] = json!("mic_ice_restart");
                emit(line);
                self.path.restart_ended(&outcome, now)
            }
            MicEvent::RouteLost(lost) => {
                warn!(error = %lost.error, address_gone = lost.address_gone, "microphone: no route to the node");
                emit(json!({
                    "event": "media_route_lost",
                    "direction": "Send",
                    "error": lost.error,
                    "address_gone": lost.address_gone,
                }));
                self.path.route_lost(lost.error, lost.address_gone, now)
            }
            // The encoder's voice flag: speaking comes from the chain instead.
            MicEvent::Voice(voice) => {
                debug!(voice, "microphone voice");
                None
            }
            MicEvent::Error { message, fatal } => {
                warn!(fatal, "microphone session: {message}");
                emit(json!({ "event": "mic_error", "message": message, "fatal": fatal }));
                None
            }
            MicEvent::Closed(reason) => {
                info!(?reason, "microphone session closed");
                emit(json!({ "event": "mic_closed", "reason": format!("{reason:?}") }));
                if self.step != Step::Closing {
                    return Err(format!(
                        "the microphone session closed while in the channel: {reason:?}"
                    ));
                }
                None
            }
        };
        if let Some(change) = change {
            emit(path_line("Send", self.transport(), &change));
        }
        Ok(())
    }

    /// Closes the source and the send transport on the node. Returns the CloseTransport's
    /// ticket, to wait for.
    pub fn shutdown(
        &mut self,
        matcher: &mut RequestMatcher,
        budget: &mut TransportBudget,
    ) -> Option<Ticket> {
        self.path.stop();
        let step = std::mem::replace(&mut self.step, Step::Closing);
        let transport = match step {
            Step::Live { transport, source } => {
                info!(%source, "closing the microphone and the send transport");
                if let Err(error) = matcher.notify(Request::Close { node: source }) {
                    debug!(%source, "Close not sent: {error}");
                }
                transport
            }
            Step::Connecting { transport, .. } | Step::Sourcing { transport, .. } => transport,
            Step::Waiting | Step::Creating(_) | Step::Closing => return None,
        };
        let ticket = matcher
            .request(Request::CloseTransport { transport })
            .inspect_err(|error| debug!("CloseTransport not sent: {error}"))
            .ok();
        budget.begin_close(TransportSlot::Mic, ticket);
        ticket
    }

    /// Stops the session and waits for its threads; its kid goes back to the call.
    pub fn close(&mut self, call: &mut Call) {
        self.step = Step::Closing;
        if let Some(mut session) = self.session.take() {
            session.close();
        }
        if let Some(engine) = self.engine.take() {
            call.release_engine(engine);
        }
    }
}

#[cfg(test)]
mod tests {
    use pylon_media::IceState;
    use pylon_voice_e2ee::KEY_LEN;

    use super::*;

    fn key(epoch: u8) -> SendingKey {
        SendingKey {
            format: 1,
            epoch,
            key: [epoch; KEY_LEN],
        }
    }

    fn beeps() -> MicInput {
        MicInput::Tone(Tone {
            hz: 440.0,
            pattern: TonePattern::Beeps,
        })
    }

    fn steady() -> MicInput {
        MicInput::Tone(Tone {
            hz: 440.0,
            pattern: TonePattern::Steady,
        })
    }

    /// A matcher whose session is ready: Identify answered, SetCapabilities answered with the
    /// first snapshot.
    fn ready_matcher() -> RequestMatcher {
        let mut matcher = RequestMatcher::default();
        matcher
            .request(Request::Identify { ticket: "t".into() })
            .unwrap();
        let routing: ServerMessage = serde_json::from_value(json!({ "RoutingParams": {
            "router_capabilities": { "codecs": [], "headerExtensions": [] }
        }}))
        .unwrap();
        matcher.handle(&routing);
        matcher
            .request(Request::SetCapabilities {
                capabilities: json!({}),
                e2ee_formats: vec![1],
            })
            .unwrap();
        let snapshot: ServerMessage = serde_json::from_value(json!({ "Channel": {
            "channel_id": "383686472366030848", "clients": [], "sources": [], "speakers": []
        }}))
        .unwrap();
        matcher.handle(&snapshot);
        matcher.take_settled();
        matcher.take_outgoing();
        assert!(matcher.is_ready());
        matcher
    }

    #[test]
    fn beeps_sound_for_300_ms_at_the_start_of_each_second() {
        let epoch = Instant::now();
        let at = |ms: u64| epoch + Duration::from_millis(ms);
        assert_eq!(
            sounding(TonePattern::Beeps, epoch, at(0)),
            (true, Some(at(300)))
        );
        assert_eq!(
            sounding(TonePattern::Beeps, epoch, at(299)),
            (true, Some(at(300)))
        );
        assert_eq!(
            sounding(TonePattern::Beeps, epoch, at(300)),
            (false, Some(at(1000)))
        );
        assert_eq!(
            sounding(TonePattern::Beeps, epoch, at(999)),
            (false, Some(at(1000)))
        );
        assert_eq!(
            sounding(TonePattern::Beeps, epoch, at(5_150)),
            (true, Some(at(5_300)))
        );
        assert_eq!(
            sounding(TonePattern::Steady, epoch, at(5_500)),
            (true, None)
        );
    }

    /// What the call hands an engine: a kid, a first counter, the key.
    fn registered(epoch: u8) -> Result<EngineKey, EngineKeyError> {
        Ok(EngineKey {
            engine: EngineId(1),
            kid: 1,
            counter: 1_000,
            key: key(epoch),
        })
    }

    fn not_keyed() -> Result<EngineKey, EngineKeyError> {
        Err(EngineKeyError::NotSending)
    }

    /// The node's answer to the CreateTransport the mic just sent, settled.
    fn transport_answer(matcher: &mut RequestMatcher, parameters: Value) -> Settled {
        let Request::CreateTransport { new_transport, .. } = matcher.take_outgoing()[0].clone()
        else {
            unreachable!()
        };
        let answer: ServerMessage = serde_json::from_value(json!({ "Transport": {
            "transport": new_transport.0, "parameters": parameters
        }}))
        .unwrap();
        matcher.handle(&answer);
        matcher.take_settled().remove(0)
    }

    /// A send transport's parameters as the node sends them, toward a port nobody answers on.
    fn transport_parameters() -> Value {
        let fingerprint = vec!["AB"; 32].join(":");
        json!({
            "id": "send",
            "ice_parameters": { "usernameFragment": "ufrag", "password": "password-password", "iceLite": true },
            "ice_candidates": [{ "foundation": "udpcandidate", "priority": 1, "address": "127.0.0.1", "port": 9, "type": "host", "protocol": "udp" }],
            "dtls_parameters": { "role": "auto", "fingerprints": [{ "algorithm": "sha-256", "value": fingerprint }] },
        })
    }

    fn router_capabilities() -> Value {
        serde_json::from_str(include_str!(
            "../../../media-engine/pylon-media/testdata/router_rtp_capabilities_opus.json"
        ))
        .unwrap()
    }

    #[test]
    fn the_send_transport_waits_for_a_ready_session_a_key_and_media_ready() {
        let mut mic = Mic::new(beeps());
        let mut matcher = RequestMatcher::default();
        let mut budget = TransportBudget::new();
        mic.sending_key(Some(key(0)));
        mic.media_ready(true);
        // The session is not ready yet.
        mic.begin(&mut matcher, &mut budget, || registered(0))
            .unwrap();
        assert!(matcher.take_outgoing().is_empty());

        let mut matcher = ready_matcher();
        let mut mic = Mic::new(beeps());
        mic.begin(&mut matcher, &mut budget, || registered(0))
            .unwrap();
        mic.sending_key(Some(key(0)));
        mic.begin(&mut matcher, &mut budget, || registered(0))
            .unwrap();
        assert!(
            matcher.take_outgoing().is_empty(),
            "keyed but media not ready"
        );
        mic.media_ready(true);
        mic.sending_key(None);
        mic.begin(&mut matcher, &mut budget, || registered(0))
            .unwrap();
        assert!(matcher.take_outgoing().is_empty(), "media ready but no key");
        mic.sending_key(Some(key(1)));
        mic.begin(&mut matcher, &mut budget, || registered(1))
            .unwrap();
        mic.begin(&mut matcher, &mut budget, || panic!("registered once"))
            .unwrap();
        let sent = matcher.take_outgoing();
        assert_eq!(sent.len(), 1);
        assert_eq!(budget.active_count(), 1);
        assert!(matches!(
            sent[0],
            Request::CreateTransport {
                direction: Direction::Send,
                ..
            }
        ));
        assert_eq!(mic.engine, Some(EngineId(1)));
    }

    #[test]
    fn a_refused_send_transport_ends_the_session() {
        let mut matcher = ready_matcher();
        let mut budget = TransportBudget::new();
        let mut mic = Mic::new(beeps());
        mic.sending_key(Some(key(0)));
        mic.media_ready(true);
        mic.begin(&mut matcher, &mut budget, || registered(0))
            .unwrap();
        let Request::CreateTransport { new_transport, .. } = matcher.take_outgoing()[0].clone()
        else {
            unreachable!()
        };
        let refusal: ServerMessage = serde_json::from_value(json!({ "Error": {
            "object": { "Transport": new_transport.0 }, "code": "Internal", "message": "no"
        }}))
        .unwrap();
        matcher.handle(&refusal);
        let settled = matcher.take_settled();
        assert!(mic.settled(&settled[0], &mut matcher, &mut budget).is_err());
        assert_eq!(budget.active_count(), 0);
    }

    #[test]
    fn a_microphone_the_call_has_no_key_for_is_an_error_not_an_unsealed_session() {
        // The member has no sending key (it never joined), whatever the mic was told: no engine
        // key, no transport, no session.
        let mut matcher = ready_matcher();
        let mut budget = TransportBudget::new();
        let mut mic = Mic::new(beeps());
        mic.set_router_capabilities(json!({}));
        mic.sending_key(Some(key(0)));
        mic.media_ready(true);
        let ended = mic.begin(&mut matcher, &mut budget, not_keyed);
        assert!(ended.unwrap_err().contains("no key"));
        assert!(matcher.take_outgoing().is_empty());
        assert!(mic.session.is_none());
    }

    #[test]
    fn a_key_withdrawn_while_the_transport_is_made_opens_the_session_paused() {
        let mut matcher = ready_matcher();
        let mut budget = TransportBudget::new();
        let mut mic = Mic::new(beeps());
        mic.set_router_capabilities(router_capabilities());
        mic.sending_key(Some(key(3)));
        mic.media_ready(true);
        mic.begin(&mut matcher, &mut budget, || registered(3))
            .unwrap();
        // The key goes while the node makes the transport.
        mic.sending_key(None);
        let answer = transport_answer(&mut matcher, transport_parameters());
        assert_eq!(mic.settled(&answer, &mut matcher, &mut budget), Ok(true));
        assert!(mic.session.is_some());
        assert!(mic.paused);
        assert!(matches!(mic.step, Step::Connecting { .. }));
        assert!(matches!(
            matcher.take_outgoing()[..],
            [Request::ConnectTransport { .. }]
        ));
        // A key comes back: the session sends again, as an open one would.
        mic.sending_key(Some(key(4)));
        assert!(!mic.paused);
        mic.close(&mut Call::new(42));
    }

    #[test]
    fn a_key_kept_while_the_transport_is_made_opens_the_session_sending() {
        let mut matcher = ready_matcher();
        let mut budget = TransportBudget::new();
        let mut mic = Mic::new(beeps());
        mic.set_router_capabilities(router_capabilities());
        mic.sending_key(Some(key(3)));
        mic.media_ready(true);
        mic.begin(&mut matcher, &mut budget, || registered(3))
            .unwrap();
        mic.sending_key(Some(key(4)));
        let answer = transport_answer(&mut matcher, transport_parameters());
        assert_eq!(mic.settled(&answer, &mut matcher, &mut budget), Ok(true));
        assert!(mic.session.is_some());
        assert!(!mic.paused);
        mic.close(&mut Call::new(42));
    }

    #[test]
    fn muted_before_its_transport_comes_it_opens_paused_and_only_the_unmute_lets_it_send() {
        let mut matcher = ready_matcher();
        let mut budget = TransportBudget::new();
        let mut mic = Mic::new(steady());
        mic.set_router_capabilities(router_capabilities());
        mic.set_muted(true);
        mic.sending_key(Some(key(3)));
        mic.media_ready(true);
        mic.begin(&mut matcher, &mut budget, || registered(3))
            .unwrap();
        let answer = transport_answer(&mut matcher, transport_parameters());
        assert_eq!(mic.settled(&answer, &mut matcher, &mut budget), Ok(true));
        assert!(mic.session.is_some());
        assert!(mic.paused);
        // A new key, or one gone and come back, is no unmute.
        for change in [Some(key(4)), None, Some(key(5))] {
            mic.sending_key(change);
            assert!(mic.paused);
        }
        mic.set_muted(false);
        assert!(!mic.paused);
        // Nor is an unmute a key.
        mic.set_muted(true);
        mic.sending_key(None);
        mic.set_muted(false);
        assert!(mic.paused);
        mic.sending_key(Some(key(6)));
        assert!(!mic.paused);
        mic.close(&mut Call::new(42));
    }

    #[test]
    fn muted_it_is_reported_as_not_speaking_whatever_its_input_makes() {
        let mut matcher = ready_matcher();
        let mut mic = Mic::new(steady());
        let epoch = Instant::now();
        mic.step = Step::Live {
            transport: LocalId(1),
            source: LocalId(2),
        };
        mic.epoch = Some(epoch);
        mic.event(MicEvent::Connected).unwrap();
        mic.speak(&mut matcher, epoch, true);
        assert_eq!(speaking(&mut matcher), vec![1]);
        mic.set_muted(true);
        mic.speak(&mut matcher, epoch, false);
        assert_eq!(speaking(&mut matcher), vec![0]);
        mic.set_muted(false);
        mic.speak(&mut matcher, epoch, false);
        assert_eq!(speaking(&mut matcher), vec![1]);
    }

    fn speaking(matcher: &mut RequestMatcher) -> Vec<u32> {
        matcher
            .take_outgoing()
            .into_iter()
            .filter_map(|request| match request {
                Request::SetSpeaking { flags } => Some(flags.0),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn speaking_follows_the_beeps_only_while_live_and_sent() {
        let mut matcher = ready_matcher();
        let mut mic = Mic::new(beeps());
        let epoch = Instant::now();
        // Not live: nothing to report, and nothing sent unless forced.
        mic.speak(&mut matcher, epoch, false);
        assert!(matcher.take_outgoing().is_empty());
        mic.step = Step::Live {
            transport: LocalId(1),
            source: LocalId(2),
        };
        mic.start_clock(epoch);
        // Live, but the transport has not connected: not speaking.
        mic.speak(&mut matcher, epoch + Duration::from_millis(5), true);
        assert_eq!(speaking(&mut matcher), vec![0]);
        assert_eq!(mic.deadline(), None);
        mic.event(MicEvent::Connected).unwrap();
        mic.speak(&mut matcher, epoch + Duration::from_millis(10), false);
        assert_eq!(speaking(&mut matcher), vec![1]);
        // Once per change.
        mic.speak(&mut matcher, epoch + Duration::from_millis(100), false);
        assert_eq!(speaking(&mut matcher), Vec::<u32>::new());
        mic.speak(&mut matcher, epoch + Duration::from_millis(300), false);
        assert_eq!(speaking(&mut matcher), vec![0]);
        mic.speak(&mut matcher, epoch + Duration::from_millis(1_000), false);
        assert_eq!(speaking(&mut matcher), vec![1]);
        // Paused for want of a key: silent.
        mic.paused = true;
        mic.speak(&mut matcher, epoch + Duration::from_millis(1_100), false);
        assert_eq!(speaking(&mut matcher), vec![0]);
        assert_eq!(mic.deadline(), None);
    }

    #[test]
    fn a_captured_microphone_speaks_as_its_chain_decides_and_not_by_the_encoders_voice() {
        let mut matcher = ready_matcher();
        let (_, source) = pylon_media::audio::pcm_queue(1, 4).unwrap();
        let chain_says = Speaking::default();
        let mut mic = Mic::new(MicInput::Captured {
            source: SharedSource::new(source),
            speaking: chain_says.clone(),
        });
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        mic.step = Step::Live {
            transport: LocalId(1),
            source: LocalId(2),
        };
        mic.epoch = Some(t0);
        mic.event(MicEvent::Connected).unwrap();
        mic.speak(&mut matcher, at(0), true);
        assert_eq!(speaking(&mut matcher), vec![0]);
        // The encoder's voice flag changes nothing.
        mic.event(MicEvent::Voice(true)).unwrap();
        mic.speak(&mut matcher, at(10), false);
        assert_eq!(speaking(&mut matcher), Vec::<u32>::new());
        // The chain's decision does, at once: its own hold is already in it.
        chain_says.set(true);
        mic.speak(&mut matcher, at(20), false);
        assert_eq!(speaking(&mut matcher), vec![1]);
        assert_eq!(mic.deadline(), None);
        chain_says.set(false);
        mic.speak(&mut matcher, at(300), false);
        assert_eq!(speaking(&mut matcher), vec![0]);
        // Paused for want of a key: silent whatever the chain says.
        chain_says.set(true);
        mic.paused = true;
        mic.speak(&mut matcher, at(1_000), false);
        assert_eq!(speaking(&mut matcher), Vec::<u32>::new());
        mic.paused = false;
        mic.speak(&mut matcher, at(1_010), false);
        assert_eq!(speaking(&mut matcher), vec![1]);
    }

    #[test]
    fn a_disconnected_transport_reports_not_speaking_once_until_it_is_back() {
        let mut matcher = ready_matcher();
        let mut mic = Mic::new(steady());
        let epoch = Instant::now();
        mic.step = Step::Live {
            transport: LocalId(1),
            source: LocalId(2),
        };
        mic.epoch = Some(epoch);
        mic.event(MicEvent::Connected).unwrap();
        mic.speak(&mut matcher, epoch, true);
        assert_eq!(speaking(&mut matcher), vec![1]);
        mic.event(MicEvent::IceState(IceState::Disconnected))
            .unwrap();
        for ms in [10, 20, 500] {
            mic.speak(&mut matcher, epoch + Duration::from_millis(ms), false);
        }
        assert_eq!(speaking(&mut matcher), vec![0]);
        // Checking is not back yet; connected is.
        mic.event(MicEvent::IceState(IceState::Checking)).unwrap();
        mic.speak(&mut matcher, epoch + Duration::from_millis(600), false);
        assert_eq!(speaking(&mut matcher), Vec::<u32>::new());
        mic.event(MicEvent::IceState(IceState::Connected)).unwrap();
        mic.speak(&mut matcher, epoch + Duration::from_millis(700), false);
        assert_eq!(speaking(&mut matcher), vec![1]);
    }

    #[test]
    fn leaving_pauses_and_reports_not_speaking_before_anything_closes() {
        let mut matcher = ready_matcher();
        let mut budget = TransportBudget::new();
        let mut mic = Mic::new(steady());
        mic.step = Step::Live {
            transport: LocalId(7),
            source: LocalId(9),
        };
        mic.epoch = Some(Instant::now());
        mic.event(MicEvent::Connected).unwrap();
        mic.speak(&mut matcher, Instant::now(), true);
        assert_eq!(speaking(&mut matcher), vec![1]);
        mic.silence(&mut matcher);
        assert!(mic.shutdown(&mut matcher, &mut budget).is_some());
        let sent = matcher.take_outgoing();
        assert!(matches!(sent[0], Request::SetSpeaking { flags } if flags.0 == 0));
        assert!(matches!(sent[1], Request::Close { node } if node == LocalId(9)));
        assert!(
            matches!(sent[2], Request::CloseTransport { transport } if transport == LocalId(7))
        );
        // A key coming now does not start it again.
        mic.sending_key(Some(key(5)));
        assert_eq!(mic.flags(Instant::now()), SpeakingFlags::default());
        assert_eq!(mic.deadline(), None);
    }

    #[test]
    fn leaving_closes_the_source_then_the_send_transport() {
        let mut matcher = ready_matcher();
        let mut budget = TransportBudget::new();
        let mut mic = Mic::new(beeps());
        assert_eq!(mic.shutdown(&mut matcher, &mut budget), None);
        assert!(matcher.take_outgoing().is_empty());

        let mut mic = Mic::new(beeps());
        mic.step = Step::Live {
            transport: LocalId(7),
            source: LocalId(9),
        };
        assert!(mic.shutdown(&mut matcher, &mut budget).is_some());
        let sent = matcher.take_outgoing();
        assert!(matches!(sent[0], Request::Close { node } if node == LocalId(9)));
        assert!(
            matches!(sent[1], Request::CloseTransport { transport } if transport == LocalId(7))
        );
        // Its session closing now is the leave, not a failure.
        assert_eq!(
            mic.event(MicEvent::Closed(pylon_media::CloseReason::Requested)),
            Ok(())
        );
    }

    #[test]
    fn the_source_closed_by_the_node_or_the_session_closing_ends_the_call() {
        let mut mic = Mic::new(beeps());
        mic.step = Step::Live {
            transport: LocalId(7),
            source: LocalId(9),
        };
        assert_eq!(mic.closed(&[LocalId(3)]), Ok(()));
        assert!(mic.closed(&[LocalId(9)]).is_err());
        assert!(
            mic.event(MicEvent::Closed(pylon_media::CloseReason::Error))
                .is_err()
        );
    }

    #[test]
    fn the_tones_next_change_is_one_instant_that_falls_due_and_moves_on_when_acted_on() {
        use crate::timers::{Pending, Phase, Timer, Timers};
        let mut matcher = ready_matcher();
        let mut mic = Mic::new(beeps());
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        mic.step = Step::Live {
            transport: LocalId(1),
            source: LocalId(2),
        };
        mic.start_clock(t0);
        mic.event(MicEvent::Connected).unwrap();
        // The first change is the end of the first beep, the same instant however often asked.
        let first = mic.deadline();
        std::thread::sleep(Duration::from_millis(2));
        assert_eq!(first, Some(at(300)));
        assert_eq!(mic.deadline(), first);
        // At that instant it is due, in the phase the session is in while attached.
        let phase = Phase {
            attached: true,
            ready: true,
        };
        let mut pending = Pending::default();
        pending.set(Timer::Speaking, mic.deadline().map(Instant::into_std));
        let timers = Timers::default();
        assert!(timers.due(&pending, phase, at(299).into_std()).is_empty());
        assert_eq!(
            timers.due(&pending, phase, at(300).into_std()),
            vec![(Timer::Speaking, at(300).into_std())]
        );
        // Acted on, the deadline is the next change (the beep starting again), not itself.
        mic.speak(&mut matcher, at(300), false);
        assert_eq!(mic.deadline(), Some(at(1_000)));
        assert_eq!(mic.deadline(), Some(at(1_000)));
        mic.speak(&mut matcher, at(1_000), false);
        assert_eq!(mic.deadline(), Some(at(1_300)));
        // Acted on late, it moves to the change after the moment it is acted on.
        mic.speak(&mut matcher, at(5_100), false);
        assert_eq!(mic.deadline(), Some(at(5_300)));
        // A steady tone never changes by itself.
        let mut steady = Mic::new(steady());
        steady.step = Step::Live {
            transport: LocalId(1),
            source: LocalId(2),
        };
        steady.start_clock(t0);
        steady.event(MicEvent::Connected).unwrap();
        assert_eq!(steady.deadline(), None);
    }

    #[test]
    fn switching_profile_speech_to_hifi_replaces_source_on_existing_transport() {
        let mut matcher = ready_matcher();
        let mut budget = TransportBudget::new();
        let mut mic = Mic::new(beeps());
        mic.set_router_capabilities(router_capabilities());
        mic.sending_key(Some(key(3)));
        mic.media_ready(true);
        mic.begin(&mut matcher, &mut budget, || registered(3))
            .unwrap();
        let answer = transport_answer(&mut matcher, transport_parameters());
        assert_eq!(mic.settled(&answer, &mut matcher, &mut budget), Ok(true));
        let Request::ConnectTransport { transport, .. } = matcher.take_outgoing()[0].clone() else {
            unreachable!()
        };
        let connected: ServerMessage =
            serde_json::from_value(json!({ "TransportConnected": { "transport": transport.0 } }))
                .unwrap();
        matcher.handle(&connected);
        let settled = matcher.take_settled().remove(0);
        assert_eq!(mic.settled(&settled, &mut matcher, &mut budget), Ok(true));
        let Request::CreateSource {
            new_node, replaces, ..
        } = matcher.take_outgoing()[0].clone()
        else {
            unreachable!()
        };
        assert_eq!(replaces, None);
        let created: ServerMessage = serde_json::from_value(json!({ "Source": {
            "node": new_node.0,
            "kind": { "type": "Microphone" }
        }}))
        .unwrap();
        matcher.handle(&created);
        let settled = matcher.take_settled().remove(0);
        assert_eq!(mic.settled(&settled, &mut matcher, &mut budget), Ok(true));
        matcher.take_outgoing();

        // Switch Speech -> HiFi: reuses the SAME send transport and sets `replaces: Some(new_node)`.
        mic.switch_profile(Profile::HiFi, None, &mut matcher)
            .unwrap();
        let out = matcher.take_outgoing();
        assert_eq!(out.len(), 1);
        assert_eq!(budget.active_count(), 1);
        match &out[0] {
            Request::CreateSource {
                transport: t2,
                kind,
                rtp_parameters,
                replaces: rep,
                ..
            } => {
                assert_eq!(*t2, transport);
                assert_eq!(*kind, SourceType::Microphone);
                assert_eq!(*rep, Some(new_node));
                let fmtp = &rtp_parameters["codecs"][0]["parameters"];
                assert_eq!(fmtp["sprop-stereo"], 1);
                assert_eq!(fmtp["usedtx"], 0);
                assert_eq!(rtp_parameters["encodings"][0]["maxBitrate"], 128_000);
            }
            other => panic!("expected CreateSource replacement, got {other:?}"),
        }
        mic.close(&mut Call::new(42));
    }

    fn source_being_created(
        matcher: &mut RequestMatcher,
        budget: &mut TransportBudget,
    ) -> (Mic, LocalId) {
        let mut mic = Mic::new(beeps());
        mic.set_router_capabilities(router_capabilities());
        mic.sending_key(Some(key(3)));
        mic.media_ready(true);
        mic.begin(matcher, budget, || registered(3)).unwrap();
        let made = transport_answer(matcher, transport_parameters());
        assert_eq!(mic.settled(&made, matcher, budget), Ok(true));
        let Request::ConnectTransport { transport, .. } = matcher.take_outgoing()[0].clone() else {
            unreachable!()
        };
        let connected: ServerMessage =
            serde_json::from_value(json!({ "TransportConnected": { "transport": transport.0 } }))
                .unwrap();
        matcher.handle(&connected);
        let settled = matcher.take_settled().remove(0);
        assert_eq!(mic.settled(&settled, matcher, budget), Ok(true));
        let node = take_create_source_bitrate(matcher)
            .expect("initial microphone CreateSource")
            .0;
        (mic, node)
    }

    fn take_create_source_bitrate(matcher: &mut RequestMatcher) -> Option<(LocalId, Value)> {
        matcher
            .take_outgoing()
            .into_iter()
            .find_map(|request| match request {
                Request::CreateSource {
                    new_node,
                    rtp_parameters,
                    ..
                } => Some((
                    new_node,
                    rtp_parameters["encodings"][0]["maxBitrate"].clone(),
                )),
                _ => None,
            })
    }

    fn answer_source_created(
        mic: &mut Mic,
        node: LocalId,
        matcher: &mut RequestMatcher,
        budget: &mut TransportBudget,
    ) {
        let created: ServerMessage = serde_json::from_value(json!({ "Source": {
            "node": node.0,
            "kind": { "type": "Microphone" }
        }}))
        .unwrap();
        matcher.handle(&created);
        let settled = matcher.take_settled().remove(0);
        assert_eq!(mic.settled(&settled, matcher, budget), Ok(true));
    }

    #[test]
    fn profile_chosen_while_source_is_being_created_is_applied_once_live() {
        let (mut matcher, mut budget) = (ready_matcher(), TransportBudget::new());
        let (mut mic, node) = source_being_created(&mut matcher, &mut budget);
        mic.switch_profile(Profile::HiFi, None, &mut matcher)
            .unwrap();
        answer_source_created(&mut mic, node, &mut matcher, &mut budget);
        let sent = take_create_source_bitrate(&mut matcher);
        // Choosing the same profile again while live also does nothing if already marked set.
        mic.switch_profile(Profile::HiFi, None, &mut matcher)
            .unwrap();
        let again = take_create_source_bitrate(&mut matcher);
        mic.close(&mut Call::new(42));
        assert_eq!(mic.profile, Profile::HiFi);
        assert!(
            sent.is_some() || again.is_some(),
            "Hi-Fi was selected while opening, yet the node only ever received the Speech source"
        );
    }

    #[test]
    fn profile_switched_and_reverted_within_one_round_trip_ends_on_last_choice() {
        let (mut matcher, mut budget) = (ready_matcher(), TransportBudget::new());
        let (mut mic, node) = source_being_created(&mut matcher, &mut budget);
        answer_source_created(&mut mic, node, &mut matcher, &mut budget);
        matcher.take_outgoing();
        mic.switch_profile(Profile::HiFi, None, &mut matcher)
            .unwrap();
        let (hifi_node, bitrate) = take_create_source_bitrate(&mut matcher).unwrap();
        assert_eq!(bitrate, 128_000);
        mic.switch_profile(Profile::Speech, None, &mut matcher)
            .unwrap();
        answer_source_created(&mut mic, hifi_node, &mut matcher, &mut budget);
        let reverted = take_create_source_bitrate(&mut matcher);
        mic.close(&mut Call::new(42));
        assert_eq!(mic.profile, Profile::Speech);
        assert!(
            reverted.is_some(),
            "Speech was selected while Hi-Fi source was opening, yet the node kept Hi-Fi"
        );
    }

    #[test]
    fn refused_profile_replacement_keeps_live_source_and_records_error() {
        let (mut matcher, mut budget) = (ready_matcher(), TransportBudget::new());
        let (mut mic, node) = source_being_created(&mut matcher, &mut budget);
        answer_source_created(&mut mic, node, &mut matcher, &mut budget);
        matcher.take_outgoing();
        mic.switch_profile(Profile::HiFi, None, &mut matcher)
            .unwrap();
        let (hifi_node, _) = take_create_source_bitrate(&mut matcher).unwrap();
        let refused: ServerMessage = serde_json::from_value(json!({
            "Error": {
                "object": { "Source": hifi_node.0 },
                "code": "InvalidArgument",
                "message": "stereo rejected"
            }
        }))
        .unwrap();
        matcher.handle(&refused);
        let settled = matcher.take_settled().remove(0);
        // Refusing a profile swap must not return Err (must not tear down the session).
        assert_eq!(mic.settled(&settled, &mut matcher, &mut budget), Ok(true));
        assert!(mic.is_live());
        assert_eq!(mic.profile(), Profile::Speech);
        let err = mic
            .take_profile_error()
            .expect("expected profile swap error");
        assert!(err.contains("stereo rejected"), "unexpected error: {err}");
        mic.close(&mut Call::new(42));
    }
}
