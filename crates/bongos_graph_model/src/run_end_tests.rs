use bongos_workflow_model::record::{RunToml, StartedBy};
use bongos_workflow_model::{Definition, parse};

use crate::run_end::{REBALANCE_VERIFY, lands_at_end};

fn record(started_by: StartedBy) -> RunToml {
    let mut record: RunToml = toml::from_str(
        r#"
schema = 1
id = "01900000-0000-7000-8000-000000000001"
workflow = "planner"
layer = "project"
task_id = "run"
created = "2026-03-01T10:00:00Z"
started_by = "person"
"#,
    )
    .expect("the record parses");
    record.started_by = started_by;
    record
}

fn definition(graph_edits: &str, program: Option<&str>) -> Definition {
    let node = match program {
        Some(name) => format!("kind = \"program\"\nuse = \"{name}\"\n"),
        None => "kind = \"agent\"\n".to_string(),
    };
    parse(&format!(
        r#"
schema = 1
name = "planner"
start = "plan"
{graph_edits}
[nodes.plan]
{node}routes = [{{ to = "done" }}]

[ends.done]
kind = "success"
"#
    ))
    .expect("the definition parses")
}

#[test]
fn run_end_land_at_lands_at_end() {
    let def = definition(
        "[graph_edits]\nscope = \"own-subtree\"\nland_at = \"run-end\"\n",
        None,
    );
    assert!(lands_at_end(&def, &record(StartedBy::Person)));
    // `land_at` is the declaration's, whoever started the run.
    assert!(lands_at_end(&def, &record(StartedBy::Landing)));
}

#[test]
fn step_land_at_and_no_declaration_land_per_step() {
    let step = definition("[graph_edits]\nscope = \"own-subtree\"\n", None);
    assert!(!lands_at_end(&step, &record(StartedBy::Person)));
    let none = definition("", None);
    assert!(!lands_at_end(&none, &record(StartedBy::Lane)));
}

#[test]
fn a_rebalance_verify_node_lands_at_end_unless_a_landing_started_it() {
    let def = definition("", Some(REBALANCE_VERIFY));
    for started_by in [
        StartedBy::Person,
        StartedBy::TreeRun,
        StartedBy::Healer,
        StartedBy::Lane,
        StartedBy::Host,
    ] {
        assert!(lands_at_end(&def, &record(started_by)), "{started_by:?}");
    }
    assert!(!lands_at_end(&def, &record(StartedBy::Landing)));
    let other = definition("", Some("rebalance-analyze"));
    assert!(!lands_at_end(&other, &record(StartedBy::Person)));
}
