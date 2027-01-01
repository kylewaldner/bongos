use std::path::Path;
use std::sync::Arc;

use bongos_project_repo::{FolderValidator, LandingResult};
use gpui::TestAppContext;
use tempfile::TempDir;

use crate::definitions::{CHECKS_VALID, ChecksValid, folder_diagnostics};
use crate::test_support::{
    definition_toml, fixture_project, land, main_commit, new_copy, person, refusals,
    write_definition,
};

/// A named set with one good check and one with both `run` and `command`, the bad one on line 6.
const BAD_SET: &str = "[[check]]\nname = \"good\"\ncommand = [\"make\", \"test\"]\n\n\
                       [[check]]\nname = \"both\"\nrun = \"checks/a\"\ncommand = [\"b\"]\n";

/// The problems of one file of the `checks` folder, as the folder's diagnostics print them.
fn validate_folder(path: &Path, text: &str) -> Vec<bongos_project_repo_model::Problem> {
    folder_diagnostics(path, text)
        .iter()
        .map(bongos_project_repo_model::Diagnostic::to_problem)
        .collect()
}

const GOOD_SET: &str = "[[check]]\nname = \"tests\"\ncommand = [\"make\", \"test\"]\n";

/// The task `l1` with an own table of checks, the second of which has both `run` and `command`.
fn task_with(checks: &str) -> String {
    definition_toml("l1", "Backfill", checks)
}

const BAD_TASK_CHECKS: &str = "\n[[checks.check]]\nname = \"tests\"\ncommand = [\"make\"]\n\n\
                               [[checks.check]]\nname = \"both\"\nrun = \"checks/a\"\n\
                               command = [\"b\"]\n";

#[test]
fn checks_the_folder_validator_names_the_file_and_line_of_a_bad_set() {
    let problems = validate_folder(Path::new("checks/sets/rust.toml"), BAD_SET);
    assert_eq!(problems.len(), 1, "{problems:?}");
    let shown = problems[0].to_string();
    assert!(shown.starts_with("checks/sets/rust.toml: line "), "{shown}");
    assert!(shown.contains("check both"), "{shown}");
    assert!(shown.contains("both run and command"), "{shown}");
    // The bad check starts at its `[[check]]` header, the fifth line of the set.
    assert_eq!(
        problems[0].reason,
        "line 5, check both: both run and command are given; give exactly one"
    );
}

#[test]
fn the_folder_diagnostics_print_the_text_the_problems_always_had() {
    use bongos_checks_model::{Finding, Severity};

    let found = crate::definitions::folder_diagnostics(Path::new("checks/sets/rust.toml"), BAD_SET);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].to_problem().path, "checks/sets/rust.toml");
    assert_eq!(
        found[0].to_problem().reason,
        "line 5, check both: both run and command are given; give exactly one"
    );
    let finding = |line, check: Option<&str>| Finding {
        severity: Severity::Error,
        file: "checks/sets/x.toml".to_string(),
        line,
        check: check.map(str::to_string),
        message: "m".to_string(),
    };
    let reason = |line, check| {
        crate::definitions::diagnostic(&finding(line, check))
            .to_problem()
            .reason
    };
    assert_eq!(reason(Some(3), None), "line 3: m");
    assert_eq!(reason(Some(3), Some("c")), "line 3, check c: m");
    assert_eq!(reason(None, None), "line unknown: m");
    assert_eq!(reason(None, Some("c")), "line unknown, check c: m");
    let spanned = crate::definitions::diagnostic(&finding(Some(3), None));
    assert_eq!(spanned.span.map(|span| span.line), Some(3));
}

#[test]
fn checks_the_folder_validator_accepts_a_good_set_and_ignores_other_files() {
    assert_eq!(
        validate_folder(Path::new("checks/sets/rust.toml"), GOOD_SET),
        vec![]
    );
    // Scripts and files outside `checks/sets/` are not the validator's to judge.
    assert_eq!(
        validate_folder(Path::new("checks/run-tests"), "#!/bin/sh\nexit 0\n"),
        vec![]
    );
    assert_eq!(
        validate_folder(Path::new("checks/notes.toml"), "not toml ["),
        vec![]
    );
    assert_eq!(
        validate_folder(Path::new("tasks/sets/x.toml"), "not toml ["),
        vec![]
    );
}

#[test]
fn checks_the_folder_validator_reports_a_set_that_is_not_toml_with_its_line() {
    let problems = validate_folder(Path::new("checks/sets/rust.toml"), "[[check]]\nname = \n");
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert_eq!(problems[0].path, "checks/sets/rust.toml");
    assert!(problems[0].reason.starts_with("line 2"), "{problems:?}");
}

#[test]
fn checks_a_set_with_only_a_warning_is_accepted() {
    // A closing check is fine in a set (it applies where a group uses it).
    let set = "[[closing]]\nname = \"final\"\ncommand = [\"make\", \"all\"]\n";
    assert_eq!(
        validate_folder(Path::new("checks/sets/close.toml"), set),
        vec![]
    );
}

fn registered_repo(root: &TempDir) -> bongos_project_repo::ProjectRepo {
    let repo = fixture_project(root);
    repo.add_landing_check(Arc::new(ChecksValid));
    repo.add_definition_rules(|rules| {
        rules.add_folder_validator(
            crate::CHECKS_FOLDER,
            FolderValidator::new(
                std::any::type_name_of_val(&folder_diagnostics),
                |path, text, _| folder_diagnostics(path, text),
            ),
        );
    });
    repo
}

#[test]
fn an_invalid_task_check_set_is_refused_at_landing_with_file_and_line() {
    let root = TempDir::new().unwrap();
    let repo = registered_repo(&root);
    let author = person();
    let copy = new_copy(&repo, "amber-otter-0001", &author);
    // The script the bad check names exists, so `both run and command` is the only fault.
    write_definition(&copy, "checks/a", "#!/bin/sh\nexit 0\n");
    write_definition(
        &copy,
        "tasks/backfill/task.toml",
        &task_with(BAD_TASK_CHECKS),
    );
    let old = main_commit(&repo);

    let reasons = refusals(land(&repo, &copy, &author));
    let text = task_with(BAD_TASK_CHECKS);
    // The bad check starts at its own `[[checks.check]]` header, the second one in the file.
    let expected_line = text
        .lines()
        .enumerate()
        .filter(|(_, line)| line.contains("[[checks.check]]"))
        .map(|(index, _)| index + 1)
        .nth(1)
        .unwrap();
    let reason = reasons
        .iter()
        .find(|reason| reason.starts_with(&format!("{CHECKS_VALID}:")))
        .unwrap_or_else(|| panic!("checks-valid refused nothing: {reasons:?}"));
    assert_eq!(
        reason,
        &format!(
            "{CHECKS_VALID}: tasks/backfill/task.toml, line {expected_line}, check both: \
             both run and command are given; give exactly one"
        )
    );
    assert_eq!(main_commit(&repo), old, "nothing landed");
}

#[test]
fn a_task_check_set_that_uses_a_missing_set_or_script_is_refused() {
    let root = TempDir::new().unwrap();
    let repo = registered_repo(&root);
    let author = person();
    let copy = new_copy(&repo, "amber-otter-0001", &author);
    write_definition(
        &copy,
        "tasks/backfill/task.toml",
        &task_with(
            "\n[checks]\nuse = [\"nope\"]\n\n[[checks.check]]\nname = \"gone\"\n\
             run = \"checks/missing.sh\"\n",
        ),
    );
    let reasons = refusals(land(&repo, &copy, &author));
    let reason = reasons.join("\n");
    assert!(
        reason.contains("the set nope, which does not exist"),
        "{reason}"
    );
    assert!(reason.contains("tasks/backfill/task.toml"), "{reason}");
    assert!(reason.contains("check gone"), "{reason}");
}

#[test]
fn a_valid_task_check_set_lands_and_a_change_without_task_changes_is_not_checked() {
    let root = TempDir::new().unwrap();
    let repo = registered_repo(&root);
    let author = person();
    let copy = new_copy(&repo, "amber-otter-0001", &author);
    write_definition(&copy, "checks/sets/rust.toml", GOOD_SET);
    write_definition(
        &copy,
        "tasks/backfill/task.toml",
        &task_with(
            "\n[checks]\nuse = [\"rust\"]\n\n[[checks.check]]\nname = \"lint\"\ncommand = [\"make\", \"lint\"]\n",
        ),
    );
    let landed = land(&repo, &copy, &author);
    assert!(matches!(landed, LandingResult::Landed { .. }), "{landed:?}");

    // A task already on master with a bad set, left untouched by the next change, is not judged.
    let second = new_copy(&repo, "bold-crane-0002", &author);
    write_definition(&second, "documents/note.md", "a note\n");
    let landed = land(&repo, &second, &author);
    assert!(matches!(landed, LandingResult::Landed { .. }), "{landed:?}");
}

#[test]
fn checks_an_invalid_named_set_is_refused_at_landing_with_file_and_line() {
    let root = TempDir::new().unwrap();
    let repo = registered_repo(&root);
    let author = person();
    let copy = new_copy(&repo, "amber-otter-0001", &author);
    write_definition(&copy, "checks/sets/rust.toml", BAD_SET);
    let old = main_commit(&repo);
    let reasons = refusals(land(&repo, &copy, &author));
    let reason = reasons.join("\n");
    assert!(reason.contains("checks/sets/rust.toml"), "{reason}");
    assert!(reason.contains("line "), "{reason}");
    assert!(reason.contains("both run and command"), "{reason}");
    assert_eq!(main_commit(&repo), old);
}

#[gpui::test]
fn init_registers_the_folder_and_the_landing_check(cx: &mut TestAppContext) {
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    cx.update(|cx| {
        crate::definitions::register(cx);
        repo.use_registered_checks(cx);
    });
    let author = person();
    let copy = new_copy(&repo, "amber-otter-0001", &author);
    write_definition(&copy, "checks/a", "#!/bin/sh\nexit 0\n");
    write_definition(&copy, "checks/sets/rust.toml", BAD_SET);
    let reasons = refusals(land(&repo, &copy, &author)).join("\n");
    assert!(reasons.contains("checks/sets/rust.toml"), "{reasons}");

    // With the set fixed, the landing check judges the task's own checks.
    write_definition(&copy, "checks/sets/rust.toml", GOOD_SET);
    write_definition(
        &copy,
        "tasks/backfill/task.toml",
        &task_with(BAD_TASK_CHECKS),
    );
    let reasons = refusals(land(&repo, &copy, &author)).join("\n");
    assert!(
        reasons.contains("tasks/backfill/task.toml, line "),
        "{reasons}"
    );
}

#[test]
fn the_rule_set_judges_the_task_check_sets_of_a_tree_as_checks_valid_does() {
    use std::collections::BTreeSet;

    use bongos_project_repo::{DefinitionRuleSet, OwnedTreeFiles, outcome_diagnostics};

    use crate::definitions::{check_task_sets, contribute};
    use crate::test_support::PROJECT_TOML;

    let files = OwnedTreeFiles::from_files(
        [
            ("project.toml", PROJECT_TOML.to_string()),
            ("task.toml", definition_toml("g1", "Invoicing", "")),
            ("checks/a", "#!/bin/sh\nexit 0\n".to_string()),
            ("tasks/backfill/task.toml", task_with(BAD_TASK_CHECKS)),
        ]
        .map(|(path, text)| (path.to_string(), text.into_bytes())),
    );
    let mut set = DefinitionRuleSet::default();
    contribute(&mut set, &bongos_project_repo::RuleContext::default());
    let found = set.tree_diagnostics(&files.view());

    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].rule, CHECKS_VALID);
    assert!(
        found[0].message.contains("both run and command are given"),
        "{found:?}"
    );
    assert!(found[0].machine.is_none());
    let landing = check_task_sets(&files.view(), Some(&BTreeSet::from(["l1".to_string()])));
    assert_eq!(outcome_diagnostics(CHECKS_VALID, &landing), found);

    let broken = OwnedTreeFiles::from_files([("task.toml".to_string(), b"= not toml".to_vec())]);
    assert!(set.tree_diagnostics(&broken.view()).is_empty());
}

fn finding(line: Option<usize>, check: Option<&str>) -> bongos_checks_model::Finding {
    bongos_checks_model::Finding {
        severity: bongos_checks_model::Severity::Error,
        file: "tasks/a/task.toml".to_string(),
        line,
        check: check.map(str::to_string),
        message: "bad".to_string(),
    }
}

/// What the tree rule prints for one finding: file, line and message.
fn tree_text(finding: bongos_checks_model::Finding) -> (String, Option<u32>, String) {
    let found = crate::definitions::checks_valid_diagnostics(&[finding]);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].rule, CHECKS_VALID);
    (
        found[0].file.clone(),
        found[0].span.map(|span| span.line),
        found[0].message.clone(),
    )
}

#[test]
fn the_tree_rule_prints_a_line_only_finding_with_the_file_clean_and_the_line_as_span() {
    assert_eq!(
        tree_text(finding(Some(3), None)),
        ("tasks/a/task.toml".to_string(), Some(3), "bad".to_string())
    );
}

#[test]
fn the_tree_rule_keeps_the_text_of_findings_with_a_check_name_or_no_line() {
    assert_eq!(
        tree_text(finding(Some(3), Some("tests"))),
        (
            "tasks/a/task.toml, line 3, check tests".to_string(),
            None,
            "bad".to_string()
        )
    );
    assert_eq!(
        tree_text(finding(None, None)),
        (
            "tasks/a/task.toml, line unknown".to_string(),
            None,
            "bad".to_string()
        )
    );
}
