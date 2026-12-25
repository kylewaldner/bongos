//! The search engine of isearch. The engine itself lives in `bongos_search_backend`; this module
//! keeps the names isearch and its callers use, and the count of matches by start.

use bongos_isearch_model::Direction;
use multi_buffer::MultiBufferOffset;
use multi_buffer::MultiBufferSnapshot;
use project::search::SearchQuery;
use std::ops::Range;

pub use bongos_search_backend::QueryCache as Engine;
pub use bongos_search_backend::{
    COUNT_WINDOW, Cancel, FindOutcome, InvalidPattern, build_query, find_with_hook,
    forward_candidates, in_range, is_multiline, split,
};

/// The starts of every match, in order, up to `cap` of them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Count {
    pub starts: Vec<MultiBufferOffset>,
    /// The count stopped at the cap; there may be more matches.
    pub capped: bool,
}

impl Count {
    /// The zero-based index of the match starting at `start`.
    pub fn index_of(&self, start: MultiBufferOffset) -> Option<usize> {
        self.starts.binary_search(&start).ok()
    }
}

impl From<bongos_search_backend::Matches> for Count {
    fn from(matches: bongos_search_backend::Matches) -> Self {
        Self {
            starts: matches
                .ranges
                .into_iter()
                .map(|range| range.start)
                .collect(),
            capped: matches.capped,
        }
    }
}

/// The match nearest to `from`, as [`bongos_search_backend::find`]. `None` when nothing matches or
/// the search was canceled; [`find_outcome`] tells them apart.
pub fn find(
    snapshot: &MultiBufferSnapshot,
    query: &SearchQuery,
    from: MultiBufferOffset,
    direction: Direction,
    wrap: bool,
    cancel: &Cancel,
) -> Option<Range<MultiBufferOffset>> {
    find_outcome(snapshot, query, from, direction, wrap, cancel).found()
}

/// [`find`], telling a canceled search apart from one that found nothing.
pub fn find_outcome(
    snapshot: &MultiBufferSnapshot,
    query: &SearchQuery,
    from: MultiBufferOffset,
    direction: Direction,
    wrap: bool,
    cancel: &Cancel,
) -> FindOutcome {
    bongos_search_backend::find(snapshot, query, from, direction, wrap, cancel)
}

/// Counts the matches of the whole multibuffer, stopping at `cap`: [`count_in`] over all of it.
pub fn count(
    snapshot: &MultiBufferSnapshot,
    query: &SearchQuery,
    cap: usize,
    cancel: &Cancel,
) -> Option<Count> {
    count_in(
        snapshot,
        query,
        MultiBufferOffset(0)..snapshot.len(),
        cap,
        cancel,
    )
}

/// Counts the matches lying wholly inside `range`, stopping at `cap`; `None` when canceled.
pub fn count_in(
    snapshot: &MultiBufferSnapshot,
    query: &SearchQuery,
    range: Range<MultiBufferOffset>,
    cap: usize,
    cancel: &Cancel,
) -> Option<Count> {
    bongos_search_backend::scan(snapshot, query, range, Some(cap), cancel).map(Count::from)
}

#[cfg(test)]
pub(crate) fn count_with_threads(
    snapshot: &MultiBufferSnapshot,
    query: &SearchQuery,
    cap: usize,
    cancel: &Cancel,
    threads: usize,
) -> Option<Count> {
    let all = MultiBufferOffset(0)..snapshot.len();
    bongos_search_backend::scan_with_threads(snapshot, query, all, Some(cap), cancel, threads)
        .map(Count::from)
}
