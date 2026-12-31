//! Tests of the checks node run detached, as a branch of a spread fan-out, and of the adoption of
//! the evidence it brings back ([`crate::workflow_node::ChecksNode`] as a [`DetachedBuiltin`]).
//! The detached runs run real check scripts in a linked worktree of the test world's tree; the
//! adoptions take bundles built here. The engine's clock is a fake the tests advance, and the fix
//! queue is a fake held in memory.

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use bongos_checks_model::bundle::{EvidenceBundle, HistoryEntry};
use bongos_checks_model::evidence::{EvidenceRecord, StartedBy};
use bongos_checks_model::flaky::{
    FlakeHistory, FlakeId, FlakyOutcome, Platform, Registry, TestOutcome, TestVerdict,
};
use bongos_checks_model::section::Tone;
use bongos_checks_model::verdict::Verdict;
use bongos_project_repo::StateWriter;
use bongos_workflow::builtin_nodes::{
    DetachedBuiltin as _, DetachedBuiltinJob, DetachedBuiltinOutcome, NodeSubject,
};
use bongos_workflow::detached::DEADLINE_GRACE;
use bongos_workflow_model::NodeKey;
use gpui::{BorrowAppContext as _, TestAppContext};
use serde_json::{Value, json};
use settings::SettingsStore;

use crate::detached_task::{EphemeralTask, FrozenOutcomes, open, parse_history};
use crate::detached_task_tests::{linked_tree, stateless};
use crate::engine::{Refusal, RunChecksRequest};
use crate::engine_tests::{TASK, World, finish, settle_until};
use crate::evidence_store::{delete_record, record_key, scan_records, store_record, task_prefix};
use crate::flaky_file_tests::filing_queue;
use crate::flaky_history::{append_outcomes_in, history_for};
use crate::flaky_seams::FlakyQueueRegistry;
use crate::flaky_state::scan_pending;
use crate::pools_tests::FakeClock;
use crate::test_support::fakes::FakeQueue;
use crate::test_support::{commit_everything, record};
use crate::workflow_node::ChecksNode;
use bongos_pools_model::ItemState;

/// `suite` fails `billing::retry` in a whole run and passes it run alone; `shard` fails
/// `billing::retry` the first time it runs in a tree and passes after; `slow` is one part of
/// the blocking part script.
const CHECKS: &str = "
[[checks.check]]
name = \"suite\"
run = \"checks/flaky-log\"
result_file = true

[[checks.check]]
name = \"shard\"
run = \"checks/flaky-once\"
result_file = true

[[checks.check]]
name = \"slow\"
run = \"checks/part-log\"
";

/// Registers `billing::retry` of `suite` (item `fixes#1`) and of `shard` (item `fixes#2`).
const REGISTRY: &str = "version = 1

[registry]
queue = \"fixes\"

[[test]]
check = \"suite\"
key = \"billing::retry\"
item = \"fixes#1\"

[[test]]
check = \"shard\"
key = \"billing::retry\"
item = \"fixes#2\"
";

/// Fails `billing::retry` in a whole run, passes it run alone (with items). Logs its scope.
const FLAKY_LOG: &str = "#!/bin/sh
echo \"${BONGOS_CHECK_SCOPE-unset}\" >> scope-log
if [ \"${BONGOS_CHECK_SCOPE-}\" = items ]; then
    printf '{\"summary\":\"1 passed\"}' > \"$BONGOS_CHECK_RESULT\"
    exit 0
fi
printf '{\"summary\":\"1 failed\",\"failing\":[\"billing::retry\"]}' > \"$BONGOS_CHECK_RESULT\"
exit 1
";

/// Fails `billing::retry` the first time it runs in a tree, passes every later time. Logs each
/// run. Every file it writes in the tree is ignored there.
const FLAKY_ONCE: &str = "#!/bin/sh
echo run >> scope-log
if [ -f scope-flaked ]; then
    printf '{\"summary\":\"1 passed\"}' > \"$BONGOS_CHECK_RESULT\"
    exit 0
fi
touch scope-flaked
printf '{\"summary\":\"1 failed\",\"failing\":[\"billing::retry\"]}' > \"$BONGOS_CHECK_RESULT\"
exit 1
";

const LABEL: &str = "branch 2 of 'shard'";

fn signature(check: &str) -> String {
    Registry::signature(&FlakeId::new(check, "billing::retry"), Platform::default())
}

/// A world whose task `l1` runs [`CHECKS`] with [`REGISTRY`] at master, the flaky registry on
/// (parameterized runs classified too), a fake fix queue holding the open items `fixes#1` and
/// `fixes#2`, and a clock that moves only when a test advances it.
pub(crate) fn world(cx: &mut TestAppContext) -> (World, Rc<FakeClock>, FakeQueue) {
    let clock = FakeClock::manual();
    let world = World::with_checks(cx, true, clock.clone(), CHECKS);
    let repository = world.repo.location().repository.clone();
    let checks = repository.join("definitions/checks");
    std::fs::write(checks.join("flaky.toml"), REGISTRY).unwrap();
    for (name, script) in [("flaky-log", FLAKY_LOG), ("flaky-once", FLAKY_ONCE)] {
        let path = checks.join(name);
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    commit_everything(&repository, "add the flaky registry");
    world.open_project();
    let scratch = world.root().join("scratch");
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let checks = content.task_checks.get_or_insert_default();
                checks.flaky_registry = Some(true);
                checks.flaky_parameterized = Some(true);
                checks.scratch_dir = Some(scratch.to_string_lossy().into_owned());
            });
        });
    });
    let queue = filing_queue()
        .with_item(&signature("suite"), ItemState::Open)
        .with_item(&signature("shard"), ItemState::Open);
    cx.update(|cx| FlakyQueueRegistry::set(Rc::new(queue.clone()), cx));
    (world, clock, queue)
}

pub(crate) fn node(world: &World, cx: &mut TestAppContext) -> Arc<ChecksNode> {
    cx.update(|cx| ChecksNode::new(&world.engine, cx)).0
}

/// The job of branch 2 of the fan `shard` running `checks` of task `l1` on `tree`, with a fresh
/// scratch folder and a node `max_minutes` of 150.
pub(crate) fn job(world: &World, tree: &Path, checks: &[&str]) -> DetachedBuiltinJob {
    let mut with = toml::Table::new();
    with.insert(
        "checks".to_string(),
        toml::Value::Array(
            checks
                .iter()
                .map(|check| toml::Value::String(check.to_string()))
                .collect(),
        ),
    );
    DetachedBuiltinJob {
        node: "verify".to_string(),
        label: LABEL.to_string(),
        item: None,
        with,
        tree: tree.to_path_buf(),
        scratch: world.root().join("job-scratch"),
        run: None,
        task: Some(TASK.to_string()),
        repo: Some("app".to_string()),
        base_branch: Some("main".to_string()),
        project: Some(stateless(world)),
        code_repository: world.tree.clone(),
        frozen: None,
        deadline: Duration::from_secs(150 * 60) + DEADLINE_GRACE,
        max_minutes: Some(150),
        env: Vec::new(),
    }
}

pub(crate) async fn run(
    node: &ChecksNode,
    cx: &mut TestAppContext,
    job: DetachedBuiltinJob,
) -> DetachedBuiltinOutcome {
    cx.update(|cx| node.run(job, cx)).await
}

pub(crate) fn bundle_of(outcome: &DetachedBuiltinOutcome) -> EvidenceBundle {
    EvidenceBundle::parse(outcome.bundle.as_deref().expect("the run has a bundle")).unwrap()
}

fn lines(tree: &Path, name: &str) -> Vec<String> {
    std::fs::read_to_string(tree.join(name))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

/// The records of `check` in `state`, oldest first.
fn records_in(state: &StateWriter, check: &str) -> Vec<EvidenceRecord> {
    let mut records: Vec<EvidenceRecord> = state
        .read(|read| scan_records(read, &task_prefix(TASK)))
        .unwrap()
        .into_iter()
        .filter(|record| record.check == check)
        .collect();
    records.sort_by(|a, b| a.id.cmp(&b.id));
    records
}

/// The one record of a bundle that is not a flaky rerun.
pub(crate) fn whole_record(bundle: &EvidenceBundle) -> &EvidenceRecord {
    let whole: Vec<&EvidenceRecord> = bundle
        .records
        .iter()
        .filter(|record| {
            record
                .variant
                .params
                .as_ref()
                .is_none_or(|params| !params.flaky_rerun)
        })
        .collect();
    assert_eq!(whole.len(), 1, "{whole:?}");
    whole[0]
}

fn pending_in(state: &StateWriter) -> Vec<String> {
    state
        .read(scan_pending)
        .unwrap()
        .into_iter()
        .map(|(signature, _)| signature)
        .collect()
}

#[gpui::test]
async fn a_detached_run_reruns_a_registered_flake_inside_the_run_passes_with_a_note_and_files_nothing(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let (world, _clock, queue) = world(cx);
    let node = node(&world, cx);
    let tree = linked_tree(&world, "branch-tree");
    let mut job = job(&world, &tree, &["shard"]);
    job.with.insert(
        "item".to_string(),
        toml::Value::String("{{item}}".to_string()),
    );
    job.item = Some("shard-3".to_string());
    let scratch = job.scratch.clone();

    let outcome = run(&node, cx, job).await;
    cx.run_until_parked();

    assert_eq!(outcome.failure, None, "{outcome:?}");
    let result = outcome.result.clone().expect("a result");
    // The fail cleared as a flake: the node passes, the note in its summary.
    assert_eq!(result["verdict"], "pass", "{result}");
    assert!(
        result["summary"].as_str().unwrap().contains("flaky"),
        "{result}"
    );
    assert_eq!(
        result["cleared"],
        json!(["shard: billing::retry (shard-3)"])
    );
    // The run and its three reruns, all in this one run, in the branch's tree only.
    assert_eq!(lines(&tree, "scope-log").len(), 4);
    assert!(world.lines("scope-log").is_empty());
    let bundle = bundle_of(&outcome);
    assert_eq!(bundle.records.len(), 4);
    let failed = whole_record(&bundle);
    assert_eq!(failed.verdict, Verdict::Fail);
    assert!(failed.flaky.as_ref().unwrap().clears(&failed.failing));
    assert_eq!(result["evidence"], json!([failed.id]));
    // The bundle carries the result and the history entry the run appended: one flaked.
    assert_eq!(
        serde_json::from_str::<Value>(bundle.result.as_deref().unwrap()).unwrap(),
        result
    );
    assert_eq!(
        bundle.history,
        [HistoryEntry {
            signature: signature("shard"),
            flaked: true,
        }]
    );
    assert!(outcome.bundle.as_ref().unwrap().len() <= crate::workflow_node::DEFAULT_EVIDENCE_BYTES);
    // Nothing is filed or owed anywhere, and the project's state holds none of it: the records
    // live in the job's throwaway store.
    assert_eq!(queue.sightings("fixes#2"), []);
    assert!(scratch.join(crate::detached_task::STATE_FOLDER).is_dir());
    assert!(world.records("shard").is_empty());
    assert!(pending_in(&world.writer()).is_empty());
}

/// Appends `outcomes` of `billing::retry` of `check` to the history in `state`, as earlier runs
/// would have.
fn seed_history(state: &StateWriter, check: &str, outcomes: &[bool]) {
    let entries: Vec<(String, bool)> = outcomes
        .iter()
        .map(|flaked| (signature(check), *flaked))
        .collect();
    state
        .transact(|tx| append_outcomes_in(tx, &entries, 20))
        .unwrap();
}

/// What the flaky outcome of `record` judged its one failing test.
fn verdict_of(record: &EvidenceRecord) -> TestVerdict {
    record.flaky.as_ref().expect("an outcome").tests[0]
        .verdict
        .clone()
}

#[gpui::test]
async fn a_frozen_history_over_the_threshold_is_not_accepted_as_the_same_run_is_locally(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let (world, _clock, _queue) = world(cx);
    let node = node(&world, cx);
    // 25 earlier runs, of which the last 20 flaked 11 times: over the threshold of 50%.
    let older = [false; 5];
    let recent: Vec<bool> = (0..20).map(|n| n < 11).collect();
    seed_history(&world.writer(), "suite", &older);
    seed_history(&world.writer(), "suite", &recent);
    let with = job(&world, &world.tree, &["suite"]).with;

    // The starting engine freezes the last `rate_window` entries of the registered tests.
    let frozen = cx
        .update(|cx| node.freeze(&subject(Some(TASK)), "verify", &with, cx))
        .unwrap()
        .expect("a frozen history");
    assert_eq!(
        parse_history(&frozen).unwrap(),
        FrozenOutcomes::from([(signature("suite"), recent.clone())])
    );
    // No task, nothing frozen; an unknown task cannot be placed.
    assert_eq!(
        cx.update(|cx| node.freeze(&subject(None), "verify", &with, cx)),
        Ok(None)
    );
    assert!(
        cx.update(|cx| node.freeze(&subject(Some("nope")), "verify", &with, cx))
            .is_err()
    );

    let tree = linked_tree(&world, "branch-tree");
    let detached = run(
        &node,
        cx,
        DetachedBuiltinJob {
            frozen: Some(frozen),
            ..job(&world, &tree, &["suite"])
        },
    )
    .await;
    let local = world.run(cx, world.only(&["suite"])).await;
    cx.run_until_parked();

    assert_eq!(detached.failure, None, "{detached:?}");
    assert_eq!(detached.result.as_ref().unwrap()["verdict"], "fail");
    let bundle = bundle_of(&detached);
    let branch = whole_record(&bundle);
    let not_accepted = TestVerdict::NotAccepted {
        why: "flaking too often to hide".to_string(),
    };
    assert_eq!(verdict_of(branch), not_accepted);
    // Never rerun in the branch, exactly as the local run.
    assert_eq!(lines(&tree, "scope-log"), ["unset"]);
    assert_eq!(local.results()[0].verdict, Verdict::Fail);
    let here = records_in(&world.writer(), "suite");
    assert_eq!(here.len(), 1, "{here:?}");
    assert_eq!(verdict_of(&here[0]), not_accepted);
    assert_eq!(world.lines("scope-log"), ["unset"]);
    // The branch's entry is in its bundle, beyond the seed.
    assert_eq!(
        bundle.history,
        [HistoryEntry {
            signature: signature("suite"),
            flaked: false,
        }]
    );
}

/// Runs `slow` detached with `max_minutes` and a deadline three minutes past the grace, blocks
/// its part, advances the clock to the cut and gives the failure's detail.
fn cut_detail(cx: &mut TestAppContext, max_minutes: Option<u32>) -> String {
    cx.executor().allow_parking();
    let (world, clock, _queue) = world(cx);
    let node = node(&world, cx);
    let tree = linked_tree(&world, "branch-tree");
    std::fs::write(tree.join("block-at"), "1\n").unwrap();

    let running = cx.update(|cx| {
        node.run(
            DetachedBuiltinJob {
                deadline: Duration::from_secs(3 * 60) + DEADLINE_GRACE,
                max_minutes,
                ..job(&world, &tree, &["slow"])
            },
            cx,
        )
    });
    settle_until(cx, "the part blocked", || tree.join("blocked-1").exists());
    // The limit is the deadline less the grace.
    assert!(clock.sleeps().contains(&Duration::from_secs(180)));
    clock.advance(Duration::from_secs(180));
    let outcome = finish(cx, running);

    let failure = outcome.failure.expect("the run fails");
    assert_eq!(outcome.result, None);
    assert_eq!(outcome.bundle, None);
    assert!(
        !world
            .engine
            .read_with(cx, |engine, _| engine.is_running(TASK))
    );
    failure.detail
}

#[gpui::test]
fn a_detached_run_cut_at_its_limit_fails_naming_the_branch_and_the_limit(cx: &mut TestAppContext) {
    assert_eq!(
        cut_detail(cx, Some(3)),
        "branch 2 of 'shard' stopped at its time limit of 3 min (max_minutes)"
    );
}

#[gpui::test]
fn a_detached_run_of_a_node_without_max_minutes_cut_names_the_deadline(cx: &mut TestAppContext) {
    assert_eq!(
        cut_detail(cx, None),
        "branch 2 of 'shard' stopped at its time limit of 3 min (deadline)"
    );
}

#[gpui::test]
async fn a_job_without_a_task_or_a_project_fails_naming_it_and_runs_nothing(
    cx: &mut TestAppContext,
) {
    let (world, _clock, _queue) = world(cx);
    let node = node(&world, cx);
    let tree = world.tree.clone();
    let base = job(&world, &tree, &["suite"]);
    let scratch = base.scratch.clone();

    for (job, why) in [
        (
            DetachedBuiltinJob {
                task: None,
                ..base.clone()
            },
            "the request names no task",
        ),
        (
            DetachedBuiltinJob {
                task: Some(String::new()),
                ..base.clone()
            },
            "the request names no task",
        ),
        (
            DetachedBuiltinJob {
                project: None,
                ..base.clone()
            },
            "the request names no project repository",
        ),
    ] {
        let outcome = run(&node, cx, job).await;
        let failure = outcome.failure.expect("the job fails");
        assert_eq!(
            failure.detail,
            format!("branch 2 of 'shard' cannot run checks: {why}")
        );
        assert_eq!(outcome.result, None);
        assert_eq!(outcome.bundle, None);
    }
    // Nothing ran, and no store was opened for the constant detached task or any other.
    assert!(!scratch.exists());
    assert!(lines(&tree, "scope-log").is_empty());
}

#[gpui::test]
async fn a_detached_run_while_the_engine_is_drained_is_refused(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (world, _clock, _queue) = world(cx);
    let node = node(&world, cx);
    let tree = linked_tree(&world, "branch-tree");
    world.engine.update(cx, |engine, cx| engine.drain(cx)).await;

    // The prepared run itself is refused while drained.
    let prepared = cx
        .update(|cx| {
            open(
                EphemeralTask {
                    task: Some(TASK.to_string()),
                    subject: None,
                    set: None,
                    repo: Some("app".to_string()),
                    base_branch: None,
                    tree: tree.clone(),
                    project: Some(stateless(&world)),
                    code_repository: world.tree.clone(),
                    scratch: world.root().join("prepared"),
                    history: None,
                    env: None,
                },
                cx,
            )
        })
        .unwrap();
    let report = world
        .engine
        .update(cx, |engine, cx| {
            engine.run_prepared(RunChecksRequest::person(TASK), prepared, cx)
        })
        .await;
    assert!(
        matches!(report.refusal(), Some(Refusal::Draining { .. })),
        "{report:?}"
    );

    // The node gives no verdict, naming why, and runs nothing.
    let outcome = run(&node, cx, job(&world, &tree, &["suite"])).await;
    let result = outcome.result.expect("a result");
    assert_eq!(result["verdict"], "no_verdict");
    assert!(
        result["summary"]
            .as_str()
            .unwrap()
            .contains("cannot start while the engine moves"),
        "{result}"
    );
    assert!(lines(&tree, "scope-log").is_empty());
}

#[gpui::test]
fn task_and_writer_refuses_an_unknown_task_and_one_with_no_state(cx: &mut TestAppContext) {
    let (world, _clock, _queue) = world(cx);
    let refusal = |cx: &mut TestAppContext, task: &str| {
        world
            .engine
            .read_with(cx, |engine, cx| engine.task_and_writer(task, cx).err())
    };

    assert_eq!(
        refusal(cx, "nope"),
        Some(Refusal::NoChecks {
            task: "nope".to_string()
        })
    );
    // A task with no tree is found: adoption needs none.
    world.change_task(|task| task.worktree = None);
    assert_eq!(refusal(cx, TASK), None);
    let project = stateless(&world);
    world.change_task(|task| task.project = project);
    assert!(
        matches!(refusal(cx, TASK), Some(Refusal::NoState { .. })),
        "{:?}",
        refusal(cx, TASK)
    );
}

// Adoption.

/// A finished fail of `suite` on the task's tree, `billing::retry` cleared as a known flake,
/// as a branch of a fan brings it back.
pub(crate) fn branch_record(id: &str) -> EvidenceRecord {
    let mut failed = record(TASK, "tree-1", "suite", id);
    failed.pin_commit = bongos_project_repo::MAIN_BRANCH.to_string();
    failed.verdict = Verdict::Fail;
    failed.failing = vec!["billing::retry".to_string()];
    failed.started_by = StartedBy::Run {
        run_id: "detached".to_string(),
        node_key: "verify#1".to_string(),
    };
    failed.flaky = Some(FlakyOutcome {
        pin_commit: bongos_project_repo::MAIN_BRANCH.to_string(),
        tests: vec![TestOutcome {
            check: "suite".to_string(),
            key: "billing::retry".to_string(),
            signature: signature("suite"),
            verdict: TestVerdict::Known {
                reruns: vec![format!("{id}-rerun")],
            },
        }],
        skipped: None,
    });
    failed
}

/// The bundle of a branch that brought back `records`, with an output tail for each and one
/// flaked history entry.
pub(crate) fn bundle(records: Vec<EvidenceRecord>) -> String {
    let result = json!({
        "verdict": "fail",
        "failing": ["suite"],
        "scope": "",
        "evidence": records.iter().map(|record| record.id.clone()).collect::<Vec<_>>(),
        "summary": "0 of 1 checks passed",
    });
    let outputs = records
        .iter()
        .map(|record| bongos_checks_model::bundle::BundleOutput {
            record: record.id.clone(),
            tail: format!("output of {}\n", record.id),
            truncated_bytes: 0,
        })
        .collect();
    EvidenceBundle {
        result: Some(result.to_string()),
        records,
        outputs,
        history: vec![HistoryEntry {
            signature: signature("suite"),
            flaked: true,
        }],
        ..EvidenceBundle::default()
    }
    .to_toml()
    .unwrap()
}

fn branch_key(index: u32) -> NodeKey {
    NodeKey::new("verify", 1).in_branch("shard", index)
}

/// The run these tests adopt and freeze for, of `task`.
fn subject(task: Option<&str>) -> NodeSubject {
    NodeSubject {
        run: "run-1".to_string(),
        task: task.map(str::to_string),
    }
}

pub(crate) async fn adopt(
    node: &ChecksNode,
    cx: &mut TestAppContext,
    index: u32,
    bundle: &str,
) -> Result<Value, String> {
    cx.update(|cx| node.adopt(&branch_key(index), &subject(Some(TASK)), bundle, cx))
        .await
}

fn evidence_of(queue: &FakeQueue, item: &str) -> Vec<String> {
    queue
        .sightings(item)
        .into_iter()
        .map(|sighting| sighting.evidence)
        .collect()
}

fn suite_history(world: &World) -> Vec<bool> {
    let id = FlakeId::new("suite", "billing::retry");
    history_for(&world.writer(), [&id])
        .remove(&id)
        .unwrap_or_default()
}

#[gpui::test]
async fn three_bundles_naming_one_flaky_test_file_one_item_with_three_pieces_of_evidence(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let (world, _clock, queue) = world(cx);
    let node = node(&world, cx);
    // The queue is down while the three branches are adopted: their sightings stay owed.
    queue.down(true);

    for (index, id) in [(1, "rec-a"), (2, "rec-b"), (3, "rec-c")] {
        let adopted = adopt(&node, cx, index, &bundle(vec![branch_record(id)])).await;
        assert_eq!(adopted.unwrap()["evidence"], json!([id]));
        cx.run_until_parked();
    }

    // Every record is the task's now, each marked with its branch, and the history has the
    // three branches' entries.
    let ids: Vec<String> = world
        .records("suite")
        .into_iter()
        .map(|record| {
            assert!(record.origin.is_some(), "{record:?}");
            record.id
        })
        .collect();
    assert_eq!(ids, ["rec-a", "rec-b", "rec-c"]);
    assert_eq!(suite_history(&world), [true, true, true]);
    // One row owes all three sightings.
    let pending = world.writer().read(scan_pending).unwrap();
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(pending[0].1.evidence, "rec-c");
    assert_eq!(pending[0].1.earlier, ["rec-a", "rec-b"]);

    // The queue is back: the retry files them all into the test's one item.
    queue.down(false);
    let project = world.repo.location().id.clone();
    let writer = world.writer();
    world
        .engine
        .update(cx, |engine, cx| engine.retry_flaky(&project, &writer, cx));
    settle_until(cx, "the owed sightings are filed", || {
        pending_in(&world.writer()).is_empty()
    });
    assert_eq!(evidence_of(&queue, "fixes#1"), ["rec-a", "rec-b", "rec-c"]);
    assert_eq!(queue.items().len(), 2);
}

#[gpui::test]
async fn adopting_a_bundle_twice_changes_nothing(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (world, _clock, queue) = world(cx);
    let node = node(&world, cx);
    let text = bundle(vec![branch_record("rec-a")]);

    let first = adopt(&node, cx, 1, &text).await;
    settle_until(cx, "the sighting is filed", || {
        evidence_of(&queue, "fixes#1").len() == 1
    });
    settle_until(cx, "the filing is done", || {
        pending_in(&world.writer()).is_empty()
    });
    let records = world.records("suite");
    let output = std::fs::read_to_string(world.output.join("rec-a").join("part-1.log")).unwrap();
    assert_eq!(output, "output of rec-a\n");

    let second = adopt(&node, cx, 1, &text).await;
    cx.run_until_parked();

    assert_eq!(first, second);
    assert_eq!(world.records("suite"), records);
    assert_eq!(suite_history(&world), [true]);
    assert_eq!(evidence_of(&queue, "fixes#1"), ["rec-a"]);
    assert!(pending_in(&world.writer()).is_empty());
}

#[gpui::test]
async fn adoption_needs_no_tree_and_files_nothing_without_a_registry(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (world, _clock, queue) = world(cx);
    let node = node(&world, cx);
    // The run's tree is gone: a run of the task is refused, its adoption is not.
    world.change_task(|task| task.worktree = None);
    let refused = world.run(cx, world.only(&["suite"])).await;
    assert!(
        matches!(refused.refusal(), Some(Refusal::NoTree { .. })),
        "{refused:?}"
    );

    let adopted = adopt(&node, cx, 1, &bundle(vec![branch_record("rec-a")])).await;
    cx.run_until_parked();

    assert!(adopted.is_ok(), "{adopted:?}");
    assert_eq!(world.records("suite").len(), 1);
    settle_until(cx, "the sighting is filed", || {
        pending_in(&world.writer()).is_empty()
    });
    assert_eq!(evidence_of(&queue, "fixes#1"), ["rec-a"]);

    // With no registry at master the records are adopted all the same, outcome and all, and
    // nothing is filed.
    let repository = world.repo.location().repository.clone();
    std::fs::remove_file(repository.join("definitions/checks/flaky.toml")).unwrap();
    commit_everything(&repository, "drop the flaky registry");
    let adopted = adopt(&node, cx, 2, &bundle(vec![branch_record("rec-b")])).await;
    cx.run_until_parked();

    assert!(adopted.is_ok(), "{adopted:?}");
    let records = world.records("suite");
    assert_eq!(records.len(), 2);
    assert!(records[1].flaky.is_some());
    assert_eq!(evidence_of(&queue, "fixes#1"), ["rec-a"]);
    assert!(pending_in(&world.writer()).is_empty());
}

#[gpui::test]
async fn a_bundle_with_a_record_id_that_escapes_the_output_folder_is_refused(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let (world, _clock, _queue) = world(cx);
    let node = node(&world, cx);
    let outside = world.root().join("outside");
    for (index, id) in [
        (1, "../x".to_string()),
        (2, outside.to_string_lossy().into_owned()),
        (3, "a/b".to_string()),
        (4, "..".to_string()),
    ] {
        let adopted = adopt(&node, cx, index, &bundle(vec![branch_record(&id)])).await;
        assert!(adopted.is_err(), "{id}: {adopted:?}");
    }
    assert!(world.records("suite").is_empty());
    assert!(!outside.exists());
    assert!(!world.root().join("x").exists());
}

#[gpui::test]
async fn a_bundle_of_another_task_than_the_runs_is_refused(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (world, _clock, _queue) = world(cx);
    let node = node(&world, cx);
    let adopted = cx
        .update(|cx| {
            node.adopt(
                &branch_key(1),
                &subject(Some("another-task")),
                &bundle(vec![branch_record("rec-a")]),
                cx,
            )
        })
        .await;
    let refusal = adopted.unwrap_err();
    assert!(refusal.contains("another-task"), "{refusal}");
    assert!(world.records("suite").is_empty());
}

/// The `shard` row of the task's Checks section.
fn shard_tone(world: &World, cx: &mut TestAppContext) -> Tone {
    let status = world
        .engine
        .read_with(cx, |engine, cx| engine.status(TASK, cx))
        .expect("the task is known");
    status
        .section
        .rows
        .into_iter()
        .find(|row| row.id == "shard")
        .unwrap_or_else(|| panic!("no shard row"))
        .tone
}

#[gpui::test]
async fn adopted_records_satisfy_no_task_row(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (world, _clock, _queue) = world(cx);
    let node = node(&world, cx);
    // A pass of `shard` on the task's own tree satisfies its row.
    world.write("scope-flaked", "");
    let report = world.run(cx, world.only(&["shard"])).await;
    cx.run_until_parked();
    assert_eq!(report.results()[0].verdict, Verdict::Pass);
    assert_eq!(shard_tone(&world, cx), Tone::Success);
    let passed = records_in(&world.writer(), "shard").remove(0);
    world
        .writer()
        .transact(|tx| delete_record(tx, &record_key(&passed)))
        .unwrap();
    assert_ne!(shard_tone(&world, cx), Tone::Success);

    // The same record adopted from a branch satisfies nothing.
    let adopted = adopt(&node, cx, 1, &bundle(vec![passed.clone()])).await;
    cx.run_until_parked();

    assert!(adopted.is_ok(), "{adopted:?}");
    let records = records_in(&world.writer(), "shard");
    assert_eq!(records.len(), 1);
    let origin = records[0].origin.clone().expect("the branch it came from");
    assert_eq!(origin.index, 1);
    // Kept as the branch wrote it but for its origin and output.
    assert_eq!(records[0].tree_key, passed.tree_key);
    assert_eq!(records[0].digest, passed.digest);
    assert_ne!(shard_tone(&world, cx), Tone::Success);

    // Stored as the task's own, it would.
    world
        .writer()
        .transact(|tx| store_record(tx, &passed).map(|_| ()))
        .unwrap();
    assert_eq!(shard_tone(&world, cx), Tone::Success);
}

// Branches of a project run.

/// The run [`subject`] names, a project run when it has no task.
const PROJECT_RUN: &str = "run-1";

/// The check set `verify` of the project runs: `suite` and `shard` as [`CHECKS`] declares them.
const RUN_SETS: [(&str, &str); 1] = [(
    "verify",
    "[[check]]
name = \"suite\"
run = \"checks/flaky-log\"
result_file = true

[[check]]
name = \"shard\"
run = \"checks/flaky-once\"
result_file = true
",
)];

fn set_project_runs(cx: &mut TestAppContext, on: bool) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.task_checks.get_or_insert_default().project_runs = Some(on);
            });
        });
    });
}

/// [`world`] with [`RUN_SETS`] at master, its project run working in the world's tree and
/// `task_checks.project_runs` on.
fn run_world(cx: &mut TestAppContext) -> (World, Rc<FakeClock>, FakeQueue) {
    use crate::project_run_tests::{PROJECT, add_sets, facts};
    let (world, clock, queue) = world(cx);
    add_sets(&world, &RUN_SETS);
    *world.runs.project_run.borrow_mut() =
        Some(facts(Some(world.tree.clone()), Some(world.tree.clone())));
    world.open_project_task(PROJECT);
    set_project_runs(cx, true);
    (world, clock, queue)
}

/// [`job`] as a branch of the project run: no task, its run, and `with.set = "verify"`.
fn run_job(world: &World, tree: &Path, checks: &[&str]) -> DetachedBuiltinJob {
    let mut job = job(world, tree, checks);
    job.task = None;
    job.run = Some(PROJECT_RUN.to_string());
    job.with
        .insert("set".to_string(), toml::Value::String("verify".to_string()));
    job
}

fn run_subject_id() -> String {
    crate::subject::run_subject(PROJECT_RUN)
}

/// Every record of the project run's subject in the project's state, oldest first.
fn subject_records(world: &World) -> Vec<EvidenceRecord> {
    let mut records = world
        .writer()
        .read(|read| scan_records(read, &task_prefix(&run_subject_id())))
        .unwrap();
    records.sort_by(|a, b| a.id.cmp(&b.id));
    records
}

/// [`branch_record`] as a branch of the project run brings it back.
fn run_record(id: &str) -> EvidenceRecord {
    EvidenceRecord {
        task_id: run_subject_id(),
        project_run: Some(PROJECT_RUN.to_string()),
        ..branch_record(id)
    }
}

async fn adopt_run(
    node: &ChecksNode,
    cx: &mut TestAppContext,
    index: u32,
    bundle: &str,
) -> Result<Value, String> {
    cx.update(|cx| node.adopt(&branch_key(index), &subject(None), bundle, cx))
        .await
}

/// Runs `checks` of the project run's set locally, on the world's tree, as the run's subject.
async fn local_subject_run(
    world: &World,
    cx: &mut TestAppContext,
    checks: Option<&[&str]>,
) -> (crate::engine::RunReport, Value) {
    let key = NodeKey::new("verify", 1);
    let prepared = world
        .engine
        .read_with(cx, |engine, cx| {
            crate::project_run::open(engine, PROJECT_RUN, &key, "verify", cx)
        })
        .unwrap();
    let decls: Vec<_> = prepared
        .task
        .set
        .judged()
        .iter()
        .map(|row| row.decl.clone())
        .collect();
    let request = RunChecksRequest {
        task_id: run_subject_id(),
        checks: checks.map(|checks| checks.iter().map(|check| check.to_string()).collect()),
        clean: false,
        started_by: StartedBy::Run {
            run_id: PROJECT_RUN.to_string(),
            node_key: key.to_string(),
        },
        node: Some((PROJECT_RUN.to_string(), key.clone())),
        params: None,
    };
    let report = world
        .engine
        .update(cx, |engine, cx| engine.run_prepared(request, prepared, cx))
        .await;
    cx.run_until_parked();
    let records = subject_records(world);
    let result = crate::workflow_node::node_result(report.results(), &records, &decls);
    (report, result)
}

#[gpui::test]
async fn a_taskless_branch_reruns_a_registered_flake_in_the_branch_passes_with_a_note_and_files_nothing(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let (world, _clock, queue) = run_world(cx);
    let node = node(&world, cx);
    let tree = linked_tree(&world, "branch-tree");
    let mut job = run_job(&world, &tree, &["shard"]);
    job.with.insert(
        "item".to_string(),
        toml::Value::String("{{item}}".to_string()),
    );
    job.item = Some("shard-3".to_string());

    let outcome = run(&node, cx, job).await;
    cx.run_until_parked();

    assert_eq!(outcome.failure, None, "{outcome:?}");
    let result = outcome.result.clone().expect("a result");
    assert_eq!(result["verdict"], "pass", "{result}");
    assert!(
        result["summary"].as_str().unwrap().contains("flaky"),
        "{result}"
    );
    assert_eq!(
        result["cleared"],
        json!(["shard: billing::retry (shard-3)"])
    );
    // The run and its three reruns, in the branch's tree only.
    assert_eq!(lines(&tree, "scope-log").len(), 4);
    assert!(world.lines("scope-log").is_empty());
    // Every record is the run's subject's, naming the run.
    let bundle = bundle_of(&outcome);
    assert_eq!(bundle.records.len(), 4);
    for record in &bundle.records {
        assert_eq!(record.task_id, run_subject_id());
        assert_eq!(record.project_run.as_deref(), Some(PROJECT_RUN));
    }
    // Nothing filed or owed, and nothing in the project's state.
    assert_eq!(queue.sightings("fixes#2"), []);
    assert!(subject_records(&world).is_empty());
    assert!(world.records("shard").is_empty());
    assert!(pending_in(&world.writer()).is_empty());
}

#[gpui::test]
async fn adopted_records_of_a_project_run_land_under_its_subject_and_satisfy_no_task_row(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let (world, _clock, queue) = run_world(cx);
    let node = node(&world, cx);
    let mut passed = run_record("rec-a");
    passed.check = "shard".to_string();
    passed.verdict = Verdict::Pass;
    passed.failing = Vec::new();
    passed.flaky = None;
    let before = shard_tone(&world, cx);
    assert_ne!(before, Tone::Success);

    let adopted = adopt_run(
        &node,
        cx,
        1,
        &bundle(vec![passed.clone(), run_record("rec-b")]),
    )
    .await;
    settle_until(cx, "the sighting is filed", || {
        evidence_of(&queue, "fixes#1").len() == 1
    });

    assert!(adopted.is_ok(), "{adopted:?}");
    let records = subject_records(&world);
    let ids: Vec<&str> = records.iter().map(|record| record.id.as_str()).collect();
    assert_eq!(ids, ["rec-a", "rec-b"]);
    for record in &records {
        assert!(record_key(record).starts_with(&task_prefix(&run_subject_id())));
        assert_eq!(record.project_run.as_deref(), Some(PROJECT_RUN));
        assert!(!record.counts_for_rows());
        match &record.output {
            bongos_checks_model::evidence::Output::Path(path) => {
                assert!(path.contains(&run_subject_id()), "{path}");
            }
            other => panic!("no output: {other:?}"),
        }
    }
    // No task has a record of it, and the task's row is as it was.
    assert!(world.records("shard").is_empty());
    assert!(world.records("suite").is_empty());
    assert_eq!(shard_tone(&world, cx), before);
    // The flake of the adopted fail is filed, as a local run of the subject files it.
    assert_eq!(evidence_of(&queue, "fixes#1"), ["rec-b"]);
    assert_eq!(suite_history(&world), [true]);
}

#[gpui::test]
async fn adopting_a_project_runs_bundle_twice_changes_nothing(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (world, _clock, queue) = run_world(cx);
    let node = node(&world, cx);
    let text = bundle(vec![run_record("rec-a")]);

    let first = adopt_run(&node, cx, 1, &text).await;
    settle_until(cx, "the sighting is filed", || {
        evidence_of(&queue, "fixes#1").len() == 1
    });
    settle_until(cx, "the filing is done", || {
        pending_in(&world.writer()).is_empty()
    });
    let records = subject_records(&world);
    assert_eq!(records.len(), 1);

    let second = adopt_run(&node, cx, 1, &text).await;
    cx.run_until_parked();

    assert!(first.is_ok(), "{first:?}");
    assert_eq!(first, second);
    assert_eq!(subject_records(&world), records);
    assert_eq!(suite_history(&world), [true]);
    assert_eq!(evidence_of(&queue, "fixes#1"), ["rec-a"]);
    assert!(pending_in(&world.writer()).is_empty());
}

#[gpui::test]
async fn a_project_runs_bundle_with_a_record_of_another_run_or_a_task_is_refused(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let (world, _clock, queue) = run_world(cx);
    let node = node(&world, cx);
    let other_run = EvidenceRecord {
        task_id: crate::subject::run_subject("run-2"),
        project_run: Some("run-2".to_string()),
        ..branch_record("rec-b")
    };
    let wrong_run = EvidenceRecord {
        project_run: Some("run-2".to_string()),
        ..run_record("rec-c")
    };
    let unnamed = EvidenceRecord {
        project_run: None,
        ..run_record("rec-d")
    };
    for (index, records) in [
        (1, vec![other_run]),
        (2, vec![branch_record("rec-e")]),
        (3, vec![wrong_run]),
        (4, vec![unnamed]),
        (5, vec![run_record("rec-a"), branch_record("rec-f")]),
    ] {
        let adopted = adopt_run(&node, cx, index, &bundle(records)).await;
        assert!(adopted.is_err(), "{index}: {adopted:?}");
    }
    cx.run_until_parked();

    assert!(subject_records(&world).is_empty());
    assert!(world.records("suite").is_empty());
    let other = world
        .writer()
        .read(|read| scan_records(read, &task_prefix(&crate::subject::run_subject("run-2"))))
        .unwrap();
    assert!(other.is_empty());
    assert!(suite_history(&world).is_empty());
    assert_eq!(evidence_of(&queue, "fixes#1"), Vec::<String>::new());
}

#[gpui::test]
async fn joined_verdicts_of_a_project_runs_branches_equal_a_local_subject_run(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let (world, _clock, _queue) = run_world(cx);
    let node = node(&world, cx);
    // The local run goes first, so the history it appends is in no branch's seed either way.
    let (_report, local) = local_subject_run(&world, cx, None).await;
    let local_records = subject_records(&world).len();

    let texts = |value: &Value| -> Vec<String> {
        let mut texts: Vec<String> = value
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .map(|text| text.as_str().unwrap().to_string())
            .collect();
        texts.sort();
        texts
    };
    let flaky_of = |record: &EvidenceRecord| {
        (
            record.check.clone(),
            record.verdict.clone(),
            record.flaky.as_ref().map(|outcome| {
                outcome
                    .tests
                    .iter()
                    // The reruns' record ids differ between runs; their count does not.
                    .map(|test| match &test.verdict {
                        TestVerdict::Known { reruns } => format!("known, {} reruns", reruns.len()),
                        other => format!("{other:?}"),
                    })
                    .collect::<Vec<_>>()
            }),
        )
    };
    let mut verdicts = Vec::new();
    let mut failing = Vec::new();
    let mut cleared = Vec::new();
    let mut branch_flaky = Vec::new();
    for (index, check) in [(1, "suite"), (2, "shard")] {
        let tree = linked_tree(&world, &format!("branch-{check}"));
        let outcome = run(
            &node,
            cx,
            DetachedBuiltinJob {
                scratch: world.root().join(format!("job-{check}")),
                ..run_job(&world, &tree, &[check])
            },
        )
        .await;
        cx.run_until_parked();
        assert_eq!(outcome.failure, None, "{outcome:?}");
        let result = outcome.result.clone().unwrap();
        branch_flaky.push(flaky_of(whole_record(&bundle_of(&outcome))));
        let adopted = adopt_run(&node, cx, index, outcome.bundle.as_deref().unwrap()).await;
        assert_eq!(adopted.as_ref(), Ok(&result));
        verdicts.push(result["verdict"].as_str().unwrap().to_string());
        failing.extend(texts(&result["failing"]));
        cleared.extend(texts(&result["cleared"]));
    }
    cx.run_until_parked();
    // Joined as a join of the branches' verdicts: any fail fails, all passing pass.
    let joined = if verdicts.iter().any(|verdict| verdict == "fail") {
        "fail"
    } else if verdicts.iter().all(|verdict| verdict == "pass") {
        "pass"
    } else {
        "no_verdict"
    };
    assert_eq!(joined, local["verdict"], "{local}");
    failing.sort();
    cleared.sort();
    assert_eq!(failing, texts(&local["failing"]), "{local}");
    assert_eq!(cleared, texts(&local["cleared"]), "{local}");
    // Each check's record judged its tests as the local run's did.
    let all = subject_records(&world);
    let mut local_flaky: Vec<_> = all
        .iter()
        .filter(|record| record.origin.is_none())
        .filter(|record| {
            record
                .variant
                .params
                .as_ref()
                .is_none_or(|params| !params.flaky_rerun)
        })
        .map(flaky_of)
        .collect();
    local_flaky.sort_by(|a, b| a.0.cmp(&b.0));
    branch_flaky.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(branch_flaky, local_flaky);
    // The adopted records are kept beside the local run's, all of the subject.
    assert!(all.len() > local_records, "{all:?}");
    assert_eq!(
        all.iter().filter(|record| record.origin.is_some()).count(),
        all.len() - local_records
    );
}

#[gpui::test]
async fn a_task_runs_spread_node_with_a_set_fails_before_any_branch_as_locally(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let (world, _clock, _queue) = run_world(cx);
    let node = node(&world, cx);
    let plain = job(&world, &world.tree, &["suite"]).with;
    let mut with_set = plain.clone();
    with_set.insert("set".to_string(), toml::Value::String("verify".to_string()));

    let error = cx
        .update(|cx| node.freeze(&subject(Some(TASK)), "verify", &with_set, cx))
        .unwrap_err();
    assert_eq!(error, "`with.set` is for runs without a task");
    // A task run without `with.set` is frozen as before.
    assert!(
        cx.update(|cx| node.freeze(&subject(Some(TASK)), "verify", &plain, cx))
            .is_ok()
    );
    // With the setting off, `with.set` on a task run is not read.
    set_project_runs(cx, false);
    assert!(
        cx.update(|cx| node.freeze(&subject(Some(TASK)), "verify", &with_set, cx))
            .is_ok()
    );
}

#[gpui::test]
async fn a_project_runs_frozen_history_over_the_threshold_is_not_accepted_as_locally(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let (world, _clock, _queue) = run_world(cx);
    let node = node(&world, cx);
    let older = [false; 5];
    let recent: Vec<bool> = (0..20).map(|n| n < 11).collect();
    seed_history(&world.writer(), "suite", &older);
    seed_history(&world.writer(), "suite", &recent);
    let with = run_job(&world, &world.tree, &["suite"]).with;

    // The run's project state gives the frozen history, from the set's checks.
    let frozen = cx
        .update(|cx| node.freeze(&subject(None), "verify", &with, cx))
        .unwrap()
        .expect("a frozen history");
    assert_eq!(
        parse_history(&frozen).unwrap(),
        FrozenOutcomes::from([(signature("suite"), recent.clone())])
    );
    // An unknown set cannot be placed; with the setting off nothing is frozen.
    let mut unknown = with.clone();
    unknown.insert("set".to_string(), toml::Value::String("nope".to_string()));
    assert!(
        cx.update(|cx| node.freeze(&subject(None), "verify", &unknown, cx))
            .is_err()
    );
    set_project_runs(cx, false);
    assert_eq!(
        cx.update(|cx| node.freeze(&subject(None), "verify", &with, cx)),
        Ok(None)
    );
    set_project_runs(cx, true);

    let tree = linked_tree(&world, "branch-tree");
    let detached = run(
        &node,
        cx,
        DetachedBuiltinJob {
            frozen: Some(frozen),
            ..run_job(&world, &tree, &["suite"])
        },
    )
    .await;
    let (local, _) = local_subject_run(&world, cx, Some(&["suite"])).await;

    assert_eq!(detached.failure, None, "{detached:?}");
    assert_eq!(detached.result.as_ref().unwrap()["verdict"], "fail");
    let not_accepted = TestVerdict::NotAccepted {
        why: "flaking too often to hide".to_string(),
    };
    let bundle = bundle_of(&detached);
    assert_eq!(verdict_of(whole_record(&bundle)), not_accepted);
    assert_eq!(lines(&tree, "scope-log"), ["unset"]);
    assert_eq!(local.results()[0].verdict, Verdict::Fail);
    let here = subject_records(&world);
    assert_eq!(here.len(), 1, "{here:?}");
    assert_eq!(verdict_of(&here[0]), not_accepted);
    assert_eq!(world.lines("scope-log"), ["unset"]);
}

#[gpui::test]
async fn with_project_runs_off_a_taskless_branch_fails_naming_no_task(cx: &mut TestAppContext) {
    let (world, _clock, _queue) = run_world(cx);
    set_project_runs(cx, false);
    let node = node(&world, cx);
    let tree = world.tree.clone();
    let job = run_job(&world, &tree, &["suite"]);
    let scratch = job.scratch.clone();

    let outcome = run(&node, cx, job).await;

    let failure = outcome.failure.expect("the job fails");
    assert_eq!(
        failure.detail,
        "branch 2 of 'shard' cannot run checks: the request names no task"
    );
    assert_eq!(outcome.result, None);
    assert_eq!(outcome.bundle, None);
    assert!(!scratch.exists());
    assert!(lines(&tree, "scope-log").is_empty());
}

#[test]
fn a_checks_branch_command_never_gets_the_job_processs_withheld_secrets() {
    use std::ffi::{OsStr, OsString};

    use bongos_workflow_model::EnvEdit;

    use crate::engine::env_over;
    use crate::process::part_env;
    use crate::trees::EnvBase;

    // The job process holds the project token and the agent credential; the branch's edits
    // (the profile's, less what a checks branch drops) hold neither.
    let base: Vec<(OsString, OsString)> = [
        ("PATH", "/usr/bin"),
        ("HOME", "/home/job"),
        ("BONGOS_PROJECT_TOKEN", "project-secret"),
        ("ANTHROPIC_API_KEY", "agent-secret"),
    ]
    .into_iter()
    .map(|(name, value)| (OsString::from(name), OsString::from(value)))
    .collect();
    let root = Path::new("/nowhere");
    let job = DetachedBuiltinJob {
        node: "verify".to_string(),
        label: LABEL.to_string(),
        item: None,
        with: toml::Table::new(),
        tree: root.join("tree"),
        scratch: root.join("scratch"),
        run: None,
        task: Some(TASK.to_string()),
        repo: Some("app".to_string()),
        base_branch: Some("main".to_string()),
        project: None,
        code_repository: root.join("clone"),
        frozen: None,
        deadline: DEADLINE_GRACE,
        max_minutes: None,
        env: vec![EnvEdit::Set {
            name: "CARGO_HOME".to_string(),
            value: "/cargo".to_string(),
        }],
    };

    let env = crate::workflow_node::branch_check_env(&job, base);
    let dirs = vec![root.join("target")];
    for tree in [
        EnvBase::Own,
        EnvBase::Lane(vec![("BONGOS_PROJECT_TOKEN".into(), "lane".into())]),
        EnvBase::Declared {
            env: Vec::new(),
            dirs: dirs.clone(),
        },
    ] {
        let declared = matches!(tree, EnvBase::Declared { .. });
        let over = env_over(Some(&env), tree);
        if declared {
            assert_eq!(over.declared_dirs(), dirs.as_slice());
        }
        let command = part_env(&over, &[], &[]);
        for withheld in ["BONGOS_PROJECT_TOKEN", "ANTHROPIC_API_KEY"] {
            assert!(!command.contains_key(OsStr::new(withheld)), "{command:?}");
        }
        assert_eq!(command[OsStr::new("PATH")], "/usr/bin");
        assert_eq!(command[OsStr::new("HOME")], "/home/job");
        assert_eq!(command[OsStr::new("CARGO_HOME")], "/cargo");
    }
}
