//! The facts about tasks that the links of queue items read, taken from a pick graph, and the
//! holds a plan puts on tasks as wait reasons.

use std::collections::{BTreeMap, BTreeSet};

use bongos_lanes_model::{PickGraph, Shape, TaskId, WaitReason};
use bongos_pools_model::links::{GroupInFlight, TaskFacts};
use bongos_pools_model::{FixPlan, Item};

/// Task facts read from a pick graph.
pub struct GraphFacts<'a> {
    graph: &'a PickGraph,
    /// Leaves whose run is parked, besides those the graph marks parked.
    parked: BTreeSet<TaskId>,
    /// Tasks a lane of another engine owns now (a claim with a lane on the remote), which the
    /// graph of this engine does not see moving: a hosted job's leaf, say.
    moving: BTreeSet<TaskId>,
}

impl<'a> GraphFacts<'a> {
    pub fn new(graph: &'a PickGraph) -> Self {
        Self {
            graph,
            parked: BTreeSet::new(),
            moving: BTreeSet::new(),
        }
    }

    /// The same facts with `moving` counted as started: tasks owned by a lane elsewhere.
    pub fn with_moving(mut self, moving: BTreeSet<TaskId>) -> Self {
        self.moving = moving;
        self
    }

    /// The same facts with `parked` counted as parked leaves (a halted claim, say).
    pub fn with_parked(mut self, parked: BTreeSet<TaskId>) -> Self {
        self.parked = parked;
        self
    }

    fn leaf_parked(&self, leaf: &bongos_lanes_model::PickTask) -> bool {
        leaf.parked || self.parked.contains(&leaf.id)
    }
}

impl TaskFacts for GraphFacts<'_> {
    fn exists(&self, task: &str) -> bool {
        self.graph.task(&TaskId::new(task)).is_some()
    }

    fn done(&self, task: &str) -> bool {
        self.graph
            .task(&TaskId::new(task))
            .is_some_and(|task| task.is_finished())
    }

    fn started(&self, task: &str) -> bool {
        let id = TaskId::new(task);
        let Some(found) = self.graph.task(&id) else {
            return false;
        };
        let moved = |t: &bongos_lanes_model::PickTask| {
            t.started || t.active_run.is_some() || t.is_finished() || self.moving.contains(&t.id)
        };
        moved(found) || self.graph.leaves_under(&id).into_iter().any(moved)
    }

    fn name(&self, task: &str) -> Option<String> {
        let found = self.graph.task(&TaskId::new(task))?;
        if found.name.is_empty() {
            Some(task.to_string())
        } else {
            Some(found.name.clone())
        }
    }

    fn waits_on(&self, task: &str) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for id in self.graph.path(&TaskId::new(task)) {
            let Some(found) = self.graph.task(&id) else {
                continue;
            };
            for edge in found.edges.iter().chain(&found.depends_on) {
                let target = edge.target.to_string();
                if !out.contains(&target) {
                    out.push(target);
                }
            }
        }
        out
    }

    fn leaves(&self, task: &str) -> Vec<String> {
        self.graph
            .leaves_under(&TaskId::new(task))
            .into_iter()
            .map(|leaf| leaf.id.to_string())
            .collect()
    }

    /// The highest started, unfinished group of each branch, in walk order. The files each
    /// changed are not known here, so `changed` is `None` and paths are never matched.
    fn groups_in_flight(&self) -> Vec<GroupInFlight> {
        let mut out: Vec<GroupInFlight> = Vec::new();
        for group in self.graph.walk().filter(|task| task.shape != Shape::Leaf) {
            if group.is_finished() || !self.started(&group.id.to_string()) {
                continue;
            }
            let above = self.graph.path(&group.id);
            if out
                .iter()
                .any(|seen| above.iter().any(|id| id.to_string() == seen.task))
            {
                continue;
            }
            let open: Vec<_> = self
                .graph
                .leaves_under(&group.id)
                .into_iter()
                .filter(|leaf| !leaf.is_finished())
                .collect();
            out.push(GroupInFlight {
                task: group.id.to_string(),
                name: if group.name.is_empty() {
                    group.id.to_string()
                } else {
                    group.name.clone()
                },
                areas: self.graph.subtree_areas(&group.id),
                changed: None,
                parked: open.iter().all(|leaf| self.leaf_parked(leaf)),
            });
        }
        out
    }
}

/// What the links of `items` say about every item and task of `graph`.
pub fn queue_plan(graph: &PickGraph, items: &[Item]) -> FixPlan {
    queue_plan_parked(graph, items, BTreeSet::new())
}

/// [`queue_plan`] with `parked` leaves counted as parked besides those the graph marks.
pub fn queue_plan_parked(graph: &PickGraph, items: &[Item], parked: BTreeSet<TaskId>) -> FixPlan {
    queue_plan_claimed(graph, items, parked, BTreeSet::new())
}

/// [`queue_plan_parked`] with `moving` tasks (owned by a lane elsewhere) counted as started.
pub fn queue_plan_claimed(
    graph: &PickGraph,
    items: &[Item],
    parked: BTreeSet<TaskId>,
    moving: BTreeSet<TaskId>,
) -> FixPlan {
    bongos_pools_model::links::plan(
        items,
        &GraphFacts::new(graph)
            .with_parked(parked)
            .with_moving(moving),
    )
}

/// The wait reason of each task a live fix holds: the first fix, but an exhausted one is
/// preferred over an earlier fix that is not.
pub fn fix_holds(plan: &FixPlan) -> BTreeMap<TaskId, WaitReason> {
    plan.holds
        .iter()
        .filter_map(|(task, holds)| {
            let hold = holds
                .iter()
                .find(|hold| hold.exhausted)
                .or_else(|| holds.first())?;
            Some((
                TaskId::new(task.as_str()),
                WaitReason::Fix {
                    fix: hold.name.clone(),
                    exhausted: hold.exhausted,
                },
            ))
        })
        .collect()
}
