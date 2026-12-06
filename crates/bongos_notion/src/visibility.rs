//! The question asked before a note that only its owner may see is sent to Notion.

use std::path::Path;

use bongos_work_model::Visibility;
use bongos_work_model::artifacts::read_task_artifacts;
use gpui::{App, Context, Window};
use workspace::Workspace;

/// The host of the human-only question, listed in `minibuffer.enabled_for`.
pub const CONFIRM_HOST: &str = "notion_confirm";

/// What a command does with a note once its visibility has been checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Confirmation {
    /// Go on: the note is shared, or its owner said yes.
    Proceed,
    /// Send nothing: the owner said no or cancelled the question.
    Refuse,
}

/// The question asked about a human-only note called `title`.
pub(crate) fn human_only_question(title: &str) -> String {
    format!("\"{title}\" is human-only. Send it to Notion?")
}

/// Whether the note `notes/<relative>` of the task in `task_dir` is human-only. A note the
/// manifest does not name, and a manifest that cannot be read, count as human-only.
pub(crate) fn is_human_only(task_dir: &Path, relative: &str) -> bool {
    let key = format!("notes/{relative}");
    let Ok(manifest) = read_task_artifacts(task_dir) else {
        return true;
    };
    manifest
        .artifacts
        .into_iter()
        .find(|artifact| artifact.path == key)
        .and_then(|artifact| artifact.visibility)
        .is_none_or(|visibility| visibility == Visibility::HumanOnly)
}

/// Checks the visibility of the note `notes/<relative>` of the task in `task_dir` and calls
/// `then` with the outcome. A shared note asks nothing and proceeds. A human-only note asks the
/// strict `yes or no` question `"<title>" is human-only. Send it to Notion?`; only `yes`
/// proceeds, and `no` or a cancel refuses. `then` runs after the question has closed.
pub fn confirm_human_only(
    task_dir: &Path,
    relative: &str,
    title: &str,
    then: impl FnOnce(Confirmation, &mut Window, &mut App) + 'static,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if !is_human_only(task_dir, relative) {
        then(Confirmation::Proceed, window, cx);
        return;
    }
    bongos_minibuffer::strict_yes_or_no(
        workspace,
        CONFIRM_HOST,
        human_only_question(title),
        move |answer, window, cx| {
            let outcome = if answer == Some(true) {
                Confirmation::Proceed
            } else {
                Confirmation::Refuse
            };
            then(outcome, window, cx);
        },
        window,
        cx,
    );
}

