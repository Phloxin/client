// The senders' clocks: each sink's last RTCP sender report, which ties its RTP timestamps to the
// sender's wall clock, so a picture and a stretch of sound can be compared by when they were
// captured.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};

use crate::recv::SinkId;

/// A sink's last RTCP sender report: the sender's clock against the RTP timestamps.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SenderReport {
    pub rtp_time: u32,
    pub ntp_time: SystemTime,
    /// 48000 for Opus, 90000 for video.
    pub clock_rate: u32,
    /// When it came.
    pub received: Instant,
}

impl SenderReport {
    /// The sender's capture instant of `rtp_time`, by the shortest way round the 32-bit wrap.
    pub fn capture_time(&self, rtp_time: u32) -> SystemTime {
        let ticks = rtp_time.wrapping_sub(self.rtp_time) as i32;
        let rate = u64::from(self.clock_rate.max(1));
        let offset = |ticks: u64| Duration::from_nanos((u128::from(ticks) * 1_000_000_000 / u128::from(rate)) as u64);
        if ticks >= 0 {
            self.ntp_time + offset(ticks as u64)
        } else {
            self.ntp_time.checked_sub(offset(ticks.unsigned_abs() as u64)).unwrap_or(SystemTime::UNIX_EPOCH)
        }
    }
}

/// Every sink's last sender report, audio and video. Cheap to clone; read from any thread but an
/// audio thread (it takes a short lock); written by the session's thread on each report.
#[derive(Clone, Default)]
pub struct SenderReports {
    reports: Arc<Mutex<HashMap<SinkId, SenderReport>>>,
}

impl SenderReports {
    pub fn get(&self, sink: SinkId) -> Option<SenderReport> {
        self.lock().get(&sink).copied()
    }

    pub(crate) fn set(&self, sink: SinkId, report: SenderReport) {
        self.lock().insert(sink, report);
    }

    pub(crate) fn remove(&self, sink: SinkId) {
        self.lock().remove(&sink);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<SinkId, SenderReport>> {
        // A reader that panicked left the map whole: each write is one insert or remove.
        self.reports.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl std::fmt::Debug for SenderReports {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_map().entries(self.lock().iter().map(|(sink, report)| (sink.0, *report))).finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(rtp_time: u32, clock_rate: u32) -> SenderReport {
        SenderReport { rtp_time, ntp_time: SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000), clock_rate, received: Instant::now() }
    }

    #[test]
    fn capture_times_go_both_ways_round_the_wrap() {
        let base = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let video = report(u32::MAX - 1_499, 90_000);
        // 3000 ticks on, across the wrap: a frame at 30 fps.
        assert_eq!(video.capture_time(1_500), base + Duration::from_nanos(33_333_333));
        assert_eq!(video.capture_time(u32::MAX - 1_499), base);
        // Before the report, by the shortest way round.
        assert_eq!(video.capture_time(u32::MAX - 91_499), base - Duration::from_secs(1));
        let audio = report(10, 48_000);
        assert_eq!(audio.capture_time(10 + 960), base + Duration::from_millis(20));
        assert_eq!(audio.capture_time(10u32.wrapping_sub(48_000)), base - Duration::from_secs(1));
    }

    #[test]
    fn reports_are_shared_by_every_clone() {
        let reports = SenderReports::default();
        let reader = reports.clone();
        assert_eq!(reader.get(SinkId(1)), None);
        reports.set(SinkId(1), report(5, 90_000));
        assert_eq!(reader.get(SinkId(1)).map(|r| r.rtp_time), Some(5));
        reports.remove(SinkId(1));
        assert_eq!(reader.get(SinkId(1)), None);
    }
}
