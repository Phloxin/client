// What the window's banner says. Several things can be worth a banner at once; `Banners` keeps
// each of them and `says` is the one place that chooses, so that none is lost under another.

use std::time::{Duration, Instant};

/// How long a note about something that is over by now stays up.
pub const NOTE_TIME: Duration = Duration::from_secs(10);

/// The first picture of a layer that replaced a lost one has not been shown yet.
#[derive(Clone, Copy, Debug)]
struct Restarting {
    /// Pictures the layer had shown when it came.
    from: u64,
    /// Whether there is a tile for a picture to come to.
    expected: bool,
}

#[derive(Debug, Default)]
pub struct Banners {
    call_over: Option<String>,
    leaving: bool,
    /// The server no longer takes this session, or this version of the program.
    refused: Option<String>,
    /// Why there is no video, or only software video.
    video: Option<String>,
    restarting: Option<Restarting>,
    reconnecting: bool,
    note: Option<(Instant, String)>,
}

impl Banners {
    /// What to show at `now`: why the call is over first, then what is wrong now, in the order of
    /// how much it takes from the call, then what has passed.
    pub fn says(&self, now: Instant) -> Option<&str> {
        if let Some(why) = &self.call_over {
            return Some(why);
        }
        if self.leaving {
            return Some("Leaving…");
        }
        if let Some(why) = &self.refused {
            return Some(why);
        }
        if let Some(why) = &self.video {
            return Some(why);
        }
        if self
            .restarting
            .is_some_and(|restarting| restarting.expected)
        {
            return Some("Video is restarting…");
        }
        if self.reconnecting {
            return Some("Reconnecting to server…");
        }
        self.note
            .as_ref()
            .filter(|(said, _)| now.saturating_duration_since(*said) < NOTE_TIME)
            .map(|(_, note)| note.as_str())
    }

    pub fn call_over(&mut self, why: String) {
        self.call_over = Some(why);
    }

    pub fn leaving(&mut self) {
        self.leaving = true;
    }

    pub fn refused(&mut self, why: String) {
        self.refused = Some(why);
    }

    pub fn reconnecting(&mut self, reconnecting: bool) {
        self.reconnecting = reconnecting;
    }

    /// Something that has happened and is over.
    pub fn note(&mut self, now: Instant, note: String) {
        self.note = Some((now, note));
    }

    /// Video is off, on its way back, or in software only.
    pub fn video_down(&mut self, why: String) {
        self.video = Some(why);
        self.restarting = None;
    }

    /// A layer that has shown `shown` pictures so far replaced a lost one. `expected` when a tile
    /// was waiting for it: with none there is no picture that could prove the recovery.
    pub fn video_restarting(&mut self, shown: u64, expected: bool) {
        self.video = None;
        self.restarting = expected.then_some(Restarting {
            from: shown,
            expected,
        });
    }

    /// The layer has shown `shown` pictures so far, and there are tiles or there are none. True
    /// when the banner may say something else now.
    pub fn pictures(&mut self, now: Instant, shown: u64, tiles: bool) -> bool {
        let Some(restarting) = &mut self.restarting else {
            return false;
        };
        if shown > restarting.from {
            self.restarting = None;
            self.note(now, "Video recovered cleanly".into());
            return true;
        }
        // The call takes every stream away and brings it back, but one may end meanwhile.
        std::mem::replace(&mut restarting.expected, tiles) != tiles
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: Duration = Duration::from_secs(1);

    /// Everything the banner can say, the most important first, with how it comes up. Those of
    /// one rank never stand together: the later one replaces the earlier.
    type Said = (u8, &'static str, fn(&mut Banners, Instant));
    const SAID: [Said; 9] = [
        (0, "voice ended: kicked", |b, _| {
            b.call_over("voice ended: kicked".into());
        }),
        (1, "Leaving…", |b, _| b.leaving()),
        (2, "Session expired: signed in elsewhere", |b, _| {
            b.refused("Session expired: signed in elsewhere".into());
        }),
        (2, "Update required: 0.2", |b, _| {
            b.refused("Update required: 0.2".into());
        }),
        (3, "Video is off (audio continues): no device", |b, _| {
            b.video_down("Video is off (audio continues): no device".into());
        }),
        (3, "Video is restarting…", |b, _| {
            b.video_restarting(0, true);
        }),
        (4, "Reconnecting to server…", |b, _| b.reconnecting(true)),
        (5, "Video recovered cleanly", |b, now| {
            b.note(now, "Video recovered cleanly".into());
        }),
        (5, "Rejoined call after crash (signal 9)", |b, now| {
            b.note(now, "Rejoined call after crash (signal 9)".into());
        }),
    ];

    #[test]
    fn of_two_things_to_say_the_more_important_is_said_whichever_came_first() {
        let now = Instant::now();
        for (rank_a, a, say_a) in SAID {
            let mut alone = Banners::default();
            say_a(&mut alone, now);
            assert_eq!(alone.says(now), Some(a));
            for (rank_b, b, say_b) in SAID {
                let mut banners = Banners::default();
                say_a(&mut banners, now);
                say_b(&mut banners, now);
                let expected = if rank_a < rank_b { a } else { b };
                assert_eq!(banners.says(now), Some(expected), "{a:?}, then {b:?}");
            }
        }
    }

    #[test]
    fn a_note_of_something_past_goes_after_10_s_and_what_is_wrong_still_stays() {
        let now = Instant::now();
        for (rank, text, say) in SAID.into_iter().rev() {
            let mut banners = Banners::default();
            say(&mut banners, now);
            assert_eq!(banners.says(now + 9 * S), Some(text));
            let later = banners.says(now + 10 * S);
            assert_eq!(later, (rank < 5).then_some(text));
        }
    }

    #[test]
    fn what_was_hidden_is_said_once_the_more_important_is_over() {
        let now = Instant::now();
        let mut banners = Banners::default();
        banners.reconnecting(true);
        banners.video_down("Recovering video device (attempt 1): lost".into());
        banners.video_restarting(0, true);
        banners.pictures(now, 1, true);
        assert_eq!(banners.says(now), Some("Reconnecting to server…"));
        banners.reconnecting(false);
        assert_eq!(banners.says(now), Some("Video recovered cleanly"));
    }

    #[test]
    fn video_is_said_recovered_with_the_first_picture_after_it_and_not_before() {
        let now = Instant::now();
        let mut banners = Banners::default();
        banners.video_down("Recovering video device (attempt 1): lost".into());
        banners.video_restarting(40, true);
        for shown in [40, 40] {
            banners.pictures(now, shown, true);
            assert_eq!(banners.says(now), Some("Video is restarting…"));
        }
        assert!(banners.pictures(now + 5 * S, 41, true));
        assert_eq!(banners.says(now + 14 * S), Some("Video recovered cleanly"));
        assert_eq!(banners.says(now + 15 * S), None);
    }

    #[test]
    fn with_no_tile_for_a_picture_nothing_is_said_to_restart_or_to_have_recovered() {
        let now = Instant::now();
        let mut banners = Banners::default();
        banners.video_down("Recovering video device (attempt 1): lost".into());
        banners.video_restarting(0, false);
        assert_eq!(banners.says(now), None);

        // The stream that was waited for ended meanwhile.
        banners.video_restarting(0, true);
        assert!(banners.pictures(now, 0, false));
        assert_eq!(banners.says(now), None);
        assert!(banners.pictures(now, 0, true));
        assert_eq!(banners.says(now), Some("Video is restarting…"));
    }
}
