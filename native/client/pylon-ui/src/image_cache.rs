use std::collections::HashMap;
use std::hash::Hash;
use std::sync::Arc;

use gpui::{App, RenderImage, Window};

/// Decoded bytes an [`ImageCache`] holds by default (256 MiB).
pub const IMAGE_CACHE_BUDGET: u64 = 256 * 1024 * 1024;

/// What an [`ImageCache`] holds and has done since it was made.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ImageCacheStats {
    /// Decoded bytes held now, all frames of animations included.
    pub held_bytes: u64,
    /// Pictures held now.
    pub pictures: usize,
    /// Calls of [`ImageCache::show`] that found their picture.
    pub hits: u64,
    /// Calls of [`ImageCache::show`] that did not.
    pub misses: u64,
    /// Pictures dropped to stay within the budget.
    pub evictions: u64,
}

struct Entry {
    image: Arc<RenderImage>,
    bytes: u64,
    /// The frame it was last shown in, and its place among everything shown.
    frame: u64,
    turn: u64,
}

/// Decoded pictures by key, within a budget of decoded bytes. The picture shown longest ago goes
/// first, from the window's texture atlas too; one that is on screen never goes, even if that
/// means holding more than the budget for as long as it is there.
///
/// A window has one, since the atlas is the window's. Its root view calls
/// [`begin_frame`](Self::begin_frame) at the start of each render, and every view that draws a
/// picture asks for it with [`show`](Self::show) in each of its renders and keeps the key, not the
/// picture: a picture kept elsewhere stays in memory after it is dropped here.
pub struct ImageCache<K> {
    entries: HashMap<K, Entry>,
    budget: u64,
    frame: u64,
    turn: u64,
    stats: ImageCacheStats,
}

impl<K: Eq + Hash + Clone> Default for ImageCache<K> {
    fn default() -> Self {
        Self::new(IMAGE_CACHE_BUDGET)
    }
}

impl<K: Eq + Hash + Clone> ImageCache<K> {
    pub fn new(budget_bytes: u64) -> Self {
        Self {
            entries: HashMap::new(),
            budget: budget_bytes,
            frame: 0,
            turn: 0,
            stats: ImageCacheStats::default(),
        }
    }

    /// Starts a frame: what was on screen until now and is not shown again may be dropped.
    pub fn begin_frame(&mut self, window: &mut Window, cx: &mut App) {
        self.frame += 1;
        let dropped = self.trim();
        drop_from_atlas(dropped, window, cx);
    }

    /// The picture for `key`, marked as shown in this frame. `None` when it is not held: the
    /// caller decodes it and hands it to [`insert`](Self::insert).
    pub fn show(&mut self, key: &K) -> Option<Arc<RenderImage>> {
        let Some(entry) = self.entries.get_mut(key) else {
            self.stats.misses += 1;
            return None;
        };
        self.stats.hits += 1;
        self.turn += 1;
        entry.frame = self.frame;
        entry.turn = self.turn;
        Some(entry.image.clone())
    }

    /// Whether the picture is held. Neither counted nor marked as shown.
    pub fn contains(&self, key: &K) -> bool {
        self.entries.contains_key(key)
    }

    /// Takes in a decoded picture, in place of one held under the same key, and drops others to
    /// stay within the budget. A new picture counts as shown now.
    pub fn insert(&mut self, key: K, image: Arc<RenderImage>, window: &mut Window, cx: &mut App) {
        let dropped = self.put(key, image);
        drop_from_atlas(dropped, window, cx);
    }

    /// Drops one picture, for example because its message was deleted.
    pub fn remove(&mut self, key: &K, window: &mut Window, cx: &mut App) {
        let dropped = self.take(key);
        drop_from_atlas(dropped, window, cx);
    }

    /// Drops every picture, for example because the session ended.
    pub fn clear(&mut self, window: &mut Window, cx: &mut App) {
        self.stats.held_bytes = 0;
        let dropped: Vec<_> = self.entries.drain().map(|(_, entry)| entry.image).collect();
        drop_from_atlas(dropped, window, cx);
    }

    pub fn stats(&self) -> ImageCacheStats {
        ImageCacheStats {
            pictures: self.entries.len(),
            ..self.stats
        }
    }

    fn put(&mut self, key: K, image: Arc<RenderImage>) -> Vec<Arc<RenderImage>> {
        let mut dropped: Vec<_> = self.take(&key).into_iter().collect();
        let bytes = decoded_bytes(&image);
        self.turn += 1;
        self.stats.held_bytes += bytes;
        self.entries.insert(
            key,
            Entry {
                image,
                bytes,
                frame: self.frame,
                turn: self.turn,
            },
        );
        dropped.extend(self.trim());
        dropped
    }

    fn take(&mut self, key: &K) -> Option<Arc<RenderImage>> {
        let entry = self.entries.remove(key)?;
        self.stats.held_bytes -= entry.bytes;
        Some(entry.image)
    }

    /// Takes out what is over the budget, shown longest ago first.
    fn trim(&mut self) -> Vec<Arc<RenderImage>> {
        if self.stats.held_bytes <= self.budget {
            return Vec::new();
        }
        // While a frame is being built, what the one before showed is still on screen and most
        // likely about to be shown again.
        let mut idle: Vec<_> = self
            .entries
            .iter()
            .filter(|(_, entry)| entry.frame + 1 < self.frame)
            .map(|(key, entry)| (entry.turn, key.clone()))
            .collect();
        idle.sort_unstable_by_key(|(turn, _)| *turn);

        let mut dropped = Vec::new();
        for (_, key) in idle {
            if self.stats.held_bytes <= self.budget {
                break;
            }
            self.stats.evictions += 1;
            dropped.extend(self.take(&key));
        }
        dropped
    }
}

fn decoded_bytes(image: &RenderImage) -> u64 {
    (0..image.frame_count())
        .filter_map(|frame| image.as_bytes(frame))
        .map(|bytes| bytes.len() as u64)
        .sum()
}

/// GPUI keeps the texture of a picture that is still painted until it no longer is.
fn drop_from_atlas(
    images: impl IntoIterator<Item = Arc<RenderImage>>,
    window: &mut Window,
    cx: &mut App,
) {
    for image in images {
        cx.drop_image(image, Some(window));
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use gpui::{Context, ImageFrame, Render, Styled as _, div, img, prelude::*, px};

    use super::*;

    /// A picture of `bytes` decoded bytes over `frames` frames, four pixels high.
    fn picture(bytes: u32, frames: u32) -> Arc<RenderImage> {
        let width = bytes / frames / 16;
        Arc::new(RenderImage::from_frames((0..frames).map(|_| {
            ImageFrame::from_bgra(
                width,
                4,
                vec![9; width as usize * 16],
                Duration::from_millis(50),
            )
            .expect("the size matches")
        })))
    }

    /// Starts a frame without a window; gives how many pictures were dropped.
    fn next_frame(cache: &mut ImageCache<u32>) -> usize {
        cache.frame += 1;
        cache.trim().len()
    }

    #[test]
    fn the_budget_holds_and_the_picture_shown_longest_ago_goes_first() {
        let mut cache = ImageCache::new(1000);
        for key in 0..3 {
            next_frame(&mut cache);
            assert!(cache.put(key, picture(400, 1)).is_empty() || key == 2);
        }
        // 0 was last shown two frames before 2 came in.
        assert!(!cache.contains(&0));
        assert_eq!(cache.stats().held_bytes, 800);

        next_frame(&mut cache);
        assert!(cache.show(&1).is_some());
        next_frame(&mut cache);
        next_frame(&mut cache);
        // Of the two left, 2 came later but 1 was shown later.
        cache.put(3, picture(400, 1));
        assert!(cache.contains(&1) && !cache.contains(&2));
        assert_eq!(cache.stats().held_bytes, 800);
        assert_eq!(cache.stats().evictions, 2);
    }

    #[test]
    fn within_a_frame_the_order_of_showing_decides() {
        let mut cache = ImageCache::new(800);
        cache.put(1, picture(400, 1));
        cache.put(2, picture(400, 1));
        cache.show(&1);
        next_frame(&mut cache);
        next_frame(&mut cache);
        cache.put(3, picture(400, 1));
        assert!(cache.contains(&1) && !cache.contains(&2));
    }

    #[test]
    fn a_picture_on_screen_stays_even_over_the_budget_and_goes_once_it_is_off() {
        let mut cache = ImageCache::new(1000);
        cache.put(1, picture(800, 1));
        cache.put(2, picture(800, 1));
        for _ in 0..5 {
            next_frame(&mut cache);
            assert!(cache.show(&1).is_some() && cache.show(&2).is_some());
            // Another coming in now takes neither away.
            cache.put(3, picture(400, 1));
            assert!(cache.contains(&1) && cache.contains(&2));
        }
        // Only 2 goes on being shown.
        next_frame(&mut cache);
        cache.show(&2);
        next_frame(&mut cache);
        assert!(!cache.contains(&1) && cache.contains(&2));
        assert_eq!(cache.stats().held_bytes, 800);
    }

    #[test]
    fn the_counters_tell_what_happened() {
        let mut cache = ImageCache::new(1000);
        assert!(cache.show(&1).is_none());
        cache.put(1, picture(480, 3));
        assert!(cache.show(&1).is_some());
        assert!(cache.show(&1).is_some());
        assert!(cache.contains(&1) && !cache.contains(&2));
        assert_eq!(
            cache.stats(),
            ImageCacheStats {
                held_bytes: 480,
                pictures: 1,
                hits: 2,
                misses: 1,
                evictions: 0,
            }
        );
        // A second picture under the same key takes the first one's place.
        let dropped = cache.put(1, picture(80, 1));
        assert_eq!(dropped.len(), 1);
        assert_eq!(cache.stats().held_bytes, 80);
        assert_eq!(cache.stats().evictions, 0);
    }

    struct Feed {
        cache: ImageCache<u32>,
        shown: Vec<u32>,
    }

    impl Render for Feed {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            self.cache.begin_frame(window, cx);
            let images: Vec<_> = self
                .shown
                .iter()
                .filter_map(|key| self.cache.show(key))
                .collect();
            div().children(images.into_iter().map(|image| img(image).size(px(20.0))))
        }
    }

    #[gpui::test]
    fn a_dropped_picture_leaves_the_windows_atlas(cx: &mut gpui::TestAppContext) {
        let first = picture(400, 1);
        let id = first.id;
        let (feed, cx) = cx.add_window_view(|_, _| Feed {
            cache: ImageCache::new(500),
            shown: vec![1],
        });
        let held = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, _| window.has_image_frame_atlas_entry(id, 0))
        };

        feed.update_in(cx, |feed, window, cx| {
            feed.cache.insert(1, first, window, cx);
            cx.notify();
        });
        cx.run_until_parked();
        assert!(held(cx));

        // On screen: one more picture than fits does not take it away.
        feed.update_in(cx, |feed, window, cx| {
            feed.cache.insert(2, picture(400, 1), window, cx);
            feed.shown = vec![1, 2];
            cx.notify();
        });
        cx.run_until_parked();
        assert!(held(cx) && feed.read_with(cx, |feed, _| feed.cache.contains(&1)));

        for _ in 0..3 {
            feed.update(cx, |feed, cx| {
                feed.shown = vec![2];
                cx.notify();
            });
            cx.run_until_parked();
        }
        assert!(!feed.read_with(cx, |feed, _| feed.cache.contains(&1)));
        assert!(!held(cx));
    }
}
