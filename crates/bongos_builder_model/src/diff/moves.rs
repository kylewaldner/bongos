use bongos_work_model::store::Task;

use super::{Block, Differ, Info, disk_edges};

impl<'a> Differ<'a> {
    /// Every existing task the proposal places under a parent other than its parent on disk.
    pub(super) fn find_moves(&mut self) {
        for entry in &self.entries {
            let (Some(task), Some(parent)) = (entry.task, entry.parent) else {
                continue;
            };
            let Some(id) = task.id() else { continue };
            let disk_parent = self.infos.get(id).and_then(|info| info.parent);
            let same = match (self.entries[parent].task, disk_parent) {
                (Some(proposed), Some(disk)) => proposed.dir == disk.dir,
                _ => false,
            };
            if !same {
                self.wants_move.insert(id);
            }
        }
    }

    /// Every open task with a `drop` line that is not live, before any other decision, so a task
    /// under a dropped one is seen as dropped wherever the proposal lists it.
    pub(super) fn find_drops(&mut self) {
        let drops: Vec<&'a str> = self
            .entries
            .iter()
            .filter(|entry| entry.node.attributes.drop)
            .filter_map(|entry| entry.task)
            .filter(|task| {
                task.id()
                    .and_then(|id| self.infos.get(id))
                    .is_some_and(|info| info.closed.is_none())
                    && self.live_reason(task).is_none()
            })
            .filter_map(Task::id)
            .collect();
        self.cancelled.extend(drops);
    }

    /// The slug of the sibling a label names in the proposal, when it is an existing task.
    pub(super) fn sibling_slug(&self, index: usize, label: &str) -> Option<String> {
        let parent = self.entries[index].parent?;
        self.children_of(parent)
            .find(|&sibling| self.entries[sibling].node.label == label)
            .and_then(|sibling| self.entries[sibling].task)
            .map(|task| task.slug.clone())
    }

    /// The task this proposal cancels that `info`'s task is under on disk.
    pub(super) fn dropped_ancestor(&self, info: Info<'a>) -> Option<&'a Task> {
        let mut at = info.parent;
        while let Some(task) = at {
            let id = task.id()?;
            if self.cancelled.contains(id) {
                return Some(task);
            }
            at = self.infos.get(id).and_then(|info| info.parent);
        }
        None
    }

    /// The old siblings whose edges name `task`, which a move removes.
    pub(super) fn linked_siblings(&self, task: &Task, info: Info<'a>) -> Vec<&'a Task> {
        let Some(parent) = info.parent else {
            return Vec::new();
        };
        parent
            .children
            .iter()
            .filter(|sibling| sibling.dir != task.dir)
            .filter(|sibling| {
                sibling.file.as_ref().is_some_and(|file| {
                    disk_edges(file)
                        .iter()
                        .any(|(_, target, _)| *target == task.slug)
                })
            })
            .collect()
    }

    /// Why moving the task at `index` under its proposal parent is refused, or `None`.
    pub(super) fn move_refusal(
        &self,
        index: usize,
        task: &Task,
        info: Info<'a>,
        parent_holds: &Result<(), Block>,
    ) -> Option<String> {
        if let Err(block) = parent_holds {
            return Some(block.reason.clone());
        }
        // One level of moves per proposal: nothing above it, in the proposal or on disk, moves.
        let mut at = self.entries[index].parent;
        while let Some(current) = at {
            if let Some(ancestor) = self.entries[current].task
                && ancestor.id().is_some_and(|id| self.wants_move.contains(id))
            {
                return Some(format!(
                    "'{}' also moves; apply, then propose again",
                    ancestor.slug
                ));
            }
            at = self.entries[current].parent;
        }
        let mut disk = info.parent;
        while let Some(ancestor) = disk {
            let Some(id) = ancestor.id() else { break };
            if self.wants_move.contains(id) {
                return Some(format!(
                    "'{}' also moves; apply, then propose again",
                    ancestor.slug
                ));
            }
            disk = self.infos.get(id).and_then(|info| info.parent);
        }
        if let Some(reason) = self.live_reason(task) {
            return Some(reason);
        }
        // The nearest task on disk above its new place must not be inside it.
        let mut at = self.entries[index].parent;
        while let Some(current) = at {
            if let Some(anchor) = self.entries[current].task {
                if task.walk().iter().any(|inner| inner.dir == anchor.dir) {
                    return Some(format!("'{}' is inside it", anchor.slug));
                }
                break;
            }
            at = self.entries[current].parent;
        }
        for sibling in self.linked_siblings(task, info) {
            let closed = sibling
                .id()
                .and_then(|id| self.infos.get(id))
                .and_then(|info| info.closed);
            if let Some(word) = closed {
                return Some(format!(
                    "'{}' has an edge to it and is {word}",
                    sibling.slug
                ));
            }
            if let Some(reason) = self.live_reason(sibling) {
                return Some(format!("'{}' has an edge to it and {reason}", sibling.slug));
            }
        }
        None
    }
}
