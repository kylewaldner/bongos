use crate::id::BufferId;

/// A hidden file buffer with its parse state kept in memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HiddenFile {
    /// The buffer.
    pub id: BufferId,
    /// Whether the buffer has unsaved changes.
    pub dirty: bool,
}

/// Names the live-process buffer to kill when too many are hidden.
/// `hidden_live` is ordered most recent first. Returns the oldest one only
/// when there are more than `limit`, else `None`.
pub fn over_limit(hidden_live: &[BufferId], limit: usize) -> Option<BufferId> {
    if hidden_live.len() > limit {
        hidden_live.last().copied()
    } else {
        None
    }
}

/// Lists the hidden file buffers whose parsed state should be released,
/// oldest first. `hidden` is ordered most recent first; the `keep` most
/// recent clean buffers stay. A dirty buffer is never released and does not
/// count toward `keep`.
pub fn release_plan(hidden: &[HiddenFile], keep: usize) -> Vec<BufferId> {
    let mut released: Vec<BufferId> = hidden
        .iter()
        .filter(|f| !f.dirty)
        .skip(keep)
        .map(|f| f.id)
        .collect();
    released.reverse();
    released
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(n: u64) -> BufferId {
        BufferId::new(n)
    }

    #[test]
    fn over_limit_names_the_oldest_only_above_the_limit() {
        let live = [b(3), b(2), b(1)];
        assert_eq!(over_limit(&live, 2), Some(b(1)));
        assert_eq!(over_limit(&live, 3), None);
        assert_eq!(over_limit(&live, 8), None);
        assert_eq!(over_limit(&[], 0), None);
    }

    #[test]
    fn a_dirty_buffer_is_never_in_a_release_plan() {
        let hidden = [
            HiddenFile {
                id: b(5),
                dirty: false,
            },
            HiddenFile {
                id: b(4),
                dirty: true,
            },
            HiddenFile {
                id: b(3),
                dirty: false,
            },
            HiddenFile {
                id: b(2),
                dirty: true,
            },
            HiddenFile {
                id: b(1),
                dirty: false,
            },
        ];
        assert_eq!(release_plan(&hidden, 1), vec![b(1), b(3)]);
        assert_eq!(release_plan(&hidden, 0), vec![b(1), b(3), b(5)]);
        assert_eq!(release_plan(&hidden, 3), Vec::<BufferId>::new());
    }
}
