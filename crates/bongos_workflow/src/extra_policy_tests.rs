//! The rules and forced modes other features add to a step's tool-call policy
//! ([`crate::tool_policy::ExtraPolicyRules`]): added rules join after the node's own, a forced
//! `enforce` wins over an audit layer, turns the policy on while the setting is off and drops the
//! run's consents, and a forced audit is never honored. Each test works in a fresh temporary
//! directory.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::rc::Rc;

use bongos_unattended_model::policy::{Action, Match, Mode, Rule};
use bongos_workflow_model::record::StartedBy;
use bongos_workflow_model::{FailureReason, NodeKey, RunState, parse};
use gpui::{App, TestAppContext};
use tempfile::TempDir;

use crate::dispatch_tests::binding;
use crate::runtime::{NodeStart, RunBinding};
use crate::tool_policy::{
    ExtraPolicies, ExtraPolicyRules, ExtraRuleSource, ExtraRunPolicy, PolicyInputs, PolicyRun,
    step_policy_with,
};

const RUN: &str = "run-1";

const FLOW: &str = r#"
schema = 1
name = "flow"
start = "work"

[nodes.work]
kind = "agent"
prompt = "work.md"
output = { done = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

const AUDIT_POLICY: &str = r#"
mode = "audit"

[[rules]]
id = "ask-deploy"
match = { command = ["deploy"] }
action = "ask_once"
message = "deploying needs a person"
"#;

struct World {
    _root: TempDir,
    binding: RunBinding,
    definitions: PathBuf,
}

fn world(policy: &str) -> World {
    let root = TempDir::new().unwrap();
    let binding = binding(root.path(), "flow");
    let definitions = root.path().join("project/definitions");
    fs::create_dir_all(definitions.join("policy")).unwrap();
    fs::write(definitions.join("policy/default.toml"), policy).unwrap();
    World {
        _root: root,
        binding,
        definitions,
    }
}

impl World {
    fn inputs(&self, enabled: bool) -> PolicyInputs {
        PolicyInputs {
            enabled,
            definitions: BTreeMap::from([(RUN.to_string(), self.definitions.clone())]),
            hook_program: Some(PathBuf::from("/opt/bongos/bongos")),
            ..PolicyInputs::default()
        }
    }

    fn heal_binding(&self) -> RunBinding {
        let mut heal = self.binding.clone();
        heal.setup.facts.started_by = Some(StartedBy::Healer);
        heal
    }
}

fn added_rule() -> Rule {
    Rule {
        id: "added".to_string(),
        matcher: Match {
            tool: Some("Bash".to_string()),
            ..Match::default()
        },
        action: Action::Refuse,
        message: "no shell here".to_string(),
        source: "test".to_string(),
    }
}

fn extra(forced_mode: Option<Mode>) -> ExtraPolicies {
    ExtraPolicies {
        sources: true,
        runs: BTreeMap::from([(
            RUN.to_string(),
            ExtraRunPolicy {
                forced_mode,
                nodes: BTreeMap::from([("work".to_string(), vec![added_rule()])]),
            },
        )]),
    }
}

fn start<'a>(
    definition: &'a bongos_workflow_model::Definition,
    key: &'a NodeKey,
    state: &'a RunState,
    binding: &'a RunBinding,
) -> NodeStart<'a> {
    NodeStart {
        run: RUN,
        definition,
        key,
        try_number: 1,
        state,
        budget_left_usd: None,
        binding: Some(binding),
        grant: None,
        resume: None,
        reply: None,
        routed: None,
        frozen: None,
    }
}

#[test]
fn added_rules_join_after_the_nodes_own() {
    let world = world(AUDIT_POLICY);
    let definition = parse(FLOW).unwrap();
    let key = NodeKey::new("work", 1);
    let state = RunState::default();
    let node = start(&definition, &key, &state, &world.binding);
    let plain = step_policy_with(
        &node,
        &world.binding,
        &world.inputs(true),
        &ExtraPolicies::default(),
        Some("claude"),
    )
    .unwrap()
    .unwrap();
    let added = step_policy_with(
        &node,
        &world.binding,
        &world.inputs(true),
        &extra(None),
        Some("claude"),
    )
    .unwrap()
    .unwrap();
    // Every rule of the node stays, in its place, and the added one comes after them.
    assert_eq!(added.rules()[..plain.rules().len()], *plain.rules());
    assert_eq!(added.rules().last(), Some(&added_rule()));
    // With no forced mode the layered mode holds.
    assert_eq!(added.mode(), Mode::Audit);
}

#[test]
fn a_forced_enforce_wins_over_an_audit_project_and_drops_the_consents() {
    let world = world(AUDIT_POLICY);
    let definition = parse(FLOW).unwrap();
    let key = NodeKey::new("work", 1);
    let mut state = RunState::default();
    state.policy_consents.insert("ask-deploy".to_string());
    let heal = world.heal_binding();
    let node = start(&definition, &key, &state, &heal);
    let policy = step_policy_with(
        &node,
        &heal,
        &world.inputs(true),
        &extra(Some(Mode::Enforce)),
        Some("claude"),
    )
    .unwrap()
    .unwrap();
    assert_eq!(policy.mode(), Mode::Enforce);
    assert!(policy.file.consent.is_empty());
}

#[test]
fn a_forced_run_takes_the_policy_while_the_setting_is_off() {
    let world = world(AUDIT_POLICY);
    let definition = parse(FLOW).unwrap();
    let key = NodeKey::new("work", 1);
    let state = RunState::default();
    let heal = world.heal_binding();
    let node = start(&definition, &key, &state, &heal);
    let off = world.inputs(false);
    let policy = step_policy_with(
        &node,
        &heal,
        &off,
        &extra(Some(Mode::Enforce)),
        Some("claude"),
    )
    .unwrap()
    .unwrap();
    assert_eq!(policy.mode(), Mode::Enforce);
    assert!(policy.rules().contains(&added_rule()));
    // Unforced, the setting being off still means no policy.
    let node = start(&definition, &key, &state, &world.binding);
    assert_eq!(
        step_policy_with(&node, &world.binding, &off, &extra(None), Some("claude")),
        Ok(None)
    );
}

#[test]
fn a_forced_audit_is_never_honored() {
    let world = world("");
    let definition = parse(FLOW).unwrap();
    let key = NodeKey::new("work", 1);
    let state = RunState::default();
    let node = start(&definition, &key, &state, &world.binding);
    let policy = step_policy_with(
        &node,
        &world.binding,
        &world.inputs(true),
        &extra(Some(Mode::Audit)),
        Some("claude"),
    )
    .unwrap()
    .unwrap();
    assert_eq!(policy.mode(), Mode::Enforce);
    // Nor does it turn the policy on while the setting is off.
    assert_eq!(
        step_policy_with(
            &node,
            &world.binding,
            &world.inputs(false),
            &extra(Some(Mode::Audit)),
            Some("claude"),
        ),
        Ok(None)
    );
}

#[test]
fn a_heal_run_whose_additions_were_not_read_refuses_its_start() {
    let world = world("");
    let definition = parse(FLOW).unwrap();
    let key = NodeKey::new("work", 1);
    let state = RunState::default();
    let heal = world.heal_binding();
    let node = start(&definition, &key, &state, &heal);
    let unread = ExtraPolicies {
        sources: true,
        runs: BTreeMap::new(),
    };
    let failure =
        step_policy_with(&node, &heal, &world.inputs(false), &unread, Some("claude")).unwrap_err();
    assert_eq!(failure.reason, FailureReason::PolicyUnenforced);
}

#[test]
fn a_lane_run_whose_additions_were_not_read_refuses_its_start() {
    let world = world("");
    let definition = parse(FLOW).unwrap();
    let key = NodeKey::new("work", 1);
    let state = RunState::default();
    let unread = ExtraPolicies {
        sources: true,
        runs: BTreeMap::new(),
    };
    let mut lane = world.binding.clone();
    lane.setup.facts.started_by = Some(StartedBy::Lane);
    let node = start(&definition, &key, &state, &lane);
    let failure =
        step_policy_with(&node, &lane, &world.inputs(false), &unread, Some("claude")).unwrap_err();
    assert_eq!(failure.reason, FailureReason::PolicyUnenforced);
    // With no source registered, nothing is waited for.
    assert_eq!(
        step_policy_with(
            &node,
            &lane,
            &world.inputs(false),
            &ExtraPolicies::default(),
            Some("claude")
        ),
        Ok(None)
    );
}

#[test]
fn a_run_whose_starter_is_not_known_and_whose_additions_were_not_read_refuses_its_start() {
    let world = world("");
    let definition = parse(FLOW).unwrap();
    let key = NodeKey::new("work", 1);
    let state = RunState::default();
    let unread = ExtraPolicies {
        sources: true,
        runs: BTreeMap::new(),
    };
    let mut unknown = world.binding.clone();
    unknown.setup.facts.started_by = None;
    let node = start(&definition, &key, &state, &unknown);
    let failure = step_policy_with(
        &node,
        &unknown,
        &world.inputs(false),
        &unread,
        Some("claude"),
    )
    .unwrap_err();
    assert_eq!(failure.reason, FailureReason::PolicyUnenforced);
    // A run a person started has nothing added to wait for.
    let mut person = world.binding.clone();
    person.setup.facts.started_by = Some(StartedBy::Person);
    let node = start(&definition, &key, &state, &person);
    assert_eq!(
        step_policy_with(
            &node,
            &person,
            &world.inputs(false),
            &unread,
            Some("claude")
        ),
        Ok(None)
    );
    // With no source registered, nothing is waited for either.
    let node = start(&definition, &key, &state, &unknown);
    assert_eq!(
        step_policy_with(
            &node,
            &unknown,
            &world.inputs(false),
            &ExtraPolicies::default(),
            Some("claude")
        ),
        Ok(None)
    );
}

struct Fixed {
    mode: Option<Mode>,
    node: &'static str,
}

impl ExtraRuleSource for Fixed {
    fn rules(&self, _run: &PolicyRun, node: &str, _cx: &App) -> Vec<Rule> {
        if node == self.node {
            vec![added_rule()]
        } else {
            Vec::new()
        }
    }

    fn forced_mode(&self, _run: &PolicyRun, _cx: &App) -> Option<Mode> {
        self.mode
    }
}

#[gpui::test]
fn the_registered_sources_add_rules_and_only_an_enforce_mode(cx: &mut TestAppContext) {
    let run = PolicyRun {
        id: RUN.to_string(),
        started_by: Some(StartedBy::Person),
        working_copy: None,
        test_mode: false,
    };
    let nodes = ["work".to_string(), "check".to_string()];
    assert!(!cx.update(|cx| ExtraPolicyRules::any(cx)));
    cx.update(|cx| {
        ExtraPolicyRules::register(
            Rc::new(Fixed {
                mode: Some(Mode::Audit),
                node: "work",
            }),
            cx,
        )
    });
    let extra = cx.update(|cx| ExtraPolicyRules::of_run(&run, &nodes, cx));
    assert_eq!(extra.forced_mode, None);
    assert_eq!(
        extra.nodes,
        BTreeMap::from([("work".to_string(), vec![added_rule()])])
    );
    cx.update(|cx| {
        ExtraPolicyRules::register(
            Rc::new(Fixed {
                mode: Some(Mode::Enforce),
                node: "check",
            }),
            cx,
        )
    });
    let extra = cx.update(|cx| ExtraPolicyRules::of_run(&run, &nodes, cx));
    assert!(cx.update(|cx| ExtraPolicyRules::any(cx)));
    assert_eq!(extra.forced_mode, Some(Mode::Enforce));
    assert_eq!(extra.nodes.len(), 2);
}
