//! The scheduler: what a run does next, decided from its definition and its replayed state.
//!
//! [`step`] is pure. It walks the graph from `start` over the recorded results (never over
//! `RouteTaken` events, which are for display), so the same log always gives the same commands and
//! a command already carried out is not given again: a started key is running, an opened gate is
//! open, a merged branch is merged. The engine carries out each [`Command`], appends the matching
//! event, replays and calls [`step`] again.
//!
//! The rules, in the words of the product and its design:
//! - Routing runs only the routed path: the first route whose `when` all match the typed result (a
//!   route with no `when` always matches), else the `default` route, else the run fails `no route
//!   for a result` at that node.
//! - Fan-out: `to = [a, b]` starts one branch per listed node; `fan_out = { over, to, width }` one
//!   branch of `to` per entry of the list field. A list longer than `width` (default
//!   [`Limits::fan_out_width`]) fails the fan-out node `branch limit exceeded`. Branch `i` of fan
//!   node `f` adds `(f, i)` to the key's branch. A `fan_out` with `beside` also starts one branch
//!   per side node after its item branches (indexes `n..n+s`); sides carry no item, never count
//!   toward `width` and join like item branches. With [`Limits::place_spread`], a fan-out whose
//!   route sets `spread` (a list `to` or a `fan_out`) is first offered whole for placement
//!   ([`Command::Spread`]); its keys start here only once the log keeps it (`FanKept`), and a
//!   placed key (`FanPlaced`) counts as running but holds no session or branch slot.
//! - Joins: a branch that routes to a node with `join` arrives there. `all` waits until every
//!   branch has arrived or ended, merges the arrived ones in branch order and runs the join once;
//!   `any` takes the first arrival in log order, cancels the branches still going and merges only
//!   the winner.
//! - Passes: each instance of a node within one branch gets the next pass (1, 2, ...). A route with
//!   `max_passes = n` is taken only while its target's next pass is at most `n`; past that it
//!   follows `on_bound` (a node or an end), or fails `loop bound reached` when `on_bound` is
//!   absent or `"fail"`.
//! - Retries: a failed try is rerun as a new try of the same key while the failures since the last
//!   retry step are at most the node's `retries` (node, then `[defaults]`, then
//!   [`Limits::retries`]). Failures that a rerun cannot change are never retried (see
//!   [`is_retried`]).
//! - Failure rule: once a branch has failed (retries spent, a derived failure, or a failure end),
//!   nothing new starts, gates do not open and branches do not merge; running keys finish; when
//!   nothing runs the run ends Failed with the earliest failure in log order.
//! - Success rule: when nothing is left to do, the run succeeds if it reached at least one end,
//!   none of them a failure end, no branch failed, and every outcome promised by the success ends
//!   reached was delivered by a field marked `outcome` of a completed key; otherwise it fails
//!   `outcome promised but not delivered`.
//! - Limits: starts never exceed `free` (free session slots across runs, which the engine counts),
//!   and the branches of one run that have a running key never exceed
//!   [`Limits::max_parallel_branches`]. Gates, sleeping polls, keys waiting their turn and the
//!   keys of checks nodes (which pools govern) hold no slot. Runs at once ([`Limits::max_concurrent_runs`]) are the engine's queue; [`Limits`]
//!   offers the arithmetic.
//! - A run that is halted, interrupted (an `Interrupted` key not started again), held, ended or
//!   cancelled gets no commands: it waits for Kyle ([`resume_set`], [`retry_set`]). A paused run
//!   starts nothing, but still cancels, and ends once nothing is left to do.
//! - Checks nodes: a `no_verdict` result with no route for it holds the run on that key
//!   (`check had no verdict`) instead of failing it, and a resume reruns just that key. A routed
//!   `no_verdict` routes like any result; `fail` is an ordinary result, never a failure.
//! - Environment waits: a run with an open environment wait gets no command. A key whose wait
//!   cleared is ready to start again whatever its last try says, and the failure the wait
//!   answered does not count against `retries`. Whether an environment failure waits is the
//!   runtime's (a setting); this module only reads the waits the log records.

use std::collections::{BTreeSet, HashMap, VecDeque};

use serde_json::Value;

use crate::definition::{
    Definition, EndKind, FanOut, FieldType, GateWhen, JoinWait, NO_VERDICT, Node, Outcome, Route,
    Target, Width,
};
use crate::failure::{Failure, FailureReason};
use crate::fan_width::Work;
use crate::record::{EndState, NodeKey, RunState};
use crate::schema::{self, TypedResult, TypedValue};

/// A key's fan-out branch: `(fan node, item index)` pairs, outermost first.
pub type Branch = Vec<(String, u32)>;

/// `on_bound` value that fails the run (also the default).
const ON_BOUND_FAIL: &str = "fail";

/// The engine's limits, all settings (D19).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limits {
    /// `workflows.max_concurrent_runs`: hand-started runs executing at once; the rest are
    /// Queued. Lane and landing runs are not counted and never wait for it
    /// ([`crate::record::StartedBy::counts_toward_run_limit`]).
    pub max_concurrent_runs: u32,
    /// `workflows.max_concurrent_sessions`: agent sessions plus programs executing across all
    /// runs, lane and landing runs included; `None` is twice the run limit.
    pub max_concurrent_sessions: Option<u32>,
    /// `workflows.max_parallel_branches`: branches of one run executing at once.
    pub max_parallel_branches: u32,
    /// `workflows.fan_out_width`: the widest per-item fan-out when a route sets no `width`.
    pub fan_out_width: u32,
    /// `workflows.retries`: automatic retries of a node that sets none.
    pub retries: u32,
    /// `workflows.loop_bound`: passes of a loop whose route sets no `max_passes`.
    pub loop_bound: u32,
    /// `workflows.run_max_cost_usd`: the cost cap of one run; `None` is no cap.
    pub run_max_cost_usd: Option<f64>,
    /// Whether a spreading fan-out (`fan_out.spread`, or `spread` on a list `to`) is offered for
    /// placement elsewhere ([`Command::Spread`]) before its branches start here. Off: a spreading
    /// fan-out runs as a plain one.
    pub place_spread: bool,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_concurrent_runs: 3,
            max_concurrent_sessions: None,
            max_parallel_branches: 3,
            fan_out_width: 8,
            retries: 2,
            loop_bound: 5,
            run_max_cost_usd: None,
            place_spread: false,
        }
    }
}

/// Whether `route` (taken from `from` to `target`) is a depth-first back edge from `start`
/// (the caller has checked the route sets no `max_passes`): the routes `limits.loop_bound`
/// bounds.
fn closes_unbounded_cycle(
    definition: &Definition,
    from: &str,
    route: &Route,
    target: &str,
) -> bool {
    fn successors(node: &Node) -> Vec<(&str, &Route)> {
        let mut out = Vec::new();
        for route in &node.routes {
            match &route.to {
                Some(Target::One(to)) => out.push((to.as_str(), route)),
                Some(Target::Many(targets)) => {
                    out.extend(targets.iter().map(|to| (to.as_str(), route)))
                }
                None => {}
            }
            if let Some(fan_out) = &route.fan_out {
                out.push((fan_out.to.as_str(), route));
            }
        }
        out
    }
    fn visit<'d>(
        definition: &'d Definition,
        name: &'d str,
        visited: &mut BTreeSet<&'d str>,
        stack: &mut Vec<(&'d str, Option<&'d Route>)>,
        found: &mut Option<bool>,
        goal: (&str, &str, usize),
    ) {
        if found.is_some() || !visited.insert(name) {
            return;
        }
        let Some(node) = definition.node(name) else {
            return;
        };
        for (to, route) in successors(node) {
            if stack.iter().any(|(entry, _)| *entry == to) {
                if name == goal.0 && to == goal.1 && route.line == goal.2 {
                    *found = Some(true);
                    return;
                }
            } else {
                stack.push((to, Some(route)));
                visit(definition, to, visited, stack, found, goal);
                stack.pop();
            }
        }
    }
    let mut found = None;
    visit(
        definition,
        definition.start_node(),
        &mut BTreeSet::new(),
        &mut vec![(definition.start_node(), None)],
        &mut found,
        (from, target, route.line),
    );
    found.unwrap_or(false)
}

impl Limits {
    /// Sessions that may execute at once across all runs.
    pub fn session_limit(&self) -> usize {
        self.max_concurrent_sessions
            .unwrap_or(self.max_concurrent_runs.saturating_mul(2)) as usize
    }

    /// The `free` argument of [`step`] when `running` sessions execute across all runs.
    pub fn free_sessions(&self, running: usize) -> usize {
        self.session_limit().saturating_sub(running)
    }

    /// Whether one more hand-started run may start executing while `executing` hand-started runs
    /// do; otherwise it is Queued.
    pub fn admits_run(&self, executing: usize) -> bool {
        executing < self.max_concurrent_runs as usize
    }
}

/// What the engine does next for one run. Every command is idempotent: [`step`] gives it again
/// until the event it leads to is in the log.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// Start a try of the key (`NodeStarted`); the try number is one more than its earlier tries.
    Start(NodeKey),
    /// Open the key's gate (`GateOpened`) with the node's question.
    OpenGate(NodeKey),
    /// Merge a finished branch into the run branch (`BranchMerged`) before `join` runs as `key`.
    /// A conflict is recorded as a `NodeFinished` of `key` failed `merge conflict` (after a
    /// `NodeStarted` with no process); the branch then fails, no further merge of the join is
    /// asked for, and the run ends Failed once nothing runs.
    MergeBranch {
        join: String,
        branch: Branch,
        key: NodeKey,
    },
    /// Stop every running key of the branch: a join `any` took another branch. Whatever the
    /// stopped tries record is ignored, since the branch no longer counts.
    CancelBranch { join: String, branch: Branch },
    /// Offer the branches of the spreading fan-out instance `fan` for placement elsewhere: `keys`
    /// are its branch keys in branch order, none started. The engine records `FanPlaced` (the
    /// keys run elsewhere and count as running) or `FanKept` (they start here as plain keys);
    /// until one of them is in the log the command is given again and the keys do not start.
    Spread { fan: NodeKey, keys: Vec<NodeKey> },
    /// Choose the width of the auto fan-out instance `fan` once (`FanWidthChosen`): between `min`
    /// and `max`, or `local` when the fan runs here (`min(max, workflows.fan_out_width)`). Until
    /// the log holds the width, the fan has no branches and the command is given again.
    ChooseWidth {
        fan: NodeKey,
        min: u32,
        max: u32,
        local: u32,
        /// Whether the route spreads, so a placement may answer.
        spread: bool,
        /// The work the fan sizes by, when it has `size`.
        work: Option<Work>,
        /// The route's `over` name the items are written under.
        over: String,
        /// The fan's side nodes (`fan_out.beside`), which run beside the chosen width and never
        /// widen it; 0 without them.
        sides: u32,
    },
    /// Hold the run on `key` (`Held`): a checks node gave no verdict and nothing routes it. The
    /// run then waits for a resume, which reruns the key.
    Hold { key: NodeKey, failure: Failure },
    /// Append `Ended`. A failure end of the definition ends with a `failure end reached` failure
    /// at the key that routed to it ([`Failed::failure`]).
    End {
        state: EndState,
        failure: Option<Failure>,
    },
    /// The run reached a `give_back` end of the definition and nothing else runs: the engine
    /// hands the task back to its queue with the end's `reason` instead of failing the run.
    GiveBack {
        end: String,
        /// The key whose result routed to the end.
        from: NodeKey,
        reason: String,
    },
}

/// A failed branch.
#[derive(Debug, Clone, PartialEq)]
pub enum Failed {
    /// A node failed for good, or routing from its result failed.
    Node(Failure),
    /// The branch reached a failure end of the definition, from key `from`; `reason` is the
    /// end's own text.
    End {
        end: String,
        from: NodeKey,
        reason: Option<String>,
    },
}

impl Failed {
    /// The failure the `Ended` event records; a failure end of the definition gives `failure end
    /// reached` at the key that routed to it, with the end's name and reason as its detail.
    pub fn failure(&self) -> Option<Failure> {
        match self {
            Failed::Node(failure) => Some(failure.clone()),
            Failed::End { end, from, reason } => {
                let detail = match reason {
                    Some(reason) if !reason.is_empty() => format!("{end}: {reason}"),
                    _ => end.clone(),
                };
                Some(Failure::new(
                    FailureReason::FailureEndReached,
                    Some(from.clone()),
                    detail,
                ))
            }
        }
    }

    /// The key to rerun for a retry step.
    pub fn key(&self) -> Option<&NodeKey> {
        match self {
            Failed::Node(failure) => failure.node.as_ref(),
            Failed::End { from, .. } => Some(from),
        }
    }
}

/// An end a branch reached.
#[derive(Debug, Clone, PartialEq)]
pub struct ReachedEnd {
    pub end: String,
    pub kind: EndKind,
    /// The key whose result routed there.
    pub from: NodeKey,
    pub promised: Vec<Outcome>,
    /// The end's own text.
    pub reason: Option<String>,
}

/// Where every live branch of a run stands. Keys of a branch cancelled by a join `any` appear only
/// in `cancelling` (while they still run); nothing else of theirs counts.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Plan {
    /// Keys to start: a first try, an automatic retry or a revision, in branch order.
    pub ready: Vec<NodeKey>,
    pub running: Vec<NodeKey>,
    /// Keys whose gate must open (before the first try, or after a result).
    pub gates_to_open: Vec<NodeKey>,
    /// Keys waiting on an open gate.
    pub open_gates: Vec<NodeKey>,
    /// Polling keys whose last result was the `polls` value: the engine reruns them on its timer.
    pub sleeping: Vec<NodeKey>,
    /// Keys interrupted and not started again: the run waits for a resume.
    pub interrupted: Vec<NodeKey>,
    /// Checks keys whose unrouted `no_verdict` holds the run, with why: the run waits for a
    /// resume.
    pub held: Vec<(NodeKey, Failure)>,
    /// Branches to merge before their join runs, as `(join node, branch, the join's key)`.
    pub merges: Vec<(String, Branch, NodeKey)>,
    /// Cancelled branches that still have running keys, as `(join node, branch)`.
    pub cancels: Vec<(String, Branch)>,
    /// Running keys of cancelled branches.
    pub cancelling: Vec<NodeKey>,
    /// Failed branches, earliest in log order first.
    pub failed: Vec<Failed>,
    pub ends: Vec<ReachedEnd>,
    /// Outcomes delivered by completed keys (non-empty values of `outcome` fields).
    pub delivered: Vec<Outcome>,
    /// Nodes the walk reached, cancelled branches included.
    pub visited: BTreeSet<String>,
    /// Spreading fan-out instances to offer for placement, as `(fan key, branch keys in branch
    /// order)`: only with [`Limits::place_spread`], every branch key ready and none started, and
    /// no `FanPlaced` or `FanKept` of the fan in the log. Their keys are also in `ready`.
    pub spreads: Vec<(NodeKey, Vec<NodeKey>)>,
    /// Auto fan-out instances whose width the log does not hold yet.
    pub widths: Vec<WidthAsk>,
}

/// An auto fan-out instance waiting for its width ([`Plan::widths`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WidthAsk {
    pub fan: NodeKey,
    pub min: u32,
    pub max: u32,
    pub local: u32,
    pub spread: bool,
    pub work: Option<Work>,
    pub over: String,
    /// The fan's side nodes (`fan_out.beside`); 0 without them.
    pub sides: u32,
}

impl Plan {
    /// The failure that ends the run: the earliest.
    pub fn failure(&self) -> Option<&Failed> {
        self.failed.first()
    }

    /// Whether nothing is left to do: nothing ready, running, gated, sleeping, interrupted,
    /// merging or cancelling.
    pub fn is_idle(&self) -> bool {
        self.ready.is_empty()
            && self.running.is_empty()
            && self.gates_to_open.is_empty()
            && self.open_gates.is_empty()
            && self.sleeping.is_empty()
            && self.interrupted.is_empty()
            && self.held.is_empty()
            && self.merges.is_empty()
            && self.cancelling.is_empty()
            && self.widths.is_empty()
    }

    /// Outcomes promised by the success ends reached and not delivered, with the end promising
    /// each.
    pub fn missing_outcomes(&self) -> Vec<(Outcome, &ReachedEnd)> {
        let mut missing: Vec<(Outcome, &ReachedEnd)> = Vec::new();
        for end in self.ends.iter().filter(|end| end.kind == EndKind::Success) {
            for outcome in &end.promised {
                let listed = missing.iter().any(|(listed, _)| listed == outcome);
                if !self.delivered.contains(outcome) && !listed {
                    missing.push((*outcome, end));
                }
            }
        }
        missing
    }

    /// Nodes of the definition the run never reached: the paths not taken, shown skipped once the
    /// run ends.
    pub fn skipped<'d>(&self, definition: &'d Definition) -> Vec<&'d str> {
        definition
            .nodes
            .iter()
            .filter(|node| !self.visited.contains(&node.name))
            .map(|node| node.name.as_str())
            .collect()
    }
}

/// What the run does next. `free` is the number of session slots free across all runs
/// ([`Limits::free_sessions`]); at most that many keys start.
pub fn step(
    definition: &Definition,
    state: &RunState,
    limits: &Limits,
    free: usize,
) -> Vec<Command> {
    // A dispatcher's run is not driven by the scheduler: it starts, ends and fails nothing.
    if definition.dispatcher
        || state.cancelled
        || state.ended.is_some()
        || state.halted
        || !state.held.is_empty()
        || !state.env_waits.is_empty()
        || !state.questions.is_empty()
        || !state.blocked.is_empty()
        || !state.prereq_waits.is_empty()
    {
        return Vec::new();
    }
    let plan = plan(definition, state, limits);
    if !plan.interrupted.is_empty() {
        return Vec::new();
    }
    let mut commands: Vec<Command> = plan
        .cancels
        .iter()
        .map(|(join, branch)| Command::CancelBranch {
            join: join.clone(),
            branch: branch.clone(),
        })
        .collect();
    let nothing_runs = state.running.is_empty();
    if let Some(failed) = plan.failure() {
        if nothing_runs {
            commands.push(Command::End {
                state: EndState::Failed,
                failure: failed.failure(),
            });
        }
        return commands;
    }
    if !plan.held.is_empty() {
        commands.extend(plan.held.iter().map(|(key, failure)| Command::Hold {
            key: key.clone(),
            failure: failure.clone(),
        }));
        return commands;
    }
    if !state.paused {
        commands.extend(
            plan.merges
                .iter()
                .map(|(join, branch, key)| Command::MergeBranch {
                    join: join.clone(),
                    branch: branch.clone(),
                    key: key.clone(),
                }),
        );
        commands.extend(plan.gates_to_open.iter().cloned().map(Command::OpenGate));
        commands.extend(plan.widths.iter().map(|ask| Command::ChooseWidth {
            fan: ask.fan.clone(),
            min: ask.min,
            max: ask.max,
            local: ask.local,
            spread: ask.spread,
            work: ask.work,
            over: ask.over.clone(),
            sides: ask.sides,
        }));
        // A spread's keys wait for its placement or its keep: they get no start in this step.
        let spreading: BTreeSet<&NodeKey> =
            plan.spreads.iter().flat_map(|(_, keys)| keys).collect();
        commands.extend(plan.spreads.iter().map(|(fan, keys)| Command::Spread {
            fan: fan.clone(),
            keys: keys.clone(),
        }));
        commands.extend(starts(definition, state, &plan, limits, free, &spreading));
    }
    if commands.is_empty() && plan.is_idle() && nothing_runs {
        commands.push(finish(&plan));
    }
    commands
}

/// The keys to start now, within `free` and the per-run branch limit. A checks node's key takes
/// no session slot (pools govern checks), so it starts whatever `free` is. A key placed elsewhere
/// (`FanPlaced`) holds no branch slot either, and the keys of `spreading` do not start.
fn starts(
    definition: &Definition,
    state: &RunState,
    plan: &Plan,
    limits: &Limits,
    free: usize,
    spreading: &BTreeSet<&NodeKey>,
) -> Vec<Command> {
    let mut executing: BTreeSet<&Branch> = plan
        .running
        .iter()
        .chain(&plan.cancelling)
        .filter(|key| !key.branch.is_empty() && !state.placed.contains_key(*key))
        .map(|key| &key.branch)
        .collect();
    let mut commands = Vec::new();
    let mut sessions = 0;
    for key in &plan.ready {
        if spreading.contains(key) {
            continue;
        }
        let takes_session = !definition
            .node(&key.node)
            .is_some_and(crate::definition::Node::is_checks);
        if takes_session && sessions >= free {
            continue;
        }
        if !key.branch.is_empty() && !executing.contains(&key.branch) {
            if executing.len() >= limits.max_parallel_branches as usize {
                continue;
            }
            executing.insert(&key.branch);
        }
        if takes_session {
            sessions += 1;
        }
        commands.push(Command::Start(key.clone()));
    }
    commands
}

/// The `End` of a run with nothing left to do and no failed branch.
fn finish(plan: &Plan) -> Command {
    let failed = |failure| Command::End {
        state: EndState::Failed,
        failure: Some(failure),
    };
    if plan.ends.is_empty() {
        return failed(Failure::new(
            FailureReason::NoRouteForResult,
            None,
            "the run reached no end",
        ));
    }
    if let Some(end) = plan.ends.iter().find(|end| end.kind == EndKind::GiveBack) {
        return Command::GiveBack {
            end: end.end.clone(),
            from: end.from.clone(),
            reason: end.reason.clone().unwrap_or_default(),
        };
    }
    if let Some((outcome, end)) = plan.missing_outcomes().first() {
        return failed(Failure::new(
            FailureReason::OutcomePromisedNotDelivered,
            Some(end.from.clone()),
            format!(
                "the success end '{}' promises {}, which no node delivered",
                end.end,
                outcome_name(*outcome)
            ),
        ));
    }
    Command::End {
        state: EndState::Succeeded,
        failure: None,
    }
}

fn outcome_name(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Pr => "pr",
        Outcome::Document => "document",
        Outcome::Tasks => "tasks",
        Outcome::MergedPr => "merged_pr",
    }
}

/// Where every branch of the run stands ([`step`] without the limits).
pub fn plan(definition: &Definition, state: &RunState, limits: &Limits) -> Plan {
    let mut walk = Walk::new(definition, state, limits);
    walk.run();
    walk.finish()
}

/// The keys a resume reruns, each as a new try that does not count against `retries`: every key
/// interrupted, still recorded running (a halt) or held. Other completed keys are never in it,
/// a key waiting on an open gate stays a gate, and a key placed elsewhere (`FanPlaced`) runs
/// there still, so it is never rerun here.
pub fn resume_set(state: &RunState) -> Vec<NodeKey> {
    let keys: BTreeSet<&NodeKey> = state
        .running
        .keys()
        .chain(state.interrupted.keys())
        .chain(state.held.keys())
        .filter(|key| !state.open_gates.contains_key(*key) && !state.placed.contains_key(*key))
        .collect();
    keys.into_iter().cloned().collect()
}

/// The keys a retry step may rerun: one per failed branch, earliest first. Everything else keeps
/// its recorded result, finished sibling branches included. The engine reruns one (a picker when
/// several failed) by starting it; that start reopens the failed run and gives the key its
/// retries again ([`RunState::retry_floors`]).
///
/// When no branch failed but the run ended Failed (a promised outcome not delivered), it is the
/// key the `Ended` failure names.
///
/// A join whose merge conflicted is never in it: a conflict is terminal for the run, and only a
/// fresh run recovers (rerunning the join would start it without its branches merged).
pub fn retry_set(definition: &Definition, state: &RunState, limits: &Limits) -> Vec<NodeKey> {
    let mut keys: Vec<NodeKey> = Vec::new();
    for failed in plan(definition, state, limits).failed {
        if let Failed::Node(failure) = &failed
            && failure.reason == FailureReason::MergeConflict
        {
            continue;
        }
        if let Some(key) = failed.key()
            && !keys.contains(key)
        {
            keys.push(key.clone());
        }
    }
    // A run that ended Failed with no failed branch (a promised outcome not delivered) names the
    // key in its `Ended` failure.
    if keys.is_empty()
        && let Some((EndState::Failed, Some(failure))) = &state.ended
        && failure.reason != FailureReason::MergeConflict
        && let Some(key) = &failure.node
    {
        keys.push(key.clone());
    }
    keys
}

/// Why a retry step with a fresh definition is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct FreshRetryRefusal(pub String);

/// Whether a retry step may continue the run on `new` in place of `old`, reusing every completed
/// result. Refused when a node the run completed is gone, or one of its output fields is gone,
/// renamed or of another type (a choice may gain values but not lose any), or it gains a required
/// field (its recorded results would not have it).
pub fn check_fresh_retry(
    old: &Definition,
    new: &Definition,
    state: &RunState,
) -> Result<(), FreshRetryRefusal> {
    let completed: BTreeSet<&str> = state
        .finished
        .iter()
        .filter(|finished| finished.succeeded())
        .map(|finished| finished.key.node.as_str())
        .collect();
    for name in completed {
        let refuse = |what: String| {
            Err(FreshRetryRefusal(format!(
                "the new definition {what}, which this run completed; restart instead"
            )))
        };
        let Some(new_node) = new.node(name) else {
            return refuse(format!("drops node '{name}'"));
        };
        let Some(old_node) = old.node(name) else {
            continue;
        };
        for field in old_node.schema.fields() {
            match new_node
                .schema
                .fields()
                .iter()
                .find(|new| new.name == field.name)
            {
                None => return refuse(format!("drops output field '{}' of '{name}'", field.name)),
                Some(new)
                    if !compatible(&field.field_type, &new.field_type)
                        || (field.field_type == FieldType::Data
                            && subschema(&old_node.schema, &field.name)
                                != subschema(&new_node.schema, &field.name)) =>
                {
                    return refuse(format!("changes output field '{}' of '{name}'", field.name));
                }
                Some(_) => {}
            }
        }
        for field in new_node.schema.fields() {
            let known = old_node
                .schema
                .fields()
                .iter()
                .any(|old| old.name == field.name);
            if !known && !field.optional {
                return refuse(format!(
                    "adds required output field '{}' to '{name}'",
                    field.name
                ));
            }
        }
    }
    Ok(())
}

/// The schema of one top-level property in a node's document.
fn subschema<'a>(schema: &'a crate::schema::OutputSchema, name: &str) -> Option<&'a Value> {
    schema.document().get("properties")?.get(name)
}

fn compatible(old: &FieldType, new: &FieldType) -> bool {
    match (old, new) {
        (FieldType::Choice(old), FieldType::Choice(new)) => {
            old.iter().all(|value| new.contains(value))
        }
        _ => old == new,
    }
}

/// Whether a failure with this reason is retried automatically. Not retried: failures a rerun of
/// the same key cannot change (routing, bounds, width, outcomes, a merge conflict, a merge that
/// merged only some repositories), and those that are Kyle's or the engine's decision (a cancelled
/// gate, an interruption not resumed, a missing OS sandbox that needs or got an answer), a pool
/// request refused (an undeclared pool, a kind clash or a deadlock, which an immediate rerun meets
/// again), and a post that did not go through, since it may have been sent.
///
/// Environment failures keep the answer they had before the class existed (retried, as any
/// failure a rerun may change). When environment waits are on, the runtime records a wait for
/// every environment failure before the scheduler sees it, so none of them is retried then.
pub fn is_retried(reason: FailureReason) -> bool {
    !matches!(
        reason,
        FailureReason::NoRouteForResult
            | FailureReason::LoopBoundReached
            | FailureReason::BranchLimitExceeded
            | FailureReason::OutcomePromisedNotDelivered
            | FailureReason::MergeConflict
            | FailureReason::GateCancelled
            | FailureReason::InterruptedNotResumed
            | FailureReason::PostNotSent
            | FailureReason::SandboxRequired
            | FailureReason::SandboxRefused
            | FailureReason::GraphEditRefused
            | FailureReason::PartlyMerged
            | FailureReason::PoolRefused
            | FailureReason::DocumentRefused
            | FailureReason::DocumentConflict
            | FailureReason::QueuePushRefused
            | FailureReason::RecordRefused
            | FailureReason::TokenNotHeld
    )
}

/// The node's automatic retries.
fn retries_of(definition: &Definition, node: &Node, limits: &Limits) -> usize {
    node.settings
        .retries
        .or(definition.defaults.retries)
        .unwrap_or(limits.retries) as usize
}

/// `(fan id, branch index)` pairs from the outermost fan-out in.
type Scope = Vec<(usize, usize)>;

/// One line of execution: a key to look at and the log position that led to it.
struct Chain {
    key: NodeKey,
    scope: Scope,
    /// The index in `RunState::finished` of the finish that routed here (0 for `start`).
    time: usize,
}

#[derive(Debug, Clone)]
enum BranchEnd {
    Open,
    Arrived { join: String, time: usize },
    Ended { time: usize },
}

impl BranchEnd {
    fn is_open(&self) -> bool {
        matches!(self, BranchEnd::Open)
    }
}

/// One fan-out instance.
struct Fan {
    key: NodeKey,
    scope: Scope,
    time: usize,
    /// For a per-item fan-out, its `to`: an empty list continues at the join found from it.
    seed: Option<String>,
    branches: Vec<BranchEnd>,
    resolved: bool,
    /// A fan-out (per-item or a list fan) whose route sets `spread`.
    spread: bool,
    /// The first key of each branch (`None` when the branch went straight to an end or join).
    entries: Vec<Option<NodeKey>>,
}

/// What one chain stopped at.
enum Item {
    Ready(NodeKey),
    Running(NodeKey),
    OpenGate(NodeKey),
    Gated(NodeKey),
    Sleeping(NodeKey),
    Interrupted(NodeKey),
    Held(NodeKey, Failure),
    Width(WidthAsk),
    Merge(String, Branch, NodeKey),
    Failed(usize, Failed),
    End(ReachedEnd),
    Delivered(Vec<Outcome>),
}

/// A key's state from the log.
enum Status {
    Running,
    Interrupted,
    NeedsGate,
    Gated,
    Ready,
    Sleeping,
    Failed(usize, Failure),
    Done(usize, TypedResult),
}

struct Walk<'a> {
    definition: &'a Definition,
    state: &'a RunState,
    limits: &'a Limits,
    /// Indices into `state.finished` per key, in log order.
    finishes: HashMap<&'a NodeKey, Vec<usize>>,
    /// The last pass given to each `(node, branch)`.
    passes: HashMap<(String, Branch), u32>,
    /// How many joins so far merge each `(join, branch)`, to match against `state.merged`.
    merge_uses: HashMap<(String, Branch), usize>,
    fans: Vec<Fan>,
    items: Vec<(Scope, Item)>,
    queue: VecDeque<Chain>,
    /// Branches cancelled by a join `any`, with that join, in the order cancelled.
    cancelled: Vec<((usize, usize), String)>,
    visited: BTreeSet<String>,
}

impl<'a> Walk<'a> {
    fn new(definition: &'a Definition, state: &'a RunState, limits: &'a Limits) -> Self {
        let mut finishes: HashMap<&NodeKey, Vec<usize>> = HashMap::new();
        for (index, finished) in state.finished.iter().enumerate() {
            finishes.entry(&finished.key).or_default().push(index);
        }
        Self {
            definition,
            state,
            limits,
            finishes,
            passes: HashMap::new(),
            merge_uses: HashMap::new(),
            fans: Vec::new(),
            items: Vec::new(),
            queue: VecDeque::new(),
            cancelled: Vec::new(),
            visited: BTreeSet::new(),
        }
    }

    fn run(&mut self) {
        // A dispatcher has no start and no nodes: the scheduler never starts anything for it.
        let Some(start) = self
            .definition
            .start
            .as_ref()
            .map(|start| start.value.clone())
        else {
            return;
        };
        // A run started at a node (`StartedAt`) enters the graph there: the ancestors were handed
        // back and are never walked.
        let entry = self
            .state
            .start_at
            .clone()
            .filter(|node| self.definition.node(node).is_some())
            .unwrap_or(start);
        if let Some(chain) = self.enter(Vec::new(), Vec::new(), None, &entry, 0) {
            self.queue.push_back(chain);
        }
        loop {
            while let Some(chain) = self.queue.pop_front() {
                self.walk(chain);
            }
            let mut progressed = false;
            for id in 0..self.fans.len() {
                if !self.fans[id].resolved {
                    progressed |= self.resolve(id);
                }
            }
            if !progressed {
                break;
            }
        }
    }

    fn next_pass(&self, node: &str, branch: &Branch) -> u32 {
        self.passes
            .get(&(node.to_string(), branch.clone()))
            .copied()
            .unwrap_or(0)
            + 1
    }

    fn next_key(&mut self, node: &str, branch: Branch) -> NodeKey {
        let pass = self
            .passes
            .entry((node.to_string(), branch.clone()))
            .or_insert(0);
        *pass += 1;
        NodeKey {
            node: node.to_string(),
            branch,
            pass: *pass,
        }
    }

    fn push(&mut self, scope: &Scope, item: Item) {
        self.items.push((scope.clone(), item));
    }

    fn fail(&mut self, scope: &Scope, time: usize, failure: Failure) {
        self.push(scope, Item::Failed(time, Failed::Node(failure)));
    }

    /// Follows one chain until it waits, fails, ends, arrives at a join or fans out.
    fn walk(&mut self, mut chain: Chain) {
        loop {
            self.visited.insert(chain.key.node.clone());
            let Some(node) = self.definition.node(&chain.key.node) else {
                let detail = format!("node '{}' is not in the definition", chain.key.node);
                let failure =
                    Failure::new(FailureReason::NoRouteForResult, Some(chain.key), detail);
                self.fail(&chain.scope, chain.time, failure);
                return;
            };
            let key = chain.key.clone();
            let item = match self.status(&key, node) {
                Status::Done(time, typed) => {
                    self.deliver(&chain.scope, &typed);
                    match self.route(&chain, node, &typed, time) {
                        Some(next) => {
                            chain = next;
                            continue;
                        }
                        None => return,
                    }
                }
                Status::Running => Item::Running(key),
                Status::Interrupted => Item::Interrupted(key),
                Status::NeedsGate => Item::OpenGate(key),
                Status::Gated => Item::Gated(key),
                Status::Ready => Item::Ready(key),
                Status::Sleeping => Item::Sleeping(key),
                Status::Failed(time, failure) => Item::Failed(time, Failed::Node(failure)),
            };
            self.push(&chain.scope, item);
            return;
        }
    }

    fn status(&self, key: &NodeKey, node: &Node) -> Status {
        if self.state.running.contains_key(key) {
            return Status::Running;
        }
        if self.state.interrupted.contains_key(key) {
            return Status::Interrupted;
        }
        // An open gate holds the key whatever the node declares: a built-in's start gate is
        // opened by the runtime on a key whose node has no gate of its own.
        if self.state.open_gates.contains_key(key) {
            return Status::Gated;
        }
        // Its environment wait cleared: it reruns from its start, whatever its last try says.
        if self.state.env_cleared.contains(key) {
            return Status::Ready;
        }
        let indices = self.finishes.get(key).map(Vec::as_slice).unwrap_or(&[]);
        let Some(&last) = indices.last() else {
            return self.before_first_try(key, node);
        };
        match &self.state.finished[last].failure {
            Some(failure) => self.after_failure(key, node, indices, failure),
            None => self.after_result(key, node, indices),
        }
    }

    fn before_first_try(&self, key: &NodeKey, node: &Node) -> Status {
        let gated = node
            .gate
            .as_ref()
            .is_some_and(|gate| gate.when == GateWhen::Before);
        let closed = self
            .state
            .closed_gates
            .iter()
            .any(|gate| &gate.key == key && !gate.person_only);
        if !gated || closed {
            Status::Ready
        } else if self.state.open_gates.contains_key(key) {
            Status::Gated
        } else {
            Status::NeedsGate
        }
    }

    /// A failed last try: retried while the budget lasts, else the branch fails.
    fn after_failure(
        &self,
        key: &NodeKey,
        node: &Node,
        indices: &[usize],
        failure: &Failure,
    ) -> Status {
        let floor = self.state.retry_floors.get(key).copied().unwrap_or(0);
        // A failure an environment wait answered, or a try stopped as uncounted, is not counted
        // against `retries`.
        let failures: Vec<&Failure> = indices
            .iter()
            .filter_map(|index| {
                let failure = self.state.finished[*index].failure.as_ref()?;
                Some((*index, failure))
            })
            .skip(floor)
            .filter(|(index, _)| !self.state.env_waited_finishes.contains(index))
            .filter(|(index, _)| !self.state.finished[*index].stop.uncounted)
            .map(|(_, failure)| failure)
            .collect();
        // No failed try since a retry step's floor: the step's start gate was approved and the new
        // try has not started yet, whatever the reason of the failure it reruns. Counted before the
        // environment-wait and uncounted filters, which may leave `failures` empty without a retry
        // step.
        let failed_since_floor = indices
            .iter()
            .filter(|index| self.state.finished[**index].failure.is_some())
            .count()
            > floor;
        if !failed_since_floor {
            return Status::Ready;
        }
        let last = *indices.last().unwrap_or(&0);
        // A stop that holds the retry fails the branch whatever the budget says.
        let held = self.state.finished[last].stop.hold_retry;
        let retries = retries_of(self.definition, node, self.limits);
        if !held && is_retried(failure.reason) && failures.len() <= retries {
            return Status::Ready;
        }
        let every_try_hit = failures.iter().all(|each| each.reason == failure.reason);
        Status::Failed(
            last,
            Failure::after_retries(
                failure.reason,
                Some(key.clone()),
                failure.detail.clone(),
                every_try_hit,
            ),
        )
    }

    /// A result as last recorded: held by an after gate, revised, sleeping or done.
    fn after_result(&self, key: &NodeKey, node: &Node, indices: &[usize]) -> Status {
        let last = *indices.last().unwrap_or(&0);
        let mut value = self.state.finished[last]
            .result
            .clone()
            .unwrap_or(Value::Null);
        let gated = node
            .gate
            .as_ref()
            .is_some_and(|gate| gate.when == GateWhen::After);
        if gated {
            let successes = indices
                .iter()
                .filter(|index| self.state.finished[**index].succeeded())
                .count();
            let closes: Vec<_> = self
                .state
                .closed_gates
                .iter()
                .filter(|gate| &gate.key == key && !gate.person_only)
                .collect();
            let Some(close) = closes.last().filter(|_| closes.len() >= successes) else {
                return if self.state.open_gates.contains_key(key) {
                    Status::Gated
                } else {
                    Status::NeedsGate
                };
            };
            if close.revises() {
                return Status::Ready;
            }
            if let (Some(Value::Object(edit)), Value::Object(result)) = (&close.edit, &mut value) {
                result.extend(edit.clone());
            }
        }
        // The engine-owned fields (`bongos_*`) the runner keeps beside the declared ones are never
        // routed on, and the definition's schema does not name them.
        if let Value::Object(result) = &mut value {
            result.retain(|name, _| !name.starts_with(schema::ENGINE_FIELD_PREFIX));
        }
        // The chosen width of an auto fan wrote its items (objects) under `over` in the result
        // (`FanWidthChosen`): they are not what the node's schema types, and an auto fan reads no
        // items from the typed result, so the schema sees an empty list there.
        if self.state.fan_widths.contains_key(key)
            && let Value::Object(result) = &mut value
        {
            for fan_out in node
                .routes
                .iter()
                .filter_map(|route| route.fan_out.as_ref())
            {
                if fan_out.width == Some(Width::Auto) && result.contains_key(&fan_out.over) {
                    result.insert(fan_out.over.clone(), Value::Array(Vec::new()));
                }
            }
        }
        let typed = match schema::check(&node.schema, &value) {
            Ok(typed) => typed,
            Err(detail) => {
                let failure =
                    Failure::new(FailureReason::NodeOutputInvalid, Some(key.clone()), detail);
                return Status::Failed(last, failure);
            }
        };
        if let Some(polls) = &node.polls
            && typed
                .fields
                .iter()
                .any(|field| field.value.as_str() == Some(polls.value.as_str()))
        {
            return Status::Sleeping;
        }
        Status::Done(last, typed)
    }

    fn deliver(&mut self, scope: &Scope, typed: &TypedResult) {
        let outcomes: Vec<Outcome> = typed
            .outcomes()
            .filter(|(_, value)| match value {
                TypedValue::List(items) => !items.is_empty(),
                value => value.as_str().is_none_or(|text| !text.trim().is_empty()),
            })
            .map(|(outcome, _)| outcome)
            .collect();
        if !outcomes.is_empty() {
            self.push(scope, Item::Delivered(outcomes));
        }
    }

    /// Routes a completed key; the next key of the same chain, if any.
    fn route(
        &mut self,
        chain: &Chain,
        node: &Node,
        typed: &TypedResult,
        time: usize,
    ) -> Option<Chain> {
        let Some(route) = choose_route(node, typed) else {
            if node.is_checks()
                && typed.get("verdict").and_then(TypedValue::as_str) == Some(NO_VERDICT)
            {
                let failure = Failure::new(
                    FailureReason::CheckNoVerdict,
                    Some(chain.key.clone()),
                    describe_no_verdict(node, typed),
                );
                self.push(&chain.scope, Item::Held(chain.key.clone(), failure));
                return None;
            }
            let failure = Failure::new(
                FailureReason::NoRouteForResult,
                Some(chain.key.clone()),
                describe_unrouted(node, typed),
            );
            self.fail(&chain.scope, time, failure);
            return None;
        };
        if let Some(fan_out) = &route.fan_out {
            self.fan_out_items(chain, typed, fan_out, time);
            return None;
        }
        match &route.to {
            Some(Target::One(target)) => {
                let target = self.bounded(chain, route, target, time)?;
                let branch = chain.key.branch.clone();
                self.enter(chain.scope.clone(), branch, Some(&chain.key), &target, time)
            }
            Some(Target::Many(targets)) => {
                self.spawn_fan(chain, targets.clone(), None, time, route.spread);
                None
            }
            None => {
                let failure = Failure::new(
                    FailureReason::NoRouteForResult,
                    Some(chain.key.clone()),
                    "the route has no target",
                );
                self.fail(&chain.scope, time, failure);
                None
            }
        }
    }

    /// The target of a route after its bound: itself, the `on_bound` target, or `None` when the
    /// run fails `loop bound reached`.
    fn bounded(
        &mut self,
        chain: &Chain,
        route: &Route,
        target: &str,
        time: usize,
    ) -> Option<String> {
        let max = match route.max_passes {
            Some(max) => max,
            None if closes_unbounded_cycle(self.definition, &chain.key.node, route, target) => {
                self.limits.loop_bound
            }
            None => return Some(target.to_string()),
        };
        if self.definition.end(target).is_some() || self.next_pass(target, &chain.key.branch) <= max
        {
            return Some(target.to_string());
        }
        match route.on_bound.as_deref() {
            Some(on_bound) if on_bound != ON_BOUND_FAIL => Some(on_bound.to_string()),
            _ => {
                let detail = format!(
                    "the route from '{}' to '{target}' reached its bound of {max} passes",
                    chain.key.node
                );
                let failure = Failure::new(
                    FailureReason::LoopBoundReached,
                    Some(chain.key.clone()),
                    detail,
                );
                self.fail(&chain.scope, time, failure);
                None
            }
        }
    }

    /// Enters `target` from `from` (`None` for `start`): an end, a join arrival, or the next key.
    fn enter(
        &mut self,
        scope: Scope,
        branch: Branch,
        from: Option<&NodeKey>,
        target: &str,
        time: usize,
    ) -> Option<Chain> {
        if let Some(end) = self.definition.end(target) {
            let from = from.cloned().unwrap_or_else(|| NodeKey::new(target, 1));
            let reached = ReachedEnd {
                end: end.name.clone(),
                kind: end.kind,
                from: from.clone(),
                promised: end.outcomes.clone(),
                reason: end.reason.clone(),
            };
            if end.kind == EndKind::Failure {
                let failed = Failed::End {
                    end: end.name.clone(),
                    from,
                    reason: end.reason.clone(),
                };
                self.push(&scope, Item::Failed(time, failed));
            }
            self.push(&scope, Item::End(reached));
            self.set_branch_end(&scope, BranchEnd::Ended { time });
            return None;
        }
        let joins = self
            .definition
            .node(target)
            .is_some_and(|node| node.join.is_some());
        if joins && !scope.is_empty() {
            let join = target.to_string();
            self.set_branch_end(&scope, BranchEnd::Arrived { join, time });
            return None;
        }
        Some(Chain {
            key: self.next_key(target, branch),
            scope,
            time,
        })
    }

    fn set_branch_end(&mut self, scope: &Scope, end: BranchEnd) {
        if let Some(&(fan, index)) = scope.last() {
            self.fans[fan].branches[index] = end;
        }
    }

    fn fan_out_items(&mut self, chain: &Chain, typed: &TypedResult, fan_out: &FanOut, time: usize) {
        let auto = fan_out.width == Some(Width::Auto);
        let width = match fan_out.width {
            Some(Width::Fixed(width)) => width,
            Some(Width::Auto) => fan_out.max_width.unwrap_or(self.limits.fan_out_width),
            None => self.limits.fan_out_width,
        } as usize;
        let count = if auto {
            // The width of an auto fan is chosen once and kept in the log; until then the fan
            // has no branches.
            let Some(chosen) = self.state.fan_widths.get(&chain.key) else {
                let max = fan_out.max_width.unwrap_or(self.limits.fan_out_width);
                let ask = WidthAsk {
                    fan: chain.key.clone(),
                    min: fan_out.min_width.unwrap_or(1),
                    max,
                    local: max.min(self.limits.fan_out_width),
                    spread: fan_out.spread,
                    work: fan_out.size.as_ref().map(|size| Work {
                        count: size_count(typed.get(size)),
                        per_branch: fan_out.min_per_branch.unwrap_or(1),
                    }),
                    over: fan_out.over.clone(),
                    sides: fan_out.beside.len() as u32,
                };
                self.push(&chain.scope, Item::Width(ask));
                return;
            };
            auto_fan_items(*chosen).len()
        } else {
            match typed.get(&fan_out.over) {
                Some(TypedValue::List(items)) => items.len(),
                _ => 0,
            }
        };
        if count > width {
            let detail = format!(
                "{count} items in '{}' are over the fan-out width of {width}",
                fan_out.over
            );
            let failure = Failure::new(
                FailureReason::BranchLimitExceeded,
                Some(chain.key.clone()),
                detail,
            );
            self.fail(&chain.scope, time, failure);
            return;
        }
        // Item branches first (0..count), then one branch per side node: a side key carries no
        // item and never counts toward the width.
        let mut targets = vec![fan_out.to.clone(); count];
        targets.extend(fan_out.beside.iter().cloned());
        self.spawn_fan(
            chain,
            targets,
            Some(fan_out.to.clone()),
            time,
            fan_out.spread,
        );
    }

    fn spawn_fan(
        &mut self,
        chain: &Chain,
        targets: Vec<String>,
        seed: Option<String>,
        time: usize,
        spread: bool,
    ) {
        let id = self.fans.len();
        self.fans.push(Fan {
            key: chain.key.clone(),
            scope: chain.scope.clone(),
            time,
            seed,
            branches: vec![BranchEnd::Open; targets.len()],
            resolved: false,
            spread,
            entries: vec![None; targets.len()],
        });
        for (index, target) in targets.iter().enumerate() {
            let mut scope = chain.scope.clone();
            scope.push((id, index));
            let branch = self.branch_of(id, index);
            if let Some(next) = self.enter(scope, branch, Some(&chain.key), target, time) {
                self.fans[id].entries[index] = Some(next.key.clone());
                self.queue.push_back(next);
            }
        }
    }

    /// The spreading fan-out instances to offer for placement ([`Plan::spreads`]), from the
    /// log alone: a fan already placed or kept is never offered again.
    fn spreads(&self, ready: &[NodeKey]) -> Vec<(NodeKey, Vec<NodeKey>)> {
        if !self.limits.place_spread {
            return Vec::new();
        }
        let mut spreads = Vec::new();
        for fan in &self.fans {
            if !fan.spread || fan.entries.is_empty() || self.state.fans_handled.contains(&fan.key) {
                continue;
            }
            let Some(keys) = fan
                .entries
                .iter()
                .cloned()
                .collect::<Option<Vec<NodeKey>>>()
            else {
                continue;
            };
            let untouched = keys.iter().all(|key| {
                ready.contains(key)
                    && !self.finishes.contains_key(key)
                    && !self.state.running.contains_key(key)
                    && !self.state.interrupted.contains_key(key)
            });
            if untouched {
                spreads.push((fan.key.clone(), keys));
            }
        }
        spreads
    }

    /// The branch of a fan's branch `index`.
    fn branch_of(&self, fan: usize, index: usize) -> Branch {
        let key = &self.fans[fan].key;
        let mut branch = key.branch.clone();
        branch.push((key.node.clone(), index as u32));
        branch
    }

    /// Decides a fan-out's join once its branches allow: true when it changed something.
    fn resolve(&mut self, id: usize) -> bool {
        if self.fans[id].branches.is_empty() {
            self.fans[id].resolved = true;
            self.resolve_empty(id);
            return true;
        }
        let first = self.fans[id]
            .branches
            .iter()
            .enumerate()
            .filter_map(|(index, end)| match end {
                BranchEnd::Arrived { join, time } => Some((*time, index, join.clone())),
                _ => None,
            })
            .min();
        let all_done = !self.fans[id].branches.iter().any(BranchEnd::is_open);
        let Some((time, winner, join)) = first else {
            // No branch joins: the fan is done when every branch has ended.
            self.fans[id].resolved = all_done;
            return false;
        };
        let wait = self
            .definition
            .node(&join)
            .and_then(|node| node.join.as_ref())
            .map_or(JoinWait::All, |join| join.wait);
        let merge = match wait {
            JoinWait::Any => {
                self.cancel_losers(id, winner, time, &join);
                vec![winner]
            }
            JoinWait::All if all_done => self.arrivals_at(id, &join),
            JoinWait::All => return false,
        };
        self.fans[id].resolved = true;
        self.continue_at_join(id, &join, merge);
        true
    }

    /// A per-item fan-out over an empty list continues at the join its branches would have
    /// reached, with nothing to merge; with no join to find, the fan-out node fails.
    fn resolve_empty(&mut self, id: usize) {
        let join = self.fans[id]
            .seed
            .as_deref()
            .and_then(|seed| static_join(self.definition, seed));
        match join {
            Some(join) => self.continue_at_join(id, &join, Vec::new()),
            None => {
                let fan = &self.fans[id];
                let failure = Failure::new(
                    FailureReason::NoRouteForResult,
                    Some(fan.key.clone()),
                    "the fan-out list is empty and its branches reach no join",
                );
                let (scope, time) = (fan.scope.clone(), fan.time);
                self.fail(&scope, time, failure);
            }
        }
    }

    fn arrivals_at(&self, id: usize, join: &str) -> Vec<usize> {
        self.fans[id]
            .branches
            .iter()
            .enumerate()
            .filter(|(_, end)| matches!(end, BranchEnd::Arrived { join: at, .. } if at == join))
            .map(|(index, _)| index)
            .collect()
    }

    /// A join `any` took `winner` at `time`: every other branch is cancelled, except one that
    /// had already ended or failed by then, which keeps what it recorded.
    fn cancel_losers(&mut self, id: usize, winner: usize, time: usize, join: &str) {
        for index in 0..self.fans[id].branches.len() {
            if index == winner {
                continue;
            }
            let settled_before = match &self.fans[id].branches[index] {
                BranchEnd::Ended { time: ended } => *ended < time,
                BranchEnd::Open => self
                    .failure_time(id, index)
                    .is_some_and(|failed| failed < time),
                BranchEnd::Arrived { .. } => false,
            };
            if !settled_before {
                self.cancelled.push(((id, index), join.to_string()));
            }
        }
    }

    fn failure_time(&self, id: usize, index: usize) -> Option<usize> {
        self.items
            .iter()
            .filter(|(scope, _)| scope.contains(&(id, index)))
            .filter_map(|(_, item)| match item {
                Item::Failed(time, _) => Some(*time),
                _ => None,
            })
            .min()
    }

    /// Merges the branches not yet merged; once all are, the join's key runs in the fan's branch.
    /// A merge that conflicted is recorded as a failed try of the join's key: the key is then
    /// walked (and fails) instead of asking for the merges again.
    fn continue_at_join(&mut self, id: usize, join: &str, merge: Vec<usize>) {
        let scope = self.fans[id].scope.clone();
        let key = self.next_key(join, self.fans[id].key.branch.clone());
        let conflicted = self.merge_conflicted(&key);
        let mut pending = false;
        let mut time = self.fans[id].time;
        for index in merge {
            if let BranchEnd::Arrived { time: arrived, .. } = &self.fans[id].branches[index] {
                time = time.max(*arrived);
            }
            let branch = self.branch_of(id, index);
            let uses = self
                .merge_uses
                .entry((join.to_string(), branch.clone()))
                .or_insert(0);
            *uses += 1;
            let needed = *uses;
            let merged = self
                .state
                .merged
                .iter()
                .filter(|merged| merged.join == join && merged.branch == branch)
                .count();
            if merged < needed && !conflicted {
                self.push(&scope, Item::Merge(join.to_string(), branch, key.clone()));
                pending = true;
            }
        }
        if !pending {
            self.queue.push_back(Chain { key, scope, time });
        }
    }

    /// Whether the last try of the join's `key` since its last retry step is a merge conflict.
    fn merge_conflicted(&self, key: &NodeKey) -> bool {
        let indices = self.finishes.get(key).map(Vec::as_slice).unwrap_or(&[]);
        let floor = self.state.retry_floors.get(key).copied().unwrap_or(0);
        let failures = indices
            .iter()
            .filter(|index| self.state.finished[**index].failure.is_some())
            .count();
        failures > floor
            && indices.last().is_some_and(|last| {
                self.state.finished[*last]
                    .failure
                    .as_ref()
                    .is_some_and(|failure| failure.reason == FailureReason::MergeConflict)
            })
    }

    fn finish(mut self) -> Plan {
        let cancelled: Vec<(usize, usize)> = self.cancelled.iter().map(|(pair, _)| *pair).collect();
        let mut plan = Plan {
            visited: std::mem::take(&mut self.visited),
            ..Plan::default()
        };
        let mut failed = Vec::new();
        for (scope, item) in std::mem::take(&mut self.items) {
            if scope.iter().any(|pair| cancelled.contains(pair)) {
                if let Item::Running(key) = item {
                    plan.cancelling.push(key);
                }
                continue;
            }
            match item {
                Item::Ready(key) => plan.ready.push(key),
                Item::Running(key) => plan.running.push(key),
                Item::OpenGate(key) => plan.gates_to_open.push(key),
                Item::Gated(key) => plan.open_gates.push(key),
                Item::Sleeping(key) => plan.sleeping.push(key),
                Item::Interrupted(key) => plan.interrupted.push(key),
                Item::Held(key, failure) => plan.held.push((key, failure)),
                Item::Width(ask) => plan.widths.push(ask),
                Item::Merge(join, branch, key) => plan.merges.push((join, branch, key)),
                Item::Failed(time, failure) => failed.push((time, failure)),
                Item::End(end) => plan.ends.push(end),
                Item::Delivered(outcomes) => {
                    for outcome in outcomes {
                        if !plan.delivered.contains(&outcome) {
                            plan.delivered.push(outcome);
                        }
                    }
                }
            }
        }
        failed.sort_by_key(|(time, _)| *time);
        plan.failed = failed.into_iter().map(|(_, failure)| failure).collect();
        for ((fan, index), join) in &self.cancelled {
            let key = &self.fans[*fan].key;
            let mut branch = key.branch.clone();
            branch.push((key.node.clone(), *index as u32));
            if plan
                .cancelling
                .iter()
                .any(|key| key.branch.starts_with(&branch))
            {
                plan.cancels.push((join.clone(), branch));
            }
        }
        plan.spreads = self.spreads(&plan.ready);
        plan
    }
}

/// The first route whose `when` all match (no `when` always matches), else the `default` route.
fn choose_route<'n>(node: &'n Node, typed: &TypedResult) -> Option<&'n Route> {
    node.routes
        .iter()
        .find(|route| {
            !route.default
                && route.when.iter().all(|condition| {
                    typed.get(&condition.field).and_then(TypedValue::as_str)
                        == Some(condition.value.as_str())
                })
        })
        .or_else(|| node.routes.iter().find(|route| route.default))
}

/// "<check>: <reason>" for a checks node's unrouted `no_verdict`: the checks it names as failing
/// (else the node), then its summary (else "no verdict").
fn describe_no_verdict(node: &Node, typed: &TypedResult) -> String {
    let failing: Vec<&str> = match typed.get("failing") {
        Some(TypedValue::List(items)) => items.iter().filter_map(TypedValue::as_str).collect(),
        _ => Vec::new(),
    };
    let check = if failing.is_empty() {
        node.name.clone()
    } else {
        failing.join(", ")
    };
    let reason = typed
        .get("summary")
        .and_then(TypedValue::as_str)
        .map(str::trim)
        .filter(|summary| !summary.is_empty())
        .unwrap_or("no verdict");
    format!("{check}: {reason}")
}

/// "no route for mode = 'planned'", naming the routed fields' values.
fn describe_unrouted(node: &Node, typed: &TypedResult) -> String {
    let mut fields: Vec<&str> = Vec::new();
    for route in &node.routes {
        for condition in &route.when {
            if !fields.contains(&condition.field.as_str()) {
                fields.push(&condition.field);
            }
        }
    }
    let values: Vec<String> = fields
        .iter()
        .map(
            |field| match typed.get(field).and_then(TypedValue::as_str) {
                Some(value) => format!("{field} = '{value}'"),
                None => format!("{field} absent"),
            },
        )
        .collect();
    if values.is_empty() {
        format!("'{}' has no route for its result", node.name)
    } else {
        format!("no route for {}", values.join(", "))
    }
}

/// The first node with `join` reachable from `from`, breadth first over route targets.
fn static_join(definition: &Definition, from: &str) -> Option<String> {
    let mut seen = BTreeSet::new();
    let mut queue = VecDeque::from([from.to_string()]);
    while let Some(name) = queue.pop_front() {
        if !seen.insert(name.clone()) {
            continue;
        }
        let Some(node) = definition.node(&name) else {
            continue;
        };
        if node.join.is_some() {
            return Some(name);
        }
        for route in &node.routes {
            match &route.to {
                Some(Target::One(target)) => queue.push_back(target.clone()),
                Some(Target::Many(targets)) => queue.extend(targets.iter().cloned()),
                None => {}
            }
            if let Some(fan_out) = &route.fan_out {
                queue.push_back(fan_out.to.clone());
            }
            if let Some(on_bound) = &route.on_bound {
                queue.push_back(on_bound.clone());
            }
        }
    }
    None
}

/// The items of an auto fan-out of width `width`: `{ shard = i, of = width }` for `i` in
/// `1..=width`, written under the fan's `over` name.
pub fn auto_fan_items(width: u32) -> Vec<TypedValue> {
    auto_fan_values(width)
        .into_iter()
        .map(TypedValue::Data)
        .collect()
}

/// [`auto_fan_items`] as the JSON values a placement carries.
pub fn auto_fan_values(width: u32) -> Vec<Value> {
    (1..=width)
        .map(|shard| serde_json::json!({ "shard": shard, "of": width }))
        .collect()
}

/// The count a sizing field gives: a list's length, a whole non-negative number itself.
fn size_count(value: Option<&TypedValue>) -> Option<u64> {
    match value? {
        TypedValue::List(items) => Some(items.len() as u64),
        TypedValue::Number(number)
            if number.is_finite() && *number >= 0.0 && number.fract() == 0.0 =>
        {
            Some(*number as u64)
        }
        _ => None,
    }
}
