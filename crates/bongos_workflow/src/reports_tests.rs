//! Questions, decisions and stops of unattended runs over the runtime and its scripted runner:
//! each run in a fresh temporary directory, no process and no sleep.

use bongos_workflow_model::{
    Attention, Event, FailureReason, Limits, NodeKey, ResumeWhy, RunState, parse,
};
use serde_json::json;
use tempfile::TempDir;

use crate::reports::{Deletions, UnattendedRules};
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

const LOOP: &str = r#"
schema = 1
name = "loop"
start = "test"

[nodes.test]
kind = "program"
output = { status = { type = "choice", values = ["pass", "fail"] } }
routes = [
  { when = { status = "pass" }, to = "done" },
  { when = { status = "fail" }, to = "fix", max_passes = 5 },
]

[nodes.fix]
kind = "agent"
output = { summary = { type = "text" } }
routes = [{ to = "test" }]

[ends.done]
kind = "success"
"#;

const RUN: &str = "01890a5d-ac96-774b-bcce-b30200000001";
const SESSION: &str = "sess-work-0001";

fn work() -> NodeKey {
    NodeKey::new("work", 1)
}

/// One writer's runtime with `unattended_runs.enabled` on, over the scripted runner.
struct Bench {
    temp: TempDir,
    runtime: Runtime<FakeRunner>,
}

impl Bench {
    fn new() -> Self {
        let mut runner = FakeRunner::new();
        runner.auto_finish = true;
        runner.resumable = true;
        runner.session("work", SESSION);
        let mut runtime = Runtime::new(Limits::default(), runner);
        runtime.set_env_waits(true);
        Self {
            temp: TempDir::new().unwrap(),
            runtime,
        }
    }

    fn runner(&mut self) -> &mut FakeRunner {
        self.runtime.runner_mut()
    }

    /// Adds the run, unattended or not.
    fn add(&mut self, text: &str, unattended: bool) {
        self.runtime
            .add(RunSpec {
                id: RUN.to_string(),
                definition: parse(text).unwrap(),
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

    /// The stop the run is blocked on, asserting it is blocked and not failed, holds no process
    /// and runs no try.
    fn blocked_on(&self) -> (NodeKey, bongos_workflow_model::StopItem) {
        let state = self.state();
        assert!(state.ended.is_none(), "a stop never fails the run");
        assert!(state.running.is_empty());
        assert!(self.runtime.runner().in_flight().is_empty());
        assert_eq!(state.blocked.len(), 1, "{:?}", state.blocked);
        let (key, stop) = state.blocked.iter().next().unwrap();
        (key.clone(), stop.clone())
    }
}

fn question(recommended: Option<&str>) -> serde_json::Value {
    let mut asked = json!({
        "question": "Which parser?",
        "options": ["nom", "pest"],
        "why": "both fit",
    });
    if let Some(recommended) = recommended {
        asked["recommended"] = json!(recommended);
    }
    json!({ "summary": "asked", "bongos_question": asked })
}

#[test]
fn an_unattended_question_records_a_decision_and_resumes_with_the_default() {
    let mut bench = Bench::new();
    bench
        .runner()
        .script_next("work", question(Some("pest")))
        .script("work", json!({ "summary": "done" }));
    bench.add(SINGLE, true);
    bench.settle();

    let state = bench.state();
    assert_eq!(state.decisions.len(), 1);
    let decision = &state.decisions[0].decision;
    assert_eq!(decision.question, "Which parser?");
    assert_eq!(decision.default, "pest");
    assert_eq!(decision.options, ["nom", "pest"]);
    assert!(
        state.questions.is_empty(),
        "an unattended agent never waits"
    );
    // The second try resumed the first's session told to take the default.
    let resumed = bench.runtime.runner().resumes.clone();
    assert_eq!(
        resumed,
        [(work(), None), (work(), Some(SESSION.to_string()))]
    );
    let replies = bench.runtime.runner().replies.clone();
    assert_eq!(
        replies[1].1.as_ref().map(|reply| reply.text.as_str()),
        Some("This run is unattended. Take `pest` and continue.")
    );
    assert!(bench.events().iter().any(|event| matches!(
        event,
        Event::SessionResumed { key, session_id, why: ResumeWhy::Decision, n: 1 }
            if *key == work() && session_id == SESSION
    )));
    assert!(matches!(
        state.ended,
        Some((bongos_workflow_model::record::EndState::Succeeded, _))
    ));
}

#[test]
fn unattended_decisions_are_recorded_and_the_first_option_is_the_default() {
    let mut bench = Bench::new();
    let mut result = question(None);
    result["bongos_decisions"] = json!([
        { "question": "Name the flag?", "options": ["--x", "--y"], "default": "--x", "why": "short" }
    ]);
    bench
        .runner()
        .script_next("work", result)
        .script("work", json!({ "summary": "done" }));
    bench.add(SINGLE, true);
    bench.settle();
    let state = bench.state();
    let defaults: Vec<&str> = state
        .decisions
        .iter()
        .map(|decision| decision.decision.default.as_str())
        .collect();
    assert_eq!(defaults, ["--x", "nom"]);
}

#[test]
fn a_question_with_no_default_and_too_many_questions_stop() {
    let mut bench = Bench::new();
    bench.runner().script(
        "work",
        json!({ "summary": "asked", "bongos_question": { "question": "Which?" } }),
    );
    bench.add(SINGLE, true);
    bench.settle();
    let (_, stop) = bench.blocked_on();
    assert_eq!(stop.id, "question-with-no-default");
    assert_eq!(stop.detail, "question with no default: Which?");

    let mut bench = Bench::new();
    bench.runtime.set_unattended_rules(UnattendedRules {
        max_questions_per_node: 2,
        ..UnattendedRules::default()
    });
    bench.runner().script("work", question(Some("nom")));
    bench.add(SINGLE, true);
    bench.settle();
    let (_, stop) = bench.blocked_on();
    assert_eq!(stop.id, "questions");
    assert_eq!(bench.state().decisions.len(), 2);
}

#[test]
fn an_attended_question_holds_with_no_process_and_its_answer_resumes_the_session() {
    let mut bench = Bench::new();
    bench
        .runner()
        .script_next("work", question(Some("pest")))
        .script("work", json!({ "summary": "done" }));
    // No window and no host: the runtime alone, as a headless writer runs it.
    bench.add(SINGLE, false);
    bench.settle();

    let state = bench.state();
    assert!(state.decisions.is_empty());
    assert_eq!(state.questions[&work()].question, "Which parser?");
    assert_eq!(
        state.attention(),
        Some(Attention::WaitingOnYou(
            "Waiting on you: question: Which parser?".to_string()
        ))
    );
    assert!(state.running.is_empty());
    assert!(bench.runtime.runner().in_flight().is_empty());
    assert_eq!(bench.runtime.sessions_in_flight(), 0);
    assert!(state.ended.is_none());
    assert_eq!(
        bench.runtime.runner().started.len(),
        1,
        "nothing else starts"
    );

    bench
        .runtime
        .answer(RUN, &work(), "use nom", "kyle")
        .unwrap();
    bench.settle();
    let state = bench.state();
    assert!(state.questions.is_empty());
    assert!(bench.events().iter().any(|event| matches!(
        event,
        Event::QuestionAnswered { answer, by, .. } if answer == "use nom" && by == "kyle"
    )));
    assert!(bench.events().iter().any(|event| matches!(
        event,
        Event::SessionResumed { why: ResumeWhy::Answer, session_id, .. } if session_id == SESSION
    )));
    let replies = bench.runtime.runner().replies.clone();
    assert_eq!(
        replies[1].1.as_ref().map(|reply| reply.text.as_str()),
        Some("Answer: use nom")
    );
    assert!(matches!(
        state.ended,
        Some((bongos_workflow_model::record::EndState::Succeeded, _))
    ));
}

#[test]
fn the_ask_policy_holds_an_unattended_question_and_a_session_that_cannot_resume_reruns() {
    let mut bench = Bench::new();
    bench.runtime.set_unattended_rules(UnattendedRules {
        ask: true,
        ..UnattendedRules::default()
    });
    bench.runner().resumable = false;
    bench
        .runner()
        .script_next("work", question(Some("pest")))
        .script("work", json!({ "summary": "done" }));
    bench.add(SINGLE, true);
    bench.settle();
    assert!(bench.state().questions.contains_key(&work()));
    assert!(bench.runtime.runner().in_flight().is_empty());

    bench.runtime.answer(RUN, &work(), "nom", "kyle").unwrap();
    bench.settle();
    // The new session gets the question and the answer under "Answered:".
    let resumes = bench.runtime.runner().resumes.clone();
    assert_eq!(resumes[1], (work(), None));
    let replies = bench.runtime.runner().replies.clone();
    assert_eq!(
        replies[1].1.as_ref().map(|reply| reply.answered.as_str()),
        Some("Which parser?\nnom")
    );
    assert!(
        !bench
            .events()
            .iter()
            .any(|event| matches!(event, Event::SessionResumed { .. }))
    );
}

#[test]
fn with_unattended_runs_off_a_question_changes_nothing() {
    let mut bench = Bench::new();
    bench.runtime.set_env_waits(false);
    bench.runner().script("work", question(Some("pest")));
    bench.add(SINGLE, false);
    bench.settle();
    let state = bench.state();
    assert!(state.questions.is_empty());
    assert!(matches!(
        state.ended,
        Some((bongos_workflow_model::record::EndState::Succeeded, _))
    ));
}

#[test]
fn a_third_fix_round_ends_blocked_naming_the_item_and_the_two_failed_results() {
    let mut bench = Bench::new();
    bench
        .runner()
        .script("test", json!({ "status": "fail" }))
        .script("fix", json!({ "summary": "tried" }));
    bench.add(LOOP, true);
    bench.settle();
    let (key, stop) = bench.blocked_on();
    assert_eq!(key, NodeKey::new("fix", 3));
    assert_eq!(stop.id, "fix-rounds");
    assert!(
        stop.detail.starts_with("fix would start fix round 3"),
        "{}",
        stop.detail
    );
    assert!(stop.detail.contains("test#2"), "{}", stop.detail);
    assert!(stop.detail.contains("test#3"), "{}", stop.detail);
    let started: Vec<NodeKey> = bench
        .runtime
        .runner()
        .started
        .iter()
        .map(|(_, key)| key.clone())
        .collect();
    assert!(
        !started.contains(&NodeKey::new("fix", 3)),
        "the round never starts"
    );
    assert_eq!(
        bench.state().attention(),
        Some(Attention::WaitingOnYou(format!(
            "Waiting on you: stop list, fix-rounds: {}",
            stop.detail
        )))
    );

    // A retry step lets it go and runs the round.
    bench.runtime.rerun(RUN, key.clone()).unwrap();
    bench.settle();
    assert!(
        bench
            .runtime
            .runner()
            .started
            .iter()
            .any(|(_, started)| *started == key)
    );
}

#[test]
fn an_attended_run_has_no_fix_round_stop() {
    let mut bench = Bench::new();
    bench
        .runner()
        .script("test", json!({ "status": "fail" }))
        .script("fix", json!({ "summary": "tried" }));
    bench.add(LOOP, false);
    bench.settle();
    let state = bench.state();
    assert!(state.blocked.is_empty());
    assert_eq!(
        state
            .ended
            .as_ref()
            .and_then(|(_, failure)| failure.as_ref())
            .map(|failure| failure.reason),
        Some(FailureReason::LoopBoundReached)
    );
}

#[test]
fn thirty_four_deletions_against_twenty_end_blocked_and_an_answer_resumes() {
    let mut bench = Bench::new();
    bench.runner().deletions.insert(
        "work".to_string(),
        Deletions {
            count: 34,
            allowed: None,
        },
    );
    bench.add(SINGLE, true);
    bench.settle();
    let (key, stop) = bench.blocked_on();
    assert_eq!(key, work());
    assert_eq!(stop.id, "deletions");
    assert_eq!(stop.detail, "work: deleted 34 files, plan allows 20");
    assert_eq!(
        bench.state().attention(),
        Some(Attention::WaitingOnYou(
            "Waiting on you: stop list, deletions: work: deleted 34 files, plan allows 20"
                .to_string()
        ))
    );

    bench
        .runtime
        .unblock(RUN, &work(), "kyle", Some("the plan deletes them"))
        .unwrap();
    bench.settle();
    assert!(bench.events().iter().any(|event| matches!(
        event,
        Event::SessionResumed { why: ResumeWhy::Answer, session_id, .. } if session_id == SESSION
    )));
    let replies = bench.runtime.runner().replies.clone();
    assert_eq!(
        replies[1].1.as_ref().map(|reply| reply.text.as_str()),
        Some("Answer: the plan deletes them")
    );
    // Let go once, the same stop is not made again.
    assert!(matches!(
        bench.state().ended,
        Some((bongos_workflow_model::record::EndState::Succeeded, _))
    ));
}

#[test]
fn the_task_allowance_wins_over_the_setting() {
    let mut bench = Bench::new();
    bench.runner().deletions.insert(
        "work".to_string(),
        Deletions {
            count: 34,
            allowed: Some(40),
        },
    );
    bench.add(SINGLE, true);
    bench.settle();
    assert!(bench.state().blocked.is_empty());
}

#[test]
fn a_reported_missing_secret_ends_blocked_and_cancel_ends_it() {
    let mut bench = Bench::new();
    bench.runner().script(
        "work",
        json!({
            "summary": "stuck",
            "bongos_stop": { "item": "secret", "detail": "DEPLOY_TOKEN is not set" }
        }),
    );
    bench.add(SINGLE, true);
    bench.settle();
    let (_, stop) = bench.blocked_on();
    assert_eq!(stop.id, "secret");
    assert_eq!(stop.text, "a secret or a purchase");
    assert_eq!(
        bench.state().attention(),
        Some(Attention::WaitingOnYou(
            "Waiting on you: stop list, secret: DEPLOY_TOKEN is not set".to_string()
        ))
    );
    bench.runtime.cancel(RUN).unwrap();
    assert!(bench.state().cancelled);
}

#[test]
fn a_policy_hook_stop_ends_blocked_on_the_secret_item_naming_the_pattern() {
    let mut bench = Bench::new();
    bench.runner().policy_stops.insert(
        ("work".to_string(), 1),
        "secret pattern 2 (project_repository.secret_patterns)".to_string(),
    );
    bench.add(SINGLE, true);
    bench.settle();
    let (key, stop) = bench.blocked_on();
    assert_eq!(key, work());
    assert_eq!(stop.id, "secret");
    assert_eq!(stop.text, "a secret or a purchase");
    assert_eq!(
        stop.detail,
        "work: secret pattern 2 (project_repository.secret_patterns)"
    );

    // The answer resumes the session in a new try, whose hook made no stop.
    bench
        .runtime
        .unblock(
            RUN,
            &work(),
            "kyle",
            Some("the token was a fixture; use a placeholder"),
        )
        .unwrap();
    bench.settle();
    assert!(matches!(
        bench.state().ended,
        Some((bongos_workflow_model::record::EndState::Succeeded, _))
    ));
}

#[test]
fn an_unattended_permission_denial_becomes_permission_no_route() {
    let mut bench = Bench::new();
    bench
        .runner()
        .fail_as("work", 1, FailureReason::PermissionDenied);
    bench.add(SINGLE, true);
    bench.settle();
    let (_, stop) = bench.blocked_on();
    assert_eq!(stop.id, "permission-no-route");
    assert_eq!(stop.detail, "work: \"permission denied: scripted failure\"");

    // Unblocked with no answer, the denied try reruns and is not counted against retries.
    bench.runtime.unblock(RUN, &work(), "kyle", None).unwrap();
    bench.settle();
    assert!(matches!(
        bench.state().ended,
        Some((bongos_workflow_model::record::EndState::Succeeded, _))
    ));
}

#[test]
fn a_rerun_after_an_answer_gets_the_question_and_answer_under_answered() {
    assert_eq!(
        crate::dispatch_agent::with_answered("Do the work.\n", "Which parser?\nnom"),
        "Do the work.\n\nAnswered:\nWhich parser?\nnom\n"
    );
}
