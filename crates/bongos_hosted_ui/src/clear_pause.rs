//! The window half of `github: clear pause`: a fresh read of the recorded pause, a confirmation
//! that says what clearing it does, an optional reason, and one clear through the shared write the
//! command line's `github clear-pause` makes.

use std::sync::Arc;

use bongos_hosted::alert_needs::HeldView;
use bongos_hosted_model::acted::ActedBy;
use bongos_project_repo::ProjectRepo;
use gpui::{App, AppContext as _, Context, PromptButton, Task, Window};
use workspace::Workspace;

use crate::actions::open_result;
use crate::release::{actor_at_keyboard, ask_reason, with_newline};

/// The title of the command's result buffer.
pub const CLEAR_PAUSE_TITLE: &str = "GitHub clear pause";

/// What the command says when no pause is recorded.
pub const NO_PAUSE: &str = "no pause recorded";

/// The sentence the confirmation ends with.
pub const CLEAR_SENTENCE: &str = "The next pass dispatches again.";

/// The title of the line that asks for a reason.
pub const REASON_TITLE: &str = "Reason for clearing the pause (optional)";

/// The pause as one fresh read shows it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PauseRead {
    /// The held tasks and the pause; only the pause is used.
    pub view: HeldView,
    /// `timing.max_pause_minutes`.
    pub max_pause_minutes: u32,
}

/// What the command reads and writes. `local_authority` and `pause_read` block, so they run on a
/// background thread.
pub trait ClearPauseSource: Send + Sync + 'static {
    /// Whether the project's shared writes are made in its own transaction (local authority).
    fn local_authority(&self) -> bool;
    /// The pause, read fresh from the shared state.
    fn pause_read(&self) -> Result<PauseRead, String>;
    /// The clock, in unix seconds: the time of the clear and of the pause's age.
    fn now(&self) -> u64;
    /// Clears the pause as `acted`: the answer's text, or the refusal's.
    fn clear(&self, acted: ActedBy, cx: &mut App) -> Task<Result<String, String>>;
}

/// The source over a project repository.
pub struct RepoClearPause {
    repo: ProjectRepo,
}

impl ClearPauseSource for RepoClearPause {
    fn local_authority(&self) -> bool {
        smol::block_on(bongos_lanes::github_host::in_transaction(&self.repo))
    }

    fn pause_read(&self) -> Result<PauseRead, String> {
        let view = smol::block_on(bongos_lanes::github_host::held_read(&self.repo))
            .map_err(|error| format!("reading the pause: {error:#}"))?;
        let max_pause_minutes =
            smol::block_on(bongos_lanes::github_host::max_pause_minutes(&self.repo))
                .map_err(|error| format!("reading the pause limit: {error:#}"))?;
        Ok(PauseRead {
            view,
            max_pause_minutes,
        })
    }

    fn now(&self) -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs())
    }

    fn clear(&self, acted: ActedBy, cx: &mut App) -> Task<Result<String, String>> {
        let answer =
            bongos_lanes::github_host::clear_pause_from_window(self.repo.clone(), acted, cx);
        cx.spawn(async move |_| match answer.await {
            Ok(value) => Ok(value["message"].as_str().unwrap_or_default().to_string()),
            Err(error) => Err(format!("{error:#}")),
        })
    }
}

/// The shared handle of a source.
pub type Source = Arc<dyn ClearPauseSource>;

/// `github: clear pause` over the open projects.
pub fn clear_pause(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(target) = crate::actions::hosted_target(workspace, window, cx) else {
        return;
    };
    let target = cx.spawn(async move |_, _| {
        target
            .await
            .map(|repo| Arc::new(RepoClearPause { repo }) as Source)
    });
    clear_pause_for(target, window, cx);
}

/// The detail of the confirmation: when the pause ends and the minutes left, its age against
/// `max_pause_minutes`, its reason, then [`CLEAR_SENTENCE`]. `None` when no pause is recorded.
pub fn confirmation_detail(read: &PauseRead, now: u64) -> Option<String> {
    read.view.pause.as_ref()?;
    let mut lines: Vec<String> = read
        .view
        .pause_lines(read.max_pause_minutes, now)
        .iter()
        .map(|line| line.trim().to_string())
        .collect();
    lines.push(String::new());
    lines.push(CLEAR_SENTENCE.to_string());
    Some(lines.join("\n"))
}

/// `github: clear pause` once `target` resolves to the source it acts on (`None` when it may not
/// act, [`crate::actions::hosted_target`] having said why): a fresh read of the pause (with none,
/// says so and asks nothing); a confirmation whose default is Keep; an optional reason; then one
/// clear as the person at the keyboard, whose answer or refusal shows unchanged. Keep writes
/// nothing.
pub fn clear_pause_for(
    target: Task<Option<Source>>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    cx.spawn_in(window, async move |workspace, cx| {
        let open = |text: String, cx: &mut gpui::AsyncWindowContext| {
            workspace
                .update_in(cx, |workspace, window, cx| {
                    open_result(
                        CLEAR_PAUSE_TITLE.to_string(),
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
            .background_spawn(
                async move { for_read.pause_read().map(|read| (read, for_read.now())) },
            )
            .await;
        let (read, now) = match read {
            Ok(read) => read,
            Err(text) => {
                open(text, cx);
                return;
            }
        };
        let Some(detail) = confirmation_detail(&read, now) else {
            open(NO_PAUSE.to_string(), cx);
            return;
        };
        let answer = workspace.update_in(cx, |_, window, cx| {
            // Keep comes first, so it is the default, and is the cancel button, so Escape
            // answers it.
            window.prompt(
                gpui::PromptLevel::Info,
                "Clear the pause?",
                Some(&detail),
                &[PromptButton::cancel("Keep"), PromptButton::new("Clear")],
                cx,
            )
        });
        let Ok(answer) = answer else { return };
        if answer.await != Ok(1) {
            return;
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
        let written = cx.update(|_, cx| source.clear(acted, cx));
        let Ok(written) = written else { return };
        let text = match written.await {
            Ok(text) | Err(text) => text,
        };
        open(text, cx);
    })
    .detach();
}
