//! Tests of the `merge` node in two repositories (`app`, the primary, and `docs`) over real git
//! repositories in a temp dir: merges in order, a partial failure that undoes nothing, the
//! `partial` route, a retry step that merges only the failed repository, and a branch-only start
//! (a lane's) merged in both. Git runs with an isolated home and no global config.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bongos_workflow_model::definition::parse;
use bongos_workflow_model::record::{EndState, RepoMerge, replay};
use bongos_workflow_model::{Definition, Event, FailureReason, Limits, NodeKey, RunState};
use serde_json::json;
use tempfile::TempDir;

use crate::RepoTree;
use crate::builtin_nodes::{BuiltinNode, BuiltinNodes, BuiltinStart};
use crate::builtin_run::MergeNode;
use crate::merge_repos::{check_definition, declared_repos, partly_landed};
use crate::runtime::fake::FakeRunner;
use crate::runtime::{RunBinding, RunSetup, RunSpec, Runtime};
use crate::worktrees::{Git, RunWorktree, TaskCheckout};

const RUN: &str = "01890a5d-ac96-774b-bcce-b30200000015";
const TASK: &str = "task/ship";
const RUN_BRANCH: &str = "task/ship-run-00000015-1";

fn temp() -> TempDir {
    let base = std::env::var_os("TMPDIR")
        .map(PathBuf::from)
        .filter(|path| path != Path::new("/tmp"));
    match base {
        Some(base) => TempDir::new_in(base).unwrap(),
        None => TempDir::new().unwrap(),
    }
}

struct World {
    _temp: TempDir,
    root: PathBuf,
    git: Git,
}

fn world() -> World {
    let temp = temp();
    // Git reports canonical paths; the temporary directory may sit behind a symlink.
    let root = temp.path().canonicalize().unwrap();
    let home = root.join("home");
    fs::create_dir_all(&home).unwrap();
    let git = Git::new("git")
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com");
    World {
        _temp: temp,
        root,
        git,
    }
}

/// One repository: its primary checkout, and the run's tree on the run branch made from the
/// task branch.
struct Repo {
    main: PathBuf,
    run_tree: PathBuf,
    run_git_dir: PathBuf,
}

impl World {
    fn git(&self, dir: &Path, args: &[&str]) -> String {
        futures::executor::block_on(self.git.run(dir, args)).unwrap()
    }

    fn commit(&self, dir: &Path, file: &str, text: &str) {
        fs::write(dir.join(file), text).unwrap();
        self.git(dir, &["add", file]);
        self.git(dir, &["commit", "-q", "-m", file]);
    }

    /// The repository `name`: `base.txt` on `main`, the task branch from it, and a run tree with
    /// one commit of `<name>.txt`. With `task_tree` the primary checkout has the task branch out
    /// (the task's own tree); without it the task branch is checked out nowhere (branch-only).
    fn repo(&self, name: &str, task_tree: bool) -> Repo {
        let main = self.root.join(name);
        fs::create_dir_all(&main).unwrap();
        self.git(&main, &["init", "-q", "-b", "main"]);
        self.commit(&main, "base.txt", "base\n");
        self.git(&main, &["branch", TASK]);
        if task_tree {
            self.git(&main, &["checkout", "-q", TASK]);
        }
        let run_tree = self.root.join("runs").join(name);
        let path = run_tree.to_string_lossy().into_owned();
        self.git(
            &main,
            &["worktree", "add", "-q", "-b", RUN_BRANCH, &path, TASK],
        );
        self.commit(&run_tree, &format!("{name}.txt"), name);
        let run_git_dir = PathBuf::from(self.git(
            &run_tree,
            &["rev-parse", "--path-format=absolute", "--git-dir"],
        ))
        .canonicalize()
        .unwrap();
        Repo {
            main,
            run_tree,
            run_git_dir,
        }
    }

    fn head(&self, repo: &Repo, reference: &str) -> String {
        self.git(&repo.main, &["rev-parse", reference])
    }

    fn merge_node(&self) -> MergeNode {
        MergeNode::new(self.git.clone())
    }
}

/// A run of a task in `app` and `docs`. With `task_trees` each repository has the task's own
/// tree (a hand start); without, the task branch is out nowhere (a lane's branch-only start).
fn binding(world: &World, app: &Repo, docs: &Repo, task_trees: bool) -> RunBinding {
    let tree = |repo: &str, path: &Path| RepoTree {
        repo: repo.to_string(),
        path: path.to_path_buf(),
        branch: RUN_BRANCH.to_string(),
    };
    let attempt_dir = world.root.join("task/runs").join(RUN).join("attempts/1");
    RunBinding {
        workflow: "ship".to_string(),
        task_id: "ship".to_string(),
        task_dir: world.root.join("task"),
        run_dir: world.root.join("task/runs").join(RUN),
        attempt_dir,
        worktree: RunWorktree {
            run_dir: world.root.join("runs"),
            path: app.run_tree.clone(),
            branch: RUN_BRANCH.to_string(),
            git_dir: app.run_git_dir.clone(),
        },
        checkout: TaskCheckout {
            slug: "ship".to_string(),
            worktree: task_trees.then(|| app.main.clone()),
            branch: Some(TASK.to_string()),
        },
        inputs: Vec::new(),
        setup: RunSetup {
            trees: vec![tree("app", &app.run_tree), tree("docs", &docs.run_tree)],
            repositories: vec!["app".to_string(), "docs".to_string()],
            repos: if task_trees {
                vec![RepoTree {
                    repo: "docs".to_string(),
                    path: docs.main.clone(),
                    branch: TASK.to_string(),
                }]
            } else {
                Vec::new()
            },
            ..RunSetup::default()
        },
    }
}

/// A workflow whose start is the merge node with `with`, and `node` added to it.
fn definition(with: &str, node: &str) -> Definition {
    parse(&format!(
        r#"
schema = 1
name = "ship"
start = "merge"

[nodes.merge]
kind = "program"
use = "merge"
with = {with}
{node}

[ends.done]
kind = "success"

[ends.fixup]
kind = "failure"
reason = "a repository did not merge"
"#
    ))
    .unwrap()
}

const PLAIN: &str = r#"output = { result = { type = "choice", values = ["merged"] } }
routes = [{ to = "done" }]"#;

const PARTIAL_ROUTE: &str = r#"output = { result = { type = "choice", values = ["merged", "partial"] }, merged = { type = "list", of = "text", optional = true }, failed = { type = "text", optional = true } }
routes = [
  { when = { result = "merged" }, to = "done" },
  { when = { result = "partial" }, to = "fixup" },
]"#;

fn start(
    node: &MergeNode,
    definition: &Definition,
    state: &RunState,
    binding: &RunBinding,
    try_number: u32,
) -> Result<(), bongos_workflow_model::Failure> {
    node.start(BuiltinStart {
        run: RUN,
        definition,
        state,
        key: &NodeKey::new("merge", 1),
        try_number,
        binding: Some(binding),
        facts: crate::runtime::RunFacts::default(),
        permit: Default::default(),
        mode: Default::default(),
        unattended_approvals: false,
    })
}

fn merged_repos(events: &[(String, Event)]) -> Vec<String> {
    events
        .iter()
        .map(|(run, event)| {
            assert_eq!(run, RUN);
            match event {
                Event::RepoMerged { key, repo, .. } => {
                    assert_eq!(*key, NodeKey::new("merge", 1));
                    repo.clone()
                }
                other => panic!("not a merge: {other:?}"),
            }
        })
        .collect()
}

/// `docs` changes `base.txt` on both the task branch and the run branch.
fn conflict_in_docs(world: &World, docs: &Repo) {
    world.commit(&docs.main, "base.txt", "task side\n");
    world.commit(&docs.run_tree, "base.txt", "run side\n");
}

#[test]
fn app_merges_and_docs_conflicts_fails_partly_merged_and_undoes_nothing() {
    let world = world();
    let app = world.repo("app", true);
    let docs = world.repo("docs", true);
    conflict_in_docs(&world, &docs);
    let docs_task = world.head(&docs, TASK);
    let node = world.merge_node();
    let binding = binding(&world, &app, &docs, true);
    start(
        &node,
        &definition("{}", PLAIN),
        &RunState::default(),
        &binding,
        1,
    )
    .unwrap();

    let failure = node.wait_finished(1).remove(0).outcome.unwrap_err();
    assert_eq!(failure.reason, FailureReason::PartlyMerged);
    assert_eq!(
        failure.detail,
        "app merged, docs failed (conflict in base.txt)"
    );
    assert_eq!(
        failure.to_string(),
        "partly merged at merge#1: app merged, docs failed (conflict in base.txt)"
    );
    // app's merge stands; docs is as it was, with nothing half done.
    assert_eq!(world.head(&app, TASK), world.head(&app, RUN_BRANCH));
    assert!(app.main.join("app.txt").is_file());
    assert_eq!(world.head(&docs, TASK), docs_task);
    assert_eq!(world.git(&docs.main, &["status", "--porcelain"]), "");
    let events = node.take_events();
    assert_eq!(merged_repos(&events), ["app"]);
    let Event::RepoMerged { head, .. } = &events[0].1 else {
        unreachable!()
    };
    assert_eq!(*head, world.head(&app, TASK));
    assert!(node.take_events().is_empty());
}

/// Ticks until the merge try is in flight, waits for it to end (the `tries`-th try of the node),
/// then ticks until the run ended.
fn run_try(runtime: &mut Runtime<FakeRunner>, node: &MergeNode, tries: usize) -> RunState {
    for _ in 0..10 {
        if !runtime.in_flight(RUN).is_empty() {
            break;
        }
        runtime.tick();
    }
    assert!(
        !runtime.in_flight(RUN).is_empty(),
        "{:#?}",
        runtime.events(RUN)
    );
    node.wait_ended(tries);
    for _ in 0..10 {
        runtime.tick();
        let state = runtime.state(RUN).unwrap();
        if state.ended.is_some() {
            return state;
        }
    }
    panic!("the run did not end: {:#?}", runtime.events(RUN));
}

#[test]
fn a_retry_step_merges_only_the_repository_that_failed() {
    let world = world();
    let app = world.repo("app", true);
    let docs = world.repo("docs", true);
    conflict_in_docs(&world, &docs);
    let node = Arc::new(world.merge_node());
    let builtins = BuiltinNodes::default();
    builtins.insert("merge", node.clone());
    let binding = binding(&world, &app, &docs, true);
    fs::create_dir_all(&binding.attempt_dir).unwrap();
    let mut runtime = Runtime::new(Limits::default(), FakeRunner::new());
    runtime.set_builtins(builtins);
    runtime
        .add(RunSpec {
            id: RUN.to_string(),
            definition: definition("{}", PLAIN),
            attempt_dir: binding.attempt_dir.clone(),
            loop_bound: 5,
        })
        .unwrap();
    runtime.bind(RUN, binding);
    let key = NodeKey::new("merge", 1);

    // The first try: app merges, docs conflicts, and the run fails "partly merged".
    let state = run_try(&mut runtime, &node, 1);
    let (end, failure) = state.ended.clone().unwrap();
    assert_eq!(end, EndState::Failed);
    let failure = failure.unwrap();
    assert_eq!(failure.reason, FailureReason::PartlyMerged);
    assert!(
        failure
            .detail
            .starts_with("app merged, docs failed (conflict in base.txt)"),
        "{failure:?}"
    );
    // The merge of app is recorded before the try's finish.
    let events = runtime.events(RUN).unwrap();
    let merged_at = events
        .iter()
        .position(|event| matches!(event, Event::RepoMerged { repo, .. } if repo == "app"))
        .unwrap();
    let finished_at = events
        .iter()
        .position(|event| matches!(event, Event::NodeFinished { .. }))
        .unwrap();
    assert!(merged_at < finished_at, "{events:#?}");
    let app_merged = world.head(&app, TASK);
    assert_eq!(
        state.repos_merged[&key],
        [RepoMerge {
            repo: "app".to_string(),
            head: app_merged.clone(),
        }]
    );

    // Resolved: docs's run branch takes the task side. Meanwhile app's run branch moved on, which
    // a merge of app again would bring in.
    world.git(
        &docs.run_tree,
        &["merge", "-q", "-s", "ours", "-m", "resolve", TASK],
    );
    world.commit(&app.run_tree, "late.txt", "late\n");
    runtime.rerun(RUN, key).unwrap();
    let state = run_try(&mut runtime, &node, 2);
    assert_eq!(state.ended, Some((EndState::Succeeded, None)));
    assert_eq!(world.head(&app, TASK), app_merged, "app merged again");
    assert!(!app.main.join("late.txt").exists());
    assert_eq!(world.head(&docs, TASK), world.head(&docs, RUN_BRANCH));
    let merges: Vec<&str> = runtime
        .events(RUN)
        .unwrap()
        .iter()
        .filter_map(|event| match event {
            Event::RepoMerged { repo, .. } => Some(repo.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(merges, ["app", "docs"]);
}

#[test]
fn a_branch_only_start_in_two_repositories_merges_in_both() {
    let world = world();
    let app = world.repo("app", false);
    let docs = world.repo("docs", false);
    let node = world
        .merge_node()
        .with_checkouts(BTreeMap::from([("docs".to_string(), docs.main.clone())]));
    let binding = binding(&world, &app, &docs, false);
    start(
        &node,
        &definition("{}", PLAIN),
        &RunState::default(),
        &binding,
        1,
    )
    .unwrap();

    let result = node.wait_finished(1).remove(0).outcome.unwrap();
    assert_eq!(result, json!({ "result": "merged" }));
    for repo in [&app, &docs] {
        assert_eq!(world.head(repo, TASK), world.head(repo, RUN_BRANCH));
        // No checkout moved: each primary checkout is still on main, each run tree on its branch.
        assert_eq!(
            world.git(&repo.main, &["symbolic-ref", "--short", "HEAD"]),
            "main"
        );
        assert_eq!(
            world.git(&repo.run_tree, &["symbolic-ref", "--short", "HEAD"]),
            RUN_BRANCH
        );
    }
    assert_eq!(merged_repos(&node.take_events()), ["app", "docs"]);
}

#[test]
fn a_further_repository_with_no_trusted_git_directory_is_not_merged() {
    let world = world();
    let app = world.repo("app", false);
    let docs = world.repo("docs", false);
    let docs_task = world.head(&docs, TASK);
    // No checkout of docs is known, so its run tree's git directory cannot be trusted.
    let node = world.merge_node();
    let binding = binding(&world, &app, &docs, false);
    start(
        &node,
        &definition("{}", PLAIN),
        &RunState::default(),
        &binding,
        1,
    )
    .unwrap();

    let failure = node.wait_finished(1).remove(0).outcome.unwrap_err();
    assert_eq!(failure.reason, FailureReason::PartlyMerged);
    assert!(
        failure
            .detail
            .contains("work.repositories does not list it"),
        "{failure:?}"
    );
    assert_eq!(world.head(&docs, TASK), docs_task);
}

#[test]
fn merges_run_in_the_declared_order() {
    let world = world();
    let app = world.repo("app", true);
    let docs = world.repo("docs", true);
    let node = world.merge_node();
    let binding = binding(&world, &app, &docs, true);
    let definition = definition(r#"{ repos = ["docs", "app"] }"#, PLAIN);
    start(&node, &definition, &RunState::default(), &binding, 1).unwrap();

    assert!(node.wait_finished(1).remove(0).outcome.is_ok());
    assert_eq!(merged_repos(&node.take_events()), ["docs", "app"]);

    // A failure on the first repository merged is the merge's own failure, and nothing after it
    // is merged.
    let world = self::world();
    let app = world.repo("app", true);
    let docs = world.repo("docs", true);
    conflict_in_docs(&world, &docs);
    let node = world.merge_node();
    let binding = self::binding(&world, &app, &docs, true);
    start(&node, &definition, &RunState::default(), &binding, 1).unwrap();
    let failure = node.wait_finished(1).remove(0).outcome.unwrap_err();
    assert_eq!(failure.reason, FailureReason::MergeConflict);
    assert_eq!(failure.detail, "docs: conflict in base.txt");
    assert_ne!(world.head(&app, TASK), world.head(&app, RUN_BRANCH));
    assert!(node.take_events().is_empty());
}

#[test]
fn a_declared_partial_route_is_taken_instead_of_failing() {
    let world = world();
    let app = world.repo("app", true);
    let docs = world.repo("docs", true);
    conflict_in_docs(&world, &docs);
    let node = world.merge_node();
    let binding = binding(&world, &app, &docs, true);
    start(
        &node,
        &definition("{}", PARTIAL_ROUTE),
        &RunState::default(),
        &binding,
        1,
    )
    .unwrap();

    let result = node.wait_finished(1).remove(0).outcome.unwrap();
    assert_eq!(
        result,
        json!({ "result": "partial", "merged": ["app"], "failed": "docs: conflict in base.txt" })
    );
    assert_eq!(world.head(&app, TASK), world.head(&app, RUN_BRANCH));
    assert_eq!(merged_repos(&node.take_events()), ["app"]);
}

#[test]
fn with_repos_names_only_the_tasks_repositories() {
    let world = world();
    let app = world.repo("app", true);
    let docs = world.repo("docs", true);
    let repositories = ["app".to_string(), "docs".to_string()];
    let wiki = definition(r#"{ repos = ["app", "wiki"] }"#, PLAIN);
    let refusal = check_definition(&wiki, &repositories).unwrap_err();
    assert_eq!(
        refusal,
        "node merge: `with.repos` names wiki, which is not one of the task's repositories (app, docs)"
    );
    assert!(check_definition(&definition(r#"{ repos = ["docs"] }"#, PLAIN), &repositories).is_ok());
    assert!(check_definition(&definition("{}", PLAIN), &[]).is_ok());
    let table = |text: &str| text.parse::<toml::Table>().unwrap();
    assert!(declared_repos(&table(r#"repos = ["app", "app"]"#)).is_err());
    assert!(declared_repos(&table("repos = []")).is_err());
    assert!(declared_repos(&table("repos = 1")).is_err());

    // The node checks it again when it starts, and merges nothing.
    let node = world.merge_node();
    let binding = binding(&world, &app, &docs, true);
    let failure = start(&node, &wiki, &RunState::default(), &binding, 1).unwrap_err();
    assert_eq!(failure.reason, FailureReason::ProgramResultInvalid);
    assert!(failure.detail.contains("wiki"), "{failure:?}");
    assert_ne!(world.head(&app, TASK), world.head(&app, RUN_BRANCH));
}

#[test]
fn a_repository_merge_is_kept_by_replay_even_after_a_cancel() {
    let key = NodeKey::new("merge", 1);
    let merged = |repo: &str, head: &str| Event::RepoMerged {
        key: key.clone(),
        repo: repo.to_string(),
        head: head.to_string(),
    };
    let state = replay(&[
        Event::Created,
        merged("app", "a1"),
        Event::Cancelled,
        merged("docs", "d1"),
        merged("app", "a2"),
    ]);
    assert_eq!(state.ignored_after_end, 0);
    assert_eq!(
        state.repos_merged[&key],
        [
            RepoMerge {
                repo: "app".to_string(),
                head: "a2".to_string(),
            },
            RepoMerge {
                repo: "docs".to_string(),
                head: "d1".to_string(),
            },
        ]
    );
    let line = merged("docs", "d1").to_line();
    assert_eq!(
        serde_json::from_str::<Event>(line.trim_end()).unwrap(),
        merged("docs", "d1")
    );
}

#[test]
fn partly_landed_names_what_merged_and_what_failed() {
    let definition = definition("{}", PLAIN);
    let task = ["app".to_string(), "docs".to_string()];
    let key = NodeKey::new("merge", 1);
    let mut state = RunState::default();
    assert_eq!(partly_landed(&state, &definition, &task), None);

    state.repos_merged.insert(
        key.clone(),
        vec![RepoMerge {
            repo: "app".into(),
            head: "abc".into(),
        }],
    );
    state.ended = Some((EndState::Failed, None));
    let landed = partly_landed(&state, &definition, &task).unwrap();
    assert_eq!(landed.text(), "app merged, docs failed");
    assert!(landed.failed);

    state.ended = None;
    assert_eq!(
        partly_landed(&state, &definition, &task).unwrap().text(),
        "app merged, docs pending"
    );

    state.repos_merged.get_mut(&key).unwrap().push(RepoMerge {
        repo: "docs".into(),
        head: "def".into(),
    });
    assert_eq!(partly_landed(&state, &definition, &task), None);
}

#[test]
fn a_run_branch_with_no_commit_beyond_the_task_branch_has_nothing_to_merge() {
    let world = world();
    let app = world.repo("app", true);
    let request = crate::builtin_merge::MergeRequest {
        task_worktree: app.main.clone(),
        run_git_dir: app.run_git_dir.clone(),
        task_branch: TASK.to_string(),
        run_branch: RUN_BRANCH.to_string(),
        run_id: RUN.to_string(),
        workflow: "explain PR".to_string(),
        todo: "review".to_string(),
        style: crate::builtin_merge::MergeStyle::default(),
        job: false,
    };
    let nothing = |request: &crate::builtin_merge::MergeRequest| {
        futures::executor::block_on(crate::builtin_merge::nothing_to_merge(
            &world.git,
            request,
            &app.run_tree,
            &[],
        ))
    };
    // The run made a commit the task branch lacks: there is something to merge.
    assert!(!nothing(&request));
    // Once the task branch holds it, there is nothing left.
    world.git(&app.main, &["merge", "-q", "--ff-only", RUN_BRANCH]);
    assert!(nothing(&request));
    // A run branch that does not exist is not "nothing": the merge decides.
    let missing = crate::builtin_merge::MergeRequest {
        run_branch: "task/ship-run-missing".to_string(),
        ..request
    };
    assert!(!nothing(&missing));
}

#[test]
fn a_run_worktree_with_uncommitted_edits_has_something_to_merge() {
    let world = world();
    let app = world.repo("app", true);
    world.git(&app.main, &["merge", "-q", "--ff-only", RUN_BRANCH]);
    let request = crate::builtin_merge::MergeRequest {
        task_worktree: app.main.clone(),
        run_git_dir: app.run_git_dir.clone(),
        task_branch: TASK.to_string(),
        run_branch: RUN_BRANCH.to_string(),
        run_id: RUN.to_string(),
        workflow: "implement".to_string(),
        todo: "build".to_string(),
        style: crate::builtin_merge::MergeStyle::default(),
        job: false,
    };
    let outputs = [
        std::path::PathBuf::from("./pr-explanation.md"),
        std::path::PathBuf::from("out/review-findings.md"),
    ];
    let nothing = || {
        futures::executor::block_on(crate::builtin_merge::nothing_to_merge(
            &world.git,
            &request,
            &app.run_tree,
            &outputs,
        ))
    };
    assert!(nothing());
    // The run's own output files, at the root and in a new directory, are not edits.
    std::fs::write(app.run_tree.join("pr-explanation.md"), "# What this does\n").unwrap();
    std::fs::create_dir(app.run_tree.join("out")).unwrap();
    std::fs::write(app.run_tree.join("out/review-findings.md"), "none\n").unwrap();
    assert!(nothing());
    // An untracked file, then an edit to a tracked one: both are work the merge would lose.
    std::fs::write(app.run_tree.join("out/scratch.txt"), "new").unwrap();
    assert!(!nothing());
    std::fs::remove_file(app.run_tree.join("out/scratch.txt")).unwrap();
    assert!(nothing());
    std::fs::write(app.run_tree.join("app.txt"), "edited").unwrap();
    assert!(!nothing());
    // A run tree that is not a worktree answers false.
    assert!(!futures::executor::block_on(
        crate::builtin_merge::nothing_to_merge(
            &world.git,
            &request,
            &app.run_tree.join("gone"),
            &outputs,
        )
    ));
}

#[test]
fn a_ships_todo_or_a_merge_node_never_skips_the_merge_gate() {
    let finale = |merge_node, ship_todo| crate::task_link::Finale {
        merge_node,
        deploy_wait: false,
        ship_todo,
        merge_is_ship: true,
    };
    assert!(finale(false, false).may_skip_merge_gate());
    assert!(!finale(false, true).may_skip_merge_gate());
    assert!(!finale(true, false).may_skip_merge_gate());
}
