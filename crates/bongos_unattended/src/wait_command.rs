//! The `wait` host command and the command `wait: probe now`.
//!
//! The host command namespace `wait` is served in the process that holds a project's writer: its
//! payload `{ "verb": "probe_now", "target": { "run" | "lane" | "trigger": <id> } }` rechecks that
//! wait now through the writer's [`UnattendedParticipant`]. A window that is the writer runs the
//! handler in this process; a client window and `bongos wait probe` send it to the writer
//! through `EngineAccess::extension`, so neither probes nor writes anything itself.
//!
//! `wait: probe now` (`wait::ProbeNow`) acts on the run of the active run view, else on the only
//! run of the project waiting on the environment. It is hidden from the command palette while
//! `unattended_runs.enabled` is false.

use std::any::TypeId;
use std::rc::Rc;

use anyhow::{Result, anyhow, bail};
use bongos_engine_host::{EngineAccess, EngineAccesses, HostCommands, HostHandler, MOVING_REFUSAL};
use bongos_project_repo::PeerIdentity;
use bongos_work::OpenProjectRepos;
use bongos_workflow::{InstalledJudgePass, JudgePass, WorkflowEngine};
use bongos_workflow_model::NodeKey;
use command_palette_hooks::CommandPaletteFilter;
use gpui::{App, AppContext as _, Context, Task, Window, actions};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use settings::SettingsStore;
use workspace::notifications::NotificationId;
use workspace::{Toast, Workspace};

use crate::participant::ProbeTarget;

actions!(
    wait,
    [
        /// Rechecks the environment a run waits on now, instead of at its next recheck.
        ProbeNow,
    ]
);

/// The namespace of the host command.
pub const WAIT_NAMESPACE: &str = "wait";

/// What the command and the host command say while `unattended_runs.enabled` is false.
pub const OFF_MESSAGE: &str = "unattended runs are off (unattended_runs.enabled)";

/// What `wait: probe now` says when it finds no run to probe.
pub const NO_RUN_MESSAGE: &str =
    "Open the run view of a run that waits on the environment to probe it";

/// The commands of the `wait` namespace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verb", rename_all = "snake_case")]
pub enum WaitCommand {
    /// Recheck the wait of `target` now.
    ProbeNow { target: ProbeTarget },
    /// Answer the question `run` holds at `key` (with no key, its only held question).
    Answer {
        run: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
        text: String,
        /// Who answers, as a window claims it; trusted only from a peer that may attest a
        /// person. The command line never sets it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        person: Option<String>,
    },
    /// Let the blocked step `key` of `run` go on (with no key, its only blocked step or
    /// prerequisite wait), with an answer that resumes it as an answered question does. A step
    /// parked on a prerequisite needs the answer: its wait clears `by: Person` and it resumes
    /// told the text.
    Unblock {
        run: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        person: Option<String>,
    },
    /// Take `run` on past its judge's halt as `person`, a client window's `workflow: resume`:
    /// recorded as the person's pass (`Verified { Pre, PassedByPerson }`), then resumed. Only a
    /// peer that may attest a person is believed; anyone else is refused.
    PassJudge {
        run: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        person: Option<String>,
    },
    /// Release `run`, halted in the writer's engine for an approval given in a verified window,
    /// for `person`, a client window's `workflow: approve`: believed only from a peer that may
    /// attest a person (`Releaser::Peer`). A run not so halted is approved as `approve` would.
    ReleaseDeferred {
        run: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        person: Option<String>,
    },
    /// Build the progress report of the project's ledger over the last `hours` (with none, since
    /// the last report) and answer with its text as the message.
    ProgressReport {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hours: Option<i64>,
    },
    /// Say why `item` waits, from the wait graph's snapshot. `item` is what `wait: explain`
    /// takes: an item's key (`task:<id>`, `run:<id>`, `lane:<name>`), its label, or its bare id.
    Explain { item: String },
}

/// Who a command is recorded as coming from when no person is attested (the command line, or a
/// peer that cannot attest one).
pub const BY_COMMAND_LINE: &str = "command line";

/// The name a command records as who acted: the claimed person when `peer` may attest one,
/// else [`BY_COMMAND_LINE`].
pub fn attested_name(person: Option<&str>, peer: &PeerIdentity) -> String {
    match person {
        Some(name) if peer.may_attest_person() && !name.trim().is_empty() => name.to_string(),
        _ => BY_COMMAND_LINE.to_string(),
    }
}

impl WaitCommand {
    /// The command as the payload of `EngineAccess::extension`.
    pub fn payload(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }

    /// The `PassJudge` a client window sends for its `workflow: resume` of a judge-halted run.
    pub fn pass_judge(pass: JudgePass) -> Self {
        Self::PassJudge {
            run: pass.run,
            person: Some(pass.person),
        }
    }
}

/// Every action of unattended runs, for hiding them from the command palette.
pub fn action_types() -> Vec<TypeId> {
    let mut types = vec![TypeId::of::<ProbeNow>()];
    types.extend(crate::decision_command::action_types());
    types.extend(crate::throughput_command::action_types());
    types.extend(crate::progress_report::action_types());
    types.extend(crate::ledger_view::action_types());
    types.extend(crate::routing_command::action_types());
    types
}

/// Hides the actions from the command palette while `unattended_runs.enabled` is false and shows
/// them while it is true. Call after `command_palette_hooks::init` and [`crate::init`].
pub fn init_palette(cx: &mut App) {
    sync_palette(cx);
    cx.observe_global::<SettingsStore>(sync_palette).detach();
}

fn sync_palette(cx: &mut App) {
    let enabled = crate::is_enabled(cx);
    let types = action_types();
    CommandPaletteFilter::update_global(cx, |filter, _| {
        if enabled {
            filter.show_action_types(&types);
        } else {
            filter.hide_action_types(&types);
        }
    });
}

/// Serves the `wait` commands of the command line and of client windows.
pub fn register_host_command(cx: &mut App) {
    let handler: HostHandler = Rc::new(|payload, peer, cx| handle(payload, peer, cx));
    HostCommands::register(WAIT_NAMESPACE, handler, cx);
    InstalledJudgePass::install(Rc::new(send_judge_pass), cx);
}

/// The project the command being served is for: the one the host dispatches it for, else the
/// only project this process holds a writer of.
pub(crate) fn serving_project(cx: &App) -> Result<String> {
    if let Some(project) = HostCommands::dispatching_project(cx) {
        return Ok(project);
    }
    let mut writers = OpenProjectRepos::listed(cx)
        .into_iter()
        .map(|loaded| loaded.repo().clone())
        .filter(|repo| repo.state().and_then(|state| state.writer()).is_some());
    match (writers.next(), writers.next()) {
        (Some(repo), None) => Ok(repo.location().id.clone()),
        _ => bail!("open exactly one project repository to serve this command"),
    }
}

fn handle(payload: Value, peer: &PeerIdentity, cx: &mut App) -> Task<Result<Value>> {
    let command = (|| {
        let command = serde_json::from_value::<WaitCommand>(payload)
            .map_err(|error| anyhow!("reading the wait command: {error}"))?;
        // `explain` depends on `wait_graph.enabled`, which it reports itself; a release is a
        // client window's `workflow: approve`, which works with unattended runs off too.
        if !matches!(
            command,
            WaitCommand::Explain { .. } | WaitCommand::ReleaseDeferred { .. }
        ) && !crate::is_enabled(cx)
        {
            bail!(OFF_MESSAGE);
        }
        Ok(command)
    })();
    let command = match command {
        Ok(command) => command,
        Err(error) => return Task::ready(Err(error)),
    };
    match command {
        WaitCommand::ProbeNow { target } => {
            let started = (|| {
                let project = serving_project(cx)?;
                // The participant is set up as the setting turns on: a command that comes first
                // is asked again.
                let participant = crate::participant(cx).ok_or_else(|| anyhow!(MOVING_REFUSAL))?;
                Ok((project, participant))
            })();
            let (project, participant) = match started {
                Ok(started) => started,
                Err(error) => return Task::ready(Err(error)),
            };
            let probing = participant.probe_now(&project, target, cx);
            cx.background_spawn(async move { Ok(json!({ "message": probing.await? })) })
        }
        WaitCommand::Answer {
            run,
            key,
            text,
            person,
        } => Task::ready(
            answer(
                &run,
                key.as_deref(),
                &text,
                &attested_name(person.as_deref(), peer),
                cx,
            )
            .map(|message| json!({ "message": message })),
        ),
        WaitCommand::Unblock {
            run,
            key,
            text,
            person,
        } => Task::ready(
            unblock(
                &run,
                key.as_deref(),
                text.as_deref(),
                &attested_name(person.as_deref(), peer),
                cx,
            )
            .map(|message| json!({ "message": message })),
        ),
        WaitCommand::ProgressReport { hours } => {
            let project = match serving_project(cx) {
                Ok(project) => project,
                Err(error) => return Task::ready(Err(error)),
            };
            let report = crate::progress_report::run_report(&project, hours, cx);
            cx.background_spawn(async move { Ok(json!({ "message": report.await? })) })
        }
        WaitCommand::Explain { item } => Task::ready(serving_project(cx).map(|project| {
            let snapshot = bongos_wait_graph::WaitGraph::snapshot(&project, cx);
            let now = (bongos_wait_graph::system_clock())();
            explain_reply(snapshot.as_deref(), &item, now)
        })),
        WaitCommand::ReleaseDeferred { run, person } => {
            let released =
                crate::deferred_approvals::release_for_peer(&run, person.as_deref(), peer, cx);
            cx.background_spawn(async move { Ok(json!({ "message": released.await? })) })
        }
        WaitCommand::PassJudge { run, person } => Task::ready(
            pass_judge(&run, person.as_deref(), peer, cx)
                .map(|message| json!({ "message": message })),
        ),
    }
}

/// The reply to `explain`: the text as the `message` and the structured form as `explain`.
pub fn explain_reply(
    snapshot: Option<&bongos_wait_graph_model::GraphSnapshot>,
    item: &str,
    now: i64,
) -> Value {
    let explanation = bongos_wait_graph::explain(snapshot, item, now);
    json!({ "message": explanation.text, "explain": explanation.json })
}

/// What a passed judge halt says.
pub fn passed_text(run: &str) -> String {
    format!("Passed the judge's halt of run {run}; it goes on")
}

/// Takes `run` on past its judge's halt for the person `peer` names, in this process's engine
/// (the writer's): believed only when `peer` may attest a person.
pub fn pass_judge(
    run: &str,
    person: Option<&str>,
    peer: &PeerIdentity,
    cx: &mut App,
) -> Result<String> {
    let engine = engine(cx)?;
    engine
        .pass_judge_for_peer(&run.to_string(), person, peer, cx)
        .map_err(|refusal| anyhow!("{refusal}"))?;
    Ok(passed_text(run))
}

/// Sends a client window's `workflow: resume` of a run its judge halted to the writer of the
/// run's project as `wait` `PassJudge`: the window writes nothing itself.
pub fn send_judge_pass(pass: JudgePass, cx: &mut App) -> Task<Result<String>> {
    let Some(access) = access_for(pass.task_id.as_deref(), cx) else {
        return Task::ready(Err(anyhow!("no engine host serves this project")));
    };
    send(&access, &WaitCommand::pass_judge(pass), cx)
}

/// The access of the project `task_id` belongs to, else of the only project open.
fn access_for(task_id: Option<&str>, cx: &App) -> Option<EngineAccess> {
    let Some(task_id) = task_id else {
        return EngineAccesses::only(cx);
    };
    let tree = bongos_work::WorkStore::global(cx)?.read(cx).snapshot()?;
    let task = tree.task_by_id(task_id)?;
    let repo = bongos_work::project_repo_of(task, cx)?;
    EngineAccesses::get(&repo.location().id, cx)
}

/// The key `named` of `run`, else the only one of `keys`; `what` names the keys in a refusal.
fn pick_key(run: &str, named: Option<&str>, keys: &[NodeKey], what: &str) -> Result<NodeKey> {
    if let Some(named) = named {
        return named
            .parse::<NodeKey>()
            .map_err(|_| anyhow!("{named} is not a step of a run (like build#1)"));
    }
    match keys {
        [only] => Ok(only.clone()),
        [] => bail!("run {run} has no {what}"),
        several => bail!(
            "run {run} has several {what}s: {}; name one",
            several
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn engine(cx: &App) -> Result<WorkflowEngine> {
    cx.try_global::<WorkflowEngine>()
        .cloned()
        .ok_or_else(|| anyhow!("this process runs no workflow engine"))
}

/// Answers the question `run` holds, as `by`, in this process's engine (the writer's).
pub fn answer(run: &str, key: Option<&str>, text: &str, by: &str, cx: &mut App) -> Result<String> {
    let text = text.trim();
    if text.is_empty() {
        bail!("say what the answer is");
    }
    let engine = engine(cx)?;
    let key = pick_key(run, key, &engine.held_questions(run), "held question")?;
    engine
        .answer(&run.to_string(), &key, text, by, cx)
        .map_err(|refusal| anyhow!("{refusal}"))?;
    Ok(format!("Answered the question of run {run} at {key}"))
}

/// Lets the blocked step of `run` go on, as `by`, in this process's engine (the writer's). A step
/// parked on a prerequisite is answered instead: its wait clears `by: Person` and it resumes told
/// `text`, which it then needs.
pub fn unblock(
    run: &str,
    key: Option<&str>,
    text: Option<&str>,
    by: &str,
    cx: &mut App,
) -> Result<String> {
    let engine = engine(cx)?;
    let mut keys = engine.blocked_steps(run);
    let parked: Vec<NodeKey> = engine
        .prereq_waits(&run.to_string())
        .into_iter()
        .map(|(key, _)| key)
        .filter(|key| !keys.contains(key))
        .collect();
    keys.extend(parked.iter().cloned());
    let what = if parked.is_empty() {
        "blocked step"
    } else {
        "blocked step or prerequisite wait"
    };
    let key = pick_key(run, key, &keys, what)?;
    let text = text.map(str::trim).filter(|text| !text.is_empty());
    if parked.contains(&key) {
        let Some(text) = text else {
            bail!("say what the step waiting on a prerequisite is to go on with");
        };
        engine
            .answer_prereq_wait(&run.to_string(), &key, by, text, cx)
            .map_err(|refusal| anyhow!("{refusal}"))?;
        return Ok(format!(
            "Answered the prerequisite wait of run {run} at {key}"
        ));
    }
    engine
        .unblock(&run.to_string(), &key, by, text, cx)
        .map_err(|refusal| anyhow!("{refusal}"))?;
    Ok(format!("Let the step {key} of run {run} go on"))
}

/// Sends `command` to the writer of `access`'s project (or runs it here, in the writer) and says
/// what it answered.
pub fn send(access: &EngineAccess, command: &WaitCommand, cx: &mut App) -> Task<Result<String>> {
    let sending = access.extension(WAIT_NAMESPACE, command.payload(), cx);
    cx.background_spawn(async move {
        let answer = sending.await?;
        Ok(answer
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("Probed")
            .to_string())
    })
}

/// Registers the actions of unattended runs on a workspace: `wait: probe now`, and
/// `decision: accept` and `decision: overturn`.
pub fn register(workspace: &mut Workspace) {
    workspace.register_action(probe_now_action);
    crate::decision_command::register(workspace);
    crate::throughput_command::register(workspace);
    crate::progress_report::register(workspace);
    crate::ledger_view::register(workspace);
    crate::routing_command::register(workspace);
}

fn show_toast(workspace: &mut Workspace, message: &str, cx: &mut Context<Workspace>) {
    struct WaitToast;
    workspace.show_toast(
        Toast::new(NotificationId::unique::<WaitToast>(), message.to_string()),
        cx,
    );
}

/// The run `wait: probe now` acts on, with its project: the active run view's run, else the only
/// run of an open project that waits on the environment.
fn target_run(workspace: &Workspace, cx: &App) -> Option<(String, String)> {
    let index = bongos_workflow::live_run_index()?;
    if let Some(run) = bongos_workflow_ui::run_view::active_run(workspace, cx) {
        let project = index
            .project_of(&run)
            .map(|repo| repo.location().id.clone())?;
        return Some((project, run));
    }
    let engine = cx.try_global::<bongos_workflow::WorkflowEngine>()?;
    let mut waiting = OpenProjectRepos::listed(cx).into_iter().flat_map(|loaded| {
        let repo = loaded.repo().clone();
        engine
            .live_runs_under(&repo.location().files)
            .into_iter()
            .filter(|run| {
                index
                    .live_run(run)
                    .is_some_and(|live| !live.state.env_waits.is_empty())
            })
            .map(move |run| (repo.location().id.clone(), run))
            .collect::<Vec<_>>()
    });
    match (waiting.next(), waiting.next()) {
        (Some(only), None) => Some(only),
        _ => None,
    }
}

fn probe_now_action(
    workspace: &mut Workspace,
    _: &ProbeNow,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if !crate::is_enabled(cx) {
        show_toast(workspace, OFF_MESSAGE, cx);
        return;
    }
    // In the Ledger view the row at point is the target.
    if let Some(view) = workspace.active_item_as::<crate::LedgerView>(cx) {
        view.update(cx, |view, cx| view.probe_now(cx));
        return;
    }
    let Some((project, run)) = target_run(workspace, cx) else {
        show_toast(workspace, NO_RUN_MESSAGE, cx);
        return;
    };
    let Some(access) = EngineAccesses::get(&project, cx) else {
        show_toast(workspace, "The project has no engine to probe with", cx);
        return;
    };
    let sending = send(
        &access,
        &WaitCommand::ProbeNow {
            target: ProbeTarget::Run(run),
        },
        cx,
    );
    cx.spawn_in(window, async move |workspace, cx| {
        let message = match sending.await {
            Ok(message) => message,
            Err(error) => format!("{error:#}"),
        };
        workspace
            .update(cx, |workspace, cx| show_toast(workspace, &message, cx))
            .ok();
    })
    .detach();
}
