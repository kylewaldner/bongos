//! Tests of the routing node keys (`tier`, `step_kind`, `risk`) and of the `NodeRouted` event and
//! its replay into `RunState::routed`. The names are synthetic.

use crate::definition::{Risk, StepKind, parse};
use crate::record::{Event, NodeKey, Route, parse_log, replay};

const ROUTED: &str = r#"
schema = 1
name = "routed"
start = "work"

[nodes.work]
kind = "agent"
tier = "auto"
step_kind = "edit_code"
risk = "high"
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[nodes.plain]
kind = "agent"
model = "m-plain"
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

fn route(tier: &str) -> Route {
    Route {
        tier: tier.to_string(),
        runner: "r-one".to_string(),
        model: Some("m-light".to_string()),
        effort: None,
        rule: "rule-a".to_string(),
        escalated_from: None,
    }
}

#[test]
fn routing_node_keys_parse() {
    let definition = parse(ROUTED).unwrap();
    let work = definition.node("work").unwrap();
    assert_eq!(work.tier.as_ref().unwrap().value, "auto");
    assert_eq!(work.step_kind.as_ref().unwrap().value, StepKind::EditCode);
    assert_eq!(work.risk.as_ref().unwrap().value, Risk::High);
    let plain = definition.node("plain").unwrap();
    assert!(plain.tier.is_none() && plain.step_kind.is_none() && plain.risk.is_none());
    assert_eq!(plain.settings.model.as_deref(), Some("m-plain"));
    assert!(definition.warnings().is_empty());
}

#[test]
fn bad_routing_values_are_problems() {
    let bad_kind = ROUTED.replace("edit_code", "paint");
    assert!(parse(&bad_kind).is_err());
    let bad_risk = ROUTED.replace("\"high\"", "\"extreme\"");
    assert!(parse(&bad_risk).is_err());
}

#[test]
fn node_routed_reads_back_and_replays_in_order() {
    let key = NodeKey::new("work", 1);
    let events = vec![
        Event::Created,
        Event::NodeRouted {
            key: key.clone(),
            route: route("light"),
            commit: "c0ffee".to_string(),
            effort_dropped: false,
        },
        Event::NodeRouted {
            key: key.clone(),
            route: Route {
                escalated_from: Some("light".to_string()),
                ..route("heavy")
            },
            commit: "c0ffee".to_string(),
            effort_dropped: true,
        },
    ];
    let text: String = events
        .iter()
        .map(|event| format!("{}\n", serde_json::to_string(event).unwrap()))
        .collect();
    let parsed = parse_log(text.as_bytes()).unwrap().events;
    assert_eq!(parsed, events);
    let state = replay(&parsed);
    let tries = &state.routed[&key];
    assert_eq!(tries.len(), 2);
    assert_eq!(tries[0].route.tier, "light");
    assert_eq!(tries[1].route.escalated_from.as_deref(), Some("light"));
    assert!(tries[1].effort_dropped);
    assert_eq!(replay(&parsed), state);
}
