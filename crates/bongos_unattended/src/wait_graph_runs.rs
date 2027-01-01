//! The wait graph's source of run facts: what each live run of a project waits on (a gate, a
//! held question, a stop-list entry, a halt, a prerequisite, a pool). Everything is behind
//! `wait_graph.enabled`: with it off nothing is registered, collected or poked.
//!
//! [`facts_of`] is pure (plain [`RunWaits`] in, [`Facts`] out); [`RunsSource`] is the gpui glue.

use std::rc::Rc;
use std::sync::Arc;

use anyhow::Result;
use bongos_pools_model::{HostRef, RequestId};
use bongos_unattended_model::prereq::{Arrival, PrereqWaitInfo};
use bongos_wait_graph::{EdgeSource, WaitGraph, WaitGraphSettings};
use bongos_wait_graph_model::{
    Edge, EdgeKind, Facts, GraphSnapshot, ItemRef, Mode, Target, WaitArrival,
};
use bongos_workflow::WorkflowEngine;
use bongos_workflow_model::hold::{WaitLists, wait_lists_by};
use bongos_workflow_model::{CannotArrive, RunState};
use gpui::{App, Task};
use settings::{Settings as _, SettingsStore};

use crate::prereq_waits::{
    ArrivalClassifier, ArrivalClassifiers, PrereqSources as _, SystemPrereqSources,
};

/// One open prerequisite wait of a run.
#[derive(Debug, Clone, PartialEq)]
pub struct PrereqInput {
    pub target: String,
    /// Whether the target resolves to a task.
    pub known: bool,
    /// What the run's record holds as the wait's `CannotArrive`.
    pub cannot: Option<CannotArrive>,
}

/// The hold part of a run's waits (gates, questions, stops, halts and prerequisite targets),
/// gathered from the run's holds.
pub fn wait_lists(state: &RunState) -> WaitLists {
    wait_lists_by(state)
}

/// What one run waits on, as plain data.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RunWaits {
    pub run: String,
    pub label: String,
    /// Names of the open gates.
    pub gates: Vec<String>,
    /// Keys of the held questions.
    pub questions: Vec<String>,
    /// Ids of the stop-list entries.
    pub stops: Vec<String>,
    pub judge_halt: bool,
    pub halted: bool,
    pub prereqs: Vec<PrereqInput>,
    pub pool_requests: Vec<(HostRef, RequestId)>,
}

fn person(run: &str, what: String, kind: EdgeKind, why: String) -> Edge {
    Edge {
        from: ItemRef::Run(run.to_string()),
        to: Target::Person { what },
        kind,
        mode: Mode::All,
        why,
    }
}

/// The facts of `runs`.
pub fn facts_of(runs: &[RunWaits]) -> Facts {
    let mut facts = Facts::default();
    for waits in runs {
        let run = &waits.run;
        let from = ItemRef::Run(run.clone());
        facts.items.push((from.clone(), waits.label.clone()));
        for gate in &waits.gates {
            let what = format!("waits at gate {gate}");
            facts
                .edges
                .push(person(run, what.clone(), EdgeKind::Gate, what));
        }
        for key in &waits.questions {
            let what = format!("answer the question at {key}");
            facts
                .edges
                .push(person(run, what.clone(), EdgeKind::Question, what));
        }
        for stop in &waits.stops {
            let what = format!("stopped on {stop}");
            facts
                .edges
                .push(person(run, what.clone(), EdgeKind::Stop, what));
        }
        if waits.judge_halt {
            let what = "judge halted the run".to_string();
            facts
                .edges
                .push(person(run, what.clone(), EdgeKind::Stop, what));
        } else if waits.halted {
            let what = "the run is halted".to_string();
            facts
                .edges
                .push(person(run, what.clone(), EdgeKind::Stop, what));
        }
        for prereq in &waits.prereqs {
            let why = format!("waits on the prerequisite {}", prereq.target);
            let to = if !prereq.known {
                Target::Never {
                    reason: format!("{} is not in the work tree", prereq.target),
                }
            } else {
                match &prereq.cannot {
                    // The graph's own past verdict, latched by the prerequisite settle: not a
                    // fact about the target.
                    Some(CannotArrive::Other { .. }) | None => {
                        Target::Item(ItemRef::Task(prereq.target.clone()))
                    }
                    Some(cannot) => Target::Never {
                        reason: cannot.reason(&prereq.target),
                    },
                }
            };
            facts.edges.push(Edge {
                from: from.clone(),
                to,
                kind: EdgeKind::Prerequisite,
                mode: Mode::All,
                why,
            });
        }
        for (host, id) in &waits.pool_requests {
            facts.edges.push(Edge {
                from: from.clone(),
                to: Target::Item(ItemRef::PoolRequest {
                    host: *host,
                    id: *id,
                }),
                kind: EdgeKind::Pool,
                mode: Mode::All,
                why: "waits in a pool".to_string(),
            });
        }
    }
    facts
}

/// What the graph says of one prerequisite edge (`Run -> Task(target)`): the target's arrival and
/// the chain through it, as text of item labels and link kinds only (no age, no time), so the
/// same graph always gives the same text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EdgeVerdict {
    pub arrival: WaitArrival,
    pub chain: String,
}

/// The verdict of `snapshot` on the prerequisite edge to `target`; `None` when it has no entry.
pub fn edge_verdict(snapshot: &GraphSnapshot, target: &str) -> Option<EdgeVerdict> {
    item_verdict(snapshot, &ItemRef::Task(target.to_string()))
}

/// The verdict of `snapshot` on `item` (a run at a gate, a lane, ...); `None` when it has no
/// entry.
pub fn item_verdict(snapshot: &GraphSnapshot, item: &ItemRef) -> Option<EdgeVerdict> {
    let classified = snapshot.get(item)?;
    Some(EdgeVerdict {
        arrival: classified.arrival.clone(),
        chain: classified.chain.text(),
    })
}

impl EdgeVerdict {
    /// How the prerequisite wait stands: only a graph `CannotArrive` is one 53 does not know
    /// (`Other`, carrying the chain); anything else leaves the wait waiting.
    pub fn arrival(&self) -> Arrival {
        match self.arrival {
            WaitArrival::CannotArrive { .. } => Arrival::CannotArrive(CannotArrive::Other {
                text: self.chain.clone(),
            }),
            WaitArrival::WillArrive { .. } | WaitArrival::NeedsYou { .. } => Arrival::WillWait,
        }
    }

    /// The arrival as the Waits tab shows it.
    pub fn arrival_text(&self) -> String {
        match &self.arrival {
            WaitArrival::WillArrive { next } => format!("will arrive: next {next}"),
            WaitArrival::NeedsYou { who, what } if who.is_empty() => format!("needs you: {what}"),
            WaitArrival::NeedsYou { who, what } => format!("needs you: {what} for {who}"),
            WaitArrival::CannotArrive { reason } => format!("cannot arrive: {reason}"),
        }
    }
}

/// Where the classifier finds the snapshot of the project a run belongs to.
pub type SnapshotOf = Rc<dyn Fn(&str, &App) -> Option<Arc<GraphSnapshot>>>;

/// 53's arrival classifier over the graph: it classifies the one prerequisite edge of a wait,
/// never the run's worst value. `None` with the graph off or no entry, so 53's own `resolve`
/// decides as it does today.
pub struct GraphClassifier {
    snapshot_of: SnapshotOf,
}

impl GraphClassifier {
    pub fn new(snapshot_of: SnapshotOf) -> Self {
        Self { snapshot_of }
    }

    /// Over the wait graph of this process (`None` while it is off).
    pub fn system() -> Self {
        Self::new(Rc::new(|run, cx| {
            let project = cx.try_global::<WorkflowEngine>()?.run_project_id(run)?;
            WaitGraph::snapshot(&project, cx)
        }))
    }
}

impl ArrivalClassifier for GraphClassifier {
    fn classify(&self, wait: &PrereqWaitInfo, cx: &App) -> Option<Arrival> {
        let snapshot = (self.snapshot_of)(&wait.run, cx)?;
        edge_verdict(&snapshot, &wait.target).map(|verdict| verdict.arrival())
    }
}

/// Whether `wait_graph.enabled` is on.
pub fn enabled(cx: &App) -> bool {
    cx.has_global::<SettingsStore>() && WaitGraphSettings::get_global(cx).enabled
}

/// Pokes the wait graph about `project`, only with the setting on.
pub fn poke(project: &str, cx: &mut App) {
    if enabled(cx) {
        WaitGraph::poke(project, cx);
    }
}

/// The wait graph's source of run facts, over this process's engine.
pub struct RunsSource;

impl EdgeSource for RunsSource {
    fn name(&self) -> String {
        "runs".to_string()
    }

    fn collect(&self, project: &str, cx: &mut App) -> Task<Result<Facts>> {
        if !enabled(cx) {
            return Task::ready(Ok(Facts::default()));
        }
        let tree = SystemPrereqSources.tree(cx);
        let jobs = bongos_pools::job_pools(cx);
        let runs: Vec<RunWaits> = SystemPrereqSources
            .runs(project, cx)
            .into_iter()
            .map(|facts| {
                let state = &facts.state;
                let label = if facts.task.is_empty() {
                    format!("run {}", facts.run)
                } else {
                    format!("run {} ({})", facts.run, facts.task)
                };
                let lists = wait_lists(state);
                RunWaits {
                    label,
                    gates: lists.gates,
                    questions: lists.questions,
                    stops: lists.stops,
                    judge_halt: lists.judge_halt,
                    halted: lists.halted,
                    prereqs: lists
                        .prereqs
                        .into_iter()
                        .map(|wait| PrereqInput {
                            known: tree
                                .as_ref()
                                .is_none_or(|tree| tree.task_by_id(&wait.target).is_some()),
                            target: wait.target,
                            cannot: wait.cannot,
                        })
                        .collect(),
                    pool_requests: jobs
                        .as_ref()
                        .map(|jobs| jobs.pending_requests(&facts.run))
                        .unwrap_or_default(),
                    run: facts.run,
                }
            })
            .collect();
        Task::ready(Ok(facts_of(&runs)))
    }
}

/// Registers the run source once the setting is on and the wait graph is installed;
/// `registered` remembers that it did.
pub(crate) fn sync(registered: &mut bool, cx: &mut App) {
    if *registered || !enabled(cx) || cx.try_global::<WaitGraph>().is_none() {
        return;
    }
    *registered = true;
    WaitGraph::register_source(Rc::new(RunsSource), cx);
    ArrivalClassifiers::register(Rc::new(GraphClassifier::system()), cx);
    if let Some(subscription) = WaitGraph::observe(cx, published) {
        subscription.detach();
    }
}

/// A publish of the graph: the prerequisite waits of every project this process runs the timers
/// of are put to the classifier again (without poking the graph, which would publish again), and
/// the ledger rows and waiting rows of those runs are rebuilt, so a broken cycle reads will
/// arrive there too. One call per publish, on the foreground thread.
fn published(cx: &mut App) {
    if !enabled(cx) {
        return;
    }
    let (Some(waits), Some(participant)) = (
        crate::prereq_waits::prereq_waits(cx),
        crate::participant(cx),
    ) else {
        return;
    };
    for project in participant.running_projects() {
        waits.reevaluate_published(&project, cx).detach();
        crate::ledger::rebuild_parked_runs(&project, cx);
    }
}
