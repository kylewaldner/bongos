//! The tool-call policy's proof and consents over the runtime and its scripted runner: a try
//! whose stream has a call with no hook line, the tally each policy try records, and an
//! `ask_once` question answered yes. Each run in a fresh temporary directory, no process and no
//! sleep.

use bongos_unattended_model::enforcement::{Proof, StreamToolUse, Tally};
use bongos_unattended_model::policy::Mode;
use bongos_workflow_model::record::EndState;
use bongos_workflow_model::{
    Event, FailureClass, FailureReason, Limits, NodeKey, PolicyCounts, RunState, parse,
};
use serde_json::json;
use tempfile::TempDir;

use crate::runtime::fake::FakeRunner;
use crate::runtime::{RunSpec, Runtime};

const SINGLE: &str = r#"
schema = 1
name = "single"
start = "work"

[nodes.work]
kind = "agent"
prompt = "p"
retries = 0
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

const RUN: &str = "01890a5d-ac96-774b-bcce-b30200000013";

fn work() -> NodeKey {
    NodeKey::new("work", 1)
}

struct Bench {
    temp: TempDir,
    runtime: Runtime<FakeRunner>,
}

impl Bench {
    /// A writer's runtime with `unattended_runs.enabled` on, over the scripted runner.
    fn new() -> Self {
        let mut runner = FakeRunner::new();
        runner.auto_finish = true;
        runner.resumable = true;
        runner.session("work", "sess-work-0013");
        let mut runtime = Runtime::new(Limits::default(), runner);
        runtime.set_env_waits(true);
        Self {
            temp: TempDir::new().unwrap(),
            runtime,
        }
    }

    fn proof(&mut self, try_number: u32, proof: Proof) {
        self.runtime
            .runner_mut()
            .policy_proofs
            .insert(("work".to_string(), try_number), proof);
    }

    fn add(&mut self, unattended: bool) {
        self.runtime
            .add(RunSpec {
                id: RUN.to_string(),
                definition: parse(SINGLE).unwrap(),
                attempt_dir: self.temp.path().join("runs/1/attempts/1"),
                loop_bound: 10,
            })
            .unwrap();
        self.runtime.set_unattended(RUN, unattended);
    }

    fn settle(&mut self) {
        for _ in 0..12 {
            self.runtime.tick();
        }
    }

    fn state(&self) -> RunState {
        self.runtime.state(RUN).unwrap()
    }

    fn events(&self) -> Vec<Event> {
        self.runtime.events(RUN).unwrap().to_vec()
    }
}

fn proof(mode: Mode, unpaired: Vec<StreamToolUse>, tally: Tally) -> Proof {
    Proof {
        mode,
        tally,
        unpaired,
        file_problem: None,
    }
}

fn bash_without_line() -> Vec<StreamToolUse> {
    vec![StreamToolUse {
        id: Some("toolu_7".to_string()),
        name: "Bash".to_string(),
        child: false,
        ran: true,
    }]
}

#[test]
fn a_usage_limited_try_with_a_call_without_a_hook_line_fails_policy_unenforced_in_enforce_mode() {
    let mut bench = Bench::new();
    bench
        .runtime
        .runner_mut()
        .limit("work", 1, Some("2026-03-04T06:00:00Z"))
        .script("work", json!({ "summary": "done" }));
    bench.proof(
        1,
        proof(Mode::Enforce, bash_without_line(), Tally::default()),
    );
    bench.add(true);
    bench.settle();
    let events = bench.events();
    let first = events
        .iter()
        .find_map(|event| match event {
            Event::NodeFinished {
                try_number: 1,
                failure,
                ..
            } => Some(failure.clone()),
            _ => None,
        })
        .unwrap();
    // The resumed session's proof would read only its own stream: the call is not carried
    // behind the limit's wait, the try fails here and waits for a person.
    let first = first.unwrap();
    assert_eq!(first.reason, FailureReason::PolicyUnenforced);
    assert_eq!(
        first.detail,
        "tool Bash ran with no policy hook line (tool use toolu_7)"
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Event::UsageLimited { .. })),
        "{events:?}"
    );
    let due = bench.runtime.env_waits_due(RUN);
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].1.reason, FailureReason::PolicyUnenforced);
}

#[test]
fn a_usage_limited_try_with_a_call_without_a_hook_line_keeps_its_usage_limit_in_audit_mode() {
    let mut bench = Bench::new();
    bench
        .runtime
        .runner_mut()
        .limit("work", 1, Some("2026-03-04T06:00:00Z"))
        .script("work", json!({ "summary": "done" }));
    bench.proof(1, proof(Mode::Audit, bash_without_line(), Tally::default()));
    bench.add(true);
    bench.settle();
    let events = bench.events();
    assert!(
        events.iter().any(|event| matches!(
            event,
            Event::UsageLimited { resets_at: Some(at), .. } if at == "2026-03-04T06:00:00Z"
        )),
        "{events:?}"
    );
}

#[test]
fn a_try_the_policy_stopped_still_fails_for_a_call_without_a_hook_line_and_is_blocked() {
    let mut bench = Bench::new();
    bench
        .runtime
        .runner_mut()
        .script("work", json!({ "summary": "done" }));
    let stopped = Tally {
        stopped: 1,
        ..Tally::default()
    };
    bench.proof(1, proof(Mode::Enforce, bash_without_line(), stopped));
    bench.runtime.runner_mut().policy_stops.insert(
        ("work".to_string(), 1),
        "secret pattern 1 matched".to_string(),
    );
    bench.add(true);
    bench.settle();
    let state = bench.state();
    let finished = state
        .finished
        .iter()
        .find(|finished| finished.key == work() && finished.try_number == 1)
        .unwrap();
    // The stop count comes from the agent-writable log: it never hides the unenforced call.
    let failure = finished.failure.as_ref().unwrap();
    assert_eq!(failure.reason, FailureReason::PolicyUnenforced);
    assert_eq!(
        failure.detail,
        "tool Bash ran with no policy hook line (tool use toolu_7)"
    );
    // And the stop still blocks the try.
    assert!(
        bench
            .events()
            .iter()
            .any(|event| matches!(event, Event::Blocked { key, .. } if *key == work())),
        "{:?}",
        bench.events()
    );
}

#[test]
fn a_tool_use_with_no_hook_line_fails_the_step_policy_unenforced_in_enforce_mode() {
    let mut bench = Bench::new();
    bench
        .runtime
        .runner_mut()
        .script("work", json!({ "summary": "done" }));
    bench.proof(
        1,
        proof(Mode::Enforce, bash_without_line(), Tally::default()),
    );
    bench.add(true);
    bench.settle();

    let state = bench.state();
    let finished = state.last_finish(&work()).unwrap();
    let failure = finished.failure.as_ref().unwrap();
    assert_eq!(failure.reason, FailureReason::PolicyUnenforced);
    assert_eq!(failure.class, FailureClass::Environment);
    assert_eq!(
        failure.detail,
        "tool Bash ran with no policy hook line (tool use toolu_7)"
    );
    assert!(
        finished.result.is_none(),
        "the result of an unenforced try is dropped"
    );
    // An environment failure waits for a person instead of failing the run.
    assert!(state.ended.is_none());
    let due = bench.runtime.env_waits_due(RUN);
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].1.reason, FailureReason::PolicyUnenforced);
}

#[test]
fn in_audit_mode_a_tool_use_with_no_hook_line_is_only_logged() {
    let mut bench = Bench::new();
    bench
        .runtime
        .runner_mut()
        .script("work", json!({ "summary": "done" }));
    bench.proof(1, proof(Mode::Audit, bash_without_line(), Tally::default()));
    bench.add(true);
    bench.settle();
    let state = bench.state();
    assert!(state.last_finish(&work()).unwrap().succeeded());
    assert!(matches!(state.ended, Some((EndState::Succeeded, _))));
}

#[test]
fn each_policy_try_records_its_tally_and_it_replays() {
    let mut bench = Bench::new();
    bench
        .runtime
        .runner_mut()
        .script("work", json!({ "summary": "done" }));
    let tally = Tally {
        refused: 3,
        counted: 41,
        stopped: 0,
        ..Tally::default()
    };
    bench.proof(1, proof(Mode::Enforce, Vec::new(), tally));
    bench.add(true);
    bench.settle();
    let events = bench.events();
    let at = events
        .iter()
        .position(|event| matches!(event, Event::PolicyTally { .. }))
        .unwrap();
    assert_eq!(
        events[at],
        Event::PolicyTally {
            key: work(),
            refused: 3,
            counted: 41,
            stopped: 0,
            asked: Vec::new(),
        }
    );
    // Right after the try's finish.
    assert!(matches!(events[at - 1], Event::NodeFinished { .. }));
    let state = bench.state();
    assert_eq!(
        state.policy_tallies[&work()],
        PolicyCounts {
            refused: 3,
            counted: 41,
            stopped: 0,
            tries: 1,
        }
    );
    assert_eq!(bongos_workflow_model::replay(&events), state);
}

#[test]
fn a_try_under_no_policy_records_no_tally() {
    let mut bench = Bench::new();
    bench
        .runtime
        .runner_mut()
        .script("work", json!({ "summary": "done" }));
    bench.add(true);
    bench.settle();
    assert!(
        !bench
            .events()
            .iter()
            .any(|event| matches!(event, Event::PolicyTally { .. }))
    );
}

fn ask_once_question() -> serde_json::Value {
    json!({
        "summary": "asked",
        "bongos_question": {
            "question": "May I run deploy for this run (ask-deploy)?",
            "options": ["yes", "no"],
            "why": "the policy asks once per run",
        },
    })
}

fn asked_tally() -> Tally {
    Tally {
        refused: 1,
        asked: vec!["ask-deploy".to_string()],
        ..Tally::default()
    }
}

#[test]
fn a_yes_to_an_ask_once_question_writes_the_consent_of_the_run() {
    let mut bench = Bench::new();
    bench
        .runtime
        .runner_mut()
        .script_next("work", ask_once_question())
        .script("work", json!({ "summary": "done" }));
    bench.proof(1, proof(Mode::Enforce, Vec::new(), asked_tally()));
    bench.add(false);
    bench.settle();
    let state = bench.state();
    assert!(
        state.questions.contains_key(&work()),
        "the question is held"
    );
    assert_eq!(state.policy_asked[&work()], vec!["ask-deploy".to_string()]);
    assert!(state.policy_consents.is_empty());

    bench.runtime.answer(RUN, &work(), "yes", "kyle").unwrap();
    let events = bench.events();
    let consent = events
        .iter()
        .position(|event| matches!(event, Event::PolicyConsented { .. }))
        .unwrap();
    assert_eq!(
        events[consent],
        Event::PolicyConsented {
            key: work(),
            rule: "ask-deploy".to_string(),
            by: "kyle".to_string(),
        }
    );
    // The consent is written before the answer that resumes the step.
    assert!(matches!(
        events[consent + 1],
        Event::QuestionAnswered { .. }
    ));
    bench.settle();
    let state = bench.state();
    assert!(state.policy_consents.contains("ask-deploy"));
    assert!(matches!(state.ended, Some((EndState::Succeeded, _))));
}

#[test]
fn another_answer_to_an_ask_once_question_consents_to_nothing() {
    let mut bench = Bench::new();
    bench
        .runtime
        .runner_mut()
        .script_next("work", ask_once_question())
        .script("work", json!({ "summary": "done" }));
    bench.proof(1, proof(Mode::Enforce, Vec::new(), asked_tally()));
    bench.add(false);
    bench.settle();
    bench
        .runtime
        .answer(RUN, &work(), "no, skip the deploy", "kyle")
        .unwrap();
    bench.settle();
    assert!(bench.state().policy_consents.is_empty());
    assert!(
        !bench
            .events()
            .iter()
            .any(|event| matches!(event, Event::PolicyConsented { .. }))
    );
}

#[test]
fn a_yes_to_a_later_question_does_not_consent_to_what_an_earlier_try_asked() {
    let mut bench = Bench::new();
    let other = json!({
        "summary": "asked",
        "bongos_question": { "question": "Shall I also round the totals?", "options": ["yes", "no"] },
    });
    bench
        .runtime
        .runner_mut()
        .script_next("work", ask_once_question())
        .script_next("work", other)
        .script("work", json!({ "summary": "done" }));
    // Only the first try asked for consent; the second recorded no tally.
    bench.proof(1, proof(Mode::Enforce, Vec::new(), asked_tally()));
    bench.add(false);
    bench.settle();
    bench
        .runtime
        .answer(RUN, &work(), "no, skip the deploy", "kyle")
        .unwrap();
    bench.settle();
    let state = bench.state();
    assert!(
        state.questions.contains_key(&work()),
        "the second question is held"
    );
    assert!(!state.policy_asked.contains_key(&work()));
    bench.runtime.answer(RUN, &work(), "yes", "kyle").unwrap();
    bench.settle();
    assert!(bench.state().policy_consents.is_empty());
    assert!(
        !bench
            .events()
            .iter()
            .any(|event| matches!(event, Event::PolicyConsented { .. }))
    );
}

#[test]
fn a_program_step_is_never_judged_by_the_tool_call_policy() {
    // A program's try directory has a `policy.json` of its own (the sandbox's): no proof is
    // asked of it, even when one could be read there.
    let mut bench = Bench::new();
    bench
        .runtime
        .runner_mut()
        .script("work", json!({ "summary": "done" }));
    bench.proof(
        1,
        proof(Mode::Enforce, bash_without_line(), Tally::default()),
    );
    bench
        .runtime
        .add(RunSpec {
            id: RUN.to_string(),
            definition: parse(
                &SINGLE.replace("kind = \"agent\"\nprompt = \"p\"", "kind = \"program\""),
            )
            .unwrap(),
            attempt_dir: bench.temp.path().join("runs/1/attempts/1"),
            loop_bound: 10,
        })
        .unwrap();
    bench.runtime.set_unattended(RUN, true);
    bench.settle();
    let state = bench.state();
    assert!(state.last_finish(&work()).unwrap().succeeded());
    assert!(
        !bench
            .events()
            .iter()
            .any(|event| matches!(event, Event::PolicyTally { .. }))
    );
}
