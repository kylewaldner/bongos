//! Agent proposals (D20). An agent may write `diagrams/<slug>.proposed.json` next to a canvas, in
//! the draft schema the agent api and `diagram: generate` take. The tab reads the file with
//! [`load`], which checks it through the same `validate` as every draft: a valid proposal shows
//! its boxes dimmed beside the canvas, laid out below the boxes already there, and an invalid one
//! shows its reasons and is ignored, so nothing unchecked ever appears on the canvas. Nothing is
//! written to the canvas until `diagram: accept proposals`, which adds the proposed boxes and
//! arrows as normal ones in one write and then removes the proposal file, unless the agent wrote a
//! newer one in the meantime. A proposal file that is a symbolic link is refused.

use std::collections::{HashMap, HashSet};
use std::io::Read as _;
use std::path::{Path, PathBuf};

use bongos_diagram_model::draft::{DEFAULT_MAX_BOXES, parse_draft, validate};
use bongos_diagram_model::{CodeBinding, Diagram, Edge, Node};
use gpui::App;

use crate::layout_run::{self, RANKSEP};
use crate::store::disk::diagrams_dir;
use crate::store::edit::DiagramEdit;

/// The end of the name of a proposal file.
pub const SUFFIX: &str = ".proposed.json";

/// The `boundBy` of a binding an agent proposed.
pub const AGENT: &str = "agent";

/// The most a proposal file may hold, in bytes.
pub const MAX_BYTES: u64 = 1 << 20;

/// The file of the proposal for the diagram `slug` of the task in `task_dir`.
pub fn proposal_path(task_dir: &Path, slug: &str) -> PathBuf {
    diagrams_dir(task_dir).join(format!("{slug}{SUFFIX}"))
}

/// The slug of a proposal file name: `a.proposed.json` is `a`. `None` for a hidden file or another
/// name.
pub fn slug_of_proposal(name: &str) -> Option<&str> {
    if name.starts_with('.') {
        return None;
    }
    let slug = name.strip_suffix(SUFFIX)?;
    (!slug.is_empty()).then_some(slug)
}

/// A proposal that passed `validate`, ready to be shown and accepted.
#[derive(Clone, Debug, PartialEq)]
pub struct Merged {
    /// The proposed boxes, laid out below the canvas, with ids not used by the canvas.
    pub nodes: Vec<Node>,
    /// The proposed arrows, with ids not used by the canvas.
    pub edges: Vec<Edge>,
    /// The code bindings proposed for boxes the canvas has already, by box id.
    pub bindings: Vec<(String, CodeBinding)>,
    /// The text of the file these came from.
    pub text: String,
}

impl Merged {
    /// The ids of the proposed boxes.
    pub fn ids(&self) -> impl Iterator<Item = &str> {
        self.nodes.iter().map(|node| node.id.as_str())
    }

    /// The ids of the boxes of the canvas that get a proposed binding.
    pub fn bound_ids(&self) -> impl Iterator<Item = &str> {
        self.bindings.iter().map(|(id, _)| id.as_str())
    }

    /// `base` with the proposed boxes and arrows added; what the canvas shows beside the dimmed
    /// boxes. A box or arrow whose id `base` has by now is left out.
    pub fn shown_with(&self, base: &Diagram) -> Diagram {
        let mut shown = base.clone();
        for node in &mut shown.nodes {
            if let Some((_, code)) = self.bindings.iter().find(|(id, _)| *id == node.id) {
                let meta = node.bongos.get_or_insert_with(Default::default);
                meta.code = Some(code.clone());
                meta.bound_by = Some(AGENT.to_string());
            }
        }
        let taken: HashSet<&str> = base.nodes.iter().map(|node| node.id.as_str()).collect();
        shown.nodes.extend(
            self.nodes
                .iter()
                .filter(|node| !taken.contains(node.id.as_str()))
                .cloned(),
        );
        let taken: HashSet<&str> = base.edges.iter().map(|edge| edge.id.as_str()).collect();
        shown.edges.extend(
            self.edges
                .iter()
                .filter(|edge| !taken.contains(edge.id.as_str()))
                .cloned(),
        );
        shown
    }

    /// The edits that make the proposal part of the canvas.
    pub fn edits(&self) -> Vec<DiagramEdit> {
        let bindings = self.bindings.iter().flat_map(|(id, code)| {
            [
                DiagramEdit::Rebind {
                    id: id.clone(),
                    code: Some(code.clone()),
                },
                DiagramEdit::SetBoundBy {
                    id: id.clone(),
                    bound_by: None,
                },
            ]
        });
        bindings
            .chain(self.nodes.iter().cloned().map(DiagramEdit::AddNode))
            .chain(self.edges.iter().cloned().map(DiagramEdit::AddEdge))
            .collect()
    }
}

/// What a tab knows of the proposal for its diagram.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum ProposalState {
    /// There is no proposal file.
    #[default]
    None,
    /// The proposal is valid and shows dimmed.
    Valid(Merged),
    /// The proposal is not valid and is ignored: why, one line per fault.
    Invalid(Vec<String>),
}

impl ProposalState {
    /// What to tell the person about an ignored proposal.
    pub fn notice(&self) -> Option<String> {
        match self {
            Self::Invalid(reasons) => Some(format!(
                "The proposal for this diagram was ignored: {}",
                reasons.join("; ")
            )),
            Self::None | Self::Valid(_) => None,
        }
    }
}

/// Reads and checks the proposal for the diagram `slug` of the task in `task_dir` against the
/// canvas `base`; code paths are relative to `root`. [`ProposalState::None`] when there is no file.
pub fn load(task_dir: &Path, slug: &str, root: &Path, base: &Diagram) -> ProposalState {
    let path = proposal_path(task_dir, slug);
    match std::fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return ProposalState::Invalid(vec![
                "the proposal file is a symbolic link, which is not followed".to_string(),
            ]);
        }
        Ok(meta) if !meta.is_file() => {
            return ProposalState::Invalid(vec!["the proposal is not a file".to_string()]);
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return ProposalState::None,
        Err(error) => {
            return ProposalState::Invalid(vec![format!("the proposal cannot be read: {error}")]);
        }
    }
    let mut text = String::new();
    let read = std::fs::File::open(&path)
        .and_then(|file| file.take(MAX_BYTES + 1).read_to_string(&mut text));
    match read {
        Ok(_) if text.len() as u64 > MAX_BYTES => {
            return ProposalState::Invalid(vec![format!(
                "the proposal is larger than {MAX_BYTES} bytes"
            )]);
        }
        Ok(_) => {}
        Err(error) => {
            return ProposalState::Invalid(vec![format!("the proposal cannot be read: {error}")]);
        }
    }
    match check(&text, root, base) {
        Ok((nodes, edges, bindings)) => ProposalState::Valid(Merged {
            nodes,
            edges,
            bindings,
            text,
        }),
        Err(reasons) => ProposalState::Invalid(reasons),
    }
}

/// Validates `text` as a draft and places the diagram it builds below `base`, with ids that do
/// not clash with `base`.
fn check(text: &str, root: &Path, base: &Diagram) -> Result<Checked, Vec<String>> {
    let lines = |errors: Vec<bongos_diagram_model::draft::DraftError>| -> Vec<String> {
        errors.iter().map(ToString::to_string).collect()
    };
    let draft = parse_draft(text).map_err(lines)?;
    let mut proposed = validate(&draft, root, None, DEFAULT_MAX_BOXES).map_err(lines)?;
    layout_run::apply(&mut proposed)
        .map_err(|error| vec![format!("the proposal cannot be laid out: {error}")])?;
    let bindings = take_bindings(&mut proposed, base);
    let (nodes, edges) = place_below(proposed, base);
    Ok((nodes, edges, bindings))
}

/// What a proposal holds once checked: new boxes, new arrows, and bindings for existing boxes.
type Checked = (Vec<Node>, Vec<Edge>, Vec<(String, CodeBinding)>);

/// Takes the boxes of `proposed` that the canvas `base` has already and that carry a code binding
/// out of it, as bindings for those boxes. Arrows to them then point at the box of the canvas.
fn take_bindings(proposed: &mut Diagram, base: &Diagram) -> Vec<(String, CodeBinding)> {
    let existing: HashSet<&str> = base.nodes.iter().map(|node| node.id.as_str()).collect();
    let mut bindings = Vec::new();
    proposed.nodes.retain(|node| {
        let code = node.bongos.as_ref().and_then(|meta| meta.code.clone());
        match code {
            Some(code) if existing.contains(node.id.as_str()) => {
                bindings.push((node.id.clone(), code));
                false
            }
            _ => true,
        }
    });
    bindings
}

/// The boxes and arrows of `proposed`, moved below the boxes of `base` and renamed where their ids
/// are taken there.
fn place_below(proposed: Diagram, base: &Diagram) -> (Vec<Node>, Vec<Edge>) {
    let base_ids: HashSet<&str> = base.nodes.iter().map(|node| node.id.as_str()).collect();
    let mut used: HashSet<String> = proposed.nodes.iter().map(|node| node.id.clone()).collect();
    let mut renamed: HashMap<String, String> = HashMap::new();
    for node in &proposed.nodes {
        if !base_ids.contains(node.id.as_str()) {
            continue;
        }
        let new = (2..)
            .map(|n| format!("{}-{n}", node.id))
            .find(|candidate| !base_ids.contains(candidate.as_str()) && !used.contains(candidate))
            .expect("some suffix is free");
        used.insert(new.clone());
        renamed.insert(node.id.clone(), new);
    }
    let new_id = |id: &str| renamed.get(id).cloned().unwrap_or_else(|| id.to_string());

    let left = base.nodes.iter().map(Node::x).fold(f64::INFINITY, f64::min);
    let bottom = base
        .nodes
        .iter()
        .map(|node| node.y() + node.height())
        .fold(f64::NEG_INFINITY, f64::max);
    let (left, top) = if base.nodes.is_empty() {
        (0.0, 0.0)
    } else {
        (left, bottom + RANKSEP)
    };
    let min_x = proposed
        .nodes
        .iter()
        .map(Node::x)
        .fold(f64::INFINITY, f64::min);
    let min_y = proposed
        .nodes
        .iter()
        .map(Node::y)
        .fold(f64::INFINITY, f64::min);
    let (dx, dy) = if proposed.nodes.is_empty() {
        (0.0, 0.0)
    } else {
        (left - min_x, top - min_y)
    };

    let nodes = proposed
        .nodes
        .into_iter()
        .map(|mut node| {
            node.id = new_id(&node.id);
            node.x = serde_json::Number::from((node.x() + dx).round() as i64);
            node.y = serde_json::Number::from((node.y() + dy).round() as i64);
            if let Some(meta) = &mut node.bongos
                && let Some(parent) = &mut meta.parent
            {
                *parent = new_id(parent);
            }
            node
        })
        .collect();

    let edge_ids: HashSet<&str> = base.edges.iter().map(|edge| edge.id.as_str()).collect();
    let mut next = 1;
    let edges = proposed
        .edges
        .into_iter()
        .map(|mut edge| {
            if edge_ids.contains(edge.id.as_str()) {
                while edge_ids.contains(format!("e{next}").as_str()) {
                    next += 1;
                }
                edge.id = format!("e{next}");
                next += 1;
            }
            edge.from_node = new_id(&edge.from_node);
            edge.to_node = new_id(&edge.to_node);
            edge
        })
        .collect();
    (nodes, edges)
}

/// Registers this part of diagrams; nothing to register: the tab and the store call this module.
pub fn register(_cx: &mut App) {}

#[cfg(test)]
#[path = "proposals_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "proposals_view_tests.rs"]
mod view_tests;
