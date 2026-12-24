//! What changed on the Notion side of a synced note since the last pull, and the read-only buffer
//! that lists it next to the local edits.

use std::collections::{HashMap, HashSet};

use bongos_notion_model::snapshot::block_hash;
use bongos_notion_model::{Block, Snapshot};
use gpui::{App, Context, Window};
use workspace::Workspace;

/// How many characters of a block's text name it in the listing.
const EXCERPT_CHARS: usize = 40;

/// One block as the listing names it: its id, its kind and the start of its text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockSummary {
    pub id: String,
    pub kind: String,
    pub excerpt: String,
}

/// How the title and blocks of the page in Notion differ from the base snapshot. All empty when
/// they are the same.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RemoteChanges {
    /// The page's title in Notion when it differs from the base's.
    pub title: Option<String>,
    /// Blocks in both whose content differs.
    pub changed: Vec<BlockSummary>,
    /// Blocks only the page has.
    pub added: Vec<BlockSummary>,
    /// Blocks only the base has.
    pub removed: Vec<BlockSummary>,
    /// Blocks in both that sit under another parent or out of order among the others.
    pub moved: Vec<BlockSummary>,
}

impl RemoteChanges {
    pub fn is_empty(&self) -> bool {
        self.title.is_none()
            && self.changed.is_empty()
            && self.added.is_empty()
            && self.removed.is_empty()
            && self.moved.is_empty()
    }
}

/// A block of either tree, flattened in document order.
struct Flat {
    summary: BlockSummary,
    parent: String,
    hash: String,
}

fn excerpt(text: &str) -> String {
    let line = text
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("");
    let line = line.trim();
    if line.chars().count() > EXCERPT_CHARS {
        let head: String = line.chars().take(EXCERPT_CHARS).collect();
        format!("{head}...")
    } else {
        line.to_string()
    }
}

/// Flattens the page's blocks in document order. The children of a block the base keeps as a
/// placeholder (`opaque`) are left out: the pull never recorded them and a push never touches
/// them, so whatever changed under a placeholder is not a change to the note.
fn flatten_remote(blocks: &[Block], parent: &str, opaque: &HashSet<&str>, out: &mut Vec<Flat>) {
    for block in blocks {
        let text: String = block
            .rich_text
            .iter()
            .map(|part| part.text.as_str())
            .collect();
        out.push(Flat {
            summary: BlockSummary {
                id: block.id.to_string(),
                kind: block.kind.as_type_str().to_string(),
                excerpt: excerpt(&text),
            },
            parent: parent.to_string(),
            // The model's hash leaves out the signed address and expiry of a hosted file, which
            // change on every fetch.
            hash: block_hash(block),
        });
        if !opaque.contains(block.id.as_str()) {
            flatten_remote(&block.children, block.id.as_str(), opaque, out);
        }
    }
}

fn flatten_base(base: &Snapshot) -> Vec<Flat> {
    base.blocks
        .iter()
        .map(|block| Flat {
            summary: BlockSummary {
                id: block.id.clone(),
                kind: block.kind.clone(),
                excerpt: excerpt(&block.markdown),
            },
            parent: block.parent.clone(),
            hash: block.hash.clone(),
        })
        .collect()
}

/// Positions, in `values`, of a longest strictly increasing run; the rest are out of order.
fn longest_increasing(values: &[usize]) -> Vec<bool> {
    let mut tails: Vec<usize> = Vec::new();
    let mut previous = vec![None; values.len()];
    for (index, value) in values.iter().enumerate() {
        let at = tails.partition_point(|&tail| values[tail] < *value);
        previous[index] = at.checked_sub(1).map(|before| tails[before]);
        if at == tails.len() {
            tails.push(index);
        } else {
            tails[at] = index;
        }
    }
    let mut keep = vec![false; values.len()];
    let mut at = tails.last().copied();
    while let Some(index) = at {
        keep[index] = true;
        at = previous[index];
    }
    keep
}

/// Compares the blocks of the page in Notion with the base snapshot by block id: a block whose
/// hash differs is changed, a block in only one is added or removed, and a block under another
/// parent or out of order among the blocks both have is moved. Only as few blocks as needed are
/// called moved: taking one block out of a run leaves the rest of the run in place. The subtree
/// of a block the base keeps as a placeholder is not compared, only the block itself.
pub fn remote_changes(base: &Snapshot, remote: &[Block]) -> RemoteChanges {
    let opaque: HashSet<&str> = base
        .blocks
        .iter()
        .filter(|block| block.opaque)
        .map(|block| block.id.as_str())
        .collect();
    let mut remote_flat = Vec::new();
    flatten_remote(remote, "", &opaque, &mut remote_flat);
    let base_flat = flatten_base(base);
    let base_at: HashMap<&str, usize> = base_flat
        .iter()
        .enumerate()
        .map(|(index, block)| (block.summary.id.as_str(), index))
        .collect();
    let remote_ids: HashSet<&str> = remote_flat
        .iter()
        .map(|block| block.summary.id.as_str())
        .collect();

    let mut changes = RemoteChanges::default();
    let mut shared = Vec::new();
    for block in &remote_flat {
        match base_at.get(block.summary.id.as_str()) {
            None => changes.added.push(block.summary.clone()),
            Some(&index) => {
                if base_flat[index].hash != block.hash {
                    changes.changed.push(block.summary.clone());
                }
                shared.push((block, index));
            }
        }
    }
    for block in &base_flat {
        if !remote_ids.contains(block.summary.id.as_str()) {
            changes.removed.push(block.summary.clone());
        }
    }
    // Among the blocks both trees have, the ones whose base order is broken in the remote order.
    let positions: Vec<usize> = shared.iter().map(|(_, index)| *index).collect();
    let in_order = longest_increasing(&positions);
    for ((block, index), in_order) in shared.into_iter().zip(in_order) {
        if !in_order || base_flat[index].parent != block.parent {
            changes.moved.push(block.summary.clone());
        }
    }
    changes
}

fn describe(block: &BlockSummary) -> String {
    if block.excerpt.is_empty() {
        format!("  {} ({})", block.id, block.kind)
    } else {
        format!("  {} ({}): {}", block.id, block.kind, block.excerpt)
    }
}

fn section(text: &mut String, heading: &str, lines: impl IntoIterator<Item = String>) {
    text.push_str(heading);
    text.push('\n');
    let mut any = false;
    for line in lines {
        any = true;
        text.push_str(&line);
        text.push('\n');
    }
    if !any {
        text.push_str("  (none)\n");
    }
    text.push('\n');
}

/// The title of the diff buffer of the note called `title`.
pub fn diff_title(title: &str) -> String {
    format!("*Notion diff: {title}*")
}

/// The text of the diff buffer: the remote changes by kind, then `local`, the local edits since
/// the base, one line each. An empty section says so.
pub fn diff_text(remote: &RemoteChanges, local: &[String]) -> String {
    let mut text = String::new();
    if let Some(title) = &remote.title {
        section(&mut text, "remote title", [format!("  {title}")]);
    }
    section(
        &mut text,
        "remote changed",
        remote.changed.iter().map(describe),
    );
    section(&mut text, "remote added", remote.added.iter().map(describe));
    section(
        &mut text,
        "remote removed",
        remote.removed.iter().map(describe),
    );
    section(&mut text, "remote moved", remote.moved.iter().map(describe));
    section(
        &mut text,
        "local changes",
        local.iter().map(|change| format!("  {change}")),
    );
    text
}

/// Opens the read-only buffer `*Notion diff: <title>*` listing the remote changes and the local
/// edits since the base, one line each.
pub fn open_diff_view(
    title: &str,
    remote: &RemoteChanges,
    local: &[String],
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let text = diff_text(remote, local);
    bongos_work::open_following_text(
        workspace,
        diff_title(title),
        text.clone(),
        move |_: &App| (text.clone(), true),
        window,
        cx,
    );
}
