//! The three-way merge a pull runs when the markdown file has edits of its own.
//!
//! [`three_way`] takes the snapshot the file was last pulled as (the base), the file's current
//! markdown (local) and the freshly rendered page (remote), and returns the markdown to write.
//! Local blocks pair with base blocks through [`align::match_blocks`]; remote blocks pair with base
//! blocks by block id. For each block:
//!
//! - Changed on one side only: that side's version.
//! - Changed the same way on both sides (an edit or an addition already pushed): one block.
//! - Changed differently on both sides: a conflict, both versions between marker lines:
//!   `<<<<<<< local`, the local text, `=======`, the Notion text, `>>>>>>> notion`.
//! - Deleted on one side and changed on the other: a conflict, the changed version between the
//!   markers and the deleted side empty. Deleted on both sides: gone, no conflict.
//! - A placeholder link (a block bongos cannot write) follows the remote page, whatever was done
//!   to the link locally.
//! - Local additions and remote additions are both kept. A local addition equal to a remote
//!   addition after the same block is one block.
//! - Paired list items merge their children the same way.
//!
//! The order is the remote order, with each local addition placed after the block that precedes
//! it locally. A block moved locally keeps its local position. The page title merges like a block.
//! A local edit is never dropped: it is in the result, or inside conflict markers.
//!
//! When the file is byte for byte the one the snapshot was taken against, the result is the remote
//! rendering exactly. Everything here is pure: no I/O, no clock.

use std::collections::HashMap;

use crate::align::{self, BaseBlock, Entry};
use crate::id::BlockId;
use crate::parse::{self, LocalBlock};
use crate::render::{Rendered, RenderedBlock};
use crate::snapshot::{Snapshot, has_local_edits};
use crate::types::BlockKind;

/// The line that opens a conflict; the local version follows it.
pub const LOCAL_MARKER: &str = "<<<<<<< local";
/// The line between the local and the Notion version of a conflict.
pub const SEPARATOR_MARKER: &str = "=======";
/// The line that closes a conflict, after the Notion version.
pub const REMOTE_MARKER: &str = ">>>>>>> notion";

/// What a merge produced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeOutcome {
    /// The merged file, in the layout `render::page` writes.
    pub markdown: String,
    /// Local changes carried into the result without a conflict, one per block: a block edited,
    /// moved, added or deleted locally (also when Notion already has the same change), and the
    /// title when it was changed locally. Changes inside a list item's children count per child.
    pub merged: usize,
    /// Conflicts written between markers, the title included.
    pub conflicts: usize,
}

/// Merges `local` (the file's markdown) and `remote` (the page as just rendered) against `base`
/// (the snapshot the file was last pulled as); see the module docs.
pub fn three_way(base: &Snapshot, local: &str, remote: &Rendered) -> MergeOutcome {
    if !has_local_edits(local, base) {
        return MergeOutcome {
            markdown: remote.markdown.clone(),
            merged: 0,
            conflicts: 0,
        };
    }
    let doc = parse::document(local);
    let base_blocks = BaseBlock::tree(base);
    let mut counts = Counts::default();
    let title = merge_title(
        &base.title,
        &doc,
        remote_title(&remote.markdown),
        &mut counts,
    );
    let blocks = merge_list(&base_blocks, &doc.blocks, &remote.blocks, &mut counts);

    let mut markdown = title;
    markdown.push('\n');
    let mut parts: Vec<String> = blocks.iter().map(Out::to_markdown).collect();
    // Text outside every block (link reference definitions) has no place on the page; it goes
    // last, where its definitions still apply to the whole file.
    parts.extend(doc.loose_source);
    if !parts.is_empty() {
        markdown.push('\n');
        markdown.push_str(&parts.join("\n\n"));
        markdown.push('\n');
    }
    MergeOutcome {
        markdown,
        merged: counts.merged,
        conflicts: counts.conflicts,
    }
}

/// Whether `markdown` still holds a conflict: a line that, without its surrounding whitespace, is
/// exactly [`LOCAL_MARKER`], [`SEPARATOR_MARKER`] or [`REMOTE_MARKER`], outside a fenced code
/// block (a fence opens with three or more backticks or tildes, not followed by a backtick in a
/// backtick fence's info string, and closes with at least as many of the same). Surrounding whitespace is ignored because a conflict inside a list item is
/// indented. A setext heading underlined with exactly seven `=` also counts.
pub fn has_conflict_markers(markdown: &str) -> bool {
    let mut fence: Option<(char, usize)> = None;
    for line in markdown.lines() {
        let line = line.trim();
        if let Some((fence_char, fence_len)) = fence {
            let run = line.chars().take_while(|&c| c == fence_char).count();
            if run >= fence_len && line[run * fence_char.len_utf8()..].trim().is_empty() {
                fence = None;
            }
            continue;
        }
        if let Some(first) = line.chars().next().filter(|&c| c == '`' || c == '~') {
            let run = line.chars().take_while(|&c| c == first).count();
            // A backtick fence's info string cannot hold a backtick.
            let info = &line[run * first.len_utf8()..];
            if run >= 3 && !(first == '`' && info.contains('`')) {
                fence = Some((first, run));
                continue;
            }
        }
        if line == LOCAL_MARKER || line == SEPARATOR_MARKER || line == REMOTE_MARKER {
            return true;
        }
    }
    false
}

#[derive(Default)]
struct Counts {
    merged: usize,
    conflicts: usize,
}

/// One block of the result.
enum Out {
    Block {
        markdown: String,
        /// The columns `children` are indented by: two under remote markdown, as
        /// `RenderedBlock::full_markdown` writes, and the item's content column under local source.
        indent: usize,
        children: Vec<Out>,
    },
    Conflict {
        local: String,
        remote: String,
    },
}

impl Out {
    /// The block with its children indented by `indent` spaces.
    fn to_markdown(&self) -> String {
        match self {
            Out::Block {
                markdown,
                indent,
                children,
            } => {
                let mut out = markdown.clone();
                indent_children(&mut out, *indent, children.iter().map(Out::to_markdown));
                out
            }
            Out::Conflict { local, remote } => conflict_text(local, remote),
        }
    }
}

fn conflict_text(local: &str, remote: &str) -> String {
    let mut lines = vec![LOCAL_MARKER];
    if !local.is_empty() {
        lines.push(local);
    }
    lines.push(SEPARATOR_MARKER);
    if !remote.is_empty() {
        lines.push(remote);
    }
    lines.push(REMOTE_MARKER);
    lines.join("\n")
}

fn conflict(local: String, remote: String, counts: &mut Counts) -> Out {
    counts.conflicts += 1;
    Out::Conflict { local, remote }
}

/// The title `render::page` wrote on the first line.
fn remote_title(markdown: &str) -> &str {
    let first = markdown.split('\n').next().unwrap_or_default();
    first.strip_prefix("# ").unwrap_or_default()
}

/// The title line of the result. A file without a title line leaves the title unchanged.
/// The local title (`doc.title`) is parsed text, so it is compared with the parsed `# {title}`
/// line of the base and remote titles (whitespace collapsed, markdown read), not with their raw
/// text. A local title that is kept is written as the file spells its line.
fn merge_title(base: &str, doc: &parse::ParsedDoc, remote: &str, counts: &mut Counts) -> String {
    let heading = |title: &str| format!("# {title}");
    let parsed = |title: &str| parse::document(&heading(title)).title.unwrap_or_default();
    let (parsed_base, parsed_remote) = (parsed(base), parsed(remote));
    let Some(local) = doc.title.as_deref() else {
        return heading(remote);
    };
    let local_line = doc.title_source.clone().unwrap_or_else(|| heading(local));
    if local == parsed_base || local == parsed_remote {
        heading(remote)
    } else if parsed_remote == parsed_base {
        counts.merged += 1;
        local_line
    } else {
        counts.conflicts += 1;
        conflict_text(&local_line, &heading(remote))
    }
}

fn is_list_item(kind: &BlockKind) -> bool {
    matches!(
        kind,
        BlockKind::BulletedListItem | BlockKind::NumberedListItem | BlockKind::ToDo
    )
}

/// The indent of remote markdown's children, as `RenderedBlock::full_markdown` writes them.
const REMOTE_INDENT: usize = 2;

/// Appends each child's lines to `out`, indented `indent` spaces.
fn indent_children(out: &mut String, indent: usize, children: impl Iterator<Item = String>) {
    let pad = " ".repeat(indent);
    for child in children {
        for line in child.split('\n') {
            out.push('\n');
            out.push_str(&pad);
            out.push_str(line);
        }
    }
}

/// A base block with its list children, as the file had it at the pull.
fn base_full(block: &BaseBlock) -> String {
    let mut out = block.markdown.clone();
    if is_list_item(&block.kind) {
        indent_children(
            &mut out,
            REMOTE_INDENT,
            block.children.iter().map(base_full),
        );
    }
    out
}

/// A local block with its list children, in rendered spelling, for comparing with the base.
fn local_full_key(block: &LocalBlock) -> String {
    let mut out = block.text_key.clone();
    if is_list_item(&block.kind) {
        indent_children(
            &mut out,
            REMOTE_INDENT,
            block.children.iter().map(local_full_key),
        );
    }
    out
}

/// A local block with its list children, as the file spells it, for writing. The children are
/// indented to the item's content column so they stay inside it (`-   x` or `10. x` puts its
/// content past the second column).
fn local_full(block: &LocalBlock) -> String {
    let mut out = block.source.clone();
    if is_list_item(&block.kind) {
        indent_children(
            &mut out,
            parse::list_content_column(&block.source),
            block.children.iter().map(local_full),
        );
    }
    out
}

fn base_children(block: &BaseBlock) -> Vec<String> {
    if is_list_item(&block.kind) {
        block.children.iter().map(base_full).collect()
    } else {
        Vec::new()
    }
}

fn local_children(block: &LocalBlock) -> Vec<String> {
    if is_list_item(&block.kind) {
        block.children.iter().map(local_full_key).collect()
    } else {
        Vec::new()
    }
}

fn remote_out(block: &RenderedBlock) -> Out {
    Out::Block {
        markdown: block.markdown.clone(),
        indent: REMOTE_INDENT,
        children: block.children.iter().map(remote_out).collect(),
    }
}

fn local_out(block: &LocalBlock) -> Out {
    let children = if is_list_item(&block.kind) {
        block.children.iter().map(local_out).collect()
    } else {
        Vec::new()
    };
    Out::Block {
        markdown: block.source.clone(),
        indent: parse::list_content_column(&block.source),
        children,
    }
}

/// What the local file did with one base block.
#[derive(Clone, Copy)]
enum Side {
    Same(usize),
    Edited(usize),
    Moved(usize),
    Removed,
    Kept,
}

/// A local entry placed by its local position: after the last anchor before it.
#[derive(Clone, Copy)]
enum Float {
    /// A local addition.
    Added(usize),
    /// A base block moved locally, still on the remote page at `remote`.
    Moved {
        base: usize,
        local: usize,
        remote: usize,
    },
    /// A base block still in the file but gone from the remote page.
    Gone { base: usize, local: usize },
}

struct Lists<'a> {
    base: &'a [BaseBlock],
    local: &'a [LocalBlock],
    remote: &'a [RenderedBlock],
}

/// Merges one sibling list.
fn merge_list(
    base: &[BaseBlock],
    local: &[LocalBlock],
    remote: &[RenderedBlock],
    counts: &mut Counts,
) -> Vec<Out> {
    let lists = Lists {
        base,
        local,
        remote,
    };
    let base_by_id: HashMap<&BlockId, usize> = base
        .iter()
        .enumerate()
        .map(|(index, block)| (&block.id, index))
        .collect();
    let remote_by_id: HashMap<&BlockId, usize> = remote
        .iter()
        .enumerate()
        .map(|(index, block)| (&block.id, index))
        .collect();

    // Local entries placed by local position, grouped by the anchor before them: a base block in
    // its place both in the file and on the remote page (`None` for the start of the list).
    let mut status: Vec<Option<Side>> = vec![None; base.len()];
    let mut floating: Vec<(Option<BlockId>, Vec<Float>)> = Vec::new();
    let mut key: Option<BlockId> = None;
    for entry in align::match_blocks(base, local) {
        let (b, side) = match entry {
            Entry::Added { local } => {
                push_float(&mut floating, &key, Float::Added(local));
                continue;
            }
            Entry::Same { base, local, .. } => (base, Side::Same(local)),
            Entry::Edited { base, local, .. } => (base, Side::Edited(local)),
            Entry::Moved { base, local, .. } => (base, Side::Moved(local)),
            Entry::Removed { base, .. } => (base, Side::Removed),
            Entry::Kept { base, .. } => (base, Side::Kept),
        };
        status[b] = Some(side);
        let l = match side {
            Side::Same(l) | Side::Edited(l) | Side::Moved(l) => l,
            Side::Removed | Side::Kept => continue,
        };
        let id = &base[b].id;
        match remote_by_id.get(id) {
            None => push_float(&mut floating, &key, Float::Gone { base: b, local: l }),
            Some(&r) if matches!(side, Side::Moved(_)) => push_float(
                &mut floating,
                &key,
                Float::Moved {
                    base: b,
                    local: l,
                    remote: r,
                },
            ),
            Some(_) if !base[b].placeholder => key = Some(id.clone()),
            Some(_) => {}
        }
    }

    // The remote list in order, each gap of remote additions merged with the local entries
    // anchored to the block before it.
    let mut out = Vec::new();
    let mut gap: Vec<usize> = Vec::new();
    let mut gap_key: Option<BlockId> = None;
    for (r, block) in remote.iter().enumerate() {
        let Some(&b) = base_by_id.get(&block.id) else {
            gap.push(r);
            continue;
        };
        let floats = take_floats(&mut floating, &gap_key);
        lists.gap(&floats, &gap, counts, &mut out);
        gap.clear();
        lists.known(b, status[b], r, counts, &mut out);
        gap_key = Some(block.id.clone());
    }
    let floats = take_floats(&mut floating, &gap_key);
    lists.gap(&floats, &gap, counts, &mut out);
    // Every anchor is on the remote page, so nothing is left; kept anyway rather than dropped.
    for (_, floats) in floating {
        lists.gap(&floats, &[], counts, &mut out);
    }
    out
}

fn push_float(
    floating: &mut Vec<(Option<BlockId>, Vec<Float>)>,
    key: &Option<BlockId>,
    float: Float,
) {
    match floating.iter_mut().find(|(k, _)| k == key) {
        Some((_, floats)) => floats.push(float),
        None => floating.push((key.clone(), vec![float])),
    }
}

fn take_floats(
    floating: &mut Vec<(Option<BlockId>, Vec<Float>)>,
    key: &Option<BlockId>,
) -> Vec<Float> {
    match floating.iter().position(|(k, _)| k == key) {
        Some(index) => floating.remove(index).1,
        None => Vec::new(),
    }
}

impl Lists<'_> {
    /// A base block at its remote position.
    fn known(
        &self,
        b: usize,
        side: Option<Side>,
        r: usize,
        counts: &mut Counts,
        out: &mut Vec<Out>,
    ) {
        let base = &self.base[b];
        let remote = &self.remote[r];
        match side {
            None | Some(Side::Kept) => out.push(remote_out(remote)),
            // Placed at its local position instead.
            Some(Side::Moved(_)) => {}
            Some(Side::Removed) => {
                if remote.full_markdown() == base_full(base) {
                    counts.merged += 1;
                } else {
                    out.push(conflict(String::new(), remote.full_markdown(), counts));
                }
            }
            Some(Side::Same(l) | Side::Edited(l)) => {
                out.push(self.paired(b, l, r, false, counts));
            }
        }
    }

    /// A block present on all three sides.
    fn paired(&self, b: usize, l: usize, r: usize, moved: bool, counts: &mut Counts) -> Out {
        let base = &self.base[b];
        let local = &self.local[l];
        let remote = &self.remote[r];
        if base.placeholder {
            return remote_out(remote);
        }
        let local_changed = local.kind != base.kind || local.text_key != base.markdown;
        let remote_changed = remote.kind != base.kind || remote.markdown != base.markdown;
        let same_change = local.kind == remote.kind && local.text_key == remote.markdown;
        let (markdown, indent) = if !local_changed {
            (remote.markdown.clone(), REMOTE_INDENT)
        } else if !remote_changed || same_change {
            (
                local.source.clone(),
                parse::list_content_column(&local.source),
            )
        } else {
            return conflict(local_full(local), remote.full_markdown(), counts);
        };
        let all_lists = is_list_item(&base.kind)
            && is_list_item(&local.kind)
            && is_list_item(&remote.kind)
            && !remote.placeholder;
        let children = if all_lists {
            merge_list(&base.children, &local.children, &remote.children, counts)
        } else if local_children(local) == base_children(base) {
            remote.children.iter().map(remote_out).collect()
        } else {
            return conflict(local_full(local), remote.full_markdown(), counts);
        };
        if moved || local_changed {
            counts.merged += 1;
        }
        Out::Block {
            markdown,
            indent,
            children,
        }
    }

    /// One gap: remote additions `adds` and the local entries placed there. A local addition equal
    /// to a remote addition is one block; the pairs keep both sides' order.
    fn gap(&self, floats: &[Float], adds: &[usize], counts: &mut Counts, out: &mut Vec<Out>) {
        let equal = |f: usize, a: usize| match floats[f] {
            Float::Added(l) => same_addition(&self.local[l], &self.remote[adds[a]]),
            _ => false,
        };
        let pairs = lcs(floats.len(), adds.len(), equal);
        let (mut f, mut a) = (0, 0);
        for (pf, pa) in pairs
            .into_iter()
            .chain(std::iter::once((floats.len(), adds.len())))
        {
            for &r in &adds[a..pa] {
                out.push(remote_out(&self.remote[r]));
            }
            for float in &floats[f..pf] {
                self.float(*float, counts, out);
            }
            if let (Some(&Float::Added(l)), Some(&r)) = (floats.get(pf), adds.get(pa)) {
                out.push(self.same_addition_out(l, r, counts));
            }
            (f, a) = (pf + 1, pa + 1);
        }
    }

    fn float(&self, float: Float, counts: &mut Counts, out: &mut Vec<Out>) {
        match float {
            Float::Added(l) => {
                counts.merged += 1;
                out.push(local_out(&self.local[l]));
            }
            Float::Moved {
                base,
                local,
                remote,
            } => out.push(self.paired(base, local, remote, true, counts)),
            Float::Gone { base, local } => {
                let base = &self.base[base];
                let local = &self.local[local];
                if !base.placeholder && local_full_key(local) != base_full(base) {
                    out.push(conflict(local_full(local), String::new(), counts));
                }
            }
        }
    }

    /// A block added on both sides with the same text.
    fn same_addition_out(&self, l: usize, r: usize, counts: &mut Counts) -> Out {
        let local = &self.local[l];
        let remote = &self.remote[r];
        counts.merged += 1;
        let children = if is_list_item(&local.kind) && is_list_item(&remote.kind) {
            merge_list(&[], &local.children, &remote.children, counts)
        } else {
            remote.children.iter().map(remote_out).collect()
        };
        Out::Block {
            markdown: remote.markdown.clone(),
            indent: REMOTE_INDENT,
            children,
        }
    }
}

fn same_addition(local: &LocalBlock, remote: &RenderedBlock) -> bool {
    local.placeholder.is_none()
        && !remote.placeholder
        && local.kind == remote.kind
        && local.text_key == remote.markdown
}

/// The longest common subsequence of `0..n` and `0..m` under `equal`, as index pairs in order.
fn lcs(n: usize, m: usize, equal: impl Fn(usize, usize) -> bool) -> Vec<(usize, usize)> {
    let at = |i: usize, j: usize| i * (m + 1) + j;
    let mut table = vec![0u32; (n + 1) * (m + 1)];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            table[at(i, j)] = if equal(i, j) {
                table[at(i + 1, j + 1)] + 1
            } else {
                table[at(i + 1, j)].max(table[at(i, j + 1)])
            };
        }
    }
    let mut pairs = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if equal(i, j) {
            pairs.push((i, j));
            i += 1;
            j += 1;
        } else if table[at(i + 1, j)] >= table[at(i, j + 1)] {
            i += 1;
        } else {
            j += 1;
        }
    }
    pairs
}
