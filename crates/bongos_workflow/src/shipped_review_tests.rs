//! Tests of the three shipped review workflows ("explain PR", "PR risk findings" and "full PR
//! review"): each validates and materializes with its toggles typed as text, its gate scripts
//! write `run = "no"` or `run = "yes"` for a toggle, a run routes past or into the node a toggle
//! guards (the scripts run for real, the nodes are scripted), no node may use `gh` or the
//! network, and the documents are named. Each test that runs a script skips when no `python3` is
//! on `PATH`. Every script run has its own temporary directory.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use bongos_workflow_model::definition::{Definition, InputType, NodeKind, Outcome, parse};
use bongos_workflow_model::fake::{FakeRunner, Scripted};
use bongos_workflow_model::layers::DEFINITION_FILE;
use bongos_workflow_model::record::{EndState, RunState};
use bongos_workflow_model::{LayerDirs, Limits, ValidationContext, validate};
use serde_json::{Value, json};
use smol::process::Command;
use tempfile::TempDir;

use crate::definitions::{SHIPPED_FILES, materialize, validate_definitions};
use crate::shipped::{EXPLAIN_AND_DIAGRAM, FILES, template};

const DIRS: [&str; 3] = ["explain-pr", "pr-risk-findings", "full-pr-review"];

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

/// Runs the gate script `script` of `dir` with `inputs` in its state document and returns what it
/// wrote, or `None` (the test skips) when no `python3` is installed.
fn gate(dir: &str, script: &str, inputs: Value) -> Option<Value> {
    let temp = TempDir::new().unwrap();
    let script_path = temp.path().join(script);
    fs::write(&script_path, contents(dir, script)).unwrap();
    let state = temp.path().join("state.json");
    fs::write(&state, json!({ "inputs": inputs }).to_string()).unwrap();
    let result = temp.path().join("result.json");
    let status = match smol::block_on(
        Command::new("python3")
            .arg("-I")
            .arg(&script_path)
            .env("BONGOS_STATE", &state)
            .env("BONGOS_RESULT", &result)
            .status(),
    ) {
        Ok(status) => status,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("skipped: no python3: {error}");
            return None;
        }
        Err(error) => panic!("python3 could not start: {error}"),
    };
    assert!(status.success(), "{dir}/{script} failed");
    Some(serde_json::from_str(&fs::read_to_string(&result).unwrap()).unwrap())
}

/// The `run` the gate writes for the toggle `field` set to `toggle` (`None`: unset).
fn gate_run(dir: &str, script: &str, field: &str, toggle: Option<&str>) -> Option<Value> {
    let inputs = match toggle {
        Some(toggle) => json!({ field: toggle }),
        None => json!({}),
    };
    gate(dir, script, inputs).map(|result| result["run"].clone())
}

fn toggle_cases() -> [(Option<&'static str>, &'static str); 6] {
    [
        (Some("no"), "no"),
        (Some("yes"), "yes"),
        (Some(""), "yes"),
        (Some("maybe"), "yes"),
        (Some("  no "), "no"),
        (None, "yes"),
    ]
}

#[test]
fn the_three_review_workflows_are_templates_with_text_toggles() {
    let names: Vec<_> = DIRS.iter().map(|dir| template(dir).unwrap().name).collect();
    assert_eq!(names, ["explain PR", "PR risk findings", "full PR review"]);
    let wanted: [&[&str]; 3] = [&["explain"], &["findings"], &["explain", "findings"]];
    for (dir, toggles) in DIRS.iter().zip(wanted) {
        let definition = definition(dir);
        for toggle in toggles {
            let input = definition
                .inputs
                .iter()
                .find(|input| input.name == *toggle)
                .unwrap_or_else(|| panic!("{dir} has no input {toggle}"));
            assert_eq!(input.kind, InputType::Text, "{dir}.{toggle}");
            assert!(!input.required, "{dir}.{toggle}");
        }
        assert_eq!(definition.inputs.len(), toggles.len() + 1, "{dir}");
    }
}

#[test]
fn the_review_workflows_validate_and_materialize() {
    let temp = TempDir::new().unwrap();
    let shipped = temp.path().join("shipped");
    materialize(&shipped, SHIPPED_FILES).unwrap();
    let dirs = LayerDirs {
        shipped: Some(shipped.clone()),
        ..LayerDirs::default()
    };
    for dir in DIRS {
        let report = validate_definitions(
            &dirs,
            Some(template(dir).unwrap().name),
            crate::definitions::NeedsJudge::Exactly(None),
        )
        .unwrap();
        assert_eq!(report.error_count(), 0, "{dir}: {}", report.render());
        assert_eq!(report.warning_count(), 0, "{dir}: {}", report.render());
        for file in FILES.iter().filter(|file| file.path.starts_with(dir)) {
            assert_eq!(
                fs::read_to_string(Path::new(&shipped).join(file.path)).unwrap(),
                file.contents
            );
        }
        let context = ValidationContext {
            allow_network: false,
            files: FILES
                .iter()
                .map(|file| file.path.split_once('/').unwrap().1.to_string())
                .collect(),
            ..ValidationContext::default()
        };
        assert_eq!(validate(&definition(dir), &context), Vec::new(), "{dir}");
    }
}

#[test]
fn the_explain_gate_writes_no_only_for_no() {
    for dir in ["explain-pr", "full-pr-review"] {
        for (toggle, want) in toggle_cases() {
            let Some(run) = gate_run(dir, "gate-explain.py", "explain", toggle) else {
                return;
            };
            assert_eq!(run, json!(want), "{dir}, explain = {toggle:?}");
        }
    }
}

#[test]
fn the_findings_gate_writes_no_only_for_no() {
    for dir in ["pr-risk-findings", "full-pr-review"] {
        for (toggle, want) in toggle_cases() {
            let Some(run) = gate_run(dir, "gate-findings.py", "findings", toggle) else {
                return;
            };
            assert_eq!(run, json!(want), "{dir}, findings = {toggle:?}");
        }
    }
}

/// A run of `dir` where each gate script ran for real on its toggle and the agent nodes are
/// scripted. `None` when no `python3` is installed.
fn run_with(dir: &str, explain: &str, findings: &str) -> Option<(FakeRunner, RunState)> {
    let mut run = FakeRunner::new(definition(dir), Limits::default());
    for node in definition(dir).nodes.iter() {
        let (script, field, toggle) = match node.name.as_str() {
            "gate_explain" => ("gate-explain.py", "explain", explain),
            "gate_findings" | "gate_findings_after" => ("gate-findings.py", "findings", findings),
            _ => continue,
        };
        let result = gate(dir, script, json!({ field: toggle }))?;
        run.script(&node.name, [Scripted::ok(result)]);
    }
    run.script(
        "explain",
        [Scripted::ok(json!({ "explanation": "pr-explanation.md" }))],
    )
    .script(
        "findings",
        [Scripted::ok(json!({ "findings": "review-findings.md" }))],
    );
    let state = run.run();
    Some((run, state))
}

fn started(run: &FakeRunner) -> Vec<&str> {
    run.started.iter().map(|key| key.node.as_str()).collect()
}

fn succeeded(state: &RunState) {
    assert_eq!(state.ended, Some((EndState::Succeeded, None)), "{state:#?}");
}

#[test]
fn explain_pr_routes_past_the_explanation_on_no_and_into_it_on_yes() {
    let Some((run, state)) = run_with("explain-pr", "no", "yes") else {
        return;
    };
    succeeded(&state);
    assert_eq!(started(&run), ["gate_explain"]);
    let Some((run, state)) = run_with("explain-pr", "yes", "yes") else {
        return;
    };
    succeeded(&state);
    assert_eq!(started(&run), ["gate_explain", "explain"]);
}

#[test]
fn pr_risk_findings_routes_past_the_findings_on_no_and_into_them_on_yes() {
    let Some((run, state)) = run_with("pr-risk-findings", "yes", "no") else {
        return;
    };
    succeeded(&state);
    assert_eq!(started(&run), ["gate_findings"]);
    let Some((run, state)) = run_with("pr-risk-findings", "yes", "yes") else {
        return;
    };
    succeeded(&state);
    assert_eq!(started(&run), ["gate_findings", "findings"]);
}

#[test]
fn full_pr_review_routes_each_toggle_independently() {
    let cases: [(&str, &str, &[&str]); 4] = [
        (
            "yes",
            "yes",
            &["gate_explain", "explain", "gate_findings_after", "findings"],
        ),
        (
            "yes",
            "no",
            &["gate_explain", "explain", "gate_findings_after"],
        ),
        ("no", "yes", &["gate_explain", "gate_findings", "findings"]),
        ("no", "no", &["gate_explain", "gate_findings"]),
    ];
    for (explain, findings, want) in cases {
        let Some((run, state)) = run_with("full-pr-review", explain, findings) else {
            return;
        };
        succeeded(&state);
        assert_eq!(
            started(&run),
            want,
            "explain = {explain}, findings = {findings}"
        );
    }
}

#[test]
fn no_review_node_allows_gh_or_declares_network() {
    for dir in DIRS {
        let definition = definition(dir);
        let mut tools: Vec<String> = definition
            .defaults
            .allowed_tools
            .iter()
            .flatten()
            .cloned()
            .collect();
        for node in &definition.nodes {
            tools.extend(node.settings.allowed_tools.iter().flatten().cloned());
            if let Some(permissions) = &node.permissions {
                assert!(permissions.network.is_empty(), "{dir}.{}", node.name);
                assert!(
                    !permissions.commands.iter().any(|command| command == "gh"),
                    "{dir}.{}",
                    node.name
                );
            }
            if node.kind.value == NodeKind::Program {
                assert!(node.script.is_some(), "{dir}.{}", node.name);
            }
        }
        assert!(!tools.is_empty(), "{dir}");
        for tool in tools {
            assert!(!tool.contains("gh"), "{dir} allows {tool}");
        }
        for (relative, text) in FILES
            .iter()
            .filter_map(|file| Some((file.path.strip_prefix(dir)?, file.contents)))
        {
            assert!(!text.contains("\"gh\""), "{dir}{relative} runs gh");
        }
    }
}

#[test]
fn the_outcomes_are_documents_named_pr_explanation_and_review_findings() {
    let wanted = [
        (
            "explain-pr",
            vec![("explain", "explanation", "pr-explanation.md")],
        ),
        (
            "pr-risk-findings",
            vec![("findings", "findings", "review-findings.md")],
        ),
        (
            "full-pr-review",
            vec![
                ("explain", "explanation", "pr-explanation.md"),
                ("findings", "findings", "review-findings.md"),
            ],
        ),
    ];
    for (dir, documents) in wanted {
        let definition = definition(dir);
        let mut found = BTreeSet::new();
        for (node, field, file) in documents {
            let declared = definition
                .node(node)
                .and_then(|node| node.output.iter().find(|output| output.name == field))
                .unwrap_or_else(|| panic!("{dir}.{node}.{field}"));
            assert_eq!(declared.outcome, Some(Outcome::Document), "{dir}.{node}");
            let prompt = definition.node(node).unwrap().prompt.as_ref().unwrap();
            assert!(
                contents(dir, &prompt.value).contains(file),
                "{dir} names {file}"
            );
            found.insert(file);
        }
        let delivered = definition
            .ends
            .iter()
            .any(|end| end.outcomes.contains(&Outcome::Document));
        assert!(delivered, "{dir} promises a document");
        assert!(!found.is_empty());
    }
}

#[test]
fn the_findings_prompt_quotes_the_notes_format_the_parser_reads() {
    use bongos_review_model::notes::{NoteAnchor, NotesDoc};
    let prompt = contents("pr-risk-findings", "findings.md");
    assert_eq!(prompt, contents("full-pr-review", "findings.md"));
    let start = prompt.find("````markdown\n").unwrap() + "````markdown\n".len();
    let quoted = &prompt[start..start + prompt[start..].find("\n````\n").unwrap() + 1];
    let doc = NotesDoc::parse(quoted);
    assert_eq!(doc.render(), quoted);
    let anchors: Vec<_> = doc
        .notes()
        .iter()
        .map(|note| note.anchor().clone())
        .collect();
    assert_eq!(anchors.len(), 2, "{quoted}");
    assert!(matches!(anchors[0], NoteAnchor::Line { .. }), "{quoted}");
    assert_eq!(anchors[1], NoteAnchor::Pr);
}

const DIAGRAM_DIR: &str = "explain-diagram-pr";
const DIAGRAM_NAME: &str = EXPLAIN_AND_DIAGRAM;

/// A run of the explain and diagram workflow where each gate script ran for real on its toggle and
/// the agent nodes are scripted. `None` when no `python3` is installed.
fn run_explain_and_diagram(explain: &str, diagram: &str) -> Option<(FakeRunner, RunState)> {
    let mut run = FakeRunner::new(definition(DIAGRAM_DIR), Limits::default());
    for node in definition(DIAGRAM_DIR).nodes.iter() {
        let (script, field, toggle) = match node.name.as_str() {
            "gate_explain" => ("gate-explain.py", "explain", explain),
            "gate_diagram" | "gate_diagram_after" => ("gate-diagram.py", "diagram", diagram),
            _ => continue,
        };
        let result = gate(DIAGRAM_DIR, script, json!({ field: toggle }))?;
        run.script(&node.name, [Scripted::ok(result)]);
    }
    run.script(
        "explain",
        [Scripted::ok(json!({ "explanation": "pr-explanation.md" }))],
    )
    .script(
        "diagram",
        [Scripted::ok(
            json!({ "diagram": "diagram-draft-pr-structure.json" }),
        )],
    );
    let state = run.run();
    Some((run, state))
}

#[test]
fn explain_and_diagram_validates_and_materializes_from_its_template_row() {
    assert_eq!(template(DIAGRAM_DIR).unwrap().name, EXPLAIN_AND_DIAGRAM);
    let temp = TempDir::new().unwrap();
    let shipped = temp.path().join("shipped");
    materialize(&shipped, SHIPPED_FILES).unwrap();
    let dirs = LayerDirs {
        shipped: Some(shipped),
        ..LayerDirs::default()
    };
    let report = validate_definitions(
        &dirs,
        Some(DIAGRAM_NAME),
        crate::definitions::NeedsJudge::Exactly(None),
    )
    .unwrap();
    assert_eq!(report.error_count(), 0, "{}", report.render());
    assert_eq!(report.warning_count(), 0, "{}", report.render());
    let context = ValidationContext {
        allow_network: false,
        files: FILES
            .iter()
            .map(|file| file.path.split_once('/').unwrap().1.to_string())
            .collect(),
        ..ValidationContext::default()
    };
    let definition = definition(DIAGRAM_DIR);
    assert_eq!(definition.name, DIAGRAM_NAME);
    assert_eq!(validate(&definition, &context), Vec::new());
    for toggle in ["explain", "diagram"] {
        let input = definition
            .inputs
            .iter()
            .find(|input| input.name == toggle)
            .unwrap();
        assert_eq!(input.kind, InputType::Text, "{toggle}");
        assert!(!input.required, "{toggle}");
    }
    assert_eq!(definition.inputs.len(), 3);
}

#[test]
fn the_diagram_gate_writes_no_only_for_no() {
    for (toggle, want) in toggle_cases() {
        let Some(run) = gate_run(DIAGRAM_DIR, "gate-diagram.py", "diagram", toggle) else {
            return;
        };
        assert_eq!(run, json!(want), "diagram = {toggle:?}");
    }
}

#[test]
fn explain_and_diagram_routes_past_the_diagram_on_no_and_into_it_on_yes() {
    let cases: [(&str, &str, &[&str]); 4] = [
        (
            "yes",
            "yes",
            &["gate_explain", "explain", "gate_diagram_after", "diagram"],
        ),
        (
            "yes",
            "no",
            &["gate_explain", "explain", "gate_diagram_after"],
        ),
        ("no", "yes", &["gate_explain", "gate_diagram", "diagram"]),
        ("no", "no", &["gate_explain", "gate_diagram"]),
    ];
    for (explain, diagram, want) in cases {
        let Some((run, state)) = run_explain_and_diagram(explain, diagram) else {
            return;
        };
        succeeded(&state);
        assert_eq!(
            started(&run),
            want,
            "explain = {explain}, diagram = {diagram}"
        );
    }
}

#[test]
fn explain_and_diagram_names_its_two_documents_and_allows_no_gh() {
    let definition = definition(DIAGRAM_DIR);
    for (node, field, file) in [
        ("explain", "explanation", "pr-explanation.md"),
        ("diagram", "diagram", "diagram-draft-pr-structure.json"),
    ] {
        let declared = definition
            .node(node)
            .and_then(|node| node.output.iter().find(|output| output.name == field))
            .unwrap();
        assert_eq!(declared.outcome, Some(Outcome::Document), "{node}");
        let prompt = definition.node(node).unwrap().prompt.as_ref().unwrap();
        assert!(
            contents(DIAGRAM_DIR, &prompt.value).contains(file),
            "{node}"
        );
    }
    for tool in definition.defaults.allowed_tools.iter().flatten() {
        assert!(!tool.contains("gh"), "allows {tool}");
    }
    for node in &definition.nodes {
        if let Some(permissions) = &node.permissions {
            assert!(permissions.network.is_empty(), "{}", node.name);
            assert!(permissions.commands.is_empty(), "{}", node.name);
        }
    }
}
