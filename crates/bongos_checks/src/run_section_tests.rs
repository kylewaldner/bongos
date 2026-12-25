//! Tests of the Checks section of a project run's view ([`crate::run_section`]): records written
//! straight into the project's state, no check process runs.

use bongos_checks_model::evidence::{EvidenceRecord, Output, Params, Scope, StartedBy};
use bongos_checks_model::flaky::{FlakyOutcome, TestOutcome, TestVerdict};
use bongos_checks_model::verdict::Verdict;
use bongos_workflow::{RunSection, RunSectionSource};
use gpui::{BorrowAppContext as _, Entity, TestAppContext};

use crate::engine::ChecksEngine;
use crate::engine_tests::World;
use crate::evidence_store::store_record;
use crate::project_run_tests::{PROJECT, add_sets, facts};
use crate::run_section::{ChecksRunSection, SECTION_TITLE};
use crate::subject::run_subject;
use crate::test_support::record;

const RUN: &str = "r1";

fn project_world(cx: &mut TestAppContext) -> World {
    let world = World::new(cx, true);
    *world.runs.project_run.borrow_mut() =
        Some(facts(Some(world.tree.clone()), Some(world.tree.clone())));
    world.open_project_task(PROJECT);
    set_project_runs(cx, true);
    world
}

fn set_project_runs(cx: &mut TestAppContext, on: bool) {
    cx.update(|cx| {
        cx.update_global::<settings::SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.task_checks.get_or_insert_default().project_runs = Some(on);
            });
        });
    });
}

/// A finished record of `check` for run `r1`'s node `verify#1`.
fn made(check: &str, id: &str, verdict: Verdict) -> EvidenceRecord {
    let mut made = record(&run_subject(RUN), "tree", check, id);
    made.verdict = verdict;
    made.summary = None;
    made.project_run = Some(RUN.to_string());
    made.started_by = StartedBy::Run {
        run_id: RUN.to_string(),
        node_key: "verify#1".to_string(),
    };
    made.output = Output::Path(format!("out/{check}"));
    made
}

fn flaky(key: &str, verdict: TestVerdict) -> FlakyOutcome {
    FlakyOutcome {
        pin_commit: "c1".to_string(),
        tests: vec![TestOutcome {
            check: "x".to_string(),
            key: key.to_string(),
            signature: "s".to_string(),
            verdict,
        }],
        skipped: None,
    }
}

fn store(world: &World, records: &[EvidenceRecord]) {
    world
        .writer()
        .transact(|tx| {
            for record in records {
                store_record(tx, record)?;
            }
            Ok(())
        })
        .unwrap();
}

fn section(engine: &Entity<ChecksEngine>, cx: &mut TestAppContext) -> Option<RunSection> {
    let source = ChecksRunSection::new(engine.clone());
    cx.read(|cx| source.section(&RUN.to_string(), cx))
}

fn three_records() -> Vec<EvidenceRecord> {
    let mut known = made("docs", "01", Verdict::Pass);
    known.flaky = Some(flaky("t_known", TestVerdict::KnownNotRerun));
    let mut failed = made("suite", "03", Verdict::Fail);
    failed.failing = vec!["t_bad".to_string(), "t_new".to_string()];
    failed.flaky = Some(flaky(
        "t_new",
        TestVerdict::FirstTime {
            tip: Vec::new(),
            base: Vec::new(),
        },
    ));
    vec![known, made("lint", "02", Verdict::Pass), failed]
}

const THREE: [&str; 3] = [
    "docs: pass (node verify#1); flaky: known t_known; output out/docs",
    "lint: pass (node verify#1); output out/lint",
    "suite: fail (node verify#1); flaky: first time t_new, filed; failing: t_bad; output out/suite",
];

#[gpui::test]
async fn a_run_shows_its_checks_in_order_with_their_notes(cx: &mut TestAppContext) {
    let world = project_world(cx);
    let mut records = three_records();
    records.reverse();
    store(&world, &records);

    let section = section(&world.engine, cx).unwrap();
    assert_eq!(section.title, SECTION_TITLE);
    assert_eq!(section.lines, THREE);
}

#[gpui::test]
async fn swept_output_shows_deleted_and_the_newest_record_wins(cx: &mut TestAppContext) {
    let world = project_world(cx);
    let mut older = made("docs", "01", Verdict::Fail);
    older.output = Output::Path("out/old".to_string());
    let mut newer = made("docs", "02", Verdict::Pass);
    newer.output = Output::Deleted;
    store(&world, &[older, newer]);

    let section = section(&world.engine, cx).unwrap();
    assert_eq!(
        section.lines,
        ["docs: pass (node verify#1); output deleted"]
    );
}

#[gpui::test]
async fn a_fresh_engine_over_the_same_state_shows_the_same_lines(cx: &mut TestAppContext) {
    let world = project_world(cx);
    store(&world, &three_records());
    let fresh = world.second_engine(cx);

    assert_eq!(section(&fresh, cx).unwrap().lines, THREE);
}

#[gpui::test]
async fn a_task_run_or_the_setting_off_shows_no_section(cx: &mut TestAppContext) {
    let world = project_world(cx);
    store(&world, &three_records());

    set_project_runs(cx, false);
    assert_eq!(section(&world.engine, cx), None);

    set_project_runs(cx, true);
    *world.runs.project_run.borrow_mut() = None;
    assert_eq!(section(&world.engine, cx), None);
}

// The reruns a flaky test got come after the run they rerun for; the line is still that run's,
// with its flake notes, and a fail its reruns cleared reads as the pass its node gave.
#[gpui::test]
async fn a_flaky_tests_reruns_do_not_hide_the_run_they_rerun_for(cx: &mut TestAppContext) {
    let world = project_world(cx);
    add_sets(&world, &DOCS_SET);
    let failed = cleared_docs_fail();
    let mut rerun = made("docs", "02", Verdict::Pass);
    rerun.variant.params = Some(Params {
        items: vec!["t_known".to_string()],
        repeat_index: Some(0),
        tree: None,
        at: None,
        flaky_rerun: true,
    });
    rerun.output = Output::Path("out/rerun".to_string());
    store(&world, &[failed, rerun]);

    let section = section(&world.engine, cx).unwrap();
    assert_eq!(
        section.lines,
        ["docs: pass (node verify#1); flaky: known t_known; output out/docs"]
    );
}

/// The set declaring `docs`, unscoped, at the project's master.
const DOCS_SET: [(&str, &str); 1] = [(
    "docs",
    "[[check]]\nname = \"docs\"\nrun = \"checks/check-log\"\n",
)];

/// A whole unscoped fail of `docs` whose one failing test is a known flake: it clears its node.
fn cleared_docs_fail() -> EvidenceRecord {
    let mut failed = made("docs", "01", Verdict::Fail);
    failed.variant.scope = Scope::Unscoped;
    failed.failing = vec!["t_known".to_string()];
    let mut outcome = flaky("t_known", TestVerdict::Known { reruns: Vec::new() });
    outcome.tests[0].check = "docs".to_string();
    failed.flaky = Some(outcome);
    failed
}

// The page reads a fail as cleared by the node's own rule: a flaky outcome made at another pin
// clears no node, so the fail still reads as a fail, and so does one with no declaration to read.
#[gpui::test]
async fn a_fail_its_node_does_not_clear_still_reads_fail(cx: &mut TestAppContext) {
    let world = project_world(cx);
    let failed = cleared_docs_fail();
    store(&world, std::slice::from_ref(&failed));
    let fail_line = "docs: fail (node verify#1); flaky: known t_known; output out/docs";
    assert_eq!(section(&world.engine, cx).unwrap().lines, [fail_line]);

    add_sets(&world, &DOCS_SET);
    let mut other_pin = failed;
    other_pin.id = "02".to_string();
    if let Some(outcome) = other_pin.flaky.as_mut() {
        outcome.pin_commit = "c0".to_string();
    }
    store(&world, &[other_pin]);
    assert_eq!(section(&world.engine, cx).unwrap().lines, [fail_line]);
}

#[gpui::test]
async fn an_unfinished_record_is_not_listed(cx: &mut TestAppContext) {
    let world = project_world(cx);
    let mut running = made("suite", "02", Verdict::Fail);
    running.ended = None;
    store(&world, &[made("docs", "01", Verdict::Pass), running]);

    let section = section(&world.engine, cx).unwrap();
    assert_eq!(
        section.lines,
        ["docs: pass (node verify#1); output out/docs"]
    );
}
