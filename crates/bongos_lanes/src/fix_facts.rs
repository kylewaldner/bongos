//! The facts about tasks that the links of queue items read, taken from a pick graph, and the
//! holds a plan puts on tasks as wait reasons.

use std::collections::BTreeMap;

use bongos_lanes_model::{PickGraph, TaskId, WaitReason};
use bongos_pools_model::links::TaskFacts;
use bongos_pools_model::{FixPlan, Item};

/// Task facts read from a pick graph.
pub struct GraphFacts<'a> {
    graph: &'a PickGraph,
}

impl<'a> GraphFacts<'a> {
    pub fn new(graph: &'a PickGraph) -> Self {
        Self { graph }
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
            t.started || t.active_run.is_some() || t.is_finished()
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
}

/// What the links of `items` say about every item and task of `graph`.
pub fn queue_plan(graph: &PickGraph, items: &[Item]) -> FixPlan {
    bongos_pools_model::links::plan(items, &GraphFacts::new(graph))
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
