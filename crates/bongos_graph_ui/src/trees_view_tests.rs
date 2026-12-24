//! `repository: show trees`: the lines list both repositories with branch, worktree state, lane
//! tree, run tree and merge state; the git state of a real worktree counts changed files and the
//! distance from its base. Git runs with an isolated home and no global config.

use std::fs;
use std::path::{Path, PathBuf};

use bongos_workflow::worktrees::Git;
use tempfile::TempDir;

use crate::trees_view::{GitState, TreeFacts, git_state, lines_of, merge_state, with_git_state};

fn temp() -> TempDir {
    let base = std::env::var_os("TMPDIR")
        .map(PathBuf::from)
        .filter(|path| path != Path::new("/tmp"));
    match base {
        Some(base) => TempDir::new_in(base).unwrap(),
        None => TempDir::new().unwrap(),
    }
}

fn git_in(home: &Path) -> Git {
    Git::new("git")
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
}

fn facts(repo: &str, merge: &str) -> TreeFacts {
    TreeFacts {
        repo: repo.to_string(),
        checkout: Some(PathBuf::from(format!("/code/{repo}"))),
        branch: Some("task/ship".to_string()),
        base: Some("main".to_string()),
        worktree: Some(PathBuf::from(format!("/wt/{repo}"))),
        worktree_state: Some(GitState {
            changed: 3,
            ahead: 2,
            behind: 0,
        }),
        lane_tree: Some(PathBuf::from(format!("/lane/{repo}"))),
        run_tree: Some((PathBuf::from(format!("/run/{repo}")), "run-1".to_string())),
        merge: merge.to_string(),
    }
}

#[test]
fn the_view_lists_both_repositories_with_branch_and_state() {
    let lines = lines_of("ship", &[facts("app", "merged"), facts("docs", "failed")]);
    let text: Vec<&str> = lines.iter().map(|line| line.text.as_str()).collect();
    assert_eq!(text[0], "Trees of ship");
    assert!(text.contains(&"app"));
    assert!(text.contains(&"docs"));
    assert_eq!(
        text.iter()
            .filter(|l| l.contains("branch: task/ship  base: main"))
            .count(),
        2
    );
    assert!(text.contains(&"  worktree: /wt/docs  3 changed, ahead 2, behind 0"));
    assert!(text.contains(&"  lane tree: /lane/app"));
    assert!(text.contains(&"  run tree: /run/docs (run-1)"));
    assert!(text.contains(&"  merge: merged"));
    assert!(text.contains(&"  merge: failed"));
    let opens: Vec<&PathBuf> = lines.iter().filter_map(|l| l.path.as_ref()).collect();
    assert!(opens.contains(&&PathBuf::from("/wt/app")));
}

#[test]
fn the_git_state_counts_changes_and_distance_from_the_base() {
    let temp = temp();
    let root = temp.path().canonicalize().unwrap();
    let home = root.join("home");
    fs::create_dir_all(&home).unwrap();
    let git = git_in(&home);
    let repo = root.join("app");
    fs::create_dir_all(&repo).unwrap();
    futures::executor::block_on(async {
        git.run(&repo, &["init", "-q", "-b", "main"]).await.unwrap();
        fs::write(repo.join("a.txt"), "1\n").unwrap();
        git.run(&repo, &["add", "a.txt"]).await.unwrap();
        git.run(&repo, &["commit", "-q", "-m", "base"])
            .await
            .unwrap();
        git.run(&repo, &["checkout", "-q", "-b", "task"])
            .await
            .unwrap();
        fs::write(repo.join("b.txt"), "2\n").unwrap();
        git.run(&repo, &["add", "b.txt"]).await.unwrap();
        git.run(&repo, &["commit", "-q", "-m", "task"])
            .await
            .unwrap();
        fs::write(repo.join("c.txt"), "3\n").unwrap();
        let state = git_state(&git, &repo, Some("main")).await.unwrap();
        assert_eq!(
            state,
            GitState {
                changed: 1,
                ahead: 1,
                behind: 0
            }
        );
        let mut fact = facts("app", "merged");
        fact.worktree = Some(repo.clone());
        fact.worktree_state = None;
        let filled = with_git_state(&git, vec![fact]).await;
        assert_eq!(filled[0].worktree_state, Some(state));
    });
}

#[test]
fn a_fully_merged_task_shows_merged_for_every_repository() {
    let merged = vec!["app".to_string(), "docs".to_string()];
    // `partly_landed` is None once every repository merged.
    assert_eq!(merge_state("app", &merged, None), "merged");
    assert_eq!(merge_state("docs", &merged, None), "merged");
    assert_eq!(merge_state("wiki", &merged, None), "not merged");
    assert_eq!(merge_state("app", &[], None), "not merged");
}

#[gpui::test]
async fn the_trees_view_reports_graph_mode(cx: &mut gpui::TestAppContext) {
    let view = gpui::AppContext::new(cx, |cx| {
        crate::trees_view::TreesView::with_facts("root", &[], cx)
    });
    let mode = view.read_with(cx, |view, cx| {
        workspace::item::Item::major_mode(view, cx).map(|mode| mode.as_str().to_string())
    });
    assert_eq!(mode.as_deref(), Some("graph-mode"));
}
