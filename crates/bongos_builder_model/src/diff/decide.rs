use bongos_work_model::derive::{self, Shape};
use bongos_work_model::rules::{goal_locked, open_descendants};
use bongos_work_model::store::Task;
use bongos_work_model::{Kind, Status, TodoRole, TodoState};

use super::{
    Block, Differ, Fate, Key, NewTask, Op, Spot, new_todos, reconcile, same, same_opt,
    with_creation_roles,
};
use crate::grammar::kind_name;

impl<'a> Differ<'a> {
    pub(super) fn decide(&mut self, index: usize) {
        let entry = self.entries[index];
        let parent_holds = match entry.parent {
            Some(parent) => self.fates[parent].holds.clone(),
            None => Ok(()),
        };
        let fate = if entry.unknown {
            let id = entry.node.attributes.id.clone().unwrap_or_default();
            let reason = "no task under the root has this id".to_string();
            self.kept(id.clone(), entry.node.line, "not changed", reason.clone());
            Fate {
                spot: Spot::Absent,
                holds: Err(Block { id, reason }),
            }
        } else {
            match entry.task {
                None => self.decide_new(index, parent_holds),
                Some(task) => self.decide_existing(index, task, parent_holds),
            }
        };
        self.fates.push(fate);
    }

    pub(super) fn decide_new(&mut self, index: usize, parent_holds: Result<(), Block>) -> Fate {
        let entry = self.entries[index];
        let node = entry.node;
        let not_created = format!("'{}' not created", node.label);
        if let Err(block) = parent_holds {
            self.kept(
                block.id.clone(),
                node.line,
                not_created,
                block.reason.clone(),
            );
            return Fate {
                spot: Spot::Absent,
                holds: Err(block),
            };
        }
        if node.attributes.drop {
            let id = self.anchor_id(index);
            self.kept(
                id.clone(),
                node.line,
                not_created,
                "a new task cannot be dropped",
            );
            return Fate {
                spot: Spot::Absent,
                holds: Err(Block {
                    id,
                    reason: format!("'{}' is not created", node.label),
                }),
            };
        }
        let Some(parent) = entry.parent else {
            // Only the root has no parent, and the root always names a task.
            return Fate {
                spot: Spot::Absent,
                holds: Err(Block {
                    id: self.anchor_id(index),
                    reason: "no parent".to_string(),
                }),
            };
        };
        let group = !node.children.is_empty();
        let task = match self.keepers.remove(&index) {
            Some(plan) => NewTask {
                goal: node.goal.clone(),
                kind: plan.kind,
                checks: plan.checks,
                todos: plan.todos,
                planned_result: plan.planned_result,
            },
            None => {
                let kind = node.attributes.kind.unwrap_or(Kind::PrShip);
                NewTask {
                    goal: node.goal.clone(),
                    kind,
                    checks: node.attributes.checks.clone().unwrap_or_default(),
                    todos: if group {
                        Vec::new()
                    } else {
                        new_todos(&node.todos, kind)
                    },
                    planned_result: if group {
                        None
                    } else {
                        node.results.first().map(|result| result.value.clone())
                    },
                }
            }
        };
        if !group {
            self.final_todos
                .insert(Key::New(node.line), task.todos.clone());
        }
        self.ops.push(Op::Create {
            line: node.line,
            parent: self.task_ref(parent),
            label: node.label.clone(),
            task,
        });
        Fate {
            spot: Spot::Here,
            holds: Ok(()),
        }
    }

    pub(super) fn decide_existing(
        &mut self,
        index: usize,
        task: &'a Task,
        parent_holds: Result<(), Block>,
    ) -> Fate {
        let entry = self.entries[index];
        let node = entry.node;
        let line = node.line;
        let (Some(file), Some(id)) = (&task.file, task.id()) else {
            return Fate {
                spot: Spot::Absent,
                holds: Err(Block {
                    id: self.anchor_id(index),
                    reason: format!("'{}' has no task file", task.slug),
                }),
            };
        };
        let Some(info) = self.infos.get(id).copied() else {
            return Fate {
                spot: Spot::Absent,
                holds: Err(Block {
                    id: id.to_string(),
                    reason: "not in the tree".to_string(),
                }),
            };
        };
        let wants_move = self.wants_move.contains(id);
        let new_parent_name = entry
            .parent
            .map(|parent| self.task_ref(parent).name().to_string())
            .unwrap_or_default();

        if let Some(word) = info.closed {
            self.closed_asks(index, task, word, wants_move, &new_parent_name);
            return Fate {
                spot: Spot::Closed,
                holds: Err(Block {
                    id: id.to_string(),
                    reason: format!("'{}' is {word}", task.slug),
                }),
            };
        }

        if let Some(dropped) = self.dropped_ancestor(info) {
            let reason = format!("'{}' is dropped", dropped.slug);
            if wants_move {
                self.kept(
                    id,
                    line,
                    format!("not moved under '{new_parent_name}'"),
                    reason.clone(),
                );
            }
            return Fate {
                spot: Spot::Dropped,
                holds: Err(Block {
                    id: id.to_string(),
                    reason,
                }),
            };
        }

        if node.attributes.drop {
            match self.live_reason(task) {
                None if self.cancelled.contains(id) => {
                    // A task under a done or cancelled one is never written (D6).
                    let with = open_descendants(task, self.tree)
                        .into_iter()
                        .filter_map(Task::id)
                        .filter(|id| self.infos.get(id).is_some_and(|info| info.closed.is_none()))
                        .map(str::to_string)
                        .collect();
                    self.ops.push(Op::Cancel {
                        line,
                        id: id.to_string(),
                        with,
                    });
                    return Fate {
                        spot: Spot::Dropped,
                        holds: Err(Block {
                            id: id.to_string(),
                            reason: format!("'{}' is dropped", task.slug),
                        }),
                    };
                }
                None => {}
                Some(reason) => self.kept(id, line, "not removed", reason),
            }
        }

        let mut spot = Spot::Here;
        if wants_move && let Some(parent) = entry.parent {
            match self.move_refusal(index, task, info, &parent_holds) {
                None => {
                    let unlinked = self
                        .linked_siblings(task, info)
                        .into_iter()
                        .filter_map(Task::id)
                        .map(str::to_string)
                        .collect();
                    self.ops.push(Op::Move {
                        line,
                        id: id.to_string(),
                        new_parent: self.task_ref(parent),
                        unlinked,
                    });
                    self.moved.insert(id);
                }
                Some(reason) => {
                    self.kept(
                        id,
                        line,
                        format!("not moved under '{new_parent_name}'"),
                        reason,
                    );
                    spot = Spot::Stayed;
                }
            }
        }

        if !same(&node.goal, &file.goal) {
            // A task linked to Linear takes its title from there: the rename is shown, not done.
            match goal_locked(file) {
                None => self.ops.push(Op::Rename {
                    line,
                    id: id.to_string(),
                    from: file.goal.clone(),
                    to: node.goal.clone(),
                }),
                Some(reason) => self.kept(id, line, "not renamed", reason),
            }
        }

        if let Some(kind) = node.attributes.kind
            && kind != file.kind
        {
            match self.live_reason(task) {
                None => self.ops.push(Op::SetKind {
                    line,
                    id: id.to_string(),
                    from: file.kind,
                    kind,
                }),
                Some(reason) => self.kept(
                    id,
                    line,
                    format!("kind not changed to {}", kind_name(kind)),
                    reason,
                ),
            }
        }

        if index == 0 {
            self.plan_todo = file.todos.iter().position(|todo| {
                todo.role == Some(TodoRole::Plans) && todo.state == TodoState::Open
            });
        }
        let plan = if index == 0 { self.plan_todo } else { None };

        let disk_group = derive::shape(task, self.tree) == Shape::Group;
        let mut holds = Ok(());
        let mut plan_keeper = None;
        if !node.children.is_empty() {
            if !disk_group {
                holds = self.split(index, task, plan);
                if let Some(&keeper) = self.keeper_of.get(&index) {
                    plan_keeper = Some(self.task_ref(keeper));
                }
            }
        } else if disk_group {
            if let Some(first) = node
                .results
                .first()
                .map(|result| result.line)
                .or_else(|| node.todos.first().map(|todo| todo.line))
            {
                self.kept(
                    id,
                    first,
                    "todos and result not set",
                    "a group has no todos or result",
                );
            }
        } else {
            // A line with no `result` keeps the planned result on disk, as one with no todos keeps
            // the todos: a terse rename must not clear it.
            if let Some(result) = node.results.first()
                && !same_opt(Some(result.value.as_str()), file.planned_result.as_deref())
            {
                self.ops.push(Op::SetPlannedResult {
                    line: result.line,
                    id: id.to_string(),
                    text: Some(result.value.clone()),
                });
            }
            let todos = if node.todos.is_empty() {
                file.todos.clone()
            } else {
                let frozen = self.frozen(task, plan);
                // The creation rule of D3 also reads lines written without roles here, so a
                // proposal applied once diffs to nothing when applied again.
                let kind = node.attributes.kind.unwrap_or(file.kind);
                let lines = with_creation_roles(&node.todos, kind, &file.todos);
                let reconciled = reconcile(&file.todos, &frozen, &lines, line);
                for (kept_line, what, reason) in reconciled.kept {
                    self.kept(id, kept_line, what, reason);
                }
                if !reconciled.ops.is_empty() {
                    self.ops.push(Op::Todos {
                        line: node.todos.first().map_or(line, |todo| todo.line),
                        id: id.to_string(),
                        ops: reconciled.ops,
                        todos: reconciled.todos.clone(),
                    });
                }
                reconciled.todos
            };
            self.final_todos
                .insert(Key::Existing(id.to_string()), todos);
        }

        if let Some(plan) = plan
            && holds.is_ok()
            && let Some(todo) = file.todos.get(plan)
        {
            self.ops.push(Op::PlanDone {
                line,
                id: id.to_string(),
                todo: todo.name.clone(),
                keeper: plan_keeper,
            });
        }

        Fate { spot, holds }
    }

    /// The asks of a proposal line on a done or cancelled task, each kept with the word. A task
    /// printed as one line (no result, todo, edge or child lines) asks nothing of its body.
    pub(super) fn closed_asks(
        &mut self,
        index: usize,
        task: &Task,
        word: &'static str,
        wants_move: bool,
        new_parent: &str,
    ) {
        let node = self.entries[index].node;
        let (Some(file), Some(id)) = (&task.file, task.id()) else {
            return;
        };
        let line = node.line;
        if wants_move {
            self.kept(id, line, format!("not moved under '{new_parent}'"), word);
        }
        if node.attributes.drop && file.status != Status::Cancelled {
            self.kept(id, line, "not removed", word);
        }
        if !same(&node.goal, &file.goal) {
            self.kept(id, line, format!("not renamed to '{}'", node.goal), word);
        }
        if let Some(kind) = node.attributes.kind
            && kind != file.kind
        {
            self.kept(
                id,
                line,
                format!("kind not changed to {}", kind_name(kind)),
                word,
            );
        }
        let collapsed = node.todos.is_empty()
            && node.results.is_empty()
            && node.edges.is_empty()
            && node.children.is_empty();
        if collapsed {
            return;
        }
        let leaf = derive::shape(task, self.tree) == Shape::Leaf;
        if leaf && !node.children.is_empty() {
            self.kept(id, line, "not split", word);
        }
        // A body part with no lines asks nothing: it may have been left out for brevity.
        if leaf && node.children.is_empty() {
            let proposed = node.results.first().map(|result| result.value.as_str());
            if proposed.is_some() && !same_opt(proposed, file.planned_result.as_deref()) {
                let at = node.results.first().map_or(line, |result| result.line);
                self.kept(id, at, "result not changed", word);
            }
            let same_todos = node.todos.len() == file.todos.len()
                && node.todos.iter().zip(&file.todos).all(|(line, todo)| {
                    same(&line.name, &todo.name)
                        && line.role == todo.role
                        && same_opt(line.workflow.as_deref(), todo.workflow.as_deref())
                });
            if !node.todos.is_empty() && !same_todos {
                let at = node.todos.first().map_or(line, |todo| todo.line);
                self.kept(id, at, "todos not changed", word);
            }
        }
        if index != 0 && !self.edges_as_on_disk(index, task) {
            let at = node.edges.first().map_or(line, |edge| edge.line);
            self.kept(id, at, "edges not changed", word);
        }
    }
}
