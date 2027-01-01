//! Tests of the `lanes` definition folder and the prompt check of workflow validation.

use std::fs;
use std::path::Path;

use bongos_workflow::definitions::validate_definitions_in;
use bongos_workflow_model::{LayerDirs, Severity};
use tempfile::TempDir;

use crate::definitions::{lanes_diagnostics, prompt_lane_diagnostics};

const TABLE: &str = r#"schema = 1

[[kind]]
name = "build"
count = 2
rules = ["implement"]

[rules.implement]
workflow = "implement step"

[[pin]]
task = "0193"
kind = "build"
"#;

/// The problems of one file of the `lanes` folder, as its findings print them.
fn validate_folder(path: &Path, text: &str) -> Vec<bongos_project_repo_model::Problem> {
    lanes_diagnostics(path, text, &[])
        .iter()
        .map(bongos_project_repo_model::Diagnostic::to_problem)
        .collect()
}

fn reasons(path: &str, text: &str) -> Vec<String> {
    validate_folder(Path::new(path), text)
        .into_iter()
        .map(|problem| {
            assert_eq!(problem.path, path);
            problem.reason
        })
        .collect()
}

#[test]
fn lanes_a_valid_table_lands_with_its_workflows_and_tasks_taken_as_known() {
    assert_eq!(reasons("lanes/lanes.toml", TABLE), Vec::<String>::new());
}

#[test]
fn lanes_an_invalid_table_is_refused_by_line() {
    // A kind lists a rule nobody declared, on line 6.
    let undeclared = TABLE.replace(
        "rules = [\"implement\"]",
        "rules = [\"implement\", \"ship\"]",
    );
    let found = reasons("lanes/lanes.toml", &undeclared);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found[0].starts_with("line 6: ") && found[0].contains("\"ship\""),
        "{found:?}"
    );

    // An unknown key is named on its own line.
    let unknown = TABLE.replace("count = 2\n", "count = 2\nspeed = 3\n");
    let found = reasons("lanes/lanes.toml", &unknown);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found[0].starts_with("line 6: ") && found[0].contains("speed"),
        "{found:?}"
    );

    // A table that does not parse names the line of the syntax error.
    let broken = TABLE.replace("count = 2", "count = = 2");
    let found = reasons("lanes/lanes.toml", &broken);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].starts_with("line 5: "), "{found:?}");
}

#[test]
fn lanes_other_files_of_the_folder_are_not_judged() {
    assert!(reasons("lanes/scripts/stale", "count = = 2").is_empty());
    assert!(reasons("lanes/nested/lanes.toml", "count = = 2").is_empty());
}

const WORKFLOW: &str = r#"schema = 1
name = "implement step"
start = "implement"

[nodes.implement]
kind = "agent"
prompt = "implement.md"
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

/// A project's definitions in `root`: the lane table, and the workflow `implement` whose prompt
/// is `prompt`.
fn definitions(root: &TempDir, prompt: &str) -> std::path::PathBuf {
    let definitions = root.path().join("definitions");
    let lanes = definitions.join("lanes");
    fs::create_dir_all(&lanes).unwrap();
    fs::write(lanes.join("lanes.toml"), TABLE).unwrap();
    let workflow = definitions.join("workflows").join("implement");
    fs::create_dir_all(&workflow).unwrap();
    fs::write(workflow.join("workflow.toml"), WORKFLOW).unwrap();
    fs::write(workflow.join("implement.md"), prompt).unwrap();
    definitions
}

/// The hook as `workflow: validate` runs it over the definitions at `dir`'s grandparent.
fn hook_on_disk(
    definition: &bongos_workflow_model::Definition,
    dir: &Path,
) -> Vec<bongos_workflow_model::Diagnostic> {
    bongos_workflow::run_hooks_on_disk(
        &[bongos_workflow::NamedHook::from_fn(prompt_lane_diagnostics)],
        definition,
        dir,
    )
}

/// A rule set holding what lanes contribute.
fn rules() -> bongos_project_repo::DefinitionRuleSet {
    let mut set = bongos_project_repo::DefinitionRuleSet::default();
    crate::definitions::contribute(
        &mut set,
        &bongos_project_repo::RuleContext::new(bongos_project_repo::CheckSettings::empty()),
    );
    set
}

#[test]
fn lanes_a_prompt_naming_a_lane_instance_is_refused_by_line() {
    let root = TempDir::new().unwrap();
    let definitions = definitions(
        &root,
        "Implement the step.\nWhen done, hand over to build-2.\nName the kind: build.\n",
    );
    let dir = definitions.join("workflows").join("implement");
    let definition = bongos_workflow_model::parse(WORKFLOW).unwrap();
    let found = hook_on_disk(&definition, &dir);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].severity, Severity::Error);
    assert_eq!(found[0].node.as_deref(), Some("implement"));
    assert_eq!(found[0].line, 7, "the node's prompt line");
    assert!(
        found[0]
            .message
            .contains("prompt implement.md line 2 names lane build-2"),
        "{found:?}"
    );

    // Through the workflow validation entry point, once the hook is in the rule set.
    let layers = LayerDirs {
        project: Some(definitions.join("workflows")),
        ..LayerDirs::default()
    };
    let report = validate_definitions_in(
        &layers,
        None,
        &bongos_workflow_model::ValidationContext::default(),
        &rules(),
    )
    .unwrap();
    let errors: Vec<_> = report.definitions[0]
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.message.contains("names lane"))
        .collect();
    assert_eq!(errors.len(), 1, "{:?}", report.definitions[0].diagnostics);
    assert_eq!(errors[0].severity, Severity::Error);
}

#[test]
fn lanes_a_landing_whose_prompt_names_a_lane_instance_is_refused_by_line() {
    let root = TempDir::new().unwrap();
    let definitions = definitions(&root, "Read the plan.\nAsk build-2 for help.\n");
    // Check 5 (`workflow-valid`) over the change's workflows folder, as a landing runs it.
    let refusals = bongos_workflow::landing::problems(
        &definitions.join("workflows"),
        &["implement".to_string()],
        &[bongos_workflow::NamedHook::from_fn(prompt_lane_diagnostics)],
        None,
    );
    assert_eq!(
        refusals,
        [
            "workflow implement step: node implement, line 7: prompt implement.md line 2 names lane \
          build-2; name the kind"
        ],
    );
}

#[test]
fn lanes_a_landing_with_an_invalid_lane_table_is_refused_by_file_and_line() {
    // Check 1 shows each problem of a registered folder as `<file>: <reason>`.
    let undeclared = TABLE.replace("rules = [\"implement\"]", "rules = [\"ship\"]");
    let problems = validate_folder(Path::new("lanes/lanes.toml"), &undeclared);
    assert_eq!(problems.len(), 1, "{problems:?}");
    let shown = problems[0].to_string();
    assert!(shown.starts_with("lanes/lanes.toml: line 6: "), "{shown}");
}

#[test]
fn lanes_a_workflow_no_dispatch_rule_names_is_not_checked() {
    let root = TempDir::new().unwrap();
    let definitions = definitions(&root, "Hand over to build-2.\n");
    let dir = definitions.join("workflows").join("implement");
    let other = WORKFLOW.replace("name = \"implement step\"", "name = \"tidy\"");
    let definition = bongos_workflow_model::parse(&other).unwrap();
    assert!(hook_on_disk(&definition, &dir).is_empty());
}

#[test]
fn lanes_a_script_naming_a_lane_instance_is_refused_by_line() {
    let root = TempDir::new().unwrap();
    let definitions = definitions(&root, "Implement it.\n");
    let dir = definitions.join("workflows").join("implement");
    fs::write(dir.join("gather.py"), "import os\n\nprint('build-1')\n").unwrap();
    let workflow = WORKFLOW.replace(
        "[ends.done]",
        "[nodes.gather]\nkind = \"program\"\nscript = \"gather.py\"\nroutes = [{ to = \"done\" }]\n\n[ends.done]",
    );
    let definition = bongos_workflow_model::parse(&workflow).unwrap();
    let found = hook_on_disk(&definition, &dir);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].node.as_deref(), Some("gather"));
    assert!(
        found[0]
            .message
            .contains("prompt gather.py line 3 names lane build-1"),
        "{found:?}"
    );
}

#[test]
fn lanes_a_prompt_naming_only_kinds_or_no_table_passes() {
    let root = TempDir::new().unwrap();
    let definitions = definitions(&root, "Hand over to a build lane, never rebuild-2.\n");
    let dir = definitions.join("workflows").join("implement");
    let definition = bongos_workflow_model::parse(WORKFLOW).unwrap();
    assert!(hook_on_disk(&definition, &dir).is_empty());

    // Without a lane table nothing is checked.
    fs::write(dir.join("implement.md"), "Hand over to build-2.\n").unwrap();
    fs::remove_file(definitions.join("lanes").join("lanes.toml")).unwrap();
    assert!(hook_on_disk(&definition, &dir).is_empty());
}

#[test]
fn lanes_validate_prints_the_hosted_count_warning_and_still_succeeds() {
    let root = TempDir::new().unwrap();
    let definitions = definitions(&root, "Implement the step.\n");
    let hosted = TABLE.replace(
        "[[pin]]",
        "[[kind]]\nname = \"ci\"\nrunner = \"gh\"\ncount = 3\n\n[[pin]]",
    );
    fs::write(definitions.join("lanes").join("lanes.toml"), hosted).unwrap();
    let dir = definitions.join("workflows").join("implement");
    let definition = bongos_workflow_model::parse(WORKFLOW).unwrap();
    let found = hook_on_disk(&definition, &dir);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].severity, Severity::Warning);
    assert!(!found[0].is_error());
    assert!(found[0].message.contains("count"), "{found:?}");

    let layers = LayerDirs {
        project: Some(definitions.join("workflows")),
        ..LayerDirs::default()
    };
    let report = validate_definitions_in(
        &layers,
        None,
        &bongos_workflow_model::ValidationContext::default(),
        &rules(),
    )
    .unwrap();
    assert!(
        report.definitions[0]
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.severity == Severity::Warning
                && diagnostic.message.contains("hosted kind")),
        "{:?}",
        report.definitions[0].diagnostics
    );
    assert_eq!(
        report.error_count(),
        0,
        "a warning does not fail validation"
    );
}

#[test]
fn github_settings_are_validated_by_line_and_other_files_are_not_judged() {
    use crate::definitions::validate_github_folder;
    assert!(validate_github_folder(Path::new("github/github.toml"), "schema = 1\n").is_empty());
    let problems = validate_github_folder(
        Path::new("github/github.toml"),
        "schema = 1\nnot_a_key = true\n",
    );
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert_eq!(problems[0].path, "github/github.toml");
    assert!(problems[0].reason.starts_with("line 2: "), "{problems:?}");
    assert!(validate_github_folder(Path::new("github/notes.md"), "not = [toml").is_empty());
}

const PULLS_KIND: &str =
    "schema = 1\n\n[[kind]]\nname = \"build\"\npulls = [{ queue = \"fixes\" }]\n";

/// The problems the `lanes` folder validators of `set` find in `text` at `lanes/lanes.toml`.
fn lane_table_problems(set: &bongos_project_repo::DefinitionRuleSet, text: &str) -> Vec<String> {
    let path = Path::new("lanes/lanes.toml");
    set.folders()
        .iter()
        .filter(|(name, _)| name == "lanes")
        .flat_map(|(_, validator)| (validator.validate)(path, text, set))
        .map(|diagnostic| diagnostic.to_problem().to_string())
        .collect()
}

#[test]
fn registering_a_lane_table_field_twice_keeps_it_once() {
    let mut set = rules();
    assert!(set.accepted_keys("lanes/lanes.toml").is_empty());
    set.extends("lanes/lanes.toml", &["kind.pulls"]);
    set.extends("lanes/lanes.toml", &["kind.binding.pools"]);
    set.extends("lanes/lanes.toml", &["kind.pulls"]);
    assert_eq!(
        set.accepted_keys("lanes/lanes.toml"),
        ["kind.pulls", "kind.binding.pools"]
    );
}

/// Rules installed as an app installs them: what lanes contribute, then `others`.
fn installed(others: &[bongos_project_repo::Contributor]) -> bongos_project_repo::InstalledRules {
    let mut rules =
        bongos_project_repo::InstalledRules::new(bongos_project_repo::CheckSettings::empty());
    rules.install(crate::definitions::RULES);
    for contributor in others {
        rules.install(*contributor);
    }
    rules
}

fn contribute_pulls(
    set: &mut bongos_project_repo::DefinitionRuleSet,
    _: &bongos_project_repo::RuleContext,
) {
    set.extends("lanes/lanes.toml", &["kind.pulls", "kind.binding.pools"]);
}

fn contribute_pools_only(
    set: &mut bongos_project_repo::DefinitionRuleSet,
    _: &bongos_project_repo::RuleContext,
) {
    set.extends("lanes/lanes.toml", &["kind.binding.pools"]);
}

fn contribute_hooks(
    set: &mut bongos_project_repo::DefinitionRuleSet,
    _: &bongos_project_repo::RuleContext,
) {
    set.extends("lanes/lanes.toml", &["kind.binding.hooks"]);
}

/// A contributor that declares `kind.pulls` (and `kind.binding.pools`).
const PULLS: bongos_project_repo::Contributor = bongos_project_repo::Contributor {
    name: "lane-fields",
    contribute: contribute_pulls,
};

/// The same contributor, no longer declaring `kind.pulls`.
const POOLS_ONLY: bongos_project_repo::Contributor = bongos_project_repo::Contributor {
    name: "lane-fields",
    contribute: contribute_pools_only,
};

/// Another contributor, declaring `kind.binding.hooks`.
const HOOKS: bongos_project_repo::Contributor = bongos_project_repo::Contributor {
    name: "lane-hooks",
    contribute: contribute_hooks,
};

#[test]
fn unregistering_a_lane_table_field_refuses_it_again() {
    let mut rules = installed(&[]);
    assert!(!lane_table_problems(&rules.set(), PULLS_KIND).is_empty());
    rules.install(PULLS);
    assert!(lane_table_problems(&rules.set(), PULLS_KIND).is_empty());
    // The contributor installed again without the field, in its own place, refuses it again.
    rules.install(POOLS_ONLY);
    assert_eq!(
        rules.contributor_names().collect::<Vec<_>>(),
        [crate::definitions::RULES.name, "lane-fields"]
    );
    assert_eq!(
        rules.set().accepted_keys("lanes/lanes.toml"),
        ["kind.binding.pools"]
    );
    assert!(!lane_table_problems(&rules.set(), PULLS_KIND).is_empty());
    assert!(rules.set().accepted_keys("lanes/missing.toml").is_empty());
    // A rebuild over new settings runs the installed contributors again: still refused.
    rules.rebuild_with(Ok(bongos_project_repo::CheckSettings::shipped()));
    assert!(!lane_table_problems(&rules.set(), PULLS_KIND).is_empty());
}

#[test]
fn two_apps_do_not_share_lane_table_fields() {
    let mut first = installed(&[]);
    let mut second = installed(&[]);
    first.install(PULLS);
    assert!(lane_table_problems(&first.set(), PULLS_KIND).is_empty());
    assert!(second.set().accepted_keys("lanes/lanes.toml").is_empty());
    assert!(!lane_table_problems(&second.set(), PULLS_KIND).is_empty());
    second.install(HOOKS);
    assert_eq!(
        first.set().accepted_keys("lanes/lanes.toml"),
        ["kind.pulls", "kind.binding.pools"]
    );
    assert_eq!(
        second.set().accepted_keys("lanes/lanes.toml"),
        ["kind.binding.hooks"]
    );
    assert!(lane_table_problems(&first.set(), PULLS_KIND).is_empty());
    assert!(!lane_table_problems(&second.set(), PULLS_KIND).is_empty());
}

const GITHUB_FIXTURES: [&str; 4] = [
    "schema = 1\n",
    "schema = 1\nnot_a_key = true\n",
    "schema = 1\nnot_a_key = true\nother_key = 2\n",
    "schema = = 1\n",
];

#[test]
fn the_hosted_duplicate_gives_the_texts_of_the_hosted_validator() {
    use crate::definitions::hosted_diagnostics;
    let path = Path::new("github/github.toml");
    for text in GITHUB_FIXTURES {
        let wrapped: Vec<_> = hosted_diagnostics(path, text)
            .iter()
            .map(|diagnostic| diagnostic.to_problem())
            .collect();
        assert_eq!(
            wrapped,
            crate::github_host::validate_hosted_folder(path, text)
        );
    }
    let other = Path::new("github/notes.md");
    assert!(hosted_diagnostics(other, "x = [").is_empty());
}

#[test]
fn the_github_diagnostics_give_the_texts_of_the_github_problems() {
    use crate::definitions::{github_diagnostics, validate_github_folder};
    let path = Path::new("github/github.toml");
    for text in GITHUB_FIXTURES {
        let found = github_diagnostics(path, text);
        let parsed = bongos_hosted_model::HostedSettings::parse(text)
            .err()
            .unwrap_or_default();
        assert_eq!(found.len(), parsed.len());
        for (diagnostic, old) in found.iter().zip(&parsed) {
            assert_eq!(diagnostic.file, "github/github.toml");
            assert_eq!(
                diagnostic.span.map(|span| span.line as usize),
                Some(old.line)
            );
            assert_eq!(diagnostic.to_problem().reason, old.to_string());
        }
        let problems: Vec<_> = found.iter().map(|d| d.to_problem()).collect();
        assert_eq!(problems, validate_github_folder(path, text));
    }
}

#[test]
fn the_lanes_diagnostics_carry_the_line_as_the_span() {
    let path = Path::new("lanes/lanes.toml");
    let broken = TABLE.replace("count = 2", "count = = 2");
    let found = lanes_diagnostics(path, &broken, &[]);
    assert_eq!(found[0].span.map(|span| span.line), Some(5));
    assert!(!found[0].message.starts_with("line "));
}

#[test]
fn the_github_folder_keeps_both_hosted_validators_in_check_one() {
    let set = rules();
    let path = Path::new("github/github.toml");
    let shown: Vec<String> = set
        .folders()
        .iter()
        .filter(|(name, _)| name == "github")
        .flat_map(|(_, validator)| {
            (validator.validate)(path, "schema = 1\nnot_a_key = true\n", &set)
        })
        .map(|diagnostic| diagnostic.to_problem().to_string())
        .collect();
    assert_eq!(shown.len(), 2, "{shown:?}");
    assert!(
        shown
            .iter()
            .all(|line| line.starts_with("github/github.toml: line 2: "))
    );
}
