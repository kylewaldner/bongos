//! The shaped titles of a diagram's boxes, kept per box, zoom bucket and dimming, so a title is
//! shaped once per bucket rather than on every frame. A box whose title changed is shaped again.

use std::collections::HashMap;

use gpui::SharedString;

/// A zoom bucket: zooms whose base-2 logarithm falls in the same quarter share one bucket, and
/// titles in it are shaped at one font size.
pub type ZoomBucket = i32;

/// Bucket steps per doubling of the zoom.
const STEPS_PER_DOUBLING: f64 = 4.0;

/// Entries of buckets further than this from the one in use are dropped by [`TextCache::prune`].
const KEEP_BUCKETS: ZoomBucket = 2;

/// The bucket of `zoom`.
pub fn zoom_bucket(zoom: f64) -> ZoomBucket {
    if !(zoom.is_finite() && zoom > 0.0) {
        return 0;
    }
    (zoom.log2() * STEPS_PER_DOUBLING).floor() as ZoomBucket
}

/// The zoom every title of `bucket` is shaped at: the lowest zoom of the bucket.
pub fn bucket_zoom(bucket: ZoomBucket) -> f64 {
    2f64.powf(f64::from(bucket) / STEPS_PER_DOUBLING)
}

/// The shaped titles, each a `T` (a shaped line when painting).
pub struct TextCache<T> {
    entries: HashMap<(SharedString, ZoomBucket, bool), (SharedString, T)>,
    shaped: usize,
}

impl<T> Default for TextCache<T> {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            shaped: 0,
        }
    }
}

impl<T> TextCache<T> {
    /// The title of box `id` in `bucket`, dimmed or not: the one shaped before when the title is
    /// the same, else what `shape` makes of it now.
    pub fn get_or_shape(
        &mut self,
        id: &SharedString,
        bucket: ZoomBucket,
        dimmed: bool,
        title: &SharedString,
        shape: impl FnOnce() -> T,
    ) -> &T {
        let key = (id.clone(), bucket, dimmed);
        let fresh = self
            .entries
            .get(&key)
            .is_none_or(|(shaped_title, _)| shaped_title != title);
        if fresh {
            self.shaped += 1;
            self.entries.insert(key.clone(), (title.clone(), shape()));
        }
        &self.entries[&key].1
    }

    /// How many titles were shaped since the cache was made.
    pub fn shaped_count(&self) -> usize {
        self.shaped
    }

    /// How many shaped titles are kept.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Drops every shaped title.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Drops the titles of buckets far from `current` and of boxes `keep` refuses.
    pub fn prune(&mut self, current: ZoomBucket, keep: impl Fn(&SharedString) -> bool) {
        self.entries
            .retain(|(id, bucket, _), _| (bucket - current).abs() <= KEEP_BUCKETS && keep(id));
    }
}
