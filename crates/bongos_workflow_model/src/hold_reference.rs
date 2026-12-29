//! Frozen reference copies of the hold and status predicates over [`RunState`], and the states to
//! compare them on, for the agreement tests of the hold folds.
//!
//! Each copy is the predicate as it stood before the folds, copied verbatim apart from reading
//! every field through one getter in [`get`]. The states are built through one setter per field
//! (`set_<field>`). A regrouping of `RunState` changes only those getters and setters, never a
//! copy. Nothing here reads a clock or does I/O.
//!
//! The copies, and where they were copied from:
//! - [`ReferenceStatus::of`]: `RunStatus::of` (`bongos_workflow/src/lifecycle.rs`);
//! - [`is_held`], [`held_on_ask_only`] and [`held`]: `LiveRun`'s three checks
//!   (`bongos_workflow/src/runtime.rs`), `held` taking the pool as a predicate and a flag;
//! - [`lifecycle`], [`attention`], [`is_over`] and [`judge_halt`]: the `RunState` methods
//!   (`record.rs`);
//! - [`wait_lists`]: the lists the wait graph's run source reads
//!   (`bongos_unattended/src/wait_graph_runs.rs`), less a prerequisite's `known`, which reads the
//!   work tree and not the run state.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::json;

use crate::failure::{Failure, FailureReason};
use crate::prereq::{CannotArrive, PrereqPoint, PrereqWait};
use crate::record::{
    Attention, ConsentPending, EndState, EnvWait, Event, FinishedNode, JudgeVerdict, Judgment,
    Lifecycle, NodeKey, Question, RunState, RunningNode, StopItem, WaitAction, WaitKey, replay,
};
use crate::record_fixtures::{every_event, failed, finished, key, started};

/// A copy of `bongos_workflow`'s `RunStatus`, whose crate this one cannot name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReferenceStatus {
    Queued,
    Running,
    Pausing,
    Paused,
    Halted,
    WaitingOnYou,
    Failed,
    Succeeded,
    Cancelled,
}

impl ReferenceStatus {
    /// Frozen copy of `RunStatus::of`.
    pub fn of(state: &RunState) -> Self {
        if get::cancelled(state) {
            return Self::Cancelled;
        }
        match get::ended(state) {
            Some((EndState::Succeeded, _)) => return Self::Succeeded,
            Some((EndState::Failed, _)) => return Self::Failed,
            None => {}
        }
        if get::halted(state) {
            Self::Halted
        } else if !get::interrupted(state).is_empty()
            || !get::open_gates(state).is_empty()
            || !get::held(state).is_empty()
            || !get::questions(state).is_empty()
            || !get::blocked(state).is_empty()
            || get::ending(state).is_some()
            || get::env_waits(state)
                .values()
                .any(|wait| wait.action == WaitAction::Ask)
        {
            Self::WaitingOnYou
        } else if get::paused(state) {
            if get::running(state).is_empty() {
                Self::Paused
            } else {
                Self::Pausing
            }
        } else if get::running(state).is_empty() && get::finished(state).is_empty() {
            Self::Queued
        } else {
            Self::Running
        }
    }
}

/// Frozen copy of `LiveRun::is_held`.
pub fn is_held(state: &RunState) -> bool {
    get::cancelled(state)
        || get::ended(state).is_some()
        || get::halted(state)
        || !get::interrupted(state).is_empty()
        || !get::held(state).is_empty()
        || !get::env_waits(state).is_empty()
        || !get::questions(state).is_empty()
        || !get::blocked(state).is_empty()
        || !get::prereq_waits(state).is_empty()
}

/// Frozen copy of `LiveRun::held_on_ask_only`.
pub fn held_on_ask_only(state: &RunState) -> bool {
    !get::cancelled(state)
        && get::ended(state).is_none()
        && !get::halted(state)
        && get::interrupted(state).is_empty()
        && get::consent_pending(state).is_some()
        && get::held(state)
            .values()
            .all(|failure| failure.reason == FailureReason::SandboxRequired)
}

/// Frozen copy of `LiveRun::held`: `forced` is `LiveRun::forced` (whether a key waits for its
/// admission after a resume or a retry step), `any_forced` whether any pool wait is forced.
pub fn held(state: &RunState, forced: &dyn Fn(&NodeKey) -> bool, any_forced: bool) -> bool {
    if !is_held(state) {
        return false;
    }
    if !any_forced
        || get::cancelled(state)
        || get::halted(state)
        || !get::held(state).is_empty()
        || !get::env_waits(state).is_empty()
        || !get::questions(state).is_empty()
        || !get::blocked(state).is_empty()
        || !get::prereq_waits(state).is_empty()
        || is_over(state)
    {
        return true;
    }
    !get::interrupted(state).keys().all(|key| forced(key))
}

/// Frozen copy of [`RunState::lifecycle`].
pub fn lifecycle(state: &RunState) -> Lifecycle {
    if get::cancelled(state) {
        Lifecycle::Cancelled
    } else if let Some((state, _)) = get::ended(state) {
        Lifecycle::Ended(*state)
    } else if get::halted(state) {
        Lifecycle::Halted
    } else if get::paused(state) {
        Lifecycle::Paused
    } else if !get::running(state).is_empty() || !get::finished(state).is_empty() {
        Lifecycle::Running
    } else if get::queued(state) {
        Lifecycle::Queued
    } else if get::created(state) {
        Lifecycle::Created
    } else {
        Lifecycle::New
    }
}

/// Frozen copy of [`RunState::is_over`], which [`held`] reads.
pub fn is_over(state: &RunState) -> bool {
    get::cancelled(state) || matches!(get::ended(state), Some((EndState::Succeeded, _)))
}

/// Frozen copy of [`RunState::judge_halt`], which [`attention`] and [`wait_lists`] read.
pub fn judge_halt(state: &RunState) -> Option<&Judgment> {
    get::judged(state).as_ref().filter(|judgment| {
        get::halted(state) && !get::pre_passed(state) && judgment.verdict == JudgeVerdict::Halt
    })
}

/// Frozen copy of [`RunState::attention`].
pub fn attention(state: &RunState) -> Option<Attention> {
    if let Some((key, question)) = get::open_gates(state).iter().next() {
        let mut text = format!("Waiting on you: gate at {}", key.node);
        if !question.is_empty() {
            text.push_str(&format!(": {question}"));
        }
        return Some(Attention::WaitingOnYou(text));
    }
    if let Some(question) = get::questions(state).values().next() {
        return Some(Attention::WaitingOnYou(format!(
            "Waiting on you: question: {}",
            question.question
        )));
    }
    if let Some(stop) = get::blocked(state).values().next() {
        return Some(Attention::WaitingOnYou(format!(
            "Waiting on you: stop list, {}",
            stop.label()
        )));
    }
    if let Some((key, failure)) = get::held(state).iter().find(|(key, failure)| {
        failure.reason == FailureReason::CheckNoVerdict
            && !get::env_waits(state).contains_key(&Some((*key).clone()))
    }) {
        let mut text = format!("Waiting on you: {}, {}", failure.reason.label(), key.node);
        if !failure.detail.is_empty() {
            text.push_str(&format!(": {}", failure.detail));
        }
        return Some(Attention::WaitingOnYou(text));
    }
    if let Some((key, wait)) = get::env_waits(state)
        .iter()
        .find(|(_, wait)| wait.action == WaitAction::Ask)
    {
        return Some(Attention::WaitingOnYou(wait.text(key.as_ref())));
    }
    if let Some(judgment) = judge_halt(state) {
        return Some(Attention::WaitingOnYou(judgment.halt_text()));
    }
    if let Some((key, wait)) = get::env_waits(state).iter().next() {
        return Some(Attention::WaitingOnEnvironment(wait.text(key.as_ref())));
    }
    get::prereq_waits(state)
        .values()
        .next()
        .map(|wait| Attention::WaitingOnWork(wait.text()))
}

/// What the wait graph's run source reads of one run state.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReferenceWaits {
    /// Names of the open gates.
    pub gates: Vec<String>,
    /// Keys of the held questions.
    pub questions: Vec<String>,
    /// Ids of the stop-list entries.
    pub stops: Vec<String>,
    pub judge_halt: bool,
    pub halted: bool,
    pub prereqs: Vec<ReferencePrereq>,
}

/// One prerequisite edge of [`ReferenceWaits`]: its target and the record's `CannotArrive`.
#[derive(Debug, Clone, PartialEq)]
pub struct ReferencePrereq {
    pub target: String,
    pub cannot: Option<CannotArrive>,
}

/// Frozen copy of the wait graph's lists of a run (`RunsSource::collect`).
pub fn wait_lists(state: &RunState) -> ReferenceWaits {
    ReferenceWaits {
        gates: get::open_gates(state)
            .keys()
            .map(ToString::to_string)
            .collect(),
        questions: get::questions(state)
            .keys()
            .map(ToString::to_string)
            .collect(),
        stops: get::blocked(state)
            .values()
            .map(|stop| stop.id.clone())
            .collect(),
        judge_halt: judge_halt(state).is_some(),
        halted: get::halted(state),
        prereqs: get::prereq_waits(state)
            .iter()
            .map(|(key, wait)| ReferencePrereq {
                target: wait.target.clone(),
                cannot: get::prereq_cannot_arrive(state).get(key).cloned(),
            })
            .collect(),
    }
}

/// One getter per field the copies read: the only place they touch `RunState`'s layout.
pub mod get {
    use std::collections::BTreeMap;

    use crate::failure::Failure;
    use crate::prereq::{CannotArrive, PrereqWait};
    use crate::record::{
        ConsentPending, EndState, EnvWait, FinishedNode, Judgment, NodeKey, Question, RunState,
        RunningNode, StopItem, WaitKey,
    };

    pub fn cancelled(state: &RunState) -> bool {
        state.cancelled
    }

    pub fn ended(state: &RunState) -> &Option<(EndState, Option<Failure>)> {
        &state.ended
    }

    pub fn halted(state: &RunState) -> bool {
        state.halted
    }

    pub fn paused(state: &RunState) -> bool {
        state.paused
    }

    pub fn running(state: &RunState) -> &BTreeMap<NodeKey, RunningNode> {
        &state.running
    }

    pub fn finished(state: &RunState) -> &Vec<FinishedNode> {
        &state.finished
    }

    pub fn queued(state: &RunState) -> bool {
        state.queued
    }

    pub fn created(state: &RunState) -> bool {
        state.created
    }

    pub fn interrupted(state: &RunState) -> &BTreeMap<NodeKey, Option<RunningNode>> {
        &state.interrupted
    }

    pub fn open_gates(state: &RunState) -> &BTreeMap<NodeKey, String> {
        &state.open_gates
    }

    pub fn held(state: &RunState) -> &BTreeMap<NodeKey, Failure> {
        &state.held
    }

    pub fn questions(state: &RunState) -> &BTreeMap<NodeKey, Question> {
        &state.questions
    }

    pub fn blocked(state: &RunState) -> &BTreeMap<NodeKey, StopItem> {
        &state.blocked
    }

    pub fn ending(state: &RunState) -> &Option<Option<String>> {
        &state.ending
    }

    pub fn env_waits(state: &RunState) -> &BTreeMap<WaitKey, EnvWait> {
        &state.env_waits
    }

    pub fn prereq_waits(state: &RunState) -> &BTreeMap<NodeKey, PrereqWait> {
        &state.prereq_waits
    }

    pub fn prereq_cannot_arrive(state: &RunState) -> &BTreeMap<NodeKey, CannotArrive> {
        &state.prereq_cannot_arrive
    }

    pub fn consent_pending(state: &RunState) -> &Option<ConsentPending> {
        &state.consent_pending
    }

    pub fn judged(state: &RunState) -> &Option<Judgment> {
        &state.judged
    }

    pub fn pre_passed(state: &RunState) -> bool {
        state.pre_passed
    }
}

// One setter per field: the only place the state builders touch `RunState`'s layout.

pub fn set_cancelled(state: &mut RunState, cancelled: bool) {
    state.cancelled = cancelled;
}

pub fn set_ended(state: &mut RunState, ended: Option<(EndState, Option<Failure>)>) {
    state.ended = ended;
}

pub fn set_halted(state: &mut RunState, halted: bool) {
    state.halted = halted;
}

pub fn set_paused(state: &mut RunState, paused: bool) {
    state.paused = paused;
}

pub fn set_running(state: &mut RunState, running: BTreeMap<NodeKey, RunningNode>) {
    state.running = running;
}

pub fn set_finished(state: &mut RunState, finished: Vec<FinishedNode>) {
    state.finished = finished;
}

pub fn set_queued(state: &mut RunState, queued: bool) {
    state.queued = queued;
}

pub fn set_created(state: &mut RunState, created: bool) {
    state.created = created;
}

pub fn set_interrupted(state: &mut RunState, interrupted: BTreeMap<NodeKey, Option<RunningNode>>) {
    state.interrupted = interrupted;
}

pub fn set_open_gates(state: &mut RunState, open_gates: BTreeMap<NodeKey, String>) {
    state.open_gates = open_gates;
}

pub fn set_held(state: &mut RunState, held: BTreeMap<NodeKey, Failure>) {
    state.held = held;
}

pub fn set_questions(state: &mut RunState, questions: BTreeMap<NodeKey, Question>) {
    state.questions = questions;
}

pub fn set_blocked(state: &mut RunState, blocked: BTreeMap<NodeKey, StopItem>) {
    state.blocked = blocked;
}

pub fn set_ending(state: &mut RunState, ending: Option<Option<String>>) {
    state.ending = ending;
}

pub fn set_env_waits(state: &mut RunState, env_waits: BTreeMap<WaitKey, EnvWait>) {
    state.env_waits = env_waits;
}

pub fn set_prereq_waits(state: &mut RunState, prereq_waits: BTreeMap<NodeKey, PrereqWait>) {
    state.prereq_waits = prereq_waits;
}

pub fn set_prereq_cannot_arrive(
    state: &mut RunState,
    prereq_cannot_arrive: BTreeMap<NodeKey, CannotArrive>,
) {
    state.prereq_cannot_arrive = prereq_cannot_arrive;
}

pub fn set_consent_pending(state: &mut RunState, consent_pending: Option<ConsentPending>) {
    state.consent_pending = consent_pending;
}

pub fn set_judged(state: &mut RunState, judged: Option<Judgment>) {
    state.judged = judged;
}

pub fn set_pre_passed(state: &mut RunState, pre_passed: bool) {
    state.pre_passed = pre_passed;
}

/// The fields the copies read, in the order of the bits of a subset in [`subset_states`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Cancelled,
    Ended,
    Halted,
    Paused,
    Running,
    Finished,
    Queued,
    Created,
    Interrupted,
    OpenGates,
    Held,
    Questions,
    Blocked,
    Ending,
    EnvWaits,
    PrereqWaits,
    PrereqCannotArrive,
    ConsentPending,
    Judged,
    PrePassed,
}

/// Every field the copies read.
pub const FIELDS: [Field; 20] = [
    Field::Cancelled,
    Field::Ended,
    Field::Halted,
    Field::Paused,
    Field::Running,
    Field::Finished,
    Field::Queued,
    Field::Created,
    Field::Interrupted,
    Field::OpenGates,
    Field::Held,
    Field::Questions,
    Field::Blocked,
    Field::Ending,
    Field::EnvWaits,
    Field::PrereqWaits,
    Field::PrereqCannotArrive,
    Field::ConsentPending,
    Field::Judged,
    Field::PrePassed,
];

/// The fields that hold a run or say why it is held: [`FIELDS`] less the phase fields (`paused`,
/// `running`, `finished`, `queued`, `created`) and `prereq_cannot_arrive`, which only the wait
/// lists read.
pub const HOLD_FIELDS: [Field; 14] = [
    Field::Cancelled,
    Field::Ended,
    Field::Halted,
    Field::Interrupted,
    Field::OpenGates,
    Field::Held,
    Field::Questions,
    Field::Blocked,
    Field::Ending,
    Field::EnvWaits,
    Field::PrereqWaits,
    Field::ConsentPending,
    Field::Judged,
    Field::PrePassed,
];

/// The first key of every map the states fill.
pub fn alpha() -> NodeKey {
    key("alpha")
}

/// The second key of every map the states fill.
pub fn beta() -> NodeKey {
    key("beta")
}

fn failure_at(reason: FailureReason, key: &NodeKey, detail: &str) -> Failure {
    Failure::new(reason, Some(key.clone()), detail)
}

fn running_node(try_number: u32) -> RunningNode {
    RunningNode {
        try_number,
        pid: 4000 + try_number,
        pid_start_time: 123_456,
    }
}

fn finished_node(key: NodeKey, failure: Option<Failure>) -> FinishedNode {
    FinishedNode {
        key,
        try_number: 1,
        result: failure.is_none().then(|| json!({ "ok": true })),
        failure,
        cost_usd: 0.5,
        turns: Some(3),
        elapsed_ms: 1500,
        session_id: None,
        tokens: None,
        stop: Default::default(),
        had_start: true,
    }
}

fn env_wait(reason: FailureReason, key: Option<&NodeKey>, action: WaitAction) -> EnvWait {
    let failure = Failure::new(reason, key.cloned(), "the disk is full");
    EnvWait::for_failure(&failure, action, "2026-01-02T03:04:05Z")
}

fn prereq_wait(target: &str) -> PrereqWait {
    PrereqWait {
        target: target.to_string(),
        todo: None,
        point: PrereqPoint::TodoDone,
        needs: "its schema".to_string(),
        why: "the step reads it".to_string(),
        since: "2026-01-02T03:04:05Z".to_string(),
        goal: String::new(),
    }
}

fn question(text: &str) -> Question {
    Question {
        question: text.to_string(),
        options: vec!["yes".to_string(), "no".to_string()],
        recommended: Some("yes".to_string()),
        why: String::new(),
    }
}

impl Field {
    /// How many values [`Field::put`] has for the field; the first is its representative value.
    pub fn variants(self) -> usize {
        match self {
            Self::Ended | Self::OpenGates | Self::Ending | Self::Judged => 2,
            Self::EnvWaits => 4,
            Self::Held => 5,
            _ => 1,
        }
    }

    /// Sets the field of `state` to its value number `variant` (modulo [`Field::variants`]).
    /// Every map gets two entries, `alpha` then `beta` (`None` then `alpha` for the environment
    /// waits), and the variants differ in which entry comes first with a given value.
    pub fn put(self, state: &mut RunState, variant: usize) {
        let variant = variant % self.variants();
        let (a, b) = (alpha(), beta());
        match self {
            Self::Cancelled => set_cancelled(state, true),
            Self::Ended => set_ended(
                state,
                Some(match variant {
                    0 => (EndState::Succeeded, None),
                    _ => (
                        EndState::Failed,
                        Some(failure_at(
                            FailureReason::NoRouteForResult,
                            &a,
                            "verdict = maybe",
                        )),
                    ),
                }),
            ),
            Self::Halted => set_halted(state, true),
            Self::Paused => set_paused(state, true),
            Self::Running => set_running(
                state,
                BTreeMap::from([(a, running_node(1)), (b, running_node(2))]),
            ),
            Self::Finished => set_finished(
                state,
                vec![
                    finished_node(a, None),
                    finished_node(
                        b.clone(),
                        Some(failure_at(FailureReason::AgentExitedNonzero, &b, "exit 2")),
                    ),
                ],
            ),
            Self::Queued => set_queued(state, true),
            Self::Created => set_created(state, true),
            Self::Interrupted => set_interrupted(
                state,
                BTreeMap::from([(a, Some(running_node(1))), (b, None)]),
            ),
            Self::OpenGates => {
                let (first, second) = match variant {
                    0 => ("Approve the plan?", ""),
                    _ => ("", "Ship it?"),
                };
                set_open_gates(
                    state,
                    BTreeMap::from([(a, first.to_string()), (b, second.to_string())]),
                )
            }
            Self::Held => {
                use FailureReason::{AgentExitedNonzero, CheckNoVerdict, SandboxRequired};
                let (first, second) = match variant {
                    0 => (SandboxRequired, SandboxRequired),
                    1 => (CheckNoVerdict, SandboxRequired),
                    2 => (SandboxRequired, CheckNoVerdict),
                    3 => (AgentExitedNonzero, CheckNoVerdict),
                    _ => (CheckNoVerdict, CheckNoVerdict),
                };
                set_held(
                    state,
                    BTreeMap::from([
                        (
                            a.clone(),
                            failure_at(first, &a, "tests: the runner crashed"),
                        ),
                        (b.clone(), failure_at(second, &b, "")),
                    ]),
                )
            }
            Self::Questions => set_questions(
                state,
                BTreeMap::from([
                    (a, question("Which schema?")),
                    (b, question("Keep the old name?")),
                ]),
            ),
            Self::Blocked => set_blocked(
                state,
                BTreeMap::from([
                    (
                        a,
                        StopItem {
                            id: "secret".to_string(),
                            text: "a secret in the diff".to_string(),
                            detail: "an API key in config.toml".to_string(),
                        },
                    ),
                    (
                        b,
                        StopItem {
                            id: "deletions".to_string(),
                            text: String::new(),
                            detail: String::new(),
                        },
                    ),
                ]),
            ),
            Self::Ending => set_ending(
                state,
                Some(match variant {
                    0 => None,
                    _ => Some("change-1".to_string()),
                }),
            ),
            Self::EnvWaits => {
                use WaitAction::{Ask, Cleanup, Wait};
                let (first, second) = match variant {
                    0 => (Wait, Ask),
                    1 => (Ask, Wait),
                    2 => (Cleanup { tries: 2 }, Wait),
                    _ => (Wait, Wait),
                };
                set_env_waits(
                    state,
                    BTreeMap::from([
                        (None, env_wait(FailureReason::DiskBelowFloor, None, first)),
                        (
                            Some(a.clone()),
                            env_wait(FailureReason::NetworkUnavailable, Some(&a), second),
                        ),
                    ]),
                )
            }
            Self::PrereqWaits => set_prereq_waits(
                state,
                BTreeMap::from([(a, prereq_wait("task-1")), (b, prereq_wait("task-2"))]),
            ),
            Self::PrereqCannotArrive => set_prereq_cannot_arrive(
                state,
                BTreeMap::from([
                    (
                        a,
                        CannotArrive::Cancelled {
                            target: "task-1".to_string(),
                        },
                    ),
                    (
                        b,
                        CannotArrive::Other {
                            text: "task-2 waits on a lane that halted".to_string(),
                        },
                    ),
                ]),
            ),
            Self::ConsentPending => set_consent_pending(
                state,
                Some(ConsentPending {
                    reason: "bwrap not found".to_string(),
                    keys: vec![a, b],
                }),
            ),
            Self::Judged => set_judged(
                state,
                Some(Judgment {
                    verdict: match variant {
                        0 => JudgeVerdict::Halt,
                        _ => JudgeVerdict::Pass,
                    },
                    why: "the diff deletes the tests".to_string(),
                }),
            ),
            Self::PrePassed => set_pre_passed(state, true),
        }
    }
}

/// The number of states [`subset_states`] yields: every subset of [`FIELDS`].
pub const SUBSET_STATES: usize = 1 << FIELDS.len();

/// The number of states [`hold_states`] yields: every subset of [`HOLD_FIELDS`], twice.
pub const HOLD_STATES: usize = 2 << HOLD_FIELDS.len();

/// Every state [`subset_states`] and [`hold_states`] yield, [`SUBSET_STATES`] +
/// [`HOLD_STATES`] (1,081,344) in all, made lazily: a `Vec` of them would take gigabytes. The
/// first is `RunState::default()` (the empty subset).
pub fn states() -> impl Iterator<Item = RunState> {
    subset_states().chain(hold_states())
}

/// Every subset of [`FIELDS`], each field in it at its representative value (variant 0), in the
/// order of the subset's bits (bit `i` is `FIELDS[i]`); the first is `RunState::default()`.
pub fn subset_states() -> impl Iterator<Item = RunState> {
    (0..SUBSET_STATES).map(|mask| {
        let mut state = RunState::default();
        for (bit, field) in FIELDS.iter().enumerate() {
            if mask & (1 << bit) != 0 {
                field.put(&mut state, 0);
            }
        }
        state
    })
}

/// Every subset of [`HOLD_FIELDS`] in two rounds. In each, a field of the subset takes a variant
/// picked by a fixed hash of the subset and the field, the second round the next variant, so each
/// subset sees two values of every field that has more than one (held reasons, wait actions, end
/// states, judge verdicts, gate texts, ending changes) and the pairs of values spread over the
/// subsets. Cross these with [`pools`] for [`held`].
pub fn hold_states() -> impl Iterator<Item = RunState> {
    (0..HOLD_STATES / 2).flat_map(|mask| {
        (0..2).map(move |round| {
            let mut state = RunState::default();
            for (bit, field) in HOLD_FIELDS.iter().enumerate() {
                if mask & (1 << bit) != 0 {
                    let pick = splitmix(((mask as u64) << 8) | bit as u64) as usize;
                    field.put(&mut state, pick + round);
                }
            }
            state
        })
    })
}

/// The keys of a run waiting for their admission after a resume or a retry step, as `LiveRun`
/// keeps them: [`held`] takes `|key| pool.forced(key)` and `pool.any_forced`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReferencePool {
    pub forced: BTreeSet<NodeKey>,
    pub any_forced: bool,
}

impl ReferencePool {
    pub fn forced(&self, key: &NodeKey) -> bool {
        self.forced.contains(key)
    }
}

/// The pools to cross the states with: none forced, only a key no state uses, `alpha` only, and
/// both `alpha` and `beta`.
pub fn pools() -> Vec<ReferencePool> {
    [
        vec![],
        vec![key("gamma")],
        vec![alpha()],
        vec![alpha(), beta()],
    ]
    .into_iter()
    .map(|keys| ReferencePool {
        any_forced: !keys.is_empty(),
        forced: keys.into_iter().collect(),
    })
    .collect()
}

/// The seed of the logs [`fixture_states`] generates.
pub const FIXTURE_SEED: u64 = 0x5eed_0132;

/// How many logs [`fixture_states`] generates.
pub const FIXTURE_LOGS: usize = 48;

/// The state after every prefix of [`every_event`] (the empty one included), then after every
/// non-empty prefix of each of [`FIXTURE_LOGS`] logs of [`generated_logs`] from
/// [`FIXTURE_SEED`], each folded by [`replay`].
pub fn fixture_states() -> Vec<RunState> {
    let events = every_event();
    let mut states: Vec<RunState> = (0..=events.len())
        .map(|end| replay(&events[..end]))
        .collect();
    for log in generated_logs(FIXTURE_SEED, FIXTURE_LOGS) {
        states.extend((1..=log.len()).map(|end| replay(&log[..end])));
    }
    states
}

/// `count` logs of 1 to 16 events each, drawn by a small linear congruential generator seeded
/// with `seed` from the events of [`every_event`], starts and finishes of `alpha` and `beta` from
/// the shared builders, and the events that hold a run (held keys, consent asks, questions,
/// stops, environment and prerequisite waits, judgments, endings). The same seed always gives the
/// same logs.
pub fn generated_logs(seed: u64, count: usize) -> Vec<Vec<Event>> {
    let pool = event_pool();
    let mut lcg = Lcg(seed);
    (0..count)
        .map(|_| {
            let len = 1 + lcg.below(16);
            (0..len)
                .map(|_| pool[lcg.below(pool.len())].clone())
                .collect()
        })
        .collect()
}

fn event_pool() -> Vec<Event> {
    let (a, b) = (alpha(), beta());
    let mut pool = every_event();
    for key in [&a, &b] {
        pool.push(started(key, 1));
        pool.push(started(key, 2));
        pool.push(finished(key, 1, json!({ "ok": true }), 0.5));
        for reason in [
            FailureReason::SandboxRequired,
            FailureReason::CheckNoVerdict,
            FailureReason::AgentExitedNonzero,
        ] {
            pool.push(failed(key, 1, reason));
            pool.push(Event::Held {
                key: key.clone(),
                failure: failure_at(reason, key, "held"),
            });
        }
        pool.push(Event::ConsentAsked {
            key: key.clone(),
            reason: "bwrap not found".to_string(),
        });
        pool.push(Event::QuestionHeld {
            key: key.clone(),
            question: question("Which schema?"),
        });
        pool.push(Event::Blocked {
            key: key.clone(),
            stop: StopItem {
                id: "secret".to_string(),
                text: String::new(),
                detail: "an API key".to_string(),
            },
        });
        pool.push(Event::PrereqWaitStarted {
            key: key.clone(),
            wait: prereq_wait("task-1"),
        });
        pool.push(Event::PrereqCannotArrive {
            key: key.clone(),
            why: CannotArrive::Cancelled {
                target: "task-1".to_string(),
            },
        });
    }
    for action in [WaitAction::Wait, WaitAction::Ask] {
        pool.push(Event::EnvWaitStarted {
            key: None,
            wait: env_wait(FailureReason::DiskBelowFloor, None, action),
        });
        pool.push(Event::EnvWaitStarted {
            key: Some(a.clone()),
            wait: env_wait(FailureReason::NetworkUnavailable, Some(&a), action),
        });
    }
    for verdict in [JudgeVerdict::Halt, JudgeVerdict::Pass] {
        pool.push(Event::Judged {
            verdict,
            why: "the diff deletes the tests".to_string(),
        });
    }
    pool.push(Event::Ending { change_id: None });
    pool.push(Event::Ending {
        change_id: Some("change-1".to_string()),
    });
    pool
}

/// A 64-bit linear congruential generator (Knuth's MMIX constants).
struct Lcg(u64);

impl Lcg {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) % n as u64) as usize
    }
}

/// The splitmix64 finalizer: a fixed hash of `value`.
fn splitmix(value: u64) -> u64 {
    let mut z = value.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_agree_with_the_record_on_a_sample() {
        assert_eq!(states().next(), Some(RunState::default()));
        assert_eq!(
            generated_logs(FIXTURE_SEED, 3),
            generated_logs(FIXTURE_SEED, 3)
        );
        let fixtures = fixture_states();
        assert!(fixtures.len() > every_event().len());
        for state in fixtures.iter().cloned().chain(hold_states().step_by(31)) {
            assert_eq!(lifecycle(&state), state.lifecycle(), "{state:?}");
            assert_eq!(attention(&state), state.attention(), "{state:?}");
            assert_eq!(is_over(&state), state.is_over(), "{state:?}");
            assert_eq!(judge_halt(&state), state.judge_halt(), "{state:?}");
        }
    }
}
