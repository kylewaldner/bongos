use std::sync::Arc;

use bongos_inbox_model::format::Item;
use bongos_inbox_model::maildir;
use bongos_project_repo::MachineRecordSource;
use tempfile::TempDir;

use crate::InboxDirs;
use crate::project_sources::InboxRecords;
use crate::tests::item;

fn with_target(summary: &str, target: Option<&str>) -> Item {
    Item {
        target: target.map(str::to_string),
        ..item(summary)
    }
}

/// Tasks `t1` and `t2` belong to `project-a`, `t3` to `project-b`.
fn records(root: &std::path::Path) -> InboxRecords {
    InboxRecords::new(
        InboxDirs::at(root.to_path_buf()),
        Arc::new(|project, task| match task {
            "t1" | "t2" => project == "project-a",
            "t3" => project == "project-b",
            _ => false,
        }),
    )
}

fn count(source: &InboxRecords, project: &str) -> usize {
    source.count(project)[0].1
}

#[test]
fn inbox_count_and_forget_cover_the_projects_task_targets_only() {
    let temp = TempDir::new().unwrap();
    let root = temp.path().join("inbox");
    maildir::ensure_layout(&root).unwrap();
    let mine = maildir::deliver(&root, &with_target("one", Some("task:t1"))).unwrap();
    let also_mine = maildir::deliver(&root, &with_target("two", Some("task:t2"))).unwrap();
    let other = maildir::deliver(&root, &with_target("three", Some("task:t3"))).unwrap();
    let none = maildir::deliver(&root, &with_target("four", None)).unwrap();
    let run = maildir::deliver(&root, &with_target("five", Some("run:t1"))).unwrap();
    let unknown = maildir::deliver(&root, &with_target("six", Some("task:gone"))).unwrap();

    let source = records(&root);
    assert_eq!(count(&source, "project-a"), 2);
    assert_eq!(count(&source, "project-b"), 1);
    let mut paths = source.paths("project-a");
    paths.sort();
    let mut expected = vec![mine.clone(), also_mine.clone()];
    expected.sort();
    assert_eq!(paths, expected);

    source.forget("project-a").unwrap();
    assert!(!mine.exists() && !also_mine.exists());
    for kept in [&other, &none, &run, &unknown] {
        assert!(kept.exists(), "{} was deleted", kept.display());
    }
    assert_eq!(count(&source, "project-a"), 0);
    // A rerun with nothing left succeeds.
    source.forget("project-a").unwrap();
    assert_eq!(count(&source, "project-b"), 1);
}

#[test]
fn inbox_missing_folder_counts_zero() {
    let temp = TempDir::new().unwrap();
    let source = records(&temp.path().join("no-inbox"));
    assert_eq!(count(&source, "project-a"), 0);
    assert!(source.paths("project-a").is_empty());
    source.forget("project-a").unwrap();
}
