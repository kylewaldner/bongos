use std::collections::HashMap;

use crate::id::BufferId;

/// Tracks which buffers were used most recently with a logical counter, not a
/// clock.
#[derive(Clone, Debug, Default)]
pub struct Recency {
    counter: u64,
    last_touch: HashMap<BufferId, u64>,
}

impl Recency {
    /// An empty tracker.
    pub fn new() -> Self {
        Self::default()
    }

    /// Marks `id` as the most recently used buffer.
    pub fn touch(&mut self, id: BufferId) {
        self.counter += 1;
        self.last_touch.insert(id, self.counter);
    }

    /// Drops `id` from the tracker.
    pub fn forget(&mut self, id: BufferId) {
        self.last_touch.remove(&id);
    }

    /// Every tracked buffer, most recently touched first.
    pub fn most_recent_first(&self) -> Vec<BufferId> {
        let mut ids: Vec<(BufferId, u64)> =
            self.last_touch.iter().map(|(id, n)| (*id, *n)).collect();
        ids.sort_by_key(|entry| std::cmp::Reverse(entry.1));
        ids.into_iter().map(|(id, _)| id).collect()
    }

    /// Picks the buffer a window should switch to. `window_history` lists the
    /// buffers this window showed, most recent first; its first entry is the
    /// current buffer and is skipped, as is anything in `shown_elsewhere`.
    /// Candidates are ordered by this tracker, most recent first; candidates
    /// the tracker does not know come after known ones, in history order.
    /// Returns `None` when no candidate is left.
    pub fn most_recent_other(
        &self,
        window_history: &[BufferId],
        shown_elsewhere: &[BufferId],
    ) -> Option<BufferId> {
        let current = window_history.first().copied();
        window_history
            .iter()
            .enumerate()
            .filter(|(_, id)| Some(**id) != current && !shown_elsewhere.contains(id))
            .min_by_key(|(position, id)| match self.last_touch.get(id) {
                Some(n) => (0u8, std::cmp::Reverse(*n), 0usize),
                None => (1u8, std::cmp::Reverse(0), *position),
            })
            .map(|(_, id)| *id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(n: u64) -> BufferId {
        BufferId::new(n)
    }

    #[test]
    fn recency_orders_most_recent_first() {
        let mut r = Recency::new();
        r.touch(b(1));
        r.touch(b(2));
        r.touch(b(3));
        r.touch(b(1));
        assert_eq!(r.most_recent_first(), vec![b(1), b(3), b(2)]);
        r.forget(b(3));
        assert_eq!(r.most_recent_first(), vec![b(1), b(2)]);
    }

    #[test]
    fn most_recent_other_skips_shown_and_current_and_falls_back_to_none() {
        let mut r = Recency::new();
        r.touch(b(1));
        r.touch(b(2));
        r.touch(b(3));
        r.touch(b(4));
        // Current is 4; 3 is shown elsewhere; 1 is more recent than 2? No: 2 is.
        let history = [b(4), b(1), b(2), b(3)];
        assert_eq!(r.most_recent_other(&history, &[b(3)]), Some(b(2)));
        assert_eq!(r.most_recent_other(&history, &[b(3), b(2)]), Some(b(1)));
        assert_eq!(r.most_recent_other(&history, &[b(1), b(2), b(3)]), None);
        assert_eq!(r.most_recent_other(&[b(4)], &[]), None);
        assert_eq!(r.most_recent_other(&[], &[]), None);
    }

    #[test]
    fn most_recent_other_puts_unknown_ids_after_known_ones() {
        let mut r = Recency::new();
        r.touch(b(2));
        let history = [b(9), b(7), b(2), b(8)];
        assert_eq!(r.most_recent_other(&history, &[b(2)]), Some(b(7)));
        assert_eq!(r.most_recent_other(&history, &[]), Some(b(2)));
    }
}
