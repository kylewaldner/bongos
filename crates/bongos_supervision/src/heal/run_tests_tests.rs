//! Tests of the app's runner of workflow tests ([`crate::heal::run_tests`]): the definition folder of a
//! file is found, a target reads its workflow's name and agent nodes with its folder as the
//! project layer, and the results read as one summary line, one line per case, and the heal
//! check's report (a skipped case and one with no verdict both count as no verdict).

use bongos_supervision_model::heal_run::{self, TestsReport};
use bongos_workflow::workflow_tests::{CaseOutcome, CaseVerdict};
use bongos_workflow_model::{LayerDirs, TestModeRefusal};

use crate::heal::run_tests::{
    CaseResult, TestsTarget, definition_dir_of, report_text, summary_line, tests_report,
};

const DEFINITION: &str = r#"
schema = 1
name = "review loop"
start = "build"

[nodes.build]
kind = "agent"
prompt = "work.md"
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

fn outcome(verdict: CaseVerdict, why: &str, refused: &[&str]) -> CaseOutcome {
    CaseOutcome {
        verdict,
        passed: verdict == CaseVerdict::Passed,
        why: why.to_string(),
        refusals: refused
            .iter()
            .map(|what| TestModeRefusal {
                key: bongos_workflow_model::NodeKey::new("merge", 1),
                what: (*what).to_string(),
                detail: String::new(),
            })
            .collect(),
        cost: 0.0,
        run: None,
    }
}

fn results() -> Vec<CaseResult> {
    vec![
        CaseResult {
            name: "broken".to_string(),
            outcome: Err("missing field `expect`".to_string()),
        },
        CaseResult {
            name: "live".to_string(),
            outcome: Ok(outcome(
                CaseVerdict::Skipped,
                "a live case is not run for a heal",
                &[],
            )),
        },
        CaseResult {
            name: "ships".to_string(),
            outcome: Ok(outcome(CaseVerdict::Passed, "", &["merge"])),
        },
    ]
}

#[test]
fn a_file_finds_its_definition_folder_and_the_target_reads_it() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("workflows").join("review-loop");
    std::fs::create_dir_all(dir.join("tests")).unwrap();
    std::fs::write(dir.join("workflow.toml"), DEFINITION).unwrap();
    std::fs::write(dir.join("tests").join("ships.toml"), "").unwrap();
    assert_eq!(
        definition_dir_of(&dir.join("tests").join("ships.toml")),
        Some(dir.clone())
    );
    assert_eq!(definition_dir_of(&dir), Some(dir.clone()));
    assert_eq!(definition_dir_of(temp.path()), None);

    let base = LayerDirs {
        shipped: Some(temp.path().join("shipped")),
        profile: Some(temp.path().join("profile")),
        project: Some(temp.path().join("elsewhere")),
    };
    let target = TestsTarget::read(&dir, "p1".to_string(), None, &base).unwrap();
    assert_eq!(target.workflow, "review loop");
    assert_eq!(target.agent_nodes, vec!["build".to_string()]);
    assert_eq!(target.dirs.project, Some(temp.path().join("workflows")));
    assert_eq!(target.dirs.shipped, base.shipped);
    assert_eq!(target.dirs.profile, base.profile);
    assert!(TestsTarget::read(temp.path(), "p1".to_string(), None, &base).is_err());
}

#[test]
fn results_read_as_a_summary_a_line_per_case_and_a_heal_report() {
    let results = results();
    assert_eq!(
        summary_line("review loop", Some(&results)),
        "workflow review loop: 1 passed, 1 failed, 1 skipped, 0 with no verdict"
    );
    assert_eq!(
        report_text("review loop", Some(&results)),
        "workflow review loop: 1 passed, 1 failed, 1 skipped, 0 with no verdict\n\
         \x20 broken: failed (the case does not parse: missing field `expect`)\n\
         \x20 live: skipped (a live case is not run for a heal)\n\
         \x20 ships: passed; refused: merge\n"
    );
    assert_eq!(
        report_text("review loop", None),
        "workflow review loop is untested: it has no tests folder\n"
    );

    assert_eq!(tests_report(None), TestsReport::Untested);
    let TestsReport::Cases(cases) = tests_report(Some(&results)) else {
        panic!("the workflow has cases");
    };
    let verdicts: Vec<_> = cases.iter().map(|case| case.verdict.clone()).collect();
    assert_eq!(
        verdicts,
        vec![
            heal_run::CaseVerdict::Failed,
            heal_run::CaseVerdict::NoVerdict,
            heal_run::CaseVerdict::Passed,
        ]
    );
    assert_eq!(cases[2].refusals, vec!["merge".to_string()]);
    // Only the passed case gave a verdict that counts: the heal is not untested.
    assert!(!TestsReport::Cases(cases).untested());
}
