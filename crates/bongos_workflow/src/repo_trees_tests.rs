use std::path::PathBuf;

use bongos_graph_model::repos::{RepoWork, repo_key};
use bongos_workflow_model::record::RepoTree;

use super::{sources_from_rows, worktree_variable};
use crate::lifecycle::RefusalKind;

#[test]
fn the_variable_of_a_repository_is_its_name_upper_cased_with_other_characters_as_underscores() {
    assert_eq!(worktree_variable("docs"), "BONGOS_WORKTREE_DOCS");
    assert_eq!(
        worktree_variable("web-app.v2"),
        "BONGOS_WORKTREE_WEB_APP_V2"
    );
    assert_eq!(worktree_variable("Ünï"), "BONGOS_WORKTREE__N_");
}

fn row(branch: &str, worktree: Option<&str>) -> toml::Value {
    toml::Value::try_from(RepoWork {
        branch: branch.to_string(),
        base: "main".to_string(),
        base_sha: "0123".to_string(),
        worktree: worktree.map(PathBuf::from),
    })
    .unwrap()
}

#[test]
fn the_sources_of_further_repositories_come_from_their_rows() {
    let extra = vec!["docs".to_string(), "wiki".to_string()];
    let sources = sources_from_rows("t-1", &extra, |key| {
        Ok(match key {
            k if k == repo_key("t-1", "docs") => Some(row("feature", Some("/w/docs"))),
            k if k == repo_key("t-1", "wiki") => Some(row("feature", Some("/w/wiki"))),
            _ => None,
        })
    })
    .unwrap();
    assert_eq!(
        sources,
        vec![
            RepoTree {
                repo: "docs".to_string(),
                path: "/w/docs".into(),
                branch: "feature".to_string(),
            },
            RepoTree {
                repo: "wiki".to_string(),
                path: "/w/wiki".into(),
                branch: "feature".to_string(),
            },
        ]
    );
}

#[test]
fn a_further_repository_with_no_row_or_no_worktree_is_refused() {
    let extra = vec!["docs".to_string()];
    let missing = sources_from_rows("t-1", &extra, |_| Ok(None)).unwrap_err();
    assert_eq!(missing.kind, RefusalKind::NoTaskWorktree);
    assert!(missing.message.contains("docs"), "{}", missing.message);

    let branch_only =
        sources_from_rows("t-1", &extra, |_| Ok(Some(row("feature", None)))).unwrap_err();
    assert_eq!(branch_only.kind, RefusalKind::NoTaskWorktree);
    assert!(
        branch_only.message.contains("cut the branch alone"),
        "{}",
        branch_only.message
    );
}

#[test]
fn a_task_in_one_repository_has_no_sources() {
    assert_eq!(
        sources_from_rows("t-1", &[], |_| panic!("no row is read")).unwrap(),
        Vec::new()
    );
}
