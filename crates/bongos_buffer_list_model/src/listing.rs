//! The buffer list as lines: filters, narrowing, grouping by project and task,
//! sorting, folds, marks and the cursor. Pure; the view only renders it.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use bongos_buffers_model::BufferId;
use bongos_minibuffer_model::{Cancel, Narrower, texts};

use crate::columns::{Mark, RowInput};

/// How rows are ordered inside each group.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sort {
    /// Most recently visited first.
    #[default]
    Recent,
    /// Case-insensitive by name.
    Name,
    /// By mode name, then name.
    Mode,
}

impl Sort {
    fn word(self) -> &'static str {
        match self {
            Sort::Recent => "recent",
            Sort::Name => "name",
            Sort::Mode => "mode",
        }
    }
}

/// Which buffers to keep by window visibility.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Shown {
    #[default]
    All,
    Shown,
    Hidden,
}

/// The structured filters.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Filters {
    pub mode: Option<bongos_buffers_model::ModeName>,
    /// A project root.
    pub project: Option<Arc<Path>>,
    pub shown: Shown,
}

/// Identifies a group header, stable across rebuilds.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum GroupKey {
    /// A project group; `None` is `(no project)`.
    Project(Option<Arc<Path>>),
    /// A task group inside a project group; `None` is `(no task)`.
    Task(Option<Arc<Path>>, Option<Arc<str>>),
}

/// What the cursor is on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Anchor {
    Row(BufferId),
    Group(GroupKey),
}

/// Everything the user controls about the list, kept across rebuilds.
#[derive(Clone, Debug, Default)]
pub struct ListState {
    pub sort: Sort,
    pub filters: Filters,
    pub name_filter: String,
    pub folds: HashSet<GroupKey>,
    pub marks: HashMap<BufferId, Mark>,
    pub cursor: Option<Anchor>,
    /// The line the cursor was on, used when its anchor is gone.
    pub cursor_hint: usize,
}

impl ListState {
    /// Drops the marks of buffers that are no longer live.
    pub fn prune_marks(&mut self, live_ids: impl Iterator<Item = BufferId>) {
        let live: HashSet<BufferId> = live_ids.collect();
        self.marks.retain(|id, _| live.contains(id));
    }

    /// Drops one buffer's mark.
    pub fn drop_mark(&mut self, id: BufferId) {
        self.marks.remove(&id);
    }

    /// Remembers where the listing's cursor is.
    pub fn set_cursor_from(&mut self, listing: &Listing) {
        self.move_cursor(listing, listing.cursor);
    }

    /// Moves the cursor to a line of `listing` (clamped).
    pub fn move_cursor(&mut self, listing: &Listing, line: usize) {
        let line = line.min(listing.lines.len().saturating_sub(1));
        self.cursor_hint = line;
        self.cursor = listing.lines.get(line).map(|l| match l {
            Line::Group { key, .. } => Anchor::Group(key.clone()),
            Line::Row { row, .. } => Anchor::Row(row.id),
        });
    }
}

/// One line of the list.
#[derive(Clone, Debug)]
pub enum Line {
    Group {
        key: GroupKey,
        title: String,
        count: usize,
        folded: bool,
        depth: usize,
    },
    /// A buffer, with its mark taken from the state.
    Row { row: RowInput, depth: usize },
}

/// The built list.
#[derive(Clone, Debug)]
pub struct Listing {
    pub header: String,
    pub lines: Vec<Line>,
    /// The line the cursor lands on.
    pub cursor: usize,
}

fn project_display(rows: &[RowInput], root: &Path) -> String {
    rows.iter()
        .filter_map(|r| r.project.as_ref())
        .find(|p| p.root == root)
        .map(|p| p.name.clone())
        .or_else(|| root.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| root.display().to_string())
}

fn header(rows: &[RowInput], state: &ListState, count: usize) -> String {
    let noun = if count == 1 { "buffer" } else { "buffers" };
    let mut text = format!("*Buffer List*  {count} {noun}  sort: {}", state.sort.word());
    let mut filters = Vec::new();
    if let Some(mode) = &state.filters.mode {
        filters.push(format!("mode {}", mode.as_str()));
    }
    if let Some(root) = &state.filters.project {
        filters.push(format!("project {}", project_display(rows, root)));
    }
    match state.filters.shown {
        Shown::All => {}
        Shown::Shown => filters.push("shown".to_string()),
        Shown::Hidden => filters.push("hidden".to_string()),
    }
    if !state.name_filter.is_empty() {
        filters.push(format!("name \"{}\"", state.name_filter));
    }
    if !filters.is_empty() {
        text.push_str("  filters: ");
        text.push_str(&filters.join(", "));
    }
    text
}

fn sort_rows(rows: &mut [&RowInput], sort: Sort) {
    match sort {
        Sort::Recent => rows.sort_by_key(|r| r.visited_ago),
        Sort::Name => rows.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then(a.id.cmp(&b.id))
        }),
        Sort::Mode => rows.sort_by(|a, b| {
            a.mode
                .as_str()
                .cmp(b.mode.as_str())
                .then_with(|| a.name.cmp(&b.name))
        }),
    }
}

/// Builds the lines of the list. Never changes `state`.
pub fn build(rows: &[RowInput], state: &ListState, current_project: Option<&Path>) -> Listing {
    let f = &state.filters;
    let mut kept: Vec<&RowInput> = rows
        .iter()
        .filter(|r| f.mode.as_ref().is_none_or(|m| &r.mode == m))
        .filter(|r| {
            f.project
                .as_ref()
                .is_none_or(|root| r.project.as_ref().is_some_and(|p| p.root == **root))
        })
        .filter(|r| match f.shown {
            Shown::All => true,
            Shown::Shown => !r.shown_in.is_empty(),
            Shown::Hidden => r.shown_in.is_empty(),
        })
        .collect();

    if !state.name_filter.trim().is_empty() {
        let mut narrower = Narrower::new(texts(kept.iter().map(|r| r.name.clone())));
        if let Some(found) = narrower.narrow(&state.name_filter, &Cancel::new()) {
            let keep: HashSet<usize> = found.iter().map(|c| c.index as usize).collect();
            let mut index = 0;
            kept.retain(|_| {
                index += 1;
                keep.contains(&(index - 1))
            });
        }
    }

    let header = header(rows, state, kept.len());

    // project root -> (display name, task id -> (task name, rows))
    type Tasks<'a> = BTreeMap<Option<(String, Arc<str>)>, Vec<&'a RowInput>>;
    let mut projects: BTreeMap<Option<Arc<Path>>, (String, Tasks)> = BTreeMap::new();
    for row in kept {
        let root: Option<Arc<Path>> = row.project.as_ref().map(|p| Arc::from(p.root.as_path()));
        let entry = projects.entry(root).or_insert_with(|| {
            (
                row.project
                    .as_ref()
                    .map(|p| p.name.clone())
                    .unwrap_or_default(),
                BTreeMap::new(),
            )
        });
        let task = row.task.as_ref().map(|t| (t.name.clone(), t.id.clone()));
        entry.1.entry(task).or_default().push(row);
    }
    let mut order: Vec<_> = projects.into_iter().collect();
    // Current project first, other projects by name, no project last.
    order.sort_by(|(ka, (na, _)), (kb, (nb, _))| {
        let rank = |k: &Option<Arc<Path>>| match k {
            Some(root) if Some(&**root) == current_project => 0,
            Some(_) => 1,
            None => 2,
        };
        rank(ka)
            .cmp(&rank(kb))
            .then_with(|| na.cmp(nb))
            .then_with(|| ka.cmp(kb))
    });

    let mut lines = Vec::new();
    let push_row = |lines: &mut Vec<Line>, row: &RowInput, depth: usize| {
        let mut row = row.clone();
        row.mark = state.marks.get(&row.id).copied();
        lines.push(Line::Row { row, depth });
    };
    for (root, (name, tasks)) in order {
        let key = GroupKey::Project(root.clone());
        let folded = state.folds.contains(&key);
        lines.push(Line::Group {
            key,
            title: if root.is_some() {
                name
            } else {
                "(no project)".to_string()
            },
            count: tasks.values().map(Vec::len).sum(),
            folded,
            depth: 0,
        });
        if folded {
            continue;
        }
        // `None` sorts first in a BTreeMap, so take it out to put it last.
        let mut tasks: Vec<_> = tasks.into_iter().collect();
        tasks.sort_by(|(a, _), (b, _)| match (a, b) {
            (None, None) => std::cmp::Ordering::Equal,
            (None, _) => std::cmp::Ordering::Greater,
            (_, None) => std::cmp::Ordering::Less,
            (Some(a), Some(b)) => a.cmp(b),
        });
        for (task, mut group_rows) in tasks {
            let key = GroupKey::Task(root.clone(), task.as_ref().map(|(_, id)| id.clone()));
            let folded = state.folds.contains(&key);
            lines.push(Line::Group {
                key,
                title: task
                    .map(|(name, _)| name)
                    .unwrap_or_else(|| "(no task)".to_string()),
                count: group_rows.len(),
                folded,
                depth: 1,
            });
            if folded {
                continue;
            }
            sort_rows(&mut group_rows, state.sort);
            for row in group_rows {
                push_row(&mut lines, row, 2);
            }
        }
    }

    let found = state.cursor.as_ref().and_then(|anchor| {
        lines.iter().position(|line| match (anchor, line) {
            (Anchor::Row(id), Line::Row { row, .. }) => row.id == *id,
            (Anchor::Group(key), Line::Group { key: k, .. }) => key == k,
            _ => false,
        })
    });
    let cursor = found.unwrap_or_else(|| state.cursor_hint.min(lines.len().saturating_sub(1)));
    Listing {
        header,
        lines,
        cursor,
    }
}

#[cfg(test)]
#[path = "listing_tests.rs"]
mod tests;
