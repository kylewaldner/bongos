//! Drafting a diagram from a plan or a review.
//!
//! An agent writes a draft (schema [`DRAFT_SCHEMA`]): a title, boxes and edges, each box optionally
//! bound to lines of a file or to hunks of a pull request. [`parse_draft`] reads the text and
//! [`validate`] checks every rule, collecting all the faults before it refuses, then builds the
//! [`Diagram`]: boxes in draft order with placeholder geometry (layout positions them later), code
//! snippets filled in from the files, and arrows numbered `e1`, `e2`, ... in draft order.
//!
//! A code snippet holds every line of the bound range; the range is not capped.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs;
use std::path::{Component, Path};

use serde::Deserialize;
use serde_json::Value;

use crate::format::{
    BindingState, CodeBinding, Diagram, DiagramKind, DiagramMeta, Edge, EdgeMeta, EdgeStyle, Extra,
    HunkBinding, HunkRef, Kind, Node, NodeMeta, NodeType,
};

/// The schema string a draft must carry.
pub const DRAFT_SCHEMA: &str = "bongos-diagram-draft/1";

/// The deepest nesting of boxes allowed; a box with no parent has depth 1.
pub const MAX_DEPTH: usize = 4;

/// The default limit on the number of boxes in a draft.
pub const DEFAULT_MAX_BOXES: usize = 200;

/// The longest id a box may have.
const MAX_ID_LENGTH: usize = 64;

/// The width given to every box before layout.
const BOX_WIDTH: i64 = 240;

/// The height given to every box before layout.
const BOX_HEIGHT: i64 = 120;

/// A diagram as an agent drafts it.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Draft {
    /// Must equal [`DRAFT_SCHEMA`].
    pub schema: String,
    /// The diagram's title; not empty.
    pub title: String,
    /// The boxes, in the order they are written.
    #[serde(default)]
    pub boxes: Vec<DraftBox>,
    /// The arrows, in the order they are written.
    #[serde(default)]
    pub edges: Vec<DraftEdge>,
}

/// A box of a draft.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct DraftBox {
    /// The id: 1 to 64 characters from `a-z`, `0-9` and `-`.
    pub id: String,
    /// The title shown on the box.
    pub title: String,
    /// What the box stands for (`class`, `function`, ...).
    #[serde(default)]
    pub kind: Option<String>,
    /// The id of the box this one sits inside.
    #[serde(default)]
    pub parent: Option<String>,
    /// The lines of a file the box shows.
    #[serde(default)]
    pub code: Option<DraftCode>,
    /// The pull request hunks the box shows.
    #[serde(default)]
    pub hunks: Option<Vec<DraftHunk>>,
}

/// The lines of a file a draft box is bound to.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct DraftCode {
    /// The file, relative to the project root.
    pub path: String,
    /// The first line, 1-based.
    pub start_line: u32,
    /// The last line, 1-based and inclusive.
    pub end_line: u32,
    /// The name of the symbol the lines hold.
    #[serde(default)]
    pub symbol: Option<String>,
}

/// A hunk of the pull request a draft box shows.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct DraftHunk {
    /// The file.
    pub path: String,
    /// `LEFT` or `RIGHT`; `RIGHT` when absent.
    #[serde(default)]
    pub side: Option<String>,
    /// The first line of the hunk, 1-based.
    pub new_start: u32,
    /// The number of lines of the hunk.
    pub new_len: u32,
}

/// An arrow of a draft.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct DraftEdge {
    /// The id of the box the arrow starts at.
    pub from: String,
    /// The id of the box the arrow ends at.
    pub to: String,
    /// The text on the arrow.
    #[serde(default)]
    pub label: Option<String>,
    /// `call`, `async` or `data`.
    pub style: String,
}

/// The pull request a draft is checked against.
#[derive(Clone, Debug, PartialEq)]
pub struct PrFiles {
    /// The pull request reference, written into each hunk binding (`owner`, `repo`, `number`).
    pub pr: Value,
    /// The head commit the hunks were read at.
    pub head: String,
    /// Every hunk of the pull request's diff.
    pub hunks: Vec<HunkRef>,
}

/// What kind of fault a [`DraftError`] reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DraftErrorKind {
    /// The text is not a draft (not JSON, or a field is missing or has the wrong type).
    Malformed,
    /// The schema string is not [`DRAFT_SCHEMA`].
    Schema,
    /// The title is empty.
    EmptyTitle,
    /// A box id has characters or a length not allowed.
    InvalidId,
    /// Two boxes share an id.
    DuplicateId,
    /// An arrow names a box that does not exist.
    DanglingEdge,
    /// An arrow has a style other than `call`, `async` or `data`.
    UnknownStyle,
    /// A parent names a box that does not exist.
    UnknownParent,
    /// Boxes are each other's ancestors.
    ParentCycle,
    /// Boxes nest deeper than [`MAX_DEPTH`].
    TooDeep,
    /// The draft has more boxes than allowed.
    TooManyBoxes,
    /// A code path is absolute, climbs out of the root or is not a path.
    BadPath,
    /// A code file is missing, outside the root or not readable text.
    UnreadableFile,
    /// A line range is empty, reversed or past the end of the file.
    BadRange,
    /// A hunk is not one of the pull request's.
    UnknownHunk,
}

/// One fault found in a draft.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraftError {
    /// The box the fault is in; `None` for a fault of the whole draft or of an arrow.
    pub box_id: Option<String>,
    /// What kind of fault.
    pub kind: DraftErrorKind,
    /// A sentence saying what is wrong.
    pub message: String,
}

impl DraftError {
    fn new(box_id: Option<&str>, kind: DraftErrorKind, message: String) -> Self {
        Self {
            box_id: box_id.map(str::to_string),
            kind,
            message,
        }
    }
}

impl fmt::Display for DraftError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.box_id {
            Some(id) => write!(f, "box `{id}`: {}", self.message),
            None => write!(f, "{}", self.message),
        }
    }
}

impl std::error::Error for DraftError {}

/// Reads a draft. Text that is not a draft is one [`DraftErrorKind::Malformed`] error. The schema
/// and the rest of the rules are checked by [`validate`].
pub fn parse_draft(text: &str) -> Result<Draft, Vec<DraftError>> {
    serde_json::from_str(text).map_err(|error| {
        vec![DraftError::new(
            None,
            DraftErrorKind::Malformed,
            format!("the draft is not valid: {error}"),
        )]
    })
}

/// Checks a draft against every rule and builds the diagram, or returns every fault found.
///
/// `root` is the project root that code paths are relative to. `pr_files` describes the pull
/// request that hunk bindings must match; with `None`, any hunk binding is a fault. `max_boxes` is
/// the most boxes a draft may have.
pub fn validate(
    draft: &Draft,
    root: &Path,
    pr_files: Option<&PrFiles>,
    max_boxes: usize,
) -> Result<Diagram, Vec<DraftError>> {
    let mut errors = Vec::new();

    if draft.schema != DRAFT_SCHEMA {
        errors.push(DraftError::new(
            None,
            DraftErrorKind::Schema,
            format!("schema is `{}`, expected `{DRAFT_SCHEMA}`", draft.schema),
        ));
    }
    if draft.title.trim().is_empty() {
        errors.push(DraftError::new(
            None,
            DraftErrorKind::EmptyTitle,
            "the title is empty".to_string(),
        ));
    }
    if draft.boxes.len() > max_boxes {
        errors.push(DraftError::new(
            None,
            DraftErrorKind::TooManyBoxes,
            format!(
                "the draft has {} boxes, more than the limit of {max_boxes}",
                draft.boxes.len()
            ),
        ));
    }

    check_ids(draft, &mut errors);
    let known: HashSet<&str> = draft.boxes.iter().map(|b| b.id.as_str()).collect();
    check_edges(draft, &known, &mut errors);
    check_parents(draft, &known, &mut errors);

    let mut files = FileCache::default();
    let mut snippets: HashMap<&str, Vec<String>> = HashMap::new();
    for draft_box in &draft.boxes {
        if let Some(code) = &draft_box.code {
            match bind_code(&draft_box.id, code, root, &mut files) {
                Ok(snippet) => {
                    snippets.insert(draft_box.id.as_str(), snippet);
                }
                Err(error) => errors.push(error),
            }
        }
        check_hunks(draft_box, pr_files, &mut errors);
    }

    if !errors.is_empty() {
        return Err(errors);
    }
    Ok(build_diagram(draft, pr_files, &mut snippets))
}

/// Faults of box ids: characters, length and duplicates (one fault per duplicated id).
fn check_ids(draft: &Draft, errors: &mut Vec<DraftError>) {
    let mut seen: HashSet<&str> = HashSet::new();
    let mut reported: HashSet<&str> = HashSet::new();
    for draft_box in &draft.boxes {
        let id = draft_box.id.as_str();
        let valid = !id.is_empty()
            && id.len() <= MAX_ID_LENGTH
            && id
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
        if !valid {
            errors.push(DraftError::new(
                Some(id),
                DraftErrorKind::InvalidId,
                format!(
                    "the id `{id}` must be 1 to {MAX_ID_LENGTH} characters of a-z, 0-9 and `-`"
                ),
            ));
        }
        if !seen.insert(id) && reported.insert(id) {
            errors.push(DraftError::new(
                Some(id),
                DraftErrorKind::DuplicateId,
                format!("the id `{id}` is used by more than one box"),
            ));
        }
    }
}

/// Faults of arrows: ends that name no box and unknown styles.
fn check_edges(draft: &Draft, known: &HashSet<&str>, errors: &mut Vec<DraftError>) {
    for (index, edge) in draft.edges.iter().enumerate() {
        let number = index + 1;
        for (end, id) in [("from", &edge.from), ("to", &edge.to)] {
            if !known.contains(id.as_str()) {
                errors.push(DraftError::new(
                    None,
                    DraftErrorKind::DanglingEdge,
                    format!("edge {number} `{end}` names the box `{id}`, which does not exist"),
                ));
            }
        }
        if let EdgeStyle::Other(style) = EdgeStyle::from_name(&edge.style) {
            errors.push(DraftError::new(
                None,
                DraftErrorKind::UnknownStyle,
                format!("edge {number} has the style `{style}`, expected call, async or data"),
            ));
        }
    }
}

/// Faults of parents: unknown parents, cycles (each reported once) and nesting too deep.
fn check_parents(draft: &Draft, known: &HashSet<&str>, errors: &mut Vec<DraftError>) {
    let mut parent_of: HashMap<&str, &str> = HashMap::new();
    for draft_box in &draft.boxes {
        if let Some(parent) = draft_box.parent.as_deref() {
            if known.contains(parent) {
                parent_of.entry(draft_box.id.as_str()).or_insert(parent);
            } else {
                errors.push(DraftError::new(
                    Some(&draft_box.id),
                    DraftErrorKind::UnknownParent,
                    format!("the parent `{parent}` does not exist"),
                ));
            }
        }
    }

    let mut reported_cycles: Vec<Vec<&str>> = Vec::new();
    let mut checked: HashSet<&str> = HashSet::new();
    for draft_box in &draft.boxes {
        let start = draft_box.id.as_str();
        if !checked.insert(start) {
            continue;
        }
        let mut chain: Vec<&str> = vec![start];
        let mut current = start;
        let mut cyclic = false;
        while let Some(&next) = parent_of.get(current) {
            if let Some(position) = chain.iter().position(|id| *id == next) {
                let mut members: Vec<&str> = chain[position..].to_vec();
                members.sort_unstable();
                if !reported_cycles.contains(&members) {
                    let path: Vec<&str> = chain[position..]
                        .iter()
                        .copied()
                        .chain(std::iter::once(next))
                        .collect();
                    errors.push(DraftError::new(
                        Some(start),
                        DraftErrorKind::ParentCycle,
                        format!("the parents form a cycle: {}", path.join(" -> ")),
                    ));
                    reported_cycles.push(members);
                }
                cyclic = true;
                break;
            }
            chain.push(next);
            current = next;
        }
        if !cyclic && chain.len() > MAX_DEPTH {
            errors.push(DraftError::new(
                Some(start),
                DraftErrorKind::TooDeep,
                format!(
                    "the box is nested {} deep, more than the limit of {MAX_DEPTH}",
                    chain.len()
                ),
            ));
        }
    }
}

/// Faults of a box's hunks: no pull request, or a hunk that the pull request does not have.
fn check_hunks(draft_box: &DraftBox, pr_files: Option<&PrFiles>, errors: &mut Vec<DraftError>) {
    let Some(hunks) = draft_box.hunks.as_deref() else {
        return;
    };
    for hunk in hunks {
        let found =
            pr_files.is_some_and(|files| files.hunks.iter().any(|known| hunk_matches(hunk, known)));
        if !found {
            let reason = if pr_files.is_some() {
                "is not a hunk of the pull request"
            } else {
                "cannot be checked, there is no pull request"
            };
            errors.push(DraftError::new(
                Some(&draft_box.id),
                DraftErrorKind::UnknownHunk,
                format!(
                    "the hunk {} {}+{} {reason}",
                    hunk.path, hunk.new_start, hunk.new_len
                ),
            ));
        }
    }
}

fn hunk_matches(hunk: &DraftHunk, known: &HunkRef) -> bool {
    hunk.path == known.path
        && hunk.new_start == known.new_start
        && hunk.new_len == known.new_len
        && hunk.side.as_deref().unwrap_or("RIGHT") == known.side
}

/// A file that cannot be used, and why.
type FileFault = (DraftErrorKind, String);

/// Files read during one [`validate`] call, by path as the draft wrote it.
#[derive(Default)]
struct FileCache {
    files: HashMap<String, Result<Vec<String>, FileFault>>,
}

impl FileCache {
    /// The lines of the file at `relative` under `root`, or why it cannot be used.
    fn lines(&mut self, root: &Path, relative: &str) -> Result<&[String], FileFault> {
        let entry = self
            .files
            .entry(relative.to_string())
            .or_insert_with(|| read_lines(root, relative));
        match entry {
            Ok(lines) => Ok(lines.as_slice()),
            Err(fault) => Err(fault.clone()),
        }
    }
}

fn read_lines(root: &Path, relative: &str) -> Result<Vec<String>, FileFault> {
    let bad_path = |why: &str| {
        (
            DraftErrorKind::BadPath,
            format!("the path `{relative}` {why}"),
        )
    };
    let unreadable = |message: String| (DraftErrorKind::UnreadableFile, message);

    let has_drive = relative.as_bytes().get(1) == Some(&b':');
    if relative.is_empty() || relative.contains(['\\', '\0']) || has_drive {
        return Err(bad_path("is not a relative path"));
    }
    let path = Path::new(relative);
    for component in path.components() {
        match component {
            Component::Normal(_) | Component::CurDir => {}
            Component::ParentDir => return Err(bad_path("must not contain `..`")),
            Component::RootDir | Component::Prefix(_) => {
                return Err(bad_path("must be relative to the project root"));
            }
        }
    }
    let canonical_root = root
        .canonicalize()
        .map_err(|error| unreadable(format!("the project root cannot be read: {error}")))?;
    let canonical = root
        .join(path)
        .canonicalize()
        .map_err(|error| unreadable(format!("the file `{relative}` cannot be read: {error}")))?;
    if !canonical.starts_with(&canonical_root) {
        return Err(unreadable(format!(
            "the file `{relative}` resolves outside the project root"
        )));
    }
    let text = fs::read_to_string(&canonical).map_err(|error| {
        unreadable(format!(
            "the file `{relative}` is not readable text: {error}"
        ))
    })?;
    Ok(text.lines().map(str::to_string).collect())
}

/// Checks a box's code binding and returns its snippet, or the fault.
fn bind_code(
    box_id: &str,
    code: &DraftCode,
    root: &Path,
    files: &mut FileCache,
) -> Result<Vec<String>, DraftError> {
    let lines = files
        .lines(root, &code.path)
        .map_err(|(kind, message)| DraftError::new(Some(box_id), kind, message))?;
    let count = lines.len();
    let start = code.start_line as usize;
    let end = code.end_line as usize;
    if start < 1 || start > end {
        return Err(DraftError::new(
            Some(box_id),
            DraftErrorKind::BadRange,
            format!(
                "the range {}-{} of `{}` must have 1 <= start <= end",
                code.start_line, code.end_line, code.path
            ),
        ));
    }
    if end > count {
        return Err(DraftError::new(
            Some(box_id),
            DraftErrorKind::BadRange,
            format!(
                "the range {}-{} is past the end of `{}`, which has {count} lines",
                code.start_line, code.end_line, code.path
            ),
        ));
    }
    Ok(lines[start - 1..end].to_vec())
}

/// Builds the diagram of a draft that passed every check.
fn build_diagram(
    draft: &Draft,
    pr_files: Option<&PrFiles>,
    snippets: &mut HashMap<&str, Vec<String>>,
) -> Diagram {
    let parents: HashSet<&str> = draft
        .boxes
        .iter()
        .filter_map(|draft_box| draft_box.parent.as_deref())
        .collect();

    let mut nodes = Vec::with_capacity(draft.boxes.len());
    for draft_box in &draft.boxes {
        let is_group = parents.contains(draft_box.id.as_str());
        let node_type = if is_group {
            NodeType::Group
        } else {
            NodeType::Text
        };
        let mut node = Node::new(draft_box.id.clone(), node_type, 0, 0, BOX_WIDTH, BOX_HEIGHT);
        if is_group {
            node.label = Some(draft_box.title.clone());
        } else {
            node.text = Some(format!("# {}", draft_box.title));
        }

        let code = draft_box.code.as_ref().map(|code| CodeBinding {
            path: code.path.clone(),
            start_line: code.start_line,
            end_line: code.end_line,
            symbol: code.symbol.clone(),
            snippet: snippets.remove(draft_box.id.as_str()),
            state: Some(BindingState::Ok),
            proposal: None,
            extra: Extra::new(),
        });
        let hunks = match (pr_files, draft_box.hunks.as_deref()) {
            (Some(files), Some(hunks)) if !hunks.is_empty() => Some(HunkBinding {
                pr: files.pr.clone(),
                head: files.head.clone(),
                hunks: Some(
                    hunks
                        .iter()
                        .map(|hunk| HunkRef {
                            path: hunk.path.clone(),
                            side: hunk.side.clone().unwrap_or_else(|| "RIGHT".to_string()),
                            new_start: hunk.new_start,
                            new_len: hunk.new_len,
                            extra: Extra::new(),
                        })
                        .collect(),
                ),
                extra: Extra::new(),
            }),
            _ => None,
        };
        node.bongos = Some(NodeMeta {
            kind: draft_box.kind.as_deref().map(Kind::from_name),
            code,
            hunks,
            parent: draft_box.parent.clone(),
            ..NodeMeta::default()
        });
        nodes.push(node);
    }

    let edges = draft
        .edges
        .iter()
        .enumerate()
        .map(|(index, draft_edge)| {
            let mut edge = Edge::new(
                format!("e{}", index + 1),
                draft_edge.from.clone(),
                draft_edge.to.clone(),
            );
            edge.label = draft_edge.label.clone();
            edge.bongos = Some(EdgeMeta {
                style: Some(EdgeStyle::from_name(&draft_edge.style)),
                extra: Extra::new(),
            });
            edge
        })
        .collect();

    Diagram {
        nodes,
        edges,
        bongos: Some(DiagramMeta {
            kind: Some(DiagramKind::Review),
            title: Some(draft.title.clone()),
            ..DiagramMeta::default()
        }),
        extra: Extra::new(),
    }
}

#[cfg(test)]
#[path = "draft_tests.rs"]
mod tests;
