use std::fs;
use std::path::Path;

use bongos_project_repo_model::hosted_approvals::unattended_line;
use bongos_workflow_model::record::{EndState, parse_log};
use bongos_workflow_model::{Event, FailureReason, replay};
use serde_json::json;
use tempfile::TempDir;

use crate::gate_policy::{
    BY_POLICY, DEPLOY_NOT_CONFIRMED, FixedGateRules, GateFacts, GateRule, GateRules,
    UNATTENDED_REASON,
};
use crate::runtime::fake::FakeRunner;
use crate::runtime::{EVENTS_FILE, RunBinding, RunSetup, Runtime, Settlement};
use crate::runtime_tests::{CHECKED_FAN, SINGLE, run_id, runtime, spec};
use crate::task_link::{
    self, DEPLOY_GATE, DEPLOY_QUESTION, MERGE_GATE, MERGE_QUESTION, REFUSED_GATE, TODO_GATE,
    TODO_MOVED, gate_key,
};
use crate::worktrees::{RunWorktree, TaskCheckout};

fn check_result(verdict: &str) -> serde_json::Value {
    json!({
        "verdict": verdict,
        "failing": [],
        "scope": "changed files",
        "evidence": [],
        "summary": "",
    })
}

fn held_nodes(runtime: &Runtime<FakeRunner>) -> Vec<String> {
    let state = runtime.state(&run_id(1)).unwrap();
    state.held.keys().map(|key| key.node.clone()).collect()
}

#[test]
fn checks_without_a_verdict_in_two_branches_hold_the_run_one_at_a_time() {
    let temp = TempDir::new().unwrap();
    let mut runner = FakeRunner::new();
    runner.auto_finish = true;
    runner
        .script("lint", check_result("no_verdict"))
        .script("test", check_result("no_verdict"));
    let mut runtime = runtime(runner);
    runtime.add(spec(temp.path(), 1, CHECKED_FAN)).unwrap();
    for _ in 0..5 {
        runtime.tick();
    }
    // Both checks came up without a verdict; the run is held on the first.
    assert_eq!(held_nodes(&runtime), ["lint"]);
    assert_eq!(runtime.state(&run_id(1)).unwrap().ended, None);
    assert_eq!(
        runtime.runner().started.len(),
        3,
        "a held run starts nothing"
    );

    // A resume reruns only the held check; the other's recorded result then holds the run.
    runtime.runner_mut().script("lint", check_result("pass"));
    assert_eq!(runtime.resume(&run_id(1)).unwrap().len(), 1);
    for _ in 0..5 {
        runtime.tick();
    }
    assert_eq!(held_nodes(&runtime), ["test"]);
    assert_eq!(runtime.runner().started.len(), 4);

    runtime.runner_mut().script("test", check_result("pass"));
    assert_eq!(runtime.resume(&run_id(1)).unwrap().len(), 1);
    for _ in 0..5 {
        runtime.tick();
    }
    let state = runtime.state(&run_id(1)).unwrap();
    assert_eq!(state.ended, Some((EndState::Succeeded, None)));
    assert!(state.held.is_empty());
    let started: Vec<&str> = runtime
        .runner()
        .started
        .iter()
        .map(|(_, key)| key.node.as_str())
        .collect();
    assert_eq!(started, ["split", "lint", "test", "lint", "test", "gather"]);
}

// The run-end gates under unattended approvals: a run held at its succeeded end is settled with
// the wait the engine would open, and the run's project switched on (or not) through the gate
// source.

const UNATTENDED_AT: &str = "0123456789abcdef0123";

fn end_facts() -> GateFacts {
    GateFacts {
        workflow: "single".to_string(),
        layer: "project".to_string(),
        definition_hash: "hash-of-the-attempt".to_string(),
        repository: None,
    }
}

fn end_binding(root: &Path) -> RunBinding {
    RunBinding {
        workflow: "single".to_string(),
        task_id: "task-1".to_string(),
        task_dir: root.to_path_buf(),
        run_dir: root.to_path_buf(),
        attempt_dir: root.join("attempt"),
        worktree: RunWorktree {
            git_dir: root.join(".git"),
            run_dir: root.to_path_buf(),
            path: root.join("run"),
            branch: "run".to_string(),
        },
        checkout: TaskCheckout {
            slug: "task".to_string(),
            worktree: Some(root.to_path_buf()),
            branch: Some("task".to_string()),
        },
        inputs: Vec::new(),
        setup: RunSetup {
            gate: Some(end_facts()),
            ..RunSetup::default()
        },
    }
}

/// A runtime holding run 1 of `SINGLE` at its succeeded end, its gate rules from `source`.
fn held_at_end(root: &Path, source: &FixedGateRules) -> Runtime<FakeRunner> {
    let mut runner = FakeRunner::new();
    runner.auto_finish = true;
    let mut runtime = runtime(runner);
    runtime.hold_success(true);
    runtime.set_gate_rules(Box::new(source.clone()));
    runtime.add(spec(root, 1, SINGLE)).unwrap();
    runtime.bind(&run_id(1), end_binding(root));
    let mut settling = Vec::new();
    for _ in 0..4 {
        runtime.tick();
        settling.extend(runtime.take_settling());
    }
    assert_eq!(settling, [run_id(1)], "held at its end");
    runtime
}

fn unattended_source(rules: GateRules) -> FixedGateRules {
    let source = FixedGateRules::new(rules);
    source.set_unattended(Some(UNATTENDED_AT));
    source
}

fn wait(gate: &str, question: &str) -> Settlement {
    Settlement::Wait {
        key: gate_key(gate),
        question: question.to_string(),
    }
}

fn run_end_gates() -> [(&'static str, &'static str); 4] {
    [
        (MERGE_GATE, MERGE_QUESTION),
        (TODO_GATE, TODO_MOVED),
        (DEPLOY_GATE, DEPLOY_QUESTION),
        (REFUSED_GATE, "login cannot ship before api is Done"),
    ]
}

fn end_log(root: &Path) -> Vec<Event> {
    parse_log(fs::read(end_log_path(root)).unwrap())
        .unwrap()
        .events
}

fn end_log_path(root: &Path) -> std::path::PathBuf {
    spec(root, 1, SINGLE).attempt_dir.join(EVENTS_FILE)
}

#[test]
fn unattended_closes_the_merge_and_todo_gates_in_one_write_and_offers_the_end_again() {
    for (gate, question) in [(MERGE_GATE, MERGE_QUESTION), (TODO_GATE, TODO_MOVED)] {
        let temp = TempDir::new().unwrap();
        let source = unattended_source(GateRules::Read(Vec::new()));
        let mut runtime = held_at_end(temp.path(), &source);
        let before = runtime.events(&run_id(1)).unwrap().len();
        runtime.settle(&run_id(1), wait(gate, question)).unwrap();

        let events = runtime.events(&run_id(1)).unwrap()[before..].to_vec();
        assert_eq!(events.len(), 3, "{gate}: {events:?}");
        assert!(matches!(&events[0], Event::GateOpened { key, .. } if *key == gate_key(gate)));
        assert!(matches!(
            &events[1],
            Event::GateClosed { key, by, comment, .. }
                if *key == gate_key(gate)
                    && by == BY_POLICY
                    && comment.as_deref() == Some(unattended_line(UNATTENDED_AT).as_str())
        ));
        let state = runtime.state(&run_id(1)).unwrap();
        assert!(state.open_gates.is_empty(), "{gate}");
        assert!(task_link::approved(&state, gate), "{gate}");
        assert_eq!(state.decisions.len(), 1, "{gate}");
        let decision = &state.decisions[0];
        assert_eq!(decision.key, gate_key(gate));
        assert_eq!(decision.decision.question, question);
        assert_eq!(decision.decision.default, "approve");
        assert_eq!(decision.decision.why, UNATTENDED_REASON);
        // One write: the log replays to the same state.
        assert_eq!(replay(&end_log(temp.path())), state, "{gate}");

        // The scheduler offers the end again, as after a person's approval.
        let mut settling = Vec::new();
        for _ in 0..3 {
            runtime.tick();
            settling.extend(runtime.take_settling());
        }
        assert_eq!(settling, [run_id(1)], "{gate}");
        assert!(runtime.state(&run_id(1)).unwrap().ended.is_none());
    }
}

#[test]
fn unattended_ends_the_run_failed_instead_of_opening_refused_or_deploy() {
    let refusal = "login cannot ship before api is Done";
    for (gate, question, reason, detail) in [
        (
            REFUSED_GATE,
            refusal,
            FailureReason::UnfinishedWork,
            refusal,
        ),
        (
            DEPLOY_GATE,
            DEPLOY_QUESTION,
            FailureReason::ClaimNotVerified,
            DEPLOY_NOT_CONFIRMED,
        ),
    ] {
        let temp = TempDir::new().unwrap();
        let source = unattended_source(GateRules::Read(Vec::new()));
        let mut runtime = held_at_end(temp.path(), &source);
        runtime.settle(&run_id(1), wait(gate, question)).unwrap();
        let state = runtime.state(&run_id(1)).unwrap();
        assert!(state.open_gates.is_empty(), "{gate}");
        assert!(state.closed_gates.is_empty(), "{gate}");
        assert!(state.decisions.is_empty(), "{gate}");
        let (end, failure) = state.ended.clone().unwrap();
        assert_eq!(end, EndState::Failed, "{gate}");
        let failure = failure.unwrap();
        assert_eq!(failure.reason, reason, "{gate}");
        assert_eq!(failure.detail, detail, "{gate}");
        runtime.tick();
        assert!(
            runtime.take_settling().is_empty(),
            "{gate}: never settled again"
        );
    }
}

#[test]
fn unattended_off_or_unread_rules_leave_every_run_end_gate_asking() {
    let off = FixedGateRules::new(GateRules::Read(Vec::new()));
    for (name, source) in [
        ("nothing set", off),
        (
            "unread",
            unattended_source(GateRules::Unread("broken".to_string())),
        ),
        ("off", unattended_source(GateRules::Off)),
    ] {
        for (gate, question) in run_end_gates() {
            let temp = TempDir::new().unwrap();
            let mut runtime = held_at_end(temp.path(), &source);
            runtime.settle(&run_id(1), wait(gate, question)).unwrap();
            let state = runtime.state(&run_id(1)).unwrap();
            assert_eq!(
                state.open_gates.get(&gate_key(gate)).map(String::as_str),
                Some(question),
                "{name} {gate}"
            );
            assert!(state.closed_gates.is_empty(), "{name} {gate}");
            assert!(state.decisions.is_empty(), "{name} {gate}");
            assert!(state.ended.is_none(), "{name} {gate}");
        }
    }
}

#[test]
fn an_ask_rule_naming_a_run_end_gate_keeps_it_asking_with_unattended_on() {
    for (gate, question) in run_end_gates() {
        let rule = GateRule {
            workflow: "single".to_string(),
            layer: "project".to_string(),
            hash: "hash-of-the-attempt".to_string(),
            node: gate.to_string(),
            repository: None,
            ask: true,
        };
        let temp = TempDir::new().unwrap();
        let source = unattended_source(GateRules::Read(vec![rule]));
        let mut runtime = held_at_end(temp.path(), &source);
        runtime.settle(&run_id(1), wait(gate, question)).unwrap();
        let state = runtime.state(&run_id(1)).unwrap();
        assert!(state.open_gates.contains_key(&gate_key(gate)), "{gate}");
        assert!(state.decisions.is_empty(), "{gate}");
        assert!(state.ended.is_none(), "{gate}");
    }
}

#[test]
fn a_log_cut_after_an_unattended_run_end_open_replays_as_a_gate_that_asks() {
    let temp = TempDir::new().unwrap();
    let source = unattended_source(GateRules::Read(Vec::new()));
    {
        let mut runtime = held_at_end(temp.path(), &source);
        runtime
            .settle(&run_id(1), wait(MERGE_GATE, MERGE_QUESTION))
            .unwrap();
        runtime.quit();
    }
    // Cut the log inside the close, as a write torn by a crash would leave it.
    let path = end_log_path(temp.path());
    let text = fs::read_to_string(&path).unwrap();
    let close = text.rfind("GateClosed").unwrap();
    let line_start = text[..close].rfind('\n').map_or(0, |at| at + 1);
    let line_len = text[line_start..].find('\n').unwrap();
    fs::write(&path, &text[..line_start + line_len / 2]).unwrap();
    assert!(matches!(
        end_log(temp.path()).last(),
        Some(Event::GateOpened { .. })
    ));

    let mut relaunched = runtime(FakeRunner::new());
    relaunched.hold_success(true);
    relaunched.set_gate_rules(Box::new(source));
    relaunched.load(spec(temp.path(), 1, SINGLE)).unwrap();
    relaunched.bind(&run_id(1), end_binding(temp.path()));
    relaunched.tick();
    relaunched.tick();
    let state = relaunched.state(&run_id(1)).unwrap();
    assert_eq!(
        state
            .open_gates
            .get(&gate_key(MERGE_GATE))
            .map(String::as_str),
        Some(MERGE_QUESTION)
    );
    assert!(state.closed_gates.is_empty());
    assert!(state.decisions.is_empty());
    // Nothing settles it while the gate is open: it waits on a person.
    assert!(
        relaunched
            .settle(&run_id(1), wait(MERGE_GATE, MERGE_QUESTION))
            .is_err()
    );
}
