//! Tests of the ledger rows rebuilt from a run's records, their redaction and retention, and the
//! snapshot files. The runs are synthetic, with made-up ids, times and tokens.

use bongos_workflow_model::failure::{Failure, FailureReason};
use bongos_workflow_model::record::{
    EnvWait, Event, JudgeVerdict, NodeKey, ResumeWhy, Route, RunState, RunSubject, RunToml,
    StartedBy, Tokens, VerifyOutcome, VerifyPhase, WaitAction, replay,
};
use bongos_workflow_model::{PrereqPoint, PrereqWait};
use chrono::{DateTime, Utc};
use std::collections::BTreeMap;

use crate::hook::LogLine;
use crate::ledger::{
    JobOutcome, Row, RowsContext, StepKind, StepOutcome, Verified, WaitKind, export_files,
    fold_refusals, import_rows, job_key, month_of, refusal_counts, rows_for, step_key, wait_key,
};
use crate::secrets::{PROJECT_LIST, PatternList, SecretPatterns};

const RUN: &str = "0190aaaa-0000-7000-8000-000000000001";
const TOKEN_PATTERN: &str = "tok_[A-Za-z0-9]{12}";

fn at(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text)
        .unwrap()
        .with_timezone(&Utc)
}

fn now() -> DateTime<Utc> {
    at("2026-12-01T12:00:00Z")
}

fn run_toml() -> RunToml {
    RunToml {
        schema: 1,
        id: RUN.to_string(),
        workflow: "ship".to_string(),
        layer: "project".to_string(),
        subject: RunSubject::Task {
            id: "task-1".to_string(),
        },
        task_id: "task-1".to_string(),
        created: "2026-12-01T10:00:00Z".to_string(),
        started_by: StartedBy::Lane,
        parent: None,
        lane: Some(bongos_workflow_model::record::LaneRef {
            id: "build-1".to_string(),
            kind: "build".to_string(),
        }),
        unattended: None,
        origin: None,
        tree: None,
        definitions: None,
        env: Vec::new(),
        lane_dirs: BTreeMap::new(),
        todo: None,
        repos: Vec::new(),
        inputs: Vec::new(),
        attempts: Vec::new(),
        test_mode: false,
        pass_limits: Vec::new(),
        node_tiers: Vec::new(),
    }
}

fn patterns() -> SecretPatterns {
    SecretPatterns::compile(&[PatternList::new(PROJECT_LIST, &[TOKEN_PATTERN.to_string()])])
}

fn key(node: &str) -> NodeKey {
    NodeKey::new(node, 1)
}

fn route(tier: &str, model: &str) -> Event {
    routed("work", tier, model)
}

fn routed(node: &str, tier: &str, model: &str) -> Event {
    Event::NodeRouted {
        key: key(node),
        route: Route {
            tier: tier.to_string(),
            runner: "claude".to_string(),
            model: Some(model.to_string()),
            effort: None,
            rule: "rule-1".to_string(),
            escalated_from: None,
        },
        commit: "abc".to_string(),
        effort_dropped: false,
    }
}

fn started(node: &str, try_number: u32) -> Event {
    Event::NodeStarted {
        key: key(node),
        try_number,
        pid: 0,
        pid_start_time: 0,
    }
}

fn finished(
    node: &str,
    try_number: u32,
    cost_usd: f64,
    turns: u32,
    elapsed_ms: u64,
    tokens: Option<Tokens>,
    failure: Option<Failure>,
) -> Event {
    Event::NodeFinished {
        key: key(node),
        try_number,
        result: failure
            .is_none()
            .then(|| serde_json::json!({ "summary": "ok" })),
        failure,
        cost_usd,
        turns: Some(turns),
        elapsed_ms,
        session_id: Some("sess-1".to_string()),
        confinement_refusals: Vec::new(),
        tokens,
        stop: Default::default(),
    }
}

fn tokens(input: u64, output: u64) -> Option<Tokens> {
    Some(Tokens {
        input,
        output,
        cache_read: 0,
        cache_write: 0,
    })
}

fn rows(events: &[Event], ctx_prior: &[Row]) -> Vec<Row> {
    let state = replay(events);
    build(events, &state, ctx_prior, &BTreeMap::new(), now())
}

fn build(
    events: &[Event],
    state: &RunState,
    prior: &[Row],
    logs: &BTreeMap<(String, u32), Vec<LogLine>>,
    at_time: DateTime<Utc>,
) -> Vec<Row> {
    let tiers = vec!["light".to_string(), "heavy".to_string()];
    rows_for(
        &run_toml(),
        state,
        events,
        &RowsContext {
            now: at_time,
            patterns: &patterns(),
            tier_order: &tiers,
            policy_logs: logs,
            prior,
            refusal_retention_days: 90,
            graph_cannot_arrive: None,
        },
    )
}

fn jobs(rows: &[Row]) -> Vec<&crate::ledger::JobRow> {
    rows.iter()
        .filter_map(|row| match row {
            Row::Job(job) => Some(job),
            _ => None,
        })
        .collect()
}

fn steps(rows: &[Row]) -> Vec<&crate::ledger::StepRow> {
    rows.iter()
        .filter_map(|row| match row {
            Row::Step(step) => Some(step),
            _ => None,
        })
        .collect()
}

fn waits(rows: &[Row]) -> Vec<&crate::ledger::WaitRow> {
    rows.iter()
        .filter_map(|row| match row {
            Row::Wait(wait) => Some(wait),
            _ => None,
        })
        .collect()
}

fn succeeded_run() -> Vec<Event> {
    vec![
        Event::Created,
        route("light", "model-light"),
        started("work", 1),
        finished("work", 1, 0.5, 3, 90_000, tokens(100, 20), None),
        routed("review", "heavy", "model-heavy"),
        started("review", 1),
        finished("review", 1, 1.25, 4, 30_000, tokens(50, 10), None),
        Event::Verifying {
            phase: VerifyPhase::Pre,
        },
        Event::Verified {
            phase: VerifyPhase::Pre,
            outcome: VerifyOutcome::Passed,
        },
        Event::Judged {
            verdict: JudgeVerdict::Pass,
            why: "the work is there".to_string(),
        },
        Event::Ended {
            state: bongos_workflow_model::record::EndState::Succeeded,
            failure: None,
            note: None,
        },
    ]
}

#[test]
fn a_test_mode_run_makes_a_test_mode_job_row_and_an_ordinary_run_does_not() {
    let events = succeeded_run();
    let state = replay(&events);
    let tiers = vec!["light".to_string(), "heavy".to_string()];
    let rows_of = |run: &RunToml| {
        rows_for(
            run,
            &state,
            &events,
            &RowsContext {
                now: now(),
                patterns: &patterns(),
                tier_order: &tiers,
                policy_logs: &BTreeMap::new(),
                prior: &[],
                refusal_retention_days: 90,
                graph_cannot_arrive: None,
            },
        )
    };
    let mut test_run = run_toml();
    test_run.test_mode = true;
    let test_rows = rows_of(&test_run);
    assert!(jobs(&test_rows)[0].test_mode);
    let ordinary_rows = rows_of(&run_toml());
    assert!(!jobs(&ordinary_rows)[0].test_mode);
    // An ordinary row writes no `test_mode`.
    let json = serde_json::to_string(jobs(&ordinary_rows)[0]).unwrap();
    assert!(!json.contains("test_mode"), "{json}");
}

#[test]
fn a_job_row_without_test_mode_reads_as_not_a_test_run() {
    let job: crate::ledger::JobRow = serde_json::from_value(serde_json::json!({
        "run": RUN, "workflow": "ship", "subject": "task:t",
        "started": "2026-12-01T10:00:00Z", "outcome": "succeeded",
    }))
    .unwrap();
    assert!(!job.test_mode);
}

#[test]
fn a_run_is_one_job_row_with_its_numbers_and_its_steps() {
    let rows = rows(&succeeded_run(), &[]);
    let jobs = jobs(&rows);
    assert_eq!(jobs.len(), 1);
    let job = jobs[0];
    assert_eq!(job.run, RUN);
    assert_eq!(job.lane.as_deref(), Some("build-1"));
    assert_eq!(job.subject, "task:task-1");
    assert_eq!(job.outcome, JobOutcome::Succeeded);
    assert!((job.cost_usd - 1.75).abs() < 1e-9);
    assert_eq!(job.turns, 7);
    assert_eq!(job.tokens.input, 150);
    assert_eq!(job.tokens.output, 30);
    assert!((job.minutes_active - 2.0).abs() < 1e-9);
    assert_eq!(job.minutes_waiting, 0.0);
    assert_eq!(job.tier_max.as_deref(), Some("heavy"));
    assert_eq!(job.model.as_deref(), Some("model-heavy"));
    assert_eq!(job.verified, Some(Verified::Passed));
    assert_eq!(job.ended.as_deref(), Some("2026-12-01T12:00:00Z"));

    let steps = steps(&rows);
    let kinds: Vec<(&str, StepKind)> = steps
        .iter()
        .map(|step| (step.key.as_str(), step.kind))
        .collect();
    assert_eq!(
        kinds,
        [
            ("judge", StepKind::Judge),
            ("review#1", StepKind::Agent),
            ("verify/pre", StepKind::Check),
            ("work#1", StepKind::Agent),
        ]
    );
    let work = steps.iter().find(|step| step.node == "work").unwrap();
    assert_eq!(work.tier.as_deref(), Some("light"));
    assert_eq!(work.model.as_deref(), Some("model-light"));
    assert_eq!(work.outcome, StepOutcome::Succeeded);
    assert_eq!(work.turns, 3);
    assert_eq!(work.seconds, 90.0);
    // Every key is its own row.
    let mut keys: Vec<String> = rows.iter().map(Row::key).collect();
    keys.sort();
    keys.dedup();
    assert_eq!(keys.len(), rows.len());
    assert!(keys.contains(&job_key(RUN)));
    assert!(keys.contains(&step_key(RUN, "work#1", 1)));
}

#[test]
fn a_usage_wait_shows_zero_tokens_and_one_probe_row() {
    let limit = Failure::new(
        FailureReason::UsageLimit,
        Some(key("work")),
        "limit reached",
    );
    let events = vec![
        Event::Created,
        route("light", "model-light"),
        started("work", 1),
        finished("work", 1, 0.0, 0, 5_000, None, Some(limit.clone())),
        Event::UsageLimited {
            key: key("work"),
            runner: "claude".to_string(),
            resets_at: None,
            session_id: Some("sess-1".to_string()),
        },
        Event::EnvWaitStarted {
            key: Some(key("work")),
            wait: EnvWait::for_failure(&limit, WaitAction::Wait, "2026-12-01T10:30:00Z"),
        },
        Event::UsageProbe {
            ok: false,
            cost_usd: 0.0,
        },
        Event::EnvRechecked {
            key: Some(key("work")),
            ok: false,
            reading: "still limited".to_string(),
        },
    ];
    let rows = rows(&events, &[]);
    let job = jobs(&rows)[0].clone();
    assert_eq!(job.outcome, JobOutcome::Waiting);
    assert_eq!(job.tokens, Tokens::default());
    assert!((job.minutes_waiting - 90.0).abs() < 1e-9);
    let probes: Vec<_> = steps(&rows)
        .into_iter()
        .filter(|step| step.kind == StepKind::Probe)
        .collect();
    assert_eq!(probes.len(), 1);
    assert_eq!(probes[0].tokens, Tokens::default());
    assert_eq!(probes[0].cost_usd, 0.0);
    // The wait is not a step: no row but the stopped try and the probe holds steps.
    assert_eq!(steps(&rows).len(), 2);
    let waits = waits(&rows);
    assert_eq!(waits.len(), 1);
    assert_eq!(waits[0].kind, WaitKind::Environment);
    assert_eq!(waits[0].reason, "usage limit reached");
    assert_eq!(waits[0].class, "environment");
    assert_eq!(waits[0].probes, 1);
    assert_eq!(waits[0].until, None);
    let stopped = steps(&rows)
        .into_iter()
        .find(|step| step.kind == StepKind::Agent)
        .unwrap()
        .clone();
    assert_eq!(stopped.outcome, StepOutcome::Waiting);
}

#[test]
fn a_cleared_wait_keeps_the_time_it_first_cleared_at() {
    let failure = Failure::new(FailureReason::NetworkUnavailable, Some(key("work")), "down");
    let mut events = vec![
        Event::Created,
        started("work", 1),
        finished("work", 1, 0.0, 0, 1_000, None, Some(failure.clone())),
        Event::EnvWaitStarted {
            key: Some(key("work")),
            wait: EnvWait::for_failure(&failure, WaitAction::Wait, "2026-12-01T10:00:00Z"),
        },
    ];
    let open = rows(&events, &[]);
    assert_eq!(waits(&open)[0].until, None);
    events.push(Event::EnvWaitCleared {
        key: Some(key("work")),
        by: bongos_workflow_model::record::ClearedBy::Probe,
        at: None,
    });
    let first = rows(&events, &open);
    assert_eq!(
        waits(&first)[0].until.as_deref(),
        Some("2026-12-01T12:00:00Z")
    );
    // Later, with the clock moved on, the kept time stays.
    let state = replay(&events);
    let later = build(
        &events,
        &state,
        &first,
        &BTreeMap::new(),
        at("2026-12-02T00:00:00Z"),
    );
    assert_eq!(
        waits(&later)[0].until.as_deref(),
        Some("2026-12-01T12:00:00Z")
    );
    assert!((jobs(&later)[0].minutes_waiting - 120.0).abs() < 1e-9);
}

#[test]
fn no_row_holds_a_secret_or_more_than_two_hundred_characters() {
    let secret = "tok_AbCdEfGhIjKl";
    let failure = Failure::new(
        FailureReason::ProgramExitedNonzero,
        Some(key("work")),
        format!("exit 1 with {secret} {}", "x".repeat(400)),
    );
    let events = vec![
        Event::Created,
        route("light", "model-light"),
        started("work", 1),
        finished(
            "work",
            1,
            0.1,
            1,
            1_000,
            tokens(1, 1),
            Some(failure.clone()),
        ),
        Event::PolicyTally {
            key: key("work"),
            refused: 1,
            counted: 0,
            stopped: 0,
            asked: Vec::new(),
        },
        Event::Judged {
            verdict: JudgeVerdict::Halt,
            why: format!("leaked {secret}"),
        },
        Event::Ended {
            state: bongos_workflow_model::record::EndState::Failed,
            failure: Some(failure),
            note: None,
        },
    ];
    let state = replay(&events);
    let mut logs = BTreeMap::new();
    logs.insert(
        ("work#1".to_string(), 1),
        vec![
            LogLine {
                at: "2026-12-01T10:05:00Z".to_string(),
                tool: "Bash".to_string(),
                command: format!("curl -H 'Authorization: {secret}' {}", "y".repeat(500)),
                rule: Some("no-curl".to_string()),
                decision: "refuse".to_string(),
                ..LogLine::default()
            },
            LogLine {
                at: "2026-12-01T10:06:00Z".to_string(),
                tool: "Read".to_string(),
                command: "a file".to_string(),
                decision: "allow".to_string(),
                ..LogLine::default()
            },
        ],
    );
    let rows = build(&events, &state, &[], &logs, now());
    for row in &rows {
        let shown = format!("{row:?}");
        assert!(!shown.contains(secret), "{shown}");
        let value = serde_json::to_string(
            &match row {
                Row::Job(row) => serde_json::to_value(row),
                Row::Step(row) => serde_json::to_value(row),
                Row::Wait(row) => serde_json::to_value(row),
                Row::Refusal(row) => serde_json::to_value(row),
                Row::RefusalMonth(row) => serde_json::to_value(row),
                Row::Lane(row) => serde_json::to_value(row),
                Row::Dispatcher(row) => serde_json::to_value(row),
                Row::Sample(row) => serde_json::to_value(row),
            }
            .unwrap(),
        )
        .unwrap();
        assert!(!value.contains(secret));
    }
    let refusals: Vec<_> = rows
        .iter()
        .filter_map(|row| match row {
            Row::Refusal(refusal) => Some(refusal),
            _ => None,
        })
        .collect();
    // The refused call is listed once, the allowed one not at all.
    assert_eq!(refusals.len(), 1);
    assert_eq!(refusals[0].rule, "no-curl");
    assert_eq!(refusals[0].tool, "Bash");
    assert!(
        refusals[0]
            .command_redacted
            .contains("[redacted: secret pattern 1")
    );
    assert!(refusals[0].command_redacted.chars().count() <= 201);
    let job = jobs(&rows)[0].clone();
    assert_eq!(job.outcome, JobOutcome::Failed);
    let failure = job.failure.unwrap();
    assert_eq!(failure.class, "task");
    assert!(failure.detail.chars().count() <= 201);
    assert!(!failure.detail.contains(secret));
}

#[test]
fn a_tally_without_a_log_still_lists_its_refusals() {
    let events = vec![
        Event::Created,
        started("work", 1),
        finished("work", 1, 0.0, 1, 1_000, None, None),
        Event::PolicyTally {
            key: key("work"),
            refused: 2,
            counted: 0,
            stopped: 1,
            asked: Vec::new(),
        },
    ];
    let rows = rows(&events, &[]);
    let decisions: Vec<&str> = rows
        .iter()
        .filter_map(|row| match row {
            Row::Refusal(refusal) => Some(refusal.decision.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(decisions, ["refuse", "refuse", "stop"]);
}

#[test]
fn a_prerequisite_wait_is_a_wait_row_and_its_step_outcome_is_waiting() {
    let mut events = vec![
        Event::Created,
        started("work", 1),
        Event::NodeFinished {
            key: key("work"),
            try_number: 1,
            result: Some(serde_json::json!({ "bongos_prerequisite": { "target": "t-2" } })),
            failure: None,
            cost_usd: 0.2,
            turns: Some(2),
            elapsed_ms: 2_000,
            session_id: Some("sess-1".to_string()),
            confinement_refusals: Vec::new(),
            tokens: tokens(5, 5),
            stop: Default::default(),
        },
        Event::PrereqWaitStarted {
            key: key("work"),
            wait: PrereqWait {
                target: "t-2".to_string(),
                todo: None,
                point: PrereqPoint::Task(bongos_work_model::UnblockPoint::Merged),
                needs: "the parser".to_string(),
                why: "no parser yet".to_string(),
                since: "2026-12-01T11:00:00Z".to_string(),
                goal: "build the parser".to_string(),
            },
        },
    ];
    let rows_open = rows(&events, &[]);
    let step = steps(&rows_open)[0].clone();
    assert_eq!(step.outcome, StepOutcome::Waiting);
    let waits_open = waits(&rows_open);
    assert_eq!(waits_open.len(), 1);
    assert_eq!(waits_open[0].kind, WaitKind::Prerequisite);
    assert_eq!(waits_open[0].waits_for, "t-2 at merged: the parser");
    assert_eq!(waits_open[0].action, "wait");
    assert_eq!(jobs(&rows_open)[0].outcome, JobOutcome::Waiting);
    assert!((jobs(&rows_open)[0].minutes_waiting - 60.0).abs() < 1e-9);

    events.push(Event::PrereqWaitCleared {
        key: key("work"),
        by: bongos_workflow_model::PrereqCleared::Reached,
        text: "it is merged".to_string(),
    });
    let cleared = rows(&events, &rows_open);
    assert_eq!(
        waits(&cleared)[0].until.as_deref(),
        Some("2026-12-01T12:00:00Z")
    );
    assert_eq!(steps(&cleared)[0].outcome, StepOutcome::Waiting);
    assert_eq!(waits(&cleared)[0].key.as_deref(), Some("work#1"));
    assert_eq!(
        wait_key(RUN, 1),
        "wait/0190aaaa-0000-7000-8000-000000000001/1"
    );
}

fn parked_with_latch(why: bongos_workflow_model::CannotArrive) -> Vec<Event> {
    vec![
        Event::Created,
        started("work", 1),
        finished("work", 1, 0.0, 1, 1_000, None, None),
        Event::PrereqWaitStarted {
            key: key("work"),
            wait: PrereqWait {
                target: "t-2".to_string(),
                todo: None,
                point: PrereqPoint::Task(bongos_work_model::UnblockPoint::Merged),
                needs: "the parser".to_string(),
                why: "no parser yet".to_string(),
                since: "2026-12-01T11:00:00Z".to_string(),
                goal: "build the parser".to_string(),
            },
        },
        Event::PrereqCannotArrive {
            key: key("work"),
            why,
        },
    ]
}

fn action_with(events: &[Event], graph: Option<&std::collections::BTreeSet<NodeKey>>) -> String {
    let state = replay(events);
    let tiers = Vec::new();
    let rows = rows_for(
        &run_toml(),
        &state,
        events,
        &RowsContext {
            now: now(),
            patterns: &patterns(),
            tier_order: &tiers,
            policy_logs: &BTreeMap::new(),
            prior: &[],
            refusal_retention_days: 90,
            graph_cannot_arrive: graph,
        },
    );
    waits(&rows)[0].action.clone()
}

// With the graph on, an `Other` latch is the graph's own past verdict and is not read as truth;
// the graph's answer and 53's own variants decide.
#[test]
fn with_the_graph_on_the_wait_row_takes_its_arrival_from_the_graph_and_not_an_other_latch() {
    let other = bongos_workflow_model::CannotArrive::Other {
        text: "a waits for b, which waits for a".to_string(),
    };
    let latched = parked_with_latch(other);
    let none = std::collections::BTreeSet::new();
    let cycle = std::collections::BTreeSet::from([key("work")]);
    assert_eq!(
        action_with(&latched, None),
        "ask",
        "the graph off: the latch"
    );
    assert_eq!(action_with(&latched, Some(&none)), "wait", "a broken cycle");
    assert_eq!(action_with(&latched, Some(&cycle)), "ask", "a cycle");

    let own = parked_with_latch(bongos_workflow_model::CannotArrive::OwnTask);
    assert_eq!(
        action_with(&own, Some(&none)),
        "ask",
        "53's own variants count"
    );
}

#[test]
fn a_resumed_try_and_a_lost_session_are_noted_on_their_steps() {
    let events = vec![
        Event::Created,
        started("work", 1),
        finished("work", 1, 0.0, 1, 1_000, None, None),
        Event::SessionResumed {
            key: key("work"),
            session_id: "sess-1".to_string(),
            n: 1,
            why: ResumeWhy::UsageLimit,
        },
        started("work", 2),
        finished("work", 2, 0.0, 1, 1_000, None, None),
        Event::SessionLost {
            key: key("work"),
            why: "gone".to_string(),
        },
    ];
    let rows = rows(&events, &[]);
    let steps = steps(&rows);
    assert_eq!(steps[0].resumed, None);
    assert!(!steps[0].session_lost);
    assert_eq!(steps[1].resumed, Some(ResumeWhy::UsageLimit));
    assert!(steps[1].session_lost);
}

#[test]
fn a_person_passing_the_checks_is_recorded_on_the_job_and_a_step() {
    let events = vec![
        Event::Created,
        Event::Halted,
        Event::Verified {
            phase: VerifyPhase::Pre,
            outcome: VerifyOutcome::PassedByPerson {
                by: "ana".to_string(),
            },
        },
    ];
    let rows = rows(&events, &[]);
    assert_eq!(
        jobs(&rows)[0].verified,
        Some(Verified::PassedByPerson {
            by: "ana".to_string()
        })
    );
    assert_eq!(steps(&rows)[0].detail, "passed by ana");
}

#[test]
fn heals_and_the_end_survive_a_rebuild() {
    let events = succeeded_run();
    let mut first = rows(&events, &[]);
    if let Some(Row::Job(job)) = first.first_mut() {
        job.heals = Some(2);
        job.ended = Some("2026-12-01T11:30:00Z".to_string());
    }
    let again = rows(&events, &first);
    assert_eq!(jobs(&again)[0].heals, Some(2));
    assert_eq!(
        jobs(&again)[0].ended.as_deref(),
        Some("2026-12-01T11:30:00Z")
    );
}

fn refusal(rule: &str, time: &str) -> crate::ledger::RefusalRow {
    crate::ledger::RefusalRow {
        run: RUN.to_string(),
        key: "work#1".to_string(),
        n: 1,
        at: time.to_string(),
        tool: "Bash".to_string(),
        command_redacted: String::new(),
        rule: rule.to_string(),
        decision: "refuse".to_string(),
    }
}

#[test]
fn refusals_past_retention_fold_into_monthly_counts() {
    let rows = vec![
        refusal("no-curl", "2026-08-01T10:00:00Z"),
        refusal("no-curl", "2026-08-15T10:00:00Z"),
        refusal("no-rm", "2026-08-15T10:00:00Z"),
        refusal("no-curl", "2026-11-20T10:00:00Z"),
    ];
    let (kept, folded) = fold_refusals(rows, now(), 90);
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].at, "2026-11-20T10:00:00Z");
    let counts: Vec<(String, String, u32)> = folded
        .iter()
        .map(|month| (month.month.clone(), month.rule.clone(), month.count))
        .collect();
    assert_eq!(
        counts,
        [
            ("2026-08".to_string(), "no-curl".to_string(), 2),
            ("2026-08".to_string(), "no-rm".to_string(), 1),
        ]
    );
    // The edge: a row exactly at the limit is kept.
    let (kept, folded) = fold_refusals(vec![refusal("r", "2026-09-02T12:00:00Z")], now(), 90);
    assert_eq!((kept.len(), folded.len()), (1, 0));
    // Live and folded refusals are counted together.
    let all: Vec<Row> = kept
        .into_iter()
        .map(Row::Refusal)
        .chain(
            fold_refusals(vec![refusal("r", "2026-01-02T12:00:00Z")], now(), 90)
                .1
                .into_iter()
                .map(Row::RefusalMonth),
        )
        .collect();
    let counts = refusal_counts(&all);
    assert_eq!(counts[&("2026-09".to_string(), "r".to_string())], 1);
    assert_eq!(counts[&("2026-01".to_string(), "r".to_string())], 1);
    assert_eq!(month_of("2026-09-02T12:00:00Z"), "2026-09");
    assert_eq!(month_of("x"), "unknown");
}

#[test]
fn rows_read_back_from_their_values() {
    let all = rows(&succeeded_run(), &[]);
    for row in all {
        let value = row.to_value().unwrap();
        let back = Row::from_value(&row.key(), value).unwrap().unwrap();
        assert_eq!(back, row);
    }
    assert_eq!(
        Row::from_value("other/x", toml::Value::Boolean(true)).unwrap(),
        None
    );
}

#[test]
fn the_snapshot_files_rebuild_job_step_and_wait_rows() {
    let limit = Failure::new(
        FailureReason::UsageLimit,
        Some(key("work")),
        "limit\treached",
    );
    let events = vec![
        Event::Created,
        started("work", 1),
        finished("work", 1, 0.0, 0, 5_000, None, Some(limit.clone())),
        Event::UsageLimited {
            key: key("work"),
            runner: "claude".to_string(),
            resets_at: None,
            session_id: None,
        },
        Event::EnvWaitStarted {
            key: Some(key("work")),
            wait: EnvWait::for_failure(&limit, WaitAction::Wait, "2026-12-01T10:30:00Z"),
        },
        Event::UsageProbe {
            ok: false,
            cost_usd: 0.0,
        },
    ];
    let mut all = rows(&events, &[]);
    all.extend(
        rows(&succeeded_run(), &[])
            .into_iter()
            .map(|row| match row {
                Row::Job(mut job) => {
                    job.run = "other".to_string();
                    job.started = "2026-11-02T10:00:00Z".to_string();
                    Row::Job(job)
                }
                Row::Step(mut step) => {
                    step.run = "other".to_string();
                    Row::Step(step)
                }
                other => other,
            }),
    );
    all.push(Row::Refusal(refusal("no-curl", "2026-12-01T10:00:00Z")));
    let files = export_files(&all).unwrap();
    let names: Vec<&str> = files.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(
        names,
        [
            "jobs-2026-11.tsv",
            "jobs-2026-12.tsv",
            "waits.tsv",
            "refusals-summary.tsv",
            "samples-summary.tsv"
        ]
    );
    let december = &files[1].1;
    let first = december.lines().next().unwrap();
    assert!(first.starts_with(&format!("job\t{RUN}\tship\t")), "{first}");
    assert!(december.lines().nth(1).unwrap().starts_with("\tstep\t"));
    assert_eq!(files[3].1, "2026-12\tno-curl\t1\n");

    let mut back = import_rows(&files).unwrap();
    let mut expected: Vec<Row> = all
        .into_iter()
        .filter(|row| matches!(row, Row::Job(_) | Row::Step(_) | Row::Wait(_)))
        .collect();
    back.sort_by_key(Row::key);
    expected.sort_by_key(Row::key);
    assert_eq!(back, expected);

    let bad = vec![("other.tsv".to_string(), String::new())];
    assert!(import_rows(&bad).is_err());
    let broken = vec![("waits.tsv".to_string(), "wait\tx\n".to_string())];
    assert!(import_rows(&broken).is_err());
}

#[test]
fn the_agent_step_of_a_progress_report_is_a_report_step() {
    let events = succeeded_run();
    let state = replay(&events);
    let mut run = run_toml();
    run.workflow = crate::progress::WORKFLOW.to_string();
    let tiers = vec!["light".to_string()];
    let rows = rows_for(
        &run,
        &state,
        &events,
        &RowsContext {
            now: now(),
            patterns: &patterns(),
            tier_order: &tiers,
            policy_logs: &BTreeMap::new(),
            prior: &[],
            refusal_retention_days: 90,
            graph_cannot_arrive: None,
        },
    );
    let steps = steps(&rows);
    let work = steps.iter().find(|step| step.node == "work").unwrap();
    assert_eq!(work.kind, StepKind::Report);
    assert!((work.cost_usd - 0.5).abs() < 1e-9);
}

#[test]
fn a_job_and_a_step_row_without_the_hosted_fields_still_read() {
    let job: crate::ledger::JobRow = serde_json::from_value(serde_json::json!({
        "run": RUN, "workflow": "ship", "subject": "task:t",
        "started": "2026-12-01T10:00:00Z", "outcome": "succeeded",
    }))
    .unwrap();
    assert_eq!(
        (&job.system[..], &job.runs_on[..], &job.run_url[..]),
        ("", "", "")
    );
    assert_eq!(job.bongos_version, "");
    let step: crate::ledger::StepRow = serde_json::from_value(serde_json::json!({
        "run": RUN, "key": "work#1", "try": 1, "node": "work", "kind": "agent",
        "outcome": "succeeded",
    }))
    .unwrap();
    assert!(!step.gate_not_asked);
}

#[test]
fn the_export_carries_the_hosted_columns_and_an_old_line_still_imports() {
    let events = succeeded_run();
    let mut all = rows(&events, &[]);
    for row in &mut all {
        if let Row::Job(job) = row {
            job.system = "github".to_string();
            job.runs_on = "ubuntu-latest".to_string();
            job.bongos_version = "0.9.1".to_string();
            job.run_url = "https://example.test/runs/7".to_string();
        }
        if let Row::Step(step) = row {
            step.gate_not_asked = true;
        }
    }
    let files = export_files(&all).unwrap();
    let text = &files
        .iter()
        .find(|(name, _)| name.starts_with("jobs-"))
        .unwrap()
        .1;
    let first = text.lines().next().unwrap();
    assert!(
        first.contains("\tgithub\tubuntu-latest\t0.9.1\thttps://example.test/runs/7\t"),
        "{first}"
    );
    let back = import_rows(&files).unwrap();
    let job = jobs(&back)[0].clone();
    assert_eq!(job.system, "github");
    assert_eq!(job.run_url, "https://example.test/runs/7");
    assert!(steps(&back).iter().all(|step| step.gate_not_asked));

    // A line written before the columns existed has fewer cells and no new keys.
    let json = r#"{"run":"run-1","workflow":"ship","subject":"task:t","started":"2026-12-01T10:00:00Z","outcome":"succeeded"}"#;
    let old = format!(
        "job\trun-1\tship\t2026-12-01T10:00:00Z\t\tsucceeded\t0.0000\t0\t0.00\t0.00\t\t\t{json}\n"
    );
    let rows = import_rows(&[("jobs-2026-12.tsv".to_string(), old)]).unwrap();
    assert_eq!(jobs(&rows)[0].system, "");
}

#[test]
fn a_step_whose_gate_a_project_rule_closed_records_that_nobody_was_asked() {
    let gate = |node: &str, by: &str| {
        [
            Event::GateOpened {
                key: key(node),
                question: "Go?".to_string(),
                person_only: false,
            },
            Event::GateClosed {
                key: key(node),
                by: by.to_string(),
                edit: None,
                comment: None,
            },
        ]
    };
    let mut events = vec![Event::Created];
    events.extend(gate("work", bongos_workflow_model::record::BY_POLICY));
    events.push(started("work", 1));
    events.push(finished("work", 1, 0.0, 1, 1000, None, None));
    events.extend(gate("review", "kyle"));
    events.push(started("review", 1));
    events.push(finished("review", 1, 0.0, 1, 1000, None, None));
    let all = rows(&events, &[]);
    let steps = steps(&all);
    let of = |node: &str| steps.iter().find(|step| step.node == node).unwrap();
    assert!(of("work").gate_not_asked);
    assert!(!of("review").gate_not_asked);
}
