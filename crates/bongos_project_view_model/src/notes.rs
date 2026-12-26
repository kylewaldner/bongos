//! The notes of a project: one group for the project's own notes, then one per task under it.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use bongos_notes_model::scan::{Entry, NoteKind};
use bongos_work_model::TaskId;
use bongos_work_model::store::{Project, Task, WorkTree};
use gpui::SharedString;

use crate::names::project_name;

/// Who owns the notes of a group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoteOwner {
    Project,
    Task,
}

/// One note in a group.
#[derive(Clone, Debug, PartialEq)]
pub struct NoteRow {
    /// `notes/<path relative to the notes folder>`.
    pub path: String,
    pub title: String,
    pub kind: NoteKind,
    pub modified: SystemTime,
    pub locked: bool,
}

/// The notes of one scope: the project itself or one of its tasks.
#[derive(Clone, Debug, PartialEq)]
pub struct NoteGroup {
    pub owner: NoteOwner,
    /// The task's id; `None` for the project's own group.
    pub task_id: Option<TaskId>,
    /// The scope's directory.
    pub dir: PathBuf,
    pub title: SharedString,
    /// Whether writes to the scope are refused because a change to it is pending.
    pub refused: bool,
    pub rows: Vec<NoteRow>,
}

/// The groups of `project`: its own first, then each task under it in tree order. `notes` gives the
/// cached entries of a scope directory; a scope with none gets a group with no rows.
pub fn note_groups<'a>(
    project: &Project,
    _tree: &WorkTree,
    notes: &dyn Fn(&Path) -> Option<&'a [Entry]>,
) -> Vec<NoteGroup> {
    let top = &project.task;
    let mut groups = vec![group(
        NoteOwner::Project,
        None,
        top,
        project_name(project),
        notes,
    )];
    for task in top.walk().into_iter().skip(1) {
        let id = task.id().map(str::to_string);
        groups.push(group(NoteOwner::Task, id, task, task_title(task), notes));
    }
    groups
}

fn group<'a>(
    owner: NoteOwner,
    task_id: Option<TaskId>,
    task: &Task,
    title: SharedString,
    notes: &dyn Fn(&Path) -> Option<&'a [Entry]>,
) -> NoteGroup {
    let rows = notes(&task.dir)
        .unwrap_or_default()
        .iter()
        .map(|entry| NoteRow {
            path: entry.path.clone(),
            title: entry.title.clone(),
            kind: entry.kind.clone(),
            modified: entry.modified,
            locked: entry.locked,
        })
        .collect();
    NoteGroup {
        owner,
        task_id,
        dir: task.dir.clone(),
        title,
        refused: task.pending.is_some(),
        rows,
    }
}

/// The task's goal when it has one that is not blank, else its slug.
fn task_title(task: &Task) -> SharedString {
    let goal = task.goal().trim();
    if goal.is_empty() {
        SharedString::from(task.slug.clone())
    } else {
        SharedString::from(goal.to_string())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::time::Duration;

    use bongos_work_model::Status;
    use bongos_work_model::fixtures;
    use bongos_work_model::store::PendingMark;

    use super::*;
    use crate::names::test_support::project;

    fn entry(path: &str, title: &str, seconds: u64, locked: bool) -> Entry {
        Entry {
            path: path.to_string(),
            group: None,
            title: title.to_string(),
            kind: NoteKind::Text,
            modified: SystemTime::UNIX_EPOCH + Duration::from_secs(seconds),
            is_default: false,
            locked,
        }
    }

    fn with_children(mut project: Project, children: Vec<Task>) -> Project {
        let mut top = fixtures::group(&project.slug, children);
        fixtures::place(&mut top, Path::new("/w/projects"));
        top.file = project.task.file.take().or(top.file);
        project.task = top;
        project
    }

    fn groups_of(project: &Project, cache: &HashMap<PathBuf, Vec<Entry>>) -> Vec<NoteGroup> {
        let tree = WorkTree {
            projects: vec![project.clone()],
            ..fixtures::tree(Vec::new())
        };
        note_groups(project, &tree, &|dir| cache.get(dir).map(Vec::as_slice))
    }

    #[test]
    fn a_project_and_two_tasks_group_in_tree_order() {
        let project = with_children(
            project("alpha", "Alpha", &[]),
            vec![
                fixtures::leaf("one", Status::Open),
                fixtures::leaf("two", Status::Open),
            ],
        );
        let mut cache = HashMap::new();
        cache.insert(
            project.task.dir.clone(),
            vec![entry("notes/top.md", "Top", 5, false)],
        );
        cache.insert(
            project.task.children[0].dir.clone(),
            vec![
                entry("notes/a.md", "A", 1, false),
                entry("notes/b.md", "B", 2, true),
            ],
        );
        cache.insert(
            project.task.children[1].dir.clone(),
            vec![entry("notes/c.md", "C", 3, false)],
        );
        let groups = groups_of(&project, &cache);
        assert_eq!(groups.len(), 3);
        assert_eq!(groups[0].owner, NoteOwner::Project);
        assert_eq!(groups[0].task_id, None);
        assert_eq!(groups[0].title.as_ref(), "Alpha");
        assert_eq!(groups[0].dir, project.task.dir);
        assert_eq!(groups[0].rows.len(), 1);
        assert_eq!(groups[0].rows[0].path, "notes/top.md");
        assert_eq!(groups[1].owner, NoteOwner::Task);
        assert_eq!(groups[1].task_id.as_deref(), project.task.children[0].id());
        assert_eq!(groups[1].dir, project.task.children[0].dir);
        assert_eq!(
            groups[1]
                .rows
                .iter()
                .map(|row| row.title.as_str())
                .collect::<Vec<_>>(),
            ["A", "B"]
        );
        assert!(!groups[1].rows[0].locked && groups[1].rows[1].locked);
        assert_eq!(
            groups[1].rows[1].modified,
            SystemTime::UNIX_EPOCH + Duration::from_secs(2)
        );
        assert_eq!(groups[1].rows[0].kind, NoteKind::Text);
        assert_eq!(groups[2].dir, project.task.children[1].dir);
        assert_eq!(groups[2].rows[0].path, "notes/c.md");
    }

    #[test]
    fn a_task_with_a_pending_change_is_refused() {
        let mut project = with_children(
            project("alpha", "Alpha", &[]),
            vec![
                fixtures::leaf("one", Status::Open),
                fixtures::leaf("two", Status::Open),
            ],
        );
        project.task.children[1].pending = Some(PendingMark {
            change_id: "c1".to_string(),
            label: "landing".to_string(),
            reason: None,
        });
        let groups = groups_of(&project, &HashMap::new());
        assert_eq!(
            groups.iter().map(|group| group.refused).collect::<Vec<_>>(),
            [false, false, true]
        );
    }

    #[test]
    fn missing_cache_entries_give_empty_groups() {
        let project = with_children(
            project("alpha", "Alpha", &[]),
            vec![fixtures::leaf("one", Status::Open)],
        );
        let groups = groups_of(&project, &HashMap::new());
        assert_eq!(groups.len(), 2);
        assert!(groups.iter().all(|group| group.rows.is_empty()));
    }

    #[test]
    fn five_hundred_tasks_build_five_hundred_groups() {
        let children: Vec<Task> = (0..500)
            .map(|index| fixtures::leaf(&format!("task-{index}"), Status::Open))
            .collect();
        let project = with_children(project("alpha", "Alpha", &[]), children);
        let mut cache = HashMap::new();
        for (index, task) in project.task.children.iter().enumerate() {
            cache.insert(
                task.dir.clone(),
                vec![entry(
                    &format!("notes/{index}.md"),
                    "N",
                    index as u64,
                    false,
                )],
            );
        }
        let groups = groups_of(&project, &cache);
        assert_eq!(groups.len(), 501);
        assert!(groups[0].rows.is_empty());
        for (index, group) in groups[1..].iter().enumerate() {
            assert_eq!(group.rows.len(), 1);
            assert_eq!(group.rows[0].path, format!("notes/{index}.md"));
            assert_eq!(group.title.as_ref(), format!("task-{index}"));
        }
    }
}
