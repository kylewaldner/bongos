//! Tests of the run worktrees: a restart makes a new attempt with a new worktree, a run on a task
//! in several repositories gets a run worktree of each, merges naming a repository, a lane run
//! taking the trees of its job, and a lifecycle binding each attempt to its worktree. Worktrees are
//! real git worktrees of a temporary repository, with git isolated from the real configuration.

use std::fs;
use std::path::Path;
use std::sync::Arc;

use bongos_workflow_model::record::RepoTree;
use bongos_workflow_model::{Event, LaneRef, NodeKey, RunTreeRecord};

use crate::lifecycle::{
    GitWorktrees, Lifecycle, RefusalKind, RunStatus, StartContext, StartRequest, attempt_dir,
};
use crate::lifecycle_tests::real_git;
use crate::runtime::fake::FakeRunner;
use crate::test_world::*;
use crate::worktrees::Git;

#[test]
fn restart_makes_a_new_attempt_with_a_new_worktree_and_no_reused_result() {
    let mut world = World::new();
    let worktrees = real_git(&mut world);
    let mut lifecycle = Lifecycle::new(FakeRunner::new(), Box::new(worktrees), world.settings());
    lifecycle.runtime_mut().runner_mut().fail("work", 1);
    let run = world.start(&mut lifecycle, with_workflow("two")).unwrap();
    settle(&mut lifecycle);
    finish_all(&mut lifecycle);
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Failed));
    let first = lifecycle.worktree(&run).unwrap().clone();
    assert!(first.branch.ends_with("-1"), "{}", first.branch);

    write_definition(
        world.profile(),
        "two",
        SINGLE.replace("single", "two").as_str(),
    );
    let restarted = lifecycle.restart(&run, &world.dirs, None).unwrap();
    assert_eq!(restarted, run, "a restart keeps the one run record");
    let second = lifecycle.worktree(&run).unwrap().clone();
    assert_ne!(second.path, first.path);
    assert_ne!(second.branch, first.branch);
    assert!(second.branch.ends_with("-2"), "{}", second.branch);
    assert!(second.path.join("README.md").is_file());
    assert!(first.path.is_dir(), "the earlier attempt's worktree stays");
    let record = lifecycle.record(&run).unwrap();
    assert_eq!(
        record
            .attempts
            .iter()
            .map(|attempt| attempt.n)
            .collect::<Vec<_>>(),
        [1, 2]
    );
    assert_eq!(record.todo.as_ref().unwrap().name, "implement");

    // No earlier result: the new attempt starts from nothing, on the latest definition.
    let state = lifecycle.state(&run).unwrap();
    assert!(state.finished.is_empty());
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Queued));
    settle(&mut lifecycle);
    finish_all(&mut lifecycle);
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Succeeded));
    let refusal = lifecycle.restart(&run, &world.dirs, None).unwrap_err();
    assert_eq!(
        refusal.kind,
        RefusalKind::WrongState,
        "a succeeded run stays"
    );
    let first_log = attempt_dir(lifecycle.run_dir(&run).unwrap(), 1).join("events.jsonl");
    assert!(first_log.is_file());
}

/// A second real repository, `docs`, with the task's branch out in a task worktree of its own,
/// as the task's start made it; the leaf names `app` and `docs`. The task's own tree there.
fn docs_repository(world: &mut World, worktrees: &GitWorktrees) -> RepoTree {
    let repository = world.root.join("docs-repo");
    fs::create_dir_all(&repository).unwrap();
    let run = |directory: &Path, args: &[&str]| {
        futures::executor::block_on(worktrees.git.run(directory, args)).unwrap();
    };
    run(&repository, &["init", "-q", "-b", "main"]);
    fs::write(repository.join("GUIDE.md"), "guide\n").unwrap();
    run(&repository, &["add", "GUIDE.md"]);
    run(&repository, &["commit", "-q", "-m", "initial"]);
    let task_worktree = world.root.join("docs-task");
    run(
        &repository,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            TASK_BRANCH,
            &task_worktree.to_string_lossy(),
        ],
    );
    let file = world.leaf_file();
    file.repository = Some("app".to_string());
    file.repositories = vec!["app".to_string(), "docs".to_string()];
    RepoTree {
        repo: "docs".to_string(),
        path: task_worktree,
        branch: TASK_BRANCH.to_string(),
    }
}

impl World {
    fn start_in_repos(
        &self,
        lifecycle: &mut Lifecycle<FakeRunner>,
        request: StartRequest,
        repos: Vec<RepoTree>,
    ) -> Result<String, crate::lifecycle::Refusal> {
        let context = StartContext {
            tree: &self.tree,
            active_run: None,
            checks: &self.checks,
            definition_commit: None,
            definitions: None,
            repos,
        };
        lifecycle.start(request, &self.dirs, &context)
    }
}

fn checked_out(worktrees: &GitWorktrees, tree: &Path) -> String {
    futures::executor::block_on(worktrees.git.run(tree, &["branch", "--show-current"])).unwrap()
}

#[test]
fn a_run_on_a_task_in_two_repositories_gets_a_run_worktree_of_each_and_a_restart_new_ones() {
    let mut world = World::new();
    let worktrees = real_git(&mut world);
    let docs = docs_repository(&mut world, &worktrees);
    let git = GitWorktrees {
        git: worktrees.git.clone(),
        free_space: Arc::new(|_| None),
    };
    let mut lifecycle = Lifecycle::new(FakeRunner::new(), Box::new(worktrees), world.settings());
    lifecycle.runtime_mut().runner_mut().fail("work", 1);
    let run = world
        .start_in_repos(&mut lifecycle, with_workflow("two"), vec![docs.clone()])
        .unwrap();

    let primary = lifecycle.worktree(&run).unwrap().clone();
    let record = lifecycle.record(&run).unwrap().clone();
    assert_eq!(record.repos, std::slice::from_ref(&docs));
    let first = record.attempts[0].trees.clone();
    assert_eq!(first.len(), 2);
    assert_eq!(
        first[0],
        RepoTree {
            repo: "app".to_string(),
            path: primary.path.clone(),
            branch: primary.branch.clone(),
        }
    );
    assert_eq!(first[1].repo, "docs");
    assert_ne!(
        first[1].path, docs.path,
        "a run worktree, not the task's own"
    );
    assert_eq!(
        first[1].branch, primary.branch,
        "the run branch has one name"
    );
    assert_eq!(checked_out(&git, &first[1].path), first[1].branch);
    assert!(first[1].path.join("GUIDE.md").is_file());
    assert_eq!(lifecycle.binding(&run).unwrap().setup.trees, first);

    // A restart makes a fresh run worktree of each repository; the earlier ones stay.
    settle(&mut lifecycle);
    finish_all(&mut lifecycle);
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Failed));
    lifecycle.restart(&run, &world.dirs, None).unwrap();
    let record = lifecycle.record(&run).unwrap().clone();
    let second = record.attempts[1].trees.clone();
    assert_eq!(second.len(), 2);
    assert_eq!(second[0].path, lifecycle.worktree(&run).unwrap().path);
    assert_ne!(second[1].path, first[1].path);
    assert!(second[1].branch.ends_with("-2"), "{}", second[1].branch);
    assert_eq!(checked_out(&git, &second[1].path), second[1].branch);
    assert!(first[1].path.is_dir(), "the earlier attempt's tree stays");
    assert_eq!(lifecycle.binding(&run).unwrap().setup.trees, second);
}

/// A workflow whose merge node merges the repositories `repos` names.
fn merging(repos: &str) -> String {
    format!(
        r#"
schema = 1
name = "merging"
start = "merge"

[nodes.merge]
kind = "program"
use = "merge"
with = {{ repos = {repos} }}
output = {{ result = {{ type = "choice", values = ["merged"] }} }}
routes = [{{ to = "done" }}]

[ends.done]
kind = "success"
"#
    )
}

#[test]
fn a_merge_naming_a_repository_the_task_does_not_list_is_refused_at_start() {
    let mut world = World::new();
    let worktrees = real_git(&mut world);
    let docs = docs_repository(&mut world, &worktrees);
    let mut lifecycle = Lifecycle::new(FakeRunner::new(), Box::new(worktrees), world.settings());
    write_definition(world.profile(), "merging", &merging(r#"["app", "wiki"]"#));
    let refusal = world
        .start_in_repos(&mut lifecycle, with_workflow("merging"), vec![docs.clone()])
        .unwrap_err();
    assert_eq!(refusal.kind, RefusalKind::Invalid);
    assert!(
        refusal.message.contains(
            "`with.repos` names wiki, which is not one of the task's repositories (app, docs)"
        ),
        "{refusal:?}"
    );
    assert!(lifecycle.active_run(LEAF).is_none());

    // The task's own repositories in any order start, and the run knows them in the task's order.
    write_definition(world.profile(), "merging", &merging(r#"["docs", "app"]"#));
    let run = world
        .start_in_repos(&mut lifecycle, with_workflow("merging"), vec![docs.clone()])
        .unwrap();
    let setup = lifecycle.binding(&run).unwrap().setup;
    assert_eq!(setup.repositories, ["app", "docs"]);
    assert_eq!(setup.repos, [docs]);
}

#[test]
fn a_run_on_a_task_in_one_repository_records_no_trees() {
    let world = World::new();
    let mut lifecycle = world.lifecycle();
    let run = world
        .start(&mut lifecycle, with_workflow("single"))
        .unwrap();
    let record = lifecycle.record(&run).unwrap();
    assert!(record.repos.is_empty());
    assert!(record.attempts[0].trees.is_empty());
    let text = fs::read_to_string(lifecycle.run_dir(&run).unwrap().join("run.toml")).unwrap();
    for written in ["[[attempts.trees]]", "trees = ", "[[repos]]", "repos = "] {
        assert!(!text.contains(written), "{written}: {text}");
    }
    assert!(lifecycle.binding(&run).unwrap().setup.trees.is_empty());
}

#[test]
fn a_task_worktree_missing_in_a_further_repository_refuses_the_start() {
    let mut world = World::new();
    let worktrees = real_git(&mut world);
    let docs = docs_repository(&mut world, &worktrees);
    let git = GitWorktrees {
        git: worktrees.git.clone(),
        free_space: Arc::new(|_| None),
    };
    let mut lifecycle = Lifecycle::new(FakeRunner::new(), Box::new(worktrees), world.settings());
    let gone = RepoTree {
        repo: "docs".to_string(),
        path: world.root.join("gone"),
        branch: TASK_BRANCH.to_string(),
    };
    let refusal = world
        .start_in_repos(&mut lifecycle, with_workflow("single"), vec![gone])
        .unwrap_err();
    assert_eq!(refusal.kind, RefusalKind::NoTaskWorktree);
    assert!(refusal.message.contains("docs"), "{}", refusal.message);

    // The tree is there but its branch is not: the primary's run worktree was made first, and
    // the refusal removes it again.
    let no_branch = RepoTree {
        branch: "task/none".to_string(),
        ..docs.clone()
    };
    let refusal = world
        .start_in_repos(&mut lifecycle, with_workflow("single"), vec![no_branch])
        .unwrap_err();
    assert!(refusal.message.contains("docs"), "{}", refusal.message);
    assert!(lifecycle.all_runs().is_empty(), "no run is recorded");

    // Nothing is left on disk: no run directory, no run worktree, no run branch, in either
    // repository.
    let task_tree = world.root.join("task-git");
    for (repository, tree) in [
        (world.root.join("repo"), &task_tree),
        (world.root.join("docs-repo"), &docs.path),
    ] {
        let runs = crate::worktrees::runs_dir(&repository, None);
        let left: Vec<_> = fs::read_dir(&runs)
            .map(|entries| entries.filter_map(Result::ok).map(|e| e.path()).collect())
            .unwrap_or_default();
        assert!(left.is_empty(), "{left:?}");
        let listing =
            futures::executor::block_on(git.git.run(tree, &["worktree", "list", "--porcelain"]))
                .unwrap();
        assert_eq!(listing.matches("worktree ").count(), 2, "{listing}");
        let branches = futures::executor::block_on(
            git.git
                .run(tree, &["branch", "--list", "--format=%(refname:short)"]),
        )
        .unwrap();
        assert!(!branches.contains("-run-"), "{branches}");
    }
}

#[test]
fn repositories_whose_tree_variables_collide_refuse_the_start() {
    let mut world = World::new();
    let file = world.leaf_file();
    file.repository = Some("app".to_string());
    file.repositories = vec![
        "app".to_string(),
        "my-app".to_string(),
        "my_app".to_string(),
    ];
    let mut lifecycle = world.lifecycle();
    let refusal = world
        .start(&mut lifecycle, with_workflow("single"))
        .unwrap_err();
    assert_eq!(refusal.kind, RefusalKind::BadRequest);
    for named in ["my-app", "my_app", "BONGOS_WORKTREE_MY_APP"] {
        assert!(refusal.message.contains(named), "{}", refusal.message);
    }
    assert!(lifecycle.all_runs().is_empty(), "no run is recorded");
    assert!(!world.root.join("runs").exists(), "no run worktree is made");
}

#[test]
fn a_lane_run_takes_the_trees_of_its_job_and_refuses_a_missing_one() {
    let world = World::new();
    let mut lifecycle = world.lifecycle();
    let lane_app = world.root.join("lane/app");
    let lane_docs = world.root.join("lane/docs");
    fs::create_dir_all(&lane_app).unwrap();
    fs::create_dir_all(&lane_docs).unwrap();
    let lane_request = |docs: &Path| StartRequest {
        lane: Some(LaneRef {
            id: "build-1".to_string(),
            kind: "build".to_string(),
        }),
        tree: RunTree::Lane {
            path: lane_app.clone(),
            common_dir: None,
            base: None,
            start: None,
            merge_into: None,
        },
        trees: vec![
            RepoTree {
                repo: "app".to_string(),
                path: lane_app.clone(),
                branch: "run-branch".to_string(),
            },
            RepoTree {
                repo: "docs".to_string(),
                path: docs.to_path_buf(),
                branch: "run-branch".to_string(),
            },
        ],
        ..with_workflow("single")
    };

    let missing = world
        .start(&mut lifecycle, lane_request(&world.root.join("lane/gone")))
        .unwrap_err();
    assert_eq!(missing.kind, RefusalKind::Io);
    assert!(missing.message.contains("docs"), "{}", missing.message);

    let run = world
        .start(&mut lifecycle, lane_request(&lane_docs))
        .unwrap();
    let primary = lifecycle.worktree(&run).unwrap().clone();
    assert_eq!(
        lifecycle.record(&run).unwrap().attempts[0].trees,
        [
            RepoTree {
                repo: "app".to_string(),
                path: lane_app.clone(),
                branch: primary.branch,
            },
            RepoTree {
                repo: "docs".to_string(),
                path: lane_docs.clone(),
                branch: "run-branch".to_string(),
            },
        ]
    );

    // Trees with no lane tree are refused before anything is made.
    let fresh = StartRequest {
        trees: vec![RepoTree {
            repo: "docs".to_string(),
            path: lane_docs,
            branch: "run-branch".to_string(),
        }],
        ..with_workflow("single")
    };
    let refusal = world.start(&mut lifecycle, fresh).unwrap_err();
    assert_eq!(refusal.kind, RefusalKind::BadRequest);
}

#[test]
fn a_lifecycle_binds_each_attempt_to_its_worktree_and_unbinds_at_a_restart() {
    use crate::dispatch_tests::Recorder;
    let world = World::new();
    let recorder = Recorder::default();
    let worktrees = DirWorktrees {
        root: world.root.join("runs"),
        error: world.worktree_error.clone(),
    };
    let mut lifecycle = Lifecycle::new(recorder.clone(), Box::new(worktrees), world.settings());
    let run = world
        .start_with(&mut lifecycle, StartRequest::new(LEAF), None)
        .unwrap();
    let first = lifecycle.worktree(&run).unwrap().clone();
    assert_eq!(
        recorder.lines(),
        vec![format!("bind {run} {}", first.path.display())]
    );

    lifecycle.restart(&run, &world.dirs, None).unwrap();
    let second = lifecycle.worktree(&run).unwrap().clone();
    assert_ne!(first.path, second.path);
    assert_eq!(
        recorder.lines()[1..],
        [
            format!("unbind {run}"),
            format!("bind {run} {}", second.path.display())
        ]
    );
}
