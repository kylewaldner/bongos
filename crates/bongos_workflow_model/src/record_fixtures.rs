//! Shared event-log fixtures for tests and the `test-support` feature.

use serde_json::json;

use crate::failure::{Failure, FailureReason};
use crate::record::*;

pub fn key(node: &str) -> NodeKey {
    NodeKey::new(node, 1)
}

pub fn started(key: &NodeKey, try_number: u32) -> Event {
    Event::NodeStarted {
        key: key.clone(),
        try_number,
        pid: 4000 + try_number,
        pid_start_time: 123_456,
    }
}

pub fn finished(key: &NodeKey, try_number: u32, result: serde_json::Value, cost: f64) -> Event {
    Event::NodeFinished {
        key: key.clone(),
        try_number,
        result: Some(result),
        failure: None,
        cost_usd: cost,
        turns: Some(3),
        elapsed_ms: 1500,
        session_id: Some("session-1".to_string()),
        confinement_refusals: Vec::new(),
        tokens: None,
        stop: Default::default(),
    }
}

pub fn failed(key: &NodeKey, try_number: u32, reason: FailureReason) -> Event {
    Event::NodeFinished {
        key: key.clone(),
        try_number,
        result: None,
        failure: Some(Failure::new(reason, Some(key.clone()), "exit 2")),
        cost_usd: 0.25,
        turns: None,
        elapsed_ms: 10,
        session_id: None,
        confinement_refusals: Vec::new(),
        tokens: None,
        stop: Default::default(),
    }
}

pub fn every_event() -> Vec<Event> {
    let plan = key("plan");
    let branch = NodeKey::new("write", 2)
        .in_branch("plan", 0)
        .in_branch("items", 3);
    vec![
        Event::Created,
        Event::Queued,
        started(&plan, 1),
        finished(&plan, 1, json!({ "items": ["a", "b"] }), 0.5),
        failed(&branch, 2, FailureReason::AgentExitedNonzero),
        Event::GateOpened {
            key: plan.clone(),
            question: "Approve the plan?".to_string(),
            person_only: false,
        },
        Event::GateClosed {
            key: plan.clone(),
            by: "person".to_string(),
            edit: Some(json!({ "items": ["a"] })),
            comment: Some("one is enough".to_string()),
        },
        Event::BranchMerged {
            join: "collect".to_string(),
            branch: vec![("plan".to_string(), 0)],
            sha: "abc123".to_string(),
        },
        Event::RouteTaken {
            from: plan.clone(),
            to: "write".to_string(),
            pass: 2,
        },
        Event::Paused,
        Event::Halted,
        Event::Resumed,
        Event::Interrupted {
            keys: vec![plan.clone(), branch],
        },
        Event::Held {
            key: plan.clone(),
            failure: Failure::new(
                FailureReason::CheckNoVerdict,
                Some(plan.clone()),
                "tests: the runner crashed",
            ),
        },
        Event::ConsentAsked {
            key: plan.clone(),
            reason: "bwrap not found".to_string(),
        },
        Event::ConsentAnswered {
            allowed: true,
            by: "person".to_string(),
            at: "2026-01-02T03:04:05Z".to_string(),
        },
        Event::DefinitionReloaded { rev: 2 },
        Event::FanPlaced {
            fan: plan.clone(),
            request: "request-1".to_string(),
            keys: vec![NodeKey::new("write", 1).in_branch("plan", 0)],
        },
        Event::FanKept {
            fan: plan.clone(),
            reason: "no placement seam".to_string(),
        },
        Event::FanWidthChosen {
            fan: plan.clone(),
            width: 5,
            over: Some("items".to_string()),
        },
        Event::FanReturned {
            key: NodeKey::new("write", 1).in_branch("plan", 0),
            reason: "the host went away".to_string(),
            lost: true,
        },
        Event::Ended {
            state: EndState::Failed,
            failure: Some(Failure::new(
                FailureReason::NoRouteForResult,
                Some(plan),
                "verdict = maybe",
            )),
            note: None,
        },
        Event::Cancelled,
    ]
}
