//! Aligns the blocks of a markdown file with the blocks of the snapshot it was pulled as.
//!
//! [`match_blocks`] (also reachable as `align::r#match`) takes one sibling list from each side and
//! says, for every block, whether it is the same, edited, moved, removed or added:
//!
//! 1. A local placeholder link is `Same` as the base block it names, wherever it sits and however
//!    its label was edited. A base placeholder with no local link is `Kept`, never `Removed`.
//! 2. The longest common subsequence of blocks with the same kind and the same text (the local
//!    `text_key` against the base `markdown`) is `Same`. Equal duplicates pair in order.
//! 3. A base block left over whose kind and text equal a local block left over is `Moved`; it is
//!    reported at its local position only. Equal duplicates pair in order.
//! 4. Between two consecutive pairs of step 2, unpaired blocks of the same kind pair in order as
//!    `Edited` when their [`similarity`] is at least [`EDIT_THRESHOLD`], choosing the in-order
//!    pairs with the highest total similarity. A table never pairs with a table of another width,
//!    nor with one whose width is unknown.
//! 5. Everything else is `Removed` (base) or `Added` (local).
//!
//! Paired list items align their children the same way. Entries come in document order: local
//! blocks in file order, each base-only block just before the first block that follows it in both
//! files. Everything here is pure.

use std::collections::{HashMap, HashSet};

use crate::id::BlockId;
use crate::parse::LocalBlock;
use crate::placeholder::parse_placeholder;
use crate::render::RenderedBlock;
use crate::snapshot::Snapshot;
use crate::types::BlockKind;

pub use self::match_blocks as r#match;

/// The lowest [`similarity`] at which two blocks of the same kind count as one block edited.
pub const EDIT_THRESHOLD: f64 = 0.5;

/// One block as it was at the last pull.
#[derive(Clone, Debug, PartialEq)]
pub struct BaseBlock {
    pub id: BlockId,
    pub kind: BlockKind,
    /// The block's own markdown, without its list children; compared with `LocalBlock::text_key`.
    pub markdown: String,
    /// Whether the block rendered as a placeholder link, which keeps it as it is.
    pub placeholder: bool,
    /// A table's column count.
    pub table_width: Option<usize>,
    /// List children, in order.
    pub children: Vec<BaseBlock>,
}

impl BaseBlock {
    /// The base view of a rendered block and its list children.
    pub fn from_rendered(block: &RenderedBlock) -> BaseBlock {
        BaseBlock {
            id: block.id.clone(),
            kind: block.kind.clone(),
            table_width: table_width(&block.kind, &block.markdown),
            markdown: block.markdown.clone(),
            placeholder: block.placeholder,
            children: block
                .children
                .iter()
                .map(BaseBlock::from_rendered)
                .collect(),
        }
    }

    /// The snapshot's top-level blocks in order, each with its children attached by parent id.
    /// A block whose id or parent id does not parse is left out, with its children.
    pub fn tree(snapshot: &Snapshot) -> Vec<BaseBlock> {
        let mut by_parent: HashMap<String, Vec<usize>> = HashMap::new();
        for (index, block) in snapshot.blocks.iter().enumerate() {
            let parent = match block.parent.parse::<BlockId>() {
                Ok(id) => id.to_string(),
                Err(_) if block.parent.is_empty() => String::new(),
                Err(_) => continue,
            };
            by_parent.entry(parent).or_default().push(index);
        }
        let mut visited = HashSet::new();
        build_children(snapshot, &by_parent, "", &mut visited)
    }
}

fn build_children(
    snapshot: &Snapshot,
    by_parent: &HashMap<String, Vec<usize>>,
    parent: &str,
    visited: &mut HashSet<usize>,
) -> Vec<BaseBlock> {
    let mut out = Vec::new();
    for &index in by_parent.get(parent).map(Vec::as_slice).unwrap_or_default() {
        if !visited.insert(index) {
            continue;
        }
        let block = &snapshot.blocks[index];
        let Ok(id) = block.id.parse::<BlockId>() else {
            continue;
        };
        let kind = BlockKind::from_type_str(&block.kind);
        let children = build_children(snapshot, by_parent, id.as_str(), visited);
        out.push(BaseBlock {
            id,
            table_width: table_width(&kind, &block.markdown),
            placeholder: block.opaque || parse_placeholder(&block.markdown).is_some(),
            kind,
            markdown: block.markdown.clone(),
            children,
        });
    }
    out
}

/// A rendered table's width: the cells of its delimiter row, with or without outer pipes. `None`
/// when the second line is not a delimiter row.
fn table_width(kind: &BlockKind, markdown: &str) -> Option<usize> {
    if *kind != BlockKind::Table {
        return None;
    }
    let delimiter = markdown.lines().nth(1)?.trim();
    let inner = delimiter.strip_prefix('|').unwrap_or(delimiter);
    let inner = inner.strip_suffix('|').unwrap_or(inner);
    let cells: Vec<&str> = inner.split('|').map(str::trim).collect();
    let is_delimiter_cell = |cell: &&str| {
        let dashes = cell.strip_prefix(':').unwrap_or(cell);
        let dashes = dashes.strip_suffix(':').unwrap_or(dashes);
        !dashes.is_empty() && dashes.chars().all(|c| c == '-')
    };
    cells.iter().all(is_delimiter_cell).then_some(cells.len())
}

/// What became of one block.
#[derive(Clone, Debug, PartialEq)]
pub enum Entry {
    /// Unchanged: same text, or a placeholder link naming the block.
    Same {
        id: BlockId,
        base: usize,
        local: usize,
        children: Alignment,
    },
    /// The same block with its text changed.
    Edited {
        id: BlockId,
        base: usize,
        local: usize,
        children: Alignment,
    },
    /// Unchanged text at a new position.
    Moved {
        id: BlockId,
        base: usize,
        local: usize,
        children: Alignment,
    },
    /// Deleted locally.
    Removed { id: BlockId, base: usize },
    /// A placeholder whose link is gone locally; the block stays as it is.
    Kept { id: BlockId, base: usize },
    /// New locally.
    Added { local: usize },
}

impl Entry {
    /// The base block's id; `None` for `Added`.
    pub fn id(&self) -> Option<&BlockId> {
        match self {
            Entry::Same { id, .. }
            | Entry::Edited { id, .. }
            | Entry::Moved { id, .. }
            | Entry::Removed { id, .. }
            | Entry::Kept { id, .. } => Some(id),
            Entry::Added { .. } => None,
        }
    }

    /// The index in the base sibling list; `None` for `Added`.
    pub fn base(&self) -> Option<usize> {
        match self {
            Entry::Same { base, .. }
            | Entry::Edited { base, .. }
            | Entry::Moved { base, .. }
            | Entry::Removed { base, .. }
            | Entry::Kept { base, .. } => Some(*base),
            Entry::Added { .. } => None,
        }
    }

    /// The index in the local sibling list; `None` for `Removed` and `Kept`.
    pub fn local(&self) -> Option<usize> {
        match self {
            Entry::Same { local, .. }
            | Entry::Edited { local, .. }
            | Entry::Moved { local, .. }
            | Entry::Added { local } => Some(*local),
            Entry::Removed { .. } | Entry::Kept { .. } => None,
        }
    }

    /// The alignment of a paired list item's children; empty otherwise.
    pub fn children(&self) -> &[Entry] {
        match self {
            Entry::Same { children, .. }
            | Entry::Edited { children, .. }
            | Entry::Moved { children, .. } => children,
            _ => &[],
        }
    }
}

/// The entries of one sibling list, in document order.
pub type Alignment = Vec<Entry>;

#[derive(Clone, Copy, PartialEq)]
enum Pairing {
    Same,
    Edited,
    Moved,
}

/// Aligns one base sibling list with one local sibling list; see the module docs.
pub fn match_blocks(base: &[BaseBlock], local: &[LocalBlock]) -> Alignment {
    let mut local_pair: Vec<Option<(usize, Pairing)>> = vec![None; local.len()];
    let mut base_used = vec![false; base.len()];

    let anchors = lcs(base, local);
    for &(b, l) in &anchors {
        local_pair[l] = Some((b, Pairing::Same));
        base_used[b] = true;
    }

    let base_by_id: HashMap<&BlockId, usize> = base
        .iter()
        .enumerate()
        .map(|(index, block)| (&block.id, index))
        .collect();
    for (l, block) in local.iter().enumerate() {
        let Some(id) = &block.placeholder else {
            continue;
        };
        if local_pair[l].is_some() {
            continue;
        }
        if let Some(&b) = base_by_id.get(id)
            && !base_used[b]
        {
            local_pair[l] = Some((b, Pairing::Same));
            base_used[b] = true;
        }
    }

    // Moves: equal text anywhere else. They go before the edits, so a block whose text still
    // exists elsewhere is never taken as the partner of a similar block.
    for l in 0..local.len() {
        if local_pair[l].is_some() || local[l].placeholder.is_some() {
            continue;
        }
        let found = (0..base.len())
            .find(|&b| !base_used[b] && !base[b].placeholder && same_text(&base[b], &local[l]));
        if let Some(b) = found {
            local_pair[l] = Some((b, Pairing::Moved));
            base_used[b] = true;
        }
    }

    // Edited pairs: in order, inside each gap between consecutive anchors.
    let mut in_order: Vec<(usize, usize)> = anchors.clone();
    let mut bounds = vec![(0, 0)];
    bounds.extend(anchors.iter().map(|&(b, l)| (b + 1, l + 1)));
    let ends: Vec<(usize, usize)> = anchors
        .iter()
        .copied()
        .chain(std::iter::once((base.len(), local.len())))
        .collect();
    for (&(base_start, local_start), &(base_end, local_end)) in bounds.iter().zip(&ends) {
        let gap_base: Vec<usize> = (base_start..base_end)
            .filter(|&b| !base_used[b] && !base[b].placeholder)
            .collect();
        let gap_local: Vec<usize> = (local_start..local_end)
            .filter(|&l| local_pair[l].is_none() && local[l].placeholder.is_none())
            .collect();
        for (b, l) in best_edits(base, local, &gap_base, &gap_local) {
            local_pair[l] = Some((b, Pairing::Edited));
            base_used[b] = true;
            in_order.push((b, l));
        }
    }
    in_order.sort_by_key(|&(_, l)| l);

    // Base-only blocks, emitted before the first local entry whose in-order partner follows them.
    let mut leftover = (0..base.len()).filter(|&b| !base_used[b]).peekable();
    let mut out = Vec::new();
    let mut next_in_order = 0;
    for (l, pair) in local_pair.iter().enumerate() {
        while in_order.get(next_in_order).is_some_and(|&(_, il)| il < l) {
            next_in_order += 1;
        }
        let bound = in_order.get(next_in_order).map_or(usize::MAX, |&(b, _)| b);
        while let Some(b) = leftover.next_if(|&b| b < bound) {
            out.push(base_only(base, b));
        }
        out.push(match *pair {
            None => Entry::Added { local: l },
            Some((b, pairing)) => {
                let children = if is_list_item(&base[b].kind) && is_list_item(&local[l].kind) {
                    match_blocks(&base[b].children, &local[l].children)
                } else {
                    Vec::new()
                };
                let id = base[b].id.clone();
                match pairing {
                    Pairing::Same => Entry::Same {
                        id,
                        base: b,
                        local: l,
                        children,
                    },
                    Pairing::Edited => Entry::Edited {
                        id,
                        base: b,
                        local: l,
                        children,
                    },
                    Pairing::Moved => Entry::Moved {
                        id,
                        base: b,
                        local: l,
                        children,
                    },
                }
            }
        });
    }
    out.extend(leftover.map(|b| base_only(base, b)));
    out
}

fn base_only(base: &[BaseBlock], b: usize) -> Entry {
    let id = base[b].id.clone();
    if base[b].placeholder {
        Entry::Kept { id, base: b }
    } else {
        Entry::Removed { id, base: b }
    }
}

fn is_list_item(kind: &BlockKind) -> bool {
    matches!(
        kind,
        BlockKind::BulletedListItem | BlockKind::NumberedListItem | BlockKind::ToDo
    )
}

/// Whether the two blocks anchor each other in the common subsequence.
fn anchors(base: &BaseBlock, local: &LocalBlock) -> bool {
    match &local.placeholder {
        Some(id) => *id == base.id,
        None => !base.placeholder && same_text(base, local),
    }
}

fn same_text(base: &BaseBlock, local: &LocalBlock) -> bool {
    base.kind == local.kind && base.markdown == local.text_key
}

/// The similarity of a pair that may count as an edit; `None` when it may not.
fn edit_similarity(base: &BaseBlock, local: &LocalBlock) -> Option<f64> {
    if base.kind != local.kind {
        return None;
    }
    if base.kind == BlockKind::Table {
        match (base.table_width, local.table_width) {
            (Some(a), Some(b)) if a == b => {}
            _ => return None,
        }
    }
    let score = similarity(&base.markdown, &local.text_key);
    (score >= EDIT_THRESHOLD).then_some(score)
}

/// The in-order pairs of one gap's candidates with the highest total similarity, as
/// `(base, local)` indices. Ties go to the earliest pair.
fn best_edits(
    base: &[BaseBlock],
    local: &[LocalBlock],
    gap_base: &[usize],
    gap_local: &[usize],
) -> Vec<(usize, usize)> {
    let (n, m) = (gap_base.len(), gap_local.len());
    if n == 0 || m == 0 {
        return Vec::new();
    }
    let scores: Vec<Option<f64>> = gap_base
        .iter()
        .flat_map(|&b| {
            gap_local
                .iter()
                .map(move |&l| edit_similarity(&base[b], &local[l]))
        })
        .collect();
    // best[i][j]: the highest total of gap_base[i..] against gap_local[j..].
    let at = |i: usize, j: usize| i * (m + 1) + j;
    let mut best = vec![0.0f64; (n + 1) * (m + 1)];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            let mut value = best[at(i + 1, j)].max(best[at(i, j + 1)]);
            if let Some(score) = scores[i * m + j] {
                value = value.max(score + best[at(i + 1, j + 1)]);
            }
            best[at(i, j)] = value;
        }
    }
    let mut pairs = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if let Some(score) = scores[i * m + j]
            && score + best[at(i + 1, j + 1)] == best[at(i, j)]
        {
            pairs.push((gap_base[i], gap_local[j]));
            i += 1;
            j += 1;
        } else if best[at(i + 1, j)] >= best[at(i, j + 1)] {
            i += 1;
        } else {
            j += 1;
        }
    }
    pairs
}

/// The Dice coefficient of the two texts' lowercase whitespace-separated word multisets: twice the
/// shared words over the total words. Two empty texts are 1.
pub fn similarity(a: &str, b: &str) -> f64 {
    let words = |text: &str| -> HashMap<String, usize> {
        let mut counts = HashMap::new();
        for word in text.split_whitespace() {
            *counts.entry(word.to_lowercase()).or_insert(0) += 1;
        }
        counts
    };
    let (a, b) = (words(a), words(b));
    let total: usize = a.values().sum::<usize>() + b.values().sum::<usize>();
    if total == 0 {
        return 1.0;
    }
    let shared: usize = a
        .iter()
        .map(|(word, count)| (*count).min(b.get(word).copied().unwrap_or(0)))
        .sum();
    (2 * shared) as f64 / total as f64
}

/// The longest common subsequence of anchoring pairs, as `(base, local)` indices in order.
fn lcs(base: &[BaseBlock], local: &[LocalBlock]) -> Vec<(usize, usize)> {
    let mut prefix = 0;
    while prefix < base.len() && prefix < local.len() && anchors(&base[prefix], &local[prefix]) {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < base.len() - prefix
        && suffix < local.len() - prefix
        && anchors(
            &base[base.len() - 1 - suffix],
            &local[local.len() - 1 - suffix],
        )
    {
        suffix += 1;
    }
    let base_mid = &base[prefix..base.len() - suffix];
    let local_mid = &local[prefix..local.len() - suffix];
    let (n, m) = (base_mid.len(), local_mid.len());
    // table[i][j]: the LCS length of base_mid[i..] and local_mid[j..].
    let mut table = vec![0u32; (n + 1) * (m + 1)];
    let at = |i: usize, j: usize| i * (m + 1) + j;
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            table[at(i, j)] = if anchors(&base_mid[i], &local_mid[j]) {
                table[at(i + 1, j + 1)] + 1
            } else {
                table[at(i + 1, j)].max(table[at(i, j + 1)])
            };
        }
    }
    let mut pairs: Vec<(usize, usize)> = (0..prefix).map(|i| (i, i)).collect();
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if anchors(&base_mid[i], &local_mid[j]) {
            pairs.push((prefix + i, prefix + j));
            i += 1;
            j += 1;
        } else if table[at(i + 1, j)] >= table[at(i, j + 1)] {
            i += 1;
        } else {
            j += 1;
        }
    }
    for k in (0..suffix).rev() {
        pairs.push((base.len() - 1 - k, local.len() - 1 - k));
    }
    pairs
}
