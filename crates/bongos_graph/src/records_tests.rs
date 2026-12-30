//! Tests of the record sink: record lines appended through a real project repository, under the
//! local authority and under a fake remote main. The clock is injected; every time is an offset
//! from the fixed test time, and no test waits on the wall clock.

use std::cell::Cell;
use std::collections::BTreeSet;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use bongos_project_repo::{
    ApprovalHook, ApprovalInput, ApprovalOpinion, AutomaticRule, ChangeFilter, ChangeState,
    CheckFailure, CheckInput, LandOptions, LandingCheck, LandingEvent, LandingRefusal, MAIN_BRANCH,
    ProjectRepo, RECORD_CONFINED_CHECK,
};
use bongos_project_repo_model::checks::{CheckOutcome, CheckPhase};
use bongos_project_repo_model::records::{
    DEFAULT_FIELDS_LIMIT, LogName, MAX_LOGS, Query, RecordLine, check_size_with, fields_size,
};
use bongos_workflow::WorkflowsSettings;
use bongos_workflow::project_writes::{
    RECORDS_OFF, RecordAppend, RecordReceipt, RecordRefusal, RecordSink as _, RecordsSource,
    append_record, clear_record_sink, clear_records_source, record_sink, records_source,
    set_records_source,
};
use chrono::{DateTime, Duration, Utc};
use futures::FutureExt as _;
use futures::channel::mpsc::UnboundedReceiver;
use futures::future::BoxFuture;
use gpui::{BorrowAppContext as _, Task, TestAppContext};
use serde_json::{Value, json};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use crate::edits::OpenProject;
use crate::records::{LocalRecordsSource, RECORD_LANDINGS, RECORD_TRIES, Records};
use crate::test_support::{
    BareRemote, FakeRuns, PROJECT_ID, PROJECT_TITLE, file_at_main, git, now, project_in,
    wait_for_event,
};

/// The log the tests append to.
const LOG: &str = "builds";

/// Turns `workflows.records` on or off in the settings the sink reads.
fn records(cx: &mut TestAppContext, on: bool) {
    cx.update(|cx| {
        if !cx.has_global::<SettingsStore>() {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            WorkflowsSettings::register(cx);
        }
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.workflows.get_or_insert_default().records = Some(on);
            });
        });
    });
}

fn append(log: &str, id: &str, fields: Value) -> RecordAppend {
    RecordAppend {
        log: log.to_string(),
        fields,
        id: id.to_string(),
    }
}

/// The day of `at`, as a segment names it.
fn day(at: DateTime<Utc>) -> String {
    at.format("%Y-%m-%d").to_string()
}

/// `records/<log>/<day of at>.jsonl`, relative to `definitions/`.
fn segment(log: &str, at: DateTime<Utc>) -> String {
    format!("records/{log}/{}.jsonl", day(at))
}

/// The encoded line of the record `seq` of `id` appended at `at`, with its newline.
fn line(seq: u64, at: DateTime<Utc>, id: &str, fields: Value) -> String {
    let Value::Object(fields) = fields else {
        panic!("fields are an object");
    };
    let record = RecordLine {
        seq,
        at,
        id: id.to_string(),
        fields,
    };
    format!("{}\n", record.encode())
}

/// The records of a segment's text, oldest first.
fn records_of(text: &str) -> Vec<RecordLine> {
    text.lines()
        .map(|line| RecordLine::decode(line).unwrap())
        .collect()
}

/// The `declared-scope` rule of the tests: it approves a workflow's change once opened, and holds
/// it for a person until then.
struct Approve {
    open: Arc<AtomicBool>,
}

impl ApprovalHook for Approve {
    fn name(&self) -> &str {
        "records-test"
    }

    fn rule(&self) -> Option<AutomaticRule> {
        Some(AutomaticRule::DeclaredScope)
    }

    fn judge(&self, _input: &ApprovalInput) -> ApprovalOpinion {
        if self.open.load(Ordering::SeqCst) {
            ApprovalOpinion::Approve("the test approves records".to_string())
        } else {
            ApprovalOpinion::NeedsPerson("the test holds the record".to_string())
        }
    }
}

/// A `declared-scope` rule that holds every change it judges until sealed, then approves every
/// other change at once and each held one only once released: it lets held landings go one at a
/// time, so no two of them run their git work together.
#[derive(Default)]
struct Gate {
    sealed: AtomicBool,
    held: Mutex<BTreeSet<String>>,
}

impl Gate {
    /// Stops holding new changes; the ones held so far wait for [`Self::release`].
    fn seal(&self) -> BTreeSet<String> {
        self.sealed.store(true, Ordering::SeqCst);
        self.held.lock().unwrap().clone()
    }

    fn release(&self, change_id: &str) {
        self.held.lock().unwrap().remove(change_id);
    }
}

impl ApprovalHook for Gate {
    fn name(&self) -> &str {
        "records-test-gate"
    }

    fn rule(&self) -> Option<AutomaticRule> {
        Some(AutomaticRule::DeclaredScope)
    }

    fn judge(&self, input: &ApprovalInput) -> ApprovalOpinion {
        let mut held = self.held.lock().unwrap();
        if held.contains(input.change_id) {
            return ApprovalOpinion::NeedsPerson("the test holds the record".to_string());
        }
        if !self.sealed.load(Ordering::SeqCst) {
            held.insert(input.change_id.to_string());
            return ApprovalOpinion::NeedsPerson("the test holds the record".to_string());
        }
        ApprovalOpinion::Approve("the test approves records".to_string())
    }
}

/// A check that refuses every landing as the record compare-and-swap does when the log moved.
struct AlwaysMoved;

impl LandingCheck for AlwaysMoved {
    fn name(&self) -> &str {
        "always-moved-test"
    }

    fn phase(&self) -> CheckPhase {
        CheckPhase::InQueue
    }

    fn run(&self, _input: CheckInput) -> BoxFuture<'static, CheckOutcome> {
        async { CheckOutcome::fail("RECORD_CHANGED: the test moves the log every time") }.boxed()
    }
}

/// A project repository, the sink over it, its clock and how many backoffs it waited.
struct World {
    root: TempDir,
    repo: ProjectRepo,
    sink: Rc<Records>,
    approving: Arc<AtomicBool>,
    clock: Rc<Cell<DateTime<Utc>>>,
    backoffs: Rc<Cell<usize>>,
}

impl World {
    /// A world whose records land at once (`approving`), or wait for a person; `extra` are files
    /// under `definitions/` in the first commit.
    fn new(cx: &mut TestAppContext, approving: bool, extra: &[(&str, &str)]) -> Self {
        let root = TempDir::new().unwrap();
        let repo = project_in(&root, "project", PROJECT_ID, PROJECT_TITLE, extra);
        let open = Arc::new(AtomicBool::new(approving));
        repo.add_approval_hook(Arc::new(Approve { open: open.clone() }));
        Self::over(cx, root, repo, open)
    }

    /// A world whose records are judged by the app's own `graph-edits-scope` hook alone.
    fn judged_by_the_scope_hook(cx: &mut TestAppContext) -> Self {
        let root = TempDir::new().unwrap();
        let repo = project_in(&root, "project", PROJECT_ID, PROJECT_TITLE, &[]);
        repo.add_approval_hook(crate::test_support::scope_hook(&FakeRuns::default()));
        Self::over(cx, root, repo, Arc::new(AtomicBool::new(false)))
    }

    fn over(
        cx: &mut TestAppContext,
        root: TempDir,
        repo: ProjectRepo,
        approving: Arc<AtomicBool>,
    ) -> Self {
        cx.executor().allow_parking();
        records(cx, true);
        let clock = Rc::new(Cell::new(now()));
        let backoffs = Rc::new(Cell::new(0));
        let sink = sink_over(&repo, &clock, &backoffs);
        Self {
            root,
            repo,
            sink,
            approving,
            clock,
            backoffs,
        }
    }

    /// A new sink over the same project, as a new process (or another writer) has, with its own
    /// clock starting at `at`.
    fn new_sink(&self, at: DateTime<Utc>) -> Rc<Records> {
        sink_over(&self.repo, &Rc::new(Cell::new(at)), &self.backoffs)
    }

    fn append(
        &self,
        request: RecordAppend,
        cx: &mut TestAppContext,
    ) -> Task<Result<RecordReceipt, RecordRefusal>> {
        append_through(&self.sink, request, cx)
    }

    fn main(&self) -> String {
        git(&self.repo, &["rev-parse", MAIN_BRANCH])
            .trim()
            .to_string()
    }

    fn commits(&self) -> usize {
        git(&self.repo, &["rev-list", "--count", MAIN_BRANCH])
            .trim()
            .parse()
            .unwrap()
    }

    fn all_changes(&self) -> Vec<bongos_project_repo::ChangeRow> {
        [
            ChangeState::Open,
            ChangeState::Requested,
            ChangeState::Landed,
            ChangeState::Abandoned,
        ]
        .into_iter()
        .flat_map(|state| {
            let filter = ChangeFilter {
                state: Some(state),
                ..ChangeFilter::default()
            };
            self.repo.changes(&filter).unwrap()
        })
        .collect()
    }

    fn open_changes(&self) -> usize {
        self.all_changes()
            .into_iter()
            .filter(|row| matches!(row.state, ChangeState::Open | ChangeState::Requested))
            .count()
    }

    /// The text of `log`'s segment of `at`'s day at main. The git output it is read from drops
    /// the last newline, which `record-confined` makes every landed segment end with.
    fn segment(&self, log: &str, at: DateTime<Utc>) -> Option<String> {
        file_at_main(&self.repo, &segment(log, at)).map(|text| format!("{text}\n"))
    }
}

fn sink_over(
    repo: &ProjectRepo,
    clock: &Rc<Cell<DateTime<Utc>>>,
    backoffs: &Rc<Cell<usize>>,
) -> Rc<Records> {
    let projects = vec![OpenProject {
        repo: repo.clone(),
        title: PROJECT_TITLE.to_string(),
    }];
    let clock = clock.clone();
    let backoffs = backoffs.clone();
    Rc::new(
        Records::new(Rc::new(move |_| projects.clone()))
            .with_clock(Rc::new(move || clock.get()))
            .with_backoff(Rc::new(move |_, _| {
                backoffs.set(backoffs.get() + 1);
                Task::ready(())
            })),
    )
}

fn append_through(
    sink: &Rc<Records>,
    request: RecordAppend,
    cx: &mut TestAppContext,
) -> Task<Result<RecordReceipt, RecordRefusal>> {
    let sink = sink.clone();
    cx.update(|cx| sink.append(request, cx))
}

async fn state_through(
    sink: &Rc<Records>,
    id: &str,
    cx: &mut TestAppContext,
) -> Option<RecordReceipt> {
    let sink = sink.clone();
    cx.update(|cx| sink.state(id, cx)).await
}

/// Waits until `count` distinct changes wait for approval.
async fn until_waiting(events: &mut UnboundedReceiver<(String, LandingEvent)>, count: usize) {
    let mut waiting = BTreeSet::new();
    while waiting.len() < count {
        let (change_id, _) = wait_for_event(events, |_, event| {
            matches!(event, LandingEvent::Waiting { reason, .. }
                if reason.to_string().starts_with("waiting for approval"))
        })
        .await;
        waiting.insert(change_id);
    }
}

/// Every landing event heard on `events` so far.
fn heard(events: &mut UnboundedReceiver<(String, LandingEvent)>) -> Vec<LandingEvent> {
    let mut heard = Vec::new();
    while let Ok((_, event)) = events.try_recv() {
        heard.push(event);
    }
    heard
}

#[gpui::test]
async fn the_first_append_to_a_log_lands_as_seq_1(cx: &mut TestAppContext) {
    let world = World::new(cx, true, &[]);
    let before = world.commits();

    let receipt = world
        .append(append(LOG, "r1", json!({"status": "green"})), cx)
        .await
        .unwrap();

    assert_eq!(receipt, RecordReceipt { seq: 1, at: now() });
    assert_eq!(
        world.segment(LOG, now()),
        Some(line(1, now(), "r1", json!({"status": "green"})))
    );
    assert_eq!(world.commits(), before + 1);
    assert_eq!(world.open_changes(), 0);
    assert_eq!(state_through(&world.sink, "r1", cx).await, Some(receipt));
    assert_eq!(state_through(&world.sink, "never", cx).await, None);
}

#[gpui::test]
async fn the_second_append_lands_as_seq_2_after_the_first(cx: &mut TestAppContext) {
    let world = World::new(cx, true, &[]);
    let first = world
        .append(append(LOG, "r1", json!({})), cx)
        .await
        .unwrap();
    world.clock.set(now() + Duration::minutes(5));

    let second = world
        .append(append(LOG, "r2", json!({"n": 2})), cx)
        .await
        .unwrap();

    assert_eq!(first.seq, 1);
    assert_eq!(
        second,
        RecordReceipt {
            seq: 2,
            at: now() + Duration::minutes(5)
        }
    );
    let text = world.segment(LOG, now()).unwrap();
    assert_eq!(
        text,
        format!(
            "{}{}",
            line(1, now(), "r1", json!({})),
            line(2, now() + Duration::minutes(5), "r2", json!({"n": 2}))
        )
    );
}

#[gpui::test]
async fn an_at_never_goes_back_when_the_clock_does(cx: &mut TestAppContext) {
    let world = World::new(cx, true, &[]);
    world
        .append(append(LOG, "r1", json!({})), cx)
        .await
        .unwrap();
    world.clock.set(now() - Duration::hours(3));

    let second = world
        .append(append(LOG, "r2", json!({})), cx)
        .await
        .unwrap();

    assert_eq!(second, RecordReceipt { seq: 2, at: now() });
}

#[gpui::test]
async fn five_concurrent_appends_all_land_with_seq_1_to_5(cx: &mut TestAppContext) {
    let root = TempDir::new().unwrap();
    let repo = project_in(&root, "project", PROJECT_ID, PROJECT_TITLE, &[]);
    let gate = Arc::new(Gate::default());
    repo.add_approval_hook(gate.clone());
    let world = World::over(cx, root, repo, Arc::new(AtomicBool::new(false)));
    let before = world.commits();
    let mut events = world.repo.landing_events();
    let mut all_events = world.repo.landing_events();

    // All five read the empty log and wait for approval together: each wrote seq 1. They are
    // staged one after another, so no two make their working copies at once.
    let mut appends = Vec::new();
    for n in 1..=5 {
        let task = world.append(append(LOG, &format!("w{n}"), json!({"writer": n})), cx);
        appends.push(task.map(move |result| (n, result)));
        while gate.held.lock().unwrap().len() < n {
            until_waiting(&mut events, 1).await;
        }
    }
    let held = gate.seal();
    assert_eq!(held.len(), 5, "{held:?}");

    // An append to another log is not held, and lands while the five wait.
    world
        .append(append("wake", "wake-1", json!({})), cx)
        .await
        .unwrap_or_else(|refusal| panic!("{refusal:?}; heard {:?}", heard(&mut all_events)));

    // The held five are let go one at a time, each only after the one before ended, retries
    // included. Abandoning an unknown change wakes the waiting landings without any git work;
    // only the released one goes on, so the first append to end is its own.
    let mut receipts = vec![None; 5];
    for change_id in &held {
        gate.release(change_id);
        let nudge = world.repo.abandon_now("not-a-change", now()).await;
        assert!(
            matches!(nudge, Err(bongos_project_repo::AbandonRefused::Unknown(_))),
            "{nudge:?}"
        );
        let ((n, result), _, rest) = futures::future::select_all(appends).await;
        appends = rest;
        let receipt = result.unwrap_or_else(|refusal| {
            panic!(
                "w{n} ({change_id}): {refusal:?}; heard {:?}",
                heard(&mut all_events)
            )
        });
        receipts[n - 1] = Some(receipt);
    }
    let receipts: Vec<RecordReceipt> = receipts.into_iter().map(Option::unwrap).collect();

    let mut seqs: Vec<u64> = receipts.iter().map(|receipt| receipt.seq).collect();
    seqs.sort();
    assert_eq!(seqs, [1, 2, 3, 4, 5]);
    let lines = records_of(&world.segment(LOG, now()).unwrap());
    assert_eq!(
        lines.iter().map(|line| line.seq).collect::<Vec<_>>(),
        [1, 2, 3, 4, 5]
    );
    let ids: BTreeSet<_> = lines.iter().map(|line| line.id.clone()).collect();
    assert_eq!(ids.len(), 5);
    for (n, receipt) in receipts.iter().enumerate() {
        let line = lines.iter().find(|line| line.seq == receipt.seq).unwrap();
        assert_eq!(line.id, format!("w{}", n + 1));
    }
    assert_eq!(world.commits(), before + 6);
    assert_eq!(world.open_changes(), 0);
    // The first let go lands its seq 1; each later one lost once, to a rebase conflict in the
    // one segment, and its retry from the new main landed.
    assert_eq!(world.backoffs.get(), 4);
    assert!(
        heard(&mut all_events)
            .iter()
            .any(|event| matches!(event, LandingEvent::Conflict { .. })),
        "no conflict was retried"
    );
}

#[gpui::test]
async fn two_writers_across_a_utc_day_boundary_both_land_in_seq_order(cx: &mut TestAppContext) {
    let midnight = (now().date_naive() + Duration::days(1))
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_utc();
    let seeded = midnight - Duration::hours(2);
    let first_line = line(1, seeded, "r1", json!({}));
    let world = World::new(cx, false, &[(&segment(LOG, seeded), &first_line)]);
    let mut events = world.repo.landing_events();
    let mut all_events = world.repo.landing_events();

    // One writer's clock is a second before midnight, the other's at midnight: from one base,
    // they write two different segments.
    let before = world.new_sink(midnight - Duration::seconds(1));
    let after = world.new_sink(midnight);
    let late = append_through(&before, append(LOG, "before", json!({})), cx);
    let early = append_through(&after, append(LOG, "after", json!({})), cx);
    until_waiting(&mut events, 2).await;
    world.approving.store(true, Ordering::SeqCst);
    world
        .append(append("wake", "wake-1", json!({})), cx)
        .await
        .unwrap();
    let late = late.await.unwrap();
    let early = early.await.unwrap();

    let mut seqs = [late.seq, early.seq];
    seqs.sort();
    assert_eq!(seqs, [2, 3]);
    // Whichever landed second read the other's line on the new main: the whole-folder
    // compare-and-swap refused its first try, never a rebase conflict, as the segments differ.
    assert!(
        heard(&mut all_events).iter().any(|event| matches!(
            event,
            LandingEvent::Refused { reasons }
                if reasons.iter().any(|reason| reason.contains("RECORD_CHANGED"))
        )),
        "no RECORD_CHANGED refusal was retried"
    );
    let mut lines = records_of(&world.segment(LOG, seeded).unwrap());
    lines.extend(records_of(
        &world.segment(LOG, midnight).unwrap_or_default(),
    ));
    assert_eq!(
        lines.iter().map(|line| line.seq).collect::<Vec<_>>(),
        [1, 2, 3]
    );
    // An `at` never goes back: seq 3 is at or after seq 2.
    assert!(lines[2].at >= lines[1].at);
    assert_eq!(world.open_changes(), 0);
}

#[gpui::test]
async fn an_append_prunes_the_segments_past_retention_in_the_same_change(cx: &mut TestAppContext) {
    let old = now() - Duration::days(200);
    let recent = now() - Duration::days(1);
    let world = World::new(
        cx,
        true,
        &[
            (&segment(LOG, old), &line(1, old, "r1", json!({}))),
            (&segment(LOG, recent), &line(2, recent, "r2", json!({}))),
        ],
    );
    let before = world.commits();

    let receipt = world
        .append(append(LOG, "r3", json!({})), cx)
        .await
        .unwrap();

    assert_eq!(receipt.seq, 3);
    assert_eq!(world.commits(), before + 1);
    assert_eq!(world.segment(LOG, old), None);
    assert_eq!(
        world.segment(LOG, recent),
        Some(line(2, recent, "r2", json!({})))
    );
    assert_eq!(
        world.segment(LOG, now()),
        Some(line(3, now(), "r3", json!({})))
    );
    let [append] = world
        .all_changes()
        .into_iter()
        .filter(|row| row.state == ChangeState::Landed)
        .map(|row| world.repo.record_append(&row.change_id).unwrap().unwrap())
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();
    assert_eq!(append.prune, [format!("definitions/{}", segment(LOG, old))]);
}

#[gpui::test]
async fn an_id_that_already_landed_gives_its_receipt_back(cx: &mut TestAppContext) {
    let world = World::new(cx, true, &[]);
    let receipt = world
        .append(append(LOG, "r1", json!({"try": 1})), cx)
        .await
        .unwrap();
    let commits = world.commits();

    // The process stopped after the landing, before the receipt reached the node: the append
    // comes again from a new process, later.
    let sink = world.new_sink(now() + Duration::hours(1));
    let again = append_through(&sink, append(LOG, "r1", json!({"try": 2})), cx)
        .await
        .unwrap();

    assert_eq!(again, receipt);
    assert_eq!(world.commits(), commits);
    assert_eq!(records_of(&world.segment(LOG, now()).unwrap()).len(), 1);
    assert_eq!(state_through(&sink, "r1", cx).await, Some(receipt));
}

#[gpui::test]
async fn an_append_that_stopped_after_recording_lands_once_when_it_comes_again(
    cx: &mut TestAppContext,
) {
    let world = World::new(cx, false, &[]);
    let before = world.commits();
    let mut events = world.repo.landing_events();

    // The landing waits for a person; the process stops with the change open.
    let stopped = world.append(append(LOG, "r1", json!({})), cx);
    until_waiting(&mut events, 1).await;
    drop(stopped);
    assert_eq!(world.open_changes(), 1);
    assert_eq!(world.commits(), before);

    // A new process lets go of the open change and lands a new one, once.
    world.approving.store(true, Ordering::SeqCst);
    let sink = world.new_sink(now());
    let receipt = append_through(&sink, append(LOG, "r1", json!({})), cx)
        .await
        .unwrap();

    assert_eq!(receipt, RecordReceipt { seq: 1, at: now() });
    assert_eq!(world.commits(), before + 1);
    assert_eq!(world.open_changes(), 0);
    let states: Vec<_> = world
        .all_changes()
        .into_iter()
        .map(|row| row.state)
        .collect();
    assert_eq!(states, [ChangeState::Landed, ChangeState::Abandoned]);
    assert_eq!(records_of(&world.segment(LOG, now()).unwrap()).len(), 1);
}

#[gpui::test]
async fn nothing_is_written_while_records_are_off(cx: &mut TestAppContext) {
    let world = World::new(cx, true, &[]);
    let main = world.main();
    records(cx, false);

    let refused = world
        .append(append(LOG, "r1", json!({})), cx)
        .await
        .unwrap_err();

    assert_eq!(refused, RecordRefusal::Off);
    assert_eq!(refused.to_string(), RECORDS_OFF);
    assert_eq!(RECORDS_OFF, "records are off (workflows.records)");
    assert_eq!(world.main(), main);
    assert!(world.all_changes().is_empty());
}

#[gpui::test]
async fn the_sink_is_set_while_records_are_on_and_cleared_when_they_go_off(
    cx: &mut TestAppContext,
) {
    let world = World::new(cx, true, &[]);
    cx.update(clear_record_sink);

    records(cx, true);
    cx.update(crate::follow_records);
    assert!(cx.update(|cx| record_sink(cx).is_some()));

    records(cx, false);
    cx.update(crate::follow_records);
    assert!(cx.update(|cx| record_sink(cx).is_none()));
    let refused = cx
        .update(|cx| append_record(append(LOG, "r1", json!({})), cx))
        .await
        .unwrap_err();
    assert_eq!(refused, RecordRefusal::Off);
    assert!(world.all_changes().is_empty());
}

/// The local records source over `projects`, as the global holds it.
fn local_source(projects: Vec<OpenProject>) -> Arc<dyn RecordsSource> {
    // As the app's own: the global holds sources as `Arc`s, used from the app's thread only.
    #[allow(clippy::arc_with_non_send_sync)]
    Arc::new(LocalRecordsSource::new(Rc::new(move |_| projects.clone())))
}

#[gpui::test]
async fn the_local_source_reads_back_what_the_sink_appended(cx: &mut TestAppContext) {
    let world = World::new(cx, true, &[]);
    world
        .append(append(LOG, "r1", json!({"status": "green"})), cx)
        .await
        .unwrap();
    let source = local_source(vec![OpenProject {
        repo: world.repo.clone(),
        title: PROJECT_TITLE.to_string(),
    }]);
    cx.update(|cx| set_records_source(source, cx));

    let name = LogName::parse(LOG).unwrap();
    let read = cx
        .update(|cx| {
            cx.spawn(async move |cx| {
                bongos_workflow::builtin_records::read(&name, Query::default(), now(), cx).await
            })
        })
        .await
        .unwrap();

    assert_eq!(read.len(), 1);
    assert_eq!(read[0].seq, 1);
    assert_eq!(read[0].id, "r1");
    assert_eq!(read[0].fields.get("status"), Some(&json!("green")));
}

#[gpui::test]
async fn the_local_source_needs_one_open_project(cx: &mut TestAppContext) {
    let _world = World::new(cx, true, &[]);
    cx.update(|cx| set_records_source(local_source(Vec::new()), cx));

    let name = LogName::parse(LOG).unwrap();
    let error = cx
        .update(|cx| {
            cx.spawn(async move |cx| {
                bongos_workflow::builtin_records::read(&name, Query::default(), now(), cx).await
            })
        })
        .await
        .unwrap_err();

    assert!(
        error.contains("records need an open project repository, and none is open"),
        "{error}"
    );
}

#[gpui::test]
fn the_source_is_set_while_records_are_on_and_cleared_when_they_go_off(cx: &mut TestAppContext) {
    let _world = World::new(cx, true, &[]);
    cx.update(clear_records_source);

    records(cx, true);
    cx.update(crate::follow_records);
    assert!(cx.update(|cx| records_source(cx).is_some()));

    records(cx, false);
    cx.update(crate::follow_records);
    assert!(cx.update(|cx| records_source(cx).is_none()));
}

/// A sink that refuses every append, as a hosted job without a project token has.
struct RefusesAll;

impl bongos_workflow::project_writes::RecordSink for RefusesAll {
    fn append(
        &self,
        _request: RecordAppend,
        _cx: &mut gpui::App,
    ) -> Task<Result<RecordReceipt, RecordRefusal>> {
        Task::ready(Err(RecordRefusal::Off))
    }

    fn state(&self, _id: &str, _cx: &mut gpui::App) -> Task<Option<RecordReceipt>> {
        Task::ready(None)
    }
}

impl bongos_workflow::project_writes::HostedWriteFilter for RefusesAll {
    fn document_content(&self, content: String) -> String {
        content
    }

    fn text(&self, text: &str) -> String {
        text.to_string()
    }
}

#[gpui::test]
fn a_hosted_sink_survives_the_setting_going_off_and_on(cx: &mut TestAppContext) {
    let _world = World::new(cx, true, &[]);
    let hosted: Arc<dyn bongos_workflow::project_writes::RecordSink> = Arc::new(RefusesAll);
    cx.update(|cx| {
        bongos_workflow::project_writes::set_record_sink(hosted.clone(), cx);
        bongos_workflow::project_writes::set_write_filter(Arc::new(RefusesAll), cx);
    });

    let hosted_source = local_source(Vec::new());
    cx.update(|cx| set_records_source(hosted_source.clone(), cx));

    for on in [true, false, true] {
        records(cx, on);
        cx.update(crate::follow_records);
        let kept = cx.update(|cx| record_sink(cx)).unwrap();
        assert!(Arc::ptr_eq(&kept, &hosted), "the hosted sink was replaced");
        let kept = cx.update(|cx| records_source(cx)).unwrap();
        assert!(
            Arc::ptr_eq(&kept, &hosted_source),
            "the hosted source was replaced"
        );
    }
}

#[gpui::test]
async fn a_record_lands_on_the_remote_main_and_on_this_machines(cx: &mut TestAppContext) {
    let world = World::new(cx, true, &[]);
    let remote = BareRemote::serve(&world.repo, world.root.path().join("remote.git"), "laptop");

    let first = world
        .append(append(LOG, "r1", json!({})), cx)
        .await
        .unwrap();
    let second = world
        .append(append(LOG, "r2", json!({})), cx)
        .await
        .unwrap();

    assert_eq!((first.seq, second.seq), (1, 2));
    assert_eq!(remote.main(), Some(world.main()));
    assert_eq!(records_of(&world.segment(LOG, now()).unwrap()).len(), 2);
    let remote_text = remote
        .run(
            &remote.bare,
            &["show", &format!("main:definitions/{}", segment(LOG, now()))],
        )
        .unwrap();
    assert_eq!(
        format!("{remote_text}\n"),
        world.segment(LOG, now()).unwrap()
    );
}

#[gpui::test]
async fn a_push_that_fails_once_is_landed_again(cx: &mut TestAppContext) {
    let world = World::new(cx, true, &[]);
    let remote = BareRemote::serve(&world.repo, world.root.path().join("remote.git"), "laptop");
    remote
        .failing_pushes
        .store(1, std::sync::atomic::Ordering::SeqCst);

    let receipt = world
        .append(append(LOG, "r1", json!({})), cx)
        .await
        .unwrap();

    assert_eq!(receipt.seq, 1);
    assert_eq!(remote.main(), Some(world.main()));
    assert_eq!(world.open_changes(), 0);
}

#[gpui::test]
async fn a_remote_that_stays_unreachable_refuses_the_append_with_nothing_landed(
    cx: &mut TestAppContext,
) {
    let world = World::new(cx, true, &[]);
    let remote = BareRemote::serve(&world.repo, world.root.path().join("remote.git"), "laptop");
    let main = world.main();
    remote
        .failing_pushes
        .store(RECORD_LANDINGS, std::sync::atomic::Ordering::SeqCst);

    let refused = world
        .append(append(LOG, "r1", json!({})), cx)
        .await
        .unwrap_err();

    let RecordRefusal::Unreachable(cause) = &refused else {
        panic!("refused {refused:?}");
    };
    assert!(
        cause.contains("the remote main could not be written"),
        "{cause}"
    );
    assert_eq!(remote.main(), Some(main.clone()));
    assert_eq!(world.main(), main);
    assert_eq!(world.open_changes(), 0);
    // The remote is reachable again: the same append lands, once.
    let receipt = world
        .append(append(LOG, "r1", json!({})), cx)
        .await
        .unwrap();
    assert_eq!(receipt.seq, 1);
    assert_eq!(remote.main(), Some(world.main()));
}

#[gpui::test]
async fn an_append_that_loses_every_try_is_refused_as_contended(cx: &mut TestAppContext) {
    let world = World::new(cx, true, &[]);
    world.repo.add_landing_check(Arc::new(AlwaysMoved));
    let main = world.main();

    let refused = world
        .append(append(LOG, "r1", json!({})), cx)
        .await
        .unwrap_err();

    assert_eq!(refused, RecordRefusal::Contended);
    assert_eq!(world.backoffs.get(), RECORD_TRIES - 1);
    assert_eq!(world.main(), main);
    assert_eq!(world.open_changes(), 0);
    let abandoned = world
        .all_changes()
        .into_iter()
        .filter(|row| row.state == ChangeState::Abandoned)
        .count();
    assert_eq!(abandoned, RECORD_TRIES);
}

#[gpui::test]
async fn a_landing_without_squashing_is_a_named_refusal_not_contended(cx: &mut TestAppContext) {
    let world = World::new(cx, true, &[]);
    world.repo.set_land_options(LandOptions {
        squash: false,
        ..LandOptions::default()
    });
    let main = world.main();

    let refused = world
        .append(append(LOG, "r1", json!({})), cx)
        .await
        .unwrap_err();

    let RecordRefusal::Other(reason) = &refused else {
        panic!("refused {refused:?}");
    };
    assert!(
        reason.contains("a record append lands only as one squashed commit"),
        "{reason}"
    );
    assert_eq!(world.backoffs.get(), 0);
    assert_eq!(world.main(), main);
    assert_eq!(world.open_changes(), 0);
}

#[gpui::test]
async fn a_secret_in_the_fields_is_refused_by_the_secrets_check(cx: &mut TestAppContext) {
    let world = World::new(cx, true, &[]);
    let main = world.main();

    let refused = world
        .append(
            append(LOG, "r1", json!({"key": "AKIAABCDEFGHIJKLMNOP"})),
            cx,
        )
        .await
        .unwrap_err();

    let RecordRefusal::Other(reason) = &refused else {
        panic!("refused {refused:?}");
    };
    assert!(reason.contains("matches the secret pattern"), "{reason}");
    assert!(!reason.contains("AKIAABCDEFGHIJKLMNOP"), "{reason}");
    assert_eq!(world.backoffs.get(), 0);
    assert_eq!(world.main(), main);
    assert_eq!(world.open_changes(), 0);
}

#[gpui::test]
async fn a_segment_past_the_text_limit_is_refused_as_too_large(cx: &mut TestAppContext) {
    // A segment of today a little over 1 MiB, of records that are each under the line limit.
    let pad = "x".repeat(4000);
    let text: String = (1..=270)
        .map(|seq| line(seq, now(), &format!("r{seq}"), json!({ "pad": pad })))
        .collect();
    assert!(text.len() > 1024 * 1024);
    let world = World::new(cx, true, &[(&segment(LOG, now()), &text)]);
    let main = world.main();

    let refused = world
        .append(append(LOG, "new", json!({})), cx)
        .await
        .unwrap_err();

    assert!(matches!(refused, RecordRefusal::TooLarge(_)), "{refused:?}");
    assert_eq!(world.backoffs.get(), 0);
    assert_eq!(world.main(), main);
    assert_eq!(world.open_changes(), 0);
}

#[gpui::test]
async fn a_bad_request_is_refused_before_anything_is_made(cx: &mut TestAppContext) {
    let world = World::new(cx, true, &[]);
    record_limit(cx, 4096);
    let too_large = json!({ "pad": "x".repeat(DEFAULT_FIELDS_LIMIT) });
    let refused = world
        .append(append("Builds", "r1", json!({})), cx)
        .await
        .unwrap_err();
    let RecordRefusal::Name(rule) = refused else {
        panic!("{refused:?}");
    };
    assert!(
        rule.contains(&LogName::parse("Builds").unwrap_err()),
        "{rule}"
    );
    assert_eq!(
        world
            .append(append(LOG, "r1", json!([1, 2])), cx)
            .await
            .unwrap_err(),
        RecordRefusal::NotObject
    );
    let refused = world
        .append(append(LOG, "r1", too_large.clone()), cx)
        .await
        .unwrap_err();
    // With the setting at 4096 bytes, that limit applies.
    assert_eq!(
        refused,
        RecordRefusal::TooLarge(
            check_size_with(
                &LogName::parse(LOG).unwrap(),
                &too_large,
                DEFAULT_FIELDS_LIMIT
            )
            .unwrap_err()
        )
    );
    assert!(world.all_changes().is_empty());
}

#[gpui::test]
async fn a_new_log_past_the_cap_is_refused(cx: &mut TestAppContext) {
    let full: Vec<(String, String)> = (1..=MAX_LOGS)
        .map(|n| {
            (
                segment(&format!("log-{n}"), now()),
                line(1, now(), "r1", json!({})),
            )
        })
        .collect();
    let files: Vec<(&str, &str)> = full
        .iter()
        .map(|(path, text)| (path.as_str(), text.as_str()))
        .collect();
    let world = World::new(cx, true, &files);

    let refused = world
        .append(append(LOG, "r1", json!({})), cx)
        .await
        .unwrap_err();
    assert_eq!(refused, RecordRefusal::TooManyLogs);
    assert!(world.all_changes().is_empty());
    // A log that exists still takes an append.
    let receipt = world
        .append(append("log-1", "r2", json!({})), cx)
        .await
        .unwrap();
    assert_eq!(receipt.seq, 2);
}

#[gpui::test]
async fn a_record_lands_on_the_approval_of_the_graph_edits_scope_hook(cx: &mut TestAppContext) {
    let world = World::judged_by_the_scope_hook(cx);

    let receipt = world
        .append(append(LOG, "r1", json!({})), cx)
        .await
        .unwrap();

    assert_eq!(receipt.seq, 1);
    let [row] = world.all_changes().try_into().unwrap();
    assert_eq!(
        crate::scope_hook_tests::approval_line(&world.repo, &row.change_id),
        "approved automatically: record append inside definitions/records/"
    );
}

/// A hosted write filter that replaces one secret.
struct HidesSecret;

const SECRET: &str = "ghp_hidden-record-secret";

impl bongos_workflow::project_writes::HostedWriteFilter for HidesSecret {
    fn document_content(&self, content: String) -> String {
        content.replace(SECRET, "<secret>")
    }

    fn text(&self, text: &str) -> String {
        text.replace(SECRET, "<secret>")
    }
}

#[gpui::test]
async fn a_hosted_filter_scrubs_the_fields_that_land(cx: &mut TestAppContext) {
    let world = World::new(cx, true, &[]);
    cx.update(|cx| {
        bongos_workflow::project_writes::set_write_filter(Arc::new(HidesSecret), cx);
    });

    world
        .append(
            append(
                LOG,
                "r1",
                json!({"note": format!("a {SECRET} b"), SECRET: [{"deep": SECRET}]}),
            ),
            cx,
        )
        .await
        .unwrap();

    let text = world.segment(LOG, now()).unwrap();
    assert!(!text.contains(SECRET), "{text}");
    let lines = records_of(&text);
    assert_eq!(
        Value::Object(lines[0].fields.clone()),
        json!({"note": "a <secret> b", "<secret>": [{"deep": "<secret>"}]})
    );
}

#[gpui::test]
async fn an_unreachable_landing_on_a_hosted_job_reads_without_the_log_name(
    cx: &mut TestAppContext,
) {
    let world = World::new(cx, true, &[]);
    let remote = BareRemote::serve(&world.repo, world.root.path().join("remote.git"), "laptop");
    remote
        .failing_pushes
        .store(RECORD_LANDINGS, std::sync::atomic::Ordering::SeqCst);
    cx.update(|cx| {
        bongos_workflow::project_writes::set_write_filter(Arc::new(HidesSecret), cx);
    });

    let refused = world
        .append(append(LOG, "r1", json!({"k": "v"})), cx)
        .await
        .unwrap_err();

    assert!(
        matches!(refused, RecordRefusal::Unreachable(_)),
        "{refused:?}"
    );
    let shown = cx.update(|cx| bongos_workflow::builtin_records::refusal_text(LOG, &refused, cx));
    assert!(
        shown.starts_with("<record log>: project repository unreachable: "),
        "{shown}"
    );
    assert!(!shown.contains(LOG), "{shown}");
}

/// Sets `workflows.record_limit_bytes` in the settings the sink reads.
fn record_limit(cx: &mut TestAppContext, bytes: u64) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.workflows.get_or_insert_default().record_limit_bytes = Some(bytes);
            });
        });
    });
}

/// `fields` of `size` compact JSON bytes: `{"pad":"xxx"}` is 10 bytes around the text.
fn sized(size: usize) -> Value {
    json!({ "pad": "x".repeat(size - 10) })
}

/// The refusal message of fields of `size` bytes against `limit` for the test log.
fn too_large_message(size: usize, limit: usize) -> String {
    check_size_with(&LogName::parse(LOG).unwrap(), &sized(size), limit).unwrap_err()
}

// Promise: a record lands whole and reads back identical (compare-and-swap landing, record found
// by id) once `workflows.record_limit_bytes` is raised past the default.
#[gpui::test]
async fn a_80_kib_record_lands_and_reads_back_identical_with_the_setting_raised(
    cx: &mut TestAppContext,
) {
    let world = World::new(cx, true, &[]);
    record_limit(cx, 131_072);
    let fields = sized(80 * 1024);
    assert_eq!(fields_size(&fields), 80 * 1024);

    let receipt = world
        .append(append(LOG, "big", fields.clone()), cx)
        .await
        .unwrap();

    assert_eq!(receipt, RecordReceipt { seq: 1, at: now() });
    let lines = records_of(&world.segment(LOG, now()).unwrap());
    assert_eq!(lines.len(), 1);
    assert_eq!(Value::Object(lines[0].fields.clone()), fields);
    assert_eq!(state_through(&world.sink, "big", cx).await, Some(receipt));
    let source = local_source(vec![OpenProject {
        repo: world.repo.clone(),
        title: PROJECT_TITLE.to_string(),
    }]);
    cx.update(|cx| set_records_source(source, cx));
    let name = LogName::parse(LOG).unwrap();
    let read = cx
        .update(|cx| {
            cx.spawn(async move |cx| {
                bongos_workflow::builtin_records::read(&name, Query::default(), now(), cx).await
            })
        })
        .await
        .unwrap();
    assert_eq!(read, lines);
    assert_eq!(world.open_changes(), 0);
}

// Promise: a record over the setting is refused before anything is made, naming the log and the
// limit.
#[gpui::test]
async fn a_record_over_the_setting_is_refused_naming_the_log_and_the_limit(
    cx: &mut TestAppContext,
) {
    let world = World::new(cx, true, &[]);
    record_limit(cx, 2048);

    let refused = world
        .append(append(LOG, "over", sized(2049)), cx)
        .await
        .unwrap_err();

    let message = too_large_message(2049, 2048);
    assert_eq!(
        message,
        "record too large for \"builds\": 2049 bytes, limit 2048 (workflows.record_limit_bytes)"
    );
    assert_eq!(refused, RecordRefusal::TooLarge(message.clone()));
    assert_eq!(
        cx.update(|cx| bongos_workflow::builtin_records::refusal_text(LOG, &refused, cx)),
        message
    );
    assert!(world.all_changes().is_empty());
    assert_eq!(world.backoffs.get(), 0);
    // Exactly the limit lands.
    world
        .append(append(LOG, "exact", sized(2048)), cx)
        .await
        .unwrap();
}

// Promise: the setting is read at each write, so changing it in a running app changes the next
// answer with no rebuild.
#[gpui::test]
async fn changing_the_setting_in_one_app_changes_the_next_answer(cx: &mut TestAppContext) {
    let world = World::new(cx, true, &[]);
    record_limit(cx, 4096);
    let fields = sized(5000);

    let refused = world
        .append(append(LOG, "same-id", fields.clone()), cx)
        .await
        .unwrap_err();
    assert_eq!(
        refused,
        RecordRefusal::TooLarge(too_large_message(5000, DEFAULT_FIELDS_LIMIT))
    );
    assert!(world.all_changes().is_empty());

    record_limit(cx, 8192);
    let receipt = world
        .append(append(LOG, "same-id", fields.clone()), cx)
        .await
        .unwrap();
    assert_eq!(receipt.seq, 1);

    record_limit(cx, 1024);
    let refused = world
        .append(append(LOG, "later", sized(1025)), cx)
        .await
        .unwrap_err();
    assert_eq!(
        refused,
        RecordRefusal::TooLarge(too_large_message(1025, 1024))
    );
}

// Promise: a hosted job's refusal names the log (as the write filter's `text` gives it) and the
// sizes, and shows no field value; nothing is written.
#[gpui::test]
async fn a_hosted_refusal_names_the_log_and_shows_no_field_value(cx: &mut TestAppContext) {
    let world = World::new(cx, true, &[]);
    record_limit(cx, 1024);
    cx.update(|cx| {
        bongos_workflow::project_writes::set_write_filter(Arc::new(HidesSecret), cx);
    });
    let pad = "p".repeat(2000);
    let fields = json!({ "note": format!("{SECRET} {pad}"), SECRET: "value-of-the-key" });

    let refused = world
        .append(append(LOG, "hosted", fields.clone()), cx)
        .await
        .unwrap_err();

    let RecordRefusal::TooLarge(message) = &refused else {
        panic!("{refused:?}");
    };
    let size = fields_size(&fields);
    assert_eq!(
        message,
        &format!(
            "record too large for \"builds\": {size} bytes, limit 1024 (workflows.record_limit_bytes)"
        )
    );
    let shown = cx.update(|cx| bongos_workflow::builtin_records::refusal_text(LOG, &refused, cx));
    assert_eq!(&shown, message);
    for hidden in [SECRET, "<secret>", pad.as_str(), "value-of-the-key"] {
        assert!(!shown.contains(hidden), "{shown}");
    }
    assert!(world.all_changes().is_empty());
}

// Promise: concurrent writers land within RECORD_TRIES, each with its own seq in order (the
// compare-and-swap on the log), with records far over the default size.
#[gpui::test]
async fn five_concurrent_30_kib_appends_land_in_seq_order(cx: &mut TestAppContext) {
    let root = TempDir::new().unwrap();
    let repo = project_in(&root, "project", PROJECT_ID, PROJECT_TITLE, &[]);
    let gate = Arc::new(Gate::default());
    repo.add_approval_hook(gate.clone());
    let world = World::over(cx, root, repo, Arc::new(AtomicBool::new(false)));
    record_limit(cx, 65536);
    let before = world.commits();
    let mut events = world.repo.landing_events();
    let mut all_events = world.repo.landing_events();

    // All five read the empty log and wait for approval together: each wrote seq 1. They are
    // staged one after another, so no two make their working copies at once.
    let mut appends = Vec::new();
    for n in 1..=5 {
        let fields = json!({ "writer": n, "pad": "x".repeat(30 * 1024) });
        let task = world.append(append(LOG, &format!("w{n}"), fields), cx);
        appends.push(task.map(move |result| (n, result)));
        while gate.held.lock().unwrap().len() < n {
            until_waiting(&mut events, 1).await;
        }
    }
    let held = gate.seal();
    assert_eq!(held.len(), 5, "{held:?}");

    // An append to another log is not held, and lands while the five wait.
    world
        .append(append("wake", "wake-1", json!({})), cx)
        .await
        .unwrap_or_else(|refusal| panic!("{refusal:?}; heard {:?}", heard(&mut all_events)));

    // Releases are serialized: letting all five (and their retries) run git work on one
    // repository at once is too slow under load. Each is let go only after the one before
    // ended; abandoning an unknown change wakes the waiting landings without any git work.
    let mut receipts = vec![None; 5];
    for change_id in &held {
        gate.release(change_id);
        let nudge = world.repo.abandon_now("not-a-change", now()).await;
        assert!(
            matches!(nudge, Err(bongos_project_repo::AbandonRefused::Unknown(_))),
            "{nudge:?}"
        );
        let ((n, result), _, rest) = futures::future::select_all(appends).await;
        appends = rest;
        let receipt = result.unwrap_or_else(|refusal| {
            panic!(
                "w{n} ({change_id}): {refusal:?}; heard {:?}",
                heard(&mut all_events)
            )
        });
        receipts[n - 1] = Some(receipt);
    }
    let receipts: Vec<RecordReceipt> = receipts.into_iter().map(Option::unwrap).collect();

    let mut seqs: Vec<u64> = receipts.iter().map(|receipt| receipt.seq).collect();
    seqs.sort();
    assert_eq!(seqs, [1, 2, 3, 4, 5]);
    let lines = records_of(&world.segment(LOG, now()).unwrap());
    assert_eq!(
        lines.iter().map(|line| line.seq).collect::<Vec<_>>(),
        [1, 2, 3, 4, 5]
    );
    for (n, receipt) in receipts.iter().enumerate() {
        let line = lines.iter().find(|line| line.seq == receipt.seq).unwrap();
        assert_eq!(line.id, format!("w{}", n + 1));
        assert_eq!(line.fields["writer"], json!(n + 1));
        assert_eq!(line.fields["pad"].as_str().unwrap().len(), 30 * 1024);
    }
    assert_eq!(world.commits(), before + 6);
    assert_eq!(world.open_changes(), 0);
}

#[test]
fn a_lost_race_is_told_by_the_typed_refusal_directly_and_as_relayed() {
    let changed = LandingRefusal::Check {
        check: RECORD_CONFINED_CHECK.to_string(),
        message: "RECORD_CHANGED: the log moved".to_string(),
        failure: CheckFailure::RecordChanged,
    };
    let moved = LandingRefusal::MasterMoved {
        commit: "abc".to_string(),
    };
    let too_many = LandingRefusal::Check {
        check: RECORD_CONFINED_CHECK.to_string(),
        message: "a project holds at most 1 logs".to_string(),
        failure: CheckFailure::TooManyLogs,
    };
    for lost in [changed, moved] {
        let relayed = LandingRefusal::relayed(lost.to_string());
        assert!(crate::records::lost_the_race(std::slice::from_ref(&lost)));
        assert!(crate::records::lost_the_race(std::slice::from_ref(
            &relayed
        )));
        assert_eq!(relayed.to_string(), lost.to_string());
    }
    assert!(!crate::records::lost_the_race(std::slice::from_ref(
        &too_many
    )));
    let relayed = LandingRefusal::relayed(too_many.to_string());
    assert!(!crate::records::lost_the_race(&[relayed]));
    assert!(!crate::records::lost_the_race(&[LandingRefusal::relayed(
        "secrets: found a key".to_string()
    )]));
}
