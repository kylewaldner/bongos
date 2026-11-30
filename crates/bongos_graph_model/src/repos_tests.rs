use std::path::PathBuf;

use bongos_work_model::TaskFile;

use crate::repos::{RepoWork, naming_problems, repo_key, repositories_of, task_repositories};

fn file(extra: &str) -> TaskFile {
    toml::from_str(&format!(
        "schema = 1\nid = \"t\"\ngoal = \"Goal\"\nkind = \"pr-ship\"\nstatus = \"open\"\n\
         created = 2026-01-01T10:00:00Z\n{extra}"
    ))
    .expect("the task parses")
}

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|name| name.to_string()).collect()
}

#[test]
fn the_list_wins_then_the_single_repository_then_none() {
    assert_eq!(
        task_repositories(&file(
            "repository = \"app\"\nrepositories = [\"app\", \"docs\"]\n"
        )),
        ["app", "docs"]
    );
    assert_eq!(
        task_repositories(&file("repositories = [\"app\", \"docs\"]\n")),
        ["app", "docs"]
    );
    assert_eq!(task_repositories(&file("repository = \"app\"\n")), ["app"]);
    assert!(task_repositories(&file("")).is_empty());
    assert_eq!(repositories_of(Some("app"), &[]), ["app"]);
}

#[test]
fn repository_must_be_the_first_of_the_list_and_names_are_listed_once() {
    let list = names(&["app", "docs"]);
    assert!(naming_problems(Some("app"), &list).is_empty());
    assert!(naming_problems(None, &list).is_empty());
    assert!(naming_problems(Some("web"), &[]).is_empty());
    assert_eq!(
        naming_problems(Some("docs"), &list),
        ["repository docs must be the first of repositories (app)"]
    );
    assert_eq!(
        naming_problems(None, &names(&["app", "docs", "app"])),
        ["repositories names app twice"]
    );
}

#[test]
fn a_row_round_trips_through_toml_under_its_key() {
    assert_eq!(repo_key("t1", "docs"), "t1/docs");
    for row in [
        RepoWork {
            branch: "backfill".to_string(),
            base: "main".to_string(),
            base_sha: "abc".to_string(),
            worktree: Some(PathBuf::from("/trees/docs/backfill")),
        },
        RepoWork {
            branch: "backfill".to_string(),
            base: "main".to_string(),
            base_sha: "abc".to_string(),
            worktree: None,
        },
    ] {
        let value = toml::Value::try_from(&row).unwrap();
        assert_eq!(value.try_into::<RepoWork>().unwrap(), row);
    }
}
