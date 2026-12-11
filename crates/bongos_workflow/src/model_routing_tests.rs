//! Tests of model routing at a try's start: which tier a step lands on, escalation after a failed
//! round, and the effort a runner cannot take. Names of models are synthetic.

use std::sync::Arc;

use bongos_unattended_model::routing::RoutingTable;
use bongos_workflow_model::{Definition, NodeKey, RunState, parse};

use crate::model_routing::{LandedRouting, route_try};

const FLOW: &str = r#"
schema = 1
name = "flow"
start = "triage"

[nodes.triage]
kind = "agent"
model = "m-node"
step_kind = "triage"
prompt = "triage.md"
output = { why = { type = "text" } }
routes = [{ to = "edit" }]

[nodes.edit]
kind = "agent"
step_kind = "edit_code"
risk = "high"
prompt = "edit.md"
output = { why = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

const TABLE: &str = r#"
ceiling = "standard"
escalate = true

[tiers.light]
runner = "claude"
model = "m-light"

[tiers.standard]
runner = "claude"
model = "m-standard"
effort = "high"

[tiers.heavy]
runner = "claude"
model = "m-heavy"

[[rules]]
id = "cheap triage"
when = { step_kind = "triage" }
tier = "light"

[[rules]]
id = "risky edits"
when = { step_kind = "edit_code", risk = "high" }
tier = "standard"
"#;

fn landed(table: &str, commit: &str) -> LandedRouting {
    LandedRouting {
        table: Some(Arc::new(RoutingTable::parse(table).unwrap())),
        commit: commit.to_string(),
        defaults: Default::default(),
        tries: Default::default(),
    }
}

fn route(
    landed: &LandedRouting,
    definition: &Definition,
    node: &str,
    pass: u32,
    effort_supported: bool,
) -> bongos_workflow_model::RoutedTry {
    route_try(
        landed,
        definition,
        definition.node(node).unwrap(),
        &NodeKey::new(node, pass),
        &RunState::default(),
        &|_| effort_supported,
    )
}

#[test]
fn two_step_kinds_with_different_risk_route_to_different_tiers() {
    let definition = parse(FLOW).unwrap();
    let landed = landed(TABLE, "c1");
    let triage = route(&landed, &definition, "triage", 1, true);
    assert_eq!(triage.route.tier, "light");
    assert_eq!(triage.route.model.as_deref(), Some("m-light"));
    assert_eq!(triage.route.rule, "cheap triage");
    assert_eq!(triage.commit, "c1");
    let edit = route(&landed, &definition, "edit", 1, true);
    assert_eq!(edit.route.tier, "standard");
    assert_eq!(edit.route.model.as_deref(), Some("m-standard"));
    assert_eq!(edit.route.rule, "risky edits");
}

#[test]
fn no_table_runs_the_nodes_own_model() {
    let definition = parse(FLOW).unwrap();
    let none = LandedRouting::default();
    let triage = route(&none, &definition, "triage", 1, true);
    assert_eq!(triage.route.rule, "no routing table");
    assert_eq!(triage.route.tier, "");
    assert_eq!(triage.route.model.as_deref(), Some("m-node"));
    let edit = route(&none, &definition, "edit", 1, true);
    assert_eq!(edit.route.model, None);
}

#[test]
fn a_failed_round_moves_the_next_try_up_but_never_above_the_ceiling() {
    let definition = parse(FLOW).unwrap();
    let landed = landed(TABLE, "c1");
    let tiers: Vec<String> = (1..=4)
        .map(|pass| route(&landed, &definition, "triage", pass, true).route.tier)
        .collect();
    assert_eq!(tiers, ["light", "standard", "standard", "standard"]);
    let second = route(&landed, &definition, "triage", 2, true);
    assert_eq!(second.route.escalated_from.as_deref(), Some("light"));
}

#[test]
fn an_effort_the_runner_cannot_take_is_dropped_and_recorded() {
    let definition = parse(FLOW).unwrap();
    let landed = landed(TABLE, "c1");
    let dropped = route(&landed, &definition, "edit", 1, false);
    assert_eq!(dropped.route.effort.as_deref(), Some("high"));
    assert!(dropped.effort_dropped);
    let kept = route(&landed, &definition, "edit", 1, true);
    assert!(!kept.effort_dropped);
    // A tier with no effort drops nothing.
    let light = route(&landed, &definition, "triage", 1, false);
    assert!(!light.effort_dropped);
}

#[test]
fn a_new_commit_changes_the_model_of_the_next_try() {
    let definition = parse(FLOW).unwrap();
    let first = route(&landed(TABLE, "c1"), &definition, "triage", 1, true);
    let next_table = TABLE.replace("m-light", "m-light-2");
    let next = route(&landed(&next_table, "c2"), &definition, "triage", 1, true);
    assert_eq!(first.route.model.as_deref(), Some("m-light"));
    assert_eq!(next.route.model.as_deref(), Some("m-light-2"));
    assert_eq!(next.commit, "c2");
}
