//! Tests of workflow tests ([`crate::workflow_tests`]): case files parse and are checked against
//! their definition; a definition with no `tests/` folder is untested; a case with scripted
//! results runs as a project-subject test run on a scratch copy of its fixture and passes, one with
//! the wrong `expect.end` fails naming the mismatch; a live case is skipped for a heal; a case
//! whose program node cannot run in the OS sandbox gets no verdict; a test run sends no
//! notification and no lane sees it, and never lands anything. A child of the lifecycle tests: their world, scripted runner
//! and real git isolated from the real configuration.

use super::*;
use crate::gates::needs_you;
use crate::test_mode_tests::TEST_RULES;
use crate::tool_policy::TestModeRules;
use crate::views::gates::{Announced, run_notices};
use crate::workflow_tests::{
    CaseFile, CaseRun, CaseVerdict, Discovery, ExpectedEnd, TESTS_DIR, discover, run_case,
};

/// An agent builds, an agent reviews (asking for a fix once), then the merge.
const REVIEW_LOOP: &str = r#"
schema = 1
name = "review-loop"
start = "build"

[inputs]
goal = { type = "text", from = "literal:none" }

[nodes.build]
kind = "agent"
prompt = "work.md"
output = { summary = { type = "text" } }
routes = [{ to = "review" }]

[nodes.review]
kind = "agent"
prompt = "work.md"
output = { verdict = { type = "choice", values = ["fix_first", "ship"] } }
routes = [
  { when = { verdict = "fix_first" }, to = "build", max_passes = 3 },
  { when = { verdict = "ship" }, to = "merge" },
]

[nodes.merge]
kind = "program"
use = "merge"
output = { result = { type = "choice", values = ["merged"] } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

const PASSING_CASE: &str = r#"
description = "a review asks for one fix, then ships"
[inputs]
goal = "Add a greeting"
[repo]
fixture = "fixtures/small"
[script.build]
results = [ { summary = "first" }, { summary = "fixed" } ]
[script.review]
results = [ { verdict = "fix_first" }, { verdict = "ship" } ]
[expect]
end = "succeeded"
reached = ["merge"]
"#;

/// The definition's folder in the profile layer, with its `tests/` holding `small/README`.
fn review_loop(world: &World) -> PathBuf {
    write_definition(world.profile(), "review-loop", REVIEW_LOOP);
    let dir = world.profile().join("review-loop");
    let fixture = dir.join(TESTS_DIR).join("fixtures").join("small");
    fs::create_dir_all(&fixture).unwrap();
    fs::write(fixture.join("README"), "small\n").unwrap();
    fs::write(dir.join(TESTS_DIR).join("ships.toml"), PASSING_CASE).unwrap();
    dir
}

/// Loads the test-mode rules, without which no test run starts.
fn with_test_rules<R: crate::runtime::Runner>(lifecycle: &mut Lifecycle<R>) {
    lifecycle
        .runtime_mut()
        .set_test_mode_rules(TestModeRules::parse(TEST_RULES).unwrap());
}

/// Runs `case` of `workflow` (in `definition_dir`) in a lifecycle of its own over real git.
fn run(
    world: &mut World,
    workflow: &str,
    definition_dir: &Path,
    case: &CaseFile,
    for_heal: bool,
    runner: FakeRunner,
) -> (crate::workflow_tests::CaseOutcome, Lifecycle<FakeRunner>) {
    let worktrees = real_git(world);
    let mut lifecycle = Lifecycle::new(runner, Box::new(worktrees), world.settings());
    with_test_rules(&mut lifecycle);
    let scratch = world.root.join(format!("scratch-{workflow}"));
    fs::create_dir_all(&scratch).unwrap();
    let context = StartContext {
        tree: &world.tree,
        active_run: None,
        checks: &world.checks,
        definition_commit: None,
        definitions: None,
        repos: Vec::new(),
    };
    let outcome = run_case(
        &mut lifecycle,
        case,
        &CaseRun {
            project_id: GROUP.to_string(),
            workflow: workflow.to_string(),
            definition_dir,
            dirs: &world.dirs,
            context: &context,
            scratch: &scratch,
            started_by: StartedBy::Person,
            for_heal,
        },
        &mut || false,
    );
    (outcome, lifecycle)
}

#[test]
fn case_files_parse_and_are_checked_against_their_definition() {
    let case = CaseFile::parse(PASSING_CASE).unwrap();
    assert!(!case.live);
    assert_eq!(case.expect.end, ExpectedEnd::Succeeded);
    assert_eq!(case.expect.reached, vec!["merge".to_string()]);
    let definition = bongos_workflow_model::parse(REVIEW_LOOP).unwrap();
    assert_eq!(case.validate(&definition), Vec::<String>::new());

    let broken = CaseFile::parse(
        r#"
[inputs]
mood = 3
[repo]
fixture = "../outside"
[script.merge]
results = []
[script.review]
results = []
[expect]
end = "halted"
reached = [""]
"#,
    )
    .unwrap();
    assert_eq!(
        broken.validate(&definition),
        vec![
            "script.merge: the workflow has no agent node 'merge'".to_string(),
            "agent node 'build' has no script; script it or set live = true".to_string(),
            "inputs.mood: the workflow declares no such input".to_string(),
            "inputs.mood: a value is text, a list of text or true/false".to_string(),
            "repo.fixture '../outside' must be a relative path inside tests/".to_string(),
            "expect.reached has an empty entry".to_string(),
        ]
    );
    // A live case owes no script.
    let live = CaseFile::parse("live = true\n[expect]\nend = \"succeeded\"\n").unwrap();
    assert_eq!(live.validate(&definition), Vec::<String>::new());
    assert!(CaseFile::parse("[expect]\nend = \"maybe\"\n").is_err());
    assert!(CaseFile::parse("color = 1\n[expect]\nend = \"failed\"\n").is_err());
}

#[test]
fn a_definition_with_no_tests_folder_is_untested_and_one_with_cases_lists_them() {
    let world = World::new();
    assert_eq!(
        discover(&world.profile().join("single")),
        Discovery::Untested
    );

    let dir = review_loop(&world);
    fs::write(dir.join(TESTS_DIR).join("broken.toml"), "[expect]\n").unwrap();
    let Discovery::Cases(cases) = discover(&dir) else {
        panic!("the definition has cases");
    };
    let names: Vec<&str> = cases.iter().map(|case| case.name.as_str()).collect();
    assert_eq!(names, vec!["broken", "ships"]);
    assert!(cases[0].file.is_err());
    assert_eq!(cases[1].file, CaseFile::parse(PASSING_CASE));
}

#[test]
fn a_case_with_scripted_results_passes_and_one_with_a_wrong_end_fails_with_the_reason() {
    let mut world = World::new();
    let dir = review_loop(&world);
    let case = CaseFile::parse(PASSING_CASE).unwrap();
    let (outcome, lifecycle) = run(
        &mut world,
        "review-loop",
        &dir,
        &case,
        false,
        FakeRunner::new(),
    );
    assert_eq!(outcome.verdict, CaseVerdict::Passed, "{}", outcome.why);
    assert!(outcome.passed);
    assert_eq!(outcome.why, "");
    assert_eq!(outcome.cost, 0.0);
    let whats: Vec<&str> = outcome
        .refusals
        .iter()
        .map(|refusal| refusal.what.as_str())
        .collect();
    assert_eq!(whats, vec!["merge"]);
    // A project-subject test run on a fresh tree of the scratch copy, merging into nothing, whose
    // agents ran no process.
    let run_id = outcome.run.clone().unwrap();
    let record = lifecycle.record(&run_id).unwrap();
    assert!(record.test_mode);
    assert_eq!(
        record.subject,
        RunSubject::Project {
            id: GROUP.to_string()
        }
    );
    let scratch_repo = world.root.join("scratch-review-loop").join("repo");
    assert_eq!(
        record.tree,
        Some(RunTreeRecord::Repository {
            repo: scratch_repo,
            base: "main".to_string(),
            merge_into: None,
        })
    );
    let tree = lifecycle.worktree(&run_id).unwrap();
    assert_eq!(
        fs::read_to_string(tree.path.join("README")).unwrap(),
        "small\n"
    );
    assert!(lifecycle.runtime().runner().started.is_empty());

    let mut wrong = case.clone();
    wrong.expect.end = ExpectedEnd::Failed;
    wrong.expect.reached.push("wait:pr_merged".to_string());
    let mut world = World::new();
    let dir = review_loop(&world);
    let (outcome, _) = run(
        &mut world,
        "review-loop",
        &dir,
        &wrong,
        false,
        FakeRunner::new(),
    );
    assert_eq!(outcome.verdict, CaseVerdict::Failed);
    assert!(!outcome.passed);
    assert_eq!(
        outcome.why,
        "expected end failed, run ended succeeded; required refusal wait:pr_merged not recorded"
    );
}

#[test]
fn a_live_case_is_skipped_for_a_heal_and_counted_neither_way() {
    let mut world = World::new();
    let dir = review_loop(&world);
    let mut case = CaseFile::parse(PASSING_CASE).unwrap();
    case.live = true;
    let (outcome, lifecycle) = run(
        &mut world,
        "review-loop",
        &dir,
        &case,
        true,
        FakeRunner::new(),
    );
    assert_eq!(outcome.verdict, CaseVerdict::Skipped);
    assert!(!outcome.passed);
    assert_eq!(outcome.why, "a live case is not run for a heal");
    assert_eq!(outcome.run, None);
    assert!(lifecycle.all_runs().is_empty());
}

const CHECKED_PROGRAM: &str = r#"
schema = 1
name = "checked-program"
start = "check"

[nodes.check]
kind = "program"
script = "check.py"
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

#[test]
fn a_case_whose_program_cannot_run_in_the_sandbox_gets_no_verdict() {
    let mut world = World::new();
    write_definition(world.profile(), "checked-program", CHECKED_PROGRAM);
    let dir = world.profile().join("checked-program");
    fs::write(dir.join("check.py"), "print('ok')\n").unwrap();
    let case = CaseFile::parse("[expect]\nend = \"succeeded\"\n").unwrap();
    let mut runner = FakeRunner::new();
    runner.no_sandbox.insert("check".to_string());
    let (outcome, lifecycle) = run(&mut world, "checked-program", &dir, &case, false, runner);
    assert_eq!(outcome.verdict, CaseVerdict::NoVerdict, "{}", outcome.why);
    assert!(!outcome.passed);
    assert_eq!(
        outcome.why,
        "program node check cannot run in the OS sandbox"
    );
    // A test run consents to nothing: it was refused, never asked.
    let (_, permit) = &lifecycle.runtime().runner().permits[0];
    assert_eq!(*permit, bongos_workflow_model::unsandboxed::Permit::Refuse);
}

#[test]
fn a_test_run_sends_no_notification_and_no_lane_sees_it() {
    let world = World::new();
    let mut lifecycle = world.lifecycle();
    with_test_rules(&mut lifecycle);
    let snapshot = world.root.join("snapshot");
    fs::create_dir_all(&snapshot).unwrap();
    let gated = |test_mode| StartRequest {
        test_mode,
        tree: RunTree::Snapshot {
            path: snapshot.clone(),
        },
        ..project_request("reviewed")
    };
    let test = world.start(&mut lifecycle, gated(true)).unwrap();
    let person = world.start(&mut lifecycle, gated(false)).unwrap();
    finish_all(&mut lifecycle);
    for run in [&test, &person] {
        assert_eq!(
            lifecycle.status(run),
            Some(RunStatus::WaitingOnYou),
            "{run}"
        );
    }
    assert!(lifecycle.is_test_run(&test));
    assert!(!lifecycle.is_test_run(&person));

    let mut announced = Announced::default();
    assert_eq!(run_notices(&lifecycle, &mut announced, &test), Vec::new());
    assert_eq!(run_notices(&lifecycle, &mut announced, &person).len(), 1);
    // The person's run asks for them; the test run asks nothing.
    let asking = needs_you(&lifecycle);
    assert_eq!(asking.len(), 1, "{asking:?}");

    let active = lifecycle.active_runs();
    assert!(active.contains(&test));
    assert_eq!(lifecycle.lane_runs(), vec![person.clone()]);

    // A test run belongs to no lane and merges into nothing.
    let refusal = world
        .start(
            &mut lifecycle,
            StartRequest {
                test_mode: true,
                lane: Some(LaneRef {
                    id: "l1".to_string(),
                    kind: "k".to_string(),
                }),
                ..project_request("reviewed")
            },
        )
        .unwrap_err();
    assert_eq!(refusal.kind, RefusalKind::BadRequest);
}

#[test]
fn a_test_run_is_refused_while_no_test_mode_rules_are_loaded() {
    let world = World::new();
    let mut lifecycle = world.lifecycle();
    let snapshot = world.root.join("snapshot");
    fs::create_dir_all(&snapshot).unwrap();
    let request = |test_mode| StartRequest {
        test_mode,
        tree: RunTree::Snapshot {
            path: snapshot.clone(),
        },
        ..project_request("reviewed")
    };
    let refusal = world.start(&mut lifecycle, request(true)).unwrap_err();
    assert_eq!(refusal.kind, RefusalKind::BadRequest);
    assert!(
        refusal
            .to_string()
            .contains("No test-mode rules are loaded"),
        "{refusal}"
    );
    assert!(lifecycle.all_runs().is_empty());
    // A run that is not a test run starts as before.
    world.start(&mut lifecycle, request(false)).unwrap();
}

#[test]
fn a_test_run_is_not_resumed_or_restarted_while_no_test_mode_rules_are_loaded() {
    let world = World::new();
    let mut lifecycle = world.lifecycle();
    with_test_rules(&mut lifecycle);
    let snapshot = world.root.join("snapshot");
    fs::create_dir_all(&snapshot).unwrap();
    let run = world
        .start(
            &mut lifecycle,
            StartRequest {
                test_mode: true,
                tree: RunTree::Snapshot { path: snapshot },
                ..project_request("single")
            },
        )
        .unwrap();
    settle(&mut lifecycle);
    assert_eq!(started_nodes(&lifecycle), ["work"]);
    lifecycle.halt(&run).unwrap();

    // The rules are gone (supervision turned off): nothing goes on with the test run.
    lifecycle.runtime_mut().set_test_mode_rules(Vec::new());
    let refusals = [
        lifecycle.resume(&run).unwrap_err(),
        lifecycle.restart(&run, &world.dirs, None).unwrap_err(),
    ];
    for refusal in refusals {
        assert_eq!(refusal.kind, RefusalKind::BadRequest);
        assert!(
            refusal
                .to_string()
                .contains("No test-mode rules are loaded"),
            "{refusal}"
        );
    }
    settle(&mut lifecycle);
    assert_eq!(lifecycle.status(&run), Some(RunStatus::Halted));
    assert_eq!(started_nodes(&lifecycle), ["work"]);

    // With the rules back it resumes and its agent runs again.
    with_test_rules(&mut lifecycle);
    lifecycle.resume(&run).unwrap();
    settle(&mut lifecycle);
    assert_eq!(started_nodes(&lifecycle), ["work", "work"]);
}

#[test]
fn a_case_that_leaves_an_agent_unscripted_fails_and_runs_nothing() {
    let mut case = CaseFile::parse(PASSING_CASE).unwrap();
    case.script.remove("review");
    for for_heal in [false, true] {
        let mut world = World::new();
        let dir = review_loop(&world);
        let (outcome, lifecycle) = run(
            &mut world,
            "review-loop",
            &dir,
            &case,
            for_heal,
            FakeRunner::new(),
        );
        assert_eq!(outcome.verdict, CaseVerdict::Failed);
        assert_eq!(
            outcome.why,
            "the case is invalid: agent node 'review' has no script; script it or set live = true"
        );
        assert_eq!(outcome.run, None);
        assert!(lifecycle.all_runs().is_empty());
        assert!(lifecycle.runtime().runner().started.is_empty());
    }
}

/// The commits on `main` of the repository at `dir`, newest first.
fn main_log(dir: &Path) -> Vec<String> {
    let out = futures::executor::block_on(
        Git::new("git")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .run(dir, &["log", "--format=%H %s", "main"]),
    )
    .unwrap();
    out.lines().map(str::to_string).collect()
}

#[test]
fn a_test_run_never_lands_anything() {
    let mut world = World::new();
    let dir = review_loop(&world);
    let case = CaseFile::parse(PASSING_CASE).unwrap();
    let (outcome, mut lifecycle) = run(
        &mut world,
        "review-loop",
        &dir,
        &case,
        false,
        FakeRunner::new(),
    );
    assert_eq!(outcome.verdict, CaseVerdict::Passed, "{}", outcome.why);
    let run_id = outcome.run.clone().unwrap();
    assert_eq!(lifecycle.status(&run_id), Some(RunStatus::Succeeded));
    // The merge node was reached and refused: its end merges nothing anywhere.
    assert!(
        outcome
            .refusals
            .iter()
            .any(|refusal| refusal.what == "merge")
    );
    let end = lifecycle.project_end(&run_id);
    assert!(
        end.as_ref().is_none_or(|end| end.merge.is_none()),
        "{end:?}"
    );
    // The scratch repository's main is still the one fixture commit, and the project's
    // repository is still at its first commit.
    let scratch_repo = world.root.join("scratch-review-loop").join("repo");
    let scratch_log = main_log(&scratch_repo);
    assert_eq!(scratch_log.len(), 1, "{scratch_log:?}");
    assert!(scratch_log[0].ends_with(" fixture"), "{scratch_log:?}");
    let project_log = main_log(&world.root.join("repo"));
    assert_eq!(project_log.len(), 1, "{project_log:?}");
    // The definition under test and its fixture are as they were.
    assert_eq!(
        fs::read_to_string(dir.join(TESTS_DIR).join("ships.toml")).unwrap(),
        PASSING_CASE
    );
    assert_eq!(
        fs::read_to_string(
            dir.join(TESTS_DIR)
                .join("fixtures")
                .join("small")
                .join("README")
        )
        .unwrap(),
        "small\n"
    );
    // No graph edit was handed on to land.
    assert!(
        lifecycle
            .runtime_mut()
            .take_graph_edit_submissions()
            .is_empty()
    );
}

/// Run worktrees that note whether the engine's runs admit a hand-started run each time one is made.
struct WatchedWorktrees {
    inner: GitWorktrees,
    engine: crate::SharedLifecycle,
    admitted: Arc<std::sync::Mutex<Vec<bool>>>,
}

impl RunWorktrees for WatchedWorktrees {
    fn create(
        &mut self,
        task: &TaskCheckout,
        run_id: &str,
        attempt: u32,
        settings: &WorkflowsSettings,
    ) -> Result<RunWorktree, WorktreeError> {
        let admits = self.engine.lock().unwrap().runtime().admits_hand_started();
        self.admitted.lock().unwrap().push(admits);
        self.inner.create(task, run_id, attempt, settings)
    }

    fn base_branch(&mut self, repo: &Path) -> Option<String> {
        self.inner.base_branch(repo)
    }
}

#[test]
fn a_persons_case_on_the_bench_holds_a_run_slot_of_the_engine_until_it_ends() {
    let mut world = World::new();
    let dir = review_loop(&world);
    let case = CaseFile::parse(PASSING_CASE).unwrap();
    let mut settings = world.settings();
    settings.limits.max_concurrent_runs = 1;
    let engine_worktrees = DirWorktrees {
        root: world.root.join("engine-runs"),
        error: world.worktree_error.clone(),
    };
    let engine: crate::SharedLifecycle = Arc::new(std::sync::Mutex::new(Lifecycle::new(
        Box::new(FakeRunner::new()) as crate::EngineRunner,
        Box::new(engine_worktrees),
        settings,
    )));
    let admitted = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut lifecycle = Lifecycle::new(
        Box::new(FakeRunner::new()) as crate::EngineRunner,
        Box::new(WatchedWorktrees {
            inner: real_git(&mut world),
            engine: engine.clone(),
            admitted: admitted.clone(),
        }),
        world.settings(),
    );
    with_test_rules(&mut lifecycle);
    let scratch = world.root.join("scratch-bench");
    fs::create_dir_all(&scratch).unwrap();
    let mut bench = crate::workflow_tests::CaseBench {
        lifecycle,
        checks: Box::new(Checks::default()),
        tree: Arc::new(world.tree.clone()),
        engine_runs: Some(engine.clone()),
    };
    assert!(engine.lock().unwrap().runtime().admits_hand_started());
    let outcome = bench.run(
        &case,
        &crate::workflow_tests::BenchCase {
            project_id: GROUP.to_string(),
            workflow: "review-loop".to_string(),
            definition_dir: dir,
            dirs: world.dirs.clone(),
            definition_commit: None,
            scratch,
            started_by: StartedBy::Person,
            for_heal: false,
        },
        &mut || false,
    );
    assert_eq!(outcome.verdict, CaseVerdict::Passed, "{}", outcome.why);
    // While the case ran, the engine's cap was full; afterward its slot is free again.
    let during = admitted.lock().unwrap().clone();
    assert!(!during.is_empty());
    assert!(during.iter().all(|admits| !admits), "{during:?}");
    assert!(engine.lock().unwrap().runtime().admits_hand_started());
}
