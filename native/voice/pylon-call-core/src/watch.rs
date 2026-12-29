// The watched video of one receiving session (`--watch`): each watched sink decoded and presented
// through pylon-media's wiring of a call's watched video into an output that shows nothing and
// counts. Its figures leave as JSON lines: one per live watched sink every second (the counting
// output's figures for that second beside the sink's receiving, decoding and presenting), and the
// totals of every sink when the session ends.

use std::{collections::BTreeMap, sync::mpsc::Receiver, time::Instant};

use pylon_media::{
    PlayedClocks, RecvCodec, RecvStats, SenderReports, SinkId, VideoSinkFailure, VideoSinkStats,
    video::{
        decode::{DecodeAdapter, DecodeProbe, SurfaceLayout},
        present::SyncInputs,
        watch::{
            AudioView, VideoEvent, WatchNotice, WatchParams, WatchedRow, WatchedSink, WatchedVideo,
        },
    },
};
use pylon_video_count::{CountingOutput, Counts, SIZES_KEPT, SinkCounts};
use serde_json::json;

use crate::{CustomVideoOutput, emit};

/// The layout the decoded pictures' surfaces are made in: the counting output reads none of them,
/// so the driver's own.
pub const LAYOUT: SurfaceLayout = SurfaceLayout::DriverDefault;

/// One sink's figures over the whole session.
#[derive(Default)]
struct Total {
    /// Its row as last taken.
    row: Option<WatchedRow>,
    /// The counting output's figures of every second added up.
    counted: Option<SinkCounts>,
    /// The size of its last picture counted.
    size: Option<(u32, u32)>,
}

/// The watched video of a receiving session.
pub struct Watching {
    video: WatchedVideo,
    counts: Option<Counts>,
    /// The receive session's last report, for the figures a failing sink keeps.
    last: Option<RecvStats>,
    totals: BTreeMap<SinkId, Total>,
}

impl Watching {
    /// Starts the session's presenter on a counting output, decoding as `decodes` says on
    /// `adapter`, its pictures held to the sounds `played` tells by the capture times `reports`
    /// give. The stages' notices come on the receiver: hand each to `notice`.
    pub fn start(
        decodes: DecodeProbe,
        adapter: DecodeAdapter,
        played: PlayedClocks,
        reports: SenderReports,
        epoch: Instant,
    ) -> Result<(Watching, Receiver<WatchNotice>), String> {
        let (output, counts) = CountingOutput::new(epoch);
        let params = WatchParams {
            decodes,
            layout: LAYOUT,
            adapter,
            sync: SyncInputs { played, reports },
            epoch,
        };
        let (video, notices) = WatchedVideo::start(params, Box::new(output))
            .map_err(|error| format!("the presenter did not start: {error}"))?;
        let watching = Watching {
            video,
            counts: Some(counts),
            last: None,
            totals: BTreeMap::new(),
        };
        Ok((watching, notices))
    }

    /// Starts the session's presenter on a custom native video output with an optional shared
    /// `GpuDevice` and `PresentationFeedback` callback.
    pub fn start_custom(
        decodes: DecodeProbe,
        adapter: DecodeAdapter,
        played: PlayedClocks,
        reports: SenderReports,
        epoch: Instant,
        custom: CustomVideoOutput,
    ) -> Result<(Watching, Receiver<WatchNotice>), String> {
        let CustomVideoOutput {
            output,
            device,
            layout,
            on_feedback,
        } = custom;
        let params = WatchParams {
            decodes,
            layout,
            adapter,
            sync: SyncInputs { played, reports },
            epoch,
        };
        let (video, notices) = WatchedVideo::start_with_device(params, output, device)
            .map_err(|error| format!("the presenter did not start: {error}"))?;
        if let Some(cb) = on_feedback
            && let Some(fb) = video.feedback()
        {
            cb(fb);
        }
        let watching = Watching {
            video,
            counts: None,
            last: None,
            totals: BTreeMap::new(),
        };
        Ok((watching, notices))
    }

    /// Returns a reason when the presenter panicked or the shared GPU device became unusable.
    pub fn video_unusable_reason(&self) -> Option<String> {
        if self.video.presenter_panicked() {
            return Some("presenter thread panicked".into());
        }
        if self.video.device_handle().is_some_and(|d| d.unusable()) {
            return Some("GPU device lost or stuck".into());
        }
        None
    }

    /// Whether a stream of `codec` with `spatial_layers` is decoded here, or why not.
    pub fn decodable(&self, codec: RecvCodec, spatial_layers: u8) -> Result<bool, String> {
        self.video.decodable(codec, spatial_layers)
    }

    /// Starts decoding `sink`; the refusal's text otherwise.
    pub fn add(&mut self, sink: WatchedSink, audio: &[AudioView<'_>]) -> Result<(), String> {
        let id = sink.id;
        self.video.add(sink, audio)?;
        self.totals.entry(id).or_default();
        Ok(())
    }

    /// Whether sink `id` is decoded here, failed or not.
    pub fn has(&self, id: SinkId) -> bool {
        self.video.has(id)
    }

    /// Stops decoding sink `id`, its last row kept for the totals; false when it was not decoded
    /// here. `received` is the receive session's counters of it now, read before it leaves the
    /// receive session.
    pub fn remove(&mut self, id: SinkId, received: Option<&VideoSinkStats>) -> bool {
        let Some(row) = self.video.remove(id, received) else {
            return false;
        };
        self.totals.entry(id).or_default().row = Some(row);
        true
    }

    /// What each sink follows, from the session's audio sinks now.
    pub fn refollow(&mut self, audio: &[AudioView<'_>]) {
        self.video.refollow(audio);
    }

    /// What a stage told: what to act on, if anything.
    pub fn notice(&mut self, notice: WatchNotice) -> Option<VideoEvent> {
        self.video.notice(notice, self.last.as_ref())
    }

    /// The receive session failed sink `id`: what to act on, if it is decoded here.
    pub fn receive_failed(
        &mut self,
        id: SinkId,
        reason: VideoSinkFailure,
        message: String,
    ) -> Option<VideoEvent> {
        self.video
            .receive_failed(id, reason, message, self.last.as_ref())
    }

    /// The receive session's report, once a second: emits `video_counts` when using the CLI
    /// counting output and returns the latest rows for GUI hosts.
    pub fn second(&mut self, stats: &RecvStats) -> Vec<WatchedRow> {
        self.video.received(stats);
        let rows = self.video.rows(Some(stats));
        if let Some(counts) = &self.counts {
            let counted = counts.take();
            for row in rows.iter().filter(|row| row.failed.is_none()) {
                let row_counts = counted.iter().find(|counts| counts.sink == row.sink);
                emit(json!({
                    "event": "video_counts",
                    "sink": row.sink,
                    "video": row,
                    "counted": row_counts,
                }));
            }
            self.add_up(rows.clone(), counted);
        }
        self.last = Some(stats.clone());
        rows
    }

    /// Adds a second's rows and figures to the totals.
    fn add_up(&mut self, rows: Vec<WatchedRow>, counted: Vec<SinkCounts>) {
        for counts in counted {
            let total = self.totals.entry(counts.sink).or_default();
            merge(&mut total.counted, &mut total.size, counts);
        }
        for row in rows {
            let sink = row.sink;
            self.totals.entry(sink).or_default().row = Some(row);
        }
    }

    /// The session ends: every sink still decoded is removed with its last row (`received` gives
    /// the receive session's counters of a sink now), everything stops, and one line gives every
    /// sink's totals when using the CLI counting output.
    pub fn finish(mut self, received: impl Fn(SinkId) -> Option<VideoSinkStats>) {
        for id in self.video.watched() {
            self.remove(id, received(id).as_ref());
        }
        self.video.close();
        if let Some(counts) = &self.counts {
            // Taken after the presenter stopped: nothing is handed out after this.
            let counted = counts.take();
            self.add_up(Vec::new(), counted);
            let sinks: Vec<_> = self
                .totals
                .iter()
                .map(|(sink, total)| json!({ "sink": sink, "video": total.row, "counted": total.counted }))
                .collect();
            emit(json!({ "event": "video_totals", "sinks": sinks }));
        }
    }
}

/// Adds `window`, one taking of a sink's figures, to `total`, the figures of the takings before.
/// `size` is the size of the last picture counted, which a window's first size is compared with:
/// the window's own last size, which its kept sizes miss when they overflowed.
fn merge(total: &mut Option<SinkCounts>, size: &mut Option<(u32, u32)>, window: SinkCounts) {
    let sizes = window.sizes.clone();
    let not_kept = window.sizes_not_kept;
    let last_size = window.last_size;
    let Some(sum) = total else {
        *size = last_size
            .or(sizes.last().copied())
            .map(|seen| (seen.width, seen.height));
        *total = Some(window);
        return;
    };
    sum.active = window.active;
    sum.sink_removed += window.sink_removed;
    sum.pictures += window.pictures;
    sum.first_handout_us = sum.first_handout_us.or(window.first_handout_us);
    sum.stays += window.stays;
    sum.stay_longest_us = sum.stay_longest_us.max(window.stay_longest_us);
    sum.long_stays += window.long_stays;
    sum.long_stays_total_us += window.long_stays_total_us;
    add_buckets(&mut sum.stay_histogram, &window.stay_histogram);
    sum.late_most_us = later(sum.late_most_us, window.late_most_us, i64::max);
    sum.late += window.late;
    sum.out_of_order += window.out_of_order;
    // Each taking lists its first size afresh: only a size unlike the one before is a change.
    for seen in sizes {
        if *size == Some((seen.width, seen.height)) {
            continue;
        }
        *size = Some((seen.width, seen.height));
        if sum.sizes.len() < SIZES_KEPT {
            sum.sizes.push(seen);
        } else {
            sum.sizes_not_kept += 1;
        }
    }
    sum.sizes_not_kept += not_kept;
    if let Some(last) = last_size {
        *size = Some((last.width, last.height));
        sum.last_size = Some(last);
    }
    sum.captured += window.captured;
    sum.capture_least_us = later(sum.capture_least_us, window.capture_least_us, i64::min);
    sum.capture_most_us = later(sum.capture_most_us, window.capture_most_us, i64::max);
    sum.capture_negative += window.capture_negative;
    add_buckets(&mut sum.capture_histogram, &window.capture_histogram);
}

/// `pick` of two figures either of which may be missing.
fn later(a: Option<i64>, b: Option<i64>, pick: fn(i64, i64) -> i64) -> Option<i64> {
    match (a, b) {
        (Some(a), Some(b)) => Some(pick(a, b)),
        (a, b) => a.or(b),
    }
}

fn add_buckets(sum: &mut [u64], window: &[u64]) {
    for (into, add) in sum.iter_mut().zip(window) {
        *into += add;
    }
}

#[cfg(test)]
mod tests {
    use pylon_video_count::SizeSeen;

    use super::*;

    fn window(pictures: u64, sizes: &[(u32, u32, u64)]) -> SinkCounts {
        let mut stay_histogram = vec![0; 101];
        stay_histogram[16] = pictures;
        SinkCounts {
            sink: SinkId(3),
            active: true,
            sink_removed: 0,
            pictures,
            first_handout_us: Some(1_000 * pictures),
            stays: pictures,
            stay_longest_us: 10_000 * pictures,
            long_stays: pictures / 60,
            long_stays_total_us: 150_000 * (pictures / 60),
            stay_histogram,
            late_most_us: Some(-(pictures as i64)),
            late: 1,
            out_of_order: 0,
            sizes: sizes
                .iter()
                .map(|&(width, height, since_us)| SizeSeen {
                    width,
                    height,
                    since_us,
                })
                .collect(),
            sizes_not_kept: 0,
            last_size: sizes.last().map(|&(width, height, since_us)| SizeSeen {
                width,
                height,
                since_us,
            }),
            captured: pictures,
            capture_least_us: Some(40_000 - pictures as i64),
            capture_most_us: Some(60_000 + pictures as i64),
            capture_negative: 0,
            capture_histogram: vec![pictures; 101],
        }
    }

    #[test]
    fn start_custom_delivers_feedback_and_reports_unusable_device() {
        use pylon_media::video::{
            decode::{DecodeAdapter, GpuDevice, SurfaceLayout},
            present::{FrameOutput, PresentationFeedback, PresentedFrame},
        };
        use std::sync::{Arc, Mutex};

        struct NoopOutput;
        impl FrameOutput<pylon_media::video::decode::DecodedFrame> for NoopOutput {
            fn present(&mut self, _frame: PresentedFrame) {}
            fn sink_removed(&mut self, _sink: SinkId) {}
        }

        let got_fb = Arc::new(Mutex::new(None::<Arc<dyn PresentationFeedback>>));
        let got_fb_cb = got_fb.clone();
        let dev = GpuDevice::software_only();
        let dev_check = dev.clone();
        let custom = CustomVideoOutput {
            output: Box::new(NoopOutput),
            device: Some(dev),
            layout: SurfaceLayout::Linear,
            on_feedback: Some(Box::new(move |fb| {
                *got_fb_cb.lock().unwrap() = Some(fb);
            })),
        };
        let (watching, _notices) = Watching::start_custom(
            pylon_media::video::decode::probe_software(),
            DecodeAdapter::System,
            PlayedClocks::new(1),
            SenderReports::default(),
            Instant::now(),
            custom,
        )
        .unwrap();
        assert!(
            got_fb.lock().unwrap().is_some(),
            "on_feedback must be called"
        );
        assert!(watching.video_unusable_reason().is_none());
        dev_check.mark_stuck();
        assert_eq!(
            watching.video_unusable_reason().as_deref(),
            Some("GPU device lost or stuck")
        );
        watching.finish(|_| None);
    }

    #[test]
    fn a_lost_device_the_output_came_with_is_reported_until_the_end_and_no_other_is_opened_for_a_sink()
     {
        use pylon_media::video::{
            decode::{DecodedFrame, GpuDevice},
            present::{FrameOutput, PresentedFrame},
            watch::VideoKind,
        };

        struct NoopOutput;
        impl FrameOutput<DecodedFrame> for NoopOutput {
            fn present(&mut self, _frame: PresentedFrame) {}
            fn sink_removed(&mut self, _sink: SinkId) {}
        }

        let device = GpuDevice::software_only();
        let (mut watching, _notices) = Watching::start_custom(
            pylon_media::video::decode::probe_software(),
            // Opening it would say so.
            DecodeAdapter::Named("no such adapter".into()),
            PlayedClocks::new(1),
            SenderReports::default(),
            Instant::now(),
            CustomVideoOutput {
                output: Box::new(NoopOutput),
                device: Some(device.clone()),
                layout: SurfaceLayout::Linear,
                on_feedback: None,
            },
        )
        .unwrap();
        device.mark_stuck();
        let (_feed, frames) = std::sync::mpsc::sync_channel(1);
        let sink = WatchedSink {
            id: SinkId(1),
            codec: RecvCodec::Vp9,
            spatial_layers: 1,
            frames,
            kind: VideoKind::Webcam,
            client: 7,
            stream_key: None,
        };
        let refused = watching.add(sink, &[]).unwrap_err();
        assert!(refused.contains("came with the output"), "{refused}");
        assert_eq!(
            watching.video_unusable_reason().as_deref(),
            Some("GPU device lost or stuck")
        );
        watching.finish(|_| None);
    }

    #[test]
    fn seconds_add_up_to_totals_and_a_size_is_listed_again_only_when_it_changed() {
        let (mut total, mut size) = (None, None);
        merge(&mut total, &mut size, window(60, &[(1280, 720, 5)]));
        merge(
            &mut total,
            &mut size,
            window(30, &[(1280, 720, 1_000_000), (640, 360, 1_500_000)]),
        );
        merge(&mut total, &mut size, window(120, &[(640, 360, 2_000_000)]));
        let total = total.unwrap();
        assert_eq!(total.pictures, 210);
        assert_eq!(total.first_handout_us, Some(60_000));
        assert_eq!(total.stays, 210);
        assert_eq!(total.stay_longest_us, 1_200_000);
        assert_eq!((total.long_stays, total.long_stays_total_us), (3, 450_000));
        assert_eq!(total.stay_histogram[16], 210);
        assert_eq!((total.late_most_us, total.late), (Some(-30), 3));
        assert_eq!(
            total
                .sizes
                .iter()
                .map(|s| (s.width, s.height, s.since_us))
                .collect::<Vec<_>>(),
            [(1280, 720, 5), (640, 360, 1_500_000)]
        );
        assert_eq!(
            (
                total.captured,
                total.capture_least_us,
                total.capture_most_us
            ),
            (210, Some(39_880), Some(60_120))
        );
        assert_eq!(total.capture_histogram[0], 210);
        assert_eq!(size, Some((640, 360)));
    }

    #[test]
    fn sizes_past_those_kept_are_counted_and_a_window_without_figures_changes_nothing() {
        let (mut total, mut size) = (None, None);
        let many: Vec<(u32, u32, u64)> = (0..SIZES_KEPT as u32)
            .map(|n| (100 + 2 * n, 100, n as u64))
            .collect();
        merge(&mut total, &mut size, window(10, &many));
        merge(&mut total, &mut size, window(10, &[(98, 100, 99)]));
        let mut empty = window(0, &[]);
        empty.late = 0;
        empty.late_most_us = None;
        empty.capture_least_us = None;
        empty.capture_most_us = None;
        empty.first_handout_us = None;
        let before = (total.clone(), size);
        merge(&mut total, &mut size, empty);
        assert_eq!((total.clone(), size), before);
        let total = total.unwrap();
        assert_eq!((total.sizes.len(), total.sizes_not_kept), (SIZES_KEPT, 1));
        assert_eq!(total.late_most_us, Some(-10));
        assert_eq!(total.capture_least_us, Some(39_990));
        assert_eq!(total.first_handout_us, Some(10_000));
        assert_eq!(size, Some((98, 100)));
    }

    #[test]
    fn merging_windows_after_size_overflow_does_not_double_count_an_unchanged_size() {
        // A second of 34 sizes: 33 kept and one more, to 800x600, only counted; its last size
        // says which.
        let many: Vec<(u32, u32, u64)> = (0..SIZES_KEPT as u32)
            .map(|n| (100 + 2 * n, 100, n as u64))
            .collect();
        let mut w1 = window(40, &many);
        w1.sizes_not_kept = 1;
        w1.last_size = Some(SizeSeen {
            width: 800,
            height: 600,
            since_us: 500_000,
        });

        // The next second lists its first picture's size afresh, though it is still 800x600.
        let w2 = window(60, &[(800, 600, 1_000_000)]);

        let (mut total, mut size) = (None, None);
        merge(&mut total, &mut size, w1);
        merge(&mut total, &mut size, w2);
        let total = total.unwrap();
        assert_eq!(
            total.sizes_not_kept, 1,
            "an unchanged size carried into the next window after an overflow must not be counted twice"
        );
    }
}
