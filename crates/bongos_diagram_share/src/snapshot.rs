//! The plain data of a diagram as it is shared.

use serde::{Deserialize, Serialize};

/// A diagram as it is shared, with its boxes and notes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SharedSnapshot {
    pub title: String,
    /// `"flow"` or another kind as written in the diagram; empty when it has none.
    pub kind: String,
    /// `"down"`, `"right"` and so on; empty when the diagram does not say.
    pub direction: String,
    pub boxes: Vec<ShareBox>,
    pub notes: Vec<ShareNote>,
    /// The labeled arrows of the diagram; an arrow without a label is not listed.
    pub arrows: Vec<ShareArrow>,
}

/// The text on one arrow of a shared diagram.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ShareArrow {
    pub id: String,
    pub label: String,
}

/// One box of a shared diagram.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ShareBox {
    pub id: String,
    pub label: String,
    pub text: String,
    pub binding: Option<ShareBinding>,
}

/// The code a box points at.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ShareBinding {
    pub path: String,
    pub start_line: u32,
    pub end_line: u32,
    /// A link to the code, when one is known.
    pub url: Option<String>,
}

/// The notes of a box, or of the whole diagram when `box_id` is `None`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ShareNote {
    pub box_id: Option<String>,
    pub sections: Vec<NoteSection>,
}

/// One section of a note.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NoteSection {
    pub heading: String,
    pub body: String,
    /// Whether an agent wrote it.
    pub agent: bool,
}

/// The colors of a shared diagram as CSS values; the fields match `CanvasColors`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ColorScheme {
    pub box_fill: String,
    pub header: String,
    pub border: String,
    pub edge: String,
    pub text: String,
    pub title_bar: String,
    pub icon: String,
    pub badge: String,
    pub binding_ok: String,
    pub binding_moved: String,
    pub binding_stale: String,
    pub selection: String,
    pub sticky: String,
    pub label_background: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_snapshot_constructs_and_clones_equal() {
        let snapshot = SharedSnapshot {
            title: "Flow".into(),
            boxes: vec![ShareBox {
                id: "a".into(),
                label: "A".into(),
                binding: Some(ShareBinding {
                    path: "a.rs".into(),
                    start_line: 1,
                    end_line: 2,
                    url: None,
                }),
                ..Default::default()
            }],
            notes: vec![ShareNote {
                box_id: None,
                sections: vec![NoteSection {
                    heading: "Why".into(),
                    body: "Because".into(),
                    agent: true,
                }],
            }],
            ..Default::default()
        };
        assert_eq!(snapshot.clone(), snapshot);
    }
}
