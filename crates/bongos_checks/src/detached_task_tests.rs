//! Tests of a branch job's prepared run ([`crate::detached_task`]): an ephemeral task no Work
//! store, tree registry or project state writer knows, its records in a throwaway store under
//! the job's scratch folder. Real check scripts, run by the engine of the test world.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bongos_checks_model::evidence::{EvidenceRecord, Params, TreeKind};
use bongos_checks_model::flaky::{FlakeHistory, FlakeId, Platform, Registry, TestVerdict};
use bongos_checks_model::verdict::Verdict;
use bongos_project_repo::{ProjectRepo, StateWriter};
use gpui::TestAppContext;

use crate::base_run_tests::{branch_off, canonical, logged};
use crate::detached_task::{EphemeralTask, STATE_FOLDER, history_toml, open, parse_history};
use crate::engine::{PreparedRun, Refusal, RunChecksRequest, RunReport};
use crate::engine_tests::{OTHER, TASK, World, flaky_world, owed_in, settle_until};
use crate::evidence_store::{scan_records, task_prefix};
use crate::pools_tests::FakeClock;
use crate::test_support::git_in;
use crate::trees::TaskTreesRegistry;

/// `where` runs in the task's own repository; `named` names it.
const CHECKS: &str = "
[[checks.check]]
name = \"where\"
run = \"checks/where-log\"

[[checks.check]]
name = \"named\"
run = \"checks/where-log\"
repos = [\"app\"]
";

/// A linked worktree of the world's tree at its HEAD, as a branch job adds one to its clone.
pub(crate) fn linked_tree(world: &World, name: &str) -> PathBuf {
    let path = world.root().join(name);
    git_in(
        &world.tree,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            path.to_str().unwrap(),
            "HEAD",
        ],
    );
    path
}

/// The world's project with no state store open: the job's copy of it.
pub(crate) fn stateless(world: &World) -> ProjectRepo {
    ProjectRepo::new(world.repo.location().clone(), world.repo.git().clone())
}

/// The job's spec for task `l1` of repository `app` on `tree`, its scratch folder `scratch`.
fn spec(world: &World, tree: &Path, scratch: &Path) -> EphemeralTask {
    EphemeralTask {
        task: Some(TASK.to_string()),
        subject: None,
        set: None,
        repo: Some("app".to_string()),
        base_branch: Some("main".to_string()),
        tree: tree.to_path_buf(),
        project: Some(stateless(world)),
        code_repository: world.tree.clone(),
        scratch: scratch.to_path_buf(),
        history: None,
        env: None,
    }
}

fn open_spec(cx: &mut TestAppContext, spec: EphemeralTask) -> Result<PreparedRun, Refusal> {
    cx.update(|cx| open(spec, cx))
}

/// A workflow node's request for `checks`, the node in branch 1 of the fan `fan`.
fn node_request(world: &World, checks: &[&str]) -> RunChecksRequest {
    let mut key = bongos_workflow_model::NodeKey::new("verify", 1);
    key.branch = vec![("fan".to_string(), 1)];
    RunChecksRequest {
        node: Some(("run-1".to_string(), key)),
        ..world.only(checks)
    }
}

async fn run_prepared(
    world: &World,
    cx: &mut TestAppContext,
    request: RunChecksRequest,
    prepared: PreparedRun,
) -> RunReport {
    world
        .engine
        .update(cx, |engine, cx| engine.run_prepared(request, prepared, cx))
        .await
}

fn state_of(prepared: &PreparedRun) -> Arc<StateWriter> {
    prepared.task.state.clone().expect("the throwaway store")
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

/// The whole run's record of `suite` in `state` (not a rerun).
fn whole_run_in(state: &StateWriter) -> EvidenceRecord {
    let mut whole: Vec<EvidenceRecord> = records_in(state, "suite")
        .into_iter()
        .filter(|record| record.variant.params.is_none())
        .collect();
    assert_eq!(whole.len(), 1, "{whole:?}");
    whole.remove(0)
}

fn lines(tree: &Path, name: &str) -> Vec<String> {
    std::fs::read_to_string(tree.join(name))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

#[gpui::test]
async fn prepared_run_of_a_node_needs_no_work_store_tree_registry_or_project_writer(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let world = World::new(cx, true);
    world.forget_tasks();
    let tree = linked_tree(&world, "branch-tree");
    let scratch = world.root().join("job-scratch");
    let prepared = open_spec(cx, spec(&world, &tree, &scratch)).unwrap();
    let state = state_of(&prepared);
    assert!(!prepared.file_flaky);
    assert!(cx.update(|cx| TaskTreesRegistry::get(cx)).is_none());
    let request = node_request(&world, &["docs"]);

    // The engine knows no such task: a run it looks up is refused.
    let refused = world.run(cx, request.clone()).await;
    assert!(
        matches!(refused.refusal(), Some(Refusal::NoChecks { .. })),
        "{refused:?}"
    );

    let report = run_prepared(&world, cx, request, prepared).await;

    assert_eq!(report.results()[0].verdict, Verdict::Pass, "{report:?}");
    // It ran in the branch's tree, never the task's own.
    assert_eq!(lines(&tree, "order"), ["docs"]);
    assert!(world.lines("order").is_empty());
    // Its record is in the throwaway store only.
    let records = records_in(&state, "docs");
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(report.results()[0].record_id.as_ref(), Some(&records[0].id));
    assert!(world.records("docs").is_empty());
    assert!(scratch.join(STATE_FOLDER).is_dir());

    // One store per scratch folder: a second one is refused while its writer lives, and opens
    // once the writer is let go.
    let again = open_spec(cx, spec(&world, &tree, &scratch));
    assert!(
        matches!(&again, Err(Refusal::NotPrepared { why, .. }) if why.contains("checks state")),
        "{:?}",
        again.err()
    );
    drop(state);
    cx.run_until_parked();
    assert!(open_spec(cx, spec(&world, &tree, &scratch)).is_ok());
}

#[gpui::test]
async fn prepared_run_finds_the_tree_of_the_tasks_repo_and_runs_base_on_its_base_branch(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let world = World::with_checks(cx, true, FakeClock::automatic(), CHECKS);
    let base = branch_off(&world.tree, "app");
    world.forget_tasks();
    let tree = linked_tree(&world, "branch-tree");
    let scratch = world.root().join("job-scratch");
    let prepared = open_spec(cx, spec(&world, &tree, &scratch)).unwrap();
    let state = state_of(&prepared);

    let named = run_prepared(
        &world,
        cx,
        node_request(&world, &["named"]),
        prepared.clone(),
    )
    .await;

    assert_eq!(named.results()[0].verdict, Verdict::Pass, "{named:?}");
    let log = logged(&records_in(&state, "named")[0], 1);
    assert_eq!(log["pwd"], canonical(&tree));
    assert_eq!(log["marker"], "tip of app");

    let request = RunChecksRequest {
        params: Some(Params {
            items: Vec::new(),
            repeat_index: None,
            tree: Some(TreeKind::Base),
            at: None,
            flaky_rerun: false,
        }),
        ..node_request(&world, &["where"])
    };
    let based = run_prepared(&world, cx, request, prepared).await;

    assert_eq!(based.results()[0].verdict, Verdict::Pass, "{based:?}");
    let record = &records_in(&state, "where")[0];
    assert_eq!(record.tree, TreeKind::Base);
    assert_eq!(record.base.as_deref(), Some(base.as_str()));
    assert_eq!(logged(record, 1)["marker"], "base of app");
}

#[gpui::test]
async fn prepared_run_reads_the_flaky_registry_from_the_project_pin(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (world, _pool) = flaky_world(cx);
    world.forget_tasks();
    let tree = linked_tree(&world, "branch-tree");
    let prepared = open_spec(cx, spec(&world, &tree, &world.root().join("job"))).unwrap();
    let state = state_of(&prepared);

    let report = run_prepared(&world, cx, world.only(&["suite"]), prepared).await;
    cx.run_until_parked();

    assert_eq!(report.results()[0].verdict, Verdict::Fail);
    // The registry at the pin knows the test: it is rerun alone and cleared as a flake.
    assert_eq!(
        lines(&tree, "scope-log"),
        ["unset", "items", "items", "items"]
    );
    let failed = whole_run_in(&state);
    let outcome = failed.flaky.clone().expect("the outcome is on the record");
    assert!(outcome.clears(&failed.failing), "{outcome:?}");
    assert!(world.records("suite").is_empty());
}

#[gpui::test]
async fn prepared_run_seeded_over_the_threshold_does_not_accept_a_registered_test(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let (world, _pool) = flaky_world(cx);
    world.forget_tasks();
    let tree = linked_tree(&world, "branch-tree");
    let id = FlakeId::new("suite", "billing::retry");
    let signature = Registry::signature(&id, Platform::default());
    let outcomes: Vec<bool> = (0..20).map(|n| n < 11).collect();
    let history = FlakeHistory::from([(id.clone(), outcomes.clone())]);
    let text = history_toml(&history);
    // Frozen under the test's signature, as the store keeps it.
    assert_eq!(
        parse_history(&text).unwrap(),
        BTreeMap::from([(signature, outcomes)])
    );
    let prepared = open_spec(
        cx,
        EphemeralTask {
            history: Some(text),
            ..spec(&world, &tree, &world.root().join("job"))
        },
    )
    .unwrap();
    let state = state_of(&prepared);

    let report = run_prepared(&world, cx, world.only(&["suite"]), prepared).await;
    cx.run_until_parked();

    assert_eq!(report.results()[0].verdict, Verdict::Fail);
    // Over the threshold: not accepted, and never rerun.
    assert_eq!(lines(&tree, "scope-log"), ["unset"]);
    let outcome = whole_run_in(&state)
        .flaky
        .expect("the outcome is on the record");
    assert_eq!(
        outcome.tests[0].verdict,
        TestVerdict::NotAccepted {
            why: "flaking too often to hide".to_string()
        }
    );
    // The seeded history went on in the throwaway store: the run appended a not flaked entry.
    let kept = crate::flaky_history::history_for(&state, [&id]);
    assert_eq!(kept[&id].len(), 20);
    assert_eq!(kept[&id].last(), Some(&false));
}

/// The keys of the pending filings in `state`, sorted.
fn pending_in(state: &StateWriter) -> Vec<String> {
    let mut keys: Vec<String> = state
        .read(crate::flaky_state::scan_pending)
        .unwrap()
        .into_iter()
        .map(|(_, row)| row.key)
        .collect();
    keys.sort();
    keys
}

#[gpui::test]
async fn prepared_run_that_does_not_file_files_and_retries_nothing(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (world, _pool) = flaky_world(cx);
    world.forget_tasks();
    let tree = linked_tree(&world, "branch-tree");
    let prepared = open_spec(cx, spec(&world, &tree, &world.root().join("job"))).unwrap();
    let state = state_of(&prepared);
    // An earlier filing is owed in the store the run writes.
    let queue = owed_in(cx, &state);

    let report = run_prepared(&world, cx, world.only(&["suite"]), prepared.clone()).await;
    cx.run_until_parked();

    // Classified and rerun, but neither its flake nor the owed filing is filed.
    assert_eq!(report.results()[0].verdict, Verdict::Fail);
    assert!(whole_run_in(&state).flaky.is_some());
    assert!(queue.filed().is_empty(), "{:?}", queue.filed());
    assert_eq!(pending_in(&state), [OTHER]);

    // The same run filing retries what is owed.
    let filing = PreparedRun {
        file_flaky: true,
        ..prepared
    };
    run_prepared(&world, cx, world.only(&["suite"]), filing).await;
    settle_until(cx, "the owed filing is retried", || {
        queue.filed().iter().any(|key| key == OTHER)
    });
}

#[gpui::test]
fn open_refuses_a_spec_naming_no_task_or_no_project_and_opens_no_store(cx: &mut TestAppContext) {
    let world = World::new(cx, true);
    let tree = world.tree.clone();
    let scratch = world.root().join("job");
    let refusal = |cx: &mut TestAppContext, spec: EphemeralTask| match open_spec(cx, spec) {
        Ok(_) => panic!("expected a refusal"),
        Err(refusal) => refusal.to_string(),
    };

    let no_task = refusal(
        cx,
        EphemeralTask {
            task: None,
            ..spec(&world, &tree, &scratch)
        },
    );
    assert!(no_task.contains("the request names no task"), "{no_task}");
    let no_project = refusal(
        cx,
        EphemeralTask {
            project: None,
            ..spec(&world, &tree, &scratch)
        },
    );
    assert!(
        no_project.contains("the request names no project repository"),
        "{no_project}"
    );
    let bad_history = refusal(
        cx,
        EphemeralTask {
            history: Some("tests = 3".to_string()),
            ..spec(&world, &tree, &scratch)
        },
    );
    assert!(
        bad_history.contains("frozen flake history"),
        "{bad_history}"
    );
    assert!(!scratch.join(STATE_FOLDER).exists());

    // No history, or an empty one, seeds nothing.
    let prepared = open_spec(
        cx,
        EphemeralTask {
            history: Some(String::new()),
            ..spec(&world, &tree, &scratch)
        },
    )
    .unwrap();
    let id = FlakeId::new("suite", "billing::retry");
    assert!(crate::flaky_history::history_for(&state_of(&prepared), [&id]).is_empty());
}

#[test]
fn a_frozen_history_is_written_under_the_signature_as_before() {
    let history = FlakeHistory::from([(FlakeId::new("unit", "crate::b"), vec![true, false])]);
    let text = history_toml(&history);
    assert_eq!(text, "[tests]\nflaky-1b4333244dbb7e97 = [true, false]\n");
    assert_eq!(
        parse_history(&text).unwrap(),
        BTreeMap::from([("flaky-1b4333244dbb7e97".to_string(), vec![true, false])])
    );
}
