/* eslint-disable react/prop-types -- The renderer does not use runtime PropTypes. */
import { useState, useEffect } from 'react'
import { IconMicrophone, IconHeadphones } from '@tabler/icons-react'
import VolumeGateMeter from './VolumeGateMeter'
import SettingsToggleRow from './SettingsToggleRow'
import { deviceMenu, deviceName, storedDevice } from './nativeVoiceAudio'
import { useNativeVoiceMic } from './useNativeVoiceMic'

// The keys a native voice device choice is stored under, apart from the browser's (whose ids
// are Chromium's own and mean nothing to the voice process): the OS's device id, and its name
// for when the device is not there to name itself.
const NATIVE_DEVICE_KEYS = {
  input: { list: 'inputs', id: 'nativeInputDeviceId', name: 'nativeInputDeviceName' },
  output: { list: 'outputs', id: 'nativeOutputDeviceId', name: 'nativeOutputDeviceName' }
}

// One device menu of the voice process's lists (nativeVoiceAudio.js deviceMenu).
function NativeDeviceSelect({ menu, value, onChange }) {
  return (
    <select value={value} onChange={(e) => onChange(e.target.value)}>
      {menu.options.map((option) => (
        <option key={option.value} value={option.value}>
          {option.label}
        </option>
      ))}
    </select>
  )
}

// Under a native device menu while its stored device is not in the voice process's list.
function UnavailableDeviceNote() {
  return (
    <p className="settings-section-desc" style={{ marginTop: 8 }}>
      This device is unavailable right now, so your default device is used until it comes back.
    </p>
  )
}

function AudioSettings({ micSettings, updateMicSettings }) {
  const [audioDevices, setAudioDevices] = useState([])
  const [outputDevices, setOutputDevices] = useState([])
  const [draftSettings, setDraftSettings] = useState(micSettings)
  // With native voice on, the device menus list the voice process's devices and the meter and
  // Test Mic run on it; otherwise everything below is the browser's, as before.
  const nativeVoice = useNativeVoiceMic(draftSettings)
  const nativeLists = nativeVoice.shownMode === 'native'

  useEffect(() => {
    const getDevices = async () => {
      try {
        const devices = await navigator.mediaDevices.enumerateDevices()
        // On Windows, Chromium adds two audio pseudo-devices that alias a real
        // device already in the list: 'default' (labelled "Default - <name>")
        // and 'communications'. The "Default Device" option below is already
        // the 'default' entry, so listing these puts the same speakers in the
        // dropdown three times under three names.
        const real = devices.filter(
          (device) => device.deviceId !== 'default' && device.deviceId !== 'communications'
        )
        setAudioDevices(real.filter((device) => device.kind === 'audioinput'))
        setOutputDevices(real.filter((device) => device.kind === 'audiooutput'))
      } catch (err) {
        console.error('[AudioSettings] Failed to enumerate devices:', err)
      }
    }

    getDevices()
  }, [])

  const updateDraft = (changes) => {
    setDraftSettings((prev) => ({ ...prev, ...changes }))
  }

  const nativeMenu = (side) => {
    const keys = NATIVE_DEVICE_KEYS[side]
    return deviceMenu(
      nativeVoice.devices?.[keys.list] ?? null,
      draftSettings[keys.id],
      draftSettings[keys.name]
    )
  }

  // A native device chosen: its id, and its name from the list (or the one already stored with
  // it, for a stored device that is not there); none for the default.
  const chooseNativeDevice = (side, id) => {
    const keys = NATIVE_DEVICE_KEYS[side]
    const name =
      deviceName(nativeVoice.devices?.[keys.list], id, {
        id: draftSettings[keys.id],
        name: draftSettings[keys.name]
      }) ?? deviceName(null, id, { id: micSettings[keys.id], name: micSettings[keys.name] })
    updateDraft({ [keys.id]: id, [keys.name]: name })
  }
  const nativeOutputMenu = nativeLists ? nativeMenu('output') : null
  const nativeInputMenu = nativeLists ? nativeMenu('input') : null

  const isDirty = JSON.stringify(draftSettings) !== JSON.stringify(micSettings)

  // Switched off, nothing is lowered, so the amount and whose talking counts
  // have nothing to choose.
  const attenuationOff = draftSettings.streamAttenuationEnabled !== true
  const attenuationAmount = draftSettings.streamAttenuation ?? 50

  const handleApply = () => {
    updateMicSettings(draftSettings)
  }

  const handleCancel = () => {
    setDraftSettings(micSettings)
  }

  return (
    <div className="settings-panel-card">
      <div className="settings-panel-header">
        <div>
          <h2>Audio</h2>
          <p>Adjust microphone capture, playback output, and audio processing.</p>
        </div>
      </div>

      <div className="settings-panel-group">
        <div className="settings-section">
          <label>Output Device</label>
          <p className="settings-section-desc">
            Choose which speakers or headphones other people&apos;s audio plays through.
          </p>
          <div className="settings-select-row">
            <IconHeadphones size={18} stroke={2} />
            {nativeOutputMenu ? (
              <NativeDeviceSelect
                menu={nativeOutputMenu}
                value={storedDevice(draftSettings.nativeOutputDeviceId)}
                onChange={(id) => chooseNativeDevice('output', id)}
              />
            ) : (
              <select
                value={draftSettings.outputDeviceId || 'default'}
                onChange={(e) => updateDraft({ outputDeviceId: e.target.value })}
              >
                <option value="default">Default Device</option>
                {outputDevices.map((device) => (
                  <option key={device.deviceId} value={device.deviceId}>
                    {device.label || `Audio Output ${device.deviceId.slice(0, 8)}`}
                  </option>
                ))}
              </select>
            )}
          </div>
          {nativeOutputMenu?.unavailable && <UnavailableDeviceNote />}
        </div>

        <div className="settings-section">
          <label>Output Volume</label>
          <p className="settings-section-desc">
            Master playback level applied to everyone you hear.
          </p>
          <div className="settings-volume-row">
            <input
              type="range"
              min="0"
              max="100"
              step="1"
              value={draftSettings.outputVolume ?? 100}
              onChange={(e) => updateDraft({ outputVolume: Number(e.target.value) })}
              className="settings-volume-slider"
            />
            <span className="settings-volume-value">{draftSettings.outputVolume ?? 100}%</span>
          </div>
        </div>
      </div>

      <div className="theme-switcher-header">
        <h3>Microphone</h3>
      </div>

      <div className="settings-panel-group">
        <div className="settings-section">
          <label>Input Device</label>
          <div className="settings-select-row">
            <IconMicrophone size={18} stroke={2} />
            {nativeInputMenu ? (
              <NativeDeviceSelect
                menu={nativeInputMenu}
                value={storedDevice(draftSettings.nativeInputDeviceId)}
                onChange={(id) => chooseNativeDevice('input', id)}
              />
            ) : (
              <select
                value={draftSettings.deviceId || 'default'}
                onChange={(e) => updateDraft({ deviceId: e.target.value })}
              >
                <option value="default">Default Device</option>
                {audioDevices.map((device) => (
                  <option key={device.deviceId} value={device.deviceId}>
                    {device.label || `Audio Input ${device.deviceId.slice(0, 8)}`}
                  </option>
                ))}
              </select>
            )}
          </div>
          {nativeInputMenu?.unavailable && <UnavailableDeviceNote />}
        </div>

        <SettingsToggleRow
          id="useVolumeGate"
          label="Use Voice Gate"
          checked={draftSettings.useVolumeGate}
          onChange={(checked) => updateDraft({ useVolumeGate: checked })}
        >
          <p className="settings-section-desc">
            Silences your mic when ambient noise falls below a set level, cutting background sound
            between words.
          </p>
        </SettingsToggleRow>

        <div className="settings-section">
          <label>Voice Gate Threshold</label>
          <p className="settings-section-desc">
            Drag the bar to set the cut-off level. Audio below the marker is filtered out.
            {!draftSettings.useVolumeGate &&
              ' Enable the volume gate above to apply this during calls.'}
          </p>
          <VolumeGateMeter
            mode={nativeVoice.mode}
            session={nativeVoice.session}
            inCall={nativeVoice.inCall}
            gateEnabled={draftSettings.useVolumeGate}
            threshold={draftSettings.volumeGateThreshold}
            onThresholdChange={(value) => updateDraft({ volumeGateThreshold: value })}
            micSettings={draftSettings}
          />
        </div>

        {/* RNNoise and the browser's noise suppression are mutually exclusive: turning one on
            turns the other off. */}
        <SettingsToggleRow
          id="useRnnoise"
          label="AI Noise Suppression (Recommended)"
          checked={draftSettings.useRnnoise}
          onChange={(checked) =>
            updateDraft(
              checked ? { useRnnoise: true, noiseSuppression: false } : { useRnnoise: false }
            )
          }
        >
          <p className="settings-section-desc">
            Uses a voice-trained model to strip keyboard/typing sounds and steady background noise
            while letting your voice through. More effective than basic noise suppression for
            typing. Enabling this turns off basic Noise Suppression. Pair with a low Voice Gate for
            the best experience.
          </p>
        </SettingsToggleRow>

        <SettingsToggleRow
          id="noiseSuppression"
          label="Standard Noise Suppression"
          checked={draftSettings.noiseSuppression}
          onChange={(checked) =>
            updateDraft(
              checked ? { noiseSuppression: true, useRnnoise: false } : { noiseSuppression: false }
            )
          }
        >
          <p className="settings-section-desc">
            Basic filtering of steady background noise such as fans, air conditioning, and keyboard
            clicks. Enabling this turns off AI Noise Suppression.
          </p>
        </SettingsToggleRow>

        <SettingsToggleRow
          id="echoCancellation"
          label="Echo Cancellation"
          checked={draftSettings.echoCancellation}
          onChange={(checked) => updateDraft({ echoCancellation: checked })}
        >
          <p className="settings-section-desc">
            Removes echoes caused by your speakers being picked up by your microphone.
          </p>
          <p className="settings-section-desc">
            PLEASE NOTE: This feature can interfere with the microphone test above.
          </p>
        </SettingsToggleRow>

        <SettingsToggleRow
          id="autoGainControl"
          label="Auto Gain Control"
          checked={draftSettings.autoGainControl}
          onChange={(checked) => updateDraft({ autoGainControl: checked })}
        >
          <p className="settings-section-desc">
            Automatically adjusts microphone volume to maintain a consistent input level.
          </p>
        </SettingsToggleRow>

        {/* Music-grade Opus; bypasses the speech-tuned processing above. */}
        <SettingsToggleRow
          id="hifiVoice"
          label="Hi-Fi Voice"
          checked={draftSettings.hifiVoice === true}
          onChange={(checked) => updateDraft({ hifiVoice: checked })}
        >
          <p className="settings-section-desc">
            Higher-quality stereo audio for music (uses more bandwidth).{' '}
            <strong>
              Echo cancellation, noise suppression, and auto gain control are bypassed while this is
              on.
            </strong>
          </p>
        </SettingsToggleRow>
      </div>

      <div className="theme-switcher-header">
        <h3>Streams</h3>
      </div>

      <div className="settings-panel-group">
        <SettingsToggleRow
          id="streamAttenuationEnabled"
          label="Stream Attenuation"
          checked={!attenuationOff}
          onChange={(checked) => updateDraft({ streamAttenuationEnabled: checked })}
        >
          <p className="settings-section-desc">
            Lowers the audio of streams you&apos;re watching while someone talks.
          </p>
        </SettingsToggleRow>

        <div className="settings-section stream-attenuation-row">
          <label>Amount</label>
          <div className="settings-volume-row">
            <input
              type="range"
              min="0"
              max="100"
              step="1"
              value={attenuationAmount}
              disabled={attenuationOff}
              onChange={(e) => updateDraft({ streamAttenuation: Number(e.target.value) })}
              className="settings-volume-slider"
            />
            <span className="settings-volume-value">{attenuationAmount}%</span>
          </div>
        </div>

        <SettingsToggleRow
          id="streamAttenuationOthers"
          label="When others speak"
          className="stream-attenuation-row"
          checked={draftSettings.streamAttenuationOthers !== false}
          disabled={attenuationOff}
          onChange={(checked) => updateDraft({ streamAttenuationOthers: checked })}
        />

        <SettingsToggleRow
          id="streamAttenuationSelf"
          label="When I speak"
          className="stream-attenuation-row"
          checked={draftSettings.streamAttenuationSelf === true}
          disabled={attenuationOff}
          onChange={(checked) => updateDraft({ streamAttenuationSelf: checked })}
        >
          <p className="settings-section-desc">
            Best with headphones: through speakers, the stream&apos;s own sound reaches your mic and
            counts as you talking.
          </p>
        </SettingsToggleRow>
      </div>

      {isDirty && (
        <div className="settings-status">
          <span>You have unsaved changes</span>
          <div className="settings-status-actions">
            <button className="settings-cancel-btn" onClick={handleCancel}>
              Cancel
            </button>
            <button className="settings-apply-btn" onClick={handleApply}>
              Apply
            </button>
          </div>
        </div>
      )}
    </div>
  )
}

export default AudioSettings
