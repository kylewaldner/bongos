use crate::summary::{ChangeSummary, EdgeChange, EdgeKind, FileChange, Finding, summarize};
use crate::test_trees::{after, depends, todo, tree};

#[test]
fn a_summary_names_added_removed_and_redefined_tasks_and_edges() {
    let master = tree(&[
        ("tasks/build", ""),
        ("tasks/deploy", &after(&["build"])),
        ("tasks/old", ""),
        ("tasks/tagged", "areas = [\"ui\"]\n"),
        ("tasks/todo", &todo("t1", "one")),
    ]);
    let new = tree(&[
        ("tasks/build", ""),
        ("tasks/deploy", ""),
        ("tasks/tests", &after(&["build", "deploy"])),
        ("tasks/tagged", "areas = [\"core\"]\n"),
        (
            "tasks/todo",
            &format!("{}{}", todo("t1", "one"), todo("t2", "two")),
        ),
        ("tasks/build/tasks/old", ""),
    ]);
    let summary = summarize(&master, &new);
    assert_eq!(summary.tasks_added, ["tests"]);
    assert!(summary.tasks_removed.is_empty());
    assert_eq!(summary.tasks_redefined, ["deploy", "old", "tagged", "todo"]);
    assert_eq!(summary.retagged, ["tagged"]);
    assert_eq!(summary.reparented, ["old"]);
    assert_eq!(summary.todos_changed, ["todo"]);
    let edge = |task: &str, target: &str| EdgeChange {
        task: task.to_string(),
        kind: EdgeKind::After,
        target: target.to_string(),
    };
    assert_eq!(
        summary.edges_added,
        [edge("tests", "build"), edge("tests", "deploy")]
    );
    assert_eq!(summary.edges_removed, [edge("deploy", "build")]);
    assert!(
        summary
            .files
            .contains(&("tasks/tests/task.toml".to_string(), FileChange::Added))
    );
    assert!(
        summary
            .files
            .contains(&("tasks/old/task.toml".to_string(), FileChange::Removed))
    );
    assert_eq!(
        summary.row_text(),
        "adds 1 task, 2 edges; removes 1 edge; retags 1; moves 1; changes todos of 1"
    );
    assert_eq!(
        summary.generated_subject(),
        "Add 1 task, 2 edges; remove 1 edge; retag 1; move 1; change todos of 1"
    );
}

#[test]
fn the_row_text_counts_like_the_landing_view() {
    let summary = ChangeSummary {
        tasks_added: (1..=5).map(|n| n.to_string()).collect(),
        edges_added: vec![
            EdgeChange {
                task: "1".into(),
                kind: EdgeKind::After,
                target: "a".into(),
            },
            EdgeChange {
                task: "2".into(),
                kind: EdgeKind::StackedOn,
                target: "b".into(),
            },
        ],
        retagged: vec!["9".into()],
        tasks_redefined: vec!["9".into()],
        ..ChangeSummary::default()
    };
    assert_eq!(summary.row_text(), "adds 5 tasks, 2 edges; retags 1");
    assert_eq!(ChangeSummary::default().row_text(), "no changes");
    assert_eq!(
        ChangeSummary::default().generated_subject(),
        "Change definitions"
    );
}

#[test]
fn files_name_the_workflows_they_touch() {
    let summary = ChangeSummary::default().with_files(vec![
        (
            "workflows/review/workflow.toml".into(),
            FileChange::Modified,
        ),
        ("workflows/review/prompt.md".into(), FileChange::Added),
        ("documents/notes.md".into(), FileChange::Added),
    ]);
    assert_eq!(summary.workflows_touched, ["review"]);
    assert_eq!(summary.row_text(), "touches 1 workflow");
    let documents =
        ChangeSummary::default().with_files(vec![("documents/notes.md".into(), FileChange::Added)]);
    assert_eq!(documents.row_text(), "changes 1 file");
}

#[test]
fn a_depends_on_edge_is_counted_with_its_target_id() {
    let master = tree(&[("tasks/a", ""), ("tasks/b", "")]);
    let new = tree(&[("tasks/a", &depends(&["b"])), ("tasks/b", "")]);
    let summary = summarize(&master, &new);
    assert_eq!(
        summary.edges_added,
        [EdgeChange {
            task: "a".to_string(),
            kind: EdgeKind::DependsOn,
            target: "b".to_string(),
        }]
    );
    assert_eq!(summary.row_text(), "adds 1 edge");
    assert_eq!(EdgeKind::DependsOn.display(), "depends-on");
    assert_eq!(summarize(&new, &master).row_text(), "removes 1 edge");
}

fn mentions_of(summary: &ChangeSummary) -> Vec<&Finding> {
    summary
        .findings
        .iter()
        .filter(|finding| matches!(finding, Finding::UnlinkedMention { .. }))
        .collect()
}

#[test]
fn a_mention_without_an_edge_is_a_finding_and_the_change_still_lands() {
    let master = tree(&[("tasks/a", ""), ("tasks/b", "")]);
    let new = tree(&[
        ("tasks/a", &todo("t1", "wait for b to finish")),
        ("tasks/b", ""),
    ]);
    let summary = summarize(&master, &new);
    assert_eq!(
        summary.findings,
        [Finding::UnlinkedMention {
            task: "a".to_string(),
            todo: Some("t1".to_string()),
            target: "b".to_string(),
            matched: "b".to_string(),
        }]
    );
    assert!(summary.findings[0].text().contains("a mentions b"));
    assert!(matches!(
        crate::checks::no_cycle(&new, &summary),
        crate::checks::CheckOutcome::Pass
    ));
    assert_eq!(summary.row_text(), "changes todos of 1; 1 warning");
}

#[test]
fn a_mention_of_itself_an_ancestor_or_a_descendant_is_never_a_finding() {
    let master = tree(&[("tasks/a", ""), ("tasks/a/tasks/c", "")]);
    let new = tree(&[
        ("tasks/a", &todo("t1", "see a and c and top")),
        ("tasks/a/tasks/c", &todo("t2", "part of a and top and c")),
    ]);
    assert!(summarize(&master, &new).findings.is_empty());
}

#[test]
fn a_mark_on_the_todo_or_the_task_silences_a_mention() {
    let master = tree(&[("tasks/a", ""), ("tasks/b", "")]);
    let marked_todo = format!(
        "{}not_a_dependency = [\"b\"]\n",
        todo("t1", "wait for b to finish")
    );
    let new = tree(&[("tasks/a", &marked_todo), ("tasks/b", "")]);
    assert!(summarize(&master, &new).findings.is_empty());

    let marked_task = format!(
        "not_a_dependency = [\"b\"]\n{}",
        todo("t1", "wait for b to finish")
    );
    let new = tree(&[("tasks/a", &marked_task), ("tasks/b", "")]);
    assert!(summarize(&master, &new).findings.is_empty());

    let other_mark = format!("{}not_a_dependency = [\"zzz\"]\n", todo("t1", "wait for b"));
    let new = tree(&[("tasks/a", &other_mark), ("tasks/b", "")]);
    assert_eq!(mentions_of(&summarize(&master, &new)).len(), 1);
}

#[test]
fn an_edge_in_either_direction_silences_a_mention() {
    let master = tree(&[("tasks/a", ""), ("tasks/b", "")]);
    let text = todo("t1", "wait for b to finish");
    let forward = tree(&[
        ("tasks/a", &format!("{}{text}", depends(&["b"]))),
        ("tasks/b", ""),
    ]);
    assert!(mentions_of(&summarize(&master, &forward)).is_empty());
    let backward = tree(&[("tasks/a", &text), ("tasks/b", &depends(&["a"]))]);
    assert!(mentions_of(&summarize(&master, &backward)).is_empty());
}

#[test]
fn findings_cover_only_added_or_redefined_tasks() {
    let text = todo("t1", "wait for b to finish");
    let master = tree(&[("tasks/a", &text), ("tasks/b", ""), ("tasks/c", "")]);
    let new = tree(&[
        ("tasks/a", &text),
        ("tasks/b", ""),
        ("tasks/c", "areas = [\"x\"]\n"),
    ]);
    assert!(summarize(&master, &new).findings.is_empty());
}

#[test]
fn an_edge_against_the_order_sharing_an_area_is_a_warning_naming_the_tag() {
    let kids = |a: &str, b: &str, a1: &str, b1: &str| {
        tree(&[
            ("tasks/a", a),
            ("tasks/b", b),
            ("tasks/a/tasks/a1", a1),
            ("tasks/b/tasks/b1", b1),
        ])
    };
    let x = "areas = [\"x\"]\n";
    let master = kids(x, x, "", "");
    let new = kids(x, x, &depends(&["b1"]), "");
    let summary = summarize(&master, &new);
    assert_eq!(
        summary.findings,
        [Finding::AgainstOrder {
            from: "a / a1".to_string(),
            to: "b / b1".to_string(),
            tag: "x".to_string(),
        }]
    );
    assert_eq!(
        summary.findings[0].text(),
        "a / a1 depends on b / b1, which is later in the order and shares area `x`; it runs only through the area-order rule"
    );
    assert_eq!(summary.row_text(), "adds 1 edge; 1 warning");

    let same_order = kids(x, x, "", &depends(&["a1"]));
    assert!(summarize(&master, &same_order).findings.is_empty());

    let other_tag = kids(x, "areas = [\"y\"]\n", &depends(&["b1"]), "");
    assert!(summarize(&master, &other_tag).findings.is_empty());

    let no_tag = kids("", "", &depends(&["b1"]), "");
    assert!(summarize(&master, &no_tag).findings.is_empty());

    let siblings = tree(&[
        ("tasks/a", x),
        ("tasks/b", &format!("{x}{}", depends(&["a"]))),
    ]);
    let before = tree(&[("tasks/a", x), ("tasks/b", x)]);
    assert!(summarize(&before, &siblings).findings.is_empty());
}

#[test]
fn warnings_are_counted_in_the_row_text() {
    let mut summary = ChangeSummary::default();
    summary.findings = vec![
        Finding::AgainstOrder {
            from: "a".into(),
            to: "b".into(),
            tag: "x".into()
        };
        2
    ];
    assert_eq!(summary.row_text(), "2 warnings");
}
