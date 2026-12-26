use super::*;

fn project() -> ProjectInput {
    ProjectInput {
        name: "billing".to_string(),
        root: PathBuf::from("/work/billing"),
    }
}

fn row(location: Location, project: Option<ProjectInput>) -> RowInput {
    RowInput {
        id: BufferId::new(1),
        name: Arc::from("buf"),
        mode: ModeName::new("text-mode"),
        kind: "file",
        dirty: false,
        mark: None,
        shown_in: Vec::new(),
        location,
        activity: Activity::None,
        project,
        visited_ago: Duration::from_secs(0),
        task: None,
    }
}

fn label(project: &str, name: &str) -> TaskLabel {
    TaskLabel {
        id: Arc::from(name),
        project: project.to_string(),
        name: name.to_string(),
    }
}

fn worktree(path: &str, name: &str) -> TaskWorktree {
    TaskWorktree {
        path: PathBuf::from(path),
        label: label("billing", name),
    }
}

#[test]
fn file_column_is_never_empty() {
    let cases = [
        (
            Location::File {
                relative: Arc::from("src/main.rs"),
                absolute: Some(PathBuf::from("/work/billing/src/main.rs")),
            },
            Some(project()),
            "src/main.rs",
        ),
        (
            Location::Directory(PathBuf::from("/work/billing/api")),
            Some(project()),
            "/work/billing/api",
        ),
        (
            Location::Session("chat-7".to_string()),
            Some(project()),
            "chat-7",
        ),
        (Location::None, Some(project()), "/work/billing"),
        (Location::None, None, "-"),
        (Location::Session(String::new()), None, "-"),
    ];
    for (location, project, expected) in cases {
        let cols = columns(&row(location.clone(), project), &Windows::default());
        assert_eq!(cols.file, expected, "{location:?}");
    }
}

#[test]
fn window_labels() {
    let one = Windows {
        count: 1,
        here: Some(1),
    };
    let many = Windows {
        count: 3,
        here: Some(1),
    };
    let cases: [(Windows, &[u32], &str); 9] = [
        (one, &[], "hidden"),
        (one, &[1], "shown"),
        (Windows::default(), &[1], "shown"),
        (many, &[], "hidden"),
        (many, &[1], "shown here"),
        (many, &[2], "shown in window 2"),
        (many, &[1, 2], "shown here and in window 2"),
        (many, &[2, 3], "shown in windows 2, 3"),
        (many, &[1, 2, 3], "shown here and in windows 2, 3"),
    ];
    for (windows, shown_in, expected) in cases {
        assert_eq!(
            windows.label(shown_in),
            expected,
            "{windows:?} {shown_in:?}"
        );
    }
}

#[test]
fn last_visited_boundaries() {
    let cases = [
        (0, "now"),
        (59, "now"),
        (60, "1m"),
        (180, "3m"),
        (3599, "59m"),
        (3600, "1h"),
        (2 * 3600, "2h"),
        (86_399, "23h"),
        (86_400, "1d"),
        (4 * 86_400, "4d"),
    ];
    for (secs, expected) in cases {
        assert_eq!(
            last_visited_text(Duration::from_secs(secs)),
            expected,
            "{secs}"
        );
    }
}

#[test]
fn task_for_picks_deepest_worktree() {
    let worktrees = [
        worktree("/a/b", "outer"),
        worktree("/a/b/c", "inner"),
        worktree("/a/bc", "sibling"),
    ];
    let cases = [
        ("/a/b/x.rs", Some("outer")),
        ("/a/b/c/d/x.rs", Some("inner")),
        ("/a/b/c", Some("inner")),
        ("/a/bc/x.rs", Some("sibling")),
        ("/a/bd/x.rs", None),
        ("/z", None),
    ];
    for (path, expected) in cases {
        let found = task_for(Path::new(path), &worktrees).map(|l| l.name.as_str());
        assert_eq!(found, expected, "{path}");
    }
    let only_sibling = [worktree("/a/bc", "sibling")];
    assert_eq!(task_for(Path::new("/a/b/x"), &only_sibling), None);
    assert_eq!(task_for(Path::new("/a/bc"), &[]), None);
}

#[test]
fn row_path_prefers_file_then_directory_then_root() {
    let file = row(
        Location::File {
            relative: Arc::from("x.rs"),
            absolute: Some(PathBuf::from("/work/billing/x.rs")),
        },
        Some(project()),
    );
    assert_eq!(row_path(&file), Some(Path::new("/work/billing/x.rs")));
    let dir = row(Location::Directory(PathBuf::from("/d")), Some(project()));
    assert_eq!(row_path(&dir), Some(Path::new("/d")));
    let scratch = row(Location::None, Some(project()));
    assert_eq!(row_path(&scratch), Some(Path::new("/work/billing")));
    assert_eq!(row_path(&row(Location::None, None)), None);
}

#[test]
fn mark_and_modified_columns() {
    let windows = Windows::default();
    let mut r = row(Location::None, None);
    let cols = columns(&r, &windows);
    assert_eq!((cols.mark.as_str(), cols.modified.as_str()), (" ", " "));
    r.mark = Some(Mark::Kill);
    r.dirty = true;
    let cols = columns(&r, &windows);
    assert_eq!((cols.mark.as_str(), cols.modified.as_str()), ("D", "●"));
    r.mark = Some(Mark::Save);
    assert_eq!(columns(&r, &windows).mark, "S");
}

#[test]
fn state_words() {
    let windows = Windows {
        count: 2,
        here: Some(1),
    };
    let cases = [
        (Activity::None, "shown here"),
        (Activity::Running, "running shown here"),
        (Activity::Waiting, "waiting shown here"),
        (Activity::Idle, "idle shown here"),
        (Activity::Exited, "exited shown here"),
    ];
    for (activity, expected) in cases {
        let mut r = row(Location::None, None);
        r.shown_in = vec![1];
        r.activity = activity;
        assert_eq!(columns(&r, &windows).state, expected);
    }
    let mut hidden = row(Location::None, None);
    hidden.activity = Activity::Idle;
    assert_eq!(columns(&hidden, &windows).state, "idle hidden");
}

#[test]
fn project_task_and_name_columns() {
    let windows = Windows::default();
    let mut r = row(Location::None, Some(project()));
    r.task = Some(label("billing", "prorate-invoices"));
    r.visited_ago = Duration::from_secs(120);
    let cols = columns(&r, &windows);
    assert_eq!(cols.project, "billing");
    assert_eq!(cols.task, "billing / prorate-invoices");
    assert_eq!(cols.name, "buf");
    assert_eq!(cols.mode, "text-mode");
    assert_eq!(cols.last_visited, "2m");
    let bare = columns(&row(Location::None, None), &windows);
    assert_eq!((bare.project.as_str(), bare.task.as_str()), ("-", "-"));
}
