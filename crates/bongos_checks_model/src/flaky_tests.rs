use std::collections::BTreeMap;

use sha2::{Digest as _, Sha256};

use crate::decl::FlakyPolicy;
use crate::evidence::{EvidenceRecord, Params, Scope, StartedBy};
use crate::evidence_tests::record;
use crate::flaky::{
    ClassifyInput, FlakeHistory, FlakeId, ItemStatus, PlanInput, Platform, Registry, Rerun,
    RerunPlan, RerunResult, SliceOf, TestVerdict, WatchRow, classify, over_threshold, parse,
    plan_reruns, rows, watch_pass, watch_result,
};
use crate::verdict::Verdict;

const FULL: &str = r#"version = 1

[registry]
queue = "fixes"

[[test]]
check = "unit"
key = "crate::a::slow"
group = "timing"
first_seen = "first run"
evidence = ["run 1", "run 2"]
item = "FIX-1"

[[test]]
check = "unit"
key = "crate::b"

[[test]]
check = "smoke"
key = "crate::a::slow"
"#;

fn lines(text: &str) -> (Registry, Vec<usize>) {
    let (registry, findings) = parse(text);
    assert!(findings.iter().all(|f| f.is_error()));
    (registry, findings.iter().map(|f| f.line.unwrap()).collect())
}

#[test]
fn a_full_file_parses() {
    let (registry, findings) = parse(FULL);
    assert!(findings.is_empty(), "{findings:?}");
    assert_eq!(registry.queue, "fixes");
    assert_eq!(registry.tests.len(), 3);
    let first = &registry.tests[0];
    assert_eq!(first.group.as_deref(), Some("timing"));
    assert_eq!(first.first_seen.as_deref(), Some("first run"));
    assert_eq!(first.evidence, ["run 1", "run 2"]);
    assert_eq!(first.item.as_deref(), Some("FIX-1"));
    assert_eq!(first.line, 6);
    assert!(registry.tests[1].evidence.is_empty());
    assert_eq!(registry.tests[1].group, None);
}

#[test]
fn a_missing_queue_is_refused() {
    let (_, found) = lines("version = 1\n\n[registry]\n\n[[test]]\ncheck = \"a\"\nkey = \"b\"\n");
    assert_eq!(found, [3]);
}

#[test]
fn an_unknown_key_is_refused_at_its_line() {
    let text = "version = 1\n[registry]\nqueue = \"fixes\"\n[[test]]\ncheck = \"a\"\nkey = \"b\"\nbogus = 1\n";
    let (_, found) = lines(text);
    assert_eq!(found, [7]);
}

#[test]
fn a_duplicate_is_refused_at_the_second() {
    let text = "version = 1\n[registry]\nqueue = \"q\"\n[[test]]\ncheck = \"a\"\nkey = \"b\"\n\n[[test]]\ncheck = \"a\"\nkey = \"b\"\n";
    let (registry, found) = lines(text);
    assert_eq!(found, [8]);
    assert_eq!(registry.tests.len(), 1);
}

#[test]
fn a_key_with_a_line_break_is_refused() {
    let text = "version = 1\n[registry]\nqueue = \"q\"\n[[test]]\ncheck = \"a\"\nkey = \"b\\nc\"\n";
    let (registry, found) = lines(text);
    assert_eq!(found, [6]);
    assert!(registry.tests.is_empty());
}

#[test]
fn version_two_is_refused() {
    let text = "version = 2\n[registry]\nqueue = \"q\"\n";
    let (_, found) = lines(text);
    assert_eq!(found, [1]);
}

#[test]
fn text_that_is_not_toml_gives_an_empty_registry() {
    let (registry, findings) = parse("version = \n");
    assert_eq!(registry, Registry::default());
    assert_eq!(findings.len(), 1);
    assert!(findings[0].line.is_some());
}

#[test]
fn lookup_matches_only_byte_equal_strings() {
    let (registry, _) = parse(FULL);
    assert!(
        registry
            .lookup(&FlakeId::new("unit", "crate::b"), Platform::default())
            .is_some()
    );
    assert!(
        registry
            .lookup(&FlakeId::new("unit", "crate::b "), Platform::default())
            .is_none()
    );
    assert!(
        registry
            .lookup(&FlakeId::new("unit", "Crate::b"), Platform::default())
            .is_none()
    );
    assert!(
        registry
            .lookup(&FlakeId::new("unit", "crate::"), Platform::default())
            .is_none()
    );
    assert!(
        registry
            .lookup(&FlakeId::new("Unit", "crate::b"), Platform::default())
            .is_none()
    );
}

#[test]
fn the_same_key_under_two_checks_is_two_entries() {
    let (registry, _) = parse(FULL);
    let unit = registry
        .lookup(&FlakeId::new("unit", "crate::a::slow"), Platform::default())
        .unwrap();
    let smoke = registry
        .lookup(
            &FlakeId::new("smoke", "crate::a::slow"),
            Platform::default(),
        )
        .unwrap();
    assert_ne!(unit.line, smoke.line);
}

#[test]
fn the_signature_is_stable_and_differs_by_check() {
    let sig = Registry::signature(&FlakeId::new("unit", "crate::a"), Platform::default());
    assert_eq!(
        sig,
        Registry::signature(&FlakeId::new("unit", "crate::a"), Platform::default())
    );
    assert_ne!(
        sig,
        Registry::signature(&FlakeId::new("smoke", "crate::a"), Platform::default())
    );
    assert!(sig.starts_with("flaky-"));
    let hex = &sig["flaky-".len()..];
    assert_eq!(hex.len(), 16);
    assert!(hex.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')));
    assert_eq!(sig, "flaky-3487bcde75d38385");
}

fn rerun(id: &str, result: RerunResult) -> Rerun {
    Rerun {
        id: id.to_string(),
        result,
    }
}

fn passes(ids: &[&str]) -> Vec<Rerun> {
    ids.iter().map(|id| rerun(id, RerunResult::Pass)).collect()
}

fn keys(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| n.to_string()).collect()
}

fn registry(names: &[&str]) -> Registry {
    let mut text = String::from("version = 1\n[registry]\nqueue = \"q\"\n");
    for name in names {
        text.push_str(&format!("[[test]]\ncheck = \"unit\"\nkey = \"{name}\"\n"));
    }
    let (registry, findings) = parse(&text);
    assert!(findings.is_empty());
    registry
}

type Tip = BTreeMap<String, Vec<Rerun>>;
type Base = BTreeMap<String, Result<Vec<Rerun>, String>>;

fn run(
    failing: &[String],
    registry: &Registry,
    policy: &FlakyPolicy,
    history: &FlakeHistory,
    tip: &Tip,
    base: &Base,
) -> Vec<TestVerdict> {
    let outcome = classify(ClassifyInput {
        check: "unit",
        pin_commit: "pin",
        failing,
        registry,
        policy,
        history,
        tip,
        base,
        changed: None,
    });
    assert_eq!(outcome.pin_commit, "pin");
    outcome.tests.into_iter().map(|t| t.verdict).collect()
}

fn outcome_of(verdicts: Vec<TestVerdict>) -> crate::flaky::FlakyOutcome {
    crate::flaky::FlakyOutcome {
        pin_commit: "pin".to_string(),
        tests: verdicts
            .into_iter()
            .enumerate()
            .map(|(i, verdict)| crate::flaky::TestOutcome {
                check: "unit".to_string(),
                key: format!("k{i}"),
                signature: Registry::signature(
                    &FlakeId::new("unit", &format!("k{i}")),
                    Platform::default(),
                ),
                verdict,
            })
            .collect(),
        skipped: None,
    }
}

#[test]
fn a_first_time_test_in_the_branch_diff_is_unclassified() {
    let registry = registry(&[]);
    let failing = keys(&["billing::invoice::totals", "other::thing::works"]);
    let policy = FlakyPolicy::PORTABLE;
    let tip: Tip = failing
        .iter()
        .map(|k| (k.clone(), passes(&["t1", "t2", "t3"])))
        .collect();
    let base: Base = failing
        .iter()
        .map(|k| (k.clone(), Ok(passes(&["b1", "b2", "b3"]))))
        .collect();
    let changed = keys(&["crates/x/src/billing/invoice.rs"]);
    let outcome = classify(ClassifyInput {
        check: "unit",
        pin_commit: "pin",
        failing: &failing,
        registry: &registry,
        policy: &policy,
        history: &BTreeMap::new(),
        tip: &tip,
        base: &base,
        changed: Some(&changed),
    });
    assert_eq!(
        outcome.tests[0].verdict,
        TestVerdict::Unclassified {
            why: crate::flaky::CHANGED_BY_BRANCH.to_string()
        }
    );
    assert!(matches!(
        outcome.tests[1].verdict,
        TestVerdict::FirstTime { .. }
    ));
}

#[test]
fn changed_by_branch_matches_the_module_file() {
    use crate::flaky::changed_by_branch;
    let crate_file = keys(&["crates/x/src/billing/invoice.rs"]);
    assert!(changed_by_branch("billing::invoice::totals", &crate_file));
    assert!(changed_by_branch("billing::invoice", &crate_file));
    assert!(changed_by_branch(
        "billing::invoice::tests::totals",
        &crate_file
    ));
    assert!(!changed_by_branch(
        "billing::receipt::tests::totals",
        &crate_file
    ));
    assert!(!changed_by_branch("billing::receipt::totals", &crate_file));
    let tests_file = keys(&["crates/bongos_checks/src/flaky_run_tests.rs"]);
    assert!(changed_by_branch("flaky_run_tests::foo", &tests_file));
    assert!(!changed_by_branch("flaky_run::foo", &tests_file));
    let mod_file = keys(&["src/billing/mod.rs"]);
    assert!(changed_by_branch("billing::works", &mod_file));
    assert!(!changed_by_branch("billing::works", &[]));
}

#[test]
fn known_first_time_and_not_rerun_clear_and_are_noted() {
    let registry = registry(&["a", "b"]);
    let failing = keys(&["a", "b", "new"]);
    let mut policy = FlakyPolicy::PORTABLE;
    let tip: Tip = failing
        .iter()
        .map(|k| (k.clone(), passes(&["t1", "t2", "t3"])))
        .collect();
    let base: Base = BTreeMap::from([("new".to_string(), Ok(passes(&["b1", "b2", "b3"])))]);
    let verdicts = run(&failing, &registry, &policy, &BTreeMap::new(), &tip, &base);
    assert_eq!(
        verdicts[0],
        TestVerdict::Known {
            reruns: keys(&["t1", "t2", "t3"])
        }
    );
    assert_eq!(
        verdicts[2],
        TestVerdict::FirstTime {
            tip: keys(&["t1", "t2", "t3"]),
            base: keys(&["b1", "b2", "b3"])
        }
    );
    let outcome = outcome_of(verdicts);
    assert_eq!(
        outcome.tests[0].signature,
        Registry::signature(&FlakeId::new("unit", "k0"), Platform::default()),
        "helper signature"
    );
    let named = classify(ClassifyInput {
        check: "unit",
        pin_commit: "pin",
        failing: &failing,
        registry: &registry,
        policy: &policy,
        history: &BTreeMap::new(),
        tip: &tip,
        base: &base,
        changed: None,
    });
    assert_eq!(
        named.tests[0].signature,
        Registry::signature(&FlakeId::new("unit", "a"), Platform::default())
    );
    assert!(named.clears(&failing));
    assert!(!named.blocks_accepting());
    assert_eq!(
        named.note(),
        "pass, 3 flaky (2 rerun and passed, 1 first time)"
    );
    assert!(!named.clears(&keys(&["other"])));

    policy.rerun_registered = false;
    let verdicts = run(
        &keys(&["a"]),
        &registry,
        &policy,
        &BTreeMap::new(),
        &Tip::new(),
        &Base::new(),
    );
    assert_eq!(verdicts, vec![TestVerdict::KnownNotRerun]);
    assert_eq!(outcome_of(verdicts).note(), "pass, 1 flaky (not rerun)");
    assert_eq!(outcome_of(Vec::new()).note(), "", "no flaky test, no note");
}

#[test]
fn a_failed_tip_rerun_is_a_regression_for_registered_and_new_tests() {
    let registry = registry(&["a"]);
    let failing = keys(&["a", "new"]);
    let tip: Tip = failing
        .iter()
        .map(|k| {
            (
                k.clone(),
                vec![
                    rerun("t1", RerunResult::Pass),
                    rerun("t2", RerunResult::Fail),
                ],
            )
        })
        .collect();
    let verdicts = run(
        &failing,
        &registry,
        &FlakyPolicy::PORTABLE,
        &BTreeMap::new(),
        &tip,
        &Base::new(),
    );
    let regression = TestVerdict::Regression {
        rerun: "t2".to_string(),
    };
    assert_eq!(verdicts, vec![regression.clone(), regression]);
    let outcome = outcome_of(verdicts);
    assert!(outcome.blocks_accepting());
    assert!(!outcome.clears(&keys(&["k0"])));
}

#[test]
fn a_tip_failure_is_also_rerun_at_the_base_until_a_base_rerun_does_not_fail() {
    let registry = registry(&["a"]);
    let failing = keys(&["a", "new"]);
    let tip: Tip = failing
        .iter()
        .map(|k| (k.clone(), vec![rerun("t1", RerunResult::Fail)]))
        .collect();
    let plan = |base: BTreeMap<String, Vec<Rerun>>| {
        plan_reruns(&PlanInput {
            check: "unit",
            failing: &failing,
            registry: &registry,
            policy: &FlakyPolicy::PORTABLE,
            history: &BTreeMap::new(),
            tip: &tip,
            base: &base,
        })
    };
    let fresh = plan(BTreeMap::new());
    assert_eq!(fresh["a"], RerunPlan { tip: 0, base: 3 });
    assert_eq!(fresh["new"], RerunPlan { tip: 0, base: 3 });
    let later = plan(BTreeMap::from([
        ("a".to_string(), vec![rerun("b1", RerunResult::Fail)]),
        ("new".to_string(), passes(&["b1"])),
    ]));
    assert_eq!(later["a"], RerunPlan { tip: 0, base: 2 });
    assert_eq!(
        later["new"],
        RerunPlan { tip: 0, base: 0 },
        "a base pass decides"
    );
}

#[test]
fn a_tip_failure_failing_at_every_base_rerun_fails_at_base_and_clears() {
    let registry = registry(&["a"]);
    let failing = keys(&["a", "new"]);
    let tip: Tip = failing
        .iter()
        .map(|k| (k.clone(), vec![rerun("t1", RerunResult::Fail)]))
        .collect();
    let fails = vec![
        rerun("b1", RerunResult::Fail),
        rerun("b2", RerunResult::Fail),
        rerun("b3", RerunResult::Fail),
    ];
    let base: Base = failing
        .iter()
        .map(|k| (k.clone(), Ok(fails.clone())))
        .collect();
    let outcome = classify(ClassifyInput {
        check: "unit",
        pin_commit: "pin",
        failing: &failing,
        registry: &registry,
        policy: &FlakyPolicy::PORTABLE,
        history: &BTreeMap::new(),
        tip: &tip,
        base: &base,
        changed: None,
    });
    let at_base = TestVerdict::FailsAtBase {
        tip: keys(&["t1"]),
        base: keys(&["b1", "b2", "b3"]),
    };
    let verdicts: Vec<TestVerdict> = outcome.tests.iter().map(|t| t.verdict.clone()).collect();
    assert_eq!(verdicts, vec![at_base.clone(), at_base]);
    assert!(outcome.clears(&failing));
    assert!(!outcome.blocks_accepting());
    assert_eq!(outcome.note(), "pass, 2 flaky (fails at base)");
}

#[test]
fn a_tip_failure_that_passes_or_cannot_run_at_the_base_blocks() {
    let registry = Registry::default();
    let failing = keys(&["passes", "budget", "unsure"]);
    let tip: Tip = failing
        .iter()
        .map(|k| (k.clone(), vec![rerun("t1", RerunResult::Fail)]))
        .collect();
    let base: Base = BTreeMap::from([
        (
            "passes".to_string(),
            Ok(vec![
                rerun("b1", RerunResult::Fail),
                rerun("b2", RerunResult::Pass),
            ]),
        ),
        ("budget".to_string(), Err("base budget reached".to_string())),
        (
            "unsure".to_string(),
            Ok(vec![rerun("b1", RerunResult::Inconclusive)]),
        ),
    ]);
    let verdicts = run(
        &failing,
        &registry,
        &FlakyPolicy::PORTABLE,
        &BTreeMap::new(),
        &tip,
        &base,
    );
    assert_eq!(
        verdicts,
        vec![
            TestVerdict::Regression {
                rerun: "t1".to_string()
            },
            TestVerdict::Unclassified {
                why: "base budget reached".to_string()
            },
            TestVerdict::Unclassified {
                why: "failed at the tip, base rerun was inconclusive".to_string()
            },
        ]
    );
    assert!(outcome_of(verdicts).blocks_accepting());
}

#[test]
fn mixed_inconclusive_and_unreached_reruns_are_unclassified() {
    let registry = Registry::default();
    let failing = keys(&["mixed", "unsure", "budget", "absent"]);
    let tip: Tip = BTreeMap::from([
        ("mixed".to_string(), passes(&["t1"])),
        (
            "unsure".to_string(),
            vec![rerun("t2", RerunResult::Inconclusive)],
        ),
        ("budget".to_string(), passes(&["t3"])),
        ("absent".to_string(), Vec::new()),
    ]);
    let base: Base = BTreeMap::from([
        (
            "mixed".to_string(),
            Ok(vec![rerun("b1", RerunResult::Fail)]),
        ),
        ("budget".to_string(), Err("base budget reached".to_string())),
    ]);
    let policy = FlakyPolicy {
        first_time_cap: 9,
        ..FlakyPolicy::PORTABLE
    };
    let whys: Vec<String> = run(&failing, &registry, &policy, &BTreeMap::new(), &tip, &base)
        .into_iter()
        .map(|v| match v {
            TestVerdict::Unclassified { why } => why,
            other => panic!("expected Unclassified, got {other:?}"),
        })
        .collect();
    assert_eq!(
        whys,
        vec![
            "passed at the tip, failed at the base commit",
            "tip rerun was inconclusive",
            "base budget reached",
            "no tip rerun result"
        ]
    );

    let mut passed = record("unit", "1", Scope::Unscoped);
    assert_eq!(RerunResult::of(&passed, "x"), RerunResult::Pass);
    passed.verdict = Verdict::Fail;
    assert_eq!(RerunResult::of(&passed, "x"), RerunResult::Fail);
    passed.failing = keys(&["y"]);
    assert_eq!(RerunResult::of(&passed, "x"), RerunResult::Inconclusive);
    passed.failing = keys(&["y", "x"]);
    assert_eq!(RerunResult::of(&passed, "x"), RerunResult::Fail);
}

#[test]
fn more_new_failures_than_the_cap_are_not_accepted_and_need_no_base_reruns() {
    let registry = registry(&["a"]);
    let policy = FlakyPolicy::PORTABLE;
    let failing = keys(&["a", "n1", "n2", "n3"]);
    let mut tip: Tip = failing
        .iter()
        .map(|k| (k.clone(), passes(&["t1", "t2", "t3"])))
        .collect();
    tip.insert("n3".to_string(), vec![rerun("t9", RerunResult::Fail)]);
    let plan = plan_reruns(&PlanInput {
        check: "unit",
        failing: &failing,
        registry: &registry,
        policy: &policy,
        history: &BTreeMap::new(),
        tip: &tip,
        base: &BTreeMap::new(),
    });
    assert_eq!(plan["a"], RerunPlan { tip: 0, base: 0 });
    assert_eq!(plan["n1"], RerunPlan { tip: 0, base: 0 });
    assert_eq!(plan["n3"], RerunPlan { tip: 0, base: 3 });
    let verdicts = run(
        &failing,
        &registry,
        &policy,
        &BTreeMap::new(),
        &tip,
        &Base::new(),
    );
    let text =
        "3 tests not in the registry failed; at most 2 first-time flakes are accepted per run";
    assert!(matches!(verdicts[0], TestVerdict::Known { .. }));
    assert_eq!(
        verdicts[1],
        TestVerdict::NotAccepted {
            why: text.to_string()
        }
    );
    assert_eq!(
        verdicts[2],
        TestVerdict::NotAccepted {
            why: text.to_string()
        }
    );
    assert_eq!(
        verdicts[3],
        TestVerdict::Regression {
            rerun: "t9".to_string()
        }
    );

    // Within the cap the plan asks for the base reruns once the tip reruns passed.
    let few = keys(&["n1", "n2"]);
    let plan = plan_reruns(&PlanInput {
        check: "unit",
        failing: &few,
        registry: &registry,
        policy: &policy,
        history: &BTreeMap::new(),
        tip: &BTreeMap::from([
            ("n1".to_string(), passes(&["t1", "t2", "t3"])),
            ("n2".to_string(), passes(&["t1"])),
        ]),
        base: &BTreeMap::from([("n1".to_string(), passes(&["b1"]))]),
    });
    assert_eq!(plan["n1"], RerunPlan { tip: 0, base: 2 });
    assert_eq!(plan["n2"], RerunPlan { tip: 2, base: 0 });
}

#[test]
fn a_registered_test_over_the_rate_threshold_is_not_accepted() {
    let policy = FlakyPolicy {
        rate_window: 4,
        rate_percent: 50,
        ..FlakyPolicy::PORTABLE
    };
    assert!(
        !over_threshold(&[true, true, false, false], &policy),
        "at the bound"
    );
    assert!(over_threshold(&[false, true, true, true], &policy));
    assert!(
        over_threshold(&[true, true, true, false, false, true, true, true], &policy),
        "last window only"
    );
    assert!(
        !over_threshold(&[true, true, true], &policy),
        "window not full"
    );

    let registry = registry(&["a"]);
    let history: FlakeHistory =
        BTreeMap::from([(FlakeId::new("unit", "a"), vec![true, true, true, false])]);
    let failing = keys(&["a"]);
    let verdicts = run(
        &failing,
        &registry,
        &policy,
        &history,
        &Tip::new(),
        &Base::new(),
    );
    assert_eq!(
        verdicts,
        vec![TestVerdict::NotAccepted {
            why: "flaking too often to hide".to_string()
        }]
    );
    let plan = plan_reruns(&PlanInput {
        check: "unit",
        failing: &failing,
        registry: &registry,
        policy: &policy,
        history: &history,
        tip: &Tip::new(),
        base: &BTreeMap::new(),
    });
    assert_eq!(plan["a"], RerunPlan::default());
}

#[test]
fn rows_list_each_entry_with_its_item_state_and_recent_flakes() {
    let (registry, _) = parse(FULL);
    let slow = Registry::signature(&FlakeId::new("unit", "crate::a::slow"), Platform::default());
    let items = BTreeMap::from([(slow.clone(), ItemStatus::Claimed)]);
    let mut outcomes = vec![false; 16];
    outcomes.extend([true, true, true, true]);
    let histories: FlakeHistory =
        BTreeMap::from([(FlakeId::new("unit", "crate::a::slow"), outcomes)]);

    let listed = rows(&registry, &items, &histories);

    assert_eq!(listed.len(), 3);
    let row = listed
        .iter()
        .find(|row| row.check == "unit" && row.key == "crate::a::slow")
        .unwrap();
    assert_eq!(row.recent(), "4 of 20");
    assert_eq!((row.flaked, row.runs), (4, 20));
    assert_eq!(row.group.as_deref(), Some("timing"));
    assert_eq!(row.first_seen.as_deref(), Some("first run"));
    assert_eq!(row.item.as_deref(), Some("FIX-1"));
    assert_eq!(row.state, Some(ItemStatus::Claimed));
    assert_eq!(row.signature, slow);
    // An entry with no item and no history has neither.
    let bare = listed.iter().find(|row| row.key == "crate::b").unwrap();
    assert_eq!(bare.recent(), "0 of 0");
    assert_eq!((bare.item.as_deref(), bare.state), (None, None));
    let json = serde_json::to_value(row).unwrap();
    assert_eq!(json["state"], "claimed");
    assert_eq!(json["flaked"], 4);
}

#[test]
fn rows_are_ordered_by_check_then_key_whatever_the_file_order() {
    let (registry, _) = parse(FULL);
    let mut reversed = registry.clone();
    reversed.tests.reverse();

    let first = rows(&registry, &BTreeMap::new(), &FlakeHistory::new());
    let second = rows(&reversed, &BTreeMap::new(), &FlakeHistory::new());

    let order: Vec<(&str, &str)> = first
        .iter()
        .map(|row| (row.check.as_str(), row.key.as_str()))
        .collect();
    assert_eq!(
        order,
        [
            ("smoke", "crate::a::slow"),
            ("unit", "crate::a::slow"),
            ("unit", "crate::b"),
        ]
    );
    assert_eq!(first, second);
}

// Watch passes.

fn watch(slice: Option<(&str, &str)>) -> WatchRow {
    WatchRow {
        item: "fixes#1".to_string(),
        attempts: 1,
        check: "unit".to_string(),
        slice: slice.map(|(fan, key)| SliceOf {
            fan: fan.to_string(),
            key: key.to_string(),
        }),
        since: "10".to_string(),
        passes: Vec::new(),
    }
}

/// A passing record of project run `run` after the watch started, of one slice of fan `review#1`
/// holding `items`.
fn slice_pass(items: &[&str]) -> EvidenceRecord {
    let mut pass = record("unit", "20", Scope::Unscoped);
    pass.project_run = Some("run-1".to_string());
    pass.started_by = StartedBy::Run {
        run_id: "run-1".to_string(),
        node_key: "review[items=2]#1".to_string(),
    };
    pass.variant.params = Some(Params {
        items: keys(items),
        repeat_index: None,
        tree: None,
        at: None,
        flaky_rerun: false,
    });
    pass
}

#[test]
fn a_pass_of_the_same_check_and_slice_counts_toward_a_watch() {
    let slice = watch(Some(("review#1", "x")));
    assert!(watch_pass(&slice, &slice_pass(&["x"]), "x"));
    let mut whole = slice_pass(&[]);
    whole.started_by = StartedBy::Run {
        run_id: "run-1".to_string(),
        node_key: "review#1".to_string(),
    };
    whole.variant.params = None;
    assert!(watch_pass(&watch(None), &whole, "x"));
    assert!(!watch_pass(&slice, &whole, "x"), "a whole run is no slice");
    assert!(!watch_pass(&watch(None), &slice_pass(&["x"]), "x"));
}

#[test]
fn a_re_cut_slice_of_the_fan_holding_the_key_counts_with_other_items() {
    let slice = watch(Some(("review#1", "x")));
    assert!(watch_pass(&slice, &slice_pass(&["a", "x", "b"]), "x"));
}

#[test]
fn a_slice_not_holding_the_key_does_not_count() {
    let slice = watch(Some(("review#1", "x")));
    assert!(!watch_pass(&slice, &slice_pass(&["a", "b"]), "x"));
}

#[test]
fn a_slice_of_another_fan_does_not_count() {
    let slice = watch(Some(("other#1", "x")));
    assert!(!watch_pass(&slice, &slice_pass(&["x"]), "x"));
}

#[test]
fn a_record_of_another_check_does_not_count_toward_a_watch() {
    let slice = watch(Some(("review#1", "x")));
    let mut other = slice_pass(&["x"]);
    other.check = "smoke".to_string();
    assert!(!watch_pass(&slice, &other, "x"));
}

#[test]
fn a_record_at_or_before_since_does_not_count() {
    let slice = watch(Some(("review#1", "x")));
    for id in ["10", "05"] {
        let mut early = slice_pass(&["x"]);
        early.id = id.to_string();
        assert!(!watch_pass(&slice, &early, "x"), "{id}");
    }
}

#[test]
fn a_flaky_rerun_record_does_not_count_toward_a_watch() {
    let slice = watch(Some(("review#1", "x")));
    let mut rerun = slice_pass(&["x"]);
    rerun.variant.params.as_mut().unwrap().flaky_rerun = true;
    assert!(!watch_pass(&slice, &rerun, "x"));
}

#[test]
fn a_watched_record_failing_the_key_is_a_fail_of_the_watch() {
    let slice = watch(Some(("review#1", "x")));
    let mut fail = slice_pass(&["x"]);
    fail.verdict = Verdict::Fail;
    fail.failing = keys(&["x"]);
    assert_eq!(watch_result(&slice, &fail, "x"), Some(RerunResult::Fail));
    assert!(!watch_pass(&slice, &fail, "x"));
    fail.check = "smoke".to_string();
    assert_eq!(watch_result(&slice, &fail, "x"), None, "another check");
}

const FIXTURE_REGISTRY: &str = include_str!("../test-fixtures/flaky_registry.toml");
const FIXTURE_EVIDENCE: &str = include_str!("../test-fixtures/evidence_record.json");
const FIXTURE_SIGNATURES: &str = include_str!("../test-fixtures/flaky_signatures.tsv");

#[test]
fn fixture_registry_parses_to_its_entries_without_findings() {
    let (registry, findings) = parse(FIXTURE_REGISTRY);
    assert!(findings.is_empty(), "{findings:?}");
    assert_eq!(registry.queue, "fixes");
    assert_eq!(registry.tests.len(), 2);
    let slow = registry
        .lookup(&FlakeId::new("unit", "crate::a::slow"), Platform::default())
        .unwrap();
    assert_eq!(slow.group.as_deref(), Some("timing"));
    assert_eq!(slow.first_seen.as_deref(), Some("first run"));
    assert_eq!(slow.evidence, ["run 1", "run 2"]);
    assert_eq!(slow.item.as_deref(), Some("FIX-1"));
    let bare = registry
        .lookup(&FlakeId::new("unit", "crate::b"), Platform::default())
        .unwrap();
    assert_eq!(bare.group, None);
    assert!(bare.evidence.is_empty());
}

#[test]
fn fixture_evidence_record_round_trips_byte_identically() {
    let record: EvidenceRecord = serde_json::from_str(FIXTURE_EVIDENCE).unwrap();
    assert_eq!(serde_json::to_string(&record).unwrap(), FIXTURE_EVIDENCE);
}

#[test]
fn fixture_evidence_record_without_a_platform_reads_as_linux_and_writes_none() {
    let record: EvidenceRecord = serde_json::from_str(FIXTURE_EVIDENCE).unwrap();
    assert_eq!(record.platform, Platform::LinuxX86_64);
    let written = serde_json::to_string(&record).unwrap();
    assert!(!written.contains("platform"), "{written}");
}

#[test]
fn evidence_record_of_another_platform_writes_its_platform() {
    let mut record: EvidenceRecord = serde_json::from_str(FIXTURE_EVIDENCE).unwrap();
    record.platform = Platform::TestOther;
    let written = serde_json::to_string(&record).unwrap();
    assert!(
        written.contains(r#","platform":"test-other","output":"#),
        "{written}"
    );
    assert_eq!(
        serde_json::from_str::<EvidenceRecord>(&written).unwrap(),
        record
    );
}

#[test]
fn signature_of_another_platform_hashes_its_stable_name() {
    let id = FlakeId::new("unit", "crate::b");
    let mut hasher = Sha256::new();
    hasher.update(b"unit\0crate::b\0test-other");
    let digest = hasher.finalize();
    let hex: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    assert_eq!(
        Registry::signature(&id, Platform::TestOther),
        format!("flaky-{hex}")
    );
}

#[test]
fn fixture_signatures_match_the_current_signature() {
    let mut lines = 0;
    for line in FIXTURE_SIGNATURES.lines() {
        let [check, key, sig] = line.split('\t').collect::<Vec<_>>()[..] else {
            panic!("bad fixture line {line:?}");
        };
        assert_eq!(
            Registry::signature(&FlakeId::new(check, key), Platform::default()),
            sig
        );
        lines += 1;
    }
    assert_eq!(lines, 3);
}

#[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct WithPlatform {
    id: String,
    #[serde(default, skip_serializing_if = "Platform::is_default")]
    platform: Platform,
}

#[test]
fn platform_defaults_to_linux_x86_64_and_is_omitted_when_default() {
    assert_eq!(Platform::default(), Platform::LinuxX86_64);
    assert!(Platform::default().is_default());
    let read: WithPlatform = serde_json::from_str(r#"{"id":"a"}"#).unwrap();
    assert_eq!(read.platform, Platform::LinuxX86_64);
    assert_eq!(serde_json::to_string(&read).unwrap(), r#"{"id":"a"}"#);
}

#[test]
fn platform_explicit_form_reads_and_its_name_is_stable() {
    let read: WithPlatform =
        serde_json::from_str(r#"{"id":"a","platform":"linux-x86_64"}"#).unwrap();
    assert_eq!(read.platform, Platform::LinuxX86_64);
    assert_eq!(
        serde_json::to_string(&Platform::LinuxX86_64).unwrap(),
        r#""linux-x86_64""#
    );
}

#[test]
fn flake_id_round_trips_and_orders_by_check_then_key() {
    let id = FlakeId {
        check: "unit".into(),
        key: "crate::a".into(),
    };
    let json = serde_json::to_string(&id).unwrap();
    assert_eq!(json, r#"{"check":"unit","key":"crate::a"}"#);
    assert_eq!(serde_json::from_str::<FlakeId>(&json).unwrap(), id);
    let later = FlakeId {
        check: "unit".into(),
        key: "crate::b".into(),
    };
    assert!(id < later);
}

#[test]
fn registry_lookup_ignores_an_entry_of_another_platform() {
    let (mut registry, _) = parse(FIXTURE_REGISTRY);
    let id = FlakeId::new("unit", "crate::b");
    assert!(registry.lookup(&id, Platform::default()).is_some());
    assert!(registry.lookup(&id, Platform::TestOther).is_none());
    for entry in &mut registry.tests {
        entry.platform = Platform::TestOther;
    }
    assert!(registry.lookup(&id, Platform::default()).is_none());
    assert!(registry.lookup(&id, Platform::TestOther).is_some());
}

#[test]
fn registry_default_signature_is_the_recorded_string() {
    let id = FlakeId::new("unit", "crate::b");
    assert_eq!(
        Registry::signature(&id, Platform::default()),
        "flaky-1b4333244dbb7e97"
    );
    assert_ne!(
        Registry::signature(&id, Platform::TestOther),
        Registry::signature(&id, Platform::default())
    );
}

#[test]
fn empty_registry_finds_nothing() {
    let registry = Registry::default();
    assert!(
        registry
            .lookup(&FlakeId::new("unit", "crate::b"), Platform::default())
            .is_none()
    );
}
