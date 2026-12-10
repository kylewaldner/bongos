//! The ledger's environment waits, the waiting rows and the `ledger` read mode. Real SQLite,
//! each project in its own `TempDir`; times are fixed and nothing starts a process.

use std::rc::Rc;
use std::sync::Arc;

use bongos_lanes_model::LanesState;
use bongos_project_repo::{Location, StateReader, StateStore, StateWriter};
use bongos_unattended_model::decisions::{DECISIONS_NAMESPACE, Decision, DecisionStatus};
use bongos_unattended_model::ledger::{WaitKind, WaitRow};
use bongos_unattended_model::prereq::CannotArrive;
use bongos_unattended_model::secrets::SecretPatterns;
use bongos_unattended_model::waiting::{
    GROUP_ENVIRONMENT, GROUP_WORK, GROUP_YOU, WaitingKind, WaitingRow, waiting_key,
};
use bongos_workflow_model::record::{Event, NodeKey, replay};
use bongos_workflow_model::{PrereqPoint, PrereqWait};
use chrono::Duration;
use gpui::{App, TestAppContext};
use tempfile::TempDir;

use crate::lane_waits::{LANE_WAIT_PREFIX, LaneWaitRow, UNATTENDED_NAMESPACE};
use crate::ledger::{Ledger, waits_in};
use crate::ledger_modes;
use crate::ledger_tests::{RUN, location, now, rebuild, writer};
use crate::prereq_waits::{PrereqSources, PrereqWaits, RunFacts, UnattendedRuns};
use crate::trigger_waits::{
    DISPATCHER_WAIT_KEY, DispatcherWaitRow, TriggerWaitRow, trigger_wait_key,
};
use crate::waiting::{DecisionFilter, open_waiting, replace_waiting, sync_environment_waits};

fn put<T: serde::Serialize>(writer: &StateWriter, key: &str, row: &T) {
    let value = toml::Value::try_from(row).unwrap();
    writer
        .transact(|tx| tx.kv(UNATTENDED_NAMESPACE).put(key, value))
        .unwrap();
}

fn remove(writer: &StateWriter, key: &str) {
    writer
        .transact(|tx| tx.kv(UNATTENDED_NAMESPACE).delete(key))
        .unwrap();
}

fn trigger_row(since: &str, text: &str, ask: Option<&str>) -> TriggerWaitRow {
    TriggerWaitRow {
        slot: since.to_string(),
        since: since.to_string(),
        problems: vec!["drive missing".to_string()],
        text: text.to_string(),
        ask: ask.map(str::to_string),
    }
}

fn item_waits(writer: &StateWriter) -> Vec<WaitRow> {
    writer.read(|read| waits_in(read, None)).unwrap()
}

#[test]
fn a_refused_trigger_is_listed_once_as_an_environment_wait() {
    let temp = TempDir::new().unwrap();
    let writer = writer(&location(&temp));
    let key = trigger_wait_key("nightly");
    put(
        &writer,
        &key,
        &trigger_row("2026-12-01T11:00:00Z", "did not fire", None),
    );
    assert!(sync_environment_waits(&writer, now(), &SecretPatterns::default()).unwrap());
    // Nothing changed: nothing is written, and a second sync lists nothing again.
    assert!(!sync_environment_waits(&writer, now(), &SecretPatterns::default()).unwrap());
    let waits = item_waits(&writer);
    assert_eq!(waits.len(), 1);
    assert_eq!(waits[0].run, "trigger:nightly");
    assert_eq!(waits[0].kind, WaitKind::Environment);
    assert_eq!(waits[0].class, "definition");
    assert_eq!(waits[0].action, "wait");
    assert_eq!(waits[0].until, None);

    // A recheck that still fails and hands the wait to a person updates the row in place.
    put(
        &writer,
        &key,
        &trigger_row(
            "2026-12-01T11:00:00Z",
            "did not fire",
            Some("fire it by hand"),
        ),
    );
    assert!(sync_environment_waits(&writer, now(), &SecretPatterns::default()).unwrap());
    let waits = item_waits(&writer);
    assert_eq!(waits.len(), 1);
    assert_eq!(waits[0].action, "ask");

    // The wait ends when its row goes, and keeps the time it ended.
    remove(&writer, &key);
    let ended = now() + Duration::minutes(5);
    assert!(sync_environment_waits(&writer, ended, &SecretPatterns::default()).unwrap());
    assert!(
        !sync_environment_waits(
            &writer,
            ended + Duration::hours(1),
            &SecretPatterns::default()
        )
        .unwrap()
    );
    let waits = item_waits(&writer);
    assert_eq!(waits.len(), 1);
    assert_eq!(waits[0].until.as_deref(), Some("2026-12-01T12:05:00Z"));

    // A later refusal is another wait, listed once too.
    put(
        &writer,
        &key,
        &trigger_row("2026-12-02T01:00:00Z", "did not fire", None),
    );
    sync_environment_waits(&writer, ended, &SecretPatterns::default()).unwrap();
    let waits = item_waits(&writer);
    assert_eq!(waits.iter().map(|wait| wait.n).collect::<Vec<_>>(), [1, 2]);
    assert_eq!(waits[1].until, None);
}

#[test]
fn a_lane_refusal_and_the_dispatcher_are_each_listed_once() {
    let temp = TempDir::new().unwrap();
    let writer = writer(&location(&temp));
    put(
        &writer,
        &format!("{LANE_WAIT_PREFIX}build-1"),
        &LaneWaitRow {
            reason: "drive /mnt/x is not mounted".to_string(),
            since: "2026-12-01T11:30:00Z".to_string(),
            tries: 2,
            reading: None,
            ask: None,
            next_check: Some("2026-12-01T12:05:00Z".to_string()),
        },
    );
    put(
        &writer,
        DISPATCHER_WAIT_KEY,
        &DispatcherWaitRow {
            since: "2026-12-01T11:40:00Z".to_string(),
            problems: vec!["profile does not verify".to_string()],
            text: "lanes did not start: profile does not verify".to_string(),
        },
    );
    for _ in 0..3 {
        sync_environment_waits(&writer, now(), &SecretPatterns::default()).unwrap();
    }
    let waits = item_waits(&writer);
    let runs: Vec<&str> = waits.iter().map(|wait| wait.run.as_str()).collect();
    assert_eq!(runs, ["lane:build-1", "dispatcher"]);
    assert_eq!(waits[0].cleanup_tries, 2);
    assert_eq!(waits[0].next_check.as_deref(), Some("2026-12-01T12:05:00Z"));
    assert_eq!(waits[0].class, "environment");
    assert_eq!(waits[1].class, "definition");
    // The unattended rows stay as they were.
    assert!(
        writer
            .read(|read| Ok(read
                .kv(UNATTENDED_NAMESPACE)
                .get(DISPATCHER_WAIT_KEY)?
                .is_some()))
            .unwrap()
    );
}

fn waiting_row(run: &str, text: &str) -> WaitingRow {
    WaitingRow::for_you(
        run,
        "attention",
        WaitingKind::Attention,
        text.to_string(),
        "",
    )
}

#[test]
fn waiting_rows_are_replaced_in_place_and_survive_a_restart() {
    let temp = TempDir::new().unwrap();
    let location = location(&temp);
    let first = waiting_row(RUN, "Waiting on you: question: which db?");
    let second = waiting_row("0190aaaa-0000-7000-8000-000000000002", "stopped");
    {
        let writer = writer(&location);
        assert!(replace_waiting(&writer, &[first.clone(), second.clone()]).unwrap());
        assert!(!replace_waiting(&writer, &[first.clone(), second]).unwrap());
        // The second run's wait is gone: its row goes, the first stays untouched.
        assert!(replace_waiting(&writer, std::slice::from_ref(&first)).unwrap());
    }
    let restarted = writer(&location);
    let read = restarted
        .read(|read| crate::waiting::waiting_in(read))
        .unwrap();
    assert_eq!(read, vec![first.clone()]);
    assert_eq!(first.key(), waiting_key(RUN, "attention"));
    // A reader with no writer's help sees the same rows.
    drop(restarted);
    let reader = StateStore::open_reader(&location).unwrap();
    assert_eq!(open_waiting(&reader).unwrap(), vec![first]);
}

fn reader_of(location: &Location) -> StateReader {
    StateStore::open_reader(location).unwrap()
}

fn words(text: &str) -> Vec<String> {
    text.split_whitespace().map(str::to_string).collect()
}

#[test]
fn ledger_jobs_reads_with_no_writer() {
    let temp = TempDir::new().unwrap();
    let location = location(&temp);
    {
        let ledger = Ledger::new(writer(&location));
        rebuild(
            &ledger,
            RUN,
            "2026-12-01T10:00:00Z",
            &crate::ledger_tests::limited_run(),
        );
    }
    // No writer holds the project now: the read mode opens the store for reading only.
    let reader = reader_of(&location);
    let text = ledger_modes::run(&words("jobs"), &reader, now()).unwrap();
    assert!(text.contains(RUN), "{text}");
    assert!(text.contains("waiting"), "{text}");
    // Since an age: the job started two hours before `now`.
    let recent = ledger_modes::run(&words("jobs --since 1h"), &reader, now()).unwrap();
    assert_eq!(recent, "no jobs\n");
    let older = ledger_modes::run(&words("jobs --since 3h"), &reader, now()).unwrap();
    assert!(older.contains(RUN));
    let dated =
        ledger_modes::run(&words("jobs --since 2026-12-01T10:30:00Z"), &reader, now()).unwrap();
    assert_eq!(dated, "no jobs\n");
    let json: serde_json::Value =
        serde_json::from_str(&ledger_modes::run(&words("jobs --json"), &reader, now()).unwrap())
            .unwrap();
    assert_eq!(json["schema"], "ledger-jobs 1");
    assert_eq!(json["jobs"][0]["run"], RUN);
}

#[test]
fn the_other_ledger_words_read_and_a_bad_word_is_refused() {
    let temp = TempDir::new().unwrap();
    let location = location(&temp);
    {
        let writer = writer(&location);
        replace_waiting(
            &writer,
            &[waiting_row(RUN, "Waiting on you: question: which db?")],
        )
        .unwrap();
        let decision = Decision {
            id: "d-1".to_string(),
            question: "which db?".to_string(),
            options: vec!["sqlite".to_string(), "postgres".to_string()],
            default: "sqlite".to_string(),
            run: RUN.to_string(),
            node: "work#1".to_string(),
            task: "task-1".to_string(),
            at: "2026-12-01T11:00:00Z".to_string(),
            status: DecisionStatus::Pending,
            ..Decision::default()
        };
        let value = toml::Value::try_from(&decision).unwrap();
        writer
            .transact(|tx| tx.kv(DECISIONS_NAMESPACE).put("d/d-1", value))
            .unwrap();
    }
    let reader = reader_of(&location);
    let waits = ledger_modes::run(&words("waits"), &reader, now()).unwrap();
    assert!(waits.starts_with(GROUP_YOU), "{waits}");
    assert!(waits.contains("which db?"));
    let decisions = ledger_modes::run(&words("decisions"), &reader, now()).unwrap();
    assert!(
        decisions.contains("d-1") && decisions.contains("pending"),
        "{decisions}"
    );
    let throughput = ledger_modes::run(&words("throughput --json"), &reader, now()).unwrap();
    assert!(throughput.contains("ledger-throughput 1"));
    assert!(ledger_modes::run(&words("nope"), &reader, now()).is_err());
    assert!(ledger_modes::run(&words("jobs --bogus"), &reader, now()).is_err());
    assert!(ledger_modes::run(&words("waits --since 1h"), &reader, now()).is_err());
    assert!(ledger_modes::run(&[], &reader, now()).is_err());
    assert_eq!(
        ledger_modes::parse_since("2d", now()).unwrap(),
        now() - Duration::days(2)
    );
    assert!(ledger_modes::parse_since("soon", now()).is_err());
}

/// The runs of a project as the re-evaluation reads them: fixed facts, no work tree.
struct Facts(Vec<RunFacts>);

impl PrereqSources for Facts {
    fn tree(&self, _cx: &App) -> Option<Arc<bongos_work_model::store::WorkTree>> {
        None
    }
    fn runs(&self, _project: &str, _cx: &App) -> Vec<RunFacts> {
        self.0.clone()
    }
    fn lanes(&self, _project: &str, _cx: &App) -> Option<LanesState> {
        None
    }
    fn max_reports(&self, _cx: &App) -> u32 {
        3
    }
    fn clear(&self, _run: &str, _key: &NodeKey, _text: &str, _cx: &mut App) -> Result<(), String> {
        Ok(())
    }
    fn cannot_arrive(
        &self,
        _run: &str,
        _key: &NodeKey,
        _why: &CannotArrive,
        _cx: &mut App,
    ) -> Result<bool, String> {
        Ok(true)
    }
    fn run(&self, run: &str, _cx: &App) -> Option<RunFacts> {
        self.0.iter().find(|facts| facts.run == run).cloned()
    }
}

fn key() -> NodeKey {
    NodeKey::new("work", 1)
}

fn parked_events(cannot_arrive: bool) -> Vec<Event> {
    let mut events = vec![
        Event::Created,
        Event::PrereqWaitStarted {
            key: key(),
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
    if cannot_arrive {
        events.push(Event::PrereqCannotArrive {
            key: key(),
            why: CannotArrive::Cancelled {
                target: "t-2".to_string(),
            },
        });
    }
    events
}

fn runs_over(events: &[Event]) -> UnattendedRuns {
    UnattendedRuns::new(PrereqWaits::new(Rc::new(Facts(vec![RunFacts {
        run: RUN.to_string(),
        task: "task-1".to_string(),
        created: "2026-12-01T10:00:00Z".to_string(),
        lane: None,
        state: replay(events),
    }]))))
}

#[gpui::test]
fn a_prerequisite_wait_is_one_waiting_row_and_a_cannot_arrive_one_is_also_on_you(
    cx: &mut TestAppContext,
) {
    // Still to wait for: one row, in "Waiting on work", with its target and arrival.
    let list = cx.update(|cx| runs_over(&parked_events(false)).waiting_list("project-1", cx));
    assert_eq!(list.len(), 1, "{list:?}");
    assert_eq!(list[0].kind, WaitingKind::Prerequisite);
    assert_eq!(list[0].groups, vec![GROUP_WORK.to_string()]);
    assert_eq!(list[0].target.as_deref(), Some("build the parser"));
    assert_eq!(list[0].arrival.as_deref(), Some("will wait"));
    assert_eq!(list[0].run, RUN);

    // One that cannot arrive is the same one row, also in "Waiting on you".
    let list = cx.update(|cx| runs_over(&parked_events(true)).waiting_list("project-1", cx));
    assert_eq!(list.len(), 1, "{list:?}");
    assert_eq!(
        list[0].groups,
        vec![GROUP_WORK.to_string(), GROUP_YOU.to_string()]
    );
    assert!(
        list[0]
            .arrival
            .as_deref()
            .unwrap()
            .starts_with("cannot arrive")
    );
    assert!(list[0].needs_you());
}

#[gpui::test]
fn a_run_with_an_environment_wait_is_listed_once_in_its_group(cx: &mut TestAppContext) {
    let failure = bongos_workflow_model::failure::Failure::new(
        bongos_workflow_model::failure::FailureReason::UsageLimit,
        Some(key()),
        "limit reached",
    );
    let events = vec![
        Event::Created,
        Event::EnvWaitStarted {
            key: Some(key()),
            wait: bongos_workflow_model::record::EnvWait::for_failure(
                &failure,
                bongos_workflow_model::record::WaitAction::Wait,
                "2026-12-01T11:00:00Z",
            ),
        },
    ];
    let list = cx.update(|cx| runs_over(&events).waiting_list("project-1", cx));
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].groups, vec![GROUP_ENVIRONMENT.to_string()]);
    let none = cx
        .update(|cx| runs_over(&[Event::Created]).decisions("project-1", DecisionFilter::All, cx));
    assert!(none.is_empty());
}

#[test]
fn a_secret_in_a_wait_text_is_redacted_in_the_row_and_the_ledger_wait() {
    use bongos_unattended_model::secrets::PatternList;

    let temp = TempDir::new().unwrap();
    let writer = writer(&location(&temp));
    let patterns = SecretPatterns::compile(&[PatternList::new(
        "unattended.secret_patterns",
        &["tok_[a-z0-9]+".to_string()],
    )]);
    put(
        &writer,
        &trigger_wait_key("nightly"),
        &trigger_row("2026-12-01T11:00:00Z", "refused with tok_abc1", None),
    );
    assert!(sync_environment_waits(&writer, now(), &patterns).unwrap());
    let waits = item_waits(&writer);
    assert_eq!(waits.len(), 1);
    assert_eq!(
        waits[0].waits_for,
        "refused with [redacted: secret pattern 1 (unattended.secret_patterns)]"
    );
}
