//! Tests of a project run's checks subject ([`crate::project_run`]): a named set read at the
//! project's master, run through the engine's prepared runs on the run's tree, with the workflow
//! engine's answers faked. Real check scripts; no agent, model or wall clock.

use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::rc::Rc;

use bongos_checks_model::evidence::{EvidenceRecord, StartedBy};
use bongos_checks_model::flaky::TestVerdict;
use bongos_checks_model::verdict::{NoVerdictReason, Verdict};
use bongos_workflow_model::NodeKey;
use gpui::TestAppContext;

use crate::base_run_tests::branch_off;
use crate::detached_task_tests::linked_tree;
use crate::engine::{PreparedRun, Refusal, RunChecksRequest, RunReport};
use crate::engine_tests::{TASK, World, finish, flaky_world, settle_until, when_blocked};
use crate::evidence_store::{done_record, scan_records, task_prefix};
use crate::flaky_file_tests::filing_queue;
use crate::flaky_seams::FlakyQueueRegistry;
use crate::project_run::{NO_CODE_TREE, TREE_NOT_MADE, open};
use crate::subject::run_subject;
use crate::task_tree::ProjectRunTree;
use crate::test_support::fakes::FakeQueue;
use crate::test_support::{commit_everything, write_file};

const RUN: &str = "r1";
pub(crate) const PROJECT: &str = "p1";

/// `docs` logs its name to `order` in the tree it runs in; `tests` is one part that blocks when
/// `block-at` holds 1.
const SETS: [(&str, &str); 3] = [
    (
        "docs",
        "[[check]]\nname = \"docs\"\nrun = \"checks/check-log\"\n",
    ),
    (
        "tests",
        "[[check]]\nname = \"tests\"\nrun = \"checks/part-log\"\n",
    ),
    ("empty", ""),
];

/// Writes the named sets onto the world's master and commits them.
pub(crate) fn add_sets(world: &World, sets: &[(&str, &str)]) {
    let repository = world.repo.location().repository.clone();
    for (name, text) in sets {
        write_file(
            &repository,
            &format!("definitions/checks/sets/{name}.toml"),
            text,
        );
    }
    commit_everything(&repository, "add the sets");
}

/// The project run `r1` of project task `p1` on `tree`, `repo` its repository, from no base.
pub(crate) fn facts(path: Option<PathBuf>, repo: Option<PathBuf>) -> ProjectRunTree {
    ProjectRunTree {
        project: PROJECT.to_string(),
        path,
        repo,
        base: None,
    }
}

/// A world with [`SETS`], whose project run `r1` works in the world's tree and whose project is
/// open.
fn subject_world(cx: &mut TestAppContext) -> World {
    let world = World::new(cx, true);
    add_sets(&world, &SETS);
    *world.runs.project_run.borrow_mut() =
        Some(facts(Some(world.tree.clone()), Some(world.tree.clone())));
    world.open_project_task(PROJECT);
    world
}

fn key() -> NodeKey {
    NodeKey::new("verify", 1)
}

fn open_set(
    world: &World,
    cx: &mut TestAppContext,
    key: &NodeKey,
    set: &str,
) -> Result<PreparedRun, Refusal> {
    world
        .engine
        .read_with(cx, |engine, cx| open(engine, RUN, key, set, cx))
}

fn request(key: &NodeKey) -> RunChecksRequest {
    RunChecksRequest {
        task_id: run_subject(RUN),
        checks: None,
        clean: false,
        started_by: StartedBy::Run {
            run_id: RUN.to_string(),
            node_key: key.to_string(),
        },
        node: Some((RUN.to_string(), key.clone())),
        params: None,
    }
}

async fn run_prepared(
    world: &World,
    cx: &mut TestAppContext,
    key: &NodeKey,
    prepared: PreparedRun,
) -> RunReport {
    world
        .engine
        .update(cx, |engine, cx| {
            engine.run_prepared(request(key), prepared, cx)
        })
        .await
}

/// Every record of the run's subject in the project's store.
fn subject_records(world: &World) -> Vec<EvidenceRecord> {
    world
        .writer()
        .read(|read| scan_records(read, &task_prefix(&run_subject(RUN))))
        .unwrap()
}

fn lines(path: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

#[gpui::test]
async fn a_subject_run_records_under_the_run_and_never_touches_a_task(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = subject_world(cx);
    let rows_before = world
        .engine
        .read_with(cx, |engine, cx| engine.status(TASK, cx))
        .unwrap()
        .section;

    let prepared = open_set(&world, cx, &key(), "docs").unwrap();
    assert!(prepared.file_flaky);
    assert!(prepared.env.is_none());
    assert!(
        prepared.task.state.is_none(),
        "the project's writer is used"
    );
    assert_eq!(prepared.task.task_id, run_subject(RUN));
    assert_eq!(prepared.task.base_branch, None);
    assert!(prepared.task.code_repositories.contains(&world.tree));
    let report = run_prepared(&world, cx, &key(), prepared).await;

    assert_eq!(report.results()[0].verdict, Verdict::Pass, "{report:?}");
    assert_eq!(world.lines("order"), ["docs"]);
    let records = subject_records(&world);
    assert_eq!(records.len(), 1, "{records:?}");
    let record = &records[0];
    assert_eq!(record.task_id, run_subject(RUN));
    assert_eq!(record.project_run.as_deref(), Some(RUN));
    assert!(!record.counts_for_rows());
    assert_eq!(report.results()[0].record_id.as_ref(), Some(&record.id));
    // No task's record, done record or row changed.
    assert!(world.records("docs").is_empty());
    let done = world.writer().read(|read| done_record(read, TASK)).unwrap();
    assert!(done.is_none());
    let subject_done = world
        .writer()
        .read(|read| done_record(read, &run_subject(RUN)))
        .unwrap();
    assert!(subject_done.is_none());
    let rows_after = world
        .engine
        .read_with(cx, |engine, cx| engine.status(TASK, cx))
        .unwrap()
        .section;
    assert_eq!(rows_before, rows_after);
}

#[gpui::test]
async fn an_unknown_or_empty_set_is_refused_naming_it_and_nothing_is_written(
    cx: &mut TestAppContext,
) {
    let world = subject_world(cx);

    let unknown = open_set(&world, cx, &key(), "nope").err().unwrap();
    assert_eq!(
        unknown,
        Refusal::UnknownSet {
            set: "nope".to_string()
        }
    );
    assert_eq!(unknown.to_string(), "check set 'nope' does not exist");
    let empty = open_set(&world, cx, &key(), "empty").err().unwrap();
    assert!(
        matches!(&empty, Refusal::NoChecks { task } if task.contains("'empty'")),
        "{empty:?}"
    );
    assert!(subject_records(&world).is_empty());
}

#[gpui::test]
async fn a_work_directory_or_a_pending_worktree_is_refused(cx: &mut TestAppContext) {
    let world = subject_world(cx);

    *world.runs.project_run.borrow_mut() = Some(facts(None, None));
    let work = open_set(&world, cx, &key(), "docs").err().unwrap();
    assert!(
        matches!(&work, Refusal::NotPrepared { why, .. } if why == NO_CODE_TREE),
        "{work:?}"
    );
    assert!(work.to_string().ends_with("the run has no code tree"));

    *world.runs.project_run.borrow_mut() = Some(facts(None, Some(world.tree.clone())));
    let pending = open_set(&world, cx, &key(), "docs").err().unwrap();
    assert!(
        matches!(&pending, Refusal::NotPrepared { why, .. } if why == TREE_NOT_MADE),
        "{pending:?}"
    );
    assert!(
        pending
            .to_string()
            .ends_with("the run's tree is not made yet")
    );
    assert!(subject_records(&world).is_empty());
}

#[gpui::test]
async fn a_branch_key_runs_in_the_branch_worktree(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = subject_world(cx);
    let mut branch_key = key();
    branch_key.branch = vec![("fan".to_string(), 1)];

    // No branch worktree: refused, never the run's own tree in its stead.
    let missing = open_set(&world, cx, &branch_key, "docs").err().unwrap();
    assert!(matches!(missing, Refusal::NoTree { .. }), "{missing:?}");

    let branch = linked_tree(&world, "branch-tree");
    *world.runs.branch.borrow_mut() = Some(branch.clone());
    let prepared = open_set(&world, cx, &branch_key, "docs").unwrap();
    assert_eq!(prepared.tree.path, branch);
    let report = run_prepared(&world, cx, &branch_key, prepared).await;

    assert_eq!(report.results()[0].verdict, Verdict::Pass, "{report:?}");
    assert_eq!(lines(&branch.join("order")), ["docs"]);
    assert!(world.lines("order").is_empty());
}

#[gpui::test]
async fn a_closed_project_is_refused_no_state_naming_the_run(cx: &mut TestAppContext) {
    let world = World::new(cx, true);
    add_sets(&world, &SETS);
    *world.runs.project_run.borrow_mut() =
        Some(facts(Some(world.tree.clone()), Some(world.tree.clone())));

    let refused = open_set(&world, cx, &key(), "docs").err().unwrap();
    assert_eq!(
        refused,
        Refusal::NoState {
            task: run_subject(RUN)
        }
    );
    let writer = world
        .engine
        .read_with(cx, |engine, cx| engine.run_writer(RUN, cx).err());
    assert_eq!(
        writer,
        Some(Refusal::NoState {
            task: run_subject(RUN)
        })
    );

    world.open_project_task(PROJECT);
    assert!(
        world
            .engine
            .read_with(cx, |engine, cx| engine.run_writer(RUN, cx).is_ok())
    );
}

#[gpui::test]
async fn a_second_run_of_the_same_subject_is_refused_running(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let world = subject_world(cx);
    world.write("block-at", "1\n");
    let reaching = when_blocked(&world, 1);

    let first_prepared = open_set(&world, cx, &key(), "tests").unwrap();
    let first = world.engine.update(cx, |engine, cx| {
        engine.run_prepared(request(&key()), first_prepared, cx)
    });
    reaching.await.unwrap();
    let second = open_set(&world, cx, &key(), "tests").unwrap();
    let refused = run_prepared(&world, cx, &key(), second).await;
    assert_eq!(
        refused.refusal(),
        Some(&Refusal::Running {
            task: run_subject(RUN)
        })
    );

    assert!(
        world
            .engine
            .update(cx, |engine, _| engine.cancel(&run_subject(RUN)))
    );
    let report = finish(cx, first);
    world.forget("block-at");
    assert_eq!(
        report.results()[0].verdict,
        Verdict::NoVerdict(NoVerdictReason::Cancelled)
    );
}

/// The whole run fails `billing::invoice`, which no registry knows; run alone it passes.
const FIRST_FLAKE_SCRIPT: &str = "#!/bin/sh
if [ \"${BONGOS_CHECK_SCOPE-}\" = items ]; then
    printf '{\"summary\":\"1 passed\"}' > \"$BONGOS_CHECK_RESULT\"
    exit 0
fi
printf '{\"summary\":\"1 failed\",\"failing\":[\"billing::invoice\"]}' > \"$BONGOS_CHECK_RESULT\"
exit 1
";

#[gpui::test]
async fn with_no_base_a_first_time_flake_is_unclassified(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (world, _pool) = flaky_world(cx);
    let repository = world.repo.location().repository.clone();
    let script = repository.join("definitions/checks/first-flake");
    std::fs::write(&script, FIRST_FLAKE_SCRIPT).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    add_sets(
        &world,
        &[(
            "flake",
            "[[check]]\nname = \"flake\"\nrun = \"checks/first-flake\"\nresult_file = true\n",
        )],
    );
    *world.runs.project_run.borrow_mut() =
        Some(facts(Some(world.tree.clone()), Some(world.tree.clone())));
    world.open_project_task(PROJECT);

    let prepared = open_set(&world, cx, &key(), "flake").unwrap();
    let report = run_prepared(&world, cx, &key(), prepared).await;
    cx.run_until_parked();

    assert_eq!(report.results()[0].verdict, Verdict::Fail, "{report:?}");
    let whole: Vec<EvidenceRecord> = subject_records(&world)
        .into_iter()
        .filter(|record| record.variant.params.is_none())
        .collect();
    assert_eq!(whole.len(), 1, "{whole:?}");
    let outcome = whole[0]
        .flaky
        .clone()
        .expect("the outcome is on the record");
    assert!(
        matches!(outcome.tests[0].verdict, TestVerdict::Unclassified { .. }),
        "{outcome:?}"
    );
    assert!(!outcome.clears(&whole[0].failing));
}

// One registry, two kinds of run: a failure run through task `l1`'s run and through project run
// `r1` (a subject run) against the same registry and history classifies the same.

/// The whole run of `suite` fails `key`. Run alone it passes, except on the base tree (whose
/// `marker.txt` is the base's) when `fails_at_base`. Logs its scope to `scope-log`.
fn table_script(key: &str, fails_at_base: bool) -> String {
    let at_base = if fails_at_base { "yes" } else { "no" };
    format!(
        "#!/bin/sh
echo \"${{BONGOS_CHECK_SCOPE-unset}}\" >> scope-log
if [ \"${{BONGOS_CHECK_SCOPE-}}\" = items ]; then
    if [ {at_base} = yes ] && grep -q '^base of' marker.txt; then
        printf '{{\"summary\":\"1 failed\",\"failing\":[\"{key}\"]}}' > \"$BONGOS_CHECK_RESULT\"
        exit 1
    fi
    printf '{{\"summary\":\"1 passed\"}}' > \"$BONGOS_CHECK_RESULT\"
    exit 0
fi
printf '{{\"summary\":\"1 failed\",\"failing\":[\"{key}\"]}}' > \"$BONGOS_CHECK_RESULT\"
exit 1
"
    )
}

/// The set the subject run runs: the task's `suite`, the same script on the same pool.
const SUITE_SET: &str = "[[check]]\nname = \"suite\"\nrun = \"checks/flaky-log\"\nresult_file = true\nneeds = [\"gpu\"]\n";

/// A [`flaky_world`] whose `suite` runs [`table_script`] for `key`, whose task tree is one commit
/// past `main` (its base), with the set `suite` for project run `r1` on the same tree from the
/// same base, the run's workflow `verify`, and a fix queue that keeps every sighting. With
/// `base` off, the project run has no base branch.
fn table_world(
    cx: &mut TestAppContext,
    key: &str,
    fails_at_base: bool,
    base: bool,
) -> (World, crate::pools_tests::FakePool, FakeQueue) {
    let (world, pool) = flaky_world(cx);
    let repository = world.repo.location().repository.clone();
    let script = repository.join("definitions/checks/flaky-log");
    std::fs::write(&script, table_script(key, fails_at_base)).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    add_sets(&world, &[("suite", SUITE_SET)]);
    branch_off(&world.tree, "app");
    *world.runs.project_run.borrow_mut() = Some(ProjectRunTree {
        base: base.then(|| "main".to_string()),
        ..facts(Some(world.tree.clone()), Some(world.tree.clone()))
    });
    *world.runs.workflow.borrow_mut() = Some("verify".to_string());
    world.open_project_task(PROJECT);
    let queue = filing_queue();
    cx.update(|cx| FlakyQueueRegistry::set(Rc::new(queue.clone()), cx));
    (world, pool, queue)
}

/// The whole run's record of `suite` (not a rerun) among `records`, the newest.
fn whole_of(records: Vec<EvidenceRecord>) -> EvidenceRecord {
    records
        .into_iter()
        .filter(|record| record.check == "suite" && record.variant.params.is_none())
        .max_by(|a, b| a.id.cmp(&b.id))
        .expect("the whole run's record")
}

/// Runs `suite` once for task `l1`; its verdict and the whole run's record.
async fn task_run(world: &World, cx: &mut TestAppContext) -> (Verdict, EvidenceRecord) {
    let report = world.run(cx, world.only(&["suite"])).await;
    cx.run_until_parked();
    let verdict = report.results()[0].verdict.clone();
    (verdict, whole_of(world.records("suite")))
}

/// Runs the set `suite` once, clean, for project run `r1`; its verdict and the whole run's
/// record.
async fn subject_run(world: &World, cx: &mut TestAppContext) -> (Verdict, EvidenceRecord) {
    let prepared = open_set(world, cx, &key(), "suite").unwrap();
    let report = world
        .engine
        .update(cx, |engine, cx| {
            engine.run_prepared(
                RunChecksRequest {
                    clean: true,
                    ..request(&key())
                },
                prepared,
                cx,
            )
        })
        .await;
    cx.run_until_parked();
    let verdict = report.results()[0].verdict.clone();
    (verdict, whole_of(subject_records(world)))
}

/// What a test's verdict says, without the ids of the reruns it rests on.
fn class(verdict: &TestVerdict) -> String {
    match verdict {
        TestVerdict::Known { .. } => "known".to_string(),
        TestVerdict::KnownNotRerun => "known, not rerun".to_string(),
        TestVerdict::FirstTime { .. } => "first time".to_string(),
        TestVerdict::Regression { .. } => "regression".to_string(),
        TestVerdict::FailsAtBase { .. } => "fails at base".to_string(),
        TestVerdict::NotAccepted { why } => format!("not accepted: {why}"),
        TestVerdict::Unclassified { why } => format!("unclassified: {why}"),
    }
}

/// The flaky outcome of `record`: each test's class and whether it clears the record's fail.
fn outcome_of(record: &EvidenceRecord) -> (Vec<(String, String)>, bool) {
    let outcome = record.flaky.clone().expect("the outcome is on the record");
    let tests = outcome
        .tests
        .iter()
        .map(|test| (test.key.clone(), class(&test.verdict)))
        .collect();
    (tests, outcome.clears(&record.failing))
}

#[gpui::test]
async fn a_task_run_and_a_subject_run_classify_a_failure_the_same_against_one_registry(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    // (the failing test, whether it fails alone at the base, its class, whether it clears)
    let rows = [
        // A registered flaky failure.
        ("billing::retry", false, "known", true),
        // An unregistered failure that passes at the base.
        ("billing::invoice", false, "first time", true),
        // An unregistered failure that fails at the base.
        (
            "billing::ledger",
            true,
            "unclassified: passed at the tip, failed at the base commit",
            false,
        ),
    ];
    for (test, fails_at_base, expected, clears) in rows {
        let (world, pool, queue) = table_world(cx, test, fails_at_base, true);

        let (task_verdict, task_record) = task_run(&world, cx).await;
        let (subject_verdict, subject_record) = subject_run(&world, cx).await;

        assert_eq!(subject_record.project_run.as_deref(), Some(RUN), "{test}");
        assert_eq!(task_record.project_run, None, "{test}");
        assert_eq!(task_verdict, Verdict::Fail, "{test}");
        assert_eq!(subject_verdict, task_verdict, "{test}");
        let task_outcome = outcome_of(&task_record);
        assert_eq!(
            task_outcome,
            (vec![(test.to_string(), expected.to_string())], clears),
            "{test}"
        );
        assert_eq!(outcome_of(&subject_record), task_outcome, "{test}");
        // Both runs reran the test alone the same way: three at the tip, and for a test not in
        // the registry that passed there, at the base.
        let reruns = |records: Vec<EvidenceRecord>| {
            let mut kinds: Vec<_> = records
                .iter()
                .filter_map(|record| record.variant.params.as_ref())
                .map(|params| (format!("{:?}", params.tree), params.repeat_index))
                .collect();
            kinds.sort();
            kinds
        };
        assert_eq!(
            reruns(subject_records(&world)),
            reruns(world.records("suite")),
            "{test}"
        );
        // A cleared test is filed from both runs, into the one item of its signature; the
        // subject's sighting names the run in place of a task.
        if clears {
            settle_until(cx, "both sightings are filed", || {
                queue
                    .sightings("fixes#1")
                    .iter()
                    .any(|sighting| sighting.evidence == subject_record.id)
            });
            assert_eq!(queue.items().len(), 1, "{test}");
            let named: Vec<(String, String)> = queue
                .sightings("fixes#1")
                .into_iter()
                .map(|sighting| (sighting.evidence, sighting.task))
                .collect();
            assert!(
                named.contains(&(task_record.id.clone(), TASK.to_string())),
                "{named:?}"
            );
            assert!(
                named.contains(&(
                    subject_record.id.clone(),
                    "run r1 of workflow verify".to_string()
                )),
                "{named:?}"
            );
        } else {
            assert!(queue.items().is_empty(), "{test}: {:?}", queue.items());
        }
        pool.assert_all_released();
    }
}

#[gpui::test]
async fn removing_the_entry_makes_the_same_failure_count_against_the_next_subject_run(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    // No base: a test not in the registry can never be cleared as a first-time flake.
    let (world, _pool, _queue) = table_world(cx, "billing::retry", false, false);

    let (_, registered) = subject_run(&world, cx).await;
    assert_eq!(
        outcome_of(&registered),
        (
            vec![("billing::retry".to_string(), "known".to_string())],
            true
        )
    );

    let repository = world.repo.location().repository.clone();
    write_file(
        &repository,
        "definitions/checks/flaky.toml",
        "version = 1\n\n[registry]\nqueue = \"fixes\"\n",
    );
    commit_everything(&repository, "remove the entry");
    let (verdict, removed) = subject_run(&world, cx).await;

    assert_ne!(removed.id, registered.id);
    assert_eq!(verdict, Verdict::Fail);
    let (tests, clears) = outcome_of(&removed);
    assert!(!clears, "{tests:?}");
    assert_eq!(tests.len(), 1);
    assert_eq!(
        tests,
        [(
            "billing::retry".to_string(),
            "unclassified: the base tree could not be built".to_string()
        )]
    );
}

#[gpui::test]
async fn a_run_s_task_and_writer_come_from_the_repository_it_was_placed_in(
    cx: &mut TestAppContext,
) {
    // As in a project the product made: the run's subject (its top task `p1`) has another id
    // than the repository, and no lookup by the task finds the repository.
    let world = World::new(cx, true);
    add_sets(&world, &SETS);
    *world.runs.project_run.borrow_mut() =
        Some(facts(Some(world.tree.clone()), Some(world.tree.clone())));
    assert_ne!(world.repo.location().id, PROJECT);
    let task_and_writer = |world: &World, cx: &mut TestAppContext| {
        world.engine.read_with(cx, |engine, cx| {
            engine
                .run_task_and_writer(RUN, Some("docs"), cx)
                .map(|(task, _)| task.project.location().id.clone())
        })
    };
    assert!(matches!(
        task_and_writer(&world, cx),
        Err(Refusal::NotPrepared { .. })
    ));

    *world.runs.placed.borrow_mut() = Some(world.repo.clone());
    assert_eq!(
        task_and_writer(&world, cx),
        Ok(world.repo.location().id.clone())
    );
}
