//! Tests of built-in start gates: a built-in that asks a question before a try starts holds the
//! key on a `person_only` gate until a person approves exactly that question, every new try asks
//! again, a cancel fails the key for good, and the gate survives a reload. Logs live in temporary
//! directories; the built-in is a fake that records its starts and finishes when told.

use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use bongos_workflow_model::record::{EndState, parse_log, start_gate_approved};
use bongos_workflow_model::{Event, Failure, FailureReason, Limits, NodeKey, parse, replay};
use serde_json::json;
use tempfile::TempDir;

use crate::builtin_nodes::{BuiltinNode, BuiltinNodes, BuiltinStart};
use crate::gate_policy::{FixedGateRules, GateRules};
use crate::lifecycle::BY_PERSON;
use crate::runtime::fake::FakeRunner;
use crate::runtime::{EVENTS_FILE, Finish, RunSpec, Runtime, RuntimeError};

pub(crate) const POSTED: &str = r#"
schema = 1
name = "posted"
start = "post"

[nodes.post]
kind = "program"
use = "post"
output = { link = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

const QUESTION: &str = "Post this to #team?\n\nThe build is green.";

/// A built-in that asks `question` (when set) before each try and finishes only when told.
#[derive(Default)]
pub(crate) struct FakePost {
    question: Mutex<Option<String>>,
    lifted: Mutex<bool>,
    /// Refuses where it would ask when the project's switch is on, as the Slack post does.
    refuses: Mutex<bool>,
    started: Mutex<Vec<(String, NodeKey, u32)>>,
    finishes: Mutex<Vec<Finish>>,
}

impl FakePost {
    pub(crate) fn asking(question: &str) -> Arc<Self> {
        let node = Self::default();
        *node.question.lock().unwrap() = Some(question.to_string());
        Arc::new(node)
    }

    fn ask(&self, question: &str) {
        *self.question.lock().unwrap() = Some(question.to_string());
    }

    /// What a channel allowed since the question was asked does: the gate is lifted and the
    /// built-in has nothing left to ask.
    fn lift(&self) {
        *self.lifted.lock().unwrap() = true;
        *self.question.lock().unwrap() = None;
    }

    pub(crate) fn starts(&self) -> usize {
        self.started.lock().unwrap().len()
    }

    /// Finishes the last started try with `outcome`.
    fn finish(&self, outcome: Result<serde_json::Value, Failure>) {
        let (run, key, try_number) = self.started.lock().unwrap().last().cloned().unwrap();
        let mut finish = Finish::ok(run, key, try_number, json!(null));
        finish.outcome = outcome;
        self.finishes.lock().unwrap().push(finish);
    }
}

impl BuiltinNode for FakePost {
    fn start_gate(&self, start: &BuiltinStart<'_>) -> Option<String> {
        if start.unattended_approvals && *self.refuses.lock().unwrap() {
            return None;
        }
        self.question.lock().unwrap().clone()
    }

    fn start_gate_lifted(&self, start: &BuiltinStart<'_>) -> bool {
        *self.lifted.lock().unwrap()
            || (start.unattended_approvals && *self.refuses.lock().unwrap())
    }

    fn start(&self, start: BuiltinStart<'_>) -> Result<(), Failure> {
        if start.unattended_approvals
            && *self.refuses.lock().unwrap()
            && self.question.lock().unwrap().is_some()
        {
            return Err(Failure::new(
                FailureReason::PostNotSent,
                Some(start.key.clone()),
                "refused by the switch",
            ));
        }
        self.started.lock().unwrap().push((
            start.run.to_string(),
            start.key.clone(),
            start.try_number,
        ));
        Ok(())
    }

    fn poll(&self) -> Vec<Finish> {
        std::mem::take(&mut *self.finishes.lock().unwrap())
    }

    fn stop(&self, _tries: &[(String, NodeKey)]) {}
}

fn run_id() -> String {
    "01890a5d-ac96-774b-bcce-b30200000001".to_string()
}

fn spec(root: &Path) -> RunSpec {
    RunSpec {
        id: run_id(),
        definition: parse(POSTED).unwrap(),
        attempt_dir: root.join(format!("runs/{}/attempts/1", run_id())),
        loop_bound: 5,
    }
}

fn key() -> NodeKey {
    NodeKey::new("post", 1)
}

fn runtime(node: &Arc<FakePost>) -> Runtime<FakeRunner> {
    let builtins = BuiltinNodes::default();
    builtins.insert("post", node.clone());
    let mut runtime = Runtime::new(Limits::default(), FakeRunner::new());
    runtime.set_builtins(builtins);
    runtime
}

fn gates_opened(runtime: &Runtime<FakeRunner>) -> Vec<Event> {
    runtime
        .events(&run_id())
        .unwrap()
        .iter()
        .filter(|event| matches!(event, Event::GateOpened { .. }))
        .cloned()
        .collect()
}

fn opened(question: &str) -> Event {
    Event::GateOpened {
        key: key(),
        question: question.to_string(),
        person_only: true,
    }
}

fn approve(runtime: &mut Runtime<FakeRunner>) -> Result<(), RuntimeError> {
    runtime.close_gate(&run_id(), key(), BY_PERSON, None, None)
}

fn log_events(root: &Path) -> Vec<Event> {
    let bytes = fs::read(spec(root).attempt_dir.join(EVENTS_FILE)).unwrap();
    parse_log(bytes).unwrap().events
}

#[test]
fn a_start_gate_builtin_with_a_question_opens_one_gate_and_does_not_start() {
    let temp = TempDir::new().unwrap();
    let node = FakePost::asking(QUESTION);
    let mut runtime = runtime(&node);
    runtime.add(spec(temp.path())).unwrap();
    runtime.tick();
    runtime.tick();

    assert_eq!(node.starts(), 0);
    assert_eq!(gates_opened(&runtime), [opened(QUESTION)]);
    let state = runtime.state(&run_id()).unwrap();
    assert!(state.person_only_gates.contains(&key()));
    assert!(state.running.is_empty());
    assert!(runtime.in_flight(&run_id()).is_empty());
    // The gate is in the log with its flag, so a reload reads it as a start gate.
    assert!(log_events(temp.path()).contains(&opened(QUESTION)));
}

#[test]
fn a_start_gate_builtin_without_a_question_starts_at_once() {
    let temp = TempDir::new().unwrap();
    let node = Arc::new(FakePost::default());
    let mut runtime = runtime(&node);
    runtime.add(spec(temp.path())).unwrap();
    runtime.tick();

    assert_eq!(node.starts(), 1);
    assert!(gates_opened(&runtime).is_empty());
}

fn refusing_runtime(node: &Arc<FakePost>, switch_on: bool) -> Runtime<FakeRunner> {
    *node.refuses.lock().unwrap() = true;
    let mut runtime = runtime(node);
    let source = FixedGateRules::new(GateRules::Read(Vec::new()));
    source.set_unattended(switch_on.then_some("c0ffee"));
    runtime.set_gate_rules(Box::new(source));
    runtime
}

#[test]
fn a_start_gate_a_person_approved_still_starts_when_the_switch_is_on() {
    let temp = TempDir::new().unwrap();
    let node = FakePost::asking(QUESTION);
    let mut runtime = refusing_runtime(&node, false);
    runtime.add(spec(temp.path())).unwrap();
    runtime.tick();
    approve(&mut runtime).unwrap();
    // The switch turns on between the approval and the start.
    let source = FixedGateRules::new(GateRules::Read(Vec::new()));
    source.set_unattended(Some("c0ffee"));
    runtime.set_gate_rules(Box::new(source));
    runtime.tick();
    assert_eq!(node.starts(), 1);
    assert_eq!(gates_opened(&runtime).len(), 1);
}

#[test]
fn a_start_gate_nobody_approved_with_the_switch_on_fails_with_no_gate() {
    let temp = TempDir::new().unwrap();
    let node = FakePost::asking(QUESTION);
    let mut runtime = refusing_runtime(&node, true);
    runtime.add(spec(temp.path())).unwrap();
    runtime.tick();
    runtime.tick();
    assert_eq!(node.starts(), 0);
    assert!(gates_opened(&runtime).is_empty());
    let (end, failure) = runtime.state(&run_id()).unwrap().ended.unwrap();
    assert_eq!(end, EndState::Failed);
    assert_eq!(failure.unwrap().reason, FailureReason::PostNotSent);
}

#[test]
fn an_open_start_gate_is_lifted_when_the_switch_turns_on_and_the_key_fails() {
    let temp = TempDir::new().unwrap();
    let node = FakePost::asking(QUESTION);
    let mut runtime = refusing_runtime(&node, false);
    runtime.add(spec(temp.path())).unwrap();
    runtime.tick();
    assert_eq!(gates_opened(&runtime).len(), 1);
    let source = FixedGateRules::new(GateRules::Read(Vec::new()));
    source.set_unattended(Some("c0ffee"));
    runtime.set_gate_rules(Box::new(source));
    for _ in 0..4 {
        runtime.tick();
    }
    assert_eq!(node.starts(), 0);
    let state = runtime.state(&run_id()).unwrap();
    assert!(state.open_gates.is_empty());
    let (end, failure) = state.ended.unwrap();
    assert_eq!(end, EndState::Failed);
    assert_eq!(failure.unwrap().reason, FailureReason::PostNotSent);
}

#[test]
fn a_start_gate_approved_starts_the_key_once_and_a_second_approval_is_refused() {
    let temp = TempDir::new().unwrap();
    let node = FakePost::asking(QUESTION);
    let mut runtime = runtime(&node);
    runtime.add(spec(temp.path())).unwrap();
    runtime.tick();

    approve(&mut runtime).unwrap();
    runtime.tick();
    runtime.tick();
    assert_eq!(node.starts(), 1);
    assert_eq!(gates_opened(&runtime).len(), 1);
    assert_eq!(
        approve(&mut runtime),
        Err(RuntimeError::NoGate(key())),
        "the gate is spent"
    );

    node.finish(Ok(json!({ "link": "https://example.invalid/p1" })));
    runtime.tick();
    let state = runtime.state(&run_id()).unwrap();
    assert_eq!(state.ended, Some((EndState::Succeeded, None)));
    assert_eq!(node.starts(), 1);
}

#[test]
fn a_start_gate_with_a_changed_question_after_approval_asks_again() {
    let temp = TempDir::new().unwrap();
    let node = FakePost::asking(QUESTION);
    let mut runtime = runtime(&node);
    runtime.add(spec(temp.path())).unwrap();
    runtime.tick();
    approve(&mut runtime).unwrap();

    // The text changed between the approval and the start: the approval was for other text.
    node.ask("Post this to #team?\n\nThe build is red.");
    runtime.tick();
    assert_eq!(node.starts(), 0);
    assert_eq!(
        gates_opened(&runtime),
        [
            opened(QUESTION),
            opened("Post this to #team?\n\nThe build is red.")
        ]
    );
}

#[test]
fn a_start_gate_asks_again_for_every_new_try() {
    let temp = TempDir::new().unwrap();
    let node = FakePost::asking(QUESTION);
    let mut runtime = runtime(&node);
    runtime.add(spec(temp.path())).unwrap();
    runtime.tick();
    approve(&mut runtime).unwrap();
    runtime.tick();
    assert_eq!(node.starts(), 1);

    // A retried failure: the next try asks again with the same question.
    node.finish(Err(Failure::new(
        FailureReason::ServiceUnavailable,
        Some(key()),
        "slack is down",
    )));
    runtime.tick();
    assert_eq!(node.starts(), 1);
    assert_eq!(gates_opened(&runtime).len(), 2);
    approve(&mut runtime).unwrap();
    runtime.tick();
    assert_eq!(node.starts(), 2);
}

#[test]
fn a_start_gate_cancelled_fails_the_key_with_gate_cancelled_and_is_not_retried() {
    let temp = TempDir::new().unwrap();
    let node = FakePost::asking(QUESTION);
    let mut runtime = runtime(&node);
    runtime.add(spec(temp.path())).unwrap();
    runtime.tick();

    runtime.cancel_gate(&run_id(), key()).unwrap();
    runtime.tick();
    runtime.tick();
    assert_eq!(node.starts(), 0);
    assert_eq!(gates_opened(&runtime).len(), 1, "no new gate: not retried");
    let state = runtime.state(&run_id()).unwrap();
    assert!(state.open_gates.is_empty());
    assert_eq!(
        state
            .last_finish(&key())
            .unwrap()
            .failure
            .as_ref()
            .unwrap()
            .reason,
        FailureReason::GateCancelled
    );
    let (end, failure) = state.ended.unwrap();
    assert_eq!(end, EndState::Failed);
    assert_eq!(failure.unwrap().reason, FailureReason::GateCancelled);
    // Cancelling again finds no start gate.
    assert_eq!(
        runtime.cancel_gate(&run_id(), key()),
        Err(RuntimeError::NoGate(key()))
    );
}

#[test]
fn a_start_gate_refuses_an_edit_or_a_revision_and_stays_open() {
    let temp = TempDir::new().unwrap();
    let node = FakePost::asking(QUESTION);
    let mut runtime = runtime(&node);
    runtime.add(spec(temp.path())).unwrap();
    runtime.tick();

    let edit = runtime.close_gate(
        &run_id(),
        key(),
        BY_PERSON,
        Some(json!({ "text": "other" })),
        None,
    );
    let revise = runtime.close_gate(
        &run_id(),
        key(),
        BY_PERSON,
        None,
        Some("say it nicer".to_string()),
    );
    assert!(matches!(edit, Err(RuntimeError::StartGate(_))), "{edit:?}");
    assert!(
        matches!(revise, Err(RuntimeError::StartGate(_))),
        "{revise:?}"
    );
    runtime.tick();
    assert_eq!(node.starts(), 0);
    assert!(
        runtime
            .state(&run_id())
            .unwrap()
            .open_gates
            .contains_key(&key())
    );
}

#[test]
fn a_start_gate_open_at_a_reload_stays_open_and_the_key_does_not_start() {
    let temp = TempDir::new().unwrap();
    let node = FakePost::asking(QUESTION);
    let mut crashed = runtime(&node);
    crashed.add(spec(temp.path())).unwrap();
    crashed.tick();
    drop(crashed);

    let mut loaded = runtime(&node);
    loaded.load(spec(temp.path())).unwrap();
    loaded.tick();
    loaded.tick();
    assert_eq!(node.starts(), 0);
    assert_eq!(gates_opened(&loaded), [opened(QUESTION)]);
    let state = loaded.state(&run_id()).unwrap();
    assert_eq!(
        state.open_gates.get(&key()).map(String::as_str),
        Some(QUESTION)
    );
    assert!(state.person_only_gates.contains(&key()));

    approve(&mut loaded).unwrap();
    loaded.tick();
    assert_eq!(node.starts(), 1);
}

#[test]
fn a_start_gate_closed_before_a_crash_starts_the_key_once_after_the_reload() {
    let temp = TempDir::new().unwrap();
    let node = FakePost::asking(QUESTION);
    let mut crashed = runtime(&node);
    crashed.add(spec(temp.path())).unwrap();
    crashed.tick();
    // The crash comes after the approval's `GateClosed` and before the start.
    approve(&mut crashed).unwrap();
    drop(crashed);

    let mut loaded = runtime(&node);
    loaded.load(spec(temp.path())).unwrap();
    loaded.tick();
    loaded.tick();
    assert_eq!(node.starts(), 1);
    assert_eq!(gates_opened(&loaded).len(), 1);
}

#[test]
fn a_start_gate_spent_by_a_start_before_a_crash_asks_again_for_the_next_try() {
    let events = vec![
        Event::Created,
        opened(QUESTION),
        Event::GateClosed {
            key: key(),
            by: BY_PERSON.to_string(),
            edit: None,
            comment: None,
        },
    ];
    assert!(start_gate_approved(&events, &key(), QUESTION, BY_PERSON));
    assert!(!start_gate_approved(&events, &key(), "other", BY_PERSON));
    assert!(!start_gate_approved(&events, &key(), QUESTION, "lane"));
    let mut spent = events.clone();
    spent.push(Event::NodeStarted {
        key: key(),
        try_number: 1,
        pid: 0,
        pid_start_time: 0,
    });
    assert!(!start_gate_approved(&spent, &key(), QUESTION, BY_PERSON));
    // A static gate closed by a person is no approval of a start gate.
    let static_gate = vec![
        Event::GateOpened {
            key: key(),
            question: QUESTION.to_string(),
            person_only: false,
        },
        events[2].clone(),
    ];
    assert!(!start_gate_approved(
        &static_gate,
        &key(),
        QUESTION,
        BY_PERSON
    ));
    assert!(replay(&spent).open_gates.is_empty());
}

#[test]
fn a_start_gate_old_log_without_the_person_only_field_replays_as_a_static_gate() {
    let line = r#"{"event":"GateOpened","key":{"node":"post","pass":1},"question":"Go?"}"#;
    let event: Event = serde_json::from_str(line).unwrap();
    assert_eq!(
        event,
        Event::GateOpened {
            key: key(),
            question: "Go?".to_string(),
            person_only: false,
        }
    );
    let state = replay(&[Event::Created, event.clone()]);
    assert_eq!(
        state.open_gates.get(&key()).map(String::as_str),
        Some("Go?")
    );
    assert!(state.person_only_gates.is_empty());
    // A gate that is not a start gate is written as before, without the field.
    assert!(!event.to_line().contains("person_only"));
    assert!(opened("Go?").to_line().contains("\"person_only\":true"));
}

#[test]
fn a_start_gate_refuses_a_cli_peers_approve_or_revise_and_passes_a_windows_approve() {
    use crate::lifecycle::{PERSON_ONLY_REFUSAL, refuse_unattested};

    let temp = TempDir::new().unwrap();
    let node = FakePost::asking(QUESTION);
    let mut runtime = runtime(&node);
    runtime.add(spec(temp.path())).unwrap();
    runtime.tick();

    // `Approve` and `Revise` from the command line (`remote::execute` checks both before they
    // close the gate) are refused before anything is written.
    let state = runtime.state(&run_id()).unwrap();
    let refusal = refuse_unattested(&state, &key(), false).unwrap_err();
    assert_eq!(
        refusal.to_string(),
        "approving a Slack post needs a person at a bongos window"
    );
    assert_eq!(refusal.message, PERSON_ONLY_REFUSAL);
    runtime.tick();
    assert_eq!(node.starts(), 0);
    assert!(
        runtime
            .state(&run_id())
            .unwrap()
            .open_gates
            .contains_key(&key())
    );

    // A window speaks for a person: its approve passes and the key starts.
    let state = runtime.state(&run_id()).unwrap();
    refuse_unattested(&state, &key(), true).unwrap();
    approve(&mut runtime).unwrap();
    runtime.tick();
    assert_eq!(node.starts(), 1);

    // A gate that is not a start gate is the verb's business, from any peer.
    let static_gate = replay(&[
        Event::Created,
        Event::GateOpened {
            key: key(),
            question: QUESTION.to_string(),
            person_only: false,
        },
    ]);
    refuse_unattested(&static_gate, &key(), false).unwrap();
}

#[test]
fn a_start_gate_post_not_sent_fails_the_key_without_asking_again() {
    let temp = TempDir::new().unwrap();
    let node = FakePost::asking(QUESTION);
    let mut runtime = runtime(&node);
    runtime.add(spec(temp.path())).unwrap();
    runtime.tick();
    approve(&mut runtime).unwrap();
    runtime.tick();
    node.finish(Err(Failure::new(
        FailureReason::PostNotSent,
        Some(key()),
        "the post may not have been sent",
    )));
    runtime.tick();
    runtime.tick();

    assert_eq!(node.starts(), 1);
    assert_eq!(
        gates_opened(&runtime).len(),
        1,
        "no new try, so no new gate"
    );
    let (end, failure) = runtime.state(&run_id()).unwrap().ended.unwrap();
    assert_eq!(end, EndState::Failed);
    assert_eq!(failure.unwrap().reason, FailureReason::PostNotSent);
}

/// Approves the open start gate, starts the try and fails it with `reason`, until the run
/// ends failed.
fn fail_until_ended(runtime: &mut Runtime<FakeRunner>, node: &FakePost, reason: FailureReason) {
    for _ in 0..20 {
        if runtime.state(&run_id()).unwrap().ended.is_some() {
            return;
        }
        approve(runtime).unwrap();
        runtime.tick();
        node.finish(Err(Failure::new(reason, Some(key()), "it failed")));
        runtime.tick();
        runtime.tick();
    }
    panic!("the run never ended");
}

/// A retry step on a failed run reopens it on the key's start gate; the approval starts the try.
fn rerun_approve_and_start(runtime: &mut Runtime<FakeRunner>, node: &FakePost) {
    let starts = node.starts();
    let gates = gates_opened(runtime).len();
    runtime.rerun(&run_id(), key()).unwrap();
    runtime.tick();
    assert_eq!(
        node.starts(),
        starts,
        "the retry step asks before it starts"
    );
    assert_eq!(gates_opened(runtime).len(), gates + 1);
    let state = runtime.state(&run_id()).unwrap();
    assert_eq!(state.ended, None, "the retry step reopens the run");
    assert!(state.person_only_gates.contains(&key()));

    approve(runtime).unwrap();
    runtime.tick();
    runtime.tick();
    assert_eq!(node.starts(), starts + 1, "the approval starts the key");
    let state = runtime.state(&run_id()).unwrap();
    assert_eq!(state.ended, None);
    assert!(state.running.contains_key(&key()));

    node.finish(Ok(json!({ "link": "https://example.invalid/p1" })));
    runtime.tick();
    let state = runtime.state(&run_id()).unwrap();
    assert_eq!(state.ended, Some((EndState::Succeeded, None)));
    assert_eq!(node.starts(), starts + 1);
}

#[test]
fn a_start_gate_retry_step_after_post_not_sent_starts_the_key_once_approved() {
    let temp = TempDir::new().unwrap();
    let node = FakePost::asking(QUESTION);
    let mut runtime = runtime(&node);
    runtime.add(spec(temp.path())).unwrap();
    runtime.tick();
    fail_until_ended(&mut runtime, &node, FailureReason::PostNotSent);
    assert_eq!(node.starts(), 1, "post not sent is never retried by itself");

    rerun_approve_and_start(&mut runtime, &node);
}

#[test]
fn a_start_gate_retry_step_after_the_retries_ran_out_starts_the_key_once_approved() {
    let temp = TempDir::new().unwrap();
    let node = FakePost::asking(QUESTION);
    let mut runtime = runtime(&node);
    runtime.add(spec(temp.path())).unwrap();
    runtime.tick();
    fail_until_ended(&mut runtime, &node, FailureReason::ServiceUnavailable);
    assert!(
        node.starts() > 1,
        "a service outage is retried until the budget runs out"
    );

    rerun_approve_and_start(&mut runtime, &node);
}

/// How many tries a fresh run of the key starts before a service outage on every try ends it:
/// the first try and the node's automatic retries.
fn tries_in_a_full_budget() -> usize {
    let temp = TempDir::new().unwrap();
    let node = FakePost::asking(QUESTION);
    let mut runtime = runtime(&node);
    runtime.add(spec(temp.path())).unwrap();
    runtime.tick();
    fail_until_ended(&mut runtime, &node, FailureReason::ServiceUnavailable);
    node.starts()
}

/// Reruns the key of a failed run and fails every new try with a service outage until the run
/// ends again; the tries the rerun started.
fn rerun_and_fail_until_ended(runtime: &mut Runtime<FakeRunner>, node: &FakePost) -> usize {
    let starts = node.starts();
    runtime.rerun(&run_id(), key()).unwrap();
    runtime.tick();
    fail_until_ended(runtime, node, FailureReason::ServiceUnavailable);
    node.starts() - starts
}

#[test]
fn a_start_gate_rerun_after_the_retries_ran_out_gets_the_full_retry_budget_again() {
    let full = tries_in_a_full_budget();
    assert!(full > 1, "a service outage is retried");

    let temp = TempDir::new().unwrap();
    let node = FakePost::asking(QUESTION);
    let mut runtime = runtime(&node);
    runtime.add(spec(temp.path())).unwrap();
    runtime.tick();
    fail_until_ended(&mut runtime, &node, FailureReason::ServiceUnavailable);
    assert_eq!(node.starts(), full);

    assert_eq!(
        rerun_and_fail_until_ended(&mut runtime, &node),
        full,
        "the spent budget is not carried into the rerun"
    );
    // A second rerun starts from a full budget too.
    assert_eq!(rerun_and_fail_until_ended(&mut runtime, &node), full);
}

#[test]
fn a_start_gate_rerun_after_a_cancelled_gate_gets_the_full_retry_budget() {
    let full = tries_in_a_full_budget();

    let temp = TempDir::new().unwrap();
    let node = FakePost::asking(QUESTION);
    let mut runtime = runtime(&node);
    runtime.add(spec(temp.path())).unwrap();
    runtime.tick();
    runtime.cancel_gate(&run_id(), key()).unwrap();
    runtime.tick();
    assert_eq!(
        runtime.state(&run_id()).unwrap().ended.unwrap().0,
        EndState::Failed
    );

    assert_eq!(
        rerun_and_fail_until_ended(&mut runtime, &node),
        full,
        "the cancelled try is not counted against the rerun"
    );

    // The rerun's own start gate cancelled, then a rerun again: still the full budget.
    runtime.rerun(&run_id(), key()).unwrap();
    runtime.tick();
    runtime.cancel_gate(&run_id(), key()).unwrap();
    runtime.tick();
    let (end, failure) = runtime.state(&run_id()).unwrap().ended.unwrap();
    assert_eq!(end, EndState::Failed);
    assert_eq!(failure.unwrap().reason, FailureReason::GateCancelled);
    assert_eq!(rerun_and_fail_until_ended(&mut runtime, &node), full);
}

#[test]
fn a_start_gate_closed_leaves_a_static_gate_on_the_same_key_unapproved() {
    let gated = POSTED.replace(
        "use = \"post\"",
        "use = \"post\"\ngate = { when = \"before\", question = \"Go ahead?\" }",
    );
    let definition = parse(&gated).unwrap();
    let closed = Event::GateClosed {
        key: key(),
        by: BY_PERSON.to_string(),
        edit: None,
        comment: None,
    };
    let state = replay(&[Event::Created, opened(QUESTION), closed]);
    assert!(state.open_gates.is_empty());
    let plan = bongos_workflow_model::scheduler::plan(&definition, &state, &Limits::default());
    assert_eq!(
        plan.gates_to_open,
        [key()],
        "the node's own gate still asks"
    );
    assert!(plan.ready.is_empty());
}

fn lifted_closes(runtime: &Runtime<FakeRunner>) -> usize {
    runtime
        .events(&run_id())
        .unwrap()
        .iter()
        .filter(|event| {
            matches!(event, Event::GateClosed { by, .. } if by == crate::runtime::BY_LIFTED)
        })
        .count()
}

#[test]
fn a_start_gate_the_builtin_lifts_closes_by_itself_and_the_key_starts_without_an_answer() {
    let temp = TempDir::new().unwrap();
    let node = FakePost::asking(QUESTION);
    let mut runtime = runtime(&node);
    runtime.add(spec(temp.path())).unwrap();
    runtime.tick();
    assert_eq!(node.starts(), 0);
    assert!(
        runtime
            .state(&run_id())
            .unwrap()
            .open_gates
            .contains_key(&key())
    );

    node.lift();
    runtime.tick();
    runtime.tick();
    assert_eq!(lifted_closes(&runtime), 1);
    assert!(runtime.state(&run_id()).unwrap().open_gates.is_empty());
    assert_eq!(node.starts(), 1, "the key starts as if it never asked");
    assert_eq!(gates_opened(&runtime).len(), 1, "it does not ask again");
}

#[test]
fn a_start_gate_the_builtin_does_not_lift_stays_open_across_ticks() {
    let temp = TempDir::new().unwrap();
    let node = FakePost::asking(QUESTION);
    let mut runtime = runtime(&node);
    runtime.add(spec(temp.path())).unwrap();
    runtime.tick();
    runtime.tick();
    runtime.tick();

    assert_eq!(lifted_closes(&runtime), 0);
    assert_eq!(node.starts(), 0);
    assert!(
        runtime
            .state(&run_id())
            .unwrap()
            .open_gates
            .contains_key(&key())
    );
}

#[test]
fn a_static_gate_is_not_lifted_even_when_the_builtin_says_lifted() {
    let gated = POSTED.replace(
        "use = \"post\"",
        "use = \"post\"\ngate = { when = \"before\", question = \"Go ahead?\" }",
    );
    let temp = TempDir::new().unwrap();
    let node = Arc::new(FakePost::default());
    node.lift();
    let mut runtime = runtime(&node);
    let mut spec = spec(temp.path());
    spec.definition = parse(&gated).unwrap();
    runtime.add(spec).unwrap();
    runtime.tick();
    runtime.tick();

    let state = runtime.state(&run_id()).unwrap();
    assert!(state.open_gates.contains_key(&key()));
    assert!(state.person_only_gates.is_empty());
    assert_eq!(lifted_closes(&runtime), 0);
    assert_eq!(node.starts(), 0);
}
