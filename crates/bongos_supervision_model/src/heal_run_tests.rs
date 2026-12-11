//! The `heal-check` verdict and what raises the review one tier.

use crate::FileSet;
use crate::heal_run::*;
use crate::protected::ProtectedSection;

const WORKFLOW: &str = "workflows/build/workflow.toml";
const BEFORE: &str = "schema = 1\nname = \"build\"\n[nodes.work]\nkind = \"agent\"\nprompt = \"work.md\"\nmax_turns = 10\n";

fn trees(after_workflow: &str, extra: &[(&str, &str)]) -> (FileSet, FileSet) {
    let master = FileSet::new([
        (WORKFLOW, BEFORE),
        ("workflows/build/work.md", "Write the summary."),
    ]);
    let mut change = FileSet::new([
        (WORKFLOW, after_workflow),
        ("workflows/build/work.md", "Write the summary as `summary`."),
    ]);
    for (path, text) in extra {
        change.insert(*path, *text);
    }
    (master, change)
}

fn case(name: &str, verdict: CaseVerdict) -> CaseReport {
    CaseReport {
        name: name.into(),
        verdict,
        why: format!("{name} why"),
        refusals: vec!["merge".into()],
    }
}

fn check(
    master: &FileSet,
    change: &FileSet,
    validation: Vec<String>,
    tests: Option<TestsReport>,
) -> CheckOutput {
    let section = ProtectedSection::new(None).unwrap();
    evaluate(CheckInput {
        master,
        change,
        section: &section,
        validation,
        tests,
        raising: ReviewRaising::default(),
    })
}

#[test]
fn heal_check_passes_a_prompt_fix_with_passing_tests() {
    let (master, change) = trees(BEFORE, &[]);
    let output = check(
        &master,
        &change,
        Vec::new(),
        Some(TestsReport::Cases(vec![case(
            "greets",
            CaseVerdict::Passed,
        )])),
    );
    assert_eq!(output.verdict, CheckVerdict::Pass);
    assert!(!output.untested && !output.raise_review);
    assert_eq!(output.refusals, vec!["merge".to_string()]);
    assert_eq!(CheckOutput::from_result(&output.to_result()), Some(output));
}

#[test]
fn heal_check_reports_a_protected_key_before_validation_and_tests() {
    let raised = BEFORE.replace("max_turns = 10", "max_turns = 99");
    let (master, change) = trees(&raised, &[]);
    let output = check(
        &master,
        &change,
        vec!["invalid".into()],
        Some(TestsReport::Cases(vec![case(
            "greets",
            CaseVerdict::Failed,
        )])),
    );
    assert_eq!(output.verdict, CheckVerdict::Protected);
    assert!(
        output.problems[0].starts_with("touches the protected section: ")
            && output.problems[0].contains("max_turns"),
        "{:?}",
        output.problems
    );
}

#[test]
fn heal_check_fails_on_validation_or_a_failed_case() {
    let (master, change) = trees(BEFORE, &[]);
    let output = check(&master, &change, vec!["line 3: unknown node".into()], None);
    assert_eq!(output.verdict, CheckVerdict::Fail);
    assert_eq!(output.problems, vec!["line 3: unknown node".to_string()]);

    let output = check(
        &master,
        &change,
        Vec::new(),
        Some(TestsReport::Cases(vec![
            case("greets", CaseVerdict::Passed),
            case("retries", CaseVerdict::Failed),
        ])),
    );
    assert_eq!(output.verdict, CheckVerdict::Fail);
    assert_eq!(
        output.problems,
        vec!["test retries failed: retries why".to_string()]
    );
}

#[test]
fn heal_check_calls_a_workflow_with_no_verdict_untested_and_raises_its_review() {
    let (master, change) = trees(BEFORE, &[]);
    for tests in [
        TestsReport::Untested,
        TestsReport::Cases(vec![case("live", CaseVerdict::NoVerdict)]),
    ] {
        let output = check(&master, &change, Vec::new(), Some(tests));
        assert_eq!(output.verdict, CheckVerdict::Pass);
        assert!(output.untested && output.raise_review);
        assert_eq!(output.to_result()["untested"], "yes");
        assert_eq!(output.to_result()["review"], "raised");
    }
}

#[test]
fn heal_check_raises_the_review_for_routing_policy_declaration_and_shared_paths() {
    let shared = vec!["state/**".to_string()];
    let raising = ReviewRaising {
        routing_table: Some("routing/table.toml"),
        shared: &shared,
    };
    for path in [
        "routing/table.toml",
        "policy/test-mode.toml",
        "supervision/compatibility.toml",
        "state/queue.toml",
    ] {
        assert!(
            raises_review(&["workflows/build/work.md", path], false, raising),
            "{path}"
        );
    }
    assert!(!raises_review(&["workflows/build/work.md"], false, raising));
}

#[test]
fn a_recurring_landable_result_becomes_a_proposal() {
    assert!(matches!(
        HealEnding::Landable.for_recurrence(true),
        HealEnding::Proposal { .. }
    ));
    assert_eq!(
        HealEnding::Landable.for_recurrence(false),
        HealEnding::Landable
    );
    let escalated = HealEnding::Escalated { why: "x".into() };
    assert_eq!(escalated.clone().for_recurrence(true), escalated);
}
