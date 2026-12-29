import { useState, useEffect } from 'react'
import { IconAlertTriangle, IconCircleCheck, IconDownload } from '@tabler/icons-react'
import BitrateWaveSlider from './BitrateWaveSlider'
import SettingsToggleRow from './SettingsToggleRow'
import {
  nativeVoiceSettingChanged,
  resetCameraCodecPreference,
  resetScreenCodecPreference
} from '../lib/soup'
import { nativeVoiceStatus } from '../lib/soup/nativeVoice'
import {
  NATIVE_SHARE_BITRATE_STOPS_MBPS,
  NATIVE_SHARE_DEFAULT_BITRATE_MBPS,
  nativeShareLimitMbps
} from '../lib/nativeShareBitrate'

// The keep-awake blocker is only wired up for Windows and Linux in main.
const supportsIdleInhibitor = window.api?.platform === 'win32' || window.api?.platform === 'linux'

// Last-loaded main-process settings, kept module-side so remounting the panel
// (e.g. switching back to the Advanced tab) seeds the toggles from the known
// values instead of null — otherwise the async load flashes the `?? fallback`
// state for a frame before it resolves. Updated on every successful load/toggle.
let cachedSettings = null
// Whether main said a native screen share can work here (Windows or Wayland, and a sidecar
// binary), which is when the bitrate limit row belongs: asked at each mount, cached like the
// settings above.
let cachedNativeShareShown = null
// Main's word on native voice (lib/soup/nativeVoice.js nativeVoiceStatus): whether the native
// media row belongs here (Windows or Linux, and a sidecar binary) and PYLON_NATIVE_VOICE as
// given. Asked at each mount, cached like the settings above.
let cachedNativeVoiceStatus = null

// Persists one main-process setting and keeps the module cache in step with it.
function saveAppSetting(key, value) {
  if (cachedSettings) cachedSettings[key] = value
  window.electron?.ipcRenderer?.send('set-app-settings', { [key]: value })
}

// What the "Native Media" row says while PYLON_NATIVE_VOICE decides voice in place of the switch
// (main/nativeVoiceSetting.js: on, off, or any other value, which is off); null while it does not.
function nativeVoiceOverrideNote(override) {
  if (override === 'on') {
    return 'PYLON_NATIVE_VOICE=on is set, so native voice is on whatever this switch says.'
  }
  if (override === 'off') {
    return 'PYLON_NATIVE_VOICE=off is set, so native voice is off whatever this switch says.'
  }
  if (override === 'invalid') {
    return 'PYLON_NATIVE_VOICE is set to something other than on or off, so native voice is off whatever this switch says.'
  }
  return null
}

// Advanced settings: hardware acceleration, keep system awake and diagnostic logs, then the
// native media row and the native share bitrate limit under a "Media" heading. The row is shown
// where main says native voice or a native share can work; the limit only where a native share
// can.
//   - Hardware acceleration: a Chromium startup flag the MAIN process applies
//     before app 'ready', so it's persisted main-side and needs a relaunch.
//   - Keep system awake: a power-save blocker main starts/stops on the fly.
//   - Native media: the one switch for a call's voice, the audio settings' microphone, received
//     video, share sound and screen shares, through the native media engine (nativeMedia in
//     app-settings.json; PYLON_NATIVE_VOICE and PYLON_NATIVE_SHARE override their own part).
//     Main reads it at each share (main/mediaEngine.js) and at each start of a voice process;
//     changed during a call, soup moves the call's voice to the other path without a leave, so
//     no relaunch. A share already running keeps its path until it is restarted.
//   - Native share bitrate limit: the most a native share may send, a slider over the
//     stops in lib/nativeShareBitrate.js (nativeShareMaxBitrateMbps in app-settings.json,
//     absent means the default). Main passes it on in the media engine's status at each
//     share, so it applies to the next share. Usable only while native media is on.
function AdvancedSettings() {
  // Seed from the cache so a remount shows the right state immediately; null
  // only on the very first mount, before the main process has ever answered.
  const seedHwAccel = cachedSettings ? cachedSettings.hardwareAcceleration !== false : null
  const [hwAccel, setHwAccel] = useState(seedHwAccel)
  // The value that's actually applied to the running process, so we can tell
  // the user a relaunch is pending when their toggle no longer matches it.
  const [appliedHwAccel, setAppliedHwAccel] = useState(seedHwAccel)
  const [preventSleep, setPreventSleep] = useState(
    cachedSettings ? cachedSettings.preventSleep === true : null
  )
  const [nativeMedia, setNativeMedia] = useState(
    cachedSettings ? cachedSettings.nativeMedia === true : null
  )
  const [nativeShareLimit, setNativeShareLimit] = useState(
    nativeShareLimitMbps(cachedSettings?.nativeShareMaxBitrateMbps)
  )
  const [nativeShareShown, setNativeShareShown] = useState(cachedNativeShareShown === true)
  const [nativeVoiceInfo, setNativeVoiceInfo] = useState(cachedNativeVoiceStatus)
  const [diagnosticsAvailable, setDiagnosticsAvailable] = useState(false)
  const [exportStatus, setExportStatus] = useState('idle')
  const [exportError, setExportError] = useState('')

  useEffect(() => {
    let cancelled = false
    window.electron?.ipcRenderer
      ?.invoke('get-app-settings')
      .then((settings) => {
        cachedSettings = settings || {}
        if (cancelled) return
        const enabled = settings?.hardwareAcceleration !== false
        setHwAccel(enabled)
        setAppliedHwAccel(enabled)
        setPreventSleep(settings?.preventSleep === true)
        setNativeMedia(settings?.nativeMedia === true)
        setNativeShareLimit(nativeShareLimitMbps(settings?.nativeShareMaxBitrateMbps))
      })
      .catch((error) => {
        console.error('[AdvancedSettings] Failed to load app settings:', error)
        if (cancelled) return
        setHwAccel(true)
        setAppliedHwAccel(true)
        setPreventSleep(false)
        setNativeMedia(false)
        setNativeShareLimit(NATIVE_SHARE_DEFAULT_BITRATE_MBPS)
      })
    return () => {
      cancelled = true
    }
  }, [])

  useEffect(() => {
    let cancelled = false
    window.api?.mediaEngine
      ?.available()
      .then((status) => {
        cachedNativeShareShown = status?.settingShown === true
        if (!cancelled) setNativeShareShown(cachedNativeShareShown)
      })
      .catch((error) => {
        console.error('[AdvancedSettings] Failed to ask about the native screen share:', error)
      })
    return () => {
      cancelled = true
    }
  }, [])

  useEffect(() => {
    let cancelled = false
    // Answers all off when main cannot be asked, so the row stays hidden.
    nativeVoiceStatus().then((status) => {
      cachedNativeVoiceStatus = status
      if (!cancelled) setNativeVoiceInfo(status)
    })
    return () => {
      cancelled = true
    }
  }, [])

  useEffect(() => {
    let cancelled = false
    window.api?.diagnostics
      ?.isAvailable()
      .then((available) => {
        if (!cancelled) setDiagnosticsAvailable(available === true)
      })
      .catch((error) => {
        console.error('[AdvancedSettings] Failed to check diagnostic log availability:', error)
      })
    return () => {
      cancelled = true
    }
  }, [])

  const togglePreventSleep = (enabled) => {
    setPreventSleep(enabled)
    if (cachedSettings) cachedSettings.preventSleep = enabled
    window.electron?.ipcRenderer?.send('set-idle-inhibitor', enabled)
  }

  const toggleNativeMedia = (enabled) => {
    setNativeMedia(enabled)
    saveAppSetting('nativeMedia', enabled)
    // Soup moves a call's voice to the path main's status now asks for, without a leave.
    nativeVoiceSettingChanged().catch((error) => {
      console.error('[AdvancedSettings] Native voice could not follow the setting:', error)
    })
  }
  const nativeMediaShown = nativeVoiceInfo?.settingShown === true || nativeShareShown
  const nativeVoiceNote = nativeVoiceOverrideNote(nativeVoiceInfo?.override)

  const changeNativeShareLimit = (mbps) => {
    setNativeShareLimit(mbps)
    saveAppSetting('nativeShareMaxBitrateMbps', mbps)
  }
  const nativeShareLimitDisabled = nativeMedia !== true

  const toggleHwAccel = (enabled) => {
    setHwAccel(enabled)
    saveAppSetting('hardwareAcceleration', enabled)
    // The set of available encoders is about to change, so a previously-learned
    // "AV1 is software → prefer H.264" verdict is stale — re-probe AV1 next share.
    resetScreenCodecPreference()
    // The camera's VP9/H.264 verdict is independent, but the same encoder
    // landscape change invalidates it too.
    resetCameraCodecPreference()
  }

  const relaunch = () => window.electron?.ipcRenderer?.send('relaunch-app')

  const exportLogs = async () => {
    setExportStatus('exporting')
    setExportError('')
    try {
      const result = await window.api.diagnostics.exportLogs()
      if (result?.ok) {
        setExportStatus('saved')
      } else if (result?.canceled) {
        setExportStatus('idle')
      } else {
        setExportStatus('error')
        setExportError(result?.error || 'The debug log could not be exported.')
      }
    } catch (error) {
      console.error('[AdvancedSettings] Diagnostic log export failed:', error)
      setExportStatus('error')
      setExportError(error?.message || 'The debug log could not be exported.')
    }
  }

  const needsRestart = hwAccel != null && appliedHwAccel != null && hwAccel !== appliedHwAccel

  return (
    <div className="settings-panel-card">
      <div className="settings-panel-header">
        <div>
          <h2>Advanced</h2>
          <p>Hardware acceleration, power behavior, and diagnostic tools.</p>
        </div>
      </div>

      <div className="settings-panel-group">
        <SettingsToggleRow
          id="hw-accel-toggle"
          label="Hardware Acceleration"
          checked={hwAccel ?? true}
          disabled={hwAccel == null}
          onChange={toggleHwAccel}
        >
          <p className="settings-section-desc">
            Use the GPU for video encoding and rendering. Leave on for the best screen-share
            performance. Turn off only if you see black frames, crashes, or graphical glitches,
            since this forces slower software encoding. Restarts the app.
          </p>
        </SettingsToggleRow>

        {needsRestart && (
          <div className="settings-section settings-restart-notice">
            <IconAlertTriangle size={18} stroke={2} />
            <span>Restart required to apply the hardware-acceleration change.</span>
            <button type="button" className="settings-restart-btn" onClick={relaunch}>
              Restart now
            </button>
          </div>
        )}

        {supportsIdleInhibitor && (
          <SettingsToggleRow
            id="prevent-sleep-toggle"
            label="Keep System Awake"
            checked={preventSleep ?? false}
            disabled={preventSleep == null}
            onChange={togglePreventSleep}
          >
            <p className="settings-section-desc">
              Stop your computer from going to sleep while Pylon is running, so long calls and
              screen shares aren&apos;t cut off by the idle timer. Your display can still turn off
              on its own schedule. Applies immediately.
            </p>
          </SettingsToggleRow>
        )}

        {diagnosticsAvailable && (
          <div className="settings-section settings-toggle-row">
            <div className="settings-toggle-copy">
              <label>Debug Logs</label>
              <p className="settings-section-desc">
                Export recent production warnings, errors, and crash details for troubleshooting.
              </p>
              <p
                className={`settings-diagnostic-export-status ${
                  exportStatus === 'error' ? 'error' : 'success'
                }`}
                role="status"
                aria-live="polite"
              >
                {exportStatus === 'saved' && 'Debug logs exported.'}
                {exportStatus === 'error' && exportError}
              </p>
            </div>
            <button
              type="button"
              className="settings-restart-btn"
              onClick={exportLogs}
              disabled={exportStatus === 'exporting'}
            >
              {exportStatus === 'saved' ? (
                <IconCircleCheck size={16} stroke={2} />
              ) : (
                <IconDownload size={16} stroke={2} />
              )}
              {exportStatus === 'exporting' ? 'Exporting…' : 'Export Logs'}
            </button>
          </div>
        )}
      </div>

      {nativeMediaShown && (
        <>
          <div className="theme-switcher-header">
            <h3>Media</h3>
          </div>

          <div className="settings-panel-group">
            <SettingsToggleRow
              id="native-media-toggle"
              label="Native Media (Experimental)"
              checked={nativeMedia ?? false}
              disabled={nativeMedia == null}
              onChange={toggleNativeMedia}
            >
              <p className="settings-section-desc">
                Handles your voice, received video and screen shares with Pylon&apos;s own native
                engine instead of the browser&apos;s, and falls back to the standard method
                automatically wherever something cannot run natively. Changing this during a call
                switches your voice over without leaving it, and the streams you are watching move
                over too, with a short freeze. If you are already streaming, restart the stream for
                the change to take effect. Your microphone and speaker are chosen separately for
                each method in Audio settings.
              </p>
              {nativeVoiceNote && <p className="settings-section-desc">{nativeVoiceNote}</p>}
            </SettingsToggleRow>

            {nativeShareShown && (
              <div
                className={`settings-section native-share-bitrate${
                  nativeShareLimitDisabled ? ' is-disabled' : ''
                }`}
              >
                <label htmlFor="native-share-bitrate-slider">Native Share Bitrate Limit</label>
                <p className="settings-section-desc">
                  The most your native screen share may send. Lower it if your game lags or loses
                  packets while you share; raise it for a sharper picture on a fast upload. Keep it
                  under about two thirds of your upload speed. If you are already streaming, restart
                  the stream for the change to take effect.
                </p>
                <div className="settings-volume-row native-share-bitrate-row">
                  <BitrateWaveSlider
                    id="native-share-bitrate-slider"
                    stops={NATIVE_SHARE_BITRATE_STOPS_MBPS}
                    value={nativeShareLimit}
                    defaultValue={NATIVE_SHARE_DEFAULT_BITRATE_MBPS}
                    unit="Mbps"
                    disabled={nativeShareLimitDisabled}
                    onChange={changeNativeShareLimit}
                  />
                  <span className="settings-volume-value">{nativeShareLimit} Mbps</span>
                </div>
              </div>
            )}
          </div>
        </>
      )}
    </div>
  )
}

export default AdvancedSettings
