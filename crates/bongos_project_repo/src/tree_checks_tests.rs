use std::collections::BTreeMap;
use std::sync::Arc;

use bongos_project_repo_model::checks::{
    CheckOutcome, DECLARATIONS_VALID_CHECK, LiveFacts, NO_CYCLE_CHECK, NO_STATE_CHECK,
    REFERENCES_CHECK, RELEASE_PIN_CHECK, SECRETS_CHECK, SIZE_AND_KIND_CHECK, SizeLimits,
};
use bongos_project_repo_model::{
    Author, ChangeMeta, DefinitionTree, FileChange, RelPath, summarize,
};
use serde_json::json;

use crate::builtin_checks::{BuiltinInput, ChangeFacts, ChangedFile, TreeFacts, run_builtin};
use crate::test_support::{PROJECT_TOML, definition_toml};
use crate::{CheckSettings, DefinitionRuleSet, RuleContext, TreeFiles, contribute_builtins};
use bongos_project_repo_model::Diagnostic;

const BUILT_INS: [&str; 7] = [
    NO_STATE_CHECK,
    NO_CYCLE_CHECK,
    REFERENCES_CHECK,
    SIZE_AND_KIND_CHECK,
    SECRETS_CHECK,
    RELEASE_PIN_CHECK,
    DECLARATIONS_VALID_CHECK,
];

/// A tree's files, owned.
struct Fixture {
    paths: Vec<String>,
    files: Vec<(RelPath, Vec<u8>)>,
    folder_files: Vec<(String, Vec<u8>)>,
    parsed: std::sync::OnceLock<Result<DefinitionTree, Vec<bongos_project_repo_model::Problem>>>,
}

impl Fixture {
    fn new(project_extra: &str, tasks: &[(&str, String)], folder: &[(&str, String)]) -> Self {
        let mut files = vec![
            (
                RelPath::new("project.toml").unwrap(),
                format!("{PROJECT_TOML}{project_extra}").into_bytes(),
            ),
            (
                RelPath::new("task.toml").unwrap(),
                definition_toml("g1", "Group", "other", &[]).into_bytes(),
            ),
        ];
        for (slug, text) in tasks {
            files.push((
                RelPath::new(format!("tasks/{slug}/task.toml")).unwrap(),
                text.clone().into_bytes(),
            ));
        }
        let folder_files: Vec<(String, Vec<u8>)> = folder
            .iter()
            .map(|(path, text)| (path.to_string(), text.clone().into_bytes()))
            .collect();
        let paths = files
            .iter()
            .map(|(path, _)| path.as_str().to_string())
            .chain(folder_files.iter().map(|(path, _)| path.clone()))
            .map(|path| format!("definitions/{path}"))
            .collect();
        Self {
            paths,
            files,
            folder_files,
            parsed: std::sync::OnceLock::new(),
        }
    }

    fn view(&self) -> TreeFiles<'_> {
        TreeFiles {
            paths: &self.paths,
            files: &self.files,
            folder_files: &self.folder_files,
            parsed: &self.parsed,
        }
    }
}

fn task(id: &str, extra: &str) -> String {
    format!("{}{extra}", definition_toml(id, id, "other", &[]))
}

fn after(target: &str) -> String {
    format!("after = [{{ task = \"{target}\", unblock = \"merged\" }}]\n")
}

fn todo_with_workflow(workflow: &str) -> String {
    format!("\n[[todos]]\nid = \"t1\"\nname = \"go\"\nworkflow = \"{workflow}\"\n")
}

/// A tree that every built-in finds something in.
fn broken() -> Fixture {
    Fixture::new(
        "\n[release]\nversion = \"v1\"\n\n[code_repository.x]\nmerge_method = \"bad\"\n\
         url = \"https://example.com/x.git\"\n",
        &[
            (
                "a",
                task(
                    "a",
                    &format!("{}{}", after("ghost"), todo_with_workflow("nowhere")),
                ),
            ),
            ("b", task("b", &after("c"))),
            ("c", task("c", &after("b"))),
        ],
        &[
            ("state/leak.txt", "x".to_string()),
            ("notes/secret.txt", "key AKIAABCDEFGHIJKLMNOP".to_string()),
            ("notes/big.txt", "x".repeat(500)),
        ],
    )
}

fn settings() -> RuleContext {
    RuleContext::new(
        CheckSettings::empty().with("project_repository.text_file_limit_bytes", json!(350)),
    )
}

/// A rule set whose workflow resolver knows only `known`.
fn resolver_rules() -> DefinitionRuleSet {
    let mut rules = DefinitionRuleSet::default();
    rules.set_workflow_resolver(Arc::new(|name: &str| name == "known"));
    rules
}

/// The rules a landing reads (the resolver only), and the rule set over it with the built-ins of
/// `settings`.
fn registry_and_rules() -> (DefinitionRuleSet, DefinitionRuleSet) {
    let landing = resolver_rules();
    let mut rules = resolver_rules();
    contribute_builtins(&mut rules, &settings());
    (landing, rules)
}

fn tree_facts(fixture: &Fixture, id: &str) -> TreeFacts {
    let entries = fixture
        .paths
        .iter()
        .map(|path| crate::git::TreeEntry {
            mode: "100644".to_string(),
            kind: "blob".to_string(),
            object: "0".repeat(40),
            path: path.clone(),
        })
        .collect();
    TreeFacts {
        id: id.to_string(),
        entries,
        files: fixture.files.clone(),
        folder_files: fixture.folder_files.clone(),
        hosted_texts: Vec::new(),
        definitions: DefinitionTree::parse_files(fixture.files.clone()),
    }
}

/// What a landing says about `fixture` when master is empty and every file is added.
fn landing_outcome(name: &str, fixture: &Fixture, landing: &DefinitionRuleSet) -> CheckOutcome {
    let new = tree_facts(fixture, "new");
    let mut changed = Vec::new();
    for (path, bytes) in fixture
        .files
        .iter()
        .map(|(path, bytes)| (path.as_str(), bytes))
        .chain(
            fixture
                .folder_files
                .iter()
                .map(|(path, bytes)| (path.as_str(), bytes)),
        )
    {
        changed.push(ChangedFile {
            path: format!("definitions/{path}"),
            change: FileChange::Added,
            mode: Some("100644".to_string()),
            bytes: Some(bytes.clone()),
        });
    }
    let summary = summarize(
        &DefinitionTree::default(),
        new.definitions.as_ref().unwrap(),
    )
    .with_files(
        fixture
            .paths
            .iter()
            .map(|path| (path.clone(), FileChange::Added))
            .collect(),
    );
    let master = TreeFacts {
        id: "master".to_string(),
        entries: Vec::new(),
        files: Vec::new(),
        folder_files: Vec::new(),
        hosted_texts: Vec::new(),
        definitions: Ok(DefinitionTree::default()),
    };
    let facts = ChangeFacts {
        master_commit: "master".to_string(),
        master,
        new,
        changed,
        summary,
        handoff_trailer: None,
    };
    let defaults = SizeLimits::default();
    let live = LiveFacts::from_states(BTreeMap::new());
    let meta = ChangeMeta::new("subject", Author::agent("chat 1"));
    let patterns = crate::DEFAULT_SECRET_PATTERNS.map(str::to_string).to_vec();
    run_builtin(
        name,
        &BuiltinInput {
            facts: &facts,
            rules: landing,
            live: &live,
            change_id: "change",
            meta: &meta,
            staged_moves: &[],
            size_limits: SizeLimits {
                text_file_limit_bytes: 350,
                image_limit_bytes: defaults.image_limit_bytes,
            },
            secret_patterns: &patterns,
            authority_enabled: false,
        },
    )
}

/// `problem` as its landing check's refusal line names it: a line is named after the file.
fn shown(problem: &Diagnostic) -> String {
    match (problem.file.is_empty(), problem.span) {
        (true, _) => problem.message.clone(),
        (false, Some(span)) => format!("{} line {}: {}", problem.file, span.line, problem.message),
        (false, None) => format!("{}: {}", problem.file, problem.message),
    }
}

fn of_rule(problems: &[Diagnostic], rule: &str) -> Vec<Diagnostic> {
    problems
        .iter()
        .filter(|problem| problem.rule == rule)
        .cloned()
        .collect()
}

#[test]
fn each_built_in_tree_form_equals_its_landing_outcome_when_every_file_is_added() {
    let fixture = broken();
    let (landing, rules) = registry_and_rules();
    let problems = rules.tree_diagnostics(&fixture.view());
    for name in BUILT_INS {
        let CheckOutcome::Fail { message, .. } = landing_outcome(name, &fixture, &landing) else {
            panic!("{name} should refuse the broken tree");
        };
        let landing: Vec<String> = message
            .lines()
            .map(|line| {
                line.strip_prefix("definitions/")
                    .unwrap_or(line)
                    .to_string()
            })
            .collect();
        let tree: Vec<String> = of_rule(&problems, name).iter().map(shown).collect();
        assert_eq!(tree, landing, "{name}");
    }
}

#[test]
fn a_task_naming_an_unknown_sibling_is_reported_under_references() {
    let fixture = Fixture::new("", &[("a", task("a", &after("ghost")))], &[]);
    let (_, rules) = registry_and_rules();
    let found = of_rule(&rules.tree_diagnostics(&fixture.view()), REFERENCES_CHECK);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].file, "a");
    assert_eq!(
        found[0].message,
        "after names ghost, which is not a sibling"
    );
    assert!(found[0].machine.is_none());
}

#[test]
fn an_unresolved_workflow_name_is_machine_dependent_and_not_a_definitions_problem() {
    let fixture = Fixture::new("", &[("a", task("a", &todo_with_workflow("nowhere")))], &[]);
    let (_, rules) = registry_and_rules();
    let found = of_rule(&rules.tree_diagnostics(&fixture.view()), REFERENCES_CHECK);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].machine.is_some());
    assert!(found[0].message.contains("workflow nowhere"));
    // With no resolver nothing can be said, so nothing is reported.
    let mut open = DefinitionRuleSet::default();
    contribute_builtins(&mut open, &settings());
    assert!(of_rule(&open.tree_diagnostics(&fixture.view()), REFERENCES_CHECK).is_empty());
}

#[test]
fn no_change_relative_built_in_is_in_the_set() {
    let mut rules = DefinitionRuleSet::default();
    contribute_builtins(&mut rules, &settings());
    let names: Vec<&str> = rules
        .tree_checks()
        .iter()
        .map(|check| check.name.as_str())
        .collect();
    assert_eq!(names, BUILT_INS);
    for excluded in [
        "started-unchanged",
        "group-branches",
        "protected-changes",
        "hosted-protected",
        "approval",
    ] {
        assert!(!names.contains(&excluded), "{excluded}");
    }
}

/// What each built-in finds in [`broken`]: `(check, file, message, machine)` per finding, and the
/// text its landing outcome shows.
#[test]
fn each_built_in_pins_its_findings_and_its_outcome_text() {
    use bongos_project_repo_model::MachineDependence;
    let fixture = broken();
    let (landing, rules) = registry_and_rules();
    let diagnostics = rules.tree_diagnostics(&fixture.view());
    let release = "release version \"v1\" must be three dot-separated numbers like \"0.4.7\", \
                   without a leading v or leading zeros";
    let pins: [(&str, Vec<(&str, &str, Option<MachineDependence>)>, String); 7] = [
        (
            NO_STATE_CHECK,
            vec![("state/leak.txt", "the state part never lands", None)],
            "definitions/state/leak.txt: the state part never lands".into(),
        ),
        (
            NO_CYCLE_CHECK,
            vec![("cycle", "b after c closes c -> b", None)],
            "cycle: b after c closes c -> b".into(),
        ),
        (
            REFERENCES_CHECK,
            vec![
                ("a", "after names ghost, which is not a sibling", None),
                (
                    "a",
                    "todo go names workflow nowhere, which does not exist",
                    Some(MachineDependence::Workflow("nowhere".into())),
                ),
            ],
            "a: after names ghost, which is not a sibling\n\
             a: todo go names workflow nowhere, which does not exist"
                .into(),
        ),
        (
            SIZE_AND_KIND_CHECK,
            vec![(
                "notes/big.txt",
                "a text file of 500 bytes is over the limit of 350",
                None,
            )],
            "definitions/notes/big.txt: a text file of 500 bytes is over the limit of 350".into(),
        ),
        (
            SECRETS_CHECK,
            vec![(
                "notes/secret.txt:1",
                "matches the secret pattern AKIA[0-9A-Z]{16}",
                None,
            )],
            "definitions/notes/secret.txt:1: matches the secret pattern AKIA[0-9A-Z]{16}".into(),
        ),
        (
            RELEASE_PIN_CHECK,
            vec![("project.toml", release, None)],
            format!("project.toml line 6: {release}"),
        ),
        (
            DECLARATIONS_VALID_CHECK,
            vec![
                (
                    "project.toml",
                    "code_repository.x is not in the project's repositories",
                    None,
                ),
                (
                    "project.toml",
                    "code_repository.x: merge_method must be squash, merge or rebase",
                    None,
                ),
            ],
            "project.toml: code_repository.x is not in the project's repositories\n\
             project.toml: code_repository.x: merge_method must be squash, merge or rebase"
                .into(),
        ),
    ];
    for (name, expected, text) in pins {
        let found: Vec<(String, String, Option<MachineDependence>)> = diagnostics
            .iter()
            .filter(|d| d.rule == name)
            .map(|d| (d.file.clone(), d.message.clone(), d.machine.clone()))
            .collect();
        let expected: Vec<(String, String, Option<MachineDependence>)> = expected
            .into_iter()
            .map(|(file, message, machine)| (file.to_string(), message.to_string(), machine))
            .collect();
        assert_eq!(found, expected, "{name}");
        if name == RELEASE_PIN_CHECK {
            let lines: Vec<Option<u32>> = diagnostics
                .iter()
                .filter(|d| d.rule == name)
                .map(|d| d.span.map(|span| span.line))
                .collect();
            assert_eq!(lines, [Some(6)]);
        }
        assert_eq!(
            landing_outcome(name, &fixture, &landing),
            CheckOutcome::fail(text),
            "{name}"
        );
    }
}

#[test]
fn an_unresolved_workflow_names_itself_in_its_machine_dependence() {
    use bongos_project_repo_model::MachineDependence;
    let fixture = Fixture::new("", &[("a", task("a", &todo_with_workflow("nowhere")))], &[]);
    let (_, rules) = registry_and_rules();
    let found: Vec<_> = rules
        .tree_diagnostics(&fixture.view())
        .into_iter()
        .filter(|d| d.rule == REFERENCES_CHECK)
        .collect();
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(
        found[0].machine,
        Some(MachineDependence::Workflow("nowhere".to_string()))
    );
}

#[test]
fn an_unreadable_secret_pattern_gives_one_finding_that_says_why() {
    let fixture = broken();
    let mut rules = DefinitionRuleSet::default();
    let context = RuleContext::new(
        CheckSettings::empty().with("project_repository.secret_patterns", json!(["("])),
    );
    contribute_builtins(&mut rules, &context);
    let found: Vec<_> = rules
        .tree_diagnostics(&fixture.view())
        .into_iter()
        .filter(|d| d.rule == SECRETS_CHECK)
        .collect();
    assert_eq!(found.len(), 1, "{found:?}");
    let outcome = crate::builtin_checks::secrets_outcome(std::iter::empty(), &["(".to_string()]);
    let CheckOutcome::NoVerdict { reason, .. } = outcome else {
        panic!("a pattern that does not compile has no verdict");
    };
    assert_eq!(format!("{}: {}", found[0].file, found[0].message), reason);
}
