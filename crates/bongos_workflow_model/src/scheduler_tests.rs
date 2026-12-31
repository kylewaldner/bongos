use serde_json::{Value, json};

use crate::definition::{Definition, parse};
use crate::failure::{Failure, FailureClass, FailureReason};
use crate::fake::{FakeRunner, Scripted};
use crate::record::{EndState, Event, NodeKey, RunState, replay};
use crate::scheduler::{
    Command, Limits, auto_fan_items, check_fresh_retry, plan, resume_set, retry_set, step,
};

fn definition(text: &str) -> Definition {
    parse(text).unwrap()
}

fn ok(value: Value) -> Scripted {
    Scripted::Result(value)
}

fn key(node: &str, pass: u32) -> NodeKey {
    NodeKey::new(node, pass)
}

fn item(node: &str, fan: &str, index: u32) -> NodeKey {
    NodeKey::new(node, 1).in_branch(fan, index)
}

fn runner(text: &str) -> FakeRunner {
    FakeRunner::new(definition(text), Limits::default())
}

fn assert_succeeded(state: &RunState) {
    assert_eq!(state.ended, Some((EndState::Succeeded, None)), "{state:#?}");
}

fn failure_of(state: &RunState) -> Failure {
    match &state.ended {
        Some((EndState::Failed, Some(failure))) => failure.clone(),
        other => panic!("expected a failed end with a failure, got {other:?}"),
    }
}

/// The log position of the first event matching `predicate`.
fn position(events: &[Event], predicate: impl Fn(&Event) -> bool) -> usize {
    events.iter().position(predicate).expect("event in the log")
}

const ROUTED: &str = r#"
schema = 1
name = "routed"
start = "triage"

[nodes.triage]
kind = "agent"
output = { mode = { type = "choice", values = ["one-shot", "planned", "unsure"] } }
routes = [
  { when = { mode = "one-shot" }, to = "implement" },
  { when = { mode = "planned" }, to = "plan" },
]

[nodes.implement]
kind = "agent"
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[nodes.plan]
kind = "agent"
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

#[test]
fn only_the_routed_path_runs() {
    let mut run = runner(ROUTED);
    run.script("triage", [ok(json!({ "mode": "one-shot" }))])
        .script("implement", [ok(json!({ "summary": "done" }))]);
    let state = run.run();
    assert_succeeded(&state);
    assert_eq!(run.started, vec![key("triage", 1), key("implement", 1)]);
    let plan = plan(&run.definition, &state, &run.limits);
    assert_eq!(plan.skipped(&run.definition), vec!["plan"]);
}

#[test]
fn a_result_with_no_route_fails_the_run() {
    let mut run = runner(ROUTED);
    run.script("triage", [ok(json!({ "mode": "unsure" }))]);
    let state = run.run();
    let failure = failure_of(&state);
    assert_eq!(failure.reason, FailureReason::NoRouteForResult);
    assert_eq!(failure.node, Some(key("triage", 1)));
    assert_eq!(failure.detail, "no route for mode = 'unsure'");
    assert_eq!(failure.class, FailureClass::Definition);
    assert_eq!(run.started, vec![key("triage", 1)], "never retried");
}

#[test]
fn a_default_route_takes_what_no_when_matches() {
    let text = ROUTED.replace(
        r#"{ when = { mode = "planned" }, to = "plan" },"#,
        r#"{ when = { mode = "planned" }, to = "plan" }, { default = true, to = "plan" },"#,
    );
    let mut run = runner(&text);
    run.script("triage", [ok(json!({ "mode": "unsure" }))])
        .script("plan", [ok(json!({ "summary": "planned" }))]);
    assert_succeeded(&run.run());
    assert_eq!(run.started, vec![key("triage", 1), key("plan", 1)]);
}

const FIXED: &str = r#"
schema = 1
name = "fixed"
start = "split"

[nodes.split]
kind = "agent"
output = { ready = { type = "text" } }
routes = [{ to = ["left", "right"] }]

[nodes.left]
kind = "agent"
output = { summary = { type = "text" } }
routes = [{ to = "gather" }]

[nodes.right]
kind = "agent"
output = { summary = { type = "text" } }
routes = [{ to = "gather" }]

[nodes.gather]
kind = "program"
join = { wait = "all" }
output = { status = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

#[test]
fn a_fixed_fan_out_runs_each_listed_node_in_its_branch() {
    let mut run = runner(FIXED);
    run.script("split", [ok(json!({ "ready": "yes" }))])
        .script("left", [ok(json!({ "summary": "l" }))])
        .script("right", [ok(json!({ "summary": "r" }))])
        .script("gather", [ok(json!({ "status": "joined" }))]);
    assert_succeeded(&run.run());
    assert_eq!(
        run.started,
        vec![
            key("split", 1),
            item("left", "split", 0),
            item("right", "split", 1),
            key("gather", 1),
        ]
    );
    let merged: Vec<_> = run
        .events
        .iter()
        .filter_map(|event| match event {
            Event::BranchMerged { join, branch, .. } => Some((join.clone(), branch.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        merged,
        vec![
            ("gather".to_string(), vec![("split".to_string(), 0)]),
            ("gather".to_string(), vec![("split".to_string(), 1)]),
        ]
    );
}

fn per_item(join: &str, width: Option<u32>) -> String {
    let width = width.map_or(String::new(), |width| format!(", width = {width}"));
    format!(
        r#"
schema = 1
name = "per item"
start = "plan"

[nodes.plan]
kind = "agent"
output = {{ items = {{ type = "list", of = "text" }} }}
routes = [{{ fan_out = {{ over = "items", to = "work"{width} }} }}]

[nodes.work]
kind = "agent"
output = {{ summary = {{ type = "text" }} }}
routes = [{{ to = "gather" }}]

[nodes.gather]
kind = "program"
join = {{ wait = "{join}" }}
output = {{ status = {{ type = "text" }} }}
routes = [{{ to = "done" }}]

[ends.done]
kind = "success"
"#
    )
}

fn items(count: usize) -> Scripted {
    let items: Vec<String> = (0..count).map(|index| format!("item {index}")).collect();
    ok(json!({ "items": items }))
}

fn fan_runner(join: &str, count: usize) -> FakeRunner {
    let mut run = runner(&per_item(join, None));
    run.script("plan", [items(count)])
        .script("work", [ok(json!({ "summary": "did it" }))])
        .script("gather", [ok(json!({ "status": "joined" }))]);
    run
}

#[test]
fn a_per_item_fan_out_runs_one_branch_per_entry() {
    let mut run = fan_runner("all", 3);
    assert_succeeded(&run.run());
    for index in 0..3 {
        assert_eq!(run.tries(&item("work", "plan", index)), 1);
    }
    assert_eq!(run.starts_of("work"), 3);
    assert_eq!(run.tries(&key("gather", 1)), 1);
}

#[test]
fn a_per_item_fan_out_over_an_empty_list_continues_at_its_join() {
    let mut run = fan_runner("all", 0);
    assert_succeeded(&run.run());
    assert_eq!(run.started, vec![key("plan", 1), key("gather", 1)]);
}

#[test]
fn nine_items_over_a_width_of_eight_fail_branch_limit_exceeded() {
    let mut run = fan_runner("all", 9);
    let failure = failure_of(&run.run());
    assert_eq!(failure.reason, FailureReason::BranchLimitExceeded);
    assert_eq!(
        failure.to_string().split(':').next(),
        Some("branch limit exceeded at plan#1")
    );
    assert_eq!(failure.class, FailureClass::Definition);
    assert_eq!(run.starts_of("work"), 0);

    // Eight is within the cap.
    let mut run = fan_runner("all", 8);
    assert_succeeded(&run.run());
    assert_eq!(run.starts_of("work"), 8);

    // A route's own width is the cap for that route.
    let mut run = runner(&per_item("all", Some(2)));
    run.script("plan", [items(3)]);
    assert_eq!(
        failure_of(&run.run()).reason,
        FailureReason::BranchLimitExceeded
    );
}

#[test]
fn five_items_run_three_at_a_time() {
    let mut run = fan_runner("all", 5);
    assert_succeeded(&run.run());
    assert_eq!(run.starts_of("work"), 5);
    assert_eq!(run.max_branches, 3);
    assert_eq!(run.max_running, 3);
}

#[test]
fn the_session_limit_bounds_starts_across_runs() {
    let limits = Limits {
        max_concurrent_sessions: Some(2),
        ..Limits::default()
    };
    let mut run = FakeRunner::new(definition(&per_item("all", None)), limits);
    run.script("plan", [items(5)])
        .script("work", [ok(json!({ "summary": "s" }))])
        .script("gather", [ok(json!({ "status": "j" }))]);
    assert_succeeded(&run.run());
    assert_eq!(run.max_running, 2);

    // Another run holds one of the two slots.
    let mut run = FakeRunner::new(definition(&per_item("all", None)), limits);
    run.other_sessions = 1;
    run.script("plan", [items(3)])
        .script("work", [ok(json!({ "summary": "s" }))])
        .script("gather", [ok(json!({ "status": "j" }))]);
    assert_succeeded(&run.run());
    assert_eq!(run.max_running, 1);
}

#[test]
fn run_and_session_limits_follow_the_settings() {
    let limits = Limits::default();
    assert_eq!(limits.session_limit(), 6, "null is twice the run limit");
    assert!(limits.admits_run(2));
    assert!(!limits.admits_run(3));
    assert_eq!(limits.free_sessions(4), 2);
    assert_eq!(limits.free_sessions(9), 0);
}

#[test]
fn join_all_waits_for_every_branch() {
    let mut run = fan_runner("all", 3);
    run.script_key(
        item("work", "plan", 2),
        [
            Scripted::Fail(FailureReason::AgentExitedNonzero),
            ok(json!({ "summary": "late" })),
        ],
    );
    assert_succeeded(&run.run());
    let gather = position(
        &run.events,
        |event| matches!(event, Event::NodeStarted { key, .. } if key.node == "gather"),
    );
    let last_branch = run
        .events
        .iter()
        .rposition(|event| matches!(event, Event::NodeFinished { key, .. } if key.node == "work"))
        .unwrap();
    assert!(
        gather > last_branch,
        "the join starts after the last branch"
    );
    assert_eq!(run.tries(&item("work", "plan", 2)), 2, "retried once");
}

#[test]
fn join_any_merges_the_first_and_cancels_the_rest() {
    let mut run = fan_runner("any", 5);
    let state = run.run();
    assert_succeeded(&state);
    let merged: Vec<_> = state
        .merged
        .iter()
        .map(|merged| merged.branch.clone())
        .collect();
    assert_eq!(merged, vec![vec![("plan".to_string(), 0)]]);
    let cancels: Vec<_> = run
        .commands
        .iter()
        .filter_map(|command| match command {
            Command::CancelBranch { join, branch } => Some((join.as_str(), branch[0].1)),
            _ => None,
        })
        .collect();
    assert_eq!(cancels, vec![("gather", 1), ("gather", 2)]);
    assert_eq!(run.starts_of("work"), 3, "branches 3 and 4 never start");
    assert_eq!(run.tries(&key("gather", 1)), 1);
}

/// How many merges the scheduler asked for.
fn merges_asked(run: &FakeRunner) -> usize {
    run.commands
        .iter()
        .filter(|command| matches!(command, Command::MergeBranch { .. }))
        .count()
}

#[test]
fn a_merge_conflict_ends_the_run_failed() {
    let mut run = fan_runner("all", 3);
    run.conflicting_joins.insert("gather".to_string());
    let state = run.run();
    let failure = failure_of(&state);
    assert_eq!(failure.reason, FailureReason::MergeConflict);
    assert_eq!(failure.node, Some(key("gather", 1)));
    assert!(state.merged.is_empty());
    assert_eq!(merges_asked(&run), 1, "the conflict is not merged again");
    assert_eq!(run.tries(&key("gather", 1)), 1, "only the conflicted try");
}

#[test]
fn retry_set_excludes_a_join_whose_merge_conflicted() {
    let mut run = fan_runner("all", 3);
    run.conflicting_joins.insert("gather".to_string());
    let state = run.run();
    assert_eq!(failure_of(&state).reason, FailureReason::MergeConflict);
    assert_eq!(
        retry_set(&run.definition, &state, &run.limits),
        Vec::new(),
        "a conflict is terminal for the run"
    );
}

#[test]
fn a_merge_conflict_on_an_any_join_ends_the_run_failed() {
    let mut run = fan_runner("any", 5);
    run.conflicting_joins.insert("gather".to_string());
    let state = run.run();
    let failure = failure_of(&state);
    assert_eq!(failure.reason, FailureReason::MergeConflict);
    assert_eq!(failure.node, Some(key("gather", 1)));
    assert!(state.merged.is_empty());
    assert_eq!(merges_asked(&run), 1, "the conflict is not merged again");
    assert_eq!(run.tries(&key("gather", 1)), 1, "the join never runs");
    assert!(state.running.is_empty(), "running branches finish first");
    assert_eq!(retry_set(&run.definition, &state, &run.limits), Vec::new());
}

const LOOP: &str = r#"
schema = 1
name = "loop"
start = "test"

[nodes.test]
kind = "program"
output = { status = { type = "choice", values = ["pass", "fail"] } }
routes = [
  { when = { status = "pass" }, to = "done" },
  { when = { status = "fail" }, to = "fix", max_passes = 3 },
]

[nodes.fix]
kind = "agent"
output = { summary = { type = "text" } }
routes = [{ to = "test" }]

[nodes.escalate]
kind = "agent"
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

#[test]
fn a_loop_stops_at_its_bound_with_each_pass_recorded() {
    let mut run = runner(LOOP);
    run.script("test", [ok(json!({ "status": "fail" }))])
        .script("fix", [ok(json!({ "summary": "tried" }))]);
    let state = run.run();
    let failure = failure_of(&state);
    assert_eq!(failure.reason, FailureReason::LoopBoundReached);
    assert_eq!(failure.node, Some(key("test", 4)));
    assert!(
        failure.detail.contains("bound of 3 passes"),
        "{}",
        failure.detail
    );
    assert_eq!(
        run.started,
        vec![
            key("test", 1),
            key("fix", 1),
            key("test", 2),
            key("fix", 2),
            key("test", 3),
            key("fix", 3),
            key("test", 4),
        ]
    );
    assert_eq!(state.passes.get("fix"), Some(&3));
    assert_eq!(state.passes.get("test"), Some(&4));
}

#[test]
fn a_loop_at_its_bound_follows_on_bound() {
    let text = LOOP.replace(
        "max_passes = 3 }",
        r#"max_passes = 2, on_bound = "escalate" }"#,
    );
    let mut run = runner(&text);
    run.script("test", [ok(json!({ "status": "fail" }))])
        .script("fix", [ok(json!({ "summary": "tried" }))])
        .script("escalate", [ok(json!({ "summary": "asked" }))]);
    assert_succeeded(&run.run());
    assert_eq!(run.starts_of("fix"), 2);
    assert_eq!(run.starts_of("test"), 3);
    assert_eq!(run.started.last(), Some(&key("escalate", 1)));
}

#[test]
fn a_loop_that_passes_ends_early() {
    let mut run = runner(LOOP);
    run.script(
        "test",
        [
            ok(json!({ "status": "fail" })),
            ok(json!({ "status": "pass" })),
        ],
    )
    .script("fix", [ok(json!({ "summary": "fixed" }))]);
    assert_succeeded(&run.run());
    assert_eq!(
        run.started,
        vec![key("test", 1), key("fix", 1), key("test", 2)]
    );
}

#[test]
fn a_failing_branch_lets_running_siblings_finish_and_starts_nothing() {
    let text = per_item("all", None).replace(
        "[nodes.work]\nkind = \"agent\"",
        "[nodes.work]\nkind = \"agent\"\nretries = 0",
    );
    let mut run = runner(&text);
    run.script("plan", [items(5)])
        .script("work", [ok(json!({ "summary": "fine" }))])
        .script("gather", [ok(json!({ "status": "joined" }))])
        .script_key(
            item("work", "plan", 0),
            [Scripted::Fail(FailureReason::AgentExitedNonzero)],
        );
    let state = run.run();
    let failure = failure_of(&state);
    assert_eq!(failure.reason, FailureReason::AgentExitedNonzero);
    assert_eq!(failure.node, Some(item("work", "plan", 0)));
    assert_eq!(run.starts_of("work"), 3, "branches 3 and 4 never start");
    assert_eq!(run.starts_of("gather"), 0);
    for index in [1, 2] {
        let finish = state.last_finish(&item("work", "plan", index)).unwrap();
        assert!(finish.succeeded(), "sibling {index} finished");
    }
    // The run ended only once nothing ran.
    let ended = position(&run.events, |event| matches!(event, Event::Ended { .. }));
    assert!(replay(&run.events[..ended]).running.is_empty());
}

#[test]
fn retries_run_new_tries_of_the_same_key_then_fail() {
    let mut run = runner(ROUTED);
    run.script("triage", [ok(json!({ "mode": "planned" }))])
        .script("plan", [Scripted::Fail(FailureReason::TurnCapHit)]);
    let state = run.run();
    assert_eq!(
        run.tries(&key("plan", 1)),
        3,
        "the first try and two retries"
    );
    let failure = failure_of(&state);
    assert_eq!(failure.reason, FailureReason::TurnCapHit);
    assert_eq!(
        failure.class,
        FailureClass::Definition,
        "every retry hit the cap"
    );
}

const PROMISE: &str = r#"
schema = 1
name = "promise"
start = "review"

[nodes.review]
kind = "agent"
gate = { when = "after", question = "Ship this?" }
output = { verdict = { type = "text" }, pr = { type = "text", outcome = "pr", optional = true } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
outcomes = ["pr"]
"#;

#[test]
fn success_needs_every_promised_outcome() {
    let mut run = runner(PROMISE);
    run.script("review", [ok(json!({ "verdict": "fine" }))]);
    let state = run.run();
    let failure = failure_of(&state);
    assert_eq!(failure.reason, FailureReason::OutcomePromisedNotDelivered);
    assert!(failure.detail.contains("promises pr"), "{}", failure.detail);
    assert_eq!(
        retry_set(&run.definition, &state, &run.limits),
        vec![key("review", 1)],
        "no branch failed, so the retry falls back to the key the end names"
    );

    let mut run = runner(PROMISE);
    run.script(
        "review",
        [ok(
            json!({ "verdict": "fine", "pr": "https://example.invalid/pr/1" }),
        )],
    );
    assert_succeeded(&run.run());
    assert!(
        run.commands.contains(&Command::OpenGate(key("review", 1))),
        "the after gate opened before routing"
    );
}

#[test]
fn a_failure_end_fails_the_run() {
    let text = ROUTED.replace(
        "[ends.done]",
        "[ends.stuck]\nkind = \"failure\"\nreason = \"needs a hand\"\n\n[ends.done]",
    );
    let text = text.replace(
        r#"{ when = { mode = "planned" }, to = "plan" },"#,
        r#"{ when = { mode = "planned" }, to = "plan" }, { when = { mode = "unsure" }, to = "stuck" },"#,
    );
    let mut run = runner(&text);
    run.script("triage", [ok(json!({ "mode": "unsure" }))]);
    let state = run.run();
    let failure = failure_of(&state);
    assert_eq!(failure.reason, FailureReason::FailureEndReached);
    assert_eq!(failure.node, Some(key("triage", 1)));
    assert_eq!(failure.detail, "stuck: needs a hand");
    assert_eq!(
        retry_set(&run.definition, &state, &run.limits),
        vec![key("triage", 1)]
    );
    let plan = plan(&run.definition, &state, &run.limits);
    assert_eq!(
        plan.failure().and_then(|failed| failed.key().cloned()),
        Some(key("triage", 1))
    );
}

#[test]
fn a_revised_gate_reruns_the_node() {
    let review = key("review", 1);
    let events = vec![
        Event::Created,
        Event::NodeStarted {
            key: review.clone(),
            try_number: 1,
            pid: 1,
            pid_start_time: 0,
        },
        Event::NodeFinished {
            key: review.clone(),
            try_number: 1,
            result: Some(json!({ "verdict": "meh" })),
            failure: None,
            cost_usd: 0.0,
            turns: None,
            elapsed_ms: 0,
            session_id: None,
            confinement_refusals: Vec::new(),
            tokens: None,
            stop: Default::default(),
        },
        Event::GateOpened {
            key: review.clone(),
            question: "Ship this?".to_string(),
            person_only: false,
        },
        Event::GateClosed {
            key: review.clone(),
            by: "person".to_string(),
            edit: None,
            comment: Some("add a test".to_string()),
        },
    ];
    let definition = definition(PROMISE);
    let limits = Limits::default();
    assert_eq!(
        step(&definition, &replay(&events), &limits, 6),
        vec![Command::Start(review.clone())]
    );
    // While the gate is open nothing happens and no slot is held.
    let open = replay(&events[..4]);
    assert_eq!(step(&definition, &open, &limits, 6), Vec::new());
    assert_eq!(plan(&definition, &open, &limits).open_gates, vec![review]);
}

fn finished(key: &NodeKey, result: Value) -> Event {
    Event::NodeFinished {
        key: key.clone(),
        try_number: 1,
        result: Some(result),
        failure: None,
        cost_usd: 0.0,
        turns: None,
        elapsed_ms: 0,
        session_id: None,
        confinement_refusals: Vec::new(),
        tokens: None,
        stop: Default::default(),
    }
}

fn started(key: &NodeKey) -> Event {
    Event::NodeStarted {
        key: key.clone(),
        try_number: 1,
        pid: 1,
        pid_start_time: 0,
    }
}

#[test]
fn resume_reruns_only_the_in_flight_keys() {
    let plan_key = key("plan", 1);
    let [first, second, third] = [0, 1, 2].map(|index| item("work", "plan", index));
    let events = vec![
        Event::Created,
        started(&plan_key),
        finished(&plan_key, json!({ "items": ["a", "b", "c"] })),
        started(&first),
        started(&second),
        started(&third),
        finished(&first, json!({ "summary": "done" })),
        Event::Interrupted {
            keys: vec![second.clone(), third.clone()],
        },
    ];
    let definition = definition(&per_item("all", None));
    let state = replay(&events);
    assert_eq!(
        step(&definition, &state, &Limits::default(), 6),
        Vec::new(),
        "an interrupted run waits for a person"
    );
    assert_eq!(resume_set(&state), vec![second.clone(), third.clone()]);

    let mut run = FakeRunner::with_events(definition, Limits::default(), events);
    run.script("work", [ok(json!({ "summary": "resumed" }))])
        .script("gather", [ok(json!({ "status": "joined" }))]);
    run.resume();
    assert_succeeded(&run.run());
    assert_eq!(run.started, vec![second, third.clone(), key("gather", 1)]);
    let retried = run.events.iter().any(
        |event| matches!(event, Event::NodeStarted { key, try_number: 2, .. } if *key == third),
    );
    assert!(retried, "a resumed key starts a new try");
}

#[test]
fn retry_step_reruns_only_the_failed_key_and_keeps_finished_siblings() {
    let text = per_item("all", None).replace(
        "[nodes.work]\nkind = \"agent\"",
        "[nodes.work]\nkind = \"agent\"\nretries = 1",
    );
    let mut run = runner(&text);
    let failing = item("work", "plan", 1);
    run.script("plan", [items(3)])
        .script("work", [ok(json!({ "summary": "fine" }))])
        .script("gather", [ok(json!({ "status": "joined" }))])
        .script_key(
            failing.clone(),
            [
                Scripted::Fail(FailureReason::AgentExitedNonzero),
                Scripted::Fail(FailureReason::AgentExitedNonzero),
                Scripted::Fail(FailureReason::AgentExitedNonzero),
                ok(json!({ "summary": "fixed" })),
            ],
        );
    let state = run.run();
    assert_eq!(failure_of(&state).node, Some(failing.clone()));
    assert_eq!(run.tries(&failing), 2, "the first try and one retry");
    assert_eq!(
        retry_set(&run.definition, &state, &run.limits),
        vec![failing.clone()]
    );

    run.retry_step(failing.clone());
    assert_succeeded(&run.run());
    // The retry step gave the key its retry again: one more failure, then success.
    assert_eq!(run.tries(&failing), 4);
    assert_eq!(run.tries(&key("plan", 1)), 1);
    assert_eq!(run.tries(&item("work", "plan", 0)), 1);
    assert_eq!(run.tries(&item("work", "plan", 2)), 1);
    assert_eq!(run.tries(&key("gather", 1)), 1);
}

#[test]
fn fresh_definition_retry_is_refused_when_a_completed_node_is_gone() {
    let old = definition(&per_item("all", None));
    let plan_key = key("plan", 1);
    let state = replay(&[
        Event::Created,
        started(&plan_key),
        finished(&plan_key, json!({ "items": ["a"] })),
    ]);
    let renamed = per_item("all", None).replace("[nodes.plan]", "[nodes.design]");
    let renamed = renamed.replace("start = \"plan\"", "start = \"design\"");
    let refusal = check_fresh_retry(&old, &definition(&renamed), &state).unwrap_err();
    assert_eq!(
        refusal.to_string(),
        "the new definition drops node 'plan', which this run completed; restart instead"
    );

    let retyped = per_item("all", None).replace(r#"of = "text""#, r#"of = "path""#);
    let refusal = check_fresh_retry(&old, &definition(&retyped), &state).unwrap_err();
    assert!(
        refusal.0.contains("changes output field 'items' of 'plan'"),
        "{refusal}"
    );

    let added = per_item("all", None).replace(
        r#"output = { items = { type = "list", of = "text" } }"#,
        r#"output = { items = { type = "list", of = "text" }, note = { type = "text" } }"#,
    );
    let refusal = check_fresh_retry(&old, &definition(&added), &state).unwrap_err();
    assert!(
        refusal.0.contains("adds required output field 'note'"),
        "{refusal}"
    );

    // A change to a node the run has not completed is fine.
    let reworded = per_item("all", None).replace(
        r#"output = { summary = { type = "text" } }"#,
        r#"output = { summary = { type = "text" }, extra = { type = "text" } }"#,
    );
    assert_ne!(reworded, per_item("all", None));
    assert_eq!(
        check_fresh_retry(&old, &definition(&reworded), &state),
        Ok(())
    );
}

#[test]
fn a_polling_node_sleeps_without_a_slot_until_it_reports_another_value() {
    let text = r#"
schema = 1
name = "poll"
start = "wait"

[nodes.wait]
kind = "program"
polls = { value = "waiting" }
output = { status = { type = "choice", values = ["waiting", "satisfied"] } }
routes = [{ when = { status = "satisfied" }, to = "done" }]

[ends.done]
kind = "success"
"#;
    let mut run = runner(text);
    run.script(
        "wait",
        [
            ok(json!({ "status": "waiting" })),
            ok(json!({ "status": "waiting" })),
            ok(json!({ "status": "satisfied" })),
        ],
    );
    assert_succeeded(&run.run());
    assert_eq!(run.tries(&key("wait", 1)), 3);

    let wait = key("wait", 1);
    let sleeping = replay(&[
        Event::Created,
        started(&wait),
        finished(&wait, json!({ "status": "waiting" })),
    ]);
    let definition = definition(text);
    assert_eq!(
        step(&definition, &sleeping, &Limits::default(), 6),
        Vec::new()
    );
    assert_eq!(
        plan(&definition, &sleeping, &Limits::default()).sleeping,
        vec![wait]
    );
}

const CHECKED: &str = r#"
schema = 1
name = "checked"
start = "build"

[nodes.build]
kind = "agent"
output = { summary = { type = "text" } }
routes = [{ to = "check" }]

[nodes.check]
kind = "program"
use = "checks"
routes = [
  { when = { verdict = "pass" }, to = "done" },
  { when = { verdict = "fail" }, to = "fix", max_passes = 2 },
]

[nodes.fix]
kind = "agent"
output = { summary = { type = "text" } }
routes = [{ to = "check" }]

[ends.done]
kind = "success"
"#;

fn verdict(verdict: &str, failing: &[&str], summary: &str) -> Scripted {
    ok(json!({
        "verdict": verdict,
        "failing": failing,
        "scope": "changed files",
        "evidence": [],
        "summary": summary,
    }))
}

fn no_route_failures(events: &[Event]) -> usize {
    events
        .iter()
        .filter(|event| {
            let failure = match event {
                Event::NodeFinished { failure, .. } | Event::Ended { failure, .. } => failure,
                _ => return false,
            };
            failure
                .as_ref()
                .is_some_and(|failure| failure.reason == FailureReason::NoRouteForResult)
        })
        .count()
}

fn held_events(events: &[Event]) -> Vec<(NodeKey, Failure)> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::Held { key, failure } => Some((key.clone(), failure.clone())),
            _ => None,
        })
        .collect()
}

#[test]
fn a_failing_check_routes_to_its_fix_node() {
    let mut run = runner(CHECKED);
    run.script("build", [ok(json!({ "summary": "built" }))])
        .script(
            "check",
            [
                verdict("fail", &["tests"], "2 tests fail"),
                verdict("pass", &[], "all green"),
            ],
        )
        .script("fix", [ok(json!({ "summary": "fixed" }))]);
    assert_succeeded(&run.run());
    assert_eq!(
        run.started,
        vec![
            key("build", 1),
            key("check", 1),
            key("fix", 1),
            key("check", 2)
        ]
    );
    assert!(held_events(&run.events).is_empty());
}

#[test]
fn a_check_that_keeps_failing_is_bounded_by_max_passes() {
    let mut run = runner(CHECKED);
    run.script("build", [ok(json!({ "summary": "built" }))])
        .script("check", [verdict("fail", &["tests"], "2 tests fail")])
        .script("fix", [ok(json!({ "summary": "tried" }))]);
    let state = run.run();
    let failure = failure_of(&state);
    assert_eq!(failure.reason, FailureReason::LoopBoundReached);
    assert_eq!(failure.node, Some(key("check", 3)));
    assert_eq!(
        failure.class,
        FailureClass::Task,
        "a fail verdict never heals"
    );
    assert_eq!(run.starts_of("fix"), 2);
    assert_eq!(run.starts_of("check"), 3);
    assert_eq!(no_route_failures(&run.events), 0);
    assert!(
        state.finished.iter().all(|finished| finished.succeeded()),
        "a fail verdict is a result, not a failed try"
    );
}

#[test]
fn an_unrouted_no_verdict_holds_the_run_on_the_check() {
    let mut run = runner(CHECKED);
    run.script("build", [ok(json!({ "summary": "built" }))])
        .script(
            "check",
            [verdict("no_verdict", &["lint"], "the runner crashed")],
        );
    let state = run.run();
    assert_eq!(state.ended, None, "a held run does not end");
    assert_eq!(no_route_failures(&run.events), 0);
    let held = held_events(&run.events);
    assert_eq!(held.len(), 1);
    let (held_key, failure) = &held[0];
    assert_eq!(held_key, &key("check", 1));
    assert_eq!(failure.reason, FailureReason::CheckNoVerdict);
    assert_eq!(failure.node, Some(key("check", 1)));
    assert_eq!(failure.detail, "lint: the runner crashed");
    assert_eq!(
        state.held.keys().collect::<Vec<_>>(),
        vec![&key("check", 1)]
    );
    assert!(
        step(&run.definition, &state, &run.limits, 8).is_empty(),
        "a held run gets no command"
    );
    assert_eq!(resume_set(&state), vec![key("check", 1)]);
}

#[test]
fn a_resume_after_a_hold_reruns_only_the_held_check() {
    let mut run = runner(CHECKED);
    run.script("build", [ok(json!({ "summary": "built" }))])
        .script(
            "check",
            [
                verdict("no_verdict", &[], ""),
                verdict("pass", &[], "all green"),
            ],
        );
    let state = run.run();
    assert_eq!(
        held_events(&run.events)[0].1.detail,
        "check: no verdict",
        "with nothing named, the node and a plain reason"
    );
    assert_eq!(state.held.len(), 1);
    run.resume();
    let state = run.run();
    assert_succeeded(&state);
    assert!(state.held.is_empty());
    assert_eq!(run.tries(&key("build", 1)), 1, "done keys are not rerun");
    assert_eq!(run.tries(&key("check", 1)), 2);
    assert_eq!(
        run.started,
        vec![key("build", 1), key("check", 1), key("check", 1)]
    );
}

#[test]
fn a_routed_no_verdict_routes() {
    let text = CHECKED.replace(
        r#"{ when = { verdict = "pass" }, to = "done" },"#,
        r#"{ when = { verdict = "pass" }, to = "done" },
  { when = { verdict = "no_verdict" }, to = "gave_up" },"#,
    ) + "\n[ends.gave_up]\nkind = \"failure\"\nreason = \"no verdict\"\n";
    let mut run = runner(&text);
    run.script("build", [ok(json!({ "summary": "built" }))])
        .script("check", [verdict("no_verdict", &[], "timed out")]);
    let state = run.run();
    assert!(held_events(&run.events).is_empty());
    let failure = failure_of(&state);
    assert_eq!(failure.reason, FailureReason::FailureEndReached);
    assert_eq!(failure.detail, "gave_up: no verdict");
}

#[test]
fn a_no_verdict_from_any_other_node_still_has_no_route() {
    let text = CHECKED.replace(r#"use = "checks""#, r#"script = "check.py""#).replace(
        "[nodes.fix]",
        "output = { verdict = { type = \"choice\", values = [\"pass\", \"fail\", \"no_verdict\"] } }\n\n[nodes.fix]",
    );
    let mut run = runner(&text);
    run.script("build", [ok(json!({ "summary": "built" }))])
        .script("check", [ok(json!({ "verdict": "no_verdict" }))]);
    let state = run.run();
    assert_eq!(failure_of(&state).reason, FailureReason::NoRouteForResult);
    assert!(held_events(&run.events).is_empty());
    assert!(matches!(run.commands.last(), Some(Command::End { .. })));
}

#[test]
fn a_checks_node_starts_with_no_session_free_and_an_agent_does_not() {
    let text = r#"
schema = 1
name = "both"
start = "split"

[nodes.split]
kind = "agent"
output = { summary = { type = "text" } }
routes = [{ to = ["check", "work"] }]

[nodes.check]
kind = "program"
use = "checks"
routes = [{ when = { verdict = "pass" }, to = "done" }]

[nodes.work]
kind = "agent"
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;
    let definition = definition(text);
    let split = key("split", 1);
    let events = vec![
        Event::Created,
        Event::NodeStarted {
            key: split.clone(),
            try_number: 1,
            pid: 1,
            pid_start_time: 1,
        },
        Event::NodeFinished {
            key: split,
            try_number: 1,
            result: Some(json!({ "summary": "ok" })),
            failure: None,
            cost_usd: 0.0,
            turns: None,
            elapsed_ms: 0,
            session_id: None,
            confinement_refusals: Vec::new(),
            tokens: None,
            stop: Default::default(),
        },
    ];
    let commands = step(&definition, &replay(&events), &Limits::default(), 0);
    let started: Vec<&str> = commands
        .iter()
        .filter_map(|command| match command {
            Command::Start(key) => Some(key.node.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(started, ["check"]);
}

fn unbounded_loop() -> String {
    LOOP.replace(", max_passes = 3", "")
}

fn with_loop_bound(text: &str, loop_bound: u32) -> FakeRunner {
    FakeRunner::new(
        definition(text),
        Limits {
            loop_bound,
            ..Limits::default()
        },
    )
}

#[test]
fn a_loop_without_max_passes_fails_after_the_loop_bound() {
    let mut run = with_loop_bound(&unbounded_loop(), 2);
    run.script("test", [ok(json!({ "status": "fail" }))])
        .script("fix", [ok(json!({ "summary": "tried" }))]);
    let state = run.run();
    let failure = failure_of(&state);
    assert_eq!(failure.reason, FailureReason::LoopBoundReached);
    assert!(
        failure.detail.contains("bound of 2 passes"),
        "{}",
        failure.detail
    );
    assert_eq!(run.starts_of("test"), 2);
    assert_eq!(run.starts_of("fix"), 2);
}

#[test]
fn an_explicit_max_passes_wins_over_the_loop_bound() {
    let mut run = with_loop_bound(LOOP, 10);
    run.script("test", [ok(json!({ "status": "fail" }))])
        .script("fix", [ok(json!({ "summary": "tried" }))]);
    let failure = failure_of(&run.run());
    assert_eq!(failure.reason, FailureReason::LoopBoundReached);
    assert!(
        failure.detail.contains("bound of 3 passes"),
        "{}",
        failure.detail
    );
    assert_eq!(run.starts_of("fix"), 3);
}

const CROSS_EDGE: &str = r#"
schema = 1
name = "cross"
start = "a"

[nodes.a]
kind = "program"
output = { status = { type = "choice", values = ["pass", "b", "d"] } }
routes = [
  { when = { status = "pass" }, to = "done" },
  { when = { status = "b" }, to = "b", max_passes = 3 },
  { when = { status = "d" }, to = "d" },
]

[nodes.b]
kind = "agent"
output = { summary = { type = "text" } }
routes = [{ to = "c" }]

[nodes.c]
kind = "agent"
output = { summary = { type = "text" } }
routes = [{ to = "a" }]

[nodes.d]
kind = "agent"
output = { summary = { type = "text" } }
routes = [{ to = "c" }]

[ends.done]
kind = "success"
"#;

#[test]
fn a_cycle_reached_by_a_cross_edge_is_bounded_by_the_loop_bound() {
    let mut run = with_loop_bound(CROSS_EDGE, 2);
    run.script("a", [ok(json!({ "status": "d" }))])
        .script("d", [ok(json!({ "summary": "tried" }))])
        .script("c", [ok(json!({ "summary": "tried" }))]);
    let failure = failure_of(&run.run());
    assert_eq!(failure.reason, FailureReason::LoopBoundReached);
    assert!(
        failure.detail.contains("bound of 2 passes"),
        "{}",
        failure.detail
    );
    assert_eq!(run.starts_of("a"), 2);
}

#[test]
fn the_scheduler_never_drives_a_dispatcher() {
    let dispatcher = definition("schema = 1\nname = \"lanes\"\ndispatcher = true\n");
    let state = replay(&[Event::Created, Event::Queued]);
    assert_eq!(step(&dispatcher, &state, &Limits::default(), 4), Vec::new());
    assert!(
        plan(&dispatcher, &state, &Limits::default())
            .ready
            .is_empty()
    );
}

/// [`per_item`] with `spread = true` on its fan-out, joined `all`.
fn spread_text() -> String {
    let text = per_item("all", Some(8));
    assert_eq!(text.matches("width = 8 }").count(), 1);
    text.replace("width = 8 }", "width = 8, spread = true }")
}

fn spreading() -> Limits {
    Limits {
        place_spread: true,
        ..Limits::default()
    }
}

fn scripted(run: &mut FakeRunner, count: usize) {
    run.script("plan", [items(count)])
        .script("work", [ok(json!({ "summary": "did it" }))])
        .script("gather", [ok(json!({ "status": "joined" }))]);
}

/// The log of a spreading run whose `plan` listed `count` items, before any branch started.
fn spread_log(count: usize) -> Vec<Event> {
    let items: Vec<String> = (0..count).map(|index| format!("item {index}")).collect();
    let plan = key("plan", 1);
    vec![
        Event::Created,
        started(&plan),
        finished(&plan, json!({ "items": items })),
    ]
}

fn work_keys(count: u32) -> Vec<NodeKey> {
    (0..count)
        .map(|index| item("work", "plan", index))
        .collect()
}

fn placed(keys: Vec<NodeKey>) -> Event {
    Event::FanPlaced {
        fan: key("plan", 1),
        request: "request-1".to_string(),
        keys,
    }
}

fn returned(key: &NodeKey) -> Event {
    Event::FanReturned {
        key: key.clone(),
        reason: "given back".to_string(),
        lost: false,
    }
}

fn spreads(commands: &[Command]) -> usize {
    commands
        .iter()
        .filter(|command| matches!(command, Command::Spread { .. }))
        .count()
}

#[test]
fn a_spread_fan_out_without_place_spread_runs_as_a_plain_one() {
    let mut plain = runner(&per_item("all", Some(8)));
    scripted(&mut plain, 5);
    assert_succeeded(&plain.run());
    let mut spread = runner(&spread_text());
    scripted(&mut spread, 5);
    assert_succeeded(&spread.run());
    assert_eq!(spread.commands, plain.commands);
    assert_eq!(spread.events, plain.events);
    assert_eq!(spreads(&spread.commands), 0);
}

#[test]
fn place_spread_offers_every_branch_key_in_order_and_starts_none() {
    let definition = definition(&spread_text());
    let state = replay(&spread_log(5));
    let expected = vec![Command::Spread {
        fan: key("plan", 1),
        keys: work_keys(5),
    }];
    assert_eq!(step(&definition, &state, &spreading(), 6), expected);
    // Given again until the log places or keeps the fan.
    assert_eq!(step(&definition, &state, &spreading(), 6), expected);
    // Off, the same log starts the branches as a plain fan-out.
    let plain = step(&definition, &state, &Limits::default(), 6);
    assert_eq!(
        plain,
        work_keys(3)
            .into_iter()
            .map(Command::Start)
            .collect::<Vec<_>>()
    );
}

#[test]
fn spread_placed_keys_never_start_here_and_their_finishes_merge_at_the_join() {
    let definition = definition(&spread_text());
    let mut events = spread_log(3);
    events.push(placed(work_keys(3)));
    let state = replay(&events);
    assert_eq!(step(&definition, &state, &spreading(), 6), Vec::new());
    let mut run = FakeRunner::with_events(definition, spreading(), events);
    scripted(&mut run, 3);
    assert_succeeded(&run.run());
    assert_eq!(run.starts_of("work"), 0);
    assert_eq!(spreads(&run.commands), 0);
    assert_eq!(merges_asked(&run), 3);
    assert_eq!(run.started, vec![key("gather", 1)]);
    let state = run.state();
    assert!(state.placed.is_empty() && state.running.is_empty());
}

#[test]
fn a_kept_spread_starts_its_keys_as_plain_keys() {
    let mut run = FakeRunner::new(definition(&spread_text()), spreading());
    scripted(&mut run, 3);
    assert_succeeded(&run.run());
    assert_eq!(spreads(&run.commands), 1);
    let kept = run
        .events
        .iter()
        .filter(|event| {
            matches!(event, Event::FanKept { fan, reason }
                if *fan == key("plan", 1) && reason == "no placement seam")
        })
        .count();
    assert_eq!(kept, 1);
    for key in work_keys(3) {
        assert_eq!(run.tries(&key), 1);
    }
    // The keep comes before any start of the fan's keys.
    let kept_at = position(&run.events, |event| matches!(event, Event::FanKept { .. }));
    let first_work = position(
        &run.events,
        |event| matches!(event, Event::NodeStarted { key, .. } if key.node == "work"),
    );
    assert!(kept_at < first_work);
}

#[test]
fn a_spread_returned_key_starts_again_as_a_first_try_with_its_retries_whole() {
    let definition = definition(&spread_text());
    let keys = work_keys(3);
    let mut events = spread_log(3);
    events.push(placed(keys.clone()));
    events.push(returned(&keys[0]));
    let state = replay(&events);
    assert!(!state.running.contains_key(&keys[0]));
    assert!(
        state
            .finished
            .iter()
            .all(|finished| finished.key != keys[0])
    );
    assert_eq!(
        step(&definition, &state, &spreading(), 6),
        vec![Command::Start(keys[0].clone())]
    );
    // Two failures here are within the default two retries: the return spent none.
    let mut run = FakeRunner::with_events(definition, spreading(), events);
    scripted(&mut run, 3);
    run.script_key(
        keys[0].clone(),
        [
            Scripted::Fail(FailureReason::AgentExitedNonzero),
            Scripted::Fail(FailureReason::AgentExitedNonzero),
            ok(json!({ "summary": "third time" })),
        ],
    );
    assert_succeeded(&run.run());
    assert_eq!(run.tries(&keys[0]), 3);
    let tries: Vec<u32> = run
        .events
        .iter()
        .filter_map(|event| match event {
            Event::NodeStarted {
                key, try_number, ..
            } if *key == keys[0] => Some(*try_number),
            _ => None,
        })
        .collect();
    assert_eq!(tries, vec![1, 2, 3]);
}

#[test]
fn a_spread_placed_key_holds_no_session_or_branch_slot() {
    let limits = Limits {
        max_parallel_branches: 1,
        max_concurrent_sessions: Some(1),
        ..spreading()
    };
    let keys = work_keys(3);
    let mut events = spread_log(3);
    events.push(placed(keys.clone()));
    events.push(returned(&keys[0]));
    events.push(returned(&keys[1]));
    let mut run = FakeRunner::with_events(definition(&spread_text()), limits, events);
    // One key is still placed; a returned one starts within the limits of one all the same.
    assert!(run.apply_step());
    assert_eq!(run.started, vec![keys[0].clone()]);
    assert!(!run.apply_step(), "the limit of one still holds");
}

#[test]
fn an_empty_spread_continues_at_its_join_without_a_spread() {
    let mut run = FakeRunner::new(definition(&spread_text()), spreading());
    scripted(&mut run, 0);
    assert_succeeded(&run.run());
    assert_eq!(spreads(&run.commands), 0);
    assert_eq!(run.started, vec![key("plan", 1), key("gather", 1)]);
}

#[test]
fn a_resume_never_reruns_a_placed_key() {
    let keys = work_keys(2);
    let mut events = spread_log(2);
    events.push(placed(keys));
    events.push(Event::Halted);
    let state = replay(&events);
    assert_eq!(state.placed.len(), 2);
    assert_eq!(resume_set(&state), Vec::<NodeKey>::new());
}

#[test]
fn an_auto_fan_expands_into_shard_items() {
    use crate::schema::TypedValue;
    let items = auto_fan_items(3);
    let expected: Vec<TypedValue> = (1..=3)
        .map(|shard| TypedValue::Data(json!({ "shard": shard, "of": 3 })))
        .collect();
    assert_eq!(items, expected);
    assert!(auto_fan_items(0).is_empty());
}

/// [`FIXED`] with `spread = true` on its list route.
fn spread_list_text() -> String {
    let route = r#"routes = [{ to = ["left", "right"] }]"#;
    assert_eq!(FIXED.matches(route).count(), 1);
    FIXED.replace(
        route,
        r#"routes = [{ to = ["left", "right"], spread = true }]"#,
    )
}

fn list_scripted(run: &mut FakeRunner) {
    run.script("split", [ok(json!({ "ready": "yes" }))])
        .script("left", [ok(json!({ "summary": "l" }))])
        .script("right", [ok(json!({ "summary": "r" }))])
        .script("gather", [ok(json!({ "status": "joined" }))]);
}

/// The branch keys of the spread list fan, in list order.
fn list_keys() -> Vec<NodeKey> {
    vec![item("left", "split", 0), item("right", "split", 1)]
}

/// The log of a spreading list run whose `split` finished, before any branch started.
fn split_log() -> Vec<Event> {
    let split = key("split", 1);
    vec![
        Event::Created,
        started(&split),
        finished(&split, json!({ "ready": "yes" })),
    ]
}

#[test]
fn a_spread_list_fan_without_place_spread_runs_as_a_plain_one() {
    let mut plain = runner(FIXED);
    list_scripted(&mut plain);
    assert_succeeded(&plain.run());
    let mut spread = runner(&spread_list_text());
    list_scripted(&mut spread);
    assert_succeeded(&spread.run());
    assert_eq!(spread.commands, plain.commands);
    assert_eq!(spread.events, plain.events);
    assert_eq!(spreads(&spread.commands), 0);
}

#[test]
fn place_spread_offers_a_list_fan_in_list_order_and_starts_none() {
    let definition = definition(&spread_list_text());
    let state = replay(&split_log());
    let expected = vec![Command::Spread {
        fan: key("split", 1),
        keys: list_keys(),
    }];
    assert_eq!(step(&definition, &state, &spreading(), 6), expected);
    let plain = step(&definition, &state, &Limits::default(), 6);
    assert_eq!(
        plain,
        list_keys()
            .into_iter()
            .map(Command::Start)
            .collect::<Vec<_>>()
    );
}

#[test]
fn a_kept_spread_list_fan_starts_its_keys_as_plain_keys() {
    let mut run = FakeRunner::new(definition(&spread_list_text()), spreading());
    list_scripted(&mut run);
    assert_succeeded(&run.run());
    assert_eq!(spreads(&run.commands), 1);
    for key in list_keys() {
        assert_eq!(run.tries(&key), 1);
    }
    let kept_at = position(&run.events, |event| matches!(event, Event::FanKept { .. }));
    let first_branch = position(
        &run.events,
        |event| matches!(event, Event::NodeStarted { key, .. } if key.node == "left" || key.node == "right"),
    );
    assert!(kept_at < first_branch);
}

#[test]
fn a_spread_list_returned_key_starts_again_at_try_one() {
    let definition = definition(&spread_list_text());
    let keys = list_keys();
    let mut events = split_log();
    events.push(Event::FanPlaced {
        fan: key("split", 1),
        request: "request-1".to_string(),
        keys: keys.clone(),
    });
    events.push(returned(&keys[1]));
    let state = replay(&events);
    assert_eq!(
        step(&definition, &state, &spreading(), 6),
        vec![Command::Start(keys[1].clone())]
    );
    let mut run = FakeRunner::with_events(definition, spreading(), events);
    run.script("right", [ok(json!({ "summary": "r" }))]);
    assert!(run.apply_step());
    assert_eq!(run.started, vec![keys[1].clone()]);
    assert_eq!(run.tries(&keys[1]), 1);
}

#[test]
fn a_spread_list_fan_merges_in_list_order_at_the_join() {
    let keys = list_keys();
    let mut events = split_log();
    // The right branch finishes before the left one.
    events.push(started(&keys[0]));
    events.push(started(&keys[1]));
    events.push(finished(&keys[1], json!({ "summary": "r" })));
    events.push(finished(&keys[0], json!({ "summary": "l" })));
    let mut run = FakeRunner::with_events(definition(&spread_list_text()), spreading(), events);
    run.script("gather", [ok(json!({ "status": "joined" }))]);
    assert_succeeded(&run.run());
    let merged: Vec<_> = run
        .events
        .iter()
        .filter_map(|event| match event {
            Event::BranchMerged { join, branch, .. } => Some((join.clone(), branch.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        merged,
        vec![
            ("gather".to_string(), vec![("split".to_string(), 0)]),
            ("gather".to_string(), vec![("split".to_string(), 1)]),
        ]
    );
}

/// A side node beside a spread fan, joining the fan's join.
const PERF: &str = r#"
[nodes.perf]
kind = "agent"
output = { summary = { type = "text" } }
routes = [{ to = "gather" }]
"#;

/// [`per_item`] with a spread fan of `width` and the `perf` side node beside it.
fn beside_text(width: u32) -> String {
    let text = per_item("all", Some(width));
    let fan = format!("width = {width} }}");
    assert_eq!(text.matches(&fan).count(), 1);
    let sided = format!("width = {width}, spread = true, beside = [\"perf\"] }}");
    text.replace(&fan, &sided) + PERF
}

fn beside_runner(width: u32, count: usize) -> FakeRunner {
    let mut run = runner(&beside_text(width));
    scripted(&mut run, count);
    run.script("perf", [ok(json!({ "summary": "fast enough" }))]);
    run
}

fn failed_finish(key: &NodeKey, reason: FailureReason) -> Event {
    let mut event = finished(key, json!({}));
    if let Event::NodeFinished {
        result, failure, ..
    } = &mut event
    {
        *result = None;
        *failure = Some(Failure::new(reason, Some(key.clone()), "it broke"));
    }
    event
}

fn merged_branches(events: &[Event]) -> Vec<u32> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::BranchMerged { join, branch, .. } if join == "gather" => Some(branch[0].1),
            _ => None,
        })
        .collect()
}

#[test]
fn a_side_starts_with_the_item_branches_in_one_step() {
    let definition = definition(&beside_text(8));
    let state = replay(&spread_log(1));
    assert_eq!(
        step(&definition, &state, &Limits::default(), 6),
        vec![
            Command::Start(item("work", "plan", 0)),
            Command::Start(item("perf", "plan", 1)),
        ]
    );
}

#[test]
fn the_join_waits_for_a_slow_side() {
    let definition = definition(&beside_text(8));
    let limits = Limits::default();
    let side = item("perf", "plan", 2);
    let mut events = spread_log(2);
    for key in work_keys(2).iter().chain([&side]) {
        events.push(started(key));
    }
    for key in work_keys(2) {
        events.push(finished(&key, json!({ "summary": "did it" })));
    }
    let state = replay(&events);
    assert_eq!(step(&definition, &state, &limits, 6), Vec::new());
    assert_eq!(
        plan(&definition, &state, &limits).running,
        vec![side.clone()]
    );
    events.push(finished(&side, json!({ "summary": "slow" })));
    let commands = step(&definition, &replay(&events), &limits, 6);
    let merges: Vec<u32> = commands
        .iter()
        .filter_map(|command| match command {
            Command::MergeBranch { branch, .. } => Some(branch[0].1),
            _ => None,
        })
        .collect();
    assert_eq!(merges, vec![0, 1, 2]);
}

#[test]
fn a_join_all_merges_the_items_then_the_sides() {
    let side = item("perf", "plan", 2);
    let work = work_keys(2);
    let mut events = spread_log(2);
    for key in work.iter().chain([&side]) {
        events.push(started(key));
    }
    // The side finishes first, then the items in reverse.
    events.push(finished(&side, json!({ "summary": "fast" })));
    events.push(finished(&work[1], json!({ "summary": "b" })));
    events.push(finished(&work[0], json!({ "summary": "a" })));
    let mut run = FakeRunner::with_events(definition(&beside_text(8)), Limits::default(), events);
    run.script("gather", [ok(json!({ "status": "joined" }))]);
    assert_succeeded(&run.run());
    assert_eq!(merged_branches(&run.events), vec![0, 1, 2]);
}

#[test]
fn the_fan_width_limit_counts_items_only() {
    let mut run = beside_runner(2, 2);
    assert_succeeded(&run.run());
    assert_eq!(run.starts_of("work"), 2);
    assert_eq!(run.tries(&item("perf", "plan", 2)), 1);

    let mut run = beside_runner(2, 3);
    let failure = failure_of(&run.run());
    assert_eq!(failure.reason, FailureReason::BranchLimitExceeded);
    assert!(failure.detail.starts_with("3 items"), "{}", failure.detail);
    assert_eq!(run.starts_of("perf"), 0);
}

#[test]
fn an_empty_list_with_a_side_runs_the_side_then_the_join() {
    let mut run = beside_runner(8, 0);
    assert_succeeded(&run.run());
    assert_eq!(
        run.started,
        vec![key("plan", 1), item("perf", "plan", 0), key("gather", 1)]
    );
    assert_eq!(merged_branches(&run.events), vec![0]);
}

#[test]
fn a_side_failure_fails_the_run_once_running_keys_end() {
    let definition = definition(&beside_text(8));
    let limits = Limits {
        retries: 0,
        ..Limits::default()
    };
    let work = item("work", "plan", 0);
    let side = item("perf", "plan", 1);
    let mut events = spread_log(1);
    events.push(started(&work));
    events.push(started(&side));
    events.push(failed_finish(&side, FailureReason::AgentExitedNonzero));
    // The item branch still runs: nothing new starts and the run does not end yet.
    assert_eq!(step(&definition, &replay(&events), &limits, 6), Vec::new());
    events.push(finished(&work, json!({ "summary": "did it" })));
    let commands = step(&definition, &replay(&events), &limits, 6);
    let [Command::End { state, failure }] = commands.as_slice() else {
        panic!("expected one end, got {commands:?}");
    };
    assert_eq!(*state, EndState::Failed);
    let failure = failure.clone().expect("a failure");
    assert_eq!(failure.reason, FailureReason::AgentExitedNonzero);
    assert_eq!(failure.node, Some(side));
}

#[test]
fn a_replayed_log_never_starts_a_side_key_twice() {
    let definition = definition(&beside_text(8));
    let limits = Limits::default();
    let mut run = beside_runner(8, 2);
    assert_succeeded(&run.run());
    assert_eq!(run.tries(&item("perf", "plan", 2)), 1);
    for end in 1..=run.events.len() {
        let state = replay(&run.events[..end]);
        let commands = step(&definition, &state, &limits, 6);
        let again = step(&definition, &replay(&run.events[..end]), &limits, 6);
        assert_eq!(commands, again, "the same log gives the same commands");
        for command in &commands {
            if let Command::Start(key) = command {
                assert!(!state.running.contains_key(key), "{key:?} started twice");
            }
        }
    }
}

#[test]
fn choose_width_carries_the_side_count() {
    let auto = r#"to = "work", width = "auto", max_width = 4, spread = true"#;
    let plain = per_item("all", None).replace(r#"to = "work""#, auto);
    assert_eq!(plain.matches(auto).count(), 1);
    let sided = plain.replace(auto, &format!("{auto}, beside = [\"perf\"]")) + PERF;
    let state = replay(&spread_log(2));
    for (text, sides) in [(plain, 0), (sided, 1)] {
        assert_eq!(
            step(&definition(&text), &state, &Limits::default(), 6),
            vec![Command::ChooseWidth {
                fan: key("plan", 1),
                min: 1,
                max: 4,
                local: 4,
                spread: true,
                work: None,
                over: "items".to_string(),
                sides,
            }]
        );
    }
}

/// One agent whose result routes by `verdict` to a success end, a failure end or a give back end.
const GIVE_BACK_TEXT: &str = r#"
schema = 1
name = "giveback"
start = "work"

[nodes.work]
kind = "agent"
output = { verdict = { type = "text" } }
routes = [
  { when = { verdict = "good" }, to = "done" },
  { when = { verdict = "bad" }, to = "broken" },
  { when = { verdict = "later" }, to = "later" },
]

[ends.done]
kind = "success"

[ends.broken]
kind = "failure"
reason = "it broke"

[ends.later]
kind = "give_back"
reason = "no hosted job is free"
"#;

fn end_commands(verdict: &str) -> Vec<Command> {
    let definition = definition(GIVE_BACK_TEXT);
    let work = key("work", 1);
    let events = vec![
        Event::Created,
        started(&work),
        finished(&work, json!({ "verdict": verdict })),
    ];
    step(&definition, &replay(&events), &Limits::default(), 6)
}

#[test]
fn reaching_a_give_back_end_gives_the_task_back() {
    assert_eq!(
        end_commands("later"),
        vec![Command::GiveBack {
            end: "later".to_string(),
            from: key("work", 1),
            reason: "no hosted job is free".to_string(),
        }]
    );
}

#[test]
fn success_and_failure_ends_still_end_the_run() {
    let commands = end_commands("good");
    let [Command::End { state, failure }] = commands.as_slice() else {
        panic!("expected one end");
    };
    assert_eq!((*state, failure.is_none()), (EndState::Succeeded, true));
    let commands = end_commands("bad");
    let [Command::End { state, failure }] = commands.as_slice() else {
        panic!("expected one end");
    };
    assert_eq!((*state, failure.is_some()), (EndState::Failed, true));
}
