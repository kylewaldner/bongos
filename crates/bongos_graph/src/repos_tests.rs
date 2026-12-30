//! A task with several code repositories, against real git repositories in a temporary
//! directory: the start hook makes the branch (and the worktree, unless the start cut the branch
//! alone) in every repository after the primary and records `repos` rows; a failing repository
//! removes what the run made and leaves the primary started; a retry resumes from the rows; a
//! task with only `repository` makes nothing more. The `repositories-valid` landing check
//! refuses unknown names and a change of a started task's repositories, through real landings.
//! The rows round-trip through the `repos` exporter.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use bongos_graph_model::repos::{REPOS_NAMESPACE, RepoWork, repo_key};
use bongos_project_repo::{
    CheckOutcome, LandMode, LandRequest, LandingResult, ProjectRepo, StateExporter as _,
};
use bongos_project_repo_model::{Author, ChangeMeta};
use bongos_test_support::git::TempRepo;
use bongos_work_engine::settings::Repository;
use bongos_work_engine::start_hooks::TaskStartHooks;
use bongos_work_engine::start_hooks::TaskStarted;
use bongos_work_model::TaskFile;
use futures::executor::block_on;
use tempfile::TempDir;

use crate::repos_check::{MachineRepositories, REPOSITORIES_CHECK, RepositoriesValid};
use crate::repos_export::ReposExporter;
use crate::repos_start::ExtraRepositories;
use crate::test_support::{PROJECT_ID, PROJECT_TITLE, mark_started, now, project_with, task_toml};

const TASK: &str = "t-backfill";
const SLUG: &str = "backfill";

/// Runs git in `dir` isolated from the user's configuration; its trimmed output, or `Err` with
/// its error output.
fn try_git(isolation: &TempRepo, dir: &Path, args: &[&str]) -> Result<String, String> {
    let output = isolation.output_in(dir, args);
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_string())
    }
}

/// Two or more code repositories, a project repository and the hook, in one temporary directory.
struct World {
    temp: TempDir,
    home: PathBuf,
    isolation: TempRepo,
    repo: ProjectRepo,
    hook: ExtraRepositories,
}

impl World {
    fn new() -> Self {
        let temp = TempDir::new().unwrap();
        let home = temp.path().canonicalize().unwrap().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let isolation = TempRepo::new();
        let repo = project_with(&temp, &[]);
        let hook = ExtraRepositories::with_env(
            isolation
                .env()
                .into_iter()
                .map(|(key, value)| (key.into(), value))
                .collect(),
        );
        Self {
            temp,
            home,
            isolation,
            repo,
            hook,
        }
    }

    fn base(&self) -> PathBuf {
        self.temp.path().canonicalize().unwrap()
    }

    /// The code repository `name`, on `main`; with one commit unless `empty`.
    fn code_repository(&self, name: &str, empty: bool) -> PathBuf {
        let path = self.base().join("code").join(name);
        std::fs::create_dir_all(&path).unwrap();
        self.git(&path, &["init", "-q", "-b", "main"]);
        if !empty {
            self.git(&path, &["commit", "-q", "--allow-empty", "-m", "first"]);
        }
        path
    }

    fn git(&self, dir: &Path, args: &[&str]) -> String {
        try_git(&self.isolation, dir, args).unwrap_or_else(|error| panic!("git {args:?}: {error}"))
    }

    fn has_branch(&self, dir: &Path, branch: &str) -> bool {
        try_git(
            &self.isolation,
            dir,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("refs/heads/{branch}"),
            ],
        )
        .is_ok()
    }

    fn worktree_count(&self, dir: &Path) -> usize {
        self.git(dir, &["worktree", "list", "--porcelain"])
            .lines()
            .filter(|line| line.starts_with("worktree "))
            .count()
    }

    fn central(&self) -> PathBuf {
        self.base().join("central")
    }

    /// What the start of the task naming `extra` (its task.toml keys) told the hooks; `worktree`
    /// for `task: start`, none for a branch-only start.
    fn started(&self, extra: &str, worktree: bool) -> TaskStarted {
        let file: TaskFile = toml::from_str(&format!(
            "schema = 1\nid = \"{TASK}\"\ngoal = \"Backfill\"\nkind = \"pr-ship\"\n\
             status = \"open\"\ncreated = 2026-01-01T10:00:00Z\n{extra}"
        ))
        .unwrap();
        let repositories = ["app", "docs", "wiki"]
            .into_iter()
            .map(|name| Repository {
                name: name.to_string(),
                path: self
                    .base()
                    .join("code")
                    .join(name)
                    .to_string_lossy()
                    .into_owned(),
                setup_command: None,
                merge_is_ship: true,
                deployments: true,
                branch_template: "{slug}".to_string(),
                worktree_root: None,
                url: None,
                default_branch: None,
                merge_method: None,
                token: None,
            })
            .collect();
        TaskStarted {
            task_id: TASK.to_string(),
            slug: SLUG.to_string(),
            repository: "app".to_string(),
            branch: SLUG.to_string(),
            base: Some("main".to_string()),
            base_sha: None,
            worktree: worktree.then(|| self.central().join("app").join(SLUG)),
            file,
            project: Some(self.repo.clone()),
            repositories,
            default_worktree_root: None,
            root_overrides: Default::default(),
            home: self.home.clone(),
            central: self.central(),
        }
    }

    fn rows(&self) -> Vec<(String, toml::Value)> {
        self.repo
            .state()
            .unwrap()
            .read(|read| read.kv(REPOS_NAMESPACE).scan(""))
            .unwrap()
    }

    fn row(&self, repository: &str) -> Option<RepoWork> {
        let key = repo_key(TASK, repository);
        self.rows()
            .into_iter()
            .find(|(found, _)| *found == key)
            .map(|(_, value)| value.try_into().unwrap())
    }
}

const BOTH: &str = "repository = \"app\"\nrepositories = [\"app\", \"docs\"]\n";

#[test]
fn task_start_makes_the_branch_and_worktree_in_each_repository_and_records_them() {
    let world = World::new();
    let app = world.code_repository("app", false);
    let docs = world.code_repository("docs", false);
    let main = world.git(&docs, &["rev-parse", "main"]);
    // The primary started: its branch is in app.
    world.git(&app, &["branch", SLUG]);

    block_on(world.hook.start(&world.started(BOTH, true))).unwrap();

    let worktree = world.central().join("docs").join(SLUG);
    assert_eq!(world.git(&worktree, &["branch", "--show-current"]), SLUG);
    assert_eq!(world.git(&worktree, &["rev-parse", "HEAD"]), main);
    assert_eq!(
        world.row("docs"),
        Some(RepoWork {
            branch: SLUG.to_string(),
            base: "main".to_string(),
            base_sha: main,
            worktree: Some(worktree),
        })
    );
    // Only the repositories after the primary get a row; the primary keeps its own fields.
    assert_eq!(world.rows().len(), 1);
    assert_eq!(world.worktree_count(&app), 1, "the primary is not touched");
}

#[test]
fn the_start_commit_is_the_named_directorys_whatever_git_variables_are_inherited() {
    if bongos_git::testing::in_hostile_child() {
        let work = PathBuf::from(
            std::env::var_os(bongos_git::testing::WORK_VARIABLE).expect("the work directory"),
        );
        let world = World::new();
        let app = world.code_repository("app", false);
        world.git(&app, &["branch", SLUG]);
        let expected = world.git(&work, &["rev-parse", "main"]);
        let mut started = world.started(BOTH, true);
        for repository in &mut started.repositories {
            if repository.name == "docs" {
                repository.path = work.to_string_lossy().into_owned();
            }
        }
        block_on(world.hook.start(&started)).unwrap();
        assert_eq!(world.row("docs").unwrap().base_sha, expected);
        return;
    }
    let decoy = TempRepo::new();
    decoy.commit_all("decoy");
    let work = TempRepo::new();
    work.commit_all("work");
    assert_ne!(
        decoy.git(&["rev-parse", "main"]),
        work.git(&["rev-parse", "main"])
    );
    let output = bongos_git::testing::hostile_child(
        "repos_tests::the_start_commit_is_the_named_directorys_whatever_git_variables_are_inherited",
        decoy.path(),
        work.path(),
    );
    assert!(
        bongos_git::testing::passed(&output),
        "the child run failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn a_resolver_root_places_a_further_repository_worktree_over_its_own_root() {
    let world = World::new();
    let app = world.code_repository("app", false);
    world.code_repository("docs", false);
    world.git(&app, &["branch", SLUG]);
    let lane_root = world.base().join("lane-roots").join("{repo}");
    let mut started = world.started(BOTH, true);
    for repository in &mut started.repositories {
        repository.worktree_root = Some(world.base().join("own").to_string_lossy().into_owned());
    }
    started.root_overrides =
        [("docs".to_string(), lane_root.to_string_lossy().into_owned())].into();

    block_on(world.hook.start(&started)).unwrap();

    let worktree = world.row("docs").unwrap().worktree.unwrap();
    assert!(
        worktree.starts_with(world.base().join("lane-roots").join("docs")),
        "{}",
        worktree.display()
    );
    assert_eq!(world.git(&worktree, &["branch", "--show-current"]), SLUG);
    assert!(!world.base().join("own").exists());
}

#[test]
fn a_branch_only_start_cuts_the_branch_in_every_repository_and_makes_no_worktree() {
    let world = World::new();
    world.code_repository("app", false);
    let docs = world.code_repository("docs", false);
    let wiki = world.code_repository("wiki", false);

    block_on(
        world
            .hook
            .start(&world.started("repositories = [\"app\", \"docs\", \"wiki\"]\n", false)),
    )
    .unwrap();

    for repository in [&docs, &wiki] {
        assert!(world.has_branch(repository, SLUG));
        assert_eq!(world.worktree_count(repository), 1);
        assert_eq!(world.git(repository, &["branch", "--show-current"]), "main");
    }
    assert!(!world.central().exists());
    assert_eq!(world.row("docs").unwrap().worktree, None);
    assert_eq!(world.row("wiki").unwrap().worktree, None);
}

#[test]
fn a_failing_repository_removes_what_the_run_made_and_says_so() {
    let world = World::new();
    world.code_repository("app", false);
    let wiki = world.code_repository("wiki", false);
    // docs has no commit, so no branch to start from.
    let docs = world.code_repository("docs", true);
    let hooks = TaskStartHooks::of([Arc::new(world.hook.clone()) as _]);

    let message = block_on(
        hooks
            .clone()
            .run(world.started("repositories = [\"app\", \"wiki\", \"docs\"]\n", true)),
    );

    assert_eq!(
        message.as_deref(),
        Some(
            "started in app; docs failed: it has no branch to start from: none of main, master \
             exists and origin/HEAD is not set"
        )
    );
    // wiki's branch, worktree and row, made before docs failed, are gone.
    assert!(!world.has_branch(&wiki, SLUG));
    assert_eq!(world.worktree_count(&wiki), 1);
    assert!(!world.central().join("wiki").join(SLUG).exists());
    assert!(world.rows().is_empty());
    assert!(!world.central().join("docs").join(SLUG).exists());

    // Once docs can start, a retry makes both.
    world.git(&docs, &["commit", "-q", "--allow-empty", "-m", "first"]);
    let retried =
        block_on(hooks.run(world.started("repositories = [\"app\", \"wiki\", \"docs\"]\n", true)));
    assert_eq!(retried, None);
    assert!(world.has_branch(&wiki, SLUG) && world.has_branch(&docs, SLUG));
    assert_eq!(world.rows().len(), 2);
}

#[test]
#[cfg(unix)]
fn a_branch_git_made_before_failing_is_removed_so_a_retry_starts_clean() {
    use std::os::unix::fs::PermissionsExt as _;

    let world = World::new();
    world.code_repository("app", false);
    let docs = world.code_repository("docs", false);
    // A post-checkout hook that fails makes `git worktree add -b` fail after it made the branch
    // and the worktree.
    let hook = docs.join(".git").join("hooks").join("post-checkout");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();

    let failed = block_on(world.hook.start(&world.started(BOTH, true))).unwrap_err();
    assert_eq!(failed.repository, "docs");
    assert!(!world.has_branch(&docs, SLUG), "{}", failed.reason);
    assert_eq!(world.worktree_count(&docs), 1);
    assert!(
        !world.central().exists(),
        "the directories it made are gone"
    );
    assert!(world.rows().is_empty());

    // Once the hook passes, a retry makes docs rather than stopping at "already exists".
    std::fs::remove_file(&hook).unwrap();
    block_on(world.hook.start(&world.started(BOTH, true))).unwrap();
    assert!(world.has_branch(&docs, SLUG));
    assert_eq!(world.worktree_count(&docs), 2);
    assert!(world.row("docs").is_some());
}

#[test]
fn an_extra_repository_with_no_default_branch_is_not_started_from_its_checkout() {
    let world = World::new();
    world.code_repository("app", false);
    let docs = world.code_repository("docs", false);
    // docs is on a feature branch and has no main, master or origin/HEAD.
    world.git(&docs, &["branch", "-m", "main", "feature"]);

    let failed = block_on(world.hook.start(&world.started(BOTH, false))).unwrap_err();
    assert_eq!(
        failed.reason,
        "it has no branch to start from: none of main, master exists and origin/HEAD is not set"
    );
    assert!(!world.has_branch(&docs, SLUG));
}

#[test]
fn a_retry_resumes_from_the_recorded_rows() {
    let world = World::new();
    world.code_repository("app", false);
    let docs = world.code_repository("docs", false);
    let wiki = world.code_repository("wiki", false);
    let all = "repositories = [\"app\", \"docs\", \"wiki\"]\n";

    // An earlier run recorded docs and stopped before wiki.
    block_on(world.hook.start(&world.started(BOTH, true))).unwrap();
    let docs_row = world.row("docs").unwrap();
    assert!(!world.has_branch(&wiki, SLUG));

    // The retry finds docs recorded (its branch already exists, which would refuse a new one)
    // and makes wiki only.
    block_on(world.hook.start(&world.started(all, true))).unwrap();
    assert_eq!(world.row("docs"), Some(docs_row));
    assert!(world.has_branch(&wiki, SLUG));
    assert_eq!(world.worktree_count(&docs), 2);
    assert_eq!(world.worktree_count(&wiki), 2);

    // A run after everything is recorded makes nothing and succeeds.
    block_on(world.hook.start(&world.started(all, true))).unwrap();
    assert_eq!(world.rows().len(), 2);
    assert_eq!(world.worktree_count(&docs), 2);
}

#[test]
fn a_task_with_only_repository_makes_no_other_branch() {
    let world = World::new();
    world.code_repository("app", false);
    let docs = world.code_repository("docs", false);

    for (extra, worktree) in [("repository = \"app\"\n", true), ("", false)] {
        block_on(world.hook.start(&world.started(extra, worktree))).unwrap();
    }
    assert!(!world.has_branch(&docs, SLUG));
    assert!(world.rows().is_empty());
    assert!(!world.central().exists());
}

#[test]
fn the_rows_round_trip_through_the_exporter() {
    let world = World::new();
    world.code_repository("app", false);
    world.code_repository("docs", false);
    world.code_repository("wiki", false);
    block_on(
        world
            .hook
            .start(&world.started("repositories = [\"app\", \"docs\", \"wiki\"]\n", true)),
    )
    .unwrap();
    let before = world.rows();
    assert_eq!(before.len(), 2);

    let state = world.repo.state().unwrap();
    let files = state.read(|read| ReposExporter.export(read)).unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].0.as_unix_str(), "repos.toml");

    let writer = state.writer().unwrap();
    writer
        .transact(|tx| {
            tx.kv(REPOS_NAMESPACE)
                .put("stale/docs", toml::Value::try_from(&before_row()).unwrap())
        })
        .unwrap();
    writer
        .transact(|tx| ReposExporter.import(tx, &files))
        .unwrap();
    assert_eq!(world.rows(), before, "exactly the snapshot's rows");

    // A malformed snapshot changes nothing.
    let mut bad = files;
    bad[0].1 = "[\"t/docs\"]\nbranch = 3\n".to_string();
    assert!(
        writer
            .transact(|tx| ReposExporter.import(tx, &bad))
            .is_err()
    );
    assert_eq!(world.rows(), before);
}

fn before_row() -> RepoWork {
    RepoWork {
        branch: "old".to_string(),
        base: "main".to_string(),
        base_sha: "0".repeat(40),
        worktree: None,
    }
}

// The `repositories-valid` landing check.

fn project_toml() -> String {
    format!(
        "schema = 1\nid = \"{PROJECT_ID}\"\ntitle = \"{PROJECT_TITLE}\"\n\
         repositories = [\"app\", \"docs\"]\n"
    )
}

/// The test project listing `app` and `docs`, with the check over a machine that knows
/// `machine`.
fn checked_project(root: &TempDir, machine: &[&str]) -> ProjectRepo {
    checked_project_with(root, machine, "repositories = [\"app\"]\n")
}

/// [`checked_project`] with the task `other` holding `keys` on master.
fn checked_project_with(root: &TempDir, machine: &[&str], keys: &str) -> ProjectRepo {
    let project = project_toml();
    let other = task_toml("other", "Goal other", keys);
    let repo = project_with(
        root,
        &[
            ("project.toml", project.as_str()),
            ("tasks/other/task.toml", other.as_str()),
        ],
    );
    let machine = MachineRepositories::new(machine.iter().map(|name| name.to_string()).collect());
    repo.add_landing_check(Arc::new(RepositoriesValid::new(machine)));
    repo
}

/// A change of `repo` that sets the task `other`'s keys to `keys`.
fn change(repo: &ProjectRepo, name: &str, keys: &str) -> String {
    change_task(repo, name, "tasks/other", "other", keys)
}

/// A change of `repo` that sets the keys of the task `id` in `folder` to `keys`.
fn change_task(repo: &ProjectRepo, name: &str, folder: &str, id: &str, keys: &str) -> String {
    block_on(async {
        let copy = repo
            .create_working_copy(name, "work/", &Author::agent("helper"), now())
            .await
            .unwrap();
        std::fs::write(
            copy.path.join("definitions").join(folder).join("task.toml"),
            task_toml(id, &format!("Goal {id}"), keys),
        )
        .unwrap();
        copy.change_id
    })
}

fn land(repo: &ProjectRepo, change_id: &str, mode: LandMode) -> LandingResult {
    let request = LandRequest {
        meta: ChangeMeta::new("repos: edit other", Author::agent("helper")),
        mode,
    };
    block_on(repo.land_now(change_id, request, now())).unwrap()
}

fn results(repo: &ProjectRepo, change_id: &str) -> Vec<(String, CheckOutcome)> {
    match land(repo, change_id, LandMode::CheckOnly) {
        LandingResult::Checked { checks, .. } => checks
            .into_iter()
            .map(|result| (result.check, result.outcome))
            .collect(),
        other => panic!("expected the results of the checks, got {other:?}"),
    }
}

fn outcome(repo: &ProjectRepo, change_id: &str) -> CheckOutcome {
    results(repo, change_id)
        .into_iter()
        .find(|(check, _)| check == REPOSITORIES_CHECK)
        .expect("the check ran")
        .1
}

/// The checks that fail the change, with their messages.
fn failing_checks(repo: &ProjectRepo, change_id: &str) -> Vec<String> {
    results(repo, change_id)
        .into_iter()
        .filter_map(|(check, outcome)| {
            outcome
                .message()
                .map(|message| format!("{check}: {message}"))
        })
        .collect()
}

#[test]
fn an_unknown_repository_is_refused_at_landing() {
    let root = TempDir::new().unwrap();
    let repo = checked_project(&root, &["app", "docs"]);
    let cases = [
        (
            "repositories = [\"app\", \"wiki\"]\n",
            "other: repository wiki is not in the project's repositories",
        ),
        (
            "repository = \"docs\"\nrepositories = [\"app\", \"docs\"]\n",
            "other: repository docs must be the first of repositories (app)",
        ),
    ];
    for (index, (keys, expected)) in cases.into_iter().enumerate() {
        let change_id = change(&repo, &format!("bad-{index}"), keys);
        let failed = outcome(&repo, &change_id);
        let message = failed.message().unwrap_or_else(|| panic!("{keys} passed"));
        assert!(message.lines().any(|line| line == expected), "{message}");
    }

    // Known to the project but not to this machine.
    let root = TempDir::new().unwrap();
    let repo = checked_project(&root, &["app"]);
    let change_id = change(&repo, "not-here", "repositories = [\"app\", \"docs\"]\n");
    assert_eq!(
        outcome(&repo, &change_id),
        CheckOutcome::fail("other: repository docs is not in work.repositories on this machine")
    );
}

#[test]
fn a_declared_repository_is_known_although_this_machine_lacks_it() {
    let root = TempDir::new().unwrap();
    let repo = checked_project(&root, &["app"]);
    let change_id = block_on(async {
        let copy = repo
            .create_working_copy("declared", "work/", &Author::agent("helper"), now())
            .await
            .unwrap();
        let definitions = copy.path.join("definitions");
        std::fs::write(
            definitions.join("tasks/other/task.toml"),
            task_toml(
                "other",
                "Goal other",
                "repositories = [\"app\", \"docs\"]\n",
            ),
        )
        .unwrap();
        std::fs::write(
            definitions.join("project.toml"),
            format!(
                "{}\n[code_repository.docs]\nurl = \"https://example.com/docs.git\"\n",
                project_toml()
            ),
        )
        .unwrap();
        copy.change_id
    });
    assert_eq!(outcome(&repo, &change_id), CheckOutcome::Pass);
}

#[test]
fn a_started_task_keeps_its_repositories_while_an_unstarted_one_changes_them() {
    let added = "repositories = [\"app\", \"docs\"]\n";
    let removed = "repositories = [\"app\"]\n";
    let refusal = CheckOutcome::fail("other has started; change its repositories before it starts");

    // Adding docs to a started task is refused.
    let root = TempDir::new().unwrap();
    let repo = checked_project(&root, &["app", "docs"]);
    mark_started(&repo, "other");
    let change_id = change(&repo, "add-started", added);
    assert_eq!(outcome(&repo, &change_id), refusal);

    // The same edit on the unstarted task fails no check: it lands.
    let root = TempDir::new().unwrap();
    let repo = checked_project(&root, &["app", "docs"]);
    let change_id = change(&repo, "add-open", added);
    assert_eq!(failing_checks(&repo, &change_id), Vec::<String>::new());

    // A started task whose master lists [app, docs].
    let root = TempDir::new().unwrap();
    let repo = checked_project_with(&root, &["app", "docs"], added);

    // Removing docs once it started is refused too; a started task whose list is unchanged, or
    // that names only `repository`, passes.
    mark_started(&repo, "other");
    let change_id = change(&repo, "remove-started", removed);
    assert_eq!(outcome(&repo, &change_id), refusal);
    let change_id = change(&repo, "goal-only", &format!("{added}size = 2\n"));
    assert_eq!(outcome(&repo, &change_id), CheckOutcome::Pass);
    // Reordering them so docs comes first changes the primary: refused.
    let change_id = change(&repo, "reordered", "repositories = [\"docs\", \"app\"]\n");
    assert_eq!(
        outcome(&repo, &change_id),
        CheckOutcome::fail("other has started; change its primary repository before it starts")
    );

    // Started with the list [app]: naming the same primary as `repository` passes, another
    // primary is refused.
    let root = TempDir::new().unwrap();
    let repo = checked_project(&root, &["app", "docs"]);
    mark_started(&repo, "other");
    let same = change(&repo, "same", "repository = \"app\"\n");
    assert_eq!(outcome(&repo, &same), CheckOutcome::Pass);
    let moved = change(&repo, "moved", "repository = \"docs\"\n");
    assert_eq!(outcome(&repo, &moved), refusal);

    // A started task that never listed repositories is not judged: its `repository` may change
    // as before.
    mark_started(&repo, "a");
    let single = change_task(
        &repo,
        "single",
        "tasks/run/tasks/a",
        "a",
        "repository = \"docs\"\n",
    );
    assert_eq!(outcome(&repo, &single), CheckOutcome::Pass);
}
