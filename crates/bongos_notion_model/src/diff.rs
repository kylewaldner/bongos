//! Turns the alignment of a markdown file with its snapshot into the requests a push sends.
//!
//! [`plan`] walks the [`Alignment`] of each sibling list in document order and returns a [`Plan`]:
//! the [`Op`]s, in the order they must run, and what the push preview reports beside them.
//!
//! - `Same` sends nothing; `Edited` is one [`Op::Update`] with the block's id (its children are
//!   planned by their own alignment, with the block as their parent). A table is the exception:
//!   its rows are child blocks the snapshot does not name, so an edited table is deleted and
//!   appended again, like a move.
//! - `Removed` is [`Op::Delete`]. A kind change and a table gaining or losing a column already come
//!   from the aligner as `Removed` plus `Added`, so they are a delete and an append, never an update.
//! - `Moved` is [`Op::Delete`] then an append of the local block at its new place. Notion has no
//!   move request, so the block's comments are lost; it is listed in [`Plan::recreated`].
//! - Placeholders are never in an op. A base placeholder missing locally (`Kept`) is listed in
//!   [`Plan::kept`]; a placeholder whose label was edited, or that was moved, locally stays as it is
//!   in Notion with a line in [`Plan::notes`]. A block whose children hold a placeholder is never
//!   deleted or moved, for the same reason. A placeholder link to a block that is not in the
//!   snapshot is not sent either.
//! - An `Update` of a block whose base is lossy (or any rewrite of one: a move, a recreated table)
//!   is listed in [`Plan::lossy`], so the caller can ask before Notion-only formatting is replaced.
//!   The op stays in the plan.
//!
//! Appends. Consecutive new blocks of one sibling list (`Added`, moved and recreated blocks; a
//! deletion between them does not split them) form one run, appended `after` the last block before
//! the run that stays in place, so every `after` names a block that exists when the op runs. A run
//! with nothing before it but something after it has no `after` to name: `append` without `after`
//! adds at the end, and Notion cannot insert before a sibling. The first block after the run is
//! then recreated: the run and a copy of that block are appended after it and the block is
//! deleted (it is listed in [`Plan::recreated`]). When that block cannot be recreated (a placeholder
//! or a block that holds one) the run goes after it instead, with a note. A run in a list with no
//! block that stays has `after: None`.
//!
//! Each [`Op::Append`] carries at most [`MAX_BLOCKS_PER_APPEND`] blocks, and blocks nested at most
//! [`MAX_NESTING`] levels below them (Notion's limits for one request). A block's children past the
//! first hundred, and the children of a block at the deepest level, become follow-up appends right
//! after the op that creates their parent. Their parent, and the `after` of every chunk past the
//! first, is a block an earlier op created, whose id is not known when planning:
//! [`BlockRef::Created`] names it by the index of that op in [`Plan::ops`] and the path of child
//! indices from the op's `blocks` (`[2]` is the third block of the op, `[2, 0]` its first child).
//! The executor resolves a one-element path from the blocks the append returned, and a longer one by
//! listing the children of those blocks. A table nested so deep that its rows fall past the limit
//! is not handled specially.
//!
//! A new page plans the same way, from an empty base: every block is added under [`BlockRef::Page`].
//!
//! Everything here is pure: no I/O, no clock.

use std::collections::HashSet;

use crate::align::{Alignment, BaseBlock, Entry};
use crate::api::{ApiError, NewBlock};
use crate::id::BlockId;
use crate::parse::LocalBlock;
use crate::snapshot::Snapshot;
use crate::types::BlockKind;

/// The most blocks in one children array of one append.
pub const MAX_BLOCKS_PER_APPEND: usize = 100;

/// The most levels of children below the appended blocks in one append.
pub const MAX_NESTING: usize = 2;

/// The longest label a note carries before it is shortened.
const MAX_LABEL_CHARS: usize = 60;

/// A block an op names as a parent or an `after`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum BlockRef {
    /// The page being pushed (or created).
    Page,
    /// A block that exists already.
    Id(BlockId),
    /// A block created by the op at index `op` of [`Plan::ops`]: `path` is its position in that
    /// op's `blocks`, one index per level.
    Created { op: usize, path: Vec<usize> },
}

/// One request of a push.
#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    SetTitle(String),
    /// Writes over the block's content; never carries children.
    Update(BlockId, NewBlock),
    Delete(BlockId),
    /// Appends `blocks` under `parent`, after `after`, or at the end when it is `None`.
    Append {
        parent: BlockRef,
        after: Option<BlockRef>,
        blocks: Vec<NewBlock>,
    },
}

/// A block the preview names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Labeled {
    pub id: BlockId,
    /// A placeholder's label (`child page: Roadmap`), or the start of the block's markdown.
    pub label: String,
}

/// What a push sends and what its preview reports.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Plan {
    /// The requests, in the order they must run.
    pub ops: Vec<Op>,
    /// Placeholders missing locally, kept in Notion; the preview says `kept: <label>`.
    pub kept: Vec<Labeled>,
    /// Local changes not sent, one line each.
    pub notes: Vec<String>,
    /// Blocks with Notion-only formatting the plan writes over.
    pub lossy: Vec<Labeled>,
    /// Blocks deleted and appended again, whose comments are lost.
    pub recreated: Vec<Labeled>,
}

impl Plan {
    /// Whether the push sends nothing.
    pub fn is_empty(&self) -> bool {
        self.ops.is_empty()
    }
}

/// The ids of the snapshot's lossy blocks, for [`plan`].
pub fn lossy_ids(snapshot: &Snapshot) -> HashSet<BlockId> {
    snapshot
        .blocks
        .iter()
        .filter(|block| block.lossy)
        .filter_map(|block| block.id.parse().ok())
        .collect()
}

/// The plan of a push; see the module docs. `new_title` is the local title when it differs from
/// the page's; `alignment` is `align::match_blocks(base, local)`; `lossy` holds the ids of the base
/// blocks marked lossy. Fails only when a block has more rich text than Notion takes in one block.
pub fn plan(
    new_title: Option<&str>,
    base: &[BaseBlock],
    local: &[LocalBlock],
    alignment: &Alignment,
    lossy: &HashSet<BlockId>,
) -> Result<Plan, ApiError> {
    let mut planner = Planner {
        plan: Plan::default(),
        lossy,
    };
    if let Some(title) = new_title {
        planner.plan.ops.push(Op::SetTitle(title.to_string()));
    }
    planner.siblings(BlockRef::Page, base, local, alignment)?;
    Ok(planner.plan)
}

struct Planner<'a> {
    plan: Plan,
    lossy: &'a HashSet<BlockId>,
}

/// The run of new blocks being collected in one sibling list.
#[derive(Default)]
struct Run {
    blocks: Vec<NewBlock>,
    /// The block the run goes after, when it is one the run recreates.
    head: Option<BlockId>,
    /// Recreated blocks, deleted once the run is appended.
    delete_after: Vec<BlockId>,
}

impl Planner<'_> {
    fn siblings(
        &mut self,
        parent: BlockRef,
        base: &[BaseBlock],
        local: &[LocalBlock],
        alignment: &[Entry],
    ) -> Result<(), ApiError> {
        let in_place = in_place(base, local, alignment);
        let mut previous: Option<BlockId> = None;
        let mut run = Run::default();
        for (index, entry) in alignment.iter().enumerate() {
            match entry {
                Entry::Added { local: l } => {
                    if local[*l].placeholder.is_some() {
                        self.plan.notes.push(format!(
                            "{}: links to a Notion block that is not on this page; not sent",
                            short(&local[*l].text_key)
                        ));
                    } else {
                        run.blocks.push(local[*l].to_new_block()?);
                    }
                }
                Entry::Moved {
                    id,
                    base: b,
                    local: l,
                    ..
                } => {
                    let block = &base[*b];
                    if holds_placeholder(block) {
                        self.plan.notes.push(format!(
                            "{}: moved locally; it stays where it is in Notion because it holds \
                             blocks bongos keeps",
                            label(block)
                        ));
                    } else {
                        self.recreate(id, block, &mut run, local[*l].to_new_block()?, true);
                    }
                }
                Entry::Edited {
                    id,
                    base: b,
                    local: l,
                    ..
                } if base[*b].kind == BlockKind::Table => {
                    self.recreate(id, &base[*b], &mut run, local[*l].to_new_block()?, true);
                }
                Entry::Removed { id, base: b } => {
                    let block = &base[*b];
                    if holds_placeholder(block) {
                        self.plan.kept.push(labeled(block));
                        self.anchor(&parent, &mut previous, &mut run, id, block, None)?;
                    } else {
                        self.plan.ops.push(Op::Delete(id.clone()));
                    }
                }
                Entry::Kept { id, base: b } => {
                    self.plan.kept.push(labeled(&base[*b]));
                    self.anchor(&parent, &mut previous, &mut run, id, &base[*b], None)?;
                }
                Entry::Same {
                    id,
                    base: b,
                    local: l,
                    children,
                }
                | Entry::Edited {
                    id,
                    base: b,
                    local: l,
                    children,
                } => {
                    let (block, local_block) = (&base[*b], &local[*l]);
                    let is_placeholder = block.placeholder || local_block.placeholder.is_some();
                    if is_placeholder {
                        if local_block.text_key != block.markdown {
                            self.plan.notes.push(format!(
                                "{}: edits to a placeholder are not sent",
                                label(block)
                            ));
                        }
                        if !in_place[index] {
                            self.plan.notes.push(format!(
                                "{}: moved locally; it stays where it is in Notion",
                                label(block)
                            ));
                            continue;
                        }
                    }
                    let recreatable =
                        (!is_placeholder && !holds_placeholder(block)).then_some(local_block);
                    if !self.anchor(&parent, &mut previous, &mut run, id, block, recreatable)? {
                        continue;
                    }
                    if matches!(entry, Entry::Edited { .. }) {
                        let mut update = local_block.to_new_block()?;
                        update.children.clear();
                        self.note_lossy(id, block);
                        self.plan.ops.push(Op::Update(id.clone(), update));
                    }
                    self.siblings(
                        BlockRef::Id(id.clone()),
                        &block.children,
                        &local_block.children,
                        children,
                    )?;
                }
            }
        }
        let after = previous.or_else(|| run.head.clone()).map(BlockRef::Id);
        self.flush(&parent, after, &mut run);
        Ok(())
    }

    /// A block that stays where it is. Appends the run before it, after the previous such block;
    /// a run with none before it recreates this block when `recreatable` holds its local version,
    /// and then returns false: the block joins the run and is not planned further.
    fn anchor(
        &mut self,
        parent: &BlockRef,
        previous: &mut Option<BlockId>,
        run: &mut Run,
        id: &BlockId,
        block: &BaseBlock,
        recreatable: Option<&LocalBlock>,
    ) -> Result<bool, ApiError> {
        if !run.blocks.is_empty() && previous.is_none() && run.head.is_none() {
            match recreatable {
                Some(local) => {
                    run.head = Some(id.clone());
                    self.recreate(id, block, run, local.to_new_block()?, false);
                    return Ok(false);
                }
                None => {
                    self.plan.notes.push(format!(
                        "{}: Notion cannot insert before it; the blocks before it go after it",
                        label(block)
                    ));
                    *previous = Some(id.clone());
                }
            }
        }
        let after = previous
            .take()
            .or_else(|| run.head.clone())
            .map(BlockRef::Id);
        self.flush(parent, after, run);
        *previous = Some(id.clone());
        Ok(true)
    }

    /// Deletes the block and adds its local version to the run: before the append when
    /// `delete_first`, else once the run is appended (the run goes after the block).
    fn recreate(
        &mut self,
        id: &BlockId,
        block: &BaseBlock,
        run: &mut Run,
        new: NewBlock,
        delete_first: bool,
    ) {
        if delete_first {
            self.plan.ops.push(Op::Delete(id.clone()));
        } else {
            run.delete_after.push(id.clone());
        }
        run.blocks.push(new);
        self.plan.recreated.push(labeled(block));
        self.note_lossy(id, block);
    }

    fn note_lossy(&mut self, id: &BlockId, block: &BaseBlock) {
        if self.lossy.contains(id) {
            self.plan.lossy.push(labeled(block));
        }
    }

    /// Appends the run, then deletes the blocks it recreated.
    fn flush(&mut self, parent: &BlockRef, after: Option<BlockRef>, run: &mut Run) {
        let run = std::mem::take(run);
        if !run.blocks.is_empty() {
            append(&mut self.plan.ops, parent.clone(), after, run.blocks);
        }
        self.plan
            .ops
            .extend(run.delete_after.into_iter().map(Op::Delete));
    }
}

/// Children to append after an op: their parent's path in it, the path of the sibling they follow
/// (`None` for the end), and the blocks.
type FollowUp = (Vec<usize>, Option<Vec<usize>>, Vec<NewBlock>);

/// Pushes the appends of `blocks` under `parent`, chunked and with deep children split off.
fn append(ops: &mut Vec<Op>, parent: BlockRef, mut after: Option<BlockRef>, blocks: Vec<NewBlock>) {
    let mut rest = blocks;
    while !rest.is_empty() {
        let tail = rest.split_off(rest.len().min(MAX_BLOCKS_PER_APPEND));
        let chunk = std::mem::replace(&mut rest, tail);
        let op = ops.len();
        let last = chunk.len() - 1;
        let mut follow = Vec::new();
        let blocks = chunk
            .into_iter()
            .enumerate()
            .map(|(index, block)| trim(block, vec![index], 0, &mut follow))
            .collect();
        ops.push(Op::Append {
            parent: parent.clone(),
            after: after.take(),
            blocks,
        });
        for (path, follows, blocks) in follow {
            let follows = follows.map(|path| BlockRef::Created { op, path });
            append(ops, BlockRef::Created { op, path }, follows, blocks);
        }
        after = Some(BlockRef::Created {
            op,
            path: vec![last],
        });
    }
}

/// The block as one append may carry it at `depth` (0 for the appended blocks); the children it
/// cannot carry go to `follow`.
fn trim(
    mut block: NewBlock,
    path: Vec<usize>,
    depth: usize,
    follow: &mut Vec<FollowUp>,
) -> NewBlock {
    let mut children = std::mem::take(&mut block.children);
    if children.is_empty() {
        return block;
    }
    if depth == MAX_NESTING {
        follow.push((path, None, children));
        return block;
    }
    let overflow = children.split_off(children.len().min(MAX_BLOCKS_PER_APPEND));
    let carried = children.len();
    block.children = children
        .into_iter()
        .enumerate()
        .map(|(index, child)| {
            let mut child_path = path.clone();
            child_path.push(index);
            trim(child, child_path, depth + 1, follow)
        })
        .collect();
    if !overflow.is_empty() {
        let mut last = path.clone();
        last.push(carried - 1);
        follow.push((path, Some(last), overflow));
    }
    block
}

/// For each entry, whether a placeholder paired by id sits where it is in Notion relative to the
/// blocks that stay. Every other entry is `true`: the aligner keeps them in base order.
fn in_place(base: &[BaseBlock], local: &[LocalBlock], alignment: &[Entry]) -> Vec<bool> {
    let is_placeholder_pair = |entry: &Entry| match entry {
        Entry::Same {
            base: b, local: l, ..
        } => base[*b].placeholder || local[*l].placeholder.is_some(),
        _ => false,
    };
    let stays = |entry: &Entry| {
        matches!(
            entry,
            Entry::Same { .. } | Entry::Edited { .. } | Entry::Removed { .. } | Entry::Kept { .. }
        )
    };
    // The smallest base index among the fixed entries from each position on.
    let mut next_fixed = vec![usize::MAX; alignment.len() + 1];
    for (index, entry) in alignment.iter().enumerate().rev() {
        next_fixed[index] = next_fixed[index + 1];
        if stays(entry) && !is_placeholder_pair(entry) {
            next_fixed[index] = next_fixed[index].min(entry.base().unwrap_or(usize::MAX));
        }
    }
    let mut last: Option<usize> = None;
    let mut out = Vec::with_capacity(alignment.len());
    for (index, entry) in alignment.iter().enumerate() {
        let Some(b) = entry.base().filter(|_| stays(entry)) else {
            out.push(true);
            continue;
        };
        let ok = !is_placeholder_pair(entry)
            || (last.is_none_or(|last| b > last) && b < next_fixed[index + 1]);
        if ok {
            last = Some(b);
        }
        out.push(ok);
    }
    out
}

fn holds_placeholder(block: &BaseBlock) -> bool {
    block
        .children
        .iter()
        .any(|child| child.placeholder || holds_placeholder(child))
}

fn labeled(block: &BaseBlock) -> Labeled {
    Labeled {
        id: block.id.clone(),
        label: label(block),
    }
}

/// A placeholder's label as its link shows it, else the start of the block's markdown.
fn label(block: &BaseBlock) -> String {
    // The placeholder link's shape, from the `placeholder` module.
    let link_label = block
        .markdown
        .strip_prefix("[Notion ")
        .and_then(|rest| rest.rsplit_once(" (kept as is)]("))
        .map(|(label, _)| unescape(label));
    match link_label {
        Some(label) => label,
        None => short(&block.markdown),
    }
}

fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.extend(chars.next()),
            _ => out.push(c),
        }
    }
    out
}

/// The first line of `markdown`, shortened to [`MAX_LABEL_CHARS`].
fn short(markdown: &str) -> String {
    let line = markdown.lines().next().unwrap_or_default().trim();
    if line.chars().count() <= MAX_LABEL_CHARS {
        return line.to_string();
    }
    let mut out: String = line.chars().take(MAX_LABEL_CHARS - 3).collect();
    out.push_str("...");
    out
}
