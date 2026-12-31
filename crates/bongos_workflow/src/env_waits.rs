//! The seams of environment waits (feature 53, D3) and the engine's side of them.
//!
//! While `unattended_runs.enabled` is on, a node whose try fails with an environment failure
//! waits instead of failing or being retried ([`crate::runtime::Runtime::record_env_waits`]).
//! Another crate fills two seams here, neither of which names a type of its own:
//! - [`EnvironmentProbes`]: what is done about each wait ([`EnvironmentProbe::action_for`]) and
//!   whether the environment is fine again ([`EnvironmentProbe::recheck`]). With none set every
//!   wait is `Ask`, and only a person clears it.
//! - [`NodeStartGates`]: asked before a node's process starts; a gate's `Wait` makes the key wait
//!   on the environment with no session. A gate never runs the project profile's verify, which
//!   runs once per run at its start.
//!
//! [`WorkflowEngine::probe_now`] rechecks a run's waits at once, and [`WorkflowEngine::clear_wait`]
//! ends one: the waiting key then reruns from its start as a new try that does not count against
//! `retries`, and every completed key keeps its result.

use std::collections::BTreeMap;
use std::rc::Rc;

use bongos_workflow_model::definition::Node;
use bongos_workflow_model::{
    ClearedBy, EnvWait, Failure, FailureWait, NodeKey, RunState, WaitAction, WaitKey,
};
use gpui::{App, AppContext as _, Task};

use crate::WorkflowEngine;
use crate::extensions::EngineExtensions;
use crate::lifecycle::{Refusal, RefusalKind, RunId};

/// A start gate's answer for one key.
#[derive(Debug, Clone, PartialEq)]
pub enum NodeGo {
    /// Start it.
    Go,
    /// Do not start it: it waits on the environment for this failure, with no session.
    Wait(Failure),
}

/// What a recheck of a wait found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recheck {
    /// The environment is fine again: the wait clears.
    Clear,
    /// Still not fine, with what was read.
    Still(String),
}

/// A wait the runtime is about to append for a node key: the run, its state before the wait,
/// the key, the failure it waits on and the time it starts (RFC 3339).
pub struct WaitDue<'a> {
    pub run: &'a str,
    pub state: &'a RunState,
    pub key: &'a NodeKey,
    pub failure: &'a Failure,
    /// For a reason the workflow declares, what its declaration says to do about it.
    pub declared: Option<FailureWait>,
    pub now: &'a str,
}

/// Reads the environment for the engine's waits. Called on the main thread, the methods but
/// `recheck` with the engine locked, so none may lock the engine itself.
pub trait EnvironmentProbe {
    /// What is done about a wait for `failure`.
    fn action_for(&self, failure: &Failure) -> WaitAction;

    /// The wait appended for `due`: by default the failure's, with [`Self::action_for`], since
    /// `due.now`. A probe may word what it waits for, set its next check, or hand it to a person
    /// at once from the run's state.
    fn wait_for(&self, due: &WaitDue<'_>) -> EnvWait {
        EnvWait::for_failure(due.failure, self.action_for(due.failure), due.now)
    }

    /// Whether this probe rechecks `wait` at all; a wait it does not is left to a person.
    fn checks(&self, _wait: &EnvWait) -> bool {
        true
    }

    /// Whether the environment the wait of `run` at `key` waits for is fine again.
    fn recheck(&self, run: &str, key: &WaitKey, wait: &EnvWait, cx: &mut App) -> Task<Recheck>;
}

/// The environment probe of the app, set by the crate that reads the environment, held by
/// [`EngineExtensions::environment_probes`].
pub struct EnvironmentProbes;

impl EnvironmentProbes {
    /// Probes the environment with `probe` from now on; a later one replaces it.
    pub fn set(probe: Rc<dyn EnvironmentProbe>, cx: &mut App) {
        EngineExtensions::update(cx, |extensions| extensions.environment_probes.set(probe));
    }

    pub fn get(cx: &App) -> Option<Rc<dyn EnvironmentProbe>> {
        EngineExtensions::try_read(cx).and_then(|extensions| extensions.environment_probes.get())
    }

    /// The probe's action for `failure`; `Ask` with no probe set.
    pub fn action_for(failure: &Failure, cx: &App) -> WaitAction {
        Self::get(cx).map_or(WaitAction::Ask, |probe| probe.action_for(failure))
    }
}

/// Asked before a node's process starts.
pub trait NodeStartGate {
    fn before_node(&self, run: &str, key: &NodeKey, node: &Node, cx: &mut App) -> Task<NodeGo>;
}

/// The start gates of the app, asked in registration order before every start of a key while
/// environment waits are on. The first `Wait` decides; the key starts once every gate said `Go`.
/// Held by [`EngineExtensions::node_start_gates`].
pub struct NodeStartGates;

impl NodeStartGates {
    pub fn register(gate: Rc<dyn NodeStartGate>, cx: &mut App) {
        EngineExtensions::update(cx, |extensions| extensions.node_start_gates.push(gate));
    }

    /// Whether any gate is registered.
    pub fn any(cx: &App) -> bool {
        EngineExtensions::try_read(cx)
            .is_some_and(|extensions| !extensions.node_start_gates.is_empty())
    }

    fn all(cx: &App) -> Vec<Rc<dyn NodeStartGate>> {
        EngineExtensions::try_read(cx)
            .map(|extensions| extensions.node_start_gates.snapshot().to_vec())
            .unwrap_or_default()
    }
}

/// The runtime's questions to the start gates and their answers. The runtime asks
/// ([`StartGateQueue::ask`]) at each start of a key; the engine takes the new questions, asks
/// every gate and answers. An answer is taken once, by the start it answers.
#[derive(Debug, Default)]
pub struct StartGateQueue {
    /// Every key asked about and not started since, with its answer once there is one.
    asked: BTreeMap<(String, NodeKey), Option<NodeGo>>,
    /// The questions the engine has not taken yet.
    requests: Vec<(String, NodeKey)>,
}

impl StartGateQueue {
    /// The answer for `key` of `run`, taken; `None` while the gates have not answered, after
    /// queueing the question the first time.
    pub fn ask(&mut self, run: &str, key: &NodeKey) -> Option<NodeGo> {
        let id = (run.to_string(), key.clone());
        match self.asked.get(&id) {
            Some(Some(_)) => self.asked.remove(&id).flatten(),
            Some(None) => None,
            None => {
                self.asked.insert(id.clone(), None);
                self.requests.push(id);
                None
            }
        }
    }

    /// Whether `key` of `run` was asked about and has no answer yet.
    pub fn is_pending(&self, run: &str, key: &NodeKey) -> bool {
        matches!(self.asked.get(&(run.to_string(), key.clone())), Some(None))
    }

    /// The questions since the last call, oldest first.
    pub fn take_requests(&mut self) -> Vec<(String, NodeKey)> {
        std::mem::take(&mut self.requests)
    }

    /// Records the gates' answer for `key` of `run`; an answer to nothing asked is dropped.
    pub fn answer(&mut self, run: &str, key: &NodeKey, go: NodeGo) {
        if let Some(answer) = self.asked.get_mut(&(run.to_string(), key.clone())) {
            *answer = Some(go);
        }
    }

    /// Forgets every question about `run` (it left this process).
    pub fn forget_run(&mut self, run: &str) {
        self.asked.retain(|(asked, _), _| asked != run);
        self.requests.retain(|(asked, _)| asked != run);
    }
}

impl WorkflowEngine {
    /// Appends the environment waits the runs call for, with the probe's action for each, and
    /// asks the start gates the runtime's new questions. Run at every publish.
    pub(crate) fn drive_env_waits(&self, cx: &mut App) {
        let probe = EnvironmentProbes::get(cx);
        let wait_for = |due: &WaitDue<'_>| match probe.as_ref() {
            Some(probe) => probe.wait_for(due),
            None => EnvWait::for_failure(due.failure, WaitAction::Ask, due.now),
        };
        let requests: Vec<(String, NodeKey, Option<Node>)> = {
            let mut lifecycle = self.lifecycle();
            if !lifecycle.runtime().env_waits_on() {
                return;
            }
            lifecycle.record_env_waits(&wait_for);
            let goal_of = crate::prereq_waits::PrereqGoals::get(cx);
            lifecycle.record_prereq_waits(&|run, report| {
                goal_of
                    .as_ref()
                    .map(|goal_of| goal_of(run, report, cx))
                    .unwrap_or_default()
            });
            let requests = lifecycle.runtime_mut().start_gates_mut().take_requests();
            requests
                .into_iter()
                .map(|(run, key)| {
                    let node = lifecycle
                        .runtime()
                        .definition(&run)
                        .and_then(|definition| definition.node(&key.node))
                        .cloned();
                    (run, key, node)
                })
                .collect()
        };
        let gates = NodeStartGates::all(cx);
        for (run, key, node) in requests {
            let tasks: Vec<Task<NodeGo>> = match &node {
                Some(node) => gates
                    .iter()
                    .map(|gate| gate.before_node(&run, &key, node, cx))
                    .collect(),
                None => Vec::new(),
            };
            let engine = self.clone();
            cx.spawn(async move |cx| {
                let mut answer = NodeGo::Go;
                for task in tasks {
                    if let NodeGo::Wait(failure) = task.await {
                        answer = NodeGo::Wait(failure);
                        break;
                    }
                }
                cx.update(|cx| {
                    engine
                        .lifecycle()
                        .runtime_mut()
                        .start_gates_mut()
                        .answer(&run, &key, answer);
                    engine.wake(cx);
                });
            })
            .detach();
        }
    }

    /// Rechecks every environment wait of `run` at once with the environment probe (`wait: probe
    /// now`): a wait found fine is cleared ([`ClearedBy::Recheck`]); one still not fine stays,
    /// with what was read. Refused when the run waits on nothing, and when no probe is set (only
    /// a person clears a wait then).
    pub fn probe_now(&self, run: &RunId, cx: &mut App) -> Result<(), Refusal> {
        self.recheck_waits(run, ClearedBy::Recheck, cx)
            .map(Task::detach)
    }

    /// [`Self::probe_now`], recording `by` on each wait it clears ([`ClearedBy::Probe`] for the
    /// probe's own schedule). The task resolves once every recheck it began has been recorded
    /// (and a wait found fine cleared), so a caller can await a recheck in flight; dropping it
    /// does not stop the rechecks.
    pub fn recheck_waits(
        &self,
        run: &RunId,
        by: ClearedBy,
        cx: &mut App,
    ) -> Result<Task<()>, Refusal> {
        let waits: Vec<(WaitKey, EnvWait, u32)> = {
            let lifecycle = self.lifecycle();
            let state = lifecycle.state(run).ok_or_else(|| {
                Refusal::new(
                    RefusalKind::UnknownRun,
                    format!("No run {run} is loaded."),
                    "Pick a run that waits on the environment.",
                )
            })?;
            state
                .env_waits
                .iter()
                .map(|(key, wait)| {
                    let count = state.env_wait_count.get(key).copied().unwrap_or(0);
                    (key.clone(), wait.clone(), count)
                })
                .collect()
        };
        if waits.is_empty() {
            return Err(Refusal::new(
                RefusalKind::WrongState,
                format!("Run {run} is not waiting on the environment."),
                "",
            ));
        }
        let nothing_checks = || {
            Refusal::new(
                RefusalKind::WrongState,
                format!("Nothing can check the environment of run {run} here."),
                "Fix it by hand, then resume the run.",
            )
        };
        let Some(probe) = EnvironmentProbes::get(cx) else {
            return Err(nothing_checks());
        };
        let waits: Vec<(WaitKey, EnvWait, u32)> = waits
            .into_iter()
            .filter(|(_, wait, _)| probe.checks(wait))
            .collect();
        if waits.is_empty() {
            return Err(nothing_checks());
        }
        let mut recorded = Vec::new();
        for (key, wait, count) in waits {
            let task = probe.recheck(run, &key, &wait, cx);
            let engine = self.clone();
            let run = run.clone();
            let (done, finished) = futures::channel::oneshot::channel::<()>();
            cx.spawn(async move |cx| {
                let found = task.await;
                cx.update(|cx| engine.recheck_found(&run, &key, count, found, by, cx));
                done.send(()).ok();
            })
            .detach();
            recorded.push(finished);
        }
        Ok(cx.background_spawn(async move {
            for finished in recorded {
                finished.await.ok();
            }
        }))
    }

    /// Records what a recheck of `run`'s wait at `key` (its `count`-th) found, and clears it when
    /// fine. A wait cleared or replaced meanwhile is left alone.
    fn recheck_found(
        &self,
        run: &RunId,
        key: &WaitKey,
        count: u32,
        found: Recheck,
        by: ClearedBy,
        cx: &mut App,
    ) {
        let (ok, reading) = match &found {
            Recheck::Clear => (true, String::new()),
            Recheck::Still(reading) => (false, reading.clone()),
        };
        let recorded = self.act(cx, |lifecycle, _| {
            lifecycle.record_recheck(run, key, count, ok, reading)
        });
        if recorded.is_err() {
            log::debug!("workflows: a recheck of run {run} found its wait already gone");
            return;
        }
        if found == Recheck::Clear
            && let Err(refusal) = self.act(cx, |lifecycle, _| {
                lifecycle.clear_wait(run, key, by, Some(count))
            })
        {
            log::debug!("workflows: run {run}: {refusal}");
        }
    }

    /// Makes `run`'s wait at `key` one only a person clears, saying why (a usage wait past its
    /// bounds). Refused when there is no such wait.
    pub fn ask_wait(
        &self,
        run: &RunId,
        key: &WaitKey,
        waits_for: String,
        cx: &mut App,
    ) -> Result<(), Refusal> {
        self.act(cx, |lifecycle, _| lifecycle.ask_wait(run, key, waits_for))
    }

    /// Records a cleanup run for `run`'s wait at `key` (`EnvCleanupRan`), its `try_n`-th, with
    /// what came of it ([`CLEANUP_CANCELLED`](bongos_workflow_model::record::CLEANUP_CANCELLED)
    /// for one stopped by a handover, which is not counted).
    pub fn record_cleanup(
        &self,
        run: &RunId,
        key: &WaitKey,
        try_n: u32,
        outcome: String,
        cx: &mut App,
    ) -> Result<(), Refusal> {
        self.act(cx, |lifecycle, _| {
            lifecycle.record_cleanup(run, key, try_n, outcome)
        })
    }

    /// Records a probe of whether a usage limit reset in `run`'s log.
    pub fn record_usage_probe(
        &self,
        run: &RunId,
        ok: bool,
        cost_usd: f64,
        cx: &mut App,
    ) -> Result<(), Refusal> {
        self.act(cx, |lifecycle, _| {
            lifecycle.record_usage_probe(run, ok, cost_usd)
        })
    }

    /// Ends `run`'s environment wait at `key` (`None` for a wait of the whole run), as `by`:
    /// what the environment handler calls when its recheck passes, and a person's clear. The
    /// waiting key reruns from its start as a new try not counted against `retries`; a check
    /// held with no verdict reruns through 47's resume. Refused when there is no such wait, so a
    /// second clear never reruns the key twice.
    pub fn clear_wait(
        &self,
        run: &RunId,
        key: &WaitKey,
        by: ClearedBy,
        cx: &mut App,
    ) -> Result<(), Refusal> {
        if key.is_some() {
            return self.act(cx, |lifecycle, _| lifecycle.clear_wait(run, key, by, None));
        }
        // The wait of the whole run may be its start's: it goes on with its trees made now.
        self.act_on_start(run, cx, |engine, cx| {
            engine.act(cx, |lifecycle, _| lifecycle.clear_wait(run, key, by, None))
        })
    }
}
