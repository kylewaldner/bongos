//! Offers to add a dependency edge the text of a proposal hints at. A todo or task text that names
//! another task of the project (see `bongos_work_model::mentions`) yields an offer to add
//! `after <slug path>` under the task, unless the pair is already joined. Nothing is changed unless
//! the offer is accepted: [`insertion`] gives the text the accept inserts, and the proposal is
//! validated again after it. Offers exist only while `work.cross_task_edges` is on.

use std::collections::HashSet;

use bongos_work_model::deps::DepGraph;
use bongos_work_model::mentions::{self, MentionTarget};
use bongos_work_model::rules::Place;
use bongos_work_model::store::WorkTree;

use crate::grammar::{Node, Parsed};

/// The preview line of every offer starts with this.
pub const OFFER_PREFIX: &str = "offer: add edge: ";

/// One offered edge: the task line of the proposal it goes under and the task it names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offer {
    /// The 1-based line of the task line in the proposal.
    pub line: usize,
    /// The label of that task, to tell a stale offer from a current one.
    pub label: String,
    /// The id of the task named.
    pub target: String,
    /// Slugs from the project's top-level task down, joined "/".
    pub slug_path: String,
    /// Goals from the project's top-level task down, joined " / ".
    pub display_path: String,
}

impl Offer {
    /// The line of the proposal the accept adds, without its indent.
    pub fn edge_line(&self) -> String {
        format!("after {}", self.slug_path)
    }

    /// The line of the preview.
    pub fn preview_line(&self) -> String {
        format!(
            "{OFFER_PREFIX}{} (names {})",
            self.edge_line(),
            self.display_path
        )
    }
}

/// The offers of `parsed`, in file order, for a proposal whose root is a task of `tree`. Empty
/// while `cross_task_edges` is false.
pub fn offers(parsed: &Parsed, tree: &WorkTree, cross_task_edges: bool) -> Vec<Offer> {
    let mut found = Vec::new();
    if !cross_task_edges {
        return found;
    }
    let Some(root_id) = parsed.root.attributes.id.as_deref().or(parsed
        .header
        .for_task
        .as_ref()
        .map(|task| task.value.as_str()))
    else {
        return found;
    };
    let Some(place) = Place::locate(tree, root_id).ok() else {
        return found;
    };
    let Some(project) = place.project else {
        return found;
    };
    let graph = DepGraph::from_project(&project.task);
    let root_path = graph.slug_path(root_id);
    let top = project.task.id();
    let mut excluded: HashSet<&str> = HashSet::from([root_id]);
    excluded.extend(top);
    excluded.extend(place.ancestors.iter().filter_map(|task| task.id()));
    let targets: Vec<MentionTarget> = graph
        .ids()
        .filter(|id| {
            !excluded.contains(id) && !graph.slug_path(id).starts_with(&format!("{root_path}/"))
        })
        .map(|id| {
            MentionTarget::new(
                id,
                Some(&graph.display_path(id)),
                Some(&graph.slug_path(id)),
                tree.task_by_id(id).map(|task| task.goal()),
            )
        })
        .collect();
    walk(&parsed.root, Some(root_id), &graph, &targets, &mut found);
    found
}

fn walk(
    node: &Node,
    anchor: Option<&str>,
    graph: &DepGraph,
    targets: &[MentionTarget],
    found: &mut Vec<Offer>,
) {
    if node.attributes.drop {
        return;
    }
    let anchor = node.attributes.id.as_deref().or(anchor);
    let texts =
        std::iter::once(node.goal.as_str()).chain(node.todos.iter().map(|todo| todo.name.as_str()));
    let mut named: Vec<String> = Vec::new();
    for text in texts {
        for mention in mentions::find(text, targets) {
            if !named.contains(&mention.target) {
                named.push(mention.target);
            }
        }
    }
    for target in named {
        let slug_path = graph.slug_path(&target);
        let joined = anchor.is_some_and(|anchor| {
            graph.waits_for(anchor, &target) || graph.waits_for(&target, anchor)
        });
        let listed = node
            .edges
            .iter()
            .any(|edge| edge.target.join("/") == slug_path);
        if joined || listed {
            continue;
        }
        found.push(Offer {
            line: node.line,
            label: node.label.clone(),
            display_path: graph.display_path(&target),
            slug_path,
            target,
        });
    }
    for child in &node.children {
        walk(child, anchor, graph, targets, found);
    }
}

/// The preview lines of `offers`, one each.
pub fn offer_lines(offers: &[Offer]) -> Vec<String> {
    offers.iter().map(Offer::preview_line).collect()
}

/// Where in `text` the accept of `offer` inserts, and what: the byte offset just after the task
/// line, and the edge line indented one level under it, ending with a newline. `None` when the
/// task line is no longer where the offer saw it (the text changed). Nothing else of `text`
/// moves, so the header lines (`edges across` too) stay as they are.
pub fn insertion(text: &str, offer: &Offer) -> Option<(usize, String)> {
    let mut offset = 0;
    for (index, line) in text.split_inclusive('\n').enumerate() {
        offset += line.len();
        if index + 1 != offer.line {
            continue;
        }
        let body = line.trim_end_matches(['\n', '\r']);
        let rest = body.trim_start();
        let is_task = rest
            .strip_prefix("task ")
            .is_some_and(|rest| rest.starts_with(&format!("{}:", offer.label)));
        if !is_task {
            return None;
        }
        let indent = &body[..body.len() - rest.len()];
        let mut added = String::new();
        if !line.ends_with('\n') {
            added.push('\n');
        }
        added.push_str(&format!("{indent}  {}\n", offer.edge_line()));
        return Some((offset, added));
    }
    None
}

/// `text` with the edge of `offer` added; `None` as for [`insertion`].
pub fn accept(text: &str, offer: &Offer) -> Option<String> {
    let (offset, added) = insertion(text, offer)?;
    let mut out = text.to_string();
    out.insert_str(offset, &added);
    Some(out)
}
