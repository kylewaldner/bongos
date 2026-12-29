use bongos_work_model::TodoRole;
use bongos_work_model::commands::default_todos;
use bongos_work_model::rules::{Place, check_split};
use bongos_work_model::store::Task;

use super::{
    Block, Differ, Keeper, KeeperPlan, KeeperSource, Op, reconcile, same, split_work,
    with_creation_roles,
};

impl<'a> Differ<'a> {
    /// An existing leaf whose line has children (D8). Returns whether children can be placed
    /// under it.
    pub(super) fn split(
        &mut self,
        index: usize,
        task: &'a Task,
        plan: Option<usize>,
    ) -> Result<(), Block> {
        let node = self.entries[index].node;
        let line = node.line;
        let (Some(file), Some(id)) = (&task.file, task.id()) else {
            return Ok(());
        };
        let refuse = |reason: String| Block {
            id: id.to_string(),
            reason,
        };
        if let Ok(place) = Place::locate(self.tree, id)
            && let Err(message) = check_split(&place, self.tree)
        {
            self.kept(id, line, "not split", message.clone());
            return Err(refuse(message));
        }
        let frozen = self.frozen(task, plan);
        let has_work = file.worktree.is_some()
            || file.branch.is_some()
            || file.result.is_some()
            || file
                .todos
                .iter()
                .zip(&frozen)
                .any(|(todo, reason)| reason.is_some() && todo.role != Some(TodoRole::Plans));
        let new_children: Vec<usize> = self
            .children_of(index)
            .filter(|&child| {
                let entry = &self.entries[child];
                entry.task.is_none() && !entry.unknown && !entry.node.attributes.drop
            })
            .collect();
        let work = split_work(task);

        if !has_work {
            let fresh = new_children
                .iter()
                .map(|&child| self.task_ref(child))
                .collect();
            self.ops.push(Op::Split {
                line,
                id: id.to_string(),
                keeper: None,
                fresh,
                work,
                todo_ops: Vec::new(),
            });
            return Ok(());
        }
        let running = if self.live.chats.contains(id) {
            Some("has a running chat; close it first")
        } else if self.live.runs.contains(id) {
            Some("has a running run; close it first")
        } else if self.live.running.contains(id) {
            Some("has running work; close it first")
        } else {
            None
        };
        if let Some(reason) = running {
            self.kept(id, line, "not split", reason);
            return Err(refuse(reason.to_string()));
        }
        let leaves: Vec<usize> = new_children
            .iter()
            .copied()
            .filter(|&child| self.entries[child].node.children.is_empty())
            .collect();
        if leaves.is_empty() {
            let reason = "its work moves into a new leaf child; add one without an id".to_string();
            self.kept(id, line, "not split", reason.clone());
            return Err(refuse(reason));
        }

        let (keeper, source) = self.choose_keeper(id, file, &leaves);
        let keeper_node = self.entries[keeper].node;
        let kind = keeper_node.attributes.kind.unwrap_or(file.kind);
        let (todos, todo_ops) = if keeper_node.todos.is_empty() {
            (file.todos.clone(), Vec::new())
        } else {
            let lines = with_creation_roles(&keeper_node.todos, kind, &file.todos);
            let reconciled = reconcile(&file.todos, &frozen, &lines, keeper_node.line);
            for (kept_line, what, reason) in reconciled.kept {
                self.kept(id, kept_line, what, reason);
            }
            (reconciled.todos, reconciled.ops)
        };
        self.keepers.insert(
            keeper,
            KeeperPlan {
                todos,
                kind,
                checks: keeper_node.attributes.checks.clone().unwrap_or_default(),
                planned_result: keeper_node
                    .results
                    .first()
                    .map(|result| result.value.clone())
                    .or_else(|| file.planned_result.clone()),
            },
        );
        self.keeper_of.insert(index, keeper);
        let fresh = new_children
            .iter()
            .filter(|&&child| child != keeper)
            .map(|&child| self.task_ref(child))
            .collect();
        self.ops.push(Op::Split {
            line,
            id: id.to_string(),
            keeper: Some(Keeper {
                line: keeper_node.line,
                label: keeper_node.label.clone(),
                source,
            }),
            fresh,
            work,
            todo_ops,
        });
        Ok(())
    }

    /// D8: the child marked `keeps work`; else the user's choice; else the first child whose todos
    /// include one named like the leaf's `produces-branch` todo; else the first new child.
    pub(super) fn choose_keeper(
        &self,
        id: &str,
        file: &bongos_work_model::TaskFile,
        new_children: &[usize],
    ) -> (usize, KeeperSource) {
        let node = |child: usize| self.entries[child].node;
        if let Some(&child) = new_children
            .iter()
            .find(|&&child| node(child).attributes.keeps_work)
        {
            return (child, KeeperSource::Marked);
        }
        if let Some(label) = self.choices.keepers.get(id)
            && let Some(&child) = new_children
                .iter()
                .find(|&&child| node(child).label == *label)
        {
            return (child, KeeperSource::Chosen);
        }
        let produces = file
            .todos
            .iter()
            .find(|todo| todo.role == Some(TodoRole::ProducesBranch));
        if let Some(produces) = produces
            && let Some(&child) = new_children.iter().find(|&&child| {
                let child = node(child);
                let kind = child.attributes.kind.unwrap_or(file.kind);
                if child.todos.is_empty() {
                    default_todos(kind)
                        .iter()
                        .any(|todo| same(&todo.name, &produces.name))
                } else {
                    child
                        .todos
                        .iter()
                        .any(|todo| same(&todo.name, &produces.name))
                }
            })
        {
            return (child, KeeperSource::Default);
        }
        (
            new_children.first().copied().unwrap_or_default(),
            KeeperSource::Default,
        )
    }
}
