// Runtime `CallCommand::Set*` handlers for `VoiceSession`.

use std::time::Instant as StdInstant;

use pylon_voice_audio::{Device, EchoReference, InputMode, Profile, Settings as MicSettings};
use pylon_voice_signal::Snowflake;
use tokio::time::Instant;
use tracing::warn;

use super::{Fault, Link, SessionEvent, VoiceSession, voice_flags_frame};
use crate::{
    CallEvent, Notice,
    attenuation::AttenuationSettings,
    mic::{MicInput, SharedSource},
    settings::{CaptureSettings, stored_echo_reference, stored_input_mode},
};

impl VoiceSession {
    /// Applies effective mute/deafen (combining self and server flags) to local audio while
    /// keeping the local mic meter running when muted, and emits `CallEvent::AudioState`.
    pub(super) fn sync_audio_state(&mut self) {
        let silent = self.microphone_silenced();
        self.audio.set_muted(silent);
        if silent && self.local_sound {
            self.local_sound = false;
            self.emit_session_event(SessionEvent::LocalSound(false));
        }
        if let Some(mic) = &mut self.mic {
            mic.set_muted(silent);
            mic.speak(&mut self.matcher, Instant::now(), false);
        }
        let eff_deaf = self.deafened || self.server_deaf;
        self.media.set_deafened(eff_deaf);
        let now = StdInstant::now();
        if let Some(bus) = self.attenuation.set_deafened(eff_deaf, now) {
            self.media.set_stream_bus(bus.gain, bus.ramp);
        }
        self.sync_self_talking_attenuation(now);
        self.emit_ui(CallEvent::AudioState {
            muted: self.muted,
            deafened: self.deafened,
            server_muted: self.server_mute,
            server_deafened: self.server_deaf,
        });
    }

    pub(super) fn persist_settings(&self) {
        self.settings_store.set(self.settings.clone());
    }

    pub(super) fn sync_self_talking_attenuation(&mut self, now: StdInstant) {
        let can_transmit = !self.microphone_silenced()
            && !self.monitoring
            && (self.input_mode == InputMode::VoiceActivity || self.ptt_active);
        let effective = self.local_talking && can_transmit;
        if let Some(bus) = self.attenuation.set_self_talking(effective, now) {
            self.media.set_stream_bus(bus.gain, bus.ramp);
        }
    }

    pub(super) fn on_set_input_mode(&mut self, mode: InputMode) {
        self.input_mode = mode;
        self.audio.set_input_mode(mode);
        self.settings.audio.input_mode = stored_input_mode(mode);
        self.persist_settings();
        self.sync_self_talking_attenuation(StdInstant::now());
    }

    pub(super) fn on_set_ptt_active(&mut self, active: bool) {
        self.ptt_active = active;
        self.audio.set_ptt_active(active);
        self.sync_self_talking_attenuation(StdInstant::now());
    }

    pub(super) fn on_set_input_device(&mut self, device: Device) {
        self.settings.audio.input_device = device.to_string();
        self.audio.set_input_device(device);
        self.persist_settings();
    }

    pub(super) fn on_set_output_device(&mut self, device: Device) {
        self.settings.audio.output_device = device.to_string();
        self.audio.set_output_device(device);
        self.persist_settings();
    }

    pub(super) fn on_set_echo_reference(&mut self, reference: EchoReference) {
        self.echo_reference = reference;
        self.settings.audio.echo_reference = stored_echo_reference(reference);
        self.audio.set_echo_reference(reference);
        self.persist_settings();
    }

    pub(super) async fn on_set_mic_settings(
        &mut self,
        link: &mut Link,
        settings: MicSettings,
    ) -> Result<(), Fault> {
        let prev_profile = self.mic_profile;
        self.audio.set_settings(settings);
        self.settings.audio.apply_capture_settings(settings);
        self.persist_settings();
        if settings.profile != prev_profile {
            let channels = match settings.profile {
                Profile::Speech => 1,
                Profile::HiFi => 2,
            };
            let new_source = if matches!(self.microphone, Some(MicInput::Captured { .. })) {
                match self.audio.encoder_source(channels) {
                    Ok(pcm) => {
                        let shared = SharedSource::new(pcm);
                        if let Some(MicInput::Captured { source, .. }) = &mut self.microphone {
                            *source = shared.clone();
                        }
                        Some(shared)
                    }
                    Err(err) => {
                        warn!(%err, "failed to allocate encoder source for profile swap");
                        let mut reverted = settings;
                        reverted.profile = prev_profile;
                        self.audio.set_settings(reverted);
                        self.settings.audio.apply_capture_settings(reverted);
                        self.persist_settings();
                        self.emit_ui(CallEvent::Notice(Notice::HiFiFailed(err)));
                        return Ok(());
                    }
                }
            } else {
                None
            };
            self.mic_profile = settings.profile;
            if let Some(mic) = &mut self.mic {
                if let Err(err) =
                    mic.switch_profile(settings.profile, new_source, &mut self.matcher)
                {
                    warn!(%err, "microphone profile switch failed; keeping previous profile");
                    let _ = mic.take_profile_error();
                    self.mic_profile = prev_profile;
                    let mut reverted = settings;
                    reverted.profile = prev_profile;
                    self.audio.set_settings(reverted);
                    self.settings.audio.apply_capture_settings(reverted);
                    self.persist_settings();
                    self.emit_ui(CallEvent::Notice(Notice::HiFiFailed(err)));
                    return Ok(());
                }
                return self.flush(link).await;
            }
        }
        Ok(())
    }

    pub(super) fn on_set_monitor(&mut self, on: bool) {
        self.monitoring = on;
        self.audio.set_monitor(on);
        self.sync_self_talking_attenuation(StdInstant::now());
    }

    pub(super) fn on_set_master_volume(&mut self, volume: f32) {
        let clamped = if volume.is_finite() {
            volume.clamp(0.0, 2.0)
        } else {
            1.0
        };
        self.master_volume = clamped;
        self.settings.audio.master_volume = clamped;
        self.media.set_master_volume(clamped);
        self.persist_settings();
    }

    pub(super) fn on_set_peer_audio(&mut self, client_id: &Snowflake, gain: f32, muted: bool) {
        let clamped = if gain.is_finite() {
            gain.clamp(0.0, 2.0)
        } else {
            1.0
        };
        self.settings
            .set_peer_audio(&self.host, client_id.as_str(), clamped, muted);
        self.persist_settings();
        if let Some(id_u64) = client_id.as_u64() {
            self.peer_overrides.insert(id_u64, (clamped, muted));
            self.media.set_peer_audio(id_u64, clamped, muted);
            if let Some(bus) =
                self.attenuation
                    .set_peer_audio(id_u64, clamped, muted, StdInstant::now())
            {
                self.media.set_stream_bus(bus.gain, bus.ramp);
            }
        }
    }

    pub(super) fn on_set_stream_audio(&mut self, client_id: &Snowflake, gain: f32, muted: bool) {
        let clamped = if gain.is_finite() {
            gain.clamp(0.0, 2.0)
        } else {
            1.0
        };
        self.settings
            .set_stream_audio(&self.host, client_id.as_str(), clamped, muted);
        self.persist_settings();
        if let Some(id_u64) = client_id.as_u64() {
            self.stream_overrides.insert(id_u64, (clamped, muted));
            self.media.set_stream_audio(id_u64, clamped, muted);
        }
    }

    pub(super) fn on_set_stream_attenuation(&mut self, settings: AttenuationSettings) {
        let normalized = settings.normalized();
        self.settings.audio.attenuation = normalized;
        self.persist_settings();
        if let Some(bus) = self.attenuation.set_settings(normalized, StdInstant::now()) {
            self.media.set_stream_bus(bus.gain, bus.ramp);
        }
    }

    pub(super) async fn on_set_muted(&mut self, link: &mut Link, muted: bool) -> Result<(), Fault> {
        self.muted = muted;
        self.sync_audio_state();
        self.send_voice_state_update(link).await;
        self.emit_members(&link.directory);
        self.flush(link).await
    }

    pub(super) async fn on_set_deafened(
        &mut self,
        link: &mut Link,
        deafened: bool,
    ) -> Result<(), Fault> {
        self.deafened = deafened;
        self.sync_audio_state();
        self.send_voice_state_update(link).await;
        self.emit_members(&link.directory);
        self.flush(link).await
    }

    pub(super) async fn send_voice_state_update(&mut self, link: &mut Link) {
        let nonce = link.nonce();
        // Omit `channel_id` so toggling mute or deafen never reverts an in-flight channel switch.
        let frame = voice_flags_frame(self.muted, self.deafened, &nonce);
        if let Err(err) = link.send_events(frame).await {
            warn!(%err, "op 5 mute/deafen waits for the event bus");
        }
    }
}
