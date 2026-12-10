//! The commit funnel: every change of a freeform diagram goes through [`commit`]. One user action
//! is one batch of edits, one write to the store and one step of the history.
//!
//! [`commit`] computes the inverse of the edits against the diagram shown, records a step in the
//! history of the diagram, shows the result at once and sends the batch to
//! [`DiagramStore::edit`](crate::store::DiagramStore::edit). The step's `forward` is the guarded
//! form of the edits (a delete of a box refuses, on redo, when an arrow was drawn to it since). A
//! write that fails keeps the edit on screen with the error banner of the tab and the store keeps
//! it pending, so the next commit, or the retry button of the banner ([`retry`]), tries it again;
//! the history step stays.
//!
//! The history of a diagram is kept in a global keyed by the task directory and the slug, so two
//! tabs on one diagram share it. It is not saved.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use bongos_diagram_model::Diagram;
use gpui::{AnyElement, App, Context, Div, Global};

use crate::history::{History, StepId};
use crate::store::disk::WriteFailure;
use crate::store::edit::{DiagramEdit, EditError, apply_all, guard_all, invert_all};
use crate::view::DiagramView;

/// A batch that is shown but whose write has not gone through.
#[derive(Clone, Debug)]
struct Unwritten {
    id: u64,
    edits: Vec<DiagramEdit>,
}

/// What every freeform tab keeps of the funnel: the batches shown and not written yet.
#[derive(Default)]
pub struct State {
    unwritten: Vec<Unwritten>,
    next: u64,
}

impl State {
    /// How many batches are shown and not written yet.
    pub fn unwritten(&self) -> usize {
        self.unwritten.len()
    }

    /// `diagram` with the batches not written yet applied, oldest first. A batch that does not
    /// apply is skipped: it was written already (the store's diagram has it) or no longer fits.
    pub fn with_unwritten(&self, diagram: Arc<Diagram>) -> Arc<Diagram> {
        let mut shown = diagram;
        for batch in &self.unwritten {
            let mut next = (*shown).clone();
            if apply_all(&mut next, &batch.edits).is_ok() {
                shown = Arc::new(next);
            }
        }
        shown
    }
}

/// The histories of the diagrams opened this session.
#[derive(Default)]
struct Histories(HashMap<(PathBuf, String), Rc<RefCell<History>>>);

impl Global for Histories {}

/// The history of the diagram `slug` of the task in `task_dir`, shared by every tab on it.
pub fn history(task_dir: &Path, slug: &str, cx: &mut App) -> Rc<RefCell<History>> {
    cx.default_global::<Histories>()
        .0
        .entry((task_dir.to_path_buf(), slug.to_string()))
        .or_default()
        .clone()
}

/// How many writes of changes are in flight per diagram, from every tab: commits and their retries.
#[derive(Default)]
struct Writing(HashMap<(PathBuf, String), usize>);

impl Global for Writing {}

/// Whether a change of the diagram `slug` of the task in `task_dir` is being written, from any tab.
/// An undo waits for it: the write may still fail and come back as a pending change.
pub fn is_writing(task_dir: &Path, slug: &str, cx: &mut App) -> bool {
    cx.default_global::<Writing>()
        .0
        .get(&(task_dir.to_path_buf(), slug.to_string()))
        .is_some_and(|count| *count > 0)
}

fn start_writing(keys: &[(PathBuf, String)], cx: &mut App) {
    let writing = &mut cx.default_global::<Writing>().0;
    for key in keys {
        *writing.entry(key.clone()).or_default() += 1;
    }
}

fn end_writing(keys: &[(PathBuf, String)], cx: &mut App) {
    let writing = &mut cx.default_global::<Writing>().0;
    for key in keys {
        if let Some(count) = writing.get_mut(key) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                writing.remove(key);
            }
        }
    }
}

/// Registers this part at start-up.
pub fn register(cx: &mut App) {
    cx.default_global::<Histories>();
    cx.default_global::<Writing>();
}

/// Adds this part's actions and listeners to the root `div` of a freeform tab.
pub fn bind(root: Div, _cx: &Context<DiagramView>) -> Div {
    root
}

/// What this part adds to the paint of a freeform tab.
pub fn overlay(_view: &DiagramView, _cx: &Context<DiagramView>) -> Option<AnyElement> {
    None
}

/// Does `edits` as one user action named `label`: records one history step, shows the result and
/// writes one batch. An error means the edits do not fit the diagram shown; nothing changed then.
pub fn commit(
    view: &mut DiagramView,
    label: &str,
    edits: Vec<DiagramEdit>,
    cx: &mut Context<DiagramView>,
) -> Result<StepId, EditError> {
    let Some(before) = view.shown().cloned() else {
        return Err(EditError::NoItem("the diagram is not loaded".to_string()));
    };
    let (task_dir, slug) = (view.task_dir().clone(), view.row().slug);
    // An undo or redo being written changes the file under the diagram shown: a step computed now
    // would not fit the history once it lands.
    if super::undo::is_moving(&task_dir, &slug, cx) {
        view.error = Some(super::undo::STILL_SAVING.to_string());
        cx.notify();
        return Err(EditError::Saving);
    }
    let inverse = invert_all(&edits, &before)?;
    let forward = guard_all(&edits, &before)?;
    // Check the edits fit before anything is recorded or shown.
    apply_all(&mut (*before).clone(), &forward)?;

    let step = history(&task_dir, &slug, cx)
        .borrow_mut()
        .record(label, forward.clone(), inverse);

    let id = view.freeform.commit.next;
    view.freeform.commit.next += 1;
    view.freeform.commit.unwritten.push(Unwritten {
        id,
        edits: forward.clone(),
    });
    view.rebuild(cx);

    let store = view.store.clone();
    let (retry, write) = store.update(cx, |store, cx| {
        let pending = store.pending(&task_dir).to_vec();
        let retry = (!pending.is_empty()).then(|| (pending, store.retry_pending(&task_dir, cx)));
        (retry, store.edit(&task_dir, &slug, forward, cx))
    });
    let mut keys = writing_keys(&task_dir, retry.as_ref().map(|(pending, _)| pending));
    keys.push((task_dir.clone(), slug.clone()));
    start_writing(&keys, cx);
    cx.spawn(async move |this, cx| {
        let retried = match retry {
            Some((pending, retry)) => Some((pending, retry.await)),
            None => None,
        };
        let written = write.await;
        cx.update(|cx| end_writing(&keys, cx));
        this.update(cx, |view, cx| {
            finish(view, retried, Some((id, written)), cx)
        })
        .ok();
    })
    .detach();
    Ok(step)
}

/// The diagrams of `pending`, one entry per batch, for [`start_writing`].
fn writing_keys(
    task_dir: &Path,
    pending: Option<&Vec<crate::store::PendingEdit>>,
) -> Vec<(PathBuf, String)> {
    pending
        .into_iter()
        .flatten()
        .map(|pending| (task_dir.to_path_buf(), pending.slug.clone()))
        .collect()
}

type Retried = (
    Vec<crate::store::PendingEdit>,
    Vec<Result<Arc<Diagram>, WriteFailure>>,
);

/// Sends the batches the store keeps pending again, as the error banner's retry button does. The
/// batches stay shown while they fail. False when nothing is pending, so nothing was sent.
pub fn retry(view: &mut DiagramView, cx: &mut Context<DiagramView>) -> bool {
    let task_dir = view.task_dir().clone();
    let store = view.store.clone();
    let (pending, results) = store.update(cx, |store, cx| {
        let pending = store.pending(&task_dir).to_vec();
        let results = (!pending.is_empty()).then(|| store.retry_pending(&task_dir, cx));
        (pending, results)
    });
    let Some(results) = results else {
        return false;
    };
    let keys = writing_keys(&task_dir, Some(&pending));
    start_writing(&keys, cx);
    cx.spawn(async move |this, cx| {
        let results = results.await;
        cx.update(|cx| end_writing(&keys, cx));
        this.update(cx, |view, cx| {
            finish(view, Some((pending, results)), None, cx)
        })
        .ok();
    })
    .detach();
    true
}

/// A write is over: a batch that went through, or that no retry would change, is not shown on top
/// of the file any more; one that failed stays shown, with the banner.
fn finish(
    view: &mut DiagramView,
    retried: Option<Retried>,
    written: Option<(u64, Result<Arc<Diagram>, WriteFailure>)>,
    cx: &mut Context<DiagramView>,
) {
    let settled = |result: &Result<Arc<Diagram>, WriteFailure>| !matches!(result, Err(error) if !matches!(error, WriteFailure::Edit(_)));
    let mut failure = None;
    if let Some((pending, results)) = retried {
        for (pending, result) in pending.iter().zip(&results) {
            if pending.slug == view.row().slug && settled(result) {
                let at = view
                    .freeform
                    .commit
                    .unwritten
                    .iter()
                    .position(|batch| batch.edits == pending.edits);
                if let Some(at) = at {
                    view.freeform.commit.unwritten.remove(at);
                }
            }
        }
        failure = results.into_iter().find_map(Result::err);
    }
    if let Some((id, written)) = written {
        if settled(&written) {
            view.freeform
                .commit
                .unwritten
                .retain(|batch| batch.id != id);
        }
        if let Err(error) = written {
            failure = Some(error);
        }
    }
    view.error = failure.map(|error| match error {
        WriteFailure::Edit(_) => format!("Could not save the diagram: {error}"),
        _ => format!(
            "Could not save the diagram: {error}. The change stays and is tried again with the next edit"
        ),
    });
    view.rebuild(cx);
}
