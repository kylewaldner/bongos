//! A registered flaky failure sent through each site that finishes a check gets an outcome on its
//! record: the sites are a local run of a check, a detached `checks` node (whole, and with an
//! `item`), the adoption of a fan's bundle, and a landing's check. The runs use real check
//! scripts in the test worlds; the clock is the world's fake and the fix queue a fake in memory.
//! The landing row runs in a world of its own (a landing's engine and project), so it is a test
//! of its own checked by the same table assertion.

use bongos_checks_model::evidence::EvidenceRecord;
use bongos_checks_model::verdict::Verdict;
use gpui::TestAppContext;

use crate::detached_task_tests::linked_tree;
use crate::landing_tests::landed_flaky_record;
use crate::workflow_node_detached_tests::{
    adopt, branch_record, bundle, bundle_of, job, node, run, world,
};

/// The record of a detached run that failed for `check` and is not a flaky rerun.
fn failed_record(
    outcome: &bongos_workflow::builtin_nodes::DetachedBuiltinOutcome,
    check: &str,
) -> EvidenceRecord {
    let bundle = bundle_of(outcome);
    let failed: Vec<&EvidenceRecord> = bundle
        .records
        .iter()
        .filter(|record| {
            record.check == check
                && record.verdict == Verdict::Fail
                && record
                    .variant
                    .params
                    .as_ref()
                    .is_none_or(|params| !params.flaky_rerun)
        })
        .collect();
    assert_eq!(failed.len(), 1, "{failed:?}");
    failed[0].clone()
}

/// The record of `suite` a local run of the task's checks filed.
async fn local_record(
    world: &crate::engine_tests::World,
    cx: &mut TestAppContext,
) -> EvidenceRecord {
    let report = world.run(cx, world.only(&["suite"])).await;
    cx.run_until_parked();
    assert_eq!(report.results()[0].verdict, Verdict::Fail);
    let records = world.records("suite");
    let failed: Vec<&EvidenceRecord> = records
        .iter()
        .filter(|record| {
            record.verdict == Verdict::Fail
                && record
                    .variant
                    .params
                    .as_ref()
                    .is_none_or(|params| !params.flaky_rerun)
        })
        .collect();
    assert_eq!(failed.len(), 1, "{records:?}");
    failed[0].clone()
}

#[gpui::test]
async fn a_registered_flake_gets_an_outcome_at_every_check_site(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (world, _clock, _queue) = world(cx);
    let node = node(&world, cx);
    let mut sites: Vec<(&str, EvidenceRecord)> = Vec::new();

    // A `checks` node run whole, with no item.
    sites.push(("local run, no item", local_record(&world, cx).await));
    let tree = linked_tree(&world, "whole-tree");
    let outcome = run(&node, cx, job(&world, &tree, &["suite"])).await;
    assert_eq!(outcome.failure, None, "{outcome:?}");
    sites.push(("detached node, no item", failed_record(&outcome, "suite")));

    // A `checks` node with `item`.
    let tree = linked_tree(&world, "item-tree");
    let mut with_item = job(&world, &tree, &["shard"]);
    with_item.with.insert(
        "item".to_string(),
        toml::Value::String("{{item}}".to_string()),
    );
    with_item.item = Some("shard-3".to_string());
    let outcome = run(&node, cx, with_item).await;
    assert_eq!(outcome.failure, None, "{outcome:?}");
    sites.push(("detached node, with item", failed_record(&outcome, "shard")));

    // A fan of checks adopted from a bundle. Adoption classifies nothing: the branch classified
    // the failure when it ran, so this row checks that adoption carries the outcome through.
    let adopted = adopt(&node, cx, 1, &bundle(vec![branch_record("rec-a")])).await;
    assert!(adopted.is_ok(), "{adopted:?}");
    cx.run_until_parked();
    let adopted_record = world
        .records("suite")
        .into_iter()
        .find(|record| record.id == "rec-a")
        .expect("the adopted record");
    sites.push((
        "adopted fan bundle (outcome carried through)",
        adopted_record,
    ));

    assert_eq!(sites.len(), 4);
    assert_every_site_has_an_outcome(&sites);
}

#[gpui::test]
fn a_registered_flake_gets_an_outcome_at_the_landing_site(cx: &mut TestAppContext) {
    let sites = vec![("landing check", landed_flaky_record(cx))];
    assert_every_site_has_an_outcome(&sites);
}

/// Each site's record failed and carries a flaky outcome that clears its failure.
fn assert_every_site_has_an_outcome(sites: &[(&str, EvidenceRecord)]) {
    for (site, record) in sites {
        assert_eq!(record.verdict, Verdict::Fail, "{site}: {record:?}");
        assert!(!record.failing.is_empty(), "{site}: {record:?}");
        let outcome = record
            .flaky
            .as_ref()
            .unwrap_or_else(|| panic!("{site}: the record has no flaky outcome: {record:?}"));
        assert!(
            outcome.clears(&record.failing),
            "{site}: the outcome does not clear the failure: {outcome:?}"
        );
    }
}
