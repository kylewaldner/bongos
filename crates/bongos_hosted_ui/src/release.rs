//! The window half of `github: release task`: a fresh read of the tasks kept halted, a pick, a
//! confirmation, an optional reason, and one release through the shared write the command line's
//! `github release` makes.

use std::sync::Arc;

use bongos_hosted::alert_needs::HeldView;
use bongos_hosted_model::acted::{ActedBy, Actor};
use bongos_project_repo::ProjectRepo;
use bongos_work_model::AuthorKind;
use gpui::{App, AppContext as _, Context, PromptButton, Task, Window};
use workspace::Workspace;

use crate::actions::open_result;

/// The title of the command's result buffer.
pub const RELEASE_TITLE: &str = "GitHub release task";

/// What the command says when no task is kept halted.
pub const NONE_HALTED: &str = "no task is kept halted";

/// The sentence the confirmation ends with.
pub const RELEASE_SENTENCE: &str =
    "A lane takes it again as any released task. Its halted note is removed.";

/// The third choice of the confirmation: read the task's evidence instead of deciding.
pub const SHOW_EVIDENCE: &str = "Show evidence";

/// The title of the line that asks for a reason.
pub const REASON_TITLE: &str = "Reason for the release (optional)";

/// What the command reads and writes. `local_authority` and `held_read` block, so they run on a
/// background thread.
pub trait ReleaseSource: Send + Sync + 'static {
    /// Whether the project's shared writes are made in its own transaction (local authority).
    fn local_authority(&self) -> bool;
    /// The tasks kept halted, read fresh from the shared state.
    fn held_read(&self) -> Result<HeldView, String>;
    /// The clock, in unix seconds, for the time of the release.
    fn now(&self) -> u64;
    /// Releases `task` as `acted`: the answer's text, or the refusal's.
    fn release(&self, task: String, acted: ActedBy, cx: &mut App) -> Task<Result<String, String>>;
}

/// The source over a project repository.
pub struct RepoRelease {
    repo: ProjectRepo,
}

impl ReleaseSource for RepoRelease {
    fn local_authority(&self) -> bool {
        smol::block_on(bongos_lanes::github_host::in_transaction(&self.repo))
    }

    fn held_read(&self) -> Result<HeldView, String> {
        smol::block_on(bongos_lanes::github_host::held_read(&self.repo))
            .map_err(|error| format!("reading the tasks kept halted: {error:#}"))
    }

    fn now(&self) -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs())
    }

    fn release(&self, task: String, acted: ActedBy, cx: &mut App) -> Task<Result<String, String>> {
        let answer =
            bongos_lanes::github_host::release_from_window(self.repo.clone(), task, acted, cx);
        cx.spawn(async move |_| match answer.await {
            Ok(value) => Ok(value["message"].as_str().unwrap_or_default().to_string()),
            Err(error) => Err(format!("{error:#}")),
        })
    }
}

/// The shared handle of a source.
pub type Source = Arc<dyn ReleaseSource>;

/// `github: release task` over the open projects, offering `given` first.
pub fn release_task(
    given: Option<String>,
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
            .map(|repo| Arc::new(RepoRelease { repo }) as Source)
    });
    release_for(target, given, window, cx);
}

/// The confirmation of releasing `task` over the open projects, no list first.
pub fn release_confirming(
    task: String,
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
            .map(|repo| Arc::new(RepoRelease { repo }) as Source)
    });
    release_confirming_for(target, task, window, cx);
}

/// The actor of the person at the keyboard of `window`, as `github: switch` takes its author.
pub(crate) fn actor_at_keyboard(window: &Window, cx: &App) -> Actor {
    let author = bongos_work_model::commands::Context::at_keyboard(
        bongos_work_model::PersonAtKeyboard::from_action(window, cx),
    )
    .author;
    match author.kind() {
        AuthorKind::Person => Actor::Person { name: author.name },
        AuthorKind::Agent => Actor::Agent { name: author.name },
        _ => Actor::CommandLine,
    }
}

/// The detail of the confirmation of releasing `task`: its evidence lines, then
/// [`RELEASE_SENTENCE`].
pub fn confirmation_detail(view: &HeldView, task: &str) -> String {
    let mut lines: Vec<String> = view.evidence_of(task).to_vec();
    if !lines.is_empty() {
        lines.push(String::new());
    }
    lines.push(RELEASE_SENTENCE.to_string());
    lines.join("\n")
}

pub(crate) fn with_newline(text: String) -> String {
    if text.ends_with('\n') {
        text
    } else {
        format!("{text}\n")
    }
}

/// The question for a reason: a sender the answer goes to; dropped (Escape) is no reason.
#[cfg(test)]
pub(crate) struct LastReasonAsk(pub Option<smol::channel::Sender<String>>);

#[cfg(test)]
impl gpui::Global for LastReasonAsk {}

/// Asks for a one-line reason; the receiver gets the trimmed line, or nothing on Escape.
pub(crate) fn ask_reason(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
    title: &str,
) -> smol::channel::Receiver<String> {
    let (tx, rx) = smol::channel::bounded(1);
    #[cfg(test)]
    {
        let _ = (workspace, window, title);
        cx.set_global(LastReasonAsk(Some(tx)));
    }
    #[cfg(not(test))]
    bongos_work::ask(
        workspace,
        title,
        "",
        true,
        Box::new(move |text, _, _, _| {
            tx.try_send(text).ok();
        }),
        window,
        cx,
    );
    rx
}

/// `github: release task` once `target` resolves to the source it acts on (`None` when it may not
/// act, [`crate::actions::hosted_target`] having said why): a fresh read of the tasks kept halted
/// (with none, says so and asks nothing); the list to pick from, `given` first; a confirmation
/// whose default is Keep; an optional reason; then one release as the person at the keyboard,
/// whose answer or refusal shows unchanged. Keep, or closing the list, writes nothing.
pub fn release_for(
    target: Task<Option<Source>>,
    given: Option<String>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    // With no task given, the one selected in the task views is offered first (when halted).
    let given = given.or_else(|| bongos_work_model::SelectedTask::get(cx));
    release_flow(target, given, false, window, cx);
}

/// [`release_for`] for `task` alone: no list, the confirmation of that task at once (a task not
/// kept halted is said so). Nothing is written without the confirmation.
pub fn release_confirming_for(
    target: Task<Option<Source>>,
    task: String,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    release_flow(target, Some(task), true, window, cx);
}

fn release_flow(
    target: Task<Option<Source>>,
    given: Option<String>,
    direct: bool,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    cx.spawn_in(window, async move |workspace, cx| {
        let open = |text: String, cx: &mut gpui::AsyncWindowContext| {
            workspace
                .update_in(cx, |workspace, window, cx| {
                    open_result(
                        RELEASE_TITLE.to_string(),
                        with_newline(text),
                        workspace,
                        window,
                        cx,
                    )
                })
                .ok();
        };
        let Some(source) = target.await else { return };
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
        let task = if direct {
            let held = given
                .clone()
                .filter(|task| view.held.tasks.iter().any(|held| &held.task == task));
            match held {
                Some(task) => task,
                None => {
                    open(
                        format!(
                            "task {} is not kept halted",
                            given.as_deref().unwrap_or_default()
                        ),
                        cx,
                    );
                    return;
                }
            }
        } else {
            let rows = crate::held_picker::rows(&view, given.as_deref());
            let (tx, rx) = smol::channel::bounded(1);
            workspace
                .update_in(cx, |workspace, window, cx| {
                    crate::held_picker::open(rows, tx, workspace, window, cx)
                })
                .ok();
            let Ok(task) = rx.recv().await else { return };
            task
        };
        let question = format!("Release task {task}?");
        let detail = confirmation_detail(&view, &task);
        let answer = workspace.update_in(cx, |_, window, cx| {
            // Keep comes first, so it is the default, and is the cancel button, so Escape
            // answers it.
            window.prompt(
                gpui::PromptLevel::Info,
                &question,
                Some(&detail),
                &[
                    PromptButton::cancel("Keep"),
                    PromptButton::new("Release"),
                    PromptButton::new(SHOW_EVIDENCE),
                ],
                cx,
            )
        });
        let Ok(answer) = answer else { return };
        match answer.await {
            Ok(1) => {}
            Ok(2) => {
                let run = view
                    .held
                    .tasks
                    .iter()
                    .find(|held| held.task == task)
                    .and_then(|held| held.run.as_ref())
                    .map(|run| run.run_id.clone());
                workspace
                    .update_in(cx, |workspace, window, cx| match run {
                        Some(run) => {
                            crate::evidence::show_evidence(Some(run), workspace, window, cx)
                        }
                        None => open_result(
                            crate::evidence::EVIDENCE_TITLE.to_string(),
                            with_newline(crate::evidence::no_run_text(&task)),
                            workspace,
                            window,
                            cx,
                        ),
                    })
                    .ok();
                return;
            }
            _ => return,
        }
        let asked = workspace.update_in(cx, |workspace, window, cx| {
            (
                ask_reason(workspace, window, cx, REASON_TITLE),
                actor_at_keyboard(window, cx),
            )
        });
        let Ok((reason, actor)) = asked else { return };
        let reason = reason.recv().await.unwrap_or_default();
        let acted = ActedBy {
            actor,
            at: source.now(),
            reason: reason.trim().to_string(),
        };
        let written = cx.update(|_, cx| source.release(task, acted, cx));
        let Ok(written) = written else { return };
        let text = match written.await {
            Ok(text) | Err(text) => text,
        };
        open(text, cx);
    })
    .detach();
}
