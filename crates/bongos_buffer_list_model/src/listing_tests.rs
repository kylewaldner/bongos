use std::path::PathBuf;
use std::time::Duration;

use bongos_buffers_model::{Activity, Location, ModeName};

use super::*;
use crate::columns::{ProjectInput, TaskLabel};

fn row(id: u64, name: &str, project: Option<&str>, task: Option<&str>) -> RowInput {
    RowInput {
        id: BufferId::new(id),
        name: Arc::from(name),
        mode: ModeName::new("text-mode"),
        kind: "file",
        dirty: false,
        mark: None,
        shown_in: Vec::new(),
        location: Location::None,
        activity: Activity::None,
        project: project.map(|p| ProjectInput {
            name: p.to_string(),
            root: PathBuf::from(format!("/work/{p}")),
        }),
        visited_ago: Duration::from_secs(id),
        task: task.map(|t| TaskLabel {
            id: Arc::from(t),
            project: project.unwrap_or("").to_string(),
            name: t.to_string(),
        }),
    }
}

fn root(name: &str) -> Arc<Path> {
    Arc::from(PathBuf::from(format!("/work/{name}")).as_path())
}

fn titles(listing: &Listing) -> Vec<String> {
    listing
        .lines
        .iter()
        .map(|l| match l {
            Line::Group { title, depth, .. } => format!("{}{title}", "#".repeat(depth + 1)),
            Line::Row { row, .. } => row.name.to_string(),
        })
        .collect()
}

fn names(listing: &Listing) -> Vec<String> {
    listing
        .lines
        .iter()
        .filter_map(|l| match l {
            Line::Row { row, .. } => Some(row.name.to_string()),
            _ => None,
        })
        .collect()
}

#[test]
fn groups_current_project_first_then_by_name_then_no_project() {
    let rows = vec![
        row(1, "a", None, None),
        row(2, "b", Some("zeta"), Some("t2")),
        row(3, "c", Some("alpha"), None),
        row(4, "d", Some("zeta"), None),
        row(5, "e", Some("zeta"), Some("t1")),
    ];
    let current = PathBuf::from("/work/zeta");
    let listing = build(&rows, &ListState::default(), Some(&current));
    assert_eq!(
        titles(&listing),
        [
            "#zeta",
            "##t1",
            "e",
            "##t2",
            "b",
            "##(no task)",
            "d",
            "#alpha",
            "##(no task)",
            "c",
            "#(no project)",
            "##(no task)",
            "a",
        ]
    );
    let Line::Group { count, .. } = &listing.lines[0] else {
        panic!()
    };
    assert_eq!(*count, 3);
}

#[test]
fn folds_survive_rebuilds_and_emptied_groups() {
    let mut state = ListState::default();
    let key = GroupKey::Project(Some(root("alpha")));
    state.folds.insert(key.clone());
    let rows = vec![
        row(1, "a", Some("alpha"), None),
        row(2, "b", Some("beta"), None),
    ];
    let listing = build(&rows, &state, None);
    assert_eq!(titles(&listing), ["#alpha", "#beta", "##(no task)", "b"]);
    let Line::Group { folded, count, .. } = &listing.lines[0] else {
        panic!()
    };
    assert!(*folded);
    assert_eq!(*count, 1);

    let only_b = &rows[1..];
    assert_eq!(
        titles(&build(only_b, &state, None)),
        ["#beta", "##(no task)", "b"]
    );
    assert!(state.folds.contains(&key));
    let refilled = vec![row(3, "c", Some("alpha"), None)];
    assert_eq!(titles(&build(&refilled, &state, None)), ["#alpha"]);
}

#[test]
fn task_group_folds_alone() {
    let mut state = ListState::default();
    state
        .folds
        .insert(GroupKey::Task(Some(root("p")), Some(Arc::from("t1"))));
    let rows = vec![
        row(1, "a", Some("p"), Some("t1")),
        row(2, "b", Some("p"), Some("t2")),
    ];
    assert_eq!(
        titles(&build(&rows, &state, None)),
        ["#p", "##t1", "##t2", "b"]
    );
}

fn cursor_row(listing: &Listing) -> BufferId {
    match &listing.lines[listing.cursor] {
        Line::Row { row, .. } => row.id,
        Line::Group { .. } => panic!("on a group"),
    }
}

fn flat(n: u64) -> Vec<RowInput> {
    (1..=n)
        .map(|i| row(i, &format!("buf{i}"), None, None))
        .collect()
}

#[test]
fn cursor_follows_its_buffer() {
    let rows = flat(5);
    let mut state = ListState::default();
    let listing = build(&rows, &state, None);
    state.move_cursor(&listing, 4); // group, task, buf1, buf2, buf3
    assert_eq!(state.cursor, Some(Anchor::Row(BufferId::new(3))));
    let rebuilt = build(&rows[2..], &state, None);
    assert_eq!(cursor_row(&rebuilt), BufferId::new(3));
    assert_eq!(rebuilt.cursor, 2);
}

#[test]
fn cursor_takes_next_row_or_last_line() {
    let rows = flat(4);
    let mut state = ListState::default();
    let listing = build(&rows, &state, None);
    state.move_cursor(&listing, 3); // buf2 (lines: group, task, buf1, buf2..)
    let gone: Vec<RowInput> = rows
        .iter()
        .filter(|r| r.id != BufferId::new(2))
        .cloned()
        .collect();
    let rebuilt = build(&gone, &state, None);
    assert_eq!(rebuilt.cursor, 3);
    assert_eq!(cursor_row(&rebuilt), BufferId::new(3));

    state.move_cursor(&listing, 5); // buf4, the last line
    let gone = &rows[..3];
    let rebuilt = build(gone, &state, None);
    assert_eq!(rebuilt.cursor, rebuilt.lines.len() - 1);

    let empty = build(&[], &state, None);
    assert_eq!(empty.cursor, 0);
    assert!(empty.lines.is_empty());
}

#[test]
fn cursor_stays_on_a_group() {
    let rows = vec![row(1, "a", Some("x"), None), row(2, "b", Some("y"), None)];
    let mut state = ListState::default();
    let listing = build(&rows, &state, None);
    state.move_cursor(&listing, 3); // group y
    let rebuilt = build(&rows[1..], &state, None);
    assert_eq!(rebuilt.cursor, 0);
    state.set_cursor_from(&rebuilt);
    assert_eq!(
        state.cursor,
        Some(Anchor::Group(GroupKey::Project(Some(root("y")))))
    );
}

#[test]
fn marks_apply_and_are_pruned() {
    let rows = flat(2);
    let mut state = ListState::default();
    state.marks.insert(BufferId::new(1), Mark::Kill);
    state.marks.insert(BufferId::new(2), Mark::Save);
    state.marks.insert(BufferId::new(9), Mark::Kill);
    let listing = build(&rows, &state, None);
    let marks: Vec<_> = listing
        .lines
        .iter()
        .filter_map(|l| match l {
            Line::Row { row, .. } => Some(row.mark),
            _ => None,
        })
        .collect();
    assert_eq!(marks, [Some(Mark::Kill), Some(Mark::Save)]);
    state.prune_marks(rows.iter().map(|r| r.id));
    assert_eq!(state.marks.len(), 2);
    state.drop_mark(BufferId::new(1));
    assert_eq!(state.marks.len(), 1);
    state.prune_marks(std::iter::empty());
    assert!(state.marks.is_empty());
}

#[test]
fn name_narrowing_is_smart_case_and_keeps_order() {
    let rows = vec![
        row(1, "Server.kt", None, None),
        row(2, "server.kt", None, None),
        row(3, "main.rs", None, None),
        row(4, "my server notes", None, None),
    ];
    let mut state = ListState::default();
    state.name_filter = "serv".to_string();
    let listing = build(&rows, &state, None);
    assert_eq!(
        names(&listing),
        ["Server.kt", "server.kt", "my server notes"]
    );
    assert!(listing.header.contains("3 buffers"));
    assert!(listing.header.ends_with("filters: name \"serv\""));

    state.name_filter = "Serv".to_string();
    assert_eq!(names(&build(&rows, &state, None)), ["Server.kt"]);

    state.name_filter = "my notes".to_string();
    assert_eq!(names(&build(&rows, &state, None)), ["my server notes"]);
    state.name_filter = "my kt".to_string();
    assert!(names(&build(&rows, &state, None)).is_empty());
}

#[test]
fn filters_combine_and_show_in_header() {
    let mut rows = vec![
        row(1, "a", Some("billing"), None),
        row(2, "b", Some("billing"), None),
        row(3, "c", Some("other"), None),
        row(4, "d", Some("billing"), None),
    ];
    for r in &mut rows {
        r.mode = ModeName::new("rust-mode");
    }
    rows[1].mode = ModeName::new("text-mode");
    rows[3].shown_in = vec![1];
    let mut state = ListState::default();
    state.filters.mode = Some(ModeName::new("rust-mode"));
    state.filters.project = Some(root("billing"));
    state.filters.shown = Shown::Hidden;
    let listing = build(&rows, &state, None);
    assert_eq!(names(&listing), ["a"]);
    assert_eq!(
        listing.header,
        "*Buffer List*  1 buffer  sort: recent  filters: mode rust-mode, project billing, hidden"
    );
    state.filters.shown = Shown::Shown;
    assert_eq!(names(&build(&rows, &state, None)), ["d"]);
    assert_eq!(
        build(&rows, &ListState::default(), None).header,
        "*Buffer List*  4 buffers  sort: recent"
    );
}

#[test]
fn sort_modes() {
    let mut rows = vec![
        row(1, "beta", None, None),
        row(2, "Alpha", None, None),
        row(3, "alpha", None, None),
        row(4, "zed", None, None),
    ];
    rows[0].visited_ago = Duration::from_secs(50);
    rows[1].visited_ago = Duration::from_secs(10);
    rows[2].visited_ago = Duration::from_secs(10);
    rows[3].visited_ago = Duration::from_secs(5);
    rows[0].mode = ModeName::new("b-mode");
    rows[3].mode = ModeName::new("a-mode");
    let mut state = ListState::default();
    assert_eq!(
        names(&build(&rows, &state, None)),
        ["zed", "Alpha", "alpha", "beta"]
    );
    state.sort = Sort::Name;
    assert_eq!(
        names(&build(&rows, &state, None)),
        ["Alpha", "alpha", "beta", "zed"]
    );
    state.sort = Sort::Mode;
    let listing = build(&rows, &state, None);
    assert_eq!(names(&listing), ["zed", "beta", "Alpha", "alpha"]);
    assert!(listing.header.contains("sort: mode"));
}

#[test]
fn builds_five_hundred_rows() {
    let rows: Vec<RowInput> = (0..500u64)
        .map(|i| {
            let project = format!("p{}", i % 5);
            let task = format!("t{}", i % 2);
            row(i, &format!("file{i}.rs"), Some(&project), Some(&task))
        })
        .collect();
    let listing = build(&rows, &ListState::default(), None);
    // 5 project headers, 10 task headers, 500 rows.
    assert_eq!(listing.lines.len(), 515);
    assert!(listing.header.contains("500 buffers"));
    let Line::Group { title, count, .. } = &listing.lines[0] else {
        panic!()
    };
    assert_eq!((title.as_str(), *count), ("p0", 100));
}
