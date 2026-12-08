//! The `decision` host command and the commands `decision: accept` and `decision: overturn`.
//!
//! The decisions of a project live in its writer's state, so both commands change them only in
//! the process that holds the writer. A window that is the writer runs them here as the person at
//! its keyboard (`Context::at_keyboard`); a client window and `bongos decision accept|overturn`
//! send the host command `decision` through `EngineAccess::extension`, and write nothing
//! themselves. The writer trusts a payload's `person` only from a peer that may attest one
//! (`PeerIdentity::may_attest_person`); the command line never sets it, so an overturn from a
//! shell waits for `project: approve`.
//!
//! An overturn makes its change at once and answers; the landing it requests runs on in the
//! writer's process as a detached task (it may wait until a person approves it), and a landing
//! that outlives the process is settled when the writer starts again.

use std::any::TypeId;
use std::rc::Rc;

use anyhow::{Result, anyhow, bail};
use bongos_engine_host::{EngineAccess, EngineAccesses, HostCommands, HostHandler};
use bongos_project_repo::{LandingResult, PeerIdentity, ProjectRepo};
use bongos_unattended_model::decisions::{Decision, DecisionStatus};
use bongos_work::OpenProjectRepos;
use bongos_work_model::PersonAtKeyboard;
use bongos_work_model::commands::Context as WorkContext;
use chrono::Utc;
use gpui::{App, AppContext as _, Context, Task, Window, actions};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use workspace::notifications::NotificationId;
use workspace::{Toast, Workspace};

use crate::decisions::{DecisionStore, Overturner, land_overturn, open_decisions, overturn};
use crate::wait_command::{OFF_MESSAGE, attested_name, serving_project};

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

/// The namespace of the host command.
pub const DECISION_NAMESPACE: &str = "decision";

/// What the commands say when no decision waits for a person.
pub const NO_DECISION_MESSAGE: &str = "No decision waits for you";

/// What the commands say without one project repository open.
pub const ONE_PROJECT_MESSAGE: &str = "Open one project repository to review its decisions";

/// The commands of the `decision` namespace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verb", rename_all = "snake_case")]
pub enum DecisionCommand {
    /// Agree with the default of decision `id`.
    Accept {
        id: String,
        /// Who accepts, as a window claims it; trusted only from a peer that may attest a
        /// person. The command line never sets it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        person: Option<String>,
    },
    /// Overturn decision `id`: `option` should have been taken.
    Overturn {
        id: String,
        option: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        person: Option<String>,
    },
}

impl DecisionCommand {
    /// The command as the payload of `EngineAccess::extension`.
    pub fn payload(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

/// The actions of this module, for hiding them from the command palette.
pub fn action_types() -> Vec<TypeId> {
    vec![TypeId::of::<Accept>(), TypeId::of::<Overturn>()]
}

/// Serves the `decision` commands of the command line and of client windows.
pub fn register_host_command(cx: &mut App) {
    let handler: HostHandler = Rc::new(|payload, peer, cx| handle(payload, peer, cx));
    HostCommands::register(DECISION_NAMESPACE, handler, cx);
}

/// The open project repository `project`, whose writer this process holds.
fn writer_repo(project: &str, cx: &App) -> Result<(ProjectRepo, DecisionStore)> {
    let repo = OpenProjectRepos::listed(cx)
        .into_iter()
        .map(|loaded| loaded.repo().clone())
        .find(|repo| repo.location().id == project)
        .ok_or_else(|| anyhow!("project {project} is not open here"))?;
    let store = DecisionStore::for_repo(&repo)
        .ok_or_else(|| anyhow!("this process does not hold the writer of project {project}"))?;
    Ok((repo, store))
}

fn handle(payload: Value, peer: &PeerIdentity, cx: &mut App) -> Task<Result<Value>> {
    let started = (|| {
        if !crate::is_enabled(cx) {
            bail!(OFF_MESSAGE);
        }
        let command: DecisionCommand = serde_json::from_value(payload)
            .map_err(|error| anyhow!("reading the decision command: {error}"))?;
        let project = serving_project(cx)?;
        let (repo, store) = writer_repo(&project, cx)?;
        Ok((command, repo, store))
    })();
    let (command, repo, store) = match started {
        Ok(started) => started,
        Err(error) => return Task::ready(Err(error)),
    };
    let answering = match command {
        DecisionCommand::Accept { id, person } => {
            Task::ready(accept(&store, &id, &attested_name(person.as_deref(), peer)))
        }
        DecisionCommand::Overturn { id, option, person } => {
            let by = match person {
                Some(name) if peer.may_attest_person() && !name.trim().is_empty() => {
                    Overturner::Peer {
                        name,
                        peer: peer.clone(),
                    }
                }
                person => Overturner::Unattested {
                    name: attested_name(person.as_deref(), peer),
                },
            };
            start_overturn(repo, store, id, option, by, cx)
        }
    };
    cx.background_spawn(async move { Ok(json!({ "message": answering.await? })) })
}

/// Accepts decision `id` as `by` in `store`; what to say.
fn accept(store: &DecisionStore, id: &str, by: &str) -> Result<String> {
    let decision = store.accept(id, by, Utc::now())?;
    Ok(format!(
        "Accepted decision {id}: {} stays",
        decision.default
    ))
}

/// Overturns decision `id` with `option` as `by`, then requests the landing of its change. The
/// change is made before this answers; the landing runs on as a detached task of this process,
/// since it may wait until a person approves it, and records its end in the decision.
pub fn start_overturn(
    repo: ProjectRepo,
    store: DecisionStore,
    id: String,
    option: String,
    by: Overturner,
    cx: &mut App,
) -> Task<Result<String>> {
    let now = Utc::now();
    cx.spawn(async move |cx| {
        let change = overturn(&store, &repo, &id, &option, &by, now).await?;
        let message = if by.is_attested() {
            format!(
                "Overturned decision {id}: change {} lands with your approval",
                change.change_id
            )
        } else {
            format!(
                "Overturned decision {id}: change {} waits for a person to run project: approve",
                change.change_id
            )
        };
        cx.spawn(
            async move |_| match land_overturn(&store, &repo, &change, by, now).await {
                Ok(LandingResult::Landed { commit }) => {
                    log::info!("decisions: the overturn of {id} landed in {commit}")
                }
                Ok(other) => log::info!("decisions: the overturn of {id} ended as {other:?}"),
                Err(error) => log::error!("decisions: landing the overturn of {id}: {error:#}"),
            },
        )
        .detach();
        Ok(message)
    })
}

/// Sends `command` to the writer of `access`'s project (or runs its handler here, in the
/// writer) and says what it answered.
pub fn send(
    access: &EngineAccess,
    command: &DecisionCommand,
    cx: &mut App,
) -> Task<Result<String>> {
    let sending = access.extension(DECISION_NAMESPACE, command.payload(), cx);
    cx.background_spawn(async move {
        let answer = sending.await?;
        Ok(answer
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("Done")
            .to_string())
    })
}

/// The person at the keyboard of `window`, as the context of a command.
pub(crate) fn keyboard_context(window: &Window, cx: &App) -> WorkContext {
    WorkContext::at_keyboard(PersonAtKeyboard::from_action(window, cx))
}

/// Accepts decision `id` as the person of `ctx`: in this process when it holds the writer of
/// `repo`, else by sending the command to the writer through `access`.
pub(crate) fn accept_decision(
    repo: &ProjectRepo,
    access: &EngineAccess,
    id: &str,
    ctx: &WorkContext,
    cx: &mut App,
) -> Task<Result<String>> {
    match (access, DecisionStore::for_repo(repo)) {
        // This window holds the writer: the person at its keyboard accepts here.
        (EngineAccess::Local(_), Some(store)) => Task::ready(accept(&store, id, &ctx.author.name)),
        _ => send(
            access,
            &DecisionCommand::Accept {
                id: id.to_string(),
                person: Some(ctx.author.name.clone()),
            },
            cx,
        ),
    }
}

/// Overturns decision `id` with `option` as the person of `ctx`: in this process when it holds the
/// writer of `repo` (their own landing approves the change), else by sending the command to the
/// writer through `access`.
pub(crate) fn overturn_decision(
    repo: &ProjectRepo,
    access: &EngineAccess,
    id: &str,
    option: String,
    ctx: WorkContext,
    cx: &mut App,
) -> Task<Result<String>> {
    match (access, DecisionStore::for_repo(repo)) {
        (EngineAccess::Local(_), Some(store)) => start_overturn(
            repo.clone(),
            store,
            id.to_string(),
            option,
            Overturner::AtKeyboard(ctx),
            cx,
        ),
        _ => send(
            access,
            &DecisionCommand::Overturn {
                id: id.to_string(),
                option,
                person: Some(ctx.author.name),
            },
            cx,
        ),
    }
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
    if !crate::is_enabled(cx) {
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
