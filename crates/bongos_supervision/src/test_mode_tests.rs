//! The shipped test-mode rules through the real policy evaluator, their union with a project's
//! file, the registration behind `supervision.enabled`, and the plan of `workflow: run tests`.
//! No test starts a process or sleeps; each works in its own temporary directory.

use std::fs;

use bongos_unattended_model::policy::{Decision, Rules, ToolCall, decide};
use bongos_workflow::tool_policy::TestModeRules;
use bongos_workflow::workflow_tests::{Discovery, discover};
use gpui::{BorrowAppContext as _, TestAppContext};
use settings::SettingsStore;
use tempfile::TempDir;

use crate::test_mode::{
    RunTestsPlan, SHIPPED_TEST_MODE_RULES, register_test_mode_rules, test_mode_rule_text,
};

fn decision(text: &str, command: &str) -> Decision {
    let rules = TestModeRules::parse(text).expect("the rules parse");
    decide(&Rules::plain(&rules), &ToolCall::bash(command))
}

fn refused(text: &str, command: &str) -> bool {
    matches!(decision(text, command), Decision::Refuse { .. })
}

#[test]
fn the_shipped_rules_refuse_each_listed_command() {
    let text = test_mode_rule_text(None).unwrap();
    assert_eq!(text, SHIPPED_TEST_MODE_RULES);
    for command in [
        "git push",
        "git push origin main",
        "gh pr create --title x",
        "gh pr merge 5 --squash",
        "gh release create v1",
        "gh api repos/a/b/issues -X POST",
        "gh api repos/a/b --method DELETE",
        "gh api repos/a/b/issues -f title=x",
    ] {
        assert!(refused(&text, command), "{command} should be refused");
    }
}

#[test]
fn the_shipped_rules_allow_reads_and_ordinary_commands() {
    let text = test_mode_rule_text(None).unwrap();
    for command in [
        "gh api repos/a/b/issues",
        "gh api repos/a/b -X GET",
        "gh pr view 5",
        "git status",
        "git commit -m done",
        "cargo test",
    ] {
        assert_eq!(decision(&text, command), Decision::Allow, "{command}");
    }
}

#[test]
fn every_shipped_rule_has_an_id_and_the_test_mode_source() {
    let rules = TestModeRules::parse(SHIPPED_TEST_MODE_RULES).unwrap();
    assert_eq!(rules.len(), 5);
    for rule in rules {
        assert!(!rule.id.is_empty());
        assert_eq!(rule.source, TestModeRules::SOURCE);
    }
}

#[test]
fn a_project_file_adds_rules_to_the_shipped_ones() {
    let project = r#"
mode = "audit"

[[rules]]
id = "project-no-curl"
match = { command = ["curl"] }
action = "refuse"
message = "no network"
"#;
    let text = test_mode_rule_text(Some(project)).unwrap();
    assert!(refused(&text, "curl https://example.com"));
    assert!(refused(&text, "git push"));
    assert_eq!(decision(&text, "git status"), Decision::Allow);
    assert_eq!(TestModeRules::parse(&text).unwrap().len(), 6);
}

#[test]
fn a_project_rule_reusing_a_shipped_id_is_an_error() {
    let project = r#"
[[rules]]
id = "test-no-git-push"
match = { command = ["git"] }
action = "count"
"#;
    let error = test_mode_rule_text(Some(project)).unwrap_err();
    assert!(error.contains("test-no-git-push"), "{error}");
}

#[test]
fn a_project_file_that_does_not_parse_is_an_error() {
    assert!(test_mode_rule_text(Some("[[rules]\n")).is_err());
    assert!(test_mode_rule_text(Some("[[rules]]\nid = \"x\"\naction = \"nope\"\n")).is_err());
}

#[gpui::test]
fn registration_waits_for_supervision_to_be_enabled(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        crate::init(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.supervision.get_or_insert_default().enabled = Some(false);
            });
        });
        register_test_mode_rules(None, cx).unwrap();
        assert!(TestModeRules::rules(cx).is_empty());
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.supervision.get_or_insert_default().enabled = Some(true);
            });
        });
        register_test_mode_rules(None, cx).unwrap();
        assert_eq!(TestModeRules::rules(cx).len(), 5);
    });
}

fn definition_with(cases: &[(&str, bool)]) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    let tests = dir.path().join("tests");
    fs::create_dir(&tests).unwrap();
    for (name, live) in cases {
        let text = format!("live = {live}\n[expect]\nend = \"succeeded\"\n");
        fs::write(tests.join(format!("{name}.toml")), text).unwrap();
    }
    dir
}

#[test]
fn live_cases_ask_for_confirmation_with_their_count() {
    let dir = definition_with(&[("a", true), ("b", false), ("c", true)]);
    let plan = RunTestsPlan::new(discover(dir.path()));
    assert_eq!(plan.cases.len(), 3);
    assert_eq!(plan.live_count, 2);
    assert_eq!(
        plan.confirmation.as_deref(),
        Some("Run 2 live cases? They call real agents.")
    );
}

#[test]
fn no_live_case_means_no_confirmation() {
    let dir = definition_with(&[("a", false), ("b", false)]);
    let plan = RunTestsPlan::new(discover(dir.path()));
    assert_eq!(plan.cases.len(), 2);
    assert_eq!(plan.live_count, 0);
    assert_eq!(plan.confirmation, None);
}

#[test]
fn an_untested_workflow_has_an_empty_plan() {
    let dir = tempfile::tempdir().unwrap();
    let plan = RunTestsPlan::new(discover(dir.path()));
    assert!(plan.cases.is_empty());
    assert_eq!(plan.confirmation, None);
    assert_eq!(RunTestsPlan::new(Discovery::Untested), plan);
}
