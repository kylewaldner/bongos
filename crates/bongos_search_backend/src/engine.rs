//! The search engine: finds and lists matches of a compiled pattern in a multibuffer
//! snapshot. Every operation is a plain sync function over a cheap-to-clone snapshot, meant to run
//! in `cx.background_spawn`. Text is searched in line-aligned windows so a search can stop between
//! them when its [`Cancel`] is set. Deleted diff hunks are not searched.

use bongos_isearch_model::{Compiled, Direction, SearchSpec, compile, window};
use futures::executor::block_on;
use language::{Bias, BufferSnapshot, Point};
use multi_buffer::{Anchor, MultiBufferOffset, MultiBufferRow, MultiBufferSnapshot, ToOffset as _};
use project::search::SearchQuery;
use std::num::NonZeroUsize;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use util::paths::PathMatcher;

/// Size of the windows `count` walks; each one is split into pieces searched in parallel.
pub const COUNT_WINDOW: usize = 1024 * 1024;
/// Size of the pieces of a count window. The cancel flag is checked before each piece.
const COUNT_PIECE: usize = 64 * 1024;

/// A cancel flag shared between the requester and a running search. Clones share the flag.
#[derive(Clone, Debug, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn is_canceled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// The pattern does not compile (an invalid regexp). Holds the compiler's message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvalidPattern(pub String);

/// Holds the query compiled from the last spec, so a repeated search does not compile it again.
#[derive(Default)]
pub struct QueryCache {
    cached: Option<(Compiled, Result<Arc<SearchQuery>, InvalidPattern>)>,
}

impl QueryCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// The query for `spec`, rebuilt only when the compiled pattern differs from the last one.
    pub fn query(&mut self, spec: &SearchSpec) -> Result<Arc<SearchQuery>, InvalidPattern> {
        let compiled = compile(spec);
        if let Some((cached, result)) = &self.cached
            && *cached == compiled
        {
            return result.clone();
        }
        let result = build_query(&compiled);
        self.cached = Some((compiled, result.clone()));
        result
    }
}

/// Builds the zed search query for a compiled pattern. A regexp that does not compile is an
/// [`InvalidPattern`].
pub fn build_query(compiled: &Compiled) -> Result<Arc<SearchQuery>, InvalidPattern> {
    build_query_with(compiled, false)
}

/// [`build_query`] for a regexp that keeps one match per line when `one_match_per_line` is set. A
/// text pattern has no such flag and ignores it.
pub fn build_query_with(
    compiled: &Compiled,
    one_match_per_line: bool,
) -> Result<Arc<SearchQuery>, InvalidPattern> {
    let query = if compiled.regex {
        SearchQuery::regex(
            &compiled.pattern,
            compiled.whole_word,
            compiled.case_sensitive,
            false,
            one_match_per_line,
            PathMatcher::default(),
            PathMatcher::default(),
            false,
            None,
        )
    } else {
        SearchQuery::text(
            &compiled.pattern,
            compiled.whole_word,
            compiled.case_sensitive,
            false,
            PathMatcher::default(),
            PathMatcher::default(),
            false,
            None,
        )
    };
    query
        .map(Arc::new)
        .map_err(|error| InvalidPattern(error.to_string()))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FindOutcome {
    Found(Range<MultiBufferOffset>),
    NotFound,
    Canceled,
}

impl FindOutcome {
    pub fn found(self) -> Option<Range<MultiBufferOffset>> {
        match self {
            FindOutcome::Found(range) => Some(range),
            FindOutcome::NotFound | FindOutcome::Canceled => None,
        }
    }
}

/// The match nearest to `from`: the first one starting at or after it going forward, or the last
/// one ending at or before it going backward. `from` past the end means the end. With `wrap`, a
/// search that reaches an end of the multibuffer goes on from the other end. Live text only;
/// deleted diff hunks are not searched.
pub fn find(
    snapshot: &MultiBufferSnapshot,
    query: &SearchQuery,
    from: MultiBufferOffset,
    direction: Direction,
    wrap: bool,
    cancel: &Cancel,
) -> FindOutcome {
    find_with_hook(snapshot, query, from, direction, wrap, cancel, |_| {})
}

/// [`find`] calling `after_window` with each window searched without a match, before the
/// cancel flag is checked for the next one.
#[doc(hidden)]
pub fn find_with_hook(
    snapshot: &MultiBufferSnapshot,
    query: &SearchQuery,
    from: MultiBufferOffset,
    direction: Direction,
    wrap: bool,
    cancel: &Cancel,
    mut after_window: impl FnMut(&Range<usize>),
) -> FindOutcome {
    let len = snapshot.len().0;
    let from = from.0.min(len);
    let line_start = |offset| line_start(snapshot, offset);
    let scan = Scan {
        snapshot,
        query,
        direction,
        multiline: is_multiline(query),
        cancel,
    };

    let windows = window::plan(from, len, direction, line_start);
    let bound = match direction {
        Direction::Forward => len,
        Direction::Backward => from,
    };
    let outcome = scan.run(&windows, bound, &mut after_window);
    if outcome != FindOutcome::NotFound || !wrap {
        return outcome;
    }

    // The wrapped part: from the other end up to the line of `from`.
    let windows = match direction {
        Direction::Forward => window::plan(0, len, direction, line_start)
            .into_iter()
            .take_while(|window| window.start < from)
            .collect::<Vec<_>>(),
        Direction::Backward => window::plan(len, len, direction, line_start)
            .into_iter()
            .take_while(|window| window.end > from)
            .collect(),
    };
    scan.run(&windows, len, &mut after_window)
}

struct Scan<'a> {
    snapshot: &'a MultiBufferSnapshot,
    query: &'a SearchQuery,
    direction: Direction,
    multiline: bool,
    cancel: &'a Cancel,
}

impl Scan<'_> {
    /// Searches the windows in order. Matches must start at or after the window start and end at
    /// or before `bound`. A window that starts or ends inside a line (the first one, at `from`) is
    /// searched over its whole lines, so whole-word checks and `^`/`$` see the real neighbors.
    /// A multiline pattern searches each window extended by the overlap and keeps only the
    /// matches starting inside the window, so a match across a boundary is found once.
    fn run(
        &self,
        windows: &[Range<usize>],
        bound: usize,
        after_window: &mut impl FnMut(&Range<usize>),
    ) -> FindOutcome {
        for window in windows {
            if self.cancel.is_canceled() {
                return FindOutcome::Canceled;
            }
            let matches = self.candidates(window, bound).into_iter();
            let chosen = match self.direction {
                Direction::Forward => matches.min_by_key(|found| found.start),
                Direction::Backward => matches.max_by_key(|found| found.start),
            };
            if let Some(found) = chosen {
                return FindOutcome::Found(
                    MultiBufferOffset(found.start)..MultiBufferOffset(found.end),
                );
            }
            after_window(window);
        }
        FindOutcome::NotFound
    }

    /// The matches of one window that [`Self::run`] chooses from, in the order found.
    fn candidates(&self, window: &Range<usize>, bound: usize) -> Vec<Range<usize>> {
        let truncated = window.start..if self.multiline {
            clip_right(self.snapshot, window::overlapped(window, bound).end)
        } else {
            window.end
        };
        let mut searched = line_start(self.snapshot, window.start)..truncated.end;
        if line_start(self.snapshot, window.end) != window.end {
            searched.end = searched.end.max(line_end(self.snapshot, window.end));
        }
        let keep = |found: &Range<usize>| {
            found.start >= window.start
                && found.end <= bound
                && (!self.multiline || found.start < window.end)
        };
        let mut found = search_range(self.snapshot, self.query, searched.clone());
        // The query returns non-overlapping matches, so a dropped match straddling `from`
        // can hide one that starts (forward) or ends (backward) at a valid place, as "aa"
        // from 1 in "aaa". Then the window is also searched without the line context, as
        // before it was added: such a match may miss a whole-word or `^`/`$` check, but the
        // result is never worse than searching from `from` alone.
        if searched != truncated {
            let pivot = match self.direction {
                Direction::Forward => window.start,
                Direction::Backward => window.end,
            };
            let straddles = found
                .iter()
                .any(|found| found.start < pivot && pivot < found.end && !keep(found));
            if straddles {
                found.extend(search_range(self.snapshot, self.query, truncated));
            }
        }
        found.retain(|found| keep(found));
        found
    }
}

/// Every match a forward [`find`] from `window.start` chooses from when its first window is
/// `window`, sorted by start, the first one found kept for each start. For a pattern without a
/// newline, matches are found line by line over whole lines, so a [`find`] from a later offset in
/// the window returns the first of them starting at or after it, unless one of them straddles that
/// offset (then [`find`] also searches from the offset alone). A caller walking many matches takes
/// its windows from [`bongos_isearch_model::window::plan`], as [`find`] does.
pub fn forward_candidates(
    snapshot: &MultiBufferSnapshot,
    query: &SearchQuery,
    window: Range<MultiBufferOffset>,
) -> Vec<Range<MultiBufferOffset>> {
    let len = snapshot.len().0;
    let window = window.start.0.min(len)..window.end.0.min(len);
    let scan = Scan {
        snapshot,
        query,
        direction: Direction::Forward,
        multiline: is_multiline(query),
        cancel: &Cancel::new(),
    };
    let mut found = scan.candidates(&window, len);
    found.sort_by_key(|found| found.start);
    found.dedup_by_key(|found| found.start);
    found
        .into_iter()
        .map(|found| MultiBufferOffset(found.start)..MultiBufferOffset(found.end))
        .collect()
}

/// The matches of a scan, in order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Matches {
    pub ranges: Vec<Range<MultiBufferOffset>>,
    /// The scan stopped at the cap; there may be more matches.
    pub capped: bool,
}

impl Matches {
    /// The zero-based index of the match starting at `start`.
    pub fn index_of(&self, start: MultiBufferOffset) -> Option<usize> {
        self.ranges
            .binary_search_by_key(&start, |range| range.start)
            .ok()
    }
}

/// Lists the matches lying wholly inside `range` of the live text, in order and not overlapping,
/// stopping at `cap` (`capped` is set when more existed). Walks 1 MB windows, each split into
/// pieces searched in parallel over the available cpus. `None` when canceled. The text is searched
/// from `range.start` as it stands, without the rest of its line before it.
///
/// The parallel part runs on `std::thread::scope` workers, one 64 KB piece at a time, not on the
/// gpui executor: the engine's functions are plain sync functions, callable both from tests and
/// from inside a `cx.background_spawn` task, and scoped threads let the workers borrow the
/// snapshot and query without spawning tasks or cloning them per piece.
pub fn scan(
    snapshot: &MultiBufferSnapshot,
    query: &SearchQuery,
    range: Range<MultiBufferOffset>,
    cap: Option<usize>,
    cancel: &Cancel,
) -> Option<Matches> {
    scan_with_threads(snapshot, query, range, cap, cancel, available_threads())
}

#[doc(hidden)]
pub fn scan_with_threads(
    snapshot: &MultiBufferSnapshot,
    query: &SearchQuery,
    range: Range<MultiBufferOffset>,
    cap: Option<usize>,
    cancel: &Cancel,
    threads: usize,
) -> Option<Matches> {
    let cap = cap.unwrap_or(usize::MAX);
    let len = snapshot.len().0;
    let range = range.start.0.min(len)..range.end.0.min(len);
    let multiline = is_multiline(query);
    let line_start = |offset| line_start(snapshot, offset);
    let mut ranges = Vec::new();
    for window in split(range.clone(), COUNT_WINDOW, line_start) {
        if cancel.is_canceled() {
            return None;
        }
        // A multiline pattern searches the window as one string, with the overlap.
        let pieces = if multiline {
            vec![window]
        } else {
            split(window, COUNT_PIECE, line_start)
        };
        let piece_ranges = scan_pieces(
            snapshot, query, &pieces, range.end, multiline, cancel, threads,
        )?;
        for piece_ranges in piece_ranges {
            for found in piece_ranges {
                if ranges.len() >= cap {
                    return Some(Matches {
                        ranges,
                        capped: true,
                    });
                }
                ranges.push(found);
            }
        }
    }
    Some(Matches {
        ranges,
        capped: false,
    })
}

/// The matches of each piece, in piece order. A multiline match may run past its piece up
/// to `bound`. Pieces are dealt round-robin to `threads` workers; every worker checks the cancel
/// flag before each of its pieces.
fn scan_pieces(
    snapshot: &MultiBufferSnapshot,
    query: &SearchQuery,
    pieces: &[Range<usize>],
    bound: usize,
    multiline: bool,
    cancel: &Cancel,
    threads: usize,
) -> Option<Vec<Vec<Range<MultiBufferOffset>>>> {
    let threads = threads.clamp(1, pieces.len().max(1));
    let work = |worker: usize| -> Option<Vec<(usize, Vec<Range<MultiBufferOffset>>)>> {
        let mut done = Vec::new();
        for index in (worker..pieces.len()).step_by(threads) {
            if cancel.is_canceled() {
                return None;
            }
            let piece = &pieces[index];
            let searched = if multiline {
                piece.start..clip_right(snapshot, window::overlapped(piece, bound).end)
            } else {
                piece.clone()
            };
            let found = search_range(snapshot, query, searched)
                .into_iter()
                .filter(|found| !multiline || piece.contains(&found.start))
                .map(|found| MultiBufferOffset(found.start)..MultiBufferOffset(found.end))
                .collect();
            done.push((index, found));
        }
        Some(done)
    };
    let per_worker = if threads == 1 {
        vec![work(0)]
    } else {
        let work = &work;
        thread::scope(|scope| {
            let handles = (1..threads)
                .map(|worker| scope.spawn(move || work(worker)))
                .collect::<Vec<_>>();
            let mut per_worker = vec![work(0)];
            for handle in handles {
                per_worker.push(
                    handle
                        .join()
                        .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
                );
            }
            per_worker
        })
    };
    let mut slots = vec![Vec::new(); pieces.len()];
    for done in per_worker {
        for (index, found) in done? {
            slots[index] = found;
        }
    }
    Some(slots)
}

/// Every match of `query` in the deleted diff hunks inside `range`, as anchors. Live text is not
/// searched; [`scan`] covers it. The cancel flag is checked before each buffer range.
pub fn scan_deleted_hunks(
    snapshot: &MultiBufferSnapshot,
    query: &SearchQuery,
    range: Range<Anchor>,
    cancel: &Cancel,
) -> Vec<Range<Anchor>> {
    let mut found = Vec::new();
    for (buffer, buffer_range, deleted_hunk_anchor) in
        snapshot.range_to_buffer_ranges_with_deleted_hunks(range)
    {
        if cancel.is_canceled() {
            break;
        }
        let Some(deleted_hunk_anchor) = deleted_hunk_anchor else {
            continue;
        };
        let buffer_range = buffer_range.start.0..buffer_range.end.0;
        found.extend(
            block_on(query.search(buffer, Some(buffer_range.clone())))
                .into_iter()
                .map(|found| {
                    let start = buffer.anchor_after(buffer_range.start + found.start);
                    let end = buffer.anchor_before(buffer_range.start + found.end);
                    deleted_hunk_anchor.with_diff_base_anchor(start)
                        ..deleted_hunk_anchor.with_diff_base_anchor(end)
                }),
        );
    }
    found
}

/// Every match inside `range`, as anchors, for highlighting the visible matches.
pub fn in_range(
    snapshot: &MultiBufferSnapshot,
    query: &SearchQuery,
    range: Range<MultiBufferOffset>,
) -> Vec<Range<Anchor>> {
    let len = snapshot.len().0;
    let range = range.start.0.min(len)..range.end.0.min(len);
    search_range(snapshot, query, range)
        .into_iter()
        .map(|found| {
            snapshot.anchor_after(MultiBufferOffset(found.start))
                ..snapshot.anchor_before(MultiBufferOffset(found.end))
        })
        .collect()
}

/// A pattern with a newline can match across lines, so its windows are searched as one string
/// with an overlap.
pub fn is_multiline(query: &SearchQuery) -> bool {
    let pattern = query.as_str();
    pattern.contains('\n') || (query.is_regex() && pattern.contains("\\n"))
}

fn available_threads() -> usize {
    thread::available_parallelism().map_or(1, NonZeroUsize::get)
}

/// The start of the line containing `offset`.
fn line_start(snapshot: &MultiBufferSnapshot, offset: usize) -> usize {
    let offset = snapshot.clip_offset(MultiBufferOffset(offset), Bias::Left);
    let row = snapshot.offset_to_point(offset).row;
    snapshot.point_to_offset(Point::new(row, 0)).0
}

/// The end of the line containing `offset`, before its newline.
fn line_end(snapshot: &MultiBufferSnapshot, offset: usize) -> usize {
    let offset = snapshot.clip_offset(MultiBufferOffset(offset), Bias::Left);
    let row = snapshot.offset_to_point(offset).row;
    let column = snapshot.line_len(MultiBufferRow(row));
    snapshot.point_to_offset(Point::new(row, column)).0
}

/// `offset` moved forward to a char boundary, so an overlap end never splits a char.
fn clip_right(snapshot: &MultiBufferSnapshot, offset: usize) -> usize {
    snapshot
        .clip_offset(MultiBufferOffset(offset), Bias::Right)
        .0
}

/// `range` cut into pieces of about `size` bytes, each inner boundary on a line start. A line
/// longer than `size` stays in one piece.
#[doc(hidden)]
pub fn split(
    range: Range<usize>,
    size: usize,
    line_start: impl Fn(usize) -> usize,
) -> Vec<Range<usize>> {
    let mut pieces = Vec::new();
    let mut start = range.start;
    while start < range.end {
        let mut end = start.saturating_add(size);
        while end < range.end && line_start(end) <= start {
            end = end.saturating_add(size);
        }
        let end = if end >= range.end {
            range.end
        } else {
            line_start(end)
        };
        pieces.push(start..end);
        start = end;
    }
    pieces
}

/// Every match in the main-buffer text of `range`, as multibuffer offsets, in order. Deleted
/// hunks are skipped. The search itself is async only to yield; it is driven to completion here.
fn search_range(
    snapshot: &MultiBufferSnapshot,
    query: &SearchQuery,
    range: Range<usize>,
) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    if range.is_empty() {
        return found;
    }
    for (buffer, buffer_range, _) in snapshot
        .range_to_buffer_ranges(MultiBufferOffset(range.start)..MultiBufferOffset(range.end))
    {
        let buffer_range = buffer_range.start.0..buffer_range.end.0;
        if buffer_range.is_empty() {
            continue;
        }
        let matches = block_on(query.search(buffer, Some(buffer_range.clone())));
        if matches.is_empty() {
            continue;
        }
        let map = OffsetMap::new(snapshot, buffer, &buffer_range);
        found.extend(matches.into_iter().filter_map(|found| {
            map.range(buffer_range.start + found.start..buffer_range.start + found.end)
        }));
    }
    found
}

/// Maps buffer offsets of one buffer range to multibuffer offsets. A range with no deleted hunk
/// inside maps by one shift; otherwise every offset goes through an anchor.
enum OffsetMap<'a> {
    Shift {
        buffer_start: usize,
        start: usize,
    },
    Anchored {
        snapshot: &'a MultiBufferSnapshot,
        buffer: &'a BufferSnapshot,
    },
}

impl<'a> OffsetMap<'a> {
    fn new(
        snapshot: &'a MultiBufferSnapshot,
        buffer: &'a BufferSnapshot,
        buffer_range: &Range<usize>,
    ) -> Self {
        let anchored = Self::Anchored { snapshot, buffer };
        let start = anchored.offset(buffer_range.start, Bias::Right);
        let end = anchored.offset(buffer_range.end, Bias::Left);
        match (start, end) {
            (Some(start), Some(end)) if end.checked_sub(start) == Some(buffer_range.len()) => {
                Self::Shift {
                    buffer_start: buffer_range.start,
                    start,
                }
            }
            _ => anchored,
        }
    }

    fn offset(&self, offset: usize, bias: Bias) -> Option<usize> {
        match self {
            Self::Shift {
                buffer_start,
                start,
            } => Some(start + (offset - buffer_start)),
            Self::Anchored { snapshot, buffer } => {
                let anchor = match bias {
                    Bias::Left => buffer.anchor_before(offset),
                    Bias::Right => buffer.anchor_after(offset),
                };
                let anchor = snapshot.anchor_in_buffer(anchor)?;
                Some(anchor.to_offset(snapshot).0)
            }
        }
    }

    fn range(&self, range: Range<usize>) -> Option<Range<usize>> {
        let start = self.offset(range.start, Bias::Right)?;
        let end = self.offset(range.end, Bias::Left)?;
        Some(start..end.max(start))
    }
}
