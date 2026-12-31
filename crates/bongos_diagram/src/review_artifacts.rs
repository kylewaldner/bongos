//! The glue between the review strip and diagrams. A diagram of a pull request is a review
//! artifact of the kind `diagram`: it is registered with the strip's kinds, recorded once the run
//! that made it succeeded, and marked stale with the other artifacts when the pull request's head
//! moves. A diagram tab opened for a task that has a Review tab hears the same head, so the boxes
//! bound to hunks of the pull request go stale without the file being replaced.

use std::path::Path;

use bongos_diagram_model::HunkRef;
use bongos_diagram_model::draft::{PrFiles, parse_draft};
use bongos_review::{ArtifactProvenance, ReviewSettings};
use bongos_review_ui::strip::{DIAGRAM, kind_of_output};
use bongos_review_ui::{ReviewArtifactKinds, ReviewEvent, ReviewSurface, ReviewView};
use bongos_workflow::{RunStatus, WorkflowEngine, WorkflowEvent};
use gpui::{App, Entity};
use settings::Settings as _;
use ui::IconName;

use crate::DiagramSettings;
use crate::generate::{Generation, failure_text, finish_against, root_of};
use crate::store::disk::canvas_key;
use crate::view::{DiagramView, task_dir_of};

/// The slug of the diagram the review workflow draws of a pull request.
pub const REVIEW_SLUG: &str = "pr-structure";

/// Registers the artifact kind `diagram` with the review strip and starts recording the diagram
/// of a review run that succeeded.
pub fn register(cx: &mut App) {
    ReviewArtifactKinds::register(DIAGRAM, IconName::ListTree, cx);
    WorkflowEngine::observe(cx, on_event);
}

/// Records the diagram of the pull request the run `run` of `workflow` made, when its file is in
/// `task_dir`, as an artifact of the Review tab `view`. The strip marks it stale when the head
/// moves. Returns whether there was a diagram file to record; a diagram already recorded stays as
/// it is.
pub fn record_diagram(
    view: &Entity<ReviewView>,
    task_dir: &Path,
    run: &str,
    workflow: &str,
    cx: &mut App,
) -> bool {
    let file = canvas_key(REVIEW_SLUG);
    if !task_dir.join(&file).is_file() {
        return false;
    }
    let Some(kind) = kind_of_output(&file) else {
        return false;
    };
    let (pr, head) = {
        let view = view.read(cx);
        (view.key(cx), view.head(cx).unwrap_or_default())
    };
    let provenance = ArtifactProvenance {
        run: run.to_string(),
        workflow: workflow.to_string(),
        pr,
        head,
        kind: kind.to_string(),
        file,
        stale_head: None,
        superseded: false,
    };
    view.update(cx, |view, cx| view.record_artifact(provenance, cx));
    true
}

/// The node of a review workflow that drafts the diagram of the pull request.
pub const DIAGRAM_NODE: &str = "diagram";

/// The request a pull request diagram is recorded as made from.
const REVIEW_PROMPT: &str = "Draw the structure of the pull request";

/// The pull request of the Review tab `view` as a draft's hunks are checked against it. The hunks
/// of the files the tab has loaded are the ones it shows; a file of the pull request it has not
/// loaded has no hunks to show, so the hunks the draft gives for it are taken as they are.
fn pr_files_for(view: &Entity<ReviewView>, draft_text: &str, cx: &App) -> Option<PrFiles> {
    let draft = parse_draft(draft_text).ok()?;
    let view = view.read(cx);
    let changed: Vec<String> = view.files(cx).into_iter().map(|file| file.path).collect();
    let mut hunks = Vec::new();
    for file in &changed {
        for hunk in view.hunks(file, cx) {
            hunks.push(HunkRef {
                path: file.clone(),
                side: "RIGHT".to_string(),
                new_start: hunk.new_range.start,
                new_len: hunk.new_range.end - hunk.new_range.start,
                extra: Default::default(),
            });
        }
    }
    for draft_hunk in draft.boxes.iter().flat_map(|b| b.hunks.iter().flatten()) {
        let unloaded = changed.contains(&draft_hunk.path)
            && !hunks.iter().any(|known| known.path == draft_hunk.path);
        if unloaded {
            hunks.push(HunkRef {
                path: draft_hunk.path.clone(),
                side: draft_hunk
                    .side
                    .clone()
                    .unwrap_or_else(|| "RIGHT".to_string()),
                new_start: draft_hunk.new_start,
                new_len: draft_hunk.new_len,
                extra: Default::default(),
            });
        }
    }
    Some(PrFiles {
        pr: serde_json::to_value(view.key(cx)).ok()?,
        head: view.head(cx).unwrap_or_default(),
        hunks,
    })
}

/// Turns the draft the node `diagram` of the run `run` delivered into `diagrams/pr-structure.canvas`
/// of `task_dir`, with the conversion `diagram: generate` uses. Returns whether the node ran, so
/// there is a draft of this run to read; the reasons of a draft that does not convert come back as
/// lines and nothing is written then.
pub fn convert_draft(
    view: &Entity<ReviewView>,
    task_id: &str,
    task_dir: &Path,
    root: &Path,
    run: &str,
    cx: &App,
) -> Result<(), Vec<String>> {
    let ran = cx
        .try_global::<WorkflowEngine>()
        .and_then(|engine| engine.lifecycle().state(run))
        .is_some_and(|state| {
            state
                .finished
                .iter()
                .any(|node| node.key.node == DIAGRAM_NODE && node.failure.is_none())
        });
    if !ran {
        return Err(Vec::new());
    }
    let generation = Generation {
        task_id: task_id.to_string(),
        task_dir: task_dir.to_path_buf(),
        root: root.to_path_buf(),
        slug: REVIEW_SLUG.to_string(),
        prompt: REVIEW_PROMPT.to_string(),
        scope: view.read(cx).key(cx).to_string(),
    };
    finish_against(&generation, run, None, &|text| pr_files_for(view, text, cx)).map(drop)
}

/// Hears a workflow event: a run of a review workflow that succeeded has its diagram drafted
/// into a canvas and recorded in the Review tab of its task. Does nothing while diagrams are off.
fn on_event(event: &WorkflowEvent, cx: &mut App) {
    let WorkflowEvent::Changed {
        run,
        task_id,
        state,
    } = event;
    if *state != RunStatus::Succeeded || !DiagramSettings::get_global(cx).enabled {
        return;
    }
    let Some(workflow) = cx
        .try_global::<WorkflowEngine>()
        .and_then(|engine| engine.lifecycle().record(run).map(|r| r.workflow.clone()))
    else {
        return;
    };
    if !ReviewSettings::get_global(cx).workflows.contains(&workflow) {
        return;
    }
    let Some(view) = ReviewSurface::for_task(task_id, cx) else {
        return;
    };
    let Some(task_dir) = task_dir_of(task_id, cx) else {
        return;
    };
    let Some(root) = root_of(task_id, cx) else {
        return;
    };
    // Only a diagram this run converted is recorded under it: a canvas an earlier run left stays
    // with that run.
    if let Err(reasons) = convert_draft(&view, task_id, &task_dir, &root, run, cx) {
        if !reasons.is_empty() {
            log::warn!("{}", failure_text(&reasons));
        }
        return;
    }
    record_diagram(&view, &task_dir, run, &workflow, cx);
}

/// Makes the diagram tab `diagram` follow the head of the pull request open in the Review tab of
/// its task, if there is one: the head it has now, and every head it moves to, is given to the
/// tab, which judges the boxes bound to hunks against it. Nothing is written to the diagram's
/// file. Does nothing when the task has no Review tab.
pub fn follow_head(diagram: &Entity<DiagramView>, cx: &mut App) {
    let task_id = diagram.read(cx).row().task_id;
    let Some(review) = ReviewSurface::for_task(&task_id, cx) else {
        return;
    };
    let key = review.read(cx).key(cx);
    if let Some(head) = review.read(cx).head(cx) {
        diagram.update(cx, |view, cx| view.set_pr_head(key.clone(), head, cx));
    }
    let diagram = diagram.downgrade();
    cx.subscribe(&review, move |_, event: &ReviewEvent, cx| {
        let ReviewEvent::HeadMoved { new, .. } = event else {
            return;
        };
        let (key, new) = (key.clone(), new.clone());
        diagram
            .update(cx, |view, cx| view.set_pr_head(key, new, cx))
            .ok();
    })
    .detach();
}

#[cfg(test)]
#[path = "review_artifacts_tests.rs"]
mod tests;
