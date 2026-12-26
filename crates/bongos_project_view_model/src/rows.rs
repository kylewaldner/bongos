//! The rows of the project list: one per project, with its roll-up, how recently it changed and
//! whether it is archived.

use std::collections::HashSet;

use bongos_minibuffer_model::{Cancel, Narrower, texts};
use bongos_work_model::rollup::{Rollup, rollup};
use bongos_work_model::store::{Project, WorkTree};
use bongos_work_model::{TaskId, Timestamp};
use gpui::SharedString;

use crate::clock::Clock;
use crate::names::project_name;

/// One project in the list.
#[derive(Clone, Debug, PartialEq)]
pub struct ProjectRow {
    /// The project's directory name, which identifies it.
    pub slug: String,
    pub name: SharedString,
    pub repositories: Vec<String>,
    pub rollup: Rollup,
    /// `now`, `3m`, `2h` or `4d`; empty when the project has no history.
    pub freshness: String,
    pub archived: bool,
}

/// The rows for the projects of `tree`, in the order of the tree. Archived projects are left out
/// unless `show_archived`. A non-empty `filter` keeps the projects whose name it narrows to.
pub fn project_rows(
    tree: &WorkTree,
    needs_you: &HashSet<TaskId>,
    clock: &dyn Clock,
    show_archived: bool,
    filter: &str,
) -> Vec<ProjectRow> {
    let now = clock.now();
    let mut rows: Vec<ProjectRow> = tree
        .projects
        .iter()
        .filter(|project| show_archived || !is_archived(project))
        .map(|project| ProjectRow {
            slug: project.slug.clone(),
            name: project_name(project),
            repositories: project
                .file
                .as_ref()
                .map(|file| file.repositories.clone())
                .unwrap_or_default(),
            rollup: rollup(&project.task, tree, needs_you),
            freshness: newest_history(project)
                .map(|newest| freshness_text(&now, &newest))
                .unwrap_or_default(),
            archived: is_archived(project),
        })
        .collect();
    if !filter.trim().is_empty() {
        let mut narrower = Narrower::new(texts(rows.iter().map(|row| row.name.to_string())));
        let mut kept: Vec<usize> = narrower
            .narrow(filter, &Cancel::new())
            .map(|matches| matches.iter().map(|m| m.index as usize).collect())
            .unwrap_or_default();
        kept.sort_unstable();
        let mut index = 0;
        rows.retain(|_| {
            let keep = kept.binary_search(&index).is_ok();
            index += 1;
            keep
        });
    }
    rows
}

fn is_archived(project: &Project) -> bool {
    project.file.as_ref().is_some_and(|file| file.archived)
}

fn newest_history(project: &Project) -> Option<Timestamp> {
    project
        .task
        .walk()
        .into_iter()
        .filter_map(|task| task.file.as_ref())
        .flat_map(|file| file.history.iter())
        .map(|entry| entry.at)
        .max_by_key(|at| epoch_seconds(at))
}

/// How long ago `then` was, as `now`, `3m`, `2h` or `4d`.
pub fn freshness_text(now: &Timestamp, then: &Timestamp) -> String {
    let seconds = epoch_seconds(now) - epoch_seconds(then);
    if seconds < 60 {
        "now".to_string()
    } else if seconds < 3600 {
        format!("{}m", seconds / 60)
    } else if seconds < 86_400 {
        format!("{}h", seconds / 3600)
    } else {
        format!("{}d", seconds / 86_400)
    }
}

/// Seconds since 1970-01-01 UTC, from the timestamp's text (`2026-12-01T10:00:00Z`, with an
/// optional fraction and offset). A timestamp with no date or time reads as zero.
fn epoch_seconds(at: &Timestamp) -> i64 {
    let text = at.to_string();
    let (date, rest) = match text.split_once(['T', 't', ' ']) {
        Some(parts) => parts,
        None if text.contains(':') => ("", text.as_str()),
        None => (text.as_str(), ""),
    };
    let mut date_parts = date.split('-').map(|part| part.parse::<i64>().unwrap_or(0));
    let (year, month, day) = (
        date_parts.next().unwrap_or(1970),
        date_parts.next().unwrap_or(1),
        date_parts.next().unwrap_or(1),
    );
    let (clock, offset) = match rest.find(['Z', 'z', '+', '-']) {
        Some(at) => (&rest[..at], &rest[at..]),
        None => (rest, ""),
    };
    let mut clock_parts = clock.split(':').map(|part| {
        part.split('.')
            .next()
            .unwrap_or("")
            .parse::<i64>()
            .unwrap_or(0)
    });
    let (hour, minute, second) = (
        clock_parts.next().unwrap_or(0),
        clock_parts.next().unwrap_or(0),
        clock_parts.next().unwrap_or(0),
    );
    let offset_seconds = match offset.split_at_checked(1) {
        Some((sign @ ("+" | "-"), digits)) => {
            let mut parts = digits
                .split(':')
                .map(|part| part.parse::<i64>().unwrap_or(0));
            let value = parts.next().unwrap_or(0) * 3600 + parts.next().unwrap_or(0) * 60;
            if sign == "-" { -value } else { value }
        }
        _ => 0,
    };
    days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second - offset_seconds
}

/// Days from 1970-01-01 to the given proleptic Gregorian date.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let day_of_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

#[cfg(test)]
mod tests {
    use bongos_work_model::fixtures::{self, at};
    use bongos_work_model::{HistoryEntry, Status, TaskFile};

    use super::*;
    use crate::clock::FixedClock;
    use crate::names::test_support::project;

    fn tree_of(projects: Vec<Project>) -> WorkTree {
        WorkTree {
            projects,
            ..fixtures::tree(Vec::new())
        }
    }

    fn with_children(
        mut project: Project,
        children: Vec<bongos_work_model::store::Task>,
    ) -> Project {
        let mut top = fixtures::group(&project.slug, children);
        fixtures::place(&mut top, std::path::Path::new("/w/projects"));
        top.file = project.task.file.take().or(top.file);
        project.task = top;
        project
    }

    fn noon() -> FixedClock {
        FixedClock(at("2026-12-01T12:00:00Z"))
    }

    #[test]
    fn three_projects_give_three_rows_with_rollups() {
        let alpha = with_children(
            project("alpha", "Alpha", &["r1", "r2"]),
            vec![
                fixtures::leaf("a", Status::Done),
                fixtures::leaf("b", Status::Done),
                fixtures::leaf("c", Status::Open),
            ],
        );
        let beta = with_children(
            project("beta", "Beta", &[]),
            vec![fixtures::leaf("d", Status::Open)],
        );
        let gamma = project("gamma", "Gamma", &["r3"]);
        let tree = tree_of(vec![alpha, beta, gamma]);
        let rows = project_rows(&tree, &HashSet::new(), &noon(), false, "");
        assert_eq!(rows.len(), 3);
        assert_eq!(
            rows.iter().map(|row| row.name.as_ref()).collect::<Vec<_>>(),
            ["Alpha", "Beta", "Gamma"]
        );
        assert_eq!(rows[0].slug, "alpha");
        assert_eq!(rows[0].repositories, ["r1", "r2"]);
        assert_eq!((rows[0].rollup.done, rows[0].rollup.total), (2, 3));
        assert_eq!((rows[1].rollup.done, rows[1].rollup.total), (0, 1));
        assert_eq!((rows[2].rollup.done, rows[2].rollup.total), (0, 0));
        assert_eq!(rows[2].repositories, ["r3"]);
    }

    #[test]
    fn archived_rows_are_hidden_unless_shown() {
        let mut old = project("old", "Old", &[]);
        old.file.as_mut().unwrap().archived = true;
        let tree = tree_of(vec![project("new", "New", &[]), old]);
        let hidden = project_rows(&tree, &HashSet::new(), &noon(), false, "");
        assert_eq!(hidden.len(), 1);
        assert_eq!(hidden[0].slug, "new");
        assert!(!hidden[0].archived);
        let shown = project_rows(&tree, &HashSet::new(), &noon(), true, "");
        assert_eq!(shown.len(), 2);
        assert!(shown[1].archived);
    }

    fn history_task(time: &str) -> bongos_work_model::store::Task {
        let mut file = TaskFile::new("t", bongos_work_model::Kind::Other);
        file.history.push(HistoryEntry {
            at: at(time),
            by: "kyle".to_string(),
            event: "created".to_string(),
            detail: None,
            extra: Default::default(),
        });
        fixtures::task("t", file)
    }

    #[test]
    fn freshness_text_at_fixed_instants() {
        let now = at("2026-12-01T12:00:00Z");
        for (then, text) in [
            ("2026-12-01T12:00:00Z", "now"),
            ("2026-12-01T11:59:30Z", "now"),
            ("2026-12-01T12:00:30Z", "now"),
            ("2026-12-01T11:57:00Z", "3m"),
            ("2026-12-01T10:00:00Z", "2h"),
            ("2026-11-27T12:00:00Z", "4d"),
            ("2026-11-30T12:00:00Z", "1d"),
            ("2026-12-01T12:00:00+02:00", "2h"),
        ] {
            assert_eq!(freshness_text(&now, &at(then)), text, "{then}");
        }
        let first = with_children(
            project("p", "P", &[]),
            vec![
                history_task("2026-12-01T09:00:00Z"),
                history_task("2026-12-01T11:00:00Z"),
            ],
        );
        let none = project("q", "Q", &[]);
        let rows = project_rows(
            &tree_of(vec![first, none]),
            &HashSet::new(),
            &noon(),
            false,
            "",
        );
        assert_eq!(rows[0].freshness, "1h");
        assert_eq!(rows[1].freshness, "");
    }

    #[test]
    fn filter_narrows_by_part_of_a_name() {
        let tree = tree_of(vec![
            project("a", "Billing Service", &[]),
            project("b", "Website", &[]),
            project("c", "Mobile Billing", &[]),
        ]);
        let all = project_rows(&tree, &HashSet::new(), &noon(), false, "");
        assert_eq!(all.len(), 3);
        let rows = project_rows(&tree, &HashSet::new(), &noon(), false, "bill");
        assert_eq!(
            rows.iter().map(|row| row.slug.as_str()).collect::<Vec<_>>(),
            ["a", "c"]
        );
        assert!(project_rows(&tree, &HashSet::new(), &noon(), false, "zzz").is_empty());
    }
}
