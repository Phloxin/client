// The microphone settings, as the Electron client has them (context/SettingsContext.jsx) and as
// its audio profile lets them act (lib/micAudioProfile.js).

use crate::gate::DEFAULT_GATE_THRESHOLD;

/// The microphone's audio profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Profile {
    /// Speech: the user's own switches decide.
    #[default]
    Speech,
    /// Hi-Fi Voice: music, so the speech-tuned processing is off whatever the switches say (echo
    /// cancellation, noise suppression and gain control); the gate and the gain still apply.
    HiFi,
}

/// Which noise suppression the settings ask for, as one choice: the Electron client's two
/// switches are exclusive in its settings page.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum NoiseSuppression {
    Off,
    /// RNNoise ("AI Noise Suppression").
    #[default]
    Rnnoise,
    /// WebRTC's own suppressor ("Standard Noise Suppression"), as Chromium runs it.
    Standard,
}

/// The settings, one plain struct. `Default` is the Electron client's defaults.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    pub profile: Profile,
    /// `echoCancellation`, off by default.
    pub echo_cancellation: bool,
    /// `useRnnoise` ("AI Noise Suppression"), on by default.
    pub noise_suppression: bool,
    /// `noiseSuppression` ("Standard Noise Suppression"), off by default. It runs only while
    /// RNNoise is off, as in the Electron client.
    pub standard_noise_suppression: bool,
    /// `autoGainControl`, off by default.
    pub gain_control: bool,
    /// `useVolumeGate`, off by default.
    pub gate: bool,
    /// `volumeGateThreshold` on the speech level scale (0…100 for −60…−5 dBFS), 15 by default.
    pub gate_threshold: f32,
    /// A gain after gain control and before the gate, dB. The Electron client has none: 0.
    pub mic_gain_db: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            profile: Profile::Speech,
            echo_cancellation: false,
            noise_suppression: true,
            standard_noise_suppression: false,
            gain_control: false,
            gate: false,
            gate_threshold: DEFAULT_GATE_THRESHOLD,
            mic_gain_db: 0.0,
        }
    }
}

/// Which stages the settings run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stages {
    pub echo_cancellation: bool,
    /// RNNoise.
    pub noise_suppression: bool,
    /// WebRTC's suppressor.
    pub standard_noise_suppression: bool,
    pub gain_control: bool,
    pub gate: bool,
}

impl Settings {
    /// The defaults with `profile`.
    pub fn for_profile(profile: Profile) -> Self {
        Settings {
            profile,
            ..Settings::default()
        }
    }

    /// The noise suppression asked for, as one choice.
    pub fn noise_suppression_choice(&self) -> NoiseSuppression {
        if self.noise_suppression {
            NoiseSuppression::Rnnoise
        } else if self.standard_noise_suppression {
            NoiseSuppression::Standard
        } else {
            NoiseSuppression::Off
        }
    }

    /// Sets both noise switches from one choice.
    pub fn set_noise_suppression(&mut self, choice: NoiseSuppression) {
        self.noise_suppression = choice == NoiseSuppression::Rnnoise;
        self.standard_noise_suppression = choice == NoiseSuppression::Standard;
    }

    /// What runs: the profile's word over the switches.
    pub fn stages(&self) -> Stages {
        let voice = self.profile == Profile::Speech;
        Stages {
            echo_cancellation: voice && self.echo_cancellation,
            noise_suppression: voice && self.noise_suppression,
            standard_noise_suppression: voice
                && self.standard_noise_suppression
                && !self.noise_suppression,
            gain_control: voice && self.gain_control,
            gate: self.gate,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_the_electron_clients_and_hifi_turns_the_speech_processing_off() {
        let speech = Settings::default();
        assert_eq!(
            speech.stages(),
            Stages {
                echo_cancellation: false,
                noise_suppression: true,
                standard_noise_suppression: false,
                gain_control: false,
                gate: false
            }
        );
        assert_eq!(speech.gate_threshold, 15.0);
        assert_eq!(speech.mic_gain_db, 0.0);
        let all = Settings {
            echo_cancellation: true,
            gain_control: true,
            gate: true,
            standard_noise_suppression: true,
            ..Settings::for_profile(Profile::HiFi)
        };
        assert_eq!(
            all.stages(),
            Stages {
                echo_cancellation: false,
                noise_suppression: false,
                standard_noise_suppression: false,
                gain_control: false,
                gate: true
            }
        );
    }

    #[test]
    fn standard_noise_suppression_runs_only_while_rnnoise_is_off() {
        let mut settings = Settings {
            standard_noise_suppression: true,
            ..Settings::default()
        };
        assert!(!settings.stages().standard_noise_suppression);
        assert_eq!(
            settings.noise_suppression_choice(),
            NoiseSuppression::Rnnoise
        );
        for choice in [
            NoiseSuppression::Off,
            NoiseSuppression::Rnnoise,
            NoiseSuppression::Standard,
        ] {
            settings.set_noise_suppression(choice);
            assert_eq!(settings.noise_suppression_choice(), choice);
            let stages = settings.stages();
            assert_eq!(
                (stages.noise_suppression, stages.standard_noise_suppression),
                (
                    choice == NoiseSuppression::Rnnoise,
                    choice == NoiseSuppression::Standard
                )
            );
        }
    }
}
