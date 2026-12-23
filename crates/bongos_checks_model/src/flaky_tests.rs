use std::collections::BTreeMap;

use crate::decl::FlakyPolicy;
use crate::evidence::Scope;
use crate::evidence_tests::record;
use crate::flaky::{
    ClassifyInput, FlakeHistory, ItemStatus, PlanInput, Registry, Rerun, RerunPlan, RerunResult,
    TestVerdict, classify, over_threshold, parse, plan_reruns, rows, signature,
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
    assert!(registry.lookup("unit", "crate::b").is_some());
    assert!(registry.lookup("unit", "crate::b ").is_none());
    assert!(registry.lookup("unit", "Crate::b").is_none());
    assert!(registry.lookup("unit", "crate::").is_none());
    assert!(registry.lookup("Unit", "crate::b").is_none());
}

#[test]
fn the_same_key_under_two_checks_is_two_entries() {
    let (registry, _) = parse(FULL);
    let unit = registry.lookup("unit", "crate::a::slow").unwrap();
    let smoke = registry.lookup("smoke", "crate::a::slow").unwrap();
    assert_ne!(unit.line, smoke.line);
}

#[test]
fn the_signature_is_stable_and_differs_by_check() {
    let sig = signature("unit", "crate::a");
    assert_eq!(sig, signature("unit", "crate::a"));
    assert_ne!(sig, signature("smoke", "crate::a"));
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
                signature: signature("unit", &format!("k{i}")),
                verdict,
            })
            .collect(),
        skipped: None,
    }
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
        signature("unit", "k0"),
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
    });
    assert_eq!(named.tests[0].signature, signature("unit", "a"));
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
    assert_eq!(plan["n3"], RerunPlan { tip: 0, base: 0 });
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
        BTreeMap::from([(signature("unit", "a"), vec![true, true, true, false])]);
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
    let slow = signature("unit", "crate::a::slow");
    let items = BTreeMap::from([(slow.clone(), ItemStatus::Claimed)]);
    let mut outcomes = vec![false; 16];
    outcomes.extend([true, true, true, true]);
    let histories: FlakeHistory = BTreeMap::from([(slow.clone(), outcomes)]);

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
