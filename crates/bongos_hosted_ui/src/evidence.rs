//! The window half of `github: show evidence`: the evidence record of a run, read fresh and shown
//! in full in the result buffer. The run is the one of a task picked from the tasks kept halted,
//! or one named.

use std::sync::Arc;

use bongos_hosted::alert_needs::HeldView;
use bongos_project_repo::ProjectRepo;
use gpui::{App, AppContext as _, Context, Task, Window};
use workspace::Workspace;

use crate::actions::open_result;
use crate::release::{NONE_HALTED, with_newline};

/// The title of the command's result buffer.
pub const EVIDENCE_TITLE: &str = "GitHub evidence";

/// What the command reads. `local_authority` and `held_read` block, so they run on a background
/// thread.
pub trait EvidenceSource: Send + Sync + 'static {
    /// Whether the project's shared writes are made in its own transaction (local authority).
    fn local_authority(&self) -> bool;
    /// The tasks kept halted, read fresh from the shared state.
    fn held_read(&self) -> Result<HeldView, String>;
    /// The evidence record of `run`, read fresh: its text, or `None` when none is recorded.
    fn evidence(&self, run: String, cx: &mut App) -> Task<Result<Option<String>, String>>;
}

/// The source over a project repository.
pub struct RepoEvidence {
    repo: ProjectRepo,
}

impl EvidenceSource for RepoEvidence {
    fn local_authority(&self) -> bool {
        smol::block_on(bongos_lanes::github_host::in_transaction(&self.repo))
    }

    fn held_read(&self) -> Result<HeldView, String> {
        smol::block_on(bongos_lanes::github_host::held_read(&self.repo))
            .map_err(|error| format!("reading the tasks kept halted: {error:#}"))
    }

    fn evidence(&self, run: String, cx: &mut App) -> Task<Result<Option<String>, String>> {
        let answer = bongos_lanes::github_host::evidence_from_window(self.repo.clone(), run, cx);
        cx.spawn(async move |_| answer.await.map_err(|error| format!("{error:#}")))
    }
}

/// The shared handle of a source.
pub type Source = Arc<dyn EvidenceSource>;

/// `github: show evidence` over the open projects, for `run` when it is named, else for the run of
/// a task picked from the tasks kept halted.
pub fn show_evidence(
    run: Option<String>,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(target) = crate::actions::hosted_target(workspace, window, cx) else {
        return;
    };
    let target = cx.spawn(async move |_, _| {
        target
            .await
            .map(|repo| Arc::new(RepoEvidence { repo }) as Source)
    });
    evidence_for(target, run, window, cx);
}

/// What the command says when no evidence is recorded for `run`.
pub fn not_found_text(run: &str) -> String {
    format!("no evidence is recorded for run {run}")
}

/// What the command says of a held task whose record names no run.
pub fn no_run_text(task: &str) -> String {
    format!("task {task} names no run, so no evidence can be read for it")
}

/// `github: show evidence` once `target` resolves to the source it reads (`None` when it may not
/// act, [`crate::actions::hosted_target`] having said why). With `run` named, that run's record;
/// else a fresh read of the tasks kept halted (with none, says so), a pick, and the record of the
/// picked task's run. The record shows in full, or that none is recorded. Nothing is written.
pub fn evidence_for(
    target: Task<Option<Source>>,
    run: Option<String>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    cx.spawn_in(window, async move |workspace, cx| {
        let open = |text: String, cx: &mut gpui::AsyncWindowContext| {
            workspace
                .update_in(cx, |workspace, window, cx| {
                    open_result(
                        EVIDENCE_TITLE.to_string(),
                        with_newline(text),
                        workspace,
                        window,
                        cx,
                    )
                })
                .ok();
        };
        let Some(source) = target.await else { return };
        let run = match run {
            Some(run) => run,
            None => {
                let for_read = source.clone();
                let read = cx
                    .background_spawn(async move { for_read.held_read() })
                    .await;
                let view = match read {
                    Ok(view) => view,
                    Err(text) => {
                        open(text, cx);
                        return;
                    }
                };
                if view.held.tasks.is_empty() {
                    let mut text = NONE_HALTED.to_string();
                    if view.held.unparsable {
                        text.push_str("\na task record did not parse; it may be one kept halted");
                    }
                    open(text, cx);
                    return;
                }
                let rows = crate::held_picker::evidence_rows(&view, None);
                let (tx, rx) = smol::channel::bounded(1);
                workspace
                    .update_in(cx, |workspace, window, cx| {
                        crate::held_picker::open_asking(
                            rows,
                            crate::held_picker::EVIDENCE_PLACEHOLDER,
                            tx,
                            workspace,
                            window,
                            cx,
                        )
                    })
                    .ok();
                let Ok(task) = rx.recv().await else { return };
                let run = view
                    .held
                    .tasks
                    .iter()
                    .find(|held| held.task == task)
                    .and_then(|held| held.run.as_ref())
                    .map(|run| run.run_id.clone());
                match run {
                    Some(run) => run,
                    None => {
                        open(no_run_text(&task), cx);
                        return;
                    }
                }
            }
        };
        let read = cx.update(|_, cx| source.evidence(run.clone(), cx));
        let Ok(read) = read else { return };
        let text = match read.await {
            Ok(Some(record)) => record,
            Ok(None) => not_found_text(&run),
            Err(text) => text,
        };
        open(text, cx);
    })
    .detach();
}
