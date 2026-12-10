//! The undo history of a diagram: a tree of steps. Each step holds the edits that made it
//! (`forward`) and the edits that take it back (`inverse`, from [`invert_all`](super::store::edit::invert_all)),
//! and the history is only a record of them: it holds no diagram. Undo and redo apply a step's edits
//! to the diagram they are given, which the caller has just read from the file, so what another tool
//! changed in the meantime stays.
//!
//! An action after an undo starts a new branch and keeps the old one, which stays reachable: redo
//! follows the child that was last visited or made, and [`History::children`] lists the others for a
//! pick list. An undo or redo that the diagram refuses (a box it needs is gone, or an arrow was
//! drawn to a box the step would remove) changes neither the diagram nor the tree.

use std::fmt;

use bongos_diagram_model::Diagram;

use super::store::edit::{DiagramEdit, EditError, apply_all};

/// A step of a [`History`]. The root, the state before any step, is [`History::ROOT`].
pub type StepId = usize;

/// What an undo or redo did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UndoStep {
    /// The label of the step that was undone or redone.
    pub label: String,
    /// The step the history is at now.
    pub now: StepId,
}

/// Why an undo or redo did nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HistoryError {
    /// The history is at its root.
    NothingToUndo,
    /// The current step has no child to redo.
    NothingToRedo,
    /// The diagram refused the edits of the step labeled `label`.
    Refused { label: String, reason: EditError },
}

impl fmt::Display for HistoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HistoryError::NothingToUndo => write!(f, "nothing to undo"),
            HistoryError::NothingToRedo => write!(f, "nothing to redo"),
            HistoryError::Refused { label, reason } => {
                write!(f, "cannot change \"{label}\": {reason}")
            }
        }
    }
}

impl std::error::Error for HistoryError {}

#[derive(Clone, Debug)]
struct Step {
    label: String,
    forward: Vec<DiagramEdit>,
    inverse: Vec<DiagramEdit>,
    parent: Option<StepId>,
    children: Vec<StepId>,
    /// The child redo goes to: the last one made or undone from.
    redo: Option<StepId>,
}

/// The tree of steps and where the diagram is in it.
#[derive(Clone, Debug)]
pub struct History {
    steps: Vec<Step>,
    current: StepId,
}

impl Default for History {
    fn default() -> Self {
        Self::new()
    }
}

impl History {
    /// The state before any step.
    pub const ROOT: StepId = 0;

    /// An empty history, at its root.
    pub fn new() -> Self {
        Self {
            steps: vec![Step {
                label: String::new(),
                forward: Vec::new(),
                inverse: Vec::new(),
                parent: None,
                children: Vec::new(),
                redo: None,
            }],
            current: Self::ROOT,
        }
    }

    /// Records a step done after the current one and moves to it. After an undo this starts a new
    /// branch; the old one is kept. Returns the new step.
    ///
    /// `forward` should come from [`guard_all`](super::store::edit::guard_all), so that redoing a
    /// delete refuses, rather than deletes, an arrow drawn to the box since.
    pub fn record(
        &mut self,
        label: impl Into<String>,
        forward: Vec<DiagramEdit>,
        inverse: Vec<DiagramEdit>,
    ) -> StepId {
        let id = self.steps.len();
        self.steps.push(Step {
            label: label.into(),
            forward,
            inverse,
            parent: Some(self.current),
            children: Vec::new(),
            redo: None,
        });
        let parent = &mut self.steps[self.current];
        parent.children.push(id);
        parent.redo = Some(id);
        self.current = id;
        id
    }

    /// Takes back the current step by applying its inverse to `diagram`, the diagram as it is now,
    /// and moves to its parent. On an error `diagram` and the history are unchanged.
    pub fn undo(&mut self, diagram: &mut Diagram) -> Result<UndoStep, HistoryError> {
        let current = self.current;
        let step = &self.steps[current];
        let Some(parent) = step.parent else {
            return Err(HistoryError::NothingToUndo);
        };
        apply_all(diagram, &step.inverse).map_err(|reason| HistoryError::Refused {
            label: step.label.clone(),
            reason,
        })?;
        let label = step.label.clone();
        self.steps[parent].redo = Some(current);
        self.current = parent;
        Ok(UndoStep { label, now: parent })
    }

    /// Does again the step that was last visited or made after the current one, by applying its
    /// forward edits to `diagram`, and moves to it. On an error `diagram` and the history are
    /// unchanged.
    pub fn redo(&mut self, diagram: &mut Diagram) -> Result<UndoStep, HistoryError> {
        let Some(next) = self.steps[self.current].redo else {
            return Err(HistoryError::NothingToRedo);
        };
        let step = &self.steps[next];
        apply_all(diagram, &step.forward).map_err(|reason| HistoryError::Refused {
            label: step.label.clone(),
            reason,
        })?;
        let label = step.label.clone();
        self.current = next;
        Ok(UndoStep { label, now: next })
    }

    /// Makes redo follow `child` from its parent, to go down another branch. False when `child` is
    /// the root or does not exist.
    pub fn choose_branch(&mut self, child: StepId) -> bool {
        let Some(parent) = self.parent(child) else {
            return false;
        };
        self.steps[parent].redo = Some(child);
        true
    }

    /// The step the history is at.
    pub fn current(&self) -> StepId {
        self.current
    }

    /// The label of a step; empty for the root and for a step that does not exist.
    pub fn label(&self, step: StepId) -> &str {
        self.steps.get(step).map_or("", |step| step.label.as_str())
    }

    /// The step before `step`; `None` for the root.
    pub fn parent(&self, step: StepId) -> Option<StepId> {
        self.steps.get(step).and_then(|step| step.parent)
    }

    /// The edits that made `step`; empty for the root and for a step that does not exist.
    pub fn forward(&self, step: StepId) -> &[DiagramEdit] {
        self.steps
            .get(step)
            .map_or(&[], |step| step.forward.as_slice())
    }

    /// The edits that take `step` back; empty for the root and for a step that does not exist.
    pub fn inverse(&self, step: StepId) -> &[DiagramEdit] {
        self.steps
            .get(step)
            .map_or(&[], |step| step.inverse.as_slice())
    }

    /// The steps made directly after `step`, oldest first: the branches to pick from.
    pub fn children(&self, step: StepId) -> &[StepId] {
        self.steps
            .get(step)
            .map_or(&[], |step| step.children.as_slice())
    }

    /// The step redo goes to from `step`.
    pub fn redo_target(&self, step: StepId) -> Option<StepId> {
        self.steps.get(step).and_then(|step| step.redo)
    }

    /// How many steps lie between the root and `step`; 0 for the root.
    pub fn depth(&self, step: StepId) -> usize {
        let mut depth = 0;
        let mut at = step;
        while let Some(parent) = self.parent(at) {
            depth += 1;
            at = parent;
        }
        depth
    }

    /// The label of the step an undo would take back.
    pub fn undo_label(&self) -> Option<&str> {
        self.parent(self.current).map(|_| self.label(self.current))
    }

    /// The label of the step a redo would do again.
    pub fn redo_label(&self) -> Option<&str> {
        self.redo_target(self.current).map(|step| self.label(step))
    }

    /// How many steps there are, the root not counted.
    pub fn len(&self) -> usize {
        self.steps.len() - 1
    }

    /// Whether no step was ever recorded.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
#[path = "history_tests.rs"]
mod tests;
