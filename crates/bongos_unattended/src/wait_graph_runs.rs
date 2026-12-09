//! The wait graph's source of run facts: what each live run of a project waits on (a gate, a
//! held question, a stop-list entry, a halt, a prerequisite, a pool). Everything is behind
//! `wait_graph.enabled`: with it off nothing is registered, collected or poked.
//!
//! [`facts_of`] is pure (plain [`RunWaits`] in, [`Facts`] out); [`RunsSource`] is the gpui glue.

use std::rc::Rc;

use anyhow::Result;
use bongos_pools_model::{HostRef, RequestId};
use bongos_wait_graph::{EdgeSource, WaitGraph, WaitGraphSettings};
use bongos_wait_graph_model::{Edge, EdgeKind, Facts, ItemRef, Mode, Target};
use bongos_workflow_model::CannotArrive;
use gpui::{App, Task};
use settings::{Settings as _, SettingsStore};

use crate::prereq_waits::{PrereqSources as _, SystemPrereqSources};

/// One open prerequisite wait of a run.
#[derive(Debug, Clone, PartialEq)]
pub struct PrereqInput {
    pub target: String,
    /// Whether the target resolves to a task.
    pub known: bool,
    /// What the run's record holds as the wait's `CannotArrive`.
    pub cannot: Option<CannotArrive>,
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
                RunWaits {
                    label,
                    gates: state.open_gates.keys().map(ToString::to_string).collect(),
                    questions: state.questions.keys().map(ToString::to_string).collect(),
                    stops: state.blocked.values().map(|stop| stop.id.clone()).collect(),
                    judge_halt: state.judge_halt().is_some(),
                    halted: state.halted,
                    prereqs: state
                        .prereq_waits
                        .iter()
                        .map(|(key, wait)| PrereqInput {
                            target: wait.target.clone(),
                            known: tree
                                .as_ref()
                                .is_none_or(|tree| tree.task_by_id(&wait.target).is_some()),
                            cannot: state.prereq_cannot_arrive.get(key).cloned(),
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
}
