//! The window half of the inbox bridge: the actions of the items [`bongos_unattended::inbox_bridge`] posts.
//! `decision-accept` and `decision-overturn` run the `decision` commands, `answer` runs the
//! `wait` command that lets the run go on, with the text a person types (a judge halt is passed
//! instead). Each is sent to the writer of the item's project, as the commands of a window are.

use anyhow::Result;
use bongos_engine_host::EngineAccesses;
use bongos_inbox::{ActionOutcome, InboxActions, ItemRef};
use bongos_unattended::inbox_bridge::{
    ANSWER, DECISION_ACCEPT, DECISION_FIELD, DECISION_OVERTURN, KEY_FIELD, PROJECT_FIELD,
    ROW_FIELD, RUN_FIELD, answer_commands,
};
use bongos_unattended::wait_engine::WaitCommand;
use bongos_work::OpenProjectRepos;
use gpui::{App, Window};
use workspace::Workspace;

// ---------------------------------------------------------------------------------------------
// The actions
// ---------------------------------------------------------------------------------------------

/// The `key: value` fields of the item at `item`'s file, beyond the ones every item has.
fn fields_of(item: &ItemRef) -> Option<Vec<(String, String)>> {
    let bytes = std::fs::read(&item.path).ok()?;
    bongos_inbox_model::format::parse(&bytes)
        .ok()
        .map(|item| item.extra)
}

fn field(fields: &[(String, String)], name: &str) -> Option<String> {
    fields
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.clone())
}

fn say(window: &mut Window, cx: &mut App, message: impl Into<String>) {
    bongos_minibuffer::message(window, cx, message.into());
}

/// Registers the actions of the items this bridge posts with the inbox.
pub fn register_actions(cx: &mut App) {
    InboxActions::register(DECISION_ACCEPT, accept_decision, cx);
    InboxActions::register(DECISION_OVERTURN, overturn_decision, cx);
    InboxActions::register(ANSWER, answer, cx);
}

/// What an action of an item says when the item has no usable fields (a file that no longer
/// reads, or one a person wrote).
const UNREADABLE: &str = "this item names no project or decision";

fn decision_fields(item: &ItemRef, window: &mut Window, cx: &mut App) -> Option<(String, String)> {
    let fields = fields_of(item).unwrap_or_default();
    match (
        field(&fields, PROJECT_FIELD),
        field(&fields, DECISION_FIELD),
    ) {
        (Some(project), Some(id)) => Some((project, id)),
        _ => {
            say(window, cx, UNREADABLE);
            None
        }
    }
}

/// The open repository of `project` and its access to the writer.
fn project_access(
    project: &str,
    cx: &App,
) -> Option<(
    bongos_project_repo::ProjectRepo,
    bongos_engine_host::EngineAccess,
)> {
    let repo = OpenProjectRepos::listed(cx)
        .into_iter()
        .map(|loaded| loaded.repo().clone())
        .find(|repo| repo.location().id == project)?;
    let access = EngineAccesses::get(project, cx)?;
    Some((repo, access))
}

fn tell_result(result: gpui::Task<Result<String>>, window: &mut Window, cx: &mut App) {
    window
        .spawn(cx, async move |cx| {
            let message = match result.await {
                Ok(message) => message,
                Err(error) => format!("{error:#}"),
            };
            cx.update(|window, cx| say(window, cx, message)).ok();
        })
        .detach();
}

fn accept_decision(item: &ItemRef, window: &mut Window, cx: &mut App) -> ActionOutcome {
    if !bongos_unattended::is_enabled(cx) {
        say(window, cx, crate::wait_command::OFF_MESSAGE);
        return ActionOutcome::Keep;
    }
    let Some((project, id)) = decision_fields(item, window, cx) else {
        return ActionOutcome::Keep;
    };
    let Some((repo, access)) = project_access(&project, cx) else {
        say(window, cx, format!("project {project} is not open here"));
        return ActionOutcome::Keep;
    };
    let ctx = crate::decision_command::keyboard_context(window, cx);
    let answering = crate::decision_command::accept_decision(&repo, &access, &id, &ctx, cx);
    tell_result(answering, window, cx);
    ActionOutcome::Archive
}

fn overturn_decision(item: &ItemRef, window: &mut Window, cx: &mut App) -> ActionOutcome {
    if !bongos_unattended::is_enabled(cx) {
        say(window, cx, crate::wait_command::OFF_MESSAGE);
        return ActionOutcome::Keep;
    }
    let Some((project, id)) = decision_fields(item, window, cx) else {
        return ActionOutcome::Keep;
    };
    let Some((repo, access)) = project_access(&project, cx) else {
        say(window, cx, format!("project {project} is not open here"));
        return ActionOutcome::Keep;
    };
    let decision = repo
        .state()
        .and_then(|state| bongos_unattended::decisions::open_decisions(state).ok())
        .and_then(|open| open.into_iter().find(|decision| decision.id == id));
    let Some(decision) = decision else {
        say(
            window,
            cx,
            format!("decision {id} can no longer be overturned"),
        );
        return ActionOutcome::Keep;
    };
    let options: Vec<String> = decision
        .options
        .iter()
        .filter(|option| **option != decision.default)
        .cloned()
        .collect();
    if options.is_empty() {
        say(window, cx, format!("Decision {id} had no other option"));
        return ActionOutcome::Keep;
    }
    let title = format!("Instead of {}, take", decision.default);
    let picked = options.clone();
    let asked = item.workspace.update(cx, |workspace, cx| {
        bongos_work::pick(
            workspace,
            title,
            options,
            0,
            Box::new(move |index, _workspace, window, cx| {
                let Some(option) = picked.get(index).cloned() else {
                    return;
                };
                let ctx = crate::decision_command::keyboard_context(window, cx);
                let answering = crate::decision_command::overturn_decision(
                    &repo, &access, &id, option, ctx, cx,
                );
                tell_result(answering, window, cx);
            }),
            window,
            cx,
        )
    });
    if asked.is_err() {
        say(window, cx, "the window of this item is gone");
        return ActionOutcome::Keep;
    }
    ActionOutcome::MarkRead
}

fn answer(item: &ItemRef, window: &mut Window, cx: &mut App) -> ActionOutcome {
    if !bongos_unattended::is_enabled(cx) {
        say(window, cx, crate::wait_command::OFF_MESSAGE);
        return ActionOutcome::Keep;
    }
    let fields = fields_of(item).unwrap_or_default();
    let (Some(project), Some(run)) = (field(&fields, PROJECT_FIELD), field(&fields, RUN_FIELD))
    else {
        say(window, cx, UNREADABLE);
        return ActionOutcome::Keep;
    };
    let key = field(&fields, KEY_FIELD);
    let Some(access) = EngineAccesses::get(&project, cx) else {
        say(window, cx, format!("project {project} is not open here"));
        return ActionOutcome::Keep;
    };
    if field(&fields, ROW_FIELD).as_deref() == Some("judge_halt") {
        // A judge halt is taken on, not answered: the person's pass resumes the run.
        let ctx = crate::decision_command::keyboard_context(window, cx);
        let sending = crate::wait_command::send(
            &access,
            &WaitCommand::PassJudge {
                run,
                person: Some(ctx.author.name),
            },
            cx,
        );
        tell_result(sending, window, cx);
        return ActionOutcome::Archive;
    }
    let asked = item.workspace.update(cx, |workspace: &mut Workspace, cx| {
        bongos_work::ask(
            workspace,
            "Answer",
            "",
            false,
            Box::new(move |text, _workspace, window, cx| {
                let ctx = crate::decision_command::keyboard_context(window, cx);
                let [answer, unblock] =
                    answer_commands(&run, key.as_deref(), &text, &ctx.author.name);
                let first = crate::wait_command::send(&access, &answer, cx);
                let task = cx.spawn(async move |_, cx| match first.await {
                    Ok(message) => Ok(message),
                    Err(_) => {
                        cx.update(|cx| crate::wait_command::send(&access, &unblock, cx))
                            .await
                    }
                });
                tell_result(task, window, cx);
            }),
            window,
            cx,
        )
    });
    if asked.is_err() {
        say(window, cx, "the window of this item is gone");
        return ActionOutcome::Keep;
    }
    ActionOutcome::MarkRead
}
