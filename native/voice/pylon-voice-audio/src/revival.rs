// A device stream's way back after it ended.
//
// A call never ends because a device went. A stream on the default follows the default by itself
// (the backends move it, or wait while there is none). A stream that ended (its device, named by
// id, went away; or it failed) is opened again once the device list offers what it needs: the
// same id, or a default for a stream on the default. Attempts that fail back off from 250 ms to
// 8 s and stay at 8 s; each change of state is told once (`ReopenNote`). A stream that ends
// within `QUICK_END` of being opened again is not opened again at once: its failures carry on,
// with their backoff, and it is told once that it keeps ending, not each time; one that ran longer
// starts again from the first wait.

use std::time::{Duration, Instant};

use audio_capture_core::{Device, DeviceList};

/// The wait before the first attempt to open a stream again, doubled after each attempt that
/// fails up to the longest.
const RETRY_FIRST: Duration = Duration::from_millis(250);
const RETRY_LONGEST: Duration = Duration::from_secs(8);
/// A stream opened again that ends sooner than this counts as an open that failed: its backoff
/// goes on. One that runs this long is back for good.
pub const QUICK_END: Duration = Duration::from_secs(5);

/// Which way a device stream goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Way {
    Input,
    Output,
    /// The input on the output device that feeds the echo canceller (the `loopback` reference).
    Reference,
    /// The OS's device list, not a stream.
    Devices,
}

impl Way {
    pub fn as_str(self) -> &'static str {
        match self {
            Way::Input => "input",
            Way::Output => "output",
            Way::Reference => "reference",
            Way::Devices => "devices",
        }
    }
}

/// Where a stream's way back stands, as told.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReopenState {
    /// It ended: the microphone sends nothing, the playout discards, until it is back.
    Down,
    /// It keeps ending soon after it opens; `ran_ms` the last time.
    Unstable { ran_ms: u64 },
    /// The list does not offer its device; `unlisted` when no list ever did (it is then tried on
    /// each change of the list).
    WaitingForDevice { unlisted: bool },
    /// An attempt failed with an error other than the one told last.
    Retrying,
    /// Opened again on `device_id`, after `down_ms`; `stable` when told late, once a stream that
    /// kept ending stayed up.
    Reopened {
        device_id: Option<String>,
        down_ms: u64,
        stable: bool,
    },
}

/// One change of a stream's way back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReopenNote {
    pub way: Way,
    /// The device the stream opens on.
    pub device: Device,
    pub state: ReopenState,
    /// Why it went down.
    pub reason: Option<String>,
    /// Attempts in a row that failed (with `Reopened`: the attempts it took).
    pub attempts: u32,
    /// The last attempt's error.
    pub error: Option<String>,
}

/// The wait after `failures` (at least one) attempts in a row that failed: 250 ms after the
/// first, doubling, at most 8 s.
pub fn retry_delay(failures: u32) -> Duration {
    RETRY_FIRST
        .saturating_mul(1 << failures.saturating_sub(1).min(6))
        .min(RETRY_LONGEST)
}

/// Whether `list` offers what a stream on `device` going `way` opens on: the device with that id
/// (an output's, for the loopback), or a default of its kind.
pub fn usable(device: &Device, way: Way, list: &DeviceList) -> bool {
    let devices = match way {
        Way::Input => &list.inputs,
        Way::Output | Way::Reference => &list.outputs,
        Way::Devices => return false,
    };
    match device {
        Device::Id(id) => devices.iter().any(|d| d.id == *id),
        Device::Default => devices.iter().any(|d| d.is_default),
        Device::DefaultCommunications => devices.iter().any(|d| d.is_default_communications),
    }
}

/// A stream that ended and is to be opened again.
#[derive(Debug, Clone, PartialEq)]
pub struct Down {
    pub since: Instant,
    pub reason: String,
    /// Attempts in a row that failed, and the error of the last.
    pub failures: u32,
    pub error: Option<String>,
    pub next_try: Instant,
    /// The list was known not to offer the device when last looked at, and that was told.
    pub waiting: bool,
    /// One attempt is owed to a device no list offers: given when the stream ends and on each
    /// change of the list, spent by the attempt.
    pub unlisted_try: bool,
    /// It keeps ending soon after it opens, and that was told: its opens and ends are not, until
    /// it stays up.
    pub unstable: bool,
    /// An open is under way on a thread of its own.
    pub opening: bool,
}

/// A stream opened again, until it has run `QUICK_END`: the down it came back from, which goes
/// on if it ends before then.
#[derive(Debug, Clone, PartialEq)]
struct Probation {
    at: Instant,
    device_id: Option<String>,
    down: Down,
}

/// What to do about a stream that is down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Open,
    /// Not before then.
    WaitUntil(Instant),
    /// Not until the device list offers the device.
    WaitForDevice,
    /// An open is under way: nothing until it is done.
    Opening,
}

/// One device stream's way back after it ended: the device it opens on, whether it is down, and
/// what the device list said of it last. The decisions are made here; the devices carry them
/// out.
///
/// A device is waited for while the list does not offer it, and tried at once when it does. A
/// name no list has ever offered can still open: a sink's name as a microphone captures its
/// monitor, which the list of inputs leaves out. Its absence from the list says nothing, so such
/// a name is tried once when its stream ends and once on each change of the list, and waits in
/// between: bounded by how often the list changes, never a loop of its own.
#[derive(Debug, Clone)]
pub struct Revival {
    pub device: Device,
    pub way: Way,
    pub down: Option<Down>,
    /// Opened again, and not yet for `QUICK_END`.
    probation: Option<Probation>,
    /// Whether the device list offered the device when last looked at; `None` before any list.
    offered: Option<bool>,
    /// Whether any list has offered it.
    ever_offered: bool,
}

impl Revival {
    pub fn new(device: Device, way: Way) -> Self {
        Revival {
            device,
            way,
            down: None,
            probation: None,
            offered: None,
            ever_offered: false,
        }
    }

    /// A device named by id that a list was seen without, and that no list ever offered.
    fn unlisted(&self) -> bool {
        matches!(self.device, Device::Id(_)) && self.offered == Some(false) && !self.ever_offered
    }

    fn line(&self, state: ReopenState) -> ReopenNote {
        self.line_of(state, self.down.as_ref())
    }

    fn line_of(&self, state: ReopenState, down: Option<&Down>) -> ReopenNote {
        ReopenNote {
            way: self.way,
            device: self.device.clone(),
            state,
            reason: down.map(|down| down.reason.clone()),
            attempts: down.map_or(0, |down| down.failures),
            error: down.and_then(|down| down.error.clone()),
        }
    }

    /// The stream ended at `now` for `reason`: it is tried again at once if the device is there,
    /// or if no list ever offered it. The note to tell, once. One opened again that ends within
    /// `QUICK_END` is an attempt that failed: it waits its backoff, and only the first such end
    /// is told.
    pub fn ended(&mut self, now: Instant, reason: String) -> Option<ReopenNote> {
        if self.down.is_some() {
            return None;
        }
        let unlisted_try = self.unlisted();
        if let Some(probation) = self.probation.take()
            && now.saturating_duration_since(probation.at) < QUICK_END
        {
            let told = probation.down.unstable;
            let failures = probation.down.failures + 1;
            self.down = Some(Down {
                reason,
                failures,
                next_try: now + retry_delay(failures),
                waiting: false,
                unlisted_try,
                unstable: true,
                opening: false,
                ..probation.down
            });
            if told {
                return None;
            }
            let ran_ms = now.saturating_duration_since(probation.at).as_millis() as u64;
            return Some(self.line(ReopenState::Unstable { ran_ms }));
        }
        self.down = Some(Down {
            since: now,
            reason,
            failures: 0,
            error: None,
            next_try: now,
            waiting: false,
            unlisted_try,
            unstable: false,
            opening: false,
        });
        Some(self.line(ReopenState::Down))
    }

    /// An open was handed to a thread of its own: nothing more until it is done.
    pub fn opening(&mut self) {
        if let Some(down) = &mut self.down {
            down.opening = true;
        }
    }

    /// What to do now, with `list` the device list if one is known.
    pub fn step(&self, list: Option<&DeviceList>, now: Instant) -> Step {
        let Some(down) = &self.down else {
            return Step::WaitForDevice;
        };
        if down.opening {
            return Step::Opening;
        }
        if list.is_some_and(|list| !usable(&self.device, self.way, list)) && !down.unlisted_try {
            return Step::WaitForDevice;
        }
        if now >= down.next_try {
            Step::Open
        } else {
            Step::WaitUntil(down.next_try)
        }
    }

    /// The instant a loop should wake for this stream's next attempt, if one is to be timed.
    /// An attempt that is due gives the instant it fell due, which is the same on every call and
    /// already behind `now`: an instant taken afresh would always be ahead of the `now` the loop
    /// acts on, and the loop would be woken for it without ever finding it due.
    pub fn retry_at(&self, list: Option<&DeviceList>, now: Instant) -> Option<Instant> {
        match self.step(list, now) {
            Step::Open => self.down.as_ref().map(|down| down.next_try),
            Step::WaitUntil(at) => Some(at),
            // An open under way comes back with a note.
            Step::WaitForDevice | Step::Opening => None,
        }
    }

    /// An attempt at `now` failed with `error`: the next waits longer, and an unlisted device's
    /// try is spent. A note only when the error is not the one told last.
    pub fn failed(&mut self, now: Instant, error: String) -> Option<ReopenNote> {
        let down = self.down.as_mut()?;
        down.opening = false;
        down.failures += 1;
        down.next_try = now + retry_delay(down.failures);
        down.unlisted_try = false;
        if down.error.as_deref() == Some(error.as_str()) {
            return None;
        }
        down.error = Some(error);
        Some(self.line(ReopenState::Retrying))
    }

    /// Opened again on `device_id` at `now`: the note telling so, if it was down, unless it keeps
    /// ending soon after it opens (then `settled` tells once it stays up).
    pub fn opened(&mut self, now: Instant, device_id: Option<String>) -> Option<ReopenNote> {
        let down = self.down.take()?;
        let line =
            (!down.unstable).then(|| self.reopened_line(now, &down, device_id.clone(), false));
        self.probation = Some(Probation {
            at: now,
            device_id,
            down: Down {
                opening: false,
                ..down
            },
        });
        line
    }

    fn reopened_line(
        &self,
        at: Instant,
        down: &Down,
        device_id: Option<String>,
        stable: bool,
    ) -> ReopenNote {
        let state = ReopenState::Reopened {
            device_id,
            down_ms: at.saturating_duration_since(down.since).as_millis() as u64,
            stable,
        };
        let mut line = self.line_of(state, Some(down));
        line.attempts = down.failures + 1;
        line
    }

    /// A stream opened again that has run `QUICK_END` by `now` is back for good: the next end
    /// starts again from the first wait. One that kept ending is told back now.
    pub fn settled(&mut self, now: Instant) -> Option<ReopenNote> {
        let probation = self.probation.as_ref()?;
        if now.saturating_duration_since(probation.at) < QUICK_END {
            return None;
        }
        let probation = self.probation.take()?;
        let Probation {
            at,
            device_id,
            down,
        } = probation;
        down.unstable
            .then(|| self.reopened_line(at, &down, device_id, true))
    }

    /// The device list changed. A device that came back after the list was without it is tried
    /// at once, from the shortest wait; one that is not there is waited for, told once. One no
    /// list ever offered is tried once now, its wait cut short.
    pub fn listed(&mut self, list: &DeviceList, now: Instant) -> Option<ReopenNote> {
        let offered = usable(&self.device, self.way, list);
        let before = self.offered.replace(offered);
        self.ever_offered |= offered;
        let unlisted = self.unlisted();
        let down = self.down.as_mut()?;
        if offered {
            down.waiting = false;
            // One that keeps ending soon after it opens keeps its backoff, whatever the list does.
            if before == Some(false) && !down.unstable {
                down.failures = 0;
                down.error = None;
                down.next_try = now;
            }
            return None;
        }
        if unlisted {
            down.unlisted_try = true;
            down.next_try = now;
        }
        if std::mem::replace(&mut down.waiting, true) {
            return None;
        }
        Some(self.line(ReopenState::WaitingForDevice { unlisted }))
    }
}

/// What a stream on a chosen device does about the default standing in for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StandIn {
    Keep,
    /// The chosen device cannot be had: open the default meanwhile.
    ToDefault,
    /// The default stands in, and the list offers the chosen device: back to it.
    ToChosen,
}

/// For a stream whose user chose `chosen` and which opens on `revival.device`, whether the
/// default takes its place or gives it back. Only a device named by id has a stand-in. The
/// chosen device cannot be had when its stream is down and the list does not offer it, or an
/// attempt on it failed. It is taken back when the list offers it, unless it was `refused`
/// since the list last changed (an attempt on it failed while the list said it was there), so a
/// device that is listed and will not open is tried once per change of the list, not in a loop.
pub fn stand_in(
    chosen: &Device,
    revival: &Revival,
    list: Option<&DeviceList>,
    now: Instant,
    refused: bool,
) -> StandIn {
    if !matches!(chosen, Device::Id(_)) {
        return StandIn::Keep;
    }
    if revival.device == *chosen {
        let Some(down) = &revival.down else {
            return StandIn::Keep;
        };
        if down.opening {
            return StandIn::Keep;
        }
        let missing = list.is_some() && revival.step(list, now) == Step::WaitForDevice;
        if missing || down.failures > 0 {
            StandIn::ToDefault
        } else {
            StandIn::Keep
        }
    } else if !refused && list.is_some_and(|list| usable(chosen, revival.way, list)) {
        StandIn::ToChosen
    } else {
        StandIn::Keep
    }
}

#[cfg(test)]
mod tests {
    use audio_capture_core::{DeviceInfo, Direction};

    use super::*;

    fn device(id: &str, direction: Direction, default: bool) -> DeviceInfo {
        DeviceInfo {
            id: id.into(),
            name: format!("{id} name"),
            direction,
            is_default: default,
            is_default_communications: default,
            sample_rate: Some(48_000),
            channels: Some(2),
            engine_periods: None,
        }
    }

    /// The state's name, as the headless client prints it.
    fn state(note: &ReopenNote) -> &'static str {
        match note.state {
            ReopenState::Down => "down",
            ReopenState::Unstable { .. } => "unstable",
            ReopenState::WaitingForDevice { .. } => "waiting_for_device",
            ReopenState::Retrying => "retrying",
            ReopenState::Reopened { .. } => "reopened",
        }
    }

    /// A PipeWire list: node names, the communications default the same as the default.
    fn linux_list(inputs: &[(&str, bool)], outputs: &[(&str, bool)]) -> DeviceList {
        DeviceList {
            inputs: inputs
                .iter()
                .map(|(id, default)| device(id, Direction::Input, *default))
                .collect(),
            outputs: outputs
                .iter()
                .map(|(id, default)| device(id, Direction::Output, *default))
                .collect(),
        }
    }

    /// A WASAPI list: endpoint ids, and a communications default of its own.
    fn windows_list(inputs: &[(&str, bool, bool)], outputs: &[(&str, bool, bool)]) -> DeviceList {
        let endpoint =
            |(guid, default, communications): &(&str, bool, bool), direction| DeviceInfo {
                id: format!("{{0.0.1.00000000}}.{{{guid}}}"),
                name: format!("{guid} name"),
                direction,
                is_default: *default,
                is_default_communications: *communications,
                sample_rate: Some(48_000),
                channels: Some(2),
                engine_periods: None,
            };
        DeviceList {
            inputs: inputs
                .iter()
                .map(|e| endpoint(e, Direction::Input))
                .collect(),
            outputs: outputs
                .iter()
                .map(|e| endpoint(e, Direction::Output))
                .collect(),
        }
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn retries_wait_from_250_ms_doubling_to_8_s_and_stay_there() {
        let waits: Vec<u64> = (1..=9).map(|n| retry_delay(n).as_millis() as u64).collect();
        assert_eq!(
            waits,
            [250, 500, 1_000, 2_000, 4_000, 8_000, 8_000, 8_000, 8_000]
        );
        assert_eq!(retry_delay(u32::MAX), RETRY_LONGEST);
    }

    #[test]
    fn a_device_is_usable_by_its_id_or_as_a_default_of_its_kind_on_either_platform() {
        let linux = linux_list(&[("mic", true)], &[("speakers", false), ("hdmi", true)]);
        assert!(usable(&Device::Id("mic".into()), Way::Input, &linux));
        assert!(!usable(&Device::Id("mic".into()), Way::Output, &linux));
        assert!(usable(
            &Device::Id("speakers".into()),
            Way::Reference,
            &linux
        ));
        assert!(usable(&Device::Default, Way::Output, &linux));
        assert!(usable(&Device::DefaultCommunications, Way::Input, &linux));
        assert!(!usable(
            &Device::Default,
            Way::Input,
            &linux_list(&[("mic", false)], &[])
        ));
        assert!(!usable(&Device::Default, Way::Devices, &linux));
        // Windows: the communications default is its own; an endpoint is told by its id.
        let windows = windows_list(
            &[("a", true, false), ("b", false, true)],
            &[("c", true, true)],
        );
        let headset = Device::Id("{0.0.1.00000000}.{b}".into());
        assert!(usable(&headset, Way::Input, &windows));
        assert!(usable(&Device::DefaultCommunications, Way::Input, &windows));
        let no_communications = windows_list(&[("a", true, false)], &[]);
        assert!(usable(&Device::Default, Way::Input, &no_communications));
        assert!(!usable(
            &Device::DefaultCommunications,
            Way::Input,
            &no_communications
        ));
    }

    #[test]
    fn a_microphone_named_by_id_that_goes_is_waited_for_and_opened_again_once_it_is_back() {
        let t0 = Instant::now();
        let with = linux_list(&[("usb-mic", false), ("builtin", true)], &[]);
        let without = linux_list(&[("builtin", true)], &[]);
        let mut revival = Revival::new(Device::Id("usb-mic".into()), Way::Input);
        assert_eq!(revival.listed(&with, t0), None);
        // Unplugged: the stream ends with its device, and the list loses it.
        let line = revival.ended(t0, "device usb-mic lost".into()).unwrap();
        assert_eq!(state(&line), "down");
        assert_eq!(
            (line.way, &line.device),
            (Way::Input, &Device::Id("usb-mic".into()))
        );
        assert_eq!(line.reason.as_deref(), Some("device usb-mic lost"));
        assert_eq!(revival.ended(t0, "again".into()), None, "told once");
        let line = revival.listed(&without, t0 + ms(10)).unwrap();
        assert_eq!(state(&line), "waiting_for_device");
        assert_eq!(revival.listed(&without, t0 + ms(20)), None, "told once");
        // Not tried while it is not there, however long: no timer, no busy loop.
        assert_eq!(
            revival.step(Some(&without), t0 + ms(60_000)),
            Step::WaitForDevice
        );
        // Another device coming is not it.
        let other = linux_list(&[("builtin", true), ("webcam-mic", false)], &[]);
        assert_eq!(revival.listed(&other, t0 + ms(30)), None);
        assert_eq!(revival.step(Some(&other), t0 + ms(40)), Step::WaitForDevice);
        // Plugged back in: tried at once.
        assert_eq!(revival.listed(&with, t0 + ms(5_000)), None);
        assert_eq!(revival.step(Some(&with), t0 + ms(5_000)), Step::Open);
        let line = revival
            .opened(t0 + ms(5_100), Some("usb-mic".into()))
            .unwrap();
        assert_eq!(state(&line), "reopened");
        assert_eq!(
            line.state,
            ReopenState::Reopened {
                device_id: Some("usb-mic".into()),
                down_ms: 5_100,
                stable: false
            }
        );
        assert_eq!(line.attempts, 1);
        assert!(revival.down.is_none());
        assert_eq!(revival.opened(t0 + ms(5_200), None), None);
    }

    #[test]
    fn an_output_whose_stream_failed_says_its_playout_is_discarded_and_comes_back_on_the_default() {
        let t0 = Instant::now();
        // Windows: the output on the console default.
        let list = windows_list(&[], &[("speakers", true, true)]);
        let mut revival = Revival::new(Device::Default, Way::Output);
        revival.listed(&list, t0);
        let line = revival
            .ended(t0, "failed: audio: 0x88890004".into())
            .unwrap();
        assert_eq!((state(&line), line.way), ("down", Way::Output));
        assert_eq!(revival.step(Some(&list), t0), Step::Open);
        // No default at all for a while: waited for.
        let none = windows_list(&[], &[("hdmi", false, false)]);
        assert_eq!(
            state(&revival.listed(&none, t0 + ms(1)).unwrap()),
            "waiting_for_device"
        );
        assert_eq!(revival.step(Some(&none), t0 + ms(2)), Step::WaitForDevice);
        // A new device that becomes the default: tried at once.
        let hdmi = windows_list(&[], &[("hdmi", true, true)]);
        assert_eq!(revival.listed(&hdmi, t0 + ms(3)), None);
        assert_eq!(revival.step(Some(&hdmi), t0 + ms(3)), Step::Open);
    }

    #[test]
    fn a_device_that_fails_every_open_is_tried_on_a_backoff_held_at_8_s_and_told_once_per_error() {
        let t0 = Instant::now();
        let list = linux_list(&[], &[("busy", true)]);
        let mut revival = Revival::new(Device::Id("busy".into()), Way::Output);
        revival.listed(&list, t0);
        revival.ended(t0, "device busy lost".into()).unwrap();
        let mut now = t0;
        let mut lines = Vec::new();
        let mut waits = Vec::new();
        for attempt in 0..12 {
            assert_eq!(
                revival.step(Some(&list), now),
                Step::Open,
                "attempt {attempt}"
            );
            let error = if attempt < 8 {
                "held by another program"
            } else {
                "format refused"
            };
            lines.extend(revival.failed(now, error.into()));
            let Step::WaitUntil(next) = revival.step(Some(&list), now) else {
                panic!("a failed attempt waits");
            };
            // Nothing before the wait is out.
            assert_eq!(
                revival.step(Some(&list), next - ms(1)),
                Step::WaitUntil(next)
            );
            waits.push((next - now).as_millis() as u64);
            now = next;
        }
        assert_eq!(
            waits,
            [
                250, 500, 1_000, 2_000, 4_000, 8_000, 8_000, 8_000, 8_000, 8_000, 8_000, 8_000
            ]
        );
        // One line for the first error, one when it changed.
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!(
            (state(&lines[0]), lines[0].error.as_deref()),
            ("retrying", Some("held by another program"))
        );
        assert_eq!(lines[1].error.as_deref(), Some("format refused"));
        assert_eq!(lines[1].attempts, 9);
        // Unplugged and plugged back: from the shortest wait again.
        let gone = linux_list(&[], &[]);
        revival.listed(&gone, now);
        revival.listed(&list, now + ms(1));
        assert_eq!(revival.step(Some(&list), now + ms(1)), Step::Open);
        revival.failed(now + ms(1), "format refused".into());
        assert_eq!(
            revival.step(Some(&list), now + ms(1)),
            Step::WaitUntil(now + ms(251))
        );
    }

    #[test]
    fn a_name_no_list_offers_is_tried_when_it_ends_and_once_on_each_change_of_the_list() {
        let t0 = Instant::now();
        // A sink's name as the microphone: it opens (its monitor), but the inputs never list it.
        let list = linux_list(
            &[("builtin", true)],
            &[("null-sink", false), ("speakers", true)],
        );
        let mut revival = Revival::new(Device::Id("null-sink".into()), Way::Input);
        assert_eq!(revival.listed(&list, t0), None);
        // The sink goes: tried once at once, since its absence from the list says nothing.
        revival.ended(t0, "device null-sink lost".into()).unwrap();
        assert_eq!(revival.step(Some(&list), t0), Step::Open);
        let line = revival.failed(t0, "no audio device 'null-sink'".into());
        assert_eq!(state(&line.unwrap()), "retrying");
        // Spent: waits for the list to change, however long, without a timer.
        assert_eq!(
            revival.step(Some(&list), t0 + ms(60_000)),
            Step::WaitForDevice
        );
        // The list changes (the sink gone from the outputs): one try, told as waiting once.
        let gone = linux_list(&[("builtin", true)], &[("speakers", true)]);
        let line = revival.listed(&gone, t0 + ms(100)).unwrap();
        assert_eq!(line.state, ReopenState::WaitingForDevice { unlisted: true });
        assert_eq!(revival.step(Some(&gone), t0 + ms(100)), Step::Open);
        // The same error again: no line, and the try is spent.
        assert_eq!(
            revival.failed(t0 + ms(100), "no audio device 'null-sink'".into()),
            None
        );
        assert_eq!(
            revival.step(Some(&gone), t0 + ms(30_000)),
            Step::WaitForDevice
        );
        // The sink back: the list changes, the try opens it.
        assert_eq!(revival.listed(&list, t0 + ms(5_000)), None, "told once");
        assert_eq!(revival.step(Some(&list), t0 + ms(5_000)), Step::Open);
        let line = revival.opened(t0 + ms(5_010), Some("null-sink".into()));
        assert_eq!(state(&line.unwrap()), "reopened");

        // A device a list did offer once is only ever waited for while the list lacks it.
        let mut listed = Revival::new(Device::Id("usb-mic".into()), Way::Input);
        let with = linux_list(&[("usb-mic", false)], &[]);
        let without = linux_list(&[], &[]);
        listed.listed(&with, t0);
        listed.ended(t0, "device usb-mic lost".into());
        listed.listed(&without, t0 + ms(10));
        assert_eq!(
            listed.step(Some(&without), t0 + ms(10)),
            Step::WaitForDevice
        );
        listed.listed(&linux_list(&[("other", false)], &[]), t0 + ms(20));
        assert_eq!(
            listed.step(Some(&without), t0 + ms(20)),
            Step::WaitForDevice
        );
    }

    #[test]
    fn without_a_device_list_a_stream_that_is_down_is_tried_on_its_backoff_alone() {
        let t0 = Instant::now();
        let mut revival = Revival::new(Device::Id("mic".into()), Way::Input);
        assert_eq!(revival.step(None, t0), Step::WaitForDevice, "not down");
        revival.ended(t0, "failed: stream error".into());
        assert_eq!(revival.step(None, t0), Step::Open);
        revival.failed(t0, "no audio device 'mic'".into());
        assert_eq!(revival.step(None, t0), Step::WaitUntil(t0 + ms(250)));
        assert_eq!(revival.step(None, t0 + ms(250)), Step::Open);
    }

    #[test]
    fn a_stream_that_ends_soon_after_each_open_backs_off_and_is_told_once_until_it_stays_up() {
        let t0 = Instant::now();
        let list = linux_list(&[], &[("speakers", true)]);
        let mut revival = Revival::new(Device::Default, Way::Output);
        revival.listed(&list, t0);
        let mut lines = Vec::new();
        lines.extend(revival.ended(t0, "failed: stream error".into()));
        let mut now = t0;
        let mut waits = Vec::new();
        // Each open works, and the stream fails a second later, nine times over.
        for _ in 0..9 {
            assert_eq!(revival.step(Some(&list), now), Step::Open);
            revival.opening();
            assert_eq!(
                revival.step(Some(&list), now),
                Step::Opening,
                "one open at a time"
            );
            lines.extend(revival.opened(now, Some("speakers".into())));
            now += ms(1_000);
            lines.extend(revival.ended(now, "failed: stream error".into()));
            let Step::WaitUntil(next) = revival.step(Some(&list), now) else {
                panic!("an open that ended at once waits before the next");
            };
            // A list that changes does not cut the wait short.
            revival.listed(&linux_list(&[], &[]), now);
            revival.listed(&list, now);
            assert_eq!(revival.step(Some(&list), now), Step::WaitUntil(next));
            waits.push((next - now).as_millis() as u64);
            now = next;
        }
        assert_eq!(
            waits,
            [250, 500, 1_000, 2_000, 4_000, 8_000, 8_000, 8_000, 8_000]
        );
        // Told: down, the first reopen, then that it keeps ending; not each cycle.
        let states: Vec<&str> = lines.iter().map(state).collect();
        assert_eq!(states, ["down", "reopened", "unstable"]);
        assert_eq!(lines[2].state, ReopenState::Unstable { ran_ms: 1_000 });
        assert_eq!(lines[2].way, Way::Output);
        // It opens and stays up: told once it has run long enough.
        assert_eq!(revival.step(Some(&list), now), Step::Open);
        assert_eq!(revival.opened(now, Some("speakers".into())), None);
        assert_eq!(revival.settled(now + ms(4_999)), None);
        let back = revival.settled(now + QUICK_END).unwrap();
        assert_eq!(
            (
                state(&back),
                matches!(back.state, ReopenState::Reopened { stable: true, .. })
            ),
            ("reopened", true)
        );
        assert_eq!(back.attempts, 10);
        assert_eq!(revival.settled(now + ms(9_000)), None, "told once");
        // An end after it ran that long starts again from the first wait, told as down.
        let later = now + ms(60_000);
        let line = revival.ended(later, "failed: stream error".into()).unwrap();
        assert_eq!(state(&line), "down");
        assert_eq!(revival.step(Some(&list), later), Step::Open);
        revival.failed(later, "busy".into());
        assert_eq!(
            revival.step(Some(&list), later),
            Step::WaitUntil(later + ms(250))
        );
    }

    #[test]
    fn a_stream_that_ran_longer_than_the_quick_end_starts_from_the_first_wait_even_before_it_settled()
     {
        let t0 = Instant::now();
        let mut revival = Revival::new(Device::Default, Way::Input);
        revival.ended(t0, "ended".into());
        revival.failed(t0, "busy".into());
        revival.failed(t0, "busy".into());
        revival.opened(t0 + ms(1_000), None);
        // No look in between: the end comes after it ran 6 s.
        let line = revival.ended(t0 + ms(7_000), "ended".into()).unwrap();
        assert_eq!(state(&line), "down");
        assert_eq!(line.attempts, 0);
        assert_eq!(revival.step(None, t0 + ms(7_000)), Step::Open);
    }

    #[test]
    fn the_default_stands_in_for_a_chosen_device_that_goes_and_gives_it_back_once_it_is_listed() {
        let t0 = Instant::now();
        let chosen = Device::Id("usb-mic".into());
        let with = linux_list(&[("usb-mic", false), ("builtin", true)], &[]);
        let without = linux_list(&[("builtin", true)], &[]);
        let mut revival = Revival::new(chosen.clone(), Way::Input);
        revival.listed(&with, t0);
        // Running on it: nothing to do.
        assert_eq!(
            stand_in(&chosen, &revival, Some(&with), t0, false),
            StandIn::Keep
        );
        // Unplugged, before the list says so: tried again first.
        revival.ended(t0, "device usb-mic lost".into());
        assert_eq!(
            stand_in(&chosen, &revival, Some(&with), t0, false),
            StandIn::Keep
        );
        // The list without it: the default stands in.
        revival.listed(&without, t0 + ms(10));
        assert_eq!(
            stand_in(&chosen, &revival, Some(&without), t0 + ms(10), false),
            StandIn::ToDefault
        );
        // An attempt that failed while it was still listed stands the default in too.
        let mut tried = Revival::new(chosen.clone(), Way::Input);
        tried.listed(&with, t0);
        tried.ended(t0, "ended".into());
        tried.failed(t0, "busy".into());
        assert_eq!(
            stand_in(&chosen, &tried, Some(&with), t0, false),
            StandIn::ToDefault
        );
        // On the default: kept while the chosen one is missing, or refused since the list last
        // changed; given back once the list offers it.
        let standing = Revival::new(Device::Default, Way::Input);
        assert_eq!(
            stand_in(&chosen, &standing, Some(&without), t0, false),
            StandIn::Keep
        );
        assert_eq!(
            stand_in(&chosen, &standing, Some(&with), t0, true),
            StandIn::Keep
        );
        assert_eq!(
            stand_in(&chosen, &standing, Some(&with), t0, false),
            StandIn::ToChosen
        );
        // A stream on the default has no stand-in.
        assert_eq!(
            stand_in(&Device::Default, &standing, Some(&without), t0, false),
            StandIn::Keep
        );
        // An open under way is waited for.
        let mut opening = Revival::new(chosen.clone(), Way::Input);
        opening.listed(&without, t0);
        opening.ended(t0, "lost".into());
        opening.opening();
        assert_eq!(
            stand_in(&chosen, &opening, Some(&without), t0, false),
            StandIn::Keep
        );
    }
}
