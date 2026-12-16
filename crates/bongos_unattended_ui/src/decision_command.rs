//! The commands `decision: accept` and `decision: overturn`.
//!
//! The decisions of a project live in its writer's state, so both commands change them only in
//! the process that holds the writer. A window that is the writer runs them here as the person at
//! its keyboard (`Context::at_keyboard`); a client window sends the host command `decision`
//! through `EngineAccess::extension`, and writes nothing itself.
//!
//! The host command, its handler and the sending of a command are in
//! [`bongos_unattended::decision_engine`]; they are re-exported here.

use std::any::TypeId;

use anyhow::Result;
use bongos_engine_host::{EngineAccess, EngineAccesses};
use bongos_project_repo::ProjectRepo;
use bongos_unattended::decisions::open_decisions;
use bongos_unattended::wait_engine::OFF_MESSAGE;
use bongos_unattended_model::decisions::{Decision, DecisionStatus};
use bongos_work::OpenProjectRepos;
use bongos_work_model::PersonAtKeyboard;
use bongos_work_model::commands::Context as WorkContext;
use gpui::{App, Context, Task, Window, actions};
use workspace::notifications::NotificationId;
use workspace::{Toast, Workspace};

pub use bongos_unattended::decision_engine::{
    DECISION_NAMESPACE, DecisionCommand, accept_decision, overturn_decision, register_host_command,
    send, start_overturn,
};

actions!(
    decision,
    [
        /// Agrees with the default an unattended run took for a decision.
        Accept,
        /// Says another option should have been taken: makes a rework change for a person to
        /// approve.
        Overturn,
    ]
);

/// What the commands say when no decision waits for a person.
pub const NO_DECISION_MESSAGE: &str = "No decision waits for you";

/// What the commands say without one project repository open.
pub const ONE_PROJECT_MESSAGE: &str = "Open one project repository to review its decisions";

/// The actions of this module, for hiding them from the command palette.
pub fn action_types() -> Vec<TypeId> {
    vec![TypeId::of::<Accept>(), TypeId::of::<Overturn>()]
}

/// The person at the keyboard of `window`, as the context of a command.
pub fn keyboard_context(window: &Window, cx: &App) -> WorkContext {
    WorkContext::at_keyboard(PersonAtKeyboard::from_action(window, cx))
}

/// Registers the actions on a workspace.
pub fn register(workspace: &mut Workspace) {
    workspace.register_action(accept_action);
    workspace.register_action(overturn_action);
}

fn show_toast(workspace: &mut Workspace, message: &str, cx: &mut Context<Workspace>) {
    struct DecisionToast;
    workspace.show_toast(
        Toast::new(
            NotificationId::unique::<DecisionToast>(),
            message.to_string(),
        ),
        cx,
    );
}

/// The only project repository open, its access to the writer and its decisions that are still
/// open; a toast says why when there is none.
fn gate(
    workspace: &mut Workspace,
    cx: &mut Context<Workspace>,
) -> Option<(ProjectRepo, EngineAccess, Vec<Decision>)> {
    if !bongos_unattended::is_enabled(cx) {
        show_toast(workspace, OFF_MESSAGE, cx);
        return None;
    }
    let repos = OpenProjectRepos::listed(cx);
    let [loaded] = repos.as_slice() else {
        show_toast(workspace, ONE_PROJECT_MESSAGE, cx);
        return None;
    };
    let repo = loaded.repo().clone();
    let Some(access) = EngineAccesses::get(&repo.location().id, cx) else {
        show_toast(workspace, ONE_PROJECT_MESSAGE, cx);
        return None;
    };
    let decisions = match repo.state().map(open_decisions) {
        Some(Ok(decisions)) => decisions,
        Some(Err(error)) => {
            show_toast(workspace, &format!("{error:#}"), cx);
            return None;
        }
        None => Vec::new(),
    };
    if decisions.is_empty() {
        show_toast(workspace, NO_DECISION_MESSAGE, cx);
        return None;
    }
    Some((repo, access, decisions))
}

/// How a decision reads in the picker.
fn choice_text(decision: &Decision) -> String {
    format!(
        "{}: {} (took {})",
        decision.id, decision.question, decision.default
    )
}

/// Shows the answer of `answering` as a toast once it comes.
fn say(answering: Task<Result<String>>, window: &mut Window, cx: &mut Context<Workspace>) {
    cx.spawn_in(window, async move |workspace, cx| {
        let message = match answering.await {
            Ok(message) => message,
            Err(error) => format!("{error:#}"),
        };
        workspace
            .update(cx, |workspace, cx| show_toast(workspace, &message, cx))
            .ok();
    })
    .detach();
}

fn accept_action(
    workspace: &mut Workspace,
    _: &Accept,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some((repo, access, decisions)) = gate(workspace, cx) else {
        return;
    };
    let pending: Vec<Decision> = decisions
        .into_iter()
        .filter(|decision| decision.status == DecisionStatus::Pending)
        .collect();
    if pending.is_empty() {
        show_toast(workspace, NO_DECISION_MESSAGE, cx);
        return;
    }
    let choices = pending.iter().map(choice_text).collect();
    bongos_work::pick(
        workspace,
        "Accept which decision?",
        choices,
        0,
        Box::new(move |index, _workspace, window, cx| {
            let Some(decision) = pending.get(index) else {
                return;
            };
            let ctx = keyboard_context(window, cx);
            let answering = accept_decision(&repo, &access, &decision.id, &ctx, cx);
            say(answering, window, cx);
        }),
        window,
        cx,
    );
}

fn overturn_action(
    workspace: &mut Workspace,
    _: &Overturn,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some((repo, access, decisions)) = gate(workspace, cx) else {
        return;
    };
    let choices = decisions.iter().map(choice_text).collect();
    bongos_work::pick(
        workspace,
        "Overturn which decision?",
        choices,
        0,
        Box::new(move |index, workspace, window, cx| {
            let Some(decision) = decisions.into_iter().nth(index) else {
                return;
            };
            let options: Vec<String> = decision
                .options
                .iter()
                .filter(|option| **option != decision.default)
                .cloned()
                .collect();
            if options.is_empty() {
                show_toast(
                    workspace,
                    &format!("Decision {} had no other option", decision.id),
                    cx,
                );
                return;
            }
            bongos_work::pick(
                workspace,
                format!("Instead of {}, take", decision.default),
                options.clone(),
                0,
                Box::new(move |index, _workspace, window, cx| {
                    let Some(option) = options.get(index).cloned() else {
                        return;
                    };
                    let ctx = keyboard_context(window, cx);
                    let answering =
                        overturn_decision(&repo, &access, &decision.id, option, ctx, cx);
                    say(answering, window, cx);
                }),
                window,
                cx,
            );
        }),
        window,
        cx,
    );
}
