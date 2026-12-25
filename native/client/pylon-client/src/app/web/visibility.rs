//! Multi-window surface visibility tracking and per-window `RenderImage` drop queues.
//!
//! A surface may move between the main window and any pop-out window. A surface is visible if it
//! was painted during the most recent frame of at least one open window, so finishing a frame on
//! the main window never hides a surface currently painted in a pop-out window.
//!
//! Each GPUI window owns its own GPU sprite atlas, so a `RenderImage` painted into a window must
//! be released via `window.drop_image` on every window where it was painted.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::Hash;

/// Tracks which surfaces were painted in each open window and emits `hidden` transitions only when
/// a surface's visibility across all windows actually changes.
#[derive(Debug)]
pub(crate) struct VisibilityTracker<K, W> {
    /// Surfaces seen during the frame currently being painted for each window.
    pending: HashMap<W, BTreeSet<K>>,
    /// Surfaces painted during the most recently completed frame of each open window.
    committed: HashMap<W, BTreeSet<K>>,
    /// Last hidden state reported per tracked surface.
    known_hidden: BTreeMap<K, bool>,
}

impl<K, W> Default for VisibilityTracker<K, W> {
    fn default() -> Self {
        Self {
            pending: HashMap::new(),
            committed: HashMap::new(),
            known_hidden: BTreeMap::new(),
        }
    }
}

impl<K: Clone + Ord, W: Copy + Eq + Hash> VisibilityTracker<K, W> {
    /// Registers a newly opened surface as initially visible until a render pass proves otherwise.
    pub(crate) fn add_surface(&mut self, key: K) {
        self.known_hidden.entry(key).or_insert(false);
    }

    /// Removes a closed surface from every window set and stops tracking it.
    pub(crate) fn remove_surface(&mut self, key: &K) {
        self.known_hidden.remove(key);
        for set in self.pending.values_mut() {
            set.remove(key);
        }
        for set in self.committed.values_mut() {
            set.remove(key);
        }
    }

    /// Starts a new render frame on `window`.
    pub(crate) fn begin_window_frame(&mut self, window: W) {
        self.pending.entry(window).or_default().clear();
    }

    /// Records that `key` was painted visibly inside `window` during the current frame. Returns
    /// `true` if the surface just transitioned from hidden to visible so callers can un-hide it
    /// immediately before the frame finishes.
    pub(crate) fn mark_painted(&mut self, window: W, key: &K) -> bool {
        self.pending.entry(window).or_default().insert(key.clone());
        let was_hidden = self.known_hidden.get(key).copied().unwrap_or(false);
        if was_hidden {
            self.known_hidden.insert(key.clone(), false);
            return true;
        }
        false
    }

    /// Finishes the current render frame on `window` and returns every `(key, hidden)` transition
    /// across all tracked surfaces.
    pub(crate) fn end_window_frame(&mut self, window: W) -> Vec<(K, bool)> {
        let painted = self.pending.remove(&window).unwrap_or_default();
        self.committed.insert(window, painted);
        self.reconcile()
    }

    /// Clears `window`'s painted records when minimized or hidden and returns any surfaces that
    /// are no longer visible in any remaining window.
    pub(crate) fn set_window_hidden(&mut self, window: W) -> Vec<(K, bool)> {
        self.pending.remove(&window);
        self.committed.remove(&window);
        self.reconcile()
    }

    /// Drops a closed window's painted records and returns any surfaces that are no longer painted
    /// in any remaining window.
    pub(crate) fn window_closed(&mut self, window: W) -> Vec<(K, bool)> {
        self.set_window_hidden(window)
    }

    /// Whether `key` is currently visible in at least one window (either painted during an
    /// in-progress frame or in the most recent committed frame).
    pub(crate) fn is_visible(&self, key: &K) -> bool {
        self.pending.values().any(|s| s.contains(key))
            || self.committed.values().any(|s| s.contains(key))
    }

    fn reconcile(&mut self) -> Vec<(K, bool)> {
        let mut transitions = Vec::new();
        for (key, was_hidden) in &mut self.known_hidden {
            let visible = self.committed.values().any(|set| set.contains(key))
                || self.pending.values().any(|set| set.contains(key));
            let hidden = !visible;
            if hidden != *was_hidden {
                *was_hidden = hidden;
                transitions.push((key.clone(), hidden));
            }
        }
        transitions
    }
}

/// Holds a single frame image alongside every window whose GPU atlas it has been painted into.
#[derive(Debug, Clone)]
pub(crate) struct TrackedFrame<W, I> {
    pub(crate) image: I,
    painted_on: Vec<W>,
}

impl<W: Copy + Eq, I> TrackedFrame<W, I> {
    pub(crate) fn new(image: I) -> Self {
        Self {
            image,
            painted_on: Vec::new(),
        }
    }

    pub(crate) fn mark_painted_on(&mut self, window: W) {
        if !self.painted_on.contains(&window) {
            self.painted_on.push(window);
        }
    }

    #[cfg(test)]
    pub(crate) fn painted_windows(&self) -> &[W] {
        &self.painted_on
    }
}

/// Per-window queue of replaced or closed frame images waiting to be dropped on their owning
/// window.
#[derive(Debug)]
pub(crate) struct DroppedImageQueue<W, I> {
    by_window: HashMap<W, Vec<I>>,
}

impl<W, I> Default for DroppedImageQueue<W, I> {
    fn default() -> Self {
        Self {
            by_window: HashMap::new(),
        }
    }
}

impl<W: Copy + Eq + Hash, I: Clone> DroppedImageQueue<W, I> {
    /// Queues `frame`'s image to be dropped on every window that painted it. Returns the list of
    /// windows that now have newly queued drops.
    pub(crate) fn enqueue(&mut self, frame: TrackedFrame<W, I>) -> Vec<W> {
        let mut touched = Vec::with_capacity(frame.painted_on.len());
        for window in frame.painted_on {
            self.by_window
                .entry(window)
                .or_default()
                .push(frame.image.clone());
            touched.push(window);
        }
        touched
    }

    /// Takes all queued images waiting to be released on `window`.
    pub(crate) fn drain_window(&mut self, window: W) -> Vec<I> {
        self.by_window.remove(&window).unwrap_or_default()
    }

    /// Discards queued drops for a window that has already closed (its atlas is already gone).
    pub(crate) fn discard_window(&mut self, window: W) {
        self.by_window.remove(&window);
    }

    #[cfg(test)]
    pub(crate) fn pending_count(&self, window: W) -> usize {
        self.by_window.get(&window).map_or(0, Vec::len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popout_surface_stays_visible_when_main_window_renders_without_it() {
        let mut tracker: VisibilityTracker<&str, u32> = VisibilityTracker::default();
        tracker.add_surface("room-1");

        // Frame 1 on popout window 2 paints room-1.
        tracker.begin_window_frame(2);
        assert!(!tracker.mark_painted(2, &"room-1"));
        assert!(tracker.end_window_frame(2).is_empty());
        assert!(tracker.is_visible(&"room-1"));

        // Repeated frames on main window 1 do NOT paint room-1 and must NOT hide it.
        for _ in 0..5 {
            tracker.begin_window_frame(1);
            assert!(tracker.end_window_frame(1).is_empty());
            assert!(tracker.is_visible(&"room-1"));
        }

        // Closing popout window 2 hides room-1 because no window paints it anymore.
        assert_eq!(tracker.window_closed(2), vec![("room-1", true)]);
        assert!(!tracker.is_visible(&"room-1"));

        // Docking it back into main window 1 un-hides it immediately on paint.
        tracker.begin_window_frame(1);
        assert!(tracker.mark_painted(1, &"room-1"));
        assert!(tracker.end_window_frame(1).is_empty());
        assert!(tracker.is_visible(&"room-1"));
    }

    #[test]
    fn surface_scrolled_off_screen_transitions_hidden_and_back() {
        let mut tracker: VisibilityTracker<&str, u32> = VisibilityTracker::default();
        tracker.add_surface("yt-1");

        tracker.begin_window_frame(1);
        tracker.mark_painted(1, &"yt-1");
        assert!(tracker.end_window_frame(1).is_empty());

        // Scrolled out of viewport: not painted this frame -> becomes hidden.
        tracker.begin_window_frame(1);
        assert_eq!(tracker.end_window_frame(1), vec![("yt-1", true)]);
        assert!(!tracker.is_visible(&"yt-1"));

        // Subsequent hidden frames do not repeat transitions.
        tracker.begin_window_frame(1);
        assert!(tracker.end_window_frame(1).is_empty());

        // Scrolled back in: immediately transitions visible.
        tracker.begin_window_frame(1);
        assert!(tracker.mark_painted(1, &"yt-1"));
        assert!(tracker.end_window_frame(1).is_empty());
        assert!(tracker.is_visible(&"yt-1"));
    }

    #[test]
    fn dropped_image_queue_tracks_every_window_that_painted_a_frame() {
        let mut queue: DroppedImageQueue<u32, &'static str> = DroppedImageQueue::default();

        // A frame never painted anywhere requires no GPU drop.
        let unpainted = TrackedFrame::new("frame-0");
        assert!(queue.enqueue(unpainted).is_empty());

        // A frame painted on main (1) then moved and painted on popout (2) queues drops for both.
        let mut moved = TrackedFrame::new("frame-1");
        moved.mark_painted_on(1);
        moved.mark_painted_on(1); // deduplicated
        moved.mark_painted_on(2);
        assert_eq!(moved.painted_windows(), &[1, 2]);

        let touched = queue.enqueue(moved);
        assert_eq!(touched, vec![1, 2]);
        assert_eq!(queue.pending_count(1), 1);
        assert_eq!(queue.pending_count(2), 1);

        assert_eq!(queue.drain_window(1), vec!["frame-1"]);
        assert_eq!(queue.pending_count(1), 0);
        assert_eq!(queue.pending_count(2), 1);

        // Discarding a closed window drops its pending list cleanly.
        queue.discard_window(2);
        assert_eq!(queue.pending_count(2), 0);
    }
}
