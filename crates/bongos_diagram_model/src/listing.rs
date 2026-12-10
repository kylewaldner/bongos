//! What an agent reads of a diagram: every box with its id, title, kind, parent, code location,
//! binding state, hunks, note and the note's text, the edges, and the boxes that have no note. All
//! of it is plain data and strings; [`render`] turns it into text and nothing here reads a file.

use std::collections::HashMap;
use std::time::{Duration, SystemTime};

use bongos_review_model::Clock;

use crate::format::{Diagram, Node};
use crate::notes::{NoteHeader, civil_date};

/// The facts about the note of one box that the file system knows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NoteFacts {
    /// The path of the note relative to the task's directory.
    pub path: String,
    /// When the note was last modified, as [`format_time`] writes it; `None` when unknown.
    pub modified: Option<String>,
    /// The whole text of the note.
    pub text: String,
}

/// One box of a [`DiagramListing`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxEntry {
    pub id: String,
    pub title: String,
    /// What the box stands for (`function`, `class`, ...), or its type when it has no kind.
    pub kind: String,
    /// The id of the group box it is inside.
    pub parent: Option<String>,
    /// The bound code as `path:start-end`.
    pub location: Option<String>,
    /// The bound hunks, each as the header of a note writes it.
    pub hunks: Vec<String>,
    /// `ok`, `moved` or `stale` for bound code, `hunks` for a box bound to hunks only, `unbound`
    /// otherwise.
    pub binding: String,
    pub note: Option<NoteFacts>,
}

/// One arrow of a [`DiagramListing`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EdgeEntry {
    pub from: String,
    pub to: String,
    pub label: Option<String>,
    pub style: Option<String>,
}

/// A diagram as an agent reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiagramListing {
    pub slug: String,
    /// False when the task has no such diagram: the listing is then the normal "no diagrams"
    /// answer, with no boxes.
    pub found: bool,
    pub boxes: Vec<BoxEntry>,
    pub edges: Vec<EdgeEntry>,
}

impl DiagramListing {
    /// The listing of a diagram the task does not have.
    pub fn none(slug: &str) -> Self {
        Self {
            slug: slug.to_string(),
            found: false,
            boxes: Vec::new(),
            edges: Vec::new(),
        }
    }

    /// The ids of the boxes that have no note, in the order of the diagram.
    pub fn without_notes(&self) -> Vec<&str> {
        self.boxes
            .iter()
            .filter(|entry| entry.note.is_none())
            .map(|entry| entry.id.as_str())
            .collect()
    }
}

/// A clock that reads one fixed time.
struct At(SystemTime);

impl Clock for At {
    fn now(&self) -> SystemTime {
        self.0
    }
}

/// `YYYY-MM-DD HH:MM:SS UTC` for `seconds` after the Unix epoch.
pub fn format_time(seconds: u64) -> String {
    let time = SystemTime::UNIX_EPOCH
        .checked_add(Duration::from_secs(seconds))
        .unwrap_or(SystemTime::UNIX_EPOCH);
    let day = civil_date(&At(time));
    let of_day = seconds % 86_400;
    format!(
        "{day} {:02}:{:02}:{:02} UTC",
        of_day / 3_600,
        of_day % 3_600 / 60,
        of_day % 60
    )
}

fn binding_of(node: &Node) -> String {
    let meta = node.bongos.as_ref();
    if let Some(code) = meta.and_then(|meta| meta.code.as_ref()) {
        code.state().as_str().to_string()
    } else if meta.is_some_and(|meta| meta.hunks.is_some()) {
        "hunks".to_string()
    } else {
        "unbound".to_string()
    }
}

/// The listing of `diagram`, the diagram `slug`; `notes` holds the note of each box by box id.
pub fn build(slug: &str, diagram: &Diagram, notes: &HashMap<String, NoteFacts>) -> DiagramListing {
    let boxes = diagram
        .nodes
        .iter()
        .map(|node| {
            let meta = node.bongos.as_ref();
            let header = NoteHeader::for_node("", node);
            let title = node.title();
            BoxEntry {
                id: node.id.clone(),
                title: if title.is_empty() {
                    node.id.clone()
                } else {
                    title
                },
                kind: meta
                    .and_then(|meta| meta.kind.as_ref())
                    .map_or_else(|| node.node_type.as_str(), |kind| kind.as_str())
                    .to_string(),
                parent: meta.and_then(|meta| meta.parent.clone()),
                location: header
                    .code
                    .map(|(path, start, end)| format!("{path}:{start}-{end}")),
                hunks: header.hunks,
                binding: binding_of(node),
                note: notes.get(&node.id).cloned(),
            }
        })
        .collect();
    let edges = diagram
        .edges
        .iter()
        .map(|edge| EdgeEntry {
            from: edge.from_node.clone(),
            to: edge.to_node.clone(),
            label: Some(edge.label_text().to_string()).filter(|label| !label.is_empty()),
            style: edge
                .bongos
                .as_ref()
                .and_then(|meta| meta.style.as_ref())
                .map(|style| style.as_str().to_string()),
        })
        .collect();
    DiagramListing {
        slug: slug.to_string(),
        found: true,
        boxes,
        edges,
    }
}

/// The text of a listing, for an agent to read.
pub fn render(listing: &DiagramListing) -> String {
    if !listing.found {
        return format!("No diagrams: this task has no diagram {}.\n", listing.slug);
    }
    let mut out = format!(
        "Diagram {}: {} boxes, {} edges\n\n## Boxes\n",
        listing.slug,
        listing.boxes.len(),
        listing.edges.len()
    );
    for entry in &listing.boxes {
        out.push_str(&format!(
            "\n### {} (id: {})\nkind: {}\n",
            entry.title, entry.id, entry.kind
        ));
        if let Some(parent) = &entry.parent {
            out.push_str(&format!("parent: {parent}\n"));
        }
        if let Some(location) = &entry.location {
            out.push_str(&format!("location: {location}\n"));
        }
        for hunk in &entry.hunks {
            out.push_str(&format!("hunk: {hunk}\n"));
        }
        out.push_str(&format!("binding: {}\n", entry.binding));
        match &entry.note {
            Some(note) => {
                out.push_str(&format!("note: {}\n", note.path));
                if let Some(modified) = &note.modified {
                    out.push_str(&format!("modified: {modified}\n"));
                }
                out.push_str("text:\n");
                for line in note.text.lines() {
                    out.push_str("    ");
                    out.push_str(line);
                    out.push('\n');
                }
            }
            None => out.push_str("note: none\n"),
        }
    }
    out.push_str("\n## Edges\n");
    if listing.edges.is_empty() {
        out.push_str("none\n");
    }
    for edge in &listing.edges {
        let detail: Vec<&str> = [edge.label.as_deref(), edge.style.as_deref()]
            .into_iter()
            .flatten()
            .collect();
        if detail.is_empty() {
            out.push_str(&format!("{} -> {}\n", edge.from, edge.to));
        } else {
            out.push_str(&format!(
                "{} -> {} ({})\n",
                edge.from,
                edge.to,
                detail.join(", ")
            ));
        }
    }
    out.push_str("\n## Boxes without notes\n");
    let without = listing.without_notes();
    if without.is_empty() {
        out.push_str("none\n");
    } else {
        for id in without {
            out.push_str(&format!("{id}\n"));
        }
    }
    out
}

#[cfg(test)]
#[path = "listing_tests.rs"]
mod tests;
