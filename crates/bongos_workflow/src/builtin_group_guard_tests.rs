//! Tests of the `group-finish-guard` built-in: a bare git remote in a unique temporary directory
//! whose group branch holds what landed, a clone of it as the group's trusted checkout, and the
//! group's steps read from an in-memory tree as the fresh read gives them. Leaves land directly (a
//! merge commit on the group branch, recorded as `landed`) or by their own pull request into the
//! group branch (the pull request watch records `landed` at its merge commit).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use bongos_project_repo::{
    AuthoritySystem, EngineEnvironment, FetchedMain, Fresh, Git, HandoffSide, LandingRoute,
    LedgerAppend, LocalAuthority, Location, MAIN_BRANCH, Missing, ProjectRepo, RecordWrite,
    RefreshReport, RemoteLanding, RemoteLock, RemoteMain, SharedLocks, SharedState, SharedWrites,
    StateApplyHooks, StateError, StateHandle, StateStore, Swapped, Versioned,
};
use bongos_project_repo_model::TaskStateRecord;
use bongos_project_repo_model::authority::{
    AuthorityRecord, EngineId, Provenance, RecordKey, RetryPolicy,
};
use bongos_project_repo_model::checks::LiveSource;
use bongos_work::group_store::{GroupStore, group_record_key, record_body};
use bongos_work::pr_watch::{Verdict, record};
use bongos_work_model::fixtures::{ctx, file_mut, find, group, id_of, leaf, pr_ship, tree, update};
use bongos_work_model::groups::{self, GroupRecord};
use bongos_work_model::groups::{GroupRunId, Phase};
use bongos_work_model::store::{Task, WorkTree};
use bongos_work_model::{
    Extra, GroupBranch, Landed, ResultKind, ResultState, Status, TaskFile, TaskResult,
};
use bongos_workflow_model::definition::parse;
use bongos_workflow_model::{Failure, FailureReason, NodeKey, RunState};
use serde_json::Value;
use tempfile::TempDir;

use crate::builtin_group_guard::{
    GroupGuardNode, GroupRead, GroupSteps, GuardStep, MergeCommitOf, NO_LANDED_STEPS, StepResults,
    group_steps, project_steps_with, refusal, unresolved_landing,
};
use crate::builtin_nodes::{BuiltinNode, BuiltinStart};
use crate::runtime::{RunBinding, RunSetup, TaskSource};
use crate::worktrees::{RunWorktree, TaskCheckout};

const RUN: &str = "01890a5d-ac96-774b-bcce-b30200000013";
const GROUP: &str = "group/feature";

/// Runs git in `dir` with no user or system configuration and returns its trimmed output; panics
/// when it fails.
// Blocking is fine here: the fixtures are made before the steps of a test.
#[allow(clippy::disallowed_methods)]
fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .expect("git runs");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

struct World {
    _temp: TempDir,
    base: PathBuf,
    seed: PathBuf,
    checkout: PathBuf,
}

impl World {
    /// A remote whose `main` and group branch hold one commit, a seed clone that writes to it,
    /// and a clone of it as the group's checkout.
    fn new() -> Self {
        let temp = TempDir::new().unwrap();
        let base = std::fs::canonicalize(temp.path()).unwrap();
        let remote = base.join("remote.git");
        let seed = base.join("seed");
        git(&base, &["init", "-q", "--bare", "-b", "main", "remote.git"]);
        std::fs::create_dir_all(&seed).unwrap();
        git(&seed, &["init", "-q", "-b", "main"]);
        std::fs::write(seed.join("base.txt"), "base\n").unwrap();
        git(&seed, &["add", "base.txt"]);
        git(&seed, &["commit", "-q", "-m", "first"]);
        let url = format!("file://{}", remote.display());
        git(&seed, &["remote", "add", "origin", &url]);
        git(&seed, &["push", "-q", "origin", "main"]);
        git(
            &seed,
            &["push", "-q", "origin", &format!("main:refs/heads/{GROUP}")],
        );
        git(&base, &["clone", "-q", &url, "checkout"]);
        Self {
            _temp: temp,
            checkout: base.join("checkout"),
            base,
            seed,
        }
    }

    /// Commits `file` on a side branch `name` cut from `from` and pushes it; its head.
    fn side_commit(&self, name: &str, from: &str, file: &str) -> String {
        git(&self.seed, &["fetch", "-q", "origin"]);
        git(
            &self.seed,
            &["checkout", "-q", "-B", name, &format!("origin/{from}")],
        );
        std::fs::write(self.seed.join(file), format!("{file}\n")).unwrap();
        git(&self.seed, &["add", file]);
        git(&self.seed, &["commit", "-q", "-m", file]);
        git(&self.seed, &["push", "-q", "-f", "origin", name]);
        git(&self.seed, &["rev-parse", "HEAD"])
    }

    /// Lands `file` on the group branch by a merge commit, as a landing or a merged pull request
    /// into the group branch makes one; the merge commit.
    fn land(&self, file: &str) -> String {
        let side = format!("step-{file}");
        self.side_commit(&side, GROUP, file);
        git(
            &self.seed,
            &["checkout", "-q", "-B", "group", &format!("origin/{GROUP}")],
        );
        git(
            &self.seed,
            &[
                "merge",
                "-q",
                "--no-ff",
                "-m",
                &format!("land {file}"),
                &side,
            ],
        );
        git(
            &self.seed,
            &["push", "-q", "origin", &format!("group:{GROUP}")],
        );
        git(&self.seed, &["rev-parse", "HEAD"])
    }

    fn binding(&self) -> RunBinding {
        let file = group_file();
        let run_dir = self.base.join("runs");
        std::fs::create_dir_all(&run_dir).unwrap();
        RunBinding {
            workflow: "ship group".to_string(),
            task_id: "group".to_string(),
            task_dir: self.base.join("task"),
            run_dir: run_dir.clone(),
            attempt_dir: run_dir.clone(),
            worktree: RunWorktree {
                run_dir: run_dir.clone(),
                path: run_dir.join("tree"),
                branch: "group-run-1".to_string(),
                git_dir: run_dir.join("tree").join(".git"),
            },
            checkout: TaskCheckout {
                slug: "group".to_string(),
                worktree: Some(self.checkout.clone()),
                branch: Some(GROUP.to_string()),
            },
            inputs: Vec::new(),
            setup: RunSetup {
                task_source: Some(TaskSource {
                    task_toml: self.base.join("task").join("task.toml"),
                    file,
                    parent_goal: None,
                }),
                ..Default::default()
            },
        }
    }

    /// One try of the guard with the steps `steps` gives, and what it ended in.
    fn guard(&self, steps: GroupSteps) -> Result<Value, Failure> {
        let node = GroupGuardNode::new(Git::locate().expect("git is installed").isolated(), steps);
        let definition = parse(
            r#"
schema = 1
name = "t"
start = "guard"

[nodes.guard]
kind = "program"
use = "group-finish-guard"
output = { result = { type = "choice", values = ["passed"] }, head = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#,
        )
        .unwrap();
        let state = RunState::default();
        let key = NodeKey::new("guard", 1);
        let binding = self.binding();
        node.start(BuiltinStart {
            run: RUN,
            definition: &definition,
            state: &state,
            key: &key,
            try_number: 1,
            binding: Some(&binding),
            facts: crate::runtime::RunFacts::default(),
            permit: Default::default(),
            mode: Default::default(),
            unattended_approvals: false,
        })?;
        node.wait_finished(1).remove(0).outcome
    }
}

fn group_file() -> TaskFile {
    let mut file = TaskFile::new("group", bongos_work_model::Kind::Other);
    file.group_branch = Some(Box::new(GroupBranch {
        name: GROUP.to_string(),
        repository: None,
        landing: None,
        landing_retries: None,
        update_when_behind: None,
        design_workflow: None,
        finish_workflow: None,
        extra: Extra::new(),
    }));
    file
}

/// The group's finish running as this run.
fn running() -> Phase {
    Phase::Running {
        run: GroupRunId(RUN.to_string()),
    }
}

fn steps_of(tree: WorkTree) -> GroupSteps {
    read_of(tree, running())
}

/// The steps of `tree` with the group's finish at `finish`.
fn read_of(tree: WorkTree, finish: Phase) -> GroupSteps {
    Arc::new(move |_: &RunBinding| {
        let id = id_of(&tree, "group");
        Ok(GroupRead {
            finish: finish.clone(),
            steps: group_steps(&tree, &id)?,
        })
    })
}

fn failing_read() -> GroupSteps {
    Arc::new(|_: &RunBinding| Err("the remote did not answer".to_string()))
}

fn pr_url(number: u32) -> String {
    format!("https://github.com/acme/widgets/pull/{number}")
}

/// A leaf of the group that landed directly at `commit`.
fn landed_leaf(slug: &str, commit: &str) -> Task {
    let mut task = pr_ship(slug);
    let mut result = TaskResult {
        kind: ResultKind::Branch,
        url: None,
        state: Some(ResultState::Merged),
        urls: Vec::new(),
        extra: Extra::new(),
    };
    result.set_landed(Some(Landed {
        into: GROUP.to_string(),
        commit: commit.to_string(),
        at: ctx().at,
    }));
    file_mut(&mut task).result = Some(result);
    task
}

/// A leaf of the group with its own pull request into the group branch, open.
fn pr_leaf(slug: &str, number: u32) -> Task {
    let mut task = pr_ship(slug);
    file_mut(&mut task).result = Some(TaskResult {
        kind: ResultKind::Pr,
        url: Some(pr_url(number)),
        state: Some(ResultState::Open),
        urls: Vec::new(),
        extra: Extra::new(),
    });
    task
}

/// The tree whose branch-owning group `group` holds `children`.
fn group_tree(children: Vec<Task>) -> WorkTree {
    let mut task = group("group", children);
    *file_mut(&mut task) = group_file();
    tree(vec![task])
}

/// `tree` with the pull request watch's write of a merged verdict for `slug`.
fn merged(mut tree: WorkTree, slug: &str, number: u32, commit: Option<&str>) -> WorkTree {
    let verdict = Verdict {
        task: id_of(&tree, slug),
        url: pr_url(number),
        state: ResultState::Merged,
        merge_commit: commit.map(str::to_string),
    };
    let change = record(verdict)(&tree, &ctx()).expect("the watch's write is accepted");
    update(&mut tree, &change);
    tree
}

fn failed(outcome: Result<Value, Failure>) -> Failure {
    match outcome {
        Ok(value) => panic!("the guard passed: {value}"),
        Err(failure) => failure,
    }
}

#[test]
fn direct_mode_passes_with_every_step_landed_or_cancelled() {
    let world = World::new();
    let a = world.land("a.txt");
    let b = world.land("b.txt");
    let tree = group_tree(vec![
        landed_leaf("a", &a),
        landed_leaf("b", &b),
        leaf("c", Status::Cancelled),
    ]);
    let passed = world.guard(steps_of(tree)).expect("the guard passes");
    assert_eq!(passed["result"], "passed");
    assert_eq!(passed["head"], b);
}

#[test]
fn direct_mode_fails_naming_a_step_landed_outside_the_group_branch() {
    let world = World::new();
    let a = world.land("a.txt");
    // `b` names a commit the group branch never had.
    let elsewhere = world.side_commit("elsewhere", "main", "b.txt");
    let tree = group_tree(vec![landed_leaf("a", &a), landed_leaf("b", &elsewhere)]);
    let failure = failed(world.guard(steps_of(tree)));
    assert_eq!(failure.reason, FailureReason::UnfinishedWork);
    assert_eq!(failure.detail, format!("b is not in {GROUP}"));
}

#[test]
fn a_step_that_never_landed_fails_the_guard_by_name() {
    let world = World::new();
    let a = world.land("a.txt");
    let tree = group_tree(vec![landed_leaf("a", &a), pr_ship("open")]);
    let failure = failed(world.guard(steps_of(tree)));
    assert_eq!(failure.detail, format!("open is not in {GROUP}"));
}

#[test]
fn pull_request_mode_passes_with_the_merge_commits_the_watch_recorded() {
    let world = World::new();
    let a = world.land("a.txt");
    let b = world.land("b.txt");
    let tree = group_tree(vec![
        pr_leaf("a", 1),
        pr_leaf("b", 2),
        leaf("c", Status::Cancelled),
    ]);
    let tree = merged(tree, "a", 1, Some(&a));
    let tree = merged(tree, "b", 2, Some(&b));
    let steps = group_steps(&tree, &id_of(&tree, "group")).unwrap();
    assert_eq!(steps[0].landed.as_deref(), Some(a.as_str()));
    let passed = world.guard(steps_of(tree)).expect("the guard passes");
    assert_eq!(passed["head"], b);
}

#[test]
fn pull_request_mode_fails_naming_a_merge_with_no_recorded_commit() {
    let world = World::new();
    let a = world.land("a.txt");
    world.land("b.txt");
    let tree = group_tree(vec![pr_leaf("a", 1), pr_leaf("b", 2)]);
    let tree = merged(tree, "a", 1, Some(&a));
    // The provider named no merge commit: the watch writes no landed, so `b` cannot be checked.
    let tree = merged(tree, "b", 2, None);
    let failure = failed(world.guard(steps_of(tree)));
    assert_eq!(failure.detail, format!("b is not in {GROUP}"));
}

#[test]
fn a_group_whose_steps_are_all_cancelled_ships_nothing() {
    let world = World::new();
    let tree = group_tree(vec![
        leaf("a", Status::Cancelled),
        leaf("b", Status::Cancelled),
    ]);
    let failure = failed(world.guard(steps_of(tree)));
    assert_eq!(failure.detail, NO_LANDED_STEPS);
    let empty = group_tree(Vec::new());
    assert_eq!(failed(world.guard(steps_of(empty))).detail, NO_LANDED_STEPS);
}

#[test]
fn a_fresh_read_that_fails_fails_the_guard() {
    let world = World::new();
    world.land("a.txt");
    let failure = failed(world.guard(failing_read()));
    assert_eq!(failure.reason, FailureReason::ServiceUnavailable);
    assert!(
        failure.detail.contains("cannot be read fresh")
            && failure.detail.contains("did not answer"),
        "{}",
        failure.detail
    );
}

#[test]
fn a_group_branch_the_remote_lacks_fails_the_guard() {
    let world = World::new();
    git(
        &world.seed,
        &["push", "-q", "origin", &format!(":refs/heads/{GROUP}")],
    );
    let tree = group_tree(vec![leaf("a", Status::Cancelled)]);
    let failure = failed(world.guard(steps_of(tree)));
    assert_ne!(failure.reason, FailureReason::UnfinishedWork, "{failure:?}");
}

#[test]
fn the_refusal_reads_only_what_landed_and_never_passes_a_text_that_is_no_commit() {
    let step = |name: &str, cancelled: bool, landed: Option<&str>| GuardStep {
        name: name.to_string(),
        cancelled,
        landed: landed.map(str::to_string),
        unresolved: None,
    };
    let all = |_: &str| true;
    assert_eq!(refusal(&[], GROUP, all), Some(NO_LANDED_STEPS.to_string()));
    assert_eq!(
        refusal(
            &[step("a", false, Some("x")), step("b", true, None)],
            GROUP,
            all
        ),
        None
    );
    assert_eq!(
        refusal(&[step("a", false, None)], GROUP, all),
        Some(format!("a is not in {GROUP}"))
    );
    // A recorded commit that is no object id never reaches git, and is not in the branch.
    let world = World::new();
    world.land("a.txt");
    let tree = group_tree(vec![landed_leaf("a", "--output=/x")]);
    assert_eq!(find(&tree, "a").slug, "a");
    let failure = failed(world.guard(steps_of(tree)));
    assert_eq!(failure.detail, format!("a is not in {GROUP}"));
}

#[test]
fn a_run_that_is_not_the_groups_running_finish_fails_the_guard() {
    let world = World::new();
    let a = world.land("a.txt");
    let other = Phase::Running {
        run: GroupRunId("another-run".to_string()),
    };
    for finish in [
        Phase::NotRun,
        other,
        Phase::Done { created: 0 },
        Phase::Failed {
            reason: "red".to_string(),
            fix: None,
        },
    ] {
        let tree = group_tree(vec![landed_leaf("a", &a)]);
        let failure = failed(world.guard(read_of(tree, finish.clone())));
        assert_eq!(
            failure.reason,
            FailureReason::ClaimNotVerified,
            "{finish:?}"
        );
    }
    let tree = group_tree(vec![landed_leaf("a", &a)]);
    world
        .guard(read_of(tree, running()))
        .expect("the run the record names passes");
}

// The production read ([`project_steps`]) over a project repository whose `main` holds the group
// with its step `a`, and whose remote main (fetched fresh) holds a step `b` as well.

const DEFINED_AT: &str = "created = 2026-01-01T10:00:00Z\n";

fn task_toml(id: &str) -> String {
    format!("schema = 1\nid = \"{id}\"\ngoal = \"{id}\"\nkind = \"other\"\n{DEFINED_AT}")
}

/// Writes `files` under `definitions/` in `repository` and commits them; the commit.
fn commit_definitions(repository: &Path, files: &[(&str, String)]) -> String {
    for (path, text) in files {
        let path = repository.join("definitions").join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    git(repository, &["add", "-A"]);
    git(repository, &["commit", "-q", "-m", "definitions"]);
    git(repository, &["rev-parse", "HEAD"])
}

struct Project {
    repo: ProjectRepo,
    /// The remote main as a fresh fetch finds it: `main` with the step `b` added.
    fresh: String,
}

/// The project of `world`: step `a` landed at `a` in this machine's state, the group's finish
/// running as this run in its local record.
fn project(world: &World, a: &str) -> Project {
    project_landed(world, Some(a))
}

/// [`project`] with step `a` landed at `a` in this machine's state, or with no result here at all
/// for `None` (it landed through another machine).
fn project_landed(world: &World, a: Option<&str>) -> Project {
    let folder = world.base.join("project");
    let location = Location {
        id: "project-1".to_string(),
        folder: folder.clone(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        state: folder.join("state"),
        files: folder.join("files"),
        remote: None,
        converted_from: None,
    };
    for dir in [&location.repository, &location.state, &location.files] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let repository = location.repository.clone();
    git(&repository, &["init", "-q", "-b", MAIN_BRANCH]);
    commit_definitions(
        &repository,
        &[
            (
                "project.toml",
                "schema = 1\nid = \"project-1\"\ntitle = \"P\"\n".to_string(),
            ),
            ("task.toml", task_toml("top")),
            ("tasks/group/task.toml", task_toml("group")),
            ("tasks/group/tasks/a/task.toml", task_toml("a")),
        ],
    );
    git(&repository, &["checkout", "-q", "-b", "fresh"]);
    let fresh = commit_definitions(
        &repository,
        &[("tasks/group/tasks/b/task.toml", task_toml("b"))],
    );
    git(&repository, &["checkout", "-q", MAIN_BRANCH]);
    let writer =
        Arc::new(StateStore::open_writer_with_hooks(&location, &StateApplyHooks::new()).unwrap());
    if let Some(a) = a {
        let record = TaskStateRecord {
            status: Status::Done,
            result: Some(landed_result(None, Some(a))),
            ..TaskStateRecord::default()
        };
        writer
            .transact(|tx| tx.set_task("a", record.clone()))
            .unwrap();
    }
    let started =
        futures::executor::block_on(GroupStore::local(writer.clone()).apply("group", |record| {
            groups::finish_started(record, GroupRunId(RUN.to_string()))
        }))
        .unwrap();
    assert!(started.is_ok(), "{started:?}");
    let repo =
        ProjectRepo::new(location, Git::at("git".into())).with_state(StateHandle::Writer(writer));
    Project { repo, fresh }
}

/// A merged result of a step, landed at `commit` when there is one, its pull request at `url`
/// when there is one.
fn landed_result(url: Option<String>, commit: Option<&str>) -> TaskResult {
    let mut result = TaskResult {
        kind: if url.is_some() {
            ResultKind::Pr
        } else {
            ResultKind::Branch
        },
        url,
        state: Some(ResultState::Merged),
        urls: Vec::new(),
        extra: Extra::new(),
    };
    result.set_landed(commit.map(|commit| Landed {
        into: GROUP.to_string(),
        commit: commit.to_string(),
        at: ctx().at,
    }));
    result
}

/// A task record as the remote keeps it, as far as the guard reads it: the task's result.
#[derive(serde::Serialize, serde::Deserialize)]
struct TaskBody {
    #[serde(default)]
    result: Option<TaskResult>,
}

fn task_body(result: TaskResult) -> String {
    toml::to_string(&TaskBody {
        result: Some(result),
    })
    .unwrap()
}

/// The results of the task records of a fresh read, by task id, as the lanes read them.
fn test_results() -> StepResults {
    Arc::new(|fresh: &Fresh| {
        fresh
            .records
            .iter()
            .filter_map(|(key, record)| {
                let RecordKey::Task(id) = key else {
                    return None;
                };
                let body = toml::from_str::<TaskBody>(&record.body).ok()?;
                Some((id.clone(), body.result?))
            })
            .collect()
    })
}

/// A merge commit lookup that knows the merge commits of `merges`, by url.
fn merge_commits(merges: Vec<(String, String)>) -> MergeCommitOf {
    Arc::new(move |url: &str| {
        merges
            .iter()
            .find(|(known, _)| known == url)
            .map(|(_, commit)| commit.clone())
            .ok_or_else(|| format!("the provider did not answer for {url}"))
    })
}

fn production(repo: &ProjectRepo) -> GroupSteps {
    production_with(repo, Vec::new())
}

fn production_with(repo: &ProjectRepo, merges: Vec<(String, String)>) -> GroupSteps {
    let repo = repo.clone();
    project_steps_with(
        Arc::new(move |_: &RunBinding| Ok(repo.clone())),
        test_results(),
        merge_commits(merges),
    )
}

/// The remote's records: the group's (`None` when the remote does not answer) and the tasks' by
/// id; `tasks_fail` when it does not answer a read of any task record.
#[derive(Default)]
struct Records {
    group: Option<GroupRecord>,
    tasks: Vec<(String, String)>,
    tasks_fail: bool,
}

impl SharedState for Records {
    fn read_fresh(&self, keys: &[RecordKey]) -> gpui::Task<anyhow::Result<Fresh>> {
        let Some(record) = &self.group else {
            return gpui::Task::ready(Err(anyhow::anyhow!("the remote did not answer")));
        };
        let asks_tasks = keys.iter().any(|key| matches!(key, RecordKey::Task(_)));
        if self.tasks_fail && asks_tasks {
            return gpui::Task::ready(Err(anyhow::anyhow!(
                "the remote did not answer for the task records"
            )));
        }
        let group_body = record_body(record).unwrap();
        let records = keys
            .iter()
            .filter_map(|key| {
                let body = if *key == group_record_key("group").unwrap() {
                    group_body.clone()
                } else {
                    let RecordKey::Task(id) = key else {
                        return None;
                    };
                    self.tasks
                        .iter()
                        .find(|(task, _)| task == id)
                        .map(|(_, body)| body.clone())?
                };
                let versioned = Versioned {
                    version: "v1".to_string(),
                    body,
                };
                Some((key.clone(), versioned))
            })
            .collect();
        gpui::Task::ready(Ok(Fresh { records }))
    }

    fn swap(&self, _writes: Vec<RecordWrite>) -> gpui::Task<Result<Swapped, StateError>> {
        gpui::Task::ready(Err(StateError::Denied(
            "the guard writes nothing".to_string(),
        )))
    }

    fn append(&self, _append: LedgerAppend) -> gpui::Task<Result<(), StateError>> {
        gpui::Task::ready(Err(StateError::Denied(
            "the guard writes nothing".to_string(),
        )))
    }
}

struct NoLive;

impl LiveSource for NoLive {
    fn name(&self) -> &str {
        "none"
    }

    fn started(&self, _task_id: &str) -> bool {
        false
    }
}

/// The remote main a fetch finds: `None` when the fetch fails.
struct FreshMain(Option<String>);

impl RemoteLanding for FreshMain {
    fn lock(
        &self,
        _main: &RemoteMain,
        _limit: std::time::Duration,
    ) -> gpui::Task<Result<RemoteLock, StateError>> {
        gpui::Task::ready(Err(StateError::Denied(
            "the guard lands nothing".to_string(),
        )))
    }

    fn fetch(&self, _main: &RemoteMain) -> gpui::Task<Result<FetchedMain, StateError>> {
        gpui::Task::ready(match &self.0 {
            Some(main) => Ok(FetchedMain {
                main: Some(main.clone()),
                live: Arc::new(NoLive),
            }),
            None => Err(StateError::RemoteUnreachable("offline".to_string())),
        })
    }

    fn push(
        &self,
        _main: &RemoteMain,
        _commit: &str,
        _expected: Option<&str>,
    ) -> gpui::Task<Result<(), StateError>> {
        gpui::Task::ready(Err(StateError::Denied(
            "the guard lands nothing".to_string(),
        )))
    }

    fn retry(&self) -> RetryPolicy {
        RetryPolicy::default()
    }

    fn pause(&self, _retries: u32) -> gpui::Task<()> {
        gpui::Task::ready(())
    }
}

/// A remote authority: its shared state [`Records`], its main [`FreshMain`], the rest the local
/// system's.
struct Remote {
    local: LocalAuthority,
    records: Arc<Records>,
    main: Arc<FreshMain>,
}

impl Remote {
    fn open(repo: &ProjectRepo, record: Option<GroupRecord>, main: Option<String>) {
        let records = Records {
            group: record,
            ..Records::default()
        };
        Self::open_records(repo, records, main);
    }

    fn open_records(repo: &ProjectRepo, records: Records, main: Option<String>) {
        repo.use_authority(Arc::new(Remote {
            local: LocalAuthority::new(EngineId::new("laptop").unwrap(), Default::default()),
            records: Arc::new(records),
            main: Arc::new(FreshMain(main)),
        }));
    }
}

impl AuthoritySystem for Remote {
    fn engine_id(&self) -> &EngineId {
        self.local.engine_id()
    }

    fn record(&self) -> &AuthorityRecord {
        self.local.record()
    }

    fn sentence(&self) -> String {
        "kept on a remote".to_string()
    }

    fn shared(&self) -> SharedWrites {
        SharedWrites::Remote(self.records.clone())
    }

    fn landing(&self) -> LandingRoute {
        LandingRoute::Remote(self.main.clone())
    }

    fn locks(&self) -> Option<Arc<dyn SharedLocks>> {
        None
    }

    fn provenance(&self, namespace: &str) -> Provenance {
        self.local.provenance(namespace)
    }

    fn approvals_here(&self) -> bool {
        false
    }

    fn readiness(&self, env: &EngineEnvironment) -> gpui::Task<Vec<Missing>> {
        self.local.readiness(env)
    }

    fn refresh(&self) -> gpui::Task<anyhow::Result<RefreshReport>> {
        self.local.refresh()
    }

    fn handoff(&self) -> Arc<dyn HandoffSide> {
        self.local.handoff()
    }
}

fn running_record() -> GroupRecord {
    GroupRecord {
        finish: running(),
        ..GroupRecord::default()
    }
}

#[test]
fn under_the_local_authority_the_group_is_read_from_this_machine() {
    let world = World::new();
    let a = world.land("a.txt");
    let project = project(&world, &a);
    let passed = world
        .guard(production(&project.repo))
        .expect("master's step landed in the group branch");
    assert_eq!(passed["head"], a);
}

#[test]
fn under_a_remote_authority_a_fresh_read_that_fails_fails_the_guard_and_never_reads_the_cache() {
    let world = World::new();
    let a = world.land("a.txt");
    let project = project(&world, &a);
    // The remote does not answer: this machine's record and main, which would pass, are not read.
    Remote::open(&project.repo, None, Some(project.fresh.clone()));
    let failure = failed(world.guard(production(&project.repo)));
    assert_eq!(failure.reason, FailureReason::ServiceUnavailable);
    assert!(
        failure.detail.contains("did not answer"),
        "{}",
        failure.detail
    );
    // The remote main cannot be fetched.
    let other = World::new();
    let project_two = self::project(&other, &a);
    Remote::open(&project_two.repo, Some(running_record()), None);
    let failure = failed(world.guard(production(&project_two.repo)));
    assert_eq!(failure.reason, FailureReason::ServiceUnavailable);
    assert!(failure.detail.contains("remote main"), "{}", failure.detail);
}

#[test]
fn under_a_remote_authority_a_step_on_the_fresh_main_absent_here_fails_the_guard() {
    let world = World::new();
    let a = world.land("a.txt");
    let project = project(&world, &a);
    Remote::open(
        &project.repo,
        Some(running_record()),
        Some(project.fresh.clone()),
    );
    let failure = failed(world.guard(production(&project.repo)));
    assert_eq!(failure.reason, FailureReason::UnfinishedWork);
    assert_eq!(failure.detail, format!("b is not in {GROUP}"));
}

#[test]
fn under_a_remote_authority_the_remote_record_decides_whose_finish_runs() {
    let world = World::new();
    let a = world.land("a.txt");
    let project = project(&world, &a);
    // Locally the finish runs as this run; the remote says another run took it.
    let taken = GroupRecord {
        finish: Phase::Running {
            run: GroupRunId("another-run".to_string()),
        },
        ..GroupRecord::default()
    };
    let main = git(
        &project.repo.location().repository,
        &["rev-parse", MAIN_BRANCH],
    );
    Remote::open(&project.repo, Some(taken), Some(main));
    let failure = failed(world.guard(production(&project.repo)));
    assert_eq!(failure.reason, FailureReason::ClaimNotVerified);
}

/// The commit of master's own main: its definitions hold the step `a` alone.
fn master_main(project: &Project) -> String {
    git(
        &project.repo.location().repository,
        &["rev-parse", MAIN_BRANCH],
    )
}

#[test]
fn under_a_remote_authority_a_step_landed_through_another_machine_passes_by_its_remote_record() {
    let world = World::new();
    let a = world.land("a.txt");
    // This machine has no result for `a`: its pull request merged in another job.
    let project = project_landed(&world, None);
    let main = master_main(&project);
    let records = Records {
        group: Some(running_record()),
        tasks: vec![(
            "a".to_string(),
            task_body(landed_result(Some(pr_url(7)), Some(&a))),
        )],
        tasks_fail: false,
    };
    Remote::open_records(&project.repo, records, Some(main));
    let passed = world
        .guard(production(&project.repo))
        .expect("the remote record says the step landed in the group branch");
    assert_eq!(passed["head"], a);
}

#[test]
fn under_a_remote_authority_task_records_that_cannot_be_read_fail_the_guard() {
    let world = World::new();
    let a = world.land("a.txt");
    // This machine's own landing of `a`, which would pass, is not trusted in their place.
    let project = project(&world, &a);
    let main = master_main(&project);
    let records = Records {
        group: Some(running_record()),
        tasks: Vec::new(),
        tasks_fail: true,
    };
    Remote::open_records(&project.repo, records, Some(main));
    let failure = failed(world.guard(production(&project.repo)));
    assert_eq!(failure.reason, FailureReason::ServiceUnavailable);
    assert!(
        failure
            .detail
            .contains("did not answer for the task records"),
        "{}",
        failure.detail
    );
}

#[test]
fn under_a_remote_authority_a_merge_recorded_with_no_landed_commit_and_no_pull_request_is_refused_by_name()
 {
    let world = World::new();
    world.land("a.txt");
    let project = project_landed(&world, None);
    let main = master_main(&project);
    let records = Records {
        group: Some(running_record()),
        tasks: vec![("a".to_string(), task_body(landed_result(None, None)))],
        tasks_fail: false,
    };
    Remote::open_records(&project.repo, records, Some(main));
    let failure = failed(world.guard(production(&project.repo)));
    assert_eq!(failure.reason, FailureReason::UnfinishedWork);
    assert_eq!(
        failure.detail,
        unresolved_landing("a", "its record names no pull request")
    );
}

#[test]
fn under_a_remote_authority_a_merge_recorded_with_no_landed_commit_lands_at_its_pull_requests_merge()
 {
    let world = World::new();
    let a = world.land("a.txt");
    let project = project_landed(&world, None);
    let main = master_main(&project);
    let records = Records {
        group: Some(running_record()),
        tasks: vec![(
            "a".to_string(),
            task_body(landed_result(Some(pr_url(7)), None)),
        )],
        tasks_fail: false,
    };
    Remote::open_records(&project.repo, records, Some(main));
    let passed = world
        .guard(production_with(&project.repo, vec![(pr_url(7), a.clone())]))
        .expect("the pull request's merge commit is in the group branch");
    assert_eq!(passed["head"], a);
    // The provider does not answer: refused naming the step.
    let failure = failed(world.guard(production(&project.repo)));
    assert_eq!(failure.reason, FailureReason::UnfinishedWork);
    assert!(
        failure
            .detail
            .starts_with("a merged but its landed commit is unknown: "),
        "{}",
        failure.detail
    );
}
