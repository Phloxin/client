// The encode path's stage times: a measurement aid, off unless PYLON_MEDIA_ENCODE_TIMING=1 is in
// the sidecar's environment. When on, the encoder logs one line a second with the median and the
// largest time of each stage of a frame (what the stages are is the encoder's: the conversion's
// calls, handing the frame to the encoder, waiting for its packet). When off it costs one branch
// a stage.

use std::time::{Duration, Instant};

/// A line this often.
const EVERY: Duration = Duration::from_secs(1);

/// PYLON_MEDIA_ENCODE_TIMING=1 turns the timing on; anything else leaves it off.
fn timing_from(value: Option<&str>) -> bool {
    value.map(str::trim) == Some("1")
}

/// Whether the timing is on, read from the environment once.
fn timing_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = timing_from(std::env::var("PYLON_MEDIA_ENCODE_TIMING").ok().as_deref());
        if on {
            tracing::info!("encode timing on (PYLON_MEDIA_ENCODE_TIMING=1)");
        }
        on
    })
}

/// The stage times of the frames since the last line.
pub(crate) struct StageLog {
    on: bool,
    names: &'static [&'static str],
    /// Milliseconds of each frame, per stage.
    times: Vec<Vec<f64>>,
    /// The frame being timed: when its last stage ended, and its stages so far.
    at: Option<Instant>,
    frame: Vec<f64>,
    since: Option<Instant>,
}

impl StageLog {
    /// A log for stages called `names`, on or off as the environment says.
    pub(crate) fn new(names: &'static [&'static str]) -> StageLog {
        StageLog::with(names, timing_on())
    }

    fn with(names: &'static [&'static str], on: bool) -> StageLog {
        StageLog { on, names, times: vec![Vec::new(); names.len()], at: None, frame: vec![0.0; names.len()], since: None }
    }

    /// A frame's first stage starts now.
    pub(crate) fn begin(&mut self) {
        if self.on {
            self.begin_at(Instant::now());
        }
    }

    /// The time since the last mark (or the beginning) was stage `stage`'s.
    pub(crate) fn mark(&mut self, stage: usize) {
        if self.on {
            self.mark_at(stage, Instant::now());
        }
    }

    /// The frame is done: its times are kept, and a line is logged when one is due.
    pub(crate) fn end(&mut self) {
        if self.on
            && let Some(line) = self.end_at(Instant::now())
        {
            tracing::info!("{line}");
        }
    }

    fn begin_at(&mut self, now: Instant) {
        self.at = Some(now);
        self.frame.iter_mut().for_each(|ms| *ms = 0.0);
    }

    fn mark_at(&mut self, stage: usize, now: Instant) {
        if let (Some(at), Some(ms)) = (self.at, self.frame.get_mut(stage)) {
            *ms += now.saturating_duration_since(at).as_secs_f64() * 1000.0;
            self.at = Some(now);
        }
    }

    fn end_at(&mut self, now: Instant) -> Option<String> {
        self.at.take()?;
        for (times, ms) in self.times.iter_mut().zip(&self.frame) {
            times.push(*ms);
        }
        let since = *self.since.get_or_insert(now);
        if now.saturating_duration_since(since) < EVERY {
            return None;
        }
        self.since = Some(now);
        let frames = self.times.first().map_or(0, Vec::len);
        let mut line = format!("encode timing: frames {frames} ms median/max:");
        let mut total = vec![0.0; frames];
        for (name, times) in self.names.iter().zip(self.times.iter_mut()) {
            for (sum, ms) in total.iter_mut().zip(times.iter()) {
                *sum += ms;
            }
            line.push_str(&format!(" {name} {}", median_max(times)));
            times.clear();
        }
        line.push_str(&format!(" total {}", median_max(&mut total)));
        Some(line)
    }
}

/// `values` as "median/max" with two decimals, "-" for none.
fn median_max(values: &mut [f64]) -> String {
    if values.is_empty() {
        return "-".into();
    }
    values.sort_by(f64::total_cmp);
    format!("{:.2}/{:.2}", values[values.len() / 2], values[values.len() - 1])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_timing_is_on_only_for_1() {
        assert!(timing_from(Some("1")));
        assert!(timing_from(Some(" 1\n")));
        for off in [None, Some(""), Some("0"), Some("2"), Some("true")] {
            assert!(!timing_from(off), "{off:?}");
        }
    }

    #[test]
    fn a_line_comes_once_a_second_with_each_stage_and_the_total() {
        let t = Instant::now();
        let ms = |v: u64| t + Duration::from_millis(v);
        let mut log = StageLog::with(&["convert", "send", "receive"], true);
        // Three frames: the stages of each are the times between its marks.
        for (n, (convert, send, receive)) in [(1, 2, 7), (2, 1, 9), (1, 1, 20)].into_iter().enumerate() {
            let start = n as u64 * 100;
            log.begin_at(ms(start));
            log.mark_at(0, ms(start + convert));
            log.mark_at(1, ms(start + convert + send));
            log.mark_at(2, ms(start + convert + send + receive));
            // No line before a second has gone by since the first frame's end.
            assert_eq!(log.end_at(ms(start + 50)), None);
        }
        log.begin_at(ms(1040));
        log.mark_at(0, ms(1041));
        log.mark_at(2, ms(1051));
        assert_eq!(
            log.end_at(ms(1051)).as_deref(),
            Some("encode timing: frames 4 ms median/max: convert 1.00/2.00 send 1.00/2.00 receive 10.00/20.00 total 12.00/22.00")
        );
        // The next second starts empty.
        log.begin_at(ms(1100));
        log.mark_at(2, ms(1105));
        assert_eq!(log.end_at(ms(1105)), None);
        assert_eq!(
            log.end_at(ms(2100)),
            None,
            "a frame that was not begun adds nothing"
        );
    }

    #[test]
    fn off_it_keeps_nothing() {
        let mut log = StageLog::with(&["convert"], false);
        log.begin();
        log.mark(0);
        log.end();
        assert!(log.times[0].is_empty() && log.at.is_none());
    }
}
