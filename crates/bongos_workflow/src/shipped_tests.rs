//! Tests of the shipped definitions (feature 20, step 20): each validates clean against an empty
//! MCP set, names no host or model in its prompts, and runs to its success end with the scripted
//! [`FakeRunner`]; the loops stop at their bounds. The scripts and prompts are not run here: no
//! agent, `gh` or network is involved.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use bongos_workflow_model::definition::{Definition, NodeKind, Target, parse};
use bongos_workflow_model::fake::{FakeRunner, Scripted};
use bongos_workflow_model::layers::DEFINITION_FILE;
use bongos_workflow_model::record::{EndState, RunState};
use bongos_workflow_model::template::references;
use bongos_workflow_model::{FailureReason, LayerDirs, Limits, ValidationContext, validate};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::definitions::{
    DefinitionError, SHIPPED_FILES, definition_hash, materialize, new_definition_from,
    shipped_definition_hash, shipped_definition_text, validate_definitions,
};
use crate::shipped::{
    DISPATCHERS, FILES, HEAL, INVESTIGATE_THROUGHPUT, LANDING_WORKFLOWS, PROGRESS_REPORT,
    PROJECT_WORKFLOWS, REBALANCE, REVIEW_GRAPH_EDIT, TEMPLATES, Template, files_of, template,
};

/// The templates and the workflows landing checks start: every shipped definition with nodes.
fn with_nodes() -> impl Iterator<Item = &'static Template> {
    TEMPLATES
        .iter()
        .chain(LANDING_WORKFLOWS)
        .chain(PROJECT_WORKFLOWS)
}

fn contents(dir: &str, file: &str) -> &'static str {
    FILES
        .iter()
        .find(|shipped| shipped.path == format!("{dir}/{file}"))
        .unwrap_or_else(|| panic!("{dir}/{file} is not shipped"))
        .contents
}

fn definition(dir: &str) -> Definition {
    parse(contents(dir, DEFINITION_FILE)).unwrap()
}

fn runner(dir: &str) -> FakeRunner {
    FakeRunner::new(definition(dir), Limits::default())
}

fn ok(value: Value) -> Scripted {
    Scripted::ok(value)
}

fn assert_succeeded(state: &RunState) {
    assert_eq!(state.ended, Some((EndState::Succeeded, None)), "{state:#?}");
}

/// The end the failed run reached and the reason the definition gives for it.
fn failed_end(state: &RunState) -> String {
    match &state.ended {
        Some((EndState::Failed, Some(failure))) => {
            assert_eq!(failure.reason, FailureReason::FailureEndReached);
            failure.detail.clone()
        }
        other => panic!("expected a failed end, got {other:?}"),
    }
}

fn shipped_dir_on_disk() -> (TempDir, LayerDirs) {
    let temp = TempDir::new().unwrap();
    let dir = temp.path().join("shipped");
    materialize(&dir, SHIPPED_FILES).unwrap();
    let dirs = LayerDirs {
        shipped: Some(dir),
        ..LayerDirs::default()
    };
    (temp, dirs)
}

/// Depth-first from the start node: every route that closes a cycle (its target is on the
/// current path) and sets no `max_passes`.
fn unbounded_back_edges(definition: &Definition) -> Vec<String> {
    fn visit<'d>(
        definition: &'d Definition,
        name: &'d str,
        visited: &mut BTreeSet<&'d str>,
        stack: &mut Vec<&'d str>,
        out: &mut Vec<String>,
    ) {
        if !visited.insert(name) {
            return;
        }
        let Some(node) = definition.node(name) else {
            return;
        };
        for route in &node.routes {
            let mut targets: Vec<&str> = match &route.to {
                Some(Target::One(to)) => vec![to.as_str()],
                Some(Target::Many(many)) => many.iter().map(String::as_str).collect(),
                None => Vec::new(),
            };
            if let Some(fan_out) = &route.fan_out {
                targets.push(fan_out.to.as_str());
            }
            for to in targets {
                if stack.contains(&to) {
                    if route.max_passes.is_none() {
                        out.push(format!("{name} -> {to}"));
                    }
                } else {
                    stack.push(to);
                    visit(definition, to, visited, stack, out);
                    stack.pop();
                }
            }
        }
    }
    let mut out = Vec::new();
    let start = definition.start_node();
    visit(
        definition,
        start,
        &mut BTreeSet::new(),
        &mut vec![start],
        &mut out,
    );
    out
}

#[test]
fn every_shipped_back_edge_sets_its_own_max_passes() {
    for shipped in with_nodes() {
        let loose = unbounded_back_edges(&definition(shipped.dir));
        assert!(
            loose.is_empty(),
            "{} has back edges without max_passes: {loose:?}",
            shipped.dir
        );
    }
}

#[test]
fn the_shipped_set_has_its_definitions_and_every_file_belongs_to_one() {
    let names: Vec<_> = TEMPLATES.iter().map(|template| template.name).collect();
    assert_eq!(
        names,
        [
            "implement PR",
            "implement tasks",
            "ship PR",
            "babysit PR",
            "explain PR",
            "PR risk findings",
            "full PR review",
            "explain and diagram PR",
            "diagram code",
            "update group branch",
            "design group",
            "ship group"
        ]
    );
    let paths: BTreeSet<_> = FILES.iter().map(|file| file.path).collect();
    assert_eq!(paths.len(), FILES.len(), "no file is listed twice");
    for file in FILES {
        assert!(
            with_nodes()
                .chain(DISPATCHERS)
                .any(|template| file.path.starts_with(&format!("{}/", template.dir))),
            "{} belongs to no template",
            file.path
        );
    }
    for shipped in with_nodes() {
        assert_eq!(definition(shipped.dir).name, shipped.name);
        assert_eq!(
            definition(shipped.dir).description.as_deref(),
            Some(shipped.description)
        );
        assert!(files_of(shipped).any(|(relative, _)| relative == DEFINITION_FILE));
    }
    assert_eq!(template("ship-pr"), template("ship PR"));
    assert!(template("nothing").is_none());
}

#[test]
fn every_shipped_definition_validates_clean_against_an_empty_mcp_set() {
    let (_temp, dirs) = shipped_dir_on_disk();
    let report = validate_definitions(&dirs, None).expect("the definitions are readable");
    assert_eq!(
        report.definitions.len(),
        TEMPLATES.len() + DISPATCHERS.len() + LANDING_WORKFLOWS.len() + PROJECT_WORKFLOWS.len()
    );
    assert_eq!(report.error_count(), 0, "{}", report.render());
    assert_eq!(report.warning_count(), 0, "{}", report.render());
}

/// The token a shipped node asks for: only the merge node of the three workflows that run
/// `merge_pr.py` asks, and it asks for `ship`; no shipped workflow sets a workflow-wide token.
#[test]
fn only_the_merge_nodes_of_the_ship_workflows_ask_for_a_token() {
    let mut asking = Vec::new();
    for shipped in with_nodes() {
        let definition = definition(shipped.dir);
        assert!(definition.token.is_none(), "{}", shipped.dir);
        for node in &definition.nodes {
            if let Some(token) = &node.token {
                asking.push((shipped.dir, node.name.clone(), token.value.clone()));
            }
        }
    }
    asking.sort();
    let merge = |dir: &'static str| (dir, "merge".to_string(), "ship".to_string());
    assert_eq!(
        asking,
        vec![merge("babysit-pr"), merge("ship-group"), merge("ship-pr")]
    );
}

#[test]
fn every_shipped_file_is_written_once_and_the_scripts_are_python() {
    let temp = TempDir::new().unwrap();
    let dir = temp.path().join("shipped").join("1.0.0");
    assert_eq!(materialize(&dir, SHIPPED_FILES).unwrap(), FILES.len());
    assert_eq!(materialize(&dir, SHIPPED_FILES).unwrap(), 0);
    for file in FILES {
        assert_eq!(
            fs::read_to_string(dir.join(file.path)).unwrap(),
            file.contents
        );
        assert!(!file.contents.trim().is_empty(), "{} is empty", file.path);
    }
}

#[test]
fn prompts_name_no_host_and_models_are_the_newest_family() {
    let allowed_models = ["sonnet", "claude-opus-5-5"];
    for shipped in with_nodes() {
        for (relative, text) in files_of(shipped) {
            if relative.ends_with(".md") {
                let lower = text.to_lowercase();
                for word in [
                    "github",
                    "gitlab",
                    "bitbucket",
                    "claude",
                    "opus",
                    "sonnet",
                    "haiku",
                ] {
                    assert!(
                        !lower.contains(word),
                        "{}/{relative} mentions '{word}'",
                        shipped.dir
                    );
                }
            }
        }
        let definition = definition(shipped.dir);
        let models = definition.defaults.model.iter().chain(
            definition
                .nodes
                .iter()
                .filter_map(|node| node.settings.model.as_ref()),
        );
        for model in models {
            assert!(
                allowed_models.contains(&model.as_str()),
                "{} names model '{model}'",
                shipped.dir
            );
        }
    }
}

/// Every `{{name}}` of a prompt is something the run can supply: a required input, a declared
/// field of a node that is not optional, or `item` in the node a fan-out feeds.
#[test]
fn prompt_references_name_declared_inputs_and_fields() {
    for shipped in with_nodes() {
        let definition = definition(shipped.dir);
        let fan_targets: BTreeSet<&str> = definition
            .nodes
            .iter()
            .flat_map(|node| &node.routes)
            .filter_map(|route| route.fan_out.as_ref())
            .map(|fan_out| fan_out.to.as_str())
            .collect();
        for node in &definition.nodes {
            let Some(prompt) = &node.prompt else { continue };
            let text = contents(shipped.dir, &prompt.value);
            for reference in references(text).unwrap() {
                if reference.optional {
                    continue;
                }
                let name = reference.name.as_str();
                let known = if let Some(input) = name.strip_prefix("inputs.") {
                    definition
                        .inputs
                        .iter()
                        .any(|declared| declared.name == input && declared.required)
                } else if name == "item" {
                    fan_targets.contains(node.name.as_str())
                } else if let Some((from, field)) = name
                    .strip_prefix("nodes.")
                    .and_then(|rest| rest.split_once('.'))
                {
                    definition.node(from).is_some_and(|from| {
                        from.output
                            .iter()
                            .any(|declared| declared.name == field && !declared.optional)
                    })
                } else {
                    false
                };
                assert!(
                    known,
                    "{}/{}: '{{{{{name}}}}}' is not available",
                    shipped.dir, prompt.value
                );
            }
        }
    }
}

#[test]
fn programs_declare_the_permissions_they_need_and_no_mcp() {
    for shipped in with_nodes() {
        let definition = definition(shipped.dir);
        for node in &definition.nodes {
            if let Some(permissions) = &node.permissions {
                assert!(permissions.mcp.is_empty(), "{}", node.name);
            }
            // A script that talks to the repository host declares the host.
            if let Some(script) = &node.script {
                let text = contents(shipped.dir, &script.value);
                if text.contains("\"gh\"") {
                    let permissions = node.permissions.as_ref().expect("gh needs permissions");
                    assert!(permissions.commands.contains(&"gh".to_string()));
                    assert!(!permissions.network.is_empty(), "{}", node.name);
                }
            }
        }
    }
}

/// The network entries of every program node of a shipped definition.
fn network_entries(dir: &str) -> Vec<String> {
    definition(dir)
        .nodes
        .iter()
        .filter_map(|node| node.permissions.as_ref())
        .flat_map(|permissions| permissions.network.clone())
        .collect()
}

#[test]
fn no_shipped_definition_names_a_dotted_host_in_its_network_entries() {
    let mut seen = 0;
    for shipped in with_nodes() {
        for entry in network_entries(shipped.dir) {
            assert!(
                !entry.contains('.'),
                "{} names the host '{entry}'",
                shipped.dir
            );
            seen += 1;
        }
    }
    assert!(seen > 0, "ship-pr and babysit-pr declare network entries");
}

#[test]
fn shipped_definitions_with_network_entries_are_refused_when_allow_network_is_off() {
    let closed = ValidationContext {
        allow_network: false,
        files: FILES
            .iter()
            .map(|file| file.path.split_once('/').unwrap().1.to_string())
            .collect(),
        ..ValidationContext::default()
    };
    for dir in ["ship-pr", "babysit-pr"] {
        assert!(!network_entries(dir).is_empty(), "{dir}");
        let diagnostics = validate(&definition(dir), &closed);
        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.message.contains("allow_network")),
            "{dir}: {diagnostics:#?}"
        );
    }
}

fn implement_pr_run(mode: &str, items: &[&str]) -> FakeRunner {
    let mut run = runner("implement-pr");
    run.script("triage", [ok(json!({ "mode": mode, "why": "because" }))])
        .script(
            "plan",
            [ok(json!({ "items": items, "design": "DESIGN.md" }))],
        )
        .script("implement", [ok(json!({ "summary": "done" }))])
        .script("implement_item", [ok(json!({ "summary": "item done" }))])
        .script("fix", [ok(json!({ "summary": "fixed" }))])
        .script("test", [ok(json!({ "status": "pass" }))])
        .script(
            "review",
            [ok(json!({ "verdict": "approve", "pr": "Add the thing" }))],
        )
        .script("merge", [ok(json!({ "result": "merged" }))]);
    run
}

#[test]
fn implement_pr_one_shot_runs_to_its_success_end() {
    let mut run = implement_pr_run("one-shot", &[]);
    assert_succeeded(&run.run());
    assert_eq!(run.starts_of("implement"), 1);
    assert_eq!(run.starts_of("plan"), 0);
    assert_eq!(run.starts_of("implement_item"), 0);
    assert_eq!(run.starts_of("test"), 1);
    assert_eq!(run.starts_of("merge"), 1);
}

#[test]
fn implement_pr_planned_fans_out_one_agent_per_item_and_joins_at_the_tests() {
    let mut run = implement_pr_run("planned", &["parser", "printer", "docs"]);
    assert_succeeded(&run.run());
    assert_eq!(run.starts_of("plan"), 1);
    assert_eq!(run.starts_of("implement_item"), 3);
    assert_eq!(run.starts_of("implement"), 0);
    assert_eq!(run.starts_of("test"), 1, "the join waits for every item");
    assert!(run.max_branches <= 3, "limited by max_parallel_branches");
}

#[test]
fn implement_pr_loops_through_fix_when_tests_fail_and_the_review_asks_for_changes() {
    let mut run = implement_pr_run("one-shot", &[]);
    run.script(
        "test",
        [
            ok(json!({ "status": "fail" })),
            ok(json!({ "status": "pass" })),
        ],
    )
    .script(
        "review",
        [
            ok(json!({ "verdict": "changes", "pr": "Add the thing" })),
            ok(json!({ "verdict": "approve", "pr": "Add the thing" })),
        ],
    );
    assert_succeeded(&run.run());
    assert_eq!(run.starts_of("fix"), 2);
    assert_eq!(run.starts_of("test"), 3);
    assert_eq!(run.starts_of("review"), 2);
}

#[test]
fn implement_pr_stops_after_three_fix_passes() {
    let mut run = implement_pr_run("one-shot", &[]);
    run.script("test", [ok(json!({ "status": "fail" }))]);
    let message = failed_end(&run.run());
    assert_eq!(run.starts_of("fix"), 3);
    assert!(message.contains("three fix passes"), "{message}");
    assert_eq!(run.starts_of("review"), 0);
}

#[test]
fn implement_pr_fails_on_a_merge_conflict() {
    let mut run = implement_pr_run("one-shot", &[]);
    run.script("merge", [ok(json!({ "result": "conflict" }))]);
    let message = failed_end(&run.run());
    assert!(message.contains("merge conflict"), "{message}");
}

#[test]
fn implement_tasks_is_one_agent_node() {
    let definition = definition("implement-tasks");
    assert_eq!(definition.nodes.len(), 1);
    let mut run = runner("implement-tasks");
    run.script("implement", [ok(json!({ "summary": "done" }))]);
    assert_succeeded(&run.run());
    assert_eq!(run.started.len(), 1);
}

/// The pull request `publish` hands on in the scripted runs.
const SHIPPED_PR: &str = "https://github.com/acme/widgets/pull/7";

fn ship_pr_run() -> FakeRunner {
    let mut run = runner("ship-pr");
    run.script("publish", [ok(json!({ "pr": SHIPPED_PR }))])
        .script("rebase", [ok(json!({ "result": "unchanged" }))])
        .script("resolve", [ok(json!({ "summary": "resolved" }))])
        .script("push", [ok(json!({ "result": "pushed" }))])
        .script("ci", [ok(json!({ "result": "green" }))])
        .script("fix", [ok(json!({ "summary": "fixed" }))])
        .script("merge", [ok(json!({ "result": "merged" }))])
        .script("deploy", [ok(json!({ "result": "satisfied" }))]);
    run
}

#[test]
fn ship_pr_merges_a_green_pr_and_waits_for_the_deploy() {
    let mut run = ship_pr_run();
    let state = run.run();
    assert_succeeded(&state);
    let order: Vec<_> = run.started.iter().map(|key| key.node.as_str()).collect();
    assert_eq!(order, ["publish", "rebase", "ci", "merge", "deploy"]);
    assert!(
        definition("ship-pr")
            .node("merge")
            .is_some_and(|node| node.gate.is_some()),
        "a gate before merging"
    );
}

#[test]
fn ship_pr_polls_while_ci_waits_and_sleeps_the_deploy() {
    let mut run = ship_pr_run();
    run.script(
        "ci",
        [
            ok(json!({ "result": "waiting" })),
            ok(json!({ "result": "waiting" })),
            ok(json!({ "result": "green" })),
        ],
    )
    .script(
        "deploy",
        [
            ok(json!({ "result": "waiting" })),
            ok(json!({ "result": "satisfied" })),
        ],
    );
    assert_succeeded(&run.run());
    assert_eq!(run.starts_of("ci"), 3, "one pass, polled three times");
    assert_eq!(run.starts_of("fix"), 0, "no agent runs while waiting");
    assert_eq!(run.starts_of("deploy"), 2);
}

#[test]
fn ship_pr_fixes_a_red_check_pushes_and_checks_again() {
    let mut run = ship_pr_run();
    run.script(
        "ci",
        [
            ok(json!({ "result": "red" })),
            ok(json!({ "result": "green" })),
        ],
    );
    assert_succeeded(&run.run());
    let order: Vec<_> = run.started.iter().map(|key| key.node.as_str()).collect();
    assert_eq!(
        order,
        [
            "publish", "rebase", "ci", "fix", "push", "ci", "merge", "deploy"
        ]
    );
}

#[test]
fn ship_pr_resolves_a_rebase_conflict_with_an_agent() {
    let mut run = ship_pr_run();
    run.script("rebase", [ok(json!({ "result": "conflict" }))]);
    assert_succeeded(&run.run());
    let order: Vec<_> = run.started.iter().map(|key| key.node.as_str()).collect();
    assert_eq!(
        order,
        [
            "publish", "rebase", "resolve", "push", "ci", "merge", "deploy"
        ]
    );
}

#[test]
fn ship_pr_stops_after_five_fix_passes() {
    let mut run = ship_pr_run();
    run.script("ci", [ok(json!({ "result": "red" }))]);
    let message = failed_end(&run.run());
    assert_eq!(run.starts_of("fix"), 5);
    assert!(message.contains("five fix passes"), "{message}");
    assert_eq!(run.starts_of("merge"), 0);
}

#[test]
fn ship_pr_fails_when_the_push_is_rejected_or_the_merge_is_blocked() {
    let mut run = ship_pr_run();
    run.script("rebase", [ok(json!({ "result": "conflict" }))])
        .script("push", [ok(json!({ "result": "rejected" }))]);
    assert!(failed_end(&run.run()).contains("push was rejected"));

    let mut run = ship_pr_run();
    run.script("merge", [ok(json!({ "result": "blocked" }))]);
    assert!(failed_end(&run.run()).contains("could not be merged"));
}

/// `ship PR` and `babysit PR` start with `publish`, whose `pr` is the task's pull request; no
/// node, script or prompt reads `inputs.pr` (empty for a task whose pull request publish opened),
/// and the merge takes the method the task's repository declares.
#[test]
fn ship_and_babysit_start_with_publish_and_read_its_pull_request() {
    for dir in ["ship-pr", "babysit-pr"] {
        let definition = definition(dir);
        assert_eq!(definition.start_node(), "publish", "{dir}");
        let publish = definition.node("publish").unwrap();
        assert_eq!(publish.use_node.as_ref().unwrap().value, "publish");
        let pr = publish.output.iter().find(|field| field.name == "pr");
        assert!(pr.is_some_and(|field| !field.optional), "{dir}");
        assert!(
            contents(dir, DEFINITION_FILE).contains("outcome = \"pr\""),
            "{dir}"
        );
        for (relative, text) in files_of(template(dir).unwrap()) {
            assert!(!text.contains("inputs.pr"), "{dir}/{relative}");
            assert!(!text.contains("[\"inputs\"]"), "{dir}/{relative}");
        }
        for node in definition
            .nodes
            .iter()
            .filter(|node| node.name != "publish")
        {
            if node.script.is_some() || node.use_node.is_some() {
                assert_eq!(
                    node.with.get("pr").and_then(toml::Value::as_str),
                    Some("{{nodes.publish.pr}}"),
                    "{dir}/{}",
                    node.name
                );
            }
        }
        let merge = definition.node("merge").unwrap();
        assert_eq!(
            merge.with.get("method").and_then(toml::Value::as_str),
            Some("{{inputs.merge_method}}")
        );
        assert!(
            definition
                .inputs
                .iter()
                .any(|input| input.name == "merge_method" && input.from == "task.merge_method"),
            "{dir}"
        );
    }
}

fn babysit_run() -> FakeRunner {
    let mut run = runner("babysit-pr");
    run.script("publish", [ok(json!({ "pr": SHIPPED_PR }))])
        .script("check", [ok(json!({ "result": "green" }))])
        .script("fix", [ok(json!({ "summary": "fixed" }))])
        .script("push", [ok(json!({ "result": "pushed" }))])
        .script("merge", [ok(json!({ "result": "merged" }))]);
    run
}

#[test]
fn babysit_pr_waits_without_an_agent_then_merges_when_green() {
    let mut run = babysit_run();
    run.script(
        "check",
        [
            ok(json!({ "result": "waiting" })),
            ok(json!({ "result": "waiting" })),
            ok(json!({ "result": "green" })),
        ],
    );
    assert_succeeded(&run.run());
    assert_eq!(run.starts_of("check"), 3);
    assert_eq!(run.starts_of("fix"), 0);
    assert_eq!(run.starts_of("merge"), 1);
}

#[test]
fn babysit_pr_fixes_red_and_checks_again() {
    let mut run = babysit_run();
    run.script(
        "check",
        [
            ok(json!({ "result": "red" })),
            ok(json!({ "result": "red" })),
            ok(json!({ "result": "green" })),
        ],
    );
    assert_succeeded(&run.run());
    assert_eq!(run.starts_of("fix"), 2);
    assert_eq!(run.starts_of("push"), 2);
    assert_eq!(run.starts_of("check"), 3);
}

#[test]
fn babysit_pr_stops_at_five_passes() {
    let mut run = babysit_run();
    run.script("check", [ok(json!({ "result": "red" }))]);
    let message = failed_end(&run.run());
    assert_eq!(run.starts_of("fix"), 5, "the sixth red result ends the run");
    assert_eq!(run.starts_of("check"), 6);
    assert_eq!(run.starts_of("merge"), 0);
    assert!(message.contains("five fix passes"), "{message}");
}

#[test]
fn babysit_pr_ends_when_the_pr_merges_on_its_own_or_closes() {
    let mut run = babysit_run();
    run.script("check", [ok(json!({ "result": "merged" }))]);
    assert_succeeded(&run.run());
    assert_eq!(run.starts_of("merge"), 0, "someone else merged it");

    let mut run = babysit_run();
    run.script("check", [ok(json!({ "result": "closed" }))]);
    assert!(failed_end(&run.run()).contains("closed without merging"));
}

#[test]
fn a_scripted_failure_of_a_shipped_node_fails_the_run() {
    let mut run = ship_pr_run();
    run.script("ci", [Scripted::Fail(FailureReason::ProgramExitedNonzero)]);
    let state = run.run();
    assert!(
        matches!(state.ended, Some((EndState::Failed, _))),
        "{state:#?}"
    );
}

#[test]
fn new_from_a_template_copies_every_file_and_renames_the_workflow() {
    let temp = TempDir::new().unwrap();
    let profile = temp.path().join("workflows");
    let ship = template("ship PR").unwrap();
    let created = new_definition_from(Some(&profile), Some("ship it"), Some(ship)).unwrap();
    assert_eq!(created.name, "ship it");
    assert_eq!(created.dir, profile.join("ship-it"));
    for (relative, text) in files_of(ship) {
        let copied = fs::read_to_string(created.dir.join(relative)).unwrap();
        if relative == DEFINITION_FILE {
            assert!(copied.contains("name = \"ship it\"\n"), "{copied}");
            assert!(!copied.contains("name = \"ship PR\""));
            assert_eq!(copied.lines().count(), text.lines().count());
        } else {
            assert_eq!(copied, text, "{relative}");
        }
    }
    let dirs = LayerDirs {
        profile: Some(profile),
        ..LayerDirs::default()
    };
    let report = validate_definitions(&dirs, None).expect("the definitions are readable");
    assert_eq!(report.error_count(), 0, "{}", report.render());
    assert_eq!(report.warning_count(), 0, "{}", report.render());
}

#[test]
fn new_from_a_template_defaults_to_its_name_and_never_overwrites() {
    let temp = TempDir::new().unwrap();
    let profile = temp.path().join("workflows");
    for shipped in TEMPLATES {
        let created = new_definition_from(Some(&profile), None, Some(shipped)).unwrap();
        assert_eq!(created.name, shipped.name);
        assert!(created.file.is_file());
        assert!(matches!(
            new_definition_from(Some(&profile), None, Some(shipped)),
            Err(DefinitionError::NameTaken(..))
        ));
    }
    assert_eq!(
        Path::new(&profile).read_dir().unwrap().count(),
        TEMPLATES.len()
    );
}

#[test]
fn the_shipped_lanes_dispatcher_validates_and_is_no_template() {
    let lanes = definition("lanes");
    assert!(lanes.dispatcher);
    assert_eq!(lanes.name, "lanes");
    assert_eq!(
        lanes.description.as_deref(),
        Some("Run the project's lanes")
    );
    assert_eq!(lanes.start, None);
    assert!(lanes.nodes.is_empty() && lanes.ends.is_empty());
    assert_eq!(lanes.instances, Some(1));
    assert_eq!(validate(&lanes, &ValidationContext::default()), Vec::new());
    assert!(
        template("lanes").is_none(),
        "workflow: new never copies a dispatcher"
    );
    let (_temp, dirs) = shipped_dir_on_disk();
    let report = validate_definitions(&dirs, Some("lanes")).expect("the definitions are readable");
    assert_eq!(report.error_count(), 0, "{}", report.render());
    assert_eq!(report.warning_count(), 0, "{}", report.render());
}

#[test]
fn the_shipped_graph_edit_review_validates_reads_only_the_landing_and_ends_in_ship_or_revise() {
    assert_eq!(
        LANDING_WORKFLOWS
            .iter()
            .map(|shipped| shipped.name)
            .collect::<Vec<_>>(),
        [REVIEW_GRAPH_EDIT, REBALANCE]
    );
    let shipped = &LANDING_WORKFLOWS[0];
    assert!(
        FILES
            .iter()
            .any(|file| file.path == format!("{}/{DEFINITION_FILE}", shipped.dir))
    );
    assert!(
        template(REVIEW_GRAPH_EDIT).is_none(),
        "workflow: new never copies it"
    );
    let review = definition(shipped.dir);
    assert_eq!(review.name, REVIEW_GRAPH_EDIT);
    assert!(!review.dispatcher);
    assert!(
        bongos_workflow_model::project_subject_problems(&review).is_empty(),
        "it starts as a project run on the change"
    );
    let inputs: BTreeSet<&str> = review
        .inputs
        .iter()
        .filter(|input| input.required)
        .map(|input| input.name.as_str())
        .collect();
    assert_eq!(
        inputs,
        [
            crate::landing::CHANGE_TREE_INPUT,
            crate::landing::CHANGE_MASTER_INPUT,
            crate::landing::CHANGE_SUBJECT_INPUT,
            crate::landing::CHANGE_SUMMARY_INPUT,
        ]
        .into_iter()
        .collect()
    );
    let (_temp, dirs) = shipped_dir_on_disk();
    let report =
        validate_definitions(&dirs, Some(REVIEW_GRAPH_EDIT)).expect("the definitions are readable");
    assert_eq!(report.error_count(), 0, "{}", report.render());
    assert_eq!(report.warning_count(), 0, "{}", report.render());

    let mut run = runner(shipped.dir);
    run.script(
        "review",
        [ok(json!({ "verdict": "ship", "review": "fine" }))],
    );
    assert_succeeded(&run.run());

    let mut run = runner(shipped.dir);
    run.script(
        "review",
        [ok(json!({ "verdict": "revise", "review": "split b" }))],
    );
    assert_eq!(
        failed_end(&run.run()),
        "revise: the review asks for changes"
    );
}

/// The shipped rebalancer: a landing workflow, no template, a project run whose inputs are all
/// optional, built-ins around one read-only agent, and a loop back through `analyze` bounded at
/// two passes (the first proposal and one revision) that ends at `stuck`.
#[test]
fn the_shipped_rebalancer_validates_and_revises_once_before_it_is_stuck() {
    let shipped = LANDING_WORKFLOWS
        .iter()
        .find(|shipped| shipped.name == REBALANCE)
        .expect("the rebalancer is a landing workflow");
    assert!(
        template(REBALANCE).is_none(),
        "workflow: new never copies it"
    );
    assert!(
        !DISPATCHERS
            .iter()
            .any(|dispatcher| dispatcher.name == REBALANCE)
    );
    let rebalance = definition(shipped.dir);
    assert_eq!(rebalance.name, REBALANCE);
    assert!(bongos_workflow_model::project_subject_problems(&rebalance).is_empty());
    assert!(rebalance.inputs.iter().all(|input| !input.required));
    let inputs: Vec<&str> = rebalance
        .inputs
        .iter()
        .map(|input| input.name.as_str())
        .collect();
    assert_eq!(inputs, ["change_tree", "master"]);
    let uses: Vec<Option<&str>> = rebalance
        .nodes
        .iter()
        .map(|node| node.use_node.as_ref().map(|used| used.value.as_str()))
        .collect();
    assert_eq!(
        uses,
        [
            Some(bongos_workflow_model::validate::REBALANCE_ANALYZE),
            None,
            Some(bongos_workflow_model::validate::REBALANCE_VERIFY),
        ]
    );
    let propose = rebalance.node("propose").unwrap();
    assert_eq!(
        propose
            .settings
            .permission_mode
            .as_deref()
            .or(rebalance.defaults.permission_mode.as_deref()),
        Some("plan")
    );
    let (_temp, dirs) = shipped_dir_on_disk();
    let report =
        validate_definitions(&dirs, Some(REBALANCE)).expect("the definitions are readable");
    assert_eq!(report.error_count(), 0, "{}", report.render());
    assert_eq!(report.warning_count(), 0, "{}", report.render());

    let analyzed = || ok(json!({ "brief": "needs", "problems": "none" }));
    let proposed = || ok(json!({ "proposal": "{}" }));
    let mut run = runner(shipped.dir);
    run.script("analyze", [analyzed()]);
    run.script("propose", [proposed()]);
    run.script(
        "verify",
        [ok(
            json!({ "result": "ok", "problems": "", "proposal": "{}" }),
        )],
    );
    assert_succeeded(&run.run());

    let revise =
        || ok(json!({ "result": "revise", "problems": "task a is started", "proposal": "{}" }));
    let mut run = runner(shipped.dir);
    run.script("analyze", [analyzed(), analyzed()]);
    run.script("propose", [proposed(), proposed()]);
    run.script("verify", [revise(), revise()]);
    let state = run.run();
    let proposals = state
        .finished
        .iter()
        .filter(|finished| finished.key.node == "propose")
        .count();
    assert_eq!(proposals, 2, "the first proposal and one revision");
    assert_eq!(
        failed_end(&state),
        "stuck: the proposal stayed outside its bounds"
    );
}

/// The rebalancer's prompt is the same for every project: it names no tag, size, lane, project
/// or person, and holds no number.
#[test]
fn the_shipped_rebalancer_prompt_names_no_tag_size_lane_or_project() {
    let prompt = contents("rebalance", "propose.md");
    assert!(
        !prompt.chars().any(|character| character.is_ascii_digit()),
        "the prompt names a number"
    );
    let lower = prompt.to_lowercase();
    let words: Vec<&str> = lower
        .split(|character: char| !character.is_alphanumeric() && character != '-')
        .collect();
    for name in [
        "bongos", "zed", "kotlin", "editor", "gpui", "search", "build", "feature", "kyle",
    ] {
        assert!(
            !words
                .iter()
                .any(|word| *word == name || word.starts_with(&format!("{name}-"))),
            "the prompt names '{name}'"
        );
    }
    // Every placeholder in angle brackets is a kind of value, never a value.
    for placeholder in prompt.split('<').skip(1) {
        let name = placeholder.split('>').next().unwrap_or_default();
        assert!(
            ["task id", "tag", "todo id", "jobs", "lane kind"].contains(&name),
            "the prompt names '<{name}>'"
        );
    }
}

/// A project's own `rebalance` shadows the shipped one: the name resolves to the project layer.
#[test]
fn a_project_layer_rebalance_overrides_the_shipped_one() {
    let (temp, mut dirs) = shipped_dir_on_disk();
    let project = temp.path().join("project");
    let own = project.join("rebalance");
    fs::create_dir_all(&own).unwrap();
    let text = contents("rebalance", DEFINITION_FILE).replace(
        "description = \"Refine dependency edges, area tags and sizes after the task list changes\"",
        "description = \"Our own rebalancer\"",
    );
    fs::write(own.join(DEFINITION_FILE), text).unwrap();
    fs::write(
        own.join("propose.md"),
        "Propose.\n{{nodes.analyze.brief}}\n",
    )
    .unwrap();
    dirs.project = Some(project);
    let resolution = bongos_workflow_model::layers::resolve(&dirs);
    let resolved = resolution.get(REBALANCE).expect("rebalance resolves");
    assert_eq!(
        resolved.layer,
        bongos_workflow_model::layers::Layer::Project
    );
    assert_eq!(
        resolved.overrides,
        [bongos_workflow_model::layers::Layer::Shipped]
    );
    let report =
        validate_definitions(&dirs, Some(REBALANCE)).expect("the definitions are readable");
    assert_eq!(report.error_count(), 0, "{}", report.render());
}

#[test]
fn only_thirteen_shipped_workflows_run_programs_or_waits() {
    let mut running = BTreeSet::new();
    for file in FILES
        .iter()
        .filter(|file| file.path.ends_with(&format!("/{DEFINITION_FILE}")))
    {
        let dir = file.path.trim_end_matches(&format!("/{DEFINITION_FILE}"));
        let definition = parse(file.contents).unwrap();
        let runs_a_process = definition.nodes.iter().any(|node| {
            node.kind.value == NodeKind::Program
                || node
                    .use_node
                    .as_ref()
                    .is_some_and(|use_node| use_node.value == "wait")
        });
        if runs_a_process {
            running.insert(dir.to_string());
        }
    }
    assert_eq!(
        running,
        [
            "babysit-pr",
            "design-group",
            "explain-diagram-pr",
            "explain-pr",
            "full-pr-review",
            "heal",
            "implement-pr",
            "pr-risk-findings",
            "rebalance",
            "ship-group",
            "ship-pr",
            "update-group",
        ]
        .map(String::from)
        .into_iter()
        .collect::<BTreeSet<_>>()
    );
}

#[test]
fn investigate_throughput_is_one_read_only_agent_node_routed_by_its_step_kind() {
    use bongos_workflow_model::definition::NodeKind;
    let shipped = &PROJECT_WORKFLOWS[0];
    assert_eq!(shipped.name, INVESTIGATE_THROUGHPUT);
    let definition = definition(shipped.dir);
    assert_eq!(definition.nodes.len(), 1);
    let node = &definition.nodes[0];
    assert_eq!(node.kind.value, NodeKind::Agent);
    assert_eq!(node.tier.as_ref().unwrap().value, "auto");
    let text = contents(shipped.dir, DEFINITION_FILE);
    assert!(text.contains("step_kind = \"review\"") && text.contains("risk = \"high\""));
    assert!(text.contains("outcome = \"document\""));
    for tool in ["Edit", "Write", "Bash"] {
        assert!(
            !text.contains(&format!("\"{tool}")),
            "{tool} is not read-only"
        );
    }
}

#[test]
fn the_progress_report_prompt_is_the_summary_and_the_ask_and_the_node_has_no_tools() {
    use bongos_workflow_model::definition::NodeKind;
    let shipped = PROJECT_WORKFLOWS
        .iter()
        .find(|shipped| shipped.name == PROGRESS_REPORT)
        .unwrap();
    assert_eq!(shipped.name, bongos_unattended_model::progress::WORKFLOW);
    assert_eq!(
        contents(shipped.dir, "report.md"),
        format!(
            "{{{{inputs.summary}}}}\n\n{}\n",
            bongos_unattended_model::progress::ASK
        )
    );
    let definition = definition(shipped.dir);
    assert_eq!(definition.nodes.len(), 1);
    assert_eq!(definition.nodes[0].kind.value, NodeKind::Agent);
    let text = contents(shipped.dir, DEFINITION_FILE);
    assert!(text.contains("allowed_tools = []"));
    assert!(text.contains("tier = \"auto\"") && text.contains("risk = \"low\""));
}

#[test]
fn the_heal_definition_names_its_tiers_and_reads_every_result_from_a_fenced_block() {
    use bongos_workflow_model::definition::{NodeKind, ResultMode};
    let (_temp, dirs) = shipped_dir_on_disk();
    let report = validate_definitions(&dirs, None).expect("the definitions are readable");
    assert_eq!(report.error_count(), 0, "{}", report.render());
    let shipped = PROJECT_WORKFLOWS
        .iter()
        .find(|shipped| shipped.name == HEAL)
        .unwrap();
    let definition = definition(shipped.dir);
    assert_eq!(definition.result, ResultMode::Fenced);
    for (name, tier) in [
        ("triage", "light"),
        ("fix", "standard"),
        ("review", "standard"),
        ("review_raised", "standard"),
    ] {
        let node = definition.node(name).unwrap();
        assert_eq!(node.kind.value, NodeKind::Agent);
        assert_eq!(node.tier.as_ref().unwrap().value, tier);
    }
    for node in &definition.nodes {
        assert_ne!(
            node.tier.as_ref().map(|tier| tier.value.as_str()),
            Some("auto")
        );
    }
    let check = definition.node("check").unwrap();
    assert_eq!(check.use_node.as_ref().unwrap().value, "heal-check");
    let ends: BTreeSet<_> = definition
        .ends
        .iter()
        .map(|end| end.name.as_str())
        .collect();
    assert_eq!(
        ends,
        ["escalated", "landable", "proposal", "refused"]
            .into_iter()
            .collect()
    );
    assert!(
        definition.defaults.model.is_none(),
        "the tier chooses the model"
    );
    assert!(
        definition
            .nodes
            .iter()
            .all(|node| node.settings.model.is_none())
    );
    assert!(contents(shipped.dir, "triage.md").contains("at most 15 lines"));
}

#[test]
fn no_shipped_definition_turns_healing_on() {
    let mut checked = 0;
    for file in FILES
        .iter()
        .filter(|file| file.path.ends_with("/workflow.toml"))
    {
        let definition = bongos_workflow_model::definition::parse(file.contents)
            .unwrap_or_else(|error| panic!("{}: {error}", file.path));
        let enabled = definition
            .heal
            .and_then(|heal| heal.enabled)
            .map(|enabled| enabled.value)
            .unwrap_or(false);
        assert!(!enabled, "{} turns healing on", file.path);
        checked += 1;
    }
    assert!(checked >= 10, "{checked}");
}

/// The hash of a shipped definition by its name is the hash a run copied from its folder records,
/// and the text by name and hash is its `workflow.toml`; a name bongos does not ship has neither.
#[test]
fn the_shipped_hash_of_each_definition_is_the_hash_of_its_folder() {
    let (_temp, dirs) = shipped_dir_on_disk();
    let shipped = dirs.shipped.unwrap();
    let mut folders: Vec<&str> = SHIPPED_FILES
        .iter()
        .filter_map(|file| file.path.split_once('/').map(|(dir, _)| dir))
        .collect();
    folders.sort_unstable();
    folders.dedup();
    let mut checked = 0;
    for folder in folders {
        let Some(text) = FILES
            .iter()
            .find(|file| file.path == format!("{folder}/{DEFINITION_FILE}"))
            .map(|file| file.contents)
        else {
            continue;
        };
        let name = parse(text).unwrap().name;
        let hash = definition_hash(&shipped.join(folder));
        assert_eq!(shipped_definition_hash(&name), Some(hash.clone()), "{name}");
        assert_eq!(shipped_definition_text(&name, &hash), Some(text), "{name}");
        assert_eq!(shipped_definition_text(&name, "fnv1a64:0"), None, "{name}");
        checked += 1;
    }
    assert!(checked >= 5, "{checked}");
    assert_eq!(shipped_definition_hash("not-shipped"), None);
}

fn update_group_run() -> FakeRunner {
    let mut run = runner("update-group");
    run.script("update", [ok(json!({ "result": "merged", "oid": "abc" }))])
        .script("resolve", [ok(json!({ "summary": "resolved" }))])
        .script("give_back", [ok(json!({ "result": "given-back" }))]);
    run
}

#[test]
fn the_shipped_update_group_validates_and_ends_in_its_give_back() {
    let (_temp, dirs) = shipped_dir_on_disk();
    let report = validate_definitions(&dirs, Some(crate::shipped::UPDATE_GROUP))
        .expect("the definitions are readable");
    assert_eq!(report.error_count(), 0, "{}", report.render());
    assert_eq!(report.warning_count(), 0, "{}", report.render());
    let definition = definition("update-group");
    assert!(crate::task_link::has_group_give_back(&definition));
    let give_back = definition.node("give_back").unwrap();
    assert_eq!(
        give_back.use_node.as_ref().unwrap().value,
        crate::task_link::GROUP_GIVE_BACK_USE
    );
    assert_eq!(
        definition
            .node("update")
            .unwrap()
            .use_node
            .as_ref()
            .unwrap()
            .value,
        crate::builtin_group_update::GROUP_UPDATE_USE
    );
    for (result, order) in [
        ("merged", vec!["update", "give_back"]),
        ("up-to-date", vec!["update", "give_back"]),
        ("conflict", vec!["update", "resolve", "give_back"]),
    ] {
        let mut run = update_group_run();
        run.script("update", [ok(json!({ "result": result }))]);
        assert_succeeded(&run.run());
        let started: Vec<_> = run.started.iter().map(|key| key.node.as_str()).collect();
        assert_eq!(started, order, "{result}");
    }
}

#[test]
fn the_shipped_update_group_fails_when_the_update_is_contended() {
    let mut run = update_group_run();
    run.script(
        "update",
        [ok(json!({ "result": "halted", "message": "lost 2 races" }))],
    );
    assert!(failed_end(&run.run()).contains("lost more races"));
    assert_eq!(run.starts_of("give_back"), 0);
}

#[test]
fn the_update_group_prompt_merges_here_and_never_pushes() {
    let prompt = contents("update-group", "resolve.md");
    assert!(prompt.contains("git merge --no-ff origin/"), "{prompt}");
    assert!(prompt.contains("Do not push"), "{prompt}");
    assert!(prompt.contains("git commit"), "{prompt}");
}
