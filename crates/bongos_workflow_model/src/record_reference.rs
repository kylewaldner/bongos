//! A frozen, test-only reference copy of the run-state fold of [`crate::record`]: its state
//! struct as one flat [`RefState`], and `replay`, `apply` with every helper it calls, `next_try`,
//! `start_gate_approved` and the runtime's `has_begun` scan, copied verbatim with only the
//! receiver type changed. The tests check the real fold against it on every log of the record
//! tests and every prefix of each, so a change to how the fold is built must give the same
//! state, event by event. Do not edit the copies; they are the yardstick.

use std::collections::{BTreeMap, BTreeSet};

use crate::failure::{Failure, FailureClass, FailureReason};
use crate::prereq::{CannotArrive, PrereqCleared, PrereqWait};
use crate::record::{
    CLEANUP_CANCELLED, CapReached, ClosedGate, ConsentAnswer, ConsentPending, DeferredStart,
    EndState, EnvWait, Event, FinishedNode, ForwardMerge, JudgeVerdict, Judgment, LandedFiles,
    LandedGraphEdits, MergedBranch, NodeKey, PolicyCounts, Question, RecordedDecision, Reply,
    RepoMerge, ResumeWhy, RoutedTry, RunState, RunningNode, StagedGraphEdits, StopItem,
    StopOptions, TakenRoute, TestModeRefusal, UsageLimitStop, VerifyPhase, WaitKey,
    decision_resume_text,
};

/// The state of one attempt, rebuilt from its events by [`replay`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RefState {
    pub created: bool,
    pub queued: bool,
    /// Started and not finished or interrupted.
    pub running: BTreeMap<NodeKey, RunningNode>,
    /// Every finished try in log order.
    pub finished: Vec<FinishedNode>,
    /// The sum of `cost_usd` over every finished try.
    pub cost_usd: f64,
    /// Gates open now, with their question.
    pub open_gates: BTreeMap<NodeKey, String>,
    /// The keys of `open_gates` whose gate is a built-in's start gate (`person_only`).
    pub person_only_gates: BTreeSet<NodeKey>,
    pub closed_gates: Vec<ClosedGate>,
    pub merged: Vec<MergedBranch>,
    pub routes: Vec<TakenRoute>,
    /// The highest pass each node reached, from starts and routes.
    pub passes: BTreeMap<String, u32>,
    pub paused: bool,
    pub halted: bool,
    /// Set by `CapReached`, cleared by `Resumed`: the cap, the cost and the node that crossed it.
    pub cap_reached: Option<CapReached>,
    /// Keys the log marked interrupted and that have not started again. The value is the try that
    /// was running, `None` when the key was not running when interrupted.
    pub interrupted: BTreeMap<NodeKey, Option<RunningNode>>,
    /// Keys the run is held on, with why, until a resume or a new try of the key.
    pub held: BTreeMap<NodeKey, Failure>,
    /// The definition revision in use: `None` until a `DefinitionReloaded`, meaning revision 0.
    pub definition_rev: Option<u32>,
    /// How the attempt ended. A failed end is not final: retry step reruns the failed key in the
    /// same attempt, so a later `NodeStarted`, `DefinitionReloaded` or `person_only` `GateOpened`
    /// (a built-in's start gate standing for the rerun's start) clears it.
    pub ended: Option<(EndState, Option<Failure>)>,
    pub cancelled: bool,
    /// For each key restarted by a retry step (the first `NodeStarted`, or `person_only`
    /// `GateOpened` standing for one, after a failed `Ended` or after the `DefinitionReloaded` of
    /// a fresh retry), the number of failed finishes it had
    /// then. Automatic retries count only the failures after it, so a retry step gives the node
    /// its full `retries` again.
    pub retry_floors: BTreeMap<NodeKey, usize>,
    /// Events after the attempt closed (`Cancelled`, or `Ended` succeeded) that were not applied:
    /// a closed attempt never runs again (a restart is a new attempt with its own log), so they
    /// can only be damage; the count lets the caller flag them. A `NodeFinished` after the close
    /// is still applied (a try cancelled mid-run reports its cost) and not counted here.
    pub ignored_after_end: usize,
    /// Set by `ConsentAsked`, cleared by `ConsentAnswered`, and by a `Resumed` or new start that
    /// leaves no key held on it. Never a grant: no field of the run state says a run may go
    /// unsandboxed.
    pub consent_pending: Option<ConsentPending>,
    /// Every `ConsentAnswered` in log order.
    pub consent_history: Vec<ConsentAnswer>,
    /// The graph edits submitted for each key whose landing has not ended yet in the log, in
    /// order: `(project, change id)`. A `GraphEditsLanded` of the change or a later finish of the
    /// key removes it.
    pub graph_edits_submitted: BTreeMap<NodeKey, Vec<(String, String)>>,
    /// Every graph edit change submitted for each key since its last finish, landed or not, in
    /// order: `(project, change id)`. Only a finish of the key removes it, so a try rerun after a
    /// crash (a later `NodeStarted` with no finish between) still finds the changes its earlier
    /// fields landed and gives them back instead of applying their batches again.
    pub graph_edits_since_finish: BTreeMap<NodeKey, Vec<(String, String)>>,
    /// The graph edits that landed, by node name: what a later node reads as
    /// `nodes.<node>.graph_edits`.
    pub graph_edits: BTreeMap<String, LandedGraphEdits>,
    /// Every `GraphEditsStaged`, in log order.
    pub graph_edits_staged: Vec<StagedGraphEdits>,
    /// Set by `Ending`, cleared only by `Ended`: the run waits at its success end while its
    /// staged graph edits land. The inner value is the change they were made into, once made (a
    /// later `Ending` with an id replaces `None`, never the other way).
    pub ending: Option<Option<String>>,
    /// The change id of every `Ending` of the attempt, in log order, kept after `Ended`: a
    /// change that landed is never made again.
    pub ending_changes: Vec<String>,
    /// The note of the run's `Ended`, if it has one.
    pub end_note: Option<String>,
    /// The repositories each merge key merged in this attempt (`RepoMerged`), in log order with
    /// the new head of each; a repository is listed once, with its last head.
    pub repos_merged: BTreeMap<NodeKey, Vec<RepoMerge>>,
    /// The open environment waits, by key (`None` for a wait of the whole run). Set by
    /// `EnvWaitStarted`, updated by `EnvRechecked`, removed by `EnvWaitCleared`.
    pub env_waits: BTreeMap<WaitKey, EnvWait>,
    /// How many waits each key has started in the attempt: what tells a late recheck of an
    /// earlier wait from one of the wait open now.
    pub env_wait_count: BTreeMap<WaitKey, u32>,
    /// How many cleanups ran for each open wait (`EnvCleanupRan`, a cancelled one not counted);
    /// gone once the wait clears.
    pub env_cleanups: BTreeMap<WaitKey, u32>,
    /// Node keys whose wait cleared and that have not started since: the scheduler offers each
    /// to start again, whatever its last finish says.
    pub env_cleared: BTreeSet<NodeKey>,
    /// The indices in `finished` of the environment failures a cleared wait answered: they do
    /// not count against `retries`.
    pub env_waited_finishes: BTreeSet<usize>,
    /// The trees a start held for its start preflight left to make, once its refusal became a
    /// wait of the whole run (`StartDeferred`): what a reload rebuilds the hold from.
    pub deferred_start: Option<DeferredStart>,
    /// How many times each key resumed its agent session (`SessionResumed`).
    pub resumes: BTreeMap<NodeKey, u32>,
    /// The seconds the run waited on usage limits, summed over the usage waits that cleared
    /// (from each wait's `since` to the `at` of its clear).
    pub usage_wait_seconds: u64,
    /// The last usage limit each key's try stopped at (`UsageLimited`).
    pub usage_limits: BTreeMap<NodeKey, UsageLimitStop>,
    /// Where each key's tries were routed, in log order (`NodeRouted`).
    pub routed: BTreeMap<NodeKey, Vec<RoutedTry>>,
    /// What the tool-call policy did in each key's tries (`PolicyTally`).
    pub policy_tallies: BTreeMap<NodeKey, PolicyCounts>,
    /// The `ask_once` rules the last finished try of each key refused a call under for want of
    /// consent (its `PolicyTally`); none when that try recorded no tally.
    pub policy_asked: BTreeMap<NodeKey, Vec<String>>,
    /// The `ask_once` rules a person allowed for this run (`PolicyConsented`): the consent rows
    /// every later try's `policy.json` carries.
    pub policy_consents: BTreeSet<String>,
    /// The forward merges of a parent's commits into this worked-ahead child's tree, in log
    /// order (`ForwardMerged`).
    pub forward_merges: Vec<ForwardMerge>,
    /// The work-ahead notices given to the agent, as `(n, at)` in log order (`WorkAheadNotice`).
    pub work_ahead_notices: Vec<(u32, String)>,
    /// The questions held for a person, by key (`QuestionHeld`, removed by `QuestionAnswered`).
    pub questions: BTreeMap<NodeKey, Question>,
    /// The blocked steps, with the stop-list item each stopped on (`Blocked`, removed by
    /// `Unblocked`).
    pub blocked: BTreeMap<NodeKey, StopItem>,
    /// Keys a person let go past their stop: the same stop is not made of them again.
    pub unblocked: BTreeSet<NodeKey>,
    /// Every decision of the run, in log order (`DecisionRecorded`).
    pub decisions: Vec<RecordedDecision>,
    /// How many questions of each node an unattended run took the default of.
    pub question_decisions: BTreeMap<String, u32>,
    /// What the next try of each answered key is told, until it starts.
    pub replies: BTreeMap<NodeKey, Reply>,
    /// The phase of the success end's checks running now: set by `Verifying`, cleared by the
    /// phase's `Verified`, by `Ended` and by a new start of a node.
    pub verifying: Option<VerifyPhase>,
    /// Set by a passed `Verified { Pre }`: the checks before the advance never run again for
    /// this success end. Cleared only by a new start of a node (the run went on working).
    pub pre_passed: bool,
    /// Set by a passed `Verified { Post }`, cleared by `Verifying { Post }`, `Ended` and a new
    /// start: the run passed every check and only its `Ended` is missing.
    pub post_passed: bool,
    /// Set by `Advancing`, cleared by `Ended` and a new start: the advance of the run's todo
    /// (the inner value is its id) may have happened.
    pub advancing: Option<Option<String>>,
    /// The verification process running now under [`NodeKey::verify_pre`], never among
    /// `running`: no node of the run.
    pub verify_running: Option<RunningNode>,
    /// The last `Judged` of the success end, cleared by a new start of a node.
    pub judged: Option<Judgment>,
    /// The digest of `StartFingerprint`: what the attempt started from.
    pub start_fingerprint: Option<String>,
    /// The open prerequisite waits, by key (`PrereqWaitStarted`, removed by `PrereqWaitCleared`
    /// and by a new start of the key).
    pub prereq_waits: BTreeMap<NodeKey, PrereqWait>,
    /// How many prerequisites each key reported (its `PrereqWaitStarted` events), cleared waits
    /// included.
    pub prereq_reports: BTreeMap<NodeKey, u32>,
    /// The last `PrereqCannotArrive` of each open prerequisite wait: what the run log last said
    /// of why it cannot arrive. The writer's re-evaluation decides how the wait stands now; this
    /// is what it starts from after a restart, and what it does not append twice in a row.
    pub prereq_cannot_arrive: BTreeMap<NodeKey, CannotArrive>,
    /// The indices in `finished` of the finishes whose prerequisite report a wait answered.
    pub prereq_finishes: BTreeSet<usize>,
    /// What a test-mode run refused, in log order (`TestModeRefused`).
    pub test_mode_refusals: Vec<TestModeRefusal>,
    /// The keys placed elsewhere and not finished or returned, with their placement request
    /// (`FanPlaced`). Each is also in `running`, with try 1 and no process.
    pub placed: BTreeMap<NodeKey, String>,
    /// The spreading fan-out instances the log placed or kept (`FanPlaced`, `FanKept`): never
    /// offered for placement again.
    pub fans_handled: BTreeSet<NodeKey>,
    /// The width chosen for each auto fan-out instance (`FanWidthChosen`).
    pub fan_widths: BTreeMap<NodeKey, u32>,
    /// Every `FilesLanded`, in log order: what [`crate::branch_files::latest`] reads.
    pub files_landed: Vec<LandedFiles>,
}

impl RefState {
    /// Whether the attempt is closed for good: cancelled, or ended succeeded. A failed run is not
    /// over; it stays active until a retry or a cancel (Cancel on a Failed run closes it out).
    pub fn is_over(&self) -> bool {
        self.cancelled || matches!(self.ended, Some((EndState::Succeeded, _)))
    }

    /// The last finished try of `key`.
    pub fn last_finish(&self, key: &NodeKey) -> Option<&FinishedNode> {
        self.finished
            .iter()
            .rev()
            .find(|finished| &finished.key == key)
    }
}

/// Seconds from `since` to `at`, both RFC 3339; 0 when either cannot be read or `at` is earlier.
pub fn seconds_between(since: &str, at: &str) -> u64 {
    let parse = |text: &str| chrono::DateTime::parse_from_rfc3339(text).ok();
    match (parse(since), parse(at)) {
        (Some(since), Some(at)) => u64::try_from((at - since).num_seconds()).unwrap_or(0),
        _ => 0,
    }
}

/// A failure with its key, computed when an old record has none.
fn with_key(failure: &Option<Failure>) -> Option<Failure> {
    failure.clone().map(|mut failure| {
        failure.ensure_key();
        failure
    })
}

/// Rebuilds the run state from its events. Pure: the same events always give the same state.
///
/// After a failed `Ended` every event still applies, and a `NodeStarted` (retry step), a
/// `person_only` `GateOpened` (a retry step of a built-in that asks before it starts) or a
/// `DefinitionReloaded` (retry step fresh) makes the run live again; a `Cancelled` closes it.
/// Once the attempt is over ([`RefState::is_over`]) only `NodeFinished` and `RepoMerged` still
/// apply, so a try's cost and a merge that happened are never lost; the lifecycle stays as it
/// closed, and every other event is counted in `ignored_after_end`.
pub fn replay(events: &[Event]) -> RefState {
    let mut state = RefState::default();
    // Set when a failed end is reopened; the next start is the key the retry step reruns.
    let mut retry_pending = false;
    for event in events {
        if state.is_over() {
            // A finish touches only the running, finished and cost fields, never the lifecycle.
            // A repository merged by a try stopped by the cancel is merged all the same.
            match event {
                Event::NodeFinished { .. }
                | Event::RepoMerged { .. }
                | Event::FilesLanded { .. } => apply(&mut state, event),
                _ => state.ignored_after_end += 1,
            }
            continue;
        }
        // A built-in's start gate opened by a retry step stands for the start it holds back.
        // A start gate's wait on a retry step's key reopens a failed end as the start would have.
        // A verification process is no start of a node.
        if state.ended.is_some()
            && !matches!(event, Event::NodeStarted { key, .. } if key.is_verify())
            && matches!(
                event,
                Event::NodeStarted { .. }
                    | Event::DefinitionReloaded { .. }
                    | Event::GateOpened {
                        person_only: true,
                        ..
                    }
                    | Event::EnvWaitStarted { key: Some(_), .. }
            )
        {
            state.ended = None;
            retry_pending = true;
        }
        // The rerun key's floor is set at its start, or at the start gate or environment wait
        // that stands for it: the gate's approval must find the key with its retries given back,
        // not failed again.
        let rerun_key = match event {
            Event::NodeStarted { key, .. }
            | Event::GateOpened {
                key,
                person_only: true,
                ..
            }
            | Event::EnvWaitStarted { key: Some(key), .. }
                if retry_pending =>
            {
                Some(key)
            }
            _ => None,
        };
        if let Some(key) = rerun_key
            && !key.is_verify()
        {
            let failed = state
                .finished
                .iter()
                .filter(|finished| &finished.key == key && !finished.succeeded())
                .count();
            state.retry_floors.insert(key.clone(), failed);
            retry_pending = false;
        }
        apply(&mut state, event);
    }
    state
}

/// The number of the next try of `key`: one more than its tries so far, which are its
/// `NodeStarted` events and its placements (`FanPlaced`) that did not come back unfinished
/// (`FanReturned`).
pub fn next_try(events: &[Event], key: &NodeKey) -> u32 {
    let mut tries: u32 = 0;
    // Whether the key is placed now: only a placed key comes back.
    let mut placed = false;
    for event in events {
        match event {
            Event::NodeStarted { key: started, .. } if started == key => {
                tries += 1;
                placed = false;
            }
            Event::FanPlaced { keys, .. } if keys.contains(key) => {
                tries += 1;
                placed = true;
            }
            Event::FanReturned { key: returned, .. } if returned == key && placed => {
                tries = tries.saturating_sub(1);
                placed = false;
            }
            Event::NodeFinished { key: finished, .. } if finished == key => placed = false,
            Event::Interrupted { keys } if keys.contains(key) => placed = false,
            _ => {}
        }
    }
    tries + 1
}

/// Whether the start gate of `key` asking exactly `question` is approved and not yet spent: the
/// key's last `GateClosed` is `person`'s and closes a `person_only` `GateOpened` with that
/// question, and no `NodeStarted` of the key came after it. A changed question, a close by
/// anyone else or a start since all ask again.
pub fn start_gate_approved(events: &[Event], key: &NodeKey, question: &str, person: &str) -> bool {
    let mut asked: Option<&str> = None;
    let mut approved = false;
    for event in events {
        match event {
            Event::GateOpened {
                key: opened,
                question: text,
                person_only,
            } if opened == key => {
                asked = person_only.then_some(text.as_str());
                approved = false;
            }
            Event::GateClosed {
                key: closed, by, ..
            } if closed == key => {
                approved = by == person && asked == Some(question);
                asked = None;
            }
            Event::NodeStarted { key: started, .. } if started == key => {
                asked = None;
                approved = false;
            }
            _ => {}
        }
    }
    approved
}

fn bump_pass(state: &mut RefState, node: &str, pass: u32) {
    let entry = state.passes.entry(node.to_string()).or_insert(pass);
    *entry = (*entry).max(pass);
}

/// Drops from the pending ask every key no longer held on it (a resume or a new start moved it
/// on), and the ask itself once no key is left: an ask with nothing held is not pending, so a
/// later ask starts a new one and an answer finds nothing to answer.
fn prune_consent(state: &mut RefState) {
    let held = &state.held;
    if let Some(pending) = state.consent_pending.as_mut() {
        pending.keys.retain(|key| {
            held.get(key)
                .is_some_and(|failure| failure.reason == FailureReason::SandboxRequired)
        });
        if pending.keys.is_empty() {
            state.consent_pending = None;
        }
    }
}

/// `key` starts again once its question, decision or stop is answered: offered to start whatever
/// its last try says, and a failure that try ended with is not counted against `retries`.
fn rerun_from_answer(state: &mut RefState, key: &NodeKey) {
    if state.running.contains_key(key) {
        return;
    }
    if let Some(index) = state
        .finished
        .iter()
        .rposition(|finished| &finished.key == key)
        && !state.finished[index].succeeded()
    {
        state.env_waited_finishes.insert(index);
    }
    state.interrupted.remove(key);
    state.env_cleared.insert(key.clone());
}

fn apply(state: &mut RefState, event: &Event) {
    match event {
        Event::Created => state.created = true,
        Event::Queued => state.queued = true,
        Event::NodeStarted {
            key,
            try_number,
            pid,
            pid_start_time,
        } if key.is_verify() => {
            state.verify_running = Some(RunningNode {
                try_number: *try_number,
                pid: *pid,
                pid_start_time: *pid_start_time,
            });
        }
        Event::NodeFinished {
            key,
            try_number,
            cost_usd,
            ..
        } if key.is_verify() => {
            if state
                .verify_running
                .as_ref()
                .is_some_and(|running| running.try_number == *try_number)
            {
                state.verify_running = None;
            }
            state.cost_usd += cost_usd;
        }
        Event::NodeStarted {
            key,
            try_number,
            pid,
            pid_start_time,
        } => {
            // The run went on working: its success end, when it comes, is verified anew.
            state.verifying = None;
            state.pre_passed = false;
            state.post_passed = false;
            state.advancing = None;
            state.judged = None;
            state.interrupted.remove(key);
            state.held.remove(key);
            // A start spends the key's start gate: a cancelled one is recorded as a failed try.
            if state.person_only_gates.remove(key) {
                state.open_gates.remove(key);
            }
            state.env_cleared.remove(key);
            state.replies.remove(key);
            state.questions.remove(key);
            state.blocked.remove(key);
            state.prereq_waits.remove(key);
            state.prereq_cannot_arrive.remove(key);
            bump_pass(state, &key.node, key.pass);
            state.running.insert(
                key.clone(),
                RunningNode {
                    try_number: *try_number,
                    pid: *pid,
                    pid_start_time: *pid_start_time,
                },
            );
            prune_consent(state);
        }
        Event::NodeFinished {
            key,
            try_number,
            result,
            failure,
            cost_usd,
            turns,
            elapsed_ms,
            session_id,
            confinement_refusals: _,
            tokens,
            stop,
        } => {
            let had_start = match state.running.get(key) {
                Some(running) if running.try_number == *try_number => {
                    state.running.remove(key);
                    state.placed.remove(key);
                    true
                }
                _ => false,
            };
            // The try's landing ended with its finish (a refusal fails it).
            state.graph_edits_submitted.remove(key);
            state.graph_edits_since_finish.remove(key);
            // What an earlier try asked is no question of this one: its `PolicyTally`, if any,
            // follows and says what it asked.
            state.policy_asked.remove(key);
            state.cost_usd += cost_usd;
            state.finished.push(FinishedNode {
                key: key.clone(),
                try_number: *try_number,
                result: result.clone(),
                failure: with_key(failure),
                cost_usd: *cost_usd,
                turns: *turns,
                elapsed_ms: *elapsed_ms,
                session_id: session_id.clone(),
                tokens: *tokens,
                stop: *stop,
                had_start,
            });
        }
        Event::GateOpened {
            key,
            question,
            person_only,
        } => {
            state.open_gates.insert(key.clone(), question.clone());
            if *person_only {
                // It stands where the key's start would: a resume or a retry step that asked
                // instead of starting leaves the key waiting on the gate, not interrupted or held.
                state.interrupted.remove(key);
                state.held.remove(key);
                state.person_only_gates.insert(key.clone());
            } else {
                state.person_only_gates.remove(key);
            }
        }
        Event::GateClosed {
            key,
            by,
            edit,
            comment,
        } => {
            let person_only =
                state.open_gates.remove(key).is_some() && state.person_only_gates.remove(key);
            state.closed_gates.push(ClosedGate {
                key: key.clone(),
                by: by.clone(),
                edit: edit.clone(),
                comment: comment.clone(),
                person_only,
            });
        }
        Event::BranchMerged { join, branch, sha } => state.merged.push(MergedBranch {
            join: join.clone(),
            branch: branch.clone(),
            sha: sha.clone(),
        }),
        Event::RouteTaken { from, to, pass } => {
            bump_pass(state, to, *pass);
            state.routes.push(TakenRoute {
                from: from.clone(),
                to: to.clone(),
                pass: *pass,
            });
        }
        Event::Paused => state.paused = true,
        Event::Halted => state.halted = true,
        Event::CapReached {
            cap_usd,
            cost_usd,
            key,
        } => {
            state.halted = true;
            state.cap_reached = Some(CapReached {
                cap_usd: *cap_usd,
                cost_usd: *cost_usd,
                key: key.clone(),
            });
        }
        Event::Resumed => {
            state.paused = false;
            state.halted = false;
            state.cap_reached = None;
            state.held.clear();
            prune_consent(state);
        }
        Event::Held { key, failure } => {
            state
                .held
                .insert(key.clone(), with_key(&Some(failure.clone())).unwrap());
            prune_consent(state);
        }
        Event::Interrupted { keys } => {
            for key in keys {
                if key.is_verify() {
                    // A stopped verification process leaves nothing to resume: its phase
                    // re-runs from its start.
                    state.verify_running = None;
                    continue;
                }
                let running = state.running.remove(key);
                state.placed.remove(key);
                state.interrupted.insert(key.clone(), running);
            }
        }
        Event::DefinitionReloaded { rev } => state.definition_rev = Some(*rev),
        Event::Ended {
            state: end,
            failure,
            note,
        } => {
            state.ended = Some((*end, with_key(failure)));
            state.ending = None;
            state.end_note = note.clone();
            state.verifying = None;
            state.post_passed = false;
            state.advancing = None;
        }
        Event::Verifying { phase } => {
            state.verifying = Some(*phase);
            if *phase == VerifyPhase::Post {
                state.post_passed = false;
            }
        }
        Event::Verified { phase, outcome } => {
            if state.verifying == Some(*phase) {
                state.verifying = None;
            }
            if outcome.passed() {
                match phase {
                    VerifyPhase::Pre => state.pre_passed = true,
                    VerifyPhase::Post => state.post_passed = true,
                }
            }
        }
        Event::Judged { verdict, why } => {
            if *verdict == JudgeVerdict::Halt {
                state.halted = true;
            }
            state.judged = Some(Judgment {
                verdict: *verdict,
                why: why.clone(),
            });
        }
        Event::Advancing { todo_id } => state.advancing = Some(todo_id.clone()),
        Event::StartFingerprint { digest } => state.start_fingerprint = Some(digest.clone()),
        Event::TestModeRefused { key, what, detail } => {
            state.test_mode_refusals.push(TestModeRefusal {
                key: key.clone(),
                what: what.clone(),
                detail: detail.clone(),
            });
        }
        Event::FanPlaced { fan, request, keys } => {
            state.fans_handled.insert(fan.clone());
            for key in keys {
                bump_pass(state, &key.node, key.pass);
                state.running.insert(
                    key.clone(),
                    RunningNode {
                        try_number: 1,
                        pid: 0,
                        pid_start_time: 0,
                    },
                );
                state.placed.insert(key.clone(), request.clone());
            }
        }
        Event::FanKept { fan, .. } => {
            state.fans_handled.insert(fan.clone());
        }
        Event::FanWidthChosen { fan, width, over } => {
            state.fan_widths.insert(fan.clone(), *width);
            // The auto items are the fan's items under `over`, wherever the branches run.
            if let Some(over) = over
                && let Some(finished) = state
                    .finished
                    .iter_mut()
                    .rev()
                    .find(|finished| finished.key == *fan && finished.succeeded())
            {
                let items = serde_json::Value::Array(crate::scheduler::auto_fan_values(*width));
                match finished.result.as_mut() {
                    Some(serde_json::Value::Object(map)) => {
                        map.insert(over.clone(), items);
                    }
                    _ => {
                        finished.result = Some(serde_json::json!({ over.as_str(): items }));
                    }
                }
            }
        }
        // No finished try: the key's next start is its first, and no retry is spent.
        Event::FanReturned { key, .. } => {
            if state.placed.remove(key).is_some() {
                state.running.remove(key);
            }
        }
        Event::GraphEditsStaged {
            key,
            try_number,
            created,
        } => {
            // Staged ids are what later nodes name, as landed ones are.
            state
                .graph_edits
                .entry(key.node.clone())
                .or_default()
                .created
                .extend(created.iter().map(|(name, id)| (name.clone(), id.clone())));
            state.graph_edits_staged.push(StagedGraphEdits {
                key: key.clone(),
                try_number: *try_number,
                created: created.clone(),
            });
        }
        Event::Ending { change_id } => {
            match (&state.ending, change_id) {
                (Some(Some(_)), None) => {}
                _ => state.ending = Some(change_id.clone()),
            }
            if let Some(id) = change_id
                && !state.ending_changes.contains(id)
            {
                state.ending_changes.push(id.clone());
            }
        }
        Event::Cancelled => state.cancelled = true,
        // Informational: a run handed over while it waits at its end (`Ending`) keeps `ending`, so
        // the process that loads it parks it and lands its graph edits from where they were.
        Event::HandedOver { .. } => {}
        Event::FilesLanded {
            key,
            try_number,
            round,
            files,
        } => state.files_landed.push(LandedFiles {
            key: key.clone(),
            try_number: *try_number,
            round: *round,
            files: files.clone(),
        }),
        Event::RepoMerged { key, repo, head } => {
            let merged = state.repos_merged.entry(key.clone()).or_default();
            match merged.iter_mut().find(|merge| &merge.repo == repo) {
                Some(merge) => merge.head = head.clone(),
                None => merged.push(RepoMerge {
                    repo: repo.clone(),
                    head: head.clone(),
                }),
            }
        }
        Event::GraphEditsSubmitted {
            key,
            project,
            change_id,
        } => {
            let change = (project.clone(), change_id.clone());
            for submitted in [
                &mut state.graph_edits_submitted,
                &mut state.graph_edits_since_finish,
            ] {
                let submitted = submitted.entry(key.clone()).or_default();
                if !submitted.contains(&change) {
                    submitted.push(change.clone());
                }
            }
        }
        Event::GraphEditsLanded {
            key,
            project,
            change_id,
            commit,
            created,
        } => {
            if let Some(submitted) = state.graph_edits_submitted.get_mut(key) {
                submitted.retain(|(_, id)| id != change_id);
                if submitted.is_empty() {
                    state.graph_edits_submitted.remove(key);
                }
            }
            let landed = state.graph_edits.entry(key.node.clone()).or_default();
            landed.project = project.clone();
            landed.commit = commit.clone();
            landed
                .created
                .extend(created.iter().map(|(name, id)| (name.clone(), id.clone())));
        }
        Event::ChecksDrained { key } => {
            state.running.remove(key);
        }
        Event::ConsentAsked { key, reason } => {
            state.held.insert(
                key.clone(),
                Failure::new(
                    FailureReason::SandboxRequired,
                    Some(key.clone()),
                    reason.clone(),
                ),
            );
            let pending = state.consent_pending.get_or_insert_with(|| ConsentPending {
                reason: reason.clone(),
                keys: Vec::new(),
            });
            if !pending.keys.contains(key) {
                pending.keys.push(key.clone());
            }
        }
        Event::EnvWaitStarted { key, wait } => {
            let mut wait = wait.clone();
            wait.reading = None;
            state.env_waits.insert(key.clone(), wait);
            *state.env_wait_count.entry(key.clone()).or_insert(0) += 1;
            if let Some(key) = key {
                state.env_cleared.remove(key);
            }
        }
        Event::EnvRechecked { key, reading, .. } => {
            if let Some(wait) = state.env_waits.get_mut(key) {
                wait.reading = Some(reading.clone());
            }
        }
        // What a cleanup did shows in the log; the wait goes on until cleared. The tries are
        // counted, so a restarted writer knows how many ran.
        Event::EnvCleanupRan { key, outcome, .. } => {
            if outcome != CLEANUP_CANCELLED && state.env_waits.contains_key(key) {
                *state.env_cleanups.entry(key.clone()).or_insert(0) += 1;
            }
        }
        Event::StartDeferred { trees } => {
            state.deferred_start = Some(trees.clone());
        }
        Event::EnvWaitCleared { key, by: _, at } => {
            // A second clear of the same wait finds nothing and changes nothing.
            let removed = state.env_waits.remove(key);
            state.env_cleanups.remove(key);
            if let (Some(wait), Some(at)) = (&removed, at)
                && wait.reason == FailureReason::UsageLimit
            {
                state.usage_wait_seconds += seconds_between(&wait.since, at);
            }
            if removed.is_some()
                && let Some(key) = key
            {
                // Only the environment failure (or check with no verdict) the wait answered goes
                // uncounted: never a task failure before a start gate's wait, nor a finish the
                // key has started again since.
                if !state.running.contains_key(key)
                    && let Some(index) = state
                        .finished
                        .iter()
                        .rposition(|finished| &finished.key == key)
                    && state.finished[index]
                        .failure
                        .as_ref()
                        .is_some_and(|failure| {
                            failure.class == FailureClass::Environment
                                || failure.reason == FailureReason::CheckNoVerdict
                        })
                {
                    state.env_waited_finishes.insert(index);
                }
                if !state.running.contains_key(key) {
                    // A key a quit interrupted that waited reruns from the clear, with no
                    // second resume.
                    state.interrupted.remove(key);
                    state.env_cleared.insert(key.clone());
                }
            }
        }
        Event::UsageLimited {
            key,
            runner,
            resets_at,
            session_id,
        } => {
            state.usage_limits.insert(
                key.clone(),
                UsageLimitStop {
                    runner: runner.clone(),
                    resets_at: resets_at.clone(),
                    session_id: session_id.clone(),
                },
            );
        }
        Event::NodeRouted {
            key,
            route,
            commit,
            effort_dropped,
        } => {
            state
                .routed
                .entry(key.clone())
                .or_default()
                .push(RoutedTry {
                    route: route.clone(),
                    commit: commit.clone(),
                    effort_dropped: *effort_dropped,
                });
        }
        Event::PolicyTally {
            key,
            refused,
            counted,
            stopped,
            asked,
        } => {
            let counts = state.policy_tallies.entry(key.clone()).or_default();
            counts.refused += refused;
            counts.counted += counted;
            counts.stopped += stopped;
            counts.tries += 1;
            state.policy_asked.insert(key.clone(), asked.clone());
        }
        Event::PolicyConsented { rule, .. } => {
            state.policy_consents.insert(rule.clone());
        }
        // Informational: the probe is no try; its cost is the ledger's to show.
        Event::UsageProbe { .. } => {}
        Event::ForwardMerged {
            parent,
            commits,
            files,
            conflicts,
            delayed,
            merged_at,
            told_at,
        } => state.forward_merges.push(ForwardMerge {
            parent: parent.clone(),
            commits: *commits,
            files: files.clone(),
            conflicts: conflicts.clone(),
            delayed: delayed.clone(),
            merged_at: merged_at.clone(),
            told_at: told_at.clone(),
        }),
        Event::WorkAheadNotice { n, at } => state.work_ahead_notices.push((*n, at.clone())),
        Event::SessionResumed { key, n, .. } => {
            let resumes = state.resumes.entry(key.clone()).or_insert(0);
            *resumes = (*resumes).max(*n);
        }
        Event::SessionLost { key, why: _ } => {
            // The lost try is not counted against `retries`, and the key reruns from its start.
            if !state.running.contains_key(key)
                && let Some(index) = state
                    .finished
                    .iter()
                    .rposition(|finished| &finished.key == key)
            {
                state.env_waited_finishes.insert(index);
                state.interrupted.remove(key);
                state.env_cleared.insert(key.clone());
            }
        }
        Event::QuestionHeld { key, question } => {
            state.questions.insert(key.clone(), question.clone());
        }
        Event::PrereqWaitStarted { key, wait } => {
            *state.prereq_reports.entry(key.clone()).or_insert(0) += 1;
            if let Some(index) = state
                .finished
                .iter()
                .rposition(|finished| &finished.key == key)
            {
                state.prereq_finishes.insert(index);
            }
            state.env_cleared.remove(key);
            state.replies.remove(key);
            state.prereq_cannot_arrive.remove(key);
            state.prereq_waits.insert(key.clone(), wait.clone());
        }
        Event::PrereqCannotArrive { key, why } => {
            // Only of an open wait: a late one after a clear changes nothing.
            if state.prereq_waits.contains_key(key) {
                state.prereq_cannot_arrive.insert(key.clone(), why.clone());
            }
        }
        Event::PrereqWaitCleared { key, by, text } => {
            // A second clear finds no open wait and changes nothing.
            if let Some(wait) = state.prereq_waits.remove(key) {
                state.prereq_cannot_arrive.remove(key);
                let reply = match by {
                    PrereqCleared::Reached => Reply {
                        why: ResumeWhy::Prerequisite,
                        text: text.clone(),
                        answered: text.clone(),
                    },
                    PrereqCleared::Person { .. } => Reply {
                        why: ResumeWhy::Answer,
                        text: text.clone(),
                        answered: format!("{}\n{text}", wait.text()),
                    },
                };
                state.replies.insert(key.clone(), reply);
                rerun_from_answer(state, key);
            }
        }
        Event::QuestionAnswered { key, answer, by: _ } => {
            // A second answer finds nothing held and changes nothing.
            if let Some(question) = state.questions.remove(key) {
                state.replies.insert(
                    key.clone(),
                    Reply {
                        why: ResumeWhy::Answer,
                        text: format!("Answer: {answer}"),
                        answered: format!("{}\n{answer}", question.question),
                    },
                );
                rerun_from_answer(state, key);
            }
        }
        Event::DecisionRecorded {
            key,
            decision_id,
            decision,
            resumes,
        } => {
            state.decisions.push(RecordedDecision {
                key: key.clone(),
                id: decision_id.clone(),
                decision: decision.clone(),
            });
            if *resumes {
                *state
                    .question_decisions
                    .entry(key.node.clone())
                    .or_insert(0) += 1;
                state.replies.insert(
                    key.clone(),
                    Reply {
                        why: ResumeWhy::Decision,
                        text: decision_resume_text(&decision.default),
                        answered: format!("{}\n{}", decision.question, decision.default),
                    },
                );
                rerun_from_answer(state, key);
            }
        }
        Event::Blocked { key, stop } => {
            state.blocked.insert(key.clone(), stop.clone());
        }
        Event::Unblocked {
            key,
            by: _,
            answer,
            rerun,
        } => {
            let Some(stop) = state.blocked.remove(key) else {
                return;
            };
            state.unblocked.insert(key.clone());
            let failed = state
                .last_finish(key)
                .is_some_and(|finished| !finished.succeeded());
            if *rerun {
                state.replies.remove(key);
                rerun_from_answer(state, key);
            } else if let Some(answer) = answer {
                state.replies.insert(
                    key.clone(),
                    Reply {
                        why: ResumeWhy::Answer,
                        text: format!("Answer: {answer}"),
                        answered: format!("stop list, {}\n{answer}", stop.label()),
                    },
                );
                rerun_from_answer(state, key);
            } else if failed {
                rerun_from_answer(state, key);
            }
        }
        Event::ConsentAnswered { allowed, by, at } => {
            state.consent_history.push(ConsentAnswer {
                allowed: *allowed,
                by: by.clone(),
                at: at.clone(),
            });
            let Some(pending) = state.consent_pending.take() else {
                return;
            };
            for key in pending.keys {
                // Only keys still held on this ask: a key that a resume or a new start moved on
                // is not this answer's to release.
                let held_on_ask = state
                    .held
                    .get(&key)
                    .is_some_and(|failure| failure.reason == FailureReason::SandboxRequired);
                if !held_on_ask {
                    continue;
                }
                state.held.remove(&key);
                if !*allowed {
                    // Nothing ran: the refusal is recorded as a finish without a start, try 0.
                    state.finished.push(FinishedNode {
                        key: key.clone(),
                        try_number: 0,
                        result: None,
                        failure: Some(Failure::new(
                            FailureReason::SandboxRefused,
                            Some(key.clone()),
                            format!("nothing ran ({})", pending.reason),
                        )),
                        cost_usd: 0.0,
                        turns: None,
                        elapsed_ms: 0,
                        session_id: None,
                        tokens: None,
                        stop: StopOptions::default(),
                        had_start: false,
                    });
                }
            }
        }
    }
}

/// The scan of the runtime's `LiveRun::has_begun` over a log: whether the run has started
/// anything, a try or a gate.
pub(crate) fn has_begun(events: &[Event]) -> bool {
    events.iter().any(|event| {
        matches!(
            event,
            Event::NodeStarted { .. } | Event::GateOpened { .. } | Event::BranchMerged { .. }
        )
    })
}

/// The real run state as a [`RefState`]. Every field is named, so a field added to [`RunState`]
/// does not compile until it is mapped here and copied into the reference.
pub(crate) fn project(state: &RunState) -> RefState {
    let RunState {
        created,
        queued,
        running,
        finished,
        cost_usd,
        open_gates,
        person_only_gates,
        closed_gates,
        merged,
        routes,
        passes,
        paused,
        halted,
        cap_reached,
        interrupted,
        held,
        definition_rev,
        ended,
        cancelled,
        retry_floors,
        ignored_after_end,
        consent_pending,
        consent_history,
        graph_edits_submitted,
        graph_edits_since_finish,
        graph_edits,
        graph_edits_staged,
        ending,
        ending_changes,
        end_note,
        repos_merged,
        env_waits,
        env_wait_count,
        env_cleanups,
        env_cleared,
        env_waited_finishes,
        deferred_start,
        resumes,
        usage_wait_seconds,
        usage_limits,
        routed,
        policy_tallies,
        policy_asked,
        policy_consents,
        forward_merges,
        work_ahead_notices,
        questions,
        blocked,
        unblocked,
        decisions,
        question_decisions,
        replies,
        verifying,
        pre_passed,
        post_passed,
        advancing,
        verify_running,
        judged,
        start_fingerprint,
        prereq_waits,
        prereq_reports,
        prereq_cannot_arrive,
        prereq_finishes,
        test_mode_refusals,
        placed,
        fans_handled,
        fan_widths,
        files_landed,
        // The log queries' folds: checked through the queries, not the state.
        tries: _,
        start_gates: _,
        begun: _,
    } = state.clone();
    RefState {
        created,
        queued,
        running,
        finished,
        cost_usd,
        open_gates,
        person_only_gates,
        closed_gates,
        merged,
        routes,
        passes,
        paused,
        halted,
        cap_reached,
        interrupted,
        held,
        definition_rev,
        ended,
        cancelled,
        retry_floors,
        ignored_after_end,
        consent_pending,
        consent_history,
        graph_edits_submitted,
        graph_edits_since_finish,
        graph_edits,
        graph_edits_staged,
        ending,
        ending_changes,
        end_note,
        repos_merged,
        env_waits,
        env_wait_count,
        env_cleanups,
        env_cleared,
        env_waited_finishes,
        deferred_start,
        resumes,
        usage_wait_seconds,
        usage_limits,
        routed,
        policy_tallies,
        policy_asked,
        policy_consents,
        forward_merges,
        work_ahead_notices,
        questions,
        blocked,
        unblocked,
        decisions,
        question_decisions,
        replies,
        verifying,
        pre_passed,
        post_passed,
        advancing,
        verify_running,
        judged,
        start_fingerprint,
        prereq_waits,
        prereq_reports,
        prereq_cannot_arrive,
        prereq_finishes,
        test_mode_refusals,
        placed,
        fans_handled,
        fan_widths,
        files_landed,
    }
}

/// Every key the try and gate scans look at in `events`, and one the log never names.
fn keys(events: &[Event]) -> BTreeSet<NodeKey> {
    let mut keys = BTreeSet::from([NodeKey::new("absent", 1)]);
    for event in events {
        match event {
            Event::NodeStarted { key, .. }
            | Event::NodeFinished { key, .. }
            | Event::FanReturned { key, .. }
            | Event::GateOpened { key, .. }
            | Event::GateClosed { key, .. } => {
                keys.insert(key.clone());
            }
            Event::FanPlaced { keys: placed, .. } | Event::Interrupted { keys: placed } => {
                keys.extend(placed.iter().cloned());
            }
            _ => {}
        }
    }
    keys
}

/// Checks the real fold against the reference on `events` and on every prefix of it: the
/// replayed state, the state of one [`crate::record::Replayer`] pushed event by event, the next
/// try of every key, every start gate approval the log can ask about and whether the run has
/// begun, each through the free functions and through the folded state.
pub(crate) fn assert_matches_reference(events: &[Event]) {
    let mut replayer = crate::record::Replayer::new();
    for end in 0..=events.len() {
        let prefix = &events[..end];
        if end > 0 {
            replayer.push(&events[end - 1]);
        }
        let folded = replayer.state();
        let reference = replay(prefix);
        assert_eq!(
            project(&crate::record::replay(prefix)),
            reference,
            "replay differs from the reference after {end} events"
        );
        assert_eq!(
            project(folded),
            reference,
            "the replayer differs from the reference after {end} events"
        );
        assert_eq!(
            folded.has_begun(),
            has_begun(prefix),
            "has begun differs after {end} events"
        );
        let mut questions = BTreeSet::from([String::new()]);
        let mut persons = BTreeSet::from(["nobody".to_string()]);
        for event in prefix {
            match event {
                Event::GateOpened { question, .. } => {
                    questions.insert(question.clone());
                }
                Event::GateClosed { by, .. } => {
                    persons.insert(by.clone());
                }
                _ => {}
            }
        }
        for key in keys(prefix) {
            let tries = next_try(prefix, &key);
            assert_eq!(
                crate::record::next_try(prefix, &key),
                tries,
                "next try of {key} differs after {end} events"
            );
            assert_eq!(
                folded.next_try(&key),
                tries,
                "folded next try of {key} differs after {end} events"
            );
            for question in &questions {
                for person in &persons {
                    let approved = start_gate_approved(prefix, &key, question, person);
                    assert_eq!(
                        crate::record::start_gate_approved(prefix, &key, question, person),
                        approved,
                        "start gate approval of {key} differs after {end} events"
                    );
                    assert_eq!(
                        folded.start_gate_approved(&key, question, person),
                        approved,
                        "folded start gate approval of {key} differs after {end} events"
                    );
                }
            }
        }
    }
}
