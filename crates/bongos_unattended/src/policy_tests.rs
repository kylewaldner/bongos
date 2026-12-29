//! The `policy` folder, `[policy]` tables and the effective rules of a node, over definitions
//! written into a fresh temporary directory.

use std::path::Path;

use bongos_unattended_model::policy::{
    Action, Builtins, Mode, NESTED_AGENT, NO_ASK_TOOL, SECRET_PATTERN, TASK_UNHOOKED,
};
use bongos_workflow_model::Severity;
use tempfile::TempDir;

use crate::policy::{change_lines, node_policy, validate_folder, workflow_diagnostics};

const DEFAULT_POLICY: &str = r#"
[[rules]]
id = "no-recursive-grep"
match = { command = ["rg"], operands = "not_all_files", skip_operands = 1 }
action = "refuse"
message = "search one named file, or use the project's search tool"
"#;

const DEPLOY_POLICY: &str = r#"
mode = "enforce"

[[rules]]
id = "stop-deploy"
match = { command = ["deploy"] }
action = "stop"
message = "deploying is for a person"
"#;

const WORKFLOW: &str = r#"
schema = 1
name = "build"
start = "work"

[policy]
use = ["deploy"]
mode = "audit"

[[policy.rules]]
id = "count-ls"
match = { command = ["ls"] }
action = "count"

[nodes.work]
kind = "agent"
prompt = "p"
output = { summary = { type = "text" } }
routes = [{ to = "done" }]
policy = { rules = [{ id = "no-web", match = { tool = "WebFetch" }, action = "refuse", message = "work offline" }] }

[ends.done]
kind = "success"
"#;

const PLAIN_WORKFLOW: &str = r#"
schema = 1
name = "plain"
start = "work"

[nodes.work]
kind = "agent"
prompt = "p"
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

fn write(root: &Path, relative: &str, text: &str) {
    let path = root.join(relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn definitions() -> TempDir {
    let temp = TempDir::new().unwrap();
    write(temp.path(), "policy/default.toml", DEFAULT_POLICY);
    write(temp.path(), "policy/deploy.toml", DEPLOY_POLICY);
    write(temp.path(), "workflows/build/workflow.toml", WORKFLOW);
    temp
}

fn ids(rules: &[bongos_unattended_model::policy::Rule]) -> Vec<&str> {
    rules.iter().map(|rule| rule.id.as_str()).collect()
}

#[test]
fn the_folder_validator_reads_only_policy_files_and_names_lines() {
    assert!(validate_folder(Path::new("policy/default.toml"), DEFAULT_POLICY).is_empty());
    let problems = validate_folder(
        Path::new("policy/bad.toml"),
        "[[rules]]\nid = \"x\"\nmatch = { tool = \"Grep\" }\naction = \"deny\"\nmessage = \"m\"\n",
    );
    assert_eq!(problems.len(), 1);
    assert_eq!(problems[0].path, "policy/bad.toml");
    assert_eq!(
        problems[0].reason,
        "line 1: rule `x`: unknown action `deny`; use refuse, count, ask_once or stop"
    );
    let stray = validate_folder(Path::new("policy/notes.md"), "hello");
    assert_eq!(
        stray[0].reason,
        "the `policy` folder holds only `<name>.toml` files"
    );
}

#[test]
fn the_policy_diagnostics_print_the_text_the_problems_always_had() {
    let found = crate::policy::folder_diagnostics(
        Path::new("policy/bad.toml"),
        "[[rules]]\nid = \"x\"\nmatch = { tool = \"Grep\" }\naction = \"deny\"\nmessage = \"m\"\n",
    );
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].span.map(|span| span.line), Some(1));
    assert_eq!(found[0].to_problem().path, "policy/bad.toml");
    assert_eq!(
        found[0].to_problem().reason,
        "line 1: rule `x`: unknown action `deny`; use refuse, count, ask_once or stop"
    );
    let stray = crate::policy::folder_diagnostics(Path::new("policy/notes.md"), "hello");
    assert_eq!(stray[0].span, None);
    assert_eq!(
        stray[0].to_problem().reason,
        "the `policy` folder holds only `<name>.toml` files"
    );
}

#[test]
fn a_node_gets_the_union_of_the_project_default_the_workflow_and_its_own_rules() {
    let definitions = definitions();
    let definition = bongos_workflow_model::parse(WORKFLOW).unwrap();
    let builtins = Builtins {
        runner_command: Some("claude".to_string()),
        unattended: true,
        ..Builtins::default()
    };
    let policy = node_policy(definitions.path(), &definition, "work", &builtins).unwrap();
    assert_eq!(
        ids(&policy.rules),
        vec![
            NESTED_AGENT,
            SECRET_PATTERN,
            NO_ASK_TOOL,
            "no-recursive-grep",
            "stop-deploy",
            "count-ls",
            "no-web",
            TASK_UNHOOKED,
            TASK_UNHOOKED,
        ]
    );
    assert_eq!(policy.rules[3].source, "project policy/default.toml");
    assert_eq!(policy.rules[4].source, "workflow policy/deploy.toml");
    assert_eq!(policy.rules[5].source, "workflow");
    assert_eq!(policy.rules[6].source, "node");
    assert_eq!(policy.rules[4].action, Action::Stop);
    assert_eq!(policy.mode(Some(Mode::Enforce)), Mode::Audit);
}

#[test]
fn with_no_policy_anywhere_a_node_gets_only_the_built_in_rules() {
    let empty = TempDir::new().unwrap();
    let definition = bongos_workflow_model::parse(PLAIN_WORKFLOW).unwrap();
    let policy = node_policy(empty.path(), &definition, "work", &Builtins::default()).unwrap();
    assert_eq!(
        ids(&policy.rules),
        vec![SECRET_PATTERN, TASK_UNHOOKED, TASK_UNHOOKED]
    );
    assert_eq!(policy.mode(None), Mode::Enforce);
}

#[test]
fn a_policy_that_does_not_parse_or_names_a_missing_file_is_an_error() {
    let definitions = definitions();
    let workflow_dir = definitions.path().join("workflows/build");
    let broken = WORKFLOW
        .replace("use = [\"deploy\"]", "use = [\"nowhere\"]")
        .replace(
            "action = \"refuse\", message = \"work offline\"",
            "action = \"refuse\"",
        );
    let definition = bongos_workflow_model::parse(&broken).unwrap();
    let diagnostics = bongos_workflow::run_hooks_on_disk(
        &[bongos_workflow::NamedHook::from_fn(workflow_diagnostics)],
        &definition,
        &workflow_dir,
    );
    let shown: Vec<(Option<&str>, &str)> = diagnostics
        .iter()
        .map(|diagnostic| (diagnostic.node.as_deref(), diagnostic.message.as_str()))
        .collect();
    assert_eq!(
        shown,
        vec![
            (None, "policy `nowhere` is not a file under `policy/`"),
            (
                Some("work"),
                "rule `no-web`: a rule that refuses, asks or stops needs a `message` naming the route to take instead"
            ),
        ]
    );
    assert!(
        diagnostics
            .iter()
            .all(|diagnostic| diagnostic.severity == Severity::Error)
    );
    assert!(
        node_policy(
            definitions.path(),
            &definition,
            "work",
            &Builtins::default()
        )
        .is_err()
    );

    let fine = bongos_workflow_model::parse(WORKFLOW).unwrap();
    assert!(
        bongos_workflow::run_hooks_on_disk(
            &[bongos_workflow::NamedHook::from_fn(workflow_diagnostics)],
            &fine,
            &workflow_dir
        )
        .is_empty()
    );
}

#[test]
fn a_change_to_a_policy_file_or_a_policy_table_has_a_summary_line_with_its_loosening() {
    let master = definitions();
    let changed = definitions();
    assert!(change_lines(master.path(), changed.path()).is_empty());

    std::fs::remove_file(changed.path().join("policy/deploy.toml")).unwrap();
    write(
        changed.path(),
        "policy/default.toml",
        &DEFAULT_POLICY.replace("action = \"refuse\"", "action = \"count\""),
    );
    write(
        changed.path(),
        "workflows/build/workflow.toml",
        &WORKFLOW.replace("use = [\"deploy\"]\n", ""),
    );
    assert_eq!(
        change_lines(master.path(), changed.path()),
        vec![
            "policy/default.toml: changes rule `no-recursive-grep`; loosens: rule `no-recursive-grep` weakens its action from refuse to count"
                .to_string(),
            "policy/deploy.toml: removes rule `stop-deploy`; loosens: removes rule `stop-deploy`"
                .to_string(),
            "workflows/build [policy]: removes rule `stop-deploy`; loosens: removes rule `stop-deploy`"
                .to_string(),
        ]
    );
}
