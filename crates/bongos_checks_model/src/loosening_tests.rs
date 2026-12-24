use crate::decl::Inherit;
use crate::effective::{
    Applicability, Declared, Dropped, EffectiveSet, LooseningKind as K, Row, Source, loosening,
};
use crate::evidence_tests::{row, row_named};

fn set(rows: Vec<Row>) -> EffectiveSet {
    EffectiveSet {
        task_id: "t1".to_string(),
        applicability: Applicability::Checks,
        is_group: false,
        inherit: Inherit::Parent,
        rows,
        closing: Vec::new(),
        dropped: Vec::new(),
        findings: Vec::new(),
    }
}

fn kinds(old: &str, new: &str) -> Vec<K> {
    loosening(&set(vec![row(old)]), &set(vec![row(new)]))
        .into_iter()
        .map(|l| l.kind)
        .collect()
}

#[test]
fn an_unchanged_or_tightened_check_loosens_nothing() {
    assert!(kinds("", "").is_empty());
    assert!(kinds("pass = [0, 2]\n", "pass = [0]\n").is_empty());
    assert!(kinds("", "fail = [1, 2]\n").is_empty());
    assert!(kinds("required = false\n", "").is_empty());
    assert!(kinds("", "summary = \"ok\"\nresult_file = true\n").is_empty());
}

#[test]
fn a_removed_row_is_found() {
    let found = loosening(&set(vec![row("")]), &set(Vec::new()));
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].check, "tests");
    assert_eq!(found[0].kind, K::Removed);
}

#[test]
fn a_dropped_row_is_found_as_dropped() {
    let old = set(vec![row("")]);
    let mut new = set(Vec::new());
    new.dropped.push(Dropped {
        by: "t1".to_string(),
        row: row(""),
    });
    let found = loosening(&old, &new);
    assert_eq!(found[0].kind, K::Dropped);
}

#[test]
fn a_task_that_no_longer_has_checks_apply_loses_every_row() {
    let old = set(vec![row("")]);
    let mut new = set(vec![row("")]);
    new.applicability = Applicability::NoChecksApply;
    assert_eq!(loosening(&old, &new)[0].kind, K::Removed);
}

#[test]
fn made_advisory_is_found() {
    assert_eq!(kinds("", "required = false\n"), [K::MadeAdvisory]);
}

#[test]
fn wider_pass_codes_are_found_with_a_readable_message() {
    let found = loosening(&set(vec![row("")]), &set(vec![row("pass = [0, 2]\n")]));
    assert_eq!(
        found[0].kind,
        K::WiderPass {
            old: vec![0],
            new: vec![0, 2]
        }
    );
    assert_eq!(found[0].to_string(), "check tests: pass codes 0 -> 0, 2");
}

#[test]
fn a_narrower_fail_list_is_found() {
    assert_eq!(
        kinds("fail = [1, 2]\n", "fail = [1]\n"),
        [K::NarrowerFail {
            old: vec![1, 2],
            new: vec![1]
        }]
    );
    assert_eq!(kinds("", "fail = [2]\n").len(), 1);
}

#[test]
fn another_run_or_command_is_found() {
    assert_eq!(
        kinds("", "command = [\"true\"]\n"),
        [K::ChangedRun {
            old: "t".into(),
            new: "true".into()
        }]
    );
    assert_eq!(kinds("run = \"a\"\n", "run = \"b\"\n").len(), 1);
    assert!(kinds("run = \"a\"\n", "run = \"a\"\n").is_empty());
}

#[test]
fn a_removed_summary_or_result_file_is_found() {
    assert_eq!(kinds("summary = \"ok\"\n", ""), [K::RemovedSummary]);
    assert_eq!(kinds("result_file = true\n", ""), [K::RemovedResultFile]);
}

#[test]
fn a_scope_widened_from_all_to_a_script_is_found() {
    let found = kinds("scope = \"all\"\n", "scope = { script = \"s\" }\n");
    assert_eq!(
        found,
        [K::ScopeWidened {
            old: "all".into(),
            new: "script s".into()
        }]
    );
    assert_eq!(kinds("", "scope = { script = \"s\" }\n").len(), 1);
    assert_eq!(
        kinds(
            "scope = { script = \"s\" }\n",
            "scope = { script = \"s\" }\n"
        ),
        []
    );
    assert_eq!(
        kinds(
            "scope = { script = \"s\" }\n",
            "scope = { script = \"u\" }\n"
        )
        .len(),
        1
    );
    assert!(kinds("scope = { script = \"s\" }\n", "scope = \"all\"\n").is_empty());
}

#[test]
fn a_new_or_accepted_is_found() {
    assert_eq!(
        kinds("", "or_accepted = \"flake\"\n"),
        [K::NewAccepted { by: "flake".into() }]
    );
    assert!(kinds("or_accepted = \"flake\"\n", "or_accepted = \"flake\"\n").is_empty());
}

#[test]
fn several_findings_come_together_and_advisory_old_rows_are_ignored() {
    assert_eq!(kinds("", "required = false\npass = [0, 5]\n").len(), 2);
    let old = set(vec![row("required = false\n")]);
    assert!(loosening(&old, &set(Vec::new())).is_empty());
}

#[test]
fn a_group_is_compared_on_its_closing_set() {
    let mut old = set(Vec::new());
    old.is_group = true;
    old.closing = vec![Row {
        source: Source::Closing { group: "t1".into() },
        declared: Declared {
            file: "f".into(),
            check: "tests".into(),
            line: None,
        },
        ..row("")
    }];
    let mut new = old.clone();
    new.closing.clear();
    assert_eq!(loosening(&old, &new)[0].kind, K::Removed);
}

fn accept_sets(old_b: &str, new_b: &str) -> Vec<K> {
    let a = "or_accepted = \"flake\"\n";
    loosening(
        &set(vec![row(a), row_named("flake", old_b)]),
        &set(vec![row(a), row_named("flake", new_b)]),
    )
    .into_iter()
    .map(|l| l.kind)
    .collect()
}

#[test]
fn a_loosened_accepting_check_is_found() {
    let found = accept_sets("required = false\n", "required = false\nrun = \"true\"\n");
    assert!(matches!(
        &found[..],
        [K::AcceptorLoosened { by, kind }] if by == "flake" && matches!(**kind, K::ChangedRun { .. })
    ));
    let found = accept_sets("required = false\n", "required = false\npass = [0, 3]\n");
    assert_eq!(found.len(), 1);
    assert!(accept_sets("required = false\n", "required = false\n").is_empty());
    let a = "or_accepted = \"flake\"\n";
    let text = loosening(
        &set(vec![row(a), row_named("flake", "")]),
        &set(vec![row(a), row_named("flake", "pass = [0, 3]\n")]),
    )[0]
    .to_string();
    assert_eq!(
        text,
        "check tests: accepting check flake: pass codes 0 -> 0, 3"
    );
}

#[test]
fn an_accepting_check_new_in_the_set_is_found() {
    let a = "or_accepted = \"flake\"\n";
    let found = loosening(
        &set(vec![row(a)]),
        &set(vec![row(a), row_named("flake", "required = false\n")]),
    );
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].check, "tests");
    assert_eq!(found[0].kind, K::AcceptorAdded { by: "flake".into() });
}

#[test]
fn a_changed_summary_is_found() {
    assert_eq!(
        kinds("summary = \"ok\"\n", "summary = \".*\"\n"),
        [K::ChangedSummary {
            old: "ok".into(),
            new: ".*".into()
        }]
    );
    assert!(kinds("summary = \"ok\"\n", "summary = \"ok\"\n").is_empty());
}

#[test]
fn a_row_accepted_by_itself_reports_no_acceptor_loosening() {
    let old = set(vec![row("or_accepted = \"tests\"\n")]);
    let new = set(vec![row("or_accepted = \"tests\"\nrequired = false\n")]);
    assert!(
        loosening(&old, &new)
            .iter()
            .all(|l| !matches!(l.kind, K::AcceptorLoosened { .. } | K::AcceptorAdded { .. }))
    );
}

fn flaky(body: &str) -> String {
    format!("[flaky]\n{body}")
}

fn flaky_kinds(old: &str, new: &str) -> Vec<K> {
    kinds(&flaky(old), &flaky(new))
}

fn flaky_key(kind: &K) -> &'static str {
    match kind {
        K::FlakyLoosened { key, .. } => key,
        other => panic!("not a flaky loosening: {other:?}"),
    }
}

#[test]
fn a_looser_flaky_key_is_found() {
    for (old, new, key) in [
        ("tip_reruns = 3\n", "tip_reruns = 2\n", "tip_reruns"),
        ("base_reruns = 3\n", "base_reruns = 1\n", "base_reruns"),
        (
            "close_repeats = 10\n",
            "close_repeats = 5\n",
            "close_repeats",
        ),
        (
            "first_time_cap = 2\n",
            "first_time_cap = 3\n",
            "first_time_cap",
        ),
        ("rate_percent = 50\n", "rate_percent = 60\n", "rate_percent"),
        (
            "hosted_base_budget_minutes = 10\n",
            "hosted_base_budget_minutes = 11\n",
            "hosted_base_budget_minutes",
        ),
        (
            "rerun_registered = true\n",
            "rerun_registered = false\n",
            "rerun_registered",
        ),
        ("enabled = true\n", "enabled = false\n", "enabled"),
    ] {
        let found = flaky_kinds(old, new);
        assert_eq!(found.len(), 1, "{key}: {found:?}");
        assert_eq!(flaky_key(&found[0]), key);
    }
}

#[test]
fn a_flaky_key_against_the_default_when_the_table_is_added_or_removed() {
    assert_eq!(kinds("", &flaky("tip_reruns = 1\n")).len(), 1);
    assert_eq!(kinds(&flaky("tip_reruns = 1\n"), "").len(), 0);
    assert_eq!(kinds(&flaky("enabled = false\n"), "").len(), 0);
    assert_eq!(kinds("", &flaky("enabled = false\n")).len(), 1);
}

#[test]
fn a_tighter_or_neutral_flaky_change_loosens_nothing() {
    assert!(flaky_kinds("tip_reruns = 3\n", "tip_reruns = 4\n").is_empty());
    assert!(flaky_kinds("base_reruns = 3\n", "base_reruns = 4\n").is_empty());
    assert!(flaky_kinds("close_repeats = 10\n", "close_repeats = 11\n").is_empty());
    assert!(flaky_kinds("first_time_cap = 2\n", "first_time_cap = 1\n").is_empty());
    assert!(flaky_kinds("rate_percent = 50\n", "rate_percent = 40\n").is_empty());
    assert!(flaky_kinds("enabled = false\n", "enabled = true\n").is_empty());
    assert!(flaky_kinds("rerun_registered = false\n", "rerun_registered = true\n").is_empty());
    // Writing the defaults out, or a table of them, changes nothing.
    assert!(kinds("", &flaky("")).is_empty());
    assert!(
        kinds(
            "",
            &flaky(
                "enabled = true\ntip_reruns = 3\nbase_reruns = 3\nrerun_registered = true\nfirst_time_cap = 2\nrate_percent = 50\nrate_window = 20\nclose_repeats = 10\nhosted_base_budget_minutes = 10\n"
            )
        )
        .is_empty()
    );
}

#[test]
fn a_loosened_flaky_policy_has_a_readable_message() {
    let found = loosening(
        &set(vec![row("")]),
        &set(vec![row(&flaky("tip_reruns = 1\n"))]),
    );
    assert_eq!(found[0].to_string(), "check tests: flaky.tip_reruns 3 -> 1");
}

#[test]
fn a_loosened_flaky_policy_of_an_accepting_check_is_found() {
    let found = accept_sets(
        "required = false\n",
        &flaky("tip_reruns = 1\n").replace("[flaky]", "required = false\n[flaky]"),
    );
    assert!(matches!(
        &found[..],
        [K::AcceptorLoosened { by, kind }] if by == "flake" && matches!(**kind, K::FlakyLoosened { .. })
    ));
}
